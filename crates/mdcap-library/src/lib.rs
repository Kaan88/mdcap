//! The screenshot library and its flat PNG exports. Call from a file worker.
//! Deliberately not here: retention policy, capture timing, and the clipboard.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use mdcap_model::{
    geom::Rect,
    ids::{CaptureId, Ids},
    journal::{self, CaptureKind, Record},
    names::{self, Fields},
};
use mdshared_text::image::{self, Image};

const TEMPLATE: &str = "{yyyy}-{MM}-{dd} {HH}.{mm}.{ss} {program}";

/// Immutable metadata recorded from the capture. Rectangles are in desktop device pixels.
pub struct Shot<'a> {
    /// Unix timestamp in milliseconds.
    pub time_ms: u64,
    /// Local date and time, source program and title for the file and journal.
    pub fields: Fields,
    /// Virtual desktop bounds.
    pub bounds: Rect,
    /// The cursor tip in desktop coordinates.
    pub pointer: (i32, i32),
    /// Additional plain-text lines describing display geometry and scale.
    pub displays: &'a str,
    /// Areas covered by a display, excluding gaps in the virtual desktop.
    pub coverage: &'a [Rect],
    /// Pointer appearance, kept separately from the original, when supplied by the system.
    pub cursor: Option<&'a Image>,
}

/// A screenshot with both its original and its creation record on disk.
pub struct Stored {
    /// Id allocated under the journal lock.
    pub id: CaptureId,
    /// Directory holding the original and metadata.
    pub directory: PathBuf,
}

/// Builds a straight RGBA crop, with transparent pixels between displays.
pub fn picture(pixels: &[u32], bounds: Rect, crop: Rect, coverage: &[Rect]) -> io::Result<Image> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid bitmap dimensions or crop",
        )
    };
    let len = (bounds.w as usize)
        .checked_mul(bounds.h as usize)
        .ok_or_else(invalid)?;
    if crop.is_empty()
        || bounds.is_empty()
        || len != pixels.len()
        || bounds.intersect(crop) != Some(crop)
    {
        return Err(invalid());
    }
    let x = (crop.x - bounds.x) as usize;
    let y = (crop.y - bounds.y) as usize;
    let width = crop.w as usize;
    let height = crop.h as usize;
    let stride = bounds.w as usize;
    let bytes = width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(invalid)?;
    let mut rgba = vec![0; bytes];
    for region in coverage.iter().filter_map(|r| r.intersect(crop)) {
        let offset_x = (region.x - crop.x) as usize;
        let offset_y = (region.y - crop.y) as usize;
        let span = region.w as usize;
        for row in offset_y..offset_y + region.h as usize {
            let input = (y + row) * stride + x + offset_x;
            let output = (row * width + offset_x) * 4;
            for (&pixel, dst) in pixels[input..input + span]
                .iter()
                .zip(rgba[output..output + span * 4].as_chunks_mut::<4>().0)
            {
                let [b, g, r, _] = pixel.to_le_bytes();
                dst.copy_from_slice(&[r, g, b, 255]);
            }
        }
    }
    Image::new(crop.w as u32, crop.h as u32, rgba).ok_or_else(invalid)
}

/// Encodes an RGBA image with the toolkit's deflate writer and adds the sRGB chunk before IDAT.
pub fn png(picture: &Image) -> io::Result<Vec<u8>> {
    let mut bytes = image::encode_png(picture);
    if bytes.len() < 33 || &bytes[12..16] != b"IHDR" {
        return Err(io::Error::other("PNG encoder did not write a header"));
    }
    // Rendering intent 0 (perceptual), with the PNG CRC of the chunk name and the intent byte.
    bytes.splice(33..33, *b"\0\0\0\x01sRGB\0\xae\xce\x1c\xe9");
    Ok(bytes)
}

/// Decodes a test PNG and compares every RGBA pixel with the corresponding frozen crop.
pub fn verify(
    path: &Path,
    pixels: &[u32],
    bounds: Rect,
    crop: Rect,
    coverage: &[Rect],
) -> io::Result<()> {
    let expected = picture(pixels, bounds, crop, coverage)?;
    verify_image(path, &expected)
}

