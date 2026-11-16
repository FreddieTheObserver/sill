mod apps;
mod clock;
mod cpu;

use std::time::Duration;

use crate::bar::element::Element;

// A widget owns its data and says what to show. It never draws and never sets
// a timer: the bar calls `update` when `next_wake` says so, then compares
// `view` with what is on screen and repaints only if it changed.
pub trait Widget {
    // Refresh the widget's data from the system.
    fn update(&mut self);

    // What to show right now.
    fn view(&self) -> Element;

    // When `update` should run next, or None if the widget is purely
    // event-driven.
    fn next_wake(&self) -> Option<Wake>;

    // `target` is the id of the button that was clicked, or 0 for a widget
    // that declares no buttons of its own.
    fn on_click(&mut self, _target: u32) {}

    // Whether `update` should also run when this happens in the system.
    fn listens(&self, _signal: Signal) -> bool {
        false
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Signal {
    // A window was opened, closed or brought to the front.
    Windows,
}

pub struct Wake {
    pub after: Duration,
    // Precise wake-ups fire on time (a clock ticking over). The rest may be
    // nudged slightly so Windows can batch them with other timers.
    pub precise: bool,
}

impl Wake {
    pub fn every(interval: Duration) -> Self {
        Self {
            after: interval,
            precise: false,
        }
    }

    pub fn exactly_in(delay: Duration) -> Self {
        Self {
            after: delay,
            precise: true,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Section {
    Start,
    Center,
    End,
}

pub fn default_set() -> Vec<(Section, Box<dyn Widget>)> {
    vec![
        (Section::Start, Box::new(cpu::Cpu::new())),
        (Section::Center, Box::new(apps::Apps::new())),
        (Section::End, Box::new(clock::Clock::new())),
    ]
}
