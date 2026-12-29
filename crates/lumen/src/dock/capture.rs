//! Reads the Dock's scene back from the compositor, for `--dock-snapshot`: the Dock can be
//! looked at without any window of it ever being shown.

use super::render::d3d;
use std::time::{Duration, Instant};
use windows::core::{Interface, Result};
use windows::Graphics::Capture::{Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D, D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::UI::Composition::Visual;

const PATIENCE: Duration = Duration::from_secs(3);
const BYTES_PER_PIXEL: usize = 4;

/// Premultiplied BGRA rows, top first, of what `visual` shows. `pump` lets this thread's
/// compositor hand over its changes while the frame is awaited.
pub fn pixels(visual: &Visual, size: SizeInt32, pump: &dyn Fn()) -> Result<Vec<u8>> {
    let device = unsafe { d3d(D3D_DRIVER_TYPE_HARDWARE)? };
    let shared: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&device.cast::<IDXGIDevice>()?)? }.cast()?;
    let item = GraphicsCaptureItem::CreateFromVisual(visual)?;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&shared, DirectXPixelFormat::B8G8R8A8UIntNormalized, 1, size)?;
    let session = pool.CreateCaptureSession(&item)?;
    session.StartCapture()?;
    let frame = first_frame(&pool, pump)?;
    let texture: ID3D11Texture2D = unsafe { frame.Surface()?.cast::<IDirect3DDxgiInterfaceAccess>()?.GetInterface()? };
    let rows = unsafe { read(&device, &texture, size) };
    session.Close()?;
    pool.Close()?;
    rows
}

fn first_frame(pool: &Direct3D11CaptureFramePool, pump: &dyn Fn()) -> Result<Direct3D11CaptureFrame> {
    let start = Instant::now();
    loop {
        pump();
        match pool.TryGetNextFrame() {
            Ok(frame) => return Ok(frame),
            Err(e) if start.elapsed() > PATIENCE => return Err(e),
            Err(_) => std::thread::sleep(super::FRAME),
        }
    }
}

unsafe fn read(device: &ID3D11Device, texture: &ID3D11Texture2D, size: SizeInt32) -> Result<Vec<u8>> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    texture.GetDesc(&mut desc);
    (desc.Usage, desc.BindFlags, desc.MiscFlags) = (D3D11_USAGE_STAGING, 0, 0);
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
    let mut staging = None;
    device.CreateTexture2D(&desc, None, Some(&mut staging))?;
    let staging = staging.ok_or_else(windows::core::Error::from_win32)?;
    let context = device.GetImmediateContext()?;
    context.CopyResource(&staging, texture);
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
    let width = size.Width as usize * BYTES_PER_PIXEL;
    let mut out = Vec::with_capacity(width * size.Height as usize);
    for y in 0..size.Height as usize {
        let row = mapped.pData.cast::<u8>().add(y * mapped.RowPitch as usize);
        out.extend_from_slice(std::slice::from_raw_parts(row, width));
    }
    context.Unmap(&staging, 0);
    Ok(out)
}
