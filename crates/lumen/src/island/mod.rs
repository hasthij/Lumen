//! Island: an edge-docked, hidden-by-default pill that grows into a panel with the clipboard
//! history and a media player. One layered window, redrawn only while it moves or changes.
//! The module is created and dropped by the app, so it costs nothing while turned off.

pub(crate) mod clip;
pub(crate) use clip::drag_copy;
pub(crate) mod media;
pub(crate) mod mixer;
mod sysperf;

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::{w, Result, PCWSTR};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::DataExchange::{AddClipboardFormatListener, GetClipboardSequenceNumber, RemoveClipboardFormatListener};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SendInput, SetCapture, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    VIRTUAL_KEY, VK_CONTROL, VK_LBUTTON, VK_V,
};

/// Ctrl+V to whatever app has focus (the island never takes focus).
/// Runs on a short delay off the UI thread so the click finishes and the clipboard settles first;
/// keys carry scan codes because many apps ignore virtual-key-only input.
fn send_paste() {
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(90));
        let key = |vk: VIRTUAL_KEY, scan: u16, up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() }, ..Default::default() },
            },
        };
        let seq = [key(VK_CONTROL, 0x1D, false), key(VK_V, 0x2F, false), key(VK_V, 0x2F, true), key(VK_CONTROL, 0x1D, true)];
        unsafe { SendInput(&seq, std::mem::size_of::<INPUT>() as i32) };
    });
}
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, ShellExecuteW, HDROP, SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::IslandConfig;

const WM_MEDIA: u32 = WM_APP + 1;
const WM_FRAME: u32 = WM_APP + 2;
static PACER: crate::pacer::Pacer = crate::pacer::Pacer::new();
/// File-picker result (shelf?, paths), handed back from the dialog thread via WM_PICKED.
const WM_PICKED: u32 = WM_APP + 3;
static PICKED: std::sync::Mutex<Option<(bool, Vec<String>)>> = std::sync::Mutex::new(None);
static PICKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Brightness read back from the DDC/CI thread (WM_BRI); setter queue + busy flag (DDC/CI is slow).
const WM_BRI: u32 = WM_APP + 4;
static BRI_READ: std::sync::Mutex<Option<Vec<Option<f32>>>> = std::sync::Mutex::new(None);
static BRI_SET: std::sync::Mutex<Option<(usize, f32)>> = std::sync::Mutex::new(None);
static BRI_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Installed apps (name, path to add) for the Launch picker, scanned off the UI thread (WM_APPS).
const WM_APPS: u32 = WM_APP + 5;
static APPS: std::sync::Mutex<Option<Vec<(String, String)>>> = std::sync::Mutex::new(None);
const PICK_Y: f32 = 96.0;
const PICK_H: f32 = 40.0;

fn scan_apps(hwnd: HWND) {
    let h = hwnd.0 as isize;
    std::thread::spawn(move || unsafe {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let v = crate::launcher::apps::scan().into_iter().map(|a| (a.name, a.path.unwrap_or(a.launch))).collect();
        *APPS.lock().unwrap_or_else(|e| e.into_inner()) = Some(v);
        let _ = PostMessageW(HWND(h as *mut _), WM_APPS, WPARAM(0), LPARAM(0));
    });
}

fn read_brightness(hwnd: HWND) {
    let h = hwnd.0 as isize;
    std::thread::spawn(move || unsafe {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let v = mixer::brightness_all();
        *BRI_READ.lock().unwrap_or_else(|e| e.into_inner()) = Some(v);
        let _ = PostMessageW(HWND(h as *mut _), WM_BRI, WPARAM(0), LPARAM(0));
    });
}

/// Mixer snapshot (apps, master, mic, devices) sampled off the UI thread (WM_MIX); busy flag skips overlapping polls.
const WM_MIX: u32 = WM_APP + 6;
static MIX: std::sync::Mutex<Option<MixSnap>> = std::sync::Mutex::new(None);
/// Bumped when Lumen changes the mic: a poll that started earlier must not bring the old mute state back.
static MIC_GEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

struct MixSnap {
    apps: Vec<mixer::Chan>,
    master: Option<(f32, bool)>,
    mic: Option<(f32, bool)>,
    mic_gen: u32,
    outs: Vec<mixer::Dev>,
    ins: Vec<mixer::Dev>,
}
static MIX_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// False when a poll is still running, so nothing was started.
fn sample_mix_async(hwnd: HWND, pins: Vec<String>, with_mic: bool) -> bool {
    if MIX_BUSY.swap(true, Ordering::AcqRel) {
        return false;
    }
    let h = hwnd.0 as isize;
    std::thread::spawn(move || unsafe {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mic_gen = MIC_GEN.load(Ordering::Acquire);
        let mic = if with_mic { mixer::mic() } else { None };
        let ins = if with_mic { mixer::inputs() } else { Vec::new() };
        let snap = MixSnap { apps: mixer::apps(&pins), master: mixer::master(), mic, mic_gen, outs: mixer::outputs(), ins };
        *MIX.lock().unwrap_or_else(|e| e.into_inner()) = Some(snap);
        MIX_BUSY.store(false, Ordering::Release);
        let _ = PostMessageW(HWND(h as *mut _), WM_MIX, WPARAM(0), LPARAM(0));
    });
    true
}

/// The default audio device was switched (or that failed): read the mixer again.
const WM_DEV: u32 = WM_APP + 7;

fn switch_device_async(hwnd: HWND, id: String) {
    let h = hwnd.0 as isize;
    std::thread::spawn(move || unsafe {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        mixer::set_default(&id);
        let _ = PostMessageW(HWND(h as *mut _), WM_DEV, WPARAM(0), LPARAM(0));
    });
}

/// Pin candidates for the mixer "+": every app with an audio session, listed off the UI thread (WM_APPS).
fn scan_sessions(hwnd: HWND) {
    let h = hwnd.0 as isize;
    std::thread::spawn(move || unsafe {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        *APPS.lock().unwrap_or_else(|e| e.into_inner()) = Some(mixer::sessions());
        let _ = PostMessageW(HWND(h as *mut _), WM_APPS, WPARAM(0), LPARAM(0));
    });
}

/// Queues an absolute brightness for monitor `i`; one worker drains the latest value so drags never pile up.
fn push_brightness(i: usize, v: f32) {
    *BRI_SET.lock().unwrap_or_else(|e| e.into_inner()) = Some((i, v));
    if BRI_BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(move || {
        unsafe {
            use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        drain_brightness()
    });
}

fn drain_brightness() {
    loop {
        let next = BRI_SET.lock().unwrap_or_else(|e| e.into_inner()).take();
        match next {
            Some((i, v)) => {
                mixer::brightness(i, Some(v));
            }
            None => {
                BRI_BUSY.store(false, Ordering::Release);
                // A value queued between take() and store() would be stranded: reclaim it.
                if BRI_SET.lock().unwrap_or_else(|e| e.into_inner()).is_none() || BRI_BUSY.swap(true, Ordering::AcqRel) {
                    return;
                }
            }
        }
    }
}
const T_TICK: usize = 1;
const T_CLIP: usize = 2;

// Design units (scaled by DPI x the user's scale).
// Content box: wide and short on the top edge, narrow and tall on the sides. Same for both tabs.
const TOP_BOX: (f32, f32) = (900.0, 270.0);
const TOP_MIN_W: f32 = 450.0; // top dock width of a player unless its text needs more
const TOP_MAX_W: f32 = 640.0; // long titles grow the bar up to here, then ellipsize
const SIDE_BOX: (f32, f32) = (360.0, 600.0);
const F: f32 = 14.0; // fillet margin along the docked edge
const PEEK: f32 = 0.28;
/// Enough for the mark to read over a plain window when the panels are nearly clear.
const ORB_MIN_ALPHA: f32 = 0.42;
const PEEK_EXT: f32 = 42.0;
const PEEK_HH: f32 = 21.0;
// Clock pill, drawn at PILL_SCALE: long side along the docked edge.
const PILL_EXT: f32 = 34.0;
const PILL_HH: f32 = 110.0;
const PILL_SCALE: f32 = 0.84;
// How often the windows under the pill are checked, to retake its blurred backdrop.
const PILL_LOOK: Duration = Duration::from_millis(500);
// Tiles for other media sessions: side by side on the top edge, stacked on the sides.
const MAX_TILES: usize = 3;
const TILE_W: f32 = 200.0; // top dock
const TILE_H: f32 = 72.0; // side docks
const TILE_GAP: f32 = 14.0;
const SIDE_TILES_Y: f32 = 452.0;
// Several playing sessions share the panel: equal players side by side (top) or stacked, compact (sides).
const MAX_PLAYERS: usize = 3;
const MULTI_W: f32 = 560.0; // top dock, per player when more than one
const MULTI_H: f32 = 172.0; // side docks, per player when more than one
const MULTI_Y: f32 = 58.0;
// Tuned list/button metrics (design units).
// Clipboard cards: one row on the top edge, two columns on the side docks; the settings pick how many show.
const CLIP_BOX: (f32, f32) = (1080.0, 270.0);
const CLIP_GAP: f32 = 12.0;
const CLIP_R: f32 = 15.0;
const CLIP_FOOT: f32 = 30.0; // strip with kind and age under each preview
const CLIP_BTN: f32 = 26.0;
const CLIP_BOTTOM: f32 = 22.0; // room for the scroll bar under the cards
/// Longest side of a cached image preview, without holding full screenshots. Grows with the card, up to `THUMB_MAX`.
const THUMB_PX: f32 = 480.0;
const THUMB_MAX: f32 = 1280.0;
/// Cached icons and previews at `THUMB_PX`; bigger previews lower the count so the memory stays the same.
const ICON_CACHE: f32 = 300.0;
/// How fast the clipboard glides to where it was scrolled (critically damped, rad/s).
const SCROLL_OMEGA: f32 = 18.0;
const BTN: f32 = 40.0;
const BTN_R: f32 = 7.0;

const PAD: f32 = 26.0;
/// Sound tab geometry: track top, column width/gap, mute button size, brightness pill width.
const SND_Y: f32 = 88.0;
/// Height the device row adds to the Sound tab on the top dock, so the faders keep their size.
const DEV_ROW: f32 = 24.0;
/// Device dropdowns: gap between the two, list row height, list padding, narrowest list.
const DEV_GAP: f32 = 8.0;
const DEV_H: f32 = 32.0;
const DEV_PAD: f32 = 6.0;
const DEV_LIST_W: f32 = 280.0;
const COL_W: f32 = 56.0;
const COL_GAP: f32 = 6.0;
const MUTE_D: f32 = 28.0;
/// Mute button inside its column; the colour button follows it.
const MUTE_X: f32 = (COL_W - MUTE_D - TINT_W - 1.0) / 2.0;
/// Brightness left in the colour dot of a muted slider.
const TINT_MUTED: f32 = 0.42;
/// Colour button next to the mute button.
const TINT_W: f32 = 20.0;
/// Colour picker: outer size, then the shade square, hue strip and reset button inside it (x, y, w, h).
const TINT_BOX: (f32, f32) = (208.0, 168.0);
const TINT_FIELD: (f32, f32, f32, f32) = (10.0, 10.0, 188.0, 98.0);
const TINT_HUE: (f32, f32, f32, f32) = (10.0, 117.0, 188.0, 14.0);
const TINT_RESET: (f32, f32, f32, f32) = (140.0, 139.0, 58.0, 21.0);
/// Soft edge around an app icon on its slider: (distance, opacity of one stamp), outermost first.
const ICON_GLOW: [(f32, f32); 4] = [(4.0, 0.03), (3.0, 0.05), (2.0, 0.08), (1.0, 0.13)];
/// How far that edge moves from the slider's own colour towards its glyph colour.
const GLOW_SHADE: f32 = 0.5;
/// How solid a slider's fill is, and while it is muted.
const FILL_A: f32 = 0.92;
const FILL_MUTED_A: f32 = 0.35;
const BRI_W: f32 = 64.0;
const BRI_GAP: f32 = 10.0;
const TAB_GAP: f32 = 4.0;
/// Mixer id of the microphone column; clear of app ids (from 1) and brightness ids (the top 64).
const MIC: usize = usize::MAX - 64;
/// Icon font glyphs: microphone, and the same with a slash.
const MIC_ON: &str = "\u{E720}";
const MIC_OFF: &str = "\u{F781}";
/// One press of a mic volume shortcut.
const MIC_STEP: f32 = 0.05;
/// How long a mic shortcut keeps the orb out, and how long the orb shows the mic (covers the retract).
const MIC_NUDGE: Duration = Duration::from_millis(1400);
const MIC_NOTE: Duration = Duration::from_millis(2200);

/// Left x of mixer column n: master, mic (if shown), a divider, then apps.
fn mix_col_x(n: usize, mic: bool) -> f32 {
    let step = COL_W + COL_GAP;
    match n {
        0 => PAD,
        MIC => PAD + step,
        _ => PAD + if mic { step } else { 0.0 } + COL_W + 16.0 + (n - 1) as f32 * step,
    }
}

/// Device dropdown (x, width) in a panel `bw` wide: the output, and the input next to it when `both` show.
fn dev_pill(bw: f32, both: bool, input: bool) -> (f32, f32) {
    let cw = bw - 2.0 * PAD;
    if !both {
        return (PAD, cw);
    }
    let w = (cw - DEV_GAP) / 2.0;
    (if input { PAD + w + DEV_GAP } else { PAD }, w)
}

/// Open device list of `n` entries: (x, y, w, h, rows that fit). It hangs from its dropdown and stays in the panel.
fn dev_list(bw: f32, bh: f32, both: bool, input: bool, n: usize) -> (f32, f32, f32, f32, usize) {
    let (px, pw) = dev_pill(bw, both, input);
    let w = pw.max(DEV_LIST_W.min(bw - 2.0 * PAD));
    let x = if input { px + pw - w } else { px };
    let y = CHIP_Y + CHIP_H + 4.0;
    let rows = (((bh - 10.0 - y - 2.0 * DEV_PAD) / DEV_H) as usize).clamp(1, n.max(1));
    (x, y, w, rows as f32 * DEV_H + 2.0 * DEV_PAD, rows)
}

/// Opaque fill for a list over the panel: the tint, unless text in `fg` would not stand out on it.
fn list_rgb(tint: (f32, f32, f32), fg: (f32, f32, f32)) -> (f32, f32, f32) {
    let lum = |c: (f32, f32, f32)| 0.299 * c.0 + 0.587 * c.1 + 0.114 * c.2;
    if (lum(tint) - lum(fg)).abs() >= 0.5 {
        tint
    } else if lum(fg) > 0.5 {
        (0.10, 0.10, 0.12)
    } else {
        (0.96, 0.97, 0.98)
    }
}

/// A global microphone shortcut.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum MicKey {
    Mute,
    Up,
    Down,
}
const TAB_R: f32 = 16.0;
const PRESS: f32 = 0.95;
const LIFT: f32 = 1.5;
const CHIP_Y: f32 = 56.0;
const CHIP_H: f32 = 24.0;
const LIST_Y: f32 = 88.0; // list top: under the tab bar and the filter strip

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Clip,
    Media,
    Sound,
    Launch,
    System,
    Shelf,
}

impl Tab {
    fn label(self) -> &'static str {
        match self {
            Tab::Clip => "Clip",
            Tab::Media => "Media",
            Tab::Sound => "Sound",
            Tab::Launch => "Launch",
            Tab::System => "System",
            Tab::Shelf => "Notes",
        }
    }
    fn glyph(self) -> &'static str {
        match self {
            Tab::Clip => "\u{E77F}",
            Tab::Media => "\u{E8D6}",
            Tab::Sound => "\u{E767}",
            Tab::Launch => "\u{ECAA}",
            Tab::System => "\u{E9D9}",
            Tab::Shelf => "\u{E70B}",
        }
    }
    fn width(self) -> f32 {
        match self {
            Tab::Clip => 46.0,
            Tab::Media => 58.0,
            Tab::Sound => 56.0,
            Tab::Launch => 62.0,
            Tab::System => 64.0,
            Tab::Shelf => 54.0,
        }
    }
}

/// Media-tab layout in content coordinates.
#[derive(Clone, Copy)]
struct Lay {
    art: (f32, f32, f32),
    tx: f32,
    tw: f32,
    ty: f32,
    sy: f32,
    cy: f32,
    cxs: [f32; 3],
}

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Left,
    Right,
    Top,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Hidden,
    Peek,
    Open,
}

/// Parts of the colour picker: shade square, hue strip, "Plain" button, the padding around them.
#[derive(Clone, Copy, PartialEq, Debug)]
enum TintPart {
    Field,
    Hue,
    Reset,
    Pad,
}

#[derive(Clone, Copy, PartialEq)]
enum Hover {
    None,
    Row(usize),
    Tab(Tab),
    Sec(usize),
    Prev(usize),
    Play(usize),
    Next(usize),
    Clear,
    Scrub(usize),
    Pin(usize),
    Del(usize),
    Chip(u8),
    Item(usize),
    Add,
    /// Launch tab: profile chip i, the "+" new-profile chip, the "Launch all" button.
    Prof(usize),
    ProfNew,
    ProfAll,
    /// System tab: show/hide chip for `SYS_ITEMS[i]`.
    SysChip(usize),
    /// Sound tab: slider / mute of channel n (0 = master, MIC = microphone, i + 1 = app i), brightness pill.
    Vol(usize),
    Mute(usize),
    Bri(usize),
    /// Sound tab: colour button of channel n, part of the open colour picker.
    Tint(usize),
    Pick(TintPart),
    /// Sound tab: device dropdown (true = input), row i of the open list.
    Dev(bool),
    DevRow(usize),
    /// Launch app picker: row i of the installed-app list, back button.
    App(usize),
    Back,
}

#[derive(Clone)]
struct Fonts {
    title: IDWriteTextFormat,
    body: IDWriteTextFormat,
    small: IDWriteTextFormat,
    small_r: IDWriteTextFormat,
    center: IDWriteTextFormat,
    /// Right-aligned bold share on the System cards.
    val: IDWriteTextFormat,
    hdr: IDWriteTextFormat,
    hdr_c: IDWriteTextFormat,
    icon: IDWriteTextFormat,
    icon_big: IDWriteTextFormat,
    /// Device dropdowns: 12 px label and small glyphs.
    label: IDWriteTextFormat,
    icon_sm: IDWriteTextFormat,
    /// Several lines from the top, for text on the clipboard cards.
    wrap: IDWriteTextFormat,
}

unsafe fn mk(dw: &IDWriteFactory, family: PCWSTR, size: f32, weight: i32, align: DWRITE_TEXT_ALIGNMENT) -> Result<IDWriteTextFormat> {
    let f = dw.CreateTextFormat(family, None, DWRITE_FONT_WEIGHT(weight), DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us"))?;
    f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
    f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
    f.SetTextAlignment(align)?;
    let sign = dw.CreateEllipsisTrimmingSign(&f)?;
    let trimming = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
    f.SetTrimming(&trimming, &sign)?;
    Ok(f)
}

impl Fonts {
    unsafe fn new(dw: &IDWriteFactory, family: &str, size: f32) -> Result<Fonts> {
        let fam = windows::core::HSTRING::from(family);
        let ui = PCWSTR(fam.as_ptr());
        let k = size / 13.0;
        let ic = w!("Segoe MDL2 Assets");
        let l = DWRITE_TEXT_ALIGNMENT_LEADING;
        let c = DWRITE_TEXT_ALIGNMENT_CENTER;
        let wrap = mk(dw, ui, 13.0 * k, 400, l)?;
        wrap.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
        wrap.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
        Ok(Fonts {
            title: mk(dw, ui, 15.0 * k, 600, l)?,
            body: mk(dw, ui, 13.0 * k, 400, l)?,
            small: mk(dw, ui, 11.0 * k, 400, l)?,
            small_r: mk(dw, ui, 11.0 * k, 400, DWRITE_TEXT_ALIGNMENT_TRAILING)?,
            center: mk(dw, ui, 12.0 * k, 400, c)?,
            val: mk(dw, ui, 13.0 * k, 600, DWRITE_TEXT_ALIGNMENT_TRAILING)?,
            hdr: mk(dw, ui, 12.0 * k, 600, l)?,
            hdr_c: mk(dw, ui, 12.0, 600, c)?,
            icon: mk(dw, ic, 15.0, 400, c)?,
            icon_big: mk(dw, ic, 22.0, 400, c)?,
            label: mk(dw, ui, 12.0 * k, 400, l)?,
            icon_sm: mk(dw, ic, 11.0, 400, c)?,
            wrap,
        })
    }
}

fn color(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }
}

fn hsl(h: f32, s: f32, l: f32) -> (f32, f32, f32) {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h.rem_euclid(360.0) / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    (r + m, g + m, b + m)
}

/// Three box-blur passes (radius 2) each way, then saturation, on BGRA; output is opaque.
pub(crate) fn blur_sat(px: &mut [u8], w: usize, h: usize, sat: f32) {
    fn pass(src: &[u8], dst: &mut [u8], w: usize, h: usize, horiz: bool) {
        let (n, m) = if horiz { (h, w) } else { (w, h) };
        for line in 0..n {
            let at = |i: usize| if horiz { (line * w + i) * 4 } else { (i * w + line) * 4 };
            for ch in 0..3 {
                let mut acc: i32 = 0;
                for j in -2i32..=2 {
                    acc += src[at(j.clamp(0, m as i32 - 1) as usize) + ch] as i32;
                }
                for i in 0..m {
                    dst[at(i) + ch] = (acc / 5) as u8;
                    let add = src[at((i + 3).min(m - 1)) + ch] as i32;
                    let sub = src[at(i.saturating_sub(2)) + ch] as i32;
                    acc += add - sub;
                }
            }
        }
    }
    let mut tmp = vec![0u8; px.len()];
    for _ in 0..3 {
        pass(px, &mut tmp, w, h, true);
        pass(&tmp, px, w, h, false);
    }
    for p in px.chunks_mut(4) {
        let (b, g, r) = (p[0] as f32, p[1] as f32, p[2] as f32);
        let lum = 0.299 * r + 0.587 * g + 0.114 * b;
        p[0] = (lum + (b - lum) * sat).clamp(0.0, 255.0) as u8;
        p[1] = (lum + (g - lum) * sat).clamp(0.0, 255.0) as u8;
        p[2] = (lum + (r - lum) * sat).clamp(0.0, 255.0) as u8;
        p[3] = 255;
    }
}

fn parse_rgb(s: &str) -> (f32, f32, f32) {
    let v = u32::from_str_radix(s.trim().trim_start_matches('#'), 16).unwrap_or(0);
    (((v >> 16) & 255) as f32 / 255.0, ((v >> 8) & 255) as f32 / 255.0, (v & 255) as f32 / 255.0)
}

/// Part of the colour picker under a point inside it. The square and the strip also take the padding next to them.
fn tint_part(x: f32, y: f32) -> TintPart {
    let (rx, ry, rw, rh) = TINT_RESET;
    if y < (TINT_FIELD.1 + TINT_FIELD.3 + TINT_HUE.1) / 2.0 {
        TintPart::Field
    } else if y < (TINT_HUE.1 + TINT_HUE.3 + ry) / 2.0 {
        TintPart::Hue
    } else if (rx..rx + rw).contains(&x) && (ry..ry + rh).contains(&y) {
        TintPart::Reset
    } else {
        TintPart::Pad
    }
}

/// Colour (hue 0..360, saturation, value) after pointing at (x, y) in the picker with `part` held.
fn tint_pick(part: TintPart, x: f32, y: f32, (h, s, v): (f32, f32, f32)) -> (f32, f32, f32) {
    let along = |at: f32, from: f32, len: f32| ((at - from) / len).clamp(0.0, 1.0);
    match part {
        TintPart::Field => (h, along(x, TINT_FIELD.0, TINT_FIELD.2), 1.0 - along(y, TINT_FIELD.1, TINT_FIELD.3)),
        // On white, grey or black a hue alone would change nothing: start from the full colour.
        TintPart::Hue if s < 0.05 || v < 0.05 => (along(x, TINT_HUE.0, TINT_HUE.2) * 360.0, 1.0, 1.0),
        TintPart::Hue => (along(x, TINT_HUE.0, TINT_HUE.2) * 360.0, s, v),
        TintPart::Reset | TintPart::Pad => (h, s, v),
    }
}

/// WCAG relative luminance.
fn luminance((r, g, b): (f32, f32, f32)) -> f32 {
    let lin = |c: f32| if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

/// WCAG contrast ratio, 1..21.
fn contrast(a: (f32, f32, f32), b: (f32, f32, f32)) -> f32 {
    let (a, b) = (luminance(a) + 0.05, luminance(b) + 0.05);
    a.max(b) / a.min(b)
}

const INK_DARK: (f32, f32, f32) = (0.04, 0.04, 0.06);
const INK_LIGHT: (f32, f32, f32) = (1.0, 1.0, 1.0);

/// Glyph colour that reads best on `fill` laid over `under` at opacity `a`.
fn ink_for(fill: (f32, f32, f32), under: (f32, f32, f32), a: f32) -> (f32, f32, f32) {
    let mix = |f: f32, u: f32| f * a + u * (1.0 - a);
    let seen = (mix(fill.0, under.0), mix(fill.1, under.1), mix(fill.2, under.2));
    if contrast(seen, INK_DARK) >= contrast(seen, INK_LIGHT) { INK_DARK } else { INK_LIGHT }
}

/// Colour of the soft edge around an app icon: the slider's own hue, shaded towards its glyph colour so it shows on the fill.
fn glow_rgb(fill: (f32, f32, f32), ink: (f32, f32, f32)) -> (f32, f32, f32) {
    let mix = |f: f32, i: f32| f + (i - f) * GLOW_SHADE;
    (mix(fill.0, ink.0), mix(fill.1, ink.1), mix(fill.2, ink.2))
}

/// The colour dot next to a mute button: darker while the slider is muted.
fn dot_rgb((r, g, b): (f32, f32, f32), mute: bool) -> (f32, f32, f32) {
    let k = if mute { TINT_MUTED } else { 1.0 };
    (r * k, g * k, b * k)
}

/// One step of a critically damped spring from `pos` moving at `vel` towards `to`. Exact, so the path does not depend on the frame rate.
fn glide(pos: f32, vel: f32, to: f32, dt: f32) -> (f32, f32) {
    let (d, e) = (pos - to, (-SCROLL_OMEGA * dt).exp());
    let k = (vel + SCROLL_OMEGA * d) * dt;
    (to + (d + k) * e, (vel - SCROLL_OMEGA * k) * e)
}

fn parse_side(s: &str) -> Side {
    match s {
        "left" => Side::Left,
        "top" => Side::Top,
        _ => Side::Right,
    }
}

/// Size of the closed island as (extent from the edge, half length along it).
fn peek_dims(style: &str) -> (f32, f32) {
    if style == "orb" { (PEEK_EXT, PEEK_HH) } else { (PILL_EXT * PILL_SCALE, PILL_HH * PILL_SCALE) }
}

/// "09:23 AM" from a 24-hour clock.
fn peek_time(hour: u16, minute: u16) -> String {
    let half = if hour < 12 { "AM" } else { "PM" };
    format!("{:02}:{minute:02} {half}", (hour + 11) % 12 + 1)
}

/// "Wed, Dec 30"; `weekday` counts from Sunday = 0, `month` from January = 1.
fn peek_date(weekday: u16, day: u16, month: u16) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    format!("{}, {} {day}", DAYS[usize::from(weekday) % 7], MONTHS[usize::from(month.max(1) - 1) % 12])
}

fn clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

fn age(t: u64) -> String {
    let d = clip::now().saturating_sub(t);
    match d {
        0..=59 => "now".into(),
        60..=3599 => format!("{}m", d / 60),
        3600..=86399 => format!("{}h", d / 3600),
        _ => format!("{}d", d / 86400),
    }
}

fn size_label(e: &clip::Entry) -> String {
    let b = e.size;
    match b {
        0 => String::new(),
        1..=1023 => format!("{b} B"),
        1024..=1048575 => format!("{:.0} KB", b as f64 / 1024.0),
        1048576..=1073741823 => format!("{:.1} MB", b as f64 / 1048576.0),
        _ => format!("{:.1} GB", b as f64 / 1073741824.0),
    }
}

fn row_label(e: &clip::Entry) -> String {
    if e.img {
        "Image".into()
    } else if e.files {
        let names: Vec<&str> = e.s.lines().map(|p| p.rsplit(['\\', '/']).next().unwrap_or(p)).collect();
        match names.len() {
            0 => String::new(),
            1 => names[0].to_string(),
            n => format!("{} +{}", names[0], n - 1),
        }
    } else {
        e.s.chars().take(200).map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().trim().to_string()
    }
}

