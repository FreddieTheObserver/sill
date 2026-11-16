mod open_windows;
mod pinned;

use std::collections::HashMap;
use windows::{
    Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    core::{HSTRING, w},
};

use super::{Signal, Wake, Widget};
use crate::bar::element::{Element, Tone, button, column, icon, pill, row};
use open_windows::Identity;
use pinned::Pinned;

const ICON: f32 = 24.0;
const CELL: (f32, f32) = (40.0, 36.0);

// One icon on the bar: an app, with every window it has open.
struct Group {
    identity: Identity,
    shortcut: Option<String>,
    // Front to back.
    windows: Vec<isize>,
    active: bool,
}

// Pinned apps followed by whatever else is running. Click to launch, switch
// to, cycle through or minimise an app, the way the taskbar does.
pub struct Apps {
    pinned: Vec<Pinned>,
    groups: Vec<Group>,
    // Running apps that are not pinned, in the order they first appeared, so
    // icons do not reshuffle every time the window order changes.
    arrivals: Vec<Identity>,
    known: HashMap<isize, (u32, Identity)>,
}

impl Apps {
    pub fn new() -> Self {
        Self {
            pinned: pinned::load(),
            groups: Vec::new(),
            arrivals: Vec::new(),
            known: HashMap::new(),
        }
    }
}

impl Widget for Apps {
    fn update(&mut self) {
        let open = open_windows::list(&mut self.known);
        let foreground = open_windows::foreground();

        self.arrivals
            .retain(|a| open.iter().any(|(_, identity)| identity.same_app(a)));
        for (_, identity) in &open {
            let pinned = self.pinned.iter().any(|p| p.identity.same_app(identity));
            if !pinned && !self.arrivals.iter().any(|a| a.same_app(identity)) {
                self.arrivals.push(identity.clone());
            }
        }

        let pinned = self.pinned.iter().map(|p| (&p.identity, Some(&p.shortcut)));
        let running = self.arrivals.iter().map(|identity| (identity, None));
        self.groups = pinned
            .chain(running)
            .map(|(identity, shortcut)| {
                let windows: Vec<isize> = open
                    .iter()
                    .filter(|(_, other)| identity.same_app(other))
                    .map(|(hwnd, _)| *hwnd)
                    .collect();
                Group {
                    identity: identity.clone(),
                    shortcut: shortcut.cloned(),
                    active: windows.contains(&foreground),
                    windows,
                }
            })
            .collect();
    }

    fn view(&self) -> Element {
        row(
            2.0,
            self.groups.iter().enumerate().map(|(index, group)| {
                let mark = if group.active {
                    pill(16.0, 3.0, Tone::Bright)
                } else if group.windows.is_empty() {
                    pill(6.0, 3.0, Tone::Hidden)
                } else {
                    pill(6.0, 3.0, Tone::Dim)
                };
                button(
                    index as u32,
                    CELL.0,
                    CELL.1,
                    column(3.0, [icon(group.identity.icon(), ICON), mark]),
                )
            }),
        )
    }

    fn next_wake(&self) -> Option<Wake> {
        None
    }

    fn listens(&self, signal: Signal) -> bool {
        signal == Signal::Windows
    }

    fn on_click(&mut self, target: u32) {
        let Some(group) = self.groups.get(target as usize) else {
            return;
        };
        let foreground = open_windows::foreground();
        match group.windows.as_slice() {
            [] => {
                if let Some(shortcut) = &group.shortcut {
                    unsafe {
                        ShellExecuteW(
                            None,
                            w!("open"),
                            &HSTRING::from(shortcut),
                            None,
                            None,
                            SW_SHOWNORMAL,
                        );
                    }
                }
            }
            [only] if *only == foreground => open_windows::minimize(*only),
            // Clicking the app already in front steps to its rearmost
            // window, so repeated clicks cycle through all of them.
            windows if windows.contains(&foreground) => {
                open_windows::activate(windows[windows.len() - 1])
            }
            windows => open_windows::activate(windows[0]),
        }
    }
}
