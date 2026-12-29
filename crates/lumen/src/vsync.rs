//! Waiting for the screen's next frame.
//!
//! Windows 11 has a clock that ticks with every frame of the screen. `DwmFlush` misses
//! several of them now and then, which shows as a stutter, so it is only the fallback.

use std::time::Duration;

use windows::core::{s, w, HRESULT};
use windows::Win32::Foundation::{BOOL, HANDLE, WAIT_FAILED};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

/// Waited instead when there is nothing to wait on.
pub const FRAME: Duration = Duration::from_millis(8);
/// A screen that is off does not tick.
const LONGEST_WAIT_MS: u32 = 100;

type Wait = unsafe extern "system" fn(count: u32, handles: *const HANDLE, timeout_ms: u32) -> u32;
type Boost = unsafe extern "system" fn(enable: BOOL) -> HRESULT;

pub struct FrameClock {
    wait: Option<Wait>,
    boost: Option<Boost>,
    /// The screen was asked to run at its fastest and has not been let go.
    boosted: bool,
}

impl FrameClock {
    pub fn new() -> Self {
        // Looked up by name: Windows 10 does not have them.
        let module = unsafe { LoadLibraryExW(w!("dcomp.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.ok();
        // The types are the documented signatures of these two functions.
        let (wait, boost) = unsafe {
            (
                module.and_then(|m| GetProcAddress(m, s!("DCompositionWaitForCompositorClock"))).map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, Wait>(f)),
                module.and_then(|m| GetProcAddress(m, s!("DCompositionBoostCompositorClock"))).map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, Boost>(f)),
            )
        };
        Self { wait, boost, boosted: false }
    }

    /// Returns when the screen is ready for the next frame of a movement.
    pub fn wait(&mut self) {
        self.boost(true);
        let ticked = match self.wait {
            Some(wait) => unsafe { wait(0, std::ptr::null(), LONGEST_WAIT_MS) != WAIT_FAILED.0 },
            None => unsafe { DwmFlush() }.is_ok(),
        };
        if !ticked {
            std::thread::sleep(FRAME);
        }
    }

    /// Nothing moves any more.
    pub fn rest(&mut self) {
        self.boost(false);
    }

    /// Screens that change their rate run at the fastest one while something moves.
    fn boost(&mut self, on: bool) {
        let Some(boost) = self.boost else { return };
        if self.boosted != on && unsafe { boost(on.into()) }.is_ok() {
            self.boosted = on;
        }
    }
}

impl Drop for FrameClock {
    fn drop(&mut self) {
        self.rest();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn frames_keep_coming_and_the_screen_is_let_go_after() {
        let mut clock = FrameClock::new();
        let start = Instant::now();
        for _ in 0..5 {
            clock.wait();
        }
        assert!(start.elapsed() < Duration::from_secs(1));
        clock.rest();
        assert!(!clock.boosted);
    }
}
