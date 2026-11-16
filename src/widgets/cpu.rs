use std::{collections::VecDeque, time::Duration};
use windows::{
    Win32::{
        Foundation::FILETIME,
        System::Threading::GetSystemTimes,
        UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    },
    core::w,
};

use super::{Wake, Widget};
use crate::bar::element::{Element, label, row, spark, text, value};

const HISTORY: usize = 30;

// Whole-machine CPU load with a short history graph. Click to open Task Manager.
pub struct Cpu {
    previous: Option<(u64, u64)>,
    history: VecDeque<f32>,
}

impl Cpu {
    pub fn new() -> Self {
        Self {
            previous: None,
            history: VecDeque::with_capacity(HISTORY),
        }
    }
}

fn ticks(t: FILETIME) -> u64 {
    ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64
}

impl Widget for Cpu {
    fn update(&mut self) {
        let (mut idle, mut kernel, mut user) = Default::default();
        if unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.is_err() {
            return;
        }
        // Kernel time already includes idle time.
        let (idle, total) = (ticks(idle), ticks(kernel) + ticks(user));
        if let Some((prev_idle, prev_total)) = self.previous {
            let (d_idle, d_total) = (
                idle.saturating_sub(prev_idle),
                total.saturating_sub(prev_total),
            );
            if d_total > 0 {
                if self.history.len() == HISTORY {
                    self.history.pop_front();
                }
                self.history
                    .push_back((1.0 - d_idle as f32 / d_total as f32).clamp(0.0, 1.0));
            }
        }
        self.previous = Some((idle, total));
    }

    fn view(&self) -> Element {
        let percent = match self.history.back() {
            Some(load) => format!("{:.0}%", load * 100.0),
            None => String::new(),
        };
        row(
            10.0,
            [
                text([label("CPU  "), value(percent)]).reserve([label("CPU  "), value("100%")]),
                spark(self.history.iter().copied(), HISTORY),
            ],
        )
    }

    fn next_wake(&self) -> Option<Wake> {
        Some(Wake::every(Duration::from_secs(1)))
    }

    fn on_click(&mut self, _target: u32) {
        unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                w!("taskmgr.exe"),
                None,
                None,
                SW_SHOWNORMAL,
            );
        }
    }
}
