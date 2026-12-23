//! Files on their way out of mdcap: the PNG behind "Copy as file" and behind a drag.
//!
//! They live in `<library>\handoff\`, outside every capture folder. A capture's lifetime and
//! an outgoing file's lifetime are different things: the clipboard goes on naming the file
//! after the editor closed and after the capture was cleaned, so capture retention never
//! looks here, and nothing here keeps a capture.
//!
//! **Names prove content.** A file is `mdcap-<capture id>-<digest>.png`, where the digest is
//! the first sixteen hexadecimal digits of the SHA-256 of its bytes. The sweeper deletes only
//! a plain file whose bytes still have the digest in its name: such a file is, byte for byte,
//! one mdcap staged. Everything else in the directory is reported and never touched. There is
//! no second file that could be left behind without its partner.
//!
//! **Pins.** Whoever stages a file keeps a handle on it that denies deletion ([`Handoff`]):
//! until the clipboard has been set, and for a drag until the shell's drag loop returns. The
//! sweeper needs delete access to open a file, so a pinned file cannot even be examined.
//!
//! **The sweeper** ([`sweep`]) deletes a file when it is older than [`MIN_AGE`], or when the
//! directory is over [`CAP_BYTES`] (oldest first), and in both cases only when it is not
//! pinned and not among the files the clipboard advertises now. The clipboard is read after
//! the candidates have been opened for deletion: from then on nobody can pin them, so the
//! answer cannot go stale. If the clipboard cannot be read, nothing is deleted.
//!
//! **The journal lock** is held by [`stage`] only for the final check and the rename that
//! publishes the file. Encoding, decoding the base again, comparing pixels, writing and
//! flushing all happen before it, against a journal snapshot and a pinned base file.

use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use mdcap_model::{ids::CaptureId, revision::Revision};

use crate::annotations::VerifiedOutput;
use crate::{Staged, disk, is_reparse_point, is_temp, lock};

/// The directory of outgoing files, in the library's root.
pub const DIR: &str = "handoff";

/// How the sweeper decides. [`Limits::default`] is what mdcap uses.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// A file younger than this is deleted only for the size cap.
    pub min_age: Duration,
    /// The total size above which the oldest files go first.
    pub cap_bytes: u64,
    /// A file younger than this is never deleted, even for the size cap: its stager may not
    /// have pinned it yet.
    pub settle: Duration,
    /// The total size above which nothing more is staged.
    pub hard_bytes: u64,
}

/// One hour after the last time a file was staged.
pub const MIN_AGE: Duration = Duration::from_secs(60 * 60);
/// The size the sweeper keeps the directory under.
pub const CAP_BYTES: u64 = 256 * 1024 * 1024;

impl Default for Limits {
    fn default() -> Self {
        Self {
            min_age: MIN_AGE,
            cap_bytes: CAP_BYTES,
            settle: Duration::from_secs(60),
            hard_bytes: 4 * CAP_BYTES,
        }
    }
}

/// The largest file the sweeper reads to prove a name. A larger one is not mdcap's.
const MAX_FILE: u64 = 512 * 1024 * 1024;

/// The files the clipboard advertises now (`CF_HDROP`), or why that cannot be known.
pub type Advertised<'a> = dyn Fn() -> io::Result<Vec<PathBuf>> + 'a;

/// A staged outgoing file. The sweeper cannot delete it while this value lives.
pub struct Handoff {
    path: PathBuf,
    _pin: File,
}

impl Handoff {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// What one sweep did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Sweep {
    /// How many files were deleted.
    pub removed: usize,
    /// The bytes of mdcap's outgoing files that remain.
    pub bytes: u64,
    /// Entries that are not provably mdcap's outgoing files. They are never touched.
    pub foreign: Vec<String>,
    /// Why nothing was deleted although something could have been, if so.
    pub skipped: Option<String>,
}

fn invalid(reason: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("Screenshot handoff: {reason}"),
    )
}

fn file_name(id: CaptureId, png: &[u8]) -> String {
    format!("mdcap-{}-{}.png", id.to_text(), Revision::of(png).short())
}

