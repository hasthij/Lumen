//! The Dock's picture, handed to the compositor as a handful of layers.
//!
//! Every icon is drawn once, into its own texture. After that a frame only moves, scales and
//! fades those layers, which the compositor (DWM) does on the GPU together with the rest of
//! the desktop. Lumen itself never paints pixels while the Dock animates, so it stays smooth
//! while a game, a video call or a screen recording is using the machine.

use windows::core::{Interface, Result};
use windows::Foundation::Numerics::{Vector2, Vector3};
use windows::Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat};
use windows::Graphics::SizeInt32;
use windows::System::DispatcherQueueController;
use windows::Win32::Foundation::{HMODULE, HWND, POINT};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS, D3D11_SDK_VERSION};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIDevice3};
use windows::Win32::System::WinRT::Composition::{ICompositionDrawingSurfaceInterop, ICompositorDesktopInterop, ICompositorInterop};
use windows::Win32::System::WinRT::{CreateDispatcherQueueController, DispatcherQueueOptions, DQTAT_COM_STA, DQTYPE_THREAD_CURRENT};
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::*;

use super::art::{Art, Pen};

/// `DWMWA_USE_HOSTBACKDROPBRUSH`: lets the window's compositor see what is behind it.
const USE_HOST_BACKDROP: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(17);

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn inflate(self, d: f32) -> Self {
        Self::new(self.x - d, self.y - d, self.w + 2.0 * d, self.h + 2.0 * d)
    }

}

/// The compositor needs a dispatcher queue on its thread. Created once, kept for the thread's life.
pub fn dispatcher_queue() -> Result<DispatcherQueueController> {
    let options = DispatcherQueueOptions { dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32, threadType: DQTYPE_THREAD_CURRENT, apartmentType: DQTAT_COM_STA };
    unsafe { CreateDispatcherQueueController(options) }
}

/// One layer. Remembers what it was last told, so an unchanged layer costs nothing.
pub struct Sprite {
    visual: SpriteVisual,
    rect: Rect,
    opacity: f32,
}

impl Sprite {
    pub(super) fn new(comp: &Compositor, parent: &VisualCollection) -> Result<Self> {
        let visual = comp.CreateSpriteVisual()?;
        visual.SetOpacity(0.0)?;
        parent.InsertAtTop(&visual)?;
        Ok(Self { visual, rect: Rect::default(), opacity: 0.0 })
    }

    pub fn place(&mut self, r: Rect) -> Result<()> {
        if (r.x, r.y) != (self.rect.x, self.rect.y) {
            self.visual.SetOffset(Vector3 { X: r.x, Y: r.y, Z: 0.0 })?;
        }
        if (r.w, r.h) != (self.rect.w, self.rect.h) {
            self.visual.SetSize(Vector2 { X: r.w, Y: r.h })?;
        }
        self.rect = r;
        Ok(())
    }

    pub fn fade(&mut self, opacity: f32) -> Result<()> {
        if opacity != self.opacity {
            self.visual.SetOpacity(opacity)?;
            self.opacity = opacity;
        }
        Ok(())
    }

    pub fn paint(&self, brush: &CompositionBrush) -> Result<()> {
        self.visual.SetBrush(brush)
    }
}

/// An item's layers: the icon and the dot that says it is running.
pub struct Face {
    pub icon: Sprite,
    pub dot: Sprite,
    painted: bool,
    picture: Option<Picture>,
    zoomed: bool,
}

/// The two copies of one item's art, see `Renderer::icon`.
#[derive(Clone)]
pub struct Picture {
    pub rest: CompositionBrush,
    pub big: CompositionBrush,
}

impl Picture {
    /// Art that never grows.
    pub fn flat(brush: CompositionBrush) -> Self {
        Self { rest: brush.clone(), big: brush }
    }
}

impl Face {
    pub fn painted(&self) -> bool {
        self.painted
    }

    pub fn paint(&mut self, picture: &Picture) -> Result<()> {
        self.painted = true;
        self.picture = Some(picture.clone());
        self.icon.paint(if self.zoomed { &picture.big } else { &picture.rest })
    }

    /// Switches to the large copy while the item is bigger than at rest.
    pub fn zoom(&mut self, zoomed: bool) -> Result<()> {
        if zoomed == self.zoomed {
            return Ok(());
        }
        self.zoomed = zoomed;
        match &self.picture {
            Some(p) => self.icon.paint(if zoomed { &p.big } else { &p.rest }),
            None => Ok(()),
        }
    }
}

