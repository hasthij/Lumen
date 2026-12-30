//! A macOS-style menu bar along the top of the main screen.
//!
//! One layered window drawn in software, redrawn only when what it shows changes, so it costs
//! nothing while idle. It hides while anything is fullscreen.

mod appmenu;
mod backdrop;
mod bar;
pub(crate) mod dropdown;
mod hide;
pub(crate) mod menus;
mod open;
mod privacy;
mod status;

pub(crate) use backdrop::{behind, patch, under, Watch};
use crate::reach_verb::Verb;
use dropdown::Key;

use windows::core::{w, Result, HSTRING};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmFlush, DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, HMONITOR, MONITORINFO, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_A, VK_LBUTTON, VK_LWIN, VK_MENU, VK_N, VK_S, VK_Z};
use windows::Win32::UI::Shell::{SHAppBarMessage, ABE_TOP, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABN_POSCHANGED, APPBARDATA};
use windows::Win32::UI::WindowsAndMessaging::*;

use std::time::Instant;

use crate::config::{IslandConfig, TopBarConfig};
use crate::gfx::{Fonts, LayeredSurface};
use crate::rainmeter::skin::Item;
use crate::look::Look;
use crate::vsync::FrameClock;
use crate::launcher::item::{Action, SystemCommand};
use bar::{Span, State, Zone};
use dropdown::{Dropdown, Place, Side};
use menus::{Act, Context, Menu};
use hide::{Mode, Pointer, Reveal};

const CLASS: windows::core::PCWSTR = w!("LumenTopBar");
const WM_APPBAR: u32 = WM_APP + 1;
const WM_MOUSE_LEFT: u32 = 0x02A3;
const TIMER: usize = 1;
const TIMER_HIDE: usize = 2;
const TIMER_GLASS: usize = 3;
/// The next frame of a slide is due; posted by the one before it.
const WM_SLIDE: u32 = WM_APP + 3;
/// How often the status icons and the clock are looked at.
const TICK_MS: u32 = 500;

/// What the bar asks the app to do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Out {
    Settings,
    QuitBar,
    QuitLumen,
    Launchpad,
    /// Sleep, shut down and the like; run by [`power`], which may ask first.
    Power(SystemCommand),
}

/// Does what a power line says, after asking when unsaved work is at stake. Call it with the app
/// not borrowed: the question is a modal loop.
pub fn power(cmd: SystemCommand) {
    // Alt held: no question, as with Option on a Mac.
    let asked = unsafe { GetAsyncKeyState(VK_MENU.0.into()) } >= 0;
    if let Some(question) = menus::confirmation(cmd).filter(|_| asked) {
        let flags = MB_OKCANCEL | MB_ICONWARNING | MB_DEFBUTTON2 | MB_SETFOREGROUND | MB_TOPMOST;
        if unsafe { MessageBoxW(None, &HSTRING::from(question), w!("Lumen"), flags) } != IDOK {
            return;
        }
    }
    if !crate::launcher::shell::run(&Action::System(cmd), HWND::default()) {
        crate::warn!("Windows refused: {cmd:?}");
    }
}

pub struct TopBar {
    hwnd: HWND,
    surface: LayeredSurface,
    fonts: Fonts,
    state: State,
    speaker: status::Speaker,
    /// The window the app name stands for.
    front: HWND,
    spans: Vec<Span>,
    /// The menu opened last, for going on into its submenus.
    last_menu: Option<Menu>,
    hover: Option<Zone>,
    dropdown: Dropdown,
    /// Monitor, scale and top left of the bar, in pixels.
    mon: RECT,
    scale: f32,
    pos: POINT,
    registered: bool,
    /// Off screen altogether, for a game or a video.
    hidden: bool,
    mode: Mode,
    look: Look,
    /// Blur radius and saturation of the glass, the island's own so the two are one material.
    material: (u32, u32),
    /// Whether there is a picture of what is behind the bar to draw its glass from.
    glazed: bool,
    /// When that picture has to be taken again.
    watched: backdrop::Watch,
    reveal: Reveal,
    /// Whether the logo menu offers Launchpad.
    launchpad: bool,
    /// Whether the bar is meant to be on screen, and how far out of it it is (0 to 1).
    shown: bool,
    out: f32,
    /// The slide under way: where it began, and when.
    sliding: Option<(f32, Instant)>,
    clock: FrameClock,
}

