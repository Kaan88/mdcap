//! Settings shared by the resident and application. This module performs no I/O.

use crate::{
    keytable::{After, KeyTable},
    recording,
    retention::{DAY_MS, Limits},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenshotAfter {
    Annotate,
    Quiet,
    Editor,
}

impl ScreenshotAfter {
    /// Resolve a row's inherited choice before handing a capture to the application.
    pub const fn resolve(self, after: After) -> After {
        match after {
            After::AsSetting => match self {
                Self::Annotate => After::Annotate,
                Self::Quiet => After::Quiet,
                Self::Editor => After::OpenEditor,
            },
            explicit => explicit,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderCopyMode {
    All,
    Explicit,
    Off,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PictureFormat {
    Png,
    Jpeg,
    Webp,
    Avif,
    JpegXl,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Theme {
    System,
    Light,
    Dark,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backdrop {
    Off,
    Mica,
    Acrylic,
}

/// The folder defaults are supplied by the operating system when these paths are `None`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderCopy {
    pub mode: FolderCopyMode,
    pub screenshots_folder: Option<String>,
    pub recordings_folder: Option<String>,
    pub filename_template: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub keys: KeyTable,
    /// The user has requested takeover; actual Windows state must be checked separately.
    pub windows_key_takeover: bool,
    pub screenshot_after: ScreenshotAfter,
    pub folder_copy: FolderCopy,
    pub picture_format: PictureFormat,
    pub recording: recording::Options,
    pub silent_recording_stop: bool,
    pub exclude_pins: bool,
    pub restore_pins: bool,
    pub retention: Limits,
    pub theme: Theme,
    pub backdrop: Backdrop,
    pub start_with_windows: bool,
    pub check_updates_at_start: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            keys: KeyTable::defaults(),
            windows_key_takeover: false,
            screenshot_after: ScreenshotAfter::Annotate,
            folder_copy: FolderCopy {
                mode: FolderCopyMode::All,
                screenshots_folder: None,
                recordings_folder: None,
                filename_template: "{yyyy}-{MM}-{dd} {HH}.{mm}.{ss} {program}".into(),
            },
            picture_format: PictureFormat::Png,
            recording: recording::Options::default(),
            silent_recording_stop: false,
            exclude_pins: true,
            restore_pins: false,
            retention: Limits::new(90, 20_000_000_000, 1, DAY_MS),
            theme: Theme::System,
            backdrop: Backdrop::Acrylic,
            start_with_windows: false,
            check_updates_at_start: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_inherited_after() {
        let settings = Settings::default();
        assert_eq!(settings.keys.len(), 4);
        assert!(settings.keys.check().is_empty());
        assert_eq!(
            settings.screenshot_after.resolve(After::AsSetting),
            After::Annotate
        );
        assert_eq!(
            settings.screenshot_after.resolve(After::Quiet),
            After::Quiet
        );
        assert_eq!(settings.recording, recording::Options::default());
        assert_eq!(settings.retention.max_age_days, 90);
        assert_eq!(settings.retention.unused_age_days, 1);
    }
}
