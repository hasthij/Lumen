//! Software Direct2D rendering into a per-pixel-alpha layered window, plus DirectWrite
//! font handling for skin fonts.
//!
//! The clock redraws once a minute, so a software (WARP-free, CPU) DC render target is the
//! lightest option: no D3D device, no GPU driver DLLs, no swap chain held in memory.

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};

use windows::core::{w, Interface, Result, HSTRING};
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::UI::WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA};

use crate::rainmeter::skin::{Item, Rgba, Scene, TextStyle};

/// Side of the box text is laid out in: big enough that nothing ever wraps.
const LAYOUT_BOX: f32 = 16384.0;

/// One face of a font file loaded into its own collection, so we know exactly which file it is from.
struct FontFile {
    collection: IDWriteFontCollection1,
    family: String,
    weight: DWRITE_FONT_WEIGHT,
    style: DWRITE_FONT_STYLE,
    stretch: DWRITE_FONT_STRETCH,
    /// Lower-case names this font answers to: family, full, Win32 family, PostScript, file stem.
    names: Vec<String>,
}

pub struct Fonts {
    dwrite: IDWriteFactory5,
    system: IDWriteFontCollection,
    files: Vec<FontFile>,
    formats: HashMap<(String, u32, bool, u32), IDWriteTextFormat>,
    layouts: HashMap<String, IDWriteTextLayout>,
}

impl Fonts {
    pub fn new() -> Result<Self> {
        unsafe {
            let dwrite: IDWriteFactory5 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut system = None;
            let base: IDWriteFactory = dwrite.cast()?;
            base.GetSystemFontCollection(&mut system, false)?;
            let system = system.ok_or_else(windows::core::Error::empty)?;
            Ok(Self { dwrite, system, files: Vec::new(), formats: HashMap::new(), layouts: HashMap::new() })
        }
    }

    /// Loads every .ttf/.otf in `dir` (Rainmeter loads @Resources\Fonts automatically).
    /// Fonts are copied to a local cache first so OneDrive offloading or sync locks
    /// can never take the clock's fonts away.
    pub fn load_dir(&mut self, dir: &Path, cache: &Path) {
        self.files.clear();
        self.formats.clear();
        self.layouts.clear();
        let Ok(entries) = std::fs::read_dir(dir) else {
            crate::warn!("no fonts folder at {}", dir.display());
            return self.load_cached_only(cache);
        };
        let _ = std::fs::create_dir_all(cache);
        for entry in entries.flatten() {
            let src = entry.path();
            if !is_font(&src) {
                continue;
            }
            let dst = cache.join(entry.file_name());
            let fresh = match (std::fs::metadata(&src), std::fs::metadata(&dst)) {
                (Ok(a), Ok(b)) => a.len() == b.len() && a.modified().ok() <= b.modified().ok(),
                _ => false,
            };
            if !fresh {
                if let Err(e) = std::fs::copy(&src, &dst) {
                    crate::warn!("could not cache font {}: {e}", src.display());
                }
            }
            let path = if dst.exists() { dst } else { src };
            self.add_file(&path);
        }
    }

    fn load_cached_only(&mut self, cache: &Path) {
        let Ok(entries) = std::fs::read_dir(cache) else { return };
        for e in entries.flatten() {
            if is_font(&e.path()) {
                self.add_file(&e.path());
            }
        }
    }

    fn add_file(&mut self, path: &Path) {
        match unsafe { self.load_file(path) } {
            Ok(faces) => {
                for f in &faces {
                    crate::info!("font {} -> '{}' w{} ({})", path.display(), f.family, f.weight.0, f.names.join(" | "));
                }
                self.files.extend(faces);
            }
            Err(e) => crate::warn!("could not load font {}: {e}", path.display()),
        }
    }

