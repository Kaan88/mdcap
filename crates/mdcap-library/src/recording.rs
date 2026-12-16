//! The start transaction of a recording (plan step R1).
//!
//! After the recorder accepts a start it calls [`start_recording`], which publishes in this
//! order, each step flushed before the next:
//!
//! 1. the id, allocated under the journal lock from the same high-water mark as screenshots;
//! 2. the typed marker `tmp/<id>.recording`, naming the folder and held locked as the
//!    recorder's lease for as long as the recording runs;
//! 3. the folder and its `meta.txt` (`kind=recording`);
//! 4. the journal line `created` with kind `recording`.
//!
//! It does not create `clip.part.mp4`: the fragment writer does (R2). Arming and cancelling
//! before Accept write nothing, so they never call this. Screenshot recovery only looks at
//! `.pending` and `.quarantine` markers. Finishing and recovery (R3a, R3b) retire the
//! recording marker. An empty take stopped by the recorder is retired by
//! [`discard_empty_recording`] after a durable tombstone.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use mdcap_model::{
    geom::Rect,
    ids::CaptureId,
    journal::{self, CaptureKind, Record},
    names::Fields,
};

use crate::{
    Reservation, append, journal as read_journal, journal_tail, open_journal_lock, provenance,
    rect_text, reserve, reserved_path, sync_capture_dirs,
};

#[path = "record_discard.rs"]
mod discard;
pub(crate) use discard::{
    DiscardReplay, Step as DiscardStep, recording_discard_id, recover_revoked_discard,
    resume_recording_discard_with,
};
pub(crate) fn discard_pending(root: &Path, id: CaptureId) -> io::Result<bool> {
    discard::intent_path(root, id).try_exists()
}

pub(crate) fn discard_export_revocation(root: &Path, id: CaptureId) -> PathBuf {
    root.join("tmp").join(format!("{id}.recording-no-export"))
}
pub use discard::{
    discard_empty_recording, discard_recording, request_recording_discard, resume_recording_discard,
};
pub(crate) use discard::{intent_path as discard_intent_path, remove_owned};

/// The extension of a recording's marker in `tmp`.
pub(crate) const MARKER_EXTENSION: &str = "recording";

/// The name of the fragmented file while it is being written (created by R2, not here).
pub const PART_FILE: &str = "clip.part.mp4";
pub(crate) const RESERVATION_LOCK_WAIT: Duration = Duration::from_secs(5);

/// What the recorder knows when a start is accepted.
pub struct RecordingStart<'a> {
    /// Unix timestamp in milliseconds.
    pub time_ms: u64,
    /// Local date and time, source program and title.
    pub fields: Fields,
    /// The recorded area in desktop device pixels (a window's or display's bounds for those).
    pub region: Rect,
    /// How the frames are taken, for the journal, e.g. `wgc`.
    pub source: &'a str,
    /// Further `key=value` lines for `meta.txt` (codec, rates, sound); each ends with `\n`.
    pub extra_meta: &'a str,
}

/// A recording whose marker, folder, metadata and journal line are all durable.
///
/// The marker stays exclusively locked while this value or its file worker holds the lease.
/// Keep this value through finish so recovery cannot claim the recording during publication.
/// If the worker outlives finish, it keeps the lease until it exits. Dropping this value
/// or calling [`release`] leaves the marker for finishing or recovery to remove.
///
/// [`release`]: StartedRecording::release
pub struct StartedRecording {
    /// The id, also the end of the folder name.
    pub id: CaptureId,
    /// The capture folder.
    pub directory: PathBuf,
    /// `tmp/<id>.recording`.
    pub marker: PathBuf,
    lease: Arc<File>,
    owned: Mutex<BTreeMap<&'static str, OwnedFile>>,
    unverified_media: AtomicBool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OwnedFile(pub u64, pub u128, pub u128);

impl OwnedFile {
    pub(crate) fn of(file: &File) -> io::Result<Self> {
        let (volume, id) = crate::verified_rewrite::file_identity(file)?;
        let created = file
            .metadata()?
            .created()?
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(io::Error::other)?;
        Ok(Self(volume, id, created.as_nanos()))
    }
}

pub(crate) fn write_owned(path: &Path, bytes: &[u8]) -> io::Result<Option<OwnedFile>> {
    let directory = path.parent().expect("recording file has a parent");
    let (temp, mut file) = crate::create_sibling_temp(directory, false, &crate::NEXT_TEMP)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        crate::publish(&temp, path, false)?;
        // The open handle still names this file after publishing, even on volumes
        // that assign a different ID at its new name.
        let owned = OwnedFile::of(&file).ok();
        #[cfg(not(windows))]
        crate::remove(&temp)?;
        Ok(owned)
    })();
    if result.is_err() {
        let _ = crate::remove(&temp);
    }
    result
}

impl StartedRecording {
    pub(crate) fn has_unverified_media(&self) -> bool {
        self.unverified_media.load(Ordering::Relaxed)
    }

    pub(crate) fn register_media(&self, name: &'static str, identity: Option<OwnedFile>) {
        if let Some(identity) = identity {
            self.register(name, identity);
        } else {
            self.unverified_media.store(true, Ordering::Relaxed);
        }
    }

    pub(crate) fn register(&self, name: &'static str, file: OwnedFile) {
        self.owned
            .lock()
            .expect("recording inventory lock")
            .insert(name, file);
    }

    pub(crate) fn identity(&self, name: &str) -> Option<OwnedFile> {
        self.owned
            .lock()
            .expect("recording inventory lock")
            .get(name)
            .copied()
    }

