use super::*;
use crate::{
    FreeSpace, Published, RecordingRecovery, RecordingStart, StartedRecording, recover_recordings,
    recover_startup_recordings, start_recording,
};
use mdcap_model::{
    geom::Rect,
    journal::{self, Record},
    names::Fields,
};
use std::{
    sync::{
        Arc, Barrier,
        atomic::{AtomicU32, Ordering},
    },
    thread,
};

const FIXTURE: &[u8] =
    include_bytes!("../../mdcap-mux/tests/fixtures/no-pause-phase-521-56930bc.fragmented.mp4");
const TIMEOUT: Duration = Duration::from_secs(20);

struct Space(u64);

impl FreeSpace for Space {
    fn free_bytes(&self, _: &Path) -> io::Result<u64> {
        Ok(self.0)
    }
}

const PLENTY: Space = Space(u64::MAX);

struct Root(PathBuf);

impl Root {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "mdcap-unmarked-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn records(&self) -> Vec<Record> {
        fs::read_to_string(self.0.join("journal.txt"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| journal::decode_line(line).ok())
            .collect()
    }

    fn finished(&self, wanted: CaptureId) -> usize {
        self.records()
            .iter()
            .filter(|record| matches!(record, Record::Finished { id, .. } if *id == wanted))
            .count()
    }

    fn deleted(&self, wanted: CaptureId) -> usize {
        self.records()
            .iter()
            .filter(|record| matches!(record, Record::Deleted { id, .. } if *id == wanted))
            .count()
    }

    /// Reconciliation with a clock well past the quiet period and no live writer.
    fn reconcile(&self) -> Reconciliation {
        self.reconcile_at(|_| Ok(()))
    }

    fn reconcile_at(&self, checkpoint: impl Fn(Step) -> io::Result<()>) -> Reconciliation {
        reconcile_with(
            &self.0,
            Instant::now() + TIMEOUT,
            &Probes {
                now: &later,
                writer_holds: &|_| Ok(false),
                recorder_alive: &|_, _| false,
                checkpoint: &checkpoint,
                wait: &|_| {},
            },
        )
    }

    /// Reconciliation a day after a pass first missed a folder.
    fn reconcile_next_day(&self) -> Reconciliation {
        reconcile_with(
            &self.0,
            Instant::now() + TIMEOUT,
            &Probes {
                now: &|| SystemTime::now() + CONFIRM_MISSING + QUIET * 2,
                writer_holds: &|_| Ok(false),
                recorder_alive: &|_, _| false,
                checkpoint: &|_| Ok(()),
                wait: &|_| {},
            },
        )
    }

    /// A note that a pass missed the take's folder more than a day ago.
    fn missed_long_ago(&self, id: CaptureId) {
        let since = SystemTime::now() - CONFIRM_MISSING * 2;
        let ms = since
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        fs::write(missing_note(&self.0, id), ms.to_string()).unwrap();
        // The library's date folders have not changed since.
        let mut level = self.0.clone();
        for name in ["", "2026", "12", "10"] {
            level.push(name);
            if level.is_dir() {
                open_folder(&level)
                    .set_modified(since - Duration::from_secs(3600))
                    .unwrap();
            }
        }
    }

    fn recover(&self) -> RecordingRecovery {
        let report = recover_recordings(&self.0, &PLENTY, Instant::now() + TIMEOUT).unwrap();
        assert!(!report.timed_out);
        report
    }

    fn unmarked(&self) -> Vec<UnmarkedRecording> {
        unmarked_recordings(&self.0).unwrap()
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn later() -> SystemTime {
    SystemTime::now() + QUIET * 2
}

fn start() -> RecordingStart<'static> {
    RecordingStart {
        // 2026-12-10 12:00 UTC, the date of the folder below.
        time_ms: 1_796_904_000_000,
        fields: Fields {
            year: 2026,
            month: 12,
            day: 10,
            ..Fields::default()
        },
        region: Rect::new(0, 0, 1280, 720),
        source: "wgc",
        extra_meta: "codec=h264\n",
    }
}

struct Take {
    id: CaptureId,
    directory: PathBuf,
    marker: PathBuf,
    part: PathBuf,
    clip: PathBuf,
}

impl Take {
    fn live(root: &Root, data: Option<&[u8]>) -> (Self, StartedRecording) {
        let lease = start_recording(&root.0, &start()).unwrap();
        let take = Self {
            id: lease.id,
            directory: lease.directory.clone(),
            marker: lease.marker.clone(),
            part: lease.part_path(),
            clip: lease.directory.join(CLIP_FILE),
        };
        if let Some(data) = data {
            fs::write(&take.part, data).unwrap();
        }
        (take, lease)
    }

    /// A dead take whose marker was deleted from outside.
    fn unmarked(root: &Root, data: Option<&[u8]>) -> Self {
        let (take, lease) = Self::live(root, data);
        lease.release();
        fs::remove_file(&take.marker).unwrap();
        take
    }

    fn folder_state(&self, part: bool, clip: bool) -> UnmarkedState {
        UnmarkedState::Folder {
            directory: self.directory.clone(),
            part,
            clip,
        }
    }

    fn remove_folder(&self) {
        fs::remove_dir_all(&self.directory).unwrap();
    }

    fn assert_recovered(&self, root: &Root) {
        assert!(self.clip.is_file());
        assert!(!self.part.exists() && !self.marker.exists());
        assert_eq!(root.finished(self.id), 1);
        assert_eq!(root.deleted(self.id), 0);
        assert!(root.unmarked().is_empty());
    }
}

/// Moves every entry of a folder and the folder itself out of the quiet period.
fn age(directory: &Path) {
    let old = SystemTime::now() - QUIET * 4;
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
    }
    open_folder(directory).set_modified(old).unwrap();
}

