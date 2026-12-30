//! What the mouse does in the Dock: clicks, moving icons, resizing, and files dropped on it.

use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, GetKeyState, ReleaseCapture, SetCapture, VIRTUAL_KEY, VK_CONTROL, VK_ESCAPE, VK_LBUTTON, VK_MBUTTON, VK_MENU, VK_N, VK_RBUTTON, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, KillTimer, SetTimer, WindowFromPoint, IDC_ARROW, IDC_SIZENS, IDC_SIZEWE};

use super::config::{DockConfig, DockPin};
use super::items::{self, Entry, Kind, Win};
use super::layout::{self, Spring};
use super::overlay::{self, Scene};
use super::stage::Stage;
use super::window::{self, Button};
use super::work::Job;
use super::{apps, caption, drop, tray, Out};
use crate::launcher::item::Action;
use crate::launcher::shell;

/// The mouse has to move this far before a click becomes a drag.
const DRAG_FROM: i32 = 6;
/// How far from the Dock an icon is let go to take it out, in icons.
const OUT_AT: f32 = 1.9;
/// Holding files over an app this long brings it to the front.
const SPRING_OPEN_MS: u32 = 600;
/// A window that has not gone this long after its button was let go of is not going.
const DISARM_MS: u32 = 500;
/// The middle of an icon takes files; near its ends they go between the icons.
const EDGE_PART: f32 = 0.2;
const SIZES: std::ops::RangeInclusive<f32> = 32.0..=96.0;

pub struct Press {
    /// Key of the item, empty next to them.
    pub key: String,
    pub at: POINT,
    pub button: Button,
}

/// An icon in the user's hand.
pub struct Drag {
    pub key: String,
    /// So far away that letting go takes it out of the Dock.
    pub out: bool,
    pub u: f32,
    pub v: f32,
    /// Where it was before.
    start: usize,
}

/// What happens to files let go here.
#[derive(Debug, Clone, PartialEq)]
pub enum FilesTarget {
    /// Opened with the app of this item.
    Open(String),
    Bin,
    /// Moved (or, to another drive, copied) into the folder of this item.
    Into(String),
    /// Kept in the Dock, before the item with this number.
    Keep(usize),
}

/// How much longer the effect takes with Shift held.
const SLOW_MOTION: f32 = 5.0;
/// A window effect that takes longer than this to appear is worth a line in the log.
const SLOW_START: std::time::Duration = std::time::Duration::from_millis(32);

/// How long an icon is held before its menu opens.
const HOLD_MS: u32 = 500;
/// How often a drag looks for Esc: the mouse may be still, and the Dock has no keyboard.
const ESC_POLL_MS: u32 = 40;

/// The app's other open windows, each with the one it goes directly behind so that all of them
/// end up right under `top`, in the order they already had.
fn followers(windows: &[Win], top: isize) -> Vec<(isize, isize)> {
    let mut above = top;
    windows
        .iter()
        .filter(|w| w.hwnd != top && !w.minimized)
        .map(|w| (w.hwnd, std::mem::replace(&mut above, w.hwnd)))
        .collect()
}

pub(super) fn raise_followers(windows: &[Win], top: isize) {
    // Behind an always-on-top window the others would become always-on-top too.
    if !apps::is_topmost(top) {
        followers(windows, top).into_iter().for_each(|(w, above)| apps::raise_behind(w, above));
    }
}

fn is_frame_host(exe: &str) -> bool {
    exe.to_lowercase().ends_with("applicationframehost.exe")
}

/// A second button pressed while the first is still down is ignored. Anything else means the
/// first press is stale.
fn keeps_press(old: Button, new: Button, old_held: bool) -> bool {
    old != new && old_held
}

/// As the messages have it, so a swapped mouse needs no special care.
fn button_held(button: Button) -> bool {
    let key = match button {
        Button::Left => VK_LBUTTON,
        Button::Middle => VK_MBUTTON,
        Button::Right => VK_RBUTTON,
    };
    (unsafe { GetKeyState(i32::from(key.0)) }) < 0
}

