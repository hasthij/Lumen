//! Turns the Dock's own directions into pixels. `u` runs along the Dock, `v` from the screen
//! edge inwards, so the same code lays out a dock at the bottom, on the left and on the right.

use windows::Win32::Foundation::RECT;

use super::config::DockConfig;
use super::items::Kind;
use super::render::Rect;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Bottom,
    Left,
    Right,
}

/// Space around the icons and between them, as a part of the icon size.
const GAP: f32 = 0.14;
const PAD_ENDS: f32 = 0.08;
/// On the side of the screen edge; the running dots sit in here.
const PAD_LOW: f32 = 0.20;
const PAD_HIGH: f32 = 0.16;
const SEPARATOR: f32 = 0.36;
const CLOCK_WIDTH: f32 = 1.75;
/// How high a bouncing icon jumps.
pub const BOUNCE: f32 = 0.5;
/// Reach of the magnification on each side, in cells.
const LARGEST_ICON: f32 = 96.0;
/// Room for a name next to a side dock, and for one above a bottom dock.
const LABEL_BESIDE: f32 = 320.0;
const LABEL_ABOVE: f32 = 48.0;
const SHADOW: f32 = 18.0;
/// A full dock gets smaller icons, down to this size, before it would leave the screen.
const SMALLEST_FIT: u32 = 16;
const LONGEST: f32 = 0.97;
/// The strip at the screen edge that brings a hidden dock back.
const WAKE: f32 = 2.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geo {
    pub edge: Edge,
    pub mon: RECT,
    pub scale: f32,
    /// Icon size at rest.
    pub icon: f32,
    pub gap: f32,
    pub pad_ends: f32,
    pub pad_low: f32,
    pub pad_high: f32,
    /// Where the panel starts: above the taskbar when that is on the same edge.
    pub floor: f32,
    /// Start of the area the mouse can be in, so the screen edge itself counts too.
    pub base: f32,
    /// Extra size under the mouse, 0.6 = 160 %.
    pub extra: f32,
    /// Icons this many places from the mouse no longer grow.
    pub spread: f32,
    /// Thickness of the window everything is drawn in.
    pub strip: f32,
}

impl Geo {
    /// `base` is the thickness of a taskbar on the same edge.
    pub fn new(cfg: &DockConfig, mon: RECT, scale: f32, base: i32) -> Self {
        let edge = match cfg.position.as_str() {
            "left" => Edge::Left,
            "right" => Edge::Right,
            _ => Edge::Bottom,
        };
        let icon = (cfg.size as f32 * scale).round();
        let part = |p: f32| (icon * p).round();
        let extra = if cfg.magnify { cfg.magnification as f32 / 100.0 - 1.0 } else { 0.0 };
        let base = base as f32;
        let floor = base + (cfg.edge_gap as f32 * scale).round();
        let label = if edge == Edge::Bottom { LABEL_ABOVE } else { LABEL_BESIDE } * scale;
        let largest = LARGEST_ICON * scale;
        // Room for magnified icons even when magnification is off: Ctrl+Shift turns it on.
        let room = cfg.magnification as f32 / 100.0 - 1.0;
        let strip = floor + largest * (PAD_LOW + 1.0 + room) + label.max(largest * BOUNCE) + SHADOW * scale;
        Self {
            edge,
            mon,
            scale,
            icon,
            // Even, so half of it on each side of an icon is a whole pixel.
            gap: (icon * GAP / 2.0).round() * 2.0,
            pad_ends: part(PAD_ENDS),
            pad_low: part(PAD_LOW),
            pad_high: part(PAD_HIGH),
            floor,
            base,
            extra,
            spread: cfg.spread as f32 / 100.0,
            strip: strip.ceil(),
        }
    }

    /// The same dock with icons small enough for all these items to be on the screen.
    pub fn fit(self, cfg: &DockConfig, kinds: &[Kind]) -> Self {
        let mut cfg = cfg.clone();
        loop {
            let g = Self::new(&cfg, self.mon, self.scale, self.base as i32);
            let needs = kinds.iter().map(|&k| g.cell(k)).sum::<f32>() + 2.0 * g.pad_ends;
            if needs <= g.length() * LONGEST || cfg.size <= SMALLEST_FIT {
                return g;
            }
            cfg.size -= 1;
        }
    }

    pub fn length(&self) -> f32 {
        match self.edge {
            Edge::Bottom => (self.mon.right - self.mon.left) as f32,
            _ => (self.mon.bottom - self.mon.top) as f32,
        }
    }

    pub fn upright(&self) -> bool {
        self.edge != Edge::Bottom
    }

    /// Thickness of the panel.
    pub fn thick(&self) -> f32 {
        self.pad_low + self.icon + self.pad_high
    }

    /// Where the icons stand.
    pub fn icon_floor(&self) -> f32 {
        self.floor + self.pad_low
    }

    pub fn reach(&self) -> f32 {
        self.spread * (self.icon + self.gap)
    }

    /// How far the whole dock moves out of the way when it hides.
    pub fn hide_distance(&self) -> f32 {
        self.floor + self.thick() + SHADOW * self.scale
    }

    pub fn wake(&self) -> f32 {
        (WAKE * self.scale).ceil()
    }

