//! The setup window: dark, DPI aware, drawn with Direct2D. It installs or updates on a
//! worker thread and shows how far along it is.

use std::sync::Mutex;

use windows::core::{w, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Diagnostics::Debug::OutputDebugStringW;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE, VK_RETURN, VK_SPACE, VK_TAB};
use windows::Win32::UI::WindowsAndMessaging::*;

const W: f32 = 440.0;
const H: f32 = 490.0;
const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0);
const WM_STEP: u32 = WM_APP + 1;
const WM_FINISHED: u32 = WM_APP + 2;
const WM_MOUSELEAVE: u32 = 0x02A3;
const TIMER_PROGRESS: usize = 1;
const TIMER_CLOSE: usize = 2;
const FRAME_MS: u32 = 16;
/// How long the finished screen stays up after an update started by Lumen itself.
const AUTO_CLOSE_MS: u32 = 1800;
/// Share of the remaining distance the progress bar covers each frame.
const EASE: f32 = 0.12;
// The palette of design-lab/settings-lab.html: graphite theme, mono accent, sharp corners.
const BG: u32 = 0x0E0E10;
const NAV: u32 = 0x08080A;
const CARD: u32 = 0x19191C;
const HI: u32 = 0x242428;
const LINE: u32 = 0x2A2A2F;
const TX: u32 = 0xF2F2F3;
const MUT: u32 = 0xA3A3AB;
const ON_ACCENT: u32 = 0x111113;
const BUTTON_HOVER: u32 = 0xFFFFFF;
const ERROR: u32 = 0xFF7A72;
const RADIUS: f32 = 4.0;
const BUTTON_RADIUS: f32 = RADIUS * 0.7;
const LEFT: f32 = 30.0;
const CONTENT_W: f32 = W - 2.0 * LEFT;
const BODY_TOP: f32 = 164.0;
const STEP_H: f32 = 34.0;
/// What the new version brings, listed before installing.
const NOTES: [&str; 3] = ["Mac-style Dock and top bar", "Redesigned settings", "Blur for Start and notification centre"];

/// What each install step is called, and how full the bar is once it starts.
pub const STEPS: [(&str, f32); 4] = [("Closing Lumen", 0.18), ("Copying files", 0.55), ("Registering with Windows", 0.82), ("Starting Lumen", 0.95)];

#[derive(Clone, PartialEq, Debug)]
pub enum Stage {
    Ready,
    Working(usize),
    Done,
    Failed(String),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Control {
    Autostart,
    OpenWhenDone,
    Primary,
}

/// Position and size in logical pixels.
#[derive(Clone, Copy)]
struct Area {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Area {
    const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Area { x, y, w, h }
    }
    fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
    fn rect(&self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.x, top: self.y, right: self.x + self.w, bottom: self.y + self.h }
    }
}

const AUTOSTART_ROW: Area = Area::new(LEFT, 289.0, CONTENT_W, 44.0);
const OPEN_ROW: Area = Area::new(LEFT, 332.0, CONTENT_W, 44.0);
const BUTTON: Area = Area::new(LEFT, H - 68.0, CONTENT_W, 44.0);

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mark {
    Pending,
    Now,
    Ok,
}

pub struct View {
    pub stage: Stage,
    pub upgrade: bool,
    /// The installed version being replaced, when known.
    pub from: Option<String>,
    pub autostart: bool,
    pub open_when_done: bool,
    /// Started by Lumen's own updater: install at once and close afterwards.
    pub auto: bool,
    pub progress: f32,
    /// The last step that started, kept so a failure still shows how far it got.
    pub reached: usize,
    pub hover: Option<Control>,
    pub focus: Option<Control>,
}

impl View {
    pub fn new(upgrade: bool, from: Option<String>, autostart: bool, auto: bool) -> Self {
        View { stage: Stage::Ready, upgrade, from, autostart, open_when_done: true, auto, progress: 0.0, reached: 0, hover: None, focus: None }
    }

    /// The controls on screen, in Tab order.
    pub fn controls(&self) -> &'static [Control] {
        match self.stage {
            Stage::Ready => &[Control::Autostart, Control::OpenWhenDone, Control::Primary],
            Stage::Working(_) => &[],
            Stage::Done if self.auto => &[],
            Stage::Done | Stage::Failed(_) => &[Control::Primary],
        }
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<Control> {
        self.controls().iter().copied().find(|c| area(*c).contains(x, y))
    }