pub fn magnify_keys_held() -> bool {
    held(VK_CONTROL) && held(VK_SHIFT)
}

fn held(key: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(key.0.into()) < 0 }
}

/// The open windows to minimize when switching to `entry`: those of the app `front` belongs
/// to, or with `all` every other window.
pub(super) fn to_hide(wins: &[Win], entry: &Entry, front: Option<isize>, all: bool) -> Vec<isize> {
    let left = wins.iter().find(|w| Some(w.hwnd) == front).map(|w| &w.app);
    wins.iter()
        .filter(|w| !w.minimized && !entry.windows.iter().any(|own| own.hwnd == w.hwnd))
        .filter(|w| all || left.is_some_and(|app| app.exe == w.app.exe && app.aumid == w.app.aumid))
        .map(|w| w.hwnd)
        .collect()
}

impl Stage {
    pub fn pointer(&self) -> (POINT, f32, f32) {
        let mut at = POINT::default();
        // Fails only while the secure desktop is up, and then there are no clicks either.
        let _ = unsafe { GetCursorPos(&mut at) };
        let (u, v) = self.geo.on_edge(at.x, at.y);
        (at, u, v)
    }

    fn key_at(&self, u: f32) -> String {
        self.item_at(u).map(|i| self.items[i].entry.key.clone()).unwrap_or_default()
    }

    pub fn index_of(&self, key: &str) -> Option<usize> {
        self.items.iter().position(|i| i.entry.key == key && !i.leaving)
    }

    fn entry_of(&self, key: &str) -> Option<Entry> {
        self.index_of(key).map(|i| self.items[i].entry.clone())
    }

    // ---- Buttons ---------------------------------------------------------------------------

    pub fn down(&mut self, button: Button) {
        self.peek_close();
        if let Some(old) = self.press.as_ref().map(|p| p.button) {
            if keeps_press(old, button, button_held(old)) {
                return;
            }
            // Its release never arrived; left in place it would swallow every later click.
            crate::warn!("dock: a {old:?} press was never let go and is dropped");
            self.capture_lost();
        }
        let (at, u, v) = self.pointer();
        let key = self.key_at(u);
        // Every button is captured: one let go off the Dock must still end its press.
        unsafe { SetCapture(self.input) };
        if button == Button::Left && self.entry_of(&key).is_some_and(|e| e.kind == Kind::Separator) {
            self.resizing = Some((self.cfg.size, v));
        }
        if button == Button::Left && !key.is_empty() {
            unsafe { SetTimer(self.input, window::TIMER_HOLD, HOLD_MS, None) };
        }
        self.press = Some(Press { key, at, button });
    }

    pub fn up(&mut self, button: Button) {
        // Taken before the capture ends, so losing it does not look like a cancelled drag.
        let Some(press) = self.press.take_if(|p| p.button == button) else { return };
        self.stop_hold_timer();
        unsafe {
            let _ = ReleaseCapture();
        }
        let (at, u, _) = self.pointer();
        // No message says the mouse left while it was captured.
        self.mouse(unsafe { WindowFromPoint(at) } == self.input);
        if let Some(d) = self.drag.take() {
            return self.let_go(d);
        }
        if self.resizing.take().is_some() {
            self.refit();
            return self.config_changed();
        }
        if self.key_at(u) != press.key {
            return;
        }
        match button {
            Button::Right => self.open_menu(&press.key),
            Button::Left if held(VK_MENU) => self.switch_hiding(&press.key, held(VK_CONTROL)),
            Button::Left if held(VK_CONTROL) => self.show_in_folder(&press.key),
            Button::Left => self.click(&press.key, held(VK_SHIFT)),
            Button::Middle => self.click(&press.key, true),
        }
    }

    /// The button stayed down on an icon without moving it.
    pub fn held_long(&mut self) {
        if self.drag.is_some() || self.resizing.is_some() {
            return;
        }
        let Some(press) = self.press.take_if(|p| p.button == Button::Left) else { return };
        unsafe {
            let _ = ReleaseCapture();
        }
        self.open_menu(&press.key);
    }