/// How the panel looks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Style {
    pub radius: f32,
    pub tint: [f32; 3],
    pub opacity: f32,
    pub blur: bool,
    pub scale: f32,
}

struct Panel {
    blur: Sprite,
    clip: RectangleClip,
    glass: Sprite,
    shadow: Sprite,
    /// How far the shadow reaches past the panel.
    reach: f32,
}

pub struct Renderer {
    comp: Compositor,
    device: CompositionGraphicsDevice,
    d3d: ID3D11Device,
    d2d: ID2D1Device,
    art: Art,
    // Dropping the target disconnects the window, so it is held for as long as the scene.
    _target: DesktopWindowTarget,
    stage: ContainerVisual,
    slide: Vector2,
    faces: VisualCollection,
    panel: Panel,
    dot: CompositionBrush,
    /// What the Dock draws straight onto the panel.
    ink: [f32; 3],
    pub label: Sprite,
}

impl Renderer {
    pub fn new(hwnd: HWND) -> Result<Self> {
        let comp = Compositor::new()?;
        let (d3d, d2d, device, factory) = unsafe { graphics_device(&comp)? };
        let target = unsafe { comp.cast::<ICompositorDesktopInterop>()?.CreateDesktopWindowTarget(hwnd, true)? };
        unsafe {
            let on: i32 = 1;
            // Only affects the blur; without it the panel is a plain tint.
            if let Err(e) = DwmSetWindowAttribute(hwnd, USE_HOST_BACKDROP, &on as *const i32 as *const _, 4) {
                crate::warn!("dock blur is not available: {e}");
            }
        }
        let stage = comp.CreateContainerVisual()?;
        target.SetRoot(&stage)?;
        let layers = stage.Children()?;
        let shadow = Sprite::new(&comp, &layers)?;
        let blur = Sprite::new(&comp, &layers)?;
        let clip = comp.CreateRectangleClip()?;
        blur.visual.SetClip(&clip)?;
        blur.paint(&comp.CreateHostBackdropBrush()?.cast()?)?;
        let glass = Sprite::new(&comp, &layers)?;
        let row = comp.CreateContainerVisual()?;
        layers.InsertAtTop(&row)?;
        let label = Sprite::new(&comp, &layers)?;
        let art = Art::new(factory)?;
        let dot = comp.CreateColorBrush()?.cast()?;
        let mut r = Self {
            faces: row.Children()?,
            panel: Panel { blur, clip, glass, shadow, reach: 0.0 },
            comp,
            device,
            d3d,
            d2d,
            art,
            _target: target,
            stage,
            slide: Vector2::default(),
            dot,
            ink: crate::look::ink(false),
            label,
        };
        r.dot = r.picture(DOT_PX, DOT_PX, &|p| p.dot(DOT_PX as f32, r.ink))?;
        Ok(r)
    }

    /// Gives back what drawing left cached. Pictures already made stay.
    pub fn trim(&self) {
        unsafe {
            self.d2d.ClearResources(0);
            let context = self.d3d.GetImmediateContext();
            match context.and_then(|c| {
                c.ClearState();
                c.Flush();
                self.d3d.cast::<IDXGIDevice3>()
            }) {
                Ok(device) => device.Trim(),
                Err(e) => crate::warn!("dock keeps its drawing caches: {e}"),
            }
        }
    }

    /// The whole scene and its size, for reading it back.
    pub fn scene(&self, size: SizeInt32) -> Result<Visual> {
        self.stage.SetSize(Vector2 { X: size.Width as f32, Y: size.Height as f32 })?;
        self.stage.cast()
    }

    pub(super) fn compositor(&self) -> &Compositor {
        &self.comp
    }

    /// A picture of its own on another window, sharing this one's drawing.
    pub(super) fn target(&self, hwnd: HWND) -> Result<(DesktopWindowTarget, ContainerVisual)> {
        let interop: ICompositorDesktopInterop = self.comp.cast()?;
        let target = unsafe { interop.CreateDesktopWindowTarget(hwnd, true)? };
        let on: i32 = 1;
        if let Err(e) = unsafe { DwmSetWindowAttribute(hwnd, USE_HOST_BACKDROP, &on as *const i32 as *const _, 4) } {
            crate::warn!("no blur behind the window: {e}");
        }
        let root = self.comp.CreateContainerVisual()?;
        target.SetRoot(&root)?;
        Ok((target, root))
    }

