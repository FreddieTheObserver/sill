use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use windows::{
    Win32::{Foundation::PROPERTYKEY, Media::Audio::*},
    core::{PCWSTR, Result, implement},
};

use crate::bar::Notifier;

// Tells a widget that audio devices came, went or changed roles, such as
// when headphones are plugged in. Windows calls this on an audio thread, so
// it only raises a flag and posts; the widget looks the devices up again on
// its own thread.
#[implement(IMMNotificationClient)]
pub struct DeviceWatch {
    notifier: Notifier,
    changed: Arc<AtomicBool>,
}

impl DeviceWatch {
    pub fn client(notifier: Notifier, changed: Arc<AtomicBool>) -> IMMNotificationClient {
        Self { notifier, changed }.into()
    }

    fn report(&self) -> Result<()> {
        self.changed.store(true, Ordering::Release);
        self.notifier.notify();
        Ok(())
    }
}

impl IMMNotificationClient_Impl for DeviceWatch_Impl {
    fn OnDefaultDeviceChanged(&self, _flow: EDataFlow, _role: ERole, _id: &PCWSTR) -> Result<()> {
        self.report()
    }

    fn OnDeviceStateChanged(&self, _id: &PCWSTR, _state: DEVICE_STATE) -> Result<()> {
        self.report()
    }

    fn OnDeviceAdded(&self, _id: &PCWSTR) -> Result<()> {
        self.report()
    }

    fn OnDeviceRemoved(&self, _id: &PCWSTR) -> Result<()> {
        self.report()
    }

    // Fires often (names, formats, levels) and never changes which device is used.
    fn OnPropertyValueChanged(&self, _id: &PCWSTR, _key: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}