    /// Where the fragment writer creates the part file.
    pub fn part_path(&self) -> PathBuf {
        self.directory.join(PART_FILE)
    }

    /// Gives up the recorder's share of the lease. The file worker keeps its share until exit.
    pub fn release(self) {
        drop(self.lease);
    }

    pub(crate) fn worker_lease(&self) -> Arc<File> {
        Arc::clone(&self.lease)
    }

    pub(crate) fn owns_lease_alone(&self) -> bool {
        Arc::strong_count(&self.lease) == 1
    }

    /// Whether a full discard intent has been saved.
    pub fn discard_requested(&self, root: &Path) -> io::Result<bool> {
        discard::intent_path(root, self.id).try_exists()
    }

    /// Whether the worker has saved a confirmed discard for startup recovery.
    pub fn discard_revoked(&self, root: &Path) -> io::Result<bool> {
        discard_export_revocation(root, self.id).try_exists()
    }

    /// Removes the marker and syncs its directory while holding the lease. The journal lock
    /// keeps a recovery claim from opening the marker just before it is unlinked and claiming
    /// it after the lease is dropped. If interrupted after journaling, R3b must remove any
    /// remaining part before retiring the marker when both `Finished` and `clip.mp4` exist.
    pub(crate) fn retire(self, root: &Path) -> io::Result<()> {
        self.retire_with(root, crate::sync_dir)
    }

    /// Releases the lease after a successful `finish_active_recording`.
    pub fn retire_published(self, root: &Path) -> io::Result<()> {
        if !self.owns_lease_alone()
            || !self.directory.join(crate::CLIP_FILE).is_file()
            || self.part_path().try_exists()?
            || self.discard_requested(root)?
        {
            return Err(io::Error::other(
                "The recording publication has not settled",
            ));
        }
        let _journal = lock_reservation(root, Instant::now() + RESERVATION_LOCK_WAIT)?;
        retire_marker(&self.marker, crate::sync_dir)
    }

    fn retire_with(
        self,
        root: &Path,
        sync_dir: impl FnOnce(&Path) -> io::Result<()>,
    ) -> io::Result<()> {
        let _journal = lock_reservation(root, Instant::now() + RESERVATION_LOCK_WAIT)?;
        retire_marker(&self.marker, sync_dir)?;
        drop(self.lease);
        Ok(())
    }
}

/// The caller holds the marker lease and the journal lock through the directory sync.
pub(crate) fn retire_marker(
    marker: &Path,
    sync_dir: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    crate::remove(marker)?;
    if let Some(tmp) = marker.parent() {
        sync_dir(tmp)?;
    }
    Ok(())
}

/// The caller holds the journal lock.
pub(crate) fn append_deleted(root: &Path, id: CaptureId) -> io::Result<()> {
    let (mut file, tail) = journal_tail(root)?;
    append(&mut file, &tail, [Record::Deleted { id, extra: vec![] }])
}

/// Removes a known-empty part and reaps its directory when it contains only metadata.
pub(crate) fn reap_empty_directory(directory: &Path, has_empty_part: bool) -> io::Result<bool> {
    if has_empty_part {
        crate::remove(&directory.join(PART_FILE))?;
        crate::sync_dir(directory)?;
    }
    for entry in fs::read_dir(directory)? {
        if entry?.file_name() != "meta.txt" {
            return Ok(false);
        }
    }
    let meta = directory.join(crate::owned::META);
    match fs::symlink_metadata(&meta) {
        Ok(info) if info.is_file() && !crate::is_reparse_point(&info) => crate::remove(&meta)?,
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    fs::remove_dir(directory)?;
    if let Some(day) = directory.parent() {
        crate::sync_dir(day)?;
    }
    Ok(true)
}

/// Keys this module writes itself; `extra_meta` may not repeat them.
const RESERVED_KEYS: [&str; 7] = [
    "id",
    "time_ms",
    "kind",
    "region",
    "source_kind",
    "source",
    "title",
];

fn check_extra_meta(extra: &str) -> io::Result<()> {
    let bad = |why: &str| io::Error::new(io::ErrorKind::InvalidInput, format!("extra_meta: {why}"));
    if extra.is_empty() {
        return Ok(());
    }
    if !extra.ends_with('\n') || extra.contains(['\r', '\0']) {
        return Err(bad("lines must end with a line feed and hold no CR or NUL"));
    }
    for line in extra.lines() {
        let Some((key, _)) = line.split_once('=') else {
            return Err(bad("every line must be key=value"));
        };
        if key.is_empty() || RESERVED_KEYS.contains(&key) {
            return Err(bad("empty or reserved key"));
        }
    }
    Ok(())
}

/// The publication points of the start transaction, for crash tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    HighWater,
    Marker,
    Directory,
    Metadata,
    Flushed,
    Journal,
}

/// Runs the start transaction. See the module notes for the order.
pub fn start_recording(root: &Path, start: &RecordingStart<'_>) -> io::Result<StartedRecording> {
    start_with(root, start, |_| Ok(()))
}

