//! Resolve and validate an external copy before any publication starts.
use std::{
    io,
    path::{Path, PathBuf},
};

use mdcap_model::settings::{FolderCopy, FolderCopyMode, Settings};
use mdcap_settings::{Loaded, Store};

#[derive(Clone)]
pub(crate) struct Plan {
    pub mode: FolderCopyMode,
    pub destination: Option<mdcap_library::CopyDestination>,
}

pub(crate) fn load(store: &Store, recording: bool, require_file: bool) -> io::Result<Loaded> {
    let loaded = store.load()?;
    for warning in &loaded.warnings {
        eprintln!("Settings: {warning}");
    }
    let folder = if recording {
        "recordings_folder"
    } else {
        "screenshots_folder"
    };
    if (!require_file || loaded.present())
        && ["folder_copy", folder, "filename_template"]
            .into_iter()
            .all(|field| loaded.trusted(field))
    {
        Ok(loaded)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Folder-copy settings could not be verified",
        ))
    }
}

pub(crate) fn resolve(
    settings: &FolderCopy,
    recording: bool,
    override_path: Option<&Path>,
    default_folder: impl FnOnce() -> io::Result<PathBuf>,
) -> io::Result<Plan> {
    let mode = settings.mode;
    let destination =
        if mode == FolderCopyMode::Off || recording && mode == FolderCopyMode::Explicit {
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
            {
                return Err(io::Error::other("Folder must be a valid absolute path"));
            }
            Some(mdcap_library::CopyDestination::new(
                folder,
                settings.filename_template.clone(),
            )?)
        };
    Ok(Plan { mode, destination })
}

pub(crate) fn defaults() -> FolderCopy {
    Settings::default().folder_copy
}

pub(crate) const UNCERTAIN: &str =
    "Saved to the library only. Folder-copy settings could not be verified.";
