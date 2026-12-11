use super::*;
use crate::{QueueLimits, RecFileStatus, RecFileWorker, RecordingStart, start_recording};
use mdcap_model::{geom::Rect, journal, names::Fields};
use mdcap_mux::fragment::{Codec, Cutting, FragmentWriter, VideoFormat, VideoSample};
use mdcap_mux::reader::read_sample;
use mdcap_mux::reader_frag::read_fragmented_index;
use mdcap_mux::sink::FragmentBatch;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

const HEADER: &[u8] = include_bytes!("../../mdcap-mux/tests/fixtures/h264-720.header");
const IDR: &[u8] = include_bytes!("../../mdcap-mux/tests/fixtures/h264-720-idr.annexb");
const SECOND: i64 = 10_000_000;

#[test]
fn a_rewrite_io_timeout_can_fall_back_but_a_recovery_deadline_stops_the_copy() {
    let classify = skip("write the temp");
    assert!(matches!(
        classify(io::ErrorKind::TimedOut.into()),
        Rewrote::Skipped(_)
    ));
    let expired = check_deadline(Some(Instant::now())).unwrap_err();
    assert!(matches!(classify(expired), Rewrote::Stopped(_)));
}

#[test]
fn a_rewrite_that_cannot_fit_the_budget_skips_scratch_work() {
    struct NoScratch;
    impl FreeSpace for NoScratch {
        fn free_bytes(&self, _: &Path) -> io::Result<u64> {
            panic!("the rewrite should have been skipped before checking scratch space");
        }
    }

    let bytes =
        include_bytes!("../../mdcap-mux/tests/fixtures/no-pause-phase-521-56930bc.fragmented.mp4");
    let mut movie = read_fragmented_index(&mut io::Cursor::new(bytes))
        .unwrap()
        .movie;
    movie.tracks.truncate(1);
    movie.tracks[0].samples.truncate(1);
    movie.tracks[0].samples[0].size = 300 << 20;
    let options = RewriteOptions {
        space: &NoScratch,
        deadline: Some(Instant::now() + Duration::from_secs(2)),
        checkpoint: &|_| Ok(()),
    };
    let unused = Path::new("unused");
    assert!(matches!(rewrite(unused, unused, &movie, &options),
        Err(Rewrote::Skipped(why)) if why.contains("insufficient time")));
}

struct Root(PathBuf);

#[test]
fn a_live_rewrite_over_budget_publishes_the_original_fragments() {
    struct NoScratch;
    impl FreeSpace for NoScratch {
        fn free_bytes(&self, _: &Path) -> io::Result<u64> {
            panic!("a rewrite over the live deadline must skip scratch work");
        }
    }

    let root = Root::new();
    let started = recorded(&root.0);
    let part = started.part_path();
    let bytes = fs::read(&part).unwrap();
    let mut scanned = read_fragmented_index(&mut File::open(&part).unwrap()).unwrap();
    // Model a large copy while keeping the fixture's actual bytes small.
    scanned.movie.tracks.truncate(1);
    scanned.movie.tracks[0].samples.truncate(1);
    scanned.movie.tracks[0].samples[0].size = 512 << 20;
    let finish =
        finish_scanned(&root.0, &started, &scanned, &NoScratch, vec![], |_| Ok(())).unwrap();
    assert_eq!(finish.published, Published::Fragmented);
    assert!(finish.fallback.unwrap().contains("insufficient time"));
    assert_eq!(fs::read(finish.path).unwrap(), bytes);
}

