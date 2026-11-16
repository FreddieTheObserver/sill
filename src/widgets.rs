use std::collections::VecDeque;
use windows::{
    Foundation::Size,
    Graphics::{
        DirectX::{DirectXAlphaMode, DirectXPixelFormat},
        SizeInt32,
    },
    UI::Composition::{CompositionDrawingSurface, SpriteVisual},
    Win32::{
        Foundation::*,
        Globalization::*,
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::*,
        },
        System::{
            SystemInformation::GetLocalTime, Threading::GetSystemTimes,
            WinRT::Composition::ICompositionDrawingSurfaceInterop,
        },
    },
    core::*,
};

use windows_numerics::{Matrix3x2, Vector2};

use crate::gfx::Devices;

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
    a: 0.62,
};

const CPU_HISTORY: usize = 30;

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

pub struct TextStyle {
    pub format: IDWriteTextFormat,
    pub scale: f32,
}

impl TextStyle {
    pub fn new(dev: &Devices, scale: f32) -> Result<Self> {
        unsafe {
            let format = dev.dwrite.CreateTextFormat(
                w!("Segoe UI Variable Text"),
                None,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                13.5 * scale,
                w!(""),
            )?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            Ok(Self { format, scale })
        }
    }

    // Lays out `label` (small, regular weight) followed by `value`, on one baseline.
    fn layout(
        &self,
        dev: &Devices,
        label: &str,
        value: &str,
    ) -> Result<(IDWriteTextLayout, DWRITE_TEXT_RANGE)> {
        let text: Vec<u16> = format!("{label}{value}").encode_utf16().collect();
        let range = DWRITE_TEXT_RANGE {
            startPosition: 0,
            length: label.encode_utf16().count() as u32,
        };
        unsafe {
            let layout = dev
                .dwrite
                .CreateTextLayout(&text, &self.format, 4096.0, 4096.0)?;
            layout.SetFontWeight(DWRITE_FONT_WEIGHT_NORMAL, range)?;
            layout.SetFontSize(12.0 * self.scale, range)?;
            Ok((layout, range))
        }
    }
}

fn text_size(layout: &IDWriteTextLayout) -> Result<(f32, f32)> {
    let mut metrics = DWRITE_TEXT_METRICS::default();
    unsafe { layout.GetMetrics(&mut metrics)? };
    Ok((metrics.widthIncludingTrailingWhitespace, metrics.height))
}

unsafe fn draw_label_value(
    dc: &ID2D1DeviceContext,
    layout: &IDWriteTextLayout,
    label_range: DWRITE_TEXT_RANGE,
    origin: Vector2,
) -> Result<()> {
    unsafe {
        let bright = dc.CreateSolidColorBrush(&BRIGHT, None)?;
        let dim = dc.CreateSolidColorBrush(&DIM, None)?;
        layout.SetDrawingEffect(&dim, label_range)?;
        dc.DrawTextLayout(origin, layout, &bright, D2D1_DRAW_TEXT_OPTIONS_NONE);
    }
    Ok(())
}

fn local_time() -> SYSTEMTIME {
    unsafe { GetLocalTime() }
}

pub fn ms_until_next_minute() -> u32 {
    let now = local_time();
    (60 - now.wSecond.min(59) as u32) * 1000 - (now.wMilliseconds.min(999) as u32) + 25
}

fn clock_strings() -> (String, String) {
    let now = local_time();
    let mut buffer = [0u16; 64];
    unsafe {
        let n = GetDateFormatEx(
            PCWSTR::null(),
            ENUM_DATE_FORMATS_FLAGS(0),
            Some(&now),
            w!("ddd d MMM"),
            Some(&mut buffer),
            None,
        );
        let date = String::from_utf16_lossy(&buffer[..(n.max(1) - 1) as usize]);
        let n = GetTimeFormatEx(
            PCWSTR::null(),
            TIME_NOSECONDS,
            Some(&now),
            PCWSTR::null(),
            Some(&mut buffer),
        );
        let time = String::from_utf16_lossy(&buffer[..(n.max(1) - 1) as usize]);
        (date, time)
    }
}

