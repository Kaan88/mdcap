//! The library's history as the search reads it ([`mdcap_model::search`]).
//!
//! Thin on purpose: what a list of captures means is decided in the model. Here a journal
//! entry becomes an item, and the two things only the system knows are asked for: the local
//! time and the size on disk.

use std::{fs, io, path::Path};

use mdcap_model::{
    journal::CaptureKind,
    search::{Item, Moment},
};

use crate::{HistoryEntry, history::confirmed_size, is_reparse_point, owned};

/// Every one of these captures as an item, in their order, for [`mdcap_model::search::Index::refresh`].
///
/// `moment` turns a capture's Unix time in milliseconds into local time; on Windows that is
/// `local_moment`. Sizes are not read here, because that opens every folder: measure captures
/// one at a time with [`on_disk`] afterwards.
pub fn search_items(entries: &[HistoryEntry], moment: impl Fn(u64) -> Moment) -> Vec<Item> {
    entries
        .iter()
        .map(|entry| {
            let capture = &entry.capture;
            let (width, height) = confirmed_size(capture);
            Item {
                id: capture.id,
                time_ms: capture.time_ms,
                taken: moment(capture.time_ms),
                recording: capture.kind == CaptureKind::Recording,
                app: capture.app.clone(),
                title: capture.title.clone(),
                starred: capture.starred,
                annotated: capture.annotated,
                width,
                height,
                duration_ms: capture.finished.map(|finished| finished.duration_ms),
                bytes: None,
                missing: entry.directory.is_none(),
            }
        })
        .collect()
}

/// What only a capture's folder says of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OnDisk {
    /// The bytes of its files.
    pub bytes: u64,
    /// An HDR original is kept beside the picture.
    pub hdr: bool,
}

/// Measures a capture. Opens its folder and none of its files; a capture with no folder takes
/// nothing.
pub fn on_disk(directory: Option<&Path>) -> io::Result<OnDisk> {
    let mut out = OnDisk::default();
    let Some(directory) = directory else {
        return Ok(out);
    };
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(out),
        Err(error) => return Err(error),
    };
    for file in entries {
        let file = file?;
        // The entry's own metadata: on Windows it comes with the listing, and follows no link.
        let metadata = match file.metadata() {
            Ok(metadata) => metadata,
            // Replaced while the folder was listed.
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if metadata.is_file() && !is_reparse_point(&metadata) {
            out.bytes = out.bytes.saturating_add(metadata.len());
            out.hdr |= file.file_name() == owned::ORIGINAL_HDR;
        }
    }
    Ok(out)
}

/// A Unix time in milliseconds on the clock on the wall. A time Windows cannot convert is
/// given in UTC, so that a damaged clock costs no capture its place in the list.
#[cfg(windows)]
pub fn local_moment(time_ms: u64) -> Moment {
    use mdcap_model::search::Day;
    crate::local_fields(time_ms)
        .ok()
        .and_then(|fields| {
            Some(Moment {
                day: Day::new(i32::try_from(fields.year).ok()?, fields.month, fields.day)?,
                minute: fields.hour * 60 + fields.minute,
            })
        })
        .unwrap_or_else(|| Moment::utc(time_ms))
}

