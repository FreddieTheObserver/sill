use std::{ffi::c_void, fs, time::SystemTime};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Imaging::*,
        System::{
            Com::{
                StructuredStorage::{
                    PROPVARIANT, PropVariantClear, PropVariantToUInt16WithDefault,
                },
                *,
            },
            Registry::*,
            Threading::*,
        },
        UI::Shell::*,
    },
    core::*,
};

use crate::{bar::Notifier, log};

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

// Everything that decides what the desktop behind the dock looks like. Two
// equal values mean the strip we already hold is still right.
#[derive(Clone, PartialEq)]
pub struct Desktop {
    path: Option<String>,
    // Catches a new picture saved over the same file name.
    written: Option<SystemTime>,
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
        let written = path
            .as_ref()
            .and_then(|p| fs::metadata(p).ok()?.modified().ok());
        Ok(Desktop {
            path,
            written,
            position,
            background,
        })
    }
}

pub fn query(monitor: RECT) -> Desktop {
    unsafe { query_desktop(monitor) }.unwrap_or_else(|e| {
        log!("could not query the desktop wallpaper: {e}");
        Desktop {
            path: None,
            written: None,
            position: DWPOS_FILL,
            background: COLORREF(0),
        }
    })
}

pub fn load(monitor: RECT, rect: RECT, desktop: &Desktop) -> Strip {
    let mut strip = Strip {
        rect,
        pixels: Vec::new(),
    };
    let (w, h) = (strip.width() as usize, strip.height() as usize);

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

// Photos are often stored sideways with a tag saying how to turn them.
// Windows obeys that tag when it draws the wallpaper, so we must too, or the
// glass shows a different part of the picture from the one behind it.
unsafe fn upright(
    wic: &IWICImagingFactory,
    frame: &IWICBitmapFrameDecode,
) -> Result<IWICBitmapSource> {
    unsafe {
        let mut orientation = 1;
        if let Ok(metadata) = frame.GetMetadataQueryReader() {
            let mut value = PROPVARIANT::default();
            let found = metadata.GetMetadataByName(w!("System.Photo.Orientation"), &mut value);
            if found.is_ok() {
                orientation = PropVariantToUInt16WithDefault(&value, 1);
                let _ = PropVariantClear(&mut value);
            }
        }
        // These are the EXIF orientation values. 5 and 7 are a turn followed
        // by a mirror, done as two steps so the order is explicit.
        let (turn, mirror) = match orientation {
            2 => (None, true),
            3 => (Some(WICBitmapTransformRotate180), false),
            4 => (Some(WICBitmapTransformFlipVertical), false),
            5 => (Some(WICBitmapTransformRotate90), true),
            6 => (Some(WICBitmapTransformRotate90), false),
            7 => (Some(WICBitmapTransformRotate270), true),
            8 => (Some(WICBitmapTransformRotate270), false),
            _ => (None, false),
        };
        let mut image: IWICBitmapSource = frame.cast()?;
        let steps = [turn, mirror.then_some(WICBitmapTransformFlipHorizontal)];
        for step in steps.into_iter().flatten() {
            let rotator = wic.CreateBitmapFlipRotator()?;
            rotator.Initialize(&image, step)?;
            image = rotator.cast()?;
        }
        Ok(image)
    }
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
        let image = upright(&wic, &decoder.GetFrame(0)?)?;
        let (mut image_w, mut image_h) = (0u32, 0u32);
        image.GetSize(&mut image_w, &mut image_h)?;
        if image_w == 0 || image_h == 0 {
            return Ok(());
        }
        let (iw, ih) = (image_w as f64, image_h as f64);
        let (mw, mh) = (
            (monitor.right - monitor.left) as f64,
            (monitor.bottom - monitor.top) as f64,
        );

        // Where Windows draws the image on this monitor, in whole monitor
        // pixels. Tile and span are not handled yet and fall back to fill.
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
        let (dw, dh) = (dw.round().max(1.0), dh.round().max(1.0));
        let (dx, dy) = (((mw - dw) / 2.0).round(), ((mh - dh) * anchor_y).round());

        // The part of the strip the image covers, in monitor pixels.
        let sx0 = (strip.rect.left - monitor.left) as f64;
        let sy0 = (strip.rect.top - monitor.top) as f64;
        let (x0, y0) = (sx0.max(dx), sy0.max(dy));
        let x1 = (sx0 + strip.width() as f64).min(dx + dw);
        let y1 = (sy0 + strip.height() as f64).min(dy + dh);
        if x1 <= x0 || y1 <= y0 {
            return Ok(());
        }
        let (out_w, out_h) = ((x1 - x0) as u32, (y1 - y0) as u32);

        let converter = wic.CreateFormatConverter()?;
        converter.Initialize(
            &image,
            &GUID_WICPixelFormat32bppPRGBA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        // Scale the whole picture to its on-screen size, then cut our strip
        // out of that. WIC only computes the rows we actually copy, and since
        // nothing is rounded per strip the result lines up with the desktop.
        let scaler = wic.CreateBitmapScaler()?;
        scaler.Initialize(
            &converter,
            dw as u32,
            dh as u32,
            WICBitmapInterpolationModeHighQualityCubic,
        )?;
        let clipper = wic.CreateBitmapClipper()?;
        clipper.Initialize(
            &scaler,
            &WICRect {
                X: (x0 - dx) as i32,
                Y: (y0 - dy) as i32,
                Width: out_w as i32,
                Height: out_h as i32,
            },
        )?;

        let stride = strip.width() as usize * 4;
        let start = (y0 - sy0) as usize * stride + (x0 - sx0) as usize * 4;
        let end = start + stride * (out_h as usize - 1) + out_w as usize * 4;
        clipper.CopyPixels(
            std::ptr::null(),
            stride as u32,
            &mut strip.pixels[start..end],
        )?;
        Ok(())
    }
}

// Tells the window when the wallpaper setting may have changed. Windows sends
// no message for this (a wallpaper set from Settings or the Photos app reaches
// no window at all), but it always rewrites this registry key, so that is
// what we wait on. The key holds other desktop settings too, hence "may".
pub struct Watch {
    key: HKEY,
    event: HANDLE,
    wait: HANDLE,
    notifier: *mut Notifier,
}

unsafe extern "system" fn on_key_changed(context: *mut c_void, _timed_out: bool) {
    unsafe { (*(context as *const Notifier)).notify() };
}

impl Watch {
    pub fn new(notifier: Notifier) -> Option<Self> {
        unsafe {
            let mut key = HKEY::default();
            let opened = RegOpenKeyExW(
                HKEY_CURRENT_USER,
                w!("Control Panel\\Desktop"),
                None,
                KEY_NOTIFY,
                &mut key,
            );
            if opened != ERROR_SUCCESS {
                return None;
            }
            let Ok(event) = CreateEventW(None, false, false, PCWSTR::null()) else {
                let _ = RegCloseKey(key);
                return None;
            };
            let mut watch = Self {
                key,
                event,
                wait: HANDLE::default(),
                notifier: Box::into_raw(Box::new(notifier)),
            };
            watch.arm();
            // A system thread-pool thread does the waiting; we get no thread
            // of our own and nothing ever polls.
            let registered = RegisterWaitForSingleObject(
                &mut watch.wait,
                event,
                Some(on_key_changed),
                Some(watch.notifier as *const c_void),
                INFINITE,
                WT_EXECUTEINWAITTHREAD,
            );
            // On failure `wait` stays null and Drop cleans up the rest.
            registered.is_ok().then_some(watch)
        }
    }

    // The registry reports one change per request, so this is called again
    // after every notification.
    pub fn arm(&self) {
        unsafe {
            let _ = RegNotifyChangeKeyValue(
                self.key,
                false,
                REG_NOTIFY_CHANGE_LAST_SET | REG_NOTIFY_THREAD_AGNOSTIC,
                Some(self.event),
                true,
            );
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
            if !self.wait.is_invalid() {
                // INVALID_HANDLE_VALUE makes this wait for a running callback,
                // so the notifier is never freed under it.
                let _ = UnregisterWaitEx(self.wait, Some(INVALID_HANDLE_VALUE));
            }
            let _ = CloseHandle(self.event);
            let _ = RegCloseKey(self.key);
            drop(Box::from_raw(self.notifier));
        }
    }
}
