//! R2: the durable write path of a recording's `clip.part.mp4`.
//!
//! One worker thread owns the [`FragmentFile`] and writes every [`FragmentBatch`] in the order
//! it was submitted, including batches with no bytes and batches that only carry duration
//! edits. Fragments are never dropped: [`RecFileWorker::submit`] always queues. The producer
//! asks [`RecFileWorker::admit_frame`] before it hands a frame to the muxer. When the queue
//! holds more than its byte or age limit, the answer is no and the drop is counted, so the
//! backlog stops growing without losing a fragment.
//!
//! Every successful write of a batch with bytes sends a [`RecEvent::Flushed`] ack: the append
//! and its timing boundaries are synced. Zero-byte batches are written in order and counted
//! in the status but send no event. The status keeps the end time of the last acked piece
//! that wrote bytes. After such an ack (at most once a second) the worker checks free space
//! and sends a one-time [`RecEvent::LowDisk`] at [`LOW_DISK_BYTES`], or when free space
//! cannot be read several times in a row. When queued work goes several times the age
//! limit without an acknowledgment, the producer-side check sends [`RecEvent::Stalled`]. If a
//! write fails or the worker panics, it stops writing and sends [`RecEvent::WriteFailed`];
//! the file holds everything up to the last ack and recovery reads it.

use std::{
    collections::VecDeque,
    fmt, io,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use mdcap_mux::sink::{FragmentBatch, FragmentFile, WriteReport};

/// Free space below which the low-disk event fires.
pub const LOW_DISK_BYTES: u64 = 1 << 30;

/// Free space a recording needs to start: more than the stop level, so a fresh recording is
/// not stopped at once.
pub const START_FREE_BYTES: u64 = LOW_DISK_BYTES + (LOW_DISK_BYTES >> 1);

/// Consecutive failed free-space reads after which the disk is treated as low.
const FREE_READ_FAILURES: u32 = 3;
/// Free space is read at most this often.
const FREE_CHECK_EVERY: Duration = Duration::from_secs(1);
/// Queued work is stalled after this many times the age limit without an acknowledgment.
const STALL_FACTOR: u32 = 4;
const DRAIN_POLL: Duration = Duration::from_millis(250);
/// How long dropping the handle waits for the queue to drain.
const DROP_WAIT: Duration = Duration::from_secs(1);

/// Where free space comes from; tests substitute their own.
pub trait FreeSpace: Send + Sync {
    /// Bytes the current user can still write to the volume holding `path`.
    fn free_bytes(&self, path: &Path) -> io::Result<u64>;

    /// Whether two folders are on one volume. The default answers `true`, the side that makes
    /// a caller reserve more: a copy is then assumed to cost its own volume free space.
    fn same_volume(&self, _a: &Path, _b: &Path) -> bool {
        true
    }
}

/// The operating system's answer.
pub struct SystemFreeSpace;

impl FreeSpace for SystemFreeSpace {
    #[cfg(windows)]
    fn free_bytes(&self, path: &Path) -> io::Result<u64> {
        use std::os::windows::ffi::OsStrExt;
        use windows::{Win32::Storage::FileSystem::GetDiskFreeSpaceExW, core::PCWSTR};
        // The `\\?\` form reaches past `MAX_PATH`; a path that cannot be resolved is asked
        // about as given.
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let mut wide: Vec<u16> = canonical.as_os_str().encode_wide().collect();
        if wide.contains(&0) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"));
        }
        wide.push(0);
        let mut free = 0u64;
        // SAFETY: The path is terminated and `free` is a valid writable u64.
        unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut free), None, None) }
            .map_err(io::Error::other)?;
        Ok(free)
    }

    #[cfg(windows)]
    fn same_volume(&self, a: &Path, b: &Path) -> bool {
        // When a volume cannot be named the folders are assumed to share one.
        crate::volumes_share(a, b).unwrap_or(true)
    }

    #[cfg(not(windows))]
    fn free_bytes(&self, _: &Path) -> io::Result<u64> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

/// Not enough room to start.
#[derive(Debug)]
pub enum LowDisk {
    /// Free space is below the threshold.
    Below { free: u64, needed: u64 },
    /// Free space could not be read. Starting is refused: the safe side for a recording.
    Unknown(io::Error),
}

impl fmt::Display for LowDisk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Below { free, needed } => write!(f, "{free} bytes free, {needed} needed"),
            Self::Unknown(e) => write!(f, "free space unknown: {e}"),
        }
    }
}

impl std::error::Error for LowDisk {}

