//! What the top bar shows and where: a pure layout from a `State` to a drawing.

use crate::rainmeter::skin::{Item, Rgba, Scene, TextStyle};

/// Height of the bar, in 96-DPI units.
pub const HEIGHT: f32 = 28.0;
const EDGE: f32 = 8.0;
const PAD: f32 = 8.0;
const GAP: f32 = 6.0;
const TEXT_SIZE: f32 = 13.0;
const GLYPH_SIZE: f32 = 15.0;
const HOVER_INSET: f32 = 3.0;
const HOVER_RADIUS: f32 = 5.0;

pub const BACKGROUND: Rgba = [0.11, 0.125, 0.15, 0.75];
const INK: Rgba = [0.96, 0.96, 0.97, 1.0];
const DIMMED: Rgba = [0.96, 0.96, 0.97, 0.35];
const HOVER: Rgba = [1.0, 1.0, 1.0, 0.14];
const CHARGING: Rgba = [0.19, 0.82, 0.35, 1.0];
const MICROPHONE_DOT: Rgba = [1.0, 0.62, 0.04, 1.0];
/// One dot, as on a Mac: the camera's stands for both.
fn background(solid: bool) -> Rgba {
    let [r, g, b, a] = BACKGROUND;
    [r, g, b, if solid { 1.0 } else { a }]
}

fn privacy_dot(camera: bool, microphone: bool) -> Option<Rgba> {
    camera.then_some(CAMERA_DOT).or(microphone.then_some(MICROPHONE_DOT))
}

const CAMERA_DOT: Rgba = CHARGING;
const DOT: f32 = 7.0;
const CLEAR: Rgba = [0.0; 4];

