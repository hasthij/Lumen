//! What the Dock asks of Windows: where it may stand, a reserved strip of the desktop, and the
//! Windows taskbar out of the way. Everything changed here is put back when the Dock goes.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject, GetMonitorInfoW, GetWindowRgnBox, MonitorFromPoint, SetWindowRgn, MONITORINFO, MONITOR_DEFAULTTOPRIMARY, NULLREGION};
use windows::Win32::UI::Shell::{
    SHAppBarMessage, ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABM_GETSTATE, ABM_GETTASKBARPOS, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABM_SETSTATE, ABS_AUTOHIDE, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GetClassNameW, GetWindowLongPtrW, GetWindowThreadProcessId, IsWindowVisible, SetForegroundWindow, SetLayeredWindowAttributes, SetWindowLongPtrW, ShowWindowAsync, GWL_EXSTYLE,
    LWA_ALPHA, SHOW_WINDOW_CMD, SW_HIDE, SW_SHOWNA, WS_EX_LAYERED,
};

use super::config::DockConfig;
use super::geo::{Edge, Geo};
use super::window::WM_APPBAR;

const FALLBACK_SCREEN: RECT = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };

/// The taskbar is meant to stay away.
static CONCEALED: AtomicBool = AtomicBool::new(false);
/// It is being shown, unseen, to press its arrow.
static REVEALED: AtomicBool = AtomicBool::new(false);

fn edge_code(edge: Edge) -> u32 {
    match edge {
        Edge::Bottom => ABE_BOTTOM,
        Edge::Left => ABE_LEFT,
        Edge::Right => ABE_RIGHT,
    }
}

fn message(hwnd: HWND) -> APPBARDATA {
    APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: hwnd, ..Default::default() }
}

fn taskbar() -> Option<HWND> {
    unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }.ok().filter(|h| !h.is_invalid())
}

fn taskbar_state() -> u32 {
    unsafe { SHAppBarMessage(ABM_GETSTATE, &mut message(HWND::default())) as u32 }
}

fn set_taskbar_state(bar: HWND, state: u32) {
    let mut data = message(bar);
    data.lParam = LPARAM(state as isize);
    unsafe {
        SHAppBarMessage(ABM_SETSTATE, &mut data);
    }
}

/// Room the taskbar takes on this edge of the main screen; 0 when it is hidden or elsewhere.
fn taskbar_thickness(edge: u32) -> i32 {
    let Some(bar) = taskbar() else { return 0 };
    let mut data = message(bar);
    unsafe {
        if !IsWindowVisible(bar).as_bool() || taskbar_state() & ABS_AUTOHIDE != 0 || SHAppBarMessage(ABM_GETTASKBARPOS, &mut data) == 0 || data.uEdge != edge {
            return 0;
        }
    }
    if edge == ABE_BOTTOM {
        data.rc.bottom - data.rc.top
    } else {
        data.rc.right - data.rc.left
    }
}

/// Where and how large the Dock is on the main screen right now.
pub fn geometry(cfg: &DockConfig) -> Geo {
    let (mon, scale) = unsafe {
        let handle = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let mon = if GetMonitorInfoW(handle, &mut info).as_bool() { info.rcMonitor } else { FALLBACK_SCREEN };
        (mon, crate::macnotif::dpi_scale(handle))
    };
    let geo = Geo::new(cfg, mon, scale, 0);
    match if cfg.hide_taskbar { 0 } else { taskbar_thickness(edge_code(geo.edge)) } {
        0 => geo,
        base => Geo::new(cfg, mon, scale, base),
    }
}

/// The Dock's hold on the edges of the screen.
pub struct Edges {
    input: HWND,
    /// Windows knows the Dock as a bar that windows must not cover.
    registered: bool,
    /// The taskbar is hidden by the Dock.
    hiding: bool,
}

