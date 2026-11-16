use std::rc::Rc;

use super::{Click, Signal, Wake, Widget};
use crate::{
    bar::element::{Element, button, glyph, nothing},
    tray::panel::Panel,
};

const CHEVRON_UP: char = '\u{E70E}';
const CHEVRON_DOWN: char = '\u{E70D}';

// The ^ button that opens the panel of tray icons. Hidden while no app has
// an icon to show.
pub struct Overflow {
    panel: Rc<Panel>,
    count: usize,
    open: bool,
}

impl Overflow {
    pub fn new(panel: Rc<Panel>) -> Self {
        Self {
            panel,
            count: 0,
            open: false,
        }
    }
}

impl Widget for Overflow {
    fn update(&mut self) {
        self.panel.prune();
        self.panel.refresh();
        self.count = self.panel.count();
        self.open = self.panel.is_open();
    }

    fn view(&self) -> Element {
        if self.count == 0 {
            return nothing();
        }
        let code = if self.open { CHEVRON_DOWN } else { CHEVRON_UP };
        button(0, 28.0, 36.0, glyph(code, 14.0))
    }

    fn next_wake(&self) -> Option<Wake> {
        None
    }

    // Windows closing is when apps that crashed leave dead icons behind.
    fn listens(&self, signal: Signal) -> bool {
        matches!(signal, Signal::Tray | Signal::Windows)
    }

    fn on_click(&mut self, click: Click) {
        self.panel.toggle(click.anchor);
        self.open = self.panel.is_open();
    }
}
