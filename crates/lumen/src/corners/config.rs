//! The `[hotcorners]` section of the config.

use serde::{Deserialize, Serialize};

use super::detect::Corner;

/// Every action a corner can have, as `(id, name)`, in the order they are offered.
pub const ACTIONS: [(&str, &str); 15] = [
    ("none", "Nothing"),
    ("task_view", "Task View"),
    ("desktop", "Show desktop"),
    ("launchpad", "Launchpad"),
    ("launcher", "Lumen launcher"),
    ("start", "Start menu"),
    ("notifications", "Notification Center"),
    ("quick_settings", "Quick Settings"),
    ("screensaver", "Start screensaver"),
    ("keep_awake", "Keep awake while resting"),
    ("display_off", "Turn the display off"),
    ("lock", "Lock the screen"),
    ("quick_note", "Quick note"),
    ("open", "Open an app, file or link"),
    ("keys", "Press a keyboard shortcut"),
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct CornerConfig {
    /// One of the ids in `ACTIONS`.
    pub action: String,
    /// Keys that must be held, and no others: "", "ctrl", "alt", "shift", "win" or joined by "+".
    pub modifiers: String,
    /// What "open" opens, or the shortcut "keys" presses.
    pub target: String,
}

impl Default for CornerConfig {
    fn default() -> Self {
        Self { action: "none".into(), modifiers: String::new(), target: String::new() }
    }
}

impl CornerConfig {
    pub fn active(&self) -> bool {
        self.action != "none"
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct HotCornersConfig {
    /// How long the mouse rests in a corner before it acts.
    pub dwell_ms: u32,
    /// How many pixels from the corner count, each way.
    pub size: u32,
    /// Which screen corners count: "primary", "outer" (not shared with another screen) or "each".
    pub monitors: String,
    /// A mark in the corner while it is about to act.
    pub show_hint: bool,
    pub top_left: CornerConfig,
    pub top_right: CornerConfig,
    pub bottom_left: CornerConfig,
    pub bottom_right: CornerConfig,
}

impl Default for HotCornersConfig {
    fn default() -> Self {
        Self {
            dwell_ms: 150,
            size: 4,
            monitors: "outer".into(),
            show_hint: true,
            top_left: CornerConfig::default(),
            top_right: CornerConfig::default(),
            bottom_left: CornerConfig::default(),
            bottom_right: CornerConfig::default(),
        }
    }
}

impl HotCornersConfig {
    pub const MAX_DWELL_MS: u32 = 1000;
    pub const MIN_SIZE: u32 = 1;
    pub const MAX_SIZE: u32 = 20;

    pub fn corner(&self, corner: Corner) -> &CornerConfig {
        match corner {
            Corner::TopLeft => &self.top_left,
            Corner::TopRight => &self.top_right,
            Corner::BottomLeft => &self.bottom_left,
            Corner::BottomRight => &self.bottom_right,
        }
    }

    pub fn corner_mut(&mut self, corner: Corner) -> &mut CornerConfig {
        match corner {
            Corner::TopLeft => &mut self.top_left,
            Corner::TopRight => &mut self.top_right,
            Corner::BottomLeft => &mut self.bottom_left,
            Corner::BottomRight => &mut self.bottom_right,
        }
    }

    pub fn clamp(&mut self) {
        self.dwell_ms = self.dwell_ms.min(Self::MAX_DWELL_MS);
        self.size = self.size.clamp(Self::MIN_SIZE, Self::MAX_SIZE);
        if !["primary", "outer", "each"].contains(&self.monitors.as_str()) {
            self.monitors = "outer".into();
        }
        for corner in Corner::ALL {
            let c = self.corner_mut(corner);
            if !ACTIONS.iter().any(|a| a.0 == c.action) {
                c.action = "none".into();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_set_up_out_of_the_box() {
        let c = HotCornersConfig::default();
        assert!(Corner::ALL.iter().all(|&k| !c.corner(k).active()));
    }

    #[test]
    fn values_out_of_range_are_brought_back() {
        let mut c = HotCornersConfig { dwell_ms: 90_000, size: 0, monitors: "left".into(), ..Default::default() };
        c.top_left.action = "format_disk".into();
        c.top_right.action = "lock".into();
        c.clamp();
        assert_eq!((c.dwell_ms, c.size, c.monitors.as_str()), (1000, 1, "outer"));
        assert_eq!((c.top_left.action.as_str(), c.top_right.action.as_str()), ("none", "lock"));
    }
}
