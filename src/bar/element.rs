// What a widget shows, described as plain data. Widgets never draw: the bar
// measures, arranges and paints these, so every widget shares the same fonts,
// colours and spacing, and an unchanged view costs nothing to "redraw".
// All sizes are device-independent pixels.

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Role {
    // Small and dimmed: names, units, secondary text.
    Label,
    // Bright and semi-bold: the thing you look at.
    Value,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Span {
    pub text: String,
    pub role: Role,
}

pub fn label(text: impl Into<String>) -> Span {
    Span {
        text: text.into(),
        role: Role::Label,
    }
}

pub fn value(text: impl Into<String>) -> Span {
    Span {
        text: text.into(),
        role: Role::Value,
    }
}

// Where an app's icon comes from. The app ID is tried first because it also
// covers Store apps, which have no executable icon worth showing.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct IconSource {
    pub app_id: Option<String>,
    pub path: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tone {
    Bright,
    Dim,
    // Takes up its space but draws nothing, so layouts do not jump.
    Hidden,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Element {
    // Spans share one baseline. `widest` is the widest content this text will
    // ever hold; room is reserved for it so neighbours do not shift. Text
    // longer than `limit` is cut short with an ellipsis.
    Text {
        spans: Vec<Span>,
        widest: Vec<Span>,
        limit: Option<f32>,
    },
    // One icon from the system icon font, centred in a `size` square. `under`
    // is drawn first, faintly, so a level can show against its full outline.
    Glyph {
        code: char,
        under: Option<char>,
        size: f32,
        tone: Tone,
    },
    // A line graph of values in 0.0..=1.0, newest on the right.
    Spark {
        values: Vec<f32>,
        capacity: usize,
    },
    Row {
        gap: f32,
        children: Vec<Element>,
    },
    Column {
        gap: f32,
        children: Vec<Element>,
    },
    Icon {
        source: IconSource,
        size: f32,
    },
    Pill {
        width: f32,
        height: f32,
        tone: Tone,
    },
    // A fixed-size cell that centres its child and can be hovered and
    // clicked on its own. `id` comes back in `Widget::on_click`.
    Button {
        id: u32,
        width: f32,
        height: f32,
        child: Box<Element>,
    },
}

pub fn text(spans: impl IntoIterator<Item = Span>) -> Element {
    Element::Text {
        spans: spans.into_iter().collect(),
        widest: Vec::new(),
        limit: None,
    }
}

pub fn glyph(code: char, size: f32) -> Element {
    Element::Glyph {
        code,
        under: None,
        size,
        tone: Tone::Bright,
    }
}

// A widget with nothing to show takes no space and no gap on the bar.
pub fn nothing() -> Element {
    Element::Row {
        gap: 0.0,
        children: Vec::new(),
    }
}

pub fn spark(values: impl IntoIterator<Item = f32>, capacity: usize) -> Element {
    Element::Spark {
        values: values.into_iter().collect(),
        capacity,
    }
}

pub fn row(gap: f32, children: impl IntoIterator<Item = Element>) -> Element {
    Element::Row {
        gap,
        children: children.into_iter().collect(),
    }
}

pub fn column(gap: f32, children: impl IntoIterator<Item = Element>) -> Element {
    Element::Column {
        gap,
        children: children.into_iter().collect(),
    }
}

pub fn icon(source: IconSource, size: f32) -> Element {
    Element::Icon { source, size }
}

pub fn pill(width: f32, height: f32, tone: Tone) -> Element {
    Element::Pill {
        width,
        height,
        tone,
    }
}

pub fn button(id: u32, width: f32, height: f32, child: Element) -> Element {
    Element::Button {
        id,
        width,
        height,
        child: Box::new(child),
    }
}

impl Element {
    pub fn reserve(mut self, content: impl IntoIterator<Item = Span>) -> Self {
        if let Element::Text { widest, .. } = &mut self {
            *widest = content.into_iter().collect();
        }
        self
    }

    pub fn limit(mut self, width: f32) -> Self {
        if let Element::Text { limit, .. } = &mut self {
            *limit = Some(width);
        }
        self
    }

    pub fn under(mut self, code: char) -> Self {
        if let Element::Glyph { under, .. } = &mut self {
            *under = Some(code);
        }
        self
    }

    pub fn tone(mut self, new: Tone) -> Self {
        if let Element::Glyph { tone, .. } = &mut self {
            *tone = new;
        }
        self
    }

    pub fn is_empty(&self) -> bool {
        match self {
            Element::Row { children, .. } | Element::Column { children, .. } => {
                children.is_empty()
            }
            _ => false,
        }
    }

    pub fn has_icons(&self) -> bool {
        match self {
            Element::Icon { .. } => true,
            Element::Row { children, .. } | Element::Column { children, .. } => {
                children.iter().any(Element::has_icons)
            }
            Element::Button { child, .. } => child.has_icons(),
            _ => false,
        }
    }
}
