//! What is behind the top bar: the picture its glass is drawn from, lent to the island so that
//! the two panels are one material.

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible};

use crate::gfx::Backdrop;

/// Used when the island's own blur is turned off but the bar's glass is on.
const DEFAULT_RADIUS: u32 = 20;

struct Kept {
    hwnd: isize,
    /// Height of the bar on screen, in pixels.
    height: i32,
    picture: Backdrop,
}

thread_local! {
    static KEPT: RefCell<Option<Kept>> = const { RefCell::new(None) };
}

pub(super) fn radius(island_blur: u32) -> u32 {
    if island_blur == 0 {
        DEFAULT_RADIUS
    } else {
        island_blur
    }
}

/// Keeps the picture just taken. True if it differs from the one kept before.
pub(super) fn keep(hwnd: HWND, height: i32, picture: Option<&Backdrop>) -> bool {
    let kept = picture.map(|p| Kept { hwnd: hwnd.0 as isize, height, picture: Backdrop { w: p.w, h: p.h, px: p.px.clone() } });
    KEPT.with(|k| {
        let old = std::mem::replace(&mut *k.borrow_mut(), kept);
        old.map(|o| o.picture.px).as_deref() != picture.map(|p| p.px.as_slice())
    })
}

/// How often what lies under the bar is looked at.
pub(super) const LOOK_MS: u32 = 100;
/// Looks after a change during which the picture keeps being taken: a window that has just been
/// minimized or brought up is still being animated after its place says it is there.
const SETTLING_LOOKS: u32 = 4;
/// How many looks go by before the picture is taken again though nothing has moved, for what
/// changes where it stands: a video, a page scrolled, the next wallpaper.
const REFRESH_LOOKS: u32 = 10;

/// Says when the picture no longer matches what is behind the bar.
#[derive(Default)]
pub(crate) struct Watch {
    /// What lay under the bar at the last look; `None` once the picture is out of date anyway.
    seen: Option<u64>,
    settling: u32,
    looks: u32,
}

impl Watch {
    /// One look at what lies under the bar. True when the picture is due.
    pub fn due(&mut self, under: u64) -> bool {
        self.looks += 1;
        if self.seen.replace(under) != Some(under) {
            self.settling = SETTLING_LOOKS;
            return true;
        }
        let moving = self.settling > 0;
        self.settling = self.settling.saturating_sub(1);
        moving || self.looks >= REFRESH_LOOKS
    }

    pub fn taken(&mut self) {
        self.looks = 0;
    }

    /// The picture is out of date whatever the windows say.
    pub fn forget(&mut self) {
        self.seen = None;
    }
}

struct Under {
    strip: RECT,
    hash: DefaultHasher,
}

unsafe extern "system" fn add_window(hwnd: HWND, lp: LPARAM) -> BOOL {
    let under = &mut *(lp.0 as *mut Under);
    let mut r = RECT::default();
    if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() || GetWindowRect(hwnd, &mut r).is_err() {
        return true.into();
    }
    let strip = under.strip;
    if r.left >= strip.right || r.right <= strip.left || r.top >= strip.bottom || r.bottom <= strip.top {
        return true.into();
    }
    let mut pid = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    let mut cloaked = 0u32;
    // Lumen's own panels are not what is behind the bar, and a cloaked window is not on screen.
    let hidden = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), 4).is_ok() && cloaked != 0;
    if pid != std::process::id() && !hidden {
        (hwnd.0 as isize, r.left, r.top, r.right, r.bottom).hash(&mut under.hash);
    }
    true.into()
}

/// A mark for the windows lying under `strip` and the one in front; it changes when they do.
pub(crate) fn under(strip: RECT) -> u64 {
    let mut under = Under { strip, hash: DefaultHasher::new() };
    unsafe {
        (GetForegroundWindow().0 as isize).hash(&mut under.hash);
        if let Err(e) = EnumWindows(Some(add_window), LPARAM(&mut under as *mut Under as isize)) {
            crate::warn!("top bar glass cannot see the windows behind it: {e}");
        }
    }
    under.hash.finish()
}

/// The picture behind the bar and the bar's height in pixels, while the bar is on screen.
pub(crate) fn behind() -> Option<(Backdrop, i32)> {
    KEPT.with(|k| {
        let kept = k.borrow();
        let kept = kept.as_ref()?;
        let visible = unsafe { IsWindowVisible(HWND(kept.hwnd as _)) }.as_bool();
        visible.then(|| (Backdrop { w: kept.picture.w, h: kept.picture.h, px: kept.picture.px.clone() }, kept.height))
    })
}

