//! Dock geometry: where every icon sits, with and without magnification.
//!
//! Everything runs along one axis (left to right, or top to bottom for a side dock). The
//! rest layout never moves while the mouse is over the dock. Magnification is a stretch
//! *around the cursor*: the point under the cursor stays exactly where it is and the rest is
//! pushed outwards. So the icon under the cursor is always the same one it would be at rest,
//! and growing icons can never push themselves out from under the mouse. That feedback loop
//! is what makes docks vibrate.

use std::f32::consts::PI;

/// One slot along the dock. `grow` runs 0..1 while an item appears or leaves.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cell {
    pub len: f32,
    pub grow: f32,
}

impl Cell {
    fn size(&self) -> f32 {
        self.len * self.grow
    }
}

/// A slot after magnification.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placed {
    pub start: f32,
    pub end: f32,
    /// Size relative to rest, `grow` included.
    pub scale: f32,
}

impl Placed {
    pub fn center(&self) -> f32 {
        (self.start + self.end) / 2.0
    }
}

/// The stretch around the cursor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Lens {
    pub cursor: f32,
    /// Extra size right at the cursor: 0 = none, 1 = twice as big.
    pub extra: f32,
    /// How far the effect reaches on each side.
    pub reach: f32,
}

impl Lens {
    /// Where a point of the rest layout ends up. This is the integral of a raised cosine, so
    /// both position and size change smoothly as the cursor moves.
    pub fn map(&self, x: f32) -> f32 {
        if self.extra <= 0.0 || self.reach <= 0.0 {
            return x;
        }
        let d = (x - self.cursor).clamp(-self.reach, self.reach);
        let push = self.extra / 2.0 * (d + self.reach / PI * (PI * d / self.reach).sin());
        x + push
    }
}

pub fn total(cells: &[Cell]) -> f32 {
    cells.iter().map(Cell::size).sum()
}

/// Rest position of every slot, starting at 0.
pub fn rest(cells: &[Cell]) -> Vec<(f32, f32)> {
    let mut x = 0.0;
    cells
        .iter()
        .map(|c| {
            let start = x;
            x += c.size();
            (start, x)
        })
        .collect()
}

pub fn place(cells: &[Cell], lens: &Lens) -> Vec<Placed> {
    rest(cells)
        .into_iter()
        .zip(cells)
        .map(|((a, b), c)| {
            let (start, end) = (lens.map(a), lens.map(b));
            Placed { start, end, scale: if c.len > 0.0 { (end - start) / c.len } else { 0.0 } }
        })
        .collect()
}

/// The slot under a rest-layout position.
pub fn hit(cells: &[Cell], x: f32) -> Option<usize> {
    rest(cells).iter().position(|&(a, b)| x >= a && x < b)
}

/// Critically damped spring, solved exactly so any frame time gives the same path and it
/// can never overshoot or blow up after a long frame.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Spring {
    pub pos: f32,
    pub vel: f32,
}

impl Spring {
    pub fn at(pos: f32) -> Self {
        Self { pos, vel: 0.0 }
    }

    /// Moves towards `target`; true while still moving. `eps` is the distance that no longer shows.
    pub fn step(&mut self, target: f32, omega: f32, dt: f32, eps: f32) -> bool {
        let x = self.pos - target;
        if x.abs() < eps && self.vel.abs() < eps * omega {
            *self = Self::at(target);
            return false;
        }
        let c = self.vel + omega * x;
        let k = (-omega * dt).exp();
        self.pos = target + (x + c * dt) * k;
        self.vel = (self.vel - omega * c * dt) * k;
        true
    }
}

