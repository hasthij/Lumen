//! The app shell: a hidden top-level window that owns the tray icon, receives system
//! broadcasts (sleep/resume, time change, display change, Explorer restart), and drives
//! module timers. Modules are created and dropped as they are toggled, so a module that
//! is off uses no memory at all.

use std::cell::RefCell;

use windows::core::{w, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::clock::Clock;
use crate::config::ClockConfig;
use crate::config::Config;
use crate::corners::{Corners, Replies};
use crate::dock::{Dock, Out};
use crate::topbar::{self, TopBar};
use crate::island::{Island, MicKey};
use crate::launcher::Launcher;
use crate::macnotif::{MacNotif, Notice};
use crate::settings::{Change, Settings, Status};
use crate::taskbar::{Taskbar, WM_TASKBAR_EVENT};

const WM_TRAY: u32 = WM_APP + 1;
/// Posted by a second `lumen.exe --launchpad` to open Launchpad.
pub const WM_OPEN_LAUNCHPAD: u32 = WM_APP + 11;
/// Posted by a second `lumen.exe --launcher` to open the launcher.
pub const WM_OPEN_LAUNCHER: u32 = WM_APP + 2;
/// Posted by a second plain `lumen.exe` to open settings.
pub const WM_OPEN_SETTINGS: u32 = WM_APP + 3;
/// Posted by the clock window after it was dragged in move mode.
pub const WM_CLOCK_MOVED: u32 = WM_APP + 4;
/// Posted by `lumen --restore` and `--uninstall`: turn the taskbar and Dock modules off and
/// restore the taskbar.
pub const WM_RESTORE_TASKBAR: u32 = WM_APP + 5;
/// Posted by the foreground watcher whenever the active window changes.
const WM_FOREGROUND: u32 = WM_APP + 6;
/// Posted when the tray menu or settings asks for a sample notification.
pub const WM_MACNOTIF_TEST: u32 = WM_APP + 7;
/// The Done button of the move bar was clicked.
pub const WM_MOVE_DONE: u32 = WM_APP + 8;
/// A skin window got a mouse event; wParam is its hwnd, lParam packs kind, x and y.
pub const WM_SKIN_MOUSE: u32 = WM_APP + 9;
/// The Dock asks for something; `Dock::take` says what.
const WM_DOCK: u32 = WM_APP + 10;
/// Tag on the WM_COPYDATA that carries a notification.
pub const NOTIFY_MAGIC: usize = 0x4C4E_4F54;
static APP_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Ask GitHub for a newer release; `manual` also reports "up to date" and errors.
pub fn check_updates(manual: bool) {
    let h = APP_HWND.load(std::sync::atomic::Ordering::Relaxed);
    if h != 0 {
        crate::update::check(HWND(h as *mut _), manual);
    }
}

/// Result of an update check: offer the install, or say there is nothing new (manual only).
unsafe fn on_update_result(hwnd: HWND, manual: bool) {
    let found = crate::update::FOUND.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(r) = found else {
        if manual {
            MessageBoxW(hwnd, &HSTRING::from(format!("Lumen {} is the latest version.", env!("CARGO_PKG_VERSION"))), w!("Lumen"), MB_OK | MB_ICONINFORMATION | MB_TOPMOST | MB_SETFOREGROUND);
        }
        return;
    };
    let (msg, title, icon) = if r.important {
        (format!("IMPORTANT UPDATE: Lumen {} fixes serious issues.\nPLEASE UPDATE now (you have {}).\n\nDownload and install it now?", r.version, env!("CARGO_PKG_VERSION")), w!("Lumen - PLEASE UPDATE"), MB_ICONWARNING)
    } else {
        (format!("Lumen {} is available (you have {}).\n\nDownload and install it now?", r.version, env!("CARGO_PKG_VERSION")), w!("Lumen update"), MB_ICONINFORMATION)
    };
    if MessageBoxW(hwnd, &HSTRING::from(msg), title, MB_YESNO | icon | MB_TOPMOST | MB_SETFOREGROUND) != IDYES {
        return;
    }
    // Download off the UI thread so the app (settings, clock, island) stays responsive.
    let h = hwnd.0 as isize;
    std::thread::spawn(move || {
        let ok = match crate::update::download(&r) {
            Some(setup) => std::process::Command::new(setup).arg("/update").spawn().is_ok(),
            None => false,
        };
        let _ = PostMessageW(HWND(h as *mut _), crate::update::WM_UPDATE_DONE, WPARAM(ok as usize), LPARAM(0));
    });
}

unsafe fn on_update_done(hwnd: HWND, ok: bool) {
    if ok {
        PostQuitMessage(0);
    } else {
        MessageBoxW(hwnd, w!("Download failed. Check your connection and try again."), w!("Lumen"), MB_OK | MB_ICONWARNING | MB_TOPMOST | MB_SETFOREGROUND);
    }
}

unsafe extern "system" fn on_foreground(_: windows::Win32::UI::Accessibility::HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    let app = APP_HWND.load(std::sync::atomic::Ordering::Relaxed);
    if app != 0 {
        let _ = PostMessageW(HWND(app as *mut _), WM_FOREGROUND, WPARAM(0), LPARAM(0));
    }
}

/// Is the desktop in front? `None` for windows that shouldn't change the answer (the
/// taskbar, tray overflow, Lumen's own windows), so clicking them keeps the clock up.
pub(crate) fn desktop_in_front() -> Option<bool> {
    unsafe {
        let fg = GetForegroundWindow();
        let mut buf = [0u16; 64];
        let n = GetClassNameW(fg, &mut buf) as usize;
        let class = String::from_utf16_lossy(&buf[..n]);
        match class.as_str() {
            "Progman" | "WorkerW" => Some(true),
            // Right-clicking the desktop opens a menu ("#32768") that briefly becomes the
            // foreground window; it must not count as "an app is in front", or the clock
            // would drop behind the desktop while the menu is open.
            c if c.starts_with('#') => None,
            "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "NotifyIconOverflowWindow" | "TopLevelWindowForOverflowXamlIsland" | "XamlExplorerHostIslandWindow" | "ForegroundStaging" | "LumenLauncher" | "LumenIsland" | "LumenMacNotif" | "LumenSettings" | "LumenApp" | "LumenDock" | "LumenDockInput" | "LumenDockEffect" | "LumenTopBar" | "LumenSliver" | "" => None,
            _ => {
                // Tool windows, tooltips and similar helpers aren't apps either.
                let ex = GetWindowLongPtrW(fg, GWL_EXSTYLE) as u32;
                if ex & WS_EX_TOOLWINDOW.0 != 0 { None } else { Some(false) }
            }
        }
    }
}
fn watch_delay(tick_ms: u32, desktop_in_front: bool) -> u32 {
    if desktop_in_front { tick_ms.min(DESKTOP_WATCH_MS) } else { tick_ms }
}
const TIMER_CLOCK: usize = 1;
const TIMER_TRIM: usize = 2;
const TIMER_HOTKEY_RETRY: usize = 3;
const TIMER_LAUNCHPAD_RETRY: usize = 90;
const TIMER_TASKBAR: usize = 4;
const TIMER_TASKBAR_ATTACH: usize = 5;
// 6 is taskbar::TAP_RETRY_TIMER.
const TIMER_DESKTOP: usize = 7;
/// How often skins look for a desktop that has slid over them while it is in front: Show Desktop
/// pressed on the desktop reorders its windows without any event we are told about.
const DESKTOP_WATCH_MS: u32 = 1_000;
/// Explorer reorders its desktop windows shortly after it takes the foreground.
const DESKTOP_SETTLE_MS: u32 = 250;
const TIMER_MIC_RETRY: usize = 8;
const HOTKEY_LAUNCHER: i32 = 1;
const HOTKEY_LAUNCHPAD: i32 = 5;
/// Mic shortcuts, in the order of `mic_hotkeys()`.
const MIC_HOTKEYS: [(i32, MicKey); 3] = [(2, MicKey::Mute), (3, MicKey::Up), (4, MicKey::Down)];

const CMD_CLOCK: usize = 100;
const CMD_RELOAD: usize = 101;
const CMD_LAUNCHER: usize = 104;
const CMD_OPEN_LAUNCHER: usize = 105;
const CMD_SETTINGS: usize = 106;
const CMD_TASKBAR: usize = 107;
const CMD_RESTORE_TASKBAR: usize = 108;
const CMD_OPEN_CONFIG: usize = 102;
const CMD_OPEN_LOG: usize = 103;
const CMD_ISLAND: usize = 109;
const CMD_MACNOTIF: usize = 110;
const CMD_DOCK: usize = 111;
const CMD_TOPBAR: usize = 112;
const CMD_CORNERS: usize = 113;
const CMD_QUIT: usize = 199;

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

pub struct App {
    hwnd: HWND,
    cfg: Config,
    /// One window per skin that is switched on.
    skins: Vec<Clock>,
/// Grid lines shown while skins are being moved.
grid_overlay: Option<crate::gridview::GridOverlay>,
    move_bar: Option<crate::movebar::MoveBar>,
    /// Win+D was sent to show the desktop; sent again to bring the windows back.
    desktop_shown: bool,
    launcher: Option<Launcher>,
    island: Option<Island>,
    macnotif: Option<MacNotif>,
    dock: Option<Dock>,
    topbar: Option<TopBar>,
    corners: Option<Corners>,
    sliver: Option<crate::sliver::Sliver>,
    settings: Option<Settings>,
    taskbar: Option<Taskbar>,
    /// Why the taskbar module last stopped on its own, shown in settings.
    taskbar_note: String,
    hotkey_ok: bool,
    /// Per mic shortcut: false when another app holds it.
    mic_hotkey_ok: [bool; 3],
    launchpad_hotkey_ok: bool,
    taskbar_created: u32,
    icon: HICON,
}

pub fn run(open_settings: bool) -> Result<()> {
    if !refuse_power_throttling() {
        crate::warn!("could not turn power throttling off");
    }
    let hwnd = unsafe { create_window()? };
    let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    APP_HWND.store(hwnd.0 as isize, std::sync::atomic::Ordering::Relaxed);
    // One out-of-process hook for foreground changes; Windows calls us only when the
    // active window changes, so this costs nothing in between.
    let _foreground_hook = unsafe {
        use windows::Win32::UI::Accessibility::SetWinEventHook;
        SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_foreground), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS)
    };
    let cfg = Config::load();
    let app = App { hwnd, cfg, skins: Vec::new(), grid_overlay: None, move_bar: None, desktop_shown: false, launcher: None, island: None, macnotif: None, dock: None, topbar: None, corners: None, sliver: None, settings: None, taskbar: None, taskbar_note: String::new(), hotkey_ok: false, mic_hotkey_ok: [true; 3], launchpad_hotkey_ok: true, taskbar_created, icon: crate::icon::create() };
    APP.with(|a| *a.borrow_mut() = Some(app));
    with_app(|app| {
        app.add_tray();
        if !dock_hides_taskbar(&app.cfg) {
            // In case Lumen did not get to do it when it last ended.
            crate::dock::restore_taskbar();
        }
        app.apply_modules();
        crate::guard::start();
        if open_settings {
            app.open_settings();
        }
    });
    check_updates(false);

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    APP.with(|a| {
        if let Some(app) = a.borrow_mut().take() {
            app.remove_tray();
            crate::taskbar::flyout::off();
        }
    });
    Ok(())
}

