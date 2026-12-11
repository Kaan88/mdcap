//! Editable screenshot objects and the SDR compositor. Coordinates refer to the verified
//! selection's device pixels, before the optional editor crop.
use std::{
    fmt::Write as _,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    time::Duration,
};

use mdcap_model::geom::Rect;
use mdshared_text::{Subpixel, TextEngine, text::Brush};
use mdshared_text::{bitmap::Bitmap, image::Image};
use mdshared_ui::gfx::{Gfx, Painter, Path as Shape};
use parley::{FontContext, FontFamily, LayoutContext, StyleProperty};

use crate::history::{HistoryEntry, ScreenshotSource, bounded_asset};
use crate::{Record, append, journal, lock, replace_file, replace_small};

const HEADER: &str = "mdcap-objects\t1";
pub(super) const OBJECTS: &str = "objects.txt";
pub(super) const PENDING: &str = "objects.pending";
pub(super) const INITIAL: &str = "objects.initial";
pub(super) const SIDECARS: &[&str] = &[OBJECTS, PENDING, INITIAL];
pub(super) const MAX_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_POINTS: usize = 8192;
pub const MAX_TEXT_BYTES: usize = 4096;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Document {
    pub crop: Option<Crop>,
    pub objects: Vec<Object>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Crop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

pub type Point = [f32; 2];

#[derive(Clone, Debug, PartialEq)]
pub struct Object {
    pub colour: [u8; 3],
    pub shape: Geometry,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Geometry {
    Arrow { from: Point, to: Point, width: f32 },
    Line { from: Point, to: Point, width: f32 },
    Rectangle { from: Point, to: Point, width: f32 },
    Ellipse { from: Point, to: Point, width: f32 },
    Pen { points: Vec<Point>, width: f32 },
    Highlighter { points: Vec<Point>, width: f32 },
    Text { at: Point, text: String, size: f32 },
}

impl Geometry {
    pub fn points(&self) -> &[Point] {
        match self {
            Self::Pen { points, .. } | Self::Highlighter { points, .. } => points,
            Self::Arrow { from, .. }
            | Self::Line { from, .. }
            | Self::Rectangle { from, .. }
            | Self::Ellipse { from, .. } => std::slice::from_ref(from),
            Self::Text { at, .. } => std::slice::from_ref(at),
        }
    }

    pub fn transform(&mut self, map: impl Fn(Point) -> Point) {
        match self {
            Self::Arrow { from, to, .. }
            | Self::Line { from, to, .. }
            | Self::Rectangle { from, to, .. }
            | Self::Ellipse { from, to, .. } => {
                *from = map(*from);
                *to = map(*to);
            }
            Self::Pen { points, .. } | Self::Highlighter { points, .. } => {
                for point in points {
                    *point = map(*point);
                }
            }
            Self::Text { at, .. } => *at = map(*at),
        }
    }

    pub fn bounds(&self) -> (Point, Point) {
        let mut low = [f32::INFINITY; 2];
        let mut high = [f32::NEG_INFINITY; 2];
        let mut include = |point: Point| {
            for axis in 0..2 {
                low[axis] = low[axis].min(point[axis]);
                high[axis] = high[axis].max(point[axis]);
            }
        };
        for &point in self.points() {
            include(point);
        }
        match self {
            Self::Arrow { to, .. }
            | Self::Line { to, .. }
            | Self::Rectangle { to, .. }
            | Self::Ellipse { to, .. } => include(*to),
            Self::Text { at, text, size } => {
                let columns = text
                    .lines()
                    .map(|line| line.chars().count())
                    .max()
                    .unwrap_or(0);
                include([
                    at[0] + *size * columns as f32,
                    at[1] + 1.3 * *size * text.lines().count().max(1) as f32,
                ]);
            }
            _ => {}
        }
        (low, high)
    }

    fn size(&self) -> f32 {
        match *self {
            Self::Arrow { width, .. }
            | Self::Line { width, .. }
            | Self::Rectangle { width, .. }
            | Self::Ellipse { width, .. }
            | Self::Pen { width, .. }
            | Self::Highlighter { width, .. } => width,
            Self::Text { size, .. } => size,
        }
    }

    /// Tests the visible stroke or the text box with an image-space tolerance.
    pub fn hit(&self, point: Point, tolerance: f32) -> bool {
        let [x, y] = point;
        let near = tolerance + self.size() / 2.;
        let segment = |[ax, ay]: Point, [bx, by]: Point| {
            let (dx, dy) = (bx - ax, by - ay);
            let len = dx * dx + dy * dy;
            let t = if len == 0. {
                0.
            } else {
                (((x - ax) * dx + (y - ay) * dy) / len).clamp(0., 1.)
            };
            (x - ax - t * dx).hypot(y - ay - t * dy) <= near
        };
        match self {
            Self::Line { from, to, .. } => segment(*from, *to),
            Self::Arrow { from, to, width } => {
                segment(*from, *to)
                    || arrow_head(*from, *to, *width)
                        .is_some_and(|(a, b)| segment(a, *to) || segment(b, *to))
            }
            Self::Rectangle {
                from: [ax, ay],
                to: [bx, by],
                ..
            } => {
                segment([*ax, *ay], [*bx, *ay])
                    || segment([*bx, *ay], [*bx, *by])
                    || segment([*bx, *by], [*ax, *by])
                    || segment([*ax, *by], [*ax, *ay])
            }
            Self::Ellipse { from, to, .. } => {
                let [dx, dy] = [x - (from[0] + to[0]) / 2., y - (from[1] + to[1]) / 2.];
                let rx = (from[0] - to[0]).abs() / 2.;
                let ry = (from[1] - to[1]).abs() / 2.;
                if rx < 0.5 || ry < 0.5 {
                    segment(*from, *to)
                } else {
                    let angle = (dy / ry).atan2(dx / rx);
                    (dx - rx * angle.cos()).hypot(dy - ry * angle.sin()) <= near
                }
            }
            Self::Pen { points, .. } | Self::Highlighter { points, .. } => {
                points.first().is_some_and(|p| segment(*p, *p))
                    || points.windows(2).any(|pair| segment(pair[0], pair[1]))
            }
            Self::Text { .. } => {
                let (lo, hi) = self.bounds();
                (0..2).all(|axis| {
                    (lo[axis] - tolerance..=hi[axis] + tolerance).contains(&point[axis])
                })
            }
        }
    }
}

fn arrow_head([ax, ay]: Point, [bx, by]: Point, width: f32) -> Option<(Point, Point)> {
    let (dx, dy) = (bx - ax, by - ay);
    let length = dx.hypot(dy);
    if length == 0. {
        return None;
    }
    let head = (4. * width + 6.).min(length * 0.6) / length;
    let (hx, hy) = (dx * head, dy * head);
    Some((
        [bx - hx - hy * 0.55, by - hy + hx * 0.55],
        [bx - hx + hy * 0.55, by - hy - hx * 0.55],
    ))
}

fn invalid(reason: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("Screenshot annotations: {reason}"),
    )
}

impl Document {
    /// Checks an individual edit before it becomes part of the visible document.
    pub fn validate_edit(&self) -> io::Result<()> {
        self.validate()?;
        if encode(self).len() as u64 > MAX_BYTES {
            return Err(invalid("object file exceeds the 4 MiB limit"));
        }
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.crop.is_none() && self.objects.is_empty()
    }

    fn validate(&self) -> io::Result<()> {
        if self.objects.len() > 4096 {
            return Err(invalid("too many objects"));
        }
        for object in &self.objects {
            let shape = &object.shape;
            let valid_point = |p: &Point| p.iter().all(|n| n.is_finite() && n.abs() <= 262_144.);
            let valid_end = match shape {
                Geometry::Arrow { to, .. }
                | Geometry::Line { to, .. }
                | Geometry::Rectangle { to, .. }
                | Geometry::Ellipse { to, .. } => valid_point(to),
                Geometry::Text { text, .. } => text.len() <= MAX_TEXT_BYTES,
                _ => true,
            };
            if !valid_end
                || !(1. ..=512.).contains(&shape.size())
                || shape.points().is_empty()
                || shape.points().len() > MAX_POINTS
                || !shape.points().iter().all(valid_point)
            {
                return Err(invalid("invalid object geometry or style"));
            }
        }
        Ok(())
    }

    fn crop_for(&self, width: u32, height: u32) -> io::Result<Crop> {
        let crop = self.crop.unwrap_or(Crop {
            x: 0,
            y: 0,
            width,
            height,
        });
        if crop.width == 0
            || crop.height == 0
            || crop
                .x
                .checked_add(crop.width)
                .is_none_or(|right| right > width)
            || crop
                .y
                .checked_add(crop.height)
                .is_none_or(|bottom| bottom > height)
        {
            return Err(invalid("crop is outside the confirmed selection"));
        }
        Ok(crop)
    }
}

fn encode(document: &Document) -> Vec<u8> {
    let mut out = format!("{HEADER}\n");
    if let Some(Crop {
        x,
        y,
        width,
        height,
    }) = document.crop
    {
        let _ = writeln!(out, "crop\t{x}\t{y}\t{width}\t{height}");
    }
    for Object {
        colour: [r, g, b],
        shape,
    } in &document.objects
    {
        let (kind, end) = match shape {
            Geometry::Arrow { to, .. } => ("arrow", Some(to)),
            Geometry::Line { to, .. } => ("line", Some(to)),
            Geometry::Rectangle { to, .. } => ("rectangle", Some(to)),
            Geometry::Ellipse { to, .. } => ("ellipse", Some(to)),
            Geometry::Pen { .. } => ("pen", None),
            Geometry::Highlighter { .. } => ("highlighter", None),
            Geometry::Text { .. } => ("text", None),
        };
        let _ = write!(out, "{kind}\t{r:02x}{g:02x}{b:02x}\t{}", shape.size());
        for [x, y] in shape.points().iter().chain(end) {
            let _ = write!(out, "\t{x},{y}");
        }
        if let Geometry::Text { text, .. } = shape {
            let _ = write!(out, "\t{}", journal::escape(text));
        }
        out.push('\n');
    }
    out.into_bytes()
}

fn decode(bytes: &[u8]) -> io::Result<Document> {
    let malformed = || invalid("malformed version 1 object file");
    let mut lines = std::str::from_utf8(bytes).map_err(|_| malformed())?.lines();
    if lines.next() != Some(HEADER) {
        return Err(invalid("unsupported object file version"));
    }
    let mut document = Document::default();
    for line in lines {
        let fields: Vec<_> = line.split('\t').collect();
        if let ["crop", x, y, width, height] = fields.as_slice() {
            if document.crop.is_some() || !document.objects.is_empty() {
                return Err(malformed());
            }
            document.crop = Some(Crop {
                x: x.parse().map_err(|_| malformed())?,
                y: y.parse().map_err(|_| malformed())?,
                width: width.parse().map_err(|_| malformed())?,
                height: height.parse().map_err(|_| malformed())?,
            });
        } else {
            document
                .objects
                .push(decode_object(&fields).ok_or_else(malformed)?);
        }
    }
    document.validate()?;
    Ok(document)
}

fn decode_object(fields: &[&str]) -> Option<Object> {
    let [kind, colour, size, rest @ ..] = fields else {
        return None;
    };
    if colour.len() != 6 || !colour.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let [_, r, g, b] = u32::from_str_radix(colour, 16).ok()?.to_be_bytes();
    let width = size.parse().ok()?;
    let point = |value: &str| {
        let (x, y) = value.split_once(',')?;
        Some([x.parse().ok()?, y.parse().ok()?])
    };
    let shape = match (*kind, rest) {
        ("text", [at, text]) => Geometry::Text {
            at: point(at)?,
            text: journal::unescape(text).ok()?,
            size: width,
        },
        ("pen" | "highlighter", values) if (1..=MAX_POINTS).contains(&values.len()) => {
            let points = values
                .iter()
                .map(|value| point(value))
                .collect::<Option<_>>()?;
            if *kind == "pen" {
                Geometry::Pen { points, width }
            } else {
                Geometry::Highlighter { points, width }
            }
        }
        (kind, [from, to]) => {
            let (from, to) = (point(from)?, point(to)?);
            match kind {
                "arrow" => Geometry::Arrow { from, to, width },
                "line" => Geometry::Line { from, to, width },
                "rectangle" => Geometry::Rectangle { from, to, width },
                "ellipse" => Geometry::Ellipse { from, to, width },
                _ => return None,
            }
        }
        _ => return None,
    };
    Some(Object {
        colour: [r, g, b],
        shape,
    })
}

// The journal selects the committed version. At a crash between journal flush and rename,
// the pending file with that revision is authoritative. Anything else fails closed.
fn revision(bytes: &[u8]) -> String {
    let hash = bytes.iter().fold(0xcbf29ce484222325_u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
    });
    format!("objects={hash:016x}")
}

