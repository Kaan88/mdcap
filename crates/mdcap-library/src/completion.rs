//! Durable, retryable flat copies of finished recordings (plan step R20).
//!
//! Finishing a recording journals `Finished` and leaves `export.pending` beside the clip: the
//! intent to copy it to the user's folder exactly once. A completion process carries the intent
//! out in steps, each of which a crash can interrupt, and a later attempt reconciles:
//!
//! 1. Under the journal lock: the recording is finished, not discarded and not yet exported,
//!    and `export.pending` is read. Its first form only says `pending`; it is replaced by an
//!    intent that names the stage before that stage exists.
//! 2. With no lock held: the space check, the copy to the hidden stage and its sync.
//! 3. Under the journal lock: check again, record the final name in the intent, rename the
//!    stage to it (never over a file that exists) and journal `Exported`.
//!
//! After an interruption a stage that is not whole is deleted and made again. A stage that is
//! whole is renamed. When the stage is gone and the final file has the clip's length, the
//! rename happened and only `Exported` is missing; when both are gone the clip is copied
//! again. File IDs are compared only on volumes that keep them across a rename.
//!
//! The journal lock is never held across the copy, its sync or the space check, so a
//! screenshot never waits on an export. A lock of the recording's own (`tmp/<id>.export.lock`)
//! serializes the exporters of one clip. A copy is attempted only while `export.pending`
//! exists, so a recording finished before this step existed is never copied.
//!
//! Completion failures are appended to `<library>/completion.log`: completion runs where
//! nothing reads a standard error.

use crate::{
    CLIP_FILE, FreeSpace, START_FREE_BYTES, append, journal_tail, open_journal_lock, sync_dir,
    write_through,
};
use mdcap_model::{
    ids::CaptureId,
    journal::{self, CaptureKind, Record},
    names,
};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// The intent file beside a clip whose folder copy is still owed.
pub const PENDING: &str = "export.pending";
/// The frame the shell gives for a finished clip.
pub const THUMBNAIL: &str = "thumb.png";
/// The thumbnail's temporary while it is written.
pub const THUMBNAIL_TEMP: &str = "thumb.pending.png";
/// Written when a retry could not get a thumbnail, so no later pass asks again.
pub const THUMBNAIL_UNAVAILABLE: &str = "thumb.unavailable";
/// Where completion writes what went wrong.
const LOG: &str = "completion.log";
/// The extension of a recording's export lock in `tmp`.
const LEASE: &str = "export.lock";

/// How long an export waits for the journal lock, and for another export of its recording.
const LOCK_WAIT: Duration = Duration::from_secs(5);
/// Left free on another volume after the copy, so the folder is not filled to its last byte.
const OTHER_VOLUME_MARGIN: u64 = 64 << 20;
/// Final names tried before the copy is given up.
const MAX_NAMES: usize = 10_000;
/// Copies made in one attempt before the stage is given up as doomed.
const MAX_COPIES: usize = 4;
const CHUNK: u64 = 1 << 20;

// The same-volume margin must leave room for a recording to start again at once.
const _: () = assert!(START_FREE_BYTES >= crate::LOW_DISK_BYTES);

/// An export is durable, was left for a later attempt, or was never asked for.
#[derive(Debug, PartialEq, Eq)]
pub enum ExportOutcome {
    /// The copy is complete and journaled: this is the file in the folder.
    Exported(PathBuf),
    /// Still pending: the folder's volume has not room for the copy.
    Pending,
    /// The recording has no `export.pending`: nothing asked for a copy.
    NotPending,
}

/// What completion still owes a finished recording.
#[derive(Debug, PartialEq, Eq)]
pub struct PendingCompletion {
    pub id: CaptureId,
    pub directory: PathBuf,
    /// `export.pending` is there: the folder copy is still owed.
    pub export: bool,
    /// No thumbnail yet, and no retry has failed to get one.
    pub thumbnail: bool,
}

/// The points of an export at which a test can stop it, as a crash would.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// The intent names the stage; the stage does not exist yet.
    Intent,
    /// The stage is written and synced.
    Staged,
    /// The intent names the final file; the stage still has its temporary name.
    Target,
    /// The final file exists; `Exported` is not journaled.
    Renamed,
    /// `Exported` is journaled; `export.pending` is still there.
    Exported,
}

