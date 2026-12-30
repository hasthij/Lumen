//! The panel that drops down from the top bar or rises from the Dock, drawn like a macOS menu.
//!
//! It never takes the focus, so the keys a line stands for still reach the app in front. While it
//! is open a mouse hook watches for clicks elsewhere; closed, it costs nothing.

use std::cell::Cell;

use windows::core::{w, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, RegisterHotKey, UnregisterHotKey, MOD_NOREPEAT, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::bar::{Measure, BACKGROUND};
use super::menus::{Act, Line, Menu};
use crate::gfx::{Fonts, LayeredSurface};
use crate::look::Look;
use crate::rainmeter::skin::{Item, Rgba, Scene, TextStyle};

const CLASS: windows::core::PCWSTR = w!("LumenTopBarMenu");
/// Posted to the bar when a button goes down outside both the bar and the menu.
pub const WM_DISMISS: u32 = WM_APP + 2;
/// What a key does while a menu is open.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Close,
    Up,
    Down,
    Left,
    Right,
    Choose,
    /// Jumps to the next line that starts with this letter.
    Letter(char),
}

/// Registered as hotkeys, since the menu never has the focus. The id is the place in this list.
const KEYS: [(Key, VIRTUAL_KEY); 6] = [(Key::Close, VK_ESCAPE), (Key::Up, VK_UP), (Key::Down, VK_DOWN), (Key::Left, VK_LEFT), (Key::Right, VK_RIGHT), (Key::Choose, VK_RETURN)];

pub fn key_of(id: usize) -> Option<Key> {
    let i = id.checked_sub(1)?;
    match KEYS.get(i) {
        Some(&(key, _)) => Some(key),
        None => LETTERS.clone().nth(i - KEYS.len()).map(Key::Letter),
    }
}

const LETTERS: std::ops::RangeInclusive<char> = 'A'..='Z';

/// Every hotkey of an open menu with its virtual key; a letter's is its own code.
fn hotkeys() -> impl Iterator<Item = (i32, u32)> {
    (1..).zip(KEYS.iter().map(|&(_, code)| u32::from(code.0)).chain(LETTERS.map(u32::from)))
}

/// The next line after `from` that starts with `letter`, going round at the end.
fn jump<A>(rows: &[Row], lines: &[Line<A>], from: Option<usize>, letter: char) -> Option<usize> {
    let starts = |i: &usize| matches!(lines.get(*i), Some(Line::Item { label, act: Some(_), .. }) if label.chars().next().is_some_and(|c| c.eq_ignore_ascii_case(&letter)));
    let found: Vec<usize> = rows.iter().map(|r| r.index).filter(starts).collect();
    found.iter().copied().find(|&i| from.is_none_or(|at| i > at)).or(found.first().copied())
}

/// The next line that can be chosen above or below `from`, going round at the ends.
fn step<A>(rows: &[Row], lines: &[Line<A>], from: Option<usize>, down: bool) -> Option<usize> {
    let usable: Vec<usize> = rows.iter().map(|r| r.index).filter(|&i| matches!(lines.get(i), Some(Line::Item { act: Some(_), .. }))).collect();
    match from {
        Some(at) if down => usable.iter().copied().find(|&i| i > at).or(usable.first().copied()),
        Some(at) => usable.iter().copied().rev().find(|&i| i < at).or(usable.last().copied()),
        None if down => usable.first().copied(),
        None => usable.last().copied(),
    }
}

/// Room around the panel for its shadow.
const MARGIN: f32 = 12.0;
const PAD: f32 = 5.0;
const ROW: f32 = 24.0;
const SEPARATOR: f32 = 11.0;
const INSET: f32 = 10.0;
const MIN_WIDTH: f32 = 230.0;
const COLUMN_GAP: f32 = 36.0;
const RADIUS: f32 = 10.0;
const ROW_RADIUS: f32 = 5.0;
const TEXT_SIZE: f32 = 13.0;