/// The local day it is now, for the headings and for `today` in a search.
#[cfg(windows)]
pub fn today() -> mdcap_model::search::Day {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |passed| passed.as_millis() as u64);
    local_moment(now).day
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{History, history, tests::test_root};
    use mdcap_model::{
        geom::Rect,
        ids::CaptureId,
        journal::{self, Capture, Finished, Record},
        search::{Filter, Index, Query, View},
    };

    fn entry(capture: Capture) -> HistoryEntry {
        HistoryEntry {
            capture,
            directory: None,
            journal_uncertain: false,
            annotation_uncertain: false,
            stray_damage: false,
        }
    }

    #[test]
    fn an_entry_becomes_an_item() {
        let mut shot = Capture::new(CaptureId::new(5, 0), 86_400_000, CaptureKind::Screenshot);
        shot.app = "Fennel".into();
        shot.title = "Weekly orders".into();
        shot.width = 3840;
        shot.height = 2160;
        shot.starred = true;
        shot.annotated = true;
        shot.extras.used = vec!["selection=10,-20,812,460".into(), "outcome=copied".into()];
        let mut clip = Capture::new(CaptureId::new(4, 0), 0, CaptureKind::Recording);
        clip.width = 1920;
        clip.height = 1080;
        clip.finished = Some(Finished::new(41_000, 9));
        let mut unused = Capture::new(CaptureId::new(3, 0), 0, CaptureKind::Screenshot);
        unused.width = 100;
        unused.height = 50;
        unused.extras.used = vec!["selection=".into()];
        let history = History {
            entries: vec![
                HistoryEntry {
                    directory: Some("somewhere".into()),
                    ..entry(shot)
                },
                entry(clip),
                entry(unused),
            ],
            damaged: 0,
            stamp: None,
        };
        let items = search_items(&history.entries, Moment::utc);
        assert_eq!(items[0].taken.day.date(), (1970, 1, 2));
        // The picture's own size, not the desktop's it was cut from.
        assert_eq!((items[0].width, items[0].height), (812, 460));
        assert!(items[0].starred && items[0].annotated && !items[0].recording);
        assert!(!items[0].missing && items[1].missing);
        assert!(items[1].recording);
        assert_eq!((items[1].width, items[1].height), (1920, 1080));
        assert_eq!(items[1].duration_ms, Some(41_000));
        assert_eq!((items[2].width, items[2].height), (100, 50));
    }

    #[test]
    fn a_library_on_disk_is_listed_searched_and_measured() {
        let root = test_root("shelf");
        let bounds = Rect::new(0, 0, 1, 1);
        let coverage = [bounds];
        let mut shot = crate::tests::sample(bounds, &coverage);
        shot.fields.app = "Fennel".into();
        shot.fields.title = "İstanbul".into();
        let first = crate::store_fast(&root, &shot, &[0]).unwrap();
        shot.fields.title = "Other".into();
        let second = crate::store_fast(&root, &shot, &[0]).unwrap();
        let read = history(&root).unwrap();
        let mut index = Index::new();
        assert!(index.refresh(search_items(&read.entries, Moment::utc)));
        assert!(!index.refresh(search_items(&read.entries, Moment::utc)));
        let today = Moment::utc(0).day;
        assert_eq!(
            index.list(&View::default(), today).ids,
            [second.id, first.id]
        );
        let view = View {
            query: Query::parse("istanbul", today),
            ..View::default()
        };
        assert_eq!(index.list(&view, today).ids, [first.id]);

        let entry = read
            .entries
            .iter()
            .find(|entry| entry.capture.id == first.id)
            .unwrap();
        let expected: u64 = fs::read_dir(&first.directory)
            .unwrap()
            .map(|file| file.unwrap().metadata().unwrap().len())
            .sum();
        assert!(expected > 0);
        let measured = || on_disk(entry.directory.as_deref()).unwrap();
        assert_eq!(
            measured(),
            OnDisk {
                bytes: expected,
                hdr: false
            }
        );
        fs::write(first.directory.join(owned::ORIGINAL_HDR), [0; 12]).unwrap();
        assert_eq!(
            measured(),
            OnDisk {
                bytes: expected + 12,
                hdr: true
            }
        );
        index.set_bytes(first.id, expected);
        assert_eq!(index.storage().bytes, expected);
        fs::remove_dir_all(&first.directory).unwrap();
        assert_eq!(measured(), OnDisk::default());
        let read = history(&root).unwrap();
        index.refresh(search_items(&read.entries, Moment::utc));
        assert!(index.get(first.id).unwrap().missing);
        assert_eq!(index.counts().of(Filter::All), 2);
        fs::remove_dir_all(root).unwrap();
    }

    /// A star and a delete are seen by the page at its next look at the library.
    #[test]
    fn the_index_follows_what_the_user_does() {
        let root = test_root("shelf-acts");
        let bounds = Rect::new(0, 0, 1, 1);
        let coverage = [bounds];
        let shot = crate::tests::sample(bounds, &coverage);
        let ids: Vec<CaptureId> = (0..3)
            .map(|_| crate::store_fast(&root, &shot, &[0]).unwrap().id)
            .collect();
        let mut index = Index::new();
        let read = |index: &mut Index| {
            index.refresh(search_items(&history(&root).unwrap().entries, Moment::utc))
        };
        read(&mut index);
        let write = |record: Record| {
            let mut text = fs::read_to_string(root.join("journal.txt")).unwrap();
            text.push_str(&journal::encode(&record));
            fs::write(root.join("journal.txt"), text).unwrap();
        };
        write(Record::Starred {
            id: ids[0],
            starred: true,
            extra: vec![],
        });
        assert!(read(&mut index));
        assert!(index.get(ids[0]).unwrap().starred);
        index.hide(&ids[1..2]);
        assert!(!read(&mut index), "hiding writes nothing");
        assert_eq!(index.hidden(), &ids[1..2]);
        write(Record::Deleted {
            id: ids[1],
            extra: vec![],
        });
        assert!(read(&mut index));
        assert!(index.hidden().is_empty() && index.get(ids[1]).is_none());
        assert_eq!(index.counts().of(Filter::All), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn records_of_an_unknown_kind_are_not_listed() {
        let root = test_root("shelf-kind");
        fs::create_dir_all(&root).unwrap();
        let created = journal::encode(&Record::Created {
            id: CaptureId::new(1, 0),
            time_ms: 1,
            kind: CaptureKind::Other("pin".into()),
            width: 1,
            height: 1,
            app: String::new(),
            title: String::new(),
            taken: String::new(),
            extra: vec![],
        });
        fs::write(
            root.join("journal.txt"),
            format!("{}{created}", journal::header()),
        )
        .unwrap();
        assert!(search_items(&history(&root).unwrap().entries, Moment::utc).is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn local_time_is_the_one_the_folders_are_named_by() {
        let time_ms = 1_765_000_000_000;
        let fields = crate::local_fields(time_ms).unwrap();
        let moment = local_moment(time_ms);
        assert_eq!(
            moment.day.date(),
            (fields.year as i32, fields.month, fields.day)
        );
        assert_eq!(moment.minute, fields.hour * 60 + fields.minute);
        assert_eq!(local_moment(u64::MAX), Moment::utc(u64::MAX));
        assert!(today().date().0 >= 2025);
    }
}