/// Appends one line to the library's completion log. Completion runs in processes with no
/// standard output, so this is where its failures go; it never fails itself.
pub fn completion_log(root: &Path, line: &str) {
    let write = || -> io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(root.join(LOG))?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |passed| passed.as_millis());
        let line = line
            .split(['\r', '\n'])
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if line.is_empty() {
            return Ok(());
        }
        writeln!(file, "{now} {line}")
    };
    let _ = write();
}

/// Writes the intent to copy a finished recording to the folder. Called while `Finished` is
/// journaled; when it fails that must not fail the recording (see [`completion_log`]).
pub fn mark_export_pending(directory: &Path) -> io::Result<()> {
    let pending = directory.join(PENDING);
    if !pending.exists() {
        match write_through(directory, &pending, b"pending\n", false, false) {
            Ok(()) => sync_dir(directory)?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Records that a retry could not get a clip's thumbnail, so no later pass asks again.
pub fn mark_thumbnail_unavailable(directory: &Path) -> io::Result<()> {
    match write_through(
        directory,
        &directory.join(THUMBNAIL_UNAVAILABLE),
        b"",
        false,
        false,
    ) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        written => written,
    }
}

/// One pass over the journal and the capture folders: the finished recordings whose
/// completion is not done. The journal is read once; a folder that cannot be read is skipped
/// and never ends the list.
pub fn pending_completions(root: &Path) -> io::Result<Vec<PendingCompletion>> {
    let bytes = match fs::read(root.join("journal.txt")) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let replay = journal::replay(&String::from_utf8_lossy(&bytes));
    if replay.newer_than_known {
        return Err(io::Error::other(
            "The capture journal belongs to a newer mdcap",
        ));
    }
    let finished: BTreeSet<CaptureId> = replay
        .captures
        .iter()
        .filter(|capture| capture.kind == CaptureKind::Recording && capture.finished.is_some())
        .map(|capture| capture.id)
        .collect();
    let mut pending = Vec::new();
    collect_pending(root, root, 0, &finished, &mut pending);
    Ok(pending)
}

/// Walks `yyyy/mm/dd/<capture>`; a folder that cannot be read is skipped, never fatal. A
/// recording whose discard is pending is left for the discard to remove.
fn collect_pending(
    root: &Path,
    path: &Path,
    depth: usize,
    finished: &BTreeSet<CaptureId>,
    out: &mut Vec<PendingCompletion>,
) {
    let Ok(entries) = fs::read_dir(path) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !metadata.is_dir() || crate::is_reparse_point(&metadata) {
            continue;
        }
        let Some(name) = entry.file_name().into_string().ok() else {
            continue;
        };
        if depth == 3 {
            let Some(id) = crate::capture_dir_id(&name) else {
                continue;
            };
            if !finished.contains(&id)
                || crate::recording::discard_pending(root, id).unwrap_or(true)
            {
                continue;
            }
            let export = path.join(PENDING).is_file() && path.join(CLIP_FILE).is_file();
            let thumbnail =
                !path.join(THUMBNAIL).is_file() && !path.join(THUMBNAIL_UNAVAILABLE).is_file();
            if export || thumbnail {
                out.push(PendingCompletion {
                    id,
                    directory: path,
                    export,
                    thumbnail,
                });
            }
        } else if crate::digits(&name, if depth == 0 { 4 } else { 2 }) {
            collect_pending(root, &path, depth + 1, finished, out);
        }
    }
}

/// Copy a finished recording to `destination`. Call on a worker; nothing here waits on the
/// recorder. `stem` is the file name without `.mp4`, and nothing in the folder is replaced.
/// A copy is attempted only while `export.pending` is in the recording's folder.
pub fn export_recording(
    root: &Path,
    directory: &Path,
    id: CaptureId,
    destination: &Path,
    stem: &str,
    space: &dyn FreeSpace,
) -> io::Result<ExportOutcome> {
    export_with(
        root,
        directory,
        id,
        destination,
        stem,
        space,
        stable_identity,
        LOCK_WAIT,
        |_| Ok(()),
    )
}

// The test seams (identity, wait, checkpoint) are what take this past seven arguments.
#[allow(clippy::too_many_arguments)]
fn export_with(
    root: &Path,
    directory: &Path,
    id: CaptureId,
    destination: &Path,
    stem: &str,
    space: &dyn FreeSpace,
    identity: fn(&File) -> Option<Identity>,
    wait: Duration,
    mut checkpoint: impl FnMut(Step) -> io::Result<()>,
) -> io::Result<ExportOutcome> {
    if !is_leaf(stem) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid recording name",
        ));
    }
    let _lease = Lease::acquire(root, id, wait)?;
    let clip = directory.join(CLIP_FILE);
    let pending = directory.join(PENDING);
    let (length, mut intent) = {
        // (1) Locked: the journal's answer and the intent. Nothing slow happens here.
        let _lock = lock(root, wait)?;
        let standing = standing(root, id)?;
        if !matches!(standing, Standing::Owed) {
            return Ok(finished_with(standing, destination, directory));
        }
        if !pending.is_file() {
            return Ok(ExportOutcome::NotPending);
        }
        let length = fs::metadata(&clip)?.len();
        let intent = match read_intent(&pending)? {
            Some(intent) => intent,
            None => {
                // The stage is named before it can exist, so a later attempt always knows
                // which file in the folder is this export's.
                let intent = Intent::staging(id);
                write_intent(directory, &pending, &intent)?;
                intent
            }
        };
        (length, intent)
    };
    let mut taken = Vec::new();
    let mut stage_guard = Stage::default();
    for _ in 0..MAX_COPIES {
        let stage = destination.join(&intent.stage);
        if intent.identity == INCOMPLETE {
            // Unlocked: the space check, the copy and its sync.
            fs::create_dir_all(destination)?;
            crate::remove(&stage)?; // Left by an interrupted copy.
            checkpoint(Step::Intent)?;
            // On the library's own volume the copy must leave room for the next recording.
            let margin = if space.same_volume(root, destination) {
                START_FREE_BYTES
            } else {
                OTHER_VOLUME_MARGIN
            };
            if space.free_bytes(destination)? < length.saturating_add(margin) {
                return Ok(ExportOutcome::Pending);
            }
            stage_guard.arm(&stage);
            stage_copy(&clip, &stage, length)?;
            intent.identity = identity(&File::open(&stage)?).unwrap_or(UNAVAILABLE);
        }
        checkpoint(Step::Staged)?;
        if !is_our_copy(&stage, length, intent.identity, identity)? {
            // There is no whole stage: the rename already happened, or the copy is simply
            // gone and has to be made again.
            crate::remove(&stage)?;
            let target = destination.join(&intent.target);
            if !intent.target.is_empty()
                && is_our_copy(&target, length, intent.identity, identity)?
            {
                // The rename happened before the interruption; only `Exported` is missing.
                let _lock = lock(root, wait)?;
                let standing = standing(root, id)?;
                return Ok(match standing {
                    Standing::Owed => {
                        crate::reveal(&target)?;
                        sync_dir(destination)?;
                        journal_exported(root, id, &target)?;
                        let _ = fs::remove_file(&pending);
                        ExportOutcome::Exported(target)
                    }
                    _ => finished_with(standing, destination, directory),
                });
            }
            // Both the stage and the final file are gone: copy again.
            let _lock = lock(root, wait)?;
            let standing = standing(root, id)?;
            if !matches!(standing, Standing::Owed) {
                return Ok(finished_with(standing, destination, directory));
            }
            intent = Intent {
                target: String::new(),
                identity: INCOMPLETE,
                stage: intent.stage,
            };
            write_intent(directory, &pending, &intent)?;
            taken.clear();
            continue;
        }
        // The stage is whole: give it a name nothing in the folder has.
        intent.target = free_name(stem, destination, &mut taken)?;
        let target = destination.join(&intent.target);
        // (2) One locked step: check again, record the name, rename, journal `Exported`.
        let published = {
            let _lock = lock(root, wait)?;
            let standing = standing(root, id)?;
            if !matches!(standing, Standing::Owed) {
                stage_guard.disarm();
                crate::remove(&stage)?;
                return Ok(finished_with(standing, destination, directory));
            }
            write_intent(directory, &pending, &intent)?;
            // The intent is complete: from here a failure keeps the stage for the retry.
            stage_guard.disarm();
            checkpoint(Step::Target)?;
            match crate::publish(&stage, &target, false) {
                Ok(()) => {
                    checkpoint(Step::Renamed)?;
                    crate::reveal(&target)?;
                    sync_dir(destination)?;
                    journal_exported(root, id, &target)?;
                    checkpoint(Step::Exported)?;
                    let _ = fs::remove_file(&pending);
                    true
                }
                // The name was taken in the window between the search and the rename.
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
                Err(error) => return Err(error),
            }
        };
        if published {
            return Ok(ExportOutcome::Exported(target));
        }
        taken.push(intent.target.clone());
    }
    Err(io::Error::other("The export stage keeps disappearing"))
}