    fn show_in_folder(&mut self, key: &str) {
        let Some(entry) = self.entry_of(key) else { return };
        let path = match entry.kind {
            Kind::App => entry.app.exe,
            Kind::File | Kind::Downloads => entry.app.target,
            _ => return self.click(key, false),
        };
        // Nothing to show for an app known only by its Store id, or living in the frame host.
        if path.is_empty() || is_frame_host(&path) {
            return;
        }
        shell::run(&Action::ShowInFolder(path), HWND::default());
    }

    /// Runs while an icon is held: Esc puts it back where it was.
    pub fn watch_escape(&mut self) {
        if self.drag.is_some() && !held(VK_ESCAPE) {
            return;
        }
        unsafe {
            let _ = KillTimer(self.input, window::TIMER_DRAG);
            if self.drag.is_some() {
                // Losing the capture cancels the drag.
                let _ = ReleaseCapture();
            }
        }
    }

    fn stop_hold_timer(&self) {
        // Fails when there is none, which is fine.
        unsafe {
            let _ = KillTimer(self.input, window::TIMER_HOLD);
        }
    }

    pub fn capture_lost(&mut self) {
        // Also comes when the button was let go normally; there is nothing left to do then.
        if self.press.take().is_none() {
            return;
        }
        self.stop_hold_timer();
        if let Some((size, _)) = self.resizing.take() {
            self.cfg.size = size;
            self.refit();
        }
        if self.drag.take().is_some() {
            self.rebuild();
        }
    }

    pub fn click(&mut self, key: &str, new_instance: bool) {
        let Some(entry) = self.entry_of(key) else { return };
        match entry.kind {
            Kind::Start => apps::press_win(None),
            Kind::Search => self.shared.send(Out::Launcher),
            Kind::Launchpad => self.toggle_launchpad(),
            Kind::App if new_instance => self.launch(&entry),
            Kind::App => self.app_clicked(&entry),
            Kind::File | Kind::Downloads => {
                if !self.open_stack(&entry.key, &entry.app.target) {
                    apps::open(&entry.app.target, "");
                }
            }
            Kind::Window => entry.windows.iter().for_each(|w| self.open_window(w.hwnd)),
            Kind::Tray => tray::open(self.place_of(key), self.geo.edge, self.geo.mon),
            Kind::Bin => apps::open("shell:RecycleBinFolder", ""),
            Kind::Clock => apps::press_win(Some(VK_N)),
            Kind::Separator => {}
        }
    }

    pub fn launch(&mut self, entry: &Entry) {
        apps::launch(&entry.app);
        if entry.windows.is_empty() {
            self.bounce_launch(&entry.key);
        }
    }

    /// Alt-click: goes to the app and hides the one left behind, or with Ctrl all the others.
    fn switch_hiding(&mut self, key: &str, all: bool) {
        let Some(entry) = self.entry_of(key) else { return };
        if entry.kind != Kind::App {
            return self.click(key, false);
        }
        let front = self.wins.iter().find(|w| apps::in_front(w.hwnd)).map(|w| w.hwnd);
        let hide = to_hide(&self.wins, &entry, front, all);
        self.app_clicked(&entry);
        hide.into_iter().for_each(apps::minimize);
    }

    fn app_clicked(&mut self, entry: &Entry) {
        let Some(latest) = entry.windows.first() else { return self.launch(entry) };
        match entry.windows.iter().find(|w| apps::in_front(w.hwnd) && !apps::is_minimized(w.hwnd)) {
            Some(front) if self.cfg.click_minimizes => self.minimize_window(front.hwnd),
            Some(_) => {}
            None => {
                // An open window first; only when all are minimized does one come back.
                let top = entry.windows.iter().find(|w| !apps::is_minimized(w.hwnd)).unwrap_or(latest).hwnd;
                self.open_window(top);
                raise_followers(&entry.windows, top);
            }
        }
    }

    // ---- Windows going into the Dock and out of it -----------------------------------------

    /// Whether windows fly in and out, as far as the settings go.
    pub fn effects(&self) -> bool {
        self.cfg.minimize_effect != "none" && !self.still && overlay::supported()
    }

