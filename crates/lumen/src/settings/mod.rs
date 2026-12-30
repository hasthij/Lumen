//! Settings window: Windows 11 style (Mica, dark), created when opened and destroyed when
//! closed, so it costs nothing the rest of the time. Every change applies immediately;
//! sliders preview live while dragged and are saved when released.

mod canvas;
mod corners;
mod dock;
mod topbar;

use windows::core::{w, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CAPTION_COLOR};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::{Config, TaskbarLook, PLUGIN_DEFAULTS};
use crate::corners::detect::Corner;
use crate::launcher::editor::Editor;
use crate::launcher::item::Kind;
use crate::theme::{self, Theme};
use canvas::{rgba, white, Align, Canvas, Color, Font, Rect};
use corners::CornerSlider;
use dock::DockSlider;
use topbar::TopSlider;

// Layout and palette of the design lab (design-lab/settings-lab.html): icon rail, graphite,
// mono accent, sharp corners, flat rows.
const W: f32 = 1100.0;
const H: f32 = 780.0;
/// Width of the icon rail.
const SIDEBAR: f32 = 88.0;
/// From one rail button to the next.
const RAIL_STEP: f32 = 65.0;
const CONTENT_W: f32 = 920.0;
const CONTENT_X: f32 = SIDEBAR + (W - SIDEBAR - CONTENT_W) / 2.0;
/// Title and subtitle; pages with tabs add `TABS_H` below.
const HEADER_H: f32 = 108.0;
const TABS_H: f32 = 52.0;
const RADIUS: f32 = 4.0;
const CONTROL_RADIUS: f32 = RADIUS * 0.7;
/// Height of a one-line row; rows touch, separated by a hairline.
const CARD_H: f32 = 68.0;
const CARD_STEP: f32 = CARD_H;
const RIGHT: f32 = CONTENT_X + CONTENT_W - 4.0;
const SLIDER_W: f32 = 380.0;
const SLIDER_GAP: f32 = 14.0;
const VALUE_W: f32 = 56.0;
const TRACK_W: f32 = SLIDER_W - SLIDER_GAP - VALUE_W;

const BG: u32 = 0x0e0e10;
const NAV: u32 = 0x08080a;
const CARD: u32 = 0x19191c;
const HI: u32 = 0x242428;
const LINE: u32 = 0x2a2a2f;
const TX: u32 = 0xf2f2f3;
const MUT: u32 = 0xa3a3ab;
/// The mono accent, and what is written on top of it.
const ACCENT: u32 = TX;
const ON_ACCENT: u32 = 0x111113;

fn ink(hex: u32) -> Color {
    let [r, g, b] = theme::rgb(hex);
    rgba(r, g, b, 1.0)
}

/// A `0xRRGGBB` colour as GDI and DWM take it (`0x00BBGGRR`).
const fn colorref(hex: u32) -> u32 {
    (hex & 0x00_FF00) | (hex >> 16) | ((hex & 0xFF) << 16)
}

/// CSS `filter: brightness()`, for hovered controls.
fn brighten(c: Color, by: f32) -> Color {
    rgba((c.r * by).min(1.0), (c.g * by).min(1.0), (c.b * by).min(1.0), c.a)
}

/// Index of "Skin options" in the Skins page's tabs.
const SKIN_OPTIONS_TAB: usize = 1;
const TIMER_CARET: usize = 1;
const TIMER_STATUS: usize = 2;
const TIMER_ANIM: usize = 3;
const TIMER_NOTICE: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    General,
    Appearance,
    Skins,
    Launcher,
    Island,
    MacNotif,
    Taskbar,
    Dock,
    TopBar,
    HotCorners,
    About,
}

const PAGES: &[(Page, &str, char)] = &[
    (Page::General, "General", '\u{E80F}'),
    (Page::Appearance, "Appearance", '\u{E790}'),
    (Page::Skins, "Skins", '\u{E8B7}'),
    (Page::Launcher, "Launcher", '\u{E721}'),
    (Page::Island, "Island", '\u{E7F4}'),
    (Page::MacNotif, "Notifications", '\u{EA8F}'),
    (Page::Taskbar, "Window blur",'\u{E7C4}'),
    (Page::Dock, "Dock", '\u{E90E}'),
    (Page::TopBar, "Top bar", '\u{E700}'),
    (Page::HotCorners, "Hot corners", '\u{E7C9}'),
    (Page::About, "About", '\u{E946}'),
];

impl Page {
    /// The horizontal tabs under the page title; empty when the page is a single list.
    fn tabs(self) -> &'static [&'static str] {
        match self {
            Page::General => &["Modules", "Startup", "Troubleshooting"],
            Page::Appearance => &["Theme", "Backdrop"],
            Page::Skins => &["Library", "Skin options", "Behaviour"],
            Page::Launcher => &["General", "Look", "Web search", "Plugins"],
            Page::Island => &["General", "Clipboard", "Sound", "Tabs", "Look", "Glass", "Motion"],
            Page::MacNotif => &["General", "Position", "Cards", "Glass", "Test"],
            Page::Taskbar => &["General", "Looks"],
            Page::Dock => &["General", "Icons", "Windows", "Look"],
            Page::TopBar => &["General", "Look"],
            Page::HotCorners => &["Corners", "Behaviour"],
            Page::About => &[],
        }
    }
}

/// The four taskbar situations, in the order shown.
const SITUATIONS: &[(Sit, &str, &str)] = &[
    (Sit::Desktop, "On the desktop", "No window is maximized"),
    (Sit::Maximized, "Window maximized", "A window fills the screen"),
    (Sit::Start, "Start or Search open", "The Start menu or Search is showing"),
    (Sit::TaskView, "Task View open", "All windows and desktops are showing"),
];

const MODES: &[(&str, &str)] = &[("normal", "Off"), ("clear", "Transparent"), ("tinted", "Tinted"), ("blur", "Blur"), ("acrylic", "Acrylic")];
const SURFACES: &[(Sit, &str, &str)] = &[
    (Sit::StartMenu, "Start menu", "The menu itself"),
    (Sit::Search, "Search", "The search flyout"),
    (Sit::QuickSettings, "Quick Settings", "Wi-Fi, volume and media flyout"),
    (Sit::Notifications, "Notification center", "Notifications and calendar"),
];