/// Stages the initial objects before a selection exists. Its matching journal field
/// belongs to the selection record itself, so replay cannot expose a bare selection.
pub fn stage_initial(stored: &crate::Stored, document: &Document) -> io::Result<Option<String>> {
    if document.is_empty() {
        return Ok(None);
    }
    document.validate_edit()?;
    let bytes = encode(document);
    crate::write_new(&stored.directory.join(INITIAL), &bytes)?;
    crate::sync_dir(&stored.directory)?;
    Ok(Some(initial_mark(&bytes)))
}

pub(super) fn initial_mark(bytes: &[u8]) -> String {
    format!("initial_{}", revision(bytes))
}

fn mark(entry: &HistoryEntry) -> Option<&str> {
    entry
        .capture
        .extras
        .annotated
        .iter()
        .find_map(|field| field.starts_with("objects=").then_some(field.as_str()))
        .or_else(|| {
            entry.capture.extras.used.iter().find_map(|field| {
                field
                    .strip_prefix("initial_")
                    .filter(|part| part.starts_with("objects="))
            })
        })
}

pub fn load(entry: &HistoryEntry) -> io::Result<Document> {
    read(entry).map(|(document, _)| document)
}

fn read(entry: &HistoryEntry) -> io::Result<(Document, bool)> {
    if entry.annotation_uncertain {
        return Err(invalid(
            "a damaged journal record may have changed the annotations",
        ));
    }
    if !entry.capture.extras.annotated.is_empty()
        && !entry
            .capture
            .extras
            .annotated
            .iter()
            .any(|field| field.starts_with("objects="))
    {
        return Err(invalid("missing committed revision"));
    }
    let dir = entry.directory()?;
    let Some(mark) = mark(entry) else {
        if entry.capture.annotated || dir.join(OBJECTS).symlink_metadata().is_ok() {
            return Err(invalid("missing committed revision"));
        }
        return Ok((Document::default(), false));
    };
    let assets: &[&str] = if entry.capture.extras.annotated.is_empty() {
        &[INITIAL]
    } else {
        &[OBJECTS, PENDING]
    };
    for &name in assets {
        match bounded_asset(dir, name, MAX_BYTES) {
            Ok(bytes) if mark == revision(&bytes) => {
                let document = decode(&bytes)?;
                if entry.capture.annotated == document.is_empty() {
                    return Err(invalid("inconsistent journal marker"));
                }
                return Ok((document, name == PENDING));
            }
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Err(invalid("committed revision is missing or damaged"))
}

/// Saves one edit against the loaded document. A concurrent edit or provenance change
/// requires reopening the capture. The original and exact images are immutable here.
pub fn save(
    root: &Path,
    source: &ScreenshotSource,
    previous: &Document,
    document: &Document,
) -> io::Result<()> {
    document.validate_edit()?;
    let (width, height) = source.confirmed_size();
    document.crop_for(width, height)?;
    let _guard = lock(root)?;
    let current = crate::history::verified_entry(root, source)?;
    let (stored, pending) = read(&current)?;
    if &stored != previous {
        return Err(invalid(
            "changed in another window. Reopen the capture before editing",
        ));
    }
    let dir = current.directory()?;
    if pending {
        replace_file(&dir.join(PENDING), &dir.join(OBJECTS))?;
    }
    let bytes = encode(document);
    replace_small(&dir.join(PENDING), &bytes)?;
    crate::sync_dir(dir)?;
    let (mut file, tail) = journal(root)?;
    append(
        &mut file,
        &tail,
        [Record::Annotated {
            id: current.capture.id,
            annotated: !document.is_empty(),
            extra: vec![revision(&bytes)],
        }],
    )?;
    // The flushed journal already points at the pending file. A failed promotion is retried
    // before the next edit, and readers can use the committed pending file immediately.
    let _ = replace_file(&dir.join(PENDING), &dir.join(OBJECTS));
    Ok(())
}

/// Verifies screenshot provenance and reloads the currently committed screenshot and objects.
/// Output callers use this even when their viewer already holds a rendered preview.
pub fn output(root: &Path, source: &ScreenshotSource) -> io::Result<Image> {
    output_checked(root, source, None, &|| Ok(())).map(VerifiedOutput::into_image)
}

/// Prepares a screenshot thumbnail from the same verified pixels as clipboard and file output.
pub fn thumbnail(
    root: &Path,
    entry: &HistoryEntry,
    check: &dyn Fn() -> io::Result<()>,
) -> io::Result<Image> {
    check()?;
    let source = crate::history::screenshot_source(entry)?;
    output_checked(root, &source, None, check).map(VerifiedOutput::into_image)
}

/// A prepared raster tied to the geometry, decoded base and object revision that produced it.
pub struct VerifiedOutput {
    source: ScreenshotSource,
    base: Image,
    mark: Option<String>,
    document: Document,
    image: Image,
}

/// Compact evidence of a thumbnail's full decoded base without retaining its full raster.
#[cfg(windows)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct BaseDigest(u32, u32, [u8; 32]);

impl VerifiedOutput {
    pub fn image(&self) -> &Image {
        &self.image
    }

    pub fn into_image(self) -> Image {
        self.image
    }

    /// Checks the pixels from the retained preview of this revision.
    pub fn check_preview(&self, shown: &Image) -> io::Result<()> {
        if !same_image(shown, &self.image) {
            return Err(invalid(
                "the verified composition differs from the rendered preview",
            ));
        }
        Ok(())
    }

    #[cfg(windows)]
    pub fn base_digest(&self) -> io::Result<BaseDigest> {
        use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
        let mut digest = [0; 32];
        // SAFETY: The pseudo-handle is the system SHA-256 provider and the slices stay live.
        unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, &self.base.rgba, &mut digest) }
            .ok()
            .map_err(io::Error::other)?;
        Ok(BaseDigest(self.base.width, self.base.height, digest))
    }
}

