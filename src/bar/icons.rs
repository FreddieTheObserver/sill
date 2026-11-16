use std::{
    collections::HashMap,
    fs,
    io::Write,
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};
use windows::{
    Win32::{
        Graphics::{
            Direct2D::{Common::*, *},
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
        },
        System::Threading::CREATE_NO_WINDOW,
    },
    core::Result,
};

use super::{Notifier, element::IconSource};
use crate::{
    gfx::Devices,
    icon_helper::{self, Image},
    log,
};

const HELPER_TIMEOUT: Duration = Duration::from_secs(20);

type Key = (IconSource, u32);

// App icons. They come from a disk cache; anything missing is fetched by a
// short-lived helper process (see icon_helper.rs) and drawn as a placeholder
// until it lands, so the dock itself never loads the shell's icon machinery.
pub struct Icons {
    target: ID2D1RenderTarget,
    cache: PathBuf,
    // None means Windows has no icon for this app; we do not ask again.
    ready: HashMap<Key, Option<ID2D1Bitmap>>,
    // Missing from the cache, waiting for the next helper run.
    wanted: Vec<Key>,
    // What the helper is fetching right now. One helper runs at a time.
    fetching: Vec<Key>,
    notifier: Notifier,
}

fn cache_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("dock-spike").join("icons")
}

// The executable's modification time is part of the name, so an app update
// that changes the icon is picked up without any cache bookkeeping.
fn file_name(key: &Key) -> String {
    let (source, pixels) = key;
    let stamp = source
        .path
        .as_ref()
        .and_then(|p| fs::metadata(p).ok()?.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    let identity = format!(
        "{}\0{}\0{stamp}\0{pixels}",
        source.app_id.as_deref().unwrap_or(""),
        source.path.as_deref().unwrap_or("").to_lowercase(),
    );
    // FNV-1a: stable across runs, unlike the standard library's hasher.
    let hash = identity.bytes().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100000001b3)
    });
    format!("{hash:016x}.icon")
}

impl Icons {
    pub fn new(dev: &Devices, notifier: Notifier) -> Self {
        let target: &ID2D1RenderTarget = &dev.d2d;
        Self {
            target: target.clone(),
            cache: cache_dir(),
            ready: HashMap::new(),
            wanted: Vec::new(),
            fetching: Vec::new(),
            notifier,
        }
    }

    pub fn get(&mut self, source: &IconSource, pixels: u32) -> Option<ID2D1Bitmap> {
        let key = (source.clone(), pixels);
        if let Some(found) = self.ready.get(&key) {
            return found.clone();
        }
        match self.read(&key) {
            Some(icon) => {
                self.ready.insert(key, icon.clone());
                icon
            }
            None => {
                if !self.wanted.contains(&key) && !self.fetching.contains(&key) {
                    self.wanted.push(key);
                }
                None
            }
        }
    }

    // Outer None: not in the cache. Inner None: cached as "has no icon".
    fn read(&self, key: &Key) -> Option<Option<ID2D1Bitmap>> {
        let bytes = fs::read(self.cache.join(file_name(key))).ok()?;
        Some(
            icon_helper::decode(&bytes)
                .and_then(|image| unsafe { self.create_bitmap(&image) }.ok()),
        )
    }

    unsafe fn create_bitmap(&self, image: &Image) -> Result<ID2D1Bitmap> {
        unsafe {
            self.target.CreateBitmap(
                D2D_SIZE_U {
                    width: image.width,
                    height: image.height,
                },
                Some(image.pixels.as_ptr() as _),
                image.width * 4,
                &D2D1_BITMAP_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                },
            )
        }
    }

    // Starts a helper for everything requested since the last one, unless one
    // is still running; its results trigger the next round.
    pub fn flush(&mut self) {
        if self.wanted.is_empty() || !self.fetching.is_empty() {
            return;
        }
        self.fetching = std::mem::take(&mut self.wanted);
        log!("fetching {} icons with the helper", self.fetching.len());
        let requests: String = self
            .fetching
            .iter()
            .map(|key| {
                icon_helper::request_line(
                    &file_name(key),
                    key.1,
                    key.0.app_id.as_deref(),
                    key.0.path.as_deref(),
                )
            })
            .collect();
        let (cache, notifier) = (self.cache.clone(), self.notifier);
        thread::spawn(move || {
            run_helper(cache, requests);
            notifier.notify();
        });
    }

    // Called when the helper has finished. Returns true if anything changed.
    pub fn collect(&mut self) -> bool {
        let fetched = std::mem::take(&mut self.fetching);
        for key in &fetched {
            // An app the helper could not produce is not asked for again
            // until the dock restarts.
            let icon = self.read(key).flatten();
            self.ready.insert(key.clone(), icon);
        }
        self.flush();
        !fetched.is_empty()
    }
}

fn run_helper(cache: PathBuf, requests: String) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let spawned = Command::new(exe)
        .arg("--icon-helper")
        .arg(&cache)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn();
    let mut helper = match spawned {
        Ok(helper) => helper,
        Err(e) => {
            log!("could not start the icon helper: {e}");
            return;
        }
    };
    if let Some(mut stdin) = helper.stdin.take() {
        let _ = stdin.write_all(requests.as_bytes());
    }
    // A shell extension can hang; never wait on it forever.
    let started = Instant::now();
    loop {
        match helper.try_wait() {
            Ok(None) if started.elapsed() < HELPER_TIMEOUT => {
                thread::sleep(Duration::from_millis(40));
            }
            Ok(None) => {
                log!("icon helper timed out");
                let _ = helper.kill();
                let _ = helper.wait();
                return;
            }
            _ => return,
        }
    }
}
