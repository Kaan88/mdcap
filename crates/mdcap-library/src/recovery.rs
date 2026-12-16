//! R3b: recover published clips and the validated prefix of abandoned recording parts.

use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use mdcap_model::{
    ids::CaptureId,
    journal::{self, CaptureKind, Record},
};
use mdcap_mux::{
    Error,
    movie::{Movie, progressive},
    reader::read_index,
    reader_frag::{Fragmented, matches_recording_init, movie_of, scan_recording_part},
};

use crate::{
    CLIP_FILE, Finish, FreeSpace, Published,
    finish::{
        self, CheckedReader, PreparedPart, RewriteOptions, append_finished, compare_samples,
        complete_part, finish_details, prepare_part, publish_part, retire_part,
    },
    recording::{
        ClaimedRecording, DiscardReplay, DiscardStep, MARKER_EXTENSION, PART_FILE, RecordingState,
        append_deleted, check_deadline, claim_recording_with, deadline_now, is_deadline,
        lock_journal_until, marker_id, reap_empty_directory, recording_discard_id,
        resume_recording_discard_with, retire_marker,
    },
    verified_rewrite,
};

// Leave one margin to acquire the lock after a rewrite and one for the durable transaction.
const PUBLISH_MARGIN: Duration = Duration::from_millis(250);
const MAX_EMPTY_TAIL: u64 = 16;
const OFFER_EXTENSION: &str = "recording-recovery-offer";
#[cfg(test)]
const DISCARD_EXTENSION: &str = "recording-discard";

/// A recording that acquired a durable `Finished` entry during recovery.
#[derive(Debug)]
pub struct RecoveredRecording {
    pub id: CaptureId,
    pub finish: Finish,
}

/// The work completed in this pass.
#[derive(Debug, Default)]
pub struct RecordingRecovery {
    pub recovered: Vec<RecoveredRecording>,
    /// Interrupted states needing attention, with the recording ID and a diagnostic reason.
    pub unrecoverable: Vec<(CaptureId, String)>,
    /// Takes needing another pass to finish recovery or cleanup, with the reason.
    pub retry: Vec<(CaptureId, String)>,
    /// Maintenance details for the caller's log.
    pub diagnostics: Vec<String>,
    /// The deadline was reached and a later pass can continue.
    pub timed_out: bool,
}

/// Recovers recordings named by their R1 markers. A live lease or a journaled deletion
/// prevents recovery. Already journaled clips only need their interrupted cleanup resumed.
/// Empty takes are retired. Unrecoverable media and conflicting publications stay on disk.
///
/// Run this on a worker, never on the resident or UI thread. The deadline bounds journal lock
/// waits and is checked between range reads, streaming chunks and before publication. A system
/// I/O call, index operation or the final publish-and-journal transaction may finish past it.
/// Leave a generous deadline in R14e, especially for validating clips already published. If a
/// new rewrite cannot fit, recovery reserves time to publish the original part by rename.
/// R14e checks R14a's process lease; this function claims the per-take lease.
pub fn recover_recordings(
    root: &Path,
    space: &dyn FreeSpace,
    deadline: Instant,
) -> io::Result<RecordingRecovery> {
    recover_with_options(root, space, deadline, None, |_| Ok(()))
}

/// Startup recovery uses a durable offer intent. Payload comparison runs on the killable
/// startup child, outside the journal lock, and can outlast the ordinary pass budget.
///
/// It first reconciles unfinished takes whose R1 marker is missing
/// ([`reconcile_unmarked_recordings`](crate::reconcile_unmarked_recordings)), so the marker
/// pass recovers and offers them like any other, within a quarter of the budget. The
/// caller's singleton and pipe probes see recorders of this Windows session only, so
/// reconciliation keeps its own guard against a live writer.
pub fn recover_startup_recordings(
    root: &Path,
    space: &dyn FreeSpace,
    budget: Duration,
) -> io::Result<RecordingRecovery> {
    let deadline = deadline_now() + budget;
    // Reconciliation walks the capture tree, so it gets a bounded share of the budget: a
    // slow or large library must never starve the marker pass of takes that kept their marker.
    let reconcile_by = deadline.min(deadline_now() + budget / 4);
    let reconciled = crate::reconcile_unmarked_recordings(root, reconcile_by);
    let mut report = recover_with_options(root, space, deadline, Some(budget), |_| Ok(()))?;
    merge_reconciliation(&mut report, reconciled);
    Ok(report)
}

