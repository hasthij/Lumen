//! Clipboard history: reads text and file lists, stores them on disk, copies them back.
//! Files are only ever stored as paths and put back on the clipboard; nothing is opened or run.

use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use windows::core::{w, HRESULT, HSTRING, PCSTR, PCWSTR};
use windows::Win32::Foundation::{GlobalFree, BOOL, DATA_S_SAMEFORMATETC, DV_E_FORMATETC, DV_E_TYMED, E_INVALIDARG, E_NOTIMPL, GENERIC_READ, GENERIC_WRITE, E_OUTOFMEMORY, OLE_E_ADVISENOTSUPPORTED, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, HANDLE, HGLOBAL, HWND, S_OK};
use windows::Win32::Globalization::{WideCharToMultiByte, CP_ACP};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA, IWICFormatConverter, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapEncoderNoCache, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER, IAdviseSink, IDataObject, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, DATADIR_GET, DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{DoDragDrop, ReleaseStgMedium, IDropSource, IDropSource_Impl, CF_DIB, CF_HDROP, CF_TEXT, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::{DragAcceptFiles, DragQueryFileW, ILCreateFromPathW, ILFree, ILGetSize, SHCreateStdEnumFmtEtc, HDROP};

const MAX_TEXT: usize = 20_000;
const MAX_ENTRIES: usize = 200;

#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub struct Entry {
    /// Unix seconds.
    pub t: u64,
    /// `s` is newline-separated file paths.
    pub files: bool,
    pub s: String,
    /// Total bytes of the files, measured once when copied and saved with the history.
    #[serde(default)]
    pub size: u64,
    /// Pinned entries never expire, never fall off the end, and survive Clear.
    #[serde(default)]
    pub pin: bool,
    /// A copied image: `files` is true and `s` is the PNG saved next to the history.
    #[serde(default)]
    pub img: bool,
}

/// Most unpinned images kept on disk.
const MAX_IMGS: usize = 20;
/// Images larger than this are not saved.
const MAX_IMG_BYTES: usize = 16 << 20;

/// Deletes the saved picture of an image entry (only inside our own image folder) and its dragged copy.
fn drop_img(e: &Entry) {
    let src = Path::new(&e.s);
    if e.img && src.starts_with(img_dir()) {
        for p in [src, &temp_png(src)] {
            match std::fs::remove_file(p) {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => crate::warn!("island: could not delete a saved image: {err}"),
                _ => {}
            }
        }
    }
}

/// Where the PNG copy of a saved image goes when it is dragged out.
fn temp_png(src: &Path) -> PathBuf {
    let name = src.file_stem().unwrap_or_default().to_string_lossy();
    std::env::temp_dir().join(format!("Lumen-{name}.png"))
}

fn img_dir() -> std::path::PathBuf {
    let mut p = crate::config::path();
    p.set_file_name("island_img");
    p
}