impl Root {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        Self(std::env::temp_dir().join(format!(
            "mdcap-finish-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )))
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Space(u64);

impl FreeSpace for Space {
    fn free_bytes(&self, _: &Path) -> io::Result<u64> {
        Ok(self.0)
    }
}

const PLENTY: Space = Space(u64::MAX);

#[test]
fn finalization_only_owes_a_copy_when_capture_metadata_authorizes_it() {
    for policy in [None, Some(false), Some(true)] {
        let root = Root::new();
        let take = start_fixture(&root.0);
        if let Some(copy) = policy {
            let decision = if copy {
                crate::CopyDestination::decide(root.0.join("exports"), "{title}".into())
                    .unwrap()
                    .record()
            } else {
                "folder-copy=off\n".into()
            };
            use std::io::Write as _;
            fs::OpenOptions::new()
                .append(true)
                .open(take.directory.join("meta.txt"))
                .unwrap()
                .write_all(decision.as_bytes())
                .unwrap();
        }
        let finish = Finish {
            path: take.directory.join(CLIP_FILE),
            published: Published::Fragmented,
            duration_ms: 10,
            duration_100ns: 100_000,
            bytes: 5,
            journal_pending: false,
            fallback: None,
        };
        fs::write(take.directory.join(CLIP_FILE), b"video").unwrap();
        let id = take.id;
        {
            let _lock = crate::recording::lock_journal(&root.0).unwrap();
            append_finished(&root.0, id, &finish, Vec::new()).unwrap();
        }
        take.retire(&root.0).unwrap();
        assert_eq!(
            crate::pending_completions(&root.0)
                .unwrap()
                .iter()
                .any(|pending| pending.id == id && pending.export),
            policy == Some(true)
        );
    }
}

fn done() -> CloseReport {
    CloseReport {
        status: RecFileStatus::default(),
        finished: true,
    }
}

/// Starts a recording and writes four real key frames through the file worker.
fn recorded(root: &Path) -> StartedRecording {
    let (started, worker) = recording_worker(root, Arc::new(PLENTY));
    assert!(worker.close(Duration::from_secs(10)).finished);
    started
}

fn recording_worker(root: &Path, space: Arc<dyn FreeSpace>) -> (StartedRecording, RecFileWorker) {
    let started = start_fixture(root);
    let limits = QueueLimits {
        max_bytes: usize::MAX,
        max_age: Duration::from_secs(3600),
    };
    let (mut w, _rx) = RecFileWorker::start(&started, limits, space).unwrap();
    let key = [HEADER, IDR].concat();
    let format = VideoFormat {
        codec: Codec::H264,
        colour: Default::default(),
    };
    let mut writer = FragmentWriter::new_at(format, None, Cutting::Caller, 0).unwrap();
    for i in 0..4 {
        let sample = VideoSample {
            data: &key,
            time: i * SECOND,
            decode_time: None,
            key: true,
            cut_here: i > 0,
        };
        let bytes = writer.push_video(sample).unwrap();
        w.submit(FragmentBatch::take(&mut writer, bytes), i * SECOND)
            .unwrap();
    }
    let bytes = writer.finish(Some(4 * SECOND));
    w.submit(FragmentBatch::take(&mut writer, bytes), 4 * SECOND)
        .unwrap();
    (started, w)
}

fn own_test_part(started: &StartedRecording) {
    let file = File::open(started.part_path()).unwrap();
    started.register(crate::PART_FILE, OwnedFile::of(&file).unwrap());
}

fn start_fixture(root: &Path) -> StartedRecording {
    start_recording(
        root,
        &RecordingStart {
            time_ms: 10,
            fields: Fields {
                year: 2026,
                month: 12,
                day: 7,
                app: "Edge".into(),
                title: "A page".into(),
                ..Fields::default()
            },
            region: Rect::new(0, 0, 1280, 720),
            source: "wgc",
            extra_meta: "codec=h264\n",
        },
    )
    .unwrap()
}

#[test]
fn discard_empty_removes_the_reservation_and_tombstones_it() {
    let mut writer = FragmentWriter::new_at(
        VideoFormat {
            codec: Codec::H264,
            colour: Default::default(),
        },
        None,
        Cutting::Caller,
        0,
    )
    .unwrap();
    let key = [HEADER, IDR].concat();
    let init = writer
        .push_video(VideoSample {
            data: &key,
            time: 0,
            decode_time: None,
            key: true,
            cut_here: true,
        })
        .unwrap();
    for bytes in [None, Some(&[][..]), Some(init.as_slice())] {
        let root = Root::new();
        let started = start_fixture(&root.0);
        let id = started.id;
        let directory = started.directory.clone();
        let marker = started.marker.clone();
        if let Some(bytes) = bytes {
            fs::write(started.part_path(), bytes).unwrap();
            own_test_part(&started);
        }
        crate::discard_empty_recording(&root.0, &started).unwrap();
        assert!(!directory.exists());
        assert!(!marker.exists());
        let log = fs::read_to_string(root.0.join("journal.txt")).unwrap();
        assert!(log.lines().any(|line| matches!(journal::decode_line(line),
            Ok(Record::Deleted { id: deleted, .. }) if deleted == id)));
    }
}

#[test]
fn discard_empty_preserves_video_or_a_damaged_part() {
    for damaged in [false, true] {
        let root = Root::new();
        let started = if damaged {
            let started = start_fixture(&root.0);
            fs::write(started.part_path(), b"incomplete").unwrap();
            started
        } else {
            recorded(&root.0)
        };
        let part = started.part_path();
        let marker = started.marker.clone();
        assert!(crate::discard_empty_recording(&root.0, &started).is_err());
        assert!(part.is_file());
        assert!(marker.is_file());
        let log = fs::read_to_string(root.0.join("journal.txt")).unwrap();
        assert!(
            !log.lines()
                .any(|line| matches!(journal::decode_line(line), Ok(Record::Deleted { .. })))
        );
    }
}

#[test]
fn missing_file_identity_keeps_the_recording_publishable_and_refuses_discard() {
    let root = Root::new();
    let started = start_fixture(&root.0);
    let bytes =
        include_bytes!("../../mdcap-mux/tests/fixtures/no-pause-phase-521-56930bc.fragmented.mp4");
    fs::write(started.part_path(), bytes).unwrap();
    started.register_media(crate::PART_FILE, None);
    assert!(crate::request_recording_discard(&root.0, &started).is_err());
    assert!(!started.discard_requested(&root.0).unwrap());
    let saved = finish_active_recording(
        &root.0,
        &started,
        &done(),
        &PLENTY,
        RecordingDrops::default(),
    )
    .unwrap();
    assert_eq!(saved.published, Published::Fragmented);
    assert_eq!(fs::read(&saved.path).unwrap(), bytes);
    assert!(crate::discard_recording(&root.0, &started).is_err());
    started.retire_published(&root.0).unwrap();
}

#[test]
fn the_public_finish_preserves_an_empty_part_created_outside_the_worker() {
    let root = Root::new();
    let started = start_fixture(&root.0);
    let part = started.part_path();
    let marker = started.marker.clone();
    File::create(&part).unwrap();
    assert!(finish_recording(&root.0, started, &done(), &PLENTY).is_err());
    assert!(part.exists() && marker.exists());
}

#[test]
fn publication_retains_the_lease_for_a_confirmed_discard() {
    let root = Root::new();
    let started = recorded(&root.0);
    let id = started.id;
    let finish = finish_active_recording(
        &root.0,
        &started,
        &done(),
        &PLENTY,
        RecordingDrops::default(),
    )
    .unwrap();
    assert!(finish.path.is_file());
    assert!(started.marker.is_file());
    assert!(crate::claim_recording(&root.0, id).unwrap().is_none());

    crate::request_recording_discard(&root.0, &started).unwrap();
    assert!(!crate::resume_recording_discard(&root.0, id, None).unwrap());
    assert!(finish.path.is_file());
    crate::discard_recording(&root.0, &started).unwrap();
    assert!(!finish.path.exists());
    assert!(!crate::resume_recording_discard(&root.0, id, None).unwrap());
}

#[test]
fn write_failure_publishes_only_acknowledged_fragments() {
    let root = Root::new();
    let started = recorded(&root.0);
    let index = read_fragmented_index(&mut File::open(started.part_path()).unwrap()).unwrap();
    let track = index.movie.video().unwrap();
    assert_eq!(track.samples.len(), 4);
    // Model a sync failure after the later fragments reached the file. Even structurally
    // valid bytes beyond the durable acknowledgement cannot be part of the saved take.
    let first = &track.samples[0];
    let close = CloseReport {
        finished: true,
        status: RecFileStatus {
            durable_bytes: first.offset + u64::from(first.size),
            durable_end: SECOND,
            failed: Some("disk full".into()),
            ..Default::default()
        },
    };
    let finish = finish_active_recording(
        &root.0,
        &started,
        &close,
        &PLENTY,
        RecordingDrops::default(),
    )
    .unwrap();
    let saved = read_index(&mut File::open(finish.path).unwrap()).unwrap();
    assert_eq!(
        saved.video().unwrap().samples.len(),
        1,
        "unacknowledged fragments were published"
    );
    assert_eq!(saved.video().unwrap().end_100ns(), SECOND);
    started.retire_published(&root.0).unwrap();
}

/// Every sample's bytes of a file, read through its index.
fn payloads(path: &Path, fragmented: bool) -> Vec<Vec<Vec<u8>>> {
    let mut f = File::open(path).unwrap();
    let movie = if fragmented {
        read_fragmented_index(&mut f).unwrap().movie
    } else {
        read_index(&mut f).unwrap()
    };
    movie
        .tracks
        .iter()
        .map(|t| {
            t.samples
                .iter()
                .map(|s| read_sample(&mut f, s).unwrap())
                .collect()
        })
        .collect()
}

fn finished_lines(root: &Path) -> usize {
    let text = fs::read_to_string(root.join("journal.txt")).unwrap();
    text.lines()
        .filter(|l| matches!(journal::decode_line(l), Ok(Record::Finished { .. })))
        .count()
}

fn temps(dir: &Path) -> usize {
    fs::read_dir(dir)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")
        })
        .count()
}

#[test]
fn finish_publishes_a_verified_progressive_clip_and_retires_part_and_marker() {
    let root = Root::new();
    let started = recorded(&root.0);
    let (id, dir, part) = (started.id, started.directory.clone(), started.part_path());
    let before = payloads(&part, true);
    assert_eq!(before[0].len(), 4);
    let f = finish_recording_with_drops(
        &root.0,
        started,
        &done(),
        &PLENTY,
        RecordingDrops {
            disk: 9,
            capture: 2,
            ..RecordingDrops::default()
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(f.published, Published::Progressive);
    assert_eq!(f.fallback, None);
    assert_eq!(f.path, dir.join(CLIP_FILE));
    assert_eq!(f.duration_ms, 4000);
    assert_eq!(f.bytes, fs::metadata(&f.path).unwrap().len());
    assert!(!part.exists());
    assert_eq!(temps(&dir), 0);
    assert_eq!(payloads(&f.path, false), before);
    // One discoverable, finished capture and nothing unfinished.
    let state = journal::replay(&fs::read_to_string(root.0.join("journal.txt")).unwrap());
    let c = state.get(id).unwrap();
    assert_eq!(c.finished, Some(journal::Finished::new(4000, f.bytes)));
    assert!(c.extras.finished.iter().any(|extra| extra == "drop_disk=9"));
    assert!(
        c.extras
            .finished
            .iter()
            .any(|extra| extra == "drop_capture=2")
    );
    assert_eq!(finished_lines(&root.0), 1);
    assert!(crate::unfinished_recordings(&root.0).unwrap().is_empty());
}

#[test]
fn finish_retires_a_zero_byte_part_without_publishing_a_clip() {
    let root = Root::new();
    let started = start_fixture(&root.0);
    let id = started.id;
    let directory = started.directory.clone();
    let marker = started.marker.clone();
    fs::write(started.part_path(), b"").unwrap();
    own_test_part(&started);

    assert!(
        finish_recording(&root.0, started, &done(), &PLENTY)
            .unwrap()
            .is_none()
    );
    assert!(!directory.exists() && !marker.exists());
    let text = fs::read_to_string(root.0.join("journal.txt")).unwrap();
    assert!(text.lines().any(|line| matches!(journal::decode_line(line), Ok(Record::Deleted { id: found, .. }) if found == id)));
    assert_eq!(finished_lines(&root.0), 0);
}

#[test]
fn finish_verifies_interleaved_video_and_audio() {
    let root = Root::new();
    let started = start_fixture(&root.0);
    let part = started.part_path();
    fs::write(
        &part,
        include_bytes!("../../mdcap-mux/tests/fixtures/no-pause-phase-521-56930bc.fragmented.mp4"),
    )
    .unwrap();
    let before = payloads(&part, true);
    assert_eq!(before.len(), 2);
    assert!(before.iter().all(|samples| !samples.is_empty()));
    let f = finish_recording(&root.0, started, &done(), &PLENTY)
        .unwrap()
        .unwrap();
    assert_eq!(f.published, Published::Progressive);
    assert_eq!(payloads(&f.path, false), before);
}

#[test]
fn low_space_publishes_the_fragmented_part_by_rename() {
    let root = Root::new();
    let started = recorded(&root.0);
    let (dir, part) = (started.directory.clone(), started.part_path());
    let raw = fs::read(&part).unwrap();
    let before = payloads(&part, true);
    let f = finish_recording(&root.0, started, &done(), &Space(SCRATCH_MARGIN))
        .unwrap()
        .unwrap();
    assert_eq!(f.published, Published::Fragmented);
    assert!(f.fallback.unwrap().contains("needed for the rewrite"));
    assert!(!part.exists());
    assert_eq!(fs::read(&f.path).unwrap(), raw);
    assert_eq!(payloads(&f.path, true), before);
    assert_eq!(temps(&dir), 0);
    assert_eq!(finished_lines(&root.0), 1);
    assert!(crate::unfinished_recordings(&root.0).unwrap().is_empty());
}

#[test]
fn a_damaged_middle_moof_preserves_the_entire_part_as_the_clip() {
    let root = Root::new();
    let started = recorded(&root.0);
    let part = started.part_path();
    let mut raw = fs::read(&part).unwrap();
    let mut at = 0;
    let mut moofs = 0;
    while at < raw.len() {
        let size = u32::from_be_bytes(raw[at..at + 4].try_into().unwrap()) as usize;
        if &raw[at + 4..at + 8] == b"moof" {
            moofs += 1;
            if moofs == 2 {
                // Damage the second moof's size, leaving the later boxes intact.
                raw[at..at + 4].copy_from_slice(&u32::MAX.to_be_bytes());
                break;
            }
        }
        at += size;
    }
    assert_eq!(moofs, 2);
    fs::write(&part, &raw).unwrap();
    let scan = read_fragmented_index(&mut File::open(&part).unwrap()).unwrap();
    assert_eq!(scan.fragments, 1);
    assert!(scan.whole_end < scan.file_len);

    let f = finish_recording(&root.0, started, &done(), &PLENTY)
        .unwrap()
        .unwrap();
    assert_eq!(f.published, Published::Fragmented);
    assert!(f.fallback.unwrap().contains(scan.problem.unwrap()));
    assert_eq!(fs::read(&f.path).unwrap(), raw);
    assert_eq!(f.bytes, raw.len() as u64);
}

#[test]
fn a_corrupted_middle_sample_rejects_the_rewrite() {
    let root = Root::new();
    let started = recorded(&root.0);
    let raw = fs::read(started.part_path()).unwrap();
    let dir = started.directory.clone();
    let f = finish_after_editing_temp(&root.0, started, |file| {
        let movie = read_index(file)?;
        let offset = movie.tracks[0].samples[1].offset;
        file.seek(SeekFrom::Start(offset))?;
        let mut byte = [0];
        file.read_exact(&mut byte)?;
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(&[byte[0] ^ 1])
    });
    assert_eq!(f.published, Published::Fragmented);
    assert!(f.fallback.unwrap().contains("sample bytes"));
    assert_eq!(fs::read(&f.path).unwrap(), raw);
    assert_eq!(temps(&dir), 0);
}

#[test]
fn swapped_interior_offsets_are_rejected_even_with_identical_sample_bytes() {
    let root = Root::new();
    let started = recorded(&root.0);
    let raw = fs::read(started.part_path()).unwrap();
    let f = finish_after_editing_temp(&root.0, started, |file| {
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let stco = bytes.windows(4).position(|tag| tag == b"stco").unwrap();
        assert_eq!(
            u32::from_be_bytes(bytes[stco + 8..stco + 12].try_into().unwrap()),
            4
        );
        // The four source samples are identical. Swapping the middle chunk offsets leaves
        // every payload and timestamp unchanged but points each sample at the wrong range.
        bytes[stco + 16..stco + 24].rotate_left(4);
        file.seek(SeekFrom::Start((stco + 16) as u64))?;
        file.write_all(&bytes[stco + 16..stco + 24])
    });
    assert_eq!(f.published, Published::Fragmented);
    assert!(f.fallback.unwrap().contains("sample offset"));
    assert_eq!(fs::read(&f.path).unwrap(), raw);
}

fn finish_after_editing_temp(
    root: &Path,
    started: StartedRecording,
    edit: impl Fn(&mut File) -> io::Result<()>,
) -> Finish {
    let dir = started.directory.clone();
    finish_with(root, started, &done(), &PLENTY, |step| {
        if step == Step::Written {
            let mut file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(rewrite_temp(&dir))?;
            edit(&mut file)?;
        }
        Ok(())
    })
    .unwrap()
    .unwrap()
}

fn rewrite_temp(dir: &Path) -> PathBuf {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "tmp"))
        .unwrap()
}

#[test]
fn duration_follows_the_furthest_presentation_end() {
    let root = Root::new();
    let started = recorded(&root.0);
    let mut movie = read_fragmented_index(&mut File::open(started.part_path()).unwrap())
        .unwrap()
        .movie;
    let video = &mut movie.tracks[0];
    video.samples[2].cto = 2 * video.timescale as i32;
    assert_eq!(presentation_end(&movie), 50_000_000);
}

#[test]
fn creating_a_rewrite_temp_skips_a_name_owned_by_another_writer() {
    let root = Root::new();
    fs::create_dir(&root.0).unwrap();
    let existing = root.0.join(format!(".mdcap-{}-0.tmp", std::process::id()));
    fs::write(&existing, b"someone else's temp").unwrap();
    let counter = AtomicU64::new(0);
    let (path, _) = crate::create_sibling_temp(&root.0, false, &counter).unwrap();
    assert_ne!(path, existing);
    assert_eq!(fs::read(&existing).unwrap(), b"someone else's temp");
}

struct BlockedSpace {
    entered: mpsc::Sender<()>,
    permit: Mutex<mpsc::Receiver<()>>,
}

impl FreeSpace for BlockedSpace {
    fn free_bytes(&self, _: &Path) -> io::Result<u64> {
        self.entered.send(()).unwrap();
        let _ = self.permit.lock().unwrap().recv();
        Ok(u64::MAX)
    }
}

#[test]
fn an_undrained_worker_keeps_the_lease_until_it_exits() {
    let root = Root::new();
    let (entered, blocked) = mpsc::channel();
    let (permit, wait) = mpsc::channel();
    let (started, worker) = recording_worker(
        &root.0,
        Arc::new(BlockedSpace {
            entered,
            permit: Mutex::new(wait),
        }),
    );
    blocked.recv_timeout(Duration::from_secs(10)).unwrap();
    let id = started.id;
    let (dir, part) = (started.directory.clone(), started.part_path());
    let raw = fs::read(&part).unwrap();
    let close = worker.close(Duration::ZERO);
    assert!(!close.finished);
    assert!(finish_recording(&root.0, started, &close, &PLENTY).is_err());
    assert_eq!(fs::read(&part).unwrap(), raw);
    assert!(!dir.join(CLIP_FILE).exists());
    assert_eq!(finished_lines(&root.0), 0);
    let left = crate::unfinished_recordings(&root.0).unwrap();
    assert_eq!(left.len(), 1);
    assert!(left[0].leased);
    assert!(crate::claim_recording(&root.0, id).unwrap().is_none());
    drop(permit);
    let deadline = Instant::now() + Duration::from_secs(10);
    while crate::claim_recording(&root.0, id).unwrap().is_none() {
        assert!(
            Instant::now() < deadline,
            "the writer kept the lease after exit"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_finished_report_cannot_override_an_outstanding_worker_lease() {
    let root = Root::new();
    let started = recorded(&root.0);
    let worker_lease = started.worker_lease();
    let id = started.id;
    let (dir, part) = (started.directory.clone(), started.part_path());
    let raw = fs::read(&part).unwrap();

    assert!(
        finish_with(&root.0, started, &done(), &PLENTY, |step| {
            panic!("finish reached {step:?} while the worker still held its lease")
        })
        .is_err()
    );
    assert_eq!(fs::read(&part).unwrap(), raw);
    assert!(!dir.join(CLIP_FILE).exists());
    assert_eq!(temps(&dir), 0);
    assert_eq!(finished_lines(&root.0), 0);
    assert!(crate::claim_recording(&root.0, id).unwrap().is_none());
    drop(worker_lease);
    assert!(crate::claim_recording(&root.0, id).unwrap().is_some());
}

#[test]
fn finish_waits_for_the_recording_journal_lock() {
    let root = Root::new();
    let started = recorded(&root.0);
    let saved = finish_against_held_journal(&root.0, started, false);
    assert!(!saved.journal_pending);
    assert_eq!(finished_lines(&root.0), 1);
}

#[test]
fn finish_leaves_a_published_clip_for_recovery_on_lock_timeout() {
    let root = Root::new();
    let started = recorded(&root.0);
    let marker = started.marker.clone();
    let clip = started.directory.join(CLIP_FILE);
    let saved = finish_against_held_journal(&root.0, started, true);
    assert!(saved.journal_pending);
    assert!(saved.duration_100ns > 0);
    assert!(clip.is_file());
    assert!(marker.is_file());
    assert_eq!(finished_lines(&root.0), 0);
}

fn finish_against_held_journal(root: &Path, started: StartedRecording, expire: bool) -> Finish {
    use crate::recording::{lock_journal, test_deadline_clock};
    const WATCHDOG: Duration = Duration::from_secs(60);
    let journal = lock_journal(root).unwrap();
    let clip = started.directory.join(CLIP_FILE);
    std::thread::scope(|scope| {
        let (contended, attempt) = mpsc::channel();
        let (unlocked, resume) = mpsc::channel();
        let (send, result) = mpsc::channel();
        scope.spawn(move || {
            let finish = test_deadline_clock::with_lock_retry(
                move |deadline| {
                    contended.send(()).unwrap();
                    if expire {
                        test_deadline_clock::advance_to(deadline);
                    } else {
                        resume.recv_timeout(WATCHDOG).unwrap();
                    }
                },
                |_| finish_with(root, started, &done(), &PLENTY, |_| Ok(())),
            );
            let _ = send.send(finish);
        });
        let mut journal = Some(journal);
        let attempted = attempt.recv_timeout(WATCHDOG);
        let published_before_attempt = clip.is_file();
        if !expire {
            drop(journal.take());
            let _ = unlocked.send(());
        }
        let finished = result.recv_timeout(WATCHDOG);
        drop(journal);
        let saved = finished.expect("finish did not return").unwrap().unwrap();
        attempted.expect("finish did not try the held journal lock");
        assert!(published_before_attempt);
        saved
    })
}

#[test]
fn a_failed_rewrite_publication_can_still_publish_the_part() {
    let root = Root::new();
    let started = recorded(&root.0);
    let dir = started.directory.clone();
    let raw = fs::read(started.part_path()).unwrap();
    let f = finish_with(&root.0, started, &done(), &PLENTY, |step| {
        if step == Step::Verified {
            fs::remove_file(rewrite_temp(&dir))?;
        }
        Ok(())
    })
    .unwrap()
    .unwrap();
    assert_eq!(f.published, Published::Fragmented);
    assert!(
        f.fallback
            .unwrap()
            .contains("could not publish the rewrite")
    );
    assert_eq!(fs::read(f.path).unwrap(), raw);
    assert_eq!(temps(&dir), 0);
    assert_eq!(finished_lines(&root.0), 1);
}

#[test]
fn an_existing_clip_is_never_overwritten_and_the_part_stays() {
    let root = Root::new();
    let started = recorded(&root.0);
    let (dir, part) = (started.directory.clone(), started.part_path());
    fs::write(dir.join(CLIP_FILE), b"someone else's").unwrap();
    let error = finish_recording(&root.0, started, &done(), &PLENTY).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert!(part.exists());
    assert_eq!(fs::read(dir.join(CLIP_FILE)).unwrap(), b"someone else's");
    assert_eq!(temps(&dir), 0);
    assert_eq!(finished_lines(&root.0), 0);
}

/// Injects an error after each completed step and checks that the part or published clip
/// holds every sample.
#[test]
fn interrupt_at_each_point_never_loses_the_recording() {
    for stop in [
        Step::Written,
        Step::Verified,
        Step::Published,
        Step::Journaled,
        Step::PartRetired,
    ] {
        let root = Root::new();
        let started = recorded(&root.0);
        let (dir, part) = (started.directory.clone(), started.part_path());
        let before = payloads(&part, true);
        let r = finish_with(&root.0, started, &done(), &PLENTY, |s| {
            if s == stop {
                Err(io::Error::other("killed"))
            } else {
                Ok(())
            }
        });
        assert!(r.is_err(), "{stop:?}");
        let clip = dir.join(CLIP_FILE);
        let part_ok = part.exists() && payloads(&part, true) == before;
        let clip_ok = clip.exists() && payloads(&clip, false) == before;
        assert!(part_ok || clip_ok, "{stop:?}");
        // The part is deleted only after the verified clip is published and journaled.
        assert_eq!(part.exists(), stop != Step::PartRetired, "{stop:?}");
        assert_eq!(clip.exists(), stop >= Step::Published, "{stop:?}");
        assert_eq!(
            finished_lines(&root.0),
            usize::from(stop >= Step::Journaled)
        );
        // The marker stays for recovery until the very end.
        assert_eq!(crate::unfinished_recordings(&root.0).unwrap().len(), 1);
    }
}

#[test]
fn confirmed_discard_preserves_a_foreign_clip_with_the_reserved_name() {
    let root = Root::new();
    let started = recorded(&root.0);
    let foreign = started.directory.join(CLIP_FILE);
    fs::write(&foreign, b"foreign clip").unwrap();
    assert!(
        finish_active_recording(
            &root.0,
            &started,
            &done(),
            &PLENTY,
            RecordingDrops::default()
        )
        .is_err()
    );
    crate::discard_recording(&root.0, &started).unwrap();
    assert!(!started.part_path().exists());
    assert_eq!(fs::read(foreign).unwrap(), b"foreign clip");
}

#[test]
fn failed_write_never_truncates_a_replaced_part() {
    let root = Root::new();
    let started = recorded(&root.0);
    let part = started.part_path();
    fs::rename(&part, started.directory.join("saved-original")).unwrap();
    let foreign = b"foreign contents must remain whole";
    fs::write(&part, foreign).unwrap();
    let mut close = done();
    close.status.failed = Some("failed write".into());
    close.status.durable_end = 1;
    close.status.durable_bytes = 16;
    let error = finish_active_recording(
        &root.0,
        &started,
        &close,
        &PLENTY,
        RecordingDrops::default(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("replaced"));
    assert_eq!(fs::read(part).unwrap(), foreign);
}

#[test]
fn interrupted_fragmented_publish_leaves_media_for_recovery() {
    for stop in [Step::Published, Step::Journaled, Step::PartRetired] {
        let root = Root::new();
        let started = recorded(&root.0);
        let part = started.part_path();
        let dir = started.directory.clone();
        let id = started.id;
        let before = fs::read(&part).unwrap();
        let result = finish_with(&root.0, started, &done(), &Space(SCRATCH_MARGIN), |step| {
            if step == stop {
                Err(io::Error::other("interrupted"))
            } else {
                Ok(())
            }
        });
        assert!(result.is_err());
        assert_eq!(
            part.exists(),
            cfg!(not(windows)) && stop != Step::PartRetired,
            "{stop:?}"
        );
        assert_eq!(fs::read(dir.join(CLIP_FILE)).unwrap(), before);
        assert_eq!(
            finished_lines(&root.0),
            usize::from(stop >= Step::Journaled)
        );
        assert!(crate::claim_recording(&root.0, id).unwrap().is_some());
    }
}

/// The streaming finish of a part whose fragments lie past 4 GiB. A sparse `free` box before
/// the moov pushes every fragment above the 32-bit range without using the space.
#[cfg(windows)]
#[test]
fn a_part_with_fragments_past_4_gib_finishes() {
    let root = Root::new();
    let started = recorded(&root.0);
    let part = started.part_path();
    let small = fs::read(&part).unwrap();
    let before = payloads(&part, true);
    // ftyp, then moov: the header ends after the second top-level box.
    let size = |at: usize| u32::from_be_bytes(small[at..at + 4].try_into().unwrap()) as usize;
    let head = size(0);
    assert_eq!(&small[head + 4..head + 8], b"moov");
    let gap: u64 = (4 << 30) + 12345;
    fs::remove_file(&part).unwrap();
    let mut f = File::create_new(&part).unwrap();
    let ok = std::process::Command::new("fsutil")
        .args(["sparse", "setflag"])
        .arg(&part)
        .output()
        .unwrap()
        .status
        .success();
    assert!(ok, "fsutil sparse setflag failed");
    f.write_all(&small[..head]).unwrap();
    f.write_all(&1u32.to_be_bytes()).unwrap();
    f.write_all(b"free").unwrap();
    f.write_all(&gap.to_be_bytes()).unwrap();
    f.seek(SeekFrom::Start(head as u64 + gap)).unwrap();
    f.write_all(&small[head..]).unwrap();
    f.sync_all().unwrap();
    drop(f);
    own_test_part(&started);
    let movie = read_fragmented_index(&mut File::open(&part).unwrap())
        .unwrap()
        .movie;
    assert!(
        movie.tracks[0]
            .samples
            .iter()
            .all(|s| s.offset > u32::MAX as u64)
    );
    assert_eq!(payloads(&part, true), before);

    let dir = started.directory.clone();
    let f = finish_recording(&root.0, started, &done(), &PLENTY)
        .unwrap()
        .unwrap();
    assert_eq!(f.published, Published::Progressive);
    assert!(!part.exists());
    assert_eq!(payloads(&f.path, false), before);
    assert!(f.bytes < small.len() as u64 + 4096);
    assert_eq!(temps(&dir), 0);
}
