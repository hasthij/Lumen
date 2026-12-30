//! The Dock page of the settings window.

use super::*;
use crate::dock::config::DockConfig;
use windows::core::w;
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO};
use crate::look;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum DockSlider {
    Size,
    Magnification,
    Spread,
    Speed,
    HideDelay,
    EffectMs,
    Opacity,
    Radius,
    EdgeGap,
    StackFiles,
    Hue,
    Light,
    PadColumns,
    PadRows,
    PadIcon,
    PadBlur,
    PadDim,
}

impl DockSlider {
    /// Smallest and largest value, and the step between two values.
    fn range(self) -> (u32, u32, u32) {
        match self {
            Self::Size => (32, 96, 2),
            Self::Magnification => (110, 250, 5),
            Self::Spread => (150, 400, 10),
            Self::Speed => (50, 200, 5),
            Self::HideDelay => (0, 1500, 50),
            Self::EffectMs => (150, 1200, 10),
            Self::Opacity | Self::Light => (0, 100, 1),
            Self::Radius => (0, 40, 1),
            Self::EdgeGap => (0, 48, 1),
            Self::StackFiles => (1, crate::dock::config::MOST_STACK_FILES, 1),
            Self::Hue => (0, 360, 1),
            Self::PadColumns => (4, 10, 1),
            Self::PadRows => (3, 6, 1),
            Self::PadIcon => (60, 130, 5),
            Self::PadBlur => (0, 100, 1),
            Self::PadDim => (0, 70, 1),
        }
    }

    /// The setting itself; the two colour sliders share `tint` instead.
    fn field(self, c: &mut DockConfig) -> Option<&mut u32> {
        Some(match self {
            Self::Size => &mut c.size,
            Self::Magnification => &mut c.magnification,
            Self::Spread => &mut c.spread,
            Self::Speed => &mut c.speed,
            Self::HideDelay => &mut c.hide_delay_ms,
            Self::EffectMs => &mut c.effect_ms,
            Self::Opacity => &mut c.opacity,
            Self::Radius => &mut c.radius,
            Self::EdgeGap => &mut c.edge_gap,
            Self::StackFiles => &mut c.stack_files,
            Self::PadColumns => &mut c.launchpad_columns,
            Self::PadRows => &mut c.launchpad_rows,
            Self::PadIcon => &mut c.launchpad_icon_size,
            Self::PadBlur => &mut c.launchpad_blur,
            Self::PadDim => &mut c.launchpad_dim,
            Self::Hue | Self::Light => return None,
        })
    }

    fn get(self, c: &DockConfig) -> u32 {
        if let Some(v) = self.field(&mut c.clone()) {
            return *v;
        }
        look::colour_value(&c.tint, self == Self::Hue)
    }

    pub(super) fn position(self, c: &DockConfig) -> f32 {
        let (from, to, _) = self.range();
        (self.get(c) as f32 - from as f32) / (to - from) as f32
    }

    pub(super) fn set(self, c: &mut DockConfig, t: f32) {
        let (from, to, step) = self.range();
        let value = (from + ((t * (to - from) as f32) / step as f32).round() as u32 * step).min(to);
        if let Some(v) = self.field(c) {
            *v = value;
            return;
        }
        c.tint = look::with_colour(&c.tint, self == Self::Hue, value);
    }

    pub(super) fn label(self, c: &DockConfig) -> String {
        let v = self.get(c);
        match self {
            Self::Magnification | Self::Spread | Self::Speed | Self::Opacity | Self::Light | Self::PadIcon | Self::PadBlur | Self::PadDim => format!("{v}%"),
            Self::HideDelay | Self::EffectMs => format!("{v} ms"),
            Self::Size | Self::Radius | Self::EdgeGap => format!("{v} px"),
            Self::StackFiles | Self::PadColumns | Self::PadRows => v.to_string(),
            Self::Hue => format!("{v}°"),
        }
    }
}

