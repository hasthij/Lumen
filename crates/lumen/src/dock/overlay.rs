//! Windows flowing into the Dock and back out of it.
//!
//! The window's live picture (a shared DWM thumbnail) is cut into strips that the compositor
//! bends. Nothing is captured or copied, so the effect costs the graphics card a few textured
//! quads and the processor some matrices per frame.

use std::collections::HashMap;
use std::ffi::c_void;
use std::time::Instant;

use windows::core::{w, Error, Interface, Result, HRESULT, PCSTR};
use windows::Foundation::Numerics::Matrix4x4;
use windows::Win32::Foundation::{BOOL, HWND, RECT, SIZE};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice3, IDCompositionDesktopDevice, IDCompositionEffectGroup, IDCompositionMatrixTransform3D, IDCompositionTarget, IDCompositionVisual, IDCompositionVisual2,
};
use windows::Win32::Graphics::Dwm::{
    DwmFlush, DwmSetWindowAttribute, DwmUnregisterThumbnail, DWMWA_TRANSITIONS_FORCEDISABLED, DWM_THUMBNAIL_PROPERTIES, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE, DWM_TNP_VISIBLE,
};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, GetWindowPlacement, GetWindowRect, IsWindow, WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED};

use super::genie::{band_matrix, Mat3, Path, Strip};
use super::geo::Edge;
use super::items::Win;
use super::{apps, window};

const STRIPS: usize = 48;
/// After a hitch the picture carries on from where it was; it never leaps to catch up.
const LONGEST_STEP: f32 = 1.0 / 60.0;
/// The real window needs this long to be drawn after it comes back.
const LANDING_SECONDS: f32 = 0.06;
/// Then its picture melts away: cut off at once, the window's shadow and corners pop in.
const HANDOVER_SECONDS: f32 = 0.09;
/// A program that does not answer must not keep its picture on the screen.
const LANDING_LIMIT: f32 = 0.3;
/// The plain effect fades in its last part.
const FADE_FROM: f32 = 0.6;

/// Private exports of dwmapi.dll, by number; the taskbar's own previews are made with them.
pub(super) const CREATE_SHARED_VISUAL: usize = 147;
const QUERY_SOURCE_SIZE: usize = 162;
pub(super) type CreateSharedVisual = unsafe extern "system" fn(HWND, HWND, u32, *const DWM_THUMBNAIL_PROPERTIES, *mut c_void, *mut *mut c_void, *mut isize) -> HRESULT;
type QuerySourceSize = unsafe extern "system" fn(HWND, BOOL, *mut SIZE) -> HRESULT;

/// How the effect should look and where it happens.
#[derive(Clone, Copy)]
pub struct Scene {
    pub edge: Edge,
    pub mon: RECT,
    /// The icon on the screen.
    pub slot: RECT,
    pub genie: bool,
    pub seconds: f32,
    /// The Dock, which stays in front.
    pub dock: HWND,
}

struct Band {
    matrix: IDCompositionMatrixTransform3D,
    thumbnail: isize,
    /// Its size along the way, in pixels of the window's picture.
    len: f32,
    _visual: IDCompositionVisual,
}

struct Run {
    hwnd: isize,
    window: HWND,
    scene: Scene,
    path: Path,
    /// Size of the window's picture across the way.
    size: f32,
    bands: Vec<Band>,
    whole: IDCompositionEffectGroup,
    device: IDCompositionDesktopDevice,
    _target: IDCompositionTarget,
    /// 0 = the window in its place, 1 = gone into the icon.
    t: f32,
    opening: bool,
    /// The frame before this one. None until the first: starting up takes no animation time.
    last: Option<Instant>,
    /// The real window was asked to come back at this time.
    landing: Option<Instant>,
    /// Windows' animation for the window is off and has to be put back.
    muted: bool,
    landed: Option<Instant>,
}

/// Where an open window was: what is seen of it, and with its invisible borders.
#[derive(Clone, Copy)]
struct Place {
    frame: RECT,
    outer: RECT,
}