pub(crate) fn merge_reconciliation(
    report: &mut RecordingRecovery,
    reconciled: crate::Reconciliation,
) {
    report.diagnostics.extend(
        reconciled
            .remarked
            .iter()
            .map(|id| format!("{id}: restored a missing recording marker for recovery")),
    );
    report.diagnostics.extend(
        reconciled
            .deleted
            .iter()
            .map(|id| format!("{id}: recorded the deletion of a take with no marker or folder")),
    );
    report.retry.extend(reconciled.deferred);
    // These takes have no marker, which the app's record of warnings already shown keys on,
    // so a warning would come back at every start. They stay listed by
    // `unmarked_recordings`, and the log keeps the reason.
    report.diagnostics.extend(
        reconciled
            .unrecoverable
            .into_iter()
            .map(|(id, detail)| format!("{id}: cannot recover: {detail}")),
    );
    report.timed_out |= reconciled.timed_out;
}

pub(crate) fn offer_path(root: &Path, id: CaptureId) -> PathBuf {
    root.join("tmp").join(format!("{id}.{OFFER_EXTENSION}"))
}

/// Pending IDs whose recording publication and journal entry have both been committed.
/// Returns each offer's journaled capture time and removes stale intents for deleted or
/// missing captures. An absent capture with a lease marker may still be settling.
pub fn pending_recovery_offers(root: &Path) -> io::Result<Vec<(CaptureId, u64)>> {
    let tmp = root.join("tmp");
    if !crate::safe_capture_directory(root, &tmp)? {
        return Ok(Vec::new());
    }
    let mut ids = std::collections::BTreeSet::new();
    for entry in fs::read_dir(&tmp)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some(OFFER_EXTENSION)
            && let Some(name) = path.file_stem().and_then(|name| name.to_str())
            && let Some(id) = CaptureId::parse(name).filter(|id| id.to_text() == name)
            && matches!(ordinary_file(&path), Ok(true))
        {
            ids.insert(id);
        }
    }
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let bytes = match fs::read(root.join("journal.txt")) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error),
    };
    let text = String::from_utf8_lossy(&bytes);
    let replay = journal::replay(&text);
    if replay.newer_than_known {
        return Err(io::Error::other(
            "The capture journal belongs to a newer mdcap",
        ));
    }
    let pending = replay
        .captures
        .into_iter()
        .filter_map(|capture| {
            (ids.remove(&capture.id)
                && capture.kind == CaptureKind::Recording
                && capture.finished.is_some()
                && !crate::completion::completion_revoked(root, capture.id).unwrap_or(true))
            .then_some((capture.id, capture.time_ms))
        })
        .collect();
    if !ids.is_empty() {
        let deleted: std::collections::BTreeSet<_> = text
            .lines()
            .filter_map(|line| match journal::decode_line(line) {
                Ok(Record::Deleted { id, .. }) if ids.contains(&id) => Some(id),
                _ => None,
            })
            .collect();
        let mut stale = Vec::new();
        for id in ids {
            if deleted.contains(&id)
                || !tmp.join(format!("{id}.{MARKER_EXTENSION}")).try_exists()?
            {
                stale.push(id);
            }
        }
        acknowledge_recovery_offers(root, &stale)?;
    }
    Ok(pending)
}

