//! R3b: unfinished recordings whose R1 lease marker is missing.
//!
//! R1 writes `tmp/<id>.recording` before the journal's `created` line, and every retirement
//! of the marker follows a durable `Finished` or `Deleted`. A journaled take that is neither
//! finished nor deleted and has no marker therefore lost the marker from outside: someone
//! emptied `tmp`, a library was copied or restored without it, or a volume without metadata
//! journaling dropped the directory entry. Recovery cannot claim such a take, so it would
//! stay unfinished for ever.
//!
//! Reconciliation turns each such take back into an ordinary R3b case:
//!
//! - One ordinary capture folder carries the id: a new marker naming that folder is
//!   published atomically (written to a temporary file, then linked without replacing) under
//!   the journal lock. The ordinary marker pass then claims it, so a part, a clip, both,
//!   neither, a discard intent or a revoked export are all handled by the existing rules.
//!   Nothing here reads, moves or deletes media.
//! - No folder carries the id, and the walk saw every folder: the take gets `Deleted`, the
//!   same rule as a marker whose named folder is gone. No bytes exist to lose.
//! - A link, placeholder or other non-ordinary entry could hide the folder: left alone and
//!   reported for another pass.
//! - Two folders carry the id, or the folder's `meta.txt` names another id or kind: left
//!   alone and reported as unrecoverable.
//!
//! A missing marker also means a missing lease, so a recorder whose marker was deleted while
//! it ran cannot be seen through the marker. The caller must have established that no
//! recorder of this library is live (R14e's singleton and pipe probes). As a second guard a
//! folder is not re-marked while any of its entries changed within [`QUIET`] of now, or, on
//! Windows, while another handle has `clip.part.mp4` open for writing (the fragment writer
//! keeps its handle through pause).
//!
//! Running twice, or two at once, converges: every decision is rechecked under the journal
//! lock, the marker publication fails if a marker already exists, and a take with a marker
//! or a tombstone is no longer unmarked.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use mdcap_model::ids::CaptureId;

use crate::{
    CLIP_FILE,
    recording::{
        MARKER_EXTENSION, PART_FILE, RecordingState, append_deleted, check_deadline, deadline_now,
        discard_pending, is_deadline, lock_journal_until, recording_state, unfinished_ids,
    },
};

/// How long every entry of a folder must have been unchanged before the folder is re-marked.
pub const QUIET: Duration = Duration::from_secs(60);
const MAX_META: u64 = 64 * 1024;

/// What the library finds for one journaled, unfinished recording that has no R1 marker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnmarkedState {
    /// No folder carries the id, and the walk saw every folder. Reconciliation journals
    /// `Deleted`.
    Missing,
    /// No ordinary folder was found, but a link, placeholder or unreadable level may hide
    /// one. Left alone.
    Unseen,
    /// One ordinary folder carries the id. Reconciliation re-marks it for recovery.
    Folder {
        directory: PathBuf,
        /// Whether `clip.part.mp4` exists.
        part: bool,
        /// Whether `clip.mp4` exists.
        clip: bool,
    },
    /// More than one folder carries the id. Left alone.
    Duplicate(Vec<PathBuf>),
    /// The folder's metadata names another capture. Left alone.
    Foreign { directory: PathBuf, reason: String },
}

/// One unfinished recording without its marker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnmarkedRecording {
    pub id: CaptureId,
    pub state: UnmarkedState,
    /// A discard intent is waiting for the take's marker.
    pub discard_pending: bool,
}

/// What one reconciliation pass did.
#[derive(Debug, Default)]
pub struct Reconciliation {
    /// Takes that received a new marker; the ordinary recovery pass claims them next.
    pub remarked: Vec<CaptureId>,
    /// Takes with no folder that received `Deleted`.
    pub deleted: Vec<CaptureId>,
    /// Takes left for a later pass, with the reason.
    pub deferred: Vec<(CaptureId, String)>,
    /// Takes that need a person, with the reason.
    pub unrecoverable: Vec<(CaptureId, String)>,
    /// The deadline was reached; a later pass continues.
    pub timed_out: bool,
}

/// Lists journaled, unfinished recordings without a marker and what reconciliation would do
/// with each. It changes nothing.
pub fn unmarked_recordings(root: &Path) -> io::Result<Vec<UnmarkedRecording>> {
    let deadline = deadline_now() + Duration::from_secs(60 * 60 * 24);
    let Some((ids, found)) = survey(root, deadline)? else {
        return Ok(Vec::new());
    };
    ids.into_iter()
        .map(|id| {
            Ok(UnmarkedRecording {
                id,
                state: diagnose(id, &found)?,
                discard_pending: discard_pending(root, id)?,
            })
        })
        .collect()
}

