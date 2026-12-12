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
//! - No folder carries the id, the walk saw every folder, and neither the library root nor
//!   any year, month or day folder changed within [`QUIET`]: the first such pass only notes
//!   the miss in `tmp/<id>.recording-missing`. A pass at least [`CONFIRM_MISSING`] later
//!   that still finds it missing journals `Deleted`, the same rule as a marker whose named
//!   folder is gone, after reading the folders' times again under the journal lock. A copy
//!   or restore that has not reached the folder yet, even on a volume that keeps no folder
//!   times, therefore has a day to finish; a folder that comes back drops the note.
//! - A link, placeholder, other non-ordinary entry, or an odd name that could be a renamed
//!   year, month, day or capture folder could hide the folder: left alone and reported for
//!   another pass.
//! - Two folders carry the id, or the folder's `meta.txt` names another id or kind: left
//!   alone and reported as unrecoverable.
//!
//! A missing marker also means a missing lease, so a recorder whose marker was deleted while
//! it ran cannot be seen through the marker. R14e's singleton and pipe probes rule out a
//! recorder in the caller's Windows session only, so reconciliation guards on its own,
//! before the journal lock and again under it: a folder is not re-marked while the recorder
//! process its `meta.txt` names still runs, while it or any of its entries changed within
//! [`QUIET`] of now (times in the future count as recent), or, on Windows, while another
//! handle has any of its files open for writing (the fragment writer keeps its handle
//! through pause, and the finisher writes its rewrite through one handle). Times are read
//! through each file rather than from the listing, which NTFS refreshes later still; a file
//! written through a handle that stays open can show an old time either way, which is why
//! the handle probe is the guard for an open writer.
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
/// How long after a pass first misses a take's folder a later pass may journal `Deleted`.
/// One observation cannot tell a lost folder from one a slow copy or restore has not
/// reached yet, and a volume that keeps no folder times shows no sign of either.
pub const CONFIRM_MISSING: Duration = Duration::from_secs(24 * 60 * 60);
const MISSING_EXTENSION: &str = "recording-missing";
const MAX_META: u64 = 64 * 1024;

/// What the library finds for one journaled, unfinished recording that has no R1 marker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnmarkedState {
    /// No folder carries the id, and the walk saw every folder. Reconciliation notes the
    /// miss and journals `Deleted` when a pass at least [`CONFIRM_MISSING`] later still
    /// finds it missing.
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
    /// Whether the process with this id and creation time may still run.
    pub(crate) recorder_alive: &'a dyn Fn(u32, u64) -> bool,
    pub(crate) checkpoint: &'a dyn Fn(Step) -> io::Result<()>,
}

