pub mod canvas;
pub mod element;
mod icons;

use taffy::prelude::*;
use windows::{
    UI::Composition::ContainerVisual,
    Win32::{
        Foundation::{E_FAIL, HWND, LPARAM, RECT, WPARAM},
        Graphics::{
            Direct2D::{
                Common::{D2D_RECT_F, D2D1_COLOR_F},
                *,
            },
            DirectWrite::*,
        },
        UI::WindowsAndMessaging::PostMessageW,
    },
    core::{Error, Result, w},
};
use windows_numerics::{Vector2, Vector3};

use crate::{
    gfx::Devices,
    widgets::{Click, MenuItem, Section, Signal, Wake, Widget},
};
use canvas::Canvas;
use element::{Element, Role, Span, Tone};
use icons::Icons;

// Layout, in device-independent pixels.
const PADDING: f32 = 18.0;
const WIDGET_GAP: f32 = 26.0;
const VALUE_SIZE: f32 = 13.5;
const LABEL_SIZE: f32 = 12.0;
const SPARK_SIZE: (f32, f32) = (46.0, 16.0);
// How far a whole-widget hover region reaches past the widget's own box.
const REGION_OUTSET: f32 = 10.0;
const REGION_INSET: f32 = 6.0;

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
const FAINT: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 1.0,
    g: 1.0,
    b: 1.0,
    a: 0.16,
};
const UNDER: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 1.0,
    g: 1.0,
    b: 1.0,
    a: 0.32,
};

// How another thread tells the window that something is waiting for it.
// `param` arrives as the message's wParam.
#[derive(Clone, Copy)]
pub struct Notifier {
    pub hwnd: isize,
    pub message: u32,
    pub param: usize,
}

impl Notifier {
    pub fn notify(&self) {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.hwnd as _)),
                self.message,
                WPARAM(self.param),
                LPARAM(0),
            );
        }
    }
}

fn lay<T>(result: std::result::Result<T, taffy::TaffyError>) -> Result<T> {
    result.map_err(|e| Error::new(E_FAIL, format!("layout: {e}")))
}

// An element with its text already shaped, its icons looked up and every leaf
// measured, in physical pixels. Built once per view change and reused for
// layout and paint.
enum Prepared {
    Text {
        layout: IDWriteTextLayout,
        labels: Vec<DWRITE_TEXT_RANGE>,
        size: (f32, f32),
    },
    Spark {
        values: Vec<f32>,
        capacity: usize,
        size: (f32, f32),
    },
    Glyph {
        layout: IDWriteTextLayout,
        under: Option<IDWriteTextLayout>,
        tone: Tone,
        size: (f32, f32),
    },
    Icon {
        bitmap: Option<ID2D1Bitmap>,
        size: (f32, f32),
    },
    Pill {
        tone: Tone,
        size: (f32, f32),
    },
    Stack {
        column: bool,
        gap: f32,
        children: Vec<Prepared>,
    },
    Button {
        id: u32,
        size: (f32, f32),
        child: Box<Prepared>,
    },
}

struct Typeset {
    dwrite: IDWriteFactory,
    format: IDWriteTextFormat,
    icons: IDWriteTextFormat,
    tabular: IDWriteTypography,
    ellipsis: IDWriteInlineObject,
    scale: f32,
}

impl Typeset {
    fn new(dev: &Devices, scale: f32) -> Result<Self> {
        unsafe {
            let format = dev.dwrite.CreateTextFormat(
                w!("Segoe UI Variable Text"),
                None,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                VALUE_SIZE * scale,
                w!(""),
            )?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            // Equal-width digits, so a changing number never nudges its neighbours.
            let tabular = dev.dwrite.CreateTypography()?;
            tabular.AddFontFeature(DWRITE_FONT_FEATURE {
                nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
                parameter: 1,
            })?;
            let ellipsis = dev.dwrite.CreateEllipsisTrimmingSign(&format)?;
            // Each glyph gets its own square layout, so centring both ways
            // puts the icon in the middle whatever the font's metrics.
            let icons = dev.dwrite.CreateTextFormat(
                w!("Segoe Fluent Icons"),
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                VALUE_SIZE * scale,
                w!(""),
            )?;
            icons.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            icons.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            icons.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            Ok(Self {
                dwrite: dev.dwrite.clone(),
                format,
                icons,
                tabular,
                ellipsis,
                scale,
            })
        }
    }

    fn px(&self, dip: f32) -> f32 {
        (dip * self.scale).round()
    }

