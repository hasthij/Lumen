//! Launchpad: every app over a blurred view of the screen, opened from its Dock tile. It is part
//! of the Dock and lives on the Dock's thread, so it is gone when the Dock is.

pub mod board;
mod geo;
mod kinds;
pub mod layout;
mod store;
mod uninstall;
mod view;
mod wallpaper;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::Result;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, GetForegroundWindow};

use board::{Board, Key, Outcome, Target};
use geo::Geo;
use layout::{Found, Slot};
use view::{Backdrop, View};

use super::layout::Spring;
use super::panel::{self, At};
use super::stage::{Stage, LARGEST_TEXTURE};
use super::geo::Edge;
use super::window::{self, Pad};
use super::work::Job;
use super::{apps, capture, Out};
use crate::launcher::apps::{App, Index};
use crate::launcher::icons::Pixels;
use crate::topbar::menus::Line;

/// Marks the pictures the Dock's icon thread makes for Launchpad.
/// Sets the saved arrangement aside, for the "Reset layout" button.
pub fn reset_arrangement() -> std::io::Result<()> {
    store::set_aside(&store::path())
}

pub const ICON_KEY: &str = "lp:";
/// An older list of apps is scanned again when Launchpad opens.
const APPS_MAX_AGE: Duration = Duration::from_secs(60);
/// Spring stiffnesses: about 250 ms to open, 200 to close, 300 for a page.
const OPEN_OMEGA: f32 = 26.0;
const CLOSE_OMEGA: f32 = 33.0;
const PAGE_OMEGA: f32 = 22.0;
const FOLDER_OMEGA: f32 = 26.0;
/// Closer to its end than this, a fade or a slide of pixels no longer shows.
const FADE_EPS: f32 = 0.004;
const SLIDE_EPS: f32 = 0.5;
/// What one notch of a wheel reports.
const NOTCH: i32 = 120;
/// Text pictures kept before they are all drawn again.
const TEXT_KEPT: usize = 600;
/// How far past the first or last page the wheel pushes, as a share of the width.
const BUMP: f32 = 0.03;
/// An app that would not start: Launchpad comes back and shakes.
const SHAKE_SECS: f32 = 0.4;
const SHAKE_HZ: f32 = 5.0;
const SHAKE_SHARE: f32 = 0.01;

#[derive(Clone, Copy, PartialEq)]
enum Choice {
    Hide,
    Uninstall,
    Rename,
    DeleteFolder,
    Sort,
}

pub struct Launchpad {
    hwnd: HWND,
    view: View,
    /// None until the first list of apps has arrived, so an empty one never wipes the layout.
    board: Option<Board>,
    /// Set when the saved arrangement could not be read: it is then left as it is.
    keep_file: bool,
    geo: Geo,
    mon: RECT,
    index: Arc<Index>,
    open: bool,
    visible: bool,
    /// The picture no longer matches the board.
    stale: bool,
    shown: Spring,
    folder: Spring,
    slide: Spring,
    page: usize,
    wheel: i32,
    asked: HashSet<String>,
    started: Instant,
    /// The app just picked; the Stage starts it.
    launching: Option<String>,
    shake: Option<Instant>,
    /// Off: everything is where it ends up at once.
    animate: bool,
    /// The neighbouring pages are part of the picture.
    drew_sliding: bool,
}

impl Drop for Launchpad {
    fn drop(&mut self) {
        self.index.shutdown();
        if let Err(e) = unsafe { DestroyWindow(self.hwnd) } {
            crate::warn!("Launchpad's window could not be closed: {e}");
        }
    }
}

/// The apps worth a tile: no uninstallers, help files and the like.
fn found(apps: &[App]) -> Vec<Found> {
    apps.iter()
        .filter(|a| !layout::is_clutter(&a.name, a.path.as_deref()))
        .map(|a| Found { id: a.launch.clone(), name: a.name.clone(), kind: kinds::kind(&a.name, a.path.as_deref()) })
        .collect()
}

/// How far to the side the grid is, `secs` after it started to shake; 0 once over.
fn shake_offset(secs: f32, width: f32) -> f32 {
    let left = (1.0 - secs / SHAKE_SECS).max(0.0);
    (secs * SHAKE_HZ * std::f32::consts::TAU).sin() * width * SHAKE_SHARE * left
}

