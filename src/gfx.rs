use windows::{
    UI::Composition::{CompositionGraphicsDevice, Compositor},
    Win32::{
        Foundation::HMODULE,
        Graphics::{Direct2D::*, Direct3D::*, Direct3D11::*, DirectWrite::*, Dxgi::*},
        System::WinRT::Composition::ICompositorInterop,
    },
    core::*,
};

use crate::{Renderer, log};

pub struct Devices {
    pub d3d: ID3D11Device,
    pub ctx: ID3D11DeviceContext,
    pub dxgi_factory: IDXGIFactory2,
    pub dwrite: IDWriteFactory,
    // Only for creating bitmaps; all drawing goes through canvases.
    pub d2d: ID2D1DeviceContext,
    pub compositor: Compositor,
    pub comp_gfx: CompositionGraphicsDevice,
    dxgi_device: IDXGIDevice3,
}

impl Devices {
    pub fn new(renderer: Renderer) -> Result<Self> {
        unsafe {
            // Software (WARP) is the default on purpose. We only draw when
            // something changes, so the CPU cost is nil, and not loading a GPU
            // driver into the process cut private memory from 64 MB to 11 MB
            // on the Intel UHD machine this was measured on. The system
            // compositor still does all blending and animation on the GPU.
            let adapter: Option<IDXGIAdapter> = match renderer {
                Renderer::Software => None,
                // On a laptop with two GPUs, never wake the discrete card.
                Renderer::Gpu => CreateDXGIFactory1::<IDXGIFactory6>()
                    .and_then(|f| {
                        f.EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_MINIMUM_POWER)
                    })
                    .ok(),
            };
            let driver = match (renderer, &adapter) {
                (Renderer::Software, _) => D3D_DRIVER_TYPE_WARP,
                (Renderer::Gpu, Some(_)) => D3D_DRIVER_TYPE_UNKNOWN,
                (Renderer::Gpu, None) => D3D_DRIVER_TYPE_HARDWARE,
            };
            let (mut d3d, mut ctx) = (None, None);
            D3D11CreateDevice(
                adapter.as_ref(),
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                Some(&mut ctx),
            )?;
            let (d3d, ctx) = (d3d.unwrap(), ctx.unwrap());
            let dxgi_device: IDXGIDevice3 = d3d.cast()?;
            let dxgi_factory: IDXGIFactory2 = dxgi_device.GetAdapter()?.GetParent()?;
            if let Ok(desc) = dxgi_device.GetAdapter()?.GetDesc() {
                log!(
                    "renderer: {}",
                    String::from_utf16_lossy(&desc.Description).trim_end_matches('\0')
                );
            }

            let d2d_factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d_device = d2d_factory.CreateDevice(&dxgi_device)?;
            let d2d = d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;

            let compositor = Compositor::new()?;
            let comp_gfx = compositor
                .cast::<ICompositorInterop>()?
                .CreateGraphicsDevice(&d2d_device)?;
            Ok(Self {
                d3d,
                ctx,
                dxgi_factory,
                dwrite,
                d2d,
                compositor,
                comp_gfx,
                dxgi_device,
            })
        }
    }

    // Hands driver-side scratch memory back once a burst of drawing is done.
    pub fn trim(&self) {
        unsafe {
            self.ctx.Flush();
            self.dxgi_device.Trim();
        }
    }
}