/// Checks every decoded channel against the selected picture.
pub fn verify_image(path: &Path, expected: &Image) -> io::Result<()> {
    let decoded =
        image::decode(&fs::read(path)?, image::Limits::DEFAULT).map_err(io::Error::other)?;
    if (decoded.width, decoded.height, decoded.rgba.as_slice())
        != (expected.width, expected.height, expected.rgba.as_slice())
    {
        return Err(io::Error::other(
            "The written PNG differs from the frozen bitmap",
        ));
    }
    Ok(())
}

/// Returns the per-user library root. No directory is created by this query.
pub fn default_root() -> io::Result<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|path| !path.is_empty())
        .map(|path| PathBuf::from(path).join("mdcap").join("library"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "LOCALAPPDATA is unavailable"))
}

/// Publishes the original and metadata, then appends and flushes the journal creation record.
pub fn store(root: &Path, shot: &Shot<'_>, pixels: &[u32]) -> io::Result<Stored> {
    store_with(root, shot, pixels, |_| Ok(()))
}

fn store_with(
    root: &Path,
    shot: &Shot<'_>,
    pixels: &[u32],
    checkpoint: impl Fn(Stage) -> io::Result<()>,
) -> io::Result<Stored> {
    fs::create_dir_all(root)?;
    let f = &shot.fields;
    let day = root
        .join(format!("{:04}", f.year))
        .join(format!("{:02}", f.month))
        .join(format!("{:02}", f.day));
    fs::create_dir_all(&day)?;
    let reservation_dir = root.join("tmp");
    fs::create_dir_all(&reservation_dir)?;
    let (id, directory, reservation_path, reservation) = {
        let _lock = lock(root)?;
        let (_, bytes) = journal(root)?;
        let folded = journal::replay(&String::from_utf8_lossy(&bytes));
        if folded.newer_than_known {
            return Err(io::Error::other(
                "The capture journal belongs to a newer mdcap",
            ));
        }
        let high = root.join("id-high-water");
        let reserved = match fs::read_to_string(&high) {
            Ok(text) => Some(
                CaptureId::parse(text.trim())
                    .ok_or_else(|| io::Error::other("Invalid capture id high-water mark"))?,
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let mut ids = folded
            .highest_id
            .into_iter()
            .chain(reserved)
            .max()
            .map_or_else(Ids::new, Ids::resume);
        let id = ids.next(shot.time_ms);
        let directory = day.join(format!(
            "{:02}{:02}{:02}-{}",
            f.hour,
            f.minute,
            f.second,
            id.to_text()
        ));
        let relative = directory.strip_prefix(root).map_err(io::Error::other)?;
        let reservation_path = reservation_dir.join(format!("{}.pending", id.to_text()));
        replace_small(&high, id.to_text().as_bytes())?;
        checkpoint(Stage::HighWater)?;
        let mut reservation = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&reservation_path)?;
        reservation.lock()?;
        reservation.write_all(relative.to_string_lossy().as_bytes())?;
        reservation.sync_all()?;
        sync_dir(&reservation_dir)?;
        (id, directory, reservation_path, reservation)
    };
    checkpoint(Stage::Reserved)?;
    fs::create_dir(&directory)?;
    checkpoint(Stage::Directory)?;
    let png = png(&picture(pixels, shot.bounds, shot.bounds, shot.coverage)?)?;
    let data = format!(
        "id={}\ntime_ms={}\nkind=screenshot\nsource={}\ntitle={}\nregion={}\npointer={},{}\nhdr=sdr-gdi\n{}",
        id.to_text(),
        shot.time_ms,
        clean(&f.app),
        clean(&f.title),
        rect_text(shot.bounds),
        shot.pointer.0,
        shot.pointer.1,
        shot.displays
    );
    write_new(&directory.join("original.png"), &png)?;
    checkpoint(Stage::Original)?;
    if let Some(cursor) = shot.cursor {
        write_new(&directory.join("pointer.png"), &crate::png(cursor)?)?;
    }
    checkpoint(Stage::Pointer)?;
    write_new(&directory.join("meta.txt"), data.as_bytes())?;
    checkpoint(Stage::Metadata)?;
    for path in directory.ancestors().take_while(|p| *p != root) {
        sync_dir(path)?;
    }
    sync_dir(root)?;
    checkpoint(Stage::Flushed)?;
    {
        let _lock = lock(root)?;
        let (mut journal, bytes) = journal(root)?;
        append(
            &mut journal,
            &bytes,
            [
                Record::Created {
                    id,
                    time_ms: shot.time_ms,
                    kind: CaptureKind::Screenshot,
                    width: shot.bounds.w as u32,
                    height: shot.bounds.h as u32,
                    app: f.app.clone(),
                    title: f.title.clone(),
                    taken: "gdi-sdr".into(),
                    extra: vec![],
                },
                Record::Used {
                    id,
                    used: false,
                    extra: vec![],
                },
            ],
        )?;
    }
    checkpoint(Stage::Journal)?;
    drop(reservation);
    let _ = fs::remove_file(reservation_path);
    Ok(Stored { id, directory })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    HighWater,
    Reserved,
    Directory,
    Original,
    Pointer,
    Metadata,
    Flushed,
    Journal,
}

fn replace_small(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("File needs a parent"))?;
    write_through(parent, path, bytes, true, false)
}

