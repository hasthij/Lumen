//! The running Dock: what is in it, how it moves, and what is drawn each frame.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::Result;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowRect, KillTimer, SetTimer};
use windows::Graphics::SizeInt32;
use windows::UI::Composition::CompositionBrush;

use super::clicks::{self, Drag, FilesTarget, Press};
use super::config::{DockConfig, DockPin};
use super::geo::{Geo, BOUNCE};
use super::items::{self, Entry, Kind, Win};
use super::launchpad::{self, Launchpad};
use super::layout::{self, Cell, Lens, Placed, Spring};
use super::overlay::Overlay;
use super::peek::Peek;
use super::previews::Previews;
use super::render::{Face, Picture, Renderer, Style};
use super::window::{self, Event};
use super::work::{Done, Job, Worker};
use super::{apps, art, capture, keys, system, Out, Shared};

/// Scale above which an item shows its large copy.
const ZOOMED: f32 = 1.02;
/// Spring speeds, per second. A spring is 95% of the way after about 4.7 / speed seconds.
const HOVER_OMEGA: f32 = 45.0;
const GROW_OMEGA: f32 = 26.0;
const SHIFT_OMEGA: f32 = 32.0;
const HIDE_OMEGA: f32 = 30.0;
/// Movements smaller than this part of a pixel (or of the whole way) cannot be seen.
const STILL_PX: f32 = 0.04;
const STILL_PART: f32 = 0.002;

const BOUNCE_SECONDS: f32 = 0.62;
const FLASH_BOUNCES: f32 = 3.0;
/// An app that shows no window by then has probably started without one.
const LAUNCH_SECONDS: f32 = 8.0;
/// A longer pause than this between frames is not animation time.
const LONGEST_FRAME: f32 = 0.05;
const WINDOWS_DELAY_MS: u32 = 60;
pub const LARGEST_TEXTURE: i32 = 256;
const LABEL_CHARS: usize = 48;
const LABEL_CACHE: usize = 64;
const PRESSED: f32 = 0.55;
/// An icon held far enough from the Dock to be taken out of it.
const OUTSIDE: f32 = 0.6;
const DOT: f32 = 4.0;

/// The window whose picture a tile shows, if it is one that does.
fn pictured(item: &Item, live: bool) -> Option<isize> {
    let shown = live && item.entry.kind == Kind::Window && !item.leaving;
    item.entry.windows.first().filter(|_| shown).map(|w| w.hwnd)
}

pub struct Item {
    pub entry: Entry,
    face: Face,
    /// 0..1 while it appears or leaves.
    pub grow: Spring,
    /// Distance from its place while the row rearranges.
    pub shift: Spring,
    /// Height above its place after it was dropped.
    pub lift: Spring,
    bounce: Option<Bounce>,
    pub leaving: bool,
    /// Key of the picture it shows.
    art: String,
}

struct Bounce {
    t: f32,
    until: f32,
    /// An app asking for attention, which shows even over a hidden Dock.
    alert: bool,
}

fn alerting(bounce: &Option<Bounce>) -> bool {
    bounce.as_ref().is_some_and(|b| b.alert)
}

struct Label {
    brush: CompositionBrush,
    w: f32,
    h: f32,
}

/// The row as it is right now.
pub struct Row {
    /// Start of the first cell at rest.
    pub start: f32,
    pub cells: Vec<Cell>,
}

impl Row {
    pub fn total(&self) -> f32 {
        layout::total(&self.cells)
    }
}

pub struct Stage {
    pub cfg: DockConfig,
    pub display: HWND,
    pub input: HWND,
    pub geo: Geo,
    pub picture: Option<Renderer>,
    pub items: Vec<Item>,
    brushes: HashMap<String, Picture>,
    asked: HashSet<String>,
    labels: HashMap<String, Label>,
    pub wins: Vec<Win>,
    recents: Vec<DockPin>,
    pub icons: Worker,
    pub watcher: Worker,
    /// A look at the windows is planned.
    windows_asked: std::cell::Cell<bool>,
    bin_full: bool,
    clock: (String, String, String),

    /// How far the magnification has grown, 0..1.
    hover: Spring,
    /// 0 magnifies as set, 1 the other way round.
    flip: Spring,
    /// Windows asks for no transparency.
    pub solid: bool,
    /// Where the mouse was last inside the Dock.
    pub cursor: f32,
    /// The mouse is over the input window, and in the visible shape of the Dock.
    over: bool,
    pub inside: bool,
    pub press: Option<Press>,
    pub drag: Option<Drag>,
    /// What letting go of the files dragged over the Dock would do.
    pub files_target: Option<FilesTarget>,
    pub files_over: bool,
    pub menu_open: bool,
    /// The item the keyboard is on, if the Dock has it.
    pub focus: Option<String>,

    hidden: Spring,
    left_at: Option<Instant>,
    covered: bool,
    pub fullscreen: bool,
    input_rect: RECT,
    /// The size of the Dock before the separator was dragged, and where the drag began.
    pub resizing: Option<(u32, f32)>,

    pub overlay: Overlay,
    /// Every press of the mouse is being sent here, for minimize buttons.
    pub watching_presses: bool,
    previews: Previews,
    /// Made when it is first opened.
    pub launchpad: Option<Launchpad>,
    /// The windows of the app under the mouse, while they are on show.
    pub peek: Option<Peek>,
    /// The item whose windows show if the mouse stays on it.
    pub peek_pending: String,
    pub still: bool,
    pub edge: system::Edges,
    last: Instant,
    pub shared: Arc<Shared>,
}

