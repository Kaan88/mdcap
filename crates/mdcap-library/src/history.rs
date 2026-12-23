use super::*;
use mdcap_model::{outline::Outline, overlay::Rounded};

/// One live capture and its durable directory, if available.
///
/// Two equal entries describe the same journal state of the same capture, so equality is the
/// revision check a viewer uses to tell whether what it loaded is still current.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryEntry {
    pub capture: journal::Capture,
    pub directory: Option<PathBuf>,
    /// A damaged journal line may have changed this capture: see
    /// [`journal::Replayed::uncertain`]. Damage elsewhere in the journal does not set it.
    pub journal_uncertain: bool,
    pub annotation_uncertain: bool,
    /// The journal holds a damaged line that may have been an annotation record of any
    /// capture: see [`journal::Replayed::stray_damage`]. It makes a capture view-only only
    /// when an annotation file in its folder is explained by no intact record.
    pub stray_damage: bool,
}

/// A partial replay can still list captures. Screenshot output requires intact provenance.
pub struct History {
    pub entries: Vec<HistoryEntry>,
    /// Damaged lines in the whole journal, for the partial-history warning.
    pub damaged: usize,
    /// The journal's stamp taken before it was read. A journal that still has this stamp is
    /// the one this snapshot describes.
    pub stamp: Option<JournalStamp>,
}

/// Lists captures in journal order, including unused screenshots and missing assets.
pub fn history(root: &Path) -> io::Result<History> {
    let stamp = journal_stamp(root)?;
    let replay = read_captures(root)?;
    let damaged = replay.damaged;
    let uncertain = replay.uncertain;
    let annotation_uncertain = replay.annotation_uncertain;
    let stray_damage = replay.stray_damage != 0;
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
            stamp,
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
            journal_uncertain: uncertain.contains(&capture.id),
            annotation_uncertain: annotation_uncertain.contains(&capture.id),
            stray_damage,
            capture,
        })
        .collect();
    Ok(History {
        entries,
        damaged,
        stamp,
    })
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
        journal_uncertain: replay.uncertain.contains(&capture.id),
        annotation_uncertain: replay.annotation_uncertain.contains(&capture.id),
        stray_damage: replay.stray_damage != 0,
        capture,
        directory,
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
        // On Windows it comes with the listing and follows no link: nothing is opened for it,
        // which counts in a library of thousands.
        let metadata = match entry.metadata() {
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

pub(super) fn field<'a>(lines: impl Iterator<Item = &'a str>, key: &str) -> Option<&'a str> {
    lines
        .filter_map(|line| line.split_once('='))
        .filter_map(|(name, value)| (name == key).then_some(value))
        .last()
}

pub(super) fn ordinary_asset(directory: &Path, name: &str) -> io::Result<File> {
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

pub(super) fn bounded_asset(directory: &Path, name: &str, limit: u64) -> io::Result<Vec<u8>> {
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
    pub(super) fn directory(&self) -> io::Result<&Path> {
        self.directory.as_deref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "Capture directory is missing or ambiguous",
            )
        })
    }

    /// Whether two snapshots describe the same screenshot pixels and the same right to output
    /// them. Marks that do not touch the pixels (a star, a folder copy) are not compared.
    fn same_screenshot(&self, other: &Self) -> bool {
        self.capture.kind == CaptureKind::Screenshot
            && other.capture.kind == CaptureKind::Screenshot
            && self.journal_uncertain == other.journal_uncertain
            && self.annotation_uncertain == other.annotation_uncertain
            && self.stray_damage == other.stray_damage
            && self.capture.id == other.capture.id
            && self.capture.used == other.capture.used
            && self.capture.extras.used == other.capture.extras.used
            && self.capture.extras.created == other.capture.extras.created
            && self.capture.width == other.capture.width
            && self.capture.height == other.capture.height
            && self.directory == other.directory
    }

    /// Whether two snapshots of a capture give the same thumbnail and hold the same files. A star
    /// and a folder copy change neither.
    pub fn same_picture(&self, other: &Self) -> bool {
        let (a, b) = (&self.capture, &other.capture);
        if a.kind == CaptureKind::Screenshot {
            self.same_screenshot(other) && a.annotation_state() == b.annotation_state()
        } else {
            a.id == b.id
                && a.kind == b.kind
                && a.finished == b.finished
                && self.directory == other.directory
        }
    }
}

/// Whether a loaded screenshot may leave the viewer through Copy or Save As.
///
/// The viewer shows this state: with [`Output::ViewOnly`] both actions are disabled and the
/// reason is on screen, so an output is never attempted and then refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    /// The pixels are exactly the confirmed capture's, proved by the checksummed journal.
    Allowed,
    /// The picture can be looked at, but nothing proves it is what the user confirmed.
    ViewOnly(ViewOnly),
}

/// Why a screenshot is view-only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewOnly {
    /// The overlay was closed without confirming a selection: this is the whole desktop.
    Unused,
    /// A damaged journal line was a selection or delete record of this very capture.
    JournalDamaged,
    /// The current object revision cannot be established.
    AnnotationDamaged,
    /// An older mdcap took it and did not commit the desktop's origin to the journal, so the
    /// place of the crop inside the original rests on a file without a checksum.
    UnverifiedOrigin,
    /// An older mdcap took it and did not commit the selection's corner geometry.
    UnverifiedCorners,
    /// The outline of a freeform selection is missing or cannot be read, so nothing says which
    /// pixels round it the user left out.
    OutlineDamaged,
}

impl std::fmt::Display for ViewOnly {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ViewOnly::Unused => "no selection was confirmed for this screenshot",
            ViewOnly::JournalDamaged => {
                "a damaged journal record may have changed this screenshot's selection"
            }
            ViewOnly::AnnotationDamaged => {
                "a damaged journal record may have changed the screenshot annotations"
            }
            ViewOnly::UnverifiedOrigin => {
                "taken by an earlier mdcap version; its position can't be verified"
            }
            ViewOnly::UnverifiedCorners => {
                "taken by an earlier mdcap version; its corner shape can't be verified"
            }
            ViewOnly::OutlineDamaged => {
                "its freeform outline can't be read, so the whole rectangle round it is shown"
            }
        })
    }
}

