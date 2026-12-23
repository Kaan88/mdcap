//! Durable, retryable flat copies of finished recordings (plan step R20).
//!
//! Finishing a recording journals `Finished` and leaves `export.pending` beside the clip: the
//! intent to copy it to the user's folder exactly once. A completion process carries the intent
//! out in steps, each of which a crash can interrupt, and a later attempt reconciles:
//!
//! 1. Check the finished recording under the journal lock.
//! 2. Allocate a new hidden stage, record its identity in a library receipt and copy and
//!    sync it outside the journal lock. The mutable receipt survives capture discard.
//! 3. While holding the recording's publication lock, recheck standing, persist the chosen
//!    name, rename and sync the destination, then journal `Exported`.
//!
//! After an interruption a stage that is not whole is deleted and made again. A stage that is
//! whole is renamed. If the stage is gone, a matching final copy in the original destination
//! can be journaled. If the destination or the copy cannot be verified, retain the receipt.
//!
//! The journal lock is never held across the copy, its sync or the space check, so a
//! screenshot never waits on an export. One library-wide lock (`tmp/export.lock`, an
//! [`ExportLock`]) runs exports one at a time, so two copies never count on the same free
//! space. A copy on the recording volume yields when another recording starts. A copy is
//! attempted only with a durable obligation in `Finished` or a legacy `export.pending`.
//!
//! Where a volume gives no file ID that survives a rename (FAT, exFAT), confirm the final
//! name with a bounded-memory comparison of the file and the library clip.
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
    collections::BTreeMap,
    fs::{self, File},
    hash::{BuildHasher, RandomState},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// The intent file beside a clip whose folder copy is still owed.
pub const PENDING: &str = "export.pending";
pub(crate) const EXPORT_OWED: &str = "export=pending";
/// The frame the shell gives for a finished clip.
pub const THUMBNAIL: &str = "thumb.png";
/// The thumbnail's temporary while it is written.
#[cfg(all(test, windows))]
pub const THUMBNAIL_TEMP: &str = "thumb.pending.png";
/// How many times getting a clip's thumbnail has failed; after [`THUMBNAIL_ATTEMPTS`] no pass
/// asks again.
pub const THUMBNAIL_FAILURES: &str = "thumb.attempts";
pub(crate) const THUMBNAIL_TIMEOUTS: &str = "thumb.timeouts";
const THUMBNAIL_TIMEOUT_LIMIT: u32 = 5;
pub(crate) const THUMBNAIL_LOCK: &str = "thumb.lock";
/// The marker an earlier build wrote after one failure. It is ignored, so those clips are asked
/// for a frame again; a discard still removes it.
pub const LEGACY_THUMBNAIL_MARKER: &str = "thumb.unavailable";
/// Failed attempts at a thumbnail before a clip is left without one.
pub const THUMBNAIL_ATTEMPTS: u32 = 3;
/// Where completion writes what went wrong.
const LOG: &str = "completion.log";
/// The library's export lock in `tmp`.
const EXPORT_LOCK: &str = "export.lock";

/// How long an export waits for the journal lock.
const LOCK_WAIT: Duration = Duration::from_secs(5);
const EXPORT_WAIT: Duration = Duration::from_secs(120);
/// The copy checks the free space again after this many chunks, and once at its end.
const SPACE_CHECK_CHUNKS: u64 = 64;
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
    /// Still pending: the folder's volume has not room for the copy, or lost it during it.
    Pending,
    /// Still pending: a recording needs this volume.
    DeferredForRecording,
    /// The original destination or a previously published copy cannot be verified.
    DeferredDestination,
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
    /// No thumbnail yet, and fewer than [`THUMBNAIL_ATTEMPTS`] attempts have failed.
    pub thumbnail: bool,
}

/// The points of an export at which a test can stop it, as a crash would.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// The stage is created and its identity is recorded before it is filled.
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

/// Writes a legacy marker for a finished recording that predates journal obligations.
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

/// Counts one failed attempt at a clip's thumbnail. Written under the journal lock and only
/// while the recording is still finished and not discarded, so nothing is written into a
/// capture that a discard is removing.
pub fn note_thumbnail_failure(root: &Path, directory: &Path, id: CaptureId) -> io::Result<()> {
    note_thumbnail_result(root, directory, id, THUMBNAIL_FAILURES, THUMBNAIL_ATTEMPTS)
}

/// Hangs are counted separately from provider failures because they can reflect system load.
pub fn note_thumbnail_timeout(root: &Path, directory: &Path, id: CaptureId) -> io::Result<()> {
    note_thumbnail_result(
        root,
        directory,
        id,
        THUMBNAIL_TIMEOUTS,
        THUMBNAIL_TIMEOUT_LIMIT,
    )
}

fn note_thumbnail_result(
    root: &Path,
    directory: &Path,
    id: CaptureId,
    name: &str,
    limit: u32,
) -> io::Result<()> {
    let _lock = lock(root, LOCK_WAIT)?;
    if !matches!(
        standing(root, id)?,
        Standing::Owed(_) | Standing::Exported(_)
    ) {
        return Ok(());
    }
    let count = thumbnail_count(directory, name)?
        .saturating_add(1)
        .min(limit);
    write_through(
        directory,
        &directory.join(name),
        format!("{count}\n").as_bytes(),
        true,
        false,
    )
}

fn thumbnail_count(directory: &Path, name: &str) -> io::Result<u32> {
    match fs::read_to_string(directory.join(name)) {
        Ok(text) => text
            .trim()
            .parse()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error),
    }
}

