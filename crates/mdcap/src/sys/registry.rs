//! Applying and undoing the key takeover in the registry, and restarting Explorer.
//!
//! The values and the backup format are [`crate::takeover`]'s. These functions are reached only
//! from the tray menu after the user answered the message box, or from `--takeover` and
//! `--restore` typed by the user. They were not run while this crate was built: they change the
//! user's settings and need a person to check the result.

use std::path::Path;

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_DWORD, REG_SZ, REG_VALUE_TYPE, RRF_RT_ANY,
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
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
    // SAFETY: the buffer and the size are ours; the strings outlive the call. RRF_RT_ANY so a
    // value of another type is reported, not mistaken for absent.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(k.as_ptr()),
            PCWSTR(v.as_ptr()),
            RRF_RT_ANY,
            Some(&mut kind),
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    let len = (size as usize).min(buf.len());
    takeover::classify(r.0, kind.0, &buf[..len])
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

/// Save the old values to `backup`, then set the new ones. Refuses, changing nothing, when a
/// backup exists (the keys are already taken) or when any value could not be read. The lines of
/// the result say what was done.
pub fn apply(backup: &Path) -> Result<Vec<String>, String> {
    if backup.exists() {
        return Err(format!(
            "{} exists: the keys are already taken (give them back first)",
            backup.display()
        ));
    }
    let saved = takeover::plan_apply(&current())?;
    if let Some(dir) = backup.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(backup, takeover::write_backup(&saved))
        .map_err(|e| format!("could not save the backup: {e}"))?;
    let mut done = vec![format!("saved the previous values to {}", backup.display())];
    let mut failed = false;
    for c in takeover::changes() {
        let original = saved
            .iter()
            .find(|item| item.key == c.key && item.value == c.value);
        let desired = desired_takeover(&c, original.map(|item| &item.old));
        match write(c.key, c.value, &desired) {
            Ok(()) => done.push(format!(
                "set HKCU\\{}\\{} = {}",
                c.key,
                c.value,
                desired.show()
            )),
            Err(e) => {
                failed = true;
                done.push(format!("FAILED HKCU\\{}\\{}: {e}", c.key, c.value));
            }
        }
    }
    if failed { Err(done.join("
")) } else { Ok(done) }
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

/// Write the saved values back and remove the backup when all of them were written.
pub fn restore(backup: &Path) -> Result<Vec<String>, String> {
    let saved = saved(backup)?;
    let mut done = Vec::new();
    let mut failed = false;
    for s in &saved {
        let restored = write(&s.key, &s.value, &s.old).and_then(|()| {
            if read(&s.key, &s.value).ok().as_ref() == Some(&s.old) {
                Ok(())
            } else {
                Err("restored value did not verify".into())
            }
        });
        match restored {
            Ok(()) => done.push(format!(
                "restored HKCU\\{}\\{} = {}",
                s.key,
                s.value,
                s.old.show()
            )),
            Err(e) => {
                failed = true;
                done.push(format!("FAILED HKCU\\{}\\{}: {e}", s.key, s.value));
            }
        }
    }
    if failed {
        return Err(done.join("\n"));
    }
    std::fs::remove_file(backup).map_err(|error| {
        format!("The Windows keys were restored, but the backup {} could not be removed: {error}", backup.display())
    })?;
    Ok(done)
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
