//! Durable deletion of recorder-owned files. The existing recording marker is the lease.

use super::*;
use crate::{is_reparse_point, remove, replace_small, safe_capture_directory, sync_dir};
use std::io::Seek;

const EXTENSION: &str = "recording-discard";
const MAX_INTENT_BYTES: usize = 32 * 1024;
const NAMES: [&str; 4] = [
    PART_FILE,
    crate::CLIP_FILE,
    crate::owned::META,
    crate::verified_rewrite::RECEIPT,
];

struct Intent {
    relative: String,
    empty: bool,
    files: BTreeMap<String, OwnedFile>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Intent,
    Deleted,
    FileRemoved,
    FilesRemoved,
    MarkerRemoved,
    IntentRemoved,
}

pub(crate) enum DiscardReplay {
    Pending,
    Completed,
    OrphanRetired,
    LegacyRetired,
}

pub(crate) fn intent_path(root: &Path, id: CaptureId) -> PathBuf {
    root.join("tmp").join(format!("{id}.{EXTENSION}"))
}

/// Persists a confirmed discard before closing the file worker. Recovery will finish it
/// once the recording lease is no longer held.
pub fn request_recording_discard(root: &Path, started: &StartedRecording) -> io::Result<()> {
    check_marker_path(root, started)?;
    // The take's lease authorizes revocation without waiting for the journal. If saving
    // the full discard fails, later completion must still leave this take alone.
    if let Err(error) = revoke_export(root, started) {
        crate::completion_log(
            root,
            &format!("{}: saving discard revocation: {error}", started.id),
        );
    }
    let _publication = crate::completion::publication_lock(root, started.id)?;
    let _journal = lock_reservation(root, Instant::now() + RESERVATION_LOCK_WAIT)?;
    let ids = read_ids(root, None)?;
    if !ordinary_file(&started.marker)?
        && ids.owns_recording(started.id)
        && ids.deleted.contains(&started.id)
    {
        return Ok(());
    }
    install_intent(root, started, &ids, false).map(|_| ())
}

fn revoke_export(root: &Path, started: &StartedRecording) -> io::Result<()> {
    let tmp = root.join("tmp");
    if ordinary_file(&started.marker)? && safe_capture_directory(root, &tmp)? {
        let relative = discard_relative(root, &started.directory, started.id)?;
        let mut lease = started.lease.as_ref();
        lease.rewind()?;
        if marker_directory(root, &mut lease, started.id)?.as_ref() != Some(&started.directory) {
            return Err(io::Error::other(
                "The discard does not match its recording lease",
            ));
        }
        // Record the live worker's evidence before waiting for the publication or journal
        // lock. Startup cannot reconstruct the identities of files by their names alone.
        let revocation = discard_export_revocation(root, started.id);
        if ordinary_file(&revocation)? {
            let text = read_intent_text(&revocation)?;
            if text != "confirmed\n"
                && !parse_intent(&text, started.id)?
                    .is_some_and(|intent| !intent.empty && intent.relative == relative)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Conflicting discard revocation",
                ));
            }
        }
        let evidence = started_intent(started, relative, false);
        save_intent(&revocation, &evidence)?;
        sync_dir(&tmp)?;
    }
    Ok(())
}

pub(crate) fn recording_discard_id(path: &Path) -> Option<CaptureId> {
    if path.extension()? != EXTENSION {
        return None;
    }
    let text = path.file_stem()?.to_str()?;
    CaptureId::parse(text).filter(|id| id.to_text() == text)
}

/// Deletes a confirmed take after its file worker has released the recording lease.
pub fn discard_recording(root: &Path, started: &StartedRecording) -> io::Result<()> {
    discard_with(root, started, false, |_| Ok(()))
}

/// Discards a drained take only when its part is absent, empty, or an init segment.
pub fn discard_empty_recording(root: &Path, started: &StartedRecording) -> io::Result<()> {
    discard_with(root, started, true, |_| Ok(()))
}

