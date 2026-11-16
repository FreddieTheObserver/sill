use std::time::Duration;
use windows::{
    Win32::{Foundation::SYSTEMTIME, Globalization::*, System::SystemInformation::GetLocalTime},
    core::{PCWSTR, w},
};

use super::{Click, Wake, Widget};
use crate::bar::element::{Element, label, text, value};

// Date and time in the user's own regional format. Click to show seconds.
pub struct Clock {
    date: String,
    time: String,
    seconds: bool,
}

impl Clock {
    pub fn new() -> Self {
        Self {
            date: String::new(),
            time: String::new(),
            seconds: false,
        }
    }
}

fn format_date(now: &SYSTEMTIME) -> String {
    let mut buffer = [0u16; 64];
    let written = unsafe {
        GetDateFormatEx(
            PCWSTR::null(),
            ENUM_DATE_FORMATS_FLAGS(0),
            Some(now),
            w!("ddd d MMM"),
            Some(&mut buffer),
            None,
        )
    };
    String::from_utf16_lossy(&buffer[..(written.max(1) - 1) as usize])
}

fn format_time(now: &SYSTEMTIME, seconds: bool) -> String {
    let mut buffer = [0u16; 64];
    let flags = if seconds {
        TIME_FORMAT_FLAGS(0)
    } else {
        TIME_NOSECONDS
    };
    let written = unsafe {
        GetTimeFormatEx(
            PCWSTR::null(),
            flags,
            Some(now),
            PCWSTR::null(),
            Some(&mut buffer),
        )
    };
    String::from_utf16_lossy(&buffer[..(written.max(1) - 1) as usize])
}

impl Widget for Clock {
    fn update(&mut self) {
        let now = unsafe { GetLocalTime() };
        self.date = format_date(&now);
        self.time = format_time(&now, self.seconds);
    }

    fn view(&self) -> Element {
        text([label(format!("{}   ", self.date)), value(self.time.clone())])
    }

    // Wakes just after the next second or minute begins, never in between.
    fn next_wake(&self) -> Option<Wake> {
        let now = unsafe { GetLocalTime() };
        let into_second = now.wMilliseconds.min(999) as u64;
        let remaining = if self.seconds {
            1000 - into_second
        } else {
            (60 - now.wSecond.min(59) as u64) * 1000 - into_second
        };
        Some(Wake::exactly_in(Duration::from_millis(remaining + 20)))
    }

    fn on_click(&mut self, _click: Click) {
        self.seconds = !self.seconds;
        self.update();
    }
}
