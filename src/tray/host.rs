use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::c_void,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread,
};
use windows::{
    Win32::{
        Foundation::*,
        Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW},
        System::{DataExchange::COPYDATASTRUCT, LibraryLoader::GetModuleHandleW, Threading::*},
        UI::{
            Shell::{SHAllocShared, SHFreeShared, SHLockShared, SHUnlockShared},
            WindowsAndMessaging::*,
        },
    },
    core::*,
};

use super::{Key, Tray, TrayIcon, front::Keeper, image};
use crate::{log, taskbar};

// What Shell_NotifyIcon sends in WM_COPYDATA: a signature, the NIM_ command,
// then a NOTIFYICONDATA whose handles are 32 bits whatever the app's bitness.
const APPBAR: usize = 0;
const NOTIFY: usize = 1;
const ICON_RECT: usize = 3;
const SIGNATURE: u32 = 0x3475_3423;
const PAYLOAD: usize = 964;
const DATA: usize = 8;
const HWND_AT: usize = DATA + 4;
const UID_AT: usize = DATA + 8;
const FLAGS_AT: usize = DATA + 12;
const CALLBACK_AT: usize = DATA + 16;
const ICON_AT: usize = DATA + 20;
const TIP_AT: usize = DATA + 24;
const TIP_CHARS: usize = 128;
const STATE_AT: usize = DATA + 280;
const STATE_MASK_AT: usize = DATA + 284;
const VERSION_AT: usize = DATA + 800;
const GUID_AT: usize = DATA + 936;

// What SHAppBarMessage sends: an APPBARDATA in its 64-bit layout, the ABM_
// message, and for messages with an answer, a shared copy of the APPBARDATA
// made for the process that owns the taskbar window, with that process's id.
const APPBAR_PAYLOAD: usize = 64;
const APPBARDATA_SIZE: u32 = 40;
const SHARED_AT: usize = 48;
const SHARED_PID_AT: usize = 56;

const NIM_ADD: u32 = 0;
const NIM_MODIFY: u32 = 1;
const NIM_DELETE: u32 = 2;
const NIM_SETVERSION: u32 = 4;
const NIF_MESSAGE: u32 = 0x1;
const NIF_ICON: u32 = 0x2;
const NIF_TIP: u32 = 0x4;
const NIF_STATE: u32 = 0x8;
const NIF_GUID: u32 = 0x20;
const NIS_HIDDEN: u32 = 0x1;

const FORWARD_TIMEOUT_MS: u32 = 3000;
const LOGGED_RECT_QUERIES: u32 = 3;

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
// Posted by the dock once the keeper runs: time to ask apps for their icons.
static SYNC: AtomicU32 = AtomicU32::new(0);

struct State {
    tray: Tray,
    explorer: HWND,
    // Executable path to app name.
    names: HashMap<String, String>,
    rect_queries: u32,
    copy_failures: u32,
    // Appbar messages passed on: with their data copied, and unchanged.
    appbar_messages: [u32; 2],
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

// Runs on the host thread. Never holds the state across a call that can
// dispatch other sent messages (forwarding to Explorer does), since those
// come back into the window procedure.
fn with_state<T>(f: impl FnOnce(&mut State) -> T) -> Option<T> {
    STATE.with(|s| s.try_borrow_mut().ok()?.as_mut().map(f))
}

pub struct Host {
    hwnd: isize,
    thread: Option<thread::JoinHandle<()>>,
    keeper: Option<Keeper>,
}

impl Host {
    // None when the host could not get in front of Explorer's taskbar, in
    // which case apps keep talking to Explorer and nothing is lost.
    pub fn start(tray: &Tray) -> Option<Host> {
        let (ready, started) = mpsc::channel();
        let tray_for_keeper = tray.clone();
        let tray = tray.clone();
        let thread = thread::Builder::new()
            .name("tray".into())
            .spawn(move || run(tray, ready))
            .ok()?;
        let Ok(Some(hwnd)) = started.recv() else {
            let _ = thread.join();
            return None;
        };
        let keeper = Keeper::start(HWND(hwnd as _), &tray_for_keeper);
        if keeper.is_none() {
            log!("tray host has no keeper; it may fall behind Explorer's taskbar");
        }
        // Only now, so the keeper can hold the host in front while the
        // answers arrive.
        unsafe {
            let _ = PostMessageW(
                Some(HWND(hwnd as _)),
                SYNC.load(Ordering::Relaxed),
                WPARAM(0),
                LPARAM(0),
            );
        }
        Some(Host {
            hwnd,
            thread: Some(thread),
            keeper,
        })
    }

