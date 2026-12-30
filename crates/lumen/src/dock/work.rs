//! Everything slow the Dock needs from Windows: icons, the list of open windows, app names,
//! the Recycle Bin's state. All of it runs on worker threads and comes back as `Done`, so the
//! thread that moves the icons never waits for another program.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::SystemTime;

use windows::core::{w, Interface, BSTR, GUID, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::Storage::EnhancedStorage::{PKEY_AppUserModel_ID, PKEY_AppUserModel_RelaunchCommand};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM_READ};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow, PROPERTYKEY};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use super::config::DockPin;
use super::items::Win;
use crate::launcher::icon_helper::load;
use crate::launcher::icons::Pixels;
use crate::launcher::shell::{process_image, APPS_FOLDER};

const EXPLORER_ID: &str = "Microsoft.Windows.Explorer";

pub enum Job {
    /// The first of `targets` Windows has an icon for, else the window's own icon.
    Icon { key: String, targets: Vec<String>, hwnd: isize, px: i32 },
    /// An installed app's icon, kept on disk so Windows is asked only once.
    AppIcon { key: String, target: String, px: i32 },
    /// The Recycle Bin's icon in either state.
    BinIcon { key: String, full: bool, px: i32 },
    BinState,
    Windows,
    /// The apps pinned to the Windows taskbar.
    TaskbarPins,
    /// Turns a dropped file into something the Dock can keep.
    Resolve { path: String, slot: usize },
    /// Asks the user for a picture for this app.
    PickIcon { app: DockPin },
}

pub enum Done {
    Icon { key: String, pixels: Option<Pixels> },
    BinState { full: bool },
    Windows(Vec<Win>),
    TaskbarPins(Vec<DockPin>),
    /// `None` when the user cancelled.
    IconPicked { app: DockPin, path: Option<String> },
    /// `None` is a plain file or folder.
    Resolved { path: String, slot: usize, app: Option<DockPin> },
}

/// A thread that works through jobs in order and posts `msg` to `notify` after each.
pub struct Worker {
    jobs: Sender<Job>,
    done: Receiver<Done>,
}

impl Worker {
    pub fn start(name: &str, notify: HWND, msg: u32) -> std::io::Result<Self> {
        let (jobs, todo) = channel::<Job>();
        let (tx, done) = channel::<Done>();
        let notify = notify.0 as isize;
        std::thread::Builder::new().name(name.into()).spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            let mut state = State { wic: unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok() }, known: HashMap::new(), order: Vec::new() };
            while let Ok(job) = todo.recv() {
                if let Job::PickIcon { app } = job {
                    ask_for_icon(app, tx.clone(), notify, msg);
                } else if !report(&tx, state.run(job), notify, msg) {
                    return;
                }
            }
        })?;
        Ok(Self { jobs, done })
    }

    pub fn send(&self, job: Job) {
        if self.jobs.send(job).is_err() {
            crate::warn!("dock worker is gone");
        }
    }

    pub fn finished(&self) -> Vec<Done> {
        self.done.try_iter().collect()
    }
}

/// Hands a finished job back. False once the Dock is closing.
fn report(tx: &Sender<Done>, done: Done, notify: isize, msg: u32) -> bool {
    if tx.send(done).is_err() {
        return false;
    }
    unsafe {
        // Fails only when the Dock is closing.
        let _ = PostMessageW(HWND(notify as *mut _), msg, WPARAM(0), LPARAM(0));
    }
    true
}

/// The file picker waits for the user, so icons and the window list go on without it.
fn ask_for_icon(app: DockPin, tx: Sender<Done>, notify: isize, msg: u32) {
    let spawned = std::thread::Builder::new().name("dock-icon-picker".into()).spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let path = unsafe { pick_icon() };
        report(&tx, Done::IconPicked { app, path }, notify, msg);
    });
    if let Err(e) = spawned {
        crate::warn!("dock could not open the icon picker: {e}");
    }
}

struct State {
    wic: Option<IWICImagingFactory>,
    /// Which app a window belongs to never changes, so it is asked once.
    known: HashMap<(isize, u32), DockPin>,
    /// Windows in the order they first appeared.
    order: Vec<isize>,
}

