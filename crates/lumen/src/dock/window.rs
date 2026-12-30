//! The Dock's windows and the messages they get.
//!
//! One window shows the Dock and lets every click through; a second, invisible one lies over
//! the panel and takes the mouse. Window procedures only note what happened. The Dock's loop
//! works through the notes, so nothing ever runs in the middle of something else.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HANDLE, HWND, LPARAM, LRESULT, RECT, WAIT_FAILED, WAIT_TIMEOUT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::Shell::{ABN_FULLSCREENAPP, ABN_POSCHANGED};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::system;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left,
    Middle,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Event {
    /// The mouse is over the Dock's window; where exactly is read when the frame is drawn.
    Mouse,
    MouseLeft,
    /// The same three for the pane of an app's windows.
    PeekMouse,
    PeekLeft,
    PeekUp(Button),
    Down(Button),
    Up(Button),
    CaptureLost,
    /// A worker has something ready.
    Worker,
    Config,
    Timer(usize),
    /// A window opened, closed, came to the front or changed its title.
    Windows,
    Flash(isize),
    Minimized(isize),
    Restored(isize),
    /// The main mouse button went down or came up, anywhere on the screen.
    PressedAnywhere,
    ReleasedAnywhere,
    /// Another window finished moving, or a different one is in front.
    Moved,
    /// Files are being dragged over the Dock.
    Files,
    FilesLeft,
    FilesDropped,
    Hotkey(usize),
    Quit,
}

pub const WM_WORKER: u32 = WM_APP + 1;
pub const WM_CONFIG: u32 = WM_APP + 2;
pub const WM_QUIT_DOCK: u32 = WM_APP + 3;
pub const WM_APPBAR: u32 = WM_APP + 4;

pub const TIMER_SECOND: usize = 1;
pub const TIMER_WINDOWS: usize = 2;
pub const TIMER_HIDE: usize = 3;
pub const TIMER_SPRING_OPEN: usize = 4;
/// Resolution, scaling or work area changed.
pub const TIMER_DESKTOP: usize = 5;
/// Explorer started again.
pub const TIMER_TASKBAR: usize = 6;
/// Smart hiding: is a window lying where the Dock is? Maximizing one sends no event of its own.
pub const TIMER_COVER: usize = 7;
pub const TIMER_HOLD: usize = 8;
pub const TIMER_DRAG: usize = 9;
pub const TIMER_KEYBOARD: usize = 10;
/// The mouse has rested on an app long enough to be shown its windows.
pub const TIMER_PEEK: usize = 11;
/// The mouse left the app and its pane.
pub const TIMER_PEEK_CLOSE: usize = 12;
/// The minimize button was let go of and no window has gone.
pub const TIMER_DISARM: usize = 13;
pub const COVER_MS: u32 = 200;
const DESKTOP_DELAY_MS: u32 = 400;
const TASKBAR_DELAY_MS: u32 = 1500;

/// `RegisterShellHookWindow` codes.
const HSHELL_CREATED: usize = 1;
const HSHELL_DESTROYED: usize = 2;
const HSHELL_ACTIVATED: usize = 4;
const HSHELL_REDRAW: usize = 6;
const HSHELL_RUDE_ACTIVATED: usize = 0x8004;
const HSHELL_FLASH: usize = 0x8006;

thread_local! {
    static EVENTS: RefCell<VecDeque<Event>> = const { RefCell::new(VecDeque::new()) };
    static TRACKING: Cell<bool> = const { Cell::new(false) };
    static PEEK_TRACKING: Cell<bool> = const { Cell::new(false) };
    static SHELL_HOOK: Cell<u32> = const { Cell::new(0) };
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
    /// The separator's cursor says it can be dragged.
    static CURSOR: Cell<PCWSTR> = const { Cell::new(IDC_ARROW) };
}

pub fn push(e: Event) {
    EVENTS.with_borrow_mut(|q| {
        // Repeats of these carry nothing new.
        if q.back() != Some(&e) || matches!(e, Event::Down(_) | Event::Up(_) | Event::PeekUp(_)) {
            q.push_back(e);
        }
    });
}