/// Re-marks or retires journaled, unfinished recordings whose marker is missing. Run it
/// before the marker pass of [`recover_recordings`](crate::recover_recordings), and only once
/// no recorder of this library is live. [`recover_startup_recordings`](crate::recover_startup_recordings)
/// runs it.
pub fn reconcile_unmarked_recordings(root: &Path, deadline: Instant) -> Reconciliation {
    reconcile_with(root, deadline, &Probes::system())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Surveyed,
    Locked,
    MarkerPublished,
    MarkerSynced,
    Tombstoned,
}

pub(crate) struct Probes<'a> {
    pub(crate) now: &'a dyn Fn() -> SystemTime,
    pub(crate) writer_holds: &'a dyn Fn(&Path) -> io::Result<bool>,
    pub(crate) checkpoint: &'a dyn Fn(Step) -> io::Result<()>,
}

impl Probes<'static> {
    fn system() -> Self {
        Probes {
            now: &SystemTime::now,
            writer_holds: &writer_holds,
            checkpoint: &|_| Ok(()),
        }
    }
}

pub(crate) fn reconcile_with(
    root: &Path,
    deadline: Instant,
    probes: &Probes<'_>,
) -> Reconciliation {
    let mut report = Reconciliation::default();
    let survey = survey(root, deadline).and_then(|survey| {
        if survey.is_some() {
            (probes.checkpoint)(Step::Surveyed)?;
        }
        Ok(survey)
    });
    let (ids, found) = match survey {
        Ok(Some(survey)) => survey,
        Ok(None) => return report,
        Err(error) => {
            if is_deadline(&error) {
                report.timed_out = true;
            } else {
                report.deferred.extend(
                    survey_ids(root)
                        .into_iter()
                        .map(|id| (id, error.to_string())),
                );
            }
            return report;
        }
    };
    for id in ids {
        if check_deadline(Some(deadline)).is_err() {
            report.timed_out = true;
            break;
        }
        let outcome =
            diagnose(id, &found).and_then(|state| settle(root, id, state, deadline, probes));
        match outcome {
            Ok(Outcome::Remarked) => report.remarked.push(id),
            Ok(Outcome::Deleted) => report.deleted.push(id),
            Ok(Outcome::Settled) => {}
            Ok(Outcome::Deferred(why)) => report.deferred.push((id, why)),
            Ok(Outcome::Unrecoverable(why)) => report.unrecoverable.push((id, why)),
            Err(error) if is_deadline(&error) => {
                report.deferred.push((id, error.to_string()));
                report.timed_out = true;
                break;
            }
            Err(error) => report.deferred.push((id, error.to_string())),
        }
    }
    report
}

enum Outcome {
    Remarked,
    Deleted,
    /// Someone else marked, finished or deleted it meanwhile.
    Settled,
    Deferred(String),
    Unrecoverable(String),
}

fn settle(
    root: &Path,
    id: CaptureId,
    state: UnmarkedState,
    deadline: Instant,
    probes: &Probes<'_>,
) -> io::Result<Outcome> {
    match state {
        UnmarkedState::Folder {
            directory, part, ..
        } => {
            if let Some(why) = active(&directory, part, probes)? {
                return Ok(Outcome::Deferred(why));
            }
            remark(root, id, &directory, deadline, probes)
        }
        UnmarkedState::Missing => tombstone(root, id, deadline, probes),
        UnmarkedState::Unseen => Ok(Outcome::Deferred(
            "recording marker is missing and its folder may be behind a link or placeholder".into(),
        )),
        UnmarkedState::Duplicate(dirs) => Ok(Outcome::Unrecoverable(format!(
            "recording marker is missing and {} folders carry its id",
            dirs.len()
        ))),
        UnmarkedState::Foreign { reason, .. } => Ok(Outcome::Unrecoverable(format!(
            "recording marker is missing and {reason}"
        ))),
    }
}

