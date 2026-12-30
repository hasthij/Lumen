//! The menus the app in front really has, read from its window's own menu bar. Apps that draw
//! their menus themselves have none to read, and get the general menus instead.

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMenu, GetMenuItemCount, GetMenuItemInfoW, GetMenuStringW, SendMessageTimeoutW, HMENU, MENUITEMINFOW, MFS_CHECKED, MFS_DISABLED, MFT_SEPARATOR, MF_BYPOSITION, MIIM_FTYPE, MIIM_ID,
    MIIM_STATE, MIIM_SUBMENU, SMTO_ABORTIFHUNG, WM_INITMENU, WM_INITMENUPOPUP,
};

use super::menus::{Act, Line};

/// More titles than this would crowd out the status icons.
const MOST_TITLES: i32 = 12;
/// A list of recent files or the like can be far longer than the screen.
const MOST_LINES: i32 = 40;
/// How long an app is given to bring a menu up to date before it is read as it stands.
const PATIENCE_MS: u32 = 150;

/// One title of the app's menu bar.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Title {
    pub label: String,
    /// Its place in the app's menu bar.
    pub position: u8,
}

/// The words without their `&` underline marks, and the shortcut written after the tab.
fn parse(text: &str) -> (String, String) {
    let (label, hint) = text.split_once(['\t', '\u{8}']).unwrap_or((text, ""));
    let mut clean = String::with_capacity(label.len());
    let mut chars = label.chars();
    while let Some(c) = chars.next() {
        match c {
            '&' => clean.extend(chars.next()),
            c => clean.push(c),
        }
    }
    (clean.trim().to_string(), hint.trim().to_string())
}

fn count(menu: HMENU, most: i32) -> i32 {
    // -1 for a menu that is gone.
    unsafe { GetMenuItemCount(menu) }.clamp(0, most)
}

fn text(menu: HMENU, position: i32) -> (String, String) {
    let mut buf = [0u16; 256];
    let n = unsafe { GetMenuStringW(menu, position as u32, Some(&mut buf), MF_BYPOSITION) }.max(0) as usize;
    parse(&String::from_utf16_lossy(&buf[..n]))
}

fn info(menu: HMENU, position: i32) -> Option<MENUITEMINFOW> {
    let mut info = MENUITEMINFOW { cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32, fMask: MIIM_FTYPE | MIIM_STATE | MIIM_ID | MIIM_SUBMENU, ..Default::default() };
    // An error means the menu changed under us; the line is left out.
    unsafe { GetMenuItemInfoW(menu, position as u32, true, &mut info) }.ok().map(|()| info)
}

/// The titles of `window`'s menu bar; empty when it has none that can be read.
pub fn titles(window: HWND) -> Vec<Title> {
    if window.is_invalid() {
        return Vec::new();
    }
    let bar = unsafe { GetMenu(window) };
    if bar.is_invalid() {
        return Vec::new();
    }
    (0..count(bar, MOST_TITLES)).map(|i| Title { label: text(bar, i).0, position: i as u8 }).filter(|t| !t.label.is_empty()).collect()
}

/// Lets the app grey out, tick and fill the menu before it is read, as opening it there would.
fn prepare(window: HWND, message: u32, wp: usize, lp: isize) {
    let mut answer = 0usize;
    // An app that is busy or hung is read as it stands.
    unsafe { SendMessageTimeoutW(window, message, WPARAM(wp), LPARAM(lp), SMTO_ABORTIFHUNG, PATIENCE_MS, Some(&mut answer)) };
}

/// The line for one item, or `None` for one that has no words to show.
fn line(menu: HMENU, position: i32) -> Option<Line> {
    let info = info(menu, position)?;
    if info.fType.0 & MFT_SEPARATOR.0 != 0 {
        return Some(Line::Separator);
    }
    let (label, shortcut) = text(menu, position);
    if label.is_empty() {
        return None;
    }
    let usable = info.fState.0 & MFS_DISABLED.0 == 0;
    let (act, hint) = if info.hSubMenu.is_invalid() {
        let tick = if info.fState.0 & MFS_CHECKED.0 != 0 { "✓".to_string() } else { shortcut };
        (Act::Command(info.wID), tick)
    } else {
        (Act::Submenu(info.hSubMenu.0 as isize, position as u8), "›".to_string())
    };
    Some(Line::Item { label, hint: hint.into(), act: usable.then_some(act) })
}

