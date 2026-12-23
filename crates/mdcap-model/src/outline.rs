//! A freeform selection: the stroke while it is drawn, the outline it becomes, the pixels that
//! outline keeps, and its text form in the capture's selection record.
//!
//! Points are the device pixels the pointer passed over, and the outline runs through the
//! centres of those pixels. Its inside is everything the closed line winds round, so a stroke
//! that crosses itself keeps all it went about. The arithmetic is whole numbers throughout: the
//! picture shown, the picture delivered and the picture loaded again next week are cut alike.

use std::fmt::Write as _;

use crate::geom::{Pt, Rect};

/// The most points an outline has.
pub const MAX_POINTS: usize = 1024;

/// The most pointer positions a stroke holds before it is thinned. The thinning runs on the
/// overlay's thread and its cost can grow with the square of this.
const MAX_STROKE: usize = 4096;

/// The version of the text form. A reader that does not know the version must not guess.
const VERSION: &str = "v1";

/// What the corner line of a selection record says for a selection with an outline, in place
/// of a window's rounding.
pub const ROUNDING: &str = "outline";

/// Samples on each axis of a pixel, as for a window's rounded corners.
const SAMPLES: i64 = 4;

/// The pointer positions of a stroke being drawn.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stroke(Vec<Pt>);

impl Stroke {
    /// Adds a position. A stroke that has grown past its bound is thinned to its shape first,
    /// so drawing for minutes costs no more memory than drawing for seconds.
    pub fn push(&mut self, at: Pt) {
        if self.0.last() == Some(&at) {
            return;
        }
        if self.0.len() >= MAX_STROKE {
            self.0 = simplified(&self.0, MAX_POINTS);
        }
        self.0.push(at);
    }

    /// The positions so far.
    pub fn points(&self) -> &[Pt] {
        &self.0
    }

    /// The outline the stroke closes to, or `None` when it goes round nothing, like a click or
    /// a straight line.
    pub fn close(&self) -> Option<Outline> {
        let outline = Outline {
            points: simplified(&self.0, MAX_POINTS),
        };
        (outline.points.len() >= 3 && outline.encloses()).then_some(outline)
    }
}

/// A closed line round the pixels a freeform selection keeps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outline {
    points: Vec<Pt>,
}

impl Outline {
    /// The corners of the line, in order. The last joins the first.
    pub fn points(&self) -> &[Pt] {
        &self.points
    }

    /// The smallest rectangle holding every pixel the line passes over.
    pub fn bounds(&self) -> Rect {
        let first = self.points[0];
        let (low, high) = self
            .points
            .iter()
            .fold((first, first), |(low, high), point| {
                (
                    Pt::new(low.x.min(point.x), low.y.min(point.y)),
                    Pt::new(high.x.max(point.x), high.y.max(point.y)),
                )
            });
        Rect::new(low.x, low.y, high.x - low.x + 1, high.y - low.y + 1)
    }

    /// The outline moved and stretched from its own bounds to `to`: what becomes of it when the
    /// selection it was drawn as is moved or resized.
    pub fn fitted(&self, to: Rect) -> Outline {
        let from = self.bounds();
        if from == to || to.is_empty() {
            return self.clone();
        }
        // The first and the last pixel of a side go to the first and the last of the new one.
        let axis = |value: i32, from: i32, old: i32, to: i32, new: i32| {
            let (span, room) = (i64::from(old - 1), i64::from(new - 1));
            let along = i64::from(value) - i64::from(from);
            let moved = if span == 0 {
                0
            } else {
                (along * room + span / 2) / span
            };
            to.saturating_add(moved as i32)
        };
        Outline {
            points: self
                .points
                .iter()
                .map(|p| {
                    Pt::new(
                        axis(p.x, from.x, from.w, to.x, to.w),
                        axis(p.y, from.y, from.h, to.y, to.h),
                    )
                })
                .collect(),
        }
    }

