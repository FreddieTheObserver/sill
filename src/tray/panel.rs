use std::{cell::RefCell, collections::HashMap, mem::size_of, rc::Rc, time::Duration};
use windows::{
    UI::Composition::{ContainerVisual, Desktop::DesktopWindowTarget},
    Win32::{
        Foundation::*,
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::*,
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
            Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect},
        },
        System::{LibraryLoader::GetModuleHandleW, WinRT::Composition::ICompositorDesktopInterop},
        UI::{
            Controls::WM_MOUSELEAVE, HiDpi::GetDpiForWindow, Input::KeyboardAndMouse::*,
            WindowsAndMessaging::*,
        },
    },
    core::*,
};
use windows_numerics::{Vector2, Vector3};

use super::{Event, Key, Tray, TrayIcon};
use crate::{
    bar::{Notifier, canvas::Canvas},
    gfx::Devices,
    log,
};

// Layout, in device-independent pixels.
const ICON: f32 = 16.0;
const CELL: f32 = 36.0;
const PADDING: f32 = 8.0;
const CAPTION: f32 = 26.0;
const MIN_WIDTH: f32 = 216.0;
const MAX_COLUMNS: usize = 6;
const RADIUS: f32 = 12.0;
const HOVER_RADIUS: f32 = 7.0;
const HOVER_INSET: f32 = 2.0;
// Between the top of the button that opened the panel and the panel.
const GAP: f32 = 14.0;
const TEXT_SIZE: f32 = 12.0;
const RISE: f32 = 8.0;

const BACKGROUND: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 0.125,
    g: 0.125,
    b: 0.135,
    a: 1.0,
};
const BORDER: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 1.0,
    g: 1.0,
    b: 1.0,
    a: 0.12,
};
const HOVER: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 1.0,
    g: 1.0,
    b: 1.0,
    a: 0.13,
};
const BRIGHT: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 1.0,
    g: 1.0,
    b: 1.0,
    a: 0.96,
};
const DIM: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 1.0,
    g: 1.0,
    b: 1.0,
    a: 0.55,
};

// Posted to the panel itself when it must close but is busy.
const WM_CLOSE_PANEL: u32 = WM_APP + 1;

struct State {
    open: bool,
    canvas: Canvas,
    anchor: RECT,
    scale: f32,
    icons: Vec<TrayIcon>,
    // Client pixels.
    cells: Vec<RECT>,
    caption: RECT,
    size: (i32, i32),
    hover: Option<usize>,
    tracking: bool,
    bitmaps: HashMap<Key, (u64, ID2D1Bitmap)>,
    text: Option<(f32, IDWriteTextFormat)>,
}

// The pop-up above the dock's ^ button with the icons of apps running in the
// background. It takes the focus while open, so it can close the moment you
// click anywhere else, the way Windows' own overflow does.
pub struct Panel {
    hwnd: HWND,
    owner: HWND,
    tray: Tray,
    dev: Rc<Devices>,
    // Raises Signal::Tray on the dock, so the button follows the panel.
    changed: Notifier,
    _target: DesktopWindowTarget,
    root: ContainerVisual,
    state: RefCell<State>,
}

fn ms(value: u64) -> windows::Foundation::TimeSpan {
    Duration::from_millis(value).into()
}

