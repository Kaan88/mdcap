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
    start.id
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
        let dir = crate::recording_clip(&root, id)
            .unwrap()
            .unwrap();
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

    fn run(&self, free: u64) -> io::Result<ExportOutcome> {
        export_recording(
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

fn stage_name(f: &Fixture) -> String {
    f.stage().file_name().unwrap().to_string_lossy().into_owned()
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
        Step::Target => assert_eq!(f.files(), [stage_name(&f)]),
        Step::Renamed => assert_eq!(f.files(), ["clip.mp4"]),
        Step::Exported => assert_eq!(f.files(), ["clip.mp4"]),
    }
    assert_eq!(f.exported(), usize::from(step == Step::Exported), "{step:?}");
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
fn a_published_copy_is_recognised_by_its_length_where_file_ids_change() {
    // On FAT and exFAT a rename can change the file ID, so none is recorded. The final file
    // is then recognised by its length alone, and nothing is copied a second time.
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
fn a_final_file_of_another_length_is_not_taken_for_the_copy() {
    let f = Fixture::new();
    f.staged_intent("clip.mp4", UNAVAILABLE);
    fs::write(f.dest.join("clip.mp4"), b"someone else's file").unwrap();
    let ExportOutcome::Exported(path) = f.run(PLENTY).unwrap() else {
        panic!("not exported")
    };
    assert!(path.ends_with("clip (2).mp4"));
    assert_eq!(fs::read(f.dest.join("clip.mp4")).unwrap(), b"someone else's file");
    assert_eq!(fs::read(path).unwrap(), CLIP);
    assert_eq!(f.exported(), 1);
}

#[test]
fn a_lost_stage_and_final_file_are_copied_again() {
    let f = Fixture::new();
    f.staged_intent("clip.mp4", (7, 7));
    let ExportOutcome::Exported(path) = f.run(PLENTY).unwrap() else {
        panic!("not exported")
    };
    assert!(path.ends_with("clip.mp4"));
    assert_eq!(fs::read(path).unwrap(), CLIP);
    assert_eq!(f.files(), ["clip.mp4"]);
    assert_eq!(f.exported(), 1);
}

#[test]
fn an_incomplete_stage_is_removed_and_made_again() {
    // A process that died mid-copy leaves its stage behind, under either form of the intent:
    // the first marker that only says `pending`, and the intent that already names the stage.
    for named in [false, true] {
        let f = Fixture::new();
        fs::create_dir_all(&f.dest).unwrap();
        fs::write(f.stage(), b"interrupted copy").unwrap();
        if named {
            fs::write(f.pending(), Intent::staging(f.id, &f.dest).encode()).unwrap();
        }
        assert!(matches!(f.run(PLENTY).unwrap(), ExportOutcome::Exported(_)));
        assert_eq!(f.files(), ["clip.mp4"]);
        assert_eq!(fs::read(f.dest.join("clip.mp4")).unwrap(), CLIP);
        assert_eq!(f.exported(), 1);
    }
}

#[test]
fn a_stage_that_is_not_the_whole_copy_is_made_again() {
    let f = Fixture::new();
    f.staged_intent("", UNAVAILABLE);
    fs::write(f.stage(), b"short").unwrap();
    assert!(matches!(f.run(PLENTY).unwrap(), ExportOutcome::Exported(_)));
    assert_eq!(f.files(), ["clip.mp4"]);
    assert_eq!(fs::read(f.dest.join("clip.mp4")).unwrap(), CLIP);
    assert_eq!(f.exported(), 1);
}

#[test]
fn the_intent_names_the_stage_before_the_stage_exists() {
    let f = Fixture::new();
    assert_eq!(
        fs::read_to_string(f.pending()).unwrap(),
        "pending\n",
        "the marker finish writes only says pending"
    );
    let outcome = f.export(&Space(PLENTY, true), no_identity, |step| {
        if step == Step::Intent {
            let written = Intent::parse(&fs::read_to_string(f.pending())?)
                .unwrap()
                .expect("the intent is written before the copy");
            assert_eq!(written, Intent::staging(f.id, &f.dest));
            assert!(!f.stage().exists(), "the stage must not exist yet");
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
    assert!(f.files().is_empty(), "low space must not leave a partial copy");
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
fn a_discarded_clip_drops_its_stage_and_is_never_exported() {
    let f = Fixture::new();
    f.staged_intent("clip.mp4", UNAVAILABLE);
    fs::write(f.stage(), CLIP).unwrap();
    let discard = f.root.join("tmp").join(format!("{}.recording-discard", f.id));
    fs::write(discard, b"anything").unwrap();
    assert_eq!(f.run(PLENTY).unwrap(), ExportOutcome::NotPending);
    assert!(f.files().is_empty(), "a discarded clip's stage must go");
    assert_eq!(f.exported(), 0);
    assert!(!f.pending().exists());
    assert!(f.owed().is_empty(), "a discard is left to the discard");
}

#[test]
fn an_already_exported_clip_loses_its_leftover_stage_and_intent() {
    let f = Fixture::new();
    f.staged_intent("clip.mp4", UNAVAILABLE);
    fs::write(f.stage(), CLIP).unwrap();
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
    asked: std::sync::atomic::AtomicBool,
}

impl FreeSpace for Blocking {
    fn free_bytes(&self, _: &Path) -> io::Result<u64> {
        if !self.asked.swap(true, std::sync::atomic::Ordering::SeqCst) {
            self.entered.wait();
            self.release.wait();
        }
        Ok(PLENTY)
    }
}

fn blocking() -> (Blocking, Arc<Barrier>, Arc<Barrier>) {
    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    (
        Blocking {
            entered: entered.clone(),
            release: release.clone(),
            asked: std::sync::atomic::AtomicBool::new(false),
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
fn only_the_recheck_the_rename_and_the_journal_step_hold_the_journal_lock() {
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
            (Step::Target, true),
            (Step::Renamed, true),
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
        assert!(crate::open_journal_lock(&f.root).unwrap().try_lock().is_ok());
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
            export_recording(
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
        assert!(!second.is_finished(), "two copies never count on the same space");
        release.wait();
        assert!(matches!(first.join().unwrap().unwrap(), ExportOutcome::Exported(_)));
        assert!(matches!(second.join().unwrap().unwrap(), ExportOutcome::Exported(_)));
    });
    assert_eq!(f.files(), ["clip.mp4", "other.mp4"]);
}

#[test]
fn space_taken_during_the_copy_drops_the_stage_and_stays_pending() {
    /// Room at the start, none once the copy has begun.
    struct Shrinking(AtomicU32);
    impl FreeSpace for Shrinking {
        fn free_bytes(&self, _: &Path) -> io::Result<u64> {
            Ok(if self.0.fetch_add(1, Ordering::SeqCst) == 0 { PLENTY } else { 0 })
        }
    }
    let f = Fixture::new();
    let space = Shrinking(AtomicU32::new(0));
    assert_eq!(
        f.export(&space, no_identity, |_| Ok(())).unwrap(),
        ExportOutcome::Pending
    );
    assert!(space.0.load(Ordering::SeqCst) >= 2, "the copy checked the space again");
    assert!(f.files().is_empty(), "{:?}", f.files());
    assert!(f.pending().is_file());
    assert_eq!(f.exported(), 0);
    assert!(matches!(f.run(PLENTY).unwrap(), ExportOutcome::Exported(_)));
}

#[test]
fn a_discard_removes_the_stage_of_an_export_under_way() {
    let f = Fixture::new();
    // Interrupted with the whole stage kept: the intent names it and its folder.
    let _ = f.export(&Space(PLENTY, true), no_identity, crash_at(Step::Target));
    assert_eq!(f.files(), [stage_name(&f)]);
    {
        let _lock = crate::recording::lock_journal(&f.root).unwrap();
        remove_export_stage(&f.dir);
    }
    assert!(f.files().is_empty(), "{:?}", f.files());
}

#[test]
fn the_sweep_removes_only_stages_no_intent_owns() {
    let f = Fixture::new();
    let _ = f.export(&Space(PLENTY, true), no_identity, crash_at(Step::Target));
    // A stage whose recording is gone, and one of a recording that owes nothing.
    let gone = format!(".mdcap-export-{}.tmp", CaptureId::new(5, 0));
    fs::write(f.dest.join(&gone), b"left").unwrap();
    let done = finished(&f.root, Fields::default());
    let done_stage = format!(".mdcap-export-{done}.tmp");
    fs::write(f.dest.join(&done_stage), b"left").unwrap();
    fs::remove_file(
        crate::recording_clip(&f.root, done)
            .unwrap()
            .unwrap()
            .with_file_name(PENDING),
    )
    .unwrap();
    fs::write(f.dest.join("mine.mp4"), b"user file").unwrap();
    let lock = ExportLock::acquire(&f.root).unwrap();
    assert_eq!(sweep_export_stages(&lock, &f.root, &f.dest).unwrap(), 2);
    drop(lock);
    let mut expected = vec![stage_name(&f), String::from("mine.mp4")];
    expected.sort();
    assert_eq!(f.files(), expected);
    // The owned stage is still renamed by the next export.
    assert!(matches!(f.run(PLENTY).unwrap(), ExportOutcome::Exported(_)));
    assert_eq!(f.files(), ["clip.mp4", "mine.mp4"]);
}

#[test]
fn the_intent_is_marked_again_only_for_a_recording_still_owed() {
    let f = Fixture::new();
    fs::remove_file(f.pending()).unwrap();
    ensure_export_pending(&f.root, &f.dir, f.id).unwrap();
    assert!(f.pending().is_file());
    assert!(matches!(f.run(PLENTY).unwrap(), ExportOutcome::Exported(_)));
    // Exported: a second chance writes nothing.
    ensure_export_pending(&f.root, &f.dir, f.id).unwrap();
    assert!(!f.pending().exists());
    // Discarded: neither.
    let g = Fixture::new();
    fs::remove_file(g.pending()).unwrap();
    fs::create_dir_all(g.root.join("tmp")).unwrap();
    fs::write(crate::recording::discard_intent_path(&g.root, g.id), b"").unwrap();
    ensure_export_pending(&g.root, &g.dir, g.id).unwrap();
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

#[test]
fn export_reaches_a_folder_past_max_path() {
    let f = Fixture::new();
    let deep = f.root.join("a".repeat(120)).join("b".repeat(120));
    assert!(deep.as_os_str().len() > 260, "{}", deep.display());
    let outcome =
        export_recording(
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
    assert_eq!(Intent::parse(&staging.encode()).unwrap(), Some(staging.clone()));
    // An intent of an earlier build names no folder; it still reads.
    let older = Intent::parse(".mdcap-export-x.tmp\n\n0\n0\n").unwrap().unwrap();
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
    assert_eq!(text(r"\\?\UNC\server\share\clip.mp4"), r"\\server\share\clip.mp4");
    assert_eq!(text(r"C:\lib\clip.mp4"), r"C:\lib\clip.mp4");
    assert_eq!(text(r"\\server\share\clip.mp4"), r"\\server\share\clip.mp4");
    // A relative path is made absolute, never verbatim.
    let relative = text("clip.mp4");
    assert!(Path::new(&relative).is_absolute() && !relative.starts_with(r"\\?\"), "{relative}");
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
    crate::recording_thumbnail(&root, &dir, f.id).unwrap();
    let png = fs::read(f.dir.join(THUMBNAIL)).unwrap();
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n") && png.len() > 100, "{}", png.len());
    assert!(!f.dir.join(THUMBNAIL_TEMP).exists());
    assert_eq!(f.owed(), [(true, false)]);
}
