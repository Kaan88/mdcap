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
                cut_here: i == 1,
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
    writing: Option<Sender<()>>,
}

impl BatchSink for Gated {
    fn write(&mut self, batch: FragmentBatch) -> io::Result<WriteReport> {
        if let Some(writing) = &self.writing {
            let _ = writing.send(());
        }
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
        writing: None,
    };
    let dir = path.parent().unwrap().to_path_buf();
    let (w, rx) =
        RecFileWorker::start_with(Box::new(sink), dir, limits, space, Duration::ZERO, None);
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

/// Waits until `n` batches are acked. A byte-bearing batch's free-space check follows its ack.
fn wait_acked(w: &RecFileWorker, n: u64) {
    let start = Instant::now();
    while w.status().acked < n {
        assert!(start.elapsed() < Duration::from_secs(10), "ack timeout");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn draining_keeps_queued_work_while_the_disk_makes_progress() {
    let dir = TestDir::new();
    let part = dir.0.join("clip.part.mp4");
    let limits = QueueLimits {
        max_age: LONG,
        ..limits()
    };
    let (mut worker, events, permits) = gated(&part, limits, None, plenty());
    let jobs = batches();
    let n = jobs.len();
    let end = *expected_ends(&jobs).last().unwrap();
    for (batch, end) in jobs {
        worker.submit(batch, end).unwrap();
    }
    // Establish recent progress, then make the remaining queue older than the stall window.
    permits.send(()).unwrap();
    wait_acked(&worker, 1);
    let old = Instant::now() - limits.max_age * (STALL_FACTOR + 1);
    for queued in &mut lock(&worker.shared).pending {
        *queued = old;
    }

    let mut notified = Vec::new();
    let mut remaining = 1..n;
    let report = worker.drain(|| {
        notified.extend(events.try_iter());
        if remaining.next().is_some() {
            permits.send(()).unwrap();
        }
    });
    assert!(report.finished, "{report:?}");
    assert_eq!(report.status.acked, n as u64);
    assert_eq!(report.status.durable_end, end);
    assert!(
        notified
            .iter()
            .all(|event| matches!(event, RecEvent::Flushed(_)))
    );
    assert!(!notified.is_empty());
}

const LONG: Duration = Duration::from_secs(10);

/// The durable end after each batch, as the producer should expect it: the end time of the
/// last batch with bytes.
fn expected_ends(all: &[(FragmentBatch, i64)]) -> Vec<i64> {
    let mut end = 0;
    all.iter()
        .map(|(b, e)| {
            if b.byte_len() > 0 {
                end = end.max(*e);
            }
            end
        })
        .collect()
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
    let (mut w, rx) = RecFileWorker::start_part(&part, limits(), plenty(), None).unwrap();
    let all = batches();
    let n = all.len();
    let with_bytes = all.iter().filter(|(b, _)| b.byte_len() > 0).count();
    let want_end = *expected_ends(&all).last().unwrap();
    for (b, end) in all {
        w.submit(b, end).unwrap();
    }
    let report = w.close(LONG);
    assert!(report.finished);
    let status = report.status;
    assert_eq!(
        std::fs::read(&part).unwrap(),
        std::fs::read(&direct).unwrap()
    );
    assert_eq!(status.acked, n as u64);
    assert_eq!(status.durable_end, want_end);
    assert_eq!((status.pending_bytes, status.pending_batches), (0, 0));
    let acks: Vec<Ack> = rx
        .try_iter()
        .filter_map(|e| match e {
            RecEvent::Flushed(a) => Some(a),
            _ => None,
        })
        .collect();
    // Zero-byte batches are written and counted but send no event.
    assert_eq!(acks.len(), with_bytes);
    assert!(acks.iter().all(|a| a.durable && a.bytes > 0));
    assert!(acks.windows(2).all(|p| p[0].seq < p[1].seq));
}

#[test]
fn every_acked_piece_is_recoverable_and_durable_end_is_covered() {
    let dir = TestDir::new();
    let part = dir.0.join("clip.part.mp4");
    let (mut w, rx, permit) = gated(&part, limits(), None, plenty());
    let all = batches();
    let ends = expected_ends(&all);
    let with_bytes = all.iter().filter(|(b, _)| b.byte_len() > 0).count();
    let mut fragments = 0;
    for (i, (b, end)) in all.into_iter().enumerate() {
        w.submit(b, end).unwrap();
        permit.send(()).unwrap();
        wait_acked(&w, i as u64 + 1);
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
        let durable_end = w.status().durable_end;
        assert_eq!(durable_end, ends[i], "ack {i}");
        assert!(
            s.duration_100ns >= durable_end,
            "ack {i}: the file holds {} but the durable end is {durable_end}",
            s.duration_100ns
        );
    }
    assert!(fragments > 1, "need several fragments");
    assert!(w.close(LONG).finished);
    let mut flushed = 0;
    for e in rx.try_iter() {
        if let RecEvent::Flushed(a) = e {
            assert!(a.durable);
            flushed += 1;
        }
    }
    assert_eq!(flushed, with_bytes);
}

#[test]
fn a_zero_byte_batch_never_moves_the_durable_end() {
    let dir = TestDir::new();
    let part = dir.0.join("clip.part.mp4");
    let (mut w, rx, permit) = gated(&part, limits(), None, plenty());
    let mut all = batches();
    let at = all.iter().position(|(b, _)| b.byte_len() == 0).unwrap();
    let (empty, _) = all.remove(at);
    w.submit(empty, 99 * SECOND).unwrap();
    permit.send(()).unwrap();
    let report = w.close(LONG);
    assert!(report.finished);
    assert_eq!(report.status.acked, 1);
    assert_eq!(report.status.durable_end, 0);
    assert!(rx.try_recv().is_err(), "no event for a zero-byte ack");
}

#[test]
fn header_only_file_means_zero_frames() {
    let dir = TestDir::new();
    let part = dir.0.join("clip.part.mp4");
    let (mut w, _rx, permit) = gated(&part, limits(), None, plenty());
    // Submit until the first batch that carries bytes: the header.
    let mut all = batches().into_iter();
    let mut n = 0;
    loop {
        let (b, end) = all.next().unwrap();
        let has_bytes = b.byte_len() > 0;
        w.submit(b, end).unwrap();
        permit.send(()).unwrap();
        n += 1;
        wait_acked(&w, n);
        if has_bytes {
            break;
        }
    }
    let s = scan(&std::fs::read(&part).unwrap());
    assert!(s.movie.is_some());
    assert_eq!(s.fragments, 0);
    assert_eq!(s.duration_100ns, 0);
    assert_eq!(w.status().durable_end, 0);
}

#[test]
fn cuts_relate_to_ack_boundaries_across_several_fragments() {
    let dir = TestDir::new();
    let part = dir.0.join("clip.part.mp4");
    let (mut w, _rx, permit) = gated(&part, limits(), None, plenty());
    // (file length, durable end) after each ack.
    let mut boundaries = vec![(0u64, 0i64)];
    for (i, (b, end)) in batches().into_iter().enumerate() {
        w.submit(b, end).unwrap();
        permit.send(()).unwrap();
        wait_acked(&w, i as u64 + 1);
        let len = std::fs::metadata(&part).unwrap().len();
        boundaries.push((len, w.status().durable_end));
    }
    w.close(LONG);
    let bytes = std::fs::read(&part).unwrap();
    assert!(
        boundaries.iter().filter(|b| b.1 > 0).count() >= 2,
        "need several acked fragments"
    );
    let mut cuts: Vec<usize> = (0..=bytes.len()).step_by(7).collect();
    for (len, _) in &boundaries {
        let len = *len as usize;
        cuts.extend([len.saturating_sub(1), len, (len + 1).min(bytes.len())]);
    }
    cuts.sort_unstable();
    let mut last = 0;
    for cut in cuts {
        let s = scan(&bytes[..cut]);
        assert!(s.whole_end <= cut as u64);
        assert!(s.fragments >= last, "fragments never decrease");
        last = s.fragments;
        // Everything acked at or before this cut is recoverable to its durable end.
        let acked = boundaries
            .iter()
            .rfind(|(len, _)| *len <= cut as u64)
            .unwrap();
        assert!(
            s.duration_100ns >= acked.1,
            "cut {cut}: scan {} < durable end {}",
            s.duration_100ns,
            acked.1
        );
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
    let (mut w, _rx, permit) = gated(&part, small, None, plenty());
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
    wait_acked(&w, n as u64);
    let status = w.close(LONG).status;
    assert_eq!(status.acked, n as u64);
    assert_eq!(status.dropped_frames, 2);
    assert_eq!(status.refused_after_failure, 0);
    let s = scan(&std::fs::read(&part).unwrap());
    assert_eq!(s.duration_100ns, 3 * SECOND);
}

#[test]
fn old_queue_drops_frames_and_recovers() {
    let dir = TestDir::new();
    let part = dir.0.join("clip.part.mp4");
    let aged = QueueLimits {
        max_bytes: usize::MAX,
        max_age: Duration::from_secs(3600),
    };
    let (mut w, _rx, permit) = gated(&part, aged, None, plenty());
    let (b, end) = batches().remove(0);
    w.submit(b, end).unwrap();
    assert!(w.admit_frame());
    *lock(&w.shared).pending.front_mut().unwrap() = Instant::now() - Duration::from_secs(7200);
    assert!(!w.admit_frame());
    permit.send(()).unwrap();
    wait_acked(&w, 1);
    assert!(w.admit_frame(), "the backlog cleared");
    assert_eq!(w.status().dropped_frames, 1);
}

#[test]
fn a_very_old_queue_raises_stalled_once_and_clears_on_recovery() {
    let dir = TestDir::new();
    let part = dir.0.join("clip.part.mp4");
    let aged = QueueLimits {
        max_bytes: usize::MAX,
        max_age: Duration::from_secs(3600),
    };
    let (mut w, rx, permit) = gated(&part, aged, None, plenty());
    assert_eq!(w.stall_wait(), None);
    let mut all = batches().into_iter();
    let (b, end) = all.next().unwrap();
    w.submit(b, end).unwrap();
    assert!(w.stall_wait().is_some_and(|wait| !wait.is_zero()));
    *lock(&w.shared).pending.front_mut().unwrap() = Instant::now() - Duration::from_secs(7200);
    assert!(!w.admit_frame(), "old, but well short of stalled");
    assert!(rx.try_recv().is_err());
    // No frames arrive: a status poll alone raises the event.
    *lock(&w.shared).pending.front_mut().unwrap() = Instant::now() - Duration::from_secs(14401);
    assert!(w.status().stalled);
    match rx.recv_timeout(LONG).unwrap() {
        RecEvent::Stalled { age } => assert!(age >= Duration::from_secs(14400)),
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(
        w.stall_wait(),
        None,
        "a latched stall has no repeat deadline"
    );
    assert!(!w.admit_frame());
    assert!(!w.admit_frame());
    assert!(rx.try_recv().is_err(), "sent once");
    // The disk recovers.
    permit.send(()).unwrap();
    wait_acked(&w, 1);
    assert!(!w.status().stalled, "cleared by progress");
    assert_eq!(w.stall_wait(), None);
}

#[test]
fn r16b_waker_covers_empty_acks_durable_acks_low_disk_and_write_failure() {
    let dir = TestDir::new();
    let part = dir.0.join("clip.part.mp4");
    let (mut worker, events, permit) = gated(&part, limits(), Some(2), Arc::new(FixedSpace(0)));
    let (wake, woken) = mpsc::channel();
    worker.set_waker(move || {
        let _ = wake.send(());
    });
    let mut batches = batches();
    batches.sort_by_key(|(batch, _)| batch.byte_len() != 0);
    let mut empty = batches.into_iter();
    let (batch, end) = empty.next().unwrap();
    assert_eq!(batch.byte_len(), 0);
    worker.submit(batch, end).unwrap();
    permit.send(()).unwrap();
    woken.recv_timeout(LONG).unwrap();
    assert!(events.try_recv().is_err());
    let (batch, end) = empty.find(|(batch, _)| batch.byte_len() > 0).unwrap();
    worker.submit(batch, end).unwrap();
    permit.send(()).unwrap();
    woken.recv_timeout(LONG).unwrap();
    assert!(matches!(events.try_recv(), Ok(RecEvent::Flushed(_))));
    woken.recv_timeout(LONG).unwrap();
    assert!(matches!(events.try_recv(), Ok(RecEvent::LowDisk { .. })));
    let (batch, end) = empty.next().unwrap();
    worker.submit(batch, end).unwrap();
    permit.send(()).unwrap();
    woken.recv_timeout(LONG).unwrap();
    assert!(matches!(
        events.try_recv(),
        Ok(RecEvent::WriteFailed { .. })
    ));
    assert_eq!(worker.stall_wait(), None);
}

#[test]
fn an_abandoned_worker_writes_at_most_the_batch_in_flight() {
    let dir = TestDir::new();
    let part = dir.0.join("clip.part.mp4");
    let (permit, permits) = mpsc::channel();
    let (writing, writes) = mpsc::channel();
    let sink = Gated {
        inner: FragmentFile::create(&part).unwrap(),
        permits,
        fail_from: None,
        count: 0,
        writing: Some(writing),
    };
    let (mut w, _rx) = RecFileWorker::start_with(
        Box::new(sink),
        dir.0.clone(),
        limits(),
        plenty(),
        Duration::ZERO,
        None,
    );
    let all = batches();
    let first_len = all[0].0.byte_len() as u64;
    for (b, end) in all {
        w.submit(b, end).unwrap();
    }
    // Wait for the first write to enter the sink before abandoning the worker.
    writes.recv_timeout(LONG).unwrap();
    let report = w.close(Duration::ZERO);
    assert!(!report.finished);
    drop(permit);
    assert_eq!(
        writes.recv_timeout(LONG),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
    assert_eq!(std::fs::metadata(&part).unwrap().len(), first_len);
}

#[test]
fn full_disk_stops_writing_and_reports_last_saved_end() {
    let dir = TestDir::new();
    let part = dir.0.join("clip.part.mp4");
    let (mut w, rx, permit) = gated(&part, limits(), Some(3), plenty());
    let all = batches();
    // Ack 0..3 succeed, the fourth write fails.
    let first3: Vec<(FragmentBatch, i64)> = batches().into_iter().take(3).collect();
    let want_end = *expected_ends(&first3).last().unwrap();
    let byte_acks = first3.iter().filter(|(b, _)| b.byte_len() > 0).count();
    drop(first3);
    for (b, end) in all {
        w.submit(b, end).unwrap();
        let _ = permit.send(());
    }
    for _ in 0..byte_acks {
        flushed(&rx);
    }
    match rx.recv_timeout(LONG).unwrap() {
        RecEvent::WriteFailed {
            durable_end, error, ..
        } => {
            assert_eq!(durable_end, want_end);
            assert!(error.contains("disk full"));
        }
        other => panic!("unexpected {other:?}"),
    }
    let status = w.status();
    assert_eq!(status.durable_end, want_end);
    assert!(status.failed.is_some());
    assert!(!w.admit_frame());
    assert!(!w.admit_frame());
    let late = batches().remove(0);
    assert!(w.submit(late.0, late.1).is_err());
    let status = w.close(LONG).status;
    assert_eq!(status.pending_batches, 0);
    assert_eq!(status.refused_after_failure, 2);
    assert_eq!(status.dropped_frames, 0);
    let bytes = std::fs::read(&part).unwrap();
    assert_eq!(scan(&bytes).whole_end, bytes.len() as u64);
}

#[test]
fn close_gives_up_on_a_stuck_disk_and_drop_never_hangs() {
    let dir = TestDir::new();
    let part = dir.0.join("clip.part.mp4");
    let (mut w, _rx, permit) = gated(&part, limits(), None, plenty());
    let (b, end) = batches().remove(0);
    w.submit(b, end).unwrap();
    // The sink never gets a permit: it is blocked inside a write.
    let t = Instant::now();
    let report = w.close(Duration::from_millis(100));
    assert!(!report.finished);
    assert!(t.elapsed() < Duration::from_secs(5));
    assert_eq!(report.status.pending_batches, 1);

    let part2 = dir.0.join("b.part.mp4");
    let (mut w2, _rx2, permit2) = gated(&part2, limits(), None, plenty());
    let (b, end) = batches().remove(0);
    w2.submit(b, end).unwrap();
    let t = Instant::now();
    drop(w2);
    assert!(t.elapsed() < Duration::from_secs(5), "drop did not hang");
    // Let both detached workers finish.
    drop(permit);
    drop(permit2);
}

struct Boom;

impl BatchSink for Boom {
    fn write(&mut self, _: FragmentBatch) -> io::Result<WriteReport> {
        panic!("sink exploded");
    }
}

#[test]
fn a_worker_panic_is_a_write_failure() {
    let dir = TestDir::new();
    let (mut w, rx) = RecFileWorker::start_with(
        Box::new(Boom),
        dir.0.clone(),
        limits(),
        plenty(),
        Duration::ZERO,
        None,
    );
    let (wake, woken) = mpsc::channel();
    w.set_waker(move || {
        let _ = wake.send(());
    });
    for (b, end) in batches().into_iter().take(2) {
        // The worker may already be gone for the second one.
        let _ = w.submit(b, end);
    }
    woken.recv_timeout(LONG).unwrap();
    match rx.recv_timeout(LONG).unwrap() {
        RecEvent::WriteFailed { error, .. } => assert!(error.contains("sink exploded")),
        other => panic!("unexpected {other:?}"),
    }
    let status = w.status();
    assert_eq!(w.stall_wait(), None);
    assert!(status.failed.as_deref().unwrap().contains("panicked"));
    assert_eq!((status.pending_bytes, status.pending_batches), (0, 0));
    assert!(!w.admit_frame());
    let late = batches().remove(1);
    assert!(w.submit(late.0, late.1).is_err());
    let report = w.close(LONG);
    assert!(report.finished);
    assert_eq!(
        (report.status.pending_bytes, report.status.pending_batches),
        (0, 0)
    );
}

#[test]
fn low_disk_event_fires_once_at_the_threshold() {
    let dir = TestDir::new();
    let part = dir.0.join("clip.part.mp4");
    let (mut w, rx) = RecFileWorker::start_part(
        &part,
        limits(),
        Arc::new(FixedSpace(LOW_DISK_BYTES - 1)),
        None,
    )
    .unwrap();
    for (b, end) in batches() {
        w.submit(b, end).unwrap();
    }
    let status = w.close(LONG).status;
    assert!(status.low_disk);
    let events: Vec<RecEvent> = rx.try_iter().collect();
    let lows = events
        .iter()
        .filter(|e| matches!(e, RecEvent::LowDisk { free } if *free == LOW_DISK_BYTES - 1))
        .count();
    assert_eq!(lows, 1);
    // The recording keeps writing: low disk is a signal, not a stop.
    assert_eq!(status.acked, 4);

    let (w, rx) = RecFileWorker::start_part(
        &dir.0.join("b.mp4"),
        limits(),
        Arc::new(FixedSpace(LOW_DISK_BYTES)),
        None,
    )
    .unwrap();
    drop(w);
    assert!(
        rx.try_iter()
            .all(|e| !matches!(e, RecEvent::LowDisk { .. }))
    );
}

struct Counting(AtomicU32);

impl FreeSpace for Counting {
    fn free_bytes(&self, _: &Path) -> io::Result<u64> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(u64::MAX)
    }
}

#[test]
fn free_space_is_read_rarely_and_never_for_empty_batches() {
    let dir = TestDir::new();
    let part = dir.0.join("clip.part.mp4");
    let counting = Arc::new(Counting(AtomicU32::new(0)));
    let (mut w, _rx) = RecFileWorker::start_part(&part, limits(), counting.clone(), None).unwrap();
    let all = batches();
    let with_bytes = all.iter().filter(|(b, _)| b.byte_len() > 0).count();
    assert!(with_bytes >= 2);
    for (b, end) in all {
        w.submit(b, end).unwrap();
    }
    w.close(LONG);
    // One read for the first batch with bytes; the rest fall inside the one-second window.
    assert_eq!(counting.0.load(Ordering::Relaxed), 1);

    let part = dir.0.join("every.part.mp4");
    let counting = Arc::new(Counting(AtomicU32::new(0)));
    let sink = FragmentFile::create(&part).unwrap();
    let (mut w, _rx) = RecFileWorker::start_with(
        Box::new(sink),
        dir.0.clone(),
        limits(),
        counting.clone(),
        Duration::ZERO,
        None,
    );
    for (b, end) in batches() {
        w.submit(b, end).unwrap();
    }
    w.close(LONG);
    assert_eq!(counting.0.load(Ordering::Relaxed), with_bytes as u32);
}

#[test]
fn repeated_free_space_read_failures_count_as_low_disk() {
    struct Broken;
    impl FreeSpace for Broken {
        fn free_bytes(&self, _: &Path) -> io::Result<u64> {
            Err(io::Error::other("no"))
        }
    }
    let dir = TestDir::new();
    let part = dir.0.join("clip.part.mp4");
    let sink = FragmentFile::create(&part).unwrap();
    let (mut w, rx) = RecFileWorker::start_with(
        Box::new(sink),
        dir.0.clone(),
        limits(),
        Arc::new(Broken),
        Duration::ZERO,
        None,
    );
    let (with_bytes, without_bytes): (Vec<_>, Vec<_>) =
        batches().into_iter().partition(|(b, _)| b.byte_len() > 0);
    assert_eq!(with_bytes.len(), 3);
    let mut with_bytes = with_bytes.into_iter();
    for (b, end) in with_bytes.by_ref().take(2) {
        w.submit(b, end).unwrap();
    }
    // The worker must finish the second probe before acking the empty batch. The empty
    // batch does not probe, and the third byte-bearing batch is still held by the test.
    let (empty, end) = without_bytes.into_iter().next().unwrap();
    w.submit(empty, end).unwrap();
    wait_acked(&w, 3);
    let status = w.status();
    assert_eq!(status.free_read_errors, 2);
    assert!(!status.low_disk);
    assert!(rx.try_iter().all(|e| matches!(e, RecEvent::Flushed(_))));

    let (b, end) = with_bytes.next().unwrap();
    w.submit(b, end).unwrap();
    let report = w.close(LONG);
    assert!(report.finished);
    assert_eq!(report.status.free_read_errors, 3);
    assert!(report.status.low_disk);
    let lows: Vec<RecEvent> = rx
        .try_iter()
        .filter(|e| matches!(e, RecEvent::LowDisk { .. }))
        .collect();
    assert_eq!(lows, vec![RecEvent::LowDisk { free: 0 }]);
}

#[test]
fn free_space_check_before_accept() {
    let p = Path::new(".");
    assert_eq!(
        ensure_free_space(p, &FixedSpace(START_FREE_BYTES)).unwrap(),
        START_FREE_BYTES
    );
    // Enough to keep running, not enough to start.
    const { assert!(START_FREE_BYTES > LOW_DISK_BYTES) };
    assert!(matches!(
        ensure_free_space(p, &FixedSpace(LOW_DISK_BYTES)),
        Err(LowDisk::Below { .. })
    ));
    assert!(matches!(
        ensure_free_space(p, &FixedSpace(START_FREE_BYTES - 1)),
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
fn start_refuses_an_existing_part_and_a_path_without_a_folder() {
    let dir = TestDir::new();
    let part = dir.0.join("clip.part.mp4");
    std::fs::write(&part, b"x").unwrap();
    assert!(RecFileWorker::start_part(&part, limits(), plenty(), None).is_err());
    assert_eq!(std::fs::read(&part).unwrap(), b"x");

    let err = RecFileWorker::start_part(Path::new("bare.part.mp4"), limits(), plenty(), None)
        .err()
        .unwrap();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    assert!(!Path::new("bare.part.mp4").exists());
}
