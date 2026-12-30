//! What is in the Dock, from the settings and the open windows. No Windows calls in here.

use super::config::{downloads_folder, DockConfig, DockPin};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Launchpad,
    Start,
    Search,
    App,
    Separator,
    File,
    /// The built-in Downloads folder.
    Downloads,
    /// A minimized window with its own tile.
    Window,
    Tray,
    Bin,
    Clock,
}

/// An open window and the app it belongs to.
#[derive(Debug, Clone, PartialEq)]
pub struct Win {
    pub hwnd: isize,
    pub title: String,
    pub minimized: bool,
    /// 0 is the most recently used window.
    pub depth: usize,
    pub app: DockPin,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// Stays the same for as long as the item is in the Dock, so it can be followed between updates.
    pub key: String,
    pub kind: Kind,
    pub name: String,
    pub app: DockPin,
    /// Place in `DockConfig::pinned` or `DockConfig::files`.
    pub pin: Option<usize>,
    /// Its open windows, most recently used first.
    pub windows: Vec<Win>,
}

impl Entry {
    fn new(kind: Kind, key: impl Into<String>, name: impl Into<String>) -> Self {
        Self { key: key.into(), kind, name: name.into(), app: DockPin::default(), pin: None, windows: Vec::new() }
    }

    fn app(app: &DockPin, pin: Option<usize>, mut windows: Vec<Win>) -> Self {
        windows.sort_by_key(|w| w.depth);
        Self { app: app.clone(), pin, windows, ..Self::new(Kind::App, format!("app:{}", identity(app)), &app.name) }
    }
}

/// Browser apps installed from a web page share the browser's program; only their id tells them apart.
const WEB_APP_MARK: &str = "_crx_";
/// Every Store app's window belongs to this program.
const STORE_HOST: &str = "applicationframehost.exe";

pub fn identity(app: &DockPin) -> String {
    if app.aumid.is_empty() {
        format!("{}|{}", app.target.to_lowercase(), app.args)
    } else {
        app.aumid.to_lowercase()
    }
}

/// The window's app says it is exactly this one.
fn same_id(a: &DockPin, b: &DockPin) -> bool {
    !a.aumid.is_empty() && a.aumid.eq_ignore_ascii_case(&b.aumid)
}

/// The program's path without the version folder that self-updating apps (Discord, Slack) run
/// from, so `Discord\app-1.0.9\Discord.exe` is the `Discord\Discord.exe` that was pinned.
fn program(exe: &str) -> String {
    let exe = exe.to_lowercase();
    let mut parts: Vec<&str> = exe.split('\\').collect();
    let version = |p: &str| p.strip_prefix("app-").is_some_and(|v| v.starts_with(|c: char| c.is_ascii_digit()));
    if parts.len() > 1 && version(parts[parts.len() - 2]) {
        parts.remove(parts.len() - 2);
    }
    parts.join("\\")
}

/// They run the same program, and neither is a web app or a Store app (which share theirs).
fn same_program(a: &DockPin, b: &DockPin) -> bool {
    let shared = |p: &DockPin| p.aumid.contains(WEB_APP_MARK) || p.args.contains("--app-id") || p.exe.to_lowercase().ends_with(STORE_HOST);
    !a.exe.is_empty() && program(&a.exe) == program(&b.exe) && !shared(a) && !shared(b)
}

/// Two windows that belong under one icon.
fn one_app(a: &DockPin, b: &DockPin) -> bool {
    identity(a) == identity(b) || ((a.aumid.is_empty() || b.aumid.is_empty()) && same_program(a, b))
}

/// Which pin a window belongs to: an exact id beats a shared program.
pub fn pin_of(pins: &[DockPin], app: &DockPin) -> Option<usize> {
    pins.iter().position(|p| same_id(p, app)).or_else(|| pins.iter().position(|p| same_program(p, app)))
}

pub fn file_name(path: &str) -> String {
    std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string())
}

