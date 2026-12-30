//! Launchpad's picture: layers over a blurred view of the screen, rebuilt when something changes
//! and only moved while it animates.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use windows::core::{Interface, Result};
use windows::Foundation::Numerics::{Vector2, Vector3};
use windows::Win32::Foundation::{HWND, RECT};
use windows::UI::Color;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::Graphics::SizeInt32;
use windows::UI::Composition::{CompositionBrush, Compositor, ContainerVisual, Visual, VisualCollection};

use super::board::{Board, Held};
use super::geo::Geo;
use super::layout::Slot;
use super::wallpaper;
use crate::dock::render::{Rect, Renderer, Sprite};
use crate::launcher::icons::Pixels;

/// Behind the grid when there is no wallpaper picture to blur.
const PLAIN: Color = Color { A: 255, R: 24, G: 26, B: 32 };
/// How long an icon takes to slide to its new place while another is dragged.
const REFLOW_SECS: f32 = 0.2;
/// How much a launched icon grows while it fades.
const LAUNCH_GROWTH: f32 = 1.2;
/// The rest of the grid loses this much while a folder is open.
const BEHIND_FOLDER: f32 = 0.15;
const FOLDER_DIM: Color = Color { A: 140, R: 0, G: 0, B: 0 };
/// How much larger than at rest the grid is when it starts to appear.
const OPEN_ZOOM: f32 = 0.15;
/// A held icon is drawn this much larger.
const LIFT: f32 = 1.15;
const WIGGLE_DEGREES: f32 = 1.6;
const WIGGLE_HZ: f32 = 3.5;
/// Sets neighbouring icons out of step.
const WIGGLE_PHASE: f32 = 1.7;
/// Icons across and down inside a folder's own icon.
const MINI: usize = 3;

pub struct View {
    comp: Compositor,
    _target: DesktopWindowTarget,
    root: ContainerVisual,
    base: Sprite,
    /// The wallpaper the base was painted from, to paint it again only when it changes.
    painted: Option<Backdrop>,
    pages: ContainerVisual,
    dim: ContainerVisual,
    folder: ContainerVisual,
    chrome: ContainerVisual,
    held: ContainerVisual,
    /// Drawn once per text or app.
    cache: HashMap<String, CompositionBrush>,
    icons: HashMap<String, CompositionBrush>,
    wiggling: Vec<(ContainerVisual, f32)>,
    /// Whether names are written under the icons.
    pub labels: bool,
    /// Off with reduced motion: nothing grows or slides, things only fade.
    pub motion: bool,
    /// Where each app and folder was last put.
    places: HashMap<String, Rect>,
    tiles: Vec<(ContainerVisual, String)>,
    slides: HashMap<String, Slide>,
    /// The open folder's square in the grid and its panel.
    folder_at: Option<(Rect, Rect)>,
    launched: Option<ContainerVisual>,
}

/// What the backdrop depends on.
#[derive(PartialEq)]
pub struct Backdrop {
    path: String,
    modified: Option<std::time::SystemTime>,
    blur: u32,
    dim: u32,
}

impl Backdrop {
    /// The wallpaper of the monitor at `mon`; None for a plain colour.
    pub fn of(mon: RECT, blur: u32, dim: u32) -> Option<Self> {
        let path = wallpaper::path_for(mon).unwrap_or_else(|e| {
            crate::warn!("the wallpaper could not be asked for: {e}");
            None
        })?;
        // A slideshow keeps one file name and rewrites it.
        let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        Some(Self { path, modified, blur, dim })
    }
}

/// An icon on its way from where it was.
#[derive(Clone, Copy)]
struct Slide {
    dx: f32,
    dy: f32,
    since: Instant,
}

impl Slide {
    /// How far from its place the icon still is; None once it has arrived.
    fn offset(&self, secs: f32) -> Option<(f32, f32)> {
        let t = (secs / REFLOW_SECS).max(0.0);
        let left = (1.0 - t).powi(3);
        (t < 1.0).then_some((self.dx * left, self.dy * left))
    }
}

/// The scale and offset that make `panel` grow out of `square`, `t` of the way, when scaled
/// about `middle`.
fn grow(square: Rect, panel: Rect, middle: (f32, f32), t: f32) -> (f32, f32, f32) {
    let from = square.w / panel.w.max(1.0);
    let off = |a: f32, size_a: f32, b: f32, size_b: f32, m: f32| (a + size_a / 2.0 - m - (b + size_b / 2.0 - m) * from) * (1.0 - t);
    let x = off(square.x, square.w, panel.x, panel.w, middle.0);
    let y = off(square.y, square.h, panel.y, panel.h, middle.1);
    (from + (1.0 - from) * t, x, y)
}

