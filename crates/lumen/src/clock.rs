//! Desktop clock module: renders a Rainmeter skin (Summit\Time by default) natively.
//!
//! The window is layered, click-through, never activates, stays at the bottom of the
//! z-order, and is redrawn only when the displayed text can change (once a minute for
//! Summit\Time), so it costs nothing between ticks.

use std::path::PathBuf;

use windows::core::{w, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_CONTROL};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;

use crate::config::ClockConfig;
use crate::gfx::{font_cache_dir, physical_size, Fonts, LayeredSurface};
use crate::rainmeter::skin::{Hit, Item, Overrides, Scene, Skin};
use crate::rainmeter::Install;

pub struct Clock {
    hwnd: HWND,
    skin: Option<Skin>,
    fonts: Fonts,
    surface: LayeredSurface,
    skins_root: Option<PathBuf>,
    rel: String,
    /// Position in skin (96-DPI) pixels, as Rainmeter stores it.
    pos: POINT,
    alpha: u8,
    /// Text of the last drawn frame; identical frames are not redrawn.
    last_key: String,
    shown: bool,
    cfg: ClockConfig,
    moving: bool,
    /// The last skin read failed; retried on every tick until it works.
    load_failed: bool,
    /// Mouse regions of the last drawn frame (scene units) and the scale they are drawn at.
    hits: Vec<Hit>,
    hit_scale: f32,
    /// Index into `hits` of the region the pointer is over.
    over: Option<usize>,
    /// Window corner minus skin corner, in screen pixels: content left of or above the skin's
    /// own 0,0 makes the window start earlier without moving the skin.
    offset: POINT,
}

impl Clock {
    /// One window for one skin. `skins_path` overrides where Rainmeter's Skins folder is.
    pub fn create(cfg: &ClockConfig, skins_path: &str) -> Result<Self> {
        let install = Install::locate();
        let skins_root = if skins_path.is_empty() { install.skins.clone() } else { Some(PathBuf::from(skins_path)) };
        let config_name = config_name(&cfg.skin);
        let saved = install.window_pos(&config_name);
        let pos = POINT { x: cfg.x.or(saved.map(|p| p.0)).unwrap_or(100), y: cfg.y.or(saved.map(|p| p.1)).unwrap_or(100) };
        let alpha = rainmeter_alpha(&install, &config_name);

        let hwnd = unsafe { create_window(pos)? };
        let mut clock = Self {
            hwnd,
            skin: None,
            fonts: Fonts::new()?,
            surface: LayeredSurface::new()?,
            skins_root,
            rel: cfg.skin.clone(),
            pos,
            alpha,
            last_key: String::new(),
            shown: false,
            cfg: cfg.clone(),
            moving: false,
            load_failed: false,
            hits: Vec::new(),
            hit_scale: 1.0,
            over: None,
            offset: POINT::default(),
        };
        clock.reload();
        Ok(clock)
    }

    /// (Re)reads the skin and its fonts from disk. Failures leave the clock hidden and logged.
    pub fn reload(&mut self) {
        self.last_key.clear();
        let Some(root) = &self.skins_root else {
            crate::error!("Rainmeter Skins folder not found; clock disabled until it exists");
            self.skin = None;
            return;
        };
        match Skin::load(root, &self.rel, &overrides(&self.cfg)) {
            Ok(skin) => {
                let root_name = self.rel.split(['\\', '/']).next().unwrap_or("skin").to_string();
                self.fonts.load_dir(&skin.fonts_dir, &font_cache_dir(&root_name));
                crate::info!("loaded skin {}", skin.file.display());
                self.skin = Some(skin);
            }
            Err(e) => {
                // A failed read (OneDrive syncing the file, an editor mid-save) must not take
                // the clock away: keep showing the last good skin and try again on the next tick.
                if !self.load_failed {
                    crate::warn!("could not read the skin, will keep retrying: {e}");
                }
                self.load_failed = true;
                return;
            }
        }
        self.load_failed = false;
    }

