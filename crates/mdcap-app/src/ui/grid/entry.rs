//! From the library's record of a capture to the grid's.

use std::io;

use mdcap_library::HistoryEntry;
use mdcap_model::grid::{Item, days::Date};
use mdcap_model::journal::CaptureKind;

/// What only the capture's folder says of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct OnDisk {
    pub bytes: u64,
    /// An HDR original is kept beside the picture.
    pub hdr: bool,
}

/// Adds up a capture's files. It reads its folder, so it belongs on the worker that reads the
/// library; the page lists the captures without it until it is known.
pub(crate) fn on_disk(entry: &HistoryEntry) -> io::Result<OnDisk> {
    let mut out = OnDisk::default();
    let Some(directory) = &entry.directory else {
        return Ok(out);
    };
    for file in std::fs::read_dir(directory)? {
        let file = file?;
        // The entry's own metadata: on Windows it comes with the listing, and follows no link.
        let metadata = file.metadata()?;
        if metadata.is_file() {
            out.bytes = out.bytes.saturating_add(metadata.len());
            out.hdr |= file.file_name() == mdcap_library::owned::ORIGINAL_HDR;
        }
    }
    Ok(out)
}

/// A capture as the grid lists it. One whose time cannot be read as a date is listed under the
/// first day there is.
pub(crate) fn item(entry: &HistoryEntry, on_disk: OnDisk) -> Item {
    let capture = &entry.capture;
    let when = mdcap_library::local_fields(capture.time_ms).unwrap_or_default();
    Item {
        id: capture.id,
        recording: capture.kind == CaptureKind::Recording,
        title: capture.title.clone(),
        program: capture.app.clone(),
        date: Date::new(when.year as i32, when.month, when.day),
        hour: when.hour,
        minute: when.minute,
        width: capture.width,
        height: capture.height,
        length_ms: capture.finished.map(|finished| finished.duration_ms),
        hdr: on_disk.hdr,
        starred: capture.starred,
        annotated: capture.annotated,
        missing: entry.directory.is_none(),
        bytes: on_disk
            .bytes
            .max(capture.finished.map_or(0, |finished| finished.bytes)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_model::ids::CaptureId;
    use mdcap_model::journal::{Capture, Finished};

    #[test]
    fn an_entry_brings_its_marks_and_what_its_folder_holds() {
        let directory = std::env::temp_dir().join(format!("mdcap-grid-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("original.png"), [0; 30]).unwrap();
        std::fs::write(directory.join(mdcap_library::owned::ORIGINAL_HDR), [0; 12]).unwrap();
        let time_ms = 1_797_000_000_000;
        let mut capture = Capture::new(CaptureId::new(time_ms, 1), time_ms, CaptureKind::Recording);
        capture.starred = true;
        capture.app = "Reel".into();
        capture.finished = Some(Finished::new(41_000, 7));
        let mut entry = HistoryEntry {
            capture,
            directory: Some(directory.clone()),
            journal_uncertain: false,
            annotation_uncertain: false,
            stray_damage: false,
        };
        let found = on_disk(&entry).unwrap();
        assert_eq!(
            found,
            OnDisk {
                bytes: 42,
                hdr: true
            }
        );
        let listed = item(&entry, found);
        assert!(listed.recording && listed.starred && listed.hdr && !listed.missing);
        assert_eq!((listed.bytes, listed.length_ms), (42, Some(41_000)));
        assert_eq!((listed.date.year, listed.date.month), (2026, 12));
        std::fs::remove_dir_all(&directory).unwrap();
        assert!(on_disk(&entry).is_err());
        entry.directory = None;
        assert_eq!(on_disk(&entry).unwrap(), OnDisk::default());
        assert!(item(&entry, OnDisk::default()).missing);
    }
}
