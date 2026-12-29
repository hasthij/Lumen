//! LumenSetup.exe: installs Lumen for the current user (no admin rights needed) and, when
//! started from the install folder as `uninstall.exe` (or with `--uninstall`), removes it.
//!
//! The program files are embedded in this exe, so it is the only file you need to share.
//! Build `lumen` and `lumen-tap` in release mode first (see scripts/package.ps1).

#![windows_subsystem = "windows"]

mod ui;

use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows::core::{w, Interface, HSTRING};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::*;

const LUMEN_EXE: &[u8] = include_bytes!("../../../target/release/lumen.exe");
const LUMEN_TAP: &[u8] = include_bytes!("../../../target/release/lumen_tap.dll");
const VERSION: &str = env!("CARGO_PKG_VERSION");
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Lumen";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Window class of the running app, asked to close before its files are replaced.
const LUMEN_CLASS: &str = "LumenApp";
const CLOSE_POLL_MS: u64 = 100;
const CLOSE_POLLS: u32 = 30;

#[derive(PartialEq, Debug)]
enum Mode {
    /// Show the setup window; `auto` installs at once (Lumen's own updater).
    Window { auto: bool },
    Silent,
    Uninstall { silent: bool },
    Snapshot,
}

fn mode(args: &[String], exe_name: &str) -> Mode {
    let has = |flag: &str| args.iter().any(|a| a == flag);
    let silent = has("/S") || has("--silent");
    if exe_name == "uninstall" || has("--uninstall") {
        Mode::Uninstall { silent }
    } else if has("--snapshot") {
        Mode::Snapshot
    } else if silent {
        Mode::Silent
    } else {
        Mode::Window { auto: has("/update") }
    }
}

fn main() {
    init_com();
    let args: Vec<String> = std::env::args().collect();
    let exe_name = std::env::current_exe().ok().and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_lowercase())).unwrap_or_default();
    match mode(&args, &exe_name) {
        Mode::Uninstall { silent } => uninstall(silent),
        Mode::Silent => {
            if let Err(e) = do_install(None, &|_| {}) {
                message(&format!("Couldn't install Lumen:\n\n{e}"), MB_OK | MB_ICONERROR);
            }
        }
        Mode::Window { auto } => window(auto),
        Mode::Snapshot => {
            if let Err(e) = snapshots(&args) {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
    }
}

fn init_com() {
    unsafe {
        // Already initialised is fine; a real failure shows up when the shortcut is created.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
}

fn window(auto: bool) {
    let upgrade = install_dir().join("lumen.exe").exists();
    let from = if upgrade { installed_version() } else { None };
    // A fresh install suggests starting with Windows; an update shows what is set now.
    let autostart = !upgrade || autostart_enabled();
    if let Err(e) = unsafe { ui::run(ui::View::new(upgrade, from, autostart, auto)) } {
        message(&format!("Couldn't open setup:\n\n{e}"), MB_OK | MB_ICONERROR);
    }
}

/// `--snapshot <folder>`: draw every screen to BMP files, installing nothing.
fn snapshots(args: &[String]) -> Result<(), String> {
    let folder = args.iter().skip_while(|a| *a != "--snapshot").nth(1).ok_or("usage: --snapshot <folder>")?;
    let stages = [("ready", ui::Stage::Ready), ("working", ui::Stage::Working(1)), ("done", ui::Stage::Done), ("failed", ui::Stage::Failed("lumen.exe: Access is denied. (os error 5)".into()))];
    for (name, stage) in stages {
        let mut view = ui::View::new(true, Some("0.7.3".into()), true, false);
        view.stage = stage;
        view.progress = 0.55;
        view.reached = 1;
        unsafe { ui::snapshot(&view, 1.25, &Path::new(folder).join(format!("setup-{name}.bmp")))? };
    }
    Ok(())
}

fn message(text: &str, flags: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("Lumen"), flags) }
}

fn install_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Users\Public"));
    base.join("Programs").join("Lumen")
}

fn start_menu_link() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_default();
    base.join("Microsoft").join("Windows").join("Start Menu").join("Programs").join("Lumen.lnk")
}

/// Runs a command without flashing a console window.
fn quiet(cmd: &str, args: &[&str]) {
    let _ = Command::new(cmd).args(args).creation_flags(CREATE_NO_WINDOW).status();
}

