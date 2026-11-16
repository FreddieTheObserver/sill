use std::ffi::c_void;
use windows::{
    Win32::{Foundation::ERROR_SUCCESS, System::Registry::*},
    core::{HSTRING, PCWSTR, PWSTR, w},
};

use super::{Click, Signal, Wake, Widget, launch};
use crate::{
    bar::{
        Notifier,
        element::{Element, button, glyph, nothing, row},
    },
    regwatch::RegistryWatch,
};

const ICON: f32 = 16.0;
const CELL: (f32, f32) = (28.0, 32.0);
const CONSENT_STORE: &str =
    "Software\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore\\";

struct Kind {
    path: HSTRING,
    code: char,
    settings: PCWSTR,
    watch: Option<RegistryWatch>,
    in_use: bool,
}

// An icon for each of the mic, camera and location while any app is using
// it, like the taskbar's privacy indicators. Click one for its settings page.
//
// Windows keeps a record per app under ConsentStore: LastUsedTimeStop is 0
// while the app is using the device and a timestamp once it has stopped.
pub struct Privacy {
    kinds: Vec<Kind>,
}

impl Privacy {
    pub fn new(notifier: Notifier) -> Self {
        let kinds = [
            ("microphone", '\u{E720}', w!("ms-settings:privacy-microphone")),
            ("webcam", '\u{E714}', w!("ms-settings:privacy-webcam")),
            ("location", '\u{E81D}', w!("ms-settings:privacy-location")),
        ]
        .into_iter()
        .map(|(name, code, settings)| {
            let path = HSTRING::from(format!("{CONSENT_STORE}{name}"));
            Kind {
                watch: RegistryWatch::new(HKEY_CURRENT_USER, PCWSTR(path.as_ptr()), true, notifier),
                path,
                code,
                settings,
                in_use: false,
            }
        })
        .collect();
        Self { kinds }
    }
}

fn open(parent: HKEY, path: PCWSTR) -> Option<HKEY> {
    let mut key = HKEY::default();
    let opened = unsafe { RegOpenKeyExW(parent, path, None, KEY_READ, &mut key) };
    (opened == ERROR_SUCCESS).then_some(key)
}

fn timestamp(key: HKEY, app: PCWSTR, name: PCWSTR) -> Option<u64> {
    let mut data = 0u64;
    let mut size = size_of::<u64>() as u32;
    let read = unsafe {
        RegGetValueW(
            key,
            app,
            name,
            RRF_RT_QWORD,
            None,
            Some(&mut data as *mut u64 as *mut c_void),
            Some(&mut size),
        )
    };
    (read == ERROR_SUCCESS).then_some(data)
}

// Whether any app recorded directly under `key` is using the device now.
fn any_in_use(key: HKEY) -> bool {
    let mut name = [0u16; 512];
    for index in 0.. {
        let mut length = name.len() as u32;
        let listed = unsafe {
            RegEnumKeyExW(
                key,
                index,
                Some(PWSTR(name.as_mut_ptr())),
                &mut length,
                None,
                None,
                None,
                None,
            )
        };
        if listed != ERROR_SUCCESS {
            return false;
        }
        let app = PCWSTR(name.as_ptr());
        let start = timestamp(key, app, w!("LastUsedTimeStart"));
        let stop = timestamp(key, app, w!("LastUsedTimeStop"));
        if matches!((start, stop), (Some(start), Some(0)) if start != 0) {
            return true;
        }
    }
    false
}

// Store apps are recorded directly under the device's key, desktop apps one
// level down under NonPackaged.
fn in_use(path: &HSTRING) -> bool {
    let Some(key) = open(HKEY_CURRENT_USER, PCWSTR(path.as_ptr())) else {
        return false;
    };
    let mut found = any_in_use(key);
    if !found && let Some(desktop) = open(key, w!("NonPackaged")) {
        found = any_in_use(desktop);
        unsafe {
            let _ = RegCloseKey(desktop);
        }
    }
    unsafe {
        let _ = RegCloseKey(key);
    }
    found
}

impl Widget for Privacy {
    fn update(&mut self) {
        for kind in &mut self.kinds {
            // Armed before reading, so a change in between is not missed.
            if let Some(watch) = &kind.watch {
                watch.arm();
            }
            kind.in_use = in_use(&kind.path);
        }
    }

    fn view(&self) -> Element {
        if !self.kinds.iter().any(|kind| kind.in_use) {
            return nothing();
        }
        row(
            0.0,
            self.kinds
                .iter()
                .enumerate()
                .filter(|(_, kind)| kind.in_use)
                .map(|(index, kind)| button(index as u32, CELL.0, CELL.1, glyph(kind.code, ICON))),
        )
    }

    fn next_wake(&self) -> Option<Wake> {
        None
    }

    fn listens(&self, signal: Signal) -> bool {
        signal == Signal::Privacy
    }

    fn on_click(&mut self, click: Click) {
        if let Some(kind) = self.kinds.get(click.target as usize) {
            launch(kind.settings);
        }
    }
}
