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
    },
}

/// How long a repair waits for the journal lock.
const REPAIR_LOCK_WAIT: Duration = Duration::from_secs(5);

/// Remove the unreadable lines from the journal, keeping a copy of the journal as it was.
///
/// The steps, all under the journal lock every writer takes, so no record can be appended to
/// the file being replaced:
///
/// 1. Read the journal. With no damaged line, stop.
/// 2. Build the repaired text ([`journal::without_damage`]: the same lines minus the
///    unreadable ones) and check that it replays to exactly the same captures, the same
///    highest id and the same unknown lines, with no damage. Otherwise stop with an error.
/// 3. Write the original bytes to a new file `journal-damaged-<time>.txt` beside the journal
///    (exclusive temporary file, write-through, published without replacing anything), then
///    read it back and compare it with the original.
/// 4. Publish the repaired text over `journal.txt` by an atomic rename of a write-through
///    temporary file. The journal is never truncated or written in place.
///
/// A crash before step 4 leaves the journal untouched; a crash after it leaves the repaired
/// journal; the backup exists in full before the journal changes in either case.
pub fn repair_journal(root: &Path) -> io::Result<Repair> {
    let _lock = lock_until(root, Instant::now() + REPAIR_LOCK_WAIT)?;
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
    let repaired = journal::without_damage(text);
    let after = journal::replay(&repaired);
    if after.damaged != 0
        || after.captures != before.captures
        || after.highest_id != before.highest_id
        || after.unknown_lines != before.unknown_lines
        || after.version.is_none()
    {
        return Err(io::Error::other(
            "The repaired journal would not describe the same captures; nothing was changed",
        ));
    }
    let backup = (0..100)
        .find_map(|attempt| {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis());
            let backup = root.join(format!("journal-damaged-{}.txt", stamp + attempt));
            match write_new(&backup, &bytes) {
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
    sync_dir(root)?;
    write_through(root, &path, repaired.as_bytes(), true, false)?;
    sync_dir(root)?;
    Ok(Repair::Repaired {
        backup,
        dropped: before.damaged,
    })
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
        let Repair::Repaired { backup, dropped } = repair_journal(&root).unwrap() else {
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
        assert_eq!(repair_journal(&root).unwrap(), Repair::Clean);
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
        assert!(repair_journal(&root).is_err());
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
            repair_journal(&root).unwrap(),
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
        let original = root.join("original.png");
        fs::write(&original, vec![7; 4096]).unwrap();
        fs::hard_link(&original, &stale).unwrap();
        assert!(!remove_stale_status(&root, "main-window-4.txt").unwrap());
        assert!(stale.exists() && original.exists());
        assert!(remove_stale_status(&root, "..\\journal.txt").is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