/// The check before Accept: the volume of `dir` must have at least [`START_FREE_BYTES`] free.
/// Returns the free bytes.
pub fn ensure_free_space(dir: &Path, space: &dyn FreeSpace) -> Result<u64, LowDisk> {
    match space.free_bytes(dir) {
        Ok(free) if free >= START_FREE_BYTES => Ok(free),
        Ok(free) => Err(LowDisk::Below {
            free,
            needed: START_FREE_BYTES,
        }),
        Err(e) => Err(LowDisk::Unknown(e)),
    }
}

/// When the producer must start dropping frames.
#[derive(Clone, Copy, Debug)]
pub struct QueueLimits {
    /// Queued bytes not yet acked.
    pub max_bytes: usize,
    /// Age of the oldest batch not yet acked.
    pub max_age: Duration,
}

impl Default for QueueLimits {
    fn default() -> Self {
        Self {
            max_bytes: 64 << 20,
            max_age: Duration::from_secs(5),
        }
    }
}

/// One acked piece: written, synced, recoverable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ack {
    /// Position in the queue, from 0. Zero-byte batches count.
    pub seq: u64,
    /// Bytes appended by this piece.
    pub bytes: usize,
    /// Whether this piece wrote bytes, and so moved the durable end to `end_time`.
    pub durable: bool,
    /// Media end time (100 ns) the producer gave for this piece.
    pub end_time: i64,
    /// Duration edit failures; harmless, the scanner derives the duration.
    pub failed_patches: usize,
    pub patch_sync_failed: bool,
}

/// What the worker tells the recorder.
#[derive(Debug, PartialEq, Eq)]
pub enum RecEvent {
    Flushed(Ack),
    /// Free space fell below [`LOW_DISK_BYTES`], or could not be read repeatedly (then `free`
    /// is 0). Sent once.
    LowDisk {
        free: u64,
    },
    /// The oldest unacked batch is far past the age limit: the disk is stuck. Sent once.
    Stalled {
        age: Duration,
    },
    /// A write failed. Nothing more is written. `durable_end` is the last acked end time.
    WriteFailed {
        error: String,
        code: Option<i32>,
        durable_end: i64,
    },
}

/// A snapshot of the worker.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecFileStatus {
    /// End time of the last acked piece that wrote bytes (100 ns); 0 before the first.
    pub durable_end: i64,
    pub acked: u64,
    pub durable_bytes: u64,
    /// Frames refused because the queue was too full or too old.
    pub dropped_frames: u64,
    /// Frames refused because the worker had failed.
    pub refused_after_failure: u64,
    pub failed_patches: u64,
    /// Run-time free-space reads that failed.
    pub free_read_errors: u64,
    pub pending_bytes: usize,
    pub pending_batches: usize,
    pub low_disk: bool,
    pub stalled: bool,
    pub failed: Option<String>,
    pub failure_code: Option<i32>,
}

/// The write side of a [`FragmentFile`]; tests replace it with a slow or full disk.
pub trait BatchSink: Send {
    /// The actual file created for this sink, if it is available.
    fn recording_file(&self) -> Option<&std::fs::File> {
        None
    }

    /// Success acknowledges that the complete append and its timing boundary are durable.
    fn write(&mut self, batch: FragmentBatch) -> io::Result<WriteReport>;
}

impl BatchSink for FragmentFile {
    fn recording_file(&self) -> Option<&std::fs::File> {
        Some(self.file())
    }

    fn write(&mut self, batch: FragmentBatch) -> io::Result<WriteReport> {
        self.write_batch(batch)
    }
}

#[derive(Default)]
struct Shared {
    status: RecFileStatus,
    /// Enqueue time of every batch not yet acked, in order.
    pending: VecDeque<Instant>,
    last_ack: Option<Instant>,
    waker: Option<Box<dyn Fn() + Send>>,
    /// Set when close or drop gave up: the worker discards all jobs it has not started.
    abandoned: bool,
}

struct Job {
    seq: u64,
    batch: FragmentBatch,
    bytes: usize,
    end_time: i64,
}

/// The producer's handle to the file worker.
pub struct RecFileWorker {
    tx: Option<Sender<Job>>,
    shared: Arc<Mutex<Shared>>,
    limits: QueueLimits,
    next_seq: u64,
    events: Sender<RecEvent>,
    thread: Option<JoinHandle<()>>,
    done: Receiver<()>,
}

/// What [`RecFileWorker::close`] found.
#[derive(Clone, Debug)]
pub struct CloseReport {
    pub status: RecFileStatus,
    /// False when the deadline expires or draining stalls. The worker is then abandoned:
    /// it discards every batch it has not started and may still write the one in flight.
    /// This process must NOT finalize, rename or publish the part file then; leave it for
    /// recovery.
    pub finished: bool,
}

