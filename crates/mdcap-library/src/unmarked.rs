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
//!   Nothing here reads, moves or deletes media. A folder with neither a clip nor a part
//!   holding bytes would be an empty take, which the marker pass deletes; since a copy or
//!   sync that makes folders first may not have brought the media yet, such a folder is
//!   re-marked only after [`CONFIRM_MISSING`] with nothing in it changed, counted by the
//!   same note as below, and left alone as unrecoverable if it holds any other file.
//! - No folder carries the id, the walk saw every folder, and the take's own date folders
//!   (the days within a day of its id's time) neither changed within [`QUIET`] nor appeared
//!   or vanished: the first such pass only notes the miss in `tmp/<id>.recording-missing`.
//!   A pass at least [`CONFIRM_MISSING`] later that still finds it missing journals
//!   `Deleted`, the same rule as a marker whose named folder is gone, after reading those
//!   folders' times again under the journal lock. A copy or restore that has not reached the
//!   folder yet, even on a volume that keeps no folder times, therefore has a day to finish;
//!   a folder that comes back drops the note, and a change to the take's day after the note
//!   starts the day again. Captures on other days touch only the root and the shared year
//!   and month folders, which are not watched, so a library in daily use still converges.
//! - A link, placeholder, other non-ordinary entry, a name that is not Unicode, an odd name
//!   that could be a renamed month or day folder, or a folder beside the years that is named
//!   like one, holds a two-digit folder or cannot be listed could hide the folder: left
//!   alone and reported for another pass. A folder in a day whose name is not a capture
//!   folder's ("Demo take") hides the take when its name or its `meta.txt` names the id, or
//!   when its `meta.txt` names no id at all; one whose `meta.txt` names another take does
//!   not.
//! - Two folders carry the id, or the folder's `meta.txt` names another id or kind: left
//!   alone and logged as unrecoverable. These are diagnostics, not startup warnings: with no
//!   marker the app cannot tell a warning it already showed, and the take stays listed by
//!   [`unmarked_recordings`].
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
//! the handle probe is the guard for an open writer. When a folder is held back only
//! because it changed within [`QUIET`], and the rest of the quiet period fits the pass's
//! deadline with room to walk again, the pass waits it out and settles once more: the usual
//! unmarked take is found the moment its recorder ends, and is then offered at once.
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
    /// Waits out the quiet period of a folder that only changed too recently.
    pub(crate) wait: &'a dyn Fn(Duration),
}

impl Probes<'static> {
    fn system() -> Self {
        Probes {
            now: &SystemTime::now,
            writer_holds: &writer_holds,
            recorder_alive: &recorder_alive,
            checkpoint: &|_| Ok(()),
            wait: &std::thread::sleep,
        }
    }
}

/// Time left for a second round after waiting out a quiet period: room for another walk.
const ROUND_MARGIN: Duration = Duration::from_secs(10);

pub(crate) fn reconcile_with(
    root: &Path,
    deadline: Instant,
    probes: &Probes<'_>,
) -> Reconciliation {
    let (first, quiet_in) = reconcile_round(root, deadline, probes);
    // The usual unmarked take is one whose marker was lost while it recorded, found the
    // moment its recorder ends; its folder is then seconds old. Waiting out the rest of the
    // quiet period lets this pass offer it now rather than at the next start.
    let Some(wait) = quiet_in.filter(|wait| {
        Instant::now()
            .checked_add(*wait + ROUND_MARGIN)
            .is_some_and(|ready| ready <= deadline)
    }) else {
        return first;
    };
    // A little over, so a slightly slow clock or coarse file times still read as quiet.
    (probes.wait)(wait + Duration::from_secs(1));
    let (mut report, _) = reconcile_round(root, deadline, probes);
    // The second round sees every take still unmarked, so its deferrals and unrecoverables
    // replace the first's.
    let mut remarked = first.remarked;
    remarked.append(&mut report.remarked);
    report.remarked = remarked;
    let mut deleted = first.deleted;
    deleted.append(&mut report.deleted);
    report.deleted = deleted;
    report
}

