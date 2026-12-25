//! Per-user settings, with field-level recovery and atomic, serialized updates.
//!
//! `settings.txt` uses one `name=value` per line. Percent escapes encode `%`, newlines,
//! and non-ASCII bytes. The store reads a typed view over the original file bytes and keeps
//! the key table in its existing text form in one escaped value. Callers log `Loaded::warnings`.

mod document;

use document::Document;

use mdcap_model::{
    keytable::KeyTable,
    recording::{Codec, FrameRate, Sound},
    retention::Limits,
    settings::{
        Backdrop, CLEANUP_LIMITS, FRESH_FIELDS, FolderCopy, FolderCopyMode, PictureEncoding,
        PictureFormat, Preset, RecordingQuality, RecordingSound, ScreenshotAfter, Settings, Theme,
    },
};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io,
    io::Write,
    path::{Path, PathBuf},
};

const VERSION: u32 = 1;

/// How long a writer waits for another writer. Readers take no lock at all.
const WRITE_WAIT_MS: u32 = 3_000;

/// One reading of the settings.
///
/// `settings` is the typed view: every field the file does not state holds its value from
/// [`Settings::default`]. For the fields that act outside the library or delete from it
/// ([`SAFETY_FIELDS`](mdcap_model::settings::SAFETY_FIELDS))
/// that value is the one that does nothing, and the typed view alone never says whether the
/// user chose it. Code that copies files out of the library, changes Windows or deletes
/// captures asks [`Loaded::takeover`], [`Loaded::start_with_windows`],
/// [`Loaded::folder_copy`], [`Loaded::check_updates_at_start`] or [`Loaded::cleanup`], which answer only from an explicit, valid record in a file that leaves no doubt.
#[derive(Debug)]
pub struct Loaded {
    pub settings: Settings,
    pub warnings: Vec<String>,
    present: bool,
    verified: bool,
    invalid: BTreeSet<&'static str>,
    /// The known names the file gives a record for, valid or not.
    stated: BTreeSet<&'static str>,
    /// Names this version does not know. One of them may be a misspelt known name.
    doubts: Vec<String>,
}

/// The user's decision about the library cleanup, and whether it can be carried out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cleanup {
    /// Turned on, within these limits, by a file that leaves no doubt.
    On(Limits),
    /// Turned off.
    Off,
    /// The file states no decision: nothing is deleted. Holds the reason.
    Undecided(String),
    /// Turned on, but something else in the file is in doubt: nothing is deleted until it is
    /// repaired. Holds what is wrong.
    Doubt(String),
}

/// What an edit was drafted against: the value, presence and validity of every field as one
/// reading showed them. See [`Store::edit`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Baseline {
    present: bool,
    fields: BTreeMap<&'static str, (String, bool, bool)>,
}

impl Baseline {
    /// Whether the reading found a file.
    pub fn present(&self) -> bool {
        self.present
    }

    fn of(loaded: &Loaded) -> Self {
        Self {
            present: loaded.present,
            fields: encode_changes(&loaded.settings, &loaded.settings, &["*"])
                .into_iter()
                .map(|(name, value)| {
                    (
                        name,
                        (
                            value,
                            loaded.stated.contains(name),
                            loaded.invalid.contains(name),
                        ),
                    )
                })
                .collect(),
        }
    }
}

/// Why [`Store::edit`] wrote nothing. The caller keeps its draft in every case.
#[derive(Debug)]
pub enum EditError {
    /// The file the draft was made against is gone. Nothing was created in its place: a new
    /// file holding one field would drop every other choice the user had made.
    Disappeared,
    /// This field was changed by someone else after the draft's baseline was read.
    Changed(&'static str),
    /// The draft was made when there was no settings file, and one was created since (the
    /// installer, the resident's first run, another window). Its choices have not been seen.
    Created,
    Io(io::Error),
}

impl std::fmt::Display for EditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disappeared => f.write_str(
                "The settings file is missing. Nothing was saved and your change is kept here. \
                 Restore the file, or quit and start mdcap again to begin a new one.",
            ),
            Self::Created => f.write_str("Settings were just created; check them and try again."),
            Self::Changed(field) => write!(
                f,
                "{field} was changed somewhere else. Nothing was saved; check the new value \
                 and repeat your change."
            ),
            Self::Io(error) => error.fmt(f),
        }
    }
}

impl From<io::Error> for EditError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<EditError> for io::Error {
    fn from(error: EditError) -> Self {
        match error {
            EditError::Io(error) => error,
            other => io::Error::other(other.to_string()),
        }
    }
}

impl Loaded {
    pub fn present(&self) -> bool {
        self.present
    }
    pub fn trusted(&self, field: &str) -> bool {
        self.verified && !self.invalid.contains(field)
    }

    /// Whether the file states this field, explicitly and validly. An omitted, misspelt,
    /// repeated or damaged record is not a decision, and neither is a missing file.
    pub fn decided(&self, field: &str) -> bool {
        self.verified && self.stated.contains(field) && !self.invalid.contains(field)
    }

    /// Why a safety field is not decided, for the Settings page and the logs.
    pub fn undecided_reason(&self, field: &str) -> Option<String> {
        if self.decided(field) {
            None
        } else if !self.present {
            Some("there is no settings file".into())
        } else if !self.verified {
            Some("the settings file cannot be relied on".into())
        } else if self.invalid.contains(field) {
            Some(format!("{field} is damaged in the settings file"))
        } else {
            Some(format!("{field} is not in the settings file"))
        }
    }

    /// The user's decision about the Windows capture keys; `None` changes nothing in Windows.
    pub fn takeover(&self) -> Option<bool> {
        self.decided("windows_key_takeover")
            .then_some(self.settings.windows_key_takeover)
    }

    /// The user's decision about starting at sign-in; `None` changes nothing in Windows.
    pub fn start_with_windows(&self) -> Option<bool> {
        self.decided("start_with_windows")
            .then_some(self.settings.start_with_windows)
    }

    /// Whether mdcap looks for a newer release when it starts; `None` keeps off the network.
    pub fn check_updates_at_start(&self) -> Option<bool> {
        self.decided("check_updates_at_start")
            .then_some(self.settings.check_updates_at_start)
    }

    /// The user's decision about the library cleanup, the only thing that lets a capture be
    /// deleted without being asked for. Limits alone decide nothing: a file from a version
    /// before this record has them (or not) without the user ever having seen them.
    ///
    /// A decision to clean holds only in a file that leaves no doubt: every line reads, the
    /// version is this one, no name is set twice, no name is unknown (a misspelt limit would
    /// otherwise become its default) and the limits themselves are there.
    pub fn cleanup(&self) -> Cleanup {
        if let Some(reason) = self.undecided_reason("library_cleanup") {
            return Cleanup::Undecided(reason);
        }
        if !self.settings.library_cleanup {
            return Cleanup::Off;
        }
        if let Some(reason) = self.warnings.first().or(self.doubts.first()) {
            return Cleanup::Doubt(reason.clone());
        }
        if let Some(reason) = CLEANUP_LIMITS
            .iter()
            .find_map(|limit| self.undecided_reason(limit))
        {
            return Cleanup::Doubt(reason);
        }
        Cleanup::On(self.settings.retention.at_least_a_day())
    }

    /// The folder-copy settings, only when nothing about them is in doubt: the mode is
    /// decided, the folder and the template read, and a folder the file does not state is
    /// the system's default only when the file holds no unknown name (which might be the
    /// folder's, misspelt). The error says why the capture stays in the library only.
    pub fn folder_copy(&self, recording: bool) -> Result<&FolderCopy, String> {
        if let Some(reason) = self.undecided_reason("folder_copy") {
            return Err(format!("the folder copy is not decided: {reason}"));
        }
        let folder = if recording {
            "recordings_folder"
        } else {
            "screenshots_folder"
        };
        for field in [folder, "filename_template"] {
            if !self.trusted(field) {
                return Err(format!("{field} is damaged in the settings file"));
            }
        }
        if !self.stated.contains(folder)
            && let Some(doubt) = self.doubts.first()
        {
            return Err(format!(
                "{folder} is not in the settings file, which holds an {doubt}"
            ));
        }
        Ok(&self.settings.folder_copy)
    }

    /// Names in the file this version does not know.
    pub fn doubts(&self) -> &[String] {
        &self.doubts
    }

    /// What a draft made from this reading is compared with when it is saved.
    pub fn baseline(&self) -> Baseline {
        Baseline::of(self)
    }

    /// Preserve previously verified values for individual damaged fields.
    pub fn effective(&self, previous: Option<&Settings>) -> Settings {
        let Some(previous) = previous else {
            return if self.verified {
                self.settings.clone()
            } else {
                Settings::default()
            };
        };
        if !self.verified {
            return previous.clone();
        }
        let mut effective = self.settings.clone();
        if self.invalid.is_empty() {
            return effective;
        }
        let invalid: Vec<_> = self.invalid.iter().copied().collect();
        let fields = encode_changes(&effective, previous, &invalid);
        let mut records = String::from("version=1\n");
        for (name, value) in fields {
            records.push_str(&format!("{name}={value}\n"));
        }
        let repaired = decode(&Document::parse(records.as_bytes())).loaded.settings;
        macro_rules! retain {
            ($name:literal, $($member:ident).+) => {
                if self.invalid.contains($name) {
                    effective.$($member).+ = repaired.$($member).+;
                }
            };
        }
        retain!("keys", keys);
        retain!("windows_key_takeover", windows_key_takeover);
        retain!("screenshot_after", screenshot_after);
        retain!("folder_copy", folder_copy.mode);
        retain!("screenshots_folder", folder_copy.screenshots_folder);
        retain!("recordings_folder", folder_copy.recordings_folder);
        retain!("filename_template", folder_copy.filename_template);
        retain!("picture_format", picture_format);
        retain!("picture_encoding", picture_encoding);
        retain!("picture_quality", picture_quality);
        retain!("presets", presets);
        retain!("record_codec", recording.codec);
        retain!("record_rate", recording.frame_rate);
        retain!("record_sound", recording.sound);
        retain!("record_quality", recording.quality);
        retain!("record_pointer", recording.cursor);
        retain!("record_countdown", recording.countdown);
        retain!("record_constant_rate", recording.constant_frame_rate);
        retain!("record_hdr", recording.keep_hdr);
        retain!("silent_recording_stop", silent_recording_stop);
        retain!("exclude_pins", exclude_pins);
        retain!("restore_pins", restore_pins);
        retain!("library_cleanup", library_cleanup);
        retain!("retention_days", retention.max_age_days);
        retain!("retention_bytes", retention.max_bytes);
        retain!("retention_unused_days", retention.unused_age_days);
        retain!("retention_min_age_ms", retention.min_age_ms);
        retain!("theme", theme);
        retain!("backdrop", backdrop);
        retain!("start_with_windows", start_with_windows);
        retain!("check_updates_at_start", check_updates_at_start);
        effective
    }
}

/// Empty paths select the known folder. A relative or malformed path is never a destination.
pub fn folder_override(value: String) -> Option<Option<String>> {
    if value.is_empty() {
        return Some(None);
    }
    let path = Path::new(&value);
    (path.is_absolute()
        && !value.chars().any(char::is_control)
        && !value.contains(['*', '"', '<', '>', '|'])
        && (!value.contains('?') || value.starts_with(r"\\?\") && !value[4..].contains('?')))
    .then_some(Some(value))
}

const PICKER_IMPORTED: &str = "legacy_record_choices_imported";
const PICKER_MARKERS: &[&str] = &[
    PICKER_IMPORTED,
    "legacy_edited_rate",
    "legacy_edited_cursor",
    "legacy_edited_countdown",
    "legacy_edited_sound",
];

struct View {
    loaded: Loaded,
    version: Result<u32, String>,
    invalid: BTreeSet<&'static str>,
}

struct Snapshot {
    original: FileRevision,
    sources: Vec<FileRevision>,
    document: Document,
    view: View,
    /// Recording fields whose shown value comes from the picker's legacy file and is not in
    /// the settings file yet.
    legacy: Vec<&'static str>,
}

impl Snapshot {
    fn read_source(&mut self, path: PathBuf) -> io::Result<Option<&[u8]>> {
        self.sources.push(FileRevision::read(path)?);
        Ok(self
            .sources
            .last()
            .and_then(|source| source.bytes.as_deref()))
    }

    fn has(&self, name: &str) -> bool {
        self.document
            .records()
            .iter()
            .any(|record| Document::name(record) == Some(name.as_bytes()))
    }

    fn replace(&mut self, name: &str, value: &str) -> io::Result<()> {
        self.document
            .replace(name.as_bytes(), value.as_bytes())
            .map_err(|reason| {
                io::Error::new(io::ErrorKind::InvalidData, format!("{name}: {reason}"))
            })
    }

    /// The limits that a save which turns the cleanup on writes beside those it changes: each
    /// one the file leaves out. "No limit" is what a reader holds for a missing record too, so
    /// nothing else would put it in the file, and a decision without a record for each limit
    /// is in doubt. A damaged one is left as it is: the decision stays in doubt until the user
    /// has seen that limit.
    fn unstated_limits(&self, settings: &Settings) -> Vec<&'static str> {
        let loaded = &self.view.loaded;
        CLEANUP_LIMITS
            .into_iter()
            .filter(|_| self.turns_cleanup_on(settings))
            .filter(|limit| !loaded.stated.contains(limit) && !loaded.invalid.contains(limit))
            .collect()
    }

    fn turns_cleanup_on(&self, settings: &Settings) -> bool {
        settings.library_cleanup && !self.view.loaded.settings.library_cleanup
    }

    fn apply(&mut self, settings: &Settings, explicit: &[&str]) -> io::Result<()> {
        let with_limits: Vec<&str> = explicit
            .iter()
            .copied()
            .chain(self.unstated_limits(settings))
            .collect();
        let explicit = &with_limits[..];
        let mut changes = encode_changes(&self.view.loaded.settings, settings, explicit);
        // A recording edit was validated against values the legacy picker file supplies.
        // They are written with it, so the file never states a combination only the legacy
        // file made valid.
        let with_legacy: Vec<&str>;
        let mut explicit = explicit;
        if !self.legacy.is_empty() && changes.keys().any(|name| name.starts_with("record_")) {
            with_legacy = explicit
                .iter()
                .copied()
                .chain(self.legacy.iter().copied())
                .collect();
            explicit = &with_legacy;
            changes = encode_changes(&self.view.loaded.settings, settings, explicit);
            self.replace(PICKER_IMPORTED, "true")?;
        }
        for name in explicit {
            if !changes.contains_key(name) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unknown settings field {name}"),
                ));
            }
        }
        for name in changes.keys() {
            if self.view.invalid.contains(name) && !explicit.contains(name) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "{name}: existing value is invalid; use an explicit reset to replace it"
                    ),
                ));
            }
        }
        validate_edits(settings, &changes)?;
        for (name, value) in changes {
            let value = if name == "keys" && !explicit.contains(&"keys") {
                self.document
                    .records()
                    .iter()
                    .find(|line| Document::name(line) == Some(b"keys"))
                    .and_then(|line| unescape_bytes(Document::value(line, name.len())))
                    .map_or(value, |raw| {
                        rewrite_key_rows(&raw, &self.view.loaded.settings.keys, &settings.keys)
                    })
            } else {
                value
            };
            self.replace(name, &value)?;
        }
        Ok(())
    }
}

