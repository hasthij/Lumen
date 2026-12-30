use super::*;

fn entry(name: &str, folder: &str, icon: &str) -> Entry {
    Entry { name: name.into(), folder: folder.into(), icon: icon.into(), command: "u.exe".into() }
}

fn split(command: &str) -> (String, String) {
    split_command(command).unwrap()
}

fn pair(program: &str, args: &str) -> (String, String) {
    (program.into(), args.into())
}

#[test]
fn command_lines_split_into_program_and_arguments() {
    assert_eq!(split(r#""C:\A B\unins000.exe" /SILENT"#), pair(r"C:\A B\unins000.exe", "/SILENT"));
    assert_eq!(split(r"C:\Program Files\X\Un.exe _?=C:\X"), pair(r"C:\Program Files\X\Un.exe", r"_?=C:\X"));
    assert_eq!(split("MsiExec.exe /I{1234}"), pair("MsiExec.exe", "/X{1234}"));
    assert_eq!(split("winget uninstall x"), pair("winget", "uninstall x"));
    assert_eq!(split_command("  "), None);
    assert_eq!(split_command("\"unclosed"), None);
}

#[test]
fn an_entry_is_found_by_name_with_or_without_a_version() {
    let list = [entry("Anki Extras", "", ""), entry("Anki 24.06", "", ""), entry("7-Zip (x64)", "", "")];
    assert_eq!(entry_for("Anki", None, &list), Some(&list[1]));
    assert_eq!(entry_for("7-Zip", None, &list), Some(&list[2]));
    assert_eq!(entry_for("Ank", None, &list), None);
}

#[test]
fn an_entry_is_found_by_the_file_it_installed() {
    let list = [
        entry("Reaper DAW", r"C:\Program Files\REAPER", ""),
        entry("Antares Auto-Tune Central", "", r#""C:\Antares\Central.exe",0"#),
    ];
    assert_eq!(entry_for("REAPER (x64)", Some(r"C:\Program Files\REAPER\reaper.exe"), &list), Some(&list[0]));
    assert_eq!(entry_for("Antares Central", Some(r"C:\Antares\Central.exe"), &list), Some(&list[1]));
}

#[test]
fn a_shared_host_or_a_shallow_folder_is_never_matched() {
    let list = [
        entry("Windows Subsystem for Linux", r"C:\Program Files\WSL", ""),
        entry("Firefox Helper", r"C:\Program Files", ""),
    ];
    assert_eq!(entry_for("Firefox (Ubuntu)", Some(r"C:\Program Files\WSL\wslg.exe"), &list), None);
}

#[test]
fn only_store_apps_have_a_package_family() {
    assert_eq!(family(r"shell:AppsFolder\Spotify_abc123!App"), Some("Spotify_abc123"));
    assert_eq!(family(r"shell:AppsFolder\{guid}\tool.exe"), None);
    assert_eq!(family(r"C:\x\Tool.lnk"), None);
}

#[test]
fn a_folder_holds_only_what_is_inside_it() {
    assert!(under(r"C:\Windows\System32\cmd.exe", r"C:\WINDOWS"));
    assert!(!under(r"C:\WindowsApps\x.exe", r"C:\Windows"));
}
