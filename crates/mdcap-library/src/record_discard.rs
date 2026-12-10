//! Durable deletion of recorder-owned files. The existing recording marker is the lease.

use super::*;
use crate::{is_reparse_point, remove, replace_small, safe_capture_directory, sync_dir};
use std::io::Seek;

const EXTENSION: &str = "recording-discard";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Intent,
    Deleted,
    FilesRemoved,
    MarkerRemoved,
    IntentRemoved,
}

pub(crate) enum DiscardReplay {
    Pending,
    Completed,
    OrphanRetired,
}

pub(super) fn intent_path(root: &Path, id: CaptureId) -> PathBuf {
    root.join("tmp").join(format!("{id}.{EXTENSION}"))
}

/// Persists a confirmed discard before closing the file worker. Recovery will finish it
/// once the recording lease is no longer held.
pub fn request_recording_discard(root: &Path, started: &StartedRecording) -> io::Result<()> {
    check_marker_path(root, started)?;
    // The take's lease authorizes revocation without waiting for the journal. If saving
    // the full discard fails, later completion must still leave this take alone.
    if ordinary_file(&started.marker)? && safe_capture_directory(root, &root.join("tmp"))? {
        let revocation = discard_export_revocation(root, started.id);
        if !ordinary_file(&revocation)? {
            write_new(&revocation, b"confirmed\n")?;
        }
        sync_dir(&root.join("tmp"))?;
    }
    let _publication = crate::completion::publication_lock(root, started.id)?;
    let _journal = lock_reservation(root, Instant::now() + RESERVATION_LOCK_WAIT)?;
    let ids = read_ids(root, None)?;
    if !ordinary_file(&started.marker)?
        && ids.created.get(&started.id) == Some(&CaptureKind::Recording)
        && ids.deleted.contains(&started.id)
    {
        return Ok(());
    }
    install_intent(root, started, &ids)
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
    let exists = safe_capture_directory(root, &started.directory)?;
    if empty && exists {
        verify_empty(started)?;
    }

    let _publication = crate::completion::publication_lock(root, started.id)?;
    let _journal = lock_reservation(root, Instant::now() + RESERVATION_LOCK_WAIT)?;
    let ids = read_ids(root, None)?;
    if !ordinary_file(&started.marker)? {
        return finish_intent_without_marker(root, started.id, &ids);
    }
    install_intent(root, started, &ids)?;
    checkpoint(Step::Intent)?;
    complete(
        root,
        started.id,
        &started.marker,
        &started.directory,
        &ids,
        checkpoint,
    )
}

fn install_intent(root: &Path, started: &StartedRecording, ids: &JournalIds) -> io::Result<()> {
    if ids.created.get(&started.id) != Some(&CaptureKind::Recording) {
        return Err(io::Error::other(
            "The discard does not name a journaled recording",
        ));
    }
    let tmp = root.join("tmp");
    if !safe_capture_directory(root, &tmp)? {
        return Err(io::Error::other("The recording lease directory is missing"));
    }
    let relative = started
        .directory
        .strip_prefix(root)
        .ok()
        .and_then(Path::to_str)
        .filter(|text| reserved_path(text, started.id).is_some())
        .ok_or_else(|| io::Error::other("Invalid recording discard path"))?;
    let mut lease = started.lease.as_ref();
    lease.rewind()?;
    if marker_directory(root, &mut lease, started.id)?.as_ref() != Some(&started.directory) {
        return Err(io::Error::other(
            "The discard does not match its recording lease",
        ));
    }
    let intent = intent_path(root, started.id);
    if ordinary_file(&intent)? {
        if read_intent(&intent)? != relative {
            return Err(io::Error::other("Conflicting recording discard intent"));
        }
    } else {
        replace_small(&intent, relative.as_bytes())?;
    }
    sync_dir(&tmp)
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

fn verify_empty(started: &StartedRecording) -> io::Result<()> {
    if started.directory.join(crate::CLIP_FILE).try_exists()? {
        return Err(io::Error::other("A published recording cannot be empty"));
    }
    let part = started.part_path();
    if ordinary_file(&part)? {
        let mut file = File::open(part)?;
        if file.metadata()?.len() != 0 && !mdcap_mux::reader_frag::is_init_only(&mut file)? {
            return Err(io::Error::other(
                "The recording part is not a verified empty file",
            ));
        }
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
    let path = read_intent(&intent)?;
    let marked_directory = marker_directory(root, &mut lease, id)?;
    let directory = reserved_path(&path, id)
        .map(|path| root.join(path))
        .filter(|directory| marked_directory.as_ref() == Some(directory))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "recording discard intent does not match its lease marker",
            )
        })?;
    let ids = read_ids(root, deadline)?;
    if ids.created.get(&id) != Some(&CaptureKind::Recording) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "discard intent does not name a journaled recording",
        ));
    }
    complete(root, id, &marker, &directory, &ids, checkpoint)?;
    Ok(DiscardReplay::Completed)
}