fn key_of(slot: &Slot) -> String {
    match slot {
        Slot::App(id) => id.clone(),
        Slot::Folder { name, apps } => format!("folder:{name}:{}", apps.first().map_or("", String::as_str)),
    }
}

impl View {
    pub fn new(renderer: &Renderer, hwnd: HWND, geo: &Geo) -> Result<Self> {
        let (target, root) = renderer.target(hwnd)?;
        let comp = renderer.compositor().clone();
        let layers = root.Children()?;
        let full = Rect::new(0.0, 0.0, geo.w, geo.h);
        let mut base = Sprite::new(&comp, &layers)?;
        base.paint(&comp.CreateColorBrushWithColor(PLAIN)?.cast()?)?;
        base.place(full)?;
        base.fade(1.0)?;
        let layer = || -> Result<ContainerVisual> {
            let v = comp.CreateContainerVisual()?;
            v.SetSize(Vector2 { X: geo.w, Y: geo.h })?;
            layers.InsertAtTop(&v)?;
            Ok(v)
        };
        let (pages, dim, folder, chrome, held) = (layer()?, layer()?, layer()?, layer()?, layer()?);
        root.SetOpacity(0.0)?;
        Ok(Self { comp, _target: target, root, base, painted: None, pages, dim, folder, chrome, held, cache: HashMap::new(), icons: HashMap::new(), wiggling: Vec::new(), labels: true, motion: true, places: HashMap::new(), tiles: Vec::new(), slides: HashMap::new(), folder_at: None, launched: None })
    }

    /// The whole picture at this size, for a snapshot of it.
    pub fn scene(&self, size: SizeInt32) -> Result<Visual> {
        self.root.SetSize(Vector2 { X: size.Width as f32, Y: size.Height as f32 })?;
        self.root.cast()
    }

    /// Paints what lies behind the grid; a wallpaper that cannot be read leaves it plain.
    pub fn set_backdrop(&mut self, renderer: &Renderer, geo: &Geo, backdrop: Option<Backdrop>) -> Result<()> {
        if backdrop == self.painted {
            return Ok(());
        }
        let picture = backdrop.as_ref().and_then(|b| {
            wallpaper::render(&b.path, geo.w as u32, geo.h as u32, b.blur, b.dim).inspect_err(|e| crate::warn!("the wallpaper could not be drawn: {e}")).ok()
        });
        let brush = match picture {
            // Small: the sprite stretches it over the screen.
            Some(p) => renderer.picture(p.w as i32, p.h as i32, &|pen| pen.pixels(&p, p.w as f32, p.h as f32))?,
            None => self.comp.CreateColorBrushWithColor(PLAIN)?.cast()?,
        };
        self.base.paint(&brush)?;
        self.painted = backdrop;
        Ok(())
    }

    /// Shown until the first list of apps has arrived.
    pub fn loading(&mut self, renderer: &Renderer, geo: &Geo) -> Result<()> {
        let chrome = self.chrome.Children()?;
        chrome.RemoveAll()?;
        let (w, h) = (geo.w, 40.0 * geo.scale);
        let size = 18.0 * geo.scale;
        let brush = self.picture(renderer, "loading".into(), w, h, &|p| p.heading("Loading apps\u{2026}", w, h, size))?;
        self.put(&chrome, Rect::new(0.0, (geo.h - h) / 2.0, w, h), &brush)
    }

    /// A copy of the launched app's icon, which grows as Launchpad fades.
    pub fn launch(&mut self, renderer: &Renderer, board: &Board, id: &str) -> Result<()> {
        let Some(&r) = self.places.get(id) else { return Ok(()) };
        let held = self.held.Children()?;
        held.RemoveAll()?;
        if self.motion {
            self.launched = Some(self.icon(renderer, board, &held, &Slot::App(id.to_string()), r)?);
        }
        Ok(())
    }

    pub fn has_icon(&self, id: &str) -> bool {
        self.icons.contains_key(id)
    }

    pub fn set_icon(&mut self, renderer: &Renderer, id: &str, pixels: &Pixels, side: f32) -> Result<()> {
        let px = side.ceil() as i32;
        let brush = renderer.picture(px, px, &|p| p.pixels(pixels, side, side))?;
        self.icons.insert(id.to_string(), brush);
        Ok(())
    }

