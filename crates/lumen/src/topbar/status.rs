//! Reads what the top bar shows from Windows.

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Globalization::{GetDateFormatEx, GetTimeFormatEx, ENUM_DATE_FORMATS_FLAGS, TIME_NOSECONDS};
use windows::Win32::Networking::WinInet::{InternetGetConnectedState, INTERNET_CONNECTION};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowTextW, GetWindowThreadProcessId};

use super::bar::State;
use super::privacy;

/// `BatteryFlag` bit for "there is no battery".
const NO_BATTERY: u8 = 128;

/// Reads between two looks for the default speaker. Finding it takes milliseconds, reading
/// its level microseconds, so it is kept: at two reads a second this follows a device
/// switch within ten seconds.
const KEEP_FOR: u32 = 20;

/// Something costly to open, kept for `KEEP_FOR` uses. A failed open is kept as long.
pub struct Kept<T> {
    value: Option<T>,
    uses: u32,
}

impl<T> Default for Kept<T> {
    fn default() -> Self {
        Self { value: None, uses: 0 }
    }
}

impl<T> Kept<T> {
    fn get(&mut self, open: impl FnOnce() -> Option<T>) -> Option<&T> {
        if self.uses == 0 {
            self.value = open();
        }
        self.uses = (self.uses + 1) % KEEP_FOR;
        self.value.as_ref()
    }

    /// The value stopped working: open it again at the next use.
    fn forget(&mut self) {
        *self = Self::default();
    }
}

pub type Speaker = Kept<IAudioEndpointVolume>;

fn volume(speaker: &mut Speaker) -> Option<(u8, bool)> {
    let endpoint = speaker.get(|| unsafe { crate::island::mixer::endpoint() })?;
    let read = unsafe { endpoint.GetMasterVolumeLevelScalar().and_then(|v| Ok((v, endpoint.GetMute()?.as_bool()))) };
    match read {
        Ok((level, muted)) => Some(((level * 100.0).round() as u8, muted)),
        // Unplugged since it was opened.
        Err(_) => {
            speaker.forget();
            None
        }
    }
}

/// Everything but the app name.
pub fn sample(speaker: &mut Speaker) -> State {
    let mut connection = INTERNET_CONNECTION::default();
    let (microphone, camera) = privacy::in_use();
    State {
        app: String::new(),
        microphone,
        camera,
        solid: crate::dock::reduced_transparency(),
        off: Default::default(),
        native: Vec::new(),
        clock: clock(),
        battery: battery(),
        volume: volume(speaker),
        online: unsafe { InternetGetConnectedState(&mut connection, 0) }.is_ok(),
    }
}

fn battery() -> Option<(u8, bool)> {
    let mut p = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut p) }.ok()?;
    (p.BatteryFlag & NO_BATTERY == 0 && p.BatteryLifePercent <= 100).then_some((p.BatteryLifePercent, p.ACLineStatus == 1))
}

/// "Tue Dec 29  8:39 AM", with the time written as this user's Windows writes it.
fn clock() -> String {
    let mut buf = [0u16; 64];
    let text = |buf: &[u16], n: i32| String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize]);
    let date = unsafe {
        let n = GetDateFormatEx(PCWSTR::null(), ENUM_DATE_FORMATS_FLAGS(0), None, w!("ddd MMM d"), Some(&mut buf), PCWSTR::null());
        text(&buf, n)
    };
    let time = unsafe {
        let n = GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, None, None, Some(&mut buf));
        text(&buf, n)
    };
    format!("{date}  {time}")
}

/// What to call the app that owns `window`.
pub fn app_name(window: HWND) -> String {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    let exe = crate::launcher::shell::process_image(pid).unwrap_or_default();
    // Store apps all run inside one host program, so only their window says who they are.
    if exe.is_empty() || exe.to_lowercase().ends_with(r"\applicationframehost.exe") {
        let mut buf = [0u16; 128];
        let n = unsafe { GetWindowTextW(window, &mut buf) } as usize;
        return String::from_utf16_lossy(&buf[..n]);
    }
    crate::dock::program_name(&exe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kept_value_is_reopened_only_when_stale_or_forgotten() {
        let mut kept = Kept::default();
        let mut opened = 0;
        let mut use_it = |kept: &mut Kept<u32>| {
            kept.get(|| {
                opened += 1;
                Some(opened)
            })
            .copied()
        };
        for _ in 0..KEEP_FOR {
            assert_eq!(use_it(&mut kept), Some(1));
        }
        assert_eq!(use_it(&mut kept), Some(2));
        kept.forget();
        assert_eq!(use_it(&mut kept), Some(3));
    }
}
