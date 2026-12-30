//! The windows of the app under the mouse: a pane beside its icon with a live picture of each.
//!
//! The pictures are the windows' own DWM thumbnails, as on the Dock's tiles, so nothing is
//! captured while the pane is open and nothing at all is kept once it is closed.

use windows::core::Result;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, IsWindow, KillTimer, SetTimer};

use super::geo::Edge;
use super::items::Kind;
use super::previews::Previews;
use super::render::Rect;
use super::stage::Stage;
use super::window::{self, Button};
use super::apps;
use crate::gfx::{Fonts, LayeredSurface};
use crate::rainmeter::skin::{Item, Rgba, Scene, TextStyle};
use crate::look::Look;

// All in 96-DPI units.
const CARD: f32 = 200.0;
const PICTURE_H: f32 = 118.0;
const TITLE_H: f32 = 24.0;
const PAD: f32 = 8.0;
/// Between the pane and the icon it belongs to.
const GAP: f32 = 10.0;
const CLOSE: f32 = 18.0;
/// The most windows one pane shows; the most recently used come first.
const MAX_CARDS: usize = 8;
const TEXT_SIZE: f32 = 12.0;
const HOVER: Rgba = [1.0, 1.0, 1.0, 0.10];
const INK: Rgba = [0.96, 0.96, 0.97, 1.0];
const EDGE_INK: Rgba = [1.0, 1.0, 1.0, 0.16];
const CLOSE_FILL: Rgba = [0.85, 0.22, 0.2, 1.0];
/// The least the pane covers what is behind it, so titles stay readable.
const MIN_ALPHA: f32 = 0.6;
/// How long the mouse rests on an app before its windows show.
const OPEN_MS: u32 = 450;
/// Time to get from the icon to the pane, or back, before it closes.
const CLOSE_MS: u32 = 300;
const BLUR: u32 = 20;
const SATURATION: u32 = 140;

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub hwnd: isize,
    pub title: String,
}

/// What lies under the mouse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    Card(usize),
    Close(usize),
}

/// The pane's size and its cards, in screen pixels relative to the pane.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub width: i32,
    pub height: i32,
    pub cards: Vec<Rect>,
    scale: f32,
}

/// Cards in a row, or in a column beside an upright Dock, shrunk until all fit on `screen`.
pub fn layout(count: usize, column: bool, screen: (i32, i32), scale: f32) -> Layout {
    let n = count.max(1) as f32;
    let room = if column { screen.1 } else { screen.0 } as f32 / scale - 2.0 * PAD;
    let step = if column { TITLE_H + PICTURE_H } else { CARD };
    // Titles keep their size; only the pictures and widths shrink.
    let fixed = if column { n * TITLE_H } else { 0.0 };
    let shrink = ((room - PAD * (n - 1.0) - fixed) / (n * step - fixed)).clamp(0.1, 1.0);
    let (w, h) = ((CARD * shrink * scale).floor(), ((TITLE_H + PICTURE_H * shrink) * scale).floor());
    let pad = (PAD * scale).round();
    let cards: Vec<Rect> = (0..count)
        .map(|i| {
            let i = i as f32;
            let (x, y) = if column { (pad, pad + i * (h + pad)) } else { (pad + i * (w + pad), pad) };
            Rect::new(x, y, w, h)
        })
        .collect();
    let right = cards.last().map_or(pad, |c| c.x + c.w) + pad;
    let bottom = cards.last().map_or(pad, |c| c.y + c.h) + pad;
    Layout { width: right as i32, height: bottom as i32, cards, scale }
}

impl Layout {
    fn picture(&self, card: usize) -> Rect {
        let c = self.cards[card];
        let top = (TITLE_H * self.scale).round();
        Rect::new(c.x, c.y + top, c.w, c.h - top)
    }