/// Text of a clipboard card: line breaks kept, blank lines and indentation dropped.
fn card_text(e: &clip::Entry) -> String {
    let head: String = e.s.chars().take(400).collect();
    let lines: Vec<String> = head
        .lines()
        .map(|l| l.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    lines.join("\n")
}

/// Kind and size shown under a clipboard card.
fn card_kind(e: &clip::Entry) -> String {
    let kind = match (e.img, e.files) {
        (true, _) => "Image",
        (_, true) if e.s.lines().count() > 1 => "Files",
        (_, true) => "File",
        _ => "Text",
    };
    let size = if e.files { size_label(e) } else { String::new() };
    if size.is_empty() { kind.into() } else { format!("{kind} \u{00B7} {size}") }
}

/// Clipboard card grid. It scrolls by lines: a column on the top edge, a row on the side docks.
#[derive(Clone, Copy)]
struct ClipGrid {
    /// Cards in one line, and lines visible at once.
    per: usize,
    lines: usize,
    w: f32,
    h: f32,
    /// Scrolls sideways (top edge) instead of down.
    across: bool,
}

impl ClipGrid {
    /// `cards` is how many are visible at once; the side docks round it up to full pairs.
    fn new(bw: f32, bh: f32, across: bool, cards: usize) -> ClipGrid {
        let (cols, rows) = if across { (cards.max(1), 1) } else { (2, cards.div_ceil(2).max(1)) };
        let w = (bw - 2.0 * PAD - CLIP_GAP * (cols - 1) as f32) / cols as f32;
        let h = (bh - LIST_Y - CLIP_BOTTOM - CLIP_GAP * (rows - 1) as f32) / rows as f32;
        if across { ClipGrid { per: rows, lines: cols, w, h, across } } else { ClipGrid { per: cols, lines: rows, w, h, across } }
    }

    /// Furthest line the grid can scroll to with `n` cards.
    fn max_scroll(&self, n: usize) -> usize {
        n.div_ceil(self.per).saturating_sub(self.lines)
    }

    /// Top-left corner of card `i` at scroll offset `scroll` (lines).
    fn pos(&self, i: usize, scroll: f32) -> (f32, f32) {
        let (line, at) = ((i / self.per) as f32 - scroll, (i % self.per) as f32);
        let (cx, cy) = if self.across { (line, at) } else { (at, line) };
        (PAD + cx * (self.w + CLIP_GAP), LIST_Y + cy * (self.h + CLIP_GAP))
    }

    /// Distance from one line to the next.
    fn pitch(&self) -> f32 {
        (if self.across { self.w } else { self.h }) + CLIP_GAP
    }

    /// Lines one wheel notch scrolls: about half of what is visible.
    fn notch(&self) -> f32 {
        (self.lines / 2).clamp(1, 3) as f32
    }

    /// Visible card under (x, y), also mid-scroll; the gaps between cards hit nothing.
    fn at(&self, x: f32, y: f32, scroll: f32) -> Option<usize> {
        let along = if self.across { x - PAD } else { y - LIST_Y };
        if !(0.0..self.lines as f32 * self.pitch() - CLIP_GAP).contains(&along) {
            return None;
        }
        let first = scroll.max(0.0) as usize;
        (first * self.per..(first + self.lines + 1) * self.per).find(|&i| {
            let (cx, cy) = self.pos(i, scroll);
            (cx..cx + self.w).contains(&x) && (cy..cy + self.h).contains(&y)
        })
    }

    /// Pin and delete buttons (top-left corners) of a card at (x, y).
    fn buttons(&self, x: f32, y: f32) -> [(f32, f32); 2] {
        let bx = x + self.w - 10.0 - CLIP_BTN;
        [(bx - CLIP_BTN - 4.0, y + 10.0), (bx, y + 10.0)]
    }
}

/// Scale that fits an image into a preview: fills it, unless that would hide over 40% of the image.
fn preview_scale(iw: f32, ih: f32, w: f32, h: f32) -> f32 {
    let (a, b) = (w / iw.max(1.0), h / ih.max(1.0));
    let (fit, fill) = (a.min(b), a.max(b));
    if fit / fill >= 0.6 { fill } else { fit }
}

/// One System-tab sample.
#[derive(Clone, Copy)]
struct Sys {
    cpu: f32,
    ram: f32,
    ram_used: u64,
    ram_total: u64,
    /// (percent, charging); None on desktops without a battery.
    bat: Option<(u8, bool)>,
    disk_free: u64,
    disk_total: u64,
    /// Uptime second the disk was last queried.
    disk_at: u64,
    /// Uptime second `gpu_temp` was read at.
    temp_at: u64,
    uptime_s: u64,
    /// GPU load; None when the counter is missing.
    gpu: Option<f32>,
    /// Hottest GPU in degrees Celsius; None when no driver reports it.
    gpu_temp: Option<f32>,
    /// Current CPU clock in GHz.
    ghz: Option<f32>,
    net: Option<sysperf::Net>,
}

impl Sys {
    fn disk_used(&self) -> f32 {
        1.0 - self.disk_free as f32 / self.disk_total.max(1) as f32
    }
    /// The figure graphed for one System card (network: Mbps); None without a sensor, or for uptime.
    fn level(&self, key: &str) -> Option<f32> {
        match key {
            "cpu" => Some(self.cpu),
            "gpu" => self.gpu,
            "mem" => Some(self.ram),
            "disk" => Some(self.disk_used()),
            "net" => self.net.map(|n| n.mbps),
            "bat" => self.bat.map(|(p, _)| p as f32 / 100.0),
            _ => None,
        }
    }
    /// (share 0..1, title, detail, needs attention) of one System card.
    fn card(&self, key: &str) -> Option<(f32, &'static str, String, bool)> {
        let v = self.level(key)?;
        Some(match key {
            "cpu" => (v, "CPU", self.ghz.map_or("Usage".into(), |g| format!("{g:.1} GHz")), v > 0.9),
            "gpu" => (v, "GPU", self.gpu_temp.map_or("Usage".into(), |t| format!("{t:.0} \u{00B0}C")), v > 0.9),
            "mem" => (v, "Memory", format!("{:.1} of {:.0} GB", self.ram_used as f64 / GIB, self.ram_total as f64 / GIB), v > 0.9),
            "disk" => (v, "Disk C", format!("{:.0} GB free", self.disk_free as f64 / GIB), v > 0.9),
            "net" => (self.net?.load, "Network", format!("{v:.*} Mbps", usize::from(v < 10.0)), false),
            "bat" => {
                let charging = self.bat?.1;
                (v, "Battery", if charging { "Charging" } else { "On battery" }.into(), v < 0.2 && !charging)
            }
            _ => return None,
        })
    }
}

/// Every System-tab readout the user can show or hide: (stored key, chip label).
const SYS_ITEMS: [(&str, &str); 7] = [("cpu", "CPU"), ("gpu", "GPU"), ("mem", "Memory"), ("disk", "Disk"), ("net", "Network"), ("bat", "Battery"), ("up", "Uptime")];
const SYS_CHIP_H: f32 = 24.0;
const SYS_CHIP_GAP: f32 = 6.0;
const SYS_CARD_Y: f32 = 56.0;
const SYS_GAP: f32 = 12.0;
const SYS_CARD_R: f32 = 15.0;
/// Header of a card (name, share and detail) above its graph.
const SYS_HEAD: f32 = 48.0;
/// Uptime row under the cards.
const SYS_UP_H: f32 = 30.0;
/// Time between samples of the open System tab, and how many each card keeps: half a minute.
const SYS_EVERY: Duration = Duration::from_millis(500);
const SYS_POINTS: usize = 64;
/// Most cards that stay in one row on the top edge.
const SYS_ROW: usize = 4;
/// System tab on the top edge: height with a grid of cards; a single row uses the usual `TOP_BOX` height.
const SYS_BOX: (f32, f32) = (600.0, 372.0);
const GIB: f64 = 1073741824.0;

/// (x, line, width) of the System-tab toggles, each line centred in a content width `cw`.
fn sys_chip_layout(cw: f32) -> Vec<(f32, usize, f32)> {
    let mut lines: Vec<Vec<f32>> = vec![Vec::new()];
    let mut used = 0.0;
    for (_, l) in SYS_ITEMS {
        let w = l.chars().count() as f32 * 7.0 + 18.0;
        if used > 0.0 && used + w > cw {
            lines.push(Vec::new());
            used = 0.0;
        }
        used += w + SYS_CHIP_GAP;
        if let Some(line) = lines.last_mut() {
            line.push(w);
        }
    }
    let mut out = Vec::new();
    for (row, line) in lines.iter().enumerate() {
        let total = line.iter().sum::<f32>() + SYS_CHIP_GAP * (line.len() - 1) as f32;
        let mut x = ((cw - total) / 2.0).max(0.0);
        for w in line {
            out.push((x, row, *w));
            x += w + SYS_CHIP_GAP;
        }
    }
    out
}

/// Top of the System-tab toggles, which sit at the bottom of a box `bh` high.
fn sys_chip_y(bw: f32, bh: f32) -> f32 {
    let rows = sys_chip_layout(bw - 2.0 * PAD).last().map_or(1, |c| c.1 + 1) as f32;
    bh - 20.0 - rows * SYS_CHIP_H - (rows - 1.0) * SYS_CHIP_GAP
}

/// Cards in one row for `n` cards: up to `SYS_ROW` share one row on the top edge, more form a grid.
fn sys_cols(n: usize, top: bool) -> usize {
    match (top, n) {
        (false, _) => 2,
        (true, n) if n <= SYS_ROW => n,
        _ => 3,
    }
}

/// Rects of `n` equal cards side by side, at most `cols` in a row; a short last row stretches to the full width.
fn sys_cards(n: usize, cols: usize, x: f32, y: f32, w: f32, h: f32) -> Vec<(f32, f32, f32, f32)> {
    if n == 0 {
        return Vec::new();
    }
    let cols = cols.clamp(1, n);
    let rows = n.div_ceil(cols);
    let ch = (h - SYS_GAP * (rows - 1) as f32) / rows as f32;
    (0..n)
        .map(|i| {
            let row = i / cols;
            let in_row = cols.min(n - row * cols) as f32;
            let cw = (w - SYS_GAP * (in_row - 1.0)) / in_row;
            (x + (i % cols) as f32 * (cw + SYS_GAP), y + row as f32 * (ch + SYS_GAP), cw, ch)
        })
        .collect()
}

/// Outline of a card's graph in card coordinates: (x, line y, floor y). The graph fills the lowest `gh` of the card and
/// the floor follows the rounded bottom corners, so nothing has to be clipped. `vals` are 0..1, oldest first.
fn sys_graph(vals: &[f32], w: f32, h: f32, gh: f32, r: f32) -> Vec<(f32, f32, f32)> {
    let Some(last) = vals.len().checked_sub(1) else { return Vec::new() };
    let mut xs: Vec<f32> = (0..=last).map(|i| w * i as f32 / last.max(1) as f32).collect();
    xs.push(w);
    for k in 0..=6 {
        let d = r * (1.0 - (k as f32 / 6.0 * std::f32::consts::FRAC_PI_2).cos());
        xs.extend([d, w - d]);
    }
    xs.sort_by(f32::total_cmp);
    xs.dedup_by(|a, b| (*a - *b).abs() < 0.01);
    xs.into_iter()
        .map(|x| {
            let at = x / w * last as f32;
            let i = (at as usize).min(last);
            let (a, b) = (vals[i], vals[(i + 1).min(last)]);
            let v = (a + (b - a) * (at - i as f32)).clamp(0.0, 1.0);
            let d = (r - x.min(w - x)).max(0.0);
            let floor = h - (r - (r * r - d * d).max(0.0).sqrt());
            (x, (h - gh * 0.95 * v).min(floor), floor)
        })
        .collect()
}

/// A named quick-launch set: apps/files that open together or one by one.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
struct Profile {
    name: String,
    #[serde(default)]
    apps: Vec<String>,
}

/// File types the Launch tab treats as apps.
const APP_EXTS: [&str; 5] = ["exe", "lnk", "url", "bat", "cmd"];

fn is_app(path: &str) -> bool {
    std::path::Path::new(path).extension().is_some_and(|e| APP_EXTS.iter().any(|a| e.eq_ignore_ascii_case(a)))
}

/// Apps one profile may hold.
const PROFILE_CAP: usize = 30;
/// Longest profile name, in characters.
const NAME_MAX: usize = 16;

/// Quick-launch profiles, mixer pins (exe stems) and sticky notes, kept beside the config.
#[derive(serde::Serialize, serde::Deserialize)]
struct Items {
    /// Legacy flat list from before profiles; `migrate` folds it into the first profile.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    launch: Vec<String>,
    #[serde(default)]
    profiles: Vec<Profile>,
    /// Selected profile.
    #[serde(default)]
    sel: usize,
    #[serde(default = "default_pins")]
    mix_pins: Vec<String>,
    /// Slider colours: mixer key (see `tint_key`) to hex; a slider without one uses the plain fill.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    mix_colors: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    notes: Vec<String>,
    /// System-tab readouts the user switched off (keys of `SYS_ITEMS`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sys_hide: Vec<String>,
}

fn default_pins() -> Vec<String> {
    vec!["spotify".into(), "discord".into()]
}

impl Default for Items {
    fn default() -> Items {
        Items { launch: Vec::new(), profiles: vec![Profile { name: "Main".into(), apps: Vec::new() }], sel: 0, mix_pins: default_pins(), mix_colors: Default::default(), notes: Vec::new(), sys_hide: Vec::new() }
    }
}

impl Items {
    /// Sets or, with None, clears the colour of one slider.
    fn set_tint(&mut self, key: &str, hex: Option<&str>) {
        match hex {
            Some(h) => {
                self.mix_colors.insert(key.into(), h.into());
            }
            None => {
                self.mix_colors.remove(key);
            }
        }
    }
    fn path() -> std::path::PathBuf {
        let mut p = crate::config::path();
        p.set_file_name("island_items.toml");
        p
    }
    fn load() -> Items {
        let mut it: Items = std::fs::read_to_string(Self::path()).ok().and_then(|s| toml::from_str(&s).ok()).unwrap_or_default();
        it.migrate();
        it
    }
    /// Always at least one profile, the selection in range, and the legacy flat list moved into the first profile.
    fn migrate(&mut self) {
        if self.profiles.is_empty() {
            self.profiles.push(Profile { name: "Main".into(), apps: Vec::new() });
        }
        if !self.launch.is_empty() {
            let old = std::mem::take(&mut self.launch);
            let first = &mut self.profiles[0].apps;
            for p in old {
                if !first.iter().any(|x| x.eq_ignore_ascii_case(&p)) {
                    first.push(p);
                }
            }
        }
        self.sel = self.sel.min(self.profiles.len() - 1);
    }
    /// Apps of the selected profile.
    fn apps(&self) -> &[String] {
        self.profiles.get(self.sel).map_or(&[], |p| &p.apps)
    }
    /// What "Launch all" opens: the selected profile's non-blank entries.
    fn plan(&self) -> Vec<String> {
        self.apps().iter().filter(|p| !p.trim().is_empty()).cloned().collect()
    }
    fn remove_app(&mut self, i: usize) {
        if let Some(p) = self.profiles.get_mut(self.sel).filter(|p| i < p.apps.len()) {
            p.apps.remove(i);
            self.save();
        }
    }
    /// Adds a blank-named profile and selects it; the caller puts it in rename mode.
    fn new_profile(&mut self) {
        self.profiles.push(Profile { name: String::new(), apps: Vec::new() });
        self.sel = self.profiles.len() - 1;
        self.save();
    }
    /// Deletes profile `i` (the last one stays) and keeps the selection on a valid profile.
    fn delete_profile(&mut self, i: usize) {
        if self.profiles.len() > 1 && i < self.profiles.len() {
            self.profiles.remove(i);
            if self.sel > i || self.sel >= self.profiles.len() {
                self.sel = self.sel.saturating_sub(1).min(self.profiles.len() - 1);
            }
            self.save();
        }
    }
    /// Gives a blank name its default ("Profile N") after renaming.
    fn finish_rename(&mut self) {
        let n = self.sel + 1;
        if let Some(p) = self.profiles.get_mut(self.sel) {
            p.name = p.name.trim().to_string();
            if p.name.is_empty() {
                p.name = format!("Profile {n}");
            }
        }
        self.save();
    }
    fn save(&self) {
        // Unit tests must never overwrite the user's real file.
        if cfg!(test) {
            return;
        }
        if let Ok(s) = toml::to_string(self) {
            let _ = std::fs::write(Self::path(), s);
        }
    }
    fn sys_shown(&self, key: &str) -> bool {
        !self.sys_hide.iter().any(|k| k == key)
    }
    /// Flips one System-tab readout on or off and saves.
    fn toggle_sys(&mut self, key: &str) {
        if let Some(i) = self.sys_hide.iter().position(|k| k == key) {
            self.sys_hide.remove(i);
        } else {
            self.sys_hide.push(key.to_string());
        }
        self.save();
    }
    /// Adds paths to the selected profile (deduped, in the order given) up to the cap; a full profile is left untouched.
    fn add(&mut self, paths: Vec<String>) {
        let Some(p) = self.profiles.get_mut(self.sel) else { return };
        let before = p.apps.len();
        for path in paths {
            if p.apps.len() >= PROFILE_CAP {
                break;
            }
            if !path.trim().is_empty() && !p.apps.iter().any(|x| x.eq_ignore_ascii_case(&path)) {
                p.apps.push(path);
            }
        }
        if p.apps.len() != before {
            self.save();
        }
    }
}

/// Shelf/Launch grid tile size and pitch.
const TILE: f32 = 72.0;
const TILE_P: f32 = 80.0;
/// Top of the Launch tile grid (below the profile chip row).
const TILES_Y: f32 = 92.0;
/// Launch tab: "+" chip width and "Launch all" button width.
const PROF_NEW: f32 = 28.0;
const PROF_ALL: f32 = 96.0;

/// Width of a profile chip for its name (room for the caret while renaming).
fn prof_chip_w(name: &str, editing: bool) -> f32 {
    let n = name.chars().count().max(5) + usize::from(editing);
    (n as f32 * 7.5 + 24.0).clamp(56.0, 150.0)
}

pub(crate) fn open_path(p: &str) {
    unsafe {
        ShellExecuteW(None, w!("open"), &windows::core::HSTRING::from(p), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

fn file_name(p: &str) -> &str {
    let t = p.trim_end_matches(['\\', '/']);
    let n = t.rsplit(['\\', '/']).next().unwrap_or(t);
    let n = if n.is_empty() { p } else { n };
    match n.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && matches!(ext.to_ascii_lowercase().as_str(), "lnk" | "exe" | "url") => stem,
        _ => n,
    }
}

/// Text layouts keyed by (string, format, box), reused across frames.
struct TextCache {
    dw: IDWriteFactory,
    map: std::cell::RefCell<std::collections::HashMap<(String, usize, u32, u32), IDWriteTextLayout>>,
}

impl TextCache {
    const MAX: usize = 600;

    fn new(dw: IDWriteFactory) -> TextCache {
        TextCache { dw, map: Default::default() }
    }

    fn clear(&self) {
        self.map.borrow_mut().clear();
    }

    unsafe fn layout(&self, s: &str, f: &IDWriteTextFormat, w: f32, h: f32) -> Option<IDWriteTextLayout> {
        let key = (s.to_string(), windows::core::Interface::as_raw(f) as usize, w.to_bits(), h.to_bits());
        let mut map = self.map.borrow_mut();
        if let Some(l) = map.get(&key) {
            return Some(l.clone());
        }
        if map.len() >= Self::MAX {
            map.clear();
        }
        let wide: Vec<u16> = s.encode_utf16().collect();
        let l = self.dw.CreateTextLayout(&wide, f, w, h).ok()?;
        map.insert(key, l.clone());
        Some(l)
    }
}

/// Drawing helper: panel design coordinates, one reusable brush.
struct Ctx<'a> {
    rt: &'a ID2D1DCRenderTarget,
    br: &'a ID2D1SolidColorBrush,
    tl: &'a TextCache,
    fg: (f32, f32, f32),
    /// Cover accent colour while the Spotify tint is on.
    acc: Option<(f32, f32, f32)>,
    alpha: f32,
    ox: f32,
    oy: f32,
}

impl Ctx<'_> {
    unsafe fn col(&self, a: f32) {
        self.br.SetColor(&color(self.fg.0, self.fg.1, self.fg.2, a * self.alpha));
    }
    /// `rrect` in the cover accent when there is one.
    unsafe fn rrect_acc(&self, x: f32, y: f32, w: f32, h: f32, r: f32, a: f32) {
        let Some(c) = self.acc else { return self.rrect(x, y, w, h, r, a) };
        self.br.SetColor(&color(c.0, c.1, c.2, a * self.alpha));
        self.rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: rect(self.ox + x, self.oy + y, w, h), radiusX: r, radiusY: r }, self.br);
    }
    unsafe fn circle_acc(&self, x: f32, y: f32, r: f32, a: f32) {
        let Some(c) = self.acc else { return self.circle(x, y, r, a) };
        self.br.SetColor(&color(c.0, c.1, c.2, a * self.alpha));
        self.rt.FillEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x: self.ox + x, y: self.oy + y }, radiusX: r, radiusY: r }, self.br);
    }
    unsafe fn text(&self, s: &str, f: &IDWriteTextFormat, x: f32, y: f32, w: f32, h: f32, a: f32) {
        self.col(a);
        self.draw_text(s, f, x, y, w, h);
    }
    /// Draws through a cached text layout, so repeated frames skip shaping and line breaking.
    unsafe fn draw_text(&self, s: &str, f: &IDWriteTextFormat, x: f32, y: f32, w: f32, h: f32) {
        let Some(layout) = self.tl.layout(s, f, w, h) else { return };
        self.rt.DrawTextLayout(D2D_POINT_2F { x: self.ox + x, y: self.oy + y }, &layout, self.br, D2D1_DRAW_TEXT_OPTIONS_CLIP);
    }
    unsafe fn rrect(&self, x: f32, y: f32, w: f32, h: f32, r: f32, a: f32) {
        self.col(a);
        let rr = D2D1_ROUNDED_RECT { rect: rect(self.ox + x, self.oy + y, w, h), radiusX: r, radiusY: r };
        self.rt.FillRoundedRectangle(&rr, self.br);
    }
    /// Dark text for use on a light filled shape (e.g. the play button).
    unsafe fn disc(&self, (r, g, b): (f32, f32, f32), x: f32, y: f32, rad: f32, a: f32) {
        self.br.SetColor(&color(r, g, b, a * self.alpha));
        self.rt.FillEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x: self.ox + x, y: self.oy + y }, radiusX: rad, radiusY: rad }, self.br);
    }
    /// Blurred, see-through edge that follows an icon's own shape: its silhouette, stamped in widening rings under it.
    unsafe fn glow(&self, bmp: &ID2D1Bitmap, (r, g, b): (f32, f32, f32), x: f32, y: f32, size: f32) {
        // Opacity masks only draw in aliased mode; the bitmap's own alpha keeps the edge smooth.
        let mode = self.rt.GetAntialiasMode();
        self.rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
        for (d, a) in ICON_GLOW {
            self.br.SetColor(&color(r, g, b, a * self.alpha));
            for i in 0..12 {
                let (dy, dx) = (i as f32 * std::f32::consts::TAU / 12.0).sin_cos();
                let to = rect(self.ox + x + dx * d, self.oy + y + dy * d, size, size);
                self.rt.FillOpacityMask(bmp, self.br, D2D1_OPACITY_MASK_CONTENT_GRAPHICS, Some(&to), None);
            }
        }
        self.rt.SetAntialiasMode(mode);
    }
    /// Dark backing for a control that sits on a picture, and light text on it.
    unsafe fn plate(&self, x: f32, y: f32, w: f32, h: f32, r: f32, a: f32) {
        self.br.SetColor(&color(0.05, 0.05, 0.07, a * self.alpha));
        self.rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: rect(self.ox + x, self.oy + y, w, h), radiusX: r, radiusY: r }, self.br);
    }
    unsafe fn on_plate(&self, s: &str, f: &IDWriteTextFormat, x: f32, y: f32, w: f32, h: f32, a: f32) {
        self.br.SetColor(&color(1.0, 1.0, 1.0, a * self.alpha));
        self.draw_text(s, f, x, y, w, h);
    }
    unsafe fn ink(&self, s: &str, f: &IDWriteTextFormat, x: f32, y: f32, w: f32, h: f32, a: f32) {
        self.inked(INK_DARK, s, f, x, y, w, h, a);
    }
    /// Text in a colour of its own, e.g. from `ink_for`.
    #[allow(clippy::too_many_arguments)]
    unsafe fn inked(&self, (r, g, b): (f32, f32, f32), s: &str, f: &IDWriteTextFormat, x: f32, y: f32, w: f32, h: f32, a: f32) {
        self.br.SetColor(&color(r, g, b, a * self.alpha));
        self.draw_text(s, f, x, y, w, h);
    }
    /// Rounded rectangle filled with evenly spaced colour stops, left to right or top to bottom.
    unsafe fn gradient(&self, stops: &[(f32, f32, f32, f32)], down: bool, (x, y, w, h): (f32, f32, f32, f32), rad: f32) -> Result<()> {
        let last = (stops.len() - 1).max(1) as f32;
        let stops: Vec<_> = stops
            .iter()
            .enumerate()
            .map(|(i, &(r, g, b, a))| D2D1_GRADIENT_STOP { position: i as f32 / last, color: color(r, g, b, a * self.alpha) })
            .collect();
        let (x, y) = (self.ox + x, self.oy + y);
        let end = if down { D2D_POINT_2F { x, y: y + h } } else { D2D_POINT_2F { x: x + w, y } };
        let col = self.rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
        let ends = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: D2D_POINT_2F { x, y }, endPoint: end };
        let b = self.rt.CreateLinearGradientBrush(&ends, None, &col)?;
        self.rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: rect(x, y, w, h), radiusX: rad, radiusY: rad }, &b);
        Ok(())
    }
    /// Picker handle: the picked colour in a white ring with a dark edge, visible on any colour.
    unsafe fn handle(&self, rgb: (f32, f32, f32), x: f32, y: f32) {
        self.disc(INK_DARK, x, y, 8.5, 0.55);
        self.disc(INK_LIGHT, x, y, 7.5, 1.0);
        self.disc(rgb, x, y, 5.5, 1.0);
    }
    /// Vector transport icon (0 play, 1 pause, 2 previous, 3 next) of half-size `s` centred on (x, y).
    unsafe fn icon(&self, kind: u8, x: f32, y: f32, s: f32, dark: bool, a: f32) {
        if dark {
            self.br.SetColor(&color(0.04, 0.04, 0.06, a * self.alpha));
        } else {
            self.col(a);
        }
        let tri = |p: [(f32, f32); 3]| {
            let Ok(f) = self.rt.GetFactory().and_then(|f| f.CreatePathGeometry()) else { return };
            let Ok(sink) = f.Open() else { return };
            let pt = |(px, py): (f32, f32)| D2D_POINT_2F { x: self.ox + px, y: self.oy + py };
            sink.BeginFigure(pt(p[0]), D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLine(pt(p[1]));
            sink.AddLine(pt(p[2]));
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            let _ = sink.Close();
            self.rt.FillGeometry(&f, self.br, None);
        };
        let bar = |bx: f32, bw: f32| {
            let rr = D2D1_ROUNDED_RECT { rect: rect(self.ox + bx, self.oy + y - s * 0.5, bw, s), radiusX: bw * 0.3, radiusY: bw * 0.3 };
            self.rt.FillRoundedRectangle(&rr, self.br);
        };
        match kind {
            0 => tri([(x - 0.3 * s, y - 0.55 * s), (x - 0.3 * s, y + 0.55 * s), (x + 0.55 * s, y)]),
            1 => {
                bar(x - 0.45 * s, 0.34 * s);
                bar(x + 0.11 * s, 0.34 * s);
            }
            2 => {
                bar(x - 0.55 * s, 0.17 * s);
                tri([(x + 0.55 * s, y - 0.5 * s), (x + 0.55 * s, y + 0.5 * s), (x - 0.3 * s, y)]);
            }
            _ => {
                bar(x + 0.38 * s, 0.17 * s);
                tri([(x - 0.55 * s, y - 0.5 * s), (x - 0.55 * s, y + 0.5 * s), (x + 0.3 * s, y)]);
            }
        }
    }
    /// One System card: name, share, detail and the area graph of its recent samples.
    #[allow(clippy::too_many_arguments)]
    unsafe fn sys_card(&self, fo: &Fonts, (x, y, w, h): (f32, f32, f32, f32), share: f32, label: &str, detail: &str, warn: bool, vals: &[f32]) {
        self.rrect(x, y, w, h, SYS_CARD_R, 0.06);
        self.text(label, &fo.body, x + 12.0, y + 8.0, w - 76.0, 20.0, 0.66);
        self.text(&format!("{:.0}%", share * 100.0), &fo.val, x + w - 64.0, y + 8.0, 52.0, 20.0, 0.96);
        self.text(detail, &fo.label, x + 12.0, y + 27.0, w - 24.0, 16.0, 0.66);
        let gh = h - SYS_HEAD;
        let pts = sys_graph(vals, w, h, gh, SYS_CARD_R);
        if pts.is_empty() || gh < 8.0 {
            return;
        }
        let at = |px: f32, py: f32| D2D_POINT_2F { x: self.ox + x + px, y: self.oy + y + py };
        let path = |pts: &[(f32, f32)], fill: bool| -> Result<ID2D1PathGeometry> {
            let geo = self.rt.GetFactory()?.CreatePathGeometry()?;
            let sink = geo.Open()?;
            sink.BeginFigure(at(pts[0].0, pts[0].1), if fill { D2D1_FIGURE_BEGIN_FILLED } else { D2D1_FIGURE_BEGIN_HOLLOW });
            for p in &pts[1..] {
                sink.AddLine(at(p.0, p.1));
            }
            sink.EndFigure(if fill { D2D1_FIGURE_END_CLOSED } else { D2D1_FIGURE_END_OPEN });
            sink.Close()?;
            Ok(geo)
        };
        let ink = |a: f32| {
            if warn {
                self.br.SetColor(&color(1.0, 0.55, 0.45, a * self.alpha));
            } else {
                self.col(a);
            }
        };
        let area: Vec<(f32, f32)> = pts.iter().map(|p| (p.0, p.1)).chain(pts.iter().rev().map(|p| (p.0, p.2))).collect();
        if let Ok(g) = path(&area, true) {
            ink(0.14);
            self.rt.FillGeometry(&g, self.br, None);
        }
        // The line ends where it meets a rounded corner; half the stroke stays inside the card.
        let line: Vec<(f32, f32)> = pts.iter().filter(|p| p.1 < p.2 - 0.5 || p.2 > h - 0.1).map(|p| (p.0.clamp(0.8, w - 0.8), p.1.min(p.2 - 0.8))).collect();
        if let Ok(g) = path(&line, false) {
            ink(0.96);
            self.rt.DrawGeometry(&g, self.br, 1.6, None);
        }
    }
    unsafe fn circle(&self, x: f32, y: f32, r: f32, a: f32) {
        self.col(a);
        let e = D2D1_ELLIPSE { point: D2D_POINT_2F { x: self.ox + x, y: self.oy + y }, radiusX: r, radiusY: r };
        self.rt.FillEllipse(&e, self.br);
    }
}

pub struct Island {
    hwnd: HWND,
    cfg: IslandConfig,
    side: Side,
    rgb: (f32, f32, f32),
    d2d: ID2D1Factory,
    dw: IDWriteFactory,
    text: std::rc::Rc<TextCache>,
    wic: Option<IWICImagingFactory>,
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    has_bmp: bool,
    rt: Option<ID2D1DCRenderTarget>,
    /// Wanted and current surface size in pixels.
    px: (i32, i32),
    surf: (i32, i32),
    fonts: Option<Fonts>,
    /// Blurred, saturated, downscaled monitor capture behind the open panel: (w, h, BGRA).
    snap: Option<(i32, i32, Vec<u8>)>,
    /// Mean luminance (0..1) of the backdrop behind the window, from the last capture.
    snap_lum: f32,
    snap_bmp: Option<ID2D1Bitmap>,
    noise_bmp: Option<ID2D1Bitmap>,
    /// Backdrop + tint + grain baked at window size; per-frame fills are then a 1:1 copy.
    glass: Option<([u32; 9], ID2D1Bitmap)>,
    /// Baked panel background (key, bitmap, used the backdrop glass) and the key of the previous frame.
    bg: Option<(Vec<u32>, ID2D1Bitmap, bool)>,
    bg_prev: Option<Vec<u32>>,
    /// Fractional wheel notches not yet applied, and an eased Sound slider: (target id, target, current).
    wheel: Option<(usize, f32, f32)>,
    wheel_hw: Instant,
    /// Cover art per session id with the generation it was decoded from; dropped with the render target.
    arts: std::collections::HashMap<String, (u32, Option<ID2D1Bitmap>)>,
    /// Shell icons by path; dropped whenever the render target is recreated.
    icons: std::collections::HashMap<String, Option<ID2D1Bitmap>>,
    tab: Tab,
    /// Playing sessions that get a full player (1..=MAX_PLAYERS), and paused ones shown as tiles (0..=MAX_TILES).
    players: usize,
    /// Top-dock width of one player: half the old box, grown only when the track text needs it.
    pw: f32,
    tiles: usize,
    /// Player being scrubbed.
    drag_p: usize,
    /// Per session id: eased (x, y, alpha) of its card, for layout animation.
    anim: std::collections::HashMap<String, (f32, f32, f32)>,
    anim_t: Instant,
    animating: bool,
    /// Spotify cover tint: which cover (session id, art gen) was analysed, its colour, and the eased colour in use.
    cov_key: (String, u32),
    /// Palette as 5 rgb triples: glass base, three glows, accent.
    cov_tgt: Option<[f32; 15]>,
    cov_cur: Option<[f32; 15]>,
    /// The top bar's colour, while that module is on.
    bar: Option<[f32; 4]>,
    /// The cover shrunk to 48x48 and blurred (BGRA), and its bitmap on the current render target.
    cov_px: Option<Vec<u8>>,
    cov_bmp: Option<ID2D1Bitmap>,
    /// Row hover lift / press squash progress (0..1) for row `row_i`.
    row_t: f32,
    press_t: f32,
    /// Tab-switch progress (0..1), slide direction, and the clipboard's gliding scroll offset (lines) and speed.
    tab_a: f32,
    tab_dir: f32,
    scroll_f: f32,
    scroll_v: f32,
    row_i: usize,
    row_anim: bool,
    s: f32,
    org: (i32, i32),
    mon: RECT,
    mode: Mode,
    v: f32,
    vel: f32,
    shown: bool,
    off_since: Option<Instant>,
    /// Copy "nudge": keep the peek pill out until this instant, then retract.
    nudge_until: Option<Instant>,
    /// When the window was hidden; the surface is freed 30 s later (kept meanwhile so reopening is instant).
    hid_at: Option<Instant>,
    peek_since: Instant,
    /// Minute shown on the clock pill, to repaint when it changes.
    peek_minute: u16,
    pill_watch: crate::topbar::Watch,
    pill_looked: Instant,
    /// The pointer is close enough to the docked edge to be on its way there.
    near: bool,
    hover: Hover,
    drag: Option<f64>,
    /// (app id, duration) the seek bar belongs to, fixed at mouse-down.
    seek: Option<(String, f64)>,
    /// Row pressed at (screen x, y, index); becomes a drag-out once the mouse moves far enough.
    press: Option<(i32, i32, usize)>,
    /// Where the clipboard is scrolled to (lines); a touchpad stops between lines.
    scroll: f32,
    /// Clipboard filter: 0 all, 1 text, 2 files, 3 images, 4 pinned.
    filter: u8,
    flash: Option<(usize, Instant)>,
    /// Wheel HUD on the media tab: (is brightness, level 0..1, when).
    hud: Option<(bool, f32, Instant)>,
    store: clip::Store,
    /// System glance: previous (idle, total) CPU times, last sample, and when it was taken.
    sys_prev: (u64, u64),
    sys: Option<Sys>,
    /// The System tab on the top edge shows a grid of cards rather than one row.
    sys_tall: bool,
    sys_t: Instant,
    /// GPU / clock counters, opened on the first System-tab sample (None: unavailable).
    perf: Option<sysperf::Perf>,
    perf_tried: bool,
    /// Recent figures per `SYS_ITEMS` entry, newest last.
    sys_hist: [std::collections::VecDeque<f32>; SYS_ITEMS.len()],
    /// Sound tab: playing apps, master (level, muted), brightness (None: no DDC/CI), last refresh,
    /// slider being dragged (channel, or usize::MAX for brightness).
    mix: Vec<mixer::Chan>,
    master: (f32, bool),
    /// Microphone (level, muted); None: no microphone, or mic controls are off.
    mic: Option<(f32, bool)>,
    /// A mic shortcut was just used: the orb shows the level (true) or the mute state until this runs out.
    mic_note: Option<(bool, Instant)>,
    /// Per-monitor brightness, left to right (None: monitor supports neither DDC/CI nor WMI).
    bri: Vec<Option<f32>>,
    mix_t: Instant,
    /// Active playback / capture devices, the open dropdown (true = input) and its first visible row.
    outs: Vec<mixer::Dev>,
    ins: Vec<mixer::Dev>,
    dev_open: Option<bool>,
    /// Sound tab: key of the slider whose colour picker is open.
    tint_open: Option<String>,
    /// Colour in the picker (hue 0..360, saturation, value): keeps the hue while the colour is grey.
    tint_hsv: (f32, f32, f32),
    /// Part of the picker being dragged.
    tint_drag: Option<TintPart>,
    dev_scroll: usize,
    slide: Option<usize>,
    /// "+" app picker: open?, first visible row, cached list (None until scanned), true = mixer pins,
    /// search query, and indexes of `apps` matching it.
    picker: bool,
    pick_scroll: usize,
    apps: Option<Vec<(String, String)>>,
    pick_mix: bool,
    pick_q: String,
    pick_hits: Vec<usize>,
    /// Note being edited on the Notes tab.
    edit: Option<usize>,
    /// The selected Launch profile's name is being typed.
    pedit: bool,
    /// Quick-launch and shelf paths (own file, so a settings save never clobbers them).
    items: Items,
    own_seq: u32,
    worker: Option<media::Worker>,
    last_tick: Instant,
    /// A fullscreen game is in front: stay hidden, never touch its screen.
    exclusive_fs: bool,
    fs_checked: Instant,
    last_draw: Instant,
    dirty: bool,
    timer_ms: u32,
}

impl Island {
    pub fn create(cfg: &IslandConfig) -> Result<Island> {
        unsafe {
            let d2d = crate::gfx::d2d_factory()?;
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let hwnd = create_window()?;
            let _ = AddClipboardFormatListener(hwnd);
            DragAcceptFiles(hwnd, true); // Shelf / Launch drop-in
            if let Err(e) = windows::Win32::System::Ole::OleInitialize(None) {
                crate::warn!("island: OleInitialize failed ({e}); drag-out may not work");
            } // needed by DoDragDrop
            let worker = media::Worker::start(hwnd, WM_MEDIA);
            let now = Instant::now();
            let mut i = Island {
                hwnd,
                side: parse_side(&cfg.side),
                rgb: parse_rgb(&cfg.bg),
                cfg: cfg.clone(),
                d2d,
                text: std::rc::Rc::new(TextCache::new(dw.clone())),
                dw,
                wic: None,
                dc: CreateCompatibleDC(None),
                bmp: HBITMAP::default(),
                old: HGDIOBJ::default(),
                has_bmp: false,
                rt: None,
                px: (1, 1),
                surf: (0, 0),
                fonts: None,
                snap: None,
                snap_lum: 0.2,
                snap_bmp: None,
                noise_bmp: None,
                glass: None,
                bg: None,
                bg_prev: None,
                wheel: None,
                wheel_hw: Instant::now(),
                arts: Default::default(),
                icons: Default::default(),
                tab: Tab::Clip,
                players: 1,
                pw: TOP_MIN_W,
                tiles: 0,
                drag_p: 0,
                anim: Default::default(),
                anim_t: now,
                animating: false,
                cov_key: Default::default(),
                cov_tgt: None,
                cov_px: None,
                cov_bmp: None,
                cov_cur: None,
                bar: None,
                row_t: 0.0,
                press_t: 0.0,
                tab_a: 1.0,
                tab_dir: 1.0,
                scroll_f: 0.0,
                scroll_v: 0.0,
                row_i: 0,
                row_anim: false,
                s: 1.0,
                org: (0, 0),
                mon: RECT::default(),
                mode: Mode::Hidden,
                v: 0.0,
                vel: 0.0,
                shown: false,
                off_since: None,
                nudge_until: None,
                hid_at: None,
                peek_since: now,
                peek_minute: 0,
                pill_watch: Default::default(),
                pill_looked: now,
                near: false,
                hover: Hover::None,
                drag: None,
                seek: None,
                press: None,
                scroll: 0.0,
                filter: 0,
                flash: None,
                hud: None,
                store: clip::Store::load(cfg.history_days),
                sys_prev: (0, 0),
                sys: None,
                sys_tall: false,
                perf: None,
                perf_tried: false,
                sys_hist: Default::default(),
                sys_t: now.checked_sub(Duration::from_secs(5)).unwrap_or(now),
                mix: Vec::new(),
                master: (0.0, false),
                mic: None,
                mic_note: None,
                bri: Vec::new(),
                mix_t: now.checked_sub(Duration::from_secs(5)).unwrap_or(now),
                outs: Vec::new(),
                ins: Vec::new(),
                dev_open: None,
                tint_open: None,
                tint_hsv: (0.0, 0.0, 1.0),
                tint_drag: None,
                dev_scroll: 0,
                slide: None,
                picker: false,
                pick_scroll: 0,
                apps: None,
                pick_mix: false,
                pick_q: String::new(),
                pick_hits: Vec::new(),
                edit: None,
                pedit: false,
                items: Items::load(),
                own_seq: 0,
                worker: Some(worker),
                last_tick: now,
                exclusive_fs: false,
                fs_checked: now - Duration::from_secs(1),
                last_draw: now,
                dirty: false,
                timer_ms: 0,
            };
            i.timer(60);
            Ok(i)
        }
    }

