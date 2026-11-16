mod apps;
mod audio;
mod battery;
mod clock;
mod cpu;
mod language;
mod media;
mod mic;
mod network;
mod volume;

use std::time::Duration;
use windows::{
    Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    core::{PCWSTR, Param, w},
};

use crate::bar::{Notifier, element::Element};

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

    fn on_click(&mut self, _click: Click) {}

    // What a right-click on `target` offers. Nothing leaves the click to the
    // dock's own menu.
    fn menu(&self, _target: u32) -> Vec<MenuItem> {
        Vec::new()
    }

    fn on_menu(&mut self, _target: u32, _item: u32) {}

    // Positive `notches` is up or to the right. Touchpads send fractions.
    fn on_scroll(&mut self, _target: u32, _notches: f32) {}

    // Whether `update` should also run when this happens in the system.
    fn listens(&self, _signal: Signal) -> bool {
        false
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Click {
    // The id of the button that was clicked, or 0 for a widget that declares
    // no buttons of its own.
    pub target: u32,
    // The window that was in front when the mouse button went down. The dock
    // never takes the focus, so this is the app or panel the user had open.
    pub front: isize,
}

#[derive(Clone, PartialEq, Debug)]
pub enum MenuItem {
    Action { id: u32, text: String, checked: bool },
    Separator,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Signal {
    // A window was opened, closed or brought to the front.
    Windows,
    // The keyboard language may have changed.
    Language,
    Power,
    Network,
    Audio,
    Media,
    // An app started or stopped recording from a microphone.
    Mic,
}

impl Signal {
    pub const ALL: [Signal; 7] = [
        Signal::Windows,
        Signal::Language,
        Signal::Power,
        Signal::Network,
        Signal::Audio,
        Signal::Media,
        Signal::Mic,
    ];

    // How a widget's own callbacks, running on other threads, raise this
    // signal: `base` is the window's signal message.
    fn notifier(self, base: Notifier) -> Notifier {
        Notifier {
            param: self as usize,
            ..base
        }
    }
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

// Opens a program, file or URI the way Explorer would.
fn launch(target: impl Param<PCWSTR>) {
    unsafe {
        ShellExecuteW(None, w!("open"), target, None, None, SW_SHOWNORMAL);
    }
}

pub fn default_set(signals: Notifier) -> Vec<(Section, Box<dyn Widget>)> {
    vec![
        (Section::Start, Box::new(cpu::Cpu::new())),
        (
            Section::Start,
            Box::new(media::Media::new(Signal::Media.notifier(signals))),
        ),
        (Section::Center, Box::new(apps::Apps::new())),
        (
            Section::End,
            Box::new(mic::Mic::new(Signal::Mic.notifier(signals))),
        ),
        (Section::End, Box::new(language::Language::new())),
        (
            Section::End,
            Box::new(network::Network::new(Signal::Network.notifier(signals))),
        ),
        (
            Section::End,
            Box::new(volume::Volume::new(Signal::Audio.notifier(signals))),
        ),
        (
            Section::End,
            Box::new(battery::Battery::new(Signal::Power.notifier(signals))),
        ),
        (Section::End, Box::new(clock::Clock::new())),
    ]
}