    /// Every face in a font file; collections (.ttc) and variable fonts have several.
    unsafe fn load_file(&self, path: &Path) -> Result<Vec<FontFile>> {
        let file = self.dwrite.CreateFontFileReference(&HSTRING::from(path.as_os_str()), None)?;
        let builder: IDWriteFontSetBuilder1 = self.dwrite.CreateFontSetBuilder()?.cast()?;
        builder.AddFontFile(&file)?;
        let set = builder.CreateFontSet()?;
        let collection = self.dwrite.CreateFontCollectionFromFontSet(&set)?;
        let mut faces = Vec::new();
        for i in 0..collection.GetFontFamilyCount() {
            let family = collection.GetFontFamily(i)?;
            for j in 0..family.GetFontCount() {
                let font = family.GetFont(j)?;
                // Skip the bold and slanted faces DirectWrite makes up itself.
                if font.GetSimulations() == DWRITE_FONT_SIMULATIONS_NONE {
                    let stem = path.file_stem().filter(|_| faces.is_empty());
                    faces.push(Self::face(&collection, &family, &font, stem)?);
                }
            }
        }
        Ok(faces)
    }

    unsafe fn face(collection: &IDWriteFontCollection1, family: &IDWriteFontFamily, font: &IDWriteFont, stem: Option<&std::ffi::OsStr>) -> Result<FontFile> {
        let family_name = first_string(&family.GetFamilyNames()?).unwrap_or_default();

        let mut names = all_strings(&family.GetFamilyNames()?);
        for id in [
            DWRITE_INFORMATIONAL_STRING_FULL_NAME,
            DWRITE_INFORMATIONAL_STRING_WIN32_FAMILY_NAMES,
            DWRITE_INFORMATIONAL_STRING_POSTSCRIPT_NAME,
            DWRITE_INFORMATIONAL_STRING_TYPOGRAPHIC_FAMILY_NAMES,
        ] {
            let mut strings = None;
            let mut exists = BOOL(0);
            if font.GetInformationalStrings(id, &mut strings, &mut exists).is_ok() && exists.as_bool() {
                if let Some(s) = strings {
                    names.extend(all_strings(&s));
                }
            }
        }
        if let Some(stem) = stem {
            names.push(stem.to_string_lossy().into_owned());
        }
        let mut names: Vec<String> = names.into_iter().map(|n| n.trim().to_lowercase()).filter(|n| !n.is_empty()).collect();
        names.dedup();

        Ok(FontFile {
            collection: collection.clone(),
            family: family_name,
            weight: font.GetWeight(),
            style: font.GetStyle(),
            stretch: font.GetStretch(),
            names,
        })
    }

