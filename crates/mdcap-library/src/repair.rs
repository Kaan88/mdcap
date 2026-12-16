//! Library upkeep a main window asks for: the journal's stamp, the journal repair, a Save As
//! that leaves nothing behind, and the removal of a dead window's status file.

use super::*;

/// What tells one state of `journal.txt` from another without reading it: its length, its
/// last write time and the file's identity (a repair replaces the file).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JournalStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    identity: Option<(u64, u128)>,
}

/// The journal's stamp now; `None` when there is no journal yet.
///
/// Every journal change is an append or a replacement, so an equal stamp means the journal a
/// snapshot was read from is still the journal. A window uses it to skip replaying the
/// journal and walking the capture tree when nothing was captured since its last look.
pub fn journal_stamp(root: &Path) -> io::Result<Option<JournalStamp>> {
    let file = match File::open(root.join("journal.txt")) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    Ok(Some(JournalStamp {
        len: metadata.len(),
        modified: metadata.modified().ok(),
        identity: disk::named_identity(&file).ok(),
    }))
}

/// What [`repair_journal`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Repair {
    /// The journal had no unreadable line; nothing was written.
    Clean,
    /// The unreadable lines were left out of the journal.
    Repaired {
        /// The untouched copy of the journal as it was, next to it.
        backup: PathBuf,
        /// How many lines were left out.
        dropped: usize,
        /// Captures whose deletion record was among the unreadable lines. Their deletion was
        /// written again: they stay deleted instead of coming back.
        kept_deleted: Vec<CaptureId>,
        /// Captures whose star record was among the unreadable lines. Whether they were
        /// starred cannot be known, so they are kept starred: a star protects a capture
        /// from cleaning, and a repair never decides that a capture has none.
        kept_starred: Vec<CaptureId>,
    },
    /// Nothing was written. The repair would delete these captures, which the library still
    /// lists: their deletion record is among the unreadable lines, and a repair writes it
    /// again instead of bringing them back. It runs only when called with exactly their
    /// ids, which is the caller's word that the user agreed.
    Confirm {
        /// The captures that would stay deleted, oldest first.
        deleted: Vec<journal::Capture>,
    },
}

/// How long a repair waits for the journal lock.
const REPAIR_LOCK_WAIT: Duration = Duration::from_secs(5);

/// Remove the unreadable lines from the journal, keeping a copy of the journal as it was.
///
/// The steps, all under the journal lock every writer takes, so no record can be appended to
/// the file being replaced:
///
/// 1. Remove what a repair that was killed left in the library's `tmp` directory
///    ([`sweep_dead_temps`]).
/// 2. Read the journal. With no damaged line, stop.
/// 3. Build the repaired text ([`journal::repair`]: the same lines minus the unreadable ones,
///    with an unreadable deletion written again) and check that it replays to exactly the
///    same captures minus those kept deleted, the same highest id and the same unknown
///    lines, with no damage. Otherwise stop with an error. If captures would be kept deleted
///    and `confirmed` does not name exactly them, stop with [`Repair::Confirm`]: until the
///    user agrees, those captures stay listed and their files stay where they are, because
///    the library's cleaning removes only what the journal says is gone.
/// 4. Make sure a backup `journal-damaged-<time>.txt` with exactly the journal's bytes
///    exists beside it. A backup an earlier attempt left for this same journal is used
///    again, so a replace that keeps failing does not pile up copies. A new one is written
///    through an exclusive temporary file and published without replacing anything, then
///    read back and compared.
/// 5. Publish the repaired text over `journal.txt` by an atomic rename of a write-through
///    temporary file. The journal is never truncated or written in place.
///
/// Both temporary files are made in the library's own `tmp` directory, not beside the
/// journal. A crash before step 5 leaves the journal untouched; a crash after it leaves the
/// repaired journal; the backup exists in full before the journal changes in either case.
pub fn repair_journal(root: &Path, confirmed: &[CaptureId]) -> io::Result<Repair> {
    repair_journal_with(root, confirmed, |tmp, path, text| {
        write_through(tmp, path, text, true, false)
    })
}

