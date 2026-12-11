use super::*;
use crate::recording::test_deadline_clock::{advance_to, with_clock};
use crate::{CloseReport, RecordingStart, SCRATCH_MARGIN, StartedRecording, start_recording};
use mdcap_model::{
    geom::Rect,
    journal::{self, Record},
    names::Fields,
};
use mdcap_mux::{
    fragment::{Codec, Cutting, FragmentWriter, VideoFormat, VideoSample},
    movie::Movie,
    reader::read_sample,
    reader_frag::read_fragmented_index,
};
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

    fn deleted(&self, wanted: CaptureId) -> usize {
        fs::read_to_string(self.0.join("journal.txt")).unwrap().lines()
            .filter(|line| matches!(journal::decode_line(line), Ok(Record::Deleted { id, .. }) if id == wanted))
            .count()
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
        let copy = crate::CopyDestination::decide(root.0.join("exports"), "take-{n}".into())
            .unwrap()
            .record();
        let lease = start_recording(
            &root.0,
            &RecordingStart {
                extra_meta: &copy,
                ..start()
            },
        )
        .unwrap();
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
        Self::interrupted_finish_of(root, at, space, FIXTURE)
    }

    fn interrupted_finish_of(
        root: &Root,
        at: finish::Step,
        space: &dyn FreeSpace,
        data: &[u8],
    ) -> Self {
        let (take, lease) = Self::new(root, Some(data));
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
        assert!(
            crate::pending_completions(&root.0)
                .unwrap()
                .iter()
                .any(|entry| entry.id == self.id && entry.export)
        );
        assert!(root.pass(&PLENTY).recovered.is_empty());
        assert_eq!(root.finished().len(), 1);
    }
}

#[test]
fn a_legacy_revocation_retires_the_take_and_preserves_unverified_bytes() {
    let root = Root::new();
    let take = Take::abandoned(&root, Some(FIXTURE));
    let revoked = crate::recording::discard_export_revocation(&root.0, take.id);
    fs::write(&revoked, b"confirmed\n").unwrap();
    let offer = offer_path(&root.0, take.id);
    fs::write(&offer, b"").unwrap();

    let report = root.pass(&PLENTY);
    assert!(
        report.recovered.is_empty() && report.retry.is_empty(),
        "{report:?}"
    );
    assert!(crate::capture_by_id(&root.0, take.id).unwrap().is_none());
    assert!(!revoked.exists() && !take.marker.exists() && !offer.exists());
    assert_eq!(fs::read(&take.part).unwrap(), FIXTURE);
    assert!(!take.clip.exists());
}

#[test]
fn recovering_a_revoked_unfinished_take_preserves_a_replaced_part() {
    let root = Root::new();
    let (take, recording) = Take::new(&root, None);
    let original = crate::recording::write_owned(&take.part, FIXTURE)
        .unwrap()
        .unwrap();
    recording.register(PART_FILE, original);
    crate::request_recording_discard(&root.0, &recording).unwrap();
    let intent = crate::recording::discard_intent_path(&root.0, take.id);
    fs::remove_file(intent).unwrap();
    let moved = root.0.join("moved.part.mp4");
    fs::rename(&take.part, &moved).unwrap();
    fs::write(&take.part, b"replacement").unwrap();
    let cuts = take.directory.join("cuts.txt");
    fs::write(&cuts, b"trim").unwrap();
    recording.release();

    let report = root.pass(&PLENTY);
    assert!(
        report.recovered.is_empty() && report.retry.is_empty() && report.unrecoverable.is_empty(),
        "{report:?}"
    );
    assert!(crate::capture_by_id(&root.0, take.id).unwrap().is_none());
    assert_eq!(fs::read(&take.part).unwrap(), b"replacement");
    assert!(!cuts.exists(), "discard left a cuts artifact");
    let log = fs::read_to_string(root.0.join("completion.log")).unwrap();
    assert!(
        log.contains("clip.part.mp4") && log.contains("preserved"),
        "{log}"
    );
    assert_eq!(fs::read(moved).unwrap(), FIXTURE);
    assert!(!take.marker.exists());
    assert!(!crate::recording::discard_export_revocation(&root.0, take.id).exists());
}

fn init_end(bytes: &[u8]) -> usize {
    // This real A/V fixture starts with ftyp, then moov.
    let size = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    let moov = size(0);
    assert_eq!(&bytes[moov + 4..moov + 8], b"moov");
    moov + size(moov)
}

fn box_starts(file: &[u8], kind: &[u8; 4]) -> Vec<usize> {
    let mut at = 0;
    let mut found = Vec::new();
    while at < file.len() {
        if &file[at + 4..at + 8] == kind {
            found.push(at);
        }
        at += u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize;
    }
    found
}