    pub fn next_focus(&self) -> Option<Control> {
        let all = self.controls();
        let next = self.focus.and_then(|f| all.iter().position(|c| *c == f)).map_or(0, |i| i + 1);
        all.get(next % all.len().max(1)).copied()
    }

    pub fn subtitle(&self) -> String {
        let to = crate::VERSION;
        match (&self.stage, &self.from) {
            (Stage::Failed(error), _) => error.clone(),
            (Stage::Working(step), _) => format!("{}\u{2026}", STEPS.get(*step).map_or("Working", |s| s.0)),
            (Stage::Ready, Some(from)) if from != to => format!("{from} \u{2192} {to}"),
            (Stage::Ready, Some(_)) => format!("Reinstall version {to}"),
            _ => format!("Version {to}"),
        }
    }

    pub fn title(&self) -> &'static str {
        match (&self.stage, self.upgrade) {
            (Stage::Ready, true) => "Update Lumen",
            (Stage::Ready, false) => "Install Lumen",
            (Stage::Working(_), true) => "Updating",
            (Stage::Working(_), false) => "Installing",
            (Stage::Done, true) => "Lumen is up to date",
            (Stage::Done, false) => "Lumen is installed",
            (Stage::Failed(_), _) => "Setup couldn\u{2019}t finish",
        }
    }

    fn button_label(&self) -> &'static str {
        match self.stage {
            Stage::Failed(_) => "Try again",
            Stage::Done if self.open_when_done => "Open Lumen",
            Stage::Done => "Done",
            Stage::Working(_) if self.upgrade => "Updating\u{2026}",
            Stage::Working(_) => "Installing\u{2026}",
            Stage::Ready if self.upgrade => "Update",
            Stage::Ready => "Install",
        }
    }

    pub fn mark(&self, step: usize) -> Mark {
        match self.stage {
            Stage::Done => Mark::Ok,
            Stage::Working(now) if step == now => Mark::Now,
            Stage::Working(now) if step < now => Mark::Ok,
            Stage::Failed(_) if step < self.reached => Mark::Ok,
            _ => Mark::Pending,
        }
    }
}

fn area(c: Control) -> Area {
    match c {
        Control::Autostart => AUTOSTART_ROW,
        Control::OpenWhenDone => OPEN_ROW,
        Control::Primary => BUTTON,
    }
}

struct Painter {
    target: ID2D1DCRenderTarget,
    write: IDWriteFactory,
}

impl Painter {
    unsafe fn new() -> Result<Self> {
        let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        Ok(Painter { target: factory.CreateDCRenderTarget(&props)?, write: DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? })
    }

    unsafe fn brush(&self, hex: u32, alpha: f32) -> Result<ID2D1SolidColorBrush> {
        self.target.CreateSolidColorBrush(&color(hex, alpha), None)
    }