const CHEVRON: char = '\u{E70D}';
const WIFI: char = '\u{E701}';
const SEARCH: char = '\u{E721}';
const MUTED: char = '\u{E74F}';
const SPEAKER: [char; 4] = ['\u{E992}', '\u{E993}', '\u{E994}', '\u{E995}'];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Zone {
    Start,
    App,
    File,
    Edit,
    View,
    Window,
    Help,
    /// A title of the app's own menu bar, by its place there.
    Menu(u8),
    Snap,
    Tray,
    Battery,
    Volume,
    Wifi,
    Search,
    Controls,
    /// The dots saying the microphone or camera is in use.
    Privacy,
    Clock,
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct State {
    pub app: String,
    /// "Tue Dec 29  8:39 AM"
    pub clock: String,
    /// Percent and whether the charger is in; `None` without a battery.
    pub battery: Option<(u8, bool)>,
    /// Level 0-100 and mute; `None` without a speaker.
    pub volume: Option<(u8, bool)>,
    pub online: bool,
    /// An app is listening or watching.
    pub microphone: bool,
    pub camera: bool,
    /// Windows asks for no transparency.
    pub solid: bool,
    /// Parts switched off in the settings.
    pub off: Off,
    /// The app's own menu titles; empty for one whose menus cannot be read.
    pub native: Vec<super::appmenu::Title>,
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Off {
    pub menus: bool,
    pub search: bool,
    pub battery_percent: bool,
    pub snap: bool,
    pub tray: bool,
    pub battery: bool,
    pub volume: bool,
    pub wifi: bool,
    pub controls: bool,
    pub clock: bool,
}

impl Off {
    pub fn new(cfg: &crate::config::TopBarConfig) -> Self {
        Self {
            menus: !cfg.menus,
            search: !cfg.search,
            battery_percent: !cfg.battery_percent,
            snap: !cfg.snap,
            tray: !cfg.tray,
            battery: !cfg.battery,
            volume: !cfg.volume,
            wifi: !cfg.wifi,
            controls: !cfg.controls,
            clock: !cfg.clock,
        }
    }

    fn hides(self, zone: Zone) -> bool {
        match zone {
            Zone::Search => self.search,
            Zone::Snap => self.snap,
            Zone::Tray => self.tray,
            Zone::Battery => self.battery,
            Zone::Volume => self.volume,
            Zone::Wifi => self.wifi,
            Zone::Controls => self.controls,
            Zone::Clock => self.clock,
            _ => false,
        }
    }
}

/// Where a zone lies along the bar, in 96-DPI units.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Span {
    pub zone: Zone,
    pub x: f32,
    pub w: f32,
}

pub fn zone_at(spans: &[Span], x: f32) -> Option<Zone> {
    spans.iter().find(|s| x >= s.x && x < s.x + s.w).map(|s| s.zone)
}

fn text_style(weight: u32) -> TextStyle {
    TextStyle { face: "Segoe UI".into(), size: TEXT_SIZE, weight, italic: false, spacing: [0.0; 3] }
}

fn glyph_style(size: f32) -> TextStyle {
    TextStyle { face: "Segoe Fluent Icons".into(), size, weight: 400, italic: false, spacing: [0.0; 3] }
}

fn battery_glyph(percent: u8, charging: bool) -> char {
    let tenth = u32::from(percent.min(100) / 10);
    let code = match (tenth, charging) {
        (10, false) => 0xE83F,
        (10, true) => 0xEA93,
        (t, false) => 0xE850 + t,
        (t, true) => 0xE85A + t,
    };
    char::from_u32(code).unwrap_or('\u{E83F}')
}

fn speaker_glyph(level: u8, muted: bool) -> char {
    if muted {
        return MUTED;
    }
    SPEAKER[match level {
        0 => 0,
        1..=33 => 1,
        34..=66 => 2,
        _ => 3,
    }]
}

fn rect(x: f32, y: f32, w: f32, h: f32, radius: f32, fill: Rgba) -> Item {
    Item::Rect { x, y, w, h, radius, fill, stroke: CLEAR, stroke_width: 0.0 }
}

fn outline(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Item {
    Item::Rect { x, y, w, h, radius, fill: CLEAR, stroke: INK, stroke_width: 1.2 }
}

/// The four-pane Windows mark, 13 units wide.
fn logo(x: f32, out: &mut Vec<Item>) {
    const PANE: f32 = 6.0;
    let top = (HEIGHT - 2.0 * PANE - 1.0) / 2.0;
    for (col, row) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
        out.push(rect(x + col * (PANE + 1.0), top + row * (PANE + 1.0), PANE, PANE, 0.5, INK));
    }
}

/// Window-arranging mark: one tall pane beside two short ones, 16 units wide.
fn snap(x: f32, out: &mut Vec<Item>) {
    let top = (HEIGHT - 13.0) / 2.0;
    out.push(outline(x, top, 7.0, 13.0, 1.5));
    out.push(outline(x + 9.0, top, 7.0, 5.5, 1.5));
    out.push(outline(x + 9.0, top + 7.5, 7.0, 5.5, 1.5));
}

/// The macOS Control Centre mark: two switches, 16 units wide.
fn controls(x: f32, out: &mut Vec<Item>) {
    let top = (HEIGHT - 14.0) / 2.0;
    out.push(outline(x, top, 16.0, 6.0, 3.0));
    out.push(rect(x + 1.0, top + 1.0, 4.0, 4.0, 2.0, INK));
    out.push(rect(x, top + 8.0, 16.0, 6.0, 3.0, INK));
    out.push(rect(x + 11.0, top + 9.0, 4.0, 4.0, 2.0, background(true)));
}

enum Part {
    Text(String, TextStyle, Rgba),
    Logo,
    Snap,
    Controls,
    Dot(Rgba),
}

pub type Measure<'a> = dyn FnMut(&str, &TextStyle) -> (f32, f32) + 'a;

fn width_of(part: &Part, measure: &mut Measure) -> f32 {
    match part {
        Part::Text(text, style, _) => measure(text, style).0,
        Part::Logo => 13.0,
        Part::Snap | Part::Controls => 16.0,
        Part::Dot(_) => DOT,
    }
}

fn draw(part: Part, x: f32, measure: &mut Measure, out: &mut Vec<Item>) {
    match part {
        Part::Text(text, style, color) => {
            let y = (HEIGHT - measure(&text, &style).1) / 2.0;
            out.push(Item::Text { text, style, color, x, y, stretch: 1.0 });
        }
        Part::Logo => logo(x, out),
        Part::Snap => snap(x, out),
        Part::Controls => controls(x, out),
        Part::Dot(color) => out.push(rect(x, (HEIGHT - DOT) / 2.0, DOT, DOT, DOT / 2.0, color)),
    }
}

fn glyph(c: char, size: f32, color: Rgba) -> Part {
    Part::Text(c.to_string(), glyph_style(size), color)
}

fn label(text: &str, weight: u32) -> Part {
    Part::Text(text.to_string(), text_style(weight), INK)
}

/// The menus beside the app's name.
const MENUS: [(Zone, &str); 5] = [(Zone::File, "File"), (Zone::Edit, "Edit"), (Zone::View, "View"), (Zone::Window, "Window"), (Zone::Help, "Help")];

/// The app's own titles where it has them, else the general ones. There is always a Window menu.
fn menus(state: &State) -> Vec<(Zone, &str)> {
    if state.off.menus {
        return Vec::new();
    }
    if state.native.is_empty() {
        return MENUS.to_vec();
    }
    let own = state.native.iter().map(|t| (Zone::Menu(t.position), t.label.as_str()));
    let window = (!state.native.iter().any(|t| t.label == "Window")).then_some((Zone::Window, "Window"));
    own.chain(window).collect()
}

fn left(state: &State) -> Vec<(Zone, Vec<Part>)> {
    let mut zones = vec![(Zone::Start, vec![Part::Logo])];
    if !state.app.is_empty() {
        zones.push((Zone::App, vec![label(&state.app, 700)]));
        for (zone, name) in menus(state) {
            zones.push((zone, vec![label(name, 400)]));
        }
    }
    zones
}

fn right(state: &State) -> Vec<(Zone, Vec<Part>)> {
    let mut zones = vec![(Zone::Snap, vec![Part::Snap]), (Zone::Tray, vec![glyph(CHEVRON, 11.0, INK)])];
    if let Some((percent, charging)) = state.battery {
        let color = if charging { CHARGING } else { INK };
        let text = (!state.off.battery_percent).then(|| label(&format!("{percent}%"), 400));
        zones.push((Zone::Battery, text.into_iter().chain([glyph(battery_glyph(percent, charging), 17.0, color)]).collect()));
    }
    if let Some((level, muted)) = state.volume {
        zones.push((Zone::Volume, vec![glyph(speaker_glyph(level, muted), GLYPH_SIZE, INK)]));
    }
    zones.push((Zone::Wifi, vec![glyph(WIFI, GLYPH_SIZE, if state.online { INK } else { DIMMED })]));
    zones.push((Zone::Search, vec![glyph(SEARCH, GLYPH_SIZE, INK)]));
    zones.push((Zone::Controls, vec![Part::Controls]));
    if let Some(dot) = privacy_dot(state.camera, state.microphone) {
        zones.push((Zone::Privacy, vec![Part::Dot(dot)]));
    }
    zones.push((Zone::Clock, vec![label(&state.clock, 600)]));
    zones.retain(|(zone, _)| !state.off.hides(*zone));
    zones
}

/// The whole bar, `width` units wide, and where its clickable parts ended up.
pub fn layout(state: &State, width: f32, hover: Option<Zone>, measure: &mut Measure) -> (Scene, Vec<Span>) {
    let sized = |zones: Vec<(Zone, Vec<Part>)>, measure: &mut Measure| {
        zones
            .into_iter()
            .map(|(zone, parts)| {
                let gaps = GAP * parts.len().saturating_sub(1) as f32;
                let w = parts.iter().map(|p| width_of(p, measure)).sum::<f32>() + gaps + 2.0 * PAD;
                (Span { zone, x: 0.0, w: w.ceil() }, parts)
            })
            .collect::<Vec<_>>()
    };
    let mut start = sized(left(state), measure);
    let mut end = sized(right(state), measure);
    let mut x = EDGE;
    for (span, _) in &mut start {
        span.x = x;
        x += span.w;
    }
    let mut x = width - EDGE - end.iter().map(|(s, _)| s.w).sum::<f32>();
    // Where the two sides would meet, the menus give way, last first, as on a Mac.
    let room = x;
    start.retain(|(s, _)| matches!(s.zone, Zone::Start | Zone::App) || s.x + s.w <= room);
    for (span, _) in &mut end {
        span.x = x;
        x += span.w;
    }

    let mut items = vec![rect(0.0, 0.0, width, HEIGHT, 0.0, background(state.solid))];
    let mut spans = Vec::new();
    for (span, parts) in start.into_iter().chain(end) {
        if hover == Some(span.zone) {
            items.push(rect(span.x, HOVER_INSET, span.w, HEIGHT - 2.0 * HOVER_INSET, HOVER_RADIUS, HOVER));
        }
        let mut x = span.x + PAD;
        for part in parts {
            let w = width_of(&part, measure);
            draw(part, x, measure, &mut items);
            x += w + GAP;
        }
        spans.push(span);
    }
    let scene = Scene { items, width: width.ceil() as u32, height: HEIGHT as u32, fixed: (true, true), ..Default::default() };
    (scene, spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: f32 = 1536.0;

    fn measure(text: &str, style: &TextStyle) -> (f32, f32) {
        (text.chars().count() as f32 * style.size / 2.0, style.size * 1.3)
    }

    fn state() -> State {
        State { app: "Editor".into(), clock: "Tue Dec 29  8:39 AM".into(), battery: Some((100, true)), volume: Some((50, false)), online: true, microphone: false, camera: false, ..Default::default() }
    }

    fn zones(s: &State) -> Vec<Span> {
        layout(s, WIDTH, None, &mut measure).1
    }

    #[test]
    fn zones_run_left_to_right_without_overlapping_and_stay_on_the_bar() {
        let spans = zones(&state());
        for pair in spans.windows(2) {
            assert!(pair[0].x + pair[0].w <= pair[1].x, "{pair:?}");
        }
        assert_eq!(spans[0].zone, Zone::Start);
        assert_eq!(spans.last().map(|s| (s.zone, s.x + s.w)), Some((Zone::Clock, WIDTH - EDGE)));
    }

    #[test]
    fn parts_the_machine_lacks_are_left_out() {
        let bare = State { app: String::new(), battery: None, volume: None, ..state() };
        let shown: Vec<Zone> = zones(&bare).iter().map(|s| s.zone).collect();
        assert!(!shown.contains(&Zone::App) && !shown.contains(&Zone::Battery) && !shown.contains(&Zone::Volume), "{shown:?}");
        assert!(!shown.contains(&Zone::File), "{shown:?}");
    }

    #[test]
    fn parts_switched_off_are_left_out() {
        let off = State { off: Off { menus: true, search: true, battery_percent: true, ..Default::default() }, ..state() };
        let spans = zones(&off);
        assert!(!spans.iter().any(|s| matches!(s.zone, Zone::File | Zone::Help | Zone::Search)), "{spans:?}");
        let battery = |spans: &[Span]| spans.iter().find(|s| s.zone == Zone::Battery).map_or(0.0, |s| s.w);
        assert!(battery(&spans) < battery(&zones(&state())));
    }

    #[test]
    fn dots_show_only_while_the_microphone_or_camera_is_used() {
        assert!(!zones(&state()).iter().any(|s| s.zone == Zone::Privacy));
        let one = zones(&State { microphone: true, ..state() });
        let two = zones(&State { microphone: true, camera: true, ..state() });
        let width = |spans: &[Span]| spans.iter().find(|s| s.zone == Zone::Privacy).map(|s| s.w);
        assert_eq!(width(&two), width(&one));
        assert_eq!(privacy_dot(true, true), Some(CAMERA_DOT));
        assert_eq!(privacy_dot(false, true), Some(MICROPHONE_DOT));
    }

    #[test]
    fn the_app_name_is_followed_by_its_menus() {
        let shown: Vec<Zone> = zones(&state()).iter().map(|s| s.zone).take(7).collect();
        assert_eq!(shown, [Zone::Start, Zone::App, Zone::File, Zone::Edit, Zone::View, Zone::Window, Zone::Help]);
    }

    #[test]
    fn an_apps_own_titles_replace_the_general_ones() {
        let title = |label: &str, position| super::super::appmenu::Title { label: label.into(), position };
        let own = State { native: vec![title("File", 0), title("Create", 1)], ..state() };
        let shown: Vec<Zone> = zones(&own).iter().map(|s| s.zone).take(5).collect();
        assert_eq!(shown, [Zone::Start, Zone::App, Zone::Menu(0), Zone::Menu(1), Zone::Window]);
    }

    #[test]
    fn each_status_icon_can_be_switched_off_on_its_own() {
        let cfg = crate::config::TopBarConfig { wifi: false, clock: false, ..Default::default() };
        let shown: Vec<Zone> = zones(&State { off: Off::new(&cfg), ..state() }).iter().map(|s| s.zone).collect();
        assert!(!shown.contains(&Zone::Wifi) && !shown.contains(&Zone::Clock), "{shown:?}");
        assert!(shown.contains(&Zone::Volume) && shown.contains(&Zone::Controls), "{shown:?}");
    }

    #[test]
    fn menus_give_way_to_the_status_icons_on_a_narrow_bar() {
        let spans = layout(&state(), 520.0, None, &mut measure).1;
        for pair in spans.windows(2) {
            assert!(pair[0].x + pair[0].w <= pair[1].x, "{pair:?}");
        }
        let shown: Vec<Zone> = spans.iter().map(|s| s.zone).collect();
        assert!(shown.contains(&Zone::App) && shown.contains(&Zone::Clock) && !shown.contains(&Zone::Help), "{shown:?}");
    }

    #[test]
    fn a_click_finds_the_zone_under_it() {
        let spans = zones(&state());
        for s in &spans {
            assert_eq!(zone_at(&spans, s.x), Some(s.zone));
            assert_eq!(zone_at(&spans, s.x + s.w - 0.5), Some(s.zone));
        }
        assert_eq!(zone_at(&spans, WIDTH / 2.0), None);
    }

    #[test]
    fn only_the_zone_under_the_mouse_is_highlighted() {
        let plain = layout(&state(), WIDTH, None, &mut measure).0.items.len();
        assert_eq!(layout(&state(), WIDTH, Some(Zone::Clock), &mut measure).0.items.len(), plain + 1);
    }

    #[test]
    fn status_glyphs_follow_the_level() {
        assert_eq!((battery_glyph(0, false), battery_glyph(55, false), battery_glyph(100, false)), ('\u{E850}', '\u{E855}', '\u{E83F}'));
        assert_eq!((battery_glyph(55, true), battery_glyph(255, true)), ('\u{E85F}', '\u{EA93}'));
        assert_eq!((speaker_glyph(80, true), speaker_glyph(0, false), speaker_glyph(100, false)), (MUTED, SPEAKER[0], SPEAKER[3]));
    }
}
