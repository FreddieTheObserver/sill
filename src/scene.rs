use std::{rc::Rc, time::Duration};
use windows::{
    UI::{
        Color,
        Composition::{Desktop::DesktopWindowTarget, *},
    },
    Win32::{
        Foundation::{HWND, RECT},
        Graphics::Gdi::{CreateRectRgn, DeleteObject, SetWindowRgn},
        System::WinRT::Composition::ICompositorDesktopInterop,
    },
    core::*,
};
use windows_numerics::{Vector2, Vector3};

use crate::{
    DebugView,
    bar::{Bar, Notifier, Target},
    gfx::Devices,
    glass::{Glass, Params},
    wallpaper,
    widgets::{MenuItem, Section, Signal, Wake, Widget},
};

// Layout, in device-independent pixels.
pub const BAR_HEIGHT: f32 = 44.0;
pub const MARGIN: f32 = 8.0;
const RADIUS: f32 = 18.0;
const BEVEL: f32 = 14.0;
const REFRACTION: f32 = 16.0;
const BLUR: f32 = 2.2;
const STRIP_MARGIN: f32 = 28.0;
const TINT: [f32; 4] = [0.015, 0.015, 0.02, 0.30];
const HOVER_RADIUS: f32 = 9.0;
// How far past the pill its shadow reaches, so the click region keeps it whole.
const SHADOW_ROOM: f32 = 10.0;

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

// Everything on screen: the glass, the hover highlight and the widget bar.
pub struct Scene {
    hwnd: HWND,
    dev: Rc<Devices>,
    _target: DesktopWindowTarget,
    root: ContainerVisual,
    content: ContainerVisual,
    glass: Glass,
    highlight: SpriteVisual,
    highlight_shape: CompositionRoundedRectangleGeometry,
    bar: Bar,
    geo: Geometry,
    strip_rect: RECT,
    // What the desktop looked like when the strip was last loaded.
    desktop: Option<wallpaper::Desktop>,
    // Last known pointer position in window pixels, kept so the highlight can
    // be re-aimed when a relayout moves things under a still pointer.
    pointer: Option<(i32, i32)>,
    hovered: Option<Target>,
    debug: DebugView,
}

fn ms(value: u64) -> windows::Foundation::TimeSpan {
    Duration::from_millis(value).into()
}

impl Scene {
    pub fn new(
        hwnd: HWND,
        dev: Rc<Devices>,
        debug: DebugView,
        log_views: bool,
        widgets: Vec<(Section, Box<dyn Widget>)>,
        notifier: Notifier,
    ) -> Result<Self> {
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

        let bar = Bar::new(&dev, widgets, notifier, log_views)?;

        let layers = root.Children()?;
        layers.InsertAtTop(&glass.visual)?;
        layers.InsertAtTop(&highlight)?;
        layers.InsertAtTop(&content)?;
        content.Children()?.InsertAtTop(bar.visual())?;
        target.SetRoot(&root)?;

        Ok(Self {
            hwnd,
            dev,
            _target: target,
            root,
            content,
            glass,
            highlight,
            highlight_shape,
            bar,
            geo: Geometry::default(),
            strip_rect: RECT::default(),
            desktop: None,
            pointer: None,
            hovered: None,
            debug,
        })
    }