fn same_image(a: &Image, b: &Image) -> bool {
    a.width == b.width && a.height == b.height && a.rgba == b.rgba
}

/// Prepares output for a specific editor revision, with optional decode cancellation.
pub fn output_checked(
    root: &Path,
    source: &ScreenshotSource,
    expected: Option<(&Image, &Document)>,
    check: &dyn Fn() -> io::Result<()>,
) -> io::Result<VerifiedOutput> {
    check()?;
    let current = crate::history::verified_entry(root, source)?;
    let document = load(&current)?;
    if expected.is_some_and(|(_, expected)| *expected != document)
        || expected.is_none() && mark(&current) != mark(source.entry())
    {
        return Err(invalid(
            "changed in another window. Reopen the capture before exporting",
        ));
    }
    let (base, _) = crate::load_screenshot(&current, check)?;
    if expected.is_some_and(|(shown, _)| !same_image(shown, &base)) {
        return Err(invalid(
            "the saved base pixels differ from the preview. Reopen the capture",
        ));
    }
    let result = composite_checked(base.clone(), &document, check)?;
    let latest = crate::history::verified_entry(root, source)?;
    if mark(&latest) != mark(&current) || load(&latest)? != document {
        return Err(invalid("changed during rendering. Try again"));
    }
    Ok(VerifiedOutput {
        source: source.clone(),
        base,
        mark: mark(&current).map(str::to_owned),
        document,
        image: result,
    })
}

