//! Hot corners on a thread of their own, so nothing the rest of Lumen is busy with can make a
//! corner slow. What only the app can do is posted back to it.

use std::cell::RefCell;
use std::sync::mpsc::{channel, Sender};
use std::thread::JoinHandle;

use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, KillTimer, PostMessageW, PostQuitMessage, RegisterClassW, MSG, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, WM_APP, WM_CLOSE,
    WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_POWERBROADCAST, WM_TIMER, WM_WTSSESSION_CHANGE, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP, WTS_SESSION_UNLOCK,
};

use super::config::HotCornersConfig;
use super::{HotCorners, Request};

const WM_CONFIG: u32 = WM_APP + 1;

/// Where the app wants to hear of the actions only it can do.
#[derive(Clone, Copy)]
pub struct Replies {
    pub window: isize,
    pub launchpad: u32,
    pub launcher: u32,
}

thread_local! {
    static STATE: RefCell<Option<(HotCorners, Replies)>> = const { RefCell::new(None) };
}

/// The running module. Dropping it stops the thread.
pub struct Corners {
    window: isize,
    thread: Option<JoinHandle<()>>,
    cfg: HotCornersConfig,
}

impl Corners {
    /// `None` when the thread or its window cannot be made, which is logged.
    pub fn start(replies: Replies, cfg: &HotCornersConfig) -> Option<Self> {
        let (made, window) = channel();
        let first = cfg.clone();
        let thread = std::thread::Builder::new()
            .name("lumen-corners".into())
            .spawn(move || run(replies, &first, &made))
            .map_err(|e| crate::error!("hot corners cannot start: {e}"))
            .ok()?;
        let window = window.recv().ok()?;
        Some(Self { window, thread: Some(thread), cfg: cfg.clone() })
    }

    pub fn set_config(&mut self, cfg: &HotCornersConfig) {
        if *cfg == self.cfg {
            return;
        }
        self.cfg = cfg.clone();
        let boxed = Box::into_raw(Box::new(cfg.clone()));
        if let Err(e) = post(self.window, WM_CONFIG, boxed as isize) {
            crate::warn!("hot corners missed a settings change: {e}");
            // Nothing will receive it, so it is taken back.
            drop(unsafe { Box::from_raw(boxed) });
        }
    }
}

impl Drop for Corners {
    fn drop(&mut self) {
        if let Err(e) = post(self.window, WM_CLOSE, 0) {
            crate::warn!("hot corners cannot be stopped: {e}");
            return;
        }
        if self.thread.take().is_some_and(|t| t.join().is_err()) {
            crate::warn!("the hot corners thread panicked");
        }
    }
}

fn post(window: isize, message: u32, lp: isize) -> Result<()> {
    unsafe { PostMessageW(HWND(window as *mut _), message, WPARAM(0), LPARAM(lp)) }
}

fn run(replies: Replies, cfg: &HotCornersConfig, made: &Sender<isize>) {
    let window = match unsafe { create_window() } {
        Ok(window) => window,
        Err(e) => {
            crate::error!("hot corners cannot start: {e}");
            return;
        }
    };
    STATE.with(|s| *s.borrow_mut() = Some((HotCorners::new(window, cfg), replies)));
    // The receiver waits for this, so it cannot be gone.
    let _ = made.send(window.0 as isize);
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        unsafe { DispatchMessageW(&msg) };
    }
}

/// A hidden top-level window, not a message-only one: it has to hear of screen changes.
unsafe fn create_window() -> Result<HWND> {
    const CLASS: PCWSTR = w!("LumenCorners");
    let instance = GetModuleHandleW(None)?;
    let class = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: instance.into(), lpszClassName: CLASS, ..Default::default() };
    // A class that did not register shows up as a window that cannot be made.
    RegisterClassW(&class);
    CreateWindowExW(WS_EX_TOOLWINDOW, CLASS, w!(""), WS_POPUP, 0, 0, 0, 0, None, None, instance, None)
}

/// Runs `f` unless the module is already busy with a message or gone.
fn with<R>(f: impl FnOnce(&mut HotCorners, Replies) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(|(c, r)| f(c, *r))))
}

fn reply(replies: Replies, request: Option<Request>) {
    let message = match request {
        Some(Request::Launchpad) => replies.launchpad,
        Some(Request::Launcher) => replies.launcher,
        None => return,
    };
    if let Err(e) = post(replies.window, message, 0) {
        crate::warn!("Lumen did not hear the corner: {e}");
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        crate::mouse::WM_MOUSE => {
            with(|c, r| reply(r, c.moved(crate::mouse::button(wp))));
        }
        WM_TIMER => match wp.0 {
            super::TIMER_DWELL => {
                with(|c, r| reply(r, c.dwelled()));
            }
            super::TIMER_SETTLE => {
                with(|c, r| reply(r, c.settled()));
            }
            super::TIMER_HINT_OFF => {
                with(|c, _| c.hide_hint());
            }
            super::TIMER_DISPLAY_OFF => {
                // Fails only when no timer was running.
                let _ = KillTimer(hwnd, super::TIMER_DISPLAY_OFF);
                super::act::turn_display_off(hwnd);
            }
            _ => {}
        },
        WM_CONFIG => {
            let cfg = Box::from_raw(lp.0 as *mut HotCornersConfig);
            with(|c, _| c.set_config(&cfg));
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED => {
            with(|c, _| c.refresh());
        }
        WM_POWERBROADCAST => {
            if wp.0 as u32 == PBT_APMRESUMEAUTOMATIC || wp.0 as u32 == PBT_APMRESUMESUSPEND {
                with(|c, _| c.refresh());
            }
            return LRESULT(1);
        }
        WM_WTSSESSION_CHANGE => {
            if wp.0 as u32 == WTS_SESSION_UNLOCK {
                with(|c, _| c.refresh());
            }
        }
        WM_CLOSE => {
            // Dropped while the window is still there to take its timers and notices off.
            STATE.with(|s| s.borrow_mut().take());
            if let Err(e) = DestroyWindow(hwnd) {
                crate::warn!("hot corners window not removed: {e}");
                PostQuitMessage(0);
            }
        }
        WM_DESTROY => PostQuitMessage(0),
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}
