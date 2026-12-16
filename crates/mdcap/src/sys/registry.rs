//! The system edge of the journalled Windows settings: reading and writing values under
//! `HKEY_CURRENT_USER`, the journal files, the mutex that serialises mdcap's processes, and
//! restarting Explorer.
//!
//! What may be written, and when, is decided by [`crate::owned`] alone; nothing here chooses
//! a value. None of it runs on the resident's message thread ([`super::settings`]).

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, REG_DWORD, REG_SZ, REG_VALUE_TYPE, RegCloseKey,
    RegDeleteKeyValueW, RegOpenKeyExW, RegQueryValueExW, RegSetKeyValueW,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};
use windows::core::PCWSTR;

use super::{Owned, wide};
use crate::takeover::{self, Val};

/// The value now, under `HKEY_CURRENT_USER`: absent, or why it could not be read
/// ([`takeover::classify`] decides).
pub fn read(key: &str, value: &str) -> Result<Val, takeover::Unreadable> {
    let (k, v) = (wide(key), wide(value));
    let mut kind = REG_VALUE_TYPE(0);
    let mut buf = [0u8; 1024];
    let mut size = buf.len() as u32;
    // SAFETY: query the raw bytes without expanding strings or adding a terminator.
    let status = unsafe {
        let mut handle = HKEY::default();
        let opened = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(k.as_ptr()),
            None,
            KEY_QUERY_VALUE,
            &mut handle,
        );
        if opened != ERROR_SUCCESS {
            opened
        } else {
            let status = RegQueryValueExW(
                handle,
                PCWSTR(v.as_ptr()),
                None,
                Some(&mut kind),
                Some(buf.as_mut_ptr()),
                Some(&mut size),
            );
            let _ = RegCloseKey(handle);
            status
        }
    };
    let data = &buf[..(size as usize).min(buf.len())];
    let value = takeover::classify(status.0, kind.0, data)?;
    if let Val::Sz(text) = &value {
        let canonical: Vec<u8> = wide(text).into_iter().flat_map(u16::to_le_bytes).collect();
        if text.contains('\0') || data != canonical || text.contains(['\r', '\n', '\t']) {
            return Err("REG_SZ cannot be backed up byte for byte".into());
        }
    }
    Ok(value)
}

/// Set (or, for [`Val::Absent`], delete) a value under `HKEY_CURRENT_USER`.
pub fn write(key: &str, value: &str, v: &Val) -> Result<(), String> {
    let (k, n) = (wide(key), wide(value));
    // SAFETY: the data pointers and lengths describe buffers we own for the call.
    let r = unsafe {
        match v {
            Val::Absent => {
                let r =
                    RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(n.as_ptr()));
                if r == ERROR_FILE_NOT_FOUND {
                    ERROR_SUCCESS
                } else {
                    r
                }
            }
            Val::Dword(d) => RegSetKeyValueW(
                HKEY_CURRENT_USER,
                PCWSTR(k.as_ptr()),
                PCWSTR(n.as_ptr()),
                REG_DWORD.0,
                Some((d as *const u32).cast()),
                4,
            ),
            Val::Sz(s) => {
                let w = wide(s);
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    PCWSTR(k.as_ptr()),
                    PCWSTR(n.as_ptr()),
                    REG_SZ.0,
                    Some(w.as_ptr().cast()),
                    (w.len() * 2) as u32,
                )
            }
        }
    };
    if r == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!("error {}", r.0))
    }
}

/// The values of the takeover's changes now.
pub fn current() -> Vec<Result<Val, takeover::Unreadable>> {
    takeover::changes()
        .iter()
        .map(|c| read(c.key, c.value))
        .collect()
}

/// How long a worker waits for another mdcap process that is changing the Windows settings.
pub const PROFILE_WAIT_MS: u32 = 2_000;

/// Run `work` holding the mutex every mdcap process of this user takes before it reads or
/// changes the journalled Windows settings. The wait is bounded and the system releases the
/// mutex when its holder ends, so a suspended or killed holder costs a retry, never a hang.
/// Never called on the resident's message thread.
pub(super) fn with_profile_lock<T>(work: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    use windows::Win32::{
        Foundation::{WAIT_ABANDONED, WAIT_OBJECT_0},
        System::Threading::{CreateMutexW, WaitForSingleObject},
    };
    let sid = mdcap_recorder_ipc::current_user_sid().map_err(|error| error.to_string())?;
    let name = wide(&format!("Global\\mdcap-windows-settings-{sid}"));
    // SAFETY: the UTF-16 name is terminated and the handle is owned.
    let mutex = Owned(
        unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) }.map_err(|e| e.to_string())?,
    );
    // An abandoned mutex is taken over: the journal says how far its last holder got.
    match unsafe { WaitForSingleObject(mutex.raw(), PROFILE_WAIT_MS) } {
        WAIT_OBJECT_0 | WAIT_ABANDONED => {}
        _ => return Err("Windows settings are busy in another mdcap process".into()),
    }
    struct Release(Owned);
    impl Drop for Release {
        fn drop(&mut self) {
            // SAFETY: the acquiring thread releases its own mutex.
            unsafe {
                let _ = windows::Win32::System::Threading::ReleaseMutex(self.0.raw());
            }
        }
    }
    let _held = Release(mutex);
    work()
}

