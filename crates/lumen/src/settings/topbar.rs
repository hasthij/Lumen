//! The Top bar page of the settings window.

use super::*;
use crate::config::TopBarConfig;
use crate::look;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum TopSlider {
    Opacity,
    Hue,
    Light,
}

impl TopSlider {
    fn most(self) -> u32 {
        if self == Self::Hue { 360 } else { 100 }
    }

    fn get(self, c: &TopBarConfig) -> u32 {
        match self {
            Self::Opacity => c.opacity,
            Self::Hue | Self::Light => look::colour_value(&c.tint, self == Self::Hue),
        }
    }

    pub(super) fn position(self, c: &TopBarConfig) -> f32 {
        self.get(c) as f32 / self.most() as f32
    }

    pub(super) fn set(self, c: &mut TopBarConfig, t: f32) {
        let value = (t.clamp(0.0, 1.0) * self.most() as f32).round() as u32;
        match self {
            Self::Opacity => c.opacity = value,
            Self::Hue | Self::Light => c.tint = look::with_colour(&c.tint, self == Self::Hue, value),
        }
    }

    pub(super) fn label(self, c: &TopBarConfig) -> String {
        let v = self.get(c);
        if self == Self::Hue { format!("{v}°") } else { format!("{v}%") }
    }
}

/// The switch called `id`.
fn switch<'a>(c: &'a mut TopBarConfig, id: &str) -> Option<&'a mut bool> {
    Some(match id {
        "blur" => &mut c.blur,
        "menus" => &mut c.menus,
        "search" => &mut c.search,
        "percent" => &mut c.battery_percent,
        "snap" => &mut c.snap,
        "tray" => &mut c.tray,
        "battery" => &mut c.battery,
        "volume" => &mut c.volume,
        "wifi" => &mut c.wifi,
        "controls" => &mut c.controls,
        "clock" => &mut c.clock,
        _ => return None,
    })
}

pub(super) fn toggle(c: &mut TopBarConfig, id: &str) {
    if let Some(on) = switch(c, id) {
        *on = !*on;
    }
}

pub(super) fn choose(c: &mut TopBarConfig, id: &str, value: &str) {
    match id {
        "autohide" => c.autohide = value.into(),
        "style" => look::apply(value, &mut c.tint, &mut c.opacity, &mut c.blur),
        // A picked colour is shown as it is: solid.
        "colour" => {
            if let Some(&(colour, _)) = look::COLOURS.iter().find(|s| s.0 == value) {
                (c.tint, c.opacity, c.blur) = (colour.into(), 100, false);
            }
        }
        _ => {}
    }
}

