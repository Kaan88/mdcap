//! Editable screenshot objects and the SDR compositor. Coordinates refer to the verified
//! selection's device pixels, before the optional editor crop.
use std::{fmt::Write as _, io, path::Path, sync::Arc};

use mdcap_model::{geom::Rect, journal::AnnotationState};
use mdshared_text::{Subpixel, TextEngine, text::Brush};
use mdshared_text::{bitmap::Bitmap, image::Image};
use mdshared_ui::gfx::{Gfx, Painter, Path as Shape};
use parley::{FontContext, FontFamily, LayoutContext, StyleProperty};

use crate::history::{HistoryEntry, ScreenshotSource};
use crate::journal;

const HEADER: &str = "mdcap-objects\t1";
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
    Arrow {
        from: Point,
        to: Point,
        width: f32,
    },
    Line {
        from: Point,
        to: Point,
        width: f32,
    },
    Rectangle {
        from: Point,
        to: Point,
        width: f32,
    },
    Ellipse {
        from: Point,
        to: Point,
        width: f32,
    },
    Pen {
        points: Vec<Point>,
        width: f32,
    },
    Highlighter {
        points: Vec<Point>,
        width: f32,
    },
    Text {
        at: Point,
        text: String,
        size: f32,
    },
    /// Replaces the pixels in the frame; `block` is the side of the blocks that pixelate and
    /// blur average over.
    Redact {
        from: Point,
        to: Point,
        block: f32,
        style: Redaction,
    },
    /// A numbered disc of diameter `size`, with an optional pointer to what it marks.
    Step {
        at: Point,
        number: u32,
        size: f32,
        pointer: Option<Point>,
    },
    /// A speech bubble from `from` to `to` whose tail points at `tip`; the text wraps inside it.
    Callout {
        from: Point,
        to: Point,
        tip: Point,
        text: String,
        size: f32,
    },
    /// Dims everything outside the frame (a rectangle, or the ellipse in it) by `dim` percent.
    Spotlight {
        from: Point,
        to: Point,
        dim: f32,
        oval: bool,
    },
    /// The frame from `from` to `to`, enlarged `zoom` times into a loupe centred on `at`.
    Magnifier {
        from: Point,
        to: Point,
        at: Point,
        zoom: f32,
    },
    /// A distance and angle between two points, or with `area` the size of the rectangle.
    Measure {
        from: Point,
        to: Point,
        area: bool,
        width: f32,
    },
    /// The mouse pointer, whose picture begins at `at`. See [`pointer`].
    Pointer {
        at: Point,
        sprite: std::sync::Arc<pointer::Sprite>,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Redaction {
    /// The only redaction that is certain, so it is offered first.
    #[default]
    Solid,
    Pixelate,
    Blur,
}

impl Redaction {
    pub const ALL: [Self; 3] = [Self::Solid, Self::Pixelate, Self::Blur];

    pub fn name(self) -> &'static str {
        match self {
            Self::Solid => "solid",
            Self::Pixelate => "pixelate",
            Self::Blur => "blur",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|style| style.name() == name)
    }
}

impl Geometry {
    /// The stroke's points, or the object's first anchor.
    pub fn points(&self) -> &[Point] {
        match self {
            Self::Pen { points, .. } | Self::Highlighter { points, .. } => points,
            Self::Arrow { from, .. }
            | Self::Line { from, .. }
            | Self::Rectangle { from, .. }
            | Self::Ellipse { from, .. }
            | Self::Redact { from, .. }
            | Self::Callout { from, .. }
            | Self::Spotlight { from, .. }
            | Self::Magnifier { from, .. }
            | Self::Measure { from, .. } => std::slice::from_ref(from),
            Self::Text { at, .. } | Self::Step { at, .. } | Self::Pointer { at, .. } => {
                std::slice::from_ref(at)
            }
        }
    }

    /// Every point the object has, in the order the object file writes them.
    fn anchors(&self) -> Vec<Point> {
        match self {
            Self::Pen { points, .. } | Self::Highlighter { points, .. } => points.clone(),
            Self::Arrow { from, to, .. }
            | Self::Line { from, to, .. }
            | Self::Rectangle { from, to, .. }
            | Self::Ellipse { from, to, .. }
            | Self::Redact { from, to, .. }
            | Self::Spotlight { from, to, .. }
            | Self::Measure { from, to, .. } => vec![*from, *to],
            Self::Callout { from, to, tip, .. } => vec![*from, *to, *tip],
            Self::Magnifier { from, to, at, .. } => vec![*from, *to, *at],
            Self::Text { at, .. } | Self::Pointer { at, .. } => vec![*at],
            Self::Step { at, pointer, .. } => std::iter::once(*at).chain(*pointer).collect(),
        }
    }