/// Removes abandoned, unjournaled originals and old files created by this writer.
pub fn recover(root: &Path, folder: Option<&Path>) -> io::Result<()> {
    let tmp = root.join("tmp");
    let entries = match fs::read_dir(&tmp) {
        Ok(entries) => Some(entries),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    for entry in entries.into_iter().flatten() {
        let entry = entry?;
        let path = entry.path();
        if !entry.file_type()?.is_file() || path.extension().is_none_or(|ext| ext != "pending") {
            continue;
        }
        let Some(id) = path
            .file_stem()
            .and_then(|id| id.to_str())
            .and_then(CaptureId::parse)
        else {
            continue;
        };
        let journal_lock = lock(root)?;
        let Ok(mut reservation) = OpenOptions::new().read(true).write(true).open(&path) else {
            continue;
        };
        match reservation.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => continue,
            Err(error) => return Err(error.into()),
        }
        let mut relative_path = String::new();
        reservation.read_to_string(&mut relative_path)?;
        let committed = {
            let (mut journal, bytes) = journal(root)?;
            let state = journal::replay(&String::from_utf8_lossy(&bytes));
            if state.newer_than_known {
                return Err(io::Error::other(
                    "The capture journal belongs to a newer mdcap",
                ));
            }
            let capture = state.get(id);
            if capture.is_some_and(|capture| capture.used && capture.extras.used.is_empty()) {
                // A torn creation batch can leave just Created, whose model default is used.
                append(
                    &mut journal,
                    &bytes,
                    [Record::Used {
                        id,
                        used: false,
                        extra: vec![],
                    }],
                )?;
            }
            capture.is_some()
        };
        drop(journal_lock);
        if !committed && let Some(relative) = reserved_path(&relative_path, id) {
            remove_orphan(&root.join(relative))?;
        }
        drop(reservation);
        remove(&path)?;
    }
    let age = Duration::from_secs(60);
    for path in [root, tmp.as_path()] {
        remove_temps(path, age)?;
    }
    if let Some(folder) = folder {
        let _ = remove_temps(folder, age);
    }
    Ok(())
}