/// Tells the handle the worker is gone, however it ended.
struct DoneGuard(Sender<()>);

impl Drop for DoneGuard {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

impl RecFileWorker {
    /// Schedules a wake after a worker acknowledgment or event. The callback must be
    /// nonblocking and must not call back into this worker.
    pub fn set_waker(&mut self, wake: impl Fn() + Send + 'static) {
        lock(&self.shared).waker = Some(Box::new(wake));
    }

    /// A one-shot watchdog wait for outstanding work. An empty queue needs no timer.
    pub fn stall_wait(&self) -> Option<Duration> {
        let s = lock(&self.shared);
        let front = *s.pending.front()?;
        (!s.status.stalled && s.status.failed.is_none()).then(|| {
            self.limits
                .max_age
                .saturating_mul(STALL_FACTOR)
                .saturating_sub(front.max(s.last_ack.unwrap_or(front)).elapsed())
        })
    }

    /// Creates the recording's part and starts the worker, which holds the recording lease
    /// until it exits. The volume of the part's folder is checked after acks of batches with
    /// bytes, at most once a second. The event channel may never disconnect (the handle keeps
    /// a sender), so consumers must poll it with `recv_timeout` or `try_recv`.
    pub fn start(
        recording: &crate::StartedRecording,
        limits: QueueLimits,
        space: Arc<dyn FreeSpace>,
    ) -> io::Result<(Self, Receiver<RecEvent>)> {
        Self::start_with_sink(recording, limits, space, |path| {
            Ok(Box::new(FragmentFile::create(path)?))
        })
    }

    /// Starts the file worker with a caller-supplied batch sink. The worker still holds the
    /// real recording lease and applies the same queue, flush and free-space policy.
    pub fn start_with_sink(
        recording: &crate::StartedRecording,
        limits: QueueLimits,
        space: Arc<dyn FreeSpace>,
        open: impl FnOnce(&Path) -> io::Result<Box<dyn BatchSink>>,
    ) -> io::Result<(Self, Receiver<RecEvent>)> {
        let part = recording.part_path();
        let sink = open(&part)?;
        if let Some(file) = sink.recording_file() {
            recording.register_media(crate::PART_FILE, crate::recording::OwnedFile::of(file).ok());
        }
        Ok(Self::start_with(
            sink,
            recording.directory.clone(),
            limits,
            space,
            FREE_CHECK_EVERY,
            Some(recording.worker_lease()),
        ))
    }