/// One survey and settlement of every unmarked take, with how long until the folders that
/// were deferred only for changing too recently have been quiet for [`QUIET`].
fn reconcile_round(
    root: &Path,
    deadline: Instant,
    probes: &Probes<'_>,
) -> (Reconciliation, Option<Duration>) {
    let mut quiet_in: Option<Duration> = None;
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
            return (report, None);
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
            return (report, None);
        }
    };
    // A take whose folder is back, or that is settled, starts its count again if it goes
    // missing later.
    let unfound = ids
        .iter()
        .copied()
        .filter(|id| match found.folders.get(id).map(Vec::as_slice) {
            None | Some([]) => true,
            // The note also counts the wait of a folder that has no media yet.
            Some([directory]) => !has_media(directory),
            Some(_) => false,
        })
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
            Ok(Outcome::Quieting(why, left)) => {
                report.deferred.push((id, why));
                quiet_in = quiet_in.max(Some(left));
            }
            Ok(Outcome::Unrecoverable(why)) => report.unrecoverable.push((id, why)),
            Err(error) if is_deadline(&error) => {
                report.deferred.push((id, error.to_string()));
                report.timed_out = true;
                break;
            }
            Err(error) => report.deferred.push((id, error.to_string())),
        }
    }
    (report, quiet_in)
}

enum Outcome {
    Remarked,
    Deleted,
    /// Someone else marked, finished or deleted it meanwhile.
    Settled,
    Deferred(String),
    /// Deferred only because the folder changed within [`QUIET`]; quiet after the duration
    /// if nothing changes it again.
    Quieting(String, Duration),
    Unrecoverable(String),
}

/// Why a folder may still belong to a live recorder.
struct Busy {
    why: String,
    /// When the only reason is a recent change: how long until it is [`QUIET`].
    quiet_in: Option<Duration>,
}

impl Busy {
    fn outcome(self) -> Outcome {
        match self.quiet_in {
            Some(left) => Outcome::Quieting(self.why, left),
            None => Outcome::Deferred(self.why),
        }
    }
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
            if let Some(busy) = active(&directory, probes)? {
                return Ok(busy.outcome());
            }
            let note = missing_note(root, id);
            if !has_media(&directory) {
                // The marker pass deletes only a folder that holds nothing else; one that
                // does would be journaled deleted and still kept.
                if let Some(other) = other_entry(&directory)? {
                    return Ok(Outcome::Unrecoverable(format!(
                        "recording marker is missing and its folder has no recording but holds {other}"
                    )));
                }
                // Re-marked, a folder with no media is an empty take, which the marker pass
                // deletes. A copy or sync that makes folders first may not have brought the
                // media yet: give it the same day as a folder that has not arrived.
                let now = (probes.now)();
                let changed = latest_change(&directory)?;
                match missed_since(&note)? {
                    Some(since)
                        if since <= now
                            && changed.is_none_or(|time| time <= since)
                            && now
                                .duration_since(since)
                                .is_ok_and(|age| age >= CONFIRM_MISSING) => {}
                    Some(since) if since <= now && changed.is_none_or(|time| time <= since) => {
                        return Ok(Outcome::Deferred(EMPTY_WAIT.into()));
                    }
                    // None yet, unreadable, dated ahead, or the folder changed since: count
                    // from now.
                    _ => {
                        note_missing(root, &note, now)?;
                        return Ok(Outcome::Deferred(EMPTY_WAIT.into()));
                    }
                }
            }
            let outcome = remark(root, id, &directory, deadline, probes)?;
            if matches!(outcome, Outcome::Remarked | Outcome::Settled) {
                retire_note(&note)?;
            }
            Ok(outcome)
        }
        UnmarkedState::Missing => {
            if let Some(why) = unsettled(root, id, found, probes)? {
                return Ok(Outcome::Deferred(why));
            }
            let note = missing_note(root, id);
            let now = (probes.now)();
            match missed_since(&note)? {
                // The take's date folders changed after the first miss, as a restore would
                // change them: count again from now.
                Some(since)
                    if day_levels(root, id, found)
                        .iter()
                        .any(|level| level.watched && level.then.is_some_and(|t| t > since)) =>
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

const EMPTY_WAIT: &str = "recording marker is missing and its folder has no media yet; a later pass a day after the first look recovers it as it is";

const MISSING_WAIT: &str = "recording marker and folder are missing; a later pass a day after the first miss records the deletion";

fn missing_note(root: &Path, id: CaptureId) -> PathBuf {
    root.join("tmp").join(format!("{id}.{MISSING_EXTENSION}"))
}

/// Whether the folder holds a clip or a part with any bytes. An empty part, as a copy that
/// created files first leaves, is not media yet.
fn has_media(directory: &Path) -> bool {
    directory.join(CLIP_FILE).exists()
        || fs::symlink_metadata(directory.join(PART_FILE)).is_ok_and(|part| part.len() > 0)
}

/// An entry other than `meta.txt`, by name.
fn other_entry(directory: &Path) -> io::Result<Option<String>> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        if name != "meta.txt" && name != PART_FILE {
            return Ok(Some(name.to_string_lossy().into_owned()));
        }
    }
    Ok(None)
}

