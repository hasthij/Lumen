//! Launchpad's behaviour without any drawing: what a click, drag or key does.

#[cfg(test)]
use super::geo::{CAPACITY, COLS};
use super::geo::{contains, Geo};
use super::layout::{self, Found, Layout, Pos, Slot};

/// A press held this long without moving starts the wiggle.
const LONG_PRESS_MS: u64 = 500;
/// A held icon waits this long before the others make way, so it can reach an icon to join it.
const REFLOW_MS: u64 = 220;
/// A held icon waits this long at the screen's side before the page turns, and again for each more.
const EDGE_MS: u64 = 600;
/// A held icon waits this long outside an open folder before it leaves it.
const LEAVE_MS: u64 = 300;
/// The pointer moves this far (logical) before a press becomes a drag.
const DRAG_FROM: f32 = 6.0;
/// A swipe over this share of the screen's width turns the page.
const SWIPE_SHARE: f32 = 0.12;
/// How far the pages follow a swipe past the first or last one.
const RUBBER: f32 = 0.35;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Escape,
    Enter,
    Left,
    Right,
    Up,
    Down,
    PageLeft,
    PageRight,
    Backspace,
    Char(char),
    /// Alt held down or let go: icons wiggle meanwhile.
    Option(bool),
}

#[derive(Clone, PartialEq, Debug)]
pub enum Outcome {
    None,
    Launch(String),
    Close,
    /// The user wants this app gone from the computer.
    Uninstall(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    /// The `index`th shown icon.
    Icon { index: usize, on_icon: bool },
    Badge(usize),
    Search,
    Dot(usize),
    Title,
    /// Inside the open folder, between icons.
    Panel,
    Background,
}

/// Where the held icon is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Held {
    Page(Pos),
    Folder { folder: Pos, index: usize },
}

#[derive(Clone, Copy, Debug)]
struct Press {
    target: Target,
    x: f32,
    y: f32,
    since: u64,
    /// The long press already happened, so letting go must not launch.
    spent: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Drag {
    pub held: Held,
    pub x: f32,
    pub y: f32,
    /// The icon it would join if let go now.
    pub join: Option<usize>,
    /// A place it is waiting to move to, and since when.
    wait: Option<(usize, u64)>,
    edge: Option<(i32, u64)>,
    outside: Option<u64>,
}

pub struct Board {
    pub layout: Layout,
    pub apps: Vec<Found>,
    pub page: usize,
    pub folder: Option<Pos>,
    pub wiggle: bool,
    pub query: String,
    pub selected: Option<usize>,
    /// The folder name being typed.
    pub renaming: Option<String>,
    pub drag: Option<Drag>,
    /// How far a swipe over empty space has moved.
    swipe: Option<f32>,
    press: Option<Press>,
    cols: usize,
    capacity: usize,
    /// The layout differs from what is saved.
    pub dirty: bool,
}

impl Board {
    #[cfg(test)]
    pub fn new(layout: Layout, apps: Vec<Found>) -> Self {
        Self::with_grid(layout, apps, COLS, CAPACITY / COLS)
    }

    pub fn with_grid(mut layout: Layout, apps: Vec<Found>, cols: usize, rows: usize) -> Self {
        let (cols, capacity) = (cols.max(1), (cols * rows).max(1));
        let dirty = layout.reconcile(&apps, capacity);
        let before = layout.clone();
        layout.tidy(capacity);
        let dirty = dirty || layout != before;
        Self { layout, apps, page: 0, folder: None, wiggle: false, query: String::new(), selected: None, renaming: None, drag: None, swipe: None, press: None, cols, capacity, dirty }
    }

    /// Where the pages are drawn while being swiped.
    pub fn swiped(&self) -> Option<f32> {
        let by = self.swipe?;
        let past_end = (by > 0.0 && self.page == 0) || (by < 0.0 && self.page + 1 >= self.pages());
        Some(if past_end { by * RUBBER } else { by })
    }

    /// The app was opened: it loses its mark of being new.
    pub fn launched(&mut self, id: &str) {
        self.dirty |= self.layout.seen(id);
    }

