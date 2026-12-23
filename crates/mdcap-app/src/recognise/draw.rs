//! What is drawn over the picture: lines that were read, the selection, sensitive items,
//! code outlines, and a code's card. The editor draws the boxes with its painter; the overlay
//! blends them into its annotation layer, because each of its controls is a window.

use std::collections::HashSet;

use mdcap_draw::look::AMBER;
use mdcap_model::geom::Rect as Pixels;
use mdcap_recognize::{Mark, MarkKind, Point};
use mdshared_ui::{
    gfx::{Face, Painter, Rect},
    theme::Palette,
};

use super::{CARD_PAD, CardCommand, CardView, ROW, TITLE_ROW, whole};

/// A code's outline is the frame's colour.
const CODE: [u8; 3] = mdcap_draw::look::FRAME;
/// The edge of a sensitive piece.
const DEEP: [u8; 3] = [0xC2, 0x7A, 0];

/// A mark's colour, how strongly it fills, and whether it has an edge. Lines that were read
/// have nothing on them: the text pointer says that they can be selected.
fn look(kind: MarkKind) -> ([u8; 3], f32, bool) {
    match kind {
        MarkKind::Line => ([0; 3], 0., false),
        MarkKind::Selected => ([0x2F, 0x7B, 0xF6], 0.34, false),
        MarkKind::Sensitive => (AMBER, 0.26, true),
        MarkKind::Doubtful => (AMBER, 0.10, true),
    }
}

/// The marks and code outlines as the overlay's layer shows them, in picture pixels.
pub(crate) struct Overlaid {
    marks: Vec<(Pixels, MarkKind)>,
    codes: Vec<([Point; 4], Pixels)>,
    /// Device pixels in a logical one, which the edges are drawn by.
    scale: f32,
}

/// How far outside of what it marks an edge is, in logical pixels.
const ROOM: f32 = 3.;
/// Half a code's outline with the dark line round it.
const EDGE: f32 = 2.;
/// The corners of an edged mark.
const CORNER: f32 = 3.;

impl Overlaid {
    pub(crate) fn new(marks: &[Mark], codes: &[[Point; 4]]) -> Self {
        Self::scaled(marks, codes, 1.)
    }

    /// The same for a display of another scale than 100 %.
    pub(crate) fn scaled(marks: &[Mark], codes: &[[Point; 4]], scale: f32) -> Self {
        let room = (ROOM * scale).round();
        Self {
            scale,
            marks: marks
                .iter()
                .map(|mark| {
                    let r = whole(mark.bounds);
                    let grow = if look(mark.kind).2 { room as i32 } else { 0 };
                    let (w, h) = (r.w + 2 * grow, r.h + 2 * grow);
                    (Pixels::new(r.x - grow, r.y - grow, w, h), mark.kind)
                })
                .collect(),
            codes: codes
                .iter()
                .map(|&quad| {
                    let quad = grown(quad, room);
                    let x = quad.map(|p| p.x);
                    let y = quad.map(|p| p.y);
                    let low = |v: [f32; 4]| v.into_iter().fold(f32::MAX, f32::min) - EDGE * scale;
                    let high = |v: [f32; 4]| v.into_iter().fold(f32::MIN, f32::max) + EDGE * scale;
                    let bounds = whole(mdcap_recognize::Rect {
                        left: low(x),
                        top: low(y),
                        right: high(x),
                        bottom: high(y),
                    });
                    (quad, bounds)
                })
                .collect(),
        }
    }

    /// The part of the picture that differs between two sets of marks, or all of one set.
    pub(crate) fn changed(old: Option<&Self>, new: Option<&Self>) -> Option<Pixels> {
        let boxes = |set: Option<&Self>, other: Option<&Self>| {
            // A page can have thousands of lines, and this runs with every move of a drag.
            let kept: HashSet<_> = other.iter().flat_map(|other| &other.marks).collect();
            let keeps = |mark: &(Pixels, MarkKind)| kept.contains(mark);
            let mut area: Option<Pixels> = None;
            let mut add = |r: Pixels| area = Some(area.map_or(r, |a| a.union(r)));
            for mark in set.iter().flat_map(|set| &set.marks) {
                if !keeps(mark) {
                    add(mark.0);
                }
            }
            if other.is_none() {
                for (_, bounds) in set.iter().flat_map(|set| &set.codes) {
                    add(*bounds);
                }
            }
            area
        };
        match (boxes(old, new), boxes(new, old)) {
            (Some(a), Some(b)) => Some(a.union(b)),
            (a, b) => a.or(b),
        }
    }

