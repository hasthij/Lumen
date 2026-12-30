//! Shows one of the Dock's menus and waits for the choice, in the same panel the top bar uses.

use std::cell::Cell;

use windows::core::Result;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::geo::Edge;
use crate::gfx::Fonts;
use crate::topbar::dropdown::{self, Dropdown, Key, Place, Side};
use crate::topbar::menus::{Line, Menu};

thread_local! {
    static CLOSE: Cell<bool> = const { Cell::new(false) };
}

/// Closes a menu that is open on this thread; the window it is given wakes its loop.
pub fn dismiss(wake: HWND) {
    CLOSE.set(true);
    if let Err(e) = unsafe { PostMessageW(wake, WM_NULL, WPARAM(0), LPARAM(0)) } {
        crate::warn!("dock menu could not be told to close: {e}");
    }
}

/// Whether `dismiss` was called since the last `reset`.
pub fn closing() -> bool {
    CLOSE.get()
}

/// Forgets an earlier `dismiss`, for a popup about to open.
pub fn reset() {
    CLOSE.set(false);
}

/// Where a menu belongs: next to `icon`, away from the Dock's edge.
pub struct At {
    pub icon: RECT,
    pub edge: Edge,
    pub screen: RECT,
    pub scale: f32,
}

/// The lines behind one line of a menu.
pub struct Submenu<A> {
    pub line: A,
    pub lines: Vec<Line<A>>,
}

/// Blocks until a line is chosen or the menu is dismissed.
pub fn show<A: Copy + PartialEq>(at: &At, lines: Vec<Line<A>>, submenu: Option<Submenu<A>>) -> Option<A> {
    CLOSE.set(false);
    match open(at, lines) {
        Ok((fonts, root, child)) => Loop { at, fonts, root, child, submenu, in_child: false }.run(),
        Err(e) => {
            crate::warn!("dock menu could not be made: {e}");
            None
        }
    }
}

fn open<A: Copy>(at: &At, lines: Vec<Line<A>>) -> Result<(Fonts, Dropdown<A>, Dropdown<A>)> {
    let mut fonts = Fonts::new()?;
    let mut root: Dropdown<A> = Dropdown::create()?;
    let side = match at.edge {
        Edge::Bottom => Side::Above,
        Edge::Left => Side::RightOf,
        Edge::Right => Side::LeftOf,
    };
    let place = Place { owner: root.window(), anchor: at.icon, side, keep: RECT::default(), screen: at.screen, scale: at.scale };
    root.show(&mut fonts, Menu::Bar, lines, place);
    Ok((fonts, root, Dropdown::create()?))
}

struct Loop<'a, A> {
    at: &'a At,
    fonts: Fonts,
    root: Dropdown<A>,
    child: Dropdown<A>,
    submenu: Option<Submenu<A>>,
    /// The keys go to the submenu.
    in_child: bool,
}

enum Step<A> {
    Stay,
    Done(Option<A>),
}

impl<A: Copy + PartialEq> Loop<'_, A> {
    fn run(mut self) -> Option<A> {
        let mut msg = MSG::default();
        while self.root.menu().is_some() && !CLOSE.get() && unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
            let in_root = msg.hwnd == self.root.window();
            if !in_root && msg.hwnd != self.child.window() {
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                continue;
            }
            // The mouse position in the panel; the sign matters while it is captured.
            let y = ((msg.lParam.0 >> 16) & 0xFFFF) as i16 as i32;
            let step = match msg.message {
                WM_MOUSEMOVE => {
                    track_leave(msg.hwnd);
                    self.moved(in_root, y)
                }
                // The submenu stays when the mouse leaves towards it.
                WM_MOUSELEAVE if !in_root => {
                    self.child.hover(&mut self.fonts, None);
                    Step::Stay
                }
                WM_LBUTTONUP | WM_RBUTTONUP => self.released(in_root, y),
                WM_HOTKEY => dropdown::key_of(msg.wParam.0).map_or(Step::Stay, |k| self.key(k)),
                dropdown::WM_DISMISS => {
                    crate::info!("dock menu dismissed by a click outside it");
                    Step::Done(None)
                }
                _ => {
                    unsafe {
                        DispatchMessageW(&msg);
                    }
                    Step::Stay
                }
            };
            if let Step::Done(chosen) = step {
                return chosen;
            }
        }
        None
    }

    fn moved(&mut self, in_root: bool, y: i32) -> Step<A> {
        self.in_child = !in_root;
        if !in_root {
            self.child.hover(&mut self.fonts, Some(y));
            return Step::Stay;
        }
        self.root.hover(&mut self.fonts, Some(y));
        match (self.root.highlighted(), &self.submenu) {
            (Some((act, row)), Some(s)) if act == s.line => self.open_child(row),
            (Some(_), _) => self.child.close(),
            _ => {}
        }
        Step::Stay
    }

    fn open_child(&mut self, row: RECT) {
        let Some(s) = &self.submenu else { return };
        if self.child.menu().is_some() {
            return;
        }
        let place = Place { owner: HWND::default(), anchor: row, side: Side::Beside, keep: RECT::default(), screen: self.at.screen, scale: self.at.scale };
        self.child.show(&mut self.fonts, Menu::Bar, s.lines.clone(), place);
        if let Some(area) = self.child.bounds() {
            dropdown::also_keep(area);
        }
    }

    fn released(&mut self, in_root: bool, y: i32) -> Step<A> {
        if !in_root {
            return self.child.choose(y).map_or(Step::Stay, |a| Step::Done(Some(a)));
        }
        self.moved(true, y);
        if self.root.highlighted().is_some_and(|(a, _)| self.opens_submenu(a)) {
            return Step::Stay;
        }
        self.root.choose(y).map_or(Step::Stay, |a| Step::Done(Some(a)))
    }

    fn opens_submenu(&self, a: A) -> bool {
        self.submenu.as_ref().is_some_and(|s| s.line == a)
    }

    fn key(&mut self, key: Key) -> Step<A> {
        let menu = if self.in_child { &mut self.child } else { &mut self.root };
        match key {
            Key::Up | Key::Down => menu.step(&mut self.fonts, key == Key::Down),
            Key::Letter(c) => menu.jump(&mut self.fonts, c),
            Key::Left if self.in_child => {
                self.child.close();
                self.in_child = false;
            }
            Key::Left => {}
            Key::Close => return Step::Done(None),
            Key::Right | Key::Choose => match menu.highlighted() {
                Some((a, row)) if !self.in_child && self.opens_submenu(a) => {
                    self.open_child(row);
                    self.in_child = true;
                    self.child.step(&mut self.fonts, true);
                }
                Some((a, _)) if key == Key::Choose => return Step::Done(Some(a)),
                _ => {}
            },
        }
        Step::Stay
    }
}

fn track_leave(hwnd: HWND) {
    let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
    if let Err(e) = unsafe { TrackMouseEvent(&mut t) } {
        crate::warn!("dock menu will not notice the mouse leaving: {e}");
    }
}