/// Saves a copied image (clipboard "PNG", else a DIB written out as .bmp) and returns its path.
/// Skips private content and anything over 16 MB.
pub fn read_image(owner: HWND) -> Option<String> {
    unsafe {
        if IsClipboardFormatAvailable(RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"))).is_ok() {
            return None;
        }
        let png = RegisterClipboardFormatW(w!("PNG"));
        let has_png = IsClipboardFormatAvailable(png).is_ok();
        if !has_png && IsClipboardFormatAvailable(CF_DIB.0 as u32).is_err() {
            return None;
        }
        if !open(owner) {
            return None;
        }
        let bytes = (|| {
            let h = GetClipboardData(if has_png { png } else { CF_DIB.0 as u32 }).ok()?;
            let g = HGLOBAL(h.0);
            let n = GlobalSize(g);
            let p = GlobalLock(g) as *const u8;
            if p.is_null() {
                return None;
            }
            let d = std::slice::from_raw_parts(p, n.min(MAX_IMG_BYTES + 1)).to_vec();
            let _ = GlobalUnlock(g);
            (d.len() <= MAX_IMG_BYTES && d.len() > 40).then_some(d)
        })();
        let _ = CloseClipboard();
        let mut d = bytes?;
        let ext = if has_png {
            "png"
        } else {
            // Prefix a BMP file header: pixels start after the info header, colour table and bit masks.
            let u32_at = |o: usize| u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]]) as usize;
            let (hs, bits, comp, used) = (u32_at(0), u16::from_le_bytes([d[14], d[15]]) as usize, u32_at(16), u32_at(32));
            let colors = if bits <= 8 { if used > 0 { used } else { 1 << bits } } else { used };
            let masks = if comp == 3 && hs == 40 { 12 } else { 0 };
            let off = 14 + hs + colors * 4 + masks;
            let mut f = Vec::with_capacity(d.len() + 14);
            f.extend_from_slice(b"BM");
            f.extend_from_slice(&((d.len() + 14) as u32).to_le_bytes());
            f.extend_from_slice(&0u32.to_le_bytes());
            f.extend_from_slice(&(off as u32).to_le_bytes());
            f.extend_from_slice(&d);
            d = f;
            "bmp"
        };
        let dir = img_dir();
        std::fs::create_dir_all(&dir).ok()?;
        let p = dir.join(format!("{}.{ext}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_millis()));
        std::fs::write(&p, d).ok()?;
        Some(p.to_string_lossy().into_owned())
    }
}

fn files_size(s: &str) -> u64 {
    s.lines().filter_map(|p| std::fs::metadata(p).ok()).filter(|m| m.is_file()).map(|m| m.len()).sum()
}

#[derive(Serialize, Deserialize, Default)]
struct Disk {
    e: Vec<Entry>,
}

/// Newest first.
pub struct Store {
    pub items: Vec<Entry>,
    days: u32,
    dirty: bool,
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn path() -> std::path::PathBuf {
    let mut p = crate::config::path();
    p.set_file_name("island_history.toml");
    p
}

impl Store {
    pub fn load(days: u32) -> Store {
        let items = std::fs::read_to_string(path())
            .ok()
            .and_then(|s| toml::from_str::<Disk>(&s).ok())
            .map(|d| d.e)
            .unwrap_or_default();
        let mut s = Store { items, days, dirty: false };
        // Entries saved before sizes existed: measure once, then they persist.
        for e in s.items.iter_mut().filter(|e| e.files && e.size == 0) {
            e.size = files_size(&e.s);
            s.dirty = true;
        }
        s.prune();
        s
    }

    pub fn set_days(&mut self, days: u32) {
        if days != self.days {
            self.days = days;
            self.prune();
        }
    }

    fn prune(&mut self) {
        let cutoff = now().saturating_sub(self.days as u64 * 86_400);
        let n = self.items.len();
        let (mut keep, mut imgs) = (0, 0);
        self.items.retain(|e| {
            keep += 1;
            let ok = e.pin
                || (e.t >= cutoff
                    && keep <= MAX_ENTRIES
                    && (!e.img || {
                        imgs += 1;
                        imgs <= MAX_IMGS
                    }));
            if !ok {
                drop_img(e);
            }
            ok
        });
        if self.items.len() != n {
            self.dirty = true;
        }
    }

    /// Adds a copied image already saved at `path`.
    pub fn add_image(&mut self, path: String) {
        self.items.insert(0, Entry { t: now(), files: true, size: files_size(&path), s: path, pin: false, img: true });
        self.prune();
        self.dirty = true;
    }

    pub fn add(&mut self, files: bool, s: String) {
        if s.trim().is_empty() {
            return;
        }
        // Move an existing identical entry to the top instead of duplicating it.
        let pin = self.items.iter().any(|e| e.pin && e.files == files && e.s == s);
        self.items.retain(|e| !(e.files == files && e.s == s));
        self.items.insert(0, Entry { t: now(), files, size: if files { files_size(&s) } else { 0 }, s, pin, img: false });
        self.prune();
        self.dirty = true;
    }