/// Messages for the launcher window, routed to the launcher module if it is on.
pub fn launcher_message(msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    with_app(|app| app.launcher.as_mut().and_then(|l| l.handle(msg, wp, lp))).flatten()
}

/// Messages for the island window, routed to the island module if it is on.
pub fn island_message(msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    with_app(|app| app.island.as_mut().and_then(|i| i.handle(msg, wp, lp))).flatten()
}

/// Messages for the notification window, routed to MacNotif if it is on.
pub fn macnotif_message(msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    with_app(|app| app.macnotif.as_mut().and_then(|m| m.handle(msg, wp, lp))).flatten()
}

/// Messages for the top bar and its menus. A power command runs with the app not borrowed, so
/// everything else keeps working while it asks "are you sure".
pub fn topbar_message(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) {
    match with_app(|app| app.topbar.as_mut().and_then(|t| t.handle(hwnd, msg, wp, lp))).flatten() {
        Some(topbar::Out::Power(cmd)) => topbar::power(cmd),
        Some(out) => {
            with_app(|app| app.topbar_request(out));
        }
        None => {}
    }
}

/// Messages for the settings window. Changes it makes are applied right after.
pub fn settings_message(msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    with_app(|app| {
        if msg == WM_TIMER && wp.0 == 2 {
            app.refresh_settings();
        }
        let r = app.settings.as_mut().and_then(|s| s.handle(msg, wp, lp));
        app.after_settings();
        r
    })
    .flatten()
}

/// Runs `f` on the app unless it is already borrowed (a re-entrant message), in which case
/// the message is simply not handled by app logic.
fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

