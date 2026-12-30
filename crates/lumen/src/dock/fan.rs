//! A kept folder springs its newest files out of the Dock along a curve, as macOS does.
//! A click opens one, a right click offers to bin it, and dragging one away copies it.

use std::cell::RefCell;
use std::path::PathBuf;
use std::time::Instant;

use windows::core::{w, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, ReleaseCapture, SetCapture, TrackMouseEvent, UnregisterHotKey, MOD_NOREPEAT, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::geo::Edge;
use super::panel::{self, At};
use crate::gfx::{Fonts, LayeredSurface};
use crate::rainmeter::skin::{Item, Rgba, Scene, TextStyle};
use crate::topbar::menus::Line;
use crate::vsync::FrameClock;

// All in 96-DPI units.
const ICON: f32 = 48.0;
const STEP: f32 = 58.0;
const START_GAP: f32 = 10.0;
/// How far the curve bends: this times the square of an item's place.
const BEND: f32 = 2.2;
/// A longer column bends no further than one of this many items.
const MOST_CURVED: f32 = 7.0;
const LABEL_HEIGHT: f32 = 24.0;
const LABEL_PAD: f32 = 10.0;
const LABEL_GAP: f32 = 8.0;
const LABEL_WIDEST: f32 = 260.0;
const TEXT_SIZE: f32 = 12.5;
const EDGE_ROOM: f32 = 8.0;
/// Each item starts this long after the one below it.
const STAGGER_MS: f32 = 14.0;
/// However many there are, the last one starts no later than this.
const MOST_STAGGER_MS: f32 = 90.0;
const FLIGHT_MS: f32 = 180.0;
const HOVER_GROW: f32 = 1.12;
const ESCAPE_KEY: i32 = 0x4641;

const INK: Rgba = [1.0; 4];
const PILL: Rgba = [0.13, 0.14, 0.16, 0.88];
const PILL_PICKED: Rgba = [0.04, 0.45, 0.95, 0.95];
const WHITE: Rgba = [1.0; 4];

/// What the person asked for. Dragging a file away is finished before the fan closes.
#[derive(Debug, PartialEq)]
pub enum Chosen {
    Open(PathBuf),
    ShowInFolder(PathBuf),
    Recycle(PathBuf),
    OpenFolder,
}

#[derive(Clone, Copy, PartialEq)]
enum Pick {
    Open,
    Show,
    Recycle,
}

struct Entry {
    label: String,
    path: PathBuf,
    is_folder_link: bool,
}

/// Where each item's icon comes to rest, in screen pixels, and which side its name is on.
#[derive(Debug, PartialEq)]
pub struct Spread {
    pub centres: Vec<(f32, f32)>,
    pub label_left: bool,
    /// Side of each icon in 96-DPI units: smaller when the column would leave the screen.
    pub icon: f32,
}

/// Lays `count` items on a curve that leaves the Dock's `icon`, the first one nearest to it.
pub fn spread(icon: RECT, edge: Edge, screen: RECT, count: usize, scale: f32) -> Spread {
    let px = |v: f32| v * scale;
    let gap = px(START_GAP);
    let mid_x = (icon.left + icon.right) as f32 / 2.0;
    let mid_y = (icon.top + icon.bottom) as f32 / 2.0;
    let last = count.saturating_sub(1) as f32;
    let full = px(STEP) * count as f32;
    // A vertical Dock has no room above its upper icons: the column then runs downwards.
    let (above, below) = match edge {
        Edge::Bottom => (icon.top as f32 - gap - screen.top as f32, 0.0),
        Edge::Left | Edge::Right => (mid_y + px(ICON) / 2.0 - screen.top as f32, screen.bottom as f32 - mid_y + px(ICON) / 2.0),
    };
    let up = full <= above || above >= below;
    let fit = ((if up { above } else { below }) / full).min(1.0);
    let (half, step) = (px(ICON) * fit / 2.0, px(STEP) * fit);
    let curve = px(BEND) * (MOST_CURVED / count.max(1) as f32).powi(2).min(1.0);
    let bend = curve * last * last;
    let (x0, y0, toward) = match edge {
        Edge::Bottom => {
            let toward = if mid_x + bend + half <= screen.right as f32 { 1.0 } else { -1.0 };
            (mid_x, icon.top as f32 - gap - half, toward)
        }
        Edge::Left => (icon.right as f32 + gap + half, mid_y, 1.0),
        Edge::Right => (icon.left as f32 - gap - half, mid_y, -1.0),
    };
    let rise = if up { -step } else { step };
    let centres = (0..count)
        .map(|i| {
            let n = i as f32;
            (x0 + toward * curve * n * n, y0 + rise * n)
        })
        .collect();
    let label_left = match edge {
        Edge::Left => false,
        Edge::Right => true,
        Edge::Bottom => mid_x - half - px(LABEL_GAP + LABEL_WIDEST) >= screen.left as f32,
    };
    Spread { centres, label_left, icon: ICON * fit }
}

/// Overshoots a little before it settles.
fn spring(t: f32) -> f32 {
    const BACK: f32 = 1.4;
    let u = t.clamp(0.0, 1.0) - 1.0;
    1.0 + (BACK + 1.0) * u * u * u + BACK * u * u
}

fn stagger(count: usize) -> f32 {
    STAGGER_MS.min(MOST_STAGGER_MS / count.saturating_sub(1).max(1) as f32)
}

/// How far item `i` of `count` is along its flight, 0 to 1.
fn progress(i: usize, count: usize, elapsed_ms: f32) -> f32 {
    ((elapsed_ms - i as f32 * stagger(count)) / FLIGHT_MS).clamp(0.0, 1.0)
}

fn flight_time(count: usize) -> f32 {
    FLIGHT_MS + count.saturating_sub(1) as f32 * stagger(count)
}

fn style() -> TextStyle {
    TextStyle { face: "Segoe UI".into(), size: TEXT_SIZE, weight: 400, italic: false, spacing: [0.0; 3] }
}

/// Shortens a name from the middle of its stem so the extension stays readable.
fn fit_label(name: &str, fits: &mut dyn FnMut(&str) -> bool) -> String {
    if fits(name) {
        return name.to_string();
    }
    let chars: Vec<char> = name.chars().collect();
    let tail: String = chars[chars.len().saturating_sub(8)..].iter().collect();
    for head in (1..chars.len().saturating_sub(8)).rev() {
        let short: String = chars[..head].iter().chain(['…'].iter()).collect::<String>() + &tail;
        if fits(&short) {
            return short;
        }
    }
    tail
}

struct Card {
    entry: Entry,
    /// Where the icon rests, in window pixels.
    centre: (f32, f32),
    label_width: f32,
    /// Icon and name together, in window pixels.
    area: RECT,
}

struct Fan {
    hwnd: HWND,
    surface: LayeredSurface,
    fonts: Fonts,
    cards: Vec<Card>,
    /// The window's top left corner on the screen.
    pos: POINT,
    /// Width and height in 96-DPI units.
    size: (u32, u32),
    /// Where the items fly from, in window pixels.
    from: (f32, f32),
    scale: f32,
    label_left: bool,
    /// Side of each icon in 96-DPI units.
    icon: f32,
    hover: Option<usize>,
    /// The item the button went down on, and where.
    pressed: Option<(usize, i32, i32)>,
}

fn label_box(centre: (f32, f32), width: f32, icon: f32, left: bool, scale: f32) -> (f32, f32, f32, f32) {
    let (half, gap, w, h) = (icon * scale / 2.0, LABEL_GAP * scale, width * scale, LABEL_HEIGHT * scale);
    let x = if left { centre.0 - half - gap - w } else { centre.0 + half + gap };
    (x, centre.1 - h / 2.0, w, h)
}

impl Fan {
    fn create(at: &At, folder: &str, files: &[(String, PathBuf)]) -> Result<Self> {
        let mut fonts = Fonts::new()?;
        let style = style();
        let mut entries: Vec<Entry> = files.iter().map(|(name, path)| Entry { label: name.clone(), path: path.clone(), is_folder_link: false }).collect();
        entries.push(Entry { label: "Open in Explorer".into(), path: PathBuf::from(folder), is_folder_link: true });
        let scale = at.scale;
        let spread = spread(at.icon, at.edge, at.screen, entries.len(), scale);
        let icon = spread.icon;
        let widest = LABEL_WIDEST - 2.0 * LABEL_PAD;
        let measured: Vec<(Entry, (f32, f32), f32)> = entries
            .into_iter()
            .zip(spread.centres)
            .map(|(mut entry, centre)| {
                entry.label = fit_label(&entry.label, &mut |t| fonts.measure(t, &style).0 <= widest);
                let width = fonts.measure(&entry.label, &style).0 + 2.0 * LABEL_PAD;
                (entry, centre, width)
            })
            .collect();

        let start = ((at.icon.left + at.icon.right) as f32 / 2.0, (at.icon.top + at.icon.bottom) as f32 / 2.0);
        let half = icon * HOVER_GROW * scale / 2.0;
        let mut bounds = (start.0 - half, start.1 - half, start.0 + half, start.1 + half);
        for (_, c, width) in &measured {
            let (lx, _, lw, _) = label_box(*c, *width, icon, spread.label_left, scale);
            bounds = (bounds.0.min(c.0 - half).min(lx), bounds.1.min(c.1 - half), bounds.2.max(c.0 + half).max(lx + lw), bounds.3.max(c.1 + half));
        }
        let room = EDGE_ROOM * scale;
        let pos = POINT { x: (bounds.0 - room).floor() as i32, y: (bounds.1 - room).floor() as i32 };
        let size = (((bounds.2 + room - pos.x as f32) / scale).ceil() as u32, ((bounds.3 + room - pos.y as f32) / scale).ceil() as u32);
        let cards = measured
            .into_iter()
            .map(|(entry, c, label_width)| {
                let centre = (c.0 - pos.x as f32, c.1 - pos.y as f32);
                let (lx, _, lw, _) = label_box(centre, label_width, icon, spread.label_left, scale);
                let half = icon * scale / 2.0;
                let area = RECT { left: lx.min(centre.0 - half) as i32, top: (centre.1 - half) as i32, right: (lx + lw).max(centre.0 + half) as i32, bottom: (centre.1 + half) as i32 };
                Card { entry, centre, label_width, area }
            })
            .collect();
        let from = (start.0 - pos.x as f32, start.1 - pos.y as f32);
        Ok(Self { hwnd: unsafe { create_window()? }, surface: LayeredSurface::new()?, fonts, cards, pos, size, from, scale, label_left: spread.label_left, icon, hover: None, pressed: None })
    }

    fn scene(&self, elapsed_ms: f32) -> Scene {
        let style = style();
        let s = self.scale;
        let mut items = Vec::new();
        for (i, card) in self.cards.iter().enumerate() {
            let t = progress(i, self.cards.len(), elapsed_ms);
            if t <= 0.0 {
                continue;
            }
            let k = spring(t);
            let at = (self.from.0 + (card.centre.0 - self.from.0) * k, self.from.1 + (card.centre.1 - self.from.1) * k);
            let grow = if self.hover == Some(i) { HOVER_GROW } else { 1.0 };
            let side = self.icon * (0.6 + 0.4 * k) * grow;
            let path = format!("icon:{}", card.entry.path.display());
            items.push(Item::Image { path, x: at.0 / s - side / 2.0, y: at.1 / s - side / 2.0, w: side, h: side, alpha: t, tint: WHITE });
            let (lx, ly, lw, lh) = label_box(at, card.label_width, self.icon, self.label_left, s);
            let mut fill = if self.hover == Some(i) { PILL_PICKED } else { PILL };
            fill[3] *= t;
            items.push(Item::Rect { x: lx / s, y: ly / s, w: lw / s, h: lh / s, radius: LABEL_HEIGHT / 2.0, fill, stroke: [1.0, 1.0, 1.0, 0.14 * t], stroke_width: 1.0 });
            let ink = [INK[0], INK[1], INK[2], t];
            items.push(Item::Text { text: card.entry.label.clone(), style: style.clone(), color: ink, x: lx / s + LABEL_PAD, y: ly / s + (LABEL_HEIGHT - TEXT_SIZE * 1.35) / 2.0, stretch: 1.0 });
        }
        Scene { items, width: self.size.0, height: self.size.1, fixed: (true, true), ..Default::default() }
    }

    fn draw(&mut self, elapsed_ms: f32) {
        let scene = self.scene(elapsed_ms);
        if let Err(e) = self.surface.present(self.hwnd, &mut self.fonts, &scene, self.scale, self.pos, 255) {
            crate::warn!("the folder's files could not be drawn: {e}");
        }
    }

    fn card_at(&self, x: i32, y: i32) -> Option<usize> {
        self.cards.iter().position(|c| contains(&c.area, POINT { x, y }))
    }

    fn on_screen(&self, r: RECT) -> RECT {
        RECT { left: r.left + self.pos.x, top: r.top + self.pos.y, right: r.right + self.pos.x, bottom: r.bottom + self.pos.y }
    }

    fn animate(&mut self) {
        let mut moving = windows::Win32::Foundation::BOOL(1);
        // Where the question fails the movement stays, as it is Windows' default.
        let asked = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut moving as *mut _ as *mut _), Default::default()) };
        let end = flight_time(self.cards.len());
        // Decodes the icons before the clock starts, so the first frames are not lost.
        self.draw(end);
        if asked.is_err() || moving.as_bool() {
            let mut clock = FrameClock::new();
            self.draw(0.0);
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
            let start = Instant::now();
            loop {
                clock.wait();
                let elapsed = start.elapsed().as_secs_f32() * 1000.0;
                self.draw(elapsed.min(end));
                if elapsed >= end {
                    break;
                }
            }
        } else {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
        }
    }

    fn hovered(&mut self, hover: Option<usize>) {
        if self.hover != hover {
            self.hover = hover;
            self.draw(flight_time(self.cards.len()));
        }
    }

    /// Blocks until something is chosen or the fan is dismissed.
    fn run(&mut self, at: &At) -> Option<Chosen> {
        let mut msg = MSG::default();
        while !panel::closing() && unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
            if msg.hwnd != self.hwnd {
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                continue;
            }
            // Signed, because the mouse is captured while a file is being picked up.
            let x = (msg.lParam.0 & 0xFFFF) as i16 as i32;
            let y = ((msg.lParam.0 >> 16) & 0xFFFF) as i16 as i32;
            match msg.message {
                WM_MOUSEMOVE => match self.pressed {
                    Some((i, px, py)) if moved_far((px, py), (x, y)) => {
                        self.drag(i);
                        return None;
                    }
                    Some(_) => {}
                    None => {
                        track_leave(self.hwnd);
                        let over = self.card_at(x, y);
                        self.hovered(over);
                    }
                },
                WM_MOUSELEAVE => self.hovered(None),
                WM_LBUTTONDOWN => {
                    if let Some(i) = self.card_at(x, y) {
                        unsafe {
                            SetCapture(self.hwnd);
                        }
                        self.pressed = Some((i, x, y));
                    }
                }
                WM_LBUTTONUP => {
                    release_capture();
                    let Some((i, ..)) = self.pressed.take() else { continue };
                    if self.card_at(x, y) == Some(i) {
                        let entry = &self.cards[i].entry;
                        return Some(if entry.is_folder_link { Chosen::OpenFolder } else { Chosen::Open(entry.path.clone()) });
                    }
                }
                WM_RBUTTONUP => {
                    if let Some(i) = self.card_at(x, y).filter(|i| !self.cards[*i].entry.is_folder_link) {
                        if let Some(chosen) = self.menu(at, i) {
                            return Some(chosen);
                        }
                    }
                }
                WM_HOTKEY if msg.wParam.0 == ESCAPE_KEY as usize => return None,
                WM_DISMISS => return None,
                _ => unsafe {
                    DispatchMessageW(&msg);
                },
            }
        }
        None
    }

    fn menu(&mut self, at: &At, i: usize) -> Option<Chosen> {
        let line = |label: &str, pick| Line::Item { label: label.into(), hint: "".into(), act: Some(pick) };
        let lines = vec![line("Open", Pick::Open), line("Show in Folder", Pick::Show), Line::Separator, line("Move to Recycle Bin", Pick::Recycle)];
        let place = At { icon: self.on_screen(self.cards[i].area), edge: at.edge, screen: at.screen, scale: at.scale };
        // The menu watches the mouse and Escape itself.
        pause(true);
        self.escape(false);
        let picked = panel::show(&place, lines, None);
        self.escape(true);
        pause(false);
        let path = self.cards[i].entry.path.clone();
        picked.map(|p| match p {
            Pick::Open => Chosen::Open(path),
            Pick::Show => Chosen::ShowInFolder(path),
            Pick::Recycle => Chosen::Recycle(path),
        })
    }

    /// Hands the file to whatever it is dropped on, as a copy.
    fn drag(&mut self, i: usize) {
        release_capture();
        let card = &self.cards[i];
        if card.entry.is_folder_link {
            return;
        }
        let path = card.entry.path.display().to_string();
        pause(true);
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        crate::island::drag_copy(&path);
    }

    fn escape(&self, on: bool) {
        unsafe {
            let done = if on { RegisterHotKey(self.hwnd, ESCAPE_KEY, MOD_NOREPEAT, u32::from(VK_ESCAPE.0)) } else { UnregisterHotKey(self.hwnd, ESCAPE_KEY) };
            if let Err(e) = done {
                crate::warn!("the folder's files will not hear Escape: {e}");
            }
        }
    }
}