/// Unfinished ids without a marker, and the capture folders that carry them. `None` when no
/// take needs reconciling, without walking the tree.
fn survey(root: &Path, deadline: Instant) -> io::Result<Option<(Vec<CaptureId>, Found)>> {
    let tmp = root.join("tmp");
    if !root.join("journal.txt").try_exists()? {
        return Ok(None);
    }
    if tmp.try_exists()? && !crate::safe_capture_directory(root, &tmp)? {
        return Ok(None);
    }
    let ids = {
        let _journal = lock_journal_until(root, deadline)?;
        unfinished_ids(root, Some(deadline))?
    };
    let mut unmarked = Vec::new();
    for id in ids {
        check_deadline(Some(deadline))?;
        if !marker_path(root, id).try_exists()? {
            unmarked.push(id);
        }
    }
    if unmarked.is_empty() {
        return Ok(None);
    }
    let wanted: BTreeSet<_> = unmarked.iter().copied().collect();
    let mut found = Found {
        complete: true,
        ..Found::default()
    };
    walk(root, 0, &wanted, deadline, &mut found)?;
    Ok(Some((unmarked, found)))
}

/// Best-effort ids for a report when the survey itself failed.
fn survey_ids(root: &Path) -> Vec<CaptureId> {
    let Ok(_journal) = lock_journal_until(root, Instant::now() + Duration::from_secs(5)) else {
        return Vec::new();
    };
    unfinished_ids(root, None)
        .unwrap_or_default()
        .into_iter()
        .filter(|&id| !marker_path(root, id).exists())
        .collect()
}

fn marker_path(root: &Path, id: CaptureId) -> PathBuf {
    root.join("tmp").join(format!("{id}.{MARKER_EXTENSION}"))
}

#[derive(Default)]
struct Found {
    folders: BTreeMap<CaptureId, Vec<PathBuf>>,
    /// Wanted ids named by an entry that is not an ordinary folder.
    shadowed: BTreeSet<CaptureId>,
    /// No year, month or day level was skipped.
    complete: bool,
}

fn walk(
    path: &Path,
    depth: usize,
    wanted: &BTreeSet<CaptureId>,
    deadline: Instant,
    found: &mut Found,
) -> io::Result<()> {
    check_deadline(Some(deadline))?;
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        check_deadline(Some(deadline))?;
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let id = if depth == 3 {
            match crate::capture_dir_id(name) {
                Some(id) if wanted.contains(&id) => Some(id),
                _ => continue,
            }
        } else if crate::digits(name, if depth == 0 { 4 } else { 2 }) {
            None
        } else {
            continue;
        };
        let child = entry.path();
        let metadata = match fs::symlink_metadata(&child) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let ordinary = metadata.is_dir() && !crate::is_reparse_point(&metadata);
        match id {
            Some(id) if ordinary => found.folders.entry(id).or_default().push(child),
            Some(id) => {
                found.shadowed.insert(id);
            }
            None if ordinary => walk(&child, depth + 1, wanted, deadline, found)?,
            // A link or placeholder at a date level may hide any folder below it.
            None if metadata.is_dir() || crate::is_reparse_point(&metadata) => {
                found.complete = false
            }
            None => {}
        }
    }
    Ok(())
}

fn diagnose(id: CaptureId, found: &Found) -> io::Result<UnmarkedState> {
    let folders = found
        .folders
        .get(&id)
        .map(Vec::as_slice)
        .unwrap_or_default();
    match folders {
        [] if found.complete && !found.shadowed.contains(&id) => Ok(UnmarkedState::Missing),
        [] => Ok(UnmarkedState::Unseen),
        [directory] => {
            if let Some(reason) = foreign(directory, id)? {
                return Ok(UnmarkedState::Foreign {
                    directory: directory.clone(),
                    reason,
                });
            }
            Ok(UnmarkedState::Folder {
                directory: directory.clone(),
                part: directory.join(PART_FILE).try_exists()?,
                clip: directory.join(CLIP_FILE).try_exists()?,
            })
        }
        many => {
            let mut dirs = many.to_vec();
            dirs.sort();
            Ok(UnmarkedState::Duplicate(dirs))
        }
    }
}