impl App {
    fn apply_modules(&mut self) {
        self.sync_skins();
        crate::taskbar::flyout::sync(&self.cfg);
        match (self.cfg.modules.taskbar, self.taskbar.is_some()) {
            (true, false) => {
                self.taskbar_note.clear();
                self.taskbar = Some(Taskbar::create(&self.cfg.taskbar, self.hwnd));
                self.taskbar_update();
                crate::info!("taskbar module on");
            }
            (false, true) => {
                self.taskbar = None;
                crate::info!("taskbar module off");
            }
            _ => {}
        }
        match (self.cfg.modules.island, self.island.is_some()) {
            (true, false) => match Island::create(&self.cfg.island) {
                Ok(i) => {
                    self.island = Some(i);
                    self.register_mic_hotkeys();
                    crate::info!("island module on");
                }
                Err(e) => crate::error!("island module failed to start: {e}"),
            },
            (false, true) => {
                self.island = None;
                self.register_mic_hotkeys();
                crate::info!("island module off");
            }
            _ => {}
        }
        match (self.cfg.modules.macnotif, self.macnotif.is_some()) {
            (true, false) => match MacNotif::create(&self.cfg.macnotif) {
                Ok(m) => {
                    self.macnotif = Some(m);
                    crate::info!("macnotif module on");
                }
                Err(e) => crate::error!("macnotif module failed to start: {e}"),
            },
            (false, true) => {
                self.macnotif = None;
                crate::info!("macnotif module off");
            }
            _ => {}
        }
        match (self.cfg.modules.dock, self.dock.is_some()) {
            (true, false) => {
                self.dock = Dock::start(self.cfg.dock.clone(), self.hwnd, WM_DOCK);
                if self.dock.is_some() {
                    crate::info!("dock module on");
                }
            }
            (false, true) => {
                self.dock = None;
                crate::info!("dock module off");
            }
            _ => {}
        }
        match (dock_hides_taskbar(&self.cfg), self.sliver.is_some()) {
            (true, false) => match crate::sliver::Sliver::create() {
                Ok(s) => self.sliver = Some(s),
                Err(e) => crate::error!("could not keep the screen composed: {e}"),
            },
            (false, true) => self.sliver = None,
            _ => {}
        }
        match (self.cfg.modules.topbar, self.topbar.is_some()) {
            (true, false) => match TopBar::create(&self.cfg.topbar.autohide) {
                Ok(mut bar) => {
                    bar.set_look(&self.cfg.topbar, &self.cfg.island);
                    self.topbar = Some(bar);
                    crate::info!("top bar module on");
                }
                Err(e) => crate::error!("could not start the top bar: {e}"),
            },
            (false, true) => {
                self.topbar = None;
                crate::info!("top bar module off");
            }
            _ => {}
        }
        match (self.cfg.modules.hotcorners, self.corners.as_mut()) {
            (true, None) => {
                let replies = Replies { window: self.hwnd.0 as isize, launchpad: WM_OPEN_LAUNCHPAD, launcher: WM_OPEN_LAUNCHER };
                self.corners = Corners::start(replies, &self.cfg.hotcorners);
                if self.corners.is_some() {
                    crate::info!("hot corners module on");
                }
            }
            (true, Some(c)) => c.set_config(&self.cfg.hotcorners),
            (false, Some(_)) => {
                self.corners = None;
                crate::info!("hot corners module off");
            }
            (false, None) => {}
        }
        if let Some(i) = self.island.as_mut() {
            i.set_bar(self.cfg.modules.topbar.then(|| self.cfg.topbar.look()));
        }
        match (self.cfg.modules.launcher, self.launcher.is_some()) {
            (true, false) => match Launcher::create(&self.cfg.launcher, &self.cfg.appearance) {
                Ok(l) => {
                    self.launcher = Some(l);
                    self.register_mic_hotkeys(); // gives up a combination the launcher uses
                    self.register_hotkey();
                    crate::info!("launcher module on");
                }
                Err(e) => crate::error!("launcher module failed to start: {e}"),
            },
            (false, true) => {
                unsafe {
                    let _ = UnregisterHotKey(self.hwnd, HOTKEY_LAUNCHER);
                    let _ = KillTimer(self.hwnd, TIMER_HOTKEY_RETRY);
                }
                self.hotkey_ok = false;
                self.launcher = None;
                self.register_mic_hotkeys();
                crate::info!("launcher module off");
            }
            _ => {}
        }
        self.sync_launchpad();
        self.schedule_trim();
    }

    /// While any skin is in move mode: grid lines (if snapping is on), the Done bar, and the
    /// desktop shown (settings and other windows out of the way). All undone when moving ends.
    fn update_grid_overlay(&mut self) {
        let moving = self.skins.iter().any(|c| c.moving());
        if moving {
            // Before the grid exists: it covers the screen and must not count as a fullscreen app.
            crate::fullscreen::set_suspended(true);
        }
        if self.cfg.skin_grid && moving {
            if self.grid_overlay.is_none() {
                match crate::gridview::GridOverlay::show() {
                    Ok(o) => self.grid_overlay = Some(o),
                    Err(e) => crate::error!("grid overlay failed: {e}"),
                }
            }
        } else {
            self.grid_overlay = None;
        }
        if moving && self.move_bar.is_none() {
            match crate::movebar::MoveBar::show() {
                Ok(b) => self.move_bar = Some(b),
                Err(e) => crate::error!("move bar failed: {e}"),
            }
            if !self.desktop_shown {
                toggle_desktop();
                self.desktop_shown = true;
            }
        } else if !moving && self.move_bar.is_some() {
            self.move_bar = None;
            if self.desktop_shown {
                toggle_desktop();
                self.desktop_shown = false;
            }
            if let Some(s) = &self.settings {
                s.focus();
            }
        }
        if moving {
            // Order from the top: Done bar, skins being moved, grid.
            for c in self.skins.iter().filter(|c| c.moving()) {
                c.place();
            }
            if let Some(b) = &self.move_bar {
                b.raise();
            }
        } else {
            crate::fullscreen::set_suspended(false);
        }
    }

    /// Done clicked: every skin leaves move mode.
    fn finish_moving(&mut self) {
        for c in self.skins.iter_mut().filter(|c| c.moving()) {
            c.set_moving(false);
        }
        self.update_grid_overlay();
        self.clock_tick(true);
        self.refresh_settings();
    }

