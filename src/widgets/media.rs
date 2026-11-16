use std::{
    sync::{Arc, Mutex, mpsc},
    thread,
};
use windows::{
    Foundation::TypedEventHandler,
    Media::Control::*,
    Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
    core::{IUnknown, Interface, Result},
};

use super::{Click, Signal, Wake, Widget};
use crate::bar::{
    Notifier,
    element::{Element, Tone, button, glyph, label, nothing, row, text, value},
};

const ICON: f32 = 14.0;
const CELL: (f32, f32) = (28.0, 32.0);
const TITLE_LIMIT: f32 = 280.0;
// Segoe Fluent Icons.
const PREVIOUS: char = '\u{E892}';
const PLAY: char = '\u{E768}';
const PAUSE: char = '\u{E769}';
const NEXT: char = '\u{E893}';

const BUTTON_PREVIOUS: u32 = 0;
const BUTTON_TOGGLE: u32 = 1;
const BUTTON_NEXT: u32 = 2;

#[derive(Clone, PartialEq)]
struct Track {
    title: String,
    artist: String,
    playing: bool,
    can_previous: bool,
    can_next: bool,
}

enum Job {
    Refresh,
    Press(u32),
    Stop,
}

// What is playing in whichever app Windows considers current (a browser tab,
// Spotify, a video player), with previous, play/pause and next buttons.
// Hidden when nothing is playing or paused.
pub struct Media {
    latest: Arc<Mutex<Option<Track>>>,
    shown: Option<Track>,
    jobs: mpsc::Sender<Job>,
}

impl Media {
    pub fn new(notifier: Notifier) -> Self {
        let latest = Arc::new(Mutex::new(None));
        let (jobs, inbox) = mpsc::channel();
        let worker = Worker {
            latest: latest.clone(),
            notifier,
            jobs: jobs.clone(),
        };
        // The media session API is asynchronous throughout, so it lives on its
        // own thread and the bar only ever reads the latest result.
        let _ = thread::Builder::new()
            .name("media".into())
            .stack_size(256 * 1024)
            .spawn(move || worker.run(inbox));
        Self {
            latest,
            shown: None,
            jobs,
        }
    }
}

impl Widget for Media {
    fn update(&mut self) {
        if let Ok(latest) = self.latest.lock() {
            self.shown = latest.clone();
        }
    }

    fn view(&self) -> Element {
        let Some(track) = &self.shown else {
            return nothing();
        };
        let control = |id, code, enabled: bool| {
            let tone = if enabled { Tone::Bright } else { Tone::Dim };
            button(id, CELL.0, CELL.1, glyph(code, ICON).tone(tone))
        };
        let mut title = vec![value(track.title.clone())];
        if !track.artist.is_empty() {
            title.push(label(format!("   {}", track.artist)));
        }
        row(
            6.0,
            [
                row(
                    0.0,
                    [
                        control(BUTTON_PREVIOUS, PREVIOUS, track.can_previous),
                        control(BUTTON_TOGGLE, if track.playing { PAUSE } else { PLAY }, true),
                        control(BUTTON_NEXT, NEXT, track.can_next),
                    ],
                ),
                text(title).limit(TITLE_LIMIT),
            ],
        )
    }

    fn next_wake(&self) -> Option<Wake> {
        None
    }

    fn listens(&self, signal: Signal) -> bool {
        signal == Signal::Media
    }

    fn on_click(&mut self, click: Click) {
        let _ = self.jobs.send(Job::Press(click.target));
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        let _ = self.jobs.send(Job::Stop);
    }
}

struct Worker {
    latest: Arc<Mutex<Option<Track>>>,
    notifier: Notifier,
    // Event handlers send here to wake the worker.
    jobs: mpsc::Sender<Job>,
}

// The session being followed, with its event registrations.
struct Followed {
    session: GlobalSystemMediaTransportControlsSession,
    identity: usize,
    properties_token: i64,
    playback_token: i64,
}

fn identity(session: &GlobalSystemMediaTransportControlsSession) -> Option<usize> {
    Some(session.cast::<IUnknown>().ok()?.as_raw() as usize)
}

