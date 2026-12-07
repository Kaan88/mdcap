use super::*;
use crate::{QueueLimits, RecFileStatus, RecFileWorker, RecordingStart, start_recording};
use mdcap_model::{geom::Rect, journal, names::Fields};
use mdcap_mux::fragment::{Codec, Cutting, FragmentWriter, VideoFormat, VideoSample};
use mdcap_mux::sink::FragmentBatch;
use std::{
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

const HEADER: &[u8] = include_bytes!("../../mdcap-mux/tests/fixtures/h264-720.header");
const IDR: &[u8] = include_bytes!("../../mdcap-mux/tests/fixtures/h264-720-idr.annexb");
const SECOND: i64 = 10_000_000;

struct Root(PathBuf);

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

fn done() -> CloseReport {
    CloseReport {
        status: RecFileStatus::default(),
        finished: true,
    }
}

/// Starts a recording and writes four real key frames through the file worker.
fn recorded(root: &Path) -> StartedRecording {
    let started = start_recording(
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
    .unwrap();
    let limits = QueueLimits {
        max_bytes: usize::MAX,
        max_age: Duration::from_secs(3600),
    };
    let (mut w, _rx) =
        RecFileWorker::start(&started.part_path(), limits, Arc::new(Space(u64::MAX))).unwrap();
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
    assert!(w.close(Duration::from_secs(10)).finished);
    started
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
    let f = finish_recording(&root.0, started, &done(), &PLENTY).unwrap();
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
    assert_eq!(finished_lines(&root.0), 1);
    assert!(crate::unfinished_recordings(&root.0).unwrap().is_empty());
}

#[test]
fn low_space_publishes_the_fragmented_part_by_rename() {
    let root = Root::new();
    let started = recorded(&root.0);
    let (dir, part) = (started.directory.clone(), started.part_path());
    let raw = fs::read(&part).unwrap();
    let before = payloads(&part, true);
    let f = finish_recording(&root.0, started, &done(), &Space(SCRATCH_MARGIN)).unwrap();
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
fn an_undrained_worker_touches_nothing() {
    let root = Root::new();
    let started = recorded(&root.0);
    let (dir, part) = (started.directory.clone(), started.part_path());
    let raw = fs::read(&part).unwrap();
    let mut close = done();
    close.finished = false;
    assert!(finish_recording(&root.0, started, &close, &PLENTY).is_err());
    assert_eq!(fs::read(&part).unwrap(), raw);
    assert!(!dir.join(CLIP_FILE).exists());
    assert_eq!(finished_lines(&root.0), 0);
    let left = crate::unfinished_recordings(&root.0).unwrap();
    assert_eq!(left.len(), 1);
    assert!(!left[0].leased);
}

#[test]
fn an_existing_clip_is_never_overwritten_and_the_part_stays() {
    let root = Root::new();
    let started = recorded(&root.0);
    let (dir, part) = (started.directory.clone(), started.part_path());
    fs::write(dir.join(CLIP_FILE), b"someone else's").unwrap();
    assert!(finish_recording(&root.0, started, &done(), &PLENTY).is_err());
    assert!(part.exists());
    assert_eq!(fs::read(dir.join(CLIP_FILE)).unwrap(), b"someone else's");
    assert_eq!(temps(&dir), 0);
    assert_eq!(finished_lines(&root.0), 0);
}

/// Stops the finish at each point (as a kill would) and checks that the recording is never
/// lost: the part, or a verified clip, holds every sample.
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

/// The streaming finish of a part whose fragments lie past 4 GiB. A sparse `free` box after
/// the header pushes every fragment above the 32-bit range without using the space.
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
    let head = size(0) + size(size(0));
    assert_eq!(&small[size(0) + 4..size(0) + 8], b"moov");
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
    let f = finish_recording(&root.0, started, &done(), &PLENTY).unwrap();
    assert_eq!(f.published, Published::Progressive);
    assert!(!part.exists());
    assert_eq!(payloads(&f.path, false), before);
    assert!(f.bytes < small.len() as u64 + 4096);
    assert_eq!(temps(&dir), 0);
}