pub(crate) fn start_with(
    root: &Path,
    start: &RecordingStart<'_>,
    checkpoint: impl Fn(Step) -> io::Result<()>,
) -> io::Result<StartedRecording> {
    check_extra_meta(start.extra_meta)?;
    if start.region.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "A recording needs a non-empty region",
        ));
    }
    fs::create_dir_all(root)?;
    let f = &start.fields;
    let day = root
        .join(format!("{:04}", f.year))
        .join(format!("{:02}", f.month))
        .join(format!("{:02}", f.day));
    fs::create_dir_all(&day)?;
    let deadline = deadline_now() + RESERVATION_LOCK_WAIT;
    let Reservation {
        id,
        directory,
        marker,
        file: lease,
    } = {
        let _lock = lock_reservation(root, deadline)?;
        reserve(root, &day, start.time_ms, f, MARKER_EXTENSION, || {
            checkpoint(Step::HighWater)
        })?
    };
    checkpoint(Step::Marker)?;
    fs::create_dir(&directory)?;
    checkpoint(Step::Directory)?;
    let meta = format!(
        "id={}\ntime_ms={}\nkind=recording\nregion={}\nsource_kind={}\n{}{}",
        id.to_text(),
        start.time_ms,
        rect_text(start.region),
        crate::clean(start.source),
        provenance(&f.app, &f.title, None),
        start.extra_meta
    );
    let meta = write_owned(&directory.join(crate::owned::META), meta.as_bytes())?;
    checkpoint(Step::Metadata)?;
    sync_capture_dirs(root, &directory)?;
    checkpoint(Step::Flushed)?;
    {
        let _lock = lock_reservation(root, deadline)?;
        let (mut file, tail) = journal_tail(root)?;
        append(
            &mut file,
            &tail,
            [Record::Created {
                id,
                time_ms: start.time_ms,
                kind: CaptureKind::Recording,
                width: start.region.w as u32,
                height: start.region.h as u32,
                app: f.app.clone(),
                title: f.title.clone(),
                taken: start.source.into(),
                extra: vec![],
            }],
        )?;
    }
    checkpoint(Step::Journal)?;
    Ok(StartedRecording {
        id,
        directory,
        marker,
        lease: Arc::new(lease),
        owned: Mutex::new(meta.map(|file| ("meta.txt", file)).into_iter().collect()),
        unverified_media: AtomicBool::new(false),
    })
}

pub(crate) fn lock_reservation(root: &Path, deadline: Instant) -> io::Result<File> {
    crate::lock_until(root, deadline).map_err(|error| {
        if error.kind() == io::ErrorKind::WouldBlock {
            io::Error::new(
                io::ErrorKind::TimedOut,
                "Timed out waiting for the recording journal lock",
            )
        } else {
            error
        }
    })
}

/// A recording marker found in `tmp`, as the later recovery step (R3b) needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnfinishedRecording {
    /// The id from the marker's name.
    pub id: CaptureId,
    /// The marker file.
    pub marker: PathBuf,
    /// The folder the marker names, when its contents are valid (relative, four parts, ending
    /// in this id). R3b must still check it with `safe_capture_directory` before acting.
    pub directory: Option<PathBuf>,
    /// Whether the journal holds its `created` line (one logical entry).
    pub journaled: bool,
    /// Whether the journal deleted it.
    pub deleted: bool,
    /// Whether someone (a live recorder or a recovery claim) holds the lease.
    pub leased: bool,
}

/// A dead recording claimed for recovery: holding this keeps the exclusive lease, so no
/// lister sees it as dead and no other recovery can claim it. Only the holder may act on it.
pub struct ClaimedRecording {
    /// What the marker says.
    pub entry: UnfinishedRecording,
    pub(crate) state: RecordingState,
    journal_stamp: Option<JournalStamp>,
    lease: File,
}

impl ClaimedRecording {
    /// The locked marker file, held until R3b has finished with the recording.
    pub fn lease(&self) -> &File {
        &self.lease
    }

    /// Revalidate under the journal lock, reusing the claim's replay when no writer changed it.
    pub(crate) fn current_state(
        &self,
        root: &Path,
        deadline: Instant,
    ) -> io::Result<RecordingState> {
        let live = File::open(root.join("journal.txt")).and_then(|file| JournalStamp::read(&file));
        if let Ok(stamp) = live
            && self.journal_stamp == Some(stamp)
        {
            return Ok(self.state);
        }
        recording_state(root, self.entry.id, deadline)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct JournalStamp {
    identity: (u64, u128),
    bytes: u64,
    modified: SystemTime,
}

impl JournalStamp {
    fn read(file: &File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        Ok(Self {
            identity: crate::verified_rewrite::file_identity(file)?,
            bytes: metadata.len(),
            modified: metadata.modified()?,
        })
    }
}

pub(crate) fn marker_id(path: &Path) -> Option<CaptureId> {
    if path.extension()?.to_str()? != MARKER_EXTENSION {
        return None;
    }
    CaptureId::parse(path.file_stem()?.to_str()?)
}

fn marker_directory(
    root: &Path,
    file: &mut impl Read,
    id: CaptureId,
) -> io::Result<Option<PathBuf>> {
    let mut text = String::new();
    // The writer emits a single date directory and capture name. Bound reads under the lock.
    const MAX_MARKER: u64 = 128;
    match file.take(MAX_MARKER + 1).read_to_string(&mut text) {
        Ok(len) if len as u64 > MAX_MARKER => Ok(None),
        Ok(_) => Ok(reserved_path(&text, id).map(|p| root.join(p))),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => Ok(None),
        Err(error) => Err(error),
    }
}

struct JournalIds {
    created: BTreeMap<CaptureId, CaptureKind>,
    conflicting: BTreeSet<CaptureId>,
    deleted: BTreeSet<CaptureId>,
    recordings: BTreeMap<CaptureId, Option<u64>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecordingState {
    Unjournaled,
    Unfinished,
    Finished(u64),
    Deleted,
    OtherCapture,
}

impl JournalIds {
    fn owns_recording(&self, id: CaptureId) -> bool {
        self.created.get(&id) == Some(&CaptureKind::Recording) && !self.conflicting.contains(&id)
    }

    fn state(&self, id: CaptureId) -> RecordingState {
        if self.deleted.contains(&id) {
            return RecordingState::Deleted;
        }
        if self.conflicting.contains(&id) {
            return RecordingState::OtherCapture;
        }
        match self.recordings.get(&id) {
            Some(None) => RecordingState::Unfinished,
            Some(Some(bytes)) => RecordingState::Finished(*bytes),
            None if self.created.contains_key(&id) => RecordingState::OtherCapture,
            None => RecordingState::Unjournaled,
        }
    }
}

/// Waits for the recording journal lock. Finish and recovery hold their marker lease
/// before taking this lock. Listing and claiming hold the journal lock when they probe
/// an existing marker, so those probes must use nonblocking `try_lock*` calls.
pub(crate) fn lock_journal(root: &Path) -> io::Result<File> {
    let file = open_journal_lock(root)?;
    // Reads without a recovery deadline queue behind the current holder.
    file.lock()?;
    Ok(file)
}

#[derive(Debug)]
struct DeadlineElapsed;

impl std::fmt::Display for DeadlineElapsed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("recording recovery deadline")
    }
}

impl std::error::Error for DeadlineElapsed {}

pub(crate) fn is_deadline(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|cause| cause.is::<DeadlineElapsed>())
}

