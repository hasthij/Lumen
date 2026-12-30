//! Opens the tray icons Windows keeps behind the arrow in the taskbar, next to the Dock.
//!
//! Explorer owns the icons and answers their clicks, so its own flyout is used: the arrow is
//! pressed through UI Automation and the flyout moved to the Dock.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::core::{w, Error, Interface, Result, BSTR, VARIANT};
use windows::Win32::Foundation::{E_FAIL, HWND, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation, IUIAutomationInvokePattern, TreeScope_Descendants, UIA_AutomationIdPropertyId, UIA_ClassNamePropertyId, UIA_InvokePatternId};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowRect, IsWindowVisible, SetWindowPos, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER};

use super::geo::Edge;
use super::system;

/// Explorer builds the flyout the first time it is opened.
const OPENS_WITHIN: Duration = Duration::from_millis(1500);
const LOOK_EVERY: Duration = Duration::from_millis(8);
/// Explorer puts the flyout in its own place once more while it opens.
const SETTLES_WITHIN: Duration = Duration::from_millis(350);
const GAP: i32 = 12;
/// A click on the icon first dismisses the open flyout, so a flyout gone this recently was closed
/// by that very click and must not be opened again.
const SAME_CLICK: Duration = Duration::from_millis(400);
/// Explorer needs a moment to build the arrow of a taskbar that was hidden; about a second the
/// first time.
const ARROW_WITHIN: Duration = Duration::from_millis(3000);
/// How long the taskbar is given to slide in before its auto-hide is lifted instead.
const SLIDES_WITHIN: Duration = Duration::from_millis(1200);
/// How long a press is given to bring the flyout up before it is made again.
const ANSWERS_WITHIN: Duration = Duration::from_millis(700);
/// How long a taskbar stays shown, unseen, for Explorer to act on a press that closes.
const CLOSES_WITHIN: Duration = Duration::from_millis(300);
const CLOSE_LOOK_EVERY: Duration = Duration::from_millis(40);

static CLOSED_AT: Mutex<Option<Instant>> = Mutex::new(None);

pub fn open(icon: RECT, edge: Edge, mon: RECT) {
    open_at(move |size| beside(&icon, edge, &mon, size));
}

/// The same flyout under an icon of a bar along the top of the screen.
pub fn open_below(icon: RECT, mon: RECT) {
    open_at(move |size| below(&icon, &mon, size));
}

fn closed_at() -> std::sync::MutexGuard<'static, Option<Instant>> {
    // A poisoned lock still holds a usable time.
    CLOSED_AT.lock().unwrap_or_else(|e| e.into_inner())
}

fn just_dismissed(closed: Option<Instant>, now: Instant) -> bool {
    closed.is_some_and(|at| now.duration_since(at) < SAME_CLICK)
}

/// The icon toggles: it closes an open flyout and opens a closed one.
fn open_at(place: impl Fn((i32, i32)) -> (i32, i32) + Send + 'static) {
    let open = unsafe { flyout() }.is_some();
    if !open && just_dismissed(*closed_at(), Instant::now()) {
        return;
    }
    let work = move || unsafe {
        let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        // Only the arrow is ever pressed. Keys would leave a selected icon that the next
        // Enter starts.
        match press_hidden_arrow(open) {
            Ok(shown) if !open => follow(place, shown),
            Ok(_shown) => std::thread::sleep(CLOSES_WITHIN),
            Err(e) => crate::warn!("tray icons could not be opened or closed: {e}"),
        }
        if com {
            CoUninitialize();
        }
    };
    if let Err(e) = std::thread::Builder::new().name("lumen-dock-tray".into()).spawn(work) {
        crate::warn!("tray icons could not be opened: {e}");
    }
}

unsafe fn press_arrow() -> Result<()> {
    let bar = FindWindowW(w!("Shell_TrayWnd"), None)?;
    let automation: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
    let is = |id, value: &str| automation.CreatePropertyCondition(id, &VARIANT::from(BSTR::from(value)));
    // Every button of the tray has this id, but only the arrow has this class as well.
    let arrow = automation.CreateAndCondition(&is(UIA_AutomationIdPropertyId, "SystemTrayIcon")?, &is(UIA_ClassNamePropertyId, "SystemTray.NormalButton")?)?;
    let button = automation.ElementFromHandle(bar)?.FindFirst(TreeScope_Descendants, &arrow).map_err(|_| Error::new(E_FAIL, "the taskbar has no arrow"))?;
    button.GetCurrentPattern(UIA_InvokePatternId)?.cast::<IUIAutomationInvokePattern>()?.Invoke()
}

/// Presses the arrow until the flyout answers, or once if it is open and only has to close. A
/// taskbar the Dock has hidden is shown unseen, for as long as the returned guard lives.
unsafe fn press_hidden_arrow(open: bool) -> Result<Option<system::Reveal>> {
    let mut shown = system::Reveal::new();
    let mut lifted = false;
    let start = Instant::now();
    loop {
        // A hidden taskbar still answers for a moment after it was last used, and does nothing:
        // it is pressed only once it has slid back.
        let pressed = if shown.is_some() && !bar_is_up() { Err(Error::new(E_FAIL, "the taskbar did not come up")) } else { press_arrow() };
        let failure = match pressed {
            Ok(()) if open || answers() => return Ok(shown),
            Ok(()) => Error::new(E_FAIL, "the tray arrow was pressed but no icons appeared"),
            Err(e) => e,
        };
        if start.elapsed() > ARROW_WITHIN {
            return Err(failure);
        }
        if let Some(shown) = shown.as_mut().filter(|_| !bar_is_up()) {
            if start.elapsed() < SLIDES_WITHIN {
                shown.focus();
            } else if !lifted {
                crate::warn!("the taskbar did not slide in; its auto-hide is lifted for the tray");
                shown.lift();
                lifted = true;
            }
        }
        system::keep_unseen();
        std::thread::sleep(LOOK_EVERY);
    }
}