    pub fn toggle_pin(&mut self, i: usize) {
        if let Some(e) = self.items.get_mut(i) {
            e.pin = !e.pin;
            self.dirty = true;
        }
    }

    pub fn remove(&mut self, i: usize) {
        if i < self.items.len() {
            drop_img(&self.items.remove(i));
            self.dirty = true;
        }
    }

    pub fn clear(&mut self) {
        self.items.retain(|e| {
            if !e.pin {
                drop_img(e);
            }
            e.pin
        });
        self.dirty = true;
    }

    pub fn save(&mut self) {
        if !self.dirty {
            return;
        }
        if let Ok(s) = toml::to_string(&Disk { e: self.items.clone() }) {
            let p = path();
            let tmp = p.with_extension("tmp");
            if std::fs::write(&tmp, s).is_ok() && std::fs::rename(&tmp, &p).is_ok() {
                self.dirty = false;
            }
        }
    }
}

fn open(owner: HWND) -> bool {
    for _ in 0..5 {
        if unsafe { OpenClipboard(owner) }.is_ok() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    false
}

pub fn has_files() -> bool {
    unsafe { IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok() }
}

/// Current clipboard as (is_files, text). None when empty, unreadable or marked private
/// (password managers set the exclude format).
pub fn read(owner: HWND) -> Option<(bool, String)> {
    unsafe {
        if IsClipboardFormatAvailable(RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"))).is_ok() {
            return None;
        }
        let files = IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok();
        let text = IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_ok();
        if !files && !text {
            return None;
        }
        if !open(owner) {
            return None;
        }
        let mut out = if files {
            (|| {
                let h = GetClipboardData(CF_HDROP.0 as u32).ok()?;
                let drop = HDROP(h.0);
                let n = DragQueryFileW(drop, u32::MAX, None);
                if n > 50 {
                    crate::info!("island: clipboard has {n} files, skipped");
                    return None; // too many to store whole; skip rather than keep a partial list
                }
                let mut paths = Vec::new();
                for i in 0..n {
                    let len = DragQueryFileW(drop, i, None) as usize;
                    let mut buf = vec![0u16; len + 1];
                    let got = DragQueryFileW(drop, i, Some(&mut buf)) as usize;
                    paths.push(String::from_utf16_lossy(&buf[..got.min(len)]));
                }
                Some((true, paths.join("\n")))
            })()
        } else {
            (|| {
                let h = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
                let g = HGLOBAL(h.0);
                let p = GlobalLock(g) as *const u16;
                if p.is_null() {
                    return None;
                }
                let mut len = 0;
                while len <= MAX_TEXT && *p.add(len) != 0 {
                    len += 1;
                }
                let s = (len <= MAX_TEXT).then(|| String::from_utf16_lossy(std::slice::from_raw_parts(p, len)));
                let _ = GlobalUnlock(g);
                s.map(|s| (false, s)) // oversized text is skipped, not stored truncated
            })()
        };
        if out.is_none() && files && text {
            out = (|| {
                let h = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
                let g = HGLOBAL(h.0);
                let p = GlobalLock(g) as *const u16;
                if p.is_null() {
                    return None;
                }
                let mut len = 0;
                while len <= MAX_TEXT && *p.add(len) != 0 {
                    len += 1;
                }
                let s = (len <= MAX_TEXT).then(|| String::from_utf16_lossy(std::slice::from_raw_parts(p, len)));
                let _ = GlobalUnlock(g);
                s.map(|s| (false, s))
            })();
        }
        let _ = CloseClipboard();
        out
    }
}

/// Copies bytes into movable global memory, the form both the clipboard and a drag hand over.
fn hglobal(data: &[u8]) -> windows::core::Result<HGLOBAL> {
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, data.len())?;
        let p = GlobalLock(mem) as *mut u8;
        if p.is_null() {
            let _ = GlobalFree(mem);
            return Err(E_OUTOFMEMORY.into());
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
        let _ = GlobalUnlock(mem);
        Ok(mem)
    }
}

/// Puts an entry back on the clipboard. Files go back as a plain file list (a copy), and only
/// if they still exist; pictures also as pixels, so image editors can paste them.
pub fn write(owner: HWND, e: &Entry) -> bool {
    let fmts = match (e.img, e.files) {
        (true, _) => image_formats(e),
        (_, true) => file_formats(e),
        _ => Some(vec![(CF_UNICODETEXT.0, wide_bytes(&e.s))]),
    };
    let Some(fmts) = fmts.filter(|_| open(owner)) else { return false };
    let mut ok = true;
    unsafe {
        let _ = EmptyClipboard();
        for (i, (format, data)) in fmts.iter().enumerate() {
            let set = hglobal(data).and_then(|mem| {
                SetClipboardData(*format as u32, HANDLE(mem.0)).map(|_| ()).inspect_err(|_| {
                    let _ = GlobalFree(mem); // still ours when the clipboard refused it
                })
            });
            if let Err(err) = set {
                crate::warn!("island: clipboard format {format} not set: {err}");
                ok &= i > 0; // the first format is the one every app reads
            }
        }
        let _ = CloseClipboard();
    }
    ok
}

#[windows::core::implement(IDropSource)]
struct Src;

impl IDropSource_Impl for Src_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() {
            DRAGDROP_S_CANCEL
        } else if keys.0 & MK_LBUTTON.0 == 0 {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }
    fn GiveFeedback(&self, _effect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// Drags an entry out of the panel (blocks until dropped or cancelled). Every entry is offered in each
/// form a drop target may ask for, because apps differ in the one format they accept. The panel `hwnd` takes no
/// files meanwhile: a card let go over the panel itself would land in the Launch tab.
pub fn drag(hwnd: HWND, e: &Entry) {
    unsafe {
        let fmts = match (e.img, e.files) {
            (true, _) => image_formats(e),
            (_, true) => file_formats(e),
            _ => text_formats(e),
        };
        let Some(data) = fmts.map(|f| IDataObject::from(DragData { fmts: RefCell::new(f) })) else {
            crate::warn!("island: drag skipped, nothing to drag");
            return;
        };
        let src: IDropSource = Src.into();
        let mut effect = DROPEFFECT_NONE;
        DragAcceptFiles(hwnd, false);
        let r = DoDragDrop(&data, &src, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK, &mut effect);
        DragAcceptFiles(hwnd, true);
        crate::info!("island: drag result {:?} effect {}", r, effect.0);
    }
}

/// Drags one file away as a copy; blocks until it is dropped or the drag is given up.
pub fn drag_copy(path: &str) {
    let data = IDataObject::from(DragData { fmts: RefCell::new(path_formats(&[path])) });
    let src: IDropSource = Src.into();
    let mut effect = DROPEFFECT_NONE;
    let dropped = unsafe { DoDragDrop(&data, &src, DROPEFFECT_COPY, &mut effect) };
    if dropped.is_err() {
        crate::warn!("{path} could not be dragged: {dropped:?}");
    }
}

/// (clipboard format, bytes) pairs, best first.
type Formats = Vec<(u16, Vec<u8>)>;

/// Data object served straight from memory. Chat apps (Telegram, Discord) are pickier about the
/// shell's generic object than about this one.
#[windows::core::implement(IDataObject)]
struct DragData {
    /// Drop targets may add their own private formats while the drag is running.
    fmts: RefCell<Formats>,
}

impl DragData {
    fn find(&self, f: *const FORMATETC) -> windows::core::Result<Vec<u8>> {
        let f = unsafe { f.as_ref() }.ok_or(windows::core::Error::from(E_INVALIDARG))?;
        let fmts = self.fmts.borrow();
        let (_, d) = fmts.iter().find(|(c, _)| *c == f.cfFormat).ok_or(windows::core::Error::from(DV_E_FORMATETC))?;
        if f.tymed & TYMED_HGLOBAL.0 as u32 == 0 {
            return Err(DV_E_TYMED.into());
        }
        Ok(d.clone())
    }
}

impl IDataObject_Impl for DragData_Impl {
    fn GetData(&self, pformatetcin: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
        let data = self.find(pformatetcin)?;
        let mem = hglobal(&data)?;
        Ok(STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: mem }, pUnkForRelease: std::mem::ManuallyDrop::new(None) })
    }
    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        self.find(pformatetc).map_or_else(|e| e.code(), |_| S_OK)
    }
    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, _: *mut FORMATETC) -> HRESULT {
        DATA_S_SAMEFORMATETC
    }
    /// Shell drop targets store their feedback here (drop description, performed effect); some of
    /// them refuse the whole drop when this fails.
    fn SetData(&self, pformatetc: *const FORMATETC, pmedium: *const STGMEDIUM, frelease: BOOL) -> windows::core::Result<()> {
        unsafe {
            let (Some(f), Some(m)) = (pformatetc.as_ref(), pmedium.as_ref()) else { return Err(E_INVALIDARG.into()) };
            if m.tymed != TYMED_HGLOBAL.0 as u32 {
                return Err(DV_E_TYMED.into());
            }
            let mem = m.u.hGlobal;
            let p = GlobalLock(mem) as *const u8;
            if p.is_null() {
                return Err(E_INVALIDARG.into());
            }
            let data = std::slice::from_raw_parts(p, GlobalSize(mem)).to_vec();
            let _ = GlobalUnlock(mem);
            let mut fmts = self.fmts.borrow_mut();
            fmts.retain(|(c, _)| *c != f.cfFormat);
            fmts.push((f.cfFormat, data));
            if frelease.as_bool() {
                ReleaseStgMedium(pmedium as *mut STGMEDIUM); // ours to free once accepted
            }
            Ok(())
        }
    }
    fn EnumFormatEtc(&self, dwdirection: u32) -> windows::core::Result<IEnumFORMATETC> {
        if dwdirection != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        let list: Vec<FORMATETC> = self
            .fmts
            .borrow()
            .iter()
            .map(|(c, _)| FORMATETC { cfFormat: *c, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 })
            .collect();
        unsafe { SHCreateStdEnumFmtEtc(&list) }
    }
    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Option<&IAdviseSink>) -> windows::core::Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn DUnadvise(&self, _: u32) -> windows::core::Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