impl Stage {
    pub fn new(cfg: DockConfig, display: HWND, input: HWND, shared: Arc<Shared>) -> std::io::Result<Self> {
        let mut edge = system::Edges::new(input);
        edge.hide_taskbar(cfg.hide_taskbar);
        keys::listen(input);
        let mut s = Self {
            focus: None,
            geo: system::geometry(&cfg),
            display,
            input,
            picture: None,
            items: Vec::new(),
            brushes: HashMap::new(),
            asked: HashSet::new(),
            labels: HashMap::new(),
            wins: Vec::new(),
            recents: Vec::new(),
            icons: Worker::start("lumen-dock-icons", input, window::WM_WORKER)?,
            watcher: Worker::start("lumen-dock-windows", input, window::WM_WORKER)?,
            windows_asked: Default::default(),
            bin_full: false,
            clock: art::clock_text(),
            hover: Spring::at(0.0),
            flip: Spring::at(0.0),
            cursor: 0.0,
            over: false,
            inside: false,
            press: None,
            drag: None,
            files_target: None,
            files_over: false,
            menu_open: false,
            // Slides in from the edge.
            hidden: Spring::at(1.0),
            left_at: None,
            covered: false,
            fullscreen: false,
            input_rect: RECT::default(),
            resizing: None,
            overlay: Overlay::default(),
            watching_presses: false,
            previews: Previews::default(),
            launchpad: None,
            peek: None,
            peek_pending: String::new(),
            still: apps::reduced_motion(),
            solid: false,
            edge,
            last: Instant::now(),
            shared,
            cfg,
        };
        if !s.cfg.seeded {
            s.watcher.send(Job::TaskbarPins);
        }
        s.watcher.send(Job::Windows);
        s.watcher.send(Job::BinState);
        s.desktop_changed();
        unsafe {
            SetTimer(input, window::TIMER_SECOND, 1000, None);
            SetTimer(input, window::TIMER_COVER, window::COVER_MS, None);
        }
        Ok(s)
    }

    // ---- What is in the Dock ---------------------------------------------------------------

    /// Draws everything afresh: new monitor, new scale, or the graphics device was lost.
    fn restart_picture(&mut self) {
        self.items.clear();
        self.brushes.clear();
        self.labels.clear();
        self.asked.clear();
        // Its picture belongs to the old renderer.
        self.launchpad = None;
        self.picture = None;
        match Renderer::new(self.display) {
            Ok(p) => self.picture = Some(p),
            Err(e) => {
                crate::warn!("dock could not start drawing: {e}");
                return;
            }
        }
        if let Err(e) = self.restyle() {
            crate::warn!("dock panel could not be drawn: {e}");
        }
        self.rebuild();
    }

    fn restyle(&mut self) -> Result<()> {
        let Some(p) = self.picture.as_mut() else { return Ok(()) };
        let g = &self.geo;
        self.solid = apps::reduced_transparency();
        p.set_style(&Style {
            radius: (self.cfg.radius as f32 * g.scale).min(g.thick() / 2.0),
            tint: crate::theme::parse_hex(&self.cfg.tint).unwrap_or([0.11, 0.11, 0.12]),
            opacity: if self.solid { 1.0 } else { self.cfg.opacity as f32 / 100.0 },
            blur: self.cfg.blur && !self.solid,
            scale: g.scale,
        })?;
        Ok(())
    }

    pub fn desktop_changed(&mut self) {
        self.edge.reserve(&self.cfg);
        self.geo = system::geometry(&self.cfg);
        if self.picture.is_none() {
            window::place(self.display, self.geo.window());
            self.restart_picture();
        } else {
            self.refit();
        }
        self.launchpad_desktop_changed();
        self.check_fullscreen(true);
    }

    pub fn kinds(&self) -> Vec<Kind> {
        self.items.iter().filter(|i| !i.leaving).map(|i| i.entry.kind).collect()
    }

    /// The size or the place of the Dock changed. Everything keeps its old picture until the
    /// new one is there.
    pub fn refit(&mut self) {
        self.geo = self.geo.fit(&self.cfg, &self.kinds());
        window::place(self.display, self.geo.window());
        self.input_rect = RECT::default();
        self.draw_again();
        self.rebuild();
    }

    fn draw_again(&mut self) {
        self.brushes.clear();
        self.labels.clear();
        self.asked.clear();
        for i in &mut self.items {
            i.art.clear();
        }
        if let Err(e) = self.restyle() {
            self.lost(e);
        }
        if let Some(p) = self.picture.as_ref() {
            for i in &self.items {
                if let Err(e) = p.repaint_dot(&i.face) {
                    crate::warn!("a dock dot kept its old colour: {e}");
                }
            }
        }
    }

    pub fn set_config(&mut self, cfg: DockConfig) {
        if cfg == self.cfg {
            return;
        }
        let pad = |c: &DockConfig| {
            (c.launchpad, c.launchpad_columns, c.launchpad_rows, c.launchpad_icon_size, c.launchpad_labels, c.launchpad_blur, c.launchpad_dim, c.launchpad_animate, c.launchpad_resets)
        };
        if cfg.launchpad_resets != self.cfg.launchpad_resets {
            if let Some(pad) = self.launchpad.as_mut() {
                pad.forget();
            }
        }
        if pad(&cfg) != pad(&self.cfg) {
            self.launchpad = None;
        }
        let old = std::mem::replace(&mut self.cfg, cfg);
        let c = &self.cfg;
        self.edge.hide_taskbar(c.hide_taskbar);
        let bones = |c: &DockConfig| (c.position.clone(), c.size, c.magnify, c.magnification, c.edge_gap, c.hide_taskbar, c.reserve_space, c.autohide.clone());
        if bones(&old) != bones(c) {
            self.desktop_changed();
            return;
        }
        let look = |c: &DockConfig| (c.radius, c.tint.clone(), c.opacity, c.blur);
        if look(&old) != look(c) {
            self.draw_again();
        }
        self.rebuild();
    }

    /// Something was changed in the Dock itself.
    /// Gives an app its own picture, keeping it in the Dock first if it was not. Empty puts the
    /// original back.
    pub fn set_icon(&mut self, app: &DockPin, icon: String) {
        let same = |p: &DockPin| items::identity(p) == items::identity(app);
        match self.cfg.pinned.iter_mut().find(|p| same(p)) {
            Some(pin) => pin.icon = icon,
            None => self.cfg.pinned.push(DockPin { icon, ..app.clone() }),
        }
        self.config_changed();
    }

    pub fn config_changed(&mut self) {
        self.shared.send(Out::Config(Box::new(self.cfg.clone())));
        self.rebuild();
    }