/// A folder handle that may change the folder's times.
#[cfg(windows)]
fn open_folder(directory: &Path) -> File {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
    // FILE_WRITE_ATTRIBUTES: a folder opens only with backup semantics, and setting
    // its times needs attribute access rather than read access.
    File::options()
        .access_mode(0x100)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(directory)
        .unwrap()
}

#[cfg(not(windows))]
fn open_folder(directory: &Path) -> File {
    File::open(directory).unwrap()
}

fn init_end(bytes: &[u8]) -> usize {
    // This real A/V fixture starts with ftyp, then moov.
    let size = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    let moov = size(0);
    assert_eq!(&bytes[moov + 4..moov + 8], b"moov");
    moov + size(moov)
}

#[test]
fn takes_with_their_marker_or_a_final_record_are_not_unmarked() {
    let root = Root::new();
    let (live, lease) = Take::live(&root, Some(FIXTURE));
    let (dead, dead_lease) = Take::live(&root, Some(FIXTURE));
    dead_lease.release();
    let finished = Take::unmarked(&root, Some(FIXTURE));
    assert_eq!(root.reconcile().remarked, [finished.id]);
    root.recover();
    finished.assert_recovered(&root);

    assert!(root.unmarked().is_empty(), "{:?}", root.unmarked());
    let report = root.reconcile();
    assert!(report.remarked.is_empty() && report.deleted.is_empty() && report.deferred.is_empty());
    // The marker pass handled the dead take that kept its marker; the live one is untouched.
    dead.assert_recovered(&root);
    assert!(live.marker.exists() && !live.clip.exists());
    assert_eq!(fs::read(&live.part).unwrap(), FIXTURE);
    drop(lease);
}

#[test]
fn a_good_part_is_remarked_then_recovered_once() {
    let root = Root::new();
    let take = Take::unmarked(&root, Some(FIXTURE));
    assert_eq!(
        root.unmarked(),
        [UnmarkedRecording {
            id: take.id,
            state: take.folder_state(true, false),
            discard_pending: false,
        }]
    );
    // The ordinary marker pass alone cannot see the take.
    let report = root.recover();
    assert!(report.recovered.is_empty() && report.unrecoverable.is_empty());
    assert_eq!(root.finished(take.id), 0);

    let report = root.reconcile();
    assert_eq!(report.remarked, [take.id]);
    assert!(take.marker.is_file() && !take.clip.exists());
    let report = root.recover();
    assert_eq!(report.recovered.len(), 1, "{report:?}");
    assert_eq!(report.recovered[0].finish.published, Published::Progressive);
    take.assert_recovered(&root);
    for _ in 0..2 {
        let again = root.reconcile();
        assert!(again.remarked.is_empty() && again.deleted.is_empty());
        assert!(root.recover().recovered.is_empty());
        take.assert_recovered(&root);
    }
}

#[test]
fn startup_reconciles_recovers_and_offers_a_quiet_take() {
    let root = Root::new();
    let take = Take::unmarked(&root, Some(FIXTURE));
    age(&take.directory);
    let report = recover_startup_recordings(&root.0, &PLENTY, TIMEOUT).unwrap();
    assert_eq!(report.recovered.len(), 1, "{report:?}");
    assert!(
        report
            .diagnostics
            .iter()
            .any(|line| line.contains("restored a missing recording marker"))
    );
    take.assert_recovered(&root);
    let offers = crate::pending_recovery_offers(&root.0).unwrap();
    assert_eq!(
        offers.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        [take.id]
    );
    let again = recover_startup_recordings(&root.0, &PLENTY, TIMEOUT).unwrap();
    assert!(again.recovered.is_empty() && again.retry.is_empty() && again.unrecoverable.is_empty());
    assert_eq!(root.finished(take.id), 1);
}

#[test]
fn a_take_that_just_ended_is_remarked_after_its_quiet_period_in_the_same_pass() {
    use std::sync::Mutex;
    let root = Root::new();
    let take = Take::unmarked(&root, Some(FIXTURE));
    // The recorder just ended: everything in the folder is seconds old.
    let skew = Mutex::new(Duration::ZERO);
    let waits = Mutex::new(Vec::new());
    let now = || SystemTime::now() + *skew.lock().unwrap();
    let wait = |time: Duration| {
        waits.lock().unwrap().push(time);
        *skew.lock().unwrap() += time;
    };
    let report = reconcile_with(
        &root.0,
        Instant::now() + QUIET * 2,
        &Probes {
            now: &now,
            writer_holds: &|_| Ok(false),
            recorder_alive: &|_, _| false,
            checkpoint: &|_| Ok(()),
            wait: &wait,
        },
    );
    assert_eq!(report.remarked, [take.id], "{report:?}");
    assert!(report.deferred.is_empty(), "{report:?}");
    let waits = waits.into_inner().unwrap();
    assert_eq!(waits.len(), 1);
    assert!(
        waits[0] > QUIET / 2 && waits[0] <= QUIET + Duration::from_secs(1),
        "{waits:?}"
    );
    root.recover();
    take.assert_recovered(&root);
}

#[test]
fn a_quiet_period_that_does_not_fit_the_deadline_is_not_waited_out() {
    let root = Root::new();
    let take = Take::unmarked(&root, Some(FIXTURE));
    let report = reconcile_with(
        &root.0,
        Instant::now() + QUIET,
        &Probes {
            now: &SystemTime::now,
            writer_holds: &|_| Ok(false),
            recorder_alive: &|_, _| false,
            checkpoint: &|_| Ok(()),
            wait: &|_| panic!("waited past the deadline"),
        },
    );
    assert_eq!(report.deferred.len(), 1);
    assert_eq!(report.deferred[0].0, take.id);
    assert!(!take.marker.exists());
}

