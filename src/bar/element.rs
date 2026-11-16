// What a widget shows, described as plain data. Widgets never draw: the bar
// measures, arranges and paints these, so every widget shares the same fonts,
// colours and spacing, and an unchanged view costs nothing to "redraw".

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

#[derive(Clone, PartialEq, Debug)]
pub enum Element {
    // Spans share one baseline. `widest` is the widest content this text will
    // ever hold; room is reserved for it so neighbours do not shift.
    Text { spans: Vec<Span>, widest: Vec<Span> },
    // A line graph of values in 0.0..=1.0, newest on the right.
    Spark { values: Vec<f32>, capacity: usize },
    // Children side by side, `gap` device-independent pixels apart.
    Row { gap: f32, children: Vec<Element> },
}

pub fn text(spans: impl IntoIterator<Item = Span>) -> Element {
    Element::Text {
        spans: spans.into_iter().collect(),
        widest: Vec::new(),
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

impl Element {
    pub fn reserve(mut self, content: impl IntoIterator<Item = Span>) -> Self {
        if let Element::Text { widest, .. } = &mut self {
            *widest = content.into_iter().collect();
        }
        self
    }
}