    /// The same for one window: the effect covers only the Dock's own monitor.
    fn effect_on(&self, hwnd: isize) -> bool {
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let known = unsafe { GetMonitorInfoW(MonitorFromWindow(apps::hwnd(hwnd), MONITOR_DEFAULTTONEAREST), &mut info).as_bool() };
        self.effects() && !self.fullscreen && known && info.rcMonitor == self.geo.mon && !crate::reach::out_of_reach(apps::hwnd(hwnd))
    }

    fn scene(&self, hwnd: isize) -> Option<Scene> {
        Some(Scene {
            edge: self.geo.edge,
            mon: self.geo.mon,
            slot: self.slot_of(hwnd)?,
            genie: self.cfg.minimize_effect == "genie",
            // Shift held down: slow motion, as on a Mac.
            seconds: self.cfg.effect_ms as f32 / 1000.0 * 100.0 / self.cfg.speed as f32 * if held(VK_SHIFT) { SLOW_MOTION } else { 1.0 },
            dock: self.display,
        })
    }

    pub fn open_window(&mut self, hwnd: isize) {
        if self.overlay.turn(hwnd, true) {
            return;
        }
        if apps::is_minimized(hwnd) && self.effect_on(hwnd) {
            if let Some(scene) = self.scene(hwnd) {
                match self.overlay.restore(hwnd, scene) {
                    Ok(()) => return,
                    Err(e) => crate::warn!("window comes back without its effect: {e}"),
                }
            }
        }
        apps::activate(hwnd);
    }

    fn minimize_window(&mut self, hwnd: isize) {
        if self.overlay.turn(hwnd, false) || self.fly_in(hwnd, false) {
            return;
        }
        apps::minimize(hwnd);
    }

    /// Listens for minimize buttons only while their windows can fly.
    pub fn watch_presses(&mut self) {
        let on = self.effects() && !self.fullscreen;
        if on == self.watching_presses || self.shared.offscreen {
            return;
        }
        match crate::mouse::watch(self.input, false, on) {
            Ok(()) => self.watching_presses = on,
            Err(e) => crate::warn!("dock cannot follow minimize buttons: {e}"),
        }
        if !on {
            self.overlay.disarm();
        }
    }

    /// The registration must not outlive the window it is aimed at.
    pub fn stop_watching(&mut self) {
        if !self.watching_presses {
            return;
        }
        if let Err(e) = crate::mouse::watch(self.input, false, false) {
            crate::warn!("dock still follows minimize buttons: {e}");
        }
        self.watching_presses = false;
        self.overlay.disarm();
    }

    pub fn pressed_anywhere(&mut self) {
        if !self.watching_presses {
            return;
        }
        let Some(hwnd) = caption::minimize_button_under_cursor() else { return };
        if self.wins.iter().any(|w| w.hwnd == hwnd) && self.effect_on(hwnd) {
            unsafe {
                let _ = KillTimer(self.input, window::TIMER_DISARM);
            }
            self.overlay.arm(hwnd);
        }
    }

    pub fn released_anywhere(&mut self) {
        if self.overlay.armed().is_some() && unsafe { SetTimer(self.input, window::TIMER_DISARM, DISARM_MS, None) } == 0 {
            self.overlay.disarm();
        }
    }

    /// A window was minimized by something other than the Dock.
    pub fn minimized_elsewhere(&mut self, hwnd: isize) {
        if self.overlay.armed() != Some(hwnd) {
            return;
        }
        unsafe {
            let _ = KillTimer(self.input, window::TIMER_DISARM);
        }
        self.fly_in(hwnd, true);
        // Nothing left to do when the effect took over.
        self.overlay.disarm();
    }

