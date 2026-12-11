//! Conservative, restartable cleanup of a Windows library.

use std::{
    cell::Cell,
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use mdcap_model::{
    ids::CaptureId,
    journal::{self, CaptureKind, Record},
    retention::{Entry, Limits, plan_checked},
};
use serde::{Deserialize, Serialize};
use windows::Win32::{
    Foundation::GENERIC_WRITE,
    Storage::FileSystem::{
        DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
        FILE_READ_DATA, FILE_SHARE_READ, FILE_SHARE_WRITE,
    },
    System::SystemInformation::GetTickCount64,
};

use crate::{
    FreeSpace, START_FREE_BYTES, append, capture_dir_id, digits,
    disk::{
        delete_on_close, file_allocated, file_identity, file_standard, stable_file_identity,
        sync_directory_handle,
    },
    is_reparse_point, recording, reserved_path,
};

#[path = "retention_scan.rs"]
mod scan;
use scan::{Checkpoint, Stamp, Visit, read_state, write_state};

pub const KEEP_NEWEST: usize = 5;
pub const MAX_CAPTURES: usize = 32;
pub const RUN_TIME: Duration = Duration::from_secs(5);

const SHARE: u32 = FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0;
const NO_FOLLOW: u32 = FILE_FLAG_OPEN_REPARSE_POINT.0;
const DIRECTORY: u32 = NO_FOLLOW | FILE_FLAG_BACKUP_SEMANTICS.0;
const ACTIVITY: &str = "retention-activity.lock";
const REQUEST: &str = "retention-request.lock";
const CLOCK: &str = "retention-clock";
const CLOCK_DRIFT: u64 = 5 * 60 * 1000;
type Identity = (u64, u128);

/// Locks the parsed library and announces demand before waiting for a deletion to yield.
pub struct Activity {
    _using: File,
    _request: File,
    _root: Vec<File>,
}

pub fn protect(root: &Path) -> io::Result<Activity> {
    fs::create_dir_all(root)?;
    let root = std::path::absolute(root)?;
    let pins = pin_root(&root)?;
    let request = lock_file(&root.join(REQUEST))?;
    request.lock_shared()?;
    let using = lock_file(&root.join(ACTIVITY))?;
    using.lock_shared()?;
    Ok(Activity {
        _using: using,
        _request: request,
        _root: pins,
    })
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub completed: usize,
    pub skipped: usize,
    pub low_disk: bool,
    pub stopped: bool,
    pub deferred: Option<String>,
    pub issues: Vec<String>,
}

impl Report {
    fn issue(&mut self, id: CaptureId, reason: impl std::fmt::Display) {
        self.skipped += 1;
        if self.issues.len() < 8 {
            let reason: String = format!("{reason}").chars().take(180).collect();
            self.issues.push(format!("{id}: {reason}"));
        }
    }
}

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
    ScanLine,
    ScanFolder,
    BeforePrepare,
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
        if (self.cancelled)() {
            return Err(yielded("capture requested the library"));
        }
        if Instant::now() >= self.end {
            return Err(yielded("work budget reached"));
        }
        Ok(())
    }
}

fn yielded(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, message)
}

fn repair(message: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("library needs repair: {message}"),
    )
}

fn try_lock(file: &File) -> io::Result<()> {
    match file.try_lock() {
        Ok(()) => Ok(()),
        Err(fs::TryLockError::WouldBlock) => Err(yielded("library is busy")),
        Err(error) => Err(error.into()),
    }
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

fn lock_file(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .share_mode(SHARE)
        .custom_flags(NO_FOLLOW)
        .open(path)?;
    ordinary(&file, false)?;
    independent(&file)?;
    Ok(file)
}

fn ordinary(file: &File, directory: bool) -> io::Result<fs::Metadata> {
    let meta = file.metadata()?;
    if is_reparse_point(&meta)
        || if directory {
            !meta.is_dir()
        } else {
            !meta.is_file()
        }
    {
        return Err(io::Error::other("expected an ordinary file or directory"));
    }
    Ok(meta)
}

fn independent(file: &File) -> io::Result<()> {
    let info = file_standard(file)?;
    if info.NumberOfLinks != 1 || info.DeletePending {
        return Err(io::Error::other("expected one link and no pending unlink"));
    }
    Ok(())
}

fn identity(file: &File) -> io::Result<Identity> {
    let identity = file_identity(file)?;
    if identity.1 == 0 {
        return Err(io::Error::other("file system returned no file ID"));
    }
    Ok(identity)
}

fn pin_directory(path: &Path, extra_access: u32, share: u32) -> io::Result<File> {
    let file = OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY.0 | extra_access)
        .share_mode(share)
        .custom_flags(DIRECTORY)
        .open(path)?;
    ordinary(&file, true)?;
    Ok(file)
}