const PANEL: Rgba = [BACKGROUND[0] + 0.03, BACKGROUND[1] + 0.03, BACKGROUND[2] + 0.03, 0.97];
/// The least a menu covers what is behind it, whatever the bar's tint amount.
const MENU_MIN_ALPHA: f32 = 0.92;
const EDGE: Rgba = [1.0, 1.0, 1.0, 0.16];
const INK: Rgba = [0.96, 0.96, 0.97, 1.0];
const FAINT: Rgba = [0.96, 0.96, 0.97, 0.45];
const DISABLED: Rgba = [0.96, 0.96, 0.97, 0.28];
const RULE: Rgba = [1.0, 1.0, 1.0, 0.13];
const PICKED: Rgba = [0.04, 0.42, 0.92, 1.0];
const WHITE: Rgba = [1.0; 4];
const SHADOW: Rgba = [0.0, 0.0, 0.0, 0.035];
const CLEAR: Rgba = [0.0; 4];

thread_local! {
    /// The bar's window and the two places a click leaves the menu open, in screen pixels.
    static WATCH: Cell<(HWND, [RECT; 2])> = Cell::new((HWND::default(), [RECT::default(); 2]));
}

/// Where a line lies in the panel, in 96-DPI units.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Row {
    pub index: usize,
    pub y: f32,
    pub h: f32,
}

fn style() -> TextStyle {
    TextStyle { face: "Segoe UI".into(), size: TEXT_SIZE, weight: 400, italic: false, spacing: [0.0; 3] }
}

fn rect(x: f32, y: f32, w: f32, h: f32, radius: f32, fill: Rgba) -> Item {
    Item::Rect { x, y, w, h, radius, fill, stroke: CLEAR, stroke_width: 0.0 }
}

/// The whole panel and where its lines ended up. `hover` is the index of the line under the mouse.
pub fn layout<A>(lines: &[Line<A>], hover: Option<usize>, measure: &mut Measure) -> (Scene, Vec<Row>) {
    let style = style();
    let width = lines
        .iter()
        .map(|line| match line {
            Line::Item { label, hint, .. } => {
                let hint = if hint.is_empty() { 0.0 } else { measure(hint, &style).0 + COLUMN_GAP };
                measure(label, &style).0 + hint + 2.0 * (PAD + INSET)
            }
            Line::Separator => 0.0,
        })
        .fold(MIN_WIDTH, f32::max)
        .ceil();
    let height = lines.iter().map(|l| if matches!(l, Line::Separator) { SEPARATOR } else { ROW }).sum::<f32>() + 2.0 * PAD;

    let mut items = Vec::new();
    // A soft shadow from a few faint, ever larger rectangles.
    for step in 1..=5 {
        let grow = step as f32 * 2.0;
        items.push(rect(MARGIN - grow, 3.0 - grow / 2.0, width + 2.0 * grow, height + grow, RADIUS + grow, SHADOW));
    }
    items.push(Item::Rect { x: MARGIN, y: 2.0, w: width, h: height, radius: RADIUS, fill: PANEL, stroke: EDGE, stroke_width: 1.0 });

    let mut rows = Vec::new();
    let mut y = 2.0 + PAD;
    for (index, line) in lines.iter().enumerate() {
        match line {
            Line::Separator => {
                items.push(rect(MARGIN + PAD + INSET, y + SEPARATOR / 2.0, width - 2.0 * (PAD + INSET), 1.0, 0.0, RULE));
                y += SEPARATOR;
            }
            Line::Item { label, hint, act } => {
                let picked = hover == Some(index) && act.is_some();
                if picked {
                    items.push(rect(MARGIN + PAD, y, width - 2.0 * PAD, ROW, ROW_RADIUS, PICKED));
                }
                let (ink, faint) = match act {
                    None => (DISABLED, DISABLED),
                    Some(_) if picked => (WHITE, WHITE),
                    Some(_) => (INK, FAINT),
                };
                let text_y = y + (ROW - measure(label, &style).1) / 2.0;
                items.push(Item::Text { text: label.clone(), style: style.clone(), color: ink, x: MARGIN + PAD + INSET, y: text_y, stretch: 1.0 });
                if !hint.is_empty() {
                    let x = MARGIN + width - PAD - INSET - measure(hint, &style).0;
                    items.push(Item::Text { text: hint.to_string(), style: style.clone(), color: faint, x, y: text_y, stretch: 1.0 });
                }
                rows.push(Row { index, y, h: ROW });
                y += ROW;
            }
        }
    }
    let scene = Scene { items, width: (width + 2.0 * MARGIN).ceil() as u32, height: (height + MARGIN + 2.0).ceil() as u32, fixed: (true, true), ..Default::default() };
    (scene, rows)
}

