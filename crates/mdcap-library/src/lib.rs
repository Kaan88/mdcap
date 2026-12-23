//! The screenshot library and its flat PNG exports. Call from a file worker.
//! Deliberately not here: capture timing and the clipboard. The cleaning rule is in
//! mdcap-model; `retention` applies it and is the only code here that deletes unasked. What
//! the user deletes and stars in the library's page is in `acts`.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use mdcap_model::{
    geom::Rect,
    ids::{CaptureId, Ids},
    journal::{self, CaptureKind, Record},
    names::{self, Fields},
};
use mdshared_text::image::{self, Image};

pub mod annotations;
#[cfg(windows)]
pub mod handoff;

const TEMPLATE: &str = "{yyyy}-{MM}-{dd} {HH}.{mm}.{ss} {program}";
/// The line a screenshot's final `used` record and its `meta.txt` carry when the user closed
/// the overlay themselves (Esc, right click, the close button). Only such a capture has the
/// shorter "not used" lifetime; an overlay that was lost, a crash or a recovery never writes it.
pub const USER_CANCEL: &str = "cancel=user";
const CAPTURE_CLEANUP_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const COMPRESSED_ORIGINAL_TAG: &[u8] = b"mdcap-compression\0deflate";
const COMPRESSED_ORIGINAL_CHUNK: &[u8] =
    b"\0\0\0\x19tEXtmdcap-compression\0deflate\xf8\x56\xbe\xee";

/// Immutable metadata recorded from the capture. Rectangles are in desktop device pixels.
pub struct Shot<'a> {
    /// Unix timestamp in milliseconds.
    pub time_ms: u64,
    /// Local date and time, source program and title for the file and journal.
    pub fields: Fields,
    /// Virtual desktop bounds.
    pub bounds: Rect,
    /// The cursor tip in desktop coordinates.
    pub pointer: Option<(i32, i32)>,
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
    /// Commit phase durations in microseconds: reservation, PNG encoding, files, and journal.
    pub commit_us: [u128; 4],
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

/// Reads back the last finished screenshot region for the current display layout.
pub fn last_region(
    root: &Path,
    displays: &[mdcap_model::overlay::RegionDisplay],
) -> io::Result<Option<mdcap_model::overlay::RepeatRegion>> {
    let bytes = match fs::read(root.join("journal.txt")) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    Ok(mdcap_model::overlay::last_region(
        &journal::replay(&String::from_utf8_lossy(&bytes)),
        displays,
    ))
}

/// Journals an explicit discard before removing files owned by a fresh shot.
pub fn discard(root: &Path, stored: &Stored) -> io::Result<()> {
    let relative = stored
        .directory
        .strip_prefix(root)
        .map_err(io::Error::other)?;
    let relative = relative
        .to_str()
        .filter(|path| reserved_path(path, stored.id).is_some())
        .ok_or_else(|| io::Error::other("Invalid discard path"))?;
    let tmp = root.join("tmp");
    let marker = tmp.join(format!("{}.discard", stored.id));
    {
        let _lock = lock(root)?;
        replace_small(&marker, relative.as_bytes())?;
        sync_dir(&tmp)?;
        let (mut file, prior) = journal_tail(root)?;
        append(
            &mut file,
            &prior,
            [Record::Deleted {
                id: stored.id,
                extra: vec![],
            }],
        )?;
    }
    remove_discarded(root, &stored.directory)?;
    remove(&marker)
}

fn remove_discarded(root: &Path, directory: &Path) -> io::Result<()> {
    if !safe_capture_directory(root, directory)? {
        return Ok(());
    }
    // A discarded screenshot loses every file a screenshot's writers may have given it.
    for name in owned::SCREENSHOT {
        remove(&directory.join(name))?;
    }
    annotations::remove_sidecars(directory)?;
    remove_temps(directory, Duration::ZERO)?;
    match fs::remove_dir(directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Publishes the original and metadata, then appends and flushes the journal creation record.
pub fn store(root: &Path, shot: &Shot<'_>, pixels: &[u32]) -> io::Result<Stored> {
    store_with(root, shot, pixels, false, |_| Ok(()))
}

/// Commits a valid sRGB PNG with no DEFLATE compression on the critical path.
pub fn store_fast(root: &Path, shot: &Shot<'_>, pixels: &[u32]) -> io::Result<Stored> {
    store_with(root, shot, pixels, true, |_| Ok(()))
}

fn fast_png(picture: &Image) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(picture.rgba.len() + 65536);
    let mut encoder = png::Encoder::new(&mut bytes, picture.width, picture.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_compression(png::Compression::NoCompression);
    encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    let mut writer = encoder.write_header().map_err(io::Error::other)?;
    writer
        .write_image_data(&picture.rgba)
        .map_err(io::Error::other)?;
    writer.finish().map_err(io::Error::other)?;
    Ok(bytes)
}

/// Replaces the already durable PNG atomically with the compressed edition.
pub fn compress_original(stored: &Stored, image: &Image) -> io::Result<()> {
    let path = stored.directory.join(crate::owned::ORIGINAL);
    let durable = fs::read(&path)?;
    let before = decode_original(&durable)?;
    replace_compressed_original(&stored.directory, &durable, &before, image, None)
}

fn decode_original(bytes: &[u8]) -> io::Result<Image> {
    image::decode(bytes, image::Limits::DEFAULT).map_err(io::Error::other)
}

fn compress_recovered_original(
    directory: &Path,
    durable: &[u8],
    deadline: Instant,
) -> io::Result<()> {
    if Instant::now() >= deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Adopted compression budget expired",
        ));
    }
    let before = decode_original(durable)?;
    replace_compressed_original(directory, durable, &before, &before, Some(deadline))
}

fn replace_compressed_original(
    directory: &Path,
    durable: &[u8],
    before: &Image,
    image: &Image,
    deadline: Option<Instant>,
) -> io::Result<()> {
    let within_budget = || {
        if deadline.is_some_and(|end| Instant::now() >= end) {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Adopted compression budget expired",
            ))
        } else {
            Ok(())
        }
    };
    within_budget()?;
    let mut candidate = png(image)?;
    if deadline.is_some() {
        candidate.splice(33..33, COMPRESSED_ORIGINAL_CHUNK.iter().copied());
    }
    within_budget()?;
    let after = decode_original(&candidate)?;
    if *before != after {
        return Err(io::Error::other(
            "Compressed original pixels differ from the durable original",
        ));
    }
    within_budget()?;
    if candidate != durable {
        write_through(
            directory,
            &directory.join(crate::owned::ORIGINAL),
            &candidate,
            true,
            false,
        )?;
        sync_dir(directory)?;
    }
    Ok(())
}

fn compression_request(root: &Path, directory: &Path, id: CaptureId) -> io::Result<()> {
    let tmp = root.join("tmp");
    let request = tmp.join(format!("{id}.compress"));
    let directory = directory.strip_prefix(root).map_err(io::Error::other)?;
    let relative = directory.to_string_lossy();
    if reserved_path(&relative, id).is_none() {
        return Err(io::Error::other("Invalid adopted capture path"));
    }
    let check = |path: &Path| {
        if fs::read_to_string(path)?.lines().next() == Some(relative.as_ref()) {
            Ok(())
        } else {
            Err(io::Error::other(
                "compression request names a different directory",
            ))
        }
    };
    match check(&request) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        result => return result,
    }
    match write_new(&request, relative.as_bytes()) {
        Ok(()) => sync_dir(&tmp),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => check(&request),
        Err(error) => Err(error),
    }
}

fn compression_estimate(width: u32, height: u32, file_bytes: u64) -> Duration {
    // Allow 200 ms for setup and I/O, plus 100 ms per megapixel for encoding and verification.
    let pixels = (u64::from(width) * u64::from(height)).max(file_bytes.div_ceil(4));
    Duration::from_millis(200 + pixels.div_ceil(10_000))
}

const MAX_COMPRESSION_ATTEMPTS: u8 = 2;

struct CompressionRequest {
    relative: String,
    attempts: u8,
    measured: Duration,
    in_progress: Option<Duration>,
    end: u64,
    separator: bool,
}

impl CompressionRequest {
    fn read(file: &mut File) -> io::Result<Self> {
        const MAX_REQUEST_BYTES: u64 = 4096;
        let mut text = String::new();
        file.take(MAX_REQUEST_BYTES + 1).read_to_string(&mut text)?;
        if text.len() as u64 > MAX_REQUEST_BYTES {
            return Err(io::Error::other("Compression request is too large"));
        }
        // An older request is just the path. An interrupted statistics append can
        // leave an incomplete final line after the path and prior complete records.
        let end = text.rfind('\n').map_or(text.len(), |at| at + 1);
        let mut lines = text[..end].lines();
        let relative = lines.next().unwrap_or_default().to_owned();
        let mut status = Self {
            relative,
            attempts: 0,
            measured: Duration::ZERO,
            in_progress: None,
            end: end as u64,
            separator: !text[..end].ends_with('\n'),
        };
        for line in lines {
            let (kind, millis) = line
                .split_once('\t')
                .and_then(|(kind, millis)| Some((kind, millis.parse::<u64>().ok()?)))
                .ok_or_else(|| io::Error::other("Invalid compression attempt record"))?;
            let duration = Duration::from_millis(millis);
            match kind {
                "attempt" if status.attempts < MAX_COMPRESSION_ATTEMPTS => {
                    if let Some(limit) = status.in_progress.replace(duration) {
                        status.measured = status.measured.max(limit);
                    }
                    status.attempts += 1;
                }
                "elapsed" if status.in_progress.take().is_some() => {
                    status.measured = status.measured.max(duration);
                }
                _ => return Err(io::Error::other("Unexpected compression attempt record")),
            }
        }
        Ok(status)
    }

    fn estimate(&self, baseline: Duration) -> Duration {
        let observed = self.measured.max(self.in_progress.unwrap_or_default());
        if observed.is_zero() {
            baseline
        } else {
            baseline.max(observed.saturating_add(Duration::from_millis(50)))
        }
    }

    fn record(&mut self, file: &mut File, kind: &str, duration: Duration) -> io::Result<()> {
        // Keep the locked request file in place while committing the attempt.
        file.set_len(self.end)?;
        file.seek(SeekFrom::Start(self.end))?;
        let separator = if self.separator { "\n" } else { "" };
        let line = format!("{separator}{kind}\t{}\n", duration.as_millis());
        file.write_all(line.as_bytes())?;
        file.sync_all()?;
        self.end += line.len() as u64;
        self.separator = false;
        Ok(())
    }
}

fn png_chunks(bytes: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut rest = bytes.get(8..).unwrap_or_default();
    std::iter::from_fn(move || {
        let len = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as usize;
        let (chunk, next) = rest.split_at_checked(len.checked_add(12)?)?;
        rest = next;
        Some((&chunk[4..8], &chunk[8..8 + len]))
    })
}

fn original_needs_compression(bytes: &[u8]) -> io::Result<bool> {
    if png_chunks(bytes).any(|(kind, data)| kind == b"tEXt" && data == COMPRESSED_ORIGINAL_TAG) {
        return Ok(false);
    }
    // An uncompressed PNG uses only stored DEFLATE blocks. IDAT boundaries can split a block.
    let mut zlib = png_chunks(bytes)
        .filter(|(kind, _)| *kind == b"IDAT")
        .flat_map(|(_, data)| data.iter().copied())
        .skip(2);
    let invalid = || io::Error::other("Invalid PNG compression stream");
    loop {
        let header = zlib.next().ok_or_else(invalid)?;
        match (header >> 1) & 3 {
            1 | 2 => return Ok(false),
            3 => return Err(invalid()),
            _ => {}
        }
        let mut lengths = [0; 4];
        for byte in &mut lengths {
            *byte = zlib.next().ok_or_else(invalid)?;
        }
        let len = u16::from_le_bytes([lengths[0], lengths[1]]);
        if len != !u16::from_le_bytes([lengths[2], lengths[3]])
            || (len != 0 && zlib.nth(usize::from(len) - 1).is_none())
        {
            return Err(invalid());
        }
        if header & 1 != 0 {
            return Ok(true);
        }
    }
}

/// Compresses at most one adopted original whose estimated work fits before the deadline.
pub fn compress_one_adopted(root: &Path, deadline: Instant) -> io::Result<()> {
    compress_one_adopted_with(root, deadline, compress_recovered_original)
}

enum CompressionWork {
    Clear,
    Defer,
    Exhausted,
    Encode {
        directory: PathBuf,
        durable: Vec<u8>,
        estimate: Duration,
    },
}

fn prepare_compression(
    root: &Path,
    capture: &journal::Capture,
    status: &CompressionRequest,
    deadline: Instant,
) -> io::Result<CompressionWork> {
    let directory = root.join(
        reserved_path(&status.relative, capture.id)
            .ok_or_else(|| io::Error::other("Invalid adopted compression request"))?,
    );
    if !safe_capture_directory(root, &directory)? {
        return Ok(CompressionWork::Clear);
    }
    let Some(mut original) = open_original(&directory)? else {
        return Ok(CompressionWork::Clear);
    };
    let mut header = [0; 24];
    original.read_exact(&mut header)?;
    let width = u32::from_be_bytes(header[16..20].try_into().expect("PNG width"));
    let height = u32::from_be_bytes(header[20..24].try_into().expect("PNG height"));
    if &header[..16] != b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR"
        || (width, height) != (capture.width, capture.height)
    {
        return Err(io::Error::other(
            "Adopted PNG header differs from the journal",
        ));
    }
    if status.attempts >= MAX_COMPRESSION_ATTEMPTS {
        // The atomic publish can succeed just before the child loses its exit budget.
        original.seek(SeekFrom::Start(33))?;
        let mut marker = [0; COMPRESSED_ORIGINAL_CHUNK.len()];
        return match original.read_exact(&mut marker) {
            Ok(()) if marker == COMPRESSED_ORIGINAL_CHUNK => Ok(CompressionWork::Clear),
            Ok(()) => Ok(CompressionWork::Exhausted),
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                Ok(CompressionWork::Exhausted)
            }
            Err(error) => Err(error),
        };
    }
    let estimate = status.estimate(compression_estimate(
        width,
        height,
        original.metadata()?.len(),
    ));
    if !image::Limits::DEFAULT.allows(width, height)
        || deadline.saturating_duration_since(Instant::now()) < estimate
    {
        return Ok(CompressionWork::Defer);
    }
    original.seek(SeekFrom::Start(0))?;
    let mut durable = Vec::new();
    original.read_to_end(&mut durable)?;
    if !original_needs_compression(&durable)? {
        return Ok(CompressionWork::Clear);
    }
    Ok(CompressionWork::Encode {
        directory,
        durable,
        estimate,
    })
}