    /// Brings the items in line with the settings and the open windows. Items that stay keep
    /// their picture and slide to their new place.
    pub fn rebuild(&mut self) {
        if self.picture.is_none() {
            return;
        }
        let first = self.items.is_empty();
        let before = self.places();
        let entries = items::build(&self.cfg, &self.wins, &self.recents);
        let mut old = std::mem::take(&mut self.items);
        let mut next: Vec<Item> = Vec::with_capacity(entries.len());
        for entry in entries {
            match old.iter().position(|i| i.entry.key == entry.key) {
                Some(i) => {
                    let mut item = old.remove(i);
                    if item.bounce.as_ref().is_some_and(|b| b.until.is_infinite()) && !entry.windows.is_empty() {
                        item.settle();
                    }
                    item.entry = entry;
                    item.leaving = false;
                    next.push(item);
                }
                None => match self.picture.as_ref().map(Renderer::add_face) {
                    Some(Ok(face)) => next.push(Item {
                        entry,
                        face,
                        grow: Spring::at(if first || self.still { 1.0 } else { 0.0 }),
                        shift: Spring::at(0.0),
                        lift: Spring::at(0.0),
                        bounce: None,
                        leaving: false,
                        art: String::new(),
                    }),
                    Some(Err(e)) => return self.lost(e),
                    None => return,
                },
            }
        }
        // What is gone shrinks away next to the item it stood behind.
        for mut item in old {
            if self.still {
                self.drop_face(&item);
                continue;
            }
            item.leaving = true;
            let ahead = before.iter().position(|(k, _)| *k == item.entry.key).unwrap_or(0);
            let at = before[..ahead].iter().rev().find_map(|(k, _)| next.iter().position(|i| i.entry.key == *k)).map_or(0, |i| i + 1);
            next.insert(at, item);
        }
        self.items = next;
        let fitted = self.geo.fit(&self.cfg, &self.kinds());
        if fitted != self.geo {
            self.geo = fitted;
            self.draw_again();
        }
        self.paint_items();
        self.settle_places(&before);
        self.peek_refresh();
    }

    /// Where every item is now, to slide from there after a change.
    pub fn places(&self) -> Vec<(String, f32)> {
        let row = self.row();
        layout::rest(&row.cells).iter().zip(&self.items).map(|(r, i)| (i.entry.key.clone(), row.start + r.0 + i.shift.pos)).collect()
    }

    /// Starts each item from where it was, so a change of order is a movement and not a jump.
    pub fn settle_places(&mut self, before: &[(String, f32)]) {
        // Only the order moves items by hand; growing neighbours push them smoothly already.
        let common: Vec<&String> = before.iter().map(|(k, _)| k).filter(|k| self.items.iter().any(|i| i.entry.key == **k)).collect();
        let now: Vec<&String> = self.items.iter().map(|i| &i.entry.key).filter(|k| before.iter().any(|(b, _)| b == *k)).collect();
        if common == now || self.still {
            return;
        }
        let after = self.places();
        for (key, place) in after {
            if let (Some((_, was)), Some(item)) = (before.iter().find(|(k, _)| *k == key), self.items.iter_mut().find(|i| i.entry.key == key)) {
                item.shift.pos += was - place;
            }
        }
    }

    fn drop_face(&self, item: &Item) {
        if let Some(Err(e)) = self.picture.as_ref().map(|p| p.remove_face(&item.face)) {
            crate::warn!("dock item could not be removed: {e}");
        }
    }

    fn art_key(&self, e: &Entry) -> String {
        match e.kind {
            Kind::Start => "#start".into(),
            Kind::Search => "#search".into(),
            Kind::Launchpad => "#launchpad".into(),
            Kind::Tray => "#tray".into(),
            Kind::Separator => "#separator".into(),
            Kind::Bin => format!("#bin:{}", self.bin_full),
            Kind::Clock => format!("#clock:{:?}", self.clock),
            Kind::App => format!("app:{}|{}", items::identity(&e.app), e.app.icon),
            Kind::Window => format!("window:{}|{}", items::identity(&e.app), e.app.icon),
            Kind::File | Kind::Downloads => e.key.clone(),
        }
    }

    /// Gives every item its picture, asking the workers for those that are not there yet.
    fn paint_items(&mut self) {
        for i in 0..self.items.len() {
            let entry = self.items[i].entry.clone();
            let key = self.art_key(&entry);
            if self.items[i].art == key {
                continue;
            }
            if !self.brushes.contains_key(&key) {
                match self.own_art(&entry) {
                    Some(Ok(b)) => {
                        if entry.kind == Kind::Clock {
                            self.brushes.retain(|k, _| !k.starts_with("#clock"));
                        }
                        self.brushes.insert(key.clone(), b);
                    }
                    Some(Err(e)) => return self.lost(e),
                    None => {
                        self.ask_icon(&entry, key);
                        continue;
                    }
                }
            }
            let item = &mut self.items[i];
            if let Err(e) = item.face.paint(&self.brushes[&key]) {
                return self.lost(e);
            }
            item.art = key;
        }
    }

    /// The largest size of an item, relative to its size at rest.
    fn zoom(&self) -> f32 {
        if self.cfg.magnify {
            self.cfg.magnification as f32 / 100.0
        } else {
            1.0
        }
    }

    /// The items the Dock draws itself.
    fn own_art(&self, e: &Entry) -> Option<Result<Picture>> {
        let p = self.picture.as_ref()?;
        let (along, across) = self.geo.picture(e.kind);
        let (w, h) = if self.geo.upright() { (across, along) } else { (along, across) };
        let (iw, ih) = (w as i32, h as i32);
        let zoom = self.zoom();
        Some(match e.kind {
            Kind::Start => p.icon(iw, ih, zoom, &|pen| pen.start(w)),
            Kind::Search => p.icon(iw, ih, zoom, &|pen| pen.search(w)),
            Kind::Launchpad => p.icon(iw, ih, zoom, &|pen| pen.launchpad(w, p.ink() == crate::look::ink(false))),
            Kind::Tray => p.icon(iw, ih, zoom, &|pen| pen.tray(w)),
            Kind::Separator => p.picture(iw, ih, &|pen| pen.separator(w, h, !self.geo.upright(), p.ink())).map(Picture::flat),
            Kind::Clock => p.icon(iw, ih, zoom, &|pen| pen.clock(w, h, &self.clock)),
            _ => return None,
        })
    }

