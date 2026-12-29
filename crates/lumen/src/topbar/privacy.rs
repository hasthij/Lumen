//! Whether an app is using the microphone or the camera, as Windows records it for its own
//! privacy indicator: an entry whose last use started and has not stopped.

use std::cell::Cell;
use std::time::{Duration, Instant};

use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::System::Registry::{RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_QWORD};

const STORE: &str = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore";
/// Desktop programs are listed one level down, under this key.
const UNPACKAGED: &str = "NonPackaged";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Device {
    Microphone,
    Camera,
}

/// The store has an entry per app that ever asked, so it is not read on every tick.
const FRESH_FOR: Duration = Duration::from_secs(2);

thread_local! {
    static LAST: Cell<Option<(Instant, (bool, bool))>> = const { Cell::new(None) };
}

/// Whether the microphone and the camera are in use.
pub fn in_use() -> (bool, bool) {
    match LAST.get() {
        Some((at, seen)) if at.elapsed() < FRESH_FOR => seen,
        _ => {
            let seen = (used(Device::Microphone), used(Device::Camera));
            LAST.set(Some((Instant::now(), seen)));
            seen
        }
    }
}

fn running(start: Option<u64>, stop: Option<u64>) -> bool {
    start.is_some_and(|s| s != 0) && stop == Some(0)
}

fn used(device: Device) -> bool {
    let name = match device {
        Device::Microphone => "microphone",
        Device::Camera => "webcam",
    };
    let Some(store) = Key::open(HKEY_CURRENT_USER, &format!(r"{STORE}\{name}")) else { return false };
    store.any(|app, child| match app {
        UNPACKAGED => child.any(|_, program| program.running()),
        _ => child.running(),
    })
}

struct Key(HKEY);

impl Key {
    fn open(parent: HKEY, path: &str) -> Option<Self> {
        let mut key = HKEY::default();
        unsafe { RegOpenKeyExW(parent, &HSTRING::from(path), 0, KEY_READ, &mut key) }.is_ok().then_some(Self(key))
    }

    fn any(&self, mut found: impl FnMut(&str, &Key) -> bool) -> bool {
        let mut name = [0u16; 512];
        (0..)
            .map_while(|index| {
                let mut len = name.len() as u32;
                unsafe { RegEnumKeyExW(self.0, index, PWSTR(name.as_mut_ptr()), &mut len, None, PWSTR::null(), None, None) }.is_ok().then(|| String::from_utf16_lossy(&name[..len as usize]))
            })
            .any(|child| Key::open(self.0, &child).is_some_and(|key| found(&child, &key)))
    }

    fn number(&self, value: PCWSTR) -> Option<u64> {
        let mut out = 0u64;
        let mut size = std::mem::size_of::<u64>() as u32;
        let read = unsafe { RegGetValueW(self.0, PCWSTR::null(), value, RRF_RT_REG_QWORD, None, Some(std::ptr::from_mut(&mut out).cast()), Some(&mut size)) };
        read.is_ok().then_some(out)
    }

    fn running(&self) -> bool {
        running(self.number(w!("LastUsedTimeStart")), self.number(w!("LastUsedTimeStop")))
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        // Fails only for a handle that is not open.
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_use_means_started_and_not_stopped() {
        assert!(running(Some(5), Some(0)));
        assert!(!running(Some(5), Some(9)));
        assert!(!running(Some(0), Some(0)));
        assert!(!running(None, None));
    }
}