fn finish_intent_without_marker(root: &Path, id: CaptureId, ids: &JournalIds) -> io::Result<()> {
    if ids.created.get(&id) != Some(&CaptureKind::Recording) || !ids.deleted.contains(&id) {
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

fn read_intent(path: &Path) -> io::Result<String> {
    let mut text = String::new();
    File::open(path)?.take(4097).read_to_string(&mut text)?;
    if text.len() > 4096 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Recording discard path is too long",
        ));
    }
    Ok(text)
}

/// The caller holds the journal lock and lease. Keep the intent until cleanup is durable.
fn complete(
    root: &Path,
    id: CaptureId,
    marker: &Path,
    directory: &Path,
    ids: &JournalIds,
    checkpoint: impl Fn(Step) -> io::Result<()>,
) -> io::Result<()> {
    let (mut journal, tail) = journal_tail(root)?;
    if !ids.deleted.contains(&id) {
        append(&mut journal, &tail, [Record::Deleted { id, extra: vec![] }])?;
    } else {
        journal.sync_all()?;
    }
    checkpoint(Step::Deleted)?;
    if safe_capture_directory(root, directory)? {
        crate::completion::preserve_export_cleanup(root, directory, id)?;
        for name in [
            PART_FILE,
            crate::CLIP_FILE,
            "meta.txt",
            crate::completion::PENDING,
            crate::completion::THUMBNAIL,
            crate::completion::THUMBNAIL_TEMP,
            crate::completion::THUMBNAIL_FAILURES,
            crate::completion::THUMBNAIL_TIMEOUTS,
            crate::completion::THUMBNAIL_LOCK,
            crate::completion::LEGACY_THUMBNAIL_MARKER,
            crate::verified_rewrite::RECEIPT,
        ] {
            let file = directory.join(name);
            if ordinary_file(&file)? {
                remove(&file)?;
            }
        }
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            if !entry.file_name().to_str().is_some_and(is_cuts_artifact) {
                continue;
            }
            let path = entry.path();
            match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_file() && !is_reparse_point(&meta) => remove(&path)?,
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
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
    remove(&discard_export_revocation(root, id))?;
    remove(marker)?;
    sync_dir(&tmp)?;
    checkpoint(Step::MarkerRemoved)?;
    retire_intent(root, id)?;
    checkpoint(Step::IntentRemoved)
}

fn is_cuts_artifact(name: &str) -> bool {
    if matches!(name, "cuts.txt" | "cuts.txt.lock" | "cuts.txt.corrupt") {
        return true;
    }
    name.strip_prefix("cuts.txt.")
        .and_then(|tail| tail.strip_suffix(".tmp"))
        .and_then(|sequence| sequence.split_once('.'))
        .is_some_and(|(pid, serial)| {
            pid.parse::<u32>()
                .is_ok_and(|n| n != 0 && n.to_string() == pid)
                && serial.parse::<u64>().is_ok_and(|n| n.to_string() == serial)
        })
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
    const CUTS_ARTIFACTS: &[&str] = &[
        "cuts.txt",
        "cuts.txt.lock",
        "cuts.txt.corrupt",
        "cuts.txt.123.0.tmp",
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
        let empty = point == "empty-intent";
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
            File::create(started.part_path()).unwrap();
        } else {
            fs::write(started.part_path(), b"unpublished media").unwrap();
            fs::write(started.directory.join(crate::CLIP_FILE), b"published media").unwrap();
            fs::write(
                started.directory.join(crate::verified_rewrite::RECEIPT),
                b"receipt",
            )
            .unwrap();
        }
        discard_with(&root, &started, empty, |step| {
            let stop_at = match point.as_str() {
                "deleted" => Step::Deleted,
                "marker-removed" => Step::MarkerRemoved,
                _ => Step::Intent,
            };
            if step == stop_at {
                fs::write(root.join("ready"), id.to_text())?;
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
        for point in ["intent", "deleted", "marker-removed", "empty-intent"] {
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
            let deadline = Instant::now() + Duration::from_secs(10);
            let id = loop {
                if let Ok(text) = fs::read_to_string(root.join("ready"))
                    && let Some(id) = CaptureId::parse(&text)
                {
                    break id;
                }
                assert!(
                    child.0.try_wait().unwrap().is_none() && Instant::now() < deadline,
                    "child did not reach {point}"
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
            let capture = root.join(fs::read_to_string(&intent).unwrap());
            let marker = root.join("tmp").join(format!("{id}.{MARKER_EXTENSION}"));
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
            assert_deleted(usize::from(matches!(point, "deleted" | "marker-removed")));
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
                assert!(!capture.join(name).exists(), "{point}: {name}");
            }
            for name in CUTS_ARTIFACTS {
                assert!(!capture.join(name).exists(), "{point}: {name}");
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