/// Whole notches in `acc` after `by` more, as pages to turn. A wheel turned away goes back.
fn pages_for_wheel(acc: &mut i32, by: i16) -> i32 {
    *acc += by as i32;
    let notches = *acc / NOTCH;
    *acc -= notches * NOTCH;
    -notches.signum()
}

impl Launchpad {
    fn take_apps(&mut self) {
        let apps = found(&self.index.apps());
        if apps.is_empty() {
            return;
        }
        let (cols, rows) = (self.geo.cols, self.geo.rows);
        match self.board.as_mut() {
            Some(board) => board.refresh(apps),
            None => {
                let mut layout = store::load(&store::path()).unwrap_or_else(|e| {
                    crate::warn!("Launchpad's arrangement could not be read and is left as it is: {e}");
                    self.keep_file = true;
                    Default::default()
                });
                // An arrangement made in an older order is sorted once, after a copy.
                let mut sorted = false;
                if layout.is_unsorted() {
                    match store::back_up(&store::path()) {
                        Ok(()) => {
                            layout.sort_by_name(&apps, cols * rows);
                            sorted = true;
                        }
                        Err(e) => crate::warn!("Launchpad's arrangement is not sorted: no copy could be kept: {e}"),
                    }
                }
                let mut board = Board::with_grid(layout, apps, cols, rows);
                board.dirty |= sorted;
                self.board = Some(board);
            }
        }
        self.stale = true;
    }

    /// The saved arrangement was reset: this one must not be written back over it.
    pub fn forget(&mut self) {
        self.keep_file = true;
    }

    /// Keeps the arrangement once a drag is over.
    fn save(&mut self) {
        let Some(board) = self.board.as_mut().filter(|b| !self.keep_file && b.dirty && b.drag.is_none()) else { return };
        board.dirty = false;
        if let Err(e) = store::save(&store::path(), &board.layout) {
            crate::warn!("Launchpad's arrangement could not be saved: {e}");
        }
    }

    fn close(&mut self) {
        self.open = false;
        if let Some(board) = self.board.as_mut() {
            board.interrupt();
        }
        self.save();
    }