impl Edges {
    pub fn new(input: HWND) -> Self {
        Self { input, registered: false, hiding: false }
    }

    pub fn hide_taskbar(&mut self, on: bool) {
        if on == self.hiding {
            return;
        }
        self.hiding = on;
        if on {
            hide();
        } else {
            restore_taskbar();
        }
    }

    /// Pressing the Windows key brings the taskbar back; it goes away again here. Explorer is
    /// not asked anything, so a busy Explorer cannot hold the Dock up.
    pub fn keep_hidden(&self, cfg: &DockConfig) {
        if cfg.hide_taskbar && !REVEALED.load(Ordering::Relaxed) {
            if let Some(bar) = taskbar().filter(|b| unsafe { IsWindowVisible(*b).as_bool() }) {
                conceal(bar);
            }
        }
    }

    /// Explorer started again and knows nothing of the Dock any more.
    pub fn forget(&mut self) {
        self.registered = false;
        if self.hiding {
            hide();
        }
    }

    /// Keeps maximized windows off the Dock, or stops doing so.
    pub fn reserve(&mut self, cfg: &DockConfig) {
        if !cfg.reserve_space || cfg.autohide != "off" {
            return self.release();
        }
        let geo = geometry(cfg);
        let mut data = message(self.input);
        data.uCallbackMessage = WM_APPBAR;
        unsafe {
            if !self.registered {
                self.registered = SHAppBarMessage(ABM_NEW, &mut data) != 0;
                if !self.registered {
                    crate::warn!("dock could not reserve its space on the desktop");
                    return;
                }
            }
            data.uEdge = edge_code(geo.edge);
            let thick = (geo.floor - geo.base + geo.thick()) as i32;
            data.rc = strip(geo.edge, geo.mon, thick);
            SHAppBarMessage(ABM_QUERYPOS, &mut data);
            // Windows moved the edge clear of the taskbar; the thickness has to be set again.
            data.rc = strip(geo.edge, data.rc, thick);
            SHAppBarMessage(ABM_SETPOS, &mut data);
        }
    }

    fn release(&mut self) {
        if std::mem::take(&mut self.registered) {
            unsafe {
                SHAppBarMessage(ABM_REMOVE, &mut message(self.input));
            }
        }
    }
}

impl Drop for Edges {
    fn drop(&mut self) {
        self.release();
        self.hide_taskbar(false);
    }
}

/// The part of `within` that lies along an edge.
fn strip(edge: Edge, within: RECT, thick: i32) -> RECT {
    match edge {
        Edge::Bottom => RECT { top: within.bottom - thick, ..within },
        Edge::Left => RECT { right: within.left + thick, ..within },
        Edge::Right => RECT { left: within.right - thick, ..within },
    }
}

/// Holds how the taskbar was, so it can be put back even after a crash.
fn marker() -> PathBuf {
    crate::log::dir().join("dock-taskbar.txt")
}

fn hide() {
    let Some(bar) = taskbar() else { return };
    let path = marker();
    if !path.exists() {
        if let Err(e) = std::fs::write(&path, taskbar_state().to_string()) {
            // Without the note the taskbar could not be put back for certain.
            crate::warn!("dock leaves the taskbar alone, its state could not be saved: {e}");
            return;
        }
    }
    set_taskbar_state(bar, taskbar_state() | ABS_AUTOHIDE);
    conceal(bar);
}

/// Makes every taskbar see-through and hides it: if Explorer shows one again, nothing flashes.
fn conceal(bar: HWND) {
    CONCEALED.store(true, Ordering::Relaxed);
    for b in all_bars(bar) {
        set_opacity(b, 0);
    }
    show_all(bar, SW_HIDE);
}

fn set_opacity(hwnd: HWND, alpha: u8) {
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | WS_EX_LAYERED.0 as isize);
        if let Err(e) = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA) {
            crate::warn!("the taskbar's opacity could not be set: {e}");
        }
    }
    clip_away(hwnd, alpha == 0);
}

