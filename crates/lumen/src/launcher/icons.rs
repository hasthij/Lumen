//! Shell icons loaded on a background thread.
//!
//! Asking Windows for a file's icon can take tens of milliseconds (shell extensions,
//! OneDrive, thumbnail handlers), so it must never happen on the thread that handles
//! typing. Rows show their type tile until the real icon arrives a moment later.
//! Ordinary files share one icon per extension, so most lookups are skipped entirely.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};

use windows::core::{Interface, HSTRING};
use windows::Win32::Foundation::{HWND, LPARAM, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HPALETTE};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

pub struct Pixels {
    pub w: u32,
    pub h: u32,
    /// Premultiplied BGRA rows.
    pub data: Vec<u8>,
}

pub struct IconLoader {
    tx: Sender<(String, String, i32)>,
    ready: Arc<Mutex<Vec<(String, Option<Pixels>)>>>,
    pending: HashSet<String>,
    /// Decoded icons survive the render target being released, so reopening is instant.
    cache: HashMap<String, Option<Arc<Pixels>>>,
}

/// The most bytes an icon may take and still be kept while the launcher is closed.
const KEPT_BYTES: usize = 64 * 64 * 4;

fn drop_large(cache: &mut HashMap<String, Option<Arc<Pixels>>>) {
    cache.retain(|_, pixels| pixels.as_ref().is_none_or(|p| p.data.len() <= KEPT_BYTES));
}

/// Cache key: one per extension for plain files, per item for apps, programs and folders
/// with their own icons.
pub fn key_for(target: &str) -> String {
    if target.starts_with("shell:") {
        return target.to_string();
    }
    let p = Path::new(target);
    let ext = p.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("exe" | "lnk" | "url" | "ico" | "appref-ms" | "msc" | "cpl" | "scr") => target.to_string(),
        Some(e) if !p.is_dir() => format!("ext:.{e}"),
        _ if target.len() <= 3 => target.to_string(), // drive roots have their own icons
        _ => "dir".to_string(),
    }
}

/// The same icon is kept once per size: small for the list, large for the preview.
pub fn sized_key(target: &str, px: i32) -> String {
    format!("{px}|{}", key_for(target))
}

impl IconLoader {
    pub fn start(notify: HWND, msg: u32) -> Self {
        let (tx, rx) = channel::<(String, String, i32)>();
        let ready = Arc::new(Mutex::new(Vec::new()));
        let out = ready.clone();
        let notify = notify.0 as isize;
        let _ = std::thread::Builder::new().name("lumen-icons".into()).spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            let wic: Option<IWICImagingFactory> = unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok() };
            while let Ok((key, target, px)) = rx.recv() {
                let pixels = wic.as_ref().and_then(|w| unsafe { super::icon_helper::load(w, &target, px) });
                if let Ok(mut r) = out.lock() {
                    r.push((key, pixels));
                }
                unsafe {
                    let _ = PostMessageW(HWND(notify as *mut _), msg, WPARAM(0), LPARAM(0));
                }
            }
        });
        Self { tx, ready, pending: HashSet::new(), cache: HashMap::new() }
    }

    /// The icon if it is loaded; otherwise queues it and returns None for now.
    pub fn get(&mut self, target: &str, px: i32) -> Option<Arc<Pixels>> {
        let key = sized_key(target, px);
        if let Some(p) = self.cache.get(&key) {
            return p.clone();
        }
        if self.pending.insert(key.clone()) {
            let _ = self.tx.send((key, target.to_string(), px));
        }
        None
    }

    /// Moves finished loads into the cache. Returns true if anything arrived.
    pub fn collect(&mut self) -> bool {
        let done: Vec<_> = self.ready.lock().map(|mut r| std::mem::take(&mut *r)).unwrap_or_default();
        let any = !done.is_empty();
        for (key, pixels) in done {
            self.pending.remove(&key);
            if self.cache.len() > 300 {
                self.cache.clear();
            }
            self.cache.insert(key, pixels.map(Arc::new));
        }
        any
    }

    /// Drops the large preview pictures of a closed launcher; the list icons stay, so it
    /// still reopens at once.
    pub fn drop_large(&mut self) {
        drop_large(&mut self.cache);
    }

    /// Icons were decoded for a different size (DPI change).
    pub fn clear(&mut self) {
        self.cache.clear();
    }
}

/// The largest size of the shape `w` by `h` that fits a square of `side`.
fn fit(w: u32, h: u32, side: u32) -> (u32, u32) {
    let longest = w.max(h).max(1);
    let part = |v: u32| (u64::from(v) * u64::from(side) / u64::from(longest)).max(1) as u32;
    (part(w), part(h))
}

pub unsafe fn load(wic: &IWICImagingFactory, target: &str, px: i32) -> Option<Pixels> {
    let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(target), None).ok()?;
    let factory: IShellItemImageFactory = item.cast().ok()?;
    // A picture file (a chat avatar) wants its picture; anything else wants its icon.
    let lower = target.to_lowercase();
    let flags = if [".png", ".jpg", ".jpeg", ".bmp"].iter().any(|e| lower.ends_with(e)) { SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK } else { SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK };
    let size = SIZE { cx: px, cy: px };
    // A broken or half downloaded picture has no thumbnail, but still has an icon.
    let hbm = factory.GetImage(size, flags).or_else(|_| factory.GetImage(size, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK)).ok()?;
    let result = (|| -> windows::core::Result<Pixels> {
        let bmp = wic.CreateBitmapFromHBITMAP(hbm, HPALETTE::default(), WICBitmapUseAlpha)?; // the shell's alpha is straight; the converter premultiplies
        let (mut bw, mut bh) = (0, 0);
        bmp.GetSize(&mut bw, &mut bh)?;
        // A wide or tall picture keeps its shape, centred on a clear square.
        let (w, h) = (px as u32, px as u32);
        let (sw, sh) = fit(bw, bh, w);
        let scaled = wic.CreateBitmapScaler()?;
        scaled.Initialize(&bmp, sw, sh, WICBitmapInterpolationModeHighQualityCubic)?;
        let conv = wic.CreateFormatConverter()?;
        conv.Initialize(&scaled, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let mut data = vec![0u8; (w * h * 4) as usize];
        let first = (((h - sh) / 2 * w + (w - sw) / 2) * 4) as usize;
        conv.CopyPixels(std::ptr::null(), w * 4, &mut data[first..])?;
        Ok(Pixels { w, h, data })
    })();
    let _ = DeleteObject(hbm);
    result.ok()
}

#[cfg(test)]
mod fit_tests {
    use super::fit;

    #[test]
    fn a_thumbnail_keeps_its_shape_inside_the_square() {
        assert_eq!(fit(192, 108, 96), (96, 54));
        assert_eq!(fit(108, 192, 96), (54, 96));
        assert_eq!(fit(32, 32, 96), (96, 96));
        assert_eq!(fit(4000, 1, 96), (96, 1));
    }
}

#[cfg(test)]
mod trim_tests {
    use super::*;

    #[test]
    fn closing_drops_only_the_large_pictures() {
        let icon = |side: u32| Some(Arc::new(Pixels { w: side, h: side, data: vec![0; (side * side * 4) as usize] }));
        let mut cache = HashMap::from([("small".to_string(), icon(40)), ("limit".to_string(), icon(64)), ("large".to_string(), icon(160)), ("missing".to_string(), None)]);
        drop_large(&mut cache);
        let mut kept: Vec<_> = cache.keys().map(String::as_str).collect();
        kept.sort_unstable();
        assert_eq!(kept, ["limit", "missing", "small"]);
    }
}