/// The line at height `y`, if it can be chosen.
pub fn row_at<A>(rows: &[Row], lines: &[Line<A>], y: f32) -> Option<usize> {
    let row = rows.iter().find(|r| y >= r.y && y < r.y + r.h)?;
    matches!(lines.get(row.index), Some(Line::Item { act: Some(_), .. })).then_some(row.index)
}

/// The menu drawn in the colours of `look`.
pub(super) fn painted<A>(look: Look, lines: &[Line<A>], hover: Option<usize>, measure: &mut Measure) -> (Scene, Vec<Row>) {
    let (mut scene, rows) = layout(lines, hover, measure);
    // The bar's own tint, so a menu and the bar it hangs from are one colour. A menu has no glass
    // behind it, so it is kept firm enough to read on whatever the bar is set to.
    let [r, g, b] = look.tint;
    Look::paint(&mut scene, PANEL, [r, g, b, look.alpha.max(MENU_MIN_ALPHA)]);
    (scene, rows)
}

/// Which side of `anchor` a menu opens on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    /// Under it, lined up with its left edge.
    Below,
    Above,
    RightOf,
    LeftOf,
    /// A submenu next to a line of its menu: right of it, or left where there is no room.
    Beside,
}

/// Where a menu opens, kept inside `screen`.
pub struct Place {
    /// Hears the menu's keys and the clicks elsewhere. None for a submenu, whose menu does.
    pub owner: HWND,
    pub anchor: RECT,
    pub side: Side,
    /// A second place where a click leaves the menu open, such as the bar it came from.
    pub keep: RECT,
    pub screen: RECT,
    pub scale: f32,
}

/// Between an icon of the Dock and its menu, in 96-DPI units.
const GAP: f32 = 8.0;

/// Where the menu's window goes; the panel lies inside it with room for its shadow.
fn origin(side: Side, anchor: RECT, (width, height): (i32, i32), screen: RECT, scale: f32) -> POINT {
    let px = |v: f32| (v * scale).round() as i32;
    let (margin, gap, top) = (px(MARGIN), px(GAP), px(2.0));
    let centre = ((anchor.left + anchor.right) / 2, (anchor.top + anchor.bottom) / 2);
    let (x, y) = match side {
        Side::Below => (anchor.left - margin, anchor.bottom),
        Side::Above => (centre.0 - width / 2, anchor.top - gap - height + margin),
        Side::RightOf => (anchor.right + gap - margin, centre.1 - height / 2),
        Side::LeftOf => (anchor.left - gap - width + margin, centre.1 - height / 2),
        Side::Beside => {
            let right = anchor.right - margin;
            let x = if right + width <= screen.right { right } else { anchor.left - width + margin };
            (x, anchor.top - top - px(PAD))
        }
    };
    POINT { x: x.min(screen.right - width).max(screen.left), y: y.min(screen.bottom - height).max(screen.top) }
}

pub struct Dropdown<A = Act> {
    hwnd: HWND,
    surface: LayeredSurface,
    open: Option<Open<A>>,
    pub look: Look,
}

struct Open<A> {
    menu: Menu,
    lines: Vec<Line<A>>,
    rows: Vec<Row>,
    hover: Option<usize>,
    pos: POINT,
    size: (i32, i32),
    scale: f32,
    owner: HWND,
    hook: HHOOK,
}

impl<A: Copy> Dropdown<A> {
    pub fn create() -> Result<Self> {
        let surface = LayeredSurface::new()?;
        let hwnd = unsafe { create_window()? };
        Ok(Self { hwnd, surface, open: None, look: Look::default() })
    }

    pub fn window(&self) -> HWND {
        self.hwnd
    }

    pub fn menu(&self) -> Option<Menu> {
        self.open.as_ref().map(|o| o.menu)
    }

