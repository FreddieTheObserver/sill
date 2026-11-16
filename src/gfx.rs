use std::time::Duration;
use windows::{
    UI::{
        Color,
        Composition::{Desktop::DesktopWindowTarget, *},
    },
    Win32::{
        Foundation::*,
        Graphics::{Direct2D::*, Direct3D::*, Direct3D11::*, DirectWrite::*, Dxgi::*},
        System::WinRT::Composition::{ICompositorDesktopInterop, ICompositorInterop},
    },
    core::*,
};

use windows_numerics::{Vector2, Vector3};

use crate::{
    DebugView, Renderer,
    glass::{Glass, Params},
    log, wallpaper,
    widgets::{Clock, Cpu, TextStyle},
};

// Layout, in device-independent pixels.
pub const BAR_HEIGHT: f32 = 44.0;
pub const MARGIN: f32 = 8.0;
const RADIUS: f32 = 18.0;
const PADDING: f32 = 18.0;
const BEVEL: f32 = 14.0;
const REFRACTION: f32 = 16.0;
const BLUR: f32 = 2.2;
const STRIP_MARGIN: f32 = 28.0;
const TINT: [f32; 4] = [0.015, 0.015, 0.02, 0.30];

pub struct Devices {
    pub d3d: ID3D11Device,
    pub ctx: ID3D11DeviceContext,
    pub dxgi_factory: IDXGIFactory2,
    pub dwrite: IDWriteFactory,
    pub compositor: Compositor,
    pub comp_gfx: CompositionGraphicsDevice,
    dxgi_device: IDXGIDevice3,
}

impl Devices {
    fn new(renderer: Renderer) -> Result<Self> {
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
            let d2d = d2d_factory.CreateDevice(&dxgi_device)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;

            let compositor = Compositor::new()?;
            let comp_gfx = compositor
                .cast::<ICompositorInterop>()?
                .CreateGraphicsDevice(&d2d)?;
            Ok(Self {
                d3d,
                ctx,
                dxgi_factory,
                dwrite,
                compositor,
                comp_gfx,
                dxgi_device,
            })
        }
    }

    // Hands driver-side scratch memory back once a burst of drawing is done.
    fn trim(&self) {
        unsafe {
            self.ctx.Flush();
            self.dxgi_device.Trim();
        }
    }
}

#[derive(Default)]
struct Geometry {
    scale: f32,
    window: RECT,
    monitor: RECT,
    pill: RECT,
}

impl Geometry {
    fn px(&self, dip: f32) -> i32 {
        (dip * self.scale).round() as i32
    }
}

pub struct Scene {
    dev: Devices,
    _target: DesktopWindowTarget,
    root: ContainerVisual,
    content: ContainerVisual,
    glass: Glass,
    highlight: SpriteVisual,
    highlight_shape: CompositionRoundedRectangleGeometry,
    clock: Clock,
    cpu: Cpu,
    style: Option<TextStyle>,
    geo: Geometry,
    strip_rect: RECT,
    hit: [RECT; 2],
    hovered: Option<usize>,
    debug: DebugView,
}

fn ms(value: u64) -> windows::Foundation::TimeSpan {
    Duration::from_millis(value).into()
}

impl Scene {
    pub fn new(hwnd: HWND, renderer: Renderer, debug: DebugView) -> Result<Self> {
        let dev = Devices::new(renderer)?;
        let c = &dev.compositor;
        let target = unsafe {
            c.cast::<ICompositorDesktopInterop>()?
                .CreateDesktopWindowTarget(hwnd, false)?
        };

        let root = c.CreateContainerVisual()?;
        let content = c.CreateContainerVisual()?;
        let glass = Glass::new(&dev)?;

        let highlight = c.CreateSpriteVisual()?;
        highlight.SetBrush(&c.CreateColorBrushWithColor(Color {
            A: 34,
            R: 255,
            G: 255,
            B: 255,
        })?)?;
        highlight.SetOpacity(0.0)?;
        let highlight_shape = c.CreateRoundedRectangleGeometry()?;
        highlight.SetClip(&c.CreateGeometricClipWithGeometry(&highlight_shape)?)?;

        let clock = Clock::new(&dev)?;
        let cpu = Cpu::new(&dev)?;

        let layers = root.Children()?;
        layers.InsertAtTop(&glass.visual)?;
        layers.InsertAtTop(&highlight)?;
        layers.InsertAtTop(&content)?;
        content.Children()?.InsertAtTop(&cpu.canvas.visual)?;
        content.Children()?.InsertAtTop(&clock.canvas.visual)?;
        target.SetRoot(&root)?;

        Ok(Self {
            dev,
            _target: target,
            root,
            content,
            glass,
            highlight,
            highlight_shape,
            clock,
            cpu,
            style: None,
            geo: Geometry::default(),
            strip_rect: RECT::default(),
            hit: [RECT::default(); 2],
            hovered: None,
            debug,
        })
    }