    pub fn scene(&mut self) -> Option<Scene> {
        let skin = self.skin.as_ref()?;
        let now = unsafe { GetLocalTime() };
        let fonts = &mut self.fonts;
        let mut scene = skin.layout(&now, &mut |text, style| fonts.measure(text, style));
        scene.grow_to_ink(&mut |text, style| fonts.ink(text, style));
        if self.moving {
            // A visible frame while dragging, so the clock is easy to grab.
            let (w, h) = (scene.width as f32, scene.height as f32);
            scene.items.insert(0, Item::Rect { x: 1.0, y: 1.0, w: w - 2.0, h: h - 2.0, radius: 10.0, fill: [1.0, 1.0, 1.0, 0.10], stroke: [1.0, 1.0, 1.0, 0.6], stroke_width: 1.5 });
        }
        Some(scene)
    }

    /// New settings from the settings window. Returns true if the skin must be re-read.
    pub fn apply_config(&mut self, cfg: &ClockConfig) {
        let reread = overrides(cfg) != overrides(&self.cfg);
        let moved = cfg.x != self.cfg.x || cfg.y != self.cfg.y;
        self.cfg = cfg.clone();
        if moved {
            if let (Some(x), Some(y)) = (cfg.x, cfg.y) {
                self.pos = POINT { x, y };
            } else {
                let install = Install::locate();
                if let Some((x, y)) = install.window_pos(&config_name(&self.rel)) {
                    self.pos = POINT { x, y };
                }
            }
        }
        if reread {
            self.reload();
        }
        self.last_key.clear();
    }