#[inline]
pub(crate) fn deadline_now() -> Instant {
    #[cfg(test)]
    if let Some(now) = test_deadline_clock::now() {
        return now;
    }
    Instant::now()
}

// A scoped clock keeps deadline tests independent of other test threads and real I/O latency.
#[cfg(test)]
pub(crate) mod test_deadline_clock {
    use std::{
        cell::{Cell, RefCell},
        time::{Duration, Instant},
    };

    type LockRetry = Box<dyn Fn(Instant)>;

    thread_local! {
        static NOW: Cell<Option<Instant>> = const { Cell::new(None) };
        static LOCK_RETRY: RefCell<Option<LockRetry>> = const { RefCell::new(None) };
    }

    pub(crate) fn with_clock<T>(run: impl FnOnce(Instant) -> T) -> T {
        struct Reset(Option<Instant>);
        impl Drop for Reset {
            fn drop(&mut self) {
                NOW.set(self.0);
            }
        }

        let now = Instant::now();
        let _reset = Reset(NOW.replace(Some(now)));
        run(now)
    }

    pub(super) fn now() -> Option<Instant> {
        NOW.get()
    }

    pub(crate) fn advance_to(time: Instant) {
        assert!(time >= now().expect("test deadline clock is active"));
        NOW.set(Some(time));
    }

    pub(super) fn advance_by(delay: Duration) -> bool {
        if let Some(now) = now() {
            advance_to(now + delay);
            true
        } else {
            false
        }
    }

    pub(crate) fn with_lock_retry<T>(
        retry: impl Fn(Instant) + 'static,
        run: impl FnOnce(Instant) -> T,
    ) -> T {
        struct Reset(Option<LockRetry>);
        impl Drop for Reset {
            fn drop(&mut self) {
                LOCK_RETRY.replace(self.0.take());
            }
        }

        let _reset = Reset(LOCK_RETRY.replace(Some(Box::new(retry))));
        with_clock(run)
    }

    pub(crate) fn retry_lock(deadline: Instant, delay: Duration) -> bool {
        LOCK_RETRY.with_borrow(|retry| {
            if let Some(retry) = retry {
                retry(deadline);
                true
            } else {
                advance_by(delay)
            }
        })
    }
}

pub(crate) fn check_deadline(deadline: Option<Instant>) -> io::Result<()> {
    if deadline.is_some_and(|end| deadline_now() >= end) {
        Err(io::Error::new(io::ErrorKind::TimedOut, DeadlineElapsed))
    } else {
        Ok(())
    }
}

/// Acquires the journal lock within the recovery deadline.
pub(crate) fn lock_journal_until(root: &Path, deadline: Instant) -> io::Result<File> {
    check_deadline(Some(deadline))?;
    let file = open_journal_lock(root)?;
    loop {
        check_deadline(Some(deadline))?;
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) => {
                let delay = deadline
                    .saturating_duration_since(deadline_now())
                    .min(Duration::from_millis(10));
                #[cfg(test)]
                if test_deadline_clock::advance_by(delay) {
                    continue;
                }
                std::thread::sleep(delay);
            }
            Err(fs::TryLockError::Error(error)) => return Err(error),
        }
    }
}

/// Reads the journal; the caller holds the journal lock. Refuses a newer journal.
fn read_ids(root: &Path, deadline: Option<Instant>) -> io::Result<JournalIds> {
    let bytes = read_journal(root)?.1;
    parse_ids(&bytes, deadline)
}

fn parse_ids(bytes: &[u8], deadline: Option<Instant>) -> io::Result<JournalIds> {
    check_deadline(deadline)?;
    let text = String::from_utf8_lossy(bytes);
    let first = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default();
    if journal::replay(first).newer_than_known {
        return Err(io::Error::other(
            "The capture journal belongs to a newer mdcap",
        ));
    }
    let mut ids = JournalIds {
        created: BTreeMap::new(),
        conflicting: BTreeSet::new(),
        deleted: BTreeSet::new(),
        recordings: BTreeMap::new(),
    };
    for line in text.lines() {
        check_deadline(deadline)?;
        match journal::decode_line(line) {
            Ok(Record::Deleted { id, .. }) => {
                ids.deleted.insert(id);
            }
            Ok(Record::Created { id, kind, .. }) => match ids.created.entry(id) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    if kind == CaptureKind::Recording {
                        ids.recordings.insert(id, None);
                    }
                    entry.insert(kind);
                }
                std::collections::btree_map::Entry::Occupied(entry) if *entry.get() != kind => {
                    ids.conflicting.insert(id);
                }
                _ => {}
            },
            Ok(Record::Finished { id, bytes, .. }) => {
                if let Some(finished) = ids.recordings.get_mut(&id) {
                    *finished = Some(bytes);
                }
            }
            _ => {}
        }
    }
    Ok(ids)
}

