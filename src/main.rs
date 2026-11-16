#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod appbar;
mod bar;
mod gfx;
mod glass;
mod icon_helper;
mod regwatch;
mod scene;
mod taskbar;
mod tray;
mod wallpaper;
mod widgets;

use std::{cell::RefCell, io::Write, mem::size_of, rc::Rc};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{LibraryLoader::GetModuleHandleW, Threading::CreateMutexW, WinRT::*},
        UI::{
            Controls::WM_MOUSELEAVE, HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*,
        },
    },
    core::*,
};

use appbar::{AppBar, Edge};
use widgets::{MenuItem, Signal};

// eprintln! panics when stderr is a pipe that has closed, which would take the
// whole dock down over a log line.
macro_rules! log {
    ($($arg:tt)*) => {{
        use std::io::Write;
        let _ = writeln!(std::io::stderr(), "[dock] {}", format_args!($($arg)*));
    }};
}
pub(crate) use log;

const USAGE: &str = "usage: dock-spike [--edge top|bottom] [--taskbar hide|autohide|keep] \
[--renderer software|gpu] [--run-for SECONDS] [--debug passthrough|clear] [--headless] [--log-views] [--no-tray]
       dock-spike --restore-taskbar";

const WM_APPBAR: u32 = WM_APP + 1;
// Posted by worker threads when results are ready to be picked up.
const WM_ICONS: u32 = WM_APP + 2;
// Posted by the wallpaper watch when the desktop settings were written to.
const WM_DESKTOP_CHANGED: u32 = WM_APP + 3;
// Posted by widgets' own callbacks; wParam is the Signal.
const WM_SIGNAL: u32 = WM_APP + 4;
const TIMER_QUIT: usize = 1;
const TIMER_WALLPAPER: usize = 3;
const TIMER_FULLSCREEN: usize = 4;
// A window may still be growing when the shell's fullscreen notice arrives,
// so the window in front is looked at again a little later.
const FULLSCREEN_RECHECK_MS: u32 = 300;
// Windows writes several values when the wallpaper changes; check once after.
const WALLPAPER_SETTLE_MS: u32 = 250;
// Signal N owns timer TIMER_SIGNAL_BASE + N. Opening an app or dragging a
// volume slider fires a burst of events; widgets update at most this often.
const TIMER_SIGNAL_BASE: usize = 50;
const SIGNAL_SETTLE_MS: u32 = 40;
// Widget N owns timer TIMER_WIDGET_BASE + N.
const TIMER_WIDGET_BASE: usize = 100;
// From winuser.h: the system has woken from sleep.
const PBT_APMRESUMEAUTOMATIC: usize = 0x12;
const MENU_QUIT: usize = 1;
// A widget's menu item N comes back from the menu as MENU_WIDGET_BASE + N.
const MENU_WIDGET_BASE: usize = 1000;