/// CF_HDROP bytes: DROPFILES header (pFiles=20, pt=(0,0), fNC=0, fWide=1), then NUL-separated
/// wide paths ended by a double NUL.
fn hdrop(paths: &[&str]) -> Vec<u8> {
    let mut b: Vec<u8> = [20u32, 0, 0, 0, 1].iter().flat_map(|v| v.to_le_bytes()).collect();
    for p in paths {
        b.extend(p.encode_utf16().chain([0]).flat_map(|u| u.to_le_bytes()));
    }
    b.extend([0, 0]);
    b
}

/// Id of a named clipboard format.
fn named(name: PCWSTR) -> u16 {
    unsafe { RegisterClipboardFormatW(name) as u16 } // registered ids are always 0xC000..=0xFFFF
}

fn wide_bytes(s: &str) -> Vec<u8> {
    s.encode_utf16().chain([0]).flat_map(|u| u.to_le_bytes()).collect()
}

/// NUL-terminated text in the system code page, for targets that never learned unicode.
fn ansi_bytes(s: &str) -> Vec<u8> {
    let wide: Vec<u16> = s.encode_utf16().chain([0]).collect();
    unsafe {
        let n = WideCharToMultiByte(CP_ACP, 0, &wide, None, PCSTR::null(), None);
        let mut out = vec![0u8; n.max(0) as usize];
        WideCharToMultiByte(CP_ACP, 0, &wide, Some(&mut out), PCSTR::null(), None);
        out
    }
}

