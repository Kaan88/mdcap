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
    AutoCopy,
}

impl ScreenshotAfter {
    /// Resolve a row's inherited choice before handing a capture to the application.
    pub const fn resolve(self, after: After) -> After {
        match after {
            After::AsSetting => match self {
                Self::Annotate => After::Annotate,
                Self::Quiet => After::Quiet,
                Self::Editor => After::OpenEditor,
                Self::AutoCopy => After::AutoCopy,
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
pub enum PictureEncoding {
    EncoderDefault,
    Lossless,
    Lossy,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingSound {
    Off,
    System,
    /// The application is chosen at recording time; a process identity is never persisted.
    Application,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingQuality {
    High,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingSettings {
    pub codec: recording::Codec,
    pub frame_rate: recording::FrameRate,
    pub constant_frame_rate: bool,
    pub keep_hdr: bool,
    pub cursor: bool,
    pub countdown: bool,
    pub sound: RecordingSound,
    pub quality: RecordingQuality,
}

impl Default for RecordingSettings {
    fn default() -> Self {
        let options = recording::Options::default();
        Self {
            codec: options.codec,
            frame_rate: options.frame_rate,
            constant_frame_rate: options.constant_frame_rate,
            keep_hdr: options.keep_hdr,
            cursor: options.cursor,
            countdown: options.countdown,
            sound: RecordingSound::Off,
            quality: RecordingQuality::High,
        }
    }
}

impl RecordingSettings {
    /// Build picker options, supplying the current process identity for application sound.
    pub fn options(
        &self,
        application: Option<recording::ProcessIdentity>,
    ) -> Option<recording::Options> {
        let sound = match self.sound {
            RecordingSound::Off => recording::Sound::Off,
            RecordingSound::System => recording::Sound::System,
            RecordingSound::Application => recording::Sound::Application(application?),
        };
        Some(recording::Options {
            codec: self.codec,
            frame_rate: self.frame_rate,
            constant_frame_rate: self.constant_frame_rate,
            keep_hdr: self.keep_hdr,
            cursor: self.cursor,
            countdown: self.countdown,
            sound,
        })
    }

    /// Keep the picker's choices without persisting a transient process identity.
    pub fn remember(&mut self, options: &recording::Options) {
        self.codec = options.codec;
        self.frame_rate = options.frame_rate;
        self.constant_frame_rate = options.constant_frame_rate;
        self.keep_hdr = options.keep_hdr;
        self.cursor = options.cursor;
        self.countdown = options.countdown;
        self.sound = match options.sound {
            recording::Sound::Off => RecordingSound::Off,
            recording::Sound::System => RecordingSound::System,
            // Either way the choice was "one application"; which one is never stored.
            recording::Sound::Application(_) | recording::Sound::RegionApplication => {
                RecordingSound::Application
            }
        };
    }
}

/// A named pixel size or aspect ratio for the overlay's numbered shortcuts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preset {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub aspect_ratio: bool,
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
    pub picture_encoding: PictureEncoding,
    /// Encoder quality override, from 0 through 100; `None` uses the encoder default.
    pub picture_quality: Option<u8>,
    pub presets: Vec<Preset>,
    pub recording: RecordingSettings,
    pub silent_recording_stop: bool,
    pub exclude_pins: bool,
    pub restore_pins: bool,
    /// The user has turned the library cleanup on. `false` also stands for "not decided";
    /// what may delete asks the settings store, which tells the two apart.
    pub library_cleanup: bool,
    pub retention: Limits,
    pub theme: Theme,
    pub backdrop: Backdrop,
    pub start_with_windows: bool,
    /// Ask GitHub for a newer release when mdcap starts. `false` also stands for "not decided":
    /// the store tells the two apart, and only a decision makes mdcap use the network.
    pub check_updates_at_start: bool,
}

/// The fields whose value lets mdcap act outside its library: copy files to other folders or
/// change Windows (two registry values, the Run entry), use the network, or delete captures
/// inside it.
///
/// Only an explicit, verified record in the settings file decides them. A reader that finds no
/// such record holds the value of [`Settings::default`], which is the one that does nothing.
pub const SAFETY_FIELDS: [&str; 5] = [
    "folder_copy",
    "windows_key_takeover",
    "start_with_windows",
    "library_cleanup",
    "check_updates_at_start",
];

/// The safety fields a new installation decides. The cleanup is not one of them: it deletes
/// captures for good, so only the user's own choice in Settings turns it on.
pub const FRESH_FIELDS: [&str; 4] = [
    "folder_copy",
    "windows_key_takeover",
    "start_with_windows",
    "check_updates_at_start",
];

/// The limits the user is shown when turning the cleanup on, and the floor under them. They are
/// written with the decision, and without a record for each of the shown ones there is none: a
/// limit that went missing must not become its default.
pub const CLEANUP_LIMITS: [&str; 3] =
    ["retention_days", "retention_bytes", "retention_unused_days"];

impl Default for Settings {
    /// What a reader holds for every field the file does not state. For the fields that act
    /// outside the library or delete from it ([`SAFETY_FIELDS`]) this is the value that does nothing: an
    /// omitted, misspelt or damaged record can never turn a copy or a Windows change on.
    /// The product's defaults for a new installation are [`Settings::fresh_install`].
    fn default() -> Self {
        Self {
            keys: KeyTable::defaults(),
            windows_key_takeover: false,
            screenshot_after: ScreenshotAfter::Annotate,
            folder_copy: FolderCopy {
                mode: FolderCopyMode::Off,
                screenshots_folder: None,
                recordings_folder: None,
                filename_template: "{yyyy}-{MM}-{dd} {HH}.{mm}.{ss} {program}".into(),
            },
            picture_format: PictureFormat::Png,
            picture_encoding: PictureEncoding::EncoderDefault,
            picture_quality: None,
            presets: Vec::new(),
            recording: RecordingSettings::default(),
            silent_recording_stop: false,
            exclude_pins: true,
            restore_pins: false,
            library_cleanup: false,
            // No limit stands until the user chooses one, so a choice of one never brings another.
            retention: Limits::new(0, 0, 1, DAY_MS),
            theme: Theme::System,
            backdrop: Backdrop::Acrylic,
            start_with_windows: false,
            check_updates_at_start: false,
        }
    }
}

impl Settings {
    /// The choices DESIGN.md gives a new installation: the folder copy for every capture, the
    /// Windows capture keys taken, started at sign-in, a look for a newer release at the start.
    /// The settings store writes them into
    /// the file once ([`FRESH_FIELDS`]), when it finds a profile mdcap has never used; nothing
    /// reads them as a fallback. The library cleanup stays undecided.
    pub fn fresh_install() -> Self {
        let unstated = Self::default();
        Self {
            windows_key_takeover: true,
            folder_copy: FolderCopy {
                mode: FolderCopyMode::All,
                ..unstated.folder_copy
            },
            start_with_windows: true,
            check_updates_at_start: true,
            ..unstated
        }
    }

    /// Resolve the inherited screenshot action at dispatch time.
    pub const fn resolve_after(&self, after: After) -> After {
        self.screenshot_after.resolve(after)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_inherited_after() {
        let unstated = Settings::default();
        assert!(!unstated.windows_key_takeover && !unstated.start_with_windows);
        assert_eq!(unstated.folder_copy.mode, FolderCopyMode::Off);
        let settings = Settings::fresh_install();
        assert!(settings.windows_key_takeover);
        assert!(settings.start_with_windows);
        // An upgrade does not start to use the network by itself; a new installation says it does.
        assert!(!unstated.check_updates_at_start && settings.check_updates_at_start);
        assert!(FRESH_FIELDS.contains(&"check_updates_at_start"));
        assert!(SAFETY_FIELDS.contains(&"check_updates_at_start"));
        // Nothing but the user's own choice turns deleting on.
        assert!(!unstated.library_cleanup && !settings.library_cleanup);
        assert!(!FRESH_FIELDS.contains(&"library_cleanup"));
        assert!(SAFETY_FIELDS.contains(&"library_cleanup"));
        assert_eq!(settings.folder_copy.mode, FolderCopyMode::All);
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
        assert_eq!(
            ScreenshotAfter::AutoCopy.resolve(After::AsSetting),
            After::AutoCopy
        );
        assert_eq!(
            ScreenshotAfter::AutoCopy.resolve(After::Annotate),
            After::Annotate
        );
        assert_eq!(settings.recording, RecordingSettings::default());
        assert_eq!(settings.retention.max_age_days, 0);
        assert_eq!(settings.retention.max_bytes, 0);
        assert_eq!(settings.retention.unused_age_days, 1);
    }
}