/// Retire intents after the resident has installed the corresponding offer.
pub fn acknowledge_recovery_offers(root: &Path, ids: &[CaptureId]) -> io::Result<()> {
    let tmp = root.join("tmp");
    if !ids.is_empty() && crate::safe_capture_directory(root, &tmp)? {
        for &id in ids {
            crate::remove(&offer_path(root, id))?;
        }
        crate::sync_dir(&tmp)?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Claimed,
    TempsRemoved,
    ComparingPayload,
    SyncingMedia,
    Finish(finish::Step),
    MarkerRetired,
    Discard(DiscardStep),
}

enum Publication {
    Existing(Finish),
    Part(Movie, PreparedPart),
}

#[cfg(test)]
fn recover_with(
    root: &Path,
    space: &dyn FreeSpace,
    deadline: Instant,
    checkpoint: impl Fn(Step) -> io::Result<()>,
) -> io::Result<RecordingRecovery> {
    recover_with_options(root, space, deadline, None, checkpoint)
}

fn recover_with_options(
    root: &Path,
    space: &dyn FreeSpace,
    deadline: Instant,
    startup_budget: Option<Duration>,
    checkpoint: impl Fn(Step) -> io::Result<()>,
) -> io::Result<RecordingRecovery> {
    if check_deadline(Some(deadline)).is_err() {
        return Ok(RecordingRecovery {
            timed_out: true,
            ..RecordingRecovery::default()
        });
    }
    let tmp = root.join("tmp");
    if !crate::safe_capture_directory(root, &tmp)? {
        return Ok(RecordingRecovery::default());
    }
    let entries = match fs::read_dir(&tmp) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(RecordingRecovery::default());
        }
        Err(error) => return Err(error),
    };
    let cursor = tmp.join("recording-recovery-cursor.txt");
    let start_after = File::open(&cursor).ok().and_then(|file| {
        let mut text = String::new();
        file.take(64).read_to_string(&mut text).ok()?;
        CaptureId::parse(&text).filter(|id| id.to_text() == text)
    });
    let mut entries: Vec<_> = entries
        .filter_map(|entry| match entry {
            Err(error) => Some((None, Err(error))),
            Ok(entry) => {
                let path = entry.path();
                recording_discard_id(&path)
                    .or_else(|| marker_id(&path))
                    .map(|id| (Some(id), Ok(path)))
            }
        })
        .collect();
    entries.sort_by_key(|(id, _)| (start_after.is_some() && *id <= start_after, *id));
    let mut last = None;
    let mut report = recover_entries(
        root,
        space,
        deadline,
        startup_budget,
        &checkpoint,
        entries.into_iter().map(|(_, entry)| entry),
        &mut last,
    );
    let saved = if report.timed_out {
        last.map_or(Ok(()), |id| {
            crate::replace_small(&cursor, id.to_text().as_bytes())
        })
    } else {
        crate::remove(&cursor)
    };
    if let Err(error) = saved {
        report
            .diagnostics
            .push(format!("saving recovery position: {error}"));
    }
    Ok(report)
}

fn recover_entries(
    root: &Path,
    space: &dyn FreeSpace,
    deadline: Instant,
    startup_budget: Option<Duration>,
    checkpoint: &impl Fn(Step) -> io::Result<()>,
    entries: impl Iterator<Item = io::Result<PathBuf>>,
    last: &mut Option<CaptureId>,
) -> RecordingRecovery {
    let mut report = RecordingRecovery::default();
    for entry in entries {
        if check_deadline(Some(deadline)).is_err() {
            report.timed_out = true;
            break;
        }
        let path = match entry {
            Ok(path) => path,
            Err(error) => {
                report
                    .diagnostics
                    .push(format!("reading recording markers: {error}"));
                continue;
            }
        };
        let (id, recovered) = if let Some(id) = recording_discard_id(&path) {
            let replay = resume_recording_discard_with(root, id, Some(deadline), |step| {
                checkpoint(Step::Discard(step))
            });
            let recovered = replay.and_then(|outcome| {
                match outcome {
                    DiscardReplay::OrphanRetired => report.diagnostics.push(format!(
                        "{id}: removed a discard intent with no recording marker"
                    )),
                    DiscardReplay::LegacyRetired => {
                        report.diagnostics.push(format!(
                            "{id}: retired a legacy discard intent without deleting files"
                        ));
                        if let Some(claim) = claim_recording_with(root, id, Some(deadline))? {
                            return recover_one(
                                root,
                                &claim,
                                space,
                                deadline,
                                startup_budget,
                                checkpoint,
                                &mut report.retry,
                            );
                        }
                    }
                    _ => {}
                }
                Ok(None)
            });
            (id, recovered)
        } else if let Some(id) = marker_id(&path) {
            let recovered = (|| {
                let Some(claim) = claim_recording_with(root, id, Some(deadline))? else {
                    return Ok(None);
                };
                recover_one(
                    root,
                    &claim,
                    space,
                    deadline,
                    startup_budget,
                    checkpoint,
                    &mut report.retry,
                )
            })();
            (id, recovered)
        } else {
            continue;
        };
        *last = Some(id);
        match recovered {
            Ok(Some(finish)) => report.recovered.push(RecoveredRecording { id, finish }),
            Ok(None) => {}
            Err(error) if is_deadline(&error) => {
                report.retry.push((id, error.to_string()));
                report.timed_out = true;
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                report.unrecoverable.push((id, error.to_string()));
            }
            Err(error) => report.retry.push((id, error.to_string())),
        }
    }
    report
}

