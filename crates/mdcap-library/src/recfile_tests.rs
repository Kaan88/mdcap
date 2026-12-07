use super::*;
use mdcap_mux::fragment::{Codec, Cutting, FragmentWriter, VideoFormat, VideoSample};
use mdcap_mux::scan::scan;
use std::sync::atomic::{AtomicU32, Ordering};

const HEADER: &[u8] = include_bytes!("../../mdcap-mux/tests/fixtures/h264-720.header");
const IDR: &[u8] = include_bytes!("../../mdcap-mux/tests/fixtures/h264-720-idr.annexb");
const SECOND: i64 = 10_000_000;

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "mdcap-recfile-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Real muxer output: a header, three key frames one second apart and a finish.
/// Each item is a batch and the media end time it covers.
fn batches() -> Vec<(FragmentBatch, i64)> {
    let key = [HEADER, IDR].concat();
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
    let mut out = Vec::new();
    for i in 0..3 {
        let bytes = writer
            .push_video(VideoSample {
                data: &key,
                time: i * SECOND,
                decode_time: None,
                key: true,
                cut_here: false,
            })
            .unwrap();
        out.push((FragmentBatch::take(&mut writer, bytes), i * SECOND));
    }
    let bytes = writer.finish(Some(3 * SECOND));
    out.push((FragmentBatch::take(&mut writer, bytes), 3 * SECOND));
    out
}

struct FixedSpace(u64);

impl FreeSpace for FixedSpace {
    fn free_bytes(&self, _: &Path) -> io::Result<u64> {
        Ok(self.0)
    }
}

fn plenty() -> Arc<dyn FreeSpace> {
    Arc::new(FixedSpace(u64::MAX))
}

fn limits() -> QueueLimits {
    QueueLimits {
        max_bytes: usize::MAX,
        max_age: Duration::from_secs(3600),
    }
}

/// A sink that waits for a permit per write, then writes into a real file or fails.
struct Gated {
    inner: FragmentFile,
    permits: Receiver<()>,
    fail_from: Option<usize>,
    count: usize,
}

impl BatchSink for Gated {
    fn write(&mut self, batch: FragmentBatch) -> io::Result<WriteReport> {
        let _ = self.permits.recv();
        self.count += 1;
        if self.fail_from.is_some_and(|n| self.count > n) {
            return Err(io::Error::other("disk full"));
        }
        self.inner.write_batch(batch)
    }
}

fn gated(
    path: &Path,
    limits: QueueLimits,
    fail_from: Option<usize>,
    space: Arc<dyn FreeSpace>,
) -> (RecFileWorker, Receiver<RecEvent>, Sender<()>) {
    let (permit_tx, permits) = mpsc::channel();
    let sink = Gated {
        inner: FragmentFile::create(path).unwrap(),
        permits,
        fail_from,
        count: 0,
    };
    let dir = path.parent().unwrap().to_path_buf();
    let (w, rx) = RecFileWorker::start_with(Box::new(sink), dir, limits, space);
    (w, rx, permit_tx)
}

fn flushed(rx: &Receiver<RecEvent>) -> Ack {
    loop {
        match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            RecEvent::Flushed(a) => return a,
            RecEvent::LowDisk { .. } => {}
            other => panic!("unexpected {other:?}"),
        }
    }
}

#[test]
fn queue_order_matches_direct_writes_including_empty_batches() {
    let dir = TestDir::new();
    let direct = dir.0.join("direct.mp4");
    let mut file = FragmentFile::create(&direct).unwrap();
    let all = batches();
    assert!(
        all.iter().any(|(b, _)| b.byte_len() == 0),
        "need a zero-byte batch"
    );
    for (b, _) in all {
        file.write_batch(b).unwrap();
    }
    drop(file);

    let part = dir.0.join("clip.part.mp4");
    let (mut w, rx) = RecFileWorker::start(&part, limits(), plenty()).unwrap();
    let all = batches();
    let n = all.len();
    for (b, end) in all {
        w.submit(b, end).unwrap();
    }
    let status = w.close();
    assert_eq!(
        std::fs::read(&part).unwrap(),
        std::fs::read(&direct).unwrap()
    );
    assert_eq!(status.acked, n as u64);
    assert_eq!(status.durable_end, 3 * SECOND);
    assert_eq!((status.pending_bytes, status.pending_batches), (0, 0));
    let acks: Vec<Ack> = rx
        .try_iter()
        .filter_map(|e| match e {
            RecEvent::Flushed(a) => Some(a),
            _ => None,
        })
        .collect();
    assert_eq!(acks.len(), n);
    assert!(acks.iter().enumerate().all(|(i, a)| a.seq == i as u64));
    assert!(acks.iter().any(|a| a.bytes == 0));
}

