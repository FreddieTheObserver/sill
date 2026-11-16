mod open_windows;
mod pinned;

use std::collections::HashMap;
use windows::core::HSTRING;

use super::{Click, MenuItem, Signal, Wake, Widget, launch};
use crate::bar::element::{Element, Tone, button, column, icon, pill, row};
use open_windows::Identity;
use pinned::Pinned;

const ICON: f32 = 24.0;
const CELL: (f32, f32) = (40.0, 36.0);
// Right-click menu items. Window N of the app is WINDOW_ITEMS + N.
const OPEN_ITEM: u32 = 1;
const CLOSE_ITEM: u32 = 2;
const WINDOW_ITEMS: u32 = 100;
const TITLE_LIMIT: usize = 60;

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

// Starts the app again, which opens a new window for most apps.
fn open_new(group: &Group) {
    if let Some(shortcut) = &group.shortcut {
        launch(&HSTRING::from(shortcut));
        return;
    }
    let identity = &group.identity;
    // Store apps cannot be started from their executable.
    let packaged = identity
        .path
        .as_deref()
        .is_some_and(|p| p.to_lowercase().contains(r"\windowsapps\"));
    let store_app = |app_id: &str| HSTRING::from(format!(r"shell:AppsFolder\{app_id}"));
    match (&identity.app_id, &identity.path) {
        (Some(app_id), _) if packaged => launch(&store_app(app_id)),
        (_, Some(path)) => launch(&HSTRING::from(path)),
        (Some(app_id), None) => launch(&store_app(app_id)),
        (None, None) => {}
    }
}

fn shorten(title: String) -> String {
    if title.chars().count() <= TITLE_LIMIT {
        return title;
    }
    let cut: String = title.chars().take(TITLE_LIMIT - 1).collect();
    format!("{}…", cut.trim_end())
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

    fn menu(&self, target: u32) -> Vec<MenuItem> {
        let Some(group) = self.groups.get(target as usize) else {
            return Vec::new();
        };
        let mut items = Vec::new();
        if group.windows.len() > 1 {
            let foreground = open_windows::foreground();
            for (index, &window) in group.windows.iter().enumerate() {
                items.push(MenuItem::Action {
                    id: WINDOW_ITEMS + index as u32,
                    text: shorten(open_windows::title(window)),
                    checked: window == foreground,
                });
            }
            items.push(MenuItem::Separator);
        }
        let can_open = group.shortcut.is_some()
            || group.identity.path.is_some()
            || group.identity.app_id.is_some();
        if can_open {
            items.push(MenuItem::Action {
                id: OPEN_ITEM,
                text: if group.windows.is_empty() {
                    "Open".into()
                } else {
                    "Open new window".into()
                },
                checked: false,
            });
        }
        match group.windows.len() {
            0 => {}
            1 => items.push(MenuItem::Action {
                id: CLOSE_ITEM,
                text: "Close window".into(),
                checked: false,
            }),
            _ => items.push(MenuItem::Action {
                id: CLOSE_ITEM,
                text: "Close all windows".into(),
                checked: false,
            }),
        }
        items
    }

    fn on_menu(&mut self, target: u32, item: u32) {
        let Some(group) = self.groups.get(target as usize) else {
            return;
        };
        match item {
            OPEN_ITEM => open_new(group),
            CLOSE_ITEM => group.windows.iter().for_each(|&w| open_windows::close(w)),
            n if n >= WINDOW_ITEMS => {
                if let Some(&window) = group.windows.get((n - WINDOW_ITEMS) as usize) {
                    open_windows::activate(window);
                }
            }
            _ => {}
        }
    }

    fn on_click(&mut self, click: Click) {
        let Some(group) = self.groups.get(click.target as usize) else {
            return;
        };
        let foreground = open_windows::foreground();
        match group.windows.as_slice() {
            [] => {
                if let Some(shortcut) = &group.shortcut {
                    launch(&HSTRING::from(shortcut));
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
