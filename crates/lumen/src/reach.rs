//! Windows of programs that run as administrator, such as Task Manager. Windows stops Lumen
//! from minimizing, restoring or closing them itself (UIPI), so the signed `lumen-reach` helper
//! does it when installed (`scripts/install-reach.ps1`).

use std::path::PathBuf;

use crate::reach_verb::Verb;

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Threading::{OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, PostMessageW, ShowWindowAsync, SW_HIDE, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOWNOACTIVATE, WM_CLOSE};

/// Whether a process runs elevated; None when Windows will not say.
fn elevated(pid: u32) -> Option<bool> {
    // SAFETY: both handles are closed here, and the out-buffer is the size passed.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut token = HANDLE::default();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token);
        let _ = CloseHandle(process);
        opened.ok()?;
        let mut info = TOKEN_ELEVATION::default();
        let mut len = 0;
        let read = GetTokenInformation(token, TokenElevation, Some(std::ptr::from_mut(&mut info).cast()), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut len);
        let _ = CloseHandle(token);
        read.ok().map(|()| info.TokenIsElevated != 0)
    }
}

fn owner(window: HWND) -> u32 {
    let mut pid = 0;
    // SAFETY: a plain out-parameter.
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    pid
}

/// Whether the window belongs to a program above Lumen. One that will not say counts as above.
pub fn out_of_reach(window: HWND) -> bool {
    let pid = owner(window);
    pid != 0 && elevated(pid).unwrap_or(true) && !elevated(std::process::id()).unwrap_or(false)
}

/// Where the install script puts the helper.
fn helper() -> Option<PathBuf> {
    let path = PathBuf::from(std::env::var_os("ProgramFiles")?).join(r"Lumen\lumen-reach.exe");
    path.is_file().then_some(path)
}

pub fn has_helper() -> bool {
    helper().is_some()
}

fn helper_args(verb: Verb, window: HWND) -> String {
    format!("{} {}", verb.name(), window.0 as isize)
}

/// Has the helper act on a window. False when it is not installed.
fn ask_helper(verb: Verb, window: HWND) -> bool {
    let Some(path) = helper() else { return false };
    let program = HSTRING::from(path.as_os_str());
    let args = HSTRING::from(helper_args(verb, window));
    // Windows checks the signature as it starts, so it runs aside. Only the shell may start it.
    let start = move || {
        // SAFETY: the strings outlive the call.
        let result = unsafe { ShellExecuteW(HWND::default(), w!("open"), &program, &args, PCWSTR::null(), SW_HIDE) };
        if result.0 as usize <= 32 {
            crate::warn!("lumen-reach could not be started");
        }
    };
    match std::thread::Builder::new().name("lumen-reach".into()).spawn(start) {
        Ok(_) => true,
        Err(e) => {
            crate::warn!("lumen-reach could not be started: {e}");
            false
        }
    }
}

/// Minimizes, maximizes or brings back a window, through the helper for one out of reach.
pub fn show(window: HWND, verb: Verb) {
    let how = match verb {
        Verb::Minimize => SW_MINIMIZE,
        Verb::Maximize => SW_MAXIMIZE,
        Verb::Restore => SW_RESTORE,
        Verb::Show => SW_SHOWNOACTIVATE,
        Verb::Close => return close(window),
    };
    if out_of_reach(window) && ask_helper(verb, window) {
        return;
    }
    // SAFETY: no pointers are passed. The result only says whether it was visible before.
    let _ = unsafe { ShowWindowAsync(window, how) };
}

fn taskkill_args(pid: u32, force: bool) -> String {
    format!("{}/PID {pid}", if force { "/F " } else { "" })
}

/// Has Windows' own taskkill end the program, as administrator: the user is asked first (UAC).
/// Without `force` its windows are only asked to close.
pub fn end_as_admin(pid: u32, force: bool) {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let program = HSTRING::from(format!(r"{root}\System32\taskkill.exe"));
    let args = HSTRING::from(taskkill_args(pid, force));
    // The call waits for the answer to the prompt, so it runs aside.
    let ask = move || {
        // SAFETY: the strings outlive the call.
        let result = unsafe { ShellExecuteW(HWND::default(), w!("runas"), &program, &args, PCWSTR::null(), SW_HIDE) };
        if result.0 as usize <= 32 {
            crate::warn!("program could not be ended as administrator");
        }
    };
    if let Err(e) = std::thread::Builder::new().name("lumen-end-admin".into()).spawn(ask) {
        crate::warn!("program could not be ended: {e}");
    }
}

/// Asks a window to close. For one out of reach the helper does it;
/// without the helper, Windows asks the user first (UAC).
pub fn close(window: HWND) {
    // SAFETY: posting a message without pointers.
    if let Err(e) = unsafe { PostMessageW(window, WM_CLOSE, WPARAM(0), LPARAM(0)) } {
        let pid = owner(window);
        if e.code() == ERROR_ACCESS_DENIED.to_hresult() && pid != 0 {
            if !ask_helper(Verb::Close, window) {
                end_as_admin(pid, false);
            }
        } else {
            crate::warn!("window could not be asked to close: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_tells_whether_it_is_elevated() {
        assert!(elevated(std::process::id()).is_some());
        assert!(elevated(0).is_none());
    }

    #[test]
    fn helper_is_told_the_verb_and_the_window() {
        assert_eq!(helper_args(Verb::Minimize, HWND(42 as *mut _)), "minimize 42");
        assert_eq!(Verb::parse(Verb::Show.name()), Some(Verb::Show));
    }

    #[test]
    fn force_is_only_passed_when_asked() {
        assert_eq!(taskkill_args(42, false), "/PID 42");
        assert_eq!(taskkill_args(42, true), "/F /PID 42");
    }
}
