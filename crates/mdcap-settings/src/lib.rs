//! Per-user settings, with field-level recovery and atomic, serialized updates.
//!
//! `settings.txt` is UTF-8, one `name=value` per line. Percent escapes encode `%`, newlines,
//! and non-ASCII bytes; the key table is its existing text form in one escaped value. Version 1
//! imports `keys.txt` only when the settings file does not exist. Unknown fields are preserved.
//! Callers must log `Loaded::warnings`, and must not save a newer or unreadable schema.

use mdcap_model::{
    keytable::KeyTable,
    recording::{Codec, FrameRate},
    settings::{
        Backdrop, FolderCopyMode, PictureEncoding, PictureFormat, Preset, RecordingQuality,
        RecordingSound, ScreenshotAfter, Settings, Theme,
    },
};
use std::{
    collections::BTreeMap,
    fs, io,
    io::Write,
    path::{Path, PathBuf},
};

const VERSION: u32 = 1;

#[derive(Debug)]
pub struct Loaded {
    pub settings: Settings,
    pub warnings: Vec<String>,
    /// Unknown fields survive updates made by this version.
    extra: BTreeMap<String, String>,
    version: u32,
    writable: bool,
    has_keys: bool,
    invalid: BTreeMap<String, Vec<u8>>,
    baseline: BTreeMap<String, String>,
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
    pub fn path(&self) -> PathBuf {
        self.dir.join("settings.txt")
    }
    /// Loads or performs the one-time import while holding the interprocess writer lock.
    pub fn load(&self) -> io::Result<Loaded> {
        fs::create_dir_all(&self.dir)?;
        let _guard = platform::Lock::acquire(&self.dir)?;
        self.load_locked()
    }
    /// Load and pass every recovery warning to the caller's log.
    pub fn load_logged(&self, mut log: impl FnMut(&str)) -> io::Result<Settings> {
        let loaded = self.load()?;
        for warning in &loaded.warnings {
            log(warning);
        }
        Ok(loaded.settings)
    }