/// "Shell IDList Array" bytes: the format Explorer and Store apps read. Every item is stored as an
/// absolute id below the desktop, so files from different folders can travel together.
fn id_list(paths: &[&str]) -> Option<Vec<u8>> {
    let mut ids: Vec<Vec<u8>> = vec![vec![0, 0]]; // the desktop itself: an empty id list
    for p in paths {
        unsafe {
            let id = ILCreateFromPathW(&HSTRING::from(*p));
            if id.is_null() {
                return None;
            }
            ids.push(std::slice::from_raw_parts(id as *const u8, ILGetSize(Some(id)) as usize).to_vec());
            ILFree(Some(id));
        }
    }
    let mut out = (paths.len() as u32).to_le_bytes().to_vec();
    let mut at = 4 + 4 * ids.len();
    for id in &ids {
        out.extend((at as u32).to_le_bytes());
        at += id.len();
    }
    out.extend(ids.concat());
    Some(out)
}

/// The forms a list of existing files is dropped in.
fn path_formats(paths: &[&str]) -> Formats {
    let mut fmts = vec![(CF_HDROP.0, hdrop(paths))];
    if let Some(ids) = id_list(paths) {
        fmts.push((named(w!("Shell IDList Array")), ids));
    }
    fmts.push((named(w!("FileNameW")), wide_bytes(paths[0])));
    fmts.push((named(w!("FileName")), ansi_bytes(paths[0])));
    // Without this Explorer moves files that stay on the same drive.
    fmts.push((named(w!("Preferred DropEffect")), DROPEFFECT_COPY.0.to_le_bytes().to_vec()));
    fmts
}

