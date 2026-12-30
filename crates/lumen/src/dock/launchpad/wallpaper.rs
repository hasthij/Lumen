//! The picture behind Launchpad: the monitor's wallpaper, blurred and darkened. It is made small,
//! since a blurred picture loses nothing by being stretched, and made once per opening at most.

use windows::core::{Interface, Result, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{GENERIC_READ, RECT};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand, WICRect,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{DesktopWallpaper, IDesktopWallpaper};

use crate::launcher::icons::Pixels;

/// Screen pixels to one pixel of the blurred picture.
const SHRINK: u32 = 8;
/// The blur radius, in small pixels, at full strength.
const MAX_RADIUS: f32 = 8.0;
/// Three box blurs one after another look like a Gaussian one.
const PASSES: usize = 3;

/// The wallpaper file of the monitor at `mon`; None for a plain colour.
pub fn path_for(mon: RECT) -> Result<Option<String>> {
    unsafe {
        // Already initialised is fine.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let desktop: IDesktopWallpaper = CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL)?;
        for i in 0..desktop.GetMonitorDevicePathCount()? {
            let id = Owned(desktop.GetMonitorDevicePathAt(i)?);
            // A monitor that is remembered but not attached has no rectangle.
            let Ok(r) = desktop.GetMonitorRECT(PCWSTR(id.0 .0)) else { continue };
            if (r.left, r.top) != (mon.left, mon.top) {
                continue;
            }
            let path = Owned(desktop.GetWallpaper(PCWSTR(id.0 .0))?);
            let path = String::from_utf16_lossy(path.0.as_wide());
            return Ok((!path.is_empty()).then_some(path));
        }
    }
    Ok(None)
}

/// A string the shell handed over, freed when done with.
struct Owned(PWSTR);

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0 .0 as *const _)) }
    }
}

/// `path` filling a `w` by `h` screen, blurred by `blur` and darkened by `dim` percent.
pub fn render(path: &str, w: u32, h: u32, blur: u32, dim: u32) -> Result<Pixels> {
    let (w, h) = ((w / SHRINK).max(1), (h / SHRINK).max(1));
    let mut data = vec![0u8; (w * h * 4) as usize];
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let frame = wic.CreateDecoderFromFilename(&HSTRING::from(path), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)?.GetFrame(0)?;
        let (mut from_w, mut from_h) = (0, 0);
        frame.GetSize(&mut from_w, &mut from_h)?;
        let ((sw, sh), (x, y)) = cover((from_w, from_h), (w, h));
        let scaled = wic.CreateBitmapScaler()?;
        scaled.Initialize(&frame, sw, sh, WICBitmapInterpolationModeFant)?;
        let cut = wic.CreateBitmapClipper()?;
        cut.Initialize(&scaled, &WICRect { X: x as i32, Y: y as i32, Width: w as i32, Height: h as i32 })?;
        let converted = wic.CreateFormatConverter()?;
        converted.Initialize(&cut.cast::<windows::Win32::Graphics::Imaging::IWICBitmapSource>()?, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        converted.CopyPixels(std::ptr::null(), w * 4, &mut data)?;
    }
    soften(&mut data, w as usize, h as usize, (blur.min(100) as f32 / 100.0 * MAX_RADIUS).round() as usize);
    darken(&mut data, dim.min(100));
    Ok(Pixels { w, h, data })
}

/// The size that covers `to` while keeping the shape of `from`, and where to cut `to` out of it.
fn cover(from: (u32, u32), to: (u32, u32)) -> ((u32, u32), (u32, u32)) {
    let (fw, fh) = (from.0.max(1) as f32, from.1.max(1) as f32);
    let scale = (to.0 as f32 / fw).max(to.1 as f32 / fh);
    let size = (((fw * scale).round() as u32).max(to.0), ((fh * scale).round() as u32).max(to.1));
    (size, ((size.0 - to.0) / 2, (size.1 - to.1) / 2))
}

/// Box blur of BGRA rows, edges repeated.
fn soften(data: &mut [u8], w: usize, h: usize, radius: usize) {
    if radius == 0 || w == 0 || h == 0 {
        return;
    }
    let mut line = Vec::new();
    for _ in 0..PASSES {
        for y in 0..h {
            blur_line(data, y * w * 4, 4, w, radius, &mut line);
        }
        for x in 0..w {
            blur_line(data, x * 4, w * 4, h, radius, &mut line);
        }
    }
}

/// Blurs the `len` pixels that start at `from`, `step` bytes apart.
fn blur_line(data: &mut [u8], from: usize, step: usize, len: usize, radius: usize, line: &mut Vec<[u8; 4]>) {
    line.clear();
    line.extend((0..len).map(|i| {
        let at = from + i * step;
        [data[at], data[at + 1], data[at + 2], data[at + 3]]
    }));
    let at = |i: isize| line[i.clamp(0, len as isize - 1) as usize];
    let (radius, width) = (radius as isize, 2 * radius as u32 + 1);
    let mut sum = [0u32; 4];
    for i in -radius..=radius {
        for (s, c) in sum.iter_mut().zip(at(i)) {
            *s += u32::from(c);
        }
    }
    for i in 0..len {
        for (c, s) in sum.iter().enumerate() {
            data[from + i * step + c] = ((s + width / 2) / width) as u8;
        }
        let (gone, come) = (at(i as isize - radius), at(i as isize + radius + 1));
        for c in 0..4 {
            sum[c] = sum[c] + u32::from(come[c]) - u32::from(gone[c]);
        }
    }
}

/// Darkens by `percent` and makes the picture solid.
fn darken(data: &mut [u8], percent: u32) {
    for p in data.chunks_exact_mut(4) {
        for c in &mut p[..3] {
            *c = (u32::from(*c) * (100 - percent) / 100) as u8;
        }
        p[3] = 255;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wallpaper_fills_the_screen_and_is_cut_in_the_middle() {
        assert_eq!(cover((400, 100), (100, 100)), ((400, 100), (150, 0)));
        assert_eq!(cover((100, 200), (100, 100)), ((100, 200), (0, 50)));
        assert_eq!(cover((3840, 2160), (240, 135)), ((240, 135), (0, 0)));
    }

    #[test]
    fn blurring_spreads_a_dot_and_keeps_a_flat_colour() {
        let mut flat = vec![100u8; 9 * 9 * 4];
        soften(&mut flat, 9, 9, 3);
        assert!(flat.iter().all(|&c| c == 100));

        let mut dot = vec![0u8; 9 * 9 * 4];
        let middle = (4 * 9 + 4) * 4;
        dot[middle] = 255;
        soften(&mut dot, 9, 9, 1);
        assert!(dot[middle] < 255 && dot[middle] > 0);
        assert!(dot[middle + 4] > 0, "the neighbour got some");
        assert_eq!(dot[middle + 1], 0, "colours do not mix");
    }

    #[test]
    fn darkening_keeps_the_picture_solid() {
        let mut p = vec![200, 100, 40, 0];
        darken(&mut p, 25);
        assert_eq!(p, [150, 75, 30, 255]);
    }
}
