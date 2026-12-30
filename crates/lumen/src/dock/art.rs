//! Everything the Dock draws itself: the glass, the built-in icons, the clock and labels. Sizes are in pixels at rest; the renderer adds the scale.

use windows::core::{w, Interface, Result, HSTRING, PCWSTR};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Globalization::{GetDateFormatEx, GetTimeFormatEx, ENUM_DATE_FORMATS_FLAGS, TIME_NOSECONDS};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

use super::render::Style;
use crate::launcher::icons::Pixels;

const WHITE: [f32; 3] = [1.0, 1.0, 1.0];
const FOLDER_PANEL: [f32; 3] = [0.09, 0.09, 0.10];
const FOLDER_PANEL_ALPHA: f32 = 0.92;
const TILE_TOP: [f32; 3] = [0.30, 0.31, 0.34];
const TILE_BOTTOM: [f32; 3] = [0.17, 0.175, 0.195];

pub struct Art {
    write: IDWriteFactory,
    round: ID2D1StrokeStyle,
}

impl Art {
    pub fn new(d2d: ID2D1Factory) -> Result<Self> {
        unsafe {
            Ok(Self { write: DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?, round: round_stroke(&d2d)? })
        }
    }

    fn text(&self, text: &str, size: f32, weight: DWRITE_FONT_WEIGHT) -> Result<(IDWriteTextLayout, f32, f32)> {
        unsafe {
            let family = if size >= 20.0 { w!("Segoe UI Variable Display") } else { w!("Segoe UI Variable Text") };
            let format = self.write.CreateTextFormat(family, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!(""))?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            let layout = self.write.CreateTextLayout(HSTRING::from(text).as_wide(), &format, 4096.0, 256.0)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m)?;
            Ok((layout, m.width, m.height))
        }
    }

    /// Text size and bubble size of a label: (width, height) in pixels.
    pub fn label_size(&self, text: &str, scale: f32) -> Result<(i32, i32)> {
        let (_, w, h) = self.text(text, LABEL_TEXT * scale, DWRITE_FONT_WEIGHT_NORMAL)?;
        Ok(((w + 2.0 * LABEL_PAD_X * scale).ceil() as i32, (h + 2.0 * LABEL_PAD_Y * scale).ceil() as i32))
    }
}

const LABEL_TEXT: f32 = 13.0;
const LABEL_PAD_X: f32 = 11.0;
const LABEL_PAD_Y: f32 = 5.0;
const CAPTION_TEXT: f32 = 13.0;
/// The blue dot before the name of a new app, in logical pixels.
const NEW_DOT_STEP: f32 = 12.0;
const NEW_DOT_RADIUS: f32 = 3.5;
const NEW_BLUE: [f32; 3] = [0.20, 0.62, 1.0];

unsafe fn round_stroke(factory: &ID2D1Factory) -> Result<ID2D1StrokeStyle> {
    let props = D2D1_STROKE_STYLE_PROPERTIES { startCap: D2D1_CAP_STYLE_ROUND, endCap: D2D1_CAP_STYLE_ROUND, dashCap: D2D1_CAP_STYLE_ROUND, lineJoin: D2D1_LINE_JOIN_ROUND, miterLimit: 1.0, ..Default::default() };
    factory.CreateStrokeStyle(&props, None)
}

/// The local time and date as this user's Windows writes them: ("8:40", "AM", "Tue, 29 Dec").
pub fn clock_text() -> (String, String, String) {
    let mut buf = [0u16; 64];
    let time = unsafe {
        let n = GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, None, None, Some(&mut buf));
        String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize])
    };
    let date = unsafe {
        let n = GetDateFormatEx(PCWSTR::null(), ENUM_DATE_FORMATS_FLAGS(0), None, w!("ddd, d MMM"), Some(&mut buf), PCWSTR::null());
        String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize])
    };
    let (time, half) = split_time(&time);
    (time, half, date)
}

/// "8:40 AM" -> ("8:40", "AM"); a 24-hour time has no second part.
fn split_time(time: &str) -> (String, String) {
    match time.rsplit_once([' ', '\u{202f}', '\u{a0}']) {
        Some((t, half)) if t.contains(|c: char| c.is_ascii_digit()) => (t.to_string(), half.to_string()),
        _ => (time.to_string(), String::new()),
    }
}

pub struct Pen<'a> {
    dc: &'a ID2D1DeviceContext,
    art: &'a Art,
}