    pub fn art(&self) -> &Art {
        &self.art
    }

    /// Moves everything at once (auto-hide).
    pub fn slide(&mut self, x: f32, y: f32) -> Result<()> {
        let to = Vector2 { X: x, Y: y };
        if to != self.slide {
            self.stage.SetOffset(Vector3 { X: x, Y: y, Z: 0.0 })?;
            self.slide = to;
        }
        Ok(())
    }

    pub fn set_style(&mut self, s: &Style) -> Result<()> {
        let ink = crate::look::ink(crate::look::is_light(s.tint, s.opacity));
        if ink != self.ink {
            self.ink = ink;
            self.dot = self.picture(DOT_PX, DOT_PX, &|p| p.dot(DOT_PX as f32, ink))?;
        }
        let reach = (18.0 * s.scale).round();
        let corner = s.radius.ceil() + 2.0;
        let side = (corner * 2.0 + 2.0) as i32;
        let glass = self.picture(side, side, &|p| p.glass(side as f32, s))?;
        self.panel.glass.paint(&self.nine_grid(&glass, corner)?)?;
        let shadow_side = side + 2 * reach as i32;
        let shadow = self.picture(shadow_side, shadow_side, &|p| p.shadow(shadow_side as f32, reach, s.radius))?;
        let grid = self.comp.CreateNineGridBrush()?;
        grid.SetSource(&shadow)?;
        grid.SetInsets(corner + reach)?;
        // The middle would darken the glass.
        grid.SetIsCenterHollow(true)?;
        self.panel.shadow.paint(&grid.cast()?)?;
        self.panel.reach = reach;
        let r = Vector2 { X: s.radius, Y: s.radius };
        let c = &self.panel.clip;
        c.SetTopLeftRadius(r)?;
        c.SetTopRightRadius(r)?;
        c.SetBottomLeftRadius(r)?;
        c.SetBottomRightRadius(r)?;
        self.panel.blur.fade(if s.blur { 1.0 } else { 0.0 })?;
        self.panel.glass.fade(1.0)?;
        self.panel.shadow.fade(1.0)
    }

    /// Why the graphics device is gone (driver update, GPU reset), which empties every
    /// surface without any drawing call failing.
    pub fn removed(&self) -> Option<windows::core::Error> {
        unsafe { self.d3d.GetDeviceRemovedReason().err() }
    }

    pub fn set_panel(&mut self, r: Rect) -> Result<()> {
        let p = &mut self.panel;
        if p.glass.rect == r {
            return Ok(());
        }
        if (p.blur.rect.w, p.blur.rect.h) != (r.w, r.h) {
            p.clip.SetRight(r.w)?;
            p.clip.SetBottom(r.h)?;
        }
        p.blur.place(r)?;
        p.glass.place(r)?;
        p.shadow.place(r.inflate(p.reach))
    }

    pub fn ink(&self) -> [f32; 3] {
        self.ink
    }

    /// Gives a face the dot of the current style.
    pub fn repaint_dot(&self, f: &Face) -> Result<()> {
        f.dot.paint(&self.dot)
    }

    pub fn add_face(&self) -> Result<Face> {
        let icon = Sprite::new(&self.comp, &self.faces)?;
        let dot = Sprite::new(&self.comp, &self.faces)?;
        dot.paint(&self.dot)?;
        Ok(Face { icon, dot, painted: false, picture: None, zoomed: false })
    }

    pub fn remove_face(&self, f: &Face) -> Result<()> {
        self.faces.Remove(&f.icon.visual)?;
        self.faces.Remove(&f.dot.visual)
    }

    /// Draws a dragged icon above its neighbours.
    pub fn raise_face(&self, f: &Face) -> Result<()> {
        self.faces.Remove(&f.icon.visual)?;
        self.faces.InsertAtTop(&f.icon.visual)
    }

    fn nine_grid(&self, source: &CompositionBrush, inset: f32) -> Result<CompositionBrush> {
        let grid = self.comp.CreateNineGridBrush()?;
        grid.SetSource(source)?;
        grid.SetInsets(inset)?;
        grid.cast()
    }

    /// A picture shown at exactly its own size.
    pub fn picture(&self, w: i32, h: i32, draw: &dyn Fn(&Pen) -> Result<()>) -> Result<CompositionBrush> {
        self.scaled(w, h, 1.0, draw)
    }