    // Called whenever the window rect, monitor or DPI changes.
    pub fn layout(&mut self, window: RECT, monitor: RECT, scale: f32) -> Result<()> {
        let (w, h) = (window.right - window.left, window.bottom - window.top);
        let mut geo = Geometry {
            scale,
            window,
            monitor,
            pill: RECT::default(),
        };
        let margin = geo.px(MARGIN);
        geo.pill = RECT {
            left: margin,
            top: margin,
            right: w - margin,
            bottom: h - margin,
        };
        self.geo = geo;

        let size = Vector2 {
            X: w as f32,
            Y: h as f32,
        };
        self.root.SetSize(size)?;
        self.content.SetSize(size)?;
        self.glass.resize(&self.dev, w as u32, h as u32)?;
        self.style = Some(TextStyle::new(&self.dev, scale)?);

        self.reload_wallpaper()?;
        self.redraw_widgets(true)?;
        self.dev.trim();
        Ok(())
    }

    pub fn reload_wallpaper(&mut self) -> Result<()> {
        let g = &self.geo;
        let pad = g.px(STRIP_MARGIN);
        self.strip_rect = RECT {
            left: (g.window.left - pad).max(g.monitor.left),
            top: (g.window.top - pad).max(g.monitor.top),
            right: (g.window.right + pad).min(g.monitor.right),
            bottom: (g.window.bottom + pad).min(g.monitor.bottom),
        };
        let strip = wallpaper::load(g.monitor, self.strip_rect);
        self.glass.set_strip(&self.dev, &strip)?;
        self.render_glass()?;
        self.dev.trim();
        Ok(())
    }

    fn render_glass(&self) -> Result<()> {
        let g = &self.geo;
        let s = g.scale;
        let params = Params {
            window_size: [
                (g.window.right - g.window.left) as f32,
                (g.window.bottom - g.window.top) as f32,
            ],
            pill_origin: [g.pill.left as f32, g.pill.top as f32],
            pill_size: [
                (g.pill.right - g.pill.left) as f32,
                (g.pill.bottom - g.pill.top) as f32,
            ],
            strip_origin: [
                (self.strip_rect.left - g.window.left) as f32,
                (self.strip_rect.top - g.window.top) as f32,
            ],
            strip_size: [
                (self.strip_rect.right - self.strip_rect.left) as f32,
                (self.strip_rect.bottom - self.strip_rect.top) as f32,
            ],
            radius: RADIUS * s,
            bevel: BEVEL * s,
            tint: TINT,
            refraction: REFRACTION * s,
            blur_lod: (BLUR * s).log2().max(0.0),
            scale: s,
            debug_mode: (self.debug == DebugView::Passthrough) as u32,
        };
        self.glass
            .render(&self.dev, &params, self.debug == DebugView::Clear)
    }