unsafe fn bar_is_up() -> bool {
    let Ok(bar) = FindWindowW(w!("Shell_TrayWnd"), None) else { return false };
    let mut r = RECT::default();
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    GetWindowRect(bar, &mut r).is_ok() && GetMonitorInfoW(MonitorFromWindow(bar, MONITOR_DEFAULTTONEAREST), &mut info).as_bool() && within_screen(&r, &info.rcMonitor)
}

fn within_screen(bar: &RECT, mon: &RECT) -> bool {
    bar.bottom <= mon.bottom && bar.top >= mon.top
}

/// Whether the flyout shows up in the time Explorer takes to build it.
unsafe fn answers() -> bool {
    let start = Instant::now();
    while flyout().is_none() {
        if start.elapsed() > ANSWERS_WITHIN {
            return false;
        }
        std::thread::sleep(LOOK_EVERY);
    }
    true
}

unsafe fn flyout() -> Option<HWND> {
    FindWindowW(w!("TopLevelWindowForOverflowXamlIsland"), None).ok().filter(|h| IsWindowVisible(*h).as_bool())
}

/// Waits for the flyout and keeps it at its place until it stays there by itself. The unseen
/// taskbar stays with the flyout, as hiding it closes the flyout; one that takes room from the
/// desktop goes away as soon as the flyout is up.
unsafe fn follow(place: impl Fn((i32, i32)) -> (i32, i32), shown: Option<system::Reveal>) {
    let start = Instant::now();
    let mut seen: Option<Instant> = None;
    while start.elapsed() < OPENS_WITHIN {
        if let Some(h) = flyout() {
            let seen = *seen.get_or_insert_with(Instant::now);
            let mut r = RECT::default();
            if GetWindowRect(h, &mut r).is_ok() {
                let (x, y) = place((r.right - r.left, r.bottom - r.top));
                if (r.left, r.top) != (x, y) {
                    if let Err(e) = SetWindowPos(h, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) {
                        return crate::warn!("tray icons could not be moved to the dock: {e}");
                    }
                }
            }
            if seen.elapsed() > SETTLES_WITHIN {
                break;
            }
        } else if seen.is_some() {
            break;
        }
        system::keep_unseen();
        std::thread::sleep(LOOK_EVERY);
    }
    let _kept = shown.filter(|shown| !shown.takes_room());
    if seen.is_some() {
        while flyout().is_some() {
            system::keep_unseen();
            std::thread::sleep(CLOSE_LOOK_EVERY);
        }
        *closed_at() = Some(Instant::now());
    }
}

/// Centred on the icon, on the inner side of the Dock, and always on the monitor.
fn beside(icon: &RECT, edge: Edge, mon: &RECT, (w, h): (i32, i32)) -> (i32, i32) {
    let (cx, cy) = ((icon.left + icon.right - w) / 2, (icon.top + icon.bottom - h) / 2);
    let (x, y) = match edge {
        Edge::Bottom => (cx, icon.top - GAP - h),
        Edge::Left => (icon.right + GAP, cy),
        Edge::Right => (icon.left - GAP - w, cy),
    };
    (x.min(mon.right - w).max(mon.left), y.min(mon.bottom - h).max(mon.top))
}

/// Centred under the icon and always on the monitor.
fn below(icon: &RECT, mon: &RECT, (w, h): (i32, i32)) -> (i32, i32) {
    let x = (icon.left + icon.right - w) / 2;
    (x.min(mon.right - w).max(mon.left), (icon.bottom + GAP).min(mon.bottom - h).max(mon.top))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MON: RECT = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };

    #[test]
    fn the_click_that_dismissed_the_flyout_does_not_open_it_again() {
        let now = Instant::now();
        assert!(!just_dismissed(None, now));
        assert!(just_dismissed(Some(now), now + Duration::from_millis(100)));
        assert!(!just_dismissed(Some(now), now + SAME_CLICK));
    }

    #[test]
    fn a_slid_away_taskbar_is_not_up() {
        assert!(within_screen(&RECT { left: 0, top: 1020, right: 1920, bottom: 1080 }, &MON));
        assert!(!within_screen(&RECT { left: 0, top: 1078, right: 1920, bottom: 1138 }, &MON));
    }

    #[test]
    fn under_a_top_bar_the_flyout_hangs_below_and_stays_on_screen() {
        let icon = RECT { left: 1880, top: 0, right: 1920, bottom: 35 };
        assert_eq!(below(&icon, &MON, (300, 200)), (1620, 35 + GAP));
    }

    #[test]
    fn the_tray_opens_above_its_icon_and_stays_on_the_screen() {
        let icon = RECT { left: 1000, top: 1000, right: 1060, bottom: 1060 };
        assert_eq!(beside(&icon, Edge::Bottom, &MON, (200, 100)), (930, 1000 - GAP - 100));
        let corner = RECT { left: 1880, top: 1000, right: 1920, bottom: 1040 };
        assert_eq!(beside(&corner, Edge::Bottom, &MON, (200, 100)).0, 1720);
        let side = RECT { left: 10, top: 5, right: 70, bottom: 65 };
        assert_eq!(beside(&side, Edge::Left, &MON, (200, 100)), (70 + GAP, 0));
        assert!(beside(&corner, Edge::Right, &MON, (200, 100)).0 + 200 < corner.left);
    }
}
