//! The Hot corners page of the settings window.

use windows::core::HSTRING;

use super::*;
use crate::config::HotCornersConfig;
use crate::corners::config::ACTIONS;
use crate::corners::detect::Corner;

/// The keys a corner can ask to have held, as `(id, name)`.
const MODIFIERS: [(&str, &str); 5] = [("", "No key"), ("ctrl", "Ctrl"), ("alt", "Alt"), ("shift", "Shift"), ("win", "Win")];
const PICTURE_H: f32 = 200.0;
const PICTURE_PAD: f32 = 12.0;
const SIZES: u32 = HotCornersConfig::MAX_SIZE - HotCornersConfig::MIN_SIZE;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum CornerSlider {
    Dwell,
    Size,
}

impl CornerSlider {
    pub(super) fn position(self, c: &HotCornersConfig) -> f32 {
        match self {
            Self::Dwell => c.dwell_ms as f32 / HotCornersConfig::MAX_DWELL_MS as f32,
            Self::Size => c.size.saturating_sub(HotCornersConfig::MIN_SIZE) as f32 / SIZES as f32,
        }
    }

    pub(super) fn set(self, c: &mut HotCornersConfig, t: f32) {
        let t = t.clamp(0.0, 1.0);
        match self {
            Self::Dwell => c.dwell_ms = (t * HotCornersConfig::MAX_DWELL_MS as f32).round() as u32,
            Self::Size => c.size = HotCornersConfig::MIN_SIZE + (t * SIZES as f32).round() as u32,
        }
    }

    pub(super) fn label(self, c: &HotCornersConfig) -> String {
        match self {
            Self::Dwell => format!("{} ms", c.dwell_ms),
            Self::Size => format!("{} px", c.size),
        }
    }
}

fn corner_name(corner: Corner) -> &'static str {
    match corner {
        Corner::TopLeft => "Top left",
        Corner::TopRight => "Top right",
        Corner::BottomLeft => "Bottom left",
        Corner::BottomRight => "Bottom right",
    }
}

/// The shortcut field of a corner's "press a keyboard shortcut" action.
fn shortcut_id(corner: Corner) -> &'static str {
    match corner {
        Corner::TopLeft => "corner_top_left",
        Corner::TopRight => "corner_top_right",
        Corner::BottomLeft => "corner_bottom_left",
        Corner::BottomRight => "corner_bottom_right",
    }
}

/// The corner a shortcut field belongs to.
pub(super) fn shortcut_corner(id: &str) -> Option<Corner> {
    Corner::ALL.into_iter().find(|&c| shortcut_id(c) == id)
}

fn action_name(id: &str) -> &'static str {
    ACTIONS.iter().find(|a| a.0 == id).map_or(ACTIONS[0].1, |a| a.1)
}

/// Whether resting in a corner on this could run code, or reach out over the network.
fn risky(target: &str) -> bool {
    const PROGRAMS: [&str; 10] = [".exe", ".bat", ".cmd", ".com", ".ps1", ".vbs", ".js", ".msi", ".scr", ".lnk"];
    let t = target.to_ascii_lowercase();
    t.starts_with(r"\\") || PROGRAMS.iter().any(|ext| t.ends_with(ext))
}

/// Asks before a pasted program or network path is set to run from a corner.
unsafe fn confirm_target(owner: HWND, target: &str) -> bool {
    let text = HSTRING::from(format!("Resting the mouse in this corner will run:\n\n{target}\n\nUse it?"));
    MessageBoxW(owner, &text, w!("Lumen"), MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES
}

/// `current` with the key `id` added or taken away; "" clears them all.
pub(super) fn toggle_modifier(current: &str, id: &str) -> String {
    if id.is_empty() {
        return String::new();
    }
    let held = |name: &str| current.split('+').any(|p| p.trim().eq_ignore_ascii_case(name));
    let keys: Vec<&str> = MODIFIERS.iter().skip(1).map(|m| m.0).filter(|&k| held(k) != (k == id)).collect();
    keys.join("+")
}

/// What a pasted clipboard gives "open": its first non-empty line, unquoted.
fn pasted_target(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line.trim_matches('"');
    (!line.is_empty()).then(|| line.to_string())
}

/// A menu of every action at the mouse. `None` when dismissed.
unsafe fn pick_action(owner: HWND, current: &str, launchpad: bool) -> Option<&'static str> {
    let menu = CreatePopupMenu().map_err(|e| crate::warn!("no action menu: {e}")).ok()?;
    for (i, (id, name)) in ACTIONS.iter().enumerate().filter(|(_, a)| launchpad || a.0 != "launchpad") {
        let checked = if *id == current { MF_CHECKED } else { MF_UNCHECKED };
        if let Err(e) = AppendMenuW(menu, MF_STRING | checked, i + 1, &HSTRING::from(*name)) {
            crate::warn!("action menu is short of {name}: {e}");
        }
    }
    let mut at = windows::Win32::Foundation::POINT::default();
    if let Err(e) = GetCursorPos(&mut at) {
        crate::warn!("cannot place the action menu: {e}");
    }
    let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, at.x, at.y, 0, owner, None);
    if let Err(e) = DestroyMenu(menu) {
        crate::warn!("action menu was not freed: {e}");
    }
    ACTIONS.get((picked.0 as usize).checked_sub(1)?).map(|a| a.0)
}