    /// A text format for a Rainmeter FontFace, matched the way Rainmeter users expect:
    /// skin font by family, then by any of its names or file name, then a system font,
    /// then Segoe UI.
    pub fn format(&mut self, style: &TextStyle) -> Result<IDWriteTextFormat> {
        let key = (style.face.to_lowercase(), style.weight, style.italic, style.size.to_bits());
        if let Some(f) = self.formats.get(&key) {
            return Ok(f.clone());
        }
        let face = key.0.as_str();
        let want_style = if style.italic { DWRITE_FONT_STYLE_ITALIC } else { DWRITE_FONT_STYLE_NORMAL };
        let want_weight = DWRITE_FONT_WEIGHT(style.weight as i32);

        let skin_font = self
            .files
            .iter()
            .filter(|f| f.family.to_lowercase() == face)
            // A family often comes as one file per weight.
            .min_by_key(|f| ((f.style != DWRITE_FONT_STYLE_NORMAL) != style.italic, (f.weight.0 - want_weight.0).abs()))
            .map(|f| (f, false))
            .or_else(|| self.files.iter().find(|f| f.names.iter().any(|n| n == face)).map(|f| (f, true)));

        let format = unsafe {
            match skin_font {
                Some((f, by_alias)) => {
                    // Matched by full name ("Hero Bold"): use that face's own weight/style
                    // unless the skin explicitly asks for something heavier or italic.
                    let weight = if by_alias && style.weight == 400 { f.weight } else { want_weight };
                    let fstyle = if by_alias && !style.italic { f.style } else { want_style };
                    self.dwrite.CreateTextFormat(
                        &HSTRING::from(&f.family),
                        &f.collection,
                        weight,
                        fstyle,
                        f.stretch,
                        style.size,
                        w!("en-us"),
                    )?
                }
                None => {
                    let mut index = 0;
                    let mut exists = BOOL(0);
                    let name = HSTRING::from(&style.face);
                    let _ = self.system.FindFamilyName(&name, &mut index, &mut exists);
                    let family = if exists.as_bool() {
                        name
                    } else {
                        crate::warn!("font '{}' not found, using Segoe UI", style.face);
                        HSTRING::from("Segoe UI")
                    };
                    self.dwrite.CreateTextFormat(
                        &family,
                        &self.system,
                        want_weight,
                        want_style,
                        DWRITE_FONT_STRETCH_NORMAL,
                        style.size,
                        w!("en-us"),
                    )?
                }
            }
        };
        unsafe { format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)? };
        self.formats.insert(key, format.clone());
        Ok(format)
    }

    pub fn layout(&mut self, text: &str, style: &TextStyle) -> Result<IDWriteTextLayout> {
        let key = format!("{}\u{1}{}|{}|{}|{}|{:?}", text, style.face, style.size, style.weight, style.italic, style.spacing);
        if let Some(l) = self.layouts.get(&key) {
            return Ok(l.clone());
        }
        if self.layouts.len() > 512 {
            self.layouts.clear();
        }
        let format = self.format(style)?;
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let layout = self.dwrite.CreateTextLayout(&wide, &format, LAYOUT_BOX, LAYOUT_BOX)?;
            if style.spacing != [0.0; 3] {
                let l1: IDWriteTextLayout1 = layout.cast()?;
                let range = DWRITE_TEXT_RANGE { startPosition: 0, length: wide.len() as u32 };
                l1.SetCharacterSpacing(style.spacing[0], style.spacing[1], style.spacing[2], range)?;
            }
            self.layouts.insert(key, layout.clone());
            Ok(layout)
        }
    }

    /// Pixel width and height of a string, as the String meter will draw it.
    pub fn measure(&mut self, text: &str, style: &TextStyle) -> (f32, f32) {
        let Ok(layout) = self.layout(text, style) else { return (0.0, 0.0) };
        let mut m = DWRITE_TEXT_METRICS::default();
        match unsafe { layout.GetMetrics(&mut m) } {
            Ok(()) => (m.widthIncludingTrailingWhitespace, m.height),
            Err(_) => (0.0, 0.0),
        }
    }

    /// Left, top, right and bottom of what a string really draws, from where its box starts.
    /// Glyphs of many skin fonts reach outside the box that `measure` reports.
    pub fn ink(&mut self, text: &str, style: &TextStyle) -> Option<[f32; 4]> {
        if text.trim().is_empty() {
            return None;
        }
        let over = unsafe { self.layout(text, style).ok()?.GetOverhangMetrics().ok()? };
        Some([-over.left, -over.top, LAYOUT_BOX + over.right, LAYOUT_BOX + over.bottom])
    }
}