fn discard_with(
    root: &Path,
    started: &StartedRecording,
    empty: bool,
    checkpoint: impl Fn(Step) -> io::Result<()>,
) -> io::Result<()> {
    check_marker_path(root, started)?;
    if !started.owns_lease_alone() {
        return Err(io::Error::other(
            "The file worker still holds the recording lease",
        ));
    }
    let _publication = crate::completion::publication_lock(root, started.id)?;
    let _journal = lock_reservation(root, Instant::now() + RESERVATION_LOCK_WAIT)?;
    let ids = read_ids(root, None)?;
    if !ordinary_file(&started.marker)? {
        return finish_intent_without_marker(root, started.id, &ids);
    }
    let intent = install_intent(root, started, &ids, empty)?;
    checkpoint(Step::Intent)?;
    complete(
        root,
        started.id,
        &started.marker,
        &started.directory,
        &intent,
        &ids,
        checkpoint,
    )
}

fn install_intent(
    root: &Path,
    started: &StartedRecording,
    ids: &JournalIds,
    empty: bool,
) -> io::Result<Intent> {
    if !ids.owns_recording(started.id) {
        return Err(io::Error::other(
            "The discard does not name a journaled recording",
        ));
    }
    let tmp = root.join("tmp");
    if !safe_capture_directory(root, &tmp)? {
        return Err(io::Error::other("The recording lease directory is missing"));
    }
    let relative = discard_relative(root, &started.directory, started.id)?;
    let mut lease = started.lease.as_ref();
    lease.rewind()?;
    if marker_directory(root, &mut lease, started.id)?.as_ref() != Some(&started.directory) {
        return Err(io::Error::other(
            "The discard does not match its recording lease",
        ));
    }
    let path = intent_path(root, started.id);
    let intent = if ordinary_file(&path)? {
        let intent = read_intent(&path, started.id)?
            .ok_or_else(|| io::Error::other("Legacy discard intent awaits recovery"))?;
        if intent.relative != relative || intent.empty != empty {
            return Err(io::Error::other("Conflicting recording discard intent"));
        }
        intent
    } else {
        let mut intent = started_intent(started, relative, empty);
        if started.has_unverified_media() {
            return Err(io::Error::other(
                "The recording media has no verified file identity",
            ));
        }
        if safe_capture_directory(root, &started.directory)? {
            if empty {
                verify_empty(&started.directory, &intent, None)?;
            }
            collect_cuts(&started.directory, &mut intent, None)?;
        }
        save_intent(&path, &intent)?;
        intent
    };
    sync_dir(&tmp)?;
    Ok(intent)
}

fn collect_cuts(
    directory: &Path,
    intent: &mut Intent,
    deadline: Option<Instant>,
) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        check_deadline(deadline)?;
        let entry = entry?;
        let name = entry.file_name();
        if let Some(name) = name.to_str().filter(|name| {
            // Media, record and receipt come only from the verified inventory: a file
            // with one of those names that the inventory doesn't hold isn't the take's.
            is_recording_file(name) && !NAMES.contains(name) && !intent.files.contains_key(*name)
        }) && let Ok(Some(file)) = open_for_removal(&entry.path())
            && let Ok(identity) = OwnedFile::of(&file)
        {
            intent.files.insert(name.to_owned(), identity);
        }
    }
    Ok(())
}

fn started_intent(started: &StartedRecording, relative: &str, empty: bool) -> Intent {
    Intent {
        relative: relative.to_owned(),
        empty,
        files: started
            .owned
            .lock()
            .expect("recording inventory lock")
            .iter()
            .map(|(&name, &identity)| (name.to_owned(), identity))
            .collect(),
    }
}

fn discard_relative<'a>(root: &Path, directory: &'a Path, id: CaptureId) -> io::Result<&'a str> {
    directory
        .strip_prefix(root)
        .ok()
        .and_then(Path::to_str)
        .filter(|text| reserved_path(text, id).is_some())
        .ok_or_else(|| io::Error::other("Invalid recording discard path"))
}

