//! Shared launch gate for both executables while Inno replaces their files.

use std::{
    fs, io,
    os::windows::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
};
use windows::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

pub(super) const REGISTRY_KEY: &str = r"Software\mdcap";

/// Hold this handle for the lifetime of a normal app launch. Setup opens the
/// same file without sharing after the old processes have exited.
pub fn launch() -> io::Result<fs::File> {
    let root = std::env::var_os("LOCALAPPDATA")
        .filter(|root| !root.is_empty())
        .ok_or_else(|| io::Error::other("LOCALAPPDATA is unavailable"))?;
    let root = PathBuf::from(root).join("mdcap");
    fs::create_dir_all(&root)?;
    open_gate(&root.join("setup.lock"), (FILE_SHARE_READ | FILE_SHARE_WRITE).0)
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

pub(super) fn restart_value() -> io::Result<String> {
    let session = mdcap_recorder_ipc::current_session_id()?;
    Ok(format!("RestartAfterSetup-{session}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_and_launch_cannot_hold_the_gate_at_the_same_time() {
        let path = std::env::temp_dir().join(format!("mdcap-test-gate-{}", std::process::id()));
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
}
