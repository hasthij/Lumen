//! What each of the top bar's menus offers. Pure, so it can be tested without a window.

use std::borrow::Cow;

use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_0, VK_A, VK_C, VK_CONTROL, VK_DELETE, VK_F, VK_F1, VK_F11, VK_F5, VK_H, VK_HOME, VK_LEFT, VK_LWIN, VK_N, VK_O, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_P, VK_RIGHT, VK_S, VK_SHIFT, VK_T, VK_TAB, VK_V, VK_W, VK_X, VK_Y, VK_Z};


use super::Out;
use crate::launcher::item::SystemCommand;

/// Which menu is meant.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Menu {
    /// Under the logo at the far left, like the Apple menu.
    Logo,
    /// Under the app's name.
    App,
    File,
    Edit,
    View,
    Window,
    Help,
    /// A menu of the app's own, by its place in the app's menu bar.
    Native(u8),
    /// The bar's own right-click menu.
    Bar,
}

/// What choosing a line does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Act {
    /// Keys pressed together, for the window in front.
    Keys(&'static [VIRTUAL_KEY]),
    /// A `WM_SYSCOMMAND` for the window in front.
    Minimize,
    Zoom,
    Close,
    /// Closes every window of the app in front.
    QuitApp,
    /// Brings the window with this handle to the front.
    Activate(isize),
    MinimizeAll,
    ShowAll,
    /// Opens a program or settings page.
    Open(&'static str),
    Power(SystemCommand),
    App(Out),
    /// A command from the app's own menu.
    Command(u32),
    /// Opens a submenu of the app's menu: its handle and place in the menu holding it.
    Submenu(isize, u8),
    /// Back to the app menu under the title at this place.
    Title(u8),
}

#[derive(Clone, PartialEq, Debug)]
pub enum Line<A = Act> {
    /// `act` is `None` for a line that cannot be used right now.
    Item { label: String, hint: Cow<'static, str>, act: Option<A> },
    Separator,
}

/// What the menus need to know about the moment they open.
#[derive(Clone, Debug, Default)]
pub struct Context {
    /// Name of the app in front.
    pub app: String,
    /// False on the desktop, where there is no window to act on.
    pub window: bool,
    pub zoomed: bool,
    /// True while the Dock is on and has Launchpad.
    pub launchpad: bool,
    /// The signed-in user's name.
    pub user: String,
    /// The open windows, front to back.
    pub windows: Vec<OpenWindow>,
}

#[derive(Clone, Debug, Default)]
pub struct OpenWindow {
    pub id: isize,
    pub title: String,
    /// The one the app name stands for.
    pub front: bool,
}

/// Longer titles would make the menu as wide as the screen.
const TITLE_CHARS: usize = 50;
const MOST_WINDOWS: usize = 15;

fn window_list(ctx: &Context) -> Vec<Line> {
    let lines = ctx.windows.iter().take(MOST_WINDOWS).map(|w| {
        let label = match w.title.char_indices().nth(TITLE_CHARS) {
            Some((end, _)) => format!("{}…", &w.title[..end]),
            None => w.title.clone(),
        };
        item(label, if w.front { "✓" } else { "" }, Act::Activate(w.id))
    });
    std::iter::once(Line::Separator).filter(|_| !ctx.windows.is_empty()).chain(lines).collect()
}

fn item(label: impl Into<String>, hint: &'static str, act: Act) -> Line {
    Line::Item { label: label.into(), hint: hint.into(), act: Some(act) }
}

fn keys(label: &str, hint: &'static str, keys: &'static [VIRTUAL_KEY]) -> Line {
    item(label, hint, Act::Keys(keys))
}

/// A line about the window in front; greyed out when there is none.
fn window_item(ctx: &Context, label: impl Into<String>, hint: &'static str, act: Act) -> Line {
    Line::Item { label: label.into(), hint: hint.into(), act: ctx.window.then_some(act) }
}

pub fn lines(menu: Menu, ctx: &Context) -> Vec<Line> {
    use Line::Separator;
    match menu {
        Menu::Logo => {
            let log_out = if ctx.user.is_empty() { "Log Out…".to_string() } else { format!("Log Out {}…", ctx.user) };
            let mut lines = vec![
                item("About This PC", "", Act::Open("ms-settings:about")),
                Separator,
                item("System Settings…", "", Act::Open("ms-settings:")),
                item("Microsoft Store…", "", Act::Open("ms-windows-store:")),
                item("Top Bar Settings…", "", Act::App(Out::Settings)),
                Separator,
                keys("Start Menu", "Win", &[VK_LWIN]),
                item("Recent Items", "", Act::Open("shell:recent")),
                item("Task Manager", "Ctrl+Shift+Esc", Act::Open("taskmgr.exe")),
                Separator,
                item("Sleep", "", Act::Power(SystemCommand::Sleep)),
                item("Restart…", "", Act::Power(SystemCommand::Restart)),
                item("Shut Down…", "", Act::Power(SystemCommand::Shutdown)),
                Separator,
                item("Lock Screen", "Win+L", Act::Power(SystemCommand::Lock)),
                item(log_out, "", Act::Power(SystemCommand::SignOut)),
            ];
            if ctx.launchpad {
                // Beside the Start Menu, the other way to every app.
                let start = lines.iter().position(|l| matches!(l, Line::Item { label, .. } if label == "Start Menu"));
                lines.insert(start.map_or(lines.len(), |i| i + 1), item("Launchpad", "", Act::App(Out::Launchpad)));
            }
            lines
        }
        Menu::App => vec![
            window_item(ctx, format!("Hide {}", ctx.app), "", Act::Minimize),
            keys("Hide Others", "Win+Home", &[VK_LWIN, VK_HOME]),
            item("Show All", "", Act::ShowAll),
            Separator,
            window_item(ctx, format!("Quit {}", ctx.app), "", Act::QuitApp),
        ],
        Menu::File => vec![
            keys("New", "Ctrl+N", &[VK_CONTROL, VK_N]),
            keys("New Window", "Ctrl+Shift+N", &[VK_CONTROL, VK_SHIFT, VK_N]),
            keys("New Tab", "Ctrl+T", &[VK_CONTROL, VK_T]),
            keys("Open…", "Ctrl+O", &[VK_CONTROL, VK_O]),
            Separator,
            keys("Save", "Ctrl+S", &[VK_CONTROL, VK_S]),
            keys("Save As…", "Ctrl+Shift+S", &[VK_CONTROL, VK_SHIFT, VK_S]),
            keys("Print…", "Ctrl+P", &[VK_CONTROL, VK_P]),
            Separator,
            keys("Close Tab", "Ctrl+W", &[VK_CONTROL, VK_W]),
            window_item(ctx, "Close Window", "Alt+F4", Act::Close),
        ],
        Menu::Edit => vec![
            keys("Undo", "Ctrl+Z", &[VK_CONTROL, VK_Z]),
            keys("Redo", "Ctrl+Y", &[VK_CONTROL, VK_Y]),
            Separator,
            keys("Cut", "Ctrl+X", &[VK_CONTROL, VK_X]),
            keys("Copy", "Ctrl+C", &[VK_CONTROL, VK_C]),
            keys("Paste", "Ctrl+V", &[VK_CONTROL, VK_V]),
            keys("Paste and Match Style", "Ctrl+Shift+V", &[VK_CONTROL, VK_SHIFT, VK_V]),
            keys("Delete", "Del", &[VK_DELETE]),
            keys("Select All", "Ctrl+A", &[VK_CONTROL, VK_A]),
            Separator,
            keys("Find…", "Ctrl+F", &[VK_CONTROL, VK_F]),
            Separator,
            keys("Start Dictation", "Win+H", &[VK_LWIN, VK_H]),
            keys("Emoji & Symbols", "Win+.", &[VK_LWIN, VK_OEM_PERIOD]),
        ],
        Menu::View => vec![
            keys("Zoom In", "Ctrl++", &[VK_CONTROL, VK_OEM_PLUS]),
            keys("Zoom Out", "Ctrl+−", &[VK_CONTROL, VK_OEM_MINUS]),
            keys("Actual Size", "Ctrl+0", &[VK_CONTROL, VK_0]),
            Separator,
            keys("Reload", "F5", &[VK_F5]),
            keys("Enter Full Screen", "F11", &[VK_F11]),
        ],
        Menu::Window => [vec![
            window_item(ctx, "Minimize", "", Act::Minimize),
            item("Minimize All", "", Act::MinimizeAll),
            window_item(ctx, if ctx.zoomed { "Restore" } else { "Zoom" }, "", Act::Zoom),
            Separator,
            keys("Move Window to Left Side", "Win+←", &[VK_LWIN, VK_LEFT]),
            keys("Move Window to Right Side", "Win+→", &[VK_LWIN, VK_RIGHT]),
            Separator,
            window_item(ctx, "Close", "Alt+F4", Act::Close),
            Separator,
            item("Show All", "", Act::ShowAll),
            Separator,
            keys("Show Next Tab", "Ctrl+Tab", &[VK_CONTROL, VK_TAB]),
            keys("Show Previous Tab", "Ctrl+Shift+Tab", &[VK_CONTROL, VK_SHIFT, VK_TAB]),
        ], window_list(ctx)].concat(),
        Menu::Help => vec![
            item(format!("{} Help", ctx.app), "F1", Act::Keys(&[VK_F1])),
            item("Windows Help", "", Act::Open("ms-contact-support:")),
        ],
        // Read from the app itself; see `appmenu`.
        Menu::Native(_) => Vec::new(),
        Menu::Bar => {
            vec![
                item("Top Bar Settings…", "", Act::App(Out::Settings)),
                item("Turn Off Top Bar", "", Act::App(Out::QuitBar)),
                Separator,
                item("Quit Lumen", "", Act::App(Out::QuitLumen)),
            ]
        }
    }
}

/// The question to ask before doing `cmd`, for the ones that lose unsaved work.
pub fn confirmation(cmd: SystemCommand) -> Option<&'static str> {
    match cmd {
        SystemCommand::Restart => Some("Restart the computer now? Unsaved work in open apps is lost."),
        SystemCommand::Shutdown => Some("Shut down the computer now? Unsaved work in open apps is lost."),
        SystemCommand::SignOut => Some("Log out now? All your apps will be closed."),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Menu; 8] = [Menu::Logo, Menu::App, Menu::File, Menu::Edit, Menu::View, Menu::Window, Menu::Help, Menu::Bar];

    #[test]
    fn the_logo_menu_offers_launchpad_only_when_it_is_available() {
        assert!(!lines(Menu::Logo, &desktop()).iter().any(|l| matches!(l, Line::Item { label, .. } if label == "Launchpad")));
        let ctx = Context { launchpad: true, ..desktop() };
        assert_eq!(act(Menu::Logo, &ctx, "Launchpad"), Some(Act::App(Out::Launchpad)));
    }

    fn desktop() -> Context {
        Context { app: "Desktop".into(), ..Context::default() }
    }

    fn act(menu: Menu, ctx: &Context, wanted: &str) -> Option<Act> {
        lines(menu, ctx)
            .into_iter()
            .find_map(|l| match l {
                Line::Item { label, act, .. } if label == wanted => Some(act),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no line {wanted} in {menu:?}"))
    }

    #[test]
    fn no_menu_starts_or_ends_with_a_separator_or_doubles_one() {
        for menu in ALL {
            let lines = lines(menu, &desktop());
            assert!(!matches!(lines.first(), Some(Line::Separator) | None), "{menu:?}");
            assert!(!matches!(lines.last(), Some(Line::Separator)), "{menu:?}");
            assert!(!lines.windows(2).any(|p| p == [Line::Separator, Line::Separator]), "{menu:?}");
        }
    }

    #[test]
    fn the_logo_menu_has_the_power_commands() {
        let ctx = Context { user: "Sam".into(), ..desktop() };
        for (label, cmd) in [("Sleep", SystemCommand::Sleep), ("Restart…", SystemCommand::Restart), ("Shut Down…", SystemCommand::Shutdown), ("Lock Screen", SystemCommand::Lock), ("Log Out Sam…", SystemCommand::SignOut)] {
            assert_eq!(act(Menu::Logo, &ctx, label), Some(Act::Power(cmd)));
        }
    }

    #[test]
    fn only_what_loses_work_asks_first() {
        for cmd in [SystemCommand::Restart, SystemCommand::Shutdown, SystemCommand::SignOut] {
            assert!(confirmation(cmd).is_some(), "{cmd:?}");
        }
        assert_eq!((confirmation(SystemCommand::Sleep), confirmation(SystemCommand::Lock)), (None, None));
    }

    #[test]
    fn window_lines_are_greyed_out_on_the_desktop() {
        assert_eq!(act(Menu::Window, &desktop(), "Minimize"), None);
        assert_eq!(act(Menu::App, &desktop(), "Quit Desktop"), None);
        let ctx = Context { window: true, zoomed: true, app: "Editor".into(), ..Context::default() };
        assert_eq!(act(Menu::Window, &ctx, "Restore"), Some(Act::Zoom));
        assert_eq!(act(Menu::App, &ctx, "Quit Editor"), Some(Act::QuitApp));
    }

    #[test]
    fn the_window_menu_lists_the_open_windows() {
        let open = |id, title: &str, front| OpenWindow { id, title: title.into(), front };
        let ctx = Context { windows: vec![open(1, "Notes", true), open(2, &"é".repeat(80), false)], ..desktop() };
        assert_eq!(act(Menu::Window, &ctx, "Notes"), Some(Act::Activate(1)));
        let long = format!("{}…", "é".repeat(TITLE_CHARS));
        assert_eq!(act(Menu::Window, &ctx, &long), Some(Act::Activate(2)));
    }

    #[test]
    fn edit_lines_press_the_usual_shortcuts() {
        assert_eq!(act(Menu::Edit, &desktop(), "Copy"), Some(Act::Keys(&[VK_CONTROL, VK_C])));
        assert_eq!(act(Menu::File, &desktop(), "Save As…"), Some(Act::Keys(&[VK_CONTROL, VK_SHIFT, VK_S])));
        assert_eq!(act(Menu::Logo, &desktop(), "Lock Screen"), Some(Act::Power(SystemCommand::Lock)));
    }

    #[test]
    fn the_logo_menu_opens_task_manager() {
        assert_eq!(act(Menu::Logo, &desktop(), "Task Manager"), Some(Act::Open("taskmgr.exe")));
    }
}
