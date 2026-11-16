// The notification area ("system tray"). Apps send their icons to whichever
// window of class Shell_TrayWnd is found first; the host (host.rs) is such a
// window, placed in front of Explorer's. It keeps a copy of every icon and
// passes every message on to Explorer unchanged, so Explorer's own tray stays
// complete and takes over the moment the dock is gone.

mod front;
mod host;
mod image;
pub mod panel;

use std::sync::{Arc, Mutex, MutexGuard};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, RECT, WPARAM},
        UI::WindowsAndMessaging::*,
    },
    core::GUID,
};

pub use host::Host;

use crate::{bar::Notifier, icon_helper::Image, log};

// From shellapi.h.
const NIN_SELECT: u32 = WM_USER;

// Explorer's own volume, network and power icons. The dock shows those
// itself, so they would only be duplicates.
const SHOWN_BY_DOCK: [GUID; 3] = [
    GUID::from_u128(0x7820ae73_23e3_4229_82c1_e41cb67d5b9c),
    GUID::from_u128(0x7820ae74_23e3_4229_82c1_e41cb67d5b9c),
    GUID::from_u128(0x7820ae75_23e3_4229_82c1_e41cb67d5b9c),
];

// An icon is known by its GUID when the app gave one, otherwise by the
// app's window and the number the app chose for it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Key {
    pub hwnd: isize,
    pub uid: u32,
    pub guid: Option<GUID>,
}

impl Key {
    fn matches(&self, other: &Key) -> bool {
        match (self.guid, other.guid) {
            (Some(a), Some(b)) => a == b,
            _ => self.hwnd == other.hwnd && self.uid == other.uid,
        }
    }
}

#[derive(Clone)]
pub struct TrayIcon {
    pub key: Key,
    pid: u32,
    // The message the app wants for clicks, and the format it expects.
    callback: u32,
    version: u32,
    tip: String,
    // The app's name, for icons without a tooltip.
    name: String,
    hidden: bool,
    pub image: Option<Arc<Image>>,
    // Changes whenever `image` does.
    pub image_stamp: u64,
}

impl TrayIcon {
    fn shown(&self) -> bool {
        !self.hidden
            && self.image.is_some()
            && !self.key.guid.is_some_and(|g| SHOWN_BY_DOCK.contains(&g))
    }

    pub fn label(&self) -> String {
        let tip = self.tip.trim();
        if tip.is_empty() {
            self.name.clone()
        } else {
            tip.lines().map(str::trim).collect::<Vec<_>>().join(" · ")
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Event {
    Hover,
    LeftDown,
    LeftDouble,
    LeftUp,
    RightDown,
    RightUp,
}

#[derive(Default)]
struct Inner {
    icons: Vec<TrayIcon>,
    stamps: u64,
    // Screen rects, for apps that ask where their icon is so they can put a
    // pop-up next to it: each shown icon while the panel is open, and the
    // dock itself otherwise.
    cells: Vec<(Key, RECT)>,
    dock: RECT,
}

struct Shared {
    inner: Mutex<Inner>,
    // Raises Signal::Tray on the dock.
    changed: Notifier,
}

// The dock's handle on the icons. Cheap to clone; the host thread holds one.
#[derive(Clone)]
pub struct Tray {
    shared: Arc<Shared>,
}

impl Tray {
    pub fn new(changed: Notifier) -> Self {
        Self {
            shared: Arc::new(Shared {
                inner: Mutex::new(Inner::default()),
                changed,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.shared
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn notify(&self) {
        self.shared.changed.notify();
    }

    // The icons to show, in a stable order: by app, then as each app numbered
    // them. The order apps answer in changes from run to run.
    pub fn shown(&self) -> Vec<TrayIcon> {
        let mut icons: Vec<TrayIcon> = self
            .lock()
            .icons
            .iter()
            .filter(|i| i.shown())
            .cloned()
            .collect();
        icons.sort_by_cached_key(|i| (i.name.to_lowercase(), i.key.uid));
        icons
    }

    pub fn count(&self) -> usize {
        self.lock().icons.iter().filter(|i| i.shown()).count()
    }

    // An app that crashes never removes its icon; Explorer drops such icons
    // when the pointer passes over them, and so do we, whenever windows change.
    pub fn prune(&self) {
        let mut inner = self.lock();
        let before = inner.icons.len();
        inner
            .icons
            .retain(|i| unsafe { IsWindow(Some(HWND(i.key.hwnd as _))) }.as_bool());
        if inner.icons.len() != before {
            log!("tray: dropped {} icons of apps that are gone", before - inner.icons.len());
        }
    }

    pub fn set_cells(&self, cells: Vec<(Key, RECT)>) {
        self.lock().cells = cells;
    }

    pub fn set_dock(&self, rect: RECT) {
        self.lock().dock = rect;
    }

    // Tells the app its icon was clicked, the way Explorer does. `point` is
    // the pointer in screen pixels.
    pub fn send(&self, key: Key, event: Event, point: (i32, i32)) {
        let Some(icon) = self
            .lock()
            .icons
            .iter()
            .find(|i| i.key.matches(&key))
            .cloned()
        else {
            return;
        };
        if icon.callback == 0 {
            log!("tray: {} takes no clicks", icon.name);
            return;
        }
        let modern = icon.version >= 3;
        let messages: &[u32] = match event {
            Event::Hover => &[WM_MOUSEMOVE],
            Event::LeftDown => &[WM_LBUTTONDOWN],
            Event::LeftDouble => &[WM_LBUTTONDBLCLK],
            Event::LeftUp if modern => &[WM_LBUTTONUP, NIN_SELECT],
            Event::LeftUp => &[WM_LBUTTONUP],
            Event::RightDown => &[WM_RBUTTONDOWN],
            Event::RightUp if modern => &[WM_RBUTTONUP, WM_CONTEXTMENU],
            Event::RightUp => &[WM_RBUTTONUP],
        };
        unsafe {
            // We were clicked, so we may pass the right to come to the front
            // on to the app; without it, its menu would not close when you
            // click elsewhere.
            if event != Event::Hover {
                let _ = AllowSetForegroundWindow(icon.pid);
            }
            for &message in messages {
                // Version 4 apps get the pointer and the icon number; older
                // ones get the icon number and the mouse message alone.
                let (wparam, lparam) = if icon.version >= 4 {
                    (
                        (point.0 as u16 as usize) | ((point.1 as u16 as usize) << 16),
                        (message & 0xFFFF) as isize | (((icon.key.uid & 0xFFFF) as isize) << 16),
                    )
                } else {
                    (icon.key.uid as usize, message as isize)
                };
                let _ = PostMessageW(
                    Some(HWND(icon.key.hwnd as _)),
                    icon.callback,
                    WPARAM(wparam),
                    LPARAM(lparam),
                );
            }
        }
    }
}