/// The taskbar draws itself through the compositor and Explorer can set its own opacity again,
/// so a concealed one is also given an empty shape: nothing of it can appear.
fn clip_away(hwnd: HWND, away: bool) {
    if away == clipped_away(hwnd) {
        return;
    }
    unsafe {
        let region = away.then(|| CreateRectRgn(0, 0, 0, 0));
        // Windows owns the region once it has taken it.
        if SetWindowRgn(hwnd, region.unwrap_or_default(), true) == 0 {
            if let Some(region) = region {
                let _ = DeleteObject(region);
            }
            crate::warn!("the taskbar's shape could not be set");
        }
    }
}

fn clipped_away(hwnd: HWND) -> bool {
    let mut bounds = RECT::default();
    unsafe { GetWindowRgnBox(hwnd, &mut bounds) == NULLREGION }
}

/// Keeps a taskbar unseen that Explorer leaves up on its own, as it does while its tray flyout
/// is open. It is not hidden here: that would take the flyout with it.
pub fn keep_unseen() {
    if !CONCEALED.load(Ordering::Relaxed) {
        return;
    }
    if let Some(bar) = taskbar() {
        for b in all_bars(bar) {
            set_opacity(b, 0);
        }
    }
}

/// Explorer's process, to watch for it showing a taskbar.
pub fn explorer_process() -> Option<u32> {
    let mut id = 0;
    unsafe { GetWindowThreadProcessId(taskbar()?, Some(&mut id)) };
    (id != 0).then_some(id)
}

/// A window of Explorer was shown; a taskbar goes away again at once.
pub fn shown(hwnd: HWND) {
    if !CONCEALED.load(Ordering::Relaxed) || REVEALED.load(Ordering::Relaxed) {
        return;
    }
    let mut name = [0u16; 32];
    let len = unsafe { GetClassNameW(hwnd, &mut name) };
    if is_taskbar_class(&String::from_utf16_lossy(&name[..len.max(0) as usize])) {
        set_opacity(hwnd, 0);
        unsafe {
            let _ = ShowWindowAsync(hwnd, SW_HIDE);
        }
    }
}

fn is_taskbar_class(name: &str) -> bool {
    name == "Shell_TrayWnd" || name == "Shell_SecondaryTrayWnd"
}

/// The last resort when the taskbar does not slide in: told to stay, it comes up, but it also
/// takes room from the desktop, which moves maximized windows.
fn lifted(state: u32) -> u32 {
    state & !ABS_AUTOHIDE
}

/// Shows the hidden main taskbar without it being seen, until dropped.
///
/// An auto-hidden taskbar slides off the screen and builds no buttons there. Giving it the focus
/// slides it back and leaves the desktop as it is.
pub struct Reveal {
    bar: HWND,
    /// How Explorer had it, to put back if the auto-hide had to be lifted.
    lifted_from: Option<u32>,
}

impl Reveal {
    pub fn new() -> Option<Self> {
        if !CONCEALED.load(Ordering::Relaxed) {
            return None;
        }
        let bar = taskbar()?;
        // A second one would remember the lifted state and leave it that way.
        if REVEALED.swap(true, Ordering::Relaxed) {
            return None;
        }
        set_opacity(bar, 0);
        unsafe {
            let _ = ShowWindowAsync(bar, SW_SHOWNA);
        }
        let shown = Self { bar, lifted_from: None };
        shown.focus();
        Some(shown)
    }

    /// Asks for the slide again; Windows may refuse the focus the first time.
    pub fn focus(&self) {
        // A refusal shows as a taskbar that never comes up, which the caller handles.
        unsafe {
            let _ = SetForegroundWindow(self.bar);
        }
    }

    /// Whether the taskbar takes room from the desktop while this lives.
    pub fn takes_room(&self) -> bool {
        self.lifted_from.is_some()
    }