/// The journal's answer for a recording whose export is attempted. The caller holds the
/// journal lock.
enum Standing {
    /// Finished, not discarded and not yet exported.
    Owed,
    /// Already journaled as exported, whatever the folder holds.
    Exported(String),
    /// Discarded, deleted or not a finished recording: nothing will ever be exported.
    Gone,
}

fn standing(root: &Path, id: CaptureId) -> io::Result<Standing> {
    if crate::recording::discard_pending(root, id)? {
        return Ok(Standing::Gone);
    }
    Ok(match crate::capture_by_id(root, id)? {
        Some(capture)
            if capture.kind == CaptureKind::Recording && capture.finished.is_some() =>
        {
            match capture.copied_to {
                Some(path) => Standing::Exported(path),
                None => Standing::Owed,
            }
        }
        _ => Standing::Gone,
    })
}

/// Ends an export that nothing will retry (the recording is exported, discarded or deleted):
/// its stage and its intent go. The caller holds the journal lock.
fn finished_with(
    standing: Standing,
    destination: &Path,
    directory: &Path,
) -> ExportOutcome {
    let pending = directory.join(PENDING);
    if let Ok(Some(intent)) = read_intent(&pending) {
        let _ = crate::remove(&destination.join(intent.stage));
    }
    let _ = crate::remove(&pending);
    match standing {
        Standing::Exported(path) => ExportOutcome::Exported(PathBuf::from(path)),
        _ => ExportOutcome::NotPending,
    }
}