    /// Blends one row into premultiplied BGRA pixels that start at `x`.
    pub(crate) fn blend(&self, y: i32, x: i32, out: &mut [u8]) {
        let pixels = out.as_chunks_mut::<4>().0;
        let end = x + pixels.len() as i32;
        let mut over = |from: i32, to: i32, colour: [u8; 3], alpha: f32| {
            let (from, to) = (from.max(x), to.min(end));
            if from < to {
                for pixel in &mut pixels[(from - x) as usize..(to - x) as usize] {
                    put(pixel, colour, alpha);
                }
            }
        };
        for &(r, kind) in &self.marks {
            if y < r.y || y >= r.bottom() {
                continue;
            }
            let (colour, alpha, edged) = look(kind);
            if !edged {
                over(r.x, r.right(), colour, alpha);
                continue;
            }
            let round = CORNER * self.scale;
            for at in r.x.max(x)..r.right().min(end) {
                let out = outside(r, round, at, y);
                let inner = (0.5 - out - self.scale).clamp(0., 1.);
                let edge = (0.5 - out).clamp(0., 1.) - inner;
                over(at, at + 1, colour, alpha * inner);
                over(at, at + 1, DEEP, edge);
            }
        }
        for (quad, bounds) in &self.codes {
            if y < bounds.y || y >= bounds.bottom() {
                continue;
            }
            for at in bounds.x.max(x)..bounds.right().min(end) {
                let centre = Point {
                    x: at as f32 + 0.5,
                    y: y as f32 + 0.5,
                };
                let near = (0..4)
                    .map(|i| distance(centre, quad[i], quad[(i + 1) % 4]))
                    .fold(f32::MAX, f32::min);
                let line = (self.scale + 0.5 - near).clamp(0., 1.);
                let dark = (EDGE * self.scale - near).clamp(0., 1.) * 0.35;
                over(at, at + 1, [0; 3], dark);
                over(at, at + 1, CODE, line);
            }
        }
    }
}

fn put(pixel: &mut [u8; 4], [r, g, b]: [u8; 3], alpha: f32) {
    for (channel, value) in pixel.iter_mut().zip([b, g, r, 255]) {
        *channel = (f32::from(*channel) * (1. - alpha) + f32::from(value) * alpha).round() as u8;
    }
}

/// How far the middle of a pixel is outside of a rounded box; less than 0 is inside.
fn outside(r: Pixels, round: f32, x: i32, y: i32) -> f32 {
    let half = |size: i32| size as f32 / 2.;
    let round = round.min(half(r.w)).min(half(r.h));
    let dx = (x as f32 + 0.5 - r.x as f32 - half(r.w)).abs() - half(r.w) + round;
    let dy = (y as f32 + 0.5 - r.y as f32 - half(r.h)).abs() - half(r.h) + round;
    dx.max(0.).hypot(dy.max(0.)) + dx.max(dy).min(0.) - round
}

/// A code's corners moved away from its middle.
fn grown(quad: [Point; 4], room: f32) -> [Point; 4] {
    let mean = |v: [f32; 4]| v.into_iter().sum::<f32>() / 4.;
    let (cx, cy) = (mean(quad.map(|p| p.x)), mean(quad.map(|p| p.y)));
    quad.map(|p| {
        let (dx, dy) = (p.x - cx, p.y - cy);
        // The sides move by `room`, so the corners by its diagonal.
        let k = room * std::f32::consts::SQRT_2 / dx.hypot(dy).max(1.);
        Point {
            x: p.x + dx * k,
            y: p.y + dy * k,
        }
    })
}