    /// Hook for the picker: import its legacy choices once, before it starts using this store.
    /// Pass the existing library root, where `record-choices.txt` is currently kept.
    pub fn import_recording_choices_once(&self, library: &Path) -> io::Result<Loaded> {
        fs::create_dir_all(&self.dir)?;
        let _guard = platform::Lock::acquire(&self.dir)?;
        let mut loaded = self.load_locked()?;
        if !loaded.writable {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "settings schema version is missing or invalid",
            ));
        }
        if !loaded.extra.contains_key("legacy_record_choices_imported") {
            match fs::read_to_string(library.join("record-choices.txt")) {
                Ok(text) => {
                    let old = mdcap_model::picker::choices_from_text(&text);
                    if !loaded.extra.contains_key("legacy_edited_rate") {
                        loaded.settings.recording.frame_rate = old.frame_rate;
                    }
                    if !loaded.extra.contains_key("legacy_edited_cursor") {
                        loaded.settings.recording.cursor = old.cursor;
                    }
                    if !loaded.extra.contains_key("legacy_edited_countdown") {
                        loaded.settings.recording.countdown = old.countdown;
                    }
                    if !loaded.extra.contains_key("legacy_edited_sound") {
                        loaded.settings.recording.sound = match old.sound {
                            mdcap_model::recording::Sound::System => RecordingSound::System,
                            _ => RecordingSound::Off,
                        };
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            loaded
                .extra
                .insert("legacy_record_choices_imported".into(), "true".into());
            atomic_write(&self.path(), &encode(&loaded)?)?;
        }
        Ok(loaded)
    }
    /// Read, modify and commit under one interprocess lock; concurrent edits cannot lose updates.
    pub fn update(&self, edit: impl FnOnce(&mut Settings)) -> io::Result<Loaded> {
        self.update_resetting(&[], edit)
    }
    /// Explicitly reset invalid fields even when the replacement equals the fallback value.
    pub fn update_resetting(
        &self,
        reset: &[&str],
        edit: impl FnOnce(&mut Settings),
    ) -> io::Result<Loaded> {
        fs::create_dir_all(&self.dir)?;
        let _guard = platform::Lock::acquire(&self.dir)?;
        let mut loaded = self.load_locked()?;
        if !loaded.writable {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "settings schema version is missing or invalid",
            ));
        }
        let old_recording = loaded.settings.recording.clone();
        edit(&mut loaded.settings);
        for name in reset {
            loaded.invalid.remove(*name);
        }
        macro_rules! changed {
            ($member:ident, $key:literal) => {
                if old_recording.$member != loaded.settings.recording.$member {
                    loaded
                        .extra
                        .insert(concat!("legacy_edited_", $key).into(), "true".into());
                }
            };
        }
        changed!(frame_rate, "rate");
        changed!(sound, "sound");
        changed!(cursor, "cursor");
        changed!(countdown, "countdown");
        let text = encode(&loaded)?;
        atomic_write(&self.path(), &text)?;
        Ok(loaded)
    }
    fn load_locked(&self) -> io::Result<Loaded> {
        match fs::read(self.path()) {
            Ok(bytes) => {
                let mut loaded = decode(&bytes)?;
                if loaded.writable && loaded.version < VERSION {
                    if !loaded.has_keys {
                        match fs::read_to_string(self.dir.join("keys.txt")) {
                            Ok(text) => {
                                let parsed = KeyTable::parse(&text);
                                loaded
                                    .warnings
                                    .extend(parsed.errors.iter().map(|e| format!("keys.txt: {e}")));
                                loaded.settings.keys = parsed.table;
                            }
                            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                            Err(e) => return Err(e),
                        }
                    }
                    atomic_write(&self.path(), &encode(&loaded)?)?;
                }
                Ok(loaded)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let mut loaded = Loaded {
                    settings: Settings::default(),
                    warnings: Vec::new(),
                    extra: BTreeMap::new(),
                    version: VERSION,
                    writable: true,
                    has_keys: true,
                    invalid: BTreeMap::new(),
                    baseline: BTreeMap::new(),
                };
                match fs::read_to_string(self.dir.join("keys.txt")) {
                    Ok(text) => {
                        let parsed = KeyTable::parse(&text);
                        loaded
                            .warnings
                            .extend(parsed.errors.iter().map(|e| format!("keys.txt: {e}")));
                        loaded.settings.keys = parsed.table;
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
                atomic_write(&self.path(), &encode(&loaded)?)?;
                Ok(loaded)
            }
            Err(e) => Err(e),
        }
    }
    /// An OS directory-change handle, suitable for an existing Windows wait loop.
    pub fn watch(&self) -> io::Result<Watcher> {
        fs::create_dir_all(&self.dir)?;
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

fn escape(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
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
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn encode_fields(loaded: &Loaded) -> io::Result<BTreeMap<String, String>> {
    let s = &loaded.settings;
    if s.folder_copy.filename_template.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "filename template cannot be empty",
        ));
    }
    for row in s.keys.rows() {
        let text = row.to_text();
        let parsed = KeyTable::parse(&text);
        if !parsed.errors.is_empty() || parsed.table.rows() != std::slice::from_ref(row) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("hotkey row cannot round-trip: {text}"),
            ));
        }
    }
    if s.picture_quality.is_some_and(|q| q > 100)
        || s.presets
            .iter()
            .any(|p| p.width == 0 || p.height == 0 || p.name.contains('\n'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid quality or preset",
        ));
    }
    let mut fields = loaded.extra.clone();
    macro_rules! put {
        ($k:expr, $v:expr) => {
            fields.insert($k.into(), escape(&$v.to_string()));
        };
    }
    put!("keys", s.keys.to_text());
    put!("windows_key_takeover", s.windows_key_takeover);
    put!(
        "screenshot_after",
        match s.screenshot_after {
            ScreenshotAfter::Annotate => "annotate",
            ScreenshotAfter::Quiet => "quiet",
            ScreenshotAfter::Editor => "editor",
        }
    );
    put!(
        "folder_copy",
        match s.folder_copy.mode {
            FolderCopyMode::All => "all",
            FolderCopyMode::Explicit => "explicit",
            FolderCopyMode::Off => "off",
        }
    );
    put!(
        "screenshots_folder",
        s.folder_copy.screenshots_folder.as_deref().unwrap_or("")
    );
    put!(
        "recordings_folder",
        s.folder_copy.recordings_folder.as_deref().unwrap_or("")
    );
    put!("filename_template", s.folder_copy.filename_template);
    put!(
        "picture_format",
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
        match s.picture_encoding {
            PictureEncoding::EncoderDefault => "default",
            PictureEncoding::Lossless => "lossless",
            PictureEncoding::Lossy => "lossy",
        }
    );
    put!(
        "picture_quality",
        s.picture_quality.map(|v| v.to_string()).unwrap_or_default()
    );
    let presets = s
        .presets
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
        .join("\n");
    put!("presets", presets);
    put!(
        "record_codec",
        match s.recording.codec {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
            Codec::Av1 => "av1",
        }
    );
    put!(
        "record_rate",
        match s.recording.frame_rate {
            FrameRate::Fps30 => "30",
            FrameRate::Fps60 => "60",
            FrameRate::Fps120 => "120",
            FrameRate::Display => "display",
        }
    );
    put!(
        "record_sound",
        match s.recording.sound {
            RecordingSound::Off => "off",
            RecordingSound::System => "system",
            RecordingSound::Application => "application",
        }
    );
    put!(
        "record_quality",
        match s.recording.quality {
            RecordingQuality::High => "high",
        }
    );
    put!("record_pointer", s.recording.cursor);
    put!("record_countdown", s.recording.countdown);
    put!("record_constant_rate", s.recording.constant_frame_rate);
    put!("record_hdr", s.recording.keep_hdr);
    put!("silent_recording_stop", s.silent_recording_stop);
    put!("exclude_pins", s.exclude_pins);
    put!("restore_pins", s.restore_pins);
    put!("retention_days", s.retention.max_age_days);
    put!("retention_bytes", s.retention.max_bytes);
    put!("retention_unused_days", s.retention.unused_age_days);
    put!("retention_min_age_ms", s.retention.min_age_ms);
    put!(
        "theme",
        match s.theme {
            Theme::System => "system",
            Theme::Light => "light",
            Theme::Dark => "dark",
        }
    );
    put!(
        "backdrop",
        match s.backdrop {
            Backdrop::Off => "off",
            Backdrop::Mica => "mica",
            Backdrop::Acrylic => "acrylic",
        }
    );
    put!("start_with_windows", s.start_with_windows);
    put!("check_updates_at_start", s.check_updates_at_start);
    Ok(fields)
}