    /// For `--island-snapshot`: draws the open island on `tab` into its own bitmap and returns premultiplied BGRA.
    /// Mixer, notes and launch items are sample data so nothing personal (clipboard history, saved notes) is rendered.
    pub fn snapshot(&mut self, tab: &str) -> Option<(u32, u32, Vec<u8>)> {
        unsafe {
            self.cfg.blur = 0;
            self.side = Side::Top; // the notch-from-the-top layout
            // `clip-3`: the clipboard with three cards.
            if let Some(n) = tab.strip_prefix("clip-").and_then(|n| n.parse::<u32>().ok()) {
                self.cfg.clip_cards = n.clamp(2, 8);
            }
            self.tab = match tab {
                "media" => Tab::Media,
                "sound" | "sound-out" | "sound-in" | "sound-color" => Tab::Sound,
                "launch" => Tab::Launch,
                "system" | "system-row" => Tab::System,
                "notes" | "shelf" => Tab::Shelf,
                _ => Tab::Clip,
            };
            let chan = |n: &str, v: f32, path: String| mixer::Chan { key: n.into(), name: n.into(), path, vol: v, mute: false };
            let appdata = std::env::var("APPDATA").unwrap_or_default();
            let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
            self.mix = vec![
                chan("Spotify", 0.72, format!(r"{appdata}\Spotify\Spotify.exe")),
                chan("Discord", 0.45, format!(r"{local}\Discord\Update.exe")),
            ];
            self.master = (0.6, false);
            self.mic = self.cfg.mic_controls.then_some((0.8, tab == "peek"));
            self.bri = vec![Some(0.72)];
            let dev = |n: &str, on: bool| mixer::Dev { id: n.into(), name: n.into(), on };
            self.outs = vec![dev("Speakers \u{00B7} Realtek Audio", true), dev("Headphones \u{00B7} WH-1000XM5", false), dev("LG ULTRAGEAR \u{00B7} NVIDIA High Definition Audio", false)];
            self.ins = if self.cfg.mic_controls { vec![dev("Microphone \u{00B7} Realtek Audio", false), dev("Headset \u{00B7} WH-1000XM5", true)] } else { Vec::new() };
            self.dev_open = match tab {
                "sound-out" => Some(false),
                "sound-in" => Some(true),
                _ => None,
            };
            if self.dev_open.is_some() {
                self.hover = Hover::DevRow(1);
            }
            for (c, hex) in self.mix.iter().zip(["#39FF14", "#5B1FC4"]) {
                self.items.mix_colors.insert(c.key.clone(), hex.into());
            }
            if tab == "sound-color" {
                self.open_tint(self.mix.first().map(|c| c.key.clone()));
                self.hover = Hover::Pick(TintPart::Reset);
                self.mix[1].mute = true;
            }
            self.items.notes = vec!["Reply to Sam about the build".into(), "Ship 0.5.4, tidy settings".into()];
            let apps = |v: &[&str]| v.iter().map(|p| p.to_string()).collect::<Vec<_>>();
            self.items.profiles = vec![
                Profile { name: "Everyday".into(), apps: apps(&[r"C:\Windows\System32\notepad.exe", r"C:\Windows\System32\calc.exe", r"C:\Windows\explorer.exe"]) },
                Profile { name: "Create".into(), apps: apps(&[r"C:\Windows\System32\mspaint.exe", r"C:\Windows\System32\notepad.exe"]) },
                Profile { name: "Focus".into(), apps: apps(&[r"C:\Windows\System32\calc.exe"]) },
            ];
            self.items.sel = 0;
            let hide: &[&str] = if tab == "system-row" { &["net", "bat", "up"] } else { &[] };
            self.items.sys_hide = hide.iter().map(|k| k.to_string()).collect();
            self.seed_clip(); // never the real history: snapshots get shared
            if self.tab == Tab::Clip {
                self.hover = Hover::Row(1);
            }
            if self.tab == Tab::Media {
                self.seed_media();
            }
            self.mode = if tab == "peek" { Mode::Peek } else { Mode::Open };
            self.show();
            self.v = self.target();
            self.vel = 0.0;
            self.tab_a = 1.0;
            self.sample_sys();
            if self.tab == Tab::System {
                // Rate counters (GPU, clock) need a second sample.
                std::thread::sleep(std::time::Duration::from_millis(500));
                self.sample_sys();
                self.seed_sys();
                self.fit_sys(true);
            }
            // Paint until card fade-ins settle; the hidden layered window may refuse the update, the bitmap is drawn either way.
            for _ in 0..40 {
                let _ = self.paint();
                if !self.animating {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            if self.rt.is_none() || !self.has_bmp {
                return None;
            }
            if std::env::var_os("LUMEN_BENCH").is_some() {
                self.bench(tab);
            }
            let (w, h) = (self.px.0 as u32, self.px.1 as u32);
            let mut info = BITMAPINFO {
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
            let mut px = vec![0u8; (w * h * 4) as usize];
            let _ = GdiFlush();
            // GetDIBits needs the bitmap out of its DC; put it back afterwards.
            SelectObject(self.dc, self.old);
            let rows = GetDIBits(self.dc, self.bmp, 0, h, Some(px.as_mut_ptr() as *mut _), &mut info, DIB_RGB_COLORS);
            SelectObject(self.dc, self.bmp);
            self.hide();
            if rows == 0 {
                return None;
            }
            Some((w, h, px))
        }
    }

    /// Snapshot only: sample clipboard entries, using pictures every Windows install has.
    fn seed_clip(&mut self) {
        let win = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let now = clip::now();
        let e = |ago: u64, s: String, size: u64, kind: u8| clip::Entry { t: now - ago, files: kind > 0, s, size, pin: ago == 340, img: kind == 2 };
        self.store.items = vec![
            e(4, format!(r"{win}\Web\Screen\img100.jpg"), 846_000, 2),
            e(70, format!(r"{win}\Web\Wallpaper\Windows\img0.jpg"), 1_204_000, 2),
            e(340, "Build passed on main.\n\nNext: check the installer on a clean machine, then tag the release and post the notes.".into(), 0, 0),
            e(900, format!(r"{win}\notepad.exe"), 352_000, 1),
            e(4000, "https://learn.microsoft.com/en-us/windows/win32/direct2d/direct2d-portal".into(), 0, 0),
            e(9000, "git status --short".into(), 0, 0),
            e(90000, format!("{win}\\System32\n{win}\\Fonts"), 0, 1),
        ];
    }

    /// Snapshot only: sample figures with some movement, so the cards look like they do in use.
    fn seed_sys(&mut self) {
        let Some(mut s) = self.sys else { return };
        s.gpu = s.gpu.or(Some(0.31));
        s.bat = s.bat.or(Some((88, true)));
        for i in 0..SYS_POINTS {
            let wave = |a: f32, b: f32| (i as f32 * a).sin() * b + (i as f32 * a * 2.7).cos() * b * 0.5;
            let mut p = s;
            p.cpu = 0.16 + wave(0.5, 0.06);
            p.gpu = Some(0.3 + wave(0.3, 0.09));
            p.net = Some(sysperf::Net { mbps: (24.0 + wave(0.4, 14.0)).max(0.0), load: 0.08 });
            self.push_sys(&p);
            self.sys = Some(p);
        }
    }

    /// `LUMEN_BENCH=1 --island-snapshot <tab>`: times full repaints (draw + layered-window update) and prints
    /// avg / p95 / max milliseconds, plus the fps the average allows.
    unsafe fn bench(&mut self, tab: &str) {
        const FRAMES: usize = 200;
        let mut ms: Vec<f64> = Vec::with_capacity(FRAMES);
        for _ in 0..FRAMES {
            let t = Instant::now();
            let _ = self.paint();
            ms.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        // Split: draw only vs EndDraw (software raster).
        let rt = self.rt.clone().unwrap();
        let (mut d, mut e) = (0.0, 0.0);
        for _ in 0..FRAMES {
            let t = Instant::now();
            rt.BindDC(self.dc, &RECT { left: 0, top: 0, right: self.px.0, bottom: self.px.1 }).ok();
            rt.BeginDraw();
            rt.Clear(Some(&color(0.0, 0.0, 0.0, 0.0)));
            let _ = self.draw(&rt);
            d += t.elapsed().as_secs_f64() * 1000.0;
            let t = Instant::now();
            let _ = rt.EndDraw(None, None);
            e += t.elapsed().as_secs_f64() * 1000.0;
        }
        println!("split: draw {:.2} ms, enddraw {:.2} ms", d / FRAMES as f64, e / FRAMES as f64);
        ms.sort_by(|a, b| a.total_cmp(b));
        let avg = ms.iter().sum::<f64>() / FRAMES as f64;
        println!("bench {tab}: avg {avg:.2} ms ({:.0} fps)  p95 {:.2} ms  max {:.2} ms  window {}x{}", 1000.0 / avg, ms[FRAMES * 95 / 100], ms[FRAMES - 1], self.px.0, self.px.1);
    }

    /// For `--island-snapshot media`: one sample Spotify session with a generated cover, so the real Media tab
    /// (cover, colour tint, controls) renders without anything having to be playing.
    fn seed_media(&mut self) {
        if let Some(wk) = self.worker.as_ref() {
            wk.active.store(false, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(600)); // let the worker's first poll finish before overriding it
            *wk.state.lock().unwrap_or_else(|e| e.into_inner()) = vec![media::Media {
                id: "Spotify.exe".into(),
                title: "Neon Drift".into(),
                artist: "Lumen Sample".into(),
                playing: true,
                pos: 71.0,
                dur: 243.0,
                at: Instant::now(),
                art: Some(Arc::new(sample_cover())),
                art_gen: 1,
            }];
        }
        self.step_cover(f32::INFINITY);
    }

    /// Matches a dark top bar. The island's text is light, so a light bar is not followed.
    pub fn set_bar(&mut self, look: Option<crate::look::Look>) {
        let colour = look.map(|l| l.background(false)).filter(|c| !crate::look::is_light([c[0], c[1], c[2]], c[3]));
        if self.bar != colour {
            self.bar = colour;
            self.bg = None;
            self.touch();
        }
    }

    pub fn set_config(&mut self, cfg: &IslandConfig) {
        if cfg.font != self.cfg.font || cfg.font_size != self.cfg.font_size {
            self.fonts = None;
        }
        let reshoot = cfg.blur != self.cfg.blur || cfg.saturation != self.cfg.saturation;
        if cfg.clip_cards != self.cfg.clip_cards {
            self.icons.clear(); // previews are sized to the cards
        }
        self.cfg = cfg.clone();
        if reshoot {
            self.snap = None;
            self.snap_bmp = None;
            self.glass = None;
            self.bg = None;
            self.pill_watch.forget();
        }
        if !cfg.mic_controls {
            self.mic = None;
            self.mic_note = None;
            self.ins.clear();
            self.dev_open = self.dev_open.filter(|&input| !input);
        }
        self.side = parse_side(&cfg.side);
        self.rgb = parse_rgb(&cfg.bg);
        self.store.set_days(cfg.history_days);
        if !self.tabs().iter().any(|t| t.2 == self.tab) {
            self.tab = Tab::Clip;
            self.dev_open = None;
            self.tint_open = None;
        }
        if !cfg.clip_tools || (self.filter == 3 && !cfg.clip_images) {
            self.filter = 0;
        }
        self.clamp_scroll();
        if self.shown {
            let was = (self.org, self.px);
            unsafe { self.place() };
            self.glass = None;
            self.bg = None;
            // Re-shoot only if place() moved/resized the window (snap_lum is measured there); a re-shoot while
            // open would also grab our own panel, and per-slider-tick full-monitor blurs are costly.
            if self.mode == Mode::Open && was != (self.org, self.px) {
                self.snap_bmp = None;
                unsafe { self.capture() };
            }
            self.touch();
        }
    }

    // ---- geometry -------------------------------------------------------------------------

    /// Content box (w, h): wide on the top edge, tall on the sides. Same for both tabs.
    fn cb(&self) -> (f32, f32) {
        let (np, t) = if self.tab == Tab::Media { (self.players.max(1), self.tiles as f32) } else { (1, 0.0) };
        if self.tab == Tab::Sound {
            // Grow sideways so every app column (+ the "+" column) and every brightness pill fits.
            let n = self.bri.len().max(1) as f32;
            let need = self.col_x(self.mix.len() + 1) + COL_W + 14.0 + n * BRI_W + (n - 1.0) * BRI_GAP + PAD;
            let base = if self.side == Side::Top { (TOP_MIN_W, TOP_BOX.1 + DEV_ROW) } else { SIDE_BOX };
            return (base.0.max(need).min(1600.0), base.1);
        }
        if self.tab == Tab::System && self.side == Side::Top {
            return (SYS_BOX.0, if self.sys_tall { SYS_BOX.1 } else { TOP_BOX.1 });
        }
        if self.tab == Tab::Clip && self.side == Side::Top {
            return CLIP_BOX;
        }
        if self.side == Side::Top {
            let w = if self.tab == Tab::Media { self.player_w() * np as f32 + t * (TILE_W + TILE_GAP) } else { TOP_MIN_W };
            (w, TOP_BOX.1)
        } else if t > 0.0 {
            (SIDE_BOX.0, SIDE_BOX.1.max(self.tiles_y() + t * (TILE_H + TILE_GAP) - TILE_GAP + 20.0))
        } else if np > 1 {
            (SIDE_BOX.0, SIDE_BOX.1.max(MULTI_Y + np as f32 * MULTI_H + 20.0))
        } else {
            SIDE_BOX
        }
    }

    /// Sound tab: (track height, app columns that fit incl. master, x of the first brightness pill).
    /// One column after the apps is kept for the "+" pin button.
    fn sound_lay(&self) -> (f32, usize, f32) {
        let (bw, bh) = self.cb();
        let th = (bh - SND_Y - MUTE_D - 40.0).clamp(90.0, 220.0);
        let n = self.bri.len().max(1) as f32;
        let bx = bw - PAD - n * BRI_W - (n - 1.0) * BRI_GAP;
        let fit = ((bx - 14.0 - self.col_x(1) + COL_GAP) / (COL_W + COL_GAP)).max(1.0) as usize;
        (th, 1 + (fit - 1).min(self.mix.len()), bx)
    }

    /// X of brightness pill i.
    fn pill_x(bx: f32, i: usize) -> f32 {
        bx + i as f32 * (BRI_W + BRI_GAP)
    }

    fn col_x(&self, n: usize) -> f32 {
        mix_col_x(n, self.mic.is_some())
    }

    /// Mixer ids shown left to right, for `cols` columns of master + apps.
    fn mix_ids(&self, cols: usize) -> impl Iterator<Item = usize> {
        std::iter::once(0).chain(self.mic.map(|_| MIC)).chain(1..cols.min(self.mix.len() + 1))
    }

    /// Stores a fresh mic state, resizing the open mixer when the mic column comes or goes.
    fn put_mic(&mut self, mic: Option<(f32, bool)>) {
        let resize = mic.is_some() != self.mic.is_some();
        self.mic = mic;
        if resize && self.shown && self.tab == Tab::Sound {
            unsafe { self.place() };
        }
    }

    /// Changes the mic, then reads it back: the island must never claim a mute that did not happen.
    fn write_mic(&mut self, v: Option<f32>, mute: Option<bool>) {
        mixer::set_mic(v, mute);
        MIC_GEN.fetch_add(1, Ordering::AcqRel);
        self.put_mic(mixer::mic());
    }

    /// A global mic shortcut: applies it and pops the orb out to show the result.
    pub fn mic_key(&mut self, key: MicKey) {
        let Some((v, mute)) = mixer::mic() else {
            crate::warn!("mic shortcut ignored: no microphone");
            return;
        };
        if self.wheel.is_some_and(|w| w.0 == MIC) {
            self.wheel = None;
        }
        match key {
            MicKey::Mute => self.write_mic(None, Some(!mute)),
            MicKey::Up => self.write_mic(Some(v + MIC_STEP), None),
            MicKey::Down => self.write_mic(Some(v - MIC_STEP), None),
        }
        let now = Instant::now();
        self.mic_note = Some((key != MicKey::Mute, now));
        // Never over a fullscreen game: the shortcut still works there, just without the orb.
        if self.mode != Mode::Open && !crate::fullscreen::any() {
            self.peek_since = now;
            self.set_mode(Mode::Peek);
            self.nudge_until = Some(now + MIC_NUDGE);
        }
        if self.shown {
            self.touch();
        }
    }

    fn sample_mix(&mut self) {
        if sample_mix_async(self.hwnd, self.items.mix_pins.clone(), self.cfg.mic_controls) {
            self.mix_t = Instant::now();
        }
    }

    fn devs(&self, input: bool) -> &[mixer::Dev] {
        if input { &self.ins } else { &self.outs }
    }

    fn dev_pill(&self, input: bool) -> (f32, f32) {
        dev_pill(self.cb().0, !self.ins.is_empty(), input)
    }

    fn dev_list(&self, input: bool) -> (f32, f32, f32, f32, usize) {
        let (bw, bh) = self.cb();
        dev_list(bw, bh, !self.ins.is_empty(), input, self.devs(input).len())
    }

    /// Opens a device list with the device in use in view.
    fn open_devs(&mut self, input: bool) {
        let rows = self.dev_list(input).4;
        let on = self.devs(input).iter().position(|d| d.on).unwrap_or(0);
        self.dev_scroll = (on + 1).saturating_sub(rows);
        self.dev_open = Some(input);
    }

    /// A click while a device list is open: picks a row or moves to the other list; anywhere else only closes it.
    fn dev_click(&mut self, open: bool, hit: Hover) {
        self.dev_open = None;
        match hit {
            Hover::Dev(input) if input != open => self.open_devs(input),
            Hover::DevRow(k) => {
                if let Some(d) = self.devs(open).get(k).filter(|d| !d.on) {
                    switch_device_async(self.hwnd, d.id.clone());
                }
            }
            _ => {}
        }
    }

    /// Sound tab, device row: a dropdown for the output and one for the input.
    unsafe fn draw_devs(&self, c: &Ctx, fo: &Fonts) {
        for input in [false, true] {
            let devs = self.devs(input);
            if input && devs.is_empty() {
                continue;
            }
            let (x, w) = self.dev_pill(input);
            let open = self.dev_open == Some(input);
            let hot = self.hover == Hover::Dev(input);
            let a = if open || hot { 1.0 } else { 0.7 };
            c.rrect(x, CHIP_Y, w, CHIP_H, 8.0, if open { 0.16 } else if hot { 0.12 } else { 0.06 });
            c.text(if input { MIC_ON } else { "\u{E767}" }, &fo.icon_sm, x + 6.0, CHIP_Y, 18.0, CHIP_H, a);
            let name = devs.iter().find(|d| d.on).map_or(if input { "No input device" } else { "No output device" }, |d| d.name.as_str());
            c.text(name, &fo.label, x + 29.0, CHIP_Y, w - 55.0, CHIP_H, a);
            if !devs.is_empty() {
                c.text(if open { "\u{E70E}" } else { "\u{E70D}" }, &fo.icon_sm, x + w - 24.0, CHIP_Y, 18.0, CHIP_H, a * 0.8);
            }
        }
    }

    fn popover_rgb(&self, c: &Ctx) -> (f32, f32, f32) {
        let t = self.tint();
        list_rgb((t.0, t.1, t.2), c.fg)
    }

    /// Opaque floating panel with a hairline edge, for anything opened over the faders.
    unsafe fn popover(&self, c: &Ctx, x: f32, y: f32, w: f32, h: f32) {
        let fill = self.popover_rgb(c);
        for (grow, rgb, a) in [(1.0, fill, 1.0), (1.0, c.fg, 0.2), (0.0, fill, 1.0), (0.0, c.fg, 0.08)] {
            c.br.SetColor(&color(rgb.0, rgb.1, rgb.2, a * c.alpha));
            let r = rect(c.ox + x - grow, c.oy + y - grow, w + 2.0 * grow, h + 2.0 * grow);
            c.rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 12.0 + grow, radiusY: 12.0 + grow }, c.br);
        }
    }

    /// Key a slider's colour is stored under; None for a column that is gone.
    fn tint_key(&self, n: usize) -> Option<String> {
        match n {
            0 => Some("@master".into()),
            MIC => Some("@mic".into()),
            _ => self.mix.get(n - 1).map(|c| c.key.clone()),
        }
    }

    /// Top-left of the open colour picker: just above its button, kept inside the panel.
    fn tint_box(&self) -> Option<(f32, f32)> {
        let key = self.tint_open.as_ref()?;
        let (th, cols, _) = self.sound_lay();
        let n = self.mix_ids(cols).find(|&n| self.tint_key(n).as_ref() == Some(key))?;
        let x = self.col_x(n) + (COL_W - TINT_BOX.0) / 2.0;
        Some((x.clamp(PAD, self.cb().0 - PAD - TINT_BOX.0), SND_Y + th + 2.0 - TINT_BOX.1))
    }

    /// The open colour picker, over the faders.
    unsafe fn draw_tints(&self, c: &Ctx, fo: &Fonts) -> Result<()> {
        let (Some((x, y)), Some(key)) = (self.tint_box(), self.tint_open.as_ref()) else { return Ok(()) };
        self.popover(c, x, y, TINT_BOX.0, TINT_BOX.1);
        let set = self.items.mix_colors.get(key);
        let (h, s, v) = self.tint_hsv;
        let rgb = |h, s, v| <(f32, f32, f32)>::from(crate::theme::hsv(h, s, v));
        let stop = |(r, g, b): (f32, f32, f32), a: f32| (r, g, b, a);
        // Shade square: the hue, washed out to white on the left and to black at the bottom.
        let (fx, fy, fw, fh) = TINT_FIELD;
        let field = (x + fx, y + fy, fw, fh);
        c.gradient(&[stop(INK_LIGHT, 1.0), stop(rgb(h, 1.0, 1.0), 1.0)], false, field, 7.0)?;
        c.gradient(&[(0.0, 0.0, 0.0, 0.0), (0.0, 0.0, 0.0, 1.0)], true, field, 7.0)?;
        let (hx, hy, hw, hh) = TINT_HUE;
        let hues: Vec<_> = (0..=6).map(|i| stop(rgb(i as f32 * 60.0, 1.0, 1.0), 1.0)).collect();
        c.gradient(&hues, false, (x + hx, y + hy, hw, hh), hh / 2.0)?;
        c.handle(rgb(h, s, v), x + fx + fw * s, y + fy + fh * (1.0 - v));
        c.handle(rgb(h, 1.0, 1.0), x + hx + hw * h / 360.0, y + hy + hh / 2.0);
        // Current colour, its code, and the way back to the plain fill.
        let (rx, ry, rw, rh) = TINT_RESET;
        c.circle(x + fx + 8.0, y + ry + rh / 2.0, 8.0, 0.25);
        c.disc(set.map_or(c.fg, |hex| parse_rgb(hex)), x + fx + 8.0, y + ry + rh / 2.0, 7.0, 1.0);
        c.text(set.map_or("Plain", String::as_str), &fo.small, x + fx + 23.0, y + ry + 3.0, 100.0, 16.0, 0.85);
        if set.is_some() {
            let hot = self.hover == Hover::Pick(TintPart::Reset);
            c.rrect(x + rx, y + ry, rw, rh, rh / 2.0, if hot { 0.2 } else { 0.09 });
            c.text("Reset", &fo.center, x + rx, y + ry + 2.5, rw, 16.0, if hot { 1.0 } else { 0.75 });
        }
        Ok(())
    }

    /// Opens the colour picker for a slider key (or closes it), starting from the slider's colour.
    fn open_tint(&mut self, key: Option<String>) {
        let hex = key.as_ref().and_then(|k| self.items.mix_colors.get(k));
        self.tint_hsv = hex.and_then(|h| crate::theme::parse_hex(h)).map_or((0.0, 0.0, 1.0), crate::theme::to_hsv);
        self.tint_open = key;
    }

    /// Colours the slider from a panel point while a part of the picker is held.
    fn tint_to(&mut self, x: f32, y: f32) {
        let (Some(part), Some((px, py)), Some(key)) = (self.tint_drag, self.tint_box(), self.tint_open.clone()) else { return };
        self.tint_hsv = tint_pick(part, x - px, y - py, self.tint_hsv);
        let (h, s, v) = self.tint_hsv;
        self.items.set_tint(&key, Some(&crate::theme::to_hex(crate::theme::hsv(h, s, v))));
    }

    /// Lets go of the colour picker and stores the colour; true if it was held.
    fn end_tint_drag(&mut self) -> bool {
        let held = self.tint_drag.take().is_some();
        if held {
            self.items.save();
        }
        held
    }

    /// The open device list, over the faders.
    unsafe fn draw_dev_list(&self, c: &Ctx, fo: &Fonts) {
        let Some(input) = self.dev_open else { return };
        let (x, y, w, h, rows) = self.dev_list(input);
        self.popover(c, x, y, w, h);
        let devs = self.devs(input);
        for (i, (k, d)) in devs.iter().enumerate().skip(self.dev_scroll).take(rows).enumerate() {
            let ry = y + DEV_PAD + i as f32 * DEV_H;
            let hot = self.hover == Hover::DevRow(k);
            if hot {
                c.rrect(x + DEV_PAD, ry, w - 2.0 * DEV_PAD, DEV_H, 8.0, 0.12);
            }
            if d.on {
                c.text("\u{E73E}", &fo.icon_sm, x + DEV_PAD + 6.0, ry, 18.0, DEV_H, 1.0);
            }
            c.text(&d.name, &fo.label, x + DEV_PAD + 30.0, ry, w - 2.0 * DEV_PAD - 40.0, DEV_H, if d.on || hot { 1.0 } else { 0.75 });
        }
        // Thin scroll indicator when the list overflows.
        if devs.len() > rows {
            let track = rows as f32 * DEV_H;
            let th = (track * rows as f32 / devs.len() as f32).max(16.0);
            let ty = y + DEV_PAD + (track - th) * self.dev_scroll as f32 / (devs.len() - rows) as f32;
            c.rrect(x + w - 5.0, ty, 3.0, th, 1.5, 0.3);
        }
    }

    /// Level 0..1 from a y inside a track of height th starting at SND_Y.
    fn level(y: f32, th: f32) -> f32 {
        (1.0 - (y - SND_Y) / th).clamp(0.0, 1.0)
    }

    /// Drag/click on slider n (or usize::MAX - i for monitor i's brightness) at y.
    fn slide_to(&mut self, n: usize, y: f32) {
        let (th, ..) = self.sound_lay();
        self.wheel = None;
        if n > usize::MAX - 64 {
            self.set_level(n, Self::level(y, th + MUTE_D + 6.0), true);
            return;
        }
        self.set_level(n, Self::level(y, th), true);
    }

    /// Current level of mixer id `n` (0 master, MIC microphone, i+1 app i, usize::MAX-i brightness i).
    fn level_of(&self, n: usize) -> Option<f32> {
        if n > usize::MAX - 64 {
            return self.bri.get(usize::MAX - n).copied().flatten();
        }
        if n == MIC {
            return self.mic.map(|m| m.0);
        }
        if n == 0 { Some(self.master.0) } else { self.mix.get(n - 1).map(|c| c.vol) }
    }

    /// Sets a level on screen; `hw` also pushes it to the device (callers throttle easing frames).
    fn set_level(&mut self, n: usize, v: f32, hw: bool) {
        if n > usize::MAX - 64 {
            let i = usize::MAX - n;
            if let Some(b) = self.bri.get_mut(i) {
                *b = Some(v);
                if hw { push_brightness(i, v); }
            }
            return;
        }
        if n == MIC {
            // Unlike the speakers, moving the fader keeps the mute: a mic must not go live by accident.
            if let Some(m) = self.mic.as_mut() {
                m.0 = v;
                if hw {
                    mixer::set_mic(Some(v), None);
                    MIC_GEN.fetch_add(1, Ordering::AcqRel);
                }
            }
            return;
        }
        if n == 0 {
            self.master = (v, false);
            if hw { mixer::set_master(Some(v), Some(false)); }
        } else if let Some(ch) = self.mix.get_mut(n - 1) {
            ch.vol = v;
            ch.mute = false;
            if hw { mixer::set_app(&ch.key, Some(v), Some(false)); }
        }
    }

    fn toggle_mute(&mut self, n: usize) {
        self.wheel = None;
        if n == MIC {
            if let Some((_, mute)) = self.mic {
                self.write_mic(None, Some(!mute));
            }
            return;
        }
        if n == 0 {
            self.master.1 = !self.master.1;
            mixer::set_master(None, Some(self.master.1));
        } else if let Some(ch) = self.mix.get_mut(n - 1) {
            ch.mute = !ch.mute;
            mixer::set_app(&ch.key, None, Some(ch.mute));
        }
    }

    /// Width of one player on the top dock: the full box alone, narrower when they share.
    fn player_w(&self) -> f32 {
        self.pw
    }

    /// Y where the tile column starts on a side dock.
    fn tiles_y(&self) -> f32 {
        if self.players.max(1) == 1 { SIDE_TILES_Y } else { MULTI_Y + self.players as f32 * MULTI_H + 8.0 }
    }

    /// Card rect (x, y, w, h) of media tile `i` in content coordinates.
    fn tile(&self, i: usize) -> (f32, f32, f32, f32) {
        let i = i as f32;
        if self.side == Side::Top {
            (self.player_w() * self.players.max(1) as f32 - PAD + TILE_GAP + i * (TILE_W + TILE_GAP), 58.0, TILE_W, 178.0)
        } else {
            (PAD, self.tiles_y() + i * (TILE_H + TILE_GAP), SIDE_BOX.0 - 2.0 * PAD, TILE_H)
        }
    }

    /// Sessions with the playing ones first (stable), so paused ones fall to tiles.
    fn ordered(&self) -> Vec<media::Media> {
        let Some(wk) = self.worker.as_ref() else { return Vec::new() };
        let mut v = wk.state.lock().unwrap_or_else(|e| e.into_inner()).clone();
        v.sort_by_key(|m| !m.playing);
        v
    }

    /// (players, tiles) for a session list already ordered playing-first.
    fn counts(v: &[media::Media]) -> (usize, usize) {
        let playing = v.iter().filter(|m| m.playing).count();
        let np = playing.clamp(1, MAX_PLAYERS).min(v.len());
        (np, (v.len() - np).min(MAX_TILES))
    }

    /// Width one top-dock player needs: art + text, never below the minimum, capped per layout.
    fn fit(v: &[media::Media], np: usize) -> f32 {
        let est = |s: &str, per: f32| s.chars().map(|c| if c.is_ascii() { per } else { per * 1.9 }).sum::<f32>();
        let need = v.iter().take(np).map(|m| est(&m.title, 7.4).max(est(&m.artist, 6.4)).max(150.0)).fold(0.0, f32::max);
        let cap = if np == 1 { TOP_MAX_W } else { MULTI_W };
        (218.0 + need + PAD + 8.0).clamp(TOP_MIN_W, cap)
    }

    /// Resizes the panel when the number of players or tiles it should show changes.
    unsafe fn sync_tiles(&mut self) {
        let v = self.ordered();
        let (p, t) = Self::counts(&v);
        let p = p.max(1);
        let pw = Self::fit(&v, p);
        if t != self.tiles || p != self.players || (pw - self.pw).abs() > 0.5 {
            self.tiles = t;
            self.players = p;
            self.pw = pw;
            if self.tab == Tab::Media && self.shown {
                self.place();
            }
        }
    }

    fn win_design(&self) -> (f32, f32) {
        let (w, h) = self.cb();
        if self.side == Side::Top { (w + 2.0 * F, h) } else { (w, h + 2.0 * F) }
    }

    /// Panel-local (u along the depth axis, t along the edge from its centre) to window design coords.
    fn m(&self, u: f32, t: f32) -> (f32, f32) {
        let (w, h) = self.cb();
        match self.side {
            Side::Left => (u, F + h / 2.0 + t),
            Side::Right => (w - u, F + h / 2.0 + t),
            Side::Top => (F + w / 2.0 + t, u),
        }
    }

    /// Where the content box starts inside the window.
    fn co(&self) -> (f32, f32) {
        if self.side == Side::Top { (F, 0.0) } else { (0.0, F) }
    }

    fn maxes(&self) -> (f32, f32) {
        let (w, h) = self.cb();
        if self.side == Side::Top { (h, w / 2.0) } else { (w, h / 2.0) }
    }

    fn clip_grid(&self) -> ClipGrid {
        let (bw, bh) = self.cb();
        ClipGrid::new(bw, bh, self.side == Side::Top, self.cfg.clip_cards as usize)
    }

    /// Keeps the clipboard scroll in range after cards went away.
    fn clamp_scroll(&mut self) {
        self.scroll = self.scroll.min(self.clip_grid().max_scroll(self.view().len()) as f32);
    }

    /// Back to the newest card, without a glide.
    fn reset_scroll(&mut self) {
        self.scroll = 0.0;
        self.scroll_f = 0.0;
        self.scroll_v = 0.0;
    }

    /// The cards move under a still cursor: hover follows what is under it now.
    fn rehover(&mut self) {
        let mut pt = POINT::default();
        // A pressed card keeps its press, it may become a drag.
        if self.press.is_some() || unsafe { GetCursorPos(&mut pt) }.is_err() || !unsafe { ScreenToClient(self.hwnd, &mut pt) }.as_bool() {
            return;
        }
        let (ox, oy) = self.co();
        self.hover = self.hit(pt.x as f32 / self.s - ox, pt.y as f32 / self.s - oy);
    }

    /// Enabled tabs with their x and width; Clip and Media are always there.
    fn tabs(&self) -> Vec<(f32, f32, Tab)> {
        let c = &self.cfg;
        let mut x = PAD;
        let mut v = Vec::new();
        for t in [Tab::Clip, Tab::Media, Tab::Sound, Tab::Launch, Tab::System, Tab::Shelf] {
            let on = match t {
                Tab::Sound => c.media_controls,
                Tab::Launch => c.tab_launch,
                Tab::System => c.tab_system,
                Tab::Shelf => c.tab_shelf,
                _ => true,
            };
            if on {
                let w = if c.tab_icons { 38.0 } else { t.width() };
                v.push((x, w, t));
                x += w + TAB_GAP;
            }
        }
        // Icon tabs are narrow: centre the row instead of hugging the left edge.
        if c.tab_icons {
            let shift = ((self.cb().0 - (x - TAB_GAP + PAD)) / 2.0).max(0.0);
            for t in &mut v {
                t.0 += shift;
            }
        }
        v
    }

    /// Store indexes shown by the current clipboard filter, newest first.
    fn view(&self) -> Vec<usize> {
        let f = if self.cfg.clip_tools { self.filter } else { 0 };
        self.store
            .items
            .iter()
            .enumerate()
            .filter(|(_, e)| match f {
                1 => !e.files,
                2 => e.files && !e.img,
                3 => e.img,
                4 => e.pin,
                _ => true,
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Filter chips on the clipboard strip: (filter id, label, width).
    fn chips(&self) -> Vec<(u8, &'static str, f32)> {
        let mut v = vec![(0, "All", 40.0), (1, "Text", 46.0), (2, "Files", 48.0)];
        if self.cfg.clip_images {
            v.push((3, "Images", 60.0));
        }
        v.push((4, "Pinned", 60.0));
        v
    }

    /// Layout of player `i`; players share the box equally, tiles get the extra space cb() adds.
    fn lay_n(&self, i: usize) -> Lay {
        let i = i as f32;
        if self.side == Side::Top {
            let pw = self.player_w();
            let x0 = i * pw;
            let tx = x0 + 218.0;
            let tw = pw - PAD - 218.0;
            let mid = tx + tw / 2.0;
            Lay { art: (x0 + PAD, 62.0, 170.0), tx, tw, ty: 66.0, sy: 150.0, cy: 206.0, cxs: [mid - 64.0, mid, mid + 64.0] }
        } else if self.players.max(1) == 1 {
            let w = SIDE_BOX.0;
            Lay { art: ((w - 200.0) / 2.0, 60.0, 200.0), tx: PAD, tw: w - 2.0 * PAD, ty: 276.0, sy: 340.0, cy: 408.0, cxs: [w / 2.0 - 60.0, w / 2.0, w / 2.0 + 60.0] }
        } else {
            let w = SIDE_BOX.0;
            let y0 = MULTI_Y + i * MULTI_H;
            Lay { art: (PAD, y0 + 6.0, 84.0), tx: PAD + 100.0, tw: w - PAD - 124.0, ty: y0 + 4.0, sy: y0 + 72.0, cy: y0 + 140.0, cxs: [w / 2.0 - 60.0, w / 2.0, w / 2.0 + 60.0] }
        }
    }

    /// (id, duration) of player `i`.
    fn nth(&self, i: usize) -> Option<(String, f64)> {
        self.ordered().get(i).map(|x| (x.id.clone(), x.dur))
    }

    /// Id of tile `i`, which follows the players.
    fn sec_id(&self, i: usize) -> Option<String> {
        self.ordered().get(self.players.max(1) + i).map(|x| x.id.clone())
    }

    fn media_len(&self) -> usize {
        self.worker.as_ref().and_then(|w| Some(w.state.lock().unwrap_or_else(|e| e.into_inner()).len())).unwrap_or(0)
    }

    /// (depth, half-length, openness 0..1) for the current spring value.
    fn shape(&self) -> (f32, f32, f32) {
        let (emax, hmax) = self.maxes();
        let v = self.v;
        if v <= 0.0 {
            return (0.0, 0.0, 0.0);
        }
        let (pe, ph) = peek_dims(&self.cfg.peek);
        if v < PEEK {
            let q = v / PEEK;
            return (pe * q, ph * q, 0.0);
        }
        let p = (v - PEEK) / (1.0 - PEEK);
        let k = p.clamp(0.0, 1.0);
        let lerp = |a: f32, b: f32| a + (b - a) * p;
        (lerp(pe, emax).clamp(0.0, emax), lerp(ph, hmax).clamp(0.0, hmax), k)
    }

    fn bounds(&self, ext: f32, hh: f32) -> (f32, f32, f32, f32) {
        let a = self.m(0.0, -hh);
        let b = self.m(ext, hh);
        (a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1))
    }

    fn screen_rect(&self, ext: f32, hh: f32, slop: i32) -> RECT {
        let (l, t, r, b) = self.bounds(ext, hh);
        let s = self.s;
        RECT {
            left: self.org.0 + (l * s) as i32 - slop,
            top: self.org.1 + (t * s) as i32 - slop,
            right: self.org.0 + (r * s).ceil() as i32 + slop,
            bottom: self.org.1 + (b * s).ceil() as i32 + slop,
        }
    }

    unsafe fn place(&mut self) {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            self.mon = mi.rcMonitor;
        }
        let (mw, mh) = ((self.mon.right - self.mon.left) as f32, (self.mon.bottom - self.mon.top) as f32);
        let (ww, wh) = self.win_design();
        self.s = (GetDpiForSystem() as f32 / 96.0 * self.cfg.scale).min(mw / ww).min(mh / wh).max(0.3);
        let (pw, ph) = ((ww * self.s).ceil() as i32, (wh * self.s).ceil() as i32);
        self.px = (pw, ph);
        let (cx, cy) = (self.mon.left + (mw as i32 - pw) / 2, self.mon.top + (mh as i32 - ph) / 2);
        self.org = match self.side {
            Side::Left => (self.mon.left, cy),
            Side::Right => (self.mon.right - pw, cy),
            Side::Top => (cx, self.mon.top),
        };
    }

    // ---- state ----------------------------------------------------------------------------

    fn instant(&self) -> bool {
        self.cfg.animation == "none" || self.cfg.animation_ms == 0
    }

    fn target(&self) -> f32 {
        match self.mode {
            Mode::Hidden => 0.0,
            Mode::Peek => PEEK,
            Mode::Open => 1.0,
        }
    }

    fn touch(&mut self) {
        self.dirty = true;
        // Paint right away (not on the next timer tick) so input feels instant; the tick catches the rest.
        if self.shown && self.last_draw.elapsed() >= Duration::from_millis(8) {
            unsafe {
                if self.paint().is_ok() {
                    self.dirty = false;
                    self.last_draw = Instant::now();
                }
            }
        }
        self.timer(16);
    }

    fn timer(&mut self, ms: u32) {
        PACER.set_fast(ms <= 16);
        if self.timer_ms != ms {
            self.timer_ms = ms;
            unsafe { SetTimer(self.hwnd, T_TICK, ms, None) };
        }
    }

    fn set_mode(&mut self, m: Mode) {
        if self.mode == m {
            return;
        }
        let was = self.mode;
        if m != Mode::Open {
            self.end_pedit();
        }
        self.mode = m;
        self.off_since = None;
        self.nudge_until = None;
        self.press = None;
        self.seek = None;
        unsafe {
            if was == Mode::Hidden && !self.shown {
                self.show();
            }
            if let Some(wk) = &self.worker {
                wk.active.store(m != Mode::Hidden, Ordering::Relaxed);
                if m != Mode::Hidden {
                    wk.send(media::Cmd::Refresh);
                }
            }
            if m != Mode::Open {
                self.dev_open = None;
                self.tint_open = None;
                self.hover = Hover::None;
                if self.drag.take().is_some() | self.end_tint_drag() {
                    let _ = ReleaseCapture();
                }
                self.store.save();
            }
        }
        if m == Mode::Peek && self.cfg.mic_controls {
            self.sample_mix(); // the orb shows a muted mic
        }
        if m != Mode::Hidden {
            self.step_cover(f32::INFINITY); // first paint already has the right colour
        }
        if m == Mode::Peek && self.cfg.peek == "clock" {
            unsafe { self.capture() };
        }
        if m == Mode::Open {
            unsafe { self.capture() };
            self.reset_scroll();
            self.tab_a = 1.0;
        }
        if self.instant() {
            self.v = self.target();
            self.vel = 0.0;
        }
        self.touch();
    }

    /// Picks the System tab's height for the cards it shows. While the tab is open it only grows (`shrink` false):
    /// a shorter panel would slip out from under the pointer.
    unsafe fn fit_sys(&mut self, shrink: bool) {
        if self.tab != Tab::System {
            return;
        }
        if self.sys.is_none() {
            self.sample_sys();
        }
        let Some(s) = self.sys else { return };
        let n = SYS_ITEMS.iter().filter(|(k, _)| self.items.sys_shown(k) && s.level(k).is_some()).count();
        let tall = n > SYS_ROW || (self.sys_tall && !shrink);
        if tall != self.sys_tall {
            self.sys_tall = tall;
            if self.shown {
                self.place();
            }
        }
    }

    unsafe fn show(&mut self) {
        let v = self.ordered();
        let (p, t) = Self::counts(&v);
        self.players = p.max(1);
        self.tiles = t;
        self.pw = Self::fit(&v, self.players);
        self.fit_sys(true);
        self.place();
        let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        self.shown = true;
    }

    unsafe fn hide(&mut self) {
        let _ = ShowWindow(self.hwnd, SW_HIDE);
        self.shown = false;
        self.animating = false;
        self.hid_at = Some(Instant::now());
    }

    unsafe fn release_surface(&mut self) {
        self.rt = None;
        self.snap_bmp = None;
        self.glass = None;
            self.bg = None;
        self.noise_bmp = None;
        self.cov_bmp = None;
            self.bg = None;
        self.arts.clear();
        self.fonts = None;
        if self.has_bmp {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp);
            self.has_bmp = false;
        }
        self.surf = (0, 0);
    }

    /// Advances the spring. Returns true while something moved.
    fn step(&mut self, dt: f32) -> bool {
        let t = self.target();
        if self.instant() {
            let moved = self.v != t;
            self.v = t;
            self.vel = 0.0;
            return moved;
        }
        if self.v == t && self.vel == 0.0 {
            return false;
        }
        // Slower, springier morph: the pill stretches out and settles with a little bounce.
        let omega = 6.0 / (self.cfg.animation_ms.max(1) as f32 * 1.9 / 1000.0);
        let zeta = if self.cfg.animation == "liquid" { 0.42 } else { 0.68 };
        let mut left = dt;
        while left > 0.0 {
            let h = left.min(0.008);
            left -= h;
            let a = -omega * omega * (self.v - t) - 2.0 * zeta * omega * self.vel;
            self.vel += a * h;
            self.v += self.vel * h;
        }
        if self.v < 0.0 {
            self.v = 0.0;
            self.vel = 0.0;
        }
        self.v = self.v.min(1.25);
        if (self.v - t).abs() < 0.002 && self.vel.abs() < 0.01 {
            self.v = t;
            self.vel = 0.0;
        }
        true
    }

    /// Spotify cover tint: reads the front player's cover once per track, then eases the glass colour to it.
    /// Returns true while the colour is still moving. `dt` of infinity snaps.
    fn step_cover(&mut self, dt: f32) -> bool {
        let front = if self.cfg.cover_colors { self.ordered().into_iter().next() } else { None };
        let key = front.as_ref().map(|m| (m.id.clone(), m.art_gen)).unwrap_or_default();
        if key != self.cov_key {
            if self.wic.is_none() {
                self.wic = unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok() };
            }
            let art = front.and_then(|m| m.art);
            self.cov_tgt = match (&self.wic, &art) {
                (Some(wic), Some(b)) => unsafe { cover_palette(wic, b) },
                _ => None,
            };
            self.cov_px = match (&self.wic, &art) {
                (Some(wic), Some(b)) => unsafe { cover_blur(wic, b) },
                _ => None,
            };
            self.cov_bmp = None;
            self.bg = None;
            self.cov_key = key;
        }
        let (Some(t), Some(c)) = (self.cov_tgt, self.cov_cur) else {
            // Switching on or off is immediate; only cover-to-cover changes ease.
            self.cov_cur = self.cov_tgt;
            return false;
        };
        let k = 1.0 - (-dt * 9.0).exp();
        let mut n = c;
        for i in 0..15 {
            n[i] += (t[i] - c[i]) * k;
        }
        if (0..15).all(|i| (t[i] - n[i]).abs() < 0.004) {
            n = t;
        }
        self.cov_cur = Some(n);
        n != t
    }

    /// Eases the hovered row's lift and the pressed row's squash; true while still moving.
    fn step_rows(&mut self, dt: f32) -> bool {
        let k = dt / (self.cfg.animation_ms.max(1) as f32 / 1000.0);
        let instant = self.instant();
        let mut tgt = 0.0;
        if let Hover::Row(i) = self.hover {
            if i != self.row_i {
                self.row_i = i;
                self.row_t = 0.0;
            }
            tgt = 1.0;
        }
        let ptgt = if self.press.is_some() { 1.0 } else { 0.0 };
        let ease = |v: f32, t: f32| if instant { t } else if v < t { (v + k).min(t) } else { (v - k).max(t) };
        let (a, b) = (ease(self.row_t, tgt), ease(self.press_t, ptgt));
        let mut moving = a != self.row_t || b != self.press_t;
        self.row_t = a;
        self.press_t = b;
        // Tab slide/fade-in.
        if self.tab_a < 1.0 {
            self.tab_a = if instant { 1.0 } else { (self.tab_a + dt / 0.2).min(1.0) };
            moving = true;
        }
        // Smooth scroll: glide to the target line, keeping the speed when the wheel moves it on.
        if self.scroll_f != self.scroll {
            (self.scroll_f, self.scroll_v) = glide(self.scroll_f, self.scroll_v, self.scroll, dt);
            if instant || ((self.scroll - self.scroll_f).abs() < 0.002 && self.scroll_v.abs() < 0.05) {
                self.scroll_f = self.scroll;
                self.scroll_v = 0.0;
            }
            self.rehover();
            moving = true;
        }
        moving
    }

    fn tick(&mut self) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f32().min(0.1);
        self.last_tick = now;
        if now.duration_since(self.fs_checked) >= Duration::from_millis(500) {
            self.fs_checked = now;
            self.exclusive_fs = crate::fullscreen::any();
        }
        if self.exclusive_fs {
            // Windows over an exclusive-fullscreen game make it flicker or drop out of fullscreen.
            self.set_mode(Mode::Hidden);
            if self.shown {
                unsafe { self.hide() };
            }
            self.dirty = false;
            self.timer(500);
            return;
        }
        unsafe { self.pointer(now) };
        if self.mode == Mode::Peek {
            let minute = unsafe { GetLocalTime() }.wMinute;
            if minute != self.peek_minute {
                self.peek_minute = minute;
                self.dirty = true;
            }
            if self.cfg.peek == "clock" && self.shown && now.duration_since(self.pill_looked) >= PILL_LOOK {
                self.pill_looked = now;
                let (pe, ph) = peek_dims(&self.cfg.peek);
                if self.pill_watch.due(crate::topbar::under(self.screen_rect(pe, ph, 0))) {
                    unsafe { self.capture() };
                    self.pill_watch.taken();
                    self.dirty = true;
                }
            }
        }
        let moving = self.step(dt) | self.step_cover(dt);
        self.row_anim = self.step_rows(dt);
        if let Some((id, t, c)) = self.wheel {
            let c = if (t - c).abs() < 0.002 { t } else { c + (t - c) * (1.0 - (-dt * 18.0).exp()) };
            self.wheel = (c != t).then_some((id, t, c));
            // Device calls are slow (session enumeration); push every ~50 ms and on the last frame.
            let hw = c == t || self.wheel_hw.elapsed() >= Duration::from_millis(50);
            if hw { self.wheel_hw = now; }
            self.set_level(id, c, hw);
            // Only the media-tab wheel drives the HUD; Sound-tab faders must not hijack it.
            if let Some((bright, _, _)) = self.hud {
                if if bright { id == usize::MAX - mixer::monitor_of(self.hwnd) } else { id == 0 } {
                    self.hud = Some((bright, c, now));
                }
            }
            self.dirty = true;
        }
        let mut flashing = false;
        if let Some((_, t)) = self.flash {
            if t.elapsed() < Duration::from_millis(900) {
                flashing = true;
            } else {
                self.flash = None;
                self.dirty = true;
            }
        }
        if let Some((_, t)) = self.mic_note {
            if t.elapsed() < MIC_NOTE {
                flashing = true;
            } else {
                self.mic_note = None;
                self.dirty = true;
            }
        }
        if let Some((_, _, t)) = self.hud {
            if t.elapsed() < Duration::from_millis(1400) {
                flashing = true;
            } else {
                self.hud = None;
                self.dirty = true;
            }
        }
        if self.mode == Mode::Open && now.duration_since(self.last_draw) >= Duration::from_millis(1000) {
            if let Some(wk) = &self.worker {
                if wk.state.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|x| x.playing) {
                    self.dirty = true;
                }
            }
        }
        if self.mode == Mode::Open && self.tab == Tab::System && now.duration_since(self.sys_t) >= SYS_EVERY {
            // Every sample moves the graphs along.
            unsafe {
                self.sample_sys();
                self.fit_sys(false); // a sensor may only answer from the second sample on
            }
            self.dirty = true;
        }
        if self.mode == Mode::Open && self.tab == Tab::Sound && self.slide.is_none() && self.wheel.is_none() && now.duration_since(self.mix_t) >= Duration::from_secs(1) {
            let before = (self.mix.clone(), self.master);
            self.sample_mix();
            if (self.mix.clone(), self.master) != before {
                self.dirty = true;
            }
        }
        if self.mode == Mode::Hidden && !moving && self.v <= 0.0 && self.shown {
            unsafe { self.hide() };
            self.dirty = false;
        }
        if let Some(t) = self.hid_at {
            if self.shown {
                self.hid_at = None;
            } else if t.elapsed() >= Duration::from_secs(30) {
                self.hid_at = None;
                unsafe { self.release_surface() };
            }
        }
        if !self.shown {
            // Nothing to paint while hidden; a stale dirty flag would pin the 16 ms vsync loop on forever (show() repaints anyway).
            self.dirty = false;
        }
        if self.shown && (moving || self.dirty || flashing || self.animating || self.row_anim) {
            unsafe {
                if self.paint().is_err() {
                    let _ = self.paint();
                }
            }
            self.dirty = false;
            self.last_draw = now;
        }
        self.timer(if moving || self.dirty || flashing || self.animating || self.row_anim { 16 } else if self.mode == Mode::Hidden { rest_ms(self.near) } else { 33 });
    }

    unsafe fn pointer(&mut self, now: Instant) {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() {
            return;
        }
        if self.mon.right == self.mon.left {
            self.place();
        }
        let down = (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0;
        let (cx, cy) = ((self.mon.left + self.mon.right) / 2, (self.mon.top + self.mon.bottom) / 2);
        let (depth, along) = match self.side {
            Side::Left => (pt.x - self.mon.left, pt.y - cy),
            Side::Right => (self.mon.right - 1 - pt.x, pt.y - cy),
            Side::Top => (pt.y - self.mon.top, pt.x - cx),
        };
        let band = (100.0 * self.s) as i32;
        let at_edge = depth <= 1 && along.abs() <= band;
        // The notch shows up as soon as the cursor is in the screen quarter next to the docked edge.
        let span = if self.side == Side::Top { self.mon.bottom - self.mon.top } else { self.mon.right - self.mon.left };
        let near = depth <= span / 4 && along.abs() <= (300.0 * self.s) as i32;
        self.near = near;
        let (emax, hmax) = self.maxes();
        let inside = |r: RECT| pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom;
        match self.mode {
            Mode::Hidden => {
                if near && !down {
                    if !crate::fullscreen::any() {
                        self.peek_since = now;
                        self.set_mode(Mode::Peek);
                    }
                }
            }
            Mode::Peek => {
                let (pe, ph) = peek_dims(&self.cfg.peek);
                let on = inside(self.screen_rect(pe, ph, 8));
                // Dragging a window (title bar) to the edge must not open it; file drags still can.
                let mut gti = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
                let moving_win = GetGUIThreadInfo(0, &mut gti).is_ok() && gti.flags.0 & GUI_INMOVESIZE.0 != 0;
                if !moving_win && ((on && depth >= 2) || (at_edge && now.duration_since(self.peek_since) >= Duration::from_millis(30))) {
                    self.set_mode(Mode::Open);
                } else if !on && !at_edge && !near && self.nudge_until.is_some_and(|t| now < t) {
                    self.off_since = None;
                } else if !on && !at_edge && !near {
                    self.nudge_until = None;
                    let since = *self.off_since.get_or_insert(now);
                    if now.duration_since(since) >= Duration::from_millis(250) {
                        self.set_mode(Mode::Hidden);
                    }
                } else {
                    self.off_since = None;
                }
            }
            Mode::Open => {
                if inside(self.screen_rect(emax, hmax, 12)) || self.drag.is_some() || self.press.is_some() || self.tint_drag.is_some() {
                    self.off_since = None;
                } else {
                    let since = *self.off_since.get_or_insert(now);
                    if now.duration_since(since) >= Duration::from_millis(200) {
                        self.set_mode(Mode::Hidden);
                    }
                }
            }
        }
    }

    // ---- drawing --------------------------------------------------------------------------

    unsafe fn ensure_surface(&mut self) -> Result<()> {
        if self.fonts.is_none() {
            self.text.clear();
            self.fonts = Some(Fonts::new(&self.dw, &self.cfg.font, self.cfg.font_size)?);
        }
        if self.rt.is_some() && self.surf == self.px {
            return Ok(());
        }
        self.rt = None;
        self.snap_bmp = None;
        self.glass = None;
            self.bg = None;
        self.noise_bmp = None;
        self.cov_bmp = None;
            self.bg = None;
        self.arts.clear();
        if !self.has_bmp || self.surf != self.px {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: self.px.0,
                    biHeight: -self.px.1,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(self.dc, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
            let prev = SelectObject(self.dc, bmp);
            if self.has_bmp {
                let _ = DeleteObject(prev);
            } else {
                self.old = prev;
            }
            self.bmp = bmp;
            self.has_bmp = true;
            self.surf = self.px;
        }
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_GDI_COMPATIBLE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        self.rt = Some(self.d2d.CreateDCRenderTarget(&props)?);
        Ok(())
    }

    unsafe fn paint(&mut self) -> Result<()> {
        self.ensure_surface()?;
        let rt = self.rt.clone().unwrap();
        rt.SetDpi(96.0 * self.s, 96.0 * self.s);
        rt.BindDC(self.dc, &RECT { left: 0, top: 0, right: self.px.0, bottom: self.px.1 })?;
        rt.BeginDraw();
        rt.Clear(Some(&color(0.0, 0.0, 0.0, 0.0)));
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        // Media card easing re-arms this each frame it draws; anything else must not keep the vsync loop alive.
        self.animating = false;
        let drawn = self.draw(&rt);
        let ended = rt.EndDraw(None, None);
        if drawn.is_err() || ended.is_err() {
            self.rt = None;
            self.snap_bmp = None;
        self.glass = None;
            self.bg = None;
            self.noise_bmp = None;
            self.cov_bmp = None;
            self.bg = None;
            self.arts.clear();
            self.icons.clear();
            return drawn.and(ended);
        }
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
        UpdateLayeredWindow(
            self.hwnd,
            None,
            Some(&POINT { x: self.org.0, y: self.org.1 }),
            Some(&SIZE { cx: self.px.0, cy: self.px.1 }),
            self.dc,
            Some(&POINT { x: 0, y: 0 }),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        )
    }

    unsafe fn geometry(&self, ext: f32, hh: f32, k: f32) -> Result<ID2D1PathGeometry> {
        let f = F.min(ext * 0.5);
        let r = (12.0 + (self.cfg.radius - 12.0) * k).min(hh).min((ext - f).max(0.0));
        let p = |u: f32, t: f32| {
            let (x, y) = self.m(u, t);
            D2D_POINT_2F { x, y }
        };
        let q = |cu: f32, ct: f32, u: f32, t: f32| D2D1_QUADRATIC_BEZIER_SEGMENT { point1: p(cu, ct), point2: p(u, t) };
        let geo = self.d2d.CreatePathGeometry()?;
        let sink = geo.Open()?;
        sink.BeginFigure(p(0.0, -hh - f), D2D1_FIGURE_BEGIN_FILLED);
        sink.AddQuadraticBezier(&q(0.0, -hh, f, -hh));
        sink.AddLine(p(ext - r, -hh));
        sink.AddQuadraticBezier(&q(ext, -hh, ext, -hh + r));
        sink.AddLine(p(ext, hh - r));
        sink.AddQuadraticBezier(&q(ext, hh, ext - r, hh));
        sink.AddLine(p(f, hh));
        sink.AddQuadraticBezier(&q(0.0, hh, 0.0, hh + f));
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        sink.Close()?;
        Ok(geo)
    }

    /// Tint colour and alpha for the glass, from the theme knobs.
    fn tint(&self) -> (f32, f32, f32, f32) {
        let a = self.cfg.opacity;
        if let Some(p) = self.cov_cur {
            return (p[0], p[1], p[2], a.max(0.6));
        }
        if let (Some([r, g, b, ba]), Side::Top) = (self.bar, self.side) {
            return (r, g, b, ba);
        }
        match self.cfg.tint.as_str() {
            "light" => (250.0 / 255.0, 251.0 / 255.0, 253.0 / 255.0, a),
            "accent" => {
                let (r, g, b) = hsl(self.cfg.accent_hue as f32, 0.6, 0.22);
                (r, g, b, a)
            }
            "clear" => (1.0, 1.0, 1.0, a * 0.6),
            _ => (self.rgb.0, self.rgb.1, self.rgb.2, a),
        }
    }

    /// The closed notch: a dark orb carrying the Beam L mark, scaled by q, at opacity a.
    /// A muted mic, or a mic shortcut just used, takes the place of the mark.
    unsafe fn orb(&self, rt: &ID2D1DCRenderTarget, br: &ID2D1SolidColorBrush, q: f32, a: f32) -> Result<()> {
        if q <= 0.02 || a <= 0.0 {
            return Ok(());
        }
        let (cx, cy) = self.m(21.0 * q, 0.0);
        let r = 15.0 * q;
        let el = |rad: f32| D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx, y: cy }, radiusX: rad, radiusY: rad };
        // The same tint and edge as the panel and the top bar, live over whatever is behind.
        let (tr, tg, tb, ta) = self.tint();
        let ta = ta.max(ORB_MIN_ALPHA);
        let [ir, ig, ib] = crate::look::ink(crate::look::is_light([tr, tg, tb], ta));
        br.SetColor(&color(tr, tg, tb, ta * a));
        rt.FillEllipse(&el(r), br);
        br.SetColor(&color(1.0, 1.0, 1.0, self.cfg.edge * a));
        rt.DrawEllipse(&el(r - 0.5 / self.s), br, 1.0 / self.s, None);
        if let (Some((v, mute)), Some(fo)) = (self.mic, self.fonts.as_ref()) {
            if mute || self.mic_note.is_some() {
                let pct = format!("{:.0}", v * 100.0);
                let (s, f) = match self.mic_note {
                    Some((true, _)) => (pct.as_str(), &fo.hdr_c),
                    _ => (if mute { MIC_OFF } else { MIC_ON }, &fo.icon),
                };
                br.SetColor(&if mute { color(1.0, 0.42, 0.42, a) } else { color(ir, ig, ib, a) });
                let w: Vec<u16> = s.encode_utf16().collect();
                rt.SetTransform(&Matrix3x2 { M11: q, M12: 0.0, M21: 0.0, M22: q, M31: cx * (1.0 - q), M32: cy * (1.0 - q) });
                rt.DrawText(&w, f, &rect(cx - 15.0, cy - 10.0, 30.0, 20.0), br, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
                rt.SetTransform(&Matrix3x2::identity());
                return Ok(());
            }
        }
        // Beam L in a 64-unit box drawn 18 units wide.
        let k = 18.0 * q / 64.0;
        let (x0, y0) = (cx - 32.0 * k, cy - 32.0 * k);
        let rr = |x: f32, y: f32, w: f32, h: f32| D2D1_ROUNDED_RECT { rect: rect(x0 + x * k, y0 + y * k, w * k, h * k), radiusX: 4.75 * k, radiusY: 4.75 * k };
        br.SetColor(&color(ir, ig, ib, a));
        rt.FillRoundedRectangle(&rr(15.0, 10.0, 9.5, 44.0), br);
        rt.FillRoundedRectangle(&rr(15.0, 44.5, 34.0, 9.5), br);
        rt.FillEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x: x0 + 44.0 * k, y: y0 + 21.0 * k }, radiusX: 5.25 * k, radiusY: 5.25 * k }, br);
        Ok(())
    }

    /// Closed island: time and date (or the mic state) on the blurred backdrop.
    unsafe fn pill(&mut self, rt: &ID2D1DCRenderTarget, br: &ID2D1SolidColorBrush, ext: f32, hh: f32, a: f32) -> Result<()> {
        if ext <= 1.0 || a <= 0.0 {
            return Ok(());
        }
        let (tr, tg, tb, ta) = self.tint();
        let ta = ta.max(ORB_MIN_ALPHA);
        let (ax, ay) = self.m(0.0, 0.0);
        let shrink = Matrix3x2 { M11: PILL_SCALE, M12: 0.0, M21: 0.0, M22: PILL_SCALE, M31: ax * (1.0 - PILL_SCALE), M32: ay * (1.0 - PILL_SCALE) };
        let full = self.geometry(ext / PILL_SCALE, hh / PILL_SCALE, 1.0)?;
        // The geometry is scaled, not the target, so the backdrop brush stays aligned with the screen.
        let geo = self.d2d.CreateTransformedGeometry(&full, &shrink)?;
        let tl = 0.299 * tr + 0.587 * tg + 0.114 * tb;
        let lum = if let Some(gb) = self.glass(rt, (tr, tg, tb, ta))? {
            gb.SetOpacity(a);
            rt.FillGeometry(&geo, &gb, None::<&ID2D1Brush>);
            tl * ta + self.snap_lum * (1.0 - ta)
        } else {
            // Without a backdrop a see-through tint would show the desktop sharp.
            let ta = if self.cfg.blur > 0 { ta.max(0.85) } else { ta };
            br.SetColor(&color(tr, tg, tb, ta * a));
            rt.FillGeometry(&geo, br, None::<&ID2D1Brush>);
            tl
        };
        br.SetColor(&color(1.0, 1.0, 1.0, self.cfg.edge * a));
        rt.DrawGeometry(&geo, br, 1.0 / self.s, None);
        let Some(fo) = self.fonts.as_ref() else { return Ok(()) };
        let ink = if lum > 0.58 { (0.06, 0.06, 0.07) } else { (1.0, 1.0, 1.0) };
        // Text appears once the pill is nearly its full size.
        let a = a * ((ext / (PILL_EXT * PILL_SCALE) - 0.6) / 0.4).clamp(0.0, 1.0);
        let (cx, cy) = self.m(ext / PILL_SCALE / 2.0, 0.0);
        let text = |s: &str, f: &IDWriteTextFormat, r: D2D_RECT_F, alpha: f32| {
            br.SetColor(&color(ink.0, ink.1, ink.2, a * alpha));
            let w: Vec<u16> = s.encode_utf16().collect();
            rt.DrawText(&w, f, &r, br, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
        };
        let now = GetLocalTime();
        let mic = self.mic.filter(|&(_, mute)| mute || self.mic_note.is_some());
        rt.SetTransform(&shrink);
        if self.side != Side::Top {
            let time = peek_time(now.wHour, now.wMinute);
            text(&time[..2], &fo.hdr_c, rect(cx - 15.0, cy - 22.0, 30.0, 20.0), 1.0);
            text(&time[3..5], &fo.hdr_c, rect(cx - 15.0, cy - 2.0, 30.0, 20.0), 1.0);
            if let Some((_, mute)) = mic {
                text(if mute { MIC_OFF } else { MIC_ON }, &fo.icon, rect(cx - 15.0, cy + 24.0, 30.0, 20.0), 1.0);
            }
        } else {
            text(&peek_time(now.wHour, now.wMinute), &fo.small_r, rect(cx - 104.0, cy - 10.0, 98.0, 20.0), 1.0);
            match mic {
                Some((v, mute)) => {
                    text(if mute { MIC_OFF } else { MIC_ON }, &fo.icon, rect(cx + 4.0, cy - 10.0, 20.0, 20.0), 1.0);
                    text(&format!("{:.0}%", v * 100.0), &fo.small, rect(cx + 28.0, cy - 10.0, 60.0, 20.0), 0.66);
                }
                None => text(&peek_date(now.wDayOfWeek, now.wDay, now.wMonth), &fo.small, rect(cx + 4.0, cy - 10.0, 100.0, 20.0), 0.66),
            }
        }
        rt.SetTransform(&Matrix3x2::identity());
        Ok(())
    }

    /// Grab the monitor under the island (the layered island is excluded without CAPTUREBLT),
    /// downscale, blur and saturate it once per open.
    unsafe fn capture(&mut self) {
        self.snap = None;
        self.snap_bmp = None;
        self.glass = None;
            self.bg = None;
        if self.cfg.blur == 0 {
            return;
        }
        let (mw, mh) = (self.mon.right - self.mon.left, self.mon.bottom - self.mon.top);
        if mw <= 0 || mh <= 0 {
            return;
        }
        let d = (self.cfg.blur as f32 * self.s / 2.45).max(2.0);
        let (sw, sh) = (((mw as f32 / d) as i32).max(1), ((mh as f32 / d) as i32).max(1));
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(screen);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: sw,
                biHeight: -sh,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        if let Ok(bmp) = CreateDIBSection(mem, &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            let old = SelectObject(mem, bmp);
            SetStretchBltMode(mem, HALFTONE);
            let ok = StretchBlt(mem, 0, 0, sw, sh, screen, self.mon.left, self.mon.top, mw, mh, SRCCOPY).as_bool();
            if ok && !bits.is_null() {
                let _ = GdiFlush();
                let mut px = std::slice::from_raw_parts(bits as *const u8, (sw * sh * 4) as usize).to_vec();
                blur_sat(&mut px, sw as usize, sh as usize, self.cfg.saturation as f32 / 100.0);
                // The bar in the picture already wears its tint; what is behind it goes back under.
                if let Some((strip, height)) = crate::topbar::behind() {
                    crate::topbar::patch(&mut px, (sw as usize, sh as usize), mh, &strip, height);
                }
                self.snap_lum = backdrop_lum(&px, sw, sh, d, (self.org.0 - self.mon.left, self.org.1 - self.mon.top), self.px);
                self.snap = Some((sw, sh, px));
            }
            SelectObject(mem, old);
            let _ = DeleteObject(bmp);
        }
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
    }

    /// Bitmap brush mapping the capture back onto the monitor, in window DIPs.
    unsafe fn snap_brush(&mut self, rt: &ID2D1DCRenderTarget) -> Result<Option<ID2D1BitmapBrush>> {
        let Some((sw, sh, px)) = &self.snap else { return Ok(None) };
        let (sw, sh) = (*sw, *sh);
        if self.snap_bmp.is_none() {
            let props = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
            };
            let b = rt.CreateBitmap(D2D_SIZE_U { width: sw as u32, height: sh as u32 }, Some(px.as_ptr() as _), (sw * 4) as u32, &props)?;
            self.snap_bmp = Some(b);
        }
        let mw = (self.mon.right - self.mon.left) as f32;
        let sc = mw / sw as f32 / self.s;
        let bp = D2D1_BITMAP_BRUSH_PROPERTIES { extendModeX: D2D1_EXTEND_MODE_CLAMP, extendModeY: D2D1_EXTEND_MODE_CLAMP, interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_LINEAR };
        let brp = D2D1_BRUSH_PROPERTIES {
            opacity: 1.0,
            transform: Matrix3x2 {
                M11: sc,
                M12: 0.0,
                M21: 0.0,
                M22: sc,
                M31: (self.mon.left - self.org.0) as f32 / self.s,
                M32: (self.mon.top - self.org.1) as f32 / self.s,
            },
        };
        Ok(Some(rt.CreateBitmapBrush(self.snap_bmp.as_ref(), Some(&bp), Some(&brp))?))
    }

    /// Tiled film grain, cached with the render target.
    unsafe fn noise(&mut self, rt: &ID2D1DCRenderTarget) -> Result<Option<ID2D1BitmapBrush>> {
        if self.noise_bmp.is_none() {
            let mut px = vec![0u8; 64 * 64 * 4];
            let mut x: u32 = 0x9e37_79b9;
            for p in px.chunks_mut(4) {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                let a = (x & 0xff) as f32 / 255.0 * 0.07;
                let v = if x & 0x100 != 0 { (255.0 * a) as u8 } else { 0 };
                p[0] = v;
                p[1] = v;
                p[2] = v;
                p[3] = (255.0 * a) as u8;
            }
            let props = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
            };
            self.noise_bmp = Some(rt.CreateBitmap(D2D_SIZE_U { width: 64, height: 64 }, Some(px.as_ptr() as _), 256, &props)?);
        }
        let bp = D2D1_BITMAP_BRUSH_PROPERTIES { extendModeX: D2D1_EXTEND_MODE_WRAP, extendModeY: D2D1_EXTEND_MODE_WRAP, interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR };
        let s = 1.0 / self.s;
        let brp = D2D1_BRUSH_PROPERTIES { opacity: 1.0, transform: Matrix3x2 { M11: s, M12: 0.0, M21: 0.0, M22: s, M31: 0.0, M32: 0.0 } };
        Ok(Some(rt.CreateBitmapBrush(self.noise_bmp.as_ref(), Some(&bp), Some(&brp))?))
    }

    /// The baked glass as a brush (None without a backdrop). Rebuilt only when its inputs change.
    unsafe fn glass(&mut self, rt: &ID2D1DCRenderTarget, t: (f32, f32, f32, f32)) -> Result<Option<ID2D1BitmapBrush>> {
        if self.snap.is_none() {
            return Ok(None);
        }
        let key = [self.px.0 as u32, self.px.1 as u32, self.org.0 as u32, self.org.1 as u32, t.0.to_bits(), t.1.to_bits(), t.2.to_bits(), t.3.to_bits(), self.cfg.grain as u32];
        if self.glass.as_ref().map_or(true, |(k, _)| *k != key) {
            let Some(sb) = self.snap_brush(rt)? else { return Ok(None) };
            let (w, h) = (self.px.0 as f32 / self.s, self.px.1 as f32 / self.s);
            let brt = rt.CreateCompatibleRenderTarget(
                Some(&D2D_SIZE_F { width: w, height: h }),
                Some(&D2D_SIZE_U { width: self.px.0 as u32, height: self.px.1 as u32 }),
                None,
                D2D1_COMPATIBLE_RENDER_TARGET_OPTIONS_NONE,
            )?;
            let all = rect(0.0, 0.0, w, h);
            brt.BeginDraw();
            brt.FillRectangle(&all, &sb);
            let tb = brt.CreateSolidColorBrush(&color(t.0, t.1, t.2, t.3), None)?;
            brt.FillRectangle(&all, &tb);
            if self.cfg.grain {
                if let Some(nb) = self.noise(rt)? {
                    brt.FillRectangle(&all, &nb);
                }
            }
            brt.EndDraw(None, None)?;
            self.glass = Some((key, brt.GetBitmap()?));
        }
        let bp = D2D1_BITMAP_BRUSH_PROPERTIES { extendModeX: D2D1_EXTEND_MODE_CLAMP, extendModeY: D2D1_EXTEND_MODE_CLAMP, interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR };
        Ok(Some(rt.CreateBitmapBrush(self.glass.as_ref().map(|(_, b)| b), Some(&bp), None)?))
    }

    /// The glass panel background (blurred backdrop, tint, cover colour, sheen, grain, edge) onto `tg`.
    /// Returns whether a backdrop glass was used, which decides the text colour.
    unsafe fn bg_paint(&mut self, rt: &ID2D1DCRenderTarget, tg: &ID2D1RenderTarget, ext: f32, hh: f32, k: f32, panel: f32, (r, g, b, ta): (f32, f32, f32, f32)) -> Result<bool> {
        let br = tg.CreateSolidColorBrush(&color(0.0, 0.0, 0.0, 1.0), None)?;
        let geo = self.geometry(ext, hh, k)?;
        let glass = self.glass(rt, (r, g, b, ta))?;
        if let Some(gb) = &glass {
            gb.SetOpacity(panel);
            tg.FillGeometry(&geo, gb, None::<&ID2D1Brush>);
        } else {
            // Without a backdrop a see-through tint would show the desktop sharp; keep it readable.
            let ta = if self.cfg.blur > 0 { ta.max(0.85) } else { ta };
            br.SetColor(&color(r, g, b, ta * panel));
            tg.FillGeometry(&geo, &br, None::<&ID2D1Brush>);
        }
        let (l, t, rr, bb) = self.bounds(ext, hh);
        // The front Spotify cover, blurred into soft ambient colour fields behind the panel (static), when the tint is on.
        if self.cov_bmp.is_none() {
            if let Some(px) = &self.cov_px {
                let props = D2D1_BITMAP_PROPERTIES { pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED }, dpiX: 96.0, dpiY: 96.0 };
                self.cov_bmp = rt.CreateBitmap(D2D_SIZE_U { width: 48, height: 48 }, Some(px.as_ptr() as *const _), 48 * 4, &props).ok();
            }
        }
        let cover = if self.cov_cur.is_some() { self.cov_bmp.clone() } else { None };
        if let Some(bmp) = &cover {
            let (w, h) = (rr - l, bb - t);
            let sz = bmp.GetSize();
            let k = (w / sz.width.max(1.0)).max(h / sz.height.max(1.0));
            let bp = D2D1_BITMAP_BRUSH_PROPERTIES { extendModeX: D2D1_EXTEND_MODE_CLAMP, extendModeY: D2D1_EXTEND_MODE_CLAMP, interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_LINEAR };
            let brp = D2D1_BRUSH_PROPERTIES { opacity: panel, transform: Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: l + (w - sz.width * k) / 2.0, M32: t + (h - sz.height * k) / 2.0 } };
            let ab = tg.CreateBitmapBrush(bmp, Some(&bp), Some(&brp))?;
            tg.FillGeometry(&geo, &ab, None::<&ID2D1Brush>);
            // Dark scrim, heavier toward the bottom, so text and controls stay readable on any cover.
            let stops = [
                D2D1_GRADIENT_STOP { position: 0.0, color: color(0.0, 0.0, 0.0, 0.3 * panel) },
                D2D1_GRADIENT_STOP { position: 1.0, color: color(0.0, 0.0, 0.0, 0.5 * panel) },
            ];
            let col = tg.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
            let sb = tg.CreateLinearGradientBrush(
                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: D2D_POINT_2F { x: l, y: t }, endPoint: D2D_POINT_2F { x: l, y: bb } },
                None,
                &col,
            )?;
            tg.FillGeometry(&geo, &sb, None::<&ID2D1Brush>);
        } else if let Some(p) = self.cov_cur {
            // No cover bitmap yet: soft colour pools from the palette.
            let (w, h) = (rr - l, bb - t);
            for (i, (fx, fy, rad, al)) in [(0.10f32, 0.25f32, 0.85f32, 0.65f32), (0.95, 1.0, 0.8, 0.6), (0.9, 0.0, 0.55, 0.45)].into_iter().enumerate() {
                let c = (p[3 + i * 3], p[4 + i * 3], p[5 + i * 3]);
                let stops = [
                    D2D1_GRADIENT_STOP { position: 0.0, color: color(c.0, c.1, c.2, al * panel) },
                    D2D1_GRADIENT_STOP { position: 1.0, color: color(c.0, c.1, c.2, 0.0) },
                ];
                let col = tg.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
                let gb = tg.CreateRadialGradientBrush(
                    &D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES { center: D2D_POINT_2F { x: l + w * fx, y: t + h * fy }, gradientOriginOffset: D2D_POINT_2F { x: 0.0, y: 0.0 }, radiusX: w.max(h) * rad, radiusY: w.max(h) * rad * 0.8 },
                    None,
                    &col,
                )?;
                tg.FillGeometry(&geo, &gb, None::<&ID2D1Brush>);
            }
        }
        if self.cfg.sheen {
            let stops = [
                D2D1_GRADIENT_STOP { position: 0.0, color: color(1.0, 1.0, 1.0, 0.12 * panel) },
                D2D1_GRADIENT_STOP { position: 1.0, color: color(1.0, 1.0, 1.0, 0.0) },
            ];
            let col = tg.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
            let lb = tg.CreateLinearGradientBrush(
                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: D2D_POINT_2F { x: l, y: t }, endPoint: D2D_POINT_2F { x: l, y: t + (bb - t) * 0.38 } },
                None,
                &col,
            )?;
            tg.FillGeometry(&geo, &lb, None::<&ID2D1Brush>);
        }
        if self.cfg.grain && glass.is_none() {
            if let Some(nb) = self.noise(rt)? {
                nb.SetOpacity(panel);
                tg.FillGeometry(&geo, &nb, None::<&ID2D1Brush>);
            }
        }
        if self.cfg.edge > 0.0 {
            br.SetColor(&color(1.0, 1.0, 1.0, self.cfg.edge * panel));
            tg.DrawGeometry(&geo, &br, 1.0 / self.s, None);
        }
        Ok(glass.is_some())
    }

    /// Cache key of everything the background pixels depend on.
    fn bg_key(&self, ext: f32, hh: f32, k: f32, tint: (f32, f32, f32, f32)) -> Vec<u32> {
        let mut v = vec![
            ext.to_bits(), hh.to_bits(), k.to_bits(), tint.0.to_bits(), tint.1.to_bits(), tint.2.to_bits(), tint.3.to_bits(),
            self.px.0 as u32, self.px.1 as u32, self.org.0 as u32, self.org.1 as u32, self.s.to_bits(),
            self.cfg.sheen as u32, self.cfg.edge.to_bits(), self.cfg.grain as u32, self.cfg.blur as u32, self.cfg.radius.to_bits(),
            self.side as u32, self.cov_cur.is_some() as u32,
        ];
        if let Some(p) = self.cov_cur {
            v.extend(p.iter().map(|f| f.to_bits()));
        }
        v
    }

    /// Paints the panel background, from a baked bitmap once the shape has held still for a frame.
    /// Returns whether the backdrop glass was in use.
    unsafe fn bg_draw(&mut self, rt: &ID2D1DCRenderTarget, ext: f32, hh: f32, k: f32, panel: f32, tint: (f32, f32, f32, f32)) -> Result<bool> {
        let key = self.bg_key(ext, hh, k, tint);
        if let Some((ck, bmp, glassy)) = &self.bg {
            if *ck == key {
                let (w, h) = (self.px.0 as f32 / self.s, self.px.1 as f32 / self.s);
                rt.DrawBitmap(bmp, Some(&rect(0.0, 0.0, w, h)), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None);
                return Ok(*glassy);
            }
        }
        let settled = self.bg_prev.as_ref() == Some(&key);
        self.bg_prev = Some(key.clone());
        if !settled {
            self.bg = None;
            let rt_base: ID2D1RenderTarget = windows::core::Interface::cast(rt)?;
            return self.bg_paint(rt, &rt_base, ext, hh, k, panel, tint);
        }
        let (w, h) = (self.px.0 as f32 / self.s, self.px.1 as f32 / self.s);
        let brt = rt.CreateCompatibleRenderTarget(
            Some(&D2D_SIZE_F { width: w, height: h }),
            Some(&D2D_SIZE_U { width: self.px.0 as u32, height: self.px.1 as u32 }),
            None,
            D2D1_COMPATIBLE_RENDER_TARGET_OPTIONS_NONE,
        )?;
        let tg: ID2D1RenderTarget = windows::core::Interface::cast(&brt)?;
        brt.BeginDraw();
        brt.Clear(Some(&color(0.0, 0.0, 0.0, 0.0)));
        brt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        let glassy = self.bg_paint(rt, &tg, ext, hh, k, panel, tint);
        let ended = brt.EndDraw(None, None);
        let glassy = glassy?;
        ended?;
        let bmp = brt.GetBitmap()?;
        rt.DrawBitmap(&bmp, Some(&rect(0.0, 0.0, w, h)), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None);
        self.bg = Some((key, bmp, glassy));
        Ok(glassy)
    }

    unsafe fn draw(&mut self, rt: &ID2D1DCRenderTarget) -> Result<()> {
        let (ext, hh, k) = self.shape();
        if ext < 0.5 {
            return Ok(());
        }
        let br = rt.CreateSolidColorBrush(&color(0.0, 0.0, 0.0, 1.0), None)?;
        // Peek is the logo orb; the glass panel fades in over it as the island opens.
        let panel = (k / 0.25).clamp(0.0, 1.0);
        if panel < 1.0 {
            if self.cfg.peek == "orb" {
                self.orb(rt, &br, (ext / PEEK_EXT).min(1.0), 1.0 - panel)?;
            } else {
                let (pe, ph) = peek_dims(&self.cfg.peek);
                self.pill(rt, &br, ext.min(pe), hh.min(ph), 1.0 - panel)?;
            }
        }
        if panel <= 0.0 {
            return Ok(());
        }
        let tint = self.tint();
        let (r, g, b, ta) = tint;
        let (l, t, rr, bb) = self.bounds(ext, hh);
        let glassy = self.bg_draw(rt, ext, hh, k, panel, tint)?;
        // Pick text colour from what the eye sees: the tint laid over the blurred backdrop.
        let tl = 0.299 * r + 0.587 * g + 0.114 * b;
        let lum = if glassy { tl * ta + self.snap_lum * (1.0 - ta) } else if self.cfg.tint == "clear" { 0.0 } else { tl };
        let light = lum > 0.58;
        let fg = if light { (0.06, 0.06, 0.07) } else { (1.0, 1.0, 1.0) };
        let a = ((k - 0.45) / 0.45).clamp(0.0, 1.0);
        let alpha = a * a * (3.0 - 2.0 * a);
        if alpha < 0.01 {
            return Ok(());
        }
        rt.PushAxisAlignedClip(&rect(l, t, rr - l, bb - t), D2D1_ANTIALIAS_MODE_ALIASED);
        let (ox, oy) = self.co();
        if self.cfg.animation != "none" && alpha < 1.0 {
            let z = 0.88 + 0.12 * alpha;
            let (bw, bh) = self.cb();
            let (cx, cy) = (ox + bw / 2.0, oy + bh / 2.0);
            rt.SetTransform(&Matrix3x2 { M11: z, M12: 0.0, M21: 0.0, M22: z, M31: cx * (1.0 - z), M32: cy * (1.0 - z) });
        }
        let res = self.content(rt, &br, fg, alpha, ox, oy);
        rt.SetTransform(&Matrix3x2::identity());
        rt.PopAxisAlignedClip();
        res
    }

    /// Shell icon for a path as a bitmap, cached. None when the shell has no icon.
    unsafe fn icon(&mut self, rt: &ID2D1DCRenderTarget, path: &str, img: bool) -> Option<ID2D1Bitmap> {
        if let Some(b) = self.icons.get(path) {
            return b.clone();
        }
        let g = self.clip_grid();
        let side = (g.w.max(g.h) * self.s).clamp(THUMB_PX, THUMB_MAX);
        if self.icons.len() as f32 > ICON_CACHE * (THUMB_PX / side).powi(2) {
            self.icons.clear();
        }
        if self.wic.is_none() {
            self.wic = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok();
        }
        let bmp = self.wic.as_ref().and_then(|wic| if img { thumb(rt, wic, path, side) } else { shell_icon(rt, wic, path) });
        self.icons.insert(path.to_string(), bmp.clone());
        bmp
    }

    /// Decoded cover for a session, cached per id and regenerated when its art generation changes.
    unsafe fn art_for(&mut self, rt: &ID2D1DCRenderTarget, id: &str, gen: u32, bytes: Option<Arc<Vec<u8>>>) -> Option<ID2D1Bitmap> {
        if let Some((g, b)) = self.arts.get(id) {
            if *g == gen {
                return b.clone();
            }
        }
        if self.arts.len() > 8 {
            self.arts.clear();
        }
        if self.wic.is_none() {
            self.wic = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok();
        }
        let bmp = match (&self.wic, bytes) {
            (Some(wic), Some(b)) => decode(rt, wic, &b),
            _ => None,
        };
        self.arts.insert(id.to_string(), (gen, bmp.clone()));
        bmp
    }

    unsafe fn content(&mut self, rt: &ID2D1DCRenderTarget, br: &ID2D1SolidColorBrush, fg: (f32, f32, f32), alpha: f32, ox: f32, oy: f32) -> Result<()> {
        let fo = self.fonts.clone().unwrap();
        let tl = self.text.clone();
        let sessions: Vec<media::Media> = self.worker.as_ref().map(|w| w.state.lock().unwrap_or_else(|e| e.into_inner()).clone()).unwrap_or_default();
        let c = Ctx { rt, br, tl: &tl, fg, acc: self.cov_cur.map(|p| (p[12], p[13], p[14])), alpha, ox, oy };
        let (bw, _) = self.cb();

        // Tab bar.
        let tabs = self.tabs();
        let style = self.cfg.tab_style.as_str();
        if style == "segmented" {
            if let (Some(f), Some(l)) = (tabs.first(), tabs.last()) {
                c.rrect(f.0 - 3.0, 11.0, l.0 + l.1 - f.0 + 6.0, 34.0, 10.0, 0.07);
            }
        }
        for &(x, w, tab) in &tabs {
            let on = self.tab == tab;
            let hot = self.hover == Hover::Tab(tab);
            let r = match style {
                "underline" => {
                    if on || hot {
                        if on { c.rrect_acc(x + 8.0, 40.0, w - 16.0, 2.0, 1.0, 0.95) } else { c.rrect(x + 8.0, 40.0, w - 16.0, 2.0, 1.0, 0.3) }
                    }
                    None
                }
                "segmented" => Some(7.0),
                _ => Some(TAB_R),
            };
            if let Some(r) = r {
                if on || hot {
                    if on { c.rrect_acc(x, 14.0, w, 28.0, r, if c.acc.is_some() { 0.32 } else { 0.16 }) } else { c.rrect(x, 14.0, w, 28.0, r, 0.08) }
                }
            }
            let a = if on { 1.0 } else if hot { 0.8 } else { 0.55 };
            if self.cfg.tab_icons {
                c.text(tab.glyph(), &fo.icon, x, 14.0, w, 28.0, a);
            } else {
                c.text(tab.label(), &fo.center, x, 14.0, w, 28.0, a);
            }
            if tab == Tab::Media && sessions.iter().any(|s| s.playing) {
                if self.cfg.tab_icons { c.circle(x + w - 5.0, 18.0, 2.5, 0.9) } else { c.circle(x + w - 9.0, 21.0, 3.0, 0.9) }
            }
        }
        // Thin divider under the header.
        c.rrect(PAD, 49.0, bw - 2.0 * PAD, 1.0, 0.5, 0.1);

        // Body slides in from the side of the tab that was picked while fading up.
        let te = { let t = self.tab_a; 1.0 - (1.0 - t).powi(3) };
        let alpha = alpha * te;
        let ox = ox + (1.0 - te) * 28.0 * self.tab_dir;
        let c = Ctx { rt, br, tl: &tl, fg, acc: self.cov_cur.map(|p| (p[12], p[13], p[14])), alpha, ox, oy };

        if self.tab == Tab::Clip {
            let cw = bw - 2.0 * PAD;
            // Filter strip: chips on the left, Clear on the right.
            if self.cfg.clip_tools {
                let mut x = PAD;
                for (id, label, w) in self.chips() {
                    let on = self.filter == id;
                    if on {
                        c.rrect(x, CHIP_Y, w, CHIP_H, 8.0, 0.16);
                    } else if self.hover == Hover::Chip(id) {
                        c.rrect(x, CHIP_Y, w, CHIP_H, 8.0, 0.08);
                    }
                    c.text(label, &fo.center, x, CHIP_Y, w, CHIP_H, if on { 1.0 } else { 0.55 });
                    x += w + 4.0;
                }
            }
            if self.hover == Hover::Clear {
                c.rrect(bw - PAD - 46.0, CHIP_Y, 46.0, CHIP_H, 8.0, 0.1);
            }
            c.text("Clear", &fo.small, bw - PAD - 46.0, CHIP_Y, 46.0, CHIP_H, 0.6);
            let view = self.view();
            let g = self.clip_grid();
            // On whole pixels, or text and card edges round apart and shimmer while they move.
            let px = g.pitch() * self.s;
            let sf = (self.scroll_f.max(0.0) * px).round() / px;
            let first = sf.floor() as usize * g.per;
            let icons: Vec<Option<ID2D1Bitmap>> = (0..(g.lines + 1) * g.per)
                .map(|i| {
                    let e = self.store.items.get(*view.get(first + i)?)?;
                    if !e.files {
                        return None;
                    }
                    let path = e.s.lines().next()?.to_string();
                    self.icon(rt, &path, e.img)
                })
                .collect();
            let items = &self.store.items;
            if view.is_empty() {
                let (g, t, s) = match (items.is_empty(), self.filter) {
                    (true, _) => ("\u{E8C8}", "Nothing copied yet", "Copy text or files and they show up here"),
                    (_, 4) => ("\u{E718}", "Nothing pinned", "Hover an item and tap the pin"),
                    _ => ("\u{E71C}", "Nothing here", "No items match this filter"),
                };
                c.text(g, &fo.icon_big, PAD, 100.0, cw, 36.0, 0.3);
                c.text(t, &fo.center, PAD, 140.0, cw, 24.0, 0.7);
                c.text(s, &fo.center, PAD, 166.0, cw, 18.0, 0.4);
            }
            let (_, bh) = self.cb();
            rt.PushAxisAlignedClip(&rect(ox + PAD - 4.0, oy + LIST_Y - 4.0, cw + 8.0, bh - LIST_Y - CLIP_BOTTOM + 8.0), D2D1_ANTIALIAS_MODE_ALIASED);
            for (i, icon) in icons.iter().enumerate() {
                let Some(&idx) = view.get(first + i) else { break };
                let Some(e) = items.get(idx) else { break };
                let (x, y) = g.pos(first + i, sf);
                let (w, h) = (g.w, g.h);
                let hot = self.hover_row(idx);
                let tools = self.cfg.clip_tools;
                let flashing = matches!(self.flash, Some((fi, _)) if fi == idx);
                let lifted = idx == self.row_i && alpha >= 1.0 && (self.row_t > 0.0 || self.press_t > 0.0);
                if lifted {
                    let e = |t: f32| t * t * (3.0 - 2.0 * t);
                    let z = 1.0 - (1.0 - PRESS) * e(self.press_t);
                    let (cx, cy) = (ox + x + w / 2.0, oy + y + h / 2.0);
                    rt.SetTransform(&Matrix3x2 { M11: z, M12: 0.0, M21: 0.0, M22: z, M31: cx * (1.0 - z), M32: cy * (1.0 - z) - LIFT * e(self.row_t) });
                }
                c.rrect(x, y, w, h, CLIP_R, if hot || flashing { 0.14 } else { 0.07 });
                let (px, py, pw, ph) = (x + 6.0, y + 6.0, w - 12.0, h - 6.0 - CLIP_FOOT);
                match icon {
                    Some(bmp) if e.img => {
                        c.rrect(px, py, pw, ph, CLIP_R - 5.0, 0.06);
                        let s = bmp.GetSize();
                        let k = preview_scale(s.width, s.height, pw, ph);
                        let (tw, th) = (s.width * k, s.height * k);
                        let (dx, dy) = (ox + px + (pw - tw) / 2.0, oy + py + (ph - th) / 2.0);
                        let (vw, vh) = (tw.min(pw), th.min(ph));
                        let d = rect(ox + px + (pw - vw) / 2.0, oy + py + (ph - vh) / 2.0, vw, vh);
                        let r = if vw < pw || vh < ph { 4.0 } else { CLIP_R - 5.0 };
                        let bp = D2D1_BITMAP_BRUSH_PROPERTIES { extendModeX: D2D1_EXTEND_MODE_CLAMP, extendModeY: D2D1_EXTEND_MODE_CLAMP, interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_LINEAR };
                        let brp = D2D1_BRUSH_PROPERTIES { opacity: alpha, transform: Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: dx, M32: dy } };
                        let b = rt.CreateBitmapBrush(bmp, Some(&bp), Some(&brp))?;
                        rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: d, radiusX: r, radiusY: r }, &b);
                    }
                    _ if e.files => {
                        let iy = py + (ph - 64.0) / 2.0;
                        match icon {
                            Some(bmp) => rt.DrawBitmap(bmp, Some(&rect(ox + x + w / 2.0 - 18.0, oy + iy, 36.0, 36.0)), alpha, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None),
                            None => c.text(if e.img { "\u{EB9F}" } else { "\u{E8A5}" }, &fo.icon_big, x, iy, w, 36.0, 0.7),
                        }
                        c.text(&row_label(e), &fo.center, x + 10.0, iy + 44.0, w - 20.0, 20.0, 1.0);
                    }
                    _ => c.text(&card_text(e), &fo.wrap, x + 12.0, y + 11.0, w - 24.0, h - 11.0 - CLIP_FOOT - 4.0, 0.95),
                }
                let fy = y + h - CLIP_FOOT;
                if hot && !tools {
                    c.text("Click to copy", &fo.small, x + 12.0, fy, w - 24.0, CLIP_FOOT, 0.7);
                } else {
                    let lead = if e.pin { 18.0 } else { 0.0 };
                    if e.pin {
                        c.text("\u{E718}", &fo.icon_sm, x + 10.0, fy, 16.0, CLIP_FOOT, 0.9);
                    }
                    c.text(&card_kind(e), &fo.small, x + 12.0 + lead, fy, w - 64.0 - lead, CLIP_FOOT, 0.62);
                    c.text(&age(e.t), &fo.small_r, x + w - 52.0, fy, 40.0, CLIP_FOOT, 0.62);
                }
                if flashing {
                    // Copied: a tick over the preview.
                    c.plate(x + w / 2.0 - 20.0, py + ph / 2.0 - 20.0, 40.0, 40.0, 20.0, 0.72);
                    c.on_plate("\u{E73E}", &fo.icon, x + w / 2.0 - 20.0, py + ph / 2.0 - 20.0, 40.0, 40.0, 1.0);
                } else if hot && tools {
                    let [pin, del] = g.buttons(x, y);
                    for ((bx, by), glyph, h) in [(pin, if e.pin { "\u{E77A}" } else { "\u{E718}" }, Hover::Pin(idx)), (del, "\u{E74D}", Hover::Del(idx))] {
                        let on = self.hover == h;
                        c.plate(bx, by, CLIP_BTN, CLIP_BTN, 8.0, if on { 0.92 } else { 0.66 });
                        c.on_plate(glyph, &fo.icon_sm, bx, by, CLIP_BTN, CLIP_BTN, if on { 1.0 } else { 0.85 });
                    }
                }
                if lifted {
                    rt.SetTransform(&Matrix3x2::identity());
                }
            }
            rt.PopAxisAlignedClip();
            // Position bar, only when there is more to scroll to.
            let max = g.max_scroll(view.len());
            if max > 0 {
                let track = 72.0;
                let len = track * g.lines as f32 / (max + g.lines) as f32;
                let at = (track - len) * (sf / max as f32).min(1.0);
                c.rrect((bw - track) / 2.0, bh - 13.0, track, 4.0, 2.0, 0.1);
                c.rrect((bw - track) / 2.0 + at, bh - 13.0, len, 4.0, 2.0, 0.6);
            }
            return Ok(());
        }

        if self.tab == Tab::Sound && !self.picking() {
            self.draw_devs(&c, &fo);
            let (th, cols, bx) = self.sound_lay();
            let ids = self.mix_ids(cols);
            let mic = self.mic.unwrap_or_default();
            let mix = std::mem::take(&mut self.mix);
            // Vertical track: rounded capsule, fill grows up from a circular base holding the glyph.
            let track = |x: f32, w: f32, h: f32, v: f32, mute: bool, hot: bool, hex: Option<&str>| {
                c.rrect(x, SND_Y, w, h, w / 2.0, if hot { 0.18 } else { 0.12 });
                let fh = w + (h - w) * v;
                let (r, g, b) = hex.map_or(c.fg, parse_rgb);
                c.br.SetColor(&color(r, g, b, if mute { FILL_MUTED_A } else { FILL_A } * c.alpha));
                c.rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: rect(c.ox + x, c.oy + SND_Y + h - fh, w, fh), radiusX: w / 2.0, radiusY: w / 2.0 }, c.br);
            };
            let t = self.tint();
            let ink = |hex: Option<&str>, mute: bool| ink_for(hex.map_or(c.fg, parse_rgb), (t.0, t.1, t.2), if mute { FILL_MUTED_A } else { FILL_A });
            for n in ids {
                let cx = self.col_x(n);
                let (v, mute, name) = if n == 0 { (self.master.0, self.master.1, "Master") } else if n == MIC { (mic.0, mic.1, "Mic") } else { (mix[n - 1].vol, mix[n - 1].mute, mix[n - 1].name.as_str()) };
                let tx = cx + (COL_W - 36.0) / 2.0;
                let key = match n {
                    0 => "@master",
                    MIC => "@mic",
                    _ => mix[n - 1].key.as_str(),
                };
                let hex = self.items.mix_colors.get(key).cloned();
                let hex = hex.as_deref();
                track(tx, 36.0, th, v, mute, self.hover == Hover::Vol(n) || self.slide == Some(n), hex);
                let gy = SND_Y + th - 36.0;
                let glyph = match (n == MIC, mute) {
                    (true, true) => MIC_OFF,
                    (true, false) => MIC_ON,
                    (false, true) => "\u{E74F}",
                    (false, false) => "\u{E767}",
                };
                if n == 0 || n == MIC {
                    c.inked(ink(hex, mute), glyph, &fo.icon, tx, gy + 9.0, 36.0, 20.0, 0.9);
                } else {
                    match self.icon(rt, &mix[n - 1].path, false) {
                        Some(bmp) => {
                            // App icons bring their own colours: a soft shade of the fill keeps them apart from it.
                            if !mute {
                                c.glow(&bmp, glow_rgb(hex.map_or(c.fg, parse_rgb), ink(hex, false)), tx + 8.0, gy + 8.0, 20.0);
                            }
                            rt.DrawBitmap(&bmp, Some(&rect(ox + tx + 8.0, oy + gy + 8.0, 20.0, 20.0)), alpha * if mute { 0.5 } else { 1.0 }, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
                        }
                        None => c.inked(ink(hex, mute), "\u{E8D6}", &fo.icon, tx, gy + 9.0, 36.0, 20.0, 0.9),
                    }
                }
                // Mute button under the track.
                let my = SND_Y + th + 6.0;
                let hot = self.hover == Hover::Mute(n);
                let mx = cx + MUTE_X;
                c.rrect(mx, my, MUTE_D, MUTE_D, MUTE_D / 2.0, if mute { 0.22 } else if hot { 0.14 } else { 0.06 });
                c.text(glyph, &fo.icon, mx, my + 5.0, MUTE_D, 18.0, if mute || hot { 1.0 } else { 0.6 });
                // Colour button: a dot in the slider's colour, darker while muted.
                let (dx, dy) = (mx + MUTE_D + TINT_W / 2.0 + 1.0, my + MUTE_D / 2.0);
                let hot = self.hover == Hover::Tint(n) || self.tint_open.as_deref() == Some(key);
                c.circle(dx, dy, 9.0, if hot { 0.3 } else { 0.1 });
                c.disc(dot_rgb(hex.map_or(c.fg, parse_rgb), mute), dx, dy, 5.0, if hot { 1.0 } else { 0.85 });
                c.text(name, &fo.center, cx - 2.0, my + MUTE_D + 3.0, COL_W + 4.0, 16.0, 0.6);
                if n == if self.mic.is_some() { MIC } else { 0 } {
                    c.rrect(cx + COL_W + 7.0, SND_Y + 8.0, 1.0, th + MUTE_D - 10.0, 0.5, 0.12);
                }
            }
            self.mix = mix;
            // "+" column: pin another app so it always shows.
            let ax = self.col_x(cols) + (COL_W - 36.0) / 2.0;
            let hot = self.hover == Hover::Add;
            c.rrect(ax, SND_Y, 36.0, th, 18.0, if hot { 0.12 } else { 0.05 });
            c.text("\u{E710}", &fo.icon, ax, SND_Y + th / 2.0 - 10.0, 36.0, 20.0, if hot { 1.0 } else { 0.5 });
            c.text("Add", &fo.center, ax - 10.0, SND_Y + th + 6.0 + MUTE_D + 3.0, 56.0, 16.0, if hot { 0.9 } else { 0.5 });
            // Brightness: one iOS-style pill per monitor, left to right.
            let ph = th + MUTE_D + 6.0;
            let n = self.bri.len().max(1);
            for i in 0..n {
                let x = Self::pill_x(bx, i);
                let hot = self.hover == Hover::Bri(i) || self.slide == Some(usize::MAX - i);
                let label = if n > 1 { format!("{}", i + 1) } else { String::new() };
                match self.bri.get(i).copied().flatten() {
                    Some(v) => {
                        track(x, BRI_W, ph, v, false, hot, None);
                        c.inked(ink(None, false), "\u{E706}", &fo.icon_big, x, SND_Y + ph - BRI_W / 2.0 - 14.0, BRI_W, 28.0, 0.85);
                        let t = if n > 1 { format!("{label} \u{00B7} {:.0}%", v * 100.0) } else { format!("{:.0}%", v * 100.0) };
                        c.text(&t, &fo.center, x - 6.0, SND_Y + ph + 3.0, BRI_W + 12.0, 16.0, 0.6);
                    }
                    None => {
                        c.rrect(x, SND_Y, BRI_W, ph, BRI_W / 2.0, 0.06);
                        c.text("\u{E706}", &fo.icon_big, x, SND_Y + ph - BRI_W / 2.0 - 14.0, BRI_W, 28.0, 0.3);
                        let t = if self.bri.is_empty() { "...".to_string() } else if n > 1 { format!("{label} \u{00B7} N/A") } else { "N/A".into() };
                        c.text(&t, &fo.center, x - 6.0, SND_Y + ph + 3.0, BRI_W + 12.0, 16.0, 0.4);
                    }
                }
            }
            self.draw_tints(&c, &fo)?;
            self.draw_dev_list(&c, &fo);
            return Ok(());
        }

        if self.tab == Tab::System {
            if self.sys.is_none() {
                self.sample_sys();
            }
            let Some(s) = self.sys else { return Ok(()) };
            let cw = bw - 2.0 * PAD;
            let up = s.uptime_s;
            let up = if up >= 86400 { format!("{}d {}h", up / 86400, up / 3600 % 24) } else { format!("{}h {}m", up / 3600, up / 60 % 60) };
            let shown = |k: &str| self.items.sys_shown(k);
            let chip_y = sys_chip_y(bw, self.cb().1);
            let up_y = chip_y - SYS_GAP - SYS_UP_H;
            let bottom = if shown("up") { up_y } else { chip_y } - SYS_GAP;
            // Readouts without a sensor on this machine are left out.
            let cards: Vec<_> = SYS_ITEMS.iter().enumerate().filter(|(_, (k, _))| shown(k)).filter_map(|(i, (k, _))| Some((i, *k, s.card(k)?))).collect();
            let cols = sys_cols(cards.len(), self.side == Side::Top);
            for ((i, key, (share, label, detail, warn)), at) in cards.iter().zip(sys_cards(cards.len(), cols, PAD, SYS_CARD_Y, cw, bottom - SYS_CARD_Y)) {
                let hist = &self.sys_hist[*i];
                // Traffic is drawn against its own recent peak: a share of a gigabit link would be a flat line.
                let top = if *key == "net" { hist.iter().fold(1.0f32, |a, b| a.max(*b)) } else { 1.0 };
                let vals: Vec<f32> = hist.iter().map(|v| v / top).collect();
                c.sys_card(&fo, at, *share, label, detail, *warn, &vals);
            }
            if shown("up") {
                c.rrect(PAD, up_y, cw, SYS_UP_H, 11.0, 0.06);
                c.text("\u{E823}", &fo.icon, PAD + 8.0, up_y, 24.0, SYS_UP_H, 0.66);
                c.text("Uptime", &fo.body, PAD + 38.0, up_y, cw - 170.0, SYS_UP_H, 0.66);
                c.text(&up, &fo.val, PAD + cw - 142.0, up_y, 130.0, SYS_UP_H, 0.96);
            }
            // Toggle chips: lit = shown. Always listed, so a hidden readout can be brought back.
            for (i, ((key, label), (cx, row, w))) in SYS_ITEMS.iter().zip(sys_chip_layout(cw)).enumerate() {
                let on = shown(key);
                let hot = self.hover == Hover::SysChip(i);
                let y = chip_y + row as f32 * (SYS_CHIP_H + SYS_CHIP_GAP);
                c.rrect(PAD + cx, y, w, SYS_CHIP_H, 8.0, if on { 0.16 } else if hot { 0.1 } else { 0.05 });
                c.text(label, &fo.center, PAD + cx, y, w, SYS_CHIP_H, if on { 1.0 } else if hot { 0.7 } else { 0.4 });
            }
            return Ok(());
        }

        if self.picking() {
            let cw = bw - 2.0 * PAD;
            let hot = self.hover == Hover::Back;
            c.rrect(PAD, 56.0, 32.0, 32.0, 10.0, if hot { 0.14 } else { 0.06 });
            c.text("\u{E72B}", &fo.icon, PAD, 56.0, 32.0, 32.0, if hot { 1.0 } else { 0.7 });
            c.text(if self.pick_mix { "Pin an app" } else { "Add an app" }, &fo.title, PAD + 44.0, 56.0, 150.0, 32.0, 0.95);
            // Search box: typing goes here while the picker is open.
            let (sx, sw) = (PAD + 200.0, cw - 200.0);
            c.rrect(sx, 58.0, sw, 28.0, 14.0, 0.08);
            c.text("\u{E721}", &fo.icon, sx + 6.0, 58.0, 22.0, 28.0, 0.5);
            if self.pick_q.is_empty() {
                c.text("Search", &fo.body, sx + 32.0, 58.0, sw - 40.0, 28.0, 0.4);
            } else {
                c.text(&format!("{}|", self.pick_q), &fo.body, sx + 32.0, 58.0, sw - 40.0, 28.0, 0.95);
            }
            if self.apps.is_none() {
                c.text(if self.pick_mix { "Finding audio apps..." } else { "Finding apps..." }, &fo.center, PAD, PICK_Y + 20.0, cw, 20.0, 0.6);
                return Ok(());
            }
            if self.pick_hits.is_empty() {
                c.text("No matches", &fo.center, PAD, PICK_Y + 20.0, cw, 20.0, 0.6);
            }
            let rows = self.pick_rows();
            let total = self.pick_hits.len();
            for k in self.pick_scroll..total.min(self.pick_scroll + rows) {
                // Only the visible rows are cloned (icon() needs &mut self).
                let Some((name, path)) = self.apps.as_ref().and_then(|a| a.get(self.pick_hits[k])).cloned() else { continue };
                let (name, path) = (&name, &path);
                let y = PICK_Y + (k - self.pick_scroll) as f32 * PICK_H;
                let hot = self.hover == Hover::App(k);
                if hot {
                    c.rrect(PAD, y, cw, PICK_H - 4.0, 10.0, 0.12);
                }
                let bmp = if self.pick_mix { None } else { self.icon(rt, path, false) };
                match bmp {
                    Some(bmp) => rt.DrawBitmap(&bmp, Some(&rect(ox + PAD + 8.0, oy + y + 6.0, 24.0, 24.0)), alpha, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None),
                    None => c.text(if self.pick_mix { "\u{E767}" } else { "\u{E8A5}" }, &fo.icon, PAD + 8.0, y, 24.0, PICK_H - 4.0, 0.6),
                }
                c.text(name, &fo.body, PAD + 42.0, y, cw - 50.0, PICK_H - 4.0, if hot { 1.0 } else { 0.85 });
            }
            // Thin scroll indicator when the list overflows.
            if total > rows {
                let track = rows as f32 * PICK_H - 4.0;
                let th = (track * rows as f32 / total as f32).max(16.0);
                let ty = PICK_Y + (track - th) * self.pick_scroll as f32 / (total - rows) as f32;
                c.rrect(bw - PAD + 8.0, ty, 3.0, th, 1.5, 0.3);
            }
            return Ok(());
        }

        if self.tab == Tab::Shelf {
            // Sticky notes: "+" card first, then one card per note.
            let n = self.items.notes.len().min(self.note_cap());
            let (ax, ay, nw, nh) = self.note_rect(0);
            let hot = self.hover == Hover::Add;
            c.rrect(ax, ay, nw, nh, 14.0, if hot { 0.14 } else { 0.06 });
            c.text("\u{E710}", &fo.icon_big, ax, ay + nh / 2.0 - 26.0, nw, 36.0, if hot { 1.0 } else { 0.6 });
            c.text("New note", &fo.center, ax, ay + nh / 2.0 + 10.0, nw, 18.0, if hot { 1.0 } else { 0.7 });
            for i in 0..n {
                let (x, y, w, h) = self.note_rect(i + 1);
                let hot = self.hover == Hover::Item(i);
                let editing = self.edit == Some(i);
                c.rrect(x, y, w, h, 14.0, if editing { 0.18 } else if hot { 0.13 } else { 0.08 });
                let t = &self.items.notes[i];
                if t.is_empty() && !editing {
                    c.text("Empty note", &fo.small, x + 12.0, y + 10.0, w - 24.0, h - 20.0, 0.4);
                } else {
                    let s = if editing { format!("{t}|") } else { t.clone() };
                    c.text(&s, &fo.small, x + 12.0, y + 10.0, w - 24.0, h - 20.0, 0.9);
                }
            }
            if n == 0 {
                let cw = bw - 2.0 * PAD;
                c.text("Click a note to type, right-click to delete", &fo.center, PAD, ay + nh + 12.0, cw, 18.0, 0.4);
            }
            return Ok(());
        }

        if self.tab == Tab::Launch {
            let cw = bw - 2.0 * PAD;
            let n = self.shown();
            // Profile chips, "+" new profile, "Launch all".
            let (chips, nx) = self.prof_layout();
            for (i, x, w) in chips {
                let on = i == self.items.sel;
                let hot = self.hover == Hover::Prof(i);
                c.rrect(x, CHIP_Y, w, CHIP_H, 8.0, if on { 0.16 } else if hot { 0.12 } else { 0.06 });
                let name = &self.items.profiles[i].name;
                let label = if on && self.pedit { format!("{name}|") } else if name.is_empty() { "Profile".to_string() } else { name.clone() };
                c.text(&label, &fo.center, x, CHIP_Y, w, CHIP_H, if on { 1.0 } else if hot { 0.8 } else { 0.55 });
            }
            let hot = self.hover == Hover::ProfNew;
            c.rrect(nx, CHIP_Y, PROF_NEW, CHIP_H, 8.0, if hot { 0.16 } else { 0.06 });
            c.text("\u{E710}", &fo.icon, nx, CHIP_Y, PROF_NEW, CHIP_H, if hot { 1.0 } else { 0.6 });
            let ready = !self.items.plan().is_empty();
            let hot = ready && self.hover == Hover::ProfAll;
            let ax0 = bw - PAD - PROF_ALL;
            c.rrect(ax0, CHIP_Y, PROF_ALL, CHIP_H, 12.0, if !ready { 0.06 } else if hot { 0.95 } else { 0.82 });
            if ready {
                c.ink("Launch all", &fo.center, ax0, CHIP_Y, PROF_ALL, CHIP_H, 1.0);
            } else {
                c.text("Launch all", &fo.center, ax0, CHIP_Y, PROF_ALL, CHIP_H, 0.35);
            }
            // "+" tile: opens a file picker.
            let (ax, ay) = self.tile_xy(n);
            let hot = self.hover == Hover::Add;
            c.rrect(ax, ay, TILE, TILE, 14.0, if hot { 0.14 } else { 0.06 });
            c.text("\u{E710}", &fo.icon_big, ax, ay + 8.0, TILE, 36.0, if hot { 1.0 } else { 0.6 });
            c.text("Add", &fo.center, ax + 4.0, ay + 48.0, TILE - 8.0, 18.0, if hot { 1.0 } else { 0.7 });
            if self.items.apps().is_empty() {
                c.text("Add apps to this profile, or drop them here", &fo.center, PAD, ay + TILE + 16.0, cw, 20.0, 0.7);
                c.text("Right-click a tile or a profile to remove it", &fo.center, PAD, ay + TILE + 38.0, cw, 18.0, 0.4);
            }
            for i in 0..n {
                let p = &self.items.apps()[i].clone();
                let (x, y) = self.tile_xy(i);
                let hot = self.hover == Hover::Item(i);
                c.rrect(x, y, TILE, TILE, 14.0, if hot { 0.14 } else { 0.06 });
                match self.icon(rt, p, false) {
                    Some(bmp) => rt.DrawBitmap(&bmp, Some(&rect(ox + x + 20.0, oy + y + 10.0, 32.0, 32.0)), alpha, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None),
                    None => c.text("\u{E8A5}", &fo.icon_big, x, y + 8.0, TILE, 36.0, 0.6),
                }
                c.text(file_name(p), &fo.center, x + 4.0, y + 48.0, TILE - 8.0, 18.0, if hot { 1.0 } else { 0.7 });
            }
            return Ok(());
        }

        if let Some((bright, v, t)) = self.hud {
            let a = (1.4 - t.elapsed().as_secs_f32()).clamp(0.0, 0.3) / 0.3;
            let (hx, hy) = (bw - PAD - 150.0, 14.0);
            let cc = Ctx { rt, br, tl: &tl, fg, acc: self.cov_cur.map(|p| (p[12], p[13], p[14])), alpha: alpha * a, ox, oy };
            cc.rrect(hx, hy, 150.0, 28.0, 14.0, 0.14);
            cc.text(if bright { "\u{E706}" } else if v <= 0.0 { "\u{E74F}" } else { "\u{E767}" }, &fo.icon, hx + 4.0, hy, 24.0, 28.0, 0.9);
            cc.rrect(hx + 32.0, hy + 12.0, 80.0, 4.0, 2.0, 0.2);
            cc.rrect(hx + 32.0, hy + 12.0, 80.0 * v, 4.0, 2.0, 0.95);
            cc.text(&format!("{}%", (v * 100.0).round()), &fo.small_r, hx + 116.0, hy + 6.0, 30.0, 16.0, 0.7);
        }
        // Media tab: every playing session gets an equal player, the rest are small tiles.
        if sessions.is_empty() {
            self.anim.clear();
            c.text("\u{E8D6}", &fo.icon_big, PAD, 90.0, bw - 2.0 * PAD, 36.0, 0.3);
            let broken = self.worker.as_ref().is_some_and(|w| w.broken.load(Ordering::Relaxed));
            let (heading, hint) = media::empty_text(broken);
            c.text(heading, &fo.center, PAD, 130.0, bw - 2.0 * PAD, 24.0, 0.7);
            c.text(hint, &fo.center, PAD, 156.0, bw - 2.0 * PAD, 18.0, 0.4);
            return Ok(());
        }
        let now = Instant::now();
        let dt = now.duration_since(self.anim_t).as_secs_f32().min(0.1);
        self.anim_t = now;
        self.animating = false;
        self.anim.retain(|id, _| sessions.iter().any(|s| &s.id == id));
        let np = self.players.max(1).min(sessions.len());
        for (i, s) in sessions.iter().enumerate().take(np + self.tiles) {
            let (sx, sy) = if i < np {
                let l = self.lay_n(i);
                (l.art.0, l.art.1)
            } else {
                let t = self.tile(i - np);
                (t.0, t.1)
            };
            let (dx, dy, a) = self.ease(&s.id, sx, sy, dt);
            let cc = Ctx { rt, br, tl: &tl, fg, acc: self.cov_cur.map(|p| (p[12], p[13], p[14])), alpha: alpha * a, ox: ox + dx, oy: oy + dy };
            if i < np {
                self.player(rt, &cc, &fo, s, i);
            } else {
                self.tile_card(&cc, &fo, s, i - np);
            }
        }
        Ok(())
    }

    /// Eases a card's slot origin toward (tx, ty); returns (offset x, offset y, alpha). New cards slide and fade in.
    fn ease(&mut self, id: &str, tx: f32, ty: f32, dt: f32) -> (f32, f32, f32) {
        let inst = self.instant();
        let off = if self.side == Side::Top { (24.0, 0.0) } else { (0.0, 24.0) };
        let e = self.anim.entry(id.to_string()).or_insert(if inst { (tx, ty, 1.0) } else { (tx + off.0, ty + off.1, 0.0) });
        if inst {
            *e = (tx, ty, 1.0);
        } else {
            let k = 1.0 - (-dt * 18.0).exp();
            e.0 += (tx - e.0) * k;
            e.1 += (ty - e.1) * k;
            e.2 += (1.0 - e.2) * k;
            if (tx - e.0).abs() < 0.3 && (ty - e.1).abs() < 0.3 && e.2 > 0.99 {
                *e = (tx, ty, 1.0);
            }
        }
        let (cx, cy, a) = *e;
        if cx != tx || cy != ty || a < 1.0 {
            self.animating = true;
        }
        (cx - tx, cy - ty, a)
    }

    /// One full player: cover, title, scrub bar and transport controls.
    unsafe fn player(&mut self, rt: &ID2D1DCRenderTarget, c: &Ctx, fo: &Fonts, p: &media::Media, i: usize) {
        let l = self.lay_n(i);
        let (ox, oy, alpha) = (c.ox, c.oy, c.alpha);
        let art = self.art_for(rt, &p.id, p.art_gen, p.art.clone());
        c.rrect(l.art.0 - 4.0, l.art.1 - 4.0, l.art.2 + 8.0, l.art.2 + 8.0, 18.0, 0.07);
        match &art {
            Some(bmp) => {
                let d = rect(ox + l.art.0, oy + l.art.1, l.art.2, l.art.2);
                // Cover-fit: scale the short side to the square and centre-crop the long side (no stretch).
                let sz = bmp.GetSize();
                let k = l.art.2 / sz.width.min(sz.height).max(1.0);
                let (dx, dy) = ((l.art.2 - sz.width * k) / 2.0, (l.art.2 - sz.height * k) / 2.0);
                let bp = D2D1_BITMAP_BRUSH_PROPERTIES { extendModeX: D2D1_EXTEND_MODE_CLAMP, extendModeY: D2D1_EXTEND_MODE_CLAMP, interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_LINEAR };
                let brp = D2D1_BRUSH_PROPERTIES { opacity: alpha, transform: Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: d.left + dx, M32: d.top + dy } };
                match rt.CreateBitmapBrush(bmp, Some(&bp), Some(&brp)) {
                    Ok(b) => rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: d, radiusX: 14.0, radiusY: 14.0 }, &b),
                    Err(_) => rt.DrawBitmap(bmp, Some(&d), alpha, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None),
                }
            }
            None => {
                c.rrect(l.art.0, l.art.1, l.art.2, l.art.2, 16.0, 0.08);
                c.text("\u{E8D6}", &fo.icon_big, l.art.0, l.art.1, l.art.2, l.art.2, 0.35);
            }
        }
        c.text(&p.title, &fo.title, l.tx, l.ty, l.tw, 22.0, 1.0);
        c.text(&p.artist, &fo.body, l.tx, l.ty + 24.0, l.tw, 18.0, 0.6);
        let (pos, dur) = (p.position(), p.dur);
        let scrubbing = if self.drag_p == i { self.drag } else { None };
        let frac = match scrubbing {
            Some(f) => f as f32,
            None if dur > 0.0 => (pos / dur) as f32,
            None => 0.0,
        };
        let shown = if let Some(f) = scrubbing { f * dur } else { pos };
        c.text(&format!("{}{}", if p.playing { "Now playing \u{B7} " } else { "Paused \u{B7} " }, media::app_name(&p.id)), &fo.small, l.tx, l.ty + 46.0, l.tw, 16.0, 0.4);
        let hot_bar = self.hover == Hover::Scrub(i) || scrubbing.is_some();
        let bh = if hot_bar { 6.0 } else { 4.0 };
        let by = l.sy + 3.0 - bh / 2.0;
        c.rrect(l.tx, by, l.tw, bh, bh / 2.0, 0.16);
        c.rrect_acc(l.tx, by, (l.tw * frac).max(0.0), bh, bh / 2.0, 0.95);
        if hot_bar {
            c.circle_acc(l.tx + l.tw * frac, l.sy + 3.0, 6.0, 1.0);
        }
        c.text(&clock(shown), &fo.small, l.tx, l.sy + 10.0, 60.0, 16.0, 0.55);
        c.text(&clock(dur), &fo.small_r, l.tx + l.tw - 60.0, l.sy + 10.0, 60.0, 16.0, 0.55);
        for (x, kind, h) in [(l.cxs[0], 2, Hover::Prev(i)), (l.cxs[1], if p.playing { 1 } else { 0 }, Hover::Play(i)), (l.cxs[2], 3, Hover::Next(i))] {
            let hot = self.hover == h;
            if kind < 2 {
                let b = if hot { BTN + 4.0 } else { BTN + 2.0 };
                c.rrect_acc(x - b / 2.0, l.cy - b / 2.0, b, b, BTN_R + 1.0, if hot { 1.0 } else { 0.94 });
                c.icon(kind, x, l.cy, 11.0, true, 1.0);
            } else {
                c.rrect(x - BTN / 2.0, l.cy - BTN / 2.0, BTN, BTN, BTN_R, if hot { 0.2 } else { 0.08 });
                c.icon(kind, x, l.cy, 9.0, false, if hot { 1.0 } else { 0.85 });
            }
        }
    }

    /// A paused session as a small card: side by side (top dock) or stacked (side docks).
    unsafe fn tile_card(&self, c: &Ctx, fo: &Fonts, s: &media::Media, i: usize) {
        let (x, y, w, h) = self.tile(i);
        let hot = self.hover == Hover::Sec(i);
        let kind = if s.playing { 1 } else { 0 };
        let status = format!("{} \u{B7} {}", media::app_name(&s.id), if s.playing { "Playing" } else { "Paused" });
        c.rrect(x, y, w, h, 16.0, if hot { 0.12 } else { 0.06 });
        let frac = if s.dur > 0.0 { (s.position() / s.dur).clamp(0.0, 1.0) as f32 } else { 0.0 };
        if self.side == Side::Top {
            c.rrect(x + 14.0, y + 14.0, 40.0, 40.0, 10.0, 0.1);
            c.text("\u{E8D6}", &fo.icon_big, x + 14.0, y + 14.0, 40.0, 40.0, 0.75);
            c.text(&media::app_name(&s.id), &fo.hdr, x + 64.0, y + 15.0, w - 78.0, 20.0, 0.85);
            c.text(if s.playing { "Playing" } else { "Paused" }, &fo.small, x + 64.0, y + 35.0, w - 78.0, 16.0, 0.45);
            c.text(&s.title, &fo.title, x + 14.0, y + 70.0, w - 28.0, 22.0, 1.0);
            c.text(&s.artist, &fo.body, x + 14.0, y + 94.0, w - 28.0, 18.0, 0.6);
            let (px, py) = (x + w - 34.0, y + h - 34.0);
            if s.dur > 0.0 {
                let bw = w - 28.0 - 50.0;
                c.rrect(x + 14.0, py - 1.5, bw, 3.0, 1.5, 0.16);
                c.rrect(x + 14.0, py - 1.5, bw * frac, 3.0, 1.5, 0.8);
            }
            c.rrect(px - 18.0, py - 18.0, 36.0, 36.0, BTN_R, if hot { 1.0 } else { 0.85 });
            c.icon(kind, px, py, 8.0, true, 1.0);
        } else {
            c.rrect(x + 12.0, y + 12.0, 48.0, 48.0, 12.0, 0.1);
            c.text("\u{E8D6}", &fo.icon_big, x + 12.0, y + 12.0, 48.0, 48.0, 0.75);
            let tw = w - 72.0 - 56.0;
            c.text(&s.title, &fo.hdr, x + 72.0, y + 10.0, tw, 20.0, 1.0);
            c.text(&s.artist, &fo.body, x + 72.0, y + 29.0, tw, 16.0, 0.6);
            c.text(&status, &fo.small, x + 72.0, y + 46.0, tw, 16.0, 0.4);
            if s.dur > 0.0 {
                c.rrect(x + 16.0, y + h - 6.0, (w - 32.0) * frac, 2.0, 1.0, 0.5);
            }
            let (px, py) = (x + w - 32.0, y + h / 2.0);
            c.rrect(px - 18.0, py - 18.0, 36.0, 36.0, BTN_R, if hot { 1.0 } else { 0.85 });
            c.icon(kind, px, py, 8.0, true, 1.0);
        }
    }

    // ---- input ----------------------------------------------------------------------------

    /// Window client pixels (from lparam) to panel design coordinates.
    fn panel_pt(&self, lp: LPARAM) -> (f32, f32) {
        let x = (lp.0 & 0xFFFF) as i16 as f32 / self.s;
        let y = ((lp.0 >> 16) & 0xFFFF) as i16 as f32 / self.s;
        let (ox, oy) = self.co();
        (x - ox, y - oy)
    }

    fn hit(&self, x: f32, y: f32) -> Hover {
        let (bw, _) = self.cb();
        if (14.0..42.0).contains(&y) {
            for (tx, tw, tab) in self.tabs() {
                if (tx..tx + tw).contains(&x) {
                    return Hover::Tab(tab);
                }
            }
        }
        if self.tab == Tab::System {
            let cw = bw - 2.0 * PAD;
            let y0 = sys_chip_y(bw, self.cb().1);
            let hit = |&(cx, row, w): &(f32, usize, f32)| {
                let cy = y0 + row as f32 * (SYS_CHIP_H + SYS_CHIP_GAP);
                (PAD + cx..PAD + cx + w).contains(&x) && (cy..cy + SYS_CHIP_H).contains(&y)
            };
            if let Some(i) = sys_chip_layout(cw).iter().position(hit) {
                return Hover::SysChip(i);
            }
            return Hover::None;
        }
        if self.tab == Tab::Sound && !self.picking() {
            if let Some(input) = self.dev_open {
                let (lx, ly, lw, lh, rows) = self.dev_list(input);
                if (lx..lx + lw).contains(&x) && (ly..ly + lh).contains(&y) {
                    let i = ((y - ly - DEV_PAD) / DEV_H).floor();
                    let k = self.dev_scroll + i.max(0.0) as usize;
                    return if i >= 0.0 && (i as usize) < rows && k < self.devs(input).len() { Hover::DevRow(k) } else { Hover::None };
                }
            }
            // The picker is drawn over the device chips, so it takes their clicks too.
            if self.dev_open.is_none() {
                if let Some((px, py)) = self.tint_box() {
                    if (px..px + TINT_BOX.0).contains(&x) && (py..py + TINT_BOX.1).contains(&y) {
                        return Hover::Pick(tint_part(x - px, y - py));
                    }
                }
            }
            if (CHIP_Y..CHIP_Y + CHIP_H).contains(&y) {
                for input in [false, true] {
                    let (px, pw) = self.dev_pill(input);
                    if !self.devs(input).is_empty() && (px..px + pw).contains(&x) {
                        return Hover::Dev(input);
                    }
                }
            }
            if self.dev_open.is_some() {
                return Hover::None; // the faders are behind the list
            }
            let (th, cols, bx) = self.sound_lay();
            for i in 0..self.bri.len() {
                let px = Self::pill_x(bx, i);
                if (px..px + BRI_W).contains(&x) && (SND_Y..SND_Y + th + MUTE_D + 8.0).contains(&y) {
                    return Hover::Bri(i);
                }
            }
            let ax = self.col_x(cols);
            if (ax..ax + COL_W).contains(&x) && (SND_Y..SND_Y + th + MUTE_D + 24.0).contains(&y) {
                return Hover::Add;
            }
            for n in self.mix_ids(cols) {
                let cx = self.col_x(n);
                if !(cx..cx + COL_W).contains(&x) {
                    continue;
                }
                if (SND_Y..SND_Y + th).contains(&y) {
                    return Hover::Vol(n);
                }
                if (SND_Y + th + 6.0..SND_Y + th + 6.0 + MUTE_D).contains(&y) {
                    return if x < cx + MUTE_X + MUTE_D { Hover::Mute(n) } else { Hover::Tint(n) };
                }
            }
            return Hover::None;
        }
        if self.picking() {
            if (PAD..PAD + 32.0).contains(&x) && (56.0..88.0).contains(&y) {
                return Hover::Back;
            }
            if (PAD..bw - PAD).contains(&x) && y >= PICK_Y {
                let k = ((y - PICK_Y) / PICK_H) as usize;
                if k < self.pick_rows() && self.pick_scroll + k < self.pick_hits.len() {
                    return Hover::App(self.pick_scroll + k);
                }
            }
            return Hover::None;
        }
        if self.tab == Tab::Shelf {
            let n = self.items.notes.len().min(self.note_cap());
            for i in 0..=n {
                let (nx, ny, nw, nh) = self.note_rect(i);
                if (nx..nx + nw).contains(&x) && (ny..ny + nh).contains(&y) {
                    return if i == 0 { Hover::Add } else { Hover::Item(i - 1) };
                }
            }
            return Hover::None;
        }
        if self.tab == Tab::Launch {
            if (CHIP_Y..CHIP_Y + CHIP_H).contains(&y) {
                let (chips, nx) = self.prof_layout();
                for (i, cx, w) in chips {
                    if (cx..cx + w).contains(&x) {
                        return Hover::Prof(i);
                    }
                }
                if (nx..nx + PROF_NEW).contains(&x) {
                    return Hover::ProfNew;
                }
                if !self.items.plan().is_empty() && (bw - PAD - PROF_ALL..bw - PAD).contains(&x) {
                    return Hover::ProfAll;
                }
            }
            let n = self.shown();
            for i in 0..=n {
                let (tx, ty) = self.tile_xy(i);
                if (tx..tx + TILE).contains(&x) && (ty..ty + TILE).contains(&y) {
                    return if i == n { Hover::Add } else { Hover::Item(i) };
                }
            }
            return Hover::None;
        }
        if self.tab == Tab::Clip {
            if (CHIP_Y..CHIP_Y + CHIP_H).contains(&y) {
                if (bw - PAD - 46.0..bw - PAD).contains(&x) {
                    return Hover::Clear;
                }
                if self.cfg.clip_tools {
                    let mut cx = PAD;
                    for (id, _, w) in self.chips() {
                        if (cx..cx + w).contains(&x) {
                            return Hover::Chip(id);
                        }
                        cx += w + 4.0;
                    }
                }
            }
            let g = self.clip_grid();
            if let Some(i) = g.at(x, y, self.scroll_f) {
                if let Some(&idx) = self.view().get(i) {
                    if self.cfg.clip_tools && self.hover_row(idx) {
                        let (cx, cy) = g.pos(i, self.scroll_f);
                        let over = |(bx, by): (f32, f32)| (bx..bx + CLIP_BTN).contains(&x) && (by..by + CLIP_BTN).contains(&y);
                        let [pin, del] = g.buttons(cx, cy);
                        if over(pin) {
                            return Hover::Pin(idx);
                        }
                        if over(del) {
                            return Hover::Del(idx);
                        }
                    }
                    return Hover::Row(idx);
                }
            }
            return Hover::None;
        }
        if self.media_len() == 0 {
            return Hover::None; // nothing playing: controls are hidden, so they must not react
        }
        let n = self.media_len();
        for i in 0..self.players.min(n) {
            let l = self.lay_n(i);
            if (l.tx - 6.0..l.tx + l.tw + 6.0).contains(&x) && (l.sy - 10.0..l.sy + 16.0).contains(&y) {
                return Hover::Scrub(i);
            }
            for (cx, h) in [(l.cxs[0], Hover::Prev(i)), (l.cxs[1], Hover::Play(i)), (l.cxs[2], Hover::Next(i))] {
                if (x - cx).abs() <= BTN / 2.0 + 2.0 && (y - l.cy).abs() <= BTN / 2.0 + 2.0 {
                    return h;
                }
            }
        }
        for i in 0..self.tiles.min(n.saturating_sub(self.players)) {
            let (tx, ty, tw, th) = self.tile(i);
            if (tx..tx + tw).contains(&x) && (ty..ty + th).contains(&y) {
                return Hover::Sec(i);
            }
        }
        Hover::None
    }

    /// Buttons only exist on the hovered row, so they are hit-tested only once it is hot.
    fn list(&self) -> &[String] {
        self.items.apps()
    }

    /// Profile chips that fit (index, x, width), always including the selected one, and the x of the "+" chip.
    fn prof_layout(&self) -> (Vec<(usize, f32, f32)>, f32) {
        let (bw, _) = self.cb();
        let limit = bw - PAD - PROF_ALL - 8.0 - PROF_NEW - 4.0;
        let sel = self.items.sel;
        let widths: Vec<f32> = self
            .items
            .profiles
            .iter()
            .enumerate()
            .map(|(i, p)| prof_chip_w(&p.name, self.pedit && i == sel))
            .collect();
        let mut first = 0;
        while first < sel && widths[first..=sel].iter().map(|w| w + 4.0).sum::<f32>() > limit {
            first += 1;
        }
        let (mut x, mut v) = (PAD, Vec::new());
        for i in first..widths.len() {
            if i != sel && x + widths[i] > limit {
                break;
            }
            v.push((i, x, widths[i]));
            x += widths[i] + 4.0;
        }
        (v, x)
    }

    /// Ends renaming the selected profile.
    fn end_pedit(&mut self) {
        if self.pedit {
            self.pedit = false;
            self.items.finish_rename();
        }
    }

    /// Opens every app of the selected profile on a worker thread, so a slow starter never stalls the island.
    fn launch_all(&self) {
        let plan = self.items.plan();
        if plan.is_empty() {
            return;
        }
        std::thread::spawn(move || unsafe {
            use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            for p in &plan {
                open_path(p);
            }
            CoUninitialize();
        });
    }

    /// App picker is up (Launch "+" or Sound "+").
    fn picking(&self) -> bool {
        self.picker && ((self.tab == Tab::Launch && !self.pick_mix) || (self.tab == Tab::Sound && self.pick_mix))
    }

    /// Rebuilds the visible picker rows from the search text (case-insensitive substring).
    fn filter_picker(&mut self) {
        let q = self.pick_q.to_lowercase();
        self.pick_hits = match self.apps.as_ref() {
            Some(a) => a.iter().enumerate().filter(|(_, (n, _))| q.is_empty() || n.to_lowercase().contains(&q)).map(|(i, _)| i).collect(),
            None => Vec::new(),
        };
        self.pick_scroll = 0;
    }

    /// Sticky-note card slot `i` (0 = "+" card): 3 columns, wraps by row.
    fn note_rect(&self, i: usize) -> (f32, f32, f32, f32) {
        let (bw, _) = self.cb();
        let (cols, gap, h) = (3usize, 10.0, 96.0);
        let w = (bw - 2.0 * PAD - gap * (cols - 1) as f32) / cols as f32;
        (PAD + (i % cols) as f32 * (w + gap), 60.0 + (i / cols) as f32 * (h + gap), w, h)
    }

    /// Notes that fit in the box (after the "+" card).
    fn note_cap(&self) -> usize {
        let (_, bh) = self.cb();
        (((bh - 60.0) / 106.0) as usize).max(1) * 3 - 1
    }

    /// Columns and rows of the Shelf/Launch grid for the current box.
    fn grid(&self) -> (usize, usize) {
        let (bw, bh) = self.cb();
        ((((bw - 2.0 * PAD + 8.0) / TILE_P) as usize).max(1), (((bh - TILES_Y - 8.0) / TILE_P) as usize).max(1))
    }

    /// Items drawn in the grid; the slot after them is the "+" tile.
    fn shown(&self) -> usize {
        let (cols, rows) = self.grid();
        self.list().len().min(cols * rows - 1)
    }

    /// Native file picker on its own thread (a modal loop here would stall every Lumen module).
    /// Results come back through PICKED + WM_PICKED.
    fn pick_files(&self) {
        if PICKING.swap(true, Ordering::AcqRel) {
            return; // one dialog at a time
        }
        let hwnd = self.hwnd.0 as isize;
        std::thread::spawn(move || unsafe {
            use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let paths = pick_dialog(false, HWND(hwnd as *mut _));
            CoUninitialize();
            if !paths.is_empty() {
                *PICKED.lock().unwrap_or_else(|e| e.into_inner()) = Some((false, paths));
                let _ = PostMessageW(HWND(hwnd as *mut _), WM_PICKED, WPARAM(0), LPARAM(0));
            }
            PICKING.store(false, Ordering::Release);
        });
    }

    /// Visible rows of the Launch app picker.
    fn pick_rows(&self) -> usize {
        let (_, bh) = self.cb();
        (((bh - PICK_Y - 12.0) / PICK_H) as usize).max(1)
    }

    fn tile_xy(&self, i: usize) -> (f32, f32) {
        let (bw, _) = self.cb();
        let (cols, _) = self.grid();
        let x0 = PAD + (bw - 2.0 * PAD - (cols as f32 * TILE_P - 8.0)) / 2.0;
        (x0 + (i % cols) as f32 * TILE_P, TILES_Y + (i / cols) as f32 * TILE_P)
    }

    fn item_remove(&mut self, i: usize) {
        if self.tab != Tab::Shelf {
            self.items.remove_app(i);
        } else if i < self.items.notes.len() {
            self.items.notes.remove(i);
            self.items.save();
        }
    }

    unsafe fn sample_sys(&mut self) {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
        use windows::Win32::System::SystemInformation::{GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX};
        use windows::Win32::System::Threading::GetSystemTimes;
        self.sys_t = Instant::now();
        let ft = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
        let mut cpu = self.sys.map(|s| s.cpu).unwrap_or(0.0);
        let (mut i, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        if GetSystemTimes(Some(&mut i), Some(&mut k), Some(&mut u)).is_ok() {
            // Kernel time includes idle time.
            let (idle, total) = (ft(i), ft(k) + ft(u));
            let (pi, pt) = self.sys_prev;
            if pt > 0 && total > pt {
                cpu = (1.0 - idle.saturating_sub(pi) as f32 / (total - pt) as f32).clamp(0.0, 1.0);
            }
            self.sys_prev = (idle, total);
        }
        let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        let _ = GlobalMemoryStatusEx(&mut m);
        let mut p = SYSTEM_POWER_STATUS::default();
        let bat = if GetSystemPowerStatus(&mut p).is_ok() && p.BatteryFlag & 128 == 0 && p.BatteryLifePercent <= 100 {
            Some((p.BatteryLifePercent, p.ACLineStatus == 1))
        } else {
            None
        };
        let now_s = GetTickCount64() / 1000;
        // Disk barely moves: hit the volume at most every 30 s.
        let (mut free, mut total) = match self.sys {
            Some(s) if now_s.saturating_sub(s.disk_at) < 30 => (s.disk_free, s.disk_total),
            _ => (0, 0),
        };
        let disk_at = if total == 0 {
            let _ = GetDiskFreeSpaceExW(w!("C:\\"), Some(&mut free), Some(&mut total), None);
            now_s
        } else {
            self.sys.map(|s| s.disk_at).unwrap_or(now_s)
        };
        // Temperature opens every adapter and moves slowly: every other second is enough.
        let (gpu_temp, temp_at) = match self.sys {
            Some(s) if now_s.saturating_sub(s.temp_at) < 2 => (s.gpu_temp, s.temp_at),
            _ => (sysperf::gpu_temp(), now_s),
        };
        let used = m.ullTotalPhys.saturating_sub(m.ullAvailPhys);
        if !self.perf_tried {
            self.perf_tried = true;
            self.perf = sysperf::Perf::new();
        }
        let r = self.perf.as_mut().map_or_else(Default::default, |p| p.sample());
        let s = Sys {
            gpu: r.gpu,
            gpu_temp,
            temp_at,
            ghz: r.ghz,
            net: r.net,
            cpu,
            ram: used as f32 / m.ullTotalPhys.max(1) as f32,
            ram_used: used,
            ram_total: m.ullTotalPhys,
            bat,
            disk_free: free,
            disk_total: total,
            disk_at,
            uptime_s: now_s,
        };
        self.sys = Some(s);
        self.push_sys(&s);
    }

    /// Appends one sample to every graph; a new graph starts as a level line at its first figure.
    fn push_sys(&mut self, s: &Sys) {
        for (h, (key, _)) in self.sys_hist.iter_mut().zip(SYS_ITEMS) {
            let Some(v) = s.level(key) else { continue };
            if h.is_empty() {
                h.extend([v; SYS_POINTS]);
            }
            h.pop_front();
            h.push_back(v);
        }
    }

    fn hover_row(&self, idx: usize) -> bool {
        matches!(self.hover, Hover::Row(h) | Hover::Pin(h) | Hover::Del(h) if h == idx)
    }

    fn scrub_frac(&self, i: usize, x: f32) -> f64 {
        let l = self.lay_n(i);
        (((x - l.tx) / l.tw).clamp(0.0, 1.0)) as f64
    }

    fn duration(&self, i: usize) -> f64 {
        self.nth(i).map(|p| p.1).unwrap_or(0.0)
    }

    unsafe fn clip_changed(&mut self) {
        let _ = KillTimer(self.hwnd, T_CLIP);
        if GetClipboardSequenceNumber() == self.own_seq {
            return;
        }
        let mut got = clip::read(self.hwnd);
        for _ in 0..4 {
            if got.is_some() || !clip::has_files() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
            got = clip::read(self.hwnd);
        }
        let img = if got.is_none() && self.cfg.clip_images { clip::read_image(self.hwnd) } else { None };
        if got.is_some() || img.is_some() {
            if let Some((files, s)) = got {
                crate::info!("island: clipboard captured (files={files}, {} chars)", s.len());
                self.store.add(files, s);
            } else if let Some(p) = img {
                crate::info!("island: image captured");
                self.store.add_image(p);
            }
            self.store.save();
            if self.mode == Mode::Open {
                self.scroll = 0.0;
                self.rehover();
                self.touch();
            } else if self.mode == Mode::Hidden && self.cfg.copy_nudge {
                // Copy nudge: pop the peek pill briefly, then pointer() retracts it.
                self.peek_since = Instant::now();
                self.set_mode(Mode::Peek);
                self.nudge_until = Some(Instant::now() + Duration::from_millis(self.cfg.nudge_ms as u64));
            }
        }
    }

    pub fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        unsafe {
            match msg {
                WM_FRAME => {
                    if PACER.is_fast() {
                        self.tick();
                    }
                }
                WM_TIMER => match wp.0 {
                    T_TICK => {
                        // The vsync pacer drives ticks while animating; the timer is the slow-path fallback.
                        if !PACER.is_fast() || self.last_tick.elapsed() > Duration::from_millis(40) {
                            self.tick()
                        }
                    }
                    T_CLIP => self.clip_changed(),
                    _ => return None,
                },
                WM_CLIPBOARDUPDATE => {
                    SetTimer(self.hwnd, T_CLIP, 80, None);
                }
                WM_MEDIA => {
                    if self.mode != Mode::Hidden {
                        self.sync_tiles();
                        self.touch();
                    }
                }
                WM_PICKED => {
                    if let Some((_, paths)) = PICKED.lock().unwrap_or_else(|e| e.into_inner()).take() {
                        self.items.add(paths);
                        self.touch();
                    }
                }
                WM_APPS => {
                    self.apps = APPS.lock().unwrap_or_else(|e| e.into_inner()).take();
                    self.filter_picker();
                    self.touch();
                }
                WM_BRI => {
                    let b = BRI_READ.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
                    let grow = b.len() != self.bri.len();
                    self.bri = b;
                    if grow && self.shown && self.tab == Tab::Sound {
                        self.place();
                    }
                    self.touch();
                }
                WM_MIX => {
                    let snap = MIX.lock().unwrap_or_else(|e| e.into_inner()).take();
                    if let Some(MixSnap { apps, master, mic, mic_gen, outs, ins }) = snap {
                        let ins = if self.cfg.mic_controls { ins } else { Vec::new() };
                        if outs != self.outs || ins != self.ins {
                            self.outs = outs;
                            self.ins = ins;
                            // An open list follows the change; one that ran empty closes.
                            if let Some(input) = self.dev_open.take().filter(|&i| !self.devs(i).is_empty()) {
                                self.open_devs(input);
                            }
                            self.hover = Hover::None;
                            self.touch();
                        }
                        let master = master.unwrap_or(self.master);
                        // Keep our own mic state if it was changed (or switched off) after this poll began.
                        let mic = if !self.cfg.mic_controls || mic_gen != MIC_GEN.load(Ordering::Acquire) { self.mic } else { mic };
                        // Skip while dragging so the poll never fights the finger; repaint only on change.
                        if self.slide.is_none() && self.wheel.is_none() && self.tint_drag.is_none() && (apps != self.mix || master != self.master || mic != self.mic) {
                            let grow = apps.len() != self.mix.len() || mic.is_some() != self.mic.is_some();
                            self.mix = apps;
                            self.master = master;
                            self.mic = mic;
                            // The app whose colour picker was open is gone: close the picker too.
                            if self.tint_open.is_some() && self.tint_box().is_none() {
                                self.tint_open = None;
                            }
                            if grow && self.shown && self.tab == Tab::Sound {
                                self.place(); // width follows the app count
                            }
                            self.touch();
                        }
                    }
                }
                WM_DEV => {
                    // Overdue, so the next tick retries if a poll is still running.
                    self.mix_t = self.mix_t.checked_sub(Duration::from_secs(5)).unwrap_or(self.mix_t);
                    self.sample_mix();
                }
                WM_CHAR if self.mode == Mode::Open && (self.picking() || self.edit.is_some() || self.pedit) => {
                    let Some(ch) = char::from_u32(wp.0 as u32) else { return Some(LRESULT(0)) };
                    if self.picking() {
                        match ch {
                            '\u{8}' => { self.pick_q.pop(); }
                            '\u{1b}' => self.picker = false,
                            c if !c.is_control() => self.pick_q.push(c),
                            _ => {}
                        }
                        self.filter_picker();
                    } else if self.pedit {
                        match ch {
                            '\u{1b}' | '\r' => self.end_pedit(),
                            c => {
                                if let Some(p) = self.items.profiles.get_mut(self.items.sel) {
                                    match c {
                                        '\u{8}' => { p.name.pop(); }
                                        c if !c.is_control() && p.name.chars().count() < NAME_MAX => p.name.push(c),
                                        _ => {}
                                    }
                                }
                                self.items.save();
                            }
                        }
                    } else if let Some(i) = self.edit {
                        if let Some(t) = self.items.notes.get_mut(i) {
                            match ch {
                                '\u{8}' => { t.pop(); }
                                '\u{1b}' => self.edit = None,
                                '\r' => t.push('\n'),
                                c if !c.is_control() => t.push(c),
                                _ => {}
                            }
                        }
                        self.items.save();
                    }
                    self.hover = Hover::None;
                    self.touch();
                    return Some(LRESULT(0));
                }
                WM_MOUSEACTIVATE => return Some(LRESULT(MA_NOACTIVATE as isize)),
                WM_DROPFILES => {
                    let h = HDROP(wp.0 as _);
                    let n = DragQueryFileW(h, 0xFFFFFFFF, None);
                    let mut paths = Vec::new();
                    for i in 0..n {
                        let mut buf = vec![0u16; DragQueryFileW(h, i, None) as usize + 1];
                        let len = DragQueryFileW(h, i, Some(&mut buf)) as usize;
                        paths.push(String::from_utf16_lossy(&buf[..len]));
                    }
                    DragFinish(h);
                    // Off the Launch tab the new tile would go unseen, so only apps are taken there.
                    paths.retain(|p| self.tab == Tab::Launch || is_app(p));
                    if !paths.is_empty() && self.cfg.tab_launch {
                        self.items.add(paths);
                        self.touch();
                    }
                }
                WM_MOUSEMOVE => {
                    let (x, y) = self.panel_pt(lp);
                    if self.drag.is_some() {
                        self.drag = Some(self.scrub_frac(self.drag_p, x));
                        self.touch();
                    }
                    if self.tint_drag.is_some() {
                        self.tint_to(x, y);
                        self.touch();
                        return Some(LRESULT(0));
                    }
                    if let Some(n) = self.slide {
                        self.slide_to(n, y);
                        self.touch();
                        return Some(LRESULT(0));
                    }
                    if let Some((px, py, i)) = self.press {
                        let mut pt = POINT::default();
                        let _ = GetCursorPos(&mut pt);
                        if (pt.x - px).abs() > GetSystemMetrics(SM_CXDRAG) || (pt.y - py).abs() > GetSystemMetrics(SM_CYDRAG) {
                            self.press = None;
                            let _ = ReleaseCapture();
                            // Button already up (fast flick): the release is a click, not a drag.
                            let down = GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000 != 0;
                            if self.tab != Tab::Clip {
                                if let Some(p) = self.list().get(i).cloned() {
                                    if down {
                                        clip::drag(self.hwnd, &clip::Entry { t: 0, files: true, s: p, size: 0, pin: false, img: false });
                                    } else {
                                        open_path(&p);
                                    }
                                }
                            } else if let Some(e) = self.store.items.get(i).cloned() {
                                if down {
                                    clip::drag(self.hwnd, &e);
                                } else if clip::write(self.hwnd, &e) {
                                    self.own_seq = GetClipboardSequenceNumber();
                                    self.flash = Some((i, Instant::now()));
                                    if self.cfg.paste_on_click { send_paste(); }
                                }
                            }
                            self.hover = Hover::None;
                            self.touch();
                            return Some(LRESULT(0));
                        }
                    }
                    let h = if self.mode == Mode::Open { self.hit(x, y) } else { Hover::None };
                    if h != self.hover {
                        self.hover = h;
                        self.touch();
                    }
                }
                WM_LBUTTONDOWN => {
                    if self.mode != Mode::Open {
                        return Some(LRESULT(0));
                    }
                    let (x, y) = self.panel_pt(lp);
                    if self.pedit && self.hit(x, y) != Hover::Prof(self.items.sel) {
                        self.end_pedit();
                    }
                    let hit = self.hit(x, y);
                    if let (Some(open), false) = (self.dev_open, matches!(hit, Hover::Tab(_))) {
                        self.dev_click(open, hit);
                        self.hover = self.hit(x, y);
                        self.touch();
                        return Some(LRESULT(0));
                    }
                    if let (Some(key), false) = (self.tint_open.clone(), matches!(hit, Hover::Tab(_))) {
                        // A click anywhere else closes the picker; another colour button moves it.
                        match hit {
                            Hover::Pick(TintPart::Pad) => {}
                            Hover::Pick(TintPart::Reset) => {
                                self.items.set_tint(&key, None);
                                self.items.save();
                                self.open_tint(Some(key));
                            }
                            Hover::Pick(part) => {
                                self.tint_drag = Some(part);
                                SetCapture(self.hwnd);
                                self.tint_to(x, y);
                            }
                            Hover::Tint(n) if self.tint_key(n).as_ref() != Some(&key) => self.open_tint(self.tint_key(n)),
                            _ => self.tint_open = None,
                        }
                        self.hover = self.hit(x, y);
                        self.touch();
                        return Some(LRESULT(0));
                    }
                    match hit {
                        Hover::Scrub(i) if self.duration(i) > 0.0 => {
                            self.drag_p = i;
                            self.drag = Some(self.scrub_frac(i, x));
                            self.seek = self.nth(i);
                            SetCapture(self.hwnd);
                        }
                        Hover::Tab(t) => {
                            if self.tab != t {
                                let tabs = self.tabs();
                                let pos = |x: Tab| tabs.iter().position(|q| q.2 == x).unwrap_or(0);
                                self.tab_dir = if pos(t) > pos(self.tab) { 1.0 } else { -1.0 };
                                self.tab_a = 0.0;
                            }
                            self.tab = t;
                            self.dev_open = None;
                            self.tint_open = None;
                            self.picker = false;
                            self.edit = None;
                            self.end_pedit();
                            self.reset_scroll();
                            self.hover = Hover::None;
                            if t == Tab::Sound {
                                self.sample_mix();
                                read_brightness(self.hwnd);
                            }
                            self.fit_sys(true);
                            if self.shown {
                                self.place();
                            }
                        }
                        Hover::Prev(i) => {
                            if let Some((id, _)) = self.nth(i) {
                                self.send(media::Cmd::Prev(id));
                            }
                        }
                        Hover::Play(i) => {
                            if let Some((id, _)) = self.nth(i) {
                                self.send(media::Cmd::Toggle(id));
                            }
                        }
                        Hover::Next(i) => {
                            if let Some((id, _)) = self.nth(i) {
                                self.send(media::Cmd::Next(id));
                            }
                        }
                        Hover::Sec(i) => {
                            if let Some(id) = self.sec_id(i) {
                                self.send(media::Cmd::Toggle(id));
                            }
                        }
                        Hover::Clear => {
                            self.store.clear();
                            self.store.save();
                            self.flash = None;
                            self.reset_scroll();
                        }
                        Hover::Chip(f) => {
                            self.filter = f;
                            self.reset_scroll();
                        }
                        Hover::Pin(i) => {
                            self.store.toggle_pin(i);
                            self.store.save();
                            self.clamp_scroll();
                        }
                        Hover::Del(i) => {
                            self.store.remove(i);
                            self.store.save();
                            self.flash = None;
                            self.hover = Hover::None;
                            self.clamp_scroll();
                        }
                        Hover::Item(i) if self.tab == Tab::Shelf => {
                            self.edit = if self.edit == Some(i) { None } else { Some(i) };
                            let _ = SetForegroundWindow(self.hwnd);
                        }
                        Hover::Row(i) | Hover::Item(i) => {
                            // Copy/open happens on release (a click); moving first turns it into a drag-out.
                            let mut pt = POINT::default();
                            let _ = GetCursorPos(&mut pt);
                            self.press = Some((pt.x, pt.y, i));
                            SetCapture(self.hwnd);
                        }
                        Hover::Add if self.tab == Tab::Launch || self.tab == Tab::Sound => {
                            let mix = self.tab == Tab::Sound;
                            // Both pickers share `apps`; rescan when switching kind (sessions change anyway).
                            if mix || self.pick_mix || self.apps.is_none() {
                                self.apps = None;
                                if mix { scan_sessions(self.hwnd) } else { scan_apps(self.hwnd) }
                            }
                            self.picker = true;
                            self.pick_mix = mix;
                            self.pick_q.clear();
                            self.filter_picker();
                            self.hover = Hover::None;
                            let _ = SetForegroundWindow(self.hwnd); // so typing reaches the search box
                        }
                        Hover::Add if self.tab == Tab::Shelf => {
                            self.items.notes.push(String::new());
                            self.edit = Some(self.items.notes.len() - 1);
                            self.items.save();
                            let _ = SetForegroundWindow(self.hwnd);
                        }
                        Hover::Add => self.pick_files(),
                        Hover::Prof(i) => {
                            if i == self.items.sel {
                                self.pedit = true;
                                let _ = SetForegroundWindow(self.hwnd); // so typing reaches the name
                            } else {
                                self.items.sel = i;
                                self.items.save();
                            }
                        }
                        Hover::ProfNew => {
                            self.items.new_profile();
                            self.pedit = true;
                            self.hover = Hover::None;
                            let _ = SetForegroundWindow(self.hwnd);
                        }
                        Hover::ProfAll => self.launch_all(),
                        Hover::SysChip(i) => {
                            if let Some((key, _)) = SYS_ITEMS.get(i) {
                                self.items.toggle_sys(key);
                                self.fit_sys(false);
                                self.dirty = true;
                            }
                        }
                        Hover::Back => {
                            self.picker = false;
                            self.hover = Hover::None;
                        }
                        Hover::App(k) => {
                            if let Some((_, p)) = self.pick_hits.get(k).and_then(|&a| self.apps.as_ref()?.get(a)).cloned() {
                                if self.pick_mix {
                                    if !self.items.mix_pins.iter().any(|q| q.eq_ignore_ascii_case(&p)) {
                                        self.items.mix_pins.push(p);
                                        self.items.save();
                                    }
                                    self.sample_mix();
                                } else {
                                    self.items.add(vec![p]);
                                }
                            }
                            self.picker = false;
                            self.hover = Hover::None;
                        }
                        Hover::Vol(n) => {
                            self.slide = Some(n);
                            SetCapture(self.hwnd);
                            self.slide_to(n, y);
                        }
                        Hover::Bri(i) if matches!(self.bri.get(i), Some(Some(_))) => {
                            self.slide = Some(usize::MAX - i);
                            SetCapture(self.hwnd);
                            self.slide_to(usize::MAX - i, y);
                        }
                        Hover::Mute(n) => self.toggle_mute(n),
                        Hover::Tint(n) => self.open_tint(self.tint_key(n)),
                        Hover::Dev(input) => self.open_devs(input),
                        _ => {}
                    }
                    self.touch();
                }
                WM_LBUTTONUP => {
                    if self.slide.take().is_some() | self.end_tint_drag() {
                        let _ = ReleaseCapture();
                        self.touch();
                    }
                    if let Some(f) = self.drag.take() {
                        let _ = ReleaseCapture();
                        if let Some((id, d)) = self.seek.take() {
                            self.send(media::Cmd::Seek(id, f * d));
                        }
                        self.touch();
                    }
                    if let Some((_, _, i)) = self.press.take() {
                        let _ = ReleaseCapture();
                        if self.tab != Tab::Clip {
                            if let Some(p) = self.list().get(i).cloned() {
                                open_path(&p);
                            }
                        } else if let Some(e) = self.store.items.get(i).cloned() {
                            if clip::write(self.hwnd, &e) {
                                self.own_seq = GetClipboardSequenceNumber();
                                self.flash = Some((i, Instant::now()));
                                if self.cfg.paste_on_click { send_paste(); }
                            }
                        }
                        self.touch();
                    }
                }
                WM_CAPTURECHANGED => {
                    if self.drag.take().is_some() | self.press.take().is_some() | self.slide.take().is_some() | self.end_tint_drag() {
                        self.touch();
                    }
                }
                WM_RBUTTONUP => {
                    if self.mode == Mode::Open {
                        if self.end_tint_drag() {
                            let _ = ReleaseCapture();
                        }
                        if self.dev_open.take().is_some() | self.tint_open.take().is_some() {
                            self.touch();
                            return Some(LRESULT(0));
                        }
                        let (x, y) = self.panel_pt(lp);
                        let h = self.hit(x, y);
                        if let (Tab::Sound, Hover::Vol(n) | Hover::Mute(n) | Hover::Tint(n)) = (self.tab, h) {
                            // Right-click an app column: unpin it (it still shows while playing).
                            if let Some(key) = n.checked_sub(1).and_then(|k| self.mix.get(k)).map(|c| c.key.clone()) {
                                self.items.mix_pins.retain(|q| !q.eq_ignore_ascii_case(&key));
                                self.items.save();
                                self.sample_mix();
                            }
                        } else if let Hover::Prof(i) = h {
                            self.end_pedit();
                            self.items.delete_profile(i);
                            self.hover = Hover::None;
                            self.touch();
                        } else if let Hover::Item(i) = h {
                            if self.tab == Tab::Shelf {
                                self.edit = match self.edit {
                                    Some(e) if e == i => None,
                                    Some(e) if e > i => Some(e - 1),
                                    e => e,
                                };
                            }
                            self.item_remove(i);
                            self.hover = Hover::None;
                            self.touch();
                        } else if let Hover::Row(i) | Hover::Pin(i) | Hover::Del(i) = self.hit(x, y) {
                            self.store.remove(i);
                            self.flash = None;
                            self.store.save();
                            self.clamp_scroll();
                            self.hover = Hover::None;
                            self.touch();
                        }
                    }
                }
                WM_MOUSEWHEEL | 0x020E => {
                    let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as i32;
                    // Launch tab: wheel flips between profiles.
                    if self.tab == Tab::Launch && !self.picking() {
                        let last = self.items.profiles.len().saturating_sub(1);
                        let sel = if delta > 0 { self.items.sel.saturating_sub(1) } else { (self.items.sel + 1).min(last) };
                        if sel != self.items.sel {
                            self.end_pedit();
                            self.items.sel = sel;
                            self.items.save();
                            self.touch();
                        }
                        return Some(LRESULT(0));
                    }
                    // Sound tab: wheel (up or right = louder) eases the hovered fader toward a target.
                    if self.tab == Tab::Sound && !self.picking() {
                        if let Some(input) = self.dev_open {
                            let last = self.devs(input).len().saturating_sub(self.dev_list(input).4);
                            let was = self.dev_scroll;
                            self.dev_scroll = if delta > 0 { was.saturating_sub(1) } else { (was + 1).min(last) };
                            if self.dev_scroll != was {
                                self.hover = Hover::None; // re-hit on next mouse move
                                self.touch();
                            }
                            return Some(LRESULT(0));
                        }
                        let id = match self.hover {
                            Hover::Vol(n) | Hover::Mute(n) => Some(n),
                            Hover::Bri(i) => Some(usize::MAX - i),
                            _ => None,
                        };
                        if let Some(id) = id {
                            if let Some(cur) = self.level_of(id) {
                                let base = match self.wheel { Some((w, t, _)) if w == id => t, _ => cur };
                                let t = (base + delta as f32 / 120.0 * 0.04).clamp(0.0, 1.0);
                                let c = match self.wheel { Some((w, _, c)) if w == id => c, _ => cur };
                                self.wheel = Some((id, t, c));
                                self.touch();
                            }
                        }
                        return Some(LRESULT(0));
                    }
                    if msg != WM_MOUSEWHEEL && self.tab != Tab::Clip {
                        return Some(LRESULT(0));
                    }
                    // Precision touchpads send deltas under 120; still move one step.
                    let notches = if delta.abs() >= 120 { delta / 120 } else { delta.signum() };
                    if self.tab == Tab::Media && self.cfg.media_controls {
                        // MK_SHIFT: brightness, plain wheel: volume; both eased like the Sound faders.
                        let bright = wp.0 & 0x4 != 0;
                        let id = if bright { usize::MAX - mixer::monitor_of(self.hwnd) } else { 0 };
                        let live = matches!(self.wheel, Some((w, _, _)) if w == id);
                        if !live {
                            // Levels are only sampled on the Sound tab; read the device fresh.
                            if bright {
                                let i = usize::MAX - id;
                                if self.bri.len() <= i { self.bri.resize(i + 1, None); }
                                self.bri[i] = mixer::brightness(i, None);
                            } else if let Some(m) = mixer::master() {
                                self.master = m;
                            }
                        }
                        if let Some(cur) = self.level_of(id) {
                            let (base, c) = match self.wheel { Some((w, t, c)) if w == id => (t, c), _ => (cur, cur) };
                            let t = (base + notches as f32 * if bright { 0.1 } else { 0.04 }).clamp(0.0, 1.0);
                            self.wheel = Some((id, t, c));
                            self.hud = Some((bright, c, Instant::now()));
                            self.touch();
                        }
                    }
                    if self.picking() {
                        let max = self.pick_hits.len().saturating_sub(self.pick_rows()) as i32;
                        let n = (self.pick_scroll as i32 - notches * 3).clamp(0, max) as usize;
                        if n != self.pick_scroll {
                            self.pick_scroll = n;
                            self.hover = Hover::None; // re-hit on next mouse move
                            self.touch();
                        }
                        return Some(LRESULT(0));
                    }
                    if self.tab != Tab::Clip {
                        return Some(LRESULT(0));
                    }
                    let g = self.clip_grid();
                    // Tilting right (positive) moves forward, the opposite of rolling up. Touchpads send small deltas: they scroll by just as much.
                    let turn = if msg == WM_MOUSEWHEEL { -delta } else { delta } as f32 / 120.0;
                    let to = (self.scroll + turn * g.notch()).clamp(0.0, g.max_scroll(self.view().len()) as f32);
                    if to != self.scroll {
                        self.scroll = to;
                        self.touch();
                    }
                }
                _ => return None,
            }
        }
        Some(LRESULT(0))
    }

    fn send(&self, c: media::Cmd) {
        if let Some(w) = &self.worker {
            w.send(c);
        }
    }
}

