//! Starts the standby GPU after Ready and bounds every driver call made at the key.
//!
//! The sleeping child announces Ready before it touches the driver, so a slow or faulting
//! device never delays or kills the standby itself. The build runs on its own thread. At the
//! key the child uses it only if it already finished; otherwise the shot takes the rebuild path.
//!
//! One marker records each attempt in `<library>/standby`, from GPU device creation through
//! acquisition and readback. It is held
//! open by its owner and removed when the work ends or the child exits normally. A process that
//! dies leaves its marker closed ("dead"). Dead markers of this version, younger than seven
//! days, count as faults. Two or more make later children skip holding the GPU (as with
//! `--low-memory`). Older dead markers are deleted, other versions' markers are ignored, and a
//! successful acquisition does not clear earlier faults. A degraded state clears when its faults
//! expire or the version changes.
//! `status.txt` in the same folder records the current state for the tray.

use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::windows::fs::{FileExt, OpenOptionsExt},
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
const FILE_SHARE_READ: u32 = 1;
const VERSION: &str = env!("CARGO_PKG_VERSION");
const KINDS: [&str; 2] = ["gpu-start-", "gpu-held-"];
const SUFFIX: &str = ".marker";
/// Dead markers older than this are deleted and no longer count.
const EXPIRY: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// Dead markers needed before later children stop holding the GPU.
const FAULTS_TO_DEGRADE: usize = 2;

/// Markers this process holds open, removed on a normal exit even if their owner is stuck.
static LIVE: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static EXITING: AtomicBool = AtomicBool::new(false);

/// A marker held open by this process. Dropping it removes the file.
#[derive(Debug)]
pub(super) struct Marker {
    path: PathBuf,
    file: Option<File>,
}

impl Marker {
    fn create(dir: &Path, kind: &str) -> std::io::Result<Self> {
        let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        if EXITING.load(Ordering::Acquire) {
            return Err(std::io::Error::other("standby is exiting"));
        }
        fs::create_dir_all(dir)?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = dir.join(format!(
            "{kind}v{VERSION}-{}-{nanos}{SUFFIX}",
            std::process::id()
        ));
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .share_mode(FILE_SHARE_DELETE | FILE_SHARE_READ)
            .open(&path)?;
        file.write_all(b"B")?;
        live.push(path.clone());
        Ok(Self {
            path,
            file: Some(file),
        })
    }

    pub(super) fn phase(&mut self, phase: &str) {
        if let Some(file) = &mut self.file {
            let byte = match phase {
                "" => b'I',
                "classify" => b'C',
                "acquire" => b'A',
                "read" => b'R',
                "release" => b'D',
                _ => b'B',
            };
            let result = file.seek_write(&[byte], 0).and_then(|n| {
                if n == 1 {
                    Ok(())
                } else {
                    Err(std::io::Error::other("short phase write"))
                }
            });
            if let Err(error) = result {
                eprintln!("Standby GPU marker phase: {error}");
            }
        }
    }
}

impl Drop for Marker {
    fn drop(&mut self) {
        retire_marker(&self.path, &mut self.file, || {});
        LIVE.lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|path| *path != self.path);
    }
}

fn retire_marker(path: &Path, file: &mut Option<File>, after_unlink: impl FnOnce()) {
    let _ = fs::remove_file(path);
    after_unlink();
    drop(file.take());
}