fn encode(loaded: &Loaded) -> io::Result<Vec<u8>> {
    let fields = encode_fields(loaded)?;
    let mut result =
        format!("# mdcap settings; UTF-8, percent escapes\nversion={VERSION}\n").into_bytes();
    for (key, value) in fields {
        result.extend_from_slice(key.as_bytes());
        result.push(b'=');
        if let Some(raw) = loaded
            .invalid
            .get(&key)
            .filter(|_| loaded.baseline.get(&key) == Some(&value))
        {
            result.extend_from_slice(raw);
        } else {
            result.extend_from_slice(value.as_bytes());
        }
        result.push(b'\n');
    }
    Ok(result)
}

fn decode(bytes: &[u8]) -> io::Result<Loaded> {
    let mut values = BTreeMap::new();
    let mut warnings = Vec::new();
    let mut raw_values = BTreeMap::new();
    let mut version_count = 0;
    for (i, bytes) in bytes.split(|b| *b == b'\n').enumerate() {
        let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
        let line = String::from_utf8_lossy(bytes);
        if std::str::from_utf8(bytes).is_err() {
            warnings.push(format!("line {}: invalid UTF-8", i + 1));
        }
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            if k == "version" {
                version_count += 1;
            }
            if let Some(pos) = bytes.iter().position(|b| *b == b'=') {
                raw_values.insert(k.to_string(), bytes[pos + 1..].to_vec());
            }
            let v = if v.contains('\u{fffd}') && std::str::from_utf8(bytes).is_err() {
                "%"
            } else {
                v
            };
            if k.is_empty() || values.insert(k.to_owned(), v.to_owned()).is_some() {
                warnings.push(format!("line {}: empty or duplicate field", i + 1));
            }
        } else {
            warnings.push(format!("line {}: expected name=value", i + 1));
        }
    }
    let parsed_version = values.remove("version").and_then(|v| v.parse::<u32>().ok());
    let writable = parsed_version.is_some() && version_count == 1;
    let version = parsed_version.unwrap_or(VERSION);
    if !writable {
        warnings.push("missing or invalid settings schema version; loaded read-only".into());
    }
    if writable && version > VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported settings schema version {version}"),
        ));
    }
    if writable && version == 0 {
        warnings.push("migrated settings schema version 0 to 1".into());
    }
    let has_keys = values.contains_key("keys");
    let mut s = Settings::default();
    let mut invalid = BTreeMap::new();
    macro_rules! field {
        ($name:literal, $parse:expr, $target:expr) => {
            if let Some(raw) = values.remove($name) {
                let parsed = unescape(&raw).and_then($parse);
                if let Some(v) = parsed {
                    $target = v;
                } else {
                    if let Some(original) = raw_values.get($name) {
                        invalid.insert($name.to_owned(), original.clone());
                    }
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
    field!(
        "keys",
        |v: String| {
            let p = KeyTable::parse(&v);
            warnings.extend(p.errors.iter().map(|e| format!("keys: {e}")));
            Some(p.table)
        },
        s.keys
    );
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
        |v: String| Some(if v.is_empty() { None } else { Some(v) }),
        s.folder_copy.screenshots_folder
    );
    field!(
        "recordings_folder",
        |v: String| Some(if v.is_empty() { None } else { Some(v) }),
        s.folder_copy.recordings_folder
    );
    field!(
        "filename_template",
        |v: String| if v.is_empty() { None } else { Some(v) },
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
    for (name, raw) in &raw_values {
        if values.contains_key(name) && std::str::from_utf8(raw).is_err() {
            invalid.insert(name.clone(), raw.clone());
        }
    }
    let mut loaded = Loaded {
        settings: s,
        warnings,
        extra: values,
        version,
        writable,
        has_keys,
        invalid,
        baseline: BTreeMap::new(),
    };
    loaded.baseline = encode_fields(&loaded)?;
    Ok(loaded)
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
            if width == 0 || height == 0 || parts.next().is_some() {
                return None;
            }
            Some(Preset {
                name,
                width,
                height,
                aspect_ratio,
            })
        })
        .collect()
}
fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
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
                FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
                FindCloseChangeNotification, FindFirstChangeNotificationW,
                FindNextChangeNotification, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
                MoveFileExW,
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
        pub fn acquire(dir: &Path) -> io::Result<Self> {
            let normalized = fs::canonicalize(dir)?.to_string_lossy().to_lowercase();
            let mut hash = 0xcbf29ce484222325u64;
            for b in normalized.bytes() {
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
    pub fn watch(dir: &Path) -> io::Result<Watcher> {
        let dir = wide(dir.as_os_str());
        // SAFETY: the path is terminated; the returned notification handle is owned by Watcher.
        let handle = unsafe {
            FindFirstChangeNotificationW(
                PCWSTR(dir.as_ptr()),
                false,
                FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE,
            )
        }
        .map_err(error)?;
        Ok(Watcher(handle))
    }
    /// Directory change notification; rearm before reloading to avoid missing an intervening edit.
    pub struct Watcher(HANDLE);
    impl Watcher {
        pub fn raw_handle(&self) -> isize {
            self.0.0 as isize
        }
        pub fn wait(&self, timeout_ms: u32) -> io::Result<bool> {
            // SAFETY: the handle stays valid for the lifetime of self.
            match unsafe { WaitForSingleObject(self.0, timeout_ms) } {
                WAIT_OBJECT_0 => Ok(true),
                WAIT_TIMEOUT => Ok(false),
                _ => Err(io::Error::last_os_error()),
            }
        }
        pub fn rearm(&self) -> io::Result<()> {
            // SAFETY: self owns a valid notification handle.
            unsafe { FindNextChangeNotification(self.0) }.map_err(error)
        }
    }
    impl Drop for Watcher {
        fn drop(&mut self) {
            unsafe {
                let _ = FindCloseChangeNotification(self.0);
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
        pub fn acquire(_: &Path) -> io::Result<Self> {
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

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use mdcap_model::keytable::{After, Key, KeyCode, Mode, Problem, Row};
    use std::sync::atomic::{AtomicU64, Ordering};
    static SERIAL: AtomicU64 = AtomicU64::new(0);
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
                s.folder_copy.screenshots_folder = Some("C:\\resim\n%Türkçe".into());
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
        fs::write(f.0.join("keys.txt"), "F2 = select\n").unwrap();
        assert_eq!(store.load().unwrap().settings.keys, loaded.settings.keys);
        assert!(
            fs::read_to_string(store.path())
                .unwrap()
                .contains("nonsense")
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
        fs::write(store.path(), "version=0\ntheme=dark\n").unwrap();
        fs::write(f.0.join("keys.txt"), "F2 = select\n").unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.settings.keys.rows()[0].key.code, KeyCode::F2);
        assert_eq!(loaded.settings.theme, Theme::Dark);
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
        fs::write(store.path(), "version=0\ntheme=dark\nrecord_rate=bad\nexclude_pins=false\nfuture=keep%20this\ninvalid line\n").unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.settings.theme, Theme::Dark);
        assert_eq!(loaded.settings.recording.frame_rate, FrameRate::Fps60);
        assert!(!loaded.settings.exclude_pins);
        assert!(loaded.warnings.len() >= 3);
        let migrated = fs::read_to_string(store.path()).unwrap();
        assert!(migrated.contains("version=1"));
        assert!(migrated.contains("future=keep%20this"));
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
    fn invalid_fields_are_preserved_until_changed_or_explicitly_reset() {
        let f = Fixture::new();
        let store = f.store();
        let raw = b"version=1\nkeys=F1 = select%0ABAD%QZ\ntheme=d%ZZ\nrecord_rate=bogus\nexclude_pins=\xff\n";
        fs::write(store.path(), raw).unwrap();
        store.update(|s| s.start_with_windows = false).unwrap();
        let result = fs::read(store.path()).unwrap();
        for field in [
            b"keys=F1 = select%0ABAD%QZ".as_slice(),
            b"theme=d%ZZ",
            b"record_rate=bogus",
            b"exclude_pins=\xff",
        ] {
            assert!(
                result.windows(field.len()).any(|w| w == field),
                "missing {field:?}"
            );
        }
        store.update(|s| s.theme = Theme::Dark).unwrap();
        store
            .update_resetting(&["keys", "record_rate"], |_| {})
            .unwrap();
        let result = fs::read(store.path()).unwrap();
        assert!(
            !result
                .windows(b"keys=F1 = select%0ABAD%QZ".len())
                .any(|w| w == b"keys=F1 = select%0ABAD%QZ")
        );
        assert!(
            result
                .windows(b"theme=dark".len())
                .any(|w| w == b"theme=dark")
        );
        assert!(
            result
                .windows(b"record_rate=60".len())
                .any(|w| w == b"record_rate=60")
        );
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
            fs::write(store.path(), &data).unwrap();
            assert!(!store.load().unwrap().warnings.is_empty());
            assert!(store.update(|s| s.theme = Theme::Light).is_err());
            assert_eq!(fs::read_to_string(store.path()).unwrap(), data);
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
        store.load().unwrap();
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
        store.load().unwrap();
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
