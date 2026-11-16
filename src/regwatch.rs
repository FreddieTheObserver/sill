use std::ffi::c_void;
use windows::{
    Win32::{
        Foundation::*,
        System::{Registry::*, Threading::*},
    },
    core::PCWSTR,
};

use crate::bar::Notifier;

// Tells the window when a registry key, or anything below it with `subtree`,
// was written to. Used where Windows sends no message for a change.
pub struct RegistryWatch {
    key: HKEY,
    subtree: bool,
    event: HANDLE,
    wait: HANDLE,
    notifier: *mut Notifier,
}

unsafe extern "system" fn on_key_changed(context: *mut c_void, _timed_out: bool) {
    unsafe { (*(context as *const Notifier)).notify() };
}

impl RegistryWatch {
    pub fn new(root: HKEY, path: PCWSTR, subtree: bool, notifier: Notifier) -> Option<Self> {
        unsafe {
            let mut key = HKEY::default();
            if RegOpenKeyExW(root, path, None, KEY_NOTIFY, &mut key) != ERROR_SUCCESS {
                return None;
            }
            let Ok(event) = CreateEventW(None, false, false, PCWSTR::null()) else {
                let _ = RegCloseKey(key);
                return None;
            };
            let mut watch = Self {
                key,
                subtree,
                event,
                wait: HANDLE::default(),
                notifier: Box::into_raw(Box::new(notifier)),
            };
            watch.arm();
            // A system thread-pool thread does the waiting; we get no thread
            // of our own and nothing ever polls.
            let registered = RegisterWaitForSingleObject(
                &mut watch.wait,
                event,
                Some(on_key_changed),
                Some(watch.notifier as *const c_void),
                INFINITE,
                WT_EXECUTEINWAITTHREAD,
            );
            // On failure `wait` stays null and Drop cleans up the rest.
            registered.is_ok().then_some(watch)
        }
    }

    // The registry reports one change per request, so this is called again
    // after every notification, before reading what changed.
    pub fn arm(&self) {
        let mut filter = REG_NOTIFY_CHANGE_LAST_SET | REG_NOTIFY_THREAD_AGNOSTIC;
        if self.subtree {
            filter |= REG_NOTIFY_CHANGE_NAME;
        }
        unsafe {
            let _ = RegNotifyChangeKeyValue(self.key, self.subtree, filter, Some(self.event), true);
        }
    }
}

impl Drop for RegistryWatch {
    fn drop(&mut self) {
        unsafe {
            if !self.wait.is_invalid() {
                // INVALID_HANDLE_VALUE makes this wait for a running callback,
                // so the notifier is never freed under it.
                let _ = UnregisterWaitEx(self.wait, Some(INVALID_HANDLE_VALUE));
            }
            let _ = CloseHandle(self.event);
            let _ = RegCloseKey(self.key);
            drop(Box::from_raw(self.notifier));
        }
    }
}