fn save_intent(path: &Path, intent: &Intent) -> io::Result<()> {
    let mode = if intent.empty { "empty" } else { "confirmed" };
    let mut text = format!("1\n{mode}\n{}\n", intent.relative);
    for (name, OwnedFile(volume, id, created)) in &intent.files {
        text.push_str(&format!("{name} {volume} {id} {created}\n"));
    }
    if text.len() > MAX_INTENT_BYTES {
        return Err(io::Error::other("Recording discard inventory is too large"));
    }
    replace_small(path, text.as_bytes())
}

fn check_marker_path(root: &Path, started: &StartedRecording) -> io::Result<()> {
    if started.marker
        != root
            .join("tmp")
            .join(format!("{}.{MARKER_EXTENSION}", started.id))
    {
        return Err(io::Error::other(
            "The discard does not match its recording lease",
        ));
    }
    Ok(())
}

fn verify_empty(directory: &Path, intent: &Intent, open_part: Option<&File>) -> io::Result<()> {
    if ordinary_file(&directory.join(crate::CLIP_FILE))? {
        return Err(io::Error::other("A published recording cannot be empty"));
    }
    let part = directory.join(PART_FILE);
    let mut file = match open_part {
        Some(file) => file.try_clone()?,
        None if ordinary_file(&part)? => {
            let file = File::open(&part)?;
            if intent.files.get(PART_FILE).copied() != Some(OwnedFile::of(&file)?) {
                return Err(io::Error::other(
                    "The empty part is not owned by this recording",
                ));
            }
            file
        }
        None => return Ok(()),
    };
    if file.metadata()?.len() != 0 && !mdcap_mux::reader_frag::is_init_only(&mut file)? {
        return Err(io::Error::other(
            "The recording part is not a verified empty file",
        ));
    }
    Ok(())
}

/// Replays a recording discard before attempting to recover media for this id. Returns
/// false if the intent is absent or the recorder still holds the lease.
pub fn resume_recording_discard(
    root: &Path,
    id: CaptureId,
    deadline: Option<Instant>,
) -> io::Result<bool> {
    let replay = resume_recording_discard_with(root, id, deadline, |_| Ok(()))?;
    Ok(!matches!(replay, DiscardReplay::Pending))
}

pub(crate) fn resume_recording_discard_with(
    root: &Path,
    id: CaptureId,
    deadline: Option<Instant>,
    checkpoint: impl Fn(Step) -> io::Result<()>,
) -> io::Result<DiscardReplay> {
    let tmp = root.join("tmp");
    let intent = intent_path(root, id);
    if !safe_capture_directory(root, &tmp)? {
        return Ok(DiscardReplay::Pending);
    }
    if !ordinary_file(&intent)? {
        return Ok(DiscardReplay::Pending);
    }
    let _publication = match deadline {
        Some(end) => crate::completion::publication_lock_until(root, id, end)?,
        None => crate::completion::publication_lock(root, id)?,
    };
    let _journal = match deadline {
        Some(deadline) => lock_journal_until(root, deadline)?,
        None => lock_reservation(root, Instant::now() + RESERVATION_LOCK_WAIT)?,
    };
    if !ordinary_file(&intent)? {
        return Ok(DiscardReplay::Pending);
    }
    let marker = tmp.join(format!("{id}.{MARKER_EXTENSION}"));
    if !ordinary_file(&marker)? {
        // A take that is still journaled as unfinished lost its marker instead of retiring
        // it (retirement follows `Deleted` or `Finished`). Keep a full intent: reconciliation
        // re-marks the take and a later replay completes the discard under that marker. A
        // legacy or unreadable intent carries no file identities and is retired as before.
        if read_ids(root, deadline)?.state(id) == RecordingState::Unfinished {
            match read_intent(&intent, id) {
                Ok(Some(_)) => return Ok(DiscardReplay::Pending),
                Ok(None) => {}
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {}
                // A read that failed for another reason says nothing about the intent: keep it.
                Err(error) => return Err(error),
            }
        }
        // The marker is the authority to touch the recording. Retire the intent alone.
        retire_intent(root, id)?;
        return Ok(DiscardReplay::OrphanRetired);
    }
    let mut lease = OpenOptions::new().read(true).write(true).open(&marker)?;
    match lease.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(DiscardReplay::Pending),
        Err(fs::TryLockError::Error(error)) => return Err(error),
    }
    let ids = read_ids(root, deadline)?;
    if !ids.owns_recording(id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "discard intent does not name a journaled recording",
        ));
    }
    let Some(intent) = read_intent(&intent, id)? else {
        // A legacy intent has no file identities. Let the ordinary recovery path
        // examine the marker and media without applying the old deletion request.
        retire_intent(root, id)?;
        return Ok(DiscardReplay::LegacyRetired);
    };
    let marked_directory = marker_directory(root, &mut lease, id)?;
    let directory = reserved_path(&intent.relative, id)
        .map(|path| root.join(path))
        .filter(|directory| marked_directory.as_ref() == Some(directory))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "recording discard intent does not match its lease marker",
            )
        })?;
    sync_dir(&tmp)?;
    complete(root, id, &marker, &directory, &intent, &ids, checkpoint)?;
    Ok(DiscardReplay::Completed)
}