fn pin_root(root: &Path) -> io::Result<Vec<File>> {
    let mut paths: Vec<_> = root.ancestors().collect();
    paths.reverse();
    paths
        .into_iter()
        .map(|path| pin_directory(path, 0, SHARE))
        .collect()
}

fn same_identity(file: &File, expected: Identity) -> io::Result<()> {
    if identity(file)? != expected {
        return Err(io::Error::other(
            "directory identity changed since inventory",
        ));
    }
    Ok(())
}

struct Snapshot {
    path: PathBuf,
    file: File,
    stamp: Stamp,
}

impl Snapshot {
    fn open(root: &Path) -> io::Result<Self> {
        let path = root.join("journal.txt");
        let file = OpenOptions::new()
            .read(true)
            .share_mode(SHARE)
            .custom_flags(NO_FOLLOW)
            .open(&path)?;
        let stamp = Stamp::journal(&file)?;
        Ok(Self { path, file, stamp })
    }

    fn current(&self) -> io::Result<()> {
        if Stamp::journal(&self.file)? != self.stamp {
            return Err(yielded("journal changed during cleanup"));
        }
        Ok(())
    }

    fn writer(&self) -> io::Result<File> {
        // Under journal.lock, deny other write or delete access until this transaction ends.
        let file = OpenOptions::new()
            .read(true)
            .append(true)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(NO_FOLLOW)
            .open(&self.path)?;
        if Stamp::journal(&file)? != self.stamp {
            return Err(yielded("journal changed before deletion"));
        }
        Ok(file)
    }