    unsafe fn fill(&self, a: Area, radius: f32, hex: u32, alpha: f32) -> Result<()> {
        self.target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: a.rect(), radiusX: radius, radiusY: radius }, &self.brush(hex, alpha)?);
        Ok(())
    }

    unsafe fn ring(&self, a: Area, radius: f32) -> Result<()> {
        let outer = Area::new(a.x - 3.0, a.y - 3.0, a.w + 6.0, a.h + 6.0);
        let rr = D2D1_ROUNDED_RECT { rect: outer.rect(), radiusX: radius + 3.0, radiusY: radius + 3.0 };
        self.target.DrawRoundedRectangle(&rr, &self.brush(TX, 0.85)?, 1.5, None);
        Ok(())
    }

    unsafe fn dot(&self, x: f32, y: f32, r: f32, hex: u32, alpha: f32) -> Result<()> {
        self.target.FillEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x, y }, radiusX: r, radiusY: r }, &self.brush(hex, alpha)?);
        Ok(())
    }

    unsafe fn circle(&self, x: f32, y: f32, r: f32, width: f32, hex: u32) -> Result<()> {
        self.target.DrawEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x, y }, radiusX: r, radiusY: r }, &self.brush(hex, 1.0)?, width, None);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn text(&self, text: &str, a: Area, size: f32, weight: DWRITE_FONT_WEIGHT, hex: u32, align: DWRITE_TEXT_ALIGNMENT) -> Result<()> {
        let format = self.write.CreateTextFormat(w!("Segoe UI Variable Text"), None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us"))?;
        format.SetTextAlignment(align)?;
        format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let wide: Vec<u16> = text.encode_utf16().collect();
        self.target.DrawText(&wide, &format, &a.rect(), &self.brush(hex, 1.0)?, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        Ok(())
    }

    /// The orb on its black tile, Lumen's icon.
    unsafe fn logo(&self, x: f32, y: f32) -> Result<()> {
        self.fill(Area::new(x, y, 64.0, 64.0), 18.0, 0x000000, 1.0)?;
        self.dot(x + 32.0, y + 32.0, 12.0, 0xFFFFFF, 1.0)
    }

    /// A flat row between hairlines with a square switch.
    unsafe fn toggle_row(&self, v: &View, c: Control, label: &str, on: bool) -> Result<()> {
        let a = area(c);
        if v.hover == Some(c) {
            self.fill(a, 0.0, CARD, 1.0)?;
        }
        self.fill(Area::new(a.x, a.y, a.w, 1.0), 0.0, LINE, 1.0)?;
        self.fill(Area::new(a.x, a.y + a.h - 1.0, a.w, 1.0), 0.0, LINE, 1.0)?;
        self.text(label, Area::new(a.x + 4.0, a.y, a.w - 60.0, a.h), 14.0, DWRITE_FONT_WEIGHT_NORMAL, TX, DWRITE_TEXT_ALIGNMENT_LEADING)?;
        let track = Area::new(a.x + a.w - 50.0, a.y + 9.0, 46.0, 26.0);
        self.fill(track, 6.0, if on { TX } else { HI }, 1.0)?;
        let knob = Area::new(track.x + if on { 24.0 } else { 4.0 }, track.y + 4.0, 18.0, 18.0);
        self.fill(knob, 3.0, if on { ON_ACCENT } else { MUT }, 1.0)?;
        if v.focus == Some(c) {
            self.ring(a, RADIUS)?;
        }
        Ok(())
    }

    unsafe fn button(&self, v: &View) -> Result<()> {
        let alpha = if matches!(v.stage, Stage::Working(_)) { 0.5 } else { 1.0 };
        let fill = if v.hover == Some(Control::Primary) { BUTTON_HOVER } else { TX };
        self.fill(BUTTON, BUTTON_RADIUS, fill, alpha)?;
        self.text(v.button_label(), BUTTON, 14.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, ON_ACCENT, DWRITE_TEXT_ALIGNMENT_CENTER)?;
        if v.focus == Some(Control::Primary) {
            self.ring(BUTTON, BUTTON_RADIUS)?;
        }
        Ok(())
    }

    unsafe fn notes(&self, v: &View) -> Result<()> {
        let normal = DWRITE_FONT_WEIGHT_NORMAL;
        let lead = DWRITE_TEXT_ALIGNMENT_LEADING;
        self.fill(Area::new(LEFT, BODY_TOP, CONTENT_W, 111.0), RADIUS, CARD, 1.0)?;
        let heading = if v.upgrade { "What\u{2019}s new" } else { "What\u{2019}s inside" };
        self.text(heading, Area::new(LEFT + 16.0, BODY_TOP + 12.0, CONTENT_W - 32.0, 20.0), 14.0, normal, TX, lead)?;
        for (i, note) in NOTES.iter().enumerate() {
            let y = BODY_TOP + 38.0 + 20.0 * i as f32;
            self.dot(LEFT + 24.0, y + 11.0, 2.5, MUT, 1.0)?;
            self.text(note, Area::new(LEFT + 34.0, y, CONTENT_W - 50.0, 20.0), 14.0, normal, MUT, lead)?;
        }
        Ok(())
    }

    /// The progress bar and the list of steps under it.
    unsafe fn steps(&self, v: &View) -> Result<()> {
        let full = if v.stage == Stage::Done { 1.0 } else { v.progress };
        self.fill(Area::new(LEFT, BODY_TOP, CONTENT_W, 8.0), 4.0, HI, 1.0)?;
        if full > 0.0 {
            self.fill(Area::new(LEFT, BODY_TOP, (CONTENT_W * full).max(8.0), 8.0), 4.0, TX, 1.0)?;
        }
        let top = BODY_TOP + 22.0;
        for (i, (label, _)) in STEPS.iter().enumerate() {
            let y = top + STEP_H * i as f32;
            let (x, cy) = (LEFT + 6.0, y + STEP_H / 2.0);
            let mark = v.mark(i);
            if i + 1 < STEPS.len() {
                let rail = if mark == Mark::Ok { TX } else { LINE };
                self.fill(Area::new(x - 1.0, y + 23.0, 2.0, 22.0), 0.0, rail, 1.0)?;
            }
            // Over the connector from the row above, which would otherwise cross the dot.
            match mark {
                Mark::Ok => self.dot(x, cy, 6.0, TX, 1.0)?,
                Mark::Now => {
                    self.dot(x, cy, 6.0, BG, 1.0)?;
                    self.circle(x, cy, 4.5, 3.0, TX)?;
                }
                Mark::Pending => {
                    self.dot(x, cy, 6.0, BG, 1.0)?;
                    self.circle(x, cy, 5.0, 2.0, LINE)?;
                }
            }
            let hex = if mark == Mark::Pending { MUT } else { TX };
            self.text(label, Area::new(LEFT + 24.0, y, CONTENT_W - 24.0, STEP_H), 14.0, DWRITE_FONT_WEIGHT_NORMAL, hex, DWRITE_TEXT_ALIGNMENT_LEADING)?;
        }
        Ok(())
    }

    unsafe fn body(&self, v: &View) -> Result<()> {
        let centre = DWRITE_TEXT_ALIGNMENT_CENTER;
        let normal = DWRITE_FONT_WEIGHT_NORMAL;
        self.logo((W - 64.0) / 2.0, 26.0)?;
        let title = if matches!(v.stage, Stage::Failed(_)) { ERROR } else { TX };
        self.text(v.title(), Area::new(0.0, 98.0, W, 32.0), 22.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, title, centre)?;
        let subtitle = v.subtitle();
        // A long error wraps onto a second line.
        let height = if subtitle.chars().count() > 55 { 34.0 } else { 20.0 };
        self.text(&subtitle, Area::new(LEFT, 130.0, CONTENT_W, height), 14.0, normal, MUT, centre)?;
        if v.stage != Stage::Ready {
            self.steps(v)?;
            return if v.stage == Stage::Done && v.auto { Ok(()) } else { self.button(v) };
        }
        self.notes(v)?;
        self.toggle_row(v, Control::Autostart, "Start with Windows", v.autostart)?;
        self.toggle_row(v, Control::OpenWhenDone, "Open Lumen when finished", v.open_when_done)?;
        if v.upgrade {
            self.text("Your settings are kept.", Area::new(LEFT, BUTTON.y - 30.0, CONTENT_W, 20.0), 14.0, normal, MUT, centre)?;
        } else {
            self.text("No administrator rights needed.", Area::new(LEFT, BUTTON.y - 30.0, CONTENT_W, 20.0), 14.0, normal, MUT, centre)?;
        }
        self.button(v)
    }

    unsafe fn draw(&self, v: &View, hdc: HDC, width: i32, height: i32, scale: f32) -> Result<()> {
        self.target.BindDC(hdc, &RECT { left: 0, top: 0, right: width, bottom: height })?;
        self.target.SetDpi(96.0 * scale, 96.0 * scale);
        self.target.BeginDraw();
        self.target.Clear(Some(&color(BG, 1.0)));
        let drawn = self.body(v);
        self.target.EndDraw(None, None)?;
        drawn
    }
}

fn color(hex: u32, a: f32) -> D2D1_COLOR_F {
    let c = |shift: u32| ((hex >> shift) & 0xFF) as f32 / 255.0;
    D2D1_COLOR_F { r: c(16), g: c(8), b: c(0), a }
}

struct Window {
    view: View,
    painter: Painter,
}

thread_local! {
    static WINDOW: std::cell::RefCell<Option<Window>> = const { std::cell::RefCell::new(None) };
}

/// The worker thread's outcome, picked up on `WM_FINISHED`.
static OUTCOME: Mutex<Option<std::result::Result<(), String>>> = Mutex::new(None);

fn with<T>(f: impl FnOnce(&mut Window) -> T) -> Option<T> {
    // try_borrow: Windows can call the window procedure again from inside a call made while borrowed.
    WINDOW.with(|w| w.try_borrow_mut().ok()?.as_mut().map(f))
}

pub unsafe fn run(view: View) -> Result<()> {
    let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    let auto = view.auto;
    WINDOW.with(|w| Painter::new().map(|painter| *w.borrow_mut() = Some(Window { view, painter })))?;
    let instance = GetModuleHandleW(None)?;
    let class = w!("LumenSetupWindow");
    let wc = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: instance.into(), lpszClassName: class, hCursor: LoadCursorW(None, IDC_ARROW)?, ..Default::default() };
    RegisterClassW(&wc);
    let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), class, w!("Lumen Setup"), STYLE, 0, 0, 0, 0, None, None, instance, None)?;
    place(hwnd);
    let dark = BOOL(1);
    // A COLORREF is 0x00BBGGRR.
    let caption = COLORREF(NAV.swap_bytes() >> 8);
    // Both attributes are cosmetic and missing on older Windows, so their failure is not reported.
    let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const _, std::mem::size_of::<BOOL>() as u32);
    let _ = DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR, &caption as *const _ as *const _, std::mem::size_of::<COLORREF>() as u32);
    let _ = ShowWindow(hwnd, SW_SHOW);
    if auto {
        start(hwnd);
    }
    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    Ok(())
}