pub fn thumbnail_needed(directory: &Path) -> io::Result<bool> {
    Ok(!directory.join(THUMBNAIL).try_exists()?
        && thumbnail_count(directory, THUMBNAIL_FAILURES)? < THUMBNAIL_ATTEMPTS
        && thumbnail_count(directory, THUMBNAIL_TIMEOUTS)? < THUMBNAIL_TIMEOUT_LIMIT)
}

/// Excludes overlapping thumbnail attempts for a clip. Keep the handle through the attempt
/// and through recording its result.
pub fn claim_thumbnail(root: &Path, directory: &Path, id: CaptureId) -> io::Result<Option<File>> {
    let _journal = lock(root, LOCK_WAIT)?;
    if !thumbnail_needed(directory)?
        || !matches!(
            standing(root, id)?,
            Standing::Owed(_) | Standing::Exported(_)
        )
    {
        return Ok(None);
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join(THUMBNAIL_LOCK))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(error)) => Err(error),
    }
}

/// Whether a recording is being made in this library now (its recorder holds its lease).
pub fn recording_in_progress(root: &Path) -> io::Result<bool> {
    crate::recording::any_recording_lease(root)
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
    let finished: BTreeMap<CaptureId, bool> = replay
        .captures
        .iter()
        .filter(|capture| capture.kind == CaptureKind::Recording && capture.finished.is_some())
        .map(|capture| {
            (
                capture.id,
                capture.copied_to.is_none() && export_owed(capture),
            )
        })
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
    finished: &BTreeMap<CaptureId, bool>,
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
            let Some(&owed) = finished.get(&id) else {
                continue;
            };
            if completion_revoked(root, id).unwrap_or(true)
                || crate::recording::recording_marker_present(root, id).unwrap_or(true)
            {
                continue;
            }
            let export = (owed || path.join(PENDING).is_file()) && path.join(CLIP_FILE).is_file();
            let thumbnail = thumbnail_needed(&path).unwrap_or_else(|error| {
                completion_log(root, &format!("{id}: thumbnail count: {error}"));
                false
            });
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
/// Only the holder of the library's [`ExportLock`] can carry out a journal obligation or
/// legacy `export.pending` marker.
///
/// The destination is the decision recorded when the recording was taken. Before anything
/// is created in it, the folder must still be the directory that decision identified; when
/// it is not (another disk under the same letter, a folder deleted and made again, a volume
/// that is away) nothing is created and the export stays owed, with the recording in the
/// library.
pub fn export_recording(
    lock: &ExportLock,
    root: &Path,
    directory: &Path,
    id: CaptureId,
    destination: &crate::CopyDestination,
    stem: &str,
    space: &dyn FreeSpace,
) -> io::Result<ExportOutcome> {
    export_with(
        lock,
        root,
        directory,
        id,
        &destination.folder,
        Some(destination.identity()),
        stem,
        space,
        stable_identity,
        LOCK_WAIT,
        |_| Ok(()),
    )
}

/// Retire what a recording that is already exported or discarded left behind (its marker and
/// receipt), whatever its folder-copy record says, so a marker that outlived its copy is not
/// kept for ever. `None` when the copy is still owed and nothing was touched.
pub fn retire_inactive(
    exporting: &ExportLock,
    root: &Path,
    directory: &Path,
    id: CaptureId,
) -> io::Result<Option<ExportOutcome>> {
    exporting.check_root(root)?;
    let standing = {
        let _journal = lock(root, LOCK_WAIT)?;
        standing(root, id)?
    };
    match standing {
        Standing::Owed(_) => Ok(None),
        inactive => finish_inactive(inactive, root, directory, id).map(Some),
    }
}

/// The export to a plain path, for tests of everything but the destination's identity.
#[cfg(test)]
pub(crate) fn export_unverified(
    lock: &ExportLock,
    root: &Path,
    directory: &Path,
    id: CaptureId,
    destination: &Path,
    stem: &str,
    space: &dyn FreeSpace,
) -> io::Result<ExportOutcome> {
    export_with(
        lock,
        root,
        directory,
        id,
        destination,
        None,
        stem,
        space,
        stable_identity,
        LOCK_WAIT,
        |_| Ok(()),
    )
}

/// A folder's identity for [`crate::CopyDestination`].
pub(crate) fn folder_identity(path: &Path) -> io::Result<Identity> {
    directory_identity(path)
}

// The test seams (identity, wait, checkpoint) are what take this past seven arguments.
#[allow(clippy::too_many_arguments)]
fn export_with(
    exporting: &ExportLock,
    root: &Path,
    directory: &Path,
    id: CaptureId,
    destination: &Path,
    expected: Option<Identity>,
    stem: &str,
    space: &dyn FreeSpace,
    identity: fn(&File) -> Option<Identity>,
    wait: Duration,
    mut checkpoint: impl FnMut(Step) -> io::Result<()>,
) -> io::Result<ExportOutcome> {
    exporting.check_root(root)?;
    if !is_leaf(&format!("{stem} ({MAX_NAMES}).mp4")) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid recording name",
        ));
    }
    let destination = std::path::absolute(destination)?;
    let clip = directory.join(CLIP_FILE);
    let pending = directory.join(PENDING);
    let receipt = receipt_path(root, id);
    let initial = {
        let _journal = lock(root, wait)?;
        standing(root, id)?
    };
    let Standing::Owed(durable) = initial else {
        return finish_inactive(initial, root, directory, id);
    };
    if !durable && !pending.is_file() && !receipt.is_file() {
        return Ok(ExportOutcome::NotPending);
    }
    // The first check runs before any destination mutation, including reconciliation.
    if recording_in_progress(root)? {
        return Ok(ExportOutcome::DeferredForRecording);
    }
    let length = fs::metadata(&clip)?.len();
    let mut intent = match load_intent(root, directory, id) {
        Err(error) if durable && !receipt.try_exists()? => {
            completion_log(root, &format!("{id}: legacy pending marker: {error}"));
            None
        }
        intent => intent?,
    };
    if let Some(previous) = intent.take() {
        let saved = previous.destination.as_deref().unwrap_or(&destination);
        let available = destination_available(saved, previous.destination_identity);
        let stage = saved.join(&previous.stage);
        if available && owned_stage(&stage, &previous, identity)? {
            if previous.identity != INCOMPLETE
                && fs::metadata(&stage)?.len() == length
                && same_directory(saved, &destination)
            {
                intent = Some(previous);
            } else {
                remove_owned_stage(saved, &previous)?;
            }
        } else if !previous.target.is_empty() {
            let target = saved.join(&previous.target);
            let _publication = publication_lock(root, id)?;
            if available {
                match renamed_copy(root, &clip, &target, length, previous.identity, identity)? {
                    Some(true) => {
                        return finish_export(root, directory, id, &target, wait, &mut checkpoint);
                    }
                    None => return Ok(ExportOutcome::DeferredForRecording),
                    Some(false) => {}
                }
            }
            #[cfg(windows)]
            let restart = if !matches!(previous.identity, INCOMPLETE | UNAVAILABLE) {
                use crate::disk::{FileLookup, find_file_by_id, volume_root};
                let volume = previous
                    .volume_root
                    .clone()
                    .or_else(|| saved.ancestors().find_map(volume_root));
                if let Some(volume) = volume {
                    match find_file_by_id(&volume, previous.identity, length) {
                        FileLookup::Found(path)
                            if !previous.renamed
                                && path
                                    .file_name()
                                    .is_some_and(|name| name == previous.stage.as_str()) =>
                        {
                            retire_moved_stage(&receipt, &previous, &path)?;
                            true
                        }
                        FileLookup::Found(path) => {
                            return finish_export(
                                root,
                                directory,
                                id,
                                &path,
                                wait,
                                &mut checkpoint,
                            );
                        }
                        FileLookup::Recycled => {
                            return record_export(root, directory, id, None, wait, &mut checkpoint);
                        }
                        FileLookup::Missing if previous.renamed => {
                            return record_export(root, directory, id, None, wait, &mut checkpoint);
                        }
                        _ => false,
                    }
                } else {
                    false
                }
            } else {
                false
            };
            #[cfg(not(windows))]
            let restart = false;
            if !restart {
                return defer_destination(root, &receipt, id, previous);
            }
        } else if !available {
            save_detached_cleanup(&receipt, id, &previous)?;
        }
    }

    let mut guard = Stage::default();
    let mut intent = if let Some(intent) = intent {
        intent
    } else {
        match expected {
            // The folder was created when the recording was taken. It is not created
            // again here: what stands at the path now must be that directory.
            Some(expected) => {
                if !destination_available(&destination, Some(expected)) {
                    completion_log(
                        root,
                        &format!(
                            "{id}: {} is not the folder chosen when the recording was taken; \
                             kept in the library, the folder copy stays owed",
                            destination.display()
                        ),
                    );
                    return Ok(ExportOutcome::DeferredDestination);
                }
            }
            None => fs::create_dir_all(&destination)?,
        }
        let shared = space.same_volume(root, &destination);
        let margin = if shared {
            START_FREE_BYTES
        } else {
            OTHER_VOLUME_MARGIN
        };
        let room = |left: u64| {
            let available = space.free_bytes(&destination)?;
            Ok(if recording_in_progress(root)? {
                Some(ExportOutcome::DeferredForRecording)
            } else if available < left.saturating_add(margin) {
                Some(ExportOutcome::Pending)
            } else {
                None
            })
        };
        if let Some(outcome) = room(length)? {
            return Ok(outcome);
        }
        let destination_identity = directory_identity(&destination)?;
        let (path, mut file) = allocate_stage(&destination, id)?;
        let owned = named_identity(&file)?;
        guard.arm(&path, owned);
        let mut intent = Intent {
            stage: path.file_name().unwrap().to_string_lossy().into_owned(),
            stage_identity: Some(owned),
            destination_identity: Some(destination_identity),
            #[cfg(windows)]
            volume_root: crate::disk::volume_root(&destination),
            ..Intent::staging(id, &destination)
        };
        write_receipt(&receipt, &intent)?;
        guard.track_receipt(&receipt);
        checkpoint(Step::Intent)?;
        if let Some(outcome) = stage_copy(&clip, &mut file, length, room)? {
            return Ok(outcome);
        }
        // Ensure the file's name and data are durable before recording a chosen final name.
        sync_dir(&destination)?;
        intent.identity = identity(&file).unwrap_or(UNAVAILABLE);
        intent
    };
    checkpoint(Step::Staged)?;
    let destination = intent
        .destination
        .as_deref()
        .unwrap_or(&destination)
        .to_path_buf();
    let stage = destination.join(&intent.stage);
    let publish_directory = export_publish_directory(&destination);

    // Discard and publication serialize per recording. The journal is held only for the
    // local standing checks and event append. Destination operations may take much longer.
    let _publication = publication_lock(root, id)?;
    let before_publish = {
        let _journal = lock(root, wait)?;
        standing(root, id)?
    };
    if !matches!(before_publish, Standing::Owed(_)) {
        return finish_inactive(before_publish, root, directory, id);
    }
    let mut taken = Vec::new();
    loop {
        intent.target = free_name(stem, &destination, &mut taken)?;
        let target = destination.join(&intent.target);
        let publish_stage = publish_directory.join(&intent.stage);
        let publish_target = publish_directory.join(&intent.target);
        write_receipt(&receipt, &intent)?;
        // The receipt now remembers a synced stage and the final name across a crash.
        guard.disarm();
        checkpoint(Step::Target)?;
        if !owned_stage(&stage, &intent, identity)? {
            return Ok(ExportOutcome::DeferredDestination);
        }
        let current = {
            let _journal = lock(root, wait)?;
            standing(root, id)?
        };
        if !matches!(current, Standing::Owed(_)) {
            return finish_inactive(current, root, directory, id);
        }
        if recording_in_progress(root)? {
            return Ok(ExportOutcome::DeferredForRecording);
        }
        match crate::publish(&publish_stage, &publish_target, false) {
            Ok(()) => {
                intent.renamed = true;
                write_receipt(&receipt, &intent)?;
                return finish_export(root, directory, id, &target, wait, &mut checkpoint);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                taken.push(intent.target.clone());
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(windows)]
fn retire_moved_stage(receipt: &Path, previous: &Intent, path: &Path) -> io::Result<()> {
    let parent = path.parent().expect("a file ID resolves to a file path");
    let mut stage = previous.clone();
    stage.target.clear();
    stage.destination = Some(parent.to_path_buf());
    stage.destination_identity = Some(directory_identity(parent)?);
    // If interrupted during deletion, the durable receipt still describes an unpublished
    // stage, so an absent file is enough to start the copy over.
    write_receipt(receipt, &stage)?;
    remove_owned_stage(parent, &stage)
}

fn export_publish_directory(destination: &Path) -> PathBuf {
    #[cfg(windows)]
    if let Ok(path) = destination.canonicalize() {
        return path;
    }
    destination.to_path_buf()
}

fn same_directory(a: &Path, b: &Path) -> bool {
    a == b
        || a.canonicalize()
            .is_ok_and(|a| b.canonicalize().is_ok_and(|b| a == b))
}

fn destination_available(path: &Path, expected: Option<Identity>) -> bool {
    // A saved location may be unplugged, inaccessible or temporarily offline. Any of
    // those failures means there is no directory identity authorizing reconciliation.
    directory_identity(path).is_ok_and(|actual| expected.is_none_or(|expected| expected == actual))
}

fn defer_destination(
    root: &Path,
    receipt: &Path,
    id: CaptureId,
    mut intent: Intent,
) -> io::Result<ExportOutcome> {
    if !intent.deferred_logged {
        intent.deferred_logged = true;
        write_receipt(receipt, &intent)?;
        completion_log(
            root,
            &format!("{id}: original export could not be verified; keeping it pending"),
        );
    }
    Ok(ExportOutcome::DeferredDestination)
}

fn finish_export(
    root: &Path,
    directory: &Path,
    id: CaptureId,
    target: &Path,
    wait: Duration,
    checkpoint: &mut impl FnMut(Step) -> io::Result<()>,
) -> io::Result<ExportOutcome> {
    checkpoint(Step::Renamed)?;
    {
        let _journal = lock(root, wait)?;
        if !matches!(standing(root, id)?, Standing::Owed(_)) {
            // The final name may already exist. Keep the receipt for reconciliation.
            return Ok(ExportOutcome::NotPending);
        }
    }
    let parent = target.parent().expect("the export has a parent");
    let name = target.file_name().expect("the export has a filename");
    crate::reveal(&export_publish_directory(parent).join(name))?;
    sync_dir(parent)?;
    record_export(root, directory, id, Some(target), wait, checkpoint)
}

fn record_export(
    root: &Path,
    directory: &Path,
    id: CaptureId,
    target: Option<&Path>,
    wait: Duration,
    checkpoint: &mut impl FnMut(Step) -> io::Result<()>,
) -> io::Result<ExportOutcome> {
    let _lock = lock(root, wait)?;
    let standing = standing(root, id)?;
    if !matches!(standing, Standing::Owed(_)) {
        return Ok(ExportOutcome::NotPending);
    }
    journal_exported(root, id, target)?;
    checkpoint(Step::Exported)?;
    let _ = crate::remove(&directory.join(PENDING));
    let _ = crate::remove(&receipt_path(root, id));
    Ok(target.map_or(ExportOutcome::NotPending, |path| {
        ExportOutcome::Exported(path.to_path_buf())
    }))
}

/// The journal's answer for a recording whose export is attempted. The caller holds the
/// journal lock.
enum Standing {
    /// Finished, not discarded and not yet exported.
    Owed(bool),
    /// The host still owns the recording and can accept a discard.
    Leased,
    /// Already journaled as exported, whatever the folder holds.
    Exported(String),
    /// Discarded, deleted or not a finished recording: nothing will ever be exported.
    Gone,
}

fn standing(root: &Path, id: CaptureId) -> io::Result<Standing> {
    if completion_revoked(root, id)? {
        return Ok(Standing::Gone);
    }
    if crate::recording::recording_marker_present(root, id)? {
        return Ok(Standing::Leased);
    }
    Ok(match crate::capture_by_id(root, id)? {
        Some(capture) if capture.kind == CaptureKind::Recording && capture.finished.is_some() => {
            match capture.copied_to {
                Some(path) => Standing::Exported(path),
                None => Standing::Owed(export_owed(&capture)),
            }
        }
        _ => Standing::Gone,
    })
}

pub(crate) fn completion_revoked(root: &Path, id: CaptureId) -> io::Result<bool> {
    Ok(crate::recording::discard_pending(root, id)?
        || crate::recording::discard_export_revocation(root, id).try_exists()?)
}

pub(crate) fn export_owed(capture: &journal::Capture) -> bool {
    capture
        .extras
        .finished
        .iter()
        .any(|field| field == EXPORT_OWED)
}

/// Retires work for an exported or discarded recording. A receipt remains until its
/// destination is reachable so the verified stage can be cleaned up later.
fn finish_inactive(
    standing: Standing,
    root: &Path,
    directory: &Path,
    id: CaptureId,
) -> io::Result<ExportOutcome> {
    if matches!(standing, Standing::Leased) {
        return Ok(ExportOutcome::DeferredForRecording);
    }
    if let Some(intent) = load_intent(root, directory, id)?
        && !cleanup_intent(&intent)?
    {
        return Ok(ExportOutcome::DeferredDestination);
    }
    crate::remove(&directory.join(PENDING))?;
    crate::remove(&receipt_path(root, id))?;
    Ok(match standing {
        Standing::Exported(path) if !path.is_empty() => {
            ExportOutcome::Exported(PathBuf::from(path))
        }
        _ => ExportOutcome::NotPending,
    })
}

fn journal_exported(root: &Path, id: CaptureId, target: Option<&Path>) -> io::Result<()> {
    let (mut journal, tail) = journal_tail(root)?;
    append(
        &mut journal,
        &tail,
        [Record::Exported {
            id,
            path: target.map_or_else(String::new, |path| path.to_string_lossy().into_owned()),
            extra: if target.is_none() {
                vec!["copy_deleted=1".into()]
            } else {
                vec![]
            },
        }],
    )
}

/// Copies exactly `length` bytes into a new hidden stage and syncs it, in bounded pieces and
/// at background I/O priority. No journal lock is held. Every [`SPACE_CHECK_CHUNKS`] chunks and
/// at the end, `room` can give a reason to defer before the stage is synced.
fn stage_copy(
    clip: &Path,
    output: &mut File,
    length: u64,
    room: impl Fn(u64) -> io::Result<Option<ExportOutcome>>,
) -> io::Result<Option<ExportOutcome>> {
    let _background = crate::recovery::BackgroundScan::enter();
    let mut input = File::open(clip)?;
    let mut buffer = vec![0u8; CHUNK as usize];
    let mut left = length;
    let mut chunks = 0u64;
    while left > 0 {
        let piece = &mut buffer[..left.min(CHUNK) as usize];
        input.read_exact(piece)?;
        output.write_all(piece)?;
        left -= piece.len() as u64;
        chunks += 1;
        if (chunks.is_multiple_of(SPACE_CHECK_CHUNKS) || left == 0)
            && let Some(outcome) = room(left)?
        {
            return Ok(Some(outcome));
        }
    }
    output.sync_all()?;
    Ok(None)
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
        && name.encode_utf16().count() <= 255
        && !name.ends_with([' ', '.'])
        && !name.contains([
            '/', '\\', ':', '*', '?', '<', '>', '|', '"', '\n', '\r', '\0',
        ])
}

/// A renamed copy needs a matching stable ID or a byte-for-byte match on volumes where a
/// rename changes file IDs. A same-length replacement alone is insufficient.
fn renamed_copy(
    root: &Path,
    clip: &Path,
    target: &Path,
    length: u64,
    expected: Identity,
    identity: fn(&File) -> Option<Identity>,
) -> io::Result<Option<bool>> {
    let Some(mut file) = open_ordinary(target)? else {
        return Ok(Some(false));
    };
    if file.metadata()?.len() != length || expected == INCOMPLETE {
        return Ok(Some(false));
    }
    if expected != UNAVAILABLE
        && let Some(actual) = identity(&file)
    {
        return Ok(Some(actual == expected));
    }
    let _background = crate::recovery::BackgroundScan::enter();
    let mut source = File::open(clip)?;
    let mut left = length;
    let mut a = vec![0; CHUNK as usize];
    let mut b = vec![0; CHUNK as usize];
    while left > 0 {
        let count = left.min(CHUNK) as usize;
        source.read_exact(&mut a[..count])?;
        file.read_exact(&mut b[..count])?;
        if a[..count] != b[..count] {
            return Ok(Some(false));
        }
        left -= count as u64;
        if (left == 0 || (length - left).is_multiple_of(CHUNK * SPACE_CHECK_CHUNKS))
            && recording_in_progress(root)?
        {
            return Ok(None);
        }
    }
    Ok(Some(true))
}

fn open_ordinary(path: &Path) -> io::Result<Option<File>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !crate::is_reparse_point(&meta) => {}
        Ok(_) => return Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    match File::open(path) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn owned_stage(
    path: &Path,
    intent: &Intent,
    identity: fn(&File) -> Option<Identity>,
) -> io::Result<bool> {
    let Some(file) = open_ordinary(path)? else {
        return Ok(false);
    };
    Ok(if let Some(expected) = intent.stage_identity {
        named_identity(&file)? == expected
    } else {
        identity(&file) == Some(intent.identity)
            && !matches!(intent.identity, INCOMPLETE | UNAVAILABLE)
    })
}

fn remove_owned_stage(directory: &Path, intent: &Intent) -> io::Result<()> {
    let path = directory.join(&intent.stage);
    if let Some(expected) = intent.stage_identity {
        remove_identified(&path, expected)?;
    } else if let Some(file) = open_ordinary(&path)?
        && !matches!(intent.identity, INCOMPLETE | UNAVAILABLE)
        && stable_identity(&file) == Some(intent.identity)
    {
        remove_identified(&path, named_identity(&file)?)?;
    }
    Ok(())
}

fn allocate_stage(destination: &Path, id: CaptureId) -> io::Result<(PathBuf, File)> {
    let random = RandomState::new();
    for n in 0..MAX_COPIES {
        let stage = destination.join(format!(
            "{STAGE_PREFIX}{id}-{:016x}{STAGE_SUFFIX}",
            random.hash_one(n)
        ));
        match crate::create_temp(&stage, true) {
            Ok(file) => return Ok((stage, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "Could not allocate an export stage",
    ))
}

/// The library's export lock (`tmp/export.lock`): exports run one at a time, so no two copies
/// count on the same free space and no two completions of one clip touch the same stage.
pub struct ExportLock {
    /// Held only for its lock: closing it releases the lock.
    _held: File,
    root: PathBuf,
}

impl ExportLock {
    fn check_root(&self, root: &Path) -> io::Result<()> {
        if self.root != std::path::absolute(root)? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Export lock is for another library",
            ));
        }
        Ok(())
    }

    fn open(root: &Path) -> io::Result<File> {
        let path = root.join("tmp").join(EXPORT_LOCK);
        fs::create_dir_all(path.parent().expect("a lock has a parent"))?;
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
    }

    /// Bounds the wait if an earlier exporter is blocked by the destination.
    pub fn acquire(root: &Path) -> io::Result<Self> {
        Self::acquire_within(root, EXPORT_WAIT)
    }

    fn acquire_within(root: &Path, wait: Duration) -> io::Result<Self> {
        let file = Self::open(root)?;
        lock_within(&file, wait, "the library export lock")?;
        Ok(Self {
            _held: file,
            root: std::path::absolute(root)?,
        })
    }

    /// The lock, or `None` while another export holds it.
    pub fn try_acquire(root: &Path) -> io::Result<Option<Self>> {
        let file = Self::open(root)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self {
                _held: file,
                root: std::path::absolute(root)?,
            })),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(error)) => Err(error),
        }
    }
}