    // Some apps place their pop-ups by the taskbar window's rect, so ours
    // sits where the dock is. It is never shown.
    pub fn follow(&self, rect: RECT) {
        unsafe {
            let _ = SetWindowPos(
                HWND(self.hwnd as _),
                None,
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_ASYNCWINDOWPOS,
            );
        }
    }

    pub fn stop(&mut self) {
        // First, or it would put the closing window back in front.
        if let Some(mut keeper) = self.keeper.take() {
            keeper.stop();
        }
        let Some(thread) = self.thread.take() else {
            return;
        };
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as _)), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        let _ = thread.join();
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(super) fn broadcast_taskbar_created() {
    unsafe {
        let _ = SendNotifyMessageW(
            HWND_BROADCAST,
            TASKBAR_CREATED.load(Ordering::Relaxed),
            WPARAM(0),
            LPARAM(0),
        );
    }
}

fn run(tray: Tray, ready: mpsc::Sender<Option<isize>>) {
    unsafe {
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);
        SYNC.store(RegisterWindowMessageW(w!("DockSpikeTraySync")), Ordering::Relaxed);
        let Some((me, explorer)) = create() else {
            let _ = ready.send(None);
            return;
        };
        STATE.with(|s| {
            *s.borrow_mut() = Some(State {
                tray,
                explorer,
                names: HashMap::new(),
                rect_queries: 0,
                copy_failures: 0,
                appbar_messages: [0; 2],
            })
        });
        let _ = ready.send(Some(me.0 as isize));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
        if let Some(state) = STATE.with(|s| s.borrow_mut().take()) {
            let [copied, unchanged] = state.appbar_messages;
            log!("tray host passed on {copied} appbar messages with copied data, {unchanged} unchanged");
        }
        // Explorer already has every icon, since everything was passed on;
        // this only makes sure of it.
        broadcast_taskbar_created();
        log!("tray host stopped");
    }
}

unsafe fn create() -> Option<(HWND, HWND)> {
    unsafe {
        let explorer = taskbar::explorer_tray()?;
        let instance: HINSTANCE = GetModuleHandleW(None).ok()?.into();
        let class = w!("Shell_TrayWnd");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            lpszClassName: class,
            ..Default::default()
        });
        let me = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class,
            w!(""),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )
        .ok()?;
        let _ = SetWindowPos(
            me,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        if FindWindowW(class, None).ok() != Some(me) {
            log!("tray host could not get in front of Explorer's taskbar");
            let _ = DestroyWindow(me);
            return None;
        }
        Some((me, explorer))
    }
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

// Window and icon handles travel as 32 bits and are sign-extended back.
fn handle_at(b: &[u8], at: usize) -> isize {
    u32_at(b, at) as i32 as isize
}

fn guid_at(b: &[u8], at: usize) -> Option<GUID> {
    let mut tail = [0u8; 8];
    tail.copy_from_slice(&b[at + 8..at + 16]);
    let guid = GUID::from_values(
        u32_at(b, at),
        u16::from_le_bytes([b[at + 4], b[at + 5]]),
        u16::from_le_bytes([b[at + 6], b[at + 7]]),
        tail,
    );
    (guid != GUID::zeroed()).then_some(guid)
}

fn text_at(b: &[u8], at: usize, chars: usize) -> String {
    let units: Vec<u16> = (0..chars)
        .map(|i| u16::from_le_bytes([b[at + 2 * i], b[at + 2 * i + 1]]))
        .take_while(|&c| c != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

fn process_path(pid: u32) -> Option<String> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buffer = [0u16; 1024];
        let mut length = buffer.len() as u32;
        let read = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        );
        let _ = CloseHandle(process);
        read.ok()?;
        Some(String::from_utf16_lossy(&buffer[..length as usize]))
    }
}