fn four_fragments() -> Vec<u8> {
    let key = [
        include_bytes!("../../mdcap-mux/tests/fixtures/h264-720.header").as_slice(),
        include_bytes!("../../mdcap-mux/tests/fixtures/h264-720-idr.annexb").as_slice(),
    ]
    .concat();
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
    let mut file = Vec::new();
    for index in 0..4 {
        file.extend(
            writer
                .push_video(VideoSample {
                    data: &key,
                    time: index * 10_000_000,
                    decode_time: None,
                    key: true,
                    cut_here: index > 0,
                })
                .unwrap(),
        );
    }
    file.extend(writer.finish(Some(40_000_000)));
    assert_eq!(box_starts(&file, b"moof").len(), 4);
    file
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
fn r3b_finished_cleanup_does_not_need_write_access_to_the_clip() {
    let root = Root::new();
    let take = Take::interrupted_finish(&root, finish::Step::Journaled, &PLENTY);
    let report = recover_with(&root.0, &PLENTY, Instant::now() + TIMEOUT, |step| {
        if step == Step::SyncingMedia {
            return Err(io::Error::from_raw_os_error(32)); // Windows sharing violation.
        }
        Ok(())
    })
    .unwrap();
    assert!(report.retry.is_empty());
    take.assert_clean();
    assert_eq!(root.finished().len(), 1);
}

#[test]
fn journaled_recovery_preserves_a_good_part_beside_a_bad_clip() {
    let good = four_fragments();
    let prefix = &good[..box_starts(&good, b"moof")[1]];
    for empty_clip in [true, false] {
        let root = Root::new();
        let take = Take::interrupted_finish_of(&root, finish::Step::Journaled, &PLENTY, prefix);
        fs::write(&take.part, &good).unwrap();
        if empty_clip {
            fs::write(&take.clip, []).unwrap();
        }
        let journal = root.finished();

        let report = root.pass(&PLENTY);
        assert!(report.recovered.is_empty());
        assert_eq!(fs::read(&take.part).unwrap(), good);
        assert_eq!(report.unrecoverable[0].0, take.id);
        assert!(take.marker.exists());
        assert_eq!(root.finished(), journal);
    }
}

#[test]
fn fragmented_duration_is_the_same_after_interrupted_publication() {
    let mut data = four_fragments();
    let sequence = box_starts(&data, b"moof")[1] + 20;
    data[sequence..sequence + 4].copy_from_slice(&99u32.to_be_bytes());
    let first = Root::new();
    Take::abandoned(&first, Some(&data));
    let uninterrupted = first.pass(&LOW);
    let second = Root::new();
    Take::interrupted_finish_of(&second, finish::Step::Published, &LOW, &data);
    let restarted = second.pass(&LOW);

    assert_eq!(uninterrupted.recovered[0].finish.duration_ms, 1000);
    assert_eq!(restarted.recovered[0].finish.duration_ms, 1000);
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
    assert!(
        matches!(report.retry.as_slice(), [(id, detail)] if *id == take.id && detail == "marker retirement failed")
    );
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

    let compared = std::cell::Cell::new(false);
    let report = recover_with(&root.0, &PLENTY, Instant::now() + TIMEOUT, |step| {
        if step == Step::ComparingPayload {
            compared.set(true);
        }
        Ok(())
    })
    .unwrap();
    assert!(compared.get());
    take.assert_offered(&root, report, Published::Progressive);
    assert_eq!(fs::read(&take.clip).unwrap(), clip);
    assert_eq!(
        clip_samples(&take.clip, Published::Progressive),
        fixture_samples(FIXTURE)
    );
}

#[test]
fn unverified_payload_pair_is_deferred_when_its_comparison_budget_expires() {
    let root = Root::new();
    let take = Take::interrupted_finish(&root, finish::Step::Published, &PLENTY);
    verified_rewrite::remove(&take.directory).unwrap();
    let clip = fs::read(&take.clip).unwrap();
    let report = with_clock(|now| {
        let deadline = now + Duration::from_secs(2);
        recover_with(&root.0, &PLENTY, deadline, |step| {
            if step == Step::ComparingPayload {
                advance_to(deadline - PUBLISH_MARGIN);
            }
            Ok(())
        })
    })
    .unwrap();
    assert!(!report.timed_out && report.recovered.is_empty() && report.unrecoverable.is_empty());
    assert!(
        matches!(report.retry.as_slice(), [(id, detail)] if *id == take.id && detail.contains("insufficient time"))
    );
    assert!(take.marker.exists() && root.finished().is_empty());
    assert_eq!(fs::read(&take.part).unwrap(), FIXTURE);
    assert_eq!(fs::read(&take.clip).unwrap(), clip);
    take.assert_offered(&root, root.pass(&PLENTY), Published::Progressive);
}

#[test]
fn startup_keeps_the_offer_across_an_interruption_after_journaling() {
    let root = Root::new();
    let take = Take::abandoned(&root, Some(FIXTURE));
    let budget = Duration::from_secs(10);
    let interrupted = recover_with_options(
        &root.0,
        &PLENTY,
        Instant::now() + budget,
        Some(budget),
        |step| {
            if step == Step::Finish(finish::Step::Journaled) {
                assert!(
                    pending_recovery_offers(&root.0)
                        .unwrap()
                        .iter()
                        .any(|(id, _)| *id == take.id)
                );
                return Err(io::Error::other("interrupted before sending"));
            }
            Ok(())
        },
    )
    .unwrap();
    assert!(interrupted.recovered.is_empty());
    assert_eq!(root.finished().len(), 1);
    assert!(
        recover_startup_recordings(&root.0, &PLENTY, budget)
            .unwrap()
            .recovered
            .is_empty()
    );
    let pending = pending_recovery_offers(&root.0).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].0, take.id);
    acknowledge_recovery_offers(&root.0, &[take.id]).unwrap();
    assert!(pending_recovery_offers(&root.0).unwrap().is_empty());
}

#[test]
fn r3b_startup_compares_a_pair_that_fits_the_full_budget_but_not_the_time_left() {
    let mut data = four_fragments();
    let moof = *box_starts(&data, b"moof").last().unwrap();
    let mdat = *box_starts(&data, b"mdat").last().unwrap();
    let trun = moof
        + data[moof..mdat]
            .windows(4)
            .position(|tag| tag == b"trun")
            .unwrap();
    let extra = 8 << 20;
    for at in [mdat, trun + 20] {
        let original = u32::from_be_bytes(data[at..at + 4].try_into().unwrap());
        data[at..at + 4].copy_from_slice(&(original + extra).to_be_bytes());
    }
    data.resize(data.len() + extra as usize, 0);
    let root = Root::new();
    let take = Take::interrupted_finish_of(&root, finish::Step::Published, &PLENTY, &data);
    verified_rewrite::remove(&take.directory).unwrap();

    let budget = Duration::from_millis(750);
    let bounded = with_clock(|now| recover_recordings(&root.0, &PLENTY, now + budget)).unwrap();
    assert!(
        matches!(bounded.retry.as_slice(), [(id, detail)] if *id == take.id && detail.contains("insufficient time"))
    );
    let startup = with_clock(|now| {
        recover_with_options(
            &root.0,
            &PLENTY,
            now + budget,
            Some(Duration::from_secs(2)),
            |_| Ok(()),
        )
    })
    .unwrap();
    take.assert_offered(&root, startup, Published::Progressive);
}

