//! Hot corners: rest the mouse in a corner of the screen to set something off, as on a Mac.
//!
//! Lives on a thread of its own (`thread`). Mouse movement arrives as `WM_MOUSE` on its window; a
//! timer measures the rest.

mod act;
pub mod config;
pub mod detect;
mod hint;
mod thread;

use windows::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, MonitorFromPoint, HDC, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::System::RemoteDesktop::{WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VIRTUAL_KEY, VK_CONTROL, VK_LBUTTON, VK_LWIN, VK_MBUTTON, VK_MENU, VK_RBUTTON, VK_RWIN, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, KillTimer, SetTimer};

use act::Request;
pub use thread::{Corners, Replies};
use config::HotCornersConfig;
use detect::{Area, Detector, Screen, Step, Zone};

/// A key no program listens to. Sent before acting, it makes Lumen the source of the last
/// input, so it may bring its own window forward, and stops a held Win or Alt key from opening
/// the Start menu or a window's menu when it is let go.
const UNUSED_KEY: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);

/// Timer ids on the module's window.
const TIMER_DWELL: usize = 91;
const TIMER_DISPLAY_OFF: usize = 92;
const TIMER_SETTLE: usize = 93;
const TIMER_HINT_OFF: usize = 94;

/// How long the mark stays after its corner has acted, so a short delay still shows it.
const HINT_LINGER_MS: u32 = 220;

/// Windows can report a movement before it has moved the pointer, so the pointer is read once
/// more when the mouse goes quiet.
const SETTLE_MS: u32 = 30;

struct HotCorners {
    /// The module's window, which gets the mouse messages and the timers.
    window: HWND,
    cfg: HotCornersConfig,
    zones: Vec<Zone>,
    detector: Detector,
    hint: Option<hint::Hint>,
    watching: bool,
    /// The corner the PC is held awake from, for as long as the mouse rests in it.
    awake: Option<Zone>,
}

impl HotCorners {
    fn new(window: HWND, cfg: &HotCornersConfig) -> Self {
        let hint = hint::Hint::new().map_err(|e| crate::warn!("no corner mark: {e}")).ok();
        let mut corners = Self { window, cfg: cfg.clone(), zones: Vec::new(), detector: Detector::default(), hint, watching: false, awake: None };
        // To hear of an unlock, after which a parked mouse must do nothing.
        if let Err(e) = unsafe { WTSRegisterSessionNotification(window, NOTIFY_FOR_THIS_SESSION) } {
            crate::warn!("hot corners will not hear of the screen being unlocked: {e}");
        }
        corners.refresh();
        corners
    }

    fn set_config(&mut self, cfg: &HotCornersConfig) {
        if *cfg != self.cfg {
            self.cfg = cfg.clone();
            self.refresh();
        }
    }

    /// Finds the screens again and forgets what the mouse was doing: after a change of screens
    /// or a wake from sleep.
    fn refresh(&mut self) {
        self.cancel();
        self.sleep_again();
        self.detector = Detector::default();
        self.zones = detect::zones(&screens(), &self.cfg.monitors, self.cfg.size as i32, |c| self.cfg.corner(c).active());
        // With no corner set up there is nothing to listen for.
        let on = !self.zones.is_empty();
        if on != self.watching {
            match crate::mouse::watch(self.window, true, on) {
                Ok(()) => self.watching = on,
                Err(e) => crate::warn!("hot corners cannot follow the mouse: {e}"),
            }
        }
    }

    /// The mouse moved, or its main button went down (`button` is `Some(true)`).
    fn moved(&mut self, button: Option<bool>) -> Option<Request> {
        if button.is_none() {
            // Each movement puts the timer off, so it fires only after the last one.
            unsafe { SetTimer(self.window, TIMER_SETTLE, SETTLE_MS, None) };
        }
        self.follow(button)
    }

    /// The mouse has been quiet for a moment.
    fn settled(&mut self) -> Option<Request> {
        self.stop_settling();
        self.follow(None)
    }

    fn follow(&mut self, button: Option<bool>) -> Option<Request> {
        let at = cursor()?;
        if self.awake.is_some_and(|zone| !zone.area.holds(at.x, at.y)) {
            self.sleep_again();
        }
        let step = if button == Some(true) { self.detector.pressed() } else { self.detector.moved(at.x, at.y, &self.zones) };
        match step {
            Step::Nothing => {}
            // With no delay asked for, a timer would only add one.
            Step::Arm(_) if self.cfg.dwell_ms == 0 => return self.dwelled(),
            Step::Arm(zone) => {
                unsafe { SetTimer(self.window, TIMER_DWELL, self.cfg.dwell_ms, None) };
                if self.allowed(&zone) {
                    self.show_hint(&zone, at);
                }
            }
            Step::Disarm => self.cancel(),
        }
        None
    }