fn reserved_path(text: &str, id: CaptureId) -> Option<&Path> {
    let path = Path::new(text);
    let parts: Vec<_> = path.components().collect();
    let [
        std::path::Component::Normal(y),
        std::path::Component::Normal(m),
        std::path::Component::Normal(d),
        std::path::Component::Normal(leaf),
    ] = parts.as_slice()
    else {
        return None;
    };
    let digits = |part: &std::ffi::OsStr, len| {
        part.to_str()
            .is_some_and(|s| s.len() == len && s.bytes().all(|b| b.is_ascii_digit()))
    };
    if !digits(y, 4) || !digits(m, 2) || !digits(d, 2) {
        return None;
    }
    let (time, suffix) = leaf.to_str()?.split_once('-')?;
    (digits(time.as_ref(), 6) && suffix == id.to_text()).then_some(path)
}

fn remove_orphan(path: &Path) -> io::Result<()> {
    if !path.is_dir() {
        return Ok(());
    }
    for name in ["original.png", "pointer.png", "meta.txt"] {
        remove(&path.join(name))?;
    }
    remove_temps(path, Duration::ZERO)?;
    fs::remove_dir(path)
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn is_temp(name: &str) -> bool {
    name.strip_prefix(".mdcap-")
        .and_then(|s| s.strip_suffix(".tmp"))
        .and_then(|s| s.split_once('-'))
        .is_some_and(|(pid, counter)| pid.parse::<u32>().is_ok() && counter.parse::<u64>().is_ok())
}

fn remove_temps(path: &Path, age: Duration) -> io::Result<()> {
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_file()
            && entry.file_name().to_str().is_some_and(is_temp)
            && entry
                .metadata()?
                .modified()?
                .elapsed()
                .is_ok_and(|elapsed| elapsed >= age)
        {
            let path = entry.path();
            let Ok(file) = OpenOptions::new().read(true).write(true).open(&path) else {
                continue;
            };
            if file.try_lock().is_err() {
                continue;
            }
            match remove(&path) {
                Err(error)
                    if error.kind() == io::ErrorKind::PermissionDenied
                        || error.raw_os_error() == Some(32) => {}
                result => result?,
            }
        }
    }
    Ok(())
}

/// Adds the selected SDR PNG next to the durable hotkey original.
pub fn publish_exact(stored: &Stored, png: &[u8]) -> io::Result<()> {
    write_new(&stored.directory.join("exact.png"), png)?;
    sync_dir(&stored.directory)
}

/// Adds the lossless half-float original without replacing the hotkey PNG.
pub fn publish_hdr(stored: &Stored, jxr: &[u8]) -> io::Result<()> {
    write_new(&stored.directory.join("original.jxr"), jxr)?;
    sync_dir(&stored.directory)
}

/// Records the selection and outcome together. An absent rectangle means the shot was unused.
pub fn finish(
    root: &Path,
    stored: &Stored,
    rect: Option<Rect>,
    outcome: &str,
    export: Option<&Path>,
    picture: &str,
) -> io::Result<()> {
    let selection = rect.map(rect_text).unwrap_or_default();
    let mut meta = OpenOptions::new()
        .append(true)
        .open(stored.directory.join("meta.txt"))?;
    let picture = clean(picture);
    writeln!(
        meta,
        "selection={selection}\noutcome={}\npicture={picture}",
        clean(outcome)
    )?;
    meta.sync_all()?;
    let record = Record::Used {
        id: stored.id,
        used: rect.is_some(),
        extra: vec![
            format!("selection={selection}"),
            format!("outcome={}", clean(outcome)),
            format!("picture={picture}"),
        ],
    };
    let exported = export.map(|path| Record::Exported {
        id: stored.id,
        path: path.to_string_lossy().into_owned(),
        extra: vec![],
    });
    let _lock = lock(root)?;
    let (mut journal, before) = journal(root)?;
    append(&mut journal, &before, [record].into_iter().chain(exported))
}