    /// Move mode: the clock takes mouse input so it can be dragged.
    pub fn set_moving(&mut self, on: bool) {
        self.moving = on;
        unsafe {
            let ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32;
            let ex = ex & !WS_EX_TRANSPARENT.0;
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, ex as isize);
        }
        self.set_flag(FLAG_MOVING, on);
        self.place();
        self.last_key.clear();
    }

    /// Show Desktop (Win+D) brings the desktop itself to the front, which would cover a
    /// bottom-most window. While the desktop has focus the clock sits directly above it, and
    /// drops back to the bottom as soon as a window is used. It never rises above a window
    /// that is still in front of the desktop (a plain click on the wallpaper).
    pub fn set_desktop_in_front(&mut self, on: bool) {
        if !on && !self.flag(FLAG_RAISED) {
            return;
        }
        self.set_flag(FLAG_RAISED, on);
        if !self.moving {
            self.place();
        }
    }

    pub fn desktop_in_front(&self) -> bool {
        self.flag(FLAG_RAISED)
    }

    /// Puts the skin back where it belongs after Explorer has reordered its windows. A desktop
    /// that ended up over the skin (Show Desktop without a focus change we saw) would hide it
    /// completely, so it is lifted back above.
    pub fn settle(&mut self) {
        if !self.shown || self.moving {
            return;
        }
        if self.flag(FLAG_RAISED) {
            self.place();
        } else if covered_by_desktop(self.hwnd) {
            crate::info!("skin was behind the desktop, lifting it");
            self.set_desktop_in_front(true);
        }
    }

    /// Puts the window where its state says it belongs in the z-order.
    pub fn place(&self) {
        let z = |after: HWND| unsafe {
            let _ = SetWindowPos(self.hwnd, after, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
        };
        if self.moving {
            z(HWND_TOPMOST);
            return;
        }
        if is_topmost(self.hwnd) {
            z(HWND_NOTOPMOST);
        }
        if !self.flag(FLAG_RAISED) {
            z(HWND_BOTTOM);
        } else if let Some(after) = slot_above_desktop(self.hwnd) {
            z(after);
        }
    }

    fn flag(&self, f: isize) -> bool {
        unsafe { GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) & f != 0 }
    }

    fn set_flag(&self, f: isize, on: bool) {
        unsafe {
            let v = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA);
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, if on { v | f } else { v & !f });
        }
    }

    pub fn moving(&self) -> bool {
        self.moving
    }

    /// The skin this window shows, as `Config\\File.ini`.
    pub fn rel(&self) -> &str {
        &self.rel
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Meters and measures the skin uses that Lumen can't draw yet.
    pub fn unsupported(&self) -> Vec<String> {
        self.skin.as_ref().map(|s| s.unsupported.clone()).unwrap_or_default()
    }

    /// Snap onto the shared grid while dragging (see `snap_axis`).
    pub fn set_grid(&mut self, on: bool) {
        self.set_flag(FLAG_GRID, on);
    }

    /// After a drag: reads where the window ended up, in skin pixels.
    pub fn read_position(&mut self) -> (i32, i32) {
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut r);
        }
        let scale = display_scale();
        let (x, y) = (r.left - self.offset.x, r.top - self.offset.y);
        self.pos = POINT { x: (x as f32 / scale).round() as i32, y: (y as f32 / scale).round() as i32 };
        (self.pos.x, self.pos.y)
    }

    /// Redraws if the visible text changed (or `force`). Returns ms until the next tick.
    pub fn tick(&mut self, force: bool) -> u32 {
        // Skins can be raised above windows; nothing may stay on screen or draw over a game.
        if crate::fullscreen::any() {
            self.hide();
            self.last_key.clear();
            return FULLSCREEN_POLL_MS;
        }
        if self.skin.as_ref().is_some_and(|s| s.changed_on_disk()) {
            crate::info!("skin changed on disk, reloading");
            self.reload();
        } else if (self.skin.is_none() && self.skins_root.is_some()) || self.load_failed {
            self.reload();
        }
        let Some(scene) = self.scene() else {
            self.hide();
            return 5_000;
        };
        // A timer redraw mid-drag must not yank the window back to its old spot.
        if self.moving && self.shown {
            self.read_position();
        }
        self.settle();
        let display = display_scale();
        let scale = display * self.cfg.size.clamp(0.3, 4.0);
        self.set_hits(&scene, scale);
        let alpha = (self.alpha as f32 * self.cfg.opacity.clamp(0.1, 1.0)).round() as u8;
        let key = format!("{scale}|{alpha}|{}|{}", self.moving, scene_key(&scene));
        if force || key != self.last_key {
            let screen = self.keep_on_screen(&scene, scale, display);
            match self.surface.present(self.hwnd, &mut self.fonts, &scene, scale, screen, alpha) {
                Ok(()) => {
                    self.last_key = key;
                    self.show();
                }
                Err(e) => {
                    crate::error!("clock render failed: {e}");
                    self.last_key.clear();
                    return 5_000;
                }
            }
        }
        self.next_delay()
    }

    fn set_hits(&mut self, scene: &Scene, scale: f32) {
        let rects = scene.hits.iter().map(|h| [h.x * scale, h.y * scale, (h.x + h.w) * scale, (h.y + h.h) * scale]).collect();
        if let Ok(mut r) = hit_rects().lock() {
            r.insert(self.hwnd.0 as isize, rects);
        }
        if self.hits.len() != scene.hits.len() {
            self.over = None;
        }
        self.hits = scene.hits.clone();
        self.hit_scale = scale;
    }

    /// A mouse event the window posted: `kind` is one of the `MOUSE_*` codes, x/y client pixels.
    /// Runs the matching actions of the topmost region under the pointer.
    pub fn mouse(&mut self, kind: u8, x: i32, y: i32) {
        let (sx, sy) = (x as f32 / self.hit_scale, y as f32 / self.hit_scale);
        let under = self.hits.iter().rposition(|h| sx >= h.x && sx < h.x + h.w && sy >= h.y && sy < h.y + h.h);
        let find = |hits: &[Hit], i: Option<usize>, key: &str| i.and_then(|i| hits.get(i)).and_then(|h| h.actions.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone()));
        let mut todo: Vec<String> = Vec::new();
        if kind == MOUSE_MOVE || kind == MOUSE_LEAVE {
            let now = if kind == MOUSE_LEAVE { None } else { under };
            let old = self.over;
            if now == old {
                return;
            }
            self.over = now;
            todo.extend(find(&self.hits, old, "MouseLeaveAction"));
            todo.extend(find(&self.hits, now, "MouseOverAction"));
        }
        let key = match kind {
            MOUSE_LDOWN => Some("LeftMouseDownAction"),
            MOUSE_LUP => Some("LeftMouseUpAction"),
            MOUSE_LDBL => Some("LeftMouseDoubleClickAction"),
            MOUSE_RUP => Some("RightMouseUpAction"),
            MOUSE_MUP => Some("MiddleMouseUpAction"),
            MOUSE_WHEEL_UP => Some("MouseScrollUpAction"),
            MOUSE_WHEEL_DOWN => Some("MouseScrollDownAction"),
            _ => None,
        };
        if let Some(key) = key {
            // Without a double-click action the second press counts as a plain click.
            let hit = find(&self.hits, under, key).or_else(|| if kind == MOUSE_LDBL { find(&self.hits, under, "LeftMouseUpAction") } else { None });
            todo.extend(hit);
        }
        if todo.is_empty() {
            return;
        }
        let now = unsafe { GetLocalTime() };
        let mut refresh = false;
        if let Some(skin) = &self.skin {
            for a in &todo {
                refresh |= skin.run_actions(a, &now);
            }
        }
        if refresh {
            self.reload();
        }
        self.tick(true);
    }

    pub fn has_skin(&self) -> bool {
        self.skin.is_some()
    }

    pub fn needs_seconds(&self) -> bool {
        self.skin.as_ref().is_some_and(|s| s.needs_seconds)
    }

    fn next_delay(&self) -> u32 {
        let now = unsafe { GetLocalTime() };
        let ms_into_second = now.wMilliseconds as u32;
        // Land ~40 ms after the boundary so the new minute is definitely visible.
        if self.needs_seconds() {
            1000 - ms_into_second + 40
        } else {
            (59 - now.wSecond as u32) * 1000 + (1000 - ms_into_second) + 40
        }
    }

    /// Screen position for the current scale. Like Rainmeter's KeepOnScreen, a clock that
    /// would land on no monitor (e.g. one was unplugged) is moved onto the primary one.
    fn keep_on_screen(&mut self, scene: &Scene, scale: f32, display: f32) -> POINT {
        let (w, h) = physical_size(scene, scale);
        self.offset = POINT { x: (scene.origin.0 * scale).round() as i32, y: (scene.origin.1 * scale).round() as i32 };
        let screen = POINT { x: (self.pos.x as f32 * display).round() as i32 + self.offset.x, y: (self.pos.y as f32 * display).round() as i32 + self.offset.y };
        unsafe {
            let center = POINT { x: screen.x + w as i32 / 2, y: screen.y + h as i32 / 2 };
            if !MonitorFromPoint(center, MONITOR_DEFAULTTONULL).is_invalid() {
                return screen;
            }
            let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            if !GetMonitorInfoW(mon, &mut info).as_bool() {
                return screen;
            }
            let wa = info.rcWork;
            let x = screen.x.clamp(wa.left, (wa.right - w as i32).max(wa.left));
            let y = screen.y.clamp(wa.top, (wa.bottom - h as i32).max(wa.top));
            crate::warn!("clock was off-screen, moved to {x},{y}");
            self.pos = POINT { x: ((x - self.offset.x) as f32 / display) as i32, y: ((y - self.offset.y) as f32 / display) as i32 };
            POINT { x, y }
        }
    }

    fn show(&mut self) {
        unsafe {
            if !self.shown {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                self.shown = true;
                self.place();
                return;
            }
        }
        // Re-raising on every redraw while moving would cover the Done bar.
        if !self.moving {
            self.place();
        }
    }

    fn hide(&mut self) {
        if self.shown {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.shown = false;
        }
    }

    /// For `--snapshot`: the current frame as premultiplied BGRA.
    pub fn snapshot(&mut self) -> Option<(u32, u32, Vec<u8>)> {
        let scene = self.scene()?;
        self.surface.render_pixels(&mut self.fonts, &scene, display_scale()).ok()
    }
}