fn repair_journal_with(
    root: &Path,
    confirmed: &[CaptureId],
    replace: impl FnOnce(&Path, &Path, &[u8]) -> io::Result<()>,
) -> io::Result<Repair> {
    let _lock = lock_until(root, Instant::now() + REPAIR_LOCK_WAIT)?;
    let tmp = root.join("tmp");
    sweep_dead_temps(&tmp)?;
    let path = root.join("journal.txt");
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Repair::Clean),
        Err(error) => return Err(error),
    };
    let text = std::str::from_utf8(&bytes).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "The journal holds bytes that are not text; it was left as it is",
        )
    })?;
    let before = journal::replay(text);
    if before.newer_than_known {
        return Err(io::Error::other(
            "The capture journal belongs to a newer mdcap",
        ));
    }
    if before.damaged == 0 {
        return Ok(Repair::Clean);
    }
    // A damaged line that names no capture may have committed an annotation revision. The
    // captures whose staged file only that doubt keeps from reading as "never committed"
    // are marked, so the doubt outlives the lines this repair drops.
    let mut doubtful = Vec::new();
    if before.stray_damage != 0 {
        history::walk_capture_dirs(root, 0, &|| Ok(()), &mut |id, directory| {
            if let Some(capture) = before.get(id)
                && capture.kind == CaptureKind::Screenshot
                && annotations::doubtful_without_damage(
                    capture,
                    before.annotation_uncertain.contains(&id),
                    &directory,
                )
            {
                doubtful.push(id);
            }
            Ok(())
        })?;
    }
    let repaired = journal::repair_marking(text, &doubtful);
    let after = journal::replay(&repaired.text);
    let expected: Vec<_> = before
        .captures
        .iter()
        .filter(|capture| !repaired.deleted.contains(&capture.id))
        .collect();
    if after.damaged != 0
        || after.captures.iter().collect::<Vec<_>>() != expected
        || after.highest_id != before.highest_id
        || after.unknown_lines != before.unknown_lines
        || after.annotation_uncertain
            != before
                .annotation_uncertain
                .iter()
                .chain(&doubtful)
                .copied()
                .filter(|id| !repaired.deleted.contains(id))
                .collect()
        || after.version.is_none()
    {
        return Err(io::Error::other(
            "The repaired journal would not describe the same captures; nothing was changed",
        ));
    }
    let agreed = repaired.deleted.len() == confirmed.len()
        && repaired.deleted.iter().all(|id| confirmed.contains(id));
    if !agreed {
        let mut deleted: Vec<_> = before
            .captures
            .iter()
            .filter(|capture| repaired.deleted.contains(&capture.id))
            .cloned()
            .collect();
        deleted.sort_by_key(|capture| capture.id);
        return Ok(Repair::Confirm { deleted });
    }
    // Nothing was written so far. From here the temporaries need their directory.
    fs::create_dir_all(&tmp)?;
    let backup = match existing_backup(root, &bytes)? {
        Some(backup) => backup,
        None => {
            let backup = (0..100)
                .find_map(|attempt| {
                    let stamp = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_millis());
                    let backup = root.join(format!("journal-damaged-{}.txt", stamp + attempt));
                    match write_through(&tmp, &backup, &bytes, false, false) {
                        Ok(()) => Some(Ok(backup)),
                        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => None,
                        Err(error) => Some(Err(error)),
                    }
                })
                .unwrap_or_else(|| Err(io::Error::other("No free name for the journal backup")))?;
            if fs::read(&backup)? != bytes {
                return Err(io::Error::other(
                    "The journal backup could not be verified; nothing was changed",
                ));
            }
            backup
        }
    };
    sync_dir(root)?;
    replace(&tmp, &path, repaired.text.as_bytes())?;
    sync_dir(root)?;
    Ok(Repair::Repaired {
        backup,
        dropped: before.damaged,
        kept_deleted: repaired.deleted,
        kept_starred: repaired.starred,
    })
}