#[test]
fn a_held_or_running_take_is_not_waited_for() {
    let root = Root::new();
    let take = Take::unmarked(&root, Some(FIXTURE));
    let meta = take.directory.join("meta.txt");
    let mut text = fs::read_to_string(&meta).unwrap();
    text.push_str("recorder_pid=4242\nrecorder_created=777\n");
    fs::write(&meta, text).unwrap();
    for (writer, alive) in [(true, false), (false, true)] {
        let report = reconcile_with(
            &root.0,
            Instant::now() + TIMEOUT * 10,
            &Probes {
                now: &SystemTime::now,
                writer_holds: &|_| Ok(writer),
                recorder_alive: &|_, _| alive,
                checkpoint: &|_| Ok(()),
                wait: &|_| panic!("waited for a take another process holds"),
            },
        );
        assert_eq!(report.deferred.len(), 1, "{report:?}");
        assert!(!take.marker.exists());
    }
}

#[test]
fn startup_defers_a_take_that_changed_within_the_quiet_period() {
    let root = Root::new();
    let take = Take::unmarked(&root, Some(FIXTURE));
    let report = recover_startup_recordings(&root.0, &PLENTY, TIMEOUT).unwrap();
    assert!(report.recovered.is_empty());
    assert_eq!(report.retry.len(), 1);
    assert_eq!(report.retry[0].0, take.id);
    assert!(report.retry[0].1.contains("too recently"), "{report:?}");
    assert!(!take.marker.exists());
    assert_eq!(fs::read(&take.part).unwrap(), FIXTURE);
    assert_eq!(root.finished(take.id) + root.deleted(take.id), 0);
}

#[test]
fn a_live_recorder_whose_marker_was_deleted_is_not_adopted() {
    let root = Root::new();
    let (take, lease) = Take::live(&root, Some(FIXTURE));
    fs::remove_file(&take.marker).unwrap();
    // Fresh writes keep the folder inside the quiet period.
    let report = reconcile_unmarked_recordings(&root.0, Instant::now() + TIMEOUT);
    assert!(report.remarked.is_empty());
    assert_eq!(report.deferred.len(), 1);
    // A paused recorder writes nothing; its open part handle still defers adoption.
    let held = reconcile_with(
        &root.0,
        Instant::now() + TIMEOUT,
        &Probes {
            now: &later,
            writer_holds: &|path| Ok(path.ends_with(PART_FILE)),
            recorder_alive: &|_, _| false,
            checkpoint: &|_| Ok(()),
            wait: &|_| {},
        },
    );
    assert!(held.remarked.is_empty());
    assert_eq!(held.deferred.len(), 1);
    assert!(held.deferred[0].1.contains("open for writing"));
    assert!(!take.marker.exists());
    assert_eq!(fs::read(&take.part).unwrap(), FIXTURE);
    drop(lease);
}

#[cfg(windows)]
#[test]
fn the_windows_probe_sees_a_part_open_for_writing() {
    let root = Root::new();
    let part = root.0.join(PART_FILE);
    let writer = File::create(&part).unwrap();
    assert!(writer_holds(&part).unwrap());
    drop(writer);
    let reader = File::open(&part).unwrap();
    assert!(!writer_holds(&part).unwrap());
    drop(reader);
    assert!(!writer_holds(&root.0.join("absent")).unwrap());
}

#[test]
fn a_folder_without_media_is_retired_by_the_marker_pass() {
    let root = Root::new();
    let take = Take::unmarked(&root, None);
    assert_eq!(root.unmarked()[0].state, take.folder_state(false, false));
    // The media may still be on its way: the first pass only counts from now.
    let report = root.reconcile();
    assert!(report.remarked.is_empty(), "{report:?}");
    assert!(report.deferred[0].1.contains("no media yet"), "{report:?}");
    assert!(!take.marker.exists());
    assert!(missing_note(&root.0, take.id).is_file());
    assert_eq!(root.reconcile_next_day().remarked, [take.id]);
    assert!(!missing_note(&root.0, take.id).exists());
    for _ in 0..2 {
        let report = root.recover();
        assert!(report.recovered.is_empty() && report.unrecoverable.is_empty());
        assert!(!take.directory.exists() && !take.marker.exists());
        assert_eq!(root.deleted(take.id), 1);
        assert!(root.reconcile().remarked.is_empty());
    }
}

#[test]
fn media_that_arrives_after_its_folder_is_recovered() {
    let root = Root::new();
    let take = Take::unmarked(&root, None);
    // A sync or restore made the folder first.
    assert!(root.reconcile().remarked.is_empty());
    let note = missing_note(&root.0, take.id);
    let first = fs::read_to_string(&note).unwrap();
    assert!(root.reconcile().remarked.is_empty());
    assert_eq!(fs::read_to_string(&note).unwrap(), first);
    // An empty part arriving after the first look is not media yet, but starts the day
    // again.
    let since: u64 = first.trim().parse().unwrap();
    let after = SystemTime::UNIX_EPOCH + Duration::from_millis(since) + QUIET;
    fs::write(&take.part, b"").unwrap();
    File::options()
        .write(true)
        .open(&take.part)
        .unwrap()
        .set_modified(after)
        .unwrap();
    assert!(root.reconcile_next_day().remarked.is_empty());
    assert_ne!(fs::read_to_string(&note).unwrap(), first);
    assert_eq!(root.deleted(take.id), 0);
    // Then the media arrives, and the take is recovered with no wait.
    fs::write(&take.part, FIXTURE).unwrap();
    age(&take.directory);
    assert_eq!(root.reconcile().remarked, [take.id]);
    assert!(!note.exists());
    root.recover();
    take.assert_recovered(&root);
}