fn finish_intent_without_marker(root: &Path, id: CaptureId, ids: &JournalIds) -> io::Result<()> {
    if !ids.owns_recording(id) || !ids.deleted.contains(&id) {
        return Err(io::Error::other(
            "The discard is missing its recording marker",
        ));
    }
    // The marker was retired only after syncing the owned-file cleanup.
    journal_tail(root)?.0.sync_all()?;
    retire_intent(root, id)
}

fn retire_intent(root: &Path, id: CaptureId) -> io::Result<()> {
    remove(&intent_path(root, id))?;
    sync_dir(&root.join("tmp"))
}

fn read_intent_text(path: &Path) -> io::Result<String> {
    let mut text = String::new();
    File::open(path)?
        .take(MAX_INTENT_BYTES as u64 + 1)
        .read_to_string(&mut text)?;
    if text.len() > MAX_INTENT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Recording discard path is too long",
        ));
    }
    Ok(text)
}

fn read_intent(path: &Path, id: CaptureId) -> io::Result<Option<Intent>> {
    parse_intent(&read_intent_text(path)?, id)
}

fn parse_intent(text: &str, id: CaptureId) -> io::Result<Option<Intent>> {
    let bad = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Unverified recording discard intent",
        )
    };
    let mut lines = text.lines();
    let first = lines.next();
    if first != Some("1") {
        if first.is_some_and(|line| reserved_path(line, id).is_some()) && lines.next().is_none() {
            return Ok(None);
        }
        return Err(bad());
    }
    let empty = match lines.next() {
        Some("empty") => true,
        Some("confirmed") => false,
        _ => return Err(bad()),
    };
    let relative = lines.next().ok_or_else(bad)?.to_owned();
    let mut files = BTreeMap::new();
    for line in lines {
        let mut fields = line.split_whitespace();
        let name = fields.next().ok_or_else(bad)?;
        if !NAMES.contains(&name) && !is_recording_file(name) {
            return Err(bad());
        }
        let volume = fields.next().and_then(|n| n.parse().ok()).ok_or_else(bad)?;
        let id = fields.next().and_then(|n| n.parse().ok()).ok_or_else(bad)?;
        let created = fields.next().and_then(|n| n.parse().ok()).ok_or_else(bad)?;
        if fields.next().is_some()
            || files
                .insert(name.to_owned(), OwnedFile(volume, id, created))
                .is_some()
        {
            return Err(bad());
        }
    }
    Ok(Some(Intent {
        relative,
        empty,
        files,
    }))
}