impl TopBar {
    pub fn create(autohide: &str) -> Result<Self> {
        let surface = LayeredSurface::new()?;
        let fonts = Fonts::new()?;
        let hwnd = unsafe { create_window()? };
        let mut bar = Self { hwnd, surface, fonts, state: State::default(), speaker: status::Speaker::default(), front: HWND::default(), spans: Vec::new(), last_menu: None, hover: None, dropdown: Dropdown::create()?, mon: RECT::default(), scale: 1.0, pos: POINT::default(), registered: false, hidden: true, mode: Mode::parse(autohide), look: Look::default(), material: (0, 100), glazed: false, watched: backdrop::Watch::default(), reveal: Reveal::default(), launchpad: false, shown: true, out: 0.0, sliding: None, clock: FrameClock::new() };
        bar.foreground_changed();
        bar.place();
        unsafe {
            if SetTimer(hwnd, TIMER, TICK_MS, None) == 0 || SetTimer(hwnd, TIMER_GLASS, backdrop::LOOK_MS, None) == 0 {
                return Err(windows::core::Error::from_win32());
            }
        }
        bar.tick();
        bar.watch();
        Ok(bar)
    }

    /// Colours, glass and which parts are shown.
    pub fn set_look(&mut self, cfg: &TopBarConfig, island: &IslandConfig) {
        self.look = Look::new(&cfg.tint, cfg.opacity, cfg.blur);
        self.dropdown.look = self.look;
        self.state.off = bar::Off::new(cfg);
        self.material = (backdrop::radius(island.blur), island.saturation);
        self.shoot();
        self.render();
    }

    /// Takes the picture the glass is made of; true if it is not the one already there. The bar
    /// must not be in it, so one on screen is left out of captures for the moment it takes, which
    /// cannot be seen on the screen itself.
    fn shoot(&mut self) -> bool {
        let glass = self.look.blur && !self.state.solid && self.look.alpha < 1.0;
        let visible = unsafe { IsWindowVisible(self.hwnd) }.as_bool();
        let picture = glass.then(|| {
            if visible {
                self.in_captures(false);
                if let Err(e) = unsafe { DwmFlush() } {
                    crate::warn!("top bar glass may include the bar itself: {e}");
                }
            }
            let size = ((self.mon.right - self.mon.left) as u32, self.height() as u32);
            let (blur, sat) = self.material;
            let picture = crate::macnotif::capture_backdrop((self.pos.x, self.pos.y, size.0, size.1, blur, sat), self.scale);
            if visible {
                self.in_captures(true);
            }
            picture
        });
        let picture = picture.flatten();
        self.watched.taken();
        self.glazed = picture.is_some();
        let changed = backdrop::keep(self.hwnd, self.height(), picture.as_ref());
        self.surface.set_backdrop(picture);
        changed
    }

    fn in_captures(&self, on: bool) {
        if let Err(e) = unsafe { SetWindowDisplayAffinity(self.hwnd, if on { WDA_NONE } else { WDA_EXCLUDEFROMCAPTURE }) } {
            crate::warn!("top bar glass may include the bar itself: {e}");
        }
    }

    /// Takes the picture again when what is behind a bar at rest has changed.
    fn refresh_glass(&mut self) {
        let resting = !self.hidden && self.shown && self.sliding.is_none() && self.dropdown.menu().is_none();
        if !resting || !self.glazed {
            return;
        }
        let strip = RECT { bottom: self.mon.top + self.height(), ..self.mon };
        if self.watched.due(backdrop::under(strip)) && self.shoot() {
            self.render();
        }
    }

    pub fn set_mode(&mut self, autohide: &str) {
        let mode = Mode::parse(autohide);
        if mode != self.mode {
            self.mode = mode;
            self.replace();
            self.watch();
        }
    }

    /// Looks at the pointer and the windows only while there is a reason to hide.
    fn watch(&mut self) {
        unsafe {
            if self.mode == Mode::Off {
                // Fails when the timer was never set.
                let _ = KillTimer(self.hwnd, TIMER_HIDE);
            } else if SetTimer(self.hwnd, TIMER_HIDE, hide::POLL_MS, None) == 0 {
                crate::warn!("top bar cannot hide itself: {}", windows::core::Error::from_win32());
            }
        }
        self.look();
    }

    /// Decides whether the bar should be on screen, and starts it on its way if that changed.
    fn look(&mut self) {
        if self.hidden {
            return;
        }
        let shown = self.mode == Mode::Off || {
            let revealed = self.reveal.look(self.pointer(), self.height(), self.dropdown.menu().is_some());
            self.mode.shows(self.mode == Mode::Smart && self.covered(), revealed)
        };
        if shown != self.shown {
            self.shown = shown;
            if shown && !unsafe { IsWindowVisible(self.hwnd) }.as_bool() {
                self.shoot();
                self.render();
            }
            // A slide already on its way turns round; its next frame is already due.
            let turning = self.sliding.replace((self.out, Instant::now())).is_some();
            if !turning && !self.next_frame() {
                self.settle(if shown { 0.0 } else { 1.0 });
            } else if shown {
                self.show(true);
            }
        }
    }

