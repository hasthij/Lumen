//! Presses on other windows' minimize buttons.
//!
//! Windows says a window is minimizing only once its own animation has started, too late to put
//! another in its place. The button acts when it is let go, so the press leaves time to turn that
//! animation off.

use windows::core::Result;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::Input::{GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RIDEV_INPUTSINK, RIDEV_REMOVE, RID_INPUT, RIM_TYPEMOUSE};
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetCursorPos, GetSystemMetrics, SendMessageTimeoutW, WindowFromPoint, GA_ROOT, HTMINBUTTON, RI_MOUSE_LEFT_BUTTON_DOWN, RI_MOUSE_LEFT_BUTTON_UP, RI_MOUSE_RIGHT_BUTTON_DOWN,
    RI_MOUSE_RIGHT_BUTTON_UP, SMTO_ABORTIFHUNG, SMTO_BLOCK, SM_SWAPBUTTON, WM_NCHITTEST,
};

/// The mouse among the raw input devices: generic desktop page, mouse.
const PAGE_GENERIC: u16 = 1;
const USAGE_MOUSE: u16 = 2;
/// A program that does not answer keeps its own animation.
const ANSWER_MS: u32 = 50;

/// Sends `window` every press of the mouse, wherever it happens, or stops doing so.
pub fn watch(window: HWND, on: bool) -> Result<()> {
    let device = RAWINPUTDEVICE {
        usUsagePage: PAGE_GENERIC,
        usUsage: USAGE_MOUSE,
        dwFlags: if on { RIDEV_INPUTSINK } else { RIDEV_REMOVE },
        hwndTarget: if on { window } else { HWND::default() },
    };
    unsafe { RegisterRawInputDevices(&[device], std::mem::size_of::<RAWINPUTDEVICE>() as u32) }
}

/// What a `WM_INPUT` message says of the main button: down, up, or nothing (the mouse moved).
pub fn main_button(lp: LPARAM) -> Option<bool> {
    let mut input = RAWINPUT::default();
    let mut size = std::mem::size_of::<RAWINPUT>() as u32;
    let read = unsafe { GetRawInputData(HRAWINPUT(lp.0 as _), RID_INPUT, Some(&mut input as *mut _ as *mut _), &mut size, std::mem::size_of::<RAWINPUTHEADER>() as u32) };
    if read == u32::MAX || read == 0 || input.header.dwType != RIM_TYPEMOUSE.0 {
        return None;
    }
    let flags = u32::from(unsafe { input.data.mouse.Anonymous.Anonymous.usButtonFlags });
    // Raw input counts the buttons as they are built, not as they are set up.
    pressed(flags, unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0)
}

fn pressed(flags: u32, swapped: bool) -> Option<bool> {
    let (down, up) = if swapped { (RI_MOUSE_RIGHT_BUTTON_DOWN, RI_MOUSE_RIGHT_BUTTON_UP) } else { (RI_MOUSE_LEFT_BUTTON_DOWN, RI_MOUSE_LEFT_BUTTON_UP) };
    if flags & down != 0 {
        Some(true)
    } else if flags & up != 0 {
        Some(false)
    } else {
        None
    }
}

/// The window whose minimize button is under the mouse.
pub fn minimize_button_under_cursor() -> Option<isize> {
    let mut at = POINT::default();
    unsafe { GetCursorPos(&mut at) }.ok()?;
    let under = unsafe { WindowFromPoint(at) };
    let root = unsafe { GetAncestor(under, GA_ROOT) };
    if root.is_invalid() {
        return None;
    }
    // Some programs draw their title bar in a child that answers for the buttons.
    let found = says_minimize(under, at) || (under != root && says_minimize(root, at));
    found.then_some(root.0 as isize)
}

fn says_minimize(window: HWND, at: POINT) -> bool {
    let mut hit = 0usize;
    let answered = unsafe { SendMessageTimeoutW(window, WM_NCHITTEST, WPARAM(0), packed(at), SMTO_ABORTIFHUNG | SMTO_BLOCK, ANSWER_MS, Some(&mut hit)) };
    answered.0 != 0 && hit == HTMINBUTTON as usize
}

/// A screen point as messages carry it; left of or above the first monitor it is negative.
fn packed(at: POINT) -> LPARAM {
    LPARAM(((at.x as u16 as u32) | ((at.y as u16 as u32) << 16)) as i32 as isize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_main_button_follows_the_swap_setting() {
        assert_eq!(pressed(RI_MOUSE_LEFT_BUTTON_DOWN, false), Some(true));
        assert_eq!(pressed(RI_MOUSE_LEFT_BUTTON_UP, false), Some(false));
        assert_eq!(pressed(RI_MOUSE_RIGHT_BUTTON_DOWN, false), None);
        assert_eq!(pressed(RI_MOUSE_RIGHT_BUTTON_DOWN, true), Some(true));
        assert_eq!(pressed(0, false), None);
    }

    #[test]
    fn points_left_of_the_first_monitor_stay_negative() {
        let lp = packed(POINT { x: -5, y: 300 }).0;
        assert_eq!((lp as u16 as i16, (lp >> 16) as u16 as i16), (-5, 300));
    }
}