fn file_formats(e: &Entry) -> Option<Formats> {
    let paths: Vec<&str> = e.s.lines().filter(|p| Path::new(p).exists()).collect();
    (!paths.is_empty()).then(|| path_formats(&paths))
}

fn text_formats(e: &Entry) -> Option<Formats> {
    let mut fmts = vec![(CF_UNICODETEXT.0, wide_bytes(&e.s)), (CF_TEXT.0, ansi_bytes(&e.s))];
    let link = e.s.trim();
    if (link.starts_with("https://") || link.starts_with("http://")) && !link.contains(char::is_whitespace) {
        fmts.push((named(w!("UniformResourceLocatorW")), wide_bytes(link)));
    }
    Some(fmts)
}

/// An image goes out as a PNG file and as pixels, so upload boxes and paint programs both take it.
fn image_formats(e: &Entry) -> Option<Formats> {
    let src = Path::new(&e.s);
    if !src.exists() {
        return None;
    }
    let file = as_png(src).unwrap_or_else(|err| {
        crate::warn!("island: could not convert the dragged image: {err}");
        src.to_path_buf()
    });
    let mut fmts = path_formats(&[&file.to_string_lossy()]);
    if file.extension().is_some_and(|x| x == "png") {
        match std::fs::read(&file) {
            Ok(b) => fmts.push((named(w!("PNG")), b)),
            Err(err) => crate::warn!("island: could not read the dragged image: {err}"),
        }
    }
    match dib(src) {
        Ok(b) => fmts.push((CF_DIB.0, b)),
        Err(err) => crate::warn!("island: could not decode the dragged image: {err}"),
    }
    Some(fmts)
}