    fn close_button(&self, card: usize) -> Rect {
        let c = self.cards[card];
        let side = (CLOSE * self.scale).round();
        Rect::new(c.x + c.w - side - 3.0 * self.scale, c.y + 3.0 * self.scale, side, side)
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        let inside = |r: Rect| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h;
        let card = self.cards.iter().position(|&c| inside(c))?;
        Some(if inside(self.close_button(card)) { Hit::Close(card) } else { Hit::Card(card) })
    }
}

/// Where the pane goes: off the Dock's edge from `icon`, centred on it and kept on `screen`.
pub fn origin(edge: Edge, icon: RECT, size: (i32, i32), screen: RECT, scale: f32) -> POINT {
    let gap = (GAP * scale).round() as i32;
    let (cx, cy) = ((icon.left + icon.right) / 2, (icon.top + icon.bottom) / 2);
    let (x, y) = match edge {
        Edge::Bottom => (cx - size.0 / 2, icon.top - gap - size.1),
        Edge::Left => (icon.right + gap, cy - size.1 / 2),
        Edge::Right => (icon.left - gap - size.0, cy - size.1 / 2),
    };
    POINT { x: x.min(screen.right - size.0).max(screen.left), y: y.min(screen.bottom - size.1).max(screen.top) }
}

/// Where the pane is asked to appear.
pub struct Place {
    pub edge: Edge,
    pub icon: RECT,
    pub screen: RECT,
    pub scale: f32,
}

pub struct Peek {
    /// The Dock item whose windows are shown.
    pub key: String,
    window: HWND,
    surface: LayeredSurface,
    fonts: Fonts,
    pictures: Previews,
    entries: Vec<Entry>,
    layout: Layout,
    at: POINT,
    look: Look,
    hover: Option<Hit>,
}

impl Peek {
    pub fn open(key: String, entries: Vec<Entry>, place: &Place, look: Look) -> Result<Self> {
        let Place { edge, icon, screen, scale } = *place;
        let size = (screen.right - screen.left, screen.bottom - screen.top);
        let layout = layout(entries.len(), edge != Edge::Bottom, size, scale);
        let at = origin(edge, icon, (layout.width, layout.height), screen, scale);
        let mut surface = LayeredSurface::new()?;
        // Taken before the window exists, so the pane is not in its own glass.
        if look.blur && look.alpha < 1.0 {
            surface.set_backdrop(crate::macnotif::capture_backdrop((at.x, at.y, layout.width as u32, layout.height as u32, BLUR, SATURATION), scale));
        }
        let window = window::create_peek()?;
        let mut peek = Self { key, window, surface, fonts: Fonts::new()?, pictures: Previews::default(), entries, layout, at, look, hover: None };
        peek.draw()?;
        window::show(window, true);
        peek.place_pictures();
        Ok(peek)
    }

    fn area(&self) -> RECT {
        RECT { left: self.at.x, top: self.at.y, right: self.at.x + self.layout.width, bottom: self.at.y + self.layout.height }
    }

