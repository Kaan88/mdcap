//! Starts the standby GPU after Ready and bounds every driver call made at the key.
//!
//! The sleeping child announces Ready before it touches the driver, so a slow or faulting
//! device never delays or kills the standby itself. The build runs on its own thread. At the
//! key the child uses it only if it already finished; otherwise the shot takes the rebuild path.
//!
//! Two marker files record driver work in `<library>/standby`: `gpu-start-*` while the build
//! runs, and `gpu-held-*` from a finished build until the key's acquire returns. Each is held
//! open by its owner and removed when the work ends or the child exits normally. A process that
//! dies leaves its marker closed ("dead"). Dead markers of this version, younger than seven
//! days, count as faults. Two or more make later children skip holding the GPU (as with
//! `--low-memory`). Older dead markers are deleted, other versions' markers are ignored, and a
//! successful build deletes this version's dead markers, so the state recovers on its own.
//! `status.txt` in the same folder records the current state for the tray.

use std::{
    fs::{self, File, OpenOptions},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const FILE_SHARE_DELETE: u32 = 4;
const VERSION: &str = env!("CARGO_PKG_VERSION");
const KINDS: [&str; 2] = ["gpu-start-", "gpu-held-"];
const SUFFIX: &str = ".marker";
/// Dead markers older than this are deleted and no longer count.
const EXPIRY: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// Dead markers needed before later children stop holding the GPU.
const FAULTS_TO_DEGRADE: usize = 2;

/// Markers this process holds open, removed on a normal exit even if their owner is stuck.
static LIVE: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// A marker held open by this process. Dropping it removes the file.
#[derive(Debug)]
pub(super) struct Marker {
    path: PathBuf,
    file: Option<File>,
}

impl Marker {
    fn create(dir: &Path, kind: &str) -> std::io::Result<Self> {
        fs::create_dir_all(dir)?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = dir.join(format!(
            "{kind}v{VERSION}-{}-{nanos}{SUFFIX}",
            std::process::id()
        ));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(FILE_SHARE_DELETE)
            .open(&path)?;
        LIVE.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(path.clone());
        Ok(Self {
            path,
            file: Some(file),
        })
    }
}

impl Drop for Marker {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = fs::remove_file(&self.path);
        LIVE.lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|path| *path != self.path);
    }
}

/// Removes every marker this process still holds. Call on a normal exit: only a process that
/// dies may leave a marker behind.
pub(super) fn remove_live_markers() {
    remove_live_markers_where(|_| true);
}

fn remove_live_markers_where(matches: impl Fn(&Path) -> bool) {
    LIVE.lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|path| {
            if !matches(path) {
                return true;
            }
            // The owner shares delete access, so this succeeds while the file is still open.
            let _ = fs::remove_file(path);
            false
        });
}

/// The fault record found in the marker folder.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Assessment {
    /// Dead markers of this version younger than [`EXPIRY`].
    pub(super) faults: usize,
    pub(super) degraded: bool,
}

/// Counts dead markers of this version and deletes expired ones of any version.
pub(super) fn assess(dir: &Path, now: SystemTime) -> Assessment {
    let mut faults = 0;
    for (path, current, modified) in dead_markers(dir) {
        let age = modified.and_then(|m| now.duration_since(m).ok());
        if age.is_some_and(|age| age > EXPIRY) {
            let _ = fs::remove_file(&path);
        } else if current {
            faults += 1;
        }
    }
    Assessment {
        faults,
        degraded: faults >= FAULTS_TO_DEGRADE,
    }
}

/// Records the GPU hold state where the tray can read it.
pub(super) fn write_status(dir: &Path, assessment: &Assessment) {
    let state = if assessment.degraded {
        "degraded"
    } else {
        "on"
    };
    let text = format!(
        "gpu_hold={state}\nfaults={}\nversion={VERSION}\n",
        assessment.faults
    );
    if let Err(error) =
        fs::create_dir_all(dir).and_then(|()| fs::write(dir.join("status.txt"), text))
    {
        eprintln!("Standby GPU status: {error}");
    }
}

/// Deletes this version's dead markers after the driver worked again.
fn clear_faults(dir: &Path) {
    for (path, current, _) in dead_markers(dir) {
        if current {
            let _ = fs::remove_file(path);
        }
    }
    write_status(
        dir,
        &Assessment {
            faults: 0,
            degraded: false,
        },
    );
}

/// Markers no live process holds: (path, of this version, modified).
fn dead_markers(dir: &Path) -> Vec<(PathBuf, bool, Option<SystemTime>)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let kind = KINDS.iter().find(|kind| name.starts_with(**kind))?;
            if !name.ends_with(SUFFIX) {
                return None;
            }
            let current = name[kind.len()..].starts_with(&format!("v{VERSION}-"));
            // A live owner holds its marker open, so only a dead one can be opened exclusively.
            let probe = OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(entry.path())
                .ok()?;
            let modified = probe.metadata().and_then(|m| m.modified()).ok();
            drop(probe);
            Some((entry.path(), current, modified))
        })
        .collect()
}