/// No separator first, last or twice running.
fn tidy(lines: Vec<Line>) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::with_capacity(lines.len());
    for line in lines {
        if line != Line::Separator || out.last().is_some_and(|l| *l != Line::Separator) {
            out.push(line);
        }
    }
    if out.last() == Some(&Line::Separator) {
        out.pop();
    }
    out
}

fn read(menu: HMENU) -> Vec<Line> {
    let lines = tidy((0..count(menu, MOST_LINES)).filter_map(|i| line(menu, i)).collect());
    if lines.is_empty() {
        return vec![Line::Item { label: "Nothing here".into(), hint: "".into(), act: None }];
    }
    lines
}

/// What is under the title at `position`.
pub fn lines(window: HWND, position: u8) -> Vec<Line> {
    let bar = unsafe { GetMenu(window) };
    let Some(top) = info(bar, position.into()) else { return read(HMENU::default()) };
    prepare(window, WM_INITMENU, bar.0 as usize, 0);
    if top.hSubMenu.is_invalid() {
        // A title that is itself a command.
        return line(bar, position.into()).into_iter().collect();
    }
    prepare(window, WM_INITMENUPOPUP, top.hSubMenu.0 as usize, position as isize);
    read(top.hSubMenu)
}

/// A submenu's lines, under a line leading back to the title at `back`.
pub fn submenu(window: HWND, menu: isize, position: u8, back: u8) -> Vec<Line> {
    let menu = HMENU(menu as *mut _);
    prepare(window, WM_INITMENUPOPUP, menu.0 as usize, position as isize);
    let up = Line::Item { label: "‹ Back".into(), hint: "".into(), act: Some(Act::Title(back)) };
    [up, Line::Separator].into_iter().chain(read(menu)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::WindowsAndMessaging::{AppendMenuW, CreateMenu, CreatePopupMenu, CreateWindowExW, DestroyWindow, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW};

    #[test]
    fn underline_marks_and_shortcuts_are_split_off() {
        assert_eq!(parse("&File"), ("File".into(), "".into()));
        assert_eq!(parse("Save &As…\tCtrl+Shift+S"), ("Save As…".into(), "Ctrl+Shift+S".into()));
        assert_eq!(parse("Drag && Drop"), ("Drag & Drop".into(), "".into()));
    }

    #[test]
    fn a_windows_own_menu_is_read_as_it_stands() {
        unsafe {
            let bar = CreateMenu().unwrap();
            let file = CreatePopupMenu().unwrap();
            let recent = CreatePopupMenu().unwrap();
            let add = |menu, flags, id: usize, label: PCWSTR| AppendMenuW(menu, flags, id, label).unwrap();
            add(recent, MF_STRING, 30, w!("Old song"));
            add(file, MF_SEPARATOR, 0, PCWSTR::null());
            add(file, MF_STRING, 10, w!("&Save\tCtrl+S"));
            add(file, MF_STRING | MF_GRAYED, 11, w!("Export"));
            add(file, MF_STRING | MF_CHECKED, 12, w!("Loop"));
            add(file, MF_SEPARATOR, 0, PCWSTR::null());
            add(file, MF_POPUP, recent.0 as usize, w!("Recent"));
            add(file, MF_SEPARATOR, 0, PCWSTR::null());
            add(bar, MF_POPUP, file.0 as usize, w!("&File"));
            let window = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("menus"), WS_OVERLAPPEDWINDOW, 0, 0, 100, 100, None, bar, None, None).unwrap();

            assert_eq!(titles(window), [Title { label: "File".into(), position: 0 }]);
            let item = |label: &str, hint: &str, act| Line::Item { label: label.into(), hint: hint.to_string().into(), act };
            let sub = Act::Submenu(recent.0 as isize, 5);
            assert_eq!(lines(window, 0), [
                item("Save", "Ctrl+S", Some(Act::Command(10))),
                item("Export", "", None),
                item("Loop", "✓", Some(Act::Command(12))),
                Line::Separator,
                item("Recent", "›", Some(sub)),
            ]);
            assert_eq!(submenu(window, recent.0 as isize, 5, 0), [item("‹ Back", "", Some(Act::Title(0))), Line::Separator, item("Old song", "", Some(Act::Command(30)))]);
            // The menu goes with the window.
            DestroyWindow(window).unwrap();
        }
    }

    #[test]
    fn no_window_has_no_titles() {
        assert!(titles(HWND::default()).is_empty());
    }
}