    fn picture(&mut self, renderer: &Renderer, key: String, w: f32, h: f32, draw: &dyn Fn(&crate::dock::art::Pen) -> Result<()>) -> Result<CompositionBrush> {
        if let Some(brush) = self.cache.get(&key) {
            return Ok(brush.clone());
        }
        let brush = renderer.picture(w.ceil() as i32, h.ceil() as i32, draw)?;
        self.cache.insert(key, brush.clone());
        Ok(brush)
    }

    fn put(&self, parent: &VisualCollection, r: Rect, brush: &CompositionBrush) -> Result<()> {
        let mut s = Sprite::new(&self.comp, parent)?;
        s.place(r)?;
        s.paint(brush)?;
        s.fade(1.0)
    }

    fn fill(&mut self, renderer: &Renderer, parent: &VisualCollection, r: Rect, radius: f32, alpha: f32) -> Result<()> {
        let (w, h) = (r.w, r.h);
        let brush = self.picture(renderer, format!("f:{w}x{h}:{radius}:{alpha}"), w, h, &|p| p.fill(w, h, radius, alpha))?;
        self.put(parent, r, &brush)
    }

    fn label(&mut self, renderer: &Renderer, parent: &VisualCollection, text: &str, r: Rect, scale: f32) -> Result<()> {
        let (w, h) = (r.w, r.h);
        let brush = self.picture(renderer, format!("t:{w}:{text}"), w, h, &|p| p.caption(text, w, h, scale))?;
        self.put(parent, r, &brush)
    }

    fn app_brush(&mut self, renderer: &Renderer, board: &Board, id: &str, side: f32) -> Result<CompositionBrush> {
        if let Some(brush) = self.icons.get(id) {
            return Ok(brush.clone());
        }
        // Until Windows has given the icon.
        let name = board.name_of(id).to_string();
        let first = name.chars().next().unwrap_or('?');
        self.picture(renderer, format!("l:{first}"), side, side, &|p| p.letter(&name, side))
    }

    /// The icon of an app or folder, its own group so that it can be turned as one.
    fn icon(&mut self, renderer: &Renderer, board: &Board, parent: &VisualCollection, slot: &Slot, r: Rect) -> Result<ContainerVisual> {
        let group = self.comp.CreateContainerVisual()?;
        group.SetOffset(Vector3 { X: r.x, Y: r.y, Z: 0.0 })?;
        group.SetSize(Vector2 { X: r.w, Y: r.h })?;
        group.SetCenterPoint(Vector3 { X: r.w / 2.0, Y: r.h / 2.0, Z: 0.0 })?;
        parent.InsertAtTop(&group)?;
        let inside = group.Children()?;
        match slot {
            Slot::App(id) => {
                let brush = self.app_brush(renderer, board, id, r.w)?;
                self.put(&inside, Rect::new(0.0, 0.0, r.w, r.h), &brush)?;
            }
            Slot::Folder { apps, .. } => {
                self.fill(renderer, &inside, Rect::new(0.0, 0.0, r.w, r.h), r.w * 0.22, 0.22)?;
                let pad = r.w * 0.11;
                let gap = r.w * 0.05;
                let side = (r.w - 2.0 * pad - (MINI - 1) as f32 * gap) / MINI as f32;
                for (i, id) in apps.iter().take(MINI * MINI).enumerate() {
                    let at = Rect::new(pad + (i % MINI) as f32 * (side + gap), pad + (i / MINI) as f32 * (side + gap), side, side);
                    let brush = self.app_brush(renderer, board, id, r.w)?;
                    self.put(&inside, at, &brush)?;
                }
            }
        }
        Ok(group)
    }

    /// One place in the grid or in a folder: highlight, icon, name and the remove badge.
    #[allow(clippy::too_many_arguments)]
    fn place(&mut self, renderer: &Renderer, board: &Board, geo: &Geo, parent: &VisualCollection, slot: &Slot, index: usize, cell: Rect, marked: bool) -> Result<()> {
        let icon = geo.icon_in(cell);
        let tile = self.comp.CreateContainerVisual()?;
        parent.InsertAtTop(&tile)?;
        let parent = &tile.Children()?;
        self.note_place(board, slot, icon);
        if marked {
            let around = icon.inflate((10.0 * geo.scale).round());
            self.fill(renderer, parent, around, around.w * 0.22, 0.18)?;
        }
        let group = self.icon(renderer, board, parent, slot, icon)?;
        let name = match slot {
            Slot::App(id) => board.name_of(id).to_string(),
            Slot::Folder { name, .. } => name.clone(),
        };
        if self.labels {
            let fresh = matches!(slot, Slot::App(id) if board.layout.fresh.contains(id));
            if fresh {
                self.new_label(renderer, parent, &name, geo.label_in(cell), geo.scale)?;
            } else {
                self.label(renderer, parent, &name, geo.label_in(cell), geo.scale)?;
            }
        }
        if board.wiggle {
            self.wiggling.push((group, index as f32 * WIGGLE_PHASE));
            let badge = geo.badge_in(cell);
            let side = badge.w;
            let brush = self.picture(renderer, "badge".into(), side, side, &|p| p.cross_badge(side))?;
            self.put(parent, badge, &brush)?;
        }
        self.tiles.push((tile, key_of(slot)));
        Ok(())
    }