type Built<T> = Result<(T, Option<Marker>), String>;

/// A standby GPU build running on its own thread.
pub(super) struct WarmStart<T> {
    rx: mpsc::Receiver<Built<T>>,
    abandoned: Arc<AtomicBool>,
}

impl<T: Send + 'static> WarmStart<T> {
    /// Starts `build` on a background thread. With a marker folder, the build is recorded there
    /// and a successful build hands back a `gpu-held` marker to keep until the key's acquire
    /// returns.
    pub(super) fn spawn(
        markers: Option<&Path>,
        build: impl FnOnce(&AtomicBool) -> Result<T, String> + Send + 'static,
    ) -> Self {
        let dir = markers.map(Path::to_path_buf);
        let abandoned = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&abandoned);
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let start = dir.as_deref().and_then(|dir| marker(dir, "gpu-start-"));
            let result = build(&flag).map(|value| {
                let held = dir.as_deref().and_then(|dir| {
                    let held = marker(dir, "gpu-held-");
                    clear_faults(dir);
                    held
                });
                (value, held)
            });
            drop(start);
            let _ = tx.send(result);
        });
        Self { rx, abandoned }
    }

    /// The finished build and its held marker, without waiting. An unfinished build is a reason
    /// for the rebuild path.
    pub(super) fn take(&self) -> Built<T> {
        match self.rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => Err("standby GPU still starting at the key".into()),
            Err(mpsc::TryRecvError::Disconnected) => Err("standby GPU builder stopped".into()),
        }
    }
}

fn marker(dir: &Path, kind: &str) -> Option<Marker> {
    Marker::create(dir, kind)
        .map_err(|error| eprintln!("Standby GPU marker: {error}"))
        .ok()
}

impl<T> Drop for WarmStart<T> {
    fn drop(&mut self) {
        // A build nobody will use must not open duplications this process may need next.
        self.abandoned.store(true, Ordering::Release);
    }
}

/// Sends Ready before any GPU work starts, so a slow or faulting driver never delays Ready.
pub(super) fn announce_then<W>(
    ready: impl FnOnce() -> std::io::Result<()>,
    start: impl FnOnce() -> W,
) -> std::io::Result<W> {
    ready()?;
    Ok(start())
}

/// Spawns the durable writer, then starts the held work. The held work must never run first.
pub(super) fn writer_then_held<W, H>(
    writer: impl FnOnce() -> W,
    held: impl FnOnce() -> H,
) -> (W, H) {
    let writer = writer();
    (writer, held())
}

/// A driver call running on a helper thread with a deadline fixed when it started.
pub(super) struct Bounded<T> {
    rx: mpsc::Receiver<T>,
    cancel: Arc<AtomicBool>,
    deadline: Instant,
    limit: Duration,
}