fn recover_one(
    root: &Path,
    claim: &ClaimedRecording,
    space: &dyn FreeSpace,
    mut deadline: Instant,
    startup_budget: Option<Duration>,
    checkpoint: &impl Fn(Step) -> io::Result<()>,
    retry: &mut Vec<(CaptureId, String)>,
) -> io::Result<Option<Finish>> {
    use RecordingState::{Deleted, Finished, OtherCapture, Unfinished, Unjournaled};
    if claim.state == OtherCapture {
        return Err(unrecoverable(
            "recording marker names a non-recording capture",
        ));
    }
    checkpoint(Step::Claimed)?;
    let id = claim.entry.id;
    if crate::recording::recover_revoked_discard(root, claim, deadline, |step| {
        checkpoint(Step::Discard(step))
    })? {
        return Ok(None);
    }
    let retire = || {
        retire_marker(&claim.entry.marker, crate::sync_dir)?;
        checkpoint(Step::MarkerRetired)
    };
    let directory = match claim.entry.directory.as_deref() {
        Some(path) if crate::safe_capture_directory(root, path)? => Some(path),
        _ => None,
    };
    let mut lock_deadline = deadline.checked_sub(PUBLISH_MARGIN).unwrap_or(deadline);
    if claim.state == Deleted {
        // Empty recovery may have been interrupted after journaling Deleted. There is no
        // directory left in that case. Discard cleanup owns Deleted takes that still have files.
        if directory.is_none() && claim.entry.directory.is_some() {
            let _journal = lock_journal_until(root, lock_deadline)?;
            crate::journal_tail(root)?.0.sync_all()?;
            retire()?;
            return Ok(None);
        }
        return Err(unrecoverable(
            "recording was deleted and its recovery marker remained",
        ));
    }
    let Some(directory) = directory else {
        if claim.state == Unjournaled
            || (claim.state == Unfinished && claim.entry.directory.is_some())
        {
            let _journal = lock_journal_until(root, lock_deadline)?;
            if claim.current_state(root, deadline)? == claim.state {
                if claim.state == Unfinished {
                    append_deleted(root, id)?;
                }
                retire()?;
            }
            return Ok(None);
        }
        return Err(unrecoverable(
            "recording directory is missing or its marker is invalid",
        ));
    };

    let part = directory.join(PART_FILE);
    let clip = directory.join(CLIP_FILE);
    let in_finish = |step| checkpoint(Step::Finish(step));
    let retire_published = || {
        retire_part(&part, directory)?;
        in_finish(finish::Step::PartRetired)?;
        retire()
    };
    let has_part = ordinary_file(&part)?;
    let has_clip = ordinary_file(&clip)?;
    if claim.state == Unjournaled && (has_part || has_clip) {
        return Err(unrecoverable(
            "recording files exist without a Created entry",
        ));
    }
    if matches!(claim.state, Finished(_)) && !has_clip {
        return Err(unrecoverable(
            "Finished is journaled but clip.mp4 is missing",
        ));
    }
    check_deadline(Some(deadline))?;
    crate::remove_temps_before(directory, Duration::ZERO, Some(deadline))?;
    if !has_clip {
        verified_rewrite::remove(directory)?;
    }
    checkpoint(Step::TempsRemoved)?;

    let scan_priority = BackgroundScan::enter();
    let budget = Some(lock_deadline);
    let part_index = if has_part {
        index_part(&part, budget)?
    } else {
        None
    };
    let same_file = has_clip && has_part && same_file(&part, &clip)?;
    if has_clip
        && let Some(index) = &part_index
        && !complete_part(index)
        && !index.truncated_at_eof
        && !same_file
    {
        return Err(unrecoverable(
            "published clip cannot account for bytes beyond the validated part prefix",
        ));
    }

    if claim.state == Unjournaled || (!has_clip && part_index.is_none()) {
        drop(scan_priority);
        let _journal = lock_journal_until(root, lock_deadline)?;
        if claim.current_state(root, deadline)? != claim.state {
            return Ok(None);
        }
        let removed = reap_empty_directory(directory, has_part)?;
        if claim.state == Unfinished {
            append_deleted(root, id)?;
        }
        if !removed {
            return Err(unrecoverable("empty recording folder holds other files"));
        }
        retire()?;
        return Ok(None);
    }

    let open = |path: &Path| File::open(path).map(|file| CheckedReader::new(file, budget));
    let sync_media = |path: &Path| {
        checkpoint(Step::SyncingMedia)?;
        File::options().write(true).open(path)?.sync_all()
    };
    let mut compared = false;
    let publication = if has_clip {
        let mut existing = open(&clip)?;
        let (movie, published) = match read_index(&mut existing) {
            Ok(movie) => (movie, Published::Progressive),
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                let (scan, len) = scan_recording_part(&mut existing)?;
                let index = movie_of(scan, len)
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
                (index.movie, Published::Fragmented)
            }
            Err(error) => return Err(error),
        };
        if !same_file && let Some(scanned) = &part_index {
            let mut source = open(&part)?;
            let verified = published == Published::Progressive
                && verified_rewrite::matches(directory, source.inner(), existing.inner());
            let comparison_deadline = if startup_budget.is_some() {
                // An estimate cannot bound the seeks between both files on a slow disk.
                // The startup child can be killed at any point during this read-only work.
                source.set_deadline(None);
                existing.set_deadline(None);
                None
            } else {
                let bytes = scanned
                    .movie
                    .tracks
                    .iter()
                    .flat_map(|track| &track.samples)
                    .map(|sample| u64::from(sample.size))
                    .sum::<u64>();
                let estimate = finish::streaming_estimate(bytes.saturating_mul(2));
                if lock_deadline.saturating_duration_since(deadline_now()) < estimate {
                    return Err(payload_budget_error());
                }
                budget
            };
            checkpoint(Step::ComparingPayload)?;
            let plan = if verified {
                Some(
                    progressive(&scanned.movie)
                        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?,
                )
            } else {
                None
            };
            compare_samples(
                &scanned.movie,
                &movie,
                (&mut source, &mut existing),
                plan.as_ref(),
                comparison_deadline,
            )
            .map_err(|error| {
                if is_deadline(&error) {
                    payload_budget_error()
                } else {
                    error
                }
            })?;
            compared = true;
        }
        let finish = finish_details(clip, &movie, published, None)?;
        if let Finished(bytes) = claim.state {
            if finish.bytes != bytes {
                return Err(unrecoverable("published clip length differs from Finished"));
            }
        } else {
            sync_media(&finish.path)?;
        }
        Publication::Existing(finish)
    } else if let Some(scanned) = part_index {
        let options = RewriteOptions {
            space,
            deadline: Some(
                lock_deadline
                    .checked_sub(PUBLISH_MARGIN)
                    .unwrap_or(lock_deadline),
            ),
            checkpoint: &in_finish,
        };
        let prepared = prepare_part(&part, directory, &scanned, true, &options)?;
        // A progressive publication can still fall back to the original at rename time.
        sync_media(&part)?;
        Publication::Part(scanned.movie, prepared)
    } else {
        return Ok(None);
    };
    drop(scan_priority);

    if startup_budget.is_some() && claim.state == Unfinished {
        // Finished controls visibility. Persist the intent while only the take lease is held.
        crate::replace_small(&offer_path(root, id), b"")?;
        crate::sync_dir(&root.join("tmp"))?;
    }
    if compared && let Some(startup_budget) = startup_budget {
        let now = deadline_now();
        if lock_deadline.saturating_duration_since(now) < PUBLISH_MARGIN {
            // The final journal transaction still has a bounded lock wait.
            lock_deadline = now + startup_budget.max(PUBLISH_MARGIN);
            deadline = lock_deadline + PUBLISH_MARGIN;
        }
    }
    // No long scan or rewrite runs with the journal locked. Recheck for a tombstone before
    // publication, and keep the claim until the journal and marker updates are durable.
    let _journal = lock_journal_until(root, lock_deadline)?;
    let state = claim.current_state(root, deadline)?;
    if state == Deleted {
        return Err(unrecoverable("recording was deleted during recovery"));
    }
    if state == claim.state && matches!(state, Finished(_)) {
        // A crash could have happened after writing the line, before syncing it.
        crate::sync_dir(directory)?;
        crate::journal_tail(root)?.0.sync_all()?;
        retire_published()?;
        return Ok(None);
    }
    if state != Unfinished || claim.state != Unfinished {
        return Ok(None);
    }
    check_deadline(Some(deadline))?;
    let finished = match publication {
        Publication::Existing(finish) => {
            crate::sync_dir(directory)?;
            finish
        }
        Publication::Part(movie, prepared) => {
            let finish = publish_part(&part, directory, &movie, prepared, None)?;
            in_finish(finish::Step::Published)?;
            finish
        }
    };
    append_finished(root, id, &finished, vec![])?;
    in_finish(finish::Step::Journaled)?;
    if let Err(error) = retire_published() {
        // The capture is already discoverable. A later pass only needs to finish cleanup.
        retry.push((id, error.to_string()));
    }
    Ok(Some(finished))
}