// The name the app gives itself in its version resource ("Microsoft Teams"),
// or the file name when it has none.
fn app_name(path: &str) -> String {
    let stem = Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    unsafe {
        let file = HSTRING::from(path);
        let size = GetFileVersionInfoSizeW(&file, None);
        if size == 0 {
            return stem;
        }
        let mut block = vec![0u8; size as usize];
        if GetFileVersionInfoW(&file, None, size, block.as_mut_ptr() as *mut c_void).is_err() {
            return stem;
        }
        let mut pointer: *mut c_void = std::ptr::null_mut();
        let mut length = 0u32;
        let found = VerQueryValueW(
            block.as_ptr() as *const c_void,
            w!("\\VarFileInfo\\Translation"),
            &mut pointer,
            &mut length,
        );
        if !found.as_bool() || length < 4 {
            return stem;
        }
        let words = std::slice::from_raw_parts(pointer as *const u16, 2);
        let key = HSTRING::from(format!(
            "\\StringFileInfo\\{:04x}{:04x}\\FileDescription",
            words[0], words[1]
        ));
        let found = VerQueryValueW(block.as_ptr() as *const c_void, &key, &mut pointer, &mut length);
        if !found.as_bool() || length == 0 {
            return stem;
        }
        let chars = std::slice::from_raw_parts(pointer as *const u16, length as usize);
        let end = chars.iter().position(|&c| c == 0).unwrap_or(chars.len());
        let name = String::from_utf16_lossy(&chars[..end]).trim().to_string();
        if name.is_empty() { stem } else { name }
    }
}

// The process behind an icon and its name. Looked up once per new icon.
fn identify(hwnd: isize) -> (u32, String) {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(HWND(hwnd as _), Some(&mut pid));
    }
    let Some(path) = process_path(pid) else {
        return (pid, String::new());
    };
    let cached = with_state(|s| s.names.get(&path).cloned()).flatten();
    let name = cached.unwrap_or_else(|| {
        let name = app_name(&path);
        with_state(|s| s.names.insert(path.clone(), name.clone()));
        name
    });
    (pid, name)
}

// Keeps our copy of the icon in step with one Shell_NotifyIcon call.
fn record(b: &[u8]) {
    let Some(tray) = with_state(|s| s.tray.clone()) else {
        return;
    };
    let message = u32_at(b, 4);
    let flags = u32_at(b, FLAGS_AT);
    let key = Key {
        hwnd: handle_at(b, HWND_AT),
        uid: u32_at(b, UID_AT),
        guid: if flags & NIF_GUID != 0 {
            guid_at(b, GUID_AT)
        } else {
            None
        },
    };
    if message == NIM_DELETE {
        let mut inner = tray.lock();
        let gone = inner.icons.iter().position(|i| i.key.matches(&key));
        let gone = gone.map(|index| inner.icons.remove(index));
        drop(inner);
        if let Some(icon) = gone {
            log!("tray: - {} ({})", icon.name, icon.key.uid);
            tray.notify();
        }
        return;
    }
    if !matches!(message, NIM_ADD | NIM_MODIFY | NIM_SETVERSION) {
        return;
    }
    // Copied now, while the app waits for us and its handle surely lives.
    let image = (flags & NIF_ICON != 0)
        .then(|| unsafe { image::from_hicon(HICON(handle_at(b, ICON_AT) as _)) })
        .flatten();
    let known = tray.lock().icons.iter().any(|i| i.key.matches(&key));
    // A change to an icon we never saw added: it was added before the host
    // started, or while Explorer's taskbar was in front.
    let identity = (!known).then(|| identify(key.hwnd));

    let new = identity.is_some();
    let mut inner = tray.lock();
    let index = match inner.icons.iter().position(|i| i.key.matches(&key)) {
        Some(index) => index,
        None => {
            let (pid, name) = identity.unwrap_or_else(|| identify(key.hwnd));
            inner.icons.push(TrayIcon {
                key,
                pid,
                callback: 0,
                version: 0,
                tip: String::new(),
                name,
                hidden: false,
                image: None,
                image_stamp: 0,
            });
            inner.icons.len() - 1
        }
    };
    inner.stamps += 1;
    let stamp = inner.stamps;
    let icon = &mut inner.icons[index];
    if message == NIM_SETVERSION {
        icon.version = u32_at(b, VERSION_AT);
    }
    if flags & NIF_MESSAGE != 0 {
        icon.callback = u32_at(b, CALLBACK_AT);
    }
    if let Some(image) = image {
        icon.image = Some(Arc::new(image));
        icon.image_stamp = stamp;
    }
    if flags & NIF_TIP != 0 {
        icon.tip = text_at(b, TIP_AT, TIP_CHARS);
    }
    if flags & NIF_STATE != 0 && u32_at(b, STATE_MASK_AT) & NIS_HIDDEN != 0 {
        icon.hidden = u32_at(b, STATE_AT) & NIS_HIDDEN != 0;
    }
    if new {
        log!(
            "tray: + {} ({}){}{}",
            icon.name,
            icon.key.uid,
            if icon.image.is_none() { ", no picture yet" } else { "" },
            if message == NIM_ADD { "" } else { ", first seen changing" }
        );
    }
    drop(inner);
    tray.notify();
}