    /// Makes the skin windows match the config: windows for skins that were switched on,
    /// settings pushed to ones already running, windows closed for skins switched off.
    fn sync_skins(&mut self) {
        let want: Vec<ClockConfig> = if self.cfg.modules.clock { self.cfg.skins.iter().filter(|s| s.enabled).cloned().collect() } else { Vec::new() };
        self.skins.retain(|c| want.iter().any(|w| w.skin.eq_ignore_ascii_case(c.rel())));
        let root = self.cfg.clock.skins_path.clone();
        for w in &want {
            match self.skins.iter_mut().find(|c| c.rel().eq_ignore_ascii_case(&w.skin)) {
                Some(c) => c.apply_config(w),
                None => match Clock::create(w, &root) {
                    Ok(c) => {
                        crate::info!("skin on: {}", w.skin);
                        self.skins.push(c);
                    }
                    Err(e) => crate::error!("skin {} failed to start: {e}", w.skin),
                },
            }
        }
        crate::rainmeter::measure::allow_web(self.cfg.skin_web);
        crate::fullscreen::set_enabled(self.cfg.pause_in_fullscreen);
        for c in self.skins.iter_mut() {
            c.set_grid(self.cfg.skin_grid);
        }
        self.update_grid_overlay();
        if self.skins.is_empty() {
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_CLOCK);
            }
        } else {
            self.clock_tick(true);
        }
    }

    pub fn status(&self) -> Status {
        Status {
            hotkey_ok: self.hotkey_ok,
            mic_hotkey_ok: self.mic_hotkey_ok,
            launchpad_hotkey_ok: self.launchpad_hotkey_ok,
            skins_running: self.skins.iter().filter(|c| c.has_skin()).count(),
            skin_notes: self
                .skins
                .iter()
                .map(|c| {
                    let un = c.unsupported();
                    let note = if !c.has_skin() { "Couldn't be read. Check the log".to_string() } else if un.is_empty() { String::new() } else { format!("Not drawn yet: {}", un.join(", ")) };
                    (c.rel().to_string(), note)
                })
                .collect(),
            memory_mb: memory_mb(),
            autostart: crate::autostart::enabled(),
            apps: self.launcher.as_ref().map_or(0, |l| l.app_count()),
            taskbar: match &self.taskbar {
                Some(t) => t.status.clone(),
                None if crate::taskbar::helper_loaded() => {
                    "Off. The helper stays loaded in Explorer until Explorer restarts".into()
                }
                None if !self.taskbar_note.is_empty() => self.taskbar_note.clone(),
                None => "Off".into(),
            },
            translucenttb: crate::taskbar::translucenttb_running(),
            moving_skins: self.skins.iter().filter(|c| c.moving()).map(|c| c.rel().to_string()).collect(),
            skins_dir: if self.cfg.clock.skins_path.is_empty() {
                crate::rainmeter::Install::locate().skins.map(|p| p.display().to_string()).unwrap_or_default()
            } else {
                self.cfg.clock.skins_path.clone()
            },
        }
    }

    fn taskbar_update(&mut self) {
        if let Some(t) = self.taskbar.as_mut() {
            t.update();
        }
    }

    /// Applies a new configuration to every running module. `save` is false while a
    /// slider is being dragged (live preview) and true when it is released.
    fn apply_config(&mut self, cfg: Config, save: bool) {
        let hotkey_changed = cfg.launcher.hotkey != self.cfg.launcher.hotkey;
        let mic_changed = cfg.island.mic_controls != self.cfg.island.mic_controls || mic_hotkeys(&cfg.island) != mic_hotkeys(&self.cfg.island);
        self.cfg = cfg;
        if save {
            self.cfg.save();
        }
        if let Some(bar) = self.topbar.as_mut() {
            bar.set_mode(&self.cfg.topbar.autohide);
            bar.set_look(&self.cfg.topbar, &self.cfg.island);
        }
        self.apply_modules();
        if mic_changed {
            self.register_mic_hotkeys();
        }
        if let Some(l) = self.launcher.as_mut() {
            l.set_config(&self.cfg.launcher, &self.cfg.appearance);
        }
        if hotkey_changed && self.launcher.is_some() {
            self.hotkey_ok = false;
            self.register_hotkey();
        }
        if let Some(t) = self.taskbar.as_mut() {
            t.set_config(&self.cfg.taskbar);
        }
        if let Some(i) = self.island.as_mut() {
            i.set_config(&self.cfg.island);
        }
        if let Some(m) = self.macnotif.as_mut() {
            m.set_config(&self.cfg.macnotif);
        }
        if let Some(d) = &self.dock {
            d.set_config(self.cfg.dock.clone());
        }
        self.sync_launchpad();
    }

    /// Launchpad belongs to the Dock: without the Dock, or with it switched off, there is none.
    fn launchpad_available(&self) -> bool {
        self.dock.is_some() && self.cfg.dock.launchpad
    }

    fn open_launchpad(&self) {
        if let Some(d) = self.dock.as_ref().filter(|_| self.launchpad_available()) {
            d.launchpad();
        }
    }

    /// Shows or takes away the ways into Launchpad that live outside the Dock.
    fn sync_launchpad(&mut self) {
        let available = self.launchpad_available();
        if let Some(bar) = self.topbar.as_mut() {
            bar.set_launchpad(available);
        }
        self.register_launchpad_hotkey();
    }

    /// Registers the Launchpad shortcut while Launchpad is available. A taken one is retried
    /// every 15 s, like the launcher's.
    fn register_launchpad_hotkey(&mut self) {
        unsafe {
            let _ = UnregisterHotKey(self.hwnd, HOTKEY_LAUNCHPAD); // fails only when it was not registered
            let _ = KillTimer(self.hwnd, TIMER_LAUNCHPAD_RETRY);
        }
        let was = std::mem::replace(&mut self.launchpad_hotkey_ok, true);
        let combo = self.cfg.dock.launchpad_hotkey.clone();
        if !self.launchpad_available() || combo.is_empty() {
            return;
        }
        let Some((mods, vk)) = parse_hotkey(&combo) else {
            crate::error!("invalid Launchpad shortcut '{combo}'");
            self.launchpad_hotkey_ok = false;
            return;
        };
        if let Err(e) = unsafe { RegisterHotKey(self.hwnd, HOTKEY_LAUNCHPAD, mods | MOD_NOREPEAT, vk) } {
            if was {
                crate::warn!("Launchpad shortcut {combo} is taken ({e}); will keep retrying");
            }
            self.launchpad_hotkey_ok = false;
            unsafe { SetTimer(self.hwnd, TIMER_LAUNCHPAD_RETRY, 15_000, None) };
        }
    }



    /// Does what the Dock asked for.
    fn dock_requests(&mut self) {
        for out in self.dock.as_ref().map(Dock::take).unwrap_or_default() {
            match out {
                Out::Config(dock) => {
                    self.cfg.dock = *dock;
                    self.cfg.save();
                    self.sync_launchpad();
                    self.sync_settings();
                }
                Out::Launcher => match self.launcher.as_mut() {
                    Some(l) => l.toggle(true),
                    None => crate::dock::windows_search(),
                },
                Out::Settings => {
                    self.open_settings();
                    if let Some(s) = self.settings.as_mut() {
                        s.show_page(crate::settings::Page::Dock);
                    }
                }
                Out::Launched(name) => self.count_launch(&name),
                Out::QuitDock => self.set_dock(false),
                Out::QuitLumen => self.command(CMD_QUIT),
            }
        }
    }

    /// An app started from Launchpad ranks higher in the launcher too.
    fn count_launch(&mut self, name: &str) {
        let key = format!("{}:{name}", crate::launcher::item::Kind::App.tag());
        match self.launcher.as_mut() {
            Some(l) => l.count(&key),
            None => {
                let mut history = crate::launcher::history::History::load();
                history.record(&key);
                history.save();
            }
        }
    }

    /// Does what the top bar asked for.
    fn topbar_request(&mut self, out: topbar::Out) {
        match out {
            topbar::Out::Settings => {
                self.open_settings();
                if let Some(s) = self.settings.as_mut() {
                    s.show_page(crate::settings::Page::TopBar);
                }
            }
            topbar::Out::QuitBar => self.command(CMD_TOPBAR),
            topbar::Out::QuitLumen => self.command(CMD_QUIT),
            topbar::Out::Launchpad => self.open_launchpad(),
            topbar::Out::Power(cmd) => topbar::power(cmd),
        }
    }

    fn set_dock(&mut self, on: bool) {
        self.cfg.modules.dock = on;
        self.cfg.save();
        self.apply_modules();
        self.sync_settings();
    }

    fn open_settings(&mut self) {
        if let Some(s) = &self.settings {
            s.focus();
            return;
        }
        match Settings::open(&self.cfg, self.status()) {
            Ok(s) => self.settings = Some(s),
            Err(e) => crate::error!("could not open settings: {e}"),
        }
    }

    /// Undo for the taskbar: module off (saved), helper told to restore, composition reset.
    fn restore_taskbar(&mut self) {
        self.taskbar = None;
        self.cfg.modules.taskbar = false;
        // The Dock may stay, but not in place of the taskbar.
        self.cfg.dock.hide_taskbar = false;
        if let Some(d) = &self.dock {
            d.set_config(self.cfg.dock.clone());
        }
        self.cfg.save();
        crate::taskbar::restore_windows_look();
        // The restore covers the tray flyout too; the Dock or top bar may still want it.
        crate::taskbar::flyout::sync(&self.cfg);
        self.taskbar_note = "Restored to Windows' normal taskbar".into();
        crate::info!("taskbar restored to normal");
        self.sync_settings();
    }

    /// The configuration changed outside the settings window (tray, clock dragged).
    fn sync_settings(&mut self) {
        let cfg = self.cfg.clone();
        let status = self.status();
        if let Some(s) = self.settings.as_mut() {
            s.sync(&cfg);
            s.set_status(status);
        }
    }

    fn refresh_settings(&mut self) {
        let status = self.status();
        if let Some(s) = self.settings.as_mut() {
            s.set_status(status);
        }
    }

    /// Applies what the settings window changed; drops the window once it is closed.
    fn after_settings(&mut self) {
        let Some(s) = self.settings.as_mut() else { return };
        let changes = s.take_changes();
        let closed = s.closed;
        let any = !changes.is_empty();
        for change in changes {
            match change {
                Change::Config(cfg) => self.apply_config(*cfg, true),
                Change::Preview(cfg) => self.apply_config(*cfg, false),
                Change::MoveSkin(which, on) => {
                    // Skins move independently: only the named one changes state.
                    for c in self.skins.iter_mut().filter(|c| c.rel().eq_ignore_ascii_case(&which)) {
                        c.set_moving(on);
                    }
                    self.update_grid_overlay();
                    self.clock_tick(true);
                }
                Change::MacNotifTest => {
                    if let Some(m) = self.macnotif.as_mut() {
                        m.post_sample();
                    }
                }
                Change::MacNotifAppTest(k) => crate::winnotif::test_toast(k),
                Change::RestoreTaskbar => self.restore_taskbar(),
                Change::RestartExplorer => {
                    self.restore_taskbar();
                    crate::taskbar::restart_explorer();
                }
                Change::QuitTranslucentTB => {
                    crate::launcher::shell::execute("open", "taskkill.exe", "/IM TranslucentTB.exe", None);
                }
                Change::Autostart(on) => {
                    crate::autostart::set(on);
                }
                Change::ReloadSkin => {
                    for c in self.skins.iter_mut() {
                        c.reload();
                    }
                    self.clock_tick(true);
                }
                Change::RecordingHotkey(true) => unsafe {
                    let _ = UnregisterHotKey(self.hwnd, HOTKEY_LAUNCHER);
                    let _ = KillTimer(self.hwnd, TIMER_HOTKEY_RETRY);
                    self.release_mic_hotkeys();
                    let _ = UnregisterHotKey(self.hwnd, HOTKEY_LAUNCHPAD);
                    let _ = KillTimer(self.hwnd, TIMER_LAUNCHPAD_RETRY);
                },
                Change::RecordingHotkey(false) => {
                    self.register_launchpad_hotkey();
                    self.register_mic_hotkeys();
                    if self.launcher.is_some() {
                        self.register_hotkey();
                    }
                }
            }
        }
        if closed {
            self.settings = None;
            self.schedule_trim();
        } else if any {
            self.refresh_settings();
        }
    }

    /// Registers the launcher hotkey. If another app holds it (PowerToys Run uses
    /// Alt+Space too), retry every 15 s so Lumen takes over as soon as it is free.
    fn register_hotkey(&mut self) {
        let Some((mods, vk)) = parse_hotkey(&self.cfg.launcher.hotkey) else {
            crate::error!("invalid launcher hotkey '{}'", self.cfg.launcher.hotkey);
            return;
        };
        unsafe {
            let _ = UnregisterHotKey(self.hwnd, HOTKEY_LAUNCHER);
            match RegisterHotKey(self.hwnd, HOTKEY_LAUNCHER, mods | MOD_NOREPEAT, vk) {
                Ok(()) => {
                    if !self.hotkey_ok {
                        crate::info!("launcher hotkey {} registered", self.cfg.launcher.hotkey);
                    }
                    self.hotkey_ok = true;
                    let _ = KillTimer(self.hwnd, TIMER_HOTKEY_RETRY);
                }
                Err(e) => {
                    if self.hotkey_ok || GetLastErrorOnce::first() {
                        crate::warn!("{} is taken by another app ({e}); will keep retrying", self.cfg.launcher.hotkey);
                    }
                    self.hotkey_ok = false;
                    SetTimer(self.hwnd, TIMER_HOTKEY_RETRY, 15_000, None);
                }
            }
        }
    }

    fn release_mic_hotkeys(&self) {
        unsafe {
            for (id, _) in MIC_HOTKEYS {
                let _ = UnregisterHotKey(self.hwnd, id); // fails only when it was not registered
            }
            let _ = KillTimer(self.hwnd, TIMER_MIC_RETRY);
        }
    }

    /// Registers the mic shortcuts while the island and its mic controls are on. Taken ones are
    /// retried every 15 s, like the launcher's.
    fn register_mic_hotkeys(&mut self) {
        self.release_mic_hotkeys();
        let was = std::mem::replace(&mut self.mic_hotkey_ok, [true; 3]);
        if self.island.is_none() || !self.cfg.island.mic_controls {
            return;
        }
        for (i, (id, key)) in MIC_HOTKEYS.into_iter().enumerate() {
            let combo = mic_hotkeys(&self.cfg.island)[i];
            if combo.is_empty() {
                continue;
            }
            let Some((mods, vk)) = parse_hotkey(combo) else {
                crate::error!("invalid mic shortcut '{combo}'");
                self.mic_hotkey_ok[i] = false;
                continue;
            };
            // The launcher keeps its own combination.
            if self.cfg.modules.launcher && same_hotkey(combo, &self.cfg.launcher.hotkey) {
                if was[i] {
                    crate::warn!("mic shortcut {combo} is the launcher's shortcut; not registered");
                }
                self.mic_hotkey_ok[i] = false;
                continue;
            }
            // Holding a volume shortcut keeps moving the level; mute must flip once per press.
            let mods = if key == MicKey::Mute { mods | MOD_NOREPEAT } else { mods };
            if let Err(e) = unsafe { RegisterHotKey(self.hwnd, id, mods, vk) } {
                if was[i] {
                    crate::warn!("mic shortcut {combo} is taken ({e}); will keep retrying");
                }
                self.mic_hotkey_ok[i] = false;
                unsafe { SetTimer(self.hwnd, TIMER_MIC_RETRY, 15_000, None) };
            }
        }
    }

    fn clock_tick(&mut self, force: bool) {
        if self.skins.is_empty() {
            return;
        }
        // One timer for all skins: wake when the soonest one needs a redraw.
        let delay = self.skins.iter_mut().map(|c| c.tick(force)).min().unwrap_or(30_000);
        let delay = watch_delay(delay, crate::fullscreen::desktop_is_foreground());
        unsafe {
            // Coalescable: lets Windows batch our wake-up with others to save power.
            SetCoalescableTimer(self.hwnd, TIMER_CLOCK, delay, None, 30);
        }
    }

    /// Shortly after startup or a module change, hand unused pages back to Windows.
    fn schedule_trim(&self) {
        unsafe {
            SetTimer(self.hwnd, TIMER_TRIM, 3_000, None);
        }
    }

    fn add_tray(&self) {
        let mut nid = self.nid();
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = self.icon;
        copy_wide(&mut nid.szTip, "Lumen");
        unsafe {
            let _ = Shell_NotifyIconW(NIM_ADD, &nid);
            nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &nid);
        }
    }

    fn remove_tray(&self) {
        let nid = self.nid();
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
    }

    fn nid(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            ..Default::default()
        }
    }

    fn show_menu(&mut self) {
        unsafe {
            let Ok(menu) = CreatePopupMenu() else { return };
            let check = |on: bool| if on { MF_CHECKED } else { MF_UNCHECKED };
            let _ = AppendMenuW(menu, MF_STRING, CMD_SETTINGS, w!("Settings"));
            if self.launcher.is_some() {
                let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN_LAUNCHER, w!("Open launcher"));
            }
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(menu, MF_STRING | check(self.cfg.modules.clock), CMD_CLOCK, w!("Skins"));
            let _ = AppendMenuW(menu, MF_STRING | check(self.cfg.modules.launcher), CMD_LAUNCHER, w!("Launcher"));
            let _ = AppendMenuW(menu, MF_STRING | check(self.cfg.modules.taskbar), CMD_TASKBAR, w!("Window blur"));
            let _ = AppendMenuW(menu, MF_STRING | check(self.cfg.modules.island), CMD_ISLAND, w!("Island"));
            let _ = AppendMenuW(menu, MF_STRING | check(self.cfg.modules.macnotif), CMD_MACNOTIF, w!("Notifications"));
            let _ = AppendMenuW(menu, MF_STRING | check(self.cfg.modules.dock), CMD_DOCK, w!("Dock"));
            let _ = AppendMenuW(menu, MF_STRING | check(self.cfg.modules.topbar), CMD_TOPBAR, w!("Top bar"));
            let _ = AppendMenuW(menu, MF_STRING | check(self.cfg.modules.hotcorners), CMD_CORNERS, w!("Hot corners"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(menu, MF_STRING, CMD_RELOAD, w!("Reload skin"));
            let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN_CONFIG, w!("Open settings file"));
            let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN_LOG, w!("Open log folder"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(menu, MF_STRING, CMD_RESTORE_TASKBAR, w!("Restore normal taskbar"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, w!("Quit Lumen"));

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            // Required so the menu closes when the user clicks elsewhere.
            let _ = SetForegroundWindow(self.hwnd);
            let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, 0, self.hwnd, None);
            let _ = DestroyMenu(menu);
            self.command(cmd.0 as usize);
        }
    }

    fn command(&mut self, cmd: usize) {
        match cmd {
            CMD_CLOCK => {
                self.cfg.modules.clock = !self.cfg.modules.clock;
                self.cfg.save();
                self.apply_modules();
            }
            CMD_SETTINGS => self.open_settings(),
            CMD_RESTORE_TASKBAR => self.restore_taskbar(),
            CMD_TASKBAR => {
                self.cfg.modules.taskbar = !self.cfg.modules.taskbar;
                self.cfg.save();
                self.apply_modules();
                self.sync_settings();
            }
            CMD_LAUNCHER => {
                self.cfg.modules.launcher = !self.cfg.modules.launcher;
                self.cfg.save();
                self.apply_modules();
            }
            CMD_ISLAND => {
                self.cfg.modules.island = !self.cfg.modules.island;
                self.cfg.save();
                self.apply_modules();
                self.sync_settings();
            }
            CMD_MACNOTIF => {
                self.cfg.modules.macnotif = !self.cfg.modules.macnotif;
                self.cfg.save();
                self.apply_modules();
                self.sync_settings();
            }
            CMD_DOCK => self.set_dock(!self.cfg.modules.dock),
            CMD_TOPBAR => {
                self.cfg.modules.topbar = !self.cfg.modules.topbar;
                self.cfg.save();
                self.apply_modules();
                self.sync_settings();
            }
            CMD_CORNERS => {
                self.cfg.modules.hotcorners = !self.cfg.modules.hotcorners;
                self.cfg.save();
                self.apply_modules();
                self.sync_settings();
            }
            CMD_OPEN_LAUNCHER => {
                if let Some(l) = self.launcher.as_mut() {
                    l.show();
                }
            }
            CMD_RELOAD => {
                for c in self.skins.iter_mut() {
                    c.reload();
                }
                self.clock_tick(true);
            }
            CMD_OPEN_CONFIG => open(&crate::config::path().to_string_lossy()),
            CMD_OPEN_LOG => open(&crate::log::dir().to_string_lossy()),
            CMD_QUIT => unsafe {
                let _ = DestroyWindow(self.hwnd);
            },
            _ => {}
        }
    }

    fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_TRAY => {
                // NOTIFYICON_VERSION_4: the event is in the low word of lParam.
                let event = (lp.0 & 0xFFFF) as u32;
                if event == WM_CONTEXTMENU || event == WM_RBUTTONUP {
                    self.show_menu();
                } else if event == WM_LBUTTONUP || event == NIN_SELECT || event == NIN_SELECT + 1 {
                    self.open_settings();
                }
                Some(LRESULT(0))
            }
            WM_HOTKEY => {
                if let Some((_, key)) = MIC_HOTKEYS.into_iter().find(|(id, _)| *id == wp.0 as i32) {
                    if let Some(i) = self.island.as_mut() {
                        i.mic_key(key);
                    }
                    return Some(LRESULT(0));
                }
                crate::info!("shortcut pressed");
                if wp.0 as i32 == HOTKEY_LAUNCHPAD {
                    self.open_launchpad();
                }
                if wp.0 as i32 == HOTKEY_LAUNCHER {
                    if let Some(l) = self.launcher.as_mut() {
                        l.toggle(true);
                    }
                }
                Some(LRESULT(0))
            }
            WM_TASKBAR_EVENT => {
                // Bursts of window events collapse into one check 60 ms later.
                unsafe {
                    SetTimer(self.hwnd, TIMER_TASKBAR, 60, None);
                }
                Some(LRESULT(0))
            }
            WM_SKIN_MOUSE => {
                let h = wp.0 as isize;
                let (kind, x, y) = ((lp.0 & 0xFF) as u8, ((lp.0 >> 8) & 0xFFFF) as i16 as i32, ((lp.0 >> 24) & 0xFFFF) as i16 as i32);
                if let Some(c) = self.skins.iter_mut().find(|c| c.hwnd().0 as isize == h) {
                    c.mouse(kind, x, y);
                }
                Some(LRESULT(0))
            }
            WM_CLOCK_MOVED => {
                // The window that was dragged says who it is (wParam), so every skin keeps its own spot.
                let h = wp.0 as isize;
                let moved = self.skins.iter_mut().find(|c| c.hwnd().0 as isize == h).map(|c| (c.rel().to_string(), c.read_position()));
                if let Some((rel, (x, y))) = moved {
                    if let Some(s) = self.cfg.skin_mut(&rel) {
                        s.x = Some(x);
                        s.y = Some(y);
                    }
                    self.cfg.save();
                    crate::info!("{rel} moved to {x},{y}");
                }
                self.sync_settings();
                Some(LRESULT(0))
            }
            WM_FOREGROUND => {
                if let Some(bar) = self.topbar.as_mut() {
                    bar.foreground_changed();
                }
                if let Some(front) = desktop_in_front() {
                    for c in self.skins.iter_mut() {
                        c.set_desktop_in_front(front);
                    }
                }
                if !self.skins.is_empty() {
                    unsafe { SetTimer(self.hwnd, TIMER_DESKTOP, DESKTOP_SETTLE_MS, None) };
                }
                Some(LRESULT(0))
            }
            WM_COPYDATA => {
                // `lumen --notify`: "titletextappexeurl" from another process.
                let cds = unsafe { (lp.0 as *const windows::Win32::System::DataExchange::COPYDATASTRUCT).as_ref() };
                let mut posted = false;
                if let (Some(cds), Some(m)) = (cds, self.macnotif.as_mut()) {
                    if cds.dwData == NOTIFY_MAGIC && !cds.lpData.is_null() && cds.cbData < 16_384 {
                        let bytes = unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) };
                        let text = String::from_utf8_lossy(bytes);
                        let mut f = text.split('').map(str::to_string);
                        posted = true;
                        m.post(Notice { title: f.next().unwrap_or_default(), text: f.next().unwrap_or_default(), app: f.next().unwrap_or_default(), exe: f.next().unwrap_or_default(), url: f.next().unwrap_or_default(), progress: None, image: String::new() });
                    }
                }
                Some(LRESULT(posted as isize))
            }
            WM_MOVE_DONE => {
                self.finish_moving();
                Some(LRESULT(0))
            }
            WM_MACNOTIF_TEST => {
                if let Some(m) = self.macnotif.as_mut() {
                    m.post_sample();
                }
                Some(LRESULT(0))
            }
            WM_DOCK => {
                self.dock_requests();
                Some(LRESULT(0))
            }
            WM_RESTORE_TASKBAR => {
                // Or the save below would write "Dock on" back over what the command saved.
                self.cfg.modules.dock = false;
                self.apply_modules();
                self.restore_taskbar();
                Some(LRESULT(0))
            }
            WM_OPEN_SETTINGS => {
                self.open_settings();
                Some(LRESULT(0))
            }
            crate::update::WM_UPDATE => {
                unsafe { on_update_result(self.hwnd, wp.0 != 0) };
                Some(LRESULT(0))
            }
            crate::update::WM_UPDATE_DONE => {
                unsafe { on_update_done(self.hwnd, wp.0 != 0) };
                Some(LRESULT(0))
            }
            WM_OPEN_LAUNCHPAD => {
                self.open_launchpad();
                Some(LRESULT(0))
            }
            WM_OPEN_LAUNCHER => {
                if let Some(l) = self.launcher.as_mut() {
                    l.show();
                }
                Some(LRESULT(0))
            }
            WM_TIMER => {
                match wp.0 {
                    TIMER_CLOCK => self.clock_tick(false),
                    TIMER_TASKBAR => unsafe {
                        let _ = KillTimer(self.hwnd, TIMER_TASKBAR);
                        self.taskbar_update();
                    },
                    crate::taskbar::TAP_RETRY_TIMER => {
                        unsafe {
                            let _ = KillTimer(self.hwnd, crate::taskbar::TAP_RETRY_TIMER);
                        }
                        self.taskbar_update();
                        self.refresh_settings();
                    }
                    TIMER_TASKBAR_ATTACH => {
                        unsafe {
                            let _ = KillTimer(self.hwnd, TIMER_TASKBAR_ATTACH);
                        }
                        if let Some(t) = self.taskbar.as_mut() {
                            t.attach();
                            t.update();
                        }
                        self.refresh_settings();
                    }
                    TIMER_DESKTOP => {
                        unsafe {
                            let _ = KillTimer(self.hwnd, TIMER_DESKTOP);
                        }
                        // Ticking settles each skin and arms the desktop watch.
                        self.clock_tick(false);
                    }
                    TIMER_HOTKEY_RETRY => {
                        if self.launcher.is_some() {
                            self.register_hotkey();
                        }
                    }
                    TIMER_MIC_RETRY => self.register_mic_hotkeys(),
                    TIMER_LAUNCHPAD_RETRY => self.register_launchpad_hotkey(),
                    TIMER_TRIM => unsafe {
                        trim_working_set();
                        if !release_free_heap() {
                            crate::warn!("could not release free heap memory");
                        }
                        SetTimer(self.hwnd, TIMER_TRIM, HEAP_RELEASE_MS, None);
                    },
                    _ => {}
                }
                Some(LRESULT(0))
            }
            WM_POWERBROADCAST => {
                if wp.0 as u32 == PBT_APMRESUMEAUTOMATIC || wp.0 as u32 == PBT_APMRESUMESUSPEND {
                    crate::info!("resumed from sleep");
                    self.clock_tick(true);
                }
                Some(LRESULT(1))
            }
            WM_TIMECHANGE | WM_DISPLAYCHANGE | WM_DPICHANGED => {
                self.clock_tick(true);
                None
            }
            WM_SETTINGCHANGE => {
                // Work area or locale changes can move or re-text the clock.
                self.clock_tick(true);
                None
            }
            m if m == self.taskbar_created && m != 0 => {
                // Explorer restarted: the tray icon is gone, put it back.
                crate::info!("Explorer restarted, re-adding tray icon");
                self.add_tray();
                if let Some(bar) = self.topbar.as_mut() {
                    bar.explorer_restarted();
                }
                crate::taskbar::flyout::explorer_restarted(&self.cfg);
                if let Some(t) = self.taskbar.as_mut() {
                    if t.explorer_restarted() {
                        // Give the new taskbar a moment to build its XAML tree.
                        unsafe {
                            SetTimer(self.hwnd, TIMER_TASKBAR_ATTACH, 3000, None);
                        }
                    } else {
                        self.taskbar_note = t.status.clone();
                        self.taskbar = None;
                        self.cfg.modules.taskbar = false;
                        self.cfg.save();
                        self.sync_settings();
                    }
                }
                self.clock_tick(true);
                Some(LRESULT(0))
            }
            // Windows ends the process without unwinding at sign-out and shutdown, so the Dock
            // has to hand the taskbar back now. A cancelled shutdown arrives with `wp` 0.
            WM_ENDSESSION if wp.0 != 0 => {
                self.dock = None;
                Some(LRESULT(0))
            }
            WM_DESTROY => {
                // Gives up its timers and notifications while the window is still there.
                self.corners = None;
                unsafe { PostQuitMessage(0) };
                Some(LRESULT(0))
            }
            _ => None,
        }
    }
}

