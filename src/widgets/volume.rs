use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use windows::{
    Win32::{
        Foundation::PROPERTYKEY,
        Media::Audio::{Endpoints::*, *},
        System::Com::{CLSCTX_ALL, CoCreateInstance},
    },
    core::{PCWSTR, Result, implement},
};

use super::{Click, Signal, Wake, Widget};
use crate::bar::{
    Notifier,
    element::{Element, glyph, label, nothing, row, text, value},
};

const ICON: f32 = 16.0;
// Segoe Fluent Icons.
const MUTED: char = '\u{E74F}';
const LEVELS: [char; 4] = ['\u{E992}', '\u{E993}', '\u{E994}', '\u{E995}'];
// One wheel notch, the same step as Windows' own volume flyout.
const STEP: f32 = 0.02;

// Volume of the default output device. Scroll over it to change the volume,
// click to mute. Follows the default device when it changes, such as when
// headphones are plugged in.
pub struct Volume {
    enumerator: Option<IMMDeviceEnumerator>,
    devices: IMMNotificationClient,
    on_change: IAudioEndpointVolumeCallback,
    endpoint: Option<IAudioEndpointVolume>,
    // Set from an audio thread when the default output device changes. The
    // device itself is looked up again here, never on that thread.
    device_changed: Arc<AtomicBool>,
    level: f32,
    muted: bool,
}

impl Volume {
    pub fn new(notifier: Notifier) -> Self {
        let device_changed = Arc::new(AtomicBool::new(true));
        let devices: IMMNotificationClient = DeviceWatch {
            notifier,
            changed: device_changed.clone(),
        }
        .into();
        let on_change: IAudioEndpointVolumeCallback = VolumeWatch { notifier }.into();
        let enumerator: Option<IMMDeviceEnumerator> =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok();
        if let Some(enumerator) = &enumerator {
            unsafe {
                let _ = enumerator.RegisterEndpointNotificationCallback(&devices);
            }
        }
        Self {
            enumerator,
            devices,
            on_change,
            endpoint: None,
            device_changed,
            level: 0.0,
            muted: false,
        }
    }

    fn reconnect(&mut self) {
        unsafe {
            if let Some(old) = self.endpoint.take() {
                let _ = old.UnregisterControlChangeNotify(&self.on_change);
            }
            let Some(enumerator) = &self.enumerator else {
                return;
            };
            self.endpoint = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .and_then(|device| device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None))
                .ok();
            if let Some(endpoint) = &self.endpoint {
                let _ = endpoint.RegisterControlChangeNotify(&self.on_change);
            }
        }
    }
}

impl Widget for Volume {
    fn update(&mut self) {
        if self.device_changed.swap(false, Ordering::AcqRel) {
            self.reconnect();
        }
        let Some(endpoint) = &self.endpoint else {
            return;
        };
        unsafe {
            if let Ok(level) = endpoint.GetMasterVolumeLevelScalar() {
                self.level = level;
            }
            if let Ok(muted) = endpoint.GetMute() {
                self.muted = muted.as_bool();
            }
        }
    }

    fn view(&self) -> Element {
        if self.endpoint.is_none() {
            return nothing();
        }
        let percent = (self.level * 100.0).round() as u32;
        let icon = match percent {
            _ if self.muted => MUTED,
            0 => LEVELS[0],
            1..=33 => LEVELS[1],
            34..=66 => LEVELS[2],
            _ => LEVELS[3],
        };
        let amount = format!("{percent}%");
        row(
            5.0,
            [
                glyph(icon, ICON),
                text([if self.muted {
                    label(amount)
                } else {
                    value(amount)
                }])
                .reserve([value("100%")]),
            ],
        )
    }

    fn next_wake(&self) -> Option<Wake> {
        None
    }

    fn listens(&self, signal: Signal) -> bool {
        signal == Signal::Audio
    }

    fn on_click(&mut self, _click: Click) {
        let Some(endpoint) = &self.endpoint else {
            return;
        };
        if unsafe { endpoint.SetMute(!self.muted, std::ptr::null()) }.is_ok() {
            self.muted = !self.muted;
        }
    }

    fn on_scroll(&mut self, _target: u32, notches: f32) {
        let Some(endpoint) = &self.endpoint else {
            return;
        };
        let level = (self.level + notches * STEP).clamp(0.0, 1.0);
        if unsafe { endpoint.SetMasterVolumeLevelScalar(level, std::ptr::null()) }.is_ok() {
            self.level = level;
        }
    }
}

impl Drop for Volume {
    fn drop(&mut self) {
        unsafe {
            if let Some(endpoint) = &self.endpoint {
                let _ = endpoint.UnregisterControlChangeNotify(&self.on_change);
            }
            if let Some(enumerator) = &self.enumerator {
                let _ = enumerator.UnregisterEndpointNotificationCallback(&self.devices);
            }
        }
    }
}

#[implement(IAudioEndpointVolumeCallback)]
struct VolumeWatch {
    notifier: Notifier,
}

impl IAudioEndpointVolumeCallback_Impl for VolumeWatch_Impl {
    fn OnNotify(&self, _data: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> Result<()> {
        self.notifier.notify();
        Ok(())
    }
}

#[implement(IMMNotificationClient)]
struct DeviceWatch {
    notifier: Notifier,
    changed: Arc<AtomicBool>,
}

impl IMMNotificationClient_Impl for DeviceWatch_Impl {
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _id: &PCWSTR) -> Result<()> {
        if flow == eRender && role == eConsole {
            self.changed.store(true, Ordering::Release);
            self.notifier.notify();
        }
        Ok(())
    }

    fn OnDeviceStateChanged(&self, _id: &PCWSTR, _state: DEVICE_STATE) -> Result<()> {
        Ok(())
    }

    fn OnDeviceAdded(&self, _id: &PCWSTR) -> Result<()> {
        Ok(())
    }

    fn OnDeviceRemoved(&self, _id: &PCWSTR) -> Result<()> {
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _id: &PCWSTR, _key: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}