    // `side` is in physical pixels.
    fn glyph(&self, code: char, side: f32) -> Result<IDWriteTextLayout> {
        let mut buffer = [0u16; 2];
        let text = code.encode_utf16(&mut buffer);
        unsafe {
            let layout = self.dwrite.CreateTextLayout(text, &self.icons, side, side)?;
            layout.SetFontSize(
                side,
                DWRITE_TEXT_RANGE {
                    startPosition: 0,
                    length: text.len() as u32,
                },
            )?;
            Ok(layout)
        }
    }

    fn shape(
        &self,
        spans: &[Span],
        limit: Option<f32>,
    ) -> Result<(IDWriteTextLayout, Vec<DWRITE_TEXT_RANGE>, (f32, f32))> {
        let mut text: Vec<u16> = Vec::new();
        let mut labels = Vec::new();
        for span in spans {
            let start = text.len() as u32;
            text.extend(span.text.encode_utf16());
            if span.role == Role::Label {
                labels.push(DWRITE_TEXT_RANGE {
                    startPosition: start,
                    length: text.len() as u32 - start,
                });
            }
        }
        let width = limit.map_or(8192.0, |dip| self.px(dip));
        unsafe {
            let layout = self
                .dwrite
                .CreateTextLayout(&text, &self.format, width, 8192.0)?;
            if limit.is_some() {
                layout.SetTrimming(
                    &DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        delimiter: 0,
                        delimiterCount: 0,
                    },
                    &self.ellipsis,
                )?;
            }
            let everything = DWRITE_TEXT_RANGE {
                startPosition: 0,
                length: text.len() as u32,
            };
            layout.SetTypography(&self.tabular, everything)?;
            for range in &labels {
                layout.SetFontWeight(DWRITE_FONT_WEIGHT_NORMAL, *range)?;
                layout.SetFontSize(LABEL_SIZE * self.scale, *range)?;
            }
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            let size = (
                metrics.widthIncludingTrailingWhitespace.min(width).ceil(),
                metrics.height.ceil(),
            );
            Ok((layout, labels, size))
        }
    }
}

fn prepare(typeset: &Typeset, icons: &mut Icons, element: &Element) -> Result<Prepared> {
    let mut children = |list: &[Element]| -> Result<Vec<Prepared>> {
        list.iter().map(|c| prepare(typeset, icons, c)).collect()
    };
    Ok(match element {
        Element::Text {
            spans,
            widest,
            limit,
        } => {
            let (layout, labels, mut size) = typeset.shape(spans, *limit)?;
            if !widest.is_empty() {
                size.0 = size.0.max(typeset.shape(widest, *limit)?.2.0);
            }
            Prepared::Text {
                layout,
                labels,
                size,
            }
        }
        Element::Glyph {
            code,
            under,
            size,
            tone,
        } => {
            let side = typeset.px(*size);
            Prepared::Glyph {
                layout: typeset.glyph(*code, side)?,
                under: under.map(|c| typeset.glyph(c, side)).transpose()?,
                tone: *tone,
                size: (side, side),
            }
        }
        Element::Spark { values, capacity } => Prepared::Spark {
            values: values.clone(),
            capacity: (*capacity).max(2),
            size: (typeset.px(SPARK_SIZE.0), typeset.px(SPARK_SIZE.1)),
        },
        Element::Row {
            gap,
            children: list,
        } => Prepared::Stack {
            column: false,
            gap: typeset.px(*gap),
            children: children(list)?,
        },
        Element::Column {
            gap,
            children: list,
        } => Prepared::Stack {
            column: true,
            gap: typeset.px(*gap),
            children: children(list)?,
        },
        Element::Icon { source, size } => {
            let side = typeset.px(*size);
            Prepared::Icon {
                bitmap: icons.get(source, side as u32),
                size: (side, side),
            }
        }
        Element::Pill {
            width,
            height,
            tone,
        } => Prepared::Pill {
            tone: *tone,
            size: (typeset.px(*width), typeset.px(*height)),
        },
        Element::Button {
            id,
            width,
            height,
            child,
        } => Prepared::Button {
            id: *id,
            size: (typeset.px(*width), typeset.px(*height)),
            child: Box::new(prepare(typeset, icons, child)?),
        },
    })
}

fn fixed(size: (f32, f32)) -> Style {
    Style {
        size: Size {
            width: length(size.0),
            height: length(size.1),
        },
        flex_shrink: 0.0,
        ..Default::default()
    }
}