#[test]
fn a_folder_with_no_recording_but_other_files_is_left_alone() {
    let root = Root::new();
    let take = Take::unmarked(&root, None);
    fs::write(take.directory.join("my video.mp4"), FIXTURE).unwrap();
    age(&take.directory);
    for _ in 0..2 {
        let report = root.reconcile_next_day();
        assert_eq!(report.unrecoverable.len(), 1, "{report:?}");
        assert!(report.unrecoverable[0].1.contains("my video.mp4"));
        assert!(!take.marker.exists());
        assert_eq!(root.deleted(take.id), 0);
    }
    assert_eq!(
        fs::read(take.directory.join("my video.mp4")).unwrap(),
        FIXTURE
    );
}

#[test]
fn a_year_folder_renamed_to_any_name_leaves_a_missing_take_unproven() {
    let root = Root::new();
    let take = Take::unmarked(&root, Some(FIXTURE));
    let archive = root.0.join("archive");
    fs::rename(root.0.join("2026"), &archive).unwrap();
    assert_eq!(root.unmarked()[0].state, UnmarkedState::Unseen);
    root.missed_long_ago(take.id);
    let report = root.reconcile_next_day();
    assert!(report.deleted.is_empty(), "{report:?}");
    assert_eq!(root.deleted(take.id), 0);
    let moved = archive.join(take.directory.strip_prefix(root.0.join("2026")).unwrap());
    assert_eq!(fs::read(moved.join(PART_FILE)).unwrap(), FIXTURE);
}

#[test]
fn folders_beside_the_years_that_hold_no_months_do_not_stop_a_proof() {
    let root = Root::new();
    let take = Take::unmarked(&root, None);
    take.remove_folder();
    fs::create_dir_all(root.0.join("exports/report")).unwrap();
    fs::create_dir_all(root.0.join("damaged/120000-x")).unwrap();
    assert_eq!(root.unmarked()[0].state, UnmarkedState::Missing);
}

#[test]
fn a_header_only_part_is_retired_as_an_empty_take() {
    let root = Root::new();
    let take = Take::unmarked(&root, Some(&FIXTURE[..init_end(FIXTURE)]));
    assert_eq!(root.reconcile().remarked, [take.id]);
    root.recover();
    assert!(!take.directory.exists() && !take.marker.exists());
    assert_eq!(root.deleted(take.id), 1);
    assert!(root.unmarked().is_empty());
}

#[test]
fn a_clip_without_part_or_finished_is_validated_and_journaled() {
    let root = Root::new();
    let take = Take::unmarked(&root, None);
    fs::write(&take.clip, FIXTURE).unwrap();
    assert_eq!(root.unmarked()[0].state, take.folder_state(false, true));
    assert_eq!(root.reconcile().remarked, [take.id]);
    let report = root.recover();
    assert_eq!(report.recovered.len(), 1, "{report:?}");
    assert_eq!(report.recovered[0].finish.published, Published::Fragmented);
    assert_eq!(fs::read(&take.clip).unwrap(), FIXTURE);
    take.assert_recovered(&root);
}

#[test]
fn a_part_and_clip_pair_is_compared_before_the_part_goes() {
    let root = Root::new();
    let take = Take::unmarked(&root, Some(FIXTURE));
    fs::write(&take.clip, FIXTURE).unwrap();
    assert_eq!(root.unmarked()[0].state, take.folder_state(true, true));
    assert_eq!(root.reconcile().remarked, [take.id]);
    let report = root.recover();
    assert_eq!(report.recovered.len(), 1, "{report:?}");
    take.assert_recovered(&root);
}

#[test]
fn damaged_media_stays_on_disk_under_the_restored_marker() {
    let root = Root::new();
    let data = &FIXTURE[init_end(FIXTURE)..];
    let take = Take::unmarked(&root, Some(data));
    assert_eq!(root.reconcile().remarked, [take.id]);
    for _ in 0..2 {
        let report = root.recover();
        assert_eq!(report.unrecoverable.len(), 1, "{report:?}");
        assert_eq!(report.unrecoverable[0].0, take.id);
        assert_eq!(fs::read(&take.part).unwrap(), data);
        assert!(take.marker.is_file() && !take.clip.exists());
        assert_eq!(root.finished(take.id) + root.deleted(take.id), 0);
        // The take has its marker again, so reconciliation leaves it to the marker pass.
        assert!(root.unmarked().is_empty());
        assert!(root.reconcile().remarked.is_empty());
    }
}

#[test]
fn a_missing_folder_records_deletion_once() {
    let root = Root::new();
    let take = Take::unmarked(&root, Some(FIXTURE));
    take.remove_folder();
    assert_eq!(root.unmarked()[0].state, UnmarkedState::Missing);
    // One miss proves nothing: the first passes only note it.
    for _ in 0..2 {
        let report = root.reconcile();
        assert!(
            report.deleted.is_empty() && report.deferred.len() == 1,
            "{report:?}"
        );
        assert_eq!(root.deleted(take.id), 0);
        assert!(missing_note(&root.0, take.id).is_file());
    }
    for _ in 0..2 {
        let report = root.reconcile_next_day();
        assert!(
            report.remarked.is_empty() && report.deferred.is_empty(),
            "{report:?}"
        );
        assert_eq!(root.deleted(take.id), 1);
        assert!(!missing_note(&root.0, take.id).exists());
        assert!(root.unmarked().is_empty());
        assert!(!take.marker.exists());
        assert!(root.recover().recovered.is_empty());
    }
    assert!(crate::capture_by_id(&root.0, take.id).unwrap().is_none());
}

#[cfg(unix)]
#[test]
fn a_linked_date_level_leaves_a_missing_folder_unproven() {
    let root = Root::new();
    let take = Take::unmarked(&root, None);
    let elsewhere = root.0.join("elsewhere");
    fs::rename(root.0.join("2026"), &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, root.0.join("2026")).unwrap();
    assert_eq!(root.unmarked()[0].state, UnmarkedState::Unseen);
    let report = root.reconcile();
    assert_eq!(report.deferred.len(), 1);
    assert_eq!(root.deleted(take.id), 0);
    assert!(!take.marker.exists());
}

