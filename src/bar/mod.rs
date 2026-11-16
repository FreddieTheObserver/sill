mod canvas;
pub mod element;

use taffy::prelude::*;
use windows::{
    UI::Composition::ContainerVisual,
    Win32::{
        Foundation::{E_FAIL, RECT},
        Graphics::{
            Direct2D::{Common::D2D1_COLOR_F, *},
            DirectWrite::*,
        },
    },
    core::{Error, Result, w},
};
use windows_numerics::{Vector2, Vector3};

use crate::{
    gfx::Devices,
    widgets::{Section, Wake, Widget},
};
use canvas::Canvas;
use element::{Element, Role, Span};

// Layout, in device-independent pixels.
const PADDING: f32 = 18.0;
const WIDGET_GAP: f32 = 26.0;
const VALUE_SIZE: f32 = 13.5;
const LABEL_SIZE: f32 = 12.0;
const SPARK_SIZE: (f32, f32) = (46.0, 16.0);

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

fn lay<T>(result: std::result::Result<T, taffy::TaffyError>) -> Result<T> {
    result.map_err(|e| Error::new(E_FAIL, format!("layout: {e}")))
}

// An element with its text already shaped and every leaf already measured, in
// physical pixels. Built once per view change and reused for layout and paint.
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
    Row {
        gap: f32,
        children: Vec<Prepared>,
    },
}