thread_local! {
    static ACTIVE_WRITES: RefCell<BTreeSet<String>> = const { RefCell::new(BTreeSet::new()) };
}
struct WriteGuard(String);
impl WriteGuard {
    fn enter(identity: &str) -> io::Result<Self> {
        if !ACTIVE_WRITES.with(|active| active.borrow_mut().insert(identity.to_owned())) {
            return Err(io::Error::other(
                "nested mutation of the same settings store",
            ));
        }
        Ok(Self(identity.to_owned()))
    }
}
impl Drop for WriteGuard {
    fn drop(&mut self) {
        ACTIVE_WRITES.with(|active| active.borrow_mut().remove(&self.0));
    }
}

/// One name for the directory in every process, whether or not it exists yet: the nearest
/// existing ancestor resolved by the system, then the components below it.
fn store_identity(dir: &Path) -> io::Result<String> {
    let dir = std::path::absolute(dir)?;
    let mut below = Vec::new();
    let mut at = dir.as_path();
    loop {
        match fs::canonicalize(at) {
            Ok(mut resolved) => {
                resolved.extend(below.iter().rev());
                return Ok(resolved.to_string_lossy().to_lowercase());
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let (Some(name), Some(parent)) = (at.file_name(), at.parent()) else {
                    return Err(error);
                };
                below.push(name.to_owned());
                at = parent;
            }
            Err(error) => return Err(error),
        }
    }
}

fn read_optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

struct FileRevision {
    path: PathBuf,
    bytes: Option<Vec<u8>>,
    hash: Option<u64>,
}

impl FileRevision {
    fn read(path: PathBuf) -> io::Result<Self> {
        let bytes = read_optional(&path)?;
        let hash = bytes.as_deref().map(content_hash);
        Ok(Self { path, bytes, hash })
    }

    fn verify(&self) -> io::Result<()> {
        let current = read_optional(&self.path)?;
        if current.as_deref().map(content_hash) != self.hash || current != self.bytes {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!(
                    "{} changed during the settings update; retry the edit",
                    self.path.display()
                ),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
    /// The library whose legacy picker file supplies recording choices not imported yet.
    library: Option<PathBuf>,
    /// A named run keeps everything, the folder copies too, inside its own library, and
    /// changes nothing in Windows. Only such a store has defaults for a missing file.
    contained: bool,
}

/// What a contained store without a file stands for, as the records a first write puts in
/// the file: the folder copy on (it goes to the library's own `exports`), Windows untouched.
const CONTAINED_SEED: &[u8] =
    b"version=1\nfolder_copy=all\nwindows_key_takeover=false\nstart_with_windows=false\n";

impl Store {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            library: None,
            contained: false,
        }
    }

    /// Show and edit the recording choices of this library's legacy picker file until they
    /// are imported.
    pub fn with_library(mut self, library: impl Into<PathBuf>) -> Self {
        self.library = Some(library.into());
        self
    }
    /// `%APPDATA%\mdcap`, shared with the existing key table.
    pub fn per_user() -> io::Result<Self> {
        std::env::var_os("APPDATA")
            .map(|p| Self::new(PathBuf::from(p).join("mdcap")))
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "APPDATA is not set"))
    }
    /// Named runs keep settings in their own library.
    pub fn for_run(library: Option<&Path>, instance: Option<&str>) -> io::Result<Self> {
        match (library, instance) {
            (Some(root), Some(_)) => Ok(Self {
                dir: root.join("settings"),
                library: Some(root.to_owned()),
                contained: true,
            }),
            (None, Some(_)) => Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Named settings require a library",
            )),
            (Some(root), None) => Self::per_user().map(|store| store.with_library(root)),
            (None, None) => Self::per_user(),
        }
    }

    /// Whether this store's effects stay inside its own library (a named run).
    pub fn contained(&self) -> bool {
        self.contained
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join("settings.txt")
    }
    /// Read settings without creating files or migrating on disk.
    ///
    /// A reader takes no lock and so never waits for a writer, a suspended one included:
    /// writers replace the file whole, so every read is of one revision.
    pub fn load(&self) -> io::Result<Loaded> {
        Ok(self.read_snapshot()?.view.loaded)
    }

    /// Give a profile mdcap has never used the choices of a new installation, by writing
    /// them into a new settings file: the only place a default for a safety field comes
    /// from. Nothing is written, and nothing is decided, when a settings file or a legacy
    /// key table exists or the caller found any earlier mdcap state (`prior_state`: a
    /// library, a takeover backup, an old Run entry). `start_with_windows` is the
    /// installer's answer when there is one. Returns whether the file was created.
    pub fn initialize_fresh_install(
        &self,
        prior_state: bool,
        start_with_windows: Option<bool>,
    ) -> io::Result<bool> {
        if prior_state || self.contained {
            return Ok(false);
        }
        let identity = store_identity(&self.dir)?;
        let _active = WriteGuard::enter(&identity)?;
        let _lock = platform::Lock::acquire(&identity, WRITE_WAIT_MS)?;
        let original = FileRevision::read(self.path())?;
        let keys = FileRevision::read(self.dir.join("keys.txt"))?;
        if original.bytes.is_some() || keys.bytes.is_some() {
            return Ok(false);
        }
        let fresh = Settings::fresh_install();
        let mut chosen = fresh.clone();
        if let Some(start) = start_with_windows {
            chosen.start_with_windows = start;
        }
        let mut document = Document::parse(b"version=1\n");
        for (name, value) in encode_changes(&chosen, &chosen, &FRESH_FIELDS) {
            document
                .replace(name.as_bytes(), value.as_bytes())
                .map_err(io::Error::other)?;
        }
        fs::create_dir_all(&self.dir)?;
        atomic_write(&original, &[keys], &document.bytes())?;
        Ok(true)
    }

    /// Save a draft made from the reading `base`, or leave the file as it is.
    ///
    /// Under the store's lock the edit runs on the settings as they are now, including the
    /// legacy picker choices the page shows. It is saved only if the file the draft was made
    /// against still exists and every field it changes, with the `explicit` ones, still has
    /// the baseline's value: an edit never overwrites a change it has not seen, and never
    /// creates a new file in place of one that disappeared.
    pub fn edit(
        &self,
        base: &Baseline,
        explicit: &[&'static str],
        edit: impl FnOnce(&mut Settings) -> io::Result<()>,
    ) -> Result<Loaded, EditError> {
        self.transaction(|snapshot| {
            if base.present && snapshot.original.bytes.is_none() {
                return Err(EditError::Disappeared);
            }
            // Fields a new file leaves out read as defaults in both readings, so the field
            // check below would let the draft land on choices it never saw.
            if !base.present && snapshot.original.bytes.is_some() {
                return Err(EditError::Created);
            }
            let before = snapshot.view.loaded.settings.clone();
            let mut settings = before.clone();
            edit(&mut settings)?;
            let now = Baseline::of(&snapshot.view.loaded);
            let mut seen = explicit.to_vec();
            if snapshot.turns_cleanup_on(&settings) {
                // The decision is one for all of the limits, so each has to be the one seen.
                seen.extend(CLEANUP_LIMITS);
            }
            for name in encode_changes(&before, &settings, &seen).into_keys() {
                if base.fields.get(name) != now.fields.get(name) {
                    return Err(EditError::Changed(name));
                }
            }
            snapshot.apply(&settings, explicit)?;
            Ok(true)
        })
    }

    /// The decision for the library cleaner, read without the store's lock: a reader never
    /// makes another role wait, and writers replace the file whole, so the read is of one
    /// revision. See [`Loaded::cleanup`].
    pub fn cleanup(&self) -> io::Result<Cleanup> {
        Ok(self.read_snapshot()?.view.loaded.cleanup())
    }

    /// Load and pass every recovery warning to the caller's log.
    pub fn load_logged(&self, mut log: impl FnMut(&str)) -> io::Result<Settings> {
        let loaded = self.load()?;
        for warning in &loaded.warnings {
            log(warning);
        }
        Ok(loaded.settings)
    }

    /// Resolve legacy picker preferences without writing the settings or marker.
    pub fn load_recording_choices(&self, library: &Path) -> io::Result<Loaded> {
        self.clone().with_library(library).load()
    }

    /// Import valid choices from the picker's legacy file once.
    pub fn import_recording_choices_once(&self, library: &Path) -> io::Result<Loaded> {
        self.mutate(|snapshot| {
            if snapshot.has(PICKER_IMPORTED) {
                return Ok(());
            }
            let (settings, fields) = legacy_choices(snapshot, library)?;
            snapshot.apply(&settings, &fields)?;
            snapshot.replace(PICKER_IMPORTED, "true")
        })
    }

    /// Read, edit and commit under one interprocess lock.
    pub fn update(&self, edit: impl FnOnce(&mut Settings)) -> io::Result<Loaded> {
        self.update_resetting(&[], edit)
    }

    /// Commit a validated edit or leave the original bytes in place on error.
    pub fn try_update(
        &self,
        edit: impl FnOnce(&mut Settings) -> io::Result<()>,
    ) -> io::Result<Loaded> {
        self.mutate_when(|snapshot| {
            let mut settings = snapshot.view.loaded.settings.clone();
            edit(&mut settings)?;
            if settings == snapshot.view.loaded.settings {
                return Ok(false);
            }
            snapshot.apply(&settings, &[])?;
            Ok(true)
        })
    }

    /// Commit an explicit edit to one field, including replacing a damaged value
    /// or masking a legacy value with its current schema default.
    pub fn try_update_setting(
        &self,
        field: &str,
        edit: impl FnOnce(&mut Settings) -> io::Result<()>,
    ) -> io::Result<Loaded> {
        self.mutate(|snapshot| {
            let mut settings = snapshot.view.loaded.settings.clone();
            edit(&mut settings)?;
            snapshot.apply(&settings, &[field])
        })
    }

    /// Persist the named fields even if their typed values remain the same.
    /// An explicit reset also authorizes replacing an invalid raw value.
    pub fn update_resetting(
        &self,
        reset: &[&str],
        edit: impl FnOnce(&mut Settings),
    ) -> io::Result<Loaded> {
        self.mutate(|snapshot| {
            let mut settings = snapshot.view.loaded.settings.clone();
            edit(&mut settings);
            snapshot.apply(&settings, reset)
        })
    }

    fn mutate(&self, edit: impl FnOnce(&mut Snapshot) -> io::Result<()>) -> io::Result<Loaded> {
        self.mutate_when(|snapshot| {
            edit(snapshot)?;
            Ok(true)
        })
    }

    fn mutate_when(
        &self,
        edit: impl FnOnce(&mut Snapshot) -> io::Result<bool>,
    ) -> io::Result<Loaded> {
        self.transaction(|snapshot| Ok(edit(snapshot)?))
            .map_err(io::Error::from)
    }

    /// Read, edit and replace the file under the interprocess writers' lock, waiting for
    /// another writer only for a bounded time.
    fn transaction(
        &self,
        edit: impl FnOnce(&mut Snapshot) -> Result<bool, EditError>,
    ) -> Result<Loaded, EditError> {
        let identity = store_identity(&self.dir)?;
        let _active = WriteGuard::enter(&identity)?;
        let _lock = platform::Lock::acquire(&identity, WRITE_WAIT_MS)?;
        let mut snapshot = self.read_snapshot()?;
        let version = snapshot.view.version.as_ref().copied().map_err(|reason| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("settings are read-only: {reason}"),
            )
        })?;
        if !edit(&mut snapshot)? {
            return Ok(snapshot.view.loaded);
        }
        if version < VERSION {
            snapshot.replace("version", &VERSION.to_string())?;
        }
        let bytes = snapshot.document.bytes();
        if snapshot.original.bytes.as_deref() != Some(&bytes) {
            fs::create_dir_all(&self.dir)?;
            atomic_write(&snapshot.original, &snapshot.sources, &bytes)?;
        }
        let mut loaded = decode(&snapshot.document).loaded;
        loaded.present = true;
        if version < VERSION {
            loaded
                .warnings
                .push("migrated settings schema version 0 to 1".into());
        }
        Ok(loaded)
    }

    fn read_snapshot(&self) -> io::Result<Snapshot> {
        let original = FileRevision::read(self.path())?;
        // A missing file states nothing, so nothing is decided; only a contained store has
        // defaults for it, and a first write puts them in the file as explicit records.
        let absent: &[u8] = if self.contained {
            CONTAINED_SEED
        } else {
            b"version=1\n"
        };
        let document = Document::parse(original.bytes.as_deref().unwrap_or(absent));
        let view = decode(&document);
        let mut snapshot = Snapshot {
            original,
            sources: Vec::new(),
            document,
            view,
            legacy: Vec::new(),
        };
        if (snapshot.original.bytes.is_none() || snapshot.view.version == Ok(0))
            && !snapshot.has("keys")
            && let Some(bytes) = snapshot.read_source(self.dir.join("keys.txt"))?
        {
            let encoded = escape_bytes(bytes);
            snapshot.replace("keys", &encoded)?;
            snapshot.view = decode(&snapshot.document);
        }
        snapshot.view.loaded.present = snapshot.original.bytes.is_some();
        if let Some(library) = &self.library
            && snapshot.view.loaded.verified
            && !snapshot.has(PICKER_IMPORTED)
        {
            let (settings, fields) = legacy_choices(&mut snapshot, library)?;
            snapshot.view.loaded.settings = settings;
            snapshot.legacy = fields;
        }
        Ok(snapshot)
    }

    /// An OS directory-change handle, suitable for an existing Windows wait loop.
    pub fn watch(&self) -> io::Result<Watcher> {
        platform::watch(&self.dir)
    }

    /// Start the blocking load on a worker. Its thread handle can join the resident wait set.
    pub fn begin_reload(&self) -> io::Result<Reload> {
        let store = self.clone();
        Ok(Reload(
            std::thread::Builder::new()
                .name("settings-reload".into())
                .spawn(move || store.load())?,
        ))
    }

    /// Subscribe before starting the initial snapshot, closing the notification gap.
    pub fn subscribe(&self) -> io::Result<(Watcher, Reload)> {
        self.subscribe_inner(|| {})
    }
    fn subscribe_inner(&self, between: impl FnOnce()) -> io::Result<(Watcher, Reload)> {
        let watcher = self.watch()?;
        between();
        Ok((watcher, self.begin_reload()?))
    }
}

