//! R2: the durable write path of a recording's `clip.part.mp4`.
//!
//! One worker thread owns the [`FragmentFile`] and writes every [`FragmentBatch`] in the order
//! it was submitted, including batches with no bytes and batches that only carry duration
//! edits. Fragments are never dropped: [`RecFileWorker::submit`] always queues. The producer
//! asks [`RecFileWorker::admit_frame`] before it hands a frame to the muxer. When the queue
//! holds more than its byte or age limit, the answer is no and the drop is counted, so the
//! backlog stops growing without losing a fragment.
//!
//! Every successful write sends a [`RecEvent::Flushed`] ack: the append and its timing
//! boundaries are synced. The status keeps the end time of the last acked piece. After each
//! ack the worker checks free space and sends a one-time [`RecEvent::LowDisk`] at
//! [`LOW_DISK_BYTES`]. Mapping it to a typed stop reason is a later step (R14c). If a write
//! fails, the worker stops writing and sends [`RecEvent::WriteFailed`]; the file holds
//! everything up to the last ack and recovery reads it.

use std::{
    collections::VecDeque,
    fmt, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use mdcap_mux::sink::{FragmentBatch, FragmentFile, WriteReport};

/// Free space at which the low-disk event fires and below which a recording may not start.
pub const LOW_DISK_BYTES: u64 = 1 << 30;

/// Where free space comes from; tests substitute their own.
pub trait FreeSpace: Send + Sync {
    /// Bytes the current user can still write to the volume holding `path`.
    fn free_bytes(&self, path: &Path) -> io::Result<u64>;
}

/// The operating system's answer.
pub struct SystemFreeSpace;

impl FreeSpace for SystemFreeSpace {
    #[cfg(windows)]
    fn free_bytes(&self, path: &Path) -> io::Result<u64> {
        use std::os::windows::ffi::OsStrExt;
        use windows::{Win32::Storage::FileSystem::GetDiskFreeSpaceExW, core::PCWSTR};
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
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

/// The check before Accept: the volume of `dir` must have at least [`LOW_DISK_BYTES`] free.
/// Returns the free bytes.
pub fn ensure_free_space(dir: &Path, space: &dyn FreeSpace) -> Result<u64, LowDisk> {
    match space.free_bytes(dir) {
        Ok(free) if free >= LOW_DISK_BYTES => Ok(free),
        Ok(free) => Err(LowDisk::Below {
            free,
            needed: LOW_DISK_BYTES,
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
    /// Free space fell below [`LOW_DISK_BYTES`]. Sent once.
    LowDisk {
        free: u64,
    },
    /// A write failed. Nothing more is written. `durable_end` is the last acked end time.
    WriteFailed {
        error: String,
        durable_end: i64,
    },
}

/// A snapshot of the worker.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecFileStatus {
    /// End time of the last acked piece (100 ns); 0 before the first.
    pub durable_end: i64,
    pub acked: u64,
    pub durable_bytes: u64,
    pub dropped_frames: u64,
    pub failed_patches: u64,
    pub pending_bytes: usize,
    pub pending_batches: usize,
    pub low_disk: bool,
    pub failed: Option<String>,
}

/// The write side of a [`FragmentFile`]; tests replace it with a slow or full disk.
trait BatchSink: Send {
    fn write(&mut self, batch: FragmentBatch) -> io::Result<WriteReport>;
}

impl BatchSink for FragmentFile {
    fn write(&mut self, batch: FragmentBatch) -> io::Result<WriteReport> {
        self.write_batch(batch)
    }
}

#[derive(Default)]
struct Shared {
    status: RecFileStatus,
    /// Enqueue time of every batch not yet acked, in order.
    pending: VecDeque<Instant>,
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
    thread: Option<JoinHandle<()>>,
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

impl RecFileWorker {
    /// Creates `part` (it must not exist) and starts the worker. The volume of its folder is
    /// checked after each ack. Events arrive on the receiver.
    pub fn start(
        part: &Path,
        limits: QueueLimits,
        space: Arc<dyn FreeSpace>,
    ) -> io::Result<(Self, Receiver<RecEvent>)> {
        let sink = FragmentFile::create(part)?;
        let dir = part.parent().map(Path::to_path_buf).unwrap_or_default();
        Ok(Self::start_with(Box::new(sink), dir, limits, space))
    }

    fn start_with(
        sink: Box<dyn BatchSink>,
        dir: PathBuf,
        limits: QueueLimits,
        space: Arc<dyn FreeSpace>,
    ) -> (Self, Receiver<RecEvent>) {
        let (tx, rx) = mpsc::channel::<Job>();
        let (events, event_rx) = mpsc::channel();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let worker_shared = Arc::clone(&shared);
        let thread = thread::spawn(move || run(sink, rx, events, worker_shared, dir, space));
        (
            Self {
                tx: Some(tx),
                shared,
                limits,
                next_seq: 0,
                thread: Some(thread),
            },
            event_rx,
        )
    }

    /// Whether the producer may feed one more frame to the muxer. A no is counted as a
    /// dropped frame. Call it per frame; never call it for a fragment.
    pub fn admit_frame(&self) -> bool {
        let mut s = lock(&self.shared);
        let over = s.status.failed.is_some()
            || s.status.pending_bytes >= self.limits.max_bytes
            || s.pending
                .front()
                .is_some_and(|at| at.elapsed() >= self.limits.max_age);
        if over {
            s.status.dropped_frames += 1;
        }
        !over
    }

    /// Queues one batch in order. `end_time` is the media end time (100 ns) the file will
    /// cover once this batch is written. Never drops. Fails only after the worker has
    /// stopped on a write error; the batch is then lost but the file is intact to the last ack.
    pub fn submit(&mut self, batch: FragmentBatch, end_time: i64) -> io::Result<()> {
        let bytes = batch.byte_len();
        {
            let mut s = lock(&self.shared);
            if let Some(e) = &s.status.failed {
                return Err(io::Error::other(e.clone()));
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
        self.tx
            .as_ref()
            .ok_or_else(|| io::Error::other("closed"))?
            .send(job)
            .map_err(|_| io::Error::other("file worker stopped"))
    }

    pub fn status(&self) -> RecFileStatus {
        lock(&self.shared).status.clone()
    }

    /// Waits for every queued batch to be written, then returns the final status.
    pub fn close(mut self) -> RecFileStatus {
        self.finish();
        self.status()
    }

    fn finish(&mut self) {
        self.tx = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for RecFileWorker {
    fn drop(&mut self) {
        self.finish();
    }
}

fn run(
    mut sink: Box<dyn BatchSink>,
    rx: Receiver<Job>,
    events: Sender<RecEvent>,
    shared: Arc<Mutex<Shared>>,
    dir: PathBuf,
    space: Arc<dyn FreeSpace>,
) {
    let mut low_sent = false;
    let mut dead = false;
    for job in rx {
        let settle = |s: &mut Shared| {
            s.pending.pop_front();
            s.status.pending_bytes = s.status.pending_bytes.saturating_sub(job.bytes);
            s.status.pending_batches = s.status.pending_batches.saturating_sub(1);
        };
        if dead {
            settle(&mut lock(&shared));
            continue;
        }
        match sink.write(job.batch) {
            Ok(report) => {
                let ack = Ack {
                    seq: job.seq,
                    bytes: job.bytes,
                    end_time: job.end_time,
                    failed_patches: report.failed_patches,
                    patch_sync_failed: report.patch_sync_failed,
                };
                {
                    let mut s = lock(&shared);
                    settle(&mut s);
                    s.status.acked += 1;
                    s.status.durable_bytes += job.bytes as u64;
                    s.status.durable_end = s.status.durable_end.max(job.end_time);
                    s.status.failed_patches += report.failed_patches as u64;
                }
                let _ = events.send(RecEvent::Flushed(ack));
                if !low_sent
                    && let Ok(free) = space.free_bytes(&dir)
                    && free < LOW_DISK_BYTES
                {
                    low_sent = true;
                    lock(&shared).status.low_disk = true;
                    let _ = events.send(RecEvent::LowDisk { free });
                }
            }
            Err(e) => {
                dead = true;
                let durable_end = {
                    let mut s = lock(&shared);
                    settle(&mut s);
                    s.status.failed = Some(e.to_string());
                    s.status.durable_end
                };
                let _ = events.send(RecEvent::WriteFailed {
                    error: e.to_string(),
                    durable_end,
                });
            }
        }
    }
}

#[cfg(test)]
#[path = "recfile_tests.rs"]
mod tests;