    // Called whenever the window rect, monitor or DPI changes.
    pub fn layout(&mut self, window: RECT, monitor: RECT, scale: f32) -> Result<()> {
        let (w, h) = (window.right - window.left, window.bottom - window.top);
        let geo = Geometry {
            scale,
            window,
            monitor,
            pill: RECT::default(),
        };
        // The most room the bar may take. It covers only what its content
        // needs, and `geo.pill` follows it.
        let margin = geo.px(MARGIN);
        let room = RECT {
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

        self.bar.set_area(&self.dev, room, scale)?;
        self.geo.pill = self.bar.pill();
        self.reload_wallpaper()?;
        self.clip_to_pill();
        self.aim_highlight()?;
        self.dev.trim();
        Ok(())
    }

    // Runs after every change to the bar. When the bar's width changed, the
    // glass is drawn again around it and the click region follows.
    fn follow_bar(&mut self) -> Result<()> {
        let pill = self.bar.pill();
        if pill != self.geo.pill {
            self.geo.pill = pill;
            self.render_glass()?;
            self.clip_to_pill();
        }
        self.aim_highlight()
    }

    // Only the pill and its shadow take clicks; beside it they go through to
    // whatever is behind. A plain rectangle on purpose: GDI regions have
    // stepped edges, and a rounded one would cut into the glass's smooth rim.
    fn clip_to_pill(&self) {
        let room = self.geo.px(SHADOW_ROOM);
        let p = self.geo.pill;
        unsafe {
            let region = CreateRectRgn(p.left - room, p.top - room, p.right + room, p.bottom + room);
            // On success the window owns the region.
            if SetWindowRgn(self.hwnd, Some(region), true) == 0 {
                let _ = DeleteObject(region.into());
            }
        }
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
        let desktop = wallpaper::query(g.monitor);
        let strip = wallpaper::load(g.monitor, self.strip_rect, &desktop);
        self.desktop = Some(desktop);
        self.glass.set_strip(&self.dev, &strip)?;
        self.render_glass()?;
        self.dev.trim();
        Ok(())
    }

    // Called when the wallpaper may have changed. Reloads only if it did.
    pub fn check_wallpaper(&mut self) -> Result<()> {
        if self.desktop.as_ref() == Some(&wallpaper::query(self.geo.monitor)) {
            return Ok(());
        }
        self.reload_wallpaper()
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

    pub fn widget_count(&self) -> usize {
        self.bar.len()
    }

    pub fn next_wake(&self, index: usize) -> Option<Wake> {
        self.bar.next_wake(index)
    }

    pub fn wake_widget(&mut self, index: usize) -> Result<()> {
        if self.bar.wake(index)? {
            self.follow_bar()?;
        }
        Ok(())
    }

    // Used after anything that makes every widget stale at once: waking from
    // sleep, a clock change, leaving a fullscreen app.
    pub fn refresh_widgets(&mut self) -> Result<()> {
        if self.bar.refresh_all()? {
            self.follow_bar()?;
        }
        Ok(())
    }

    pub fn signal(&mut self, signal: Signal) -> Result<()> {
        if self.bar.signal(signal)? {
            self.follow_bar()?;
        }
        Ok(())
    }

    pub fn icons_ready(&mut self) -> Result<()> {
        if self.bar.icons_arrived()? {
            self.follow_bar()?;
            self.dev.trim();
        }
        Ok(())
    }

    // `x` and `y` are window pixels. Returns the widget that took the click.
    pub fn click(&mut self, x: i32, y: i32, front: isize) -> Result<Option<usize>> {
        let Some(target) = self.bar.region_at(x, y) else {
            return Ok(None);
        };
        let w = self.geo.window;
        let anchor = self.bar.region_rect(target).map_or(w, |r| RECT {
            left: w.left + r.left,
            top: w.top + r.top,
            right: w.left + r.right,
            bottom: w.top + r.bottom,
        });
        if self.bar.click(target, front, anchor)? {
            self.follow_bar()?;
        }
        Ok(Some(target.0))
    }

    // What a right-click at `x`, `y` (window pixels) offers, if the widget
    // there has a menu of its own.
    pub fn menu_at(&self, x: i32, y: i32) -> Option<(Target, Vec<MenuItem>)> {
        let target = self.bar.region_at(x, y)?;
        let items = self.bar.menu(target);
        (!items.is_empty()).then_some((target, items))
    }

    // Returns the widget that took the pick.
    pub fn menu_pick(&mut self, target: Target, item: u32) -> Result<usize> {
        if self.bar.menu_pick(target, item)? {
            self.follow_bar()?;
        }
        Ok(target.0)
    }

    // `x` and `y` are window pixels.
    pub fn scroll(&mut self, x: i32, y: i32, notches: f32) -> Result<()> {
        let Some(target) = self.bar.region_at(x, y) else {
            return Ok(());
        };
        if self.bar.scroll(target, notches)? {
            self.follow_bar()?;
        }
        Ok(())
    }

    fn fade(&self, visual: &SpriteVisual, to: f32, duration_ms: u64) -> Result<()> {
        let animation = self.dev.compositor.CreateScalarKeyFrameAnimation()?;
        animation.InsertKeyFrame(1.0, to)?;
        animation.SetDuration(ms(duration_ms))?;
        visual.StartAnimation(h!("Opacity"), &animation)
    }

    // `point` is in window pixels, or None when the pointer has left the dock.
    pub fn hover(&mut self, point: Option<(i32, i32)>) -> Result<()> {
        self.pointer = point;
        self.aim_highlight()
    }

    // Puts the highlight on whatever is under the pointer right now. Called
    // on pointer moves and after every relayout, since either can change it.
    fn aim_highlight(&mut self) -> Result<()> {
        let over = self.pointer.and_then(|(x, y)| self.bar.region_at(x, y));
        let Some(r) = over.and_then(|target| self.bar.region_rect(target)) else {
            if self.hovered.take().is_some() {
                self.fade(&self.highlight, 0.0, 220)?;
            }
            return Ok(());
        };
        let size = Vector2 {
            X: (r.right - r.left) as f32,
            Y: (r.bottom - r.top) as f32,
        };
        let corner = HOVER_RADIUS * self.geo.scale;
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
        if self.hovered.replace(over.unwrap()).is_none() {
            self.fade(&self.highlight, 1.0, 110)?;
        }
        Ok(())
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