    fn scene(&mut self) -> Scene {
        let (w, h, scale) = (self.layout.width as f32, self.layout.height as f32, self.layout.scale);
        let radius = 12.0 * scale;
        let rect = |r: Rect, radius: f32, fill: Rgba| Item::Rect { x: r.x, y: r.y, w: r.w, h: r.h, radius, fill, stroke: [0.0; 4], stroke_width: 0.0 };
        let mut items = Vec::new();
        let [r, g, b] = self.look.tint;
        let glass = self.look.blur && self.look.alpha < 1.0;
        if glass {
            items.push(Item::Glass { x: 0.0, y: 0.0, w, h, radius, alpha: 1.0 });
        }
        let alpha = if glass { self.look.alpha.max(MIN_ALPHA) } else { 1.0 };
        items.push(Item::Rect { x: 0.0, y: 0.0, w, h, radius, fill: [r, g, b, alpha], stroke: EDGE_INK, stroke_width: 1.0 });
        let style = TextStyle { face: "Segoe UI".into(), size: TEXT_SIZE * scale, weight: 400, italic: false, spacing: [0.0; 3] };
        for (i, entry) in self.entries.iter().enumerate() {
            let card = self.layout.cards[i];
            let hovered = matches!(self.hover, Some(Hit::Card(h) | Hit::Close(h)) if h == i);
            if hovered {
                items.push(rect(card, 8.0 * scale, HOVER));
            }
            let room = card.w - 12.0 * scale - if hovered { CLOSE * scale } else { 0.0 };
            let title = fit_text(&entry.title, room, &mut |t| self.fonts.measure(t, &style).0);
            items.push(Item::Text { text: title, style: style.clone(), color: INK, x: card.x + 6.0 * scale, y: card.y + 4.0 * scale, stretch: 1.0 });
            if hovered {
                let close = self.layout.close_button(i);
                items.push(rect(close, close.w / 2.0, CLOSE_FILL));
                let cross = "\u{2715}".to_string();
                let (tw, th) = self.fonts.measure(&cross, &style);
                items.push(Item::Text { text: cross, style: style.clone(), color: INK, x: close.x + (close.w - tw) / 2.0, y: close.y + (close.h - th) / 2.0, stretch: 1.0 });
            }
        }
        Scene { width: self.layout.width as u32, height: self.layout.height as u32, items, hits: Vec::new(), origin: (0.0, 0.0), fixed: (false, false) }
    }

    fn draw(&mut self) -> Result<()> {
        let scene = self.scene();
        self.surface.present(self.window, &mut self.fonts, &scene, 1.0, self.at, 255)
    }

    fn place_pictures(&mut self) {
        let area = self.area();
        self.pictures.begin();
        for (i, entry) in self.entries.iter().enumerate() {
            let inner = 4.0 * self.layout.scale;
            let p = self.layout.picture(i);
            let fitted = Rect::new(p.x + inner, p.y, p.w - 2.0 * inner, p.h - inner);
            self.pictures.dress_box(self.window, area, entry.hwnd, fitted);
        }
        self.pictures.end();
    }

    fn redraw(&mut self) {
        if let Err(e) = self.draw() {
            crate::warn!("window pane could not be drawn: {e}");
        }
    }

    fn pointed(&self, cursor: POINT) -> Option<Hit> {
        self.layout.hit((cursor.x - self.at.x) as f32, (cursor.y - self.at.y) as f32)
    }

    /// The mouse moved to `cursor`, a place on the screen.
    pub fn hover(&mut self, cursor: POINT) {
        let hit = self.pointed(cursor);
        if hit != self.hover {
            self.hover = hit;
            self.redraw();
        }
    }

    pub fn leave(&mut self) {
        if self.hover.take().is_some() {
            self.redraw();
        }
    }

    pub fn contains(&self, at: POINT) -> bool {
        let r = self.area();
        at.x >= r.left && at.x < r.right && at.y >= r.top && at.y < r.bottom
    }

    /// The window clicked, and whether its close button was.
    pub fn clicked(&self, cursor: POINT) -> Option<(isize, bool)> {
        match self.pointed(cursor)? {
            Hit::Card(i) => Some((self.entries[i].hwnd, false)),
            Hit::Close(i) => Some((self.entries[i].hwnd, true)),
        }
    }

    /// False once one of the windows shown is gone.
    pub fn current(&self) -> bool {
        self.entries.iter().all(|e| unsafe { IsWindow(HWND(e.hwnd as _)) }.as_bool())
    }
}

impl Drop for Peek {
    fn drop(&mut self) {
        // The pictures' window belongs to the pane's, so it goes first.
        self.pictures.close();
        if let Err(e) = unsafe { DestroyWindow(self.window) } {
            crate::warn!("window pane could not be closed: {e}");
        }
    }
}

impl Stage {
    /// The key of the item under the mouse, if it has windows to show.
    fn peekable(&self) -> Option<String> {
        if !self.cfg.hover_previews || self.busy_with_user() || self.fullscreen {
            return None;
        }
        let (_, u, _) = self.pointer();
        let item = &self.items[self.item_at(u)?];
        let app = matches!(item.entry.kind, Kind::App | Kind::Window);
        (app && !item.leaving && !item.entry.windows.is_empty()).then(|| item.entry.key.clone())
    }