/// A backup an earlier repair attempt left beside the journal with exactly these bytes.
fn existing_backup(root: &Path, bytes: &[u8]) -> io::Result<Option<PathBuf>> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let named = entry.file_name().to_str().is_some_and(|name| {
            name.strip_prefix("journal-damaged-")
                .and_then(|rest| rest.strip_suffix(".txt"))
                .is_some_and(|stamp| !stamp.is_empty() && stamp.bytes().all(|b| b.is_ascii_digit()))
        });
        if !named {
            continue;
        }
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.is_file()
            && !is_reparse_point(&metadata)
            && metadata.len() == bytes.len() as u64
            && fs::read(entry.path())? == bytes
        {
            return Ok(Some(entry.path()));
        }
    }
    Ok(None)
}

/// How old a temporary file must be before it can be taken for a dead writer's.
const DEAD_TEMP_AGE: Duration = Duration::from_secs(60);

/// Remove the library's temporary files in `directory` whose writer is gone.
///
/// Only an ordinary file with the library's own temporary name (`.mdcap-<pid>-<n>.tmp`) is
/// looked at, and only once it is a minute old. Every writer holds its temporary file locked until it has published or removed
/// it, so a file that can be locked here has no writer. That file is then deleted by its
/// identity, through the handle that was verified: whatever else may come to stand under the
/// name is not touched. Returns how many files were removed.
pub fn sweep_dead_temps(directory: &Path) -> io::Result<usize> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        // A writer creates its file a moment before it locks it: a young file is left alone.
        let aged = entry
            .metadata()
            .and_then(|metadata| old(&metadata, DEAD_TEMP_AGE))
            .unwrap_or(false);
        if !entry.file_name().to_str().is_some_and(is_temp)
            || !entry.file_type().is_ok_and(|kind| kind.is_file())
            || !aged
        {
            continue;
        }
        let path = entry.path();
        let Ok(file) = OpenOptions::new().read(true).write(true).open(&path) else {
            continue;
        };
        if file.try_lock().is_err() {
            continue;
        }
        #[cfg(windows)]
        if let Ok(identity) = disk::named_identity(&file)
            && disk::remove_identified(&path, identity).unwrap_or(false)
        {
            removed += 1;
        }
    }
    Ok(removed)
}

/// The marker of a Save As whose temporary file is outside the library.
const SAVE_AS_RECEIPT: &str = "save-as";