// From shellapi.h; these notification codes arrive in wParam of WM_APPBAR.
const ABN_POSCHANGED: usize = 1;
const ABN_FULLSCREENAPP: usize = 2;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum DebugView {
    None,
    Passthrough,
    Clear,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Renderer {
    Software,
    Gpu,
}

#[derive(Clone, Copy, Debug)]
struct Options {
    edge: Edge,
    taskbar: taskbar::Mode,
    renderer: Renderer,
    run_for: Option<u32>,
    debug: DebugView,
    // Runs everything but never shows the window or touches the taskbar.
    // For measuring and testing without disturbing the desktop.
    headless: bool,
    // Logs every widget's view when it changes, to check widgets headless.
    log_views: bool,
    // Leaves the tray icons to Explorer. Always so when headless, since the
    // tray can only have one host.
    tray: bool,
}

enum Command {
    Run(Options),
    Watchdog(u32),
    RestoreTaskbar,
    IconHelper(std::path::PathBuf),
}

fn parse_args(mut args: impl Iterator<Item = String>) -> std::result::Result<Command, String> {
    let mut opts = Options {
        edge: Edge::Bottom,
        taskbar: taskbar::Mode::Hide,
        renderer: Renderer::Software,
        run_for: None,
        debug: DebugView::None,
        headless: false,
        log_views: false,
        tray: true,
    };
    while let Some(flag) = args.next() {
        let mut value = || args.next().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--restore-taskbar" => return Ok(Command::RestoreTaskbar),
            "--icon-helper" => return Ok(Command::IconHelper(value()?.into())),
            "--headless" => opts.headless = true,
            "--log-views" => opts.log_views = true,
            "--no-tray" => opts.tray = false,
            "--watchdog" => {
                return value()?
                    .parse()
                    .map(Command::Watchdog)
                    .map_err(|_| "bad watchdog pid".to_string());
            }
            "--edge" => {
                opts.edge = match value()?.as_str() {
                    "top" => Edge::Top,
                    "bottom" => Edge::Bottom,
                    other => return Err(format!("unknown edge: {other}")),
                }
            }
            "--taskbar" => {
                opts.taskbar = match value()?.as_str() {
                    "hide" => taskbar::Mode::Hide,
                    "autohide" => taskbar::Mode::AutoHide,
                    "keep" => taskbar::Mode::Keep,
                    other => return Err(format!("unknown taskbar mode: {other}")),
                }
            }
            "--renderer" => {
                opts.renderer = match value()?.as_str() {
                    "software" => Renderer::Software,
                    "gpu" => Renderer::Gpu,
                    other => return Err(format!("unknown renderer: {other}")),
                }
            }
            "--run-for" => {
                opts.run_for = Some(
                    value()?
                        .parse()
                        .map_err(|_| "bad --run-for value".to_string())?,
                )
            }
            "--debug" => {
                opts.debug = match value()?.as_str() {
                    "passthrough" => DebugView::Passthrough,
                    "clear" => DebugView::Clear,
                    other => return Err(format!("unknown debug view: {other}")),
                }
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(Command::Run(opts))
}

struct App {
    hwnd: HWND,
    opts: Options,
    appbar: AppBar,
    taskbar: Option<taskbar::Guard>,
    scene: scene::Scene,
    tray: Option<tray::Tray>,
    tray_host: Option<tray::Host>,
    taskbar_created: u32,
    // Explorer's taskbar window when we registered. Any program may announce
    // "TaskbarCreated"; only a new window here means Explorer restarted.
    explorer_tray: isize,
    // The message Windows uses to tell us about window changes, or 0 when no
    // widget asked for them.
    shell_hook: u32,
    wallpaper_watch: Option<regwatch::RegistryWatch>,
    // Signals waiting on their settle timer, one bit per Signal.
    pending: u32,
    fullscreen: bool,
    window_rect: RECT,
    tracking_mouse: bool,
    // The window in front at the last mouse down, before anything could close.
    front_at_press: isize,
    stopped: bool,
}

fn explorer_tray() -> isize {
    taskbar::explorer_tray().map_or(0, |hwnd| hwnd.0 as isize)
}

// The class and rect of the window in front, for the log.
fn foreground_window() -> (String, RECT) {
    let mut rect = RECT::default();
    let mut class = [0u16; 128];
    unsafe {
        let window = GetForegroundWindow();
        let _ = GetWindowRect(window, &mut rect);
        let length = GetClassNameW(window, &mut class).max(0) as usize;
        (String::from_utf16_lossy(&class[..length]), rect)
    }
}

fn monitor_rect(hwnd: HWND) -> RECT {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let _ = GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY), &mut info);
    }
    info.rcMonitor
}

