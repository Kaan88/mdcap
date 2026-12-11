//! The one-shot library cleanup role: `mdcap-app clean [--library DIR]`.
//!
//! It runs at background priority, takes the retention limits only from a settings file that
//! leaves no doubt, and prints what the pass did in a few bounded lines. The rule it follows
//! is in `mdcap_library::retention`: when anything is uncertain, nothing is deleted.

use std::{ffi::OsString, io, path::PathBuf};

use mdcap_library::{SystemFreeSpace, default_root, retention};
use mdcap_proto::exit;

pub(crate) fn run(mut args: impl Iterator<Item = OsString>) -> i32 {
    let root = match (args.next(), args.next(), args.next()) {
        (None, None, None) => default_root(),
        (Some(flag), Some(path), None) if flag == "--library" && !path.is_empty() => {
            Ok(PathBuf::from(path))
        }
        _ => return exit::BAD_ARGUMENTS,
    };
    let limits = root.and_then(|root| {
        background()?;
        let limits = mdcap_settings::Store::per_user()?
            .retention_for_cleanup()?
            .map_err(|reason| io::Error::other(format!("settings need repair: {reason}")))?;
        Ok((root, limits))
    });
    let (root, limits) = match limits {
        Ok(ready) => ready,
        Err(error) => {
            say(&format!("Library cleanup deleted nothing: {error}"));
            return exit::FAILED;
        }
    };
    let report = retention::clean(&root, limits, &SystemFreeSpace);
    if !report.deleted.is_empty() {
        say(&format!(
            "Library cleanup removed {} captures",
            report.deleted.len()
        ));
    }
    for kept in &report.kept {
        say(&format!("Library cleanup kept {kept}"));
    }
    if report.skipped > report.kept.len() {
        say(&format!(
            "Library cleanup kept {} more captures it could not verify",
            report.skipped - report.kept.len()
        ));
    }
    if report.still_over {
        say("Library cleanup: the library stays over its size limit");
    }
    match &report.stopped {
        Some(why) if report.uncertain => {
            say(&format!("Library cleanup stopped: {why}"));
            exit::FAILED
        }
        Some(why) => {
            say(&format!("Library cleanup deferred: {why}"));
            exit::OK
        }
        None => exit::OK,
    }
}

/// One line, short enough that the resident can drain the child's pipe after it exits.
fn say(message: &str) {
    println!("{}", &message[..message.floor_char_boundary(200)]);
}

#[allow(unsafe_code)]
fn background() -> io::Result<()> {
    use windows::Win32::System::Threading::{
        GetCurrentProcess, PROCESS_MODE_BACKGROUND_BEGIN, SetPriorityClass,
    };
    // SAFETY: Background mode is applied to the current process's pseudo-handle.
    unsafe { SetPriorityClass(GetCurrentProcess(), PROCESS_MODE_BACKGROUND_BEGIN) }
        .map_err(io::Error::from)
}
