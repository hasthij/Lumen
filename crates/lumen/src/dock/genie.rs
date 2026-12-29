//! The genie effect as pure geometry: a window is cut into thin strips across the direction it
//! travels, and each strip is placed as a trapezoid. Neighbouring strips share an edge, so the
//! sides look like one continuous curve.
//!
//! Coordinates are (along, across): `along` runs from the far side of the window to the dock,
//! `across` runs along the dock. A bottom dock maps them to (y, x), a side dock to (x, y).

/// One strip in place: from `a0` to `a1` along the way, with the across range at each end.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Strip {
    pub a0: f32,
    pub a1: f32,
    pub c0: (f32, f32),
    pub c1: (f32, f32),
}

/// The window before the effect and the slot it is sucked into. `near` may be smaller than
/// `far` (a dock on the left): the maths only uses the signed distance.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Path {
    /// Window edge away from the dock, and the one next to it.
    pub far: f32,
    pub near: f32,
    pub across: (f32, f32),
    /// Where the icon starts, along the way.
    pub slot: f32,
    pub slot_across: (f32, f32),
}

/// Part of the run in which the sides bend towards the icon.
const BEND_END: f32 = 0.42;
/// The near edge reaches the icon by then...
const NEAR_END: f32 = 0.62;
/// ...and the far edge only starts to follow here.
const FAR_START: f32 = 0.30;

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl Path {
    /// Across range at position `a` once the sides are bent by `bend` (0..1).
    fn sides(&self, a: f32, bend: f32) -> (f32, f32) {
        let way = self.slot - self.far;
        let s = if way.abs() < 1.0 { 1.0 } else { smooth((a - self.far) / way) } * bend;
        (lerp(self.across.0, self.slot_across.0, s), lerp(self.across.1, self.slot_across.1, s))
    }

    /// The strips at progress `t` (0 = the window in place, 1 = gone into the icon).
    pub fn strips(&self, t: f32, count: usize) -> Vec<Strip> {
        let bend = smooth(t / BEND_END);
        let near = lerp(self.near, self.slot, smooth(t / NEAR_END));
        let far = lerp(self.far, self.slot, smooth((t - FAR_START) / (1.0 - FAR_START)));
        let at = |i: usize| {
            let a = lerp(far, near, i as f32 / count as f32);
            (a, self.sides(a, bend))
        };
        (0..count)
            .map(|i| {
                let ((a0, c0), (a1, c1)) = (at(i), at(i + 1));
                Strip { a0, a1, c0, c1 }
            })
            .collect()
    }
}

/// Row-vector 3x3 projective matrix (x, y, 1) -> (x', y', w).
pub type Mat3 = [[f32; 3]; 3];

/// Maps the band `from..to` of a picture `size` wide onto a strip. A plain scale-and-shear
/// cannot make a trapezoid, so this is a perspective matrix; it is exact at both ends.
pub fn band_matrix(from: f32, to: f32, size: f32, s: &Strip) -> Mat3 {
    let len = (to - from).max(1e-3);
    // Keep the widths positive so the matrix can always be computed.
    let (w0, w1) = ((s.c0.1 - s.c0.0).max(0.01), (s.c1.1 - s.c1.0).max(0.01));
    // With local v = 0..1 along the band the depth is 1 at the start and k at the end.
    let k = w0 / w1;
    let g = (k - 1.0) / len;
    let across_u = w0 / size.max(1e-3);
    let across_v = (s.c1.0 * k - s.c0.0) / len;
    let along_v = (s.a1 * k - s.a0) / len;
    [
        [across_u, 0.0, 0.0],
        [across_v, along_v, g],
        [s.c0.0 - across_v * from, s.a0 - along_v * from, 1.0 - g * from],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path() -> Path {
        Path { far: 100.0, near: 700.0, across: (200.0, 1200.0), slot: 1000.0, slot_across: (900.0, 950.0) }
    }

    fn apply(m: &Mat3, x: f32, y: f32) -> (f32, f32) {
        let w = x * m[0][2] + y * m[1][2] + m[2][2];
        ((x * m[0][0] + y * m[1][0] + m[2][0]) / w, (x * m[0][1] + y * m[1][1] + m[2][1]) / w)
    }

    #[test]
    fn starts_as_the_untouched_window_and_ends_inside_the_icon() {
        let p = path();
        let s = p.strips(0.0, 20);
        assert_eq!((s[0].a0, s[19].a1), (100.0, 700.0));
        assert!(s.iter().all(|s| s.c0 == (200.0, 1200.0) && s.c1 == (200.0, 1200.0)));
        for s in p.strips(1.0, 20) {
            assert_eq!((s.a0, s.a1), (1000.0, 1000.0));
            assert_eq!(s.c0, (900.0, 950.0));
        }
    }

    #[test]
    fn strips_share_edges_and_stay_in_order_the_whole_way() {
        for path in [path(), Path { far: 1500.0, near: 700.0, slot: 80.0, ..path() }] {
            let dir = (path.slot - path.far).signum();
            for i in 0..=50 {
                let s = path.strips(i as f32 / 50.0, 32);
                for w in s.windows(2) {
                    assert_eq!((w[0].a1, w[0].c1), (w[1].a0, w[1].c0));
                }
                assert!(s.iter().all(|s| (s.a1 - s.a0) * dir >= -1e-3));
            }
        }
    }

    #[test]
    fn band_matrix_lands_on_all_four_corners() {
        let s = Strip { a0: 300.0, a1: 340.0, c0: (210.0, 1100.0), c1: (400.0, 1000.0) };
        let m = band_matrix(50.0, 80.0, 640.0, &s);
        for (from, to) in [((0.0, 50.0), (210.0, 300.0)), ((640.0, 50.0), (1100.0, 300.0)), ((0.0, 80.0), (400.0, 340.0)), ((640.0, 80.0), (1000.0, 340.0))] {
            let got = apply(&m, from.0, from.1);
            assert!((got.0 - to.0).abs() < 0.05 && (got.1 - to.1).abs() < 0.05, "{from:?}: {got:?} != {to:?}");
        }
    }

    #[test]
    fn a_window_already_at_the_dock_edge_gives_finite_numbers() {
        let p = Path { far: 1000.0, near: 1000.0, ..path() };
        for s in p.strips(0.5, 4) {
            assert!(band_matrix(0.0, 0.0, 0.0, &s).iter().flatten().all(|v| v.is_finite()));
        }
    }
}