impl App {
    fn new(hwnd: HWND, opts: Options) -> Result<Self> {
        let dev = Rc::new(gfx::Devices::new(opts.renderer)?);
        let signals = bar::Notifier {
            hwnd: hwnd.0 as isize,
            message: WM_SIGNAL,
            param: 0,
        };
        let tray_changed = bar::Notifier {
            param: Signal::Tray as usize,
            ..signals
        };
        let tray = (opts.tray && !opts.headless).then(|| tray::Tray::new(tray_changed));
        let panel = tray.as_ref().and_then(|tray| {
            tray::panel::Panel::new(dev.clone(), hwnd, tray.clone(), tray_changed)
                .inspect_err(|e| log!("no tray panel: {e}"))
                .ok()
        });
        // Without a panel to show them, the icons stay with Explorer.
        let tray = tray.filter(|_| panel.is_some());
        Ok(Self {
            hwnd,
            opts,
            appbar: AppBar::new(hwnd, opts.edge),
            taskbar: None,
            scene: scene::Scene::new(
                hwnd,
                dev,
                opts.debug,
                opts.log_views,
                widgets::default_set(signals, panel),
                bar::Notifier {
                    hwnd: hwnd.0 as isize,
                    message: WM_ICONS,
                    param: 0,
                },
            )?,
            tray,
            tray_host: None,
            taskbar_created: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
            explorer_tray: 0,
            shell_hook: 0,
            wallpaper_watch: None,
            pending: 0,
            fullscreen: false,
            window_rect: RECT::default(),
            tracking_mouse: false,
            front_at_press: 0,
            stopped: false,
        })
    }

    fn start(&mut self) -> Result<()> {
        if !self.opts.headless {
            self.explorer_tray = explorer_tray();
            self.taskbar = taskbar::apply(self.opts.taskbar);
            self.appbar.register(WM_APPBAR);
        }
        // Started once the window can hear about the icons.
        if let Some(tray) = &self.tray {
            self.tray_host = tray::Host::start(tray);
        }
        self.reposition(true)?;
        if !self.opts.headless {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
        }
        self.scene.play_intro()?;
        self.arm_all();
        self.wallpaper_watch = wallpaper::watch(bar::Notifier {
            hwnd: self.hwnd.0 as isize,
            message: WM_DESKTOP_CHANGED,
            param: 0,
        });
        if self.wallpaper_watch.is_none() {
            log!("could not watch for wallpaper changes");
        }
        // Fullscreen tracking needs window activations too, so this is
        // registered whatever widgets are on the bar.
        unsafe {
            if RegisterShellHookWindow(self.hwnd).as_bool() {
                self.shell_hook = RegisterWindowMessageW(w!("SHELLHOOK"));
            }
        }
        if let Some(seconds) = self.opts.run_for {
            unsafe { SetTimer(Some(self.hwnd), TIMER_QUIT, seconds * 1000, None) };
        }
        // The shell only announces changes, so an app that was already
        // fullscreen when the dock started would otherwise sit under it.
        if !self.opts.headless {
            self.check_fullscreen();
        }
        Ok(())
    }

    // Each widget gets a one-shot timer that is set again after every wake,
    // so a widget can change its own pace (a clock switching to seconds).
    fn arm_widget(&self, index: usize) {
        let id = TIMER_WIDGET_BASE + index;
        unsafe {
            match self.scene.next_wake(index) {
                Some(wake) => {
                    let ms = (wake.after.as_millis() as u32).max(10);
                    if wake.precise {
                        SetTimer(Some(self.hwnd), id, ms, None);
                    } else {
                        // The tolerance lets Windows batch us with other timers.
                        SetCoalescableTimer(Some(self.hwnd), id, ms, None, (ms / 8).min(1000));
                    }
                }
                None => {
                    let _ = KillTimer(Some(self.hwnd), id);
                }
            }
        }
    }

    fn arm_all(&self) {
        for index in 0..self.scene.widget_count() {
            self.arm_widget(index);
        }
    }

