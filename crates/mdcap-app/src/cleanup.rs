//! Settings and role-lifetime leases for the one-shot library cleanup worker.

use std::{
    ffi::OsString,
    io,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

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
    match root.and_then(|root| {
        background()?;
        clean(root)
    }) {
        Ok(()) => exit::OK,
        Err(error) => {
            let message = error.to_string();
            println!("Library cleanup: {}", bounded(&message));
            exit::FAILED
        }
    }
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

fn clean(root: PathBuf) -> io::Result<()> {
    let limits = load_limits()?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    let now_ms = u64::try_from(now.as_millis()).map_err(io::Error::other)?;
    let report = retention::clean(&root, limits, now_ms, &SystemFreeSpace, || false)?;
    if let Some(reason) = report.deferred {
        println!("Library cleanup deferred: {reason}");
    }
    for issue in &report.issues {
        println!("Library cleanup kept {}", bounded(issue));
    }
    if !report.issues.is_empty() {
        return Err(io::Error::other(format!(
            "{} removed, {} captures skipped",
            report.completed, report.skipped
        )));
    }
    Ok(())
}

fn bounded(message: &str) -> &str {
    // The resident can drain the child pipe after exit without filling it.
    &message[..message.floor_char_boundary(200)]
}

#[allow(unsafe_code)]
fn load_limits() -> io::Result<mdcap_model::retention::Limits> {
    use windows::Win32::{
        Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::WaitForSingleObject,
    };
    let reload = mdcap_settings::Store::per_user()?.begin_reload()?;
    // SAFETY: reload owns the thread handle throughout this bounded wait.
    match unsafe { WaitForSingleObject(HANDLE(reload.raw_handle() as *mut _), 1_000) } {
        WAIT_OBJECT_0 => {
            let loaded = reload.finish()?;
            if let Some(reason) = loaded.warnings.first() {
                return Err(io::Error::other(format!("settings need repair: {reason}")));
            }
            Ok(loaded.settings.retention)
        }
        // The role exits here, including the settings thread if a writer still owns the lock.
        WAIT_TIMEOUT => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "settings store is busy",
        )),
        _ => Err(io::Error::last_os_error()),
    }
}