impl Drop for Clock {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn is_topmost(hwnd: HWND) -> bool {
    unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 }
}

fn has_class(hwnd: HWND, names: &[&str]) -> bool {
    let mut buf = [0u16; 32];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) }.max(0) as usize;
    names.contains(&String::from_utf16_lossy(&buf[..n]).as_str())
}

/// What `hwnd` must be inserted after to sit directly above the desktop, wherever the desktop
/// is in the z-order. `None` if it is there already (other skins may sit in between).
fn slot_above_desktop(hwnd: HWND) -> Option<HWND> {
    unsafe {
        let mut cur = GetTopWindow(None).ok();
        while let Some(w) = cur {
            if IsWindowVisible(w).as_bool() && !IsIconic(w).as_bool() && has_class(w, &["Progman", "WorkerW"]) {
                break;
            }
            cur = GetWindow(w, GW_HWNDNEXT).ok();
        }
        let above = GetWindow(cur?, GW_HWNDPREV).ok();
        let mut skin = above;
        while let Some(w) = skin.filter(|w| has_class(*w, &["LumenClock"])) {
            if w == hwnd {
                return None;
            }
            skin = GetWindow(w, GW_HWNDPREV).ok();
        }
        // Following a topmost window would make this one topmost as well.
        Some(above.filter(|w| !is_topmost(*w)).unwrap_or(HWND_TOP))
    }
}

