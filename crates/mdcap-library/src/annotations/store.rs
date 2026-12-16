//! Where a screenshot's annotation revisions live on disk, and the one rule that reads them.
//!
//! Three names exist in a capture folder: `objects.initial` (what the overlay drew, staged
//! before the selection record that commits it), `objects.pending` (the editor's staging
//! slot) and `objects.txt` (the promoted editor revision). The journal names a revision by
//! the digest and length of its bytes ([`Revision`]), so a file is *the* revision only when it
//! holds exactly those bytes.
//!
//! [`classify`] is that rule, and the reader, the editor's save, recovery and retention all
//! go through it. It answers three questions from the capture's intact records and the files
//! that are there:
//!
//! * which file holds the current revision, or why that cannot be known (view-only);
//! * whether `objects.pending` is a committed revision awaiting promotion, or one no intact
//!   record commits;
//! * which files no committed record explains. Such a file is never replaced, promoted over
//!   or deleted by mdcap, and its capture is never cleaned.
//!
//! An editor save is: write the new bytes to a private temporary file and flush it, read and
//! classify the annotation files against a snapshot of the journal (no lock); then, under the
//! journal lock and only if the journal and the annotation files are still the ones that were
//! read, move the temporary file into the staging slot, append the `annotated` record and
//! promote. A committed `objects.pending` an earlier save left is promoted first, in a lock of
//! its own. Promotion deletes the old `objects.txt` through a
//! handle whose content was verified to be what the record says it replaces, then renames
//! without replacing. A crash anywhere leaves a state `classify` reads without guessing:
//! before the append the new file is uncommitted and the previous revision stays current;
//! after it the pending file is the current revision until [`settle`] promotes it.

use std::{
    fs::{self, File},
    io::{self, Read},
    path::Path,
    time::{Duration, Instant},
};

use mdcap_model::{
    ids::CaptureId,
    journal::{AnnotationState, Capture},
    revision::Revision,
};

use super::{Document, decode, encode, invalid};
use crate::history::{HistoryEntry, ScreenshotSource};
use crate::{Record, Snapshot, append, journal_tail, lock};

/// The promoted editor revision.
pub(crate) const OBJECTS: &str = "objects.txt";
/// The editor's staging slot.
pub(crate) const PENDING: &str = "objects.pending";
/// The overlay's objects, committed by the selection record.
pub(crate) const INITIAL: &str = "objects.initial";
/// Every annotation file mdcap writes in a screenshot's folder. Writers, the reader and
/// retention share this one list.
pub(crate) const SIDECARS: &[&str] = &[OBJECTS, PENDING, INITIAL];
pub(crate) const MAX_BYTES: u64 = 4 * 1024 * 1024;

/// What one annotation file on disk is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Seen {
    /// A plain file with exactly this content.
    Is(Revision),
    /// Something with the name that cannot be an annotation file: a link, a directory, or
    /// more bytes than a revision may have.
    Unverifiable,
}

/// The annotation files of one folder; `None` where there is none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sidecars {
    pub initial: Option<Seen>,
    pub objects: Option<Seen>,
    pub pending: Option<Seen>,
}

/// What `objects.pending` is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pending {
    Absent,
    /// The latest intact record commits exactly these bytes: the current revision, not yet
    /// promoted.
    Committed,
    /// No intact record commits it. It is left where it is; only the editor's next save
    /// replaces it.
    Uncommitted,
}

/// Where the current revision is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Current {
    /// There are no annotations.
    Empty,
    /// This file, which holds this content.
    File(&'static str, Revision),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Verdict {
    /// The current revision, or why it cannot be established.
    pub current: Result<Current, String>,
    pub pending: Pending,
    /// The files no committed record explains.
    pub strays: Vec<&'static str>,
}

fn is(seen: Option<Seen>, revision: Option<Revision>) -> bool {
    matches!((seen, revision), (Some(Seen::Is(a)), Some(b)) if a == b)
}