impl State {
    fn run(&mut self, job: Job) -> Done {
        match job {
            Job::Icon { key, targets, hwnd, px } => Done::Icon { key, pixels: self.icon(&targets, hwnd, px).map(trim) },
            Job::AppIcon { key, target, px } => Done::Icon { key, pixels: self.app_icon(target, px) },
            Job::BinIcon { key, full, px } => Done::Icon { key, pixels: self.bin_icon(full, px).map(trim) },
            Job::BinState => Done::BinState { full: bin_full() },
            Job::Windows => Done::Windows(self.windows()),
            Job::TaskbarPins => Done::TaskbarPins(taskbar_pins()),
            Job::Resolve { path, slot } => Done::Resolved { app: resolve(&path), path, slot },
            // Has its own thread; this answers as if cancelled.
            Job::PickIcon { app } => Done::IconPicked { app, path: None },
        }
    }

    fn icon(&self, targets: &[String], hwnd: isize, px: i32) -> Option<Pixels> {
        let wic = self.wic.as_ref()?;
        targets.iter().filter(|t| !t.is_empty()).find_map(|t| unsafe { load(wic, t, px) }).or_else(|| unsafe { window_icon(wic, HWND(hwnd as *mut _)) })
    }

    fn app_icon(&self, target: String, px: i32) -> Option<Pixels> {
        let dir = crate::cache::dir();
        if let Some(kept) = crate::cache::load_icon(&dir, &target, px, SystemTime::now()) {
            return Some(kept);
        }
        let icon = trim(self.icon(std::slice::from_ref(&target), 0, px)?);
        if let Err(e) = crate::cache::store_icon(&dir, &target, px, &icon) {
            crate::warn!("an icon could not be kept: {e}");
        }
        Some(icon)
    }

    fn bin_icon(&self, full: bool, px: i32) -> Option<Pixels> {
        let mut info = SHSTOCKICONINFO { cbSize: std::mem::size_of::<SHSTOCKICONINFO>() as u32, ..Default::default() };
        unsafe {
            SHGetStockIconInfo(if full { SIID_RECYCLERFULL } else { SIID_RECYCLER }, SHGSI_ICONLOCATION, &mut info).ok()?;
            let mut icon = HICON::default();
            SHDefExtractIconW(PCWSTR(info.szPath.as_ptr()), info.iIcon, 0, Some(&mut icon), None, px as u32).ok().ok()?;
            let pixels = icon_pixels(self.wic.as_ref()?, icon);
            let _ = DestroyIcon(icon);
            pixels
        }
    }

    fn windows(&mut self) -> Vec<Win> {
        let open = app_windows();
        self.known.retain(|(h, _), _| open.iter().any(|w| w.0 as isize == *h));
        self.order.retain(|h| open.iter().any(|w| w.0 as isize == *h));
        let mut out: Vec<Win> = open
            .into_iter()
            .enumerate()
            .map(|(depth, hwnd)| {
                let id = hwnd.0 as isize;
                let mut pid = 0;
                unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
                let app = self.known.entry((id, pid)).or_insert_with(|| describe(hwnd, pid)).clone();
                if !self.order.contains(&id) {
                    self.order.push(id);
                }
                Win { hwnd: id, title: title(hwnd), minimized: unsafe { IsIconic(hwnd).as_bool() }, depth, app }
            })
            .collect();
        out.sort_by_key(|w| self.order.iter().position(|h| *h == w.hwnd));
        out
    }
}

// ---- Windows and the apps they belong to --------------------------------------------------

fn title(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n])
}

/// The windows Alt+Tab would show, front to back.
fn app_windows() -> Vec<HWND> {
    unsafe extern "system" fn each(hwnd: HWND, out: LPARAM) -> BOOL {
        if is_app_window(hwnd) {
            (*(out.0 as *mut Vec<HWND>)).push(hwnd);
        }
        BOOL(1)
    }
    let mut out: Vec<HWND> = Vec::new();
    if let Err(e) = unsafe { EnumWindows(Some(each), LPARAM(&mut out as *mut _ as isize)) } {
        crate::warn!("dock could not list the open windows: {e}");
    }
    out
}

pub fn is_app_window(hwnd: HWND) -> bool {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || GetWindowTextLengthW(hwnd) == 0 {
            return false;
        }
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
        if !ex.contains(WS_EX_APPWINDOW) {
            let owned = GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid());
            if owned || ex.contains(WS_EX_TOOLWINDOW) || ex.contains(WS_EX_NOACTIVATE) {
                return false;
            }
        }
        // Suspended Store apps and windows on another virtual desktop.
        let mut cloaked = 0u32;
        let asked = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, 4);
        asked.is_err() || cloaked == 0
    }
}