/// Asks Lumen to close so it can put the taskbar back, then makes sure it is gone.
fn stop_lumen() {
    let class = HSTRING::from(LUMEN_CLASS);
    for _ in 0..CLOSE_POLLS {
        let Ok(app) = (unsafe { FindWindowW(&class, None) }) else { break };
        // A failed post means the window went away between the two calls.
        let _ = unsafe { PostMessageW(app, WM_CLOSE, WPARAM(0), LPARAM(0)) };
        std::thread::sleep(std::time::Duration::from_millis(CLOSE_POLL_MS));
    }
    quiet("taskkill", &["/F", "/IM", "lumen.exe"]);
    std::thread::sleep(std::time::Duration::from_millis(600));
}

/// Copies the files and registers Lumen, then starts it. `autostart` of `None` leaves the
/// "start with Windows" setting alone. `step` is told which of `ui::STEPS` is starting.
fn do_install(autostart: Option<bool>, step: &dyn Fn(usize)) -> Result<(), String> {
    init_com();
    let dir = install_dir();
    let exe = dir.join("lumen.exe");
    step(0);
    stop_lumen();
    step(1);
    write_files(&dir)?;
    step(2);
    register(&dir)?;
    make_shortcut(&exe, &start_menu_link())?;
    match autostart {
        Some(true) => set_autostart(&exe)?,
        Some(false) => remove_autostart()?,
        None => {}
    }
    step(3);
    Command::new(&exe).current_dir(&dir).spawn().map_err(|e| format!("Installed, but Lumen didn't start: {e}"))?;
    Ok(())
}

/// Opens the settings window of the freshly installed Lumen.
fn open_settings() {
    if let Err(e) = Command::new(install_dir().join("lumen.exe")).arg("--settings").current_dir(install_dir()).spawn() {
        message(&format!("Couldn't open Lumen:\n\n{e}"), MB_OK | MB_ICONERROR);
    }
}

fn installed_version() -> Option<String> {
    let mut buffer = [0u16; 32];
    let mut size = std::mem::size_of_val(&buffer) as u32;
    let read = unsafe { RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(UNINSTALL_KEY), w!("DisplayVersion"), RRF_RT_REG_SZ, None, Some(buffer.as_mut_ptr().cast()), Some(&mut size)) };
    read.is_ok().then(|| String::from_utf16_lossy(&buffer).trim_end_matches('\0').to_string())
}

fn autostart_enabled() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(RUN_KEY), w!("Lumen"), RRF_RT_REG_SZ, None, None, None).is_ok() }
}

fn remove_autostart() -> Result<(), String> {
    if !autostart_enabled() {
        return Ok(());
    }
    let r = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(RUN_KEY), w!("Lumen")) };
    r.ok().map_err(|e| format!("Couldn't turn off start with Windows: {e}"))
}

fn write_files(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    fs::write(dir.join("lumen.exe"), LUMEN_EXE).map_err(|e| format!("lumen.exe: {e}"))?;
    fs::write(dir.join("lumen_tap.dll"), LUMEN_TAP).map_err(|e| format!("lumen_tap.dll: {e}"))?;
    // The uninstaller is this same program under another name.
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let _ = fs::copy(&me, dir.join("uninstall.exe"));
    Ok(())
}

fn set_reg(key: HKEY, name: &str, value: &str) {
    let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
    unsafe {
        let _ = RegSetValueExW(key, &HSTRING::from(name), 0, REG_SZ, Some(bytes));
    }
}

fn set_reg_dword(key: HKEY, name: &str, value: u32) {
    unsafe {
        let _ = RegSetValueExW(key, &HSTRING::from(name), 0, REG_DWORD, Some(&value.to_le_bytes()));
    }
}

/// The entry that shows up in Settings > Apps > Installed apps.
fn register(dir: &Path) -> Result<(), String> {
    unsafe {
        let mut key = HKEY::default();
        let r = RegCreateKeyExW(HKEY_CURRENT_USER, &HSTRING::from(UNINSTALL_KEY), 0, None, REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, None, &mut key, None);
        if r.is_err() {
            return Err(format!("registry: {r:?}"));
        }
        let uninstall = dir.join("uninstall.exe");
        set_reg(key, "DisplayName", "Lumen");
        set_reg(key, "DisplayVersion", VERSION);
        set_reg(key, "Publisher", "Lumen");
        set_reg(key, "InstallLocation", &dir.display().to_string());
        set_reg(key, "DisplayIcon", &dir.join("lumen.exe").display().to_string());
        set_reg(key, "UninstallString", &format!("\"{}\"", uninstall.display()));
        set_reg(key, "QuietUninstallString", &format!("\"{}\" /S", uninstall.display()));
        set_reg_dword(key, "NoModify", 1);
        set_reg_dword(key, "NoRepair", 1);
        let _ = RegCloseKey(key);
    }
    Ok(())
}