pub struct Clock {
    pub canvas: Canvas,
    shown: String,
}

impl Clock {
    pub fn new(dev: &Devices) -> Result<Self> {
        Ok(Self {
            canvas: Canvas::new(dev)?,
            shown: String::new(),
        })
    }

    pub fn update(
        &mut self,
        dev: &Devices,
        style: &TextStyle,
        height: i32,
        force: bool,
    ) -> Result<()> {
        let (date, time) = clock_strings();
        let label = format!("{date}   ");
        let text = format!("{label}{time}");
        if text == self.shown && !force {
            return Ok(());
        }
        let (layout, label_range) = style.layout(dev, &label, &time)?;
        let (text_w, text_h) = text_size(&layout)?;
        let origin = Vector2 {
            X: 0.0,
            Y: ((height as f32 - text_h) / 2.0).round(),
        };
        self.canvas
            .draw(text_w.ceil() as i32 + 1, height, |dc| unsafe {
                draw_label_value(dc, &layout, label_range, origin)
            })?;
        self.shown = text;
        Ok(())
    }
}

pub struct Cpu {
    pub canvas: Canvas,
    previous: Option<(u64, u64)>,
    history: VecDeque<f32>,
}

fn filetime(t: FILETIME) -> u64 {
    ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64
}

impl Cpu {
    pub fn new(dev: &Devices) -> Result<Self> {
        Ok(Self {
            canvas: Canvas::new(dev)?,
            previous: None,
            history: VecDeque::with_capacity(CPU_HISTORY),
        })
    }

    // Whole-machine CPU load since the last call, 0.0 to 1.0.
    pub fn sample(&mut self) {
        let (mut idle, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        if unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.is_err() {
            return;
        }
        // Kernel time already includes idle time.
        let (idle, total) = (filetime(idle), filetime(kernel) + filetime(user));
        if let Some((prev_idle, prev_total)) = self.previous {
            let (d_idle, d_total) = (
                idle.saturating_sub(prev_idle),
                total.saturating_sub(prev_total),
            );
            if d_total > 0 {
                if self.history.len() == CPU_HISTORY {
                    self.history.pop_front();
                }
                self.history
                    .push_back((1.0 - d_idle as f32 / d_total as f32).clamp(0.0, 1.0));
            }
        }
        self.previous = Some((idle, total));
    }

    pub fn draw(&mut self, dev: &Devices, style: &TextStyle, height: i32) -> Result<()> {
        let s = style.scale;
        let value = match self.history.back() {
            Some(load) => format!("{:.0}%", load * 100.0),
            None => String::new(),
        };
        let (layout, label_range) = style.layout(dev, "CPU  ", &value)?;
        let (_, text_h) = text_size(&layout)?;
        // Reserve room for the widest value so the widget never changes width.
        let (widest, _) = text_size(&style.layout(dev, "CPU  ", "100%")?.0)?;

        let (gap, spark_w, spark_h) = (10.0 * s, 46.0 * s, 16.0 * s);
        let width = (widest + gap + spark_w).ceil() as i32 + 1;
        let origin = Vector2 {
            X: 0.0,
            Y: ((height as f32 - text_h) / 2.0).round(),
        };
        let history = &self.history;

        self.canvas.draw(width, height, |dc| unsafe {
            draw_label_value(dc, &layout, label_range, origin)?;
            if history.len() >= 2 {
                let brush = dc.CreateSolidColorBrush(&BRIGHT, None)?;
                let left = widest + gap;
                let bottom = (height as f32 + spark_h) / 2.0;
                let step = spark_w / (CPU_HISTORY - 1) as f32;
                let first = CPU_HISTORY - history.len();
                let point = |i: usize, load: f32| Vector2 {
                    X: left + (first + i) as f32 * step,
                    Y: bottom - load * spark_h,
                };
                for (i, pair) in history.iter().zip(history.iter().skip(1)).enumerate() {
                    dc.DrawLine(
                        point(i, *pair.0),
                        point(i + 1, *pair.1),
                        &brush,
                        1.25 * s,
                        None,
                    );
                }
            }
            Ok(())
        })
    }
}