/// `HKEY_CURRENT_USER`, for [`crate::owned`].
pub struct Hkcu;

impl crate::owned::Registry for Hkcu {
    fn read(&mut self, key: &str, value: &str) -> Result<Val, String> {
        read(key, value)
    }
    fn write(&mut self, key: &str, value: &str, data: &Val) -> Result<(), String> {
        write(key, value, data)
    }
}

/// A journal of [`crate::owned`] in a file, replaced whole and flushed on every save.
pub struct FileJournal {
    path: PathBuf,
    /// The marker an earlier build left beside its backup while giving the keys back.
    legacy_restoring: Option<PathBuf>,
}

impl FileJournal {
    /// The capture keys' journal. It keeps the backup's name, so the first format is found
    /// where it was left and the uninstaller's check stays true.
    pub fn takeover(backup: &Path) -> Self {
        Self {
            path: backup.to_owned(),
            legacy_restoring: Some(backup.with_extension("restore")),
        }
    }

    /// The `Run` entry's journal, beside the capture keys' one.
    pub fn startup(backup: &Path) -> Self {
        Self {
            path: backup.with_file_name("startup-journal.txt"),
            legacy_restoring: None,
        }
    }
}

fn remove_if_present(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

impl crate::owned::JournalStore for FileJournal {
    fn load(&mut self) -> Result<Option<String>, String> {
        let text = match fs::read(&self.path) {
            Ok(bytes) if bytes.len() > 64 * 1024 => {
                return Err(format!("{} is too large", self.path.display()));
            }
            // Text that is not UTF-8 is no journal of any format: it reads as damaged.
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("{}: {error}", self.path.display())),
        };
        let restoring = match &self.legacy_restoring {
            Some(marker) => marker
                .try_exists()
                .map_err(|error| format!("{}: {error}", marker.display()))?,
            None => false,
        };
        Ok(Some(if restoring {
            format!("{}\n{text}", takeover::LEGACY_RESTORING)
        } else {
            text
        }))
    }

    fn save(&mut self, text: &str) -> Result<(), String> {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Storage::FileSystem::{
            MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        };
        let said = |error: std::io::Error| format!("{}: {error}", self.path.display());
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(said)?;
        }
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let temp = self
            .path
            .with_extension(format!("new-{}-{stamp}", std::process::id()));
        let result = (|| -> Result<(), String> {
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&temp)
                .map_err(said)?;
            file.write_all(text.as_bytes())
                .and_then(|()| file.sync_all())
                .map_err(said)?;
            drop(file);
            let from: Vec<u16> = temp.as_os_str().encode_wide().chain([0]).collect();
            let to: Vec<u16> = self.path.as_os_str().encode_wide().chain([0]).collect();
            // SAFETY: both paths are terminated; the source is a closed file of our own.
            unsafe {
                MoveFileExW(
                    PCWSTR(from.as_ptr()),
                    PCWSTR(to.as_ptr()),
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                )
            }
            .map_err(|error| format!("{}: {error}", self.path.display()))
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
            return result;
        }
        // The journal now carries the step itself.
        match &self.legacy_restoring {
            Some(marker) => remove_if_present(marker),
            None => Ok(()),
        }
    }

    fn remove(&mut self) -> Result<(), String> {
        remove_if_present(&self.path)?;
        match &self.legacy_restoring {
            Some(marker) => remove_if_present(marker),
            None => Ok(()),
        }
    }
}

/// End the shell's Explorer process and make sure a new one starts.
///
/// Windows normally starts the shell again by itself; if no shell window is back after three
/// seconds, `explorer.exe` is started. Only reached after the user chose "Yes" in the message box.
pub fn restart_explorer() -> Result<(), String> {
    // SAFETY: finds the shell's process and ends it; the handle is owned and closed.
    unsafe {
        let shell = GetShellWindow();
        if shell.0.is_null() {
            return Err(String::from("no shell window was found"));
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(shell, Some(&mut pid));
        let process =
            Owned(OpenProcess(PROCESS_TERMINATE, false, pid).map_err(|e| e.message().to_string())?);
        TerminateProcess(process.raw(), 1).map_err(|e| e.message().to_string())?;
    }
    let until = super::now_ms() + 3_000;
    while super::now_ms() < until {
        std::thread::sleep(std::time::Duration::from_millis(100));
        // SAFETY: no arguments.
        if !unsafe { GetShellWindow() }.0.is_null() {
            return Ok(());
        }
    }
    std::process::Command::new("explorer.exe")
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}
