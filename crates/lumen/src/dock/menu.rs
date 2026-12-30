//! The Dock's right-click menus.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_MENU, VK_SHIFT};

use super::fan::{self, Chosen};
use super::items::{Entry, Kind, Win};
use super::panel::{self, At, Submenu};
use super::stage::Stage;
use super::work::Job;
use super::{apps, drop, login, stack, Out};
use crate::launcher::item::{Action, SystemCommand};
use crate::launcher::shell;
use crate::topbar::menus::Line;

const MOST_WINDOWS: usize = 12;
const TITLE_CHARS: usize = 60;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Command {
    Window(isize),
    /// Opens the submenu with what can be set for one app.
    Options,
    ShowWindows,
    Open,
    Keep,
    Remove,
    /// Starts the app with Windows (true), or stops doing so.
    OpenAtLogin(bool),
    ChangeIcon,
    ResetIcon,
    ShowInFolder,
    Quit,
    ForceQuit,
    Hide,
    HideOthers,
    EmptyBin,
    Settings,
    QuitDock,
    QuitLumen,
}

fn item(text: impl Into<String>, command: Command) -> Line<Command> {
    Line::Item { label: text.into(), hint: "".into(), act: Some(command) }
}

fn choice(text: impl Into<String>, checked: bool, command: Command) -> Line<Command> {
    Line::Item { label: text.into(), hint: if checked { "✓" } else { "" }.into(), act: Some(command) }
}

/// The menu of an item, or of the Dock itself where there is none. `more` is the Option key of
/// a Mac: it turns Hide and Quit into their stronger forms.
fn lines(entry: Option<&Entry>, more: bool) -> Vec<Line<Command>> {
    match entry.map(|e| (e.kind, e)) {
        Some((Kind::App | Kind::Window, e)) => app_lines(e, more),
        Some((Kind::File | Kind::Downloads, _)) => vec![item("Open", Command::Open), item("Show in Folder", Command::ShowInFolder), item("Remove from Dock", Command::Remove)],
        Some((Kind::Launchpad, _)) => vec![item("Open", Command::Open), item("Remove from Dock", Command::Remove)],
        Some((Kind::Bin, _)) => vec![item("Open", Command::Open), item("Empty Recycle Bin…", Command::EmptyBin)],
        _ => vec![item("Dock Settings…", Command::Settings), Line::Separator, item("Quit Dock", Command::QuitDock), item("Quit Lumen", Command::QuitLumen)],
    }
}

/// A minimized window carries a diamond, as on a Mac.
fn marked_title(w: &Win) -> String {
    let title = window_title(&w.title);
    if w.minimized {
        format!("◇ {title}")
    } else {
        title
    }
}

fn app_lines(e: &Entry, more: bool) -> Vec<Line<Command>> {
    let mut out: Vec<Line<Command>> = e.windows.iter().take(MOST_WINDOWS).map(|w| choice(marked_title(w), apps::in_front(w.hwnd), Command::Window(w.hwnd))).collect();
    if !out.is_empty() {
        out.push(Line::Separator);
    }
    if e.kind == Kind::App {
        out.push(choice("Keep in Dock", e.pin.is_some(), if e.pin.is_some() { Command::Remove } else { Command::Keep }));
    }
    if e.kind == Kind::App || !e.app.exe.is_empty() {
        out.extend([item("Options  ›", Command::Options), Line::Separator]);
    }
    if e.windows.is_empty() {
        out.push(item("Open", Command::Open));
        return out;
    }
    if e.kind == Kind::App {
        out.push(item("New Window", Command::Open));
    }
    if e.windows.len() > 1 {
        out.push(item("Show All Windows", Command::ShowWindows));
    }
    out.push(if more { item("Hide Others", Command::HideOthers) } else { item("Hide", Command::Hide) });
    out.push(if more { item("Force Quit", Command::ForceQuit) } else { item("Quit", Command::Quit) });
    out
}

fn option_lines(e: &Entry, at_login: bool) -> Vec<Line<Command>> {
    let mut out = Vec::new();
    if e.kind == Kind::App {
        if !e.app.target.is_empty() {
            out.push(choice("Open at Login", at_login, Command::OpenAtLogin(!at_login)));
        }
        out.push(item("Change Icon…", Command::ChangeIcon));
        if !e.app.icon.is_empty() {
            out.push(item("Use Original Icon", Command::ResetIcon));
        }
    }
    if !e.app.exe.is_empty() {
        out.push(item("Show in Folder", Command::ShowInFolder));
    }
    out
}

fn window_title(title: &str) -> String {
    if title.chars().count() <= TITLE_CHARS {
        return title.to_string();
    }
    title.chars().take(TITLE_CHARS - 1).chain(['…']).collect()
}