/// Is a desktop window over `hwnd` in the z-order?
fn covered_by_desktop(hwnd: HWND) -> bool {
    let mine = window_rect(hwnd);
    let top_down = std::iter::successors(unsafe { GetTopWindow(None).ok() }, |w| unsafe { GetWindow(*w, GW_HWNDNEXT).ok() });
    buried(
        top_down.map(|w| {
            let desktop = unsafe { IsWindowVisible(w).as_bool() && !IsIconic(w).as_bool() } && has_class(w, &["Progman", "WorkerW"]) && overlaps(window_rect(w), mine);
            (w, desktop)
        }),
        hwnd,
    )
}

/// Walking down from the top: a desktop met before `me` lies over it.
fn buried<T: PartialEq>(top_down: impl Iterator<Item = (T, bool)>, me: T) -> bool {
    for (window, desktop) in top_down {
        if window == me {
            return false;
        }
        if desktop {
            return true;
        }
    }
    false
}

fn window_rect(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    // A window that is gone keeps the empty rectangle, which overlaps nothing.
    let _ = unsafe { GetWindowRect(hwnd, &mut r) };
    r
}

fn overlaps(a: RECT, b: RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

fn overrides(cfg: &ClockConfig) -> Overrides {
    let color = crate::theme::parse_hex(&cfg.color).map(|c| {
        let b = |v: f32| (v * 255.0).round() as u8;
        format!("{},{},{}", b(c[0]), b(c[1]), b(c[2]))
    });
    Overrides { hour24: cfg.hour24, color }
}

/// Rainmeter scales skins by the primary display's scaling (125% → 1.25).
pub fn display_scale() -> f32 {
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    unsafe {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let (mut x, mut y) = (96u32, 96u32);
        if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut x, &mut y).is_ok() && x >= 48 {
            x as f32 / 96.0
        } else {
            1.0
        }
    }
}

/// `Summit\Time\Time.ini` → `Summit\Time` (the section name in Rainmeter.ini).
fn config_name(rel: &str) -> String {
    let rel = rel.replace('/', "\\");
    match rel.rfind('\\') {
        Some(i) => rel[..i].to_string(),
        None => rel,
    }
}

fn rainmeter_alpha(install: &Install, config: &str) -> u8 {
    crate::rainmeter::ini::Ini::load(&install.settings)
        .ok()
        .and_then(|ini| ini.section(config).and_then(|s| s.get("AlphaValue")).and_then(|v| v.trim().parse::<u8>().ok()))
        .unwrap_or(255)
}

fn scene_key(scene: &Scene) -> String {
    use crate::rainmeter::skin::Item;
    let mut key = format!("{}x{}@{:?}", scene.width, scene.height, scene.origin);
    for item in &scene.items {
        match item {
            Item::Text { text, x, y, .. } => key.push_str(&format!("|{text}@{x},{y}")),
            Item::Image { path, x, y, w, h, alpha, .. } => {
                key.push_str(&format!("|{path}@{x},{y},{w},{h},{alpha},{:?}", crate::gfx::picture_time(path)));
            }
            // Bars grow and shrink without any text changing.
            Item::Rect { x, y, w, h, .. } => key.push_str(&format!("|r{x},{y},{w},{h}")),
            Item::Line { x1, y1, x2, y2, .. } => key.push_str(&format!("|l{x1},{y1},{x2},{y2}")),
            _ => {}
        }
    }
    key
}