/// Everything that decides which pixels of which file a screenshot is, and whether they may
/// be output.
///
/// `original` is the rectangle of `original.png` in desktop pixels. For a capture of this
/// version it comes from the `region=` field of the journal's checksummed `created` record
/// and must agree with `meta.txt`; an older capture has it only in `meta.txt`, and then a
/// crop of the original is view-only unless the selection is the whole original (which fixes
/// the origin without trusting the file).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Provenance {
    original: Rect,
    selection: Rect,
    exact: bool,
    coverage: Vec<Rect>,
    rounded: Option<Rounded>,
    outline: Option<Outline>,
    output: Output,
}

impl Provenance {
    /// Makes what the confirmed selection left out transparent in its rectangular crop.
    fn cut(&self, rgba: &mut [u8]) {
        if let Some(rounded) = self.rounded {
            rounded.apply(self.selection, rgba);
        }
        if let Some(outline) = &self.outline {
            outline.apply(self.selection, rgba);
        }
    }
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

/// The original's rectangle as the `created` record committed it, if this version wrote it.
fn committed_region(capture: &journal::Capture) -> io::Result<Option<Rect>> {
    field(capture.extras.created.iter().map(String::as_str), "region")
        .map(geometry)
        .transpose()
}

/// The size of a capture's picture for its shape in a list: the confirmed selection's, or the
/// whole capture's. Nothing is verified by it, unlike [`screenshot_provenance`].
pub(super) fn confirmed_size(capture: &journal::Capture) -> (u32, u32) {
    field(capture.extras.used.iter().map(String::as_str), "selection")
        .and_then(|selection| geometry(selection).ok())
        .map_or((capture.width, capture.height), |selection| {
            (selection.w as u32, selection.h as u32)
        })
}

fn screenshot_provenance(entry: &HistoryEntry) -> io::Result<Provenance> {
    let directory = entry.directory()?;
    let lines = &entry.capture.extras.used;
    let committed = |key| field(lines.iter().map(String::as_str), key);
    let selection = committed("selection").unwrap_or_default();
    let meta = String::from_utf8(bounded_asset(directory, "meta.txt", 1024 * 1024)?)
        .map_err(|_| uncertain("invalid capture metadata"))?;
    let geometry_keys = [
        "selection",
        "picture_file",
        "picture",
        "selection_coverage",
        "selection_rounding",
        "selection_outline",
        "initial_objects",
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
        // A `created` record alone reads as used: the capture is still being aimed, or its
        // final record was lost.
        return Err(uncertain(if selection.is_empty() {
            "the capture has no final selection record"
        } else {
            "the selection and use state disagree"
        }));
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
    let saved = geometry(field(meta.lines(), "region").unwrap_or_default())?;
    let journaled = committed_region(&entry.capture)?;
    if journaled.is_some_and(|region| region != saved) {
        return Err(uncertain(
            "the journal and metadata disagree about the original rectangle",
        ));
    }
    let original = journaled.unwrap_or(saved);
    if (entry.capture.width != 0 && entry.capture.width != original.w as u32)
        || (entry.capture.height != 0 && entry.capture.height != original.h as u32)
        || (journaled.is_some() && (entry.capture.width == 0 || entry.capture.height == 0))
    {
        return Err(uncertain(
            "the journal and metadata disagree about the original size",
        ));
    }
    let doubt = if entry.journal_uncertain {
        Some(Output::ViewOnly(ViewOnly::JournalDamaged))
    } else if entry.annotation_uncertain {
        Some(Output::ViewOnly(ViewOnly::AnnotationDamaged))
    } else {
        None
    };
    if selection.is_empty() {
        if exact {
            return Err(uncertain("no dimensions were recorded for the exact PNG"));
        }
        // Not used: the whole original, to look at only. Its gaps between displays are
        // already transparent in the file.
        return Ok(Provenance {
            original,
            selection: original,
            exact: false,
            coverage: vec![original],
            rounded: None,
            outline: None,
            output: doubt.unwrap_or(Output::ViewOnly(ViewOnly::Unused)),
        });
    }
    let selection = geometry(selection)?;
    if !exact && original.intersect(selection) != Some(selection) {
        return Err(uncertain("the selection lies outside the durable original"));
    }
    let coverage = if exact {
        vec![selection]
    } else {
        physical_pieces(lines, selection)?
    };
    let rounding = committed("selection_rounding");
    let outline = Outline::from_record(rounding, committed("selection_outline"), selection);
    let rounded = if !exact
        && let Some(value) =
            rounding.filter(|value| !["none", mdcap_model::outline::ROUNDING].contains(value))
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
    // The exact PNG is the confirmed picture itself: its size is checked against the
    // journal's selection when it is decoded, and its place on the desktop does not matter.
    let output = if outline.is_err() {
        Output::ViewOnly(ViewOnly::OutlineDamaged)
    } else if exact {
        Output::Allowed
    } else if journaled.is_none()
        && (selection.w as u32, selection.h as u32) != (entry.capture.width, entry.capture.height)
    {
        // Only a selection as large as the journal's original size has its origin fixed by
        // containment alone.
        Output::ViewOnly(ViewOnly::UnverifiedOrigin)
    } else if rounding.is_none() && committed("selection_coverage").is_none() {
        // Older writers only recorded explicit coverage for repeated regions, which have no
        // window rounding. Older ordinary crops lack that evidence.
        Output::ViewOnly(ViewOnly::UnverifiedCorners)
    } else {
        Output::Allowed
    };
    Ok(Provenance {
        original,
        selection,
        exact,
        coverage,
        rounded,
        // The exact PNG was written with everything outside already cut away.
        outline: outline.ok().flatten().filter(|_| !exact),
        output: doubt.unwrap_or(output),
    })
}

/// The journal and geometry that supplied the pixels currently in the viewer.
#[derive(Clone, Debug)]
pub struct ScreenshotSource {
    entry: HistoryEntry,
    geometry: Provenance,
    /// The flat copy the journal records for this capture, when that file exists.
    flat_copy: Option<PathBuf>,
}

impl ScreenshotSource {
    pub(super) fn confirmed_size(&self) -> (u32, u32) {
        (
            self.geometry.selection.w as u32,
            self.geometry.selection.h as u32,
        )
    }

    /// The place of these pixels on the desktop when they were captured.
    pub(crate) fn selection(&self) -> Rect {
        self.geometry.selection
    }

    /// Whether a refreshed entry can still describe this image.
    pub fn matches(&self, entry: &HistoryEntry) -> bool {
        self.entry.same_screenshot(entry)
    }

    /// The entry the pixels were loaded from.
    pub fn entry(&self) -> &HistoryEntry {
        &self.entry
    }

    /// Whether Copy and Save As are offered for these pixels.
    pub fn output(&self) -> Output {
        self.geometry.output
    }

    /// Why the picture is view-only, in words for the status line; `None` when it is not.
    ///
    /// A capture from an earlier mdcap version stays view-only because the place of its crop
    /// cannot be verified. Its flat copy was written from the confirmed pixels at the time,
    /// so when the journal records one and the file is still there, the reason says so and
    /// names its folder.
    pub fn view_only_reason(&self) -> Option<String> {
        let Output::ViewOnly(reason) = self.geometry.output else {
            return None;
        };
        let legacy = matches!(
            reason,
            ViewOnly::UnverifiedOrigin | ViewOnly::UnverifiedCorners
        );
        Some(match self.flat_copy.as_deref().filter(|_| legacy) {
            Some(copy) => format!(
                "{reason} \u{2014} the copy in {} is unaffected",
                copy.parent().map_or_else(
                    || copy.display().to_string(),
                    |folder| folder.display().to_string()
                )
            ),
            None => reason.to_string(),
        })
    }
}

/// Rechecks a loaded screenshot immediately before Copy or Save As. This replays
/// the journal without walking the library. A changed or deleted ID must be reopened.
///
/// It succeeds only when the journal still commits the same selection and original
/// rectangle the pixels were loaded with, the metadata still agrees, and the capture is
/// [`Output::Allowed`]. A view-only capture is refused here too, whatever the caller showed.
pub fn verify_screenshot_output(root: &Path, source: &ScreenshotSource) -> io::Result<()> {
    verified_entry(root, source).map(|_| ())
}

pub(super) fn verified_entry(root: &Path, source: &ScreenshotSource) -> io::Result<HistoryEntry> {
    verified_entry_in(root, &read_captures(root)?, source)
}

/// [`verified_entry`] against a journal the caller has already replayed.
pub(super) fn verified_entry_in(
    root: &Path,
    replay: &journal::Replayed,
    source: &ScreenshotSource,
) -> io::Result<HistoryEntry> {
    let loaded = &source.entry;
    let capture = replay
        .get(loaded.capture.id)
        .ok_or_else(|| uncertain("the screenshot was removed"))?;
    let current = HistoryEntry {
        capture: capture.clone(),
        directory: loaded.directory.clone(),
        journal_uncertain: replay.uncertain.contains(&loaded.capture.id),
        annotation_uncertain: replay.annotation_uncertain.contains(&loaded.capture.id),
        stray_damage: replay.stray_damage != 0,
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
    if let Output::ViewOnly(reason) = geometry.output {
        return Err(uncertain(&reason.to_string()));
    }
    ordinary_asset(
        current.directory()?,
        if geometry.exact {
            "exact.png"
        } else {
            "original.png"
        },
    )?;
    Ok(current)
}

/// Loads a just-committed capture without walking the rest of the library.
pub fn load_stored_screenshot(
    root: &Path,
    stored: &crate::Stored,
) -> io::Result<(Image, ScreenshotSource)> {
    load_screenshot(&stored_screenshot_entry(root, stored)?, &|| Ok(()))
}

/// Reads committed provenance for a capture whose directory is already known.
pub fn stored_screenshot_source(
    root: &Path,
    stored: &crate::Stored,
) -> io::Result<ScreenshotSource> {
    screenshot_source(&stored_screenshot_entry(root, stored)?)
}

fn stored_screenshot_entry(root: &Path, stored: &crate::Stored) -> io::Result<HistoryEntry> {
    let replay = read_captures(root)?;
    let capture = replay
        .get(stored.id)
        .ok_or_else(|| uncertain("the screenshot was removed"))?;
    Ok(HistoryEntry {
        capture: capture.clone(),
        directory: Some(stored.directory.clone()),
        journal_uncertain: replay.uncertain.contains(&stored.id),
        annotation_uncertain: replay.annotation_uncertain.contains(&stored.id),
        stray_damage: replay.stray_damage != 0,
    })
}

/// Reads the provenance of a screenshot without decoding its image.
pub fn screenshot_source(entry: &HistoryEntry) -> io::Result<ScreenshotSource> {
    Ok(ScreenshotSource {
        entry: entry.clone(),
        geometry: screenshot_provenance(entry)?,
        flat_copy: entry
            .capture
            .copied_to
            .as_deref()
            .map(PathBuf::from)
            .filter(|copy| copy.is_absolute() && copy.is_file()),
    })
}

/// Resolves the screenshot's SDR pixels from the journal commit and durable original.
///
/// `check` is called between rows of the decode, so an abandoned load stops early.
pub fn screenshot_picture(
    entry: &HistoryEntry,
    check: &dyn Fn() -> io::Result<()>,
) -> io::Result<Image> {
    load_screenshot(entry, check).map(|(image, _)| image)
}

/// The base image of a verified screenshot, decoded through one handle that stays open.
///
/// While the handle is open nobody can write the file it names, so the pixels are those of
/// that file for as long as this value lives. The file may still be replaced by a rename
/// (the compressed original replaces the fast one that way); [`PinnedBase::still_named`]
/// tells whether the name still leads to the file that was decoded.
pub(super) struct PinnedBase {
    pub image: Image,
    path: PathBuf,
    file: File,
}

impl PinnedBase {
    pub(super) fn decode(entry: &HistoryEntry, source: &ScreenshotSource) -> io::Result<Self> {
        let geometry = &source.geometry;
        let name = if geometry.exact {
            "exact.png"
        } else {
            "original.png"
        };
        let path = entry.directory()?.join(name);
        let metadata = fs::symlink_metadata(&path)
            .map_err(|e| io::Error::new(e.kind(), format!("{name}: {e}")))?;
        if !metadata.is_file() || is_reparse_point(&metadata) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Invalid {name}"),
            ));
        }
        let file = disk::open_pinned(&path)?;
        let mut image = decode_selection(file.try_clone()?, name, geometry, &|| Ok(()))?;
        geometry.cut(&mut image.rgba);
        Ok(Self { image, path, file })
    }