fn held(key: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY) -> bool {
    (unsafe { GetKeyState(i32::from(key.0)) }) < 0
}

impl Stage {
    pub fn open_menu(&mut self, key: &str) {
        let entry = self.items.iter().find(|i| i.entry.key == key).map(|i| i.entry.clone());
        let lines = lines(entry.as_ref(), held(VK_SHIFT) || held(VK_MENU));
        let submenu = entry.as_ref().filter(|e| matches!(e.kind, Kind::App | Kind::Window)).map(|e| Submenu { line: Command::Options, lines: option_lines(e, login::enabled(&e.app)) });
        // Kept in the log: a right click that shows nothing can be told from one that never arrived.
        crate::info!("dock menu opening for {key:?} with {} lines", lines.len());
        if let Some(c) = self.menu_at(key, lines, submenu) {
            self.run_command(c, entry);
        }
    }

    fn menu_at(&mut self, key: &str, lines: Vec<Line<Command>>, submenu: Option<Submenu<Command>>) -> Option<Command> {
        self.menu_open = true;
        self.peek_close();
        // Takes the name away; nothing is drawn while the menu is open.
        self.frame();
        let at = At { icon: self.place_of(key), edge: self.geo.edge, screen: self.geo.mon, scale: self.geo.scale };
        let picked = panel::show(&at, lines, submenu);
        self.menu_open = false;
        self.wake();
        picked
    }

    /// A click on a kept folder springs out its newest files. False where there is none to show.
    pub fn open_stack(&mut self, key: &str, folder: &str) -> bool {
        // A dead network share would hold the Dock up.
        let path = std::path::Path::new(folder);
        if folder.starts_with(r"\\") || !path.is_dir() {
            return false;
        }
        let files = match stack::newest(path, self.cfg.stack_files as usize) {
            Ok(f) => f,
            Err(e) => {
                crate::warn!("{folder} could not be listed: {e}");
                return false;
            }
        };
        self.menu_open = true;
        self.peek_close();
        self.frame();
        let at = At { icon: self.place_of(key), edge: self.geo.edge, screen: self.geo.mon, scale: self.geo.scale };
        let chosen = fan::show(&at, folder, &files);
        self.menu_open = false;
        self.wake();
        match chosen {
            Some(Chosen::Open(file)) => apps::open(&file.display().to_string(), ""),
            Some(Chosen::ShowInFolder(file)) => {
                shell::run(&Action::ShowInFolder(file.display().to_string()), HWND::default());
            }
            Some(Chosen::Recycle(file)) => drop::recycle(vec![file.display().to_string()]),
            Some(Chosen::OpenFolder) => apps::open(folder, ""),
            None => {}
        }
        true
    }

    fn run_command(&mut self, c: Command, entry: Option<Entry>) {
        match c {
            Command::Settings => return self.shared.send(Out::Settings),
            Command::QuitDock => return self.shared.send(Out::QuitDock),
            Command::QuitLumen => return self.shared.send(Out::QuitLumen),
            _ => {}
        }
        let Some(e) = entry else { return };
        match c {
            Command::Window(h) => self.open_window(h),
            Command::Open if e.kind == Kind::App => self.launch(&e),
            Command::Open if e.kind == Kind::Launchpad => self.toggle_launchpad(),
            Command::Open if e.kind == Kind::Bin => apps::open("shell:RecycleBinFolder", ""),
            Command::Open => apps::open(&e.app.target, ""),
            Command::Keep => {
                self.cfg.pinned.push(e.app);
                self.config_changed();
            }
            Command::ChangeIcon => self.icons.send(Job::PickIcon { app: e.app }),
            Command::ResetIcon => self.set_icon(&e.app, String::new()),
            Command::OpenAtLogin(on) => {
                if let Err(err) = login::set(&e.app, on) {
                    crate::warn!("open at login could not be changed for {}: {err}", e.app.name);
                }
            }
            Command::Remove if e.kind == Kind::Launchpad => {
                self.cfg.launchpad = false;
                self.config_changed();
            }
            Command::Remove if e.kind == Kind::Downloads => {
                self.cfg.downloads = false;
                self.config_changed();
            }
            Command::Remove => {
                if let Some(i) = e.pin {
                    // The settings may have changed while the menu was open.
                    if e.kind == Kind::File && i < self.cfg.files.len() {
                        self.cfg.files.remove(i);
                    } else if e.kind == Kind::App && i < self.cfg.pinned.len() {
                        self.cfg.pinned.remove(i);
                    }
                    self.config_changed();
                }
            }
            Command::ShowInFolder => {
                let path = if matches!(e.kind, Kind::File | Kind::Downloads) { e.app.target } else { e.app.exe };
                shell::run(&Action::ShowInFolder(path), HWND::default());
            }
            Command::ShowWindows => show_windows(&e.windows),
            Command::Hide => e.windows.iter().filter(|w| !apps::is_minimized(w.hwnd)).for_each(|w| apps::minimize(w.hwnd)),
            Command::HideOthers => {
                super::clicks::to_hide(&self.wins, &e, None, true).into_iter().for_each(apps::minimize);
                e.windows.iter().take(1).for_each(|w| self.open_window(w.hwnd));
            }
            Command::Quit => e.windows.iter().for_each(|w| apps::close(w.hwnd)),
            Command::ForceQuit => e.windows.iter().for_each(|w| apps::force_quit(w.hwnd)),
            Command::EmptyBin => empty_bin(),
            _ => {}
        }
    }
}