/// Provides a revision-keyed file while rechecking the published triple under the journal lock.
pub fn handoff(root: &Path, prepared: &VerifiedOutput) -> io::Result<PathBuf> {
    let png = crate::png(prepared.image())?;
    let _guard = lock(root)?;
    let entry = crate::history::verified_entry(root, &prepared.source)?;
    let (base, _) = crate::load_screenshot(&entry, &|| Ok(()))?;
    if mark(&entry) != prepared.mark.as_deref()
        || !same_image(&base, &prepared.base)
        || load(&entry)? != prepared.document
    {
        return Err(invalid(
            "the screenshot changed after this preview. Reopen it before sharing",
        ));
    }
    let dir = entry.directory()?;
    let digest = revision(&png);
    let revision = prepared
        .mark
        .as_deref()
        .unwrap_or("objects=none")
        .trim_start_matches("objects=");
    let name = format!(
        "handoff-{revision}-{}.png",
        digest.trim_start_matches("objects=")
    );
    let path = dir.join(name);
    let retained = sweep_handoffs(dir, false, Some(&path))?;
    match crate::history::ordinary_asset(dir, path.file_name().unwrap().to_str().unwrap()) {
        Ok(file) => {
            let mut bytes = Vec::new();
            (&file).take(png.len() as u64 + 1).read_to_end(&mut bytes)?;
            let Some((volume, id)) = owned_handoff(&path, &file)?.filter(|_| bytes == png) else {
                return Err(invalid("the handoff file was replaced"));
            };
            replace_small(
                &path.with_extension("owned"),
                format!("{volume} {id}").as_bytes(),
            )?;
            return Ok(path);
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    if retained >= 16 {
        return Err(invalid("too many recent handoff files for this capture"));
    }
    let receipt = path.with_extension("owned");
    crate::write_owned(&path, &png, |identity| {
        let (volume, file) = identity
            .ok_or_else(|| invalid("this volume cannot verify the handoff file identity"))?;
        crate::write_new(&receipt, format!("{volume} {file}").as_bytes())?;
        crate::sync_dir(dir)
    })?;
    Ok(path)
}

fn owned_handoff(path: &Path, file: &fs::File) -> io::Result<Option<(u64, u128)>> {
    let Some(name) = path
        .with_extension("owned")
        .file_name()
        .map(|n| n.to_owned())
    else {
        return Ok(None);
    };
    let Some(name) = name.to_str() else {
        return Ok(None);
    };
    let bytes = match bounded_asset(path.parent().unwrap(), name, 128) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let identity = receipt_identity(&bytes);
    Ok(identity.filter(|identity| Some(*identity) == crate::disk::stable_file_identity(file)))
}

pub(super) fn receipt_identity(bytes: &[u8]) -> Option<(u64, u128)> {
    std::str::from_utf8(bytes).ok().and_then(|text| {
        let (volume, file) = text.split_once(' ')?;
        Some((volume.parse().ok()?, file.parse().ok()?))
    })
}

pub(super) fn handoff_key(stem: &str) -> bool {
    let Some((revision, digest)) = stem
        .strip_prefix("handoff-")
        .and_then(|s| s.split_once('-'))
    else {
        return false;
    };
    let hash = |s: &str| s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit());
    (revision == "none" || hash(revision)) && hash(digest)
}

pub(super) fn sweep_handoffs(dir: &Path, discard: bool, keep: Option<&Path>) -> io::Result<usize> {
    let mut retained = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some((stem, suffix)) = name.rsplit_once('.') else {
            continue;
        };
        if !handoff_key(stem) {
            continue;
        }
        let path = entry.path();
        let Ok(file) = crate::history::ordinary_asset(dir, name) else {
            continue;
        };
        if suffix == "owned" && !path.with_extension("png").exists() {
            let mut bytes = Vec::new();
            (&file).take(128).read_to_end(&mut bytes)?;
            if receipt_identity(&bytes).is_some()
                && let Some(identity) = crate::disk::stable_file_identity(&file)
            {
                drop(file);
                crate::disk::remove_identified(&path, identity)?;
            }
            continue;
        }
        if suffix != "png" {
            continue;
        }
        let expired = fs::symlink_metadata(path.with_extension("owned"))
            .ok()
            .and_then(|meta| meta.modified().ok())
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age >= Duration::from_secs(48 * 60 * 60));
        if keep != Some(&path)
            && (discard || expired)
            && let Some(identity) = owned_handoff(&path, &file)?
        {
            drop(file);
            if crate::disk::remove_identified(&path, identity)? {
                crate::remove(&path.with_extension("owned"))?;
            } else {
                retained += 1;
            }
        } else {
            retained += 1;
        }
    }
    Ok(retained)
}

