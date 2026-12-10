use super::*;
use mdcap_model::overlay::Rounded;

/// One live capture and its durable directory, if available.
#[derive(Clone, Debug)]
pub struct HistoryEntry {
    pub capture: journal::Capture,
    pub directory: Option<PathBuf>,
    pub journal_damaged: bool,
}

/// A partial replay can still list captures. Screenshot output requires intact provenance.
pub struct History {
    pub entries: Vec<HistoryEntry>,
    pub damaged: usize,
}

/// Lists captures in journal order, including unused screenshots and missing assets.
pub fn history(root: &Path) -> io::Result<History> {
    let replay = read_captures(root)?;
    let damaged = replay.damaged;
    let mut captures = replay.captures;
    captures.retain(|capture| match capture.kind {
        CaptureKind::Screenshot => true,
        CaptureKind::Recording => !recording::discard_intent_path(root, capture.id).exists(),
        _ => false,
    });
    if captures.is_empty() {
        return Ok(History {
            entries: Vec::new(),
            damaged,
        });
    }
    let mut directories = BTreeMap::new();
    walk_capture_dirs(root, 0, &|| Ok(()), &mut |id, path| {
        // Ambiguous directories must never supply the pixels for an ID.
        directories
            .entry(id)
            .and_modify(|path| *path = None)
            .or_insert(Some(path));
        Ok(())
    })?;
    let entries = captures
        .into_iter()
        .map(|capture| HistoryEntry {
            directory: directories.remove(&capture.id).flatten(),
            journal_damaged: damaged != 0,
            capture,
        })
        .collect();
    Ok(History { entries, damaged })
}

/// Resolves a capture absent from the window's current snapshot.
pub fn history_entry(
    root: &Path,
    wanted: CaptureId,
    check: impl Fn() -> io::Result<()>,
) -> io::Result<Option<HistoryEntry>> {
    let mut replay = read_captures(root)?;
    let Some(index) = replay
        .captures
        .iter()
        .position(|capture| capture.id == wanted)
    else {
        return Ok(None);
    };
    let capture = replay.captures.swap_remove(index);
    let mut directory = None;
    walk_capture_dirs(root, 0, &check, &mut |id, path| {
        if id == capture.id && directory.replace(path).is_some() {
            return Err(io::Error::other("Duplicate capture directories"));
        }
        Ok(())
    })?;
    check()?;
    Ok(Some(HistoryEntry {
        capture,
        directory,
        journal_damaged: replay.damaged != 0,
    }))
}

pub(super) fn walk_capture_dirs(
    path: &Path,
    depth: usize,
    check: &impl Fn() -> io::Result<()>,
    visit: &mut impl FnMut(CaptureId, PathBuf) -> io::Result<()>,
) -> io::Result<()> {
    check()?;
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        check()?;
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let id = if depth == 3 {
            let Some(id) = capture_dir_id(name) else {
                continue;
            };
            Some(id)
        } else {
            if !digits(name, if depth == 0 { 4 } else { 2 }) {
                continue;
            }
            None
        };
        let child = entry.path();
        let metadata = match fs::symlink_metadata(&child) {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if metadata.is_dir() && !is_reparse_point(&metadata) {
            if let Some(id) = id {
                visit(id, child)?;
            } else {
                walk_capture_dirs(&child, depth + 1, check, visit)?;
            }
        }
    }
    Ok(())
}

fn parse_geometry<const N: usize>(text: &str) -> io::Result<[i32; N]> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Invalid screenshot geometry");
    let values = text
        .split(',')
        .map(|part| part.parse().map_err(|_| invalid()))
        .collect::<io::Result<Vec<_>>>()?;
    values.try_into().map_err(|_| invalid())
}

fn geometry(text: &str) -> io::Result<Rect> {
    let [x, y, w, h] = parse_geometry(text)?;
    if w <= 0 || h <= 0 || x.checked_add(w).is_none() || y.checked_add(h).is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid screenshot bounds",
        ));
    }
    Ok(Rect::new(x, y, w, h))
}

fn field<'a>(lines: impl Iterator<Item = &'a str>, key: &str) -> Option<&'a str> {
    lines
        .filter_map(|line| line.split_once('='))
        .filter_map(|(name, value)| (name == key).then_some(value))
        .last()
}

