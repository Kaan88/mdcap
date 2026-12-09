use super::*;
use crate::{CloseReport, RecordingStart, SCRATCH_MARGIN, StartedRecording, start_recording};
use mdcap_model::{
    geom::Rect,
    journal::{self, Record},
    names::Fields,
};
use mdcap_mux::{movie::Movie, reader::read_sample};
use std::{
    io::{Seek, SeekFrom, Write},
    path::PathBuf,
    process::Command,
    sync::{
        Mutex,
        atomic::{AtomicU32, Ordering},
        mpsc,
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
const LOW: Space = Space(SCRATCH_MARGIN);

struct Root(PathBuf);

impl Root {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "mdcap-recovery-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn pass(&self, space: &dyn FreeSpace) -> RecordingRecovery {
        let report = recover_recordings(&self.0, space, Instant::now() + TIMEOUT).unwrap();
        assert!(!report.timed_out);
        report
    }

    fn finished(&self) -> Vec<(CaptureId, journal::Finished)> {
        fs::read_to_string(self.0.join("journal.txt"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| match journal::decode_line(line) {
                Ok(Record::Finished {
                    id,
                    duration_ms,
                    bytes,
                    ..
                }) => Some((id, journal::Finished::new(duration_ms, bytes))),
                _ => None,
            })
            .collect()
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn start() -> RecordingStart<'static> {
    RecordingStart {
        time_ms: 10,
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
    fn new(root: &Root, data: Option<&[u8]>) -> (Self, StartedRecording) {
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

    fn abandoned(root: &Root, data: Option<&[u8]>) -> Self {
        let (take, lease) = Self::new(root, data);
        lease.release();
        take
    }

    /// Leave R3a's on-disk state at a publication boundary.
    fn interrupted_finish(root: &Root, at: finish::Step, space: &dyn FreeSpace) -> Self {
        let (take, lease) = Self::new(root, Some(FIXTURE));
        let result = finish::finish_with(
            &root.0,
            lease,
            &CloseReport {
                status: Default::default(),
                finished: true,
            },
            space,
            |step| {
                if step == at {
                    Err(io::Error::other("interrupted finish"))
                } else {
                    Ok(())
                }
            },
        );
        assert_eq!(result.unwrap_err().to_string(), "interrupted finish");
        take
    }

    fn assert_clean(&self) {
        assert!(self.clip.is_file());
        assert!(!self.part.exists());
        assert!(!self.marker.exists());
        assert_eq!(fs::read_dir(&self.directory).unwrap().count(), 2);
    }

    fn assert_offered(&self, root: &Root, report: RecordingRecovery, form: Published) {
        assert_eq!(report.recovered.len(), 1);
        let found = &report.recovered[0];
        assert_eq!(found.id, self.id);
        assert_eq!(found.finish.published, form);
        assert_eq!(found.finish.path, self.clip);
        assert_eq!(found.finish.bytes, fs::metadata(&self.clip).unwrap().len());
        assert_eq!(
            root.finished(),
            [(
                self.id,
                journal::Finished::new(found.finish.duration_ms, found.finish.bytes)
            )]
        );
        self.assert_clean();
        assert!(root.pass(&PLENTY).recovered.is_empty());
        assert_eq!(root.finished().len(), 1);
    }
}

fn init_end(bytes: &[u8]) -> usize {
    // This real A/V fixture starts with ftyp, then moov.
    let size = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    let moov = size(0);
    assert_eq!(&bytes[moov + 4..moov + 8], b"moov");
    moov + size(moov)
}

fn samples(mut file: impl io::Read + Seek, movie: &Movie) -> Vec<Vec<Vec<u8>>> {
    movie
        .tracks
        .iter()
        .map(|track| {
            track
                .samples
                .iter()
                .map(|sample| read_sample(&mut file, sample).unwrap())
                .collect()
        })
        .collect()
}

fn fixture_samples(bytes: &[u8]) -> Vec<Vec<Vec<u8>>> {
    let movie = read_fragmented_index(&mut io::Cursor::new(bytes))
        .unwrap()
        .movie;
    samples(io::Cursor::new(bytes), &movie)
}

fn clip_samples(path: &Path, form: Published) -> Vec<Vec<Vec<u8>>> {
    let mut file = File::open(path).unwrap();
    let movie = match form {
        Published::Progressive => read_index(&mut file).unwrap(),
        Published::Fragmented => read_fragmented_index(&mut file).unwrap().movie,
    };
    samples(file, &movie)
}

#[test]
fn finished_clip_retires_the_part_and_marker_without_another_finished_record() {
    let root = Root::new();
    let take = Take::interrupted_finish(&root, finish::Step::Journaled, &PLENTY);
    let recorded = root.finished();
    let clip = fs::read(&take.clip).unwrap();
    assert!(take.part.exists() && take.marker.exists());

    assert!(root.pass(&PLENTY).recovered.is_empty());
    take.assert_clean();
    assert_eq!(fs::read(&take.clip).unwrap(), clip);
    assert!(root.pass(&PLENTY).recovered.is_empty());
    assert_eq!(root.finished(), recorded);
}

#[test]
fn a_journaled_clip_is_offered_even_when_cleanup_needs_a_retry() {
    let root = Root::new();
    let take = Take::abandoned(&root, Some(FIXTURE));
    let report = recover_with(&root.0, &PLENTY, Instant::now() + TIMEOUT, |step| {
        if step == Step::Finish(finish::Step::PartRetired) {
            Err(io::Error::other("marker retirement failed"))
        } else {
            Ok(())
        }
    })
    .unwrap();
    assert_eq!(report.recovered.len(), 1);
    assert_eq!(report.recovered[0].id, take.id);
    assert!(take.clip.exists() && take.marker.exists() && !take.part.exists());

    assert!(root.pass(&PLENTY).recovered.is_empty());
    take.assert_clean();
    assert_eq!(root.finished().len(), 1);
}

#[test]
fn published_clip_with_part_gets_verified_and_journaled() {
    let root = Root::new();
    let take = Take::interrupted_finish(&root, finish::Step::Published, &PLENTY);
    let clip = fs::read(&take.clip).unwrap();
    assert!(take.part.exists() && root.finished().is_empty());

    take.assert_offered(&root, root.pass(&PLENTY), Published::Progressive);
    assert_eq!(fs::read(&take.clip).unwrap(), clip);
    assert_eq!(
        clip_samples(&take.clip, Published::Progressive),
        fixture_samples(FIXTURE)
    );
}

#[test]
fn a_clip_with_different_sample_bytes_preserves_both_files_and_the_marker() {
    let root = Root::new();
    let take = Take::interrupted_finish(&root, finish::Step::Published, &PLENTY);
    let mut clip = fs::read(&take.clip).unwrap();
    let movie = read_index(&mut io::Cursor::new(&clip)).unwrap();
    let offset = movie.tracks[0].samples[0].offset as usize;
    clip[offset] ^= 1;
    fs::write(&take.clip, &clip).unwrap();

    for _ in 0..2 {
        assert!(root.pass(&PLENTY).recovered.is_empty());
        assert!(root.finished().is_empty() && take.marker.exists());
        assert_eq!(fs::read(&take.part).unwrap(), FIXTURE);
        assert_eq!(fs::read(&take.clip).unwrap(), clip);
    }
}

#[test]
fn clip_without_part_is_validated_and_journaled_in_either_form() {
    for (form, space) in [
        (Published::Progressive, PLENTY),
        (Published::Fragmented, LOW),
    ] {
        let root = Root::new();
        let take = Take::interrupted_finish(&root, finish::Step::Published, &space);
        crate::remove(&take.part).unwrap();
        assert!(root.finished().is_empty());

        take.assert_offered(&root, root.pass(&PLENTY), form);
        assert_eq!(clip_samples(&take.clip, form), fixture_samples(FIXTURE));
    }
}

#[test]
fn an_invalid_clip_without_a_part_is_kept_for_inspection() {
    let root = Root::new();
    let take = Take::abandoned(&root, None);
    let header = &FIXTURE[..init_end(FIXTURE)];
    fs::write(&take.clip, header).unwrap();
    let stale = take.directory.join(".mdcap-1-0.tmp");
    fs::write(&stale, b"abandoned temp").unwrap();

    for _ in 0..2 {
        assert!(root.pass(&PLENTY).recovered.is_empty());
        assert!(!stale.exists());
        assert!(take.marker.exists() && root.finished().is_empty());
        assert_eq!(fs::read(&take.clip).unwrap(), header);
    }
}

#[test]
fn started_but_unjournaled_metadata_is_reaped() {
    let root = Root::new();
    let result = crate::recording::start_with(&root.0, &start(), |step| {
        if step == crate::recording::Step::Flushed {
            Err(io::Error::other("interrupted start"))
        } else {
            Ok(())
        }
    });
    assert!(result.is_err());
    let entries = crate::unfinished_recordings(&root.0).unwrap();
    let entry = &entries[0];
    let directory = entry.directory.as_ref().unwrap();
    assert!(!entry.journaled && !entry.leased);
    assert!(directory.join("meta.txt").exists());

    for _ in 0..2 {
        assert!(root.pass(&PLENTY).recovered.is_empty());
        assert!(!directory.exists() && !entry.marker.exists());
        assert!(root.finished().is_empty());
    }
}

#[test]
fn created_without_part_converges_without_offering_a_clip() {
    let root = Root::new();
    let take = Take::abandoned(&root, None);
    let journal = fs::read(root.0.join("journal.txt")).unwrap();
    for _ in 0..2 {
        assert!(root.pass(&PLENTY).recovered.is_empty());
        assert!(take.directory.join("meta.txt").exists());
        assert!(!take.marker.exists() && !take.clip.exists());
        assert_eq!(fs::read(root.0.join("journal.txt")).unwrap(), journal);
    }
}

#[test]
fn missing_init_offers_no_clip_and_preserves_the_part() {
    let root = Root::new();
    let data = &FIXTURE[init_end(FIXTURE)..];
    let take = Take::abandoned(&root, Some(data));
    let stale = take.directory.join(".mdcap-1-0.tmp");
    fs::write(&stale, b"abandoned temp").unwrap();
    for _ in 0..2 {
        assert!(root.pass(&PLENTY).recovered.is_empty());
        assert!(!stale.exists());
        assert_eq!(fs::read(&take.part).unwrap(), data);
        assert!(take.marker.exists() && !take.clip.exists());
        assert!(root.finished().is_empty());
    }
}

#[test]
fn header_only_offers_no_clip_and_preserves_the_part() {
    let root = Root::new();
    let data = &FIXTURE[..init_end(FIXTURE)];
    let take = Take::abandoned(&root, Some(data));
    let stale = take.directory.join(".mdcap-1-0.tmp");
    fs::write(&stale, b"abandoned temp").unwrap();
    for _ in 0..2 {
        assert!(root.pass(&PLENTY).recovered.is_empty());
        assert!(!stale.exists());
        assert_eq!(fs::read(&take.part).unwrap(), data);
        assert!(take.marker.exists() && !take.clip.exists());
        assert!(root.finished().is_empty());
    }
}

#[test]
fn torn_last_fragment_rewrites_only_whole_fragments() {
    let root = Root::new();
    let torn = &FIXTURE[..FIXTURE.len() - 1];
    let indexed = read_fragmented_index(&mut io::Cursor::new(torn)).unwrap();
    assert!(indexed.whole_end < torn.len() as u64 && indexed.fragments > 0);
    let expected = fixture_samples(torn);
    assert_ne!(expected, fixture_samples(FIXTURE));
    let take = Take::abandoned(&root, Some(torn));

    take.assert_offered(&root, root.pass(&PLENTY), Published::Progressive);
    assert_eq!(clip_samples(&take.clip, Published::Progressive), expected);
}

#[test]
fn an_abandoned_rewrite_temp_is_removed_before_rewriting_the_part() {
    let root = Root::new();
    let take = Take::abandoned(&root, Some(FIXTURE));
    fs::write(take.directory.join(".mdcap-1-0.tmp"), b"partial output").unwrap();

    take.assert_offered(&root, root.pass(&PLENTY), Published::Progressive);
    assert_eq!(
        clip_samples(&take.clip, Published::Progressive),
        fixture_samples(FIXTURE)
    );
}

#[test]
fn low_space_publishes_the_fragmented_part_including_a_torn_tail() {
    let root = Root::new();
    let torn = &FIXTURE[..FIXTURE.len() - 1];
    let take = Take::abandoned(&root, Some(torn));
    let report = root.pass(&LOW);
    assert!(
        report.recovered[0]
            .finish
            .fallback
            .as_deref()
            .unwrap()
            .contains("needed for the rewrite")
    );
    take.assert_offered(&root, report, Published::Fragmented);
    assert_eq!(fs::read(&take.clip).unwrap(), torn);
    assert_eq!(
        clip_samples(&take.clip, Published::Fragmented),
        fixture_samples(torn)
    );
}

#[test]
fn recovery_respects_the_live_recorder_and_its_files() {
    let root = Root::new();
    let (take, lease) = Take::new(&root, Some(FIXTURE));
    let temp = take.directory.join(".mdcap-1-0.tmp");
    fs::write(&temp, b"live temp").unwrap();
    assert!(root.pass(&PLENTY).recovered.is_empty());
    assert!(take.marker.exists() && !take.clip.exists() && root.finished().is_empty());
    assert_eq!(fs::read(&temp).unwrap(), b"live temp");
    lease.release();

    take.assert_offered(&root, root.pass(&PLENTY), Published::Progressive);
}

#[test]
fn a_deleted_take_is_never_published_or_rejournaled() {
    let root = Root::new();
    let (take, lease) = Take::new(&root, Some(FIXTURE));
    let temp = take.directory.join(".mdcap-1-0.tmp");
    fs::write(&temp, b"left for discard cleanup").unwrap();
    journal_deletion(&root, take.id);
    lease.release();
    let journal = fs::read(root.0.join("journal.txt")).unwrap();
    for _ in 0..2 {
        assert!(root.pass(&PLENTY).recovered.is_empty());
        assert!(take.marker.exists() && !take.clip.exists());
        assert_eq!(fs::read(&take.part).unwrap(), FIXTURE);
        assert_eq!(fs::read(&temp).unwrap(), b"left for discard cleanup");
        assert_eq!(fs::read(root.0.join("journal.txt")).unwrap(), journal);
    }
}

fn journal_deletion(root: &Root, id: CaptureId) {
    let _lock = crate::recording::lock_journal(&root.0).unwrap();
    let (mut file, tail) = crate::journal_tail(&root.0).unwrap();
    crate::append(&mut file, &tail, [Record::Deleted { id, extra: vec![] }]).unwrap();
}

#[test]
fn a_deletion_after_the_scan_prevents_publication() {
    let root = Root::new();
    let take = Take::abandoned(&root, Some(FIXTURE));
    let report = recover_with(&root.0, &PLENTY, Instant::now() + TIMEOUT, |step| {
        if step == Step::Finish(finish::Step::Verified) {
            journal_deletion(&root, take.id);
        }
        Ok(())
    })
    .unwrap();
    let text = fs::read_to_string(root.0.join("journal.txt")).unwrap();
    assert!(journal::replay(&text).get(take.id).is_none());
    assert!(!report.timed_out && report.recovered.is_empty());
    assert!(take.marker.exists() && !take.clip.exists() && root.finished().is_empty());
    assert_eq!(fs::read(&take.part).unwrap(), FIXTURE);
}

struct BlockedSpace {
    entered: mpsc::Sender<()>,
    proceed: Mutex<mpsc::Receiver<()>>,
}

impl FreeSpace for BlockedSpace {
    fn free_bytes(&self, _: &Path) -> io::Result<u64> {
        self.entered.send(()).unwrap();
        self.proceed.lock().unwrap().recv_timeout(TIMEOUT).unwrap();
        Ok(u64::MAX)
    }
}

#[test]
fn concurrent_recoveries_publish_and_offer_once() {
    let root = Root::new();
    let take = Take::abandoned(&root, Some(FIXTURE));
    let (entered, blocked) = mpsc::channel();
    let (permit, proceed) = mpsc::channel();
    thread::scope(|scope| {
        let root = &root;
        let first = scope.spawn(move || {
            root.pass(&BlockedSpace {
                entered,
                proceed: Mutex::new(proceed),
            })
        });
        blocked.recv_timeout(TIMEOUT).unwrap();
        let second =
            recover_recordings(&root.0, &PLENTY, Instant::now() + Duration::from_secs(2)).unwrap();
        permit.send(()).unwrap();
        assert!(second.recovered.is_empty() && !second.timed_out);
        take.assert_offered(root, first.join().unwrap(), Published::Progressive);
    });
}

#[test]
fn recovery_yields_at_the_deadline_under_journal_contention() {
    let root = Root::new();
    let take = Take::abandoned(&root, Some(FIXTURE));
    let lock = crate::recording::lock_journal(&root.0).unwrap();
    let (out, result) = mpsc::channel();
    thread::scope(|scope| {
        let dir = &root.0;
        scope.spawn(move || {
            let deadline = Instant::now() + Duration::from_millis(50);
            out.send(recover_recordings(dir, &PLENTY, deadline))
                .unwrap();
        });
        let early = result.recv_timeout(Duration::from_secs(2));
        drop(lock);
        let report = early.unwrap().unwrap();
        assert!(report.timed_out && report.recovered.is_empty());
    });
    assert!(take.part.exists() && take.marker.exists() && !take.clip.exists());
    take.assert_offered(&root, root.pass(&PLENTY), Published::Progressive);
}

#[test]
fn recovery_yields_before_publication_when_the_deadline_expires_during_prepare() {
    let root = Root::new();
    let take = Take::abandoned(&root, Some(FIXTURE));
    let deadline = Instant::now() + Duration::from_millis(500);
    let report = recover_with(&root.0, &PLENTY, deadline, |step| {
        if step == Step::Finish(finish::Step::Verified) {
            thread::sleep(deadline.saturating_duration_since(Instant::now()));
        }
        Ok(())
    })
    .unwrap();
    assert!(report.timed_out && report.recovered.is_empty());
    assert!(take.part.exists() && take.marker.exists() && !take.clip.exists());
    take.assert_offered(&root, root.pass(&PLENTY), Published::Progressive);
}

const PROGRESSIVE_STOPS: [Step; 8] = [
    Step::Claimed,
    Step::TempsRemoved,
    Step::Finish(finish::Step::Written),
    Step::Finish(finish::Step::Verified),
    Step::Finish(finish::Step::Published),
    Step::Finish(finish::Step::Journaled),
    Step::Finish(finish::Step::PartRetired),
    Step::MarkerRetired,
];

#[test]
fn recovery_crash_child() {
    let Some(root) = std::env::var_os("MDCAP_RECOVERY_CRASH_ROOT") else {
        return;
    };
    let stop = std::env::var("MDCAP_RECOVERY_CRASH_STEP")
        .unwrap()
        .parse::<usize>()
        .unwrap();
    let space = if std::env::var_os("MDCAP_RECOVERY_CRASH_LOW").is_some() {
        LOW
    } else {
        PLENTY
    };
    recover_with(Path::new(&root), &space, Instant::now() + TIMEOUT, |step| {
        if step == PROGRESSIVE_STOPS[stop] {
            // Exit without unwinding, so open leases and stale temps are left as on a crash.
            std::process::exit(79);
        }
        Ok(())
    })
    .unwrap();
    panic!("recovery did not reach {stop}");
}

#[test]
fn process_exit_at_each_recovery_step_converges_after_restart() {
    for fragmented in [false, true] {
        for (index, step) in PROGRESSIVE_STOPS.into_iter().enumerate() {
            if fragmented
                && matches!(
                    step,
                    Step::Finish(finish::Step::Written | finish::Step::Verified)
                )
            {
                continue;
            }
            let root = Root::new();
            let take = Take::abandoned(&root, Some(FIXTURE));
            fs::write(take.directory.join(".mdcap-1-0.tmp"), b"old temp").unwrap();
            let mut child = Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", "recovery::tests::recovery_crash_child"])
                .env("MDCAP_RECOVERY_CRASH_ROOT", &root.0)
                .env("MDCAP_RECOVERY_CRASH_STEP", index.to_string());
            if fragmented {
                child.env("MDCAP_RECOVERY_CRASH_LOW", "1");
            }
            let child = child.output().unwrap();
            assert_eq!(child.status.code(), Some(79), "{step:?}: {child:?}");
            assert!(take.part.exists() || take.clip.exists(), "{step:?}");
            let form = if fragmented {
                Published::Fragmented
            } else {
                Published::Progressive
            };
            let space = if fragmented { &LOW } else { &PLENTY };
            let was_journaled = !root.finished().is_empty();
            let report = root.pass(space);
            if was_journaled {
                assert!(report.recovered.is_empty(), "{step:?}");
                take.assert_clean();
            } else {
                take.assert_offered(&root, report, form);
            }
            assert_eq!(
                clip_samples(&take.clip, form),
                fixture_samples(FIXTURE),
                "{step:?}"
            );
            assert!(root.pass(space).recovered.is_empty());
            assert_eq!(root.finished().len(), 1);
        }
    }
}

#[test]
fn sparse_part_reads_samples_at_offsets_past_four_gib() {
    let root = Root::new();
    let take = Take::abandoned(&root, None);
    let mut file = File::create_new(&take.part).unwrap();
    #[cfg(windows)]
    {
        let result = Command::new("fsutil")
            .args(["sparse", "setflag"])
            .arg(&take.part)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
    }
    let init = init_end(FIXTURE);
    let gap = (4u64 << 30) + 12345;
    file.write_all(&FIXTURE[..init]).unwrap();
    file.write_all(b"\0\0\0\x01free").unwrap();
    file.write_all(&gap.to_be_bytes()).unwrap();
    file.seek(SeekFrom::Start(init as u64 + gap)).unwrap();
    file.write_all(&FIXTURE[init..]).unwrap();
    file.sync_all().unwrap();
    drop(file);
    let index = read_fragmented_index(&mut File::open(&take.part).unwrap()).unwrap();
    assert!(
        index
            .movie
            .tracks
            .iter()
            .flat_map(|track| &track.samples)
            .all(|sample| sample.offset > u64::from(u32::MAX))
    );

    take.assert_offered(&root, root.pass(&PLENTY), Published::Progressive);
    assert_eq!(
        clip_samples(&take.clip, Published::Progressive),
        fixture_samples(FIXTURE)
    );
    assert!(fs::metadata(&take.clip).unwrap().len() < FIXTURE.len() as u64);
}
