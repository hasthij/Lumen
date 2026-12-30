//! Lumen's taskbar helper. Windows loads this DLL into Explorer when Lumen calls
//! `InitializeXamlDiagnosticsEx` (the API Visual Studio's Live Visual Tree uses).
//!
//! It watches Explorer's XAML tree for the taskbar's background rectangles
//! (`Taskbar.TaskbarFrame` › … › `Rectangle#BackgroundFill` / `#BackgroundStroke`) and
//! sets their fill. Lumen controls it through a message-only window:
//! `WM_APP+1` with wParam = ARGB colour applies it; `WM_APP+2` restores Windows' own look.
//!
//! Loaded into the Start menu's, Search's, Quick Settings' or the notification center's
//! process, it does the same for their backgrounds; there the low byte of lParam picks
//! 0 = solid fill, 1 = blur, 2 = acrylic, and the next byte is the acrylic's frost in percent.
//!
//! Getting in: Lumen sets a temporary window hook on the taskbar's thread, which makes
//! Windows load this DLL into Explorer. `DllMain` then starts a thread that calls
//! `InitializeXamlDiagnosticsEx` from inside Explorer (the same approach TranslucentTB
//! uses), which pins the DLL and creates the TAP object below. Lumen then removes the hook.
//!
//! Everything here runs inside Explorer, so every entry point catches panics and fails
//! quietly instead of crashing the shell.

#![allow(non_snake_case)]

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, OnceLock};

use windows::core::{implement, interface, w, Interface, BSTR, GUID, HRESULT, IUnknown, IUnknown_Vtbl, PCWSTR};
use windows::Win32::Foundation::{BOOL, CLASS_E_CLASSNOTAVAILABLE, E_FAIL, E_POINTER, HWND, LPARAM, LRESULT, S_FALSE, S_OK, WPARAM};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{IObjectWithSite, IObjectWithSite_Impl};
use windows::Win32::UI::WindowsAndMessaging::*;

/// Must match `TAP_CLSID` in Lumen.
pub const CLSID_TAP: GUID = GUID::from_u128(0x5a8d2e3c_7b41_4f0e_9c6a_1d2b3e4f5a6b);

const WM_LUMEN_APPLY: u32 = WM_APP + 1;
const WM_LUMEN_RESTORE: u32 = WM_APP + 2;
/// The tray overflow flyout's look, apart from the taskbar's: wParam ARGB, lParam kind, or -1 for Windows' own.
const WM_LUMEN_FLYOUT: u32 = WM_APP + 3;

const SOLID: u64 = 0;
const BLUR: u64 = 1;
const ACRYLIC: u64 = 2;

fn desired(argb: u64, kind: u64, frost: u64) -> u64 {
    (frost.min(100) << 35) | (kind << 33) | (1 << 32) | (argb & 0xFFFF_FFFF)
}

fn kind_of(desired: u64) -> u64 {
    (desired >> 33) & 0b11
}

fn frost_of(desired: u64) -> u64 {
    desired >> 35
}