#[test]
fn every_acked_piece_is_recoverable() {
    let dir = TestDir::new();
    let part = dir.0.join("clip.part.mp4");
    let (mut w, rx, permit) = gated(&part, limits(), None, plenty());
    let mut fragments = 0;
    for (i, (b, end)) in batches().into_iter().enumerate() {
        w.submit(b, end).unwrap();
        permit.send(()).unwrap();
        let ack = flushed(&rx);
        assert_eq!(ack.seq, i as u64);
        let bytes = std::fs::read(&part).unwrap();
        let s = scan(&bytes);
        assert_eq!(
            s.whole_end,
            bytes.len() as u64,
            "ack {i}: file ends on a whole box"
        );
        assert!(s.problem.is_none());
        assert!(s.fragments >= fragments);
        fragments = s.fragments;
        assert_eq!(w.status().durable_end, end);
    }
    assert!(fragments > 0);
}

#[test]
fn header_only_file_means_zero_frames() {
    let dir = TestDir::new();
    let part = dir.0.join("clip.part.mp4");
    let (mut w, rx, permit) = gated(&part, limits(), None, plenty());
    // Submit until the first batch that carries bytes: the header.
    let mut all = batches().into_iter();
    loop {
        let (b, end) = all.next().unwrap();
        let has_bytes = b.byte_len() > 0;
        w.submit(b, end).unwrap();
        permit.send(()).unwrap();
        flushed(&rx);
        if has_bytes {
            break;
        }
    }
    let s = scan(&std::fs::read(&part).unwrap());
    assert!(s.movie.is_some());
    assert_eq!(s.fragments, 0);
    assert_eq!(s.duration_100ns, 0);
}

#[test]
fn cut_at_any_byte_keeps_every_acked_prefix() {
    let dir = TestDir::new();
    let part = dir.0.join("clip.part.mp4");
    let (mut w, _rx) = RecFileWorker::start(&part, limits(), plenty()).unwrap();
    for (b, end) in batches() {
        w.submit(b, end).unwrap();
    }
    w.close();
    let bytes = std::fs::read(&part).unwrap();
    let mut last = 0;
    for cut in (0..=bytes.len()).step_by(7).chain([bytes.len()]) {
        let s = scan(&bytes[..cut]);
        assert!(s.whole_end <= cut as u64);
        assert!(
            s.fragments >= last,
            "fragments never decrease with more bytes"
        );
        last = s.fragments;
    }
}

#[test]
fn full_queue_drops_frames_but_never_fragments() {
    let dir = TestDir::new();
    let part = dir.0.join("clip.part.mp4");
    let small = QueueLimits {
        max_bytes: 1,
        max_age: Duration::from_secs(3600),
    };
    let (mut w, rx, permit) = gated(&part, small, None, plenty());
    assert!(w.admit_frame(), "empty queue admits");
    let all = batches();
    let n = all.len();
    for (b, end) in all {
        w.submit(b, end).unwrap();
    }
    // The disk is stalled: the queue holds bytes, so frames are refused and counted.
    assert!(!w.admit_frame());
    assert!(!w.admit_frame());
    assert_eq!(w.status().dropped_frames, 2);
    for _ in 0..n {
        permit.send(()).unwrap();
    }
    for i in 0..n {
        assert_eq!(flushed(&rx).seq, i as u64);
    }
    let status = w.close();
    assert_eq!(status.acked, n as u64);
    assert_eq!(status.dropped_frames, 2);
    let s = scan(&std::fs::read(&part).unwrap());
    assert_eq!(s.duration_100ns, 3 * SECOND);
}