/// When a picture file last changed. None for app icons and missing files.
pub fn picture_time(path: &str) -> Option<std::time::SystemTime> {
    if path.starts_with("icon:") {
        return None;
    }
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Pixel size of a picture file, remembered until the file changes. None if it can't be read.
pub fn picture_size(path: &str) -> Option<(f32, f32)> {
    type Known = HashMap<String, (std::time::SystemTime, Option<(f32, f32)>)>;
    thread_local! {
        static KNOWN: std::cell::RefCell<Known> = Default::default();
    }
    let modified = picture_time(path)?;
    if let Some(size) = KNOWN.with_borrow(|k| k.get(path).filter(|(at, _)| *at == modified).map(|(_, size)| *size)) {
        return size;
    }
    let read = || -> Result<(f32, f32)> {
        unsafe {
            let wic: IWICImagingFactory = windows::Win32::System::Com::CoCreateInstance(&CLSID_WICImagingFactory, None, windows::Win32::System::Com::CLSCTX_INPROC_SERVER)?;
            let decoder = wic.CreateDecoderFromFilename(&HSTRING::from(path), None, windows::Win32::Foundation::GENERIC_READ, WICDecodeMetadataCacheOnDemand)?;
            let (mut w, mut h) = (0u32, 0u32);
            decoder.GetFrame(0)?.GetSize(&mut w, &mut h)?;
            Ok((w as f32, h as f32))
        }
    };
    let size = match read() {
        Ok((w, h)) if w > 0.0 && h > 0.0 => Some((w, h)),
        Ok(_) => None,
        Err(e) => {
            crate::warn!("could not read the size of {path}: {e}");
            None
        }
    };
    KNOWN.with_borrow_mut(|k| k.insert(path.to_string(), (modified, size)));
    size
}

fn is_font(p: &Path) -> bool {
    matches!(p.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(), Some("ttf" | "otf" | "ttc"))
}

unsafe fn all_strings(s: &IDWriteLocalizedStrings) -> Vec<String> {
    (0..s.GetCount()).filter_map(|i| string_at(s, i)).collect()
}

unsafe fn first_string(s: &IDWriteLocalizedStrings) -> Option<String> {
    // Prefer en-us, fall back to the first entry.
    let mut index = 0;
    let mut exists = BOOL(0);
    let _ = s.FindLocaleName(w!("en-us"), &mut index, &mut exists);
    string_at(s, if exists.as_bool() { index } else { 0 })
}

unsafe fn string_at(s: &IDWriteLocalizedStrings, i: u32) -> Option<String> {
    let len = s.GetStringLength(i).ok()? as usize;
    let mut buf = vec![0u16; len + 1];
    s.GetString(i, &mut buf).ok()?;
    Some(String::from_utf16_lossy(&buf[..len]))
}

/// App icons kept after their surface is released. Fetching one again means starting the icon
/// helper process, which stalls the thread that draws.
const ICON_CACHE_MAX: usize = 12;
const ICON_PX: i32 = 96;

type IconCache = std::collections::VecDeque<(String, std::rc::Rc<crate::launcher::icons::Pixels>)>;

/// The cached icon of `app`, or the one `load` returns, which is then kept. The oldest one
/// makes room.
fn cached_icon(
    cache: &mut IconCache,
    app: &str,
    load: impl FnOnce() -> Option<crate::launcher::icons::Pixels>,
) -> Option<std::rc::Rc<crate::launcher::icons::Pixels>> {
    if let Some((_, pixels)) = cache.iter().find(|(name, _)| name == app) {
        return Some(pixels.clone());
    }
    let pixels = std::rc::Rc::new(load()?);
    if cache.len() >= ICON_CACHE_MAX {
        cache.pop_front();
    }
    cache.push_back((app.to_string(), pixels.clone()));
    Some(pixels)
}

thread_local! {
    static ICONS: std::cell::RefCell<IconCache> = const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
    static D2D_FACTORY: std::cell::OnceCell<ID2D1Factory> = const { std::cell::OnceCell::new() };
}

/// The calling thread's Direct2D factory. Every factory keeps a device and caches of its own
/// (a few MB), so all windows share one.
pub(crate) fn d2d_factory() -> Result<ID2D1Factory> {
    D2D_FACTORY.with(|cell| {
        if let Some(factory) = cell.get() {
            return Ok(factory.clone());
        }
        let factory: ID2D1Factory = unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        Ok(cell.get_or_init(|| factory).clone())
    })
}

/// A 32-bit premultiplied DIB that Direct2D draws into and UpdateLayeredWindow presents.
pub struct LayeredSurface {
    d2d: ID2D1Factory,
    target: Option<ID2D1DCRenderTarget>,
    dc: HDC,
    bitmap: HBITMAP,
    /// Decoded pictures (key: path and tint) and when their file was last changed, made for the
    /// current render target.
    images: HashMap<String, (Option<std::time::SystemTime>, Option<ID2D1Bitmap>)>,
    wic: Option<IWICImagingFactory>,
    bits: *mut u8,
    old: HGDIOBJ,
    width: u32,
    height: u32,
    /// Blurred picture of what is behind the window, spread over the whole scene.
    backdrop: Option<Backdrop>,
    backdrop_bmp: Option<ID2D1Bitmap>,
}

/// Opaque BGRA pixels that `Item::Glass` shows, stretched over the scene's size.
pub struct Backdrop {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

impl LayeredSurface {
    pub fn new() -> Result<Self> {
        let d2d = d2d_factory()?;
        let dc = unsafe { CreateCompatibleDC(None) };
        if dc.is_invalid() {
            return Err(windows::core::Error::from_win32());
        }
        Ok(Self { d2d, target: None, dc, bitmap: HBITMAP::default(), images: HashMap::new(), wic: None, bits: std::ptr::null_mut(), old: HGDIOBJ::default(), width: 0, height: 0, backdrop: None, backdrop_bmp: None })
    }

    fn ensure_size(&mut self, width: u32, height: u32) -> Result<()> {
        if width == self.width && height == self.height && !self.bitmap.is_invalid() {
            return Ok(());
        }
        unsafe {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    biHeight: -(height as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(self.dc, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
            let previous = SelectObject(self.dc, bitmap);
            if self.bitmap.is_invalid() {
                self.old = previous;
            } else {
                let _ = DeleteObject(self.bitmap);
            }
            self.bitmap = bitmap;
            self.bits = bits as *mut u8;
        }
        self.width = width;
        self.height = height;
        Ok(())
    }

    pub fn set_backdrop(&mut self, b: Option<Backdrop>) {
        self.backdrop = b;
        self.backdrop_bmp = None;
    }

    /// Gives back the backbuffer and the decoded pictures of a window that has been hidden.
    /// The next draw makes them again.
    pub fn release(&mut self) {
        self.target = None;
        self.images.clear();
        self.backdrop = None;
        self.backdrop_bmp = None;
        if !self.bitmap.is_invalid() {
            unsafe {
                SelectObject(self.dc, self.old);
                let _ = DeleteObject(self.bitmap);
            }
            self.bitmap = HBITMAP::default();
            self.bits = std::ptr::null_mut();
        }
        self.width = 0;
        self.height = 0;
    }

    fn target(&mut self) -> Result<ID2D1DCRenderTarget> {
        if let Some(t) = &self.target {
            return Ok(t.clone());
        }
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_GDI_COMPATIBLE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let t = unsafe { self.d2d.CreateDCRenderTarget(&props)? };
        self.target = Some(t.clone());
        Ok(t)
    }

    /// Draws `scene` (in skin pixels) at `scale` and shows it at `pos` (screen pixels)
    /// with the given window opacity.
    pub fn present(&mut self, hwnd: HWND, fonts: &mut Fonts, scene: &Scene, scale: f32, pos: POINT, alpha: u8) -> Result<()> {
        let (w, h) = physical_size(scene, scale);
        self.ensure_size(w, h)?;
        if let Err(e) = self.draw(fonts, scene, scale) {
            // Device or target trouble: drop the target and try once more from scratch.
            crate::warn!("draw failed ({e}), recreating render target");
            self.target = None;
            self.images.clear();
            self.backdrop_bmp = None;
            self.draw(fonts, scene, scale)?;
        }
        let size = SIZE { cx: self.width as i32, cy: self.height as i32 };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            UpdateLayeredWindow(hwnd, None, Some(&pos), Some(&size), self.dc, Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA)
        }
    }

    /// Renders without presenting and returns premultiplied BGRA rows (for snapshots).
    pub fn render_pixels(&mut self, fonts: &mut Fonts, scene: &Scene, scale: f32) -> Result<(u32, u32, Vec<u8>)> {
        let (w, h) = physical_size(scene, scale);
        self.ensure_size(w, h)?;
        self.draw(fonts, scene, scale)?;
        let _ = unsafe { windows::Win32::Graphics::Gdi::GdiFlush() };
        let len = (self.width * self.height * 4) as usize;
        let pixels = unsafe { std::slice::from_raw_parts(self.bits, len) }.to_vec();
        Ok((self.width, self.height, pixels))
    }

    /// A picture file as a Direct2D bitmap, multiplied by `tint`. Cached until the
    /// file changes; one that can't be read is remembered so it isn't retried every draw.
    unsafe fn image(&mut self, target: &ID2D1DCRenderTarget, path: &str, tint: &Rgba) -> Option<ID2D1Bitmap> {
        let key = format!("{path}|{:.2},{:.2},{:.2}", tint[0], tint[1], tint[2]);
        let changed = picture_time(path);
        if let Some((_, b)) = self.images.get(&key).filter(|(at, _)| *at == changed) {
            return b.clone();
        }
        if self.wic.is_none() {
            self.wic = windows::Win32::System::Com::CoCreateInstance(&CLSID_WICImagingFactory, None, windows::Win32::System::Com::CLSCTX_INPROC_SERVER).ok();
        }
        let bitmap = (|| -> Option<ID2D1Bitmap> {
            let wic = self.wic.as_ref()?;
            let (w, h, mut data);
            if let Some(app) = path.strip_prefix("icon:") {
                // "icon:<exe path or shell:AppsFolder\AppId>": the app's own shell icon.
                let p = ICONS.with(|c| cached_icon(&mut c.borrow_mut(), app, || crate::launcher::icon_helper::load(wic, app, ICON_PX)))?;
                (w, h, data) = (p.w, p.h, p.data.clone());
            } else {
                let decoder = wic.CreateDecoderFromFilename(&HSTRING::from(path), None, windows::Win32::Foundation::GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
                let frame = decoder.GetFrame(0).ok()?;
                let conv = wic.CreateFormatConverter().ok()?;
                conv.Initialize(&frame, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
                let (mut cw, mut ch) = (0u32, 0u32);
                conv.GetSize(&mut cw, &mut ch).ok()?;
                let mut buf = vec![0u8; (cw * ch * 4) as usize];
                conv.CopyPixels(std::ptr::null(), cw * 4, &mut buf).ok()?;
                (w, h, data) = (cw, ch, buf);
            }
            if tint[0] < 1.0 || tint[1] < 1.0 || tint[2] < 1.0 {
                for px in data.chunks_exact_mut(4) {
                    px[0] = (px[0] as f32 * tint[2]) as u8;
                    px[1] = (px[1] as f32 * tint[1]) as u8;
                    px[2] = (px[2] as f32 * tint[0]) as u8;
                }
            }
            let props = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
            };
            target.CreateBitmap(D2D_SIZE_U { width: w, height: h }, Some(data.as_ptr() as *const _), w * 4, &props).ok()
        })();
        if bitmap.is_none() {
            crate::warn!("could not load image {path}");
        }
        self.images.insert(key, (changed, bitmap.clone()));
        bitmap
    }

    fn draw(&mut self, fonts: &mut Fonts, scene: &Scene, scale: f32) -> Result<()> {
        let target = self.target()?;
        let rect = RECT { left: 0, top: 0, right: self.width as i32, bottom: self.height as i32 };
        unsafe {
            // Skin coordinates are 96-DPI pixels; Direct2D scales them to the display.
            target.SetDpi(96.0 * scale, 96.0 * scale);
            target.BindDC(self.dc, &rect)?;
            target.BeginDraw();
            target.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            target.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            let brush = target.CreateSolidColorBrush(&color(&[1.0; 4]), None)?;

            for item in &scene.items {
                match item {
                    Item::Text { text, style, color: c, x, y, stretch } => {
                        if let Ok(layout) = fonts.layout(text, style) {
                            brush.SetColor(&color(c));
                            // Horizontal stretch (TransformationMatrix) keeps the left edge in place.
                            if (*stretch - 1.0).abs() > f32::EPSILON {
                                target.SetTransform(&windows::Foundation::Numerics::Matrix3x2 { M11: *stretch, M12: 0.0, M21: 0.0, M22: 1.0, M31: *x * (1.0 - *stretch), M32: 0.0 });
                            }
                            target.DrawTextLayout(D2D_POINT_2F { x: *x, y: *y }, &layout, &brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
                            if (*stretch - 1.0).abs() > f32::EPSILON {
                                target.SetTransform(&windows::Foundation::Numerics::Matrix3x2::identity());
                            }
                        }
                    }
                    Item::Image { path, x, y, w, h, alpha, tint } => {
                        if let Some(bmp) = self.image(&target, path, tint) {
                            let size = bmp.GetSize();
                            let dw = if *w > 0.0 { *w } else { size.width };
                            let dh = if *h > 0.0 { *h } else if *w > 0.0 && size.width > 0.0 { *w * size.height / size.width } else { size.height };
                            let dest = D2D_RECT_F { left: *x, top: *y, right: x + dw, bottom: y + dh };
                            target.DrawBitmap(&bmp, Some(&dest), *alpha, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
                        }
                    }
                    Item::Glass { x, y, w, h, radius, alpha } => {
                        if self.backdrop_bmp.is_none() {
                            if let Some(b) = &self.backdrop {
                                let props = D2D1_BITMAP_PROPERTIES {
                                    pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                                    dpiX: 96.0,
                                    dpiY: 96.0,
                                };
                                self.backdrop_bmp = target.CreateBitmap(D2D_SIZE_U { width: b.w, height: b.h }, Some(b.px.as_ptr() as *const _), b.w * 4, &props).ok();
                            }
                        }
                        if let (Some(bmp), Some(b)) = (&self.backdrop_bmp, &self.backdrop) {
                            let bp = D2D1_BITMAP_BRUSH_PROPERTIES { extendModeX: D2D1_EXTEND_MODE_CLAMP, extendModeY: D2D1_EXTEND_MODE_CLAMP, interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_LINEAR };
                            let brp = D2D1_BRUSH_PROPERTIES {
                                opacity: *alpha,
                                transform: windows::Foundation::Numerics::Matrix3x2 { M11: scene.width as f32 / b.w as f32, M12: 0.0, M21: 0.0, M22: scene.height as f32 / b.h as f32, M31: 0.0, M32: 0.0 },
                            };
                            if let Ok(br) = target.CreateBitmapBrush(bmp, Some(&bp), Some(&brp)) {
                                let rr = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: *x, top: *y, right: x + w, bottom: y + h }, radiusX: *radius, radiusY: *radius };
                                target.FillRoundedRectangle(&rr, &br);
                            }
                        }
                    }
                    Item::GradFill { x, y, w, h, radius, ellipse, grad } => {
                        let stops: Vec<D2D1_GRADIENT_STOP> = grad.stops.iter().map(|(c, o)| D2D1_GRADIENT_STOP { position: o.clamp(0.0, 1.0), color: color(c) }).collect();
                        let Ok(col) = target.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP) else { continue };
                        let (cx, cy) = (x + w / 2.0, y + h / 2.0);
                        let br: Option<ID2D1Brush> = if grad.radial {
                            let p = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES { center: D2D_POINT_2F { x: cx, y: cy }, gradientOriginOffset: D2D_POINT_2F { x: 0.0, y: 0.0 }, radiusX: w / 2.0, radiusY: h / 2.0 };
                            target.CreateRadialGradientBrush(&p, None, &col).ok().map(Into::into)
                        } else {
                            let (s, c) = grad.angle.to_radians().sin_cos();
                            let half = (w * c.abs() + h * s.abs()) / 2.0;
                            let p = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: D2D_POINT_2F { x: cx - c * half, y: cy - s * half }, endPoint: D2D_POINT_2F { x: cx + c * half, y: cy + s * half } };
                            target.CreateLinearGradientBrush(&p, None, &col).ok().map(Into::into)
                        };
                        if let Some(br) = br {
                            if *ellipse {
                                target.FillEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx, y: cy }, radiusX: w / 2.0, radiusY: h / 2.0 }, &br);
                            } else {
                                let rr = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: *x, top: *y, right: x + w, bottom: y + h }, radiusX: *radius, radiusY: *radius };
                                target.FillRoundedRectangle(&rr, &br);
                            }
                        }
                    }
                    Item::Ellipse { cx, cy, rx, ry, fill, stroke, stroke_width } => {
                        let e = D2D1_ELLIPSE { point: D2D_POINT_2F { x: *cx, y: *cy }, radiusX: *rx, radiusY: *ry };
                        if fill[3] > 0.0 {
                            brush.SetColor(&color(fill));
                            target.FillEllipse(&e, &brush);
                        }
                        if stroke[3] > 0.0 && *stroke_width > 0.0 {
                            brush.SetColor(&color(stroke));
                            target.DrawEllipse(&e, &brush, *stroke_width, None);
                        }
                    }
                    Item::Line { x1, y1, x2, y2, stroke, stroke_width } => {
                        if stroke[3] > 0.0 && *stroke_width > 0.0 {
                            brush.SetColor(&color(stroke));
                            target.DrawLine(D2D_POINT_2F { x: *x1, y: *y1 }, D2D_POINT_2F { x: *x2, y: *y2 }, &brush, *stroke_width, None);
                        }
                    }
                    Item::Rect { x, y, w, h, radius, fill, stroke, stroke_width } => {
                        let r = D2D_RECT_F { left: *x, top: *y, right: x + w, bottom: y + h };
                        let rr = D2D1_ROUNDED_RECT { rect: r, radiusX: *radius, radiusY: *radius };
                        if fill[3] > 0.0 {
                            brush.SetColor(&color(fill));
                            target.FillRoundedRectangle(&rr, &brush);
                        }
                        if stroke[3] > 0.0 && *stroke_width > 0.0 {
                            brush.SetColor(&color(stroke));
                            target.DrawRoundedRectangle(&rr, &brush, *stroke_width, None);
                        }
                    }
                }
            }
            target.EndDraw(None, None)
        }
    }
}