impl Place {
    /// The one a picture of this size covers. Laid over the other it is stretched by the borders,
    /// and jumps where it changes places with the real window.
    fn under(&self, size: SIZE) -> RECT {
        let fits = |r: &RECT| size.cx == r.right - r.left && size.cy == r.bottom - r.top;
        if !fits(&self.frame) && fits(&self.outer) {
            self.outer
        } else {
            self.frame
        }
    }
}

#[derive(Default)]
pub struct Overlay {
    run: Option<Run>,
    /// Where windows were when they were last seen open.
    places: HashMap<isize, Place>,
    /// A window whose minimize button is held: its own animation is off.
    armed: Option<isize>,
}

impl Overlay {
    /// Keeps up with the open windows.
    pub fn watch(&mut self, wins: &[Win]) {
        self.places.retain(|h, _| wins.iter().any(|w| w.hwnd == *h));
        for w in wins {
            self.note(w.hwnd);
        }
    }

    /// Remembers where a window is while it is open.
    pub fn note(&mut self, hwnd: isize) {
        if !apps::is_minimized(hwnd) {
            let mut outer = RECT::default();
            let known = unsafe { GetWindowRect(apps::hwnd(hwnd), &mut outer) };
            if let (Ok(()), Some(frame)) = (known, apps::frame(apps::hwnd(hwnd))) {
                self.places.insert(hwnd, Place { frame, outer });
            }
        }
    }

    /// Turns an effect around half way. False when there is none for this window.
    pub fn turn(&mut self, hwnd: isize, opening: bool) -> bool {
        match self.run.as_mut().filter(|r| r.hwnd == hwnd && r.landing.is_none()) {
            Some(r) => {
                r.opening = opening;
                true
            }
            None => false,
        }
    }

    /// Minimizes a window into the Dock.
    pub fn minimize(&mut self, hwnd: isize, scene: Scene) -> Result<()> {
        self.close();
        self.note(hwnd);
        let mut run = Run::new(hwnd, scene, self.place(hwnd), false)?;
        run.show()?;
        // The picture must be up before the window goes, or the desktop shines through.
        // Taken over is not yet on the screen, and the live picture follows a pass later.
        unsafe {
            run.device.WaitForCommitCompletion()?;
            DwmFlush()?;
            DwmFlush()?;
        }
        run.mute();
        apps::minimize(hwnd);
        self.run = Some(run);
        Ok(())
    }

    /// Turns a window's own animation off ahead of a minimize that may come.
    pub fn arm(&mut self, hwnd: isize) {
        self.disarm();
        // An effect still ending for this window would give it its animation back afterwards.
        if self.run.as_ref().is_some_and(|r| r.hwnd == hwnd) {
            self.close();
        }
        self.note(hwnd);
        // A window that refuses would be animated twice, by Windows and by the Dock.
        self.armed = set_transitions(hwnd, false).then_some(hwnd);
    }

    pub fn armed(&self) -> Option<isize> {
        self.armed
    }

    /// The minimize did not come, or gets no effect.
    pub fn disarm(&mut self) {
        if let Some(hwnd) = self.armed.take() {
            set_transitions(hwnd, true);
        }
    }

    /// Flies an armed window in after its own button has minimized it.
    pub fn follow(&mut self, hwnd: isize, scene: Scene) -> Result<()> {
        self.close();
        let mut run = Run::new(hwnd, scene, self.place(hwnd), false)?;
        run.show()?;
        // The run gives the window its animation back when it ends.
        run.muted = self.armed.take() == Some(hwnd);
        self.run = Some(run);
        Ok(())
    }

    pub fn restore(&mut self, hwnd: isize, scene: Scene) -> Result<()> {
        self.close();
        let run = Run::new(hwnd, scene, self.place(hwnd), true)?;
        run.show()?;
        self.run = Some(run);
        Ok(())
    }

    fn place(&self, hwnd: isize) -> Place {
        self.places.get(&hwnd).copied().unwrap_or_else(|| {
            let r = normal_place(apps::hwnd(hwnd));
            Place { frame: r, outer: r }
        })
    }

    /// The window was opened by something else while it was on its way into the Dock.
    pub fn opened_elsewhere(&mut self, hwnd: isize) {
        if self.run.as_ref().is_some_and(|r| r.hwnd == hwnd && !r.opening) {
            self.close();
        }
    }