fn color(c: [f32; 3], a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: c[0], g: c[1], b: c[2], a }
}

fn at(x: f32, y: f32) -> D2D_POINT_2F {
    D2D_POINT_2F { x, y }
}

fn rounded(x: f32, y: f32, w: f32, h: f32, r: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }, radiusX: r, radiusY: r }
}

impl<'a> Pen<'a> {
    pub fn new(dc: &'a ID2D1DeviceContext, art: &'a Art) -> Self {
        Self { dc, art }
    }

    fn solid(&self, c: [f32; 3], a: f32) -> Result<ID2D1SolidColorBrush> {
        unsafe { self.dc.CreateSolidColorBrush(&color(c, a), None) }
    }

    fn gradient(&self, from: (f32, f32), to: (f32, f32), stops: &[(f32, [f32; 3], f32)]) -> Result<ID2D1LinearGradientBrush> {
        let stops: Vec<_> = stops.iter().map(|&(position, c, a)| D2D1_GRADIENT_STOP { position, color: color(c, a) }).collect();
        unsafe {
            let rt: ID2D1RenderTarget = self.dc.cast()?;
            let list = rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
            self.dc.CreateLinearGradientBrush(&D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: at(from.0, from.1), endPoint: at(to.0, to.1) }, None, &list)
        }
    }

    fn line(&self, pts: &[(f32, f32)], c: [f32; 3], a: f32, width: f32) -> Result<()> {
        let b = self.solid(c, a)?;
        unsafe {
            for p in pts.windows(2) {
                self.dc.DrawLine(at(p[0].0, p[0].1), at(p[1].0, p[1].1), &b, width, &self.art.round);
            }
        }
        Ok(())
    }

    fn circle(&self, x: f32, y: f32, r: f32, c: [f32; 3], a: f32) -> Result<()> {
        unsafe {
            self.dc.FillEllipse(&D2D1_ELLIPSE { point: at(x, y), radiusX: r, radiusY: r }, &self.solid(c, a)?);
        }
        Ok(())
    }

    // ---- Panel ---------------------------------------------------------------------------

    pub fn dot(&self, side: f32, ink: [f32; 3]) -> Result<()> {
        self.circle(side / 2.0, side / 2.0, side / 2.0 - 0.5, ink, 1.0)
    }

    /// The tint and its thin light edge.
    pub fn glass(&self, side: f32, s: &Style) -> Result<()> {
        let alpha = if s.blur { s.opacity } else { 0.5 + s.opacity / 2.0 };
        unsafe {
            self.dc.FillRoundedRectangle(&rounded(0.0, 0.0, side, side, s.radius), &self.solid(s.tint, alpha)?);
            let w = s.scale.max(1.0).round();
            self.dc.DrawRoundedRectangle(&rounded(w / 2.0, w / 2.0, side - w, side - w, s.radius - w / 2.0), &self.solid(WHITE, 0.16)?, w, None);
        }
        Ok(())
    }

    /// A soft shadow around (never under) a rounded panel that starts `reach` in.
    pub fn shadow(&self, side: f32, reach: f32, radius: f32) -> Result<()> {
        const STRENGTH: f32 = 0.30;
        let n = side as usize;
        let half = side / 2.0 - reach;
        let mut data = vec![0u8; n * n * 4];
        for (i, px) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            // Distance from the panel's rounded edge.
            let (x, y) = ((i % n) as f32 + 0.5 - side / 2.0, (i / n) as f32 + 0.5 - side / 2.0);
            let (qx, qy) = (x.abs() - half + radius, y.abs() - half + radius);
            let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius;
            let fall = (1.0 - d.max(0.0) / reach).clamp(0.0, 1.0);
            px[3] = (fall * fall * STRENGTH * d.clamp(0.0, 1.0) * 255.0) as u8;
        }
        self.pixels(&Pixels { w: n as u32, h: n as u32, data }, side, side)
    }

    pub fn separator(&self, w: f32, h: f32, upright: bool, ink: [f32; 3]) -> Result<()> {
        let line = if upright { rounded((w / 2.0).floor(), h * 0.1, 1.0, h * 0.8, 0.0) } else { rounded(w * 0.1, (h / 2.0).floor(), w * 0.8, 1.0, 0.0) };
        unsafe { self.dc.FillRectangle(&line.rect, &self.solid(ink, 0.28)?) };
        Ok(())
    }

    pub fn label(&self, text: &str, w: f32, h: f32, scale: f32) -> Result<()> {
        let (layout, tw, th) = self.art.text(text, LABEL_TEXT * scale, DWRITE_FONT_WEIGHT_NORMAL)?;
        unsafe {
            let r = 7.0 * scale;
            self.dc.FillRoundedRectangle(&rounded(0.0, 0.0, w, h, r), &self.solid([0.13, 0.13, 0.14], 0.94)?);
            self.dc.DrawRoundedRectangle(&rounded(0.5, 0.5, w - 1.0, h - 1.0, r - 0.5), &self.solid(WHITE, 0.14)?, 1.0, None);
            self.dc.DrawTextLayout(at(((w - tw) / 2.0).round(), ((h - th) / 2.0).round()), &layout, &self.solid(WHITE, 0.96)?, D2D1_DRAW_TEXT_OPTIONS_NONE);
        }
        Ok(())
    }

    // ---- Icons ---------------------------------------------------------------------------

    pub fn pixels(&self, p: &Pixels, w: f32, h: f32) -> Result<()> {
        unsafe {
            let props = D2D1_BITMAP_PROPERTIES { pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED }, dpiX: 96.0, dpiY: 96.0 };
            let rt: ID2D1RenderTarget = self.dc.cast()?;
            let bmp = rt.CreateBitmap(D2D_SIZE_U { width: p.w, height: p.h }, Some(p.data.as_ptr() as *const _), p.w * 4, &props)?;
            let to = D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h };
            self.dc.DrawBitmap(&bmp, Some(&to), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
        }
        Ok(())
    }

    /// A minimized window of its own: a small window with its app's icon on the corner, so it
    /// is not mistaken for a second copy of the app.
    pub fn window_tile(&self, icon: &Pixels, side: f32) -> Result<()> {
        let (x, y, w, h) = (side * 0.06, side * 0.14, side * 0.88, side * 0.68);
        let (r, bar) = (side * 0.07, side * 0.14);
        let fill = self.gradient((0.0, y), (0.0, y + h), &[(0.0, TILE_TOP, 1.0), (1.0, TILE_BOTTOM, 1.0)])?;
        unsafe {
            self.dc.FillRoundedRectangle(&rounded(x, y, w, h, r), &fill);
            self.dc.DrawRoundedRectangle(&rounded(x + 0.5, y + 0.5, w - 1.0, h - 1.0, r), &self.solid(WHITE, 0.28)?, 1.0, None);
        }
        for (i, light) in [[1.0, 0.37, 0.34], [1.0, 0.74, 0.18], [0.16, 0.78, 0.25]].into_iter().enumerate() {
            self.circle(x + bar * 0.55 + i as f32 * bar * 0.55, y + bar * 0.55, side * 0.028, light, 1.0)?;
        }
        let badge = side * 0.56;
        unsafe {
            let mut old = Matrix3x2::default();
            self.dc.GetTransform(&mut old);
            let moved = Matrix3x2 { M31: old.M31 + (side - badge) * old.M11, M32: old.M32 + (side - badge) * old.M22, ..old };
            self.dc.SetTransform(&moved);
            let drawn = self.pixels(icon, badge, badge);
            self.dc.SetTransform(&old);
            drawn
        }
    }

    /// The dark tile behind the built-in icons. Returns its box: (offset, size).
    fn tile(&self, side: f32) -> Result<(f32, f32)> {
        self.tile_of(side, TILE_TOP, TILE_BOTTOM, 0.12)
    }

    /// A rounded tile shaded from `top` to `bottom`, with a light rim `rim` opaque.
    fn tile_of(&self, side: f32, top: [f32; 3], bottom: [f32; 3], rim: f32) -> Result<(f32, f32)> {
        let inset = side * 0.05;
        let size = side - 2.0 * inset;
        let r = size * 0.23;
        let fill = self.gradient((0.0, inset), (0.0, inset + size), &[(0.0, top, 1.0), (1.0, bottom, 1.0)])?;
        let edge = side * 0.02;
        unsafe {
            self.dc.FillRoundedRectangle(&rounded(inset, inset, size, size, r), &fill);
            self.dc.DrawRoundedRectangle(&rounded(inset + edge / 2.0, inset + edge / 2.0, size - edge, size - edge, r), &self.solid(WHITE, rim)?, edge, None);
        }
        Ok((inset, size))
    }

    /// Nine bright apps, as macOS draws Launchpad: on the dark tile of the other built-in icons
    /// when the Dock is dark, on a silver one when it is light.
    pub fn launchpad(&self, side: f32, dark: bool) -> Result<()> {
        // Each app: the colour at its top, then at its bottom.
        const APPS: [([f32; 3], [f32; 3]); 9] = [
            ([1.0, 0.46, 0.42], [0.91, 0.19, 0.24]),
            ([1.0, 0.71, 0.29], [0.97, 0.49, 0.09]),
            ([1.0, 0.87, 0.33], [0.98, 0.70, 0.05]),
            ([0.55, 0.90, 0.40], [0.16, 0.71, 0.29]),
            ([0.35, 0.85, 0.89], [0.04, 0.62, 0.74]),
            ([0.37, 0.71, 1.0], [0.04, 0.43, 0.93]),
            ([0.55, 0.53, 0.98], [0.33, 0.28, 0.82]),
            ([0.85, 0.50, 0.94], [0.62, 0.23, 0.79]),
            ([0.72, 0.75, 0.80], [0.45, 0.49, 0.56]),
        ];
        const SILVER_TOP: [f32; 3] = [0.93, 0.94, 0.96];
        const SILVER_BOTTOM: [f32; 3] = [0.70, 0.72, 0.77];
        const CELL: f32 = 0.22;
        const GAP: f32 = 0.055;
        const CORNER: f32 = 0.28;
        let (inset, size) = if dark { self.tile(side)? } else { self.tile_of(side, SILVER_TOP, SILVER_BOTTOM, 0.55)? };
        let (cell, gap) = (size * CELL, size * GAP);
        let from = inset + (size - 3.0 * cell - 2.0 * gap) / 2.0;
        for (i, (top, bottom)) in APPS.into_iter().enumerate() {
            let (x, y) = (from + (i % 3) as f32 * (cell + gap), from + (i / 3) as f32 * (cell + gap));
            let fill = self.gradient((x, y), (x, y + cell), &[(0.0, top, 1.0), (1.0, bottom, 1.0)])?;
            let shade = self.solid([0.0, 0.0, 0.0], 0.18)?;
            unsafe {
                self.dc.FillRoundedRectangle(&rounded(x, y + size * 0.012, cell, cell, cell * CORNER), &shade);
                self.dc.FillRoundedRectangle(&rounded(x, y, cell, cell, cell * CORNER), &fill);
            }
        }
        Ok(())
    }

    // ---- Launchpad -----------------------------------------------------------------------

    /// The dark box behind an open folder's apps.
    pub fn folder_panel(&self, w: f32, h: f32, radius: f32) -> Result<()> {
        unsafe { self.dc.FillRoundedRectangle(&rounded(0.0, 0.0, w, h, radius), &self.solid(FOLDER_PANEL, FOLDER_PANEL_ALPHA)?) };
        Ok(())
    }

    /// A plain white rounded box, `alpha` opaque.
    pub fn fill(&self, w: f32, h: f32, radius: f32, alpha: f32) -> Result<()> {
        unsafe { self.dc.FillRoundedRectangle(&rounded(0.0, 0.0, w, h, radius), &self.solid(WHITE, alpha)?) };
        Ok(())
    }

    /// An app's name under its icon, cut short when it is wider than its place.
    pub fn caption(&self, text: &str, w: f32, h: f32, scale: f32) -> Result<()> {
        self.shadowed(text, CAPTION_TEXT * scale, DWRITE_FONT_WEIGHT_NORMAL, w, h, scale, 0.0).map(drop)
    }

    /// A caption with the blue dot that marks an app as new.
    pub fn new_caption(&self, text: &str, w: f32, h: f32, scale: f32) -> Result<()> {
        let lead = (NEW_DOT_STEP * scale).round();
        let x = self.shadowed(text, CAPTION_TEXT * scale, DWRITE_FONT_WEIGHT_NORMAL, w, h, scale, lead)?;
        self.circle(x - lead / 2.0, h / 2.0, NEW_DOT_RADIUS * scale, NEW_BLUE, 1.0)
    }

    pub fn heading(&self, text: &str, w: f32, h: f32, size: f32) -> Result<()> {
        self.shadowed(text, size, DWRITE_FONT_WEIGHT_SEMI_BOLD, w, h, size / CAPTION_TEXT, 0.0).map(drop)
    }

    /// Centres the text and `lead` pixels before it; returns where the text starts.
    #[allow(clippy::too_many_arguments)]
    fn shadowed(&self, text: &str, size: f32, weight: DWRITE_FONT_WEIGHT, w: f32, h: f32, scale: f32, lead: f32) -> Result<f32> {
        let text = self.cut(text, size, weight, w - lead)?;
        let (layout, tw, th) = self.art.text(&text, size, weight)?;
        let (x, y) = (((w - tw + lead) / 2.0).round(), ((h - th) / 2.0).round());
        unsafe {
            self.dc.DrawTextLayout(at(x, y + scale.round().max(1.0)), &layout, &self.solid([0.0, 0.0, 0.0], 0.55)?, D2D1_DRAW_TEXT_OPTIONS_NONE);
            self.dc.DrawTextLayout(at(x, y), &layout, &self.solid(WHITE, 1.0)?, D2D1_DRAW_TEXT_OPTIONS_NONE);
        }
        Ok(x)
    }

    /// `text`, or as much of it as fits in `width` with an ellipsis.
    fn cut(&self, text: &str, size: f32, weight: DWRITE_FONT_WEIGHT, width: f32) -> Result<String> {
        let mut out = text.to_string();
        let mut kept = text.chars().count();
        while kept > 1 && self.art.text(&out, size, weight)?.1 > width {
            kept -= 1;
            out = text.chars().take(kept).collect::<String>().trim_end().to_string() + "…";
        }
        Ok(out)
    }

    /// The round button that takes a wiggling app out.
    pub fn cross_badge(&self, side: f32) -> Result<()> {
        let c = side / 2.0;
        self.circle(c, c, c, [0.86, 0.87, 0.89], 0.96)?;
        let (a, b, width) = (side * 0.33, side * 0.67, side * 0.1);
        self.line(&[(a, a), (b, b)], [0.1, 0.1, 0.12], 1.0, width)?;
        self.line(&[(b, a), (a, b)], [0.1, 0.1, 0.12], 1.0, width)
    }

    /// The search box, with what has been typed or a hint.
    pub fn search_field(&self, query: &str, w: f32, h: f32, scale: f32) -> Result<()> {
        let r = 8.0 * scale;
        unsafe {
            self.dc.FillRoundedRectangle(&rounded(0.0, 0.0, w, h, r), &self.solid(WHITE, 0.14)?);
            self.dc.DrawRoundedRectangle(&rounded(0.5, 0.5, w - 1.0, h - 1.0, r), &self.solid(WHITE, 0.28)?, 1.0, None);
        }
        let (c, lens, width) = (h / 2.0, h * 0.18, 1.6 * scale);
        unsafe { self.dc.DrawEllipse(&D2D1_ELLIPSE { point: at(c, c - lens * 0.2), radiusX: lens, radiusY: lens }, &self.solid(WHITE, 0.7)?, width, None) };
        self.line(&[(c + lens * 0.72, c + lens * 0.52), (c + lens * 1.5, c + lens * 1.3)], WHITE, 0.7, width)?;
        let (shown, alpha) = if query.is_empty() { ("Search", 0.55) } else { (query, 1.0) };
        let size = CAPTION_TEXT * scale;
        let shown = self.cut(shown, size, DWRITE_FONT_WEIGHT_NORMAL, w - h - r)?;
        let (layout, _, th) = self.art.text(&shown, size, DWRITE_FONT_WEIGHT_NORMAL)?;
        unsafe { self.dc.DrawTextLayout(at(h, ((h - th) / 2.0).round()), &layout, &self.solid(WHITE, alpha)?, D2D1_DRAW_TEXT_OPTIONS_NONE) };
        Ok(())
    }

    /// The Windows logo.
    pub fn start(&self, side: f32) -> Result<()> {
        let (inset, gap) = (side * 0.14, side * 0.045);
        let pane = (side - 2.0 * inset - gap) / 2.0;
        let fill = self.gradient((inset, inset), (side - inset, side - inset), &[(0.0, [0.42, 0.86, 1.0], 1.0), (1.0, [0.0, 0.47, 0.84], 1.0)])?;
        for (cx, cy) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
            let (x, y) = (inset + cx * (pane + gap), inset + cy * (pane + gap));
            unsafe { self.dc.FillRoundedRectangle(&rounded(x, y, pane, pane, side * 0.025), &fill) };
        }
        Ok(())
    }

    pub fn search(&self, side: f32) -> Result<()> {
        self.tile(side)?;
        let (c, r, w) = (side * 0.46, side * 0.165, side * 0.065);
        unsafe { self.dc.DrawEllipse(&D2D1_ELLIPSE { point: at(c, c), radiusX: r, radiusY: r }, &self.solid(WHITE, 0.95)?, w, None) };
        self.line(&[(c + r * 0.78, c + r * 0.78), (side * 0.70, side * 0.70)], WHITE, 0.95, w)
    }

    /// The hidden-icons button: a chevron over a row of small app dots.
    pub fn tray(&self, side: f32) -> Result<()> {
        self.tile(side)?;
        self.line(&[(side * 0.34, side * 0.48), (side * 0.5, side * 0.33), (side * 0.66, side * 0.48)], WHITE, 0.95, side * 0.065)?;
        for x in [0.34, 0.5, 0.66] {
            self.circle(side * x, side * 0.655, side * 0.045, WHITE, 0.6)?;
        }
        Ok(())
    }

    /// Stands in for an app whose icon Windows cannot give.
    pub fn letter(&self, name: &str, side: f32) -> Result<()> {
        self.tile(side)?;
        let letter: String = name.chars().next().unwrap_or('?').to_uppercase().collect();
        self.centered(&letter, side * 0.46, DWRITE_FONT_WEIGHT_SEMI_BOLD, side / 2.0, side / 2.0, 0.95)
    }

    fn centered(&self, text: &str, size: f32, weight: DWRITE_FONT_WEIGHT, x: f32, y: f32, alpha: f32) -> Result<()> {
        let (layout, w, h) = self.art.text(text, size, weight)?;
        unsafe { self.dc.DrawTextLayout(at(x - w / 2.0, y - h / 2.0), &layout, &self.solid(WHITE, alpha)?, D2D1_DRAW_TEXT_OPTIONS_NONE) };
        Ok(())
    }

    /// The clock tile: wide in a bottom dock, square in a side dock.
    pub fn clock(&self, w: f32, h: f32, (time, half, date): &(String, String, String)) -> Result<()> {
        let inset = h * 0.05;
        unsafe { self.dc.FillRoundedRectangle(&rounded(inset, inset, w - 2.0 * inset, h - 2.0 * inset, h * 0.2), &self.solid([0.0, 0.0, 0.0], 0.38)?) };
        let wide = w > h * 1.2;
        let room = w - 6.0 * inset;
        // Shrink to fit: "12:59 PM" is wider than "8:40".
        let fit = |text: &str, size: f32, weight| -> Result<f32> {
            let (_, tw, _) = self.art.text(text, size, weight)?;
            Ok(if tw > room { size * room / tw } else { size })
        };
        let big = h * if wide { 0.40 } else { 0.30 };
        let small = big * 0.55;
        let (_, tw, th) = self.art.text(time, big, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
        let (half_layout, hw, hh) = self.art.text(half, small, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
        let gap = if half.is_empty() { 0.0 } else { big * 0.14 };
        if wide && tw + gap + hw <= room {
            let x = (w - tw - gap - hw) / 2.0;
            let y = h * 0.37;
            self.centered(time, big, DWRITE_FONT_WEIGHT_SEMI_BOLD, x + tw / 2.0, y, 1.0)?;
            // Share the baseline: text boxes scale with the size, so line them up near the bottom.
            unsafe { self.dc.DrawTextLayout(at(x + tw + gap, y + th * 0.29 - hh * 0.79), &half_layout, &self.solid(WHITE, 0.85)?, D2D1_DRAW_TEXT_OPTIONS_NONE) };
        } else {
            self.centered(time, fit(time, big, DWRITE_FONT_WEIGHT_SEMI_BOLD)?, DWRITE_FONT_WEIGHT_SEMI_BOLD, w / 2.0, h * 0.38, 1.0)?;
        }
        self.centered(date, fit(date, h * if wide { 0.225 } else { 0.18 }, DWRITE_FONT_WEIGHT_NORMAL)?, DWRITE_FONT_WEIGHT_NORMAL, w / 2.0, h * 0.72, 0.78)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_twelve_hour_time_gives_its_half_separately() {
        assert_eq!(split_time("8:40 AM"), ("8:40".into(), "AM".into()));
        assert_eq!(split_time("8:40\u{202f}PM"), ("8:40".into(), "PM".into()));
    }

    #[test]
    fn a_24_hour_time_stays_whole() {
        assert_eq!(split_time("20:40"), ("20:40".into(), String::new()));
    }

    #[test]
    fn a_leading_half_is_not_mistaken_for_the_time() {
        assert_eq!(split_time("오전 8:40"), ("오전 8:40".into(), String::new()));
    }
}
