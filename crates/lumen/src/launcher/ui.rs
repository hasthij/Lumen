//! Launcher drawing and layout. Coordinates are DIPs; Direct2D scales them to the monitor.

use std::collections::HashMap;

use windows::core::{w, Result, HSTRING};
use windows::Win32::Foundation::{BOOL, HWND};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

use super::editor::Editor;
use super::item::{Action, Icon, Item, Kind, MAX_SECONDARY};

pub const WIDTH: f32 = 720.0;
pub const SEARCH_H: f32 = 62.0;
const ROW_H: f32 = 50.0;
const HEADING_H: f32 = 28.0;
const LIST_PAD: f32 = 8.0;
/// The list takes 1 part of the width and the preview pane 0.8.
const LIST_W: f32 = WIDTH / 1.8;
const FOOTER_H: f32 = 40.0;
const EMPTY_H: f32 = 132.0;
const ICON: f32 = 32.0;
const RADIUS: f32 = 11.0;

const PANE_X: f32 = LIST_W + 1.0 + 20.0;
const PANE_W: f32 = WIDTH - 20.0 - PANE_X;
const PANE_PAD: f32 = 24.0;
const PANE_GAP: f32 = 10.0;
const PANE_ICON: f32 = 64.0;
const TITLE_LINE: f32 = 23.0;
const DETAIL_H: f32 = 18.0;
const ACTION_H: f32 = 34.0;

/// Text and surface strengths over the tint: each surface is one 4.5% step lighter.
const TEXT: f32 = 0.96;
const DIM: f32 = 0.66;
const LINE: f32 = 0.09;
const S1: f32 = 0.045;
const S2: f32 = 0.09;

/// Something the mouse can be over: a visible row, or an action in the preview pane
/// (0 = primary, then the secondary ones).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    Row(usize),
    Action(usize),
}

/// Where everything below the search box goes for the results on screen.
pub struct Layout {
    /// Top and heading of each visible row.
    rows: Vec<(f32, Option<&'static str>)>,
    /// Actions in the preview pane.
    actions: usize,
    /// Bottom of the list and pane, where the footer starts.
    bottom: f32,
    pub height: f32,
}

/// The heading item `i` sits under.
fn group(items: &[Item], i: usize) -> &'static str {
    match items[i].kind {
        _ if i == 0 => "Best match",
        Kind::Web => "Web",
        _ => "More results",
    }
}

fn heading(items: &[Item], i: usize) -> Option<&'static str> {
    let g = group(items, i);
    (i == 0 || group(items, i - 1) != g).then_some(g)
}