/// The digest a name carries, when the name is exactly one this version writes.
fn named_digest(name: &str) -> Option<&str> {
    let stem = name.strip_prefix("mdcap-")?.strip_suffix(".png")?;
    let (id, digest) = stem.rsplit_once('-')?;
    (CaptureId::parse(id).is_some_and(|parsed| parsed.to_text() == id)
        && digest.len() == 16
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then_some(digest)
}

/// The handoff directory, which must be a plain directory; `None` when there is none yet.
fn area(root: &Path) -> io::Result<Option<PathBuf>> {
    let directory = root.join(DIR);
    match fs::symlink_metadata(&directory) {
        Ok(metadata) if metadata.is_dir() && !is_reparse_point(&metadata) => Ok(Some(directory)),
        Ok(_) => Err(invalid("the handoff directory is not a plain directory")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn read_all(file: &File, limit: u64) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= limit).then_some(bytes))
}

/// Pins the file at `path` when it already holds exactly `png`, and marks it as staged now.
fn pin_existing(path: &Path, png: &[u8]) -> io::Result<Option<File>> {
    let mut attempt = 0;
    let file = loop {
        match disk::open_pin(path) {
            Ok(file) => break file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            // A sweeper is examining it. It lets go, or deletes it, within moments.
            Err(error) if disk::is_sharing_violation(&error) && attempt < 40 => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(error),
        }
    };
    let metadata = file.metadata()?;
    let same = metadata.is_file()
        && !is_reparse_point(&metadata)
        && metadata.len() == png.len() as u64
        && read_all(&file, png.len() as u64)?.is_some_and(|bytes| bytes == png);
    if !same {
        return Err(invalid(format!(
            "{} is not the file mdcap staged under that name",
            path.display()
        )));
    }
    // The hour starts again with each use.
    let _ = file.set_modified(SystemTime::now());
    Ok(Some(file))
}

/// Provides the file for "Copy as file" or a drag, after checking that `prepared` is still
/// the capture's current picture. The same picture staged again gives the same file.
pub fn stage(
    root: &Path,
    prepared: &VerifiedOutput,
    advertised: &Advertised<'_>,
) -> io::Result<Handoff> {
    stage_with(root, prepared, advertised, Limits::default())
}

fn stage_with(
    root: &Path,
    prepared: &VerifiedOutput,
    advertised: &Advertised<'_>,
    limits: Limits,
) -> io::Result<Handoff> {
    let png = crate::png(prepared.image())?;
    let directory = root.join(DIR);
    match fs::create_dir(&directory) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
        _ => {}
    }
    area(root)?;
    let swept = sweep_at(root, SystemTime::now(), advertised, limits);
    let path = directory.join(file_name(prepared.id(), &png));
    let mut pin = pin_existing(&path, &png)?;
    let mut staged = if pin.is_none() {
        if swept.bytes.saturating_add(png.len() as u64) > limits.hard_bytes {
            return Err(invalid(
                "too many recent outgoing files. Paste or drop the earlier ones first",
            ));
        }
        Some(Staged::write(&directory, &png)?)
    } else {
        None
    };
    for _ in 0..3 {
        // Replaying, decoding and comparing take as long as they take; no lock is held.
        let checked = prepared.recheck(root)?;
        {
            let _lock = lock(root)?;
            if !checked.still_current(root, prepared)? {
                continue;
            }
            if let Some(staged) = &mut staged
                && pin.is_none()
            {
                match staged.install_new(&path) {
                    Ok(()) => {}
                    // Another window staged the same picture a moment ago.
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error),
                }
            }
        }
        if pin.is_none() {
            pin = pin_existing(&path, &png)?;
        }
        let pin = pin.ok_or_else(|| invalid("the staged file disappeared"))?;
        return Ok(Handoff { path, _pin: pin });
    }
    Err(invalid("the library kept changing. Try again"))
}

/// One sweep of the handoff directory with mdcap's limits. See the module's description.
pub fn sweep(root: &Path, advertised: &Advertised<'_>) -> Sweep {
    sweep_at(root, SystemTime::now(), advertised, Limits::default())
}