    /// Remembers where a slot went; one that moved while something is dragged slides there.
    fn note_place(&mut self, board: &Board, slot: &Slot, r: Rect) {
        let key = key_of(slot);
        let Some(was) = self.places.insert(key.clone(), r) else { return };
        let moved = (was.x, was.y) != (r.x, r.y);
        if moved && board.drag.is_some() && self.motion {
            let now = Instant::now();
            let left = self.slides.get(&key).and_then(|s| s.offset(now.duration_since(s.since).as_secs_f32())).unwrap_or_default();
            self.slides.insert(key, Slide { dx: was.x + left.0 - r.x, dy: was.y + left.1 - r.y, since: now });
        }
    }

    fn new_label(&mut self, renderer: &Renderer, parent: &VisualCollection, text: &str, r: Rect, scale: f32) -> Result<()> {
        let (w, h) = (r.w, r.h);
        let brush = self.picture(renderer, format!("n:{w}:{text}"), w, h, &|p| p.new_caption(text, w, h, scale))?;
        self.put(parent, r, &brush)
    }

    /// Builds the layers afresh. `sliding` also draws the pages beside the current one.
    pub fn rebuild(&mut self, renderer: &Renderer, board: &Board, geo: &Geo, sliding: bool) -> Result<()> {
        let (pages, dim, folder, chrome, held) = (self.pages.Children()?, self.dim.Children()?, self.folder.Children()?, self.chrome.Children()?, self.held.Children()?);
        for c in [&pages, &chrome, &held] {
            c.RemoveAll()?;
        }
        // A closed folder's picture stays until the next one: it is still shrinking away.
        if board.folder.is_some() {
            dim.RemoveAll()?;
            folder.RemoveAll()?;
        }
        self.wiggling.clear();
        self.tiles.clear();
        self.launched = None;
        let dragged = board.drag.map(|d| d.held);
        let grid_open = board.folder.is_none();

        // The grid. Under an open folder it stays as it was, without its effects.
        for page in pages_drawn(board.page, board.pages(), sliding && grid_open) {
            let slots = match board.folder {
                Some(_) => board.layout.pages.get(page).map(|p| p.slots.clone()).unwrap_or_default(),
                None => board.shown_on(page),
            };
            let shift = (page as f32 - board.page as f32) * geo.w;
            for (i, slot) in slots.iter().take(geo.capacity()).enumerate() {
                let mut cell = geo.cell(i);
                cell.x += shift;
                let is_held = matches!(dragged, Some(Held::Page(p)) if p.page == page && p.slot == i);
                if is_held {
                    continue;
                }
                let current = grid_open && page == board.page;
                let joining = current && board.drag.is_some_and(|d| d.join == Some(i));
                let marked = joining || (current && board.selected == Some(i));
                self.place(renderer, board, geo, &pages, slot, i, cell, marked)?;
            }
        }

        if let Some(name) = board.folder_name() {
            let shown = board.shown();
            let count = shown.len();
            let brush = self.comp.CreateColorBrushWithColor(FOLDER_DIM)?.cast()?;
            self.put(&dim, Rect::new(0.0, 0.0, geo.w, geo.h), &brush)?;
            let panel = geo.panel(count);
            self.folder_at = board.folder.map(|at| (geo.icon_in(geo.cell(at.slot)), panel));
            let (w, h, radius) = (panel.w, panel.h, 24.0 * geo.scale);
            let brush = self.picture(renderer, format!("p:{w}x{h}:{radius}"), w, h, &|p| p.folder_panel(w, h, radius))?;
            self.put(&folder, panel, &brush)?;
            let title = geo.title(count);
            let text = match &board.renaming {
                Some(typed) => format!("{typed}|"),
                None => name.to_string(),
            };
            let (w, h) = (title.w, title.h);
            let size = geo.scale * 28.0;
            let brush = self.picture(renderer, format!("h:{w}:{text}"), w, h, &|p| p.heading(&text, w, h, size))?;
            self.put(&folder, title, &brush)?;
            for (i, slot) in shown.iter().enumerate() {
                if matches!(dragged, Some(Held::Folder { index, .. }) if index == i) {
                    continue;
                }
                self.place(renderer, board, geo, &folder, slot, i, geo.folder_cell(i, count), board.selected == Some(i))?;
            }
        } else {
            let field = geo.search();
            let (w, h, scale) = (field.w, field.h, geo.scale);
            let query = board.query.clone();
            let brush = self.picture(renderer, format!("s:{query}"), w, h, &|p| p.search_field(&query, w, h, scale))?;
            self.put(&chrome, field, &brush)?;
            let count = board.pages();
            if count > 1 {
                for i in 0..count {
                    let dot = geo.dot(i, count);
                    let alpha = if i == board.page { 0.95 } else { 0.35 };
                    self.fill(renderer, &chrome, dot, dot.w / 2.0, alpha)?;
                }
            }
        }

        if let Some(d) = board.drag {
            let slot = match d.held {
                Held::Page(p) => board.layout.get(p).cloned(),
                Held::Folder { index, .. } => board.shown().get(index).cloned(),
            };
            if let Some(slot) = slot {
                let side = geo.icon * LIFT;
                self.icon(renderer, board, &held, &slot, Rect::new(d.x - side / 2.0, d.y - side / 2.0, side, side))?;
            }
        }
        Ok(())
    }