fn payload_budget_error() -> io::Error {
    io::Error::other("insufficient time to compare the published clip and part; both were kept")
}

/// Lowers the current worker thread's I/O priority for streaming only. The guard ends
/// before any journal lock acquisition or durable publication transaction.
pub(crate) struct BackgroundScan {
    #[cfg(windows)]
    entered: bool,
}

impl BackgroundScan {
    pub(crate) fn enter() -> Self {
        Self {
            #[cfg(windows)]
            entered: {
                use windows::Win32::System::Threading::{
                    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
                };
                // SAFETY: background mode can only be requested for the calling thread.
                unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) }
                    .is_ok()
            },
        }
    }
}

impl Drop for BackgroundScan {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.entered {
            use windows::Win32::System::Threading::{
                GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_END,
            };
            // SAFETY: the guard was entered and is dropped on this worker thread.
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END) };
        }
    }
}

fn unrecoverable(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn index_part(path: &Path, deadline: Option<Instant>) -> io::Result<Option<Fragmented>> {
    let mut file = CheckedReader::new(File::open(path)?, deadline);
    let (scan, len) = scan_recording_part(&mut file)?;
    if len == 0 {
        return Ok(None);
    }
    let empty = scan.fragments == 0
        && (scan.problem.is_none() && scan.whole_end == len
            || scan.truncated_at_eof && len - scan.whole_end <= MAX_EMPTY_TAIL)
        && matches_recording_init(&mut file, scan.movie.as_ref(), scan.whole_end)?;
    let problem = scan.problem;
    match movie_of(scan, len) {
        Ok(index) => Ok(Some(index)),
        Err(Error::NoVideo) if empty => Ok(None),
        Err(error) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            problem.map_or_else(|| error.to_string(), |why| format!("{error}: {why}")),
        )),
    }
}

// A hard-link publication can leave both names for the same file, including a damaged tail.
fn same_file(part: &Path, clip: &Path) -> io::Result<bool> {
    let part = File::open(part)?;
    let clip = File::open(clip)?;
    Ok(verified_rewrite::file_identity(&part)
        .ok()
        .zip(verified_rewrite::file_identity(&clip).ok())
        .is_some_and(|(a, b)| a == b))
}

fn ordinary_file(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !crate::is_reparse_point(&meta) => Ok(true),
        Ok(_) => Err(io::Error::other("expected an ordinary recording file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
#[path = "recovery_tests.rs"]
mod tests;