/// The latest time of the folder or any entry in it.
fn latest_change(directory: &Path) -> io::Result<Option<SystemTime>> {
    let mut latest = modified(directory)?;
    for entry in fs::read_dir(directory)? {
        let time = modified(&entry?.path())?;
        latest = latest.max(time);
    }
    Ok(latest)
}

/// When a pass first found the take's folder missing, or present with no media, from its
/// note.
fn missed_since(note: &Path) -> io::Result<Option<SystemTime>> {
    let mut text = String::new();
    match File::open(note) {
        Ok(file) => match file.take(64).read_to_string(&mut text) {
            Ok(_) => {}
            // Not text: as unreadable as a bad number, so the count starts again.
            Err(error) if error.kind() == io::ErrorKind::InvalidData => return Ok(None),
            Err(error) => return Err(error),
        },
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
    /// Every year, month and day folder walked, with its time at the walk.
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
        let child = entry.path();
        let Some(name) = name.to_str() else {
            // A name that is not Unicode can be any folder, the take's included.
            let hides = if depth > 0 {
                folder_like(&child)?
            } else {
                may_be_year(&child, "")?
            };
            if hides {
                found.complete = false;
            }
            continue;
        };
        let id = if depth == 3 {
            match crate::capture_dir_id(name) {
                Some(id) if wanted.contains(&id) => Some(id),
                Some(_) => continue,
                None => {
                    // A copy or rename of a capture folder ("... (2)", "Demo take") no longer
                    // parses but may hold the take.
                    shadow_renamed(&child, name, wanted, found)?;
                    continue;
                }
            }
        } else if crate::digits(name, if depth == 0 { 4 } else { 2 }) {
            None
        } else {
            // Below a year every folder is a month or a day. Beside the years, a year folder
            // renamed to "2026 (old)" or "archive" may hold the take; other folders of the
            // library (tmp) hold no months.
            let hides = if depth > 0 {
                folder_like(&child)?
            } else {
                may_be_year(&child, name)?
            };
            if hides {
                found.complete = false;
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

/// Whether the entry is a folder, a link or a placeholder: anything that may hold a take.
fn folder_like(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.is_dir() || crate::is_reparse_point(&metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Whether an entry beside the year folders may be a renamed year: a folder named like one,
/// a link or placeholder, or a folder that holds a month-like folder or cannot be listed.
fn may_be_year(path: &Path, name: &str) -> io::Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if crate::is_reparse_point(&metadata) {
        return Ok(true);
    }
    if !metadata.is_dir() {
        return Ok(false);
    }
    if name.get(..4).is_some_and(|year| crate::digits(year, 4)) {
        return Ok(true);
    }
    let Ok(entries) = fs::read_dir(path) else {
        return Ok(true);
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return Ok(true);
        };
        let month = entry
            .file_name()
            .to_str()
            .is_none_or(|name| crate::digits(name, 2));
        if month && folder_like(&entry.path())? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Accounts for a folder in a day whose name is not a capture folder's. Its name or its
/// `meta.txt` may still say it holds a wanted take; when neither says which take it holds,
/// it may hold any of them.
fn shadow_renamed(
    path: &Path,
    name: &str,
    wanted: &BTreeSet<CaptureId>,
    found: &mut Found,
) -> io::Result<()> {
    let named: Vec<_> = wanted
        .iter()
        .copied()
        .filter(|id| name.contains(&id.to_text()))
        .collect();
    if !named.is_empty() {
        found.shadowed.extend(named);
        return Ok(());
    }
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if crate::is_reparse_point(&metadata) {
        found.complete = false;
        return Ok(());
    }
    if !metadata.is_dir() {
        return Ok(());
    }
    match meta_id(path) {
        Some(Some(id)) if wanted.contains(&id) => {
            found.shadowed.insert(id);
        }
        // Another capture's folder, renamed: it holds none of the wanted takes.
        Some(Some(_)) => {}
        _ => found.complete = false,
    }
    Ok(())
}

/// The id a folder's `meta.txt` names: `None` when the file cannot be read as an ordinary
/// file, `Some(None)` when it names no valid id.
fn meta_id(directory: &Path) -> Option<Option<CaptureId>> {
    let meta = directory.join("meta.txt");
    let info = fs::symlink_metadata(&meta).ok()?;
    if !info.is_file() || crate::is_reparse_point(&info) {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(&meta)
        .ok()?
        .take(MAX_META)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = String::from_utf8_lossy(&bytes);
    Some(
        text.lines()
            .filter_map(|line| line.split_once('='))
            .rfind(|(key, _)| *key == "id")
            .and_then(|(_, value)| CaptureId::parse(value).filter(|id| id.to_text() == value)),
    )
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
fn active(directory: &Path, probes: &Probes<'_>) -> io::Result<Option<Busy>> {
    let busy = |why: String| {
        Ok(Some(Busy {
            why,
            quiet_in: None,
        }))
    };
    // A recorder can hold a take with no file open and nothing written for minutes: reserved
    // while its target window is minimized, or between closing the part and starting the
    // rewrite after a long pause. The process that reserved it is the surest sign.
    if let Some((pid, created)) = recorder_named(directory)?
        && (probes.recorder_alive)(pid, created)
    {
        return busy("the recorder that started it is still running".into());
    }
    let now = (probes.now)();
    // The latest change within the quiet period, as the time left until it is quiet.
    let mut newest: Option<(String, Duration)> = None;
    let mut changed = |name: String, modified: SystemTime| match now.duration_since(modified) {
        Ok(age) if age >= QUIET => Ok(()),
        Ok(age) => {
            let left = QUIET - age;
            if newest.as_ref().is_none_or(|(_, most)| left > *most) {
                newest = Some((name, left));
            }
            Ok(())
        }
        // Dated ahead of the clock: no wait is known to end it.
        Err(_) => Err(format!("{name} changed too recently")),
    };
    if let Err(why) = changed(
        "recording folder".into(),
        fs::symlink_metadata(directory)?.modified()?,
    ) {
        return busy(why);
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
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if metadata.is_file()
            && !crate::is_reparse_point(&metadata)
            && (probes.writer_holds)(&path)?
        {
            return busy(format!("another process has {name} open for writing"));
        }
        if let Err(why) = changed(name, metadata.modified()?) {
            return busy(why);
        }
    }
    Ok(newest.map(|(name, left)| Busy {
        why: format!("{name} changed too recently"),
        quiet_in: Some(left),
    }))
}

/// A year, month or day folder on the way to a missing take's folder.
struct DayLevel {
    path: PathBuf,
    /// Its time at the walk; `None` when it did not exist then.
    then: Option<SystemTime>,
    /// An existing day folder, which a take's folder arriving in it would change. A year or
    /// month folder only counts when it appears or vanishes: a take's folder never lands in
    /// one directly, and captures on other days change them, and the root, all the time.
    watched: bool,
}

const DAY_MS: u64 = 24 * 60 * 60 * 1000;

/// The date folders the take's folder could be in. Its folder is named for the local date
/// it started on, which is within a day of the UTC date of its id's time; the id's time is
/// later than the start only when the clock stepped back, and by no more than the step.
fn day_levels(root: &Path, id: CaptureId, found: &Found) -> Vec<DayLevel> {
    let walked = |path: &Path| {
        found
            .levels
            .iter()
            .find(|(level, _)| level == path)
            .and_then(|(_, time)| *time)
    };
    let mut levels: Vec<DayLevel> = Vec::new();
    for ms in [
        id.time_ms().saturating_sub(DAY_MS),
        id.time_ms(),
        id.time_ms().saturating_add(DAY_MS),
    ] {
        let (year, month, day) = civil_date(ms / DAY_MS);
        let year = root.join(format!("{year:04}"));
        let month = year.join(format!("{month:02}"));
        let day = month.join(format!("{day:02}"));
        for (path, is_day) in [(year, false), (month, false), (day, true)] {
            if levels.iter().any(|level| level.path == path) {
                continue;
            }
            let then = walked(&path);
            levels.push(DayLevel {
                path,
                then,
                watched: is_day && then.is_some(),
            });
        }
    }
    levels
}

/// The proleptic Gregorian date of a day counted from 1970-01-01.
fn civil_date(days: u64) -> (u64, u64, u64) {
    // Howard Hinnant's civil_from_days, for days on or after the epoch.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    (year, month, day)
}

/// Why the survey cannot prove the take's folder gone, if it cannot: a date folder that could
/// hold it changed too recently or since the walk, so the folder may still be arriving.
fn unsettled(
    root: &Path,
    id: CaptureId,
    found: &Found,
    probes: &Probes<'_>,
) -> io::Result<Option<String>> {
    let now = (probes.now)();
    for level in day_levels(root, id, found) {
        let current = modified(&level.path)?;
        let changed = if level.watched {
            current != level.then || current.is_some_and(|time| recent(now, time))
        } else {
            current.is_some() != level.then.is_some()
        };
        if changed {
            return Ok(Some(format!(
                "recording marker and folder are missing, and {} changed too recently to prove the folder gone",
                level.path.display()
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
    if let Some(busy) = active(directory, probes)? {
        return Ok(busy.outcome());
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
    if let Some(why) = unsettled(root, id, found, probes)? {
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