#[test]
fn r3b_startup_comparison_can_outlast_the_budget_without_the_journal_lock() {
    let root = Root::new();
    let take = Take::interrupted_finish(&root, finish::Step::Published, &PLENTY);
    verified_rewrite::remove(&take.directory).unwrap();
    let budget = Duration::from_millis(900);
    let report = with_clock(|now| {
        let deadline = now + budget;
        let report = recover_with_options(&root.0, &PLENTY, deadline, Some(budget), |step| {
            if step == Step::ComparingPayload {
                let journal = crate::open_journal_lock(&root.0)?;
                journal
                    .try_lock()
                    .expect("comparison must not hold the journal lock");
                advance_to(deadline + Duration::from_millis(1));
            }
            Ok(())
        });
        assert!(
            deadline_now() > deadline,
            "the comparison did not outlast the budget"
        );
        report
    })
    .unwrap();
    take.assert_offered(&root, report, Published::Progressive);
}

#[test]
fn r3b_retires_offer_intents_for_deleted_and_orphaned_captures() {
    let root = Root::new();
    let deleted = Take::abandoned(&root, Some(FIXTURE));
    let pending = Take::abandoned(&root, Some(FIXTURE));
    let orphan = CaptureId::new(1, 0);
    journal_deletion(&root, deleted.id);
    for id in [deleted.id, pending.id, orphan] {
        fs::write(offer_path(&root.0, id), []).unwrap();
    }

    assert!(pending_recovery_offers(&root.0).unwrap().is_empty());
    assert!(!offer_path(&root.0, deleted.id).exists());
    assert!(!offer_path(&root.0, orphan).exists());
    assert!(offer_path(&root.0, pending.id).exists());
    assert!(deleted.marker.exists() && deleted.part.exists());
}

#[test]
fn r3b_prepares_the_offer_even_if_the_publication_lock_is_busy() {
    let root = Root::new();
    let take = Take::abandoned(&root, Some(FIXTURE));
    let budget = Duration::from_secs(2);
    let held = std::cell::RefCell::new(None);
    let report = with_clock(|now| {
        recover_with_options(&root.0, &PLENTY, now + budget, Some(budget), |step| {
            if step == Step::SyncingMedia {
                held.replace(Some(crate::recording::lock_journal(&root.0)?));
            }
            Ok(())
        })
    })
    .unwrap();
    assert!(report.timed_out);
    drop(held);
    assert!(offer_path(&root.0, take.id).exists());
    assert!(pending_recovery_offers(&root.0).unwrap().is_empty());
    assert!(take.part.exists() && !take.clip.exists());
}

#[test]
fn two_names_for_the_same_fragmented_file_need_no_payload_comparison() {
    let root = Root::new();
    let take = Take::abandoned(&root, Some(FIXTURE));
    fs::hard_link(&take.part, &take.clip).unwrap();
    let report = recover_with(&root.0, &PLENTY, Instant::now() + TIMEOUT, |step| {
        assert_ne!(step, Step::ComparingPayload);
        Ok(())
    })
    .unwrap();
    take.assert_offered(&root, report, Published::Fragmented);
    assert_eq!(fs::read(&take.clip).unwrap(), FIXTURE);
}

#[test]
fn a_matching_receipt_still_requires_matching_sample_tables() {
    let root = Root::new();
    let take = Take::interrupted_finish(&root, finish::Step::Published, &PLENTY);
    let modified_at = fs::metadata(&take.clip).unwrap().modified().unwrap();
    let mut bytes = fs::read(&take.clip).unwrap();
    let stts = bytes.windows(4).position(|tag| tag == b"stts").unwrap();
    let delta = stts + 16;
    let original = u32::from_be_bytes(bytes[delta..delta + 4].try_into().unwrap());
    bytes[delta..delta + 4].copy_from_slice(&(original + 1).to_be_bytes());
    fs::write(&take.clip, &bytes).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&take.clip)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(modified_at))
        .unwrap();
    assert!(verified_rewrite::matches(
        &take.directory,
        &File::open(&take.part).unwrap(),
        &File::open(&take.clip).unwrap()
    ));

    let report = root.pass(&PLENTY);
    assert!(report.recovered.is_empty() && root.finished().is_empty());
    assert_eq!(report.unrecoverable, [(take.id, "sample table".into())]);
    assert!(take.marker.exists() && take.part.exists());
}

#[test]
fn a_matching_receipt_cannot_hide_wrong_sample_offsets() {
    let root = Root::new();
    let take =
        Take::interrupted_finish_of(&root, finish::Step::Published, &PLENTY, &four_fragments());
    let modified = fs::metadata(&take.clip).unwrap().modified().unwrap();
    let mut bytes = fs::read(&take.clip).unwrap();
    let stco = bytes.windows(4).position(|tag| tag == b"stco").unwrap();
    bytes[stco + 16..stco + 24].rotate_left(4);
    read_index(&mut io::Cursor::new(&bytes)).unwrap();
    fs::write(&take.clip, &bytes).unwrap();
    File::options()
        .write(true)
        .open(&take.clip)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(modified))
        .unwrap();
    assert!(verified_rewrite::matches(
        &take.directory,
        &File::open(&take.part).unwrap(),
        &File::open(&take.clip).unwrap()
    ));

    let report = root.pass(&PLENTY);
    assert_eq!(report.unrecoverable, [(take.id, "sample offset".into())]);
    assert!(take.part.exists() && take.marker.exists());
    assert!(root.finished().is_empty());
}

