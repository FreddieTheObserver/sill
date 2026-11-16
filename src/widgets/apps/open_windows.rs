use std::collections::HashMap;
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
        Storage::{
            EnhancedStorage::PKEY_AppUserModel_ID, Packaging::Appx::GetApplicationUserModelId,
        },
        System::{
            Com::StructuredStorage::{PropVariantClear, PropVariantToString},
            Threading::*,
        },
        UI::{
            Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow},
            WindowsAndMessaging::*,
        },
    },
    core::{BOOL, PWSTR, w},
};

use crate::bar::element::IconSource;

// Which app a window or shortcut belongs to. Windows gives several partial
// answers (an app ID set on the window, an app ID on the process, the
// executable), so both are kept and two identities match if either agrees.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Identity {
    pub app_id: Option<String>,
    pub path: Option<String>,
}

fn same(a: &Option<String>, b: &Option<String>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if a.eq_ignore_ascii_case(b))
}

impl Identity {
    pub fn same_app(&self, other: &Identity) -> bool {
        same(&self.app_id, &other.app_id) || same(&self.path, &other.path)
    }

    pub fn icon(&self) -> IconSource {
        IconSource {
            app_id: self.app_id.clone(),
            path: self.path.clone(),
        }
    }
}

fn text(buffer: &[u16]) -> Option<String> {
    let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..end])).filter(|s| !s.is_empty())
}

pub unsafe fn app_id_property(store: &IPropertyStore) -> Option<String> {
    unsafe {
        let mut value = store.GetValue(&PKEY_AppUserModel_ID).ok()?;
        let mut buffer = [0u16; 512];
        let read = PropVariantToString(&value, &mut buffer).is_ok();
        let _ = PropVariantClear(&mut value);
        read.then(|| text(&buffer)).flatten()
    }
}

unsafe fn class_name(hwnd: HWND) -> String {
    let mut name = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut name) } as usize;
    String::from_utf16_lossy(&name[..len])
}

// The executable path and, for packaged apps, the app ID of a process.
unsafe fn process_info(pid: u32) -> (Option<String>, Option<String>) {
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return (None, None);
        };
        let mut buffer = [0u16; 1024];
        let mut len = buffer.len() as u32;
        let path = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut len,
        )
        .ok()
        .and_then(|_| text(&buffer[..len as usize]));

        let mut buffer = [0u16; 512];
        let mut len = buffer.len() as u32;
        let packaged =
            GetApplicationUserModelId(process, &mut len, Some(PWSTR(buffer.as_mut_ptr())));
        let app_id = (packaged == ERROR_SUCCESS).then(|| text(&buffer)).flatten();
        let _ = CloseHandle(process);
        (path, app_id)
    }
}

// Returns the identity and whether it is settled enough to remember.
unsafe fn identify(hwnd: HWND, pid: u32) -> (Identity, bool) {
    unsafe {
        let on_window = SHGetPropertyStoreForWindow::<IPropertyStore>(hwnd)
            .ok()
            .and_then(|store| app_id_property(&store));

        // A Store app's window is a frame owned by ApplicationFrameHost; the
        // app itself is the process behind the CoreWindow inside it, which
        // can be missing for a moment while the app starts.
        let mut owner = pid;
        let mut settled = true;
        if class_name(hwnd) == "ApplicationFrameWindow" {
            let core = FindWindowExW(Some(hwnd), None, w!("Windows.UI.Core.CoreWindow"), None);
            let mut core_pid = 0;
            if let Ok(core) = core {
                GetWindowThreadProcessId(core, Some(&mut core_pid));
            }
            if core_pid != 0 {
                owner = core_pid;
            } else {
                settled = on_window.is_some();
            }
        }
        let (path, on_process) = process_info(owner);
        let identity = Identity {
            app_id: on_window.or(on_process),
            path,
        };
        (identity, settled)
    }
}

// The same test the taskbar and Alt+Tab apply: visible, not a tool window,
// not owned by another window, and not parked on another virtual desktop.
unsafe fn is_app_window(hwnd: HWND) -> bool {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        let style = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
        if !style.contains(WS_EX_APPWINDOW) {
            if style.contains(WS_EX_TOOLWINDOW) || style.contains(WS_EX_NOACTIVATE) {
                return false;
            }
            if GetWindow(hwnd, GW_OWNER).is_ok_and(|owner| !owner.is_invalid()) {
                return false;
            }
        }
        let mut cloaked = 0u32;
        let asked = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as _, 4);
        if asked.is_ok() && cloaked != 0 {
            return false;
        }
        GetWindowTextLengthW(hwnd) > 0
    }
}

unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let handles = unsafe { &mut *(lparam.0 as *mut Vec<HWND>) };
    handles.push(hwnd);
    true.into()
}

pub fn foreground() -> isize {
    unsafe { GetForegroundWindow().0 as isize }
}

// Every app window, front to back, with the app it belongs to. `known`
// remembers each window's identity so it is only worked out once.
pub fn list(known: &mut HashMap<isize, (u32, Identity)>) -> Vec<(isize, Identity)> {
    let mut handles: Vec<HWND> = Vec::new();
    let mut found = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut handles as *mut _ as isize));
        for hwnd in handles {
            if !is_app_window(hwnd) {
                continue;
            }
            let key = hwnd.0 as isize;
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let identity = match known.get(&key) {
                // The pid check guards against a handle being reused.
                Some((known_pid, identity)) if *known_pid == pid => identity.clone(),
                _ => {
                    let (identity, settled) = identify(hwnd, pid);
                    if settled {
                        known.insert(key, (pid, identity.clone()));
                    }
                    identity
                }
            };
            found.push((key, identity));
        }
    }
    known.retain(|key, _| found.iter().any(|(hwnd, _)| hwnd == key));
    found
}

pub fn activate(window: isize) {
    let hwnd = HWND(window as _);
    unsafe {
        if IsIconic(hwnd).as_bool() {
            // The async form cannot hang us if the target app is frozen.
            let _ = ShowWindowAsync(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

pub fn minimize(window: isize) {
    unsafe {
        let _ = PostMessageW(
            Some(HWND(window as _)),
            WM_SYSCOMMAND,
            WPARAM(SC_MINIMIZE as usize),
            LPARAM(0),
        );
    }
}

pub fn title(window: isize) -> String {
    let mut buffer = [0u16; 256];
    let length = unsafe { GetWindowTextW(HWND(window as _), &mut buffer) }.max(0) as usize;
    String::from_utf16_lossy(&buffer[..length])
}

// The same request as the taskbar's "Close window": the app may still ask
// to save first.
pub fn close(window: isize) {
    unsafe {
        let _ = PostMessageW(
            Some(HWND(window as _)),
            WM_SYSCOMMAND,
            WPARAM(SC_CLOSE as usize),
            LPARAM(0),
        );
    }
}