/// Height of a bouncing icon, 0..1 of the bounce height, `t` seconds after it started.
pub fn bounce(t: f32, period: f32) -> f32 {
    let p = (t / period).fract();
    4.0 * p * (1.0 - p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cells(n: usize) -> Vec<Cell> {
        vec![Cell { len: 56.0, grow: 1.0 }; n]
    }

    fn lens(cursor: f32) -> Lens {
        Lens { cursor, extra: 0.8, reach: 160.0 }
    }

    #[test]
    fn nothing_moves_without_magnification() {
        let c = cells(6);
        let placed = place(&c, &Lens { cursor: 100.0, extra: 0.0, reach: 160.0 });
        for (p, (a, b)) in placed.iter().zip(rest(&c)) {
            assert_eq!((p.start, p.end, p.scale), (a, b, 1.0));
        }
    }

    #[test]
    fn the_icon_under_the_cursor_never_changes_because_of_magnification() {
        let c = cells(10);
        let mut x = 0.0;
        while x < total(&c) {
            for extra in [0.0, 0.1, 0.5, 1.0, 1.5] {
                let placed = place(&c, &Lens { cursor: x, extra, reach: 160.0 });
                let seen = placed.iter().position(|p| x >= p.start && x < p.end);
                assert_eq!(seen, hit(&c, x), "cursor {x}, extra {extra}");
            }
            x += 0.5;
        }
    }

    #[test]
    fn icons_touch_and_never_overlap() {
        let placed = place(&cells(9), &lens(217.3));
        for w in placed.windows(2) {
            assert!((w[0].end - w[1].start).abs() < 1e-3);
            assert!(w[0].end > w[0].start);
        }
    }

    #[test]
    fn a_one_pixel_mouse_step_moves_no_icon_by_more_than_the_extra_size() {
        let c = cells(12);
        let mut before = place(&c, &lens(0.0));
        for x in 1..total(&c) as i32 {
            let now = place(&c, &lens(x as f32));
            for (a, b) in before.iter().zip(&now) {
                assert!((a.start - b.start).abs() <= 0.8 + 1e-3);
                assert!((a.scale - b.scale).abs() < 0.03);
            }
            before = now;
        }
    }

    #[test]
    fn sweeping_one_way_never_moves_an_icon_back_and_forth() {
        let c = cells(12);
        let mut before = place(&c, &lens(0.0));
        for x in 1..(total(&c) * 4.0) as i32 {
            let now = place(&c, &lens(x as f32 / 4.0));
            for (a, b) in before.iter().zip(&now) {
                assert!(b.start <= a.start + 1e-3);
            }
            before = now;
        }
    }

    #[test]
    fn the_icon_at_the_cursor_is_the_biggest_and_far_ones_stay_at_rest() {
        let c = cells(12);
        let placed = place(&c, &lens(56.0 * 5.5));
        let biggest = placed.iter().map(|p| p.scale).fold(0.0, f32::max);
        assert_eq!(placed[5].scale, biggest);
        assert!(biggest > 1.7 && biggest <= 1.8);
        assert!((placed[0].scale - 1.0).abs() < 1e-3);
    }

    #[test]
    fn a_leaving_item_takes_no_room() {
        let mut c = cells(3);
        c[1].grow = 0.0;
        assert_eq!(total(&c), 112.0);
        assert_eq!(hit(&c, 60.0), Some(2));
        assert_eq!(place(&c, &lens(60.0))[1].scale, 0.0);
    }

    #[test]
    fn outside_the_dock_hits_nothing() {
        assert_eq!(hit(&cells(3), -1.0), None);
        assert_eq!(hit(&cells(3), 168.0), None);
        assert_eq!(hit(&[], 0.0), None);
    }

    #[test]
    fn spring_path_does_not_depend_on_the_frame_rate_and_never_overshoots() {
        let (mut fine, mut coarse) = (Spring::at(0.0), Spring::at(0.0));
        for _ in 0..100 {
            fine.step(1.0, 20.0, 0.001, 1e-5);
            assert!(fine.pos <= 1.0);
        }
        coarse.step(1.0, 20.0, 0.1, 1e-5);
        assert!((fine.pos - coarse.pos).abs() < 1e-3);
        while coarse.step(1.0, 20.0, 0.5, 1e-3) {}
        assert_eq!(coarse, Spring::at(1.0));
    }

    #[test]
    fn bounce_starts_and_lands_on_the_dock() {
        assert_eq!(bounce(0.0, 0.6), 0.0);
        assert!((bounce(0.3, 0.6) - 1.0).abs() < 1e-5);
        assert!(bounce(0.6, 0.6) < 1e-5);
    }
}