// ---- XAML diagnostics interfaces (from xamlOM.h; not in the windows crate) -------------

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SourceInfo {
    file_name: *const u16,
    line: u32,
    column: u32,
    char_position: u32,
    hash: *const u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ParentChildRelation {
    parent: u64,
    child: u64,
    child_index: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VisualElement {
    handle: u64,
    src: SourceInfo,
    type_name: *const u16,
    name: *const u16,
    num_children: u32,
}

#[interface("AA7A8931-80E4-4FEC-8F3B-553F87B4966E")]
unsafe trait IVisualTreeServiceCallback: IUnknown {
    fn OnVisualTreeChange(&self, relation: ParentChildRelation, element: VisualElement, mutation: i32) -> HRESULT;
}

#[interface("BAD9EB88-AE77-4397-B948-5FA2DB0A19EA")]
unsafe trait IVisualTreeServiceCallback2: IVisualTreeServiceCallback {
    fn OnElementStateChanged(&self, element: u64, state: i32, context: *const u16) -> HRESULT;
}

#[interface("A593B11A-D17F-48BB-8F66-83910731C8A5")]
unsafe trait IVisualTreeService: IUnknown {
    fn AdviseVisualTreeChange(&self, callback: *mut c_void) -> HRESULT;
    fn UnadviseVisualTreeChange(&self, callback: *mut c_void) -> HRESULT;
    fn GetEnums(&self, count: *mut u32, enums: *mut *mut c_void) -> HRESULT;
    fn CreateInstance(&self, type_name: *const u16, value: *const u16, handle: *mut u64) -> HRESULT;
    fn GetPropertyValuesChain(&self, handle: u64, sc: *mut u32, s: *mut *mut c_void, pc: *mut u32, p: *mut *mut c_void) -> HRESULT;
    fn SetProperty(&self, handle: u64, value: u64, index: u32) -> HRESULT;
    fn ClearProperty(&self, handle: u64, index: u32) -> HRESULT;
}

#[interface("130F5136-EC43-4F61-89C7-9801A36D2E95")]
unsafe trait IVisualTreeService2: IVisualTreeService {
    fn GetPropertyIndex(&self, object: u64, name: *const u16, index: *mut u32) -> HRESULT;
}

#[interface("18C9E2B6-3F43-4116-9F2B-FF935D7770D2")]
unsafe trait IXamlDiagnostics: IUnknown {
    fn GetDispatcher(&self, out: *mut *mut c_void) -> HRESULT;
    fn GetUiLayer(&self, out: *mut *mut c_void) -> HRESULT;
    fn GetApplication(&self, out: *mut *mut c_void) -> HRESULT;
    fn GetIInspectableFromHandle(&self, handle: u64, out: *mut *mut c_void) -> HRESULT;
    fn GetHandleFromIInspectable(&self, obj: *mut c_void, handle: *mut u64) -> HRESULT;
    fn HitTest(&self, rect: windows::Win32::Foundation::RECT, count: *mut u32, handles: *mut *mut u64) -> HRESULT;
    fn RegisterInstance(&self, obj: *mut c_void, handle: *mut u64) -> HRESULT;
    fn GetInitializationData(&self, data: *mut *const u16) -> HRESULT;
}

// ---- Windows.UI.Xaml interfaces (the windows crate has no XAML namespaces) --------------

/// ABI::Windows::UI::Color: four bytes, alpha first.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct UiColor {
    a: u8,
    r: u8,
    g: u8,
    b: u8,
}

/// Windows.UI.Xaml.Shapes.IShape (only Fill is used; the vtable order matches the SDK header).
#[interface("786f2b75-9aa0-454d-ae06-a2466e37c832")]
unsafe trait IShape: IUnknown {
    fn GetIids(&self, count: *mut u32, iids: *mut *mut GUID) -> HRESULT;
    fn GetRuntimeClassName(&self, name: *mut *mut c_void) -> HRESULT;
    fn GetTrustLevel(&self, level: *mut i32) -> HRESULT;
    fn get_Fill(&self, value: *mut *mut c_void) -> HRESULT;
    fn put_Fill(&self, value: *mut c_void) -> HRESULT;
}

/// Windows.UI.Xaml.Media.IBrush (identity only).
#[interface("8806a321-1e06-422c-a1cc-01696559e021")]
unsafe trait IBrush: IUnknown {
    fn GetIids(&self, count: *mut u32, iids: *mut *mut GUID) -> HRESULT;
    fn GetRuntimeClassName(&self, name: *mut *mut c_void) -> HRESULT;
    fn GetTrustLevel(&self, level: *mut i32) -> HRESULT;
}

/// Windows.UI.Xaml.Media.ISolidColorBrushFactory.
#[interface("d935ce0c-86f5-4da6-8a27-b1619ef7f92b")]
unsafe trait ISolidColorBrushFactory: IUnknown {
    fn GetIids(&self, count: *mut u32, iids: *mut *mut GUID) -> HRESULT;
    fn GetRuntimeClassName(&self, name: *mut *mut c_void) -> HRESULT;
    fn GetTrustLevel(&self, level: *mut i32) -> HRESULT;
    fn CreateInstanceWithColor(&self, color: UiColor, value: *mut *mut c_void) -> HRESULT;
}

/// Windows.UI.Xaml.Controls.IBorder, up to Background.
#[interface("797c4539-45bd-4633-a044-bfb02ef5170f")]
unsafe trait IBorder: IUnknown {
    fn GetIids(&self, count: *mut u32, iids: *mut *mut GUID) -> HRESULT;
    fn GetRuntimeClassName(&self, name: *mut *mut c_void) -> HRESULT;
    fn GetTrustLevel(&self, level: *mut i32) -> HRESULT;
    fn get_BorderBrush(&self, value: *mut *mut c_void) -> HRESULT;
    fn put_BorderBrush(&self, value: *mut c_void) -> HRESULT;
    fn get_BorderThickness(&self, value: *mut c_void) -> HRESULT;
    /// Never called: it only holds its place in the table.
    fn put_BorderThickness(&self, value: *const c_void) -> HRESULT;
    fn get_Background(&self, value: *mut *mut c_void) -> HRESULT;
    fn put_Background(&self, value: *mut c_void) -> HRESULT;
}

/// Windows.UI.Xaml.Controls.IPanel, up to Background.
#[interface("a50a4bbd-8361-469c-90da-e9a40c7474df")]
unsafe trait IPanel: IUnknown {
    fn GetIids(&self, count: *mut u32, iids: *mut *mut GUID) -> HRESULT;
    fn GetRuntimeClassName(&self, name: *mut *mut c_void) -> HRESULT;
    fn GetTrustLevel(&self, level: *mut i32) -> HRESULT;
    fn get_Children(&self, value: *mut *mut c_void) -> HRESULT;
    fn get_Background(&self, value: *mut *mut c_void) -> HRESULT;
    fn put_Background(&self, value: *mut c_void) -> HRESULT;
}

/// Windows.UI.Xaml.Markup.IXamlReaderStatics, for building an AcrylicBrush.
#[interface("9891c6bd-534f-4955-b85a-8a8dc0dca602")]
unsafe trait IXamlReaderStatics: IUnknown {
    fn GetIids(&self, count: *mut u32, iids: *mut *mut GUID) -> HRESULT;
    fn GetRuntimeClassName(&self, name: *mut *mut c_void) -> HRESULT;
    fn GetTrustLevel(&self, level: *mut i32) -> HRESULT;
    fn Load(&self, xaml: *mut c_void, value: *mut *mut c_void) -> HRESULT;
}

// ---- Which program this is ---------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Debug)]
enum Host {
    Taskbar,
    Start,
    Notifications,
    Search,
    QuickSettings,
}

impl Host {
    fn of(exe: &str) -> Option<Self> {
        let name = exe.rsplit(['\\', '/']).next().unwrap_or(exe).to_lowercase();
        match name.as_str() {
            "explorer.exe" => Some(Self::Taskbar),
            "startmenuexperiencehost.exe" => Some(Self::Start),
            "shellexperiencehost.exe" => Some(Self::Notifications),
            "searchhost.exe" => Some(Self::Search),
            "shellhost.exe" => Some(Self::QuickSettings),
            _ => None,
        }
    }

    fn class(self) -> PCWSTR {
        match self {
            Self::Taskbar => w!("LumenTapWnd7"),
            Self::Start => w!("LumenTapStart5"),
            Self::Notifications => w!("LumenTapShell5"),
            Self::Search => w!("LumenTapSearch5"),
            Self::QuickSettings => w!("LumenTapQuick5"),
        }
    }

    /// Which background of this host an element is, going by its type and name.
    fn part(self, ty: &str, name: &str) -> Option<Part> {
        match self {
            Self::Taskbar if ty.ends_with("Rectangle") => match name {
                "BackgroundFill" => Some(Part::Fill),
                "BackgroundStroke" => Some(Part::Stroke),
                _ => None,
            },
            Self::Start if ty.ends_with("Border") => matches!(name, "AcrylicBorder" | "AcrylicOverlay").then_some(Part::Border),
            Self::Notifications if ty.ends_with("Grid") => matches!(name, "NotificationCenterGrid" | "CalendarCenterGrid").then_some(Part::Panel),
            Self::Search if ty.ends_with("Border") => matches!(name, "TaskbarSearchBackground" | "AcrylicBorder").then_some(Part::Border),
            Self::QuickSettings if ty.ends_with("Grid") => matches!(name, "ControlCenterRegion" | "MediaTransportControlsRegion").then_some(Part::Panel),
            _ => None,
        }
    }
}

/// A background Lumen paints, by the property that holds its brush.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Part {
    /// A shape's fill.
    Fill,
    /// The taskbar's top line, hidden while Lumen styles the taskbar.
    Stroke,
    Border,
    Panel,
    /// The back of the tray overflow flyout, a border with a look of its own.
    Flyout,
}