#[cfg(unix)]
#[test]
fn a_linked_capture_folder_is_not_adopted_or_tombstoned() {
    let root = Root::new();
    let take = Take::unmarked(&root, Some(FIXTURE));
    let elsewhere = root.0.join("elsewhere");
    fs::rename(&take.directory, &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &take.directory).unwrap();
    assert_eq!(root.unmarked()[0].state, UnmarkedState::Unseen);
    root.reconcile();
    assert_eq!(root.deleted(take.id), 0);
    assert!(!take.marker.exists());
    assert_eq!(fs::read(elsewhere.join(PART_FILE)).unwrap(), FIXTURE);
}

#[test]
fn duplicate_folders_are_reported_and_left_alone() {
    let root = Root::new();
    let take = Take::unmarked(&root, Some(FIXTURE));
    let copy = root
        .0
        .join("2026/12/11")
        .join(take.directory.file_name().unwrap());
    fs::create_dir_all(&copy).unwrap();
    fs::copy(take.directory.join("meta.txt"), copy.join("meta.txt")).unwrap();
    let mut expected = vec![take.directory.clone(), copy.clone()];
    expected.sort();
    assert_eq!(root.unmarked()[0].state, UnmarkedState::Duplicate(expected));
    for _ in 0..2 {
        let report = root.reconcile();
        assert_eq!(report.unrecoverable.len(), 1);
        assert!(report.unrecoverable[0].1.contains("2 folders"));
        assert!(!take.marker.exists());
        assert_eq!(fs::read(&take.part).unwrap(), FIXTURE);
        assert_eq!(root.finished(take.id) + root.deleted(take.id), 0);
    }
    // At startup the reason goes to the log, not to a warning shown at every start.
    let report = recover_startup_recordings(&root.0, &PLENTY, TIMEOUT).unwrap();
    assert!(report.unrecoverable.is_empty(), "{report:?}");
    assert!(
        report
            .diagnostics
            .iter()
            .any(|line| line.contains("cannot recover") && line.contains("2 folders")),
        "{report:?}"
    );
    assert!(!take.marker.exists());
}

#[test]
fn a_folder_whose_metadata_names_another_capture_is_left_alone() {
    for meta in ["kind=screenshot\n", "id=00000000-0000\nkind=recording\n"] {
        let root = Root::new();
        let take = Take::unmarked(&root, Some(FIXTURE));
        fs::write(take.directory.join("meta.txt"), meta).unwrap();
        assert!(matches!(
            root.unmarked()[0].state,
            UnmarkedState::Foreign { .. }
        ));
        let report = root.reconcile();
        assert_eq!(report.unrecoverable.len(), 1, "{meta}");
        assert!(!take.marker.exists());
        assert_eq!(root.finished(take.id) + root.deleted(take.id), 0);
    }
}

#[test]
fn a_missing_meta_file_does_not_block_recovery() {
    let root = Root::new();
    let take = Take::unmarked(&root, Some(FIXTURE));
    fs::remove_file(take.directory.join("meta.txt")).unwrap();
    assert_eq!(root.reconcile().remarked, [take.id]);
    assert_eq!(root.recover().recovered.len(), 1);
    assert!(take.clip.is_file() && !take.part.exists());
    assert_eq!(root.finished(take.id), 1);
}

#[test]
fn a_discard_intent_waits_for_the_restored_marker_and_completes() {
    let root = Root::new();
    let (take, started) = Take::live(&root, Some(FIXTURE));
    started.register(
        PART_FILE,
        crate::recording::OwnedFile::of(&File::open(&take.part).unwrap()).unwrap(),
    );
    crate::request_recording_discard(&root.0, &started).unwrap();
    started.release();
    fs::remove_file(&take.marker).unwrap();
    let intent = crate::recording::discard_intent_path(&root.0, take.id);
    // Neither screenshot recovery nor the marker pass may drop the intent while the take
    // is still unfinished.
    crate::recover(&root.0, None).unwrap();
    root.recover();
    assert!(intent.is_file());
    assert_eq!(
        root.unmarked(),
        [UnmarkedRecording {
            id: take.id,
            state: take.folder_state(true, false),
            discard_pending: true,
        }]
    );
    assert_eq!(root.reconcile().remarked, [take.id]);
    for _ in 0..2 {
        let report = root.recover();
        assert!(report.recovered.is_empty(), "{report:?}");
        assert_eq!(root.deleted(take.id), 1);
        assert_eq!(root.finished(take.id), 0);
        assert!(!take.part.exists() && !take.clip.exists());
        assert!(!take.marker.exists() && !intent.exists());
        assert!(root.reconcile().remarked.is_empty());
    }
}

#[test]
fn an_unreadable_intent_without_marker_is_retired_and_the_take_recovered() {
    let root = Root::new();
    let take = Take::unmarked(&root, Some(FIXTURE));
    let intent = crate::recording::discard_intent_path(&root.0, take.id);
    fs::write(&intent, b"no file identities").unwrap();
    let report = root.recover();
    assert!(
        report
            .diagnostics
            .iter()
            .any(|line| line.contains("no recording marker"))
    );
    assert!(!intent.exists());
    assert_eq!(root.reconcile().remarked, [take.id]);
    assert_eq!(root.recover().recovered.len(), 1);
    take.assert_recovered(&root);
}

