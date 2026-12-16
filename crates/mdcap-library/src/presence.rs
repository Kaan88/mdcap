//! The signal that foreground work exists, which the library cleaner yields to.
//!
//! A foreground role (screenshot, main window, recorder, completion, recovery) creates one
//! named event when it starts working and keeps the handle until its process ends; the
//! system closes it even when the process is killed. The cleaner never creates the event. It
//! only asks whether one exists, before every operation, and stops when it does.
//!
//! Announcing is one kernel call that takes no lock, waits for nothing, touches no file and
//! cannot fail the caller. A role that cannot create the event says so on its standard
//! error and tries a second name, which the cleaner asks for as well. Asking is fail-safe
//! the other way: every answer except "no such object" counts as present.
//!
//! The names are in the `Global\` namespace, so a role in another session of the same user
//! (remote desktop, fast user switching) is seen too. They are scoped by the settings
//! directory (`%APPDATA%`), which is the same for every role of one user, differs between
//! users, and is what the isolated tests replace. An event of another account cannot be
//! opened, which reads as present.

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

/// The first name every role uses, and the one it falls back to.
const KINDS: [&str; 2] = ["foreground", "foreground-2"];

fn name(scope: &OsStr, kind: &str) -> Vec<u16> {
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
    format!("Global\\mdcap-{kind}-{hash:016x}\0")
        .encode_utf16()
        .collect()
}

impl Foreground {
    /// Whether the announcement was made. A role goes on working either way.
    pub fn announced(&self) -> bool {
        self.0.is_some()
    }
}

/// Announce foreground work for this user. Never blocks and never fails the caller.
pub fn announce() -> Foreground {
    announce_in(&scope())
}

/// Announce foreground work in an explicit scope (the settings directory's parent path).
pub fn announce_in(scope: &OsStr) -> Foreground {
    announce_as(scope, &KINDS)
}

fn announce_as(scope: &OsStr, kinds: &[&str]) -> Foreground {
    for kind in kinds {
        let name = name(scope, kind);
        // SAFETY: the name is terminated and outlives the call; the handle is owned by the
        // result.
        match unsafe { CreateEventW(None, true, false, PCWSTR(name.as_ptr())) } {
            Ok(handle) => return Foreground(Some(handle)),
            Err(error) => eprintln!(
                "mdcap: cannot announce foreground work to the library cleaner ({kind}): {error}"
            ),
        }
    }
    Foreground(None)
}

/// The announcement a process makes for its whole life, kept here so that it can be
/// withdrawn for a moment ([`withdraw_process`]).
static PROCESS: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Announce this process as foreground work until it ends. Never blocks or fails.
pub fn announce_process() {
    use std::sync::atomic::Ordering;
    let mut made = announce();
    let Some(handle) = made.0.take() else {
        return;
    };
    if PROCESS
        .compare_exchange(0, handle.0 as isize, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        // Already announced: this second handle is not needed.
        // SAFETY: the handle was just created here and is closed once.
        unsafe {
            let _ = CloseHandle(handle);
        }
    }
}

/// Withdraw this process's own announcement, for a cleanup pass its user asked for from
/// this very process. Every other role's announcement stands, so a capture or a recording
/// in progress still holds the cleaner back. Call [`announce_process`] again afterwards.
pub fn withdraw_process() {
    let handle = PROCESS.swap(0, std::sync::atomic::Ordering::AcqRel);
    if handle != 0 {
        // SAFETY: the handle was stored by `announce_process` and is closed once.
        unsafe {
            let _ = CloseHandle(HANDLE(handle as *mut _));
        }
    }
}

/// Run a cleanup pass its user asked for from this very process: this process's announcement
/// is withdrawn for the pass and made again after it, whatever the pass returns.
pub fn without_process<T>(pass: impl FnOnce() -> T) -> T {
    withdraw_process();
    let done = pass();
    announce_process();
    done
}

/// Whether any foreground role of this user is announced. Unknown counts as yes.
pub fn active() -> bool {
    active_in(&scope())
}

/// Whether any foreground role is announced in this scope. Unknown counts as yes.
pub fn active_in(scope: &OsStr) -> bool {
    KINDS.iter().any(|kind| {
        let name = name(scope, kind);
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
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Settings' Clean Now: the process stands back for the pass and is announced again after.
    #[test]
    fn a_pass_run_from_this_process_withdraws_its_announcement_only_for_the_pass() {
        use std::sync::atomic::Ordering;
        announce_process();
        assert_ne!(PROCESS.load(Ordering::Acquire), 0);
        let during = without_process(|| PROCESS.load(Ordering::Acquire));
        assert_eq!(during, 0, "the process was still announced during the pass");
        assert_ne!(
            PROCESS.load(Ordering::Acquire),
            0,
            "the process was not announced again"
        );
        withdraw_process();
    }

    #[test]
    fn presence_lasts_exactly_as_long_as_any_holder() {
        let scope = OsString::from(format!("presence-test-{}", std::process::id()));
        assert!(!active_in(&scope));
        let first = announce_in(&scope);
        let second = announce_in(&scope);
        assert!(first.announced() && second.announced());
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

    #[test]
    fn a_role_that_cannot_use_the_first_name_is_still_seen() {
        use windows::Win32::System::Threading::CreateMutexW;
        let scope = OsString::from(format!("presence-squat-{}", std::process::id()));
        // Something of another kind holds the first name: an event cannot be created there.
        let squat = name(&scope, KINDS[0]);
        // SAFETY: the name is terminated and outlives the call.
        let mutex = unsafe { CreateMutexW(None, false, PCWSTR(squat.as_ptr())) }.unwrap();
        // The cleaner cannot tell what holds the name, so it already counts as present.
        assert!(active_in(&scope));
        let held = announce_in(&scope);
        assert!(held.announced(), "the second name was used");
        // SAFETY: the handle is owned here and closed once.
        unsafe { CloseHandle(mutex) }.unwrap();
        assert!(active_in(&scope), "seen through the second name alone");
        drop(held);
        assert!(!active_in(&scope));
        // With no name left the role is told so, and goes on unannounced.
        assert!(!announce_as(&scope, &[]).announced());
    }
}