const FLYOUT_ROOT: &str = "OverflowRootGrid";

/// Is this the background of the tray overflow flyout? Explorer draws it as the border
/// right under the grid of that name.
fn is_flyout_back(ty: &str, under_flyout_root: bool) -> bool {
    under_flyout_root && ty.ends_with("Border")
}

static HOST: OnceLock<Host> = OnceLock::new();

fn host() -> Host {
    *HOST.get_or_init(|| std::env::current_exe().ok().and_then(|p| Host::of(&p.to_string_lossy())).unwrap_or(Host::Taskbar))
}

// ---- State ------------------------------------------------------------------------

/// The XAML diagnostics service. Its methods may be called from any thread.
struct Service(IVisualTreeService2);
unsafe impl Send for Service {}
unsafe impl Sync for Service {}

/// The diagnostics object, used to turn a tree handle into the real XAML element.
struct Diag(IXamlDiagnostics);
unsafe impl Send for Diag {}
unsafe impl Sync for Diag {}

/// Brushes saved before Lumen changed them, so "restore" puts Windows' own look back.
struct Originals(HashMap<u64, Option<IBrush>>);
unsafe impl Send for Originals {}

static DIAG: OnceLock<Diag> = OnceLock::new();
static ORIGINALS: LazyLock<Mutex<Originals>> = LazyLock::new(|| Mutex::new(Originals(HashMap::new())));
static SERVICE: OnceLock<Service> = OnceLock::new();
/// Desired look: bit 32 set = Lumen's colour active, bits 33-34 = kind, low 32 bits = ARGB.
static DESIRED: AtomicU64 = AtomicU64::new(0);
/// The same encoding, for the tray overflow flyout.
static FLYOUT: AtomicU64 = AtomicU64::new(0);