/// The one reading rule. `uncertain` is the capture's own damaged-record doubt and
/// `stray_damage` the journal's ([`mdcap_model::journal::Replayed::stray_damage`]).
pub(crate) fn classify(
    capture: &Capture,
    uncertain: bool,
    stray_damage: bool,
    files: &Sidecars,
) -> Verdict {
    let state = capture.annotation_state();
    let mut strays = Vec::new();
    // The overlay's file stays beside later editor revisions. Only the selection record
    // explains it, whatever came after.
    let committed_initial = {
        let mut marks = capture
            .extras
            .used
            .iter()
            .filter_map(|field| field.strip_prefix("initial_objects="));
        match (marks.next(), marks.next()) {
            (Some(text), None) => Revision::parse(text),
            _ => None,
        }
    };
    if files.initial.is_some() && !is(files.initial, committed_initial) {
        strays.push(INITIAL);
    }
    let mut pending = if files.pending.is_some() {
        Pending::Uncommitted
    } else {
        Pending::Absent
    };
    let missing = |name: &str| {
        Err(format!(
            "the committed revision in {name} is missing or damaged"
        ))
    };
    let mut current = match state {
        AnnotationState::Unreadable => {
            if files.objects.is_some() {
                strays.push(OBJECTS);
            }
            Err("the journal names no readable annotation revision".to_owned())
        }
        AnnotationState::None => {
            if files.objects.is_some() {
                strays.push(OBJECTS);
            }
            Ok(Current::Empty)
        }
        AnnotationState::Initial(revision) => {
            if files.objects.is_some() {
                strays.push(OBJECTS);
            }
            if is(files.initial, Some(revision)) {
                Ok(Current::File(INITIAL, revision))
            } else {
                missing(INITIAL)
            }
        }
        AnnotationState::Edited {
            current: revision,
            replaces,
        } => {
            if is(files.pending, Some(revision)) {
                pending = Pending::Committed;
                // Promotion has not happened: the promoted file is still the one this
                // revision replaces, or is gone, or a second promotion already ran.
                if files.objects.is_some()
                    && !is(files.objects, replaces)
                    && !is(files.objects, Some(revision))
                {
                    strays.push(OBJECTS);
                }
                Ok(Current::File(PENDING, revision))
            } else if is(files.objects, Some(revision)) {
                Ok(Current::File(OBJECTS, revision))
            } else {
                if files.objects.is_some() {
                    strays.push(OBJECTS);
                }
                missing(OBJECTS)
            }
        }
    };
    if let Some(name) = strays.first() {
        current = Err(format!(
            "{name} is not the file of any committed annotation revision"
        ));
    } else if uncertain {
        current = Err("a damaged journal record may have changed the annotations".into());
    } else if pending == Pending::Uncommitted && stray_damage && current.is_ok() {
        // Either a save that never committed, or a committed revision whose record is among
        // the damaged lines. Nothing here can tell the two apart.
        current = Err(format!(
            "{PENDING} may be a revision whose journal record was damaged"
        ));
    }
    Verdict {
        current,
        pending,
        strays,
    }
}

/// What shows that an annotation file is still the one that was read, without reading it
/// again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stamp {
    Absent,
    /// A plain file on a volume that gives files an identity: the identity, the length, the
    /// last write and the last change. A rename, a replacement or a write changes one of them.
    File {
        identity: (u64, u128),
        len: u64,
        written: i64,
        changed: i64,
    },
    /// A plain file on a volume that gives it no identity: only its content can tell.
    Content(Revision),
    /// Something that cannot be an annotation file. It never counts as unchanged.
    Unknown,
}

impl Stamp {
    /// The stamp of an open file whose `bytes` were just read through it.
    fn of(file: &File, bytes: &[u8]) -> Stamp {
        match (
            crate::disk::named_identity(file),
            crate::disk::file_basic(file),
        ) {
            (Ok(identity), Ok(basic)) => Stamp::File {
                identity,
                len: bytes.len() as u64,
                written: basic.LastWriteTime,
                changed: basic.ChangeTime,
            },
            _ => Stamp::Content(Revision::of(bytes)),
        }
    }

    /// The stamp `name` has now. Reads the file only on a volume without file identities.
    fn now(dir: &Path, name: &str) -> io::Result<Stamp> {
        let path = dir.join(name);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Stamp::Absent),
            Err(error) => return Err(error),
        };
        if !metadata.is_file() || crate::is_reparse_point(&metadata) || metadata.len() > MAX_BYTES {
            return Ok(Stamp::Unknown);
        }
        let mut file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Stamp::Absent),
            Err(error) => return Err(error),
        };
        if let (Ok(identity), Ok(basic)) = (
            crate::disk::named_identity(&file),
            crate::disk::file_basic(&file),
        ) {
            return Ok(Stamp::File {
                identity,
                len: file.metadata()?.len(),
                written: basic.LastWriteTime,
                changed: basic.ChangeTime,
            });
        }
        let mut bytes = Vec::new();
        (&mut file).take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        Ok(Stamp::Content(Revision::of(&bytes)))
    }
}

/// The stamps of a folder's three annotation files, as they were read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamps([Stamp; 3]);

