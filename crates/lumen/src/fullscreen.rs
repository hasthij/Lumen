//! Is a game or other fullscreen app in front? Every Lumen window that floats above other
//! windows (island, notifications, launcher, skins) stays hidden and idle while it is:
//! windows over an exclusive-fullscreen game make it flicker, minimise or drop out of fullscreen.
//!
//! `SHQueryUserNotificationState` only reports Direct3D exclusive fullscreen. OpenGL and Java
//! games (Minecraft) and borderless-fullscreen games show up as "busy" at best, so the
//! foreground window is also compared against its monitor.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::OnceLock;
use std::time::Instant;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::Shell::{SHQueryUserNotificationState, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetDesktopWindow, GetForegroundWindow, GetShellWindow, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible, GWL_STYLE, WS_CAPTION,
};

/// How long an answer is reused. Short enough to react within a frame or two of a game starting.
const CACHE_MS: u64 = 150;

/// What is in front, from least to most intrusive to hide for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Nothing special.
    None = 0,
    /// A fullscreen app that Windows calls "busy" or a window covering its whole monitor
    /// (borderless or OpenGL fullscreen games, F11 video).
    Covering = 1,
    /// Direct3D exclusive fullscreen or a presentation.
    Exclusive = 2,
}

impl Level {
    fn from_u8(v: u8) -> Level {
        match v {
            2 => Level::Exclusive,
            1 => Level::Covering,
            _ => Level::None,
        }
    }
}

/// The "Pause in fullscreen" setting (General page). Off: Lumen never hides for games.
static ENABLED: AtomicBool = AtomicBool::new(true);
static LEVEL: AtomicU8 = AtomicU8::new(0);
static CHECKED_MS: AtomicU64 = AtomicU64::new(u64::MAX);
static START: OnceLock<Instant> = OnceLock::new();
/// Checks only report exclusive games until this time; `u64::MAX` while suspended. See `set_suspended`.
static SUSPENDED_UNTIL_MS: AtomicU64 = AtomicU64::new(0);

/// Windows needs a moment to notice that Lumen's own overlay is gone.
const RESUME_GRACE_MS: u64 = 1_000;

/// Applies the General-page setting; takes effect on the next check.
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
    CHECKED_MS.store(u64::MAX, Ordering::Relaxed);
}

/// While skins are being moved Lumen covers the screen with its own grid, which Windows reports
/// as a fullscreen app. Suspended, that overlay can't make Lumen hide its own windows.
pub fn set_suspended(on: bool) {
    let was = SUSPENDED_UNTIL_MS.load(Ordering::Relaxed) == u64::MAX;
    if was == on {
        return;
    }
    SUSPENDED_UNTIL_MS.store(if on { u64::MAX } else { now_ms() + RESUME_GRACE_MS }, Ordering::Relaxed);
    CHECKED_MS.store(u64::MAX, Ordering::Relaxed);
}

fn now_ms() -> u64 {
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Something is fullscreen in front: Lumen's floating windows must hide and stop drawing.
pub fn any() -> bool {
    level() >= Level::Covering
}

/// A game in exclusive fullscreen or a presentation. Never draw over it, whatever the settings say.
pub fn exclusive() -> bool {
    level() >= Level::Exclusive
}

/// The cached current level; asks Windows at most every `CACHE_MS`.
pub fn level() -> Level {
    if !ENABLED.load(Ordering::Relaxed) {
        return Level::None;
    }
    let now = now_ms();
    let last = CHECKED_MS.load(Ordering::Relaxed);
    if last == u64::MAX || now.saturating_sub(last) >= CACHE_MS {
        let l = reported(probe(), now < SUSPENDED_UNTIL_MS.load(Ordering::Relaxed));
        // Skins and overlays vanish on this, so say what caused it.
        if LEVEL.swap(l as u8, Ordering::Relaxed) != l as u8 {
            crate::info!("fullscreen level {l:?}, window in front: {}", foreground_class());
        }
        CHECKED_MS.store(now, Ordering::Relaxed);
        return l;
    }
    Level::from_u8(LEVEL.load(Ordering::Relaxed))
}

/// Lumen's own grid can look like a covering window, but never like an exclusive game.
fn reported(found: Level, suspended: bool) -> Level {
    if suspended && found < Level::Exclusive {
        Level::None
    } else {
        found
    }
}

fn probe() -> Level {
    let state = unsafe { SHQueryUserNotificationState() }.ok();
    if state == Some(QUNS_RUNNING_D3D_FULL_SCREEN) || state == Some(QUNS_PRESENTATION_MODE) {
        return Level::Exclusive;
    }
    covering(state == Some(QUNS_BUSY), desktop_is_foreground(), foreground_covers_monitor())
}

/// Windows can keep saying "busy" for an overlay nobody sees (screen sharing, capture tools).
/// With the desktop itself in front nothing covers it, so that report is not believed.
fn covering(busy: bool, desktop_in_front: bool, window_covers: bool) -> Level {
    if !desktop_in_front && (busy || window_covers) {
        Level::Covering
    } else {
        Level::None
    }
}

fn foreground_class() -> String {
    let mut class = [0u16; 64];
    let n = unsafe { GetClassNameW(GetForegroundWindow(), &mut class) }.max(0) as usize;
    String::from_utf16_lossy(&class[..n])
}

pub(crate) fn desktop_is_foreground() -> bool {
    matches!(foreground_class().as_str(), "Progman" | "WorkerW")
}

/// Task View covers the screen but is Windows' own, so a corner can still close it.
pub(crate) fn task_view_is_foreground() -> bool {
    matches!(foreground_class().as_str(), "XamlExplorerHostIslandWindow" | "MultitaskingViewFrame")
}

/// The window in front is someone else's, has no title bar and covers its whole monitor.
fn foreground_covers_monitor() -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() || fg == GetShellWindow() || fg == GetDesktopWindow() || !IsWindowVisible(fg).as_bool() || IsIconic(fg).as_bool() {
            return false;
        }
        if is_shell_or_own(fg) {
            return false;
        }
        // A normal maximised window has a caption; fullscreen games are plain popups.
        if GetWindowLongW(fg, GWL_STYLE) as u32 & WS_CAPTION.0 == WS_CAPTION.0 {
            return false;
        }
        let mut win = RECT::default();
        if GetWindowRect(fg, &mut win).is_err() {
            return false;
        }
        let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(mon, &mut info).as_bool() {
            return false;
        }
        covers(win, info.rcMonitor)
    }
}