fn wanted(part: Part) -> u64 {
    let look = if part == Part::Flyout { &FLYOUT } else { &DESIRED };
    look.load(Ordering::SeqCst)
}
static WINDOW: AtomicIsize = AtomicIsize::new(0);

#[derive(Default)]
struct Tree {
    parents: HashMap<u64, u64>,
    types: HashMap<u64, String>,
    /// The backgrounds Lumen paints.
    targets: HashMap<u64, Part>,
    flyout_roots: HashSet<u64>,
}

// XAML calls back on whichever thread Explorer uses and Lumen's commands arrive on the
// control thread, so the tree lives in a global, never in thread-local storage.
static TREE: LazyLock<Mutex<Tree>> = LazyLock::new(|| Mutex::new(Tree::default()));

/// Never hold this guard across a call into the XAML service: those calls can re-enter
/// `OnVisualTreeChange` on the same thread.
fn tree() -> MutexGuard<'static, Tree> {
    TREE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Appends a line to the taskbar-helper log in Lumen's folder (this runs inside Explorer).
fn log(msg: &str) {
    use std::io::Write;
    let dev = std::path::PathBuf::from(r"C:\Main\Lumen\lumen-logs");
    let dir = if cfg!(feature = "dev-logs") && dev.is_dir() {
        dev
    } else {
        let Some(base) = std::env::var_os("LOCALAPPDATA") else { return };
        std::path::Path::new(&base).join("Lumen")
    };
    let path = dir.join("taskbar-helper.log");
    if std::fs::metadata(&path).map(|m| m.len() > 256 * 1024).unwrap_or(false) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{msg}");
    }
}

