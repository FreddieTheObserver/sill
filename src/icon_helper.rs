// Runs in a separate, short-lived copy of this program (`--icon-helper DIR`).
// Asking Windows for an app's icon pulls several megabytes of shell machinery
// into whichever process asks. Doing it here keeps that out of the dock, and
// the icons land in a disk cache, so most launches never need this at all.

use std::{
    fs,
    io::Read,
    mem::size_of,
    path::Path,
    time::{Duration, SystemTime},
};
use windows::{
    Win32::{
        Foundation::SIZE,
        Graphics::Gdi::*,
        System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, IBindCtx},
        UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_ICONONLY},
    },
    core::HSTRING,
};

const MAGIC: &[u8; 4] = b"DKI1";
const HEADER: usize = 12;
// Cached icons older than this are dropped and fetched again when next
// needed, which both bounds the cache and picks up icons that changed.
const MAX_AGE: Duration = Duration::from_secs(180 * 24 * 60 * 60);

pub struct Image {
    pub width: u32,
    pub height: u32,
    // Premultiplied BGRA, rows top to bottom.
    pub pixels: Vec<u8>,
}

fn encode(image: &Image) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(HEADER + image.pixels.len());
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&image.width.to_le_bytes());
    bytes.extend_from_slice(&image.height.to_le_bytes());
    bytes.extend_from_slice(&image.pixels);
    bytes
}

// None for anything that is not a complete icon file, including the empty
// file the helper leaves when Windows has no icon for an app.
pub fn decode(bytes: &[u8]) -> Option<Image> {
    if bytes.len() < HEADER || &bytes[..4] != MAGIC {
        return None;
    }
    let width = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
    let height = u32::from_le_bytes(bytes[8..12].try_into().ok()?);
    let pixels = bytes[HEADER..].to_vec();
    (width > 0 && height > 0 && pixels.len() == (width * height * 4) as usize).then_some(Image {
        width,
        height,
        pixels,
    })
}

// One request per line: file name, size in pixels, app ID, path. The last two
// may be empty. Tabs separate the fields.
pub fn request_line(file: &str, pixels: u32, app_id: Option<&str>, path: Option<&str>) -> String {
    format!(
        "{file}\t{pixels}\t{}\t{}\n",
        app_id.unwrap_or(""),
        path.unwrap_or("")
    )
}

pub fn run(cache: &Path) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let _ = fs::create_dir_all(cache);
    prune(cache);

    let mut requests = String::new();
    let _ = std::io::stdin().read_to_string(&mut requests);
    for line in requests.lines() {
        let mut fields = line.split('\t');
        let (Some(file), Some(pixels)) = (fields.next(), fields.next()) else {
            continue;
        };
        let Ok(pixels) = pixels.parse::<u32>() else {
            continue;
        };
        let names = [
            fields
                .next()
                .filter(|id| !id.is_empty())
                .map(|id| format!("shell:AppsFolder\\{id}")),
            fields.next().filter(|p| !p.is_empty()).map(str::to_owned),
        ];
        let image = names
            .into_iter()
            .flatten()
            .find_map(|name| unsafe { load(&name, pixels) });

        // Written under a temporary name first so the dock can never read a
        // half-written icon. An empty file records "no icon exists".
        let bytes = image.as_ref().map(encode).unwrap_or_default();
        let (partial, done) = (cache.join(format!("{file}.tmp")), cache.join(file));
        if fs::write(&partial, bytes).is_ok() {
            let _ = fs::rename(&partial, &done);
        }
    }
}

fn prune(cache: &Path) {
    let Ok(entries) = fs::read_dir(cache) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|written| now.duration_since(written).ok())
            .is_some_and(|age| age > MAX_AGE);
        if old {
            let _ = fs::remove_file(entry.path());
        }
    }
}

unsafe fn load(name: &str, pixels: u32) -> Option<Image> {
    unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(&HSTRING::from(name), None::<&IBindCtx>).ok()?;
        let size = SIZE {
            cx: pixels as i32,
            cy: pixels as i32,
        };
        let bitmap = factory.GetImage(size, SIIGBF_ICONONLY).ok()?;
        let image = read_pixels(bitmap);
        let _ = DeleteObject(bitmap.into());
        image
    }
}

unsafe fn read_pixels(bitmap: HBITMAP) -> Option<Image> {
    unsafe {
        let mut info = BITMAP::default();
        let size = size_of::<BITMAP>() as i32;
        if GetObjectW(bitmap.into(), size, Some(&mut info as *mut _ as _)) == 0 {
            return None;
        }
        let (width, height) = (info.bmWidth as u32, info.bmHeight.unsigned_abs());
        if width == 0 || height == 0 {
            return None;
        }
        // A negative height asks for rows top to bottom.
        let mut header = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        let dc = GetDC(None);
        let rows = GetDIBits(
            dc,
            bitmap,
            0,
            height,
            Some(pixels.as_mut_ptr() as _),
            &mut header,
            DIB_RGB_COLORS,
        );
        ReleaseDC(None, dc);
        if rows == 0 {
            return None;
        }
        normalise_alpha(&mut pixels);
        Some(Image {
            width,
            height,
            pixels,
        })
    }
}

fn normalise_alpha(pixels: &mut [u8]) {
    let (texels, _) = pixels.as_chunks_mut::<4>();
    // Very old icons carry no alpha channel at all: treat them as opaque.
    if texels.iter().all(|p| p[3] == 0) {
        texels.iter_mut().for_each(|p| p[3] = 255);
        return;
    }
    // Direct2D wants premultiplied colour. A channel brighter than its own
    // alpha can only mean the source was not premultiplied.
    let straight = texels
        .iter()
        .any(|p| p[0] > p[3] || p[1] > p[3] || p[2] > p[3]);
    if straight {
        for p in texels.iter_mut() {
            let alpha = p[3] as u32;
            for channel in &mut p[..3] {
                *channel = ((*channel as u32 * alpha + 127) / 255) as u8;
            }
        }
    }
}
