//! Editable screenshot objects and the SDR compositor. Coordinates refer to the verified
//! selection's device pixels, before the optional editor crop.
use std::{fmt::Write as _, io, path::Path};

use mdshared_text::{bitmap::Bitmap, image::Image};
use mdshared_ui::gfx::{Face, Gfx, Painter, Path as Shape};

use crate::history::{HistoryEntry, ScreenshotSource, bounded_asset};
use crate::{Record, append, journal, lock, replace_file, replace_small};

const HEADER: &str = "mdcap-objects\t1";
const OBJECTS: &str = "objects.txt";
const PENDING: &str = "objects.pending";
const MAX_BYTES: u64 = 4 * 1024 * 1024;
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
}

fn invalid(reason: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("Screenshot annotations: {reason}"),
    )
}

impl Document {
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

pub fn load(entry: &HistoryEntry) -> io::Result<Document> {
    read(entry).map(|(document, _)| document)
}

fn read(entry: &HistoryEntry) -> io::Result<(Document, bool)> {
    let dir = entry.directory()?;
    let mark = entry
        .capture
        .extras
        .annotated
        .iter()
        .find(|part| part.starts_with("objects="));
    let Some(mark) = mark else {
        if entry.capture.annotated || dir.join(OBJECTS).symlink_metadata().is_ok() {
            return Err(invalid("missing committed revision"));
        }
        return Ok((Document::default(), false));
    };
    for name in [OBJECTS, PENDING] {
        match bounded_asset(dir, name, MAX_BYTES) {
            Ok(bytes) if *mark == revision(&bytes) => {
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
    document.validate()?;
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
    if bytes.len() as u64 > MAX_BYTES {
        return Err(invalid("object file exceeds the size limit"));
    }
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
    output_checked(root, source, None, &|| Ok(()))
}

/// Prepares a screenshot thumbnail from the same verified pixels as clipboard and file output.
pub fn thumbnail(
    root: &Path,
    entry: &HistoryEntry,
    check: &dyn Fn() -> io::Result<()>,
) -> io::Result<Image> {
    check()?;
    let source = crate::history::screenshot_source(entry)?;
    output_checked(root, &source, None, check)
}

/// Prepares output for a specific editor revision, with optional decode cancellation.
pub fn output_checked(
    root: &Path,
    source: &ScreenshotSource,
    expected: Option<&Document>,
    check: &dyn Fn() -> io::Result<()>,
) -> io::Result<Image> {
    check()?;
    let current = crate::history::verified_entry(root, source)?;
    let document = load(&current)?;
    if expected.is_some_and(|expected| *expected != document) {
        return Err(invalid(
            "changed in another window. Reopen the capture before exporting",
        ));
    }
    let (base, _) = crate::load_screenshot(&current, check)?;
    let result = composite(base, &document)?;
    let latest = crate::history::verified_entry(root, source)?;
    if latest.capture.extras.annotated != current.capture.extras.annotated {
        return Err(invalid("changed during rendering. Try again"));
    }
    Ok(result)
}

/// Stages a unique flat PNG for a file-list clipboard or shell drag.
pub fn handoff(
    root: &Path,
    source: &ScreenshotSource,
    png: &[u8],
) -> io::Result<std::path::PathBuf> {
    let _guard = lock(root)?;
    let entry = crate::history::verified_entry(root, source)?;
    let dir = entry.directory()?;
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let name = format!("Screenshot {}-{time}.png", entry.capture.id.to_text());
    let path = dir.join(name);
    crate::write_through(dir, &path, png, false, false)?;
    Ok(path)
}

/// The common image-space renderer. Takes owned straight RGBA pixels so the empty-document
/// path returns the input without copying, allocating a painter, or touching the original file.
pub fn composite(mut base: Image, document: &Document) -> io::Result<Image> {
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
    if !document.objects.is_empty() {
        let mut gfx = Gfx::new();
        for object in &document.objects {
            render(&mut base, &mut gfx, object, crop);
        }
    }
    if document.crop.is_none() {
        return Ok(base);
    }
    let stride = base.width as usize * 4;
    let start = crop.x as usize * 4;
    let end = start + crop.width as usize * 4;
    let rgba = base
        .rgba
        .chunks_exact(stride)
        .skip(crop.y as usize)
        .take(crop.height as usize)
        .flat_map(|row| row[start..end].iter().copied())
        .collect();
    Image::new(crop.width, crop.height, rgba).ok_or_else(|| invalid("invalid cropped pixels"))
}

fn render(base: &mut Image, gfx: &mut Gfx, object: &Object, crop: Crop) {
    let shape = &object.shape;
    let (low, high) = shape.bounds();
    let padding = 6. * shape.size() + 2.;
    let x = ((low[0] - padding).floor() as i32).max(crop.x as i32);
    let y = ((low[1] - padding).floor() as i32).max(crop.y as i32);
    let right = ((high[0] + padding).ceil() as i32).min((crop.x + crop.width) as i32);
    let bottom = ((high[1] + padding).ceil() as i32).min((crop.y + crop.height) as i32);
    if x >= right || y >= bottom {
        return;
    }
    let mut mask = Bitmap::new((right - x) as u32, (bottom - y) as u32);
    mask.clear([0; 3]);
    let offset = |[px, py]: Point| [px - x as f32, py - y as f32];
    let mut painter = Painter::new(&mut mask, gfx, 1.);
    let ink = [255; 3];
    match shape {
        Geometry::Text { at, text, size } => {
            let [tx, ty] = offset(*at);
            for (i, line) in text.lines().enumerate() {
                painter.text(
                    Face::Ui,
                    *size,
                    tx,
                    ty + *size * (0.65 + i as f32 * 1.3),
                    line,
                    ink,
                    f32::MAX,
                );
            }
        }
        _ => {
            let path = stroke(shape, offset);
            painter.stroke_path(&path, shape.size(), ink, 1.);
        }
    }
    for (row, mask) in mask
        .pixels
        .chunks_exact(mask.width as usize * 4)
        .enumerate()
    {
        let start = ((row + y as usize) * base.width as usize + x as usize) * 4;
        for (pixel, cover) in base.rgba[start..start + mask.len()]
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(mask.as_chunks::<4>().0)
        {
            if cover[0] == 0 || pixel[3] == 0 {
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

    #[test]
    fn committed_objects_reopen_and_refuse_missing_revisions() {
        let root = crate::tests::test_root("objects-committed");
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
