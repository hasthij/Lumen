//! "Open at Login" for one app: a value of its own in the per-user Run key.

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::System::Registry::*;

use super::config::DockPin;

const RUN: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");

/// Named after Lumen so an app's own startup entry is never overwritten.
fn value_name(app: &DockPin) -> HSTRING {
    HSTRING::from(format!("Lumen Dock - {}", app.name))
}

/// What Windows runs at login.
fn command_line(target: &str, args: &str) -> String {
    let start = if target.starts_with("shell:") { format!("explorer.exe \"{target}\"") } else { format!("\"{target}\"") };
    if args.is_empty() {
        start
    } else {
        format!("{start} {args}")
    }
}

pub fn enabled(app: &DockPin) -> bool {
    let mut size = 0u32;
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN, &value_name(app), RRF_RT_REG_SZ, None, None, Some(&mut size)).is_ok() }
}

pub fn set(app: &DockPin, on: bool) -> windows::core::Result<()> {
    let name = value_name(app);
    if !on {
        return unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, &name).ok() };
    }
    let value: Vec<u16> = command_line(&app.target, &app.args).encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, RUN, &name, REG_SZ.0, Some(value.as_ptr().cast()), (value.len() * 2) as u32).ok() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_are_quoted_and_store_apps_go_through_explorer() {
        assert_eq!(command_line(r"C:\a b\x.exe", "-n 1"), r#""C:\a b\x.exe" -n 1"#);
        assert_eq!(command_line(r"shell:AppsFolder\Some.App!App", ""), r#"explorer.exe "shell:AppsFolder\Some.App!App""#);
    }
}