impl Drop for Island {
    fn drop(&mut self) {
        unsafe {
            let _ = KillTimer(self.hwnd, T_TICK);
            let _ = KillTimer(self.hwnd, T_CLIP);
            let _ = RemoveClipboardFormatListener(self.hwnd);
            self.store.save();
            self.worker = None;
            let _ = DestroyWindow(self.hwnd);
            self.release_surface();
            let _ = DeleteDC(self.dc);
        }
    }
}

/// A 256x256 warm-to-violet sweep, as a 24-bit BMP (WIC decodes it like any cover). Used only by `--island-snapshot media`.
fn sample_cover() -> Vec<u8> {
    const N: usize = 256;
    let mut b = Vec::with_capacity(54 + N * N * 3);
    b.extend_from_slice(b"BM");
    b.extend_from_slice(&((54 + N * N * 3) as u32).to_le_bytes());
    b.extend_from_slice(&[0; 4]);
    b.extend_from_slice(&54u32.to_le_bytes());
    b.extend_from_slice(&40u32.to_le_bytes());
    b.extend_from_slice(&(N as i32).to_le_bytes());
    b.extend_from_slice(&(N as i32).to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&24u16.to_le_bytes());
    b.extend_from_slice(&[0; 24]);
    // Original sunset-over-water artwork (rows are bottom-up in a BMP).
    let mix = |a: [f32; 3], c: [f32; 3], t: f32| [a[0] + (c[0] - a[0]) * t, a[1] + (c[1] - a[1]) * t, a[2] + (c[2] - a[2]) * t];
    for y in 0..N {
        let yy = (N - 1 - y) as f32;
        for x in 0..N {
            let xf = x as f32;
            let hor = 168.0;
            let mut c = if yy < hor { mix([0.07, 0.05, 0.22], [0.95, 0.38, 0.42], (yy / hor).powf(1.6)) } else { mix([0.10, 0.06, 0.24], [0.03, 0.03, 0.12], ((yy - hor) / (N as f32 - hor)).min(1.0)) };
            let (dx, dy) = (xf - 128.0, yy - 140.0);
            let d = (dx * dx + dy * dy).sqrt();
            let slit = yy > 128.0 && ((yy - 128.0) as i32 % 9) < ((yy - 128.0) / 9.0) as i32;
            if d < 62.0 && yy < hor && !slit {
                c = mix([1.0, 0.82, 0.40], [0.98, 0.35, 0.55], ((yy - 78.0) / 90.0).clamp(0.0, 1.0));
            }
            if yy >= hor && dx.abs() < 46.0 - (yy - hor) * 0.5 && ((yy as i32) % 6) < 3 {
                c = mix(c, [0.98, 0.45, 0.50], 0.55);
            }
            b.extend_from_slice(&[(c[2] * 255.0) as u8, (c[1] * 255.0) as u8, (c[0] * 255.0) as u8]);
        }
    }
    b
}