    fn peek_entries(&self, key: &str) -> Vec<Entry> {
        let Some(i) = self.index_of(key) else { return Vec::new() };
        let mut windows: Vec<_> = self.items[i].entry.windows.iter().collect();
        windows.sort_by_key(|w| w.depth);
        windows.into_iter().take(MAX_CARDS).map(|w| Entry { hwnd: w.hwnd, title: w.title.clone() }).collect()
    }

    fn peek_timer(&self, id: usize, ms: Option<u32>) {
        unsafe {
            match ms {
                Some(ms) => {
                    SetTimer(self.input, id, ms, None);
                }
                // Fails when the timer is not running.
                None => {
                    let _ = KillTimer(self.input, id);
                }
            }
        }
    }

    /// The mouse moved over the Dock.
    pub fn peek_follow(&mut self) {
        self.peek_timer(window::TIMER_PEEK_CLOSE, None);
        let Some(key) = self.peekable() else {
            self.peek_pending.clear();
            self.peek_timer(window::TIMER_PEEK, None);
            if self.peek.is_some() {
                self.peek_timer(window::TIMER_PEEK_CLOSE, Some(CLOSE_MS));
            }
            return;
        };
        match &self.peek {
            Some(p) if p.key == key => {}
            // One pane is up already, so the next app's shows at once.
            Some(_) => {
                self.peek_pending = key;
                self.peek_open();
            }
            None if self.peek_pending != key => {
                self.peek_pending = key;
                self.peek_timer(window::TIMER_PEEK, Some(OPEN_MS));
            }
            None => {}
        }
    }

    pub fn peek_open(&mut self) {
        let key = std::mem::take(&mut self.peek_pending);
        if self.shared.offscreen || self.peekable().as_ref() != Some(&key) {
            return;
        }
        self.peek = None;
        let entries = self.peek_entries(&key);
        let icon = self.place_of(&key);
        let look = Look::new(&self.cfg.tint, self.cfg.opacity, self.cfg.blur && !self.solid);
        let look = if self.solid { Look { alpha: 1.0, ..look } } else { look };
        let place = Place { edge: self.geo.edge, icon, screen: self.geo.mon, scale: self.geo.scale };
        self.peek = Peek::open(key, entries, &place, look).map_err(|e| crate::warn!("window pane could not be opened: {e}")).ok();
        // Takes the app's name away.
        self.frame();
    }

    pub fn peek_close(&mut self) {
        self.peek_pending.clear();
        self.peek_timer(window::TIMER_PEEK, None);
        self.peek_timer(window::TIMER_PEEK_CLOSE, None);
        self.peek = None;
    }

    /// The mouse left the Dock, perhaps for the pane.
    pub fn peek_left(&mut self) {
        self.peek_pending.clear();
        self.peek_timer(window::TIMER_PEEK, None);
        if self.peek.is_some() {
            self.peek_timer(window::TIMER_PEEK_CLOSE, Some(CLOSE_MS));
        }
    }

    pub fn peek_mouse(&mut self) {
        self.peek_timer(window::TIMER_PEEK_CLOSE, None);
        let (at, ..) = self.pointer();
        if let Some(p) = self.peek.as_mut() {
            p.hover(at);
        }
    }

    pub fn peek_left_pane(&mut self) {
        if let Some(p) = self.peek.as_mut() {
            p.leave();
            self.peek_timer(window::TIMER_PEEK_CLOSE, Some(CLOSE_MS));
        }
    }

    pub fn peek_close_if_away(&mut self) {
        let (at, ..) = self.pointer();
        if !self.peek.as_ref().is_some_and(|p| p.contains(at)) {
            self.peek_close();
            // The Dock may hide again now.
            self.frame();
        }
    }

