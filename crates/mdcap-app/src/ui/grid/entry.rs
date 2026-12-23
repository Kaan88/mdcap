//! From the library's record of a capture to the grid's.

use std::collections::HashSet;

use mdcap_library::{HistoryEntry, OnDisk};
use mdcap_model::{ids::CaptureId, journal::Capture, search::Item};

/// How a capture that names no program is listed.
const NO_PROGRAM: &str = "No program";

/// Whether a screenshot is all of what the displays showed: it is of no program then.
fn is_whole_screen(capture: &Capture) -> bool {
    let field = |fields: &[String], key: &str| {
        let value = fields.iter().find_map(|field| field.strip_prefix(key));
        value.map(str::to_owned)
    };
    let taken = field(&capture.extras.created, "region=");
    taken.is_some() && taken == field(&capture.extras.used, "selection=")
}

/// The captures as the page lists them, and those with an HDR original. `known` is what was
/// found in a capture's folder; one that was not looked at yet comes without its size.
pub(crate) fn items(
    entries: &[HistoryEntry],
    known: impl Fn(CaptureId) -> Option<OnDisk>,
) -> (Vec<Item>, HashSet<CaptureId>) {
    let mut hdr = HashSet::new();
    let mut items = mdcap_library::search_items(entries, mdcap_library::local_moment);
    for (item, entry) in items.iter_mut().zip(entries) {
        let capture = &entry.capture;
        item.app = match capture.app.trim() {
            "" if is_whole_screen(capture) => "Whole screen".into(),
            "" => NO_PROGRAM.into(),
            app => app.into(),
        };
        if let Some(found) = known(item.id) {
            let written = capture.finished.map_or(0, |finished| finished.bytes);
            item.bytes = Some(found.bytes.max(written));
            if found.hdr {
                hdr.insert(item.id);
            }
        }
    }
    (items, hdr)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_model::journal::{CaptureKind, Finished};

    #[test]
    fn a_screenshot_of_everything_is_the_whole_screens() {
        let mut capture = Capture::new(CaptureId::new(1, 1), 1, CaptureKind::Screenshot);
        capture.extras.created = vec!["region=0,0,1920,1080".into()];
        assert!(!is_whole_screen(&capture));
        capture.extras.used = vec!["selection=0,0,800,600".into()];
        assert!(!is_whole_screen(&capture));
        capture.extras.used = vec!["selection=0,0,1920,1080".into()];
        assert!(is_whole_screen(&capture));
    }

    #[test]
    fn an_entry_brings_its_marks_and_what_its_folder_holds() {
        let entry = |time_ms: u64, app: &str| {
            let id = CaptureId::new(time_ms, 1);
            let mut capture = Capture::new(id, time_ms, CaptureKind::Recording);
            capture.app = app.into();
            capture.finished = Some(Finished::new(41_000, 7));
            HistoryEntry {
                capture,
                directory: None,
                journal_uncertain: false,
                annotation_uncertain: false,
                stray_damage: false,
            }
        };
        let time_ms = 1_797_000_000_000;
        let entries = [entry(time_ms, " Reel "), entry(time_ms - 1, "")];
        let first = entries[0].capture.id;
        let found = OnDisk {
            bytes: 42,
            hdr: true,
        };
        let (items, hdr) = items(&entries, |id| (id == first).then_some(found));
        assert_eq!(hdr, HashSet::from([first]));
        assert_eq!((items[0].bytes, items[1].bytes), (Some(42), None));
        assert_eq!(
            (items[0].app.as_str(), items[1].app.as_str()),
            ("Reel", NO_PROGRAM)
        );
        assert!(items[0].recording && items[0].missing);
        assert_eq!(items[0].taken.day.date().0, 2026);
        // A folder that could not be read takes what the recorder said it wrote.
        let (items, _) = super::items(&entries, |_| Some(OnDisk::default()));
        assert_eq!(items[0].bytes, Some(7));
    }
}