unsafe fn shell_icon(rt: &ID2D1DCRenderTarget, wic: &IWICImagingFactory, path: &str) -> Option<ID2D1Bitmap> {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let mut info = SHFILEINFOW::default();
    let r = SHGetFileInfoW(PCWSTR(wide.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut info as *mut SHFILEINFOW), std::mem::size_of::<SHFILEINFOW>() as u32, SHGFI_ICON | SHGFI_LARGEICON);
    if r == 0 || info.hIcon.is_invalid() {
        return None;
    }
    let out = (|| {
        let b = wic.CreateBitmapFromHICON(info.hIcon).ok()?;
        let conv = wic.CreateFormatConverter().ok()?;
        conv.Initialize(&b, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        conv.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 || w > 256 || h > 256 {
            return None;
        }
        let mut data = vec![0u8; (w * h * 4) as usize];
        conv.CopyPixels(std::ptr::null(), w * 4, &mut data).ok()?;
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        rt.CreateBitmap(D2D_SIZE_U { width: w, height: h }, Some(data.as_ptr() as *const _), w * 4, &props).ok()
    })();
    let _ = DestroyIcon(info.hIcon);
    out
}

unsafe fn decode(rt: &ID2D1DCRenderTarget, wic: &IWICImagingFactory, bytes: &[u8]) -> Option<ID2D1Bitmap> {
    let stream = wic.CreateStream().ok()?;
    stream.InitializeFromMemory(bytes).ok()?;
    let dec = wic.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
    let frame = dec.GetFrame(0).ok()?;
    let conv = wic.CreateFormatConverter().ok()?;
    conv.Initialize(&frame, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
    let (mut w, mut h) = (0u32, 0u32);
    conv.GetSize(&mut w, &mut h).ok()?;
    if w == 0 || h == 0 || w > 4096 || h > 4096 {
        return None;
    }
    let mut data = vec![0u8; (w * h * 4) as usize];
    conv.CopyPixels(std::ptr::null(), w * 4, &mut data).ok()?;
    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
    };
    rt.CreateBitmap(D2D_SIZE_U { width: w, height: h }, Some(data.as_ptr() as *const _), w * 4, &props).ok()
}

/// The cover shrunk to 48x48 and blurred smooth: its own colours where they sit, like ambient light.
unsafe fn cover_blur(wic: &IWICImagingFactory, bytes: &[u8]) -> Option<Vec<u8>> {
    let stream = wic.CreateStream().ok()?;
    stream.InitializeFromMemory(bytes).ok()?;
    let frame = wic.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?.GetFrame(0).ok()?;
    let sc = wic.CreateBitmapScaler().ok()?;
    sc.Initialize(&frame, 48, 48, WICBitmapInterpolationModeFant).ok()?;
    let conv = wic.CreateFormatConverter().ok()?;
    conv.Initialize(&sc, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
    let mut px = vec![0u8; 48 * 48 * 4];
    conv.CopyPixels(std::ptr::null(), 48 * 4, &mut px).ok()?;
    blur_sat(&mut px, 48, 48, 1.5);
    blur_sat(&mut px, 48, 48, 1.0);
    // Auto-levels: a dark cover (black with a few orange bits) would average to black, so stretch the
    // brightest blurred area to a fixed level. The panel's dark layer then keeps text readable.
    let top = px.chunks_exact(4).map(|p| p[0].max(p[1]).max(p[2])).max().unwrap_or(0) as f32 / 255.0;
    let gain = (0.6 / top.max(0.05)).clamp(1.0, 10.0);
    for p in px.chunks_exact_mut(4) {
        for c in &mut p[..3] {
            *c = (*c as f32 * gain).min(255.0) as u8;
        }
    }
    Some(px)
}

/// The cover's palette as 5 rgb triples: dark glass base, three glows, light accent.
/// Lightness is fixed per role so white text stays readable on the result.
unsafe fn cover_palette(wic: &IWICImagingFactory, bytes: &[u8]) -> Option<[f32; 15]> {
    let stream = wic.CreateStream().ok()?;
    stream.InitializeFromMemory(bytes).ok()?;
    let frame = wic.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?.GetFrame(0).ok()?;
    let sc = wic.CreateBitmapScaler().ok()?;
    sc.Initialize(&frame, 16, 16, WICBitmapInterpolationModeFant).ok()?;
    let conv = wic.CreateFormatConverter().ok()?;
    conv.Initialize(&sc, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
    let mut d = [0u8; 16 * 16 * 4];
    conv.CopyPixels(std::ptr::null(), 64, &mut d).ok()?;
    // 12 hue buckets weighted by vividness (saturation x brightness): the cover's colours, ranked.
    let mut bins = [(0.0f32, [0.0f32; 3]); 12];
    for p in d.chunks_exact(4) {
        let (r, g, b) = (p[2] as f32 / 255.0, p[1] as f32 / 255.0, p[0] as f32 / 255.0);
        let (mx, mn) = (r.max(g).max(b), r.min(g).min(b));
        let c = mx - mn;
        if c < 0.08 {
            continue;
        }
        let w = c * mx;
        let h = if mx == r { ((g - b) / c).rem_euclid(6.0) } else if mx == g { (b - r) / c + 2.0 } else { (r - g) / c + 4.0 };
        let e = &mut bins[(h * 2.0) as usize % 12];
        e.0 += w;
        e.1[0] += w * h * 60.0;
        e.1[1] += w * (c / mx);
        e.1[2] += w;
    }
    // (hue, saturation, weight) per bucket, best first.
    let mut v: Vec<(f32, f32, f32)> = bins.iter().filter(|b| b.0 > 0.0).map(|b| (b.1[0] / b.0, b.1[1] / b.0, b.0)).collect();
    v.sort_by(|a, b| b.2.total_cmp(&a.2));
    // Greyscale covers: neutral glass, soft white accent.
    let Some(&(h1, s1, w1)) = v.first().filter(|f| f.2 > 0.6) else {
        let g = hsl(0.0, 0.0, 0.26);
        let mut p = [0.0f32; 15];
        for (i, c) in [hsl(0.0, 0.0, 0.08), g, g, g, (0.92, 0.92, 0.94)].iter().enumerate() {
            p[i * 3..i * 3 + 3].copy_from_slice(&[c.0, c.1, c.2]);
        }
        return Some(p);
    };
    let far = |h: f32, o: f32| {
        let d = (h - o).rem_euclid(360.0);
        d.min(360.0 - d)
    };
    // Second and third colours: next-best hues at least 50 degrees apart, else a shifted copy of the first.
    let (h2, s2) = v.iter().find(|x| far(x.0, h1) >= 50.0 && x.2 > w1 * 0.15).map(|x| (x.0, x.1)).unwrap_or((h1 + 40.0, s1));
    let (h3, s3) = v.iter().find(|x| far(x.0, h1) >= 50.0 && far(x.0, h2) >= 50.0 && x.2 > w1 * 0.15).map(|x| (x.0, x.1)).unwrap_or((h1 - 35.0, s1));
    let sat = |s: f32| s.clamp(0.5, 0.85);
    let mut p = [0.0f32; 15];
    for (i, c) in [
        hsl(h1, s1.clamp(0.3, 0.6), 0.09),
        hsl(h1, sat(s1), 0.36),
        hsl(h2, sat(s2), 0.34),
        hsl(h3, sat(s3), 0.32),
        hsl(h1, 0.9, 0.62),
    ]
    .iter()
    .enumerate()
    {
        p[i * 3..i * 3 + 3].copy_from_slice(&[c.0, c.1, c.2]);
    }
    Some(p)
}

/// A saved clipboard image shrunk to `side` pixels, so the cache does not hold full screenshots.
unsafe fn thumb(rt: &ID2D1DCRenderTarget, wic: &IWICImagingFactory, path: &str, side: f32) -> Option<ID2D1Bitmap> {
    let bytes = std::fs::read(path).ok()?;
    let stream = wic.CreateStream().ok()?;
    stream.InitializeFromMemory(&bytes).ok()?;
    let dec = wic.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
    let frame = dec.GetFrame(0).ok()?;
    let (mut w, mut h) = (0u32, 0u32);
    frame.GetSize(&mut w, &mut h).ok()?;
    if w == 0 || h == 0 {
        return None;
    }
    let k = (side / w.max(h) as f32).min(1.0);
    let (tw, th) = (((w as f32 * k) as u32).max(1), ((h as f32 * k) as u32).max(1));
    let sc = wic.CreateBitmapScaler().ok()?;
    sc.Initialize(&frame, tw, th, WICBitmapInterpolationModeFant).ok()?;
    let conv = wic.CreateFormatConverter().ok()?;
    conv.Initialize(&sc, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
    let mut data = vec![0u8; (tw * th * 4) as usize];
    conv.CopyPixels(std::ptr::null(), tw * 4, &mut data).ok()?;
    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
    };
    rt.CreateBitmap(D2D_SIZE_U { width: tw, height: th }, Some(data.as_ptr() as *const _), tw * 4, &props).ok()
}

unsafe fn create_window() -> Result<HWND> {
    let instance = GetModuleHandleW(None)?;
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wndproc),
        hInstance: instance.into(),
        hCursor: LoadCursorW(None, IDC_ARROW)?,
        lpszClassName: w!("LumenIsland"),
        ..Default::default()
    };
    RegisterClassExW(&class);
    // Keep the island's input and animation frames ahead of background work when the machine is busy.
    {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
    }
    let hwnd = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
        w!("LumenIsland"),
        w!("Lumen Island"),
        WS_POPUP,
        0,
        0,
        1,
        1,
        None,
        None,
        instance,
        None,
    )?;
    // Vsync pacer: while animating, wake the UI thread once per display refresh (SetTimer is capped near 60 Hz).
    let h = hwnd.0 as isize;
    if let Err(e) = std::thread::Builder::new().name("lumen-island-frames".into()).spawn(move || {
        PACER.run(
            || unsafe {
                let _ = windows::Win32::Graphics::Dwm::DwmFlush();
            },
            || true,
            || unsafe { PostMessageW(HWND(h as *mut _), WM_FRAME, WPARAM(0), LPARAM(0)).is_ok() },
        )
    }) {
        crate::warn!("island: could not start the frame pacer ({e}); animations run on the timer");
    }
    Ok(hwnd)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCCALCSIZE if wp.0 != 0 => return LRESULT(0),
        WM_NCHITTEST => return LRESULT(HTCLIENT as isize),
        WM_GETMINMAXINFO | WM_SIZE | WM_MOVE | WM_WINDOWPOSCHANGING | WM_WINDOWPOSCHANGED => return DefWindowProcW(hwnd, msg, wp, lp),
        // Re-arm the pacer here, not in the handler: a frame that arrives while the app is borrowed (re-entrant
        // message) is dropped by island_message, and a flag left set would stall the pacer until restart.
        WM_FRAME => PACER.frame_done(),
        _ => {}
    }
    if let Some(r) = crate::app::island_message(msg, wp, lp) {
        return r;
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

/// Runs the Open dialog (called on the picker thread, COM already initialised).
/// Launch filters to apps/shortcuts and keeps .lnk files as-is; Shelf takes anything.
unsafe fn pick_dialog(shelf: bool, owner: HWND) -> Vec<String> {
    use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, FOS_ALLOWMULTISELECT, FOS_FORCEFILESYSTEM, FOS_NODEREFERENCELINKS, SIGDN_FILESYSPATH};
    let mut paths = Vec::new();
    let Ok(d) = CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) else { return paths };
    let mut o = FOS_ALLOWMULTISELECT | FOS_FORCEFILESYSTEM;
    if !shelf {
        o |= FOS_NODEREFERENCELINKS;
        let f = [
            COMDLG_FILTERSPEC { pszName: w!("Apps and shortcuts"), pszSpec: w!("*.exe;*.lnk;*.url;*.bat;*.cmd") },
            COMDLG_FILTERSPEC { pszName: w!("All files"), pszSpec: w!("*.*") },
        ];
        let _ = d.SetFileTypes(&f);
        let _ = d.SetTitle(w!("Add to Launch"));
    } else {
        let _ = d.SetTitle(w!("Add to Shelf"));
    }
    let _ = d.SetOptions(o);
    if d.Show(owner).is_err() {
        return paths; // cancelled
    }
    let Ok(items) = d.GetResults() else { return paths };
    for i in 0..items.GetCount().unwrap_or(0) {
        if let Ok(p) = items.GetItemAt(i).and_then(|it| it.GetDisplayName(SIGDN_FILESYSPATH)) {
            if let Ok(s) = p.to_string() {
                paths.push(s);
            }
            CoTaskMemFree(Some(p.0 as _));
        }
    }
    paths
}

