//! Where a capture's folder copy goes: a decision made once, when the capture is taken.
//!
//! The decision comes from settings that were verified at that moment. It is the folder, the
//! name template and the identity of the folder itself (its volume and its file id on that
//! volume), and a recording carries it in `meta.txt`. Publication that happens later
//! (recovery after a crash, an export that waited for the disk) goes by this record alone,
//! never by the settings of the day, and checks the identity before it creates anything: the
//! same path on another disk, or a folder that was deleted and made again, is not the place
//! the user chose, and the capture then stays in the library.
use std::{
    io,
    path::{Path, PathBuf},
};

use mdcap_model::ids::CaptureId;

/// A folder's volume serial number and its file id on that volume.
pub type FolderIdentity = (u64, u128);

/// Why a recording's folder can't be on a network share. Shown at capture time, in Settings
/// and in the log.
pub const NETWORK_FOLDER_REFUSED: &str =
    "Network folders can't receive copies: mdcap can't verify that it's still the same folder.";

/// Whether `folder` is on a network share: a UNC path (`\\server\share`,
/// `\\?\UNC\server\share`), or a drive letter Windows reports as remote (a mapped drive).
///
/// The identity a recording's copy is checked against is the folder's file id on its volume,
/// and a share does not promise one that stays the folder's: a server can hand the same id to
/// another directory, or give the share a new one. So no recording's copy goes to a share.
pub fn is_network_folder(folder: &Path) -> bool {
    let Some(text) = folder.to_str() else {
        return false;
    };
    let unc = |rest: &str| rest.len() >= 3 && !rest.starts_with(['\\', '/']);
    let after = |prefix: &str| {
        text.get(..prefix.len())
            .filter(|head| head.eq_ignore_ascii_case(prefix))
            .map(|_| &text[prefix.len()..])
    };
    if let Some(rest) = after(r"\\?\UNC\") {
        return unc(rest);
    }
    // The multiple UNC provider's device: every share is under it.
    if let Some(rest) = after(r"\\?\GLOBALROOT\Device\Mup\") {
        return unc(rest);
    }
    // `\\?\C:\…` and `\\.\…` are local device paths, not shares.
    if let Some(rest) = text.strip_prefix(r"\\").or_else(|| text.strip_prefix("//")) {
        return !rest.starts_with(['?', '.']) && unc(rest);
    }
    let local = text.strip_prefix(r"\\?\").unwrap_or(text);
    let mut chars = local.chars();
    match (chars.next(), chars.next()) {
        (Some(letter), Some(':')) if letter.is_ascii_alphabetic() => remote_drive(letter),
        _ => false,
    }
}

#[cfg(windows)]
fn remote_drive(letter: char) -> bool {
    use windows::{Win32::Storage::FileSystem::GetDriveTypeW, core::PCWSTR};
    const DRIVE_REMOTE: u32 = 4;
    let root: Vec<u16> = format!("{letter}:\\").encode_utf16().chain([0]).collect();
    // SAFETY: a NUL-terminated string that outlives the call.
    unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) == DRIVE_REMOTE }
}

#[cfg(not(windows))]
fn remote_drive(_: char) -> bool {
    false
}

/// Why a recording's folder copy is owed and no automatic retry will make it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StuckReason {
    /// Taken by an mdcap that did not record where its copy goes.
    NoDecision,
    /// The folder chosen when it was taken cannot be verified: it was removed or replaced,
    /// or its drive is not there.
    FolderChanged { folder: PathBuf, why: String },
    /// The recorded decision cannot be read.
    Unreadable(String),
}

impl StuckReason {
    /// A few words for a list.
    pub fn text(&self) -> String {
        match self {
            StuckReason::NoDecision => {
                "made by an earlier mdcap that didn't record a folder".into()
            }
            StuckReason::FolderChanged { folder, .. } => format!(
                "{} is missing or isn't the folder chosen then",
                folder.display()
            ),
            StuckReason::Unreadable(why) => format!("its copy settings can't be read ({why})"),
        }
    }
}

/// A recording whose folder copy is owed and waits for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StuckCopy {
    pub id: CaptureId,
    pub directory: PathBuf,
    pub reason: StuckReason,
}