    fn disarm_all(&self) {
        for index in 0..self.scene.widget_count() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_WIDGET_BASE + index);
            }
        }
    }

    fn refresh_widgets(&mut self) {
        self.scene
            .refresh_widgets()
            .unwrap_or_else(|e| log!("widget refresh failed: {e}"));
        self.arm_all();
    }

    // Runs the signal's widgets shortly, unless that is already planned. Only
    // the first event of a burst sets the timer, so a long burst still
    // updates the widgets as it goes.
    fn raise(&mut self, signal: Signal) {
        // Nothing runs behind a fullscreen app; leaving it refreshes everything.
        let bit = 1 << signal as u32;
        if self.fullscreen || self.pending & bit != 0 {
            return;
        }
        self.pending |= bit;
        unsafe {
            SetTimer(
                Some(self.hwnd),
                TIMER_SIGNAL_BASE + signal as usize,
                SIGNAL_SETTLE_MS,
                None,
            );
        }
    }

    fn cancel_signals(&mut self) {
        for signal in Signal::ALL {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_SIGNAL_BASE + signal as usize);
            }
        }
        self.pending = 0;
    }

    fn reposition(&mut self, force: bool) -> Result<()> {
        let monitor = monitor_rect(self.hwnd);
        let scale = unsafe { GetDpiForWindow(self.hwnd) } as f32 / 96.0;
        let thickness = ((scene::BAR_HEIGHT + 2.0 * scene::MARGIN) * scale).round() as i32;
        let rect = self.appbar.reserve(monitor, thickness);
        if !force && rect == self.window_rect {
            return Ok(());
        }
        self.window_rect = rect;
        log!("window {rect:?} on monitor {monitor:?}, scale {scale}");
        if let Some(tray) = &self.tray {
            tray.set_dock(rect);
        }
        if let Some(host) = &self.tray_host {
            host.follow(rect);
        }
        unsafe {
            SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOACTIVATE,
            )?;
        }
        self.scene.layout(rect, monitor, scale)
    }

    // Whether the window in front fills the dock's monitor, the test Windows
    // itself uses to hide the taskbar. The shell's own fullscreen notice is
    // not enough: it also fires when an invisible window of Explorer's gets
    // the focus as the taskbar hides.
    fn fullscreen_in_front(&self) -> bool {
        let monitor = monitor_rect(self.hwnd);
        let (class, rect) = foreground_window();
        let covers = rect.left <= monitor.left
            && rect.top <= monitor.top
            && rect.right >= monitor.right
            && rect.bottom >= monitor.bottom;
        // A maximized window's frame hangs past the edges, so it covers the
        // whole monitor whenever nothing reserves a strip, as for a moment
        // after the dock hides the taskbar. Fullscreen apps fit exactly.
        let overhangs = rect.left < monitor.left
            || rect.top < monitor.top
            || rect.right > monitor.right
            || rect.bottom > monitor.bottom;
        let framed_maximized = overhangs && unsafe { IsZoomed(GetForegroundWindow()) }.as_bool();
        // The desktop fills the monitor too, but it is not an app.
        !matches!(class.as_str(), "" | "Progman" | "WorkerW") && covers && !framed_maximized
    }

    fn check_fullscreen(&mut self) {
        let fullscreen = self.fullscreen_in_front();
        if fullscreen != self.fullscreen {
            self.set_fullscreen(fullscreen);
        }
    }

    // A fullscreen app owns the screen: get out of its way and stop all work.
    fn set_fullscreen(&mut self, fullscreen: bool) {
        let (class, rect) = foreground_window();
        log!(
            "fullscreen app {} (in front: {class} {rect:?})",
            if fullscreen { "entered" } else { "left" }
        );
        unsafe {
            let after = if fullscreen {
                HWND_BOTTOM
            } else {
                HWND_TOPMOST
            };
            let _ = SetWindowPos(
                self.hwnd,
                Some(after),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        self.fullscreen = fullscreen;
        if fullscreen {
            self.disarm_all();
            self.cancel_signals();
        } else {
            self.refresh_widgets();
        }
    }

    fn stop(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        // First, so the calls below go straight to Explorer.
        if let Some(mut host) = self.tray_host.take() {
            host.stop();
        }
        if self.shell_hook != 0 {
            unsafe {
                let _ = DeregisterShellHookWindow(self.hwnd);
            }
        }
        self.appbar.remove();
        if let Some(guard) = self.taskbar.take() {
            guard.restore();
        }
    }

    fn pick(&mut self, target: bar::Target, item: u32) {
        match self.scene.menu_pick(target, item) {
            Ok(index) => self.arm_widget(index),
            Err(e) => log!("menu pick failed: {e}"),
        }
    }

    fn handle(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_APPBAR => match wparam.0 {
                ABN_POSCHANGED => self
                    .reposition(false)
                    .unwrap_or_else(|e| log!("reposition failed: {e}")),
                ABN_FULLSCREENAPP => {
                    if (lparam.0 != 0) != self.fullscreen_in_front() {
                        let (class, rect) = foreground_window();
                        log!(
                            "shell says fullscreen={}, but in front is {class} {rect:?}",
                            lparam.0 != 0
                        );
                    }
                    self.check_fullscreen();
                    unsafe {
                        SetTimer(Some(self.hwnd), TIMER_FULLSCREEN, FULLSCREEN_RECHECK_MS, None);
                    }
                }
                _ => {}
            },
            WM_TIMER => match wparam.0 {
                TIMER_QUIT => unsafe {
                    let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                },
                TIMER_FULLSCREEN => {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), TIMER_FULLSCREEN);
                    }
                    self.check_fullscreen();
                }
                TIMER_WALLPAPER => {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), TIMER_WALLPAPER);
                    }
                    self.scene
                        .check_wallpaper()
                        .unwrap_or_else(|e| log!("wallpaper reload failed: {e}"));
                }
                id if (TIMER_SIGNAL_BASE..TIMER_SIGNAL_BASE + Signal::ALL.len())
                    .contains(&id) =>
                {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), id);
                    }
                    let signal = Signal::ALL[id - TIMER_SIGNAL_BASE];
                    self.pending &= !(1 << signal as u32);
                    self.scene
                        .signal(signal)
                        .unwrap_or_else(|e| log!("{signal:?} update failed: {e}"));
                }
                id if id >= TIMER_WIDGET_BASE => {
                    let index = id - TIMER_WIDGET_BASE;
                    self.scene
                        .wake_widget(index)
                        .unwrap_or_else(|e| log!("widget {index} failed: {e}"));
                    self.arm_widget(index);
                }
                _ => {}
            },
            WM_SIGNAL => {
                if let Some(signal) = Signal::ALL.get(wparam.0) {
                    self.raise(*signal);
                }
            }
            WM_DESKTOP_CHANGED => {
                if let Some(watch) = &self.wallpaper_watch {
                    watch.arm();
                }
                unsafe { SetTimer(Some(self.hwnd), TIMER_WALLPAPER, WALLPAPER_SETTLE_MS, None) };
            }
            // Programs that set the wallpaper the old way do announce it.
            WM_SETTINGCHANGE if wparam.0 == SPI_SETDESKWALLPAPER.0 as usize => unsafe {
                SetTimer(Some(self.hwnd), TIMER_WALLPAPER, WALLPAPER_SETTLE_MS, None);
            },
            WM_DISPLAYCHANGE | WM_DPICHANGED => {
                self.reposition(true)
                    .unwrap_or_else(|e| log!("reposition failed: {e}"));
            }
            WM_TIMECHANGE => self.refresh_widgets(),
            WM_POWERBROADCAST if wparam.0 == PBT_APMRESUMEAUTOMATIC => self.refresh_widgets(),
            WM_LBUTTONDOWN => {
                self.front_at_press = unsafe { GetForegroundWindow() }.0 as isize;
            }
            WM_LBUTTONUP => {
                let (x, y) = (
                    (lparam.0 & 0xFFFF) as i16 as i32,
                    ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
                );
                match self.scene.click(x, y, self.front_at_press) {
                    // A click can change how often the widget wants to wake.
                    Ok(Some(index)) => self.arm_widget(index),
                    Ok(None) => {}
                    Err(e) => log!("click failed: {e}"),
                }
            }
            WM_MOUSEMOVE => {
                if !self.tracking_mouse {
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: self.hwnd,
                        dwHoverTime: 0,
                    };
                    self.tracking_mouse = unsafe { TrackMouseEvent(&mut track) }.is_ok();
                }
                let point = (
                    (lparam.0 & 0xFFFF) as i16 as i32,
                    ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
                );
                let _ = self.scene.hover(Some(point));
            }
            WM_MOUSELEAVE => {
                self.tracking_mouse = false;
                let _ = self.scene.hover(None);
            }
            // Both wheels report up and right as positive.
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
                // Unlike clicks, the wheel reports screen coordinates.
                let mut point = POINT {
                    x: (lparam.0 & 0xFFFF) as i16 as i32,
                    y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
                };
                unsafe {
                    let _ = ScreenToClient(self.hwnd, &mut point);
                }
                self.scene
                    .scroll(point.x, point.y, delta as f32 / WHEEL_DELTA as f32)
                    .unwrap_or_else(|e| log!("scroll failed: {e}"));
            }
            WM_ENDSESSION if wparam.0 != 0 => self.stop(),
            WM_DESTROY => {
                self.stop();
                unsafe { PostQuitMessage(0) };
            }
            WM_ICONS => self
                .scene
                .icons_ready()
                .unwrap_or_else(|e| log!("icon update failed: {e}")),
            m if m == self.shell_hook && m != 0 => {
                // Created, destroyed, activated or replaced. The high bit only
                // marks a fullscreen activation. Title changes are ignored on
                // purpose: some apps retitle every second.
                match wparam.0 as u32 & 0x7FFF {
                    HSHELL_WINDOWACTIVATED => {
                        self.check_fullscreen();
                        self.raise(Signal::Windows);
                    }
                    HSHELL_WINDOWCREATED | HSHELL_WINDOWDESTROYED | HSHELL_WINDOWREPLACED => {
                        self.raise(Signal::Windows)
                    }
                    HSHELL_LANGUAGE => self.raise(Signal::Language),
                    _ => {}
                }
            }
            m if m == self.taskbar_created => {
                if self.opts.headless || self.stopped {
                    return Some(LRESULT(0));
                }
                let tray = explorer_tray();
                if tray == self.explorer_tray {
                    log!(
                        "TaskbarCreated without an Explorer restart, ignored (appbar registered: {})",
                        self.appbar.is_registered()
                    );
                    return Some(LRESULT(0));
                }
                log!("Explorer restarted");
                self.explorer_tray = tray;
                self.appbar.mark_unregistered();
                self.appbar.register(WM_APPBAR);
                if let Some(guard) = &mut self.taskbar {
                    guard.engage();
                }
                self.reposition(true)
                    .unwrap_or_else(|e| log!("reposition failed: {e}"));
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

// Shows a widget's right-click menu, or the dock's own when `items` is
// empty, and returns the widget's item that was picked.
fn show_menu(hwnd: HWND, items: &[MenuItem]) -> Option<u32> {
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        for item in items {
            let _ = match item {
                MenuItem::Action { id, text, checked } => AppendMenuW(
                    menu,
                    if *checked { MF_STRING | MF_CHECKED } else { MF_STRING },
                    MENU_WIDGET_BASE + *id as usize,
                    // A lone & would underline the next letter.
                    &HSTRING::from(text.replace('&', "&&")),
                ),
                MenuItem::Separator => AppendMenuW(menu, MF_SEPARATOR, 0, None),
            };
        }
        if items.is_empty() {
            let _ = AppendMenuW(menu, MF_STRING, MENU_QUIT, w!("Quit dock-spike"));
        }
        let mut cursor = POINT::default();
        let _ = GetCursorPos(&mut cursor);
        // Without this the menu does not close when you click elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let picked = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            cursor.x,
            cursor.y,
            None,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        match picked.0 as usize {
            0 => None,
            MENU_QUIT => {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                None
            }
            n => n.checked_sub(MENU_WIDGET_BASE).map(|item| item as u32),
        }
    }
}