/// Mean luminance of the BGRA capture (`d` screen px per capture px) over the window rect at `org` (monitor px).
fn backdrop_lum(px: &[u8], sw: i32, sh: i32, d: f32, org: (i32, i32), size: (i32, i32)) -> f32 {
    let x0 = ((org.0 as f32 / d) as i32).clamp(0, sw - 1);
    let y0 = ((org.1 as f32 / d) as i32).clamp(0, sh - 1);
    let x1 = (((org.0 + size.0) as f32 / d).ceil() as i32).clamp(x0 + 1, sw);
    let y1 = (((org.1 + size.1) as f32 / d).ceil() as i32).clamp(y0 + 1, sh);
    let (mut sum, mut n) = (0.0f32, 0u32);
    for y in y0..y1 {
        for x in x0..x1 {
            let i = ((y * sw + x) * 4) as usize;
            sum += 0.114 * px[i] as f32 + 0.587 * px[i + 1] as f32 + 0.299 * px[i + 2] as f32;
            n += 1;
        }
    }
    sum / n.max(1) as f32 / 255.0
}

#[cfg(test)]
mod text_cache_tests {
    use super::*;

    unsafe fn setup() -> (TextCache, IDWriteTextFormat) {
        let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap();
        let fmt = mk(&dw, w!("Segoe UI"), 14.0, 400, DWRITE_TEXT_ALIGNMENT_LEADING).unwrap();
        (TextCache::new(dw), fmt)
    }

