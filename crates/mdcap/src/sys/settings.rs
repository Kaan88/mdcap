use std::{io, path::Path};

use mdcap_model::settings::Settings;
use mdcap_settings::{Loaded, Reload, Store, Watcher};
use windows::Win32::{
    Foundation::{HANDLE, WAIT_OBJECT_0},
    System::Threading::WaitForSingleObject,
};

use super::{backup_path, registry};
use crate::takeover::{self, Val};

#[derive(Default)]
pub(super) struct Subscription {
    store: Option<Store>,
    watcher: Option<Watcher>,
    reload: Option<Reload>,
    changed: bool,
}

impl Subscription {
    pub(super) fn start(store: io::Result<Store>, mut log: impl FnMut(&str)) -> Self {
        let store = match store {
            Ok(store) => store,
            Err(error) => {
                log(&format!("settings: {error}"));
                return Self::default();
            }
        };
        let (watcher, reload) = match store.subscribe() {
            Ok((watcher, reload)) => (Some(watcher), Some(reload)),
            Err(error) => {
                log(&format!("settings subscription: {error}"));
                (None, super::reload_settings_for_resident(&store).ok())
            }
        };
        Self {
            store: Some(store),
            watcher,
            reload,
            changed: false,
        }
    }

    pub(super) fn handles(&self) -> impl Iterator<Item = HANDLE> {
        self.watcher
            .iter()
            .map(|w| HANDLE(w.raw_handle() as *mut _))
            .chain(self.reload.iter().map(|r| HANDLE(r.raw_handle() as *mut _)))
    }

    pub(super) fn poll(&mut self, mut log: impl FnMut(&str)) -> Option<io::Result<Loaded>> {
        if let Some(watcher) = &self.watcher {
            match watcher.wait(0).and_then(|signalled| {
                if signalled {
                    watcher.rearm()?;
                }
                Ok(signalled)
            }) {
                Ok(signalled) => self.changed |= signalled,
                Err(error) => {
                    self.watcher = None;
                    self.changed = true;
                    log(&format!("settings watcher: {error}"));
                }
            }
        }
        let loaded = if self.reload.as_ref().is_some_and(|reload| {
            // SAFETY: the reload owns this thread handle until after the wait.
            unsafe {
                WaitForSingleObject(HANDLE(reload.raw_handle() as *mut _), 0) == WAIT_OBJECT_0
            }
        }) {
            Some(self.reload.take().unwrap().finish())
        } else {
            None
        };
        if self.reload.is_none()
            && std::mem::take(&mut self.changed)
            && let Some(store) = &self.store
        {
            match super::reload_settings_for_resident(store) {
                Ok(reload) => self.reload = Some(reload),
                Err(error) => log(&format!("settings reload: {error}")),
            }
        }
        loaded
    }
}

pub(super) fn startup(enabled: bool, executable: &Path) -> Result<(), String> {
    const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const NAME: &str = "mdcap";
    let executable = executable
        .to_str()
        .ok_or("Invalid startup executable path")?;
    let desired = if enabled {
        Val::Sz(format!("\"{executable}\""))
    } else {
        Val::Absent
    };
    if registry::read(KEY, NAME).ok().as_ref() != Some(&desired) {
        registry::write(KEY, NAME, &desired)?;
    }
    Ok(())
}

pub(super) fn takeover(settings: &Settings) -> Result<bool, String> {
    let path = backup_path();
    if !settings.windows_key_takeover {
        return if path.exists() {
            registry::restore(&path).map(|_| true)
        } else {
            Ok(false)
        };
    }
    let current = registry::current();
    let changes = takeover::changes();
    if changes.iter().zip(&current).all(|(change, value)| {
        value
            .as_ref()
            .is_ok_and(|value| registry::takeover_matches(change, value))
    }) {
        return Ok(false);
    }
    if !path.exists() {
        registry::apply(&path)?;
    } else {
        // Recover a partial apply only while the values are still ours or match our backup.
        let saved = registry::saved(&path)?;
        for (change, value) in changes.iter().zip(current) {
            if value
                .as_ref()
                .is_ok_and(|value| registry::takeover_matches(change, value))
            {
                continue;
            }
            let original = saved.iter().find(|item| {
                item.key == change.key
                    && item.value == change.value
                    && value.as_ref().ok() == Some(&item.old)
            });
            if original.is_none() {
                return Err(format!("{} changed outside mdcap", change.value));
            }
            let desired = registry::desired_takeover(change, original.map(|item| &item.old));
            registry::write(change.key, change.value, &desired)?;
        }
    }
    if changes
        .iter()
        .zip(registry::current())
        .all(|(change, value)| {
            value
                .as_ref()
                .is_ok_and(|value| registry::takeover_matches(change, value))
        })
    {
        Ok(true)
    } else {
        Err("Windows key settings did not verify".into())
    }
}

pub(super) fn windows_capture_key(key: mdcap_model::keytable::Key) -> bool {
    use mdcap_model::keytable::KeyCode;
    if key.ctrl || key.alt {
        return false;
    }
    (!key.win && !key.shift && key.code == KeyCode::PrintScreen)
        || (key.win && key.shift && matches!(key.code, KeyCode::S | KeyCode::R))
}

pub(super) fn persist_takeover(
    result: Result<Vec<String>, String>,
    enabled: bool,
) -> Result<Vec<String>, String> {
    let lines = result?;
    Store::per_user()
        .and_then(|store| store.update(|settings| settings.windows_key_takeover = enabled))
        .map_err(|error| {
            format!("Windows keys changed, but the preference could not be saved: {error}")
        })?;
    Ok(lines)
}
