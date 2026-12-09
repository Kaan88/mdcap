//! R3b: recover published clips and the validated prefix of abandoned recording parts.

use std::{
    fs::{self, File},
    io,
    path::Path,
    time::{Duration, Instant},
};

use mdcap_model::ids::CaptureId;
use mdcap_mux::{movie::Movie, reader::read_index, reader_frag::read_fragmented_index};

use crate::{
    CLIP_FILE, Finish, FreeSpace, Published,
    finish::{
        self, CheckedReader, PreparedPart, RewriteOptions, append_finished, compare_samples,
        finish_details, prepare_part, publish_part, retire_part,
    },
    recording::{
        ClaimedRecording, PART_FILE, RecordingState, check_deadline, claim_recording_with,
        lock_journal_until, marker_id, recording_state, retire_marker,
    },
};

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
    /// The deadline was reached and a later pass can continue.
    pub timed_out: bool,
}

/// Recovers recordings named by their R1 markers. A live lease or a journaled deletion
/// prevents recovery. Already journaled clips only need their interrupted cleanup resumed.
/// A missing or unusable part offers no clip; unplayable media is left on disk.
///
/// Run this on a worker, never on the resident or UI thread. The deadline bounds journal lock
/// waits and is checked between range reads, streaming chunks and before publication. A system
/// I/O call, index operation or the final publish-and-journal transaction may finish past it.
/// R14e will call this after checking R14a's process lease; this function claims the per-take lease.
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
    let mut report = RecordingRecovery::default();
    if check_deadline(Some(deadline)).is_err() {
        report.timed_out = true;
        return Ok(report);
    }
    let tmp = root.join("tmp");
    let entries = match fs::read_dir(&tmp) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(report),
        Err(error) => return Err(error),
    };
    for entry in entries {
        if check_deadline(Some(deadline)).is_err() {
            report.timed_out = true;
            break;
        }
        let path = entry?.path();
        let Some(id) = marker_id(&path) else { continue };
        let recovered = (|| {
            let Some(claim) = claim_recording_with(root, id, Some(deadline))? else {
                return Ok(None);
            };
            recover_one(root, &claim, space, deadline, &checkpoint)
        })();
        match recovered {
            Ok(Some(finish)) => report.recovered.push(RecoveredRecording { id, finish }),
            Ok(None) => {}
            Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                report.timed_out = true;
                break;
            }
            Err(error) => crate::log_cleanup_error(&path, &error),
        }
    }
    Ok(report)
}

fn recover_one(
    root: &Path,
    claim: &ClaimedRecording,
    space: &dyn FreeSpace,
    deadline: Instant,
    checkpoint: &impl Fn(Step) -> io::Result<()>,
) -> io::Result<Option<Finish>> {
    use RecordingState::{Deleted, Finished, OtherCapture, Unfinished, Unjournaled};
    if matches!(claim.state, Deleted | OtherCapture) {
        return Ok(None);
    }
    checkpoint(Step::Claimed)?;
    let id = claim.entry.id;
    let directory = match claim.entry.directory.as_deref() {
        Some(path) if crate::safe_capture_directory(root, path)? => Some(path),
        _ => None,
    };
    let retire = || {
        retire_marker(&claim.entry.marker, crate::sync_dir)?;
        checkpoint(Step::MarkerRetired)
    };
    let Some(directory) = directory else {
        if claim.state == Unjournaled
            || (claim.state == Unfinished && claim.entry.directory.is_some())
        {
            let _journal = lock_journal_until(root, deadline)?;
            if recording_state(root, id, deadline)? == claim.state {
                retire()?;
            }
        }
        return Ok(None);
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
    if (claim.state == Unjournaled && (has_part || has_clip))
        || (claim.state == Finished && !has_clip)
    {
        return Ok(None);
    }
    check_deadline(Some(deadline))?;
    crate::remove_temps_before(directory, Duration::ZERO, Some(deadline))?;
    checkpoint(Step::TempsRemoved)?;

    if claim.state == Unjournaled || claim.state == Finished || (!has_part && !has_clip) {
        let _journal = lock_journal_until(root, deadline)?;
        if recording_state(root, id, deadline)? != claim.state {
            return Ok(None);
        }
        if claim.state == Unjournaled && !reap_failed_start(directory)? {
            return Ok(None);
        }
        if claim.state == Finished {
            // A crash could have happened after writing the line, before syncing it.
            crate::journal_tail(root)?.0.sync_all()?;
            retire_published()?;
        } else {
            retire()?;
        }
        return Ok(None);
    }

    let budget = Some(deadline);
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
        if has_part {
            let mut source = open(&part)?;
            let scanned = read_fragmented_index(&mut source)?;
            compare_samples(&mut source, &scanned.movie, &mut existing, &movie, None)?;
        }
        Publication::Existing(finish_details(clip, &movie, published, None)?)
    } else {
        let scanned = read_fragmented_index(&mut open(&part)?)?;
        let options = RewriteOptions {
            space,
            deadline: budget,
            checkpoint: &in_finish,
        };
        let prepared = prepare_part(&part, directory, &scanned, true, &options)?;
        Publication::Part(scanned.movie, prepared)
    };

    // No long scan or rewrite runs with the journal locked. Recheck for a tombstone before
    // publication, and keep the claim until the journal and marker updates are durable.
    let _journal = lock_journal_until(root, deadline)?;
    if recording_state(root, id, deadline)? != Unfinished {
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
    append_finished(root, id, &finished)?;
    in_finish(finish::Step::Journaled)?;
    if let Err(error) = retire_published() {
        // The capture is already discoverable. A later pass only needs to finish cleanup.
        crate::log_cleanup_error(&claim.entry.marker, &error);
    }
    Ok(Some(finished))
}

fn ordinary_file(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !crate::is_reparse_point(&meta) => Ok(true),
        Ok(_) => Err(io::Error::other("expected an ordinary recording file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Removes only a failed start's metadata and its now-empty directory.
fn reap_failed_start(directory: &Path) -> io::Result<bool> {
    for entry in fs::read_dir(directory)? {
        if entry?.file_name() != "meta.txt" {
            return Ok(false);
        }
    }
    let meta = directory.join("meta.txt");
    if ordinary_file(&meta)? {
        crate::remove(&meta)?;
    }
    fs::remove_dir(directory)?;
    if let Some(day) = directory.parent() {
        crate::sync_dir(day)?;
    }
    Ok(true)
}

#[cfg(test)]
#[path = "recovery_tests.rs"]
mod tests;
