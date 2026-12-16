//! Where one capture's folder copy goes, decided once from settings that leave no doubt.
//!
//! The answer comes from [`mdcap_settings::Loaded::folder_copy`]: an explicit, valid record
//! in the settings file. Anything less (no file, an omitted or damaged field, a folder that
//! may be misspelt) is an error here, and the capture then stays in the library only, with
//! a notice. There is no default to fall back to.
use std::{
    io,
    path::{Path, PathBuf},
};

use mdcap_model::settings::{FolderCopy, FolderCopyMode, Settings};
use mdcap_settings::Store;

/// The folder and the name template of a copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    pub folder: PathBuf,
    pub template: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    pub mode: FolderCopyMode,
    /// `None` when this kind of capture is not copied at all.
    pub target: Option<Target>,
}

/// The plan for a capture taken now, or why it stays in the library only.
///
/// `default_folder` is asked only when the verified settings name no folder: the system's
/// folder for the profile, the library's own `exports` for a named run.
pub(crate) fn plan(
    store: &Store,
    recording: bool,
    override_path: Option<&Path>,
    default_folder: impl FnOnce() -> io::Result<PathBuf>,
) -> Result<Plan, String> {
    let loaded = store
        .load()
        .map_err(|error| format!("the settings could not be read: {error}"))?;
    for warning in &loaded.warnings {
        eprintln!("Settings: {warning}");
    }
    resolve(
        loaded.folder_copy(recording)?,
        recording,
        override_path,
        default_folder,
    )
    .map_err(|error| error.to_string())
}

pub(crate) fn resolve(
    settings: &FolderCopy,
    recording: bool,
    override_path: Option<&Path>,
    default_folder: impl FnOnce() -> io::Result<PathBuf>,
) -> io::Result<Plan> {
    let mode = settings.mode;
    // A recording has no explicit save: "explicit saves only" copies none.
    let target = if mode == FolderCopyMode::Off || recording && mode == FolderCopyMode::Explicit {
        None
    } else {
        let configured = if recording {
            &settings.recordings_folder
        } else {
            &settings.screenshots_folder
        };
        let folder = override_path
            .map(Path::to_owned)
            .or_else(|| configured.as_ref().map(PathBuf::from))
            .map_or_else(default_folder, Ok)?;
        let value = folder
            .to_str()
            .ok_or_else(|| io::Error::other("Folder is not Unicode"))?;
        if mdcap_settings::folder_override(value.to_owned())
            .flatten()
            .is_none()
            || !mdcap_model::names::valid_template(&settings.filename_template)
        {
            return Err(io::Error::other(
                "The folder must be a valid absolute path and the name template valid",
            ));
        }
        Some(Target {
            folder,
            template: settings.filename_template.clone(),
        })
    };
    Ok(Plan { mode, target })
}

/// The settings of a scripted or headless test run, which names its own folder on the
/// command line and reads no settings file: every capture is copied.
pub(crate) fn scripted() -> FolderCopy {
    Settings::fresh_install().folder_copy
}

pub(crate) const UNCERTAIN: &str =
    "Saved to the library only. Folder-copy settings could not be verified.";

#[cfg(test)]
mod tests {
    use super::*;

    fn store(name: &str, text: Option<&str>) -> (Store, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "mdcap-app-folder-copy-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::new(&dir);
        if let Some(text) = text {
            std::fs::write(store.path(), text).unwrap();
        }
        (store, dir)
    }

    fn never() -> io::Result<PathBuf> {
        panic!("the default folder must not be asked for")
    }

    /// Astra H1: nothing short of an explicit record sends a capture out of the library.
    #[test]
    fn no_plan_without_an_explicit_decision() {
        for (name, text) in [
            ("none", None),
            ("header", Some("version=1\n")),
            ("misspelt", Some("version=1\nfolder_cop=off\n")),
            ("damaged", Some("version=1\nfolder_copy=maybe\n")),
            ("no-version", Some("folder_copy=all\n")),
            (
                "bad-folder",
                Some("version=1\nfolder_copy=all\nscreenshots_folder=relative\n"),
            ),
            (
                "bad-template",
                Some("version=1\nfolder_copy=all\nfilename_template=\n"),
            ),
            (
                "misspelt-folder",
                Some("version=1\nfolder_copy=all\nscreenshots_foldr=E:\\x\n"),
            ),
        ] {
            let (store, dir) = store(name, text);
            assert!(plan(&store, false, None, never).is_err(), "{name}");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn a_decided_copy_goes_where_the_settings_say() {
        let (store, dir) = store(
            "decided",
            Some(
                "version=1\nfolder_copy=all\nrecordings_folder=E:\\Clips\nfilename_template={title}\n",
            ),
        );
        let recording = plan(&store, true, None, never).unwrap();
        assert_eq!(
            recording.target,
            Some(Target {
                folder: PathBuf::from(r"E:\Clips"),
                template: "{title}".into()
            })
        );
        // No screenshot folder is stated: the system's is asked for.
        let shot = plan(&store, false, None, || Ok(PathBuf::from(r"C:\Pictures"))).unwrap();
        assert_eq!(shot.target.unwrap().folder, PathBuf::from(r"C:\Pictures"));
        std::fs::write(store.path(), "version=1\nfolder_copy=off\n").unwrap();
        assert_eq!(plan(&store, false, None, never).unwrap().target, None);
        std::fs::write(store.path(), "version=1\nfolder_copy=explicit\n").unwrap();
        assert_eq!(plan(&store, true, None, never).unwrap().target, None);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
