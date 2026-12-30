//! Live pictures of minimized windows on their tiles.
//!
//! Each is the window's own shared DWM thumbnail, only scaled and moved by the compositor, so
//! nothing is captured and a tile at rest costs nothing. They sit in a click-through window owned
//! by the Dock's, which keeps it above the panel.

use std::ffi::c_void;

use windows::core::{Interface, Result};
use windows::Foundation::Numerics::Matrix4x4;
use windows::Win32::Foundation::{HWND, RECT, SIZE};
use windows::Win32::Graphics::DirectComposition::{DCompositionCreateDevice3, IDCompositionDesktopDevice, IDCompositionMatrixTransform3D, IDCompositionTarget, IDCompositionVisual, IDCompositionVisual2};
use windows::Win32::Graphics::Dwm::{DwmUnregisterThumbnail, DWM_THUMBNAIL_PROPERTIES, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE, DWM_TNP_VISIBLE};
use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

use super::overlay::{export, picture_size, CreateSharedVisual, CREATE_SHARED_VISUAL};
use super::render::Rect;
use super::{apps, window};

/// The picture keeps to this much of the tile's height; the app's badge goes under it.
const PICTURE: f32 = 0.64;
const BADGE: f32 = 0.36;

/// Scale and top left corner for a picture of `size` in the upper part of `tile`, bottom aligned.
fn fit(tile: Rect, size: (f32, f32)) -> (f32, f32, f32) {
    let scale = (tile.w / size.0).min(tile.h * PICTURE / size.1);
    let x = tile.x + (tile.w - size.0 * scale) / 2.0;
    let y = tile.y + tile.h * PICTURE - size.1 * scale;
    (scale, x, y)
}

/// Where the app's icon goes on a tile that shows its window.
fn badge(tile: Rect) -> Rect {
    Rect::new(tile.x + tile.w * (1.0 - BADGE), tile.y + tile.h * PICTURE, tile.w * BADGE, tile.h * BADGE)
}

struct Host {
    window: HWND,
    area: RECT,
    device: IDCompositionDesktopDevice,
    _target: IDCompositionTarget,
    root: IDCompositionVisual2,
}

struct Picture {
    thumbnail: isize,
    visual: IDCompositionVisual,
    matrix: IDCompositionMatrixTransform3D,
    size: SIZE,
    at: Rect,
}

struct Tile {
    hwnd: isize,
    /// `None` when Windows gave no picture; the tile then keeps the plain icon.
    picture: Option<Picture>,
    seen: bool,
}

#[derive(Default)]
pub struct Previews {
    host: Option<Host>,
    tiles: Vec<Tile>,
    changed: bool,
}

impl Host {
    fn new(owner: HWND, area: RECT) -> Result<Self> {
        let window = window::create_preview(owner, area)?;
        let built = (|| unsafe {
            let device: IDCompositionDesktopDevice = DCompositionCreateDevice3(None)?;
            let target = device.CreateTargetForHwnd(window, true)?;
            let root: IDCompositionVisual2 = device.CreateVisual()?;
            target.SetRoot(&root)?;
            Ok(Self { window, area, device, _target: target, root })
        })();
        built.inspect_err(|_| unsafe {
            let _ = DestroyWindow(window);
        })
    }

    fn picture(&self, hwnd: isize) -> Result<Picture> {
        let source = apps::hwnd(hwnd);
        let size = picture_size(source)?;
        let whole = RECT { left: 0, top: 0, right: size.cx, bottom: size.cy };
        let props = DWM_THUMBNAIL_PROPERTIES { dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_RECTSOURCE | DWM_TNP_VISIBLE, rcDestination: whole, rcSource: whole, fVisible: true.into(), ..Default::default() };
        let create: CreateSharedVisual = export(CREATE_SHARED_VISUAL)?;
        let (mut raw, mut thumbnail) = (std::ptr::null_mut::<c_void>(), 0isize);
        unsafe {
            create(self.window, source, 0, &props, self.device.as_raw(), &mut raw, &mut thumbnail).ok()?;
            let visual = IDCompositionVisual::from_raw(raw);
            let added = (|| {
                let matrix = self.device.CreateMatrixTransform3D()?;
                visual.SetEffect(&matrix)?;
                self.root.AddVisual(&visual, false, None)?;
                Ok::<_, windows::core::Error>(matrix)
            })();
            match added {
                Ok(matrix) => Ok(Picture { thumbnail, visual, matrix, size, at: Rect::default() }),
                Err(e) => {
                    let _ = DwmUnregisterThumbnail(thumbnail);
                    Err(e)
                }
            }
        }
    }

    fn remove(&self, p: Picture) {
        unsafe {
            if let Err(e) = self.root.RemoveVisual(&p.visual) {
                crate::warn!("dock preview could not be removed: {e}");
            }
            // Fails only when the window is gone, and its picture with it.
            let _ = DwmUnregisterThumbnail(p.thumbnail);
        }
    }
}

impl Previews {
    /// Starts a frame: tiles not `put` before `end` are dropped.
    pub fn begin(&mut self) {
        self.tiles.iter_mut().for_each(|t| t.seen = false);
    }

    /// Puts the picture of `hwnd` on the tile, which is in pixels of the Dock's window at `area`
    /// and drawn `slide` away from there. Returns where the tile's own icon goes.
    pub fn dress(&mut self, owner: HWND, area: RECT, hwnd: Option<isize>, tile: Rect, slide: (f32, f32)) -> Rect {
        let moved = Rect::new(tile.x + slide.0, tile.y + slide.1, tile.w, tile.h);
        if hwnd.is_some_and(|h| self.put(owner, area, h, moved)) {
            badge(tile)
        } else {
            tile
        }
    }