fn build(tree: &mut TaffyTree<()>, prepared: &Prepared) -> Result<NodeId> {
    match prepared {
        Prepared::Text { size, .. }
        | Prepared::Spark { size, .. }
        | Prepared::Glyph { size, .. }
        | Prepared::Icon { size, .. }
        | Prepared::Pill { size, .. } => lay(tree.new_leaf(fixed(*size))),
        Prepared::Stack {
            column,
            gap,
            children,
        } => {
            let nodes = children
                .iter()
                .map(|c| build(tree, c))
                .collect::<Result<Vec<_>>>()?;
            lay(tree.new_with_children(
                Style {
                    display: Display::Flex,
                    flex_direction: if *column {
                        FlexDirection::Column
                    } else {
                        FlexDirection::Row
                    },
                    align_items: AlignItems::CENTER,
                    flex_shrink: 0.0,
                    gap: Size {
                        width: length(*gap),
                        height: length(*gap),
                    },
                    ..Default::default()
                },
                &nodes,
            ))
        }
        Prepared::Button { size, child, .. } => {
            let node = build(tree, child)?;
            lay(tree.new_with_children(
                Style {
                    display: Display::Flex,
                    align_items: AlignItems::CENTER,
                    justify_content: JustifyContent::CENTER,
                    ..fixed(*size)
                },
                &[node],
            ))
        }
    }
}

// A leaf and where it landed inside its widget's canvas.
struct Placed<'a> {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    leaf: &'a Prepared,
}

// A part of a widget that can be hovered and clicked, in window pixels.
#[derive(Clone, Copy)]
struct Region {
    id: u32,
    rect: RECT,
}

fn place<'a>(
    tree: &TaffyTree<()>,
    node: NodeId,
    prepared: &'a Prepared,
    origin: (f32, f32),
    leaves: &mut Vec<Placed<'a>>,
    buttons: &mut Vec<(u32, [f32; 4])>,
) -> Result<()> {
    let layout = lay(tree.layout(node))?;
    let (x, y) = (origin.0 + layout.location.x, origin.1 + layout.location.y);
    let (width, height) = (layout.size.width, layout.size.height);
    match prepared {
        Prepared::Stack { children, .. } => {
            let nodes = lay(tree.children(node))?;
            for (child_node, child) in nodes.into_iter().zip(children) {
                place(tree, child_node, child, (x, y), leaves, buttons)?;
            }
        }
        Prepared::Button { id, child, .. } => {
            buttons.push((*id, [x, y, width, height]));
            if let Some(child_node) = lay(tree.children(node))?.first() {
                place(tree, *child_node, child, (x, y), leaves, buttons)?;
            }
        }
        leaf => leaves.push(Placed {
            x,
            y,
            width,
            height,
            leaf,
        }),
    }
    Ok(())
}

unsafe fn paint(dc: &ID2D1DeviceContext, placed: &[Placed], scale: f32) -> Result<()> {
    unsafe {
        let bright = dc.CreateSolidColorBrush(&BRIGHT, None)?;
        let dim = dc.CreateSolidColorBrush(&DIM, None)?;
        let faint = dc.CreateSolidColorBrush(&FAINT, None)?;
        let underlay = dc.CreateSolidColorBrush(&UNDER, None)?;
        for item in placed {
            let rect = D2D_RECT_F {
                left: item.x,
                top: item.y,
                right: item.x + item.width,
                bottom: item.y + item.height,
            };
            match item.leaf {
                Prepared::Text { layout, labels, .. } => {
                    for range in labels {
                        layout.SetDrawingEffect(&dim, *range)?;
                    }
                    dc.DrawTextLayout(
                        Vector2 {
                            X: item.x,
                            Y: item.y,
                        },
                        layout,
                        &bright,
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    );
                }
                Prepared::Spark {
                    values, capacity, ..
                } => {
                    let step = item.width / (*capacity - 1) as f32;
                    let first = capacity.saturating_sub(values.len());
                    let point = |i: usize, v: f32| Vector2 {
                        X: item.x + (first + i) as f32 * step,
                        Y: item.y + item.height - v.clamp(0.0, 1.0) * item.height,
                    };
                    for (i, pair) in values.windows(2).enumerate() {
                        dc.DrawLine(
                            point(i, pair[0]),
                            point(i + 1, pair[1]),
                            &bright,
                            1.25 * scale,
                            None,
                        );
                    }
                }
                Prepared::Glyph {
                    layout,
                    under,
                    tone,
                    ..
                } => {
                    let brush = match tone {
                        Tone::Bright => &bright,
                        Tone::Dim => &dim,
                        Tone::Hidden => continue,
                    };
                    let origin = Vector2 {
                        X: item.x,
                        Y: item.y,
                    };
                    if let Some(under) = under {
                        dc.DrawTextLayout(origin, under, &underlay, D2D1_DRAW_TEXT_OPTIONS_NONE);
                    }
                    dc.DrawTextLayout(origin, layout, brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
                }
                Prepared::Icon {
                    bitmap: Some(bitmap),
                    ..
                } => dc.DrawBitmap(
                    bitmap,
                    Some(&rect),
                    1.0,
                    D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                    None,
                    None,
                ),
                // Shown only until the real icon arrives from the worker.
                Prepared::Icon { bitmap: None, .. } => {
                    let radius = item.width * 0.22;
                    dc.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect,
                            radiusX: radius,
                            radiusY: radius,
                        },
                        &faint,
                    );
                }
                Prepared::Pill { tone, .. } => {
                    let brush = match tone {
                        Tone::Bright => &bright,
                        Tone::Dim => &dim,
                        Tone::Hidden => continue,
                    };
                    let radius = item.height / 2.0;
                    dc.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect,
                            radiusX: radius,
                            radiusY: radius,
                        },
                        brush,
                    );
                }
                Prepared::Stack { .. } | Prepared::Button { .. } => {}
            }
        }
    }
    Ok(())
}