    fn slide(&mut self) {
        let Some((from, began)) = self.sliding else { return };
        let t = began.elapsed().as_secs_f32() / hide::SLIDE.as_secs_f32();
        if t < 1.0 {
            self.out = hide::slide(from, self.shown, t);
            self.move_to_place();
            self.clock.wait();
            if !self.next_frame() {
                self.settle(if self.shown { 0.0 } else { 1.0 });
            }
        } else {
            self.settle(if self.shown { 0.0 } else { 1.0 });
        }
    }

    fn next_frame(&self) -> bool {
        unsafe { PostMessageW(self.hwnd, WM_SLIDE, WPARAM(0), LPARAM(0)) }.is_ok()
    }

    /// Ends any slide with the bar `out` of the screen.
    fn settle(&mut self, out: f32) {
        self.sliding = None;
        self.clock.rest();
        self.out = out;
        self.move_to_place();
        self.show(out < 1.0);
    }

    fn show(&self, on: bool) {
        unsafe {
            let _ = ShowWindow(self.hwnd, if on { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
    }

    fn move_to_place(&self) {
        let at = self.at();
        if let Err(e) = unsafe { SetWindowPos(self.hwnd, None, at.x, at.y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) } {
            crate::warn!("top bar could not be moved: {e}");
        }
    }

    /// Where the bar is drawn now, part way out of the screen during a slide.
    fn at(&self) -> POINT {
        POINT { x: self.pos.x, y: self.pos.y - (self.out * self.height() as f32).round() as i32 }
    }

    fn height(&self) -> i32 {
        (bar::HEIGHT * self.scale).ceil() as i32
    }

    fn pointer(&self) -> Pointer {
        let mut at = POINT::default();
        // Fails only while the secure desktop is up.
        let known = unsafe { GetCursorPos(&mut at) }.is_ok();
        let here = known && at.x >= self.mon.left && at.x < self.mon.right && at.y >= self.mon.top && at.y < self.mon.bottom;
        Pointer { below_top: here.then(|| at.y - self.mon.top), button_down: unsafe { GetAsyncKeyState(i32::from(VK_LBUTTON.0)) } < 0 }
    }

    /// Is a window maximized on the bar's screen, or is the one in front lying under the bar?
    fn covered(&self) -> bool {
        let strip = RECT { bottom: self.mon.top + self.height(), ..self.mon };
        let front_over = !self.front.is_invalid() && crate::dock::covers(self.front.0 as isize, &strip);
        front_over || any_maximized(self.mon)
    }

    /// Takes the top strip of the main monitor, so maximized windows start below the bar.
    fn place(&mut self) {
        let mon = primary();
        self.scale = crate::macnotif::dpi_scale(mon);
        self.mon = monitor_rect(mon);
        let height = self.height();
        let mut data = self.appbar();
        data.rc = self.mon;
        unsafe {
            // A bar that hides leaves the whole screen to the windows.
            if self.mode != Mode::Off {
                if std::mem::take(&mut self.registered) {
                    SHAppBarMessage(ABM_REMOVE, &mut data);
                }
            } else if !self.registered {
                self.registered = SHAppBarMessage(ABM_NEW, &mut data) != 0;
                if !self.registered {
                    crate::warn!("top bar could not reserve its space on the desktop");
                }
            }
            data.uEdge = ABE_TOP;
            data.rc = RECT { bottom: self.mon.top + height, ..self.mon };
            if self.registered {
                SHAppBarMessage(ABM_QUERYPOS, &mut data);
                data.rc.bottom = data.rc.top + height;
                SHAppBarMessage(ABM_SETPOS, &mut data);
            }
        }
        self.pos = POINT { x: data.rc.left, y: data.rc.top };
    }

    fn appbar(&self) -> APPBARDATA {
        APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: self.hwnd, uCallbackMessage: WM_APPBAR, ..Default::default() }
    }

    /// Explorer started again and knows nothing of the bar any more.
    pub fn explorer_restarted(&mut self) {
        self.registered = false;
        self.replace();
    }

    fn replace(&mut self) {
        self.place();
        self.shoot();
        self.render();
    }

    /// Another window came to the front.
    pub fn foreground_changed(&mut self) {
        // `None`: the taskbar, a menu or one of Lumen's own windows; the name stays.
        let Some(desktop) = crate::app::desktop_in_front() else { return };
        let window = unsafe { GetForegroundWindow() };
        let name = if desktop { "Desktop".into() } else { status::app_name(window) };
        self.front = if desktop { HWND::default() } else { window };
        let native = appmenu::titles(self.front);
        if name != self.state.app || native != self.state.native {
            self.dropdown.close();
            self.state.app = name;
            self.state.native = native;
            self.render();
        }
    }

    fn tick(&mut self) {
        let hide = crate::fullscreen::any();
        if hide {
            if !self.hidden {
                self.hidden = true;
                self.dropdown.close();
                self.settle(self.out.round());
                self.show(false);
            }
            return;
        }
        let next = State { app: self.state.app.clone(), off: self.state.off, native: appmenu::titles(self.front), ..status::sample(&mut self.speaker) };
        let changed = next != self.state;
        self.state = next;
        let was_hidden = std::mem::take(&mut self.hidden);
        if was_hidden && self.shown {
            self.shoot();
        }
        if changed || was_hidden {
            self.render();
        }
        if was_hidden && self.shown {
            self.show(true);
        }
    }

    fn render(&mut self) {
        if self.hidden {
            return;
        }
        let width = (self.mon.right - self.mon.left) as f32 / self.scale;
        let fonts = &mut self.fonts;
        // The zone whose menu is open stays lit.
        let lit = match self.dropdown.menu() {
            Some(menu) => self.spans.iter().map(|s| s.zone).find(|&z| menu_of(z) == Some(menu)),
            None => self.hover,
        };
        let (mut scene, spans) = bar::layout(&self.state, width, lit, &mut |t, s| fonts.measure(t, s));
        Look::paint(&mut scene, bar::BACKGROUND, self.look.background(self.state.solid));
        // Added after the recolouring, which would turn the white dark on a light bar. It goes
        // just above the background, under the words.
        let glass = self.look.glass(width, bar::HEIGHT, self.state.solid);
        let above_background = 1.min(scene.items.len());
        scene.items.splice(above_background..above_background, glass);
        if self.glazed {
            scene.items.insert(0, Item::Glass { x: 0.0, y: 0.0, w: width, h: bar::HEIGHT, radius: 0.0, alpha: 1.0 });
        }
        self.spans = spans;
        let at = self.at();
        if let Err(e) = self.surface.present(self.hwnd, &mut self.fonts, &scene, self.scale, at, 255) {
            crate::warn!("top bar could not be drawn: {e}");
        }
    }

    fn set_hover(&mut self, hover: Option<Zone>) {
        if hover != self.hover {
            self.hover = hover;
            self.render();
        }
    }

    fn zone_under(&self, lp: LPARAM) -> Option<Zone> {
        let x = (lp.0 & 0xFFFF) as u16 as i16;
        bar::zone_at(&self.spans, f32::from(x) / self.scale)
    }

    /// The zone's place on the screen, in pixels.
    fn screen_rect(&self, zone: Zone) -> Option<RECT> {
        let span = self.spans.iter().find(|s| s.zone == zone)?;
        let left = self.pos.x + (span.x * self.scale) as i32;
        Some(RECT { left, top: self.pos.y, right: left + (span.w * self.scale) as i32, bottom: self.pos.y + (bar::HEIGHT * self.scale).ceil() as i32 })
    }

    fn click(&mut self, zone: Zone) {
        if zone == Zone::Tray {
            if let Some(at) = self.screen_rect(zone) {
                crate::dock::open_tray_below(at, self.mon);
            }
            return;
        }
        match flyout(zone) {
            Some(Act::Keys(keys)) => crate::dock::press_keys(keys),
            Some(Act::Open(target)) => open_target(target),
            _ => {}
        }
    }

    pub fn set_launchpad(&mut self, available: bool) {
        self.launchpad = available;
    }

    fn context(&self) -> Context {
        let window = !self.front.is_invalid();
        Context {
            app: self.state.app.clone(),
            window,
            zoomed: window && unsafe { IsZoomed(self.front) }.as_bool(),
            user: std::env::var("USERNAME").unwrap_or_default(),
            windows: open::list(self.front),
            launchpad: self.launchpad,
        }
    }

    fn open(&mut self, menu: Menu, anchor: RECT) {
        let lines = match menu {
            Menu::Native(position) => appmenu::lines(self.front, position),
            _ => menus::lines(menu, &self.context()),
        };
        self.show_menu(menu, anchor, lines);
    }

    fn show_menu(&mut self, menu: Menu, anchor: RECT, lines: Vec<menus::Line>) {
        let bar = RECT { left: self.mon.left, top: anchor.top, right: self.mon.right, bottom: anchor.bottom };
        let place = Place { owner: self.hwnd, anchor, side: Side::Below, keep: bar, screen: self.mon, scale: self.scale };
        self.dropdown.show(&mut self.fonts, menu, lines, place);
        self.last_menu = Some(menu);
        self.render();
    }

    /// Fills the panel again where it was, after a submenu line closed it.
    fn reopen(&mut self, lines: impl FnOnce(HWND, u8) -> Vec<menus::Line>) {
        let Some(Menu::Native(title)) = self.last_menu else { return };
        let Some(anchor) = self.screen_rect(Zone::Menu(title)) else { return };
        let lines = lines(self.front, title);
        self.show_menu(Menu::Native(title), anchor, lines);
    }

    fn close_menu(&mut self) {
        if self.dropdown.menu().is_some() {
            self.dropdown.close();
            self.render();
        }
    }

    /// Opens the menu of `zone`; returns false for a zone without one.
    fn open_zone(&mut self, zone: Zone) -> bool {
        let (Some(menu), Some(anchor)) = (menu_of(zone), self.screen_rect(zone)) else { return false };
        self.open(menu, anchor);
        true
    }

    fn key(&mut self, key: Key) -> Option<Out> {
        match key {
            Key::Close => self.close_menu(),
            Key::Letter(c) => self.dropdown.jump(&mut self.fonts, c),
            Key::Up | Key::Down => self.dropdown.step(&mut self.fonts, key == Key::Down),
            Key::Left | Key::Right => {
                let open = self.dropdown.menu()?;
                let zones: Vec<Zone> = self.spans.iter().map(|s| s.zone).filter(|&z| menu_of(z).is_some()).collect();
                let at = zones.iter().position(|&z| menu_of(z) == Some(open))?;
                let next = (at + if key == Key::Right { 1 } else { zones.len() - 1 }) % zones.len();
                self.open_zone(zones[next]);
            }
            Key::Choose => {
                let act = self.dropdown.choose_highlighted()?;
                self.render();
                return self.act(act);
            }
        }
        None
    }

    fn act(&mut self, act: Act) -> Option<Out> {
        // A click on the bar leaves the focus alone, but Lumen's own windows may hold it.
        if !self.front.is_invalid() && unsafe { GetForegroundWindow() } != self.front && !unsafe { SetForegroundWindow(self.front) }.as_bool() {
            crate::warn!("the window could not be brought back to the front");
        }
        let tell = |command: u32| {
            if let Err(e) = unsafe { PostMessageW(self.front, WM_SYSCOMMAND, WPARAM(command as usize), LPARAM(0)) } {
                crate::warn!("the window could not be told: {e}");
            }
        };
        match act {
            Act::Keys([VK_LWIN]) => crate::dock::press_win(None),
            Act::Keys(keys) => crate::dock::press_keys(keys),
            Act::Minimize if crate::reach::out_of_reach(self.front) => crate::reach::show(self.front, Verb::Minimize),
            Act::Minimize => tell(SC_MINIMIZE),
            Act::Zoom if crate::reach::out_of_reach(self.front) => {
                let verb = if unsafe { IsZoomed(self.front) }.as_bool() { Verb::Restore } else { Verb::Maximize };
                crate::reach::show(self.front, verb);
            }
            Act::Zoom => tell(if unsafe { IsZoomed(self.front) }.as_bool() { SC_RESTORE } else { SC_MAXIMIZE }),
            Act::Close if crate::reach::out_of_reach(self.front) => crate::reach::close(self.front),
            Act::Close => tell(SC_CLOSE),
            Act::QuitApp => quit_app(self.front),
            Act::Activate(id) => open::activate(id),
            Act::MinimizeAll => open::minimize_all(),
            Act::ShowAll => open::show_all(),
            Act::Open(target) => open_target(target),
            Act::Power(cmd) => return Some(Out::Power(cmd)),
            Act::App(out) => return Some(out),
            Act::Command(id) => {
                if let Err(e) = unsafe { PostMessageW(self.front, WM_COMMAND, WPARAM(id as usize), LPARAM(0)) } {
                    crate::warn!("the app could not be given its menu command: {e}");
                }
            }
            Act::Submenu(menu, position) => self.reopen(|front, back| appmenu::submenu(front, menu, position, back)),
            Act::Title(position) => {
                self.open_zone(Zone::Menu(position));
            }
        }
        None
    }

    pub fn handle(&mut self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<Out> {
        let y = i32::from((lp.0 >> 16) as u16 as i16);
        if hwnd != self.hwnd {
            // The open menu's own window.
            match msg {
                WM_MOUSEMOVE => {
                    track_leave(hwnd);
                    self.dropdown.hover(&mut self.fonts, Some(y));
                }
                WM_MOUSE_LEFT => self.dropdown.hover(&mut self.fonts, None),
                WM_LBUTTONUP | WM_RBUTTONUP => {
                    if let Some(act) = self.dropdown.choose(y) {
                        self.render();
                        return self.act(act);
                    }
                }
                _ => {}
            }
            return None;
        }
        match msg {
            WM_TIMER => match wp.0 {
                TIMER_HIDE => self.look(),
                TIMER_GLASS => self.refresh_glass(),
                _ => self.tick(),
            },
            WM_SLIDE => self.slide(),
            WM_DISPLAYCHANGE | WM_DPICHANGED => {
                self.dropdown.close();
                self.replace();
            }
            WM_APPBAR if wp.0 as u32 == ABN_POSCHANGED => self.replace(),
            // The wallpaper or the colour scheme may be another one now.
            WM_SETTINGCHANGE => self.watched.forget(),
            WM_MOUSEMOVE => {
                track_leave(self.hwnd);
                let zone = self.zone_under(lp);
                self.set_hover(zone);
                // With a menu open, sliding along the bar opens the next one.
                if let (Some(open), Some(zone)) = (self.dropdown.menu(), zone) {
                    if menu_of(zone).is_some_and(|m| m != open) {
                        self.open_zone(zone);
                    }
                }
            }
            WM_MOUSE_LEFT => self.set_hover(None),
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let zone = self.zone_under(lp);
                let open = self.dropdown.menu();
                // A second press on the open menu's title closes it, as does one beside the titles.
                let again = open.is_some() && zone.and_then(menu_of) == open;
                if again || !zone.is_some_and(|z| self.open_zone(z)) {
                    self.close_menu();
                }
            }
            WM_LBUTTONUP => {
                if let Some(zone) = self.zone_under(lp) {
                    self.click(zone);
                }
            }
            WM_RBUTTONUP => {
                let mut at = POINT::default();
                match unsafe { GetCursorPos(&mut at) } {
                    Ok(()) => {
                        let height = (bar::HEIGHT * self.scale).ceil() as i32;
                        self.open(Menu::Bar, RECT { left: at.x, top: self.pos.y, right: at.x + 1, bottom: self.pos.y + height });
                    }
                    Err(e) => crate::warn!("top bar menu has nowhere to open: {e}"),
                }
            }
            WM_HOTKEY => return self.key(dropdown::key_of(wp.0)?),
            dropdown::WM_DISMISS => self.close_menu(),
            _ => {}
        }
        None
    }
}

/// A maximized window the user can see on the screen at `mon`.
fn any_maximized(mon: RECT) -> bool {
    let mut find = (mon, false);
    // An error also means the search stopped early, which is how it says it found one.
    let _ = unsafe { EnumWindows(Some(maximized), LPARAM(std::ptr::from_mut(&mut find) as isize)) };
    find.1
}

unsafe extern "system" fn maximized(window: HWND, lp: LPARAM) -> BOOL {
    // SAFETY: `lp` is the pair `any_maximized` passed, alive for the whole enumeration.
    let find = &mut *(lp.0 as *mut (RECT, bool));
    if !IsZoomed(window).as_bool() || !crate::dock::covers(window.0 as isize, &find.0) {
        return true.into();
    }
    // A window on another virtual desktop is "visible" but cloaked.
    let mut cloaked = 0u32;
    let asked = DwmGetWindowAttribute(window, DWMWA_CLOAKED, std::ptr::from_mut(&mut cloaked).cast(), std::mem::size_of::<u32>() as u32);
    find.1 = asked.is_err() || cloaked == 0;
    (!find.1).into()
}

/// Which menu a part of the bar opens.
fn menu_of(zone: Zone) -> Option<Menu> {
    Some(match zone {
        Zone::Start => Menu::Logo,
        Zone::App => Menu::App,
        Zone::File => Menu::File,
        Zone::Edit => Menu::Edit,
        Zone::View => Menu::View,
        Zone::Window => Menu::Window,
        Zone::Help => Menu::Help,
        Zone::Menu(position) => Menu::Native(position),
        _ => return None,
    })
}

fn track_leave(hwnd: HWND) {
    let mut track = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
    if let Err(e) = unsafe { TrackMouseEvent(&mut track) } {
        crate::warn!("top bar cannot see the mouse leave: {e}");
    }
}

/// Asks every window of the app that owns `front` to close.
fn quit_app(front: HWND) {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(front, Some(&mut pid)) };
    // Store apps share one host program, so only the window in front is theirs for certain.
    let shared = crate::launcher::shell::process_image(pid).is_some_and(|exe| exe.to_lowercase().ends_with(r"\applicationframehost.exe"));
    let mut windows = (pid, vec![front]);
    if !shared {
        if let Err(e) = unsafe { EnumWindows(Some(of_process), LPARAM(std::ptr::from_mut(&mut windows) as isize)) } {
            crate::warn!("the app's other windows could not be listed: {e}");
        }
    }
    // Without the helper, one prompt is enough: ending the program closes all its windows.
    if crate::reach::out_of_reach(front) && !crate::reach::has_helper() {
        return crate::reach::close(front);
    }
    for window in windows.1 {
        crate::reach::close(window);
    }
}

unsafe extern "system" fn of_process(window: HWND, lp: LPARAM) -> BOOL {
    // SAFETY: `lp` is the pair `quit_app` passed, alive for the whole enumeration.
    let found = &mut *(lp.0 as *mut (u32, Vec<HWND>));
    let mut pid = 0u32;
    GetWindowThreadProcessId(window, Some(&mut pid));
    if pid == found.0 && IsWindowVisible(window).as_bool() && !found.1.contains(&window) {
        found.1.push(window);
    }
    true.into()
}

impl Drop for TopBar {
    fn drop(&mut self) {
        unsafe {
            if self.registered {
                SHAppBarMessage(ABM_REMOVE, &mut self.appbar());
            }
            if let Err(e) = DestroyWindow(self.hwnd) {
                crate::warn!("top bar window could not be closed: {e}");
            }
        }
    }
}

/// Draws one of the bar's menus, named like its title ("logo", "file"), without a window.
pub fn menu_snapshot(cfg: &TopBarConfig, app: &str, name: &str) -> Result<(u32, u32, Vec<u8>)> {
    let menu = match name.to_lowercase().as_str() {
        "logo" => Menu::Logo,
        "app" => Menu::App,
        "file" => Menu::File,
        "edit" => Menu::Edit,
        "view" => Menu::View,
        "window" => Menu::Window,
        "help" => Menu::Help,
        _ => Menu::Bar,
    };
    let context = Context { app: app.into(), window: true, zoomed: false, user: std::env::var("USERNAME").unwrap_or_default(), windows: Vec::new(), launchpad: true };
    let mut surface = LayeredSurface::new()?;
    let mut fonts = Fonts::new()?;
    let (scene, _) = dropdown::painted(cfg.look(), &menus::lines(menu, &context), Some(0), &mut |t, s| fonts.measure(t, s));
    surface.render_pixels(&mut fonts, &scene, crate::macnotif::dpi_scale(primary()))
}

/// Draws the bar for the main monitor without creating a window.
pub fn snapshot(cfg: &TopBarConfig, app: &str) -> Result<(u32, u32, Vec<u8>)> {
    let mon = primary();
    let scale = crate::macnotif::dpi_scale(mon);
    let rect = monitor_rect(mon);
    let mut surface = LayeredSurface::new()?;
    let mut fonts = Fonts::new()?;
    let off = bar::Off::new(cfg);
    let state = State { app: app.into(), off, ..status::sample(&mut status::Speaker::default()) };
    let (mut scene, _) = bar::layout(&state, (rect.right - rect.left) as f32 / scale, None, &mut |t, s| fonts.measure(t, s));
    Look::paint(&mut scene, bar::BACKGROUND, cfg.look().background(state.solid));
    surface.render_pixels(&mut fonts, &scene, scale)
}

fn primary() -> HMONITOR {
    unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) }
}