pub const MOUSE_LDOWN: u8 = 0;
pub const MOUSE_LUP: u8 = 1;
pub const MOUSE_RUP: u8 = 2;
pub const MOUSE_MUP: u8 = 3;
pub const MOUSE_MOVE: u8 = 4;
pub const MOUSE_LEAVE: u8 = 5;
pub const MOUSE_WHEEL_UP: u8 = 6;
pub const MOUSE_WHEEL_DOWN: u8 = 7;
pub const MOUSE_LDBL: u8 = 8;

type HitMap = std::sync::Mutex<std::collections::HashMap<isize, Vec<[f32; 4]>>>;

/// Mouse regions per skin window in window pixels, read by the stateless wndproc.
fn hit_rects() -> &'static HitMap {
    static R: std::sync::OnceLock<HitMap> = std::sync::OnceLock::new();
    R.get_or_init(Default::default)
}

fn over_hit(hwnd: HWND, x: i32, y: i32) -> bool {
    let (x, y) = (x as f32, y as f32);
    hit_rects().try_lock().is_ok_and(|r| r.get(&(hwnd.0 as isize)).is_some_and(|v| v.iter().any(|b| x >= b[0] && x < b[2] && y >= b[1] && y < b[3])))
}

/// Tells the app a mouse event happened; it runs the actions on the main thread.
unsafe fn post_mouse(hwnd: HWND, kind: u8, x: i32, y: i32) {
    if let Ok(app) = FindWindowW(w!("LumenApp"), None) {
        let packed = kind as isize | ((x as i16 as u16 as isize) << 8) | ((y as i16 as u16 as isize) << 24);
        let _ = PostMessageW(app, crate::app::WM_SKIN_MOUSE, WPARAM(hwnd.0 as usize), LPARAM(packed));
    }
}

unsafe fn create_window(pos: POINT) -> Result<HWND> {
    let instance = GetModuleHandleW(None)?;
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wndproc),
        hInstance: instance.into(),
        lpszClassName: w!("LumenClock"),
        style: CS_DBLCLKS,
        ..Default::default()
    };
    // Registering twice (module toggled off and on) fails harmlessly.
    RegisterClassExW(&class);
    let ex = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
    CreateWindowExW(ex, w!("LumenClock"), w!("Lumen Clock"), WS_POPUP, pos.x, pos.y, 1, 1, None, None, instance, None)
}

/// Window flags kept in GWLP_USERDATA, so the window procedure needs no module state.
/// How often a hidden skin checks whether the fullscreen app is gone.
const FULLSCREEN_POLL_MS: u32 = 500;
const FLAG_MOVING: isize = 1;
const FLAG_RAISED: isize = 2;

const FLAG_GRID: isize = 4;

/// Grid cell and edge margin, in skin (96-DPI) pixels.
pub const GRID: f32 = 40.0;
pub const EDGE_MARGIN: f32 = 24.0;

/// One axis of the shared grid (used while Ctrl is held). Lines sit every `g` px starting `m` px
/// inside the work area `lo..hi`; the centered and far-edge spots win when within 3/4 of a cell.
fn snap_axis(v: i32, size: i32, lo: i32, hi: i32, m: i32, g: i32) -> i32 {
    let origin = lo + m;
    let line = origin + ((v - origin) as f32 / g as f32).round() as i32 * g;
    let stops = [lo + (hi - lo - size) / 2, hi - size - m];
    stops.into_iter().filter(|s| (s - v).abs() <= g * 3 / 4).min_by_key(|s| (s - v).abs()).unwrap_or(line)
}

/// Snaps a window rect being dragged onto the grid of the monitor it is over.
unsafe fn snap_rect(r: &mut RECT) {
    // Drags are free; snapping only happens while Ctrl is held.
    if GetKeyState(VK_CONTROL.0 as i32) >= 0 {
        return;
    }
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let mon = MonitorFromPoint(POINT { x: r.left + w / 2, y: r.top + h / 2 }, MONITOR_DEFAULTTONEAREST);
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !GetMonitorInfoW(mon, &mut info).as_bool() {
        return;
    }
    let wa = info.rcWork;
    let scale = display_scale();
    let m = (EDGE_MARGIN * scale).round() as i32;
    let g = (GRID * scale).round().max(1.0) as i32;
    let (x, y) = (snap_axis(r.left, w, wa.left, wa.right, m, g), snap_axis(r.top, h, wa.top, wa.bottom, m, g));
    *r = RECT { left: x, top: y, right: x + w, bottom: y + h };
}

