//! What the user does to captures in the library's page: star them and delete them.
//!
//! Both are journal records written under the shared journal lock, like every other. The
//! cleaner appends its own `deleted` record only while the journal is still exactly the one it
//! verified, so a star set during a pass ends that pass before it can delete anything more.
//!
//! **A delete** is for good. Its order is that of every discard: a marker in `tmp` that names
//! the folder, then the journal's `deleted` record, then the files, then the marker. Nothing
//! of a capture is touched before the record is on disk. A process killed before it leaves the
//! capture whole, and the next recovery drops the marker; killed after it, the next recovery
//! removes the rest. A journal never brings a deleted id back, so an undo can only be offered
//! before this is called ([`mdcap_model::search::Index::hide`]).
//!
//! Only files with a name mdcap's writers use are removed. A folder that holds anything else
//! stays with it, and so does the marker: every recovery looks whether the rest has gone. The
//! copy in the user's own folder is never touched.

use super::*;
use crate::history::walk_capture_dirs;

/// What became of a star.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Starred {
    /// The captures a record was written for.
    pub written: Vec<CaptureId>,
    /// The captures the journal does not have any more.
    pub gone: Vec<CaptureId>,
}

/// Stars captures, or takes their star.
///
/// A capture that is already so gets no record, except one whose star is only assumed because
/// its record was damaged: an intact record settles that doubt, either way.
pub fn set_starred(root: &Path, ids: &[CaptureId], starred: bool) -> io::Result<Starred> {
    let mut done = Starred::default();
    if read_captures(root)?.captures.is_empty() {
        done.gone = distinct(ids);
        return Ok(done);
    }
    let _lock = lock(root)?;
    let (mut file, bytes) = journal(root)?;
    let state = known(&bytes)?;
    for id in distinct(ids) {
        match state.get(id) {
            None => done.gone.push(id),
            Some(capture) if capture.starred != starred || state.star_assumed.contains(&id) => {
                done.written.push(id);
            }
            Some(_) => {}
        }
    }
    if !done.written.is_empty() {
        append(
            &mut file,
            &bytes,
            done.written.iter().map(|&id| Record::Starred {
                id,
                starred,
                extra: vec![],
            }),
        )?;
    }
    Ok(done)
}

/// Why a capture was not deleted. It is whole, and nothing was written about it.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum Kept {
    /// The journal does not have it: it was deleted before.
    Gone,
    /// Something is working on it: it is being taken, recorded or recovered, or it is open in
    /// an editor. The page lets go of a capture it has open itself before it deletes it.
    InUse,
    /// A recording that was never finished. Recovery offers it at the next start.
    Unfinished,
    /// The copy for the user's own folder is not made yet, and this is the only one.
    CopyOwed,
    /// Two folders carry its id, so none is known to be the capture's.
    TwoFolders,
    /// A kind of capture this version does not know.
    UnknownKind,
}

/// What a delete did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Deletion {
    /// The captures that are deleted: the journal says so, and no undo exists.
    pub deleted: Vec<CaptureId>,
    /// Those of them with files still on disk, because another program has one open or put
    /// one there. Recovery tries again.
    pub leftover: Vec<CaptureId>,
    /// The captures that were not deleted.
    pub kept: Vec<(CaptureId, Kept)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Marked,
    Journaled,
}

/// Deletes captures the user chose to delete, for good, whatever their age or star.
///
/// Each is judged for itself, so one that cannot be deleted does not hold up the others. An
/// error says that the journal could not be read or written: the captures are then as the
/// journal has them, which the caller finds by reading it again. Call from a file worker.
pub fn delete_captures(root: &Path, ids: &[CaptureId]) -> io::Result<Deletion> {
    delete_with(root, ids, |_| Ok(()))
}

fn delete_with(
    root: &Path,
    ids: &[CaptureId],
    checkpoint: impl Fn(Step) -> io::Result<()>,
) -> io::Result<Deletion> {
    let mut done = Deletion::default();
    let ids = distinct(ids);
    let state = read_captures(root)?;
    if ids.iter().all(|id| state.get(*id).is_none()) {
        done.kept = ids.into_iter().map(|id| (id, Kept::Gone)).collect();
        return Ok(done);
    }
    // The folders are found before the lock is taken: a capture's folder never moves.
    let mut folders: BTreeMap<CaptureId, Vec<PathBuf>> = BTreeMap::new();
    walk_capture_dirs(root, 0, &|| Ok(()), &mut |id, path| {
        if ids.contains(&id) {
            folders.entry(id).or_default().push(path);
        }
        Ok(())
    })?;
    let folder = |id| folders.get(&id).map_or(&[][..], Vec::as_slice);

    // The markers are written before the lock as well, because each is flushed and a capture
    // that is being taken waits for this lock.
    let working = working_on(root)?;
    let mut chosen = Vec::new();
    for id in ids {
        match refusal(&state, &working, id, folder(id)) {
            Some(why) => done.kept.push((id, why)),
            None => chosen.push(id),
        }
    }
    for &id in &chosen {
        mark(root, id, folder(id))?;
    }
    checkpoint(Step::Marked)?;

    let kinds: BTreeMap<CaptureId, CaptureKind> = {
        let _lock = lock(root)?;
        let (mut file, bytes) = journal(root)?;
        let state = known(&bytes)?;
        let working = working_on(root)?;
        chosen.retain(|&id| match refusal(&state, &working, id, folder(id)) {
            Some(why) => {
                // Deleted by another process meanwhile, whose recovery may need the marker.
                if why != Kept::Gone {
                    let _ = remove(&marker(root, id));
                }
                done.kept.push((id, why));
                false
            }
            None => true,
        });
        for &id in &chosen {
            // A recovery that ran in between took a marker with no record for a dead one.
            if !marker(root, id).exists() {
                mark(root, id, folder(id))?;
            }
        }
        if !chosen.is_empty() {
            append(
                &mut file,
                &bytes,
                chosen
                    .iter()
                    .map(|&id| Record::Deleted { id, extra: vec![] }),
            )?;
        }
        chosen
            .iter()
            .filter_map(|&id| Some((id, state.get(id)?.kind.clone())))
            .collect()
    };
    checkpoint(Step::Journaled)?;

    for (&id, kind) in &kinds {
        for path in folder(id) {
            if let Err(error) =
                remove_files(root, path, id, kind).and_then(|()| remove(&marker(root, id)))
            {
                log_cleanup_error(path, &error);
                done.leftover.push(id);
            }
        }
    }
    done.deleted = chosen;
    Ok(done)
}