    /// Takes a new scan of the installed apps.
    pub fn refresh(&mut self, apps: Vec<Found>) {
        if apps == self.apps || self.drag.is_some() {
            return;
        }
        // The open folder is found again by what is in it: the scan may have moved it.
        let inside = self.folder_apps().map(<[String]>::to_vec).unwrap_or_default();
        self.apps = apps;
        self.dirty |= self.layout.reconcile(&self.apps, self.capacity);
        if self.folder.is_some() {
            self.folder = self.layout.folder_with(&inside);
            if self.folder.is_none() {
                self.renaming = None;
            }
        }
        self.page = self.page.min(self.pages() - 1);
        self.selected = None;
    }

    pub fn in_folder(&self) -> bool {
        self.folder.is_some()
    }

    /// Puts every app back in order from A to Z, keeping the folders the user made.
    pub fn sort(&mut self) {
        self.layout.sort_by_name(&self.apps, self.capacity);
        self.reset();
        self.page = 0;
        self.selected = None;
        self.dirty = true;
    }

    /// Back to the first view, as each opening shows it. The page is kept.
    pub fn reset(&mut self) {
        self.folder = None;
        self.wiggle = false;
        self.query.clear();
        self.selected = None;
        self.renaming = None;
        self.drag = None;
        self.swipe = None;
        self.press = None;
    }

    /// Lets go of whatever the mouse or the keyboard was in the middle of: the window is
    /// going away, or something else took the mouse. A held icon goes back.
    pub fn interrupt(&mut self) {
        self.press = None;
        self.swipe = None;
        if self.drag.take().is_some() {
            self.layout.tidy(self.capacity);
            self.page = self.page.min(self.pages() - 1);
        }
        self.commit_rename();
    }

    pub fn pages(&self) -> usize {
        if self.searching() {
            1
        } else {
            self.layout.pages.len().max(1)
        }
    }

    pub fn searching(&self) -> bool {
        !self.query.trim().is_empty()
    }

    pub fn name_of(&self, id: &str) -> &str {
        self.apps.iter().find(|a| a.id == id).map_or("", |a| &a.name)
    }

    fn folder_apps(&self) -> Option<&[String]> {
        match self.layout.get(self.folder?)? {
            Slot::Folder { apps, .. } => Some(apps),
            Slot::App(_) => None,
        }
    }

    pub fn folder_name(&self) -> Option<&str> {
        match self.layout.get(self.folder?)? {
            Slot::Folder { name, .. } => Some(name),
            Slot::App(_) => None,
        }
    }

    /// The icons of the open folder, the search results, or page `page`.
    pub fn shown_on(&self, page: usize) -> Vec<Slot> {
        if self.searching() {
            let ids = layout::search(&self.apps, &self.query).into_iter().filter(|id| !self.layout.hidden.contains(id));
            return ids.take(self.capacity).map(Slot::App).collect();
        }
        if let Some(apps) = self.folder_apps() {
            return apps.iter().cloned().map(Slot::App).collect();
        }
        self.layout.pages.get(page).map(|p| p.slots.clone()).unwrap_or_default()
    }

    pub fn shown(&self) -> Vec<Slot> {
        self.shown_on(self.page)
    }

    pub fn hit(&self, geo: &Geo, x: f32, y: f32) -> Target {
        let count = self.shown().len();
        if self.folder.is_some() {
            if contains(geo.title(count), x, y) {
                return Target::Title;
            }
            if !contains(geo.panel(count), x, y) {
                return Target::Background;
            }
        } else if contains(geo.search(), x, y) {
            return Target::Search;
        } else if let Some(i) = (0..self.pages()).find(|&i| self.pages() > 1 && contains(geo.dot(i, self.pages()), x, y)) {
            return Target::Dot(i);
        }
        for i in 0..count {
            let cell = if self.folder.is_some() { geo.folder_cell(i, count) } else { geo.cell(i) };
            if self.wiggle && contains(geo.badge_in(cell), x, y) {
                return Target::Badge(i);
            }
            let icon = geo.icon_in(cell);
            if contains(icon, x, y) {
                return Target::Icon { index: i, on_icon: true };
            }
            if contains(geo.label_in(cell), x, y) {
                return Target::Icon { index: i, on_icon: false };
            }
        }
        if self.folder.is_some() {
            Target::Panel
        } else {
            Target::Background
        }
    }