fn discard_compression_request(path: &Path, reason: impl std::fmt::Display) {
    eprintln!(
        "Discarding adopted compression request {}: {reason}",
        path.display()
    );
    if let Err(error) = remove(path) {
        log_cleanup_error(path, &error);
    }
}

fn compress_one_adopted_with(
    root: &Path,
    deadline: Instant,
    compress: impl FnOnce(&Path, &[u8], Instant) -> io::Result<()>,
) -> io::Result<()> {
    let tmp = root.join("tmp");
    let entries = match fs::read_dir(&tmp) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut requests = Vec::new();
    for entry in entries {
        if Instant::now() >= deadline {
            break;
        }
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("compress")
            || !entry.file_type()?.is_file()
        {
            continue;
        }
        let Some(id) = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(CaptureId::parse)
        else {
            continue;
        };
        match tmp.join(format!("{id}.pending")).try_exists() {
            Ok(false) => requests.push((id, path)),
            Ok(true) => {}
            Err(error) => log_cleanup_error(&path, &error),
        }
    }
    if requests.is_empty() {
        return Ok(());
    }
    requests.sort_unstable();
    // Pending recovery queues work before releasing its reservation. Quarantine
    // adoption queues under the journal lock, so this snapshot sees its full commit.
    let bytes = {
        let _lock = lock(root)?;
        journal(root)?.1
    };
    let state = journal::replay(&String::from_utf8_lossy(&bytes));
    if state.newer_than_known {
        return Err(io::Error::other(
            "The capture journal belongs to a newer mdcap",
        ));
    }
    for (id, path) in requests {
        if Instant::now() >= deadline {
            break;
        }
        let mut request = match OpenOptions::new().read(true).write(true).open(&path) {
            Ok(request) => request,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                discard_compression_request(&path, error);
                continue;
            }
        };
        match request.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => continue,
            Err(error) => {
                drop(request);
                discard_compression_request(&path, error);
                continue;
            }
        }
        let Some(capture) = state.get(id) else {
            let _lock = lock(root)?;
            // A concurrent recovery may have completed after the snapshot.
            // Its append or its still-live reservation takes precedence.
            if fs::metadata(root.join("journal.txt"))?.len() != bytes.len() as u64
                || tmp.join(format!("{id}.pending")).try_exists()?
            {
                continue;
            }
            drop(request);
            discard_compression_request(&path, "capture is absent from the journal");
            continue;
        };
        let ready = CompressionRequest::read(&mut request).and_then(|status| {
            prepare_compression(root, capture, &status, deadline).map(|work| (status, work))
        });
        let (mut status, work) = match ready {
            Ok(ready) => ready,
            Err(error) => {
                drop(request);
                discard_compression_request(&path, error);
                continue;
            }
        };
        let (directory, durable, estimate) = match work {
            CompressionWork::Clear => {
                drop(request);
                if let Err(error) = remove(&path) {
                    log_cleanup_error(&path, &error);
                }
                continue;
            }
            CompressionWork::Defer => continue,
            CompressionWork::Exhausted => {
                drop(request);
                discard_compression_request(
                    &path,
                    "two attempts exceeded the deadline; kept the original",
                );
                continue;
            }
            CompressionWork::Encode {
                directory,
                durable,
                estimate,
            } => (directory, durable, estimate),
        };
        let started = Instant::now();
        let remaining = deadline.saturating_duration_since(started);
        if remaining < estimate {
            continue;
        }
        // Give the first attempt room to report its actual time before the child exits.
        let budget = if status.attempts == 0 {
            (remaining * 3 / 4).max(estimate)
        } else {
            remaining
        };
        status.record(&mut request, "attempt", budget)?;
        match compress(&directory, &durable, started + budget) {
            Ok(()) => {
                eprintln!("Compressed adopted original {}", directory.display());
                drop(request);
                remove(&path)?;
            }
            Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                if status.attempts + 1 == MAX_COMPRESSION_ATTEMPTS {
                    drop(request);
                    discard_compression_request(
                        &path,
                        "two attempts exceeded the deadline; kept the original",
                    );
                } else {
                    status.record(&mut request, "elapsed", started.elapsed())?;
                    eprintln!(
                        "Adopted compression timed out for {} after {} ms",
                        directory.display(),
                        started.elapsed().as_millis()
                    );
                }
            }
            Err(error) => {
                drop(request);
                discard_compression_request(&path, error);
            }
        }
        return Ok(());
    }
    Ok(())
}

/// Best-effort details that arrive after the screenshot commit.
pub fn describe(
    stored: &Stored,
    source: &str,
    title: &str,
    position: Option<(i32, i32)>,
    displays: &str,
    cursor: Option<&Image>,
) -> io::Result<()> {
    let path = stored.directory.join(crate::owned::META);
    let existing = fs::read_to_string(&path)?;
    let mut lines: Vec<_> = existing.lines().collect();
    let origin = provenance(source, title, position);
    let mut changed = false;
    for line in origin
        .lines()
        .chain(displays.lines())
        .filter(|line| !line.is_empty())
    {
        let Some((key, _)) = line.split_once('=') else {
            continue;
        };
        if key != "display"
            && let Some(old) = lines.iter_mut().find(|old| {
                old.split_once('=')
                    .is_some_and(|(old_key, _)| old_key == key)
            })
        {
            if old.ends_with('=') {
                *old = line;
                changed = true;
            }
        } else if !lines.contains(&line) {
            lines.push(line);
            changed = true;
        }
    }
    if changed {
        let mut bytes = lines.join("\n");
        bytes.push('\n');
        replace_small(&path, bytes.as_bytes())?;
        sync_dir(&stored.directory)?;
    }
    if let Some(cursor) = cursor {
        replace_small(&stored.directory.join(crate::owned::POINTER), &png(cursor)?)?;
        sync_dir(&stored.directory)?;
    }
    Ok(())
}

fn provenance(source: &str, title: &str, pointer: Option<(i32, i32)>) -> String {
    let mut data = String::new();
    use std::fmt::Write as _;
    if !source.is_empty() {
        let _ = writeln!(data, "source={}", clean(source));
    }
    if !title.is_empty() {
        let _ = writeln!(data, "title={}", clean(title));
    }
    if let Some((x, y)) = pointer {
        let _ = writeln!(data, "pointer={x},{y}");
    }
    data
}

fn store_with(
    root: &Path,
    shot: &Shot<'_>,
    pixels: &[u32],
    fast: bool,
    checkpoint: impl Fn(Stage) -> io::Result<()>,
) -> io::Result<Stored> {
    let started = Instant::now();
    fs::create_dir_all(root)?;
    let f = &shot.fields;
    let day = root
        .join(format!("{:04}", f.year))
        .join(format!("{:02}", f.month))
        .join(format!("{:02}", f.day));
    fs::create_dir_all(&day)?;
    let Reservation {
        id,
        directory,
        marker: reservation_path,
        file: reservation,
    } = {
        let _lock = lock(root)?;
        reserve(root, &day, shot.time_ms, f, "pending", || {
            checkpoint(Stage::HighWater)
        })?
    };
    checkpoint(Stage::Reserved)?;
    fs::create_dir(&directory)?;
    checkpoint(Stage::Directory)?;
    let reserved = Instant::now();
    let picture = picture(pixels, shot.bounds, shot.bounds, shot.coverage)?;
    let png = if fast {
        fast_png(&picture)?
    } else {
        png(&picture)?
    };
    let encoded = Instant::now();
    let data = format!(
        "id={}\ntime_ms={}\nkind=screenshot\nregion={}\nhdr=sdr-gdi\n{}{}",
        id.to_text(),
        shot.time_ms,
        rect_text(shot.bounds),
        provenance(&f.app, &f.title, shot.pointer),
        shot.displays
    );
    write_new(&directory.join(crate::owned::ORIGINAL), &png)?;
    checkpoint(Stage::Original)?;
    if let Some(cursor) = shot.cursor {
        write_new(&directory.join(crate::owned::POINTER), &crate::png(cursor)?)?;
    }
    checkpoint(Stage::Pointer)?;
    write_new(&directory.join(crate::owned::META), data.as_bytes())?;
    checkpoint(Stage::Metadata)?;
    sync_capture_dirs(root, &directory)?;
    checkpoint(Stage::Flushed)?;
    let flushed = Instant::now();
    {
        let _lock = lock(root)?;
        let (mut journal, bytes) = journal_tail(root)?;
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
                    // The original's whole rectangle, origin included, under the record's
                    // checksum: a viewer crops by it and never by `meta.txt` alone.
                    extra: vec![format!("region={}", rect_text(shot.bounds))],
                },
                unused(id),
            ],
        )?;
    }
    checkpoint(Stage::Journal)?;
    let journaled = Instant::now();
    drop(reservation);
    let _ = fs::remove_file(reservation_path);
    Ok(Stored {
        id,
        directory,
        commit_us: [
            (reserved - started).as_micros(),
            (encoded - reserved).as_micros(),
            (flushed - encoded).as_micros(),
            (journaled - flushed).as_micros(),
        ],
    })
}

/// A fresh id with its folder path and its locked, flushed marker in `tmp`.
pub(crate) struct Reservation {
    pub(crate) id: CaptureId,
    pub(crate) directory: PathBuf,
    pub(crate) marker: PathBuf,
    pub(crate) file: File,
}

/// Allocates the next id and writes `tmp/<id>.<extension>` naming the folder relative to `root`.
/// The caller holds the journal lock until the marker has been locked and flushed.
pub(crate) fn reserve(
    root: &Path,
    day: &Path,
    time_ms: u64,
    f: &Fields,
    extension: &str,
    after_high_water: impl FnOnce() -> io::Result<()>,
) -> io::Result<Reservation> {
    let reservation_dir = root.join("tmp");
    fs::create_dir_all(&reservation_dir)?;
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
    let id = ids.next(time_ms);
    let directory = day.join(format!(
        "{:02}{:02}{:02}-{}",
        f.hour,
        f.minute,
        f.second,
        id.to_text()
    ));
    let relative = directory.strip_prefix(root).map_err(io::Error::other)?;
    let marker = reservation_dir.join(format!("{}.{extension}", id.to_text()));
    replace_small(&high, id.to_text().as_bytes())?;
    after_high_water()?;
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&marker)?;
    file.lock()?;
    file.write_all(relative.to_string_lossy().as_bytes())?;
    file.sync_all()?;
    sync_dir(&reservation_dir)?;
    Ok(Reservation {
        id,
        directory,
        marker,
        file,
    })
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

/// Adopts readable interrupted captures and removes abandoned files created by this writer.
pub fn recover(root: &Path, folder: Option<&Path>) -> io::Result<()> {
    recover_library(root, folder, None)
}

/// Recovers captures within the caller's post-fade cleanup window.
pub fn recover_until(root: &Path, folder: Option<&Path>, deadline: Instant) -> io::Result<()> {
    recover_library(root, folder, Some(deadline))
}

fn recover_library(
    root: &Path,
    folder: Option<&Path>,
    deadline: Option<Instant>,
) -> io::Result<()> {
    let tmp = root.join("tmp");
    let entries = match fs::read_dir(&tmp) {
        Ok(entries) => Some(entries),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let mut pending = Vec::new();
    let mut discards = Vec::new();
    let mut recording_discards = Vec::new();
    for entry in entries.into_iter().flatten() {
        let entry = entry?;
        if let Some(id) = recording::recording_discard_id(&entry.path()) {
            recording_discards.push((entry.path(), id));
            continue;
        }
        if let Some(id) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.strip_suffix(".discard"))
            .and_then(CaptureId::parse)
            && entry.file_type()?.is_file()
        {
            discards.push((entry.path(), id));
            continue;
        }
        let Some(id) = pending_id(&entry.path()) else {
            continue;
        };
        if entry.file_type()?.is_file() {
            pending.push((entry.path(), id));
        }
    }
    if !discards.is_empty() {
        recover_discards(root, discards, deadline)?;
    }
    for (marker, id) in recording_discards {
        if deadline.is_some_and(|end| Instant::now() >= end) {
            break;
        }
        if let Err(error) = resume_recording_discard(root, id, deadline) {
            log_cleanup_error(&marker, &error);
        }
    }
    if !pending.is_empty() {
        recover_pending(root, pending, deadline)?;
    }
    if deadline.is_some_and(|end| Instant::now() >= end) {
        return Ok(());
    }
    let age = Duration::from_secs(60);
    for path in [root, tmp.as_path()] {
        remove_temps(path, age)?;
    }
    if let Some(folder) = folder {
        let _ = remove_temps(folder, age);
    }
    clean_stale(root, deadline)
}

fn recover_discards(
    root: &Path,
    markers: Vec<(PathBuf, CaptureId)>,
    deadline: Option<Instant>,
) -> io::Result<()> {
    let mut deleted = BTreeSet::new();
    let mut kinds = BTreeMap::new();
    {
        let _lock = lock(root)?;
        let text = String::from_utf8_lossy(&journal(root)?.1).into_owned();
        for line in text.split_inclusive('\n') {
            let Some(line) = line.strip_suffix('\n') else {
                continue;
            };
            match journal::decode_line(line.trim_end_matches('\r')) {
                Ok(Record::Deleted { id, .. }) => {
                    deleted.insert(id);
                }
                Ok(Record::Created { id, kind, .. }) => {
                    kinds.entry(id).or_insert(kind);
                }
                _ => {}
            }
        }
        // A discard that was stopped before its record deleted nothing. Its marker goes, or it
        // would hold the capture back from cleanup for good. A discard writes its record in
        // the lock it checks its marker in, so none is under way here. A record that is only
        // damaged keeps the marker for the repair.
        let state = journal::replay(&text);
        for (marker, id) in &markers {
            if !deleted.contains(id)
                && !state.newer_than_known
                && state.get(*id).is_some()
                && !state.uncertain.contains(id)
                && let Err(error) = remove(marker)
            {
                log_cleanup_error(marker, &error);
            }
        }
    }
    for (marker, id) in markers {
        if deadline.is_some_and(|end| Instant::now() >= end) {
            break;
        }
        if !deleted.contains(&id) {
            continue;
        }
        let result = (|| {
            let path = fs::read_to_string(&marker)?;
            let relative = reserved_path(&path, id)
                .ok_or_else(|| io::Error::other("Invalid discard marker"))?;
            let kind = kinds.get(&id).unwrap_or(&CaptureKind::Screenshot);
            acts::remove_files(root, &root.join(relative), id, kind)?;
            remove(&marker)
        })();
        if let Err(error) = result {
            log_cleanup_error(&marker, &error);
        }
    }
    Ok(())
}