fn describe(hwnd: HWND, pid: u32) -> DockPin {
    let exe = process_image(pid).unwrap_or_default();
    let store: Option<IPropertyStore> = unsafe { SHGetPropertyStoreForWindow(hwnd).ok() };
    let read = |key: &PROPERTYKEY| store.as_ref().and_then(|s| text_property(s, key));
    let mut aumid = read(&PKEY_AppUserModel_ID).or_else(|| process_aumid(pid)).unwrap_or_default();
    if aumid.is_empty() && file_stem(&exe).eq_ignore_ascii_case("explorer") {
        aumid = EXPLORER_ID.into();
    }
    if let Some(app) = registered(&aumid) {
        return DockPin { exe, ..app };
    }
    if let Some((program, args)) = read(&PKEY_AppUserModel_RelaunchCommand).as_deref().and_then(split_command) {
        return DockPin { name: title(hwnd), target: program, args, aumid, exe, ..Default::default() };
    }
    DockPin { name: program_name(&exe), target: exe.clone(), args: String::new(), aumid, exe, ..Default::default() }
}

/// The app Windows lists under this id, ready to start. The program is left for the caller.
fn registered(aumid: &str) -> Option<DockPin> {
    if aumid.is_empty() {
        return None;
    }
    let target = format!("{APPS_FOLDER}{aumid}");
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(&target), None).ok()?;
        let name = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
        let text = name.to_string().unwrap_or_default();
        CoTaskMemFree(Some(name.0 as *const _));
        Some(DockPin { name: text, target, aumid: aumid.into(), ..Default::default() })
    }
}

fn text_property(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<String> {
    let value = unsafe { store.GetValue(key) }.ok()?;
    let text = BSTR::try_from(&value).ok()?.to_string();
    (!text.is_empty()).then_some(text)
}

fn process_aumid(pid: u32) -> Option<String> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        let result = GetApplicationUserModelId(process, &mut len, PWSTR(buf.as_mut_ptr()));
        let _ = CloseHandle(process);
        (result.is_ok() && len > 1).then(|| String::from_utf16_lossy(&buf[..len as usize - 1]))
    }
}

/// `"C:\a b\x.exe" --flag` -> the program and its arguments.
fn split_command(command: &str) -> Option<(String, String)> {
    let c = command.trim();
    let (program, args) = match c.strip_prefix('"') {
        Some(rest) => rest.split_once('"')?,
        None => c.split_once(' ').unwrap_or((c, "")),
    };
    (!program.is_empty()).then(|| (program.to_string(), args.trim().to_string()))
}