    /// Whether the file's name still leads to the file whose pixels were decoded.
    pub(super) fn still_named(&self) -> io::Result<bool> {
        let now = match File::open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        Ok(disk::named_identity(&now)? == disk::named_identity(&self.file)?)
    }
}

/// Loads the displayed pixels and the provenance needed to revalidate them at output time.
///
/// `check` is called before the file is opened and between rows of the decode; an error from
/// it ends the load with that error.
pub fn load_screenshot(
    entry: &HistoryEntry,
    check: &dyn Fn() -> io::Result<()>,
) -> io::Result<(Image, ScreenshotSource)> {
    check()?;
    let source = screenshot_source(entry)?;
    let geometry = &source.geometry;
    let name = if geometry.exact {
        "exact.png"
    } else {
        "original.png"
    };
    let file = ordinary_asset(entry.directory()?, name)?;
    let mut image = decode_selection(file, name, geometry, check)?;
    geometry.cut(&mut image.rgba);
    // Detect a metadata-first update that raced the file read.
    if *geometry != screenshot_provenance(entry)? {
        return Err(uncertain("the screenshot changed while it was being read"));
    }
    Ok((image, source))
}

fn decode_selection(
    file: File,
    name: &str,
    source: &Provenance,
    check: &dyn Fn() -> io::Result<()>,
) -> io::Result<Image> {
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
        check()?;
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
            entry.directory().unwrap().join(crate::owned::META),
            format!("{region}\n{fields}\n"),
        )
        .unwrap();
    }

    fn picture_of(entry: &HistoryEntry) -> io::Result<Image> {
        screenshot_picture(entry, &|| Ok(()))
    }

    /// A one-row capture at desktop x = -1 whose pixel at column `c` is `[c, 10, 20, 255]`,
    /// so a crop taken from the wrong column is told apart. `journaled` says whether the
    /// `created` record commits the original rectangle, as this version does.
    fn shot_records(id: CaptureId, width: u32, journaled: bool, extras: &[&str]) -> [Record; 2] {
        let mut created = created(id, 20, CaptureKind::Screenshot);
        if let Record::Created {
            width: w,
            height,
            extra,
            ..
        } = &mut created
        {
            *w = width;
            *height = 1;
            if journaled {
                extra.push(format!("region=-1,0,{width},1"));
            }
        }
        [
            created,
            Record::Used {
                id,
                used: !extras.is_empty(),
                extra: extras.iter().map(ToString::to_string).collect(),
            },
        ]
    }

    fn shot_files(root: &Fixture, entry: &HistoryEntry, width: u32) {
        let directory = root.directory(entry.capture.id);
        write_meta(entry, &format!("region=-1,0,{width},1"));
        let pixels = (0..width).flat_map(|c| [c as u8, 10, 20, 255]).collect();
        let original = Image::new(width, 1, pixels).unwrap();
        fs::write(
            directory.join(crate::owned::ORIGINAL),
            png(&original).unwrap(),
        )
        .unwrap();
    }

    fn shot_with(root: &Fixture, width: u32, journaled: bool, extras: &[&str]) -> HistoryEntry {
        let id = CaptureId::new(4, 0);
        root.directory(id);
        root.journal(&shot_records(id, width, journaled, extras));
        let entry = history(&root.0).unwrap().entries.remove(0);
        shot_files(root, &entry, width);
        entry
    }

    fn shot(root: &Fixture, width: u32, extras: &[&str]) -> HistoryEntry {
        shot_with(root, width, true, extras)
    }

    fn legacy_shot(root: &Fixture, width: u32, extras: &[&str]) -> HistoryEntry {
        shot_with(root, width, false, extras)
    }

    fn refusal(root: &Fixture, source: &ScreenshotSource) -> String {
        verify_screenshot_output(&root.0, source)
            .unwrap_err()
            .to_string()
    }

    #[test]
    fn a_changed_desktop_origin_in_the_metadata_cannot_shift_the_crop() {
        let root = Fixture::new();
        // The confirmed pixel is desktop x = 10, column 11 of an original that starts at -1.
        let extras = ["selection=10,0,1,1", "selection_rounding=none"];
        let entry = shot(&root, 100, &extras);
        let (image, source) = load_screenshot(&entry, &|| Ok(())).unwrap();
        assert_eq!(image.rgba, [11, 10, 20, 255]);
        assert_eq!(source.output(), Output::Allowed);
        assert!(verify_screenshot_output(&root.0, &source).is_ok());
        // The metadata's origin moves by one. Size and containment still hold, so only the
        // journal's own rectangle can notice.
        write_meta(&entry, "region=0,0,100,1");
        assert!(refusal(&root, &source).contains("original rectangle"));
        let error = load_screenshot(&entry, &|| Ok(())).unwrap_err().to_string();
        assert!(error.contains("original rectangle"), "{error}");
    }

    #[test]
    fn a_legacy_crop_without_a_journaled_origin_is_view_only() {
        let root = Fixture::new();
        let extras = ["selection=10,0,1,1", "selection_rounding=none"];
        let entry = legacy_shot(&root, 100, &extras);
        let (image, source) = load_screenshot(&entry, &|| Ok(())).unwrap();
        assert_eq!(image.rgba, [11, 10, 20, 255]);
        assert_eq!(
            source.output(),
            Output::ViewOnly(ViewOnly::UnverifiedOrigin)
        );
        assert!(refusal(&root, &source).contains("position can't be verified"));
        // The reason names the flat copy only when the journal records one that exists.
        let plain = "taken by an earlier mdcap version; its position can't be verified";
        assert_eq!(source.view_only_reason().as_deref(), Some(plain));
        let copy = root.0.join("Screenshots").join("shot.png");
        let mut exported = entry.clone();
        exported.capture.copied_to = Some(copy.to_string_lossy().into_owned());
        let (_, source) = load_screenshot(&exported, &|| Ok(())).unwrap();
        assert_eq!(source.view_only_reason().as_deref(), Some(plain));
        fs::create_dir_all(copy.parent().unwrap()).unwrap();
        fs::write(&copy, b"png").unwrap();
        let (_, source) = load_screenshot(&exported, &|| Ok(())).unwrap();
        assert_eq!(
            source.view_only_reason().unwrap(),
            format!(
                "{plain} \u{2014} the copy in {} is unaffected",
                copy.parent().unwrap().display()
            )
        );
        // A legacy selection of the whole original fixes the origin by containment: a moved
        // metadata origin no longer contains it.
        let whole = ["selection=-1,0,100,1", "selection_rounding=none"];
        let entry = legacy_shot(&root, 100, &whole);
        let (_, source) = load_screenshot(&entry, &|| Ok(())).unwrap();
        assert_eq!(source.output(), Output::Allowed);
        assert!(verify_screenshot_output(&root.0, &source).is_ok());
        write_meta(&entry, "region=0,0,100,1");
        assert!(verify_screenshot_output(&root.0, &source).is_err());
        assert!(load_screenshot(&entry, &|| Ok(())).is_err());
    }

    #[test]
    fn an_unused_original_is_shown_whole_and_cannot_be_output() {
        let root = Fixture::new();
        // What recovery publishes for a crash before the selection: created, then not used.
        let entry = shot(&root, 3, &[]);
        assert!(!entry.capture.used);
        let (image, source) = load_screenshot(&entry, &|| Ok(())).unwrap();
        assert_eq!((image.width, image.height), (3, 1));
        assert_eq!(source.output(), Output::ViewOnly(ViewOnly::Unused));
        assert!(refusal(&root, &source).contains("no selection was confirmed"));
        // The same without a journaled rectangle, as an older recovery wrote it.
        let entry = legacy_shot(&root, 3, &[]);
        let (_, source) = load_screenshot(&entry, &|| Ok(())).unwrap();
        assert_eq!(source.output(), Output::ViewOnly(ViewOnly::Unused));
        // Metadata that records a selection the journal does not know is not shown at all.
        let mut confirmed = entry.clone();
        confirmed.capture.extras.used = vec!["selection=0,0,1,1".into()];
        write_meta(&confirmed, "region=-1,0,3,1");
        assert!(load_screenshot(&entry, &|| Ok(())).is_err());
    }

    #[test]
    fn one_damaged_journal_line_leaves_a_later_capture_fully_usable() {
        let root = Fixture::new();
        let old = CaptureId::new(4, 0);
        let new = CaptureId::new(5, 0);
        let extras = ["selection=1,0,1,1", "selection_rounding=none"];
        let text = |records: &[Record]| records.iter().map(journal::encode).collect::<String>();
        fs::write(
            root.0.join("journal.txt"),
            format!(
                "{}used\t{old}\ttorn\n{}",
                text(&shot_records(old, 4, true, &extras)),
                text(&shot_records(new, 4, true, &extras)),
            ),
        )
        .unwrap();
        root.directory(old);
        root.directory(new);
        let history = history(&root.0).unwrap();
        assert_eq!(history.damaged, 1);
        let [newer, older] = history.entries.as_slice() else {
            panic!("two captures");
        };
        shot_files(&root, newer, 4);
        shot_files(&root, older, 4);
        assert!(!newer.journal_uncertain);
        let (image, source) = load_screenshot(newer, &|| Ok(())).unwrap();
        assert_eq!(image.rgba, [2, 10, 20, 255]);
        assert_eq!(source.output(), Output::Allowed);
        assert!(verify_screenshot_output(&root.0, &source).is_ok());
        // The capture the damaged line may have changed can be looked at, not output.
        assert!(older.journal_uncertain);
        let (image, source) = load_screenshot(older, &|| Ok(())).unwrap();
        assert_eq!(image.rgba, [2, 10, 20, 255]);
        assert_eq!(source.output(), Output::ViewOnly(ViewOnly::JournalDamaged));
        assert!(refusal(&root, &source).contains("damaged journal record"));
        // Damage that arrives after a load is noticed at output time.
        let (_, source) = load_screenshot(newer, &|| Ok(())).unwrap();
        let mut file = OpenOptions::new()
            .append(true)
            .open(root.0.join("journal.txt"))
            .unwrap();
        writeln!(file, "another torn line").unwrap();
        // A line that names no capture locks none.
        assert!(verify_screenshot_output(&root.0, &source).is_ok());
        writeln!(file, "starred\t{new}\ttorn").unwrap();
        assert!(verify_screenshot_output(&root.0, &source).is_ok());
        // A torn selection record of this very capture does.
        writeln!(file, "used\t{new}\ttorn").unwrap();
        assert!(verify_screenshot_output(&root.0, &source).is_err());
        drop(file);
        // The repair removes the torn lines; both captures are whole again afterwards.
        assert!(matches!(
            repair_journal(&root.0, &[]).unwrap(),
            Repair::Repaired { dropped: 4, .. }
        ));
        let repaired = super::history(&root.0).unwrap();
        assert_eq!(repaired.damaged, 0);
        for entry in &repaired.entries {
            assert!(!entry.journal_uncertain);
            let (_, source) = load_screenshot(entry, &|| Ok(())).unwrap();
            assert_eq!(source.output(), Output::Allowed);
            assert!(verify_screenshot_output(&root.0, &source).is_ok());
        }
    }

    #[test]
    fn an_abandoned_load_stops_between_rows() {
        let root = Fixture::new();
        let id = CaptureId::new(4, 0);
        let directory = root.directory(id);
        let mut records = shot_records(
            id,
            2,
            true,
            &["selection=-1,0,2,64", "selection_rounding=none"],
        );
        if let Record::Created { height, extra, .. } = &mut records[0] {
            *height = 64;
            extra[0] = "region=-1,0,2,64".into();
        }
        root.journal(&records);
        let entry = history(&root.0).unwrap().entries.remove(0);
        write_meta(&entry, "region=-1,0,2,64");
        let original = Image::new(2, 64, vec![7; 2 * 64 * 4]).unwrap();
        fs::write(
            directory.join(crate::owned::ORIGINAL),
            png(&original).unwrap(),
        )
        .unwrap();
        assert!(load_screenshot(&entry, &|| Ok(())).is_ok());
        let calls = std::cell::Cell::new(0);
        let error = load_screenshot(&entry, &|| {
            calls.set(calls.get() + 1);
            if calls.get() > 10 {
                Err(io::Error::other("cancelled"))
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "cancelled");
        // One check before the file is opened, then one per row: it stopped at row ten.
        assert_eq!(calls.get(), 11);
    }

    #[test]
    fn a_stored_capture_commits_its_whole_rectangle_in_the_journal() {
        let root = Fixture::new();
        let bounds = Rect::new(-2, 5, 3, 1);
        let shot = Shot {
            time_ms: 10,
            fields: Fields {
                year: 2026,
                month: 12,
                day: 11,
                ..Fields::default()
            },
            bounds,
            pointer: None,
            displays: "",
            coverage: &[bounds],
            cursor: None,
        };
        let stored = store(&root.0, &shot, &[0x010203, 0x040506, 0x070809]).unwrap();
        let unused = history(&root.0).unwrap().entries.remove(0);
        assert_eq!(unused.capture.extras.created, ["region=-2,5,3,1"]);
        let (_, source) = load_screenshot(&unused, &|| Ok(())).unwrap();
        assert_eq!(source.output(), Output::ViewOnly(ViewOnly::Unused));
        finish(
            &root.0,
            &stored,
            Some(Rect::new(-1, 5, 1, 1)),
            "copied",
            None,
            "sdr",
            &["selection_rounding=none".into()],
        )
        .unwrap();
        let entry = history(&root.0).unwrap().entries.remove(0);
        assert_ne!(entry, unused);
        assert!(!source.matches(&entry));
        let (image, source) = load_screenshot(&entry, &|| Ok(())).unwrap();
        assert_eq!(image.rgba, [4, 5, 6, 255]);
        assert_eq!(source.output(), Output::Allowed);
        assert!(verify_screenshot_output(&root.0, &source).is_ok());
        // The journal survives compaction with the rectangle intact.
        let text = fs::read_to_string(root.0.join("journal.txt")).unwrap();
        let compacted = journal::compact(&journal::replay(&text));
        assert!(compacted.contains("\tregion=-2,5,3,1\t"));
        // A metadata origin that drifts is refused, not followed.
        let meta = stored.directory.join(crate::owned::META);
        let moved = fs::read_to_string(&meta)
            .unwrap()
            .replace("region=-2,5,3,1", "region=-1,5,3,1");
        fs::write(&meta, moved).unwrap();
        assert!(refusal(&root, &source).contains("original rectangle"));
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
        let exact = entry.directory().unwrap().join(crate::owned::EXACT);
        let image = Image::new(1, 1, vec![1, 2, 3, 255]).unwrap();
        fs::write(&exact, png(&image).unwrap()).unwrap();
        assert_eq!(picture_of(&entry).unwrap().rgba, image.rgba);
        let wrong = Image::new(2, 1, [1, 2, 3, 255].repeat(2)).unwrap();
        fs::write(exact, png(&wrong).unwrap()).unwrap();
        assert!(
            picture_of(&entry)
                .unwrap_err()
                .to_string()
                .contains("size differs")
        );
    }

    #[test]
    fn legacy_last_region_pieces_leave_opaque_desktop_gaps_transparent() {
        let root = Fixture::new();
        let entry = legacy_shot(
            &root,
            3,
            &[
                "selection=-1,0,3,1",
                "selection_piece=0000000000000001,96,-100,0,-1,0,1,1",
                "selection_piece=0000000000000001,96,-100,0,1,0,1,1",
            ],
        );
        let (image, source) = load_screenshot(&entry, &|| Ok(())).unwrap();
        assert_eq!(image.rgba, [0, 10, 20, 255, 0, 0, 0, 0, 2, 10, 20, 255]);
        assert_eq!(
            source.output(),
            Output::ViewOnly(ViewOnly::UnverifiedCorners)
        );
        assert!(refusal(&root, &source).contains("corner shape"));

        let confirmed = legacy_shot(
            &root,
            3,
            &[
                "selection=-1,0,3,1",
                "selection_piece=0000000000000001,96,-100,0,-1,0,1,1",
                "selection_piece=0000000000000001,96,-100,0,1,0,1,1",
                "selection_rounding=none",
            ],
        );
        let (image, source) = load_screenshot(&confirmed, &|| Ok(())).unwrap();
        assert_eq!(image.rgba, [0, 10, 20, 255, 0, 0, 0, 0, 2, 10, 20, 255]);
        assert!(verify_screenshot_output(&root.0, &source).is_ok());
    }

    /// A 7 by 5 crop with a triangle cut out of it, and its record lines.
    fn freeform(selection: Rect) -> (Outline, [String; 2]) {
        let outline = Outline::parse("v1;0,0;6,0;3,4", selection).unwrap();
        let lines = outline.record_lines(selection);
        (outline, lines)
    }

    #[test]
    fn a_freeform_selection_is_cut_by_its_committed_outline() {
        let root = Fixture::new();
        let bounds = Rect::new(-2, 5, 9, 6);
        let selection = Rect::new(-1, 6, 7, 5);
        let pixels: Vec<u32> = (0..54).map(|i| 0x0a_0b_00 + i).collect();
        let shot = crate::Shot {
            time_ms: 1_700_000_000_000,
            fields: Fields {
                year: 2026,
                month: 12,
                day: 23,
                ..Default::default()
            },
            bounds,
            pointer: None,
            displays: "",
            coverage: &[bounds],
            cursor: None,
        };
        let stored = store(&root.0, &shot, &pixels).unwrap();
        let (outline, lines) = freeform(selection);
        finish(
            &root.0,
            &stored,
            Some(selection),
            "copied",
            None,
            "sdr",
            &lines,
        )
        .unwrap();
        let mut expected = crate::picture(&pixels, bounds, selection, &[bounds]).unwrap();
        outline.apply(selection, &mut expected.rgba);
        assert!(expected.rgba.as_chunks::<4>().0.iter().any(|p| p[3] == 0));
        assert!(expected.rgba.as_chunks::<4>().0.iter().any(|p| p[3] == 255));

        let entry = history(&root.0).unwrap().entries.remove(0);
        let (image, source) = load_screenshot(&entry, &|| Ok(())).unwrap();
        assert_eq!(image.rgba, expected.rgba);
        assert_eq!(source.output(), Output::Allowed);
        assert!(verify_screenshot_output(&root.0, &source).is_ok());
        // The base every output is checked against is cut the same way.
        let pinned = PinnedBase::decode(&entry, &source).unwrap();
        assert_eq!(pinned.image.rgba, expected.rgba);
        // The record survives compaction.
        let text = fs::read_to_string(root.0.join("journal.txt")).unwrap();
        let compacted = journal::compact(&journal::replay(&text));
        assert!(compacted.contains(&lines[1]));
    }

    #[test]
    fn an_outline_that_is_lost_damaged_or_newer_makes_the_capture_view_only() {
        let selection = Rect::new(-1, 0, 4, 1);
        let [rounding, outline] = [
            "selection_rounding=outline",
            "selection_outline=v1;0,0;3,0;2,0",
        ];
        let whole = |entry: &HistoryEntry| {
            let (image, source) = load_screenshot(entry, &|| Ok(())).unwrap();
            assert_eq!((image.width, image.height), (4, 1));
            assert!(image.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
            source
        };
        for lines in [
            vec![rounding],
            vec!["selection_rounding=none", outline],
            vec![outline, "selection_coverage=-1,0,4,1"],
            vec![rounding, "selection_outline=v2;0,0;3,0;2,0"],
            vec![rounding, "selection_outline=v1;0,0;9,0;2,0"],
            vec![rounding, "selection_outline=v1;0,0;3,0"],
            vec![rounding, "selection_outline="],
        ] {
            let root = Fixture::new();
            let mut extras = vec!["selection=-1,0,4,1"];
            extras.extend(lines);
            let entry = shot(&root, 4, &extras);
            let source = whole(&entry);
            assert_eq!(
                source.output(),
                Output::ViewOnly(ViewOnly::OutlineDamaged),
                "{extras:?}"
            );
            assert!(refusal(&root, &source).contains("freeform outline"));
        }
        assert!(Outline::parse("v1;0,0;3,0;2,0", selection).is_ok());

        // An outline the metadata tells differently is a disagreement like any other.
        let root = Fixture::new();
        let entry = shot(&root, 4, &["selection=-1,0,4,1", rounding, outline]);
        assert!(load_screenshot(&entry, &|| Ok(())).is_ok());
        let meta = entry.directory().unwrap().join(crate::owned::META);
        let other = fs::read_to_string(&meta)
            .unwrap()
            .replace("3,0;2,0", "3,0;1,0");
        fs::write(&meta, other).unwrap();
        assert!(load_screenshot(&entry, &|| Ok(())).is_err());
    }

    #[test]
    fn output_rechecks_metadata_and_journal_liveness_even_when_the_id_is_unchanged() {
        let root = Fixture::new();
        let entry = shot(
            &root,
            4,
            &["selection=-1,0,3,1", "selection_coverage=-1,0,3,1"],
        );
        let (_, source) = load_screenshot(&entry, &|| Ok(())).unwrap();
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
        let (_, newer_source) = load_screenshot(&newer, &|| Ok(())).unwrap();
        assert!(verify_screenshot_output(&root.0, &newer_source).is_ok());
        write_meta(&newer, "region=-2,0,4,1");
        assert!(refusal(&root, &newer_source).contains("original rectangle"));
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
        // With the selection still in the metadata the two disagree.
        assert!(picture_of(&uncommitted.entries[0]).is_err());
        fs::write(
            entry.directory().unwrap().join(crate::owned::META),
            "region=-1,0,3,1\n",
        )
        .unwrap();
        assert!(
            picture_of(&uncommitted.entries[0])
                .unwrap_err()
                .to_string()
                .contains("no final selection")
        );
        let path = root.0.join("journal.txt");
        let mut file = OpenOptions::new().append(true).open(path).unwrap();
        writeln!(file, "used\t{id}\tinvalid").unwrap();
        let damaged = history(&root.0).unwrap();
        assert_eq!(damaged.damaged, 1);
        assert!(damaged.entries[0].journal_uncertain);
        // The surviving `created` record is never shown as an unused whole desktop.
        assert!(
            picture_of(&damaged.entries[0])
                .unwrap_err()
                .to_string()
                .contains("no final selection")
        );
    }

    #[test]
    fn a_selection_record_lost_without_a_trace_still_cannot_yield_other_pixels() {
        // The newest `used` record was torn so badly that no id survives. The journal names
        // no capture as uncertain, so the metadata cross-check has to carry this alone.
        let root = Fixture::new();
        let entry = shot(
            &root,
            100,
            &["selection=10,0,1,1", "selection_rounding=none"],
        );
        let id = entry.capture.id;
        // The capture was then re-cropped: the metadata has the new selection, the journal's
        // record of it is unreadable.
        let mut recropped = entry.clone();
        recropped.capture.extras.used[0] = "selection=50,0,1,1".into();
        write_meta(&recropped, "region=-1,0,100,1");
        let path = root.0.join("journal.txt");
        let mut file = OpenOptions::new().append(true).open(path).unwrap();
        writeln!(file, "us").unwrap();
        drop(file);
        let damaged = history(&root.0).unwrap();
        assert_eq!(damaged.damaged, 1);
        assert!(!damaged.entries[0].journal_uncertain);
        let error = picture_of(&damaged.entries[0]).unwrap_err().to_string();
        assert!(error.contains("disagree"), "{error}");
        // The same when the only `used` record is the lost one.
        root.journal(&[created(id, 20, CaptureKind::Screenshot)]);
        let mut file = OpenOptions::new()
            .append(true)
            .open(root.0.join("journal.txt"))
            .unwrap();
        writeln!(file, "us").unwrap();
        drop(file);
        assert!(picture_of(&history(&root.0).unwrap().entries[0]).is_err());
        // And a repair does not turn either into pixels.
        assert!(matches!(
            repair_journal(&root.0, &[]).unwrap(),
            Repair::Repaired { dropped: 1, .. }
        ));
        assert!(picture_of(&history(&root.0).unwrap().entries[0]).is_err());
    }

    #[test]
    fn a_capture_with_a_damaged_deletion_keeps_its_files_until_the_user_agrees() {
        let root = Fixture::new();
        let entry = shot(&root, 4, &["selection=0,0,4,1", "selection_rounding=none"]);
        let id = entry.capture.id;
        let directory = entry.directory.clone().unwrap();
        let mut file = OpenOptions::new()
            .append(true)
            .open(root.0.join("journal.txt"))
            .unwrap();
        // Its deletion was being recorded when the write was cut short.
        writeln!(file, "deleted\t{}\t", id.to_text()).unwrap();
        drop(file);
        let files = |directory: &Path| {
            let mut names: Vec<_> = fs::read_dir(directory)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            names.sort();
            names
        };
        let kept = files(&directory);
        assert!(!kept.is_empty());
        // The capture is still listed, and the repair asks before it would delete it.
        assert_eq!(history(&root.0).unwrap().entries.len(), 1);
        let Repair::Confirm { deleted } = repair_journal(&root.0, &[]).unwrap() else {
            panic!("the repair did not ask");
        };
        assert_eq!(deleted[0].id, id);
        // Declined: neither the repair nor the library's own cleaning touches its files.
        recover(&root.0, None).unwrap();
        assert_eq!(files(&directory), kept);
        assert_eq!(history(&root.0).unwrap().entries.len(), 1);
        // Agreed: it is deleted in the journal.
        assert!(matches!(
            repair_journal(&root.0, &[id]).unwrap(),
            Repair::Repaired { .. }
        ));
        assert!(history(&root.0).unwrap().entries.is_empty());
    }

    #[test]
    fn crop_decoding_streams_a_wide_desktop_and_reports_budget_limits_separately() {
        let root = Fixture::new();
        let wide = shot(&root, 16_385, &["selection=16382,0,1,1"]);
        assert_eq!(picture_of(&wide).unwrap().rgba, [255, 10, 20, 255]);
        let beyond = shot(&root, 131_073, &["selection=0,0,1,1"]);
        let error = picture_of(&beyond).unwrap_err().to_string();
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
            picture_of(&list[0]).unwrap_err().kind(),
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
            journal_uncertain: false,
            annotation_uncertain: false,
            stray_damage: false,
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
        fs::write(directory.join(crate::owned::ORIGINAL), &original_png).unwrap();
        fs::write(directory.join(crate::owned::EXACT), png(&exact).unwrap()).unwrap();
        fs::write(
            directory.join(crate::owned::META),
            "region=-3,-4,3,2\npicture_file=exact.png\n",
        )
        .unwrap();
        assert!(picture_of(&entry).is_err());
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
        assert_eq!(picture_of(&entry).unwrap().rgba, expected);
        entry
            .capture
            .extras
            .used
            .push("picture_file=exact.png".into());
        write_meta(&entry, "region=-3,-4,3,2");
        assert_eq!(picture_of(&entry).unwrap().rgba, exact.rgba);
        fs::write(directory.join(crate::owned::EXACT), b"damaged").unwrap();
        assert!(
            picture_of(&entry)
                .unwrap_err()
                .to_string()
                .contains("Damaged exact.png")
        );
        fs::remove_file(directory.join(crate::owned::EXACT)).unwrap();
        assert_eq!(
            picture_of(&entry).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(
            fs::read(directory.join(crate::owned::ORIGINAL)).unwrap(),
            original_png
        );
    }
}
