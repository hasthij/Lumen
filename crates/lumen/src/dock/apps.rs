//! Starting, showing and closing other programs.

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
use windows::Win32::UI::Input::KeyboardAndMouse::{MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, VIRTUAL_KEY, VK_DELETE, VK_HOME, VK_LEFT, VK_LWIN, VK_RIGHT};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW,
    GetForegroundWindow, GetWindowLongW, GWL_EXSTYLE, SW_SHOWNOACTIVATE, WS_EX_TOPMOST, GetWindowThreadProcessId, IsIconic, IsWindowVisible, PostMessageW, SetForegroundWindow, SetWindowPos, ShowWindowAsync, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SW_MINIMIZE, SW_RESTORE,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WM_CLOSE,
};

use super::config::DockPin;
use crate::launcher::item::Action;
use crate::launcher::shell;

pub fn hwnd(id: isize) -> HWND {
    HWND(id as *mut _)
}

/// "Animation effects" is turned off in the Windows settings.
pub fn reduced_motion() -> bool {
    let mut on = BOOL(1);
    unsafe {
        // If Windows does not say, animations are on.
        let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
    !on.as_bool()
}

/// "Transparency effects" is turned off in the Windows settings.
pub fn reduced_transparency() -> bool {
    let (mut on, mut size) = (1u32, 4u32);
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("EnableTransparency"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut on as *mut u32).cast()),
            Some(&mut size),
        )
    };
    // If Windows does not say, transparency is on.
    read.is_ok() && on == 0
}

/// The part of the screen a window really covers, without its invisible borders.
pub fn frame(window: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe { DwmGetWindowAttribute(window, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, std::mem::size_of::<RECT>() as u32) }.ok()?;
    (r.right > r.left && r.bottom > r.top).then_some(r)
}

pub fn covers(id: isize, area: &RECT) -> bool {
    let h = hwnd(id);
    unsafe {
        if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
            return false;
        }
    }
    frame(h).is_some_and(|r| r.left < area.right && r.right > area.left && r.top < area.bottom && r.bottom > area.top)
}

pub fn is_minimized(id: isize) -> bool {
    unsafe { IsIconic(hwnd(id)).as_bool() }
}

pub fn is_visible(id: isize) -> bool {
    unsafe { IsWindowVisible(hwnd(id)).as_bool() }
}

pub fn in_front(id: isize) -> bool {
    unsafe { GetForegroundWindow() == hwnd(id) }
}

/// What to hand to Windows to open a target; folders like the Recycle Bin go through Explorer.
fn command(target: &str, args: &str) -> (String, String) {
    if target.starts_with("shell:") && !target.starts_with(shell::APPS_FOLDER) {
        ("explorer.exe".into(), target.into())
    } else {
        (target.into(), args.into())
    }
}

pub fn open(target: &str, args: &str) {
    let (target, args) = command(target, args);
    shell::run(&Action::Open { target, args }, HWND::default());
}

pub fn launch(app: &DockPin) {
    if app.target.is_empty() && !app.aumid.is_empty() {
        open(&format!("{}{}", shell::APPS_FOLDER, app.aumid), "");
    } else {
        open(if app.target.is_empty() { &app.exe } else { &app.target }, &app.args);
    }
}

pub fn activate(id: isize) {
    unsafe {
        if is_minimized(id) {
            let _ = ShowWindowAsync(hwnd(id), SW_RESTORE);
        }
        if !SetForegroundWindow(hwnd(id)).as_bool() {
            shell::switch_to(hwnd(id));
        }
    }
}

/// Puts a window directly behind another one, without giving it the focus.
pub fn raise_behind(id: isize, above: isize) {
    unsafe {
        if let Err(e) = SetWindowPos(hwnd(id), hwnd(above), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS) {
            crate::warn!("window could not be brought forward: {e}");
        }
    }
}

pub fn is_topmost(id: isize) -> bool {
    unsafe { GetWindowLongW(hwnd(id), GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 }
}

/// Brings a minimized window back without giving it the focus.
pub fn restore_quietly(id: isize) {
    unsafe {
        let _ = ShowWindowAsync(hwnd(id), SW_SHOWNOACTIVATE);
    }
}

pub fn minimize(id: isize) {
    unsafe {
        let _ = ShowWindowAsync(hwnd(id), SW_MINIMIZE);
    }
}

pub fn close(id: isize) {
    unsafe {
        if let Err(e) = PostMessageW(hwnd(id), WM_CLOSE, WPARAM(0), LPARAM(0)) {
            crate::warn!("window could not be asked to close: {e}");
        }
    }
}

pub fn force_quit(id: isize) {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd(id), Some(&mut pid));
        let image = shell::process_image(pid).unwrap_or_default();
        let Some(pid) = kill_target(pid, &image, || store_app_pid(id, pid)) else { return close(id) };
        match OpenProcess(PROCESS_TERMINATE, false, pid) {
            Ok(p) => {
                if let Err(e) = TerminateProcess(p, 1) {
                    crate::warn!("program could not be ended: {e}");
                }
                let _ = CloseHandle(p);
            }
            Err(e) => crate::warn!("program could not be ended: {e}"),
        }
    }
}