fn journal_exported(root: &Path, id: CaptureId, target: &Path) -> io::Result<()> {
    let (mut journal, tail) = journal_tail(root)?;
    append(
        &mut journal,
        &tail,
        [Record::Exported {
            id,
            path: target.to_string_lossy().into_owned(),
            extra: vec![],
        }],
    )
}

/// Copies exactly `length` bytes into a new hidden stage and syncs it, in bounded pieces and
/// at background I/O priority. No journal lock is held.
fn stage_copy(clip: &Path, stage: &Path, length: u64) -> io::Result<()> {
    let _background = crate::recovery::BackgroundScan::enter();
    let mut input = File::open(clip)?;
    let mut output = crate::create_temp(stage, true)?;
    let mut buffer = vec![0u8; CHUNK as usize];
    let mut left = length;
    while left > 0 {
        let piece = &mut buffer[..left.min(CHUNK) as usize];
        input.read_exact(piece)?;
        output.write_all(piece)?;
        left -= piece.len() as u64;
    }
    output.sync_all()
}

/// The first `stem.mp4`, `stem (2).mp4` ... that the folder does not hold. Names found taken
/// stay remembered across the search and across renames that lost the race, and the search is
/// bounded. An error other than a missing file is reported, never taken as a free name.
fn free_name(stem: &str, destination: &Path, taken: &mut Vec<String>) -> io::Result<String> {
    loop {
        let name = unused_name(&format!("{stem}.mp4"), taken)
            .ok_or_else(|| io::Error::other("Too many recording copies"))?;
        if !destination.join(&name).try_exists()? {
            return Ok(name);
        }
        taken.push(name);
    }
}

/// `name`, or the first `name (n)` not among `taken`; `None` once too many are taken.
fn unused_name(name: &str, taken: &[String]) -> Option<String> {
    (taken.len() < MAX_NAMES).then(|| {
        let existing: Vec<&str> = taken.iter().map(String::as_str).collect();
        names::unique(name, &existing)
    })
}

/// A plain file name: no separator, no folder shortcut, no line break, short enough to add to
/// a folder path.
fn is_leaf(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name.len() <= 200
        && !name.contains(['/', '\\', '\n', '\r', '\0'])
}

/// Whether a file is the one an intent recorded. The length is checked by the caller; a file
/// ID counts only when the volume gave one at both ends, because elsewhere a rename can
/// change it.
fn same_file(expected: Identity, actual: Option<Identity>) -> bool {
    match (expected, actual) {
        (UNAVAILABLE, _) | (_, None) => true,
        (expected, Some(actual)) => expected == actual,
    }
}

/// Whether the file is this export's whole copy. A file that is there but cannot be opened is
/// an error, not a missing copy.
fn is_our_copy(
    path: &Path,
    length: u64,
    expected: Identity,
    identity: fn(&File) -> Option<Identity>,
) -> io::Result<bool> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    Ok(file.metadata()?.len() == length && same_file(expected, identity(&file)))
}

