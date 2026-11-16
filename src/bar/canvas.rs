use windows::{
    Foundation::Size,
    Graphics::{
        DirectX::{DirectXAlphaMode, DirectXPixelFormat},
        SizeInt32,
    },
    UI::Composition::{CompositionDrawingSurface, SpriteVisual},
    Win32::{
        Foundation::POINT,
        Graphics::Direct2D::{Common::*, *},
        System::WinRT::Composition::ICompositionDrawingSurfaceInterop,
    },
    core::*,
};
use windows_numerics::{Matrix3x2, Vector2};

use crate::gfx::Devices;

// A composition visual backed by a surface we paint with Direct2D. It is only
// repainted when its content changes; moving or fading it costs us nothing.
pub struct Canvas {
    pub visual: SpriteVisual,
    surface: CompositionDrawingSurface,
    pub size: (i32, i32),
}

impl Canvas {
    pub fn new(dev: &Devices) -> Result<Self> {
        let surface = dev.comp_gfx.CreateDrawingSurface(
            Size {
                Width: 1.0,
                Height: 1.0,
            },
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            DirectXAlphaMode::Premultiplied,
        )?;
        let visual = dev.compositor.CreateSpriteVisual()?;
        visual.SetBrush(&dev.compositor.CreateSurfaceBrushWithSurface(&surface)?)?;
        Ok(Self {
            visual,
            surface,
            size: (0, 0),
        })
    }

    pub fn draw(
        &mut self,
        width: i32,
        height: i32,
        paint: impl FnOnce(&ID2D1DeviceContext) -> Result<()>,
    ) -> Result<()> {
        let (width, height) = (width.max(1), height.max(1));
        if (width, height) != self.size {
            self.surface.Resize(SizeInt32 {
                Width: width,
                Height: height,
            })?;
            self.visual.SetSize(Vector2 {
                X: width as f32,
                Y: height as f32,
            })?;
            self.size = (width, height);
        }
        unsafe {
            let interop: ICompositionDrawingSurfaceInterop = self.surface.cast()?;
            let mut offset = POINT::default();
            let dc: ID2D1DeviceContext = interop.BeginDraw(None, &mut offset)?;
            // The surface can live inside a shared atlas, so stay inside our rect.
            dc.SetDpi(96.0, 96.0);
            dc.SetTransform(&Matrix3x2::translation(offset.x as f32, offset.y as f32));
            dc.PushAxisAlignedClip(
                &D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: width as f32,
                    bottom: height as f32,
                },
                D2D1_ANTIALIAS_MODE_ALIASED,
            );
            dc.Clear(Some(&D2D1_COLOR_F::default()));
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let painted = paint(&dc);
            dc.PopAxisAlignedClip();
            interop.EndDraw()?;
            painted
        }
    }
}