/// Puts `strip`, the BGRA picture behind the top `strip_height` screen pixels, over those rows of
/// a shrunk picture of the whole screen.
pub(crate) fn patch(screen: &mut [u8], (width, height): (usize, usize), screen_height: i32, strip: &Backdrop, strip_height: i32) {
    let (strip_width, strip_rows) = (strip.w as usize, strip.h as usize);
    if screen_height <= 0 || width == 0 || strip_width == 0 || strip_rows == 0 {
        return;
    }
    let rows = ((strip_height.max(0) as f32 * height as f32 / screen_height as f32).round() as usize).min(height);
    for y in 0..rows {
        let from = y * strip_rows / rows;
        for x in 0..width {
            let at = (from * strip_width + x * strip_width / width) * 4;
            screen[(y * width + x) * 4..][..4].copy_from_slice(&strip.px[at..at + 4]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Takes the picture for as long as a fresh change asks for it.
    fn settled(under: u64) -> Watch {
        let mut watch = Watch::default();
        for _ in 0..=SETTLING_LOOKS {
            assert!(watch.due(under));
            watch.taken();
        }
        watch
    }

    #[test]
    fn a_change_is_taken_at_once_and_followed_until_it_settles() {
        let mut watch = settled(5);
        assert!(!watch.due(5), "nothing changed");
        assert!(watch.due(8));
    }

    #[test]
    fn a_still_picture_is_refreshed_now_and_then() {
        let mut watch = settled(5);
        let looks = (1..=REFRESH_LOOKS).find(|_| watch.due(5));
        assert_eq!(looks, Some(REFRESH_LOOKS));
    }

    #[test]
    fn a_forgotten_picture_is_due() {
        let mut watch = settled(5);
        watch.forget();
        assert!(watch.due(5));
    }

    #[test]
    #[ignore = "puts a small window on the screen for a moment"]
    fn a_window_left_out_of_captures_is_not_in_the_picture() {
        use crate::rainmeter::skin::Item;
        use windows::core::w;
        use windows::Win32::Foundation::POINT;
        use windows::Win32::Graphics::Dwm::DwmFlush;
        use windows::Win32::UI::WindowsAndMessaging::*;

        let style = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let hwnd = unsafe { CreateWindowExW(style, w!("STATIC"), w!(""), WS_POPUP, 0, 0, 80, 20, None, None, None, None) }.expect("window");
        let mut surface = crate::gfx::LayeredSurface::new().expect("surface");
        let mut fonts = crate::gfx::Fonts::new().expect("fonts");
        let fill = Item::Rect { x: 0.0, y: 0.0, w: 80.0, h: 20.0, radius: 0.0, fill: [1.0, 0.0, 1.0, 1.0], stroke: [0.0; 4], stroke_width: 0.0 };
        let scene = crate::rainmeter::skin::Scene { width: 80, height: 20, items: vec![fill], ..Default::default() };
        surface.present(hwnd, &mut fonts, &scene, 1.0, POINT::default(), 255).expect("drawn");
        let picture = |affinity| unsafe {
            SetWindowDisplayAffinity(hwnd, affinity).expect("affinity");
            DwmFlush().expect("flush");
            crate::macnotif::capture_backdrop((0, 0, 80, 20, 2, 100), 1.0).expect("capture").px
        };
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        let with = picture(WDA_NONE);
        let without = picture(WDA_EXCLUDEFROMCAPTURE);
        unsafe { DestroyWindow(hwnd).expect("window") };
        assert_ne!(with, without);
    }

    #[test]
    fn only_the_rows_under_the_bar_are_replaced() {
        let strip = Backdrop { w: 2, h: 1, px: vec![7; 8] };
        let mut screen = vec![0u8; 2 * 4 * 4];
        patch(&mut screen, (2, 4), 400, &strip, 100);
        assert_eq!(&screen[..8], &[7; 8]);
        assert!(screen[8..].iter().all(|&b| b == 0));
    }

    #[test]
    fn a_strip_of_another_size_is_stretched_over_the_rows() {
        let strip = Backdrop { w: 1, h: 1, px: vec![9; 4] };
        let mut screen = vec![0u8; 3 * 2 * 4];
        patch(&mut screen, (3, 2), 100, &strip, 1000);
        assert!(screen.iter().all(|&b| b == 9));
    }

    #[test]
    fn the_glass_has_a_blur_even_when_the_island_has_none() {
        assert_eq!(radius(0), DEFAULT_RADIUS);
        assert_eq!(radius(8), 8);
    }
}