    #[cfg(test)]
    fn start_part(
        part: &Path,
        limits: QueueLimits,
        space: Arc<dyn FreeSpace>,
        lease: Option<Arc<std::fs::File>>,
    ) -> io::Result<(Self, Receiver<RecEvent>)> {
        let dir = part
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "part path has no folder"))?
            .to_path_buf();
        let sink = FragmentFile::create(part)?;
        Ok(Self::start_with(
            Box::new(sink),
            dir,
            limits,
            space,
            FREE_CHECK_EVERY,
            lease,
        ))
    }

    fn start_with(
        sink: Box<dyn BatchSink>,
        dir: PathBuf,
        limits: QueueLimits,
        space: Arc<dyn FreeSpace>,
        check_every: Duration,
        lease: Option<Arc<std::fs::File>>,
    ) -> (Self, Receiver<RecEvent>) {
        let (tx, rx) = mpsc::channel::<Job>();
        let (events, event_rx) = mpsc::channel();
        let (done_tx, done) = mpsc::channel();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let worker_shared = Arc::clone(&shared);
        let worker_events = events.clone();
        let thread = thread::spawn(move || {
            let _done = DoneGuard(done_tx);
            let _lease = lease;
            run(
                sink,
                rx,
                worker_events,
                worker_shared,
                dir,
                space,
                check_every,
            )
        });
        (
            Self {
                tx: Some(tx),
                shared,
                limits,
                next_seq: 0,
                events,
                thread: Some(thread),
                done,
            },
            event_rx,
        )
    }

    /// Whether the producer may feed one more frame to the muxer. A no is counted: as a
    /// dropped frame when the queue is too full or old, as a refused frame after a failure.
    /// Also raises [`RecEvent::Stalled`] (see [`Self::status`]). Call it per frame; never
    /// call it for a fragment.
    pub fn admit_frame(&self) -> bool {
        let mut s = lock(&self.shared);
        if s.status.failed.is_some() {
            s.status.refused_after_failure += 1;
            return false;
        }
        let age = self.check_stall(&mut s, None);
        let over = s.status.pending_bytes >= self.limits.max_bytes
            || age.is_some_and(|a| a >= self.limits.max_age);
        if over {
            s.status.dropped_frames += 1;
        }
        !over
    }

    /// Queues one batch in order. `end_time` is the media end time (100 ns) the bytes of this
    /// batch cover; it moves the durable end only if the batch has bytes. Never drops. Fails
    /// when the worker is no longer running (a write error, a panic or a closed handle); the
    /// batch is then lost but the file is intact to the last ack.
    pub fn submit(&mut self, batch: FragmentBatch, end_time: i64) -> io::Result<()> {
        let bytes = batch.byte_len();
        {
            let mut s = lock(&self.shared);
            if let Some(e) = &s.status.failed {
                return Err(s
                    .status
                    .failure_code
                    .map_or_else(|| io::Error::other(e.clone()), io::Error::from_raw_os_error));
            }
            s.pending.push_back(Instant::now());
            s.status.pending_bytes += bytes;
            s.status.pending_batches += 1;
        }
        let job = Job {
            seq: self.next_seq,
            batch,
            bytes,
            end_time,
        };
        self.next_seq += 1;
        let sent = match self.tx.as_ref() {
            Some(tx) => tx
                .send(job)
                .map_err(|_| io::Error::other("file worker stopped")),
            None => Err(io::Error::other("closed")),
        };
        if sent.is_err() {
            // Nothing will ever ack this batch: take it back out of the counters.
            let mut s = lock(&self.shared);
            s.pending.pop_back();
            s.status.pending_bytes = s.status.pending_bytes.saturating_sub(bytes);
            s.status.pending_batches = s.status.pending_batches.saturating_sub(1);
        }
        sent
    }

    /// Returns the oldest unacked batch's age for admission and raises [`RecEvent::Stalled`]
    /// when the queue stops making progress for `STALL_FACTOR` times the age limit.
    fn check_stall(&self, s: &mut Shared, draining_since: Option<Instant>) -> Option<Duration> {
        let front = s.pending.front().copied();
        let since = front.or(draining_since)?;
        let stalled_for = since.max(s.last_ack.unwrap_or(since)).elapsed();
        if !s.status.stalled && stalled_for >= self.limits.max_age.saturating_mul(STALL_FACTOR) {
            s.status.stalled = true;
            let _ = self.events.send(RecEvent::Stalled { age: stalled_for });
        }
        front.map(|at| at.elapsed())
    }

    /// A snapshot. Also raises [`RecEvent::Stalled`] when due, so a caller that polls the
    /// status on a timer sees a stuck disk even when no frames arrive. The flag clears (and
    /// the event can fire again) once the disk makes progress.
    pub fn status(&self) -> RecFileStatus {
        let mut s = lock(&self.shared);
        if s.status.failed.is_none() {
            self.check_stall(&mut s, None);
        }
        s.status.clone()
    }

    /// Waits up to `deadline` for every queued batch to be written. If the worker is still
    /// busy then (a stuck disk), it is left running and the report says so.
    pub fn close(mut self, deadline: Duration) -> CloseReport {
        let finished = self.finish(deadline);
        CloseReport {
            status: self.status(),
            finished,
        }
    }

    /// Drains queued writes while the disk makes progress. Polls the caller's event pump
    /// while waiting and abandons a stalled worker. Progress is visible at batch boundaries;
    /// a single write or sync that exceeds the stall window can leave later batches unwritten.
    /// Call on a worker thread.
    pub fn drain(mut self, mut poll_events: impl FnMut()) -> CloseReport {
        self.tx = None;
        if let Some(thread) = self.thread.take() {
            let draining_since = Instant::now();
            while self.done.recv_timeout(DRAIN_POLL) == Err(RecvTimeoutError::Timeout) {
                let stalled = {
                    let mut s = lock(&self.shared);
                    self.check_stall(&mut s, Some(draining_since));
                    s.status.stalled.then(|| {
                        s.abandoned = true;
                        s.status.clone()
                    })
                };
                poll_events();
                if let Some(status) = stalled {
                    return CloseReport {
                        status,
                        finished: false,
                    };
                }
            }
            let _ = thread.join();
        }
        poll_events();
        CloseReport {
            status: self.status(),
            finished: true,
        }
    }

    fn finish(&mut self, deadline: Duration) -> bool {
        self.tx = None;
        let Some(thread) = self.thread.take() else {
            return true;
        };
        match self.done.recv_timeout(deadline) {
            Err(RecvTimeoutError::Timeout) => {
                // Detach, and tell the worker to write nothing it has not already started.
                lock(&self.shared).abandoned = true;
                false
            }
            _ => {
                let _ = thread.join();
                true
            }
        }
    }
}