pub fn next() -> Option<Event> {
    EVENTS.with_borrow_mut(|q| q.pop_front())
}

pub fn set_cursor(id: PCWSTR) {
    CURSOR.set(id);
}

/// Handles everything that is waiting.
pub fn pump() {
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Sleeps until something happens and handles it, or until `limit` has passed. False when
/// waiting is no longer possible.
pub fn wait(limit: Option<Duration>) -> bool {
    let until = limit.map(|limit| Instant::now() + limit);
    loop {
        unsafe {
            if let Some(until) = until {
                // Rounded up, so the caller does not wake just short of its time and sleep again.
                let left = until.saturating_duration_since(Instant::now());
                let ms = u32::try_from(left.as_millis() + 1).unwrap_or(u32::MAX - 1);
                let woke = MsgWaitForMultipleObjectsEx(None, ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                if woke == WAIT_TIMEOUT {
                    return true;
                }
                if woke == WAIT_FAILED {
                    return false;
                }
            }
            let mut msg = MSG::default();
            if GetMessageW(&mut msg, None, 0, 0).0 <= 0 {
                return false;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            if is_news(msg.message, EVENTS.with_borrow(|q| !q.is_empty())) {
                return true;
            }
        }
    }
}

/// Raw input arrives with every move of the mouse anywhere, which is no reason to draw unless
/// it left something to handle.
fn is_news(message: u32, queued: bool) -> bool {
    message != WM_INPUT || queued
}

unsafe fn create(class: PCWSTR, proc: WNDPROC, ex: WINDOW_EX_STYLE, owner: HWND) -> Result<HWND> {
    let instance = GetModuleHandleW(None)?;
    let wc = WNDCLASSEXW { cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: proc, hInstance: instance.into(), lpszClassName: class, ..Default::default() };
    // Fails harmlessly when the class is already there from the last time the Dock was on.
    RegisterClassExW(&wc);
    let ex = ex | WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
    CreateWindowExW(ex, class, w!("Lumen Dock"), WS_POPUP, 0, 0, 1, 1, owner, None, instance, None)
}

/// A window that only shows what the compositor puts in it.
pub fn create_display() -> Result<HWND> {
    unsafe {
        let hwnd = create(w!("LumenDock"), Some(display_proc), WS_EX_NOREDIRECTIONBITMAP | WS_EX_TRANSPARENT, HWND::default())?;
        SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)?;
        Ok(hwnd)
    }
}

/// The window property that keeps Windows from treating a window as a fullscreen app.
const NON_RUDE: PCWSTR = w!("NonRudeHWND");

/// A window over the whole monitor for windows flying into the Dock, right behind the Dock.
pub fn create_effect(mon: RECT, dock: HWND) -> Result<HWND> {
    unsafe {
        let hwnd = create(w!("LumenDockEffect"), Some(display_proc), WS_EX_NOREDIRECTIONBITMAP | WS_EX_TRANSPARENT, HWND::default())?;
        // A window this size counts as a fullscreen app unless it says otherwise: the taskbar
        // steps back and the Dock and top bar hide, so the whole screen jumps.
        let ready = SetPropW(hwnd, NON_RUDE, HANDLE(1 as _))
            .and_then(|()| SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA))
            .and_then(|()| SetWindowPos(hwnd, dock, mon.left, mon.top, mon.right - mon.left, mon.bottom - mon.top, SWP_NOACTIVATE | SWP_SHOWWINDOW));
        if let Err(e) = ready {
            let _ = DestroyWindow(hwnd);
            return Err(e);
        }
        Ok(hwnd)
    }
}

/// A window for the live pictures on the Dock's tiles. An owned window always lies above its
/// owner, so the pictures stay above the panel whatever is raised.
pub fn create_preview(owner: HWND, area: RECT) -> Result<HWND> {
    unsafe {
        let hwnd = create(w!("LumenDockPreview"), Some(display_proc), WS_EX_NOREDIRECTIONBITMAP | WS_EX_TRANSPARENT, owner)?;
        if let Err(e) = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA) {
            let _ = DestroyWindow(hwnd);
            return Err(e);
        }
        place(hwnd, area);
        show(hwnd, true);
        Ok(hwnd)
    }
}