fn recover_pending(
    root: &Path,
    pending: Vec<(PathBuf, CaptureId)>,
    deadline: Option<Instant>,
) -> io::Result<()> {
    let mut locked = Vec::new();
    let bytes = {
        // Writers create and lock the reservation under this same journal lock.
        let _journal_lock = lock(root)?;
        for (path, id) in pending {
            let Ok(mut reservation) = OpenOptions::new().read(true).write(true).open(&path) else {
                continue;
            };
            match reservation.try_lock() {
                Ok(()) => {}
                Err(std::fs::TryLockError::WouldBlock) => continue,
                Err(error) => {
                    log_cleanup_error(&path, &error.into());
                    continue;
                }
            }
            let mut text = String::new();
            match reservation.read_to_string(&mut text) {
                Ok(_) => {
                    if let Some(relative) = reserved_path(&text, id) {
                        locked.push((id, path, reservation, root.join(relative)));
                        continue;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {}
                Err(error) => {
                    log_cleanup_error(&path, &error);
                    continue;
                }
            }
            drop(reservation);
            if let Err(error) = quarantine(&path) {
                log_cleanup_error(&path, &error);
            }
        }
        if locked.is_empty() {
            return Ok(());
        }
        journal(root)?.1
    };

    let text = String::from_utf8_lossy(&bytes);
    let state = journal::replay(&text);
    if state.newer_than_known {
        return Err(io::Error::other(
            "The capture journal belongs to a newer mdcap",
        ));
    }
    let candidates: BTreeSet<_> = locked.iter().map(|(id, ..)| *id).collect();
    let recorded: BTreeSet<_> = text
        .lines()
        .filter_map(|line| match journal::decode_line(line) {
            Ok(Record::Created { id, .. } | Record::Deleted { id, .. })
                if candidates.contains(&id) =>
            {
                Some(id)
            }
            _ => None,
        })
        .collect();
    let mut mentions = None;
    let mut repairs = Vec::new();
    let mut recovered = Vec::new();
    for (id, path, reservation, directory) in locked {
        if deadline.is_some_and(|end| Instant::now() >= end) {
            break;
        }
        let result = (|| -> io::Result<bool> {
            if let Some(capture) = state.get(id) {
                if capture.used && capture.extras.used.is_empty() {
                    repairs.push(unused(id));
                }
                if safe_capture_directory(root, &directory)? && open_original(&directory)?.is_some()
                {
                    // Includes an earlier adoption interrupted after its journal append.
                    compression_request(root, &directory, id)?;
                }
            } else if !recorded.contains(&id) && safe_capture_directory(root, &directory)? {
                match inspect_original(&directory)? {
                    Original::Complete(dimensions) => {
                        let creation = adopted_creation(root, &directory, id, dimensions)?;
                        compression_request(root, &directory, id)?;
                        repairs.push(creation);
                        repairs.push(unused(id));
                    }
                    Original::Damaged => move_damaged(root, &directory)?,
                    Original::Missing => {
                        let seen =
                            mentions.get_or_insert_with(|| journal_mentions(&text, &candidates));
                        match seen {
                            Ok(ids) if ids.contains_key(&id) => return Ok(false),
                            Err(reason) => return Err(io::Error::other(reason.clone())),
                            Ok(_) => remove_orphan(&directory)?,
                        }
                    }
                }
            }
            Ok(true)
        })();
        match result {
            Ok(true) => recovered.push((path, reservation)),
            Ok(false) => {}
            Err(error) => log_cleanup_error(&directory, &error),
        }
    }
    if !repairs.is_empty() {
        let _journal_lock = lock(root)?;
        let (mut file, tail) = journal_tail(root)?;
        append(&mut file, &tail, repairs)?;
    }
    for (path, reservation) in recovered {
        drop(reservation);
        if let Err(error) = remove(&path) {
            log_cleanup_error(&path, &error);
        }
    }
    Ok(())
}

fn unused(id: CaptureId) -> Record {
    Record::Used {
        id,
        used: false,
        extra: vec![],
    }
}

fn adopted_creation(
    root: &Path,
    directory: &Path,
    id: CaptureId,
    (width, height): (u32, u32),
) -> io::Result<Record> {
    let path = directory.join(crate::owned::META);
    let meta = match fs::read(&path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let meta = format!(
                "id={id}\ntime_ms={}\nkind=screenshot\nhdr=sdr-gdi\n",
                id.time_ms()
            );
            write_new(&path, meta.as_bytes())?;
            meta
        }
        Err(error) => return Err(error),
    };
    let field = |key| {
        meta.lines()
            .filter_map(|line| line.split_once('='))
            .find_map(|(name, value)| (name == key).then_some(value))
    };
    if field("id")
        .and_then(CaptureId::parse)
        .is_some_and(|value| value != id)
    {
        return Err(io::Error::other("capture metadata names a different id"));
    }
    sync_capture_dirs(root, directory)?;
    Ok(Record::Created {
        id,
        time_ms: field("time_ms")
            .and_then(|value| value.parse().ok())
            .unwrap_or(id.time_ms()),
        kind: CaptureKind::Screenshot,
        width,
        height,
        app: field("source").unwrap_or_default().into(),
        title: field("title").unwrap_or_default().into(),
        taken: "gdi-sdr".into(),
        extra: vec![],
    })
}

fn sync_capture_dirs(root: &Path, directory: &Path) -> io::Result<()> {
    for path in directory.ancestors().take_while(|p| *p != root) {
        sync_dir(path)?;
    }
    sync_dir(root)
}

fn safe_capture_directory(root: &Path, directory: &Path) -> io::Result<bool> {
    let relative = directory.strip_prefix(root).map_err(io::Error::other)?;
    let mut current = root.to_path_buf();
    for part in relative {
        current.push(part);
        let metadata = match fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        if !metadata.is_dir() || is_reparse_point(&metadata) {
            return Err(io::Error::other(
                "capture path is not an ordinary directory",
            ));
        }
    }
    Ok(true)
}

fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    metadata.is_symlink()
}

#[derive(Debug, PartialEq, Eq)]
enum Original {
    Missing,
    Complete((u32, u32)),
    Damaged,
}

fn open_original(directory: &Path) -> io::Result<Option<File>> {
    let path = directory.join(crate::owned::ORIGINAL);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !metadata.is_file() || is_reparse_point(&metadata) {
        return Err(io::Error::other("original.png is not an ordinary file"));
    }
    File::open(path).map(Some)
}

fn inspect_original(directory: &Path) -> io::Result<Original> {
    let Some(file) = open_original(directory)? else {
        return Ok(Original::Missing);
    };
    let decode = || -> Result<_, png::DecodingError> {
        let mut options = png::DecodeOptions::default();
        options.set_ignore_checksums(false);
        let decoder = png::Decoder::new_with_options(io::BufReader::new(file), options);
        let mut reader = decoder.read_info()?;
        let dimensions = (reader.info().width, reader.info().height);
        while reader.next_row()?.is_some() {}
        reader.finish()?;
        Ok(dimensions)
    };
    match decode() {
        Ok(dimensions) => Ok(Original::Complete(dimensions)),
        Err(png::DecodingError::Format(_)) => Ok(Original::Damaged),
        Err(png::DecodingError::IoError(error)) if error.kind() == io::ErrorKind::UnexpectedEof => {
            Ok(Original::Damaged)
        }
        Err(error) => Err(io::Error::other(error)),
    }
}

fn clean_stale(root: &Path, deadline: Option<Instant>) -> io::Result<()> {
    let tmp = root.join("tmp");
    let mut markers = BTreeMap::<CaptureId, Vec<(PathBuf, bool)>>::new();
    if let Ok(entries) = fs::read_dir(&tmp) {
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    log_cleanup_error(&tmp, &error);
                    continue;
                }
            };
            if let Some(id) = entry.file_name().to_str().and_then(quarantine_id) {
                let file_age = (|| {
                    if !entry.file_type()?.is_file() {
                        return Ok(None);
                    }
                    old(&entry.metadata()?, CAPTURE_CLEANUP_AGE).map(Some)
                })();
                match file_age {
                    Ok(Some(expired)) => {
                        markers.entry(id).or_default().push((entry.path(), expired));
                    }
                    Ok(None) => {}
                    Err(error) => log_cleanup_error(&entry.path(), &error),
                }
            }
        }
    }
    let mut sweep = QuarantineSweep {
        root,
        deadline,
        orphans: BTreeSet::new(),
        expired: BTreeSet::new(),
        adopted: BTreeSet::new(),
        deferred: BTreeSet::new(),
        missed_branch: false,
        staged_annotations: Vec::new(),
    };
    if !markers.is_empty() {
        let bytes = {
            let _lock = lock(root)?;
            let (_, bytes) = journal(root)?;
            markers.retain(|id, _| !tmp.join(format!("{id}.pending")).exists());
            bytes
        };
        let text = String::from_utf8_lossy(&bytes);
        let candidates = markers.keys().copied().collect();
        match journal_mentions(&text, &candidates) {
            Ok(mentioned) => {
                sweep.orphans.extend(
                    candidates
                        .into_iter()
                        .filter(|id| !mentioned.contains_key(id)),
                );
                markers.retain(|id, _| mentioned.get(id) != Some(&JournalId::Partial));
                sweep.expired.extend(
                    markers
                        .iter()
                        .filter(|(_, files)| files.iter().any(|(_, expired)| *expired))
                        .map(|(id, _)| *id),
                );
            }
            Err(reason) => {
                eprintln!(
                    "Quarantine cleanup deferred in {}: {reason}",
                    root.display()
                );
                markers.clear();
            }
        }
    }
    if let Err(error) = clean_capture_tree(root, 0, &mut sweep) {
        log_cleanup_error(root, &error);
        sweep.missed_branch = true;
    }
    // A save that was interrupted after its journal record left the committed revision in
    // the staging slot. Promote it now instead of waiting for the capture's next edit.
    for (id, directory) in std::mem::take(&mut sweep.staged_annotations) {
        if deadline.is_some_and(|end| Instant::now() >= end) {
            break;
        }
        if let Err(error) = annotations::settle(root, id, &directory) {
            log_cleanup_error(&directory, &error);
        }
    }
    for (id, files) in markers {
        let adopted = sweep.adopted.contains(&id);
        let safe_to_expire =
            !(sweep.deferred.contains(&id) || sweep.missed_branch && sweep.orphans.contains(&id));
        for (file, expired) in files {
            if (adopted || expired && safe_to_expire)
                && let Err(error) = remove(&file)
            {
                log_cleanup_error(&file, &error);
            }
        }
    }
    Ok(())
}

struct QuarantineSweep<'a> {
    root: &'a Path,
    deadline: Option<Instant>,
    orphans: BTreeSet<CaptureId>,
    expired: BTreeSet<CaptureId>,
    adopted: BTreeSet<CaptureId>,
    deferred: BTreeSet<CaptureId>,
    missed_branch: bool,
    /// Capture folders whose annotation staging slot is in use.
    staged_annotations: Vec<(CaptureId, PathBuf)>,
}

#[derive(PartialEq, Eq)]
enum JournalId {
    Verified,
    Partial,
}

fn journal_mentions(
    text: &str,
    candidates: &BTreeSet<CaptureId>,
) -> Result<BTreeMap<CaptureId, JournalId>, String> {
    use journal::LineError;

    if let Some(first) = text.lines().find(|line| !line.trim().is_empty())
        && journal::replay(first).newer_than_known
    {
        return Err("the journal uses a newer format".into());
    }
    let mut mentioned = BTreeMap::new();
    for (index, raw) in text.split_inclusive('\n').enumerate() {
        let line = raw.trim_end_matches(['\r', '\n']);
        if line.trim().is_empty() {
            continue;
        }
        let id_field = line.split('\t').nth(1).unwrap_or_default();
        let id = CaptureId::parse(id_field);
        match journal::decode_line(line) {
            Err(LineError::NotARecord) => continue,
            Ok(_) | Err(LineError::UnknownKind(_) | LineError::Field(_) | LineError::Escape(_))
                if id.is_some() => {}
            Err(LineError::NoChecksum | LineError::BadChecksum)
                if torn_record(line, !raw.ends_with('\n'))
                    && (id.is_some() || capture_id_prefix(id_field)) =>
            {
                // A partial id can still name a candidate. Keep any matching directory.
                if !id_field.is_empty() {
                    for candidate in candidates
                        .iter()
                        .filter(|c| id.as_ref() == Some(*c) || c.to_text().starts_with(id_field))
                    {
                        mentioned.entry(*candidate).or_insert(JournalId::Partial);
                    }
                }
                continue;
            }
            _ => {
                return Err(format!(
                    "the capture id on journal line {} cannot be verified",
                    index + 1
                ));
            }
        }
        if let Some(id) = id.filter(|id| candidates.contains(id)) {
            mentioned.insert(id, JournalId::Verified);
        }
    }
    Ok(mentioned)
}

