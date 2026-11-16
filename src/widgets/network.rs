use std::time::Duration;
use windows::{
    Networking::Connectivity::{
        NetworkConnectivityLevel, NetworkInformation, NetworkStatusChangedEventHandler,
    },
    Win32::{
        Foundation::HWND,
        UI::{
            Input::KeyboardAndMouse::*,
            WindowsAndMessaging::{GetClassNameW, GetForegroundWindow},
        },
    },
    core::w,
};

use super::{Click, Signal, Wake, Widget, launch};
use crate::bar::{
    Notifier,
    element::{Element, glyph},
};

const ICON: f32 = 16.0;
// Segoe Fluent Icons. The partial Wi-Fi icons are drawn over a faint full one.
const WIFI_FULL: char = '\u{E701}';
const WIFI_BARS: [char; 3] = ['\u{E872}', '\u{E873}', '\u{E874}'];
const WIFI_NO_INTERNET: char = '\u{EB63}';
const WIRED: char = '\u{E839}';
const WIRED_NO_INTERNET: char = '\u{EB56}';
const OFFLINE: char = '\u{F384}';
// Windows announces connects and disconnects but not signal changes.
const SIGNAL_CHECK: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, PartialEq)]
enum Link {
    Offline,
    // `bars` is 1 to 4.
    Wifi { bars: u8, internet: bool },
    Wired { internet: bool },
}

// The connection Windows uses, with Wi-Fi signal strength and a warning when
// there is no internet behind it. Click for the list of Wi-Fi networks.
//
// The network's name is left out on purpose: on Windows 11 24H2 and later,
// reading the Wi-Fi name counts as location use and would light the location
// indicator every time the dock looked.
pub struct Network {
    link: Link,
    token: Option<i64>,
}

impl Network {
    pub fn new(notifier: Notifier) -> Self {
        let handler = NetworkStatusChangedEventHandler::new(move |_| {
            notifier.notify();
            Ok(())
        });
        Self {
            link: Link::Offline,
            token: NetworkInformation::NetworkStatusChanged(&handler).ok(),
        }
    }
}

fn read() -> Link {
    // There is no internet profile when nothing reaches the internet, but a
    // network with only local access is still a connection worth showing.
    let profile = NetworkInformation::GetInternetConnectionProfile()
        .ok()
        .or_else(|| {
            NetworkInformation::GetConnectionProfiles()
                .ok()?
                .into_iter()
                .find(|p| {
                    p.GetNetworkConnectivityLevel()
                        .is_ok_and(|level| level != NetworkConnectivityLevel::None)
                })
        });
    let Some(profile) = profile else {
        return Link::Offline;
    };
    let level = profile
        .GetNetworkConnectivityLevel()
        .unwrap_or(NetworkConnectivityLevel::None);
    if level == NetworkConnectivityLevel::None {
        return Link::Offline;
    }
    let internet = level == NetworkConnectivityLevel::InternetAccess;
    if !profile.IsWlanConnectionProfile().unwrap_or(false) {
        return Link::Wired { internet };
    }
    // Windows reports 0 to 5 bars.
    let bars = match profile.GetSignalBars().and_then(|bars| bars.Value()) {
        Ok(0..=1) => 1,
        Ok(2) => 2,
        Ok(3) => 3,
        _ => 4,
    };
    Link::Wifi { bars, internet }
}

impl Widget for Network {
    fn update(&mut self) {
        self.link = read();
    }

    fn view(&self) -> Element {
        match self.link {
            Link::Offline => glyph(OFFLINE, ICON),
            Link::Wifi {
                internet: false, ..
            } => glyph(WIFI_NO_INTERNET, ICON),
            Link::Wifi { bars: 4, .. } => glyph(WIFI_FULL, ICON),
            Link::Wifi { bars, .. } => {
                glyph(WIFI_BARS[bars as usize - 1], ICON).under(WIFI_FULL)
            }
            Link::Wired { internet: true } => glyph(WIRED, ICON),
            Link::Wired { internet: false } => glyph(WIRED_NO_INTERNET, ICON),
        }
    }

    fn next_wake(&self) -> Option<Wake> {
        matches!(self.link, Link::Wifi { .. }).then(|| Wake::every(SIGNAL_CHECK))
    }

    fn listens(&self, signal: Signal) -> bool {
        signal == Signal::Network
    }

    // The network list opens inside Quick settings. The dock never takes the
    // focus, so clicking it leaves the panel open; a second click closes it,
    // as on the taskbar.
    fn on_click(&mut self, click: Click) {
        if is_quick_settings(HWND(click.front as _)) {
            close_quick_settings();
        } else {
            launch(w!("ms-availablenetworks:"));
        }
    }
}

fn is_quick_settings(window: HWND) -> bool {
    let mut class = [0u16; 32];
    let length = unsafe { GetClassNameW(window, &mut class) }.max(0) as usize;
    String::from_utf16_lossy(&class[..length]) == "ControlCenterWindow"
}

// Escape closes the panel. It is only sent while the panel is still in front,
// so it can never reach an app.
fn close_quick_settings() {
    if !is_quick_settings(unsafe { GetForegroundWindow() }) {
        return;
    }
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_ESCAPE,
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    unsafe {
        SendInput(
            &[key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)],
            size_of::<INPUT>() as i32,
        );
    }
}

impl Drop for Network {
    fn drop(&mut self) {
        if let Some(token) = self.token {
            let _ = NetworkInformation::RemoveNetworkStatusChanged(token);
        }
    }
}