/// Replay a confirmed discard whose recorder could save only the revocation. The existing
/// recovery claim already owns the marker lease.
pub(crate) fn recover_revoked_discard(
    root: &Path,
    claim: &ClaimedRecording,
    deadline: Instant,
    checkpoint: impl Fn(Step) -> io::Result<()>,
) -> io::Result<bool> {
    let id = claim.entry.id;
    let revocation = discard_export_revocation(root, id);
    if !ordinary_file(&revocation)? {
        return Ok(false);
    }
    let _publication = crate::completion::publication_lock_until(root, id, deadline)?;
    let _journal = lock_journal_until(root, deadline)?;
    let ids = read_ids(root, Some(deadline))?;
    if !ids.owns_recording(id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Discard does not name a journaled recording",
        ));
    }
    let directory = claim.entry.directory.as_deref().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Discard has no valid recording directory",
        )
    })?;
    let relative = discard_relative(root, directory, id)?;
    let text = read_intent_text(&revocation)?;
    let mut intent = if text == "confirmed\n" {
        // Old revocations prove the choice to discard but have no file identities.
        Intent {
            relative: relative.into(),
            empty: false,
            files: BTreeMap::new(),
        }
    } else {
        parse_intent(&text, id)?
            .filter(|intent| !intent.empty && intent.relative == relative)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Discard does not match its recording lease",
                )
            })?
    };
    if safe_capture_directory(root, directory)? {
        let mut verified = BTreeMap::new();
        for (name, identity) in intent.files {
            check_deadline(Some(deadline))?;
            match open_owned_for_removal(&directory.join(&name), identity) {
                Ok(Some(_)) => {
                    verified.insert(name, identity);
                }
                Ok(None) => {}
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {}
                Err(error) => return Err(error),
            }
        }
        intent.files = verified;
        collect_cuts(directory, &mut intent, Some(deadline))?;
        for entry in fs::read_dir(directory)? {
            check_deadline(Some(deadline))?;
            let entry = entry?;
            let name = entry.file_name();
            if !entry.file_type()?.is_dir()
                && !name
                    .to_str()
                    .is_some_and(|name| intent.files.contains_key(name))
            {
                log_preserved(root, id, &name.to_string_lossy());
            }
        }
    }
    save_intent(&intent_path(root, id), &intent)?;
    sync_dir(&root.join("tmp"))?;
    checkpoint(Step::Intent)?;
    complete(
        root,
        id,
        &claim.entry.marker,
        directory,
        &intent,
        &ids,
        checkpoint,
    )?;
    Ok(true)
}

/// The caller holds the journal lock and lease. Keep the intent until cleanup is durable.
fn complete(
    root: &Path,
    id: CaptureId,
    marker: &Path,
    directory: &Path,
    intent: &Intent,
    ids: &JournalIds,
    checkpoint: impl Fn(Step) -> io::Result<()>,
) -> io::Result<()> {
    let exists = safe_capture_directory(root, directory)?;
    let deleted = ids.deleted.contains(&id);
    let mut removals = Vec::new();
    if exists {
        if !deleted {
            for name in NAMES {
                ordinary_file(&directory.join(name))?;
            }
        }
        for (name, &identity) in &intent.files {
            let path = directory.join(name);
            if deleted
                && fs::symlink_metadata(&path)
                    .is_ok_and(|meta| !meta.is_file() || is_reparse_point(&meta))
            {
                log_preserved(root, id, name);
                continue;
            }
            match open_owned_for_removal(&path, identity) {
                Ok(Some(file)) => removals.push((name, path, file)),
                Ok(None) => {}
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                    if !deleted {
                        return Err(io::Error::other(error));
                    }
                    log_preserved(root, id, name);
                }
                Err(error) => return Err(error),
            }
        }
        if intent.empty && !deleted {
            let part = removals
                .iter()
                .find(|(name, _, _)| name.as_str() == PART_FILE);
            verify_empty(directory, intent, part.map(|(_, _, file)| file))?;
        }
    }
    let (mut journal, tail) = journal_tail(root)?;
    if !deleted {
        append(&mut journal, &tail, [Record::Deleted { id, extra: vec![] }])?;
    } else {
        journal.sync_all()?;
    }
    checkpoint(Step::Deleted)?;
    if exists {
        crate::completion::preserve_export_cleanup(root, directory, id)?;
        for (_, path, file) in removals {
            remove_owned_handle(&path, file)?;
            checkpoint(Step::FileRemoved)?;
        }
        sync_dir(directory)?;
        match fs::remove_dir(directory) {
            Ok(()) => sync_dir(directory.parent().expect("capture has a parent"))?,
            Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => {}
            Err(error) => return Err(error),
        }
    }
    checkpoint(Step::FilesRemoved)?;
    let tmp = root.join("tmp");
    remove(&crate::recovery::offer_path(root, id))?;
    remove(&discard_export_revocation(root, id))?;
    remove(marker)?;
    sync_dir(&tmp)?;
    checkpoint(Step::MarkerRemoved)?;
    retire_intent(root, id)?;
    checkpoint(Step::IntentRemoved)
}