struct Slot {
    widget: Box<dyn Widget>,
    section: Section,
    view: Option<Element>,
    prepared: Option<Prepared>,
    canvas: Canvas,
    regions: Vec<Region>,
}

// Hosts the widgets: asks each for its view, lays them all out in three
// sections (start, centre, end) and repaints only the ones that changed.
pub struct Bar {
    container: ContainerVisual,
    slots: Vec<Slot>,
    typeset: Option<Typeset>,
    icons: Icons,
    area: RECT,
    // The part of `area` the bar actually covers: as wide as its content and
    // centred, like a dock.
    pill: RECT,
    log_views: bool,
}

// A slot index and a region index within it.
pub type Target = (usize, usize);

impl Bar {
    pub fn new(
        dev: &Devices,
        widgets: Vec<(Section, Box<dyn Widget>)>,
        notifier: Notifier,
        log_views: bool,
    ) -> Result<Self> {
        let container = dev.compositor.CreateContainerVisual()?;
        let mut slots = Vec::with_capacity(widgets.len());
        for (section, mut widget) in widgets {
            widget.update();
            let canvas = Canvas::new(dev)?;
            container.Children()?.InsertAtTop(&canvas.visual)?;
            slots.push(Slot {
                widget,
                section,
                view: None,
                prepared: None,
                canvas,
                regions: Vec::new(),
            });
        }
        Ok(Self {
            container,
            slots,
            typeset: None,
            icons: Icons::new(dev, notifier),
            area: RECT::default(),
            pill: RECT::default(),
            log_views,
        })
    }