    fn write(&mut self, file: &mut File, record: Record) -> io::Result<()> {
        independent(file).map_err(|error| repair(format!("journal ownership: {error}")))?;
        append(file, b"\n", [record])?;
        self.stamp = Stamp::journal(file)?;
        Ok(())
    }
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
        Err(error) if error.kind() == io::ErrorKind::Interrupted => {
            report.stopped = true;
            report.deferred = Some(error.to_string());
        }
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
    let pins = match pin_root(root) {
        Ok(pins) => pins,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let root_id = stable_file_identity(pins.last().expect("root is pinned"))
        .filter(|id| id.1 != 0)
        .ok_or_else(|| {
            io::Error::other("cleanup requires a library volume with stable file identities")
        })?;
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
    let poll = || {
        control.check()?;
        if Instant::now() >= next_probe.get() {
            check()?;
            next_probe.set(Instant::now() + Duration::from_millis(20));
        }
        Ok(())
    };
    poll()?;
    let mut snapshot = {
        let _journal = Exclusive::take(&journal_lock)?;
        match Snapshot::open(root) {
            Ok(snapshot) => snapshot,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        }
    };
    if snapshot.stamp.len == 0 {
        return Ok(());
    }
    let mut progress = Checkpoint::load(root, root_id, snapshot.stamp)?;
    let initial = snapshot.stamp;
    let result = (|| {
        progress.read_journal(&snapshot.file, &poll, control.checkpoint)?;
        snapshot.current()?;
        let mut blocked = markers(root, &poll)?;
        let high = progress
            .replay
            .status()
            .highest_id
            .into_iter()
            .chain(read_high_water(root)?)
            .max()
            .map_or(0, CaptureId::time_ms);
        let (policy_now, trusted) = policy_time(root, now_ms, high)?;
        if !trusted && (limits.max_age_days != 0 || limits.unused_age_days != 0) {
            report.deferred =
                Some("age cleanup deferred until the library clock can be verified".into());
            limits.max_age_days = 0;
            limits.unused_age_days = 0;
        }
        let replay = progress.replay.clone().finish_checked(&poll)?;
        if replay.duplicates != 0 {
            return Err(repair("duplicate capture IDs"));
        }
        if replay
            .captures
            .iter()
            .any(|capture| matches!(capture.kind, CaptureKind::Other(_)))
        {
            return Err(repair("unrecognized capture kind"));
        }
        let mut attempts = 0;
        let mut apply = |intent: Intent, pending: bool, report: &mut Report| -> io::Result<()> {
            control.check()?;
            if intent.root != root_id {
                report.issue(
                    intent.id,
                    "pending deletion belongs to another library directory",
                );
                return Ok(());
            }
            if attempts >= control.max {
                return Err(yielded("deletion count limit reached"));
            }
            (control.checkpoint)(Step::BeforePrepare)?;
            let _idle = Exclusive::take(&activity)?;
            let _journal = Exclusive::take(&journal_lock)?;
            check()?;
            // A direct library caller may have started recording since the scan.
            let live_blocks = markers(root, &check)?;
            if live_blocks.contains(&intent.id) {
                report.issue(
                    intent.id,
                    "capture still has a recovery or publication marker",
                );
                return Ok(());
            }
            let mut writer = snapshot.writer()?;
            let removal = match Removal::prepare(root, &intent, pending, &check) {
                Ok(removal) => removal,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => return Err(error),
                Err(error) => {
                    report.issue(
                        intent.id,
                        if pending {
                            format!("pending deletion: {error}")
                        } else {
                            error.to_string()
                        },
                    );
                    return Ok(());
                }
            };
            if pending {
                writer.sync_all()?;
            } else {
                (control.checkpoint)(Step::BeforeIntent)?;
                check()?;
                if let Err(error) = removal.verify_names() {
                    report.issue(intent.id, error);
                    return Ok(());
                }
                snapshot.write(&mut writer, intent.record())?;
                (control.checkpoint)(Step::Intent)?;
            }
            attempts += 1;

            match removal.apply(&check, control.checkpoint) {
                Ok(()) => {
                    snapshot.write(
                        &mut writer,
                        Record::Deleted {
                            id: intent.id,
                            extra: vec![journal::RETENTION_COMPLETE.into()],
                        },
                    )?;
                    report.completed += 1;
                    (control.checkpoint)(Step::Complete)?;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    report.issue(intent.id, "deletion remains pending after yielding");
                    return Err(error);
                }
                Err(error) => report.issue(intent.id, format!("deletion remains pending: {error}")),
            }
            drop(writer);
            // Retain the stamp observed while write sharing was denied. Any change
            // after that point needs another complete validation on a later pass.
            snapshot.current()?;
            Ok(())
        };
        for (&id, extra) in &replay.retention_pending {
            poll()?;
            blocked.insert(id);
            let intent = match Intent::parse(id, extra) {
                Ok(intent) => intent,
                Err(error) => {
                    report.issue(id, format!("pending deletion: {error}"));
                    continue;
                }
            };
            apply(intent, true, report)?;
        }
        let inventory = progress
            .inventory
            .get_or_insert_with(|| scan::Inventory::new(&replay));
        inventory.advance(root, &poll, control.checkpoint)?;
        report.issues.extend(
            inventory
                .issues
                .iter()
                .take(8usize.saturating_sub(report.issues.len()))
                .cloned(),
        );
        // Measurements spanning invocations may be stale. Paths and member IDs still
        // have to match at application, but stale allocation cannot justify a size deletion.
        let free = space.free_bytes(root)?;
        let deficit = START_FREE_BYTES.saturating_sub(free);
        report.low_disk = deficit != 0;
        if progress.resumed_inventory && (limits.max_bytes != 0 || deficit != 0) {
            limits.max_bytes = 0;
            report.deferred =
                Some("size cleanup deferred: inventory spans more than one pass".into());
        }

        let mut entries = Vec::with_capacity(replay.captures.len());
        let mut ids = BTreeSet::new();
        for (index, capture) in replay.captures.iter().enumerate() {
            poll()?;
            let mut bytes = 0u64;
            let location = inventory.found.get(&capture.id);
            let folder = match location {
                Some(Ok(folder)) => {
                    for member in &folder.members {
                        poll()?;
                        if ids.insert(member.identity) {
                            bytes = bytes.saturating_add(member.bytes);
                        }
                    }
                    Some(folder)
                }
                Some(Err(reason)) => {
                    report.issue(capture.id, reason);
                    None
                }
                None => {
                    report.issue(capture.id, "capture directory could not be located");
                    None
                }
            };
            let time_ms = capture.time_ms.max(capture.id.time_ms());
            let protected = index < KEEP_NEWEST
                || blocked.contains(&capture.id)
                || time_ms > policy_now
                || folder.is_none()
                || (capture.kind == CaptureKind::Recording
                    && (capture.finished.is_none()
                        || (capture.copied_to.is_none()
                            && capture
                                .extras
                                .finished
                                .iter()
                                .any(|field| field == crate::completion::EXPORT_OWED))));
            let explicit_unused = capture.kind == CaptureKind::Screenshot
                && !capture.used
                && !capture.annotated
                && capture.copied_to.is_none()
                && capture
                    .extras
                    .used
                    .iter()
                    .any(|field| field == journal::EXPLICIT_UNUSED);
            entries.push(Entry::new(
                capture.id,
                time_ms,
                bytes,
                capture.starred,
                !explicit_unused,
                protected,
            ));
        }
        if deficit != 0 && !progress.resumed_inventory {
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
        for id in plan_checked(&entries, limits, policy_now, &poll)?.ids {
            poll()?;
            let folder = inventory
                .found
                .get(&id)
                .and_then(|item| item.as_ref().ok())
                .expect("protected captures are excluded by the planner");
            apply(
                Intent {
                    id,
                    root: root_id,
                    folder: folder.clone(),
                },
                false,
                report,
            )?;
        }
        Ok(())
    })();
    if result
        .as_ref()
        .is_err_and(|error| error.kind() == io::ErrorKind::Interrupted)
        && initial == snapshot.stamp
        && snapshot.current().is_ok()
        && progress.has_work()
    {
        progress.save(root)?;
    } else if result.is_ok() {
        progress.reset(root)?;
    }
    result
}

fn read_high_water(root: &Path) -> io::Result<Option<CaptureId>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(NO_FOLLOW)
        .open(root.join("id-high-water"))
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    ordinary(&file, false)?;
    let mut contents = String::new();
    file.take(128).read_to_string(&mut contents)?;
    CaptureId::parse(contents.trim())
        .filter(|id| id.to_text() == contents.trim())
        .map(Some)
        .ok_or_else(|| repair("invalid capture ID high-water mark"))
}

#[derive(Serialize, Deserialize)]
struct Clock {
    wall: u64,
    uptime: u64,
}

fn uptime() -> u64 {
    // SAFETY: GetTickCount64 reads the system's elapsed-time counter.
    unsafe { GetTickCount64() }
}

fn policy_time(root: &Path, now: u64, newest_id: u64) -> io::Result<(u64, bool)> {
    let path = root.join(CLOCK);
    let ticks = uptime();
    let Some(previous) = read_state::<Clock>(&path)? else {
        write_state(
            &path,
            &Clock {
                wall: now,
                uptime: ticks,
            },
        )?;
        return Ok((now.min(newest_id), false));
    };
    let predicted = previous
        .wall
        .saturating_add(ticks.saturating_sub(previous.uptime));
    if ticks < previous.uptime || now.abs_diff(predicted) > CLOCK_DRIFT || newest_id > now {
        // Keep the previous trusted anchor. Repeated runs cannot ratify a clock jump.
        return Ok((previous.wall.min(now), false));
    }
    // Never increase the trusted clock by more than elapsed monotonic time.
    let trusted = now.min(predicted);
    write_state(
        &path,
        &Clock {
            wall: trusted,
            uptime: ticks,
        },
    )?;
    Ok((trusted, true))
}

fn markers(root: &Path, poll: &impl Fn() -> io::Result<()>) -> io::Result<BTreeSet<CaptureId>> {
    let mut blocked = BTreeSet::new();
    let tmp = root.join("tmp");
    let _tmp = match pin_directory(&tmp, 0, SHARE) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(blocked),
        Err(error) => return Err(error),
    };
    for entry in fs::read_dir(tmp)? {
        poll()?;
        let entry = entry?;
        let name = entry.file_name();
        let Some((id, suffix)) = name.to_str().and_then(|name| name.split_once('.')) else {
            continue;
        };
        let Some(id) = CaptureId::parse(id) else {
            continue;
        };
        if suffix.eq_ignore_ascii_case(recording::MARKER_EXTENSION)
            && recording::lease_held(&entry.path())?
        {
            return Err(yielded("a recording or recovery lease is active"));
        }
        if [
            recording::MARKER_EXTENSION,
            crate::recovery::OFFER_EXTENSION,
            "pending",
            "discard",
            "recording-discard",
            "recording-no-export",
            "export-stage",
            "compress",
        ]
        .iter()
        .any(|known| suffix.eq_ignore_ascii_case(known))
        {
            blocked.insert(id);
        }
    }
    Ok(blocked)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Member {
    name: String,
    identity: Identity,
    bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Folder {
    visit: Visit,
    kind: CaptureKind,
    members: Vec<Member>,
}

fn allowed(kind: &CaptureKind, name: &str) -> bool {
    let names: &[&str] = match kind {
        CaptureKind::Screenshot => &[
            "original.png",
            "meta.txt",
            "pointer.png",
            "exact.png",
            "original.jxr",
            "objects.txt",
            "thumb.png",
        ],
        CaptureKind::Recording => &[
            crate::CLIP_FILE,
            "meta.txt",
            "cuts.txt",
            "cuts.txt.lock",
            "cuts.txt.corrupt",
            "strip.png",
            crate::THUMBNAIL,
            crate::THUMBNAIL_FAILURES,
            crate::LEGACY_THUMBNAIL_MARKER,
            crate::completion::THUMBNAIL_TIMEOUTS,
            crate::completion::THUMBNAIL_LOCK,
        ],
        CaptureKind::Other(_) => return false,
    };
    names.iter().any(|known| name.eq_ignore_ascii_case(known))
}

fn read_members(
    path: &Path,
    kind: &CaptureKind,
    delete: bool,
    check: &impl Fn() -> io::Result<()>,
) -> io::Result<Vec<(Member, File)>> {
    let mut files = Vec::new();
    let mut identities = BTreeSet::new();
    let mut names = BTreeSet::new();
    for item in fs::read_dir(path)? {
        check()?;
        let item = item?;
        let name = item
            .file_name()
            .into_string()
            .map_err(|_| io::Error::other("unexpected non-text member name"))?;
        if !allowed(kind, &name) || !names.insert(name.to_ascii_lowercase()) {
            return Err(io::Error::other(format!(
                "unexpected capture member {name:?}"
            )));
        }
        let access = FILE_READ_DATA.0 | if delete { DELETE.0 } else { 0 };
        let file = OpenOptions::new()
            .access_mode(access)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(NO_FOLLOW)
            .open(item.path())?;
        let meta = ordinary(&file, false)?;
        let standard = file_standard(&file)?;
        let identity = identity(&file)?;
        if standard.NumberOfLinks != 1 || standard.DeletePending || !identities.insert(identity) {
            return Err(io::Error::other(format!(
                "unverified ownership of member {name:?}"
            )));
        }
        if meta.permissions().readonly() {
            return Err(io::Error::other(format!(
                "read-only capture member {name:?}"
            )));
        }
        let bytes = file_allocated(&file, &standard)?;
        files.push((
            Member {
                name,
                identity,
                bytes,
            },
            file,
        ));
    }
    Ok(files)
}

struct Intent {
    id: CaptureId,
    root: Identity,
    folder: Folder,
}

impl Intent {
    fn record(&self) -> Record {
        let mut extra = vec![
            journal::RETENTION_INTENT.into(),
            self.folder.visit.path.to_string_lossy().into_owned(),
            self.folder.kind.to_text().into(),
            self.root.0.to_string(),
            self.root.1.to_string(),
        ];
        for (volume, index) in &self.folder.visit.ancestry {
            extra.extend([volume.to_string(), index.to_string()]);
        }
        for member in &self.folder.members {
            extra.extend([
                member.name.clone(),
                member.identity.0.to_string(),
                member.identity.1.to_string(),
            ]);
        }
        Record::Deleted { id: self.id, extra }
    }

    fn parse(id: CaptureId, extra: &[String]) -> io::Result<Self> {
        let invalid = || io::Error::other("retention intent lacks a verified member manifest");
        let [tag, path, kind, root_volume, root_file, dirs @ ..] = extra else {
            return Err(invalid());
        };
        if tag != journal::RETENTION_INTENT || dirs.len() < 8 || !(dirs.len() - 8).is_multiple_of(3)
        {
            return Err(invalid());
        }
        let path = reserved_path(path, id).ok_or_else(invalid)?;
        let kind = CaptureKind::parse(kind);
        if matches!(kind, CaptureKind::Other(_)) {
            return Err(invalid());
        }
        let parse_pair = |vol: &str, index: &str| -> io::Result<Identity> {
            let pair = (
                vol.parse().map_err(|_| invalid())?,
                index.parse().map_err(|_| invalid())?,
            );
            if pair.1 == 0 {
                return Err(invalid());
            }
            Ok(pair)
        };
        let ancestry = dirs[..8]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| parse_pair(&pair[0], &pair[1]))
            .collect::<io::Result<Vec<_>>>()?;
        let root = parse_pair(root_volume, root_file)?;
        if ancestry.iter().any(|identity| identity.0 != root.0) {
            return Err(invalid());
        }
        let mut names = BTreeSet::new();
        let mut identities = BTreeSet::new();
        let mut members = Vec::new();
        for member in dirs[8..].as_chunks::<3>().0 {
            let name = &member[0];
            let identity = parse_pair(&member[1], &member[2])?;
            if !allowed(&kind, name)
                || !names.insert(name.to_ascii_lowercase())
                || !identities.insert(identity)
                || identity.0 != ancestry[3].0
            {
                return Err(invalid());
            }
            members.push(Member {
                name: name.clone(),
                identity,
                bytes: 0,
            });
        }
        Ok(Self {
            id,
            root,
            folder: Folder {
                visit: Visit {
                    path: path.into(),
                    ancestry,
                },
                kind,
                members,
            },
        })
    }
}

struct Removal {
    parents: Vec<File>,
    path: PathBuf,
    leaf: Option<File>,
    files: Vec<(Member, File)>,
}

impl Removal {
    fn prepare(
        root: &Path,
        intent: &Intent,
        pending: bool,
        check: &impl Fn() -> io::Result<()>,
    ) -> io::Result<Self> {
        let visit = &intent.folder.visit;
        let text = visit
            .path
            .to_str()
            .ok_or_else(|| io::Error::other("non-text capture path"))?;
        if reserved_path(text, intent.id).is_none() || visit.ancestry.len() != 4 {
            return Err(io::Error::other("invalid capture path proof"));
        }
        let mut path = root.to_owned();
        let mut parents = Vec::new();
        for (index, (part, &expected)) in visit.path.iter().zip(&visit.ancestry).enumerate() {
            check()?;
            path.push(part);
            if index < 3 {
                let access = if index == 2 { GENERIC_WRITE.0 } else { 0 };
                let file = pin_directory(&path, access, FILE_SHARE_READ.0)?;
                same_identity(&file, expected)?;
                parents.push(file);
                continue;
            }
            let leaf = match pin_directory(&path, DELETE.0, FILE_SHARE_READ.0) {
                Ok(file) => file,
                Err(error) if pending && error.kind() == io::ErrorKind::NotFound => {
                    return Ok(Self {
                        parents,
                        path,
                        leaf: None,
                        files: Vec::new(),
                    });
                }
                Err(error) => return Err(error),
            };
            same_identity(&leaf, expected)?;
            let files = read_members(&path, &intent.folder.kind, true, check)?;
            if (!pending && files.len() != intent.folder.members.len())
                || files.iter().any(|(current, _)| {
                    !intent.folder.members.iter().any(|member| {
                        current.name.eq_ignore_ascii_case(&member.name)
                            && current.identity == member.identity
                            && (pending || current.bytes == member.bytes)
                    })
                })
            {
                return Err(io::Error::other(
                    "capture has a new, replaced, or changed member",
                ));
            }
            return Ok(Self {
                parents,
                path,
                leaf: Some(leaf),
                files,
            });
        }
        Err(io::Error::other("incomplete directory identity proof"))
    }