    /// `shown` 0..1 as Launchpad appears, `folder` 0..1 as a folder opens, `slide` in pixels.
    /// True while icons are still sliding to their places.
    pub fn animate(&mut self, geo: &Geo, shown: f32, folder: f32, slide: f32, seconds: f32) -> Result<bool> {
        let middle = Vector3 { X: geo.w / 2.0, Y: geo.h / 2.0, Z: 0.0 };
        self.root.SetOpacity(shown.clamp(0.0, 1.0))?;
        let zoom = if self.motion && self.launched.is_none() { 1.0 + OPEN_ZOOM * (1.0 - shown) } else { 1.0 };
        self.pages.SetCenterPoint(middle)?;
        self.pages.SetScale(Vector3 { X: zoom, Y: zoom, Z: 1.0 })?;
        self.pages.SetOffset(Vector3 { X: slide, Y: 0.0, Z: 0.0 })?;
        let (grown, x, y) = match self.folder_at.filter(|_| self.motion) {
            Some((square, panel)) => grow(square, panel, (middle.X, middle.Y), folder),
            None => (1.0, 0.0, 0.0),
        };
        self.folder.SetCenterPoint(middle)?;
        self.folder.SetScale(Vector3 { X: grown, Y: grown, Z: 1.0 })?;
        self.folder.SetOffset(Vector3 { X: x, Y: y, Z: 0.0 })?;
        self.pages.SetOpacity(1.0 - BEHIND_FOLDER * folder.clamp(0.0, 1.0))?;
        self.folder.SetOpacity(folder.clamp(0.0, 1.0))?;
        self.dim.SetOpacity(folder.clamp(0.0, 1.0))?;
        if let Some(icon) = &self.launched {
            let grown = 1.0 + LAUNCH_GROWTH * (1.0 - shown.clamp(0.0, 1.0));
            icon.SetScale(Vector3 { X: grown, Y: grown, Z: 1.0 })?;
        }
        let now = Instant::now();
        let since = |s: &Slide| now.duration_since(s.since).as_secs_f32();
        for (tile, key) in &self.tiles {
            let Some(slide) = self.slides.get(key) else { continue };
            let (x, y) = slide.offset(since(slide)).unwrap_or_default();
            tile.SetOffset(Vector3 { X: x, Y: y, Z: 0.0 })?;
        }
        self.slides.retain(|_, s| since(s) < REFLOW_SECS);
        for (group, phase) in self.wiggling.iter().filter(|_| self.motion) {
            let turn = (seconds * WIGGLE_HZ * std::f32::consts::TAU + phase).sin() * WIGGLE_DEGREES;
            group.SetRotationAngleInDegrees(turn)?;
        }
        Ok(!self.slides.is_empty())
    }