fn wide(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe {
        let mut n = 0;
        while *p.add(n) != 0 && n < 4096 {
            n += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
    }
}

fn under_taskbar(tree: &Tree, mut h: u64) -> bool {
    for _ in 0..64 {
        match tree.parents.get(&h) {
            Some(&p) => {
                if tree.types.get(&p).is_some_and(|t| t == "Taskbar.TaskbarFrame") {
                    return true;
                }
                h = p;
            }
            None => return false,
        }
    }
    false
}

/// A new SolidColorBrush of `color`, as an IBrush.
unsafe fn solid_brush(color: UiColor) -> Option<IBrush> {
    use windows::core::HSTRING;
    use windows::Win32::System::WinRT::RoGetActivationFactory;
    let factory: ISolidColorBrushFactory = RoGetActivationFactory(&HSTRING::from("Windows.UI.Xaml.Media.SolidColorBrush")).ok()?;
    let mut raw: *mut c_void = std::ptr::null_mut();
    factory.CreateInstanceWithColor(color, &mut raw).ok().ok()?;
    if raw.is_null() {
        return None;
    }
    // The factory returns ISolidColorBrush; ask it for IBrush.
    windows::core::IUnknown::from_raw(raw).cast::<IBrush>().ok()
}

/// An AcrylicBrush over the panel's own backdrop, as XAML: these windows already have Windows'
/// blur behind them, and a HostBackdrop brush came out as its opaque fallback colour here.
/// Blur is the same brush with next to no tint.
fn acrylic_xaml(argb: u32, kind: u64, frost: u64) -> String {
    let rgb = argb & 0x00FF_FFFF;
    let opacity = f64::from(argb >> 24) / 255.0;
    // Blur keeps what is behind as it is; acrylic evens its brightness out by the frost.
    let luminosity = if kind == BLUR { 0.0 } else { frost as f64 / 100.0 };
    format!(
        "<AcrylicBrush xmlns=\"http://schemas.microsoft.com/winfx/2006/xaml/presentation\" BackgroundSource=\"Backdrop\" TintColor=\"#{rgb:06X}\" TintOpacity=\"{opacity:.2}\" TintLuminosityOpacity=\"{luminosity:.2}\" FallbackColor=\"#{rgb:06X}\"/>"
    )
}

unsafe fn acrylic_brush(argb: u32, kind: u64, frost: u64) -> Option<IBrush> {
    use windows::core::HSTRING;
    use windows::Win32::System::WinRT::RoGetActivationFactory;
    let reader: IXamlReaderStatics = RoGetActivationFactory(&HSTRING::from("Windows.UI.Xaml.Markup.XamlReader")).ok()?;
    let xaml = HSTRING::from(acrylic_xaml(argb, kind, frost));
    let mut raw: *mut c_void = std::ptr::null_mut();
    // An HSTRING is one pointer; Load borrows it for the length of the call.
    let text: *mut c_void = std::mem::transmute_copy(&xaml);
    reader.Load(text, &mut raw).ok().ok()?;
    if raw.is_null() {
        return None;
    }
    windows::core::IUnknown::from_raw(raw).cast::<IBrush>().ok()
}

/// The element's current brush.
unsafe fn brush_of(element: &windows::core::IInspectable, part: Part) -> Option<IBrush> {
    let mut cur: *mut c_void = std::ptr::null_mut();
    let got = match part {
        Part::Fill | Part::Stroke => element.cast::<IShape>().ok()?.get_Fill(&mut cur),
        Part::Border | Part::Flyout => element.cast::<IBorder>().ok()?.get_Background(&mut cur),
        Part::Panel => element.cast::<IPanel>().ok()?.get_Background(&mut cur),
    };
    if got.is_err() || cur.is_null() {
        return None;
    }
    windows::core::IUnknown::from_raw(cur).cast::<IBrush>().ok()
}

unsafe fn set_brush(element: &windows::core::IInspectable, part: Part, brush: Option<&IBrush>) -> bool {
    let ptr = brush.map_or(std::ptr::null_mut(), Interface::as_raw);
    let done = match part {
        Part::Fill | Part::Stroke => element.cast::<IShape>().map(|e| e.put_Fill(ptr)),
        Part::Border | Part::Flyout => element.cast::<IBorder>().map(|e| e.put_Background(ptr)),
        Part::Panel => element.cast::<IPanel>().map(|e| e.put_Background(ptr)),
    };
    done.is_ok_and(|hr| hr.is_ok())
}

/// The WinRT class of a brush, for the log.
fn brush_class(brush: Option<&IBrush>) -> String {
    let Some(brush) = brush else { return "none".into() };
    match brush.cast::<windows::core::IInspectable>().and_then(|i| i.GetRuntimeClassName()) {
        Ok(name) => name.to_string(),
        Err(e) => format!("unknown: {e}"),
    }
}

/// Sets (or restores) one background by changing the real XAML object, the way
/// TranslucentTB does. Must run on the XAML UI thread.
fn style(handle: u64, part: Part) -> bool {
    let Some(diag) = DIAG.get() else { return false };
    let desired = wanted(part);
    unsafe {
        let mut raw: *mut c_void = std::ptr::null_mut();
        if diag.0.GetIInspectableFromHandle(handle, &mut raw).is_err() || raw.is_null() {
            return false;
        }
        let element = windows::core::IInspectable::from_raw(raw);
        let mut originals = ORIGINALS.lock().unwrap_or_else(|e| e.into_inner());
        if desired >> 32 == 0 {
            // Restore what Windows had.
            let original = originals.0.remove(&handle);
            drop(originals);
            return original.is_none_or(|brush| set_brush(&element, part, brush.as_ref()));
        }
        originals.0.entry(handle).or_insert_with(|| {
            let original = brush_of(&element, part);
            // What Windows paints with here is the lead when Lumen's brush comes out solid.
            log(&format!("original brush on {handle}: {}", brush_class(original.as_ref())));
            original
        });
        drop(originals);
        let argb = if part == Part::Stroke { 0 } else { desired as u32 };
        let kind = kind_of(desired);
        let brush = if part == Part::Stroke || kind == SOLID {
            let color = UiColor { a: (argb >> 24) as u8, r: (argb >> 16) as u8, g: (argb >> 8) as u8, b: argb as u8 };
            solid_brush(color)
        } else {
            acrylic_brush(argb, kind, frost_of(desired))
        };
        let Some(brush) = brush else {
            log("could not create a brush");
            return false;
        };
        let done = set_brush(&element, part, Some(&brush));
        log(&format!("fill #{argb:08X} kind {kind} on {handle}: {done}"));
        done
    }
}

/// What a command answers with: how many elements the helper has seen in its high half,
/// how many backgrounds it painted in its low half.
fn report(seen: usize, painted: usize) -> isize {
    ((seen.min(0x7FFF) << 16) | painted.min(0xFFFF)) as isize
}

fn restyle_all() -> isize {
    let (seen, targets): (usize, Vec<(u64, Part)>) = {
        let t = tree();
        (t.types.len(), t.targets.iter().map(|(&h, &part)| (h, part)).collect())
    };
    let painted = targets.into_iter().filter(|&(h, part)| style(h, part)).count();
    report(seen, painted)
}

// ---- Control window ------------------------------------------------------------------

unsafe extern "system" fn control_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let r = catch_unwind(AssertUnwindSafe(|| match msg {
        WM_LUMEN_APPLY => {
            // Explorer's taskbar only ever takes a solid fill.
            let look = lp.0 as u64;
            let kind = if host() == Host::Taskbar { SOLID } else { (look & 0xFF).min(ACRYLIC) };
            DESIRED.store(desired(wp.0 as u64, kind, (look >> 8) & 0xFF), Ordering::SeqCst);
            Some(LRESULT(restyle_all()))
        }
        WM_LUMEN_RESTORE => {
            DESIRED.store(0, Ordering::SeqCst);
            Some(LRESULT(restyle_all()))
        }
        WM_LUMEN_FLYOUT => {
            let look = match u64::try_from(lp.0) {
                Ok(kind) => desired(wp.0 as u64, kind.min(ACRYLIC), 0),
                Err(_) => 0,
            };
            FLYOUT.store(look, Ordering::SeqCst);
            Some(LRESULT(restyle_all()))
        }
        _ => None,
    }));
    match r {
        Ok(Some(l)) => l,
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Explorer runs XAML on more than one thread, and the first one heard from need not be the
/// taskbar's. Only that one can touch the taskbar and the tray flyout.
fn may_hold_window(host: Host, thread: u32, taskbar_thread: u32) -> bool {
    host != Host::Taskbar || thread == taskbar_thread
}

fn taskbar_thread() -> u32 {
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowThreadProcessId};
    unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }.map_or(0, |tray| unsafe { GetWindowThreadProcessId(tray, None) })
}