    fn outcome(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::None => return,
            Outcome::Launch(id) => {
                self.launching = Some(id);
                return;
            }
            Outcome::Uninstall(id) => match self.index.apps().iter().find(|a| a.launch == id) {
                Some(app) => uninstall::start(app.clone(), self.index.clone()),
                None => crate::warn!("{id} is not in the list of apps, so it is not uninstalled"),
            },
            Outcome::Close => {}
        }
        self.close();
    }

    fn input(&mut self, pad: Pad, now: u64) {
        if !self.open {
            return;
        }
        let geo = self.geo;
        if let Pad::Lost = pad {
            // The right-click menu passes through here without taking the keyboard away.
            if unsafe { GetForegroundWindow() } != self.hwnd {
                self.close();
            }
            return;
        }
        let Some(board) = self.board.as_mut() else {
            if let Pad::Key(Key::Escape) | Pad::Up { .. } = pad {
                self.close();
            }
            return;
        };
        let outcome = match pad {
            Pad::Move { x, y } => {
                board.moved(&geo, x as f32, y as f32, now);
                self.stale |= board.drag.is_some();
                Outcome::None
            }
            Pad::Down { x, y } => {
                board.down(&geo, x as f32, y as f32, now);
                Outcome::None
            }
            Pad::Up { x, y } => {
                self.stale = true;
                board.up(&geo, x as f32, y as f32)
            }
            Pad::Wheel(by) => {
                let turn = pages_for_wheel(&mut self.wheel, by);
                if turn != 0 {
                    let page = board.page;
                    board.turn(turn);
                    if board.page == page && self.animate {
                        self.slide = Spring::at(-(turn as f32) * geo.w * BUMP);
                    }
                    self.stale = true;
                }
                Outcome::None
            }
            Pad::Key(key) => {
                self.stale = true;
                board.key(key)
            }
            Pad::Interrupted => {
                board.interrupt();
                self.stale = true;
                Outcome::None
            }
            Pad::RightUp { .. } | Pad::Lost => Outcome::None,
        };
        self.outcome(outcome);
    }

    /// The menu of the app or folder under the mouse. Blocks until it closes.
    fn menu(&mut self, x: i32, y: i32) {
        let Some(board) = self.board.as_mut().filter(|b| b.drag.is_none()) else { return };
        let target = board.hit(&self.geo, x as f32, y as f32);
        let item = |label: &str, choice| Line::Item { label: label.into(), hint: "".into(), act: Some(choice) };
        let (index, slot) = match target {
            Target::Icon { index, .. } => (index, board.shown().get(index).cloned()),
            _ => (0, None),
        };
        let lines = match &slot {
            Some(Slot::App(_)) => {
                vec![item("Hide from Launchpad", Choice::Hide), Line::Separator, item("Uninstall\u{2026}", Choice::Uninstall)]
            }
            Some(Slot::Folder { .. }) => {
                vec![item("Rename Folder", Choice::Rename), Line::Separator, item("Delete Folder", Choice::DeleteFolder)]
            }
            None if target == Target::Background && !board.in_folder() => vec![item("Sort by Name", Choice::Sort)],
            None => return,
        };
        let (left, top) = (self.mon.left + x, self.mon.top + y);
        let at = At { icon: RECT { left, top, right: left, bottom: top }, edge: Edge::Bottom, screen: self.mon, scale: self.geo.scale };
        match panel::show(&at, lines, None) {
            Some(Choice::Hide) => {
                board.hide(index);
                self.stale = true;
                self.save();
            }
            Some(Choice::Uninstall) => {
                if let Some(Slot::App(id)) = slot {
                    self.outcome(Outcome::Uninstall(id));
                }
            }
            Some(Choice::Sort) => {
                board.sort();
                self.stale = true;
                self.save();
            }
            Some(Choice::Rename) => {
                board.rename_folder(index);
                self.stale = true;
            }
            Some(Choice::DeleteFolder) => {
                board.delete_folder(index);
                self.stale = true;
                self.save();
            }
            None => {}
        }
    }

    /// Moves the springs on; true while something still has to move.
    fn advance(&mut self, dt: f32, now: u64, still: bool) -> bool {
        let mut moving = false;
        let geo = self.geo;
        if let Some(board) = self.board.as_mut() {
            if board.waiting() {
                let before = board.wiggle;
                board.tick(&geo, now);
                self.stale |= board.drag.is_some() || board.wiggle != before;
                moving = true;
            }
            moving |= board.wiggle && !still;
            if let Some(by) = board.swiped() {
                self.slide = Spring::at(by);
                return true;
            }
            if board.page != self.page {
                // The page that was on screen starts where it was.
                let toward = if board.page > self.page { 1.0 } else { -1.0 };
                self.slide = Spring::at(self.slide.pos + toward * geo.w);
                self.page = board.page;
                self.stale = true;
            }
        }
        let open_folder = self.board.as_ref().is_some_and(|b| b.folder.is_some());
        let target = if self.open { 1.0 } else { 0.0 };
        if !self.animate {
            self.shown = Spring::at(target);
            self.slide = Spring::at(0.0);
            self.folder = Spring::at(if open_folder { 1.0 } else { 0.0 });
            return moving;
        }
        moving |= self.shown.step(target, if self.open { OPEN_OMEGA } else { CLOSE_OMEGA }, dt, FADE_EPS);
        moving |= self.slide.step(0.0, PAGE_OMEGA, dt, SLIDE_EPS);
        moving |= self.folder.step(if open_folder { 1.0 } else { 0.0 }, FOLDER_OMEGA, dt, FADE_EPS);
        if still {
            // Reduced motion: things only fade.
            self.slide = Spring::at(0.0);
        }
        moving
    }
}

impl Stage {
    /// Opens Launchpad, or closes it. Nothing happens while it is turned off or a game is in front.
    pub fn toggle_launchpad(&mut self) {
        if !self.cfg.launchpad || self.fullscreen {
            return;
        }
        if let Some(pad) = self.launchpad.as_mut().filter(|p| p.open) {
            pad.close();
        } else if let Err(e) = self.open_launchpad() {
            crate::warn!("Launchpad could not be opened: {e}");
            self.launchpad = None;
        }
        self.wake();
    }