/// A load in progress. Wait for the thread handle before calling `finish` on the message thread.
pub struct Reload(std::thread::JoinHandle<io::Result<Loaded>>);
impl Reload {
    #[cfg(windows)]
    pub fn raw_handle(&self) -> isize {
        use std::os::windows::io::AsRawHandle;
        self.0.as_raw_handle() as isize
    }
    pub fn is_finished(&self) -> bool {
        self.0.is_finished()
    }
    pub fn finish(self) -> io::Result<Loaded> {
        self.0
            .join()
            .map_err(|_| io::Error::other("settings reload worker panicked"))?
    }
}

fn legacy_choices(
    snapshot: &mut Snapshot,
    library: &Path,
) -> io::Result<(Settings, Vec<&'static str>)> {
    if let Some(bytes) = snapshot.read_source(library.join("record-choices.txt"))? {
        let old = mdcap_model::picker::saved_choices_from_text(&String::from_utf8_lossy(bytes));
        let mut settings = snapshot.view.loaded.settings.clone();
        let mut explicit = Vec::new();
        macro_rules! import {
            ($name:literal, $marker:literal, $member:ident, $value:expr) => {
                if let Some(value) = $value
                    && !snapshot.has($name)
                    && !snapshot.has($marker)
                {
                    settings.recording.$member = value;
                    explicit.push($name);
                }
            };
        }
        if let Some(codec) = old.codec
            && !snapshot.has("record_codec")
        {
            settings.recording.codec = codec;
            explicit.push("record_codec");
        }
        if let Some(keep_hdr) = old.keep_hdr
            && !snapshot.has("record_hdr")
        {
            settings.recording.keep_hdr = keep_hdr;
            explicit.push("record_hdr");
        }
        import!(
            "record_rate",
            "legacy_edited_rate",
            frame_rate,
            old.frame_rate
        );
        import!("record_pointer", "legacy_edited_cursor", cursor, old.cursor);
        import!(
            "record_countdown",
            "legacy_edited_countdown",
            countdown,
            old.countdown
        );
        import!(
            "record_sound",
            "legacy_edited_sound",
            sound,
            old.sound.map(|sound| {
                if sound == Sound::System {
                    RecordingSound::System
                } else {
                    RecordingSound::Off
                }
            })
        );
        return Ok((settings, explicit));
    }
    Ok((snapshot.view.loaded.settings.clone(), Vec::new()))
}

fn escape(s: &str) -> String {
    escape_bytes(s.as_bytes())
}

fn escape_bytes(bytes: &[u8]) -> String {
    let mut out = String::new();
    for &b in bytes {
        if (0x20..=0x7e).contains(&b) && b != b'%' {
            out.push(char::from(b));
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}
fn unescape(s: &str) -> Option<String> {
    String::from_utf8(unescape_bytes(s.as_bytes())?).ok()
}

fn unescape_bytes(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(out)
}

fn rewrite_key_rows(raw: &[u8], previous: &KeyTable, next: &KeyTable) -> String {
    let previous = previous.rows();
    let next = next.rows();
    let prefix = previous
        .iter()
        .zip(next)
        .take_while(|(a, b)| a == b)
        .count();
    let suffix = previous[prefix..]
        .iter()
        .rev()
        .zip(next[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let old_end = previous.len() - suffix;
    let replacements = &next[prefix..next.len() - suffix];
    let mut result = Vec::with_capacity(raw.len());
    let mut row = 0;
    let mut written = 0;
    for line in raw.split_inclusive(|byte| *byte == b'\n') {
        let content = Document::content(line);
        let split = content
            .iter()
            .position(|byte| *byte == b'#')
            .unwrap_or(content.len());
        let binding = &content[..split];
        if !std::str::from_utf8(binding)
            .is_ok_and(|text| mdcap_model::keytable::Row::parse(text.trim()).is_ok())
        {
            result.extend(line);
            continue;
        }
        if row == old_end {
            for replacement in &replacements[written..] {
                result.extend(replacement.to_text().bytes().chain(*b"\n"));
            }
            written = replacements.len();
        }
        if (prefix..old_end).contains(&row) {
            if let Some(replacement) = replacements.get(written) {
                let begin = binding
                    .iter()
                    .position(|byte| !byte.is_ascii_whitespace())
                    .unwrap_or(split);
                let end = binding
                    .iter()
                    .rposition(|byte| !byte.is_ascii_whitespace())
                    .map_or(split, |pos| pos + 1);
                result.extend(&line[..begin]);
                result.extend(replacement.to_text().bytes());
                result.extend(&line[end..]);
                written += 1;
            }
        } else {
            result.extend(line);
        }
        row += 1;
    }
    for replacement in &replacements[written..] {
        if !result.is_empty() && !result.ends_with(b"\n") {
            result.push(b'\n');
        }
        result.extend(replacement.to_text().bytes().chain(*b"\n"));
    }
    escape_bytes(&result)
}

/// The table, and whether the text held bytes the table cannot represent (invalid UTF-8).
fn parse_keys(bytes: &[u8], warnings: &mut Vec<String>) -> (KeyTable, bool) {
    let lossy = std::str::from_utf8(bytes).is_err();
    let parsed = match std::str::from_utf8(bytes) {
        Ok(text) => KeyTable::parse(text),
        Err(_) => {
            let mut readable = String::new();
            for (index, row) in bytes.split_inclusive(|b| *b == b'\n').enumerate() {
                if let Ok(text) = std::str::from_utf8(row) {
                    readable.push_str(text);
                    continue;
                }
                // The document retains the unmodified payload. Feed only readable bindings
                // to the text parser, with blank placeholders to preserve diagnostic line numbers.
                let binding = row.split(|b| *b == b'#').next().unwrap_or(row);
                let reason = match std::str::from_utf8(binding) {
                    Ok(text) => {
                        readable.push_str(text);
                        "invalid UTF-8 in comment"
                    }
                    Err(_) => "binding skipped due to invalid UTF-8",
                };
                warnings.push(format!(
                    "keys: line {}: {reason}; original bytes retained",
                    index + 1
                ));
                readable.push('\n');
            }
            KeyTable::parse(&readable)
        }
    };
    warnings.extend(parsed.errors.iter().map(|error| format!("keys: {error}")));
    (parsed.table, lossy)
}

fn validate_edits(s: &Settings, changes: &BTreeMap<&str, String>) -> io::Result<()> {
    for name in changes.keys() {
        let invalid = match *name {
            "filename_template" => {
                !mdcap_model::names::valid_template(&s.folder_copy.filename_template)
            }
            "screenshots_folder" => s
                .folder_copy
                .screenshots_folder
                .as_ref()
                .is_some_and(|path| folder_override(path.clone()).flatten().is_none()),
            "recordings_folder" => s
                .folder_copy
                .recordings_folder
                .as_ref()
                .is_some_and(|path| folder_override(path.clone()).flatten().is_none()),
            "picture_quality" => s.picture_quality.is_some_and(|q| q > 100),
            "presets" => s.presets.iter().any(|p| !valid_preset(p)),
            "keys" => {
                for row in s.keys.rows() {
                    let text = row.to_text();
                    let parsed = KeyTable::parse(&text);
                    if !parsed.errors.is_empty() || parsed.table.rows() != std::slice::from_ref(row)
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!("hotkey row cannot round-trip: {text}"),
                        ));
                    }
                }
                false
            }
            _ => false,
        };
        if invalid {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{name}: invalid value"),
            ));
        }
    }
    Ok(())
}