    /// Moves the effect on. True while there is one.
    pub fn frame(&mut self, now: Instant) -> bool {
        let Some(run) = self.run.as_mut() else { return false };
        match run.step(now) {
            Ok(true) => true,
            Ok(false) => {
                self.run = None;
                false
            }
            Err(e) => {
                crate::warn!("dock window effect stopped: {e}");
                self.close();
                false
            }
        }
    }

    /// Ends the effect at once; a window on its way out is opened.
    pub fn close(&mut self) {
        if let Some(mut run) = self.run.take() {
            if run.opening && run.landing.is_none() {
                run.mute();
                apps::activate(run.hwnd);
            }
        }
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        self.disarm();
        self.close();
    }
}

/// False when the window refused.
fn set_transitions(hwnd: isize, on: bool) -> bool {
    let off = BOOL::from(!on);
    // Windows of programs with more rights refuse; they keep their own animation.
    unsafe {
        DwmSetWindowAttribute(apps::hwnd(hwnd), DWMWA_TRANSITIONS_FORCEDISABLED, &off as *const _ as *const _, std::mem::size_of::<BOOL>() as u32).is_ok()
    }
}

/// Where a minimized window will open.
fn normal_place(h: HWND) -> RECT {
    unsafe {
        let mut p = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let known = GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTOPRIMARY), &mut info).as_bool();
        if GetWindowPlacement(h, &mut p).is_err() || (known && p.flags.contains(WPF_RESTORETOMAXIMIZED)) {
            return info.rcWork;
        }
        // The saved place is relative to the work area.
        let (dx, dy) = (info.rcWork.left - info.rcMonitor.left, info.rcWork.top - info.rcMonitor.top);
        let r = p.rcNormalPosition;
        RECT { left: r.left + dx, top: r.top + dy, right: r.right + dx, bottom: r.bottom + dy }
    }
}

pub(super) fn export<T: Copy>(ordinal: usize) -> Result<T> {
    unsafe {
        let dll = GetModuleHandleW(w!("dwmapi.dll"))?;
        let f = GetProcAddress(dll, PCSTR(ordinal as *const u8)).ok_or_else(Error::from_win32)?;
        Ok(std::mem::transmute_copy(&f))
    }
}

/// The size of a window's picture. It has the invisible borders in it or not, depending on the window.
pub(super) fn picture_size(h: HWND) -> Result<SIZE> {
    let ask: QuerySourceSize = export(QUERY_SOURCE_SIZE)?;
    let mut size = SIZE::default();
    unsafe { ask(h, false.into(), &mut size).ok()? };
    if size.cx <= 0 || size.cy <= 0 {
        return Err(Error::new(windows::Win32::Foundation::E_FAIL, "the window has no picture"));
    }
    Ok(size)
}