/// Serializes publish and discard for one take without holding the journal on foreign I/O.
pub(crate) fn publication_lock(root: &Path, id: CaptureId) -> io::Result<PublicationLock> {
    publication_lock_until(root, id, Instant::now() + LOCK_WAIT)
}

pub(crate) fn publication_lock_until(
    root: &Path,
    id: CaptureId,
    deadline: Instant,
) -> io::Result<PublicationLock> {
    let path = root.join("tmp").join(format!("{id}.export-publish.lock"));
    loop {
        crate::recording::check_deadline(Some(deadline))?;
        {
            // A waiter never keeps an open handle after a failed try, so dropping the owner
            // under the same journal lock cannot split waiters across two lock files.
            let _journal = lock(root, deadline.saturating_duration_since(Instant::now()))?;
            let mut options = fs::OpenOptions::new();
            options.read(true).write(true);
            let (file, owned) = match options.clone().create_new(true).open(&path) {
                Ok(file) => {
                    let identity = named_identity(&file).ok();
                    (file, identity)
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    let metadata = fs::symlink_metadata(&path)?;
                    if !metadata.is_file() || crate::is_reparse_point(&metadata) {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "Invalid publication lock file",
                        ));
                    }
                    (options.open(&path)?, None)
                }
                Err(error) => return Err(error),
            };
            match file.try_lock() {
                Ok(()) => {
                    return Ok(PublicationLock {
                        file: Some(file),
                        root: root.into(),
                        path,
                        owned,
                    });
                }
                Err(fs::TryLockError::WouldBlock) => {}
                Err(fs::TryLockError::Error(error)) => return Err(error),
            }
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Timed out waiting for recording publication",
            ));
        }
        std::thread::sleep(left.min(Duration::from_millis(10)));
    }
}

