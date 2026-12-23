//! The one-shot library cleanup role:
//! `mdcap-app clean [--confirm-clock] [--library DIR] [--instance NAME]`.
//!
//! It runs a pass only when the settings file holds the user's explicit decision to clean, in a
//! file that leaves no doubt (`mdcap_settings::Cleanup::On`), however it was started: by the
//! resident, by "Clean now" or by hand. Then it works at background priority and prints what the
//! pass did in a few bounded lines. The rule it follows is in `mdcap_library::retention`: when
//! anything is uncertain, nothing is deleted.
//!
//! Without `--instance` the decision is the user's own, so a library that keeps settings of its
//! own (a named run's) is refused: the user decided nothing about that one.
//!
//! The exit status is a failure when there was no decision to act on, or when a pass stopped
//! because something is wrong. Making way for foreground work and waiting for a new clock
//! baseline to hold are expected, and succeed. `--confirm-clock` runs no pass: it records that a person has checked the system
//! clock, which is the way out of every "the clock is wrong" refusal.

use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};

use mdcap_library::{
    SystemFreeSpace, default_root,
    retention::{self, Outcome},
};
use mdcap_proto::exit;
use mdcap_settings::Cleanup;

pub(crate) fn run(args: impl Iterator<Item = OsString>) -> i32 {
    let mut library = None;
    let mut instance = None;
    let mut confirm_clock = false;
    let mut args = args.peekable();
    while let Some(flag) = args.next() {
        if flag == "--confirm-clock" && !confirm_clock {
            confirm_clock = true;
        } else if flag == "--library" && library.is_none() && args.peek().is_some() {
            library = args.next().filter(|path| !path.is_empty());
            if library.is_none() {
                return exit::BAD_ARGUMENTS;
            }
        } else if flag == "--instance" && instance.is_none() && args.peek().is_some() {
            // A named run keeps its settings, and so its limits, in its own library.
            instance = args.next().and_then(|name| name.into_string().ok());
            if instance.as_deref().is_none_or(str::is_empty) {
                return exit::BAD_ARGUMENTS;
            }
        } else {
            return exit::BAD_ARGUMENTS;
        }
    }
    if instance.is_some() && library.is_none() {
        return exit::BAD_ARGUMENTS;
    }
    let root = library.map(PathBuf::from).map_or_else(default_root, Ok);
    if confirm_clock {
        return match root.and_then(|root| retention::confirm_clock(&root)) {
            Ok(said) => {
                say(&format!("Library cleanup: {said}"));
                exit::OK
            }
            Err(error) => {
                say(&format!(
                    "Library cleanup: the clock was not confirmed: {error}"
                ));
                exit::FAILED
            }
        };
    }
    let ready = root.and_then(|root| {
        let store = match &instance {
            Some(_) => mdcap_settings::Store::for_run(Some(&root), instance.as_deref())?,
            None => {
                if has_own_settings(&root) {
                    return Err(io::Error::other(
                        "this library has its own settings; run it with the --instance it belongs to",
                    ));
                }
                mdcap_settings::Store::per_user()?
            }
        };
        let limits = match store.cleanup()? {
            Cleanup::On(limits) => limits,
            Cleanup::Off => return Err(io::Error::other("cleanup is off in Settings")),
            Cleanup::Undecided(reason) => {
                return Err(io::Error::other(format!(
                    "cleanup is not decided in Settings ({reason})"
                )));
            }
            Cleanup::Doubt(reason) => {
                return Err(io::Error::other(format!("settings need repair: {reason}")));
            }
        };
        retention::enter_background()?;
        Ok((root, store, limits))
    });
    let (root, store, limits) = match ready {
        Ok(ready) => ready,
        Err(error) => {
            say(&format!("Library cleanup deleted nothing: {error}"));
            return exit::FAILED;
        }
    };
    // Outgoing files have their own lifetime and their own sweeper. It is not part of the
    // retention pass and does not depend on how that pass ends.
    let outgoing = mdcap_library::handoff::sweep(&root, &crate::annotation::advertised);
    if outgoing.removed != 0 {
        say(&format!(
            "Library cleanup removed {} outgoing files that were no longer offered",
            outgoing.removed
        ));
    }
    for name in &outgoing.foreign {
        say(&format!(
            "Library cleanup left {name:?} in the handoff folder: mdcap did not write it"
        ));
    }
    let report = retention::clean(&root, limits, &SystemFreeSpace, &|| {
        store
            .cleanup()
            .is_ok_and(|cleanup| cleanup == Cleanup::On(limits))
    });
    if !report.deleted.is_empty() {
        say(&format!(
            "Library cleanup removed {} captures",
            report.deleted.len()
        ));
    }
    for kept in &report.kept {
        say(&format!("Library cleanup kept {kept}"));
    }
    for held in &report.held {
        say(&format!(
            "Library cleanup holds {}: {}, {}",
            held.id, held.reason, held.file
        ));
    }
    if report.skipped > report.kept.len() {
        say(&format!(
            "Library cleanup kept {} more captures",
            report.skipped - report.kept.len()
        ));
    }
    if report.unmanaged != 0 {
        say(&format!(
            "Library cleanup: not managed by cleanup: {} captures, {:.2} GB",
            report.unmanaged,
            report.unmanaged_bytes as f64 / 1e9
        ));
    }
    if let Some(abandoned) = &report.abandoned {
        say(&format!(
            "Library cleanup gave up a deletion and left its files: {abandoned}"
        ));
    }
    if report.orphans != 0 {
        say(&format!(
            "Library cleanup: {} folders of deleted captures are still on disk and were left",
            report.orphans
        ));
    }
    if report.low_disk_unreachable {
        say("Library cleanup: the disk is low, but nothing cleanup may delete would free enough");
    }
    if report.still_over {
        say("Library cleanup: the library stays over its size limit");
    }
    let why = report.stopped.as_deref().unwrap_or_default();
    match report.outcome {
        Outcome::Done => exit::OK,
        Outcome::Uncertain => {
            say(&format!("Library cleanup stopped: {why}"));
            exit::FAILED
        }
        Outcome::Waiting => {
            say(&format!("Library cleanup waiting: {why}"));
            exit::OK
        }
        Outcome::Foreground | Outcome::OutOfBudget => {
            say(&format!("Library cleanup deferred: {why}"));
            exit::OK
        }
    }
}

/// Whether the library keeps settings of its own, as a named run's does. When it cannot be
/// told, it is taken to.
fn has_own_settings(root: &Path) -> bool {
    mdcap_settings::Store::for_run(Some(root), Some("own")).map_or(true, |own| {
        std::fs::symlink_metadata(own.path())
            .err()
            .is_none_or(|error| error.kind() != io::ErrorKind::NotFound)
    })
}

/// One line, short enough that the resident can drain the child's pipe after it exits.
fn say(message: &str) {
    println!("{}", &message[..message.floor_char_boundary(200)]);
}