/// The Dock from its first item to its last. `windows` come in the order they were first seen.
pub fn build(cfg: &DockConfig, windows: &[Win], recents: &[DockPin]) -> Vec<Entry> {
    let mut out = Vec::new();
    if cfg.start {
        out.push(Entry::new(Kind::Start, "start", "Start"));
    }
    if cfg.search {
        out.push(Entry::new(Kind::Search, "search", "Search"));
    }

    let mut pinned: Vec<Vec<Win>> = vec![Vec::new(); cfg.pinned.len()];
    let mut loose: Vec<(&DockPin, Vec<Win>)> = Vec::new();
    for w in windows {
        if let Some(i) = pin_of(&cfg.pinned, &w.app) {
            pinned[i].push(w.clone());
        } else if let Some((_, list)) = loose.iter_mut().find(|(a, _)| one_app(a, &w.app)) {
            list.push(w.clone());
        } else {
            loose.push((&w.app, vec![w.clone()]));
        }
    }
    for (i, (pin, list)) in cfg.pinned.iter().zip(pinned).enumerate() {
        // Pinned twice, as a shortcut and as its program; the windows are on the first.
        let twice = cfg.pinned[..i].iter().any(|p| same_id(p, pin) || (same_program(p, pin) && p.args == pin.args));
        if twice {
            continue;
        }
        out.push(Entry::app(pin, Some(i), list));
    }
    if cfg.show_running {
        out.extend(loose.iter().map(|(app, list)| Entry::app(app, None, list.clone())));
    }
    // Its own tile, leftmost until the user drags it elsewhere.
    if cfg.launchpad {
        out.insert(cfg.launchpad_at.min(out.len()), Entry::new(Kind::Launchpad, "launchpad", "Launchpad"));
    }
    if cfg.recents {
        let closed = |r: &&DockPin| pin_of(&cfg.pinned, r).is_none() && !loose.iter().any(|(a, _)| identity(a) == identity(r));
        let shown: Vec<Entry> = recents.iter().filter(closed).take(MAX_RECENTS).map(|r| Entry::app(r, None, Vec::new())).collect();
        if !out.is_empty() && !shown.is_empty() {
            out.push(Entry::new(Kind::Separator, "separator:recent", ""));
        }
        out.extend(shown);
    }

    let mut side: Vec<Entry> = Vec::new();
    for (i, path) in cfg.files.iter().enumerate() {
        let app = DockPin { target: path.clone(), ..Default::default() };
        side.push(Entry { app, pin: Some(i), ..Entry::new(Kind::File, format!("file:{}", path.to_lowercase()), file_name(path)) });
    }
    if cfg.downloads {
        let app = DockPin { target: downloads_folder().unwrap_or_default(), ..Default::default() };
        side.push(Entry { app, ..Entry::new(Kind::Downloads, "downloads", "Downloads") });
    }
    if !cfg.minimize_into_icon {
        for w in windows.iter().filter(|w| w.minimized) {
            side.push(Entry { app: w.app.clone(), windows: vec![w.clone()], ..Entry::new(Kind::Window, format!("window:{}", w.hwnd), &w.title) });
        }
    }
    if cfg.tray {
        side.push(Entry::new(Kind::Tray, "tray", "Tray icons"));
    }
    if cfg.recycle_bin {
        side.push(Entry::new(Kind::Bin, "bin", "Recycle Bin"));
    }
    if cfg.clock {
        side.push(Entry::new(Kind::Clock, "clock", ""));
    }
    if !out.is_empty() && !side.is_empty() {
        out.push(Entry::new(Kind::Separator, "separator", ""));
    }
    out.extend(side);

    // The same app pinned twice would give two items one key.
    let mut seen = std::collections::HashSet::new();
    out.retain(|e| seen.insert(e.key.clone()));
    out
}

pub const MAX_RECENTS: usize = 3;

/// Puts an app that just closed at the front of the recent ones.
pub fn remember(recents: &mut Vec<DockPin>, app: &DockPin) {
    recents.retain(|r| identity(r) != identity(app));
    recents.insert(0, app.clone());
    // A few spare, for when some of them are open or pinned again.
    recents.truncate(MAX_RECENTS * 3);
}