    #[test]
    fn icon_glow_keeps_the_slider_hue() {
        let (r, g, b) = glow_rgb((0.22, 1.0, 0.08), INK_DARK);
        assert!(g > r && g > b && g < 1.0, "darker green on neon green");
        let (r, g, b) = glow_rgb((0.36, 0.12, 0.77), INK_LIGHT);
        assert!(b > r && r > g && g > 0.12, "lighter purple on purple");
    }

    #[test]
    fn same_text_and_box_reuses_the_layout() {
        unsafe {
            let (c, f) = setup();
            let a = c.layout("CPU", &f, 80.0, 20.0).unwrap();
            let b = c.layout("CPU", &f, 80.0, 20.0).unwrap();
            assert_eq!(windows::core::Interface::as_raw(&a), windows::core::Interface::as_raw(&b));
            assert_eq!(c.map.borrow().len(), 1);
        }
    }

    #[test]
    fn different_text_or_box_gets_its_own_layout() {
        unsafe {
            let (c, f) = setup();
            c.layout("CPU", &f, 80.0, 20.0).unwrap();
            c.layout("GPU", &f, 80.0, 20.0).unwrap();
            c.layout("CPU", &f, 90.0, 20.0).unwrap();
            assert_eq!(c.map.borrow().len(), 3);
        }
    }