/// First frame of an image file as 32-bit BGRA.
unsafe fn open_bgra(wic: &IWICImagingFactory, path: &Path) -> windows::core::Result<IWICFormatConverter> {
    let stream = wic.CreateStream()?;
    stream.InitializeFromFilename(&HSTRING::from(path), GENERIC_READ.0)?;
    let frame = wic.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?.GetFrame(0)?;
    let conv = wic.CreateFormatConverter()?;
    conv.Initialize(&frame, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
    Ok(conv)
}

/// Saved images are .png or .bmp, and most apps refuse a dropped .bmp: those are converted once into
/// the temp folder.
fn as_png(src: &Path) -> windows::core::Result<PathBuf> {
    if src.extension().is_some_and(|x| x == "png") {
        return Ok(src.to_path_buf());
    }
    let out = temp_png(src);
    if out.exists() {
        return Ok(out);
    }
    let part = out.with_extension("part");
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let img = open_bgra(&wic, src)?;
        let (mut w, mut h) = (0, 0);
        img.GetSize(&mut w, &mut h)?;
        let stream = wic.CreateStream()?;
        stream.InitializeFromFilename(&HSTRING::from(part.as_path()), GENERIC_WRITE.0)?;
        let enc = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        enc.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.ok_or(windows::core::Error::from(E_OUTOFMEMORY))?;
        frame.Initialize(None)?;
        frame.SetSize(w, h)?;
        let mut pf = GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut pf)?;
        frame.WriteSource(&img, std::ptr::null())?;
        frame.Commit()?;
        enc.Commit()?;
    }
    std::fs::rename(&part, &out)?;
    Ok(out)
}