    /// Stops the taskbar hiding itself for as long as this lives.
    pub fn lift(&mut self) {
        if self.lifted_from.is_none() {
            let state = taskbar_state();
            set_taskbar_state(self.bar, lifted(state));
            self.lifted_from = Some(state);
        }
    }
}

impl Drop for Reveal {
    fn drop(&mut self) {
        if let Some(state) = self.lifted_from.filter(|_| CONCEALED.load(Ordering::Relaxed)) {
            set_taskbar_state(self.bar, state);
        }
        REVEALED.store(false, Ordering::Relaxed);
        if CONCEALED.load(Ordering::Relaxed) {
            unsafe {
                let _ = ShowWindowAsync(self.bar, SW_HIDE);
            }
        }
    }
}

/// The main taskbar and those on other screens.
fn all_bars(main: HWND) -> Vec<HWND> {
    let mut bars = vec![main];
    let mut other = HWND::default();
    while let Ok(next) = unsafe { FindWindowExW(HWND::default(), other, w!("Shell_SecondaryTrayWnd"), PCWSTR::null()) } {
        bars.push(next);
        other = next;
    }
    bars
}

fn show_all(bar: HWND, how: SHOW_WINDOW_CMD) {
    for b in all_bars(bar) {
        unsafe {
            let _ = ShowWindowAsync(b, how);
        }
    }
}

/// Shows the taskbar again if a Dock hid it. True if there was something to put back.
pub fn restore_taskbar() -> bool {
    let path = marker();
    let Ok(saved) = std::fs::read_to_string(&path) else { return false };
    let Some(bar) = taskbar() else { return false };
    CONCEALED.store(false, Ordering::Relaxed);
    for b in all_bars(bar) {
        set_opacity(b, u8::MAX);
    }
    set_taskbar_state(bar, saved.trim().parse().unwrap_or(0));
    show_all(bar, SW_SHOWNA);
    if let Err(e) = std::fs::remove_file(&path) {
        crate::warn!("could not remove {}: {e}", path.display());
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_lifted_auto_hide_takes_room_from_the_desktop() {
        assert!(!Reveal { bar: HWND::default(), lifted_from: None }.takes_room());
        assert!(Reveal { bar: HWND::default(), lifted_from: Some(0) }.takes_room());
    }

    #[test]
    fn only_taskbars_are_sent_away() {
        assert!(is_taskbar_class("Shell_TrayWnd") && is_taskbar_class("Shell_SecondaryTrayWnd"));
        assert!(!is_taskbar_class("TopLevelWindowForOverflowXamlIsland") && !is_taskbar_class(""));
    }

    #[test]
    fn a_see_through_bar_has_no_shape_left_to_show() {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP};
        let bar = unsafe { CreateWindowExW(WINDOW_EX_STYLE::default(), w!("STATIC"), w!(""), WS_POPUP, 0, 0, 100, 40, None, None, None, None) }.expect("window");
        set_opacity(bar, 0);
        assert!(clipped_away(bar));
        set_opacity(bar, 0);
        assert!(clipped_away(bar));
        set_opacity(bar, u8::MAX);
        assert!(!clipped_away(bar));
        unsafe { DestroyWindow(bar).expect("window") };
    }

    #[test]
    fn revealing_only_lifts_the_auto_hide() {
        assert_eq!(lifted(ABS_AUTOHIDE | 2), 2);
        assert_eq!(lifted(0), 0);
    }

    #[test]
    fn the_reserved_strip_hugs_its_edge() {
        let mon = RECT { left: 10, top: 20, right: 1930, bottom: 1100 };
        assert_eq!(strip(Edge::Bottom, mon, 80), RECT { top: 1020, ..mon });
        assert_eq!(strip(Edge::Left, mon, 80), RECT { right: 90, ..mon });
        assert_eq!(strip(Edge::Right, mon, 80), RECT { left: 1850, ..mon });
    }
}