// Shell_NotifyIconGetRect: where is this icon on screen? Explorer would
// answer with a spot in its hidden taskbar, so we answer for icons we show.
// Message 1 asks for the top-left corner, 2 for the bottom-right.
fn icon_rect(b: &[u8]) -> Option<LRESULT> {
    if b.len() < 40 {
        return None;
    }
    let message = u32_at(b, 4);
    let key = Key {
        hwnd: handle_at(b, 16),
        uid: u32_at(b, 20),
        guid: guid_at(b, 24),
    };
    let tray = with_state(|s| {
        s.rect_queries += 1;
        if s.rect_queries <= LOGGED_RECT_QUERIES {
            log!(
                "tray: icon rect query {message} (signature {:#x}, {} bytes) for {key:?}",
                u32_at(b, 0),
                b.len()
            );
        }
        s.tray.clone()
    })?;
    let inner = tray.lock();
    inner.icons.iter().find(|i| i.key.matches(&key))?;
    let rect = inner
        .cells
        .iter()
        .find(|(k, _)| k.matches(&key))
        .map_or(inner.dock, |(_, r)| *r);
    let pack = |x: i32, y: i32| LRESULT(((x as u16 as u32) | ((y as u16 as u32) << 16)) as isize);
    match message {
        1 => Some(pack(rect.left, rect.top)),
        2 => Some(pack(rect.right, rect.bottom)),
        _ => None,
    }
}

fn explorer() -> Option<HWND> {
    let explorer = with_state(|s| s.explorer)?;
    if unsafe { IsWindow(Some(explorer)) }.as_bool() {
        return Some(explorer);
    }
    let explorer = taskbar::explorer_tray()?;
    with_state(|s| s.explorer = explorer);
    Some(explorer)
}

// Passes a message on to Explorer and returns its answer, or None if
// Explorer did not answer in time.
fn forward(msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    let explorer = explorer()?;
    unsafe {
        if !InSendMessage().as_bool() {
            let _ = PostMessageW(Some(explorer), msg, wparam, lparam);
            return Some(LRESULT(0));
        }
        let mut result = 0usize;
        let sent = SendMessageTimeoutW(
            explorer,
            msg,
            wparam,
            lparam,
            SMTO_ABORTIFHUNG,
            FORWARD_TIMEOUT_MS,
            Some(&mut result),
        );
        if sent.0 == 0 {
            log!("tray: Explorer did not take message {msg:#x}");
            return None;
        }
        Some(LRESULT(result as isize))
    }
}

fn note_copy_failure(what: &str) {
    let first = with_state(|s| {
        s.copy_failures += 1;
        s.copy_failures == 1
    });
    if first == Some(true) {
        log!("tray: could not copy an appbar message's data for Explorer ({what}); passing it on as it is");
    }
}