/// Where a dragged app or file lands: `entries` are the items now, `slot` the place it was
/// dropped at. The result is the place in the list of its kind in the settings.
pub fn pin_slot(entries: &[Entry], kind: Kind, dragged: &str, slot: usize) -> usize {
    entries.iter().take(slot).filter(|e| e.key != dragged && e.kind == kind && e.pin.is_some()).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, aumid: &str) -> DockPin {
        DockPin { name: name.into(), target: format!(r"C:\{name}.exe"), exe: format!(r"C:\{name}.exe"), aumid: aumid.into(), ..Default::default() }
    }

    fn win(hwnd: isize, app: DockPin, minimized: bool, depth: usize) -> Win {
        Win { hwnd, title: format!("w{hwnd}"), minimized, depth, app }
    }

    fn cfg(pins: Vec<DockPin>) -> DockConfig {
        DockConfig { pinned: pins, ..Default::default() }
    }

    fn keys(e: &[Entry]) -> Vec<Kind> {
        e.iter().map(|e| e.kind).collect()
    }

    #[test]
    fn one_program_never_has_two_icons() {
        let link = DockPin { aumid: String::new(), ..app("a", "") };
        let store = app("a", "A.Id");
        let pinned = build(&cfg(vec![link.clone(), store.clone()]), &[], &[]);
        let loose = build(&cfg(vec![]), &[win(1, link, false, 0), win(2, store, false, 1)], &[]);
        for entries in [pinned, loose] {
            assert_eq!(entries.iter().filter(|e| e.kind == Kind::App).count(), 1);
        }
    }

    #[test]
    fn built_in_icons_can_each_be_turned_off() {
        let all = build(&cfg(vec![app("a", "")]), &[], &[]);
        assert_eq!(keys(&all), [Kind::Launchpad, Kind::Start, Kind::Search, Kind::App, Kind::Separator, Kind::Downloads, Kind::Tray, Kind::Bin, Kind::Clock]);
        let c = DockConfig { launchpad: false, start: false, tray: false, recycle_bin: false, downloads: false, ..cfg(vec![]) };
        assert_eq!(keys(&build(&c, &[], &[])), [Kind::Search, Kind::Separator, Kind::Clock]);
        let c = DockConfig { launchpad: false, start: false, search: false, clock: false, downloads: false, ..cfg(vec![]) };
        assert_eq!(keys(&build(&c, &[], &[])), [Kind::Tray, Kind::Bin], "no separator with nothing before it");
    }

    #[test]
    fn the_launchpad_tile_is_leftmost_until_moved() {
        let apps = vec![app("a", "")];
        assert_eq!(keys(&build(&cfg(apps.clone()), &[], &[]))[0], Kind::Launchpad);
        let moved = DockConfig { launchpad_at: 3, ..cfg(apps.clone()) };
        assert_eq!(keys(&build(&moved, &[], &[]))[..4], [Kind::Start, Kind::Search, Kind::App, Kind::Launchpad]);
        let past_the_end = DockConfig { launchpad_at: 99, ..cfg(apps) };
        assert_eq!(keys(&build(&past_the_end, &[], &[]))[3], Kind::Launchpad);
    }

    #[test]
    fn a_self_updating_app_runs_on_its_pin() {
        let pin = DockPin { exe: r"C:\Discord\Discord.exe".into(), aumid: "com.squirrel.Discord".into(), ..app("Discord", "") };
        let running = DockPin { exe: r"C:\Discord\app-1.0.9275\Discord.exe".into(), ..app("Discord", "") };
        assert_eq!(pin_of(std::slice::from_ref(&pin), &running), Some(0));
        let other = DockPin { exe: r"C:\Discord\app-data\Discord.exe".into(), ..app("Other", "") };
        assert_eq!(pin_of(&[pin], &other), None);
    }

    #[test]
    fn a_windows_app_shows_as_running_on_its_pin() {
        let e = build(&cfg(vec![app("a", ""), app("b", "")]), &[win(1, app("b", ""), false, 0)], &[]);
        let apps: Vec<_> = e.iter().filter(|e| e.kind == Kind::App).collect();
        assert_eq!(apps.len(), 2);
        assert!(apps[0].windows.is_empty());
        assert_eq!(apps[1].windows[0].hwnd, 1);
    }

    #[test]
    fn a_web_app_is_not_the_browser_it_runs_in() {
        let browser = app("brave", "");
        let page = DockPin { name: "Instagram".into(), ..app("brave", "Brave._crx_abc") };
        assert_eq!(pin_of(std::slice::from_ref(&browser), &page), None);
        assert_eq!(pin_of(&[browser.clone(), page.clone()], &page), Some(1));
        assert_eq!(pin_of(&[page, browser.clone()], &browser), Some(1));
    }

    #[test]
    fn store_apps_sharing_a_host_stay_apart() {
        let host = |id: &str| DockPin { exe: r"C:\Windows\System32\ApplicationFrameHost.exe".into(), ..app("x", id) };
        assert_eq!(pin_of(&[host("Calc!App")], &host("Photos!App")), None);
    }

    #[test]
    fn unpinned_apps_group_their_windows_and_keep_their_place() {
        let w = [win(1, app("x", ""), false, 2), win(2, app("y", ""), false, 0), win(3, app("x", ""), false, 1)];
        let e = build(&cfg(vec![]), &w, &[]);
        let apps: Vec<_> = e.iter().filter(|e| e.kind == Kind::App).collect();
        assert_eq!(apps.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["x", "y"]);
        assert_eq!(apps[0].windows.iter().map(|w| w.hwnd).collect::<Vec<_>>(), [3, 1], "latest used first");
        let hidden = DockConfig { show_running: false, ..cfg(vec![]) };
        assert!(!build(&hidden, &w, &[]).iter().any(|e| e.kind == Kind::App));
    }

    #[test]
    fn pinning_a_running_app_keeps_its_key() {
        let x = app("x", "X.Id");
        let before = build(&cfg(vec![]), &[win(1, x.clone(), false, 0)], &[]);
        let after = build(&cfg(vec![x]), &[], &[]);
        assert_eq!(before[2].key, after[2].key);
    }

    #[test]
    fn minimized_windows_get_tiles_only_when_asked() {
        let w = [win(1, app("x", ""), true, 0), win(2, app("x", ""), false, 1)];
        assert!(!build(&cfg(vec![]), &w, &[]).iter().any(|e| e.kind == Kind::Window));
        let c = DockConfig { minimize_into_icon: false, ..cfg(vec![]) };
        let tiles: Vec<_> = build(&c, &w, &[]).into_iter().filter(|e| e.kind == Kind::Window).collect();
        assert_eq!(tiles.len(), 1);
        assert_eq!(tiles[0].name, "w1");
    }

    #[test]
    fn recents_skip_open_and_pinned_apps() {
        let mut recents = Vec::new();
        for n in ["a", "b", "c", "d", "e", "a"] {
            remember(&mut recents, &app(n, ""));
        }
        let c = DockConfig { recents: true, ..cfg(vec![app("e", "")]) };
        let e = build(&c, &[win(1, app("d", ""), false, 0)], &recents);
        assert_eq!(e.iter().filter(|e| e.kind == Kind::App).map(|e| e.name.as_str()).collect::<Vec<_>>(), ["e", "d", "a", "c", "b"]);
    }

    #[test]
    fn the_same_pin_twice_shows_once() {
        let e = build(&cfg(vec![app("a", ""), app("a", "")]), &[], &[]);
        assert_eq!(e.iter().filter(|e| e.kind == Kind::App).count(), 1);
    }

    #[test]
    fn a_drop_slot_counts_only_the_other_pins() {
        let c = DockConfig { launchpad: false, ..cfg(vec![app("a", ""), app("b", ""), app("c", "")]) };
        let e = build(&c, &[win(1, app("z", ""), false, 0)], &[]);
        // start, search, a, b, c, z, ...
        assert_eq!(pin_slot(&e, e[2].kind, &e[2].key, 5), 2);
        assert_eq!(pin_slot(&e, e[5].kind, &e[5].key, 2), 0);
        assert_eq!(pin_slot(&e, e[5].kind, &e[5].key, 9), 3);
    }
}
