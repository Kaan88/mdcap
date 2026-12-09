//! R3b: recover published clips and the validated prefix of abandoned recording parts.

use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use mdcap_model::ids::CaptureId;
use mdcap_mux::{
    Error,
    movie::Movie,
    reader::read_index,
    reader_frag::{Fragmented, movie_of, read_fragmented_index, scan_recording_part},
};

use crate::{
    CLIP_FILE, Finish, FreeSpace, Published,
    finish::{
        self, CheckedReader, PreparedPart, RewriteOptions, append_finished, compare_samples,
        complete_part, finish_details, prepare_part, publish_part, retire_part,
    },
    recording::{
        ClaimedRecording, PART_FILE, RecordingState, append_deleted, check_deadline,
        claim_recording_with, discard_state, is_deadline, lock_journal_until, marker_id,
        reap_empty_directory, recording_state, retire_marker,
    },
    verified_rewrite,
};

// Leave one margin to acquire the lock after a rewrite and one for the durable transaction.
const PUBLISH_MARGIN: Duration = Duration::from_millis(250);
const MAX_EMPTY_TAIL: u64 = 16;
const DISCARD_EXTENSION: &str = "recording-discard";

/// A recording that acquired a durable `Finished` entry during recovery.
#[derive(Debug)]
pub struct RecoveredRecording {
    pub id: CaptureId,
    pub finish: Finish,
}

/// The work completed in this pass. Per-recording I/O errors are logged and left for retry.
#[derive(Debug, Default)]
pub struct RecordingRecovery {
    pub recovered: Vec<RecoveredRecording>,
    /// Interrupted states needing attention, with the recording ID and a diagnostic reason.
    pub unrecoverable: Vec<(CaptureId, String)>,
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
    recover_with(root, space, deadline, |_| Ok(()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Claimed,
    TempsRemoved,
    ComparingPayload,
    Finish(finish::Step),
    MarkerRetired,
}

enum Publication {
    Existing(Finish),
    Part(Movie, PreparedPart),
}

fn recover_with(
    root: &Path,
    space: &dyn FreeSpace,
    deadline: Instant,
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
    Ok(recover_entries(
        root,
        space,
        deadline,
        &checkpoint,
        entries.map(|entry| entry.map(|e| e.path())),
    ))
}

fn recover_entries(
    root: &Path,
    space: &dyn FreeSpace,
    deadline: Instant,
    checkpoint: &impl Fn(Step) -> io::Result<()>,
    entries: impl Iterator<Item = io::Result<PathBuf>>,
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
                crate::log_cleanup_error(&root.join("tmp"), &error);
                continue;
            }
        };
        let Some(id) = marker_id(&path) else {
            if path.extension().is_some_and(|ext| ext == DISCARD_EXTENSION)
                && let Some(id) = path
                    .file_stem()
                    .and_then(|stem| CaptureId::parse(stem.to_str()?))
                && !path
                    .with_extension(crate::recording::MARKER_EXTENSION)
                    .try_exists()
                    .unwrap_or(true)
                && path.try_exists().unwrap_or(false)
            {
                report
                    .unrecoverable
                    .push((id, "recording discard is missing its lease marker".into()));
            }
            continue;
        };
        let recovered = (|| {
            let Some(claim) = claim_recording_with(root, id, Some(deadline))? else {
                return Ok(None);
            };
            recover_one(root, &claim, space, deadline, checkpoint)
        })();
        match recovered {
            Ok(Some(finish)) => report.recovered.push(RecoveredRecording { id, finish }),
            Ok(None) => {}
            Err(error) if is_deadline(&error) => {
                report.timed_out = true;
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                report.unrecoverable.push((id, error.to_string()));
            }
            Err(error) => crate::log_cleanup_error(&path, &error),
        }
    }
    report
}

