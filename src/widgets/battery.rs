use std::ffi::c_void;
use windows::{
    Win32::{
        Foundation::HANDLE,
        System::{
            Power::*,
            SystemServices::{GUID_ACDC_POWER_SOURCE, GUID_BATTERY_PERCENTAGE_REMAINING},
        },
        UI::WindowsAndMessaging::DEVICE_NOTIFY_CALLBACK,
    },
    core::w,
};

use super::{Click, Signal, Wake, Widget, launch};
use crate::bar::{
    Notifier,
    element::{Element, glyph, nothing, row, text, value},
};

const ICON: f32 = 16.0;
// Segoe Fluent Icons, one per ten percent.
const LEVELS: [char; 11] = [
    '\u{E850}', '\u{E851}', '\u{E852}', '\u{E853}', '\u{E854}', '\u{E855}', '\u{E856}',
    '\u{E857}', '\u{E858}', '\u{E859}', '\u{E83F}',
];
const CHARGING: [char; 11] = [
    '\u{E85A}', '\u{E85B}', '\u{E85C}', '\u{E85D}', '\u{E85E}', '\u{E85F}', '\u{E860}',
    '\u{E861}', '\u{E862}', '\u{E83E}', '\u{EA93}',
];
// From winbase.h: SYSTEM_POWER_STATUS.BatteryFlag when there is no battery.
const NO_BATTERY: u8 = 128;
const UNKNOWN: u8 = 255;

#[derive(Clone, Copy, PartialEq)]
struct Status {
    percent: u8,
    plugged_in: bool,
}

// Charge level, with the plug shown while on mains power. Hidden on a machine
// without a battery. Click to open Power & battery settings.
pub struct Battery {
    status: Option<Status>,
    watch: Option<PowerWatch>,
}

impl Battery {
    pub fn new(notifier: Notifier) -> Self {
        let status = read();
        Self {
            // A desktop never grows a battery, so it never needs watching.
            watch: status.map(|_| PowerWatch::new(notifier)),
            status,
        }
    }
}

fn read() -> Option<Status> {
    let mut power = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut power) }.ok()?;
    if power.BatteryFlag & NO_BATTERY != 0 || power.BatteryLifePercent == UNKNOWN {
        return None;
    }
    Some(Status {
        percent: power.BatteryLifePercent.min(100),
        plugged_in: power.ACLineStatus == 1,
    })
}

impl Widget for Battery {
    fn update(&mut self) {
        if self.watch.is_some() {
            self.status = read();
        }
    }

    fn view(&self) -> Element {
        let Some(status) = self.status else {
            return nothing();
        };
        let level = ((status.percent as usize + 5) / 10).min(10);
        let icon = if status.plugged_in {
            CHARGING[level]
        } else {
            LEVELS[level]
        };
        row(
            5.0,
            [
                glyph(icon, ICON),
                text([value(format!("{}%", status.percent))]).reserve([value("100%")]),
            ],
        )
    }

    fn next_wake(&self) -> Option<Wake> {
        None
    }

    fn listens(&self, signal: Signal) -> bool {
        signal == Signal::Power
    }

    fn on_click(&mut self, _click: Click) {
        launch(w!("ms-settings:batterysaver"));
    }
}

// Windows calls back on its own thread when the charge level moves by a
// percent or the charger is plugged in or out.
struct PowerWatch {
    handles: Vec<HPOWERNOTIFY>,
    // Both must outlive the registrations, which point into them.
    _params: Box<DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS>,
    _notifier: Box<Notifier>,
}

unsafe extern "system" fn on_power_change(
    context: *const c_void,
    _kind: u32,
    _setting: *const c_void,
) -> u32 {
    unsafe { (*(context as *const Notifier)).notify() };
    0
}

impl PowerWatch {
    fn new(notifier: Notifier) -> Self {
        let notifier = Box::new(notifier);
        let params = Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
            Callback: Some(on_power_change),
            Context: &*notifier as *const Notifier as *mut c_void,
        });
        let mut handles = Vec::new();
        for setting in [GUID_ACDC_POWER_SOURCE, GUID_BATTERY_PERCENTAGE_REMAINING] {
            let mut handle = std::ptr::null_mut();
            let registered = unsafe {
                PowerSettingRegisterNotification(
                    &setting,
                    DEVICE_NOTIFY_CALLBACK,
                    HANDLE(&*params as *const DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS as *mut c_void),
                    &mut handle,
                )
            };
            if registered.is_ok() {
                handles.push(HPOWERNOTIFY(handle as isize));
            }
        }
        Self {
            handles,
            _params: params,
            _notifier: notifier,
        }
    }
}

impl Drop for PowerWatch {
    fn drop(&mut self) {
        for handle in &self.handles {
            unsafe {
                let _ = PowerSettingUnregisterNotification(*handle);
            }
        }
    }
}