fn file_stem(path: &str) -> String {
    Path::new(path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The name a program gives itself, else its file name.
pub(crate) fn program_name(exe: &str) -> String {
    file_description(exe).filter(|d| !d.trim().is_empty()).unwrap_or_else(|| file_stem(exe))
}

fn file_description(exe: &str) -> Option<String> {
    let path = HSTRING::from(exe);
    unsafe {
        let size = GetFileVersionInfoSizeW(&path, None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(&path, 0, size, data.as_mut_ptr() as *mut _).ok()?;
        let query = |sub: &str| {
            let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
            (VerQueryValueW(data.as_ptr() as *const _, &HSTRING::from(sub), &mut p, &mut len).as_bool() && len > 0).then_some((p as *const u16, len as usize))
        };
        let (codes, _) = query(r"\VarFileInfo\Translation")?;
        let (lang, page) = (*codes, *codes.add(1));
        let (text, len) = query(&format!(r"\StringFileInfo\{lang:04x}{page:04x}\FileDescription"))?;
        Some(String::from_utf16_lossy(std::slice::from_raw_parts(text, len)).trim_end_matches('\0').to_string())
    }
}

// ---- Pins ------------------------------------------------------------------------------

fn taskbar_pins() -> Vec<DockPin> {
    let mut out: Vec<DockPin> = registered(EXPLORER_ID).map(|p| DockPin { exe: crate::launcher::shell::expand_env(r"%SystemRoot%\explorer.exe"), ..p }).into_iter().collect();
    let dir = PathBuf::from(crate::launcher::shell::expand_env(r"%APPDATA%\Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar"));
    let mut links: Vec<(std::time::SystemTime, PathBuf)> = match std::fs::read_dir(&dir) {
        Ok(files) => files.flatten().filter_map(|f| Some((f.metadata().ok()?.created().ok()?, f.path()))).filter(|(_, p)| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk"))).collect(),
        Err(e) => {
            crate::info!("no taskbar pins to copy: {e}");
            Vec::new()
        }
    };
    links.sort();
    for app in links.iter().filter_map(|(_, p)| read_link(p)) {
        if !app.exe.to_lowercase().ends_with(r"\explorer.exe") {
            out.push(app);
        }
    }
    out
}

/// The app a shortcut starts.
fn read_link(path: &Path) -> Option<DockPin> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistFile>().ok()?.Load(&HSTRING::from(path), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        let text = |buf: &[u16]| String::from_utf16_lossy(&buf[..buf.iter().position(|c| *c == 0).unwrap_or(buf.len())]);
        let exe = link.GetPath(&mut buf, std::ptr::null_mut(), 0).map(|_| text(&buf)).unwrap_or_default();
        buf.fill(0);
        let args = link.GetArguments(&mut buf).map(|_| text(&buf)).unwrap_or_default();
        let aumid = link.cast::<IPropertyStore>().ok().and_then(|s| text_property(&s, &PKEY_AppUserModel_ID)).unwrap_or_default();
        if let Some(app) = registered(&aumid) {
            return Some(DockPin { exe, ..app });
        }
        Path::new(&exe).is_file().then(|| DockPin { name: file_stem(&path.to_string_lossy()), target: exe.clone(), args, aumid, exe, ..Default::default() })
    }
}

fn resolve(path: &str) -> Option<DockPin> {
    let p = Path::new(path);
    match p.extension()?.to_string_lossy().to_lowercase().as_str() {
        "exe" => Some(DockPin { name: program_name(path), target: path.into(), exe: path.into(), ..Default::default() }),
        "lnk" => read_link(p).filter(|app| app.exe.to_lowercase().ends_with(".exe") || !app.aumid.is_empty()),
        _ => None,
    }
}

// ---- Icons -----------------------------------------------------------------------------

/// Windows' own file picker. `None` when cancelled.
unsafe fn pick_icon() -> Option<String> {
    let dialog: IFileOpenDialog = match CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) {
        Ok(d) => d,
        Err(e) => {
            crate::warn!("dock could not open the icon picker: {e}");
            return None;
        }
    };
    let pictures = [COMDLG_FILTERSPEC { pszName: w!("Icons and pictures"), pszSpec: w!("*.png;*.ico;*.jpg;*.exe;*.lnk") }];
    dialog.SetFileTypes(&pictures).ok()?;
    dialog.SetTitle(w!("Choose an icon")).ok()?;
    dialog.SetOptions(FOS_FORCEFILESYSTEM | FOS_NODEREFERENCELINKS).ok()?;
    // Fails when the user cancels.
    dialog.Show(HWND::default()).ok()?;
    let name = dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
    let path = name.to_string().ok();
    CoTaskMemFree(Some(name.0 as _));
    path
}


unsafe fn icon_pixels(wic: &IWICImagingFactory, icon: HICON) -> Option<Pixels> {
    let convert = || -> windows::core::Result<Pixels> {
        let bmp = wic.CreateBitmapFromHICON(icon)?;
        let conv = wic.CreateFormatConverter()?;
        let format: GUID = GUID_WICPixelFormat32bppPBGRA;
        conv.Initialize(&bmp, &format, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let (mut w, mut h) = (0, 0);
        conv.GetSize(&mut w, &mut h)?;
        let mut data = vec![0u8; (w * h * 4) as usize];
        conv.CopyPixels(std::ptr::null(), w * 4, &mut data)?;
        Ok(Pixels { w, h, data })
    };
    convert().ok()
}

unsafe fn window_icon(wic: &IWICImagingFactory, hwnd: HWND) -> Option<Pixels> {
    const WAIT_MS: u32 = 200;
    if !IsWindow(hwnd).as_bool() {
        return None;
    }
    let mut icon = 0usize;
    SendMessageTimeoutW(hwnd, WM_GETICON, WPARAM(ICON_BIG as usize), LPARAM(0), SMTO_ABORTIFHUNG, WAIT_MS, Some(&mut icon));
    if icon == 0 {
        icon = GetClassLongPtrW(hwnd, GCLP_HICON);
    }
    if icon == 0 {
        return None;
    }
    icon_pixels(wic, HICON(icon as *mut _))
}

/// Alpha below this is a stray edge pixel, not part of the picture.
const SOLID: u8 = 24;
/// Pictures that already fill this much of their canvas are left alone.
const FULL: f32 = 0.92;

/// How far in from a frame the canvas must be empty, as a part of its side.
const FRAME_GAP: usize = 16;
/// The widest line that still counts as a frame.
const FRAME_LINE: usize = 3;

/// Windows draws a small icon on a large canvas inside a thin square outline. Cleared here, so
/// `trim` then cuts down to the icon itself.
fn unframe(mut p: Pixels) -> Pixels {
    let (w, h) = (p.w as usize, p.h as usize);
    let gap = (w / FRAME_GAP).max(FRAME_LINE + 1);
    if w <= 2 * gap || h <= 2 * gap {
        return p;
    }
    let solid = |x: usize, y: usize| p.data[(y * w + x) * 4 + 3] > SOLID;
    // The solid pixels of the square ring `i` in from the edge, and how many it has.
    let ring = |i: usize| {
        let across = (i..w - i).flat_map(|x| [(x, i), (x, h - 1 - i)]);
        let down = (i + 1..h - 1 - i).flat_map(|y| [(i, y), (w - 1 - i, y)]);
        across.chain(down).fold((0usize, 0usize), |(s, n), (x, y)| (s + solid(x, y) as usize, n + 1))
    };
    let lined = |(s, n): (usize, usize)| s * 10 >= n * 9;
    let Some(outer) = (0..gap).find(|&i| lined(ring(i))) else { return p };
    if ring(gap + outer).0 != 0 {
        return p;
    }
    for y in 0..h {
        for x in 0..w {
            let inset = x.min(y).min(w - 1 - x).min(h - 1 - y);
            if inset < outer + gap {
                p.data[(y * w + x) * 4..(y * w + x) * 4 + 4].fill(0);
            }
        }
    }
    p
}

/// Cuts away an icon's empty border, keeping it square, so every icon looks the same size.
fn trim(p: Pixels) -> Pixels {
    let p = unframe(p);
    let (w, h) = (p.w as usize, p.h as usize);
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for y in 0..h {
        for x in 0..w {
            if p.data[(y * w + x) * 4 + 3] > SOLID {
                (x0, y0) = (x0.min(x), y0.min(y));
                (x1, y1) = (x1.max(x + 1), y1.max(y + 1));
            }
        }
    }
    if x1 <= x0 || (x1 - x0).max(y1 - y0) as f32 >= w.max(h) as f32 * FULL {
        return p;
    }
    let side = (x1 - x0).max(y1 - y0);
    let (dx, dy) = ((side - (x1 - x0)) / 2, (side - (y1 - y0)) / 2);
    let mut data = vec![0u8; side * side * 4];
    for y in y0..y1 {
        let from = (y * w + x0) * 4;
        let to = ((y - y0 + dy) * side + dx) * 4;
        let len = (x1 - x0) * 4;
        data[to..to + len].copy_from_slice(&p.data[from..from + len]);
    }
    Pixels { w: side as u32, h: side as u32, data }
}

fn bin_full() -> bool {
    let mut info = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
    unsafe { SHQueryRecycleBinW(None, &mut info) }.is_ok() && info.i64NumItems > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canvas(side: u32, solid: impl Fn(u32, u32) -> bool) -> Pixels {
        let data = (0..side * side).flat_map(|i| if solid(i % side, i / side) { [9, 9, 9, 255] } else { [0; 4] }).collect();
        Pixels { w: side, h: side, data }
    }

    #[test]
    fn an_icon_with_an_empty_border_is_cut_to_its_picture() {
        let p = trim(canvas(20, |x, y| (4..12).contains(&x) && (6..10).contains(&y)));
        assert_eq!((p.w, p.h), (8, 8));
        // 4 rows of picture, centred in 8.
        let row = |y: usize| p.data[y * 8 * 4 + 3];
        assert_eq!([row(1), row(2), row(5), row(6)], [0, 255, 255, 0]);
    }

    #[test]
    fn a_thin_outline_around_a_small_icon_is_removed() {
        let framed = canvas(64, |x, y| x == 0 || y == 0 || x == 63 || y == 63 || (24..40).contains(&x) && (24..40).contains(&y));
        let p = trim(framed);
        assert_eq!((p.w, p.h), (16, 16));
    }

    #[test]
    fn full_and_empty_icons_are_left_alone() {
        assert_eq!(trim(canvas(20, |_, _| true)).w, 20);
        assert_eq!(trim(canvas(20, |_, _| false)).w, 20);
        assert_eq!(trim(canvas(20, |x, _| x < 19)).w, 20);
    }

    #[test]
    fn relaunch_commands_split_into_program_and_arguments() {
        let s = |c: &str| split_command(c);
        assert_eq!(s(r#""C:\a b\x.exe" --app-id=1 -p"#), Some((r"C:\a b\x.exe".into(), "--app-id=1 -p".into())));
        assert_eq!(s(r"C:\x.exe -a"), Some((r"C:\x.exe".into(), "-a".into())));
        assert_eq!(s(r"C:\x.exe"), Some((r"C:\x.exe".into(), String::new())));
        assert_eq!(s(""), None);
        assert_eq!(s(r#""broken"#), None);
    }
}