/// Colour swatches offered in pickers: neutrals plus a spread of hues.
const SWATCHES: &[u32] = &[0xFFFFFF, 0xC8C8C8, 0x000000, 0x6EA8FF, 0xB18CFF, 0xFF8FB3, 0xFF6B6B, 0xFFBF5E, 0x6FD39A, 0x5ED4E0];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sit {
    Desktop,
    Maximized,
    Start,
    TaskView,
    StartMenu,
    Search,
    QuickSettings,
    Notifications,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Slider {
    Strength,
    TintHue,
    TintLight,
    ClockSize,
    ClockOpacity,
    LauncherScale,
    AnimSpeed,
    IslandScale,
    IslandAnimMs,
    IslandOpacity,
    IslandNudgeMs,
    IslandHistory,
    IslandCards,
    IslandBlur,
    IslandSat,
    IslandEdge,
    IslandRadius,
    IslandFontSize,
    IslandHue,
    ClockHue,
    ClockSat,
    MnMax,
    MnTimeout,
    MnWidth,
    MnGap,
    MnMargin,
    MnBlur,
    MnSat,
    MnTint,
    MnRadius,
    MnIcon,
    TbOpacity(Sit),
    TbHue(Sit),
    TbLight(Sit),
    TbFrost(Sit),
    Dock(DockSlider),
    Top(TopSlider),
    Corner(CornerSlider),
}

#[derive(Clone, PartialEq, Debug)]
enum Hit {
    Nav(Page),
    /// A tab of the current page.
    Tab(usize),
    Autostart,
    Module(&'static str),
    Fullscreen,
    LnGlass,
    /// Shortcut field: "launcher", "mic_mute", "mic_up" or "mic_down".
    Hotkey(&'static str),
    MaxMinus,
    MaxPlus,
    PluginEnabled(String),
    PluginGlobal(String),
    Keyword(String),
    ReloadSkin,
    OpenLog,
    CheckUpdate,
    OpenConfig,
    OpenSkins,
    ImportSkin,
    WebFallback,
    Animation(&'static str),
    IslandSide(&'static str),
    IslandAnim(&'static str),
    IslandBg(u32),
    IslandNudge,
    IslandPeek(&'static str),
    IslandPaste,
    IslandFeat(&'static str),
    IslandPreset(&'static str),
    IslandTint(&'static str),
    IslandFont(&'static str),
    IslandTabs(&'static str),
    IslandTabIcons,
    IslandCoverColors,
    IslandGrain,
    IslandSheen,
    MnCorner(&'static str),
    MnMonitor(&'static str),
    MnMode(&'static str),
    MnOrder(&'static str),
    MnFullscreen,
    MnFocus,
    MnIconBg,
    MnLetter,
    MnLive,
    MnBlockWin,
    MnTest,
    MnTestApp(u8),
    Engine(&'static str),
    Slider(Slider, Rect),
    Theme(&'static str),
    Backdrop(&'static str),
    ClockColor(Option<u32>),
    Hour(Option<bool>),
    MoveClock,
    SkinGrid,
    SkinWeb,
    PauseInFullscreen,
    ResetClock,
    Expand(String),
    SkinToggle(String),
    SelectSkin(String),
    RefreshSkins,
    TbMode(Sit, &'static str),
    TbColor(Sit, u32),
    /// Give every other window of the same kind this one's look.
    TbCopy(Sit),
    QuitTtb,
    RestoreTaskbar,
    RestartExplorer,
    DockSwitch(&'static str),
    /// Which setting and its new value.
    DockChoice(&'static str, &'static str),
    LaunchpadReset,
    TopBarSwitch(&'static str),
    /// Which setting and its new value.
    TopBarChoice(&'static str, &'static str),
    CornerAction(Corner),
    /// The corner and the key that must be held for it.
    CornerModifier(Corner, &'static str),
    CornerChooseFile(Corner),
    CornerPaste(Corner),
    CornerMonitors(&'static str),
    CornerHint,
}

/// What the app should do after a settings interaction.
pub enum Change {
    Config(Box<Config>),
    /// Apply without saving (a slider is being dragged).
    Preview(Box<Config>),
    Autostart(bool),
    ReloadSkin,
    /// Pause the global hotkeys while the user records a new one.
    RecordingHotkey(bool),
    /// Start or stop dragging one skin on the desktop; other skins are unaffected.
    MoveSkin(String, bool),
    QuitTranslucentTB,
    RestoreTaskbar,
    RestartExplorer,
    /// Post a sample notification.
    MacNotifTest,
    MacNotifAppTest(u8),
}

/// Live facts the app reports to the settings window.
#[derive(Default, Clone)]
pub struct Status {
    pub hotkey_ok: bool,
    /// Mic mute, volume up, volume down.
    pub mic_hotkey_ok: [bool; 3],
    pub launchpad_hotkey_ok: bool,
    /// How many skin windows are running.
    pub skins_running: usize,
    /// Per running skin: its path and a note about what Lumen can't draw yet (empty = all good).
    pub skin_notes: Vec<(String, String)>,
    pub memory_mb: f32,
    pub autostart: bool,
    pub apps: usize,
    pub taskbar: String,
    pub translucenttb: bool,
    /// The skins in move mode right now.
    pub moving_skins: Vec<String>,
    /// Where Rainmeter's skins live (the Skins folder the clock reads from).
    pub skins_dir: String,
}

pub struct Settings {
    hwnd: HWND,
    canvas: Canvas,
    page: Page,
    /// The open tab of each page, indexed by `Page`; kept while the window is open.
    tabs: [usize; PAGES.len()],
    cfg: Config,
    status: Status,
    regions: Vec<(Rect, Hit)>,
    hover: Option<Hit>,
    editing: Option<String>,
    editor: Editor,
    caret_on: bool,
    /// The shortcut field waiting for a key combination.
    recording: Option<&'static str>,
    dragging: Option<(Slider, Rect)>,
    scroll: f32,
    scroll_target: f32,
    content_h: f32,
    scale: f32,
    changes: Vec<Change>,
    pub closed: bool,
    theme: Theme,
    backdrop: bool,
    /// Toggle knob positions (0 = off, 1 = on), eased toward their target each frame.
    anim: std::collections::HashMap<String, f32>,
    tree: Vec<crate::rainmeter::Node>,
    expanded: std::collections::HashSet<String>,
    /// The skin whose options are shown below the library.
    selected: Option<String>,
    animating: bool,
    /// Short confirmation shown next to a button ("Reloaded"), cleared by a timer.
    notice: Option<String>,
    /// Page fade-in progress, 0 to 1.
    page_fade: f32,
}

impl Settings {
    pub fn open(cfg: &Config, status: Status) -> Result<Self> {
        let hwnd = unsafe { create_window()? };
        let backdrop = theme::apply_backdrop(hwnd, &cfg.appearance, false);
        let scale = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32 / 96.0;
        unsafe {
            // Size the client area to W x H at this DPI, centred on the work area.
            let style = WINDOW_STYLE(GetWindowLongW(hwnd, GWL_STYLE) as u32);
            let mut r = RECT { left: 0, top: 0, right: (W * scale) as i32, bottom: (H * scale) as i32 };
            let _ = AdjustWindowRectExForDpi(&mut r, style, false, WINDOW_EX_STYLE(0), (scale * 96.0) as u32);
            let (ww, wh) = (r.right - r.left, r.bottom - r.top);
            let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY);
            let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(mon, &mut info);
            let wa = info.rcWork;
            let _ = SetWindowPos(hwnd, None, wa.left + (wa.right - wa.left - ww) / 2, wa.top + (wa.bottom - wa.top - wh) / 2, ww, wh, SWP_NOZORDER);
            let icon = crate::icon::create();
            SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_SMALL as usize), LPARAM(icon.0 as isize));
            SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_BIG as usize), LPARAM(icon.0 as isize));
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            SetTimer(hwnd, TIMER_STATUS, 2000, None);
        }
        let mut me = Self::new(hwnd, cfg, status, scale, backdrop);
        me.refresh_library();
        Ok(me)
    }

    fn new(hwnd: HWND, cfg: &Config, status: Status, scale: f32, backdrop: bool) -> Self {
        Self {
            hwnd,
            canvas: Canvas::new().expect("Direct2D is part of Windows"),
            page: Page::General,
            tabs: [0; PAGES.len()],
            cfg: cfg.clone(),
            status,
            regions: Vec::new(),
            hover: None,
            editing: None,
            editor: Editor::default(),
            caret_on: true,
            recording: None,
            dragging: None,
            scroll: 0.0,
            scroll_target: 0.0,
            content_h: 0.0,
            scale,
            changes: Vec::new(),
            closed: false,
            theme: theme::resolve(&cfg.appearance),
            backdrop,
            anim: std::collections::HashMap::new(),
            tree: Vec::new(),
            expanded: std::collections::HashSet::new(),
            selected: None,
            animating: false,
            notice: None,
            page_fade: 1.0,
        }
    }

    /// Asks for a `.rmskin` package and unpacks it into the Skins folder.
    fn import_skin(&mut self) {
        let Some(pkg) = (unsafe { pick_file(self.hwnd, w!("Import skin"), w!("Rainmeter skin package"), w!("*.rmskin")) }) else { return };
        let root = if self.status.skins_dir.is_empty() {
            crate::rainmeter::Install::locate().skins.unwrap_or_default()
        } else {
            std::path::PathBuf::from(&self.status.skins_dir)
        };
        self.notice = Some(match crate::rainmeter::package::install(std::path::Path::new(&pkg), &root) {
            Ok(i) if i.has_plugins => format!("Imported {} (its plugins can't run in Lumen)", i.name),
            Ok(i) => format!("Imported {}", i.name),
            Err(e) => format!("Import failed: {e}"),
        });
        self.refresh_library();
        unsafe {
            SetTimer(self.hwnd, TIMER_NOTICE, 4000, None);
        }
    }

    /// Re-reads the Skins folder. Folders holding a running skin start expanded.
    fn refresh_library(&mut self) {
        let dir = std::path::PathBuf::from(&self.status.skins_dir);
        self.tree = if self.status.skins_dir.is_empty() { Vec::new() } else { crate::rainmeter::scan(&dir) };
        for sk in self.cfg.skins.iter().filter(|k| k.enabled) {
            let mut path = String::new();
            let parts: Vec<&str> = sk.skin.split('\\').collect();
            for part in &parts[..parts.len().saturating_sub(1)] {
                if !path.is_empty() {
                    path.push('\\');
                }
                path.push_str(part);
                self.expanded.insert(path.clone());
            }
        }
        if self.selected.as_ref().map_or(true, |r| !self.cfg.skin(r).is_some_and(|k| k.enabled)) {
            let last = self.cfg.skins.iter().find(|k| k.enabled && k.skin.eq_ignore_ascii_case(&self.cfg.last_skin));
            self.selected = last.or_else(|| self.cfg.skins.iter().find(|k| k.enabled)).map(|k| k.skin.clone());
        }
    }

    /// Settings of the selected skin (defaults when none is selected).
    fn sel(&self) -> crate::config::ClockConfig {
        self.selected.as_deref().and_then(|r| self.cfg.skin(r)).cloned().unwrap_or_default()
    }

    fn is_moving(&self, rel: &str) -> bool {
        self.status.moving_skins.iter().any(|m| m.eq_ignore_ascii_case(rel))
    }

    fn sel_mut(&mut self) -> Option<&mut crate::config::ClockConfig> {
        let r = self.selected.clone()?;
        self.cfg.skin_mut(&r)
    }

    /// Goes to a page, at the tab it was last on.
    pub fn show_page(&mut self, page: Page) {
        self.show(page, self.tabs[page as usize]);
    }

    pub fn focus(&self) {
        unsafe {
            if IsIconic(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    pub fn set_status(&mut self, status: Status) {
        self.status = status;
        self.redraw();
    }

    /// The app changed the configuration (tray menu, clock dragged).
    pub fn sync(&mut self, cfg: &Config) {
        if self.dragging.is_none() && self.editing.is_none() {
            self.cfg = cfg.clone();
            self.redraw();
        }
    }

    pub fn take_changes(&mut self) -> Vec<Change> {
        std::mem::take(&mut self.changes)
    }

    fn redraw(&self) {
        unsafe {
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }

    fn appearance_changed(&mut self) {
        self.theme = theme::resolve(&self.cfg.appearance);
        self.backdrop = theme::apply_backdrop(self.hwnd, &self.cfg.appearance, false);
    }

    fn commit_config(&mut self) {
        self.appearance_changed();
        self.changes.push(Change::Config(Box::new(self.cfg.clone())));
        self.redraw();
    }

    fn preview_config(&mut self) {
        self.appearance_changed();
        self.changes.push(Change::Preview(Box::new(self.cfg.clone())));
        self.redraw();
    }

    fn look_mut(&mut self, s: Sit) -> &mut TaskbarLook {
        match s {
            Sit::Desktop => &mut self.cfg.taskbar.desktop,
            Sit::Maximized => &mut self.cfg.taskbar.maximized,
            Sit::Start => &mut self.cfg.taskbar.start,
            Sit::TaskView => &mut self.cfg.taskbar.task_view,
            Sit::StartMenu => &mut self.cfg.taskbar.start_menu,
            Sit::Search => &mut self.cfg.taskbar.search,
            Sit::QuickSettings => &mut self.cfg.taskbar.quick_settings,
            Sit::Notifications => &mut self.cfg.taskbar.notifications,
        }
    }

    fn look(&self, s: Sit) -> &TaskbarLook {
        match s {
            Sit::Desktop => &self.cfg.taskbar.desktop,
            Sit::Maximized => &self.cfg.taskbar.maximized,
            Sit::Start => &self.cfg.taskbar.start,
            Sit::TaskView => &self.cfg.taskbar.task_view,
            Sit::StartMenu => &self.cfg.taskbar.start_menu,
            Sit::Search => &self.cfg.taskbar.search,
            Sit::QuickSettings => &self.cfg.taskbar.quick_settings,
            Sit::Notifications => &self.cfg.taskbar.notifications,
        }
    }

    // ---- slider values -------------------------------------------------------------

    /// Current value of a slider, 0-1 along its track.
    fn slider_value(&self, s: Slider) -> f32 {
        let hsv_of = |hex: &str, dflt: [f32; 3]| theme::to_hsv(theme::parse_hex(hex).unwrap_or(dflt));
        match s {
            Slider::Strength => self.cfg.appearance.strength,
            Slider::TintHue => hsv_of(&self.cfg.appearance.tint, [0.12; 3]).0 / 360.0,
            Slider::TintLight => hsv_of(&self.cfg.appearance.tint, [0.12; 3]).2 / 0.4,
            Slider::ClockSize => (self.sel().size - 0.5) / 2.0,
            Slider::ClockOpacity => (self.sel().opacity - 0.1) / 0.9,
            Slider::LauncherScale => (self.cfg.launcher.scale - 0.7) / 1.3,
            Slider::AnimSpeed => self.cfg.launcher.animation_ms as f32 / 400.0,
            Slider::IslandScale => (self.cfg.island.scale - 0.7) / 1.3,
            Slider::IslandAnimMs => self.cfg.island.animation_ms as f32 / 400.0,
            Slider::IslandOpacity => self.cfg.island.opacity,
            Slider::IslandBlur => self.cfg.island.blur as f32 / 60.0,
            Slider::IslandSat => (self.cfg.island.saturation as f32 - 50.0) / 200.0,
            Slider::IslandEdge => self.cfg.island.edge / 0.6,
            Slider::IslandRadius => (self.cfg.island.radius - 12.0) / 28.0,
            Slider::IslandFontSize => (self.cfg.island.font_size - 11.0) / 5.0,
            Slider::IslandHue => self.cfg.island.accent_hue / 360.0,
            Slider::IslandNudgeMs => (self.cfg.island.nudge_ms as f32 - 300.0) / 2700.0,
            Slider::IslandHistory => (self.cfg.island.history_days as f32 - 1.0) / 29.0,
            Slider::IslandCards => (self.cfg.island.clip_cards as f32 - 2.0) / 6.0,
            Slider::ClockHue => hsv_of(&self.sel().color, [1.0; 3]).0 / 360.0,
            Slider::ClockSat => hsv_of(&self.sel().color, [1.0; 3]).1,
            Slider::MnMax => (self.cfg.macnotif.max_shown as f32 - 1.0) / 7.0,
            Slider::MnTimeout => self.cfg.macnotif.timeout_s as f32 / 15.0,
            Slider::MnWidth => (self.cfg.macnotif.width as f32 - 300.0) / 140.0,
            Slider::MnGap => (self.cfg.macnotif.gap as f32 - 4.0) / 20.0,
            Slider::MnMargin => (self.cfg.macnotif.margin as f32 - 8.0) / 40.0,
            Slider::MnBlur => self.cfg.macnotif.blur as f32 / 60.0,
            Slider::MnSat => (self.cfg.macnotif.saturation as f32 - 50.0) / 200.0,
            Slider::MnTint => (self.cfg.macnotif.tint as f32 - 20.0) / 75.0,
            Slider::MnRadius => (self.cfg.macnotif.radius as f32 - 8.0) / 22.0,
            Slider::MnIcon => (self.cfg.macnotif.icon_size as f32 - 36.0) / 20.0,
            Slider::TbOpacity(s) => self.look(s).opacity,
            Slider::TbFrost(s) => self.look(s).frost,
            Slider::TbHue(s) => hsv_of(&self.look(s).color, [0.0; 3]).0 / 360.0,
            Slider::TbLight(s) => hsv_of(&self.look(s).color, [0.0; 3]).2,
            Slider::Dock(s) => s.position(&self.cfg.dock),
            Slider::Top(s) => s.position(&self.cfg.topbar),
            Slider::Corner(s) => s.position(&self.cfg.hotcorners),
        }
        .clamp(0.0, 1.0)
    }

    fn set_slider(&mut self, s: Slider, t: f32) {
        let t = t.clamp(0.0, 1.0);
        let hsv_of = |hex: &str, dflt: [f32; 3]| theme::to_hsv(theme::parse_hex(hex).unwrap_or(dflt));
        match s {
            Slider::Strength => self.cfg.appearance.strength = (t * 100.0).round() / 100.0,
            Slider::TintHue | Slider::TintLight => {
                let (h, _, v) = hsv_of(&self.cfg.appearance.tint, [0.12; 3]);
                let (h, v) = if s == Slider::TintHue { (t * 360.0, v.max(0.08)) } else { (h, t * 0.4) };
                self.cfg.appearance.tint = theme::to_hex(theme::hsv(h, 0.6, v));
                self.cfg.appearance.theme = "custom".into();
            }
            Slider::ClockSize => {
                if let Some(c) = self.sel_mut() {
                    c.size = ((0.5 + t * 2.0) * 20.0).round() / 20.0;
                }
            }
            Slider::ClockOpacity => {
                if let Some(c) = self.sel_mut() {
                    c.opacity = ((0.1 + t * 0.9) * 100.0).round() / 100.0;
                }
            }
            Slider::LauncherScale => self.cfg.launcher.scale = ((0.7 + t * 1.3) * 20.0).round() / 20.0,
            Slider::AnimSpeed => self.cfg.launcher.animation_ms = ((t * 400.0 / 10.0).round() * 10.0) as u32,
            Slider::IslandScale => self.cfg.island.scale = ((0.7 + t * 1.3) * 20.0).round() / 20.0,
            Slider::IslandAnimMs => self.cfg.island.animation_ms = ((t * 40.0).round() * 10.0) as u32,
            Slider::IslandOpacity | Slider::IslandBlur | Slider::IslandSat | Slider::IslandEdge | Slider::IslandRadius | Slider::IslandFontSize | Slider::IslandHue => {
                let c = &mut self.cfg.island;
                match s {
                    Slider::IslandOpacity => c.opacity = (t * 100.0).round() / 100.0,
                    Slider::IslandBlur => c.blur = (t * 60.0).round() as u32,
                    Slider::IslandSat => c.saturation = ((50.0 + t * 200.0) / 5.0).round() as u32 * 5,
                    Slider::IslandEdge => c.edge = (t * 0.6 * 100.0).round() / 100.0,
                    Slider::IslandRadius => c.radius = (12.0 + t * 28.0).round(),
                    Slider::IslandFontSize => c.font_size = ((11.0 + t * 5.0) * 2.0).round() / 2.0,
                    _ => c.accent_hue = (t * 360.0).round(),
                }
                c.theme = "custom".into();
            }
            Slider::IslandNudgeMs => self.cfg.island.nudge_ms = (((300.0 + t * 2700.0) / 100.0).round() * 100.0) as u32,
            Slider::IslandHistory => self.cfg.island.history_days = (1.0 + t * 29.0).round() as u32,
            Slider::IslandCards => self.cfg.island.clip_cards = (2.0 + t * 6.0).round() as u32,
            Slider::ClockHue | Slider::ClockSat => {
                let (h, sat, _) = hsv_of(&self.sel().color, [1.0; 3]);
                let (h, sat) = if s == Slider::ClockHue { (t * 360.0, sat.max(0.35)) } else { (h, t) };
                if let Some(c) = self.sel_mut() {
                    c.color = theme::to_hex(theme::hsv(h, sat, 1.0));
                }
            }
            Slider::MnMax => self.cfg.macnotif.max_shown = (1.0 + t * 7.0).round() as u32,
            Slider::MnTimeout => self.cfg.macnotif.timeout_s = (t * 15.0).round() as u32,
            Slider::MnWidth => self.cfg.macnotif.width = (((300.0 + t * 140.0) / 10.0).round() * 10.0) as u32,
            Slider::MnGap => self.cfg.macnotif.gap = (4.0 + t * 20.0).round() as u32,
            Slider::MnMargin => self.cfg.macnotif.margin = (8.0 + t * 40.0).round() as u32,
            Slider::MnBlur => self.cfg.macnotif.blur = (t * 60.0).round() as u32,
            Slider::MnSat => self.cfg.macnotif.saturation = (50.0 + t * 200.0).round() as u32,
            Slider::MnTint => self.cfg.macnotif.tint = (20.0 + t * 75.0).round() as u32,
            Slider::MnRadius => self.cfg.macnotif.radius = (8.0 + t * 22.0).round() as u32,
            Slider::MnIcon => self.cfg.macnotif.icon_size = (36.0 + t * 20.0).round() as u32,
            Slider::TbOpacity(sit) => self.look_mut(sit).opacity = (t * 100.0).round() / 100.0,
            Slider::TbFrost(sit) => self.look_mut(sit).frost = (t * 100.0).round() / 100.0,
            Slider::TbHue(sit) | Slider::TbLight(sit) => {
                let (h, _, v) = hsv_of(&self.look(sit).color, [0.0; 3]);
                let (h, v) = if matches!(s, Slider::TbHue(_)) { (t * 360.0, v.max(0.2)) } else { (h, t) };
                self.look_mut(sit).color = theme::to_hex(theme::hsv(h, 0.65, v));
            }
            Slider::Dock(s) => s.set(&mut self.cfg.dock, t),
            Slider::Top(s) => s.set(&mut self.cfg.topbar, t),
            Slider::Corner(s) => s.set(&mut self.cfg.hotcorners, t),
        }
    }

    fn slider_label(&self, s: Slider) -> String {
        match s {
            Slider::Strength => format!("{}%", (self.cfg.appearance.strength * 100.0).round()),
            Slider::ClockSize => format!("{}%", (self.sel().size * 100.0).round()),
            Slider::ClockOpacity => format!("{}%", (self.sel().opacity * 100.0).round()),
            Slider::LauncherScale => format!("{}%", (self.cfg.launcher.scale * 100.0).round()),
            Slider::AnimSpeed => format!("{} ms", self.cfg.launcher.animation_ms),
            Slider::IslandScale => format!("{}%", (self.cfg.island.scale * 100.0).round()),
            Slider::IslandAnimMs => format!("{} ms", self.cfg.island.animation_ms),
            Slider::IslandOpacity => format!("{}%", (self.cfg.island.opacity * 100.0).round()),
            Slider::IslandNudgeMs => format!("{} ms", self.cfg.island.nudge_ms),
            Slider::IslandHistory => format!("{} d", self.cfg.island.history_days),
            Slider::IslandCards => self.cfg.island.clip_cards.to_string(),
            Slider::IslandBlur => format!("{} px", self.cfg.island.blur),
            Slider::IslandSat => format!("{}%", self.cfg.island.saturation),
            Slider::IslandEdge => format!("{}%", (self.cfg.island.edge / 0.6 * 100.0).round()),
            Slider::IslandRadius => format!("{} px", self.cfg.island.radius),
            Slider::IslandFontSize => format!("{} pt", self.cfg.island.font_size),
            Slider::IslandHue => "Hue".into(),
            Slider::MnMax => format!("{}", self.cfg.macnotif.max_shown),
            Slider::MnTimeout if self.cfg.macnotif.timeout_s == 0 => "Sticky".into(),
            Slider::MnTimeout => format!("{} s", self.cfg.macnotif.timeout_s),
            Slider::MnWidth => format!("{} px", self.cfg.macnotif.width),
            Slider::MnGap => format!("{} px", self.cfg.macnotif.gap),
            Slider::MnMargin => format!("{} px", self.cfg.macnotif.margin),
            Slider::MnBlur => if self.cfg.macnotif.blur == 0 { "Off".to_string() } else { format!("{} px", self.cfg.macnotif.blur) },
            Slider::MnSat => format!("{}%", self.cfg.macnotif.saturation),
            Slider::MnTint => format!("{}%", self.cfg.macnotif.tint),
            Slider::MnRadius => format!("{} px", self.cfg.macnotif.radius),
            Slider::MnIcon => format!("{} px", self.cfg.macnotif.icon_size),
            Slider::TbOpacity(sit) => format!("{}%", (self.look(sit).opacity * 100.0).round()),
            Slider::TbFrost(sit) => format!("{}%", (self.look(sit).frost * 100.0).round()),
            Slider::TintHue | Slider::ClockHue | Slider::TbHue(_) => "Hue".into(),
            Slider::TintLight | Slider::TbLight(_) => "Brightness".into(),
            Slider::ClockSat => "Saturation".into(),
            Slider::Dock(s) => s.label(&self.cfg.dock),
            Slider::Top(s) => s.label(&self.cfg.topbar),
            Slider::Corner(s) => s.label(&self.cfg.hotcorners),
        }
    }

    fn drag_to(&mut self, x: f32) {
        let Some((s, r)) = self.dragging else { return };
        self.set_slider(s, (x - r.x) / r.w);
        self.preview_config();
    }

    // ---- input ---------------------------------------------------------------------

    /// Opens a page at one of its tabs, scrolled to the top.
    fn show(&mut self, page: Page, tab: usize) {
        if self.page != page || self.tab() != tab {
            self.page_fade = 0.0;
        }
        self.page = page;
        self.tabs[page as usize] = tab;
        self.scroll = 0.0;
        self.scroll_target = 0.0;
    }

    fn tab(&self) -> usize {
        self.tabs[self.page as usize]
    }

    /// Where the scrolling content starts.
    fn header_h(&self) -> f32 {
        if self.page.tabs().is_empty() { HEADER_H } else { HEADER_H + TABS_H }
    }

    fn click(&mut self, hit: Hit, x: f32) {
        if self.editing.is_some() && !matches!(&hit, Hit::Keyword(_)) {
            self.finish_edit(true);
        }
        if self.recording.is_some_and(|id| hit != Hit::Hotkey(id)) {
            self.stop_recording();
        }
        match hit {
            Hit::Nav(p) => self.show(p, self.tabs[p as usize]),
            Hit::Tab(i) => self.show(self.page, i),
            Hit::Slider(s, r) => {
                self.dragging = Some((s, r));
                unsafe {
                    SetCapture(self.hwnd);
                }
                self.drag_to(x);
            }
            Hit::Autostart => self.changes.push(Change::Autostart(!self.status.autostart)),
            Hit::Module(m) => {
                match m {
                    "clock" => self.cfg.modules.clock = !self.cfg.modules.clock,
                    "launcher" => self.cfg.modules.launcher = !self.cfg.modules.launcher,
                    "taskbar" => self.cfg.modules.taskbar = !self.cfg.modules.taskbar,
                    "island" => self.cfg.modules.island = !self.cfg.modules.island,
                    "macnotif" => self.cfg.modules.macnotif = !self.cfg.modules.macnotif,
                    "dock" => self.cfg.modules.dock = !self.cfg.modules.dock,
                    "topbar" => self.cfg.modules.topbar = !self.cfg.modules.topbar,
                    "hotcorners" => self.cfg.modules.hotcorners = !self.cfg.modules.hotcorners,
                    _ => {}
                }
                self.commit_config();
            }
            Hit::CornerAction(corner) => self.corner_pick_action(corner),
            Hit::CornerModifier(corner, keys) => {
                let c = self.cfg.hotcorners.corner_mut(corner);
                c.modifiers = corners::toggle_modifier(&c.modifiers, keys);
                self.commit_config();
            }
            Hit::CornerChooseFile(corner) => self.corner_choose_file(corner),
            Hit::CornerPaste(corner) => self.corner_paste(corner),
            Hit::CornerMonitors(screens) => {
                self.cfg.hotcorners.monitors = screens.into();
                self.commit_config();
            }
            Hit::CornerHint => {
                self.cfg.hotcorners.show_hint = !self.cfg.hotcorners.show_hint;
                self.commit_config();
            }
            Hit::DockSwitch(id) => {
                dock::toggle(&mut self.cfg.dock, id);
                self.commit_config();
            }
            Hit::LaunchpadReset => self.reset_launchpad(),
            Hit::DockChoice(id, value) => {
                dock::choose(&mut self.cfg.dock, id, value);
                self.commit_config();
            }
            Hit::TopBarSwitch(id) => {
                topbar::toggle(&mut self.cfg.topbar, id);
                self.commit_config();
            }
            Hit::TopBarChoice(id, value) => {
                topbar::choose(&mut self.cfg.topbar, id, value);
                self.commit_config();
            }
            Hit::MnCorner(c) => {
                self.cfg.macnotif.corner = c.into();
                self.commit_config();
            }
            Hit::MnMonitor(m) => {
                self.cfg.macnotif.monitor = m.into();
                self.commit_config();
            }
            Hit::MnMode(m) => {
                self.cfg.macnotif.mode = m.into();
                self.commit_config();
            }
            Hit::MnOrder(o) => {
                self.cfg.macnotif.order = o.into();
                self.commit_config();
            }
            Hit::MnFullscreen => {
                self.cfg.macnotif.over_fullscreen = !self.cfg.macnotif.over_fullscreen;
                self.commit_config();
            }
            Hit::MnLive => {
                self.cfg.macnotif.live_blur = !self.cfg.macnotif.live_blur;
                self.commit_config();
            }
            Hit::MnIconBg => {
                self.cfg.macnotif.icon_bg = !self.cfg.macnotif.icon_bg;
                self.commit_config();
            }
            Hit::MnLetter => {
                self.cfg.macnotif.letter_icon = !self.cfg.macnotif.letter_icon;
                self.commit_config();
            }
            Hit::MnFocus => {
                self.cfg.macnotif.respect_focus = !self.cfg.macnotif.respect_focus;
                self.commit_config();
            }
            Hit::MnBlockWin => {
                self.cfg.macnotif.block_windows = !self.cfg.macnotif.block_windows;
                self.commit_config();
            }
            Hit::MnTest => self.changes.push(Change::MacNotifTest),
            Hit::MnTestApp(k) => self.changes.push(Change::MacNotifAppTest(k)),
            Hit::IslandSide(id) => {
                self.cfg.island.side = id.into();
                self.commit_config();
            }
            Hit::IslandAnim(id) => {
                self.cfg.island.animation = id.into();
                self.commit_config();
            }
            Hit::IslandBg(c) => {
                self.cfg.island.bg = theme::to_hex(theme::rgb(c));
                self.commit_config();
            }
            Hit::IslandPaste => {
                self.cfg.island.paste_on_click = !self.cfg.island.paste_on_click;
                self.commit_config();
            }
            Hit::IslandNudge => {
                self.cfg.island.copy_nudge = !self.cfg.island.copy_nudge;
                self.commit_config();
            }
            Hit::IslandPeek(v) => {
                self.cfg.island.peek = v.into();
                self.commit_config();
            }
            Hit::IslandFeat(f) => {
                let c = &mut self.cfg.island;
                let b = match f {
                    "tools" => &mut c.clip_tools,
                    "images" => &mut c.clip_images,
                    "media" => &mut c.media_controls,
                    "mic" => &mut c.mic_controls,
                    "launch" => &mut c.tab_launch,
                    "system" => &mut c.tab_system,
                    _ => &mut c.tab_shelf,
                };
                *b = !*b;
                self.commit_config();
            }
            Hit::IslandPreset(p) => {
                if p == "custom" {
                    self.cfg.island.theme = "custom".into(); // keep the current knobs
                } else {
                    self.cfg.island.apply_preset(p);
                }
                self.commit_config();
            }
            Hit::IslandTint(_) | Hit::IslandFont(_) | Hit::IslandTabs(_) | Hit::IslandGrain | Hit::IslandSheen => {
                let c = &mut self.cfg.island;
                match hit {
                    Hit::IslandTint(v) => c.tint = v.into(),
                    Hit::IslandFont(v) => c.font = v.into(),
                    Hit::IslandTabs(v) => c.tab_style = v.into(),
                    Hit::IslandGrain => c.grain = !c.grain,
                    _ => c.sheen = !c.sheen,
                }
                c.theme = "custom".into();
                self.commit_config();
            }
            Hit::IslandTabIcons => {
                self.cfg.island.tab_icons = !self.cfg.island.tab_icons;
                self.commit_config();
            }
            Hit::IslandCoverColors => {
                self.cfg.island.cover_colors = !self.cfg.island.cover_colors;
                self.commit_config();
            }
            Hit::Animation(id) => {
                self.cfg.launcher.animation = id.into();
                self.commit_config();
            }
            Hit::WebFallback => {
                self.cfg.launcher.web_fallback = !self.cfg.launcher.web_fallback;
                self.commit_config();
            }
            Hit::Engine(id) => {
                self.cfg.launcher.search_engine = id.into();
                self.commit_config();
            }
            Hit::LnGlass => {
                self.cfg.launcher.glass = !self.cfg.launcher.glass;
                self.commit_config();
            }
            Hit::Fullscreen => {
                self.cfg.launcher.ignore_in_fullscreen = !self.cfg.launcher.ignore_in_fullscreen;
                self.commit_config();
            }
            Hit::Hotkey(id) => {
                if self.recording == Some(id) {
                    self.stop_recording();
                } else {
                    self.recording = Some(id);
                    self.changes.push(Change::RecordingHotkey(true));
                }
            }
            Hit::MaxMinus | Hit::MaxPlus => {
                let n = self.cfg.launcher.max_results as i32 + if hit == Hit::MaxPlus { 1 } else { -1 };
                self.cfg.launcher.max_results = n.clamp(1, 12) as usize;
                self.commit_config();
            }
            Hit::PluginEnabled(id) => {
                if let Some(p) = self.cfg.launcher.plugins.get_mut(&id) {
                    p.enabled = !p.enabled;
                }
                self.commit_config();
            }
            Hit::PluginGlobal(id) => {
                if let Some(p) = self.cfg.launcher.plugins.get_mut(&id) {
                    p.global = !p.global;
                }
                self.commit_config();
            }
            Hit::Keyword(id) => {
                if self.editing.as_deref() != Some(id.as_str()) {
                    self.finish_edit(true);
                    let current = self.cfg.launcher.plugins.get(&id).map(|p| p.keyword.clone()).unwrap_or_default();
                    self.editor.set(&current);
                    self.editor.select_all();
                    self.editing = Some(id);
                    self.caret_on = true;
                    unsafe {
                        SetTimer(self.hwnd, TIMER_CARET, GetCaretBlinkTime().clamp(300, 1200), None);
                    }
                }
            }
            Hit::Theme(id) => {
                let was_black = self.cfg.appearance.theme == "black";
                self.cfg.appearance.theme = id.into();
                if id == "black" {
                    // OLED black: solid black with no backdrop showing through.
                    self.cfg.appearance.strength = 1.0;
                    self.cfg.appearance.backdrop = "solid".into();
                } else if was_black {
                    let d = crate::config::Appearance::default();
                    self.cfg.appearance.strength = d.strength;
                    self.cfg.appearance.backdrop = d.backdrop;
                }
                self.commit_config();
            }
            Hit::Backdrop(id) => {
                self.cfg.appearance.backdrop = id.into();
                self.commit_config();
            }
            Hit::ClockColor(c) => {
                if let Some(k) = self.sel_mut() {
                    k.color = c.map(|c| theme::to_hex(theme::rgb(c))).unwrap_or_default();
                }
                self.commit_config();
            }
            Hit::Hour(h) => {
                if let Some(k) = self.sel_mut() {
                    k.hour24 = h;
                }
                self.commit_config();
            }
            Hit::MoveClock => {
                let rel = self.selected.clone().unwrap_or_default();
                if !rel.is_empty() {
                    let moving_this = self.is_moving(&rel);
                    if moving_this {
                        self.status.moving_skins.retain(|m| !m.eq_ignore_ascii_case(&rel));
                    } else {
                        self.status.moving_skins.push(rel.clone());
                    }
                    self.changes.push(Change::MoveSkin(rel, !moving_this));
                }
            }
            Hit::SkinGrid => {
                self.cfg.skin_grid = !self.cfg.skin_grid;
                self.commit_config();
            }
            Hit::SkinWeb => {
                self.cfg.skin_web = !self.cfg.skin_web;
                self.commit_config();
            }
            Hit::PauseInFullscreen => {
                self.cfg.pause_in_fullscreen = !self.cfg.pause_in_fullscreen;
                self.commit_config();
            }
            Hit::ResetClock => {
                if let Some(k) = self.sel_mut() {
                    k.x = None;
                    k.y = None;
                    k.size = 1.0;
                    k.opacity = 1.0;
                    k.color.clear();
                    k.hour24 = None;
                }
                self.commit_config();
            }
            Hit::Expand(path) => {
                if !self.expanded.remove(&path) {
                    self.expanded.insert(path);
                }
            }
            Hit::SelectSkin(rel) => {
                if self.cfg.skin(&rel).is_some_and(|k| k.enabled) {
                    self.cfg.last_skin = rel.clone();
                    self.selected = Some(rel);
                    self.commit_config();
                }
            }
            Hit::SkinToggle(rel) => {
                let on = !self.cfg.skin(&rel).is_some_and(|k| k.enabled);
                self.cfg.set_skin_enabled(&rel, on);
                if on {
                    self.cfg.last_skin = rel.clone();
                    self.selected = Some(rel);
                } else if self.selected.as_deref().is_some_and(|r| r.eq_ignore_ascii_case(&rel)) {
                    self.selected = self.cfg.skins.iter().find(|k| k.enabled).map(|k| k.skin.clone());
                }
                self.commit_config();
            }
            Hit::RefreshSkins => self.refresh_library(),
            Hit::TbMode(sit, mode) => {
                self.look_mut(sit).mode = mode.into();
                self.commit_config();
            }
            Hit::TbColor(sit, c) => {
                self.look_mut(sit).color = theme::to_hex(theme::rgb(c));
                self.commit_config();
            }
            Hit::TbCopy(sit) => {
                let look = self.look(sit).clone();
                let flyout = SURFACES.iter().any(|s| s.0 == sit);
                for other in if flyout { SURFACES } else { SITUATIONS } {
                    *self.look_mut(other.0) = look.clone();
                }
                self.commit_config();
            }
            Hit::QuitTtb => self.changes.push(Change::QuitTranslucentTB),
            Hit::RestoreTaskbar => {
                self.cfg.modules.taskbar = false;
                self.changes.push(Change::RestoreTaskbar);
            }
            Hit::RestartExplorer => {
                self.cfg.modules.taskbar = false;
                self.changes.push(Change::RestartExplorer);
            }
            Hit::ReloadSkin => {
                self.changes.push(Change::ReloadSkin);
                self.notice = Some("Reloaded".into());
                unsafe {
                    SetTimer(self.hwnd, TIMER_NOTICE, 2500, None);
                }
            }
            Hit::CheckUpdate => crate::app::check_updates(true),
            Hit::OpenLog => open(&crate::log::dir().display().to_string()),
            Hit::OpenConfig => open(&crate::config::path().display().to_string()),
            Hit::ImportSkin => self.import_skin(),
            Hit::OpenSkins => {
                if let Some(dir) = crate::rainmeter::Install::locate().skins {
                    open(&dir.display().to_string());
                }
            }
        }
        self.redraw();
    }

    fn finish_edit(&mut self, save: bool) {
        let Some(id) = self.editing.take() else { return };
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_CARET);
        }
        if save {
            let kw: String = self.editor.text().trim().chars().filter(|c| !c.is_whitespace()).take(4).collect();
            if let Some(p) = self.cfg.launcher.plugins.get_mut(&id) {
                if p.keyword != kw {
                    p.keyword = kw;
                    self.commit_config();
                }
            }
        }
        self.redraw();
    }

    fn stop_recording(&mut self) {
        if self.recording.take().is_some() {
            self.changes.push(Change::RecordingHotkey(false));
            self.redraw();
        }
    }

    /// The config text behind a shortcut field.
    fn hotkey_mut(&mut self, id: &str) -> &mut String {
        match id {
            "mic_mute" => &mut self.cfg.island.mic_mute_hotkey,
            "mic_up" => &mut self.cfg.island.mic_up_hotkey,
            "mic_down" => &mut self.cfg.island.mic_down_hotkey,
            "launchpad" => &mut self.cfg.dock.launchpad_hotkey,
            _ => match corners::shortcut_corner(id) {
                Some(corner) => &mut self.cfg.hotcorners.corner_mut(corner).target,
                None => &mut self.cfg.launcher.hotkey,
            },
        }
    }

    fn save_hotkey(&mut self, id: &str, combo: String) {
        *self.hotkey_mut(id) = combo;
        self.recording = None;
        self.commit_config();
        self.changes.push(Change::RecordingHotkey(false));
    }

    /// While recording: turns the pressed combination into "Ctrl+Alt+K" style text.
    fn record_key(&mut self, vk: u16) {
        let Some(id) = self.recording else { return };
        let key = VIRTUAL_KEY(vk);
        if matches!(key, VK_CONTROL | VK_LCONTROL | VK_RCONTROL | VK_MENU | VK_LMENU | VK_RMENU | VK_SHIFT | VK_LSHIFT | VK_RSHIFT | VK_LWIN | VK_RWIN) {
            return;
        }
        if key == VK_ESCAPE {
            return self.stop_recording();
        }
        let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
        let mut parts = Vec::new();
        if down(VK_LWIN) || down(VK_RWIN) {
            parts.push("Win".to_string());
        }
        if down(VK_CONTROL) {
            parts.push("Ctrl".into());
        }
        if down(VK_MENU) {
            parts.push("Alt".into());
        }
        if down(VK_SHIFT) {
            parts.push("Shift".into());
        }
        if parts.is_empty() && id != "launcher" && matches!(key, VK_BACK | VK_DELETE) {
            return self.save_hotkey(id, String::new());
        }
        let Some(name) = key_name(key) else { return };
        let is_f = name.starts_with('F') && name.len() > 1;
        if parts.is_empty() && !is_f {
            return; // a bare letter would hijack normal typing
        }
        parts.push(name);
        self.save_hotkey(id, parts.join("+"));
    }

    fn key_down(&mut self, vk: u16) -> bool {
        if self.recording.is_some() {
            self.record_key(vk);
            return true;
        }
        if self.editing.is_some() {
            let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
            let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
            match VIRTUAL_KEY(vk) {
                VK_RETURN | VK_TAB => self.finish_edit(true),
                VK_ESCAPE => self.finish_edit(false),
                VK_BACK => self.editor.backspace(ctrl),
                VK_DELETE => self.editor.delete(ctrl),
                VK_LEFT => self.editor.left(ctrl, shift),
                VK_RIGHT => self.editor.right(ctrl, shift),
                VK_HOME => self.editor.move_to(0, shift),
                VK_END => {
                    let n = self.editor.len();
                    self.editor.move_to(n, shift)
                }
                VK_A if ctrl => self.editor.select_all(),
                _ => return false,
            }
            self.caret_on = true;
            self.redraw();
            return true;
        }
        if VIRTUAL_KEY(vk) == VK_ESCAPE {
            self.close();
            return true;
        }
        false
    }

    fn close(&mut self) {
        self.finish_edit(true);
        self.stop_recording();
        for rel in std::mem::take(&mut self.status.moving_skins) {
            self.changes.push(Change::MoveSkin(rel, false));
        }
        self.closed = true;
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }

    fn mouse(&self, lp: LPARAM) -> (f32, f32) {
        ((lp.0 & 0xFFFF) as i16 as f32 / self.scale, ((lp.0 >> 16) & 0xFFFF) as i16 as f32 / self.scale)
    }

    fn hit_at(&self, x: f32, y: f32) -> Option<Hit> {
        self.regions.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| h.clone())
    }

    pub fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                unsafe { BeginPaint(self.hwnd, &mut ps) };
                let mut r = RECT::default();
                unsafe {
                    let _ = GetClientRect(self.hwnd, &mut r);
                }
                let px = ((r.right - r.left).max(1) as u32, (r.bottom - r.top).max(1) as u32);
                if self.canvas.begin(self.hwnd, self.scale, px).is_ok() {
                    self.draw();
                    if let Err(e) = self.canvas.end() {
                        crate::warn!("settings draw failed: {e}");
                    }
                    // Frames only run while something is still moving, then the timer stops.
                    unsafe {
                        if std::mem::take(&mut self.animating) {
                            SetTimer(self.hwnd, TIMER_ANIM, 16, None);
                        } else {
                            let _ = KillTimer(self.hwnd, TIMER_ANIM);
                        }
                    }
                }
                unsafe {
                    let _ = EndPaint(self.hwnd, &ps);
                }
            }
            WM_LBUTTONDOWN => {
                let (x, y) = self.mouse(lp);
                match self.hit_at(x, y) {
                    Some(h) => self.click(h, x),
                    None => {
                        self.finish_edit(true);
                        self.stop_recording();
                    }
                }
            }
            WM_LBUTTONUP => {
                if self.dragging.take().is_some() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    self.commit_config();
                }
            }
            WM_MOUSEMOVE => {
                let (x, y) = self.mouse(lp);
                if self.dragging.is_some() {
                    self.drag_to(x);
                    return Some(LRESULT(0));
                }
                let h = self.hit_at(x, y);
                if h != self.hover {
                    self.hover = h;
                    self.redraw();
                    let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
                    unsafe {
                        let _ = TrackMouseEvent(&mut tme);
                    }
                }
            }
            windows::Win32::UI::Controls::WM_MOUSELEAVE => {
                self.hover = None;
                self.redraw();
            }
            WM_MOUSEWHEEL => {
                let delta = (wp.0 >> 16) as i16 as f32;
                let max = (self.content_h - (H - self.header_h())).max(0.0);
                self.scroll_target = (self.scroll_target - delta / 120.0 * 60.0).clamp(0.0, max);
                self.redraw();
            }
            WM_SETCURSOR => {
                if (lp.0 & 0xFFFF) as u32 == HTCLIENT {
                    let id = match &self.hover {
                        Some(Hit::Keyword(_)) => IDC_IBEAM,
                        Some(_) => IDC_HAND,
                        None => IDC_ARROW,
                    };
                    unsafe {
                        if let Ok(c) = LoadCursorW(None, id) {
                            SetCursor(c);
                        }
                    }
                    return Some(LRESULT(1));
                }
                return None;
            }
            WM_KEYDOWN => {
                if !self.key_down(wp.0 as u16) {
                    return None;
                }
            }
            // Alt combinations while recording a shortcut must not open the window menu.
            WM_SYSKEYDOWN if self.recording.is_some() => self.record_key(wp.0 as u16),
            WM_SYSCHAR if self.recording.is_some() => {}
            WM_CHAR => {
                let c = wp.0 as u16;
                if self.editing.is_some() && c >= 0x20 && c != 0x7F {
                    self.editor.insert(&String::from_utf16_lossy(&[c]));
                    self.caret_on = true;
                    self.redraw();
                }
            }
            WM_TIMER => {
                if wp.0 == TIMER_CARET {
                    self.caret_on = !self.caret_on;
                    self.redraw();
                }
                if wp.0 == TIMER_NOTICE {
                    self.notice = None;
                    unsafe {
                        let _ = KillTimer(self.hwnd, TIMER_NOTICE);
                    }
                    self.redraw();
                }
                if wp.0 == TIMER_ANIM {
                    self.redraw();
                }
                // TIMER_STATUS is handled by the app, which owns the numbers.
                return None;
            }
            WM_DPICHANGED => {
                self.scale = ((wp.0 & 0xFFFF) as f32 / 96.0).max(1.0);
                let r = unsafe { &*(lp.0 as *const RECT) };
                unsafe {
                    let _ = SetWindowPos(self.hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                }
                self.redraw();
            }
            WM_CLOSE => self.close(),
            WM_ERASEBKGND => return Some(LRESULT(1)),
            _ => return None,
        }
        Some(LRESULT(0))
    }

    // ---- drawing -------------------------------------------------------------------

    fn accent(&self) -> Color {
        ink(ACCENT)
    }

    fn draw(&mut self) {
        self.regions.clear();
        self.canvas.fill(Rect::new(0.0, 0.0, W, H), 0.0, ink(BG));
        self.canvas.fill(Rect::new(0.0, 0.0, SIDEBAR, H), 0.0, ink(NAV));
        self.rail();

        let (title, subtitle) = match self.page {
            Page::General => ("General", "Startup and which modules are running"),
            Page::Appearance => ("Appearance", "Theme colour and backdrop for Lumen's windows"),
            Page::Skins => ("Skins", "Choose which Rainmeter skins stay on your desktop"),
            Page::Launcher => ("Launcher", "Search apps, files, settings and more"),
            Page::Island => ("Island", "Clipboard history and media, docked to a screen edge"),
            Page::MacNotif => ("Notifications", "macOS-style notification stack, in any corner"),
            Page::Taskbar => ("Window blur", "Taskbar, Start, Search and flyouts"),
            Page::Dock => ("Dock", "Mac-style dock for your apps and windows"),
            Page::TopBar => ("Top bar", "Mac-style menu bar with menus, clock and status"),
            Page::HotCorners => ("Hot corners", "Rest the mouse in a corner of the screen to set something off"),
            Page::About => ("About", "Lumen"),
        };
        self.canvas.text(title, Rect::new(CONTENT_X, 28.0, CONTENT_W, 40.0), Font::Display, 30.0, 600, ink(TX), Align::Left);
        self.canvas.text(subtitle, Rect::new(CONTENT_X, 70.0, CONTENT_W, 20.0), Font::Text, 14.0, 400, ink(MUT), Align::Left);

        self.tab_row();
        let fixed = self.regions.len();

        let header = self.header_h();
        self.canvas.clip(Rect::new(SIDEBAR, header, W - SIDEBAR, H - header));
        // Ease the scroll toward the wheel target (about 1 - e^(-dt*22) per 16 ms frame).
        let d = self.scroll_target - self.scroll;
        if d.abs() > 0.5 {
            self.scroll += d * 0.3;
            self.animating = true;
        } else {
            self.scroll = self.scroll_target;
        }
        let top = header + 4.0 - self.scroll;
        let end = match self.page {
            Page::General => self.page_general(top),
            Page::Appearance => self.page_appearance(top),
            Page::Skins => self.page_skins(top),
            Page::Launcher => self.page_launcher(top),
            Page::Island => self.page_island(top),
            Page::MacNotif => self.page_macnotif(top),
            Page::Taskbar => self.page_taskbar(top),
            Page::Dock => self.page_dock(top),
            Page::TopBar => self.page_topbar(top),
            Page::HotCorners => self.page_corners(top),
            Page::About => self.page_about(top),
        };
        // A quick fade-in when the page changes: a veil in the window's own colour that thins out.
        if self.page_fade < 1.0 {
            self.page_fade = (self.page_fade + 0.14).min(1.0);
            let mut veil = ink(BG);
            veil.a = (1.0 - self.page_fade) * 0.9;
            self.canvas.fill(Rect::new(SIDEBAR, header, W - SIDEBAR, H - header), 0.0, veil);
            self.animating = true;
        }
        self.canvas.unclip();
        self.content_h = end + self.scroll - header + 24.0;
        // Content is clickable only where it shows: never over the tab row or the title.
        let content = self.regions.split_off(fixed);
        self.regions.extend(content.into_iter().filter_map(|(r, h)| {
            let (top, bottom) = (r.y.max(header), (r.y + r.h).min(H));
            (bottom > top).then(|| (Rect::new(r.x, top, r.w, bottom - top), h))
        }));
    }

    /// The icon rail: the brand mark, then one icon-over-name button per page.
    fn rail(&mut self) {
        let mark = Rect::new((SIDEBAR - 32.0) / 2.0, 12.0, 32.0, 32.0);
        self.canvas.fill(mark, 9.0, rgba(0.0, 0.0, 0.0, 1.0));
        self.canvas.circle(mark.x + 16.0, mark.y + 16.0, 6.0, white(1.0));
        for (i, (page, name, glyph)) in PAGES.iter().enumerate() {
            let r = Rect::new(8.0, 56.0 + i as f32 * RAIL_STEP, SIDEBAR - 16.0, RAIL_STEP - 4.0);
            let selected = self.page == *page;
            let hovered = self.hover == Some(Hit::Nav(*page));
            if selected || hovered {
                self.canvas.fill(r, CONTROL_RADIUS, ink(if selected { HI } else { CARD }));
            }
            if selected {
                self.canvas.fill(Rect::new(0.0, r.y + 16.0, 3.0, r.h - 32.0), 1.5, self.accent());
            }
            let color = ink(if selected || hovered { TX } else { MUT });
            self.canvas.glyph(*glyph, Rect::new(r.x, r.y + 12.0, r.w, 20.0), 17.0, color);
            self.canvas.text(name, Rect::new(r.x - 4.0, r.y + 36.0, r.w + 8.0, 16.0), Font::Text, 11.0, 400, color, Align::Center);
            self.regions.push((r, Hit::Nav(*page)));
        }
    }

    /// The horizontal tabs of the current page.
    fn tab_row(&mut self) {
        let mut x = CONTENT_X;
        for (i, name) in self.page.tabs().iter().enumerate() {
            let selected = self.tab() == i;
            let hovered = self.hover == Some(Hit::Tab(i));
            let r = Rect::new(x, HEADER_H, self.canvas.measure(name, Font::Text, 14.0, 400) + 32.0, 36.0);
            if selected {
                self.canvas.fill(r, CONTROL_RADIUS, ink(HI));
            }
            self.canvas.text(name, r, Font::Text, 14.0, 400, ink(if selected || hovered { TX } else { MUT }), Align::Center);
            self.regions.push((r, Hit::Tab(i)));
            x += r.w + 4.0;
        }
    }

    fn section(&mut self, label: &str, y: f32) -> f32 {
        self.canvas.text(label, Rect::new(CONTENT_X + 4.0, y + 4.0, CONTENT_W, 24.0), Font::Text, 13.0, 400, ink(MUT), Align::Left);
        y + 32.0
    }

    /// A flat settings row: a hairline on top, then the title and description.
    fn card(&mut self, y: f32, h: f32, title: &str, desc: &str) -> Rect {
        let r = Rect::new(CONTENT_X, y, CONTENT_W, h);
        self.canvas.fill(Rect::new(r.x, y, r.w, 1.0), 0.0, ink(LINE));
        let head_h = h.min(CARD_H);
        let tx = r.x + 4.0;
        if !title.is_empty() {
            if desc.is_empty() {
                self.canvas.text(title, Rect::new(tx, y, 420.0, head_h), Font::Text, 14.0, 400, ink(TX), Align::Left);
            } else {
                self.canvas.text(title, Rect::new(tx, y + head_h / 2.0 - 20.0, 440.0, 20.0), Font::Text, 14.0, 400, ink(TX), Align::Left);
                self.canvas.text(desc, Rect::new(tx, y + head_h / 2.0 + 1.0, 480.0, 18.0), Font::Text, 13.0, 400, ink(MUT), Align::Left);
            }
        }
        r
    }

    /// A one-line card with a switch; returns the y of the next card.
    fn toggle_card(&mut self, y: f32, title: &str, desc: &str, on: bool, hit: Hit) -> f32 {
        self.card(y, CARD_H, title, desc);
        self.toggle(RIGHT, y + CARD_H / 2.0, on, hit);
        y + CARD_STEP
    }

    /// A one-line card with a slider and its value; returns the y of the next card.
    fn slider_card(&mut self, y: f32, title: &str, desc: &str, s: Slider) -> f32 {
        self.card(y, CARD_H, title, desc);
        let rail = (s == Slider::IslandHue).then(Self::hue_rail);
        self.slider(RIGHT - SLIDER_W, y + CARD_H / 2.0, TRACK_W, s, rail.as_deref());
        if rail.is_none() {
            let value = self.slider_label(s);
            self.canvas.text(&value, Rect::new(RIGHT - VALUE_W, y + 16.0, VALUE_W, 36.0), Font::Text, 14.0, 400, ink(TX), Align::Right);
        }
        y + CARD_STEP
    }

    /// A one-line card with a row of choices; `current` is the id of the selected one.
    fn choice_card(&mut self, y: f32, title: &str, desc: &str, options: &[(&'static str, &str)], current: &str, hit: fn(&'static str) -> Hit) -> f32 {
        self.card(y, CARD_H, title, desc);
        let opts: Vec<(&str, Hit)> = options.iter().map(|(id, name)| (*name, hit(id))).collect();
        let selected = options.iter().position(|(id, _)| *id == current).unwrap_or(usize::MAX);
        self.segmented(RIGHT, y + CARD_H / 2.0, &opts, selected);
        y + CARD_STEP
    }

    /// Square switch, right-aligned at `right`.
    fn toggle(&mut self, right: f32, cy: f32, on: bool, hit: Hit) -> Rect {
        let r = Rect::new(right - 46.0, cy - 13.0, 46.0, 26.0);
        let hovered = self.hover.as_ref() == Some(&hit);
        // Ease the knob toward its target; the first sighting starts in place (no animation).
        let target = if on { 1.0 } else { 0.0 };
        let key = format!("{hit:?}");
        let t = self.anim.entry(key.clone()).or_insert(target);
        if (*t - target).abs() > 0.01 {
            *t += (target - *t) * 0.3;
            self.animating = true;
        } else {
            *t = target;
        }
        let t = *t;
        let mix = |a: Color, b: Color| rgba(a.r + (b.r - a.r) * t, a.g + (b.g - a.g) * t, a.b + (b.b - a.b) * t, 1.0);
        let fill = mix(ink(HI), self.accent());
        self.canvas.fill(r, 6.0, if hovered { brighten(fill, 1.12) } else { fill });
        let knob = Rect::new(r.x + 4.0 + 20.0 * t, r.y + 4.0, 18.0, 18.0);
        self.canvas.fill(knob, 3.0, mix(ink(MUT), ink(ON_ACCENT)));
        self.regions.push((r, hit));
        r
    }

    fn button(&mut self, right: f32, cy: f32, text: &str, hit: Hit) -> f32 {
        let primary = hit == Hit::CheckUpdate;
        let weight = if primary { 600 } else { 400 };
        let w = self.canvas.measure(text, Font::Text, 14.0, weight) + 36.0;
        let r = Rect::new(right - w, cy - 18.0, w, 36.0);
        let fill = if primary { self.accent() } else { ink(HI) };
        let hovered = self.hover.as_ref() == Some(&hit);
        self.canvas.fill(r, CONTROL_RADIUS, if hovered { brighten(fill, 1.12) } else { fill });
        self.canvas.text(text, r, Font::Text, 14.0, weight, ink(if primary { ON_ACCENT } else { TX }), Align::Center);
        self.regions.push((r, hit));
        r.x
    }

    /// Segmented control, right-aligned.
    fn segmented(&mut self, right: f32, cy: f32, options: &[(&str, Hit)], selected: usize) {
        let widths: Vec<f32> = options.iter().map(|(t, _)| self.canvas.measure(t, Font::Text, 13.0, 400) + 26.0).collect();
        let total: f32 = widths.iter().sum::<f32>() + 6.0 + 2.0 * (options.len() as f32 - 1.0);
        let outer = Rect::new(right - total, cy - 18.0, total, 36.0);
        self.canvas.fill(outer, CONTROL_RADIUS, ink(BG));
        let mut x = outer.x + 3.0;
        for (i, ((text, hit), w)) in options.iter().zip(&widths).enumerate() {
            let r = Rect::new(x, cy - 15.0, *w, 30.0);
            let hov = self.hover.as_ref() == Some(hit);
            if i == selected {
                self.canvas.fill(r, RADIUS * 0.55, ink(HI));
            }
            self.canvas.text(text, r, Font::Text, 13.0, 400, ink(if i == selected || hov { TX } else { MUT }), Align::Center);
            self.regions.push((r, hit.clone()));
            x += w + 2.0;
        }
    }

    /// The "railing" slider: a bordered rail with a tall thumb. `rail` paints the inside of
    /// the rail (e.g. a hue gradient) when given colours, instead of the value fill.
    fn slider(&mut self, x: f32, cy: f32, w: f32, s: Slider, rail: Option<&[Color]>) {
        let t = self.slider_value(s);
        let track = Rect::new(x, cy - 5.0, w, 10.0);
        self.canvas.fill(track, 5.0, ink(BG));
        let kx = x + w * t;
        match rail {
            Some(colors) if colors.len() > 1 => {
                let n = colors.len() - 1;
                let seg = (w - 6.0) / n as f32;
                for (i, c) in colors.iter().take(n).enumerate() {
                    self.canvas.fill(Rect::new(x + 3.0 + i as f32 * seg, cy - 2.0, seg + 0.5, 4.0), 0.0, *c);
                }
            }
            _ => {
                let filled = (w * t - 6.0).max(0.0);
                self.canvas.fill(Rect::new(x + 3.0, cy - 2.0, filled, 4.0), 2.0, self.accent());
            }
        }
        self.canvas.stroke(track, 5.0, 1.0, ink(LINE));
        let active = self.dragging.map(|d| d.0) == Some(s) || matches!(&self.hover, Some(Hit::Slider(h, _)) if *h == s);
        let thumb = Rect::new(kx - 5.0, cy - 11.0, 10.0, 22.0);
        self.canvas.fill(Rect::new(thumb.x, thumb.y + 1.0, thumb.w, thumb.h), RADIUS, rgba(0.0, 0.0, 0.0, 0.45));
        self.canvas.fill(thumb, RADIUS, if active { white(1.0) } else { ink(TX) });
        let hit_rect = Rect::new(x - 10.0, cy - 18.0, w + 20.0, 36.0);
        self.regions.push((hit_rect, Hit::Slider(s, Rect::new(x, hit_rect.y, w, hit_rect.h))));
    }

    /// A labelled slider row inside a card: label left, slider and value right.
    fn slider_row(&mut self, y: f32, label: &str, s: Slider, rail: Option<&[Color]>) {
        self.canvas.text(label, Rect::new(CONTENT_X + 4.0, y, 200.0, 36.0), Font::Text, 13.0, 400, ink(MUT), Align::Left);
        let value = self.slider_label(s);
        self.slider(RIGHT - SLIDER_W, y + 18.0, TRACK_W, s, rail);
        if value.ends_with('%') {
            self.canvas.text(&value, Rect::new(RIGHT - VALUE_W, y, VALUE_W, 36.0), Font::Text, 14.0, 400, ink(TX), Align::Right);
        }
    }

    fn swatch(&mut self, x: f32, cy: f32, color: Color, selected: bool, hit: Hit) {
        let hov = self.hover.as_ref() == Some(&hit);
        if selected {
            self.canvas.circle(x, cy, 14.0, self.accent());
        } else if hov {
            self.canvas.circle(x, cy, 14.0, white(0.3));
        }
        self.canvas.circle(x, cy, 11.0, rgba(0.1, 0.1, 0.1, 1.0));
        self.canvas.circle(x, cy, 10.0, color);
        self.regions.push((Rect::new(x - 14.0, cy - 14.0, 28.0, 28.0), hit));
    }

    fn hue_rail() -> Vec<Color> {
        (0..=12).map(|i| { let c = theme::hsv(i as f32 * 30.0, 0.75, 1.0); rgba(c[0], c[1], c[2], 1.0) }).collect()
    }

    // ---- pages ---------------------------------------------------------------------

    fn page_general(&mut self, mut y: f32) -> f32 {
        match self.tab() {
            0 => {
                let modules: [(&'static str, &str, &str, bool); 8] = [
                    ("clock", "Skins", "Rainmeter skins on your desktop", self.cfg.modules.clock),
                    ("launcher", "Launcher", "PowerToys Run replacement", self.cfg.modules.launcher),
                    ("island", "Island", "Clipboard history and media dock", self.cfg.modules.island),
                    ("macnotif", "Notifications", "macOS-style notification stack", self.cfg.modules.macnotif),
                    ("taskbar", "Window blur", "Taskbar, Start, Search and flyouts", self.cfg.modules.taskbar),
                    ("dock", "Dock", "Mac-style dock for your apps", self.cfg.modules.dock),
                    ("topbar", "Top bar", "Mac-style menu bar with clock and status", self.cfg.modules.topbar),
                    ("hotcorners", "Hot corners", "Actions from the corners of the screen", self.cfg.modules.hotcorners),
                ];
                for (id, name, desc, on) in modules {
                    y = self.toggle_card(y, name, desc, on, Hit::Module(id));
                }
                y
            }
            1 => {
                y = self.toggle_card(y, "Start with Windows", "Open Lumen when you sign in", self.status.autostart, Hit::Autostart);
                self.toggle_card(y, "Pause in fullscreen", "Hide the island, notifications and skins while a game is fullscreen", self.cfg.pause_in_fullscreen, Hit::PauseInFullscreen)
            }
            _ => {
                self.card(y, CARD_H, "Logs and settings file", "For when something looks wrong");
                let x = self.button(RIGHT, y + 34.0, "Open log folder", Hit::OpenLog);
                self.button(x - 8.0, y + 34.0, "Open settings file", Hit::OpenConfig);
                y + CARD_STEP
            }
        }
    }

    fn page_appearance(&mut self, y: f32) -> f32 {
        if self.tab() == 0 { self.appearance_theme(y) } else { self.appearance_backdrop(y) }
    }

    fn appearance_backdrop(&mut self, y: f32) -> f32 {
        let current = self.cfg.appearance.backdrop.clone();
        let y = self.choice_card(y, "Material", "Mica is nearly free; Acrylic blurs live", theme::BACKDROPS, &current, Hit::Backdrop);
        self.slider_card(y, "Tint strength", "0% shows pure Mica, 100% is a solid colour", Slider::Strength)
    }

    fn appearance_theme(&mut self, mut y: f32) -> f32 {
        let card = self.card(y, 150.0, "Colour", "Tints the backdrop of the launcher");
        let mut x = card.x + 30.0;
        let cy = y + 100.0;
        for (id, name, tint, accent) in theme::PRESETS {
            let t = theme::resolve(&crate::config::Appearance { theme: (*id).into(), ..self.cfg.appearance.clone() });
            let a = if *accent == 0 { t.accent } else { theme::rgb(*accent) };
            let base = if *tint == 0 { t.tint } else { theme::rgb(*tint) };
            let selected = self.cfg.appearance.theme == *id;
            let hit = Hit::Theme(id);
            let hov = self.hover.as_ref() == Some(&hit);
            let r = Rect::new(x - 26.0, cy - 30.0, 52.0, 60.0);
            if selected || hov {
                self.canvas.fill(r, 8.0, white(if selected { 0.09 } else { 0.05 }));
            }
            if selected {
                self.canvas.stroke(r, 8.0, 1.5, self.accent());
            }
            // Two-tone dot: tint on the left, accent on the right.
            self.canvas.circle(x, cy - 8.0, 13.0, white(0.18));
            self.canvas.circle(x, cy - 8.0, 12.0, rgba((base[0] * 2.2).max(0.0), (base[1] * 2.2).max(0.0), (base[2] * 2.2).max(0.0), 1.0));
            self.canvas.circle(x + 6.0, cy - 8.0, 7.0, rgba(a[0], a[1], a[2], 1.0));
            let short = name.split(' ').next().unwrap_or(name);
            self.canvas.text(short, Rect::new(x - 28.0, cy + 10.0, 56.0, 16.0), Font::Text, 10.5, 400, white(0.75), Align::Center);
            self.regions.push((r, hit));
            x += 66.0;
        }
        y += 150.0;

        self.card(y, 142.0, "Custom colour", "Adjusting these switches to a custom theme");
        let rail = Self::hue_rail();
        self.slider_row(y + 64.0, "Hue", Slider::TintHue, Some(&rail));
        let tint = theme::parse_hex(&self.cfg.appearance.tint).unwrap_or([0.12; 3]);
        let (h, _, _) = theme::to_hsv(tint);
        let dark: Vec<Color> = (0..=4).map(|i| { let c = theme::hsv(h, 0.6, i as f32 * 0.1); rgba(c[0], c[1], c[2], 1.0) }).collect();
        self.slider_row(y + 98.0, "Brightness", Slider::TintLight, Some(&dark));
        y + 142.0
    }

    /// The skin library (a folder tree like Rainmeter's manager) and the options of the selected skin.
    fn page_skins(&mut self, y: f32) -> f32 {
        match self.tab() {
            0 => self.skin_library(y),
            1 => self.skin_options(y),
            _ => self.skin_behaviour(y),
        }
    }

    fn skin_library(&mut self, mut y: f32) -> f32 {
        y = self.toggle_card(y, "Show skins", "Master switch for every skin below", self.cfg.modules.clock, Hit::Module("clock"));
        let dir = match &self.notice {
            Some(notice) => notice.clone(),
            None if self.status.skins_dir.is_empty() => "Rainmeter's Skins folder wasn't found".to_string(),
            None => self.status.skins_dir.clone(),
        };
        self.card(y, CARD_H, "Skins folder", &dir);
        let x = self.button(RIGHT, y + 34.0, "Open", Hit::OpenSkins);
        let x = self.button(x - 8.0, y + 34.0, "Refresh", Hit::RefreshSkins);
        self.button(x - 8.0, y + 34.0, "Import", Hit::ImportSkin);
        y += CARD_STEP + 10.0;

        // ---- library -----------------------------------------------------------------------
        let running = self.cfg.skins.iter().filter(|k| k.enabled).count();
        y = self.section(&format!("Library  ·  {running} on"), y);
        struct Row {
            depth: usize,
            dir: Option<(String, bool)>,
            name: String,
            rel: String,
        }
        fn flatten(nodes: &[crate::rainmeter::Node], depth: usize, expanded: &std::collections::HashSet<String>, out: &mut Vec<Row>) {
            for n in nodes {
                match n {
                    crate::rainmeter::Node::Dir { name, path, children } => {
                        let open = expanded.contains(path);
                        out.push(Row { depth, dir: Some((path.clone(), open)), name: name.clone(), rel: String::new() });
                        if open {
                            flatten(children, depth + 1, expanded, out);
                        }
                    }
                    crate::rainmeter::Node::Skin { name, rel } => out.push(Row { depth, dir: None, name: name.clone(), rel: rel.clone() }),
                }
            }
        }
        let mut rows = Vec::new();
        flatten(&self.tree, 0, &self.expanded, &mut rows);
        if rows.is_empty() {
            self.card(y, 60.0, "No skins found", "Install skins in Rainmeter's Skins folder, then press Refresh");
            y += 64.0;
        }
        for row in rows {
            let r = Rect::new(CONTENT_X, y, CONTENT_W, 40.0);
            let indent = row.depth as f32 * 22.0;
            match &row.dir {
                Some((path, open)) => {
                    let hit = Hit::Expand(path.clone());
                    let hov = self.hover.as_ref() == Some(&hit);
                    self.canvas.fill(Rect::new(r.x, y, r.w, 1.0), 0.0, ink(LINE));
                    if hov {
                        self.canvas.fill(r, CONTROL_RADIUS, ink(CARD));
                    }
                    self.canvas.glyph(if *open { '\u{E70D}' } else { '\u{E76C}' }, Rect::new(r.x + 12.0 + indent, y, 18.0, 40.0), 11.0, white(0.7));
                    self.canvas.glyph('\u{E8B7}', Rect::new(r.x + 34.0 + indent, y, 22.0, 40.0), 15.0, ink(MUT));
                    self.canvas.text(&row.name, Rect::new(r.x + 64.0 + indent, y, CONTENT_W - 120.0, 40.0), Font::Text, 13.5, 500, white(0.92), Align::Left);
                    self.regions.push((r, hit));
                }
                None => {
                    let on = self.cfg.skin(&row.rel).is_some_and(|k| k.enabled);
                    let selected = on && self.selected.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(&row.rel));
                    let select = Hit::SelectSkin(row.rel.clone());
                    let hov = self.hover.as_ref() == Some(&select);
                    self.canvas.fill(Rect::new(r.x, y, r.w, 1.0), 0.0, ink(LINE));
                    if selected || hov {
                        self.canvas.fill(r, CONTROL_RADIUS, ink(if selected { HI } else { CARD }));
                    }
                    if selected {
                        self.canvas.fill(Rect::new(r.x, y + 10.0, 3.0, 20.0), 1.5, self.accent());
                    }
                    self.canvas.text(&row.name, Rect::new(r.x + 36.0 + indent, y, CONTENT_W - 190.0, 40.0), Font::Text, 13.5, 400, white(if on { 0.97 } else { 0.7 }), Align::Left);
                    if let Some((_, note)) = self.status.skin_notes.iter().find(|(k, _)| k.eq_ignore_ascii_case(&row.rel)) {
                        if !note.is_empty() && on {
                            let tag = Rect::new(RIGHT - 120.0, y + 11.0, 66.0, 18.0);
                            self.canvas.fill(tag, 9.0, rgba(0.98, 0.7, 0.35, 0.18));
                            self.canvas.text("Partial", tag, Font::Text, 10.5, 500, rgba(0.98, 0.76, 0.45, 1.0), Align::Center);
                        }
                    }
                    self.regions.push((r, select));
                    self.toggle(RIGHT, y + 20.0, on, Hit::SkinToggle(row.rel.clone()));
                    if selected {
                        self.button(RIGHT - 130.0, y + 20.0, "Options", Hit::Tab(SKIN_OPTIONS_TAB));
                    }
                }
            }
            y += 40.0;
        }
        y
    }

    /// The options of the skin selected in the library.
    fn skin_options(&mut self, mut y: f32) -> f32 {
        let Some(rel) = self.selected.clone().filter(|r| self.cfg.skin(r).is_some_and(|k| k.enabled)) else {
            self.card(y, CARD_H, "No skin selected", "Turn a skin on in the library to change its size, colour and place");
            self.button(RIGHT, y + 34.0, "Open library", Hit::Tab(0));
            return y + CARD_STEP;
        };
        let title = rel.rsplit('\\').next().unwrap_or(&rel).trim_end_matches(".ini").to_string();
        y = self.section(&title, y);
        let note = self.status.skin_notes.iter().find(|(k, _)| k.eq_ignore_ascii_case(&rel)).map(|(_, n)| n.clone()).unwrap_or_default();
        let (state, color) = if note.is_empty() {
            if self.status.skins_running == 0 { ("Starting…".to_string(), white(0.5)) } else { ("Fully supported".to_string(), rgba(0.42, 0.85, 0.55, 1.0)) }
        } else {
            (note, rgba(0.98, 0.76, 0.45, 1.0))
        };
        self.card(y, 68.0, "Compatibility", "Lumen draws text and shapes, and time. More meters are coming");
        self.canvas.text(&state, Rect::new(RIGHT - 320.0, y, 320.0, 68.0), Font::Text, 12.5, 400, color, Align::Right);
        y += CARD_STEP;

        let moving = self.is_moving(&rel);
        self.card(y, CARD_H, "Move on the desktop", if moving { "Drag the skin on your desktop, then press Done. Other skins can move too" } else { "Lets you drag this skin to a new spot" });
        let x = self.button(RIGHT, y + 34.0, if moving { "Done" } else { "Move" }, Hit::MoveClock);
        self.button(x - 8.0, y + 34.0, "Reset all", Hit::ResetClock);
        y += CARD_STEP;
        y = self.slider_card(y, "Size", "Scales the whole skin", Slider::ClockSize);
        y = self.slider_card(y, "Opacity", "How see-through the skin is", Slider::ClockOpacity);
        self.card(y, 68.0, "Time format", "For skins that show the time");
        let sel = match self.sel().hour24 {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        };
        self.segmented(RIGHT, y + 34.0, &[("Skin's setting", Hit::Hour(None)), ("12-hour", Hit::Hour(Some(false))), ("24-hour", Hit::Hour(Some(true)))], sel);
        y += CARD_STEP;

        // Colour: skin default, swatches, then hue and saturation for anything else.
        self.card(y, 172.0, "Colour", "Text and lines");
        let current = theme::parse_hex(&self.sel().color);
        let mut x = CONTENT_X + 18.0;
        let cy = y + 84.0;
        self.swatch(x, cy, rgba(0.5, 0.5, 0.5, 1.0), current.is_none(), Hit::ClockColor(None));
        self.canvas.text("Skin", Rect::new(x - 20.0, cy + 14.0, 40.0, 16.0), Font::Text, 10.0, 400, white(0.6), Align::Center);
        x += 38.0;
        for &sw in SWATCHES {
            let c = theme::rgb(sw);
            let sel = current.is_some_and(|cur| theme::to_hex(cur) == theme::to_hex(c));
            self.swatch(x, cy, rgba(c[0], c[1], c[2], 1.0), sel, Hit::ClockColor(Some(sw)));
            x += 34.0;
        }
        let rail = Self::hue_rail();
        self.slider_row(y + 106.0, "Hue", Slider::ClockHue, Some(&rail));
        let (h, _, _) = theme::to_hsv(current.unwrap_or([1.0; 3]));
        let sats: Vec<Color> = (0..=4).map(|i| { let c = theme::hsv(h, i as f32 * 0.25, 1.0); rgba(c[0], c[1], c[2], 1.0) }).collect();
        self.slider_row(y + 134.0, "Saturation", Slider::ClockSat, Some(&sats));
        y + 172.0
    }

    /// Settings shared by every skin.
    fn skin_behaviour(&mut self, mut y: f32) -> f32 {
        y = self.toggle_card(y, "Snap to grid", "While you drag, skins lock onto a grid, the centre and the edges", self.cfg.skin_grid, Hit::SkinGrid);
        y = self.toggle_card(y, "Skins can use the internet", "Weather and news skins download pages; off keeps them offline", self.cfg.skin_web, Hit::SkinWeb);
        self.card(y, 68.0, "Reload skins", "Edits to skin files also reload on their own within a minute");
        let x = self.button(RIGHT, y + 34.0, "Reload", Hit::ReloadSkin);
        if let Some(note) = self.notice.clone() {
            // A green check and the word, to the left of the button.
            self.canvas.glyph('\u{E73E}', Rect::new(x - 110.0, y + 22.0, 24.0, 24.0), 14.0, rgba(0.42, 0.85, 0.55, 1.0));
            self.canvas.text(&note, Rect::new(x - 84.0, y + 22.0, 76.0, 24.0), Font::Text, 13.0, 500, rgba(0.42, 0.85, 0.55, 1.0), Align::Left);
        }
        y + 68.0
    }

    fn page_island(&mut self, y: f32) -> f32 {
        match self.tab() {
            0 => self.island_general(y),
            1 => self.island_clipboard(y),
            2 => self.island_sound(y),
            3 => self.island_tabs(y),
            4 => self.island_look(y),
            5 => self.island_glass(y),
            _ => self.island_motion(y),
        }
    }

    fn island_general(&mut self, mut y: f32) -> f32 {
        let side = self.cfg.island.side.clone();
        y = self.toggle_card(y, "Island", "Hidden until the cursor reaches the screen edge", self.cfg.modules.island, Hit::Module("island"));
        y = self.choice_card(y, "Dock side", "Which screen edge it grows from", &[("left", "Left"), ("top", "Top"), ("right", "Right")], &side, Hit::IslandSide);
        self.slider_card(y, "Size", "Scales the whole island, text and art", Slider::IslandScale)
    }

    fn island_clipboard(&mut self, mut y: f32) -> f32 {
        let isl = self.cfg.island.clone();
        y = self.toggle_card(y, "Paste on click", "Clicking an item also pastes it into the focused field", isl.paste_on_click, Hit::IslandPaste);
        y = self.toggle_card(y, "Clipboard tools", "Pin, delete and search clipboard items", isl.clip_tools, Hit::IslandFeat("tools"));
        y = self.toggle_card(y, "Clipboard images", "Keep copied images, shown as thumbnails", isl.clip_images, Hit::IslandFeat("images"));
        let sub = if isl.side == "top" { "How many clipboard cards are visible before you scroll" } else { "Visible before you scroll, in two columns" };
        y = self.slider_card(y, "Cards shown at once", sub, Slider::IslandCards);
        y = self.slider_card(y, "History", "How many days of clipboard items are kept", Slider::IslandHistory);
        y = self.toggle_card(y, "Copy nudge", "Pops the island out for a moment when you copy something", isl.copy_nudge, Hit::IslandNudge);
        if isl.copy_nudge {
            y = self.slider_card(y, "Nudge length", "How long it stays out before disappearing", Slider::IslandNudgeMs);
        }
        y
    }

    fn island_sound(&mut self, mut y: f32) -> f32 {
        let isl = self.cfg.island.clone();
        y = self.toggle_card(y, "Volume and brightness", "Per-app mixer and brightness in the Sound tab", isl.media_controls, Hit::IslandFeat("media"));
        y = self.toggle_card(y, "Microphone", "Mic volume and mute in the Sound tab, plus shortcuts", isl.mic_controls, Hit::IslandFeat("mic"));
        if !isl.mic_controls {
            return y;
        }
        let keys = [("Mute or unmute mic", "mic_mute"), ("Mic volume up", "mic_up"), ("Mic volume down", "mic_down")];
        for (i, (title, id)) in keys.into_iter().enumerate() {
            let (status, ok) = if !self.cfg.modules.island {
                ("Island is off", true)
            } else if self.hotkey_mut(id).is_empty() {
                ("Click the field to set one", true)
            } else if self.status.mic_hotkey_ok[i] {
                ("Works in every app", true)
            } else {
                ("In use by another app or shortcut", false)
            };
            y = self.shortcut_card(y, title, status, ok, id);
        }
        y
    }

    fn island_tabs(&mut self, mut y: f32) -> f32 {
        let isl = self.cfg.island.clone();
        y = self.toggle_card(y, "Quick launch tab", "Pinned apps and folders; drop a file on the tab to pin", isl.tab_launch, Hit::IslandFeat("launch"));
        y = self.toggle_card(y, "System tab", "CPU, memory and battery, updated only while open", isl.tab_system, Hit::IslandFeat("system"));
        y = self.toggle_card(y, "Sticky notes tab", "Quick notes saved on disk", isl.tab_shelf, Hit::IslandFeat("shelf"));
        y = self.choice_card(y, "Tab style", "How the tab bar looks", &[("pills", "Pills"), ("segmented", "Segmented"), ("underline", "Underline")], &isl.tab_style, Hit::IslandTabs);
        self.toggle_card(y, "Tab icons", "Show icons instead of words in the tab bar", isl.tab_icons, Hit::IslandTabIcons)
    }

    fn island_look(&mut self, mut y: f32) -> f32 {
        let peek = self.cfg.island.peek.clone();
        y = self.choice_card(y, "Closed look", "What shows at the screen edge before it opens", &[("clock", "Clock"), ("orb", "Logo orb")], &peek, Hit::IslandPeek);
        let isl = self.cfg.island.clone();
        let themes = [("smoke", "Smoke"), ("ink", "Ink"), ("frost", "Frost"), ("liquid", "Liquid"), ("aura", "Aura"), ("custom", "Custom")];
        y = self.choice_card(y, "Theme", "Sets Look and Glass in one go", &themes, &isl.theme, Hit::IslandPreset);
        let tints = [("dark", "Dark"), ("light", "Light"), ("accent", "Accent"), ("clear", "Clear")];
        y = self.choice_card(y, "Tint colour", "Colour washed over the glass", &tints, &isl.tint, Hit::IslandTint);
        y = self.toggle_card(y, "Album colours", "Tint the island from the album cover while Spotify plays", isl.cover_colors, Hit::IslandCoverColors);
        let fonts = crate::config::ISLAND_FONTS.map(|f| (f, f));
        y = self.choice_card(y, "Font", "Segoe UI if not installed", &fonts, &isl.font, Hit::IslandFont);
        y = self.slider_card(y, "Text size", "Base font size", Slider::IslandFontSize);
        y = self.slider_card(y, "Corner radius", "Roundness of the open panel", Slider::IslandRadius);
        y = self.slider_card(y, "Accent hue", "Used when Tint colour is Accent", Slider::IslandHue);

        self.card(y, CARD_H, "Dark colour", "Used when Tint colour is Dark");
        let current = theme::parse_hex(&isl.bg).unwrap_or([0.0; 3]);
        let mut x = RIGHT - 14.0 - 34.0 * (SWATCHES.len() - 1) as f32;
        for &sw in SWATCHES {
            let c = theme::rgb(sw);
            let selected = theme::to_hex(current) == theme::to_hex(c);
            self.swatch(x, y + CARD_H / 2.0, rgba(c[0], c[1], c[2], 1.0), selected, Hit::IslandBg(sw));
            x += 34.0;
        }
        y + CARD_STEP
    }

    fn island_glass(&mut self, mut y: f32) -> f32 {
        let rows: [(&str, &str, Slider); 4] = [
            ("Tint amount", "0% is clear glass, 100% is a solid colour", Slider::IslandOpacity),
            ("Frost", "Blur of the desktop behind; 0 turns glass off", Slider::IslandBlur),
            ("Vibrance", "How colourful the blurred desktop looks", Slider::IslandSat),
            ("Outline", "Thin light rim around the island; 0% hides it", Slider::IslandEdge),
        ];
        for (title, desc, s) in rows {
            y = self.slider_card(y, title, desc, s);
        }
        y = self.toggle_card(y, "Grain", "Fine noise over the glass", self.cfg.island.grain, Hit::IslandGrain);
        self.toggle_card(y, "Sheen", "Soft light across the top", self.cfg.island.sheen, Hit::IslandSheen)
    }

    fn island_motion(&mut self, mut y: f32) -> f32 {
        let animation = self.cfg.island.animation.clone();
        y = self.choice_card(y, "Style", "Liquid pulls out of the edge like a drop", &[("liquid", "Liquid"), ("fade", "Fade"), ("zoom", "Zoom"), ("none", "None")], &animation, Hit::IslandAnim);
        self.slider_card(y, "Speed", "Shorter is snappier; 0 turns the animation off", Slider::IslandAnimMs)
    }

    fn page_macnotif(&mut self, mut y: f32) -> f32 {
        let mn = self.cfg.macnotif.clone();
        match self.tab() {
            0 => {
                y = self.toggle_card(y, "Notifications", "Lumen's own notification stack; send one with lumen --notify", self.cfg.modules.macnotif, Hit::Module("macnotif"));
                y = self.toggle_card(y, "Hide Windows notifications", "Turns every Windows toast off (Defender too) while this is on", mn.block_windows, Hit::MnBlockWin);
                y = self.toggle_card(y, "Respect Focus mode", "Hold notifications while Windows Do not disturb is on", mn.respect_focus, Hit::MnFocus);
                self.toggle_card(y, "Over fullscreen", "Keep showing while a fullscreen app or game is in front", mn.over_fullscreen, Hit::MnFullscreen)
            }
            1 => {
                let corners = [("tl", "Top left"), ("tr", "Top right"), ("bl", "Bottom left"), ("br", "Bottom right")];
                y = self.choice_card(y, "Corner", "Where the stack grows from", &corners, &mn.corner, Hit::MnCorner);
                let screens = [("cursor", "Under cursor"), ("active", "Active window"), ("primary", "Primary")];
                y = self.choice_card(y, "Screen", "Which monitor shows the stack", &screens, &mn.monitor, Hit::MnMonitor);
                y = self.choice_card(y, "Style", "Stack fans out on hover; Tile lists them all", &[("stack", "Stack"), ("tile", "Tile")], &mn.mode, Hit::MnMode);
                y = self.choice_card(y, "Order", "Which notification sits at the corner", &[("new", "Newest first"), ("old", "Oldest first")], &mn.order, Hit::MnOrder);
                y = self.slider_card(y, "Shown at once", "More than this collapses into a +N pill", Slider::MnMax);
                y = self.slider_card(y, "Stay time", "Before a card goes away; 0 keeps it", Slider::MnTimeout);
                self.slider_card(y, "Screen margin", "Distance from the screen edge", Slider::MnMargin)
            }
            2 => {
                y = self.slider_card(y, "Width", "Width of each card", Slider::MnWidth);
                y = self.slider_card(y, "Gap", "Space between tiled or fanned out cards", Slider::MnGap);
                y = self.slider_card(y, "Corner radius", "Roundness of each card", Slider::MnRadius);
                y = self.slider_card(y, "Icon size", "Size of the app icon or chat avatar", Slider::MnIcon);
                y = self.toggle_card(y, "Icon background", "Tinted square behind the icon or avatar", mn.icon_bg, Hit::MnIconBg);
                self.toggle_card(y, "Letter icon", "Show an app's first letter when it has no icon or picture", mn.letter_icon, Hit::MnLetter)
            }
            3 => {
                y = self.slider_card(y, "Blur", "Blur of the screen behind; 0 is a flat tint", Slider::MnBlur);
                y = self.slider_card(y, "Colour boost", "Saturation of the blurred backdrop", Slider::MnSat);
                y = self.slider_card(y, "Tint amount", "How much dark tint covers the glass", Slider::MnTint);
                self.toggle_card(y, "Live backdrop", "Blur follows what is behind the cards; uses a little more CPU", mn.live_blur, Hit::MnLive)
            }
            _ => {
                for (title, desc, hit) in [
                    ("Lumen notifications", "Posts a sample from a few apps", Hit::MnTest),
                    ("As Discord", "Real Windows toast, no sound: the Discord app plays its own", Hit::MnTestApp(0)),
                    ("As Telegram", "Real Windows toast, no sound: the Telegram app plays its own", Hit::MnTestApp(1)),
                    ("As another app", "Real Windows toast with the native Windows sound", Hit::MnTestApp(2)),
                ] {
                    self.card(y, CARD_H, title, desc);
                    self.button(RIGHT, y + CARD_H / 2.0, "Send", hit);
                    y += CARD_STEP;
                }
                y
            }
        }
    }

    /// Card with a click-to-record shortcut field; returns the y below it.
    fn shortcut_card(&mut self, y: f32, title: &str, status: &str, ok: bool, id: &'static str) -> f32 {
        let recording = self.recording == Some(id);
        let (status, status_color) = if recording {
            (if id == "launcher" { "Press the new shortcut, or Esc to cancel" } else { "Press the new shortcut, Backspace to clear, Esc to cancel" }, white(0.7))
        } else if ok {
            (status, rgba(0.42, 0.85, 0.55, 1.0))
        } else {
            (status, rgba(0.98, 0.7, 0.35, 1.0))
        };
        self.card(y, 76.0, "", "");
        self.canvas.text(title, Rect::new(CONTENT_X + 4.0, y + 14.0, 300.0, 22.0), Font::Text, 14.0, 400, white(0.95), Align::Left);
        self.canvas.text(status, Rect::new(CONTENT_X + 4.0, y + 38.0, 420.0, 20.0), Font::Text, 12.0, 400, status_color, Align::Left);
        let combo = self.hotkey_mut(id).clone();
        let keys: Vec<String> = if recording {
            vec!["…".into()]
        } else if combo.is_empty() {
            vec!["Not set".into()]
        } else {
            combo.split('+').map(|s| s.trim().to_string()).collect()
        };
        let widths: Vec<f32> = keys.iter().map(|k| self.canvas.measure(k, Font::Text, 12.5, 600) + 20.0).collect();
        let total: f32 = widths.iter().sum::<f32>() + 6.0 * (keys.len() as f32 - 1.0) + 24.0;
        let field = Rect::new(RIGHT - total, y + 20.0, total, 36.0);
        let active = recording || self.hover == Some(Hit::Hotkey(id));
        self.canvas.fill(field, CONTROL_RADIUS, ink(if active { HI } else { CARD }));
        self.canvas.stroke(field, CONTROL_RADIUS, 1.0, if recording { self.accent() } else { white(0.1) });
        let mut kx = field.x + 12.0;
        for (k, w) in keys.iter().zip(&widths) {
            let cap = Rect::new(kx, y + 26.0, *w, 24.0);
            self.canvas.fill(cap, CONTROL_RADIUS, white(0.1));
            self.canvas.text(k, cap, Font::Text, 12.5, 600, white(0.95), Align::Center);
            kx += w + 6.0;
        }
        self.regions.push((field, Hit::Hotkey(id)));
        y + 76.0
    }

    fn page_launcher(&mut self, y: f32) -> f32 {
        match self.tab() {
            0 => self.launcher_general(y),
            1 => self.launcher_look(y),
            2 => self.launcher_web(y),
            _ => self.launcher_plugins(y),
        }
    }

    fn launcher_general(&mut self, mut y: f32) -> f32 {
        y = self.toggle_card(y, "Launcher", "Turn the launcher on or off", self.cfg.modules.launcher, Hit::Module("launcher"));
        let (status, ok) = if !self.cfg.modules.launcher {
            ("Launcher is off", true)
        } else if self.status.hotkey_ok {
            ("Active", true)
        } else {
            ("In use by another app (PowerToys Run?). Lumen takes it as soon as it's free", false)
        };
        y = self.shortcut_card(y, "Shortcut", status, ok, "launcher");
        self.toggle_card(y, "Ignore shortcut in fullscreen", "Don't open over games and presentations", self.cfg.launcher.ignore_in_fullscreen, Hit::Fullscreen)
    }

    fn launcher_look(&mut self, mut y: f32) -> f32 {
        y = self.toggle_card(y, "Glass", "Frosted blur behind the launcher", self.cfg.launcher.glass, Hit::LnGlass);
        let right = RIGHT;
        self.card(y, CARD_H, "Results shown", "How many rows the launcher shows at once");
        let plus = Rect::new(right - 32.0, y + 18.0, 32.0, 32.0);
        let minus = Rect::new(right - 32.0 - 44.0 - 32.0, y + 18.0, 32.0, 32.0);
        for (r, g, hit) in [(minus, '\u{E738}', Hit::MaxMinus), (plus, '\u{E710}', Hit::MaxPlus)] {
            let hov = self.hover.as_ref() == Some(&hit);
            self.canvas.fill(r, CONTROL_RADIUS, if hov { brighten(ink(HI), 1.12) } else { ink(HI) });
            self.canvas.glyph(g, r, 11.0, white(0.9));
            self.regions.push((r, hit));
        }
        let n = self.cfg.launcher.max_results.to_string();
        self.canvas.text(&n, Rect::new(minus.x + 32.0, y, 44.0, 68.0), Font::Text, 15.0, 600, white(0.95), Align::Center);
        y += CARD_STEP;

        y = self.slider_card(y, "Size", "Scales the whole launcher, text and icons", Slider::LauncherScale);
        let animation = self.cfg.launcher.animation.clone();
        let styles = [("none", "None"), ("fade", "Fade"), ("slide_up", "Slide up"), ("slide_down", "Slide down"), ("zoom", "Zoom")];
        y = self.choice_card(y, "Animation", "How it appears and disappears", &styles, &animation, Hit::Animation);
        self.slider_card(y, "Animation speed", "Shorter is snappier; 0 turns the animation off", Slider::AnimSpeed)
    }

    fn launcher_web(&mut self, mut y: f32) -> f32 {
        y = self.toggle_card(y, "Search the web", "Last result for anything you type; opens your default browser", self.cfg.launcher.web_fallback, Hit::WebFallback);
        let current = self.cfg.launcher.search_engine.clone();
        let note = if current == "custom" { "Using the custom address from your settings file" } else { "Which site the search opens" };
        let engines: Vec<(&'static str, &str)> = crate::config::ENGINES.iter().take(4).map(|(id, name, _)| (*id, *name)).collect();
        self.choice_card(y, "Search engine", note, &engines, &current, Hit::Engine)
    }

    fn launcher_plugins(&mut self, mut y: f32) -> f32 {
        let right = RIGHT;
        y = self.section("Plugins", y);
        self.canvas.text("Keyword", Rect::new(right - 300.0, y - 30.0, 80.0, 24.0), Font::Text, 11.5, 400, white(0.6), Align::Center);
        self.canvas.text("Without keyword", Rect::new(right - 200.0, y - 30.0, 110.0, 24.0), Font::Text, 11.5, 400, white(0.6), Align::Center);
        self.canvas.text("On", Rect::new(right - 51.0, y - 30.0, 50.0, 24.0), Font::Text, 11.5, 400, white(0.6), Align::Center);
        for (id, _, _) in PLUGIN_DEFAULTS {
            let Some(p) = self.cfg.launcher.plugins.get(*id).cloned() else { continue };
            let (_, name, desc) = plugin_info(id);
            self.card(y, 64.0, name, desc);
            let cy = y + 32.0;

            let kr = Rect::new(right - 290.0, cy - 15.0, 60.0, 30.0);
            let editing = self.editing.as_deref() == Some(*id);
            let hit = Hit::Keyword(id.to_string());
            let hov = self.hover.as_ref() == Some(&hit);
            self.canvas.fill(kr, CONTROL_RADIUS, white(if editing { 0.1 } else if hov { 0.07 } else { 0.05 }));
            if editing {
                self.canvas.fill(Rect::new(kr.x + 1.0, kr.y + kr.h - 2.0, kr.w - 2.0, 2.0), 1.0, self.accent());
                let text = self.editor.text();
                let tw = self.canvas.measure(&text, Font::Text, 13.0, 400);
                let tx = kr.x + (kr.w - tw) / 2.0;
                if let Some((a, b)) = self.editor.selection() {
                    let xa = self.canvas.caret_x(&text, self.editor.utf16_index(a), Font::Text, 13.0);
                    let xb = self.canvas.caret_x(&text, self.editor.utf16_index(b), Font::Text, 13.0);
                    let ac = self.accent();
                    self.canvas.fill(Rect::new(tx + xa, kr.y + 6.0, xb - xa, kr.h - 12.0), 0.0, rgba(ac.r, ac.g, ac.b, 0.45));
                }
                self.canvas.text(&text, Rect::new(tx, kr.y, tw + 2.0, kr.h), Font::Text, 13.0, 400, white(0.95), Align::Left);
                if self.caret_on {
                    let cx = tx + self.canvas.caret_x(&text, self.editor.utf16_index(self.editor.caret), Font::Text, 13.0);
                    self.canvas.fill(Rect::new(cx, kr.y + 7.0, 1.2, kr.h - 14.0), 0.0, white(0.95));
                }
            } else {
                self.canvas.stroke(kr, CONTROL_RADIUS, 1.0, ink(LINE));
                let (t, col) = if p.keyword.is_empty() { ("none", white(0.35)) } else { (p.keyword.as_str(), white(0.95)) };
                self.canvas.text(t, kr, Font::Text, 13.0, 400, col, Align::Center);
            }
            self.regions.push((kr, hit));

            self.toggle(right - 125.0, cy, p.global, Hit::PluginGlobal(id.to_string()));
            self.toggle(right - 5.0, cy, p.enabled, Hit::PluginEnabled(id.to_string()));
            y += 64.0;
        }
        y
    }

    fn page_taskbar(&mut self, y: f32) -> f32 {
        if self.tab() == 0 { self.taskbar_general(y) } else { self.taskbar_looks(y) }
    }

    fn taskbar_general(&mut self, mut y: f32) -> f32 {
        let status = self.status.taskbar.clone();
        y = self.toggle_card(y, "Window blur", &status, self.cfg.modules.taskbar, Hit::Module("taskbar"));
        if self.status.translucenttb {
            self.card(y, 68.0, "TranslucentTB is running", "Both styling the taskbar at once fight each other");
            self.button(RIGHT, y + 34.0, "Quit TranslucentTB", Hit::QuitTtb);
            y += CARD_STEP;
        }
        // Undo: always visible, so the taskbar can be put back no matter what.
        self.card(y, 68.0, "Restore Windows' look", "Turns this off and puts back the normal taskbar and menus");
        let x = self.button(RIGHT, y + 34.0, "Restore", Hit::RestoreTaskbar);
        self.button(x - 8.0, y + 34.0, "Restart Explorer", Hit::RestartExplorer);
        y + CARD_STEP
    }

    fn taskbar_looks(&mut self, mut y: f32) -> f32 {
        let surfaces = SURFACES.iter().map(|s| (s, true));
        let taskbar = SITUATIONS.iter().map(|s| (s, false));
        for (&(sit, title, desc), flyout) in surfaces.chain(taskbar) {
            let look = self.look(sit).clone();
            let detailed = matches!(look.mode.as_str(), "tinted" | "blur" | "acrylic");
            // Only the menus' acrylic is ours to tune; the taskbar's comes from Windows.
            let frosted = flyout && look.mode == "acrylic";
            let h = match (detailed, frosted) {
                (false, _) => 68.0,
                (true, false) => 196.0,
                (true, true) => 222.0,
            };
            self.card(y, h, title, desc);
            let opts: Vec<(&str, Hit)> = MODES.iter().map(|(id, name)| (*name, Hit::TbMode(sit, id))).collect();
            let sel = MODES.iter().position(|(id, _)| *id == look.mode).unwrap_or(0);
            self.segmented(RIGHT, y + 34.0, &opts, sel);
            if detailed {
                // Colour swatches, then opacity, hue and brightness sliders.
                let current = theme::parse_hex(&look.color).unwrap_or([0.0; 3]);
                let mut x = CONTENT_X + 18.0;
                let cy = y + 86.0;
                self.canvas.text("Colour", Rect::new(CONTENT_X + 4.0, cy - 30.0, 200.0, 20.0), Font::Text, 12.0, 400, white(0.6), Align::Left);
                for &sw in SWATCHES {
                    let c = theme::rgb(sw);
                    let selected = theme::to_hex(current) == theme::to_hex(c);
                    self.swatch(x, cy, rgba(c[0], c[1], c[2], 1.0), selected, Hit::TbColor(sit, sw));
                    x += 34.0;
                }
                self.slider_row(y + 106.0, "Opacity", Slider::TbOpacity(sit), None);
                let rail = Self::hue_rail();
                self.slider_row(y + 132.0, "Hue", Slider::TbHue(sit), Some(&rail));
                let (h, _, _) = theme::to_hsv(current);
                let lights: Vec<Color> = (0..=4).map(|i| { let c = theme::hsv(h, 0.65, i as f32 * 0.25); rgba(c[0], c[1], c[2], 1.0) }).collect();
                self.slider_row(y + 158.0, "Brightness", Slider::TbLight(sit), Some(&lights));
                if frosted {
                    self.slider_row(y + 184.0, "Frost", Slider::TbFrost(sit), None);
                }
                self.button(RIGHT, cy, "Apply to all", Hit::TbCopy(sit));
            }
            y += h;
        }
        y
    }

    fn page_about(&mut self, mut y: f32) -> f32 {
        let version = format!("Version {} \u{B7} {:.1} MB in use", env!("CARGO_PKG_VERSION"), self.status.memory_mb);
        let r = self.card(y, 68.0, "Lumen", &version);
        self.button(RIGHT, r.y + r.h / 2.0, "Check for updates", Hit::CheckUpdate);
        y += CARD_STEP;
        let apps = format!("{} apps indexed for the launcher", self.status.apps);
        self.card(y, 68.0, "App index", &apps);
        y += CARD_STEP;
        self.card(y, 68.0, "License", "Apache License 2.0");
        y + 68.0
    }
}

impl Drop for Settings {
    fn drop(&mut self) {
        if !self.closed && !self.hwnd.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

/// Launcher plugin kind, name and one-line description for the settings list.
pub fn plugin_info(id: &str) -> (Kind, &'static str, &'static str) {
    match id {
        "apps" => (Kind::App, "Apps", "Installed apps and desktop shortcuts"),
        "folder" => (Kind::Folder, "Folders", "Browse by typing a path like C:\\ or %appdata%"),
        "files" => (Kind::File, "Files", "Search files in your folders"),
        "calculator" => (Kind::Calculator, "Calculator", "Maths, with sqrt, sin, log, pi and more"),
        "units" => (Kind::Units, "Unit converter", "10 km to mi, 72 f in c, 1 gb mb"),
        "time" => (Kind::Time, "Time and date", "Time, date, week number, Unix time"),
        "values" => (Kind::Values, "Value generator", "GUIDs, hashes, Base64, URL encoding"),
        "windows" => (Kind::Window, "Window switcher", "Jump to any open window"),
        "shell" => (Kind::Shell, "Command Prompt", "Run a command"),
        "system" => (Kind::System, "System commands", "Lock, sleep, restart, shut down"),
        "settings" => (Kind::Settings, "Windows settings", "Open settings pages and control panels"),
        "services" => (Kind::Service, "Services", "Start, stop and restart services"),
        "registry" => (Kind::Registry, "Registry", "Browse keys and values"),
        "web" => (Kind::Web, "Web search", "Type ?? then your search to use the web directly"),
        _ => (Kind::App, "Plugin", ""),
    }
}

fn open(target: &str) {
    crate::launcher::shell::execute("open", target, "", None);
}

unsafe fn create_window() -> Result<HWND> {
    let instance = GetModuleHandleW(None)?;
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wndproc),
        hInstance: instance.into(),
        hCursor: LoadCursorW(None, IDC_ARROW)?,
        hbrBackground: windows::Win32::Graphics::Gdi::CreateSolidBrush(windows::Win32::Foundation::COLORREF(colorref(BG))),
        lpszClassName: w!("LumenSettings"),
        ..Default::default()
    };
    RegisterClassExW(&class);
    let hwnd = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        w!("LumenSettings"),
        &HSTRING::from("Lumen Settings"),
        WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        W as i32,
        H as i32,
        None,
        None,
        instance,
        None,
    )?;
    // The title bar takes the rail's colour. Windows 10 has no such attribute and keeps its own.
    let caption = colorref(NAV);
    if let Err(e) = DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR, &caption as *const _ as *const _, 4) {
        crate::warn!("settings: caption colour not applied: {e}");
    }
    Ok(hwnd)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if let Some(r) = crate::app::settings_message(msg, wp, lp) {
        return r;
    }
    if msg == WM_CLOSE {
        let _ = DestroyWindow(hwnd);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

/// For `--settings-snapshot`: draws one tab of `page` into a bitmap without showing a window.
pub fn snapshot(cfg: &Config, status: Status, page: Page, tab: usize) -> Option<(u32, u32, Vec<u8>)> {
    let mut s = Settings::new(HWND::default(), cfg, status, 1.25, false);
    s.closed = true;
    s.page = page;
    s.tabs[page as usize] = tab.min(page.tabs().len().saturating_sub(1));
    s.refresh_library();
    render(&mut s)
}

/// Draws the window's current state into a 32-bit bitmap at 125%.
fn render(s: &mut Settings) -> Option<(u32, u32, Vec<u8>)> {
    use windows::Win32::Graphics::Direct2D::Common::*;
    use windows::Win32::Graphics::Direct2D::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    let (w, h) = ((W * 1.25) as u32, (H * 1.25) as u32);
    unsafe {
        let dc = CreateCompatibleDC(None);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bmp = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        let old = SelectObject(dc, bmp);
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 120.0,
            dpiY: 120.0,
            usage: D2D1_RENDER_TARGET_USAGE_GDI_COMPATIBLE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let t = s.canvas.d2d().CreateDCRenderTarget(&props).ok()?;
        t.BindDC(dc, &RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 }).ok()?;
        s.canvas.start(windows::core::Interface::cast(&t).ok()?).ok()?;
        s.draw();
        let _ = s.canvas.end();
        let _ = GdiFlush();
        let out = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize).to_vec();
        SelectObject(dc, old);
        let _ = DeleteObject(bmp);
        let _ = DeleteDC(dc);
        Some((w, h, out))
    }
}

/// Opens a file picker showing `pattern` first. `None` when cancelled.
unsafe fn pick_file(owner: HWND, title: PCWSTR, kind: PCWSTR, pattern: PCWSTR) -> Option<String> {
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, SIGDN_FILESYSPATH};
    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED); // already initialised is fine
    let d = CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
    let f = [
        COMDLG_FILTERSPEC { pszName: kind, pszSpec: pattern },
        COMDLG_FILTERSPEC { pszName: w!("All files"), pszSpec: w!("*.*") },
    ];
    let _ = d.SetFileTypes(&f);
    let _ = d.SetTitle(title);
    let _ = d.SetOptions(FOS_FORCEFILESYSTEM);
    d.Show(owner).ok()?;
    let p = d.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
    let out = p.to_string().ok();
    CoTaskMemFree(Some(p.0 as _));
    out
}

/// Name of a key a shortcut can end in, as `app::parse_hotkey` reads it.
fn key_name(key: VIRTUAL_KEY) -> Option<String> {
    Some(match key {
        VK_SPACE => "Space".into(),
        VK_RETURN => "Enter".into(),
        VK_TAB => "Tab".into(),
        VK_UP => "Up".into(),
        VK_DOWN => "Down".into(),
        VK_LEFT => "Left".into(),
        VK_RIGHT => "Right".into(),
        VK_PRIOR => "PageUp".into(),
        VK_NEXT => "PageDown".into(),
        k if (VK_F1.0..=VK_F24.0).contains(&k.0) => format!("F{}", k.0 - VK_F1.0 + 1),
        k if (b'A' as u16..=b'Z' as u16).contains(&k.0) || (b'0' as u16..=b'9' as u16).contains(&k.0) => (k.0 as u8 as char).to_string(),
        _ => return None,
    })
}

#[cfg(test)]
mod hotkey_tests {
    use super::*;

    #[test]
    fn every_recordable_key_parses_back() {
        let mut seen = 0;
        for vk in 0..=255u16 {
            let Some(name) = key_name(VIRTUAL_KEY(vk)) else { continue };
            let (mods, key) = crate::app::parse_hotkey(&format!("Ctrl+Alt+{name}")).unwrap_or_else(|| panic!("{name} does not parse"));
            assert_eq!(key, vk as u32, "{name}");
            assert_eq!(mods, MOD_CONTROL | MOD_ALT);
            seen += 1;
        }
        assert_eq!(seen, 26 + 10 + 24 + 9);
    }

    #[test]
    fn default_mic_shortcuts_are_valid_or_unset() {
        let c = crate::config::IslandConfig::default();
        assert!(crate::app::parse_hotkey(&c.mic_mute_hotkey).is_some());
        assert!(c.mic_up_hotkey.is_empty() && c.mic_down_hotkey.is_empty());
    }
}

#[cfg(test)]
mod tab_tests {
    use super::*;

    fn window() -> Settings {
        let mut cfg = Config::default();
        let skin = r"Demo\Clock\Clock.ini";
        cfg.set_skin_enabled(skin, true);
        for look in [Sit::Desktop, Sit::Maximized, Sit::Start, Sit::TaskView] {
            let mut s = Settings::new(HWND::default(), &cfg, Status::default(), 1.0, false);
            s.closed = true;
            s.look_mut(look).mode = "tinted".into();
            cfg = s.cfg.clone();
        }
        cfg.taskbar.search.mode = "acrylic".into();
        let status = Status { translucenttb: true, ..Default::default() };
        let mut s = Settings::new(HWND::default(), &cfg, status, 1.0, false);
        s.closed = true;
        s.selected = Some(skin.into());
        s.tree = vec![crate::rainmeter::Node::Dir {
            name: "Demo".into(),
            path: "Demo".into(),
            children: vec![crate::rainmeter::Node::Skin { name: "Clock".into(), rel: skin.into() }],
        }];
        s.expanded.insert("Demo".into());
        s
    }

    /// Everything clickable on the open tab, found by scrolling through all of it.
    fn hits(s: &mut Settings) -> String {
        let mut out = String::new();
        s.scroll = 0.0;
        s.scroll_target = 0.0;
        loop {
            render(s).expect("renders");
            for (_, h) in &s.regions {
                out += &format!("{h:?}\n");
            }
            let max = (s.content_h - (H - s.header_h())).max(0.0);
            if s.scroll >= max {
                return out;
            }
            s.scroll = (s.scroll + 200.0).min(max);
            s.scroll_target = s.scroll;
        }
    }

    #[test]
    fn every_setting_is_on_some_tab() {
        let mut s = window();
        let mut all = String::new();
        for (page, _, _) in PAGES {
            for tab in 0..page.tabs().len().max(1) {
                // Some cards only appear for a setting that is not the default.
                s.cfg.dock.autohide = "off".into();
                s.cfg.dock.minimize_effect = "scale".into();
                s.show(*page, tab);
                all += &hits(&mut s);
            }
        }
        let expected = "Autostart PauseInFullscreen OpenLog OpenConfig CheckUpdate \
            Module(\"clock\") Module(\"launcher\") Module(\"island\") Module(\"macnotif\") Module(\"taskbar\") \
            Theme( Backdrop( Slider(TintHue Slider(TintLight Slider(Strength \
            OpenSkins RefreshSkins ImportSkin Expand( SkinToggle( SelectSkin( MoveClock ResetClock ReloadSkin SkinGrid SkinWeb \
            Slider(ClockSize Slider(ClockOpacity Slider(ClockHue Slider(ClockSat ClockColor( Hour( \
            Hotkey(\"launcher\") Fullscreen MaxMinus MaxPlus Slider(LauncherScale Slider(AnimSpeed Animation( WebFallback Engine( \
            PluginEnabled( PluginGlobal( Keyword( \
            IslandSide( Slider(IslandScale IslandPaste IslandNudge Slider(IslandNudgeMs Slider(IslandCards Slider(IslandHistory \
            IslandFeat(\"tools\") IslandFeat(\"images\") IslandFeat(\"media\") IslandFeat(\"mic\") IslandFeat(\"launch\") IslandFeat(\"system\") IslandFeat(\"shelf\") \
            Hotkey(\"mic_mute\") Hotkey(\"mic_up\") Hotkey(\"mic_down\") IslandAnim( Slider(IslandAnimMs \
            IslandPreset( IslandTint( IslandFont( IslandTabs( IslandTabIcons IslandCoverColors IslandBg( IslandGrain IslandSheen \
            Slider(IslandOpacity Slider(IslandBlur Slider(IslandSat Slider(IslandEdge Slider(IslandRadius Slider(IslandFontSize Slider(IslandHue \
            MnTest MnTestApp(0) MnTestApp(1) MnTestApp(2) MnFullscreen MnFocus MnBlockWin MnCorner( MnMonitor( MnMode( MnOrder( \
            Slider(MnMax Slider(MnTimeout Slider(MnWidth Slider(MnGap Slider(MnMargin Slider(MnRadius Slider(MnIcon MnIconBg MnLetter \
            Slider(MnBlur Slider(MnSat Slider(MnTint MnLive \
            QuitTtb RestoreTaskbar RestartExplorer TbMode( TbColor( TbCopy( Slider(TbOpacity( Slider(TbHue( Slider(TbLight( Slider(TbFrost( \
            Module(\"dock\") Module(\"topbar\") TopBarChoice(\"autohide\" TopBarChoice(\"style\" TopBarSwitch(\"menus\") TopBarSwitch(\"search\") TopBarSwitch(\"percent\") TopBarSwitch(\"blur\") Slider(Top(Opacity) Slider(Top(Hue) Slider(Top(Light) DockChoice(\"style\" DockChoice(\"position\" DockChoice(\"autohide\" DockChoice(\"effect\" \
            DockSwitch(\"magnify\") DockSwitch(\"reserve\") DockSwitch(\"taskbar\") DockSwitch(\"start\") DockSwitch(\"search\") DockSwitch(\"tray\") DockSwitch(\"bin\") DockSwitch(\"clock\") \
            DockSwitch(\"running\") DockSwitch(\"recents\") DockSwitch(\"dots\") DockSwitch(\"labels\") DockSwitch(\"into_icon\") DockSwitch(\"click_minimizes\") DockSwitch(\"bounce\") DockSwitch(\"genie\") DockSwitch(\"blur\") DockSwitch(\"lp_labels\") DockSwitch(\"lp_animate\") LaunchpadReset Slider(Dock(PadColumns) Slider(Dock(PadRows) Slider(Dock(PadIcon) Slider(Dock(PadBlur) Slider(Dock(PadDim) \
            Slider(Dock(Size) Slider(Dock(Magnification) Slider(Dock(Spread) Slider(Dock(Speed) Slider(Dock(EffectMs) Slider(Dock(Opacity) Slider(Dock(Radius) Slider(Dock(EdgeGap) Slider(Dock(Hue) Slider(Dock(Light)";
        let missing: Vec<&str> = expected.split_whitespace().filter(|e| !all.lines().any(|h| h.starts_with(e))).collect();
        assert!(missing.is_empty(), "not reachable: {missing:?}");
    }

    #[test]
    fn apply_to_all_copies_a_look_to_its_own_kind_only() {
        let mut s = window();
        let desktop = s.look(Sit::Desktop).clone();
        s.look_mut(Sit::Search).mode = "blur".into();
        s.click(Hit::TbCopy(Sit::Search), 0.0);
        for sit in [Sit::StartMenu, Sit::Search, Sit::QuickSettings, Sit::Notifications] {
            assert_eq!(s.look(sit).mode, "blur", "{sit:?}");
        }
        assert_eq!(s.look(Sit::Desktop), &desktop);
    }

    #[test]
    fn a_page_reopens_on_its_last_tab_scrolled_to_the_top() {
        let mut s = window();
        s.click(Hit::Nav(Page::Island), 0.0);
        s.click(Hit::Tab(4), 0.0);
        s.scroll_target = 80.0;
        s.click(Hit::Nav(Page::Launcher), 0.0);
        assert_eq!((s.page, s.tab(), s.scroll_target), (Page::Launcher, 0, 0.0));
        s.click(Hit::Nav(Page::Island), 0.0);
        assert_eq!((s.page, s.tab()), (Page::Island, 4));
    }

    #[test]
    fn tabs_fit_on_one_row() {
        let mut s = window();
        for (page, _, _) in PAGES {
            s.show(*page, 0);
            render(&mut s).expect("renders");
            for (r, h) in &s.regions {
                assert!(!matches!(h, Hit::Tab(_)) || r.x + r.w <= W - 16.0, "{page:?} {h:?}");
            }
        }
    }

    #[test]
    fn every_page_button_fits_in_the_rail() {
        let mut s = window();
        render(&mut s).expect("renders");
        for (r, h) in &s.regions {
            assert!(!matches!(h, Hit::Nav(_)) || r.y + r.h <= H - 4.0, "{h:?} ends at {}", r.y + r.h);
        }
    }

    #[test]
    fn colorref_swaps_red_and_blue() {
        assert_eq!(colorref(0x0e0e10), 0x0010_0e0e);
        assert_eq!(colorref(0x123456), 0x0056_3412);
    }

    #[test]
    fn scrolled_content_never_covers_the_tabs() {
        let mut s = window();
        for (page, _, _) in PAGES {
            for tab in 0..page.tabs().len() {
                s.show(*page, tab);
                render(&mut s).expect("renders");
                let max = (s.content_h - (H - s.header_h())).max(0.0);
                let mut at = 0.0;
                while at <= max {
                    s.scroll = at;
                    s.scroll_target = at;
                    render(&mut s).expect("renders");
                    let tabs = PAGES.len()..PAGES.len() + page.tabs().len();
                    for (i, (r, _)) in s.regions[tabs].iter().enumerate() {
                        for y in [r.y + 1.0, r.y + r.h - 1.0] {
                            assert_eq!(s.hit_at(r.x + r.w / 2.0, y), Some(Hit::Tab(i)), "{page:?} scrolled {at}");
                        }
                    }
                    at += 13.0;
                }
            }
        }
    }

    #[test]
    fn pages_are_indexed_in_sidebar_order() {
        for (i, (page, _, _)) in PAGES.iter().enumerate() {
            assert_eq!(*page as usize, i);
        }
    }
}