/// Journaled recordings that are neither finished nor deleted. The caller holds the journal
/// lock.
pub(crate) fn unfinished_ids(root: &Path, deadline: Option<Instant>) -> io::Result<Vec<CaptureId>> {
    let ids = read_ids(root, deadline)?;
    Ok(ids
        .recordings
        .keys()
        .copied()
        .filter(|&id| ids.state(id) == RecordingState::Unfinished)
        .collect())
}

/// The caller holds the journal lock.
pub(crate) fn recording_state(
    root: &Path,
    id: CaptureId,
    deadline: Instant,
) -> io::Result<RecordingState> {
    Ok(read_ids(root, Some(deadline))?.state(id))
}

/// Lists the recording markers. It changes no capture and no marker (opening the journal may
/// create an empty one); running it twice, or two at once, gives the same answer.
///
/// The scan runs under the journal lock, which `start_recording` holds from creating its
/// marker until it is locked, so a starting recorder is never seen as dead. The lease is
/// probed with a shared lock on a read-only handle, so listers never see each other as live.
/// A marker that cannot be read is logged and skipped.
pub fn unfinished_recordings(root: &Path) -> io::Result<Vec<UnfinishedRecording>> {
    let tmp = root.join("tmp");
    if !tmp.exists() {
        return Ok(Vec::new());
    }
    let _lock = lock_journal(root)?;
    let ids = read_ids(root, None)?;
    let mut list = Vec::new();
    for entry in fs::read_dir(&tmp)? {
        let probe = (|| -> io::Result<Option<UnfinishedRecording>> {
            let entry = entry?;
            let path = entry.path();
            let Some(id) = marker_id(&path) else {
                return Ok(None);
            };
            if discard::intent_path(root, id).try_exists()? {
                return Ok(None);
            }
            if !entry.file_type()?.is_file() {
                return Ok(None);
            }
            let mut file = File::open(&path)?;
            let (leased, directory) = match file.try_lock_shared() {
                Ok(()) => (false, marker_directory(root, &mut file, id)?),
                Err(fs::TryLockError::WouldBlock) => (true, None),
                Err(fs::TryLockError::Error(error)) => return Err(error),
            };
            Ok(Some(UnfinishedRecording {
                id,
                marker: path,
                directory,
                journaled: ids.created.contains_key(&id),
                deleted: ids.deleted.contains(&id),
                leased,
            }))
        })();
        match probe {
            Ok(Some(found)) => list.push(found),
            Ok(None) => {}
            Err(error) => crate::log_cleanup_error(&tmp, &error),
        }
    }
    list.sort_by_key(|r| r.id);
    Ok(list)
}

/// Probes just the recorder leases. Completion checks this repeatedly during a copy, so
/// there is no journal read or examination of capture contents here.
pub(crate) fn any_recording_lease(root: &Path) -> io::Result<bool> {
    let tmp = root.join("tmp");
    if !tmp.try_exists()? {
        return Ok(false);
    }
    let _journal = lock_journal_until(root, Instant::now() + RESERVATION_LOCK_WAIT)?;
    for entry in fs::read_dir(tmp)? {
        let path = entry?.path();
        if marker_id(&path).is_some() && lease_held(&path)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// An unretired marker requires recorder or startup recovery settlement.
pub(crate) fn recording_marker_present(root: &Path, id: CaptureId) -> io::Result<bool> {
    root.join("tmp")
        .join(format!("{id}.{MARKER_EXTENSION}"))
        .try_exists()
}

fn lease_held(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !crate::is_reparse_point(&meta) => {}
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    }
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(fs::TryLockError::WouldBlock) => Ok(true),
        Err(fs::TryLockError::Error(error)) => Err(error),
    }
}

/// Takes the exclusive lease of a dead recording for recovery, under the journal lock.
/// `None` when the marker is gone, a discard is pending, or someone else holds the lease.
pub fn claim_recording(root: &Path, id: CaptureId) -> io::Result<Option<ClaimedRecording>> {
    claim_recording_with(root, id, None)
}