    pub fn peek_up(&mut self, button: Button) {
        let (at, ..) = self.pointer();
        let Some((hwnd, close)) = self.peek.as_ref().and_then(|p| p.clicked(at)) else { return };
        self.peek_close();
        if close || button == Button::Middle {
            apps::close(hwnd);
        } else {
            self.open_window(hwnd);
        }
        self.frame();
    }

    /// The Dock's items changed: a pane whose windows are no longer its app's goes.
    pub fn peek_refresh(&mut self) {
        let stale = self.peek.as_ref().is_some_and(|p| {
            let now = self.peek_entries(&p.key);
            !self.cfg.hover_previews || !p.current() || now.len() != p.entries.len() || !now.iter().all(|e| p.entries.iter().any(|o| o.hwnd == e.hwnd))
        });
        if stale {
            self.peek_close();
        }
    }
}

/// `text`, cut short with an ellipsis until it is no wider than `room`.
fn fit_text(text: &str, room: f32, width: &mut dyn FnMut(&str) -> f32) -> String {
    if width(text) <= room {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut low, mut high) = (0, chars.len());
    while low < high {
        let mid = (low + high).div_ceil(2);
        let cut: String = chars[..mid].iter().chain(&['…']).collect();
        if width(&cut) <= room {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    chars[..low].iter().chain(&['…']).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: RECT = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
    const ICON: RECT = RECT { left: 900, top: 1000, right: 960, bottom: 1060 };

    #[test]
    fn cards_stand_in_a_row_above_a_bottom_dock() {
        let l = layout(3, false, (1920, 1080), 1.0);
        assert_eq!(l.width, 3 * 200 + 4 * 8);
        assert_eq!(l.height, 24 + 118 + 2 * 8);
        assert!(l.cards.windows(2).all(|c| c[1].x == c[0].x + c[0].w + 8.0 && c[1].y == c[0].y));
    }

    #[test]
    fn many_cards_shrink_to_stay_on_the_screen() {
        for column in [false, true] {
            let l = layout(MAX_CARDS, column, (1920, 1080), 1.25);
            assert_eq!(l.cards.len(), MAX_CARDS);
            assert!(l.width <= 1920 && l.height <= 1080, "{column}: {} by {}", l.width, l.height);
        }
    }

    #[test]
    fn the_pane_is_centred_on_its_icon_off_the_docks_edge() {
        assert_eq!(origin(Edge::Bottom, ICON, (200, 100), SCREEN, 1.0), POINT { x: 830, y: 890 });
        assert_eq!(origin(Edge::Left, ICON, (200, 100), SCREEN, 1.0), POINT { x: 970, y: 980 });
        assert_eq!(origin(Edge::Right, ICON, (200, 100), SCREEN, 1.0), POINT { x: 690, y: 980 });
    }

    #[test]
    fn a_wide_pane_at_the_end_of_the_dock_stays_on_the_screen() {
        let at = origin(Edge::Bottom, RECT { left: 1900, top: 1000, right: 1920, bottom: 1060 }, (600, 100), SCREEN, 1.0);
        assert_eq!(at.x, 1320);
    }

    #[test]
    fn a_click_finds_the_card_or_its_close_button() {
        let l = layout(2, false, (1920, 1080), 1.0);
        let close = l.close_button(1);
        assert_eq!(l.hit(20.0, 60.0), Some(Hit::Card(0)));
        assert_eq!(l.hit(close.x + 2.0, close.y + 2.0), Some(Hit::Close(1)));
        assert_eq!(l.hit(2.0, 2.0), None);
    }

    #[test]
    fn a_long_title_is_cut_with_an_ellipsis() {
        let mut chars = |t: &str| t.chars().count() as f32;
        assert_eq!(fit_text("short", 10.0, &mut chars), "short");
        assert_eq!(fit_text("a very long title", 6.0, &mut chars), "a ver…");
        assert_eq!(fit_text("abc", 0.0, &mut chars), "…");
    }
}