fn path(from: &RECT, scene: &Scene) -> Path {
    let (ox, oy) = (scene.mon.left as f32, scene.mon.top as f32);
    let r = |r: &RECT| (r.left as f32 - ox, r.top as f32 - oy, r.right as f32 - ox, r.bottom as f32 - oy);
    let (w, s) = (r(from), r(&scene.slot));
    match scene.edge {
        Edge::Bottom => Path { far: w.1, near: w.3, across: (w.0, w.2), slot: s.1, slot_across: (s.0, s.2) },
        Edge::Left => Path { far: w.2, near: w.0, across: (w.1, w.3), slot: s.2, slot_across: (s.1, s.3) },
        Edge::Right => Path { far: w.0, near: w.2, across: (w.1, w.3), slot: s.0, slot_across: (s.1, s.3) },
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// The plain effect: the whole window gets smaller on its way to the icon.
fn shrink(p: &Path, t: f32) -> Strip {
    let t = t * t * (3.0 - 2.0 * t);
    let size = (p.near - p.far).abs().max(1.0) / (p.across.1 - p.across.0).max(1.0);
    // The window keeps its shape, so it ends as high as its width in the icon allows.
    let end = p.slot + (p.slot - p.far).signum() * (p.slot_across.1 - p.slot_across.0) * size.min(1.0);
    let c = (lerp(p.across.0, p.slot_across.0, t), lerp(p.across.1, p.slot_across.1, t));
    Strip { a0: lerp(p.far, p.slot, t), a1: lerp(p.near, end, t), c0: c, c1: c }
}

/// The matrix the compositor wants, for a picture whose bands run along y (or x, beside a side dock).
fn matrix(a: &Mat3, upright: bool) -> Matrix4x4 {
    let mut m = Matrix4x4 { M33: 1.0, ..Default::default() };
    if upright {
        (m.M11, m.M12, m.M14) = (a[1][1], a[1][0], a[1][2]);
        (m.M21, m.M22, m.M24) = (a[0][1], a[0][0], a[0][2]);
        (m.M41, m.M42, m.M44) = (a[2][1], a[2][0], a[2][2]);
    } else {
        (m.M11, m.M12, m.M14) = (a[0][0], a[0][1], a[0][2]);
        (m.M21, m.M22, m.M24) = (a[1][0], a[1][1], a[1][2]);
        (m.M41, m.M42, m.M44) = (a[2][0], a[2][1], a[2][2]);
    }
    m
}

impl Run {
    fn new(hwnd: isize, scene: Scene, place: Place, opening: bool) -> Result<Self> {
        let source = apps::hwnd(hwnd);
        let size = picture_size(source)?;
        let from = place.under(size);
        unsafe {
            let window = window::create_effect(scene.mon, scene.dock)?;
            Self::build(hwnd, window, scene, from, size, opening).inspect_err(|_| {
                let _ = DestroyWindow(window);
            })
        }
    }

    unsafe fn build(hwnd: isize, window: HWND, scene: Scene, from: RECT, size: SIZE, opening: bool) -> Result<Self> {
        let create: CreateSharedVisual = export(CREATE_SHARED_VISUAL)?;
        let device: IDCompositionDesktopDevice = DCompositionCreateDevice3(None)?;
        let target = device.CreateTargetForHwnd(window, true)?;
        let root: IDCompositionVisual2 = device.CreateVisual()?;
        let whole = device.CreateEffectGroup()?;
        root.SetEffect(&whole)?;
        target.SetRoot(&root)?;

        let upright = scene.edge != Edge::Bottom;
        let (along, across) = if upright { (size.cx, size.cy) } else { (size.cy, size.cx) };
        let count = if scene.genie { STRIPS } else { 1 } as i32;
        let mut run = Self {
            hwnd,
            window,
            scene,
            path: path(&from, &scene),
            size: across as f32,
            bands: Vec::with_capacity(count as usize),
            whole,
            device,
            _target: target,
            t: if opening { 1.0 } else { 0.0 },
            opening,
            last: None,
            landing: None,
            muted: false,
            landed: None,
        };
        for i in 0..count {
            let (a, b) = (along * i / count, along * (i + 1) / count);
            if a == b {
                continue;
            }
            // One pixel of the next band hides the seam between them.
            let end = (b + 1).min(along);
            let (src, dst) = match scene.edge {
                Edge::Bottom => (RECT { left: 0, top: a, right: across, bottom: end }, RECT { left: 0, top: 0, right: across, bottom: end - a }),
                Edge::Right => (RECT { left: a, top: 0, right: end, bottom: across }, RECT { left: 0, top: 0, right: end - a, bottom: across }),
                // Counted from the side away from the Dock, so its bands start at the right.
                Edge::Left => (RECT { left: along - end, top: 0, right: along - a, bottom: across }, RECT { left: b - end, top: 0, right: b - a, bottom: across }),
            };
            let props = DWM_THUMBNAIL_PROPERTIES { dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_RECTSOURCE | DWM_TNP_VISIBLE, rcDestination: dst, rcSource: src, fVisible: true.into(), ..Default::default() };
            let (mut raw, mut thumbnail) = (std::ptr::null_mut(), 0isize);
            create(window, apps::hwnd(hwnd), 0, &props, run.device.as_raw(), &mut raw, &mut thumbnail).ok()?;
            let visual = IDCompositionVisual::from_raw(raw);
            let matrix = run.device.CreateMatrixTransform3D()?;
            visual.SetEffect(&matrix)?;
            root.AddVisual(&visual, false, None)?;
            run.bands.push(Band { matrix, thumbnail, len: (b - a) as f32, _visual: visual });
        }
        Ok(run)
    }

    fn show(&self) -> Result<()> {
        let strips = if self.scene.genie { self.path.strips(self.t, self.bands.len()) } else { vec![shrink(&self.path, self.t)] };
        let fade = if self.scene.genie { 1.0 } else { 1.0 - ((self.t - FADE_FROM) / (1.0 - FADE_FROM)).clamp(0.0, 1.0) };
        unsafe {
            for (band, s) in self.bands.iter().zip(&strips) {
                // Beside a dock on the left the picture's x runs towards the window's far side.
                let s = if self.scene.edge == Edge::Left { Strip { a0: s.a1, a1: s.a0, c0: s.c1, c1: s.c0 } } else { *s };
                band.matrix.SetMatrix(&matrix(&band_matrix(0.0, band.len, self.size, &s), self.scene.edge != Edge::Bottom))?;
            }
            self.whole.SetOpacity2(fade)?;
            self.device.Commit()
        }
    }

    /// Turns Windows' own animation off while the picture stands in for it. Only for that long:
    /// left off, the window would snap when maximized or minimized by its own buttons.
    fn mute(&mut self) {
        set_transitions(self.hwnd, false);
        self.muted = true;
    }

    /// False when the effect is over.
    fn step(&mut self, now: Instant) -> Result<bool> {
        if !unsafe { IsWindow(apps::hwnd(self.hwnd)) }.as_bool() {
            return Ok(false);
        }
        if let Some(asked) = self.landing {
            if self.landed.is_none() && !apps::is_minimized(self.hwnd) {
                self.landed = Some(now);
            }
            let Some(landed) = self.landed else { return Ok((now - asked).as_secs_f32() < LANDING_LIMIT) };
            let left = handover((now - landed).as_secs_f32());
            unsafe {
                self.whole.SetOpacity2(left)?;
                self.device.Commit()?;
            }
            return Ok(left > 0.0);
        }
        let elapsed = self.last.replace(now).map(|last| (now - last).as_secs_f32());
        self.t = advance(self.t, self.opening, elapsed, self.scene.seconds);
        self.show()?;
        if self.opening && self.t == 0.0 {
            self.mute();
            apps::activate(self.hwnd);
            self.landing = Some(now);
        }
        Ok(self.opening || self.t < 1.0)
    }
}

/// How much of the picture still shows, this long after the real window came back.
fn handover(since: f32) -> f32 {
    (1.0 - (since - LANDING_SECONDS) / HANDOVER_SECONDS).clamp(0.0, 1.0)
}

/// Where the effect stands one frame later. `elapsed` is None on the first frame.
fn advance(t: f32, opening: bool, elapsed: Option<f32>, seconds: f32) -> f32 {
    let step = elapsed.map_or(0.0, |e| e.min(LONGEST_STEP)) / seconds;
    (t + if opening { -step } else { step }).clamp(0.0, 1.0)
}

impl Drop for Run {
    fn drop(&mut self) {
        if self.muted {
            set_transitions(self.hwnd, true);
        }
        unsafe {
            for b in &self.bands {
                // Fails only when the window is gone, and its picture with it.
                let _ = DwmUnregisterThumbnail(b.thumbnail);
            }
            if let Err(e) = DestroyWindow(self.window) {
                crate::warn!("dock effect window could not be closed: {e}");
            }
        }
    }
}

/// Whether this Windows has the private functions the effects need.
pub fn supported() -> bool {
    export::<CreateSharedVisual>(CREATE_SHARED_VISUAL).is_ok() && export::<QuerySourceSize>(QUERY_SOURCE_SIZE).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene(edge: Edge, slot: RECT) -> Scene {
        Scene { edge, mon: RECT { left: 0, top: 0, right: 1920, bottom: 1080 }, slot, genie: true, seconds: 0.4, dock: HWND::default() }
    }

    fn apply(m: &Matrix4x4, x: f32, y: f32) -> (f32, f32) {
        let w = x * m.M14 + y * m.M24 + m.M44;
        ((x * m.M11 + y * m.M21 + m.M41) / w, (x * m.M12 + y * m.M22 + m.M42) / w)
    }

    #[test]
    fn the_picture_is_laid_over_the_rectangle_it_was_taken_from() {
        let p = Place { frame: RECT { left: 207, top: 100, right: 993, bottom: 733 }, outer: RECT { left: 200, top: 100, right: 1000, bottom: 740 } };
        assert_eq!(p.under(SIZE { cx: 786, cy: 633 }), p.frame);
        assert_eq!(p.under(SIZE { cx: 800, cy: 640 }), p.outer);
        assert_eq!(p.under(SIZE { cx: 10, cy: 10 }), p.frame);
    }

    /// At the start every band must lie exactly over its part of the real window.
    #[test]
    fn the_picture_starts_exactly_over_the_window_on_every_side() {
        let from = RECT { left: 200, top: 100, right: 1000, bottom: 740 };
        let slots = [
            (Edge::Bottom, RECT { left: 900, top: 1000, right: 950, bottom: 1050 }),
            (Edge::Left, RECT { left: 10, top: 500, right: 60, bottom: 550 }),
            (Edge::Right, RECT { left: 1860, top: 500, right: 1910, bottom: 550 }),
        ];
        for (edge, slot) in slots {
            let p = path(&from, &scene(edge, slot));
            let upright = edge != Edge::Bottom;
            let (along, across) = if upright { (800.0, 640.0) } else { (640.0, 800.0) };
            let len = along / 10.0;
            for (i, s) in p.strips(0.0, 10).iter().enumerate() {
                let s = if edge == Edge::Left { Strip { a0: s.a1, a1: s.a0, c0: s.c1, c1: s.c0 } } else { *s };
                let m = matrix(&band_matrix(0.0, len, across, &s), upright);
                let (x, y) = apply(&m, 0.0, 0.0);
                let want = match edge {
                    Edge::Bottom => (200.0, 100.0 + i as f32 * len),
                    Edge::Right => (200.0 + i as f32 * len, 100.0),
                    Edge::Left => (1000.0 - (i + 1) as f32 * len, 100.0),
                };
                assert!((x - want.0).abs() < 0.05 && (y - want.1).abs() < 0.05, "{edge:?} band {i}: ({x}, {y}) != {want:?}");
            }
        }
    }

    #[test]
    fn neither_the_start_nor_a_hitch_makes_the_picture_leap() {
        assert_eq!(advance(0.0, false, None, 0.26), 0.0);
        assert_eq!(advance(0.0, false, Some(0.2), 0.26), LONGEST_STEP / 0.26);
        assert_eq!(advance(1.0, true, Some(0.007), 0.26), 1.0 - 0.007 / 0.26);
        assert_eq!(advance(0.99, false, Some(0.01), 0.26), 1.0);
    }

    #[test]
    fn the_picture_holds_until_the_window_is_drawn_and_then_melts_away() {
        assert_eq!((handover(0.0), handover(LANDING_SECONDS)), (1.0, 1.0));
        assert!((handover(LANDING_SECONDS + HANDOVER_SECONDS / 2.0) - 0.5).abs() < 0.01);
        assert_eq!(handover(LANDING_SECONDS + HANDOVER_SECONDS), 0.0);
    }

    #[test]
    fn the_plain_effect_ends_in_the_icon() {
        let slot = RECT { left: 900, top: 1000, right: 950, bottom: 1050 };
        let p = path(&RECT { left: 200, top: 100, right: 1000, bottom: 740 }, &scene(Edge::Bottom, slot));
        assert_eq!((shrink(&p, 0.0).a0, shrink(&p, 0.0).a1), (100.0, 740.0));
        let end = shrink(&p, 1.0);
        assert_eq!((end.a0, end.c0), (1000.0, (900.0, 950.0)));
        assert!(end.a1 > 1000.0 && end.a1 <= 1050.0);
    }
}
