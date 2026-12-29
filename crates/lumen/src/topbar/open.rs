//! The open windows, as the Window menu lists them.

use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowTextW, IsIconic, SetForegroundWindow, ShowWindowAsync, SW_MINIMIZE, SW_RESTORE};

use super::menus::OpenWindow;

fn handles() -> Vec<HWND> {
    unsafe extern "system" fn each(window: HWND, out: LPARAM) -> BOOL {
        if crate::dock::is_app_window(window) {
            // SAFETY: `out` is the vector `handles` passed, alive for the whole enumeration.
            (*(out.0 as *mut Vec<HWND>)).push(window);
        }
        true.into()
    }
    let mut out: Vec<HWND> = Vec::new();
    if let Err(e) = unsafe { EnumWindows(Some(each), LPARAM(std::ptr::from_mut(&mut out) as isize)) } {
        crate::warn!("the open windows could not be listed: {e}");
    }
    out
}

pub fn list(front: HWND) -> Vec<OpenWindow> {
    handles()
        .into_iter()
        .map(|window| {
            let mut text = [0u16; 512];
            let n = unsafe { GetWindowTextW(window, &mut text) }.max(0) as usize;
            OpenWindow { id: window.0 as isize, title: String::from_utf16_lossy(&text[..n]), front: window == front }
        })
        .collect()
}

pub fn activate(id: isize) {
    let window = HWND(id as *mut _);
    unsafe {
        if IsIconic(window).as_bool() && !ShowWindowAsync(window, SW_RESTORE).as_bool() {
            crate::warn!("the window could not be restored");
        }
        if !SetForegroundWindow(window).as_bool() {
            crate::launcher::shell::switch_to(window);
        }
    }
}

pub fn minimize_all() {
    for window in handles() {
        // The result only says whether it was visible before.
        let _ = unsafe { ShowWindowAsync(window, SW_MINIMIZE) };
    }
}

pub fn show_all() {
    for window in handles().into_iter().filter(|&w| unsafe { IsIconic(w) }.as_bool()) {
        let _ = unsafe { ShowWindowAsync(window, SW_RESTORE) };
    }
}
