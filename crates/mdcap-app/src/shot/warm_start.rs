//! Starts the standby GPU after Ready and bounds every driver call made at the key.
//!
//! The sleeping child announces Ready before it touches the driver, so a slow or faulting
//! device never delays or kills the standby itself. The build runs on its own thread. At the
//! key the child uses it only if it already finished; otherwise the shot takes the rebuild path.
//!
//! A build that kills the process leaves its marker file behind. The file is held open while
//! the build runs, so a later child can tell a live builder (open, sharing violation) from a
//! dead one (closed). Any dead marker makes later children skip holding the GPU, which is the
//! same as `--low-memory`. Delete the `standby` folder in the library to try again.

use std::{
    fs::{self, File, OpenOptions},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const FILE_SHARE_DELETE: u32 = 4;
const PREFIX: &str = "gpu-start-";
const SUFFIX: &str = ".marker";

/// A standby GPU build running on its own thread.
pub(super) struct WarmStart<T> {
    rx: mpsc::Receiver<Result<T, String>>,
    abandoned: Arc<AtomicBool>,
    marker: Option<PathBuf>,
}

impl<T: Send + 'static> WarmStart<T> {
    /// Starts `build` on a background thread. With a marker folder, the build is recorded there
    /// until it returns.
    pub(super) fn spawn(
        markers: Option<&Path>,
        build: impl FnOnce(&AtomicBool) -> Result<T, String> + Send + 'static,
    ) -> Self {
        let held = markers.and_then(|dir| match create_marker(dir) {
            Ok(marker) => Some(marker),
            Err(error) => {
                eprintln!("Standby GPU marker: {error}");
                None
            }
        });
        let marker = held.as_ref().map(|(path, _)| path.clone());
        let abandoned = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&abandoned);
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let result = build(&flag);
            if let Some((path, file)) = held {
                drop(file);
                let _ = fs::remove_file(path);
            }
            let _ = tx.send(result);
        });
        Self {
            rx,
            abandoned,
            marker,
        }
    }

    /// The finished build, without waiting. An unfinished build is a reason for the rebuild path.
    pub(super) fn take(&self) -> Result<T, String> {
        match self.rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => Err("standby GPU still starting at the key".into()),
            Err(mpsc::TryRecvError::Disconnected) => Err("standby GPU builder stopped".into()),
        }
    }
}

impl<T> Drop for WarmStart<T> {
    fn drop(&mut self) {
        // A build nobody will use must not open duplications this process may need next.
        self.abandoned.store(true, Ordering::Release);
        // Leaving normally is not a driver fault. The builder shares delete access, so this
        // succeeds even while it still holds the marker.
        if let Some(marker) = &self.marker {
            let _ = fs::remove_file(marker);
        }
    }
}

fn create_marker(dir: &Path) -> std::io::Result<(PathBuf, File)> {
    fs::create_dir_all(dir)?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path = dir.join(format!("{PREFIX}{}-{nanos}{SUFFIX}", std::process::id()));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(FILE_SHARE_DELETE)
        .open(&path)?;
    Ok((path, file))
}

/// Whether an earlier standby child died while starting its GPU.
pub(super) fn failed_before(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        // A live builder holds its marker open, so only a dead one can be opened exclusively.
        name.starts_with(PREFIX)
            && name.ends_with(SUFFIX)
            && OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(entry.path())
                .is_ok()
    })
}

/// Sends Ready before any GPU work starts, so a slow or faulting driver never delays Ready.
pub(super) fn announce_then<W>(
    ready: impl FnOnce() -> std::io::Result<()>,
    start: impl FnOnce() -> W,
) -> std::io::Result<W> {
    ready()?;
    Ok(start())
}

/// Runs a driver call on a helper thread and stops waiting after `limit`. On timeout the helper
/// is told to stop at its next checkpoint and left to finish on its own.
pub(super) fn bounded<T: Send + 'static>(
    limit: Duration,
    work: impl FnOnce(&AtomicBool) -> T + Send + 'static,
) -> Result<T, String> {
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&cancel);
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(work(&flag));
    });
    rx.recv_timeout(limit).map_err(|error| {
        cancel.store(true, Ordering::Release);
        match error {
            mpsc::RecvTimeoutError::Timeout => format!("exceeded {} ms", limit.as_millis()),
            mpsc::RecvTimeoutError::Disconnected => "helper thread stopped".into(),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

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
        // A live builder is not a failure for the next child.
        assert!(!failed_before(&dir));
        drop(start);
        release.send(()).unwrap();
        assert!(seen.recv_timeout(Duration::from_secs(5)).unwrap());
        let deadline = Instant::now() + Duration::from_secs(5);
        while fs::read_dir(&dir).unwrap().next().is_some() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!failed_before(&dir));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    }

    #[test]
    fn a_finished_build_is_used_and_leaves_no_marker() {
        let dir = scratch("done");
        let start = WarmStart::spawn(Some(&dir), |_| Ok(7));
        let deadline = Instant::now() + Duration::from_secs(5);
        let value = loop {
            match start.take() {
                Ok(value) => break value,
                Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(2)),
                Err(error) => panic!("{error}"),
            }
        };
        assert_eq!(value, 7);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        assert!(!failed_before(&dir));
    }

    #[test]
    fn a_child_that_died_while_starting_degrades_later_children() {
        let dir = scratch("dead");
        // A process that dies closes its handle without removing the marker.
        let (path, file) = create_marker(&dir).unwrap();
        assert!(!failed_before(&dir));
        drop(file);
        assert!(path.is_file());
        assert!(failed_before(&dir));
        assert!(!failed_before(&dir.join("missing")));
    }

    #[test]
    fn a_hung_driver_call_is_abandoned_at_the_limit_and_told_to_stop() {
        let (tx, cancelled) = mpsc::channel();
        let began = Instant::now();
        let result = bounded(Duration::from_millis(30), move |cancel| {
            while !cancel.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(1));
            }
            tx.send(()).unwrap();
        });
        assert!(result.unwrap_err().contains("exceeded 30 ms"));
        assert!(began.elapsed() < Duration::from_millis(500));
        cancelled.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(bounded(Duration::from_secs(5), |_| 3), Ok(3));
    }
}