    fn ask_icon(&mut self, e: &Entry, key: String) {
        if !self.asked.insert(key.clone()) {
            return;
        }
        if missing(&e.app.target) && e.windows.is_empty() && e.app.icon.is_empty() {
            let Some(p) = self.picture.as_ref() else { return };
            let side = self.geo.icon;
            match p.icon(side as i32, side as i32, self.zoom(), &|pen| pen.letter("?", side)) {
                Ok(b) => {
                    self.brushes.insert(key, b);
                    self.paint_items();
                }
                Err(err) => self.lost(err),
            }
            return;
        }
        let px = ((self.geo.icon * self.zoom().max(2.0)).ceil() as i32).min(LARGEST_TEXTURE);
        if e.kind == Kind::Bin {
            return self.icons.send(Job::BinIcon { key, full: self.bin_full, px });
        }
        let mut targets = vec![e.app.icon.clone(), e.app.target.clone()];
        if !e.app.aumid.is_empty() {
            targets.push(format!("{}{}", crate::launcher::shell::APPS_FOLDER, e.app.aumid));
        }
        targets.push(e.app.exe.clone());
        self.icons.send(Job::Icon { key, targets, hwnd: e.windows.first().map_or(0, |w| w.hwnd), px });
    }

    pub fn worker_done(&mut self) {
        let done: Vec<Done> = self.icons.finished().into_iter().chain(self.watcher.finished()).collect();
        for d in done {
            match d {
                Done::Icon { key, pixels } => {
                    if let Some(id) = key.strip_prefix(launchpad::ICON_KEY) {
                        self.launchpad_icon(id, pixels);
                        continue;
                    }
                    let Some(p) = self.picture.as_ref() else { continue };
                    let side = self.geo.icon;
                    let zoom = self.zoom();
                    let name = self.items.iter().find(|i| self.art_key(&i.entry) == key).map(|i| i.entry.name.clone()).unwrap_or_default();
                    let window = key.starts_with("window:");
                    let brush = match &pixels {
                        Some(px) if window => p.icon(side as i32, side as i32, zoom, &|pen| pen.window_tile(px, side)),
                        Some(px) => p.icon(side as i32, side as i32, zoom, &|pen| pen.pixels(px, side, side)),
                        None => p.icon(side as i32, side as i32, zoom, &|pen| pen.letter(&name, side)),
                    };
                    match brush {
                        Ok(b) => {
                            self.brushes.insert(key, b);
                            self.paint_items();
                        }
                        Err(e) => return self.lost(e),
                    }
                }
                Done::BinState { full } => {
                    if full != self.bin_full {
                        self.bin_full = full;
                        self.paint_items();
                    }
                }
                Done::Windows(wins) => self.windows_changed(wins),
                Done::TaskbarPins(pins) => {
                    self.cfg.seeded = true;
                    if self.cfg.pinned.is_empty() {
                        self.cfg.pinned = pins;
                    }
                    self.config_changed();
                }
                Done::Resolved { path, slot, app } => self.keep(path, slot, app),
                Done::IconPicked { app, path: Some(path) } => self.set_icon(&app, path),
                Done::IconPicked { path: None, .. } => {}
            }
        }
    }

    fn windows_changed(&mut self, wins: Vec<Win>) {
        for w in &self.wins {
            let gone = !wins.iter().any(|n| items::identity(&n.app) == items::identity(&w.app));
            if gone {
                items::remember(&mut self.recents, &w.app);
            }
        }
        self.overlay.watch(&wins);
        if wins != self.wins {
            self.wins = wins;
            // The item in the hand must not be moved away under it.
            if self.drag.is_none() {
                self.rebuild();
            }
        }
        self.check_covered();
    }

    // ---- Seconds and events ----------------------------------------------------------------

    /// Looks at the windows again shortly. A request already waiting keeps its time: setting the
    /// timer anew for each one would put it off for ever while some window keeps renaming itself.
    pub fn ask_windows(&self) {
        if self.windows_asked.replace(true) {
            return;
        }
        if unsafe { SetTimer(self.input, window::TIMER_WINDOWS, WINDOWS_DELAY_MS, None) } == 0 {
            self.windows_asked.set(false);
            crate::warn!("dock could not plan a look at the windows: {}", windows::core::Error::from_win32());
        }
    }

    pub fn timer(&mut self, id: usize) {
        unsafe {
            if ![window::TIMER_SECOND, window::TIMER_COVER, window::TIMER_DRAG].contains(&id) {
                let _ = KillTimer(self.input, id);
            }
        }
        match id {
            window::TIMER_WINDOWS => {
                self.windows_asked.set(false);
                self.watcher.send(Job::Windows);
            }
            window::TIMER_HOLD => self.held_long(),
            window::TIMER_PEEK => self.peek_open(),
            window::TIMER_PEEK_CLOSE => self.peek_close_if_away(),
            window::TIMER_KEYBOARD => self.leave_keyboard(),
            window::TIMER_DRAG => self.watch_escape(),
            window::TIMER_DESKTOP => {
                self.still = apps::reduced_motion();
                if apps::reduced_transparency() != self.solid {
                    if let Err(e) = self.restyle() {
                        self.lost(e);
                    }
                }
                if system::geometry(&self.cfg).fit(&self.cfg, &self.kinds()) != self.geo {
                    self.desktop_changed();
                }
            }
            window::TIMER_TASKBAR => {
                window::watch_explorer();
                self.edge.forget();
                self.edge.hide_taskbar(self.cfg.hide_taskbar);
                self.desktop_changed();
            }
            window::TIMER_SPRING_OPEN => self.spring_open(),
            window::TIMER_SECOND => self.second(),
            window::TIMER_DISARM => self.overlay.disarm(),
            window::TIMER_COVER if !self.fullscreen => self.check_covered(),
            _ => {}
        }
    }