impl Stamps {
    const NAMES: [&'static str; 3] = [PENDING, OBJECTS, INITIAL];

    /// Whether every annotation file is still the one that was read. A file that cannot be
    /// examined counts as changed.
    fn unchanged(&self, dir: &Path) -> bool {
        Self::NAMES.iter().zip(self.0).all(|(name, stamp)| {
            stamp != Stamp::Unknown && Stamp::now(dir, name).ok() == Some(stamp)
        })
    }
}

/// One annotation file as it is now, with its bytes when it can be one, and its stamp.
fn see(dir: &Path, name: &str) -> io::Result<Option<(Seen, Vec<u8>, Stamp)>> {
    let path = dir.join(name);
    let named = |error: io::Error| io::Error::new(error.kind(), format!("{name}: {error}"));
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(named(error)),
    };
    if !metadata.is_file() || crate::is_reparse_point(&metadata) || metadata.len() > MAX_BYTES {
        return Ok(Some((Seen::Unverifiable, Vec::new(), Stamp::Unknown)));
    }
    let mut file = match File::open(&path) {
        Ok(file) => file,
        // Promoted or replaced since it was listed.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(named(error)),
    };
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(named)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Ok(Some((Seen::Unverifiable, Vec::new(), Stamp::Unknown)));
    }
    let stamp = Stamp::of(&file, &bytes);
    Ok(Some((Seen::Is(Revision::of(&bytes)), bytes, stamp)))
}

#[cfg(test)]
type ReadHook = Box<dyn FnMut(&Path)>;

#[cfg(test)]
thread_local! {
    /// Called on this thread after each reading of a folder's annotation files.
    pub(crate) static READ_HOOK: std::cell::RefCell<Option<ReadHook>> =
        const { std::cell::RefCell::new(None) };
}

/// The annotation files of a folder and their bytes.
struct Files {
    seen: Sidecars,
    initial: Vec<u8>,
    objects: Vec<u8>,
    pending: Vec<u8>,
    stamps: Stamps,
}

impl Files {
    /// The staging slot is read first: a promotion that runs meanwhile moves it to
    /// `objects.txt`, which is then read after the move.
    fn read(dir: &Path) -> io::Result<Self> {
        let mut stamps = [Stamp::Absent; 3];
        let mut look = |index: usize| -> io::Result<_> {
            Ok(see(dir, Stamps::NAMES[index])?.map(|(seen, bytes, stamp)| {
                stamps[index] = stamp;
                (seen, bytes)
            }))
        };
        let (pending, pending_bytes) = look(0)?.unzip();
        let (objects, objects_bytes) = look(1)?.unzip();
        let (initial, initial_bytes) = look(2)?.unzip();
        #[cfg(test)]
        READ_HOOK.with_borrow_mut(|hook| {
            if let Some(hook) = hook {
                hook(dir);
            }
        });
        Ok(Self {
            seen: Sidecars {
                initial,
                objects,
                pending,
            },
            initial: initial_bytes.unwrap_or_default(),
            objects: objects_bytes.unwrap_or_default(),
            pending: pending_bytes.unwrap_or_default(),
            stamps: Stamps(stamps),
        })
    }

    fn bytes(&self, name: &str) -> &[u8] {
        match name {
            INITIAL => &self.initial,
            PENDING => &self.pending,
            _ => &self.objects,
        }
    }
}

/// The current revision of a capture, read and decoded.
pub(crate) struct Loaded {
    pub document: Document,
    pub current: Current,
    pub pending: Pending,
    /// Whether `objects.pending` holds an annotation document, so a save may replace it.
    replaceable_pending: bool,
    /// The files this was read from. While they and the journal are unchanged, this is
    /// still what the capture's annotation files say.
    stamps: Stamps,
}

/// Why an editor save was refused although nothing is wrong with the library: the capture's
/// annotations are no longer the ones the editor started from.
#[derive(Debug)]
pub struct Conflict;

impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Screenshot annotations: changed in another window")
    }
}

impl std::error::Error for Conflict {}

/// Whether a save failed because the capture changed elsewhere. See [`Conflict`].
pub fn is_conflict(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|inner| inner.is::<Conflict>())
}