fn ordinary_asset(directory: &Path, name: &str) -> io::Result<File> {
    let path = directory.join(name);
    let metadata = fs::symlink_metadata(&path)
        .map_err(|e| io::Error::new(e.kind(), format!("{name}: {e}")))?;
    if !metadata.is_file() || is_reparse_point(&metadata) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Invalid {name}"),
        ));
    }
    File::open(path)
}

fn bounded_asset(directory: &Path, name: &str, limit: u64) -> io::Result<Vec<u8>> {
    let file = ordinary_asset(directory, name)?;
    let too_large = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{name} exceeds the {limit}-byte limit"),
        )
    };
    if file.metadata()?.len() > limit {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(too_large());
    }
    Ok(bytes)
}

/// Reads a small completion thumbnail with limits on both encoded and decoded size.
pub fn thumbnail_picture(entry: &HistoryEntry) -> io::Result<Image> {
    let bytes = bounded_asset(entry.directory()?, THUMBNAIL, 4 * 1024 * 1024)?;
    image::decode(&bytes, image::Limits::new(1024, 1024 * 1024)).map_err(io::Error::other)
}

impl HistoryEntry {
    fn directory(&self) -> io::Result<&Path> {
        self.directory.as_deref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "Capture directory is missing or ambiguous",
            )
        })
    }

    /// Whether two snapshots can represent the same screenshot pixels.
    fn same_screenshot(&self, other: &Self) -> bool {
        !self.journal_damaged
            && !other.journal_damaged
            && self.capture.kind == CaptureKind::Screenshot
            && other.capture.kind == CaptureKind::Screenshot
            && self.capture.id == other.capture.id
            && self.capture.used == other.capture.used
            && self.capture.extras.used == other.capture.extras.used
            && self.capture.width == other.capture.width
            && self.capture.height == other.capture.height
            && self.directory == other.directory
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Provenance {
    original: Rect,
    selection: Rect,
    exact: bool,
    coverage: Vec<Rect>,
    rounded: Option<Rounded>,
}

fn uncertain(reason: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("Screenshot provenance is uncertain: {reason}"),
    )
}

fn physical_pieces(lines: &[String], selection: Rect) -> io::Result<Vec<Rect>> {
    let explicit = field(lines.iter().map(String::as_str), "selection_coverage");
    let pieces = if let Some(explicit) = explicit {
        explicit
            .split(';')
            .map(geometry)
            .collect::<io::Result<Vec<_>>>()?
    } else {
        let legacy = lines
            .iter()
            .filter_map(|line| line.strip_prefix("selection_piece="))
            .map(|piece| {
                let fields = piece.splitn(5, ',').collect::<Vec<_>>();
                let [_, _, _, _, physical] = fields.as_slice() else {
                    return Err(uncertain("invalid saved display piece"));
                };
                geometry(physical)
            })
            .collect::<io::Result<Vec<_>>>()?;
        if legacy.is_empty() {
            vec![selection]
        } else {
            legacy
        }
    };
    if pieces
        .iter()
        .any(|piece| selection.intersect(*piece) != Some(*piece))
    {
        return Err(uncertain("saved pieces lie outside the selection"));
    }
    Ok(pieces)
}