/// Size the window for its monitor's scaling and center it on the work area.
unsafe fn place(hwnd: HWND) {
    let dpi = GetDpiForWindow(hwnd).max(96);
    let scale = dpi as f32 / 96.0;
    let mut r = RECT { left: 0, top: 0, right: (W * scale).round() as i32, bottom: (H * scale).round() as i32 };
    let _ = AdjustWindowRectExForDpi(&mut r, STYLE, false, WINDOW_EX_STYLE(0), dpi);
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let mut work = RECT::default();
    let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut work as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    let _ = SetWindowPos(hwnd, None, (work.left + work.right - w) / 2, (work.top + work.bottom - h) / 2, w, h, SWP_NOZORDER);
}

unsafe fn redraw(hwnd: HWND) {
    let _ = InvalidateRect(hwnd, None, false);
}

/// Install on a worker thread so the window keeps painting.
unsafe fn start(hwnd: HWND) {
    let Some(autostart) = with(|w| {
        w.view.stage = Stage::Working(0);
        w.view.progress = 0.0;
        w.view.reached = 0;
        w.view.focus = None;
        // An update started by Lumen leaves "start with Windows" as the person had it.
        (!w.view.auto).then_some(w.view.autostart)
    }) else {
        return;
    };
    SetTimer(hwnd, TIMER_PROGRESS, FRAME_MS, None);
    redraw(hwnd);
    let target = hwnd.0 as isize;
    std::thread::spawn(move || {
        let post = |msg: u32, value: usize| {
            // Fails only if the window is already gone, and then nobody needs the message.
            let _ = PostMessageW(HWND(target as *mut _), msg, WPARAM(value), LPARAM(0));
        };
        let result = crate::do_install(autostart, &|step| post(WM_STEP, step));
        *OUTCOME.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
        post(WM_FINISHED, 0);
    });
}

