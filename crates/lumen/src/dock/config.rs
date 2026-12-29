//! The Dock's settings, kept under `[dock]` in config.toml.

use serde::{Deserialize, Serialize};

/// One app kept in the Dock.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DockPin {
    pub name: String,
    /// What a click starts: a program, a file, or `shell:AppsFolder\<id>`.
    pub target: String,
    pub args: String,
    /// The app's Windows identity, when it has one. Matches its windows more exactly than the program path.
    pub aumid: String,
    /// The program its windows belong to.
    pub exe: String,
    /// A picture picked by the user, shown instead of the app's own.
    pub icon: String,
}

/// Dock: Mac-style dock with magnification, running apps and the genie effect.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DockConfig {
    /// "bottom", "left" or "right".
    pub position: String,
    /// Icon size at rest, 32-96.
    pub size: u32,
    pub magnify: bool,
    /// Size of the icon under the mouse, percent of the rest size, 110-250.
    pub magnification: u32,
    /// "off", "on" or "smart" (hides only while a window covers it).
    pub autohide: String,
    pub hide_delay_ms: u32,
    /// Maximized windows stop at the Dock instead of going under it.
    pub reserve_space: bool,
    /// "genie", "scale" or "none".
    pub minimize_effect: String,
    pub effect_ms: u32,
    /// Minimized windows go into their app's icon; off gives each its own tile.
    pub minimize_into_icon: bool,
    /// Clicking the app that is already in front minimizes it.
    pub click_minimizes: bool,
    /// Show running apps that are not kept in the Dock.
    pub show_running: bool,
    pub indicators: bool,
    /// Keep up to three recently used apps in the Dock after they close.
    pub recents: bool,
    pub bounce: bool,
    pub labels: bool,
    pub start: bool,
    pub search: bool,
    pub tray: bool,
    pub recycle_bin: bool,
    pub clock: bool,
    /// How far to each side of the mouse icons grow, percent of one icon's place.
    pub spread: u32,
    /// How fast the Dock and the minimize effect move, percent.
    pub speed: u32,
    /// Blur what is behind the Dock. Off is a flat tint, the cheapest to draw.
    pub blur: bool,
    /// Tint strength, percent.
    pub opacity: u32,
    pub radius: u32,
    /// Panel colour, "#RRGGBB".
    pub tint: String,
    /// Space between the Dock and the screen edge.
    pub edge_gap: u32,
    /// Hide the Windows taskbar while the Dock runs.
    pub hide_taskbar: bool,
    /// The apps pinned to the Windows taskbar were copied in on the first run.
    pub seeded: bool,
    /// Files and folders kept on the right side.
    pub files: Vec<String>,
    pub pinned: Vec<DockPin>,
}

impl Default for DockConfig {
    fn default() -> Self {
        Self {
            position: "bottom".into(),
            size: 48,
            magnify: true,
            magnification: 160,
            spread: 280,
            speed: 100,
            autohide: "smart".into(),
            hide_delay_ms: 200,
            reserve_space: false,
            minimize_effect: "genie".into(),
            effect_ms: 260,
            minimize_into_icon: true,
            click_minimizes: true,
            show_running: true,
            indicators: true,
            recents: false,
            bounce: true,
            labels: true,
            start: true,
            search: true,
            tray: true,
            recycle_bin: true,
            clock: true,
            blur: true,
            opacity: 55,
            radius: 16,
            tint: "#1C1C1E".into(),
            edge_gap: 8,
            hide_taskbar: true,
            seeded: false,
            files: Vec::new(),
            pinned: Vec::new(),
        }
    }
}

impl DockConfig {
    pub fn clamp(&mut self) {
        fn one_of(v: &mut String, allowed: &[&str]) {
            if !allowed.contains(&v.as_str()) {
                *v = allowed[0].into();
            }
        }
        one_of(&mut self.position, &["bottom", "left", "right"]);
        one_of(&mut self.autohide, &["off", "on", "smart"]);
        one_of(&mut self.minimize_effect, &["genie", "scale", "none"]);
        self.size = self.size.clamp(32, 96);
        self.magnification = self.magnification.clamp(110, 250);
        self.spread = self.spread.clamp(150, 400);
        self.speed = self.speed.clamp(50, 200);
        self.hide_delay_ms = self.hide_delay_ms.min(3000);
        self.effect_ms = self.effect_ms.clamp(150, 1200);
        self.opacity = self.opacity.min(100);
        self.radius = self.radius.min(40);
        self.edge_gap = self.edge_gap.min(48);
        if crate::theme::parse_hex(&self.tint).is_none() {
            self.tint = Self::default().tint;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bad_values_are_pulled_back_into_range() {
        let mut c = DockConfig { position: "top".into(), size: 500, magnification: 10, speed: 0, spread: 9000, tint: "blue".into(), ..Default::default() };
        c.clamp();
        assert_eq!((c.speed, c.spread), (50, 400));
        assert_eq!((c.position.as_str(), c.size, c.magnification), ("bottom", 96, 110));
        assert_eq!(c.tint, DockConfig::default().tint);
    }

    #[test]
    fn pins_and_files_survive_saving() {
        let pin = DockPin { name: "Editor".into(), target: r"C:\e.exe".into(), args: "-n \"a b\"".into(), ..Default::default() };
        let c = DockConfig { pinned: vec![pin], files: vec![r"C:\Users".into()], ..Default::default() };
        let back: DockConfig = toml::from_str(&toml::to_string(&c).unwrap()).unwrap();
        assert_eq!(back, c);
    }

    #[test]
    fn an_older_file_gets_the_defaults() {
        let c: DockConfig = toml::from_str("size = 64").unwrap();
        assert_eq!(c, DockConfig { size: 64, ..Default::default() });
    }
}