#[test]
fn r3b_matching_receipt_cannot_hide_changed_sample_bytes() {
    for checkpoint in [finish::Step::Published, finish::Step::Journaled] {
        let root = Root::new();
        let take = Take::interrupted_finish(&root, checkpoint, &PLENTY);
        let modified = fs::metadata(&take.clip).unwrap().modified().unwrap();
        let mut clip = fs::read(&take.clip).unwrap();
        let movie = read_index(&mut io::Cursor::new(&clip)).unwrap();
        clip[movie.tracks[0].samples[0].offset as usize] ^= 1;
        fs::write(&take.clip, &clip).unwrap();
        File::options()
            .write(true)
            .open(&take.clip)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(modified))
            .unwrap();
        assert!(verified_rewrite::matches(
            &take.directory,
            &File::open(&take.part).unwrap(),
            &File::open(&take.clip).unwrap()
        ));
        let before = root.finished();

        let report = root.pass(&PLENTY);
        assert_eq!(fs::read(&take.part).unwrap(), FIXTURE);
        assert!(take.marker.exists());
        assert_eq!(report.unrecoverable, [(take.id, "sample bytes".into())]);
        assert_eq!(root.finished(), before);
    }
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
    fs::OpenOptions::new()
        .write(true)
        .open(&take.clip)
        .unwrap()
        .set_times(
            fs::FileTimes::new()
                .set_modified(std::time::SystemTime::now() - Duration::from_secs(5)),
        )
        .unwrap();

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
    for _ in 0..2 {
        let report = root.pass(&PLENTY);
        assert!(report.recovered.is_empty() && report.unrecoverable.is_empty());
        assert!(!take.directory.exists());
        assert!(!take.marker.exists() && !take.clip.exists());
        assert_eq!(root.deleted(take.id), 1);
    }
}

#[test]
fn recovery_retires_a_zero_byte_part_without_reporting_damage() {
    let root = Root::new();
    let take = Take::abandoned(&root, Some(b""));
    for _ in 0..2 {
        let report = root.pass(&PLENTY);
        assert!(report.recovered.is_empty() && report.unrecoverable.is_empty());
        assert!(!take.directory.exists() && !take.marker.exists() && !take.clip.exists());
        assert_eq!(root.deleted(take.id), 1);
        assert!(root.finished().is_empty());
    }
}

#[test]
fn missing_folder_retires_the_marker_and_records_deletion_once() {
    for already_deleted in [false, true] {
        let root = Root::new();
        let take = Take::abandoned(&root, None);
        fs::remove_file(take.directory.join("meta.txt")).unwrap();
        fs::remove_dir(&take.directory).unwrap();
        if already_deleted {
            journal_deletion(&root, take.id);
        }
        for _ in 0..2 {
            let report = root.pass(&PLENTY);
            assert!(report.recovered.is_empty() && report.unrecoverable.is_empty());
            assert!(!take.marker.exists());
            assert_eq!(root.deleted(take.id), 1);
        }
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
        let report = root.pass(&PLENTY);
        assert!(report.recovered.is_empty());
        assert_eq!(report.unrecoverable.len(), 1);
        assert_eq!(report.unrecoverable[0].0, take.id);
        assert!(report.unrecoverable[0].1.contains("no usable header"));
        assert!(!stale.exists());
        assert_eq!(fs::read(&take.part).unwrap(), data);
        assert!(take.marker.exists() && !take.clip.exists());
        assert!(root.finished().is_empty());
    }
}

