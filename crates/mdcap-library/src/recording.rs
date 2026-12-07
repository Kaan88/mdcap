//! The start transaction of a recording (plan step R1).
//!
//! After the recorder accepts a start it calls [`start_recording`], which publishes in this
//! order, each step flushed before the next:
//!
//! 1. the id, allocated under the journal lock from the same high-water mark as screenshots;
//! 2. the typed marker `tmp/<id>.recording`, naming the folder and held locked as the
//!    recorder's lease for as long as the recording runs;
//! 3. the folder and its `meta.txt` (`kind=recording`);
//! 4. the journal line `created` with kind `recording`.
//!
//! It does not create `clip.part.mp4`: the fragment writer does (R2). Arming and cancelling
//! before Accept write nothing, so they never call this. Screenshot recovery only looks at
//! `.pending` and `.quarantine` markers, so it never adopts or removes a recording folder;
//! nothing here deletes anything. Finishing and recovery (R3a, R3b) retire the marker.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
};

use mdcap_model::{
    geom::Rect,
    ids::CaptureId,
    journal::{self, CaptureKind, Record},
    names::Fields,
};

use crate::{
    Reservation, append, journal as read_journal, journal_tail, lock, provenance, rect_text,
    reserve, reserved_path, sync_capture_dirs, write_new,
};

/// The extension of a recording's marker in `tmp`.
pub(crate) const MARKER_EXTENSION: &str = "recording";

/// The name of the fragmented file while it is being written (created by R2, not here).
pub const PART_FILE: &str = "clip.part.mp4";

/// What the recorder knows when a start is accepted.
pub struct RecordingStart<'a> {
    /// Unix timestamp in milliseconds.
    pub time_ms: u64,
    /// Local date and time, source program and title.
    pub fields: Fields,
    /// The recorded area in desktop device pixels (a window's or display's bounds for those).
    pub region: Rect,
    /// How the frames are taken, for the journal, e.g. `wgc`.
    pub source: &'a str,
    /// Further `key=value` lines for `meta.txt` (codec, rates, sound); each ends with `\n`.
    pub extra_meta: &'a str,
}

/// A recording whose marker, folder, metadata and journal line are all durable.
///
/// The marker file stays open and locked as the lease while this value lives. Dropping it
/// releases the lease but leaves the marker, which only finishing or recovery removes.
pub struct StartedRecording {
    /// The id, also the end of the folder name.
    pub id: CaptureId,
    /// The capture folder.
    pub directory: PathBuf,
    /// `tmp/<id>.recording`.
    pub marker: PathBuf,
    /// The locked marker: the live recorder's lease.
    pub lease: File,
}

impl StartedRecording {
    /// Where the fragment writer creates the part file.
    pub fn part_path(&self) -> PathBuf {
        self.directory.join(PART_FILE)
    }
}

/// The publication points of the start transaction, for crash tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    HighWater,
    Marker,
    Directory,
    Metadata,
    Flushed,
    Journal,
}

/// Runs the start transaction. See the module notes for the order.
pub fn start_recording(root: &Path, start: &RecordingStart<'_>) -> io::Result<StartedRecording> {
    start_with(root, start, |_| Ok(()))
}

pub(crate) fn start_with(
    root: &Path,
    start: &RecordingStart<'_>,
    checkpoint: impl Fn(Step) -> io::Result<()>,
) -> io::Result<StartedRecording> {
    if start.region.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "A recording needs a non-empty region",
        ));
    }
    fs::create_dir_all(root)?;
    let f = &start.fields;
    let day = root
        .join(format!("{:04}", f.year))
        .join(format!("{:02}", f.month))
        .join(format!("{:02}", f.day));
    fs::create_dir_all(&day)?;
    let Reservation {
        id,
        directory,
        marker,
        file: lease,
    } = reserve(root, &day, start.time_ms, f, MARKER_EXTENSION, || {
        checkpoint(Step::HighWater)
    })?;
    checkpoint(Step::Marker)?;
    fs::create_dir(&directory)?;
    checkpoint(Step::Directory)?;
    let meta = format!(
        "id={}\ntime_ms={}\nkind=recording\nregion={}\nsource_kind={}\n{}{}",
        id.to_text(),
        start.time_ms,
        rect_text(start.region),
        crate::clean(start.source),
        provenance(&f.app, &f.title, None),
        start.extra_meta
    );
    write_new(&directory.join("meta.txt"), meta.as_bytes())?;
    checkpoint(Step::Metadata)?;
    sync_capture_dirs(root, &directory)?;
    checkpoint(Step::Flushed)?;
    {
        let _lock = lock(root)?;
        let (mut file, tail) = journal_tail(root)?;
        append(
            &mut file,
            &tail,
            [Record::Created {
                id,
                time_ms: start.time_ms,
                kind: CaptureKind::Recording,
                width: start.region.w as u32,
                height: start.region.h as u32,
                app: f.app.clone(),
                title: f.title.clone(),
                taken: start.source.into(),
                extra: vec![],
            }],
        )?;
    }
    checkpoint(Step::Journal)?;
    Ok(StartedRecording {
        id,
        directory,
        marker,
        lease,
    })
}