/// Publish a PNG to `path` atomically for the main window's Save As.
///
/// The temporary file is created in the library's own `tmp` directory when `path` is on the
/// same volume, where the library's start-up cleaning removes it if the process is killed.
/// On another volume it has to be created beside the destination; a receipt in the library's
/// `tmp` then records that file's identity for as long as the save runs, so a later
/// [`sweep_save_as`] can remove exactly that file and nothing else.
///
/// `replace` is the user's answer to the dialog's overwrite question. Without it an existing
/// destination is an error and is left alone.
#[cfg(windows)]
pub fn save_png_as_from(root: &Path, path: &Path, image: &Image, replace: bool) -> io::Result<()> {
    let bytes = png(image)?;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "File needs a parent"))?;
    let tmp = root.join("tmp");
    fs::create_dir_all(&tmp)?;
    if same_volume(&tmp, parent) {
        return write_through(&tmp, path, &bytes, replace, false);
    }
    let (temp, mut file) = create_sibling_temp(parent, true, &NEXT_TEMP)?;
    // The receipt is held locked while the save runs: a sweep that can lock it knows the
    // process that wrote it is gone.
    let receipt = (|| {
        let identity = disk::named_identity(&file)?;
        let (receipt_path, mut receipt) = create_sibling_temp(&tmp, false, &NEXT_TEMP)?;
        receipt.lock()?;
        let named = tmp.join(format!(
            "{}-{}.{SAVE_AS_RECEIPT}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        let text = format!("{}\n{}\n{}\n", identity.0, identity.1, temp.display());
        let written = receipt
            .write_all(text.as_bytes())
            .and_then(|()| receipt.sync_all())
            .and_then(|()| publish(&receipt_path, &named, false));
        if written.is_err() {
            let _ = fs::remove_file(&receipt_path);
        }
        written.map(|()| (named, receipt))
    })();
    let result = receipt.and_then(|(named, receipt)| {
        let result = file
            .lock()
            .and_then(|()| file.write_all(&bytes))
            .and_then(|()| file.sync_all())
            .and_then(|()| publish(&temp, path, replace))
            .and_then(|()| reveal(path));
        drop(receipt);
        let _ = fs::remove_file(named);
        result
    });
    drop(file);
    let _ = fs::remove_file(&temp);
    result
}

/// Remove the temporary files of Save As runs whose process died, and their receipts.
///
/// A temporary file is removed only when its receipt can be locked (so its writer is gone)
/// and the file at the recorded path still has the recorded identity. Anything else at that
/// path is somebody else's file and is left alone. Returns how many files were removed.
#[cfg(windows)]
pub fn sweep_save_as(root: &Path) -> io::Result<usize> {
    let tmp = root.join("tmp");
    let entries = match fs::read_dir(&tmp) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != SAVE_AS_RECEIPT) {
            continue;
        }
        let Ok(mut receipt) = OpenOptions::new().read(true).write(true).open(&path) else {
            continue;
        };
        if receipt.try_lock().is_err() {
            continue;
        }
        let mut text = String::new();
        if receipt.read_to_string(&mut text).is_ok() {
            let mut lines = text.lines();
            let identity = lines
                .next()
                .and_then(|volume| volume.parse().ok())
                .zip(lines.next().and_then(|id| id.parse().ok()));
            if let (Some(identity), Some(temp)) = (identity, lines.next()) {
                let temp = Path::new(temp);
                // Only a name of the library's own temporary pattern is ever touched.
                let ours = temp
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(is_temp);
                if ours && disk::remove_identified(temp, identity).unwrap_or(false) {
                    removed += 1;
                }
            }
        }
        drop(receipt);
        let _ = fs::remove_file(&path);
    }
    Ok(removed)
}

