//! Small status files a running process publishes under the library's `log` directory, and
//! the library directory's identity.
//!
//! A status file must never be able to damage a capture. The rules that make that so:
//!
//! - The bytes are first written to a temporary file that this call creates with a name of its
//!   own (`.mdcap-<pid>-<n>.tmp`) and with create-new, so an existing file, whatever it links
//!   to, is never opened for writing or truncated.
//! - The temporary file is then renamed over the status name. A rename replaces a directory
//!   entry, not a file's contents: if the status name was a hard link to something else, that
//!   other file keeps its bytes under its other name.
//! - `log` must be an ordinary directory directly inside the library (not a link or junction
//!   that could point into the capture tree or outside the library).
//! - Clean-up removes only the temporary file this call created, and only the status file this
//!   value published, recognised by its file identity and deleted through the verified handle.

use super::*;

/// One status file of this process, published atomically and removed when dropped.
pub struct StatusFile {
    root: PathBuf,
    name: String,
    /// The identity of the file this value last published, if it is still in place.
    published: Option<(u64, u128)>,
}

impl StatusFile {
    /// A status file `name` under `<root>/log`. Nothing is written until [`Self::publish`].
    ///
    /// `name` must be one plain file name ending in `.txt`.
    pub fn new(root: &Path, name: &str) -> io::Result<Self> {
        let plain = Path::new(name).file_name().is_some_and(|file| file == name)
            && name.ends_with(".txt")
            && !name.starts_with('.');
        if !plain {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "A status file needs a plain .txt name",
            ));
        }
        Ok(Self {
            root: root.to_path_buf(),
            name: name.into(),
            published: None,
        })
    }

    /// Where the status file is published.
    pub fn path(&self) -> PathBuf {
        self.root.join("log").join(&self.name)
    }

    /// Replace the status with `bytes`. On failure the previous status of this value is
    /// removed, so a reader never takes an old status for the current one.
    pub fn publish(&mut self, bytes: &[u8]) -> io::Result<()> {
        let path = self.path();
        let result = log_directory(&self.root).and_then(|log| {
            write_through(&log, &path, bytes, true, false)?;
            disk::named_identity(&File::open(&path)?)
        });
        match result {
            Ok(identity) => {
                self.published = Some(identity);
                Ok(())
            }
            Err(error) => {
                self.retract();
                Err(error)
            }
        }
    }

    /// Remove the file this value published, and nothing else that may now have its name.
    fn retract(&mut self) {
        if let Some(identity) = self.published.take() {
            let _ = disk::remove_identified(&self.path(), identity);
        }
    }
}

impl Drop for StatusFile {
    fn drop(&mut self) {
        self.retract();
    }
}

/// The library's own `log` directory, created if missing, refused when it is not an ordinary
/// directory.
fn log_directory(root: &Path) -> io::Result<PathBuf> {
    let log = root.join("log");
    match fs::create_dir(&log) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    for directory in [root, &log] {
        let metadata = fs::symlink_metadata(directory)?;
        if !metadata.is_dir() || is_reparse_point(&metadata) {
            return Err(io::Error::other(format!(
                "{} is not an ordinary directory",
                directory.display()
            )));
        }
    }
    Ok(log)
}

/// The identity of the library directory itself: volume serial number and file id.
///
/// Two paths that reach the same directory give the same identity, and two directories whose
/// names differ only in case give different ones. It is an error when the volume reports no
/// usable id (zero from both the 128-bit and the older 64-bit query); the caller then falls
/// back to the canonical path instead of treating zero as an identity.
pub fn library_identity(root: &Path) -> io::Result<(u64, u128)> {
    disk::directory_identity(root)
}

const WINDOW_PLACE: &str = "window-place.txt";
const WINDOW_PLACE_MAX_BYTES: u64 = 8192;

