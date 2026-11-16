use std::time::Duration;
use windows::{
    Win32::{
        Foundation::{LPARAM, WPARAM},
        Globalization::{GetLocaleInfoEx, LCIDToLocaleName, LOCALE_SISO639LANGNAME2},
        UI::{
            Input::KeyboardAndMouse::{GetKeyboardLayout, GetKeyboardLayoutList},
            WindowsAndMessaging::{
                GetForegroundWindow, GetWindowThreadProcessId, HKL_NEXT, PostMessageW,
                WM_INPUTLANGCHANGEREQUEST,
            },
        },
    },
    core::PCWSTR,
};

use super::{Signal, Wake, Widget};
use crate::bar::element::{Element, nothing, text, value};

// The shell's language hint does not reach us for every switch, so a check
// this cheap backs it up.
const CHECK: Duration = Duration::from_secs(1);
// From winnls.h.
const LOCALE_NAME_MAX_LENGTH: usize = 85;

// The keyboard language of the app in front, as ENG or MYA. Click to switch
// that app to the next keyboard. Hidden with only one keyboard installed.
pub struct Language {
    layouts: usize,
    layout: isize,
    name: String,
}

impl Language {
    pub fn new() -> Self {
        Self {
            layouts: 0,
            layout: 0,
            name: String::new(),
        }
    }
}

// The ISO 639-2 code for a keyboard layout's language, such as "ENG".
fn language_code(layout: isize) -> String {
    let language = (layout as usize & 0xFFFF) as u32;
    let mut locale = [0u16; LOCALE_NAME_MAX_LENGTH];
    let mut code = [0u16; 9];
    unsafe {
        if LCIDToLocaleName(language, Some(&mut locale), 0) <= 0 {
            return String::new();
        }
        let written = GetLocaleInfoEx(
            PCWSTR(locale.as_ptr()),
            LOCALE_SISO639LANGNAME2,
            Some(&mut code),
        );
        if written <= 1 {
            return String::new();
        }
        String::from_utf16_lossy(&code[..written as usize - 1]).to_uppercase()
    }
}

impl Widget for Language {
    fn update(&mut self) {
        unsafe {
            self.layouts = GetKeyboardLayoutList(None).max(0) as usize;
            let thread = GetWindowThreadProcessId(GetForegroundWindow(), None);
            let layout = GetKeyboardLayout(thread).0 as isize;
            if layout != self.layout {
                self.layout = layout;
                self.name = language_code(layout);
            }
        }
    }

    fn view(&self) -> Element {
        if self.layouts < 2 || self.name.is_empty() {
            return nothing();
        }
        text([value(self.name.clone())]).reserve([value("MMM")])
    }

    fn next_wake(&self) -> Option<Wake> {
        Some(Wake::every(CHECK))
    }

    fn listens(&self, signal: Signal) -> bool {
        matches!(signal, Signal::Windows | Signal::Language)
    }

    // The dock never takes focus, so the app in front is still the one the
    // user was typing in.
    fn on_click(&mut self, _target: u32) {
        unsafe {
            let _ = PostMessageW(
                Some(GetForegroundWindow()),
                WM_INPUTLANGCHANGEREQUEST,
                WPARAM(0),
                LPARAM(HKL_NEXT as isize),
            );
        }
    }
}
