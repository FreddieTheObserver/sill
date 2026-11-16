use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use windows::{
    Win32::{
        Media::Audio::*,
        System::Com::{CLSCTX_ALL, CoCreateInstance},
    },
    core::{BOOL, GUID, PCWSTR, Ref, Result, implement, w},
};

use super::{Click, Signal, Wake, Widget, audio::DeviceWatch, launch};
use crate::bar::{
    Notifier,
    element::{Element, glyph, nothing},
};

const ICON: f32 = 16.0;
// Segoe Fluent Icons.
const MICROPHONE: char = '\u{E720}';

// A mic icon while any app records from any microphone, like the taskbar's
// privacy indicator. Click for the microphone privacy settings.
//
// Windows used to log mic, camera and location use per app in the registry
// (CapabilityAccessManager\ConsentStore), but stopped writing that log with
// an update in October 2026. The audio system's live recording sessions are
// read instead; camera and location use have no public source like it, so
// they are not shown.
pub struct Mic {
    enumerator: Option<IMMDeviceEnumerator>,
    devices: IMMNotificationClient,
    devices_changed: Arc<AtomicBool>,
    on_created: IAudioSessionNotification,
    on_state: IAudioSessionEvents,
    // One per microphone, each told to report new recording sessions.
    managers: Vec<IAudioSessionManager2>,
    // Every recording session, each told to report when it starts or stops.
    sessions: Vec<IAudioSessionControl>,
    recording: bool,
}

impl Mic {
    pub fn new(notifier: Notifier) -> Self {
        let devices_changed = Arc::new(AtomicBool::new(true));
        let devices = DeviceWatch::client(notifier, devices_changed.clone());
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
            devices_changed,
            on_created: SessionWatch { notifier }.into(),
            on_state: SessionWatch { notifier }.into(),
            managers: Vec::new(),
            sessions: Vec::new(),
            recording: false,
        }
    }

    fn forget_sessions(&mut self) {
        for session in self.sessions.drain(..) {
            unsafe {
                let _ = session.UnregisterAudioSessionNotification(&self.on_state);
            }
        }
    }

    fn forget_microphones(&mut self) {
        for manager in self.managers.drain(..) {
            unsafe {
                let _ = manager.UnregisterSessionNotification(&self.on_created);
            }
        }
    }

    fn watch_microphones(&mut self) {
        self.forget_microphones();
        let Some(enumerator) = &self.enumerator else {
            return;
        };
        unsafe {
            let Ok(microphones) = enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)
            else {
                return;
            };
            for index in 0..microphones.GetCount().unwrap_or(0) {
                let manager = microphones
                    .Item(index)
                    .and_then(|device| device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None));
                if let Ok(manager) = manager
                    && manager.RegisterSessionNotification(&self.on_created).is_ok()
                {
                    self.managers.push(manager);
                }
            }
        }
    }

    // Lists every session again, so new ones are watched too. Windows only
    // starts reporting new sessions to a manager once they have been listed.
    fn scan(&mut self) -> bool {
        self.forget_sessions();
        let mut recording = false;
        unsafe {
            for manager in &self.managers {
                let Ok(list) = manager.GetSessionEnumerator() else {
                    continue;
                };
                for index in 0..list.GetCount().unwrap_or(0) {
                    let Ok(session) = list.GetSession(index) else {
                        continue;
                    };
                    recording |= matches!(session.GetState(), Ok(state) if state == AudioSessionStateActive);
                    if session.RegisterAudioSessionNotification(&self.on_state).is_ok() {
                        self.sessions.push(session);
                    }
                }
            }
        }
        recording
    }
}

impl Widget for Mic {
    fn update(&mut self) {
        if self.devices_changed.swap(false, Ordering::AcqRel) {
            self.watch_microphones();
        }
        self.recording = self.scan();
    }

    fn view(&self) -> Element {
        if self.recording {
            glyph(MICROPHONE, ICON)
        } else {
            nothing()
        }
    }

    fn next_wake(&self) -> Option<Wake> {
        None
    }

    fn listens(&self, signal: Signal) -> bool {
        signal == Signal::Mic
    }

    fn on_click(&mut self, _click: Click) {
        launch(w!("ms-settings:privacy-microphone"));
    }
}

impl Drop for Mic {
    fn drop(&mut self) {
        self.forget_sessions();
        self.forget_microphones();
        if let Some(enumerator) = &self.enumerator {
            unsafe {
                let _ = enumerator.UnregisterEndpointNotificationCallback(&self.devices);
            }
        }
    }
}

// Called on audio threads when a recording session is created, starts, stops
// or goes away. Only posts; the widget reads the sessions on its own thread.
#[implement(IAudioSessionNotification, IAudioSessionEvents)]
struct SessionWatch {
    notifier: Notifier,
}

impl IAudioSessionNotification_Impl for SessionWatch_Impl {
    fn OnSessionCreated(&self, _session: Ref<IAudioSessionControl>) -> Result<()> {
        self.notifier.notify();
        Ok(())
    }
}

impl IAudioSessionEvents_Impl for SessionWatch_Impl {
    fn OnStateChanged(&self, _state: AudioSessionState) -> Result<()> {
        self.notifier.notify();
        Ok(())
    }

    fn OnSessionDisconnected(&self, _reason: AudioSessionDisconnectReason) -> Result<()> {
        self.notifier.notify();
        Ok(())
    }

    fn OnDisplayNameChanged(&self, _name: &PCWSTR, _context: *const GUID) -> Result<()> {
        Ok(())
    }

    fn OnIconPathChanged(&self, _path: &PCWSTR, _context: *const GUID) -> Result<()> {
        Ok(())
    }

    fn OnSimpleVolumeChanged(&self, _volume: f32, _mute: BOOL, _context: *const GUID) -> Result<()> {
        Ok(())
    }

    fn OnChannelVolumeChanged(
        &self,
        _count: u32,
        _volumes: *const f32,
        _changed: u32,
        _context: *const GUID,
    ) -> Result<()> {
        Ok(())
    }

    fn OnGroupingParamChanged(&self, _param: *const GUID, _context: *const GUID) -> Result<()> {
        Ok(())
    }
}
