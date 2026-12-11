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

/// A folder's volume serial number and its file id on that volume.
pub type FolderIdentity = (u64, u128);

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
        std::fs::create_dir_all(&folder)?;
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
