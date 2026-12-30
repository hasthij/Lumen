//! Gives Windows' tray overflow flyout the Dock's look, through the helper in Explorer.
//! Works with Window blur off: it follows the Dock and the top bar, which open that flyout.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::config::Config;

const WM_TAP_FLYOUT: u32 = WM_APP + 3;
const SOLID: u32 = 0;
const BLUR: u32 = 1;
/// Set in `WANTED` when Lumen's look is on.
const ON: u64 = 1 << 40;
/// Explorer may still be starting, so loading the helper is tried again.
const TRIES: u32 = 4;
const RETRY: Duration = Duration::from_secs(3);
/// How long the helper's window is waited for once it has loaded.
const WINDOW_POLLS: u32 = 50;
const WINDOW_POLL: Duration = Duration::from_millis(100);
/// Explorer restarting this soon after the load, twice, is blamed on the helper.
const TOO_SOON: Duration = Duration::from_secs(20);
const STRIKES: u32 = 2;

/// The latest look asked for, so a slow load never applies a stale one.
static WANTED: AtomicU64 = AtomicU64::new(0);
static STRUCK: AtomicU32 = AtomicU32::new(0);
static LOADED_AT: Mutex<Option<Instant>> = Mutex::new(None);

/// The flyout's colour (ARGB) and kind, or `None` to leave it as Windows draws it.
fn look(cfg: &Config) -> Option<(u32, u32)> {
    if !(cfg.modules.dock || cfg.modules.topbar) {
        return None;
    }
    let tint = crate::theme::parse_hex(&cfg.dock.tint).unwrap_or([0.0; 3]);
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    let alpha = byte(cfg.dock.opacity as f32 / 100.0);
    let argb = (alpha << 24) | (byte(tint[0]) << 16) | (byte(tint[1]) << 8) | byte(tint[2]);
    Some((argb, if cfg.dock.blur { BLUR } else { SOLID }))
}

fn pack(look: Option<(u32, u32)>) -> u64 {
    look.map_or(0, |(argb, kind)| ON | (u64::from(kind) << 32) | u64::from(argb))
}

/// Tells a loaded helper what is wanted now. False when there is no helper to tell.
fn send() -> bool {
    let Some(tap) = super::tap_window() else { return false };
    let wanted = WANTED.load(Ordering::SeqCst);
    let kind = if wanted & ON == 0 { -1 } else { ((wanted >> 32) & 0xFF) as isize };
    if let Err(e) = unsafe { PostMessageW(tap, WM_TAP_FLYOUT, WPARAM(wanted as u32 as usize), LPARAM(kind)) } {
        crate::error!("could not style the tray flyout: {e}");
    }
    true
}

/// Loads the helper into Explorer and hands it the look. Runs off the main thread.
fn load() {
    for _ in 0..TRIES {
        if WANTED.load(Ordering::SeqCst) == 0 {
            return;
        }
        let done = super::explorer_pid().ok_or_else(|| "Explorer is not running".to_string()).and_then(|pid| super::inject(pid, ""));
        match done {
            Ok(()) => {
                *LOADED_AT.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
                for _ in 0..WINDOW_POLLS {
                    if send() {
                        return;
                    }
                    std::thread::sleep(WINDOW_POLL);
                }
                crate::error!("the helper for the tray flyout loaded but is not answering");
                return;
            }
            Err(e) => crate::error!("could not load the helper for the tray flyout: {e}"),
        }
        std::thread::sleep(RETRY);
    }
}

/// Brings the flyout in line with the settings.
pub fn sync(cfg: &Config) {
    let wanted = pack(look(cfg));
    WANTED.store(wanted, Ordering::SeqCst);
    if send() || wanted == 0 || STRUCK.load(Ordering::SeqCst) >= STRIKES {
        return;
    }
    if let Err(e) = std::thread::Builder::new().name("tray-flyout".into()).spawn(load) {
        crate::error!("could not start styling the tray flyout: {e}");
    }
}

/// Explorer came back without the helper.
pub fn explorer_restarted(cfg: &Config) {
    let loaded = LOADED_AT.lock().unwrap_or_else(|e| e.into_inner()).take();
    if loaded.is_some_and(|at| at.elapsed() < TOO_SOON) {
        STRUCK.fetch_add(1, Ordering::SeqCst);
    }
    sync(cfg);
}

/// Back to Windows' own flyout.
pub fn off() {
    WANTED.store(0, Ordering::SeqCst);
    send();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flyout_follows_the_docks_look() {
        let mut cfg = Config::default();
        cfg.modules.dock = false;
        cfg.modules.topbar = false;
        assert_eq!(look(&cfg), None);
        cfg.modules.dock = true;
        assert_eq!(look(&cfg), Some((0x8C1C_1C1E, BLUR)));
        cfg.dock.blur = false;
        cfg.dock.opacity = 100;
        assert_eq!(look(&cfg), Some((0xFF1C_1C1E, SOLID)));
    }

    #[test]
    fn the_top_bar_alone_styles_it_too() {
        let mut cfg = Config::default();
        cfg.modules.dock = false;
        cfg.modules.topbar = true;
        assert!(look(&cfg).is_some());
    }

    #[test]
    fn a_clear_black_look_is_still_on() {
        assert_eq!(pack(None), 0);
        assert_ne!(pack(Some((0, SOLID))), 0);
    }
}