#[test]
fn header_only_with_or_without_a_tiny_torn_tail_retires_the_empty_take() {
    for tail in [0, 3] {
        let root = Root::new();
        let data = &FIXTURE[..init_end(FIXTURE) + tail];
        let take = Take::abandoned(&root, Some(data));
        for _ in 0..2 {
            let report = root.pass(&PLENTY);
            assert!(report.recovered.is_empty() && report.unrecoverable.is_empty());
            assert!(!take.part.exists() && !take.marker.exists() && !take.directory.exists());
            assert_eq!(root.deleted(take.id), 1);
            assert!(root.finished().is_empty());
        }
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
fn inflated_init_box_cannot_delete_intact_fragments() {
    let good = four_fragments();
    let moov = box_starts(&good, b"moov")[0];
    for size in [0, (good.len() - moov) as u32] {
        let root = Root::new();
        let mut damaged = good.clone();
        damaged[moov..moov + 4].copy_from_slice(&size.to_be_bytes());
        let take = Take::abandoned(&root, Some(&damaged));

        let report = root.pass(&PLENTY);
        assert_eq!(fs::read(&take.part).unwrap(), damaged);
        assert!(take.marker.exists() && !take.clip.exists());
        assert_eq!(report.unrecoverable[0].0, take.id);
        assert_eq!(root.deleted(take.id), 0);
    }
}

#[test]
fn inflated_fragment_and_track_boxes_cannot_discard_later_fragments() {
    let root = Root::new();
    let mut damaged = four_fragments();
    let moof = box_starts(&damaged, b"moof")[1];
    let size = (damaged.len() - moof + 1) as u32;
    damaged[moof..moof + 4].copy_from_slice(&size.to_be_bytes());
    damaged[moof + 24..moof + 28].copy_from_slice(&(size - 24).to_be_bytes());
    let take = Take::abandoned(&root, Some(&damaged));

    let report = root.pass(&PLENTY);
    assert!(fs::read(&take.clip).unwrap() == damaged);
    take.assert_offered(&root, report, Published::Fragmented);
}

#[test]
fn a_failed_media_flush_leaves_recovery_state_for_another_pass() {
    for already_published in [false, true] {
        let root = Root::new();
        let take = if already_published {
            Take::interrupted_finish(&root, finish::Step::Published, &LOW)
        } else {
            Take::abandoned(&root, Some(FIXTURE))
        };
        let report = recover_with(&root.0, &LOW, Instant::now() + TIMEOUT, |step| {
            if step == Step::SyncingMedia {
                Err(io::Error::other("could not flush media"))
            } else {
                Ok(())
            }
        })
        .unwrap();
        assert_eq!(report.retry, [(take.id, "could not flush media".into())]);
        assert!(report.recovered.is_empty() && root.finished().is_empty());
        assert!(take.marker.exists());
        let retained = if already_published {
            &take.clip
        } else {
            &take.part
        };
        assert_eq!(fs::read(retained).unwrap(), FIXTURE);
        take.assert_offered(&root, root.pass(&LOW), Published::Fragmented);
    }
}

#[test]
fn a_contradictory_short_box_header_is_preserved() {
    let mut data = four_fragments();
    data.extend_from_slice(b"\0\0\0\x08fre");
    let root = Root::new();
    let take = Take::abandoned(&root, Some(&data));
    take.assert_offered(&root, root.pass(&PLENTY), Published::Fragmented);
    assert!(fs::read(&take.clip).unwrap() == data);
}

#[test]
fn middle_fragment_damage_publishes_every_original_byte() {
    let good = four_fragments();
    let moofs = box_starts(&good, b"moof");
    let mdats = box_starts(&good, b"mdat");
    let length_through_next_fragment = (moofs[3] - mdats[1]) as u32;
    for (at, bytes) in [
        (moofs[1], u32::MAX.to_be_bytes()),
        (moofs[1], (good.len() as u32).to_be_bytes()),
        (moofs[1] + 4, *b"xxxx"),
        (mdats[1], u32::MAX.to_be_bytes()),
        (mdats[1], length_through_next_fragment.to_be_bytes()),
        (mdats[1], 0u32.to_be_bytes()),
    ] {
        let root = Root::new();
        let mut damaged = good.clone();
        damaged[at..at + 4].copy_from_slice(&bytes);
        let (scan, _) = scan_recording_part(&mut io::Cursor::new(&damaged)).unwrap();
        assert_eq!(scan.fragments, 1);
        assert!(!scan.truncated_at_eof);
        let take = Take::abandoned(&root, Some(&damaged));

        take.assert_offered(&root, root.pass(&PLENTY), Published::Fragmented);
        assert_eq!(fs::read(&take.clip).unwrap(), damaged);
    }
}

#[test]
fn an_existing_prefix_clip_cannot_retire_a_part_with_middle_damage() {
    let mut damaged = four_fragments();
    let damaged_at = box_starts(&damaged, b"moof")[1];
    let prefix = damaged[..damaged_at].to_vec();
    damaged[damaged_at..damaged_at + 4].copy_from_slice(&u32::MAX.to_be_bytes());
    for stop in [finish::Step::Published, finish::Step::Journaled] {
        let root = Root::new();
        let take = Take::interrupted_finish_of(&root, stop, &PLENTY, &prefix);
        fs::write(&take.part, &damaged).unwrap();
        let clip = fs::read(&take.clip).unwrap();
        let journal = root.finished();
        for _ in 0..2 {
            let report = root.pass(&PLENTY);
            assert!(report.recovered.is_empty());
            assert_eq!(report.unrecoverable.len(), 1);
            assert_eq!(report.unrecoverable[0].0, take.id);
            assert_eq!(fs::read(&take.part).unwrap(), damaged);
            assert_eq!(fs::read(&take.clip).unwrap(), clip);
            assert!(take.marker.exists());
            assert_eq!(root.finished(), journal);
        }
    }
}

#[test]
fn an_eof_tear_in_a_large_last_fragment_rewrites_the_whole_prefix() {
    let last = box_starts(FIXTURE, b"moof")[1];
    let media = box_starts(FIXTURE, b"mdat")[1];
    let mut large_tail = FIXTURE.to_vec();
    let trun = last
        + FIXTURE[last..media]
            .windows(4)
            .rposition(|bytes| bytes == b"trun")
            .unwrap();
    let read_u32 = |at: usize| u32::from_be_bytes(FIXTURE[at..at + 4].try_into().unwrap());
    let count = read_u32(trun + 8) as usize;
    let last_size = trun + 20 + (count - 1) * 12;
    let extra = 64 << 10;
    for at in [media, last_size] {
        large_tail[at..at + 4].copy_from_slice(&(read_u32(at) + extra).to_be_bytes());
    }
    large_tail.resize(FIXTURE.len() + extra as usize - 1, 0);
    let (scan, len) = scan_recording_part(&mut io::Cursor::new(&large_tail)).unwrap();
    assert!(scan.truncated_at_eof && len - scan.whole_end > last as u64);
    let root = Root::new();
    let take = Take::abandoned(&root, Some(&large_tail));
    take.assert_offered(&root, root.pass(&PLENTY), Published::Progressive);
    assert_eq!(
        clip_samples(&take.clip, Published::Progressive),
        fixture_samples(&FIXTURE[..last])
    );
}

#[test]
fn a_torn_moof_body_is_recognized_and_any_complete_video_prefix_is_rewritten() {
    let moofs = box_starts(FIXTURE, b"moof");
    let mdats = box_starts(FIXTURE, b"mdat");
    for (moof, mdat) in moofs.iter().copied().zip(mdats) {
        for end in moof + 8..mdat {
            let (scan, _) = scan_recording_part(&mut io::Cursor::new(&FIXTURE[..end])).unwrap();
            assert!(scan.truncated_at_eof, "cut at {end}");
            assert_eq!(scan.whole_end, moof as u64);
        }
    }
    let root = Root::new();
    let cut = moofs[1] + 24;
    let take = Take::abandoned(&root, Some(&FIXTURE[..cut]));
    take.assert_offered(&root, root.pass(&PLENTY), Published::Progressive);
    assert_eq!(
        clip_samples(&take.clip, Published::Progressive),
        fixture_samples(&FIXTURE[..moofs[1]])
    );
}

#[test]
fn padding_or_file_type_after_moov_preserves_the_original_bytes() {
    for kind in [b"free", b"ftyp"] {
        let last = box_starts(FIXTURE, b"moof")[1];
        let mut data = FIXTURE[..last].to_vec();
        data.extend(8u32.to_be_bytes());
        data.extend(kind);
        data.extend_from_slice(&FIXTURE[last..FIXTURE.len() - 1]);
        let (scan, _) = scan_recording_part(&mut io::Cursor::new(&data)).unwrap();
        assert!(!scan.truncated_at_eof);
        assert_eq!(scan.problem, Some("unexpected box in a recording"));
        let root = Root::new();
        let take = Take::abandoned(&root, Some(&data));
        take.assert_offered(&root, root.pass(&PLENTY), Published::Fragmented);
        assert_eq!(fs::read(&take.clip).unwrap(), data);
    }
}

#[test]
fn a_damaged_first_fragment_is_reported_and_preserved() {
    let root = Root::new();
    let mut damaged = FIXTURE.to_vec();
    let first = init_end(&damaged);
    damaged[first..first + 4].copy_from_slice(&u32::MAX.to_be_bytes());
    let take = Take::abandoned(&root, Some(&damaged));
    let report = root.pass(&PLENTY);
    assert!(report.recovered.is_empty());
    assert_eq!(report.unrecoverable.len(), 1);
    assert_eq!(report.unrecoverable[0].0, take.id);
    assert_eq!(fs::read(&take.part).unwrap(), damaged);
    assert!(take.marker.exists());
    assert_eq!(root.deleted(take.id), 0);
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
        let report = root.pass(&PLENTY);
        assert!(report.recovered.is_empty());
        assert_eq!(report.unrecoverable.len(), 1);
        assert_eq!(report.unrecoverable[0].0, take.id);
        assert!(report.unrecoverable[0].1.contains("deleted"));
        assert!(take.marker.exists() && !take.clip.exists());
        assert_eq!(fs::read(&take.part).unwrap(), FIXTURE);
        assert_eq!(fs::read(&temp).unwrap(), b"left for discard cleanup");
        assert_eq!(fs::read(root.0.join("journal.txt")).unwrap(), journal);
    }
}

fn request_test_discard(root: &Root, take: &Take, started: &crate::StartedRecording) {
    use crate::recording::OwnedFile;
    started.register(
        PART_FILE,
        OwnedFile::of(&File::open(&take.part).unwrap()).unwrap(),
    );
    crate::request_recording_discard(&root.0, started).unwrap();
}

#[test]
fn legacy_path_only_discard_is_retired_and_the_take_is_offered() {
    let root = Root::new();
    let (take, started) = Take::new(&root, Some(FIXTURE));
    let intent = take.marker.with_extension(DISCARD_EXTENSION);
    let relative = take.directory.strip_prefix(&root.0).unwrap();
    fs::write(
        &intent,
        format!("{}\n", relative.to_string_lossy().replace('\\', "/")),
    )
    .unwrap();
    started.release();
    assert!(crate::claim_recording(&root.0, take.id).unwrap().is_none());
    take.assert_offered(&root, root.pass(&PLENTY), Published::Progressive);
    assert!(!intent.exists());
}

#[test]
fn recording_discard_intents_win_over_media_recovery_and_converge() {
    for tombstoned in [false, true] {
        let root = Root::new();
        let (take, started) = Take::new(&root, Some(FIXTURE));
        let intent = take.marker.with_extension(DISCARD_EXTENSION);
        request_test_discard(&root, &take, &started);
        let note = take.directory.join("keep.txt");
        fs::write(&note, b"user file").unwrap();
        // A live marker still guards a take whose discard was requested before draining.
        assert!(root.pass(&PLENTY).recovered.is_empty());
        assert!(intent.exists() && take.part.exists());
        if tombstoned {
            journal_deletion(&root, take.id);
        }
        started.release();

        for _ in 0..2 {
            let report = root.pass(&PLENTY);
            assert!(report.recovered.is_empty() && report.unrecoverable.is_empty());
            assert!(!intent.exists() && !take.marker.exists());
            assert!(
                !take.clip.exists()
                    && !take.part.exists()
                    && !take.directory.join("meta.txt").exists()
            );
            assert_eq!(root.deleted(take.id), 1);
            assert_eq!(fs::read(&note).unwrap(), b"user file");
        }
    }
}

#[test]
fn recording_discard_intent_cannot_name_another_folder_or_publish_the_take() {
    let root = Root::new();
    let take = Take::abandoned(&root, Some(FIXTURE));
    let intent = take.marker.with_extension(DISCARD_EXTENSION);
    fs::write(&intent, "../another-capture").unwrap();

    let report = root.pass(&PLENTY);
    assert!(report.recovered.is_empty());
    assert_eq!(report.unrecoverable.len(), 1);
    assert_eq!(report.unrecoverable[0].0, take.id);
    assert!(intent.exists() && take.marker.exists() && !take.clip.exists());
    assert_eq!(fs::read(take.part).unwrap(), FIXTURE);
    assert_eq!(root.deleted(take.id), 0);
}

#[test]
fn orphan_discard_intent_is_logged_once_and_media_is_left_alone() {
    let root = Root::new();
    let take = Take::abandoned(&root, Some(FIXTURE));
    fs::remove_file(&take.marker).unwrap();
    let intent = take.marker.with_extension(DISCARD_EXTENSION);
    fs::write(&intent, b"a path with no authoritative marker").unwrap();
    let report = root.pass(&PLENTY);
    assert!(
        report.unrecoverable.is_empty() && report.retry.is_empty() && report.recovered.is_empty()
    );
    assert!(
        matches!(report.diagnostics.as_slice(), [detail] if detail.contains("no recording marker"))
    );
    assert!(!intent.exists());
    assert_eq!(fs::read(&take.part).unwrap(), FIXTURE);
    assert_eq!(root.deleted(take.id), 0);
    assert!(root.pass(&PLENTY).diagnostics.is_empty());
}

#[test]
fn a_tombstone_for_a_screenshot_does_not_authorize_a_recording_discard() {
    let root = Root::new();
    let (take, started) = Take::new(&root, Some(FIXTURE));
    let path = root.0.join("journal.txt");
    let text = fs::read_to_string(&path).unwrap();
    let mut screenshot = journal::header();
    for mut record in text
        .lines()
        .filter_map(|line| journal::decode_line(line).ok())
    {
        if let Record::Created { kind, .. } = &mut record {
            *kind = journal::CaptureKind::Screenshot;
        }
        screenshot.push_str(&journal::encode(&record));
    }
    fs::write(path, screenshot).unwrap();
    journal_deletion(&root, take.id);
    let intent = take.marker.with_extension(DISCARD_EXTENSION);
    fs::write(
        &intent,
        take.directory
            .strip_prefix(&root.0)
            .unwrap()
            .to_str()
            .unwrap(),
    )
    .unwrap();
    started.release();

    let report = root.pass(&PLENTY);
    assert!(report.recovered.is_empty());
    assert_eq!(report.unrecoverable.len(), 1);
    assert!(
        report.unrecoverable[0]
            .1
            .contains("does not name a journaled recording")
    );
    assert!(intent.exists() && take.marker.exists());
    assert_eq!(fs::read(take.part).unwrap(), FIXTURE);
    assert_eq!(root.deleted(take.id), 1);
}

#[test]
fn unjournaled_media_and_finished_without_a_clip_are_visible_and_untouched() {
    let root = Root::new();
    let result = crate::recording::start_with(&root.0, &start(), |step| {
        if step == crate::recording::Step::Flushed {
            Err(io::Error::other("interrupted start"))
        } else {
            Ok(())
        }
    });
    assert!(result.is_err());
    let entry = crate::unfinished_recordings(&root.0)
        .unwrap()
        .pop()
        .unwrap();
    let part = entry.directory.as_ref().unwrap().join(PART_FILE);
    fs::write(&part, FIXTURE).unwrap();
    let finished = Take::interrupted_finish(&root, finish::Step::Journaled, &PLENTY);
    fs::remove_file(&finished.clip).unwrap();
    let journal = fs::read(root.0.join("journal.txt")).unwrap();
    for _ in 0..2 {
        let report = root.pass(&PLENTY);
        assert!(report.recovered.is_empty());
        assert_eq!(report.unrecoverable.len(), 2);
        assert!(
            report
                .unrecoverable
                .iter()
                .any(|(id, why)| *id == entry.id && why.contains("Created"))
        );
        assert!(
            report
                .unrecoverable
                .iter()
                .any(|(id, why)| *id == finished.id && why.contains("missing"))
        );
        assert!(entry.marker.exists() && finished.marker.exists());
        assert_eq!(fs::read(&part).unwrap(), FIXTURE);
        assert_eq!(fs::read(&finished.part).unwrap(), FIXTURE);
        assert_eq!(fs::read(root.0.join("journal.txt")).unwrap(), journal);
    }
}

#[test]
fn directory_iteration_errors_keep_prior_results_and_allow_later_recovery() {
    let root = Root::new();
    let first = Take::abandoned(&root, Some(FIXTURE));
    let last = Take::abandoned(&root, Some(FIXTURE));
    let entries = [
        Ok(first.marker.clone()),
        Err(io::Error::other("injected directory iteration error")),
        Ok(last.marker.clone()),
    ];
    let report = recover_entries(
        &root.0,
        &PLENTY,
        Instant::now() + TIMEOUT,
        None,
        &|_| Ok(()),
        entries.into_iter(),
        &mut None,
    );
    assert_eq!(
        report
            .recovered
            .iter()
            .map(|found| found.id)
            .collect::<Vec<_>>(),
        [first.id, last.id]
    );
    assert!(
        matches!(report.diagnostics.as_slice(), [detail] if detail.contains("injected directory iteration error"))
    );
    first.assert_clean();
    last.assert_clean();
    assert_eq!(root.finished().len(), 2);
}

#[test]
fn an_empty_take_tombstones_its_entry_and_preserves_unfamiliar_files() {
    let root = Root::new();
    let take = Take::abandoned(&root, None);
    let unfamiliar = take.directory.join("unfamiliar.txt");
    fs::write(&unfamiliar, b"keep me").unwrap();
    for _ in 0..2 {
        let report = root.pass(&PLENTY);
        assert!(report.recovered.is_empty());
        assert_eq!(report.unrecoverable.len(), 1);
        assert_eq!(report.unrecoverable[0].0, take.id);
        assert_eq!(root.deleted(take.id), 1);
        assert!(take.marker.exists() && take.directory.join("meta.txt").exists());
        assert_eq!(fs::read(&unfamiliar).unwrap(), b"keep me");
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
        let second = with_clock(|now| recover_recordings(&root.0, &PLENTY, now + TIMEOUT)).unwrap();
        permit.send(()).unwrap();
        assert!(second.recovered.is_empty() && !second.timed_out);
        take.assert_offered(root, first.join().unwrap(), Published::Progressive);
    });
}