pub(super) fn remove_sidecars(dir: &Path) -> io::Result<()> {
    for name in SIDECARS {
        let Ok(file) = crate::history::ordinary_asset(dir, name) else {
            continue;
        };
        let mut bytes = Vec::new();
        (&file).take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            continue;
        }
        if decode(&bytes).is_err() {
            continue;
        }
        let path = dir.join(name);
        if let Some(identity) = crate::disk::stable_file_identity(&file) {
            drop(file);
            crate::disk::remove_identified(&path, identity)?;
        }
    }
    Ok(())
}

/// The common image-space renderer. Takes owned straight RGBA pixels so the empty-document
/// path returns the input without copying, allocating a painter, or touching the original file.
pub fn composite(base: Image, document: &Document) -> io::Result<Image> {
    composite_checked(base, document, &|| Ok(()))
}

pub fn composite_checked(
    base: Image,
    document: &Document,
    check: &dyn Fn() -> io::Result<()>,
) -> io::Result<Image> {
    check()?;
    document.validate()?;
    let size = |w: u32, h: u32| u64::from(w) * u64::from(h);
    if base.width == 0
        || base.height == 0
        || size(base.width, base.height) != base.rgba.len() as u64 / 4
        || !base.rgba.len().is_multiple_of(4)
    {
        return Err(invalid("invalid base pixels"));
    }
    let crop = document.crop_for(base.width, base.height)?;
    let region = rect(crop);
    let mut image = if document.crop.is_none() {
        base
    } else {
        extract(&base, region, check)?
    };
    render_objects(&mut image, region, &document.objects, check)?;
    Ok(image)
}

/// Retains the rendered revision and repaints only the union of changed ink bounds.
/// The caller must keep the same immutable base for the lifetime of this cache.
#[derive(Default)]
pub struct PreviewCache {
    rendered: Option<(Document, Image)>,
}

impl PreviewCache {
    pub fn image(&self) -> Option<&Image> {
        self.rendered.as_ref().map(|(_, image)| image)
    }

    pub fn into_image(self) -> Option<Image> {
        self.rendered.map(|(_, image)| image)
    }

    /// Returns the dirty rectangle in the rendered image's coordinates.
    pub fn update(&mut self, base: &Image, next: &Document) -> io::Result<Option<Rect>> {
        let bounds = rect(next.crop_for(base.width, base.height)?);
        let mut dirty = bounds;
        if let Some((before, image)) = &mut self.rendered
            && before.crop == next.crop
        {
            if before == next {
                return Ok(None);
            }
            next.validate()?;
            dirty = Rect::default();
            for i in 0..before.objects.len().max(next.objects.len()) {
                let old = before.objects.get(i);
                let new = next.objects.get(i);
                if old != new {
                    for object in old.into_iter().chain(new) {
                        dirty = dirty.union(ink_bounds(&object.shape));
                    }
                }
            }
            if let Some(part) = dirty.intersect(bounds) {
                let mut patch = extract(base, part, &|| Ok(()))?;
                render_objects(&mut patch, part, &next.objects, &|| Ok(()))?;
                let stride = image.width as usize * 4;
                let start = ((part.y - bounds.y) as usize * image.width as usize
                    + (part.x - bounds.x) as usize)
                    * 4;
                for (i, row) in patch.rgba.chunks_exact(part.w as usize * 4).enumerate() {
                    let at = start + i * stride;
                    image.rgba[at..at + row.len()].copy_from_slice(row);
                }
                dirty = part;
            } else {
                before.clone_from(next);
                return Ok(None);
            }
            before.clone_from(next);
        } else {
            self.rendered = Some((next.clone(), composite(base.clone(), next)?));
        }
        Ok(Some(Rect::new(
            dirty.x - bounds.x,
            dirty.y - bounds.y,
            dirty.w,
            dirty.h,
        )))
    }
}

fn rect(crop: Crop) -> Rect {
    Rect::new(
        crop.x as i32,
        crop.y as i32,
        crop.width as i32,
        crop.height as i32,
    )
}

fn extract(base: &Image, region: Rect, check: &dyn Fn() -> io::Result<()>) -> io::Result<Image> {
    let stride = base.width as usize * 4;
    let start = region.x as usize * 4;
    let end = start + region.w as usize * 4;
    let mut rgba = Vec::with_capacity(region.w as usize * region.h as usize * 4);
    for row in base
        .rgba
        .chunks_exact(stride)
        .skip(region.y as usize)
        .take(region.h as usize)
    {
        check()?;
        rgba.extend_from_slice(&row[start..end]);
    }
    Image::new(region.w as u32, region.h as u32, rgba)
        .ok_or_else(|| invalid("invalid cropped pixels"))
}

fn ink_bounds(shape: &Geometry) -> Rect {
    let (low, high) = shape.bounds();
    let padding = 6. * shape.size() + 2.;
    let x = (low[0] - padding).floor() as i32;
    let y = (low[1] - padding).floor() as i32;
    Rect::new(
        x,
        y,
        (high[0] + padding).ceil() as i32 - x,
        (high[1] + padding).ceil() as i32 - y,
    )
}

struct Raster {
    gfx: Gfx,
    fonts: FontContext,
    layouts: LayoutContext<Brush>,
    text: TextEngine,
}

thread_local! {
    static RASTER: std::cell::RefCell<Raster> = std::cell::RefCell::new({
        let mut text = TextEngine::new(2 << 20);
        text.set_subpixel(Subpixel::None);
        text.set_directwrite(false);
        Raster {
            gfx: Gfx::new(),
            fonts: mdshared_text::shared_fonts(),
            layouts: LayoutContext::new(),
            text,
        }
    });
}

fn render_objects(
    image: &mut Image,
    region: Rect,
    objects: &[Object],
    check: &dyn Fn() -> io::Result<()>,
) -> io::Result<()> {
    if objects.is_empty() {
        return Ok(());
    }
    RASTER.with_borrow_mut(|raster| {
        for object in objects {
            check()?;
            if let Some(ink) = ink_bounds(&object.shape).intersect(region) {
                render(image, raster, object, region, ink, check)?;
            }
        }
        Ok(())
    })
}