/// The finished recordings whose folder copy is owed and that no automatic retry will copy:
/// the folder chosen when each was taken is gone or was never recorded. Copies that wait for
/// space or for a recording to end are left out; they are made by themselves.
pub fn stuck_copies(root: &Path) -> io::Result<Vec<StuckCopy>> {
    let mut stuck = Vec::new();
    for pending in crate::pending_completions(root)? {
        if !pending.export {
            continue;
        }
        // A marker left behind by a copy the journal already records is not a copy owed; the
        // next retry retires it.
        if already_copied(root, pending.id)?.is_some() {
            continue;
        }
        let reason = match CopyDestination::read(&pending.directory) {
            Ok(None) => StuckReason::NoDecision,
            Ok(Some(destination)) => match destination.verify() {
                Ok(()) => continue,
                Err(error) => StuckReason::FolderChanged {
                    folder: destination.folder.clone(),
                    why: error.to_string(),
                },
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => StuckReason::Unreadable(error.to_string()),
        };
        stuck.push(StuckCopy {
            id: pending.id,
            directory: pending.directory,
            reason,
        });
    }
    Ok(stuck)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CopyDestination {
    pub folder: PathBuf,
    pub template: String,
    identity: FolderIdentity,
}

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

impl CopyDestination {
    /// Decide the destination now, from settings the caller has just verified: the folder is
    /// created if it is not there and its identity is taken. This is the only place a
    /// folder-copy folder is created for a capture that is published later.
    pub fn decide(folder: PathBuf, template: String) -> io::Result<Self> {
        Self::check(&folder, &template)?;
        if is_network_folder(&folder) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                NETWORK_FOLDER_REFUSED,
            ));
        }
        std::fs::create_dir_all(&folder)?;
        // A local folder can be a link to a share: look at where it really is.
        if let Ok(real) = std::fs::canonicalize(&folder)
            && is_network_folder(&real)
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                NETWORK_FOLDER_REFUSED,
            ));
        }
        let identity = crate::completion::folder_identity(&folder)?;
        Ok(Self {
            folder,
            template,
            identity,
        })
    }

    fn check(folder: &Path, template: &str) -> io::Result<()> {
        if !folder.is_absolute()
            || folder
                .to_str()
                .is_none_or(|path| path.chars().any(char::is_control))
            || !mdcap_model::names::valid_template(template)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid folder-copy destination or template",
            ));
        }
        Ok(())
    }

    /// The identity the folder had when the capture was taken.
    pub fn identity(&self) -> FolderIdentity {
        self.identity
    }

    /// Whether the folder is still the one that was decided on. Creates nothing.
    pub fn verify(&self) -> io::Result<()> {
        match crate::completion::folder_identity(&self.folder) {
            Ok(actual) if actual == self.identity => Ok(()),
            Ok(_) => Err(io::Error::other(format!(
                "{} is not the folder chosen when the capture was taken",
                self.folder.display()
            ))),
            Err(error) => Err(io::Error::new(
                error.kind(),
                format!(
                    "{} cannot be verified as the folder chosen when the capture was taken: \
                     {error}",
                    self.folder.display()
                ),
            )),
        }
    }

    pub fn record(&self) -> String {
        // A folder or template containing the separator cannot pass validation.
        format!(
            "folder-copy=copy\t{}\t{}\t{:x}\t{:x}\n",
            self.folder.display(),
            self.template,
            self.identity.0,
            self.identity.1
        )
    }

    /// The decision in a capture's `meta.txt`: `None` for no line or `off`. A line without the
    /// folder's identity (an earlier format) is an error, as any other damaged line is: what
    /// it names cannot be verified, so the capture stays in the library.
    pub fn read(directory: &Path) -> io::Result<Option<Self>> {
        let text = std::fs::read_to_string(directory.join(crate::owned::META))?;
        let mut lines = text
            .lines()
            .filter_map(|line| line.strip_prefix("folder-copy="));
        match (lines.next(), lines.next()) {
            (None | Some("off"), None) => Ok(None),
            (Some(value), None) => {
                let fields: Vec<&str> = value.split('\t').collect();
                let ["copy", folder, template, volume, file] = fields[..] else {
                    return Err(invalid("Invalid folder-copy decision"));
                };
                let hex = |text: &str| {
                    (!text.is_empty() && text.len() <= 32)
                        .then(|| u128::from_str_radix(text, 16).ok())
                        .flatten()
                        .ok_or_else(|| invalid("Invalid folder-copy folder identity"))
                };
                let identity = (
                    u64::try_from(hex(volume)?)
                        .map_err(|_| invalid("Invalid folder-copy folder identity"))?,
                    hex(file)?,
                );
                let folder = PathBuf::from(folder);
                Self::check(&folder, template)?;
                Ok(Some(Self {
                    folder,
                    template: template.into(),
                    identity,
                }))
            }
            _ => Err(invalid("Duplicate folder-copy decision")),
        }
    }
}

/// The user's "Copy now" for a copy no retry will make: the folder is decided now (the
/// current settings' folder, or one the user just chose), its identity taken now, and the
/// recording copied there. Nothing else calls this: such a copy is made only when asked.
#[cfg(windows)]
pub fn copy_stuck_now(
    root: &Path,
    stuck: &StuckCopy,
    folder: PathBuf,
    template: String,
) -> io::Result<StuckCopied> {
    let lock = crate::ExportLock::acquire(root)?;
    // Copied since the list was read (a drive came back and the retry ran), or the marker
    // outlived a copy: retire the marker and say where the copy is, without making a folder.
    if let Some(path) = already_copied(root, stuck.id)? {
        crate::retire_inactive(&lock, root, &stuck.directory, stuck.id)?;
        return Ok(StuckCopied::Already(path));
    }
    let destination = CopyDestination::decide(folder, template)?;
    let capture = crate::capture_by_id(root, stuck.id)?
        .ok_or_else(|| io::Error::other("Recording missing from the journal"))?;
    let stem = crate::recording_export_stem_with_template(&capture, &destination.template)?;
    let outcome = crate::export_recording(
        &lock,
        root,
        &stuck.directory,
        stuck.id,
        &destination,
        &stem,
        &crate::SystemFreeSpace,
    )?;
    crate::completion_log(
        root,
        &format!(
            "{}: copied when asked to {}: {outcome:?}",
            stuck.id,
            destination.folder.display()
        ),
    );
    // An interrupted earlier copy can be finished where it was (found by its file id), so
    // only a copy in the folder chosen now is reported as made there. The export compares
    // the absolute form of the folder.
    let chosen = std::path::absolute(&destination.folder)?;
    Ok(match outcome {
        crate::ExportOutcome::Exported(path) if path.parent() == Some(chosen.as_path()) => {
            StuckCopied::Now(path)
        }
        crate::ExportOutcome::Exported(path) => StuckCopied::Already(path),
        other => StuckCopied::Not(other),
    })
}