// An appbar message's shared data was made for the process that owns the
// taskbar window, which is now ours, so Explorer cannot open it. When the
// sender is the dock itself, it is not even shared memory but a block in our
// heap. Either way the data is opened here, a copy is made for Explorer,
// and Explorer's answer is copied back for the sender to read. None leaves
// the message to be passed on unchanged.
fn appbar(wparam: WPARAM, bytes: &[u8]) -> Option<LRESULT> {
    if bytes.len() != APPBAR_PAYLOAD {
        return None;
    }
    let shared = HANDLE(u64::from_le_bytes(bytes[SHARED_AT..SHARED_AT + 8].try_into().ok()?) as _);
    let me = unsafe { GetCurrentProcessId() };
    if shared.is_invalid() || u32_at(bytes, SHARED_PID_AT) != me {
        return None;
    }
    let explorer = explorer()?;
    let mut explorer_pid = 0;
    unsafe {
        GetWindowThreadProcessId(explorer, Some(&mut explorer_pid));
        let local = SHLockShared(shared, me);
        if local.is_null() {
            note_copy_failure("cannot open it");
            return None;
        }
        let answer = (|| {
            if *(local as *const u32) != APPBARDATA_SIZE {
                note_copy_failure("unknown size");
                return None;
            }
            let copy = SHAllocShared(Some(local), APPBARDATA_SIZE, explorer_pid);
            if copy.is_invalid() {
                note_copy_failure("cannot make a copy");
                return None;
            }
            let mut patched = bytes.to_vec();
            patched[SHARED_AT..SHARED_AT + 8].copy_from_slice(&(copy.0 as u64).to_le_bytes());
            patched[SHARED_PID_AT..SHARED_PID_AT + 4].copy_from_slice(&explorer_pid.to_le_bytes());
            let data = COPYDATASTRUCT {
                dwData: APPBAR,
                cbData: patched.len() as u32,
                lpData: patched.as_mut_ptr() as *mut c_void,
            };
            let mut result = 0usize;
            let sent = SendMessageTimeoutW(
                explorer,
                WM_COPYDATA,
                wparam,
                LPARAM(&data as *const _ as isize),
                SMTO_ABORTIFHUNG,
                FORWARD_TIMEOUT_MS,
                Some(&mut result),
            );
            // Explorer writes its answer into the copy.
            let answered = SHLockShared(copy, explorer_pid);
            if answered.is_null() {
                note_copy_failure("cannot read the answer");
            } else {
                std::ptr::copy_nonoverlapping(
                    answered as *const u8,
                    local as *mut u8,
                    APPBARDATA_SIZE as usize,
                );
                let _ = SHUnlockShared(answered);
            }
            let _ = SHFreeShared(copy, explorer_pid);
            if sent.0 == 0 {
                log!("tray: Explorer did not take an appbar message");
                return Some(LRESULT(0));
            }
            Some(LRESULT(result as isize))
        })();
        let _ = SHUnlockShared(local);
        answer
    }
}

// Forgets every icon and asks the apps for them again.
pub(super) fn resync(tray: &Tray) {
    tray.lock().icons.clear();
    tray.notify();
    broadcast_taskbar_created();
}

// Anyone may announce "TaskbarCreated", including us. Only a new Explorer
// window means Explorer restarted; it then starts with an empty tray, and the
// apps' answers may have gone to it instead of to us.
fn on_taskbar_created(me: HWND) {
    let Some(now) = taskbar::explorer_tray() else {
        return;
    };
    if with_state(|s| s.explorer) == Some(now) {
        return;
    }
    log!("tray host: Explorer restarted");
    let Some(tray) = with_state(|s| {
        s.explorer = now;
        s.tray.clone()
    }) else {
        return;
    };
    unsafe {
        let _ = SetWindowPos(
            me,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
    resync(&tray);
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_COPYDATA => {
                let data = &*(lparam.0 as *const COPYDATASTRUCT);
                let bytes: &[u8] = if data.lpData.is_null() {
                    &[]
                } else {
                    std::slice::from_raw_parts(data.lpData as *const u8, data.cbData as usize)
                };
                match data.dwData {
                    NOTIFY => {
                        if bytes.len() >= PAYLOAD && u32_at(bytes, 0) == SIGNATURE {
                            record(bytes);
                        }
                        // The app gets Explorer's answer; if Explorer is
                        // stuck, the icon is still ours to show.
                        forward(msg, wparam, lparam).unwrap_or(LRESULT(1))
                    }
                    ICON_RECT => icon_rect(bytes)
                        .or_else(|| forward(msg, wparam, lparam))
                        .unwrap_or(LRESULT(0)),
                    // Appbar messages, the dock's own among them.
                    APPBAR => {
                        let copied = appbar(wparam, bytes);
                        with_state(|s| s.appbar_messages[copied.is_none() as usize] += 1);
                        copied
                            .or_else(|| forward(msg, wparam, lparam))
                            .unwrap_or(LRESULT(0))
                    }
                    _ => forward(msg, wparam, lparam).unwrap_or(LRESULT(0)),
                }
            }
            m if m != 0 && m == SYNC.load(Ordering::Relaxed) => {
                // Every app re-sends its icons when it hears this, now to us.
                log!("tray host is up, asking apps for their icons");
                broadcast_taskbar_created();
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
            m if m == WM_COMMAND || (WM_USER..0x8000).contains(&m) => {
                forward(msg, wparam, lparam).unwrap_or(LRESULT(0))
            }
            m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
                on_taskbar_created(hwnd);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}