impl Settings {
    /// The ready-made styles the Dock and the top bar share.
    pub(super) fn style_card(&mut self, y: f32, current: &str, hit: fn(&'static str) -> Hit) -> f32 {
        let styles = look::STYLES.map(|s| (s.0, s.1));
        self.choice_card(y, "Style", "Fine-tune it below", &styles, current, hit)
    }

    /// A row of ready colours for a solid bar; the sliders below make any other one.
    fn colour_card(&mut self, y: f32, current: &str) -> f32 {
        const STEP: f32 = 34.0;
        let name = look::COLOURS.iter().find(|s| s.0.eq_ignore_ascii_case(current)).map_or("Your own mix", |s| s.1);
        self.card(y, CARD_H, "Solid colour", name);
        let first = RIGHT - STEP * (look::COLOURS.len() as f32 - 0.5);
        for (i, (colour, _)) in look::COLOURS.iter().enumerate() {
            let [r, g, b] = crate::theme::parse_hex(colour).unwrap_or_default();
            let selected = colour.eq_ignore_ascii_case(current);
            self.swatch(first + STEP * i as f32, y + CARD_H / 2.0, rgba(r, g, b, 1.0), selected, Hit::TopBarChoice("colour", colour));
        }
        y + CARD_STEP
    }

    fn top_switch(&mut self, y: f32, title: &str, desc: &str, id: &'static str) -> f32 {
        let on = switch(&mut self.cfg.topbar, id).is_some_and(|on| *on);
        self.toggle_card(y, title, desc, on, Hit::TopBarSwitch(id))
    }

    pub(super) fn page_topbar(&mut self, y: f32) -> f32 {
        if self.tab() == 0 { self.top_general(y) } else { self.top_look(y) }
    }

    fn top_general(&mut self, mut y: f32) -> f32 {
        y = self.toggle_card(y, "Top bar", "Menus on the left, status and clock on the right", self.cfg.modules.topbar, Hit::Module("topbar"));
        let hiding = [("off", "Never"), ("smart", "When covered"), ("on", "Always")];
        let now = self.cfg.topbar.autohide.clone();
        y = self.choice_card(y, "Hide the top bar", "It comes back when the mouse touches the top edge", &hiding, &now, |v| Hit::TopBarChoice("autohide", v));
        y = self.section("Show", y + 8.0);
        y = self.top_switch(y, "Menus", "The app's own menus where it has them, else File, Edit and View", "menus");
        y = self.top_switch(y, "Search", "The magnifier on the right", "search");
        y = self.top_switch(y, "Window layouts", "Snaps the window in front", "snap");
        y = self.top_switch(y, "Tray arrow", "Opens the notification area icons", "tray");
        y = self.top_switch(y, "Battery", "Shown on computers that have one", "battery");
        y = self.top_switch(y, "Battery percentage", "The number beside the battery", "percent");
        y = self.top_switch(y, "Volume", "The speaker", "volume");
        y = self.top_switch(y, "Wi-Fi", "Whether there is a connection", "wifi");
        y = self.top_switch(y, "Quick settings", "The two switches", "controls");
        self.top_switch(y, "Clock", "Date and time", "clock")
    }

    fn top_look(&mut self, mut y: f32) -> f32 {
        let c = self.cfg.topbar.clone();
        y = self.style_card(y, look::style_of(&c.tint, c.opacity, c.blur), |v| Hit::TopBarChoice("style", v));
        y = self.colour_card(y, &c.tint);
        y = self.top_switch(y, "Glass blur", "Blurs what is behind the bar", "blur");
        y = self.slider_card(y, "Opacity", "Lower is more transparent", Slider::Top(TopSlider::Opacity));
        y = self.slider_card(y, "Tint hue", "Colour of the bar and its menus", Slider::Top(TopSlider::Hue));
        self.slider_card(y, "Tint brightness", "Text turns dark on a bright bar", Slider::Top(TopSlider::Light))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sliders_stay_in_range_and_where_put() {
        let mut c = TopBarConfig::default();
        for s in [TopSlider::Opacity, TopSlider::Light] {
            for t in [0.0, 0.5, 1.0] {
                s.set(&mut c, t);
                assert!((s.position(&c) - t).abs() < 0.02, "{s:?} at {t}");
            }
        }
        TopSlider::Light.set(&mut c, 0.6);
        TopSlider::Hue.set(&mut c, 0.5);
        assert!((TopSlider::Hue.position(&c) - 0.5).abs() < 0.02, "{}", c.tint);
    }

    #[test]
    fn switches_and_styles_change_only_their_own_settings() {
        let before = TopBarConfig::default();
        let mut c = before.clone();
        toggle(&mut c, "menus");
        assert!(!c.menus);
        toggle(&mut c, "menus");
        toggle(&mut c, "no such switch");
        choose(&mut c, "style", "no such style");
        assert_eq!(c, before);
        choose(&mut c, "style", "solid");
        assert_eq!((c.opacity, c.blur), (100, false));
        choose(&mut c, "colour", "#000000");
        assert_eq!((c.tint.as_str(), c.opacity, c.blur), ("#000000", 100, false));
    }
}