    /// Size of an item's picture along the Dock and across it.
    pub fn picture(&self, kind: Kind) -> (f32, f32) {
        match kind {
            Kind::Separator => ((1.0 * self.scale).round().max(1.0), (self.icon * 0.84).round()),
            Kind::Clock if !self.upright() => ((self.icon * CLOCK_WIDTH).round(), self.icon),
            _ => (self.icon, self.icon),
        }
    }

    /// Room an item takes along the Dock, always whole pixels.
    pub fn cell(&self, kind: Kind) -> f32 {
        match kind {
            Kind::Separator => (self.icon * SEPARATOR).round(),
            k => self.picture(k).0 + self.gap,
        }
    }

    /// A box given in dock directions, in pixels of the drawing window.
    pub fn rect(&self, u: f32, v: f32, along: f32, across: f32) -> Rect {
        match self.edge {
            Edge::Bottom => Rect::new(u, self.strip - v - across, along, across),
            Edge::Left => Rect::new(v, u, across, along),
            Edge::Right => Rect::new(self.strip - v - across, u, across, along),
        }
    }

    /// The same box on the screen.
    pub fn screen(&self, u: f32, v: f32, along: f32, across: f32) -> RECT {
        let r = self.rect(u, v, along, across);
        let w = self.window();
        let (x, y) = (w.left as f32 + r.x, w.top as f32 + r.y);
        RECT { left: x.round() as i32, top: y.round() as i32, right: (x + r.w).round() as i32, bottom: (y + r.h).round() as i32 }
    }

    pub fn on_edge(&self, x: i32, y: i32) -> (f32, f32) {
        match self.edge {
            Edge::Bottom => ((x - self.mon.left) as f32, (self.mon.bottom - y) as f32),
            Edge::Left => ((y - self.mon.top) as f32, (x - self.mon.left) as f32),
            Edge::Right => ((y - self.mon.top) as f32, (self.mon.right - x) as f32),
        }
    }

    /// The drawing window on the screen.
    pub fn window(&self) -> RECT {
        let (m, strip) = (self.mon, self.strip as i32);
        match self.edge {
            Edge::Bottom => RECT { top: m.bottom - strip, ..m },
            Edge::Left => RECT { right: m.left + strip, ..m },
            Edge::Right => RECT { left: m.right - strip, ..m },
        }
    }

    /// How far to move the picture so it sits `d` closer to the screen edge.
    pub fn towards_edge(&self, d: f32) -> (f32, f32) {
        match self.edge {
            Edge::Bottom => (0.0, d),
            Edge::Left => (-d, 0.0),
            Edge::Right => (d, 0.0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MON: RECT = RECT { left: 100, top: 50, right: 2020, bottom: 1130 };

    fn geo(position: &str) -> Geo {
        Geo::new(&DockConfig { position: position.into(), ..Default::default() }, MON, 1.25, 40)
    }

    #[test]
    fn a_point_on_the_screen_lands_in_the_box_drawn_there() {
        for side in ["bottom", "left", "right"] {
            let g = geo(side);
            let (u, v) = (300.0, g.icon_floor());
            let r = g.screen(u, v, 60.0, g.icon);
            let (cu, cv) = g.on_edge((r.left + r.right) / 2, (r.top + r.bottom) / 2);
            assert!((cu - (u + 30.0)).abs() <= 1.0, "{side}: {cu}");
            assert!((cv - (v + g.icon / 2.0)).abs() <= 1.0, "{side}: {cv}");
        }
    }

    #[test]
    fn everything_at_rest_is_on_whole_pixels() {
        for size in 32..=96 {
            for scale in [1.0, 1.25, 1.5, 1.75] {
                let g = Geo::new(&DockConfig { size, ..Default::default() }, MON, scale, 0);
                assert_eq!((g.gap / 2.0).fract(), 0.0);
                for k in [Kind::App, Kind::Separator, Kind::Clock] {
                    assert_eq!(g.cell(k).fract(), 0.0);
                }
                assert_eq!(g.icon_floor().fract(), 0.0);
            }
        }
    }

    #[test]
    fn the_window_has_room_for_the_largest_icon_and_its_name() {
        let cfg = DockConfig { size: 96, magnification: 250, ..Default::default() };
        let g = Geo::new(&cfg, MON, 1.0, 48);
        assert!(g.strip > g.icon_floor() + g.icon * 2.5 + 30.0);
        assert!(g.strip > g.icon_floor() + g.icon * (2.5 + BOUNCE));
    }

    #[test]
    fn a_full_dock_shrinks_until_it_is_on_the_screen() {
        let cfg = DockConfig::default();
        let g = geo("bottom");
        assert_eq!(g.fit(&cfg, &[Kind::App; 5]), g, "a few items change nothing");
        let many = [Kind::App; 40];
        let f = g.fit(&cfg, &many);
        assert!(f.icon < g.icon);
        assert!(many.len() as f32 * f.cell(Kind::App) <= f.length());
        assert_eq!(f.strip, g.strip, "the drawing window stays as it is");
        assert_eq!(g.fit(&cfg, &[Kind::App; 500]).icon, 20.0, "and stops at a size that can still be seen");
    }

    #[test]
    fn the_dock_stands_on_the_taskbar() {
        assert_eq!(geo("bottom").floor, 50.0);
        assert_eq!(geo("bottom").window().bottom, MON.bottom);
    }
}