    fn second(&mut self) {
        // Settings and Windows' own animation switch decide this; both may have changed.
        self.watch_presses();
        if let Some(e) = self.picture.as_ref().and_then(|p| p.removed()) {
            return self.lost(e);
        }
        if self.picture.is_none() {
            self.restart_picture();
        }
        self.check_fullscreen(false);
        if self.fullscreen {
            return;
        }
        let clock = art::clock_text();
        if clock != self.clock {
            self.clock = clock;
            self.paint_items();
            // Windows tells nobody when the bin fills up.
            self.watcher.send(Job::BinState);
        }
        // Where the window in front is, in case something else minimizes it.
        if let Some(w) = self.wins.iter().find(|w| apps::in_front(w.hwnd)) {
            self.overlay.note(w.hwnd);
        }
        self.edge.keep_hidden(&self.cfg);
        self.check_covered();
    }

    /// Nothing of the Dock is on screen, or runs, while a game or a video has the whole screen.
    pub fn check_fullscreen(&mut self, force: bool) {
        // Offscreen the windows stay hidden, and a game in front does not stop the drawing.
        if self.shared.offscreen {
            return;
        }
        let full = crate::fullscreen::any();
        if full == self.fullscreen && !force {
            return;
        }
        self.fullscreen = full;
        window::show(self.display, !full);
        window::show(self.input, !full);
        // A game must not be slowed by every move of the mouse arriving here too.
        self.watch_presses();
        self.previews.show(!full);
        if full {
            self.hide_launchpad();
            self.peek_close();
            self.over = false;
            self.overlay.close();
        } else {
            self.ask_windows();
        }
    }

    /// For smart hiding: is a window lying where the Dock is?
    pub fn check_covered(&mut self) {
        if self.cfg.autohide != "smart" {
            self.covered = false;
            return;
        }
        let g = &self.geo;
        let row = self.row();
        let area = g.screen(row.start - g.pad_ends, g.floor, row.total() + 2.0 * g.pad_ends, g.thick());
        self.covered = self.wins.iter().any(|w| apps::covers(w.hwnd, &area));
    }

    pub fn flash(&mut self, hwnd: isize) {
        if !self.cfg.bounce || self.still {
            return;
        }
        if let Some(i) = self.items.iter_mut().find(|i| i.entry.windows.iter().any(|w| w.hwnd == hwnd)) {
            if i.bounce.is_none() {
                i.bounce = Some(Bounce { t: 0.0, until: FLASH_BOUNCES * BOUNCE_SECONDS, alert: true });
            }
        }
    }

    /// Puts an item in front of its neighbours.
    pub fn raise(&mut self, i: usize) {
        if let Some(Err(e)) = self.picture.as_ref().map(|p| p.raise_face(&self.items[i].face)) {
            self.lost(e);
        }
    }

    /// Bounces an app until its window is there.
    pub fn bounce_launch(&mut self, key: &str) {
        if !self.cfg.bounce || self.still {
            return;
        }
        if let Some(i) = self.items.iter_mut().find(|i| i.entry.key == key) {
            i.bounce = Some(Bounce { t: 0.0, until: f32::INFINITY, alert: false });
        }
    }

    pub fn mouse(&mut self, over: bool) {
        self.over = over;
    }

    pub fn lost(&mut self, e: windows::core::Error) {
        crate::warn!("dock drawing stopped, starting again: {e}");
        self.items.clear();
        self.brushes.clear();
        self.labels.clear();
        self.asked.clear();
        // Built again on the next second.
        self.launchpad = None;
        self.picture = None;
        self.previews.close();
        self.peek_close();
    }

    // ---- Every frame -----------------------------------------------------------------------

    pub fn row(&self) -> Row {
        let cells: Vec<Cell> = self.items.iter().map(|i| Cell { len: self.geo.cell(i.entry.kind), grow: i.grow.pos }).collect();
        let start = (self.geo.length() - layout::total(&cells)) / 2.0;
        // Whole pixels at rest; while something grows, rounding would make the row tremble.
        let growing = self.items.iter().any(|i| i.grow.pos != 1.0);
        Row { start: if growing { start } else { start.round() }, cells }
    }

    /// The item under a place along the Dock. Magnification stretches around the mouse, so the
    /// row at rest already gives the right answer.
    pub fn item_at(&self, u: f32) -> Option<usize> {
        let row = self.row();
        layout::hit(&row.cells, u - row.start).filter(|&i| !self.items[i].leaving)
    }

    fn extra(&self) -> f32 {
        magnified(self.cfg.magnify, self.cfg.magnification, self.flip.pos)
    }

    fn lens(&self, row: &Row) -> Lens {
        Lens { cursor: (self.cursor - row.start).clamp(0.0, row.total()), extra: self.extra() * self.hover.pos, reach: self.geo.reach() }
    }

    fn hiding(&self) -> bool {
        match self.cfg.autohide.as_str() {
            "on" => true,
            "smart" => self.covered,
            _ => false,
        }
    }

    pub fn busy_with_user(&self) -> bool {
        self.press.is_some() || self.drag.is_some() || self.menu_open || self.files_over || self.resizing.is_some()
    }

    /// Moves everything on by one frame. True while something is still moving.
    pub fn frame(&mut self) -> bool {
        let now = Instant::now();
        let dt = (now - self.last).as_secs_f32().min(LONGEST_FRAME);
        self.last = now;
        if self.fullscreen || self.picture.is_none() {
            return false;
        }
        let pad = self.launchpad_frame(dt);
        let moving = self.advance(dt);
        let place = self.input_area();
        if place != self.input_rect {
            self.input_rect = place;
            window::place(self.input, place);
        }
        if let Err(e) = self.draw() {
            self.lost(e);
            return false;
        }
        let effect = self.overlay.frame(now);
        moving || effect || pad
    }

