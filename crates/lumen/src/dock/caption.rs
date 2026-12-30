//! Presses on other windows' minimize buttons.
//!
//! Windows says a window is minimizing only once its own animation has started, too late to put
//! another in its place. The button acts when it is let go, so the press leaves time to turn that
//! animation off.

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CAPTION_BUTTON_BOUNDS};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetCursorPos, GetWindowLongW, GetWindowRect, SendMessageTimeoutW, WindowFromPoint, GA_ROOT, GWL_STYLE, HTMINBUTTON, SMTO_ABORTIFHUNG, SMTO_BLOCK, WM_NCHITTEST, WS_MINIMIZEBOX,
};

/// A program that does not answer keeps its own animation.
const ANSWER_MS: u32 = 50;
/// Minimize, maximize and close, as Windows draws them side by side.
const NATIVE_BUTTONS: i32 = 3;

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
    let found = on_native_button(root, at).unwrap_or_else(|| says_minimize(under, at) || (under != root && says_minimize(root, at)));
    found.then_some(root.0 as isize)
}

/// For a title bar Windows draws itself: whether the mouse is on its minimize button. Such a window
/// answers the hit test with the button sizes of old, one button off from what is on screen.
/// None when the program draws its own.
fn on_native_button(window: HWND, at: POINT) -> Option<bool> {
    let (mut outer, mut buttons, mut client) = (RECT::default(), RECT::default(), POINT::default());
    // SAFETY: plain out-parameters, the attribute one with the size passed.
    unsafe {
        GetWindowRect(window, &mut outer).ok()?;
        DwmGetWindowAttribute(window, DWMWA_CAPTION_BUTTON_BOUNDS, std::ptr::from_mut(&mut buttons).cast(), std::mem::size_of::<RECT>() as u32).ok()?;
        if !ClientToScreen(window, &mut client).as_bool() {
            return None;
        }
    }
    if !is_native(client.y - outer.top, buttons) {
        return None;
    }
    let has_button = unsafe { GetWindowLongW(window, GWL_STYLE) } as u32 & WS_MINIMIZEBOX.0 != 0;
    Some(has_button && in_minimize_third(at, outer, buttons))
}

/// Windows draws the buttons when it says where they are and the program's own area starts below
/// them. Programs with their own title bar reach up into that space.
fn is_native(client_below_top: i32, buttons: RECT) -> bool {
    buttons.right > buttons.left && client_below_top - buttons.top >= (buttons.bottom - buttons.top) / 2
}

/// `buttons` is counted from the corner of the window's `outer` rectangle.
fn in_minimize_third(at: POINT, outer: RECT, buttons: RECT) -> bool {
    let (x, y) = (at.x - outer.left, at.y - outer.top);
    let right = buttons.left + (buttons.right - buttons.left) / NATIVE_BUTTONS;
    (buttons.left..right).contains(&x) && (buttons.top..buttons.bottom).contains(&y)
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

    /// Measured on a standard window: 700 wide at 610, its buttons from 507 to 692.
    #[test]
    fn a_native_minimize_button_is_the_left_third_of_the_buttons() {
        let outer = RECT { left: 610, top: 315, right: 1310, bottom: 765 };
        let buttons = RECT { left: 507, top: 0, right: 692, bottom: 37 };
        let on = |x, y| in_minimize_third(POINT { x, y }, outer, buttons);
        assert!(on(1142, 333));
        assert!(!on(1187, 333), "that is maximize, though the hit test calls it minimize");
        assert!(!on(1116, 333));
        assert!(!on(1142, 352), "below the title bar");
    }

    #[test]
    fn only_buttons_above_the_programs_own_area_are_native() {
        let buttons = RECT { left: 507, top: 0, right: 692, bottom: 37 };
        assert!(is_native(31, buttons));
        assert!(!is_native(0, buttons), "the program draws over the title bar");
        assert!(!is_native(31, RECT::default()), "no buttons reported");
    }

    #[test]
    fn points_left_of_the_first_monitor_stay_negative() {
        let lp = packed(POINT { x: -5, y: 300 }).0;
        assert_eq!((lp as u16 as i16, (lp >> 16) as u16 as i16), (-5, 300));
    }
}