/// Removes every marker this process still holds. Call on a normal exit: only a process that
/// dies may leave a marker behind.
pub(super) fn remove_live_markers() {
    EXITING.store(true, Ordering::Release);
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
    for (path, current, old_enough, modified, idle) in dead_markers(dir) {
        let age = modified.and_then(|m| now.duration_since(m).ok());
        if old_enough && (idle || age.is_none()) || age.is_some_and(|age| age >= EXPIRY) {
            let _ = fs::remove_file(&path);
        } else if current && age.is_some() {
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
        "eligible"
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

/// Markers no live process holds: (path, of this version, modified).
fn dead_markers(dir: &Path) -> Vec<(PathBuf, bool, bool, Option<SystemTime>, bool)> {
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
            let stem = name[kind.len()..].strip_suffix(SUFFIX)?;
            let mut parts = stem.rsplitn(3, '-');
            let nanos = parts.next()?;
            let pid = parts.next()?;
            let version = parts.next()?;
            let current = version == format!("v{VERSION}")
                && pid.parse::<u32>().is_ok()
                && nanos.parse::<u128>().is_ok();
            let old_enough = pid.parse::<u32>().is_ok()
                && nanos.parse::<u128>().is_ok()
                && version_not_newer(version.strip_prefix('v')?);
            // A live owner holds its marker open, so only a dead one can be opened exclusively.
            let mut probe = OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(entry.path())
                .ok()?;
            let modified = probe.metadata().and_then(|m| m.modified()).ok();
            let mut phase = [0];
            let idle = match probe.read(&mut phase).ok() {
                Some(0) => true,
                Some(_) => phase[0] == b'I',
                None => false,
            };
            drop(probe);
            Some((entry.path(), current, old_enough, modified, idle))
        })
        .collect()
}

fn version_not_newer(version: &str) -> bool {
    fn parts(version: &str) -> Option<([u64; 3], Option<&str>)> {
        let version = version.split('+').next()?;
        let (core, pre) = version
            .split_once('-')
            .map_or((version, None), |(a, b)| (a, Some(b)));
        let mut numbers = core.split('.');
        let parts = [
            numbers.next()?.parse().ok()?,
            numbers.next()?.parse().ok()?,
            numbers.next()?.parse().ok()?,
        ];
        if numbers.next().is_some() {
            return None;
        }
        Some((parts, pre))
    }
    let (Some((found, found_pre)), Some((current, current_pre))) = (parts(version), parts(VERSION))
    else {
        return false;
    };
    found < current
        || found == current
            && match (found_pre, current_pre) {
                (None, Some(_)) => false,
                (Some(a), Some(b)) => {
                    use std::cmp::Ordering;
                    let mut a = a.split('.');
                    let mut b = b.split('.');
                    loop {
                        match (a.next(), b.next()) {
                            (None, _) => break true,
                            (Some(_), None) => break false,
                            (Some(x), Some(y)) => {
                                let order = match (x.parse::<u64>(), y.parse::<u64>()) {
                                    (Ok(x), Ok(y)) => x.cmp(&y),
                                    (Ok(_), Err(_)) => Ordering::Less,
                                    (Err(_), Ok(_)) => Ordering::Greater,
                                    (Err(_), Err(_)) => x.cmp(y),
                                };
                                if order != Ordering::Equal {
                                    break order == Ordering::Less;
                                }
                            }
                        }
                    }
                }
                _ => true,
            }
}

type Built<T> = Result<(T, Option<Marker>), String>;

/// A standby GPU build running on its own thread.
pub(super) struct WarmStart<T> {
    rx: mpsc::Receiver<Built<T>>,
    abandoned: Arc<AtomicBool>,
}

impl<T: Send + 'static> WarmStart<T> {
    /// Starts a simulated build on a background thread for the marker tests.
    #[cfg(test)]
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
            let result = build(&flag).map(|value| (value, start));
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

type Task<T> = Box<dyn FnOnce(T, Option<Marker>) + Send>;

/// A handle to a value whose destruction stays on its builder thread.
pub(super) struct Background<T> {
    task: mpsc::Sender<Task<T>>,
}

impl<T> Background<T> {
    pub(super) fn run(
        self,
        work: impl FnOnce(T, Option<Marker>) + Send + 'static,
    ) -> Result<(), String> {
        self.task
            .send(Box::new(work))
            .map_err(|_| "standby GPU worker stopped".into())
    }
}

impl<T: Send + 'static> WarmStart<Option<Background<T>>> {
    /// Classifies before creating a crash marker, then assesses and builds on this worker.
    /// `build` names each native step it takes (`acquire`, `read`, `release`, `build`) through
    /// its phase callback before taking it, so a crash there is counted like one at the key.
    pub(super) fn spawn_classified(
        markers: Option<&Path>,
        classify: impl FnOnce() -> Result<bool, String> + Send + 'static,
        build: impl FnOnce(&AtomicBool, &mut dyn FnMut(&str)) -> Result<Option<T>, String>
        + Send
        + 'static,
    ) -> Self {
        let dir = markers.map(Path::to_path_buf);
        let abandoned = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&abandoned);
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let result = (|| {
                if let Some(dir) = &dir {
                    let assessment = assess(dir, SystemTime::now());
                    write_status(dir, &assessment);
                    if assessment.degraded {
                        return Err(format!("degraded: {} recent GPU faults", assessment.faults));
                    }
                }
                if flag.load(Ordering::Acquire) {
                    return Err("standby GPU build abandoned".into());
                }
                let mut marker = dir.as_deref().and_then(|dir| marker(dir, "gpu-start-"));
                if let Some(marker) = &mut marker {
                    marker.phase("classify");
                }
                if !classify()? {
                    if let Some(marker) = &mut marker {
                        marker.phase("release");
                    }
                    drop(marker);
                    return Ok(Some((None, None)));
                }
                if let Some(marker) = &mut marker {
                    marker.phase("build");
                }
                let built = build(&flag, &mut |phase| {
                    if let Some(marker) = &mut marker {
                        marker.phase(phase);
                    }
                })?;
                let Some(value) = built else {
                    drop(marker);
                    return Ok(Some((None, None)));
                };
                if let Some(marker) = &mut marker {
                    marker.phase("");
                }
                let (send_task, task) = mpsc::channel::<Task<T>>();
                if tx
                    .send(Ok((Some(Background { task: send_task }), None)))
                    .is_ok()
                {
                    match task.recv() {
                        Ok(task) => task(value, marker),
                        Err(_) => {
                            if let Some(marker) = &mut marker {
                                marker.phase("release");
                            }
                            drop(value);
                            drop(marker);
                        }
                    }
                } else {
                    if let Some(marker) = &mut marker {
                        marker.phase("release");
                    }
                    drop(value);
                    drop(marker);
                }
                Ok(None)
            })();
            if let Some(result) = result.transpose() {
                let _ = tx.send(result);
            }
        });
        Self { rx, abandoned }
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

