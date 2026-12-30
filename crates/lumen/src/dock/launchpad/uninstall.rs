//! Removing an app from the computer: a Store app through Windows' package manager, any other
//! through the uninstaller it registered. Nothing is removed without a yes.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use windows::core::{w, HSTRING, PCWSTR};
use windows::ApplicationModel::PackageSignatureKind;
use windows::Management::Deployment::PackageManager;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ,
    RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_TOPMOST,
    MB_YESNO, MESSAGEBOX_STYLE, SW_SHOWNORMAL,
};

use crate::launcher::apps::{App, Index};
use crate::launcher::shell::APPS_FOLDER;

const UNINSTALL_PAGE: &str = "ms-settings:appsfeatures";
const UNINSTALL_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
const UNINSTALL_KEY_32: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall";
/// `ShellExecuteW` returns more than this when it started the program.
const SHELL_OK: isize = 32;
/// A registered folder this shallow (`C:\Program Files`) says nothing about one app.
const MIN_FOLDER_PARTS: usize = 3;
/// Words too common to tell two programs apart.
const VENDOR_WORDS: [&str; 6] = ["microsoft", "windows", "the", "for", "app", "google"];

/// One program in Windows' list of what can be uninstalled.
#[derive(Clone, Default, PartialEq, Debug)]
struct Entry {
    name: String,
    folder: String,
    icon: String,
    command: String,
}

/// Asks, then removes `app`. On its own thread: the questions block, and Windows' answers can
/// take a while.
pub fn start(app: App, index: Arc<Index>) {
    let spawned = std::thread::Builder::new().name("lumen-uninstall".into()).spawn(move || {
        unsafe {
            // ShellExecute asks for it; a thread that already has it is fine.
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        if let Err(e) = run(&app) {
            crate::warn!("{} could not be uninstalled: {e}", app.name);
            say(&format!("{} could not be uninstalled.\n\n{e}", app.name), MB_OK | MB_ICONWARNING);
        }
        index.refresh_if_older(Duration::ZERO);
    });
    if let Err(e) = spawned {
        crate::warn!("could not start the uninstall thread: {e}");
    }
}

fn say(text: &str, style: MESSAGEBOX_STYLE) -> bool {
    let style = style | MB_TOPMOST | MB_SETFOREGROUND;
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("Lumen"), style) == IDYES }
}

fn ask(text: &str) -> bool {
    say(text, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2)
}

fn part_of_windows(name: &str) {
    say(&format!("{name} is part of Windows and can't be uninstalled."), MB_OK | MB_ICONINFORMATION);
}

fn run(app: &App) -> windows::core::Result<()> {
    if app.packaged {
        return remove_package(app);
    }
    let windir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    if app.path.as_deref().is_some_and(|p| under(p, &windir)) {
        part_of_windows(&app.name);
        return Ok(());
    }
    let entries = entries();
    let found = entry_for(&app.name, app.path.as_deref(), &entries)
        .and_then(|e| Some((e, split_command(&e.command)?)));
    let Some((entry, (program, args))) = found else {
        let question = format!("{} has no uninstaller that Lumen can find.\n\nOpen Installed apps in Settings?", app.name);
        if ask(&question) {
            shell_open(UNINSTALL_PAGE, "")?;
        }
        return Ok(());
    };
    if ask(&format!("Uninstall {}?\n\nThis runs the uninstaller of \"{}\".", app.name, entry.name)) {
        shell_open(&program, &args)?;
    }
    Ok(())
}

/// The package family of a Store app's launch target.
fn family(launch: &str) -> Option<&str> {
    let (family, _) = launch.strip_prefix(APPS_FOLDER)?.split_once('!')?;
    family.contains('_').then_some(family)
}

fn remove_package(app: &App) -> windows::core::Result<()> {
    let Some(family) = family(&app.launch) else {
        part_of_windows(&app.name);
        return Ok(());
    };
    let manager = PackageManager::new()?;
    let mut names = Vec::new();
    for package in manager.FindPackagesByUserSecurityIdPackageFamilyName(&HSTRING::new(), &HSTRING::from(family))? {
        if package.SignatureKind()? == PackageSignatureKind::System {
            part_of_windows(&app.name);
            return Ok(());
        }
        names.push(package.Id()?.FullName()?);
    }
    if names.is_empty() {
        say(&format!("{} is not installed any more.", app.name), MB_OK | MB_ICONINFORMATION);
        return Ok(());
    }
    if !ask(&format!("Uninstall {}?\n\nThe app and its data are removed for your account.", app.name)) {
        return Ok(());
    }
    for name in names {
        let result = manager.RemovePackageAsync(&name)?.get()?;
        result.ExtendedErrorCode()?.ok()?;
    }
    Ok(())
}

fn shell_open(program: &str, args: &str) -> windows::core::Result<()> {
    let result = unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(program), &HSTRING::from(args), PCWSTR::null(), SW_SHOWNORMAL)
    };
    if result.0 as isize > SHELL_OK {
        Ok(())
    } else {
        Err(windows::core::Error::from_win32())
    }
}

fn under(path: &str, folder: &str) -> bool {
    let folder = format!("{}\\", folder.trim_matches('"').trim_end_matches('\\').to_lowercase());
    path.to_lowercase().starts_with(&folder)
}

fn telling_words(name: &str) -> Vec<String> {
    name.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() > 2 && !VENDOR_WORDS.contains(w))
        .map(str::to_string)
        .collect()
}