impl<T: Send + 'static> Bounded<T> {
    /// Starts `work` without waiting for it.
    pub(super) fn spawn(
        limit: Duration,
        work: impl FnOnce(&AtomicBool) -> T + Send + 'static,
    ) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(work(&flag));
        });
        Self {
            rx,
            cancel,
            deadline: Instant::now() + limit,
            limit,
        }
    }

    /// Waits until the deadline set at start. On timeout the helper is told to stop at its next
    /// checkpoint and left to finish on its own.
    pub(super) fn collect(self) -> Result<T, String> {
        self.rx
            .recv_timeout(self.deadline.saturating_duration_since(Instant::now()))
            .map_err(|error| {
                self.cancel.store(true, Ordering::Release);
                match error {
                    mpsc::RecvTimeoutError::Timeout => {
                        format!("exceeded {} ms", self.limit.as_millis())
                    }
                    mpsc::RecvTimeoutError::Disconnected => "helper thread stopped".into(),
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mdcap-warm-start-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// What a process that dies leaves: the marker closed but not removed.
    fn dead(dir: &Path, kind: &str) -> PathBuf {
        let mut marker = Marker::create(dir, kind).unwrap();
        drop(marker.file.take());
        let path = marker.path.clone();
        LIVE.lock().unwrap().retain(|p| *p != path);
        std::mem::forget(marker);
        path
    }

    fn markers(dir: &Path) -> usize {
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(SUFFIX))
            .count()
    }

    fn wait_for<T>(start: &WarmStart<T>) -> Built<T>
    where
        T: Send + 'static,
    {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match start.take() {
                Err(e) if e.contains("still starting") && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(2))
                }
                other => return other,
            }
        }
    }

    #[test]
    fn ready_is_sent_before_the_gpu_build_starts_and_a_failed_ready_starts_nothing() {
        let order = std::cell::RefCell::new(Vec::new());
        announce_then(
            || {
                order.borrow_mut().push("ready");
                Ok(())
            },
            || order.borrow_mut().push("warm"),
        )
        .unwrap();
        assert_eq!(*order.borrow(), ["ready", "warm"]);
        let started = std::cell::Cell::new(false);
        assert!(
            announce_then(|| Err(std::io::Error::other("pipe")), || started.set(true)).is_err()
        );
        assert!(!started.get());
    }

    #[test]
    fn the_held_work_starts_only_after_the_writer_and_does_not_wait() {
        let order = std::cell::RefCell::new(Vec::new());
        let began = Instant::now();
        let (_, pending) = writer_then_held(
            || order.borrow_mut().push("writer"),
            || {
                order.borrow_mut().push("held");
                // A hung driver call: starting it must not block the caller.
                Bounded::spawn(Duration::from_millis(40), |cancel| {
                    while !cancel.load(Ordering::Acquire) {
                        thread::sleep(Duration::from_millis(1));
                    }
                })
            },
        );
        assert_eq!(*order.borrow(), ["writer", "held"]);
        assert!(began.elapsed() < Duration::from_millis(30));
        let error = pending.collect().unwrap_err();
        assert!(error.contains("exceeded 40 ms"));
        assert!(began.elapsed() < Duration::from_millis(500));
        assert_eq!(
            Bounded::spawn(Duration::from_secs(5), |_| 3).collect(),
            Ok(3)
        );
    }

    #[test]
    fn an_unfinished_build_is_not_waited_for_and_is_abandoned() {
        let dir = scratch("pending");
        let (release, gate) = mpsc::channel::<()>();
        let (seen_tx, seen) = mpsc::channel();
        let start = WarmStart::spawn(Some(&dir), move |abandoned| {
            gate.recv().unwrap();
            seen_tx.send(abandoned.load(Ordering::Acquire)).unwrap();
            Ok(7)
        });
        let began = Instant::now();
        assert!(start.take().unwrap_err().contains("still starting"));
        assert!(began.elapsed() < Duration::from_millis(50));
        // A live builder is not a fault.
        assert_eq!(assess(&dir, SystemTime::now()).faults, 0);
        drop(start);
        release.send(()).unwrap();
        assert!(seen.recv_timeout(Duration::from_secs(5)).unwrap());
    }

    #[test]
    fn a_finished_build_hands_over_a_held_marker_until_the_acquire_returns() {
        let dir = scratch("done");
        let start = WarmStart::spawn(Some(&dir), |_| Ok(7));
        let (value, held) = wait_for(&start).unwrap();
        assert_eq!(value, 7);
        assert_eq!(markers(&dir), 1);
        assert_eq!(assess(&dir, SystemTime::now()).faults, 0);
        drop(held);
        assert_eq!(markers(&dir), 0);
        assert!(
            fs::read_to_string(dir.join("status.txt"))
                .unwrap()
                .contains("gpu_hold=on")
        );
    }

    #[test]
    fn two_dead_markers_degrade_and_a_successful_build_recovers() {
        let dir = scratch("dead");
        dead(&dir, "gpu-start-");
        let one = assess(&dir, SystemTime::now());
        assert_eq!((one.faults, one.degraded), (1, false));
        dead(&dir, "gpu-held-");
        let two = assess(&dir, SystemTime::now());
        assert_eq!((two.faults, two.degraded), (2, true));
        write_status(&dir, &two);
        assert!(
            fs::read_to_string(dir.join("status.txt"))
                .unwrap()
                .contains("gpu_hold=degraded")
        );
        // Another version's markers are ignored.
        fs::write(dir.join(format!("gpu-start-vX-1-1{SUFFIX}")), "").unwrap();
        assert_eq!(assess(&dir, SystemTime::now()).faults, 2);
        let start = WarmStart::spawn(Some(&dir), |_| Ok(()));
        let (_, held) = wait_for(&start).unwrap();
        drop(held);
        assert_eq!(
            assess(&dir, SystemTime::now()),
            Assessment {
                faults: 0,
                degraded: false
            }
        );
        // The other version's marker is left alone until it expires.
        assert_eq!(markers(&dir), 1);
    }

    #[test]
    fn dead_markers_expire_after_seven_days() {
        let dir = scratch("expire");
        dead(&dir, "gpu-start-");
        dead(&dir, "gpu-held-");
        let later = SystemTime::now() + EXPIRY + Duration::from_secs(60);
        assert_eq!(
            assess(&dir, later),
            Assessment {
                faults: 0,
                degraded: false
            }
        );
        assert_eq!(markers(&dir), 0);
    }

    #[test]
    fn a_normal_exit_removes_markers_whose_owner_is_stuck() {
        let dir = scratch("exit");
        let stuck = Marker::create(&dir, "gpu-held-").unwrap();
        remove_live_markers_where(|path| path.starts_with(&dir));
        assert_eq!(markers(&dir), 0);
        drop(stuck);
        assert_eq!(assess(&dir, SystemTime::now()).faults, 0);
    }
}
