use std::time::Duration;
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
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

use super::{Click, Signal, Wake, Widget};
use crate::bar::element::{Element, nothing, text, value};

// The shell's language hint does not reach us for every switch, so a check
// this cheap backs it up.
const CHECK: Duration = Duration::from_secs(1);
// The app switches keyboards a moment after it is asked to.
const AFTER_SWITCH: Duration = Duration::from_millis(150);
// From winnls.h.
const LOCALE_NAME_MAX_LENGTH: usize = 85;

// The keyboard language of the app in front, as ENG or MYA. Click to switch
// that app to the next keyboard. Hidden with only one keyboard installed.
pub struct Language {
    layouts: usize,
    layout: isize,
    name: String,
    switched: bool,
}

impl Language {
    pub fn new() -> Self {
        Self {
            layouts: 0,
            layout: 0,
            name: String::new(),
            switched: false,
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
        self.switched = false;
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
        Some(if self.switched {
            Wake::exactly_in(AFTER_SWITCH)
        } else {
            Wake::every(CHECK)
        })
    }

    fn listens(&self, signal: Signal) -> bool {
        matches!(signal, Signal::Windows | Signal::Language)
    }

    fn on_click(&mut self, click: Click) {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(click.front as _)),
                WM_INPUTLANGCHANGEREQUEST,
                WPARAM(0),
                LPARAM(HKL_NEXT as isize),
            );
        }
        self.switched = true;
    }
}
