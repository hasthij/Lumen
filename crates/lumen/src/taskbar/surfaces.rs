//! The Start menu and the notification center. Both are XAML apps of their own, so the
//! taskbar's helper is loaded into each and told which look to draw.

use std::os::windows::process::CommandExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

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
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Copy)]
struct Host {
    exe: &'static str,
    /// The window the helper makes inside this host.
    tap_class: PCWSTR,
}

// The class names are string literals, so a host can go to the thread that loads the helper.
unsafe impl Send for Host {}

const START: Host = Host { exe: "startmenuexperiencehost.exe", tap_class: w!("LumenTapStart") };
const NOTIFICATIONS: Host = Host { exe: "shellexperiencehost.exe", tap_class: w!("LumenTapShell") };

/// What the helper is told: the tint as ARGB, and 0 = solid fill, 1 = blur, 2 = acrylic.
/// `None` is Windows' own look.
fn request(look: &TaskbarLook) -> Option<(u32, u32)> {
    let colour = super::argb(&TaskbarLook { mode: "tinted".into(), ..look.clone() });
    match look.mode.as_str() {
        "clear" => Some((0, 0)),
        "tinted" => Some((colour, 0)),
        "blur" => Some((colour, 1)),
        "acrylic" => Some((colour, 2)),
        _ => None,
    }
}

#[derive(Default)]
struct Surface {
    injecting: Arc<AtomicBool>,
    tried: Option<Instant>,
    looked: Option<Instant>,
    /// The helper window last told, and what it was told.
    sent: Option<(isize, Option<(u32, u32)>)>,
}

impl Surface {
    fn refresh(&mut self, host: Host, look: &TaskbarLook) {
        let want = request(look);
        if let Some(tap) = tap_window(host) {
            let state = (tap.0 as isize, want);
            if self.sent != Some(state) {
                send(tap, want);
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
        let (busy, window) = (self.injecting.clone(), window.0 as isize);
        let spawned = std::thread::Builder::new().name("lumen-blur".into()).spawn(move || {
            match inject(host, HWND(window as *mut _)) {
                Ok(()) => {
                    crate::info!("window blur helper loaded into {}", host.exe);
                    wake();
                }
                Err(e) => crate::warn!("window blur could not reach {}: {e}", host.exe),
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
}

impl Surfaces {
    pub fn refresh(&mut self, cfg: &TaskbarConfig) {
        self.start.refresh(START, &cfg.start_menu);
        self.notifications.refresh(NOTIFICATIONS, &cfg.notifications);
    }
}

/// Puts back Windows' own look wherever the helper is loaded.
pub fn restore() {
    for host in [START, NOTIFICATIONS] {
        if let Some(tap) = tap_window(host) {
            send(tap, None);
        }
    }
}

fn send(tap: HWND, want: Option<(u32, u32)>) {
    let (msg, argb, kind) = match want {
        Some((argb, kind)) => (super::WM_TAP_APPLY, argb, kind),
        None => (super::WM_TAP_RESTORE, 0, 0),
    };
    if let Err(e) = unsafe { PostMessageW(tap, msg, WPARAM(argb as usize), LPARAM(kind as isize)) } {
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
        TaskbarLook { mode: mode.into(), color: "#102030".into(), opacity: 1.0 }
    }

    #[test]
    #[ignore = "reads the live desktop"]
    fn the_hosts_windows_can_be_found() {
        for host in [START, NOTIFICATIONS] {
            println!("{}: {:?}", host.exe, core_window(host.exe));
        }
    }

    #[test]
    fn each_mode_asks_the_helper_for_its_own_look() {
        assert_eq!(request(&look("normal")), None);
        assert_eq!(request(&look("nonsense")), None);
        assert_eq!(request(&look("clear")), Some((0, 0)));
        assert_eq!(request(&look("blur")), Some((0xFF10_2030, 1)));
        assert_eq!(request(&look("acrylic")), Some((0xFF10_2030, 2)));
    }

    #[test]
    fn start_and_notifications_are_left_alone_until_chosen() {
        let cfg = TaskbarConfig::default();
        assert_eq!((request(&cfg.start_menu), request(&cfg.notifications)), (None, None));
    }
}