impl Settings {
    pub(super) fn corner_pick_action(&mut self, corner: Corner) {
        let current = self.cfg.hotcorners.corner(corner).action.clone();
        let Some(id) = (unsafe { pick_action(self.hwnd, &current, self.has_launchpad()) }) else { return };
        if id != current {
            let c = self.cfg.hotcorners.corner_mut(corner);
            c.action = id.into();
            // A file path means nothing as a shortcut, nor the other way round.
            c.target.clear();
            self.commit_config();
        }
    }

    /// Launchpad is part of the Dock: no Dock, no Launchpad.
    fn has_launchpad(&self) -> bool {
        self.cfg.modules.dock && self.cfg.dock.launchpad
    }

    pub(super) fn corner_choose_file(&mut self, corner: Corner) {
        let picked = unsafe { pick_file(self.hwnd, w!("Open from this corner"), w!("All files"), w!("*.*")) };
        if let Some(path) = picked {
            self.cfg.hotcorners.corner_mut(corner).target = path;
            self.commit_config();
        }
    }

    pub(super) fn corner_paste(&mut self, corner: Corner) {
        let Some(target) = crate::island::clip::read(self.hwnd).and_then(|(_, text)| pasted_target(&text)) else { return };
        if risky(&target) && !unsafe { confirm_target(self.hwnd, &target) } {
            return;
        }
        self.cfg.hotcorners.corner_mut(corner).target = target;
        self.commit_config();
    }

    pub(super) fn page_corners(&mut self, y: f32) -> f32 {
        if self.tab() == 0 { self.corners_general(y) } else { self.corners_behaviour(y) }
    }

    fn corners_general(&mut self, mut y: f32) -> f32 {
        y = self.toggle_card(y, "Hot corners", "Rest the mouse in a corner to set something off", self.cfg.modules.hotcorners, Hit::Module("hotcorners"));
        y = self.screen_picture(y);
        for corner in Corner::ALL {
            if self.cfg.hotcorners.corner(corner).active() {
                y = self.corner_cards(corner, y + 8.0);
            }
        }
        y
    }

    /// A screen with what each corner does on a button in that corner.
    fn screen_picture(&mut self, y: f32) -> f32 {
        let screen = Rect::new(CONTENT_X, y + 8.0, CONTENT_W, PICTURE_H);
        self.canvas.fill(screen, CONTROL_RADIUS, ink(LINE));
        self.canvas.fill(Rect::new(screen.x + 1.0, screen.y + 1.0, screen.w - 2.0, screen.h - 2.0), CONTROL_RADIUS, ink(BG));
        for corner in Corner::ALL {
            let text = format!("{}  ▾", action_name(&self.cfg.hotcorners.corner(corner).action));
            let width = self.canvas.measure(&text, Font::Text, 14.0, 400) + 36.0;
            let right = if corner.is_left() { screen.x + PICTURE_PAD + width } else { screen.x + screen.w - PICTURE_PAD };
            let cy = if corner.is_top() { screen.y + PICTURE_PAD + 18.0 } else { screen.y + screen.h - PICTURE_PAD - 18.0 };
            self.button(right, cy, &text, Hit::CornerAction(corner));
        }
        let hint = "Click a corner to choose what it does";
        self.canvas.text(hint, Rect::new(screen.x, screen.y + screen.h / 2.0 - 10.0, screen.w, 20.0), Font::Text, 13.0, 400, ink(MUT), Align::Center);
        screen.y + screen.h + 8.0
    }