/// Creates the control window on the *current* thread. It must be the XAML UI thread (the one
/// that receives tree callbacks and pumps messages), because XAML objects may only be touched
/// from there: Lumen's commands arrive as window messages and run on this same thread.
fn create_control_window() {
    if WINDOW.load(Ordering::SeqCst) != 0 {
        return;
    }
    if !may_hold_window(host(), unsafe { windows::Win32::System::Threading::GetCurrentThreadId() }, taskbar_thread()) {
        return;
    }
    unsafe {
        let Ok(instance) = GetModuleHandleW(PCWSTR::null()) else { return };
        let name = host().class();
        let class = WNDCLASSW { lpfnWndProc: Some(control_proc), hInstance: instance.into(), lpszClassName: name, ..Default::default() };
        RegisterClassW(&class);
        match CreateWindowExW(WINDOW_EX_STYLE(0), name, w!("Lumen taskbar"), WINDOW_STYLE(0), 0, 0, 0, 0, HWND_MESSAGE, None, instance, None) {
            Ok(h) => {
                WINDOW.store(h.0 as isize, Ordering::SeqCst);
                log(&format!("control window ready on thread {}", windows::Win32::System::Threading::GetCurrentThreadId()));
            }
            Err(e) => log(&format!("control window failed: {e}")),
        }
    }
}

// ---- COM objects ---------------------------------------------------------------------

#[implement(IVisualTreeServiceCallback2)]
struct Watcher;

impl IVisualTreeServiceCallback_Impl for Watcher_Impl {
    unsafe fn OnVisualTreeChange(&self, relation: ParentChildRelation, element: VisualElement, mutation: i32) -> HRESULT {
        let r = catch_unwind(AssertUnwindSafe(|| {
            let handle = element.handle;
            create_control_window();
            if mutation == 0 {
                let ty = wide(element.type_name);
                let name = wide(element.name);
                let part = host().part(&ty, &name);
                if host() == Host::Taskbar && name.contains("Overflow") {
                    log(&format!("element {ty}#{name}"));
                }
                // Windows renames these between builds: the log says what there is to paint.
                if matches!(host(), Host::Search | Host::QuickSettings) && ["Background", "Acrylic", "Region"].iter().any(|k| name.contains(k)) {
                    log(&format!("element {ty}#{name}"));
                }
                let target = {
                    let mut t = tree();
                    t.parents.insert(relation.child, relation.parent);
                    if name == FLYOUT_ROOT {
                        t.flyout_roots.insert(handle);
                    }
                    let flyout = host() == Host::Taskbar && is_flyout_back(&ty, t.flyout_roots.contains(&relation.parent));
                    t.types.insert(handle, ty);
                    let target = if flyout { Some(Part::Flyout) } else { part.filter(|_| host() != Host::Taskbar || under_taskbar(&t, handle)) };
                    if let Some(part) = target {
                        t.targets.insert(handle, part);
                    }
                    target
                };
                if let Some(part) = target {
                    log(&format!("found {name} ({handle}) on thread {}", windows::Win32::System::Threading::GetCurrentThreadId()));
                    if wanted(part) >> 32 != 0 {
                        style(handle, part);
                    }
                }
            } else {
                let mut t = tree();
                t.parents.remove(&handle);
                t.types.remove(&handle);
                t.targets.remove(&handle);
                t.flyout_roots.remove(&handle);
            }
        }));
        if r.is_ok() { S_OK } else { E_FAIL }
    }
}