/// Writes a flat PNG without replacing existing files. Uses the model's default name template.
pub fn save(root: &Path, folder: &Path, fields: &Fields, png: &[u8]) -> io::Result<PathBuf> {
    fs::create_dir_all(folder)?;
    let tmp = root.join("tmp");
    fs::create_dir_all(&tmp)?;
    let shared_volume = same_volume(&tmp, folder);
    let temp_dir = if shared_volume { &tmp } else { folder };
    let stem = names::render(TEMPLATE, fields);
    let mut seen = fs::read_dir(folder)?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let path = entry.path();
            path.extension()
                .filter(|ext| ext.eq_ignore_ascii_case("png"))?;
            Some(path.file_stem()?.to_string_lossy().into_owned())
        })
        .collect::<Vec<_>>();
    loop {
        let existing: Vec<&str> = seen.iter().map(String::as_str).collect();
        let name = names::unique(&stem, &existing);
        let path = folder.join(format!("{name}.png"));
        match write_through(temp_dir, &path, png, false, !shared_volume) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => seen.push(name),
            Err(error) => return Err(error),
        }
    }
}

fn lock(root: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join("journal.lock"))?;
    let start = std::time::Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if start.elapsed() < Duration::from_secs(2) => {
                std::thread::sleep(Duration::from_millis(10))
            }
            Err(error) => return Err(error.into()),
        }
    }
}

fn journal(root: &Path) -> io::Result<(File, Vec<u8>)> {
    let path = root.join("journal.txt");
    let options = &mut OpenOptions::new();
    options.read(true).append(true);
    let mut file = match options.open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let file = options.create_new(true).open(path)?;
            file.sync_all()?;
            file
        }
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    if bytes.is_empty() {
        sync_dir(root)?;
    }
    Ok((file, bytes))
}

fn append(
    file: &mut File,
    prior: &[u8],
    records: impl IntoIterator<Item = Record>,
) -> io::Result<()> {
    let mut lines = if prior.is_empty() {
        journal::header()
    } else if journal::needs_newline_before_append(prior) {
        "\n".into()
    } else {
        String::new()
    };
    for record in records {
        lines.push_str(&journal::encode(&record));
    }
    file.write_all(lines.as_bytes())?;
    file.sync_all()
}

fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "File needs a parent"))?;
    write_through(parent, path, bytes, false, false)
}

fn write_through(
    parent: &Path,
    path: &Path,
    bytes: &[u8],
    replace: bool,
    hidden: bool,
) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let (temp, mut file) = loop {
        let temp = parent.join(format!(
            ".mdcap-{}-{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        match create_temp(&temp, hidden) {
            Ok(file) => break (temp, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    };
    let result = file
        .lock()
        .and_then(|()| file.write_all(bytes))
        .and_then(|()| file.sync_all());
    let result = result.and_then(|()| publish(&temp, path, replace));
    drop(file);
    let _ = fs::remove_file(&temp);
    result?;
    if hidden {
        reveal(path)?;
    }
    Ok(())
}

#[cfg(windows)]
fn publish(temp: &Path, path: &Path, replace: bool) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        Win32::Storage::FileSystem::{
            MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        },
        core::PCWSTR,
    };
    let temp: Vec<_> = temp.as_os_str().encode_wide().chain([0]).collect();
    let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    if temp[..temp.len() - 1].contains(&0) || path[..path.len() - 1].contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid Windows path",
        ));
    }
    // SAFETY: Both terminated strings are live. Callers stage on the same volume and explicitly choose whether to overwrite.
    unsafe {
        MoveFileExW(
            PCWSTR(temp.as_ptr()),
            PCWSTR(path.as_ptr()),
            if replace {
                MOVEFILE_WRITE_THROUGH | MOVEFILE_REPLACE_EXISTING
            } else {
                MOVEFILE_WRITE_THROUGH
            },
        )
    }
    .map_err(|error| {
        if error.code().0 as u32 >> 16 == 0x8007 {
            io::Error::from_raw_os_error(error.code().0 & 0xffff)
        } else {
            io::Error::other(error)
        }
    })
}

#[cfg(not(windows))]
fn publish(temp: &Path, path: &Path, replace: bool) -> io::Result<()> {
    if replace {
        fs::rename(temp, path)
    } else {
        fs::hard_link(temp, path)
    }
}

fn clean(value: &str) -> String {
    value.replace(['\r', '\n', '\0'], " ")
}