    /// Puts the Dock where it rests, without the way in.
    pub fn hold_still(&mut self) {
        self.still = true;
        self.hidden = Spring::at(0.0);
        for item in &mut self.items {
            item.grow = Spring::at(1.0);
        }
    }

    /// The drawing window's picture as `(width, height, premultiplied BGRA)`.
    pub fn shot(&self, pump: &dyn Fn()) -> Result<(u32, u32, Vec<u8>)> {
        let p = self.picture.as_ref().ok_or_else(windows::core::Error::from_win32)?;
        let mut area = RECT::default();
        unsafe { GetWindowRect(self.display, &mut area)? };
        let size = SizeInt32 { Width: area.right - area.left, Height: area.bottom - area.top };
        let pixels = capture::pixels(&p.scene(size)?, size, pump)?;
        Ok((size.Width as u32, size.Height as u32, pixels))
    }

    /// For a Dock going to sleep.
    pub fn trim(&self) {
        if let Some(p) = &self.picture {
            p.trim();
        }
    }

    /// The first frame after a pause must not count the pause as animation time.
    pub fn wake(&mut self) {
        self.last = Instant::now() - Duration::from_millis(4);
    }

    fn advance(&mut self, dt: f32) -> bool {
        let mut at = POINT::default();
        // Fails only while the secure desktop is up; the mouse is then nowhere near.
        let known = unsafe { GetCursorPos(&mut at) }.is_ok();
        let (mut u, v) = self.geo.on_edge(at.x, at.y);
        let row = self.row();
        let lens = self.lens(&row);
        // The keyboard stands where the mouse would, over the middle of its item.
        let focused = self.focus.as_ref().and_then(|k| self.index_of(k)).map(|i| {
            let r = layout::rest(&row.cells)[i];
            row.start + (r.0 + r.1) / 2.0
        });
        let g = self.geo;
        // The animation speed the user chose. A launch bounce keeps its own time.
        let pace = dt * self.cfg.speed as f32 / 100.0;
        let hidden_part = g.hide_distance() * self.hidden.pos;
        let along = (row.start + lens.map(0.0) - g.pad_ends)..(row.start + lens.map(row.total()) + g.pad_ends);
        let top = if self.hover.pos > 0.0 { g.icon_floor() + g.icon * (1.0 + lens.extra) + g.pad_high } else { g.floor + g.thick() };
        let height = (top - hidden_part).max(g.base + g.wake());
        self.inside = known && (self.over || self.files_over) && along.contains(&u) && v <= height;
        if let Some(center) = focused {
            u = center;
            self.inside = true;
        }
        // A moving mouse is worth a next frame, which also keeps the pace of the screen instead
        // of that of the mouse.
        let mut moving = self.inside && self.cursor != u;
        if self.inside {
            self.cursor = u;
        }
        moving |= self.move_drag(at, u, v);
        let flip_to = if self.inside && clicks::magnify_keys_held() { 1.0 } else { 0.0 };
        if self.still {
            self.flip = Spring::at(flip_to);
        }
        moving |= self.flip.step(flip_to, HOVER_OMEGA, pace, STILL_PART);
        let hover_to = if self.inside && self.drag.is_none() && self.resizing.is_none() { 1.0 } else { 0.0 };
        if self.still {
            self.hover = Spring::at(hover_to);
        }
        moving |= self.hover.step(hover_to, HOVER_OMEGA, pace, STILL_PART);

        let hide = self.should_hide();
        let hide_to = if hide { 1.0 } else { 0.0 };
        if self.still {
            self.hidden = Spring::at(hide_to);
        }
        moving |= self.hidden.step(hide_to, HIDE_OMEGA, pace, STILL_PART);

        let out = self.drag.as_ref().filter(|d| d.out).map(|d| d.key.clone());
        for i in &mut self.items {
            let gone = i.leaving || out.as_ref() == Some(&i.entry.key);
            moving |= i.grow.step(if gone { 0.0 } else { 1.0 }, GROW_OMEGA, pace, STILL_PART);
            moving |= i.shift.step(0.0, SHIFT_OMEGA, pace, STILL_PX);
            moving |= i.lift.step(0.0, SHIFT_OMEGA, pace, STILL_PX);
            if let Some(b) = i.bounce.as_mut() {
                moving = true;
                b.t += dt;
                if b.until.is_infinite() && b.t > LAUNCH_SECONDS {
                    i.settle();
                }
                if i.bounce.as_ref().is_some_and(|b| b.t >= b.until) {
                    i.bounce = None;
                }
            }
        }
        for i in self.items.iter().filter(|i| i.leaving && i.grow.pos <= 0.0) {
            self.drop_face(i);
        }
        self.items.retain(|i| !i.leaving || i.grow.pos > 0.0);
        moving
    }

    fn should_hide(&mut self) -> bool {
        if !self.hiding() || self.inside || self.peek.is_some() || self.busy_with_user() || self.items.iter().any(|i| alerting(&i.bounce)) {
            self.left_at = None;
            return false;
        }
        let delay = Duration::from_millis(self.cfg.hide_delay_ms as u64);
        // Already out of sight, or on its way: no second delay.
        if self.hidden.pos > 0.0 && self.left_at.is_none() {
            return true;
        }
        let since = *self.left_at.get_or_insert_with(|| {
            unsafe {
                SetTimer(self.input, window::TIMER_HIDE, self.cfg.hide_delay_ms.max(1) + 1, None);
            }
            Instant::now()
        });
        since.elapsed() >= delay
    }

    /// The part of the screen in which the Dock takes the mouse.
    fn input_area(&self) -> RECT {
        let g = &self.geo;
        // Where the row is going, not where it is: this window should move once, not each frame.
        let total: f32 = self.items.iter().filter(|i| !i.leaving).map(|i| g.cell(i.entry.kind)).sum();
        let start = ((g.length() - total) / 2.0).round();
        let (mut from, mut to) = (start - g.pad_ends, start + total + g.pad_ends);
        let mut top = g.floor + g.thick();
        if self.inside {
            let spread = (self.extra() / 2.0 * g.reach()).ceil();
            from -= spread;
            to += spread;
            top = (g.icon_floor() + g.icon * (1.0 + self.extra()) + g.pad_high).ceil();
        } else if self.hiding() && !self.busy_with_user() && (self.hidden.pos > 0.0 || self.left_at.is_some_and(|t| t.elapsed().as_millis() >= self.cfg.hide_delay_ms as u128)) {
            top = g.base + g.wake();
        }
        g.screen(from, g.base, to - from, top - g.base)
    }