    fn corner_cards(&mut self, corner: Corner, mut y: f32) -> f32 {
        let c = self.cfg.hotcorners.corner(corner).clone();
        y = self.section(corner_name(corner), y);
        let desc = if c.action == "launchpad" && !self.has_launchpad() {
            "Launchpad needs the Dock, with Launchpad switched on"
        } else if corner == Corner::TopRight {
            "Next to the close button: a held key avoids accidents"
        } else {
            "Without the keys, the corner does nothing"
        };
        self.card(y, CARD_H, "Only while holding", desc);
        // Several keys can be held at once, so each is lit on its own.
        let mut right = RIGHT;
        for (id, name) in MODIFIERS.into_iter().rev() {
            let on = if id.is_empty() { c.modifiers.is_empty() } else { toggle_modifier(&c.modifiers, id).len() < c.modifiers.len() };
            let hit = Hit::CornerModifier(corner, id);
            let lit = [(name, hit)];
            let width = self.canvas.measure(name, Font::Text, 13.0, 400) + 32.0;
            self.segmented(right, y + CARD_H / 2.0, &lit, if on { 0 } else { usize::MAX });
            right -= width + 4.0;
        }
        y += CARD_STEP;
        match c.action.as_str() {
            "keys" => {
                let status = if c.target.is_empty() { "Click the field, then press the keys" } else { "Pressed when the corner acts" };
                self.shortcut_card(y, "Shortcut", status, !c.target.is_empty(), shortcut_id(corner))
            }
            "open" => {
                let desc = if c.target.is_empty() { "Choose a file or app, or paste a link" } else { &c.target };
                self.card(y, CARD_H, "", "");
                self.canvas.text("Opens", Rect::new(CONTENT_X + 4.0, y + 14.0, 300.0, 20.0), Font::Text, 14.0, 400, ink(TX), Align::Left);
                self.canvas.text(desc, Rect::new(CONTENT_X + 4.0, y + 35.0, 540.0, 18.0), Font::Text, 13.0, 400, ink(MUT), Align::Left);
                let x = self.button(RIGHT, y + CARD_H / 2.0, "Choose file", Hit::CornerChooseFile(corner));
                self.button(x - 8.0, y + CARD_H / 2.0, "Paste link", Hit::CornerPaste(corner));
                y + CARD_STEP
            }
            _ => y,
        }
    }

    fn corners_behaviour(&mut self, mut y: f32) -> f32 {
        y = self.slider_card(y, "Rest before acting", "Longer avoids setting one off by passing by", Slider::Corner(CornerSlider::Dwell));
        y = self.slider_card(y, "Corner size", "How close to the very corner counts", Slider::Corner(CornerSlider::Size));
        let monitors = [("primary", "Main screen"), ("outer", "Outer corners"), ("each", "Every screen")];
        let now = self.cfg.hotcorners.monitors.clone();
        y = self.choice_card(y, "Screens", "Outer skips corners two screens share", &monitors, &now, Hit::CornerMonitors);
        self.toggle_card(y, "Show a mark", "A quarter circle while the corner is about to act", self.cfg.hotcorners.show_hint, Hit::CornerHint)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sliders_reach_their_ends_and_stay_where_put() {
        let mut c = HotCornersConfig::default();
        CornerSlider::Size.set(&mut c, -1.0);
        assert_eq!(c.size, HotCornersConfig::MIN_SIZE);
        CornerSlider::Size.set(&mut c, 2.0);
        assert_eq!(c.size, HotCornersConfig::MAX_SIZE);
        CornerSlider::Dwell.set(&mut c, 0.25);
        assert_eq!((c.dwell_ms, CornerSlider::Dwell.position(&c)), (250, 0.25));
    }

    #[test]
    fn each_corner_has_its_own_shortcut_field() {
        for corner in Corner::ALL {
            assert_eq!(shortcut_corner(shortcut_id(corner)), Some(corner));
        }
        assert_eq!(shortcut_corner("launcher"), None);
    }

    #[test]
    fn modifiers_are_switched_one_at_a_time() {
        assert_eq!(toggle_modifier("", "shift"), "shift");
        assert_eq!(toggle_modifier("shift", "ctrl"), "ctrl+shift");
        assert_eq!(toggle_modifier("Ctrl+Shift", "ctrl"), "shift");
        assert_eq!(toggle_modifier("ctrl+alt", ""), "");
    }

    #[test]
    fn programs_and_network_paths_are_asked_about() {
        assert!(risky(r"C:\Tools\run.EXE") && risky(r"\\host\share\a.txt") && risky("x.ps1"));
        assert!(!risky("https://example.org") && !risky(r"C:\notes.txt"));
    }

    #[test]
    fn a_pasted_link_is_trimmed_to_its_first_line() {
        assert_eq!(pasted_target("\n  \"C:\\a b.exe\"  \nmore").as_deref(), Some("C:\\a b.exe"));
        assert_eq!(pasted_target("  \n \"\" "), None);
    }
}
