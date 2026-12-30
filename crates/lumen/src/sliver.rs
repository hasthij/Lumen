//! A one-pixel row kept above the bottom of the screen while the taskbar is hidden.
//!
//! An auto-hidden taskbar leaves such a row itself. With the taskbar hidden outright, a maximized
//! window is the only thing on screen, so the display switches to showing it directly as it lands,
//! and back as it leaves: a flicker both times. The row keeps the screen composed. It goes away
//! for games, which should get the screen to themselves.

use windows::core::{w, Result};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, GetStockObject, MonitorFromPoint, BLACK_BRUSH, HBRUSH, MONITORINFO, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

const CLASS: windows::core::PCWSTR = w!("LumenSliver");
const TIMER: usize = 1;
/// How soon the row leaves for a game, or follows a change of resolution.
const LOOK_MS: u32 = 500;
/// The least alpha that is still drawn; a window with none is left out of the composition.
const ALPHA: u8 = 1;

pub struct Sliver(HWND);

impl Sliver {
    pub fn create() -> Result<Self> {
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                lpszClassName: CLASS,
                hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
                ..Default::default()
            };
            // Registering twice (module toggled off and on) fails harmlessly.
            RegisterClassExW(&class);
            let ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST;
            let sliver = Self(CreateWindowExW(ex, CLASS, w!("Lumen"), WS_POPUP, 0, 0, 1, 1, None, None, instance, None)?);
            SetLayeredWindowAttributes(sliver.0, COLORREF(0), ALPHA, LWA_ALPHA)?;
            if SetTimer(sliver.0, TIMER, LOOK_MS, None) == 0 {
                return Err(windows::core::Error::from_win32());
            }
            place(sliver.0);
            Ok(sliver)
        }
    }
}

impl Drop for Sliver {
    fn drop(&mut self) {
        if let Err(e) = unsafe { DestroyWindow(self.0) } {
            crate::warn!("the row above the screen's bottom edge could not be removed: {e}");
        }
    }
}

/// The bottom row of pixels of `monitor`.
fn row(monitor: RECT) -> RECT {
    RECT { top: monitor.bottom - 1, ..monitor }
}

unsafe fn place(hwnd: HWND) {
    if crate::fullscreen::any() {
        let _ = ShowWindow(hwnd, SW_HIDE);
        return;
    }
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !GetMonitorInfoW(MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY), &mut info).as_bool() {
        return;
    }
    let at = row(info.rcMonitor);
    if let Err(e) = SetWindowPos(hwnd, HWND_TOPMOST, at.left, at.top, at.right - at.left, at.bottom - at.top, SWP_NOACTIVATE | SWP_SHOWWINDOW) {
        crate::warn!("the row above the screen's bottom edge could not be placed: {e}");
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_TIMER {
        place(hwnd);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_row_is_the_last_line_of_the_screen() {
        let at = row(RECT { left: 1920, top: 0, right: 3840, bottom: 1080 });
        assert_eq!((at.left, at.top, at.right, at.bottom), (1920, 1079, 3840, 1080));
    }
}
