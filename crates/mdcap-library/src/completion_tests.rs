use super::*;
use crate::{RecordingStart, start_recording};
use mdcap_model::{geom::Rect, names::Fields};
use std::{
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    sync::atomic::{AtomicU32, Ordering},
    sync::{Arc, Barrier},
};
use windows::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;

const PLENTY: u64 = u64::MAX;
const CLIP: &[u8] = b"recording bytes";
const LENGTH: u64 = CLIP.len() as u64;
const STEP_WAIT: Duration = Duration::from_secs(2);

/// Free bytes, and whether the destination is on the library's volume.
struct Space(u64, bool);
impl FreeSpace for Space {
    fn free_bytes(&self, _: &Path) -> io::Result<u64> {
        Ok(self.0)
    }
    fn same_volume(&self, _: &Path, _: &Path) -> bool {
        self.1
    }
}

/// A volume that gives no file ID a rename keeps, as FAT and exFAT do.
fn no_identity(_: &File) -> Option<Identity> {
    None
}

fn sample(fields: Fields) -> RecordingStart<'static> {
    RecordingStart {
        time_ms: 100,
        fields,
        region: Rect::new(0, 0, 10, 10),
        source: "test",
        extra_meta: "",
    }
}

/// A finished recording that owes a folder copy.
fn finished(root: &Path, fields: Fields) -> CaptureId {
    let start = start_recording(root, &sample(fields)).unwrap();
    fs::write(start.directory.join(CLIP_FILE), CLIP).unwrap();
    {
        let _lock = crate::recording::lock_journal(root).unwrap();
        let (mut journal, tail) = journal_tail(root).unwrap();
        append(
            &mut journal,
            &tail,
            [Record::Finished {
                id: start.id,
                duration_ms: 100,
                bytes: LENGTH,
                extra: vec![],
            }],
        )
        .unwrap();
    }
    mark_export_pending(&start.directory).unwrap();
    let id = start.id;
    start.retire(root).unwrap();
    id
}

/// A recording still being recorded: created, never finished.
fn unfinished(root: &Path) -> CaptureId {
    let start = start_recording(root, &sample(Fields::default())).unwrap();
    fs::write(start.directory.join(PENDING), "pending\n").unwrap();
    start.id
}

struct Fixture {
    root: PathBuf,
    dir: PathBuf,
    dest: PathBuf,
    id: CaptureId,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!(
            "mdcap-export-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let id = finished(&root, Fields::default());
        let dir = crate::recording_clip(&root, id).unwrap().unwrap();
        Self {
            dir: dir.parent().unwrap().to_path_buf(),
            dest: root.join("destination"),
            root,
            id,
        }
    }

    fn pending(&self) -> PathBuf {
        self.dir.join(PENDING)
    }

    fn stage(&self) -> PathBuf {
        self.dest.join(format!(".mdcap-export-{}.tmp", self.id))
    }

    fn receipt(&self) -> PathBuf {
        receipt_path(&self.root, self.id)
    }

    fn owned_stage(&self, id: CaptureId, bytes: &[u8]) -> PathBuf {
        fs::create_dir_all(&self.dest).unwrap();
        let (path, mut file) = allocate_stage(&self.dest, id).unwrap();
        file.write_all(bytes).unwrap();
        file.sync_all().unwrap();
        let intent = Intent {
            stage: path.file_name().unwrap().to_str().unwrap().into(),
            stage_identity: Some(named_identity(&file).unwrap()),
            destination_identity: Some(directory_identity(&self.dest).unwrap()),
            ..Intent::staging(id, &self.dest)
        };
        write_receipt(&receipt_path(&self.root, id), &intent).unwrap();
        path
    }

    fn journal_export_obligation(&self) {
        let _lock = crate::recording::lock_journal(&self.root).unwrap();
        let (mut journal, tail) = journal_tail(&self.root).unwrap();
        append(
            &mut journal,
            &tail,
            [Record::Finished {
                id: self.id,
                duration_ms: 100,
                bytes: LENGTH,
                extra: vec![EXPORT_OWED.into()],
            }],
        )
        .unwrap();
    }

    fn run(&self, free: u64) -> io::Result<ExportOutcome> {
        export_unverified(
            &ExportLock::acquire(&self.root)?,
            &self.root,
            &self.dir,
            self.id,
            &self.dest,
            "clip",
            &Space(free, true),
        )
    }

    fn export(
        &self,
        space: &dyn FreeSpace,
        identity: fn(&File) -> Option<Identity>,
        checkpoint: impl FnMut(Step) -> io::Result<()>,
    ) -> io::Result<ExportOutcome> {
        self.export_waiting(space, identity, STEP_WAIT, checkpoint)
    }

    #[allow(clippy::too_many_arguments)]
    fn export_waiting(
        &self,
        space: &dyn FreeSpace,
        identity: fn(&File) -> Option<Identity>,
        wait: Duration,
        checkpoint: impl FnMut(Step) -> io::Result<()>,
    ) -> io::Result<ExportOutcome> {
        export_with(
            &ExportLock::acquire(&self.root)?,
            &self.root,
            &self.dir,
            self.id,
            &self.dest,
            None,
            "clip",
            space,
            identity,
            wait,
            checkpoint,
        )
    }

    /// What a later pass still owes this recording: (export, thumbnail).
    fn owed(&self) -> Vec<(bool, bool)> {
        owed(&self.root, self.id)
    }

    fn exported(&self) -> usize {
        fs::read_to_string(self.root.join("journal.txt"))
            .unwrap()
            .lines()
            .filter(|line| {
                matches!(journal::decode_line(line), Ok(Record::Exported { id, .. }) if id == self.id)
            })
            .count()
    }

    fn journal_exported(&self, path: &str) {
        let _lock = crate::recording::lock_journal(&self.root).unwrap();
        let (mut journal, tail) = journal_tail(&self.root).unwrap();
        append(
            &mut journal,
            &tail,
            [Record::Exported {
                id: self.id,
                path: path.into(),
                extra: vec![],
            }],
        )
        .unwrap();
    }

    /// The names in the destination, sorted; none before the folder exists.
    fn files(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.dest)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    fn hidden(&self, name: &str) -> bool {
        fs::metadata(self.dest.join(name))
            .map(|meta| meta.file_attributes() & 2 != 0)
            .unwrap_or(false)
    }

