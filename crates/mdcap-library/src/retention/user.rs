//! Deletions the user asked for.
//!
//! They use the cleaner's own steps, so the same things hold: the folder must be the capture's
//! beyond doubt, it and its files are held open and compared before anything is written, the
//! intent and then the journal's `deleted` record are on disk before the first file goes, and a
//! process killed in between leaves a deletion the next pass (the cleaner's, or the next one
//! here) finishes. Nothing outside the capture's folder is touched: the copy in the user's own
//! folder stays, and so does an export.
//!
//! What differs from the cleaner: a star, being new, and a clock that cannot be trusted do not
//! keep a capture the user named; the foreground does not stop it, since it is the foreground;
//! a busy library is waited for, a few seconds at most; and a capture whose files are already
//! gone is taken off the list.
//!
//! **A capture in use is kept**: one with any file in `tmp` named for it (it is open in an
//! editor, being written, exported or recovered), a recording that is not finished, and one
//! whose copy for the user's folder is still owed. The window drops its own
//! [`crate::in_use::Open`] before it asks.
//!
//! **There is no way back from here.** The journal never brings a deleted id back, so a folder
//! taken out of the Windows recycle bin would be a folder the library ignores for good. The
//! window therefore offers Undo before it calls this: it hides the captures, and asks for the
//! deletion when the undo time is over. Until then nothing was written, and a crash keeps them.

use super::*;

/// How long a deletion waits for a library another process is using.
const PATIENCE: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_millis(100);
/// Who asked, in the journal's `deleted` record.
const REASON: &str = "user";

/// Why a capture is still there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kept {
    /// A sentence for the user.
    pub said: &'static str,
    /// What the system or a check said, for the log. Empty where the sentence says it all.
    pub detail: String,
}

impl Kept {
    pub fn new(said: &'static str, detail: impl Into<String>) -> Self {
        Self {
            said,
            detail: detail.into(),
        }
    }

    fn stopped(stop: Stop) -> Self {
        let (said, detail) = match stop {
            Stop::Foreground(why) => ("The library is busy. Try again in a moment.", why),
            Stop::Budget(why) => ("It took too long. Try again.", why),
            // The Library page has the button for it.
            Stop::Uncertain(why) if why.starts_with("the library needs repair") => {
                ("The library needs a repair first.", why)
            }
            Stop::Uncertain(why) | Stop::Waiting(why) => (
                "Something in the library could not be checked, so mdcap deletes nothing.",
                why,
            ),
        };
        Self::new(said, detail)
    }
}

impl std::fmt::Display for Kept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.said)?;
        if !self.detail.is_empty() {
            write!(f, " ({})", self.detail)?;
        }
        Ok(())
    }
}

/// What became of the captures named.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Removal {
    /// No longer in the library, as the journal says.
    pub deleted: Vec<CaptureId>,
    /// Still there, and why.
    pub kept: Vec<(CaptureId, Kept)>,
    /// Set when one of `deleted` has files left because they could not be removed now. The next
    /// deletion or cleanup removes them; there is nothing for the user to do.
    pub unfinished: Option<String>,
}

/// Deletes one capture. An error says why it was kept; the capture is then still in the library.
/// Deleting one that is already deleted succeeds.
pub fn delete(root: &Path, id: CaptureId) -> io::Result<()> {
    match delete_all(root, &[id]).kept.into_iter().next() {
        Some((_, why)) => Err(io::Error::other(why.to_string())),
        None => Ok(()),
    }
}

/// Deletes these captures one after another. Each is a deletion of its own: one that must be
/// kept does not stop the others. Call it from a worker, it waits for the disk.
pub fn delete_all(root: &Path, ids: &[CaptureId]) -> Removal {
    delete_in(root, ids, PATIENCE, &|_| Ok(()))
}

pub(super) fn delete_in(
    root: &Path,
    ids: &[CaptureId],
    patience: Duration,
    step: &dyn Fn(Step) -> Result<(), Stop>,
) -> Removal {
    struct NoSpace;
    impl FreeSpace for NoSpace {
        fn free_bytes(&self, _: &Path) -> io::Result<u64> {
            Err(io::ErrorKind::Unsupported.into())
        }
    }
    let now = Instant::now();
    let env = Env {
        now_ms: 0,
        uptime_ms: 0,
        space: &NoSpace,
        foreground: &|| false,
        // The user asked for these captures; the decision about cleanup has no say in it.
        decided: &|| true,
    };
    let control = Control {
        env: &env,
        deadline: now + PASS_BUDGET,
        max: usize::MAX,
        step,
        preview: false,
    };
    let mut kept = BTreeMap::new();
    let stopped = loop {
        match attempt(root, ids, &control, &mut kept) {
            Ok(()) => break None,
            // The library or one of the captures is busy: look at everything again.
            Err(Stop::Foreground(_)) if now.elapsed() < patience => std::thread::sleep(RETRY),
            Err(stop) => break Some(Kept::stopped(stop)),
        }
    };
    // The journal says what became of each, also of one whose files could not all go yet.
    let journal = std::path::absolute(root)
        .ok()
        .and_then(|root| read_journal(&root).ok())
        .flatten();
    let mut out = Removal::default();
    let mut seen = BTreeSet::new();
    for &id in ids.iter().filter(|&&id| seen.insert(id)) {
        if journal.as_ref().is_some_and(|j| j.deleted.contains(&id)) {
            out.deleted.push(id);
        } else {
            let why = kept
                .remove(&id)
                .or_else(|| stopped.clone())
                .unwrap_or_else(|| Kept::new("It is not in this library.", ""));
            out.kept.push((id, why));
        }
    }
    if out.kept.is_empty() {
        out.unfinished = stopped.map(|why| why.to_string());
    }
    out
}