struct Typeset {
    dwrite: IDWriteFactory,
    format: IDWriteTextFormat,
    tabular: IDWriteTypography,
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
            Ok(Self {
                dwrite: dev.dwrite.clone(),
                format,
                tabular,
                scale,
            })
        }
    }

    fn shape(
        &self,
        spans: &[Span],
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
        unsafe {
            let layout = self
                .dwrite
                .CreateTextLayout(&text, &self.format, 8192.0, 8192.0)?;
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
                metrics.widthIncludingTrailingWhitespace.ceil(),
                metrics.height.ceil(),
            );
            Ok((layout, labels, size))
        }
    }

    fn prepare(&self, element: &Element) -> Result<Prepared> {
        Ok(match element {
            Element::Text { spans, widest } => {
                let (layout, labels, mut size) = self.shape(spans)?;
                if !widest.is_empty() {
                    size.0 = size.0.max(self.shape(widest)?.2.0);
                }
                Prepared::Text {
                    layout,
                    labels,
                    size,
                }
            }
            Element::Spark { values, capacity } => Prepared::Spark {
                values: values.clone(),
                capacity: (*capacity).max(2),
                size: (
                    (SPARK_SIZE.0 * self.scale).round(),
                    (SPARK_SIZE.1 * self.scale).round(),
                ),
            },
            Element::Row { gap, children } => Prepared::Row {
                gap: (gap * self.scale).round(),
                children: children
                    .iter()
                    .map(|c| self.prepare(c))
                    .collect::<Result<_>>()?,
            },
        })
    }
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
        Prepared::Text { size, .. } | Prepared::Spark { size, .. } => {
            lay(tree.new_leaf(fixed(*size)))
        }
        Prepared::Row { gap, children } => {
            let nodes = children
                .iter()
                .map(|c| build(tree, c))
                .collect::<Result<Vec<_>>>()?;
            lay(tree.new_with_children(
                Style {
                    display: Display::Flex,
                    flex_direction: FlexDirection::Row,
                    align_items: AlignItems::CENTER,
                    flex_shrink: 0.0,
                    gap: Size {
                        width: length(*gap),
                        height: zero(),
                    },
                    ..Default::default()
                },
                &nodes,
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

fn place<'a>(
    tree: &TaffyTree<()>,
    node: NodeId,
    prepared: &'a Prepared,
    origin: (f32, f32),
    out: &mut Vec<Placed<'a>>,
) -> Result<()> {
    let layout = lay(tree.layout(node))?;
    let (x, y) = (origin.0 + layout.location.x, origin.1 + layout.location.y);
    match prepared {
        Prepared::Row { children, .. } => {
            let nodes = lay(tree.children(node))?;
            for (child_node, child) in nodes.into_iter().zip(children) {
                place(tree, child_node, child, (x, y), out)?;
            }
        }
        leaf => out.push(Placed {
            x,
            y,
            width: layout.size.width,
            height: layout.size.height,
            leaf,
        }),
    }
    Ok(())
}

unsafe fn paint(dc: &ID2D1DeviceContext, placed: &[Placed], scale: f32) -> Result<()> {
    unsafe {
        let bright = dc.CreateSolidColorBrush(&BRIGHT, None)?;
        let dim = dc.CreateSolidColorBrush(&DIM, None)?;
        for item in placed {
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
                Prepared::Row { .. } => {}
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
    rect: RECT,
}

// Hosts the widgets: asks each for its view, lays them all out in three
// sections (start, centre, end) and repaints only the ones that changed.
pub struct Bar {
    container: ContainerVisual,
    slots: Vec<Slot>,
    typeset: Option<Typeset>,
    area: RECT,
}

impl Bar {
    pub fn new(dev: &Devices, widgets: Vec<(Section, Box<dyn Widget>)>) -> Result<Self> {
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
                rect: RECT::default(),
            });
        }
        Ok(Self {
            container,
            slots,
            typeset: None,
            area: RECT::default(),
        })
    }

    pub fn visual(&self) -> &ContainerVisual {
        &self.container
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn rect(&self, index: usize) -> RECT {
        self.slots[index].rect
    }

    pub fn next_wake(&self, index: usize) -> Option<Wake> {
        self.slots.get(index)?.widget.next_wake()
    }

    // `area` is the bar's rectangle in window pixels. Everything is re-shaped
    // because a new scale changes every font size.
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

    pub fn click(&mut self, index: usize) -> Result<bool> {
        let Some(slot) = self.slots.get_mut(index) else {
            return Ok(false);
        };
        slot.widget.on_click();
        self.resync(index)
    }

    pub fn refresh_all(&mut self) -> Result<()> {
        let mut changed = vec![false; self.slots.len()];
        for (index, flag) in changed.iter_mut().enumerate() {
            self.slots[index].widget.update();
            *flag = self.sync(index, false)?;
        }
        if changed.contains(&true) {
            self.arrange(&changed)?;
        }
        Ok(())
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

    // Asks the widget for its view and re-shapes it only if it differs from
    // what is already on screen.
    fn sync(&mut self, index: usize, force: bool) -> Result<bool> {
        let Some(typeset) = &self.typeset else {
            return Ok(false);
        };
        let slot = &mut self.slots[index];
        let view = slot.widget.view();
        if !force && slot.view.as_ref() == Some(&view) {
            return Ok(false);
        }
        slot.prepared = Some(typeset.prepare(&view)?);
        slot.view = Some(view);
        Ok(true)
    }

    fn arrange(&mut self, changed: &[bool]) -> Result<()> {
        let Some(typeset) = &self.typeset else {
            return Ok(());
        };
        let scale = typeset.scale;
        let area = self.area;
        let (width, height) = (
            (area.right - area.left) as f32,
            (area.bottom - area.top) as f32,
        );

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
            let node = lay(tree.new_with_children(
                Style {
                    display: Display::Flex,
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

        // Start and end take equal shares of the free space, which keeps the
        // centre section truly centred whatever sits on either side.
        let mut section_nodes = Vec::with_capacity(3);
        for (index, children) in sections.iter().enumerate() {
            let side = index != Section::Center as usize;
            section_nodes.push(lay(tree.new_with_children(
                Style {
                    display: Display::Flex,
                    flex_direction: FlexDirection::Row,
                    align_items: AlignItems::CENTER,
                    justify_content: if index == Section::End as usize {
                        JustifyContent::FLEX_END
                    } else {
                        JustifyContent::FLEX_START
                    },
                    flex_grow: if side { 1.0 } else { 0.0 },
                    flex_shrink: 0.0,
                    flex_basis: if side { length(0.0) } else { auto() },
                    size: Size {
                        width: auto(),
                        height: percent(1.0),
                    },
                    gap: Size {
                        width: length((WIDGET_GAP * scale).round()),
                        height: zero(),
                    },
                    ..Default::default()
                },
                children,
            ))?);
        }
        let padding = length((PADDING * scale).round());
        let root = lay(tree.new_with_children(
            Style {
                display: Display::Flex,
                flex_direction: FlexDirection::Row,
                size: Size {
                    width: length(width),
                    height: length(height),
                },
                padding: Rect {
                    left: padding,
                    right: padding,
                    top: zero(),
                    bottom: zero(),
                },
                ..Default::default()
            },
            &section_nodes,
        ))?;
        lay(tree.compute_layout(root, Size::MAX_CONTENT))?;

        for (index, slot) in self.slots.iter_mut().enumerate() {
            let (node, content) = widget_nodes[index];
            let layout = *lay(tree.layout(node))?;
            let section = *lay(tree.layout(section_nodes[slot.section as usize]))?;
            let left = area.left + (section.location.x + layout.location.x).round() as i32;
            let top = area.top + (section.location.y + layout.location.y).round() as i32;
            let (w, h) = (
                layout.size.width.round() as i32,
                layout.size.height.round() as i32,
            );
            slot.rect = RECT {
                left,
                top,
                right: left + w,
                bottom: top + h,
            };
            slot.canvas.visual.SetOffset(Vector3 {
                X: left as f32,
                Y: top as f32,
                Z: 0.0,
            })?;

            if changed[index] || (w.max(1), h.max(1)) != slot.canvas.size {
                let Some(prepared) = &slot.prepared else {
                    continue;
                };
                let mut placed = Vec::new();
                place(&tree, content, prepared, (0.0, 0.0), &mut placed)?;
                slot.canvas
                    .draw(w, h, |dc| unsafe { paint(dc, &placed, scale) })?;
            }
        }
        Ok(())
    }
}