fn contains(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

impl Panel {
    pub fn new(dev: Rc<Devices>, owner: HWND, tray: Tray, changed: Notifier) -> Result<Rc<Panel>> {
        unsafe {
            let instance: HINSTANCE = GetModuleHandleW(None)?.into();
            let class = w!("DockSpikePanel");
            RegisterClassW(&WNDCLASSW {
                style: CS_DBLCLKS,
                lpfnWndProc: Some(wndproc),
                hInstance: instance,
                lpszClassName: class,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            });
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP,
                class,
                w!("dock-spike tray"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                Some(owner),
                None,
                Some(instance),
                None,
            )?;
            let target = dev
                .compositor
                .cast::<ICompositorDesktopInterop>()?
                .CreateDesktopWindowTarget(hwnd, true)?;
            let root = dev.compositor.CreateContainerVisual()?;
            let canvas = Canvas::new(&dev)?;
            root.Children()?.InsertAtTop(&canvas.visual)?;
            target.SetRoot(&root)?;
            let panel = Rc::new(Panel {
                hwnd,
                owner,
                tray,
                dev,
                changed,
                _target: target,
                root,
                state: RefCell::new(State {
                    open: false,
                    canvas,
                    anchor: RECT::default(),
                    scale: 1.0,
                    icons: Vec::new(),
                    cells: Vec::new(),
                    caption: RECT::default(),
                    size: (1, 1),
                    hover: None,
                    tracking: false,
                    bitmaps: HashMap::new(),
                    text: None,
                }),
            });
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::as_ptr(&panel) as isize);
            Ok(panel)
        }
    }

    pub fn count(&self) -> usize {
        self.tray.count()
    }

    pub fn is_open(&self) -> bool {
        self.state.try_borrow().is_ok_and(|s| s.open)
    }

    pub fn prune(&self) {
        self.tray.prune();
    }

    // `anchor` is the button's rect in screen pixels.
    pub fn toggle(&self, anchor: RECT) {
        if self.is_open() {
            self.close();
        } else if let Err(e) = self.open(anchor) {
            log!("tray panel failed to open: {e}");
        }
    }

    fn open(&self, anchor: RECT) -> Result<()> {
        let icons = self.tray.shown();
        if icons.is_empty() {
            return Ok(());
        }
        let scale = unsafe { GetDpiForWindow(self.owner) } as f32 / 96.0;
        let place = {
            let mut s = self.state.borrow_mut();
            s.anchor = anchor;
            s.scale = scale;
            s.icons = icons;
            s.hover = None;
            self.lay_out(&mut s);
            self.paint(&mut s)?;
            s.open = true;
            self.place(&s)
        };
        unsafe {
            SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                place.left,
                place.top,
                place.right - place.left,
                place.bottom - place.top,
                SWP_SHOWWINDOW,
            )?;
            let _ = SetForegroundWindow(self.hwnd);
        }
        self.publish(place);
        self.rise(scale)?;
        self.changed.notify();
        Ok(())
    }

    pub fn close(&self) {
        let Ok(mut s) = self.state.try_borrow_mut() else {
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_CLOSE_PANEL, WPARAM(0), LPARAM(0));
            }
            return;
        };
        if !std::mem::replace(&mut s.open, false) {
            return;
        }
        s.hover = None;
        drop(s);
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        self.tray.set_cells(Vec::new());
        self.changed.notify();
    }

    // Follows changes to the icons while the panel is open.
    pub fn refresh(&self) {
        if !self.is_open() {
            return;
        }
        let icons = self.tray.shown();
        if icons.is_empty() {
            self.close();
            return;
        }
        let place = {
            let Ok(mut s) = self.state.try_borrow_mut() else {
                return;
            };
            let same = s.icons.len() == icons.len()
                && s.icons.iter().zip(&icons).all(|(a, b)| {
                    a.key == b.key && a.image_stamp == b.image_stamp && a.label() == b.label()
                });
            if same {
                return;
            }
            s.icons = icons;
            s.hover = None;
            self.lay_out(&mut s);
            if let Err(e) = self.paint(&mut s) {
                log!("tray panel repaint failed: {e}");
            }
            self.place(&s)
        };
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                place.left,
                place.top,
                place.right - place.left,
                place.bottom - place.top,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
        }
        self.publish(place);
    }

    fn lay_out(&self, s: &mut State) {
        let px = |dip: f32| (dip * s.scale).round() as i32;
        let n = s.icons.len().max(1);
        let rows = n.div_ceil(MAX_COLUMNS);
        let columns = n.div_ceil(rows);
        let (cell, pad) = (px(CELL), px(PADDING));
        let grid = columns as i32 * cell;
        let width = (grid + 2 * pad).max(px(MIN_WIDTH));
        let height = 2 * pad + rows as i32 * cell + px(CAPTION);
        let left = (width - grid) / 2;
        s.cells = (0..s.icons.len())
            .map(|i| {
                let (column, row) = ((i % columns) as i32, (i / columns) as i32);
                RECT {
                    left: left + column * cell,
                    top: pad + row * cell,
                    right: left + (column + 1) * cell,
                    bottom: pad + (row + 1) * cell,
                }
            })
            .collect();
        s.caption = RECT {
            left: pad,
            top: pad + rows as i32 * cell,
            right: width - pad,
            bottom: height - pad,
        };
        s.size = (width, height);
    }

    // Centred over the button, kept on its monitor.
    fn place(&self, s: &State) -> RECT {
        let (w, h) = s.size;
        let a = s.anchor;
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        unsafe {
            let _ = GetMonitorInfoW(MonitorFromRect(&a, MONITOR_DEFAULTTONEAREST), &mut info);
        }
        let m = info.rcMonitor;
        let edge = (8.0 * s.scale).round() as i32;
        let left = ((a.left + a.right) / 2 - w / 2).clamp(m.left + edge, (m.right - edge - w).max(m.left));
        let top = (a.top - (GAP * s.scale).round() as i32 - h).max(m.top);
        RECT {
            left,
            top,
            right: left + w,
            bottom: top + h,
        }
    }

    // Tells the tray where each icon is, for apps that ask.
    fn publish(&self, place: RECT) {
        let Ok(s) = self.state.try_borrow() else {
            return;
        };
        let cells = s
            .icons
            .iter()
            .zip(&s.cells)
            .map(|(icon, r)| {
                (
                    icon.key,
                    RECT {
                        left: place.left + r.left,
                        top: place.top + r.top,
                        right: place.left + r.right,
                        bottom: place.top + r.bottom,
                    },
                )
            })
            .collect();
        self.tray.set_cells(cells);
    }

    fn rise(&self, scale: f32) -> Result<()> {
        let c = &self.dev.compositor;
        let ease = c.CreateCubicBezierEasingFunction(
            Vector2 { X: 0.16, Y: 1.0 },
            Vector2 { X: 0.3, Y: 1.0 },
        )?;
        let fade = c.CreateScalarKeyFrameAnimation()?;
        fade.InsertKeyFrame(0.0, 0.0)?;
        fade.InsertKeyFrameWithEasingFunction(1.0, 1.0, &ease)?;
        fade.SetDuration(ms(140))?;
        self.root.StartAnimation(h!("Opacity"), &fade)?;
        let slide = c.CreateVector3KeyFrameAnimation()?;
        slide.InsertKeyFrame(
            0.0,
            Vector3 {
                X: 0.0,
                Y: RISE * scale,
                Z: 0.0,
            },
        )?;
        slide.InsertKeyFrameWithEasingFunction(
            1.0,
            Vector3 {
                X: 0.0,
                Y: 0.0,
                Z: 0.0,
            },
            &ease,
        )?;
        slide.SetDuration(ms(220))?;
        self.root.StartAnimation(h!("Offset"), &slide)
    }

    fn text_format(&self, s: &mut State) -> Result<IDWriteTextFormat> {
        if let Some((scale, format)) = &s.text
            && *scale == s.scale {
                return Ok(format.clone());
            }
        unsafe {
            let format = self.dev.dwrite.CreateTextFormat(
                w!("Segoe UI Variable Text"),
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                TEXT_SIZE * s.scale,
                w!(""),
            )?;
            format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            let ellipsis = self.dev.dwrite.CreateEllipsisTrimmingSign(&format)?;
            format.SetTrimming(
                &DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                },
                &ellipsis,
            )?;
            s.text = Some((s.scale, format.clone()));
            Ok(format)
        }
    }

    fn bitmap(&self, icon: &TrayIcon, cache: &mut HashMap<Key, (u64, ID2D1Bitmap)>) -> Option<ID2D1Bitmap> {
        if let Some((stamp, bitmap)) = cache.get(&icon.key)
            && *stamp == icon.image_stamp {
                return Some(bitmap.clone());
            }
        let image = icon.image.as_ref()?;
        let target: &ID2D1RenderTarget = &self.dev.d2d;
        let bitmap = unsafe {
            target.CreateBitmap(
                D2D_SIZE_U {
                    width: image.width,
                    height: image.height,
                },
                Some(image.pixels.as_ptr() as _),
                image.width * 4,
                &D2D1_BITMAP_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                },
            )
        }
        .ok()?;
        cache.insert(icon.key, (icon.image_stamp, bitmap.clone()));
        Some(bitmap)
    }

    fn paint(&self, s: &mut State) -> Result<()> {
        let format = self.text_format(s)?;
        let mut cache = std::mem::take(&mut s.bitmaps);
        cache.retain(|key, _| s.icons.iter().any(|i| i.key == *key));
        let bitmaps: Vec<Option<ID2D1Bitmap>> =
            s.icons.iter().map(|i| self.bitmap(i, &mut cache)).collect();
        s.bitmaps = cache;

        let (scale, (w, h)) = (s.scale, s.size);
        let caption: Vec<u16> = match s.hover.and_then(|i| s.icons.get(i)) {
            Some(icon) => icon.label(),
            None => match s.icons.len() {
                1 => "1 app in the background".to_string(),
                n => format!("{n} apps in the background"),
            },
        }
        .encode_utf16()
        .collect();
        let hovered = s.hover.is_some();
        let hover = s.hover.and_then(|i| s.cells.get(i)).copied();
        let cells = s.cells.clone();
        let caption_rect = s.caption;
        s.canvas.draw(w, h, |dc| unsafe {
            let background = dc.CreateSolidColorBrush(&BACKGROUND, None)?;
            let border = dc.CreateSolidColorBrush(&BORDER, None)?;
            let highlight = dc.CreateSolidColorBrush(&HOVER, None)?;
            let text = dc.CreateSolidColorBrush(if hovered { &BRIGHT } else { &DIM }, None)?;
            let half = 0.5;
            let outline = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: half,
                    top: half,
                    right: w as f32 - half,
                    bottom: h as f32 - half,
                },
                radiusX: RADIUS * scale,
                radiusY: RADIUS * scale,
            };
            dc.FillRoundedRectangle(&outline, &background);
            dc.DrawRoundedRectangle(&outline, &border, 1.0, None);
            if let Some(r) = hover {
                let inset = HOVER_INSET * scale;
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: r.left as f32 + inset,
                            top: r.top as f32 + inset,
                            right: r.right as f32 - inset,
                            bottom: r.bottom as f32 - inset,
                        },
                        radiusX: HOVER_RADIUS * scale,
                        radiusY: HOVER_RADIUS * scale,
                    },
                    &highlight,
                );
            }
            let side = (ICON * scale).round();
            for (r, bitmap) in cells.iter().zip(&bitmaps) {
                let Some(bitmap) = bitmap else { continue };
                let left = ((r.left + r.right) as f32 / 2.0 - side / 2.0).round();
                let top = ((r.top + r.bottom) as f32 / 2.0 - side / 2.0).round();
                dc.DrawBitmap(
                    bitmap,
                    Some(&D2D_RECT_F {
                        left,
                        top,
                        right: left + side,
                        bottom: top + side,
                    }),
                    1.0,
                    D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                    None,
                    None,
                );
            }
            dc.DrawText(
                &caption,
                &format,
                &D2D_RECT_F {
                    left: caption_rect.left as f32,
                    top: caption_rect.top as f32,
                    right: caption_rect.right as f32,
                    bottom: caption_rect.bottom as f32,
                },
                &text,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
            Ok(())
        })
    }

    fn icon_at(&self, x: i32, y: i32) -> Option<(usize, Key)> {
        let s = self.state.try_borrow().ok()?;
        let index = s.cells.iter().position(|r| contains(r, x, y))?;
        Some((index, s.icons.get(index)?.key))
    }

    fn set_hover(&self, hover: Option<usize>) {
        let Ok(mut s) = self.state.try_borrow_mut() else {
            return;
        };
        if s.hover == hover || !s.open {
            return;
        }
        s.hover = hover;
        if let Err(e) = self.paint(&mut s) {
            log!("tray panel repaint failed: {e}");
        }
    }

    fn handle(&self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        let (x, y) = (
            (lparam.0 & 0xFFFF) as i16 as i32,
            ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
        );
        let pointer = || {
            let mut p = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut p);
            }
            (p.x, p.y)
        };
        let event = match msg {
            WM_LBUTTONDOWN => Some(Event::LeftDown),
            WM_LBUTTONDBLCLK => Some(Event::LeftDouble),
            WM_LBUTTONUP => Some(Event::LeftUp),
            WM_RBUTTONDOWN => Some(Event::RightDown),
            WM_RBUTTONUP => Some(Event::RightUp),
            _ => None,
        };
        if let Some(event) = event {
            if let Some((_, key)) = self.icon_at(x, y) {
                self.tray.send(key, event, pointer());
            }
            return Some(LRESULT(0));
        }
        match msg {
            WM_MOUSEMOVE => {
                let tracking = self.state.try_borrow().is_ok_and(|s| s.tracking);
                if !tracking {
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: self.hwnd,
                        dwHoverTime: 0,
                    };
                    let tracked = unsafe { TrackMouseEvent(&mut track) }.is_ok();
                    if let Ok(mut s) = self.state.try_borrow_mut() {
                        s.tracking = tracked;
                    }
                }
                let over = self.icon_at(x, y);
                let before = self.state.try_borrow().ok().and_then(|s| s.hover);
                self.set_hover(over.map(|(i, _)| i));
                // Some apps refresh their tooltip when the pointer arrives.
                if let Some((index, key)) = over
                    && before != Some(index) {
                        self.tray.send(key, Event::Hover, pointer());
                    }
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                if let Ok(mut s) = self.state.try_borrow_mut() {
                    s.tracking = false;
                }
                self.set_hover(None);
                Some(LRESULT(0))
            }
            WM_ACTIVATE if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE => {
                self.close();
                None
            }
            WM_KEYDOWN if wparam.0 == VK_ESCAPE.0 as usize => {
                self.close();
                Some(LRESULT(0))
            }
            WM_CLOSE_PANEL => {
                self.close();
                Some(LRESULT(0))
            }
            _ => None,
        }
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let panel = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Panel;
        if let Some(panel) = panel.as_ref()
            && let Some(result) = panel.handle(msg, wparam, lparam) {
                return result;
            }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}
