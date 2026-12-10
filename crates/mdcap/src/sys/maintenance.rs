//! Shared launch gate for both executables while Inno replaces their files.

use std::{
    fs, io,
    os::windows::{ffi::OsStrExt as _, fs::OpenOptionsExt as _, io::FromRawHandle as _},
    path::{Path, PathBuf},
};
use windows::Win32::{
    Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_SHARING_VIOLATION, HANDLE},
    Globalization::{CSTR_EQUAL, CompareStringOrdinal},
    Storage::FileSystem::{
        FILE_SHARE_READ, FILE_SHARE_WRITE, GetFinalPathNameByHandleW, VOLUME_NAME_DOS,
    },
    System::Threading::{GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE},
};

use super::{Owned, registry, single};
use crate::takeover::Val;

const REGISTRY_KEY: &str = r"Software\mdcap";

/// Hold this handle for the lifetime of a normal app launch. Setup opens the
/// same file without sharing after the old processes have exited.
pub fn launch() -> io::Result<fs::File> {
    let path = gate_path()?;
    fs::create_dir_all(path.parent().unwrap())?;
    open_gate(&path, (FILE_SHARE_READ | FILE_SHARE_WRITE).0)
}

fn gate_path() -> io::Result<PathBuf> {
    let root = std::env::var_os("LOCALAPPDATA")
        .filter(|root| !root.is_empty())
        .ok_or_else(|| io::Error::other("LOCALAPPDATA is unavailable"))?;
    Ok(PathBuf::from(root).join("mdcap").join("setup.lock"))
}

fn open_gate(path: &Path, share: u32) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(share)
        .open(path)
}

/// Uninstall retains the exclusive gate and lends the restore process another
/// reference to that very handle. Neither process releases the gate mid-restore.
pub(super) fn restore_gate(pid: u32, handle: usize) -> io::Result<fs::File> {
    duplicate_gate(&gate_path()?, pid, handle)
}

fn duplicate_gate(path: &Path, pid: u32, handle: usize) -> io::Result<fs::File> {
    let expected = path
        .parent()
        .unwrap()
        .canonicalize()?
        .join(path.file_name().unwrap());
    // SAFETY: we only request duplication access, and own each successful result.
    let parent =
        Owned(unsafe { OpenProcess(PROCESS_DUP_HANDLE, false, pid) }.map_err(io::Error::from)?);
    let mut duplicated = HANDLE::default();
    unsafe {
        DuplicateHandle(
            parent.raw(),
            HANDLE(handle as *mut _),
            GetCurrentProcess(),
            &mut duplicated,
            0,
            false,
            DUPLICATE_SAME_ACCESS,
        )
    }
    .map_err(io::Error::from)?;
    // SAFETY: DuplicateHandle returned an owned handle. Validate its file path
    // before using it as evidence that the installer is holding the gate.
    let file = unsafe { fs::File::from_raw_handle(duplicated.0) };
    let mut resolved = vec![0; 32_768];
    let length =
        unsafe { GetFinalPathNameByHandleW(duplicated, &mut resolved, VOLUME_NAME_DOS) } as usize;
    let expected: Vec<u16> = expected.as_os_str().encode_wide().collect();
    if length == 0
        || length >= resolved.len()
        || !same_path(&expected, &resolved[..length])
        || !matches!(
            open_gate(path, (FILE_SHARE_READ | FILE_SHARE_WRITE).0),
            Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION.0 as i32)
        )
    {
        return Err(io::Error::other(
            "Uninstall did not supply the exclusive mdcap setup gate",
        ));
    }
    Ok(file)
}

fn same_path(a: &[u16], b: &[u16]) -> bool {
    // SAFETY: both buffers are valid for the duration of this call.
    unsafe { CompareStringOrdinal(a, b, true) == CSTR_EQUAL }
}

pub(super) fn clear_current_restart() {
    let Ok(session) = mdcap_recorder_ipc::current_session_id() else {
        return;
    };
    let value = format!("RestartAfterSetup-{session}");
    if let Ok(Val::Sz(path)) = registry::read(REGISTRY_KEY, &value)
        && let Some(expected) = single::app_image_path(Path::new(&path))
        && let Some(current) = std::env::current_exe()
            .ok()
            .and_then(|path| single::app_image_path(&path))
        && same_path(&expected, &current)
    {
        let _ = registry::write(REGISTRY_KEY, &value, &Val::Absent);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsRawHandle as _;

    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("mdcap-test-{name}-{}", std::process::id()))
    }

    #[test]
    fn setup_and_launch_cannot_hold_the_gate_at_the_same_time() {
        let path = scratch("gate");
        let shared = (FILE_SHARE_READ | FILE_SHARE_WRITE).0;
        let tray = open_gate(&path, shared).unwrap();
        let child = open_gate(&path, shared).unwrap();
        assert!(open_gate(&path, 0).is_err());
        drop((tray, child));
        let setup = open_gate(&path, 0).unwrap();
        assert!(open_gate(&path, shared).is_err());
        drop(setup);
        drop(open_gate(&path, shared).unwrap());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn uninstall_restore_can_hold_only_a_duplicate_of_the_exclusive_gate() {
        let path = scratch("restore-gate");
        let other = scratch("unrelated-file");
        let pid = std::process::id();
        let shared = (FILE_SHARE_READ | FILE_SHARE_WRITE).0;
        let manually_opened = open_gate(&path, shared).unwrap();
        assert!(duplicate_gate(&path, pid, manually_opened.as_raw_handle() as usize).is_err());
        drop(manually_opened);

        let uninstall = open_gate(&path, 0).unwrap();
        let unrelated = open_gate(&other, 0).unwrap();
        assert!(duplicate_gate(&path, pid, unrelated.as_raw_handle() as usize).is_err());
        let restore = duplicate_gate(&path, pid, uninstall.as_raw_handle() as usize).unwrap();
        assert!(open_gate(&path, shared).is_err());
        drop(uninstall);
        assert!(open_gate(&path, shared).is_err());
        drop((restore, unrelated));
        drop(open_gate(&path, shared).unwrap());
        fs::remove_file(path).unwrap();
        fs::remove_file(other).unwrap();
    }
}