#[test]
fn oversized_recording_marker_does_not_authorize_media_recovery() {
    let root = Root::new();
    let bad = Take::abandoned(&root, Some(FIXTURE));
    let good = Take::abandoned(&root, Some(FIXTURE));
    let original = fs::read_to_string(&bad.marker).unwrap();
    let inflated = original.replace(['/', '\\'], &"/".repeat(10_000));
    fs::write(&bad.marker, inflated).unwrap();

    let report = root.pass(&PLENTY);
    assert_eq!(report.unrecoverable[0].0, bad.id);
    good.assert_offered(&root, report, Published::Progressive);
    assert_eq!(fs::read(&bad.part).unwrap(), FIXTURE);
}

#[test]
fn recovery_resumes_after_the_entry_that_used_the_previous_budget() {
    let root = Root::new();
    let first = Take::abandoned(&root, Some(FIXTURE));
    let later = Take::abandoned(&root, Some(FIXTURE));
    let report = with_clock(|now| {
        let deadline = now + TIMEOUT;
        recover_with(&root.0, &PLENTY, deadline, |step| {
            if step == Step::Claimed {
                advance_to(deadline);
            }
            Ok(())
        })
    })
    .unwrap();
    assert!(report.timed_out);
    assert_eq!(report.retry[0].0, first.id);

    let report = root.pass(&PLENTY);
    assert_eq!(report.recovered[0].id, later.id);
    assert_eq!(report.recovered[1].id, first.id);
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
            with_clock(|now| {
                let deadline = now + Duration::from_millis(50);
                let report = recover_recordings(dir, &PLENTY, deadline);
                out.send((report, deadline_now() == deadline)).unwrap();
            });
        });
        let early = result.recv_timeout(TIMEOUT);
        drop(lock);
        let (report, reached_deadline) = early.unwrap();
        assert!(
            reached_deadline,
            "recovery did not retry the held journal until the deadline"
        );
        let report = report.unwrap();
        assert!(report.timed_out && report.recovered.is_empty());
    });
    assert!(take.part.exists() && take.marker.exists() && !take.clip.exists());
    take.assert_offered(&root, root.pass(&PLENTY), Published::Progressive);
}

