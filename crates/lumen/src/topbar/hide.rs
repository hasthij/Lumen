//! When the bar is on screen under the "Hide Automatically" and "Hide Behind Windows" settings,
//! and the slide in and out.

use std::time::Duration;

/// How often the pointer and the windows are looked at while the bar may hide.
pub const POLL_MS: u32 = 100;
/// Looks with the pointer away from the bar before it goes again.
const LEAVE_POLLS: u8 = 3;
pub const SLIDE: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Mode {
    /// Always shown, with its own strip of the desktop.
    #[default]
    Off,
    /// Hidden until the pointer reaches the top of the screen.
    On,
    /// Hidden only while a window is maximized or lies where the bar is.
    Smart,
}

impl Mode {
    pub fn parse(s: &str) -> Self {
        match s {
            "off" => Self::Off,
            "on" => Self::On,
            _ => Self::Smart,
        }
    }

    pub fn shows(self, covered: bool, revealed: bool) -> bool {
        match self {
            Self::Off => true,
            Self::On => revealed,
            Self::Smart => !covered || revealed,
        }
    }
}

/// Where the pointer is, as far as revealing the bar goes.
#[derive(Clone, Copy, Default)]
pub struct Pointer {
    /// Pixels below the top of the bar's screen; `None` when it is on another screen.
    pub below_top: Option<i32>,
    pub button_down: bool,
}

#[derive(Default)]
pub struct Reveal {
    revealed: bool,
    away: u8,
}

impl Reveal {
    /// Takes one look and says whether the bar is called up. `menu_open` keeps it there.
    pub fn look(&mut self, at: Pointer, height: i32, menu_open: bool) -> bool {
        let over = at.below_top.is_some_and(|y| y < height);
        // A button held down means a window or a file is being dragged to the edge.
        let at_edge = at.below_top == Some(0) && !at.button_down;
        if menu_open || (self.revealed && over) || at_edge {
            self.revealed = true;
            self.away = 0;
        } else if self.revealed {
            self.away += 1;
            if self.away >= LEAVE_POLLS {
                self.revealed = false;
            }
        }
        self.revealed
    }
}

/// How far out of the screen the bar is, 0 (all there) to 1, a part `t` of the way through a slide.
pub fn slide(from: f32, shown: bool, t: f32) -> f32 {
    let to = if shown { 0.0 } else { 1.0 };
    let left = 1.0 - t.clamp(0.0, 1.0);
    to + (from - to) * left * left * left
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(y: i32) -> Pointer {
        Pointer { below_top: Some(y), button_down: false }
    }

    #[test]
    fn each_mode_shows_the_bar_when_it_should() {
        assert!(Mode::Off.shows(true, false));
        assert!(!Mode::On.shows(false, false));
        assert!(Mode::On.shows(false, true));
        assert!(Mode::Smart.shows(false, false));
        assert!(!Mode::Smart.shows(true, false));
        assert!(Mode::Smart.shows(true, true));
    }

    #[test]
    fn the_top_edge_calls_the_bar_and_it_leaves_after_a_moment() {
        let mut r = Reveal::default();
        assert!(!r.look(at(5), 35, false), "near the edge is not at it");
        assert!(r.look(at(0), 35, false));
        assert!(r.look(at(20), 35, false), "stays while the pointer is over it");
        assert!(r.look(at(200), 35, false));
        assert!(r.look(at(200), 35, false));
        assert!(!r.look(at(200), 35, false));
    }

    #[test]
    fn dragging_to_the_edge_does_not_call_it_and_an_open_menu_keeps_it() {
        let mut r = Reveal::default();
        assert!(!r.look(Pointer { below_top: Some(0), button_down: true }, 35, false));
        for _ in 0..10 {
            assert!(r.look(at(400), 35, true));
        }
    }

    #[test]
    fn a_slide_ends_where_it_was_going() {
        assert_eq!(slide(1.0, true, 0.0), 1.0);
        assert_eq!(slide(1.0, true, 1.0), 0.0);
        assert_eq!(slide(0.0, false, 2.0), 1.0);
    }

    #[test]
    fn known_names_are_read_and_nonsense_is_smart() {
        assert_eq!((Mode::parse("off"), Mode::parse("on"), Mode::parse("smart")), (Mode::Off, Mode::On, Mode::Smart));
        assert_eq!(Mode::parse("sometimes"), Mode::Smart);
    }
}