fn encode_presets(presets: &[Preset]) -> String {
    presets
        .iter()
        .map(|p| {
            format!(
                "{}\t{}\t{}\t{}",
                escape(&p.name),
                p.width,
                p.height,
                p.aspect_ratio
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn encode_changes(
    before: &Settings,
    s: &Settings,
    explicit: &[&str],
) -> BTreeMap<&'static str, String> {
    let mut fields = BTreeMap::new();
    let all = explicit.contains(&"*");
    macro_rules! put {
        ($name:literal, $($member:ident).+, $value:expr) => {
            if before.$($member).+ != s.$($member).+ || explicit.contains(&$name) || all {
                fields.insert($name, escape(&$value.to_string()));
            }
        };
    }
    put!("keys", keys, s.keys.to_text());
    put!(
        "windows_key_takeover",
        windows_key_takeover,
        s.windows_key_takeover
    );
    put!(
        "screenshot_after",
        screenshot_after,
        match s.screenshot_after {
            ScreenshotAfter::Annotate => "annotate",
            ScreenshotAfter::Quiet => "quiet",
            ScreenshotAfter::Editor => "editor",
            ScreenshotAfter::AutoCopy => "auto-copy",
        }
    );
    put!(
        "folder_copy",
        folder_copy.mode,
        match s.folder_copy.mode {
            FolderCopyMode::All => "all",
            FolderCopyMode::Explicit => "explicit",
            FolderCopyMode::Off => "off",
        }
    );
    put!(
        "screenshots_folder",
        folder_copy.screenshots_folder,
        s.folder_copy.screenshots_folder.as_deref().unwrap_or("")
    );
    put!(
        "recordings_folder",
        folder_copy.recordings_folder,
        s.folder_copy.recordings_folder.as_deref().unwrap_or("")
    );
    put!(
        "filename_template",
        folder_copy.filename_template,
        s.folder_copy.filename_template
    );
    put!(
        "picture_format",
        picture_format,
        match s.picture_format {
            PictureFormat::Png => "png",
            PictureFormat::Jpeg => "jpeg",
            PictureFormat::Webp => "webp",
            PictureFormat::Avif => "avif",
            PictureFormat::JpegXl => "jpeg-xl",
        }
    );
    put!(
        "picture_encoding",
        picture_encoding,
        match s.picture_encoding {
            PictureEncoding::EncoderDefault => "default",
            PictureEncoding::Lossless => "lossless",
            PictureEncoding::Lossy => "lossy",
        }
    );
    put!(
        "picture_quality",
        picture_quality,
        s.picture_quality.map(|v| v.to_string()).unwrap_or_default()
    );
    put!("presets", presets, encode_presets(&s.presets));
    put!(
        "record_codec",
        recording.codec,
        match s.recording.codec {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
            Codec::Av1 => "av1",
        }
    );
    put!(
        "record_rate",
        recording.frame_rate,
        match s.recording.frame_rate {
            FrameRate::Fps30 => "30",
            FrameRate::Fps60 => "60",
            FrameRate::Fps120 => "120",
            FrameRate::Display => "display",
        }
    );
    put!(
        "record_sound",
        recording.sound,
        match s.recording.sound {
            RecordingSound::Off => "off",
            RecordingSound::System => "system",
            RecordingSound::Application => "application",
        }
    );
    put!(
        "record_quality",
        recording.quality,
        match s.recording.quality {
            RecordingQuality::High => "high",
        }
    );
    put!("record_pointer", recording.cursor, s.recording.cursor);
    put!(
        "record_countdown",
        recording.countdown,
        s.recording.countdown
    );
    put!(
        "record_constant_rate",
        recording.constant_frame_rate,
        s.recording.constant_frame_rate
    );
    put!("record_hdr", recording.keep_hdr, s.recording.keep_hdr);
    put!(
        "silent_recording_stop",
        silent_recording_stop,
        s.silent_recording_stop
    );
    put!("exclude_pins", exclude_pins, s.exclude_pins);
    put!("restore_pins", restore_pins, s.restore_pins);
    put!("library_cleanup", library_cleanup, s.library_cleanup);
    put!(
        "retention_days",
        retention.max_age_days,
        s.retention.max_age_days
    );
    put!(
        "retention_bytes",
        retention.max_bytes,
        s.retention.max_bytes
    );
    put!(
        "retention_unused_days",
        retention.unused_age_days,
        s.retention.unused_age_days
    );
    put!(
        "retention_min_age_ms",
        retention.min_age_ms,
        s.retention.min_age_ms
    );
    put!(
        "theme",
        theme,
        match s.theme {
            Theme::System => "system",
            Theme::Light => "light",
            Theme::Dark => "dark",
        }
    );
    put!(
        "backdrop",
        backdrop,
        match s.backdrop {
            Backdrop::Off => "off",
            Backdrop::Mica => "mica",
            Backdrop::Acrylic => "acrylic",
        }
    );
    put!(
        "start_with_windows",
        start_with_windows,
        s.start_with_windows
    );
    put!(
        "check_updates_at_start",
        check_updates_at_start,
        s.check_updates_at_start
    );
    fields
}

fn decode(document: &Document) -> View {
    let mut values = BTreeMap::new();
    let mut warnings = Vec::new();
    let mut malformed_record = false;
    let mut doubts = Vec::new();
    let mut duplicates = BTreeSet::new();
    for (index, record) in document.records().iter().enumerate() {
        let content = Document::content(record);
        if Document::is_comment_or_blank(content) {
            continue;
        }
        if std::str::from_utf8(content).is_err() {
            warnings.push(format!("line {}: invalid UTF-8", index + 1));
        }
        match Document::name(record) {
            Some(name) => {
                if let Ok(name) = std::str::from_utf8(name) {
                    if values
                        .insert(name, Document::value(record, name.len()))
                        .is_some()
                    {
                        duplicates.insert(name);
                    }
                } else {
                    malformed_record = true;
                }
            }
            None => {
                malformed_record = true;
                warnings.push(format!("line {}: expected name=value", index + 1));
            }
        }
    }
    let mut known = PICKER_MARKERS.to_vec();
    known.push("keys");
    let mut s = Settings::default();
    let mut invalid = BTreeSet::new();
    if let Some(raw) = values.get("keys") {
        if let Some(bytes) = unescape_bytes(raw) {
            // A bad row (a typo, or a `delay:` out of bounds) is reported
            // and not registered, like in 0.4.0; the table's good rows still count. Bytes the
            // table cannot hold (invalid UTF-8) make the field invalid, so no edit replaces
            // them, and so does a value that cannot be read at all.
            let (keys, lossy) = parse_keys(&bytes, &mut warnings);
            s.keys = keys;
            if lossy {
                invalid.insert("keys");
            }
        } else {
            invalid.insert("keys");
            warnings.push("keys: invalid value; using default".into());
        }
    }
    macro_rules! field {
        ($name:literal, $parse:expr, $target:expr) => {
            known.push($name);
            if let Some(raw) = values.get($name) {
                let parsed = std::str::from_utf8(raw)
                    .ok()
                    .and_then(unescape)
                    .and_then($parse);
                if let Some(value) = parsed {
                    $target = value;
                } else {
                    invalid.insert($name);
                    warnings.push(format!("{}: invalid value; using default", $name));
                }
            }
        };
    }
    macro_rules! boolean {
        ($name:literal, $target:expr) => {
            field!($name, |v: String| v.parse::<bool>().ok(), $target);
        };
    }
    macro_rules! number {
        ($name:literal, $target:expr, $ty:ty) => {
            field!($name, |v: String| v.parse::<$ty>().ok(), $target);
        };
    }
    boolean!("windows_key_takeover", s.windows_key_takeover);
    field!(
        "screenshot_after",
        |v: String| match v.as_str() {
            "annotate" => Some(ScreenshotAfter::Annotate),
            "quiet" => Some(ScreenshotAfter::Quiet),
            "editor" => Some(ScreenshotAfter::Editor),
            "auto-copy" => Some(ScreenshotAfter::AutoCopy),
            _ => None,
        },
        s.screenshot_after
    );
    field!(
        "folder_copy",
        |v: String| match v.as_str() {
            "all" => Some(FolderCopyMode::All),
            "explicit" => Some(FolderCopyMode::Explicit),
            "off" => Some(FolderCopyMode::Off),
            _ => None,
        },
        s.folder_copy.mode
    );
    field!(
        "screenshots_folder",
        folder_override,
        s.folder_copy.screenshots_folder
    );
    field!(
        "recordings_folder",
        folder_override,
        s.folder_copy.recordings_folder
    );
    field!(
        "filename_template",
        |v: String| mdcap_model::names::valid_template(&v).then_some(v),
        s.folder_copy.filename_template
    );
    field!(
        "picture_format",
        |v: String| match v.as_str() {
            "png" => Some(PictureFormat::Png),
            "jpeg" => Some(PictureFormat::Jpeg),
            "webp" => Some(PictureFormat::Webp),
            "avif" => Some(PictureFormat::Avif),
            "jpeg-xl" => Some(PictureFormat::JpegXl),
            _ => None,
        },
        s.picture_format
    );
    field!(
        "picture_encoding",
        |v: String| match v.as_str() {
            "default" => Some(PictureEncoding::EncoderDefault),
            "lossless" => Some(PictureEncoding::Lossless),
            "lossy" => Some(PictureEncoding::Lossy),
            _ => None,
        },
        s.picture_encoding
    );
    field!(
        "picture_quality",
        |v: String| if v.is_empty() {
            Some(None)
        } else {
            v.parse::<u8>().ok().filter(|n| *n <= 100).map(Some)
        },
        s.picture_quality
    );
    field!("presets", parse_presets, s.presets);
    field!(
        "record_codec",
        |v: String| match v.as_str() {
            "h264" => Some(Codec::H264),
            "hevc" => Some(Codec::Hevc),
            "av1" => Some(Codec::Av1),
            _ => None,
        },
        s.recording.codec
    );
    field!(
        "record_rate",
        |v: String| match v.as_str() {
            "30" => Some(FrameRate::Fps30),
            "60" => Some(FrameRate::Fps60),
            "120" => Some(FrameRate::Fps120),
            "display" => Some(FrameRate::Display),
            _ => None,
        },
        s.recording.frame_rate
    );
    field!(
        "record_sound",
        |v: String| match v.as_str() {
            "off" => Some(RecordingSound::Off),
            "system" => Some(RecordingSound::System),
            "application" => Some(RecordingSound::Application),
            _ => None,
        },
        s.recording.sound
    );
    field!(
        "record_quality",
        |v: String| match v.as_str() {
            "high" => Some(RecordingQuality::High),
            _ => None,
        },
        s.recording.quality
    );
    boolean!("record_pointer", s.recording.cursor);
    boolean!("record_countdown", s.recording.countdown);
    boolean!("record_constant_rate", s.recording.constant_frame_rate);
    boolean!("record_hdr", s.recording.keep_hdr);
    boolean!("silent_recording_stop", s.silent_recording_stop);
    boolean!("exclude_pins", s.exclude_pins);
    boolean!("restore_pins", s.restore_pins);
    boolean!("library_cleanup", s.library_cleanup);
    number!("retention_days", s.retention.max_age_days, u32);
    number!("retention_bytes", s.retention.max_bytes, u64);
    number!("retention_unused_days", s.retention.unused_age_days, u32);
    number!("retention_min_age_ms", s.retention.min_age_ms, u64);
    field!(
        "theme",
        |v: String| match v.as_str() {
            "system" => Some(Theme::System),
            "light" => Some(Theme::Light),
            "dark" => Some(Theme::Dark),
            _ => None,
        },
        s.theme
    );
    field!(
        "backdrop",
        |v: String| match v.as_str() {
            "off" => Some(Backdrop::Off),
            "mica" => Some(Backdrop::Mica),
            "acrylic" => Some(Backdrop::Acrylic),
            _ => None,
        },
        s.backdrop
    );
    boolean!("start_with_windows", s.start_with_windows);
    boolean!("check_updates_at_start", s.check_updates_at_start);
    invalid.extend(
        known
            .iter()
            .copied()
            .filter(|name| duplicates.contains(name)),
    );
    warnings.extend(
        duplicates
            .iter()
            .map(|name| format!("{name} is set more than once")),
    );
    let version = document.writable_version(&known).and_then(|version| {
        if version > VERSION {
            Err(format!("unsupported settings schema version {version}"))
        } else {
            Ok(version)
        }
    });
    doubts.extend(
        values
            .keys()
            .filter(|name| **name != "version" && !known.contains(name))
            .map(|name| format!("unknown setting {name}")),
    );
    match &version {
        Err(reason) => warnings.push(format!("settings are read-only: {reason}")),
        Ok(0) => warnings.push("settings schema version 0 will migrate on the next write".into()),
        Ok(_) => {}
    }
    let stated = known
        .iter()
        .copied()
        .filter(|name| values.contains_key(name))
        .collect();
    View {
        loaded: Loaded {
            settings: s,
            warnings,
            present: true,
            verified: version.is_ok() && !malformed_record && !duplicates.contains("version"),
            invalid: invalid.clone(),
            stated,
            doubts,
        },
        version,
        invalid,
    }
}

fn valid_preset(preset: &Preset) -> bool {
    preset.width != 0 && preset.height != 0 && !preset.name.contains(['\r', '\n'])
}

fn parse_presets(v: String) -> Option<Vec<Preset>> {
    if v.is_empty() {
        return Some(Vec::new());
    }
    v.lines()
        .map(|line| {
            let mut parts = line.split('\t');
            let name = unescape(parts.next()?)?;
            let width = parts.next()?.parse::<u32>().ok()?;
            let height = parts.next()?.parse::<u32>().ok()?;
            let aspect_ratio = parts.next()?.parse().ok()?;
            if parts.next().is_some() {
                return None;
            }
            let preset = Preset {
                name,
                width,
                height,
                aspect_ratio,
            };
            valid_preset(&preset).then_some(preset)
        })
        .collect()
}
fn content_hash(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

fn atomic_write(original: &FileRevision, sources: &[FileRevision], bytes: &[u8]) -> io::Result<()> {
    let path = &original.path;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    for _ in 0..100 {
        let tmp = path.with_file_name(format!(
            ".settings-{}-{}.tmp",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(mut file) => {
                let result = (|| {
                    file.write_all(bytes)?;
                    file.sync_all()?;
                    drop(file);
                    #[cfg(test)]
                    if let Some(ready) = std::env::var_os("MDCAP_SETTINGS_CRASH_READY") {
                        fs::write(ready, b"ready")?;
                        loop {
                            std::thread::park();
                        }
                    }
                    #[cfg(all(test, windows))]
                    tests::run_before_replace();
                    for source in sources {
                        source.verify()?;
                    }
                    original.verify()?;
                    platform::replace(&tmp, path)
                })();
                if result.is_err() {
                    let _ = fs::remove_file(&tmp);
                }
                return result;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "cannot allocate settings temporary file",
    ))
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::{ffi::OsStr, os::windows::ffi::OsStrExt};
    use windows::{
        Win32::{
            Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT},
            Storage::FileSystem::{
                FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
                FILE_NOTIFY_CHANGE_LAST_WRITE, FindCloseChangeNotification,
                FindFirstChangeNotificationW, FindNextChangeNotification,
                MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
            },
            System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject},
        },
        core::PCWSTR,
    };
    fn wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }
    fn error(e: windows::core::Error) -> io::Error {
        io::Error::other(e)
    }
    pub struct Lock(HANDLE);
    impl Lock {
        pub fn acquire(identity: &str, timeout_ms: u32) -> io::Result<Self> {
            let mut hash = 0xcbf29ce484222325u64;
            for b in identity.bytes() {
                hash = (hash ^ u64::from(b)).wrapping_mul(0x100000001b3);
            }
            let name = wide(OsStr::new(&format!("Global\\mdcap-settings-{hash:016x}")));
            // SAFETY: the mutex name is terminated and the returned handle is owned here.
            let handle =
                unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) }.map_err(error)?;
            // SAFETY: handle is a valid mutex, held until Lock is dropped on this thread.
            let result = unsafe { WaitForSingleObject(handle, timeout_ms) };
            if result != WAIT_OBJECT_0 && result != WAIT_ABANDONED {
                let error = if result == WAIT_TIMEOUT {
                    io::Error::new(
                        io::ErrorKind::TimedOut,
                        "The settings are being saved by another mdcap process. Try again.",
                    )
                } else {
                    io::Error::last_os_error()
                };
                unsafe {
                    let _ = CloseHandle(handle);
                }
                return Err(error);
            }
            Ok(Self(handle))
        }
    }
    impl Drop for Lock {
        fn drop(&mut self) {
            unsafe {
                let _ = ReleaseMutex(self.0);
                let _ = CloseHandle(self.0);
            }
        }
    }
    pub fn replace(from: &Path, to: &Path) -> io::Result<()> {
        let from = wide(from.as_os_str());
        let to = wide(to.as_os_str());
        // SAFETY: both paths are terminated and the source is a closed temporary file.
        unsafe {
            MoveFileExW(
                PCWSTR(from.as_ptr()),
                PCWSTR(to.as_ptr()),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        }
        .map_err(error)
    }
    fn nearest_directory(target: &Path) -> io::Result<PathBuf> {
        for ancestor in target.ancestors() {
            if ancestor.is_dir() {
                return Ok(ancestor.into());
            }
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "No settings directory can be watched",
        ))
    }

    fn open_watch(target: &Path, dir: &Path) -> io::Result<HANDLE> {
        let path = wide(dir.as_os_str());
        let filter = if dir == target {
            FILE_NOTIFY_CHANGE_FILE_NAME
                | FILE_NOTIFY_CHANGE_LAST_WRITE
                | FILE_NOTIFY_CHANGE_DIR_NAME
        } else {
            FILE_NOTIFY_CHANGE_DIR_NAME
        };
        // SAFETY: the path is terminated and the notification handle is owned by the caller.
        unsafe { FindFirstChangeNotificationW(PCWSTR(path.as_ptr()), false, filter) }.map_err(error)
    }

    pub fn watch(dir: &Path) -> io::Result<Watcher> {
        let watched = nearest_directory(dir)?;
        Ok(Watcher {
            handle: std::cell::Cell::new(open_watch(dir, &watched)?),
            watched: RefCell::new(watched),
            target: dir.to_owned(),
        })
    }

    /// Watch an existing directory without creating it. Follow the intended directory
    /// as its ancestors appear, or reattach to a parent after a rename.
    pub struct Watcher {
        handle: std::cell::Cell<HANDLE>,
        watched: RefCell<PathBuf>,
        target: PathBuf,
    }
    impl Watcher {
        pub fn raw_handle(&self) -> isize {
            self.handle.get().0 as isize
        }
        pub fn wait(&self, timeout_ms: u32) -> io::Result<bool> {
            // SAFETY: the handle stays valid for the lifetime of self.
            match unsafe { WaitForSingleObject(self.handle.get(), timeout_ms) } {
                WAIT_OBJECT_0 => Ok(true),
                WAIT_TIMEOUT => Ok(false),
                _ => Err(io::Error::last_os_error()),
            }
        }
        pub fn rearm(&self) -> io::Result<()> {
            let current = nearest_directory(&self.target)?;
            if current != *self.watched.borrow() {
                let handle = open_watch(&self.target, &current)?;
                let old = self.handle.replace(handle);
                // SAFETY: the old handle is no longer used by this watcher.
                unsafe {
                    let _ = FindCloseChangeNotification(old);
                }
                *self.watched.borrow_mut() = current;
                return Ok(());
            }
            // SAFETY: self owns a valid notification handle.
            unsafe { FindNextChangeNotification(self.handle.get()) }.map_err(error)
        }
    }
    impl Drop for Watcher {
        fn drop(&mut self) {
            unsafe {
                let _ = FindCloseChangeNotification(self.handle.get());
            }
        }
    }
}
#[cfg(windows)]
pub use platform::Watcher;

#[cfg(not(windows))]
mod platform {
    use super::*;
    pub struct Lock;
    impl Lock {
        pub fn acquire(_: &str, _: u32) -> io::Result<Self> {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "settings store requires Windows",
            ))
        }
    }
    pub fn replace(_: &Path, _: &Path) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "settings store requires Windows",
        ))
    }
    pub fn watch(_: &Path) -> io::Result<Watcher> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "settings store requires Windows",
        ))
    }
    pub struct Watcher;
}
#[cfg(not(windows))]
pub use platform::Watcher;

#[cfg(test)]
mod cleanup_tests {
    use super::*;
    use mdcap_model::retention::DAY_MS;