    fn show_hint(&self, zone: &Zone, at: POINT) {
        // A mark still lingering from before must not take this one away.
        let _ = unsafe { KillTimer(self.window, TIMER_HINT_OFF) };
        let wanted = self.cfg.show_hint && !crate::dock::reduced_motion();
        if let Some(hint) = self.hint.as_ref().filter(|_| wanted) {
            hint.show(zone, scale_at(at));
        }
    }

    fn hide_hint(&self) {
        // Fails only when no timer was running.
        let _ = unsafe { KillTimer(self.window, TIMER_HINT_OFF) };
        if let Some(hint) = self.hint.as_ref() {
            hint.hide();
        }
    }

    /// The rest is over: what the app has to do, if the corner asks something of it.
    fn dwelled(&mut self) -> Option<Request> {
        self.cancel();
        let at = cursor()?;
        let zone = self.detector.dwelled(at.x, at.y)?;
        if !self.allowed(&zone) {
            return None;
        }
        crate::dock::press_keys(&[UNUSED_KEY]);
        self.show_hint(&zone, at);
        unsafe { SetTimer(self.window, TIMER_HINT_OFF, HINT_LINGER_MS, None) };
        let corner = self.cfg.corner(zone.corner);
        if corner.action == "keep_awake" {
            self.awake = act::keep_awake(true).then_some(zone);
            return None;
        }
        act::perform(corner, self.window)
    }

    /// Not while dragging, over a fullscreen app, or without exactly the keys asked for.
    fn allowed(&self, zone: &Zone) -> bool {
        let wanted = Keys::parse(&self.cfg.corner(zone.corner).modifiers);
        ![VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].into_iter().any(down) && wanted == Keys::held() && (crate::fullscreen::task_view_is_foreground() || !crate::fullscreen::any())
    }

    fn stop_settling(&self) {
        // Fails only when no timer was running.
        let _ = unsafe { KillTimer(self.window, TIMER_SETTLE) };
    }

    fn sleep_again(&mut self) {
        if self.awake.take().is_some() {
            act::keep_awake(false);
        }
    }

    fn cancel(&mut self) {
        // Fails only when no timer was running.
        let _ = unsafe { KillTimer(self.window, TIMER_DWELL) };
        self.hide_hint();
    }
}

impl Drop for HotCorners {
    fn drop(&mut self) {
        self.cancel();
        self.stop_settling();
        self.sleep_again();
        if let Err(e) = unsafe { WTSUnRegisterSessionNotification(self.window) } {
            crate::warn!("still listening for unlocks: {e}");
        }
        if self.watching {
            if let Err(e) = crate::mouse::watch(self.window, true, false) {
                crate::warn!("hot corners still follow the mouse: {e}");
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Keys {
    ctrl: bool,
    alt: bool,
    shift: bool,
    win: bool,
}

impl Keys {
    fn parse(s: &str) -> Self {
        let has = |name: &str| s.split('+').any(|p| p.trim().eq_ignore_ascii_case(name));
        Self { ctrl: has("ctrl"), alt: has("alt"), shift: has("shift"), win: has("win") }
    }

    fn held() -> Self {
        Self { ctrl: down(VK_CONTROL), alt: down(VK_MENU), shift: down(VK_SHIFT), win: down(VK_LWIN) || down(VK_RWIN) }
    }
}

fn down(key: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(key.0.into()) < 0 }
}

fn cursor() -> Option<POINT> {
    let mut at = POINT::default();
    // Fails on the lock screen and other desktops, where no corner should act.
    unsafe { GetCursorPos(&mut at) }.ok()?;
    Some(at)
}

fn scale_at(at: POINT) -> f32 {
    let (mut x, mut y) = (96u32, 96u32);
    let monitor = unsafe { MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST) };
    if let Err(e) = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) } {
        crate::warn!("cannot read the screen's scale: {e}");
    }
    x as f32 / 96.0
}

fn screens() -> Vec<Screen> {
    /// `dwFlags` of the primary monitor.
    const PRIMARY: u32 = 1;
    unsafe extern "system" fn each(monitor: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            let r = info.rcMonitor;
            let area = Area { left: r.left, top: r.top, right: r.right, bottom: r.bottom };
            (*(out.0 as *mut Vec<Screen>)).push(Screen { area, primary: info.dwFlags & PRIMARY != 0 });
        }
        true.into()
    }
    let mut out: Vec<Screen> = Vec::new();
    // Fails only if the callback stops it, which it never does.
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut out as *mut _ as isize)) };
    out
}

#[cfg(test)]
mod tests {
    use super::Keys;

    #[test]
    fn modifiers_must_match_exactly() {
        assert_eq!(Keys::parse(""), Keys::default());
        assert_eq!(Keys::parse("Ctrl+Shift"), Keys { ctrl: true, shift: true, ..Default::default() });
        assert_ne!(Keys::parse("ctrl"), Keys::parse("ctrl+alt"));
    }
}