unsafe fn is_shell_or_own(hwnd: HWND) -> bool {
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == std::process::id() {
        return true;
    }
    let mut class = [0u16; 64];
    let n = GetClassNameW(hwnd, &mut class).max(0) as usize;
    matches!(String::from_utf16_lossy(&class[..n]).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

/// `win` reaches every edge of `monitor`.
fn covers(win: RECT, monitor: RECT) -> bool {
    win.left <= monitor.left && win.top <= monitor.top && win.right >= monitor.right && win.bottom >= monitor.bottom
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(l: i32, t: i32, r: i32, b: i32) -> RECT {
        RECT { left: l, top: t, right: r, bottom: b }
    }

    #[test]
    fn busy_report_is_ignored_while_the_desktop_is_in_front() {
        assert_eq!(covering(true, true, false), Level::None);
        assert_eq!(covering(true, false, false), Level::Covering);
        assert_eq!(covering(false, false, true), Level::Covering);
        assert_eq!(covering(false, false, false), Level::None);
    }

    #[test]
    fn window_matching_the_monitor_covers_it() {
        assert!(covers(rect(0, 0, 1920, 1080), rect(0, 0, 1920, 1080)));
    }

    #[test]
    fn window_larger_than_the_monitor_covers_it() {
        assert!(covers(rect(-8, -8, 1928, 1088), rect(0, 0, 1920, 1080)));
    }

    #[test]
    fn window_missing_the_taskbar_strip_does_not_cover() {
        assert!(!covers(rect(0, 0, 1920, 1040), rect(0, 0, 1920, 1080)));
    }

    #[test]
    fn secondary_monitor_offsets_are_respected() {
        let mon = rect(1920, 0, 3840, 1080);
        assert!(covers(rect(1920, 0, 3840, 1080), mon));
        assert!(!covers(rect(0, 0, 1920, 1080), mon));
    }

    #[test]
    fn suspended_checks_ignore_covering_windows_and_resume_after_a_grace_period() {
        assert_eq!(reported(Level::Covering, true), Level::None);
        assert_eq!(reported(Level::Exclusive, true), Level::Exclusive);
        assert_eq!(reported(Level::Covering, false), Level::Covering);
        set_suspended(true);
        assert_eq!(SUSPENDED_UNTIL_MS.load(Ordering::Relaxed), u64::MAX);
        set_suspended(false);
        let until = SUSPENDED_UNTIL_MS.load(Ordering::Relaxed);
        assert!(until <= now_ms() + RESUME_GRACE_MS, "checks must come back on their own");
        // Resuming again must not push the grace period further out.
        set_suspended(false);
        assert_eq!(SUSPENDED_UNTIL_MS.load(Ordering::Relaxed), until);
    }

    #[test]
    fn levels_order_from_none_to_exclusive() {
        assert!(Level::None < Level::Covering && Level::Covering < Level::Exclusive);
        assert_eq!(Level::from_u8(2), Level::Exclusive);
        assert_eq!(Level::from_u8(1), Level::Covering);
        assert_eq!(Level::from_u8(0), Level::None);
    }
}
