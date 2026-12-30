//! Where everything on the Launchpad screen sits, in physical pixels from the monitor's corner.

use super::super::render::Rect;

#[cfg(test)]
pub const COLS: usize = 7;
#[cfg(test)]
pub const ROWS: usize = 5;
#[cfg(test)]
pub const CAPACITY: usize = COLS * ROWS;
/// A screen of less logical height than this shows at most `SHORT_ROWS` rows.
const SHORT_BELOW: f32 = 800.0;
const SHORT_ROWS: usize = 4;

/// Logical sizes.
const ICON: f32 = 96.0;
const LABEL_H: f32 = 22.0;
const LABEL_GAP: f32 = 6.0;
const SEARCH_W: f32 = 260.0;
const SEARCH_H: f32 = 32.0;
const SEARCH_Y: f32 = 40.0;
const GRID_TOP: f32 = 104.0;
/// Room left under the grid for the page dots and the Dock.
const GRID_BOTTOM: f32 = 148.0;
const DOT: f32 = 8.0;
const DOT_STEP: f32 = 22.0;
const PANEL_PAD: f32 = 24.0;
const TITLE_H: f32 = 40.0;
const BADGE: f32 = 24.0;
/// Share of the screen width the grid takes.
const GRID_SHARE: f32 = 0.80;
/// How much of a cell's height an icon may take, so labels and air stay.
const ICON_SHARE: f32 = 0.62;
/// Share of the width at each side where a held icon turns the page.
const EDGE_SHARE: f32 = 0.05;

#[derive(Clone, Copy, Debug)]
pub struct Geo {
    pub w: f32,
    pub h: f32,
    pub scale: f32,
    pub icon: f32,
    pub cols: usize,
    pub rows: usize,
    cell_w: f32,
    cell_h: f32,
    left: f32,
    top: f32,
}

pub fn contains(r: Rect, x: f32, y: f32) -> bool {
    x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h
}

impl Geo {
    /// The standard grid.
    #[cfg(test)]
    pub fn new(w: f32, h: f32, scale: f32) -> Self {
        Self::with_grid(w, h, scale, COLS, ROWS, 1.0)
    }

    /// `size` is the icon's size as a share of the standard one.
    pub fn with_grid(w: f32, h: f32, scale: f32, cols: usize, rows: usize, size: f32) -> Self {
        let rows = if h / scale < SHORT_BELOW { rows.min(SHORT_ROWS) } else { rows };
        let cell_w = (w * GRID_SHARE / cols as f32).floor();
        let cell_h = ((h - (GRID_TOP + GRID_BOTTOM) * scale) / rows as f32).floor().max(1.0);
        let icon = (ICON * scale * size).min(cell_h * ICON_SHARE).min(cell_w * ICON_SHARE).round();
        let left = ((w - cell_w * cols as f32) / 2.0).round();
        Self { w, h, scale, icon, cols, rows, cell_w, cell_h, left, top: (GRID_TOP * scale).round() }
    }

    pub fn capacity(&self) -> usize {
        self.cols * self.rows
    }

    /// The box of the `i`th place of a page: icon and label together.
    pub fn cell(&self, i: usize) -> Rect {
        let (col, row) = (i % self.cols, i / self.cols);
        Rect { x: self.left + col as f32 * self.cell_w, y: self.top + row as f32 * self.cell_h, w: self.cell_w, h: self.cell_h }
    }

    pub fn label_size(&self) -> (f32, f32) {
        ((self.cell_w - 8.0 * self.scale).max(1.0), (LABEL_H * self.scale).round())
    }

    /// Where the icon sits inside its cell.
    pub fn icon_in(&self, cell: Rect) -> Rect {
        let tall = self.icon + (LABEL_GAP + LABEL_H) * self.scale;
        Rect { x: (cell.x + (cell.w - self.icon) / 2.0).round(), y: (cell.y + (cell.h - tall) / 2.0).round(), w: self.icon, h: self.icon }
    }

    pub fn label_in(&self, cell: Rect) -> Rect {
        let icon = self.icon_in(cell);
        let (w, h) = self.label_size();
        Rect { x: (cell.x + (cell.w - w) / 2.0).round(), y: (icon.y + icon.h + LABEL_GAP * self.scale).round(), w, h }
    }

    /// The close button on the icon's corner while icons wiggle.
    pub fn badge_in(&self, cell: Rect) -> Rect {
        let icon = self.icon_in(cell);
        let side = (BADGE * self.scale).round();
        Rect { x: icon.x - side / 3.0, y: icon.y - side / 3.0, w: side, h: side }
    }

    pub fn search(&self) -> Rect {
        let w = (SEARCH_W * self.scale).round();
        Rect { x: ((self.w - w) / 2.0).round(), y: (SEARCH_Y * self.scale).round(), w, h: (SEARCH_H * self.scale).round() }
    }

    pub fn dot(&self, i: usize, pages: usize) -> Rect {
        let (side, step) = ((DOT * self.scale).round(), DOT_STEP * self.scale);
        let from = (self.w - step * pages as f32) / 2.0;
        let y = self.top + self.cell_h * self.rows as f32 + 8.0 * self.scale;
        Rect { x: (from + i as f32 * step + (step - side) / 2.0).round(), y: y.round(), w: side, h: side }
    }

    /// The open folder's panel, for `count` apps.
    pub fn panel(&self, count: usize) -> Rect {
        let rows = count.clamp(1, self.capacity()).div_ceil(self.cols);
        let pad = PANEL_PAD * self.scale;
        let w = self.cell_w * self.cols as f32 + 2.0 * pad;
        let h = self.cell_h * rows as f32 + 2.0 * pad;
        Rect { x: ((self.w - w) / 2.0).round(), y: ((self.h - h) / 2.0).round(), w, h }
    }

    pub fn folder_cell(&self, i: usize, count: usize) -> Rect {
        let panel = self.panel(count);
        let pad = PANEL_PAD * self.scale;
        let (col, row) = (i % self.cols, i / self.cols);
        Rect { x: panel.x + pad + col as f32 * self.cell_w, y: panel.y + pad + row as f32 * self.cell_h, w: self.cell_w, h: self.cell_h }
    }

    pub fn title(&self, count: usize) -> Rect {
        let panel = self.panel(count);
        let h = (TITLE_H * self.scale).round();
        let w = self.search().w;
        Rect { x: ((self.w - w) / 2.0).round(), y: panel.y - h - 8.0 * self.scale, w, h }
    }

    /// -1 or 1 when `x` is in the strip that turns the page.
    pub fn edge(&self, x: f32) -> i32 {
        let strip = self.w * EDGE_SHARE;
        match x {
            x if x < strip => -1,
            x if x > self.w - strip => 1,
            _ => 0,
        }
    }
}