fn same_text(a: &Path, b: &Path) -> bool {
    let text = |path: &Path| {
        let text = std::path::absolute(path)
            .unwrap_or_else(|_| path.to_owned())
            .to_string_lossy()
            .to_lowercase()
            .replace('/', "\\");
        // The clipboard names files without the prefix a canonical library path has.
        match text.strip_prefix(r"\\?\") {
            Some(rest) => rest
                .strip_prefix(r"unc\")
                .map_or_else(|| rest.to_owned(), |rest| format!(r"\\{rest}")),
            None => text,
        }
    };
    text(a) == text(b)
}

fn is_advertised(advertised: &[PathBuf], path: &Path, file: &File) -> bool {
    let identity = disk::named_identity(file).ok();
    advertised.iter().any(|named| {
        same_text(named, path)
            || identity.is_some()
                && File::open(named)
                    .ok()
                    .and_then(|other| disk::named_identity(&other).ok())
                    == identity
    })
}

fn sweep_at(root: &Path, now: SystemTime, advertised: &Advertised<'_>, limits: Limits) -> Sweep {
    let mut report = Sweep::default();
    let directory = match area(root) {
        Ok(Some(directory)) => directory,
        Ok(None) => return report,
        Err(error) => {
            report.skipped = Some(error.to_string());
            return report;
        }
    };
    struct Candidate {
        name: String,
        path: PathBuf,
        len: u64,
        modified: SystemTime,
    }
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) => {
            report.skipped = Some(error.to_string());
            return report;
        }
    };
    let mut candidates = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            report.skipped = Some("the handoff directory cannot be listed completely".into());
            return report;
        };
        let Ok(name) = entry.file_name().into_string() else {
            report
                .foreign
                .push("an entry whose name is not text".into());
            continue;
        };
        if is_temp(&name) {
            continue;
        }
        let plain = fs::symlink_metadata(entry.path())
            .ok()
            .filter(|metadata| metadata.is_file() && !is_reparse_point(metadata))
            .and_then(|metadata| Some((metadata.len(), metadata.modified().ok()?)));
        match plain {
            Some((len, modified)) if named_digest(&name).is_some() && len <= MAX_FILE => {
                candidates.push(Candidate {
                    path: entry.path(),
                    name,
                    len,
                    modified,
                });
            }
            _ => report.foreign.push(name),
        }
    }
    candidates.sort_by(|a, b| (a.modified, &a.name).cmp(&(b.modified, &b.name)));
    report.bytes = candidates.iter().map(|candidate| candidate.len).sum();
    // Open what may go, oldest first, for deletion. A file that opens is neither pinned nor
    // can it be pinned from now on.
    let mut planned = report.bytes;
    let mut opened = Vec::new();
    for candidate in &candidates {
        // A time in the future gives no age: the file is kept.
        let age = now.duration_since(candidate.modified).unwrap_or_default();
        let over = planned > limits.cap_bytes && age >= limits.settle;
        if age < limits.min_age && !over {
            continue;
        }
        let Ok(file) = disk::open_for_delete(&candidate.path) else {
            continue;
        };
        let unchanged = file.metadata().is_ok_and(|metadata| {
            metadata.is_file()
                && !is_reparse_point(&metadata)
                && metadata.len() == candidate.len
                && metadata.modified().ok() == Some(candidate.modified)
        });
        if !unchanged {
            continue;
        }
        let proved = read_all(&file, candidate.len)
            .ok()
            .flatten()
            .is_some_and(|bytes| {
                Some(Revision::of(&bytes).short().as_str()) == named_digest(&candidate.name)
            });
        if !proved {
            report.foreign.push(candidate.name.clone());
            continue;
        }
        planned -= candidate.len;
        opened.push((candidate, file));
    }
    if !opened.is_empty() {
        match advertised() {
            Ok(advertised) => {
                for (candidate, file) in opened {
                    if !is_advertised(&advertised, &candidate.path, &file)
                        && disk::delete_now(&file).is_ok()
                    {
                        report.removed += 1;
                        report.bytes -= candidate.len;
                    }
                }
            }
            Err(error) => {
                report.skipped = Some(format!("the clipboard cannot be read: {error}"));
            }
        }
    }
    // What a killed stager left before its rename. These carry mdcap's temporary name.
    let _ = crate::remove_temps(&directory, limits.min_age);
    report
}

#[cfg(test)]
#[path = "handoff_tests.rs"]
mod tests;