impl Layout {
    /// `rows` items are visible from `first`; `message` shows instead when there are none.
    pub fn new(items: &[Item], first: usize, rows: usize, selected: usize, message: bool) -> Self {
        let top = SEARCH_H + 1.0;
        let place = |first: usize| -> (Vec<(f32, Option<&'static str>)>, f32) {
            let mut y = top + LIST_PAD;
            let mut out = Vec::with_capacity(rows);
            for i in first..(first + rows).min(items.len()) {
                let h = heading(items, i);
                y += if h.is_some() { HEADING_H } else { 0.0 };
                out.push((y, h));
                y += ROW_H;
            }
            (out, y + LIST_PAD)
        };
        let (placed, end) = place(first);
        let actions = items.get(selected).map_or(0, |i| i.actions().count());
        if placed.is_empty() {
            let bottom = if message { top + EMPTY_H } else { SEARCH_H };
            return Self { rows: placed, actions: 0, bottom, height: bottom };
        }
        // Sized for the top of the list and the longest action list, so the window keeps its
        // height while the selection moves and the list scrolls.
        let most = items.iter().map(|i| i.actions().count()).max().unwrap_or(0) as f32;
        let pane = PANE_PAD * 2.0 + PANE_ICON + TITLE_LINE * 2.0 + DETAIL_H + PANE_GAP * 3.0 + most * ACTION_H;
        let bottom = end.max(place(0).1).max(top + pane);
        Self { rows: placed, actions, bottom, height: bottom + 1.0 + FOOTER_H }
    }

    fn action_rect(&self, i: usize) -> D2D_RECT_F {
        rect(PANE_X, self.bottom - PANE_PAD - (self.actions - i) as f32 * ACTION_H, PANE_W, ACTION_H)
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        let inside = |r: &D2D_RECT_F| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
        self.rows
            .iter()
            .position(|(top, _)| inside(&row_rect(*top)))
            .map(Hit::Row)
            .or_else(|| (0..self.actions).find(|&i| inside(&self.action_rect(i))).map(Hit::Action))
    }
}

fn row_rect(top: f32) -> D2D_RECT_F {
    rect(LIST_PAD, top, LIST_W - LIST_PAD * 2.0, ROW_H)
}

pub struct View<'a> {
    pub editor: &'a Editor,
    pub caret_on: bool,
    pub items: &'a [Item],
    pub first: usize,
    pub layout: Layout,
    pub selected: usize,
    pub hover: Option<Hit>,
    /// The secondary action Tab has moved to.
    pub button_focus: Option<usize>,
    /// Being clicked (mouse down, or the brief flash before an action runs).
    pub pressed: Option<Hit>,
    pub confirming: bool,
    pub chip: Option<&'a str>,
    pub message: Option<&'a str>,
    /// The keyword that runs commands, when that plugin is on.
    pub commands: Option<&'a str>,
    /// A Windows backdrop (Mica etc.) is behind the window.
    pub backdrop: bool,
    pub theme: crate::theme::Theme,
}

pub struct Renderer {
    d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
    loader: super::icons::IconLoader,
    target: Option<ID2D1HwndRenderTarget>,
    formats: HashMap<(u32, u32, bool), IDWriteTextFormat>,
    text_family: HSTRING,
    display_family: HSTRING,
    icon_family: HSTRING,
    /// D2D bitmaps for the current render target, made from the loader's pixels.
    bitmaps: HashMap<String, Option<ID2D1Bitmap>>,
    scale: f32,
    /// Horizontal scroll of the search text, so the caret stays visible.
    input_scroll: f32,
}