/// Why the folder cannot belong to this recording, from its `meta.txt`. A missing file is
/// not a conflict: R1 writes it before the journal line, so only outside damage removes it,
/// and recovery keeps media it cannot validate.
fn foreign(directory: &Path, id: CaptureId) -> io::Result<Option<String>> {
    let meta = directory.join("meta.txt");
    match fs::symlink_metadata(&meta) {
        Ok(info) if info.is_file() && !crate::is_reparse_point(&info) => {}
        Ok(_) => return Ok(Some("its folder's meta.txt is not an ordinary file".into())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let mut bytes = Vec::new();
    File::open(&meta)?.take(MAX_META).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let field = |key: &str| {
        text.lines()
            .filter_map(|line| line.split_once('='))
            .rfind(|(name, _)| *name == key)
            .map(|(_, value)| value)
    };
    if field("id").is_some_and(|value| value != id.to_text()) {
        return Ok(Some("its folder's meta.txt names another id".into()));
    }
    if field("kind").is_some_and(|value| value != "recording") {
        return Ok(Some("its folder's meta.txt names another kind".into()));
    }
    Ok(None)
}

/// Why the folder may still belong to a live recorder, if it might.
fn active(directory: &Path, part: bool, probes: &Probes<'_>) -> io::Result<Option<String>> {
    let now = (probes.now)();
    let recent = |modified: SystemTime| match now.duration_since(modified) {
        Ok(age) => age < QUIET,
        Err(ahead) => ahead.duration() < QUIET,
    };
    if recent(fs::symlink_metadata(directory)?.modified()?) {
        return Ok(Some("recording folder changed too recently".into()));
    }
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let modified = match entry.metadata() {
            Ok(metadata) => metadata.modified()?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if recent(modified) {
            return Ok(Some(format!(
                "{} changed too recently",
                entry.file_name().to_string_lossy()
            )));
        }
    }
    if part && (probes.writer_holds)(&directory.join(PART_FILE))? {
        return Ok(Some(
            "another process has the recording part open for writing".into(),
        ));
    }
    Ok(None)
}

fn remark(
    root: &Path,
    id: CaptureId,
    directory: &Path,
    deadline: Instant,
    probes: &Probes<'_>,
) -> io::Result<Outcome> {
    let tmp = root.join("tmp");
    let relative = directory.strip_prefix(root).map_err(io::Error::other)?;
    // The marker reader accepts exactly what R1's reservation writes.
    let text = relative.to_string_lossy().into_owned();
    if crate::reserved_path(&text, id).is_none() {
        return Ok(Outcome::Unrecoverable(
            "recording marker is missing and its folder is not a capture folder".into(),
        ));
    }
    fs::create_dir_all(&tmp)?;
    if !crate::safe_capture_directory(root, &tmp)? {
        return Ok(Outcome::Deferred("tmp is not an ordinary folder".into()));
    }
    let _journal = lock_journal_until(root, deadline)?;
    (probes.checkpoint)(Step::Locked)?;
    if recording_state(root, id, deadline)? != RecordingState::Unfinished
        || marker_path(root, id).try_exists()?
    {
        return Ok(Outcome::Settled);
    }
    if !crate::safe_capture_directory(root, directory)? {
        return Ok(Outcome::Deferred(
            "recording folder moved during reconciliation".into(),
        ));
    }
    // A complete marker appears at once or not at all, and never replaces another.
    match crate::write_new(&marker_path(root, id), text.as_bytes()) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(Outcome::Settled),
        Err(error) => return Err(error),
    }
    (probes.checkpoint)(Step::MarkerPublished)?;
    crate::sync_dir(&tmp)?;
    (probes.checkpoint)(Step::MarkerSynced)?;
    Ok(Outcome::Remarked)
}

fn tombstone(
    root: &Path,
    id: CaptureId,
    deadline: Instant,
    probes: &Probes<'_>,
) -> io::Result<Outcome> {
    let _journal = lock_journal_until(root, deadline)?;
    (probes.checkpoint)(Step::Locked)?;
    if recording_state(root, id, deadline)? != RecordingState::Unfinished
        || marker_path(root, id).try_exists()?
    {
        return Ok(Outcome::Settled);
    }
    append_deleted(root, id)?;
    (probes.checkpoint)(Step::Tombstoned)?;
    Ok(Outcome::Deleted)
}

/// Whether another handle has the file open for writing. Opening it while denying writers
/// fails with a sharing violation in that case.
#[cfg(windows)]
fn writer_holds(path: &Path) -> io::Result<bool> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 0x1;
    const FILE_SHARE_DELETE: u32 = 0x4;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    match fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .open(path)
    {
        Ok(_) => Ok(false),
        Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Other systems have no mandatory share modes; the quiet period is the only guard.
#[cfg(not(windows))]
fn writer_holds(_: &Path) -> io::Result<bool> {
    Ok(false)
}

#[cfg(test)]
#[path = "unmarked_tests.rs"]
mod tests;