/// What [`copy_stuck_now`] did with one recording.
#[derive(Debug)]
pub enum StuckCopied {
    /// Copied to the folder chosen now, at this path.
    Now(PathBuf),
    /// The journal already records a copy, at this path; nothing was copied now.
    Already(PathBuf),
    /// Not copied, with the export's reason.
    Not(crate::ExportOutcome),
}

/// Where the journal says the recording was copied, if it was.
fn already_copied(root: &Path, id: CaptureId) -> io::Result<Option<PathBuf>> {
    Ok(crate::capture_by_id(root, id)?
        .and_then(|capture| capture.copied_to)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "mdcap-copy-destination-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn a_share_is_a_network_folder_and_a_local_path_is_not() {
        for (path, network) in [
            (r"\\server\share\Videos", true),
            (r"\\server\share", true),
            ("//server/share", true),
            (r"\\?\UNC\server\share\Videos", true),
            (r"\\?\Unc\server\share", true),
            (r"\\?\GLOBALROOT\Device\Mup\server\share", true),
            (r"\\?\globalroot\device\mup\server\share", true),
            (r"\\?\C:\Users\me\Videos", false),
            (r"\\.\pipe\x", false),
            (r"\\\\x", false),
            ("relative", false),
        ] {
            assert_eq!(is_network_folder(Path::new(path)), network, "{path}");
        }
    }

    // A UNC path is absolute only on Windows.
    #[cfg(windows)]
    #[test]
    fn a_recording_is_never_given_a_network_folder() {
        let error = CopyDestination::decide(PathBuf::from(r"\\server\share\out"), "{title}".into())
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert_eq!(error.to_string(), NETWORK_FOLDER_REFUSED);
    }

    #[test]
    fn the_decision_round_trips_with_the_folders_identity() {
        let root = scratch("round-trip");
        let made = CopyDestination::decide(root.join("out"), "{title}".into()).unwrap();
        assert!(root.join("out").is_dir());
        std::fs::write(
            root.join("meta.txt"),
            format!("kind=recording\n{}", made.record()),
        )
        .unwrap();
        let read = CopyDestination::read(&root).unwrap().unwrap();
        assert_eq!(read, made);
        read.verify().unwrap();
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Astra H8: the same path is another directory by the time the copy is published.
    #[test]
    fn a_folder_that_was_replaced_or_removed_no_longer_verifies_and_is_not_created() {
        let root = scratch("replaced");
        let made = CopyDestination::decide(root.join("out"), "{title}".into()).unwrap();
        std::fs::remove_dir(root.join("out")).unwrap();
        assert!(made.verify().is_err());
        assert!(!root.join("out").exists());
        // Another directory under the same path (another disk given the same letter).
        std::fs::create_dir(root.join("other")).unwrap();
        std::fs::rename(root.join("other"), root.join("out")).unwrap();
        assert!(made.verify().is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_decision_without_an_identity_or_with_damage_is_refused() {
        let root = scratch("damaged");
        for (line, decided) in [
            ("", Some(false)),
            ("folder-copy=off\n", Some(false)),
            ("folder-copy=copy\tC:\\out\t{title}\n", None),
            ("folder-copy=copy\tC:\\out\t{title}\tzz\t1\n", None),
            ("folder-copy=copy\tC:\\out\t{title}\t1\t\n", None),
            ("folder-copy=copy\trelative\t{title}\t1\t2\n", None),
            ("folder-copy=copy\tC:\\out\t\t1\t2\n", None),
            ("folder-copy=copy\tC:\\out\t{title}\t1\t2\textra\n", None),
            ("folder-copy=off\nfolder-copy=off\n", None),
            ("folder-copy=copy\tC:\\out\t{title}\t1f\t2a\n", Some(true)),
        ] {
            std::fs::write(root.join("meta.txt"), format!("kind=recording\n{line}")).unwrap();
            let read = CopyDestination::read(&root);
            match decided {
                None => assert!(read.is_err(), "{line}"),
                Some(copy) => assert_eq!(read.unwrap().is_some(), copy, "{line}"),
            }
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}
