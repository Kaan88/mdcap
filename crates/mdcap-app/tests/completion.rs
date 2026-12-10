//! The completion process end to end: `mdcap-app complete` on a library that holds finished
//! recordings. A test instance keeps the copy inside the library (`<library>\exports`), opens
//! no editor and sends no notice, so nothing here touches the real Videos folder.
#![cfg(windows)]

use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

use mdcap_library::{CLIP_FILE, PENDING, RecordingStart, mark_export_pending, start_recording};
use mdcap_model::{
    geom::Rect,
    ids::CaptureId,
    journal::{self, Record},
    names::Fields,
};

const CLIP: &[u8] = b"not really a movie, but bytes to copy";

struct Library {
    root: PathBuf,
    instance: String,
}

impl Library {
    fn new(name: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let instance = format!("r20-{name}-{}-{nonce}", std::process::id());
        Self {
            root: std::env::temp_dir().join(&instance),
            instance,
        }
    }

    /// A finished recording; `owed` leaves the intent a finish writes, and without it the
    /// recording looks like one finished before folder copies existed.
    fn finished(&self, owed: bool) -> (CaptureId, PathBuf) {
        let start = start_recording(
            &self.root,
            &RecordingStart {
                time_ms: 1_765_000_000_000,
                fields: Fields::default(),
                region: Rect::new(0, 0, 10, 10),
                source: "test",
                extra_meta: "",
            },
        )
        .unwrap();
        fs::write(start.directory.join(CLIP_FILE), CLIP).unwrap();
        let journal = self.root.join("journal.txt");
        let prior = fs::read(&journal).unwrap();
        let mut line = String::new();
        if journal::needs_newline_before_append(&prior) {
            line.push('\n');
        }
        line.push_str(&journal::encode(&Record::Finished {
            id: start.id,
            duration_ms: 100,
            bytes: CLIP.len() as u64,
            extra: vec![],
        }));
        OpenOptions::new()
            .append(true)
            .open(&journal)
            .unwrap()
            .write_all(line.as_bytes())
            .unwrap();
        if owed {
            mark_export_pending(&start.directory).unwrap();
        }
        let (id, directory) = (start.id, start.directory.clone());
        start.release();
        (id, directory)
    }

    fn complete(&self, job: &[&str]) {
        let status = Command::new(env!("CARGO_BIN_EXE_mdcap-app"))
            .arg("complete")
            .arg("--library")
            .arg(&self.root)
            .arg("--instance")
            .arg(&self.instance)
            .args(job)
            .status()
            .unwrap();
        assert!(status.success(), "{status:?}: {}", self.log());
    }

    fn log(&self) -> String {
        fs::read_to_string(self.root.join("completion.log")).unwrap_or_default()
    }

    fn exports(&self) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = fs::read_dir(self.root.join("exports"))
            .map(|entries| entries.filter_map(Result::ok).map(|e| e.path()).collect())
            .unwrap_or_default();
        files.sort();
        files
    }

    fn exported(&self, id: CaptureId) -> Vec<String> {
        fs::read_to_string(self.root.join("journal.txt"))
            .unwrap()
            .lines()
            .filter_map(|line| match journal::decode_line(line) {
                Ok(Record::Exported { id: found, path, .. }) if found == id => Some(path),
                _ => None,
            })
            .collect()
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn visible(path: &Path) -> bool {
    fs::metadata(path).unwrap().file_attributes() & 2 == 0
}

#[test]
fn the_completion_process_copies_a_recording_once_and_journals_it_once() {
    let library = Library::new("one");
    let (id, directory) = library.finished(true);
    let id_text = id.to_text();
    library.complete(&["--id", &id_text]);

    let exports = library.exports();
    assert_eq!(exports.len(), 1, "{exports:?}");
    let copy = &exports[0];
    assert_eq!(copy.extension().unwrap(), "mp4");
    assert_eq!(fs::read(copy).unwrap(), CLIP);
    assert!(visible(copy), "the copy must not stay hidden");
    assert_eq!(library.exported(id).len(), 1);
    assert!(!directory.join(PENDING).exists());
    // The fixture is no movie: the shell gives no frame, which is only logged.
    assert!(library.log().contains("thumbnail"), "{}", library.log());

    // Completing again, and a retry pass, change nothing.
    library.complete(&["--id", &id_text]);
    library.complete(&["--retry"]);
    assert_eq!(library.exports(), exports);
    assert_eq!(library.exported(id).len(), 1);
    assert!(!directory.join(PENDING).exists());
}

#[test]
fn a_retry_copies_only_what_is_owed() {
    let library = Library::new("retry");
    let (old, _) = library.finished(false);
    let (owed, directory) = library.finished(true);
    library.complete(&["--retry"]);

    let exports = library.exports();
    assert_eq!(exports.len(), 1, "{exports:?}: {}", library.log());
    assert_eq!(library.exported(owed).len(), 1);
    assert!(!directory.join(PENDING).exists());
    // A recording finished before folder copies existed is never copied, and the retry
    // does not mark it as owed one.
    assert!(library.exported(old).is_empty());
    library.complete(&["--retry"]);
    assert_eq!(library.exports(), exports);
    assert!(library.exported(old).is_empty());
}