    /// Makes everything outside the line transparent in a straight RGBA crop, with the edge
    /// pixels covered as far as the line covers them.
    pub fn apply(&self, crop: Rect, rgba: &mut [u8]) {
        self.rows(crop, |y, counts| {
            let start = y * counts.len() * 4;
            let Some(row) = rgba.get_mut(start..start + counts.len() * 4) else {
                return;
            };
            for (pixel, &count) in row.as_chunks_mut::<4>().0.iter_mut().zip(counts) {
                let alpha = (u16::from(count) * 255 + 8) / 16;
                pixel[3] = ((u16::from(pixel[3]) * alpha + 127) / 255) as u8;
                if pixel[3] == 0 {
                    pixel.fill(0);
                }
            }
        });
    }

    /// Whether the line goes round at least one pixel.
    fn encloses(&self) -> bool {
        let mut any = false;
        self.rows(self.bounds(), |_, counts| {
            any = any || counts.iter().any(|&count| count >= 8);
        });
        any
    }

    /// For each row of `crop`, how many of its pixels' sixteen samples lie inside the line.
    fn rows(&self, crop: Rect, mut row: impl FnMut(usize, &[u8])) {
        if crop.is_empty() {
            return;
        }
        // In eighths of a pixel: corners lie at pixel centres (8n + 4) and samples at odd
        // offsets, so no sample row ever meets a corner.
        let centre = |v: i32| i64::from(v) * 8 + 4;
        let edges: Vec<_> = self
            .points
            .iter()
            .zip(self.points.iter().cycle().skip(1))
            .map(|(a, b)| (centre(a.x), centre(a.y), centre(b.x), centre(b.y)))
            .filter(|(_, ay, _, by)| ay != by)
            .collect();
        let first = i64::from(crop.x) * SAMPLES;
        let end = first + i64::from(crop.w) * SAMPLES;
        let mut counts = vec![0u8; crop.w as usize];
        let mut crossings: Vec<(i64, i32)> = Vec::new();
        for y in 0..crop.h {
            counts.fill(0);
            for sample in 0..SAMPLES {
                let at = (i64::from(crop.y) + i64::from(y)) * 8 + 2 * sample + 1;
                crossings.clear();
                for &(ax, ay, bx, by) in &edges {
                    if (ay < at) == (by < at) {
                        continue;
                    }
                    // The first sample at or right of the crossing: samples lie at 2k + 1.
                    let (mut run, mut rise) = ((at - ay) * (bx - ax), by - ay);
                    if rise < 0 {
                        (run, rise) = (-run, -rise);
                    }
                    let index = -((rise - (ax * rise + run)).div_euclid(2 * rise));
                    crossings.push((index, if ay < by { 1 } else { -1 }));
                }
                crossings.sort_unstable();
                let mut winding = 0;
                for pair in crossings.windows(2) {
                    winding += pair[0].1;
                    if winding != 0 {
                        let from = pair[0].0.clamp(first, end) - first;
                        let to = pair[1].0.clamp(first, end) - first;
                        cover(&mut counts, from as usize, to as usize);
                    }
                }
            }
            row(y as usize, &counts);
        }
    }

    /// The two lines of the selection record that commit the outline. The corner line says
    /// that there is one: a reader that finds only one of the two lines knows that something
    /// was lost, and an mdcap from before outlines cannot read the corner line and refuses the
    /// capture, where it would otherwise show and share what the outline leaves out.
    pub fn record_lines(&self, selection: Rect) -> [String; 2] {
        [
            format!("selection_rounding={ROUNDING}"),
            format!("selection_outline={}", self.record(selection)),
        ]
    }