impl Drop for Fan {
    fn drop(&mut self) {
        if let Err(e) = unsafe { DestroyWindow(self.hwnd) } {
            crate::warn!("the folder's files could not be closed: {e}");
        }
    }
}

const WM_DISMISS: u32 = WM_APP + 41;

/// What the mouse hook needs to know.
#[derive(Default)]
struct Watch {
    owner: HWND,
    areas: Vec<RECT>,
    /// The Dock icon the fan came from: a click there only closes it.
    icon: RECT,
    swallowing: bool,
    paused: bool,
}

thread_local! {
    static WATCH: RefCell<Watch> = RefCell::default();
}

fn pause(on: bool) {
    WATCH.with_borrow_mut(|w| w.paused = on);
}

fn contains(r: &RECT, p: POINT) -> bool {
    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

unsafe extern "system" fn outside_clicks(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for WH_MOUSE_LL, `lp` points at an MSLLHOOKSTRUCT for the length of the call.
        let at = (*(lp.0 as *const MSLLHOOKSTRUCT)).pt;
        let swallow = WATCH.with_borrow_mut(|w| {
            let dismiss = || {
                if let Err(e) = PostMessageW(w.owner, WM_DISMISS, WPARAM(0), LPARAM(0)) {
                    crate::warn!("the folder's files did not hear of a click elsewhere: {e}");
                }
            };
            match wp.0 as u32 {
                _ if w.paused => false,
                WM_LBUTTONDOWN if contains(&w.icon, at) => {
                    w.swallowing = true;
                    true
                }
                WM_LBUTTONUP if w.swallowing => {
                    dismiss();
                    true
                }
                WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN if !w.areas.iter().any(|r| contains(r, at)) => {
                    dismiss();
                    false
                }
                _ => false,
            }
        });
        if swallow {
            return LRESULT(1);
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

fn moved_far(from: (i32, i32), to: (i32, i32)) -> bool {
    let (dx, dy) = unsafe { (GetSystemMetrics(SM_CXDRAG), GetSystemMetrics(SM_CYDRAG)) };
    (from.0 - to.0).abs() > dx || (from.1 - to.1).abs() > dy
}

fn release_capture() {
    if let Err(e) = unsafe { ReleaseCapture() } {
        crate::warn!("the mouse was not let go: {e}");
    }
}

fn track_leave(hwnd: HWND) {
    let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
    if let Err(e) = unsafe { TrackMouseEvent(&mut t) } {
        crate::warn!("the folder's files will not notice the mouse leaving: {e}");
    }
}

unsafe fn create_window() -> Result<HWND> {
    const CLASS: windows::core::PCWSTR = w!("LumenDockFan");
    let instance = GetModuleHandleW(None)?;
    let class = WNDCLASSEXW { cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(wndproc), hInstance: instance.into(), lpszClassName: CLASS, hCursor: LoadCursorW(None, IDC_ARROW)?, ..Default::default() };
    // Registering a second time fails harmlessly.
    RegisterClassExW(&class);
    let ex = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST;
    CreateWindowExW(ex, CLASS, w!("Lumen Dock Folder"), WS_POPUP, 0, 0, 1, 1, None, None, instance, None)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Springs `files` out of the Dock's icon and blocks until the person is done with them.
pub fn show(at: &At, folder: &str, files: &[(String, PathBuf)]) -> Option<Chosen> {
    panel::reset();
    let mut fan = match Fan::create(at, folder, files) {
        Ok(f) => f,
        Err(e) => {
            crate::warn!("the folder's files could not be shown: {e}");
            return None;
        }
    };
    let areas = fan.cards.iter().map(|c| fan.on_screen(c.area)).collect();
    WATCH.set(Watch { owner: fan.hwnd, areas, icon: at.icon, ..Default::default() });
    fan.animate();
    fan.escape(true);
    let hook = match unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(outside_clicks), None, 0) } {
        Ok(h) => Some(h),
        Err(e) => {
            crate::warn!("a click elsewhere will not close the folder's files: {e}");
            None
        }
    };
    let chosen = fan.run(at);
    fan.escape(false);
    if let Some(hook) = hook {
        if let Err(e) = unsafe { UnhookWindowsHookEx(hook) } {
            crate::warn!("the mouse hook was not removed: {e}");
        }
    }
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: RECT = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };

    fn icon(x: i32, y: i32) -> RECT {
        RECT { left: x - 24, top: y - 24, right: x + 24, bottom: y + 24 }
    }

    #[test]
    fn files_rise_from_a_bottom_dock_along_a_curve() {
        let s = spread(icon(900, 1040), Edge::Bottom, SCREEN, 7, 1.0);
        assert!(s.label_left);
        assert!(s.centres.windows(2).all(|w| w[1].1 < w[0].1), "each one higher");
        assert!(s.centres.windows(3).all(|w| w[2].0 - w[1].0 > w[1].0 - w[0].0), "bending more");
        assert!(s.centres[0].1 + ICON / 2.0 <= 1016.0, "above the icon");
    }

    #[test]
    fn the_curve_turns_inwards_at_the_end_of_the_screen() {
        let s = spread(icon(1890, 1040), Edge::Bottom, SCREEN, 7, 1.25);
        assert!(s.centres.iter().all(|c| c.0 <= 1890.0));
        assert!(s.centres[6].0 < s.centres[0].0);
    }

    #[test]
    fn the_longest_column_shrinks_to_stay_on_screen() {
        let s = spread(icon(900, 1040), Edge::Bottom, SCREEN, 16, 1.25);
        assert!(s.icon < ICON);
        assert!(s.centres.iter().all(|c| c.1 - s.icon * 1.25 / 2.0 >= 0.0 && c.0 >= 0.0 && c.0 <= 1920.0));
        assert_eq!(spread(icon(900, 1040), Edge::Bottom, SCREEN, 7, 1.25).icon, ICON);
    }

    #[test]
    fn a_side_dock_keeps_the_column_on_screen() {
        let left = spread(icon(30, 900), Edge::Left, SCREEN, 7, 1.0);
        assert!(!left.label_left);
        assert!(left.centres.iter().all(|c| c.0 > 54.0 && c.1 > 0.0));
        let high = spread(icon(1890, 100), Edge::Right, SCREEN, 7, 1.0);
        assert!(high.label_left);
        assert!(high.centres.windows(2).all(|w| w[1].1 > w[0].1), "runs downwards");
    }

    #[test]
    fn the_spring_starts_at_rest_overshoots_and_settles() {
        assert!(spring(0.0).abs() < 1e-6 && (spring(1.0) - 1.0).abs() < 1e-6);
        assert!((0..100).any(|i| spring(i as f32 / 100.0) > 1.0));
        assert_eq!((progress(3, 7, 0.0), progress(3, 7, flight_time(7))), (0.0, 1.0));
        assert!(flight_time(16) <= FLIGHT_MS + MOST_STAGGER_MS);
    }

    /// `LUMEN_FAN_OUT=fan.raw cargo test -p lumen -- --ignored the_fan_is_drawn`
    #[test]
    #[ignore = "writes a picture of the Downloads fan"]
    fn the_fan_is_drawn() {
        let out = std::env::var("LUMEN_FAN_OUT").expect("LUMEN_FAN_OUT names the file to write");
        unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) }.ok().expect("COM for the icons");
        let folder = std::env::temp_dir().join("lumen-fan-picture");
        std::fs::create_dir_all(&folder).expect("a folder");
        let folder_name = folder.display().to_string();
        let files: Vec<_> = ["notes.txt", "holiday photo.jpg", "setup.exe", "a very long report name that keeps going for a while (final).pdf", "archive.zip", "song.mp3", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt", "g.txt", "h.txt", "i.txt", "j.txt"]
            .iter()
            .map(|n| (n.to_string(), folder.join(n)))
            .collect();
        for (_, file) in &files {
            std::fs::write(file, b"x").expect("a file");
        }
        let at = At { icon: icon(1200, 1040), edge: Edge::Bottom, screen: SCREEN, scale: 1.25 };
        let mut fan = Fan::create(&at, &folder_name, &files).expect("a fan");
        fan.hover = Some(1);
        let scene = fan.scene(flight_time(fan.cards.len()));
        let (w, h, pixels) = fan.surface.render_pixels(&mut fan.fonts, &scene, fan.scale).expect("render");
        let mut data = [w.to_le_bytes(), h.to_le_bytes()].concat();
        data.extend(pixels);
        std::fs::write(out, data).expect("write");
    }

    #[test]
    fn a_long_name_keeps_its_ending() {
        let short = fit_label("a very long file name indeed.pdf", &mut |t| t.chars().count() <= 16);
        assert_eq!(short.chars().count(), 16);
        assert!(short.starts_with("a very") && short.ends_with("deed.pdf"));
        assert_eq!(fit_label("short.txt", &mut |_| true), "short.txt");
    }
}