/// How far a point is from a line segment.
fn distance(p: Point, a: Point, b: Point) -> f32 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let length = dx * dx + dy * dy;
    let along = if length > 0. {
        (((p.x - a.x) * dx + (p.y - a.y) * dy) / length).clamp(0., 1.)
    } else {
        0.
    };
    (p.x - a.x - dx * along).hypot(p.y - a.y - dy * along)
}

/// Draws the marks and outlines in the editor. `place` turns picture pixels into the
/// window's. The caller clips to the canvas.
pub(crate) fn draw_marks(
    p: &mut Painter,
    marks: &[Mark],
    codes: &[[Point; 4]],
    place: impl Fn(Point) -> (f32, f32),
) {
    for mark in marks {
        let (colour, alpha, edged) = look(mark.kind);
        let (x, y) = place(Point {
            x: mark.bounds.left,
            y: mark.bounds.top,
        });
        let (right, bottom) = place(Point {
            x: mark.bounds.right,
            y: mark.bounds.bottom,
        });
        let rect = Rect::new(x, y, right - x, bottom - y);
        p.fill_a(rect, colour, alpha);
        if edged {
            p.outline(rect.inset(-1.), 1., colour);
        }
    }
    for quad in codes {
        let points = quad.map(&place);
        for i in 0..4 {
            segment(p, points[i], points[(i + 1) % 4]);
        }
    }
}

/// One side of a code's outline, as a thin four-cornered shape.
fn segment(p: &mut Painter, a: (f32, f32), b: (f32, f32)) {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length = dx.hypot(dy);
    if length <= 0. {
        return;
    }
    let (nx, ny) = (-dy / length, dx / length);
    p.polygon(
        &[
            (a.0 + nx, a.1 + ny),
            (b.0 + nx, b.1 + ny),
            (b.0 - nx, b.1 - ny),
            (a.0 - nx, a.1 - ny),
        ],
        CODE,
    );
}

/// Draws a row that is `wide` at size 12 in `w`, in smaller letters where it needs them.
fn whole_row(
    p: &mut Painter,
    face: Face,
    wide: f32,
    (x, y, w): (f32, f32, f32),
    row: &str,
    colour: [u8; 3],
) {
    let size = if wide > w { 12. * w / wide - 0.1 } else { 12. };
    p.text(face, size, x, y, row, colour, w + 20.);
}

/// Draws a card moved by `offset`, over the frame the caller drew.
pub(crate) fn draw_card(
    p: &mut Painter,
    pal: &Palette,
    view: &CardView,
    hover: Option<CardCommand>,
) {
    let (x, w) = (view.rect.x + CARD_PAD, view.rect.w - 2. * CARD_PAD);
    let mut y = view.rect.y + CARD_PAD;
    p.text(
        Face::Semibold,
        13.,
        x,
        y + TITLE_ROW / 2. - 2.,
        view.title,
        pal.text,
        w,
    );
    y += TITLE_ROW;
    for row in &view.rows {
        // A row of a link is all there or the card would not say where it leads, so a wider
        // font gets smaller letters and never an ellipsis.
        // Without a fixed-width font the row is measured as nothing and would not show.
        let wide = p.measure(Face::Mono, 12., row);
        let (face, wide) = if wide > 0. || row.trim().is_empty() {
            (Face::Mono, wide)
        } else {
            (Face::Ui, p.measure(Face::Ui, 12., row))
        };
        whole_row(p, face, wide, (x, y + ROW / 2., w), row, pal.text);
        y += ROW;
    }
    // The end of the host is what says where the link leads, so it is never cut either.
    for row in &view.host {
        let wide = p.measure(Face::Semibold, 12., row);
        whole_row(p, Face::Semibold, wide, (x, y + ROW / 2., w), row, pal.text);
        y += ROW;
    }
    for warning in &view.warnings {
        p.text(Face::Ui, 12., x, y + ROW / 2., warning, pal.warn, w);
        y += ROW;
    }
    view.strip.draw(p, pal, hover, None);
}