    fn read(name: &str, text: Option<&[u8]>) -> Cleanup {
        let dir = std::env::temp_dir().join(format!(
            "mdcap-settings-cleanup-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let store = Store::new(&dir);
        if let Some(text) = text {
            fs::write(store.path(), text).unwrap();
        }
        let result = store.cleanup().unwrap();
        fs::remove_dir_all(&dir).unwrap();
        result
    }

    const LIMITS: &str = "retention_days=3650\nretention_bytes=0\nretention_unused_days=1\n";

    #[test]
    fn only_an_explicit_record_decides_and_limits_alone_do_not() {
        let undecided: [(&str, Option<String>); 9] = [
            ("missing", None),
            ("empty", Some("version=1\n".into())),
            // What 0.5.0 wrote for a user who never saw a limit, and what an older version
            // may have written beside it.
            (
                "old",
                Some(
                    "version=1\nfolder_copy=all\nwindows_key_takeover=true\n\
                     start_with_windows=true\n"
                        .into(),
                ),
            ),
            ("old-limits", Some(format!("version=1\n{LIMITS}"))),
            (
                "misspelt",
                Some(format!("version=1\nlibrary_cleanu=true\n{LIMITS}")),
            ),
            (
                "damaged",
                Some(format!("version=1\nlibrary_cleanup=yes\n{LIMITS}")),
            ),
            (
                "twice",
                Some(format!(
                    "version=1\nlibrary_cleanup=true\nlibrary_cleanup=true\n{LIMITS}"
                )),
            ),
            (
                "no-version",
                Some(format!("library_cleanup=true\n{LIMITS}")),
            ),
            (
                "newer",
                Some(format!("version=9\nlibrary_cleanup=true\n{LIMITS}")),
            ),
        ];
        for (name, text) in undecided {
            let read = read(name, text.as_deref().map(str::as_bytes));
            assert!(matches!(read, Cleanup::Undecided(_)), "{name}: {read:?}");
        }
    }

    #[test]
    fn a_decision_reads_with_its_limits_and_off_is_off() {
        assert_eq!(
            read(
                "on",
                Some(format!("version=1\nlibrary_cleanup=true\n{LIMITS}").as_bytes())
            ),
            Cleanup::On(Limits::new(
                3650,
                0,
                1,
                Settings::default().retention.min_age_ms
            ))
        );
        // Off needs nothing else of the file.
        for rest in ["", LIMITS, "retention_dayz=1\n", "theme=purple\n"] {
            let text = format!("version=1\nlibrary_cleanup=false\n{rest}");
            assert_eq!(read("off", Some(text.as_bytes())), Cleanup::Off, "{rest:?}");
        }
    }

    /// The question promises that captures less than a day old stay.
    #[test]
    fn a_minimum_age_under_a_day_reads_as_a_day() {
        for (stated, used) in [(0, DAY_MS), (9, DAY_MS), (2 * DAY_MS, 2 * DAY_MS)] {
            let text =
                format!("version=1\nlibrary_cleanup=true\n{LIMITS}retention_min_age_ms={stated}\n");
            assert_eq!(
                read("min-age", Some(text.as_bytes())),
                Cleanup::On(Limits::new(3650, 0, 1, used))
            );
        }
    }

    #[test]
    fn any_doubt_about_the_file_suspends_a_decision_to_clean() {
        let head = "version=1\nlibrary_cleanup=true\n";
        let cases: [(&str, Vec<u8>); 9] = [
            ("no-limits", head.into()),
            (
                "a-limit-gone",
                format!("{head}retention_bytes=0\nretention_unused_days=1\n").into(),
            ),
            (
                "misspelt",
                format!("{head}{LIMITS}retention_dayz=3650\n").into(),
            ),
            ("unknown", format!("{head}{LIMITS}future=1\n").into()),
            ("twice", format!("{head}{LIMITS}retention_days=1\n").into()),
            (
                "invalid",
                format!("{head}retention_days=%GG\nretention_bytes=0\nretention_unused_days=1\n")
                    .into(),
            ),
            (
                "other-invalid",
                format!("{head}{LIMITS}theme=purple\n").into(),
            ),
            (
                "older",
                format!("version=0\nlibrary_cleanup=true\n{LIMITS}").into(),
            ),
            (
                "not-text",
                [head.as_bytes(), LIMITS.as_bytes(), b"\xff=1\n"].concat(),
            ),
        ];
        for (name, text) in cases {
            let read = read(name, Some(&text));
            assert!(
                matches!(read, Cleanup::Doubt(_) | Cleanup::Undecided(_)),
                "{name}: {read:?}"
            );
        }
        // Torn in the middle of a line: whatever it is, it is not a decision to clean.
        let whole = format!("{head}{LIMITS}");
        for end in 0..whole.len() - 1 {
            let read = read("torn", Some(&whole.as_bytes()[..end]));
            assert!(
                !matches!(&read, Cleanup::On(limits) if limits.max_age_days != 3650
                    || limits.max_bytes != 0
                    || limits.unused_age_days != 1),
                "{end}: {read:?}"
            );
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use mdcap_model::keytable::{After, Key, KeyCode, Mode, Problem, Row};
    use std::sync::atomic::{AtomicU64, Ordering};
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    thread_local! {
        static BEFORE_REPLACE: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    }

    pub(super) fn run_before_replace() {
        if let Some(hook) = BEFORE_REPLACE.with(|slot| slot.borrow_mut().take()) {
            hook();
        }
    }

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "mdcap-settings-test-{}-{}",
                std::process::id(),
                SERIAL.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn store(&self) -> Store {
            Store::new(&self.0)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn auto_copy_is_opt_in_and_persists() {
        let f = Fixture::new();
        let store = f.store();
        assert_eq!(
            store.load().unwrap().settings.screenshot_after,
            ScreenshotAfter::Annotate
        );
        store
            .update(|s| s.screenshot_after = ScreenshotAfter::AutoCopy)
            .unwrap();
        assert_eq!(
            store.load().unwrap().settings.screenshot_after,
            ScreenshotAfter::AutoCopy
        );
    }

    #[test]
    fn defaults_and_roundtrip_all_fields() {
        let f = Fixture::new();
        let store = f.store();
        assert_eq!(store.load().unwrap().settings, Settings::default());
        let expected = store
            .update(|s| {
                s.screenshot_after = ScreenshotAfter::Quiet;
                s.windows_key_takeover = true;
                s.folder_copy.mode = FolderCopyMode::Explicit;
                s.folder_copy.screenshots_folder = Some("C:\\resim\\%Türkçe".into());
                s.folder_copy.recordings_folder = Some("D:\\clips".into());
                s.folder_copy.filename_template = "{title}%".into();
                s.picture_format = PictureFormat::Avif;
                s.picture_quality = Some(73);
                s.presets.push(Preset {
                    name: "Türkçe\t%".into(),
                    width: 16,
                    height: 9,
                    aspect_ratio: true,
                });
                s.recording.codec = Codec::Hevc;
                s.recording.frame_rate = FrameRate::Display;
                s.recording.sound = RecordingSound::Application;
                s.recording.cursor = false;
                s.recording.countdown = false;
                s.recording.constant_frame_rate = true;
                s.recording.keep_hdr = true;
                s.silent_recording_stop = true;
                s.exclude_pins = false;
                s.restore_pins = true;
                s.library_cleanup = true;
                s.retention.max_age_days = 5;
                s.retention.max_bytes = 12;
                s.retention.unused_age_days = 2;
                s.retention.min_age_ms = 9;
                s.theme = Theme::Dark;
                s.backdrop = Backdrop::Mica;
                s.start_with_windows = true;
                s.check_updates_at_start = true;
                s.keys
                    .add(Row::new(Key::new(KeyCode::F1), Mode::Window, After::Quiet));
            })
            .unwrap()
            .settings;
        assert_eq!(store.load().unwrap().settings, expected);
    }
    /// A 0.4.0 `keys.txt` with a typo or a `delay:` row out of bounds keeps its good rows: the
    /// field stays trusted, so the resident registers them (as 0.4.0 did) and Settings shows them.
    #[test]
    fn a_key_table_with_bad_rows_is_still_trusted_with_its_good_rows() {
        let f = Fixture::new();
        let store = f.store();
        fs::write(
            f.0.join("keys.txt"),
            "F1 = select\nF2 = delay:0\nnonsense\nF3 = window\nF4 = delay:5\n",
        )
        .unwrap();
        let loaded = store.load().unwrap();
        assert!(loaded.trusted("keys"));
        assert!(loaded.warnings.iter().any(|w| w.contains("delay")));
        assert!(loaded.warnings.iter().any(|w| w.contains("line 3")));
        let effective = loaded.effective(Some(&Settings::default()));
        assert_eq!(effective.keys, loaded.settings.keys);
        assert_eq!(loaded.settings.keys.len(), 3);
    }

    #[test]
    fn imports_keys_once_and_preserves_bad_rows_and_conflicts() {
        let f = Fixture::new();
        let store = f.store();
        fs::write(
            f.0.join("keys.txt"),
            "F1 = select\nF1 = window, quiet\nnonsense\n",
        )
        .unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.settings.keys.len(), 2);
        assert!(loaded.warnings.iter().any(|w| w.contains("line 3")));
        assert!(matches!(
            loaded.settings.keys.check()[0],
            Problem::DuplicateKey { .. }
        ));
        assert!(!store.path().exists());
        store.update(|s| s.theme = Theme::Dark).unwrap();
        fs::write(f.0.join("keys.txt"), "F2 = select\n").unwrap();
        assert_eq!(store.load().unwrap().settings.keys, loaded.settings.keys);
        assert!(
            fs::read_to_string(store.path())
                .unwrap()
                .contains("nonsense")
        );
    }
    #[test]
    fn a_picker_read_preserves_legacy_bytes_and_does_not_create_settings() {
        let fixture = Fixture::new();
        let store = Store::new(fixture.0.join("settings"));
        fs::write(
            fixture.0.join("record-choices.txt"),
            "frame_rate=120\nsound=system\n",
        )
        .unwrap();
        let _watch = store.watch().unwrap();
        let loaded = store.load_recording_choices(&fixture.0).unwrap();
        assert_eq!(loaded.settings.recording.frame_rate, FrameRate::Fps120);
        assert_eq!(loaded.settings.recording.sound, RecordingSound::System);
        assert!(!store.path().parent().unwrap().exists());
    }

    #[test]
    fn damaged_fields_retain_last_good_values_and_never_authorize_registry_or_copy() {
        let fixture = Fixture::new();
        let store = fixture.store();
        fs::write(
            store.path(),
            "version=1\nwindows_key_takeover=false\nstart_with_windows=false\nfolder_copy=off\n",
        )
        .unwrap();
        let good = store.load().unwrap().settings;
        fs::write(store.path(), "version=1\nwindows_key_takeover=bad\nstart_with_windows=bad\nfolder_copy=bad\nscreenshots_folder=relative\ntheme=dark\n").unwrap();
        let damaged = store.load().unwrap();
        for field in [
            "windows_key_takeover",
            "start_with_windows",
            "folder_copy",
            "screenshots_folder",
        ] {
            assert!(!damaged.trusted(field), "{field}");
        }
        let effective = damaged.effective(Some(&good));
        assert!(!effective.windows_key_takeover && !effective.start_with_windows);
        assert_eq!(effective.folder_copy.mode, FolderCopyMode::Off);
        assert_eq!(effective.theme, Theme::Dark);
        fs::remove_file(store.path()).unwrap();
        assert!(!store.load().unwrap().present());
    }

    #[test]
    fn changing_one_hotkey_keeps_other_raw_rows_and_comments() {
        let fixture = Fixture::new();
        let store = fixture.store();
        fs::write(store.path(), "version=1\nkeys=%23%20preamble%0d%0a%20%20F5 = select  %23 keep%0d%0aF6 = window %23 second%0a").unwrap();
        store
            .try_update(|settings| {
                assert!(settings.keys.set(1, Row::parse("F7 = window").unwrap()));
                Ok(())
            })
            .unwrap();
        let file = fs::read_to_string(store.path()).unwrap();
        let raw = unescape(file.lines().nth(1).unwrap().strip_prefix("keys=").unwrap()).unwrap();
        assert_eq!(
            raw,
            "# preamble\r\n  F5 = select  # keep\r\nF7 = window # second\n"
        );
    }

    #[test]
    fn imports_legacy_picker_choices_only_once() {
        let f = Fixture::new();
        let store = f.store();
        fs::write(
            f.0.join("record-choices.txt"),
            "frame_rate=120\nsound=system\ncursor=off\ncountdown=off\n",
        )
        .unwrap();
        let imported = store.import_recording_choices_once(&f.0).unwrap();
        assert_eq!(imported.settings.recording.frame_rate, FrameRate::Fps120);
        assert_eq!(imported.settings.recording.sound, RecordingSound::System);
        assert!(!imported.settings.recording.cursor);
        store
            .update(|s| s.recording.frame_rate = FrameRate::Fps30)
            .unwrap();
        assert_eq!(
            store
                .import_recording_choices_once(&f.0)
                .unwrap()
                .settings
                .recording
                .frame_rate,
            FrameRate::Fps30
        );
    }
    #[test]
    fn version_zero_imports_keys_if_not_present_in_schema() {
        let f = Fixture::new();
        let store = f.store();
        let initial = b"\xef\xbb\xbfversion=0\r\n# comment\ntheme=dark\r\n";
        fs::write(store.path(), initial).unwrap();
        fs::write(f.0.join("keys.txt"), "F2 = select\n").unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.settings.keys.rows()[0].key.code, KeyCode::F2);
        assert_eq!(loaded.settings.theme, Theme::Dark);
        assert_eq!(fs::read(store.path()).unwrap(), initial);
        store.update(|_| {}).unwrap();
        assert_eq!(
            fs::read(store.path()).unwrap(),
            b"\xef\xbb\xbfversion=1\r\n# comment\ntheme=dark\r\nkeys=F2 = select%0A\n"
        );
        fs::write(f.0.join("keys.txt"), "F3 = select\n").unwrap();
        assert_eq!(
            store.load().unwrap().settings.keys.rows()[0].key.code,
            KeyCode::F2
        );
    }
    #[test]
    fn partial_corrupt_fields_and_schema_migration() {
        let f = Fixture::new();
        let store = f.store();
        let initial = "version=0\ntheme=dark\nrecord_rate=bad\nexclude_pins=false\nfuture=keep%20this\nfuture=something\ninvalid line\n";
        fs::write(store.path(), initial).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.settings.theme, Theme::Dark);
        assert_eq!(loaded.settings.recording.frame_rate, FrameRate::Fps60);
        assert!(!loaded.settings.exclude_pins);
        assert!(loaded.warnings.len() >= 3);
        assert_eq!(fs::read_to_string(store.path()).unwrap(), initial);
        store.update(|s| s.theme = Theme::Light).unwrap();
        assert_eq!(
            fs::read_to_string(store.path()).unwrap(),
            initial
                .replacen("version=0", "version=1", 1)
                .replacen("theme=dark", "theme=light", 1)
        );
        fs::write(store.path(), "version=9\ntheme=dark\n").unwrap();
        assert!(store.update(|s| s.theme = Theme::Light).is_err());
        assert!(
            fs::read_to_string(store.path())
                .unwrap()
                .contains("version=9")
        );
    }
    #[test]
    fn invalid_utf8_does_not_hide_other_fields() {
        let f = Fixture::new();
        let store = f.store();
        fs::write(
            store.path(),
            b"version=1\ntheme=dark\nexclude_pins=\xff\nrecord_rate=120\n",
        )
        .unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.settings.theme, Theme::Dark);
        assert_eq!(loaded.settings.recording.frame_rate, FrameRate::Fps120);
        assert!(loaded.settings.exclude_pins);
        assert!(loaded.warnings.iter().any(|s| s.contains("UTF-8")));
        assert!(loaded.warnings.iter().any(|s| s.contains("exclude_pins")));
    }
    #[test]
    fn missing_schema_keeps_other_fields_readable_without_overwriting() {
        let f = Fixture::new();
        let store = f.store();
        let input = "theme=dark\nrecord_rate=120\n";
        fs::write(store.path(), input).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.settings.theme, Theme::Dark);
        assert_eq!(loaded.settings.recording.frame_rate, FrameRate::Fps120);
        assert!(!loaded.warnings.is_empty());
        assert!(store.update(|s| s.theme = Theme::Light).is_err());
        assert_eq!(fs::read_to_string(store.path()).unwrap(), input);
    }
    #[test]
    fn concurrent_read_modify_writers_do_not_lose_updates() {
        let f = Fixture::new();
        let store = f.store();
        store.load().unwrap();
        std::thread::scope(|scope| {
            for _ in 0..8 {
                let store = store.clone();
                scope.spawn(move || {
                    for _ in 0..20 {
                        store.update(|s| s.retention.max_age_days += 1).unwrap();
                    }
                });
            }
        });
        let first = Settings::default().retention.max_age_days;
        assert_eq!(
            store.load().unwrap().settings.retention.max_age_days,
            first + 160
        );
    }
    #[test]
    fn concurrent_process_worker() {
        if let Some(path) = std::env::var_os("MDCAP_SETTINGS_TEST_WORKER") {
            let store = Store::new(path);
            for _ in 0..15 {
                store.update(|s| s.retention.max_age_days += 1).unwrap();
            }
        }
    }
    #[test]
    fn independent_processes_serialize_writes() {
        let f = Fixture::new();
        let store = f.store();
        store.load().unwrap();
        let exe = std::env::current_exe().unwrap();
        let mut children: Vec<_> = (0..3)
            .map(|_| {
                std::process::Command::new(&exe)
                    .args(["--exact", "tests::concurrent_process_worker"])
                    .env("MDCAP_SETTINGS_TEST_WORKER", &f.0)
                    .spawn()
                    .unwrap()
            })
            .collect();
        for child in &mut children {
            assert!(child.wait().unwrap().success());
        }
        let first = Settings::default().retention.max_age_days;
        assert_eq!(
            store.load().unwrap().settings.retention.max_age_days,
            first + 45
        );
    }
    #[test]
    fn directory_notification_signals_and_rearms() {
        let f = Fixture::new();
        let store = f.store();
        store.load().unwrap();
        let watcher = store.watch().unwrap();
        assert!(!watcher.wait(0).unwrap());
        store.update(|s| s.theme = Theme::Light).unwrap();
        assert!(watcher.wait(2000).unwrap());
        watcher.rearm().unwrap();
        store.update(|s| s.theme = Theme::Dark).unwrap();
        assert!(watcher.wait(2000).unwrap());
        assert_eq!(store.load().unwrap().settings.theme, Theme::Dark);
    }

