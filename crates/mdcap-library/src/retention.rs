//! Bounded, restartable cleanup of the Windows library. Call from a short-lived worker.

use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use mdcap_model::{
    ids::CaptureId,
    journal::{self, CaptureKind, Record},
    retention::{Entry, Limits, plan},
};
use windows::Win32::{
    Foundation::GENERIC_WRITE,
    Storage::FileSystem::{
        DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    },
};

use crate::{
    FreeSpace, PENDING, START_FREE_BYTES, append, capture_dir_id, digits,
    disk::{delete_on_close, named_identity, sync_directory_handle},
    is_reparse_point, recording, reserved_path,
};

/// Always keep this many of the most recently allocated live capture IDs.
pub const KEEP_NEWEST: usize = 5;
/// Maximum number of capture transactions attempted, including replay.
pub const MAX_CAPTURES: usize = 32;
/// Cooperative deadline. A filesystem operation already underway can finish.
pub const RUN_TIME: Duration = Duration::from_secs(5);

const JOURNAL_BYTES: u64 = 32 * 1024 * 1024;
const CAPTURE_FILES: usize = 64;
const SHARE: u32 = FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0;
const NO_FOLLOW: u32 = FILE_FLAG_OPEN_REPARSE_POINT.0;
const DIRECTORY: u32 = NO_FOLLOW | FILE_FLAG_BACKUP_SEMANTICS.0;
const ACTIVITY: &str = "retention-activity.lock";
const REQUEST: &str = "retention-request.lock";

/// A role's request for the library and its active use of it.
pub struct Activity {
    _using: File,
    _request: File,
}

/// Hold a shared activity lease while opening or using captures in this library.
/// The cleaner takes the exclusive side only for an individual transaction.
pub fn protect(root: &Path) -> io::Result<Activity> {
    fs::create_dir_all(root)?;
    // A role may keep a Stored value after it has finished writing. Let explicit
    // library removal proceed during that lifetime. The cleaner pins its lock
    // names against replacement while it runs.
    let request = open_lock(&root.join(REQUEST), SHARE | FILE_SHARE_DELETE.0)?;
    request.lock_shared()?;
    let using = open_lock(&root.join(ACTIVITY), SHARE | FILE_SHARE_DELETE.0)?;
    using.lock_shared()?;
    Ok(Activity {
        _using: using,
        _request: request,
    })
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Capture directories removed or already absent when replayed.
    pub completed: usize,
    /// Planned deletions that could not safely be applied.
    pub skipped: usize,
    /// The starting free space was below the recorder's start guard.
    pub low_disk: bool,
    /// Another role needed the library, the journal changed, or a work limit was reached.
    pub stopped: bool,
}

/// Apply the configured retention rules, checking the recorder's disk guard on this volume.
/// Callers can request a cooperative stop even during inventory or an interrupted deletion.
pub fn clean(
    root: &Path,
    limits: Limits,
    now_ms: u64,
    space: &dyn FreeSpace,
    cancelled: impl Fn() -> bool,
) -> io::Result<Report> {
    run(
        root,
        limits,
        now_ms,
        space,
        &Control {
            end: Instant::now() + RUN_TIME,
            max: MAX_CAPTURES,
            cancelled: &cancelled,
            checkpoint: &|_| Ok(()),
        },
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    BeforeIntent,
    Intent,
    File,
    Directory,
    Flushed,
    Complete,
}

struct Control<'a> {
    end: Instant,
    max: usize,
    cancelled: &'a dyn Fn() -> bool,
    checkpoint: &'a dyn Fn(Step) -> io::Result<()>,
}

impl Control<'_> {
    fn check(&self) -> io::Result<()> {
        if Instant::now() >= self.end || (self.cancelled)() {
            return Err(stop());
        }
        Ok(())
    }
}

fn stop() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "Retention yielded")
}

fn try_lock(file: &File) -> io::Result<()> {
    match file.try_lock() {
        Ok(()) => Ok(()),
        Err(fs::TryLockError::WouldBlock) => Err(stop()),
        Err(error) => Err(error.into()),
    }
}