    /// `gone`: the window has minimized already and only its picture is left to fly.
    fn fly_in(&mut self, hwnd: isize, gone: bool) -> bool {
        if !self.effect_on(hwnd) {
            return false;
        }
        // Its tile has to be there for the window to fly to.
        if let Some(w) = self.wins.iter_mut().find(|w| w.hwnd == hwnd) {
            w.minimized = true;
        }
        if self.drag.is_none() {
            self.rebuild();
        }
        let Some(scene) = self.scene(hwnd) else { return false };
        let asked = std::time::Instant::now();
        let flown = if gone { self.overlay.follow(hwnd, scene) } else { self.overlay.minimize(hwnd, scene) };
        match flown {
            Ok(()) => {
                // Seen as a gap between the window going and its picture moving.
                if asked.elapsed() > SLOW_START {
                    crate::warn!("dock window effect took {} ms to start", asked.elapsed().as_millis());
                }
                true
            }
            Err(e) => {
                crate::warn!("window is minimized without its effect: {e}");
                false
            }
        }
    }

    // ---- Moving icons ----------------------------------------------------------------------

    /// Follows the mouse with what it holds. True when that moved.
    pub fn move_drag(&mut self, at: POINT, u: f32, v: f32) -> bool {
        self.show_cursor(u);
        if let Some((size, from)) = self.resizing {
            return self.resize(size, from, v);
        }
        if self.drag.is_none() {
            self.start_drag(at, u, v);
        }
        let limit = self.geo.icon_floor() + OUT_AT * self.geo.icon;
        let Some(d) = self.drag.as_mut() else { return false };
        let moved = (d.u, d.v) != (u, v);
        (d.u, d.v) = (u, v);
        let key = d.key.clone();
        let Some(i) = self.index_of(&key) else { return moved };
        let out = v > limit && self.items[i].entry.pin.is_some();
        if let Some(d) = self.drag.as_mut() {
            d.out = out;
        }
        if !out {
            self.make_room(i, u);
        }
        moved
    }

    fn show_cursor(&self, u: f32) {
        let on_line = self.resizing.is_some() || self.inside && self.drag.is_none() && self.item_at(u).is_some_and(|i| self.items[i].entry.kind == Kind::Separator);
        window::set_cursor(match (on_line, self.geo.upright()) {
            (false, _) => IDC_ARROW,
            (true, false) => IDC_SIZENS,
            (true, true) => IDC_SIZEWE,
        });
    }

    fn resize(&mut self, size: u32, from: f32, v: f32) -> bool {
        let to = (size as f32 + (v - from) / self.geo.scale).clamp(*SIZES.start(), *SIZES.end()).round() as u32;
        if to == self.cfg.size {
            return false;
        }
        self.cfg.size = to;
        // Pictures are stretched meanwhile and drawn again when the mouse lets go.
        self.geo = self.geo.fit(&self.cfg, &self.kinds());
        true
    }

    fn start_drag(&mut self, at: POINT, u: f32, v: f32) {
        let Some(p) = self.press.as_ref().filter(|p| p.button == Button::Left) else { return };
        let far = (DRAG_FROM as f32 * self.geo.scale) as i32;
        if (at.x - p.at.x).abs().max((at.y - p.at.y).abs()) < far {
            return;
        }
        let key = p.key.clone();
        let Some(start) = self.index_of(&key).filter(|&i| matches!(self.items[i].entry.kind, Kind::App | Kind::File | Kind::Launchpad)) else { return };
        self.raise(start);
        self.drag = Some(Drag { key, out: false, u, v, start });
        unsafe { SetTimer(self.input, window::TIMER_DRAG, ESC_POLL_MS, None) };
    }

    /// Moves the held item to the place in its group that is under the mouse.
    fn make_room(&mut self, from: usize, u: f32) {
        let kind = self.items[from].entry.kind;
        let row = self.row();
        let left = self.items.iter().position(|i| i.entry.kind == Kind::Separator).unwrap_or(self.items.len());
        let group = |i: usize| match kind {
            Kind::Launchpad => i < left,
            _ => self.items[i].entry.kind == kind,
        };
        let centers: Vec<(usize, f32)> =
            layout::rest(&row.cells).iter().enumerate().filter(|&(i, _)| group(i)).map(|(i, r)| (i, row.start + (r.0 + r.1) / 2.0)).collect();
        let to = place_in_group(&centers, from, u);
        if to == from {
            return;
        }
        let before = self.places();
        let item = self.items.remove(from);
        self.items.insert(to, item);
        self.settle_places(&before);
    }