impl Renderer {
    pub fn new(hwnd: HWND, icon_msg: u32) -> Result<Self> {
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut sys = None;
            dwrite.GetSystemFontCollection(&mut sys, false)?;
            let has = |name: &str| {
                let mut i = 0;
                let mut e = BOOL(0);
                sys.as_ref().is_some_and(|c| c.FindFamilyName(&HSTRING::from(name), &mut i, &mut e).is_ok() && e.as_bool())
            };
            let pick = |a: &str, b: &str| HSTRING::from(if has(a) { a } else { b });
            Ok(Self {
                text_family: pick("Segoe UI Variable Text", "Segoe UI"),
                display_family: pick("Segoe UI Variable Display", "Segoe UI"),
                icon_family: pick("Segoe Fluent Icons", "Segoe MDL2 Assets"),
                d2d,
                dwrite,
                loader: super::icons::IconLoader::start(hwnd, icon_msg),
                target: None,
                formats: HashMap::new(),
                bitmaps: HashMap::new(),
                scale: 1.0,
                input_scroll: 0.0,
            })
        }
    }

    /// Frees the render target and icons (the launcher is hidden; memory goes back to Windows).
    pub fn release(&mut self) {
        self.target = None;
        self.bitmaps.clear();
    }

    fn format(&mut self, size: f32, weight: u32, kind: u8) -> Result<IDWriteTextFormat> {
        let key = (size.to_bits(), weight, kind == 2);
        let key = (key.0, key.1 + kind as u32 * 10000, key.2);
        if let Some(f) = self.formats.get(&key) {
            return Ok(f.clone());
        }
        let family = match kind {
            0 => &self.text_family,
            1 => &self.display_family,
            _ => &self.icon_family,
        };
        unsafe {
            let f = self.dwrite.CreateTextFormat(
                family,
                None,
                DWRITE_FONT_WEIGHT(weight as i32),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("en-us"),
            )?;
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            // Long paths and titles end in "…" instead of overflowing.
            let sign = self.dwrite.CreateEllipsisTrimmingSign(&f)?;
            let trimming = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
            f.SetTrimming(&trimming, &sign)?;
            self.formats.insert(key, f.clone());
            Ok(f)
        }
    }

    fn layout(&mut self, text: &str, size: f32, weight: u32, kind: u8, max_w: f32, h: f32) -> Result<IDWriteTextLayout> {
        let f = self.format(size, weight, kind)?;
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe { self.dwrite.CreateTextLayout(&wide, &f, max_w.max(1.0), h) }
    }

    fn target(&mut self, hwnd: HWND, scale: f32, px: (u32, u32)) -> Result<ID2D1HwndRenderTarget> {
        if self.scale != scale {
            self.target = None;
            self.bitmaps.clear();
            self.loader.clear();
            self.scale = scale;
        }
        if let Some(t) = &self.target {
            unsafe {
                let size = t.GetPixelSize();
                if size.width != px.0 || size.height != px.1 {
                    t.Resize(&D2D_SIZE_U { width: px.0, height: px.1 })?;
                }
            }
            return Ok(t.clone());
        }
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            // Software: no GPU device or driver DLLs loaded for a small, rarely-drawn window.
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0 * scale,
            dpiY: 96.0 * scale,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let hprops = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U { width: px.0, height: px.1 },
            presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
        };
        let t = unsafe { self.d2d.CreateHwndRenderTarget(&props, &hprops)? };
        self.target = Some(t.clone());
        Ok(t)
    }

    /// Draws into an off-screen bitmap and returns premultiplied BGRA rows (for tests).
    pub fn render_offscreen(&mut self, scale: f32, px: (u32, u32), v: &View) -> Result<Vec<u8>> {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Gdi::*;
        self.release();
        self.scale = scale;
        // Snapshots wait for icons so the picture is complete.
        for _ in 0..2 {
            for it in v.items.iter().skip(v.first).take(v.layout.rows.len()) {
                if let Icon::Shell(target) = &it.icon {
                    let _ = self.loader.get(target, (ICON * scale).round() as i32);
                }
            }
            if let Some(Icon::Shell(target)) = v.items.get(v.selected).map(|i| &i.icon) {
                let _ = self.loader.get(target, (PANE_ICON * scale).round() as i32);
            }
            std::thread::sleep(std::time::Duration::from_millis(400));
            self.loader.collect();
        }
        unsafe {
            let dc = CreateCompatibleDC(None);
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: px.0 as i32,
                    biHeight: -(px.1 as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
            let old = SelectObject(dc, bmp);
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0 * scale,
                dpiY: 96.0 * scale,
                usage: D2D1_RENDER_TARGET_USAGE_GDI_COMPATIBLE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let t = self.d2d.CreateDCRenderTarget(&props)?;
            t.BindDC(dc, &RECT { left: 0, top: 0, right: px.0 as i32, bottom: px.1 as i32 })?;
            let r = self.draw_into(&t, v);
            let _ = GdiFlush();
            let out = std::slice::from_raw_parts(bits as *const u8, (px.0 * px.1 * 4) as usize).to_vec();
            SelectObject(dc, old);
            let _ = DeleteObject(bmp);
            let _ = DeleteDC(dc);
            self.release();
            r.map(|_| out)
        }
    }

    pub fn draw(&mut self, hwnd: HWND, scale: f32, px: (u32, u32), v: &View) -> Result<()> {
        let t = self.target(hwnd, scale, px)?;
        let r = self.draw_into(&t, v);
        if let Err(e) = &r {
            if e.code() == windows::Win32::Foundation::D2DERR_RECREATE_TARGET {
                self.release();
            }
        }
        r
    }

    fn draw_into(&mut self, t: &ID2D1RenderTarget, v: &View) -> Result<()> {
        unsafe {
            t.BeginDraw();
            t.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            t.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));
            let brush = t.CreateSolidColorBrush(&rgba(1.0, 1.0, 1.0, 1.0), None)?;
            let fill = |c: D2D1_COLOR_F, r: D2D_RECT_F, radius: f32| {
                brush.SetColor(&c);
                t.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, &brush);
            };

            // Base: the theme tint over the backdrop, or solid when there is no backdrop.
            let [tr, tg, tb] = v.theme.tint;
            fill(rgba(tr, tg, tb, if v.backdrop { v.theme.strength } else { 0.98 }), rect(0.0, 0.0, WIDTH, v.layout.height + 2.0), 0.0);

            self.draw_search(t, &brush, v)?;

            if v.layout.height > SEARCH_H {
                fill(white(LINE), rect(0.0, SEARCH_H, WIDTH, 1.0), 0.0);
            }
            if v.layout.rows.is_empty() {
                if let Some(msg) = v.message {
                    self.draw_empty(t, &brush, msg)?;
                }
            }

            for (row, &(top, heading)) in v.layout.rows.iter().enumerate() {
                let i = v.first + row;
                let Some(item) = v.items.get(i) else { break };
                if let Some(h) = heading {
                    brush.SetColor(&white(DIM));
                    let l = self.layout(h, 12.0, 600, 0, LIST_W - 40.0, 16.0)?;
                    t.DrawTextLayout(pt(20.0, top - 20.0), &l, &brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
                }
                self.draw_row(t, &brush, v, row, top, item, i == v.selected)?;
            }

            if let Some(item) = v.items.get(v.selected).filter(|_| !v.layout.rows.is_empty()) {
                let bottom = v.layout.bottom;
                fill(white(LINE), rect(LIST_W, SEARCH_H + 1.0, 1.0, bottom - SEARCH_H - 1.0), 0.0);
                self.draw_pane(t, &brush, v, item)?;
                fill(white(LINE), rect(0.0, bottom, WIDTH, 1.0), 0.0);
                self.draw_footer(t, &brush, v, item, bottom + 1.0)?;
            }
            t.EndDraw(None, None)
        }
    }

    unsafe fn draw_search(&mut self, t: &ID2D1RenderTarget, brush: &ID2D1SolidColorBrush, v: &View) -> Result<()> {
        brush.SetColor(&white(DIM));
        let g = self.layout("\u{E721}", 18.0, 400, 2, 30.0, SEARCH_H)?;
        t.DrawTextLayout(pt(20.0, 0.0), &g, brush, D2D1_DRAW_TEXT_OPTIONS_NONE);

        let left = 54.0;
        let mut right = WIDTH - 20.0;
        if let Some(chip) = v.chip {
            let l = self.layout(chip, 12.0, 500, 0, 300.0, 24.0)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            l.GetMetrics(&mut m)?;
            let w = m.width + 20.0;
            let r = rect(right - w, (SEARCH_H - 24.0) / 2.0, w, 24.0);
            let [ar, ag, ab] = v.theme.accent;
            brush.SetColor(&rgba(ar, ag, ab, 0.2));
            t.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 12.0, radiusY: 12.0 }, brush);
            brush.SetColor(&rgba(ar, ag, ab, 1.0));
            t.DrawTextLayout(pt(r.left + 10.0, r.top), &l, brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
            right -= w + 12.0;
        }
        let avail = right - left;

        let text = v.editor.text();
        t.PushAxisAlignedClip(&rect(left - 2.0, 0.0, avail + 4.0, SEARCH_H), D2D1_ANTIALIAS_MODE_ALIASED);
        if text.is_empty() {
            brush.SetColor(&white(DIM));
            let hint = match v.commands {
                Some(k) => format!("Search apps, files or type {k} for commands"),
                None => "Search apps, files, settings and more".to_string(),
            };
            let l = self.layout(&hint, 20.0, 400, 1, avail, SEARCH_H)?;
            t.DrawTextLayout(pt(left, 0.0), &l, brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
            if v.caret_on {
                brush.SetColor(&rgba(1.0, 1.0, 1.0, 0.9));
                t.FillRectangle(&rect(left, 19.0, 1.5, 24.0), brush);
            }
        } else {
            let l = self.layout(&text, 20.0, 400, 1, 10_000.0, SEARCH_H)?;
            let x_at = |i: usize| -> f32 {
                let (mut x, mut y) = (0f32, 0f32);
                let mut m = DWRITE_HIT_TEST_METRICS::default();
                let _ = l.HitTestTextPosition(v.editor.utf16_index(i), false, &mut x, &mut y, &mut m);
                x
            };
            let caret_x = x_at(v.editor.caret);
            if caret_x - self.input_scroll > avail - 4.0 {
                self.input_scroll = caret_x - avail + 4.0;
            } else if caret_x < self.input_scroll {
                self.input_scroll = caret_x;
            }
            let ox = left - self.input_scroll;
            if let Some((a, b)) = v.editor.selection() {
                let (xa, xb) = (x_at(a), x_at(b));
                let [ar, ag, ab] = v.theme.accent;
                brush.SetColor(&rgba(ar, ag, ab, 0.4));
                t.FillRectangle(&rect(ox + xa, 17.0, xb - xa, 28.0), brush);
            }
            brush.SetColor(&white(TEXT));
            t.DrawTextLayout(pt(ox, 0.0), &l, brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
            if v.caret_on {
                t.FillRectangle(&rect(ox + caret_x, 19.0, 1.5, 24.0), brush);
            }
        }
        t.PopAxisAlignedClip();
        Ok(())
    }

    unsafe fn draw_empty(&mut self, t: &ID2D1RenderTarget, brush: &ID2D1SolidColorBrush, msg: &str) -> Result<()> {
        let top = SEARCH_H + 1.0 + LIST_PAD + 34.0;
        brush.SetColor(&white(DIM));
        for (text, size, kind, y, h) in [("\u{E721}", 24.0, 2, top, 24.0), (msg, 13.5, 0, top + 32.0, 20.0)] {
            let l = self.layout(text, size, 400, kind, WIDTH - 40.0, h)?;
            l.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            t.DrawTextLayout(pt(20.0, y), &l, brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
        }
        Ok(())
    }

    /// The item's own icon, or its glyph on a tile, in a square of `size` at (x, y).
    unsafe fn draw_icon(&mut self, t: &ID2D1RenderTarget, brush: &ID2D1SolidColorBrush, item: &Item, x: f32, y: f32, size: f32) -> Result<()> {
        let r = rect(x, y, size, size);
        let bitmap = match &item.icon {
            // The small icon stands in while the large one loads.
            Icon::Shell(target) => self.icon(t, target, size).or_else(|| self.icon(t, target, ICON)),
            _ => None,
        };
        if let Some(b) = bitmap {
            t.DrawBitmap(&b, Some(&r), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
            return Ok(());
        }
        brush.SetColor(&white(S2));
        t.FillRoundedRectangle(&round(r, RADIUS * 0.8), brush);
        let glyph = match item.icon {
            Icon::Custom(c) => c,
            _ => item.kind.glyph(),
        };
        brush.SetColor(&white(DIM));
        let l = self.layout(&glyph.to_string(), 18.0, 400, 2, size, size)?;
        l.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
        t.DrawTextLayout(pt(x, y), &l, brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
        Ok(())
    }

    unsafe fn draw_row(&mut self, t: &ID2D1RenderTarget, brush: &ID2D1SolidColorBrush, v: &View, row: usize, top: f32, item: &Item, selected: bool) -> Result<()> {
        let r = row_rect(top);
        if selected || v.hover == Some(Hit::Row(row)) {
            brush.SetColor(&white(if selected { S2 } else { S1 }));
            t.FillRoundedRectangle(&round(r, RADIUS), brush);
        }
        if selected {
            // Accent bar on the left edge of the selected row.
            let [ar, ag, ab] = v.theme.accent;
            brush.SetColor(&rgba(ar, ag, ab, 1.0));
            t.FillRoundedRectangle(&round(rect(r.left, top + ROW_H * 0.28, 3.0, ROW_H * 0.44), 1.5), brush);
        }
        self.draw_icon(t, brush, item, r.left + 12.0, top + (ROW_H - ICON) / 2.0, ICON)?;

        let l = self.layout(item.kind.tag(), 12.0, 400, 0, 200.0, 23.0)?;
        let mut m = DWRITE_TEXT_METRICS::default();
        l.GetMetrics(&mut m)?;
        let w = m.width + 18.0;
        let tag = rect(r.right - 12.0 - w, top + (ROW_H - 23.0) / 2.0, w, 23.0);
        brush.SetColor(&white(LINE));
        let line = D2D_RECT_F { left: tag.left + 0.5, top: tag.top + 0.5, right: tag.right - 0.5, bottom: tag.bottom - 0.5 };
        t.DrawRoundedRectangle(&round(line, 6.5), brush, 1.0, None);
        brush.SetColor(&white(DIM));
        t.DrawTextLayout(pt(tag.left + 9.0, tag.top), &l, brush, D2D1_DRAW_TEXT_OPTIONS_NONE);

        let text_left = r.left + 12.0 + ICON + 14.0;
        let max_w = tag.left - 14.0 - text_left;
        let confirming = selected && v.confirming;
        let sub = if confirming { CONFIRM } else { item.subtitle.as_str() };
        brush.SetColor(&if confirming { WARN } else { white(TEXT) });
        let title = self.layout(&item.title, 13.5, 600, 0, max_w, 20.0)?;
        // Without a subtitle the name sits in the middle of the row.
        let title_y = if sub.is_empty() { top + (ROW_H - 20.0) / 2.0 } else { top + 6.0 };
        t.DrawTextLayout(pt(text_left, title_y), &title, brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
        if !sub.is_empty() {
            brush.SetColor(&if confirming { WARN } else { white(DIM) });
            let sub = self.layout(sub, 12.0, 400, 0, max_w, 18.0)?;
            t.DrawTextLayout(pt(text_left, top + 26.0), &sub, brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
        }
        Ok(())
    }

    /// The selected result, large, with everything that can be done with it.
    unsafe fn draw_pane(&mut self, t: &ID2D1RenderTarget, brush: &ID2D1SolidColorBrush, v: &View, item: &Item) -> Result<()> {
        let mut y = SEARCH_H + 1.0 + PANE_PAD;
        self.draw_icon(t, brush, item, PANE_X + (PANE_W - PANE_ICON) / 2.0, y, PANE_ICON)?;
        y += PANE_ICON + PANE_GAP;

        let title = self.layout(&item.title, 20.0, 600, 1, PANE_W, TITLE_LINE * 2.0)?;
        title.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
        title.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
        title.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
        title.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, TITLE_LINE, TITLE_LINE * 0.8)?;
        let mut m = DWRITE_TEXT_METRICS::default();
        title.GetMetrics(&mut m)?;
        brush.SetColor(&white(TEXT));
        t.DrawTextLayout(pt(PANE_X, y), &title, brush, D2D1_DRAW_TEXT_OPTIONS_CLIP);
        y += m.height.min(TITLE_LINE * 2.0) + PANE_GAP;

        let detail = if v.confirming { CONFIRM.to_string() } else { item.detail() };
        brush.SetColor(&if v.confirming { WARN } else { white(DIM) });
        let l = self.layout(&detail, 12.0, 400, 0, PANE_W, DETAIL_H)?;
        l.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
        t.DrawTextLayout(pt(PANE_X, y), &l, brush, D2D1_DRAW_TEXT_OPTIONS_NONE);

        let current = v.button_focus.map_or(0, |b| b + 1);
        let [ar, ag, ab] = v.theme.accent;
        for (i, action) in item.actions().enumerate() {
            let r = v.layout.action_rect(i);
            let pressed = v.pressed == Some(Hit::Action(i));
            if pressed {
                brush.SetColor(&rgba(ar, ag, ab, 0.4));
                t.FillRoundedRectangle(&round(r, RADIUS), brush);
            } else if i == current || v.hover == Some(Hit::Action(i)) {
                brush.SetColor(&white(S1));
                t.FillRoundedRectangle(&round(r, RADIUS), brush);
            }
            if v.button_focus.is_some() && i == current {
                // Reached with Tab: a clear ring, as Enter now runs this instead.
                brush.SetColor(&rgba(ar, ag, ab, 1.0));
                let ring = D2D_RECT_F { left: r.left + 0.5, top: r.top + 0.5, right: r.right - 0.5, bottom: r.bottom - 0.5 };
                t.DrawRoundedRectangle(&round(ring, RADIUS - 0.5), brush, 1.0, None);
            }
            brush.SetColor(&white(TEXT));
            let glyph = match action {
                Action::Open { .. } if matches!(item.kind, Kind::Folder | Kind::File) => Kind::Folder.glyph(),
                Action::Open { .. } | Action::SwitchTo(_) => Kind::Window.glyph(),
                a => a.glyph(),
            };
            let g = self.layout(&glyph.to_string(), 16.0, 400, 2, 16.0, ACTION_H)?;
            t.DrawTextLayout(pt(r.left + 10.0, r.top), &g, brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
            let l = self.layout(item.action_label(action), 13.5, 400, 0, PANE_W - 47.0, ACTION_H)?;
            t.DrawTextLayout(pt(r.left + 37.0, r.top), &l, brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
        }
        Ok(())
    }

    unsafe fn draw_footer(&mut self, t: &ID2D1RenderTarget, brush: &ID2D1SolidColorBrush, v: &View, item: &Item, top: f32) -> Result<()> {
        let mut hints: Vec<(&str, &str)> = vec![("Enter", if v.confirming { "Confirm" } else { item.action_label(&item.primary) })];
        for a in item.secondary.iter().take(MAX_SECONDARY) {
            let label = if matches!(a, Action::RunAsAdmin { .. }) { "As administrator" } else { item.action_label(a) };
            hints.push((a.shortcut(), label));
        }
        if let Some(k) = v.commands {
            hints.push((k, "Commands"));
        }
        let mut x = 18.0;
        for (key, label) in hints {
            let kl = self.layout(key, 11.0, 600, 0, 300.0, 21.0)?;
            let ll = self.layout(label, 12.0, 400, 0, 300.0, FOOTER_H)?;
            let (mut km, mut lm) = (DWRITE_TEXT_METRICS::default(), DWRITE_TEXT_METRICS::default());
            kl.GetMetrics(&mut km)?;
            ll.GetMetrics(&mut lm)?;
            let kw = km.width + 14.0;
            // Only whole hints: whatever does not fit is left out.
            if x + kw + 6.0 + lm.width > WIDTH - 18.0 {
                break;
            }
            brush.SetColor(&white(S2));
            t.FillRoundedRectangle(&round(rect(x, top + (FOOTER_H - 21.0) / 2.0, kw, 21.0), 5.0), brush);
            brush.SetColor(&white(TEXT));
            t.DrawTextLayout(pt(x + 7.0, top + (FOOTER_H - 21.0) / 2.0), &kl, brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
            x += kw + 6.0;
            brush.SetColor(&white(DIM));
            t.DrawTextLayout(pt(x, top), &ll, brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
            x += lm.width + 16.0;
        }
        Ok(())
    }

    /// Shell icon as a bitmap if it has been loaded; otherwise asks the icon thread for it.
    unsafe fn icon(&mut self, t: &ID2D1RenderTarget, target: &str, size: f32) -> Option<ID2D1Bitmap> {
        let px = (size * self.scale).round() as i32;
        let key = super::icons::sized_key(target, px);
        if let Some(b) = self.bitmaps.get(&key) {
            return b.clone();
        }
        let pixels = self.loader.get(target, px)?;
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let size = D2D_SIZE_U { width: pixels.w, height: pixels.h };
        let bitmap = t.CreateBitmap(size, Some(pixels.data.as_ptr() as *const _), pixels.w * 4, &props).ok();
        self.bitmaps.insert(key, bitmap.clone());
        bitmap
    }

    /// Picks up icons the background thread finished. Returns true if a redraw is needed.
    pub fn icons_arrived(&mut self) -> bool {
        self.loader.collect()
    }
}

const CONFIRM: &str = "Press again to confirm";
const WARN: D2D1_COLOR_F = D2D1_COLOR_F { r: 0.96, g: 0.58, b: 0.58, a: 1.0 };

fn white(a: f32) -> D2D1_COLOR_F {
    rgba(1.0, 1.0, 1.0, a)
}

fn round(rect: D2D_RECT_F, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT { rect, radiusX: radius, radiusY: radius }
}

fn rgba(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }
}

fn pt(x: f32, y: f32) -> D2D_POINT_2F {
    D2D_POINT_2F { x, y }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `n` apps with two extra actions each; the item at `web` is the web search row.
    fn items(n: usize, web: Option<usize>) -> Vec<Item> {
        (0..n)
            .map(|i| {
                let kind = if web == Some(i) { Kind::Web } else { Kind::App };
                let item = Item::new(kind, format!("Item {i}"), "", Action::open("x"));
                if kind == Kind::App { item.with(Action::ShowInFolder("x".into())).with(Action::Copy("x".into())) } else { item }
            })
            .collect()
    }

    #[test]
    fn headings_mark_where_a_group_starts() {
        let list = items(8, Some(5));
        let names = |first| Layout::new(&list, first, 6, first, false).rows.iter().map(|r| r.1).collect::<Vec<_>>();
        assert_eq!(names(0), [Some("Best match"), Some("More results"), None, None, None, Some("Web")]);
        assert_eq!(names(2), [None, None, None, Some("Web"), Some("More results"), None]);
    }

    #[test]
    fn window_keeps_its_height_while_moving_through_results() {
        let list = items(20, Some(5));
        let h = Layout::new(&list, 0, 6, 0, false).height;
        for first in 0..14 {
            for selected in first..first + 6 {
                assert_eq!(Layout::new(&list, first, 6, selected, false).height, h, "first {first} selected {selected}");
            }
        }
    }

    #[test]
    fn hit_testing_follows_what_is_drawn() {
        let list = items(6, Some(5));
        let l = Layout::new(&list, 0, 6, 0, false);
        for (i, (top, _)) in l.rows.iter().enumerate() {
            assert_eq!(l.hit(100.0, top + 1.0), Some(Hit::Row(i)));
        }
        assert_eq!(l.hit(100.0, l.rows[1].0 - 5.0), None, "a heading is not a row");
        for i in 0..3 {
            let r = l.action_rect(i);
            assert_eq!(l.hit(r.left + 5.0, r.top + 5.0), Some(Hit::Action(i)));
        }
        assert_eq!(l.hit(LIST_W + 5.0, l.rows[0].0 + 5.0), None);
        // The web row has one action, still at the bottom of the pane.
        let web = Layout::new(&list, 0, 6, 5, false);
        assert_eq!(web.action_rect(0).bottom, l.action_rect(2).bottom);
    }

    #[test]
    fn few_results_still_fit_the_preview() {
        let list = items(1, None);
        let l = Layout::new(&list, 0, 1, 0, false);
        let text_end = SEARCH_H + 1.0 + PANE_PAD + PANE_ICON + PANE_GAP * 2.0 + TITLE_LINE * 2.0 + DETAIL_H;
        assert!(l.action_rect(0).top >= text_end);
    }

    #[test]
    fn nothing_to_show_is_only_the_search_box() {
        assert_eq!(Layout::new(&[], 0, 0, 0, false).height, SEARCH_H);
        assert_eq!(Layout::new(&[], 0, 0, 0, true).height, SEARCH_H + 1.0 + EMPTY_H);
        assert_eq!(Layout::new(&[], 0, 0, 0, true).hit(100.0, 100.0), None);
    }
}