/// Asks before the user's pages and folders are thrown out.
unsafe fn confirm_reset(owner: HWND) -> bool {
    let text = w!("Reset Launchpad's layout?\n\nYour pages and folders are replaced by the starting order.");
    MessageBoxW(owner, text, w!("Lumen"), MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES
}

/// The switch called `id`.
fn switch<'a>(c: &'a mut DockConfig, id: &str) -> Option<&'a mut bool> {
    Some(match id {
        "magnify" => &mut c.magnify,
        "reserve" => &mut c.reserve_space,
        "into_icon" => &mut c.minimize_into_icon,
        "hover_previews" => &mut c.hover_previews,
        "click_minimizes" => &mut c.click_minimizes,
        "running" => &mut c.show_running,
        "dots" => &mut c.indicators,
        "recents" => &mut c.recents,
        "bounce" => &mut c.bounce,
        "labels" => &mut c.labels,
        "launchpad" => &mut c.launchpad,
        "lp_labels" => &mut c.launchpad_labels,
        "lp_animate" => &mut c.launchpad_animate,
        "start" => &mut c.start,
        "search" => &mut c.search,
        "tray" => &mut c.tray,
        "bin" => &mut c.recycle_bin,
        "downloads" => &mut c.downloads,
        "clock" => &mut c.clock,
        "blur" => &mut c.blur,
        "taskbar" => &mut c.hide_taskbar,
        _ => return None,
    })
}

pub(super) fn toggle(c: &mut DockConfig, id: &str) {
    if id == "genie" {
        c.minimize_effect = if c.minimize_effect == "genie" { "scale" } else { "genie" }.into();
    } else if let Some(on) = switch(c, id) {
        *on = !*on;
    }
}

pub(super) fn choose(c: &mut DockConfig, id: &str, value: &str) {
    match id {
        "position" => c.position = value.into(),
        "autohide" => c.autohide = value.into(),
        "effect" => c.minimize_effect = value.into(),
        "style" => look::apply(value, &mut c.tint, &mut c.opacity, &mut c.blur),
        _ => {}
    }
}

impl Settings {
    fn dock_switch(&mut self, y: f32, title: &str, desc: &str, id: &'static str) -> f32 {
        let on = switch(&mut self.cfg.dock, id).is_some_and(|on| *on);
        self.toggle_card(y, title, desc, on, Hit::DockSwitch(id))
    }

    fn dock_slider(&mut self, y: f32, title: &str, desc: &str, s: DockSlider) -> f32 {
        self.slider_card(y, title, desc, Slider::Dock(s))
    }

    pub(super) fn page_dock(&mut self, y: f32) -> f32 {
        match self.tab() {
            0 => self.dock_general(y),
            1 => self.dock_icons(y),
            2 => self.dock_windows(y),
            _ => self.dock_look(y),
        }
    }

    fn dock_general(&mut self, mut y: f32) -> f32 {
        let d = self.cfg.dock.clone();
        y = self.toggle_card(y, "Dock", "Mac-style dock with your apps; right-click an icon for more", self.cfg.modules.dock, Hit::Module("dock"));
        let edges = [("left", "Left"), ("bottom", "Bottom"), ("right", "Right")];
        y = self.choice_card(y, "Position", "The screen edge the Dock sits on", &edges, &d.position, |v| Hit::DockChoice("position", v));
        y = self.dock_slider(y, "Icon size", "Shrinks by itself when the Dock gets too long", DockSlider::Size);
        y = self.dock_switch(y, "Magnification", "Icons grow under the mouse", "magnify");
        if d.magnify {
            y = self.dock_slider(y, "Magnified size", "Size of the icon under the mouse", DockSlider::Magnification);
            y = self.dock_slider(y, "Magnification reach", "How many neighbours grow with it", DockSlider::Spread);
        }
        y = self.dock_slider(y, "Animation speed", "Magnifying, sliding and minimizing", DockSlider::Speed);
        let hiding = [("off", "Never"), ("smart", "When covered"), ("on", "Always")];
        y = self.choice_card(y, "Hide the Dock", "It comes back when the mouse touches the edge", &hiding, &d.autohide, |v| Hit::DockChoice("autohide", v));
        if d.autohide == "off" {
            y = self.dock_switch(y, "Keep space free", "Maximized windows stop at the Dock", "reserve");
        } else {
            y = self.dock_slider(y, "Hide after", "How long the mouse must be away", DockSlider::HideDelay);
        }
        self.dock_switch(y, "Hide the Windows taskbar", "Comes back when the Dock is off or Lumen closes", "taskbar")
    }

