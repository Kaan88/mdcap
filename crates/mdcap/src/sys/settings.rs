use std::{io, path::Path};

use mdcap_model::settings::Settings;
use mdcap_settings::{Loaded, Reload, Store, Watcher};
use windows::Win32::{
    Foundation::{HANDLE, WAIT_OBJECT_0},
    System::Threading::WaitForSingleObject,
};

use super::{backup_path, registry};
use crate::takeover::Val;

#[derive(Default)]
pub(super) struct Subscription {
    store: Option<Store>,
    watcher: Option<Watcher>,
    reload: Option<Reload>,
    due: Option<u64>,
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
            due: None,
        }
    }

    pub(super) fn handles(&self) -> impl Iterator<Item = HANDLE> {
        self.watcher
            .iter()
            .map(|w| HANDLE(w.raw_handle() as *mut _))
            .chain(self.reload.iter().map(|r| HANDLE(r.raw_handle() as *mut _)))
    }

    pub(super) fn deadline(&self) -> Option<u64> {
        self.due.filter(|_| self.reload.is_none())
    }

    pub(super) fn poll(&mut self, mut log: impl FnMut(&str)) -> Option<io::Result<Loaded>> {
        if let Some(watcher) = &self.watcher {
            match watcher.wait(0).and_then(|signalled| {
                if signalled {
                    watcher.rearm()?;
                }
                Ok(signalled)
            }) {
                Ok(true) => self.due = Some(super::now_ms() + 120),
                Ok(false) => {}
                Err(error) => {
                    self.watcher = None;
                    self.due = Some(super::now_ms() + 120);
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
            let result = self.reload.take().unwrap().finish();
            self.due.is_none().then_some(result)
        } else {
            None
        };
        if self.reload.is_none()
            && self.due.is_some_and(|due| due <= super::now_ms())
            && let Some(store) = &self.store
        {
            self.due = None;
            match super::reload_settings_for_resident(store) {
                Ok(reload) => self.reload = Some(reload),
                Err(error) => log(&format!("settings reload: {error}")),
            }
        }
        loaded
    }
}

pub(super) fn startup(enabled: bool, executable: &Path, require_file: bool) -> Result<(), String> {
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
    registry::with_profile_lock(|| {
        let loaded = Store::per_user()
            .and_then(|store| store.load())
            .map_err(|e| e.to_string())?;
        if require_file && !loaded.present()
            || !loaded.trusted("start_with_windows")
            || loaded.settings.start_with_windows != enabled
        {
            return Ok(());
        }
        let current = registry::read(KEY, NAME)?;
        if current != desired {
            if !matches!(current, Val::Absent)
                && !matches!(&current, Val::Sz(value) if value.trim_matches('"').eq_ignore_ascii_case(executable))
            {
                return Err(
                    "The mdcap Run value was changed outside mdcap; kept its current value".into(),
                );
            }
            registry::write(KEY, NAME, &desired)?;
        }
        Ok(())
    })
}

pub(super) fn takeover(
    settings: &Settings,
    explicit: bool,
    require_file: bool,
) -> Result<bool, String> {
    registry::with_profile_lock(|| {
        let loaded = Store::per_user()
            .and_then(|store| store.load())
            .map_err(|e| e.to_string())?;
        if require_file && !loaded.present()
            || !loaded.trusted("windows_key_takeover")
            || loaded.settings.windows_key_takeover != settings.windows_key_takeover
        {
            return Ok(false);
        }
        registry::reconcile(&backup_path(), settings.windows_key_takeover, explicit)
            .map(|lines| !lines.is_empty())
    })
}

pub(super) fn windows_capture_key(key: mdcap_model::keytable::Key) -> bool {
    use mdcap_model::keytable::KeyCode;
    if key.ctrl || key.alt {
        return false;
    }
    (!key.win && !key.shift && key.code == KeyCode::PrintScreen)
        || (key.win && key.shift && matches!(key.code, KeyCode::S | KeyCode::R))
}

pub(super) fn change_takeover(enabled: bool, persist: bool) -> Result<Vec<String>, String> {
    registry::with_profile_lock(|| {
        let result = registry::reconcile(&backup_path(), enabled, true);
        if persist && (!enabled || result.is_ok()) {
            Store::per_user()
                .and_then(|store| {
                    store.update_resetting(&["windows_key_takeover"], |settings| {
                        settings.windows_key_takeover = enabled
                    })
                })
                .map_err(|error| format!("Could not save the Windows key preference: {error}"))?;
        }
        result
    })
}

pub(super) fn retry_takeover() -> Result<(), String> {
    registry::with_profile_lock(|| {
        let loaded = Store::per_user()
            .and_then(|store| store.load())
            .map_err(|error| error.to_string())?;
        if !loaded.trusted("windows_key_takeover") {
            return Err("Windows key settings could not be verified".into());
        }
        registry::reconcile(&backup_path(), loaded.settings.windows_key_takeover, true).map(|_| ())
    })
}

pub(super) fn uninstall_windows_settings(executable: &Path) -> Result<Vec<String>, String> {
    registry::with_profile_lock(|| {
        let mut actions = if backup_path()
            .try_exists()
            .map_err(|error| error.to_string())?
        {
            registry::reconcile(&backup_path(), false, true)?
        } else {
            Vec::new()
        };
        let key = r"Software\Microsoft\Windows\CurrentVersion\Run";
        let path = executable
            .to_str()
            .ok_or("Invalid startup executable path")?;
        if let Val::Sz(command) = registry::read(key, "mdcap")?
            && command.trim_matches('"').eq_ignore_ascii_case(path)
        {
            registry::write(key, "mdcap", &Val::Absent)?;
            actions.push("Removed this installation's Run entry".into());
        }
        Ok(actions)
    })
}
