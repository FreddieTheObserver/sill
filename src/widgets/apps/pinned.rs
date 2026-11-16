use std::{fs, path::Path, path::PathBuf};
use windows::{
    Win32::{
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ},
        UI::Shell::{IShellLinkW, PropertiesSystem::IPropertyStore, ShellLink},
    },
    core::{HSTRING, Interface},
};

use super::open_windows::{Identity, app_id_property};

// A shortcut the user pinned to the Windows taskbar.
pub struct Pinned {
    pub shortcut: String,
    pub identity: Identity,
}

// Classic apps only: Windows keeps these as .lnk files. Pinned Store apps
// live in an undocumented registry blob and are not picked up here, and the
// order is the order of pinning, not any later rearrangement.
pub fn load() -> Vec<Pinned> {
    let Some(appdata) = std::env::var_os("APPDATA") else {
        return Vec::new();
    };
    let folder = PathBuf::from(appdata)
        .join(r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar");
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut shortcuts: Vec<_> = entries
        .flatten()
        .filter(|e| {
            e.path()
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("lnk"))
        })
        .filter_map(|e| Some((e.metadata().ok()?.created().ok()?, e.path())))
        .collect();
    shortcuts.sort();
    shortcuts
        .into_iter()
        .filter_map(|(_, path)| unsafe { resolve(&path) })
        .collect()
}

unsafe fn resolve(shortcut: &Path) -> Option<Pinned> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistFile>()
            .ok()?
            .Load(&HSTRING::from(shortcut), STGM_READ)
            .ok()?;

        let mut target = [0u16; 1024];
        let _ = link.GetPath(&mut target, std::ptr::null_mut(), 0);
        let end = target.iter().position(|c| *c == 0).unwrap_or(0);
        let target = Some(String::from_utf16_lossy(&target[..end])).filter(|t| !t.is_empty());

        let app_id = link
            .cast::<IPropertyStore>()
            .ok()
            .and_then(|store| app_id_property(&store));
        let shortcut = shortcut.to_string_lossy().into_owned();
        Some(Pinned {
            identity: Identity {
                app_id,
                // Some installers make shortcuts with no readable target; the
                // shortcut file itself still has the right icon.
                path: target.or_else(|| Some(shortcut.clone())),
            },
            shortcut,
        })
    }
}