    /// The panel's window on the screen.
    pub fn bounds(&self) -> Option<RECT> {
        self.open.as_ref().map(|o| RECT { left: o.pos.x, top: o.pos.y, right: o.pos.x + o.size.0, bottom: o.pos.y + o.size.1 })
    }

    pub fn show(&mut self, fonts: &mut Fonts, menu: Menu, lines: Vec<Line<A>>, place: Place) {
        let Place { owner, anchor, side, keep, screen, scale } = place;
        self.close();
        let (scene, rows) = painted(self.look, &lines, None, &mut |t, s| fonts.measure(t, s));
        let size = ((scene.width as f32 * scale).ceil() as i32, (scene.height as f32 * scale).ceil() as i32);
        let pos = origin(side, anchor, size, screen, scale);
        if let Err(e) = self.surface.present(self.hwnd, fonts, &scene, scale, pos, 255) {
            crate::warn!("the menu could not be drawn: {e}");
            return;
        }
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
        let mut hook = HHOOK::default();
        if !owner.is_invalid() {
            WATCH.set((owner, [keep, RECT { left: pos.x, top: pos.y, right: pos.x + size.0, bottom: pos.y + size.1 }]));
            unsafe {
                for (id, code) in hotkeys() {
                    if let Err(e) = RegisterHotKey(owner, id, MOD_NOREPEAT, code) {
                        crate::warn!("the menu will not hear key {code:#x}: {e}");
                    }
                }
                match SetWindowsHookExW(WH_MOUSE_LL, Some(outside_clicks), None, 0) {
                    Ok(h) => hook = h,
                    Err(e) => crate::warn!("a click elsewhere will not close the menu: {e}"),
                }
            }
        }
        self.open = Some(Open { menu, lines, rows, hover: None, pos, size, scale, owner, hook });
    }

