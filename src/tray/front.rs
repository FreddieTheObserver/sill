// Keeps the host in front of Explorer's taskbar, so that apps looking for
// the tray find the host. While the taskbar auto-hides, Explorer puts it back
// in front about once a second, more often while icons arrive. This runs on
// a thread of its own because the host thread can be busy waiting on Explorer
// at exactly those moments.
//
// The keeper steps back in front as soon as Explorer's windows move or
// appear, looks again a moment later (the move can land just after the
// event), and checks slowly besides in case an event was missed.

use std::{
    cell::RefCell,
    sync::{
        atomic::{AtomicIsize, AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{Accessibility::*, WindowsAndMessaging::*},
    },
    core::*,
};

use super::{Tray, host};
use crate::{log, taskbar};

const TIMER_BACKSTOP: usize = 1;
const BACKSTOP_MS: u32 = 2000;
const TIMER_RECHECK: usize = 2;
const RECHECK_MS: u32 = 50;
// Only the backstop can find us behind for long enough to have missed icons.
// Apps are then asked again, but never more often than this.
const RESYNC_GAP: Duration = Duration::from_secs(30);

static HOST: AtomicIsize = AtomicIsize::new(0);
static KEEPER: AtomicIsize = AtomicIsize::new(0);
// How often the host was put back in front, by what noticed it.
static STEPS: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];

#[derive(Clone, Copy)]
enum Noticed {
    Event,
    Recheck,
    Backstop,
}

struct State {
    tray: Tray,
    explorer: Option<HWND>,
    // Events from Explorer's process: its windows moving or appearing.
    hook: Option<HWINEVENTHOOK>,
    last_resync: Option<Instant>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with_state<T>(f: impl FnOnce(&mut State) -> T) -> Option<T> {
    STATE.with(|s| s.try_borrow_mut().ok()?.as_mut().map(f))
}

pub struct Keeper {
    hwnd: isize,
    thread: Option<thread::JoinHandle<()>>,
}

impl Keeper {
    pub fn start(host: HWND, tray: &Tray) -> Option<Keeper> {
        let (ready, started) = mpsc::channel();
        let tray = tray.clone();
        let host = host.0 as isize;
        let thread = thread::Builder::new()
            .name("tray-front".into())
            .spawn(move || run(host, tray, ready))
            .ok()?;
        match started.recv() {
            Ok(Some(hwnd)) => Some(Keeper {
                hwnd,
                thread: Some(thread),
            }),
            _ => {
                let _ = thread.join();
                None
            }
        }
    }

    pub fn stop(&mut self) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as _)), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        let _ = thread.join();
        let [event, recheck, backstop] = STEPS.each_ref().map(|s| s.load(Ordering::Relaxed));
        log!(
            "tray host was put back in front of Explorer's taskbar {event} times at once, \
             {recheck} a moment later, {backstop} late"
        );
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run(host: isize, tray: Tray, ready: mpsc::Sender<Option<isize>>) {
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else {
            let _ = ready.send(None);
            return;
        };
        let class = w!("DockSpikeTrayKeeper");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: class,
            ..Default::default()
        });
        // Message-only: it needs timers, not a place on the desktop.
        let Ok(me) = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            w!(""),
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance.into()),
            None,
        ) else {
            let _ = ready.send(None);
            return;
        };
        HOST.store(host, Ordering::Relaxed);
        KEEPER.store(me.0 as isize, Ordering::Relaxed);
        STATE.with(|s| {
            *s.borrow_mut() = Some(State {
                tray,
                explorer: None,
                hook: None,
                last_resync: None,
            })
        });
        watch_explorer();
        SetCoalescableTimer(Some(me), TIMER_BACKSTOP, BACKSTOP_MS, None, BACKSTOP_MS / 4);
        let _ = ready.send(Some(me.0 as isize));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
        if let Some(hook) = STATE.with(|s| s.borrow_mut().take()).and_then(|s| s.hook) {
            let _ = UnhookWinEvent(hook);
        }
        KEEPER.store(0, Ordering::Relaxed);
    }
}

// Follows the events of Explorer's process, again whenever Explorer has
// restarted since the last look.
fn watch_explorer() {
    let explorer = taskbar::explorer_tray();
    if with_state(|s| s.explorer) == Some(explorer) {
        return;
    }
    let mut pid = 0;
    if let Some(window) = explorer {
        unsafe {
            GetWindowThreadProcessId(window, Some(&mut pid));
        }
    }
    let hook = (pid != 0)
        .then(|| unsafe {
            SetWinEventHook(
                EVENT_OBJECT_SHOW,
                EVENT_OBJECT_REORDER,
                None,
                Some(on_explorer_event),
                pid,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        })
        .filter(|hook| !hook.is_invalid());
    if hook.is_none() {
        log!("tray host cannot follow Explorer's windows; relying on the slow check");
    }
    let old = with_state(|s| {
        s.explorer = explorer;
        std::mem::replace(&mut s.hook, hook)
    })
    .flatten();
    if let Some(old) = old {
        unsafe {
            let _ = UnhookWinEvent(old);
        }
    }
}

unsafe extern "system" fn on_explorer_event(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    step_in_front(Noticed::Event);
    let keeper = KEEPER.load(Ordering::Relaxed);
    if keeper != 0 {
        unsafe {
            SetTimer(Some(HWND(keeper as _)), TIMER_RECHECK, RECHECK_MS, None);
        }
    }
}

// Returns whether the host had been behind.
fn step_in_front(noticed: Noticed) -> bool {
    let host = HWND(HOST.load(Ordering::Relaxed) as _);
    unsafe {
        if host.is_invalid() || FindWindowW(w!("Shell_TrayWnd"), None).ok() == Some(host) {
            return false;
        }
        let _ = SetWindowPos(
            host,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
    STEPS[noticed as usize].fetch_add(1, Ordering::Relaxed);
    true
}

fn backstop() {
    watch_explorer();
    if !step_in_front(Noticed::Backstop) {
        return;
    }
    let tray = with_state(|s| {
        let due = s.last_resync.is_none_or(|t| t.elapsed() >= RESYNC_GAP);
        if due {
            s.last_resync = Some(Instant::now());
        }
        due.then(|| s.tray.clone())
    })
    .flatten();
    if let Some(tray) = tray {
        log!("tray host was behind Explorer's taskbar for a while; asking apps again");
        host::resync(&tray);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_TIMER if wparam.0 == TIMER_BACKSTOP => {
                backstop();
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TIMER_RECHECK => {
                let _ = KillTimer(Some(hwnd), TIMER_RECHECK);
                step_in_front(Noticed::Recheck);
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}