fn rect_text(rect: Rect) -> String {
    format!("{},{},{},{}", rect.x, rect.y, rect.w, rect.h)
}

#[cfg(windows)]
mod disk;
#[cfg(windows)]
mod paths;
#[cfg(windows)]
use disk::{create_temp, reveal, same_volume, sync_dir};
#[cfg(not(windows))]
mod disk {
    use super::*;
    pub(super) fn create_temp(path: &Path, _: bool) -> io::Result<File> {
        File::create_new(path)
    }
    pub(super) fn reveal(_: &Path) -> io::Result<()> {
        Ok(())
    }
    pub(super) fn same_volume(a: &Path, b: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(a)
            .ok()
            .zip(fs::metadata(b).ok())
            .is_some_and(|(a, b)| a.dev() == b.dev())
    }
    pub(super) fn sync_dir(path: &Path) -> io::Result<()> {
        File::open(path)?.sync_all()
    }
}
#[cfg(not(windows))]
use disk::{create_temp, reveal, same_volume, sync_dir};
#[cfg(windows)]
pub use paths::{default_folder, local_fields};

#[cfg(test)]
mod tests {
    use super::*;

    fn test_root(label: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "test-{label}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ))
    }

    fn sample(bounds: Rect, coverage: &[Rect]) -> Shot<'_> {
        Shot {
            time_ms: 10,
            fields: Fields {
                year: 2026,
                month: 12,
                day: 4,
                ..Fields::default()
            },
            bounds,
            pointer: (0, 0),
            displays: "",
            coverage,
            cursor: None,
        }
    }

    #[test]
    fn gaps_are_transparent_in_original_and_in_offset_crops() {
        let bounds = Rect::new(-2, 0, 4, 2);
        let displays = [Rect::new(-2, 0, 2, 1), Rect::new(0, 1, 2, 1)];
        let pixels = [0x123456; 8];
        let crop = Rect::new(-1, 0, 2, 2);
        let picture = picture(&pixels, bounds, crop, &displays).unwrap();
        assert_eq!(
            picture.rgba,
            [18, 52, 86, 255, 0, 0, 0, 0, 0, 0, 0, 0, 18, 52, 86, 255]
        );
        let path = test_root("gaps");
        let stored = store(&path, &sample(bounds, &displays), &pixels).unwrap();
        verify(
            &stored.directory.join("original.png"),
            &pixels,
            bounds,
            bounds,
            &displays,
        )
        .unwrap();
        fs::remove_dir_all(path).unwrap();
    }

    const STAGES: [Stage; 8] = [
        Stage::HighWater,
        Stage::Reserved,
        Stage::Directory,
        Stage::Original,
        Stage::Pointer,
        Stage::Metadata,
        Stage::Flushed,
        Stage::Journal,
    ];

    #[test]
    fn crash_child() {
        let Ok(stage) = std::env::var("MDCAP_LIBRARY_CRASH") else {
            return;
        };
        let root = PathBuf::from(std::env::var_os("MDCAP_LIBRARY_CRASH_DIR").unwrap());
        let bounds = Rect::new(0, 0, 1, 1);
        let mut shot = sample(bounds, std::slice::from_ref(&bounds));
        let cursor = Image::new(1, 1, vec![2, 3, 4, 255]).unwrap();
        shot.cursor = Some(&cursor);
        store_with(&root, &shot, &[0x123456], |step| {
            if format!("{step:?}") == stage {
                std::process::exit(79);
            }
            Ok(())
        })
        .unwrap();
        panic!("Missed crash checkpoint {stage}");
    }

    #[test]
    fn startup_recovers_crashes_without_reusing_an_id() {
        let bounds = Rect::new(0, 0, 1, 1);
        let shot = sample(bounds, std::slice::from_ref(&bounds));
        let parent = test_root("crash");
        for stage in STAGES {
            let root = parent.join(format!("{stage:?}"));
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "tests::crash_child"])
                .env("MDCAP_LIBRARY_CRASH", format!("{stage:?}"))
                .env("MDCAP_LIBRARY_CRASH_DIR", &root)
                .output()
                .unwrap();
            assert_eq!(child.status.code(), Some(79), "{stage:?}: {child:?}");
            let journal_path = root.join("journal.txt");
            let original_id =
                CaptureId::parse(&fs::read_to_string(root.join("id-high-water")).unwrap()).unwrap();
            let day = root.join("2026/12/04");
            let orphan = day.join(format!("000000-{original_id}"));
            if orphan.exists() && stage != Stage::Journal {
                fs::write(orphan.join(".mdcap-1-7.tmp"), b"partial").unwrap();
            }
            recover(&root, None).unwrap();
            let committed = stage == Stage::Journal;
            assert_eq!(orphan.exists(), committed, "{stage:?}");
            assert_eq!(fs::read_dir(root.join("tmp")).unwrap().count(), 0);
            let replay = journal::replay(&fs::read_to_string(&journal_path).unwrap());
            assert_eq!(replay.get(original_id).is_some(), committed);
            assert_eq!(replay.damaged, 0);
            let next = store(&root, &shot, &[0]).unwrap();
            assert!(next.id > original_id);
            assert_eq!(
                fs::read_dir(day).unwrap().count(),
                1 + usize::from(committed)
            );
        }
        fs::remove_dir_all(parent).unwrap();
    }

    #[test]
    fn recovery_repairs_used_default_after_a_torn_creation_batch() {
        let root = test_root("torn-creation");
        let bounds = Rect::new(0, 0, 1, 1);
        let shot = sample(bounds, std::slice::from_ref(&bounds));
        let result = store_with(&root, &shot, &[12], |stage| {
            if stage == Stage::Journal {
                Err(io::Error::other("interrupted"))
            } else {
                Ok(())
            }
        });
        assert!(result.is_err());
        let path = root.join("journal.txt");
        let text = fs::read_to_string(&path).unwrap();
        let mut lines = text.lines();
        let head = lines.next().unwrap();
        let creation = lines.next().unwrap();
        fs::write(&path, format!("{head}\n{creation}\ntorn")).unwrap();
        recover(&root, None).unwrap();
        let state = journal::replay(&fs::read_to_string(path).unwrap());
        assert_eq!(state.damaged, 1);
        assert_eq!(state.captures.len(), 1);
        assert!(!state.captures[0].used);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn startup_never_removes_an_original_with_a_live_reservation() {
        let root = test_root("live");
        let bounds = Rect::new(0, 0, 1, 1);
        let shot = sample(bounds, std::slice::from_ref(&bounds));
        let stored = store_with(&root, &shot, &[17], |stage| {
            if stage == Stage::Original {
                recover(&root, None)?;
                assert_eq!(fs::read_dir(root.join("tmp"))?.count(), 1);
            }
            Ok(())
        })
        .unwrap();
        assert!(stored.directory.join("original.png").is_file());
        assert_eq!(fs::read_dir(root.join("tmp")).unwrap().count(), 0);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_export_stages_on_the_same_volume_and_clears_the_fallback_hidden_attribute() {
        use std::os::windows::fs::MetadataExt;
        let root = test_root("staging");
        let tmp = root.join("tmp");
        let exports = root.join("exports");
        fs::create_dir_all(&tmp).unwrap();
        fs::create_dir_all(&exports).unwrap();
        assert!(same_volume(&tmp, &exports));
        let path = exports.join("test.png");
        let hidden = create_temp(&exports.join(".mdcap-1-1.tmp"), true).unwrap();
        assert_ne!(hidden.metadata().unwrap().file_attributes() & 2, 0);
        drop(hidden);
        write_through(&exports, &path, b"test", false, true).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"test");
        assert_eq!(fs::metadata(&path).unwrap().file_attributes() & 2, 0);
        assert!(default_root().unwrap().ends_with("mdcap/library"));
        assert!(default_folder().unwrap().is_absolute());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cleanup_removes_only_old_files_named_by_our_writer() {
        let root = test_root("clean");
        fs::create_dir_all(&root).unwrap();
        for name in [
            ".mdcap-1-42.tmp",
            ".mdcap-1-43.tmp",
            ".mdcap-foreign.tmp",
            "keep.tmp",
        ] {
            fs::write(root.join(name), []).unwrap();
        }
        File::options()
            .write(true)
            .open(root.join(".mdcap-1-42.tmp"))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(61))
            .unwrap();
        recover(&root, None).unwrap();
        assert!(!root.join(".mdcap-1-42.tmp").exists());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 3);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_negative_origin_crop_round_trips_as_opaque_srgb() {
        let bounds = Rect::new(-1, -2, 2, 2);
        assert!(picture(&[0; 4], bounds, Rect::new(2, 0, 1, 1), &[bounds]).is_err());
        let shot = picture(
            &[0x123456, 0xffffff, 0xfedeab, 0],
            bounds,
            Rect::new(-1, -1, 2, 1),
            &[bounds],
        )
        .unwrap();
        let bytes = png(&shot).unwrap();
        assert_eq!(&bytes[37..42], b"sRGB\0");
        let decoded = image::decode(&bytes, image::Limits::DEFAULT).unwrap();
        assert_eq!(decoded.rgba, [254, 222, 171, 255, 0, 0, 0, 255]);
    }

    #[test]
    fn two_writers_resume_ids_and_leave_a_torn_tail_readable() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "library-test-{}-{:?}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
        fs::create_dir_all(&path).unwrap();
        fs::write(
            path.join("journal.txt"),
            format!("{}torn", journal::header()),
        )
        .unwrap();
        let bounds = Rect::new(0, 0, 1, 1);
        let shot = Shot {
            time_ms: 10,
            fields: Fields {
                year: 2026,
                month: 12,
                day: 4,
                ..Fields::default()
            },
            bounds,
            pointer: (0, 0),
            displays: "",
            coverage: &[bounds],
            cursor: None,
        };
        let barrier = std::sync::Barrier::new(2);
        let (a, b) = std::thread::scope(|scope| {
            let a = scope.spawn(|| {
                barrier.wait();
                store(&path, &shot, &[0xff11ee]).unwrap()
            });
            barrier.wait();
            let b = store(&path, &shot, &[0xff11ee]).unwrap();
            (a.join().unwrap(), b)
        });
        assert_ne!(a.id, b.id);
        let folder = path.join("flat");
        let bytes = fs::read(a.directory.join("original.png")).unwrap();
        verify(
            &a.directory.join("original.png"),
            &[0xff11ee],
            bounds,
            bounds,
            &[bounds],
        )
        .unwrap();
        assert!(
            verify(
                &a.directory.join("original.png"),
                &[0],
                bounds,
                bounds,
                &[bounds]
            )
            .is_err()
        );
        let export = save(&path, &folder, &shot.fields, &bytes).unwrap();
        assert_ne!(export, save(&path, &folder, &shot.fields, &bytes).unwrap());
        publish_exact(&a, &bytes).unwrap();
        publish_hdr(&a, b"encoded image").unwrap();
        assert_eq!(
            fs::read(a.directory.join("original.jxr")).unwrap(),
            b"encoded image"
        );
        assert_eq!(fs::read(a.directory.join("original.png")).unwrap(), bytes);
        assert_eq!(fs::read(a.directory.join("exact.png")).unwrap(), bytes);
        finish(
            &path,
            &a,
            Some(bounds),
            "saved",
            Some(&export),
            "GDI copy used",
        )
        .unwrap();
        finish(&path, &b, None, "cancelled", None, "unused").unwrap();
        let replay = journal::replay(&fs::read_to_string(path.join("journal.txt")).unwrap());
        assert_eq!(replay.damaged, 1);
        assert_eq!(replay.captures.len(), 2);
        assert!(replay.get(a.id).unwrap().used);
        assert!(!replay.get(b.id).unwrap().used);
        fs::remove_dir_all(path).unwrap();
    }
}