fn capture_id_prefix(field: &str) -> bool {
    field.len() <= 37
        && field.bytes().enumerate().all(|(i, byte)| match i {
            0..20 => byte.is_ascii_digit(),
            20 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

fn torn_record(line: &str, unterminated: bool) -> bool {
    // Appending after a crash can leave a truncated record followed by a newline and good data.
    // These are the minimum payload fields in the model's journal format, before the checksum.
    let kind = line.split('\t').next().unwrap_or_default();
    let required = match kind {
        "created" => 9,
        "finished" => 4,
        "used" | "starred" | "annotated" | "exported" => 3,
        "deleted" => 2,
        _ => return unterminated && !line.contains('\t'),
    };
    let fields = line.split('\t').count();
    let last = line.rsplit('\t').next().unwrap_or_default();
    let hex = last.bytes().all(|c| c.is_ascii_hexdigit());
    !(last.len() == 16 && hex) && (fields <= required || (last.len() < 16 && hex))
}

fn log_cleanup_error(path: &Path, error: &io::Error) {
    eprintln!("Library cleanup skipped {}: {error}", path.display());
}

fn adopt_quarantined(
    root: &Path,
    path: &Path,
    id: CaptureId,
    dimensions: (u32, u32),
) -> io::Result<bool> {
    let creation = adopted_creation(root, path, id, dimensions)?;
    let _lock = lock(root)?;
    if root.join("tmp").join(format!("{id}.pending")).exists() {
        return Ok(false);
    }
    let (mut file, bytes) = journal(root)?;
    let text = String::from_utf8_lossy(&bytes);
    // Another recovering child may have acted after this scan read the journal.
    let mentions = journal_mentions(&text, &BTreeSet::from([id])).map_err(io::Error::other)?;
    if mentions.contains_key(&id) {
        return Ok(false);
    }
    compression_request(root, path, id)?;
    append(&mut file, &bytes, [creation, unused(id)])?;
    Ok(true)
}

fn clean_capture_tree(
    path: &Path,
    depth: usize,
    sweep: &mut QuarantineSweep<'_>,
) -> io::Result<()> {
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        if sweep.deadline.is_some_and(|end| Instant::now() >= end) {
            sweep.missed_branch = true;
            return Ok(());
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                sweep.missed_branch = true;
                log_cleanup_error(path, &error);
                continue;
            }
        };
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let id = if depth == 3 {
            capture_dir_id(name)
        } else {
            None
        };
        if (depth == 3 && id.is_none())
            || (depth < 3 && !digits(name, if depth == 0 { 4 } else { 2 }))
        {
            continue;
        }
        let path = entry.path();
        let result = (|| {
            if !entry.file_type()?.is_dir() {
                return if id.is_some() {
                    Err(io::Error::other("expected a capture directory"))
                } else {
                    Ok(())
                };
            }
            if is_reparse_point(&entry.metadata()?) {
                return Err(io::Error::other("capture path is a reparse point"));
            }
            if let Some(id) = id {
                if sweep.orphans.contains(&id) && !sweep.adopted.contains(&id) {
                    match inspect_original(&path)? {
                        Original::Complete(dimensions) => {
                            if adopt_quarantined(sweep.root, &path, id, dimensions)? {
                                sweep.adopted.insert(id);
                            } else {
                                sweep.deferred.insert(id);
                            }
                        }
                        original
                            if sweep.expired.contains(&id)
                                && old_orphan(&path, CAPTURE_CLEANUP_AGE)? =>
                        {
                            return if original == Original::Missing {
                                remove_orphan(&path)
                            } else {
                                move_damaged(sweep.root, &path)
                            };
                        }
                        _ => {
                            sweep.deferred.insert(id);
                        }
                    }
                }
                if fs::symlink_metadata(path.join(annotations::PENDING)).is_ok() {
                    sweep.staged_annotations.push((id, path.clone()));
                }
                remove_temps(&path, CAPTURE_CLEANUP_AGE)
            } else {
                clean_capture_tree(&path, depth + 1, sweep)
            }
        })();
        if let Err(error) = result {
            log_cleanup_error(&path, &error);
            if let Some(id) = id {
                sweep.deferred.insert(id);
            } else {
                sweep.missed_branch = true;
            }
        }
    }
    Ok(())
}

fn digits(text: &str, len: usize) -> bool {
    text.len() == len && text.bytes().all(|b| b.is_ascii_digit())
}

fn capture_dir_id(name: &str) -> Option<CaptureId> {
    let (time, id) = name.split_once('-')?;
    digits(time, 6).then(|| CaptureId::parse(id)).flatten()
}

fn quarantine_id(name: &str) -> Option<CaptureId> {
    let (id, suffix) = name.split_once('.')?;
    (suffix == "quarantine"
        || suffix
            .strip_prefix("quarantine-")
            .is_some_and(|n| n.parse::<u64>().is_ok()))
    .then(|| CaptureId::parse(id))
    .flatten()
}

fn old(metadata: &fs::Metadata, age: Duration) -> io::Result<bool> {
    Ok(metadata
        .modified()?
        .elapsed()
        .is_ok_and(|elapsed| elapsed >= age))
}

fn old_orphan(path: &Path, age: Duration) -> io::Result<bool> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let name = entry.file_name();
        if !entry.file_type()?.is_file()
            || !name.to_str().is_some_and(|name| {
                matches!(name, "original.png" | "pointer.png" | "meta.txt") || is_temp(name)
            })
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected entry {}", entry.path().display()),
            ));
        }
        if !old(&entry.metadata()?, age)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn pending_id(path: &Path) -> Option<CaptureId> {
    if path.extension()?.to_str()? != "pending" {
        return None;
    }
    CaptureId::parse(path.file_stem()?.to_str()?)
}

fn quarantine(path: &Path) -> io::Result<()> {
    let mut rejected = path.with_extension("quarantine");
    if rejected.exists() {
        for attempt in 1.. {
            rejected = path.with_extension(format!("quarantine-{attempt}"));
            if !rejected.exists() {
                break;
            }
        }
    }
    fs::rename(path, rejected)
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
    match fs::symlink_metadata(path.join(crate::owned::ORIGINAL)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
        Ok(_) => return Err(io::Error::other("orphan folder still holds original.png")),
    }
    for name in ["pointer.png", "meta.txt"] {
        remove(&path.join(name))?;
    }
    remove_temps(path, Duration::ZERO)?;
    match fs::remove_dir(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn move_damaged(root: &Path, directory: &Path) -> io::Result<()> {
    let damaged = root.join("damaged");
    fs::create_dir_all(&damaged)?;
    let metadata = fs::symlink_metadata(&damaged)?;
    if !metadata.is_dir() || is_reparse_point(&metadata) {
        return Err(io::Error::other(
            "damaged area is not an ordinary directory",
        ));
    }
    let name = directory
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::other("damaged capture must have a folder name"))?;
    let destination = {
        let _lock = lock(root)?;
        let mut destination = damaged.join(name);
        let mut suffix = 1;
        loop {
            match fs::symlink_metadata(&destination) {
                Ok(_) => {
                    destination = damaged.join(format!("{name}-{suffix}"));
                    suffix += 1;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                Err(error) => return Err(error),
            }
        }
        fs::rename(directory, &destination)?;
        destination
    };
    eprintln!(
        "Moved damaged capture {} to {}",
        directory.display(),
        destination.display()
    );
    sync_dir(&damaged)?;
    sync_dir(root)?;
    if let Some(parent) = directory.parent() {
        sync_dir(parent)?;
    }
    Ok(())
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
    remove_temps_before(path, age, None)
}

fn remove_temps_before(path: &Path, age: Duration, deadline: Option<Instant>) -> io::Result<()> {
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        recording::check_deadline(deadline)?;
        let entry = entry?;
        if entry.file_type()?.is_file()
            && entry.file_name().to_str().is_some_and(is_temp)
            && old(&entry.metadata()?, age)?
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

/// The exact file installed by this call, with its original identity if available.
pub struct InstalledExact {
    path: PathBuf,
    identity: Option<(u64, u128)>,
}

impl InstalledExact {
    /// Removes this attempt's still-uncommitted file if it still has the same identity.
    pub fn remove(self) -> io::Result<bool> {
        self.identity
            .map_or(Ok(false), |id| disk::remove_identified(&self.path, id))
    }

    /// Keeps the image if a failed commit could already have published its reference.
    pub fn discard_uncommitted(self, root: &Path, id: CaptureId) -> io::Result<bool> {
        let _lock = lock(root)?;
        let replay = read_captures(root)?;
        if replay.damaged != 0
            || replay.get(id).is_none_or(|capture| {
                capture
                    .extras
                    .used
                    .iter()
                    .any(|field| field == "picture_file=exact.png")
            })
        {
            return Ok(false);
        }
        self.remove()
    }
}

/// Installs the selected SDR PNG. An existing exact image is never touched.
pub fn publish_exact(stored: &Stored, png: &[u8]) -> io::Result<InstalledExact> {
    let path = stored.directory.join(crate::owned::EXACT);
    let installed = InstalledExact {
        identity: write_owned(&path, png, |_| Ok(()))?,
        path,
    };
    if let Err(error) = sync_dir(&stored.directory) {
        let _ = installed.remove();
        return Err(error);
    }
    Ok(installed)
}

/// Keeps the delivered selection available for clipboard file and thumbnail drag.
pub fn publish_delivery(stored: &Stored, png: &[u8]) -> io::Result<PathBuf> {
    let path = stored.directory.join(crate::owned::DELIVERY);
    write_new(&path, png)?;
    sync_dir(&stored.directory)?;
    Ok(path)
}

/// Adds the lossless half-float original without replacing the hotkey PNG.
pub fn publish_hdr(stored: &Stored, jxr: &[u8]) -> io::Result<()> {
    write_new(&stored.directory.join(crate::owned::ORIGINAL_HDR), jxr)?;
    sync_dir(&stored.directory)
}

/// A GPU picture to put on disk before delivering it outside the library.
#[derive(Clone, Copy)]
pub enum ConfirmedPicture {
    /// A frame sampled in live mode.
    Live,
    /// A frame sampled at the hotkey.
    Key,
}

/// Commits the selected GPU pixels before they are delivered outside the library.
pub fn commit_confirmed_picture(
    root: &Path,
    stored: &Stored,
    rect: Rect,
    png: &[u8],
    picture: &str,
    provenance: &[String],
    kind: ConfirmedPicture,
) -> io::Result<()> {
    let installed = publish_exact(stored, png)?;
    let mut provenance = provenance
        .iter()
        .filter(|line| !line.starts_with("picture_file="))
        .cloned()
        .collect::<Vec<_>>();
    provenance.push("picture_file=exact.png".into());
    let result = finish(
        root,
        stored,
        Some(rect),
        match kind {
            ConfirmedPicture::Live => "confirmed-live",
            ConfirmedPicture::Key => "confirmed-key",
        },
        None,
        picture,
        &provenance,
    );
    if result.is_err() {
        let _ = installed.discard_uncommitted(root, stored.id);
    }
    result
}

/// Records the selection and outcome together. An absent rectangle means the shot was unused.
pub fn finish(
    root: &Path,
    stored: &Stored,
    rect: Option<Rect>,
    outcome: &str,
    export: Option<&Path>,
    picture: &str,
    provenance_update: &[String],
) -> io::Result<()> {
    let selection = rect.map(rect_text).unwrap_or_default();
    let picture = clean(picture);
    let extras: Vec<_> = [
        format!("selection={selection}"),
        format!("outcome={}", clean(outcome)),
        format!("picture={picture}"),
    ]
    .into_iter()
    .chain(provenance_update.iter().cloned())
    .collect();
    let path = stored.directory.join(crate::owned::META);
    let existing = fs::read_to_string(&path)?;
    let keys = extras
        .iter()
        .filter_map(|line| line.split_once('=').map(|(key, _)| key))
        .collect::<BTreeSet<_>>();
    let mut bytes = String::new();
    for line in existing
        .lines()
        .filter(|line| {
            !line
                .split_once('=')
                .is_some_and(|(key, _)| keys.contains(key))
        })
        .chain(extras.iter().map(String::as_str))
    {
        use std::fmt::Write as _;
        let _ = writeln!(bytes, "{}", clean(line));
    }
    replace_small(&path, bytes.as_bytes())?;
    sync_dir(&stored.directory)?;
    let record = Record::Used {
        id: stored.id,
        used: rect.is_some(),
        extra: extras,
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

/// Records a flat copy after the confirmed selection and revision have already been committed.
pub fn record_export(root: &Path, stored: &Stored, path: &Path) -> io::Result<()> {
    let _lock = lock(root)?;
    let (mut file, before) = journal_tail(root)?;
    append(
        &mut file,
        &before,
        [Record::Exported {
            id: stored.id,
            path: path.to_string_lossy().into_owned(),
            extra: vec![],
        }],
    )
}

/// Records what finally became of a confirmed screenshot, after it happened: how it was
/// delivered, and whether its HDR original was written.
///
/// Only `meta.txt` changes. The selection's journal record is the commit of *which pixels*
/// the capture is and is written before anything leaves mdcap; it is not written again for
/// facts that are known only afterwards and decide no pixel.
pub fn record_delivery(
    stored: &Stored,
    delivery: &str,
    hdr_original: Option<&str>,
) -> io::Result<()> {
    let path = stored.directory.join("meta.txt");
    let existing = fs::read_to_string(&path)?;
    let facts = [("delivery", Some(delivery)), ("hdr_original", hdr_original)];
    let mut bytes = String::new();
    for line in existing.lines().filter(|line| {
        !line.split_once('=').is_some_and(|(key, _)| {
            facts
                .iter()
                .any(|(name, value)| *name == key && value.is_some())
        })
    }) {
        bytes.push_str(line);
        bytes.push('\n');
    }
    for (name, value) in facts {
        if let Some(value) = value {
            bytes.push_str(&format!("{name}={}\n", clean(value)));
        }
    }
    replace_small(&path, bytes.as_bytes())?;
    sync_dir(&stored.directory)
}

/// Publishes a PNG to a new file atomically, preserving any existing destination.
pub fn save_png_as(path: &Path, image: &Image) -> io::Result<()> {
    write_new(path, &png(image)?)
}

/// Writes a flat PNG without replacing existing files. Uses the model's default name template.
pub fn save(root: &Path, folder: &Path, fields: &Fields, png: &[u8]) -> io::Result<PathBuf> {
    save_with_template(root, folder, fields, png, TEMPLATE)
}

/// Writes the flat screenshot copy with the configured template.
pub fn save_with_template(
    root: &Path,
    folder: &Path,
    fields: &Fields,
    png: &[u8],
    template: &str,
) -> io::Result<PathBuf> {
    fs::create_dir_all(folder)?;
    let tmp = root.join("tmp");
    fs::create_dir_all(&tmp)?;
    let shared_volume = same_volume(&tmp, folder);
    let temp_dir = if shared_volume { &tmp } else { folder };
    let stem = names::render_or_fallback(template, fields);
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

/// Stream a new file to a hidden sibling and publish it without replacing an existing file.
/// The writer runs on the caller's worker thread; an error removes the staged file.
const EXPORT_STAGE_MAX_AGE: Duration = Duration::from_secs(5 * 60);

fn reclaim_export_stages(folder: &Path, cleanup: impl FnOnce(&Path) -> io::Result<()>) {
    if let Err(error) = cleanup(folder) {
        log_cleanup_error(folder, &error);
    }
}

pub fn publish_stream(
    folder: &Path,
    name: &str,
    cancelled: &std::sync::atomic::AtomicBool,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<PathBuf> {
    publish_stream_with_cleanup(
        folder,
        name,
        cancelled,
        write,
        |dir| remove_temps(dir, EXPORT_STAGE_MAX_AGE),
        |from, to| publish(from, to, false),
    )
}

fn publish_stream_with_cleanup(
    folder: &Path,
    name: &str,
    cancelled: &std::sync::atomic::AtomicBool,
    write: impl FnOnce(&mut File) -> io::Result<()>,
    cleanup: impl FnOnce(&Path) -> io::Result<()>,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    fs::create_dir_all(folder)?;
    reclaim_export_stages(folder, cleanup);
    let (temp, stage_file) = create_sibling_temp(folder, true, &NEXT_TEMP)?;
    struct Stage(PathBuf);
    impl Drop for Stage {
        fn drop(&mut self) {
            if let Err(e) = remove(&self.0) {
                log_cleanup_error(&self.0, &e);
            }
        }
    }
    let _stage = Stage(temp.clone());
    let mut file = stage_file;
    (|| {
        file.lock()?;
        write(&mut file)?;
        file.sync_all()?;
        if cancelled.load(Ordering::Relaxed) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Export cancelled",
            ));
        }
        let mut seen = fs::read_dir(folder)?
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        loop {
            if cancelled.load(Ordering::Relaxed) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Export cancelled",
                ));
            }
            let existing: Vec<_> = seen.iter().map(String::as_str).collect();
            let chosen = names::unique(name, &existing);
            let path = folder.join(&chosen);
            // The rename is the commit point; cancellation observed before it prevents publish.
            if cancelled.load(Ordering::Relaxed) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Export cancelled",
                ));
            }
            // Make the completed stage visible before its atomic rename. A crash at any
            // point then leaves either a reclaimable stage or a visible finished file.
            reveal(&temp)?;
            if cancelled.load(Ordering::Relaxed) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Export cancelled",
                ));
            }
            match rename(&temp, &path) {
                Ok(()) => {
                    return Ok(path);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => seen.push(chosen),
                Err(e) => return Err(e),
            }
        }
    })()
}