    /// One frame of magnification with the mouse `part` of the way along the row, whatever the
    /// real mouse does: what `dock_frame_cost` times.
    #[cfg(test)]
    pub fn draw_hovered(&mut self, part: f32) -> Result<()> {
        let row = self.row();
        self.hover = Spring::at(1.0);
        self.cursor = row.start + row.total() * part;
        self.draw()
    }

    fn draw(&mut self) -> Result<()> {
        let row = self.row();
        let lens = self.lens(&row);
        let placed = layout::place(&row.cells, &lens);
        let total = row.total();
        let g = self.geo;
        let resting = self.hover.pos == 0.0;
        let from = row.start + lens.map(0.0) - g.pad_ends;
        let to = row.start + lens.map(total) + g.pad_ends;
        let pressed = self.press.as_ref().filter(|_| self.drag.is_none()).map(|p| p.key.clone());
        let dragged = self.drag.as_ref().map(|d| (d.key.clone(), d.u, d.v, if d.out { OUTSIDE } else { 1.0 }));
        let dot = (DOT * g.scale).round();
        let Some(p) = self.picture.as_mut() else { return Ok(()) };

        let (dx, dy) = g.towards_edge(g.hide_distance() * self.hidden.pos);
        p.slide(dx, dy)?;
        let panel = g.rect(from, g.floor, to - from, g.thick());
        p.set_panel(panel)?;

        // Minimized windows show their picture, with the app's icon as a badge.
        let live = !self.shared.offscreen && !self.fullscreen;
        let (area, owner) = (g.window(), self.display);
        self.previews.begin();

        for (item, at) in self.items.iter_mut().zip(&placed) {
            let (along, across) = g.picture(item.entry.kind);
            let center = row.start + at.center() + item.shift.pos;
            let grow = item.grow.pos;
            let jump = item.bounce.as_ref().map_or(0.0, |b| layout::bounce(b.t, BOUNCE_SECONDS) * BOUNCE * g.icon);
            let (w, h, v) = if item.entry.kind == Kind::Separator {
                (along, across * grow, g.floor + (g.thick() - across * grow) / 2.0)
            } else {
                (along * at.scale, across * at.scale, g.icon_floor() + jump + item.lift.pos)
            };
            let mut u = center - w / 2.0;
            if resting && item.entry.kind == Kind::Separator {
                u = u.round();
            }
            let held = dragged.as_ref().filter(|d| d.0 == item.entry.key);
            if let Some(&(_, du, dv, shade)) = held {
                let size = 1.0 + lens.extra;
                item.face.zoom(size > ZOOMED)?;
                let tile = g.rect(du - along * size / 2.0, dv - across * size / 2.0, along * size, across * size);
                item.face.icon.place(self.previews.dress(owner, area, pictured(item, live), tile, (dx, dy)))?;
                item.face.icon.fade(if item.face.painted() { shade } else { 0.0 })?;
                item.face.dot.fade(0.0)?;
                continue;
            }
            item.face.zoom(at.scale > ZOOMED)?;
            item.face.icon.place(self.previews.dress(owner, area, pictured(item, live), g.rect(u, v, w, h), (dx, dy)))?;
            let seen = item.face.painted();
            let shade = if pressed.as_ref() == Some(&item.entry.key) { PRESSED } else { 1.0 };
            item.face.icon.fade(if seen { shade * (grow * 1.5).min(1.0) } else { 0.0 })?;

            let running = self.cfg.indicators && item.entry.kind == Kind::App && !item.entry.windows.is_empty() && seen;
            let mut du = center - dot / 2.0;
            if resting {
                du = du.round();
            }
            item.face.dot.place(g.rect(du, g.floor + ((g.pad_low - dot) / 2.0).round(), dot, dot))?;
            item.face.dot.fade(if running { 0.85 * grow } else { 0.0 })?;
        }
        self.previews.end();
        self.draw_label(&row, &placed)
    }

    fn draw_label(&mut self, row: &Row, placed: &[Placed]) -> Result<()> {
        let hovered = if self.inside || self.hover.pos > 0.0 { self.item_at(self.cursor) } else { None };
        let item = hovered.map(|i| (i, &self.items[i]));
        let text = match (&self.files_target, item) {
            // The pane of windows stands where the name would.
            _ if self.peek.is_some() => String::new(),
            (Some(t), _) => self.hint(t),
            (_, Some((_, i))) if i.entry.kind == Kind::Clock => self.clock.2.clone(),
            (_, Some((_, i))) => i.entry.name.clone(),
            _ => String::new(),
        };
        let g = self.geo;
        // Dragged out far enough: letting go takes it off the Dock, and the label says so.
        let removing = self.drag.as_ref().filter(|d| d.out).map(|d| (REMOVE_LABEL.to_owned(), d.u, d.v + g.icon / 2.0 + 8.0 * g.scale, 1.0));
        let quiet = self.drag.is_some() || self.menu_open || !self.cfg.labels && !self.files_over;
        let named = item.filter(|_| !quiet && !text.is_empty()).map(|(i, item)| {
            let center = row.start + placed[i].center() + item.shift.pos;
            (shorten(&text), center, g.icon_floor() + g.icon * placed[i].scale + 8.0 * g.scale, self.hover.pos)
        });
        let Some(p) = self.picture.as_mut() else { return Ok(()) };
        let Some((text, center, v, fade)) = removing.or(named) else {
            return p.label.fade(0.0);
        };
        if !self.labels.contains_key(&text) {
            if self.labels.len() >= LABEL_CACHE {
                self.labels.clear();
            }
            let (w, h) = p.art().label_size(&text, g.scale)?;
            let brush = p.picture(w, h, &|pen| pen.label(&text, w as f32, h as f32, g.scale))?;
            self.labels.insert(text.clone(), Label { brush, w: w as f32, h: h as f32 });
        }
        let label = &self.labels[&text];
        p.label.paint(&label.brush)?;
        let (along, across) = if g.upright() { (label.h, label.w) } else { (label.w, label.h) };
        let u = (center - along / 2.0).round().clamp(0.0, (g.length() - along).max(0.0));
        p.label.place(g.rect(u, v.round(), along, across))?;
        p.label.fade(fade)
    }

