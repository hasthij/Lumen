//! Where the hot corners are and when one is due to act. No Windows calls, so all of it is tested.

/// How far the mouse has to leave a corner before it can act again.
const REARM_PX: i32 = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    pub const ALL: [Corner; 4] = [Self::TopLeft, Self::TopRight, Self::BottomLeft, Self::BottomRight];

    pub fn is_left(self) -> bool {
        matches!(self, Self::TopLeft | Self::BottomLeft)
    }

    pub fn is_top(self) -> bool {
        matches!(self, Self::TopLeft | Self::TopRight)
    }
}

/// A rectangle in screen pixels; `right` and `bottom` are one past the last pixel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Area {
    pub fn holds(&self, x: i32, y: i32) -> bool {
        (self.left..self.right).contains(&x) && (self.top..self.bottom).contains(&y)
    }

    fn grown(&self, by: i32) -> Area {
        Area { left: self.left - by, top: self.top - by, right: self.right + by, bottom: self.bottom + by }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Screen {
    pub area: Area,
    pub primary: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Zone {
    pub corner: Corner,
    pub area: Area,
}

/// The `size`-pixel squares that count, for the corners `wanted` and the screens `monitors` picks.
pub fn zones(screens: &[Screen], monitors: &str, size: i32, wanted: impl Fn(Corner) -> bool) -> Vec<Zone> {
    let mut out = Vec::new();
    for screen in screens.iter().filter(|s| monitors != "primary" || s.primary) {
        for corner in Corner::ALL.into_iter().filter(|&c| wanted(c)) {
            if monitors == "outer" && shared(screens, &screen.area, corner) {
                continue;
            }
            let a = screen.area;
            let (left, right) = if corner.is_left() { (a.left, a.left + size) } else { (a.right - size, a.right) };
            let (top, bottom) = if corner.is_top() { (a.top, a.top + size) } else { (a.bottom - size, a.bottom) };
            out.push(Zone { corner, area: Area { left, top, right, bottom } });
        }
    }
    out
}

/// Whether another screen carries on past this corner, so the mouse would slide on through it.
fn shared(screens: &[Screen], a: &Area, corner: Corner) -> bool {
    let (x, out_x) = if corner.is_left() { (a.left, a.left - 1) } else { (a.right - 1, a.right) };
    let (y, out_y) = if corner.is_top() { (a.top, a.top - 1) } else { (a.bottom - 1, a.bottom) };
    [(out_x, y), (x, out_y), (out_x, out_y)].iter().any(|&(px, py)| screens.iter().any(|s| s.area.holds(px, py)))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Idle,
    /// Resting in a zone, waiting out the delay.
    Armed(Zone),
    /// Has acted, or started here: nothing more until the mouse is well away from every corner.
    Spent,
}

/// What a movement calls for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Nothing,
    /// Start the delay for this zone.
    Arm(Zone),
    /// The mouse left before the delay was over.
    Disarm,
}

#[derive(Debug)]
pub struct Detector {
    state: State,
}

impl Default for Detector {
    /// Starts spent, so a mouse already resting in a corner sets nothing off.
    fn default() -> Self {
        Self { state: State::Spent }
    }
}

impl Detector {
    pub fn moved(&mut self, x: i32, y: i32, zones: &[Zone]) -> Step {
        let hit = zones.iter().find(|z| z.area.holds(x, y)).copied();
        let near = zones.iter().any(|z| z.area.grown(REARM_PX).holds(x, y));
        match (self.state, hit) {
            (State::Spent, _) if !near => {
                self.state = State::Idle;
                Step::Nothing
            }
            (State::Spent, _) => Step::Nothing,
            (State::Armed(armed), Some(zone)) if armed == zone => Step::Nothing,
            (_, Some(zone)) => {
                self.state = State::Armed(zone);
                Step::Arm(zone)
            }
            (State::Armed(_), None) => {
                self.state = State::Idle;
                Step::Disarm
            }
            (State::Idle, None) => Step::Nothing,
        }
    }

    /// The main button went down: whoever clicked in a corner was after what is there.
    pub fn pressed(&mut self) -> Step {
        if !matches!(self.state, State::Armed(_)) {
            return Step::Nothing;
        }
        self.state = State::Spent;
        Step::Disarm
    }

    /// The delay is over: the zone to act on, if the mouse is still in it.
    pub fn dwelled(&mut self, x: i32, y: i32) -> Option<Zone> {
        let State::Armed(zone) = self.state else { return None };
        if !zone.area.holds(x, y) {
            self.state = State::Idle;
            return None;
        }
        self.state = State::Spent;
        Some(zone)
    }
}

#[cfg(test)]
#[path = "detect_tests.rs"]
mod tests;