fn recover_one(
    root: &Path,
    claim: &ClaimedRecording,
    space: &dyn FreeSpace,
    deadline: Instant,
    checkpoint: &impl Fn(Step) -> io::Result<()>,
) -> io::Result<Option<Finish>> {
    use RecordingState::{Deleted, Finished, OtherCapture, Unfinished, Unjournaled};
    if claim.state == OtherCapture {
        return Err(unrecoverable(
            "recording marker names a non-recording capture",
        ));
    }
    checkpoint(Step::Claimed)?;
    let id = claim.entry.id;
    let retire = || {
        retire_marker(&claim.entry.marker, crate::sync_dir)?;
        checkpoint(Step::MarkerRetired)
    };
    if replay_discard(root, claim, deadline)? {
        return Ok(None);
    }
    let directory = match claim.entry.directory.as_deref() {
        Some(path) if crate::safe_capture_directory(root, path)? => Some(path),
        _ => None,
    };
    let lock_deadline = deadline.checked_sub(PUBLISH_MARGIN).unwrap_or(deadline);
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
            if recording_state(root, id, deadline)? == claim.state {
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
    if claim.state == Finished && !has_clip {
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

    if claim.state == Unjournaled || claim.state == Finished || (!has_clip && part_index.is_none())
    {
        let _journal = lock_journal_until(root, lock_deadline)?;
        if recording_state(root, id, deadline)? != claim.state {
            return Ok(None);
        }
        if claim.state == Finished {
            // A crash could have happened after writing the line, before syncing it.
            crate::journal_tail(root)?.0.sync_all()?;
            retire_published()?;
        } else {
            let removed = reap_empty_directory(directory, has_part)?;
            if claim.state == Unfinished {
                append_deleted(root, id)?;
            }
            if !removed {
                return Err(unrecoverable("empty recording folder holds other files"));
            }
            retire()?;
        }
        return Ok(None);
    }

    let open = |path: &Path| File::open(path).map(|file| CheckedReader::new(file, budget));
    let publication = if has_clip {
        let mut existing = open(&clip)?;
        let (movie, published) = match read_index(&mut existing) {
            Ok(movie) => (movie, Published::Progressive),
            Err(error) if error.kind() == io::ErrorKind::InvalidData => (
                read_fragmented_index(&mut existing)?.movie,
                Published::Fragmented,
            ),
            Err(error) => return Err(error),
        };
        if !same_file && let Some(scanned) = &part_index {
            let mut source = open(&part)?;
            let verified = published == Published::Progressive
                && verified_rewrite::matches(directory, source.inner(), existing.inner());
            if !verified {
                checkpoint(Step::ComparingPayload)?;
            }
            let payloads = (!verified).then_some((&mut source, &mut existing));
            compare_samples(&scanned.movie, &movie, payloads, None, budget)?;
        }
        Publication::Existing(finish_details(clip, &movie, published, None)?)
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
        Publication::Part(scanned.movie, prepared)
    } else {
        return Ok(None);
    };

    // No long scan or rewrite runs with the journal locked. Recheck for a tombstone before
    // publication, and keep the claim until the journal and marker updates are durable.
    let _journal = lock_journal_until(root, lock_deadline)?;
    let state = recording_state(root, id, deadline)?;
    if state == Deleted {
        return Err(unrecoverable("recording was deleted during recovery"));
    }
    if state != Unfinished {
        return Ok(None);
    }
    check_deadline(Some(deadline))?;
    let finished = match publication {
        Publication::Existing(finish) => {
            crate::sync_dir(directory)?;
            finish
        }
        Publication::Part(movie, prepared) => {
            let finish = publish_part(&part, directory, &movie, prepared)?;
            in_finish(finish::Step::Published)?;
            finish
        }
    };
    append_finished(root, id, &finished, vec![])?;
    in_finish(finish::Step::Journaled)?;
    if let Err(error) = retire_published() {
        // The capture is already discoverable. A later pass only needs to finish cleanup.
        crate::log_cleanup_error(&claim.entry.marker, &error);
    }
    Ok(Some(finished))
}

/// Replays the recorder-specific intent before any attempt to publish. The caller holds
/// the per-take lease. The intent remains durable until the tombstone and cleanup are done.
fn replay_discard(root: &Path, claim: &ClaimedRecording, deadline: Instant) -> io::Result<bool> {
    let id = claim.entry.id;
    let intent = root.join("tmp").join(format!("{id}.{DISCARD_EXTENSION}"));
    if !ordinary_file(&intent)? {
        return Ok(false);
    }
    let mut text = String::new();
    File::open(&intent)?.take(4097).read_to_string(&mut text)?;
    let directory = crate::reserved_path(&text, id)
        .filter(|_| text.len() <= 4096)
        .map(|relative| root.join(relative))
        .filter(|path| claim.entry.directory.as_ref() == Some(path))
        .ok_or_else(|| unrecoverable("recording discard intent does not match its lease marker"))?;

    let _journal = lock_journal_until(root, deadline)?;
    let state = discard_state(root, id, deadline)?
        .ok_or_else(|| unrecoverable("discard intent does not name a journaled recording"))?;
    let directory_exists = crate::safe_capture_directory(root, &directory)?;
    if state == RecordingState::Deleted {
        crate::journal_tail(root)?.0.sync_all()?;
    } else {
        append_deleted(root, id)?;
    }
    if directory_exists {
        for name in [PART_FILE, CLIP_FILE, "meta.txt"] {
            let file = directory.join(name);
            if ordinary_file(&file)? {
                crate::remove(&file)?;
            }
        }
        verified_rewrite::remove(&directory)?;
        crate::sync_dir(&directory)?;
        match fs::remove_dir(&directory) {
            Ok(()) => crate::sync_dir(directory.parent().expect("capture directory has a parent"))?,
            Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => {}
            Err(error) => return Err(error),
        }
    }
    crate::remove(&intent)?;
    crate::sync_dir(&root.join("tmp"))?;
    retire_marker(&claim.entry.marker, crate::sync_dir)?;
    Ok(true)
}

fn unrecoverable(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn index_part(path: &Path, deadline: Option<Instant>) -> io::Result<Option<Fragmented>> {
    let (scan, len) = scan_recording_part(&mut CheckedReader::new(File::open(path)?, deadline))?;
    if len == 0 {
        return Ok(None);
    }
    let empty = scan.fragments == 0
        && (scan.problem.is_none() && scan.whole_end == len
            || scan.truncated_at_eof && len - scan.whole_end <= MAX_EMPTY_TAIL);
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