fn open_journal_lock(root: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join("journal.lock"))
}

fn lock(root: &Path) -> io::Result<File> {
    lock_until(root, recording::deadline_now() + Duration::from_secs(2))
}

fn lock_until(root: &Path, deadline: Instant) -> io::Result<File> {
    let file = open_journal_lock(root)?;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if recording::deadline_now() < deadline => {
                let delay = Duration::from_millis(10)
                    .min(deadline.saturating_duration_since(recording::deadline_now()));
                #[cfg(test)]
                if recording::test_deadline_clock::retry_lock(deadline, delay) {
                    continue;
                }
                std::thread::sleep(delay);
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

fn journal_tail(root: &Path) -> io::Result<(File, Vec<u8>)> {
    use std::io::{Seek, SeekFrom};
    let mut file = OpenOptions::new()
        .read(true)
        .append(true)
        .open(root.join("journal.txt"))?;
    let mut tail = Vec::with_capacity(1);
    if file.metadata()?.len() != 0 {
        file.seek(SeekFrom::End(-1))?;
        file.read_to_end(&mut tail)?;
    }
    Ok((file, tail))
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

// Capture the temporary file identity before no-replace publication. Looking it up at the
// destination could accidentally claim another writer's replacement.
fn write_owned(
    path: &Path,
    bytes: &[u8],
    staged: impl FnOnce(Option<(u64, u128)>) -> io::Result<()>,
) -> io::Result<Option<(u64, u128)>> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("File needs a parent"))?;
    let (temp, mut file) = create_sibling_temp(parent, false, &NEXT_TEMP)?;
    let result = (|| {
        file.lock()?;
        file.write_all(bytes)?;
        file.sync_all()?;
        let identity = disk::stable_file_identity(&file);
        staged(identity)?;
        publish(&temp, path, false)?;
        Ok(identity)
    })();
    drop(file);
    let _ = fs::remove_file(temp);
    result
}

fn write_through(
    parent: &Path,
    path: &Path,
    bytes: &[u8],
    replace: bool,
    hidden: bool,
) -> io::Result<()> {
    let (temp, mut file) = create_sibling_temp(parent, hidden, &NEXT_TEMP)?;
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

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

fn create_sibling_temp(
    parent: &Path,
    hidden: bool,
    next: &AtomicU64,
) -> io::Result<(PathBuf, File)> {
    loop {
        let temp = parent.join(format!(
            ".mdcap-{}-{}.tmp",
            std::process::id(),
            next.fetch_add(1, Ordering::Relaxed)
        ));
        match create_temp(&temp, hidden) {
            Ok(file) => return Ok((temp, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
}

/// Renames `from` over `to`, replacing it, and returns once the move is on disk.
pub fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    publish(from, to, true)
}

/// Renames `from` to `to`, which must not exist, and returns once the move is on disk.
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    publish(from, to, false)?;
    #[cfg(not(windows))]
    fs::remove_file(from)?;
    Ok(())
}

/// Bytes written to a private temporary file beside their destination and flushed, with no
/// lock held. Installing is then a single rename. The temporary file is removed when this is
/// dropped without having been installed.
struct Staged {
    temp: PathBuf,
    file: Option<File>,
    identity: Option<(u64, u128)>,
}

impl Staged {
    fn write(directory: &Path, bytes: &[u8]) -> io::Result<Self> {
        let (temp, mut file) = create_sibling_temp(directory, false, &NEXT_TEMP)?;
        let mut staged = Self {
            temp,
            file: None,
            identity: None,
        };
        file.lock()?;
        file.write_all(bytes)?;
        file.sync_all()?;
        staged.identity = disk::stable_file_identity(&file);
        staged.file = Some(file);
        Ok(staged)
    }

    /// Moves the file to `to`, replacing what is there. The caller has decided that it may.
    /// The handle that kept the temporary file from being reclaimed is closed with the move:
    /// under its final name the file must be readable by everyone.
    fn install(&mut self, to: &Path) -> io::Result<InstalledExact> {
        publish(&self.temp, to, true)?;
        self.file = None;
        Ok(InstalledExact {
            path: to.to_owned(),
            identity: self.identity,
        })
    }

    /// Moves the file to `to` only when nothing is there.
    fn install_new(&mut self, to: &Path) -> io::Result<()> {
        publish(&self.temp, to, false)?;
        self.file = None;
        Ok(())
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        self.file = None;
        let _ = fs::remove_file(&self.temp);
    }
}

/// The journal as it was read, and what tells whether it is still that journal.
///
/// A writer reads and decides from a snapshot without the journal lock, then takes the lock
/// and publishes only when [`Snapshot::unchanged`] holds: every journal change is an append
/// or a replacement of the file, so the same file with the same length is the same journal.
struct Snapshot {
    replay: journal::Replayed,
    len: u64,
    identity: Option<(u64, u128)>,
    /// The content's digest, kept only on a volume that gives a file no identity.
    digest: Option<mdcap_model::revision::Revision>,
}

impl Snapshot {
    fn read(root: &Path) -> io::Result<Self> {
        let mut bytes = Vec::new();
        let identity = match File::open(root.join("journal.txt")) {
            Ok(mut file) => {
                file.read_to_end(&mut bytes)?;
                disk::named_identity(&file).ok()
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let replay = journal::replay(&String::from_utf8_lossy(&bytes));
        if replay.newer_than_known {
            return Err(io::Error::other(
                "The capture journal belongs to a newer mdcap",
            ));
        }
        Ok(Self {
            replay,
            len: bytes.len() as u64,
            identity,
            digest: identity
                .is_none()
                .then(|| mdcap_model::revision::Revision::of(&bytes)),
        })
    }

    /// Whether the journal is still what was read. Call with the journal lock held.
    fn unchanged(&self, root: &Path) -> io::Result<bool> {
        let mut file = match File::open(root.join("journal.txt")) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(self.len == 0 && self.identity.is_none());
            }
            Err(error) => return Err(error),
        };
        if file.metadata()?.len() != self.len {
            return Ok(false);
        }
        match (self.identity, self.digest) {
            (Some(identity), _) => Ok(disk::named_identity(&file).ok() == Some(identity)),
            (None, digest) => {
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes)?;
                Ok(digest == Some(mdcap_model::revision::Revision::of(&bytes)))
            }
        }
    }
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

mod recfile;
pub use recfile::{
    Ack, BatchSink, CloseReport, FreeSpace, LOW_DISK_BYTES, LowDisk, QueueLimits, RecEvent,
    RecFileStatus, RecFileWorker, START_FREE_BYTES, SystemFreeSpace, ensure_free_space,
};
mod finish;
pub use finish::{
    CLIP_FILE, Finish, Published, RecordingDrops, SCRATCH_MARGIN, finish_active_recording,
    finish_recording, finish_recording_with_drops,
};
mod recovery;
pub use recovery::{
    RecordingRecovery, RecoveredRecording, acknowledge_recovery_offers, pending_recovery_offers,
    recover_recordings, recover_startup_recordings,
};
mod unmarked;
pub use unmarked::{
    QUIET as UNMARKED_QUIET, Reconciliation, UnmarkedRecording, UnmarkedState,
    reconcile_unmarked_recordings, unmarked_recordings,
};
mod completion;
mod copy_destination;
pub mod owned;
pub use completion::{
    ExportLock, ExportOutcome, LEGACY_THUMBNAIL_MARKER, PENDING, PendingCompletion, THUMBNAIL,
    THUMBNAIL_ATTEMPTS, THUMBNAIL_FAILURES, claim_thumbnail, completion_log, export_recording,
    has_export_receipts, mark_export_pending, note_thumbnail_failure, note_thumbnail_timeout,
    pending_completions, recording_in_progress, retire_inactive, sweep_export_stages,
    thumbnail_needed,
};
#[cfg(windows)]
pub use copy_destination::copy_stuck_now;
pub use copy_destination::{
    CopyDestination, FolderIdentity, NETWORK_FOLDER_REFUSED, StuckCopied, StuckCopy, StuckReason,
    is_network_folder, stuck_copies,
};
#[cfg(windows)]
pub mod in_use;
#[cfg(windows)]
pub mod presence;
mod recording;
#[cfg(windows)]
pub mod retention;
mod verified_rewrite;
pub use recording::{
    ClaimedRecording, PART_FILE, RecordingStart, StartedRecording, UnfinishedRecording,
    claim_recording, discard_empty_recording, discard_recording, request_recording_discard,
    resume_recording_discard, start_recording, unfinished_recordings,
};

#[cfg(windows)]
mod disk;
#[cfg(windows)]
mod paths;
#[cfg(windows)]
mod thumbnail;
#[cfg(windows)]
use disk::{create_temp, reveal, same_volume, sync_dir, volumes_share};
#[cfg(windows)]
pub use thumbnail::recording_thumbnail;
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
    pub(super) fn volumes_share(a: &Path, b: &Path) -> Option<bool> {
        use std::os::unix::fs::MetadataExt;
        Some(fs::metadata(a).ok()?.dev() == fs::metadata(b).ok()?.dev())
    }
    pub(super) fn sync_dir(path: &Path) -> io::Result<()> {
        File::open(path)?.sync_all()
    }
    pub(super) fn stable_file_identity(file: &File) -> Option<(u64, u128)> {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata().ok()?;
        Some((meta.dev(), u128::from(meta.ino())))
    }
    pub(super) fn remove_identified(path: &Path, id: (u64, u128)) -> io::Result<bool> {
        let Ok(file) = File::open(path) else {
            return Ok(false);
        };
        if stable_file_identity(&file) != Some(id) {
            return Ok(false);
        }
        fs::remove_file(path)?;
        Ok(true)
    }
    pub(super) fn named_identity(file: &File) -> io::Result<(u64, u128)> {
        stable_file_identity(file).ok_or_else(|| io::Error::other("No file identity"))
    }
    /// The Windows times a stamp compares. Elsewhere there are none, so stamps use content.
    #[allow(non_snake_case)]
    pub(super) struct FileBasic {
        pub LastWriteTime: i64,
        pub ChangeTime: i64,
    }
    pub(super) fn file_basic(_: &File) -> io::Result<FileBasic> {
        Err(io::ErrorKind::Unsupported.into())
    }
    pub(super) fn open_pinned(path: &Path) -> io::Result<File> {
        File::open(path)
    }
    pub(super) fn remove_verified(
        path: &Path,
        limit: u64,
        expected: impl FnOnce(&[u8]) -> bool,
    ) -> io::Result<bool> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
            Err(error) => return Err(error),
        };
        if !metadata.is_file() || metadata.len() > limit || !expected(&fs::read(path)?) {
            return Ok(false);
        }
        fs::remove_file(path)?;
        Ok(true)
    }
}
#[cfg(not(windows))]
use disk::{create_temp, reveal, same_volume, sync_dir, volumes_share};
#[cfg(windows)]
pub use paths::{
    default_folder, local_fields, recording_export_stem, recording_export_stem_with_template,
    recordings_folder,
};

/// Looks up a live capture and its kind in the journal. Deleted IDs are absent.
pub fn capture_by_id(root: &Path, id: CaptureId) -> io::Result<Option<journal::Capture>> {
    Ok(read_captures(root)?.get(id).cloned())
}

fn read_captures(root: &Path) -> io::Result<journal::Replayed> {
    let bytes = match fs::read(root.join("journal.txt")) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(journal::Replayed::default()),
        Err(e) => return Err(e),
    };
    let replay = journal::replay(&String::from_utf8_lossy(&bytes));
    if replay.newer_than_known {
        return Err(io::Error::other(
            "The capture journal belongs to a newer mdcap",
        ));
    }
    Ok(replay)
}

mod acts;
pub use acts::{Deletion, Kept, Starred, delete_captures, set_starred};
mod shelf;
pub use shelf::{bytes_on_disk, search_items};
#[cfg(windows)]
pub use shelf::{local_moment, today};
mod history;
pub use history::{
    History, HistoryEntry, Output, ScreenshotSource, ViewOnly, history, history_entry,
    load_screenshot, load_stored_screenshot, screenshot_picture, screenshot_source,
    stored_screenshot_source, thumbnail_picture, verify_screenshot_output,
};
mod repair;
pub use repair::{JournalStamp, Repair, journal_stamp, repair_journal};
#[cfg(windows)]
pub use repair::{remove_stale_status, save_png_as_from, sweep_save_as};
#[cfg(windows)]
mod status;
#[cfg(windows)]
pub use status::{StatusFile, library_identity};

/// Finds the candidate clip path for a live recording in the local-date tree.
/// The file may not have been published yet.
pub fn recording_clip(root: &Path, id: CaptureId) -> io::Result<Option<PathBuf>> {
    let Some(capture) = capture_by_id(root, id)? else {
        return Ok(None);
    };
    recording_clip_path(root, &capture, || Ok(()))
}

/// Uses a recording directory already resolved by the history snapshot.
pub fn recording_clip_for_entry(root: &Path, entry: &HistoryEntry) -> io::Result<Option<PathBuf>> {
    if recording::discard_intent_path(root, entry.capture.id).try_exists()? {
        return Ok(None);
    }
    let Some(dir) = &entry.directory else {
        return Ok(None);
    };
    Ok(safe_capture_directory(root, dir)?.then(|| dir.join(CLIP_FILE)))
}