    fn activate(&mut self, index: usize) -> Outcome {
        match self.shown().get(index) {
            Some(Slot::App(id)) => Outcome::Launch(id.clone()),
            Some(Slot::Folder { .. }) => {
                self.folder = Some(Pos { page: self.page, slot: index });
                self.selected = None;
                Outcome::None
            }
            None => Outcome::None,
        }
    }

    fn commit_rename(&mut self) {
        if let (Some(name), Some(folder)) = (self.renaming.take(), self.folder) {
            self.layout.rename(folder, &name);
            self.dirty = true;
        }
    }

    fn close_folder(&mut self) {
        self.commit_rename();
        self.folder = None;
        self.selected = None;
    }

    pub fn turn(&mut self, by: i32) {
        if self.folder.is_some() || self.searching() {
            return;
        }
        let last = self.pages() as i32 - 1;
        self.page = (self.page as i32 + by).clamp(0, last) as usize;
        self.selected = None;
    }

    pub fn down(&mut self, geo: &Geo, x: f32, y: f32, now: u64) {
        self.press = Some(Press { target: self.hit(geo, x, y), x, y, since: now, spent: false });
    }

    pub fn moved(&mut self, geo: &Geo, x: f32, y: f32, now: u64) {
        if let Some(d) = self.drag.as_mut() {
            (d.x, d.y) = (x, y);
            return self.hover(geo, now);
        }
        let Some(p) = self.press else { return };
        let far = (x - p.x).abs().max((y - p.y).abs()) >= DRAG_FROM * geo.scale;
        if (!far && self.swipe.is_none()) || self.searching() {
            return;
        }
        if p.target == Target::Background && self.folder.is_none() {
            self.swipe = Some(x - p.x);
            return;
        }
        let Target::Icon { index, .. } = p.target else { return };
        let held = match self.folder {
            Some(folder) => Held::Folder { folder, index },
            None => Held::Page(Pos { page: self.page, slot: index }),
        };
        self.drag = Some(Drag { held, x, y, join: None, wait: None, edge: None, outside: None });
        self.selected = None;
        self.hover(geo, now);
    }

    /// Follows the held icon: folder exit, page turns, joining and making room.
    fn hover(&mut self, geo: &Geo, now: u64) {
        let Some(mut d) = self.drag else { return };
        match d.held {
            Held::Folder { folder, index } => self.hover_folder(geo, &mut d, folder, index, now),
            Held::Page(from) => self.hover_page(geo, &mut d, from, now),
        }
        self.drag = Some(d);
    }

    fn hover_folder(&mut self, geo: &Geo, d: &mut Drag, folder: Pos, index: usize, now: u64) {
        let count = self.shown().len();
        if contains(geo.panel(count), d.x, d.y) {
            d.outside = None;
            if let Target::Icon { index: over, .. } = self.hit(geo, d.x, d.y) {
                if over != index {
                    self.layout.reorder_in_folder(folder, index, over);
                    d.held = Held::Folder { folder, index: over };
                    self.dirty = true;
                }
            }
            return;
        }
        if now.saturating_sub(*d.outside.get_or_insert(now)) < LEAVE_MS {
            return;
        }
        let end = Pos { page: folder.page, slot: self.capacity };
        if let Some(at) = self.layout.take_out(folder, index, end, self.capacity) {
            self.folder = None;
            self.page = at.page;
            d.held = Held::Page(at);
            d.outside = None;
            self.dirty = true;
        }
    }