/// The recording's own lock (`tmp/<id>.export.lock`), held for one export attempt so that two
/// completions of one clip never copy, delete or rename the same stage.
struct Lease {
    /// Held only for its lock: closing it releases the lease.
    _held: File,
}

impl Lease {
    fn acquire(root: &Path, id: CaptureId, wait: Duration) -> io::Result<Self> {
        let path = root.join("tmp").join(format!("{id}.{LEASE}"));
        fs::create_dir_all(path.parent().expect("a lock has a parent"))?;
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        lock_within(&file, wait, "another export of this recording")?;
        Ok(Self { _held: file })
    }
}

/// Removes the stage when dropped, for as long as the intent does not yet name a final file.
#[derive(Default)]
struct Stage(Option<PathBuf>);

impl Stage {
    fn arm(&mut self, stage: &Path) {
        self.0 = Some(stage.to_path_buf());
    }
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if let Some(stage) = &self.0 {
            let _ = fs::remove_file(stage);
        }
    }
}

fn lock(root: &Path, wait: Duration) -> io::Result<File> {
    let file = open_journal_lock(root)?;
    lock_within(&file, wait, "the recording journal lock")?;
    Ok(file)
}

/// Takes the exclusive lock on an open file, waiting at most `wait`: `TimedOut` when another
/// holder keeps it longer.
fn lock_within(file: &File, wait: Duration, holder: &str) -> io::Result<()> {
    let deadline = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(
                    Duration::from_millis(10)
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
            }
            Err(error) => {
                let error = io::Error::from(error);
                return Err(if error.kind() == io::ErrorKind::WouldBlock {
                    io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!("Timed out waiting for {holder}"),
                    )
                } else {
                    error
                });
            }
        }
    }
}

/// A file's identity as the intent records it: the volume and the file ID. Two values are
/// reserved: the stage is not whole yet, and the volume gave no ID that survives a rename.
type Identity = (u64, u128);
const INCOMPLETE: Identity = (u64::MAX, u128::MAX);
const UNAVAILABLE: Identity = (0, 0);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Intent {
    /// The hidden temporary in the destination, named before it exists.
    stage: String,
    /// The final name, once chosen and written here.
    target: String,
    /// The stage's identity once it is whole, `INCOMPLETE` before.
    identity: Identity,
}

impl Intent {
    fn staging(id: CaptureId) -> Self {
        Self {
            stage: format!(".mdcap-export-{id}.tmp"),
            target: String::new(),
            identity: INCOMPLETE,
        }
    }

    fn encode(&self) -> String {
        format!(
            "{}\n{}\n{}\n{}\n",
            self.stage, self.target, self.identity.0, self.identity.1
        )
    }

    /// Reads an intent; `None` for the first form of the file, which only says `pending`.
    fn parse(data: &str) -> io::Result<Option<Self>> {
        if data.trim().is_empty() || data.trim() == "pending" {
            return Ok(None);
        }
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "Invalid export intent");
        let mut lines = data.lines();
        let (stage, target) = (lines.next().ok_or_else(bad)?, lines.next().ok_or_else(bad)?);
        let volume = lines.next().ok_or_else(bad)?.parse().map_err(|_| bad())?;
        let file = lines.next().ok_or_else(bad)?.parse().map_err(|_| bad())?;
        if lines.next().is_some()
            || !is_leaf(stage)
            || !(target.is_empty() || is_leaf(target))
            || !stage.starts_with(".mdcap-")
        {
            return Err(bad());
        }
        Ok(Some(Self {
            stage: stage.to_owned(),
            target: target.to_owned(),
            identity: (volume, file),
        }))
    }
}

fn read_intent(pending: &Path) -> io::Result<Option<Intent>> {
    match fs::read_to_string(pending) {
        Ok(data) => Intent::parse(&data),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn write_intent(directory: &Path, pending: &Path, intent: &Intent) -> io::Result<()> {
    write_through(directory, pending, intent.encode().as_bytes(), true, false)?;
    sync_dir(directory)
}

#[cfg(windows)]
fn stable_identity(file: &File) -> Option<Identity> {
    crate::disk::stable_file_identity(file)
}

#[cfg(not(windows))]
fn stable_identity(file: &File) -> Option<Identity> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata().ok()?;
    Some((meta.dev() as u64, u128::from(meta.ino())))
}

#[cfg(test)]
#[path = "completion_tests.rs"]
mod tests;
