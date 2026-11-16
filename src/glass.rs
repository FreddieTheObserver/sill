use std::mem::size_of;
use windows::{
    UI::Composition::SpriteVisual,
    Win32::{
        Graphics::{
            Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
        System::WinRT::Composition::ICompositorInterop,
    },
    core::*,
};

use windows_numerics::Vector2;

use crate::{gfx::Devices, wallpaper::Strip};

static VS_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/glass_vs.cso"));
static PS_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/glass_ps.cso"));

// Mirrors the cbuffer in shaders/glass.hlsl, including its 16-byte packing.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Params {
    pub window_size: [f32; 2],
    pub pill_origin: [f32; 2],
    pub pill_size: [f32; 2],
    pub strip_origin: [f32; 2],
    pub strip_size: [f32; 2],
    pub radius: f32,
    pub bevel: f32,
    pub tint: [f32; 4],
    pub refraction: f32,
    pub blur_lod: f32,
    pub scale: f32,
    pub debug_mode: u32,
}

pub struct Glass {
    pub visual: SpriteVisual,
    swapchain: Option<IDXGISwapChain1>,
    size: (u32, u32),
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    constants: ID3D11Buffer,
    strip: Option<ID3D11ShaderResourceView>,
}

impl Glass {
    pub fn new(dev: &Devices) -> Result<Self> {
        unsafe {
            let (mut vs, mut ps, mut sampler, mut constants) = (None, None, None, None);
            dev.d3d.CreateVertexShader(VS_BYTES, None, Some(&mut vs))?;
            dev.d3d.CreatePixelShader(PS_BYTES, None, Some(&mut ps))?;
            dev.d3d.CreateSamplerState(
                &D3D11_SAMPLER_DESC {
                    Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                    AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                    MaxLOD: D3D11_FLOAT32_MAX,
                    ..Default::default()
                },
                Some(&mut sampler),
            )?;
            dev.d3d.CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: size_of::<Params>() as u32,
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    ..Default::default()
                },
                None,
                Some(&mut constants),
            )?;
            Ok(Self {
                visual: dev.compositor.CreateSpriteVisual()?,
                swapchain: None,
                size: (0, 0),
                vs: vs.unwrap(),
                ps: ps.unwrap(),
                sampler: sampler.unwrap(),
                constants: constants.unwrap(),
                strip: None,
            })
        }
    }

    pub fn resize(&mut self, dev: &Devices, width: u32, height: u32) -> Result<()> {
        if (width, height) == self.size {
            return Ok(());
        }
        unsafe {
            match &self.swapchain {
                Some(swapchain) => swapchain.ResizeBuffers(
                    2,
                    width,
                    height,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_SWAP_CHAIN_FLAG(0),
                )?,
                None => {
                    let swapchain = dev.dxgi_factory.CreateSwapChainForComposition(
                        &dev.d3d,
                        &DXGI_SWAP_CHAIN_DESC1 {
                            Width: width,
                            Height: height,
                            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                            SampleDesc: DXGI_SAMPLE_DESC {
                                Count: 1,
                                Quality: 0,
                            },
                            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                            BufferCount: 2,
                            Scaling: DXGI_SCALING_STRETCH,
                            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                            ..Default::default()
                        },
                        None,
                    )?;
                    let surface = dev
                        .compositor
                        .cast::<ICompositorInterop>()?
                        .CreateCompositionSurfaceForSwapChain(&swapchain)?;
                    self.visual
                        .SetBrush(&dev.compositor.CreateSurfaceBrushWithSurface(&surface)?)?;
                    self.swapchain = Some(swapchain);
                }
            }
        }
        self.visual.SetSize(Vector2 {
            X: width as f32,
            Y: height as f32,
        })?;
        self.size = (width, height);
        Ok(())
    }

    pub fn set_strip(&mut self, dev: &Devices, strip: &Strip) -> Result<()> {
        unsafe {
            let mut texture = None;
            dev.d3d.CreateTexture2D(
                &D3D11_TEXTURE2D_DESC {
                    Width: strip.width(),
                    Height: strip.height(),
                    MipLevels: 0,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32,
                },
                None,
                Some(&mut texture),
            )?;
            let texture = texture.unwrap();
            dev.ctx.UpdateSubresource(
                &texture,
                0,
                None,
                strip.pixels.as_ptr() as _,
                strip.width() * 4,
                0,
            );
            let mut view = None;
            dev.d3d
                .CreateShaderResourceView(&texture, None, Some(&mut view))?;
            dev.ctx.GenerateMips(view.as_ref());
            self.strip = view;
        }
        Ok(())
    }

    // Renders one frame. Nothing calls this on a timer: the glass only changes
    // when the wallpaper, the window size or the DPI does.
    pub fn render(&self, dev: &Devices, params: &Params, clear_only: bool) -> Result<()> {
        let Some(swapchain) = &self.swapchain else {
            return Ok(());
        };
        unsafe {
            let back_buffer: ID3D11Texture2D = swapchain.GetBuffer(0)?;
            let mut target = None;
            dev.d3d
                .CreateRenderTargetView(&back_buffer, None, Some(&mut target))?;

            let ctx = &dev.ctx;
            ctx.ClearRenderTargetView(target.as_ref(), &[0.0; 4]);
            if !clear_only && self.strip.is_some() {
                ctx.UpdateSubresource(&self.constants, 0, None, params as *const Params as _, 0, 0);
                ctx.OMSetRenderTargets(Some(&[target.clone()]), None);
                ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                    Width: self.size.0 as f32,
                    Height: self.size.1 as f32,
                    MaxDepth: 1.0,
                    ..Default::default()
                }]));
                ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                ctx.VSSetShader(&self.vs, None);
                ctx.PSSetShader(&self.ps, None);
                ctx.PSSetConstantBuffers(0, Some(&[Some(self.constants.clone())]));
                ctx.PSSetShaderResources(0, Some(std::slice::from_ref(&self.strip)));
                ctx.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
                ctx.Draw(3, 0);
            }
            swapchain.Present(1, DXGI_PRESENT(0)).ok()?;
            ctx.ClearState();
        }
        Ok(())
    }
}