fn render(
    base: &mut Image,
    raster: &mut Raster,
    object: &Object,
    region: Rect,
    ink: Rect,
    check: &dyn Fn() -> io::Result<()>,
) -> io::Result<()> {
    let Rect { x, y, w, h } = ink;
    let shape = &object.shape;
    let mut mask = Bitmap::new(w as u32, h as u32);
    let offset = |[px, py]: Point| [px - x as f32, py - y as f32];
    let is_text = matches!(shape, Geometry::Text { .. });
    match shape {
        Geometry::Text { at, text, size } => {
            let [tx, ty] = offset(*at);
            for (i, line) in text.lines().enumerate() {
                check()?;
                let mut builder = raster
                    .layouts
                    .ranged_builder(&mut raster.fonts, line, 1., true);
                let families = "Segoe UI, Noto Sans, sans-serif";
                builder.push_default(StyleProperty::FontFamily(FontFamily::from(families)));
                builder.push_default(StyleProperty::FontSize(*size));
                mdshared_text::push_emoji_runs(&mut builder, line, families);
                let mut layout = builder.build(line);
                layout.break_all_lines(None);
                raster.text.draw_layout_clipped_tinted_premultiplied(
                    &mut mask,
                    &layout,
                    tx.round(),
                    (ty + *size * i as f32 * 1.3).round(),
                    (0, 0, w, h),
                    object.colour,
                );
            }
        }
        _ => {
            mask.clear([0; 3]);
            let mut painter = Painter::new(&mut mask, &mut raster.gfx, 1.);
            let path = stroke(shape, offset);
            painter.stroke_path(&path, shape.size(), [255; 3], 1.);
        }
    }
    for (row, mask) in mask
        .pixels
        .chunks_exact(mask.width as usize * 4)
        .enumerate()
    {
        check()?;
        let start =
            ((row + (y - region.y) as usize) * base.width as usize + (x - region.x) as usize) * 4;
        for (pixel, cover) in base.rgba[start..start + mask.len()]
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(mask.as_chunks::<4>().0)
        {
            if pixel[3] == 0 {
                continue;
            }
            if is_text {
                let keep = 255 - u32::from(cover[3]);
                for (dst, src) in pixel[..3].iter_mut().zip([cover[2], cover[1], cover[0]]) {
                    *dst = src.saturating_add(((u32::from(*dst) * keep + 127) / 255) as u8);
                }
                continue;
            }
            let marker = matches!(shape, Geometry::Highlighter { .. });
            let strength = if marker {
                u32::from(cover[0]) * 3 / 5
            } else {
                u32::from(cover[0])
            };
            for (channel, colour) in pixel[..3].iter_mut().zip(object.colour) {
                let current = u32::from(*channel);
                let colour = if marker {
                    current * u32::from(colour) / 255
                } else {
                    u32::from(colour)
                };
                *channel = ((current * (255 - strength) + colour * strength + 127) / 255) as u8;
            }
        }
    }
    Ok(())
}