fn monitor_rect(mon: HMONITOR) -> RECT {
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if unsafe { GetMonitorInfoW(mon, &mut info) }.as_bool() {
        info.rcMonitor
    } else {
        RECT { left: 0, top: 0, right: 1920, bottom: 1080 }
    }
}

/// The Windows flyout or page a click on `zone` brings out, for the zones without a menu.
fn flyout(zone: Zone) -> Option<Act> {
    Some(match zone {
        Zone::Wifi | Zone::Controls | Zone::Volume | Zone::Battery => Act::Keys(&[VK_LWIN, VK_A]),
        Zone::Clock => Act::Keys(&[VK_LWIN, VK_N]),
        Zone::Search => Act::Keys(&[VK_LWIN, VK_S]),
        Zone::Snap => Act::Keys(&[VK_LWIN, VK_Z]),
        Zone::Privacy => Act::Open("ms-settings:privacy"),
        _ => return None,
    })
}

fn open_target(target: &str) {
    if !crate::launcher::shell::execute("open", target, "", None) {
        crate::warn!("could not open {target}");
    }
}

unsafe fn create_window() -> Result<HWND> {
    let instance = GetModuleHandleW(None)?;
    let class = WNDCLASSEXW { cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(wndproc), hInstance: instance.into(), lpszClassName: CLASS, hCursor: LoadCursorW(None, IDC_ARROW)?, ..Default::default() };
    // Registering twice (module toggled off and on) fails harmlessly.
    RegisterClassExW(&class);
    let ex = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST;
    CreateWindowExW(ex, CLASS, w!("Lumen Top Bar"), WS_POPUP, 0, 0, 1, 1, None, None, instance, None)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_TIMER | WM_MOUSEMOVE | WM_MOUSE_LEFT | WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP | WM_RBUTTONUP | WM_HOTKEY | dropdown::WM_DISMISS | WM_APPBAR | WM_SLIDE => {
            crate::app::topbar_message(hwnd, msg, wp, lp);
            LRESULT(0)
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED => {
            crate::app::topbar_message(hwnd, msg, wp, lp);
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// The bar by itself, for trying a build beside an installed Lumen. Runs until standard input
/// ends or the bar's own Quit is chosen.
pub fn stand_alone(cfg: &TopBarConfig) {
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, GetForegroundWindow, GetMessageW, PostThreadMessageW, MSG, WM_QUIT};
    /// How often the bar looks which app is in front; the full app is told by Windows.
    const LOOK_MS: u32 = 100;
    unsafe {
        // Each fails only when already set up, which does no harm.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let mut bar = match TopBar::create(&cfg.autohide) {
        Ok(bar) => bar,
        Err(e) => return crate::error!("top bar could not start: {e}"),
    };
    bar.set_look(cfg, &IslandConfig::default());
    let thread = unsafe { GetCurrentThreadId() };
    std::thread::spawn(move || {
        // An error ends the input just as its end does.
        let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
        if let Err(e) = unsafe { PostThreadMessageW(thread, WM_QUIT, None, None) } {
            crate::warn!("top bar could not be told to stop: {e}");
        }
    });
    unsafe {
        SetTimer(None, 0, LOOK_MS, None);
    }
    let mut front = HWND::default();
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        match bar.handle(msg.hwnd, msg.message, msg.wParam, msg.lParam) {
            Some(Out::Power(cmd)) => power(cmd),
            Some(Out::QuitBar | Out::QuitLumen) => return,
            Some(other) => println!("{other:?}"),
            None => {}
        }
        unsafe { DispatchMessageW(&msg) };
        let now = unsafe { GetForegroundWindow() };
        if now != front {
            front = now;
            bar.foreground_changed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_status_buttons_bring_out_windows_flyouts() {
        assert_eq!(flyout(Zone::Wifi), Some(Act::Keys(&[VK_LWIN, VK_A])));
        assert_eq!(flyout(Zone::Controls), Some(Act::Keys(&[VK_LWIN, VK_A])));
        // Zones with a menu of their own bring out nothing else.
        for zone in [Zone::Start, Zone::App, Zone::File, Zone::Edit, Zone::View, Zone::Window, Zone::Help] {
            assert_eq!(flyout(zone), None, "{zone:?}");
            assert!(menu_of(zone).is_some(), "{zone:?}");
        }
    }

    /// `cargo test --release -p lumen -- --ignored --nocapture top_bar_cost`
    #[test]
    #[ignore = "prints timings; reads this machine's status and needs no window"]
    fn top_bar_cost() {
        const ROUNDS: u32 = 200;
        unsafe {
            windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED).ok().expect("COM");
        }
        let before = crate::dock::tests::usage().1;
        let mut surface = LayeredSurface::new().expect("surface");
        let mut fonts = Fonts::new().expect("fonts");
        let mut speaker = status::Speaker::default();
        let mut state = status::sample(&mut speaker);
        let sampling = std::time::Instant::now();
        for _ in 0..ROUNDS {
            state = status::sample(&mut speaker);
        }
        println!("tick (read status): {:?}", sampling.elapsed() / ROUNDS);
        let drawing = std::time::Instant::now();
        for _ in 0..ROUNDS {
            let (scene, _) = bar::layout(&state, 1536.0, Some(Zone::Clock), &mut |t, s| fonts.measure(t, s));
            surface.render_pixels(&mut fonts, &scene, 1.25).expect("render");
        }
        println!("redraw: {:?}", drawing.elapsed() / ROUNDS);
        let added = crate::dock::tests::usage().1.saturating_sub(before);
        println!("memory: {:.1} MB private for the bar", added as f32 / (1024.0 * 1024.0));
    }

    /// `cargo test -p lumen -- --ignored top_bar_live`
    #[test]
    #[ignore = "shows the top bar on screen for 45 seconds"]
    fn top_bar_live() {
        use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
        const SHOWN: std::time::Duration = std::time::Duration::from_secs(45);
        unsafe {
            // Already set when another test ran first in this process.
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED).ok().expect("COM");
        }
        let mut bar = TopBar::create("off").expect("top bar");
        let start = std::time::Instant::now();
        while start.elapsed() < SHOWN {
            let mut msg = MSG::default();
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                // No app here to route the messages, so the bar gets them directly.
                if let Some(out) = bar.handle(msg.hwnd, msg.message, msg.wParam, msg.lParam) {
                    println!("asked for {out:?}");
                }
                unsafe { DispatchMessageW(&msg) };
            }
            bar.foreground_changed();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}