    fn dock_icons(&mut self, mut y: f32) -> f32 {
        y = self.section("Built-in icons", y);
        y = self.dock_switch(y, "Launchpad", "All your apps on one screen, from the tile at the left end", "launchpad");
        if self.cfg.dock.launchpad {
            let (status, ok) = if !self.cfg.modules.dock {
                ("Dock is off", true)
            } else if self.cfg.dock.launchpad_hotkey.is_empty() {
                ("Click the field to set one", true)
            } else if self.status.launchpad_hotkey_ok {
                ("Works in every app", true)
            } else {
                ("In use by another app or shortcut", false)
            };
            y = self.shortcut_card(y, "Launchpad shortcut", status, ok, "launchpad");
            y = self.launchpad_cards(y);
        }
        y = self.dock_switch(y, "Start", "Opens the Start menu", "start");
        y = self.dock_switch(y, "Search", "Opens Lumen's launcher, or Windows Search when that is off", "search");
        y = self.dock_switch(y, "Downloads", "Click it for your newest downloads", "downloads");
        y = self.dock_slider(y, "Files shown", "Newest first, for Downloads and any folder in the Dock", DockSlider::StackFiles);
        y = self.dock_switch(y, "System tray", "Opens the hidden tray icons right at the Dock", "tray");
        y = self.dock_switch(y, "Recycle Bin", "Drop files on it to delete them", "bin");
        y = self.dock_switch(y, "Clock", "Time and date at the end of the Dock", "clock");
        y = self.section("Apps", y + 8.0);
        y = self.dock_switch(y, "Running apps", "Show open apps that are not kept in the Dock", "running");
        y = self.dock_switch(y, "Recent apps", "Keep the last three closed apps", "recents");
        y = self.dock_switch(y, "Running dots", "A dot under every open app", "dots");
        self.dock_switch(y, "Names", "Show the name above the icon under the mouse", "labels")
    }

    fn launchpad_cards(&mut self, mut y: f32) -> f32 {
        y = self.dock_slider(y, "Launchpad columns", "Apps across one page", DockSlider::PadColumns);
        y = self.dock_slider(y, "Launchpad rows", "Apps down one page; short screens show fewer", DockSlider::PadRows);
        y = self.dock_slider(y, "Launchpad icon size", "Compared with the size that fits the screen", DockSlider::PadIcon);
        y = self.dock_switch(y, "Launchpad names", "Show each app's name under its icon", "lp_labels");
        y = self.dock_slider(y, "Background blur", "How soft the wallpaper behind the apps is", DockSlider::PadBlur);
        y = self.dock_slider(y, "Background darkening", "Makes the names easier to read", DockSlider::PadDim);
        y = self.dock_switch(y, "Launchpad animations", "Zooming, sliding and folders opening", "lp_animate");
        self.card(y, CARD_H, "Arrangement", "Start over: apps and folders as on the first opening");
        self.button(RIGHT, y + CARD_H / 2.0, "Reset layout", Hit::LaunchpadReset);
        y + CARD_STEP
    }

    pub(super) fn reset_launchpad(&mut self) {
        if !unsafe { confirm_reset(self.hwnd) } {
            return;
        }
        if let Err(e) = crate::dock::launchpad::reset_arrangement() {
            crate::warn!("Launchpad's arrangement could not be reset: {e}");
            return;
        }
        self.cfg.dock.launchpad_resets = self.cfg.dock.launchpad_resets.wrapping_add(1);
        self.commit_config();
    }

    fn dock_windows(&mut self, mut y: f32) -> f32 {
        let d = self.cfg.dock.clone();
        let genie = d.minimize_effect == "genie";
        y = self.toggle_card(y, "Genie effect", "A window pours into the Dock and back out, as on a Mac", genie, Hit::DockSwitch("genie"));
        if !genie {
            let effects = [("scale", "Scale"), ("none", "None")];
            y = self.choice_card(y, "Instead", "How a window goes into the Dock and comes back", &effects, &d.minimize_effect, |v| Hit::DockChoice("effect", v));
        }
        if d.minimize_effect != "none" {
            y = self.dock_slider(y, "Effect length", "Shorter is snappier", DockSlider::EffectMs);
        }
        y = self.toggle_card(y, "Show minimized windows in the Dock", "Each gets its own preview, as on a Mac. Off: it stays in the app's icon", !d.minimize_into_icon, Hit::DockSwitch("into_icon"));
        y = self.dock_switch(y, "Window previews on hover", "Rest the mouse on a running app to see its windows. Click one to open it", "hover_previews");
        y = self.dock_switch(y, "Click to minimize", "Clicking the app in front puts its windows away", "click_minimizes");
        self.dock_switch(y, "Bounce", "Icons jump while their app starts", "bounce")
    }

