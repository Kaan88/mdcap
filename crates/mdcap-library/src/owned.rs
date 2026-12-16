//! The names of the files mdcap writes into a capture's folder: one list, used by the code
//! that writes them and by the cleanup that deletes them.
//!
//! Cleanup deletes a capture's folder only when every entry in it has exactly a name from
//! this list for the capture's kind (`retention`, "Ownership"). A writer that used a name
//! of its own would make every capture it touched impossible to clean, and under a size
//! limit one such older capture stops the cleanup of all newer ones. So:
//!
//! - a writer takes the name of a per-capture file from the constants here, never from a
//!   string of its own;
//! - **adding a per-capture file means adding its constant and listing it in
//!   [`SCREENSHOT`] or [`RECORDING`]**, nothing else: cleanup, discard and the regression
//!   test (`a_capture_written_by_every_writer_is_cleaned`) follow the lists.
//!
//! A name is never removed from a list while any released build may have written it.

use mdcap_model::journal::CaptureKind;

/// The capture's own record: time, kind, source, what was saved and why.
pub const META: &str = "meta.txt";

/// The GDI copy at the key, every display.
pub const ORIGINAL: &str = "original.png";
/// The pointer's picture.
pub const POINTER: &str = "pointer.png";
/// The rebuilt or live selection: what was copied and saved.
pub const EXACT: &str = "exact.png";
/// The delivered selection when no folder copy exists to hand out as a file.
pub const DELIVERY: &str = "capture.png";
/// The selection's HDR pixels.
pub const ORIGINAL_HDR: &str = "original.jxr";
/// The screenshot's thumbnail.
pub const SCREENSHOT_THUMB: &str = "thumb.png";
/// A screenshot's folder-copy note. No build writes it any more (nothing ever read it); it
/// stays listed so the captures that hold one can still be cleaned.
pub const LEGACY_FOLDER_COPY: &str = "folder-copy.txt";

/// The trim, and its lock and quarantine names.
pub const CUTS: &str = "cuts.txt";
pub const CUTS_LOCK: &str = "cuts.txt.lock";
pub const CUTS_CORRUPT: &str = "cuts.txt.corrupt";
/// Frames for the timeline.
pub const STRIP: &str = "strip.png";

/// Every fixed name a screenshot's writers use. Its annotation files are not here: they are
/// the annotation store's (`annotations::SIDECARS`), and cleanup checks what each holds,
/// not only its name.
pub const SCREENSHOT: &[&str] = &[
    ORIGINAL,
    META,
    POINTER,
    EXACT,
    DELIVERY,
    ORIGINAL_HDR,
    SCREENSHOT_THUMB,
    LEGACY_FOLDER_COPY,
];

/// Every name a recording's writers use. A folder still holding [`crate::PENDING`] owes a
/// folder copy, and cleanup keeps it whatever else it holds.
pub const RECORDING: &[&str] = &[
    crate::CLIP_FILE,
    crate::recording::PART_FILE,
    crate::verified_rewrite::RECEIPT,
    crate::completion::PENDING,
    META,
    CUTS,
    CUTS_LOCK,
    CUTS_CORRUPT,
    STRIP,
    crate::THUMBNAIL,
    crate::THUMBNAIL_FAILURES,
    crate::LEGACY_THUMBNAIL_MARKER,
    crate::completion::THUMBNAIL_TIMEOUTS,
    crate::completion::THUMBNAIL_LOCK,
];

/// Whether `name` is the temporary a durable write (`write_through`) creates beside the file
/// it replaces, `.mdcap-<pid>-<n>.tmp`, which a crash can leave behind. Owned by either kind.
pub fn is_write_temp(name: &str) -> bool {
    name.strip_prefix(".mdcap-")
        .and_then(|tail| tail.strip_suffix(".tmp"))
        .and_then(|numbers| numbers.split_once('-'))
        .is_some_and(|(pid, n)| canonical_number(pid) && canonical_number(n))
}

/// Whether `name` is the temporary the trim's writer replaces `cuts.txt` (or writes
/// `cuts.txt.corrupt`) through, `cuts.txt.<pid>.<serial>.tmp`, which a crash can leave.
pub fn is_cuts_temp(name: &str) -> bool {
    name.strip_prefix(CUTS)
        .and_then(|tail| tail.strip_prefix('.'))
        .and_then(|tail| tail.strip_suffix(".tmp"))
        .and_then(|numbers| numbers.split_once('.'))
        .is_some_and(|(pid, serial)| {
            canonical_number(pid) && pid != "0" && canonical_number(serial)
        })
}

fn canonical_number(text: &str) -> bool {
    text.parse::<u64>().is_ok_and(|n| n.to_string() == text)
}

/// Exactly the names mdcap's writers give the files of a capture of this kind; `None` for a
/// kind this version does not know, whose folders are never cleaned.
pub fn names(kind: &CaptureKind) -> Option<&'static [&'static str]> {
    match kind {
        CaptureKind::Screenshot => Some(SCREENSHOT),
        CaptureKind::Recording => Some(RECORDING),
        CaptureKind::Other(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lists_hold_plain_distinct_names() {
        for list in [SCREENSHOT, RECORDING] {
            let mut seen = std::collections::BTreeSet::new();
            for name in list {
                assert!(seen.insert(name.to_ascii_lowercase()), "{name} twice");
                assert!(
                    !name.is_empty() && !name.contains(['/', '\\', ':']) && *name != "..",
                    "{name}"
                );
            }
        }
        assert_eq!(names(&CaptureKind::Screenshot), Some(SCREENSHOT));
        assert_eq!(names(&CaptureKind::Recording), Some(RECORDING));
        assert_eq!(names(&CaptureKind::Other("pin".into())), None);
    }

    #[test]
    fn only_the_durable_writes_temporary_is_one() {
        assert!(is_write_temp(".mdcap-1234-0.tmp"));
        assert!(is_write_temp(".mdcap-1-18.tmp"));
        for name in [
            ".mdcap-1234.tmp",
            ".mdcap-01-0.tmp",
            ".mdcap--0.tmp",
            ".mdcap-1-0.tmp.bak",
            "mdcap-1-0.tmp",
            ".mdcap-1-x.tmp",
        ] {
            assert!(!is_write_temp(name), "{name}");
        }
        assert!(is_cuts_temp("cuts.txt.123.0.tmp"));
        for name in [
            "cuts.txt.123.tmp",
            "cuts.txt.0.0.tmp",
            "cuts.txt.0123.0.tmp",
            "cuts.txt.123.x.tmp",
            "cuts.txt.123.0.tmp.bak",
            "cuts.txt.backup",
        ] {
            assert!(!is_cuts_temp(name), "{name}");
        }
    }
}
