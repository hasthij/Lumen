//! `lumen-reach <verb> <window>`: minimizes, shows or closes one window, including one of a
//! program running as administrator. That needs UI access, which Windows grants only to a signed
//! copy under Program Files (`scripts/install-reach.ps1`). It does nothing else.

#![windows_subsystem = "windows"]

#[path = "../reach_verb.rs"]
mod reach_verb;

use reach_verb::{request, Verb};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{IsWindow, PostMessageW, ShowWindowAsync, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOWNOACTIVATE, WM_CLOSE};

fn carry_out(verb: Verb, window: HWND) -> bool {
    // SAFETY: no pointers are passed; a stale handle only makes the calls fail.
    unsafe {
        if !IsWindow(window).as_bool() {
            return false;
        }
        let show = |how| {
            // The result only says whether it was visible before.
            let _ = ShowWindowAsync(window, how);
            true
        };
        match verb {
            Verb::Minimize => show(SW_MINIMIZE),
            Verb::Maximize => show(SW_MAXIMIZE),
            Verb::Restore => show(SW_RESTORE),
            Verb::Show => show(SW_SHOWNOACTIVATE),
            Verb::Close => PostMessageW(window, WM_CLOSE, WPARAM(0), LPARAM(0)).is_ok(),
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let done = request(&args).is_some_and(|(verb, window)| carry_out(verb, HWND(window as *mut _)));
    std::process::exit(i32::from(!done));
}
