//! A capture-time decision carried in recording metadata or a screenshot sidecar.
use std::{
    io,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CopyDestination {
    pub folder: PathBuf,
    pub template: String,
}

impl CopyDestination {
    pub fn new(folder: PathBuf, template: String) -> io::Result<Self> {
        if !folder.is_absolute()
            || folder
                .to_str()
                .is_none_or(|path| path.chars().any(char::is_control))
            || !mdcap_model::names::valid_template(&template)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid folder-copy destination or template",
            ));
        }
        Ok(Self { folder, template })
    }

    pub fn record(&self) -> String {
        // A folder or template containing the separator cannot pass validation.
        format!(
            "folder-copy=copy\t{}\t{}\n",
            self.folder.display(),
            self.template
        )
    }

    pub fn read(directory: &Path) -> io::Result<Option<Self>> {
        let text = std::fs::read_to_string(directory.join("meta.txt"))?;
        let mut lines = text
            .lines()
            .filter_map(|line| line.strip_prefix("folder-copy="));
        match (lines.next(), lines.next()) {
            (None | Some("off"), None) => Ok(None),
            (Some(value), None) => {
                let (folder, template) = value
                    .strip_prefix("copy\t")
                    .and_then(|value| value.split_once('\t'))
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "Invalid folder-copy decision")
                    })?;
                Self::new(PathBuf::from(folder), template.into()).map(Some)
            }
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Duplicate folder-copy decision",
            )),
        }
    }
}

pub fn persist_screenshot_copy(
    stored: &crate::Stored,
    copy: Option<&CopyDestination>,
) -> io::Result<()> {
    let line = copy.map_or_else(|| "folder-copy=off\n".into(), CopyDestination::record);
    crate::write_new(&stored.directory.join("folder-copy.txt"), line.as_bytes())?;
    crate::sync_dir(&stored.directory)
}