/// Brings every window of an app up, without effects: one still landing would end on top of
/// the one that was in front.
fn show_windows(windows: &[Win]) {
    let Some(top) = windows.first().map(|w| w.hwnd) else { return };
    windows.iter().filter(|w| apps::is_minimized(w.hwnd)).for_each(|w| apps::restore_quietly(w.hwnd));
    apps::activate(top);
    let shown: Vec<Win> = windows.iter().map(|w| Win { minimized: false, ..w.clone() }).collect();
    super::clicks::raise_followers(&shown, top);
}

/// Windows asks before it deletes anything; the Dock must not stand still meanwhile.
fn empty_bin() {
    let work = || {
        shell::run(&Action::System(SystemCommand::EmptyRecycleBin), HWND::default());
    };
    if let Err(e) = std::thread::Builder::new().name("lumen-dock-bin".into()).spawn(work) {
        crate::warn!("the Recycle Bin could not be emptied: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::super::config::DockPin;
    use super::*;

    fn texts(l: &[Line<Command>]) -> Vec<&str> {
        l.iter().map(|l| match l {
            Line::Item { label, .. } => label.as_str(),
            Line::Separator => "-",
        }).collect()
    }

    fn entry(kind: Kind, pin: Option<usize>, windows: usize) -> Entry {
        let app = DockPin { target: r"C:\a.exe".into(), exe: r"C:\a.exe".into(), ..Default::default() };
        let win = |i: usize| Win { hwnd: -(i as isize) - 1, title: format!("w{i}"), minimized: false, depth: i, app: app.clone() };
        Entry { key: "k".into(), kind, name: "A".into(), app: app.clone(), pin, windows: (0..windows).map(win).collect() }
    }

    #[test]
    fn an_app_offers_what_fits_its_state() {
        assert_eq!(texts(&app_lines(&entry(Kind::App, Some(0), 0), false)), ["Keep in Dock", "Options  ›", "-", "Open"]);
        assert_eq!(texts(&app_lines(&entry(Kind::App, None, 1), false)), ["w0", "-", "Keep in Dock", "Options  ›", "-", "New Window", "Hide", "Quit"]);
        assert_eq!(texts(&app_lines(&entry(Kind::App, None, 2), true))[6..], ["New Window", "Show All Windows", "Hide Others", "Force Quit"]);
        assert!(app_lines(&entry(Kind::App, None, 40), false).len() < MOST_WINDOWS + 10);
        assert_eq!(texts(&option_lines(&entry(Kind::App, Some(0), 1), false)), ["Open at Login", "Change Icon…", "Show in Folder"]);
    }

    #[test]
    fn minimized_windows_are_marked() {
        let mut e = entry(Kind::App, Some(0), 2);
        e.windows[1].minimized = true;
        assert_eq!(&texts(&app_lines(&e, false))[..3], ["w0", "◇ w1", "-"]);
    }

    #[test]
    fn keeping_an_app_is_shown_as_a_tick() {
        assert!(app_lines(&entry(Kind::App, Some(0), 0), false).contains(&choice("Keep in Dock", true, Command::Remove)));
        assert!(app_lines(&entry(Kind::App, None, 0), false).contains(&choice("Keep in Dock", false, Command::Keep)));
    }

    #[test]
    fn the_dock_can_be_quit_from_the_dock_itself_and_its_own_icons() {
        let quits = |l: &[Line<Command>]| l.contains(&item("Quit Dock", Command::QuitDock)) && l.contains(&item("Quit Lumen", Command::QuitLumen));
        assert!(quits(&lines(None, false)));
        for k in [Kind::Start, Kind::Search, Kind::Separator, Kind::Tray, Kind::Clock] {
            assert!(quits(&lines(Some(&entry(k, None, 0)), false)), "{k:?}");
        }
    }
}