    pub fn visual(&self) -> &ContainerVisual {
        &self.container
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn next_wake(&self, index: usize) -> Option<Wake> {
        self.slots.get(index)?.widget.next_wake()
    }

    pub fn region_at(&self, x: i32, y: i32) -> Option<Target> {
        self.slots.iter().enumerate().find_map(|(slot, s)| {
            let region = s.regions.iter().position(|r| {
                x >= r.rect.left && x < r.rect.right && y >= r.rect.top && y < r.rect.bottom
            })?;
            Some((slot, region))
        })
    }

    pub fn pill(&self) -> RECT {
        self.pill
    }

    pub fn region_rect(&self, target: Target) -> Option<RECT> {
        Some(self.slots.get(target.0)?.regions.get(target.1)?.rect)
    }

    // `area` is the most room the bar may take, in window pixels. Everything
    // is re-shaped because a new scale changes every font size.
    pub fn set_area(&mut self, dev: &Devices, area: RECT, scale: f32) -> Result<()> {
        self.area = area;
        self.typeset = Some(Typeset::new(dev, scale)?);
        let mut changed = vec![false; self.slots.len()];
        for (index, flag) in changed.iter_mut().enumerate() {
            *flag = self.sync(index, true)?;
        }
        self.arrange(&changed)
    }

    // Runs one widget's update. Returns whether anything on screen changed.
    pub fn wake(&mut self, index: usize) -> Result<bool> {
        let Some(slot) = self.slots.get_mut(index) else {
            return Ok(false);
        };
        slot.widget.update();
        self.resync(index)
    }

    // `front` is the window that was in front when the button went down;
    // `anchor` is the clicked region in screen pixels.
    pub fn click(&mut self, target: Target, front: isize, anchor: RECT) -> Result<bool> {
        self.act(target, |widget, id| {
            widget.on_click(Click {
                target: id,
                front,
                anchor,
            })
        })
    }

    pub fn menu(&self, target: Target) -> Vec<MenuItem> {
        let Some(slot) = self.slots.get(target.0) else {
            return Vec::new();
        };
        let Some(region) = slot.regions.get(target.1) else {
            return Vec::new();
        };
        slot.widget.menu(region.id)
    }

    pub fn menu_pick(&mut self, target: Target, item: u32) -> Result<bool> {
        self.act(target, |widget, id| widget.on_menu(id, item))
    }

    pub fn scroll(&mut self, target: Target, notches: f32) -> Result<bool> {
        self.act(target, |widget, id| widget.on_scroll(id, notches))
    }

    fn act(&mut self, target: Target, action: impl FnOnce(&mut dyn Widget, u32)) -> Result<bool> {
        let Some(slot) = self.slots.get_mut(target.0) else {
            return Ok(false);
        };
        let Some(region) = slot.regions.get(target.1) else {
            return Ok(false);
        };
        let id = region.id;
        action(slot.widget.as_mut(), id);
        self.resync(target.0)
    }

    pub fn refresh_all(&mut self) -> Result<bool> {
        self.update_where(|_| true)
    }

    pub fn signal(&mut self, signal: Signal) -> Result<bool> {
        self.update_where(|widget| widget.listens(signal))
    }

    // Called when the icon worker reports results: widgets showing icons are
    // prepared again so placeholders are swapped for the real thing.
    pub fn icons_arrived(&mut self) -> Result<bool> {
        if !self.icons.collect() {
            return Ok(false);
        }
        let mut changed = vec![false; self.slots.len()];
        for (index, flag) in changed.iter_mut().enumerate() {
            if self.slots[index]
                .view
                .as_ref()
                .is_some_and(Element::has_icons)
            {
                *flag = self.sync(index, true)?;
            }
        }
        if changed.contains(&true) {
            self.arrange(&changed)?;
        }
        Ok(true)
    }

    fn update_where(&mut self, wanted: impl Fn(&dyn Widget) -> bool) -> Result<bool> {
        let mut changed = vec![false; self.slots.len()];
        for (index, flag) in changed.iter_mut().enumerate() {
            if wanted(self.slots[index].widget.as_ref()) {
                self.slots[index].widget.update();
                *flag = self.sync(index, false)?;
            }
        }
        let any = changed.contains(&true);
        if any {
            self.arrange(&changed)?;
        }
        Ok(any)
    }

    fn resync(&mut self, index: usize) -> Result<bool> {
        if !self.sync(index, false)? {
            return Ok(false);
        }
        let mut changed = vec![false; self.slots.len()];
        changed[index] = true;
        self.arrange(&changed)?;
        Ok(true)
    }

    // Asks the widget for its view and prepares it again only if it differs
    // from what is already on screen.
    fn sync(&mut self, index: usize, force: bool) -> Result<bool> {
        let Some(typeset) = &self.typeset else {
            return Ok(false);
        };
        let slot = &mut self.slots[index];
        let view = slot.widget.view();
        if !force && slot.view.as_ref() == Some(&view) {
            return Ok(false);
        }
        if self.log_views && slot.view.as_ref() != Some(&view) {
            crate::log!("view {index}: {view:?}");
        }
        slot.prepared = Some(prepare(typeset, &mut self.icons, &view)?);
        slot.view = Some(view);
        Ok(true)
    }

    fn arrange(&mut self, changed: &[bool]) -> Result<()> {
        let Some(typeset) = &self.typeset else {
            return Ok(());
        };
        let scale = typeset.scale;
        let area = self.area;
        let height = (area.bottom - area.top) as f32;

        // The tree is tiny, so it is rebuilt from scratch on every change;
        // the expensive part, shaping text, is cached in `Prepared`.
        let mut tree: TaffyTree<()> = TaffyTree::new();
        let mut sections: [Vec<NodeId>; 3] = Default::default();
        let mut widget_nodes = Vec::with_capacity(self.slots.len());
        for slot in &self.slots {
            let Some(prepared) = &slot.prepared else {
                return Ok(());
            };
            let content = build(&mut tree, prepared)?;
            let empty = slot.view.as_ref().is_some_and(Element::is_empty);
            let node = lay(tree.new_with_children(
                Style {
                    display: if empty { Display::None } else { Display::Flex },
                    align_items: AlignItems::CENTER,
                    flex_shrink: 0.0,
                    size: Size {
                        width: auto(),
                        height: percent(1.0),
                    },
                    ..Default::default()
                },
                &[content],
            ))?;
            sections[slot.section as usize].push(node);
            widget_nodes.push((node, content));
        }

        // Sections sit side by side at their natural width. One with nothing
        // to show is left out, gap and all.
        let mut section_nodes = Vec::with_capacity(3);
        for (index, children) in sections.iter().enumerate() {
            let shown = self.slots.iter().any(|slot| {
                slot.section as usize == index && !slot.view.as_ref().is_some_and(Element::is_empty)
            });
            section_nodes.push(lay(tree.new_with_children(
                Style {
                    display: if shown { Display::Flex } else { Display::None },
                    flex_direction: FlexDirection::Row,
                    align_items: AlignItems::CENTER,
                    flex_shrink: 0.0,
                    size: Size {
                        width: auto(),
                        height: percent(1.0),
                    },
                    gap: Size {
                        width: length(typeset.px(WIDGET_GAP)),
                        height: zero(),
                    },
                    ..Default::default()
                },
                children,
            ))?);
        }
        let padding = length(typeset.px(PADDING));
        let root = lay(tree.new_with_children(
            Style {
                display: Display::Flex,
                flex_direction: FlexDirection::Row,
                size: Size {
                    width: auto(),
                    height: length(height),
                },
                padding: Rect {
                    left: padding,
                    right: padding,
                    top: zero(),
                    bottom: zero(),
                },
                gap: Size {
                    width: length(typeset.px(WIDGET_GAP)),
                    height: zero(),
                },
                ..Default::default()
            },
            &section_nodes,
        ))?;
        lay(tree.compute_layout(root, Size::MAX_CONTENT))?;

        let room = area.right - area.left;
        let width = (lay(tree.layout(root))?.size.width.round() as i32).min(room);
        let left = area.left + (room - width) / 2;
        let pill = RECT {
            left,
            top: area.top,
            right: left + width,
            bottom: area.bottom,
        };
        if self.log_views && pill != self.pill {
            crate::log!("bar is {width} of {room} px wide");
        }
        self.pill = pill;

        let (outset, inset) = (
            typeset.px(REGION_OUTSET) as i32,
            typeset.px(REGION_INSET) as i32,
        );
        for (index, slot) in self.slots.iter_mut().enumerate() {
            let (node, content) = widget_nodes[index];
            let layout = *lay(tree.layout(node))?;
            let section = *lay(tree.layout(section_nodes[slot.section as usize]))?;
            let left = pill.left + (section.location.x + layout.location.x).round() as i32;
            let top = pill.top + (section.location.y + layout.location.y).round() as i32;
            let (w, h) = (
                layout.size.width.round() as i32,
                layout.size.height.round() as i32,
            );
            slot.canvas.visual.SetOffset(Vector3 {
                X: left as f32,
                Y: top as f32,
                Z: 0.0,
            })?;

            let Some(prepared) = &slot.prepared else {
                continue;
            };
            let (mut leaves, mut buttons) = (Vec::new(), Vec::new());
            place(
                &tree,
                content,
                prepared,
                (0.0, 0.0),
                &mut leaves,
                &mut buttons,
            )?;

            // A widget without buttons of its own is one big button.
            slot.regions = if slot.view.as_ref().is_some_and(Element::is_empty) {
                Vec::new()
            } else if buttons.is_empty() {
                vec![Region {
                    id: 0,
                    rect: RECT {
                        left: left - outset,
                        top: top + inset,
                        right: left + w + outset,
                        bottom: top + h - inset,
                    },
                }]
            } else {
                buttons
                    .iter()
                    .map(|(id, [x, y, bw, bh])| Region {
                        id: *id,
                        rect: RECT {
                            left: left + *x as i32,
                            top: top + *y as i32,
                            right: left + (*x + *bw) as i32,
                            bottom: top + (*y + *bh) as i32,
                        },
                    })
                    .collect()
            };

            if changed[index] || (w.max(1), h.max(1)) != slot.canvas.size {
                slot.canvas
                    .draw(w, h, |dc| unsafe { paint(dc, &leaves, scale) })?;
            }
        }
        // Whatever icons this pass found missing are fetched in one batch.
        self.icons.flush();
        Ok(())
    }
}