pub(crate) fn claim_recording_with(
    root: &Path,
    id: CaptureId,
    deadline: Option<Instant>,
) -> io::Result<Option<ClaimedRecording>> {
    let marker = root.join("tmp").join(format!("{id}.{MARKER_EXTENSION}"));
    let _lock = match deadline {
        Some(end) => lock_journal_until(root, end)?,
        None => lock_journal(root)?,
    };
    if discard::intent_path(root, id).try_exists()? {
        return Ok(None);
    }
    let metadata = match fs::symlink_metadata(&marker) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !metadata.is_file() || crate::is_reparse_point(&metadata) {
        return Ok(None);
    }
    let mut file = match OpenOptions::new().read(true).write(true).open(&marker) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    match file.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(None),
        Err(fs::TryLockError::Error(error)) => return Err(error),
    }
    let directory = marker_directory(root, &mut file, id)?;
    // No cooperating writer can take this lease while parsing the journal. For startup,
    // let screenshots and reservations use the journal lock during the full replay.
    let (ids, journal_stamp) = if deadline.is_some() {
        drop(_lock);
        let mut bytes = Vec::new();
        let stamp = match File::open(root.join("journal.txt")) {
            Ok(mut journal) => {
                let before = JournalStamp::read(&journal).ok();
                journal.read_to_end(&mut bytes)?;
                before.filter(|stamp| {
                    stamp.bytes == bytes.len() as u64 && JournalStamp::read(&journal).ok() == before
                })
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        (parse_ids(&bytes, deadline)?, stamp)
    } else {
        (read_ids(root, deadline)?, None)
    };
    Ok(Some(ClaimedRecording {
        entry: UnfinishedRecording {
            id,
            marker,
            directory,
            journaled: ids.created.contains_key(&id),
            deleted: ids.deleted.contains(&id),
            leased: true,
        },
        state: ids.state(id),
        journal_stamp,
        lease: file,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Shot, recover, store};
    use std::sync::{Arc, mpsc};

    const WATCHDOG: Duration = Duration::from_secs(60);

    fn test_root(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "test-rec-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    fn fields() -> Fields {
        Fields {
            year: 2026,
            month: 12,
            day: 4,
            app: "Edge".into(),
            title: "A page".into(),
            ..Fields::default()
        }
    }

    fn sample() -> RecordingStart<'static> {
        RecordingStart {
            time_ms: 10,
            fields: fields(),
            region: Rect::new(0, 0, 640, 360),
            source: "wgc",
            extra_meta: "codec=h264\n",
        }
    }

    fn shot(bounds: &[Rect]) -> Shot<'_> {
        Shot {
            time_ms: 10,
            fields: fields(),
            bounds: bounds[0],
            pointer: None,
            displays: "",
            coverage: bounds,
            cursor: None,
        }
    }

    fn created_lines(root: &Path, id: CaptureId) -> Vec<CaptureKind> {
        let text = fs::read_to_string(root.join("journal.txt")).unwrap_or_default();
        text.lines()
            .filter_map(|line| match journal::decode_line(line) {
                Ok(Record::Created {
                    id: found, kind, ..
                }) if found == id => Some(kind),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn retire_holds_the_lease_and_excludes_claims_through_directory_sync() {
        let root = test_root("retire");
        let started = start_recording(&root, &sample()).unwrap();
        let id = started.id;
        let marker = started.marker.clone();
        let lease = Arc::downgrade(&started.lease);

        assert!(claim_recording(&root, id).unwrap().is_none());
        started
            .retire_with(&root, |tmp| {
                assert_eq!(lease.strong_count(), 1);
                assert!(matches!(
                    open_journal_lock(&root)?.try_lock(),
                    Err(fs::TryLockError::WouldBlock)
                ));
                assert!(!marker.exists());
                crate::sync_dir(tmp)
            })
            .unwrap();
        assert_eq!(lease.strong_count(), 0);
        assert!(claim_recording(&root, id).unwrap().is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn start_publishes_marker_meta_and_one_journal_line_without_the_part() {
        let root = test_root("start");
        let started = start_recording(&root, &sample()).unwrap();
        assert!(
            started
                .marker
                .ends_with(format!("tmp/{}.recording", started.id))
        );
        let meta = fs::read_to_string(started.directory.join(crate::owned::META)).unwrap();
        assert!(meta.contains("kind=recording\n") && meta.contains("codec=h264\n"));
        assert!(meta.contains(&format!("id={}\n", started.id)));
        assert!(!started.part_path().exists());
        assert_eq!(fs::read_dir(&started.directory).unwrap().count(), 1);
        assert_eq!(created_lines(&root, started.id), [CaptureKind::Recording]);
        let state = journal::replay(&fs::read_to_string(root.join("journal.txt")).unwrap());
        let capture = state.get(started.id).unwrap();
        assert_eq!((capture.width, capture.height), (640, 360));
        assert!(capture.finished.is_none());
        let listed = unfinished_recordings(&root).unwrap();
        assert_eq!(listed.len(), 1);
        assert!(listed[0].leased && listed[0].journaled);
        let id = started.id;
        drop(started);
        let listed = unfinished_recordings(&root).unwrap();
        assert!(!listed[0].leased);
        assert_eq!(
            listed[0].directory.as_deref().map(|d| d.exists()),
            Some(true)
        );
        assert_eq!(listed[0].id, id);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn empty_region_writes_nothing() {
        let root = test_root("empty");
        let mut start = sample();
        start.region = Rect::new(0, 0, 0, 10);
        assert!(start_recording(&root, &start).is_err());
        assert!(!root.exists());
    }

    #[test]
    fn interrupt_at_each_point_then_recover_twice_keeps_the_recording() {
        let steps = [
            Step::HighWater,
            Step::Marker,
            Step::Directory,
            Step::Metadata,
            Step::Flushed,
            Step::Journal,
        ];
        let parent = test_root("interrupt");
        for stop in steps {
            let root = parent.join(format!("{stop:?}"));
            let result = start_with(&root, &sample(), |step| {
                if step == stop {
                    Err(io::Error::other("interrupted"))
                } else {
                    Ok(())
                }
            });
            assert!(result.is_err(), "{stop:?}");
            let id = CaptureId::parse(
                fs::read_to_string(root.join("id-high-water"))
                    .unwrap()
                    .trim(),
            )
            .unwrap();
            let directory = root.join(format!("2026/12/04/000000-{id}"));
            let marker = root.join(format!("tmp/{id}.recording"));
            let before_dir = directory.exists();
            let before_meta = fs::read(directory.join(crate::owned::META)).ok();
            for _ in 0..2 {
                recover(&root, None).unwrap();
                assert_eq!(directory.exists(), before_dir, "{stop:?}");
                assert_eq!(
                    fs::read(directory.join(crate::owned::META)).ok(),
                    before_meta
                );
                assert_eq!(marker.exists(), stop != Step::HighWater, "{stop:?}");
                let expected: &[CaptureKind] = if stop == Step::Journal {
                    &[CaptureKind::Recording]
                } else {
                    &[]
                };
                assert_eq!(created_lines(&root, id), expected, "{stop:?}");
                let listed = unfinished_recordings(&root).unwrap();
                assert_eq!(listed.len(), usize::from(stop != Step::HighWater));
                if let Some(entry) = listed.first() {
                    assert_eq!(entry.id, id);
                    assert_eq!(entry.journaled, stop == Step::Journal);
                    assert!(!entry.leased);
                    assert_eq!(entry.directory.as_ref(), Some(&directory));
                }
            }
            assert!(!root.join("damaged").exists());
            let bounds = [Rect::new(0, 0, 1, 1)];
            let next = store(&root, &shot(&bounds), &[0]).unwrap();
            assert!(next.id > id);
            let again = start_recording(&root, &sample()).unwrap();
            assert!(again.id > next.id);
        }
        fs::remove_dir_all(parent).unwrap();
    }

    #[test]
    fn screenshots_and_recordings_racing_get_unique_ids_and_one_entry_each() {
        let root = test_root("race");
        let bounds = [Rect::new(0, 0, 1, 1)];
        let mut shots = Vec::new();
        let mut recordings = Vec::new();
        for _ in 0..4 {
            let (recording, screenshot) = race_reservations(
                Duration::from_secs(2),
                |gate| {
                    start_with(&root, &sample(), |step| match step {
                        Step::HighWater => gate.while_locked(),
                        Step::Marker => gate.after_unlock(),
                        _ => Ok(()),
                    })
                },
                || store(&root, &shot(&bounds), &[0]),
            );
            recordings.push(recording.id);
            shots.push(screenshot.id);
            let (screenshot, recording) = race_reservations(
                RESERVATION_LOCK_WAIT,
                |gate| {
                    crate::store_with(&root, &shot(&bounds), &[0], false, |step| match step {
                        crate::Stage::HighWater => gate.while_locked(),
                        crate::Stage::Reserved => gate.after_unlock(),
                        _ => Ok(()),
                    })
                },
                || start_recording(&root, &sample()),
            );
            shots.push(screenshot.id);
            recordings.push(recording.id);
        }
        recover(&root, None).unwrap();
        let mut all: Vec<_> = shots.iter().chain(&recordings).copied().collect();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), 16);
        for id in &recordings {
            assert_eq!(created_lines(&root, *id), [CaptureKind::Recording]);
        }
        for id in &shots {
            assert_eq!(created_lines(&root, *id), [CaptureKind::Screenshot]);
        }
        assert_eq!(unfinished_recordings(&root).unwrap().len(), 8);
        fs::remove_dir_all(root).unwrap();
    }

    struct ReservationGate {
        holding: mpsc::Sender<()>,
        contended: mpsc::Receiver<()>,
        unlocked: mpsc::Sender<()>,
        completed: mpsc::Receiver<()>,
    }

    impl ReservationGate {
        fn while_locked(&self) -> io::Result<()> {
            self.holding.send(()).map_err(io::Error::other)?;
            self.contended
                .recv_timeout(WATCHDOG)
                .map_err(io::Error::other)
        }

        fn after_unlock(&self) -> io::Result<()> {
            self.unlocked.send(()).map_err(io::Error::other)?;
            self.completed
                .recv_timeout(WATCHDOG)
                .map_err(io::Error::other)
        }
    }

    fn race_reservations<H: Send, C>(
        budget: Duration,
        hold_first: impl FnOnce(&ReservationGate) -> io::Result<H> + Send,
        contend: impl FnOnce() -> io::Result<C>,
    ) -> (H, C) {
        std::thread::scope(|scope| {
            let (holding, held) = mpsc::channel();
            let (retrying, contended) = mpsc::channel();
            let (unlocked, outside_lock) = mpsc::channel();
            let (stored, completed) = mpsc::channel();
            let gate = ReservationGate {
                holding,
                contended,
                unlocked,
                completed,
            };
            let holder =
                scope.spawn(move || test_deadline_clock::with_clock(|_| hold_first(&gate)));
            held.recv_timeout(WATCHDOG)
                .expect("holder did not reach the locked checkpoint");
            let contended = std::rc::Rc::new(std::cell::Cell::new(false));
            let saw_contention = contended.clone();
            let contender = test_deadline_clock::with_lock_retry(
                move |deadline| {
                    assert_eq!(deadline.duration_since(deadline_now()), budget);
                    assert!(!saw_contention.replace(true));
                    retrying.send(()).unwrap();
                    outside_lock.recv_timeout(WATCHDOG).unwrap();
                },
                |_| contend(),
            );
            let _ = stored.send(());
            let held_result = holder.join().unwrap();
            assert!(contended.get(), "contender did not try the held lock");
            (held_result.unwrap(), contender.unwrap())
        })
    }

    #[test]
    fn recorder_child_killed() {
        let Ok(dir) = std::env::var("MDCAP_RECORDING_KILL_DIR") else {
            return;
        };
        let started = start_recording(Path::new(&dir), &sample()).unwrap();
        std::mem::forget(started);
        std::process::exit(79);
    }

    #[test]
    fn a_killed_recorder_releases_its_lease_and_keeps_its_files() {
        let root = test_root("killed");
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "recording::tests::recorder_child_killed"])
            .env("MDCAP_RECORDING_KILL_DIR", &root)
            .output()
            .unwrap();
        assert_eq!(child.status.code(), Some(79), "{child:?}");
        let listed = unfinished_recordings(&root).unwrap();
        assert_eq!(listed.len(), 1);
        let entry = &listed[0];
        assert!(!entry.leased && entry.journaled && !entry.deleted);
        assert!(
            entry
                .directory
                .as_ref()
                .unwrap()
                .join(crate::owned::META)
                .exists()
        );
        let claim = claim_recording(&root, entry.id).unwrap().unwrap();
        assert_eq!(claim.entry.directory, entry.directory);
        assert!(claim_recording(&root, entry.id).unwrap().is_none());
        assert!(unfinished_recordings(&root).unwrap()[0].leased);
        drop(claim);
        assert!(!unfinished_recordings(&root).unwrap()[0].leased);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_lister_never_sees_a_starting_recorder_as_dead() {
        let root = test_root("lister-vs-start");
        let held = std::thread::scope(|scope| {
            let (checkpoint, reached) = mpsc::channel();
            let (listed, proceed) = mpsc::channel();
            let root = &root;
            let recorder = scope.spawn(move || {
                test_deadline_clock::with_clock(|_| {
                    (0..20)
                        .map(|_| {
                            start_with(root, &sample(), |step| {
                                if matches!(step, Step::Marker | Step::Flushed) {
                                    checkpoint.send(step).map_err(io::Error::other)?;
                                    proceed.recv_timeout(WATCHDOG).map_err(io::Error::other)?;
                                }
                                Ok(())
                            })
                        })
                        .collect::<io::Result<Vec<_>>>()
                })
            });

            let mut checkpoints = 0;
            loop {
                let step = match reached.recv_timeout(WATCHDOG) {
                    Ok(step) => step,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(error) => {
                        panic!("recorder stalled before checkpoint {checkpoints}: {error}")
                    }
                };
                let entries = unfinished_recordings(root).unwrap();
                assert_eq!(entries.len(), checkpoints / 2 + 1, "{step:?}");
                assert!(entries.iter().all(|entry| entry.leased), "{entries:?}");
                assert_eq!(entries.iter().filter(|entry| !entry.journaled).count(), 1);
                checkpoints += 1;
                if listed.send(()).is_err() {
                    break;
                }
            }
            let held = recorder.join().unwrap().expect("start worker failed");
            assert_eq!(checkpoints, 40);
            held
        });
        let listed = unfinished_recordings(&root).unwrap();
        assert_eq!(listed.len(), 20);
        assert!(listed.iter().all(|e| e.leased));
        assert!(claim_recording(&root, held[0].id).unwrap().is_none());
        drop(held);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn concurrent_listers_do_not_see_each_other_as_live() {
        let root = test_root("listers");
        for _ in 0..3 {
            start_recording(&root, &sample()).unwrap().release();
        }
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let root = root.clone();
                std::thread::spawn(move || {
                    for _ in 0..25 {
                        let listed = unfinished_recordings(&root).unwrap();
                        assert_eq!(listed.len(), 3);
                        assert!(listed.iter().all(|e| !e.leased && e.directory.is_some()));
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn empty_torn_and_hostile_markers_are_listed_without_a_folder() {
        let root = test_root("hostile");
        let real = start_recording(&root, &sample()).unwrap();
        let other = start_recording(&root, &sample()).unwrap().id;
        real.release();
        let tmp = root.join("tmp");
        let ids: Vec<_> = (1..=6).map(|n| CaptureId::new(1000 + n, 0)).collect();
        let contents: [&[u8]; 6] = [
            b"",
            b"2026/12/0",
            b"..\\..\\x",
            b"C:\\Windows\\x",
            b"\xff\xfe\x00bad",
            b"",
        ];
        for (id, bytes) in ids.iter().zip(contents) {
            fs::write(tmp.join(format!("{id}.recording")), bytes).unwrap();
        }
        // The right shape, but naming another id's folder.
        fs::write(
            tmp.join(format!("{}.recording", ids[5])),
            format!("2026/12/04/000000-{other}"),
        )
        .unwrap();
        fs::create_dir(tmp.join(format!("{}.recording", CaptureId::new(2000, 0)))).unwrap();
        fs::write(tmp.join("junk.recording"), b"x").unwrap();
        for _ in 0..2 {
            let listed = unfinished_recordings(&root).unwrap();
            assert_eq!(listed.len(), 8);
            for entry in &listed {
                assert!(!entry.leased);
                assert_eq!(
                    entry.directory.is_some(),
                    !ids.contains(&entry.id),
                    "{entry:?}"
                );
                if let Some(directory) = &entry.directory {
                    assert!(directory.starts_with(&root) && directory.exists());
                }
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn extra_meta_must_be_terminated_and_cannot_override_known_keys() {
        let root = test_root("extra-meta");
        for bad in [
            "codec=h264",
            "kind=screenshot\n",
            "id=1\n",
            "a=1\r\n",
            "noequals\n",
            "=x\n",
        ] {
            let mut start = sample();
            start.extra_meta = bad;
            assert!(start_recording(&root, &start).is_err(), "{bad:?}");
        }
        assert!(!root.exists());
    }
}
