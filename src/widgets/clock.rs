use std::time::Duration;
use windows::{
    Win32::{Foundation::SYSTEMTIME, Globalization::*, System::SystemInformation::GetLocalTime},
    core::{PCWSTR, w},
};

use super::{Click, Wake, Widget};
use crate::bar::element::{Element, label, text, value};

// The time in the user's own regional format. Click to show the date too.
pub struct Clock {
    date: String,
    time: String,
    // The widest time this locale writes, so the dock keeps its width when
    // 9:59 turns into 10:00.
    widest: String,
    show_date: bool,
}

impl Clock {
    pub fn new() -> Self {
        let late = SYSTEMTIME {
            wYear: 2000,
            wMonth: 1,
            wDay: 1,
            wHour: 23,
            wMinute: 59,
            ..Default::default()
        };
        Self {
            date: String::new(),
            time: String::new(),
            widest: format_time(&late),
            show_date: false,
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

fn format_time(now: &SYSTEMTIME) -> String {
    let mut buffer = [0u16; 64];
    let written = unsafe {
        GetTimeFormatEx(
            PCWSTR::null(),
            TIME_NOSECONDS,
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
        self.time = format_time(&now);
    }

    fn view(&self) -> Element {
        let time = value(self.time.clone());
        let widest = value(self.widest.clone());
        if self.show_date {
            let date = label(format!("{}   ", self.date));
            text([date.clone(), time]).reserve([date, widest])
        } else {
            text([time]).reserve([widest])
        }
    }

    // Wakes just after the next minute begins, never in between.
    fn next_wake(&self) -> Option<Wake> {
        let now = unsafe { GetLocalTime() };
        let remaining =
            (60 - now.wSecond.min(59) as u64) * 1000 - now.wMilliseconds.min(999) as u64;
        Some(Wake::exactly_in(Duration::from_millis(remaining + 20)))
    }

    fn on_click(&mut self, _click: Click) {
        self.show_date = !self.show_date;
    }
}
