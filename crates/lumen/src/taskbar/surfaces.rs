//! The Start menu, Search, Quick Settings and the notification center. Each is a XAML app
//! of its own, so the taskbar's helper is loaded into each and told which look to draw.

use std::os::windows::process::CommandExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
use windows::core::{s, w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{FreeLibrary, HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::{TaskbarConfig, TaskbarLook};

/// How long after a failed try the helper is offered to a host again.
const RETRY: Duration = Duration::from_secs(10);
/// A host that is asleep takes the helper only once it wakes, so the hook stays this long.
const PATIENCE: Duration = Duration::from_secs(30);
/// Looking for a host's window walks every app window, so it is not done more often.
const LOOK_EVERY: Duration = Duration::from_secs(1);
const POLL: Duration = Duration::from_millis(100);
/// How long a host that is awake gets to say what it painted.
const REPLY_MS: u32 = 300;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Copy)]
struct Host {
    exe: &'static str,
    /// The window the helper makes inside this host.
    tap_class: PCWSTR,
}

// The class names are string literals, so a host can go to the thread that loads the helper.
unsafe impl Send for Host {}

const START: Host = Host { exe: "startmenuexperiencehost.exe", tap_class: w!("LumenTapStart5") };
const NOTIFICATIONS: Host = Host { exe: "shellexperiencehost.exe", tap_class: w!("LumenTapShell5") };
const SEARCH: Host = Host { exe: "searchhost.exe", tap_class: w!("LumenTapSearch5") };
const QUICK: Host = Host { exe: "shellhost.exe", tap_class: w!("LumenTapQuick5") };
const HOSTS: [Host; 4] = [START, NOTIFICATIONS, SEARCH, QUICK];

/// What the helper is told: the tint as ARGB, and a look word whose low byte is 0 = solid
/// fill, 1 = blur, 2 = acrylic and whose next byte is the frost in percent.
/// `None` is Windows' own look.
fn request(look: &TaskbarLook) -> Option<(u32, u32)> {
    let colour = super::argb(&TaskbarLook { mode: "tinted".into(), ..look.clone() });
    let frost = (look.frost.clamp(0.0, 1.0) * 100.0).round() as u32;
    match look.mode.as_str() {
        "clear" => Some((0, 0)),
        "tinted" => Some((colour, 0)),
        "blur" => Some((colour, 1)),
        "acrylic" => Some((colour, 2 | (frost << 8))),
        _ => None,
    }
}

#[derive(Default)]
struct Surface {
    injecting: Arc<AtomicBool>,
    /// Set after a failed try, so a sleeping host is reported once and not on every retry.
    failed: Arc<AtomicBool>,
    tried: Option<Instant>,
    looked: Option<Instant>,
    /// The helper window last told, and what it was told.
    sent: Option<(isize, Option<(u32, u32)>)>,
}

impl Surface {
    /// Loaded into a host that has drawn nothing yet, so there is no helper window to tell.
    fn unanswered(&self, look: &TaskbarLook, host: Host) -> bool {
        self.tried.is_some() && request(look).is_some() && tap_window(host).is_none()
    }

    fn refresh(&mut self, host: Host, look: &TaskbarLook) {
        let want = request(look);
        if let Some(tap) = tap_window(host) {
            let state = (tap.0 as isize, want);
            if self.sent != Some(state) {
                send(host, tap, want);
                self.sent = Some(state);
            }
            return;
        }
        let resting = self.tried.is_some_and(|t| t.elapsed() < RETRY) || self.looked.is_some_and(|t| t.elapsed() < LOOK_EVERY);
        if want.is_none() || resting || self.injecting.load(Ordering::SeqCst) {
            return;
        }
        self.looked = Some(Instant::now());
        let Some(window) = core_window(host.exe) else { return };
        self.tried = Some(Instant::now());
        self.injecting.store(true, Ordering::SeqCst);
        let (busy, failed, window) = (self.injecting.clone(), self.failed.clone(), window.0 as isize);
        let spawned = std::thread::Builder::new().name("lumen-blur".into()).spawn(move || {
            match inject(host, HWND(window as *mut _)) {
                Ok(()) => {
                    failed.store(false, Ordering::SeqCst);
                    crate::info!("window blur helper loaded into {}", host.exe);
                    wake();
                }
                Err(e) => {
                    if !failed.swap(true, Ordering::SeqCst) {
                        crate::info!("window blur is waiting for {} to wake: {e}", host.exe);
                    }
                }
            }
            busy.store(false, Ordering::SeqCst);
        });
        if let Err(e) = spawned {
            self.injecting.store(false, Ordering::SeqCst);
            crate::warn!("window blur could not start: {e}");
        }
    }
}

