//! Applying and undoing the key takeover in the registry, and restarting Explorer.
//!
//! The values and the backup format are [`crate::takeover`]'s. These functions are reached only
//! from the tray menu after the user answered the message box, or from `--takeover` and
//! `--restore` typed by the user. They were not run while this crate was built: they change the
//! user's settings and need a person to check the result.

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
use crate::takeover::{self, Saved, Val};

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

/// Global to all mdcap sessions that use this profile. The OS releases it on process exit.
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
    // Bound the wait on the resident's message thread. Abandoned locks are recovered from the journal.
    match unsafe { WaitForSingleObject(mutex.raw(), 500) } {
        WAIT_OBJECT_0 | WAIT_ABANDONED => {}
        _ => return Err("Windows settings are busy. Retry the change.".into()),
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

fn restore_intent(backup: &Path) -> PathBuf {
    backup.with_extension("restore")
}

fn publish_once(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temp = path.with_extension(format!("new-{}-{stamp}", std::process::id()));
    let mut created = false;
    let result = (|| -> Result<(), String> {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp)
            .map_err(|e| e.to_string())?;
        created = true;
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|e| e.to_string())?;
        drop(file);
        let from: Vec<u16> = temp.as_os_str().encode_wide().chain([0]).collect();
        let to: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: the paths are terminated. Without REPLACE_EXISTING this cannot overwrite a backup.
        unsafe {
            MoveFileExW(
                PCWSTR(from.as_ptr()),
                PCWSTR(to.as_ptr()),
                MOVEFILE_WRITE_THROUGH,
            )
        }
        .map_err(|e| e.to_string())
    })();
    if created && result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn exists(path: &Path) -> Result<bool, String> {
    path.try_exists().map_err(|error| error.to_string())
}