unsafe fn finish(hwnd: HWND) {
    let result = OUTCOME.lock().unwrap_or_else(|e| e.into_inner()).take();
    let _ = KillTimer(hwnd, TIMER_PROGRESS);
    let auto = with(|w| {
        w.view.stage = match result {
            Some(Ok(())) => Stage::Done,
            Some(Err(e)) => Stage::Failed(e),
            None => Stage::Failed("The installer stopped unexpectedly.".into()),
        };
        w.view.auto && w.view.stage == Stage::Done
    });
    if auto == Some(true) {
        SetTimer(hwnd, TIMER_CLOSE, AUTO_CLOSE_MS, None);
    }
    redraw(hwnd);
}

unsafe fn activate(hwnd: HWND, control: Control) {
    let Some(stage) = with(|w| {
        match control {
            Control::Autostart => w.view.autostart = !w.view.autostart,
            Control::OpenWhenDone => w.view.open_when_done = !w.view.open_when_done,
            Control::Primary => {}
        }
        w.view.stage.clone()
    }) else {
        return;
    };
    match (control, stage) {
        (Control::Primary, Stage::Ready | Stage::Failed(_)) => start(hwnd),
        (Control::Primary, Stage::Done) => {
            if with(|w| w.view.open_when_done) == Some(true) {
                crate::open_settings();
            }
            let _ = DestroyWindow(hwnd);
        }
        _ => redraw(hwnd),
    }
}