#[derive(Default)]
pub struct Surfaces {
    start: Surface,
    notifications: Surface,
    search: Surface,
    quick: Surface,
    follow: FollowUps,
}

/// A flyout draws a moment after it takes the foreground, and no event says when.
/// So each new foreground window buys a few more looks, and no more.
#[derive(Default)]
struct FollowUps {
    foreground: isize,
    left: u8,
}

const FOLLOW_UPS: u8 = 6;

impl FollowUps {
    fn again(&mut self, foreground: isize, waiting: bool) -> bool {
        if foreground != self.foreground {
            self.foreground = foreground;
            self.left = FOLLOW_UPS;
        }
        if !waiting || self.left == 0 {
            return false;
        }
        self.left -= 1;
        true
    }
}

impl Surfaces {
    /// True when the app should call again shortly.
    pub fn refresh(&mut self, cfg: &TaskbarConfig) -> bool {
        self.start.refresh(START, &cfg.start_menu);
        self.notifications.refresh(NOTIFICATIONS, &cfg.notifications);
        self.search.refresh(SEARCH, &cfg.search);
        self.quick.refresh(QUICK, &cfg.quick_settings);
        let waiting = self.start.unanswered(&cfg.start_menu, START)
            || self.notifications.unanswered(&cfg.notifications, NOTIFICATIONS)
            || self.search.unanswered(&cfg.search, SEARCH)
            || self.quick.unanswered(&cfg.quick_settings, QUICK);
        self.follow.again(unsafe { GetForegroundWindow() }.0 as isize, waiting)
    }
}

/// Puts back Windows' own look wherever the helper is loaded.
pub fn restore() {
    for host in HOSTS {
        if let Some(tap) = tap_window(host) {
            send(host, tap, None);
        }
    }
}

/// Splits a helper's answer into the elements it has seen and the backgrounds it painted.
fn reply(answer: usize) -> (usize, usize) {
    (answer >> 16, answer & 0xFFFF)
}

fn send(host: Host, tap: HWND, want: Option<(u32, u32)>) {
    let (msg, argb, kind) = match want {
        Some((argb, kind)) => (super::WM_TAP_APPLY, argb, kind),
        None => (super::WM_TAP_RESTORE, 0, 0),
    };
    let (wparam, lparam) = (WPARAM(argb as usize), LPARAM(kind as isize));
    let mut answer = 0usize;
    if unsafe { SendMessageTimeoutW(tap, msg, wparam, lparam, SMTO_ABORTIFHUNG, REPLY_MS, Some(&mut answer)) }.0 != 0 {
        let (seen, painted) = reply(answer);
        if want.is_some() {
            crate::info!("window blur: {} painted {painted} backgrounds of {seen} elements", host.exe);
        }
        return;
    }
    // A sleeping host answers nothing; the look waits in its queue until it wakes.
    if let Err(e) = unsafe { PostMessageW(tap, msg, wparam, lparam) } {
        crate::warn!("window blur helper did not take the look: {e}");
    }
}

/// Has the app look again, so that a helper just loaded is told its look.
fn wake() {
    let notify = super::NOTIFY.load(Ordering::SeqCst);
    if notify != 0 {
        if let Err(e) = unsafe { PostMessageW(HWND(notify as *mut _), super::WM_TASKBAR_EVENT, WPARAM(0), LPARAM(0)) } {
            crate::warn!("window blur could not report back: {e}");
        }
    }
}

