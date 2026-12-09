//! R3b: recover published clips and the validated prefix of abandoned recording parts.

use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use mdcap_model::{ids::CaptureId, journal::Record};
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
        complete_part, finish_details, prepare_part, publish_part, retire_part, small_eof_tear,
    },
    recording::{
        ClaimedRecording, PART_FILE, RecordingState, check_deadline, claim_recording_with,
        is_deadline, lock_journal_until, marker_id, recording_state, retire_marker,
    },
};

// Leave one margin to acquire the lock after a rewrite and one for the durable transaction.
const PUBLISH_MARGIN: Duration = Duration::from_millis(250);
const MAX_EMPTY_TAIL: u64 = 16;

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
        let Some(id) = marker_id(&path) else { continue };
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
    checkpoint(Step::TempsRemoved)?;

    let budget = Some(lock_deadline);
    let part_index = if has_part {
        index_part(&part, budget)?
    } else {
        None
    };
    if has_clip
        && let Some(index) = &part_index
        && !complete_part(index)
        && !small_eof_tear(index)
        && !same_file(&part, &clip)?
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
            if has_part {
                retire_part(&part, directory)?;
            }
            let removed = reap_empty_directory(directory)?;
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
        if let Some(scanned) = &part_index {
            let mut source = open(&part)?;
            compare_samples(&mut source, &scanned.movie, &mut existing, &movie, None)?;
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

fn unrecoverable(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn index_part(path: &Path, deadline: Option<Instant>) -> io::Result<Option<Fragmented>> {
    let (scan, len) = scan_recording_part(&mut CheckedReader::new(File::open(path)?, deadline))?;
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

// On Unix, no-replace publication hard-links the part before removing its old name.
// Matching names for the same inode preserve every byte, even beyond a damaged prefix.
fn same_file(part: &Path, clip: &Path) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let part = fs::metadata(part)?;
        let clip = fs::metadata(clip)?;
        Ok((part.dev(), part.ino()) == (clip.dev(), clip.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = (part, clip);
        Ok(false)
    }
}

fn append_deleted(root: &Path, id: CaptureId) -> io::Result<()> {
    let (mut file, tail) = crate::journal_tail(root)?;
    crate::append(&mut file, &tail, [Record::Deleted { id, extra: vec![] }])
}

fn ordinary_file(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !crate::is_reparse_point(&meta) => Ok(true),
        Ok(_) => Err(io::Error::other("expected an ordinary recording file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Removes only the recording's metadata and its now-empty directory.
fn reap_empty_directory(directory: &Path) -> io::Result<bool> {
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