    fn dock_look(&mut self, mut y: f32) -> f32 {
        let d = self.cfg.dock.clone();
        let now = look::style_of(&d.tint, d.opacity, d.blur);
        y = self.style_card(y, now, |v| Hit::DockChoice("style", v));
        y = self.dock_switch(y, "Glass blur", "Off is a flat colour, the lightest to draw", "blur");
        y = self.dock_slider(y, "Tint amount", "How much colour covers the glass", DockSlider::Opacity);
        y = self.dock_slider(y, "Tint hue", "Colour of the panel", DockSlider::Hue);
        y = self.dock_slider(y, "Tint brightness", "From black to bright", DockSlider::Light);
        y = self.dock_slider(y, "Corner radius", "Roundness of the panel", DockSlider::Radius);
        self.dock_slider(y, "Edge gap", "Distance from the screen edge", DockSlider::EdgeGap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [DockSlider; 17] = [
        DockSlider::Size,
        DockSlider::Magnification,
        DockSlider::Spread,
        DockSlider::Speed,
        DockSlider::HideDelay,
        DockSlider::EffectMs,
        DockSlider::Opacity,
        DockSlider::Radius,
        DockSlider::EdgeGap,
        DockSlider::StackFiles,
        DockSlider::Hue,
        DockSlider::Light,
        DockSlider::PadColumns,
        DockSlider::PadRows,
        DockSlider::PadIcon,
        DockSlider::PadBlur,
        DockSlider::PadDim,
    ];

    #[test]
    fn sliders_only_give_values_the_dock_accepts() {
        for s in ALL {
            for t in [0.0, 0.31, 0.5, 1.0] {
                let mut c = DockConfig::default();
                s.set(&mut c, t);
                let mut clamped = c.clone();
                clamped.clamp();
                assert_eq!(c, clamped, "{s:?} at {t}");
                assert!((0.0..=1.0).contains(&s.position(&c)), "{s:?} at {t}");
            }
        }
    }

    #[test]
    fn a_slider_stays_where_it_was_put() {
        let mut c = DockConfig::default();
        for s in ALL.into_iter().filter(|s| *s != DockSlider::Hue && *s != DockSlider::Light) {
            s.set(&mut c, 1.0);
            assert_eq!(s.position(&c), 1.0, "{s:?}");
            s.set(&mut c, 0.0);
            assert_eq!(s.position(&c), 0.0, "{s:?}");
        }
        DockSlider::Light.set(&mut c, 0.5);
        DockSlider::Hue.set(&mut c, 0.5);
        assert!((DockSlider::Hue.position(&c) - 0.5).abs() < 0.02, "{}", c.tint);
        assert!((DockSlider::Light.position(&c) - 0.5).abs() < 0.02, "{}", c.tint);
    }

    #[test]
    fn a_style_sets_colour_amount_and_glass() {
        let mut c = DockConfig::default();
        choose(&mut c, "style", "light");
        assert_eq!(look::style_of(&c.tint, c.opacity, c.blur), "light");
        let light = c.clone();
        choose(&mut c, "style", "no such style");
        assert_eq!(c, light);
    }

    #[test]
    fn the_genie_switch_swaps_the_effect() {
        let mut c = DockConfig::default();
        toggle(&mut c, "genie");
        assert_eq!(c.minimize_effect, "scale");
        toggle(&mut c, "genie");
        assert_eq!(c.minimize_effect, "genie");
    }

    #[test]
    fn a_switch_flips_only_its_own_setting() {
        let before = DockConfig::default();
        let mut c = before.clone();
        toggle(&mut c, "tray");
        assert!(!c.tray);
        toggle(&mut c, "tray");
        toggle(&mut c, "no such switch");
        assert_eq!(c, before);
    }
}