/// Remove a status file left under `<root>/log` by a process that is gone.
///
/// The caller decides that the owner is gone. The file is removed through a handle whose
/// identity was read first, so a name swapped in the meantime is never deleted, and only a
/// plain `.txt` name in the library's ordinary `log` directory is considered.
#[cfg(windows)]
pub fn remove_stale_status(root: &Path, name: &str) -> io::Result<bool> {
    let status = StatusFile::new(root, name)?;
    let path = status.path();
    for directory in [root, &root.join("log")] {
        let metadata = fs::symlink_metadata(directory)?;
        if !metadata.is_dir() || is_reparse_point(&metadata) {
            return Ok(false);
        }
    }
    let identity = match File::open(&path) {
        Ok(file) => {
            let metadata = file.metadata()?;
            // A status file is a few bytes. Anything larger is not one.
            if !metadata.is_file() || metadata.len() > 256 {
                return Ok(false);
            }
            disk::named_identity(&file)?
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    disk::remove_identified(&path, identity)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "mdcap-repair-{tag}-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn created(n: u64) -> Record {
        Record::Created {
            id: CaptureId::new(n, 0),
            time_ms: n,
            kind: CaptureKind::Screenshot,
            width: 1,
            height: 1,
            app: String::new(),
            title: String::new(),
            taken: "gdi-sdr".into(),
            extra: vec![],
        }
    }

    fn names(root: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn repair_backs_up_the_journal_whole_before_dropping_only_the_damage() {
        let root = temp_root("repair");
        let deleted = journal::encode(&Record::Deleted {
            id: CaptureId::new(2, 0),
            extra: vec![],
        });
        let original = format!(
            "{}{}torn\n{}{}",
            journal::header(),
            journal::encode(&created(1)),
            journal::encode(&created(2)),
            deleted,
        );
        fs::write(root.join("journal.txt"), &original).unwrap();
        let before = journal::replay(&original);
        let Repair::Repaired {
            backup, dropped, ..
        } = repair_journal(&root, &[]).unwrap()
        else {
            panic!("a damaged journal was reported clean");
        };
        assert_eq!(dropped, 1);
        assert_eq!(fs::read_to_string(&backup).unwrap(), original);
        let repaired = fs::read_to_string(root.join("journal.txt")).unwrap();
        let after = journal::replay(&repaired);
        assert_eq!(after.damaged, 0);
        assert_eq!(after.captures, before.captures);
        // The deleted id is still on record, so it is never handed out again.
        assert_eq!(after.highest_id, Some(CaptureId::new(2, 0)));
        assert!(repaired.contains(deleted.as_str()));
        // No temporary file is left, and a second repair has nothing to do.
        assert!(names(&root).iter().all(|name| !name.ends_with(".tmp")));
        assert_eq!(repair_journal(&root, &[]).unwrap(), Repair::Clean);
        assert_eq!(
            fs::read_to_string(root.join("journal.txt")).unwrap(),
            repaired
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn repair_changes_nothing_when_it_cannot_take_the_lock_or_read_the_journal_as_text() {
        let root = temp_root("refuse");
        let mut bytes = format!("{}torn\n", journal::header()).into_bytes();
        bytes.extend_from_slice(b"\xff\xfe\n");
        fs::write(root.join("journal.txt"), &bytes).unwrap();
        assert!(repair_journal(&root, &[]).is_err());
        assert_eq!(fs::read(root.join("journal.txt")).unwrap(), bytes);
        assert_eq!(names(&root), ["journal.lock", "journal.txt"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_stamp_changes_with_every_append_and_with_a_repair() {
        let root = temp_root("stamp");
        assert_eq!(journal_stamp(&root).unwrap(), None);
        fs::write(root.join("journal.txt"), journal::header()).unwrap();
        let empty = journal_stamp(&root).unwrap();
        assert_eq!(journal_stamp(&root).unwrap(), empty);
        let mut file = OpenOptions::new()
            .append(true)
            .open(root.join("journal.txt"))
            .unwrap();
        file.write_all(b"torn\n").unwrap();
        drop(file);
        let appended = journal_stamp(&root).unwrap();
        assert_ne!(appended, empty);
        assert!(matches!(
            repair_journal(&root, &[]).unwrap(),
            Repair::Repaired { .. }
        ));
        assert_ne!(journal_stamp(&root).unwrap(), appended);
        fs::remove_dir_all(root).unwrap();
    }

    fn pixel() -> Image {
        Image::new(1, 1, vec![1, 2, 3, 255]).unwrap()
    }

    #[test]
    fn save_as_keeps_an_existing_file_unless_told_to_replace_it_and_leaves_no_temp() {
        let root = temp_root("save");
        let out = temp_root("save-out");
        let path = out.join("shot.png");
        save_png_as_from(&root, &path, &pixel(), false).unwrap();
        let first = fs::read(&path).unwrap();
        fs::write(&path, b"the user's file").unwrap();
        let error = save_png_as_from(&root, &path, &pixel(), false).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), b"the user's file");
        save_png_as_from(&root, &path, &pixel(), true).unwrap();
        assert_eq!(fs::read(&path).unwrap(), first);
        // The temporary file lived in the library, and none is left anywhere.
        assert_eq!(names(&out), ["shot.png"]);
        assert!(names(&root.join("tmp")).is_empty());
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(out).unwrap();
    }

    #[test]
    fn the_sweep_removes_a_dead_save_s_temp_by_identity_and_never_another_file() {
        let root = temp_root("sweep");
        let out = temp_root("sweep-out");
        let tmp = root.join("tmp");
        fs::create_dir_all(&tmp).unwrap();
        let receipt = |name: &str, identity: (u64, u128), temp: &Path| {
            let text = format!("{}\n{}\n{}\n", identity.0, identity.1, temp.display());
            fs::write(tmp.join(name), text).unwrap();
        };
        let identity = |path: &Path| disk::named_identity(&File::open(path).unwrap()).unwrap();
        // A killed save: its temp is still there under the identity the receipt recorded.
        let dead = out.join(".mdcap-7-1.tmp");
        fs::write(&dead, b"half a png").unwrap();
        receipt("7-1.save-as", identity(&dead), &dead);
        // A receipt whose path now holds a different file.
        let replaced = out.join(".mdcap-7-2.tmp");
        fs::write(&replaced, b"old").unwrap();
        let old = identity(&replaced);
        let keep = out.join("keep.txt");
        fs::write(&keep, b"someone else's").unwrap();
        fs::remove_file(&replaced).unwrap();
        fs::rename(&keep, &replaced).unwrap();
        receipt("7-2.save-as", old, &replaced);
        // A receipt that names a file outside the temporary pattern, with its true identity.
        let user = out.join("holiday.png");
        fs::write(&user, b"a user's picture").unwrap();
        receipt("7-3.save-as", identity(&user), &user);
        // A save still running holds its receipt locked.
        let live = out.join(".mdcap-7-4.tmp");
        fs::write(&live, b"in progress").unwrap();
        receipt("7-4.save-as", identity(&live), &live);
        let held = File::open(tmp.join("7-4.save-as")).unwrap();
        held.lock().unwrap();

        assert_eq!(sweep_save_as(&root).unwrap(), 1);
        assert!(!dead.exists());
        assert_eq!(fs::read(&replaced).unwrap(), b"someone else's");
        assert_eq!(fs::read(&user).unwrap(), b"a user's picture");
        assert_eq!(fs::read(&live).unwrap(), b"in progress");
        assert_eq!(names(&tmp), ["7-4.save-as"]);
        drop(held);
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(out).unwrap();
    }

    #[test]
    fn a_stale_status_is_removed_only_as_a_small_plain_file_in_the_log_directory() {
        let root = temp_root("status");
        fs::create_dir(root.join("log")).unwrap();
        let stale = root.join("log").join("main-window-4.txt");
        fs::write(&stale, b"selected=-\n").unwrap();
        assert!(remove_stale_status(&root, "main-window-4.txt").unwrap());
        assert!(!stale.exists());
        assert!(!remove_stale_status(&root, "main-window-4.txt").unwrap());
        // A capture file linked under a status name is far larger than a status and stays.
        let original = root.join(crate::owned::ORIGINAL);
        fs::write(&original, vec![7; 4096]).unwrap();
        fs::hard_link(&original, &stale).unwrap();
        assert!(!remove_stale_status(&root, "main-window-4.txt").unwrap());
        assert!(stale.exists() && original.exists());
        assert!(remove_stale_status(&root, "..\\journal.txt").is_err());
        fs::remove_dir_all(root).unwrap();
    }

    fn damaged_library(tag: &str) -> (PathBuf, Vec<u8>) {
        let root = temp_root(tag);
        let text = format!(
            "{}{}garbage\n{}",
            journal::header(),
            journal::encode(&created(1)),
            journal::encode(&created(2)),
        );
        fs::write(root.join("journal.txt"), &text).unwrap();
        (root, text.into_bytes())
    }

    fn backups(root: &Path) -> Vec<String> {
        names(root)
            .into_iter()
            .filter(|name| name.starts_with("journal-damaged-"))
            .collect()
    }

    #[test]
    fn a_replace_that_keeps_failing_leaves_one_backup_and_the_journal_as_it_was() {
        let (root, original) = damaged_library("pileup");
        for _ in 0..3 {
            let error =
                repair_journal_with(&root, &[], |_, _, _| Err(io::Error::other("disk full")))
                    .unwrap_err();
            assert_eq!(error.to_string(), "disk full");
            assert_eq!(fs::read(root.join("journal.txt")).unwrap(), original);
            assert_eq!(backups(&root).len(), 1, "failed attempts piled up backups");
        }
        // The attempt that works uses that same backup.
        let kept = backups(&root);
        let Repair::Repaired {
            backup, dropped, ..
        } = repair_journal(&root, &[]).unwrap()
        else {
            panic!("the journal was damaged");
        };
        assert_eq!(dropped, 1);
        assert_eq!(backups(&root), kept);
        assert_eq!(backup.file_name().unwrap().to_string_lossy(), kept[0]);
        assert_eq!(fs::read(&backup).unwrap(), original);
        // A file that only looks like a backup, with other bytes, is never taken for one.
        let (other, original) = damaged_library("lookalike");
        fs::write(other.join("journal-damaged-1.txt"), b"something else").unwrap();
        let Repair::Repaired { backup, .. } = repair_journal(&other, &[]).unwrap() else {
            panic!("the journal was damaged");
        };
        assert_ne!(backup, other.join("journal-damaged-1.txt"));
        assert_eq!(fs::read(&backup).unwrap(), original);
        assert_eq!(
            fs::read(other.join("journal-damaged-1.txt")).unwrap(),
            b"something else"
        );
    }

    #[test]
    fn a_repair_leaves_no_temporary_file_and_sweeps_a_dead_ones_by_identity() {
        let (root, _) = damaged_library("temps");
        let tmp = root.join("tmp");
        fs::create_dir_all(&tmp).unwrap();
        // What a repair that was killed left behind, a temp whose writer still lives, and
        // files that are not the library's temporaries.
        let aged = |path: &Path| {
            let file = OpenOptions::new().write(true).open(path).unwrap();
            file.set_modified(std::time::SystemTime::now() - Duration::from_secs(600))
                .unwrap();
        };
        let dead = tmp.join(".mdcap-4242-7.tmp");
        fs::write(&dead, b"half a journal").unwrap();
        aged(&dead);
        // One that is still young may be a writer between creating and locking its file.
        let young = tmp.join(".mdcap-4242-6.tmp");
        fs::write(&young, b"just created").unwrap();
        let live_path = tmp.join(".mdcap-4242-8.tmp");
        let live = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&live_path)
            .unwrap();
        live.lock().unwrap();
        aged(&live_path);
        for other in ["notes.tmp", ".mdcap-x-1.tmp"] {
            fs::write(tmp.join(other), b"not ours").unwrap();
            aged(&tmp.join(other));
        }
        fs::create_dir(tmp.join(".mdcap-1-1.tmp")).unwrap();
        // A temp-named file beside the journal is outside the sweep's directory.
        fs::write(root.join(".mdcap-4242-9.tmp"), b"beside the journal").unwrap();

        assert!(matches!(
            repair_journal(&root, &[]).unwrap(),
            Repair::Repaired { .. }
        ));
        assert!(!dead.exists(), "the dead repair's temp was not swept");
        assert_eq!(
            names(&tmp),
            [
                ".mdcap-1-1.tmp",
                ".mdcap-4242-6.tmp",
                ".mdcap-4242-8.tmp",
                ".mdcap-x-1.tmp",
                "notes.tmp"
            ]
        );
        // The repair itself staged in `tmp` and left nothing there or beside the journal.
        let beside: Vec<_> = names(&root)
            .into_iter()
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert_eq!(beside, [".mdcap-4242-9.tmp"]);
        drop(live);
        assert_eq!(sweep_dead_temps(&tmp).unwrap(), 1);
        assert!(!live_path.exists());
    }

    #[test]
    fn a_damaged_deletion_stays_deleted_and_the_repair_says_so() {
        let root = temp_root("deleted");
        let deleted = journal::encode(&Record::Deleted {
            id: CaptureId::new(1, 0),
            extra: vec![],
        });
        // The deletion of capture 1, torn inside its checksum.
        let torn = &deleted[..deleted.len() - 5];
        let text = format!(
            "{}{}{}{torn}\n",
            journal::header(),
            journal::encode(&created(1)),
            journal::encode(&created(2)),
        );
        fs::write(root.join("journal.txt"), &text).unwrap();
        // Unasked, nothing is written: the repair names what it would keep deleted.
        let before = fs::read(root.join("journal.txt")).unwrap();
        let Repair::Confirm { deleted } = repair_journal(&root, &[]).unwrap() else {
            panic!("a capture would be deleted without the user's word");
        };
        assert_eq!(deleted.len(), 1);
        assert_eq!(deleted[0].id, CaptureId::new(1, 0));
        // Agreeing to some other capture is not agreeing to this one.
        assert!(matches!(
            repair_journal(&root, &[CaptureId::new(2, 0)]).unwrap(),
            Repair::Confirm { .. }
        ));
        assert_eq!(fs::read(root.join("journal.txt")).unwrap(), before);
        assert_eq!(names(&root), ["journal.lock", "journal.txt"]);
        let Repair::Repaired {
            dropped,
            kept_deleted,
            ..
        } = repair_journal(&root, &[CaptureId::new(1, 0)]).unwrap()
        else {
            panic!("the journal was damaged");
        };
        assert_eq!(dropped, 1);
        assert_eq!(kept_deleted, [CaptureId::new(1, 0)]);
        let after = journal::replay(&fs::read_to_string(root.join("journal.txt")).unwrap());
        assert_eq!(after.damaged, 0);
        let ids: Vec<_> = after.captures.iter().map(|capture| capture.id).collect();
        assert_eq!(
            ids,
            [CaptureId::new(2, 0)],
            "the repair resurrected a deleted capture"
        );
        assert_eq!(after.highest_id, Some(CaptureId::new(2, 0)));
        assert_eq!(repair_journal(&root, &[]).unwrap(), Repair::Clean);
    }

    #[test]
    fn a_damaged_star_stays_a_star_through_the_repair() {
        let root = temp_root("starred");
        let starred = journal::encode(&Record::Starred {
            id: CaptureId::new(1, 0),
            starred: true,
            extra: vec![],
        });
        // Capture 1 was starred; the record is torn inside its checksum.
        let text = format!(
            "{}{}{}{}\n",
            journal::header(),
            journal::encode(&created(1)),
            journal::encode(&created(2)),
            &starred[..starred.len() - 5],
        );
        fs::write(root.join("journal.txt"), &text).unwrap();
        // Before the repair the library already reads it as starred.
        let before = journal::replay(&text);
        assert!(before.get(CaptureId::new(1, 0)).unwrap().starred);
        let Repair::Repaired {
            dropped,
            kept_starred,
            kept_deleted,
            ..
        } = repair_journal(&root, &[]).unwrap()
        else {
            panic!("the journal was damaged");
        };
        assert_eq!(dropped, 1);
        assert!(kept_deleted.is_empty());
        assert_eq!(kept_starred, [CaptureId::new(1, 0)]);
        // The repaired journal is clean and still says starred: the repair did not turn the
        // doubt into an unstarred capture that cleaning could remove.
        let after = journal::replay(&fs::read_to_string(root.join("journal.txt")).unwrap());
        assert_eq!(after.damaged, 0);
        assert!(after.star_assumed.is_empty());
        assert!(
            after.get(CaptureId::new(1, 0)).unwrap().starred,
            "the repair unstarred a capture whose star record was damaged"
        );
        assert!(!after.get(CaptureId::new(2, 0)).unwrap().starred);
        assert_eq!(repair_journal(&root, &[]).unwrap(), Repair::Clean);
    }
}
