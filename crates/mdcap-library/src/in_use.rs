//! A capture that is open in the editor, for the cleaner.
//!
//! The cleaner never deletes a capture that something in `tmp` is named for (retention's
//! in-use set). Every role that writes a capture leaves such a file while it works; the
//! editor reads, so it had none, and "Clean now" withdraws the main window's own foreground
//! announcement for its pass. So the editor holds one file per open capture:
//! `tmp\<id>.open-<process>-<n>`.
//!
//! The file is created with `FILE_FLAG_DELETE_ON_CLOSE`: the system removes it when its
//! handle closes, and it closes the handle when the process ends, also when it is killed.
//! Nothing has to sweep a file a crash left, and no capture is held for ever by one. Every
//! other reader of `tmp` looks for names of its own and passes over this one.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use mdcap_model::ids::CaptureId;
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_DELETE_ON_CLOSE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

/// What follows the id in the name of the file.
pub const KIND: &str = "open";

static NEXT: AtomicU64 = AtomicU64::new(0);

/// Held for as long as a capture is open. Dropping it removes the file.
#[derive(Debug)]
pub struct Open {
    id: CaptureId,
    path: PathBuf,
    _file: File,
}

impl Open {
    /// The capture this holds.
    pub fn id(&self) -> CaptureId {
        self.id
    }

    /// Where the file is, for tests and logs.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Marks `id` as open until the returned value is dropped.
pub fn hold(root: &Path, id: CaptureId) -> io::Result<Open> {
    let tmp = root.join("tmp");
    fs::create_dir_all(&tmp)?;
    if !crate::safe_capture_directory(root, &tmp)? {
        return Err(io::Error::other("tmp is not an ordinary folder"));
    }
    let path = tmp.join(format!(
        "{id}.{KIND}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0)
        .open(&path)?;
    Ok(Open {
        id,
        path,
        _file: file,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_is_there_while_held_and_gone_once_dropped() {
        let root = std::env::temp_dir().join(format!(
            "test-in-use-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        let id = CaptureId::new(1_000, 1);
        let first = hold(&root, id).unwrap();
        let second = hold(&root, id).unwrap();
        assert_ne!(first.path(), second.path());
        let name = first
            .path()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        assert!(name.starts_with(&format!("{id}.{KIND}-")), "{name}");
        assert!(first.path().exists() && second.path().exists());
        let path = first.path().to_owned();
        drop(first);
        assert!(!path.exists());
        assert!(second.path().exists());
        drop(second);
        fs::remove_dir_all(root).unwrap();
    }
}
