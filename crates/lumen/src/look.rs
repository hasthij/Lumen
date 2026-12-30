//! The colour of the top bar, its menus and the Dock: ready-made styles and the ink that stays readable on them.

use crate::rainmeter::skin::{Item, Rgba, Scene};

pub const DARK_TINT: &str = "#1C2026";
const SOLID: &str = "solid";

/// Ready colours for a solid panel: colour and name.
pub const COLOURS: [(&str, &str); 6] = [
    ("#000000", "Ultra black"),
    (DARK_TINT, "Graphite"),
    ("#14213D", "Navy"),
    ("#10231C", "Forest"),
    ("#2A1420", "Wine"),
    ("#ECEEF2", "Paper"),
];

const LIGHT_INK: [f32; 3] = [0.96, 0.96, 0.97];
const DARK_INK: [f32; 3] = [0.09, 0.09, 0.11];
/// Below this opacity the desktop shows through too much to count on the tint.
const TINT_SHOWS: f32 = 0.35;

/// A ready-made style: id, name, tint, opacity in percent, glass blur.
pub const STYLES: [(&str, &str, &str, u32, bool); 5] = [
    ("dark", "Dark", DARK_TINT, 75, true),
    ("light", "Light", "#ECEEF2", 78, true),
    ("glass", "Frosted", DARK_TINT, 42, true),
    ("clear", "Clear glass", DARK_TINT, 18, true),
    ("solid", "Solid", DARK_TINT, 100, false),
];

/// The style these settings are, or "" once one of them was changed by hand.
pub fn style_of(tint: &str, opacity: u32, blur: bool) -> &'static str {
    if opacity >= 100 && !blur {
        return SOLID;
    }
    STYLES.iter().find(|s| s.2.eq_ignore_ascii_case(tint) && s.3 == opacity && s.4 == blur).map_or("", |s| s.0)
}

/// Puts a ready-made style on these settings. Solid keeps the colour that was picked.
pub fn apply(id: &str, tint: &mut String, opacity: &mut u32, blur: &mut bool) {
    let Some(&(_, _, style_tint, style_opacity, style_blur)) = STYLES.iter().find(|s| s.0 == id) else { return };
    (*opacity, *blur) = (style_opacity, style_blur);
    if id != SOLID {
        *tint = style_tint.into();
    }
}

/// The hue (0-360) or brightness (0-100) of a tint, for its slider.
pub fn colour_value(tint: &str, hue: bool) -> u32 {
    let (h, _, v) = crate::theme::to_hsv(crate::theme::parse_hex(tint).unwrap_or_default());
    if hue { h.round() as u32 } else { (v * 100.0).round() as u32 }
}

/// The tint with its hue or brightness replaced.
pub fn with_colour(tint: &str, hue: bool, value: u32) -> String {
    /// Strong enough to see the hue, still calm behind icons.
    const SATURATION: f32 = 0.45;
    const DARKEST_HUE: f32 = 0.15;
    let (h, s, v) = crate::theme::to_hsv(crate::theme::parse_hex(tint).unwrap_or_default());
    crate::theme::to_hex(if hue {
        crate::theme::hsv(value as f32, SATURATION, v.max(DARKEST_HUE))
    } else {
        crate::theme::hsv(h, s, value as f32 / 100.0)
    })
}

/// Whether text on this panel has to be dark.
pub fn is_light(tint: [f32; 3], alpha: f32) -> bool {
    let [r, g, b] = tint;
    alpha >= TINT_SHOWS && 0.2126 * r + 0.7152 * g + 0.0722 * b > 0.55
}

pub fn ink(light: bool) -> [f32; 3] {
    if light {
        DARK_INK
    } else {
        LIGHT_INK
    }
}

/// The colour of a panel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    pub tint: [f32; 3],
    pub alpha: f32,
    pub blur: bool,
}

impl Default for Look {
    fn default() -> Self {
        Self::new(DARK_TINT, 75, true)
    }
}

impl Look {
    pub fn new(tint: &str, opacity: u32, blur: bool) -> Self {
        let tint = crate::theme::parse_hex(tint).or_else(|| crate::theme::parse_hex(DARK_TINT)).unwrap_or_default();
        Self { tint, alpha: opacity.min(100) as f32 / 100.0, blur }
    }

    pub fn background(self, solid: bool) -> Rgba {
        let [r, g, b] = self.tint;
        [r, g, b, if solid { 1.0 } else { self.alpha }]
    }