#[test]
fn recovery_yields_before_publication_when_the_deadline_expires_during_prepare() {
    let root = Root::new();
    let take = Take::abandoned(&root, Some(FIXTURE));
    let report = with_clock(|now| {
        let deadline = now + Duration::from_secs(2);
        recover_with(&root.0, &PLENTY, deadline, |step| {
            if step == Step::Finish(finish::Step::Verified) {
                advance_to(deadline);
            }
            Ok(())
        })
    })
    .unwrap();
    assert!(report.timed_out && report.recovered.is_empty());
    assert!(take.part.exists() && take.marker.exists() && !take.clip.exists());
    let report = with_clock(|now| {
        let deadline = now + Duration::from_secs(2);
        recover_with(&root.0, &PLENTY, deadline, |step| {
            if step == Step::Finish(finish::Step::Written) {
                // Verification has run out of time, but the journal transaction still fits.
                advance_to(deadline - PUBLISH_MARGIN * 2);
            }
            Ok(())
        })
    })
    .unwrap();
    assert!(!report.timed_out);
    assert!(
        report.recovered[0]
            .finish
            .fallback
            .as_ref()
            .unwrap()
            .contains("ran out of time")
    );
    take.assert_offered(&root, report, Published::Fragmented);
    assert_eq!(fs::read(&take.clip).unwrap(), FIXTURE);
}

