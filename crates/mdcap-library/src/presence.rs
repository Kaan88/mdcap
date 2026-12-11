//! The signal that foreground work exists, which the library cleaner yields to.
//!
//! A foreground role (screenshot, main window, recorder, completion, recovery) creates one
//! named event when it starts working and keeps the handle until its process ends; the
//! system closes it even when the process is killed. The cleaner never creates the event. It
//! only asks whether one exists, before every operation, and stops when it does.
//!
//! Announcing is one kernel call that takes no lock, waits for nothing, touches no file and
//! cannot fail the caller: a role that could not create the event simply runs unannounced.
//! Asking is fail-safe the other way: every answer except "no such object" counts as present.
//!
//! The name is scoped by the settings directory (`%APPDATA%`), which is the same for every
//! role of one user and is what the isolated tests replace.

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::OsStrExt;

use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, HANDLE},
        System::Threading::{CreateEventW, OpenEventW, SYNCHRONIZATION_SYNCHRONIZE},
    },
    core::PCWSTR,
};

/// Held by a foreground role for as long as it works.
pub struct Foreground(Option<HANDLE>);

// SAFETY: an event handle may be closed from any thread, and nothing else is done with it.
unsafe impl Send for Foreground {}
// SAFETY: the handle is never used through a shared reference.
unsafe impl Sync for Foreground {}

impl Drop for Foreground {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            // SAFETY: the handle is owned here and closed once.
            unsafe {
                let _ = CloseHandle(handle);
            }
        }
    }
}

fn scope() -> OsString {
    std::env::var_os("APPDATA").unwrap_or_default()
}

fn name(scope: &OsStr) -> Vec<u16> {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for unit in scope.encode_wide() {
        // Windows paths compare without case; fold the ASCII range so one directory is one scope.
        let unit = if (u16::from(b'A')..=u16::from(b'Z')).contains(&unit) {
            unit + 32
        } else {
            unit
        };
        for byte in unit.to_le_bytes() {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    format!("Local\\mdcap-foreground-{hash:016x}\0")
        .encode_utf16()
        .collect()
}

/// Announce foreground work for this user. Never blocks and never fails the caller.
pub fn announce() -> Foreground {
    announce_in(&scope())
}

/// Announce foreground work in an explicit scope (the settings directory's parent path).
pub fn announce_in(scope: &OsStr) -> Foreground {
    let name = name(scope);
    // SAFETY: the name is terminated and outlives the call; the handle is owned by the result.
    Foreground(unsafe { CreateEventW(None, true, false, PCWSTR(name.as_ptr())) }.ok())
}

/// Whether any foreground role of this user is announced. Unknown counts as yes.
pub fn active() -> bool {
    active_in(&scope())
}

/// Whether any foreground role is announced in this scope. Unknown counts as yes.
pub fn active_in(scope: &OsStr) -> bool {
    let name = name(scope);
    // SAFETY: the name is terminated and outlives the call.
    match unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(name.as_ptr())) } {
        Ok(handle) => {
            // SAFETY: the handle was just opened and is closed once.
            unsafe {
                let _ = CloseHandle(handle);
            }
            true
        }
        Err(error) => error.code() != ERROR_FILE_NOT_FOUND.to_hresult(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presence_lasts_exactly_as_long_as_any_holder() {
        let scope = OsString::from(format!("presence-test-{}", std::process::id()));
        assert!(!active_in(&scope));
        let first = announce_in(&scope);
        let second = announce_in(&scope);
        assert!(first.0.is_some() && second.0.is_some());
        assert!(active_in(&scope));
        drop(first);
        assert!(active_in(&scope), "one holder is still alive");
        drop(second);
        assert!(!active_in(&scope));
    }

    #[test]
    fn scopes_are_separate_and_ignore_ascii_case() {
        let scope = format!("presence-case-{}", std::process::id());
        let _held = announce_in(OsStr::new(&scope));
        assert!(active_in(OsStr::new(&scope.to_uppercase())));
        assert!(!active_in(OsStr::new(&format!("{scope}-other"))));
    }
}