#[test]
fn an_intent_for_a_settled_take_without_marker_is_still_retired() {
    let root = Root::new();
    let (take, started) = Take::live(&root, Some(FIXTURE));
    started.register(
        PART_FILE,
        crate::recording::OwnedFile::of(&File::open(&take.part).unwrap()).unwrap(),
    );
    crate::request_recording_discard(&root.0, &started).unwrap();
    started.release();
    fs::remove_file(&take.marker).unwrap();
    {
        let _lock = crate::recording::lock_journal(&root.0).unwrap();
        crate::recording::append_deleted(&root.0, take.id).unwrap();
    }
    let intent = crate::recording::discard_intent_path(&root.0, take.id);
    root.recover();
    assert!(!intent.exists());
    // Without the marker nothing authorizes deleting the files.
    assert_eq!(fs::read(&take.part).unwrap(), FIXTURE);
}

#[test]
fn interrupted_reconciliation_converges_on_rerun() {
    let folder_steps = [
        Step::Surveyed,
        Step::Locked,
        Step::MarkerPublished,
        Step::MarkerSynced,
    ];
    for stop in folder_steps {
        let root = Root::new();
        let take = Take::unmarked(&root, Some(FIXTURE));
        let report = root.reconcile_at(|step| {
            if step == stop {
                Err(io::Error::other("interrupted"))
            } else {
                Ok(())
            }
        });
        assert!(report.remarked.is_empty(), "{stop:?}");
        assert_eq!(
            take.marker.exists(),
            matches!(stop, Step::MarkerPublished | Step::MarkerSynced),
            "{stop:?}"
        );
        if take.marker.exists() {
            // A published marker is already complete.
            assert!(
                crate::recording::claim_recording(&root.0, take.id)
                    .unwrap()
                    .is_some_and(|claim| claim.entry.directory.as_ref() == Some(&take.directory))
            );
        }
        for _ in 0..2 {
            root.reconcile();
            root.recover();
            take.assert_recovered(&root);
        }
        let temps = fs::read_dir(root.0.join("tmp"))
            .unwrap()
            .filter(|entry| {
                entry
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_str()
                    .is_some_and(crate::is_temp)
            })
            .count();
        assert_eq!(temps, 0, "{stop:?}");
    }
    for stop in [Step::Surveyed, Step::Locked, Step::Tombstoned] {
        let root = Root::new();
        let take = Take::unmarked(&root, None);
        take.remove_folder();
        root.missed_long_ago(take.id);
        root.reconcile_at(|step| {
            if step == stop {
                Err(io::Error::other("interrupted"))
            } else {
                Ok(())
            }
        });
        assert_eq!(root.deleted(take.id), usize::from(stop == Step::Tombstoned));
        for _ in 0..2 {
            root.reconcile();
            assert_eq!(root.deleted(take.id), 1, "{stop:?}");
            assert!(root.unmarked().is_empty());
        }
    }
}

#[test]
fn a_stale_marker_temp_from_a_killed_pass_does_not_block_a_rerun() {
    let root = Root::new();
    let take = Take::unmarked(&root, Some(FIXTURE));
    let stale = root.0.join("tmp/.mdcap-1-0.tmp");
    let relative = take.directory.strip_prefix(&root.0).unwrap();
    fs::write(&stale, relative.to_string_lossy().as_bytes()).unwrap();
    assert_eq!(root.reconcile().remarked, [take.id]);
    root.recover();
    take.assert_recovered(&root);
    assert!(
        stale.exists(),
        "only the age-based temp sweep removes another pass's temp"
    );
}

#[test]
fn concurrent_reconciliation_and_recovery_publish_one_marker_and_one_record() {
    for round in 0..8 {
        let root = Arc::new(Root::new());
        let take = Take::unmarked(&root, Some(FIXTURE));
        let gone = Take::unmarked(&root, None);
        gone.remove_folder();
        root.missed_long_ago(gone.id);
        let threads = 4;
        let barrier = Arc::new(Barrier::new(threads));
        let handles: Vec<_> = (0..threads)
            .map(|n| {
                let root = Arc::clone(&root);
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    barrier.wait();
                    let reconciled = root.reconcile();
                    // Half the passes recover right away, racing the others' reconciliation.
                    if (n + round) % 2 == 0 {
                        recover_recordings(&root.0, &PLENTY, Instant::now() + TIMEOUT).unwrap();
                    }
                    reconciled
                })
            })
            .collect();
        let reports: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let remarked: usize = reports.iter().map(|r| r.remarked.len()).sum();
        let deleted: usize = reports.iter().map(|r| r.deleted.len()).sum();
        assert!(remarked == 1 && deleted == 1, "{reports:?}");
        root.recover();
        take.assert_recovered(&root);
        assert_eq!(root.deleted(gone.id), 1);
        assert!(root.unmarked().is_empty());
    }
}

#[test]
fn an_expired_deadline_changes_nothing() {
    let root = Root::new();
    let take = Take::unmarked(&root, Some(FIXTURE));
    let report = reconcile_with(
        &root.0,
        Instant::now(),
        &Probes {
            now: &later,
            writer_holds: &|_| Ok(false),
            recorder_alive: &|_, _| false,
            checkpoint: &|_| Ok(()),
            wait: &|_| {},
        },
    );
    assert!(report.timed_out);
    assert!(report.remarked.is_empty() && report.deleted.is_empty());
    assert!(!take.marker.exists());
}

#[test]
fn a_library_without_unmarked_takes_is_not_walked() {
    let root = Root::new();
    let (_take, lease) = Take::live(&root, Some(FIXTURE));
    let report = root.reconcile_at(|step| {
        assert_ne!(step, Step::Surveyed, "survey reported work to do");
        Ok(())
    });
    assert!(report.remarked.is_empty() && report.deferred.is_empty());
    drop(lease);
}