impl Drop for LayeredSurface {
    fn drop(&mut self) {
        unsafe {
            if !self.bitmap.is_invalid() {
                SelectObject(self.dc, self.old);
                let _ = DeleteObject(self.bitmap);
            }
            let _ = DeleteDC(self.dc);
        }
    }
}

pub fn physical_size(scene: &Scene, scale: f32) -> (u32, u32) {
    ((scene.width as f32 * scale).ceil().max(1.0) as u32, (scene.height as f32 * scale).ceil().max(1.0) as u32)
}

fn color(c: &Rgba) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: c[0], g: c[1], b: c[2], a: c[3] }
}

/// Cache folder for a skin's fonts.
pub fn font_cache_dir(skin_root_name: &str) -> PathBuf {
    crate::log::dir().join("fonts").join(skin_root_name)
}

#[cfg(test)]
mod release_tests {
    use super::*;

    #[test]
    fn a_released_surface_draws_again() {
        let mut surface = LayeredSurface::new().expect("surface");
        surface.ensure_size(64, 32).expect("size");
        surface.release();
        assert_eq!((surface.width, surface.height), (0, 0));
        assert!(surface.bitmap.is_invalid() && surface.bits.is_null());
        surface.release();
        surface.ensure_size(64, 32).expect("size again");
        assert!(!surface.bitmap.is_invalid() && !surface.bits.is_null());
    }
}