/// Deliver a result before performing marker filesystem cleanup on the worker.
pub(super) fn send_then<T>(sender: mpsc::Sender<T>, value: T, cleanup: impl FnOnce()) {
    let _ = sender.send(value);
    cleanup();
}

pub(super) fn failed_attempt<T>(sender: mpsc::Sender<T>, value: T, marker: &mut Option<Marker>) {
    let _ = sender.send(value);
    if let Some(marker) = marker {
        marker.phase("");
    }
}

type LateResult<T> = mpsc::Receiver<(Instant, T)>;
type CollectError<T> = (String, Option<LateResult<T>>);

/// A driver call running on a helper thread with a deadline fixed when it started.
pub(super) struct Bounded<T> {
    rx: LateResult<T>,
    cancel: Arc<AtomicBool>,
    deadline: Instant,
    limit: Duration,
}

impl<T: Send + 'static> Bounded<T> {
    /// Starts `work` without waiting for it.
    pub(super) fn spawn(
        limit: Duration,
        work: impl FnOnce(Arc<AtomicBool>) -> T + Send + 'static,
    ) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let (tx, rx) = mpsc::channel();
        let deadline = Instant::now() + limit;
        thread::spawn(move || {
            let result = work(flag);
            let _ = tx.send((Instant::now(), result));
        });
        Self {
            rx,
            cancel,
            deadline,
            limit,
        }
    }

    /// Waits until the deadline set at start. On timeout the helper is told to stop at its next
    /// checkpoint and left to finish on its own.
    #[cfg(test)]
    pub(super) fn collect(self) -> Result<T, String> {
        self.collect_keep().map_err(|(reason, _)| reason)
    }

    /// Keeps the channel after a timeout so the caller can observe when the driver returns.
    pub(super) fn collect_keep(self) -> Result<T, CollectError<T>> {
        let received = self
            .rx
            .recv_timeout(self.deadline.saturating_duration_since(Instant::now()));
        let (completed, value) = match received {
            Ok(value) => value,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.cancel.store(true, Ordering::Release);
                return Err((
                    format!("exceeded {} ms", self.limit.as_millis()),
                    Some(self.rx),
                ));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(("helper thread stopped".into(), None));
            }
        };
        if completed > self.deadline {
            self.cancel.store(true, Ordering::Release);
            return Err((format!("exceeded {} ms", self.limit.as_millis()), None));
        }
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);
    impl std::ops::Deref for Scratch {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            for _ in 0..50 {
                match fs::remove_dir_all(&self.0) {
                    Ok(()) => return,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
                    Err(_) => thread::sleep(Duration::from_millis(10)),
                }
            }
        }
    }
    fn scratch(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!(
            "mdcap-warm-start-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    #[test]
    fn scratch_directories_are_removed_when_the_fixture_ends() {
        let path = {
            let dir = scratch("cleanup");
            dir.to_path_buf()
        };
        assert!(!path.exists());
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

    #[test]
    fn idle_deaths_do_not_degrade_but_driver_phase_deaths_do() {
        let dir = scratch("idle-vs-active");
        for _ in 0..2 {
            let path = dead(&dir, "gpu-start-");
            fs::write(path, b"").unwrap();
        }
        assert!(!assess(&dir, SystemTime::now()).degraded);
        for phase in [b"build".as_slice(), b"acquire".as_slice()] {
            let path = dead(&dir, "gpu-start-");
            fs::write(path, phase).unwrap();
        }
        assert!(assess(&dir, SystemTime::now()).degraded);
    }

    #[test]
    fn classified_worker_transitions_build_idle_acquire_and_read() {
        fn phase(dir: &Path) -> u8 {
            let path = fs::read_dir(dir)
                .unwrap()
                .flatten()
                .map(|entry| entry.path())
                .find(|path| {
                    path.extension()
                        .is_some_and(|extension| extension == "marker")
                })
                .unwrap();
            let file = OpenOptions::new()
                .read(true)
                .share_mode(7)
                .open(path)
                .unwrap();
            let mut byte = [0];
            assert_eq!(file.seek_read(&mut byte, 0).unwrap(), 1);
            byte[0]
        }
        let dir = scratch("phases");
        let path = dir.to_path_buf();
        let (built, seen_build) = mpsc::channel();
        let (resume, gate) = mpsc::channel();
        let start = WarmStart::<Option<Background<()>>>::spawn_classified(
            Some(&dir),
            || Ok(true),
            move |_, report: &mut dyn FnMut(&str)| {
                built.send(phase(&path)).unwrap();
                // The standby start's image copy names its native steps like the key does.
                for step in ["acquire", "release", "acquire", "read", "release", "build"] {
                    gate.recv().unwrap();
                    report(step);
                    built.send(phase(&path)).unwrap();
                }
                gate.recv().unwrap();
                Ok(Some(()))
            },
        );
        for expected in *b"BADARDB" {
            assert_eq!(
                seen_build.recv_timeout(Duration::from_secs(2)).unwrap(),
                expected
            );
            resume.send(()).unwrap();
        }
        let (handle, _) = wait_for(&start).unwrap();
        assert_eq!(phase(&dir), b'I');
        let (states, receive) = mpsc::channel();
        let path = dir.to_path_buf();
        handle
            .unwrap()
            .run(move |(), mut marker| {
                let marker = marker.as_mut().unwrap();
                marker.phase("acquire");
                states.send(phase(&path)).unwrap();
                marker.phase("read");
                states.send(phase(&path)).unwrap();
                marker.phase("");
                states.send(phase(&path)).unwrap();
            })
            .unwrap();
        assert_eq!(receive.recv_timeout(Duration::from_secs(2)).unwrap(), b'A');
        assert_eq!(receive.recv_timeout(Duration::from_secs(2)).unwrap(), b'R');
        assert_eq!(receive.recv_timeout(Duration::from_secs(2)).unwrap(), b'I');
    }

    #[test]
    fn result_is_delivered_before_slow_marker_cleanup() {
        let (send, receive) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let worker = thread::spawn(move || {
            send_then(send, 7, || {
                gate.recv().unwrap();
            })
        });
        assert_eq!(receive.recv_timeout(Duration::from_millis(200)).unwrap(), 7);
        release.send(()).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn marker_is_unlinked_before_its_exclusive_handle_is_closed() {
        let dir = scratch("unlink-order");
        let mut marker = Marker::create(&dir, "gpu-start-").unwrap();
        let path = marker.path.clone();
        retire_marker(&path, &mut marker.file, || {
            assert!(
                OpenOptions::new()
                    .read(true)
                    .share_mode(0)
                    .open(&path)
                    .is_err()
            );
        });
        drop(marker);
        assert!(!path.exists());
    }

    #[test]
    fn empty_builder_error_is_not_a_completion_sentinel() {
        let start = WarmStart::<Option<Background<()>>>::spawn_classified(
            None,
            || Ok(true),
            |_, _| Err(String::new()),
        );
        assert_eq!(wait_for(&start).err().unwrap(), "");
    }

    #[test]
    fn future_current_version_marker_is_removed() {
        let dir = scratch("future");
        let path = dead(&dir, "gpu-start-");
        let file = OpenOptions::new().write(true).open(&path).unwrap();
        file.set_times(
            fs::FileTimes::new().set_modified(SystemTime::now() + Duration::from_secs(60)),
        )
        .unwrap();
        drop(file);
        assert_eq!(assess(&dir, SystemTime::now()).faults, 0);
        assert!(!path.exists());
    }

    #[test]
    fn future_prerelease_marker_is_removed_but_newer_version_is_preserved() {
        let dir = scratch("future-version");
        let core = VERSION.split(['-', '+']).next().unwrap();
        let old = dir.join(format!("gpu-start-v{core}-0-1-2{SUFFIX}"));
        let newer = dir.join(format!("gpu-start-v999.0.0-1-2{SUFFIX}"));
        for path in [&old, &newer] {
            fs::write(path, b"build").unwrap();
            let file = OpenOptions::new().write(true).open(path).unwrap();
            file.set_times(
                fs::FileTimes::new().set_modified(SystemTime::now() + Duration::from_secs(60)),
            )
            .unwrap();
        }
        assess(&dir, SystemTime::now());
        assert!(!old.exists());
        assert!(newer.exists());
    }

    #[test]
    fn no_frame_does_not_clear_a_previous_acquisition_fault() {
        let dir = scratch("no-frame");
        dead(&dir, "gpu-start-");
        let mut active = Some(Marker::create(&dir, "gpu-start-").unwrap());
        active.as_mut().unwrap().phase("acquire");
        let (send, receive) = mpsc::channel();
        failed_attempt(send, "no-frame", &mut active);
        assert_eq!(receive.recv().unwrap(), "no-frame");
        drop(active);
        assert_eq!(assess(&dir, SystemTime::now()).faults, 1);
    }

    #[test]
    fn success_between_two_crashes_does_not_erase_fault_history() {
        let dir = scratch("intermittent");
        dead(&dir, "gpu-start-");
        let mut marker = Marker::create(&dir, "gpu-start-").unwrap();
        marker.phase("read");
        marker.phase("");
        drop(marker);
        dead(&dir, "gpu-start-");
        assert!(assess(&dir, SystemTime::now()).degraded);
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
    fn queued_completion_after_deadline_is_rejected() {
        let job = Bounded::spawn(Duration::from_millis(10), |_| {
            thread::sleep(Duration::from_millis(30));
            7
        });
        thread::sleep(Duration::from_millis(60));
        assert!(job.collect().unwrap_err().contains("exceeded"));
    }

    #[test]
    fn timeout_keeps_completion_receiver_and_disconnect_is_not_timeout() {
        let (release, gate) = mpsc::channel();
        let job = Bounded::spawn(Duration::from_millis(10), move |_| {
            gate.recv().unwrap();
            42
        });
        let (reason, late) = job.collect_keep().unwrap_err();
        assert!(reason.contains("exceeded"));
        release.send(()).unwrap();
        assert_eq!(
            late.unwrap()
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .1,
            42
        );
        let stopped = Bounded::<()>::spawn(Duration::from_secs(1), |_| panic!("stopped"));
        assert_eq!(
            stopped.collect_keep().unwrap_err().0,
            "helper thread stopped"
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
    }

    #[test]
    fn two_dead_markers_degrade_until_they_expire() {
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
        assert_eq!(assess(&dir, SystemTime::now()).faults, 2);
        drop(held);
        assert_eq!(
            assess(&dir, SystemTime::now()),
            Assessment {
                faults: 2,
                degraded: true
            }
        );
        // The other version's marker is left alone until it expires.
        assert_eq!(markers(&dir), 3);
    }

    #[test]
    fn sdr_classification_creates_no_marker_or_build() {
        let dir = scratch("sdr");
        let start = WarmStart::<Option<Background<()>>>::spawn_classified(
            Some(&dir),
            || Ok(false),
            |_, _| panic!("SDR must not build GPU resources"),
        );
        assert!(wait_for(&start).unwrap().0.is_none());
        assert_eq!(markers(&dir), 0);
    }

    #[test]
    fn classification_is_recorded_and_sdr_does_not_retain_the_marker() {
        let dir = scratch("classify");
        let path = dir.to_path_buf();
        let (send, receive) = mpsc::channel();
        let start = WarmStart::<Option<Background<()>>>::spawn_classified(
            Some(&dir),
            move || {
                let marker = fs::read_dir(&path)
                    .unwrap()
                    .flatten()
                    .map(|e| e.path())
                    .find(|path| {
                        path.extension()
                            .is_some_and(|extension| extension == "marker")
                    })
                    .unwrap();
                let file = OpenOptions::new()
                    .read(true)
                    .share_mode(7)
                    .open(marker)
                    .unwrap();
                let mut phase = [0];
                file.seek_read(&mut phase, 0).unwrap();
                send.send(phase[0]).unwrap();
                Ok(false)
            },
            |_, _| panic!("SDR must not build"),
        );
        assert_eq!(receive.recv_timeout(Duration::from_secs(2)).unwrap(), b'C');
        assert!(wait_for(&start).unwrap().0.is_none());
        assert_eq!(markers(&dir), 0);
    }

    #[test]
    fn abandoned_native_value_is_destroyed_on_the_builder_thread() {
        struct Native(mpsc::Sender<thread::ThreadId>);
        impl Drop for Native {
            fn drop(&mut self) {
                let _ = self.0.send(thread::current().id());
            }
        }
        let caller = thread::current().id();
        let (send, receive) = mpsc::channel();
        let start = WarmStart::<Option<Background<Native>>>::spawn_classified(
            None,
            || Ok(true),
            move |_, _| Ok(Some(Native(send))),
        );
        let (value, _) = wait_for(&start).unwrap();
        drop(value);
        assert_ne!(
            receive.recv_timeout(Duration::from_secs(5)).unwrap(),
            caller
        );
    }

    #[test]
    fn abandoned_native_value_is_destroyed_in_release_phase() {
        struct Native(PathBuf, mpsc::Sender<u8>);
        impl Drop for Native {
            fn drop(&mut self) {
                let path = fs::read_dir(&self.0)
                    .unwrap()
                    .flatten()
                    .map(|e| e.path())
                    .find(|path| path.extension().is_some_and(|e| e == "marker"))
                    .unwrap();
                let file = OpenOptions::new()
                    .read(true)
                    .share_mode(7)
                    .open(path)
                    .unwrap();
                let mut phase = [0];
                file.seek_read(&mut phase, 0).unwrap();
                let _ = self.1.send(phase[0]);
            }
        }
        let dir = scratch("release");
        let path = dir.to_path_buf();
        let (send, receive) = mpsc::channel();
        let start = WarmStart::<Option<Background<Native>>>::spawn_classified(
            Some(&dir),
            || Ok(true),
            move |_, _| Ok(Some(Native(path, send))),
        );
        let (value, _) = wait_for(&start).unwrap();
        drop(value);
        assert_eq!(receive.recv_timeout(Duration::from_secs(2)).unwrap(), b'D');
    }

    #[test]
    fn classified_build_keeps_one_marker_and_respects_degraded_gate() {
        let dir = scratch("classified");
        let start = WarmStart::<Option<Background<()>>>::spawn_classified(
            Some(&dir),
            || Ok(true),
            |_, _| Ok(Some(())),
        );
        let (handle, marker) = wait_for(&start).unwrap();
        assert!(marker.is_none());
        assert_eq!(markers(&dir), 1);
        drop(handle);
        let deadline = Instant::now() + Duration::from_secs(5);
        while markers(&dir) != 0 && Instant::now() < deadline {
            thread::yield_now();
        }
        assert_eq!(markers(&dir), 0);
        dead(&dir, "gpu-start-");
        dead(&dir, "gpu-held-");
        let start = WarmStart::<Option<Background<()>>>::spawn_classified(
            Some(&dir),
            || Ok(true),
            |_, _| panic!("degraded build must not run"),
        );
        assert!(wait_for(&start).err().unwrap().contains("degraded"));
    }

    #[test]
    fn prerelease_and_stable_markers_do_not_match_each_other() {
        let dir = scratch("version");
        let version = VERSION.split('+').next().unwrap();
        let other_version = match version.split_once('-') {
            Some((core, _)) => core.to_owned(),
            None => format!("{version}-beta"),
        };
        fs::write(
            dir.join(format!("gpu-start-v{other_version}-1-2{SUFFIX}")),
            b"B",
        )
        .unwrap();
        assert_eq!(assess(&dir, SystemTime::now()).faults, 0);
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
        remove_live_markers_where(|path| path.starts_with(&*dir));
        assert_eq!(markers(&dir), 0);
        drop(stuck);
        assert_eq!(assess(&dir, SystemTime::now()).faults, 0);
    }
}