#[test]
fn recovery_reserves_time_for_publication_before_starting_a_rewrite() {
    let root = Root::new();
    let take = Take::abandoned(&root, Some(FIXTURE));
    let report =
        with_clock(|now| recover_recordings(&root.0, &PLENTY, now + PUBLISH_MARGIN)).unwrap();
    assert!(report.timed_out && report.recovered.is_empty());
    assert!(take.part.exists() && !take.clip.exists() && root.finished().is_empty());

    let report = with_clock(|now| {
        let deadline = now + PUBLISH_MARGIN + Duration::from_millis(200);
        recover_with(&root.0, &PLENTY, deadline, |step| {
            assert_ne!(step, Step::Finish(finish::Step::Written));
            Ok(())
        })
    })
    .unwrap();
    assert!(!report.timed_out);
    take.assert_offered(&root, report, Published::Fragmented);
    assert_eq!(fs::read(&take.clip).unwrap(), FIXTURE);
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

const DISCARD_STOPS: [Step; 4] = [
    Step::Discard(DiscardStep::Deleted),
    Step::Discard(DiscardStep::FilesRemoved),
    Step::Discard(DiscardStep::MarkerRemoved),
    Step::Discard(DiscardStep::IntentRemoved),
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
    let stops: &[Step] = if std::env::var_os("MDCAP_RECOVERY_CRASH_DISCARD").is_some() {
        &DISCARD_STOPS
    } else {
        &PROGRESSIVE_STOPS
    };
    recover_with(Path::new(&root), &space, Instant::now() + TIMEOUT, |step| {
        if step == stops[stop] {
            // Exit without unwinding, so open leases and stale temps are left as on a crash.
            std::process::exit(79);
        }
        Ok(())
    })
    .unwrap();
    panic!("recovery did not reach {stop}");
}

#[test]
fn each_discard_replay_crash_checkpoint_converges_after_restart() {
    for (index, step) in DISCARD_STOPS.into_iter().enumerate() {
        let root = Root::new();
        let (take, started) = Take::new(&root, Some(FIXTURE));
        let intent = take.marker.with_extension(DISCARD_EXTENSION);
        request_test_discard(&root, &take, &started);
        started.release();
        let note = take.directory.join("keep.txt");
        fs::write(&note, b"user file").unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "recovery::tests::recovery_crash_child"])
            .env("MDCAP_RECOVERY_CRASH_ROOT", &root.0)
            .env("MDCAP_RECOVERY_CRASH_STEP", index.to_string())
            .env("MDCAP_RECOVERY_CRASH_DISCARD", "1")
            .output()
            .unwrap();
        assert_eq!(child.status.code(), Some(79), "{step:?}: {child:?}");
        assert_eq!(root.deleted(take.id), 1);
        assert_eq!(
            take.part.exists(),
            step == Step::Discard(DiscardStep::Deleted)
        );
        assert_eq!(take.marker.exists(), index < 2);
        assert_eq!(intent.exists(), index < 3);

        let report = root.pass(&PLENTY);
        assert!(
            report.recovered.is_empty()
                && report.unrecoverable.is_empty()
                && report.retry.is_empty()
        );
        if step == Step::Discard(DiscardStep::MarkerRemoved) {
            assert!(
                matches!(report.diagnostics.as_slice(), [detail] if detail.contains("no recording marker"))
            );
        }
        assert!(
            !take.marker.exists() && !intent.exists() && !take.part.exists() && !take.clip.exists()
        );
        assert_eq!(root.deleted(take.id), 1);
        assert_eq!(fs::read(&note).unwrap(), b"user file");
        let again = root.pass(&PLENTY);
        assert!(again.diagnostics.is_empty() && again.unrecoverable.is_empty());
    }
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
    let init = box_starts(FIXTURE, b"moov")[0];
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