/// The pane of an app's windows. Destroyed when it closes.
pub fn create_peek() -> Result<HWND> {
    PEEK_TRACKING.set(false);
    unsafe { create(w!("LumenDockPeek"), Some(peek_proc), WINDOW_EX_STYLE(0), HWND::default()) }
}

unsafe extern "system" fn peek_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEMOVE => {
            if !PEEK_TRACKING.replace(true) {
                let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                PEEK_TRACKING.set(TrackMouseEvent(&mut t).is_ok());
            }
            note(Event::PeekMouse)
        }
        WM_MOUSELEAVE => {
            PEEK_TRACKING.set(false);
            note(Event::PeekLeft)
        }
        WM_LBUTTONUP => note(Event::PeekUp(Button::Left)),
        WM_MBUTTONUP => note(Event::PeekUp(Button::Middle)),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

pub fn create_input() -> Result<HWND> {
    unsafe {
        let hwnd = create(w!("LumenDockInput"), Some(input_proc), WINDOW_EX_STYLE(0), HWND::default())?;
        // Invisible to the eye, but Windows still sends it the mouse.
        SetLayeredWindowAttributes(hwnd, COLORREF(0), 1, LWA_ALPHA)?;
        SHELL_HOOK.set(RegisterWindowMessageW(w!("SHELLHOOK")));
        TASKBAR_CREATED.set(RegisterWindowMessageW(w!("TaskbarCreated")));
        if !RegisterShellHookWindow(hwnd).as_bool() {
            crate::warn!("dock gets no notice of new windows; it still checks every second");
        }
        Ok(hwnd)
    }
}

pub fn place(hwnd: HWND, r: RECT) {
    unsafe {
        if let Err(e) = SetWindowPos(hwnd, HWND_TOPMOST, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE | SWP_NOOWNERZORDER) {
            crate::warn!("dock window could not be moved: {e}");
        }
    }
}

pub fn show(hwnd: HWND, on: bool) {
    unsafe {
        let _ = ShowWindow(hwnd, if on { SW_SHOWNOACTIVATE } else { SW_HIDE });
    }
}

unsafe extern "system" fn display_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    DefWindowProcW(hwnd, msg, wp, lp)
}