fn tap_window(host: Host) -> Option<HWND> {
    unsafe { FindWindowExW(HWND_MESSAGE, None, host.tap_class, None) }.ok().filter(|h| !h.is_invalid())
}

fn core_window(exe: &str) -> Option<HWND> {
    let mut after = HWND::default();
    while let Ok(h) = unsafe { FindWindowExW(None, after, w!("Windows.UI.Core.CoreWindow"), None) } {
        if h.is_invalid() {
            break;
        }
        let image = crate::launcher::shell::process_image(super::window_pid(h)).unwrap_or_default();
        if image.to_lowercase().ends_with(exe) {
            return Some(h);
        }
        after = h;
    }
    None
}

/// Loads the helper into the process that owns `window`, with the same temporary hook the
/// taskbar uses. These hosts are sandboxed and may only read a file that allows app packages.
fn inject(host: Host, window: HWND) -> Result<(), String> {
    let dll = super::helper_path()?;
    let granted = std::process::Command::new("icacls")
        .arg(&dll)
        .args(["/grant", "*S-1-15-2-1:(RX)"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("icacls: {e}"))?;
    if !granted.status.success() {
        return Err(format!("icacls failed with {}", granted.status));
    }
    unsafe {
        let thread = GetWindowThreadProcessId(window, None);
        let module = LoadLibraryW(&HSTRING::from(dll.as_os_str())).map_err(|e| format!("load helper: {e}"))?;
        let result = (|| {
            let proc = GetProcAddress(module, s!("CallWndProc")).ok_or("helper has no hook procedure")?;
            let hook = SetWindowsHookExW(WH_CALLWNDPROC, Some(std::mem::transmute(proc)), module, thread).map_err(|e| format!("hook: {e}"))?;
            let asked = Instant::now();
            while tap_window(host).is_none() && asked.elapsed() < PATIENCE {
                // Any message to the thread makes Windows load the helper there.
                let _ = SendMessageTimeoutW(window, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 1000, None);
                std::thread::sleep(POLL);
            }
            let _ = UnhookWindowsHookEx(hook);
            tap_window(host).map(|_| ()).ok_or_else(|| "it didn't answer in time".to_string())
        })();
        let _ = FreeLibrary(module);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look(mode: &str) -> TaskbarLook {
        TaskbarLook { mode: mode.into(), color: "#102030".into(), opacity: 1.0, frost: 0.4 }
    }

    #[test]
    fn a_new_foreground_window_buys_only_a_few_more_looks() {
        let mut follow = super::FollowUps::default();
        assert!((0..super::FOLLOW_UPS).all(|_| follow.again(7, true)));
        assert!(!follow.again(7, true));
        assert!(follow.again(8, true));
        assert!(!follow.again(9, false));
    }

    #[test]
    #[ignore = "reads the live desktop"]
    fn the_hosts_windows_can_be_found() {
        for host in HOSTS {
            println!("{}: {:?}", host.exe, core_window(host.exe));
        }
    }

    #[test]
    fn each_mode_asks_the_helper_for_its_own_look() {
        assert_eq!(request(&look("normal")), None);
        assert_eq!(request(&look("nonsense")), None);
        assert_eq!(request(&look("clear")), Some((0, 0)));
        assert_eq!(request(&look("blur")), Some((0xFF10_2030, 1)));
        assert_eq!(request(&look("tinted")), Some((0xFF10_2030, 0)));
        assert_eq!(request(&look("acrylic")), Some((0xFF10_2030, 2 | (40 << 8))));
    }

    #[test]
    fn a_helpers_answer_splits_into_seen_and_painted() {
        assert_eq!(reply((300 << 16) | 2), (300, 2));
        assert_eq!(reply(0), (0, 0));
    }

    #[test]
    fn menus_and_flyouts_are_left_alone_until_chosen() {
        let cfg = TaskbarConfig::default();
        for look in [&cfg.start_menu, &cfg.notifications, &cfg.search, &cfg.quick_settings] {
            assert_eq!(request(look), None);
        }
    }
}