    pub fn close(&mut self) {
        let Some(open) = self.open.take() else { return };
        unsafe {
            if !open.hook.is_invalid() {
                if let Err(e) = UnhookWindowsHookEx(open.hook) {
                    crate::warn!("the menu's mouse hook was not removed: {e}");
                }
            }
            if !open.owner.is_invalid() {
                // Fails only when registering did, which was already reported.
                for (id, _) in hotkeys() {
                    let _ = UnregisterHotKey(open.owner, id);
                }
            }
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        self.surface.release();
    }

    /// The mouse moved to `y` (window pixels), or left.
    pub fn hover(&mut self, fonts: &mut Fonts, y: Option<i32>) {
        let Some(open) = self.open.as_mut() else { return };
        let hover = y.and_then(|y| row_at(&open.rows, &open.lines, y as f32 / open.scale));
        self.highlight(fonts, hover);
    }

    /// Moves the highlight with an arrow key.
    pub fn step(&mut self, fonts: &mut Fonts, down: bool) {
        let Some(open) = self.open.as_ref() else { return };
        let next = step(&open.rows, &open.lines, open.hover, down);
        self.highlight(fonts, next);
    }

    pub fn jump(&mut self, fonts: &mut Fonts, letter: char) {
        let Some(open) = self.open.as_ref() else { return };
        if let Some(next) = jump(&open.rows, &open.lines, open.hover, letter) {
            self.highlight(fonts, Some(next));
        }
    }

    fn highlight(&mut self, fonts: &mut Fonts, hover: Option<usize>) {
        let Some(open) = self.open.as_mut() else { return };
        if hover == open.hover {
            return;
        }
        open.hover = hover;
        let (scene, _) = painted(self.look, &open.lines, hover, &mut |t, s| fonts.measure(t, s));
        if let Err(e) = self.surface.present(self.hwnd, fonts, &scene, open.scale, open.pos, 255) {
            crate::warn!("the menu could not be drawn: {e}");
        }
    }

    /// The action of the highlighted line, with the line's place on the screen.
    pub fn highlighted(&self) -> Option<(A, RECT)> {
        let open = self.open.as_ref()?;
        let row = open.rows.iter().find(|r| Some(r.index) == open.hover)?;
        let Some(Line::Item { act: Some(act), .. }) = open.lines.get(row.index) else { return None };
        let px = |v: f32| (v * open.scale).round() as i32;
        let bounds = self.bounds()?;
        let top = bounds.top + px(row.y);
        Some((*act, RECT { left: bounds.left, top, right: bounds.right, bottom: top + px(row.h) }))
    }

    /// The button came up at `y`: closes the menu and returns the chosen line's action.
    pub fn choose(&mut self, y: i32) -> Option<A> {
        let open = self.open.as_ref()?;
        let index = row_at(&open.rows, &open.lines, y as f32 / open.scale)?;
        self.pick(index)
    }

    /// Return: the highlighted line.
    pub fn choose_highlighted(&mut self) -> Option<A> {
        let index = self.open.as_ref()?.hover?;
        self.pick(index)
    }

    fn pick(&mut self, index: usize) -> Option<A> {
        let open = self.open.as_ref()?;
        let act = match open.lines.get(index) {
            Some(Line::Item { act, .. }) => *act,
            _ => None,
        };
        self.close();
        act
    }
}

/// A submenu is a second panel; a click in it must not close its menu.
pub fn also_keep(area: RECT) {
    let (owner, [_, menu]) = WATCH.get();
    WATCH.set((owner, [area, menu]));
}

impl<A> Drop for Dropdown<A> {
    fn drop(&mut self) {
        if let Some(open) = self.open.take() {
            if !open.hook.is_invalid() {
                if let Err(e) = unsafe { UnhookWindowsHookEx(open.hook) } {
                    crate::warn!("the menu's mouse hook was not removed: {e}");
                }
            }
        }
        // Hotkeys of a window go with the window.
        if let Err(e) = unsafe { DestroyWindow(self.hwnd) } {
            crate::warn!("menu window could not be closed: {e}");
        }
    }
}

fn contains(r: &RECT, p: POINT) -> bool {
    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

unsafe extern "system" fn outside_clicks(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && matches!(wp.0 as u32, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN) {
        // SAFETY: for WH_MOUSE_LL, `lp` points at an MSLLHOOKSTRUCT for the length of the call.
        let at = (*(lp.0 as *const MSLLHOOKSTRUCT)).pt;
        let (owner, keep) = WATCH.get();
        if !keep.iter().any(|r| contains(r, at)) {
            if let Err(e) = PostMessageW(owner, WM_DISMISS, WPARAM(0), LPARAM(0)) {
                crate::warn!("the menu did not hear of a click elsewhere: {e}");
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

unsafe fn create_window() -> Result<HWND> {
    let instance = GetModuleHandleW(None)?;
    let class = WNDCLASSEXW { cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(wndproc), hInstance: instance.into(), lpszClassName: CLASS, hCursor: LoadCursorW(None, IDC_ARROW)?, ..Default::default() };
    // Registering twice (module toggled off and on) fails harmlessly.
    RegisterClassExW(&class);
    let ex = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST;
    CreateWindowExW(ex, CLASS, w!("Lumen Top Bar Menu"), WS_POPUP, 0, 0, 1, 1, None, None, instance, None)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE | super::WM_MOUSE_LEFT | WM_LBUTTONUP | WM_RBUTTONUP => {
            crate::app::topbar_message(hwnd, msg, wp, lp);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measure(text: &str, style: &TextStyle) -> (f32, f32) {
        (text.chars().count() as f32 * style.size / 2.0, style.size * 1.3)
    }

    fn panel_fill(scene: &Scene) -> Rgba {
        scene.items.iter().find_map(|i| match i { Item::Rect { fill, radius, .. } if *radius == RADIUS => Some(*fill), _ => None }).unwrap()
    }

    #[test]
    fn a_menu_takes_the_bars_tint_and_stays_firm_when_the_bar_is_clear() {
        let bar = Look::new("#336699", 75, true);
        let (scene, _) = painted(bar, &lines(), None, &mut measure);
        let fill = panel_fill(&scene);
        assert_eq!(fill[..3], bar.tint);
        assert_eq!(fill[3], MENU_MIN_ALPHA);

        let solid = Look::new("#336699", 100, false);
        assert_eq!(panel_fill(&painted(solid, &lines(), None, &mut measure).0)[3], 1.0);
    }

    fn lines() -> Vec<Line> {
        vec![
            Line::Item { label: "Copy".into(), hint: "Ctrl+C".into(), act: Some(Act::Minimize) },
            Line::Separator,
            Line::Item { label: "Unavailable".into(), hint: "".into(), act: None },
        ]
    }

    #[test]
    fn only_lines_that_can_be_used_are_found_under_the_mouse() {
        let (_, rows) = layout(&lines(), None, &mut measure);
        assert_eq!(rows.iter().map(|r| r.index).collect::<Vec<_>>(), [0, 2]);
        assert_eq!(row_at(&rows, &lines(), rows[0].y + 1.0), Some(0));
        assert_eq!(row_at(&rows, &lines(), rows[0].y + ROW + 1.0), None, "separator");
        assert_eq!(row_at(&rows, &lines(), rows[1].y + 1.0), None, "disabled");
    }

    #[test]
    fn the_line_under_the_mouse_is_highlighted() {
        let plain = layout(&lines(), None, &mut measure).0.items.len();
        assert_eq!(layout(&lines(), Some(0), &mut measure).0.items.len(), plain + 1);
        assert_eq!(layout(&lines(), Some(2), &mut measure).0.items.len(), plain);
    }

    #[test]
    fn arrows_skip_what_cannot_be_used_and_go_round() {
        let (_, rows) = layout(&lines(), None, &mut measure);
        assert_eq!(step(&rows, &lines(), None, true), Some(0));
        assert_eq!(step(&rows, &lines(), Some(0), true), Some(0), "the only usable line");
        assert_eq!(step(&rows, &lines(), Some(0), false), Some(0));
        assert_eq!(step::<Act>(&[], &[], None, true), None);
        assert_eq!((key_of(0), key_of(1), key_of(6), key_of(7)), (None, Some(Key::Close), Some(Key::Choose), Some(Key::Letter('A'))));
        assert_eq!((key_of(32), key_of(33), hotkeys().count()), (Some(Key::Letter('Z')), None, 32));
    }

    #[test]
    fn a_menu_opens_beside_its_anchor_and_stays_on_screen() {
        let screen = RECT { left: 0, top: 0, right: 1000, bottom: 800 };
        let icon = RECT { left: 480, top: 740, right: 520, bottom: 780 };
        let at = |side, anchor| origin(side, anchor, (200, 300), screen, 1.0);
        let above = at(Side::Above, icon);
        assert_eq!((above.x, above.y + 300 - MARGIN as i32), (400, 740 - GAP as i32));
        let corner = RECT { left: 990, top: 740, right: 1000, bottom: 780 };
        assert_eq!(at(Side::Above, corner).x, 800);
        let row = RECT { left: 700, top: 100, right: 900, bottom: 124 };
        assert_eq!(at(Side::Beside, row).x, 700 - 200 + MARGIN as i32, "no room on the right");
    }

    #[test]
    fn a_letter_jumps_between_the_lines_that_start_with_it() {
        let item = |label: &str, act| Line::Item { label: label.into(), hint: "".into(), act };
        let lines = vec![item("Copy", Some(Act::Minimize)), item("Cut", None), item("Paste", Some(Act::Minimize)), item("close", Some(Act::Minimize))];
        let (_, rows) = layout(&lines, None, &mut measure);
        assert_eq!(jump(&rows, &lines, None, 'C'), Some(0));
        assert_eq!(jump(&rows, &lines, Some(0), 'C'), Some(3), "the unusable one is passed over");
        assert_eq!(jump(&rows, &lines, Some(3), 'C'), Some(0));
        assert_eq!(jump(&rows, &lines, None, 'Z'), None);
    }

    #[test]
    fn a_long_line_widens_the_panel() {
        let narrow = layout(&lines(), None, &mut measure).0.width;
        let long: Vec<Line> = vec![Line::Item { label: "x".repeat(80), hint: "Ctrl+Shift+N".into(), act: None }];
        assert!(layout(&long, None, &mut measure).0.width > narrow);
    }
}