unsafe extern "system" fn input_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let done = LRESULT(0);
    match msg {
        WM_MOUSEMOVE => {
            if !TRACKING.replace(true) {
                let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                TRACKING.set(TrackMouseEvent(&mut t).is_ok());
            }
            push(Event::Mouse);
            done
        }
        WM_MOUSELEAVE => {
            TRACKING.set(false);
            push(Event::MouseLeft);
            done
        }
        WM_LBUTTONDOWN => note(Event::Down(Button::Left)),
        WM_LBUTTONUP => note(Event::Up(Button::Left)),
        WM_MBUTTONDOWN => note(Event::Down(Button::Middle)),
        WM_MBUTTONUP => note(Event::Up(Button::Middle)),
        WM_RBUTTONDOWN => note(Event::Down(Button::Right)),
        WM_RBUTTONUP => note(Event::Up(Button::Right)),
        WM_CAPTURECHANGED => note(Event::CaptureLost),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_SETCURSOR => {
            if let Ok(c) = LoadCursorW(None, CURSOR.get()) {
                SetCursor(c);
            }
            LRESULT(1)
        }
        WM_INPUT => {
            match super::caption::main_button(lp) {
                Some(true) => push(Event::PressedAnywhere),
                Some(false) => push(Event::ReleasedAnywhere),
                None => {}
            }
            // Windows cleans up after the message here.
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_TIMER => note(Event::Timer(wp.0)),
        WM_HOTKEY => note(Event::Hotkey(wp.0)),
        WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE => {
            // Several of these come at once; the desktop is ready a moment later.
            SetTimer(hwnd, TIMER_DESKTOP, DESKTOP_DELAY_MS, None);
            done
        }
        WM_APPBAR => {
            if matches!(wp.0 as u32, ABN_POSCHANGED | ABN_FULLSCREENAPP) {
                push(Event::Moved);
            }
            done
        }
        WM_WORKER => note(Event::Worker),
        WM_CONFIG => note(Event::Config),
        // A shutdown that another program cancelled ends the session with `wp` 0: stay.
        WM_ENDSESSION if wp.0 == 0 => done,
        WM_QUIT_DOCK | WM_ENDSESSION => {
            // A menu runs a loop of its own.
            super::panel::dismiss(hwnd);
            note(Event::Quit)
        }
        m if m != 0 && m == SHELL_HOOK.get() => {
            match wp.0 {
                HSHELL_FLASH => push(Event::Flash(lp.0)),
                HSHELL_CREATED | HSHELL_DESTROYED | HSHELL_ACTIVATED | HSHELL_RUDE_ACTIVATED | HSHELL_REDRAW => push(Event::Windows),
                _ => {}
            }
            done
        }
        m if m != 0 && m == TASKBAR_CREATED.get() => {
            SetTimer(hwnd, TIMER_TASKBAR, TASKBAR_DELAY_MS, None);
            done
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn note(e: Event) -> LRESULT {
    push(e);
    LRESULT(0)
}

/// Tells the Dock when other programs' windows are minimized, restored, moved or brought up.
pub struct Hooks(Vec<HWINEVENTHOOK>);

thread_local! {
    static EXPLORER_HOOK: Cell<HWINEVENTHOOK> = Cell::new(HWINEVENTHOOK::default());
}

/// Watches Explorer for showing a hidden taskbar again. A restarted Explorer is another
/// process, so this is called again for it.
pub fn watch_explorer() {
    unwatch_explorer();
    let Some(process) = system::explorer_process() else { return };
    let hook = unsafe { SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(on_event), process, 0, WINEVENT_OUTOFCONTEXT) };
    if hook.is_invalid() {
        crate::warn!("dock could not watch for the taskbar coming back");
    }
    EXPLORER_HOOK.set(hook);
}

fn unwatch_explorer() {
    let hook = EXPLORER_HOOK.take();
    if !hook.is_invalid() {
        unsafe {
            let _ = UnhookWinEvent(hook);
        }
    }
}

impl Hooks {
    pub fn new() -> Self {
        let ranges = [(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND), (EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZEEND), (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND)];
        let hooks: Vec<_> = ranges.iter().map(|&(a, b)| unsafe { SetWinEventHook(a, b, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT) }).filter(|h| !h.is_invalid()).collect();
        if hooks.len() < ranges.len() {
            crate::warn!("dock could not watch all window events");
        }
        watch_explorer();
        Self(hooks)
    }
}

impl Drop for Hooks {
    fn drop(&mut self) {
        unwatch_explorer();
        for h in &self.0 {
            unsafe {
                let _ = UnhookWinEvent(*h);
            }
        }
    }
}

unsafe extern "system" fn on_event(_: HWINEVENTHOOK, event: u32, hwnd: HWND, object: i32, _: i32, _: u32, _: u32) {
    if object != OBJID_WINDOW.0 || hwnd.is_invalid() {
        return;
    }
    let id = hwnd.0 as isize;
    match event {
        EVENT_OBJECT_SHOW => system::shown(hwnd),
        EVENT_SYSTEM_MINIMIZESTART => push(Event::Minimized(id)),
        EVENT_SYSTEM_MINIMIZEEND => push(Event::Restored(id)),
        EVENT_SYSTEM_FOREGROUND | EVENT_SYSTEM_MOVESIZEEND => push(Event::Moved),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn mouse_movement_alone_does_not_wake_the_dock() {
        assert!(!super::is_news(super::WM_INPUT, false));
        assert!(super::is_news(super::WM_INPUT, true));
        assert!(super::is_news(super::WM_TIMER, false));
    }

    use super::*;

    #[test]
    fn effect_window_is_not_mistaken_for_a_fullscreen_app() {
        // Far off every screen, so nothing shows while the test runs.
        let away = RECT { left: -32000, top: -32000, right: -31999, bottom: -31999 };
        let hwnd = create_effect(away, HWND::default()).expect("effect window");
        unsafe {
            assert!(!GetPropW(hwnd, NON_RUDE).is_invalid());
            DestroyWindow(hwnd).expect("destroy");
        }
    }
}