    #[test]
    fn cache_is_bounded_and_clearable() {
        unsafe {
            let (c, f) = setup();
            for i in 0..TextCache::MAX + 5 {
                c.layout(&i.to_string(), &f, 50.0, 20.0).unwrap();
            }
            assert!(c.map.borrow().len() <= TextCache::MAX);
            c.clear();
            assert!(c.map.borrow().is_empty());
        }
    }
}

#[cfg(test)]
mod mic_tests {
    use super::*;

    #[test]
    fn mic_column_sits_between_master_and_apps() {
        let step = COL_W + COL_GAP;
        assert_eq!(mix_col_x(0, true), mix_col_x(0, false));
        assert_eq!(mix_col_x(MIC, true), PAD + step);
        // Apps move over by exactly one column, and none overlaps the mic.
        for n in 1..5 {
            assert_eq!(mix_col_x(n, true), mix_col_x(n, false) + step);
        }
        assert!(mix_col_x(1, true) >= mix_col_x(MIC, true) + COL_W);
    }

    #[test]
    fn mic_id_is_not_a_brightness_id() {
        assert!(!(MIC > usize::MAX - 64));
    }
}

#[cfg(test)]
mod dev_tests {
    use super::*;

    #[test]
    fn dropdowns_share_the_row_without_overlap() {
        for bw in [SIDE_BOX.0, TOP_MIN_W, 900.0] {
            let (out, inp) = (dev_pill(bw, true, false), dev_pill(bw, true, true));
            assert_eq!(out.0, PAD);
            assert!(out.0 + out.1 < inp.0);
            assert!((inp.0 + inp.1 - (bw - PAD)).abs() < 0.01);
            assert_eq!(dev_pill(bw, false, false), (PAD, bw - 2.0 * PAD)); // no microphone: full width
        }
        assert!(CHIP_Y + CHIP_H < SND_Y);
    }

    #[test]
    fn list_stays_inside_the_panel() {
        for (bw, bh) in [SIDE_BOX, (TOP_MIN_W, TOP_BOX.1 + DEV_ROW), (900.0, TOP_BOX.1 + DEV_ROW)] {
            for (both, input) in [(true, false), (true, true), (false, false)] {
                for n in [1, 3, 40] {
                    let (x, y, w, h, rows) = dev_list(bw, bh, both, input, n);
                    assert!(x >= PAD - 0.01 && x + w <= bw - PAD + 0.01, "{bw} {input} {n}");
                    assert!(y >= CHIP_Y + CHIP_H && y + h <= bh);
                    assert!(rows >= 1 && rows <= n);
                }
            }
        }
        assert_eq!(dev_list(TOP_MIN_W, TOP_BOX.1 + DEV_ROW, true, false, 3).4, 3);
    }

    #[test]
    fn five_clip_cards_fill_the_top_dock() {
        let g = ClipGrid::new(CLIP_BOX.0, CLIP_BOX.1, true, 5);
        assert_eq!((g.per, g.lines), (1, 5));
        let (x, y) = g.pos(4, 0.0);
        assert!((x + g.w - (CLIP_BOX.0 - PAD)).abs() < 0.01, "the fifth card ends at the right margin");
        assert!(y + g.h < CLIP_BOX.1);
        assert_eq!((g.max_scroll(0), g.max_scroll(5), g.max_scroll(8)), (0, 0, 3));
    }

    #[test]
    fn side_dock_clip_cards_scroll_by_row() {
        let g = ClipGrid::new(SIDE_BOX.0, SIDE_BOX.1, false, 5);
        assert_eq!((g.per, g.lines), (2, 3));
        let (x, y) = g.pos(5, 0.0);
        assert!((x + g.w - (SIDE_BOX.0 - PAD)).abs() < 0.01 && y + g.h < SIDE_BOX.1);
        assert_eq!((g.max_scroll(6), g.max_scroll(7), g.max_scroll(9)), (0, 1, 2));
    }

    #[test]
    fn clip_card_count_follows_the_setting() {
        for n in 2..=8 {
            let top = ClipGrid::new(CLIP_BOX.0, CLIP_BOX.1, true, n);
            assert_eq!((top.per, top.lines), (1, n));
            assert!((top.pos(n - 1, 0.0).0 + top.w - (CLIP_BOX.0 - PAD)).abs() < 0.01);
            let side = ClipGrid::new(SIDE_BOX.0, SIDE_BOX.1, false, n);
            assert_eq!((side.per, side.lines), (2, n.div_ceil(2)));
            assert!(side.pos(n - 1, 0.0).1 + side.h < SIDE_BOX.1);
            // Room for the pin and delete buttons, and for a preview over the footer.
            for g in [top, side] {
                assert!(g.buttons(0.0, 0.0)[0].0 > 0.0 && g.h > 2.0 * CLIP_FOOT, "{n} cards");
            }
        }
    }

    #[test]
    fn clip_cards_hit_where_they_are_drawn() {
        for (bw, bh, across) in [(CLIP_BOX.0, CLIP_BOX.1, true), (SIDE_BOX.0, SIDE_BOX.1, false)] {
            let g = ClipGrid::new(bw, bh, across, 5);
            for scroll in [0, 2] {
                for i in scroll * g.per..(scroll + g.lines) * g.per {
                    let (x, y) = g.pos(i, scroll as f32);
                    assert_eq!(g.at(x + 1.0, y + 1.0, scroll as f32), Some(i));
                    for (bx, by) in g.buttons(x, y) {
                        assert_eq!(g.at(bx + CLIP_BTN, by + CLIP_BTN, scroll as f32), Some(i));
                    }
                }
            }
            assert_eq!(g.at(PAD + g.w + CLIP_GAP / 2.0, LIST_Y + 1.0, 0.0), None, "gap");
            assert_eq!(g.at(PAD - 1.0, LIST_Y + 1.0, 1.0), None, "left of the grid");
            // Between two lines: the first and the last visible card are both cut in half.
            let last = g.lines * g.per;
            let (x, y) = g.pos(last, 0.5);
            assert_eq!(g.at(x + 1.0, y + 1.0, 0.5), Some(last));
            assert_eq!(g.at(PAD + 1.0, LIST_Y + 1.0, 0.5), Some(0));
            let (x, y) = (x + g.w - 1.0, y + g.h - 1.0);
            assert_eq!(g.at(x, y, 0.5), None, "outside the visible part");
        }
    }

    #[test]
    fn clip_scroll_glides_the_same_at_any_frame_rate() {
        let run = |fps: usize| {
            let (mut p, mut v) = (0.0, 0.0);
            for _ in 0..fps / 5 {
                let was = p;
                (p, v) = glide(p, v, 2.0, 1.0 / fps as f32);
                assert!(p > was && p < 2.0, "moves on, no overshoot");
            }
            p
        };
        assert!((run(60) - run(240)).abs() < 0.001 && run(60) > 1.7);
        // A long pause lands on the target.
        assert!((glide(0.0, 0.0, 2.0, 5.0).0 - 2.0).abs() < 0.001);
    }

    #[test]
    fn picker_parts_are_hit_where_they_are_drawn() {
        let mid = |(x, y, w, h): (f32, f32, f32, f32)| (x + w / 2.0, y + h / 2.0);
        for (part, r) in [(TintPart::Field, TINT_FIELD), (TintPart::Hue, TINT_HUE), (TintPart::Reset, TINT_RESET)] {
            let (x, y) = mid(r);
            assert_eq!(tint_part(x, y), part);
            assert!(r.0 + r.2 <= TINT_BOX.0 && r.1 + r.3 <= TINT_BOX.1);
        }
        assert_eq!(tint_part(20.0, TINT_BOX.1 - 4.0), TintPart::Pad);
    }

    #[test]
    fn picker_reaches_every_colour() {
        let (fx, fy, fw, fh) = TINT_FIELD;
        let (hx, _, hw, _) = TINT_HUE;
        // Handle position -> the same colour again, at the corners and in between.
        for want in [(108.0, 0.92, 1.0), (0.0, 0.0, 1.0), (300.0, 1.0, 0.0), (210.0, 0.4, 0.6)] {
            let got = tint_pick(TintPart::Hue, hx + hw * want.0 / 360.0, 0.0, (0.0, 1.0, 1.0));
            let got = tint_pick(TintPart::Field, fx + fw * want.1, fy + fh * (1.0 - want.2), got);
            assert!((got.0 - want.0).abs() < 0.1 && (got.1 - want.1).abs() < 0.001 && (got.2 - want.2).abs() < 0.001, "{got:?}");
        }
        // Dragging past the edges stays in range.
        assert_eq!(tint_pick(TintPart::Field, -50.0, 900.0, (10.0, 0.5, 0.5)), (10.0, 0.0, 0.0));
        assert_eq!(tint_pick(TintPart::Hue, 900.0, 0.0, (10.0, 0.5, 0.5)), (360.0, 0.5, 0.5));
        // A hue picked on a plain white slider shows at once.
        assert_eq!(tint_pick(TintPart::Hue, hx, 0.0, (0.0, 0.0, 1.0)), (0.0, 1.0, 1.0));
    }

    #[test]
    fn glyphs_stay_readable_on_any_colour() {
        for bg in [(0.05, 0.05, 0.07), (0.98, 0.98, 0.99)] {
            for a in [FILL_A, FILL_MUTED_A] {
                for i in 0..360 * 36 {
                    let (h, s, v) = ((i / 36) as f32, (i % 6) as f32 / 5.0, (i / 6 % 6) as f32 / 5.0);
                    let fill = <(f32, f32, f32)>::from(crate::theme::hsv(h, s, v));
                    let on = |f: f32, u: f32| f * a + u * (1.0 - a);
                    let seen = (on(fill.0, bg.0), on(fill.1, bg.1), on(fill.2, bg.2));
                    let got = contrast(seen, ink_for(fill, bg, a));
                    assert!(got >= 4.3, "{fill:?} at {a}: {got}");
                }
            }
        }
        assert_eq!(ink_for(parse_rgb("#39ff14"), (0.05, 0.05, 0.07), FILL_A), INK_DARK);
        assert_eq!(ink_for(parse_rgb("#5b1fc4"), (0.05, 0.05, 0.07), FILL_A), INK_LIGHT);
    }

    #[test]
    fn muted_dot_is_darker() {
        let on = parse_rgb("#6fd39a");
        let off = dot_rgb(on, true);
        assert_eq!(dot_rgb(on, false), on);
        assert!(off.0 < on.0 * 0.5 && off.1 < on.1 * 0.5 && off.2 < on.2 * 0.5);
    }

    #[test]
    fn previews_fill_unless_too_much_is_cut() {
        assert_eq!(preview_scale(1920.0, 1080.0, 184.0, 126.0), 126.0 / 1080.0); // screenshot: fills
        assert_eq!(preview_scale(400.0, 2000.0, 184.0, 126.0), 126.0 / 2000.0); // tall page: whole
    }

    #[test]
    fn card_text_keeps_lines_and_drops_blanks() {
        let mut e = clip::Entry { t: 0, files: false, s: "  one\r\n\r\n\ttwo\tx  ".into(), size: 0, pin: false, img: false };
        assert_eq!(card_text(&e), "one\ntwo x");
        assert_eq!(card_kind(&e), "Text");
        e = clip::Entry { files: true, size: 2048, s: "C:\\a".into(), ..e };
        assert_eq!(card_kind(&e), "File \u{00B7} 2 KB");
    }

    #[test]
    fn list_fill_keeps_the_text_readable() {
        let (white, black) = ((1.0, 1.0, 1.0), (0.05, 0.05, 0.05));
        assert_eq!(list_rgb((0.1, 0.1, 0.2), white), (0.1, 0.1, 0.2));
        assert!(list_rgb(white, white).0 < 0.2); // the "clear" tint is white under white text
        assert!(list_rgb(black, black).0 > 0.9);
    }
}

#[cfg(test)]
mod profile_tests {
    use super::*;

    fn items() -> Items {
        Items { launch: Vec::new(), profiles: vec![Profile { name: "Main".into(), apps: Vec::new() }], sel: 0, mix_pins: Vec::new(), mix_colors: Default::default(), notes: Vec::new(), sys_hide: Vec::new() }
    }

    #[test]
    fn sys_items_toggle_and_roundtrip() {
        let mut it = items();
        assert!(it.sys_shown("gpu"));
        it.toggle_sys("gpu");
        assert!(!it.sys_shown("gpu") && it.sys_shown("cpu"));
        let back: Items = toml::from_str(&toml::to_string(&it).unwrap()).unwrap();
        assert!(!back.sys_shown("gpu"));
        it.toggle_sys("gpu");
        assert!(it.sys_shown("gpu"));
    }

    #[test]
    fn old_items_file_shows_every_readout() {
        let it: Items = toml::from_str("notes = []").unwrap();
        assert!(SYS_ITEMS.iter().all(|(k, _)| it.sys_shown(k)));
    }

    #[test]
    fn sys_chips_fit_and_do_not_overlap() {
        let cw = SYS_BOX.0 - 2.0 * PAD;
        let lay = sys_chip_layout(cw);
        assert_eq!(lay.len(), SYS_ITEMS.len());
        assert!(lay.iter().all(|c| c.1 == 0), "one line on the top edge");
        for cw in [cw, SIDE_BOX.0 - 2.0 * PAD] {
            let lay = sys_chip_layout(cw);
            assert!(lay.windows(2).all(|p| p[1].1 > p[0].1 || p[0].0 + p[0].2 <= p[1].0));
            assert!(lay.iter().all(|c| c.0 >= 0.0 && c.0 + c.2 <= cw + 0.01));
        }
    }

    #[test]
    fn slider_colours_survive_a_restart() {
        let mut it = Items::default();
        it.set_tint("spotify", Some("#6fd39a"));
        it.set_tint("@master", Some("#f2b233"));
        it.set_tint("@master", None);
        let back: Items = toml::from_str(&toml::to_string(&it).unwrap()).unwrap();
        assert_eq!(back.mix_colors.get("spotify").map(String::as_str), Some("#6fd39a"));
        assert_eq!(back.mix_colors.len(), 1);
        // Files from before the setting have no colours.
        assert!(toml::from_str::<Items>("mix_pins = []\n").unwrap().mix_colors.is_empty());
    }

    #[test]
    fn sys_cards_sit_side_by_side() {
        let six = sys_cards(6, 3, 26.0, 56.0, 548.0, 222.0);
        assert!(six[..3].iter().all(|c| c.1 == six[0].1) && six[3].1 > six[0].1 + six[0].3);
        assert!((six[2].0 + six[2].2 - 574.0).abs() < 0.01 && (six[5].1 + six[5].3 - 278.0).abs() < 0.01);
        // A short last row fills the width; none is fine.
        let five = sys_cards(5, 3, 0.0, 0.0, 300.0, 200.0);
        assert!((five[4].0 + five[4].2 - 300.0).abs() < 0.01 && five[4].2 > five[0].2);
        assert!(sys_cards(0, 3, 0.0, 0.0, 300.0, 200.0).is_empty());
    }

    #[test]
    fn up_to_four_sys_cards_share_one_row() {
        for n in 1..=4 {
            let row = sys_cards(n, sys_cols(n, true), 26.0, 56.0, 548.0, 158.0);
            assert!(row.iter().all(|c| c.1 == 56.0 && c.3 == 158.0), "{n} cards");
        }
        let five = sys_cards(5, sys_cols(5, true), 26.0, 56.0, 548.0, 260.0);
        assert!(five[4].1 > five[0].1);
        // The side docks are too narrow for more than a pair.
        assert_eq!(sys_cols(4, false), 2);
    }

    #[test]
    fn screenshots_are_not_apps() {
        assert!(is_app(r"C:\Apps\Discord.EXE") && is_app(r"C:\Desk\Brave.lnk"));
        assert!(!is_app(r"C:\Pics\Screenshot 1.png") && !is_app(r"C:\Apps") && !is_app(""));
    }

    #[test]
    fn sys_graph_stays_inside_the_card() {
        let (w, h, gh, r) = (174.0, 105.0, 57.0, 15.0);
        for vals in [vec![0.0; 32], vec![1.0; 32], vec![0.4], vec![2.0, -1.0, 0.5]] {
            let g = sys_graph(&vals, w, h, gh, r);
            assert!(g.iter().all(|p| p.0 >= 0.0 && p.0 <= w && p.1 >= h - gh && p.1 <= p.2 && p.2 <= h), "{vals:?}");
            assert!((g[0].2 - (h - r)).abs() < 0.01 && g.last().unwrap().0 == w);
        }
        assert!(sys_graph(&[], w, h, gh, r).is_empty());
    }

    fn paths(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn add_dedupes_ignoring_case_and_blanks() {
        let mut it = items();
        it.add(paths(&[r"C:\a.exe", r"c:\A.EXE", "  ", r"C:\b.exe"]));
        assert_eq!(it.apps(), paths(&[r"C:\a.exe", r"C:\b.exe"]));
    }

    #[test]
    fn add_caps_a_profile() {
        let mut it = items();
        it.add((0..PROFILE_CAP + 5).map(|i| format!("app{i}.exe")).collect());
        assert_eq!(it.apps().len(), PROFILE_CAP);
        assert_eq!(it.apps()[0], "app0.exe");
    }

    #[test]
    fn profiles_keep_their_own_apps() {
        let mut it = items();
        it.add(paths(&["a.exe"]));
        it.new_profile();
        assert_eq!(it.sel, 1);
        assert!(it.apps().is_empty());
        it.add(paths(&["b.exe"]));
        it.sel = 0;
        assert_eq!(it.apps(), paths(&["a.exe"]));
    }

    #[test]
    fn remove_app_ignores_out_of_range() {
        let mut it = items();
        it.add(paths(&["a.exe", "b.exe"]));
        it.remove_app(9);
        it.remove_app(0);
        assert_eq!(it.apps(), paths(&["b.exe"]));
    }

    #[test]
    fn plan_skips_blank_entries() {
        let mut it = items();
        it.profiles[0].apps = paths(&["a.exe", "", "  ", "b.exe"]);
        assert_eq!(it.plan(), paths(&["a.exe", "b.exe"]));
    }

    #[test]
    fn delete_keeps_one_profile_and_a_valid_selection() {
        let mut it = items();
        it.delete_profile(0);
        assert_eq!(it.profiles.len(), 1);
        it.new_profile();
        it.new_profile();
        assert_eq!(it.sel, 2);
        it.delete_profile(2);
        assert_eq!(it.sel, 1);
        it.delete_profile(0);
        assert_eq!((it.profiles.len(), it.sel), (1, 0));
    }

    #[test]
    fn blank_rename_gets_a_default_name() {
        let mut it = items();
        it.new_profile();
        it.finish_rename();
        assert_eq!(it.profiles[1].name, "Profile 2");
    }

    #[test]
    fn legacy_flat_list_moves_into_first_profile() {
        let mut it: Items = toml::from_str("launch = [\"a.exe\", \"b.exe\"]\nmix_pins = []\nnotes = []\n").unwrap();
        it.migrate();
        assert!(it.launch.is_empty());
        assert_eq!(it.profiles.len(), 1);
        assert_eq!(it.apps(), paths(&["a.exe", "b.exe"]));
    }

    #[test]
    fn toml_round_trip_keeps_profiles_and_selection() {
        let mut it = items();
        it.add(paths(&["a.exe"]));
        it.new_profile();
        it.profiles[1].name = "Create".into();
        let back: Items = toml::from_str(&toml::to_string(&it).unwrap()).unwrap();
        assert_eq!(back.profiles, it.profiles);
        assert_eq!(back.sel, 1);
    }

    #[test]
    fn chip_width_is_clamped() {
        assert_eq!(prof_chip_w("", false), 56.0_f32.max(5.0 * 7.5 + 24.0));
        assert_eq!(prof_chip_w(&"x".repeat(40), false), 150.0);
    }
}

/// Edge poll of a resting island. Slow while the pointer is away from its edge, which is nearly
/// always, so that an idle island barely wakes the processor.
fn rest_ms(near: bool) -> u32 {
    if near {
        25
    } else {
        60
    }
}

#[cfg(test)]
mod rest_tests {
    use super::rest_ms;

    #[test]
    fn a_resting_island_looks_more_often_only_while_the_pointer_is_near() {
        assert!(rest_ms(true) < rest_ms(false));
        assert!(rest_ms(true) > 16, "16 ms or less starts the frame pacer");
        assert!(rest_ms(false) <= 66, "a pointer crossing to the edge must still be seen at once");
    }
}

#[cfg(test)]
mod peek_tests {
    use super::*;

    #[test]
    fn time_uses_a_twelve_hour_clock() {
        assert_eq!(peek_time(0, 5), "12:05 AM");
        assert_eq!(peek_time(9, 23), "09:23 AM");
        assert_eq!(peek_time(12, 0), "12:00 PM");
        assert_eq!(peek_time(23, 59), "11:59 PM");
    }

    #[test]
    fn date_names_weekday_and_month() {
        assert_eq!(peek_date(3, 30, 12), "Wed, Dec 30");
        assert_eq!(peek_date(0, 1, 1), "Sun, Jan 1");
    }

    #[test]
    fn only_the_orb_keeps_the_round_size() {
        assert_eq!(peek_dims("orb"), (PEEK_EXT, PEEK_HH));
        assert_eq!(peek_dims("clock"), (PILL_EXT * PILL_SCALE, PILL_HH * PILL_SCALE));
    }
}