fn set_autostart(exe: &Path) -> Result<(), String> {
    unsafe {
        let mut key = HKEY::default();
        let opened = RegCreateKeyExW(HKEY_CURRENT_USER, &HSTRING::from(RUN_KEY), 0, None, REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, None, &mut key, None);
        opened.ok().map_err(|e| format!("Couldn't turn on start with Windows: {e}"))?;
        set_reg(key, "Lumen", &format!("\"{}\"", exe.display()));
        let _ = RegCloseKey(key);
    }
    Ok(())
}

fn make_shortcut(target: &Path, link: &Path) -> Result<(), String> {
    let fail = |e: windows::core::Error| format!("Start menu shortcut: {e}");
    unsafe {
        let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(fail)?;
        l.SetPath(&HSTRING::from(target.as_os_str())).map_err(fail)?;
        if let Some(dir) = target.parent() {
            l.SetWorkingDirectory(&HSTRING::from(dir.as_os_str())).map_err(fail)?;
        }
        l.SetArguments(w!("--settings")).map_err(fail)?;
        l.SetIconLocation(&HSTRING::from(target.as_os_str()), 0).map_err(fail)?;
        l.SetDescription(w!("Lumen: desktop clock, launcher and clear taskbar")).map_err(fail)?;
        let file: IPersistFile = l.cast().map_err(fail)?;
        if let Some(parent) = link.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        file.Save(&HSTRING::from(link.as_os_str()), true).map_err(fail)
    }
}

fn uninstall(silent: bool) {
    if !silent {
        let ask = "Remove Lumen from this PC?\n\nYour taskbar goes back to normal and Lumen stops starting with Windows.";
        if message(ask, MB_YESNO | MB_ICONQUESTION) != IDYES {
            return;
        }
    }
    let dir = install_dir();
    // Lumen puts the taskbar back, turns off autostart and unloads its helper from Explorer.
    let lumen = dir.join("lumen.exe");
    if lumen.exists() {
        let _ = Command::new(&lumen).arg("--uninstall").creation_flags(CREATE_NO_WINDOW).status();
    }
    stop_lumen();

    let _ = fs::remove_file(start_menu_link());
    unsafe {
        let _ = RegDeleteKeyW(HKEY_CURRENT_USER, &HSTRING::from(UNINSTALL_KEY));
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, w!(r"Software\Microsoft\Windows\CurrentVersion\Run"), 0, KEY_SET_VALUE, &mut key).is_ok() {
            let _ = RegDeleteValueW(key, w!("Lumen"));
            let _ = RegCloseKey(key);
        }
    }

    let remove_settings = !silent && message("Also delete your Lumen settings and history?", MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION) == IDYES;
    if remove_settings {
        if let Some(a) = std::env::var_os("APPDATA") {
            let _ = fs::remove_dir_all(PathBuf::from(a).join("Lumen"));
        }
        if let Some(l) = std::env::var_os("LOCALAPPDATA") {
            let _ = fs::remove_dir_all(PathBuf::from(l).join("Lumen"));
        }
    }

    // This program is running from the folder it has to delete, so a helper removes it a moment later.
    let target = dir.display().to_string();
    let _ = Command::new("cmd")
        .args(["/C", &format!("ping -n 3 127.0.0.1 >nul & rmdir /s /q \"{target}\"")])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
    if !silent {
        message("Lumen has been removed.", MB_OK | MB_ICONINFORMATION);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|a| a.to_string()).collect()
    }

    #[test]
    fn picks_the_mode_from_the_arguments() {
        assert_eq!(mode(&args(&["setup"]), "lumensetup"), Mode::Window { auto: false });
        assert_eq!(mode(&args(&["setup", "/update"]), "lumensetup"), Mode::Window { auto: true });
        assert_eq!(mode(&args(&["setup", "/S"]), "lumensetup"), Mode::Silent);
        assert_eq!(mode(&args(&["setup"]), "uninstall"), Mode::Uninstall { silent: false });
        assert_eq!(mode(&args(&["setup", "--uninstall", "--silent"]), "lumensetup"), Mode::Uninstall { silent: true });
    }
}