/// Dropping waits only [`DROP_WAIT`] and then abandons the worker, so a backlog can be lost.
/// Orderly shutdown uses [`RecFileWorker::drain`]. Discard can use
/// [`RecFileWorker::close`] to limit how long it waits.
impl Drop for RecFileWorker {
    fn drop(&mut self) {
        self.finish(DROP_WAIT);
    }
}

fn run(
    sink: Box<dyn BatchSink>,
    rx: Receiver<Job>,
    events: Sender<RecEvent>,
    shared: Arc<Mutex<Shared>>,
    dir: PathBuf,
    space: Arc<dyn FreeSpace>,
    check_every: Duration,
) {
    let result = catch_unwind(AssertUnwindSafe(|| {
        work(sink, &rx, &events, &shared, &dir, &*space, check_every)
    }));
    if let Err(panic) = result {
        let what = panic
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_default();
        let error = format!("file worker panicked: {what}");
        let durable_end = {
            let mut s = lock(&shared);
            s.status.failed = Some(error.clone());
            s.pending.clear();
            s.status.pending_bytes = 0;
            s.status.pending_batches = 0;
            s.status.durable_end
        };
        let _ = events.send(RecEvent::WriteFailed {
            error,
            code: None,
            durable_end,
        });
        wake(&shared);
    }
}

fn wake(shared: &Mutex<Shared>) {
    if let Some(wake) = &lock(shared).waker {
        wake();
    }
}

fn work(
    mut sink: Box<dyn BatchSink>,
    rx: &Receiver<Job>,
    events: &Sender<RecEvent>,
    shared: &Mutex<Shared>,
    dir: &Path,
    space: &dyn FreeSpace,
    check_every: Duration,
) {
    let mut low_sent = false;
    let mut dead = false;
    let mut last_check: Option<Instant> = None;
    let mut read_failures = 0u32;
    for job in rx {
        let settle = |s: &mut Shared| {
            s.pending.pop_front();
            s.status.pending_bytes = s.status.pending_bytes.saturating_sub(job.bytes);
            s.status.pending_batches = s.status.pending_batches.saturating_sub(1);
        };
        if dead || lock(shared).abandoned {
            settle(&mut lock(shared));
            continue;
        }
        let (bytes, end_time, seq) = (job.bytes, job.end_time, job.seq);
        match sink.write(job.batch) {
            Ok(report) => {
                let durable = bytes > 0;
                {
                    let mut s = lock(shared);
                    settle(&mut s);
                    s.status.acked += 1;
                    s.last_ack = Some(Instant::now());
                    s.status.stalled = false;
                    s.status.durable_bytes += bytes as u64;
                    if durable {
                        s.status.durable_end = s.status.durable_end.max(end_time);
                    }
                    s.status.failed_patches += report.failed_patches as u64;
                }
                if !durable {
                    wake(shared);
                    continue;
                }
                let _ = events.send(RecEvent::Flushed(Ack {
                    seq,
                    bytes,
                    durable,
                    end_time,
                    failed_patches: report.failed_patches,
                    patch_sync_failed: report.patch_sync_failed,
                }));
                wake(shared);
                if low_sent || last_check.is_some_and(|t| t.elapsed() < check_every) {
                    continue;
                }
                last_check = Some(Instant::now());
                let low = match space.free_bytes(dir) {
                    Ok(free) => {
                        read_failures = 0;
                        (free < LOW_DISK_BYTES).then_some(free)
                    }
                    Err(_) => {
                        read_failures += 1;
                        lock(shared).status.free_read_errors += 1;
                        (read_failures >= FREE_READ_FAILURES).then_some(0)
                    }
                };
                if let Some(free) = low {
                    low_sent = true;
                    lock(shared).status.low_disk = true;
                    let _ = events.send(RecEvent::LowDisk { free });
                    wake(shared);
                }
            }
            Err(e) => {
                dead = true;
                let code = e.raw_os_error();
                let durable_end = {
                    let mut s = lock(shared);
                    settle(&mut s);
                    s.status.failed = Some(e.to_string());
                    s.status.failure_code = code;
                    s.status.durable_end
                };
                let _ = events.send(RecEvent::WriteFailed {
                    error: e.to_string(),
                    code,
                    durable_end,
                });
                wake(shared);
            }
        }
    }
}

#[cfg(test)]
#[path = "recfile_tests.rs"]
mod tests;