fn log_preserved(root: &Path, id: CaptureId, name: &str) {
    crate::completion_log(
        root,
        &format!("{id}: discard preserved {name} because its identity could not be verified"),
    );
}

fn open_for_removal(path: &Path) -> io::Result<Option<File>> {
    #[cfg(windows)]
    let opened = crate::disk::open_for_removal(path);
    #[cfg(not(windows))]
    let opened = File::open(path);
    let file = match opened {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || is_reparse_point(&metadata) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Recording file was replaced or is unverified: {}",
                path.display()
            ),
        ));
    }
    Ok(Some(file))
}

fn open_owned_for_removal(path: &Path, expected: OwnedFile) -> io::Result<Option<File>> {
    let file = open_for_removal(path)?;
    if file
        .as_ref()
        .is_some_and(|file| OwnedFile::of(file).ok() != Some(expected))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Recording file was replaced or is unverified: {}",
                path.display()
            ),
        ));
    }
    Ok(file)
}
fn remove_owned_handle(_path: &Path, file: File) -> io::Result<()> {
    #[cfg(windows)]
    return crate::disk::remove_by_handle(&file);
    #[cfg(not(windows))]
    return remove(_path);
}

pub(crate) fn remove_owned(path: &Path, expected: OwnedFile) -> io::Result<()> {
    if let Some(file) = open_owned_for_removal(path, expected)? {
        remove_owned_handle(path, file)?;
    }
    Ok(())
}

/// A name a recording's writers give a file: one of [`crate::owned::RECORDING`], a durable
/// write's temporary, or a temporary of the trim's writer.
fn is_recording_file(name: &str) -> bool {
    crate::owned::RECORDING.contains(&name)
        || crate::owned::is_write_temp(name)
        || crate::owned::is_cuts_temp(name)
}