pub(crate) struct PublicationLock {
    file: Option<File>,
    root: PathBuf,
    path: PathBuf,
    owned: Option<Identity>,
}

impl Drop for PublicationLock {
    fn drop(&mut self) {
        if let Ok(_journal) = lock(&self.root, LOCK_WAIT) {
            if let Some(identity) = self.owned {
                let _ = remove_identified(&self.path, identity);
            }
            drop(self.file.take());
        }
    }
}

/// Cleans only stages named in local, durable export receipts. A filename in another
/// library's destination, regardless of its age, says nothing about who created it.
pub fn sweep_export_stages(exporting: &ExportLock, root: &Path) -> io::Result<usize> {
    exporting.check_root(root)?;
    let mut removed = 0;
    for entry in fs::read_dir(root.join("tmp"))? {
        let done = entry.and_then(|entry| {
            let receipt = entry.path();
            let Some((id, cleanup_only)) = receipt_id(&receipt) else {
                return Ok(false);
            };
            let _publication = publication_lock(root, id)?;
            let standing = {
                let _journal = lock(root, LOCK_WAIT)?;
                standing(root, id)?
            };
            if !cleanup_only && !matches!(standing, Standing::Gone | Standing::Exported(_)) {
                return Ok(false);
            }
            if let Some(intent) = read_intent(&receipt, id)?
                && !cleanup_intent(&intent)?
            {
                return Ok(false);
            }
            crate::remove(&receipt)?;
            Ok(true)
        });
        match done {
            Ok(true) => removed += 1,
            Ok(false) => {}
            Err(error) => completion_log(root, &format!("leftover copy: {error}")),
        }
    }
    Ok(removed)
}