    /// The held icon was let go: it is taken out, or stays where it was put.
    fn let_go(&mut self, d: Drag) {
        let Some(i) = self.index_of(&d.key) else { return self.rebuild() };
        let entry = self.items[i].entry.clone();
        if !d.out && i == d.start {
            self.rebuild();
        } else {
            let entries: Vec<Entry> = self.items.iter().map(|i| i.entry.clone()).collect();
            let slot = (!d.out).then(|| items::pin_slot(&entries, entry.kind, &d.key, i));
            // An icon that leaves from before the Launchpad tile moves it one place left.
            if let Some(at) = entries.iter().filter(|e| !(d.out && e.key == d.key)).position(|e| e.kind == Kind::Launchpad) {
                self.cfg.launchpad_at = at;
            }
            match entry.kind {
                Kind::Launchpad => {}
                Kind::File => relocate(&mut self.cfg.files, entry.pin, entry.app.target, slot),
                _ => relocate(&mut self.cfg.pinned, entry.pin, entry.app, slot),
            }
            if d.out {
                self.items[i].grow = Spring::at(0.0);
            }
            self.config_changed();
        }
        if !d.out {
            self.spring_home(&d);
        }
    }

    fn spring_home(&mut self, d: &Drag) {
        let Some(i) = self.index_of(&d.key).filter(|_| !self.still) else { return };
        let row = self.row();
        let r = layout::rest(&row.cells)[i];
        let g = self.geo;
        self.items[i].shift = Spring::at(d.u - row.start - (r.0 + r.1) / 2.0);
        self.items[i].lift = Spring::at((d.v - g.icon / 2.0 - g.icon_floor()).max(0.0));
    }

    // ---- Files -----------------------------------------------------------------------------

    pub fn files_moved(&mut self) {
        self.files_over = true;
        let (_, u, _) = self.pointer();
        let target = self.target_at(u);
        if self.files_target.as_ref() == Some(&target) {
            return;
        }
        unsafe {
            if matches!(target, FilesTarget::Open(_)) {
                SetTimer(self.input, window::TIMER_SPRING_OPEN, SPRING_OPEN_MS, None);
            } else {
                // There may be none.
                let _ = KillTimer(self.input, window::TIMER_SPRING_OPEN);
            }
        }
        self.files_target = Some(target);
    }

    fn target_at(&self, u: f32) -> FilesTarget {
        let Some(i) = self.item_at(u) else { return FilesTarget::Keep(if u < self.geo.length() / 2.0 { 0 } else { self.items.len() }) };
        let row = self.row();
        let r = layout::rest(&row.cells)[i];
        let part = (u - row.start - r.0) / (r.1 - r.0).max(1.0);
        let e = &self.items[i].entry;
        match e.kind {
            Kind::Bin => FilesTarget::Bin,
            Kind::App if (EDGE_PART..=1.0 - EDGE_PART).contains(&part) => FilesTarget::Open(e.key.clone()),
            Kind::File | Kind::Downloads if (EDGE_PART..=1.0 - EDGE_PART).contains(&part) && std::path::Path::new(&e.app.target).is_dir() => FilesTarget::Into(e.app.target.clone()),
            _ => FilesTarget::Keep(if part < 0.5 { i } else { i + 1 }),
        }
    }

    /// The words shown while files are held over the Dock.
    pub fn hint(&self, target: &FilesTarget) -> String {
        match target {
            FilesTarget::Open(k) => format!("Open with {}", self.entry_of(k).map(|e| e.name).unwrap_or_default()),
            FilesTarget::Bin => "Move to Recycle Bin".into(),
            FilesTarget::Into(folder) => {
                let name = std::path::Path::new(folder).file_name().map_or(folder.clone(), |n| n.to_string_lossy().into_owned());
                format!("{} to {name}", if drop::moves(folder) { "Move" } else { "Copy" })
            }
            FilesTarget::Keep(_) => "Keep in Dock".into(),
        }
    }

