//! A Rainmeter skin loaded from disk and laid out into drawable items.
//!
//! Supported: [Variables] with @include, #Var# and built-in variables, formulas,
//! Time measures with Substitute, String and Shape (Rectangle) meters, relative X/Y
//! (`r`/`R`), StringAlign, StringCase, StringStyle, FontWeight, CharacterSpacing,
//! Hidden, DynamicWindowSize. Anything else is logged once and skipped.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use windows::Win32::Foundation::SYSTEMTIME;

use super::audio;
use super::formula;
use super::ini::{unquote, Ini, Section};
use super::measure;
use super::time;

pub type Rgba = [f32; 4];

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextStyle {
    pub face: String,
    /// Size in pixels (Rainmeter's FontSize is in points at 96 DPI).
    pub size: f32,
    pub weight: u32,
    pub italic: bool,
    /// CharacterSpacing: leading, trailing, minimum advance.
    pub spacing: [f32; 3],
}

#[derive(Debug, Clone)]
pub enum Item {
    /// `stretch` is the horizontal scale from TransformationMatrix (1.0 = none).
    Text { text: String, style: TextStyle, color: Rgba, x: f32, y: f32, stretch: f32 },
    /// A picture file. `h` of 0 keeps the picture's own proportions; `tint` multiplies its colours.
    Image { path: String, x: f32, y: f32, w: f32, h: f32, alpha: f32, tint: Rgba },
    Rect { x: f32, y: f32, w: f32, h: f32, radius: f32, fill: Rgba, stroke: Rgba, stroke_width: f32 },
    /// Shape `Ellipse`: centre and radii.
    Ellipse { cx: f32, cy: f32, rx: f32, ry: f32, fill: Rgba, stroke: Rgba, stroke_width: f32 },
    /// A rectangle or ellipse filled with a gradient (Shape `Fill LinearGradient` / `RadialGradient`).
    GradFill { x: f32, y: f32, w: f32, h: f32, radius: f32, ellipse: bool, grad: Grad },
    /// Shape `Line`.
    Line { x1: f32, y1: f32, x2: f32, y2: f32, stroke: Rgba, stroke_width: f32 },
    /// The surface's blurred backdrop picture (see `LayeredSurface::set_backdrop`) clipped to a rounded rectangle.
    Glass { x: f32, y: f32, w: f32, h: f32, radius: f32, alpha: f32 },
}

/// A meter's box and its mouse actions. `actions` pairs a kind (`LeftMouseUpAction`, ...) with
/// its action string.
#[derive(Debug, Clone)]
pub struct Hit {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub actions: Vec<(&'static str, String)>,
}

/// The mouse action options a meter may carry.
pub const MOUSE_ACTIONS: [&str; 10] = ["LeftMouseDoubleClickAction", "LeftMouseUpAction", "LeftMouseDownAction", "RightMouseUpAction", "RightMouseDownAction", "MiddleMouseUpAction", "MouseOverAction", "MouseLeaveAction", "MouseScrollUpAction", "MouseScrollDownAction"];

/// Gradient stops; `angle` is in degrees clockwise from left-to-right.
#[derive(Debug, Clone)]
pub struct Grad {
    pub angle: f32,
    pub radial: bool,
    pub stops: Vec<(Rgba, f32)>,
}

#[derive(Debug, Clone, Default)]
pub struct Scene {
    pub items: Vec<Item>,
    /// Meters with mouse actions, in draw order (later ones are on top).
    pub hits: Vec<Hit>,
    pub width: u32,
    pub height: u32,
    /// Where the skin's 0,0 lies from the window's top-left corner, as whole pixels of 0 or
    /// less: text may reach over the skin's left and top edge, and the window grows to show it.
    pub origin: (f32, f32),
    /// SkinWidth / SkinHeight set that side of the window, so it never grows.
    pub fixed: (bool, bool),
}

impl Scene {
    /// Widens the scene to `[left, top, right, bottom]`, sides fixed by SkinWidth/SkinHeight
    /// excepted. Everything moves along when the left or top edge does.
    fn grow_to(&mut self, area: [f32; 4]) {
        let dx = if self.fixed.0 { 0.0 } else { (-area[0].floor()).max(0.0) };
        let dy = if self.fixed.1 { 0.0 } else { (-area[1].floor()).max(0.0) };
        if !self.fixed.0 {
            self.width = (self.width as f32).max(area[2].ceil()) as u32 + dx as u32;
        }
        if !self.fixed.1 {
            self.height = (self.height as f32).max(area[3].ceil()) as u32 + dy as u32;
        }
        if dx == 0.0 && dy == 0.0 {
            return;
        }
        self.origin.0 -= dx;
        self.origin.1 -= dy;
        for item in &mut self.items {
            item.shift(dx, dy);
        }
        for hit in &mut self.hits {
            hit.x += dx;
            hit.y += dy;
        }
    }

    /// Makes room for glyphs that reach outside their text box (italics, tight or decorative
    /// fonts). `ink` gives a string's drawn edges relative to where its box starts. Text the
    /// skin itself places over the left edge, like a ticker, stays cut there.
    pub fn grow_to_ink(&mut self, ink: &mut dyn FnMut(&str, &TextStyle) -> Option<[f32; 4]>) {
        let mut area = [0f32; 4];
        for item in &self.items {
            let Item::Text { text, style, x, y, stretch, .. } = item else { continue };
            let Some([l, t, r, b]) = ink(text, style) else { continue };
            let (left, top, right, bottom) = (x + l * stretch, y + t, x + r * stretch, y + b);
            if *x >= 0.0 {
                area[0] = area[0].min(left);
            }
            // A line pulled up to hide its font's leading may lose a sliver of the digits.
            if top + bottom > 0.0 {
                area[1] = area[1].min(top);
            }
            area[2] = area[2].max(right);
            area[3] = area[3].max(bottom);
        }
        self.grow_to(area);
    }
}

impl Item {
    fn shift(&mut self, dx: f32, dy: f32) {
        match self {
            Item::Text { x, y, .. } | Item::Image { x, y, .. } | Item::Rect { x, y, .. } | Item::GradFill { x, y, .. } | Item::Glass { x, y, .. } => {
                *x += dx;
                *y += dy;
            }
            Item::Ellipse { cx, cy, .. } => {
                *cx += dx;
                *cy += dy;
            }
            Item::Line { x1, y1, x2, y2, .. } => {
                *x1 += dx;
                *x2 += dx;
                *y1 += dy;
                *y2 += dy;
            }
        }
    }
}

struct Measure {
    kind: String,
    format: String,
    substitutes: Vec<(String, String)>,
    /// RegExpSubstitute=1: the substitute patterns are regular expressions.
    regex: Vec<(regex::Regex, String)>,
    num: Option<Num>,
    /// Plugin=SysInfo: its SysInfoType.
    sysinfo: Option<String>,
    web: Option<Web>,
    /// Measure=String: its `String=` text; `[Measure]` references are expanded on read.
    string: Option<String>,
    script: Option<super::script::Script>,
    /// OnUpdateAction: only `[!SetVariable Name "value"]` bangs are run.
    on_update: String,
    rules: Rules,
    /// Fixed date from TimeStamp, shown instead of the clock.
    stamp: Option<SYSTEMTIME>,
}

/// If* conditions of a measure; each runs its bang list when the measure's value matches.
#[derive(Default)]
struct Rules {
    above: Option<(String, String)>,
    below: Option<(String, String)>,
    equal: Option<(String, String)>,
    /// IfCondition formula with its true/false actions.
    cond: Option<(String, String, String)>,
    /// IfMatch regex with its match/no-match actions (`%1`.. are capture groups).
    matches: Option<(String, String, String)>,
}

impl Rules {
    fn read(s: &Section) -> Self {
        let pair = |v: &str, a: &str| s.get(a).map(|act| (s.get(v).unwrap_or("0").to_string(), act.to_string()));
        Rules {
            above: pair("IfAboveValue", "IfAboveAction"),
            below: pair("IfBelowValue", "IfBelowAction"),
            equal: pair("IfEqualValue", "IfEqualAction"),
            matches: s.get("IfMatch").map(|m| (m.to_string(), s.get("IfMatchAction").unwrap_or("").to_string(), s.get("IfNotMatchAction").unwrap_or("").to_string())),
            cond: s.get("IfCondition").map(|c| (c.to_string(), s.get("IfTrueAction").unwrap_or("").to_string(), s.get("IfFalseAction").unwrap_or("").to_string())),
        }
    }
}

/// WebParser: a page to download (or `[Parent]`, a parent measure's page) and what to read out of it.
struct Web {
    url: String,
    parent: Option<String>,
    regex: Option<regex::Regex>,
    index: usize,
    every: u64,
}

#[derive(PartialEq)]
enum NumKind {
    Calc(String),
    Cpu,
    Phys,
    Swap,
    Disk { drive: String, total: bool, invert: bool },
    Uptime { format: String, add_days: bool },
    NetIn,
    NetOut,
    /// NowPlaying number types (DURATION, POSITION, PROGRESS, STATE).
    Track(String),
    /// A Lua Script measure; its value comes from `Measure.script`.
    Script,
    /// AudioLevel child (or parent): RMS/Peak of a channel, or a band/FFT bin.
    Audio(AudioPick),
}

#[derive(PartialEq)]
enum AudioPick {
    Rms(usize),
    Peak(usize),
    Band(usize),
    Bin(usize),
}

/// A measure that has a number (everything except Time).
struct Num {
    kind: NumKind,
    min: f64,
    max: Option<f64>,
    fmt: measure::Fmt,
}

/// Value of a numeric measure with the range Rainmeter uses for relative values (bars).
#[derive(Clone, Copy)]
struct Reading {
    value: f64,
    min: f64,
    max: f64,
}

impl Reading {
    fn relative(&self) -> f64 {
        let range = self.max - self.min;
        if range == 0.0 {
            0.0
        } else {
            (self.value.clamp(self.min.min(self.max), self.max.max(self.min)) - self.min) / range
        }
    }
}

/// Lumen-side adjustments applied over the skin's own variables (files are not touched).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Overrides {
    pub hour24: Option<bool>,
    /// "r,g,b" applied to every variable whose name ends in "Color".
    pub color: Option<String>,
}

pub struct Skin {
    pub file: PathBuf,
    pub fonts_dir: PathBuf,
    vars: HashMap<String, String>,
    /// Variables set by `!SetVariable` in OnUpdateAction; they win over `vars`.
    live_vars: std::cell::RefCell<HashMap<String, String>>,
    /// `!SetOption` values keyed by (section, option), lowercase.
    option_overrides: std::cell::RefCell<HashMap<(String, String), String>>,
    /// `!HideMeter` / `!ShowMeter` overrides of the INI's Hidden, by lowercase meter name.
    hidden_meters: std::cell::RefCell<HashMap<String, bool>>,
    disabled_measures: std::cell::RefCell<std::collections::HashSet<String>>,
    measures: HashMap<String, Measure>,
    meters: Vec<Section>,
    /// The `[Rainmeter]` section, for SkinWidth and SkinHeight.
    window: Option<Section>,
    /// ClipString results by meter name, with what they were made from; wrapping is slow.
    clipped: std::cell::RefCell<HashMap<String, (ClipInput, String)>>,
    /// Files whose change should trigger a reload, with the mtime seen at load.
    watched: Vec<(PathBuf, Option<SystemTime>)>,
    pub needs_seconds: bool,
    /// x, y, width, height of every meter from the previous layout pass, for `[Meter:W]` style
    /// references (a meter may refer to ones that come after it).
    geo: std::cell::RefCell<HashMap<String, [f64; 4]>>,
    /// Meters and measures this skin uses that Lumen doesn't draw yet (short names).
    pub unsupported: Vec<String>,
    sampler: std::cell::RefCell<measure::Sampler>,
    /// Drive -> (when read, (free, total)); drives barely change so they are read every 30 s.
    disks: std::cell::RefCell<HashMap<String, (std::time::Instant, (f64, f64))>>,
    /// Calc nesting depth, to stop `[A]` referring to `[A]` forever.
    depth: std::cell::Cell<u8>,
    /// Recent relative values per graph meter (Line, Histogram), newest last.
    history: std::cell::RefCell<HashMap<String, std::collections::VecDeque<f32>>>,
    history_at: std::cell::Cell<Option<std::time::Instant>>,
}

