//! What a corner does.

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED};
use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_A, VK_CONTROL, VK_D, VK_LWIN, VK_MENU, VK_N, VK_RWIN, VK_SHIFT, VK_TAB};
use windows::Win32::UI::WindowsAndMessaging::{DefWindowProcW, SetTimer, SC_MONITORPOWER, WM_SYSCOMMAND};

use super::config::CornerConfig;
use crate::launcher::item::{Action, SystemCommand};

/// Long enough for the mouse to stop, or its movement would wake the display at once.
const DISPLAY_OFF_DELAY_MS: u32 = 500;
/// The system command that starts the screensaver.
const SC_SCREENSAVE: u32 = 0xF140;
/// What "quick note" opens.
const NOTE_APP: &str = "notepad.exe";
/// `SC_MONITORPOWER` argument for off.
const POWER_OFF: isize = 2;

/// What only the app can do.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Request {
    Launchpad,
    Launcher,
}

pub fn perform(corner: &CornerConfig, window: HWND) -> Option<Request> {
    match corner.action.as_str() {
        "launchpad" => return Some(Request::Launchpad),
        "launcher" => return Some(Request::Launcher),
        "task_view" => press(&[VK_LWIN, VK_TAB]),
        "desktop" => press(&[VK_LWIN, VK_D]),
        "start" => press(&[VK_LWIN]),
        "notifications" => press(&[VK_LWIN, VK_N]),
        "quick_settings" => press(&[VK_LWIN, VK_A]),
        "screensaver" => system_command(window, SC_SCREENSAVE, 0),
        "display_off" => unsafe {
            SetTimer(window, super::TIMER_DISPLAY_OFF, DISPLAY_OFF_DELAY_MS, None);
        },
        "lock" => {
            if !crate::launcher::shell::run(&Action::System(SystemCommand::Lock), HWND::default()) {
                crate::warn!("Windows refused to lock");
            }
        }
        "quick_note" => open(NOTE_APP),
        "open" => open(&corner.target),
        "keys" => press_shortcut(&corner.target),
        _ => {}
    }
    None
}

pub fn turn_display_off(window: HWND) {
    system_command(window, SC_MONITORPOWER, POWER_OFF);
}

/// Holds the screen and the PC awake, or lets them sleep again. Returns whether they are held.
pub fn keep_awake(on: bool) -> bool {
    let state = if on { ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED } else { ES_CONTINUOUS };
    if unsafe { SetThreadExecutionState(state) }.0 == 0 {
        crate::warn!("Windows refused to change the keep-awake state");
        return !on;
    }
    crate::info!("keep awake {}", if on { "on" } else { "off" });
    on
}

fn system_command(window: HWND, command: u32, lp: isize) {
    unsafe { DefWindowProcW(window, WM_SYSCOMMAND, WPARAM(command as usize), LPARAM(lp)) };
}

fn open(target: &str) {
    // Runs aside: a slow program or a dead network path must not freeze Lumen.
    if !target.is_empty() && !crate::launcher::shell::run(&Action::Open { target: target.into(), args: String::new() }, HWND::default()) {
        crate::warn!("Windows could not open {target}");
    }
}

fn press_shortcut(combo: &str) {
    let Some((mods, vk)) = crate::app::parse_hotkey(combo) else {
        if !combo.is_empty() {
            crate::warn!("invalid corner shortcut '{combo}'");
        }
        return;
    };
    press(&chord_of(mods.0, vk));
}

/// The keys of a parsed shortcut, modifiers first.
fn chord_of(mods: u32, vk: u32) -> Vec<VIRTUAL_KEY> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN};
    let held = [(MOD_WIN, VK_LWIN), (MOD_CONTROL, VK_CONTROL), (MOD_ALT, VK_MENU), (MOD_SHIFT, VK_SHIFT)];
    let mut keys: Vec<VIRTUAL_KEY> = held.into_iter().filter(|(m, _)| mods & m.0 != 0).map(|(_, k)| k).collect();
    keys.push(VIRTUAL_KEY(vk as u16));
    keys
}

/// Sends `keys`, first letting go of any modifier held to reach the corner, which would
/// otherwise turn one shortcut into another.
fn press(keys: &[VIRTUAL_KEY]) {
    let held: Vec<VIRTUAL_KEY> = [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN].into_iter().filter(|&k| super::down(k)).collect();
    crate::dock::release_keys(&held);
    crate::dock::press_keys(keys);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shortcut_presses_its_modifiers_first() {
        let (mods, vk) = crate::app::parse_hotkey("Ctrl+Shift+K").expect("parses");
        assert_eq!(chord_of(mods.0, vk), [VK_CONTROL, VK_SHIFT, VIRTUAL_KEY(u16::from(b'K'))]);
    }

    #[test]
    fn only_the_app_actions_are_handed_back() {
        let corner = |action: &str| CornerConfig { action: action.into(), ..Default::default() };
        assert_eq!(perform(&corner("launchpad"), HWND::default()), Some(Request::Launchpad));
        assert_eq!(perform(&corner("launcher"), HWND::default()), Some(Request::Launcher));
        assert_eq!(perform(&corner("none"), HWND::default()), None);
    }
}