    pub fn spring_open(&mut self) {
        // Once per hover: the timer would otherwise keep firing, and launch the app again.
        unsafe {
            let _ = KillTimer(self.input, window::TIMER_SPRING_OPEN);
        }
        // The files may have been let go of somewhere else in the meantime.
        let held = unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } < 0;
        if let (true, Some(FilesTarget::Open(k))) = (held, &self.files_target) {
            let Some(entry) = self.entry_of(k) else { return };
            // As a click: a window that is already up first, else one comes back.
            match entry.windows.iter().find(|w| !apps::is_minimized(w.hwnd)).or(entry.windows.first()) {
                Some(w) => self.open_window(w.hwnd),
                None => self.launch(&entry),
            }
        }
    }

    pub fn files_left(&mut self) {
        self.files_over = false;
        self.files_target = None;
        unsafe {
            let _ = KillTimer(self.input, window::TIMER_SPRING_OPEN);
        }
    }

    pub fn files_dropped(&mut self) {
        let (_, u, _) = self.pointer();
        let target = self.target_at(u);
        self.files_left();
        let paths = drop::take();
        if paths.is_empty() {
            return;
        }
        match target {
            FilesTarget::Bin => drop::recycle(paths),
            FilesTarget::Into(folder) => drop::transfer(paths, folder),
            FilesTarget::Open(key) => {
                if let Some(e) = self.entry_of(&key) {
                    open_with(&e.app, &paths);
                }
            }
            FilesTarget::Keep(slot) => {
                for path in paths {
                    self.watcher.send(Job::Resolve { path, slot });
                }
            }
        }
    }

    /// A dropped file was looked at: programs go to the apps, everything else to the files.
    pub fn keep(&mut self, path: String, slot: usize, app: Option<DockPin>) {
        let entries: Vec<Entry> = self.items.iter().map(|i| i.entry.clone()).collect();
        if keep_in(&mut self.cfg, &entries, path, slot, app) {
            self.config_changed();
        }
    }

    // ---- For menus and the tray ------------------------------------------------------------

    /// Where an item is on the screen right now.
    pub fn place_of(&self, key: &str) -> RECT {
        let g = &self.geo;
        let row = self.row();
        let (u, scale) = match self.index_of(key) {
            Some(i) => {
                let r = layout::rest(&row.cells)[i];
                (row.start + (r.0 + r.1) / 2.0, 1.0 + g.extra)
            }
            None => (self.cursor, 1.0),
        };
        let scale = if self.inside { scale } else { 1.0 };
        g.screen(u - g.icon / 2.0, g.icon_floor(), g.icon, g.icon * scale)
    }
}

/// `centers` are the members of the group with their number in the row. Gives the number the
/// held one should have.
fn place_in_group(centers: &[(usize, f32)], held: usize, u: f32) -> usize {
    let first = centers.first().map_or(held, |c| c.0);
    first + centers.iter().filter(|c| c.0 != held && c.1 < u).count()
}

/// Takes `value` from its old place and puts it at the new one, if it has either.
fn relocate<T>(list: &mut Vec<T>, from: Option<usize>, value: T, to: Option<usize>) {
    if let Some(i) = from.filter(|&i| i < list.len()) {
        list.remove(i);
    }
    if let Some(i) = to {
        list.insert(i.min(list.len()), value);
    }
}

/// False when it was there already.
fn keep_in(cfg: &mut DockConfig, entries: &[Entry], path: String, slot: usize, app: Option<DockPin>) -> bool {
    match app {
        Some(a) if items::pin_of(&cfg.pinned, &a).is_some() => false,
        Some(a) => {
            let to = items::pin_slot(entries, Kind::App, "", slot);
            relocate(&mut cfg.pinned, None, a, Some(to));
            true
        }
        // Dragging the folder in is another way to switch its icon on.
        None if super::config::is_downloads(&path) => !std::mem::replace(&mut cfg.downloads, true),
        None if cfg.files.iter().any(|f| f.eq_ignore_ascii_case(&path)) => false,
        None => {
            cfg.files.push(path);
            true
        }
    }
}