/// Reads the main window's saved placement from `<root>/log/window-place.txt`.
pub fn read_window_place(root: &Path) -> Option<String> {
    if root.as_os_str().is_empty() {
        return None;
    }
    let log = root.join("log");
    for directory in [root, &log] {
        let metadata = fs::symlink_metadata(directory).ok()?;
        if !metadata.is_dir() || is_reparse_point(&metadata) {
            return None;
        }
    }
    let bytes = history::bounded_asset(&log, WINDOW_PLACE, WINDOW_PLACE_MAX_BYTES).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Atomically writes the main window's saved placement under `<root>/log/window-place.txt`.
pub fn write_window_place(root: &Path, place: &str) -> io::Result<()> {
    if root.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Library path is empty",
        ));
    }
    let trimmed = place.trim();
    if trimmed.is_empty() || trimmed.len() as u64 >= WINDOW_PLACE_MAX_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid window placement value",
        ));
    }
    let log = log_directory(root)?;
    let mut line = String::with_capacity(trimmed.len() + 1);
    line.push_str(trimmed);
    line.push('\n');
    write_through(&log, &log.join(WINDOW_PLACE), line.as_bytes(), true, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "mdcap-status-{tag}-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn names(directory: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn publishing_replaces_the_status_and_dropping_removes_only_it() {
        let root = temp_root("publish");
        let mut status = StatusFile::new(&root, "main-window-1.txt").unwrap();
        let path = status.path();
        status.publish(b"selected=a\n").unwrap();
        status.publish(b"selected=b\n").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"selected=b\n");
        // No temporary file is left behind.
        assert_eq!(names(&root.join("log")), ["main-window-1.txt"]);
        drop(status);
        assert!(!path.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_status_name_linked_to_a_capture_original_never_changes_the_original() {
        let root = temp_root("hardlink");
        let original = root.join(crate::owned::ORIGINAL);
        fs::write(&original, b"capture pixels").unwrap();
        fs::create_dir(root.join("log")).unwrap();
        let mut status = StatusFile::new(&root, "main-window-1.txt").unwrap();
        // Both the status name and the old predictable temporary name point at the original.
        fs::hard_link(&original, status.path()).unwrap();
        fs::hard_link(&original, status.path().with_extension("tmp")).unwrap();
        status.publish(b"selected=-\n").unwrap();
        assert_eq!(fs::read(&original).unwrap(), b"capture pixels");
        assert_eq!(fs::read(status.path()).unwrap(), b"selected=-\n");
        assert_eq!(
            fs::read(status.path().with_extension("tmp")).unwrap(),
            b"capture pixels"
        );
        drop(status);
        assert_eq!(fs::read(&original).unwrap(), b"capture pixels");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dropping_leaves_a_file_someone_else_put_under_the_status_name() {
        let root = temp_root("foreign");
        let mut status = StatusFile::new(&root, "main-window-1.txt").unwrap();
        status.publish(b"selected=-\n").unwrap();
        let path = status.path();
        fs::remove_file(&path).unwrap();
        let original = root.join(crate::owned::ORIGINAL);
        fs::write(&original, b"capture pixels").unwrap();
        fs::hard_link(&original, &path).unwrap();
        drop(status);
        assert_eq!(fs::read(&path).unwrap(), b"capture pixels");
        // A value that never published removes nothing either.
        drop(StatusFile::new(&root, "main-window-1.txt").unwrap());
        assert!(path.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_failed_publish_removes_nothing_it_did_not_create() {
        let root = temp_root("failed");
        // `log` is a file: the directory check refuses it and nothing is touched.
        fs::write(root.join("log"), b"not a directory").unwrap();
        let mut status = StatusFile::new(&root, "main-window-1.txt").unwrap();
        assert!(status.publish(b"selected=-\n").is_err());
        assert_eq!(fs::read(root.join("log")).unwrap(), b"not a directory");
        drop(status);
        assert_eq!(names(&root), ["log"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_linked_log_directory_is_refused() {
        let root = temp_root("junction");
        let captures = root.join("2026");
        fs::create_dir(&captures).unwrap();
        if std::os::windows::fs::symlink_dir(&captures, root.join("log")).is_err() {
            // Creating a link needs a privilege this account may not have.
            fs::remove_dir_all(root).unwrap();
            return;
        }
        let mut status = StatusFile::new(&root, "main-window-1.txt").unwrap();
        assert!(status.publish(b"selected=-\n").is_err());
        assert!(names(&captures).is_empty());
        drop(status);
        fs::remove_dir(root.join("log")).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_plain_text_names_are_accepted() {
        let root = PathBuf::from("unused");
        for bad in ["", "a.png", "..\\a.txt", "sub/a.txt", ".hidden.txt", "a"] {
            assert!(StatusFile::new(&root, bad).is_err(), "{bad}");
        }
        assert!(StatusFile::new(&root, "main-window-7.txt").is_ok());
    }

    #[test]
    fn library_identity_tells_directories_apart_and_follows_other_spellings() {
        let root = temp_root("identity");
        let other = temp_root("identity");
        let same = library_identity(&root).unwrap();
        assert_eq!(same, library_identity(&root.join(".")).unwrap());
        assert_ne!(same, library_identity(&other).unwrap());
        assert_ne!(same.1, 0);
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(other).unwrap();
    }

    #[test]
    fn window_place_roundtrips_without_touching_hardlinked_targets_or_empty_roots() {
        assert_eq!(read_window_place(Path::new("")), None);
        assert!(write_window_place(Path::new(""), "x=10").is_err());

        let root = temp_root("window-place");
        assert_eq!(read_window_place(&root), None);
        let original = root.join(crate::owned::ORIGINAL);
        fs::write(&original, b"capture pixels").unwrap();
        fs::create_dir(root.join("log")).unwrap();
        fs::hard_link(&original, root.join("log").join(WINDOW_PLACE)).unwrap();

        let value = "x=40.00;y=50.00;w=1200.00;h=800.00;max=0;scale=1.2500;mon=DP-1;monx=0;mony=0;monw=3440;monh=1440";
        write_window_place(&root, value).unwrap();
        assert_eq!(fs::read(&original).unwrap(), b"capture pixels");
        assert_eq!(read_window_place(&root).as_deref(), Some(value));
        assert_eq!(names(&root.join("log")), [WINDOW_PLACE]);
        fs::remove_dir_all(root).unwrap();
    }
}
