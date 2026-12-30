//! What sort of app an app is, so a new arrangement can put the system's tools away.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    System,
    Internet,
    Office,
    Creative,
    Developer,
    Games,
    Other,
}

/// Matched against whole words of the name, so "Code" is not found in "Unicode".
const NAMES: [(Kind, &[&str]); 6] = [
    (
        Kind::Developer,
        &[
            "visual studio", "code", "terminal", "git", "github", "python", "node js", "docker", "android studio",
            "intellij", "pycharm", "ubuntu", "debian", "wsl", "powershell", "cursor", "postman", "arduino", "native tools", "cross tools",
        ],
    ),
    (
        Kind::Games,
        &[
            "steam", "epic games", "roblox", "minecraft", "riot client", "valorant", "xbox", "game bar", "lunar client",
            "curseforge", "ubisoft connect", "battle net", "gog galaxy", "solitaire",
        ],
    ),
    (
        Kind::Internet,
        &[
            "edge", "chrome", "firefox", "brave", "opera", "discord", "whatsapp", "telegram", "zoom", "teams", "slack",
            "skype", "mail", "vpn", "phone link", "quick assist",
        ],
    ),
    (
        Kind::Office,
        &[
            "word", "excel", "powerpoint", "onenote", "outlook", "publisher", "office", "acrobat", "notion",
            "obsidian", "libreoffice", "sticky notes", "onedrive", "copilot",
        ],
    ),
    (
        Kind::Creative,
        &[
            "photoshop", "illustrator", "premiere", "after effects", "blender", "figma", "obs studio", "davinci",
            "capcut", "clipchamp", "fl studio", "ableton", "reaper", "audacity", "neural dsp", "archetype", "arturia",
            "antares", "auto tune", "vlc", "spotify", "media player", "gimp", "inkscape", "sound recorder",
        ],
    ),
    (
        Kind::System,
        &[
            "control panel", "registry editor", "device manager", "disk management", "services",
            "event viewer", "command prompt", "recovery drive", "memory diagnostic", "windows security",
            "this pc", "remote desktop", "hyper v", "odbc", "iscsi", "defragment", "task scheduler",
            "computer management", "system configuration", "performance monitor", "magnifier", "narrator",
            "on screen keyboard", "snipping tool", "get help", "voice access",
        ],
    ),
];

/// Office apps whose names are everyday words: only the whole name counts.
const OFFICE_NAMES: [&str; 2] = [" access ", " microsoft to do "];

/// Where games are installed, whatever they are called.
const GAME_FOLDERS: [&str; 4] = [r"\steamapps\", r"\riot games\", r"\epic games\", r"\roblox\"];

/// ` a b c `: the words of `text`, so a phrase is found with `contains`.
fn words(text: &str) -> String {
    let lower = text.to_lowercase();
    let parts: Vec<&str> = lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    format!(" {} ", parts.join(" "))
}

/// The sort of app `name` is, `target` being the file behind it.
pub fn kind(name: &str, target: Option<&str>) -> Kind {
    let target = target.map(str::to_lowercase).unwrap_or_default();
    if GAME_FOLDERS.iter().any(|f| target.contains(f)) {
        return Kind::Games;
    }
    let name = words(name);
    if OFFICE_NAMES.contains(&name.as_str()) {
        return Kind::Office;
    }
    if let Some((kind, _)) = NAMES.iter().find(|(_, list)| list.iter().any(|w| name.contains(&format!(" {w} ")))) {
        return *kind;
    }
    if target.get(1..).is_some_and(|t| t.starts_with(r":\windows\")) {
        return Kind::System;
    }
    Kind::Other
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apps_are_sorted_by_name_and_place() {
        assert_eq!(kind("Google Chrome", None), Kind::Internet);
        assert_eq!(kind("Visual Studio Code", None), Kind::Developer);
        assert_eq!(kind("Excel", None), Kind::Office);
        assert_eq!(kind("Archetype Nolly", None), Kind::Creative);
        assert_eq!(kind("Elden Ring", Some(r"D:\SteamLibrary\steamapps\common\ER\eldenring.exe")), Kind::Games);
        assert_eq!(kind("dfrgui", Some(r"C:\Windows\System32\dfrgui.exe")), Kind::System);
        assert_eq!(kind("Anki", Some(r"C:\Program Files\Anki\anki.exe")), Kind::Other);
    }

    #[test]
    fn only_whole_words_count() {
        assert_eq!(kind("Unicode Table", None), Kind::Other);
        assert_eq!(kind("Wordle", None), Kind::Other);
        assert_eq!(kind("Access", None), Kind::Office);
        assert_eq!(kind("Voice access", None), Kind::System);
        assert_eq!(kind("Click to Do", None), Kind::Other);
    }
}
