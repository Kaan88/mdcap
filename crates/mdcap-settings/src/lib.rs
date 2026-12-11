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
    settings::{
        Backdrop, FolderCopyMode, PictureEncoding, PictureFormat, Preset, RecordingQuality,
        RecordingSound, ScreenshotAfter, Settings, Theme,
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

#[derive(Debug)]
pub struct Loaded {
    pub settings: Settings,
    pub warnings: Vec<String>,
    present: bool,
    verified: bool,
    invalid: BTreeSet<&'static str>,
}

impl Loaded {
    pub fn present(&self) -> bool {
        self.present
    }
    pub fn trusted(&self, field: &str) -> bool {
        self.verified && !self.invalid.contains(field)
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
    /// What a reader that must not guess holds against the file: a name set twice, or a name
    /// this version does not know (which may be a misspelt one whose default then applies).
    doubts: Vec<String>,
}

struct Snapshot {
    original: FileRevision,
    sources: Vec<FileRevision>,
    document: Document,
    view: View,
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

    fn apply(&mut self, settings: &Settings, explicit: &[&str]) -> io::Result<()> {
        let changes = encode_changes(&self.view.loaded.settings, settings, explicit);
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

fn store_identity(dir: &Path) -> io::Result<String> {
    Ok(fs::canonicalize(dir)?.to_string_lossy().to_lowercase())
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
}

impl Store {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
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
            (Some(root), Some(_)) => Ok(Self::new(root.join("settings"))),
            (None, Some(_)) => Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Named settings require a library",
            )),
            (_, None) => Self::per_user(),
        }
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join("settings.txt")
    }
    /// Read settings without creating files or migrating on disk.
    pub fn load(&self) -> io::Result<Loaded> {
        let _lock = match store_identity(&self.dir) {
            Ok(identity) => Some(platform::Lock::acquire(&identity)?),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => return Err(err),
        };
        Ok(self.read_snapshot()?.view.loaded)
    }

    /// The retention limits for the library cleaner, or why they cannot be relied on.
    ///
    /// The cleaner deletes files, so it takes the limits only from a file that leaves no
    /// doubt: every line reads, the version is this one, no name is set twice and no name is
    /// unknown (a misspelt limit would otherwise silently become its default). A missing file
    /// means the defaults. The file is read without the store's lock, so a reader never makes
    /// another role wait; writers replace the file whole, so the read is of one revision.
    pub fn retention_for_cleanup(
        &self,
    ) -> io::Result<Result<mdcap_model::retention::Limits, String>> {
        let view = self.read_snapshot()?.view;
        if let Some(reason) = view.loaded.warnings.first().or(view.doubts.first()) {
            return Ok(Err(reason.clone()));
        }
        if view.version != Ok(VERSION) {
            return Ok(Err("unsupported settings version".into()));
        }
        Ok(Ok(view.loaded.settings.retention))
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
        let mut snapshot = self.read_snapshot()?;
        if snapshot.view.loaded.verified && !snapshot.has(PICKER_IMPORTED) {
            let (settings, _) = legacy_choices(&mut snapshot, library)?;
            snapshot.view.loaded.settings = settings;
        }
        Ok(snapshot.view.loaded)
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
        fs::create_dir_all(&self.dir)?;
        let identity = store_identity(&self.dir)?;
        let _active = WriteGuard::enter(&identity)?;
        let _lock = platform::Lock::acquire(&identity)?;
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
        let document = Document::parse(original.bytes.as_deref().unwrap_or(b"version=1\n"));
        let view = decode(&document);
        let mut snapshot = Snapshot {
            original,
            sources: Vec::new(),
            document,
            view,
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

fn parse_keys(bytes: &[u8], warnings: &mut Vec<String>) -> KeyTable {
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
    parsed.table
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
    macro_rules! put {
        ($name:literal, $($member:ident).+, $value:expr) => {
            if before.$($member).+ != s.$($member).+ || explicit.contains(&$name) {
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
            let warning_count = warnings.len();
            s.keys = parse_keys(&bytes, &mut warnings);
            if warnings.len() != warning_count {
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
    View {
        loaded: Loaded {
            settings: s,
            warnings,
            present: true,
            verified: version.is_ok() && !malformed_record && !duplicates.contains("version"),
            invalid: invalid.clone(),
        },
        version,
        invalid,
        doubts,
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
            System::Threading::{CreateMutexW, INFINITE, ReleaseMutex, WaitForSingleObject},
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
        pub fn acquire(identity: &str) -> io::Result<Self> {
            let mut hash = 0xcbf29ce484222325u64;
            for b in identity.bytes() {
                hash = (hash ^ u64::from(b)).wrapping_mul(0x100000001b3);
            }
            let name = wide(OsStr::new(&format!("Global\\mdcap-settings-{hash:016x}")));
            // SAFETY: the mutex name is terminated and the returned handle is owned here.
            let handle =
                unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) }.map_err(error)?;
            // SAFETY: handle is a valid mutex, held until Lock is dropped on this thread.
            let result = unsafe { WaitForSingleObject(handle, INFINITE) };
            if result != WAIT_OBJECT_0 && result != WAIT_ABANDONED {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                return Err(io::Error::last_os_error());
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
        pub fn acquire(_: &str) -> io::Result<Self> {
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
mod cleanup_limits_tests {
    use super::*;

    fn limits(name: &str, text: Option<&[u8]>) -> Result<mdcap_model::retention::Limits, String> {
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
        let result = store.retention_for_cleanup().unwrap();
        fs::remove_dir_all(&dir).unwrap();
        result
    }

    #[test]
    fn a_missing_or_clean_file_gives_its_limits() {
        let defaults = Settings::default().retention;
        assert_eq!(limits("missing", None), Ok(defaults));
        assert_eq!(
            limits("plain", Some(b"version=1\ntheme=dark\n")),
            Ok(defaults)
        );
        let set = limits(
            "set",
            Some(b"version=1\nretention_days=7\nretention_bytes=0\n"),
        )
        .unwrap();
        assert_eq!((set.max_age_days, set.max_bytes), (7, 0));
    }

    #[test]
    fn any_doubt_about_the_file_withholds_the_limits() {
        let cases: [(&str, &[u8]); 10] = [
            ("misspelt", b"version=1\nretention_dayz=3650\n"),
            ("unknown", b"version=1\nretention_days=3650\nfuture=1\n"),
            (
                "twice",
                b"version=1\nretention_days=3650\nretention_days=1\n",
            ),
            ("invalid", b"version=1\nretention_days=%GG\n"),
            (
                "other-invalid",
                b"version=1\nretention_days=3650\ntheme=purple\n",
            ),
            ("newer", b"version=9\nretention_days=3650\n"),
            ("older", b"version=0\nretention_days=3650\n"),
            ("no-version", b"retention_days=3650\n"),
            ("torn", b"version=1\nretention_days=3650\nretention_by"),
            ("not-text", b"version=1\nretention_days=3650\n\xff=1\n"),
        ];
        for (name, text) in cases {
            assert!(limits(name, Some(text)).is_err(), "{name}");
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
                s.retention.max_age_days = 5;
                s.retention.max_bytes = 12;
                s.retention.unused_age_days = 2;
                s.retention.min_age_ms = 9;
                s.theme = Theme::Dark;
                s.backdrop = Backdrop::Mica;
                s.start_with_windows = true;
                s.check_updates_at_start = false;
                s.keys
                    .add(Row::new(Key::new(KeyCode::F1), Mode::Window, After::Quiet));
            })
            .unwrap()
            .settings;
        assert_eq!(store.load().unwrap().settings, expected);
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
        assert_eq!(store.load().unwrap().settings.retention.max_age_days, 250);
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
        assert_eq!(store.load().unwrap().settings.retention.max_age_days, 135);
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
        store.update(|s| s.start_with_windows = false).unwrap();
        let before_reset = fs::read(store.path()).unwrap();
        assert_eq!(
            before_reset,
            [raw.as_slice(), b"start_with_windows=false\n"].concat()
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
            b"theme=dark\nrecord_rate=60\nexclude_pins=\xff\nstart_with_windows=false\n"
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
                s.keys.add(Row::new(
                    Key::new(KeyCode::F1),
                    Mode::Preset("Work 2".into()),
                    After::Quiet,
                ));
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
    fn reload_waits_off_thread_and_completes_after_writer_releases() {
        let f = Fixture::new();
        let store = f.store();
        store.load().unwrap();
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
        let reload = store.begin_reload().unwrap();
        assert!(!reload.is_finished());
        release_tx.send(()).unwrap();
        thread.join().unwrap();
        assert_eq!(reload.finish().unwrap().settings.theme, Theme::Dark);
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