/// One go at all of them. `kept` holds the reasons of those that stay; those already deleted
/// are passed over.
fn attempt(
    root: &Path,
    ids: &[CaptureId],
    control: &Control<'_>,
    kept: &mut BTreeMap<CaptureId, Kept>,
) -> Result<(), Stop> {
    kept.clear();
    let root = std::path::absolute(root).map_err(unreadable("the library path"))?;
    let root = root.as_path();
    let Some((_pin, root_id)) = pin_library(root)? else {
        return Ok(());
    };
    let Some(journal) = read_journal(root)? else {
        return Ok(());
    };
    let _worker = lock_worker(root)?;
    let mut scan = Scan::default();
    walk(&mut scan, root, "", true, 0, control)?;
    if let Some(intent) = read_intent(root)? {
        settle(
            root,
            root_id,
            &intent,
            &journal,
            control,
            &mut Report::default(),
        )?;
    }
    let mut stamp = journal.stamp;
    let mut busy = None;
    let mut seen = BTreeSet::new();
    for &id in ids.iter().filter(|&&id| seen.insert(id)) {
        control.check()?;
        let Some(capture) = journal.replayed.get(id) else {
            continue;
        };
        if let Some(why) = in_use(root, capture, control)? {
            kept.insert(id, Kept::new(why, ""));
            continue;
        }
        if !scan.placed.contains_key(&id) && !scan.stray.contains_key(&id) {
            // Nothing is left to delete but the line in the list.
            stamp = append_deleted(root, stamp, id, REASON, &|| Ok(()), control)
                .map_err(|(Append::NotWritten(stop) | Append::Unknown(stop))| stop)?;
            continue;
        }
        let folder = match scan.folder(id) {
            Ok(folder) => read_folder(root, &folder.rel, control)?,
            Err(why) => {
                kept.insert(id, unsure(&why));
                continue;
            }
        };
        if let Err(why) = verify_for(root, capture, &folder, true) {
            kept.insert(id, unsure(&why));
            continue;
        }
        // Under the journal lock no writer can be between its look at the journal and its
        // write into the folder, so a thumbnail that came late is seen here and not left over.
        let last = |intent: &Intent, path: &Path| {
            let names = entry_names(path, intent).map_err(|unfit| match unfit {
                Unfit::Changed(what) | Unfit::Unreadable(what) => Stop::Foreground(what),
            })?;
            if names.len() != intent.members.len() || marked(root, control)?.contains(&id) {
                return Err(Stop::Foreground("the capture was just used".into()));
            }
            Ok(())
        };
        match remove_capture(
            root,
            root_id,
            capture,
            &folder,
            stamp,
            (REASON, &last),
            control,
        )? {
            Deletion::Done(after) => stamp = after,
            Deletion::Kept(why) => {
                // Another program may hold a file only for a moment.
                let said = "Another program is using its files. Close it, then try again.";
                kept.insert(id, Kept::new(said, why.clone()));
                busy = Some(why);
            }
        }
    }
    busy.map_or(Ok(()), |why| Err(Stop::Foreground(why)))
}

fn unsure(why: &str) -> Kept {
    Kept::new(
        "Its folder holds something mdcap can\u{2019}t be sure of, so it was left alone.",
        why,
    )
}

/// Why this capture may not go now, if so.
fn in_use(
    root: &Path,
    capture: &Capture,
    control: &Control<'_>,
) -> Result<Option<&'static str>, Stop> {
    let recording = capture.kind == CaptureKind::Recording;
    Ok(if recording && capture.finished.is_none() {
        Some("It is still being recorded, or it waits to be recovered.")
    } else if marked(root, control)?.contains(&capture.id) {
        Some("It is open or still being written.")
    } else if recording
        && capture.copied_to.is_none()
        && capture
            .extras
            .finished
            .iter()
            .any(|field| field == crate::completion::EXPORT_OWED)
    {
        Some("Its copy for your folder is still being made.")
    } else {
        None
    })
}