#[test]
fn old_queue_drops_frames_and_recovers() {
    let dir = TestDir::new();
    let part = dir.0.join("clip.part.mp4");
    let aged = QueueLimits {
        max_bytes: usize::MAX,
        max_age: Duration::from_millis(20),
    };
    let (mut w, rx, permit) = gated(&part, aged, None, plenty());
    let (b, end) = batches().remove(0);
    w.submit(b, end).unwrap();
    assert!(w.admit_frame());
    thread::sleep(Duration::from_millis(60));
    assert!(!w.admit_frame());
    permit.send(()).unwrap();
    flushed(&rx);
    assert!(w.admit_frame(), "the backlog cleared");
    assert_eq!(w.status().dropped_frames, 1);
}

#[test]
fn full_disk_stops_writing_and_reports_last_saved_end() {
    let dir = TestDir::new();
    let part = dir.0.join("clip.part.mp4");
    let (mut w, rx, permit) = gated(&part, limits(), Some(3), plenty());
    let all = batches();
    for (b, end) in all {
        w.submit(b, end).unwrap();
        let _ = permit.send(());
    }
    // Ack 0..3 succeed, the fourth write fails.
    for _ in 0..3 {
        flushed(&rx);
    }
    match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
        RecEvent::WriteFailed { durable_end, error } => {
            assert_eq!(durable_end, 2 * SECOND);
            assert!(error.contains("disk full"));
        }
        other => panic!("unexpected {other:?}"),
    }
    let status = w.status();
    assert_eq!(status.durable_end, 2 * SECOND);
    assert!(status.failed.is_some());
    assert!(!w.admit_frame());
    let late = batches().remove(0);
    assert!(w.submit(late.0, late.1).is_err());
    let status = w.close();
    assert_eq!(status.pending_batches, 0);
    let bytes = std::fs::read(&part).unwrap();
    assert_eq!(scan(&bytes).whole_end, bytes.len() as u64);
}

#[test]
fn low_disk_event_fires_once_at_the_threshold() {
    let dir = TestDir::new();
    let part = dir.0.join("clip.part.mp4");
    let (mut w, rx) =
        RecFileWorker::start(&part, limits(), Arc::new(FixedSpace(LOW_DISK_BYTES - 1))).unwrap();
    for (b, end) in batches() {
        w.submit(b, end).unwrap();
    }
    let status = w.close();
    assert!(status.low_disk);
    let events: Vec<RecEvent> = rx.try_iter().collect();
    let lows = events
        .iter()
        .filter(|e| matches!(e, RecEvent::LowDisk { free } if *free == LOW_DISK_BYTES - 1))
        .count();
    assert_eq!(lows, 1);
    // The recording keeps writing: low disk is a signal, not a stop.
    assert_eq!(status.acked, 4);

    let (w, rx) = RecFileWorker::start(
        &dir.0.join("b.mp4"),
        limits(),
        Arc::new(FixedSpace(LOW_DISK_BYTES)),
    )
    .unwrap();
    drop(w);
    assert!(
        rx.try_iter()
            .all(|e| !matches!(e, RecEvent::LowDisk { .. }))
    );
}

#[test]
fn free_space_check_before_accept() {
    let p = Path::new(".");
    assert_eq!(
        ensure_free_space(p, &FixedSpace(LOW_DISK_BYTES)).unwrap(),
        LOW_DISK_BYTES
    );
    assert!(matches!(
        ensure_free_space(p, &FixedSpace(LOW_DISK_BYTES - 1)),
        Err(LowDisk::Below { .. })
    ));
    struct Broken;
    impl FreeSpace for Broken {
        fn free_bytes(&self, _: &Path) -> io::Result<u64> {
            Err(io::Error::other("no"))
        }
    }
    assert!(matches!(
        ensure_free_space(p, &Broken),
        Err(LowDisk::Unknown(_))
    ));
}

#[cfg(windows)]
#[test]
fn system_free_space_reads_the_volume() {
    let dir = TestDir::new();
    assert!(SystemFreeSpace.free_bytes(&dir.0).unwrap() > 0);
}

#[test]
fn start_refuses_an_existing_part() {
    let dir = TestDir::new();
    let part = dir.0.join("clip.part.mp4");
    std::fs::write(&part, b"x").unwrap();
    assert!(RecFileWorker::start(&part, limits(), plenty()).is_err());
    assert_eq!(std::fs::read(&part).unwrap(), b"x");
}