    /// Where a window goes when it is minimized: its icon, on the screen.
    pub fn slot_of(&self, hwnd: isize) -> Option<RECT> {
        let row = self.row();
        let own = self.items.iter().position(|i| i.entry.kind == Kind::Window && i.entry.windows.iter().any(|w| w.hwnd == hwnd));
        let i = own.or_else(|| self.items.iter().position(|i| i.entry.kind == Kind::App && i.entry.windows.iter().any(|w| w.hwnd == hwnd)))?;
        // New tiles are still growing and old ones shrinking: aim for where it will be.
        let cells: Vec<Cell> = row.cells.iter().zip(&self.items).map(|(c, i)| Cell { grow: if i.leaving { 0.0 } else { 1.0 }, ..*c }).collect();
        let row = Row { start: (self.geo.length() - layout::total(&cells)) / 2.0, cells };
        let placed = layout::place(&row.cells, &self.lens(&row));
        let center = row.start + placed[i].center();
        let g = &self.geo;
        Some(g.screen(center - g.icon / 2.0, g.icon_floor(), g.icon, g.icon))
    }

    pub fn handle(&mut self, e: Event) {
        match e {
            Event::Mouse => {
                self.leave_keyboard();
                self.mouse(true);
                self.peek_follow();
            }
            Event::MouseLeft => {
                self.mouse(false);
                self.peek_left();
            }
            Event::PeekMouse => self.peek_mouse(),
            Event::PeekLeft => self.peek_left_pane(),
            Event::PeekUp(b) => self.peek_up(b),
            Event::Down(b) => self.down(b),
            Event::Up(b) => self.up(b),
            Event::CaptureLost => self.capture_lost(),
            Event::Worker => self.worker_done(),
            Event::Config => {
                if let Some(cfg) = self.shared.take_config() {
                    self.set_config(cfg);
                }
            }
            Event::Timer(id) => self.timer(id),
            Event::Windows => self.ask_windows(),
            Event::Flash(h) => self.flash(h),
            // Only a window whose button was seen pressed flies: any other has Windows' own
            // animation running, and a picture flown in on top of it would twitch.
            Event::Minimized(h) => {
                self.minimized_elsewhere(h);
                self.ask_windows();
            }
            Event::PressedAnywhere => self.pressed_anywhere(),
            Event::ReleasedAnywhere => self.released_anywhere(),
            Event::Restored(h) => {
                self.overlay.opened_elsewhere(h);
                self.ask_windows();
            }
            Event::Moved => {
                self.leave_keyboard();
                self.check_fullscreen(false);
                self.ask_windows();
            }
            Event::Files => self.files_moved(),
            Event::FilesLeft => self.files_left(),
            Event::FilesDropped => self.files_dropped(),
            Event::Hotkey(id) => self.hotkey(id),
            Event::Launchpad => self.toggle_launchpad(),
            Event::Apps => self.launchpad_apps(),
            Event::LaunchFailed => self.launch_failed(),
            Event::Pad(pad) => self.launchpad_pad(pad),
            Event::Quit => {}
        }
    }
}

impl Item {
    /// Lets a bouncing icon come down instead of stopping in the air.
    fn settle(&mut self) {
        if let Some(b) = self.bounce.as_mut() {
            b.until = (b.t / BOUNCE_SECONDS).ceil() * BOUNCE_SECONDS;
        }
    }
}

/// A program or folder on a disk that is not there any more.
fn missing(target: &str) -> bool {
    let path = std::path::Path::new(target);
    // Network paths are not asked about: a dead share would hold the Dock up.
    path.is_absolute() && !target.starts_with(r"\\") && !path.exists()
}

const REMOVE_LABEL: &str = "Remove";

/// How much larger than at rest the icon under the mouse gets. `flip` runs from 0 (as set) to 1
/// (the other way round, while Ctrl+Shift is held).
fn magnified(on: bool, percent: u32, flip: f32) -> f32 {
    let full = percent as f32 / 100.0 - 1.0;
    let (from, to) = if on { (full, 0.0) } else { (0.0, full) };
    from + (to - from) * flip
}

fn shorten(s: &str) -> String {
    if s.chars().count() <= LABEL_CHARS {
        return s.to_string();
    }
    s.chars().take(LABEL_CHARS - 1).chain(['…']).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_attention_bounce_shows_over_a_hidden_dock() {
        assert!(alerting(&Some(Bounce { t: 0.0, until: 1.0, alert: true })));
        assert!(!alerting(&Some(Bounce { t: 0.0, until: f32::INFINITY, alert: false })));
        assert!(!alerting(&None));
    }

    #[test]
    fn held_keys_turn_magnification_the_other_way() {
        assert_eq!(magnified(true, 200, 0.0), 1.0);
        assert_eq!(magnified(true, 200, 1.0), 0.0);
        assert_eq!(magnified(false, 200, 0.0), 0.0);
        assert_eq!(magnified(false, 150, 1.0), 0.5);
    }

    #[test]
    fn only_absent_disk_paths_count_as_missing() {
        assert!(missing(r"C:\no\such\program.exe"));
        assert!(!missing(r"shell:AppsFolder\Some.App!App"));
        assert!(!missing(""));
        assert!(!missing(r"\\server\share\x.exe"));
    }

    #[test]
    fn long_names_are_cut_by_characters_not_bytes() {
        assert_eq!(shorten("Brave"), "Brave");
        let long = "ü".repeat(80);
        let s = shorten(&long);
        assert_eq!(s.chars().count(), LABEL_CHARS);
        assert!(s.ends_with('…'));
    }
}