    fn open_launchpad(&mut self) -> Result<()> {
        let mon = self.geo.mon;
        if self.launchpad.as_ref().is_some_and(|p| p.mon != mon || p.geo.scale != self.geo.scale) {
            self.launchpad = None;
        }
        if self.launchpad.is_none() {
            let Some(renderer) = self.picture.as_ref() else { return Ok(()) };
            let c = &self.cfg;
            let (w, h) = ((mon.right - mon.left) as f32, (mon.bottom - mon.top) as f32);
            let size = c.launchpad_icon_size as f32 / 100.0;
            let geo = Geo::with_grid(w, h, self.geo.scale, c.launchpad_columns as usize, c.launchpad_rows as usize, size);
            let hwnd = window::create_launchpad()?;
            let view = View::new(renderer, hwnd, &geo).inspect_err(|_| {
                if let Err(e) = unsafe { DestroyWindow(hwnd) } {
                    crate::warn!("Launchpad's window could not be closed: {e}");
                }
            })?;
            self.launchpad = Some(Launchpad {
                hwnd,
                view,
                board: None,
                keep_file: false,
                geo,
                mon,
                index: Index::start(self.input, window::WM_APPS),
                open: false,
                visible: false,
                stale: true,
                shown: Spring::at(0.0),
                folder: Spring::at(0.0),
                slide: Spring::at(0.0),
                page: 0,
                wheel: 0,
                asked: HashSet::new(),
                started: Instant::now(),
                launching: None,
                shake: None,
                animate: self.cfg.launchpad_animate,
                drew_sliding: false,
            });
        }
        let still = self.still;
        let (Some(pad), Some(renderer)) = (self.launchpad.as_mut(), self.picture.as_ref()) else { return Ok(()) };
        pad.view.labels = self.cfg.launchpad_labels;
        pad.view.motion = pad.animate && !still;
        pad.view.set_backdrop(renderer, &pad.geo, Backdrop::of(mon, self.cfg.launchpad_blur, self.cfg.launchpad_dim))?;
        if pad.board.is_none() {
            pad.view.loading(renderer, &pad.geo)?;
        }
        pad.index.refresh_if_older(APPS_MAX_AGE);
        pad.take_apps();
        if let Some(board) = pad.board.as_mut() {
            board.reset();
        }
        let page = pad.board.as_ref().map_or(0, |b| b.page);
        (pad.open, pad.visible, pad.stale, pad.page, pad.wheel) = (true, true, true, page, 0);
        (pad.launching, pad.shake) = (None, None);
        pad.slide = Spring::at(0.0);
        // The Dock stays on top of it.
        if !self.shared.offscreen {
            window::show_launchpad(pad.hwnd, mon, &[self.display, self.input]);
        }
        Ok(())
    }

    /// Launchpad's picture as `(width, height, premultiplied BGRA)`, once it has been opened.
    pub fn launchpad_shot(&self, pump: &dyn Fn()) -> Result<(u32, u32, Vec<u8>)> {
        let pad = self.launchpad.as_ref().ok_or_else(windows::core::Error::from_win32)?;
        let size = SizeInt32 { Width: pad.geo.w as i32, Height: pad.geo.h as i32 };
        let pixels = capture::pixels(&pad.view.scene(size)?, size, pump)?;
        Ok((size.Width as u32, size.Height as u32, pixels))
    }

    /// Takes it off the screen at once: a game in front, or it was turned off.
    pub fn hide_launchpad(&mut self) {
        let Some(pad) = self.launchpad.as_mut().filter(|p| p.visible) else { return };
        pad.close();
        pad.visible = false;
        pad.shown = Spring::at(0.0);
        window::show(pad.hwnd, false);
    }

    pub fn launchpad_pad(&mut self, input: Pad) {
        let Some(pad) = self.launchpad.as_mut() else { return };
        match input {
            Pad::RightUp { x, y } if pad.open => pad.menu(x, y),
            _ => {
                let now = pad.started.elapsed().as_millis() as u64;
                pad.input(input, now);
            }
        }
        self.start_picked();
        self.wake();
    }

    /// Starts the app that was just picked, then fades Launchpad with its icon growing.
    fn start_picked(&mut self) {
        let (Some(pad), Some(renderer)) = (self.launchpad.as_mut(), self.picture.as_ref()) else { return };
        let Some(id) = pad.launching.take() else { return };
        apps::open_or_tell(&id, self.input, window::WM_LAUNCH_FAILED);
        if let Some(board) = pad.board.as_mut() {
            if let Err(e) = pad.view.launch(renderer, board, &id) {
                crate::warn!("the launched icon could not be drawn: {e}");
            }
            self.shared.send(Out::Launched(board.name_of(&id).to_string()));
            board.launched(&id);
        }
        // The picture is left as it is while it fades.
        pad.stale = false;
        pad.close();
    }

    /// The app would not start: back to Launchpad, which shakes.
    pub fn launch_failed(&mut self) {
        if !self.launchpad.as_ref().is_some_and(|p| p.open) {
            self.toggle_launchpad();
        }
        if let Some(pad) = self.launchpad.as_mut().filter(|p| p.open && p.animate) {
            pad.shake = Some(Instant::now());
        }
        self.wake();
    }