    fn redraw_widgets(&mut self, force: bool) -> Result<()> {
        let Some(style) = &self.style else {
            return Ok(());
        };
        let g = &self.geo;
        let height = g.pill.bottom - g.pill.top;
        self.clock.update(&self.dev, style, height, force)?;
        if force {
            self.cpu.draw(&self.dev, style, height)?;
        }

        let padding = g.px(PADDING);
        let cpu_x = g.pill.left + padding;
        let clock_x = g.pill.right - padding - self.clock.canvas.size.0;
        let y = g.pill.top as f32;
        self.cpu.canvas.visual.SetOffset(Vector3 {
            X: cpu_x as f32,
            Y: y,
            Z: 0.0,
        })?;
        self.clock.canvas.visual.SetOffset(Vector3 {
            X: clock_x as f32,
            Y: y,
            Z: 0.0,
        })?;

        let (inset_x, inset_y) = (g.px(10.0), g.px(6.0));
        let hit = |x: i32, width: i32| RECT {
            left: x - inset_x,
            top: g.pill.top + inset_y,
            right: x + width + inset_x,
            bottom: g.pill.bottom - inset_y,
        };
        self.hit = [
            hit(cpu_x, self.cpu.canvas.size.0),
            hit(clock_x, self.clock.canvas.size.0),
        ];
        Ok(())
    }

    pub fn tick_clock(&mut self) {
        if let Err(e) = self.redraw_widgets(false) {
            log!("clock update failed: {e}");
        }
    }

    pub fn tick_cpu(&mut self) {
        self.cpu.sample();
        let Some(style) = &self.style else { return };
        let height = self.geo.pill.bottom - self.geo.pill.top;
        if let Err(e) = self.cpu.draw(&self.dev, style, height) {
            log!("cpu update failed: {e}");
        }
    }

    pub fn prime_cpu(&mut self) {
        self.cpu.sample();
    }

    fn fade(&self, visual: &SpriteVisual, to: f32, duration_ms: u64) -> Result<()> {
        let animation = self.dev.compositor.CreateScalarKeyFrameAnimation()?;
        animation.InsertKeyFrame(1.0, to)?;
        animation.SetDuration(ms(duration_ms))?;
        visual.StartAnimation(h!("Opacity"), &animation)
    }

    // `point` is in window pixels, or None when the pointer has left the dock.
    pub fn hover(&mut self, point: Option<(i32, i32)>) -> Result<()> {
        let over = point.and_then(|(x, y)| {
            self.hit
                .iter()
                .position(|r| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
        });
        if over == self.hovered {
            return Ok(());
        }
        self.hovered = over;
        match over {
            Some(index) => {
                let r = self.hit[index];
                let size = Vector2 {
                    X: (r.right - r.left) as f32,
                    Y: (r.bottom - r.top) as f32,
                };
                let corner = 10.0 * self.geo.scale;
                self.highlight.SetOffset(Vector3 {
                    X: r.left as f32,
                    Y: r.top as f32,
                    Z: 0.0,
                })?;
                self.highlight.SetSize(size)?;
                self.highlight_shape.SetSize(size)?;
                self.highlight_shape.SetCornerRadius(Vector2 {
                    X: corner,
                    Y: corner,
                })?;
                self.fade(&self.highlight, 1.0, 110)
            }
            None => self.fade(&self.highlight, 0.0, 220),
        }
    }

    // Both animations run inside the system compositor, not on our thread.
    pub fn play_intro(&self) -> Result<()> {
        let c = &self.dev.compositor;
        let ease = c.CreateCubicBezierEasingFunction(
            Vector2 { X: 0.16, Y: 1.0 },
            Vector2 { X: 0.3, Y: 1.0 },
        )?;

        let fade = c.CreateScalarKeyFrameAnimation()?;
        fade.InsertKeyFrame(0.0, 0.0)?;
        fade.InsertKeyFrameWithEasingFunction(1.0, 1.0, &ease)?;
        fade.SetDuration(ms(420))?;
        self.root.StartAnimation(h!("Opacity"), &fade)?;

        let rise = c.CreateVector3KeyFrameAnimation()?;
        rise.InsertKeyFrame(
            0.0,
            Vector3 {
                X: 0.0,
                Y: 10.0 * self.geo.scale,
                Z: 0.0,
            },
        )?;
        rise.InsertKeyFrameWithEasingFunction(
            1.0,
            Vector3 {
                X: 0.0,
                Y: 0.0,
                Z: 0.0,
            },
            &ease,
        )?;
        rise.SetDuration(ms(520))?;
        self.content.StartAnimation(h!("Offset"), &rise)
    }
}