fn remove_if_present(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

pub(super) fn reconcile(
    backup: &Path,
    enabled: bool,
    explicit: bool,
) -> Result<Vec<String>, String> {
    let intent = restore_intent(backup);
    if enabled && explicit {
        // Finish an interrupted restore before accepting a new takeover.
        if exists(&intent)? {
            restore_locked(backup)?;
        }
        remove_if_present(&intent)?;
    } else if !enabled || exists(&intent)? {
        return restore_locked(backup);
    }
    fs::create_dir_all(backup.parent().unwrap()).map_err(|error| error.to_string())?;
    if !exists(backup)? {
        let original = takeover::plan_apply(&current())?;
        let applied = planned(&original);
        if original
            .iter()
            .zip(&applied)
            .all(|(old, new)| old.old == new.old)
        {
            return Ok(Vec::new());
        }
        publish_once(backup, encode_backup(&original, &applied).as_bytes())?;
    }
    let (old, applied) = read_plan(backup)?;
    modify_owned(&old, &applied, false)
}

fn planned(original: &[Saved]) -> Vec<Saved> {
    original
        .iter()
        .map(|item| Saved {
            key: item.key.clone(),
            value: item.value.clone(),
            old: desired_takeover(&change_for(item), Some(&item.old)),
        })
        .collect()
}

fn encode_backup(original: &[Saved], applied: &[Saved]) -> String {
    let mut text = takeover::write_backup(original);
    for line in takeover::write_backup(applied).lines() {
        text.push_str("# applied\t");
        text.push_str(line);
        text.push('\n');
    }
    text
}

fn read_plan(backup: &Path) -> Result<(Vec<Saved>, Vec<Saved>), String> {
    let text = fs::read_to_string(backup).map_err(|error| error.to_string())?;
    decode_plan(&text)
}

fn decode_plan(text: &str) -> Result<(Vec<Saved>, Vec<Saved>), String> {
    let (original, bad) = takeover::read_backup(text);
    if !bad.is_empty() || !takeover::complete_backup(&original) {
        return Err("The original Windows settings backup is damaged".into());
    }
    let lines: Vec<_> = text
        .lines()
        .filter_map(|line| line.strip_prefix("# applied\t"))
        .collect();
    if lines.is_empty() {
        let applied = planned(&original);
        if applied.iter().any(|item| item.old != change_for(item).new) {
            return Err("The legacy backup does not identify the applied values. Registry settings were kept.".into());
        }
        return Ok((original, applied));
    }
    let (applied, bad) = takeover::read_backup(&lines.join("\n"));
    if !bad.is_empty() || !takeover::complete_backup(&applied) {
        return Err("The applied values in the Windows settings backup are damaged".into());
    }
    Ok((original, applied))
}

fn owned_write(current: &Val, expected: &Val, target: &Val) -> Result<bool, String> {
    if current == target {
        return Ok(false);
    }
    if current == expected {
        return Ok(true);
    }
    Err("changed outside mdcap; kept the current value".into())
}

fn change_for(item: &Saved) -> takeover::Change {
    takeover::changes()
        .into_iter()
        .find(|change| change.key == item.key && change.value == item.value)
        .expect("backup must describe known Windows settings")
}

fn modify_owned(old: &[Saved], applied: &[Saved], restoring: bool) -> Result<Vec<String>, String> {
    let mut done = Vec::new();
    let mut problems = Vec::new();
    for item in old {
        let target_value = &applied
            .iter()
            .find(|value| value.key == item.key && value.value == item.value)
            .expect("verified registry plan")
            .old;
        let (expected, target) = if restoring {
            (target_value, &item.old)
        } else {
            (&item.old, target_value)
        };
        let result = (|| -> Result<bool, String> {
            let current = read(&item.key, &item.value)?;
            if !owned_write(&current, expected, target)? {
                return Ok(false);
            }
            write(&item.key, &item.value, target)?;
            if &read(&item.key, &item.value)? != target {
                return Err("registry value did not verify".into());
            }
            Ok(true)
        })();
        match result {
            Ok(true) => done.push(format!("{} = {}", item.value, target.show())),
            Ok(false) => {}
            Err(error) => problems.push(format!("{}: {error}", item.value)),
        }
    }
    if problems.is_empty() {
        Ok(done)
    } else {
        done.extend(problems);
        Err(done.join("\n"))
    }
}

fn restore_locked(backup: &Path) -> Result<Vec<String>, String> {
    fs::create_dir_all(backup.parent().unwrap()).map_err(|error| error.to_string())?;
    let intent = restore_intent(backup);
    if exists(&intent)? {
        if fs::read(&intent).map_err(|error| error.to_string())? != b"restore\n" {
            return Err("The Windows restore intent is damaged".into());
        }
    } else {
        publish_once(&intent, b"restore\n")?;
    }
    if !exists(backup)? {
        return Ok(Vec::new());
    }
    let (old, applied) = read_plan(backup)?;
    let result = modify_owned(&old, &applied, true)?;
    remove_if_present(backup)?;
    // Keep the intent until a later explicit enable so an older saved preference
    // cannot reapply takeover between a registry restore and a settings-file write.
    Ok(result)
}

pub(super) fn resume_restore(backup: &Path) -> Result<(), String> {
    with_profile_lock(|| {
        if exists(&restore_intent(backup))? && exists(backup)? {
            restore_locked(backup)?;
        }
        Ok(())
    })
}

/// Explicit maintenance operations use the same profile lock as the resident.
pub fn apply(backup: &Path) -> Result<Vec<String>, String> {
    with_profile_lock(|| reconcile(backup, true, true))
}

pub fn restore(backup: &Path) -> Result<Vec<String>, String> {
    with_profile_lock(|| reconcile(backup, false, true))
}

pub fn windows_keys_state() -> Result<bool, String> {
    with_profile_lock(|| {
        let backup = super::backup_path();
        if exists(&restore_intent(&backup))? && exists(&backup)? {
            return Err("Restore incomplete or a registry value changed outside mdcap. Retry to check again.".into());
        }
        if exists(&backup)? {
            let (_, applied) = read_plan(&backup)?;
            for item in applied {
                if read(&item.key, &item.value)? != item.old {
                    return Err(format!(
                        "{} differs from the applied value. Retry to check the registry.",
                        item.value
                    ));
                }
            }
            return Ok(true);
        }
        let values = current().into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(takeover::changes()
            .iter()
            .zip(&values)
            .all(|(change, value)| takeover_matches(change, value)))
    })
}

pub fn startup_state() -> Result<bool, String> {
    with_profile_lock(
        || match read(r"Software\Microsoft\Windows\CurrentVersion\Run", "mdcap")? {
            Val::Absent => Ok(false),
            Val::Sz(value) => {
                let expected = std::env::current_exe()
                    .map_err(|error| error.to_string())?
                    .with_file_name("mdcap.exe");
                if value
                    .trim_matches('"')
                    .eq_ignore_ascii_case(&expected.to_string_lossy())
                {
                    Ok(true)
                } else {
                    Err("The Run entry points to a different command".into())
                }
            }
            _ => Err("The mdcap Run entry has an unexpected type".into()),
        },
    )
}

/// Preserve any other Explorer shortcuts the user had already disabled.
pub(super) fn desired_takeover(change: &takeover::Change, previous: Option<&Val>) -> Val {
    match (&change.new, previous) {
        (Val::Sz(want), Some(Val::Sz(existing))) => {
            let mut merged = existing.clone();
            for letter in want.chars() {
                if !merged.contains(letter) {
                    merged.push(letter);
                }
            }
            Val::Sz(merged)
        }
        _ => change.new.clone(),
    }
}

pub(super) fn takeover_matches(change: &takeover::Change, current: &Val) -> bool {
    &desired_takeover(change, Some(current)) == current
}

/// The saved values in `backup`, refused when the file is missing, damaged or names a value the
/// takeover does not change.
pub fn saved(backup: &Path) -> Result<Vec<Saved>, String> {
    let text = std::fs::read_to_string(backup).map_err(|_| {
        format!(
            "no backup at {}; to undo by hand:\n{}",
            backup.display(),
            takeover::manual_undo()
        )
    })?;
    let (saved, bad) = takeover::read_backup(&text);
    if !bad.is_empty() || !takeover::complete_backup(&saved) {
        return Err(format!(
            "the backup {} is damaged; to undo by hand:\n{}",
            backup.display(),
            takeover::manual_undo()
        ));
    }
    Ok(saved)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_original_and_exact_applied_values_survive_interrupted_registry_work() {
        let old = takeover::plan_apply(&[Ok(Val::Sz("X".into())), Ok(Val::Dword(1))]).unwrap();
        let applied = planned(&old);
        let (before, after) = decode_plan(&encode_backup(&old, &applied)).unwrap();
        assert_eq!(before, old);
        assert_eq!(after, applied);
        assert_eq!(after[0].old, Val::Sz("XSR".into()));
        assert_eq!(
            owned_write(&after[0].old, &after[0].old, &before[0].old),
            Ok(true)
        );
        assert_eq!(
            owned_write(&before[0].old, &after[0].old, &before[0].old),
            Ok(false)
        );
        assert!(owned_write(&Val::Sz("XSRY".into()), &after[0].old, &before[0].old).is_err());
    }
}