    fn verify_names(&self) -> io::Result<()> {
        if self.leaf.is_none() {
            return Ok(());
        }
        let mut count = 0;
        for entry in fs::read_dir(&self.path)? {
            let name = entry?.file_name();
            count += 1;
            if !name.to_str().is_some_and(|name| {
                self.files
                    .iter()
                    .any(|(member, _)| name.eq_ignore_ascii_case(&member.name))
            }) {
                return Err(io::Error::other(
                    "capture membership changed during deletion",
                ));
            }
        }
        if count != self.files.len() {
            return Err(io::Error::other(
                "capture membership changed during deletion",
            ));
        }
        Ok(())
    }

    fn apply(
        mut self,
        check: &impl Fn() -> io::Result<()>,
        checkpoint: &dyn Fn(Step) -> io::Result<()>,
    ) -> io::Result<()> {
        while !self.files.is_empty() {
            check()?;
            self.verify_names()?;
            let (_, file) = self.files.pop().expect("files remain");
            independent(&file)?;
            delete_on_close(&file)?;
            drop(file);
            checkpoint(Step::File)?;
        }
        self.verify_names()?;
        if let Some(directory) = self.leaf.take() {
            check()?;
            delete_on_close(&directory)?;
            drop(directory);
            checkpoint(Step::Directory)?;
        }
        check()?;
        sync_directory_handle(self.parents.last().expect("capture parent is pinned"))?;
        checkpoint(Step::Flushed)?;
        check()
    }
}

#[cfg(test)]
#[path = "retention_tests.rs"]
mod tests;