fn lock_file(path: &Path) -> io::Result<File> {
    open_lock(path, SHARE)
}

fn open_lock(path: &Path, share: u32) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .share_mode(share)
        .custom_flags(NO_FOLLOW)
        .open(path)?;
    plain(&file, false)?;
    Ok(file)
}

fn plain(file: &File, directory: bool) -> io::Result<()> {
    let meta = file.metadata()?;
    if is_reparse_point(&meta)
        || if directory {
            !meta.is_dir()
        } else {
            !meta.is_file()
        }
    {
        return Err(io::Error::other(
            "Retention requires an ordinary file or directory",
        ));
    }
    Ok(())
}

fn pin_directory(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .share_mode(SHARE)
        .custom_flags(DIRECTORY)
        .open(path)?;
    plain(&file, true)?;
    Ok(file)
}

fn pin_root(root: &Path) -> io::Result<Vec<File>> {
    let mut ancestors: Vec<_> = root.ancestors().collect();
    ancestors.reverse();
    ancestors.into_iter().map(pin_directory).collect()
}

struct Snapshot {
    file: File,
    tail: Vec<u8>,
    stamp: (u64, SystemTime),
}

impl Snapshot {
    fn current(&self) -> io::Result<()> {
        if stamp(&self.file)? != self.stamp {
            return Err(stop());
        }
        Ok(())
    }

    fn write(&mut self, record: Record) -> io::Result<()> {
        append(&mut self.file, &self.tail, [record])?;
        self.tail = vec![b'\n'];
        self.stamp = stamp(&self.file)?;
        Ok(())
    }
}

fn stamp(file: &File) -> io::Result<(u64, SystemTime)> {
    let meta = file.metadata()?;
    Ok((meta.len(), meta.modified()?))
}

fn run(
    root: &Path,
    limits: Limits,
    now_ms: u64,
    space: &dyn FreeSpace,
    control: &Control<'_>,
) -> io::Result<Report> {
    let mut report = Report::default();
    match run_inner(root, limits, now_ms, space, control, &mut report) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::Interrupted => report.stopped = true,
        Err(error) => return Err(error),
    }
    Ok(report)
}