/// Whether `full` is `name`, or `name` followed by a version or an architecture.
fn same_name(full: &str, name: &str) -> bool {
    let (full, name) = (full.to_lowercase(), name.to_lowercase());
    let Some(rest) = full.strip_prefix(&name) else { return false };
    let rest = rest.trim_start();
    rest.is_empty()
        || (full[name.len()..].starts_with(' ')
            && rest.trim_start_matches(['(', 'v']).starts_with(|c: char| c.is_ascii_digit())
            || rest.starts_with("(x")
            || rest.starts_with("(64")
            || rest.starts_with("(32"))
}

/// The entry that uninstalls the app. A match by folder or file also needs a word of the name in
/// common, so that an app run by another program (a Linux app under WSL) never removes that one.
fn entry_for<'a>(name: &str, path: Option<&str>, entries: &'a [Entry]) -> Option<&'a Entry> {
    if let Some(entry) = entries.iter().find(|e| same_name(&e.name, name)) {
        return Some(entry);
    }
    let path = path?;
    let words = telling_words(name);
    let related = |e: &&Entry| telling_words(&e.name).iter().any(|w| words.contains(w));
    let icon_is_app = |e: &&Entry| {
        let icon = e.icon.rsplit_once(',').map_or(e.icon.as_str(), |(file, _)| file);
        icon.trim_matches('"').eq_ignore_ascii_case(path)
    };
    if let Some(entry) = entries.iter().filter(related).find(icon_is_app) {
        return Some(entry);
    }
    entries
        .iter()
        .filter(related)
        .filter(|e| e.folder.trim_matches('"').split('\\').filter(|p| !p.is_empty()).count() >= MIN_FOLDER_PARTS)
        .filter(|e| under(path, &e.folder))
        .max_by_key(|e| e.folder.len())
}

/// A registered command line as the program and what it is given.
fn split_command(command: &str) -> Option<(String, String)> {
    let command = command.trim();
    let (program, args) = if let Some(quoted) = command.strip_prefix('"') {
        quoted.split_once('"')?
    } else {
        // Unquoted paths with spaces are common: the program ends at its extension.
        let lower = command.to_ascii_lowercase();
        let end = lower
            .match_indices(".exe")
            .map(|(at, ext)| at + ext.len())
            .find(|&end| matches!(lower.as_bytes().get(end), None | Some(b' ')));
        match end {
            Some(end) => command.split_at(end),
            None => command.split_once(' ').unwrap_or((command, "")),
        }
    };
    if program.is_empty() {
        return None;
    }
    let mut args = args.trim().to_string();
    // Windows Installer registers "repair or change" (/I); /X is the removal.
    if program.to_ascii_lowercase().ends_with("msiexec.exe") && args.get(..2).is_some_and(|a| a.eq_ignore_ascii_case("/i")) {
        args.replace_range(..2, "/X");
    }
    Some((program.to_string(), args))
}

struct Key(HKEY);

impl Key {
    fn open(parent: HKEY, path: &str) -> Option<Self> {
        let mut key = HKEY::default();
        unsafe { RegOpenKeyExW(parent, &HSTRING::from(path), 0, KEY_READ, &mut key) }.is_ok().then_some(Self(key))
    }

    fn children(&self) -> Vec<String> {
        let mut names = Vec::new();
        // The longest name a key may have, and its end.
        let mut buf = [0u16; 256];
        for index in 0.. {
            let mut len = buf.len() as u32;
            let name = windows::core::PWSTR(buf.as_mut_ptr());
            if unsafe { RegEnumKeyExW(self.0, index, name, &mut len, None, windows::core::PWSTR::null(), None, None) }.is_err() {
                break;
            }
            names.push(String::from_utf16_lossy(&buf[..len as usize]));
        }
        names
    }

    fn text(&self, value: &str) -> Option<String> {
        let value = HSTRING::from(value);
        let mut bytes = 0u32;
        unsafe { RegGetValueW(self.0, None, &value, RRF_RT_REG_SZ, None, None, Some(&mut bytes)) }.ok().ok()?;
        let mut buf = vec![0u16; bytes as usize / 2 + 1];
        let mut bytes = (buf.len() * 2) as u32;
        unsafe { RegGetValueW(self.0, None, &value, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut bytes)) }
            .ok()
            .ok()?;
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }

    fn number(&self, value: &str) -> Option<u32> {
        let mut number = 0u32;
        let mut bytes = 4u32;
        let out = (&mut number as *mut u32).cast();
        unsafe { RegGetValueW(self.0, None, &HSTRING::from(value), RRF_RT_REG_DWORD, None, Some(out), Some(&mut bytes)) }
            .is_ok()
            .then_some(number)
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

/// What Settings lists as installed: hidden parts of other programs are left out.
fn entries() -> Vec<Entry> {
    let roots = [(HKEY_CURRENT_USER, UNINSTALL_KEY), (HKEY_LOCAL_MACHINE, UNINSTALL_KEY), (HKEY_LOCAL_MACHINE, UNINSTALL_KEY_32)];
    let mut out = Vec::new();
    for (hive, path) in roots {
        let Some(list) = Key::open(hive, path) else { continue };
        for child in list.children() {
            let Some(key) = Key::open(list.0, &child) else { continue };
            if key.number("SystemComponent") == Some(1) {
                continue;
            }
            let (Some(name), Some(command)) = (key.text("DisplayName"), key.text("UninstallString")) else { continue };
            let folder = key.text("InstallLocation").filter(|f| Path::new(f).is_absolute() || f.starts_with('"'));
            out.push(Entry { name, folder: folder.unwrap_or_default(), icon: key.text("DisplayIcon").unwrap_or_default(), command });
        }
    }
    out
}

#[cfg(test)]
#[path = "uninstall_tests.rs"]
mod tests;