impl Skin {
    /// `skins_root` is the Skins folder; `rel` is e.g. `Summit\Time\Time.ini`.
    pub fn load(skins_root: &Path, rel: &str, overrides: &Overrides) -> Result<Self, String> {
        let file = skins_root.join(rel);
        let ini = Ini::load(&file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;

        let rel_dir = Path::new(rel).parent().unwrap_or(Path::new(""));
        let root_config = rel_dir.components().next().map(|c| c.as_os_str().to_owned()).unwrap_or_default();
        let resources = skins_root.join(&root_config).join("@Resources");
        let current_path = file.parent().unwrap_or(skins_root).to_path_buf();

        let mut vars = HashMap::new();
        let with_slash = |p: &Path| format!("{}\\", p.display());
        vars.insert("@".into(), with_slash(&resources));
        vars.insert("currentpath".into(), with_slash(&current_path));
        vars.insert("skinspath".into(), with_slash(skins_root));
        vars.insert("rootconfigpath".into(), with_slash(&skins_root.join(&root_config)));
        vars.insert("currentconfig".into(), rel_dir.display().to_string());
        vars.insert("currentfile".into(), file.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default());
        vars.insert("crlf".into(), "\n".into());

        let mut skin = Skin {
            fonts_dir: resources.join("Fonts"),
            file: file.clone(),
            vars,
            live_vars: Default::default(),
            option_overrides: Default::default(),
            hidden_meters: Default::default(),
            clipped: Default::default(),
            disabled_measures: Default::default(),
            measures: HashMap::new(),
            meters: Vec::new(),
            window: None,
            watched: vec![(file.clone(), mtime(&file))],
            needs_seconds: false,
            geo: Default::default(),
            unsupported: Vec::new(),
            sampler: std::cell::RefCell::new(measure::Sampler::new()),
            disks: Default::default(),
            depth: Default::default(),
            history: Default::default(),
            history_at: Default::default(),
        };

        let mut sections = Vec::new();
        let mut seen = HashSet::new();
        skin.flatten(ini, &mut sections, &mut seen, 0);
        skin.apply(overrides);

        skin.apply_meter_styles(&mut sections);

        let mut unsupported = Vec::new();
        for s in sections {
            if s.name.eq_ignore_ascii_case("Rainmeter") {
                skin.window = Some(s);
                continue;
            }
            if s.name.eq_ignore_ascii_case("Variables") || s.name.eq_ignore_ascii_case("Metadata") {
                continue;
            }
            if let Some(kind) = s.get("Measure") {
                let mut kind = kind.to_ascii_lowercase();
                // `Measure=Plugin` + `Plugin=NowPlaying|SysInfo`: treat as the built-in kind.
                if kind == "plugin" {
                    let plugin = skin.opt(&s, "Plugin").unwrap_or_default().to_ascii_lowercase();
                    match plugin.trim().trim_end_matches(".dll") {
                        "nowplaying" => kind = "nowplaying".into(),
                        "sysinfo" => kind = "sysinfo".into(),
                        "audiolevel" => kind = "audiolevel".into(),
                        "syscolor" => kind = "syscolor".into(),
                        "win7audioplugin" => kind = "win7audio".into(),
                        "frostedglass" => kind = "frostedglass".into(),
                        _ => {}
                    }
                }
                let sysinfo = (kind == "sysinfo").then(|| format!("{}|{}", skin.opt(&s, "SysInfoType").unwrap_or_default(), skin.opt(&s, "SysInfoData").unwrap_or_default()));
                let format = if kind == "nowplaying" {
                    s.get("PlayerType").unwrap_or("TITLE").trim().to_string()
                } else {
                    unquote(&skin.expand(s.get("Format").unwrap_or("%H:%M:%S"))).to_string()
                };
                if kind == "time" && time::needs_seconds(&format) {
                    skin.needs_seconds = true;
                }
                let num = skin.num_measure(&kind, &s);
                // NowPlaying text types (ARTIST, TITLE, ALBUM) carry their PlayerType in `format`.
                let now_text = kind == "nowplaying" && num.is_none();
                if now_text {
                    skin.needs_seconds = true;
                }
                let script = if kind == "script" {
                    let file = skin.opt(&s, "ScriptFile").unwrap_or_default();
                    let path = if Path::new(&file).is_absolute() { PathBuf::from(&file) } else { current_path.join(&file) };
                    let made = std::fs::read(&path)
                        .map_err(|e| format!("cannot read {}: {e}", path.display()))
                        .and_then(|b| super::script::Script::new(&s.name, &super::ini::decode(&b), s.clone()));
                    match made {
                        Ok(sc) => {
                            skin.needs_seconds = true;
                            skin.watched.push((path.clone(), std::fs::metadata(&path).and_then(|m| m.modified()).ok()));
                            Some(sc)
                        }
                        Err(e) => {
                            unsupported.push(format!("Script [{}]: {e}", s.name));
                            None
                        }
                    }
                } else {
                    None
                };
                let web = (kind == "webparser").then(|| {
                    let raw = s.get("URL").unwrap_or("").trim();
                    let parent = raw.strip_prefix('[').and_then(|r| r.strip_suffix(']')).map(|p| p.trim().to_ascii_lowercase());
                    Web {
                        url: skin.expand(raw),
                        parent,
                        regex: skin.opt(&s, "RegExp").and_then(|r| regex::Regex::new(&format!("(?s){}", r.trim())).ok()),
                        index: skin.opt(&s, "StringIndex").and_then(|v| v.trim().parse().ok()).unwrap_or(0),
                        every: skin.opt(&s, "UpdateRate").and_then(|v| v.trim().parse().ok()).unwrap_or(600u64).clamp(30, 86_400),
                    }
                });
                if web.is_some() {
                    skin.needs_seconds = true;
                }
                let string = match kind.as_str() {
                    "string" => Some(skin.opt(&s, "String").unwrap_or_default()),
                    // SysColor: the Windows accent colour (all ColorTypes read as the DWM colour).
                    "syscolor" => {
                        let c = crate::theme::system_accent().map(|v| (v * 255.0).round() as u8);
                        let hex = skin.opt(&s, "DisplayType").is_some_and(|d| d.trim().eq_ignore_ascii_case("hex"));
                        Some(if hex { format!("{:02X}{:02X}{:02X}", c[0], c[1], c[2]) } else { format!("{},{},{}", c[0], c[1], c[2]) })
                    }
                    _ => None,
                };
                if string.is_some() {
                    skin.needs_seconds = true;
                }
                if kind != "time" && num.is_none() && !now_text && web.is_none() && sysinfo.is_none() && string.is_none() && !matches!(kind.as_str(), "mediakey" | "frostedglass") {
                    unsupported.push(format!("Measure={kind} [{}]", s.name));
                }
                // CPU, memory and uptime change every second.
                if num.as_ref().is_some_and(|n| !matches!(n.kind, NumKind::Disk { .. })) {
                    skin.needs_seconds = true;
                }
                let substitutes = s.get("Substitute").map(|v| parse_substitute(&skin.expand(v))).unwrap_or_default();
                let use_regex = s.get("RegExpSubstitute").is_some_and(|v| v.trim() == "1");
                let regex = if use_regex {
                    substitutes
                        .iter()
                        .filter_map(|(from, to)| {
                            // Rainmeter writes group references as \1; the regex crate wants ${1}.
                            let mut rep = String::new();
                            let mut chars = to.chars().peekable();
                            while let Some(c) = chars.next() {
                                match (c, chars.peek()) {
                                    ('\\', Some(d)) if d.is_ascii_digit() => {
                                        rep.push_str(&format!("${{{d}}}"));
                                        chars.next();
                                    }
                                    ('$', _) => rep.push_str("$$"),
                                    _ => rep.push(c),
                                }
                            }
                            regex::Regex::new(from).ok().map(|r| (r, rep))
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                skin.measures.insert(s.name.to_ascii_lowercase(), Measure { kind, format, substitutes, regex, num, sysinfo, web, string, script, on_update: s.get("OnUpdateAction").unwrap_or("").to_string(), rules: Rules::read(&s), stamp: s.get("TimeStamp").and_then(|t| time::parse_stamp(unquote(t), s.get("TimeStampFormat").unwrap_or("%D"))) });
            } else if let Some(kind) = s.get("Meter") {
                let k = kind.to_ascii_lowercase();
                if !["string", "shape", "image", "bar", "roundline", "line", "histogram"].contains(&k.as_str()) {
                    unsupported.push(format!("Meter={kind} [{}]", s.name));
                }
                skin.meters.push(s);
            }
        }
        if !unsupported.is_empty() {
            crate::warn!("{rel}: not supported yet, skipped: {}", unsupported.join(", "));
            // Short names for the settings page: "Meter=Image [x]" -> "Image".
            let mut names: Vec<String> = unsupported
                .iter()
                .filter_map(|u| u.split('=').nth(1).and_then(|r| r.split(' ').next()).map(|n| {
                    let mut c = n.chars();
                    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
                }))
                .collect();
            names.sort();
            names.dedup();
            skin.unsupported = names;
        }
        Ok(skin)
    }

    /// `MeterStyle=A | B`: a meter takes every option it does not set itself from those sections.
    /// The meter's own options win, then the last style, then the ones before it.
    fn apply_meter_styles(&self, sections: &mut [Section]) {
        let styles: Vec<(String, Vec<(String, String)>)> = sections.iter().map(|s| (s.name.to_ascii_lowercase(), s.entries.clone())).collect();
        for s in sections.iter_mut() {
            let Some(list) = s.get("MeterStyle").map(|v| self.expand(v)) else { continue };
            for name in list.split('|').rev() {
                let name = name.trim().to_ascii_lowercase();
                if let Some((_, entries)) = styles.iter().find(|(n, _)| *n == name) {
                    s.entries.extend(entries.iter().filter(|(k, _)| !k.eq_ignore_ascii_case("MeterStyle") && !k.eq_ignore_ascii_case("Meter")).cloned());
                }
            }
        }
    }

    /// Inlines @include files into the section list, registering [Variables] as it goes.
    fn flatten(&mut self, ini: Ini, out: &mut Vec<Section>, seen: &mut HashSet<PathBuf>, depth: u32) {
        for section in ini.sections {
            if section.name.eq_ignore_ascii_case("Variables") {
                for (k, v) in &section.entries {
                    if k.to_ascii_lowercase().starts_with("@include") {
                        let mut path = PathBuf::from(unquote(&self.expand(v)));
                        // A bare file name is relative to the skin's own folder, as in Rainmeter.
                        if path.is_relative() {
                            if let Some(dir) = self.file.parent() {
                                path = dir.join(path);
                            }
                        }
                        if depth < 8 && seen.insert(path.clone()) {
                            self.watched.push((path.clone(), mtime(&path)));
                            match Ini::load(&path) {
                                Ok(inc) => self.flatten(inc, out, seen, depth + 1),
                                Err(e) => crate::warn!("include {} failed: {e}", path.display()),
                            }
                        }
                    } else {
                        // A variable wrapped in one pair of quotes (`A="Top"`) holds the text inside them.
                        let v = v.trim();
                        let v = if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') && !v[1..v.len() - 1].contains('"') { &v[1..v.len() - 1] } else { v };
                        self.vars.insert(k.to_ascii_lowercase(), v.to_string());
                    }
                }
            }
            match out.iter_mut().find(|s| s.name.eq_ignore_ascii_case(&section.name)) {
                Some(existing) => existing.entries.extend(section.entries),
                None => out.push(section),
            }
        }
    }

    fn apply(&mut self, o: &Overrides) {
        if let Some(h24) = o.hour24 {
            // Skins like Summit switch with Format=H/I plus Hidden/Hidden2 for the two meters.
            if self.vars.get("format").is_some_and(|v| matches!(unquote(v), "H" | "I")) {
                self.vars.insert("format".into(), if h24 { "H" } else { "I" }.into());
            }
            if self.vars.contains_key("hidden") && self.vars.contains_key("hidden2") {
                self.vars.insert("hidden".into(), if h24 { "0" } else { "1" }.into());
                self.vars.insert("hidden2".into(), if h24 { "1" } else { "0" }.into());
            }
        }
        if let Some(c) = &o.color {
            for (k, v) in self.vars.iter_mut() {
                if k.ends_with("color") {
                    *v = c.clone();
                }
            }
        }
    }

    /// True when the skin or one of its includes changed on disk since load.
    pub fn changed_on_disk(&self) -> bool {
        self.watched.iter().any(|(p, t)| mtime(p) != *t)
    }

    fn variable(&self, name: &str) -> Option<String> {
        let key = name.to_ascii_lowercase();
        self.live_vars.borrow().get(&key).cloned().or_else(|| self.vars.get(&key).cloned())
    }

    /// Replaces `[Measure]`, `[Measure:]`, `[Measure:3]`, `[Measure:%]`, `[Measure:/1000,1]`,
    /// `[Measure:MaxValue]` and `[Measure:MinValue]` with the measure's value. Anything that is not
    /// a known measure (bangs, unknown names) is left as written.
    fn expand_sections(&self, s: &str, now: &SYSTEMTIME) -> String {
        let mut out = String::with_capacity(s.len());
        let mut rest = s;
        while let Some(start) = rest.find('[') {
            out.push_str(&rest[..start]);
            let after = &rest[start + 1..];
            let Some(end) = after.find(']') else { break };
            let inner = &after[..end];
            match self.section_value(inner, now) {
                Some(v) => {
                    out.push_str(&v);
                    rest = &after[end + 1..];
                }
                None => {
                    out.push('[');
                    rest = after;
                }
            }
        }
        out.push_str(rest);
        out
    }

    fn section_value(&self, inner: &str, now: &SYSTEMTIME) -> Option<String> {
        if inner.starts_with('!') || inner.contains('[') {
            return None;
        }
        // `[&Measure]` is the dynamic-variable form of `[Measure]`.
        let inner = inner.strip_prefix('&').unwrap_or(inner);
        let (name, modifier) = match inner.split_once(':') {
            Some((n, m)) => (n.trim(), Some(m.trim())),
            None => (inner.trim(), None),
        };
        self.measures.get(&name.to_ascii_lowercase())?;
        let Some(modifier) = modifier else { return Some(self.measure_value(name, now, None)) };
        // Measures Lumen can't read (plugins) count as zero rather than leaking their markup.
        let r = self.reading(name).unwrap_or(Reading { value: 0.0, min: 0.0, max: 1.0 });
        let plain = |v: f64, decimals: Option<usize>| match decimals {
            Some(d) => format!("{v:.d$}"),
            None if v.fract() == 0.0 => format!("{v:.0}"),
            None => format!("{v}"),
        };
        Some(match modifier.to_ascii_lowercase().as_str() {
            "" => plain(r.value, None),
            "%" => plain(r.relative() * 100.0, Some(0)),
            "maxvalue" => plain(r.max, None),
            "minvalue" => plain(r.min, None),
            m => {
                if let Some(div) = m.strip_prefix('/') {
                    let (d, dec) = match div.split_once(',') {
                        Some((d, dec)) => (d, dec.trim().parse().ok()),
                        None => (div, None),
                    };
                    let d: f64 = d.trim().parse().ok().filter(|d: &f64| *d != 0.0)?;
                    plain(r.value / d, dec)
                } else {
                    plain(r.value, Some(m.parse().ok()?))
                }
            }
        })
    }

    /// Runs each measure's OnUpdateAction and If* actions. Supported bangs: `SetVariable`
    /// (a value in parentheses is a formula), `HideMeter`, `ShowMeter`, `ToggleMeter`.
    fn run_updates(&self, now: &SYSTEMTIME) {
        for (name, m) in &self.measures {
            self.run_bangs(&m.on_update, now);
            let r = &m.rules;
            if r.above.is_none() && r.below.is_none() && r.equal.is_none() && r.cond.is_none() && r.matches.is_none() {
                continue;
            }
            let value = self.reading(name).map(|r| r.value).unwrap_or(0.0);
            let test = |rule: &Option<(String, String)>, hit: &dyn Fn(f64, f64) -> bool| {
                if let Some((v, act)) = rule {
                    if hit(value, self.eval(&self.expand(v)).unwrap_or(0.0)) {
                        self.run_bangs(act, now);
                    }
                }
            };
            test(&r.above, &|v, t| v > t);
            test(&r.below, &|v, t| v < t);
            test(&r.equal, &|v, t| v == t);
            if let Some((pat, yes, no)) = &r.matches {
                let text = self.measure_value(name, now, None);
                let caps = regex::Regex::new(&self.expand(pat)).ok().and_then(|re| re.captures(&text).map(|c| c.iter().map(|g| g.map_or(String::new(), |g| g.as_str().to_string())).collect::<Vec<_>>()));
                match caps {
                    Some(c) => {
                        let mut act = yes.clone();
                        for i in (1..c.len()).rev() {
                            act = act.replace(&format!("%{i}"), &c[i]);
                        }
                        self.run_bangs(&act.replace("%0", &c[0]), now);
                    }
                    None => self.run_bangs(no, now),
                }
            }
            if let Some((c, yes, no)) = &r.cond {
                let on = self.eval(&self.expand(c)).unwrap_or(0.0) != 0.0;
                self.run_bangs(if on { yes } else { no }, now);
            }
        }
    }

    /// Runs a mouse action: bangs, or a program / URL to open. True if the skin asked to refresh.
    pub fn run_actions(&self, actions: &str, now: &SYSTEMTIME) -> bool {
        let a = actions.trim();
        let refresh = a.to_ascii_lowercase().contains("[!refresh]");
        if a.contains("[!") {
            self.run_bangs(a, now);
        } else if !a.is_empty() {
            let target = a.strip_prefix('[').and_then(|r| r.strip_suffix(']')).unwrap_or(a).trim();
            crate::island::open_path(target);
        }
        refresh
    }

    fn run_bangs(&self, actions: &str, now: &SYSTEMTIME) {
        let mut rest = actions;
        while let Some(i) = rest.find("[!") {
            let end = rest[i..].find("][").map_or(rest.len(), |e| i + e + 1);
            let end = if rest[i..end].matches('"').count() % 2 == 1 { rest.len() } else { end };
            let bang = rest[i + 2..end].trim_end_matches(']').trim();
            rest = &rest[end..];
            let (cmd, args) = bang.split_once(char::is_whitespace).unwrap_or((bang, ""));
            let args = args.trim();
            match cmd.to_ascii_lowercase().as_str() {
                "setvariable" => {
                    let (name, value) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
                    let value = value.trim();
                    let value = value.strip_prefix('"').map_or(value, |q| q.split('"').next().unwrap_or(q));
                    let value = self.expand_sections(&self.expand(value), now);
                    let value = match value.trim() {
                        f if f.starts_with('(') => self.eval(f).map_or(value.clone(), |n| if n.fract() == 0.0 { format!("{n:.0}") } else { n.to_string() }),
                        _ => value,
                    };
                    self.live_vars.borrow_mut().insert(name.to_ascii_lowercase(), value);
                }
                "setoption" => {
                    let mut it = args.splitn(3, char::is_whitespace);
                    let (Some(sec), Some(key)) = (it.next(), it.next()) else { continue };
                    let value = it.next().unwrap_or("").trim();
                    let value = value.strip_prefix('"').map_or(value, |q| q.split('"').next().unwrap_or(q));
                    let value = self.expand_sections(&self.expand(value), now);
                    self.option_overrides
                        .borrow_mut()
                        .insert((sec.trim_matches('"').to_ascii_lowercase(), key.to_ascii_lowercase()), value);
                }
                c @ ("hidemeter" | "showmeter" | "togglemeter") => {
                    let key = args.trim_matches('"').to_ascii_lowercase();
                    let mut h = self.hidden_meters.borrow_mut();
                    let cur = h.get(&key).copied().unwrap_or(false);
                    h.insert(key, if c == "togglemeter" { !cur } else { c == "hidemeter" });
                }
                "commandmeasure" => {
                    let mut it = args.split_whitespace();
                    let (Some(name), Some(cmd)) = (it.next(), it.next()) else { continue };
                    if self.measures.get(&name.trim_matches('"').to_ascii_lowercase()).is_some_and(|m| m.kind == "mediakey") {
                        crate::island::media::send_media_key(cmd);
                    }
                }
                c @ ("enablemeasure" | "disablemeasure" | "togglemeasure") => {
                    let key = args.trim_matches('"').to_ascii_lowercase();
                    let mut d = self.disabled_measures.borrow_mut();
                    let off = if c == "togglemeasure" { !d.contains(&key) } else { c == "disablemeasure" };
                    if off { d.insert(key); } else { d.remove(&key); }
                }
                _ => {}
            }
        }
    }

    /// Replaces #Name# with variable values, repeatedly, so variables may reference variables.
    pub fn expand(&self, s: &str) -> String {
        let mut cur = s.to_string();
        for _ in 0..10 {
            let dynamic = self.expand_bracket_vars(&mut cur);
            let mut out = String::with_capacity(cur.len());
            let mut rest = cur.as_str();
            let mut changed = false;
            while let Some(start) = rest.find('#') {
                out.push_str(&rest[..start]);
                let after = &rest[start + 1..];
                match after.find('#') {
                    Some(end) => match self.variable(&after[..end]) {
                        Some(v) => {
                            out.push_str(&v);
                            rest = &after[end + 1..];
                            changed = true;
                        }
                        None => {
                            out.push('#');
                            rest = after;
                        }
                    },
                    None => {
                        out.push('#');
                        rest = after;
                    }
                }
            }
            out.push_str(rest);
            cur = out;
            if !changed && !dynamic {
                break;
            }
        }
        cur
    }

    /// Resolves `[#Name]` variables in place, innermost first so `[#Color[#Switch]]` becomes
    /// `[#Color1]` and then its value. Unknown names stay as written. True if anything changed.
    fn expand_bracket_vars(&self, cur: &mut String) -> bool {
        let mut changed = false;
        let mut at = cur.len();
        while let Some(start) = cur[..at].rfind("[#") {
            at = start;
            let Some(end) = cur[start..].find(']').map(|e| start + e) else { continue };
            let name = &cur[start + 2..end];
            if name.contains('[') {
                continue;
            }
            if let Some(v) = self.variable(name) {
                cur.replace_range(start..=end, &v);
                changed = true;
            }
        }
        changed
    }

    fn opt(&self, s: &Section, key: &str) -> Option<String> {
        if let Some(v) = self.option_overrides.borrow().get(&(s.name.to_ascii_lowercase(), key.to_ascii_lowercase())) {
            return Some(v.clone());
        }
        s.get(key).map(|v| {
            let raw = v.trim();
            let expanded = self.expand(raw);
            let wrapped = unquote(&expanded);
            // Strip quotes only when they wrap the whole value: `"a" b "c"` must keep its inner ones.
            if unquote(raw) != raw || !wrapped.contains('"') { wrapped.to_string() } else { expanded }
        })
    }

    /// Evaluates a number or formula; `[Meter:X|Y|W|H]` read the previous layout pass.
    fn eval(&self, v: &str) -> Option<f64> {
        formula::number_with(v, &|name| {
            let Some((meter, prop)) = name.split_once(':') else {
                return self.reading(name).map(|r| r.value).or_else(|| self.text_number(name));
            };
            let geo = self.geo.borrow();
            let g = geo.get(&meter.trim().to_ascii_lowercase())?;
            Some(match prop.trim().to_ascii_lowercase().as_str() {
                "x" => g[0],
                "y" => g[1],
                "w" => g[2],
                "h" => g[3],
                _ => return None,
            })
        })
    }

    /// Number of a text-valued measure (Time with a numeric Format, WebParser, ...), as Rainmeter reads it in formulas.
    fn text_number(&self, name: &str) -> Option<f64> {
        // SAFETY: GetLocalTime only fills the struct it is given.
        let now = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        self.measure_value(name, &now, None).trim().parse().ok()
    }

    fn num(&self, s: &Section, key: &str, default: f64) -> f64 {
        self.opt(s, key).and_then(|v| self.eval(&v)).unwrap_or(default)
    }

    /// Reads the options of a numeric measure; None for Time and measures Lumen can't read.
    fn num_measure(&self, kind: &str, s: &Section) -> Option<Num> {
        let n = |key: &str, d: f64| self.num(s, key, d);
        let flag = |key: &str| n(key, 0.0) != 0.0;
        let kind = match kind {
            "calc" => NumKind::Calc(self.opt(s, "Formula").unwrap_or_default()),
            "cpu" => NumKind::Cpu,
            "physicalmemory" => NumKind::Phys,
            "swapmemory" => NumKind::Swap,
            "netin" => NumKind::NetIn,
            "netout" => NumKind::NetOut,
            "freediskspace" => NumKind::Disk {
                drive: self.opt(s, "Drive").unwrap_or_else(|| "C:".into()),
                total: flag("Total"),
                invert: flag("InvertMeasure"),
            },
            "uptime" => {
                let format = self.opt(s, "Format").unwrap_or_else(|| "%4!i!d %3!i!:%2!02i!".into());
                let add_days = !format.contains("%4") && n("AddDaysToHours", 1.0) != 0.0;
                NumKind::Uptime { format, add_days }
            }
            "script" => NumKind::Script,
            // Win7AudioPlugin only restarts audio capture after a device change; ours follows the default device.
            "win7audio" => NumKind::Calc("0".into()),
            "audiolevel" => {
                if s.get("Parent").is_none() {
                    let d = audio::Cfg::default();
                    audio::configure(audio::Cfg {
                        fft: n("FFTSize", d.fft as f64) as usize,
                        fmin: n("FreqMin", f64::from(d.fmin)) as f32,
                        fmax: n("FreqMax", f64::from(d.fmax)) as f32,
                        bands: n("Bands", 0.0) as usize,
                        attack: n("FFTAttack", f64::from(d.attack)) as f32,
                        decay: n("FFTDecay", f64::from(d.decay)) as f32,
                        sens: n("Sensitivity", f64::from(d.sens)) as f32,
                    });
                } else {
                    audio::ensure();
                }
                let chan = match self.opt(s, "Channel").unwrap_or_default().trim().to_ascii_lowercase().as_str() {
                    "l" | "0" => 0,
                    "r" | "1" => 1,
                    _ => 2,
                };
                let idx = |key: &str| n(key, 0.0).max(0.0) as usize;
                NumKind::Audio(match self.opt(s, "Type").unwrap_or_default().trim().to_ascii_lowercase().as_str() {
                    "peak" => AudioPick::Peak(chan),
                    "band" => AudioPick::Band(idx("BandIdx")),
                    "fft" => AudioPick::Bin(idx("FFTIdx")),
                    _ => AudioPick::Rms(chan),
                })
            }
            "nowplaying" => {
                let t = self.opt(s, "PlayerType").unwrap_or_else(|| "TITLE".into());
                if !measure::is_now_playing_number(&t) {
                    return None;
                }
                NumKind::Track(t)
            }
            _ => return None,
        };
        let fmt = measure::Fmt::new(n("NumOfDecimals", 0.0) as i32, flag("Percentual"), n("AutoScale", 0.0) as i32, n("Scale", 1.0));
        let max = self.opt(s, "MaxValue").and_then(|v| self.eval(&v));
        Some(Num { kind, min: n("MinValue", 0.0), max, fmt })
    }

    /// Current number of a measure (`[Name]` in a formula, bar fill, `%1` text).
    fn reading(&self, name: &str) -> Option<Reading> {
        let num = self.measures.get(&name.trim().to_ascii_lowercase())?.num.as_ref()?;
        let sys = self.sampler.borrow_mut().refresh();
        let (value, max) = match &num.kind {
            NumKind::Calc(f) => {
                if self.depth.get() > 64 {
                    return None;
                }
                self.depth.set(self.depth.get() + 1);
                let v = self.eval(&self.expand(f)).unwrap_or(0.0);
                self.depth.set(self.depth.get() - 1);
                (v, 1.0)
            }
            NumKind::Cpu => (sys.cpu, 100.0),
            NumKind::Phys => (sys.phys_used, sys.phys_total),
            NumKind::Swap => (sys.swap_used, sys.swap_total),
            NumKind::NetIn => (sys.net_in, 1.0),
            NumKind::NetOut => (sys.net_out, 1.0),
            NumKind::Disk { drive, total, invert } => {
                let (free, all) = self.disk(drive);
                (if *total { all } else if *invert { all - free } else { free }, all)
            }
            NumKind::Uptime { .. } => (sys.uptime_secs as f64, 1.0),
            NumKind::Track(t) => measure::now_playing().number(t).unwrap_or((0.0, 1.0)),
            NumKind::Script => (self.script_out(name).map_or(0.0, |o| o.number()), 1.0),
            NumKind::Audio(pick) => {
                let l = audio::levels();
                let chan = |a: [f32; 2], c: usize| if c < 2 { a[c] } else { a[0].max(a[1]) };
                let v = match pick {
                    AudioPick::Rms(c) => chan(l.rms, *c),
                    AudioPick::Peak(c) => chan(l.peak, *c),
                    AudioPick::Band(i) => l.bands.get(*i).copied().unwrap_or(0.0),
                    AudioPick::Bin(i) => l.bins.get(*i).copied().unwrap_or(0.0),
                };
                (f64::from(v), 1.0)
            }
        };
        Some(Reading { value, min: num.min, max: num.max.unwrap_or(max) })
    }

    fn disk(&self, drive: &str) -> (f64, f64) {
        let mut disks = self.disks.borrow_mut();
        let key = drive.to_ascii_lowercase();
        if let Some((at, v)) = disks.get(&key) {
            if at.elapsed().as_secs() < 30 {
                return *v;
            }
        }
        let v = measure::disk_space(drive).unwrap_or((0.0, 0.0));
        disks.insert(key, (std::time::Instant::now(), v));
        v
    }

    /// The page a WebParser measure reads: its own URL, or its parent's. The regexp comes from
    /// the measure, or else from the parent it points at.
    fn web_text(&self, m: &Measure) -> String {
        let (mut root, mut pattern, mut at) = (None, None, m.web.as_ref());
        for _ in 0..8 {
            let Some(w) = at else { break };
            if pattern.is_none() {
                pattern = w.regex.as_ref();
            }
            root = Some(w);
            at = w.parent.as_ref().and_then(|p| self.measures.get(p)).and_then(|p| p.web.as_ref());
        }
        let Some(root) = root else { return String::new() };
        let index = m.web.as_ref().map_or(0, |w| w.index);
        match measure::web_page(&root.url, root.every) {
            Some(body) => measure::web_extract(&body, pattern, index),
            None => String::new(),
        }
    }

    /// Result of a Script measure (the Lua `Update`), cached for about a second.
    fn script_out(&self, name: &str) -> Option<super::script::Out> {
        let script = self.measures.get(&name.trim().to_ascii_lowercase())?.script.as_ref()?;
        // SAFETY: GetLocalTime only fills the struct it is given.
        let now = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        Some(script.run(&SkinHost { skin: self, now: &now }))
    }

    /// `over`: the String meter's own AutoScale/NumOfDecimals/Scale/Percentual, which win over the measure's.
    fn measure_value(&self, name: &str, now: &SYSTEMTIME, over: Option<&measure::Fmt>) -> String {
        let key = name.trim().to_ascii_lowercase();
        if self.disabled_measures.borrow().contains(&key) {
            return String::new();
        }
        let Some(m) = self.measures.get(&key) else { return String::new() };
        let mut v = match (&m.num, self.reading(name)) {
            (Some(_), _) if m.script.is_some() => match self.script_out(name) {
                Some(super::script::Out::Text(t)) => t,
                Some(super::script::Out::Num(n)) => m.num.as_ref().map_or_else(String::new, |num| num.fmt.text(n, Reading { value: n, min: num.min, max: num.max.unwrap_or(1.0) }.relative())),
                None => return String::new(),
            },
            (Some(Num { kind: NumKind::Uptime { format, add_days }, .. }), Some(r)) => measure::uptime_text(format, r.value as u64, *add_days),
            (Some(num), Some(r)) => over.unwrap_or(&num.fmt).text(r.value, r.relative()),
            _ if m.kind == "time" => time::format(&m.format, m.stamp.as_ref().unwrap_or(now)),
            _ if m.sysinfo.is_some() => measure::sys_info(m.sysinfo.as_deref().unwrap_or("")),
            _ if m.kind == "nowplaying" => measure::now_playing().text(&m.format),
            _ if m.web.is_some() => self.web_text(m),
            _ if m.string.is_some() => {
                let raw = m.string.as_deref().unwrap_or_default();
                // A string naming itself would recurse forever.
                if raw.to_ascii_lowercase().contains(&format!("[{key}]")) { raw.to_string() } else { self.expand_sections(raw, now) }
            }
            _ => return String::new(),
        };
        if !m.regex.is_empty() {
            for (re, rep) in &m.regex {
                v = re.replace_all(&v, rep.as_str()).into_owned();
            }
        } else {
            for (from, to) in &m.substitutes {
                if !from.is_empty() {
                    v = v.replace(from.as_str(), to);
                }
            }
        }
        v
    }

    /// Lays the skin out at `now`. `measure` returns the pixel width and height of a string.
    /// Every FontFace the skin's string meters use (lower-case), so only those fonts get loaded.
    pub fn font_faces(&self) -> HashSet<String> {
        self.meters
            .iter()
            .filter_map(|m| self.opt(m, "FontFace"))
            .map(|f| f.trim().to_lowercase())
            .filter(|f| !f.is_empty())
            .collect()
    }

    /// Lays the skin out at `now`. Two passes, so a meter can use the size or position of a
    /// meter that comes after it (`[MeterDate:Y]`), as Rainmeter skins often do.
    pub fn layout(&self, now: &SYSTEMTIME, measure: &mut dyn FnMut(&str, &TextStyle) -> (f32, f32)) -> Scene {
        self.run_updates(now);
        let _ = self.layout_pass(now, measure);
        self.layout_pass(now, measure)
    }

    fn layout_pass(&self, now: &SYSTEMTIME, measure: &mut dyn FnMut(&str, &TextStyle) -> (f32, f32)) -> Scene {
        let mut scene = Scene::default();
        let mut geo: HashMap<String, [f64; 4]> = HashMap::new();
        // Previous meter's anchor and size, for relative positioning.
        let (mut px, mut py, mut pw, mut ph) = (0i32, 0i32, 0i32, 0i32);
        let (mut max_r, mut max_b) = (0f32, 0f32);
        let (mut min_l, mut min_t) = (0f32, 0f32);
        // Graphs take one sample a second, however often the scene is laid out.
        let tick = self.history_at.get().map_or(true, |t| t.elapsed() >= std::time::Duration::from_millis(900));
        if tick {
            self.history_at.set(Some(std::time::Instant::now()));
        }

        for m in &self.meters {
            let kind = m.get("Meter").unwrap_or("").to_ascii_lowercase();
            let hidden = match self.hidden_meters.borrow().get(&m.name.to_ascii_lowercase()).copied() {
                Some(h) => h,
                None => self.num(m, "Hidden", 0.0) != 0.0,
            };

            let x = self.position(m, "X", px, pw);
            let y = self.position(m, "Y", py, ph);
            let (w, h);
            // Top-left corner of the meter's box; an aligned string's differs from its X/Y.
            let mut corner = (x as f32, y as f32);
            let solid = self.opt(m, "SolidColor").and_then(|c| parse_color(&c)).filter(|c| c[3] > 0.0);

            match kind.as_str() {
                "string" => {
                    let style = self.text_style(m);
                    let text = self.clip_string(m, self.meter_text(m, now), &style, measure);
                    let (tw, th) = if text.is_empty() { (0.0, 0.0) } else { measure(&text, &style) };
                    let stretch = self.opt(m, "TransformationMatrix").and_then(|t| t.split(';').next().and_then(|a| self.eval(a))).map_or(1.0, |v| v as f32).max(0.05);
                    let (across, down) = string_align(&self.opt(m, "StringAlign").unwrap_or_default());
                    let (left, top) = (aligned(x as f32, tw, across), aligned(y as f32, th, down));
                    // A set W/H is the meter's size for layout, even when its text is empty or shorter.
                    w = if self.opt(m, "W").is_some() { self.num(m, "W", tw as f64) as i32 } else { tw.ceil() as i32 };
                    h = if self.opt(m, "H").is_some() { self.num(m, "H", th as f64) as i32 } else { th.ceil() as i32 };
                    corner = (aligned(x as f32, w as f32, across), aligned(y as f32, h as f32, down));
                    if !hidden {
                        // Aligning may push text over the skin's edge; a meter that itself starts
                        // outside is meant to be cut.
                        let mut room = |l: f32, t: f32, r: f32, b: f32| {
                            if x >= 0 {
                                min_l = min_l.min(l);
                            }
                            if y >= 0 {
                                min_t = min_t.min(t);
                            }
                            max_r = max_r.max(r);
                            max_b = max_b.max(b);
                        };
                        if let Some(c) = solid {
                            let (bw, bh) = (self.num(m, "W", tw as f64) as f32, self.num(m, "H", th as f64) as f32);
                            room(corner.0, corner.1, corner.0 + bw, corner.1 + bh);
                            scene.items.push(Item::Rect { x: corner.0, y: corner.1, w: bw, h: bh, radius: 0.0, fill: c, stroke: [0.0; 4], stroke_width: 0.0 });
                        }
                        if !text.is_empty() {
                            let color = self.color(&self.inline_color(m).or_else(|| self.opt(m, "FontColor")).unwrap_or_default(), [0.0, 0.0, 0.0, 1.0]);
                            room(left, top, left + tw * stretch, top + th);
                            if across == Align::Left || !text.contains('\n') {
                                scene.items.push(Item::Text { text, style, color, x: left, y: top, stretch });
                            } else {
                                // Every line is centred or right-aligned on its own.
                                let line_h = th / text.split('\n').count() as f32;
                                for (i, line) in text.split('\n').enumerate().filter(|(_, l)| !l.trim().is_empty()) {
                                    let line = line.trim_end();
                                    let at = aligned(x as f32, measure(line, &style).0, across);
                                    scene.items.push(Item::Text { text: line.to_string(), style: style.clone(), color, x: at, y: top + i as f32 * line_h, stretch });
                                }
                            }
                        }
                    }
                }
                "image" => {
                    let mut iw = self.num(m, "W", 0.0) as f32;
                    let mut ih = self.num(m, "H", 0.0) as f32;
                    let path = self.image_path(m, now);
                    let keep_ratio = self.num(m, "PreserveAspectRatio", 0.0) == 1.0;
                    let natural = if iw > 0.0 && ih > 0.0 && !keep_ratio { None } else { path.as_deref().and_then(crate::gfx::picture_size) };
                    if let Some((nw, nh)) = natural {
                        (iw, ih) = match (iw > 0.0, ih > 0.0) {
                            (false, false) => (nw, nh),
                            (true, false) => (iw, iw * nh / nw),
                            (false, true) => (ih * nw / nh, ih),
                            (true, true) => (iw, ih),
                        };
                    }
                    // Icons are square when only a width is given, and so is a picture whose
                    // size can't be read.
                    w = iw.round() as i32;
                    h = if ih > 0.0 { ih.round() as i32 } else { iw.round() as i32 };
                    if !hidden {
                        if let (Some(c), true, true) = (solid, iw > 0.0, ih > 0.0) {
                            scene.items.push(Item::Rect { x: x as f32, y: y as f32, w: iw, h: ih, radius: 0.0, fill: c, stroke: [0.0; 4], stroke_width: 0.0 });
                            max_r = max_r.max(x as f32 + iw);
                            max_b = max_b.max(y as f32 + ih);
                        }
                        if let Some(path) = path {
                            let alpha = self.num(m, "ImageAlpha", 255.0).clamp(0.0, 255.0) as f32 / 255.0;
                            let tint = self.opt(m, "ImageTint").and_then(|t| parse_color(&t)).unwrap_or([1.0; 4]);
                            if iw > 0.0 {
                                max_r = max_r.max(x as f32 + iw);
                                max_b = max_b.max(y as f32 + if ih > 0.0 { ih } else { iw });
                            }
                            // PreserveAspectRatio=1 fits the whole picture inside the meter, centred.
                            let (dw, dh) = match natural {
                                Some((nw, nh)) if keep_ratio => {
                                    let fit = (iw / nw).min(ih / nh);
                                    (nw * fit, nh * fit)
                                }
                                _ => (iw, ih),
                            };
                            let (dx, dy) = ((iw - dw) / 2.0, (ih - dh) / 2.0);
                            scene.items.push(Item::Image { path, x: x as f32 + dx, y: y as f32 + dy, w: dw, h: dh, alpha, tint });
                        }
                    }
                }
                "shape" => {
                    let (mut sw, mut sh) = (0f32, 0f32);
                    for key in shape_keys(m) {
                        let Some(def) = self.opt(m, &key) else { continue };
                        for item in self.shape(m, &def, x as f32, y as f32) {
                            if let Some((r, b)) = item_extent(&item) {
                                sw = sw.max(r - x as f32);
                                sh = sh.max(b - y as f32);
                            }
                            if !hidden {
                                scene.items.push(item);
                            }
                        }
                    }
                    w = sw.ceil() as i32;
                    h = sh.ceil() as i32;
                    if !hidden {
                        max_r = max_r.max(x as f32 + sw);
                        max_b = max_b.max(y as f32 + sh);
                    }
                }
                "bar" => {
                    let (bw, bh) = (self.num(m, "W", 0.0) as f32, self.num(m, "H", 0.0) as f32);
                    w = bw as i32;
                    h = bh as i32;
                    if !hidden && bw > 0.0 && bh > 0.0 {
                        if let Some(c) = solid {
                            scene.items.push(Item::Rect { x: x as f32, y: y as f32, w: bw, h: bh, radius: 0.0, fill: c, stroke: [0.0; 4], stroke_width: 0.0 });
                        }
                        let rel = self.opt(m, "MeasureName").and_then(|n| self.reading(&n)).map_or(0.0, |r| r.relative()) as f32;
                        let color = self.opt(m, "BarColor").and_then(|c| parse_color(&c)).unwrap_or([0.0, 1.0, 0.0, 1.0]);
                        let flip = self.num(m, "Flip", 0.0) != 0.0;
                        let horizontal = self.opt(m, "BarOrientation").is_some_and(|o| o.trim().eq_ignore_ascii_case("horizontal"));
                        let (fx, fy, fw, fh) = match (horizontal, flip) {
                            (true, false) => (x as f32, y as f32, bw * rel, bh),
                            (true, true) => (x as f32 + bw * (1.0 - rel), y as f32, bw * rel, bh),
                            (false, false) => (x as f32, y as f32 + bh * (1.0 - rel), bw, bh * rel),
                            (false, true) => (x as f32, y as f32, bw, bh * rel),
                        };
                        if fw > 0.0 && fh > 0.0 {
                            scene.items.push(Item::Rect { x: fx, y: fy, w: fw, h: fh, radius: 0.0, fill: color, stroke: [0.0; 4], stroke_width: 0.0 });
                        }
                        max_r = max_r.max(x as f32 + bw);
                        max_b = max_b.max(y as f32 + bh);
                    }
                }
                "roundline" => {
                    let (rw, rh) = (self.num(m, "W", 0.0) as f32, self.num(m, "H", 0.0) as f32);
                    w = rw as i32;
                    h = rh as i32;
                    if !hidden && rw > 0.0 && rh > 0.0 {
                        let rel = self.opt(m, "MeasureName").and_then(|n| self.reading(&n)).map_or(0.0, |r| r.relative()) as f32;
                        let (cx, cy) = (x as f32 + rw / 2.0, y as f32 + rh / 2.0);
                        let len = self.num(m, "LineLength", (rw.min(rh) / 2.0) as f64) as f32;
                        let start = self.num(m, "LineStart", 0.0) as f32;
                        let a0 = self.num(m, "StartAngle", 0.0) as f32;
                        let sweep = self.num(m, "RotationAngle", std::f64::consts::TAU) as f32;
                        let a = a0 + sweep * rel;
                        let stroke = self.opt(m, "LineColor").and_then(|c| parse_color(&c)).unwrap_or([0.0, 0.0, 0.0, 1.0]);
                        let stroke_width = self.num(m, "LineWidth", 1.0) as f32;
                        scene.items.push(Item::Line { x1: cx + a.cos() * start, y1: cy + a.sin() * start, x2: cx + a.cos() * len, y2: cy + a.sin() * len, stroke, stroke_width });
                        // Room for the whole turn, so the window keeps its size while the hand moves.
                        let reach = len.abs().max(start.abs()) + stroke_width / 2.0;
                        if x >= 0 && len.abs() > rw / 2.0 {
                            min_l = min_l.min(cx - reach);
                        }
                        if y >= 0 && len.abs() > rh / 2.0 {
                            min_t = min_t.min(cy - reach);
                        }
                        max_r = max_r.max(x as f32 + rw).max(cx + reach);
                        max_b = max_b.max(y as f32 + rh).max(cy + reach);
                    }
                }
                "line" | "histogram" => {
                    let (gw, gh) = (self.num(m, "W", 0.0) as f32, self.num(m, "H", 0.0) as f32);
                    w = gw as i32;
                    h = gh as i32;
                    if !hidden && gw >= 1.0 && gh > 0.0 {
                        if let Some(c) = solid {
                            scene.items.push(Item::Rect { x: x as f32, y: y as f32, w: gw, h: gh, radius: 0.0, fill: c, stroke: [0.0; 4], stroke_width: 0.0 });
                        }
                        let rel = self.opt(m, "MeasureName").and_then(|n| self.reading(&n)).map_or(0.0, |r| r.relative()) as f32;
                        let cap = gw as usize;
                        let mut all = self.history.borrow_mut();
                        let hist = all.entry(m.name.to_ascii_lowercase()).or_default();
                        if tick || hist.is_empty() {
                            hist.push_back(rel);
                        }
                        while hist.len() > cap {
                            hist.pop_front();
                        }
                        let left_start = self.opt(m, "GraphStart").is_some_and(|g| g.trim().eq_ignore_ascii_case("left"));
                        let flip = self.num(m, "Flip", 0.0) != 0.0;
                        // Newest sample sits at the start edge: right by default.
                        let col = |i: usize| -> f32 {
                            let from_start = (hist.len() - 1 - i) as f32;
                            if left_start { x as f32 + from_start } else { x as f32 + gw - 1.0 - from_start }
                        };
                        let top = |v: f32| -> f32 { if flip { y as f32 } else { y as f32 + gh * (1.0 - v) } };
                        if kind == "histogram" {
                            let fill = self.opt(m, "PrimaryColor").and_then(|c| parse_color(&c)).unwrap_or([0.0, 1.0, 0.0, 1.0]);
                            for (i, &v) in hist.iter().enumerate() {
                                let ph = gh * v;
                                if ph > 0.0 {
                                    scene.items.push(Item::Rect { x: col(i), y: if flip { y as f32 } else { y as f32 + gh - ph }, w: 1.0, h: ph, radius: 0.0, fill, stroke: [0.0; 4], stroke_width: 0.0 });
                                }
                            }
                        } else {
                            let stroke = self.opt(m, "LineColor").and_then(|c| parse_color(&c)).unwrap_or([1.0, 1.0, 1.0, 1.0]);
                            let stroke_width = self.num(m, "LineWidth", 1.0) as f32;
                            for i in 1..hist.len() {
                                let (a, b) = (hist[i - 1], hist[i]);
                                scene.items.push(Item::Line { x1: col(i - 1), y1: top(a), x2: col(i), y2: top(b), stroke, stroke_width });
                            }
                        }
                        max_r = max_r.max(x as f32 + gw);
                        max_b = max_b.max(y as f32 + gh);
                    }
                }
                _ => {
                    w = self.num(m, "W", 0.0) as i32;
                    h = self.num(m, "H", 0.0) as i32;
                }
            }

            geo.insert(m.name.to_ascii_lowercase(), [x as f64, y as f64, w as f64, h as f64]);
            if !hidden && w > 0 && h > 0 {
                let actions: Vec<_> = MOUSE_ACTIONS.iter().filter_map(|k| Some((*k, self.opt(m, k)?)).filter(|(_, v)| !v.trim().is_empty())).collect();
                if !actions.is_empty() {
                    scene.hits.push(Hit { x: corner.0, y: corner.1, w: w as f32, h: h as f32, actions });
                }
            }
            // String meters anchor relative positioning on their X (the align point).
            px = x;
            py = y;
            pw = w;
            ph = h;
        }

        *self.geo.borrow_mut() = geo;
        let set_size = |key: &str| self.window.as_ref().map(|s| self.num(s, key, 0.0)).filter(|v| *v >= 1.0).map(|v| v as u32);
        let (set_w, set_h) = (set_size("SkinWidth"), set_size("SkinHeight"));
        scene.fixed = (set_w.is_some(), set_h.is_some());
        scene.width = set_w.unwrap_or(1);
        scene.height = set_h.unwrap_or(1);
        scene.grow_to([min_l, min_t, max_r, max_b]);
        scene
    }

    /// The picture an Image meter shows: a full path, or None when it has no ImageName.
    fn image_path(&self, m: &Section, now: &SYSTEMTIME) -> Option<String> {
        let name = self.opt(m, "ImageName").map(|n| self.expand_sections(&n, now)).filter(|n| !n.trim().is_empty())?;
        let mut path = PathBuf::from(name.trim());
        if path.is_relative() {
            let base = self.opt(m, "ImagePath").map(PathBuf::from).or_else(|| self.file.parent().map(|d| d.to_path_buf())).unwrap_or_default();
            path = base.join(path);
        }
        // Skins may leave the extension off: it is .png then.
        if path.extension().is_none() {
            path.set_extension("png");
        }
        Some(path.display().to_string())
    }

    /// Applies ClipString. 1 cuts the text to W, wrapping when H has room for more lines; 2 wraps
    /// it to W or ClipStringW, as far down as H or ClipStringH allows.
    fn clip_string(&self, m: &Section, text: String, style: &TextStyle, measure: &mut dyn FnMut(&str, &TextStyle) -> (f32, f32)) -> String {
        let mode = self.num(m, "ClipString", 0.0) as i32;
        if text.is_empty() || !(1..=2).contains(&mode) {
            return text;
        }
        let side = |key: &str| {
            let set = self.num(m, key, 0.0);
            let v = if set <= 0.0 && mode == 2 { self.num(m, &format!("ClipString{key}"), 0.0) } else { set };
            (v > 0.0).then_some(v as f32)
        };
        let Some(max_w) = side("W") else { return text };
        let line_h = measure("X", style).1.max(1.0);
        // Without a height every line of the text's own stays, but mode 1 adds none.
        let (wrap_to, max_lines) = match side("H") {
            Some(h) => {
                let n = ((h / line_h) as usize).max(1);
                (n, n)
            }
            None if mode == 2 => (usize::MAX, usize::MAX),
            None => (1, usize::MAX),
        };
        let input = ClipInput { text, style: style.clone(), max_w, wrap_to, max_lines };
        if let Some((_, done)) = self.clipped.borrow().get(&m.name).filter(|(i, _)| *i == input) {
            return done.clone();
        }
        let done = clip_text(&input.text, max_w, wrap_to, max_lines, &mut |t| measure(t, style).0);
        self.clipped.borrow_mut().insert(m.name.clone(), (input, done.clone()));
        done
    }

    fn position(&self, m: &Section, key: &str, prev: i32, prev_size: i32) -> i32 {
        let raw = self.opt(m, key).unwrap_or_else(|| "0".into());
        let raw = raw.trim();
        let (body, rel) = match raw.chars().last() {
            Some('r') => (&raw[..raw.len() - 1], Some(false)),
            Some('R') => (&raw[..raw.len() - 1], Some(true)),
            _ => (raw, None),
        };
        let v = self.eval(body).unwrap_or(0.0) as i32;
        match rel {
            None => v,
            Some(false) => prev + v,
            Some(true) => prev + prev_size + v,
        }
    }

    /// Last pattern-less `InlineSetting Color | ...` of a String meter: it colours the whole text.
    fn inline_color(&self, m: &Section) -> Option<String> {
        (1..10).rev().find_map(|n| {
            let sfx = if n == 1 { String::new() } else { n.to_string() };
            if self.opt(m, &format!("InlinePattern{sfx}")).is_some() {
                return None;
            }
            let v = self.opt(m, &format!("InlineSetting{sfx}"))?;
            let (k, c) = v.split_once('|')?;
            k.trim().eq_ignore_ascii_case("color").then(|| c.trim().to_string())
        })
    }

    fn text_style(&self, m: &Section) -> TextStyle {
        let style = self.opt(m, "StringStyle").unwrap_or_default().to_ascii_lowercase();
        let mut weight = if style.contains("bold") { 700 } else { 400 };
        if let Some(fw) = self.opt(m, "FontWeight").and_then(|v| self.eval(&v)) {
            weight = fw.clamp(1.0, 999.0) as u32;
        }
        let mut spacing = [0.0; 3];
        let mut face = self.opt(m, "FontFace").unwrap_or_else(|| "Arial".into());
        let mut size = self.num(m, "FontSize", 10.0) as f32;
        for n in 1..10 {
            let sfx = if n == 1 { String::new() } else { n.to_string() };
            let Some(v) = self.opt(m, &format!("InlineSetting{sfx}")) else { continue };
            // Settings with an InlinePattern style only part of the text; those are not drawn per-run.
            let whole = self.opt(m, &format!("InlinePattern{sfx}")).is_none();
            let parts: Vec<&str> = v.split('|').map(str::trim).collect();
            match parts.first().map(|p| p.to_ascii_lowercase()).as_deref() {
                Some("characterspacing") => {
                    for (i, p) in parts.iter().skip(1).take(3).enumerate() {
                        spacing[i] = self.eval(p).unwrap_or(0.0) as f32;
                    }
                }
                Some("face") if whole => face = parts.get(1).copied().unwrap_or(&face).to_string(),
                Some("size") if whole => size = parts.get(1).and_then(|p| self.eval(p)).map_or(size, |s| s as f32),
                Some("weight") if whole => weight = parts.get(1).and_then(|p| self.eval(p)).map_or(weight, |w| w.clamp(1.0, 999.0) as u32),
                _ => {}
            }
        }
        TextStyle {
            face,
            size: size * 4.0 / 3.0,
            weight,
            italic: style.contains("italic"),
            spacing,
        }
    }

    fn meter_text(&self, m: &Section, now: &SYSTEMTIME) -> String {
        let mut values = Vec::new();
        let has = |k: &str| m.get(k).is_some();
        let over = (has("AutoScale") || has("NumOfDecimals") || has("Scale") || has("Percentual")).then(|| {
            measure::Fmt::new(self.num(m, "NumOfDecimals", 0.0) as i32, self.num(m, "Percentual", 0.0) != 0.0, self.num(m, "AutoScale", 0.0) as i32, self.num(m, "Scale", 1.0))
        });
        if let Some(name) = self.opt(m, "MeasureName") {
            values.push(self.measure_value(&name, now, over.as_ref()));
        }
        for i in 2..10 {
            match self.opt(m, &format!("MeasureName{i}")) {
                Some(name) => values.push(self.measure_value(&name, now, over.as_ref())),
                None => break,
            }
        }
        let mut text = match self.opt(m, "Text") {
            Some(t) => {
                let mut t = t;
                for (i, v) in values.iter().enumerate().rev() {
                    t = t.replace(&format!("%{}", i + 1), v);
                }
                t
            }
            None => values.first().cloned().unwrap_or_default(),
        };
        text = self.expand_sections(&text, now).replace("\\n", "\n");
        match self.opt(m, "StringCase").unwrap_or_default().to_ascii_lowercase().as_str() {
            "upper" => text.to_uppercase(),
            "lower" => text.to_lowercase(),
            "proper" => proper_case(&text),
            _ => text,
        }
    }

    fn color(&self, v: &str, default: Rgba) -> Rgba {
        parse_color(v).unwrap_or(default)
    }

    /// Parses `Rectangle x,y,w,h[,r] | Fill Color c | Stroke Color c | StrokeWidth n`.
    fn shape(&self, m: &Section, def: &str, mx: f32, my: f32) -> Vec<Item> {
        self.shape_items(m, def, mx, my).unwrap_or_default()
    }

    /// A gradient named by a `Fill LinearGradient Name` modifier: `angle | color ; offset | ...`.
    fn gradient(&self, m: &Section, name: &str, radial: bool) -> Option<Grad> {
        let spec = self.opt(m, name)?;
        let mut parts = spec.split('|').map(str::trim);
        let first = parts.next()?;
        let angle = if radial { 0.0 } else { self.eval(first).unwrap_or(0.0) as f32 };
        let mut stops: Vec<(Rgba, f32)> = parts
            .filter_map(|p| {
                let (c, o) = p.rsplit_once(';')?;
                Some((parse_color(c.trim())?, o.trim().parse::<f32>().ok()?))
            })
            .collect();
        stops.sort_by(|a, b| a.1.total_cmp(&b.1));
        (stops.len() >= 2).then_some(Grad { angle, radial, stops })
    }

    fn shape_items(&self, m: &Section, def: &str, mx: f32, my: f32) -> Option<Vec<Item>> {
        let mut parts = def.split('|').map(str::trim);
        let head = parts.next()?;
        let (kind, args) = head.split_once(char::is_whitespace)?;
        let kind = kind.to_ascii_lowercase();
        let a: Vec<f32> = split_args(args).iter().filter_map(|s| self.eval(s)).map(|v| v as f32).collect();
        let need = match kind.as_str() {
            "rectangle" | "line" => 4,
            "ellipse" => 3,
            _ => return None,
        };
        if a.len() < need {
            return None;
        }
        let mut fill = [1.0, 1.0, 1.0, 1.0];
        let mut stroke = [0.0, 0.0, 0.0, 1.0];
        let mut stroke_width = 1.0;
        let mut grad = None;
        for p in parts {
            let lower = p.to_ascii_lowercase();
            if let Some(n) = lower.strip_prefix("fill lineargradient") {
                grad = self.gradient(m, p[p.len() - n.len()..].trim(), false);
            } else if let Some(n) = lower.strip_prefix("fill radialgradient") {
                grad = self.gradient(m, p[p.len() - n.len()..].trim(), true);
            } else if let Some(c) = lower.strip_prefix("fill color") {
                fill = parse_color(c.trim()).unwrap_or(fill);
            } else if let Some(c) = lower.strip_prefix("stroke color") {
                stroke = parse_color(c.trim()).unwrap_or(stroke);
            } else if let Some(n) = lower.strip_prefix("strokewidth") {
                stroke_width = self.eval(n.trim()).unwrap_or(1.0) as f32;
            }
        }
        let mut out = Vec::new();
        if let Some(grad) = grad {
            fill = [0.0; 4];
            match kind.as_str() {
                "ellipse" => {
                    let ry = a.get(3).copied().unwrap_or(a[2]);
                    out.push(Item::GradFill { x: mx + a[0] - a[2], y: my + a[1] - ry, w: a[2] * 2.0, h: ry * 2.0, radius: 0.0, ellipse: true, grad });
                }
                "line" => {}
                _ => out.push(Item::GradFill { x: mx + a[0], y: my + a[1], w: a[2], h: a[3], radius: a.get(4).copied().unwrap_or(0.0), ellipse: false, grad }),
            }
        }
        out.push(match kind.as_str() {
            "ellipse" => Item::Ellipse { cx: mx + a[0], cy: my + a[1], rx: a[2], ry: a.get(3).copied().unwrap_or(a[2]), fill, stroke, stroke_width },
            "line" => Item::Line { x1: mx + a[0], y1: my + a[1], x2: mx + a[2], y2: my + a[3], stroke, stroke_width },
            _ => Item::Rect { x: mx + a[0], y: my + a[1], w: a[2], h: a[3], radius: a.get(4).copied().unwrap_or(0.0), fill, stroke, stroke_width },
        });
        Some(out)
    }
}

/// How a String meter sits on its X/Y: `StringAlign=RightCenter` is (Right, Center). A plain
/// `Center` only centres horizontally.
fn string_align(v: &str) -> (Align, Align) {
    let v = v.trim().to_ascii_lowercase();
    let (across, rest) = if let Some(r) = v.strip_prefix("center") {
        (Align::Center, r)
    } else if let Some(r) = v.strip_prefix("right") {
        (Align::Right, r)
    } else {
        (Align::Left, v.strip_prefix("left").unwrap_or(&v))
    };
    let down = match rest {
        "center" => Align::Center,
        "bottom" => Align::Right,
        _ => Align::Left,
    };
    (across, down)
}

/// Where something `size` long starts when it is aligned on `at` (Left also means top, Right bottom).
fn aligned(at: f32, size: f32, align: Align) -> f32 {
    match align {
        Align::Left => at,
        Align::Center => at - size / 2.0,
        Align::Right => at - size,
    }
}

/// Everything a ClipString result depends on.
#[derive(Debug, PartialEq)]
struct ClipInput {
    text: String,
    style: TextStyle,
    max_w: f32,
    wrap_to: usize,
    max_lines: usize,
}

/// Cuts `text` to `max_w` pixels: words wrap while there are fewer than `wrap_to` lines, at most
/// `max_lines` stay, and what is left over ends in an ellipsis (ClipString).
fn clip_text(text: &str, max_w: f32, wrap_to: usize, max_lines: usize, width: &mut dyn FnMut(&str) -> f32) -> String {
    let mut lines: Vec<String> = Vec::new();
    for para in text.split('\n') {
        let mut line = String::new();
        for word in para.split_inclusive(' ') {
            let next = format!("{line}{word}");
            if lines.len() + 1 < wrap_to && !line.is_empty() && width(next.trim_end()) > max_w {
                lines.push(std::mem::take(&mut line).trim_end().to_string());
                line = word.to_string();
            } else {
                line = next;
            }
        }
        lines.push(line);
    }
    let cut = lines.len() > max_lines;
    if cut {
        lines.truncate(max_lines);
    }
    let last = lines.len() - 1;
    for (i, line) in lines.iter_mut().enumerate() {
        if width(line.trim_end()) > max_w || (cut && i == last) {
            *line = ellipsize(line, max_w, width);
        }
    }
    lines.join("\n")
}

/// The longest start of `line` that fits `max_w` together with an ellipsis.
fn ellipsize(line: &str, max_w: f32, width: &mut dyn FnMut(&str) -> f32) -> String {
    let ends: Vec<usize> = line.char_indices().map(|(i, _)| i).chain([line.len()]).collect();
    let shown = |n: usize| format!("{}\u{2026}", line[..ends[n]].trim_end());
    let (mut fits, mut over) = (0, ends.len());
    while over - fits > 1 {
        let mid = (fits + over) / 2;
        if width(&shown(mid)) <= max_w {
            fits = mid;
        } else {
            over = mid;
        }
    }
    shown(fits)
}

/// Right and bottom edge of a shape item, stroke included.
fn item_extent(item: &Item) -> Option<(f32, f32)> {
    match item {
        Item::Rect { x, y, w, h, stroke_width, .. } => Some((x + w + stroke_width / 2.0, y + h + stroke_width / 2.0)),
        Item::Ellipse { cx, cy, rx, ry, stroke_width, .. } => Some((cx + rx + stroke_width / 2.0, cy + ry + stroke_width / 2.0)),
        Item::GradFill { x, y, w, h, .. } => Some((x + w, y + h)),
        Item::Line { x1, y1, x2, y2, stroke_width, .. } => Some((x1.max(*x2) + stroke_width / 2.0, y1.max(*y2) + stroke_width / 2.0)),
        _ => None,
    }
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

fn shape_keys(m: &Section) -> Vec<String> {
    let mut keys = vec!["Shape".to_string()];
    for i in 2..64 {
        let k = format!("Shape{i}");
        if m.get(&k).is_none() {
            break;
        }
        keys.push(k);
    }
    keys
}

/// Splits on commas that are not inside parentheses.
fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0;
    let mut cur = String::new();
    for c in s.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                out.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    out.push(cur);
    out.into_iter().map(|s| s.trim().to_string()).collect()
}

/// `r,g,b[,a]` (0-255, formulas allowed) or hex `RRGGBB[AA]`.
pub fn parse_color(v: &str) -> Option<Rgba> {
    let v = v.trim();
    if v.contains(',') {
        let n: Vec<f64> = split_args(v).iter().map(|s| formula::number(s)).collect::<Option<_>>()?;
        if n.len() < 3 {
            return None;
        }
        let c = |i: usize| (n.get(i).copied().unwrap_or(255.0).clamp(0.0, 255.0) / 255.0) as f32;
        return Some([c(0), c(1), c(2), c(3)]);
    }
    let hex = v.trim_start_matches('#');
    if (hex.len() == 6 || hex.len() == 8) && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        let b = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).unwrap_or(255) as f32 / 255.0;
        return Some([b(0), b(2), b(4), if hex.len() == 8 { b(6) } else { 1.0 }]);
    }
    None
}

/// `"a":"b","c":"d"` → [(a, b), (c, d)]. Quotes are optional; separators inside quotes
/// are literal.
fn parse_substitute(v: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let mut parts: Vec<String> = vec![String::new()];
    let mut in_quote = false;
    let flush = |parts: &mut Vec<String>, pairs: &mut Vec<(String, String)>| {
        if parts.len() == 2 {
            pairs.push((parts[0].clone(), parts[1].clone()));
        }
        parts.clear();
        parts.push(String::new());
    };
    for c in v.chars() {
        match c {
            '"' => in_quote = !in_quote,
            ':' if !in_quote => parts.push(String::new()),
            ',' if !in_quote => flush(&mut parts, &mut pairs),
            c if c.is_whitespace() && !in_quote => {}
            _ => parts.last_mut().unwrap().push(c),
        }
    }
    flush(&mut parts, &mut pairs);
    pairs
}

fn proper_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut start = true;
    for c in s.chars() {
        if start {
            out.extend(c.to_uppercase());
        } else {
            out.extend(c.to_lowercase());
        }
        start = c.is_whitespace();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn substitute_and_colors() {
        assert_eq!(parse_substitute(r#""AM":"am","PM":"pm""#), vec![("AM".into(), "am".into()), ("PM".into(), "pm".into())]);
        assert_eq!(parse_substitute(r#""Friday":"Fri","17":"evening""#)[1], ("17".into(), "evening".into()));
        assert_eq!(parse_color("255,255,255"), Some([1.0, 1.0, 1.0, 1.0]));
        assert_eq!(parse_color("255,255,255,0"), Some([1.0, 1.0, 1.0, 0.0]));
        assert_eq!(parse_color("FF0000"), Some([1.0, 0.0, 0.0, 1.0]));
        assert_eq!(split_args("1,1,(1*1.3),(58*1.3),0").len(), 5);
    }

    #[test]
    fn section_variables_first_duplicate_and_on_update_bangs() {
        let dir = std::env::temp_dir().join(format!("lumen_sec_test_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("S")).unwrap();
        std::fs::write(
            dir.join("S").join("s.ini"),
            "[Variables]
V=0
[MeasureC]
Measure=Calc
Formula=1500
MaxValue=3000
OnUpdateAction=[!SetVariable V \"(2+3)\"]
[MeterT]
Meter=String
Text=#V# [MeasureC:/1000,1] [MeasureC:%] [MeasureC:MaxValue] [Plug:/10,0]
Text=ignored
",
        )
        .unwrap();
        let skin = Skin::load(&dir, "S\\s.ini", &Overrides::default()).unwrap();
        let scene = skin.layout(&SYSTEMTIME::default(), &mut |t, _| (t.len() as f32, 10.0));
        let _ = std::fs::remove_dir_all(&dir);
        let text = scene.items.iter().find_map(|i| if let Item::Text { text, .. } = i { Some(text.clone()) } else { None }).unwrap();
        assert_eq!(text, "5 1.5 50 3000 [Plug:/10,0]");
    }

    #[test]
    fn meters_with_mouse_actions_become_hit_regions() {
        let dir = std::env::temp_dir().join(format!("lumen_hit_test_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("S")).unwrap();
        std::fs::write(
            dir.join("S").join("s.ini"),
            "[B]
Meter=Shape
Shape=Rectangle 10,20,40,30 | StrokeWidth 0
LeftMouseUpAction=[!SetVariable X 1]
MouseOverAction=[!Redraw]
[Plain]
Meter=Shape
Shape=Rectangle 0,0,5,5
",
        )
        .unwrap();
        let skin = Skin::load(&dir, "S\\s.ini", &Overrides::default()).unwrap();
        let scene = skin.layout(&SYSTEMTIME::default(), &mut |t, _| (t.len() as f32, 10.0));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(scene.hits.len(), 1);
        let h = &scene.hits[0];
        assert_eq!((h.x, h.y, h.w, h.h), (0.0, 0.0, 50.0, 50.0)); // a shape meter spans from its origin to its far edge
        let keys: Vec<_> = h.actions.iter().map(|(k, _)| *k).collect();
        assert_eq!(keys, ["LeftMouseUpAction", "MouseOverAction"]);
    }

    #[test]
    fn shape_gradient_fill_sorts_stops_and_mediakey_is_known() {
        let dir = std::env::temp_dir().join(format!("lumen_grad_test_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("S")).unwrap();
        std::fs::write(
            dir.join("S").join("s.ini"),
            "[K]
Measure=MediaKey
[G]
Measure=Plugin
Plugin=FrostedGlass
Type=None
[S]
Meter=Shape
Shape=Rectangle 0,0,100,50,5 | Fill LinearGradient Grd | StrokeWidth 0
Grd=90 | 0,0,255,255 ; 1.0 | 255,0,0,255 ; 0.0
",
        )
        .unwrap();
        let skin = Skin::load(&dir, "S\\s.ini", &Overrides::default()).unwrap();
        let scene = skin.layout(&SYSTEMTIME::default(), &mut |t, _| (t.len() as f32, 10.0));
        let _ = std::fs::remove_dir_all(&dir);
        let g = scene.items.iter().find_map(|i| if let Item::GradFill { grad, .. } = i { Some(grad.clone()) } else { None }).expect("gradient item");
        assert_eq!(g.angle, 90.0);
        assert_eq!(g.stops.len(), 2);
        assert_eq!(g.stops[0].1, 0.0);
        assert_eq!(g.stops[0].0[0], 1.0);
        assert!(skin.unsupported.is_empty(), "{:?}", skin.unsupported);
    }

    #[test]
    fn string_meter_autoscale_overrides_measure_format() {
        let dir = std::env::temp_dir().join(format!("lumen_scale_test_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("S")).unwrap();
        std::fs::write(
            dir.join("S").join("s.ini"),
            "[M]\nMeasure=Calc\nFormula=3*1024*1024\n[T]\nMeter=String\nMeasureName=M\nText=%1\nAutoScale=1\nNumOfDecimals=1\n",
        )
        .unwrap();
        let skin = Skin::load(&dir, "S\\s.ini", &Overrides::default()).unwrap();
        let scene = skin.layout(&SYSTEMTIME::default(), &mut |t, _| (t.len() as f32, 10.0));
        let _ = std::fs::remove_dir_all(&dir);
        let text = scene.items.iter().find_map(|i| if let Item::Text { text, .. } = i { Some(text.clone()) } else { None }).unwrap();
        assert_eq!(text, "3.0 M");
    }

    #[test]
    fn image_name_expands_measure_section_variables() {
        let dir = std::env::temp_dir().join(format!("lumen_imgvar_test_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("S")).unwrap();
        std::fs::write(
            dir.join("S").join("s.ini"),
            "[M]\nMeasure=Calc\nFormula=7\n[I]\nMeter=Image\nImageName=a\\[M].png\nDynamicVariables=1\n",
        )
        .unwrap();
        let skin = Skin::load(&dir, "S\\s.ini", &Overrides::default()).unwrap();
        let scene = skin.layout(&SYSTEMTIME::default(), &mut |t, _| (t.len() as f32, 10.0));
        let _ = std::fs::remove_dir_all(&dir);
        let path = scene.items.iter().find_map(|i| if let Item::Image { path, .. } = i { Some(path.clone()) } else { None });
        // Missing file may skip the item; accept either, but never a literal "[M]".
        if let Some(p) = path {
            assert!(p.ends_with("a\\7.png"), "{p}");
        }
    }

    #[test]
    fn bracket_and_nested_variables_resolve() {
        let dir = std::env::temp_dir().join(format!("lumen_brk_test_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("S")).unwrap();
        std::fs::write(
            dir.join("S").join("s.ini"),
            "[Variables]
Switch=2
Bg1=red
Bg2=blue
[A]
Meter=String
Text=[#Bg[#Switch]] and [#Missing]
",
        )
        .unwrap();
        let skin = Skin::load(&dir, "S\\s.ini", &Overrides::default()).unwrap();
        let scene = skin.layout(&SYSTEMTIME::default(), &mut |t, _| (t.len() as f32, 10.0));
        let _ = std::fs::remove_dir_all(&dir);
        let texts: Vec<String> = scene.items.iter().filter_map(|i| if let Item::Text { text, .. } = i { Some(text.clone()) } else { None }).collect();
        assert_eq!(texts, vec!["blue and [#Missing]"]);
    }

    #[test]
    fn set_option_overrides_meter_text() {
        let dir = std::env::temp_dir().join(format!("lumen_setopt_test_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("S")).unwrap();
        std::fs::write(
            dir.join("S").join("s.ini"),
            "[M]
Measure=Calc
Formula=1
IfCondition=(M = 1)
IfTrueAction=[!SetOption T Text \"hello\"]
[T]
Meter=String
Text=old
",
        )
        .unwrap();
        let skin = Skin::load(&dir, "S\\s.ini", &Overrides::default()).unwrap();
        let scene = skin.layout(&SYSTEMTIME::default(), &mut |t, _| (t.len() as f32, 10.0));
        let _ = std::fs::remove_dir_all(&dir);
        let texts: Vec<String> = scene.items.iter().filter_map(|i| if let Item::Text { text, .. } = i { Some(text.clone()) } else { None }).collect();
        assert_eq!(texts, vec!["hello"]);
    }

    #[test]
    fn disable_measure_blanks_its_text() {
        let dir = std::env::temp_dir().join(format!("lumen_disable_test_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("S")).unwrap();
        std::fs::write(
            dir.join("S").join("s.ini"),
            "[M]
Measure=Calc
Formula=7
IfCondition=(M = 7)
IfTrueAction=[!DisableMeasure M]
[T]
Meter=String
MeasureName=M
Text=v%1
",
        )
        .unwrap();
        let skin = Skin::load(&dir, "S\\s.ini", &Overrides::default()).unwrap();
        let scene = skin.layout(&SYSTEMTIME::default(), &mut |t, _| (t.len() as f32, 10.0));
        let _ = std::fs::remove_dir_all(&dir);
        let texts: Vec<String> = scene.items.iter().filter_map(|i| if let Item::Text { text, .. } = i { Some(text.clone()) } else { None }).collect();
        assert_eq!(texts, vec!["v"]);
    }

    #[test]
    fn sysinfo_plugin_measure_gives_text() {
        let dir = std::env::temp_dir().join(format!("lumen_sysinfo_test_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("S")).unwrap();
        std::fs::write(
            dir.join("S").join("s.ini"),
            "[B]
Measure=Plugin
Plugin=SysInfo
SysInfoType=OS_BITS
[N]
Measure=NetIn
[T]
Meter=String
MeasureName=B
Text=bits %1
",
        )
        .unwrap();
        let skin = Skin::load(&dir, "S\\s.ini", &Overrides::default()).unwrap();
        let scene = skin.layout(&SYSTEMTIME::default(), &mut |t, _| (t.len() as f32, 10.0));
        let _ = std::fs::remove_dir_all(&dir);
        let texts: Vec<String> = scene.items.iter().filter_map(|i| if let Item::Text { text, .. } = i { Some(text.clone()) } else { None }).collect();
        assert_eq!(texts, vec!["bits 64"]);
    }

    #[test]
    fn variable_wrapping_quotes_are_dropped() {
        let dir = std::env::temp_dir().join(format!("lumen_quote_test_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("S")).unwrap();
        std::fs::write(
            dir.join("S").join("s.ini"),
            "[Variables]
A=\"Top\"
B=\"CPU\"
[T]
Meter=String
Text=#A# 5 #B#
[Q]
Meter=String
Text=\"plain\"
",
        )
        .unwrap();
        let skin = Skin::load(&dir, "S\\s.ini", &Overrides::default()).unwrap();
        let scene = skin.layout(&SYSTEMTIME::default(), &mut |t, _| (t.len() as f32, 10.0));
        let _ = std::fs::remove_dir_all(&dir);
        let texts: Vec<String> = scene.items.iter().filter_map(|i| if let Item::Text { text, .. } = i { Some(text.clone()) } else { None }).collect();
        assert_eq!(texts, vec!["Top 5 CPU", "plain"]);
    }

    #[test]
    fn whole_string_inline_settings_change_font() {
        let dir = std::env::temp_dir().join(format!("lumen_inline_test_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("S")).unwrap();
        std::fs::write(
            dir.join("S").join("s.ini"),
            "[T]\nMeter=String\nText=12 PM\nFontSize=10\nInlineSetting=Face | Segoe UI\nInlineSetting2=Size | 30\nInlineSetting3=Size | 5\nInlinePattern3=PM\n",
        )
        .unwrap();
        let skin = Skin::load(&dir, "S\\s.ini", &Overrides::default()).unwrap();
        let scene = skin.layout(&SYSTEMTIME::default(), &mut |t, _| (t.len() as f32, 10.0));
        let _ = std::fs::remove_dir_all(&dir);
        let style = scene.items.iter().find_map(|i| if let Item::Text { style, .. } = i { Some(style.clone()) } else { None }).unwrap();
        assert_eq!((style.face.as_str(), style.size), ("Segoe UI", 40.0));
    }

    #[test]
    fn calc_reads_numeric_text_of_time_measures() {
        let dir = std::env::temp_dir().join(format!("lumen_timenum_test_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("S")).unwrap();
        std::fs::write(
            dir.join("S").join("s.ini"),
            "[D]\nMeasure=Time\nTimeStamp=\"06/02/20\"\nTimeStampFormat=%D\nFormat=%#d\n[C]\nMeasure=Calc\nFormula=(D = 2) ? D + 1 : 99\n[T]\nMeter=String\nMeasureName=C\nText=%1\n",
        )
        .unwrap();
        let skin = Skin::load(&dir, "S\\s.ini", &Overrides::default()).unwrap();
        let scene = skin.layout(&SYSTEMTIME::default(), &mut |t, _| (t.len() as f32, 10.0));
        let _ = std::fs::remove_dir_all(&dir);
        let texts: Vec<String> = scene.items.iter().filter_map(|i| if let Item::Text { text, .. } = i { Some(text.clone()) } else { None }).collect();
        assert_eq!(texts, vec!["3"]);
    }

    #[test]
    fn syscolor_gives_rgb_and_dynamic_ref_resolves() {
        let dir = std::env::temp_dir().join(format!("lumen_sysc_test_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("S")).unwrap();
        std::fs::write(
            dir.join("S").join("s.ini"),
            "[M]
Measure=Plugin
Plugin=SysColor
ColorType=DWM_COLOR
DisplayType=RGB
[T]
Meter=String
Text=[&M]
",
        )
        .unwrap();
        let skin = Skin::load(&dir, "S\\s.ini", &Overrides::default()).unwrap();
        let scene = skin.layout(&SYSTEMTIME::default(), &mut |t, _| (t.len() as f32, 10.0));
        let _ = std::fs::remove_dir_all(&dir);
        let texts: Vec<String> = scene.items.iter().filter_map(|i| if let Item::Text { text, .. } = i { Some(text.clone()) } else { None }).collect();
        let parts: Vec<&str> = texts[0].split(',').collect();
        assert_eq!(parts.len(), 3, "{texts:?}");
        assert!(parts.iter().all(|p| p.parse::<u8>().is_ok()));
    }

    #[test]
    fn string_measure_yields_its_text() {
        let dir = std::env::temp_dir().join(format!("lumen_strm_test_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("S")).unwrap();
        std::fs::write(
            dir.join("S").join("s.ini"),
            "[Variables]
V=abc
[M]
Measure=String
String=#V#-x
Substitute=\"x\":\"y\"
[T]
Meter=String
MeasureName=M
Text=%1
",
        )
        .unwrap();
        let skin = Skin::load(&dir, "S\\s.ini", &Overrides::default()).unwrap();
        let scene = skin.layout(&SYSTEMTIME::default(), &mut |t, _| (t.len() as f32, 10.0));
        let _ = std::fs::remove_dir_all(&dir);
        let texts: Vec<String> = scene.items.iter().filter_map(|i| if let Item::Text { text, .. } = i { Some(text.clone()) } else { None }).collect();
        assert_eq!(texts, vec!["abc-y"]);
    }

    #[test]
    fn meter_style_lists_fill_in_options_later_styles_win() {
        let dir = std::env::temp_dir().join(format!("lumen_mstyle_test_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("S")).unwrap();
        std::fs::write(
            dir.join("S").join("s.ini"),
            "[Variables]
N=Up
[A]
X=5
Y=7
Text=a
[B]
Y=9
[T]
Meter=String
MeterStyle=A | B
Text=#N#
",
        )
        .unwrap();
        let skin = Skin::load(&dir, "S\\s.ini", &Overrides::default()).unwrap();
        let scene = skin.layout(&SYSTEMTIME::default(), &mut |t, _| (t.len() as f32, 10.0));
        let _ = std::fs::remove_dir_all(&dir);
        let at: Vec<(String, f32, f32)> = scene.items.iter().filter_map(|i| if let Item::Text { text, x, y, .. } = i { Some((text.clone(), *x, *y)) } else { None }).collect();
        assert_eq!(at, vec![("Up".to_string(), 5.0, 9.0)]);
    }

    #[test]
    fn if_match_runs_actions_with_captures() {
        let dir = std::env::temp_dir().join(format!("lumen_ifmatch_test_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("S")).unwrap();
        std::fs::write(
            dir.join("S").join("s.ini"),
            "[M]\nMeasure=Calc\nFormula=12\nIfMatch=(\\d+)\nIfMatchAction=[!SetOption T Text \"n=%1\"]\nIfNotMatchAction=[!SetOption T Text \"none\"]\n[T]\nMeter=String\nText=old\n",
        )
        .unwrap();
        let skin = Skin::load(&dir, "S\\s.ini", &Overrides::default()).unwrap();
        let scene = skin.layout(&SYSTEMTIME::default(), &mut |t, _| (t.len() as f32, 10.0));
        let _ = std::fs::remove_dir_all(&dir);
        let texts: Vec<String> = scene.items.iter().filter_map(|i| if let Item::Text { text, .. } = i { Some(text.clone()) } else { None }).collect();
        assert_eq!(texts, vec!["n=12"]);
    }

    #[test]
    fn if_actions_hide_and_show_meters() {
        let dir = std::env::temp_dir().join(format!("lumen_if_test_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("S")).unwrap();
        std::fs::write(
            dir.join("S").join("s.ini"),
            "[C]\nMeasure=Calc\nFormula=1\nIfAboveValue=0\nIfAboveAction=[!HideMeter A][!ShowMeter B]\n[A]\nMeter=String\nText=aaa\n[B]\nMeter=String\nText=bbb\nHidden=1\n",
        )
        .unwrap();
        let skin = Skin::load(&dir, "S\\s.ini", &Overrides::default()).unwrap();
        let scene = skin.layout(&SYSTEMTIME::default(), &mut |t, _| (t.len() as f32, 10.0));
        let _ = std::fs::remove_dir_all(&dir);
        let texts: Vec<String> = scene.items.iter().filter_map(|i| if let Item::Text { text, .. } = i { Some(text.clone()) } else { None }).collect();
        assert_eq!(texts, vec!["bbb"]);
    }

    /// Lays out one skin file; every character is 10 wide and every line 20 high.
    fn lay_out(name: &str, ini: &str) -> Scene {
        let dir = std::env::temp_dir().join(format!("lumen_{name}_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("S")).unwrap();
        std::fs::write(dir.join("S").join("s.ini"), ini).unwrap();
        let skin = Skin::load(&dir, "S\\s.ini", &Overrides::default()).unwrap();
        let scene = skin.layout(&SYSTEMTIME::default(), &mut |t, _| {
            let widest = t.lines().map(|l| l.chars().count()).max().unwrap_or(0);
            (widest as f32 * 10.0, t.lines().count() as f32 * 20.0)
        });
        let _ = std::fs::remove_dir_all(&dir);
        scene
    }

    fn text_at(scene: &Scene, i: usize) -> (&str, f32, f32) {
        match &scene.items[i] {
            Item::Text { text, x, y, .. } => (text, *x, *y),
            other => panic!("not text: {other:?}"),
        }
    }

    #[test]
    fn text_centred_on_the_left_edge_is_not_cut_off() {
        let scene = lay_out("origin", "[T]\nMeter=String\nText=12345\nX=10\nY=0\nStringAlign=Center\nLeftMouseUpAction=[a]\n[B]\nMeter=Shape\nX=0\nShape=Rectangle 0,0,60,5 | StrokeWidth 0\n");
        assert_eq!(scene.origin, (-15.0, 0.0));
        assert_eq!(text_at(&scene, 0), ("12345", 0.0, 0.0));
        assert!(matches!(scene.items[1], Item::Rect { x, .. } if x == 15.0));
        assert_eq!((scene.hits[0].x, scene.width), (0.0, 75));
    }

    #[test]
    fn text_a_skin_parks_left_of_its_window_stays_cut() {
        let scene = lay_out("ticker", "[T]\nMeter=String\nText=12345\nX=-20\n");
        assert_eq!((scene.origin, scene.width), ((0.0, 0.0), 30));
    }

    #[test]
    fn string_align_also_works_vertically_and_places_the_solid_box() {
        let scene = lay_out("valign", "[T]\nMeter=String\nText=12\nX=100\nY=100\nW=40\nH=60\nStringAlign=RightCenter\nSolidColor=0,0,0\n[U]\nMeter=String\nText=12\nX=100\nY=100\nStringAlign=CenterBottom\n");
        assert!(matches!(scene.items[0], Item::Rect { x, y, w, h, .. } if (x, y, w, h) == (60.0, 70.0, 40.0, 60.0)));
        assert_eq!(text_at(&scene, 1), ("12", 80.0, 90.0));
        assert_eq!(text_at(&scene, 2), ("12", 90.0, 80.0));
        assert_eq!((scene.width, scene.height), (110, 130));
    }

    #[test]
    fn clip_string_wraps_then_ends_in_an_ellipsis() {
        let one = lay_out("clip1", "[T]\nMeter=String\nText=hello big world\nW=80\nClipString=1\n");
        assert_eq!(text_at(&one, 0).0, "hello b\u{2026}");
        let two = lay_out("clip2", "[T]\nMeter=String\nText=hello big world again\nW=90\nH=40\nClipString=1\n");
        assert_eq!(text_at(&two, 0).0, "hello big\nworld ag\u{2026}");
        let auto = lay_out("clip3", "[T]\nMeter=String\nText=hello big world\nClipStringW=90\nClipString=2\n");
        assert_eq!(text_at(&auto, 0).0, "hello big\nworld");
        let none = lay_out("clip0", "[T]\nMeter=String\nText=hello big world\nW=80\n");
        assert_eq!(text_at(&none, 0).0, "hello big world");
    }

    #[test]
    fn clip_string_drops_extra_lines_only_when_a_height_is_set() {
        let mut width = |t: &str| t.chars().count() as f32;
        assert_eq!(clip_text("a\nb\nc", 10.0, 1, usize::MAX, &mut width), "a\nb\nc");
        assert_eq!(clip_text("a\nb\nc", 10.0, 1, 1, &mut width), "a\u{2026}");
    }

    #[test]
    fn wrapped_lines_are_aligned_one_by_one() {
        let scene = lay_out("clipalign", "[T]\nMeter=String\nText=hello big up\nX=100\nClipStringW=90\nClipString=2\nStringAlign=Right\n");
        let (first, second) = (text_at(&scene, 0), text_at(&scene, 1));
        assert_eq!((first.0, second.0), ("hello big", "up"));
        assert_eq!(first.1 + 90.0, 100.0);
        assert_eq!(second.1 + 20.0, 100.0);
        assert!(second.2 > first.2);
    }

    #[test]
    fn skin_width_and_height_fix_the_window_size() {
        let mut scene = lay_out("fixed", "[Rainmeter]\nSkinWidth=(20*2)\n[T]\nMeter=String\nText=1234567\nStringAlign=Center\n");
        scene.grow_to_ink(&mut |_, _| Some([-5.0, 0.0, 200.0, 30.0]));
        assert_eq!((scene.origin, scene.width, scene.height), ((0.0, 0.0), 40, 30));
    }

    #[test]
    fn glyphs_outside_their_box_make_the_window_bigger() {
        let mut scene = lay_out("ink", "[T]\nMeter=String\nText=12\n");
        scene.grow_to_ink(&mut |_, _| Some([-2.5, 1.0, 24.2, 19.0]));
        assert_eq!((scene.origin, scene.width, scene.height), ((-3.0, 0.0), 28, 20));
        assert_eq!(text_at(&scene, 0), ("12", 3.0, 0.0));
    }

    #[test]
    fn long_clock_hands_make_room_for_the_whole_circle() {
        let scene = lay_out("hand", "[H]\nMeter=Roundline\nX=20\nY=20\nW=20\nH=20\nLineLength=40\nLineWidth=2\n");
        assert_eq!((scene.origin, scene.width, scene.height), ((-11.0, -11.0), 82, 82));
    }

    #[test]
    fn images_without_a_size_use_the_pictures_own() {
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        // A 4x2 24-bit bitmap.
        let mut bmp = b"BM".to_vec();
        for v in [78u32, 0, 54, 40, 4, 2, 1 | 24 << 16, 0, 24, 0, 0, 0, 0] {
            bmp.extend(v.to_le_bytes());
        }
        bmp.resize(78, 0x80);
        let pic = std::env::temp_dir().join(format!("lumen_pic_{}.bmp", std::process::id()));
        std::fs::write(&pic, bmp).unwrap();
        let p = pic.display();
        let scene = lay_out("image", &format!("[A]\nMeter=Image\nImageName={p}\n[B]\nMeter=Image\nImageName={p}\nX=0R\nH=10\n[C]\nMeter=Image\nImageName={p}\nX=0R\nW=40\nH=40\nPreserveAspectRatio=1\n"));
        let _ = std::fs::remove_file(&pic);
        let boxes: Vec<_> = scene.items.iter().map(|i| match i { Item::Image { x, y, w, h, .. } => (*x, *y, *w, *h), _ => panic!() }).collect();
        assert_eq!(boxes, [(0.0, 0.0, 4.0, 2.0), (4.0, 0.0, 20.0, 10.0), (24.0, 10.0, 40.0, 20.0)]);
        assert_eq!((scene.width, scene.height), (64, 40));
    }

    #[test]
    fn ellipse_and_line_shapes_draw_and_size_the_meter() {
        let dir = std::env::temp_dir().join(format!("lumen_shape_test_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("S")).unwrap();
        std::fs::write(
            dir.join("S").join("s.ini"),
            "[Dot]\nMeter=Shape\nX=10\nY=20\nShape=Ellipse 5,5,5 | Fill Color 255,0,0 | StrokeWidth 0\nShape2=Line 0,30,40,30 | Stroke Color 0,255,0 | StrokeWidth 2\n",
        )
        .unwrap();
        let skin = Skin::load(&dir, "S\\s.ini", &Overrides::default()).unwrap();
        assert!(skin.unsupported.is_empty());
        let scene = skin.layout(&SYSTEMTIME::default(), &mut |_, _| (0.0, 0.0));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(matches!(scene.items[0], Item::Ellipse { cx, cy, rx, ry, .. } if (cx, cy, rx, ry) == (15.0, 25.0, 5.0, 5.0)));
        assert!(matches!(scene.items[1], Item::Line { x1, y1, x2, y2, .. } if (x1, y1, x2, y2) == (10.0, 50.0, 50.0, 50.0)));
        assert_eq!(scene.width, 51);
    }

    #[test]
    fn bar_fills_by_relative_measure_value() {
        let dir = std::env::temp_dir().join(format!("lumen_bar_test_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("S")).unwrap();
        std::fs::write(
            dir.join("S").join("s.ini"),
            "[m]\nMeasure=Calc\nFormula=25\nMaxValue=100\n\
             [V]\nMeter=Bar\nMeasureName=m\nX=10\nY=10\nW=20\nH=80\nBarColor=255,0,0\n\
             [H]\nMeter=Bar\nMeasureName=m\nX=0\nY=100\nW=200\nH=10\nBarOrientation=Horizontal\nFlip=1\nSolidColor=0,0,0\n",
        )
        .unwrap();
        let skin = Skin::load(&dir, "S\\s.ini", &Overrides::default()).unwrap();
        assert!(skin.unsupported.is_empty(), "{:?}", skin.unsupported);
        let scene = skin.layout(&SYSTEMTIME::default(), &mut |_, _| (0.0, 0.0));
        let _ = std::fs::remove_dir_all(&dir);
        let rects: Vec<(f32, f32, f32, f32)> = scene.items.iter().filter_map(|i| if let Item::Rect { x, y, w, h, .. } = i { Some((*x, *y, *w, *h)) } else { None }).collect();
        // Vertical bar fills from the bottom; flipped horizontal bar fills from the right.
        assert_eq!(rects[0], (10.0, 70.0, 20.0, 20.0));
        assert_eq!(rects[1], (0.0, 100.0, 200.0, 10.0));
        assert_eq!(rects[2], (150.0, 100.0, 50.0, 10.0));
    }

    #[test]
    fn roundline_and_histogram_follow_measure_value() {
        let dir = std::env::temp_dir().join(format!("lumen_graph_test_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("S")).unwrap();
        std::fs::write(
            dir.join("S").join("s.ini"),
            "[m]
Measure=Calc
Formula=25
MaxValue=100
             [R]
Meter=Roundline
MeasureName=m
X=0
Y=0
W=100
H=100
LineLength=40
RotationAngle=6.2831853
             [G]
Meter=Histogram
MeasureName=m
X=10
Y=200
W=50
H=40
",
        )
        .unwrap();
        let skin = Skin::load(&dir, "S\\s.ini", &Overrides::default()).unwrap();
        assert!(skin.unsupported.is_empty(), "{:?}", skin.unsupported);
        let scene = skin.layout(&SYSTEMTIME::default(), &mut |_, _| (0.0, 0.0));
        let _ = std::fs::remove_dir_all(&dir);
        // A quarter of a full turn from angle 0 points straight down from the centre.
        let Item::Line { x1, y1, x2, y2, .. } = scene.items[0] else { panic!("no line") };
        assert!((x1 - 50.0).abs() < 0.01 && (y1 - 50.0).abs() < 0.01 && (x2 - 50.0).abs() < 0.01 && (y2 - 90.0).abs() < 0.01);
        // One sample so far: a 1px column at the right edge, a quarter of the height.
        assert!(matches!(scene.items[1], Item::Rect { x, y, w, h, .. } if (x, y, w, h) == (59.0, 230.0, 1.0, 10.0)));
    }

    #[test]
    fn numeric_measures_feed_text_and_formulas() {
        let dir = std::env::temp_dir().join(format!("lumen_measure_test_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("S")).unwrap();
        std::fs::write(
            dir.join("S").join("s.ini"),
            "[Variables]\nBase=4\n[mA]\nMeasure=Calc\nFormula=#Base#*2\n[mB]\nMeasure=Calc\nFormula=[mA]+0.5\nNumOfDecimals=1\n\
             [mLoop]\nMeasure=Calc\nFormula=[mLoop]+1\n[mCpu]\nMeasure=CPU\n[mMem]\nMeasure=PhysicalMemory\nPercentual=1\n\
             [mDisk]\nMeasure=FreeDiskSpace\nDrive=C:\nTotal=1\nAutoScale=1\nNumOfDecimals=0\n[mUp]\nMeasure=Uptime\nFormat=%3!i!h\n\
             [T]\nMeter=String\nMeasureName=mB\nMeasureName2=mMem\nMeasureName3=mDisk\nMeasureName4=mUp\nMeasureName5=mCpu\nText=%1|%2|%3|%4|%5\n",
        )
        .unwrap();
        let skin = Skin::load(&dir, "S\\s.ini", &Overrides::default()).unwrap();
        let unsupported = skin.unsupported.clone();
        let scene = skin.layout(&SYSTEMTIME::default(), &mut |_, _| (1.0, 1.0));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(unsupported.is_empty(), "{unsupported:?}");
        let Item::Text { text, .. } = &scene.items[0] else { panic!("no text") };
        let p: Vec<&str> = text.split('|').collect();
        assert_eq!(p[0], "8.5");
        assert!(p[1].parse::<u32>().is_ok_and(|v| v <= 100), "memory percent {}", p[1]);
        assert!(p[2].ends_with(" G"), "disk {}", p[2]);
        assert!(p[3].ends_with('h'), "uptime {}", p[3]);
        assert!(p[4].parse::<u32>().is_ok_and(|v| v <= 100), "cpu {}", p[4]);
        assert!(skin.needs_seconds);
    }
}

/// What a Script measure sees of the skin.
struct SkinHost<'a> {
    skin: &'a Skin,
    now: &'a SYSTEMTIME,
}

impl super::script::Host for SkinHost<'_> {
    fn variable(&self, name: &str) -> Option<String> {
        self.skin.vars.get(&name.trim().to_ascii_lowercase()).cloned()
    }
    fn replace(&self, text: &str) -> String {
        self.skin.expand(text)
    }
    fn number(&self, measure: &str) -> Option<f64> {
        self.skin.measures.contains_key(&measure.trim().to_ascii_lowercase()).then(|| {
            self.skin.reading(measure).map_or_else(|| self.skin.measure_value(measure, self.now, None).trim().parse().unwrap_or(0.0), |r| r.value)
        })
    }
    fn text(&self, measure: &str) -> Option<String> {
        self.skin.measures.contains_key(&measure.trim().to_ascii_lowercase()).then(|| self.skin.measure_value(measure, self.now, None))
    }
}