/// Mouse position in logical pixels.
unsafe fn logical(hwnd: HWND, lp: LPARAM) -> (f32, f32) {
    let scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
    ((lp.0 & 0xFFFF) as i16 as f32 / scale, ((lp.0 >> 16) & 0xFFFF) as i16 as f32 / scale)
}

unsafe fn paint(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let dc = BeginPaint(hwnd, &mut ps);
    let mut client = RECT::default();
    let _ = GetClientRect(hwnd, &mut client);
    let scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
    if let Some(Err(e)) = with(|w| w.painter.draw(&w.view, dc, client.right, client.bottom, scale)) {
        OutputDebugStringW(PCWSTR(HSTRING::from(format!("Lumen Setup draw: {e}\n")).as_ptr()));
    }
    let _ = EndPaint(hwnd, &ps);
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => paint(hwnd),
        WM_ERASEBKGND => return LRESULT(1),
        WM_MOUSEMOVE => {
            let (x, y) = logical(hwnd, lp);
            let mut track = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            let _ = TrackMouseEvent(&mut track);
            let changed = with(|w| {
                let hover = w.view.hit(x, y);
                std::mem::replace(&mut w.view.hover, hover) != hover
            });
            if changed == Some(true) {
                redraw(hwnd);
            }
        }
        WM_MOUSELEAVE => {
            with(|w| w.view.hover = None);
            redraw(hwnd);
        }
        WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == HTCLIENT && with(|w| w.view.hover.is_some()) == Some(true) => {
            if let Ok(hand) = LoadCursorW(None, IDC_HAND) {
                SetCursor(hand);
                return LRESULT(1);
            }
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_LBUTTONUP => {
            let (x, y) = logical(hwnd, lp);
            if let Some(Some(control)) = with(|w| w.view.hit(x, y)) {
                with(|w| w.view.focus = None);
                activate(hwnd, control);
            }
        }
        WM_KEYDOWN => {
            let key = wp.0 as u16;
            if key == VK_TAB.0 {
                with(|w| w.view.focus = w.view.next_focus());
                redraw(hwnd);
            } else if key == VK_SPACE.0 {
                if let Some(Some(control)) = with(|w| w.view.focus) {
                    activate(hwnd, control);
                }
            } else if key == VK_RETURN.0 {
                let control = with(|w| w.view.focus.or_else(|| w.view.controls().contains(&Control::Primary).then_some(Control::Primary)));
                if let Some(Some(control)) = control {
                    activate(hwnd, control);
                }
            } else if key == VK_ESCAPE.0 {
                let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        WM_TIMER if wp.0 == TIMER_PROGRESS => {
            with(|w| {
                if let Stage::Working(step) = w.view.stage {
                    let target = STEPS.get(step).map_or(1.0, |s| s.1);
                    w.view.progress += (target - w.view.progress) * EASE;
                }
            });
            redraw(hwnd);
        }
        WM_TIMER if wp.0 == TIMER_CLOSE => {
            let _ = DestroyWindow(hwnd);
        }
        WM_STEP => {
            with(|w| {
                w.view.stage = Stage::Working(wp.0);
                w.view.reached = wp.0;
            });
            redraw(hwnd);
        }
        WM_FINISHED => finish(hwnd),
        // Closing half way through would leave a broken install.
        WM_CLOSE if with(|w| matches!(w.view.stage, Stage::Working(_))) == Some(true) => {}
        WM_DPICHANGED => {
            let r = &*(lp.0 as *const RECT);
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            redraw(hwnd);
        }
        WM_DESTROY => PostQuitMessage(0),
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

/// Render one screen to a 32-bit BMP without showing a window.
pub unsafe fn snapshot(view: &View, scale: f32, path: &std::path::Path) -> std::result::Result<(), String> {
    let painter = Painter::new().map_err(|e| e.to_string())?;
    let (w, h) = ((W * scale).round() as i32, (H * scale).round() as i32);
    let info = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
    let dc = CreateCompatibleDC(None);
    let mut bits = std::ptr::null_mut();
    let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, None, 0).map_err(|e| e.to_string())?;
    let old = SelectObject(dc, bitmap);
    let drawn = painter.draw(view, dc, w, h, scale).map_err(|e| e.to_string());
    let pixels = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize);
    let mut file = Vec::with_capacity(54 + pixels.len());
    file.extend_from_slice(b"BM");
    file.extend_from_slice(&(54 + pixels.len() as u32).to_le_bytes());
    file.extend_from_slice(&[0; 4]);
    file.extend_from_slice(&54u32.to_le_bytes());
    file.extend_from_slice(&40u32.to_le_bytes());
    file.extend_from_slice(&w.to_le_bytes());
    file.extend_from_slice(&(-h).to_le_bytes());
    file.extend_from_slice(&1u16.to_le_bytes());
    file.extend_from_slice(&32u16.to_le_bytes());
    file.extend_from_slice(&[0; 24]);
    file.extend_from_slice(pixels);
    SelectObject(dc, old);
    let _ = DeleteObject(bitmap);
    let _ = DeleteDC(dc);
    drawn?;
    std::fs::write(path, file).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upgrade_view() -> View {
        View::new(true, Some("0.0.1".into()), false, false)
    }

    #[test]
    fn subtitle_names_both_versions() {
        let mut v = upgrade_view();
        assert_eq!(v.subtitle(), format!("0.0.1 \u{2192} {}", crate::VERSION));
        v.from = Some(crate::VERSION.into());
        assert_eq!(v.subtitle(), format!("Reinstall version {}", crate::VERSION));
        v.from = None;
        assert_eq!(v.subtitle(), format!("Version {}", crate::VERSION));
        v.stage = Stage::Working(1);
        assert_eq!(v.subtitle(), "Copying files\u{2026}");
        v.stage = Stage::Failed("denied".into());
        assert_eq!(v.subtitle(), "denied");
    }

    #[test]
    fn steps_show_how_far_the_install_got() {
        let mut v = upgrade_view();
        v.stage = Stage::Working(1);
        assert_eq!([v.mark(0), v.mark(1), v.mark(2)], [Mark::Ok, Mark::Now, Mark::Pending]);
        v.stage = Stage::Failed("x".into());
        v.reached = 1;
        assert_eq!([v.mark(0), v.mark(1)], [Mark::Ok, Mark::Pending]);
        v.stage = Stage::Done;
        assert_eq!(v.mark(3), Mark::Ok);
    }

    #[test]
    fn only_controls_on_screen_can_be_clicked() {
        let mut v = upgrade_view();
        let (x, y) = (AUTOSTART_ROW.x + 5.0, AUTOSTART_ROW.y + 5.0);
        assert_eq!(v.hit(x, y), Some(Control::Autostart));
        assert_eq!(v.hit(1.0, 1.0), None);
        v.stage = Stage::Working(1);
        assert_eq!(v.hit(BUTTON.x + 5.0, BUTTON.y + 5.0), None);
        v.stage = Stage::Done;
        assert_eq!(v.hit(x, y), None);
        assert_eq!(v.hit(BUTTON.x + 5.0, BUTTON.y + 5.0), Some(Control::Primary));
        v.auto = true;
        assert_eq!(v.hit(BUTTON.x + 5.0, BUTTON.y + 5.0), None);
    }

    #[test]
    fn tab_cycles_through_the_controls() {
        let mut v = upgrade_view();
        let mut seen = Vec::new();
        for _ in 0..4 {
            v.focus = v.next_focus();
            seen.push(v.focus.unwrap());
        }
        assert_eq!(seen, [Control::Autostart, Control::OpenWhenDone, Control::Primary, Control::Autostart]);
        v.stage = Stage::Working(0);
        assert_eq!(v.next_focus(), None);
    }

    #[test]
    fn button_says_what_it_will_do() {
        let mut v = upgrade_view();
        assert_eq!(v.button_label(), "Update");
        v.upgrade = false;
        assert_eq!(v.button_label(), "Install");
        v.stage = Stage::Failed("x".into());
        assert_eq!(v.button_label(), "Try again");
        v.stage = Stage::Done;
        assert_eq!(v.button_label(), "Open Lumen");
        v.open_when_done = false;
        assert_eq!(v.button_label(), "Done");
    }
}