pub(crate) fn read(entry: &HistoryEntry) -> io::Result<Loaded> {
    let dir = entry.directory()?;
    let mut attempt = 0;
    loop {
        let files = Files::read(dir)?;
        let verdict = classify(
            &entry.capture,
            entry.annotation_uncertain,
            entry.stray_damage,
            &files.seen,
        );
        let current = match verdict.current {
            Ok(current) => current,
            // A save or a promotion in another process moves two files in a row. Look once
            // more before calling the state wrong. Doubt that comes from the journal does
            // not go away by looking again.
            Err(_) if attempt < 2 && !entry.annotation_uncertain => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(5));
                continue;
            }
            Err(reason) => return Err(invalid(&reason)),
        };
        let document = match current {
            Current::Empty => Document::default(),
            Current::File(name, _) => decode(files.bytes(name))?,
        };
        if entry.capture.annotated == document.is_empty() {
            return Err(invalid("inconsistent journal marker"));
        }
        return Ok(Loaded {
            document,
            current,
            pending: verdict.pending,
            replaceable_pending: verdict.pending != Pending::Uncommitted
                || decode(&files.pending).is_ok(),
            stamps: files.stamps,
        });
    }
}

/// Stages the initial objects before a selection exists. Its matching journal field
/// belongs to the selection record itself, so replay cannot expose a bare selection. An
/// `objects.initial` that is already there is never replaced.
pub fn stage_initial(stored: &crate::Stored, document: &Document) -> io::Result<Option<String>> {
    if document.is_empty() {
        return Ok(None);
    }
    document.validate_edit()?;
    let bytes = encode(document);
    crate::write_new(&stored.directory.join(INITIAL), &bytes)?;
    crate::sync_dir(&stored.directory)?;
    Ok(Some(format!("initial_objects={}", Revision::of(&bytes))))
}

/// Moves a committed `objects.pending` to `objects.txt`. The caller holds the journal lock
/// and has checked that `state` is the journal's.
///
/// The promoted file that is there is deleted only through a handle whose bytes were read
/// and are what the record says this revision replaces (or this revision itself); the rename
/// that follows never replaces. A file that appears in between makes it fail, with nothing
/// lost: the pending file stays the current revision.
fn promote(dir: &Path, state: AnnotationState) -> io::Result<()> {
    let AnnotationState::Edited { current, replaces } = state else {
        return Ok(());
    };
    let (pending, objects) = (dir.join(PENDING), dir.join(OBJECTS));
    match see(dir, PENDING)? {
        Some((Seen::Is(revision), _, _)) if revision == current => {}
        _ => return Ok(()),
    }
    let expected = |bytes: &[u8]| {
        let revision = Revision::of(bytes);
        Some(revision) == replaces || revision == current
    };
    if !crate::disk::remove_verified(&objects, MAX_BYTES, expected)? {
        return Err(invalid(&format!(
            "{OBJECTS} is not the file of any committed annotation revision"
        )));
    }
    crate::rename_new(&pending, &objects)?;
    crate::sync_dir(dir)
}

/// Promotes a committed revision an interrupted save left in `objects.pending`. Returns
/// whether it did. A pending file no intact record commits is left alone.
///
/// Run when a capture is opened and when the library recovers at start: without it only
/// the editor's next save would promote, and retention keeps a capture with a pending file.
pub fn settle(root: &Path, id: CaptureId, dir: &Path) -> io::Result<bool> {
    // The ordinary case costs one look at the folder and no journal replay.
    if fs::symlink_metadata(dir.join(PENDING)).is_err() {
        return Ok(false);
    }
    for _ in 0..3 {
        let snapshot = Snapshot::read(root)?;
        let Some(capture) = snapshot.replay.get(id) else {
            return Ok(false);
        };
        let verdict = classify(
            capture,
            snapshot.replay.annotation_uncertain.contains(&id),
            snapshot.replay.stray_damage != 0,
            &Files::read(dir)?.seen,
        );
        if verdict.pending != Pending::Committed || verdict.current.is_err() {
            return Ok(false);
        }
        let _lock = lock(root)?;
        if !snapshot.unchanged(root)? {
            continue;
        }
        promote(dir, capture.annotation_state())?;
        return Ok(true);
    }
    Ok(false)
}

/// Whether a capture has a staged annotation file that only the journal's damaged lines
/// keep from being read as "never committed". A repair names these captures so the doubt
/// outlives the lines it drops.
pub(crate) fn doubtful_without_damage(capture: &Capture, uncertain: bool, dir: &Path) -> bool {
    Files::read(dir).is_ok_and(|files| {
        let with = classify(capture, uncertain, true, &files.seen);
        let without = classify(capture, uncertain, false, &files.seen);
        with.current.is_err() && without.current.is_ok()
    })
}

/// What a save did, for the log.
#[derive(Clone, Copy, Debug)]
pub struct Saved {
    /// How long the save held the journal lock, in all.
    pub lock_held: Duration,
}