#[test]
fn a_folder_that_arrives_after_the_walk_is_not_tombstoned() {
    let root = Root::new();
    let take = Take::unmarked(&root, Some(FIXTURE));
    let saved = root.0.join("saved");
    fs::rename(&take.directory, &saved).unwrap();
    root.missed_long_ago(take.id);
    // A copy or restore puts the folder back while the pass waits for the journal lock.
    let report = root.reconcile_at(|step| {
        if step == Step::Locked {
            fs::rename(&saved, &take.directory)?;
        }
        Ok(())
    });
    assert!(report.deleted.is_empty(), "{report:?}");
    assert_eq!(report.deferred.len(), 1);
    assert_eq!(root.deleted(take.id), 0);
    age(&take.directory);
    assert_eq!(root.reconcile().remarked, [take.id]);
    root.recover();
    take.assert_recovered(&root);
}

#[test]
fn a_library_that_changed_recently_does_not_prove_a_folder_gone() {
    let root = Root::new();
    let take = Take::unmarked(&root, Some(FIXTURE));
    take.remove_folder();
    // The real clock: the day folder lost the capture folder just now.
    let report = reconcile_with(
        &root.0,
        Instant::now() + TIMEOUT,
        &Probes {
            now: &SystemTime::now,
            writer_holds: &|_| Ok(false),
            recorder_alive: &|_, _| false,
            checkpoint: &|_| Ok(()),
            wait: &|_| {},
        },
    );
    assert!(report.deleted.is_empty(), "{report:?}");
    assert!(report.deferred[0].1.contains("too recently"));
    assert_eq!(root.deleted(take.id), 0);
    root.missed_long_ago(take.id);
    assert_eq!(root.reconcile().deleted, [take.id]);
}

#[test]
fn renamed_folders_leave_a_missing_take_unproven() {
    let root = Root::new();
    let take = Take::unmarked(&root, Some(FIXTURE));
    let copy = take.directory.with_file_name(format!(
        "{} (2)",
        take.directory.file_name().unwrap().to_string_lossy()
    ));
    fs::rename(&take.directory, &copy).unwrap();
    assert_eq!(root.unmarked()[0].state, UnmarkedState::Unseen);
    let report = root.reconcile();
    assert!(report.deleted.is_empty() && report.deferred.len() == 1);
    fs::rename(&copy, &take.directory).unwrap();

    let day = take.directory.parent().unwrap().to_path_buf();
    let renamed = day.with_file_name("10 old");
    fs::rename(&day, &renamed).unwrap();
    assert_eq!(root.unmarked()[0].state, UnmarkedState::Unseen);
    let year = root.0.join("2026");
    fs::rename(&renamed, &day).unwrap();
    fs::rename(&year, root.0.join("2026 (old)")).unwrap();
    assert_eq!(root.unmarked()[0].state, UnmarkedState::Unseen);
    let report = root.reconcile();
    assert!(report.deleted.is_empty() && report.deferred.len() == 1);
    assert_eq!(root.deleted(take.id), 0);
}

#[test]
fn an_entry_dated_in_the_future_counts_as_recent() {
    let root = Root::new();
    let take = Take::unmarked(&root, Some(FIXTURE));
    age(&take.directory);
    File::options()
        .write(true)
        .open(&take.part)
        .unwrap()
        .set_modified(SystemTime::now() + QUIET * 10)
        .unwrap();
    let report = root.reconcile();
    assert!(report.remarked.is_empty(), "{report:?}");
    assert!(report.deferred[0].1.contains("too recently"));
    assert!(!take.marker.exists());
}

#[cfg(windows)]
#[test]
fn a_file_held_open_for_writing_defers_with_the_real_probe() {
    let root = Root::new();
    let take = Take::unmarked(&root, Some(FIXTURE));
    age(&take.directory);
    // A finisher writes its rewrite through one handle; the part itself is closed.
    let rewrite = take.directory.join("clip.rewrite.tmp");
    fs::write(&rewrite, b"x").unwrap();
    age(&take.directory);
    let writer = File::options().append(true).open(&rewrite).unwrap();
    let report = reconcile_with(
        &root.0,
        Instant::now() + TIMEOUT,
        &Probes {
            now: &later,
            writer_holds: &writer_holds,
            recorder_alive: &|_, _| false,
            checkpoint: &|_| Ok(()),
            wait: &|_| {},
        },
    );
    assert!(report.remarked.is_empty(), "{report:?}");
    assert!(report.deferred[0].1.contains("open for writing"));
    drop(writer);
    fs::remove_file(&rewrite).unwrap();
    age(&take.directory);
    assert_eq!(root.reconcile().remarked, [take.id]);
}

#[test]
fn a_missing_note_is_dropped_when_the_folder_returns() {
    let root = Root::new();
    let take = Take::unmarked(&root, Some(FIXTURE));
    let saved = root.0.join("saved");
    fs::rename(&take.directory, &saved).unwrap();
    root.reconcile();
    assert!(missing_note(&root.0, take.id).is_file());
    // The copy finishes a day later: the take is recovered, not deleted.
    fs::rename(&saved, &take.directory).unwrap();
    age(&take.directory);
    assert_eq!(root.reconcile_next_day().remarked, [take.id]);
    assert!(!missing_note(&root.0, take.id).exists());
    root.recover();
    take.assert_recovered(&root);
}

#[test]
fn a_running_recorder_named_in_meta_is_not_adopted() {
    let root = Root::new();
    let take = Take::unmarked(&root, Some(FIXTURE));
    let meta = take.directory.join("meta.txt");
    let mut text = fs::read_to_string(&meta).unwrap();
    text.push_str("recorder_pid=4242\nrecorder_created=777\n");
    fs::write(&meta, text).unwrap();
    age(&take.directory);
    let alive = |pid, created| (pid, created) == (4242, 777);
    let report = reconcile_with(
        &root.0,
        Instant::now() + TIMEOUT,
        &Probes {
            now: &later,
            writer_holds: &|_| Ok(false),
            recorder_alive: &alive,
            checkpoint: &|_| Ok(()),
            wait: &|_| {},
        },
    );
    assert!(report.remarked.is_empty(), "{report:?}");
    assert!(report.deferred[0].1.contains("still running"));
    assert!(!take.marker.exists() && take.directory.is_dir());
    assert_eq!(root.reconcile().remarked, [take.id]);
}