impl IVisualTreeServiceCallback2_Impl for Watcher_Impl {
    unsafe fn OnElementStateChanged(&self, _element: u64, _state: i32, _context: *const u16) -> HRESULT {
        S_OK
    }
}

#[implement(IObjectWithSite)]
struct Tap;

impl IObjectWithSite_Impl for Tap_Impl {
    fn SetSite(&self, site: Option<&IUnknown>) -> windows::core::Result<()> {
        let r = catch_unwind(AssertUnwindSafe(|| unsafe {
            let Some(site) = site else { return };
            log("SetSite");
            // Lumen passes the starting colour as "ARGB hex" in the initialization data.
            if let Ok(diag) = site.cast::<IXamlDiagnostics>() {
                let mut data: *const u16 = std::ptr::null();
                if diag.GetInitializationData(&mut data).is_ok() {
                    let text = wide(data);
                    if let Ok(argb) = u32::from_str_radix(text.trim(), 16) {
                        DESIRED.store(desired(argb.into(), SOLID, 0), Ordering::SeqCst);
                    }
                    if !data.is_null() {
                        drop(BSTR::from_raw(data));
                    }
                }
            }
            if let Ok(diag) = site.cast::<IXamlDiagnostics>() {
                let _ = DIAG.set(Diag(diag));
            }
            let Ok(service) = site.cast::<IVisualTreeService2>() else {
                log("no IVisualTreeService2");
                return;
            };
            let _ = SERVICE.set(Service(service));
            // Advise from a separate thread, as TranslucentTB does: the service then brings the
            // callbacks to the XAML UI thread itself, and calling it inline can hang.
            std::thread::spawn(|| {
                let _ = catch_unwind(|| {
                    if let Some(svc) = SERVICE.get() {
                        let watcher: IVisualTreeServiceCallback2 = Watcher.into();
                        let hr = unsafe { svc.0.AdviseVisualTreeChange(watcher.as_raw()) };
                        log(&format!("AdviseVisualTreeChange: {hr:?}"));
                        // The service keeps its own reference; ours stays alive for the process lifetime.
                        std::mem::forget(watcher);
                    }
                });
            });
        }));
        r.map_err(|_| E_FAIL.into())
    }

    fn GetSite(&self, _riid: *const GUID, ppv: *mut *mut c_void) -> windows::core::Result<()> {
        if !ppv.is_null() {
            unsafe { *ppv = std::ptr::null_mut() };
        }
        Err(E_FAIL.into())
    }
}

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Option<&IUnknown>, riid: *const GUID, ppv: *mut *mut c_void) -> windows::core::Result<()> {
        if outer.is_some() {
            return Err(windows::Win32::Foundation::CLASS_E_NOAGGREGATION.into());
        }
        let tap: IObjectWithSite = Tap.into();
        unsafe { tap.query(riid, ppv).ok() }
    }

    fn LockServer(&self, _lock: BOOL) -> windows::core::Result<()> {
        Ok(())
    }
}

#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(clsid: *const GUID, iid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    if clsid.is_null() || iid.is_null() || ppv.is_null() {
        return E_POINTER;
    }
    *ppv = std::ptr::null_mut();
    if *clsid != CLSID_TAP {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    log("DllGetClassObject");
    let factory: IClassFactory = Factory.into();
    factory.query(iid, ppv)
}

static MODULE: AtomicIsize = AtomicIsize::new(0);

/// The hook procedure Lumen installs; it only exists to get this DLL loaded.
#[no_mangle]
pub unsafe extern "system" fn CallWndProc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    CallNextHookEx(None, code, wp, lp)
}

#[no_mangle]
pub unsafe extern "system" fn DllMain(module: windows::Win32::Foundation::HINSTANCE, reason: u32, _: *mut c_void) -> BOOL {
    const DLL_PROCESS_ATTACH: u32 = 1;
    if reason == DLL_PROCESS_ATTACH {
        MODULE.store(module.0 as isize, Ordering::SeqCst);
        let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
        log(&format!("loaded into {exe}"));
        if Host::of(&exe).is_some() {
            std::thread::spawn(|| {
                let _ = catch_unwind(install);
            });
        }
    }
    true.into()
}