#[cfg(test)]
mod factory_tests {
    use super::*;
    use windows::core::Interface;

    #[test]
    fn surfaces_on_one_thread_share_a_factory() {
        let a = LayeredSurface::new().expect("surface");
        let b = LayeredSurface::new().expect("surface");
        assert_eq!(a.d2d.as_raw(), b.d2d.as_raw());
    }
}

#[cfg(test)]
mod icon_cache_tests {
    use super::*;
    use crate::launcher::icons::Pixels;

    fn icon() -> Option<Pixels> {
        Some(Pixels { w: 1, h: 1, data: vec![0; 4] })
    }

    #[test]
    fn an_icon_is_loaded_once_and_the_oldest_makes_room() {
        let mut cache = IconCache::new();
        assert!(cached_icon(&mut cache, "a", icon).is_some());
        assert!(cached_icon(&mut cache, "a", || panic!("loaded twice")).is_some());
        assert!(cached_icon(&mut cache, "missing", || None).is_none());
        assert_eq!(cache.len(), 1, "a failed load is tried again");
        for i in 0..ICON_CACHE_MAX {
            assert!(cached_icon(&mut cache, &i.to_string(), icon).is_some());
        }
        assert_eq!(cache.len(), ICON_CACHE_MAX);
        assert!(!cache.iter().any(|(name, _)| name == "a"));
    }
}
