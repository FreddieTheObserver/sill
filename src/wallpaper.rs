use windows::{
    Win32::{Foundation::*, Graphics::Imaging::*, System::Com::*, UI::Shell::*},
    core::*,
};

use crate::log;

// The wallpaper pixels behind `rect` (screen coordinates), as opaque RGBA8 in
// sRGB. We only ever decode this strip, never the whole image, so a 4K
// wallpaper costs well under a megabyte here.
pub struct Strip {
    pub rect: RECT,
    pub pixels: Vec<u8>,
}

impl Strip {
    pub fn width(&self) -> u32 {
        (self.rect.right - self.rect.left) as u32
    }

    pub fn height(&self) -> u32 {
        (self.rect.bottom - self.rect.top) as u32
    }
}

struct Desktop {
    path: Option<String>,
    position: DESKTOP_WALLPAPER_POSITION,
    background: COLORREF,
}

unsafe fn take_string(s: PWSTR) -> Option<String> {
    if s.is_null() {
        return None;
    }
    unsafe {
        let text = s.to_string().ok();
        CoTaskMemFree(Some(s.0 as _));
        text.filter(|t| !t.is_empty())
    }
}

unsafe fn query_desktop(monitor: RECT) -> Result<Desktop> {
    unsafe {
        let wallpaper: IDesktopWallpaper = CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL)?;
        let position = wallpaper.GetPosition().unwrap_or(DWPOS_FILL);
        let background = wallpaper.GetBackgroundColor().unwrap_or(COLORREF(0));
        let mut path = None;
        for index in 0..wallpaper.GetMonitorDevicePathCount()? {
            let Ok(id) = wallpaper.GetMonitorDevicePathAt(index) else {
                continue;
            };
            if wallpaper.GetMonitorRECT(PCWSTR(id.0)) == Ok(monitor) {
                path = wallpaper
                    .GetWallpaper(PCWSTR(id.0))
                    .ok()
                    .and_then(|p| take_string(p));
            }
            CoTaskMemFree(Some(id.0 as _));
        }
        Ok(Desktop {
            path,
            position,
            background,
        })
    }
}

pub fn load(monitor: RECT, rect: RECT) -> Strip {
    let mut strip = Strip {
        rect,
        pixels: Vec::new(),
    };
    let (w, h) = (strip.width() as usize, strip.height() as usize);

    let desktop = unsafe { query_desktop(monitor) }.unwrap_or_else(|e| {
        log!("could not query the desktop wallpaper: {e}");
        Desktop {
            path: None,
            position: DWPOS_FILL,
            background: COLORREF(0),
        }
    });

    let bg = desktop.background.0;
    let fill = [
        (bg & 0xFF) as u8,
        ((bg >> 8) & 0xFF) as u8,
        ((bg >> 16) & 0xFF) as u8,
        0xFF,
    ];
    strip.pixels = fill.repeat(w * h);

    match &desktop.path {
        Some(path) => {
            log!("wallpaper: {path} ({:?})", desktop.position);
            if let Err(e) = unsafe { blit_image(&mut strip, monitor, path, desktop.position) } {
                log!("could not decode the wallpaper, using the background colour: {e}");
            }
        }
        None => log!("wallpaper: none set, using the background colour"),
    }
    strip
}

unsafe fn blit_image(
    strip: &mut Strip,
    monitor: RECT,
    path: &str,
    position: DESKTOP_WALLPAPER_POSITION,
) -> Result<()> {
    unsafe {
        let wic: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let decoder = wic.CreateDecoderFromFilename(
            &HSTRING::from(path),
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        )?;
        let frame = decoder.GetFrame(0)?;
        let (mut image_w, mut image_h) = (0u32, 0u32);
        frame.GetSize(&mut image_w, &mut image_h)?;
        if image_w == 0 || image_h == 0 {
            return Ok(());
        }
        let (iw, ih) = (image_w as f64, image_h as f64);
        let (mw, mh) = (
            (monitor.right - monitor.left) as f64,
            (monitor.bottom - monitor.top) as f64,
        );

        // Where Windows draws the image on this monitor, in monitor pixels.
        // Tile and span are not handled yet and fall back to fill.
        let (dw, dh, anchor_y) = match position {
            DWPOS_STRETCH => (mw, mh, 0.5),
            DWPOS_CENTER => (iw, ih, 0.5),
            DWPOS_FIT => {
                let s = (mw / iw).min(mh / ih);
                (iw * s, ih * s, 0.5)
            }
            _ => {
                // Fill does not centre a too-tall image: Windows cuts a third
                // of the overflow from the top and two thirds from the bottom.
                let s = (mw / iw).max(mh / ih);
                (iw * s, ih * s, 1.0 / 3.0)
            }
        };
        let (dx, dy) = ((mw - dw) / 2.0, (mh - dh) * anchor_y);

        // The part of the strip the image covers, in monitor pixels.
        let sx0 = (strip.rect.left - monitor.left) as f64;
        let sy0 = (strip.rect.top - monitor.top) as f64;
        let x0 = sx0.max(dx.floor());
        let y0 = sy0.max(dy.floor());
        let x1 = (sx0 + strip.width() as f64).min((dx + dw).ceil());
        let y1 = (sy0 + strip.height() as f64).min((dy + dh).ceil());
        if x1 <= x0 || y1 <= y0 {
            return Ok(());
        }
        let (out_w, out_h) = ((x1 - x0) as u32, (y1 - y0) as u32);

        let (fx, fy) = (iw / dw, ih / dh);
        let src_x0 = (((x0 - dx) * fx).floor().max(0.0) as u32).min(image_w - 1);
        let src_y0 = (((y0 - dy) * fy).floor().max(0.0) as u32).min(image_h - 1);
        let src_x1 = (((x1 - dx) * fx).ceil() as u32).clamp(src_x0 + 1, image_w);
        let src_y1 = (((y1 - dy) * fy).ceil() as u32).clamp(src_y0 + 1, image_h);

        let converter = wic.CreateFormatConverter()?;
        converter.Initialize(
            &frame,
            &GUID_WICPixelFormat32bppPRGBA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        let clipper = wic.CreateBitmapClipper()?;
        clipper.Initialize(
            &converter,
            &WICRect {
                X: src_x0 as i32,
                Y: src_y0 as i32,
                Width: (src_x1 - src_x0) as i32,
                Height: (src_y1 - src_y0) as i32,
            },
        )?;
        let scaler = wic.CreateBitmapScaler()?;
        scaler.Initialize(
            &clipper,
            out_w,
            out_h,
            WICBitmapInterpolationModeHighQualityCubic,
        )?;

        let stride = strip.width() as usize * 4;
        let start = (y0 - sy0) as usize * stride + (x0 - sx0) as usize * 4;
        let end = start + stride * (out_h as usize - 1) + out_w as usize * 4;
        scaler.CopyPixels(
            std::ptr::null(),
            stride as u32,
            &mut strip.pixels[start..end],
        )?;
        Ok(())
    }
}