    fn hover_page(&mut self, geo: &Geo, d: &mut Drag, from: Pos, now: u64) {
        let side = geo.edge(d.x);
        if side != 0 {
            d.join = None;
            d.wait = None;
            match d.edge {
                Some((s, since)) if s == side => {
                    if now.saturating_sub(since) >= EDGE_MS {
                        self.turn_holding(d, from, side);
                        d.edge = Some((side, now));
                    }
                }
                _ => d.edge = Some((side, now)),
            }
            return;
        }
        d.edge = None;
        let count = self.shown().len();
        let target = self.hit(geo, d.x, d.y);
        let over_other_page = from.page != self.page;
        if let Target::Icon { index, on_icon: true } = target {
            let is_self = !over_other_page && index == from.slot;
            if !is_self && matches!(self.layout.get(from), Some(Slot::App(_))) {
                d.join = Some(index);
                d.wait = None;
                return;
            }
        }
        d.join = None;
        // Which place the pointer is in, taking a whole cell for each.
        let place = (0..self.capacity).find(|&i| contains(geo.cell(i), d.x, d.y));
        let Some(place) = place.map(|p| p.min(count)) else {
            d.wait = None;
            return;
        };
        match d.wait {
            Some((p, since)) if p == place => {
                if now.saturating_sub(since) >= REFLOW_MS {
                    self.move_held(d, from, Pos { page: self.page, slot: place });
                    d.wait = None;
                }
            }
            _ if !over_other_page && place == from.slot => d.wait = None,
            _ => d.wait = Some((place, now)),
        }
    }

    fn move_held(&mut self, d: &mut Drag, from: Pos, to: Pos) {
        if let Some(at) = self.layout.move_slot(from, to, self.capacity) {
            self.dirty |= at != from;
            d.held = Held::Page(at);
        }
    }

    /// Turns the page with an icon in hand; past the last page a new one is made.
    fn turn_holding(&mut self, d: &mut Drag, from: Pos, side: i32) {
        let alone = self.layout.pages.get(from.page).is_some_and(|p| p.slots.len() == 1);
        let next = self.page as i32 + side;
        let past_end = next as usize >= self.layout.pages.len();
        if next < 0 || (past_end && alone) {
            return;
        }
        let to = Pos { page: next as usize, slot: self.capacity };
        self.move_held(d, from, to);
        self.page = match d.held {
            Held::Page(at) => at.page,
            Held::Folder { folder, .. } => folder.page,
        };
    }

    pub fn up(&mut self, geo: &Geo, x: f32, y: f32) -> Outcome {
        let press = self.press.take();
        if let Some(d) = self.drag.take() {
            self.let_go(d);
            return Outcome::None;
        }
        if self.swipe.take().is_some() {
            if let Some(p) = press.filter(|p| (x - p.x).abs() >= geo.w * SWIPE_SHARE) {
                self.turn(if x < p.x { 1 } else { -1 });
            }
            return Outcome::None;
        }
        let Some(p) = press.filter(|p| !p.spent) else { return Outcome::None };
        let target = self.hit(geo, x, y);
        if target != p.target {
            return Outcome::None;
        }
        if target != Target::Title {
            self.commit_rename();
        }
        match target {
            Target::Icon { index, .. } if self.wiggle && !matches!(self.shown().get(index), Some(Slot::Folder { .. })) => {}
            Target::Icon { index, .. } => return self.activate(index),
            Target::Badge(index) if matches!(self.shown().get(index), Some(Slot::Folder { .. })) => self.delete_folder(index),
            Target::Badge(index) => {
                if let Some(Slot::App(id)) = self.shown().get(index) {
                    return Outcome::Uninstall(id.clone());
                }
            }
            Target::Dot(i) => self.turn(i as i32 - self.page as i32),
            // A second click on the name keeps what has been typed.
            Target::Title if self.renaming.is_some() => {}
            Target::Title => self.renaming = self.folder_name().map(str::to_string),
            Target::Search | Target::Panel => {}
            Target::Background if self.folder.is_some() => self.close_folder(),
            Target::Background if self.wiggle => self.wiggle = false,
            Target::Background => return Outcome::Close,
        }
        Outcome::None
    }

    fn let_go(&mut self, d: Drag) {
        if let (Held::Page(from), Some(join)) = (d.held, d.join) {
            let onto = Pos { page: self.page, slot: join };
            let room = !matches!(self.layout.get(onto), Some(Slot::Folder { apps, .. }) if apps.len() >= self.capacity);
            if room {
                self.dirty |= self.layout.merge(from, onto).is_some();
            }
        } else if let (Held::Page(from), Some((place, _))) = (d.held, d.wait) {
            self.dirty |= self.layout.move_slot(from, Pos { page: self.page, slot: place }, self.capacity).is_some();
        }
        self.layout.tidy(self.capacity);
        self.page = self.page.min(self.pages() - 1);
    }