#[cfg(test)]
mod snap_tests {
    use super::*;

    #[test]
    fn centered_window_catches_a_near_drop() {
        assert_eq!(snap_axis(745, 400, 0, 1920, 24, 40), 760);
    }

    #[test]
    fn far_edge_catches_the_right_margin() {
        assert_eq!(snap_axis(1480, 400, 0, 1920, 24, 40), 1920 - 400 - 24);
    }

    #[test]
    fn a_skin_is_buried_only_when_a_desktop_is_above_it() {
        assert!(buried([(1, false), (2, true), (3, false)].into_iter(), 3));
        assert!(!buried([(1, false), (3, false), (2, true)].into_iter(), 3));
        assert!(!buried(std::iter::empty::<(u8, bool)>(), 3));
    }

    #[test]
    fn elsewhere_it_rounds_to_the_nearest_grid_line() {
        assert_eq!(snap_axis(300, 100, 0, 1920, 24, 40), 304);
        assert_eq!(snap_axis(290, 100, 0, 1920, 24, 40), 304);
    }
}

/// Stateless on purpose: it never touches module state, so it is safe to re-enter from
/// SetWindowPos/UpdateLayeredWindow calls made while rendering.
unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let flags = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    match msg {
        // Pinned to the bottom of the z-order like a desktop widget, unless the desktop is
        // in front or the skin is being moved (see place).
        WM_WINDOWPOSCHANGING if flags & (FLAG_RAISED | FLAG_MOVING) == 0 => {
            let wpos = lp.0 as *mut WINDOWPOS;
            if !wpos.is_null() {
                (*wpos).hwndInsertAfter = HWND_BOTTOM;
                (*wpos).flags &= !SWP_NOZORDER;
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        // In move mode the whole clock is a drag handle.
        WM_NCHITTEST if flags & FLAG_MOVING != 0 => LRESULT(HTCAPTION as isize),
        WM_NCHITTEST => {
            let mut r = RECT::default();
            let _ = GetWindowRect(hwnd, &mut r);
            let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32 - r.left, ((lp.0 >> 16) & 0xFFFF) as i16 as i32 - r.top);
            LRESULT(if over_hit(hwnd, x, y) { HTCLIENT as isize } else { HTTRANSPARENT as isize })
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_LBUTTONDBLCLK | WM_MOUSEMOVE => {
            let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
            let kind = match msg {
                WM_LBUTTONDOWN => MOUSE_LDOWN,
                WM_LBUTTONUP => MOUSE_LUP,
                WM_RBUTTONUP => MOUSE_RUP,
                WM_MBUTTONUP => MOUSE_MUP,
                WM_LBUTTONDBLCLK => MOUSE_LDBL,
                _ => {
                    // Ask for WM_MOUSELEAVE so leaving a region can run its leave action.
                    let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut t);
                    MOUSE_MOVE
                }
            };
            post_mouse(hwnd, kind, x, y);
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            post_mouse(hwnd, MOUSE_LEAVE, 0, 0);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let mut p = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
            let _ = ScreenToClient(hwnd, &mut p);
            let delta = ((wp.0 >> 16) & 0xFFFF) as i16;
            post_mouse(hwnd, if delta > 0 { MOUSE_WHEEL_UP } else { MOUSE_WHEEL_DOWN }, p.x, p.y);
            LRESULT(0)
        }
        // Live snapping while a skin is dragged.
        WM_MOVING if flags & FLAG_GRID != 0 => {
            let r = lp.0 as *mut RECT;
            if !r.is_null() {
                snap_rect(&mut *r);
            }
            LRESULT(1)
        }
        WM_EXITSIZEMOVE => {
            if let Ok(app) = FindWindowW(w!("LumenApp"), None) {
                let _ = PostMessageW(app, crate::app::WM_CLOCK_MOVED, WPARAM(hwnd.0 as usize), LPARAM(0));
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