    /// Text pictures pile up while typing; the ones for names are drawn again when next needed.
    pub fn forget_text(&mut self, keep: usize) {
        if self.cache.len() > keep {
            self.cache.clear();
        }
    }

    /// Lets go of the icons of pages out of reach: there are hundreds, and each is a picture.
    pub fn keep_near(&mut self, board: &Board) -> Vec<String> {
        let near: HashSet<String> = by_urgency(board).into_iter().collect();
        let far: Vec<String> = self.icons.keys().filter(|id| !near.contains(*id)).cloned().collect();
        for id in &far {
            self.icons.remove(id);
        }
        far
    }

    /// The apps with no icon yet, what is on screen first.
    pub fn wanted(&self, board: &Board) -> Vec<String> {
        let mut out = by_urgency(board);
        out.retain(|id| !self.has_icon(id));
        out
    }
}

/// The apps on screen, on the page either side and in the hand, each once and in that order.
fn by_urgency(board: &Board) -> Vec<String> {
    let pages = &board.layout.pages;
    let beside = [Some(board.page), Some(board.page + 1), board.page.checked_sub(1)];
    let shown = board.shown();
    let held = board.drag.and_then(|d| match d.held {
        Held::Page(at) => board.layout.get(at),
        Held::Folder { .. } => None,
    });
    let slots = shown.iter().chain(beside.into_iter().flatten().filter_map(|p| pages.get(p)).flat_map(|p| &p.slots)).chain(held);
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for slot in slots {
        let ids: &[String] = match slot {
            Slot::App(id) => std::slice::from_ref(id),
            Slot::Folder { apps, .. } => apps,
        };
        out.extend(ids.iter().filter(|id| seen.insert(id.as_str())).cloned());
    }
    out
}

/// The pages to draw: the current one, and its neighbours while it slides. Search results
/// are a single page, drawn whichever page was open when the typing began.
fn pages_drawn(page: usize, pages: usize, sliding: bool) -> std::ops::Range<usize> {
    if sliding && page < pages {
        page.saturating_sub(1)..(page + 2).min(pages)
    } else {
        page..page + 1
    }
}

#[cfg(test)]
mod tests {
    use super::super::layout::{Layout, Page};
    use super::*;

    #[test]
    fn search_results_are_drawn_while_a_later_page_is_still_sliding() {
        assert_eq!(pages_drawn(4, 1, true), 4..5);
        assert_eq!(pages_drawn(4, 8, true), 3..6);
        assert_eq!(pages_drawn(0, 8, true), 0..2);
        assert_eq!(pages_drawn(7, 8, false), 7..8);
    }

    #[test]
    fn icons_of_the_page_on_screen_are_asked_for_first() {
        let app = |id: &str| Slot::App(id.into());
        let pages = vec![
            Page { slots: vec![app("a")] },
            Page { slots: vec![app("b"), Slot::Folder { name: "F".into(), apps: vec!["c".into()] }] },
        ];
        let mut board = Board::new(Layout { pages, ..Layout::default() }, Vec::new());
        board.page = 1;
        assert_eq!(by_urgency(&board), ["b", "c", "a"]);
    }

    #[test]
    fn pages_out_of_reach_keep_no_icons() {
        let pages = ["a", "b", "c", "d", "e"].map(|id| Page { slots: vec![Slot::App(id.into())] });
        let mut board = Board::new(Layout { pages: pages.into(), ..Layout::default() }, Vec::new());
        board.page = 2;
        assert_eq!(by_urgency(&board), ["c", "d", "b"]);
        board.page = 0;
        assert_eq!(by_urgency(&board), ["a", "b"]);
    }

    #[test]
    fn a_folder_grows_out_of_its_square() {
        let square = Rect::new(100.0, 100.0, 100.0, 100.0);
        let panel = Rect::new(300.0, 300.0, 400.0, 400.0);
        let (scale, x, y) = grow(square, panel, (500.0, 500.0), 0.0);
        assert_eq!((scale, x, y), (0.25, -350.0, -350.0));
        assert_eq!(grow(square, panel, (500.0, 500.0), 1.0), (1.0, 0.0, 0.0));
    }

    #[test]
    fn a_slide_ends_where_the_icon_belongs() {
        let s = Slide { dx: 80.0, dy: 0.0, since: Instant::now() };
        assert_eq!(s.offset(0.0), Some((80.0, 0.0)));
        assert_eq!(s.offset(REFLOW_SECS / 2.0), Some((10.0, 0.0)));
        assert_eq!(s.offset(REFLOW_SECS), None);
    }
}