/// Whether this configuration has the Dock keeping the Windows taskbar hidden.
fn dock_hides_taskbar(cfg: &Config) -> bool {
    cfg.modules.dock && cfg.dock.hide_taskbar
}

unsafe fn create_window() -> Result<HWND> {
    let instance = GetModuleHandleW(None)?;
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wndproc),
        hInstance: instance.into(),
        lpszClassName: w!("LumenApp"),
        ..Default::default()
    };
    RegisterClassExW(&class);
    // A hidden top-level window (not message-only) so it receives broadcasts such as
    // TaskbarCreated, WM_TIMECHANGE and WM_DISPLAYCHANGE.
    CreateWindowExW(WS_EX_TOOLWINDOW, w!("LumenApp"), w!("Lumen"), WS_POPUP, 0, 0, 0, 0, None, None, instance, None)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match with_app(|app| app.handle(msg, wp, lp)) {
        Some(Some(r)) => return r,
        // The app was busy with another message (re-entrancy). A dropped shortcut press would
        // look like the keybind "stopped working", so queue it again.
        None if msg == WM_HOTKEY => {
            crate::warn!("shortcut arrived while Lumen was busy; retrying");
            let _ = PostMessageW(hwnd, msg, wp, lp);
            return LRESULT(0);
        }
        _ => {}
    }
    if msg == WM_DESTROY {
        PostQuitMessage(0);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

fn open(target: &str) {
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(target), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

fn copy_wide(dst: &mut [u16], s: &str) {
    for (d, c) in dst.iter_mut().zip(s.encode_utf16().chain(std::iter::once(0))) {
        *d = c;
    }
}

/// Memory only Lumen uses, the figure Task Manager shows. The full working set also counts Windows' own
/// DLL pages shared with every other app, so it is only the fallback for Windows before 22H2.
fn memory_mb() -> f32 {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS_EX2::default();
    let p = &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS;
    let bytes = unsafe {
        if GetProcessMemoryInfo(GetCurrentProcess(), p, std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32).is_ok() {
            c.PrivateWorkingSetSize
        } else {
            let _ = GetProcessMemoryInfo(GetCurrentProcess(), p, std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32);
            c.WorkingSetSize
        }
    };
    bytes as f32 / (1024.0 * 1024.0)
}

/// Keeps Windows from running Lumen in efficiency mode. Its windows are small overlays, so Windows may
/// otherwise give it slow cores and coarse timers while other programs load the machine.
pub fn refuse_power_throttling() -> bool {
    use windows::Win32::System::Threading::{
        GetCurrentProcess, ProcessPowerThrottling, SetProcessInformation, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE,
    };
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        // Controlled and clear: both kinds of throttling are off.
        StateMask: 0,
    };
    unsafe {
        SetProcessInformation(GetCurrentProcess(), ProcessPowerThrottling, std::ptr::from_ref(&state).cast(), std::mem::size_of_val(&state) as u32).is_ok()
    }
}

/// Working set Lumen keeps resident. Emptying it (or Windows trimming it under memory pressure)
/// sends the island and notification code to disk, so the next open stalls for seconds.
const PINNED_WS_MIN: usize = 50 << 20;
const PINNED_WS_MAX: usize = 400 << 20;

/// Locks `PINNED_WS_MIN` bytes into the working set so low memory cannot page the overlays out.
pub fn pin_working_set() -> bool {
    use windows::Win32::System::Memory::{SetProcessWorkingSetSizeEx, QUOTA_LIMITS_HARDWS_MIN_ENABLE};
    use windows::Win32::System::Threading::GetCurrentProcess;
    unsafe { SetProcessWorkingSetSizeEx(GetCurrentProcess(), PINNED_WS_MIN, PINNED_WS_MAX, QUOTA_LIMITS_HARDWS_MIN_ENABLE).is_ok() }
}

/// How often free heap pages go back to Windows, so a burst of work does not stay allocated.
const HEAP_RELEASE_MS: u32 = 120_000;

/// Decommits what every heap holds but no longer uses. Memory in use is not touched or paged out.
fn release_free_heap() -> bool {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Memory::{HeapOptimizeResources, HeapSetInformation};
    /// `HEAP_OPTIMIZE_RESOURCES_INFORMATION`, version 1.
    #[repr(C)]
    struct Request {
        version: u32,
        flags: u32,
    }
    let request = Request { version: 1, flags: 0 };
    unsafe {
        HeapSetInformation(HANDLE::default(), HeapOptimizeResources, Some(std::ptr::from_ref(&request).cast()), std::mem::size_of::<Request>()).is_ok()
    }
}

unsafe fn trim_working_set() {
    if !pin_working_set() {
        crate::warn!("could not pin the working set");
    }
}

/// Logs a taken hotkey once per run instead of every retry.
struct GetLastErrorOnce;

impl GetLastErrorOnce {
    fn first() -> bool {
        use std::sync::atomic::{AtomicBool, Ordering};
        static SEEN: AtomicBool = AtomicBool::new(false);
        !SEEN.swap(true, Ordering::Relaxed)
    }
}

/// Mute, volume up, volume down.
fn mic_hotkeys(c: &crate::config::IslandConfig) -> [&str; 3] {
    [&c.mic_mute_hotkey, &c.mic_up_hotkey, &c.mic_down_hotkey]
}

/// Whether two shortcuts are the same keys, whatever their order or spelling.
fn same_hotkey(a: &str, b: &str) -> bool {
    parse_hotkey(a).is_some_and(|k| parse_hotkey(b) == Some(k))
}

/// "Alt+Space", "Win+Alt+Space", "Ctrl+Shift+K", "Alt+F1" → (modifiers, virtual key).
pub fn parse_hotkey(s: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    let mut mods = HOT_KEY_MODIFIERS(0);
    let mut key = None;
    for part in s.split('+').map(|p| p.trim().to_ascii_lowercase()) {
        match part.as_str() {
            "alt" => mods |= MOD_ALT,
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "shift" => mods |= MOD_SHIFT,
            "win" | "windows" => mods |= MOD_WIN,
            "space" => key = Some(VK_SPACE.0 as u32),
            "enter" => key = Some(VK_RETURN.0 as u32),
            "tab" => key = Some(VK_TAB.0 as u32),
            "up" => key = Some(VK_UP.0 as u32),
            "down" => key = Some(VK_DOWN.0 as u32),
            "left" => key = Some(VK_LEFT.0 as u32),
            "right" => key = Some(VK_RIGHT.0 as u32),
            "pageup" => key = Some(VK_PRIOR.0 as u32),
            "pagedown" => key = Some(VK_NEXT.0 as u32),
            p if p.len() == 1 && p.chars().all(|c| c.is_ascii_alphanumeric()) => key = Some(p.to_ascii_uppercase().as_bytes()[0] as u32),
            p if p.starts_with('f') && p[1..].parse::<u32>().is_ok_and(|n| (1..=24).contains(&n)) => {
                key = Some(VK_F1.0 as u32 + p[1..].parse::<u32>().ok()? - 1)
            }
            _ => return None,
        }
    }
    Some((mods, key?))
}

/// Win+D: minimizes every window (or restores them when pressed again).
fn toggle_desktop() {
    unsafe {
        keybd_event(VK_LWIN.0 as u8, 0, KEYBD_EVENT_FLAGS(0), 0);
        keybd_event(b'D', 0, KEYBD_EVENT_FLAGS(0), 0);
        keybd_event(b'D', 0, KEYEVENTF_KEYUP, 0);
        keybd_event(VK_LWIN.0 as u8, 0, KEYEVENTF_KEYUP, 0);
    }
}

#[cfg(test)]
mod hotkey_tests {
    use super::same_hotkey;

    #[test]
    fn same_hotkey_compares_keys_not_text() {
        assert!(same_hotkey("Ctrl+Alt+M", "alt + ctrl + m"));
        assert!(!same_hotkey("Ctrl+Alt+M", "Ctrl+M"));
        assert!(!same_hotkey("", ""));
        assert!(!same_hotkey("nonsense", "nonsense"));
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::System::Memory::{GetProcessWorkingSetSizeEx, QUOTA_LIMITS_HARDWS_MIN_ENABLE};
    use windows::Win32::System::Threading::GetCurrentProcess;

    #[test]
    fn the_taskbar_stays_hidden_only_for_a_running_dock() {
        let mut cfg = crate::config::Config::default();
        cfg.modules.dock = true;
        cfg.dock.hide_taskbar = true;
        assert!(super::dock_hides_taskbar(&cfg));
        cfg.dock.hide_taskbar = false;
        assert!(!super::dock_hides_taskbar(&cfg));
        cfg.dock.hide_taskbar = true;
        cfg.modules.dock = false;
        assert!(!super::dock_hides_taskbar(&cfg));
    }

    #[test]
    fn pin_working_set_sets_a_hard_minimum() {
        assert!(super::pin_working_set(), "SetProcessWorkingSetSizeEx failed");
        let (mut min, mut max, mut flags) = (0usize, 0usize, 0u32);
        unsafe { GetProcessWorkingSetSizeEx(GetCurrentProcess(), &mut min, &mut max, &mut flags).unwrap() };
        assert!(min >= super::PINNED_WS_MIN, "minimum working set not raised: {min}");
        assert!(flags & QUOTA_LIMITS_HARDWS_MIN_ENABLE.0 != 0, "minimum is not hard, Windows can still trim it");
    }

    #[test]
    fn free_heap_memory_can_be_handed_back() {
        let block = std::hint::black_box(vec![1u8; 1 << 20]);
        drop(block);
        assert!(super::release_free_heap(), "HeapSetInformation failed");
        assert!(super::refuse_power_throttling(), "SetProcessInformation failed");
    }

    #[test]
    fn memory_figure_follows_lumens_own_memory() {
        let before = super::memory_mb();
        assert!(before > 0.0);
        let block = std::hint::black_box(vec![1u8; 64 << 20]);
        let grown = super::memory_mb() - before;
        assert!((48.0..96.0).contains(&grown), "64 MB of own memory showed as {grown} MB");
        drop(block);
    }

    #[test]
    fn nothing_empties_the_working_set() {
        for (name, src) in [("app.rs", include_str!("app.rs")), ("launcher/mod.rs", include_str!("launcher/mod.rs"))] {
            let calls = src.lines().filter(|l| !l.trim_start().starts_with("//") && l.contains(concat!("Empty", "WorkingSet("))).count();
            assert_eq!(calls, 0, "{name} empties the working set; overlays page in from disk after that");
        }
    }
}

#[cfg(test)]
mod desktop_watch_tests {
    use super::{watch_delay, DESKTOP_WATCH_MS};

    #[test]
    fn skins_are_watched_only_while_the_desktop_is_in_front() {
        assert_eq!(watch_delay(30_000, true), DESKTOP_WATCH_MS);
        assert_eq!(watch_delay(200, true), 200);
        assert_eq!(watch_delay(30_000, false), 30_000);
    }
}