fn run_inner(
    root: &Path,
    mut limits: Limits,
    now_ms: u64,
    space: &dyn FreeSpace,
    control: &Control<'_>,
    report: &mut Report,
) -> io::Result<()> {
    control.check()?;
    let root = std::path::absolute(root)?;
    let root = root.as_path();
    let _root = match pin_root(root) {
        Ok(pins) => pins,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let worker = lock_file(&root.join("retention-worker.lock"))?;
    let _worker = Exclusive::take(&worker)?;
    let activity = lock_file(&root.join(ACTIVITY))?;
    let requests = lock_file(&root.join(REQUEST))?;
    let journal_lock = lock_file(&root.join("journal.lock"))?;
    let check = || {
        control.check()?;
        try_lock(&requests)?;
        requests.unlock()
    };
    let next_probe = Cell::new(Instant::now());
    let scan = || {
        control.check()?;
        if Instant::now() >= next_probe.get() {
            check()?;
            next_probe.set(Instant::now() + Duration::from_millis(20));
        }
        Ok(())
    };
    scan()?;

    let mut snapshot = {
        try_lock(&journal_lock)?;
        let file = OpenOptions::new()
            .read(true)
            .append(true)
            .share_mode(SHARE)
            .custom_flags(NO_FOLLOW)
            .open(root.join("journal.txt"));
        journal_lock.unlock()?;
        let file = match file {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        plain(&file, false)?;
        Snapshot {
            stamp: stamp(&file)?,
            tail: Vec::new(),
            file,
        }
    };
    if snapshot.stamp.0 > JOURNAL_BYTES {
        return Err(stop());
    }
    let mut bytes = Vec::new();
    let mut input = (&snapshot.file).take(snapshot.stamp.0);
    let mut chunk = [0; 64 * 1024];
    loop {
        scan()?;
        let count = input.read(&mut chunk)?;
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
    snapshot.current()?;
    snapshot.tail.extend(bytes.last());
    let text = String::from_utf8_lossy(&bytes);
    let replay = journal::replay(&text);
    if replay.newer_than_known {
        return Err(io::Error::other(
            "The capture journal belongs to a newer mdcap",
        ));
    }
    let suspect = suspect_ids(&text, &scan)?;
    let blocked = markers(root, &scan)?;

    let mut attempts = 0;
    let mut apply = |intent: Intent, replaying: bool| -> io::Result<()> {
        control.check()?;
        if attempts >= control.max {
            return Err(stop());
        }
        attempts += 1;
        let _idle = Exclusive::take(&activity)?;
        let _journal = Exclusive::take(&journal_lock)?;
        check()?;
        snapshot.current()?;
        let result = transaction(
            root,
            &intent,
            replaying,
            &mut snapshot,
            &check,
            control.checkpoint,
        )?;
        if result {
            report.completed += 1;
        } else {
            report.skipped += 1;
        }
        Ok(())
    };
    for (&id, extra) in &replay.retention_pending {
        scan()?;
        if !blocked.contains(&id)
            && !suspect.contains(&id)
            && let Some(intent) = Intent::parse(id, extra)
        {
            apply(intent, true)?;
        }
    }

    let mut inventory = replay
        .captures
        .iter()
        .map(|capture| (capture.id, None))
        .collect();
    visit_date(root, root, 0, &mut inventory, &scan)?;
    let mut entries = Vec::with_capacity(replay.captures.len());
    for (index, capture) in replay.captures.iter().enumerate() {
        scan()?;
        let location = inventory[&capture.id].as_ref();
        let bytes = location.map_or(0, |folder| folder.bytes);
        let recording = capture.kind == CaptureKind::Recording;
        let protected = index < KEEP_NEWEST
            || suspect.contains(&capture.id)
            || blocked.contains(&capture.id)
            || capture.time_ms > now_ms
            || location.is_none_or(|folder| folder.protected)
            || (recording
                && (capture.finished.is_none()
                    || (capture.copied_to.is_none()
                        && capture
                            .extras
                            .finished
                            .iter()
                            .any(|field| field == crate::completion::EXPORT_OWED))));
        entries.push(Entry::new(
            capture.id,
            capture.time_ms,
            bytes,
            capture.starred,
            capture.used,
            protected,
        ));
    }
    scan()?;
    let free = space.free_bytes(root).ok();
    let deficit = free.map_or(0, |bytes| START_FREE_BYTES.saturating_sub(bytes));
    report.low_disk = deficit != 0;
    if deficit != 0 {
        let total = entries
            .iter()
            .fold(0u64, |total, entry| total.saturating_add(entry.bytes));
        let early_cap = total.saturating_sub(deficit).max(1);
        limits.max_bytes = if limits.max_bytes == 0 {
            early_cap
        } else {
            limits.max_bytes.min(early_cap)
        };
    }
    for id in plan(&entries, limits, now_ms).ids {
        scan()?;
        let folder = inventory[&id]
            .as_ref()
            .expect("planner excludes missing folders");
        let intent = Intent {
            id,
            path: folder.path.clone(),
            identity: None,
        };
        apply(intent, false)?;
    }
    Ok(())
}

struct Exclusive<'a>(&'a File);

impl<'a> Exclusive<'a> {
    fn take(file: &'a File) -> io::Result<Self> {
        try_lock(file)?;
        Ok(Self(file))
    }
}

impl Drop for Exclusive<'_> {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

// Unreadable changes naming an ID protect that ID. An unreadable state record
// without a trustworthy ID (for example a torn 'starred' prefix) stops the pass.
fn suspect_ids(text: &str, scan: &impl Fn() -> io::Result<()>) -> io::Result<BTreeSet<CaptureId>> {
    let mut suspect = BTreeSet::new();
    for line in text.lines() {
        scan()?;
        if journal::decode_line(line).is_ok() {
            continue;
        }
        let mut fields = line.split('\t');
        let kind = fields.next().unwrap_or_default();
        if let Some(id) = fields.next().and_then(CaptureId::parse) {
            // Torn intent/completion appends are retried from the last good record.
            if kind != "deleted" {
                suspect.insert(id);
            }
        } else if !kind.is_empty()
            && ["created", "used", "starred", "finished"]
                .iter()
                .any(|word| word.starts_with(kind) || *word == kind)
        {
            return Err(io::Error::other(
                "Retention cannot identify a damaged journal record",
            ));
        }
    }
    Ok(suspect)
}

fn markers(root: &Path, scan: &impl Fn() -> io::Result<()>) -> io::Result<BTreeSet<CaptureId>> {
    let mut blocked = BTreeSet::new();
    let tmp = root.join("tmp");
    let _tmp = match pin_directory(&tmp) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(blocked),
        Err(error) => return Err(error),
    };
    for entry in fs::read_dir(tmp)? {
        scan()?;
        let entry = entry?;
        let name = entry.file_name();
        let Some((id, suffix)) = name.to_str().and_then(|name| name.split_once('.')) else {
            continue;
        };
        let Some(id) = CaptureId::parse(id) else {
            continue;
        };
        if suffix == recording::MARKER_EXTENSION && recording::lease_held(&entry.path())? {
            return Err(stop());
        }
        if matches!(
            suffix,
            "recording"
                | "pending"
                | "discard"
                | "recording-discard"
                | "recording-no-export"
                | "export-stage"
                | "compress"
        ) {
            blocked.insert(id);
        }
    }
    Ok(blocked)
}

struct Folder {
    path: PathBuf,
    bytes: u64,
    protected: bool,
}

fn visit_date(
    root: &Path,
    path: &Path,
    depth: usize,
    inventory: &mut BTreeMap<CaptureId, Option<Folder>>,
    scan: &impl Fn() -> io::Result<()>,
) -> io::Result<()> {
    for entry in fs::read_dir(path)? {
        scan()?;
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let path = entry.path();
        if depth < 3 {
            if digits(name, if depth == 0 { 4 } else { 2 }) {
                let meta = entry.metadata()?;
                if meta.is_dir() && !is_reparse_point(&meta) {
                    visit_date(root, &path, depth + 1, inventory, scan)?;
                }
            }
            continue;
        }
        let Some(id) = capture_dir_id(name) else {
            continue;
        };
        let Some(slot) = inventory.get_mut(&id) else {
            continue;
        };
        if let Some(previous) = slot {
            previous.protected = true;
            continue;
        }
        let relative = path.strip_prefix(root).expect("walk starts at root");
        let mut folder = Folder {
            path: relative.into(),
            bytes: 0,
            protected: true,
        };
        let meta = entry.metadata()?;
        if meta.is_dir()
            && !is_reparse_point(&meta)
            && relative
                .to_str()
                .and_then(|text| reserved_path(text, id))
                .is_some()
        {
            folder.protected = false;
            for (index, child) in fs::read_dir(&path)?.enumerate() {
                scan()?;
                if index == CAPTURE_FILES {
                    folder.protected = true;
                    break;
                }
                let child = child?;
                let meta = child.metadata()?;
                if meta.is_file() && !is_reparse_point(&meta) {
                    folder.bytes = folder.bytes.saturating_add(meta.len());
                } else {
                    folder.protected = true;
                }
                if child.file_name() == PENDING || child.file_name() == crate::PART_FILE {
                    folder.protected = true;
                }
            }
        }
        *slot = Some(folder);
    }
    Ok(())
}

struct Intent {
    id: CaptureId,
    path: PathBuf,
    identity: Option<(u64, u128)>,
}

impl Intent {
    fn parse(id: CaptureId, extra: &[String]) -> Option<Self> {
        let [_, path, volume, file] = extra else {
            return None;
        };
        Some(Self {
            id,
            path: reserved_path(path, id)?.into(),
            identity: Some((volume.parse().ok()?, file.parse().ok()?)),
        })
    }

    fn record(&self, (volume, file): (u64, u128)) -> Record {
        Record::Deleted {
            id: self.id,
            extra: vec![
                journal::RETENTION_INTENT.into(),
                self.path.to_string_lossy().into_owned(),
                volume.to_string(),
                file.to_string(),
            ],
        }
    }
}

struct Removal {
    parents: Vec<File>,
    leaf: Option<(File, Vec<File>)>,
}

impl Removal {
    fn prepare(
        root: &Path,
        intent: &Intent,
        check: &impl Fn() -> io::Result<()>,
    ) -> io::Result<Option<Self>> {
        let mut path = root.to_path_buf();
        let mut parents = vec![Self::pin(&path, false)?];
        let mut parts = intent.path.iter().peekable();
        while let Some(part) = parts.next() {
            check()?;
            path.push(part);
            let last = parts.peek().is_none();
            let file = match Self::pin(&path, last) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return Ok(intent.identity.map(|_| Self {
                        parents,
                        leaf: None,
                    }));
                }
                Err(error) => return Err(error),
            };
            if !last {
                parents.push(file);
                continue;
            }
            if let Some(expected) = intent.identity
                && named_identity(&file)? != expected
            {
                return Ok(None);
            }
            let mut files = Vec::new();
            for entry in fs::read_dir(&path)? {
                check()?;
                let entry = entry?;
                if files.len() == CAPTURE_FILES
                    || entry.file_name() == PENDING
                    || entry.file_name() == crate::PART_FILE
                {
                    return Ok(None);
                }
                let child = OpenOptions::new()
                    .access_mode(FILE_READ_ATTRIBUTES.0 | DELETE.0)
                    .share_mode(FILE_SHARE_READ.0)
                    .custom_flags(NO_FOLLOW)
                    .open(entry.path())?;
                plain(&child, false)?;
                files.push(child);
            }
            return Ok(Some(Self {
                parents,
                leaf: Some((file, files)),
            }));
        }
        Ok(None)
    }

    fn pin(path: &Path, leaf: bool) -> io::Result<File> {
        let access = FILE_READ_ATTRIBUTES.0 | if leaf { DELETE.0 } else { GENERIC_WRITE.0 };
        // Reject a concurrent rename or an attempt to insert a reparse point in
        // place. The parent handles also let us flush without reopening by path.
        let file = OpenOptions::new()
            .access_mode(access)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(DIRECTORY)
            .open(path)?;
        plain(&file, true)?;
        Ok(file)
    }
}

