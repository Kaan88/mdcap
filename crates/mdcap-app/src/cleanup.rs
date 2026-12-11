//! Settings and role-lifetime leases for the one-shot library cleanup worker.

use std::{
    ffi::OsString,
    io,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use mdcap_library::{SystemFreeSpace, default_root, retention};
use mdcap_proto::exit;

pub(crate) fn protected(args: Vec<OsString>, role: impl FnOnce(Vec<OsString>) -> i32) -> i32 {
    let root = args
        .windows(2)
        .rfind(|pair| pair[0] == "--library")
        .map_or_else(default_root, |pair| Ok(PathBuf::from(&pair[1])));
    match root.and_then(|root| retention::protect(&root)) {
        Ok(_activity) => role(args),
        Err(error) => {
            eprintln!("Cannot protect the library while this role runs: {error}");
            exit::FAILED
        }
    }
}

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
            eprintln!("Library cleanup: {error}");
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
    let Some(limits) = load_limits()? else {
        return Ok(());
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    let now_ms = u64::try_from(now.as_millis()).map_err(io::Error::other)?;
    retention::clean(&root, limits, now_ms, &SystemFreeSpace, || false)?;
    Ok(())
}

#[allow(unsafe_code)]
fn load_limits() -> io::Result<Option<mdcap_model::retention::Limits>> {
    use windows::Win32::{
        Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::WaitForSingleObject,
    };
    let reload = mdcap_settings::Store::per_user()?.begin_reload()?;
    // SAFETY: reload owns the thread handle throughout this bounded wait.
    match unsafe { WaitForSingleObject(HANDLE(reload.raw_handle() as *mut _), 1_000) } {
        WAIT_OBJECT_0 => Ok(Some(reload.finish()?.settings.retention)),
        // The role exits here, including the settings thread if a writer still owns the lock.
        WAIT_TIMEOUT => Ok(None),
        _ => Err(io::Error::last_os_error()),
    }
}