fn unfollow(followed: Followed) {
    let _ = followed
        .session
        .RemoveMediaPropertiesChanged(followed.properties_token);
    let _ = followed
        .session
        .RemovePlaybackInfoChanged(followed.playback_token);
}

fn read(session: &GlobalSystemMediaTransportControlsSession) -> Result<Track> {
    let properties = session.TryGetMediaPropertiesAsync()?.join()?;
    let playback = session.GetPlaybackInfo()?;
    let controls = playback.Controls()?;
    Ok(Track {
        title: properties.Title()?.to_string_lossy(),
        artist: properties.Artist()?.to_string_lossy(),
        playing: playback.PlaybackStatus()?
            == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing,
        can_previous: controls.IsPreviousEnabled()?,
        can_next: controls.IsNextEnabled()?,
    })
}

impl Worker {
    fn run(self, inbox: mpsc::Receiver<Job>) {
        if unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_err() {
            return;
        }
        if let Ok(manager) =
            GlobalSystemMediaTransportControlsSessionManager::RequestAsync().and_then(|op| op.join())
        {
            self.serve(&manager, inbox);
        }
        unsafe { RoUninitialize() };
    }

    fn refresh_handler<S, A>(&self) -> TypedEventHandler<S, A>
    where
        S: windows::core::RuntimeType + 'static,
        A: windows::core::RuntimeType + 'static,
    {
        let jobs = self.jobs.clone();
        TypedEventHandler::new(move |_, _| {
            let _ = jobs.send(Job::Refresh);
            Ok(())
        })
    }

    fn serve(&self, manager: &GlobalSystemMediaTransportControlsSessionManager, inbox: mpsc::Receiver<Job>) {
        let current_token = manager
            .CurrentSessionChanged(&self.refresh_handler())
            .ok();
        let mut followed: Option<Followed> = None;
        let mut job = Job::Refresh;
        loop {
            match job {
                Job::Stop => break,
                Job::Press(button) => {
                    if let Some(followed) = &followed {
                        press(&followed.session, button);
                    }
                }
                Job::Refresh => {}
            }
            followed = self.follow(manager, followed);
            let track = followed
                .as_ref()
                .and_then(|f| read(&f.session).ok())
                .filter(|track| !track.title.is_empty());
            self.publish(track);
            job = match inbox.recv() {
                Ok(job) => job,
                Err(_) => break,
            };
        }
        if let Some(followed) = followed {
            unfollow(followed);
        }
        if let Some(token) = current_token {
            let _ = manager.RemoveCurrentSessionChanged(token);
        }
    }

    // Moves the event registrations over when the current session changes.
    fn follow(
        &self,
        manager: &GlobalSystemMediaTransportControlsSessionManager,
        followed: Option<Followed>,
    ) -> Option<Followed> {
        let session = manager.GetCurrentSession().ok();
        let current = session.as_ref().and_then(identity);
        if let Some(f) = &followed
            && current == Some(f.identity)
        {
            return followed;
        }
        if let Some(old) = followed {
            unfollow(old);
        }
        let session = session?;
        let properties_token = session
            .MediaPropertiesChanged(&self.refresh_handler())
            .ok()?;
        let playback_token = session
            .PlaybackInfoChanged(&self.refresh_handler())
            .ok()?;
        Some(Followed {
            identity: current?,
            session,
            properties_token,
            playback_token,
        })
    }

    fn publish(&self, track: Option<Track>) {
        let Ok(mut latest) = self.latest.lock() else {
            return;
        };
        if *latest != track {
            *latest = track;
            drop(latest);
            self.notifier.notify();
        }
    }
}

fn press(session: &GlobalSystemMediaTransportControlsSession, button: u32) {
    let operation = match button {
        BUTTON_PREVIOUS => session.TrySkipPreviousAsync(),
        BUTTON_TOGGLE => session.TryTogglePlayPauseAsync(),
        BUTTON_NEXT => session.TrySkipNextAsync(),
        _ => return,
    };
    let _ = operation.and_then(|op| op.join());
}