// Right-click: the menu of whatever is under the pointer. The app is not
// borrowed while the menu is up, since the menu runs its own message loop
// and everything that arrives meanwhile must still reach the app.
unsafe fn right_click(hwnd: HWND, lparam: LPARAM) {
    unsafe {
        let (x, y) = (
            (lparam.0 & 0xFFFF) as i16 as i32,
            ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
        );
        let app = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<App>).as_ref();
        let request = app.and_then(|cell| cell.try_borrow().ok()?.scene.menu_at(x, y));
        let Some((target, items)) = request else {
            show_menu(hwnd, &[]);
            return;
        };
        let picked = show_menu(hwnd, &items);
        if let (Some(item), Some(cell)) = (picked, app)
            && let Ok(mut app) = cell.try_borrow_mut() {
                app.pick(target, item);
            }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        // These need no app state, and some arrive while a handler is already
        // running (SetWindowPos sends WM_WINDOWPOSCHANGED synchronously).
        match msg {
            // Setting the window region sends this too, with nothing moved;
            // only a real move, resize or restack concerns the shell.
            WM_WINDOWPOSCHANGED => {
                let flags = (*(lparam.0 as *const WINDOWPOS)).flags;
                let unmoved = SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER;
                if flags.0 & unmoved.0 != unmoved.0 {
                    appbar::notify_pos_changed(hwnd);
                }
            }
            WM_ACTIVATE => appbar::notify_activate(hwnd),
            WM_RBUTTONUP => {
                right_click(hwnd, lparam);
                return LRESULT(0);
            }
            _ => {}
        }

        let app = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<App>;
        if let Some(app) = app.as_ref() {
            match app.try_borrow_mut() {
                Ok(mut app) => {
                    if let Some(result) = app.handle(msg, wparam, lparam) {
                        return result;
                    }
                }
                // A notification that lands in the middle of another handler
                // is queued again so it is not lost.
                Err(_)
                    if msg == WM_APPBAR || msg == WM_SETTINGCHANGE || msg == WM_DISPLAYCHANGE =>
                {
                    let _ = PostMessageW(Some(hwnd), msg, wparam, lparam);
                    return LRESULT(0);
                }
                Err(_) => {}
            }
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

fn run(opts: Options) -> Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

        // A headless run touches nothing on the desktop, so it may run next
        // to a real dock. It must also leave that dock's saved taskbar state
        // alone, which is why every taskbar call below is skipped for it.
        let _instance_lock = if opts.headless {
            None
        } else {
            let lock = CreateMutexW(None, true, w!("Local\\dock-spike-single-instance"))?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                log!("already running");
                return Ok(());
            }
            Some(lock)
        };

        RoInitialize(RO_INIT_SINGLETHREADED)?;
        let _dispatcher = CreateDispatcherQueueController(DispatcherQueueOptions {
            dwSize: size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            apartmentType: DQTAT_COM_NONE,
        })?;

        // Left behind only if an earlier run and its watchdog both died.
        if !opts.headless && taskbar::restore_from_state_file() {
            log!("restored the taskbar after an unclean exit");
        }

        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = w!("DockSpikeWindow");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        });
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            class,
            w!("dock-spike"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance),
            None,
        )?;

        let app = Box::new(RefCell::new(App::new(hwnd, opts)?));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, &*app as *const RefCell<App> as isize);
        let started = app.borrow_mut().start();
        started?;

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(app);
        Ok(())
    }
}

fn main() {
    let command = parse_args(std::env::args().skip(1)).unwrap_or_else(|e| {
        let _ = writeln!(std::io::stderr(), "{e}\n{USAGE}");
        std::process::exit(2);
    });
    match command {
        Command::Watchdog(pid) => taskbar::run_watchdog(pid),
        Command::IconHelper(cache) => icon_helper::run(&cache),
        Command::RestoreTaskbar => {
            let found = taskbar::restore_from_state_file();
            let _ = writeln!(
                std::io::stdout(),
                "{}",
                if found {
                    "taskbar restored"
                } else {
                    "nothing to restore"
                }
            );
        }
        Command::Run(opts) => {
            if let Err(e) = run(opts) {
                log!("fatal: {e}");
                if !opts.headless {
                    taskbar::restore_from_state_file();
                }
                std::process::exit(1);
            }
        }
    }
}