/// Runs inside the host: connects XAML diagnostics with this DLL as the TAP, then signals
/// Lumen through the ready event either way.
fn install() {
    use windows::Win32::System::LibraryLoader::{GetModuleFileNameW, GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
    use windows::Win32::System::Threading::{OpenEventW, SetEvent, EVENT_MODIFY_STATE};
    type InitFn = unsafe extern "system" fn(PCWSTR, u32, PCWSTR, PCWSTR, GUID, PCWSTR) -> HRESULT;
    unsafe {
        let mut path = [0u16; 1024];
        let n = GetModuleFileNameW(windows::Win32::Foundation::HMODULE(MODULE.load(Ordering::SeqCst) as *mut _), &mut path) as usize;
        let mut dll: Vec<u16> = path[..n].to_vec();
        dll.push(0);
        let result = (|| {
            let xaml = LoadLibraryExW(w!("Windows.UI.Xaml.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            let f = GetProcAddress(xaml, windows::core::s!("InitializeXamlDiagnosticsEx"))?;
            let init: InitFn = std::mem::transmute(f);
            let pid = std::process::id();
            let dll_ptr = dll.as_ptr() as usize;
            // Diagnostics can be initialized once per thread, so each attempt gets a new one.
            for attempt in 1..=10 {
                let hr = std::thread::spawn(move || {
                    let name: Vec<u16> = format!("VisualDiagConnection{attempt}").encode_utf16().chain(std::iter::once(0)).collect();
                    init(PCWSTR(name.as_ptr()), pid, PCWSTR::null(), PCWSTR(dll_ptr as *const u16), CLSID_TAP, PCWSTR::null()).0
                })
                .join()
                .unwrap_or(E_FAIL.0);
                log(&format!("InitializeXamlDiagnosticsEx attempt {attempt}: {:#010x}", hr as u32));
                if hr >= 0 {
                    return Some(());
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            None
        })();
        if result.is_none() {
            log("could not start XAML diagnostics");
        }
        if let Ok(ev) = OpenEventW(EVENT_MODIFY_STATE, false, w!("Local\\LumenTapReady")) {
            let _ = SetEvent(ev);
            let _ = windows::Win32::Foundation::CloseHandle(ev);
        }
    }
}

/// Stay loaded: Explorer holds callbacks into this DLL.
#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_host_paints_its_own_backgrounds() {
        let start = Host::of(r"C:\Windows\SystemApps\x\StartMenuExperienceHost.exe");
        assert_eq!(start, Some(Host::Start));
        assert_eq!(Host::of("notepad.exe"), None);
        assert_eq!(Host::Start.part("Windows.UI.Xaml.Controls.Border", "AcrylicBorder"), Some(Part::Border));
        assert_eq!(Host::Start.part("Windows.UI.Xaml.Controls.Grid", "AcrylicBorder"), None);
        assert_eq!(Host::Notifications.part("Windows.UI.Xaml.Controls.Grid", "NotificationCenterGrid"), Some(Part::Panel));
        assert_eq!(Host::Taskbar.part("Windows.UI.Xaml.Shapes.Rectangle", "BackgroundStroke"), Some(Part::Stroke));
        assert_eq!(Host::of("SearchHost.exe"), Some(Host::Search));
        assert_eq!(Host::Search.part("Windows.UI.Xaml.Controls.Border", "TaskbarSearchBackground"), Some(Part::Border));
        assert_eq!(Host::of("ShellHost.exe"), Some(Host::QuickSettings));
        assert_eq!(Host::QuickSettings.part("Windows.UI.Xaml.Controls.Grid", "ControlCenterRegion"), Some(Part::Panel));
    }

    #[test]
    fn only_the_border_under_the_overflow_grid_is_the_flyout_back() {
        assert!(is_flyout_back("Windows.UI.Xaml.Controls.Border", true));
        assert!(!is_flyout_back("Windows.UI.Xaml.Controls.Grid", true));
        assert!(!is_flyout_back("Windows.UI.Xaml.Controls.Border", false));
    }

    #[test]
    fn explorers_control_window_waits_for_the_taskbars_thread() {
        assert!(!may_hold_window(Host::Taskbar, 5480, 21020));
        assert!(may_hold_window(Host::Taskbar, 21020, 21020));
        assert!(may_hold_window(Host::Start, 5480, 0));
    }

    #[test]
    fn a_reply_tells_what_was_seen_and_what_was_painted() {
        assert_eq!(report(300, 2), (300 << 16) | 2);
        assert_eq!(report(1_000_000, 0), 0x7FFF << 16);
    }

    #[test]
    fn blur_leaves_brightness_alone_and_acrylic_frosts_it() {
        assert!(acrylic_xaml(0x80FF_0000, BLUR, 70).contains("TintOpacity=\"0.50\" TintLuminosityOpacity=\"0.00\""));
        assert!(acrylic_xaml(0x80FF_0000, ACRYLIC, 70).contains("TintOpacity=\"0.50\" TintLuminosityOpacity=\"0.70\""));
        // HostBackdrop paints these panels solid.
        assert!(acrylic_xaml(0x80FF_0000, BLUR, 0).contains("BackgroundSource=\"Backdrop\""));
        let look = desired(0x1122_3344, ACRYLIC, 70);
        assert_eq!((kind_of(look), frost_of(look), look as u32), (ACRYLIC, 70, 0x1122_3344));
    }
}