fn screenshot_provenance(entry: &HistoryEntry) -> io::Result<Provenance> {
    let directory = entry.directory()?;
    if entry.journal_damaged {
        return Err(uncertain("the capture journal has damaged records"));
    }
    let lines = &entry.capture.extras.used;
    let committed = |key| field(lines.iter().map(String::as_str), key);
    let selection = committed("selection")
        .ok_or_else(|| uncertain("the capture has no final selection record"))?;
    let meta = String::from_utf8(bounded_asset(directory, "meta.txt", 1024 * 1024)?)
        .map_err(|_| uncertain("invalid capture metadata"))?;
    let geometry_keys = [
        "selection",
        "picture_file",
        "picture",
        "selection_coverage",
        "selection_rounding",
    ];
    if geometry_keys
        .iter()
        .any(|key| field(meta.lines(), key) != committed(key))
        || !meta
            .lines()
            .filter(|line| line.starts_with("selection_piece="))
            .eq(lines
                .iter()
                .map(String::as_str)
                .filter(|line| line.starts_with("selection_piece=")))
    {
        return Err(uncertain(
            "the journal and metadata disagree about the confirmed pixels",
        ));
    }
    if entry.capture.used == selection.is_empty() {
        return Err(uncertain("the selection and use state disagree"));
    }
    let picture = committed("picture").unwrap_or_default();
    // The old publisher recorded this field before the HDR asset status.
    // An "exact.png failed" diagnostic names the file but commits no pixels.
    let enhancement = picture
        .rsplit_once("enhancement=exact.png")
        .filter(|(before, _)| before.is_empty() || before.ends_with(' '))
        .map(|(_, after)| after);
    let exact = match committed("picture_file") {
        Some("exact.png") => true,
        None if enhancement.is_some_and(|after| after.is_empty() || after.starts_with(" hdr=")) => {
            true
        }
        None if enhancement.is_some_and(|after| after.starts_with(" failed (")) => {
            return Err(uncertain("the enhanced screenshot could not be published"));
        }
        None | Some("original.png") => false,
        Some(_) => return Err(uncertain("the confirmed screenshot could not be published")),
    };
    let original = geometry(field(meta.lines(), "region").unwrap_or_default())?;
    if (entry.capture.width != 0 && entry.capture.width != original.w as u32)
        || (entry.capture.height != 0 && entry.capture.height != original.h as u32)
    {
        return Err(uncertain(
            "the journal and metadata disagree about the original size",
        ));
    }
    let selection = if selection.is_empty() {
        if exact {
            return Err(uncertain("no dimensions were recorded for the exact PNG"));
        }
        original
    } else {
        geometry(selection)?
    };
    if !exact && original.intersect(selection) != Some(selection) {
        return Err(uncertain("the selection lies outside the durable original"));
    }
    let coverage = if exact {
        vec![selection]
    } else {
        physical_pieces(lines, selection)?
    };
    let rounded = if !exact
        && let Some(value) = committed("selection_rounding").filter(|value| *value != "none")
    {
        let [x, y, w, h, radius] = parse_geometry(value)?;
        let frame = geometry(&format!("{x},{y},{w},{h}"))?;
        if !(0..=4096).contains(&radius) || radius > frame.w.min(frame.h) / 2 {
            return Err(uncertain("invalid saved rounding"));
        }
        Some(Rounded { frame, radius })
    } else {
        None
    };
    Ok(Provenance {
        original,
        selection,
        exact,
        coverage,
        rounded,
    })
}

/// The journal and geometry that supplied the pixels currently in the viewer.
#[derive(Clone)]
pub struct ScreenshotSource {
    entry: HistoryEntry,
    geometry: Provenance,
}

impl ScreenshotSource {
    /// Whether a refreshed entry can still describe this image.
    pub fn matches(&self, entry: &HistoryEntry) -> bool {
        self.entry.same_screenshot(entry)
    }
}

/// Rechecks a loaded screenshot immediately before Copy or Save As. This replays
/// the journal without walking the library. A changed or deleted ID must be reopened.
pub fn verify_screenshot_output(root: &Path, source: &ScreenshotSource) -> io::Result<()> {
    let loaded = &source.entry;
    let replay = read_captures(root)?;
    let capture = replay
        .get(loaded.capture.id)
        .ok_or_else(|| uncertain("the screenshot was removed"))?;
    let current = HistoryEntry {
        capture: capture.clone(),
        directory: loaded.directory.clone(),
        journal_damaged: replay.damaged != 0,
    };
    if !loaded.same_screenshot(&current) {
        return Err(uncertain(
            "the screenshot changed or the journal is damaged. Reopen it before exporting",
        ));
    }
    if !safe_capture_directory(root, loaded.directory()?)? {
        return Err(uncertain("the capture directory changed"));
    }
    let geometry = screenshot_provenance(&current)?;
    if source.geometry != geometry {
        return Err(uncertain(
            "the saved desktop geometry changed. Reopen the screenshot before exporting",
        ));
    }
    if !current.capture.used {
        return Err(uncertain("no selection was confirmed for this screenshot"));
    }
    if !geometry.exact {
        let committed = |key| field(loaded.capture.extras.used.iter().map(String::as_str), key);
        // Older writers only recorded explicit coverage for repeated regions,
        // which have no window rounding. Older ordinary crops lack that evidence.
        if committed("selection_rounding").is_none() && committed("selection_coverage").is_none() {
            return Err(uncertain(
                "the durable original lacks confirmed corner geometry",
            ));
        }
    }
    ordinary_asset(
        current.directory()?,
        if geometry.exact {
            "exact.png"
        } else {
            "original.png"
        },
    )?;
    Ok(())
}