fn save_detached_cleanup(receipt: &Path, id: CaptureId, intent: &Intent) -> io::Result<()> {
    let cleanup = receipt.with_file_name(format!("{id}.{}.export-cleanup", intent.stage));
    write_receipt(&cleanup, intent)?;
    crate::remove(receipt)
}

fn cleanup_intent(intent: &Intent) -> io::Result<bool> {
    let Some(destination) = &intent.destination else {
        // Legacy receipts without a destination cannot establish a cleanup path.
        return Ok(true);
    };
    if intent.stage_identity.is_none() && matches!(intent.identity, INCOMPLETE | UNAVAILABLE) {
        return Ok(true);
    }
    if !destination_available(destination, intent.destination_identity) {
        return Ok(false);
    }
    remove_owned_stage(destination, intent)?;
    Ok(true)
}

/// Moves a legacy stage receipt into local cleanup tracking before discard deletes the
/// capture directory. New receipts already live under tmp and survive discard by design.
pub(crate) fn preserve_export_cleanup(
    root: &Path,
    directory: &Path,
    id: CaptureId,
) -> io::Result<()> {
    let receipt = receipt_path(root, id);
    if receipt.try_exists()? {
        return Ok(());
    }
    match read_intent(&directory.join(PENDING), id) {
        Ok(Some(intent))
            if intent.destination.is_some()
                && !matches!(intent.identity, INCOMPLETE | UNAVAILABLE) =>
        {
            write_receipt(&receipt, &intent)?;
        }
        Err(error) => completion_log(
            root,
            &format!("{id}: unreadable legacy export intent: {error}"),
        ),
        _ => {}
    }
    Ok(())
}