/// The process Force Quit may end for a window, or `None` when it can only be asked to close.
fn kill_target(owner: u32, image: &str, store_app: impl FnOnce() -> Option<u32>) -> Option<u32> {
    let image = image.to_lowercase();
    // Explorer is the desktop too, and pid 0 means the window is already gone.
    if owner == 0 || image.ends_with(r"\explorer.exe") {
        None
    } else if image.ends_with(r"\applicationframehost.exe") {
        // The host frames every Store app at once; only the app inside may be ended.
        store_app()
    } else {
        Some(owner)
    }
}

/// The process of the Store app shown in a frame window. A minimised one has let go of it.
fn store_app_pid(frame: isize, host: u32) -> Option<u32> {
    unsafe {
        let child = FindWindowExW(hwnd(frame), HWND::default(), w!("Windows.UI.Core.CoreWindow"), PCWSTR::null()).ok()?;
        let mut pid = 0;
        GetWindowThreadProcessId(child, Some(&mut pid));
        (pid != 0 && pid != host).then_some(pid)
    }
}

/// Presses the Windows key, alone or with another key.
pub fn press_win(with: Option<VIRTUAL_KEY>) {
    let mut keys = vec![VK_LWIN];
    keys.extend(with);
    press_keys(&keys);
}

/// The presses and releases of `keys` held together: down in order, up in reverse.
fn chord(keys: &[VIRTUAL_KEY]) -> Vec<(VIRTUAL_KEY, bool)> {
    let down = keys.iter().map(|&k| (k, false));
    down.chain(keys.iter().rev().map(|&k| (k, true))).collect()
}

/// Sends `keys` held together to whatever has the focus.
pub fn press_keys(keys: &[VIRTUAL_KEY]) {
    // These share their scan codes with the number pad and need telling apart.
    const EXTENDED: [VIRTUAL_KEY; 5] = [VK_LWIN, VK_LEFT, VK_RIGHT, VK_HOME, VK_DELETE];
    let inputs: Vec<INPUT> = chord(keys)
        .into_iter()
        .map(|(vk, up)| {
            let extended = if EXTENDED.contains(&vk) { KEYEVENTF_EXTENDEDKEY } else { KEYBD_EVENT_FLAGS(0) };
            let flags = extended | if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
            let scan = unsafe { MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) } as u16;
            INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, ..Default::default() } } }
        })
        .collect();
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        crate::warn!("Windows did not accept a key press");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chord_releases_its_keys_in_reverse() {
        let (a, b) = (VK_LWIN, VK_LEFT);
        assert_eq!(chord(&[a, b]), [(a, false), (b, false), (b, true), (a, true)]);
        assert!(chord(&[]).is_empty());
    }

    #[test]
    fn shell_folders_open_in_explorer_and_programs_directly() {
        assert_eq!(command("shell:RecycleBinFolder", ""), ("explorer.exe".into(), "shell:RecycleBinFolder".into()));
        let app = format!("{}Some.App_1!App", shell::APPS_FOLDER);
        assert_eq!(command(&app, "").0, app);
        assert_eq!(command(r"C:\a.exe", "-x"), (r"C:\a.exe".into(), "-x".into()));
    }
}

#[cfg(test)]
mod force_quit_tests {
    use super::kill_target;

    #[test]
    fn force_quit_never_ends_a_shared_host() {
        let host = r"C:\Windows\System32\ApplicationFrameHost.exe";
        assert_eq!(kill_target(7, host, || Some(9)), Some(9));
        assert_eq!(kill_target(7, host, || None), None);
        assert_eq!(kill_target(7, r"C:\Windows\explorer.exe", || Some(9)), None);
        assert_eq!(kill_target(0, "", || Some(9)), None);
        assert_eq!(kill_target(7, r"C:\Apps\notes.exe", || Some(9)), Some(7));
    }
}
