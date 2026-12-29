//! Tiny append-only log at %LOCALAPPDATA%\Lumen\lumen.log, rotated at 1 MB.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use windows::Win32::System::SystemInformation::GetLocalTime;

static LOCK: Mutex<()> = Mutex::new(());
const MAX_BYTES: u64 = 1024 * 1024;

pub fn dir() -> PathBuf {
    // Development aid: logs go to the repo's lumen-logs folder when it exists, because the
    // desktop app that builds Lumen sees a virtualized copy of AppData.
    if cfg!(feature = "dev-logs") {
        let dev = PathBuf::from(r"C:\Main\Lumen\lumen-logs");
        if dev.is_dir() {
            return dev;
        }
    }
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Lumen")
}

pub fn write(level: &str, msg: &str) {
    let _guard = LOCK.lock();
    let dir = dir();
    let _ = fs::create_dir_all(&dir);
    let path = dir.join("lumen.log");
    if fs::metadata(&path).map(|m| m.len() > MAX_BYTES).unwrap_or(false) {
        let _ = fs::rename(&path, dir.join("lumen.old.log"));
    }
    let t = unsafe { GetLocalTime() };
    let line = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03} {level} {msg}\r\n",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    );
    if cfg!(debug_assertions) {
        // eprint! panics when stderr is closed (launched without a console); ignore that.
        let _ = std::io::Write::write_all(&mut std::io::stderr(), line.as_bytes());
    }
    // If the shared log is locked or unwritable (another copy of Lumen, a sync client, an
    // antivirus scan), fall back to a per-process file instead of losing the line.
    let mut file = OpenOptions::new().create(true).append(true).open(&path);
    if file.is_err() {
        file = OpenOptions::new().create(true).append(true).open(dir.join(format!("lumen.{}.log", std::process::id())));
    }
    if let Ok(mut f) = file {
        let _ = f.write_all(line.as_bytes());
    }
}

#[macro_export]
macro_rules! info {
    ($($t:tt)*) => { $crate::log::write("INFO ", &format!($($t)*)) };
}

#[macro_export]
macro_rules! warn {
    ($($t:tt)*) => { $crate::log::write("WARN ", &format!($($t)*)) };
}

#[macro_export]
macro_rules! error {
    ($($t:tt)*) => { $crate::log::write("ERROR", &format!($($t)*)) };
}

pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let bt = std::backtrace::Backtrace::force_capture();
        write("PANIC", &format!("{info}\r\n{bt}"));
        // A panic in a window procedure ends the process with nothing dropped. A Dock that
        // lives through it hides the taskbar again by itself.
        crate::dock::restore_taskbar();
    }));
}