    /// Reads the outline the two lines' values commit: `None` for a selection without one, and
    /// an error when only one of them is there or the outline cannot be read.
    pub fn from_record(
        rounding: Option<&str>,
        outline: Option<&str>,
        selection: Rect,
    ) -> Result<Option<Outline>, &'static str> {
        match (rounding == Some(ROUNDING), outline) {
            (false, None) => Ok(None),
            (true, Some(text)) => Outline::parse(text, selection).map(Some),
            (true, None) => Err("a freeform selection without its outline"),
            (false, Some(_)) => Err("an outline on a selection that is not freeform"),
        }
    }

    /// The text of the outline line: the version and the points, counted from the selection's
    /// corner.
    pub fn record(&self, selection: Rect) -> String {
        let mut text = String::from(VERSION);
        for point in &self.points {
            let _ = write!(
                text,
                ";{},{}",
                i64::from(point.x) - i64::from(selection.x),
                i64::from(point.y) - i64::from(selection.y)
            );
        }
        text
    }

    /// Reads the text [`Outline::record`] writes for a selection. Anything it would not have
    /// written is refused: another version, too few or too many points, or one outside the
    /// selection.
    pub fn parse(text: &str, selection: Rect) -> Result<Outline, &'static str> {
        let mut parts = text.split(';');
        if parts.next() != Some(VERSION) {
            return Err("an outline of a version this mdcap does not know");
        }
        let mut points = Vec::new();
        for part in parts {
            let place = |text: &str, room: i32| {
                text.parse::<i32>()
                    .ok()
                    .filter(|value| (0..room).contains(value))
            };
            let point = part
                .split_once(',')
                .and_then(|(x, y)| Some((place(x, selection.w)?, place(y, selection.h)?)))
                .ok_or("an outline point that is not inside the selection")?;
            if points.len() == MAX_POINTS {
                return Err("an outline with too many points");
            }
            points.push(Pt::new(selection.x + point.0, selection.y + point.1));
        }
        if points.len() < 3 {
            return Err("an outline with fewer than three points");
        }
        Ok(Outline { points })
    }
}

/// Adds the samples from `from` up to `to` to the pixels that hold them.
fn cover(counts: &mut [u8], from: usize, to: usize) {
    let per = SAMPLES as usize;
    let mut at = from;
    while at < to {
        let next = (at / per * per + per).min(to);
        counts[at / per] += (next - at) as u8;
        at = next;
    }
}

/// The corners that keep the line within about a pixel of every point, and never more than
/// `most` of them: where that is not enough the tolerance grows to a few pixels, and of a
/// scribble too dense even for that every so many-th point is taken.
fn simplified(points: &[Pt], most: usize) -> Vec<Pt> {
    let mut tolerance = 1.;
    let mut kept = corners(points, tolerance);
    while kept.len() > most && tolerance < 8. {
        tolerance *= 1.6;
        kept = corners(&kept, tolerance);
    }
    let every = kept.len().div_ceil(most).max(1);
    kept.into_iter().step_by(every).collect()
}

/// Ramer-Douglas-Peucker, with a list of open spans in place of recursion.
fn corners(points: &[Pt], tolerance: f64) -> Vec<Pt> {
    if points.len() < 3 {
        return points.to_vec();
    }
    let mut keep = vec![false; points.len()];
    keep[0] = true;
    keep[points.len() - 1] = true;
    let mut spans = vec![(0, points.len() - 1)];
    while let Some((from, to)) = spans.pop() {
        let furthest = (from + 1..to)
            .map(|i| (distance(points[i], points[from], points[to]), i))
            .max_by(|a, b| a.0.total_cmp(&b.0));
        if let Some((far, i)) = furthest.filter(|(far, _)| *far > tolerance) {
            debug_assert!(far.is_finite());
            keep[i] = true;
            spans.extend([(from, i), (i, to)]);
        }
    }
    points
        .iter()
        .zip(keep)
        .filter_map(|(point, keep)| keep.then_some(*point))
        .collect()
}