/// Saves one edit against the loaded document. A concurrent edit is a [`Conflict`]; a
/// provenance change requires reopening the capture. The original and exact images are
/// immutable here.
///
/// Encoding, the temporary file and its flush, the reading, decoding and classification of
/// the annotation files and the decision all happen without the journal lock, against a
/// snapshot of the journal. The lock is taken only to check that the journal and the
/// annotation files are still the ones the decision was made from (by length and identity,
/// without reading them again), and to publish: one rename into the staging slot, its
/// directory flush, one append, and the promotion. When anything changed in between, the
/// decision is made again from the new state, which is a [`Conflict`] if the content differs.
pub fn save(
    root: &Path,
    source: &ScreenshotSource,
    previous: &Document,
    document: &Document,
) -> io::Result<Saved> {
    document.validate_edit()?;
    let (width, height) = source.confirmed_size();
    document.crop_for(width, height)?;
    let bytes = encode(document);
    let revision = Revision::of(&bytes);
    let dir = source.entry().directory()?;
    let mut staged = crate::Staged::write(dir, &bytes)?;
    let mut lock_held = Duration::ZERO;
    for _ in 0..4 {
        let snapshot = Snapshot::read(root)?;
        let current = crate::history::verified_entry_in(root, &snapshot.replay, source)?;
        let loaded = read(&current)?;
        if &loaded.document != previous {
            return Err(io::Error::other(Conflict));
        }
        let state = current.capture.annotation_state();
        if loaded.pending == Pending::Committed {
            // An earlier save stopped before its promotion. Promote it in a lock of its own
            // and decide again from what that leaves.
            let lock = lock(root)?;
            let locked = Instant::now();
            if snapshot.unchanged(root)? && loaded.stamps.unchanged(dir) {
                promote(dir, state)?;
            }
            drop(lock);
            lock_held += locked.elapsed();
            continue;
        }
        if !loaded.replaceable_pending {
            return Err(invalid(&format!(
                "{PENDING} is not an annotation file mdcap can replace"
            )));
        }
        let replaces = match loaded.current {
            Current::File(OBJECTS, promoted) => promoted.to_string(),
            _ => "none".into(),
        };
        let lock = lock(root)?;
        let locked = Instant::now();
        let published = publish(
            root,
            dir,
            &snapshot,
            &loaded.stamps,
            &mut staged,
            current.capture.id,
            document,
            revision,
            &replaces,
        );
        drop(lock);
        lock_held += locked.elapsed();
        if published? {
            return Ok(Saved { lock_held });
        }
    }
    Err(invalid("the library kept changing. Try again"))
}

/// The part of a save that runs under the journal lock. `false` when the journal or an
/// annotation file is no longer the one the decision was made from; nothing is written then.
#[allow(clippy::too_many_arguments)]
fn publish(
    root: &Path,
    dir: &Path,
    snapshot: &Snapshot,
    stamps: &Stamps,
    staged: &mut crate::Staged,
    id: CaptureId,
    document: &Document,
    revision: Revision,
    replaces: &str,
) -> io::Result<bool> {
    // The journal is the one that was read, so the current revision is still that content,
    // and the files are the ones that were read, so their arrangement is too.
    if !snapshot.unchanged(root)? || !stamps.unchanged(dir) {
        return Ok(false);
    }
    let installed = staged.install(&dir.join(PENDING))?;
    crate::sync_dir(dir)?;
    let (mut file, tail) = journal_tail(root)?;
    let before = file.metadata()?.len();
    if let Err(error) = append(
        &mut file,
        &tail,
        [Record::Annotated {
            id,
            annotated: !document.is_empty(),
            extra: vec![
                format!("objects={revision}"),
                format!("replaces={replaces}"),
            ],
        }],
    ) {
        // With nothing written the staged file is provably uncommitted and ours.
        if file.metadata().is_ok_and(|after| after.len() == before) {
            let _ = installed.remove();
        }
        return Err(error);
    }
    // The flushed journal already names the pending file. A failed promotion is retried by
    // the next save, the next open and the next start; readers use the pending file.
    let _ = promote(
        dir,
        AnnotationState::Edited {
            current: revision,
            replaces: Revision::parse(replaces),
        },
    );
    Ok(true)
}

/// Removes the annotation files of a capture the user discarded, each only when it is a
/// plain file that decodes as an annotation document.
pub(crate) fn remove_sidecars(dir: &Path) -> io::Result<()> {
    for name in SIDECARS {
        crate::disk::remove_verified(&dir.join(name), MAX_BYTES, |bytes| decode(bytes).is_ok())?;
    }
    Ok(())
}