fn stroke(shape: &Geometry, offset: impl Fn(Point) -> Point) -> Shape {
    match shape {
        Geometry::Line { from, to, .. } | Geometry::Arrow { from, to, .. } => {
            let [ax, ay] = offset(*from);
            let [bx, by] = offset(*to);
            let path = Shape::new().move_to(ax, ay).line_to(bx, by);
            if let Geometry::Arrow { width, .. } = shape {
                let (dx, dy) = (bx - ax, by - ay);
                let length = dx.hypot(dy);
                if length > 0. {
                    let head = (4. * width + 6.).min(length * 0.6) / length;
                    let (hx, hy) = (dx * head, dy * head);
                    return path
                        .move_to(bx - hx - hy * 0.55, by - hy + hx * 0.55)
                        .line_to(bx, by)
                        .line_to(bx - hx + hy * 0.55, by - hy - hx * 0.55);
                }
            }
            path
        }
        Geometry::Rectangle { from, to, .. } => {
            let [ax, ay] = offset(*from);
            let [bx, by] = offset(*to);
            Shape::polygon(&[(ax, ay), (bx, ay), (bx, by), (ax, by)])
        }
        Geometry::Ellipse { from, to, .. } => {
            let [ax, ay] = offset(*from);
            let [bx, by] = offset(*to);
            let (cx, cy) = ((ax + bx) / 2., (ay + by) / 2.);
            let (rx, ry) = ((bx - ax).abs() / 2., (by - ay).abs() / 2.);
            let (kx, ky) = (rx * 0.552_284_8, ry * 0.552_284_8);
            Shape::new()
                .move_to(cx + rx, cy)
                .curve_to((cx + rx, cy + ky), (cx + kx, cy + ry), cx, cy + ry)
                .curve_to((cx - kx, cy + ry), (cx - rx, cy + ky), cx - rx, cy)
                .curve_to((cx - rx, cy - ky), (cx - kx, cy - ry), cx, cy - ry)
                .curve_to((cx + kx, cy - ry), (cx + rx, cy - ky), cx + rx, cy)
                .close()
        }
        Geometry::Pen { points, .. } | Geometry::Highlighter { points, .. } => {
            let [x, y] = offset(points[0]);
            let mut path = Shape::new().move_to(x, y);
            if points.len() == 1 {
                return path.line_to(x + 0.01, y);
            }
            for pair in points.windows(2) {
                let [ax, ay] = offset(pair[0]);
                let [bx, by] = offset(pair[1]);
                path = path.quad_to(ax, ay, (ax + bx) / 2., (ay + by) / 2.);
            }
            let [x, y] = offset(points[points.len() - 1]);
            path.line_to(x, y)
        }
        Geometry::Text { .. } => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_model::{geom::Rect, names::Fields};
    use std::io::Write as _;

    fn staged_shot(label: &str) -> (PathBuf, crate::Stored, Rect, Image, Document) {
        let root = crate::tests::test_root(label);
        fs::create_dir(&root).unwrap();
        let area = Rect::new(-10, 7, 64, 32);
        let pixels = [0x00cf9261; 64 * 32];
        let stored = crate::store_fast(
            &root,
            &crate::Shot {
                time_ms: 1,
                fields: Fields {
                    year: 2026,
                    month: 12,
                    day: 11,
                    ..Default::default()
                },
                bounds: area,
                pointer: None,
                displays: "",
                coverage: &[area],
                cursor: None,
            },
            &pixels,
        )
        .unwrap();
        let base = crate::picture(&pixels, area, area, &[area]).unwrap();
        let document = Document {
            crop: None,
            objects: vec![Object {
                colour: [255, 20, 0],
                shape: Geometry::Line {
                    from: [1., 3.],
                    to: [48., 28.],
                    width: 2.,
                },
            }],
        };
        (root, stored, area, base, document)
    }

    fn initial_selection(root: &Path, stored: &crate::Stored, area: Rect, mark: String) {
        crate::finish(
            root,
            stored,
            Some(area),
            "confirmed-key",
            None,
            "gdi",
            &[
                "selection_rounding=none".into(),
                "picture_file=original.png".into(),
                mark,
            ],
        )
        .unwrap();
    }

    #[test]
    fn the_first_selection_cannot_replay_without_its_staged_objects() {
        let (root, stored, area, base, objects) = staged_shot("initial-object-commit");
        let mark = stage_initial(&stored, &objects).unwrap().unwrap();
        let unconfirmed = crate::stored_screenshot_source(&root, &stored).unwrap();
        assert!(matches!(unconfirmed.output(), crate::Output::ViewOnly(_)));
        assert!(output(&root, &unconfirmed).is_err());
        // A metadata-first write could have landed before the journal commit.
        let before = fs::read(root.join("journal.txt")).unwrap();
        initial_selection(&root, &stored, area, mark.clone());
        fs::write(root.join("journal.txt"), &before).unwrap();
        assert!(crate::stored_screenshot_source(&root, &stored).is_err());
        initial_selection(&root, &stored, area, mark);
        let source = crate::stored_screenshot_source(&root, &stored).unwrap();
        let expected = composite(base.clone(), &objects).unwrap();
        let output = output_checked(&root, &source, Some((&base, &objects)), &|| Ok(())).unwrap();
        assert_eq!(output.image().rgba, expected.rgba);
        fs::remove_file(stored.directory.join(INITIAL)).unwrap();
        assert!(output_checked(&root, &source, Some((&base, &objects)), &|| Ok(())).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stale_base_and_revision_are_refused_at_handoff_publication() {
        let (root, stored, area, base, objects) = staged_shot("stale-handoff");
        let mark = stage_initial(&stored, &objects).unwrap().unwrap();
        initial_selection(&root, &stored, area, mark);
        let source = crate::stored_screenshot_source(&root, &stored).unwrap();
        let prepared = output_checked(&root, &source, Some((&base, &objects)), &|| Ok(())).unwrap();
        crate::compress_original(&stored, &base).unwrap();
        let path = handoff(&root, &prepared).unwrap();
        assert_eq!(path, handoff(&root, &prepared).unwrap());
        assert_eq!(
            fs::read(path).unwrap(),
            crate::png(prepared.image()).unwrap()
        );
        let original = stored.directory.join("original.png");
        let saved = fs::read(&original).unwrap();
        let modified =
            Image::new(base.width, base.height, [12, 34, 56, 255].repeat(64 * 32)).unwrap();
        fs::write(&original, crate::png(&modified).unwrap()).unwrap();
        assert!(output_checked(&root, &source, Some((&base, &objects)), &|| Ok(())).is_err());
        assert!(handoff(&root, &prepared).is_err());
        fs::write(&original, saved).unwrap();
        save(&root, &source, &objects, &Document::default()).unwrap();
        assert!(handoff(&root, &prepared).is_err());
        assert!(output(&root, &source).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn annotation_damage_survives_repair_and_is_settled_only_by_an_intact_revision() {
        let (root, stored, area, base, objects) = staged_shot("annotation-repair");
        let mark = stage_initial(&stored, &objects).unwrap().unwrap();
        initial_selection(&root, &stored, area, mark.clone());
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(root.join("journal.txt"))
            .unwrap();
        writeln!(file, "annotated\t{}\t1\ttorn", stored.id.to_text()).unwrap();
        drop(file);
        let source = crate::stored_screenshot_source(&root, &stored).unwrap();
        assert_eq!(
            source.output(),
            crate::Output::ViewOnly(crate::ViewOnly::AnnotationDamaged)
        );
        crate::repair_journal(&root, &[]).unwrap();
        let source = crate::stored_screenshot_source(&root, &stored).unwrap();
        assert_eq!(
            source.output(),
            crate::Output::ViewOnly(crate::ViewOnly::AnnotationDamaged)
        );
        let bytes = encode(&objects);
        crate::write_new(&stored.directory.join(OBJECTS), &bytes).unwrap();
        let (mut file, tail) = journal(&root).unwrap();
        append(
            &mut file,
            &tail,
            [Record::Annotated {
                id: stored.id,
                annotated: true,
                extra: vec![revision(&bytes)],
            }],
        )
        .unwrap();
        let source = crate::stored_screenshot_source(&root, &stored).unwrap();
        assert!(output_checked(&root, &source, Some((&base, &objects)), &|| Ok(())).is_ok());
        drop(file);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_exact_publication_does_not_claim_a_destination() {
        let (root, stored, _, base, _) = staged_shot("exact-identity");
        let bytes = crate::png(&base).unwrap();
        let installed = crate::publish_exact(&stored, &bytes).unwrap();
        assert!(crate::publish_exact(&stored, b"competing").is_err());
        let path = stored.directory.join("exact.png");
        assert_eq!(fs::read(&path).unwrap(), bytes);
        let foreign = stored.directory.join("foreign");
        crate::write_new(&foreign, b"replacement").unwrap();
        crate::replace_file(&foreign, &path).unwrap();
        assert!(!installed.discard_uncommitted(&root, stored.id).unwrap());
        assert_eq!(fs::read(&path).unwrap(), b"replacement");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dirty_compositing_matches_a_fresh_render_and_can_be_cancelled() {
        let base = Image::new(180, 150, [22, 24, 27, 255].repeat(180 * 150)).unwrap();
        let mut before = Document {
            crop: Some(Crop {
                x: 4,
                y: 5,
                width: 152,
                height: 130,
            }),
            objects: vec![
                Object {
                    colour: [255; 3],
                    shape: Geometry::Text {
                        at: [30., 18.],
                        text: "İM 😀".into(),
                        size: 17.,
                    },
                },
                Object {
                    colour: [20, 230, 50],
                    shape: Geometry::Line {
                        from: [1., 13.],
                        to: [80., 28.],
                        width: 4.,
                    },
                },
            ],
        };
        let mut cache = PreviewCache::default();
        cache.update(&base, &before).unwrap().unwrap();
        assert!(cache.update(&base, &before).unwrap().is_none());
        before.objects[1].shape.transform(|[x, y]| [x + 8., y + 2.]);
        let dirty = cache.update(&base, &before).unwrap().unwrap();
        assert!(dirty.w < 152 && dirty.h < 130);
        assert_eq!(
            cache.image().unwrap().rgba,
            composite(base.clone(), &before).unwrap().rgba
        );
        let rows = std::cell::Cell::new(0);
        let check = || {
            rows.set(rows.get() + 1);
            if rows.get() >= 15 {
                Err(io::ErrorKind::Interrupted.into())
            } else {
                Ok(())
            }
        };
        assert_eq!(
            composite_checked(base, &before, &check)
                .err()
                .unwrap()
                .kind(),
            io::ErrorKind::Interrupted
        );
    }

    #[test]
    fn text_raster_has_gray_coverage_for_outline_glyphs() {
        let mut pixels = [0, 0, 0, 255].repeat(100 * 40);
        pixels[..4].fill(0);
        let base = Image::new(100, 40, pixels).unwrap();
        let objects = Document {
            crop: None,
            objects: vec![Object {
                colour: [255; 3],
                shape: Geometry::Text {
                    at: [0., 0.],
                    text: "Windows İ".into(),
                    size: 20.,
                },
            }],
        };
        let image = composite(base, &objects).unwrap();
        assert_eq!(&image.rgba[..4], &[0; 4]);
        assert!(
            image
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| (1..255).contains(&pixel[0]))
        );
        assert!(
            image
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .all(|[r, g, b, _]| r == g && g == b)
        );
    }

    #[test]
    fn discard_reaps_owned_sidecars_without_touching_an_unowned_handoff() {
        let (root, stored, area, base, objects) = staged_shot("discard-handoff");
        let mark = stage_initial(&stored, &objects).unwrap().unwrap();
        initial_selection(&root, &stored, area, mark);
        let source = crate::stored_screenshot_source(&root, &stored).unwrap();
        let prepared = output_checked(&root, &source, Some((&base, &objects)), &|| Ok(())).unwrap();
        let owned = handoff(&root, &prepared).unwrap();
        let outside = stored.directory.join("handoff-unowned.png");
        fs::write(&outside, b"unowned").unwrap();
        let _ = crate::discard(&root, &stored);
        assert!(!owned.exists());
        assert!(!stored.directory.join(INITIAL).exists());
        assert_eq!(fs::read(&outside).unwrap(), b"unowned");
        assert!(crate::capture_by_id(&root, stored.id).unwrap().is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn committed_objects_reopen_and_refuse_missing_revisions() {
        let root = crate::tests::test_root("objects-committed");
        fs::create_dir(&root).unwrap();
        let bounds = Rect::new(-20, 4, 80, 72);
        let selection = Rect::new(-12, 10, 68, 60);
        let stored = crate::store(
            &root,
            &crate::Shot {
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
            },
            &vec![0x00b09070; (bounds.w * bounds.h) as usize],
        )
        .unwrap();
        let original = stored.directory.join("original.png");
        let original_bytes = std::fs::read(&original).unwrap();
        let (base, unused) = crate::load_stored_screenshot(&root, &stored).unwrap();
        assert_eq!(base.width, 80);
        assert!(output(&root, &unused).is_err());
        crate::finish(
            &root,
            &stored,
            Some(selection),
            "confirmed-key",
            None,
            "gdi",
            &[
                "selection_rounding=none".into(),
                "picture_file=original.png".into(),
            ],
        )
        .unwrap();
        let (base, source) = crate::load_stored_screenshot(&root, &stored).unwrap();
        let from = [7., 8.];
        let to = [35., 20.];
        let width = 3.;
        let points = || vec![from, [14., 30.], to];
        let document = Document {
            crop: Some(Crop {
                x: 3,
                y: 1,
                width: 58,
                height: 51,
            }),
            objects: [
                Geometry::Arrow { from, to, width },
                Geometry::Line {
                    from,
                    to: [26., 7.],
                    width,
                },
                Geometry::Rectangle { from, to, width },
                Geometry::Ellipse {
                    from: [8., 32.],
                    to: [54., 46.],
                    width,
                },
                Geometry::Pen {
                    points: points(),
                    width,
                },
                Geometry::Highlighter {
                    points: points(),
                    width: 7.,
                },
                Geometry::Text {
                    at: [5., 20.],
                    text: "İ 日本語\nNext".into(),
                    size: 12.,
                },
            ]
            .into_iter()
            .map(|shape| Object {
                colour: [240, 30, 40],
                shape,
            })
            .collect(),
        };
        save(&root, &source, &Document::default(), &document).unwrap();
        assert!(save(&root, &source, &Document::default(), &document).is_err());
        let expected = composite(base, &document).unwrap();
        assert_eq!((expected.width, expected.height), (58, 51));
        let (objects, pending) = (
            stored.directory.join(OBJECTS),
            stored.directory.join(PENDING),
        );
        std::fs::rename(&objects, &pending).unwrap();
        let (_, reopened) = crate::load_stored_screenshot(&root, &stored).unwrap();
        assert!(reopened.entry().capture.annotated);
        assert_eq!(load(reopened.entry()).unwrap(), document);
        assert_eq!(output(&root, &reopened).unwrap().rgba, expected.rgba);
        assert_eq!(
            thumbnail(&root, reopened.entry(), &|| Ok(())).unwrap().rgba,
            expected.rgba
        );
        assert_eq!(std::fs::read(&original).unwrap(), original_bytes);
        std::fs::write(&pending, b"broken").unwrap();
        assert!(output(&root, &reopened).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn highlight_multiplies_and_transparent_padding_stays_transparent() {
        let mut rgba = [160, 120, 80, 255].repeat(12 * 12);
        rgba[..4].fill(0);
        let base = Image::new(12, 12, rgba).unwrap();
        let document = Document {
            crop: None,
            objects: vec![Object {
                colour: [255, 0, 0],
                shape: Geometry::Highlighter {
                    points: vec![[0., 1.], [10., 1.]],
                    width: 4.,
                },
            }],
        };
        let composited = composite(base, &document).unwrap();
        assert_eq!(&composited.rgba[..4], &[0; 4]);
        assert_eq!(&composited.rgba[(12 + 5) * 4..][..4], &[160, 48, 32, 255]);
    }
}