impl Probes<'static> {
    fn system() -> Self {
        Probes {
            now: &SystemTime::now,
            writer_holds: &writer_holds,
            recorder_alive: &recorder_alive,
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
        Ok(None) => {
            retire_stale_notes(root, &BTreeSet::new());
            return report;
        }
        Err(error) => {
            if is_deadline(&error) {
                report.timed_out = true;
            } else {
                report.deferred.extend(
                    survey_ids(root, deadline)
                        .into_iter()
                        .map(|id| (id, error.to_string())),
                );
            }
            return report;
        }
    };
    // A take whose folder is back, or that is settled, starts its count again if it goes
    // missing later.
    let unfound = ids
        .iter()
        .copied()
        .filter(|id| found.folders.get(id).is_none_or(Vec::is_empty))
        .collect();
    retire_stale_notes(root, &unfound);
    for id in ids {
        if check_deadline(Some(deadline)).is_err() {
            report.timed_out = true;
            break;
        }
        let outcome = diagnose(id, &found)
            .and_then(|state| settle(root, id, state, &found, deadline, probes));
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
    found: &Found,
    deadline: Instant,
    probes: &Probes<'_>,
) -> io::Result<Outcome> {
    match state {
        UnmarkedState::Folder { directory, .. } => {
            if let Some(why) = active(&directory, probes)? {
                return Ok(Outcome::Deferred(why));
            }
            remark(root, id, &directory, deadline, probes)
        }
        UnmarkedState::Missing => {
            if let Some(why) = unsettled(found, probes)? {
                return Ok(Outcome::Deferred(why));
            }
            let note = missing_note(root, id);
            let now = (probes.now)();
            match missed_since(&note)? {
                // The library changed after the first miss, as a restore would change it:
                // count again from now.
                Some(since)
                    if found
                        .levels
                        .iter()
                        .any(|(_, time)| time.is_some_and(|time| time > since)) =>
                {
                    note_missing(root, &note, now)?;
                    Ok(Outcome::Deferred(MISSING_WAIT.into()))
                }
                Some(since)
                    if now
                        .duration_since(since)
                        .is_ok_and(|age| age >= CONFIRM_MISSING) =>
                {
                    let outcome = tombstone(root, id, found, deadline, probes)?;
                    if matches!(outcome, Outcome::Deleted | Outcome::Settled) {
                        retire_note(&note)?;
                    }
                    Ok(outcome)
                }
                Some(since) if since <= now => Ok(Outcome::Deferred(MISSING_WAIT.into())),
                // None yet, unreadable, or dated in the future: start counting now.
                _ => {
                    note_missing(root, &note, now)?;
                    Ok(Outcome::Deferred(MISSING_WAIT.into()))
                }
            }
        }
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

const MISSING_WAIT: &str = "recording marker and folder are missing; a later pass a day after the first miss records the deletion";

fn missing_note(root: &Path, id: CaptureId) -> PathBuf {
    root.join("tmp").join(format!("{id}.{MISSING_EXTENSION}"))
}

/// When a pass first found the take's folder missing, from its note.
fn missed_since(note: &Path) -> io::Result<Option<SystemTime>> {
    let mut text = String::new();
    match File::open(note) {
        Ok(file) => file.take(64).read_to_string(&mut text).map(|_| ())?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    Ok(text
        .trim()
        .parse::<u64>()
        .ok()
        .and_then(|ms| SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(ms))))
}

fn note_missing(root: &Path, note: &Path, now: SystemTime) -> io::Result<()> {
    let tmp = root.join("tmp");
    fs::create_dir_all(&tmp)?;
    if !crate::safe_capture_directory(root, &tmp)? {
        return Ok(());
    }
    retire_note(note)?;
    let ms = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    match crate::write_new(note, ms.to_string().as_bytes()) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => Err(error),
        _ => Ok(()),
    }
}

fn retire_note(note: &Path) -> io::Result<()> {
    match fs::remove_file(note) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Removes the notes of takes that are no longer missing: found, marked, finished or deleted.
fn retire_stale_notes(root: &Path, missing: &BTreeSet<CaptureId>) {
    let tmp = root.join("tmp");
    if !crate::safe_capture_directory(root, &tmp).unwrap_or(false) {
        return;
    }
    let Ok(entries) = fs::read_dir(&tmp) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some(MISSING_EXTENSION) {
            continue;
        }
        let id = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(|stem| CaptureId::parse(stem).filter(|id| id.to_text() == stem));
        if id.is_some_and(|id| !missing.contains(&id)) {
            let _ = fs::remove_file(&path);
        }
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
    found.levels.push((root.to_path_buf(), modified(root)?));
    walk(root, 0, &wanted, deadline, &mut found)?;
    Ok(Some((unmarked, found)))
}

/// The modification time read through the file itself.
fn modified(path: &Path) -> io::Result<Option<SystemTime>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata.modified()?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Whether a time is within [`QUIET`] of now. A time ahead of now counts as recent: a clock
/// that cannot be trusted proves nothing.
fn recent(now: SystemTime, modified: SystemTime) -> bool {
    now.duration_since(modified).map_or(true, |age| age < QUIET)
}

/// Best-effort ids for a report when the survey itself failed.
fn survey_ids(root: &Path, deadline: Instant) -> Vec<CaptureId> {
    let Ok(_journal) = lock_journal_until(root, deadline) else {
        return Vec::new();
    };
    unfinished_ids(root, Some(deadline))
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
    /// The root and every year, month and day folder walked, with its time at the walk.
    levels: Vec<(PathBuf, Option<SystemTime>)>,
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
        let child = entry.path();
        let id = if depth == 3 {
            match crate::capture_dir_id(name) {
                Some(id) if wanted.contains(&id) => Some(id),
                Some(_) => continue,
                None => {
                    // A copy or rename of a capture folder ("... (2)") no longer parses but
                    // may hold the take.
                    for &id in wanted {
                        if name.contains(&id.to_text()) {
                            found.shadowed.insert(id);
                        }
                    }
                    continue;
                }
            }
        } else if crate::digits(name, if depth == 0 { 4 } else { 2 }) {
            None
        } else {
            // A year folder renamed to "2026 (old)" may hold the take; other names beside
            // the years (tmp, files of the library) cannot. Below a year every folder is a
            // month or a day.
            let renamed_year =
                name.len() > 4 && name.get(..4).is_some_and(|year| crate::digits(year, 4));
            if depth > 0 || renamed_year {
                let metadata = fs::symlink_metadata(&child)?;
                if metadata.is_dir() || crate::is_reparse_point(&metadata) {
                    found.complete = false;
                }
            }
            continue;
        };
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
            None if ordinary => {
                found
                    .levels
                    .push((child.clone(), Some(metadata.modified()?)));
                walk(&child, depth + 1, wanted, deadline, found)?
            }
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

/// The recorder process that `meta.txt` names, as its id and creation time.
fn recorder_named(directory: &Path) -> io::Result<Option<(u32, u64)>> {
    let meta = directory.join("meta.txt");
    match fs::symlink_metadata(&meta) {
        Ok(info) if info.is_file() && !crate::is_reparse_point(&info) => {}
        Ok(_) => return Ok(None),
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
            .and_then(|(_, value)| value.parse::<u64>().ok())
    };
    Ok(field("recorder_pid")
        .and_then(|pid| u32::try_from(pid).ok())
        .zip(field("recorder_created")))
}

/// Why the folder may still belong to a live recorder, if it might.
fn active(directory: &Path, probes: &Probes<'_>) -> io::Result<Option<String>> {
    // A recorder can hold a take with no file open and nothing written for minutes: reserved
    // while its target window is minimized, or between closing the part and starting the
    // rewrite after a long pause. The process that reserved it is the surest sign.
    if let Some((pid, created)) = recorder_named(directory)?
        && (probes.recorder_alive)(pid, created)
    {
        return Ok(Some("the recorder that started it is still running".into()));
    }
    let now = (probes.now)();
    if recent(now, fs::symlink_metadata(directory)?.modified()?) {
        return Ok(Some("recording folder changed too recently".into()));
    }
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        // Through the file: on Windows the listing's time lags further behind. An open
        // writer is caught by the handle probe below, not by the time.
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if recent(now, metadata.modified()?) {
            return Ok(Some(format!("{name} changed too recently")));
        }
        if metadata.is_file()
            && !crate::is_reparse_point(&metadata)
            && (probes.writer_holds)(&path)?
        {
            return Ok(Some(format!("another process has {name} open for writing")));
        }
    }
    Ok(None)
}

/// Why the survey cannot prove the take's folder gone, if it cannot: the library, or a
/// folder in it, changed too recently or since the walk, so it may still be arriving.
fn unsettled(found: &Found, probes: &Probes<'_>) -> io::Result<Option<String>> {
    let now = (probes.now)();
    for (path, then) in &found.levels {
        let current = modified(path)?;
        if current != *then || current.is_some_and(|time| recent(now, time)) {
            return Ok(Some(format!(
                "recording marker and folder are missing, and {} changed too recently to prove the folder gone",
                path.display()
            )));
        }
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
    // The lock may have taken a while: a recorder may have resumed meanwhile.
    if let Some(why) = active(directory, probes)? {
        return Ok(Outcome::Deferred(why));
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
    found: &Found,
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
    // A folder created since the walk changed the time of the folder that received it.
    if let Some(why) = unsettled(found, probes)? {
        return Ok(Outcome::Deferred(why));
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

/// Whether the process may still run. Only a process that no longer exists, or a reused id
/// with another creation time, counts as gone; a process this user may not open is alive.
#[cfg(windows)]
fn recorder_alive(pid: u32, created: u64) -> bool {
    use windows::Win32::{
        Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, WAIT_OBJECT_0},
        System::Threading::{
            GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            WaitForSingleObject,
        },
    };
    // SAFETY: the handle is closed below and used only while open.
    let process = match unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            false,
            pid,
        )
    } {
        Ok(process) => process,
        Err(error) => return error.code() != ERROR_INVALID_PARAMETER.to_hresult(),
    };
    let [mut born, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: the process handle is open and the output pointers are valid.
    let same = match unsafe {
        GetProcessTimes(process, &mut born, &mut exited, &mut kernel, &mut user)
    } {
        Ok(()) => (u64::from(born.dwHighDateTime) << 32 | u64::from(born.dwLowDateTime)) == created,
        Err(_) => true,
    };
    // SAFETY: a process handle is signaled once the process exits.
    let running = same && unsafe { WaitForSingleObject(process, 0) } != WAIT_OBJECT_0;
    // SAFETY: the handle came from OpenProcess and is closed once.
    unsafe {
        let _ = CloseHandle(process);
    }
    running
}

/// Process identities in `meta.txt` are Windows ones.
#[cfg(not(windows))]
fn recorder_alive(_: u32, _: u64) -> bool {
    false
}

#[cfg(test)]
#[path = "unmarked_tests.rs"]
mod tests;
