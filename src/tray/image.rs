use std::{ffi::c_void, mem::size_of};
use windows::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*};

use crate::icon_helper::Image;

const LARGEST: i32 = 64;

// Copies an icon into premultiplied BGRA. It is drawn once on black and once
// on white: where the two differ, the background showed through, which gives
// the alpha for every kind of icon (alpha channel, mask, or both).
pub unsafe fn from_hicon(icon: HICON) -> Option<Image> {
    unsafe {
        let side = natural_size(icon)?.clamp(1, LARGEST);
        let black = draw(icon, side, 0x0000_0000)?;
        let white = draw(icon, side, 0x00FF_FFFF)?;
        let mut pixels = Vec::with_capacity(black.len() * 4);
        for (&b, &w) in black.iter().zip(&white) {
            let channel = |v: u32, shift: u32| ((v >> shift) & 0xFF) as i32;
            let through: i32 = [0, 8, 16]
                .iter()
                .map(|&s| channel(w, s) - channel(b, s))
                .sum::<i32>()
                / 3;
            let alpha = (255 - through).clamp(0, 255);
            for shift in [0, 8, 16] {
                pixels.push(channel(b, shift).min(alpha) as u8);
            }
            pixels.push(alpha as u8);
        }
        Some(Image {
            width: side as u32,
            height: side as u32,
            pixels,
        })
    }
}

// The size the app drew the icon at.
unsafe fn natural_size(icon: HICON) -> Option<i32> {
    unsafe {
        let mut info = ICONINFO::default();
        GetIconInfo(icon, &mut info).ok()?;
        let color = !info.hbmColor.is_invalid();
        let mut bitmap = BITMAP::default();
        let read = GetObjectW(
            if color { info.hbmColor } else { info.hbmMask }.into(),
            size_of::<BITMAP>() as i32,
            Some(&mut bitmap as *mut _ as *mut c_void),
        );
        if color {
            let _ = DeleteObject(info.hbmColor.into());
        }
        if !info.hbmMask.is_invalid() {
            let _ = DeleteObject(info.hbmMask.into());
        }
        // A mask-only icon stacks its AND and XOR masks in one bitmap.
        let height = if color {
            bitmap.bmHeight
        } else {
            bitmap.bmHeight / 2
        };
        (read != 0).then_some(bitmap.bmWidth.max(height))
    }
}

unsafe fn draw(icon: HICON, side: i32, background: u32) -> Option<Vec<u32>> {
    unsafe {
        let dc = CreateCompatibleDC(None);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: side,
                // Negative: rows top to bottom.
                biHeight: -side,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let copied = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            .ok()
            .and_then(|dib| {
                let old = SelectObject(dc, dib.into());
                let pixels = std::slice::from_raw_parts_mut(bits as *mut u32, (side * side) as usize);
                pixels.fill(background);
                let drawn = DrawIconEx(dc, 0, 0, icon, side, side, 0, None, DI_NORMAL).is_ok();
                let _ = GdiFlush();
                let copy = drawn.then(|| pixels.to_vec());
                SelectObject(dc, old);
                let _ = DeleteObject(dib.into());
                copy
            });
        let _ = DeleteDC(dc);
        copied
    }
}