/// Finds the candidate path using a capture from the caller's journal snapshot.
/// Calls `check` before walking each directory and inspecting its entries.
pub fn recording_clip_path(
    root: &Path,
    capture: &journal::Capture,
    check: impl Fn() -> io::Result<()>,
) -> io::Result<Option<PathBuf>> {
    let id = capture.id;
    if capture.kind != CaptureKind::Recording {
        return Ok(None);
    }
    if recording::discard_intent_path(root, id).try_exists()? {
        return Ok(None);
    }
    let mut found = None;
    history::walk_capture_dirs(root, 0, &check, &mut |candidate, directory| {
        if candidate == id && found.replace(directory.join(CLIP_FILE)).is_some() {
            return Err(io::Error::other("Duplicate recording directories"));
        }
        Ok(())
    })?;
    if recording::discard_intent_path(root, id).try_exists()? {
        return Ok(None);
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_region_png_keeps_uncaptured_pixels_transparent_after_replay() {
        use mdcap_model::overlay::RegionDisplay;
        let root = test_root("repeat-pieces");
        let bounds = Rect::new(0, 0, 3, 2);
        let left = RegionDisplay {
            id: 1,
            bounds: Rect::new(0, 0, 1, 2),
            dpi: 96,
        };
        let right = RegionDisplay {
            id: 2,
            bounds: Rect::new(2, 1, 1, 1),
            dpi: 96,
        };
        let center = RegionDisplay {
            id: 3,
            bounds: Rect::new(1, 0, 1, 2),
            dpi: 96,
        };
        let stored = store_fast(&root, &sample(bounds, &[bounds]), &[0; 6]).unwrap();
        let parts = [left, right]
            .into_iter()
            .filter_map(|d| d.record_piece(bounds))
            .collect::<Vec<_>>();
        finish(
            &root,
            &stored,
            Some(bounds),
            "saved",
            None,
            "fixture",
            &parts,
        )
        .unwrap();
        let region = last_region(&root, &[left, center, right]).unwrap().unwrap();
        let image = picture(&[0x123456; 6], bounds, region.bounds, &region.pieces).unwrap();
        let encoded = png(&image).unwrap();
        let file = stored.directory.join("repeat.png");
        fs::write(&file, encoded).unwrap();
        verify_image(&file, &image).unwrap();
        assert_eq!(
            image
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| p[3])
                .collect::<Vec<_>>(),
            [255, 0, 0, 255, 0, 255]
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn live_commit_is_readable_and_journaled_before_delivery() {
        let root = test_root("live-commit");
        let rect = Rect::new(0, 0, 1, 1);
        let stored = store_fast(&root, &sample(rect, &[rect]), &[0]).unwrap();
        let live = Image::new(1, 1, vec![14, 21, 170, 255]).unwrap();
        let png = png(&live).unwrap();
        let provenance = ["picture_file=exact.png".into()];
        let path = stored.directory.join(crate::owned::EXACT);
        fs::create_dir(&path).unwrap();
        assert!(
            commit_confirmed_picture(
                &root,
                &stored,
                rect,
                &png,
                "live test",
                &provenance,
                ConfirmedPicture::Live
            )
            .is_err()
        );
        let replay = || journal::replay(&fs::read_to_string(root.join("journal.txt")).unwrap());
        assert!(!replay().get(stored.id).unwrap().used);
        fs::remove_dir(&path).unwrap();
        commit_confirmed_picture(
            &root,
            &stored,
            rect,
            &png,
            "live test",
            &provenance,
            ConfirmedPicture::Live,
        )
        .unwrap();
        verify_image(&path, &live).unwrap();
        let state = replay();
        let entry = state.get(stored.id).unwrap();
        assert!(entry.used);
        assert!(entry.extras.used.contains(&provenance[0]));
        assert!(entry.extras.used.contains(&"outcome=confirmed-live".into()));
        finish(
            &root,
            &stored,
            Some(rect),
            "saved",
            None,
            "live test",
            &provenance,
        )
        .unwrap();
        let meta = fs::read_to_string(stored.directory.join(crate::owned::META)).unwrap();
        assert_eq!(meta.matches("outcome=").count(), 1);
        assert!(meta.contains("outcome=saved"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn key_commit_preserves_the_recovery_original_and_journals_the_gpu_picture() {
        let root = test_root("key-commit");
        let rect = Rect::new(0, 0, 1, 1);
        let stored = store_fast(&root, &sample(rect, &[rect]), &[0]).unwrap();
        let original = stored.directory.join(crate::owned::ORIGINAL);
        let before = fs::read(&original).unwrap();
        let image = Image::new(1, 1, vec![2, 4, 6, 255]).unwrap();
        commit_confirmed_picture(
            &root,
            &stored,
            rect,
            &png(&image).unwrap(),
            "held GPU frame",
            &[],
            ConfirmedPicture::Key,
        )
        .unwrap();
        assert_eq!(fs::read(original).unwrap(), before);
        verify_image(&stored.directory.join(crate::owned::EXACT), &image).unwrap();
        let state = journal::replay(&fs::read_to_string(root.join("journal.txt")).unwrap());
        let entry = state.get(stored.id).unwrap();
        assert!(entry.used);
        assert!(entry.extras.used.contains(&"picture_file=exact.png".into()));
        assert!(entry.extras.used.contains(&"outcome=confirmed-key".into()));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn fallback_replaces_a_previously_published_picture_and_clears_selection() {
        let root = test_root("fallback-provenance");
        let rect = Rect::new(0, 0, 1, 1);
        let stored = store_fast(&root, &sample(rect, &[rect]), &[0]).unwrap();
        finish(
            &root,
            &stored,
            Some(rect),
            "confirmed-live",
            None,
            "live",
            &["picture_file=exact.png".into()],
        )
        .unwrap();
        finish(
            &root,
            &stored,
            None,
            "cancelled",
            None,
            "live failed",
            &["picture_file=original.png".into()],
        )
        .unwrap();
        let meta = fs::read_to_string(stored.directory.join(crate::owned::META)).unwrap();
        assert!(meta.contains("picture_file=original.png"));
        assert!(!meta.contains("picture_file=exact.png"));
        let state = journal::replay(&fs::read_to_string(root.join("journal.txt")).unwrap());
        assert!(!state.get(stored.id).unwrap().used);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recovery_retries_directory_removal_after_discard_was_journaled() {
        let root = test_root("discard-retry");
        let rect = Rect::new(0, 0, 1, 1);
        let shot = sample(rect, std::slice::from_ref(&rect));
        let stored = store_fast(&root, &shot, &[0]).unwrap();
        let kept = store_fast(&root, &shot, &[1]).unwrap();
        let blocker = stored.directory.join("folder-in-use");
        fs::create_dir(&blocker).unwrap();
        assert!(discard(&root, &stored).is_err());
        assert!(
            root.join("tmp")
                .join(format!("{}.discard", stored.id))
                .is_file()
        );
        fs::remove_dir(blocker).unwrap();
        recover(&root, None).unwrap();
        assert!(!stored.directory.exists());
        assert!(
            !root
                .join("tmp")
                .join(format!("{}.discard", stored.id))
                .exists()
        );
        assert!(kept.directory.join(crate::owned::ORIGINAL).is_file());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn explicit_discard_tombstones_the_id_and_removes_the_original() {
        let root = test_root("discard");
        let rect = Rect::new(0, 0, 1, 1);
        let shot = sample(rect, std::slice::from_ref(&rect));
        let first = store_fast(&root, &shot, &[0]).unwrap();
        discard(&root, &first).unwrap();
        assert!(!first.directory.exists());
        let state = journal::replay(&fs::read_to_string(root.join("journal.txt")).unwrap());
        assert!(state.captures.is_empty());
        assert_eq!(state.highest_id, Some(first.id));
        assert!(store_fast(&root, &shot, &[0]).unwrap().id > first.id);
        fs::remove_dir_all(root).unwrap();
    }

    pub(super) fn test_root(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "test-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    pub(super) fn sample(bounds: Rect, coverage: &[Rect]) -> Shot<'_> {
        Shot {
            time_ms: 10,
            fields: Fields {
                year: 2026,
                month: 12,
                day: 4,
                ..Fields::default()
            },
            bounds,
            pointer: Some((0, 0)),
            displays: "",
            coverage,
            cursor: None,
        }
    }

    #[test]
    fn fast_original_replays_before_compression_and_bad_pending_is_quarantined() {
        let root = test_root("fast-original");
        let bounds = Rect::new(-1, 0, 2, 1);
        let pixels = [0x112233, 0xabcdef];
        let coverage = [Rect::new(-1, 0, 1, 1)];
        let shot = sample(bounds, &coverage);
        std::fs::create_dir_all(root.join("tmp")).unwrap();
        let bad = root.join("tmp/00000000000000000001-0000000000000000.pending");
        std::fs::write(&bad, [0xff, 0xfe]).unwrap();
        let stored = store_fast(&root, &shot, &pixels).unwrap();
        let replay = journal::replay(&std::fs::read_to_string(root.join("journal.txt")).unwrap());
        assert!(!replay.get(stored.id).unwrap().used);
        let path = stored.directory.join(crate::owned::ORIGINAL);
        verify(&path, &pixels, bounds, bounds, &coverage).unwrap();
        let fast = std::fs::read(&path).unwrap();
        recover(&root, None).unwrap();
        assert_eq!(
            std::fs::read(bad.with_extension("quarantine")).unwrap(),
            [0xff, 0xfe]
        );
        assert!(!bad.exists());
        compress_original(
            &stored,
            &picture(&pixels, bounds, bounds, &coverage).unwrap(),
        )
        .unwrap();
        verify(&path, &pixels, bounds, bounds, &coverage).unwrap();
        assert_ne!(std::fs::read(&path).unwrap(), fast);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn late_provenance_fills_missing_fields_without_duplicate_metadata() {
        let root = test_root("provenance");
        let bounds = Rect::new(-1, 0, 2, 1);
        let coverage = [bounds];
        let mut shot = sample(bounds, &coverage);
        shot.fields.app = "Edge".into();
        shot.pointer = None;
        let stored = store_fast(&root, &shot, &[0, 0]).unwrap();
        let path = stored.directory.join(crate::owned::META);
        let before = fs::read_to_string(&path).unwrap();
        assert!(before.contains("source=Edge\n"));
        assert!(!before.contains("title="));
        assert!(!before.contains("pointer="));
        for _ in 0..2 {
            describe(
                &stored,
                "Other",
                "A page",
                Some((-1, 0)),
                "display=-1,0,2,1\n",
                None,
            )
            .unwrap();
        }
        let after = fs::read_to_string(&path).unwrap();
        for line in [
            "source=Edge",
            "title=A page",
            "pointer=-1,0",
            "display=-1,0,2,1",
        ] {
            assert_eq!(
                after.lines().filter(|old| *old == line).count(),
                1,
                "{after}"
            );
        }
        assert!(!after.contains("source=Other"));
        let update = ["title=A page".into()];
        finish(&root, &stored, None, "cancelled", None, "unused", &update).unwrap();
        let state = journal::replay(&fs::read_to_string(root.join("journal.txt")).unwrap());
        let capture = state.get(stored.id).unwrap();
        assert_eq!(capture.app, "Edge");
        assert!(capture.extras.used.contains(&update[0]));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn compression_cannot_replace_durable_pixels_with_different_coverage() {
        let root = test_root("different-pixels");
        let bounds = Rect::new(-1, 0, 2, 1);
        let coverage = [Rect::new(-1, 0, 1, 1)];
        let pixels = [0x112233, 0xabcdef];
        let stored = store_fast(&root, &sample(bounds, &coverage), &pixels).unwrap();
        let path = stored.directory.join(crate::owned::ORIGINAL);
        let before = fs::read(&path).unwrap();
        let incorrect = picture(&pixels, bounds, bounds, &[bounds]).unwrap();
        assert!(
            compress_original(&stored, &incorrect)
                .unwrap_err()
                .to_string()
                .contains("pixels differ")
        );
        assert_eq!(fs::read(&path).unwrap(), before);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn old_capture_local_temporaries_and_quarantines_are_removed_without_touching_recent_files() {
        let root = test_root("old-artifacts");
        let bounds = Rect::new(0, 0, 1, 1);
        let stored = store_fast(&root, &sample(bounds, &[bounds]), &[0]).unwrap();
        let quarantine = |suffix| {
            root.join("tmp")
                .join(format!("{}.{}", stored.id.to_text(), suffix))
        };
        let old = [
            stored.directory.join(".mdcap-1-4.tmp"),
            quarantine("quarantine"),
            quarantine("quarantine-1"),
        ];
        let kept = [
            stored.directory.join(".mdcap-1-5.tmp"),
            quarantine("quarantine-2"),
        ];
        let foreign = [
            stored.directory.join("custom.tmp"),
            root.join("tmp/foreign.quarantine"),
        ];
        for path in old.iter().chain(&foreign) {
            File::create(path)
                .unwrap()
                .set_modified(std::time::SystemTime::now() - Duration::from_secs(25 * 3600))
                .unwrap();
        }
        for path in &kept {
            fs::write(path, b"recent").unwrap();
        }
        recover(&root, None).unwrap();
        assert!(old.iter().all(|path| !path.exists()));
        assert!(kept.iter().chain(&foreign).all(|path| path.exists()));
        assert!(stored.directory.join(crate::owned::ORIGINAL).is_file());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn quarantined_reservations_reap_only_old_unjournaled_capture_folders() {
        let root = test_root("quarantined-orphans");
        let bounds = Rect::new(0, 0, 1, 1);
        let stored = store_fast(&root, &sample(bounds, &[bounds]), &[0]).unwrap();
        let ancient = std::time::SystemTime::now() - Duration::from_secs(25 * 3600);
        let marker = |id: CaptureId| {
            root.join("tmp")
                .join(format!("{}.quarantine", id.to_text()))
        };
        let old_file = |path: &Path| {
            fs::write(path, [0xff, 0xfe]).unwrap();
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(ancient)
                .unwrap();
        };
        old_file(&marker(stored.id));
        File::options()
            .write(true)
            .open(stored.directory.join(crate::owned::ORIGINAL))
            .unwrap()
            .set_modified(ancient)
            .unwrap();
        File::options()
            .write(true)
            .open(stored.directory.join(crate::owned::META))
            .unwrap()
            .set_modified(ancient)
            .unwrap();

        let mut ids = Ids::resume(stored.id);
        let (orphan_id, recent_id, recent_marker_id) = (ids.next(10), ids.next(10), ids.next(10));
        let orphan_dir = |id: CaptureId| {
            stored
                .directory
                .with_file_name(format!("000001-{}", id.to_text()))
        };
        for id in [orphan_id, recent_id, recent_marker_id] {
            let dir = orphan_dir(id);
            fs::create_dir(&dir).unwrap();
            if id == recent_id {
                fs::write(dir.join(crate::owned::ORIGINAL), b"recent").unwrap();
            } else {
                old_file(&dir.join(crate::owned::ORIGINAL));
            }
            if id == recent_marker_id {
                fs::write(marker(id), b"recent").unwrap();
            } else {
                old_file(&marker(id));
            }
        }
        recover(&root, None).unwrap();
        assert!(!orphan_dir(orphan_id).exists());
        assert!(!marker(orphan_id).exists());
        assert!(!marker(stored.id).exists());
        assert!(stored.directory.join(crate::owned::ORIGINAL).is_file());
        for id in [recent_id, recent_marker_id] {
            assert!(orphan_dir(id).join(crate::owned::ORIGINAL).is_file());
            assert!(marker(id).is_file());
        }
        fs::remove_dir_all(root).unwrap();
    }

    fn expired_quarantine(root: &Path, id: CaptureId) -> (PathBuf, PathBuf) {
        let dir = root
            .join("2026/12/04")
            .join(format!("000001-{}", id.to_text()));
        let marker = root
            .join("tmp")
            .join(format!("{}.quarantine", id.to_text()));
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(marker.parent().unwrap()).unwrap();
        for path in [dir.join(crate::owned::ORIGINAL), marker.clone()] {
            File::create(path)
                .unwrap()
                .set_modified(std::time::SystemTime::now() - Duration::from_secs(25 * 3600))
                .unwrap();
        }
        (dir, marker)
    }

    #[test]
    fn quarantine_cleanup_accepts_a_torn_tail_and_an_appended_record_but_refuses_unsafe_damage() {
        let root = test_root("quarantine-torn-tail");
        let path = root.join("journal.txt");
        let kept = CaptureId::new(2, 0);
        let (fragment_dir, fragment_marker) = expired_quarantine(&root, kept);
        let (orphan, marker) = expired_quarantine(&root, CaptureId::new(3, 0));
        let fragment = format!("created\t{}\t2", kept.to_text());
        let text = format!("{}{fragment}", journal::header());
        fs::write(&path, &text).unwrap();
        recover(&root, None).unwrap();
        assert!(!orphan.exists());
        assert!(!marker.exists());
        assert!(fragment_marker.is_file());

        let (orphan, marker) = expired_quarantine(&root, CaptureId::new(4, 0));
        let valid = journal::encode(&Record::Used {
            id: kept,
            used: false,
            extra: vec![],
        });
        fs::write(&path, format!("{text}\n{valid}")).unwrap();
        recover(&root, None).unwrap();
        assert!(!orphan.exists());
        assert!(!marker.exists());
        assert!(!fragment_marker.exists());
        assert!(fragment_dir.is_dir());

        let (orphan, marker) = expired_quarantine(&root, CaptureId::new(5, 0));
        let bad_checksum = valid.replacen("\t0\t", "\t1\t", 1);
        assert_ne!(valid, bad_checksum);
        fs::write(&path, format!("{text}\n{bad_checksum}")).unwrap();
        recover(&root, None).unwrap();
        assert!(orphan.is_dir());
        assert!(marker.is_file());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn quarantine_cleanup_skips_an_unexpected_file_and_keeps_sweeping() {
        let root = test_root("quarantine-folder-error");
        let (blocked, blocked_marker) = expired_quarantine(&root, CaptureId::new(1, 0));
        let unexpected = blocked.join("unexpected.txt");
        fs::write(&unexpected, "unrelated file").unwrap();
        let (orphan, marker) = expired_quarantine(&root, CaptureId::new(2, 0));
        #[cfg(windows)]
        let (locked, locked_marker, lock) = {
            use std::os::windows::fs::OpenOptionsExt;
            let (locked, marker) = expired_quarantine(&root, CaptureId::new(3, 0));
            let lock = OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(locked.join(crate::owned::ORIGINAL))
                .unwrap();
            (locked, marker, lock)
        };
        fs::write(root.join("journal.txt"), journal::header()).unwrap();
        recover(&root, None).unwrap();
        assert!(unexpected.is_file());
        assert!(blocked.join(crate::owned::ORIGINAL).is_file());
        assert!(blocked_marker.is_file());
        assert!(!orphan.exists());
        assert!(!marker.exists());
        #[cfg(windows)]
        {
            assert!(locked.is_dir());
            assert!(locked_marker.is_file());
            drop(lock);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn quarantine_adopts_complete_orphans_and_respects_journal_and_metadata_ids() {
        let root = test_root("quarantine-readable-original");
        let [adopted, torn, deleted, mismatched] = [1, 2, 3, 4].map(|time| CaptureId::new(time, 0));
        let (dir, marker) = expired_quarantine(&root, adopted);
        let (torn_dir, torn_marker) = expired_quarantine(&root, torn);
        let (deleted_dir, _) = expired_quarantine(&root, deleted);
        let (mismatch_dir, mismatch_marker) = expired_quarantine(&root, mismatched);
        let image = Image::new(1, 1, vec![3, 4, 5, 255]).unwrap();
        let fast = fast_png(&image).unwrap();
        for directory in [&dir, &torn_dir, &deleted_dir, &mismatch_dir] {
            fs::write(directory.join(crate::owned::ORIGINAL), &fast).unwrap();
        }
        fs::write(&marker, b"invalid reservation").unwrap(); // A fresh marker can be adopted.
        fs::write(
            dir.join(crate::owned::META),
            format!("id={adopted}\ntime_ms=42\nsource=Edge\ntitle=A page\n"),
        )
        .unwrap();
        fs::write(
            mismatch_dir.join(crate::owned::META),
            format!("id={adopted}\n"),
        )
        .unwrap();
        let journal = root.join("journal.txt");
        let deletion = journal::encode(&Record::Deleted {
            id: deleted,
            extra: vec![],
        });
        fs::write(
            &journal,
            format!("{}{deletion}created\t{torn}\t2", journal::header()),
        )
        .unwrap();
        for _ in 0..2 {
            recover(&root, None).unwrap();
            let replay = journal::replay(&fs::read_to_string(&journal).unwrap());
            assert_eq!(replay.captures.len(), 1);
            assert_eq!(replay.duplicates, 0);
            let found = replay.get(adopted).unwrap();
            assert_eq!((found.width, found.height, found.time_ms), (1, 1, 42));
            assert_eq!((&*found.app, &*found.title), ("Edge", "A page"));
            assert!(!found.used);
        }
        assert!(!marker.exists());
        assert!(torn_marker.is_file());
        assert!(mismatch_marker.is_file());
        for directory in [dir, torn_dir, deleted_dir, mismatch_dir] {
            assert_eq!(
                fs::read(directory.join(crate::owned::ORIGINAL)).unwrap(),
                fast
            );
        }
        assert!(
            root.join("tmp")
                .join(format!("{adopted}.compress"))
                .is_file()
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn date_shaped_files_do_not_hide_branches_from_quarantine_cleanup() {
        let root = test_root("quarantine-date-files");
        let (dir, marker) = expired_quarantine(&root, CaptureId::new(1, 0));
        let other_files = [
            root.join("2025"),
            root.join("2026/11"),
            root.join("2026/12/03"),
        ];
        for file in &other_files {
            fs::write(file, "unrelated file").unwrap();
        }
        fs::write(root.join("journal.txt"), journal::header()).unwrap();
        recover(&root, None).unwrap();
        assert!(!dir.exists());
        assert!(!marker.exists());
        assert!(other_files.iter().all(|file| file.is_file()));
        fs::remove_dir_all(root).unwrap();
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
            &stored.directory.join(crate::owned::ORIGINAL),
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
        store_with(&root, &shot, &[0x123456], false, |step| {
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
            let preserved = !matches!(stage, Stage::HighWater | Stage::Reserved | Stage::Directory);
            assert_eq!(orphan.exists(), preserved, "{stage:?}");
            assert!(
                !root
                    .join("tmp")
                    .join(format!("{original_id}.pending"))
                    .exists()
            );
            let replay = journal::replay(&fs::read_to_string(&journal_path).unwrap());
            assert_eq!(replay.get(original_id).is_some(), preserved);
            assert_eq!(replay.damaged, 0);
            if preserved {
                assert!(!replay.get(original_id).unwrap().used);
                verify(
                    &orphan.join(crate::owned::ORIGINAL),
                    &[0x123456],
                    bounds,
                    bounds,
                    &[bounds],
                )
                .unwrap();
            }
            let next = store(&root, &shot, &[0]).unwrap();
            assert!(next.id > original_id);
            assert_eq!(
                fs::read_dir(day).unwrap().count(),
                1 + usize::from(preserved)
            );
        }
        fs::remove_dir_all(parent).unwrap();
    }

    #[test]
    fn every_cut_of_created_adopts_the_same_complete_original_without_duplicates() {
        let root = test_root("created-byte-cuts");
        let bounds = Rect::new(-1, 0, 2, 1);
        let coverage = [bounds];
        let pixels = [0x123456, 0xfedcba];
        let mut shot = sample(bounds, &coverage);
        shot.fields.app = "Édge".into();
        shot.fields.title = "A page — Köln".into();
        for fast in [false, true] {
            let fixture = root.join(format!("fixture-{fast}"));
            let stored = store_with(&fixture, &shot, &pixels, fast, |_| Ok(())).unwrap();
            let id = stored.id;
            let relative = stored.directory.strip_prefix(&fixture).unwrap();
            let reservation = format!("{id}.pending");
            let journal_bytes = fs::read(fixture.join("journal.txt")).unwrap();
            let header = journal::header();
            let creation = journal_bytes[header.len()..]
                .split_inclusive(|&byte| byte == b'\n')
                .next()
                .unwrap();
            let source = fs::read(stored.directory.join(crate::owned::ORIGINAL)).unwrap();
            for cut in 0..=creation.len() {
                let run = root.join(format!("{fast}-{cut}"));
                let dir = run.join(relative);
                let pending = run.join("tmp").join(&reservation);
                fs::create_dir_all(&dir).unwrap();
                fs::create_dir_all(run.join("tmp")).unwrap();
                fs::write(&pending, relative.to_string_lossy().as_bytes()).unwrap();
                fs::copy(
                    stored.directory.join(crate::owned::META),
                    dir.join(crate::owned::META),
                )
                .unwrap();
                fs::write(dir.join(crate::owned::ORIGINAL), &source).unwrap();
                let bytes = [header.as_bytes(), &creation[..cut]].concat();
                fs::write(run.join("journal.txt"), bytes).unwrap();
                for _ in 0..2 {
                    recover(&run, None).unwrap();
                    let journal_bytes = fs::read(run.join("journal.txt")).unwrap();
                    let decoded = journal::replay(&String::from_utf8_lossy(&journal_bytes));
                    assert_eq!(decoded.captures.len(), 1, "fast={fast}, cut={cut}");
                    assert_eq!(decoded.duplicates, 0, "fast={fast}, cut={cut}");
                    let found = decoded.get(id).unwrap();
                    assert!(!found.used);
                    assert_eq!((found.width, found.height), (2, 1));
                    assert_eq!(found.time_ms, shot.time_ms);
                    assert_eq!(found.app, shot.fields.app);
                    assert_eq!(found.title, shot.fields.title);
                    assert!(!pending.exists());
                    assert_eq!(fs::read(dir.join(crate::owned::ORIGINAL)).unwrap(), source);
                }
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_torn_id_prevents_deleting_a_pending_folder_without_an_original() {
        let root = test_root("pending-torn-id");
        let id = CaptureId::new(11, 21);
        let (dir, _) = expired_quarantine(&root, id);
        fs::remove_file(dir.join(crate::owned::ORIGINAL)).unwrap();
        let pending = root.join("tmp").join(format!("{id}.pending"));
        fs::write(
            &pending,
            dir.strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .as_bytes(),
        )
        .unwrap();
        let journal = root.join("journal.txt");
        let key = id.to_text();
        fs::write(
            &journal,
            format!("{}created\t{}", journal::header(), &key[..key.len() - 1]),
        )
        .unwrap();
        recover(&root, None).unwrap();
        assert!(dir.is_dir());
        assert!(pending.is_file());

        fs::write(journal, journal::header()).unwrap();
        recover(&root, None).unwrap();
        assert!(!dir.exists());
        assert!(!pending.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_damaged_pending_original_moves_intact_without_a_journal_record() {
        let root = test_root("pending-damaged-original");
        let id = CaptureId::new(11, 21);
        let (dir, _) = expired_quarantine(&root, id);
        let img = Image::new(1, 1, vec![1, 2, 3, 255]).unwrap();
        let mut truncated = png(&img).unwrap();
        truncated.truncate(truncated.len() - 12); // IEND has not arrived.
        fs::write(dir.join(crate::owned::ORIGINAL), &truncated).unwrap();
        fs::write(dir.join(crate::owned::META), b"capture metadata").unwrap();
        assert_eq!(inspect_original(&dir).unwrap(), Original::Damaged);
        let pending = root.join("tmp").join(format!("{id}.pending"));
        fs::write(
            &pending,
            dir.strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .as_bytes(),
        )
        .unwrap();
        let previously_damaged = root.join("damaged").join(dir.file_name().unwrap());
        fs::create_dir_all(&previously_damaged).unwrap();
        fs::write(
            previously_damaged.join(crate::owned::ORIGINAL),
            b"previous capture",
        )
        .unwrap();
        let journal = root.join("journal.txt");
        let torn = format!("{}created\t{id}", journal::header());
        fs::write(&journal, &torn).unwrap();
        recover(&root, None).unwrap();
        recover(&root, None).unwrap();
        assert!(!dir.exists());
        assert!(!pending.exists());
        assert_eq!(fs::read_to_string(journal).unwrap(), torn);
        let moved = previously_damaged.with_file_name(format!(
            "{}-1",
            previously_damaged.file_name().unwrap().to_str().unwrap()
        ));
        assert_eq!(
            fs::read(moved.join(crate::owned::ORIGINAL)).unwrap(),
            truncated
        );
        assert_eq!(
            fs::read(moved.join(crate::owned::META)).unwrap(),
            b"capture metadata"
        );
        assert_eq!(
            fs::read(previously_damaged.join(crate::owned::ORIGINAL)).unwrap(),
            b"previous capture"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn adoption_clears_pending_and_maintenance_compresses_one_original_within_budget() {
        let root = test_root("adopted-compression-budget");
        let bounds = Rect::new(0, 0, 256, 64);
        let coverage = [bounds];
        let shot = sample(bounds, &coverage);
        let pixels = vec![0x123456; (bounds.w * bounds.h) as usize];
        let expected = picture(&pixels, bounds, bounds, &coverage).unwrap();
        let fast = fast_png(&expected).unwrap();
        let mut captures = Vec::new();
        for _ in 0..2 {
            assert!(
                store_with(&root, &shot, &pixels, true, |stage| {
                    if stage == Stage::Flushed {
                        Err(io::Error::other("interrupted before journal append"))
                    } else {
                        Ok(())
                    }
                })
                .is_err()
            );
            let id =
                CaptureId::parse(&fs::read_to_string(root.join("id-high-water")).unwrap()).unwrap();
            let pending = root.join("tmp").join(format!("{id}.pending"));
            let dir = root.join(fs::read_to_string(&pending).unwrap());
            captures.push((id, pending, dir));
        }
        recover(&root, None).unwrap();
        let journal = root.join("journal.txt");
        let replay = journal::replay(&fs::read_to_string(journal).unwrap());
        assert_eq!(replay.captures.len(), 2);
        assert_eq!(replay.duplicates, 0);
        assert!(original_needs_compression(&fast).unwrap());
        assert!(!original_needs_compression(&png(&expected).unwrap()).unwrap());

        compress_one_adopted(&root, Instant::now() + Duration::from_millis(100)).unwrap();
        for (id, pending, dir) in &captures {
            assert!(!pending.exists());
            assert!(root.join("tmp").join(format!("{id}.compress")).is_file());
            assert_eq!(fs::read(dir.join(crate::owned::ORIGINAL)).unwrap(), fast);
        }
        compress_one_adopted(&root, Instant::now() + Duration::from_secs(3)).unwrap();
        let done: Vec<_> = captures
            .iter()
            .filter(|(_, _, dir)| fs::read(dir.join(crate::owned::ORIGINAL)).unwrap() != fast)
            .collect();
        assert_eq!(done.len(), 1);
        let (id, _, dir) = done[0];
        let original = dir.join(crate::owned::ORIGINAL);
        let compressed = fs::read(&original).unwrap();
        assert!(compressed.len() < fast.len());
        assert!(
            png_chunks(&compressed)
                .any(|(kind, data)| kind == b"tEXt" && data == COMPRESSED_ORIGINAL_TAG)
        );
        assert!(!original_needs_compression(&compressed).unwrap());
        assert_eq!(
            inspect_original(dir).unwrap(),
            Original::Complete((256, 64))
        );
        let modified = fs::metadata(&original).unwrap().modified().unwrap();
        compression_request(&root, dir, *id).unwrap(); // Simulate interruption just after publication.
        for _ in 0..2 {
            compress_one_adopted(&root, Instant::now() + Duration::from_secs(3)).unwrap();
        }
        assert_eq!(
            fs::metadata(&original).unwrap().modified().unwrap(),
            modified
        );
        for (id, _, dir) in &captures {
            assert!(!root.join("tmp").join(format!("{id}.compress")).exists());
            verify_image(&dir.join(crate::owned::ORIGINAL), &expected).unwrap();
        }
        fs::remove_dir_all(root).unwrap();
    }

    fn queued_fast_original(root: &Path) -> (Stored, PathBuf, Vec<u8>) {
        let bounds = Rect::new(0, 0, 256, 64);
        let coverage = [bounds];
        let pixels = vec![0x123456; (bounds.w * bounds.h) as usize];
        let stored = store_fast(root, &sample(bounds, &coverage), &pixels).unwrap();
        compression_request(root, &stored.directory, stored.id).unwrap();
        let pending = root.join("tmp").join(format!("{}.compress", stored.id));
        let fast = fs::read(stored.directory.join(crate::owned::ORIGINAL)).unwrap();
        (stored, pending, fast)
    }

    #[test]
    fn deadline_retries_learn_and_stop_after_two_attempts() {
        let root = test_root("compression-retry-limit");
        let timeout = || Err(io::Error::new(io::ErrorKind::TimedOut, "simulated timeout"));
        for killed in [false, true] {
            let (stored, request, fast) = queued_fast_original(&root);
            let original = stored.directory.join(crate::owned::ORIGINAL);
            compress_one_adopted_with(&root, Instant::now() + Duration::from_secs(3), |_, _, _| {
                std::thread::sleep(Duration::from_millis(300));
                timeout()
            })
            .unwrap();
            let status = CompressionRequest::read(&mut File::open(&request).unwrap()).unwrap();
            assert_eq!(status.attempts, 1);
            assert!(status.measured >= Duration::from_millis(300));
            assert!(status.in_progress.is_none());

            compress_one_adopted_with(
                &root,
                Instant::now() + Duration::from_millis(280),
                |_, _, _| panic!("the updated estimate must defer this attempt"),
            )
            .unwrap();
            let status = CompressionRequest::read(&mut File::open(&request).unwrap()).unwrap();
            assert_eq!(status.attempts, 1);

            if killed {
                let interrupted = std::panic::catch_unwind(|| {
                    compress_one_adopted_with(
                        &root,
                        Instant::now() + Duration::from_secs(3),
                        |_, _, _| panic!("simulated termination before reporting elapsed time"),
                    )
                    .unwrap();
                });
                assert!(interrupted.is_err());
                let status = CompressionRequest::read(&mut File::open(&request).unwrap()).unwrap();
                assert_eq!(status.attempts, 2);
                assert!(status.in_progress.is_some());
            } else {
                compress_one_adopted_with(
                    &root,
                    Instant::now() + Duration::from_secs(3),
                    |_, _, _| timeout(),
                )
                .unwrap();
                assert!(!request.exists());
            }

            compress_one_adopted_with(&root, Instant::now() + Duration::from_secs(3), |_, _, _| {
                panic!("two recorded attempts must prevent a third encode")
            })
            .unwrap();
            assert!(!request.exists());
            assert_eq!(fs::read(original).unwrap(), fast);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bad_requests_do_not_block_later_compression() {
        let root = test_root("bad-compression-requests");
        let (_, unreadable, _) = queued_fast_original(&root);
        fs::write(&unreadable, [0xff, 0xfe]).unwrap();
        let (_, invalid, _) = queued_fast_original(&root);
        fs::write(&invalid, "../wrong-directory").unwrap();
        let (short_capture, short, _) = queued_fast_original(&root);
        let short_original = short_capture.directory.join(crate::owned::ORIGINAL);
        fs::write(&short_original, b"short read").unwrap();
        let (wrong_capture, wrong, _) = queued_fast_original(&root);
        let wrong_original = wrong_capture.directory.join(crate::owned::ORIGINAL);
        let wrong_image = Image::new(1, 1, vec![0, 1, 2, 255]).unwrap();
        let wrong_bytes = fast_png(&wrong_image).unwrap();
        fs::write(&wrong_original, &wrong_bytes).unwrap();
        let (valid_capture, valid, valid_bytes) = queued_fast_original(&root);

        compress_one_adopted(&root, Instant::now() + Duration::from_secs(3)).unwrap();
        for request in [unreadable, invalid, short, wrong, valid] {
            assert!(!request.exists(), "{}", request.display());
        }
        assert_eq!(fs::read(short_original).unwrap(), b"short read");
        assert_eq!(fs::read(wrong_original).unwrap(), wrong_bytes);
        verify_image(
            &valid_capture.directory.join(crate::owned::ORIGINAL),
            &decode_original(&valid_bytes).unwrap(),
        )
        .unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn requests_for_deleted_and_missing_ids_are_removed() {
        let root = test_root("stale-compression-requests");
        let (deleted, deleted_request, fast) = queued_fast_original(&root);
        {
            let _lock = lock(&root).unwrap();
            let (mut file, bytes) = journal(&root).unwrap();
            append(
                &mut file,
                &bytes,
                [Record::Deleted {
                    id: deleted.id,
                    extra: vec![],
                }],
            )
            .unwrap();
        }
        let tmp = root.join("tmp");
        let missing = tmp.join(format!("{}.compress", CaptureId::new(11, 0)));
        fs::write(&missing, "no matching original").unwrap();
        let active_id = CaptureId::new(12, 0);
        let active = tmp.join(format!("{active_id}.compress"));
        fs::write(&active, "adoption in progress").unwrap();
        fs::write(tmp.join(format!("{active_id}.pending")), []).unwrap();

        compress_one_adopted_with(&root, Instant::now() + Duration::from_secs(3), |_, _, _| {
            panic!("none of these requests should start compression")
        })
        .unwrap();
        assert!(!deleted_request.exists());
        assert!(!missing.exists());
        assert!(active.exists());
        assert_eq!(
            fs::read(deleted.directory.join(crate::owned::ORIGINAL)).unwrap(),
            fast
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recovery_repairs_used_default_after_a_torn_creation_batch() {
        let root = test_root("torn-creation");
        let bounds = Rect::new(0, 0, 1, 1);
        let shot = sample(bounds, std::slice::from_ref(&bounds));
        let result = store_with(&root, &shot, &[12], false, |stage| {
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
        let stored = store_with(&root, &shot, &[17], false, |stage| {
            if stage == Stage::Original {
                recover(&root, None)?;
                assert_eq!(fs::read_dir(root.join("tmp"))?.count(), 1);
            }
            Ok(())
        })
        .unwrap();
        assert!(stored.directory.join(crate::owned::ORIGINAL).is_file());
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
        let path = std::env::temp_dir().join(format!(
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
            pointer: Some((0, 0)),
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
        let bytes = fs::read(a.directory.join(crate::owned::ORIGINAL)).unwrap();
        verify(
            &a.directory.join(crate::owned::ORIGINAL),
            &[0xff11ee],
            bounds,
            bounds,
            &[bounds],
        )
        .unwrap();
        assert!(
            verify(
                &a.directory.join(crate::owned::ORIGINAL),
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
            fs::read(a.directory.join(crate::owned::ORIGINAL_HDR)).unwrap(),
            b"encoded image"
        );
        assert_eq!(
            fs::read(a.directory.join(crate::owned::ORIGINAL)).unwrap(),
            bytes
        );
        assert_eq!(
            fs::read(a.directory.join(crate::owned::EXACT)).unwrap(),
            bytes
        );
        finish(
            &path,
            &a,
            Some(bounds),
            "saved",
            Some(&export),
            "GDI copy used",
            &[],
        )
        .unwrap();
        finish(&path, &b, None, "cancelled", None, "unused", &[]).unwrap();
        let replay = journal::replay(&fs::read_to_string(path.join("journal.txt")).unwrap());
        assert_eq!(replay.damaged, 1);
        assert_eq!(replay.captures.len(), 2);
        assert!(replay.get(a.id).unwrap().used);
        assert!(!replay.get(b.id).unwrap().used);
        fs::remove_dir_all(path).unwrap();
    }
}

#[cfg(test)]
mod export_review_tests {
    use super::*;
    #[test]
    fn cleanup_failure_is_not_a_publication_failure() {
        let dir =
            std::env::temp_dir().join(format!("mdcap-stage-failed-reclaim-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = publish_stream_with_cleanup(
            &dir,
            "out.mp4",
            &std::sync::atomic::AtomicBool::new(false),
            |file| file.write_all(b"complete"),
            |_| Err(io::Error::other("reclaim failed")),
            |from, to| publish(from, to, false),
        )
        .unwrap();
        assert_eq!(fs::read(path).unwrap(), b"complete");
        fs::remove_file(dir.join("out.mp4")).unwrap();
        fs::remove_dir(dir).unwrap();
    }
    #[cfg(windows)]
    #[test]
    fn completed_stage_is_visible_before_atomic_publication() {
        use std::os::windows::fs::MetadataExt;
        let dir = std::env::temp_dir().join(format!("mdcap-stage-visible-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = publish_stream_with_cleanup(
            &dir,
            "out.mp4",
            &std::sync::atomic::AtomicBool::new(false),
            |file| {
                let stage = fs::read_dir(&dir)?.next().unwrap()?.path();
                assert_ne!(fs::metadata(stage)?.file_attributes() & 2, 0);
                file.write_all(b"complete")
            },
            |_| Ok(()),
            |from, to| {
                assert_eq!(fs::metadata(from)?.file_attributes() & 2, 0);
                assert!(!to.exists());
                publish(from, to, false)
            },
        )
        .unwrap();
        assert_eq!(fs::metadata(&path).unwrap().file_attributes() & 2, 0);
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }
    #[test]
    fn export_reclaims_only_old_unlocked_stages() {
        let dir = std::env::temp_dir().join(format!("mdcap-stage-age-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let stale = dir.join(".mdcap-11-12.tmp");
        let recent = dir.join(".mdcap-11-13.tmp");
        let foreign = dir.join(".mdcap-other.tmp");
        for path in [&stale, &recent, &foreign] {
            fs::write(path, b"data").unwrap();
        }
        File::options()
            .write(true)
            .open(&stale)
            .unwrap()
            .set_modified(
                std::time::SystemTime::now() - EXPORT_STAGE_MAX_AGE - Duration::from_secs(1),
            )
            .unwrap();
        let result = publish_stream(
            &dir,
            "out.mp4",
            &std::sync::atomic::AtomicBool::new(false),
            |f| f.write_all(b"done"),
        )
        .unwrap();
        assert!(!stale.exists());
        assert!(recent.exists() && foreign.exists());
        for path in [recent, foreign, result] {
            fs::remove_file(path).unwrap();
        }
        fs::remove_dir(dir).unwrap();
    }
    #[test]
    fn panic_and_cancel_leave_no_stage() {
        let dir = std::env::temp_dir().join(format!("mdcap-panic-stage-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let result = std::panic::catch_unwind(|| {
            let _ = publish_stream(
                &dir,
                "out.mp4",
                &std::sync::atomic::AtomicBool::new(false),
                |_| panic!("worker fault"),
            );
        });
        assert!(result.is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let result = publish_stream(&dir, "out.mp4", &cancel, |f| {
            f.write_all(b"partial")?;
            cancel.store(true, Ordering::Relaxed);
            Ok(())
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::remove_dir(dir).unwrap();
    }
    #[test]
    fn abandoned_stage_is_removed_but_a_locked_stage_is_preserved() {
        let dir = std::env::temp_dir().join(format!("mdcap-old-stage-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let old = dir.join(".mdcap-1-1.tmp");
        fs::write(&old, b"old").unwrap();
        let live = dir.join(".mdcap-1-2.tmp");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&live)
            .unwrap();
        file.lock().unwrap();
        remove_temps(&dir, Duration::ZERO).unwrap();
        assert!(!old.exists());
        assert!(live.exists());
        drop(file);
        fs::remove_file(live).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