fn open_with(app: &DockPin, paths: &[String]) {
    let store = is_frame_host(&app.exe);
    // An entry in the apps folder takes no files; the program behind it does.
    let program = if app.target.starts_with("shell:") && !store { &app.exe } else { &app.target };
    let files: Vec<String> = paths.iter().map(|p| format!("\"{p}\"")).collect();
    let args = [app.args.as_str(), &files.join(" ")].join(" ");
    apps::open(program, args.trim());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_held_other_button_keeps_the_first_press() {
        assert!(keeps_press(Button::Left, Button::Right, true));
        assert!(!keeps_press(Button::Left, Button::Right, false));
        assert!(!keeps_press(Button::Right, Button::Right, true));
    }

    #[test]
    fn the_other_windows_line_up_behind_the_one_clicked() {
        let win = |hwnd, minimized| Win { hwnd, title: String::new(), minimized, depth: 0, app: pin("a") };
        let all = [win(1, false), win(2, false), win(3, true), win(4, false)];
        assert_eq!(followers(&all, 2), [(1, 2), (4, 1)]);
        assert!(followers(&all[..1], 1).is_empty());
    }

    fn pin(name: &str) -> DockPin {
        DockPin { name: name.into(), target: format!(r"C:\{name}.exe"), exe: format!(r"C:\{name}.exe"), ..Default::default() }
    }

    #[test]
    fn a_held_icon_changes_place_once_per_neighbour_and_does_not_flicker() {
        // Items 2..=5 are apps, 60 wide; number 3 is held.
        let row: Vec<(usize, f32)> = (2..=5).map(|i| (i, 150.0 + (i - 2) as f32 * 60.0)).collect();
        assert_eq!(place_in_group(&row, 3, 210.0), 3);
        assert_eq!(place_in_group(&row, 3, 271.0), 4);
        // After the swap the same mouse position asks for no further change.
        assert_eq!(place_in_group(&row, 4, 271.0), 4);
        assert_eq!(place_in_group(&row, 3, 0.0), 2);
        assert_eq!(place_in_group(&row, 3, 9999.0), 5);
    }

    #[test]
    fn alt_click_hides_the_app_left_behind_or_all_the_others() {
        let win = |hwnd, name: &str, minimized| Win { hwnd, title: String::new(), minimized, depth: 0, app: pin(name) };
        let wins = [win(1, "a", false), win(2, "a", true), win(3, "b", false), win(4, "c", false)];
        let entries = items::build(&DockConfig::default(), &wins, &[]);
        let target = entries.iter().find(|e| e.windows.iter().any(|w| w.hwnd == 3)).unwrap();
        assert_eq!(to_hide(&wins, target, Some(1), false), [1]);
        assert_eq!(to_hide(&wins, target, Some(1), true), [1, 4]);
        assert!(to_hide(&wins, target, None, false).is_empty());
    }

    #[test]
    fn pins_move_come_and_go() {
        let mut l = vec!["a", "b", "c"];
        relocate(&mut l, Some(0), "a", Some(2));
        assert_eq!(l, ["b", "c", "a"]);
        relocate(&mut l, Some(1), "c", None);
        assert_eq!(l, ["b", "a"]);
        relocate(&mut l, None, "d", Some(9));
        assert_eq!(l, ["b", "a", "d"]);
    }

    #[test]
    fn dropped_programs_are_pinned_where_they_fell_and_files_kept_once() {
        let mut cfg = DockConfig { pinned: vec![pin("a"), pin("b")], ..Default::default() };
        let entries = items::build(&cfg, &[], &[]);
        let slot = entries.iter().position(|e| e.name == "b").unwrap();
        assert!(keep_in(&mut cfg, &entries, r"C:\x.lnk".into(), slot, Some(pin("x"))));
        assert_eq!(cfg.pinned.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["a", "x", "b"]);
        assert!(!keep_in(&mut cfg, &entries, r"C:\x.lnk".into(), slot, Some(pin("x"))), "already there");
        assert!(keep_in(&mut cfg, &entries, r"C:\Docs".into(), 0, None));
        assert!(!keep_in(&mut cfg, &entries, r"c:\docs".into(), 0, None));
        assert_eq!(cfg.files, [r"C:\Docs"]);
    }
}