    /// The screen Launchpad was made for has changed: it is made anew next time.
    pub fn launchpad_desktop_changed(&mut self) {
        if self.launchpad.as_ref().is_some_and(|p| p.mon != self.geo.mon || p.geo.scale != self.geo.scale) {
            self.launchpad = None;
        }
    }

    pub fn launchpad_apps(&mut self) {
        if let Some(pad) = self.launchpad.as_mut() {
            pad.take_apps();
        }
    }

    pub fn launchpad_icon(&mut self, id: &str, pixels: Option<Pixels>) {
        let (Some(pad), Some(renderer), Some(pixels)) = (self.launchpad.as_mut(), self.picture.as_ref(), pixels) else { return };
        match pad.view.set_icon(renderer, id, &pixels, pad.geo.icon) {
            Ok(()) => pad.stale = true,
            Err(e) => crate::warn!("Launchpad icon could not be drawn: {e}"),
        }
    }

    /// One frame of Launchpad. True while something in it is still moving.
    pub fn launchpad_frame(&mut self, dt: f32) -> bool {
        let still = self.still;
        let speed = self.cfg.speed as f32 / 100.0;
        let Some(pad) = self.launchpad.as_mut().filter(|p| p.visible) else { return false };
        let Some(renderer) = self.picture.as_ref() else { return false };
        let now = pad.started.elapsed();
        let mut moving = pad.advance(dt * speed, now.as_millis() as u64, still);
        pad.save();
        let sliding = pad.slide.pos != 0.0;
        pad.stale |= sliding && !pad.drew_sliding;
        if let Some(board) = pad.board.as_ref() {
            // A closing picture is only faded.
            if pad.stale && pad.open {
                pad.stale = false;
                let px = (pad.geo.icon.ceil() as i32).min(LARGEST_TEXTURE);
                // Those let go are asked for again when their page comes near.
                for id in pad.view.keep_near(board) {
                    pad.asked.remove(&id);
                }
                for id in pad.view.wanted(board) {
                    if pad.asked.insert(id.clone()) {
                        self.icons.send(Job::AppIcon { key: format!("{ICON_KEY}{id}"), target: id, px });
                    }
                }
                pad.view.forget_text(TEXT_KEPT);
                pad.drew_sliding = sliding;
                if let Err(e) = pad.view.rebuild(renderer, board, &pad.geo, sliding) {
                    crate::warn!("Launchpad could not be drawn: {e}");
                }
            }
        }
        let mut aside = pad.slide.pos;
        if let Some(since) = pad.shake {
            let secs = since.elapsed().as_secs_f32();
            aside += shake_offset(secs, pad.geo.w);
            if secs < SHAKE_SECS {
                moving = true;
            } else {
                pad.shake = None;
            }
        }
        match pad.view.animate(&pad.geo, pad.shown.pos, pad.folder.pos, aside, now.as_secs_f32()) {
            Ok(sliding_icons) => moving |= sliding_icons,
            Err(e) => crate::warn!("Launchpad could not be animated: {e}"),
        }
        if !pad.open && pad.shown.pos <= 0.0 {
            pad.visible = false;
            window::show(pad.hwnd, false);
        }
        moving
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_turns_a_page_per_notch() {
        let mut acc = 0;
        assert_eq!(pages_for_wheel(&mut acc, -120), 1);
        assert_eq!(pages_for_wheel(&mut acc, 120), -1);
        assert_eq!(pages_for_wheel(&mut acc, 40), 0);
        assert_eq!(pages_for_wheel(&mut acc, 40), 0);
        assert_eq!(pages_for_wheel(&mut acc, 40), -1);
        assert_eq!(acc, 0);
    }

    #[test]
    fn a_shake_starts_and_ends_in_place() {
        assert_eq!(shake_offset(0.0, 1000.0), 0.0);
        assert!(shake_offset(0.05, 1000.0) > 0.0);
        assert_eq!(shake_offset(SHAKE_SECS, 1000.0), 0.0);
    }

    #[test]
    fn clutter_gets_no_tile() {
        let app = |name: &str| App { name: name.into(), launch: format!("id:{name}"), path: None, packaged: false };
        let kept = found(&[app("Paint"), app("Uninstall Paint")]);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].id, "id:Paint");
    }
}
