//! The mark in a corner that is about to act: a soft shade with a glass quarter disc and a thin
//! bright rim, drawn with smooth edges so it reads on light and dark wallpapers.

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, SetWindowPos, ShowWindow, UpdateLayeredWindow, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, ULW_ALPHA, WNDCLASSW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use super::detect::Zone;

/// How far the shade reaches from the corner, in pixels at 100%.
const RADIUS_PX: f32 = 56.0;
/// Where the rim sits, as a part of the radius.
const RIM_AT: f32 = 0.52;
/// Width of the rim, in pixels at 100%.
const RIM_PX: f32 = 1.75;
const SHADE_ALPHA: f32 = 0.55;
const GLASS_ALPHA: f32 = 0.22;
const RIM_ALPHA: f32 = 0.92;

pub struct Hint {
    window: HWND,
}

impl Hint {
    pub fn new() -> windows::core::Result<Self> {
        const CLASS: PCWSTR = w!("LumenCornerHint");
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: instance.into(), lpszClassName: CLASS, ..Default::default() };
            // Already registered when the module was on before; a real failure shows up below.
            RegisterClassW(&class);
            let ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let window = CreateWindowExW(ex, CLASS, w!(""), WS_POPUP, 0, 0, 0, 0, None, None, instance, None)?;
            Ok(Self { window })
        }
    }

    pub fn show(&self, zone: &Zone, scale: f32) {
        let side = (RADIUS_PX * scale).round() as i32;
        let left = zone.corner.is_left();
        let top = zone.corner.is_top();
        let at = POINT { x: if left { zone.area.left } else { zone.area.right - side }, y: if top { zone.area.top } else { zone.area.bottom - side } };
        if let Err(e) = unsafe { present(self.window, at, side, &mark(side, left, top, scale)) } {
            crate::warn!("cannot show the corner mark: {e}");
        }
    }

    pub fn hide(&self) {
        // The return value is only whether it was showing.
        let _ = unsafe { ShowWindow(self.window, SW_HIDE) };
    }
}

impl Drop for Hint {
    fn drop(&mut self) {
        if let Err(e) = unsafe { DestroyWindow(self.window) } {
            crate::warn!("corner mark not removed: {e}");
        }
    }
}

/// The mark as `side` x `side` premultiplied BGRA pixels, top row first, for the corner that is
/// `left` or right and `top` or bottom.
fn mark(side: i32, left: bool, top: bool, scale: f32) -> Vec<u32> {
    let radius = side as f32;
    let rim = radius * RIM_AT;
    let mut out = Vec::with_capacity((side * side) as usize);
    for y in 0..side {
        for x in 0..side {
            // Distance of the pixel's centre from the screen's corner.
            let dx = if left { x as f32 + 0.5 } else { radius - x as f32 - 0.5 };
            let dy = if top { y as f32 + 0.5 } else { radius - y as f32 - 0.5 };
            let d = dx.hypot(dy);
            let shade = SHADE_ALPHA * (1.0 - d / radius).max(0.0).powf(0.8);
            let glass = GLASS_ALPHA * (rim - d + 0.5).clamp(0.0, 1.0);
            let line = RIM_ALPHA * (RIM_PX * scale / 2.0 - (d - rim).abs() + 0.5).clamp(0.0, 1.0);
            // Black shade below, then white glass, then the white rim; premultiplied.
            let mut alpha = shade;
            let mut white = 0.0;
            for layer in [glass, line] {
                white = layer + white * (1.0 - layer);
                alpha = layer + alpha * (1.0 - layer);
            }
            let (a, c) = ((alpha * 255.0).round() as u32, (white * 255.0).round() as u32);
            out.push(a << 24 | c << 16 | c << 8 | c);
        }
    }
    out
}

unsafe fn present(window: HWND, at: POINT, side: i32, pixels: &[u32]) -> windows::core::Result<()> {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: side, biHeight: -side, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
        ..Default::default()
    };
    let dc = CreateCompatibleDC(None);
    let mut bits = std::ptr::null_mut();
    let shown = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, None, 0).and_then(|bitmap| {
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast::<u32>(), pixels.len());
        let old = SelectObject(dc, bitmap);
        let size = SIZE { cx: side, cy: side };
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
        let done = UpdateLayeredWindow(window, None, Some(&at), Some(&size), dc, Some(&POINT::default()), COLORREF(0), Some(&blend), ULW_ALPHA);
        SelectObject(dc, old);
        // Fails only for a bitmap still selected, which it no longer is.
        let _ = DeleteObject(bitmap);
        done
    });
    let _ = DeleteDC(dc);
    shown?;
    SetWindowPos(window, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW)
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    DefWindowProcW(hwnd, msg, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIDE: i32 = 56;

    fn alpha(pixels: &[u32], x: i32, y: i32) -> u32 {
        pixels[(y * SIDE + x) as usize] >> 24
    }

    #[test]
    fn the_mark_fades_out_away_from_its_corner() {
        let p = mark(SIDE, true, true, 1.0);
        assert!(alpha(&p, 0, 0) > 100);
        assert_eq!(alpha(&p, SIDE - 1, SIDE - 1), 0);
    }

    #[test]
    fn each_corner_gets_the_same_mark_turned_to_face_it() {
        let (tl, br) = (mark(SIDE, true, true, 1.0), mark(SIDE, false, false, 1.0));
        assert!(tl.iter().eq(br.iter().rev()));
    }

    #[test]
    fn colours_are_premultiplied() {
        assert!(mark(SIDE, false, true, 1.25).iter().all(|&p| (p & 0xFF) <= p >> 24));
    }
}