    /// The light a pane of glass catches: a bright lower edge. Nothing on a panel that lets
    /// nothing through.
    pub fn glass(self, width: f32, height: f32, solid: bool) -> Vec<Item> {
        const EDGE: f32 = 0.08;
        const EDGE_HEIGHT: f32 = 1.0;
        if solid || !self.blur || self.alpha >= 1.0 {
            return Vec::new();
        }
        vec![Item::Rect { x: 0.0, y: height - EDGE_HEIGHT, w: width, h: EDGE_HEIGHT, radius: 0.0, fill: [1.0, 1.0, 1.0, EDGE], stroke: [0.0; 4], stroke_width: 0.0 }]
    }

    /// Recolours a scene drawn in the dark style: `panel` becomes `to`, and on a light panel the
    /// near-white ink and the white washes turn dark.
    pub fn paint(scene: &mut Scene, panel: Rgba, to: Rgba) {
        let light = is_light([to[0], to[1], to[2]], to[3]);
        let change = |c: &mut Rgba| {
            if c[..3] == panel[..3] && c[3] > 0.0 {
                *c = [to[0], to[1], to[2], if c[3] == panel[3] { to[3] } else { c[3] }];
            } else if light && c[..3] == LIGHT_INK {
                c[..3].copy_from_slice(&DARK_INK);
            } else if light && c[..3] == [1.0; 3] && c[3] < 0.5 {
                c[..3].copy_from_slice(&[0.0; 3]);
            }
        };
        for item in &mut scene.items {
            match item {
                Item::Rect { fill, stroke, .. } => {
                    change(fill);
                    change(stroke);
                }
                Item::Text { color, .. } => change(color),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_see_through_blurred_panel_catches_light() {
        assert_eq!(Look::new(DARK_TINT, 42, true).glass(800.0, 26.0, false).len(), 1);
        assert!(Look::new(DARK_TINT, 42, true).glass(800.0, 26.0, true).is_empty());
        assert!(Look::new(DARK_TINT, 100, true).glass(800.0, 26.0, false).is_empty());
        assert!(Look::new(DARK_TINT, 42, false).glass(800.0, 26.0, false).is_empty());
    }

    fn rect(fill: Rgba) -> Item {
        Item::Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0, radius: 0.0, fill, stroke: [0.0; 4], stroke_width: 0.0 }
    }

    fn fills(scene: &Scene) -> Vec<Rgba> {
        scene.items.iter().filter_map(|i| match i { Item::Rect { fill, .. } => Some(*fill), _ => None }).collect()
    }

    #[test]
    fn every_style_is_recognised_again_and_a_hand_made_one_is_none() {
        for (id, _, tint, opacity, blur) in STYLES {
            assert_eq!(style_of(tint, opacity, blur), id);
        }
        assert_eq!(style_of(DARK_TINT, 74, true), "");
    }

    #[test]
    fn solid_keeps_the_picked_colour_and_the_others_bring_their_own() {
        let (mut tint, mut opacity, mut blur) = ("#000000".to_string(), 75, true);
        apply("solid", &mut tint, &mut opacity, &mut blur);
        assert_eq!((tint.as_str(), opacity, blur), ("#000000", 100, false));
        assert_eq!(style_of(&tint, opacity, blur), "solid");
        apply("light", &mut tint, &mut opacity, &mut blur);
        assert_eq!(style_of(&tint, opacity, blur), "light");
    }

    #[test]
    fn only_a_bright_panel_that_shows_gets_dark_ink() {
        assert!(is_light([0.9; 3], 0.8));
        assert!(!is_light([0.9; 3], 0.1));
        assert!(!is_light([0.1; 3], 1.0));
    }

    #[test]
    fn a_bad_colour_and_too_much_opacity_fall_back() {
        let look = Look::new("nonsense", 500, true);
        assert_eq!(look.tint, Look::default().tint);
        assert_eq!(look.alpha, 1.0);
    }

    #[test]
    fn painting_swaps_the_panel_and_darkens_ink_on_light() {
        let panel = [0.11, 0.125, 0.15, 0.75];
        let mut scene = Scene { items: vec![rect(panel), rect([0.96, 0.96, 0.97, 0.35]), rect([1.0, 1.0, 1.0, 0.14]), rect([1.0; 4])], ..Default::default() };
        let look = Look::new("#ECEEF2", 80, true);
        Look::paint(&mut scene, panel, look.background(false));
        assert_eq!(fills(&scene), [look.background(false), [0.09, 0.09, 0.11, 0.35], [0.0, 0.0, 0.0, 0.14], [1.0; 4]]);
    }
}