fn transaction(
    root: &Path,
    intent: &Intent,
    replaying: bool,
    journal: &mut Snapshot,
    check: &impl Fn() -> io::Result<()>,
    checkpoint: &dyn Fn(Step) -> io::Result<()>,
) -> io::Result<bool> {
    let removal = match Removal::prepare(root, intent, check) {
        Ok(Some(removal)) => removal,
        Err(error) if error.kind() == io::ErrorKind::Interrupted => return Err(error),
        _ => return Ok(false),
    };
    if replaying {
        // A previous append may have reached the cache before its flush returned.
        journal.file.sync_all()?;
    } else {
        checkpoint(Step::BeforeIntent)?;
        check()?;
        let (directory, _) = removal
            .leaf
            .as_ref()
            .expect("new deletions require a directory");
        journal.write(intent.record(named_identity(directory)?))?;
        checkpoint(Step::Intent)?;
    }

    if let Some((directory, files)) = removal.leaf {
        for file in files {
            check()?;
            delete_on_close(&file)?;
            drop(file);
            checkpoint(Step::File)?;
        }
        check()?;
        delete_on_close(&directory)?;
        drop(directory);
        checkpoint(Step::Directory)?;
    }
    check()?;
    sync_directory_handle(removal.parents.last().expect("root is pinned"))?;
    checkpoint(Step::Flushed)?;
    check()?;
    journal.write(Record::Deleted {
        id: intent.id,
        extra: vec![journal::RETENTION_COMPLETE.into()],
    })?;
    checkpoint(Step::Complete)?;
    Ok(true)
}

#[cfg(test)]
#[path = "retention_tests.rs"]
mod tests;