    /// A picture that is magnified: a copy at exactly its rest size, so it is sharp while the
    /// Dock is at rest, and one at the largest size it grows to. The compositor cannot mipmap a
    /// brush, so the two are swapped instead.
    pub fn icon(&self, w: i32, h: i32, zoom: f32, draw: &dyn Fn(&Pen) -> Result<()>) -> Result<Picture> {
        let rest = self.scaled(w, h, 1.0, draw)?;
        let big = if zoom > 1.0 { self.scaled(w, h, zoom, draw)? } else { rest.clone() };
        Ok(Picture { rest, big })
    }

    fn scaled(&self, w: i32, h: i32, zoom: f32, draw: &dyn Fn(&Pen) -> Result<()>) -> Result<CompositionBrush> {
        let size = SizeInt32 { Width: (w as f32 * zoom).ceil() as i32, Height: (h as f32 * zoom).ceil() as i32 };
        let surface = self.device.CreateDrawingSurface2(size, DirectXPixelFormat::B8G8R8A8UIntNormalized, DirectXAlphaMode::Premultiplied)?;
        self.draw(&surface, size, zoom, draw)?;
        self.brush(&surface.cast()?, CompositionBitmapInterpolationMode::Linear)
    }

    fn brush(&self, surface: &ICompositionSurface, mode: CompositionBitmapInterpolationMode) -> Result<CompositionBrush> {
        let brush = self.comp.CreateSurfaceBrushWithSurface(surface)?;
        brush.SetStretch(CompositionStretch::Fill)?;
        brush.SetBitmapInterpolationMode(mode)?;
        brush.cast()
    }

    fn draw(&self, surface: &CompositionDrawingSurface, size: SizeInt32, scale: f32, draw: &dyn Fn(&Pen) -> Result<()>) -> Result<()> {
        let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
        unsafe {
            let mut at = POINT::default();
            let dc: ID2D1DeviceContext = interop.BeginDraw(None, &mut at)?;
            dc.SetDpi(96.0, 96.0);
            // Surfaces share one atlas texture: without a clip, `Clear` reaches the neighbours.
            dc.SetTransform(&windows::Foundation::Numerics::Matrix3x2::identity());
            let (left, top) = (at.x as f32, at.y as f32);
            let area = D2D_RECT_F { left, top, right: left + size.Width as f32, bottom: top + size.Height as f32 };
            dc.PushAxisAlignedClip(&area, D2D1_ANTIALIAS_MODE_ALIASED);
            dc.SetTransform(&windows::Foundation::Numerics::Matrix3x2 { M11: scale, M12: 0.0, M21: 0.0, M22: scale, M31: at.x as f32, M32: at.y as f32 });
            dc.Clear(Some(&D2D1_COLOR_F::default()));
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let done = draw(&Pen::new(&dc, &self.art));
            dc.PopAxisAlignedClip();
            interop.EndDraw()?;
            done
        }
    }
}

/// Texture size of the running dot; it is shown smaller.
const DOT_PX: i32 = 16;

pub(super) unsafe fn d3d(kind: D3D_DRIVER_TYPE) -> Result<ID3D11Device> {
    let mut device = None;
    // The driver's own worker threads cost several MB and a dock of a few sprites gains nothing from them.
    let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS;
    D3D11CreateDevice(None, kind, HMODULE::default(), flags, None, D3D11_SDK_VERSION, Some(&mut device), None, None)?;
    device.ok_or_else(windows::core::Error::from_win32)
}

/// The compositor's drawing device and the Direct2D factory behind it. Geometry and strokes must
/// come from that factory: one from another spoils every surface until the next commit.
unsafe fn graphics_device(comp: &Compositor) -> Result<(ID3D11Device, ID2D1Device, CompositionGraphicsDevice, ID2D1Factory)> {
    // Icons are drawn once and animated by DWM on the GPU, so drawing them in software costs
    // nothing per frame and leaves the graphics driver (some 50 MB) out of this process.
    let device = d3d(D3D_DRIVER_TYPE_WARP).or_else(|_| d3d(D3D_DRIVER_TYPE_HARDWARE))?;
    let d2d = D2D1CreateDevice(&device.cast::<IDXGIDevice>()?, None)?;
    let composed = comp.cast::<ICompositorInterop>()?.CreateGraphicsDevice(&d2d)?;
    let factory = d2d.GetFactory()?;
    Ok((device, d2d, composed, factory))
}