    #[test]
    fn invalid_fields_are_preserved_until_explicitly_reset() {
        let f = Fixture::new();
        let store = f.store();
        let raw = b"version=1\nkeys=F1 = select%0ABAD%QZ\ntheme=d%ZZ\nrecord_rate=bogus\nexclude_pins=\xff\n";
        fs::write(store.path(), raw).unwrap();

        let loaded = store.load().unwrap();
        assert_eq!(loaded.warnings.len(), 5);
        assert_eq!(fs::read(store.path()).unwrap(), raw);
        store.update(|s| s.start_with_windows = true).unwrap();
        let before_reset = fs::read(store.path()).unwrap();
        assert_eq!(
            before_reset,
            [raw.as_slice(), b"start_with_windows=true\n"].concat()
        );

        let err = store.update(|s| s.theme = Theme::Dark).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("theme"));
        assert_eq!(fs::read(store.path()).unwrap(), before_reset);

        let reset = store
            .update_resetting(&["keys", "theme", "record_rate"], |s| s.theme = Theme::Dark)
            .unwrap();
        assert_eq!(reset.settings, store.load().unwrap().settings);
        assert!(
            !reset
                .warnings
                .iter()
                .any(|w| w.contains("keys") || w.contains("record_rate"))
        );
        let result = fs::read(store.path()).unwrap();
        assert!(result.ends_with(
            b"theme=dark\nrecord_rate=60\nexclude_pins=\xff\nstart_with_windows=true\n"
        ));
    }

    #[test]
    fn ambiguous_version_headers_never_rewrite() {
        for versions in [
            "version=9\nversion=0",
            "version=0\nversion=9",
            "version=9\nversion=1",
            "version=1\nversion=9",
            "version=1\nversion=1",
            "version=0\nversion=bad",
            "version=bad\nversion=0",
        ] {
            let f = Fixture::new();
            let store = f.store();
            let data = format!("{versions}\ntheme=dark\n");
            assert_read_only(&store, &f.0, data.as_bytes());
        }
    }

    fn assert_read_only(store: &Store, library: &Path, input: &[u8]) {
        fs::write(store.path(), input).unwrap();
        let loaded = store.load().unwrap();
        assert!(loaded.warnings.iter().any(|w| w.contains("read-only")));
        assert_eq!(fs::read(store.path()).unwrap(), input);
        assert_eq!(
            store
                .update(|_| panic!("read-only edit was called"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(fs::read(store.path()).unwrap(), input);
        assert!(store.import_recording_choices_once(library).is_err());
        assert_eq!(fs::read(store.path()).unwrap(), input);
    }

    #[test]
    fn invalid_and_ambiguous_documents_are_read_only_even_during_import() {
        let f = Fixture::new();
        let store = f.store();
        fs::write(f.0.join("keys.txt"), "F2 = select\n").unwrap();
        fs::write(f.0.join("record-choices.txt"), "frame_rate=120\n").unwrap();
        for input in [
            b"\xef\xbb\xbfversion=9\nversion=0\ntheme=dark\n".as_slice(),
            b"\xef\xbb\xbfversion=9\ntheme=dark\n",
            b"\xef\xbb\xbfversion=0\r\nversion=9\r\ntheme=dark\r\n",
            b"# before header\nversion=0\n\n# second header follows\nversion=1\n",
            b"\xef\xbb\xbf# before header\r\n\r\nversion=9\r\ntheme=dark\r\n",
            b"\nmalformed\nversion=1\ntheme=dark\n",
            b"# before header\n=value\nversion=0\ntheme=dark\n",
            b"version=+0\ntheme=dark\n",
            b"version=0\xff\ntheme=dark\n",
            b"version=1\nkeys=F1 = select\nkeys=F2 = select\n",
            b"version=0\nkeys=F1 = select\nkeys=F2 = select\n",
            b"version=1\n\xff=x\n",
            b"version=0\n\xff=x\n\xfe=y\n",
        ] {
            assert_read_only(&store, &f.0, input);
        }
    }

    #[test]
    fn accepts_the_previous_writer_preamble_and_user_comments() {
        let f = Fixture::new();
        let store = f.store();
        fs::write(f.0.join("record-choices.txt"), "sound=system\n").unwrap();
        for (preamble, version) in [
            (
                b"# mdcap settings; UTF-8, percent escapes\n".as_slice(),
                b"version=1\n".as_slice(),
            ),
            (
                b"\xef\xbb\xbf\r\n # User notes = keep\r\n\t\n# \xff\r\n",
                b"version=0\r\n",
            ),
        ] {
            let input = [preamble, version, b"theme=dark\n"].concat();
            fs::write(store.path(), &input).unwrap();
            assert_eq!(store.load().unwrap().settings.theme, Theme::Dark);
            assert_eq!(fs::read(store.path()).unwrap(), input);
            store.update(|s| s.theme = Theme::Light).unwrap();
            let migrated_version: &[u8] = if version.ends_with(b"\r\n") {
                b"version=1\r\n"
            } else {
                b"version=1\n"
            };
            let updated = [preamble, migrated_version, b"theme=light\n"].concat();
            assert_eq!(fs::read(store.path()).unwrap(), updated);
            let imported = store.import_recording_choices_once(&f.0).unwrap();
            assert_eq!(imported.settings.recording.sound, RecordingSound::System);
            assert_eq!(
                fs::read(store.path()).unwrap(),
                [
                    updated.as_slice(),
                    b"record_sound=system\nlegacy_record_choices_imported=true\n"
                ]
                .concat()
            );
        }
    }

    #[test]
    fn empty_name_warns_and_survives_an_edit() {
        let f = Fixture::new();
        let store = f.store();
        let input = b"version=1\r\n=value\r\ntheme=dark\n";
        fs::write(store.path(), input).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.warnings, ["line 2: expected name=value"]);
        assert_eq!(fs::read(store.path()).unwrap(), input);
        let updated = store.update(|s| s.theme = Theme::Light).unwrap();
        assert_eq!(updated.warnings, loaded.warnings);
        assert_eq!(
            fs::read(store.path()).unwrap(),
            b"version=1\r\n=value\r\ntheme=light\n"
        );
    }

    #[test]
    fn undecodable_legacy_key_rows_keep_their_bytes_and_other_bindings_stay_active() {
        let f = Fixture::new();
        let store = f.store();
        let legacy = b"F1 = select\r\n# \xff\r\nF2 = window # \xfe\r\nF\xfd = select\r\nnonsense\r\nF3 = select";
        fs::write(f.0.join("keys.txt"), legacy).unwrap();
        fs::write(store.path(), b"version=0\ntheme=dark\n").unwrap();

        let preview = store.load().unwrap();
        let saved = store.update(|s| s.theme = Theme::Light).unwrap();
        let reloaded = store.load().unwrap();
        for loaded in [preview, saved, reloaded] {
            let bindings: Vec<_> = loaded
                .settings
                .keys
                .rows()
                .iter()
                .map(|row| row.key.code)
                .collect();
            assert_eq!(bindings, [KeyCode::F1, KeyCode::F2, KeyCode::F3]);
            for warning in [
                "keys: line 2: invalid UTF-8 in comment; original bytes retained",
                "keys: line 3: invalid UTF-8 in comment; original bytes retained",
                "keys: line 4: binding skipped due to invalid UTF-8; original bytes retained",
                "keys: line 5:",
            ] {
                assert!(
                    loaded.warnings.iter().any(|w| w.starts_with(warning)),
                    "{warning}"
                );
            }
        }
        let bytes = fs::read(store.path()).unwrap();
        let payload = bytes
            .strip_prefix(b"version=1\ntheme=light\nkeys=")
            .unwrap()
            .strip_suffix(b"\n")
            .unwrap();
        assert_eq!(unescape_bytes(payload).unwrap(), legacy);
        let error = store.update(|s| s.keys = KeyTable::new()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(store.path()).unwrap(), bytes);
    }

    #[test]
    fn load_does_not_create_a_missing_directory_or_file() {
        let f = Fixture::new();
        let store = Store::new(f.0.join("missing"));
        assert_eq!(store.load().unwrap().settings, Settings::default());
        assert!(!store.dir.exists());
    }

    #[test]
    fn invalid_presets_warn_and_valid_key_annotations_survive_an_unrelated_edit() {
        let f = Fixture::new();
        let store = f.store();
        let input = b"\xef\xbb\xbfversion=1\r\nkeys=%23%20my%20keys%0d%0aF1%20=%20select%20%23%20region\npresets=A%250AB%091%091%09false\r\ntheme=dark\r\nfuture=\xff\nfuture=second\nlast=unterminated";
        fs::write(store.path(), input).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.settings.theme, Theme::Dark);
        assert!(loaded.settings.presets.is_empty());
        assert_eq!(loaded.settings.keys.len(), 1);
        assert!(loaded.warnings.iter().any(|w| w.contains("presets")));
        assert_eq!(fs::read(store.path()).unwrap(), input);
        store.update(|s| s.theme = Theme::Light).unwrap();
        let position = input
            .windows(b"theme=dark".len())
            .position(|w| w == b"theme=dark")
            .unwrap();
        let expected = [
            &input[..position],
            b"theme=light",
            &input[position + b"theme=dark".len()..],
        ]
        .concat();
        assert_eq!(fs::read(store.path()).unwrap(), expected);
        let error = store
            .update(|s| {
                s.presets.push(Preset {
                    name: "Valid".into(),
                    width: 10,
                    height: 10,
                    aspect_ratio: true,
                })
            })
            .unwrap_err();
        assert!(error.to_string().contains("presets"));
        assert_eq!(fs::read(store.path()).unwrap(), expected);
    }

    #[test]
    fn picker_import_preserves_resets_and_ignores_missing_or_invalid_legacy_choices() {
        let f = Fixture::new();
        let store = f.store();
        fs::write(store.path(), b"version=1\nrecord_rate=broken\n").unwrap();
        store.update_resetting(&["record_rate"], |_| {}).unwrap();
        fs::write(
            f.0.join("record-choices.txt"),
            b"frame_rate=120\nsound=system\ncursor=bad\ncountdown=\xff\n",
        )
        .unwrap();
        let imported = store.import_recording_choices_once(&f.0).unwrap();
        assert_eq!(imported.settings.recording.frame_rate, FrameRate::Fps60);
        assert_eq!(imported.settings.recording.sound, RecordingSound::System);
        assert_eq!(fs::read(store.path()).unwrap(),
            b"version=1\nrecord_rate=60\nrecord_sound=system\nlegacy_record_choices_imported=true\n");

        for (version, legacy, expected) in [
            (0, "sound=system\n", "record_sound=system\n"),
            (
                1,
                "frame_rate=invalid\nsound=bad\ncursor=off\n",
                "record_pointer=false\n",
            ),
            (1, "frame_rate=120\nsound=system\n", "record_sound=system\n"),
        ] {
            fs::write(
                store.path(),
                format!("version={version}\nrecord_rate=30\nrecord_countdown=false\n"),
            )
            .unwrap();
            fs::write(f.0.join("record-choices.txt"), legacy).unwrap();
            let imported = store.import_recording_choices_once(&f.0).unwrap();
            assert_eq!(imported.settings.recording.frame_rate, FrameRate::Fps30);
            assert!(!imported.settings.recording.countdown);
            assert_eq!(
                fs::read_to_string(store.path()).unwrap(),
                format!(
                    "version=1\nrecord_rate=30\nrecord_countdown=false\n{expected}legacy_record_choices_imported=true\n"
                )
            );
        }
    }

    #[test]
    fn nested_mutations_on_the_same_store_stop_before_running_the_inner_edit() {
        let f = Fixture::new();
        let store = f.store();
        let alias = Store::new(f.0.join("."));
        let loaded = store
            .update(|outer| {
                outer.theme = Theme::Dark;
                let error = alias
                    .update(|inner| {
                        inner.recording.codec = Codec::Av1;
                        panic!("nested edit ran");
                    })
                    .unwrap_err();
                assert!(error.to_string().contains("nested mutation"));
                assert!(alias.import_recording_choices_once(&f.0).is_err());
            })
            .unwrap();
        assert_eq!(loaded.settings.theme, Theme::Dark);
        assert_eq!(loaded.settings.recording.codec, Codec::H264);
        alias.update(|s| s.recording.codec = Codec::Hevc).unwrap();
        assert_eq!(store.load().unwrap().settings.recording.codec, Codec::Hevc);
    }

    #[test]
    fn changed_revision_aborts_update_migration_and_first_creation() {
        let f = Fixture::new();
        let store = f.store();
        let newer = b"\xef\xbb\xbfversion=9\r\nfuture=untouched\r\n";
        for original in [None, Some(b"version=0\n".as_slice()), Some(b"version=1\n")] {
            if let Some(original) = original {
                fs::write(store.path(), original).unwrap();
            }
            let error = store
                .update(|s| {
                    s.theme = Theme::Dark;
                    fs::write(store.path(), newer).unwrap();
                })
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
            assert_eq!(fs::read(store.path()).unwrap(), newer);
            assert_eq!(fs::read_dir(&f.0).unwrap().count(), 1);
            fs::remove_file(store.path()).unwrap();
        }
    }

    #[test]
    fn keys_migration_rechecks_content_and_presence_at_replace() {
        for original in [None, Some(b"F1 = select\n".as_slice())] {
            let f = Fixture::new();
            let store = f.store();
            let legacy = f.0.join("keys.txt");
            if let Some(bytes) = original {
                fs::write(&legacy, bytes).unwrap();
                fs::write(store.path(), b"version=0\n").unwrap();
            }
            let before = fs::read(store.path()).ok();
            let changed = legacy.clone();
            BEFORE_REPLACE.with(|slot| {
                slot.replace(Some(Box::new(move || {
                    fs::write(changed, b"F2 = select\n").unwrap()
                })));
            });
            let error = store.update(|s| s.theme = Theme::Dark).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
            assert!(error.to_string().contains("keys.txt"));
            assert_eq!(fs::read(store.path()).ok(), before);
            let retried = store.update(|s| s.theme = Theme::Dark).unwrap();
            assert_eq!(retried.settings.keys.rows()[0].key.code, KeyCode::F2);
        }
    }

    #[test]
    fn picker_import_rechecks_content_and_presence_at_replace() {
        for (original, replacement) in [
            (None, Some(b"frame_rate=30\n".as_slice())),
            (
                Some(b"frame_rate=60\n".as_slice()),
                Some(b"frame_rate=30\n"),
            ),
            (Some(b"frame_rate=60\n".as_slice()), None),
        ] {
            let f = Fixture::new();
            let store = f.store();
            let legacy = f.0.join("record-choices.txt");
            fs::write(store.path(), b"version=0\n").unwrap();
            fs::write(f.0.join("keys.txt"), b"F1 = select\n").unwrap();
            if let Some(bytes) = original {
                fs::write(&legacy, bytes).unwrap();
            }
            BEFORE_REPLACE.with(|slot| {
                slot.replace(Some(Box::new(move || {
                    if let Some(bytes) = replacement {
                        fs::write(legacy, bytes).unwrap();
                    } else {
                        fs::remove_file(legacy).unwrap();
                    }
                })));
            });
            let error = store.import_recording_choices_once(&f.0).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
            assert!(error.to_string().contains("record-choices.txt"));
            assert_eq!(fs::read(store.path()).unwrap(), b"version=0\n");
            let retried = store.import_recording_choices_once(&f.0).unwrap();
            let expected = if replacement.is_some() {
                FrameRate::Fps30
            } else {
                FrameRate::Fps60
            };
            assert_eq!(retried.settings.recording.frame_rate, expected);
            assert_eq!(retried.settings.keys.rows()[0].key.code, KeyCode::F1);
        }
    }

    #[test]
    fn random_store_documents_preserve_unedited_bytes() {
        let f = Fixture::new();
        let store = f.store();
        let mut seed = 0x3266_d8fa_a926_a215_u64;
        for case in 0..128 {
            let mut prefix = if case % 2 == 0 {
                b"\xef\xbb\xbfversion=1\r\n".to_vec()
            } else {
                b"version=1\n".to_vec()
            };
            prefix.extend_from_slice(b"future=first\r\nfuture=second\n");
            let mut suffix = Vec::new();
            for record in 0..case % 21 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let mut bytes = match seed % 4 {
                    0 => b"# comment, possibly containing =\r\n".to_vec(),
                    1 => b"\n".to_vec(),
                    2 => [
                        b"junk=".as_slice(),
                        &seed.to_le_bytes().map(|b| b | 0x80),
                        b"\n",
                    ]
                    .concat(),
                    _ => vec![0xff, (seed as u8) | 0x80, b'\r', b'\n'],
                };
                if record % 2 == 0 {
                    prefix.append(&mut bytes);
                } else {
                    suffix.append(&mut bytes);
                }
            }
            let ending: &[u8] = if case % 3 == 0 { b"\r\n" } else { b"\n" };
            let ambiguous = case % 7 == 0 || case % 11 == 0;
            if case % 7 == 0 {
                prefix.extend_from_slice(b"theme=system\n");
            }
            if case % 11 == 0 {
                suffix.extend_from_slice(b"\xff=x\n\xfe=y\n");
            }
            if case % 5 == 0 {
                suffix.extend_from_slice(b"last=unterminated");
            }
            let input = [&prefix, b"theme=light".as_slice(), ending, &suffix].concat();
            fs::write(store.path(), &input).unwrap();
            assert_eq!(store.load().unwrap().settings.theme, Theme::Light);
            assert_eq!(
                fs::read(store.path()).unwrap(),
                input,
                "load changed case {case}"
            );
            let result = store.update(|s| s.theme = Theme::Dark);
            let expected = if ambiguous {
                assert!(result.is_err(), "ambiguous case {case}");
                input
            } else {
                assert_eq!(result.unwrap().settings.theme, Theme::Dark);
                [&prefix, b"theme=dark".as_slice(), ending, &suffix].concat()
            };
            assert_eq!(
                fs::read(store.path()).unwrap(),
                expected,
                "update changed case {case}"
            );
        }
    }
    #[test]
    fn edited_key_rows_must_roundtrip_through_grammar() {
        let f = Fixture::new();
        let store = f.store();
        store.load().unwrap();
        for name in ["Work#2", "a,b", "a=b", " leading", "x\ny", ""] {
            let result = store.update(|s| {
                s.keys.add(Row::new(
                    Key::new(KeyCode::F1),
                    Mode::Preset(name.into()),
                    After::Quiet,
                ));
            });
            assert_eq!(
                result.unwrap_err().kind(),
                io::ErrorKind::InvalidInput,
                "{name:?}"
            );
        }
        store
            .update(|s| {
                s.keys
                    .add(Row::new(Key::new(KeyCode::F1), Mode::Window, After::Quiet));
            })
            .unwrap();
        let table = store.load().unwrap().settings.keys;
        for row in table.rows() {
            let parsed = KeyTable::parse(&row.to_text());
            assert_eq!(parsed.table.rows(), std::slice::from_ref(row));
        }
    }
    #[test]
    fn picker_import_preserves_disjoint_earlier_edits_in_either_order() {
        for import_first in [false, true] {
            let f = Fixture::new();
            let store = f.store();
            fs::write(
                f.0.join("record-choices.txt"),
                "frame_rate=120\nsound=system\ncursor=off\ncountdown=off\n",
            )
            .unwrap();
            if import_first {
                store.import_recording_choices_once(&f.0).unwrap();
            }
            store.update(|s| s.recording.codec = Codec::Hevc).unwrap();
            if !import_first {
                store.import_recording_choices_once(&f.0).unwrap();
            }
            let r = store.load().unwrap().settings.recording;
            assert_eq!(r.codec, Codec::Hevc);
            assert_eq!(r.frame_rate, FrameRate::Fps120);
            assert_eq!(r.sound, RecordingSound::System);
            assert!(!r.cursor);
            assert!(!r.countdown);
        }
    }
    #[test]
    fn empty_template_is_rejected_without_changing_file() {
        let f = Fixture::new();
        let store = f.store();
        store.update(|_| {}).unwrap();
        let before = fs::read(store.path()).unwrap();
        assert_eq!(
            store
                .update(|s| s.folder_copy.filename_template.clear())
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(fs::read(store.path()).unwrap(), before);
        let updated = store
            .update(|s| s.folder_copy.filename_template = "{title}".into())
            .unwrap();
        assert_eq!(updated.settings, store.load().unwrap().settings);
    }
    #[test]
    fn a_reader_never_waits_for_a_writer_and_a_second_writer_waits_a_bounded_time() {
        let f = Fixture::new();
        let store = f.store();
        store.update(|s| s.theme = Theme::Light).unwrap();
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let writer = store.clone();
        let thread = std::thread::spawn(move || {
            writer
                .update(|s| {
                    held_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    s.theme = Theme::Dark;
                })
                .unwrap()
        });
        held_rx.recv().unwrap();
        // The writer holds the store's lock for as long as it likes (a suspended process
        // does the same). A reader still returns at once, with the last whole revision.
        let started = std::time::Instant::now();
        assert_eq!(store.load().unwrap().settings.theme, Theme::Light);
        assert_eq!(
            store
                .begin_reload()
                .unwrap()
                .finish()
                .unwrap()
                .settings
                .theme,
            Theme::Light
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        // Another writer gives up after its bounded wait and changes nothing.
        let second = store.clone();
        let blocked = std::thread::spawn(move || second.update(|s| s.backdrop = Backdrop::Off))
            .join()
            .unwrap()
            .unwrap_err();
        assert_eq!(blocked.kind(), io::ErrorKind::TimedOut);
        release_tx.send(()).unwrap();
        thread.join().unwrap();
        let after = store.load().unwrap().settings;
        assert_eq!(after.theme, Theme::Dark);
        assert_eq!(after.backdrop, Backdrop::Acrylic);
    }

    /// The usual choice is one limit. The other one is then written as none, because a decision
    /// that leaves one out is in doubt and cleans nothing.
    #[test]
    fn turning_the_cleanup_on_states_every_limit_also_the_ones_that_are_none() {
        const DAY_MS: u64 = mdcap_model::retention::DAY_MS;
        for limits in [
            Limits::new(30, 0, 1, DAY_MS),
            Limits::new(0, 5_000_000_000, 1, DAY_MS),
            Limits::new(30, 5_000_000_000, 0, DAY_MS),
            Settings::default().retention,
        ] {
            let on = |settings: &mut Settings| {
                settings.library_cleanup = true;
                settings.retention = limits;
            };
            for drafted in [false, true] {
                let dir = Fixture::new();
                let store = dir.store();
                store
                    .update(|settings| settings.theme = Theme::Dark)
                    .unwrap();
                if drafted {
                    let base = store.load().unwrap().baseline();
                    store
                        .edit(&base, &[], |settings| {
                            on(settings);
                            Ok(())
                        })
                        .unwrap();
                } else {
                    store.update(on).unwrap();
                }
                assert_eq!(store.cleanup().unwrap(), Cleanup::On(limits));
                let text = fs::read_to_string(store.path()).unwrap();
                for limit in CLEANUP_LIMITS {
                    assert_eq!(text.matches(&format!("{limit}=")).count(), 1, "{text}");
                }
            }
        }
    }

    /// Only the choice itself settles a limit. A damaged one stays damaged, one that went
    /// missing later is not filled in by a save of something else, and one that somebody wrote
    /// since the draft is not agreed to unseen.
    #[test]
    fn a_limit_in_doubt_is_not_settled_by_the_way() {
        let dir = Fixture::new();
        let store = dir.store();
        let write = |text: &str| fs::write(store.path(), text).unwrap();

        write("version=1\nretention_bytes=lots\n");
        store
            .update(|settings| {
                settings.library_cleanup = true;
                settings.retention.max_age_days = 30;
            })
            .unwrap();
        assert!(matches!(store.cleanup().unwrap(), Cleanup::Doubt(_)));
        let text = fs::read_to_string(store.path()).unwrap();
        assert!(text.contains("retention_bytes=lots"), "{text}");

        write("version=1\nlibrary_cleanup=true\nretention_days=30\nretention_unused_days=1\n");
        store
            .update(|settings| settings.theme = Theme::Dark)
            .unwrap();
        store
            .update(|settings| settings.retention.max_age_days = 60)
            .unwrap();
        let Cleanup::Doubt(why) = store.cleanup().unwrap() else {
            panic!("the missing limit was filled in");
        };
        assert!(why.contains("retention_bytes"), "{why}");

        write("version=1\n");
        let base = store.load().unwrap().baseline();
        write("version=1\nretention_bytes=1\n");
        let refused = store.edit(&base, &["library_cleanup"], |settings| {
            settings.library_cleanup = true;
            settings.retention.max_age_days = 30;
            Ok(())
        });
        assert!(refused.is_err(), "{refused:?}");
        assert!(!store.load().unwrap().settings.library_cleanup);
    }

    #[test]
    fn an_omitted_misspelt_or_damaged_safety_field_is_not_a_decision() {
        let f = Fixture::new();
        let store = f.store();
        // No file at all: nothing is decided and the typed view holds the inert values.
        let none = store.load().unwrap();
        assert_eq!((none.takeover(), none.start_with_windows()), (None, None));
        assert!(none.folder_copy(false).is_err() && none.folder_copy(true).is_err());
        assert_eq!(none.settings.folder_copy.mode, FolderCopyMode::Off);
        assert!(!none.settings.windows_key_takeover && !none.settings.start_with_windows);

        for text in [
            // Astra H1: one letter dropped from each name, the header intact.
            "version=1\nfolder_cop=off\nwindows_key_takeove=false\nstart_with_window=false\n",
            // An editor paused after writing only the header.
            "version=1\n",
            "version=1\nfolder_copy=sometimes\nwindows_key_takeover=yes\nstart_with_windows=1\n",
            "version=1\nfolder_copy=all\nfolder_copy=off\nwindows_key_takeover=true\n\
             windows_key_takeover=true\nstart_with_windows=true\nstart_with_windows=true\n",
            "folder_copy=all\nwindows_key_takeover=true\nstart_with_windows=true\n",
            "version=7\nfolder_copy=all\nwindows_key_takeover=true\nstart_with_windows=true\n",
        ] {
            fs::write(store.path(), text).unwrap();
            let loaded = store.load().unwrap();
            assert_eq!(loaded.takeover(), None, "{text}");
            assert_eq!(loaded.start_with_windows(), None, "{text}");
            assert!(loaded.folder_copy(false).is_err(), "{text}");
            assert!(loaded.folder_copy(true).is_err(), "{text}");
            for field in mdcap_model::settings::SAFETY_FIELDS {
                assert!(loaded.undecided_reason(field).is_some(), "{text}");
            }
        }

        fs::write(
            store.path(),
            "version=1\nfolder_copy=explicit\nwindows_key_takeover=false\nstart_with_windows=true\n",
        )
        .unwrap();
        let decided = store.load().unwrap();
        assert_eq!(decided.takeover(), Some(false));
        assert_eq!(decided.start_with_windows(), Some(true));
        assert_eq!(
            decided.folder_copy(false).unwrap().mode,
            FolderCopyMode::Explicit
        );
        // A folder the file does not state is the system default only without unknown names.
        fs::write(
            store.path(),
            "version=1\nfolder_copy=all\nrecordings_foldr=E:\\Captures\n",
        )
        .unwrap();
        let doubtful = store.load().unwrap();
        assert!(doubtful.folder_copy(true).is_err());
        fs::write(
            store.path(),
            "version=1\nfolder_copy=all\nrecordings_folder=E:\\Captures\nrecordings_foldr=x\n",
        )
        .unwrap();
        assert!(store.load().unwrap().folder_copy(true).is_ok());
        fs::write(
            store.path(),
            "version=1\nfolder_copy=all\nrecordings_folder=relative\n",
        )
        .unwrap();
        let damaged = store.load().unwrap();
        assert!(damaged.folder_copy(true).is_err());
        assert!(damaged.folder_copy(false).is_ok());
    }

    #[test]
    fn only_a_profile_never_used_gets_the_new_installation_choices_and_as_records() {
        let f = Fixture::new();
        let store = f.store();
        // Earlier mdcap state the caller found: nothing is written or decided.
        assert!(!store.initialize_fresh_install(true, Some(true)).unwrap());
        assert!(!store.path().exists());
        // A legacy key table is earlier state too.
        fs::write(f.0.join("keys.txt"), "F1 = select\n").unwrap();
        assert!(!store.initialize_fresh_install(false, None).unwrap());
        assert!(!store.path().exists());
        assert_eq!(store.load().unwrap().start_with_windows(), None);
        fs::remove_file(f.0.join("keys.txt")).unwrap();

        // The installer's answer to "start at sign-in" is part of the first file.
        assert!(store.initialize_fresh_install(false, Some(false)).unwrap());
        let loaded = store.load().unwrap();
        assert_eq!(loaded.takeover(), Some(true));
        assert_eq!(loaded.start_with_windows(), Some(false));
        assert_eq!(loaded.check_updates_at_start(), Some(true));
        assert_eq!(loaded.folder_copy(true).unwrap().mode, FolderCopyMode::All);
        let text = fs::read_to_string(store.path()).unwrap();
        for record in [
            "folder_copy=all\n",
            "windows_key_takeover=true\n",
            "start_with_windows=false\n",
            "check_updates_at_start=true\n",
        ] {
            assert!(text.contains(record), "{text}");
        }
        // A second call never replaces an existing file, however little it holds.
        fs::write(store.path(), "version=1\n").unwrap();
        assert!(!store.initialize_fresh_install(false, Some(true)).unwrap());
        assert_eq!(fs::read(store.path()).unwrap(), b"version=1\n");
        // An ordinary edit of such a file decides nothing it does not name.
        store.update(|s| s.theme = Theme::Dark).unwrap();
        let edited = store.load().unwrap();
        assert_eq!(
            (edited.takeover(), edited.start_with_windows()),
            (None, None)
        );
        assert!(edited.folder_copy(false).is_err());
    }

    /// What 0.5.0 left behind: no version of it wrote the record, so none looks for updates.
    #[test]
    fn an_upgrade_does_not_look_for_updates_until_the_user_decides() {
        let f = Fixture::new();
        let store = f.store();
        fs::write(
            store.path(),
            "version=1\nfolder_copy=all\nwindows_key_takeover=true\nstart_with_windows=true\n",
        )
        .unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.check_updates_at_start(), None);
        assert!(loaded.undecided_reason("check_updates_at_start").is_some());
        for (value, decided) in [("true", Some(true)), ("false", Some(false)), ("yes", None)] {
            fs::write(
                store.path(),
                format!("version=1\ncheck_updates_at_start={value}\n"),
            )
            .unwrap();
            assert_eq!(store.load().unwrap().check_updates_at_start(), decided);
        }
        // "Off" is written although it is what the page showed already.
        fs::write(store.path(), "version=1\n").unwrap();
        let base = store.load().unwrap().baseline();
        store
            .edit(&base, &["check_updates_at_start"], |s| {
                s.check_updates_at_start = false;
                Ok(())
            })
            .unwrap();
        assert_eq!(store.load().unwrap().check_updates_at_start(), Some(false));
    }

    #[test]
    fn a_named_run_keeps_its_defaults_when_its_first_write_creates_the_file() {
        let f = Fixture::new();
        let store = Store::for_run(Some(&f.0), Some("case")).unwrap();
        assert!(store.contained());
        let absent = store.load().unwrap();
        assert!(!absent.present());
        assert_eq!(absent.folder_copy(true).unwrap().mode, FolderCopyMode::All);
        assert_eq!(absent.takeover(), Some(false));
        assert_eq!(absent.start_with_windows(), Some(false));
        // The picker saving one choice creates the file; the copy decision goes with it.
        store.update(|s| s.recording.cursor = false).unwrap();
        let created = store.load().unwrap();
        assert!(created.present());
        assert_eq!(created.folder_copy(true).unwrap().mode, FolderCopyMode::All);
        assert!(!created.settings.recording.cursor);
        // An existing file of a named run is held to the same rule as any other.
        fs::write(store.path(), "version=1\ntheme=dark\n").unwrap();
        assert!(store.load().unwrap().folder_copy(true).is_err());
    }

    #[test]
    fn an_edit_against_a_file_that_disappeared_writes_nothing() {
        let f = Fixture::new();
        let store = f.store();
        fs::write(
            store.path(),
            "version=1\nfolder_copy=off\nwindows_key_takeover=false\ntheme=light\n",
        )
        .unwrap();
        let base = store.load().unwrap().baseline();
        fs::remove_file(store.path()).unwrap();
        let error = store
            .edit(&base, &["theme"], |s| {
                s.theme = Theme::Dark;
                Ok(())
            })
            .unwrap_err();
        assert!(matches!(error, EditError::Disappeared), "{error}");
        assert!(!store.path().exists());
        // Without its directory too.
        fs::remove_dir_all(&f.0).unwrap();
        assert!(matches!(
            store.edit(&base, &["theme"], |s| {
                s.theme = Theme::Dark;
                Ok(())
            }),
            Err(EditError::Disappeared)
        ));
        assert!(!f.0.exists());
        fs::create_dir_all(&f.0).unwrap();
        // A draft made when no file existed may create one; it decides only what it names.
        let none = store.load().unwrap().baseline();
        store
            .edit(&none, &["theme"], |s| {
                s.theme = Theme::Dark;
                Ok(())
            })
            .unwrap();
        assert_eq!(fs::read(store.path()).unwrap(), b"version=1\ntheme=dark\n");
    }

    /// A draft made when there was no file never lands on one created since.
    #[test]
    fn an_edit_made_without_a_file_is_refused_once_one_was_created() {
        let f = Fixture::new();
        let store = f.store();
        let none = store.load().unwrap().baseline();
        let created = "version=1\nfolder_copy=off\nwindows_key_takeover=false\n";
        fs::write(store.path(), created).unwrap();
        let error = store
            .edit(&none, &["theme"], |s| {
                s.theme = Theme::Dark;
                Ok(())
            })
            .unwrap_err();
        assert!(matches!(error, EditError::Created), "{error}");
        assert_eq!(
            error.to_string(),
            "Settings were just created; check them and try again."
        );
        assert_eq!(fs::read_to_string(store.path()).unwrap(), created);
    }

    #[test]
    fn an_edit_applies_only_while_its_fields_still_hold_the_baseline() {
        let f = Fixture::new();
        let store = f.store();
        fs::write(
            store.path(),
            "version=1\nrecordings_folder=D:\\one\ntheme=light\n",
        )
        .unwrap();
        let base = store.load().unwrap().baseline();
        // Another window changes the recording folder and something unrelated.
        store
            .update(|s| {
                s.folder_copy.recordings_folder = Some("D:\\two".into());
                s.backdrop = Backdrop::Mica;
            })
            .unwrap();
        // The stale folder draft is refused; the newer folder stays.
        let error = store
            .edit(&base, &["recordings_folder"], |s| {
                s.folder_copy.recordings_folder = Some("D:\\mine".into());
                Ok(())
            })
            .unwrap_err();
        assert!(
            matches!(error, EditError::Changed("recordings_folder")),
            "{error}"
        );
        // A draft of a field nobody else touched still applies, on top of the newer file.
        let saved = store
            .edit(&base, &["theme"], |s| {
                s.theme = Theme::Dark;
                Ok(())
            })
            .unwrap();
        assert_eq!(saved.settings.theme, Theme::Dark);
        assert_eq!(saved.settings.backdrop, Backdrop::Mica);
        assert_eq!(
            saved.settings.folder_copy.recordings_folder.as_deref(),
            Some("D:\\two")
        );
        // A field that was stated meanwhile, with the value the draft assumed, is a change
        // too: confirming "off" over an explicit "off" someone else wrote is not the same act.
        let base = store.load().unwrap().baseline();
        store
            .update_resetting(&["start_with_windows"], |s| s.start_with_windows = false)
            .unwrap();
        assert!(matches!(
            store.edit(&base, &["start_with_windows"], |s| {
                s.start_with_windows = true;
                Ok(())
            }),
            Err(EditError::Changed("start_with_windows"))
        ));
        // An explicit edit writes the record even when the typed value is the same.
        let base = store.load().unwrap().baseline();
        fs::write(store.path(), "version=1\n").unwrap();
        let base_undecided = store.load().unwrap().baseline();
        assert_ne!(base, base_undecided);
        let confirmed = store
            .edit(&base_undecided, &["folder_copy"], |s| {
                s.folder_copy.mode = FolderCopyMode::Off;
                Ok(())
            })
            .unwrap();
        assert_eq!(
            confirmed.folder_copy(false).unwrap().mode,
            FolderCopyMode::Off
        );
    }

    #[test]
    fn an_edit_is_validated_against_the_legacy_choices_the_page_shows() {
        let f = Fixture::new();
        let store = Store::new(f.0.join("settings")).with_library(&f.0);
        fs::write(
            f.0.join("record-choices.txt"),
            "codec=hevc\nframe_rate=120\n",
        )
        .unwrap();
        let shown = store.load().unwrap();
        assert_eq!(shown.settings.recording.codec, Codec::Hevc);
        let saved = store
            .edit(&shown.baseline(), &["record_hdr"], |s| {
                if s.recording.codec == Codec::H264 {
                    return Err(io::Error::other("Choose AV1 or HEVC first"));
                }
                s.recording.keep_hdr = true;
                Ok(())
            })
            .unwrap();
        assert!(saved.settings.recording.keep_hdr);
        // The file now states the codec the edit relied on, for readers without the library.
        let plain = Store::new(f.0.join("settings")).load().unwrap().settings;
        assert_eq!(plain.recording.codec, Codec::Hevc);
        assert_eq!(plain.recording.frame_rate, FrameRate::Fps120);
        assert!(plain.recording.keep_hdr);
        // The legacy file is not read again after that.
        fs::write(f.0.join("record-choices.txt"), "codec=av1\n").unwrap();
        assert_eq!(store.load().unwrap().settings.recording.codec, Codec::Hevc);
    }
    #[test]
    fn subscribe_before_snapshot_and_rearm_before_reload_catches_writes() {
        let f = Fixture::new();
        let store = f.store();
        store.load().unwrap();
        let (watcher, reload) = store
            .subscribe_inner(|| {
                store.update(|s| s.theme = Theme::Light).unwrap();
            })
            .unwrap();
        assert!(watcher.wait(2000).unwrap());
        assert_eq!(reload.finish().unwrap().settings.theme, Theme::Light);
        watcher.rearm().unwrap();
        let reload = store.begin_reload().unwrap();
        store.update(|s| s.theme = Theme::Dark).unwrap();
        let _ = reload.finish().unwrap();
        assert!(watcher.wait(2000).unwrap());
        watcher.rearm().unwrap();
        assert_eq!(
            store
                .begin_reload()
                .unwrap()
                .finish()
                .unwrap()
                .settings
                .theme,
            Theme::Dark
        );
    }
    #[test]
    fn crash_writer_worker() {
        if let Some(path) = std::env::var_os("MDCAP_CRASH_TEST_DIR") {
            Store::new(path).update(|s| s.theme = Theme::Dark).unwrap();
        }
    }
    #[test]
    fn terminated_writer_before_replace_keeps_old_file_and_recovers() {
        let f = Fixture::new();
        let store = f.store();
        store.update(|_| {}).unwrap();
        let old = fs::read(store.path()).unwrap();
        let ready = f.0.join("ready");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::crash_writer_worker"])
            .env("MDCAP_CRASH_TEST_DIR", &f.0)
            .env("MDCAP_SETTINGS_CRASH_READY", &ready)
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !ready.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let was_ready = ready.exists();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(was_ready);
        assert_eq!(fs::read(store.path()).unwrap(), old);
        store.update(|s| s.theme = Theme::Light).unwrap();
        assert_eq!(store.load().unwrap().settings.theme, Theme::Light);
    }
}