/// How far a point lies from the piece of line between two others.
fn distance(p: Pt, a: Pt, b: Pt) -> f64 {
    let of = |v: i32| f64::from(v);
    let (dx, dy) = (of(b.x) - of(a.x), of(b.y) - of(a.y));
    let (px, py) = (of(p.x) - of(a.x), of(p.y) - of(a.y));
    let length = dx * dx + dy * dy;
    let t = if length == 0. {
        0.
    } else {
        ((px * dx + py * dy) / length).clamp(0., 1.)
    };
    (px - t * dx).hypot(py - t * dy)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stroke(points: &[(i32, i32)]) -> Stroke {
        let mut stroke = Stroke::default();
        for &(x, y) in points {
            stroke.push(Pt::new(x, y));
        }
        stroke
    }

    fn outline(points: &[(i32, i32)]) -> Outline {
        stroke(points).close().unwrap()
    }

    /// The alpha of an opaque crop after the cut.
    fn alpha(outline: &Outline, crop: Rect) -> Vec<u8> {
        let mut rgba = vec![200; crop.w as usize * crop.h as usize * 4];
        for pixel in rgba.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
        outline.apply(crop, &mut rgba);
        for pixel in rgba.as_chunks::<4>().0 {
            assert_eq!(pixel[3] == 0, pixel[..3] == [0; 3]);
        }
        rgba.as_chunks::<4>().0.iter().map(|p| p[3]).collect()
    }

    #[test]
    fn a_square_keeps_its_inside_and_half_of_the_pixels_under_its_line() {
        let square = outline(&[(10, 20), (14, 20), (14, 24), (10, 24)]);
        assert_eq!(square.bounds(), Rect::new(10, 20, 5, 5));
        let got = alpha(&square, square.bounds());
        let (q, h, o) = (64, 128, 255);
        #[rustfmt::skip]
        let expected = [
            q, h, h, h, q,
            h, o, o, o, h,
            h, o, o, o, h,
            h, o, o, o, h,
            q, h, h, h, q,
        ];
        assert_eq!(got, expected);
        // A crop elsewhere sees the same pixels, and nothing outside.
        let wide = alpha(&square, Rect::new(8, 19, 9, 7));
        assert_eq!(wide[9 + 2], q);
        assert_eq!(wide[2 * 9 + 3], o);
        assert!(wide[..9].iter().all(|a| *a == 0));
        assert_eq!(wide.iter().filter(|a| **a != 0).count(), 25);
    }

    #[test]
    fn negative_coordinates_cut_like_positive_ones() {
        let near = [(3, 1), (17, 6), (9, 15)];
        let far = near.map(|(x, y)| (x - 2000, y - 1500));
        let (a, b) = (outline(&near), outline(&far));
        assert_eq!(alpha(&a, a.bounds()), alpha(&b, b.bounds()));
    }

    #[test]
    fn a_line_that_crosses_itself_keeps_everything_it_went_round() {
        // Twice round the same square: an even-odd rule would empty the middle.
        let twice = outline(&[
            (0, 0),
            (20, 0),
            (20, 20),
            (0, 20),
            (0, 1),
            (19, 1),
            (19, 19),
            (1, 19),
        ]);
        let got = alpha(&twice, twice.bounds());
        assert_eq!(got[10 * 21 + 10], 255);
        // A figure of eight keeps both loops, drawn in opposite directions.
        let eight = outline(&[(0, 0), (20, 20), (20, 0), (0, 20)]);
        let got = alpha(&eight, eight.bounds());
        assert_eq!((got[10 * 21 + 3], got[10 * 21 + 17]), (255, 255));
        assert_eq!((got[3 * 21 + 10], got[17 * 21 + 10]), (0, 0));
    }

    #[test]
    fn a_click_or_a_straight_line_goes_round_nothing() {
        assert_eq!(stroke(&[(5, 5)]).close(), None);
        assert_eq!(stroke(&[(5, 5), (5, 5), (6, 5)]).close(), None);
        assert_eq!(stroke(&[(0, 0), (50, 50), (100, 100)]).close(), None);
        assert_eq!(stroke(&[(0, 0), (100, 0), (50, 0)]).close(), None);
        assert_eq!(Stroke::default().close(), None);
    }

    #[test]
    fn an_already_transparent_pixel_stays_so_and_partial_alpha_multiplies() {
        let square = outline(&[(0, 0), (4, 0), (4, 4), (0, 4)]);
        let mut rgba = vec![100; 5 * 5 * 4];
        let middle = (2 * 5 + 2) * 4;
        rgba[middle + 3] = 0;
        square.apply(square.bounds(), &mut rgba);
        assert_eq!(rgba[middle..middle + 4], [0; 4]);
        assert_eq!(rgba[(5 + 1) * 4 + 3], 100);
        assert_eq!(rgba[4 + 3], 50);
    }

    fn circle(points: usize, radius: f64) -> Vec<(i32, i32)> {
        (0..points)
            .map(|i| {
                let angle = i as f64 / points as f64 * std::f64::consts::TAU;
                (
                    (radius + radius * angle.cos()).round() as i32,
                    (radius + radius * angle.sin()).round() as i32,
                )
            })
            .collect()
    }

    #[test]
    fn a_dense_stroke_keeps_its_shape_with_few_points() {
        let drawn = circle(3000, 300.);
        let ring = outline(&drawn);
        assert!(ring.points().len() < 200, "{}", ring.points().len());
        assert_eq!(ring.bounds(), Rect::new(0, 0, 601, 601));
        for &(x, y) in &drawn {
            let p = Pt::new(x, y);
            let near = ring
                .points()
                .iter()
                .zip(ring.points().iter().cycle().skip(1))
                .map(|(a, b)| distance(p, *a, *b))
                .fold(f64::MAX, f64::min);
            assert!(near <= 1., "{p:?} is {near} away");
        }
    }

    #[test]
    fn the_number_of_points_is_bounded_whatever_is_drawn() {
        // A sawtooth that no small tolerance can thin, longer than a stroke may be.
        let mut stroke = Stroke::default();
        for i in 0..12_000 {
            stroke.push(Pt::new(i % 3000, if i % 2 == 0 { 0 } else { 900 + i % 7 }));
            assert!(stroke.points().len() <= MAX_STROKE);
        }
        let outline = stroke.close().unwrap();
        assert!(outline.bounds().w > 2900 && outline.bounds().h > 900);
        assert!((3..=MAX_POINTS).contains(&outline.points().len()));
    }

    #[test]
    fn moving_and_stretching_carries_the_outline_along() {
        let shape = outline(&[(10, 10), (30, 10), (20, 30)]);
        let moved = shape.fitted(Rect::new(-5, 40, 21, 21));
        assert_eq!(moved.bounds(), Rect::new(-5, 40, 21, 21));
        assert_eq!(moved.points()[2], Pt::new(5, 60));
        let grown = shape.fitted(Rect::new(0, 0, 41, 61));
        assert_eq!(grown.bounds(), Rect::new(0, 0, 41, 61));
        assert_eq!(grown.points()[2], Pt::new(20, 60));
        assert_eq!(grown.fitted(shape.bounds()), shape);
        assert_eq!(shape.fitted(shape.bounds()), shape);
        let dot = shape.fitted(Rect::new(3, 3, 1, 1));
        assert_eq!(dot.bounds(), Rect::new(3, 3, 1, 1));
    }

    #[test]
    fn the_record_reads_back_for_its_selection() {
        let shape = outline(&[(-90, 7), (-60, 9), (-75, 40)]);
        let selection = shape.bounds();
        let text = shape.record(selection);
        assert_eq!(text, "v1;0,0;30,2;15,33");
        assert_eq!(Outline::parse(&text, selection), Ok(shape.clone()));

        let [rounding, line] = shape.record_lines(selection);
        assert_eq!(rounding, "selection_rounding=outline");
        let line = line.strip_prefix("selection_outline=");
        let read = |rounding, outline| Outline::from_record(rounding, outline, selection);
        assert_eq!(read(Some("outline"), line), Ok(Some(shape)));
        // Older records say "none", a window's corners, or nothing.
        for old in [None, Some("none"), Some("0,0,9,9,4")] {
            assert_eq!(read(old, None), Ok(None));
            assert!(read(old, line).is_err());
        }
        assert!(read(Some("outline"), None).is_err());
        assert!(read(Some("outline"), Some("v9;1,1")).is_err());
    }

    #[test]
    fn a_record_this_version_would_not_write_is_refused() {
        let selection = Rect::new(-10, 5, 30, 20);
        for bad in [
            "",
            "v1",
            "v1;0,0;5,5",
            "v2;0,0;9,0;9,9",
            "0,0;9,0;9,9",
            "v1;0,0;9,0;9,x",
            "v1;0,0;9,0;9",
            "v1;0,0;9,0;30,9",
            "v1;0,0;9,0;9,20",
            "v1;0,0;-1,0;9,9",
            "v1;0,0;9,0;9,9;",
        ] {
            assert!(Outline::parse(bad, selection).is_err(), "{bad:?}");
        }
        let most = format!("v1{}", ";0,0;5,0;5,5;0,5".repeat(MAX_POINTS / 4));
        assert!(Outline::parse(&most, selection).is_ok());
        assert!(Outline::parse(&format!("{most};1,1"), selection).is_err());
    }
}