/// Removes what mdcap's writers put into the folder of a deleted capture, then the folder.
/// The caller has seen the capture's `deleted` record in the journal.
pub(super) fn remove_files(
    root: &Path,
    directory: &Path,
    id: CaptureId,
    kind: &CaptureKind,
) -> io::Result<()> {
    if *kind != CaptureKind::Recording {
        return remove_discarded(root, directory);
    }
    if !safe_capture_directory(root, directory)? {
        return Ok(());
    }
    // What a copy left half made in the user's folder is still cleaned up later.
    completion::preserve_export_cleanup(root, directory, id)?;
    for name in owned::RECORDING {
        remove(&directory.join(name))?;
    }
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_name().to_str().is_some_and(owned::is_cuts_temp) {
            remove(&entry.path())?;
        }
    }
    remove_temps(directory, Duration::ZERO)?;
    match fs::remove_dir(directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        result => result?,
    }
    remove(&recovery::offer_path(root, id))
}

/// The marker a discard leaves until its files are gone.
fn marker(root: &Path, id: CaptureId) -> PathBuf {
    root.join("tmp").join(format!("{id}.discard"))
}

/// Writes the marker for a capture's one folder. A capture without a folder needs none.
fn mark(root: &Path, id: CaptureId, folders: &[PathBuf]) -> io::Result<()> {
    let Some(directory) = folders.first() else {
        return Ok(());
    };
    let relative = directory
        .strip_prefix(root)
        .ok()
        .and_then(Path::to_str)
        .filter(|path| reserved_path(path, id).is_some())
        .ok_or_else(|| io::Error::other("Invalid discard path"))?;
    let tmp = root.join("tmp");
    fs::create_dir_all(&tmp)?;
    replace_small(&marker(root, id), relative.as_bytes())?;
    sync_dir(&tmp)
}

/// The captures that a file in `tmp` says something is working on.
fn working_on(root: &Path) -> io::Result<BTreeSet<CaptureId>> {
    let entries = match fs::read_dir(root.join("tmp")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(error),
    };
    let mut ids = BTreeSet::new();
    for entry in entries {
        let name = entry?.file_name();
        let Some((id, work)) = name.to_str().and_then(|name| name.split_once('.')) else {
            continue;
        };
        // A capture's reservation, a recording's lease and the two ways its discard is
        // asked for, and an editor that has the capture open (`in_use`).
        if matches!(
            work,
            "pending" | "recording" | "recording-discard" | "recording-no-export"
        ) || work.starts_with("open-")
        {
            ids.extend(CaptureId::parse(id));
        }
    }
    Ok(ids)
}

fn refusal(
    state: &journal::Replayed,
    working: &BTreeSet<CaptureId>,
    id: CaptureId,
    folders: &[PathBuf],
) -> Option<Kept> {
    let Some(capture) = state.get(id) else {
        return Some(Kept::Gone);
    };
    if working.contains(&id) {
        return Some(Kept::InUse);
    }
    if folders.len() > 1 {
        return Some(Kept::TwoFolders);
    }
    match capture.kind {
        CaptureKind::Screenshot => None,
        CaptureKind::Recording if capture.finished.is_none() => Some(Kept::Unfinished),
        CaptureKind::Recording => {
            let owed = capture.copied_to.is_none()
                && (completion::export_owed(capture)
                    || folders
                        .iter()
                        .any(|folder| folder.join(completion::PENDING).exists()));
            owed.then_some(Kept::CopyOwed)
        }
        CaptureKind::Other(_) => Some(Kept::UnknownKind),
    }
}

/// The journal's state, unless a newer mdcap wrote it.
fn known(bytes: &[u8]) -> io::Result<journal::Replayed> {
    let state = journal::replay(&String::from_utf8_lossy(bytes));
    if state.newer_than_known {
        return Err(io::Error::other(
            "The capture journal belongs to a newer mdcap",
        ));
    }
    Ok(state)
}

/// The ids in their order, each once.
fn distinct(ids: &[CaptureId]) -> Vec<CaptureId> {
    let mut seen = BTreeSet::new();
    ids.iter().copied().filter(|id| seen.insert(*id)).collect()
}

#[cfg(test)]
#[path = "acts_tests.rs"]
mod tests;