    pub fn transform(&mut self, map: impl Fn(Point) -> Point) {
        match self {
            Self::Arrow { from, to, .. }
            | Self::Line { from, to, .. }
            | Self::Rectangle { from, to, .. }
            | Self::Ellipse { from, to, .. }
            | Self::Redact { from, to, .. }
            | Self::Spotlight { from, to, .. }
            | Self::Measure { from, to, .. } => {
                *from = map(*from);
                *to = map(*to);
            }
            Self::Callout { from, to, tip, .. } => {
                *from = map(*from);
                *to = map(*to);
                *tip = map(*tip);
            }
            Self::Magnifier { from, to, at, .. } => {
                *from = map(*from);
                *to = map(*to);
                *at = map(*at);
            }
            Self::Pen { points, .. } | Self::Highlighter { points, .. } => {
                for point in points {
                    *point = map(*point);
                }
            }
            Self::Text { at, .. } | Self::Pointer { at, .. } => *at = map(*at),
            Self::Step { at, pointer, .. } => {
                *at = map(*at);
                if let Some(pointer) = pointer {
                    *pointer = map(*pointer);
                }
            }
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
        match self {
            Self::Text { at, text, size } => {
                include(*at);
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
            Self::Step {
                at, size, pointer, ..
            } => {
                let r = size / 2.;
                include([at[0] - r, at[1] - r]);
                include([at[0] + r, at[1] + r]);
                if let Some(pointer) = pointer {
                    include(*pointer);
                }
            }
            Self::Pointer { at, sprite } => {
                let area = sprite.area(*at);
                include([area.x as f32, area.y as f32]);
                include([area.right() as f32, area.bottom() as f32]);
            }
            Self::Magnifier { from, to, .. } => {
                include(*from);
                include(*to);
                let (a, b) = self.loupe();
                include(a);
                include(b);
            }
            Self::Measure { from, to, .. } => {
                include(*from);
                include(*to);
                let (a, b) = self.label_box();
                include(a);
                include(b);
            }
            _ => {
                for point in self.anchors() {
                    include(point);
                }
            }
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
            | Self::Highlighter { width, .. }
            | Self::Measure { width, .. } => width,
            Self::Text { size, .. } | Self::Step { size, .. } | Self::Callout { size, .. } => size,
            Self::Redact { block, .. } => block,
            Self::Spotlight { dim, .. } => dim,
            Self::Magnifier { zoom, .. } => zoom,
            // It has the size of its picture.
            Self::Pointer { .. } => 1.,
        }
    }

    /// The enlarged copy of a magnifier, centred on its `at`.
    fn loupe(&self) -> (Point, Point) {
        let Self::Magnifier { from, to, at, zoom } = self else {
            return ([0.; 2], [0.; 2]);
        };
        // The same whole pixels as the source frame the magnifier draws.
        let (low, high) = sorted(*from, *to);
        let w = (high[0].ceil() - low[0].floor()) * zoom;
        let h = (high[1].ceil() - low[1].floor()) * zoom;
        let x = (at[0] - w / 2.).round();
        let y = (at[1] - h / 2.).round();
        ([x, y], [x + w.round(), y + h.round()])
    }

    /// The text a measure is labelled with.
    pub fn measure_label(&self) -> Option<String> {
        let Self::Measure { from, to, area, .. } = self else {
            return None;
        };
        let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
        Some(if *area {
            format!("{} × {} px", dx.abs().round(), dy.abs().round())
        } else {
            // Whole degrees from -179 to 180, never "-0".
            let mut angle = (-dy).atan2(dx).to_degrees().round() as i32;
            if angle == -180 {
                angle = 180;
            }
            format!("{} px, {}°", dx.hypot(dy).round(), angle)
        })
    }

    fn label_size(width: f32) -> f32 {
        (11. + 1.5 * width).min(48.)
    }

    /// A generous box for a measure's label plate, so the ink bounds always hold it.
    fn label_box(&self) -> (Point, Point) {
        let Self::Measure {
            from, to, width, ..
        } = self
        else {
            return ([0.; 2], [0.; 2]);
        };
        let size = Self::label_size(*width);
        let chars = self.measure_label().unwrap_or_default().chars().count() as f32;
        let (w, h) = (chars * size * 0.75 + size, size * 2.);
        let [cx, cy] = self.label_at(*from, *to);
        ([cx - w / 2., cy - h / 2.], [cx + w / 2., cy + h / 2.])
    }

    /// Where a measure's label is centred: the middle of the line, or of the rectangle.
    fn label_at(&self, from: Point, to: Point) -> Point {
        [(from[0] + to[0]) / 2., (from[1] + to[1]) / 2.]
    }

    /// Tests the visible stroke or the text box with an image-space tolerance.
    pub fn hit(&self, point: Point, tolerance: f32) -> bool {
        let [x, y] = point;
        let near = tolerance + self.size() / 2.;
        let distance = |[ax, ay]: Point, [bx, by]: Point| {
            let (dx, dy) = (bx - ax, by - ay);
            let len = dx * dx + dy * dy;
            let t = if len == 0. {
                0.
            } else {
                (((x - ax) * dx + (y - ay) * dy) / len).clamp(0., 1.)
            };
            (x - ax - t * dx).hypot(y - ay - t * dy)
        };
        let segment = |a: Point, b: Point| distance(a, b) <= near;
        let inside = |(lo, hi): (Point, Point)| {
            (0..2).all(|axis| (lo[axis] - tolerance..=hi[axis] + tolerance).contains(&point[axis]))
        };
        let edge = |[ax, ay]: Point, [bx, by]: Point, near: f32| {
            [
                ([ax, ay], [bx, ay]),
                ([bx, ay], [bx, by]),
                ([bx, by], [ax, by]),
                ([ax, by], [ax, ay]),
            ]
            .into_iter()
            .any(|(a, b)| distance(a, b) <= near)
        };
        match self {
            Self::Line { from, to, .. } => segment(*from, *to),
            Self::Arrow { from, to, width } => {
                segment(*from, *to)
                    || arrow_head(*from, *to, *width)
                        .is_some_and(|(a, b)| segment(a, *to) || segment(b, *to))
            }
            Self::Rectangle { from, to, .. } => edge(*from, *to, near),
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
            Self::Text { .. } | Self::Redact { .. } | Self::Pointer { .. } => inside(self.bounds()),
            Self::Step {
                at, size, pointer, ..
            } => {
                (x - at[0]).hypot(y - at[1]) <= size / 2. + tolerance
                    || pointer.is_some_and(|p| distance(*at, p) <= tolerance + 2.)
            }
            Self::Callout { from, to, tip, .. } => {
                inside(sorted(*from, *to)) || distance(bubble_centre(*from, *to), *tip) <= tolerance
            }
            // The spotlight covers the whole picture, so only its frame selects it.
            Self::Spotlight { from, to, oval, .. } => {
                let [dx, dy] = [x - (from[0] + to[0]) / 2., y - (from[1] + to[1]) / 2.];
                let rx = (from[0] - to[0]).abs() / 2.;
                let ry = (from[1] - to[1]).abs() / 2.;
                if *oval && rx >= 0.5 && ry >= 0.5 {
                    let angle = (dy / ry).atan2(dx / rx);
                    (dx - rx * angle.cos()).hypot(dy - ry * angle.sin()) <= tolerance
                } else {
                    edge(*from, *to, tolerance)
                }
            }
            Self::Magnifier { from, to, .. } => {
                inside(self.loupe()) || edge(*from, *to, tolerance + 1.)
            }
            Self::Measure { from, to, area, .. } => {
                inside(self.label_box())
                    || if *area {
                        edge(*from, *to, near)
                    } else {
                        segment(*from, *to)
                    }
            }
        }
    }
}

fn sorted(a: Point, b: Point) -> (Point, Point) {
    (
        [a[0].min(b[0]), a[1].min(b[1])],
        [a[0].max(b[0]), a[1].max(b[1])],
    )
}

fn bubble_centre(from: Point, to: Point) -> Point {
    [(from[0] + to[0]) / 2., (from[1] + to[1]) / 2.]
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
            let anchors = shape.anchors();
            let size = shape.size();
            let valid_kind = match shape {
                Geometry::Text { text, .. } | Geometry::Callout { text, .. } => {
                    text.len() <= MAX_TEXT_BYTES
                }
                Geometry::Redact { block, .. } => (4. ..=128.).contains(block),
                Geometry::Step { number, size, .. } => {
                    (1..=9999).contains(number) && (8. ..=512.).contains(size)
                }
                Geometry::Spotlight { dim, .. } => (1. ..=100.).contains(dim),
                Geometry::Magnifier { .. } => {
                    let (low, high) = shape.loupe();
                    (1. ..=16.).contains(&size)
                        && valid_point(&low)
                        && valid_point(&high)
                        && high[0] - low[0] <= 32_768.
                        && high[1] - low[1] <= 32_768.
                }
                Geometry::Measure { width, .. } => (1. ..=64.).contains(width),
                _ => true,
            };
            if !valid_kind
                || !(1. ..=512.).contains(&size)
                || anchors.is_empty()
                || anchors.len() > MAX_POINTS
                || !anchors.iter().all(valid_point)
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
        let kind = match shape {
            Geometry::Arrow { .. } => "arrow",
            Geometry::Line { .. } => "line",
            Geometry::Rectangle { .. } => "rectangle",
            Geometry::Ellipse { .. } => "ellipse",
            Geometry::Pen { .. } => "pen",
            Geometry::Highlighter { .. } => "highlighter",
            Geometry::Text { .. } => "text",
            Geometry::Redact { .. } => "redact",
            Geometry::Step { .. } => "step",
            Geometry::Callout { .. } => "callout",
            Geometry::Spotlight { .. } => "spotlight",
            Geometry::Magnifier { .. } => "magnifier",
            Geometry::Measure { .. } => "measure",
            Geometry::Pointer { .. } => "pointer",
        };
        let _ = write!(out, "{kind}\t{r:02x}{g:02x}{b:02x}\t{}", shape.size());
        for [x, y] in shape.anchors() {
            let _ = write!(out, "\t{x},{y}");
        }
        match shape {
            Geometry::Text { text, .. } | Geometry::Callout { text, .. } => {
                let _ = write!(out, "\t{}", journal::escape(text));
            }
            Geometry::Redact { style, .. } => {
                let _ = write!(out, "\t{}", style.name());
            }
            Geometry::Step { number, .. } => {
                let _ = write!(out, "\t{number}");
            }
            Geometry::Spotlight { oval, .. } => {
                out.push_str(if *oval { "\toval" } else { "\trect" });
            }
            Geometry::Measure { area, .. } => {
                out.push_str(if *area { "\tarea" } else { "\tdistance" });
            }
            Geometry::Pointer { sprite, .. } => {
                let _ = write!(out, "\t{}", sprite.text());
            }
            _ => {}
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
        ("redact", [from, to, style]) => Geometry::Redact {
            from: point(from)?,
            to: point(to)?,
            block: width,
            style: Redaction::parse(style)?,
        },
        ("step", [at, number]) => Geometry::Step {
            at: point(at)?,
            number: number.parse().ok()?,
            size: width,
            pointer: None,
        },
        ("step", [at, pointer, number]) => Geometry::Step {
            at: point(at)?,
            number: number.parse().ok()?,
            size: width,
            pointer: Some(point(pointer)?),
        },
        ("callout", [from, to, tip, text]) => Geometry::Callout {
            from: point(from)?,
            to: point(to)?,
            tip: point(tip)?,
            text: journal::unescape(text).ok()?,
            size: width,
        },
        ("spotlight", [from, to, shape]) => Geometry::Spotlight {
            from: point(from)?,
            to: point(to)?,
            dim: width,
            oval: match *shape {
                "oval" => true,
                "rect" => false,
                _ => return None,
            },
        },
        ("magnifier", [from, to, at]) => Geometry::Magnifier {
            from: point(from)?,
            to: point(to)?,
            at: point(at)?,
            zoom: width,
        },
        ("measure", [from, to, what]) => Geometry::Measure {
            from: point(from)?,
            to: point(to)?,
            area: match *what {
                "area" => true,
                "distance" => false,
                _ => return None,
            },
            width,
        },
        ("pointer", [at, picture]) => Geometry::Pointer {
            at: point(at)?,
            sprite: std::sync::Arc::new(pointer::Sprite::parse(picture)?),
        },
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

mod paint;
pub mod pointer;
mod store;
#[cfg(test)]
mod tools_tests;
pub use store::{Conflict, Saved, is_conflict, save, settle, stage_initial};
pub(crate) use store::{INITIAL, MAX_BYTES, PENDING, SIDECARS, Seen, Sidecars, classify};
pub(crate) use store::{Pending, doubtful_without_damage, remove_sidecars};

/// The current annotation revision of a capture, or the reason it cannot be established.
pub fn load(entry: &HistoryEntry) -> io::Result<Document> {
    store::read(entry).map(|loaded| loaded.document)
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
    state: AnnotationState,
    document: Document,
    image: Image,
}

/// Compact evidence of a thumbnail's full decoded base without retaining its full raster.
#[cfg(windows)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct BaseDigest(u32, u32, [u8; 32]);

#[cfg(windows)]
impl BaseDigest {
    /// The evidence of these pixels, which are a capture's whole decoded base.
    pub fn of(base: &Image) -> io::Result<Self> {
        use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
        let mut digest = [0; 32];
        // SAFETY: The pseudo-handle is the system SHA-256 provider and the slices stay live.
        unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, &base.rgba, &mut digest) }
            .ok()
            .map_err(io::Error::other)?;
        Ok(Self(base.width, base.height, digest))
    }
}

impl VerifiedOutput {
    /// The desktop rectangle the picture shows: the selection, or what the crop left of it.
    pub fn place(&self) -> Rect {
        let selection = self.source.selection();
        let crop = self.document.crop.map_or((0, 0), |crop| (crop.x, crop.y));
        Rect::new(
            selection.x + crop.0 as i32,
            selection.y + crop.1 as i32,
            self.image.width as i32,
            self.image.height as i32,
        )
    }

    pub fn image(&self) -> &Image {
        &self.image
    }

    pub fn into_image(self) -> Image {
        self.image
    }

    /// The capture these pixels are of.
    pub fn id(&self) -> mdcap_model::ids::CaptureId {
        self.source.entry().capture.id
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
        BaseDigest::of(&self.base)
    }

    /// Checks, without the journal lock, that the published screenshot is still exactly what
    /// this output was made from: the same journal state, the same decoded base pixels and
    /// the same object revision. The base is decoded through a handle that stays open in the
    /// result, so what was compared cannot be written meanwhile.
    pub(crate) fn recheck(&self, root: &Path) -> io::Result<Rechecked> {
        let stale =
            || invalid("the screenshot changed after this preview. Reopen it before sharing");
        let snapshot = crate::Snapshot::read(root)?;
        let entry = crate::history::verified_entry_in(root, &snapshot.replay, &self.source)?;
        if entry.capture.annotation_state() != self.state {
            return Err(stale());
        }
        let base = crate::history::PinnedBase::decode(&entry, &self.source)?;
        if !same_image(&base.image, &self.base) || store::read(&entry)?.document != self.document {
            return Err(stale());
        }
        Ok(Rechecked { snapshot, base })
    }
}

/// A [`VerifiedOutput`] found current against one journal snapshot and one pinned base file.
pub(crate) struct Rechecked {
    snapshot: crate::Snapshot,
    base: crate::history::PinnedBase,
}

impl Rechecked {
    /// The final check, made with the journal lock held: the journal, the metadata and the
    /// base file's name are still the ones the comparison was made against. The object
    /// revision needs no second look, because the unchanged journal names it by content.
    pub(crate) fn still_current(&self, root: &Path, output: &VerifiedOutput) -> io::Result<bool> {
        if !self.snapshot.unchanged(root)? || !self.base.still_named()? {
            return Ok(false);
        }
        crate::history::verified_entry_in(root, &self.snapshot.replay, &output.source)?;
        Ok(true)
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
    let state = current.capture.annotation_state();
    let document = load(&current)?;
    if expected.is_some_and(|(_, expected)| *expected != document)
        || expected.is_none() && state != source.entry().capture.annotation_state()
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
    if latest.capture.annotation_state() != state || load(&latest)? != document {
        return Err(invalid("changed during rendering. Try again"));
    }
    Ok(VerifiedOutput {
        source: source.clone(),
        base,
        state,
        document,
        image: result,
    })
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
    render_objects(&mut image, region, region, &document.objects, check)?;
    Ok(image)
}

/// Retains the rendered revision and repaints only the union of changed ink bounds.
/// The caller must keep the same immutable base for the lifetime of this cache.
#[derive(Default)]
pub struct PreviewCache {
    rendered: Option<(Document, Arc<Image>)>,
}

impl PreviewCache {
    /// The rendered picture. A worker can keep a share of it: a later change then works on a
    /// copy, and the share stays what it was.
    pub fn image(&self) -> Option<&Arc<Image>> {
        self.rendered.as_ref().map(|(_, image)| image)
    }

    pub fn into_image(self) -> Option<Image> {
        self.rendered.map(|(_, image)| Arc::unwrap_or_clone(image))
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
            dirty = spread(dirty, &next.objects);
            if let Some(part) = dirty.intersect(bounds) {
                let mut patch = extract(base, part, &|| Ok(()))?;
                render_objects(&mut patch, part, bounds, &next.objects, &|| Ok(()))?;
                let image = Arc::make_mut(image);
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
            self.rendered = Some((next.clone(), Arc::new(composite(base.clone(), next)?)));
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
    let padding = match shape {
        // A spotlight dims the whole picture; its own bounds only say where the hole is.
        Geometry::Spotlight { .. } => return Rect::new(-300_000, -300_000, 600_000, 600_000),
        Geometry::Redact { .. } | Geometry::Pointer { .. } => 0.,
        Geometry::Step { .. } | Geometry::Callout { .. } => 3.,
        Geometry::Magnifier { .. } => 5.,
        Geometry::Measure { width, .. } => 2. * width + 10.,
        _ => 6. * shape.size() + 2.,
    };
    let x = (low[0] - padding).floor() as i32;
    let y = (low[1] - padding).floor() as i32;
    Rect::new(
        x,
        y,
        (high[0] + padding).ceil() as i32 - x,
        (high[1] + padding).ceil() as i32 - y,
    )
}

/// Grows a repaint so it holds every object whose pixels depend on others far away: a
/// redaction averages its whole frame, and a magnifier copies its source into its loupe.
fn spread(mut dirty: Rect, objects: &[Object]) -> Rect {
    loop {
        let grown = objects
            .iter()
            .filter(|object| {
                matches!(
                    object.shape,
                    Geometry::Redact { .. } | Geometry::Magnifier { .. }
                )
            })
            .map(|object| ink_bounds(&object.shape))
            .filter(|ink| ink.intersect(dirty).is_some())
            .fold(dirty, Rect::union);
        if grown == dirty {
            return dirty;
        }
        dirty = grown;
    }
}

/// The size of a callout bubble that shows `text` at `size` whole, with the text laid out as
/// the bubble lays it out: wrapped at `max_width` less the padding (a word too long for a line
/// breaks inside itself), and no narrower than a short bubble.
pub fn callout_extent(text: &str, size: f32, max_width: f32) -> [f32; 2] {
    let pad = paint::callout_pad(size);
    let room = (max_width - 2. * pad).max(size);
    RASTER.with_borrow_mut(|raster| {
        let widest = paint::layout(raster, text, size, Some(room));
        // One pixel spare over the widest line; the height is measured again at the width the
        // bubble will wrap at, so it holds the lines exactly as they are drawn.
        let width = (widest.width().ceil() + 1.).max(size * 3. - 2. * pad);
        let drawn = paint::layout(raster, text, size, Some(width));
        let height = drawn.height().ceil().max(size * 1.3);
        [width + 2. * pad, height + 2. * pad]
    })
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

/// Paints `objects` into `image`, whose pixels are the document's `region`. `frame` is the
/// whole picture: each object is rasterized over its ink there whatever `region` is, so a
/// repaint of part of the picture gives exactly the pixels of the full render.
fn render_objects(
    image: &mut Image,
    region: Rect,
    frame: Rect,
    objects: &[Object],
    check: &dyn Fn() -> io::Result<()>,
) -> io::Result<()> {
    if objects.is_empty() {
        return Ok(());
    }
    RASTER.with_borrow_mut(|raster| {
        for (i, object) in objects.iter().enumerate() {
            check()?;
            let Some(full) = ink_bounds(&object.shape).intersect(frame) else {
                continue;
            };
            if let Some(ink) = full.intersect(region) {
                if paint::owns(&object.shape) {
                    let later = &objects[i + 1..];
                    paint::render(image, raster, object, later, region, full, ink, check)?;
                } else {
                    render(image, raster, object, region, full, ink, check)?;
                }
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
    area: Rect,
    ink: Rect,
    check: &dyn Fn() -> io::Result<()>,
) -> io::Result<()> {
    let Rect { x, y, w, h } = ink;
    let shape = &object.shape;
    // The mask covers the object's whole ink in the picture, not only the pixels painted now:
    // antialiasing depends on where a path lies in its mask.
    let mut mask = Bitmap::new(area.w as u32, area.h as u32);
    let offset = |[px, py]: Point| [px - area.x as f32, py - area.y as f32];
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
                    (0, 0, area.w, area.h),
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
    let margin = (x - area.x) as usize * 4;
    for (row, mask) in mask
        .pixels
        .chunks_exact(mask.width as usize * 4)
        .skip((y - area.y) as usize)
        .take(h as usize)
        .enumerate()
    {
        check()?;
        let mask = &mask[margin..margin + w as usize * 4];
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
        Geometry::Text { .. }
        | Geometry::Redact { .. }
        | Geometry::Step { .. }
        | Geometry::Callout { .. }
        | Geometry::Spotlight { .. }
        | Geometry::Magnifier { .. }
        | Geometry::Measure { .. }
        | Geometry::Pointer { .. } => unreachable!(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::store::OBJECTS;
    use super::*;
    use mdcap_model::{geom::Rect, names::Fields, revision::Revision};
    use std::{fs, io::Write as _, path::PathBuf};

    pub(crate) fn staged_shot(label: &str) -> (PathBuf, crate::Stored, Rect, Image, Document) {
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

    pub(crate) fn initial_selection(root: &Path, stored: &crate::Stored, area: Rect, mark: String) {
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

    pub(crate) fn edited(objects: &Document, colour: [u8; 3]) -> Document {
        let mut next = objects.clone();
        next.objects[0].colour = colour;
        next
    }

    /// What a reader that opens the capture now gets.
    fn current(root: &Path, stored: &crate::Stored) -> Document {
        load(
            crate::stored_screenshot_source(root, stored)
                .unwrap()
                .entry(),
        )
        .unwrap()
    }

    fn journal_text(root: &Path) -> String {
        fs::read_to_string(root.join("journal.txt")).unwrap()
    }

    /// Replaces the last `annotated` line with one torn inside its id: the record is lost
    /// and nothing names the capture it was about.
    fn lose_last_annotated_record(root: &Path) {
        let text = journal_text(root);
        let start = text.rfind("annotated\t").unwrap();
        let end = start + text[start..].find('\n').unwrap();
        let torn = format!("{}annotated\t0000{}", &text[..start], &text[end..]);
        fs::write(root.join("journal.txt"), torn).unwrap();
    }

    fn view_only(root: &Path, stored: &crate::Stored, why: &str) {
        let source = crate::stored_screenshot_source(root, stored).unwrap();
        let error = load(source.entry()).unwrap_err().to_string();
        assert!(error.contains(why), "{error}");
        assert!(output(root, &source).is_err());
    }

    #[test]
    fn the_first_selection_cannot_replay_without_its_staged_objects() {
        let (root, stored, area, base, objects) = staged_shot("initial-object-commit");
        let mark = stage_initial(&stored, &objects).unwrap().unwrap();
        // The staged file is never replaced by a second staging.
        assert!(stage_initial(&stored, &objects).is_err());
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
    fn the_reading_rule_uses_only_the_file_the_latest_intact_record_names() {
        use mdcap_model::{ids::CaptureId, journal::Capture, journal::CaptureKind};
        let (a, b, c, x) = (
            Revision::of(b"a"),
            Revision::of(b"b"),
            Revision::of(b"c"),
            Revision::of(b"x"),
        );
        let capture = |initial: Option<Revision>, edit: Option<(Revision, Option<Revision>)>| {
            let mut capture = Capture::new(CaptureId::new(1, 0), 1, CaptureKind::Screenshot);
            if let Some(initial) = initial {
                capture.annotated = true;
                capture.extras.used = vec![format!("initial_objects={initial}")];
            }
            if let Some((current, replaces)) = edit {
                capture.annotated = true;
                capture.extras.annotated = vec![
                    format!("objects={current}"),
                    format!(
                        "replaces={}",
                        replaces.map_or("none".into(), |r| r.to_string())
                    ),
                ];
            }
            capture
        };
        let files = |initial: Option<Revision>,
                     objects: Option<Revision>,
                     pending: Option<Revision>| Sidecars {
            initial: initial.map(Seen::Is),
            objects: objects.map(Seen::Is),
            pending: pending.map(Seen::Is),
        };
        let read = |capture: &Capture, files: Sidecars| classify(capture, false, false, &files);
        let none = capture(None, None);
        let initial = capture(Some(a), None);
        let first_edit = capture(Some(a), Some((b, None)));
        let second_edit = capture(Some(a), Some((c, Some(b))));

        // No record: nothing may be there except a save that never committed.
        assert_eq!(
            read(&none, files(None, None, None)).current,
            Ok(store::Current::Empty)
        );
        assert_eq!(read(&none, files(None, Some(x), None)).strays, [OBJECTS]);
        assert_eq!(read(&none, files(Some(x), None, None)).strays, [INITIAL]);
        let uncommitted = read(&none, files(None, None, Some(x)));
        assert_eq!(uncommitted.current, Ok(store::Current::Empty));
        assert_eq!(uncommitted.pending, Pending::Uncommitted);

        // The selection's own record: only the initial file, with exactly its bytes.
        assert_eq!(
            read(&initial, files(Some(a), None, None)).current,
            Ok(store::Current::File(INITIAL, a))
        );
        assert!(read(&initial, files(Some(x), None, None)).current.is_err());
        assert!(read(&initial, files(None, None, None)).current.is_err());
        // A promoted file beside an initial-only journal state is explained by nothing,
        // whatever it holds: the record of an editor save may have been lost.
        for promoted in [b, a, x] {
            let verdict = read(&initial, files(Some(a), Some(promoted), None));
            assert_eq!(verdict.strays, [OBJECTS]);
            assert!(verdict.current.unwrap_err().contains(OBJECTS));
        }

        // An editor save: the promoted file, or the staging slot until promotion.
        assert_eq!(
            read(&first_edit, files(Some(a), Some(b), None)).current,
            Ok(store::Current::File(OBJECTS, b))
        );
        let staged = read(&first_edit, files(Some(a), None, Some(b)));
        assert_eq!(staged.current, Ok(store::Current::File(PENDING, b)));
        assert_eq!(staged.pending, Pending::Committed);
        let staged = read(&second_edit, files(Some(a), Some(b), Some(c)));
        assert_eq!(staged.current, Ok(store::Current::File(PENDING, c)));
        assert!(staged.strays.is_empty());
        // The staging slot commits nothing over a promoted file it does not replace.
        let foreign = read(&second_edit, files(Some(a), Some(x), Some(c)));
        assert_eq!(foreign.strays, [OBJECTS]);
        assert!(foreign.current.is_err());
        // An older promoted file is never used in place of the committed revision.
        let old = read(&second_edit, files(Some(a), Some(b), None));
        assert!(old.current.is_err());
        assert_eq!(old.strays, [OBJECTS]);
        assert!(
            read(&second_edit, files(Some(a), None, None))
                .current
                .is_err()
        );
        // The initial file stays explained by the selection record after edits, and only by it.
        assert_eq!(
            read(&second_edit, files(Some(x), Some(c), None)).strays,
            [INITIAL]
        );
        assert!(
            read(
                &capture(None, Some((b, None))),
                files(Some(a), Some(b), None)
            )
            .current
            .is_err()
        );

        // A save that never committed leaves the previous revision current, unless the
        // journal holds damage that may be this very save's record.
        let leftover = files(Some(a), Some(c), Some(x));
        let clean = classify(&second_edit, false, false, &leftover);
        assert_eq!(clean.current, Ok(store::Current::File(OBJECTS, c)));
        assert_eq!(clean.pending, Pending::Uncommitted);
        let damaged = classify(&second_edit, false, true, &leftover);
        assert!(damaged.current.unwrap_err().contains(PENDING));
        // The same damage casts no doubt on a folder the records explain completely.
        assert!(
            classify(&second_edit, false, true, &files(Some(a), Some(c), None))
                .current
                .is_ok()
        );
        assert!(
            classify(&second_edit, true, false, &files(Some(a), Some(c), None))
                .current
                .is_err()
        );
        // Something with the name that cannot be an annotation file explains nothing.
        let odd = Sidecars {
            objects: Some(Seen::Unverifiable),
            ..files(Some(a), None, None)
        };
        assert_eq!(read(&initial, odd).strays, [OBJECTS]);
    }

    #[test]
    fn an_editor_revision_whose_record_is_lost_never_reads_as_the_initial_one() {
        // The overlay committed A, the editor saved B and promoted it, and then the id of
        // B's journal record was damaged. Nothing names this capture as uncertain.
        let (root, stored, area, _, objects) = staged_shot("lost-edit-record");
        let mark = stage_initial(&stored, &objects).unwrap().unwrap();
        initial_selection(&root, &stored, area, mark);
        let source = crate::stored_screenshot_source(&root, &stored).unwrap();
        let second = edited(&objects, [1, 2, 3]);
        save(&root, &source, &objects, &second).unwrap();
        let promoted = fs::read(stored.directory.join(OBJECTS)).unwrap();
        assert_eq!(promoted, encode(&second));
        lose_last_annotated_record(&root);
        let entry = crate::history_entry(&root, stored.id, || Ok(()))
            .unwrap()
            .unwrap();
        assert!(!entry.annotation_uncertain && entry.stray_damage);
        view_only(&root, &stored, OBJECTS);
        // The editor cannot save over it either.
        let reopened = crate::stored_screenshot_source(&root, &stored).unwrap();
        assert!(save(&root, &reopened, &objects, &edited(&objects, [9, 9, 9])).is_err());
        // The repair drops the line. The file on disk still says what the journal cannot.
        assert!(matches!(
            crate::repair_journal(&root, &[]).unwrap(),
            crate::Repair::Repaired { dropped: 1, .. }
        ));
        view_only(&root, &stored, OBJECTS);
        assert_eq!(fs::read(stored.directory.join(OBJECTS)).unwrap(), promoted);
        assert!(!settle(&root, stored.id, &stored.directory).unwrap());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_foreign_promoted_file_is_neither_read_nor_replaced() {
        let (root, stored, area, _, objects) = staged_shot("foreign-objects");
        let mark = stage_initial(&stored, &objects).unwrap().unwrap();
        initial_selection(&root, &stored, area, mark);
        let source = crate::stored_screenshot_source(&root, &stored).unwrap();
        // A well-formed annotation file that no record of this capture ever committed.
        let foreign = encode(&edited(&objects, [7, 7, 7]));
        fs::write(stored.directory.join(OBJECTS), &foreign).unwrap();
        view_only(&root, &stored, OBJECTS);
        let before = journal_text(&root);
        assert!(save(&root, &source, &objects, &edited(&objects, [1, 2, 3])).is_err());
        assert_eq!(journal_text(&root), before);
        assert_eq!(fs::read(stored.directory.join(OBJECTS)).unwrap(), foreign);
        assert!(!stored.directory.join(PENDING).exists());
        // Without it the capture is what its records say again.
        fs::remove_file(stored.directory.join(OBJECTS)).unwrap();
        assert_eq!(load(source.entry()).unwrap(), objects);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_committed_revision_left_in_the_staging_slot_is_promoted_by_recovery() {
        let (root, stored, area, base, objects) = staged_shot("promote-pending");
        let mark = stage_initial(&stored, &objects).unwrap().unwrap();
        initial_selection(&root, &stored, area, mark);
        let source = crate::stored_screenshot_source(&root, &stored).unwrap();
        let (second, third) = (edited(&objects, [1, 2, 3]), edited(&objects, [4, 5, 6]));
        save(&root, &source, &objects, &second).unwrap();
        save(&root, &source, &second, &third).unwrap();
        let (promoted, pending) = (
            stored.directory.join(OBJECTS),
            stored.directory.join(PENDING),
        );
        assert_eq!(fs::read(&promoted).unwrap(), encode(&third));
        assert!(!pending.exists());
        // The state a crash leaves after the journal append and before the promotion.
        fs::write(&promoted, encode(&second)).unwrap();
        fs::write(&pending, encode(&third)).unwrap();
        let reopened = crate::stored_screenshot_source(&root, &stored).unwrap();
        assert_eq!(load(reopened.entry()).unwrap(), third);
        assert_eq!(
            output(&root, &reopened).unwrap().rgba,
            composite(base.clone(), &third).unwrap().rgba
        );
        // Library recovery finds the slot in use and promotes it.
        crate::recover(&root, None).unwrap();
        assert_eq!(fs::read(&promoted).unwrap(), encode(&third));
        assert!(!pending.exists());
        assert_eq!(load(reopened.entry()).unwrap(), third);
        assert!(!settle(&root, stored.id, &stored.directory).unwrap());

        // The same crash, but the promoted file is not the one the record says it replaces.
        fs::write(&promoted, encode(&objects)).unwrap();
        fs::write(&pending, encode(&third)).unwrap();
        assert!(!settle(&root, stored.id, &stored.directory).unwrap());
        assert_eq!(fs::read(&promoted).unwrap(), encode(&objects));
        assert_eq!(fs::read(&pending).unwrap(), encode(&third));
        view_only(&root, &stored, OBJECTS);
        // With the promoted file gone the pending file is installed without replacing anything.
        fs::remove_file(&promoted).unwrap();
        assert!(settle(&root, stored.id, &stored.directory).unwrap());
        assert_eq!(fs::read(&promoted).unwrap(), encode(&third));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_save_that_never_committed_is_kept_until_the_next_save_and_doubted_only_with_damage() {
        let (root, stored, area, _, objects) = staged_shot("uncommitted-pending");
        let mark = stage_initial(&stored, &objects).unwrap().unwrap();
        initial_selection(&root, &stored, area, mark);
        let source = crate::stored_screenshot_source(&root, &stored).unwrap();
        let second = edited(&objects, [1, 2, 3]);
        save(&root, &source, &objects, &second).unwrap();
        // A crash after the staging rename and before the journal append.
        let pending = stored.directory.join(PENDING);
        let lost = encode(&edited(&objects, [8, 8, 8]));
        fs::write(&pending, &lost).unwrap();
        assert_eq!(current(&root, &stored), second);
        crate::recover(&root, None).unwrap();
        assert_eq!(fs::read(&pending).unwrap(), lost);
        // A damaged line that names no capture may be this very save's record.
        let clean = journal_text(&root);
        fs::write(root.join("journal.txt"), format!("{clean}annot\n")).unwrap();
        view_only(&root, &stored, PENDING);
        assert!(save(&root, &source, &second, &objects).is_err());
        assert_eq!(fs::read(&pending).unwrap(), lost);
        // The repair keeps that doubt for this capture.
        assert!(matches!(
            crate::repair_journal(&root, &[]).unwrap(),
            crate::Repair::Repaired { dropped: 1, .. }
        ));
        assert_eq!(
            crate::stored_screenshot_source(&root, &stored)
                .unwrap()
                .output(),
            crate::Output::ViewOnly(crate::ViewOnly::AnnotationDamaged)
        );
        // With a journal that was never damaged, the next save replaces the leftover.
        fs::write(root.join("journal.txt"), clean).unwrap();
        let third = edited(&objects, [4, 5, 6]);
        save(&root, &source, &second, &third).unwrap();
        assert!(!pending.exists());
        assert_eq!(current(&root, &stored), third);
        // Something in the slot that is not an annotation document is never replaced.
        fs::write(&pending, b"not mdcap's").unwrap();
        assert!(save(&root, &source, &third, &objects).is_err());
        assert_eq!(fs::read(&pending).unwrap(), b"not mdcap's");
        assert_eq!(current(&root, &stored), third);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_save_against_another_windows_revision_is_a_conflict_and_changes_nothing() {
        let (root, stored, area, _, objects) = staged_shot("save-conflict");
        let mark = stage_initial(&stored, &objects).unwrap().unwrap();
        initial_selection(&root, &stored, area, mark);
        let source = crate::stored_screenshot_source(&root, &stored).unwrap();
        let theirs = edited(&objects, [1, 2, 3]);
        save(&root, &source, &objects, &theirs).unwrap();
        let before = journal_text(&root);
        let error = save(&root, &source, &objects, &edited(&objects, [4, 5, 6])).unwrap_err();
        assert!(is_conflict(&error), "{error}");
        assert_eq!(journal_text(&root), before);
        assert_eq!(current(&root, &stored), theirs);
        assert!(!is_conflict(&invalid("anything else")));
        // No temporary file of the refused save is left in the folder.
        let names: Vec<_> = fs::read_dir(&stored.directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert!(
            names.iter().all(|name| !name.ends_with(".tmp")),
            "{names:?}"
        );
        fs::remove_dir_all(root).unwrap();
    }

    /// Runs `body` with a hook that is called after every reading of a folder's annotation
    /// files on this thread.
    fn with_read_hook<T>(hook: impl FnMut(&Path) + 'static, body: impl FnOnce() -> T) -> T {
        store::READ_HOOK.with_borrow_mut(|slot| *slot = Some(Box::new(hook)));
        let result = body();
        store::READ_HOOK.with_borrow_mut(|slot| *slot = None);
        result
    }

    #[test]
    fn a_save_reads_and_decides_without_the_journal_lock() {
        let (root, stored, area, _, objects) = staged_shot("save-lock-scope");
        let mark = stage_initial(&stored, &objects).unwrap().unwrap();
        initial_selection(&root, &stored, area, mark);
        let source = crate::stored_screenshot_source(&root, &stored).unwrap();
        let (second, third) = (edited(&objects, [1, 2, 3]), edited(&objects, [4, 5, 6]));
        save(&root, &source, &objects, &second).unwrap();
        // An earlier save stopped after its record and before its promotion, so this save
        // also takes the promotion path.
        let (promoted, pending) = (
            stored.directory.join(OBJECTS),
            stored.directory.join(PENDING),
        );
        fs::rename(&promoted, &pending).unwrap();
        let reads = std::rc::Rc::new(std::cell::Cell::new((0, 0)));
        let saved = with_read_hook(
            {
                let (root, reads) = (root.clone(), reads.clone());
                move |_| {
                    // A second handle cannot take the journal lock while this thread holds it.
                    let locked = matches!(
                        crate::open_journal_lock(&root).unwrap().try_lock(),
                        Err(std::fs::TryLockError::WouldBlock)
                    );
                    let (all, under_lock) = reads.get();
                    reads.set((all + 1, under_lock + u32::from(locked)));
                }
            },
            || save(&root, &source, &second, &third).unwrap(),
        );
        let (all, under_lock) = reads.get();
        assert!(all > 0);
        assert_eq!(
            under_lock, 0,
            "annotation files were read under the journal lock"
        );
        assert!(saved.lock_held < std::time::Duration::from_secs(2));
        assert_eq!(current(&root, &stored), third);
        assert!(!pending.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_staging_slot_that_changes_before_the_lock_is_read_again_and_not_replaced() {
        let (root, stored, area, _, objects) = staged_shot("save-files-changed");
        let mark = stage_initial(&stored, &objects).unwrap().unwrap();
        initial_selection(&root, &stored, area, mark);
        let source = crate::stored_screenshot_source(&root, &stored).unwrap();
        let pending = stored.directory.join(PENDING);
        let before = journal_text(&root);
        // The slot is empty when the save decides; something else is there before it
        // publishes. The journal does not change, so only the files can tell.
        let result = with_read_hook(
            {
                let pending = pending.clone();
                move |_| {
                    if !pending.exists() {
                        fs::write(&pending, b"not mdcap's").unwrap();
                    }
                }
            },
            || save(&root, &source, &objects, &edited(&objects, [1, 2, 3])),
        );
        let error = result.unwrap_err().to_string();
        assert!(error.contains(PENDING), "{error}");
        assert_eq!(fs::read(&pending).unwrap(), b"not mdcap's");
        assert_eq!(journal_text(&root), before);
        assert_eq!(current(&root, &stored), objects);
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
        let (mut file, tail) = crate::journal(&root).unwrap();
        crate::append(
            &mut file,
            &tail,
            [crate::Record::Annotated {
                id: stored.id,
                annotated: true,
                extra: vec![
                    format!("objects={}", Revision::of(&bytes)),
                    "replaces=none".into(),
                ],
            }],
        )
        .unwrap();
        let source = crate::stored_screenshot_source(&root, &stored).unwrap();
        assert!(output_checked(&root, &source, Some((&base, &objects)), &|| Ok(())).is_ok());
        drop(file);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_final_outcome_goes_into_the_metadata_without_another_selection_record() {
        let (root, stored, area, base, objects) = staged_shot("delivery-metadata");
        let mark = stage_initial(&stored, &objects).unwrap().unwrap();
        initial_selection(&root, &stored, area, mark);
        let source = crate::stored_screenshot_source(&root, &stored).unwrap();
        let journal = journal_text(&root);
        crate::record_delivery(&stored, "copied", None).unwrap();
        crate::record_delivery(&stored, "copied-and-saved", Some("original.jxr")).unwrap();
        crate::record_delivery(&stored, "opened-in-editor", None).unwrap();
        let meta = fs::read_to_string(stored.directory.join("meta.txt")).unwrap();
        let values = |key: &str| -> Vec<&str> {
            meta.lines()
                .filter_map(|line| line.strip_prefix(key)?.strip_prefix('='))
                .collect()
        };
        // Each fact is there once, with its latest value; a later call that knows nothing
        // about the HDR original leaves what was recorded about it.
        assert_eq!(values("delivery"), ["opened-in-editor"]);
        assert_eq!(values("hdr_original"), ["original.jxr"]);
        assert_eq!(values("outcome"), ["confirmed-key"]);
        // The journal was not touched, and the capture is still exactly what was committed.
        assert_eq!(journal_text(&root), journal);
        assert!(crate::verify_screenshot_output(&root, &source).is_ok());
        assert!(output_checked(&root, &source, Some((&base, &objects)), &|| Ok(())).is_ok());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn discard_removes_annotation_files_and_nothing_it_cannot_recognise() {
        let (root, stored, area, _, objects) = staged_shot("discard-sidecars");
        let mark = stage_initial(&stored, &objects).unwrap().unwrap();
        initial_selection(&root, &stored, area, mark);
        let outside = stored.directory.join("handoff-unowned.png");
        fs::write(&outside, b"unowned").unwrap();
        fs::write(stored.directory.join(PENDING), b"not a document").unwrap();
        let _ = crate::discard(&root, &stored);
        assert!(!stored.directory.join(INITIAL).exists());
        assert_eq!(fs::read(&outside).unwrap(), b"unowned");
        assert_eq!(
            fs::read(stored.directory.join(PENDING)).unwrap(),
            b"not a document"
        );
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