/// Resolves the screenshot's SDR pixels from the journal commit and durable original.
pub fn screenshot_picture(entry: &HistoryEntry) -> io::Result<Image> {
    load_screenshot(entry).map(|(image, _)| image)
}

/// Loads the displayed pixels and the provenance needed to revalidate them at output time.
pub fn load_screenshot(entry: &HistoryEntry) -> io::Result<(Image, ScreenshotSource)> {
    let source = screenshot_provenance(entry)?;
    let name = if source.exact {
        "exact.png"
    } else {
        "original.png"
    };
    let mut image = decode_selection(ordinary_asset(entry.directory()?, name)?, name, &source)?;
    if let Some(rounded) = source.rounded {
        rounded.apply(source.selection, &mut image.rgba);
    }
    // Detect a metadata-first update that raced the file read.
    if source != screenshot_provenance(entry)? {
        return Err(uncertain("the screenshot changed while it was being read"));
    }
    Ok((
        image,
        ScreenshotSource {
            entry: entry.clone(),
            geometry: source,
        },
    ))
}

fn decode_selection(file: File, name: &str, source: &Provenance) -> io::Result<Image> {
    use ::png::{BitDepth, ColorType, Decoder, Transformations};
    const INPUT_PIXELS: u64 = 256 * 1024 * 1024;
    const OUTPUT_PIXELS: u64 = 64 * 1024 * 1024;
    const INPUT_BYTES: u64 = 1024 * 1024 * 1024;

    let invalid = |e: ::png::DecodingError| match e {
        ::png::DecodingError::LimitsExceeded => {
            io::Error::other(format!("{name} exceeds the PNG decoder budget"))
        }
        e => io::Error::new(io::ErrorKind::InvalidData, format!("Damaged {name}: {e}")),
    };
    let limit = |message: &str| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{name} exceeds the {message} limit"),
        )
    };
    if file.metadata()?.len() > INPUT_BYTES {
        return Err(limit("1 GiB encoded size"));
    }
    let bounds = if source.exact {
        source.selection
    } else {
        source.original
    };
    let crop = source.selection;
    let mut decoder = Decoder::new(io::BufReader::new(file.take(INPUT_BYTES + 1)));
    decoder.set_transformations(Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(invalid)?;
    let head = reader.info();
    if head.width != bounds.w as u32 || head.height != bounds.h as u32 {
        let message = if source.exact {
            "Exact PNG size differs from the selection"
        } else {
            "Original PNG size differs from the saved desktop"
        };
        return Err(uncertain(message));
    }
    if u64::from(head.width) * u64::from(head.height) > INPUT_PIXELS || head.width > 131_072 {
        return Err(limit(
            "268 million decoded input pixels or 131,072 pixels per row",
        ));
    }
    if u64::from(crop.w as u32) * u64::from(crop.h as u32) > OUTPUT_PIXELS {
        return Err(limit("67 million selection pixels"));
    }
    if head.interlaced || head.animation_control.is_some() {
        return Err(uncertain(
            "the capture PNG has an unexpected interlaced or animated layout",
        ));
    }
    let (color, depth) = reader.output_color_type();
    if depth != BitDepth::Eight || color == ColorType::Indexed {
        return Err(uncertain("the capture PNG has an unexpected pixel format"));
    }
    let channels = color.samples();
    let output_stride = crop.w as usize * 4;
    let mut rgba = vec![0; output_stride * crop.h as usize];
    for y in bounds.y..bounds.bottom() {
        let row = reader
            .next_row()
            .map_err(invalid)?
            .ok_or_else(|| uncertain("the PNG ended before the saved desktop bounds"))?;
        let bytes = row.data();
        for piece in source
            .coverage
            .iter()
            .filter(|piece| y >= piece.y && y < piece.bottom())
        {
            let start = (piece.x - bounds.x) as usize * channels;
            let span = piece.w as usize;
            let dst = (y - crop.y) as usize * output_stride + (piece.x - crop.x) as usize * 4;
            let pixels = &bytes[start..start + span * channels];
            let output = &mut rgba[dst..dst + span * 4];
            if color == ColorType::Rgba {
                output.copy_from_slice(pixels);
            } else {
                for (src, dst) in pixels
                    .chunks_exact(channels)
                    .zip(output.as_chunks_mut::<4>().0)
                {
                    let pixel = match *src {
                        [g] => [g, g, g, 255],
                        [g, a] => [g, g, g, a],
                        [r, g, b] => [r, g, b, 255],
                        _ => unreachable!("validated PNG channels"),
                    };
                    dst.copy_from_slice(&pixel);
                }
            }
        }
    }
    reader.finish().map_err(invalid)?;
    Image::new(crop.w as u32, crop.h as u32, rgba)
        .ok_or_else(|| uncertain("invalid output dimensions"))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "mdcap-history-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn journal(&self, records: &[Record]) {
            fs::write(
                self.0.join("journal.txt"),
                records.iter().map(journal::encode).collect::<String>(),
            )
            .unwrap();
        }

        fn directory(&self, id: CaptureId) -> PathBuf {
            let path = self.0.join("2026/12/11").join(format!("105000-{id}"));
            fs::create_dir_all(&path).unwrap();
            path
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn created(id: CaptureId, time_ms: u64, kind: CaptureKind) -> Record {
        Record::Created {
            id,
            time_ms,
            kind,
            width: 3,
            height: 2,
            app: String::new(),
            title: String::new(),
            taken: "test".into(),
            extra: vec![],
        }
    }

    fn write_meta(entry: &HistoryEntry, region: &str) {
        let fields = entry.capture.extras.used.join("\n");
        fs::write(
            entry.directory().unwrap().join("meta.txt"),
            format!("{region}\n{fields}\n"),
        )
        .unwrap();
    }

    fn shot(root: &Fixture, width: u32, extras: &[&str]) -> HistoryEntry {
        let id = CaptureId::new(4, 0);
        let directory = root.directory(id);
        let mut created = created(id, 20, CaptureKind::Screenshot);
        if let Record::Created {
            width: w, height, ..
        } = &mut created
        {
            *w = width;
            *height = 1;
        }
        root.journal(&[
            created,
            Record::Used {
                id,
                used: true,
                extra: extras.iter().map(ToString::to_string).collect(),
            },
        ]);
        let entry = history(&root.0).unwrap().entries.remove(0);
        write_meta(&entry, &format!("region=-1,0,{width},1"));
        let original = Image::new(width, 1, [99, 10, 20, 255].repeat(width as usize)).unwrap();
        fs::write(directory.join("original.png"), png(&original).unwrap()).unwrap();
        entry
    }

    #[test]
    fn legacy_hdr_rebuild_uses_the_exact_pixels_and_checks_dimensions() {
        let root = Fixture::new();
        let entry = shot(
            &root,
            3,
            &[
                "selection=0,0,1,1",
                "picture=rebuild enhancement=exact.png hdr=original.jxr",
            ],
        );
        let exact = entry.directory().unwrap().join("exact.png");
        let image = Image::new(1, 1, vec![1, 2, 3, 255]).unwrap();
        fs::write(&exact, png(&image).unwrap()).unwrap();
        assert_eq!(screenshot_picture(&entry).unwrap().rgba, image.rgba);
        let wrong = Image::new(2, 1, [1, 2, 3, 255].repeat(2)).unwrap();
        fs::write(exact, png(&wrong).unwrap()).unwrap();
        assert!(
            screenshot_picture(&entry)
                .unwrap_err()
                .to_string()
                .contains("size differs")
        );
    }

    #[test]
    fn legacy_last_region_pieces_leave_opaque_desktop_gaps_transparent() {
        let root = Fixture::new();
        let entry = shot(
            &root,
            3,
            &[
                "selection=-1,0,3,1",
                "selection_piece=0000000000000001,96,-100,0,-1,0,1,1",
                "selection_piece=0000000000000001,96,-100,0,1,0,1,1",
            ],
        );
        let (image, source) = load_screenshot(&entry).unwrap();
        assert_eq!(image.rgba, [99, 10, 20, 255, 0, 0, 0, 0, 99, 10, 20, 255]);
        assert!(
            verify_screenshot_output(&root.0, &source)
                .unwrap_err()
                .to_string()
                .contains("confirmed corner geometry")
        );

        let confirmed = shot(
            &root,
            3,
            &[
                "selection=-1,0,3,1",
                "selection_piece=0000000000000001,96,-100,0,-1,0,1,1",
                "selection_piece=0000000000000001,96,-100,0,1,0,1,1",
                "selection_rounding=none",
            ],
        );
        let (image, source) = load_screenshot(&confirmed).unwrap();
        assert_eq!(image.rgba, [99, 10, 20, 255, 0, 0, 0, 0, 99, 10, 20, 255]);
        assert!(verify_screenshot_output(&root.0, &source).is_ok());
    }

    #[test]
    fn output_rechecks_metadata_and_journal_liveness_even_when_the_id_is_unchanged() {
        let root = Fixture::new();
        let entry = shot(
            &root,
            4,
            &["selection=-1,0,3,1", "selection_coverage=-1,0,3,1"],
        );
        let (_, source) = load_screenshot(&entry).unwrap();
        assert!(verify_screenshot_output(&root.0, &source).is_ok());
        let mut newer = entry.clone();
        newer.capture.extras.used[1] = "selection_coverage=-1,0,1,1;1,0,1,1".into();
        write_meta(&newer, "region=-1,0,4,1");
        assert!(
            verify_screenshot_output(&root.0, &source)
                .unwrap_err()
                .to_string()
                .contains("disagree")
        );
        let append = |record| {
            let path = root.0.join("journal.txt");
            let mut journal = OpenOptions::new().append(true).open(path).unwrap();
            write!(journal, "{}", journal::encode(&record)).unwrap();
        };
        append(Record::Used {
            id: entry.capture.id,
            used: true,
            extra: newer.capture.extras.used.clone(),
        });
        assert!(verify_screenshot_output(&root.0, &source).is_err());
        let (_, newer_source) = load_screenshot(&newer).unwrap();
        assert!(verify_screenshot_output(&root.0, &newer_source).is_ok());
        write_meta(&newer, "region=-2,0,4,1");
        assert!(
            verify_screenshot_output(&root.0, &newer_source)
                .unwrap_err()
                .to_string()
                .contains("geometry changed")
        );
        append(Record::Deleted {
            id: entry.capture.id,
            extra: vec![],
        });
        assert!(
            verify_screenshot_output(&root.0, &newer_source)
                .unwrap_err()
                .to_string()
                .contains("removed")
        );
    }

    #[test]
    fn created_only_and_damaged_selection_records_cannot_yield_desktop_pixels() {
        let root = Fixture::new();
        let entry = shot(&root, 3, &["selection=0,0,1,1"]);
        let id = entry.capture.id;
        root.journal(&[created(id, 20, CaptureKind::Screenshot)]);
        let uncommitted = history(&root.0).unwrap();
        assert_eq!(uncommitted.damaged, 0);
        assert!(
            screenshot_picture(&uncommitted.entries[0])
                .unwrap_err()
                .to_string()
                .contains("no final selection")
        );
        let path = root.0.join("journal.txt");
        let mut file = OpenOptions::new().append(true).open(path).unwrap();
        writeln!(file, "used\t{id}\tinvalid").unwrap();
        let damaged = history(&root.0).unwrap();
        assert_eq!(damaged.damaged, 1);
        assert!(
            screenshot_picture(&damaged.entries[0])
                .unwrap_err()
                .to_string()
                .contains("damaged records")
        );
    }

    #[test]
    fn crop_decoding_streams_a_wide_desktop_and_reports_budget_limits_separately() {
        let root = Fixture::new();
        let wide = shot(&root, 16_385, &["selection=16382,0,1,1"]);
        assert_eq!(screenshot_picture(&wide).unwrap().rgba, [99, 10, 20, 255]);
        let beyond = shot(&root, 131_073, &["selection=0,0,1,1"]);
        let error = screenshot_picture(&beyond).unwrap_err().to_string();
        assert!(
            error.contains("exceeds") && !error.contains("Damaged"),
            "{error}"
        );
    }

    #[test]
    fn bounds_thumbnail_before_decoding() {
        let root = Fixture::new();
        let entry = shot(&root, 3, &["selection=0,0,1,1"]);
        let thumbnail = entry.directory().unwrap().join(THUMBNAIL);
        File::create(&thumbnail)
            .unwrap()
            .set_len(4 * 1024 * 1024 + 1)
            .unwrap();
        assert!(
            thumbnail_picture(&entry)
                .unwrap_err()
                .to_string()
                .contains("byte limit")
        );
        let valid = Image::new(1, 1, vec![30, 20, 10, 255]).unwrap();
        fs::write(thumbnail, png(&valid).unwrap()).unwrap();
        assert_eq!(thumbnail_picture(&entry).unwrap().rgba, valid.rgba);
    }

    #[test]
    fn empty_library_and_newest_first_mixed_history_with_missing_assets() {
        let root = Fixture::new();
        assert!(history(&root.0).unwrap().entries.is_empty());
        let shot = CaptureId::new(2, 0);
        let recording = CaptureId::new(1, 0);
        let deleted = CaptureId::new(3, 0);
        let recording_folder = root.directory(recording);
        root.journal(&[
            created(recording, 20, CaptureKind::Recording),
            created(shot, 10, CaptureKind::Screenshot),
            Record::Used {
                id: shot,
                used: false,
                extra: vec![],
            },
            Record::Finished {
                id: recording,
                duration_ms: 8000,
                bytes: 27,
                extra: vec![],
            },
            created(deleted, 30, CaptureKind::Screenshot),
            Record::Deleted {
                id: deleted,
                extra: vec![],
            },
        ]);
        let list = history(&root.0).unwrap().entries;
        assert_eq!(
            list.iter()
                .map(|entry| entry.capture.id)
                .collect::<Vec<_>>(),
            [shot, recording]
        );
        assert_eq!(list[1].directory.as_ref(), Some(&recording_folder));
        assert_eq!(list[1].capture.finished.as_ref().unwrap().duration_ms, 8000);
        assert!(list[0].directory.is_none());
        assert!(!list[0].capture.used);
        assert_eq!(
            screenshot_picture(&list[0]).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn screenshot_provenance_uses_only_committed_exact_and_restores_a_negative_origin_crop() {
        let root = Fixture::new();
        let id = CaptureId::new(1, 0);
        let directory = root.directory(id);
        let mut entry = HistoryEntry {
            capture: journal::Capture::new(id, 10, CaptureKind::Screenshot),
            directory: Some(directory.clone()),
            journal_damaged: false,
        };
        let base = Image::new(
            3,
            2,
            [
                [3, 3, 3, 255],
                [8, 8, 8, 255],
                [0, 0, 0, 0],
                [4, 4, 4, 255],
                [9, 9, 9, 255],
                [5, 5, 5, 255],
            ]
            .concat(),
        )
        .unwrap();
        let exact = Image::new(2, 2, [51, 0, 0, 255].repeat(4)).unwrap();
        let original_png = png(&base).unwrap();
        fs::write(directory.join("original.png"), &original_png).unwrap();
        fs::write(directory.join("exact.png"), png(&exact).unwrap()).unwrap();
        fs::write(
            directory.join("meta.txt"),
            "region=-3,-4,3,2\npicture_file=exact.png\n",
        )
        .unwrap();
        assert!(screenshot_picture(&entry).is_err());
        entry.capture.extras.used = vec![
            "selection=-2,-4,2,2".into(),
            "selection_coverage=-2,-4,1,2;-1,-4,1,1".into(),
            "selection_rounding=-3,-4,3,2,1".into(),
        ];
        write_meta(&entry, "region=-3,-4,3,2");
        let mut expected = [[8, 8, 8, 255], [0, 0, 0, 0], [9, 9, 9, 255], [0, 0, 0, 0]].concat();
        Rounded {
            frame: Rect::new(-3, -4, 3, 2),
            radius: 1,
        }
        .apply(Rect::new(-2, -4, 2, 2), &mut expected);
        assert_eq!(screenshot_picture(&entry).unwrap().rgba, expected);
        entry
            .capture
            .extras
            .used
            .push("picture_file=exact.png".into());
        write_meta(&entry, "region=-3,-4,3,2");
        assert_eq!(screenshot_picture(&entry).unwrap().rgba, exact.rgba);
        fs::write(directory.join("exact.png"), b"damaged").unwrap();
        assert!(
            screenshot_picture(&entry)
                .unwrap_err()
                .to_string()
                .contains("Damaged exact.png")
        );
        fs::remove_file(directory.join("exact.png")).unwrap();
        assert_eq!(
            screenshot_picture(&entry).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(
            fs::read(directory.join("original.png")).unwrap(),
            original_png
        );
    }
}