    /// Time passing: long press, and the waits of a held icon.
    pub fn tick(&mut self, geo: &Geo, now: u64) {
        if self.drag.is_some() {
            return self.hover(geo, now);
        }
        let Some(p) = self.press.as_mut() else { return };
        if !p.spent && now.saturating_sub(p.since) >= LONG_PRESS_MS && matches!(p.target, Target::Icon { .. }) {
            p.spent = true;
            self.wiggle = true;
        }
    }

    /// Whether `tick` still has something to wait for.
    pub fn waiting(&self) -> bool {
        self.drag.is_some() || self.press.is_some_and(|p| !p.spent)
    }

    pub fn key(&mut self, key: Key) -> Outcome {
        if let Key::Option(down) = key {
            self.wiggle = down && !self.searching();
            return Outcome::None;
        }
        if self.renaming.is_some() {
            self.type_name(key);
            return Outcome::None;
        }
        match key {
            Key::Escape => return self.escape(),
            Key::Enter => {
                let index = self.selected.or(self.searching().then_some(0));
                return index.map_or(Outcome::None, |i| self.activate(i));
            }
            Key::Left => self.select(-1),
            Key::Right => self.select(1),
            Key::Up => self.select(-(self.cols as i32)),
            Key::Down => self.select(self.cols as i32),
            Key::PageLeft => self.turn(-1),
            Key::PageRight => self.turn(1),
            Key::Backspace => {
                self.query.pop();
                self.selected = None;
            }
            Key::Char(c) if !c.is_control() && !(c == ' ' && self.query.is_empty()) => {
                self.close_folder();
                self.wiggle = false;
                self.query.push(c);
                self.selected = None;
            }
            Key::Char(_) | Key::Option(_) => {}
        }
        Outcome::None
    }

    fn type_name(&mut self, key: Key) {
        match key {
            Key::Enter => self.commit_rename(),
            Key::Escape => self.renaming = None,
            Key::Backspace => {
                self.renaming.as_mut().map(String::pop);
            }
            Key::Char(c) if !c.is_control() => {
                if let Some(name) = self.renaming.as_mut() {
                    name.push(c);
                }
            }
            _ => {}
        }
    }

    fn escape(&mut self) -> Outcome {
        if !self.query.is_empty() {
            self.query.clear();
            self.selected = None;
        } else if self.folder.is_some() {
            self.close_folder();
        } else if self.wiggle {
            self.wiggle = false;
        } else {
            return Outcome::Close;
        }
        Outcome::None
    }

    /// Moves the keyboard highlight; running off a side turns the page.
    fn select(&mut self, by: i32) {
        let count = self.shown().len() as i32;
        if count == 0 {
            return;
        }
        let Some(at) = self.selected else {
            self.selected = Some(0);
            return;
        };
        let to = at as i32 + by;
        if (0..count).contains(&to) {
            self.selected = Some(to as usize);
        } else if by.abs() == 1 {
            let before = self.page;
            self.turn(by);
            if self.page != before {
                self.selected = Some(if by > 0 { 0 } else { self.shown().len().saturating_sub(1) });
            } else {
                self.selected = Some(at);
            }
        }
    }

    /// Opens the folder at the shown `index` with its name ready to be typed over.
    pub fn rename_folder(&mut self, index: usize) {
        if matches!(self.shown().get(index), Some(Slot::Folder { .. })) {
            self.activate(index);
            self.renaming = self.folder_name().map(str::to_string);
        }
    }

    /// Deletes the folder at the shown `index`, leaving its apps where it was.
    pub fn delete_folder(&mut self, index: usize) {
        if self.layout.dissolve(Pos { page: self.page, slot: index }, self.capacity) {
            self.dirty = true;
            self.selected = None;
        }
    }

    /// Takes the app at the shown `index` out of Launchpad.
    pub fn hide(&mut self, index: usize) {
        if let Some(Slot::App(id)) = self.shown().get(index).cloned() {
            self.layout.hide(&id, self.capacity);
            self.dirty = true;
            if self.folder.is_some_and(|f| !matches!(self.layout.get(f), Some(Slot::Folder { .. }))) {
                self.folder = None;
            }
            self.page = self.page.min(self.pages() - 1);
            self.selected = None;
        }
    }
}

#[cfg(test)]
#[path = "board_tests.rs"]
mod tests;
