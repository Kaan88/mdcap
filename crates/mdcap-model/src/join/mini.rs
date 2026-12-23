//! A small picture of the page, for the strip that shows it growing.

use super::Joiner;
use crate::scroll::strip_from;
use std::ops::Range;

/// The page at a fixed small width. It grows with the page and never holds its pixels.
pub struct Mini {
    width: usize,
    /// The page's width, by which its rows are scaled as well.
    page: usize,
    /// XRGB rows. The last may stand for fewer of the page's rows than the others.
    pixels: Vec<u32>,
}

/// The part of the small picture a strip shows, copied from it, so that it can be drawn while
/// the page goes on growing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub width: usize,
    /// XRGB rows from the first one shown.
    pub pixels: Vec<u32>,
    /// Where the region is in them, first row and height. It may begin above them.
    pub place: (i64, i64),
}

impl Mini {
    /// A picture `width` pixels wide of a page `page` pixels wide. It is never wider than the
    /// page itself.
    pub fn new(width: usize, page: usize) -> Self {
        let page = page.max(1);
        Self {
            width: width.clamp(1, page),
            page,
            pixels: Vec::new(),
        }
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn rows(&self) -> usize {
        self.pixels.len() / self.width
    }

    /// The rows, from the top.
    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }

    /// Where a row of the page is in this picture.
    pub fn at(&self, row: i64) -> i64 {
        row * self.width as i64 / self.page as i64
    }

    /// What a strip of `room` rows shows while the region shows these rows of the page. The
    /// place is followed, and with `end`, while it is not known, the page's end.
    pub fn part(&self, room: usize, region: Range<i64>, end: bool) -> Part {
        let first = self.at(region.start);
        let high = self.at(region.end) - first;
        let rows = self.rows() as i64;
        let focus = if end { rows } else { first + high / 2 };
        let from = strip_from(rows, room as i64, focus);
        let start = from as usize * self.width;
        let stop = (start + room * self.width).min(self.pixels.len());
        Part {
            width: self.width,
            pixels: self.pixels[start..stop].to_vec(),
            place: (first - from, high),
        }
    }

    /// Takes over what the last picture changed in the page.
    pub fn update(&mut self, page: &Joiner) {
        let changed = page.changed();
        if changed.is_empty() {
            return;
        }
        let source = |y: usize| y * self.page / self.width;
        let first = changed.start * self.width / self.page;
        let last = (page.rows() * self.width).div_ceil(self.page);
        self.pixels.truncate(first * self.width);
        // A line whose rows are partly gone cannot be drawn again. It keeps the rest.
        let mut sums = vec![[0u32; 3]; self.width];
        for y in first..last {
            sums.fill([0; 3]);
            let rows = source(y)..source(y + 1).max(source(y) + 1).min(page.rows());
            // Four rows of a line are enough to look right.
            let step = rows.len().div_ceil(4).max(1);
            let mut lines = 0;
            for row in rows.step_by(step).filter_map(|row| page.row(row)) {
                lines += 1;
                for (x, sum) in sums.iter_mut().enumerate() {
                    let from = x * self.page / self.width;
                    let to = ((x + 1) * self.page / self.width).max(from + 1);
                    let step = (to - from).div_ceil(4).max(1);
                    let mut parts = [0u32; 3];
                    let mut count = 0;
                    for &pixel in row[from..to].iter().step_by(step) {
                        let [b, g, r, _] = pixel.to_le_bytes();
                        for (part, value) in parts.iter_mut().zip([b, g, r]) {
                            *part += u32::from(value);
                        }
                        count += 1;
                    }
                    for (sum, part) in sum.iter_mut().zip(parts) {
                        *sum += part / count;
                    }
                }
            }
            let lines = lines.max(1);
            self.pixels.extend(sums.iter().map(|sum| {
                let [b, g, r] = sum.map(|v| (v / lines) as u8);
                u32::from_le_bytes([b, g, r, 0])
            }));
        }
    }
}