/// A recording marker found in `tmp`, as the later recovery step (R3b) needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnfinishedRecording {
    /// The id from the marker's name.
    pub id: CaptureId,
    /// The marker file.
    pub marker: PathBuf,
    /// The folder the marker names, when its contents are valid.
    pub directory: Option<PathBuf>,
    /// Whether the journal holds its `created` line (one logical entry).
    pub journaled: bool,
    /// Whether the journal deleted it.
    pub deleted: bool,
    /// Whether a live recorder still holds the lease.
    pub leased: bool,
}

/// Lists the recording markers without changing anything. Running it twice gives the same answer.
pub fn unfinished_recordings(root: &Path) -> io::Result<Vec<UnfinishedRecording>> {
    let tmp = root.join("tmp");
    let entries = match fs::read_dir(&tmp) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some(MARKER_EXTENSION)
            || !entry.file_type()?.is_file()
        {
            continue;
        }
        let Some(id) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(CaptureId::parse)
        else {
            continue;
        };
        let mut file = OpenOptions::new().read(true).write(true).open(&path)?;
        let leased = match file.try_lock() {
            Ok(()) => false,
            Err(fs::TryLockError::WouldBlock) => true,
            Err(fs::TryLockError::Error(error)) => return Err(error),
        };
        let directory = if leased {
            None
        } else {
            let mut text = String::new();
            match file.read_to_string(&mut text) {
                Ok(_) => reserved_path(&text, id).map(|p| root.join(p)),
                Err(error) if error.kind() == io::ErrorKind::InvalidData => None,
                Err(error) => return Err(error),
            }
        };
        found.push((id, path, directory, leased));
    }
    let bytes = {
        let _lock = lock(root)?;
        read_journal(root)?.1
    };
    let text = String::from_utf8_lossy(&bytes);
    let state = journal::replay(&text);
    let mut deleted = std::collections::BTreeSet::new();
    let mut created = std::collections::BTreeSet::new();
    for line in text.lines() {
        match journal::decode_line(line) {
            Ok(Record::Deleted { id, .. }) => {
                deleted.insert(id);
            }
            Ok(Record::Created { id, .. }) => {
                created.insert(id);
            }
            _ => {}
        }
    }
    let mut list: Vec<_> = found
        .into_iter()
        .map(|(id, marker, directory, leased)| UnfinishedRecording {
            id,
            marker,
            directory,
            journaled: created.contains(&id) || state.get(id).is_some(),
            deleted: deleted.contains(&id),
            leased,
        })
        .collect();
    list.sort_by_key(|r| r.id);
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Shot, recover, store};
    use std::sync::{Arc, Barrier};

    fn test_root(label: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "test-rec-{label}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ))
    }

    fn fields() -> Fields {
        Fields {
            year: 2026,
            month: 12,
            day: 4,
            app: "Edge".into(),
            title: "A page".into(),
            ..Fields::default()
        }
    }

    fn sample() -> RecordingStart<'static> {
        RecordingStart {
            time_ms: 10,
            fields: fields(),
            region: Rect::new(0, 0, 640, 360),
            source: "wgc",
            extra_meta: "codec=h264\n",
        }
    }

    fn shot(bounds: &[Rect]) -> Shot<'_> {
        Shot {
            time_ms: 10,
            fields: fields(),
            bounds: bounds[0],
            pointer: None,
            displays: "",
            coverage: bounds,
            cursor: None,
        }
    }

    fn created_lines(root: &Path, id: CaptureId) -> Vec<CaptureKind> {
        let text = fs::read_to_string(root.join("journal.txt")).unwrap_or_default();
        text.lines()
            .filter_map(|line| match journal::decode_line(line) {
                Ok(Record::Created {
                    id: found, kind, ..
                }) if found == id => Some(kind),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn start_publishes_marker_meta_and_one_journal_line_without_the_part() {
        let root = test_root("start");
        let started = start_recording(&root, &sample()).unwrap();
        assert!(
            started
                .marker
                .ends_with(format!("tmp/{}.recording", started.id))
        );
        let meta = fs::read_to_string(started.directory.join("meta.txt")).unwrap();
        assert!(meta.contains("kind=recording\n") && meta.contains("codec=h264\n"));
        assert!(meta.contains(&format!("id={}\n", started.id)));
        assert!(!started.part_path().exists());
        assert_eq!(fs::read_dir(&started.directory).unwrap().count(), 1);
        assert_eq!(created_lines(&root, started.id), [CaptureKind::Recording]);
        let state = journal::replay(&fs::read_to_string(root.join("journal.txt")).unwrap());
        let capture = state.get(started.id).unwrap();
        assert_eq!((capture.width, capture.height), (640, 360));
        assert!(capture.finished.is_none());
        let listed = unfinished_recordings(&root).unwrap();
        assert_eq!(listed.len(), 1);
        assert!(listed[0].leased && listed[0].journaled);
        let id = started.id;
        drop(started);
        let listed = unfinished_recordings(&root).unwrap();
        assert!(!listed[0].leased);
        assert_eq!(
            listed[0].directory.as_deref().map(|d| d.exists()),
            Some(true)
        );
        assert_eq!(listed[0].id, id);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn empty_region_writes_nothing() {
        let root = test_root("empty");
        let mut start = sample();
        start.region = Rect::new(0, 0, 0, 10);
        assert!(start_recording(&root, &start).is_err());
        assert!(!root.exists());
    }

    #[test]
    fn interrupt_at_each_point_then_recover_twice_keeps_the_recording() {
        let steps = [
            Step::HighWater,
            Step::Marker,
            Step::Directory,
            Step::Metadata,
            Step::Flushed,
            Step::Journal,
        ];
        let parent = test_root("interrupt");
        for stop in steps {
            let root = parent.join(format!("{stop:?}"));
            let result = start_with(&root, &sample(), |step| {
                if step == stop {
                    Err(io::Error::other("interrupted"))
                } else {
                    Ok(())
                }
            });
            assert!(result.is_err(), "{stop:?}");
            let id = CaptureId::parse(
                fs::read_to_string(root.join("id-high-water"))
                    .unwrap()
                    .trim(),
            )
            .unwrap();
            let directory = root.join(format!("2026/12/04/000000-{id}"));
            let marker = root.join(format!("tmp/{id}.recording"));
            let before_dir = directory.exists();
            let before_meta = fs::read(directory.join("meta.txt")).ok();
            for _ in 0..2 {
                recover(&root, None).unwrap();
                assert_eq!(directory.exists(), before_dir, "{stop:?}");
                assert_eq!(fs::read(directory.join("meta.txt")).ok(), before_meta);
                assert_eq!(marker.exists(), stop != Step::HighWater, "{stop:?}");
                let expected: &[CaptureKind] = if stop == Step::Journal {
                    &[CaptureKind::Recording]
                } else {
                    &[]
                };
                assert_eq!(created_lines(&root, id), expected, "{stop:?}");
                let listed = unfinished_recordings(&root).unwrap();
                assert_eq!(listed.len(), usize::from(stop != Step::HighWater));
                if let Some(entry) = listed.first() {
                    assert_eq!(entry.id, id);
                    assert_eq!(entry.journaled, stop == Step::Journal);
                    assert!(!entry.leased);
                    assert_eq!(entry.directory.as_ref(), Some(&directory));
                }
            }
            assert!(!root.join("damaged").exists());
            let bounds = [Rect::new(0, 0, 1, 1)];
            let next = store(&root, &shot(&bounds), &[0]).unwrap();
            assert!(next.id > id);
            let again = start_recording(&root, &sample()).unwrap();
            assert!(again.id > next.id);
        }
        fs::remove_dir_all(parent).unwrap();
    }

    #[test]
    fn screenshots_and_recordings_racing_get_unique_ids_and_one_entry_each() {
        let root = test_root("race");
        fs::create_dir_all(&root).unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let recorder = {
            let (root, barrier) = (root.clone(), barrier.clone());
            std::thread::spawn(move || {
                barrier.wait();
                (0..8)
                    .map(|_| start_recording(&root, &sample()).unwrap().id)
                    .collect::<Vec<_>>()
            })
        };
        barrier.wait();
        let bounds = [Rect::new(0, 0, 1, 1)];
        let shots: Vec<_> = (0..8)
            .map(|_| store(&root, &shot(&bounds), &[0]).unwrap().id)
            .collect();
        let recordings = recorder.join().unwrap();
        recover(&root, None).unwrap();
        let mut all: Vec<_> = shots.iter().chain(&recordings).copied().collect();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), 16);
        for id in &recordings {
            assert_eq!(created_lines(&root, *id), [CaptureKind::Recording]);
        }
        for id in &shots {
            assert_eq!(created_lines(&root, *id), [CaptureKind::Screenshot]);
        }
        assert_eq!(unfinished_recordings(&root).unwrap().len(), 8);
        fs::remove_dir_all(root).unwrap();
    }
}