    /// An intent whose whole copy was made: the stage is named and its ID is known.
    fn staged_intent(&self, target: &str, identity: Identity) {
        fs::create_dir_all(&self.dest).unwrap();
        let intent = Intent {
            target: target.into(),
            identity,
            ..Intent::staging(self.id, &self.dest)
        };
        fs::write(self.pending(), intent.encode()).unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn fixture_stage_name(f: &Fixture) -> String {
    read_intent(&f.receipt(), f.id).unwrap().unwrap().stage
}

fn crash_at(step: Step) -> impl Fn(Step) -> io::Result<()> {
    move |at| {
        if at == step {
            Err(io::Error::other("crash"))
        } else {
            Ok(())
        }
    }
}

/// What the folder holds after an interruption at `step`, and that the next attempt ends in
/// exactly one visible file and one `Exported`.
fn assert_recovers_from(step: Step, identity: fn(&File) -> Option<Identity>) {
    let f = Fixture::new();
    let outcome = f.export(&Space(PLENTY, true), identity, crash_at(step));
    assert!(outcome.is_err(), "{step:?}");
    match step {
        // Nothing was copied yet, or the failed attempt removed its own stage.
        Step::Intent | Step::Staged => assert!(f.files().is_empty(), "{step:?}"),
        // The intent is complete: the whole stage is kept for the retry that renames it.
        Step::Target => assert_eq!(f.files(), [fixture_stage_name(&f)]),
        Step::Renamed => assert_eq!(f.files(), ["clip.mp4"]),
        Step::Exported => assert_eq!(f.files(), ["clip.mp4"]),
    }
    assert_eq!(
        f.exported(),
        usize::from(step == Step::Exported),
        "{step:?}"
    );
    // The next attempt converges, and one after it changes nothing.
    for _ in 0..2 {
        let ExportOutcome::Exported(path) = f.run(PLENTY).unwrap() else {
            panic!("not exported after {step:?}")
        };
        assert_eq!(fs::read(&path).unwrap(), CLIP);
        assert_eq!(f.files(), ["clip.mp4"], "{step:?}: a stage was left behind");
        assert!(!f.hidden("clip.mp4"), "{step:?}: the copy stays hidden");
    }
    assert_eq!(f.exported(), 1, "{step:?}");
    assert!(!f.pending().exists(), "{step:?}");
    // No thumbnail was ever made for the fixture, so only that is still owed.
    assert_eq!(f.owed(), [(false, true)], "{step:?}");
}

const STEPS: [Step; 5] = [
    Step::Intent,
    Step::Staged,
    Step::Target,
    Step::Renamed,
    Step::Exported,
];

#[test]
fn every_interruption_leaves_one_file_and_one_exported_after_the_retry() {
    for step in STEPS {
        assert_recovers_from(step, no_identity);
    }
}

#[test]
fn interruptions_reconcile_with_the_file_ids_a_rename_keeps() {
    for step in STEPS {
        assert_recovers_from(step, stable_identity);
    }
}

#[test]
fn a_published_copy_is_verified_by_content_where_file_ids_change() {
    let f = Fixture::new();
    f.staged_intent("clip.mp4", UNAVAILABLE);
    fs::write(f.dest.join("clip.mp4"), CLIP).unwrap();
    struct Never;
    impl FreeSpace for Never {
        fn free_bytes(&self, _: &Path) -> io::Result<u64> {
            panic!("a published copy must not be made again")
        }
    }
    let ExportOutcome::Exported(path) = f.export(&Never, no_identity, |_| Ok(())).unwrap() else {
        panic!("not exported")
    };
    assert!(path.ends_with("clip.mp4"));
    assert_eq!(f.files(), ["clip.mp4"]);
    assert_eq!(f.exported(), 1);
    assert!(!f.pending().exists());
}

#[test]
fn a_replacement_is_preserved_even_when_it_has_the_same_length() {
    for replacement in [b"someone else's file".as_slice(), b"recording Bytes"] {
        let f = Fixture::new();
        f.staged_intent("clip.mp4", UNAVAILABLE);
        fs::write(f.dest.join("clip.mp4"), replacement).unwrap();
        assert_eq!(f.run(PLENTY).unwrap(), ExportOutcome::DeferredDestination);
        assert_eq!(fs::read(f.dest.join("clip.mp4")).unwrap(), replacement);
        assert_eq!(f.files(), ["clip.mp4"]);
        assert_eq!(f.exported(), 0);
    }
}

#[test]
fn a_missing_previously_named_copy_keeps_its_receipt() {
    let f = Fixture::new();
    f.staged_intent("clip.mp4", (7, 7));
    assert_eq!(f.run(PLENTY).unwrap(), ExportOutcome::DeferredDestination);
    assert!(f.pending().is_file());
    assert!(f.files().is_empty());
    assert_eq!(f.exported(), 0);
}

#[test]
fn a_legacy_stage_without_ownership_is_preserved_on_first_export_and_retry() {
    for named in [false, true] {
        let f = Fixture::new();
        fs::create_dir_all(&f.dest).unwrap();
        fs::write(f.stage(), b"unrelated file").unwrap();
        if named {
            fs::write(f.pending(), Intent::staging(f.id, &f.dest).encode()).unwrap();
        }
        assert!(matches!(f.run(PLENTY).unwrap(), ExportOutcome::Exported(_)));
        assert!(matches!(f.run(PLENTY).unwrap(), ExportOutcome::Exported(_)));
        let lock = ExportLock::acquire(&f.root).unwrap();
        assert_eq!(sweep_export_stages(&lock, &f.root).unwrap(), 0);
        assert_eq!(fs::read(f.stage()).unwrap(), b"unrelated file");
        assert_eq!(fs::read(f.dest.join("clip.mp4")).unwrap(), CLIP);
        assert_eq!(f.exported(), 1);
    }
}

#[test]
fn an_owned_incomplete_stage_is_removed_and_made_again() {
    let f = Fixture::new();
    f.owned_stage(f.id, b"short");
    assert!(matches!(f.run(PLENTY).unwrap(), ExportOutcome::Exported(_)));
    assert_eq!(f.files(), ["clip.mp4"]);
    assert_eq!(fs::read(f.dest.join("clip.mp4")).unwrap(), CLIP);
    assert_eq!(f.exported(), 1);
}

#[test]
fn the_receipt_names_the_created_stage_before_copying() {
    let f = Fixture::new();
    assert_eq!(
        fs::read_to_string(f.pending()).unwrap(),
        "pending\n",
        "the marker finish writes only says pending"
    );
    let outcome = f.export(&Space(PLENTY, true), no_identity, |step| {
        if step == Step::Intent {
            let written = read_intent(&f.receipt(), f.id)?.expect("receipt before the copy");
            let file = File::open(f.dest.join(written.stage))?;
            assert_eq!(file.metadata()?.len(), 0);
            assert_eq!(written.stage_identity, Some(named_identity(&file)?));
        }
        Ok(())
    });
    assert!(matches!(outcome.unwrap(), ExportOutcome::Exported(_)));
}

#[test]
fn an_unreadable_clip_leaves_no_stage_and_stays_pending() {
    let f = Fixture::new();
    let held = std::cell::RefCell::new(None);
    let outcome = f.export(&Space(PLENTY, true), no_identity, |step| {
        if step == Step::Intent {
            // Nothing else may read the clip once the copy starts.
            *held.borrow_mut() = Some(
                fs::OpenOptions::new()
                    .read(true)
                    .share_mode(0)
                    .open(f.dir.join(CLIP_FILE))?,
            );
        }
        Ok(())
    });
    assert!(outcome.is_err());
    drop(held.into_inner());
    assert!(f.files().is_empty(), "a failed copy must not leave a stage");
    assert!(f.pending().is_file());
    assert_eq!(fs::read(f.dir.join(CLIP_FILE)).unwrap(), CLIP);
    assert_eq!(f.exported(), 0);
    assert!(matches!(f.run(PLENTY).unwrap(), ExportOutcome::Exported(_)));
    assert_eq!(f.files(), ["clip.mp4"]);
}

#[test]
fn low_space_is_pending_then_retries() {
    let f = Fixture::new();
    assert_eq!(f.run(0).unwrap(), ExportOutcome::Pending);
    assert!(f.pending().is_file());
    assert_eq!(f.owed(), [(true, true)]);
    assert_eq!(f.exported(), 0);
    assert!(
        f.files().is_empty(),
        "low space must not leave a partial copy"
    );
    assert!(matches!(f.run(PLENTY).unwrap(), ExportOutcome::Exported(_)));
    assert_eq!(f.exported(), 1);
}

#[test]
fn the_same_volume_reserves_room_for_the_next_recording() {
    // `START_FREE_BYTES >= LOW_DISK_BYTES` is checked where it is compiled.
    let f = Fixture::new();
    let short = LENGTH.saturating_add(START_FREE_BYTES) - 1;
    assert_eq!(
        f.export(&Space(short, true), no_identity, |_| Ok(()))
            .unwrap(),
        ExportOutcome::Pending
    );
    assert!(f.files().is_empty());
    assert!(matches!(
        f.export(&Space(PLENTY, true), no_identity, |_| Ok(()))
            .unwrap(),
        ExportOutcome::Exported(_)
    ));

    // Another volume is only kept from being filled to its last byte.
    let f = Fixture::new();
    let enough = LENGTH + OTHER_VOLUME_MARGIN;
    assert_eq!(
        f.export(&Space(enough - 1, false), no_identity, |_| Ok(()))
            .unwrap(),
        ExportOutcome::Pending
    );
    assert!(matches!(
        f.export(&Space(enough, false), no_identity, |_| Ok(()))
            .unwrap(),
        ExportOutcome::Exported(_)
    ));
}

#[test]
fn existing_name_is_not_overwritten_and_repeated_completion_exports_once() {
    let f = Fixture::new();
    fs::create_dir_all(&f.dest).unwrap();
    let existing = f.dest.join("clip.mp4");
    fs::write(&existing, b"other").unwrap();
    let first = f.run(PLENTY).unwrap();
    assert!(
        matches!(&first, ExportOutcome::Exported(p) if p.ends_with("clip (2).mp4")),
        "{first:?}"
    );
    assert_eq!(f.run(PLENTY).unwrap(), first);
    assert_eq!(fs::read(existing).unwrap(), b"other");
    assert_eq!(fs::read(f.dest.join("clip (2).mp4")).unwrap(), CLIP);
    assert_eq!(f.exported(), 1);
    assert_eq!(f.owed(), [(false, true)]);
}

// ---- What ends an export before anything is copied ----

#[test]
fn a_discarded_clip_drops_only_its_verified_stage() {
    let f = Fixture::new();
    let owned = f.owned_stage(f.id, CLIP);
    fs::write(f.stage(), b"unrelated").unwrap();
    let discard = f
        .root
        .join("tmp")
        .join(format!("{}.recording-discard", f.id));
    fs::write(discard, b"anything").unwrap();
    assert_eq!(f.run(PLENTY).unwrap(), ExportOutcome::NotPending);
    assert!(!owned.exists());
    assert_eq!(fs::read(f.stage()).unwrap(), b"unrelated");
    assert_eq!(f.exported(), 0);
    assert!(!f.pending().exists());
    assert!(f.owed().is_empty(), "a discard is left to the discard");
}

#[test]
fn an_already_exported_clip_loses_its_leftover_stage_and_intent() {
    let f = Fixture::new();
    f.owned_stage(f.id, CLIP);
    f.journal_exported(r"C:\Videos\old.mp4");
    assert_eq!(
        f.run(PLENTY).unwrap(),
        ExportOutcome::Exported(PathBuf::from(r"C:\Videos\old.mp4"))
    );
    assert_eq!(f.files(), Vec::<String>::new());
    assert!(!f.pending().exists());
    assert_eq!(f.exported(), 1);
}

// ---- The journal lock ----

/// Free space whose first check blocks until released, standing in for a slow destination.
/// Later checks (the re-checks during and after the copy) answer at once.
struct Blocking {
    entered: Arc<Barrier>,
    release: Arc<Barrier>,
    asked: AtomicU32,
    block_on: u32,
    shared: bool,
}

impl FreeSpace for Blocking {
    fn free_bytes(&self, _: &Path) -> io::Result<u64> {
        if self.asked.fetch_add(1, Ordering::SeqCst) == self.block_on {
            self.entered.wait();
            self.release.wait();
        }
        Ok(PLENTY)
    }

    fn same_volume(&self, _: &Path, _: &Path) -> bool {
        self.shared
    }
}

fn blocking() -> (Blocking, Arc<Barrier>, Arc<Barrier>) {
    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    (
        Blocking {
            entered: entered.clone(),
            release: release.clone(),
            asked: AtomicU32::new(0),
            block_on: 0,
            shared: true,
        },
        entered,
        release,
    )
}

#[test]
fn copy_and_space_check_hold_no_journal_lock() {
    let f = Fixture::new();
    let (space, entered, release) = blocking();
    let f = &f;
    std::thread::scope(|scope| {
        let first = scope.spawn(move || f.export(&space, no_identity, |_| Ok(())));
        // The first export is in its space check, before the copy.
        entered.wait();
        let journal = crate::open_journal_lock(&f.root).unwrap();
        assert!(journal.try_lock().is_ok(), "the copy held the journal lock");
        drop(journal);
        release.wait();
        assert!(matches!(
            first.join().unwrap().unwrap(),
            ExportOutcome::Exported(_)
        ));
    });
    assert_eq!(f.files(), ["clip.mp4"]);
    assert_eq!(f.exported(), 1);
}

#[test]
fn destination_operations_run_without_the_journal_lock() {
    let f = Fixture::new();
    let mut seen = Vec::new();
    let outcome = f.export(&Space(PLENTY, true), no_identity, |step| {
        let held = matches!(
            crate::open_journal_lock(&f.root)?.try_lock(),
            Err(fs::TryLockError::WouldBlock)
        );
        seen.push((step, held));
        Ok(())
    });
    assert!(matches!(outcome.unwrap(), ExportOutcome::Exported(_)));
    assert_eq!(
        seen,
        [
            (Step::Intent, false),
            (Step::Staged, false),
            (Step::Target, false),
            (Step::Renamed, false),
            (Step::Exported, true),
        ]
    );
}

#[test]
fn two_exports_of_one_clip_wait_for_each_other_and_copy_once() {
    let f = Fixture::new();
    let (space, entered, release) = blocking();
    let f = &f;
    std::thread::scope(|scope| {
        let first = scope.spawn(move || f.export(&space, no_identity, |_| Ok(())));
        // The first export holds the clip's own lock while it copies.
        entered.wait();
        let second = scope.spawn(|| f.run(PLENTY));
        std::thread::sleep(Duration::from_millis(400));
        assert!(
            !second.is_finished(),
            "a second export must wait for the first"
        );
        assert!(
            crate::open_journal_lock(&f.root)
                .unwrap()
                .try_lock()
                .is_ok()
        );
        release.wait();
        let first = first.join().unwrap().unwrap();
        assert_eq!(second.join().unwrap().unwrap(), first);
    });
    assert_eq!(f.files(), ["clip.mp4"]);
    assert_eq!(f.exported(), 1);
}

#[test]
fn a_busy_export_lock_is_reported_and_a_busy_journal_times_out_changing_nothing() {
    let f = Fixture::new();
    let held = ExportLock::try_acquire(&f.root).unwrap().unwrap();
    assert!(ExportLock::try_acquire(&f.root).unwrap().is_none());
    drop(held);

    let brief = Duration::from_millis(50);
    let journal = crate::open_journal_lock(&f.root).unwrap();
    journal.lock().unwrap();
    let error = f
        .export_waiting(&Space(PLENTY, true), no_identity, brief, |_| Ok(()))
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    drop(journal);

    assert!(f.pending().is_file());
    assert_eq!(fs::read(f.dir.join(CLIP_FILE)).unwrap(), CLIP);
    assert_eq!(f.files(), Vec::<String>::new());
    assert!(matches!(f.run(PLENTY).unwrap(), ExportOutcome::Exported(_)));
    assert_eq!(f.files(), ["clip.mp4"]);
}

#[test]
fn exports_of_two_recordings_run_one_at_a_time() {
    let f = Fixture::new();
    let other_id = finished(&f.root, Fields::default());
    let other_dir = crate::recording_clip(&f.root, other_id)
        .unwrap()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let (space, entered, release) = blocking();
    let f = &f;
    std::thread::scope(|scope| {
        let first = scope.spawn(move || f.export(&space, no_identity, |_| Ok(())));
        // The first export is in its space check and holds the library's export lock.
        entered.wait();
        let second = scope.spawn(|| {
            export_unverified(
                &ExportLock::acquire(&f.root)?,
                &f.root,
                &other_dir,
                other_id,
                &f.dest,
                "other",
                &Space(PLENTY, true),
            )
        });
        std::thread::sleep(Duration::from_millis(400));
        assert!(
            !second.is_finished(),
            "two copies never count on the same space"
        );
        release.wait();
        assert!(matches!(
            first.join().unwrap().unwrap(),
            ExportOutcome::Exported(_)
        ));
        assert!(matches!(
            second.join().unwrap().unwrap(),
            ExportOutcome::Exported(_)
        ));
    });
    assert_eq!(f.files(), ["clip.mp4", "other.mp4"]);
}

#[test]
fn space_taken_during_the_copy_drops_the_stage_and_stays_pending() {
    /// Room at the start, none once the copy has begun.
    struct Shrinking(AtomicU32);
    impl FreeSpace for Shrinking {
        fn free_bytes(&self, _: &Path) -> io::Result<u64> {
            Ok(if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                PLENTY
            } else {
                0
            })
        }
    }
    let f = Fixture::new();
    let space = Shrinking(AtomicU32::new(0));
    assert_eq!(
        f.export(&space, no_identity, |_| Ok(())).unwrap(),
        ExportOutcome::Pending
    );
    assert!(
        space.0.load(Ordering::SeqCst) >= 2,
        "the copy checked the space again"
    );
    assert!(f.files().is_empty(), "{:?}", f.files());
    assert!(f.pending().is_file());
    assert_eq!(f.exported(), 0);
    assert!(matches!(f.run(PLENTY).unwrap(), ExportOutcome::Exported(_)));
}

#[test]
fn a_new_recording_defers_the_copy_even_to_a_different_volume() {
    let f = Fixture::new();
    let active = start_recording(&f.root, &sample(Fields::default())).unwrap();
    assert!(recording_in_progress(&f.root).unwrap());
    assert_eq!(f.run(PLENTY).unwrap(), ExportOutcome::DeferredForRecording);
    assert!(f.files().is_empty());
    assert!(f.pending().is_file());
    assert_eq!(
        f.export(&Space(PLENTY, false), stable_identity, |_| Ok(()))
            .unwrap(),
        ExportOutcome::DeferredForRecording
    );
    drop(active);
}

#[test]
fn an_unavailable_unnamed_stage_does_not_block_a_fresh_export() {
    let f = Fixture::new();
    let staged = f.owned_stage(f.id, b"partial");
    let old = f.root.join("old-destination");
    fs::rename(&f.dest, &old).unwrap();
    fs::create_dir(&f.dest).unwrap();
    assert_eq!(
        f.run(PLENTY).unwrap(),
        ExportOutcome::Exported(f.dest.join("clip.mp4"))
    );
    assert!(old.join(staged.file_name().unwrap()).exists());
    fs::rename(&f.dest, f.root.join("new-destination")).unwrap();
    fs::rename(old, &f.dest).unwrap();
    let lock = ExportLock::acquire(&f.root).unwrap();
    assert_eq!(sweep_export_stages(&lock, &f.root).unwrap(), 1);
    assert!(!staged.exists());
}

#[test]
fn a_released_publication_lock_leaves_no_per_take_file() {
    let f = Fixture::new();
    assert!(matches!(f.run(PLENTY).unwrap(), ExportOutcome::Exported(_)));
    assert!(
        !f.root
            .join("tmp")
            .join(format!("{}.export-publish.lock", f.id))
            .exists()
    );
}

#[test]
fn deletion_at_the_target_checkpoint_prevents_the_rename() {
    let f = Fixture::new();
    let result = f
        .export(&Space(PLENTY, true), stable_identity, |step| {
            if step == Step::Target {
                let _journal = crate::open_journal_lock(&f.root)?;
                _journal.lock()?;
                crate::recording::append_deleted(&f.root, f.id)?;
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(result, ExportOutcome::NotPending);
    assert!(!f.dest.join("clip.mp4").exists());
}

#[test]
fn an_active_lease_probe_times_out_when_the_journal_is_busy() {
    let f = Fixture::new();
    let journal = crate::open_journal_lock(&f.root).unwrap();
    journal.lock().unwrap();
    let (result, finished) = std::sync::mpsc::channel();
    let root = f.root.clone();
    let probe = std::thread::spawn(move || result.send(recording_in_progress(&root)).unwrap());
    let while_locked = finished.recv_timeout(Duration::from_secs(6));
    drop(journal);
    probe.join().unwrap();
    assert_eq!(
        while_locked
            .expect("lease probe exceeded its lock bound")
            .unwrap_err()
            .kind(),
        io::ErrorKind::TimedOut
    );
}

#[test]
fn export_and_publication_waits_are_bounded_without_splitting_the_lock() {
    let f = Fixture::new();
    let export = ExportLock::acquire(&f.root).unwrap();
    let wait = Duration::from_millis(40);
    let error = ExportLock::acquire_within(&f.root, wait).err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    drop(export);
    assert!(ExportLock::acquire_within(&f.root, wait).is_ok());

    let owner = publication_lock(&f.root, f.id).unwrap();
    let error = publication_lock_until(&f.root, f.id, Instant::now() + wait)
        .err()
        .unwrap();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    let path = owner.path.clone();
    assert!(path.is_file());
    drop(owner);
    assert!(!path.exists());
    assert!(publication_lock_until(&f.root, f.id, Instant::now() + wait).is_ok());
}

#[test]
fn a_recording_that_starts_during_the_copy_reclaims_the_stage_space() {
    let f = Fixture::new();
    fs::OpenOptions::new()
        .write(true)
        .open(f.dir.join(CLIP_FILE))
        .unwrap()
        .set_len(129 << 20)
        .unwrap();
    let (mut space, entered, release) = blocking();
    // The first query is before the copy. The second must be exactly 64 MiB into it.
    space.block_on = 1;
    space.shared = false;
    std::thread::scope(|scope| {
        let f = &f;
        let copy = scope.spawn(move || f.export(&space, stable_identity, |_| Ok(())));
        entered.wait();
        let stage = f.dest.join(fixture_stage_name(f));
        assert_eq!(fs::metadata(stage).unwrap().len(), 64 << 20);
        let active = start_recording(&f.root, &sample(Fields::default())).unwrap();
        release.wait();
        assert_eq!(
            copy.join().unwrap().unwrap(),
            ExportOutcome::DeferredForRecording
        );
        assert!(f.files().is_empty());
        assert!(f.pending().is_file());
        assert!(
            !f.receipt().exists(),
            "a deferral kept the deleted stage receipt"
        );
        drop(active);
    });
    assert!(matches!(f.run(PLENTY).unwrap(), ExportOutcome::Exported(_)));
}

#[test]
fn moving_videos_cleans_an_old_stage_and_recovers_an_old_final_copy() {
    for step in [Step::Target, Step::Renamed] {
        let f = Fixture::new();
        assert!(
            f.export(&Space(PLENTY, true), stable_identity, crash_at(step))
                .is_err()
        );
        let new_destination = f.root.join("new destination");
        let result = export_unverified(
            &ExportLock::acquire(&f.root).unwrap(),
            &f.root,
            &f.dir,
            f.id,
            &new_destination,
            "clip",
            &Space(PLENTY, true),
        )
        .unwrap();
        let expected = if step == Step::Target {
            assert!(f.files().is_empty(), "left an old stage");
            new_destination.join("clip.mp4")
        } else {
            assert!(!new_destination.exists(), "copied the recording twice");
            f.dest.join("clip.mp4")
        };
        assert_eq!(result, ExportOutcome::Exported(expected));
        assert_eq!(f.exported(), 1);
    }
}

#[test]
fn an_unavailable_destination_or_replacement_directory_cannot_redirect_recovery() {
    let f = Fixture::new();
    assert!(
        f.export(&Space(PLENTY, true), no_identity, crash_at(Step::Renamed))
            .is_err()
    );
    let old = f.root.join("unmounted");
    fs::rename(&f.dest, &old).unwrap();
    assert_eq!(f.run(PLENTY).unwrap(), ExportOutcome::DeferredDestination);
    let log = fs::read_to_string(f.root.join(LOG)).unwrap();
    assert_eq!(
        log.matches("original export could not be verified").count(),
        1
    );
    fs::create_dir(&f.dest).unwrap();
    assert_eq!(f.run(PLENTY).unwrap(), ExportOutcome::DeferredDestination);
    assert_eq!(fs::read_to_string(f.root.join(LOG)).unwrap(), log);
    assert!(f.receipt().exists());
    assert!(!f.dest.join("clip.mp4").exists());
    assert_eq!(fs::read(old.join("clip.mp4")).unwrap(), CLIP);
    fs::remove_dir(&f.dest).unwrap();
    fs::rename(old, &f.dest).unwrap();
    assert!(matches!(f.run(PLENTY).unwrap(), ExportOutcome::Exported(_)));
    assert_eq!(f.exported(), 1);
}

#[test]
fn the_original_volume_finds_a_moved_export_by_file_id() {
    let f = Fixture::new();
    assert!(
        f.export(
            &Space(PLENTY, true),
            stable_identity,
            crash_at(Step::Renamed)
        )
        .is_err()
    );
    let moved = f.root.join("elsewhere");
    fs::rename(&f.dest, &moved).unwrap();
    let moved_clip = moved.join("my recording.mp4");
    fs::rename(moved.join("clip.mp4"), &moved_clip).unwrap();
    let ExportOutcome::Exported(found) = f.run(PLENTY).unwrap() else {
        panic!("the file ID lookup did not find the moved copy");
    };
    assert_eq!(
        found.canonicalize().unwrap(),
        moved_clip.canonicalize().unwrap()
    );
    assert_eq!(fs::metadata(&moved_clip).unwrap().file_attributes() & 2, 0);
    assert!(!f.dest.exists());
    assert_eq!(f.exported(), 1);
}

#[test]
fn a_file_id_match_with_a_changed_length_stays_pending() {
    let f = Fixture::new();
    assert!(
        f.export(
            &Space(PLENTY, true),
            stable_identity,
            crash_at(Step::Renamed)
        )
        .is_err()
    );
    let moved = f.root.join("changed.mp4");
    fs::rename(f.dest.join("clip.mp4"), &moved).unwrap();
    File::options()
        .write(true)
        .open(&moved)
        .unwrap()
        .set_len(LENGTH + 1)
        .unwrap();
    assert_eq!(f.run(PLENTY).unwrap(), ExportOutcome::DeferredDestination);
    assert_eq!(f.exported(), 0);
    assert!(f.receipt().exists());
}

#[test]
fn a_moved_unpublished_stage_is_removed_and_the_export_starts_fresh() {
    let f = Fixture::new();
    assert!(
        f.export(
            &Space(PLENTY, true),
            stable_identity,
            crash_at(Step::Target)
        )
        .is_err()
    );
    let old = f.root.join("moved-original-folder");
    let stage = fixture_stage_name(&f);
    fs::rename(&f.dest, &old).unwrap();
    assert_eq!(
        f.run(PLENTY).unwrap(),
        ExportOutcome::Exported(f.dest.join("clip.mp4"))
    );
    assert!(!old.join(stage).exists());
    assert_eq!(f.exported(), 1);
}

#[test]
fn a_deleted_export_on_the_original_volume_is_journaled_without_another_copy() {
    let f = Fixture::new();
    assert!(
        f.export(
            &Space(PLENTY, true),
            stable_identity,
            crash_at(Step::Renamed)
        )
        .is_err()
    );
    fs::remove_file(f.dest.join("clip.mp4")).unwrap();
    assert_eq!(f.run(PLENTY).unwrap(), ExportOutcome::NotPending);
    assert_eq!(f.run(PLENTY).unwrap(), ExportOutcome::NotPending);
    assert!(f.files().is_empty());
    assert_eq!(f.exported(), 1);
    let capture = crate::capture_by_id(&f.root, f.id).unwrap().unwrap();
    assert_eq!(capture.copied_to.as_deref(), Some(""));
    assert_eq!(capture.extras.exported, ["copy_deleted=1"]);
}

#[test]
fn discard_cannot_delete_a_path_claimed_by_an_invalid_legacy_intent() {
    let f = Fixture::new();
    let take = start_recording(&f.root, &sample(Fields::default())).unwrap();
    fs::create_dir(&f.dest).unwrap();
    let unrelated = f.dest.join(".mdcap-other.tmp");
    fs::write(&unrelated, b"user file").unwrap();
    let invalid = Intent {
        stage: unrelated.file_name().unwrap().to_str().unwrap().into(),
        identity: stable_identity(&File::open(&unrelated).unwrap()).unwrap(),
        ..Intent::staging(take.id, &f.dest)
    };
    fs::write(take.directory.join(PENDING), invalid.encode()).unwrap();

    crate::discard_recording(&f.root, &take).unwrap();
    assert!(
        !f.root
            .join("tmp")
            .join(format!("{}.export-publish.lock", take.id))
            .exists()
    );
    let lock = ExportLock::acquire(&f.root).unwrap();
    assert_eq!(sweep_export_stages(&lock, &f.root).unwrap(), 0);
    assert_eq!(fs::read(unrelated).unwrap(), b"user file");
}

#[test]
fn discard_keeps_a_receipt_until_the_original_destination_returns() {
    let f = Fixture::new();
    let owned = f.owned_stage(f.id, CLIP);
    let offline = f.root.join("offline");
    fs::rename(&f.dest, &offline).unwrap();
    let discard = crate::recording::discard_intent_path(&f.root, f.id);
    fs::write(discard, b"discard").unwrap();
    let lock = ExportLock::acquire(&f.root).unwrap();
    assert_eq!(sweep_export_stages(&lock, &f.root).unwrap(), 0);
    assert!(f.receipt().exists());
    fs::rename(offline, &f.dest).unwrap();
    assert_eq!(sweep_export_stages(&lock, &f.root).unwrap(), 1);
    assert!(!f.receipt().exists());
    assert!(!owned.exists());
}

#[test]
fn suffixed_unicode_filename_round_trips_through_an_interrupted_export() {
    let f = Fixture::new();
    let stem = "😀".repeat(names::MAX_LEN);
    fs::create_dir(&f.dest).unwrap();
    fs::write(f.dest.join(format!("{stem}.mp4")), b"user file").unwrap();
    let run = |checkpoint| {
        export_with(
            &ExportLock::acquire(&f.root).unwrap(),
            &f.root,
            &f.dir,
            f.id,
            &f.dest,
            None,
            &stem,
            &Space(PLENTY, true),
            stable_identity,
            STEP_WAIT,
            checkpoint,
        )
    };
    assert_eq!(
        run(crash_at(Step::Renamed)).unwrap_err().to_string(),
        "crash"
    );
    let written = read_intent(&f.receipt(), f.id).unwrap().unwrap();
    assert_eq!(written.target, format!("{stem} (2).mp4"));
    assert_eq!(fs::read(f.dest.join(written.target)).unwrap(), CLIP);
}

#[test]
fn the_sweep_requires_a_local_receipt_and_continues_after_an_unreadable_one() {
    let f = Fixture::new();
    let _ = f.export(&Space(PLENTY, true), no_identity, crash_at(Step::Target));
    let unknown = stage_name(CaptureId::new(5, 0));
    fs::write(f.dest.join(&unknown), b"unrelated old file").unwrap();
    File::options()
        .write(true)
        .open(f.dest.join(&unknown))
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(600))
        .unwrap();
    let broken = receipt_path(&f.root, CaptureId::new(6, 0));
    fs::write(&broken, "unreadable intent").unwrap();
    let gone = f.owned_stage(CaptureId::new(7, 0), b"verified abandoned stage");
    let recent = format!(".mdcap-export-{}.tmp", CaptureId::new(6, 0));
    fs::write(f.dest.join(&recent), b"another library is still copying").unwrap();
    fs::write(f.dest.join("mine.mp4"), b"user file").unwrap();
    let lock = ExportLock::acquire(&f.root).unwrap();
    assert_eq!(sweep_export_stages(&lock, &f.root).unwrap(), 1);
    assert!(broken.exists());
    assert!(!gone.exists());
    assert!(
        fs::read_to_string(f.root.join(LOG))
            .unwrap()
            .contains("leftover copy")
    );
    drop(lock);
    let mut expected = vec![
        fixture_stage_name(&f),
        unknown.clone(),
        recent.clone(),
        String::from("mine.mp4"),
    ];
    expected.sort();
    assert_eq!(f.files(), expected);
    // The owned stage is still renamed by the next export.
    assert!(matches!(f.run(PLENTY).unwrap(), ExportOutcome::Exported(_)));
    assert_eq!(
        f.files(),
        [unknown.as_str(), recent.as_str(), "clip.mp4", "mine.mp4"]
    );
}

#[test]
fn the_stage_guard_preserves_a_file_replaced_after_allocation() {
    let f = Fixture::new();
    let original = f.dest.join("moved-stage");
    let mut replaced = None;
    let result = f.export(&Space(PLENTY, true), no_identity, |step| {
        if step == Step::Intent {
            let stage = f.dest.join(fixture_stage_name(&f));
            fs::rename(&stage, &original)?;
            fs::write(&stage, b"replacement")?;
            replaced = Some(stage);
            return Err(io::Error::other("stop after replacement"));
        }
        Ok(())
    });
    assert!(result.is_err());
    assert_eq!(fs::read(replaced.unwrap()).unwrap(), b"replacement");
    assert!(original.exists());
}

#[test]
fn a_sweep_in_a_second_library_does_not_touch_a_live_stage() {
    let f = Fixture::new();
    let other = Fixture::new();
    let lock = ExportLock::acquire(&other.root).unwrap();
    let result = f
        .export(&Space(PLENTY, true), no_identity, |step| {
            if step == Step::Intent {
                let stage = f.dest.join(fixture_stage_name(&f));
                assert_eq!(sweep_export_stages(&lock, &other.root)?, 0);
                assert!(stage.exists());
            }
            Ok(())
        })
        .unwrap();
    assert!(matches!(result, ExportOutcome::Exported(_)));
}

#[test]
fn the_journal_recovers_a_missing_marker_only_for_a_recording_still_owed() {
    let f = Fixture::new();
    f.journal_export_obligation();
    fs::remove_file(f.pending()).unwrap();
    assert_eq!(
        f.owed(),
        [(true, true)],
        "retry must find the journaled obligation"
    );
    assert!(matches!(f.run(PLENTY).unwrap(), ExportOutcome::Exported(_)));
    assert!(matches!(f.run(PLENTY).unwrap(), ExportOutcome::Exported(_)));
    assert_eq!(f.exported(), 1);
    assert!(!f.pending().exists());
    // Discarded: neither.
    let g = Fixture::new();
    g.journal_export_obligation();
    fs::remove_file(g.pending()).unwrap();
    fs::create_dir_all(g.root.join("tmp")).unwrap();
    fs::write(crate::recording::discard_intent_path(&g.root, g.id), b"").unwrap();
    assert_eq!(g.run(PLENTY).unwrap(), ExportOutcome::NotPending);
    assert!(!g.pending().exists());
}

// ---- Retry passes ----

/// What a later pass still owes one recording: (export, thumbnail).
fn owed(root: &Path, id: CaptureId) -> Vec<(bool, bool)> {
    pending_completions(root)
        .unwrap()
        .into_iter()
        .filter(|pending| pending.id == id)
        .map(|pending| (pending.export, pending.thumbnail))
        .collect()
}

#[test]
fn a_clip_without_an_intent_is_not_exported() {
    let f = Fixture::new();
    fs::remove_file(f.pending()).unwrap();
    assert_eq!(f.run(PLENTY).unwrap(), ExportOutcome::NotPending);
    assert_eq!(f.files(), Vec::<String>::new());
    assert_eq!(f.exported(), 0);
    assert_eq!(f.owed(), [(false, true)]);
}

#[test]
fn pending_work_lists_thumbnails_and_copies_apart() {
    let f = Fixture::new();
    assert_eq!(f.owed(), [(true, true)]);
    fs::write(f.dir.join(THUMBNAIL), b"frame").unwrap();
    assert_eq!(f.owed(), [(true, false)]);
    note_thumbnail_failure(&f.root, &f.dir, f.id).unwrap();
    assert_eq!(f.owed(), [(true, false)]);

    let folder = |id| {
        crate::recording_clip(&f.root, id)
            .unwrap()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf()
    };
    // A recording finished before this step left no intent: it is never copied.
    let old = finished(&f.root, Fields::default());
    fs::remove_file(folder(old).join(PENDING)).unwrap();
    assert_eq!(owed(&f.root, old), [(false, true)]);
    // A marker of an earlier build, written after one failure, is ignored.
    fs::write(folder(old).join(LEGACY_THUMBNAIL_MARKER), b"").unwrap();
    assert_eq!(owed(&f.root, old), [(false, true)]);
    // The thumbnail is asked for again until it has failed three times.
    for _ in 1..THUMBNAIL_ATTEMPTS {
        note_thumbnail_failure(&f.root, &folder(old), old).unwrap();
        assert_eq!(owed(&f.root, old), [(false, true)]);
    }
    note_thumbnail_failure(&f.root, &folder(old), old).unwrap();
    assert_eq!(owed(&f.root, old), Vec::<(bool, bool)>::new());

    // A recording still in progress is left alone, whatever lies in its folder.
    let live = unfinished(&f.root);
    assert_eq!(owed(&f.root, live), Vec::<(bool, bool)>::new());
}

#[test]
fn an_unreadable_folder_does_not_end_the_list() {
    let f = Fixture::new();
    let other = finished(
        &f.root,
        Fields {
            year: 2027,
            month: 1,
            day: 2,
            ..Fields::default()
        },
    );
    fs::write(f.root.join("2028"), b"a file where a folder belongs").unwrap();
    let day = crate::recording_clip(&f.root, other)
        .unwrap()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    // Held open with no sharing, so the folder cannot be listed.
    let blocker = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(&day)
        .unwrap();
    let listed: Vec<CaptureId> = pending_completions(&f.root)
        .unwrap()
        .into_iter()
        .map(|pending| pending.id)
        .collect();
    assert_eq!(listed, [f.id], "the readable tree is still listed");
    drop(blocker);
    let listed = pending_completions(&f.root).unwrap();
    assert_eq!(listed.len(), 2);
    assert!(listed.iter().any(|pending| pending.id == other));
}

/// Astra H8: the recorded destination is published to only while it is still the directory
/// that was decided on when the recording was taken.
#[test]
fn a_destination_that_is_no_longer_the_decided_folder_is_not_published_to() {
    let export = |f: &Fixture, destination: &crate::CopyDestination| {
        export_recording(
            &ExportLock::acquire(&f.root).unwrap(),
            &f.root,
            &f.dir,
            f.id,
            destination,
            "clip",
            &Space(PLENTY, true),
        )
        .unwrap()
    };
    // The folder was removed: it is not made again, and the export stays owed.
    let f = Fixture::new();
    let decided = crate::CopyDestination::decide(f.dest.clone(), "{title}".into()).unwrap();
    fs::remove_dir(&f.dest).unwrap();
    assert_eq!(export(&f, &decided), ExportOutcome::DeferredDestination);
    assert!(!f.dest.exists());
    assert_eq!(f.exported(), 0);
    assert!(
        pending_completions(&f.root)
            .unwrap()
            .iter()
            .any(|p| p.id == f.id)
    );
    // Another directory stands at the same path (another disk under the same letter).
    fs::create_dir(&f.dest).unwrap();
    assert_eq!(export(&f, &decided), ExportOutcome::DeferredDestination);
    assert_eq!(fs::read_dir(&f.dest).unwrap().count(), 0);
    assert_eq!(f.exported(), 0);
    assert!(f.dir.join(CLIP_FILE).is_file());

    // The decided folder, still in place, is published to.
    let f = Fixture::new();
    let decided = crate::CopyDestination::decide(f.dest.clone(), "{title}".into()).unwrap();
    let ExportOutcome::Exported(path) = export(&f, &decided) else {
        panic!("not exported")
    };
    assert_eq!(path, f.dest.join("clip.mp4"));
    assert_eq!(f.exported(), 1);
}

#[test]
fn export_reaches_a_folder_past_max_path() {
    let f = Fixture::new();
    let deep = f.root.join("a".repeat(120)).join("b".repeat(120));
    assert!(deep.as_os_str().len() > 260, "{}", deep.display());
    let outcome = export_unverified(
        &ExportLock::acquire(&f.root).unwrap(),
        &f.root,
        &f.dir,
        f.id,
        &deep,
        "clip",
        &Space(PLENTY, true),
    )
    .unwrap();
    let ExportOutcome::Exported(path) = outcome else {
        panic!("not exported: {outcome:?}")
    };
    assert_eq!(path, deep.join("clip.mp4"));
    assert_eq!(fs::read(&path).unwrap(), CLIP);
    assert_eq!(f.exported(), 1);
}

// ---- Small parts ----

#[test]
fn names_skip_taken_ones_and_the_search_is_bounded() {
    let taken: Vec<String> = std::iter::once(String::from("clip.mp4"))
        .chain((2..MAX_NAMES).map(|n| format!("clip ({n}).mp4")))
        .collect();
    assert_eq!(taken.len(), MAX_NAMES - 1);
    let last = format!("clip ({MAX_NAMES}).mp4");
    assert_eq!(
        unused_name("clip.mp4", &taken).as_deref(),
        Some(last.as_str())
    );
    let full: Vec<String> = taken.into_iter().chain([last]).collect();
    assert_eq!(unused_name("clip.mp4", &full), None);
}

#[test]
fn an_intent_round_trips_and_refuses_anything_but_plain_file_names() {
    let id = CaptureId::new(1733311333000, 7);
    assert_eq!(Intent::parse("pending\n").unwrap(), None);
    assert_eq!(Intent::parse("").unwrap(), None);
    let staging = Intent::staging(id, Path::new(r"C:\Users\me\Videos\Screen Recordings"));
    assert_eq!(
        Intent::parse(&staging.encode()).unwrap(),
        Some(staging.clone())
    );
    // An intent of an earlier build names no folder; it still reads.
    let older = Intent::parse(".mdcap-export-x.tmp\n\n0\n0\n")
        .unwrap()
        .unwrap();
    assert_eq!(older.destination, None);
    let named = Intent {
        target: String::from("clip (2).mp4"),
        identity: (7, 9),
        ..staging.clone()
    };
    assert_eq!(Intent::parse(&named.encode()).unwrap(), Some(named));
    let unnamed = Intent {
        target: String::new(),
        identity: UNAVAILABLE,
        ..staging
    };
    assert_eq!(Intent::parse(&unnamed.encode()).unwrap(), Some(unnamed));
    for bad in [
        "..\\x\n\n0\n0\n",
        ".mdcap-a.tmp\n..\n0\n0\n",
        ".mdcap-a.tmp\nb/c.mp4\n0\n0\n",
        ".mdcap-a.tmp\n\n0\n0\nextra\n",
        "stage\n\n0\n0\n",
        ".mdcap-a.tmp\nb\nx\n0\n",
        ".mdcap-a.tmp\nb\n0\n",
        ".mdcap-a.tmp\n\n0\n0\nC:\\v\nmore\n",
    ] {
        assert!(Intent::parse(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn file_ids_count_only_where_a_rename_keeps_them() {
    assert!(crate::disk::keeps_file_ids("NTFS") && crate::disk::keeps_file_ids("ReFS"));
    for other in ["exFAT", "FAT32", "", "NTFS "] {
        assert!(!crate::disk::keeps_file_ids(other), "{other:?}");
    }
    // Whatever this volume is, a renamed file answers the same as before the rename.
    let f = Fixture::new();
    fs::create_dir_all(&f.dest).unwrap();
    let (before, after) = (f.dest.join("a.tmp"), f.dest.join("b.mp4"));
    fs::write(&before, CLIP).unwrap();
    let id = stable_identity(&File::open(&before).unwrap());
    fs::rename(&before, &after).unwrap();
    assert_eq!(stable_identity(&File::open(&after).unwrap()), id);
    if let Some(id) = id {
        assert_ne!(id, UNAVAILABLE);
    }
}

#[test]
fn completion_log_writes_one_line_each() {
    let f = Fixture::new();
    completion_log(&f.root, "first\nline\r");
    completion_log(&f.root, "second");
    completion_log(&f.root, "");
    // A library that cannot be written is no reason to fail.
    completion_log(&f.root.join("missing"), "lost");
    let lines: Vec<String> = fs::read_to_string(f.root.join(LOG))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    for (line, text) in lines.iter().zip(["first line", "second"]) {
        let (millis, message) = line.split_once(' ').unwrap();
        assert!(millis.parse::<u128>().is_ok(), "{line}");
        assert_eq!(message, text);
    }
}

#[test]
fn a_name_taken_before_the_rename_is_skipped() {
    let f = Fixture::new();
    let outcome = f
        .export(&Space(PLENTY, true), no_identity, |step| {
            if step == Step::Target {
                fs::write(f.dest.join("clip.mp4"), b"racer")?;
            }
            Ok(())
        })
        .unwrap();
    let ExportOutcome::Exported(path) = outcome else {
        panic!("not exported")
    };
    assert!(path.ends_with("clip (2).mp4"));
    assert_eq!(fs::read(f.dest.join("clip.mp4")).unwrap(), b"racer");
    assert_eq!(fs::read(path).unwrap(), CLIP);
    assert_eq!(f.files(), ["clip (2).mp4", "clip.mp4"]);
    assert_eq!(f.exported(), 1);
}

// ---- Thumbnails ----

#[test]
fn the_shell_is_given_paths_without_the_verbatim_prefix() {
    let text = |path: &str| {
        let wide = crate::thumbnail::shell_path(Path::new(path)).unwrap();
        String::from_utf16(&wide[..wide.len() - 1]).unwrap()
    };
    assert_eq!(text(r"\\?\C:\lib\clip.mp4"), r"C:\lib\clip.mp4");
    assert_eq!(
        text(r"\\?\UNC\server\share\clip.mp4"),
        r"\\server\share\clip.mp4"
    );
    assert_eq!(text(r"C:\lib\clip.mp4"), r"C:\lib\clip.mp4");
    assert_eq!(text(r"\\server\share\clip.mp4"), r"\\server\share\clip.mp4");
    // A relative path is made absolute, never verbatim.
    let relative = text("clip.mp4");
    assert!(
        Path::new(&relative).is_absolute() && !relative.starts_with(r"\\?\"),
        "{relative}"
    );
}

#[test]
fn the_thumbnail_timeout_budget_is_independent_and_capped() {
    let f = Fixture::new();
    let timeout_path = f.dir.join("thumb.timeouts");
    fs::write(&timeout_path, b"4\n").unwrap();
    assert!(thumbnail_needed(&f.dir).unwrap());
    note_thumbnail_timeout(&f.root, &f.dir, f.id).unwrap();
    note_thumbnail_timeout(&f.root, &f.dir, f.id).unwrap();
    assert_eq!(fs::read(timeout_path).unwrap(), b"5\n");
    assert!(!thumbnail_needed(&f.dir).unwrap());
    assert!(!f.dir.join(THUMBNAIL_FAILURES).exists());
}

#[test]
fn thumbnail_claims_exclude_concurrent_attempts_and_preserve_an_unreadable_count() {
    let f = Fixture::new();
    let claim = claim_thumbnail(&f.root, &f.dir, f.id).unwrap().unwrap();
    assert!(claim_thumbnail(&f.root, &f.dir, f.id).unwrap().is_none());
    drop(claim);
    assert!(claim_thumbnail(&f.root, &f.dir, f.id).unwrap().is_some());
    fs::write(f.dir.join(THUMBNAIL_FAILURES), b"not a count").unwrap();
    assert_eq!(
        claim_thumbnail(&f.root, &f.dir, f.id).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(f.owed(), [(true, false)]);
}

#[test]
fn a_real_clip_gets_a_real_frame_through_a_verbatim_library_path() {
    let f = Fixture::new();
    let movie = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../mdcap-mux/tests/fixtures/no-pause-56930bc.progressive.mp4");
    fs::copy(&movie, f.dir.join(CLIP_FILE)).unwrap();
    // `canonicalize` gives `\\?\C:\...`, the form the shell's parser refuses.
    let root = f.root.canonicalize().unwrap();
    let dir = f.dir.canonicalize().unwrap();
    assert!(dir.to_string_lossy().starts_with(r"\\?\"));
    let make_thumbnail = || crate::recording_thumbnail(&root, &dir, f.id);
    let mut result = make_thumbnail();
    // The Windows shell provider can transiently reject the media property type
    // under load. Retry only that provider error and still require a real PNG.
    for delay_ms in [50, 150, 400, 1000] {
        if !result.as_ref().is_err_and(|error| {
            error
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<windows::core::Error>())
                .is_some_and(|inner| inner.code().0 as u32 == 0x8004_B200)
        }) {
            break;
        }
        std::thread::sleep(Duration::from_millis(delay_ms));
        result = make_thumbnail();
    }
    result.unwrap();
    let png = fs::read(f.dir.join(THUMBNAIL)).unwrap();
    assert!(
        png.starts_with(b"\x89PNG\r\n\x1a\n") && png.len() > 100,
        "{}",
        png.len()
    );
    assert!(!f.dir.join(THUMBNAIL_TEMP).exists());
    assert_eq!(f.owed(), [(true, false)]);
}

/// Medium 4 and 5: a copy that no retry will make (no folder recorded by an earlier mdcap, or
/// the folder chosen then is gone) is listed with why, and the user's "Copy now" to a folder
/// decided now makes it.
#[test]
fn a_copy_no_retry_will_make_is_listed_and_can_be_made_to_a_folder_decided_now() {
    let f = Fixture::new();
    // The fixture's recording records no folder, as one made by an earlier mdcap.
    assert_eq!(
        crate::stuck_copies(&f.root).unwrap(),
        [crate::StuckCopy {
            id: f.id,
            directory: f.dir.clone(),
            reason: crate::StuckReason::NoDecision,
        }]
    );
    // A verified decision is retried by itself, so it is not listed.
    let decided = crate::CopyDestination::decide(f.dest.clone(), "{title}".into()).unwrap();
    let meta = f.dir.join(crate::owned::META);
    let mut text = fs::read_to_string(&meta).unwrap();
    text.push_str(&decided.record());
    fs::write(&meta, text).unwrap();
    assert!(crate::stuck_copies(&f.root).unwrap().is_empty());
    // The folder is removed: the copy waits for the user.
    fs::remove_dir(&f.dest).unwrap();
    let stuck = crate::stuck_copies(&f.root).unwrap();
    assert!(
        matches!(
            &stuck[..],
            [crate::StuckCopy { id, reason: crate::StuckReason::FolderChanged { folder, .. }, .. }]
                if *id == f.id && *folder == f.dest
        ),
        "{stuck:?}"
    );
    // "Copy now" decides the current folder, taking its identity then, and copies there.
    let now = crate::CopyDestination::decide(f.root.join("chosen now"), "{title}".into()).unwrap();
    let outcome = export_recording(
        &ExportLock::acquire(&f.root).unwrap(),
        &f.root,
        &f.dir,
        f.id,
        &now,
        "clip",
        &Space(PLENTY, true),
    )
    .unwrap();
    assert!(
        matches!(&outcome, ExportOutcome::Exported(path) if path.starts_with(f.root.join("chosen now"))),
        "{outcome:?}"
    );
    assert!(!f.dest.exists(), "the old folder is not made again");
    assert!(crate::stuck_copies(&f.root).unwrap().is_empty());
    // A marker left behind after the copy is not a copy owed, and pressing Copy now from a
    // list read before the copy says where it already is instead of claiming a new one.
    fs::write(f.dir.join(PENDING), "pending\n").unwrap();
    assert!(crate::stuck_copies(&f.root).unwrap().is_empty());
    let later = f.root.join("chosen later");
    let again = crate::copy_stuck_now(&f.root, &stuck[0], later.clone(), "{title}".into()).unwrap();
    assert!(
        matches!(&again, crate::StuckCopied::Already(path) if path.starts_with(f.root.join("chosen now"))),
        "{again:?}"
    );
    assert!(!later.exists(), "no folder is made for a copy already made");
    assert!(!f.dir.join(PENDING).exists(), "the stale marker is retired");
    // A recording with no folder-copy record whose marker outlived its copy is retired too.
    fs::write(f.dir.join(PENDING), "pending\n").unwrap();
    let meta = fs::read_to_string(f.dir.join(crate::owned::META)).unwrap();
    let kept: String = meta
        .lines()
        .filter(|line| !line.starts_with("folder-copy"))
        .map(|line| format!("{line}\n"))
        .collect();
    fs::write(f.dir.join(crate::owned::META), kept).unwrap();
    assert!(crate::CopyDestination::read(&f.dir).unwrap().is_none());
    let lock = ExportLock::acquire(&f.root).unwrap();
    assert!(matches!(
        crate::retire_inactive(&lock, &f.root, &f.dir, f.id).unwrap(),
        Some(ExportOutcome::Exported(_))
    ));
    assert!(!f.dir.join(PENDING).exists());
}