#[test]
fn a_recorder_resuming_while_the_lock_is_awaited_is_not_adopted() {
    let root = Root::new();
    let take = Take::unmarked(&root, Some(FIXTURE));
    age(&take.directory);
    // The test clock runs two quiet periods ahead, so the write that lands while the pass
    // waits for the journal lock is dated past it.
    let report = root.reconcile_at(|step| {
        if step == Step::Locked {
            File::options()
                .write(true)
                .open(&take.part)?
                .set_modified(SystemTime::now() + QUIET * 10)?;
        }
        Ok(())
    });
    assert!(report.remarked.is_empty(), "{report:?}");
    assert!(report.deferred[0].1.contains("too recently"));
    assert!(!take.marker.exists());
}

#[cfg(unix)]
#[test]
fn a_linked_folder_with_an_odd_name_leaves_a_missing_take_unproven() {
    let root = Root::new();
    let take = Take::unmarked(&root, None);
    let elsewhere = root.0.join("elsewhere");
    fs::rename(root.0.join("2026"), &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, root.0.join("2026 (old)")).unwrap();
    assert_eq!(root.unmarked()[0].state, UnmarkedState::Unseen);
    root.missed_long_ago(take.id);
    assert!(root.reconcile_next_day().deleted.is_empty());
    assert_eq!(root.deleted(take.id), 0);
}

#[test]
fn names_that_are_not_plain_ascii_do_not_stop_the_walk() {
    let root = Root::new();
    let take = Take::unmarked(&root, Some(FIXTURE));
    for dir in [root.0.clone(), root.0.join("2026"), root.0.join("2026/12")] {
        fs::write(dir.join("kış günü.txt"), b"x").unwrap();
        fs::create_dir(dir.join("日本の写真")).unwrap();
    }
    assert!(!root.unmarked().is_empty());
    let report = root.reconcile();
    assert!(report.deleted.is_empty(), "{report:?}");
    assert_eq!(report.remarked, [take.id], "{report:?}");
}

#[test]
fn a_library_change_after_the_first_miss_restarts_the_count() {
    let root = Root::new();
    let take = Take::unmarked(&root, None);
    take.remove_folder();
    root.missed_long_ago(take.id);
    let note = missing_note(&root.0, take.id);
    let first = fs::read_to_string(&note).unwrap();
    // A restore adds the day after the take's while its own folder has not arrived yet.
    fs::create_dir(root.0.join("2026/12/11")).unwrap();
    let report = root.reconcile_next_day();
    assert!(report.deleted.is_empty(), "{report:?}");
    assert_eq!(root.deleted(take.id), 0);
    assert_ne!(
        fs::read_to_string(&note).unwrap(),
        first,
        "the count started again"
    );
}

#[test]
fn captures_on_other_days_do_not_hold_the_deletion_back() {
    let root = Root::new();
    let take = Take::unmarked(&root, None);
    take.remove_folder();
    root.missed_long_ago(take.id);
    // Everyday use since the first miss: new days and months, and the root's own files.
    let later_take = CaptureId::new(1_797_500_000_000, 0).to_text();
    fs::create_dir_all(root.0.join(format!("2026/12/20/090000-{later_take}"))).unwrap();
    fs::create_dir_all(root.0.join("2027/01/02")).unwrap();
    fs::write(root.0.join("id-high-water"), "touched").unwrap();
    let report = root.reconcile_next_day();
    assert_eq!(report.deleted, [take.id], "{report:?}");
    assert_eq!(root.deleted(take.id), 1);
}

#[test]
fn a_renamed_take_folder_without_its_id_in_the_name_leaves_it_unproven() {
    let root = Root::new();
    let take = Take::unmarked(&root, Some(FIXTURE));
    let day = take.directory.parent().unwrap().to_path_buf();
    // Its meta.txt still names the take.
    let renamed = day.join("Demo take");
    fs::rename(&take.directory, &renamed).unwrap();
    assert_eq!(root.unmarked()[0].state, UnmarkedState::Unseen);
    root.missed_long_ago(take.id);
    let report = root.reconcile_next_day();
    assert!(
        report.deleted.is_empty() && report.deferred.len() == 1,
        "{report:?}"
    );

    // A folder that says nothing of which take it holds may hold this one.
    fs::remove_file(renamed.join("meta.txt")).unwrap();
    assert_eq!(root.unmarked()[0].state, UnmarkedState::Unseen);
    let report = root.reconcile_next_day();
    assert!(report.deleted.is_empty(), "{report:?}");
    assert_eq!(root.deleted(take.id), 0);
    assert_eq!(fs::read(renamed.join(PART_FILE)).unwrap(), FIXTURE);

    // One whose meta.txt names another capture does not hold it.
    let other = CaptureId::new(5, 0).to_text();
    fs::write(
        renamed.join("meta.txt"),
        format!("id={other}\nkind=recording\n"),
    )
    .unwrap();
    assert_eq!(root.unmarked()[0].state, UnmarkedState::Missing);
}

#[cfg(unix)]
#[test]
fn a_folder_name_that_is_not_unicode_leaves_a_missing_take_unproven() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let root = Root::new();
    let take = Take::unmarked(&root, None);
    let day = take.directory.parent().unwrap().to_path_buf();
    take.remove_folder();
    fs::create_dir(day.join(OsStr::from_bytes(b"take \xff"))).unwrap();
    assert_eq!(root.unmarked()[0].state, UnmarkedState::Unseen);
    root.missed_long_ago(take.id);
    assert!(root.reconcile_next_day().deleted.is_empty());
    assert_eq!(root.deleted(take.id), 0);
}