    /// Puts the picture of `hwnd` into `space`, as large as it goes and resting on its bottom edge.
    pub fn dress_box(&mut self, owner: HWND, area: RECT, hwnd: isize, space: Rect) {
        self.put(owner, area, hwnd, Rect::new(space.x, space.y, space.w, space.h / PICTURE));
    }

    /// False when there is no picture of the window.
    fn put(&mut self, owner: HWND, area: RECT, hwnd: isize, at: Rect) -> bool {
        if self.host.is_none() {
            self.host = Host::new(owner, area).map_err(|e| crate::warn!("dock previews are not available: {e}")).ok();
        }
        let Some(host) = self.host.as_mut() else { return false };
        if host.area != area {
            window::place(host.window, area);
            host.area = area;
        }
        let i = match self.tiles.iter().position(|t| t.hwnd == hwnd) {
            Some(i) => i,
            None => {
                let picture = host.picture(hwnd).map_err(|e| crate::warn!("window has no preview: {e}")).ok();
                self.changed |= picture.is_some();
                self.tiles.push(Tile { hwnd, picture, seen: true });
                self.tiles.len() - 1
            }
        };
        let tile = &mut self.tiles[i];
        tile.seen = true;
        let Some(p) = tile.picture.as_mut() else { return false };
        if p.at != at {
            let (scale, x, y) = fit(at, (p.size.cx as f32, p.size.cy as f32));
            let m = Matrix4x4 { M11: scale, M22: scale, M33: 1.0, M41: x, M42: y, M44: 1.0, ..Default::default() };
            if let Err(e) = unsafe { p.matrix.SetMatrix(&m) } {
                crate::warn!("dock preview could not be moved: {e}");
                return false;
            }
            p.at = at;
            self.changed = true;
        }
        true
    }

    /// Ends a frame. The window goes when no tile needs it.
    pub fn end(&mut self) {
        if self.tiles.iter().all(|t| !t.seen) {
            return self.close();
        }
        let Some(host) = self.host.as_ref() else { return };
        let mut i = 0;
        while i < self.tiles.len() {
            if self.tiles[i].seen {
                i += 1;
            } else if let Some(p) = self.tiles.swap_remove(i).picture {
                host.remove(p);
                self.changed = true;
            }
        }
        if std::mem::take(&mut self.changed) {
            if let Err(e) = unsafe { host.device.Commit() } {
                crate::warn!("dock previews could not be drawn: {e}");
            }
        }
    }

    pub fn show(&self, on: bool) {
        if let Some(host) = &self.host {
            window::show(host.window, on);
        }
    }

    pub fn close(&mut self) {
        let Some(host) = self.host.take() else { return };
        for p in self.tiles.drain(..).filter_map(|t| t.picture) {
            host.remove(p);
        }
        self.changed = false;
        if let Err(e) = unsafe { DestroyWindow(host.window) } {
            crate::warn!("dock preview window could not be closed: {e}");
        }
    }
}

impl Drop for Previews {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TILE: Rect = Rect { x: 100.0, y: 10.0, w: 100.0, h: 100.0 };

    #[test]
    fn a_wide_window_fills_the_width_and_sits_above_the_badge() {
        let (scale, x, y) = fit(TILE, (1000.0, 500.0));
        assert_eq!((scale, x, y), (0.1, 100.0, 10.0 + 64.0 - 50.0));
    }

    #[test]
    fn a_tall_window_is_held_to_the_picture_height_and_centred() {
        let (scale, x, y) = fit(TILE, (500.0, 1000.0));
        assert!((scale - 0.064).abs() < 1e-6);
        assert!((x - 134.0).abs() < 1e-4 && (y - 10.0).abs() < 1e-4);
    }

    #[test]
    fn the_badge_is_bottom_right_and_clear_of_the_picture() {
        let b = badge(TILE);
        assert!((b.x + b.w - 200.0).abs() < 1e-4 && (b.y + b.h - 110.0).abs() < 1e-4);
        assert!(b.y >= TILE.y + TILE.h * PICTURE - 1e-4);
    }

    /// Asks Windows for a real picture of a minimized window, all of it off screen.
    #[test]
    #[ignore = "needs a desktop session"]
    fn a_minimized_window_has_a_live_picture() {
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, ShowWindow, SW_SHOWMINNOACTIVE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW, WS_VISIBLE};
        let source = unsafe { CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, w!("Static"), w!("probe"), WS_OVERLAPPEDWINDOW | WS_VISIBLE, -4000, -4000, 320, 200, None, None, None, None) }.unwrap();
        let _ = unsafe { ShowWindow(source, SW_SHOWMINNOACTIVE) };
        let area = RECT { left: -4000, top: -4000, right: -3600, bottom: -3800 };
        let mut previews = Previews::default();
        previews.begin();
        let icon = previews.dress(HWND::default(), area, Some(source.0 as isize), TILE, (0.0, 0.0));
        previews.end();
        let size = previews.tiles[0].picture.as_ref().map(|p| (p.size.cx, p.size.cy));
        unsafe { DestroyWindow(source) }.unwrap();
        assert_eq!(icon, badge(TILE), "no picture: {size:?}");
        assert!(size.is_some_and(|(w, h)| w > 0 && h > 0), "{size:?}");
        previews.begin();
        previews.end();
        assert!(previews.host.is_none() && previews.tiles.is_empty(), "nothing is kept without a minimized window");
    }
}