#[derive(Default)]
struct Stage {
    owned: Option<(PathBuf, Identity)>,
    receipt: Option<PathBuf>,
}

impl Stage {
    fn arm(&mut self, path: &Path, identity: Identity) {
        self.owned = Some((path.to_path_buf(), identity));
    }

    fn track_receipt(&mut self, path: &Path) {
        self.receipt = Some(path.to_path_buf());
    }

    fn disarm(&mut self) {
        self.owned = None;
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if let Some((path, identity)) = &self.owned
            && matches!(remove_identified(path, *identity), Ok(true))
            && let Some(receipt) = &self.receipt
        {
            let _ = crate::remove(receipt);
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

/// A stage's name: `.mdcap-export-<id>.tmp`.
const STAGE_PREFIX: &str = ".mdcap-export-";
const STAGE_SUFFIX: &str = ".tmp";

fn stage_name(id: CaptureId) -> String {
    format!("{STAGE_PREFIX}{id}{STAGE_SUFFIX}")
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Intent {
    /// The hidden temporary in the destination, named before it exists.
    stage: String,
    /// The folder the stage is in, so a discard can find it. An intent of an earlier build
    /// does not name it.
    destination: Option<PathBuf>,
    /// The final name, once chosen and written here.
    target: String,
    /// The stage's identity once it is whole, `INCOMPLETE` before.
    identity: Identity,
    /// Identity of the created stage at its original name, including on FAT volumes.
    stage_identity: Option<Identity>,
    /// Identity of the destination directory, so a remounted drive cannot redirect cleanup.
    destination_identity: Option<Identity>,
    volume_root: Option<PathBuf>,
    renamed: bool,
    deferred_logged: bool,
}

impl Intent {
    fn staging(id: CaptureId, destination: &Path) -> Self {
        Self {
            stage: stage_name(id),
            destination: Some(destination.to_path_buf()),
            target: String::new(),
            identity: INCOMPLETE,
            stage_identity: None,
            destination_identity: None,
            volume_root: None,
            renamed: false,
            deferred_logged: false,
        }
    }

    fn encode(&self) -> String {
        let mut text = format!(
            "{}\n{}\n{}\n{}\n",
            self.stage, self.target, self.identity.0, self.identity.1
        );
        if let Some(destination) = self.destination.as_ref().and_then(|d| d.to_str()) {
            text.push_str(destination);
            text.push('\n');
        }
        if let (Some((stage_volume, stage_file)), Some((dir_volume, dir_file))) =
            (self.stage_identity, self.destination_identity)
        {
            text.push_str(&format!(
                "{stage_volume} {stage_file} {dir_volume} {dir_file}\n"
            ));
        }
        if self.renamed || self.deferred_logged || self.volume_root.is_some() {
            let flags = u8::from(self.renamed) | (u8::from(self.deferred_logged) << 1);
            let volume = self
                .volume_root
                .as_deref()
                .and_then(Path::to_str)
                .unwrap_or("");
            text.push_str(&format!("state={flags}\t{volume}\n"));
        }
        text
    }

    /// Reads an intent; `None` for the first form of the file, which only says `pending`.
    fn parse(data: &str) -> io::Result<Option<Self>> {
        if data.trim().is_empty() || data.trim() == "pending" {
            return Ok(None);
        }
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "Invalid export intent");
        let mut lines = data.lines().peekable();
        let (stage, target) = (lines.next().ok_or_else(bad)?, lines.next().ok_or_else(bad)?);
        let volume = lines.next().ok_or_else(bad)?.parse().map_err(|_| bad())?;
        let file = lines.next().ok_or_else(bad)?.parse().map_err(|_| bad())?;
        let destination = lines.next().map(PathBuf::from);
        let ownership = lines
            .next_if(|line| !line.starts_with("state="))
            .map(|line| {
                let mut fields = line.split_ascii_whitespace();
                let mut next = || fields.next().ok_or_else(bad);
                let stage = (
                    next()?.parse().map_err(|_| bad())?,
                    next()?.parse().map_err(|_| bad())?,
                );
                let destination = (
                    next()?.parse().map_err(|_| bad())?,
                    next()?.parse().map_err(|_| bad())?,
                );
                if fields.next().is_some() {
                    return Err(bad());
                }
                Ok((stage, destination))
            })
            .transpose()?;
        let (flags, volume_root) = if let Some(state) = lines.next() {
            let (flags, path) = state
                .strip_prefix("state=")
                .and_then(|text| text.split_once('\t'))
                .ok_or_else(bad)?;
            let flags = flags
                .parse::<u8>()
                .ok()
                .filter(|flags| *flags <= 3)
                .ok_or_else(bad)?;
            if !path.is_empty() && !Path::new(path).is_absolute() {
                return Err(bad());
            }
            (flags, (!path.is_empty()).then(|| PathBuf::from(path)))
        } else {
            (0, None)
        };
        if lines.next().is_some()
            || destination
                .as_ref()
                .is_some_and(|d| !d.is_absolute() || d.as_os_str().is_empty())
            || !is_leaf(stage)
            || !(target.is_empty() || is_leaf(target))
            || !stage.starts_with(".mdcap-")
        {
            return Err(bad());
        }
        Ok(Some(Self {
            stage: stage.to_owned(),
            destination,
            target: target.to_owned(),
            identity: (volume, file),
            stage_identity: ownership.map(|(stage, _)| stage),
            destination_identity: ownership.map(|(_, destination)| destination),
            volume_root,
            renamed: flags & 1 != 0,
            deferred_logged: flags & 2 != 0,
        }))
    }
}

fn read_intent(pending: &Path, id: CaptureId) -> io::Result<Option<Intent>> {
    match fs::read_to_string(pending) {
        Ok(data) => {
            let intent = Intent::parse(&data)?;
            if let Some(intent) = &intent {
                let valid = if intent.stage_identity.is_some() {
                    intent
                        .stage
                        .strip_prefix(&format!("{STAGE_PREFIX}{id}-"))
                        .and_then(|tail| tail.strip_suffix(STAGE_SUFFIX))
                        .is_some_and(|nonce| {
                            nonce.len() == 16 && nonce.bytes().all(|b| b.is_ascii_hexdigit())
                        })
                } else {
                    intent.stage == stage_name(id)
                };
                if !valid {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Export stage does not match its recording",
                    ));
                }
            }
            Ok(intent)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn load_intent(root: &Path, directory: &Path, id: CaptureId) -> io::Result<Option<Intent>> {
    match read_intent(&receipt_path(root, id), id)? {
        Some(intent) => Ok(Some(intent)),
        None => read_intent(&directory.join(PENDING), id),
    }
}

const RECEIPT_EXTENSION: &str = "export-stage";

fn receipt_path(root: &Path, id: CaptureId) -> PathBuf {
    root.join("tmp").join(format!("{id}.{RECEIPT_EXTENSION}"))
}

fn receipt_id(path: &Path) -> Option<(CaptureId, bool)> {
    let stem = path.file_stem()?.to_str()?;
    let (text, cleanup_only) = match path.extension()?.to_str()? {
        RECEIPT_EXTENSION => (stem, false),
        "export-cleanup" => (stem.split_once('.')?.0, true),
        _ => return None,
    };
    CaptureId::parse(text)
        .filter(|id| id.to_text() == text)
        .map(|id| (id, cleanup_only))
}

/// Whether a retry has actual cleanup work, before it creates or takes the export lock.
pub fn has_export_receipts(root: &Path) -> io::Result<bool> {
    let entries = match fs::read_dir(root.join("tmp")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    Ok(entries
        .filter_map(Result::ok)
        .any(|entry| receipt_id(&entry.path()).is_some()))
}

fn write_receipt(path: &Path, intent: &Intent) -> io::Result<()> {
    let directory = path.parent().expect("a receipt has a parent");
    write_through(directory, path, intent.encode().as_bytes(), true, false)?;
    sync_dir(directory)
}

#[cfg(windows)]
use crate::disk::{directory_identity, named_identity, remove_identified};

#[cfg(not(windows))]
fn directory_identity(path: &Path) -> io::Result<Identity> {
    named_identity(&File::open(path)?)
}

#[cfg(not(windows))]
fn named_identity(file: &File) -> io::Result<Identity> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    Ok((meta.dev(), u128::from(meta.ino())))
}

#[cfg(not(windows))]
fn remove_identified(path: &Path, expected: Identity) -> io::Result<bool> {
    if let Some(file) = open_ordinary(path)?
        && named_identity(&file)? == expected
    {
        crate::remove(path)?;
        return Ok(true);
    }
    Ok(false)
}

#[cfg(windows)]
fn stable_identity(file: &File) -> Option<Identity> {
    crate::disk::stable_file_identity(file)
}

#[cfg(not(windows))]
fn stable_identity(file: &File) -> Option<Identity> {
    named_identity(file).ok()
}

#[cfg(all(test, windows))]
#[path = "completion_tests.rs"]
mod tests;