/// CF_DIB bytes: a 40-byte header and bottom-up 32-bit rows. The format has no transparency, so
/// see-through pixels are blended onto white.
fn dib(src: &Path) -> windows::core::Result<Vec<u8>> {
    const HEAD: usize = 40;
    let (mut w, mut h) = (0u32, 0u32);
    let px = unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let img = open_bgra(&wic, src)?;
        img.GetSize(&mut w, &mut h)?;
        let mut px = vec![0u8; w as usize * h as usize * 4];
        img.CopyPixels(std::ptr::null(), w * 4, &mut px)?;
        px
    };
    let mut out = Vec::with_capacity(HEAD + px.len());
    for v in [HEAD as u32, w, h, 1 | 32 << 16, 0, px.len() as u32, 0, 0, 0, 0] {
        out.extend(v.to_le_bytes());
    }
    for row in px.chunks_exact(w as usize * 4).rev() {
        for p in row.chunks_exact(4) {
            let a = p[3] as u32;
            let on_white = |c: u8| ((c as u32 * a + 255 * (255 - a) + 127) / 255) as u8;
            out.extend([on_white(p[0]), on_white(p[1]), on_white(p[2]), 255]);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::{IShellItemArray, SHCreateShellItemArrayFromDataObject, SIGDN_FILESYSPATH};

    fn fmt(id: u16, tymed: i32) -> FORMATETC {
        FORMATETC { cfFormat: id, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: tymed as u32 }
    }

    fn entry(s: String, files: bool, img: bool) -> Entry {
        Entry { t: 0, files, s, size: 0, pin: false, img }
    }

    fn get(f: &Formats, id: u16) -> Option<&Vec<u8>> {
        f.iter().find(|(c, _)| *c == id).map(|(_, d)| d)
    }

    /// A 2 x 2 top-left red, rest blue 24-bit bitmap file.
    fn bmp_file(name: &str) -> PathBuf {
        let mut b = b"BM".to_vec();
        for v in [70u32, 0, 54, 40, 2, 2, 1 | 24 << 16, 0, 16, 0, 0, 0, 0] {
            b.extend(v.to_le_bytes());
        }
        b.extend([255, 0, 0, 255, 0, 0, 0, 0]); // bottom row first, padded to 4 bytes
        b.extend([0, 0, 255, 255, 0, 0, 0, 0]);
        let p = std::env::temp_dir().join(name);
        std::fs::write(&p, b).unwrap();
        p
    }

    #[test]
    fn the_shell_reads_dragged_files_from_two_folders() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let win = std::env::var("SystemRoot").unwrap();
            let want = [format!("{win}\\notepad.exe"), format!("{win}\\System32\\cmd.exe")];
            let f = file_formats(&entry(format!("{}\nC:\\gone\\nothing.txt", want.join("\n")), true, false)).unwrap();
            // Only the id list, as a Store app would read it.
            let ids = f.into_iter().filter(|(c, _)| *c == named(w!("Shell IDList Array"))).collect();
            let data: IDataObject = DragData { fmts: RefCell::new(ids) }.into();
            let items: IShellItemArray = SHCreateShellItemArrayFromDataObject(&data).unwrap();
            assert_eq!(items.GetCount().unwrap(), 2);
            for (i, w) in want.iter().enumerate() {
                let p = items.GetItemAt(i as u32).unwrap().GetDisplayName(SIGDN_FILESYSPATH).unwrap();
                assert!(p.to_string().unwrap().eq_ignore_ascii_case(w));
            }
        }
    }

    #[test]
    fn missing_files_are_not_dragged() {
        assert!(file_formats(&entry("C:\\gone\\nothing.txt".into(), true, false)).is_none());
        assert!(image_formats(&entry("C:\\gone\\nothing.png".into(), true, true)).is_none());
    }

    #[test]
    fn deleting_an_image_deletes_its_dragged_copy() {
        let src = img_dir().join("lumen-test-drop.bmp");
        let copy = temp_png(&src);
        std::fs::write(&copy, b"x").unwrap();
        drop_img(&entry(src.to_string_lossy().into_owned(), true, true));
        assert!(!copy.exists());
    }

    #[test]
    fn a_bitmap_is_dragged_as_png_and_pixels() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let src = bmp_file("lumen-test-drag.bmp");
        let out = std::env::temp_dir().join("Lumen-lumen-test-drag.png");
        let _ = std::fs::remove_file(&out);
        let f = image_formats(&entry(src.to_string_lossy().into_owned(), true, true)).unwrap();
        assert_eq!(get(&f, CF_HDROP.0), Some(&hdrop(&[&out.to_string_lossy()])));
        assert!(get(&f, named(w!("PNG"))).unwrap().starts_with(b"\x89PNG"));
        let d = get(&f, CF_DIB.0).unwrap();
        assert_eq!(d.len(), 40 + 16);
        assert_eq!(&d[40 + 8..40 + 12], [0, 0, 255, 255], "red stays top left, stored in the last row");
        for p in [src, out] {
            std::fs::remove_file(p).unwrap();
        }
    }

    #[test]
    fn text_is_dragged_in_every_form() {
        let f = text_formats(&entry("https://example.com/a".into(), false, false)).unwrap();
        for id in [CF_UNICODETEXT.0, CF_TEXT.0, named(w!("UniformResourceLocatorW"))] {
            assert!(get(&f, id).is_some(), "{id}");
        }
        assert!(get(&f, CF_HDROP.0).is_none(), "text must not land as a file");
        let f = text_formats(&entry("caf\u{e9} plan".into(), false, false)).unwrap();
        assert!(get(&f, CF_TEXT.0).unwrap().starts_with(b"caf"), "accents no longer drop the plain form");
        assert!(get(&f, named(w!("UniformResourceLocatorW"))).is_none());
    }

    #[test]
    fn drop_targets_can_store_their_own_format() {
        unsafe {
            let data: IDataObject = DragData { fmts: RefCell::new(vec![(CF_TEXT.0, b"hi\0".to_vec())]) }.into();
            let own = fmt(named(w!("DropDescription")), TYMED_HGLOBAL.0);
            assert_eq!(data.QueryGetData(&own), DV_E_FORMATETC);
            let medium = data.GetData(&fmt(CF_TEXT.0, TYMED_HGLOBAL.0)).unwrap();
            data.SetData(&own, &medium, true).unwrap();
            assert_eq!(data.QueryGetData(&own), S_OK);
            assert_eq!(data.QueryGetData(&fmt(CF_TEXT.0, 4)), DV_E_TYMED);
        }
    }
}