fn ordinary_file(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !is_reparse_point(&meta) => Ok(true),
        Ok(_) => Err(io::Error::other("Expected an ordinary recording file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        process::{Child, Command},
        thread,
        time::{SystemTime, UNIX_EPOCH},
    };

    const CHILD_ROOT: &str = "MDCAP_R14C_DISCARD_CHILD_ROOT";
    const CHILD_POINT: &str = "MDCAP_R14C_DISCARD_CHILD_POINT";
    // Files the recording's other writers leave: the trim, the timeline and the thumbnail.
    const CUTS_ARTIFACTS: &[&str] = &[
        "cuts.txt",
        "cuts.txt.lock",
        "cuts.txt.corrupt",
        "cuts.txt.123.0.tmp",
        "strip.png",
        "thumb.png",
        ".mdcap-123-0.tmp",
    ];
    const OTHER_FILES: &[&str] = &[
        "notes.txt",
        "cuts.txt.backup",
        "cuts.txt.123.tmp",
        "cuts.txt.123.0.tmp.bak",
        "cuts.txt.0123.0.tmp",
        "cuts.txt.0.0.tmp",
        "cuts.txt.123.x.tmp",
    ];

    #[test]
    fn discard_child() {
        let Some(root) = std::env::var_os(CHILD_ROOT).map(PathBuf::from) else {
            return;
        };
        let point = std::env::var(CHILD_POINT).unwrap();
        let empty = matches!(point.as_str(), "empty-intent" | "empty-restored");
        let started = start_recording(
            &root,
            &RecordingStart {
                time_ms: 10,
                fields: Fields {
                    year: 2026,
                    month: 12,
                    day: 7,
                    ..Fields::default()
                },
                region: Rect::new(0, 0, 640, 480),
                source: "test",
                extra_meta: "",
            },
        )
        .unwrap();
        let id = started.id;
        for name in CUTS_ARTIFACTS {
            fs::write(started.directory.join(name), b"cuts").unwrap();
        }
        for name in OTHER_FILES {
            fs::write(started.directory.join(name), b"user-owned").unwrap();
        }
        fs::create_dir(started.directory.join("cuts.txt.123.1.tmp")).unwrap();
        if empty {
            let file = File::create(started.part_path()).unwrap();
            started.register(PART_FILE, OwnedFile::of(&file).unwrap());
        } else {
            for (name, data) in [
                (PART_FILE, &b"unpublished media"[..]),
                (crate::CLIP_FILE, &b"published media"[..]),
                (crate::verified_rewrite::RECEIPT, &b"receipt"[..]),
            ] {
                let owned = write_owned(&started.directory.join(name), data)
                    .unwrap()
                    .unwrap();
                started.register(name, owned);
            }
        }
        discard_with(&root, &started, empty, |step| {
            let stop_at = match point.as_str() {
                "deleted" | "foreign-after-deleted" => Step::Deleted,
                "file-removed" => Step::FileRemoved,
                "marker-removed" => Step::MarkerRemoved,
                _ => Step::Intent,
            };
            if step == stop_at {
                let signal = root.join("ready.tmp");
                fs::write(&signal, id.to_text())?;
                fs::rename(&signal, root.join("ready"))?;
                loop {
                    thread::park();
                }
            }
            Ok(())
        })
        .unwrap();
    }

    struct Running(Child);

    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn interrupted_recording_discard_replays_the_intent_and_preserves_other_files() {
        for point in [
            "intent",
            "deleted",
            "file-removed",
            "foreign-after-deleted",
            "marker-removed",
            "empty-intent",
            "empty-restored",
        ] {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = std::env::temp_dir()
                .join(format!("mdcap-r14c-discard-{}-{nonce}", std::process::id()));
            let mut child = Running(
                Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "recording::discard::tests::discard_child"])
                    .env(CHILD_ROOT, &root)
                    .env(CHILD_POINT, point)
                    .spawn()
                    .unwrap(),
            );
            let deadline = Instant::now() + Duration::from_secs(60);
            let ready = root.join("ready");
            let id = loop {
                match fs::read_to_string(&ready) {
                    Ok(text) => {
                        let id = CaptureId::parse(&text)
                            .filter(|id| id.to_text() == text)
                            .unwrap_or_else(|| {
                                panic!("invalid readiness signal at {point}: {text:?}")
                            });
                        if let Some(status) = child.0.try_wait().unwrap() {
                            panic!(
                                "discard child exited at {point} before the test killed it: {status}"
                            );
                        }
                        break id;
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => panic!("read discard readiness at {point}: {error}"),
                }
                if let Some(status) = child.0.try_wait().unwrap() {
                    panic!("discard child exited before reaching {point}: {status}");
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for the live discard child to reach {point}"
                );
                thread::sleep(Duration::from_millis(10));
            };
            child.0.kill().unwrap();
            child.0.wait().unwrap();

            let intent = intent_path(&root, id);
            assert!(
                intent.is_file(),
                "the discard intent must survive the crash"
            );
            let capture = root.join(read_intent(&intent, id).unwrap().unwrap().relative);
            let marker = root.join("tmp").join(format!("{id}.{MARKER_EXTENSION}"));
            let foreign = capture.join(crate::CLIP_FILE);
            if point == "foreign-after-deleted" {
                fs::rename(&foreign, capture.join("renamed-original")).unwrap();
                fs::write(&foreign, b"foreign clip after tombstone").unwrap();
                fs::rename(
                    capture.join(crate::owned::CUTS),
                    capture.join("renamed-cuts"),
                )
                .unwrap();
                fs::write(
                    capture.join(crate::owned::CUTS),
                    b"foreign cuts after tombstone",
                )
                .unwrap();
            }
            if point == "marker-removed" {
                assert!(
                    !marker.exists(),
                    "retire the marker before removing the intent"
                );
                assert!(!capture.join(PART_FILE).exists());
            } else {
                assert!(marker.exists());
                assert!(capture.join(PART_FILE).exists());
            }
            assert!(
                claim_recording(&root, id).unwrap().is_none(),
                "a discard must block media recovery"
            );
            let assert_deleted = |expected| {
                let log = fs::read_to_string(root.join("journal.txt")).unwrap();
                assert_eq!(
                    log.lines()
                        .filter(|line| matches!(journal::decode_line(line),
                    Ok(Record::Deleted { id: deleted, .. }) if deleted == id))
                        .count(),
                    expected
                );
            };
            assert_deleted(usize::from(matches!(
                point,
                "deleted" | "file-removed" | "foreign-after-deleted" | "marker-removed"
            )));
            if point == "empty-restored" {
                let part = capture.join(PART_FILE);
                fs::write(&part, b"restored media").unwrap();
                assert!(resume_recording_discard(&root, id, None).is_err());
                assert_eq!(fs::read(part).unwrap(), b"restored media");
                assert_deleted(0);
                fs::remove_dir_all(root).unwrap();
                continue;
            }
            if point != "deleted" {
                let report = crate::recover_recordings(
                    &root,
                    &crate::SystemFreeSpace,
                    Instant::now() + Duration::from_secs(5),
                )
                .unwrap();
                assert!(report.recovered.is_empty() && report.unrecoverable.is_empty());
                assert!(!intent.exists());
            }
            crate::recover(&root, None).unwrap();
            crate::recover(&root, None).unwrap();
            assert_deleted(1);
            assert!(!intent.exists());
            assert!(
                !root
                    .join("tmp")
                    .join(format!("{id}.{MARKER_EXTENSION}"))
                    .exists()
            );
            for name in [
                PART_FILE,
                crate::CLIP_FILE,
                "meta.txt",
                crate::verified_rewrite::RECEIPT,
            ] {
                let path = capture.join(name);
                if point == "foreign-after-deleted" && path == foreign {
                    assert_eq!(fs::read(path).unwrap(), b"foreign clip after tombstone");
                } else {
                    assert!(!path.exists(), "{point}: {name}");
                }
            }
            for name in CUTS_ARTIFACTS {
                let path = capture.join(name);
                if point == "foreign-after-deleted" && *name == "cuts.txt" {
                    assert_eq!(fs::read(path).unwrap(), b"foreign cuts after tombstone");
                } else {
                    assert!(!path.exists(), "{point}: {name}");
                }
            }
            for name in OTHER_FILES {
                assert_eq!(
                    fs::read(capture.join(name)).unwrap(),
                    b"user-owned",
                    "{point}: {name}"
                );
            }
            assert!(capture.join("cuts.txt.123.1.tmp").is_dir());
            fs::remove_dir_all(root).unwrap();
        }
    }
}
