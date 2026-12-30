//! The mouse, wherever it is, for the parts of Lumen that need it.
//!
//! Windows allows one raw input registration per process, so it is made here once, on a thread
//! of its own, and what happens is passed on to every window that asked. Nothing is registered
//! while nobody is asking.

use std::sync::{Mutex, OnceLock, PoisonError};

use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::{E_FAIL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::{GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RIDEV_INPUTSINK, RIDEV_REMOVE, RID_INPUT, RIM_TYPEMOUSE};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, GetSystemMetrics, PostMessageW, RegisterClassW, HWND_MESSAGE, MSG, RI_MOUSE_LEFT_BUTTON_DOWN, RI_MOUSE_LEFT_BUTTON_UP,
    RI_MOUSE_RIGHT_BUTTON_DOWN, RI_MOUSE_RIGHT_BUTTON_UP, SM_SWAPBUTTON, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_INPUT, WNDCLASSW,
};

/// Posted to a watching window. `wparam` is read with [`button`].
pub const WM_MOUSE: u32 = WM_APP + 64;

/// The mouse among the raw input devices: generic desktop page, mouse.
const PAGE_GENERIC: u16 = 1;
const USAGE_MOUSE: u16 = 2;
const DOWN: usize = 1;
const UP: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Watcher {
    window: isize,
    /// Wants to hear of movement too, not just the main button.
    moves: bool,
}

static WATCHERS: Mutex<Vec<Watcher>> = Mutex::new(Vec::new());
/// The window raw input is aimed at; 0 when it could not be made.
static SINK: OnceLock<isize> = OnceLock::new();

/// Starts or stops sending `window` the presses of the main button, and with `moves` every
/// movement as well.
pub fn watch(window: HWND, moves: bool, on: bool) -> Result<()> {
    let mut watchers = WATCHERS.lock().unwrap_or_else(PoisonError::into_inner);
    let before = watchers.len();
    set(&mut watchers, Watcher { window: window.0 as isize, moves }, on);
    if (before == 0) == watchers.is_empty() {
        return Ok(());
    }
    let done = register(!watchers.is_empty());
    if done.is_err() && on {
        watchers.clear();
    }
    done
}

fn set(watchers: &mut Vec<Watcher>, watcher: Watcher, on: bool) {
    watchers.retain(|w| w.window != watcher.window);
    if on {
        watchers.push(watcher);
    }
}

/// What a `WM_MOUSE` says of the main button: down, up, or nothing (the mouse moved).
pub fn button(wp: WPARAM) -> Option<bool> {
    match wp.0 {
        DOWN => Some(true),
        UP => Some(false),
        _ => None,
    }
}

fn register(on: bool) -> Result<()> {
    let sink = HWND(*SINK.get_or_init(start) as *mut _);
    if sink.is_invalid() {
        return Err(E_FAIL.into());
    }
    let device = RAWINPUTDEVICE {
        usUsagePage: PAGE_GENERIC,
        usUsage: USAGE_MOUSE,
        dwFlags: if on { RIDEV_INPUTSINK } else { RIDEV_REMOVE },
        hwndTarget: if on { sink } else { HWND::default() },
    };
    unsafe { RegisterRawInputDevices(&[device], std::mem::size_of::<RAWINPUTDEVICE>() as u32) }
}

/// Runs the sink window on a thread that sleeps until the mouse does something.
fn start() -> isize {
    let (made, window) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new().name("lumen-mouse".into()).spawn(move || {
        let sink = unsafe { create_sink() }.map_err(|e| crate::error!("cannot listen to the mouse: {e}")).unwrap_or_default();
        // The receiver waits for this, so it cannot be gone.
        let _ = made.send(sink.0 as isize);
        let mut msg = MSG::default();
        while !sink.is_invalid() && unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
            unsafe { DispatchMessageW(&msg) };
        }
    });
    if let Err(e) = spawned {
        crate::error!("cannot listen to the mouse: {e}");
        return 0;
    }
    window.recv().unwrap_or(0)
}

unsafe fn create_sink() -> Result<HWND> {
    const CLASS: PCWSTR = w!("LumenMouse");
    let instance = GetModuleHandleW(None)?;
    let class = WNDCLASSW { lpfnWndProc: Some(sink_proc), hInstance: instance.into(), lpszClassName: CLASS, ..Default::default() };
    RegisterClassW(&class);
    CreateWindowExW(WINDOW_EX_STYLE(0), CLASS, w!(""), WINDOW_STYLE(0), 0, 0, 0, 0, HWND_MESSAGE, None, instance, None)
}

unsafe extern "system" fn sink_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_INPUT {
        forward(main_button(lp));
    }
    // Windows cleans up after `WM_INPUT` here.
    DefWindowProcW(hwnd, msg, wp, lp)
}

fn forward(button: Option<bool>) {
    let code = match button {
        Some(true) => DOWN,
        Some(false) => UP,
        None => 0,
    };
    let watchers = WATCHERS.lock().unwrap_or_else(PoisonError::into_inner);
    for watcher in watchers.iter().filter(|w| w.moves || button.is_some()) {
        // Fails only for a window on its way out, which stops watching by itself.
        let _ = unsafe { PostMessageW(HWND(watcher.window as *mut _), WM_MOUSE, WPARAM(code), LPARAM(0)) };
    }
}

fn main_button(lp: LPARAM) -> Option<bool> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_main_button_follows_the_swap_setting() {
        assert_eq!(pressed(RI_MOUSE_LEFT_BUTTON_DOWN, false), Some(true));
        assert_eq!(pressed(RI_MOUSE_LEFT_BUTTON_UP, false), Some(false));
        assert_eq!(pressed(RI_MOUSE_RIGHT_BUTTON_DOWN, false), None);
        assert_eq!(pressed(RI_MOUSE_RIGHT_BUTTON_DOWN, true), Some(true));
    }

    #[test]
    fn a_window_watches_once_and_can_stop() {
        let mut all = Vec::new();
        set(&mut all, Watcher { window: 1, moves: false }, true);
        set(&mut all, Watcher { window: 1, moves: true }, true);
        set(&mut all, Watcher { window: 2, moves: false }, true);
        assert_eq!(all, [Watcher { window: 1, moves: true }, Watcher { window: 2, moves: false }]);
        set(&mut all, Watcher { window: 1, moves: false }, false);
        assert_eq!(all, [Watcher { window: 2, moves: false }]);
    }
}
