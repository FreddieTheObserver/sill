use std::{
    fs,
    mem::size_of,
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
};
use windows::{
    Win32::{
        Foundation::*,
        System::{SystemInformation::GetTickCount, Threading::*},
        UI::{Accessibility::*, Shell::*, WindowsAndMessaging::*},
    },
    core::*,
};

use crate::log;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Keep,
    AutoHide,
    Hide,
}

static HIDE_ACTIVE: AtomicBool = AtomicBool::new(false);
static REHIDE_COUNT: AtomicU32 = AtomicU32::new(0);
static REHIDE_WINDOW_START: AtomicU32 = AtomicU32::new(0);

const REHIDE_LIMIT: u32 = 12;
const REHIDE_WINDOW_MS: u32 = 3000;

pub struct Guard {
    mode: Mode,
    original: u32,
    hook: Option<HWINEVENTHOOK>,
}

fn state_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("dock-spike").join("taskbar.state")
}

// Every window of this class that is not ours. The dock's tray host has the
// primary taskbar's class too, so a plain FindWindow may return that instead.
fn windows_of_class(class: PCWSTR) -> Vec<HWND> {
    let mut found = Vec::new();
    unsafe {
        let me = GetCurrentProcessId();
        let mut prev = None;
        while let Ok(next) = FindWindowExW(None, prev, class, None) {
            let mut pid = 0;
            GetWindowThreadProcessId(next, Some(&mut pid));
            if pid != me {
                found.push(next);
            }
            prev = Some(next);
        }
    }
    found
}

fn trays() -> Vec<HWND> {
    let mut found = windows_of_class(w!("Shell_TrayWnd"));
    found.extend(windows_of_class(w!("Shell_SecondaryTrayWnd")));
    found
}

// Explorer's own taskbar window. A new one means Explorer has restarted.
pub fn explorer_tray() -> Option<HWND> {
    windows_of_class(w!("Shell_TrayWnd")).first().copied()
}

fn primary_tray() -> Option<HWND> {
    explorer_tray()
}

fn is_tray(hwnd: HWND) -> bool {
    let mut name = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, &mut name) } as usize;
    let name = String::from_utf16_lossy(&name[..len]);
    name == "Shell_TrayWnd" || name == "Shell_SecondaryTrayWnd"
}

fn get_state() -> u32 {
    let mut d = APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        ..Default::default()
    };
    unsafe { SHAppBarMessage(ABM_GETSTATE, &mut d) as u32 }
}

fn set_state(state: u32) {
    let Some(tray) = primary_tray() else { return };
    let mut d = APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        hWnd: tray,
        lParam: LPARAM(state as isize),
        ..Default::default()
    };
    unsafe { SHAppBarMessage(ABM_SETSTATE, &mut d) };
}

fn show_all(show: bool) {
    for tray in trays() {
        unsafe {
            let _ = ShowWindow(tray, if show { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
    }
}

fn restore_state(original: u32) {
    HIDE_ACTIVE.store(false, Ordering::SeqCst);
    set_state(original);
    show_all(true);
}

// Returns true when a saved state was found and put back.
pub fn restore_from_state_file() -> bool {
    let path = state_path();
    let Ok(text) = fs::read_to_string(&path) else {
        return false;
    };
    if let Ok(original) = text.trim().parse::<u32>() {
        restore_state(original);
    }
    let _ = fs::remove_file(&path);
    true
}

pub fn apply(mode: Mode) -> Option<Guard> {
    if mode == Mode::Keep {
        return None;
    }
    let original = get_state();
    let path = state_path();
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if let Err(e) = fs::write(&path, original.to_string()) {
        log!("could not save taskbar state, leaving the taskbar alone: {e}");
        return None;
    }
    spawn_watchdog();
    let mut guard = Guard {
        mode,
        original,
        hook: None,
    };
    guard.engage();
    Some(guard)
}

impl Guard {
    // Also called after Explorer restarts, when the taskbar comes back visible.
    pub fn engage(&mut self) {
        self.unhook();
        set_state(self.original | ABS_AUTOHIDE);
        if self.mode != Mode::Hide {
            return;
        }
        REHIDE_COUNT.store(0, Ordering::SeqCst);
        HIDE_ACTIVE.store(true, Ordering::SeqCst);
        show_all(false);
        let Some(tray) = primary_tray() else { return };
        unsafe {
            let mut explorer_pid = 0;
            GetWindowThreadProcessId(tray, Some(&mut explorer_pid));
            let hook = SetWinEventHook(
                EVENT_OBJECT_SHOW,
                EVENT_OBJECT_SHOW,
                None,
                Some(on_explorer_window_shown),
                explorer_pid,
                0,
                WINEVENT_OUTOFCONTEXT,
            );
            self.hook = (!hook.is_invalid()).then_some(hook);
        }
    }

    fn unhook(&mut self) {
        if let Some(hook) = self.hook.take() {
            unsafe {
                let _ = UnhookWinEvent(hook);
            }
        }
    }

    pub fn restore(mut self) {
        self.unhook();
        restore_state(self.original);
        let _ = fs::remove_file(state_path());
    }
}

// Explorer re-shows the taskbar on its own (Start menu, notifications), so we
// hide it again each time. The rate limit stops us from ever fighting it in a
// tight loop: past the limit we give up and leave the taskbar visible.
unsafe extern "system" fn on_explorer_window_shown(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != OBJID_WINDOW.0 || !HIDE_ACTIVE.load(Ordering::SeqCst) || !is_tray(hwnd) {
        return;
    }
    let now = unsafe { GetTickCount() };
    if now.wrapping_sub(REHIDE_WINDOW_START.load(Ordering::SeqCst)) > REHIDE_WINDOW_MS {
        REHIDE_WINDOW_START.store(now, Ordering::SeqCst);
        REHIDE_COUNT.store(0, Ordering::SeqCst);
    }
    if REHIDE_COUNT.fetch_add(1, Ordering::SeqCst) >= REHIDE_LIMIT {
        HIDE_ACTIVE.store(false, Ordering::SeqCst);
        log!("taskbar keeps reappearing, leaving it visible");
        return;
    }
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

// A second copy of this exe that only waits for us to die. It puts the taskbar
// back even if we are killed outright, which no in-process handler can do.
fn spawn_watchdog() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let spawn = |flags: u32| {
        Command::new(&exe)
            .arg("--watchdog")
            .arg(std::process::id().to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(flags)
            .spawn()
    };
    // Breaking away keeps the watchdog alive when a terminal's job object
    // kills our whole process tree. Not every job allows it.
    let result = spawn(CREATE_NO_WINDOW.0 | CREATE_BREAKAWAY_FROM_JOB.0)
        .or_else(|_| spawn(CREATE_NO_WINDOW.0));
    if let Err(e) = result {
        log!("could not start the taskbar watchdog: {e}");
    }
}

pub fn run_watchdog(parent_pid: u32) {
    unsafe {
        if let Ok(parent) = OpenProcess(PROCESS_SYNCHRONIZE, false, parent_pid) {
            WaitForSingleObject(parent, INFINITE);
            let _ = CloseHandle(parent);
        }
    }
    restore_from_state_file();
}
