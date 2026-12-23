//! Where the tiles lie: rows of one height, by group, each tile as wide as its capture's shape
//! asks.
//!
//! No row changes height, so a short day and a full one share one rhythm. A row that lies close
//! to the width is filled by widening or narrowing its tiles alike; the cut of the picture
//! changes with it, the picture is never stretched.

use std::ops::Range;

/// How far a row's tiles may be widened or narrowed to fill the width.
pub const FILL: f32 = 0.06;
/// The shapes a tile may have, width over height; a capture outside them is cut to them.
pub const SHAPES: (f32, f32) = (0.8, 2.2);

/// The measures of a grid, in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Measures {
    /// The width the rows fill.
    pub width: f32,
    /// A tile's picture is this high.
    pub tile: f32,
    /// Between two tiles of a row.
    pub gap: f32,
    /// Between one row's pictures and the next: the two lines and some air.
    pub under: f32,
    /// A group's heading.
    pub heading: f32,
    /// After a group.
    pub after: f32,
    /// Above the first group.
    pub top: f32,
    /// A caption reaches this far under its picture; a press there is on the tile.
    pub caption: f32,
}

/// One tile's picture, in the grid's own coordinates: y grows from the top of all its content.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Tile {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Clone, Debug, PartialEq)]
struct Row {
    y: f32,
    tiles: Range<usize>,
}

/// A group's place: its heading at `y`, its tiles down to `end`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Section {
    pub y: f32,
    pub end: f32,
}

/// A way for the keyboard to move through the grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    Left,
    Right,
    Up,
    Down,
    /// This many rows up or down.
    Page(i32),
    Home,
    End,
}

/// The placed grid. Making it costs one pass over the list; asking it costs a binary search.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rows {
    tiles: Vec<Tile>,
    rows: Vec<Row>,
    sections: Vec<Section>,
    height: f32,
    caption: f32,
}

/// The part of a picture a tile shows, in the picture's pixels: `(x, y, w, h)`. A tall picture
/// keeps its top, a wide one its middle.
pub fn cut(width: u32, height: u32, aspect: f32) -> (u32, u32, u32, u32) {
    let (w, h) = (width as f32, height as f32);
    if width == 0 || height == 0 || !aspect.is_finite() || aspect <= 0.0 {
        return (0, 0, width, height);
    }
    if w / h > aspect {
        let part = ((h * aspect).round() as u32).clamp(1, width);
        ((width - part) / 2, 0, part, height)
    } else {
        let part = ((w / aspect).round() as u32).clamp(1, height);
        (0, 0, width, part)
    }
}

impl Rows {
    /// Places tiles of these shapes. With `groups`, which cover the list in order, each group
    /// gets a heading and starts a row; without them the list is one flow.
    pub fn new(aspects: &[f32], groups: Option<&[Range<usize>]>, m: &Measures) -> Rows {
        let mut out = Rows {
            tiles: Vec::with_capacity(aspects.len()),
            caption: m.caption,
            ..Rows::default()
        };
        let mut y = m.top;
        match groups {
            Some(groups) => {
                for group in groups {
                    let from = y;
                    y = out.justify(aspects, group.clone(), y + m.heading, m) + m.after;
                    out.sections.push(Section { y: from, end: y });
                }
            }
            None => y = out.justify(aspects, 0..aspects.len(), y, m),
        }
        out.height = if aspects.is_empty() { 0.0 } else { y };
        out
    }

    /// Lays `items` out from `y` and returns the y after the last row. Tiles go in a row until
    /// the next does not fit. One more is taken when narrowing the row for it is the smaller
    /// change. A row within [`FILL`] of the width is filled; any other, and the last one when it
    /// is short, stays left-aligned at natural widths.
    fn justify(&mut self, aspects: &[f32], items: Range<usize>, mut y: f32, m: &Measures) -> f32 {
        let width = m.width.max(1.0);
        let natural = |i: usize| {
            let aspect = if aspects[i].is_finite() {
                aspects[i]
            } else {
                1.0
            };
            (aspect.clamp(SHAPES.0, SHAPES.1) * m.tile)
                .round()
                .min(width)
        };
        let gaps = |n: usize| (n.max(1) - 1) as f32 * m.gap;
        let mut k = items.start;
        while k < items.end {
            let (mut n, mut sum) = (0, 0.0);
            while k + n < items.end {
                let next = natural(k + n);
                if n > 0 && sum + next + gaps(n + 1) > width {
                    break;
                }
                sum += next;
                n += 1;
            }
            if k + n < items.end {
                let more = sum + natural(k + n);
                let over = (more + gaps(n + 1)) / width - 1.0;
                let under = 1.0 - (sum + gaps(n)) / width;
                if over <= FILL && over < under {
                    sum = more;
                    n += 1;
                }
            }
            let last = k + n == items.end;
            let used = sum + gaps(n);
            let scale = if (used / width - 1.0).abs() <= FILL && !(last && used < width) {
                (width - gaps(n)) / sum
            } else {
                1.0
            };
            let mut x = 0.0;
            for j in 0..n {
                let w = if scale != 1.0 && j + 1 == n {
                    (width - x).round()
                } else {
                    (natural(k + j) * scale).round()
                };
                self.tiles.push(Tile {
                    x,
                    y: y.round(),
                    w,
                    h: m.tile,
                });
                x += w + m.gap;
            }
            self.rows.push(Row {
                y: y.round(),
                tiles: k..k + n,
            });
            y += m.tile + m.under;
            k += n;
        }
        y
    }

    pub fn len(&self) -> usize {
        self.tiles.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tiles.is_empty()
    }

    /// The height of all the content.
    pub fn height(&self) -> f32 {
        self.height
    }

    pub fn tile(&self, i: usize) -> Option<Tile> {
        self.tiles.get(i).copied()
    }

    /// The tiles any part of which, with its caption, lies between two heights.
    pub fn visible(&self, top: f32, bottom: f32) -> Range<usize> {
        let first = self.rows.partition_point(|row| self.row_end(row) <= top);
        let last = self.rows.partition_point(|row| row.y < bottom).max(first);
        if first == last {
            return 0..0;
        }
        self.rows[first].tiles.start..self.rows[last - 1].tiles.end
    }

    fn row_end(&self, row: &Row) -> f32 {
        row.y + self.tiles.get(row.tiles.start).map_or(0.0, |t| t.h) + self.caption
    }

    /// The headings between two heights, by group.
    pub fn sections(&self, top: f32, bottom: f32) -> impl Iterator<Item = (usize, Section)> + '_ {
        let first = self.sections.partition_point(|s| s.end <= top);
        self.sections[first..]
            .iter()
            .take_while(move |s| s.y < bottom)
            .enumerate()
            .map(move |(k, s)| (first + k, *s))
    }

    /// The tile at a point, its caption included.
    pub fn at(&self, x: f32, y: f32) -> Option<usize> {
        let row = self.rows.partition_point(|row| row.y <= y).checked_sub(1)?;
        let row = &self.rows[row];
        if y >= self.row_end(row) {
            return None;
        }
        row.tiles
            .clone()
            .find(|&i| x >= self.tiles[i].x && x < self.tiles[i].x + self.tiles[i].w)
    }

    /// The tiles a rubber band between two corners touches, pictures and captions.
    pub fn band(&self, a: (f32, f32), b: (f32, f32)) -> Vec<usize> {
        let (x0, x1) = (a.0.min(b.0), a.0.max(b.0));
        let (y0, y1) = (a.1.min(b.1), a.1.max(b.1));
        self.visible(y0, y1.max(y0 + 0.01))
            .filter(|&i| {
                let t = self.tiles[i];
                t.x < x1.max(x0 + 0.01) && t.x + t.w > x0
            })
            .collect()
    }

    fn row_of(&self, i: usize) -> usize {
        self.rows.partition_point(|row| row.tiles.end <= i)
    }

    /// Where a key goes from tile `from`, or from nowhere (the first tile). `goal` is the
    /// middle the keyboard is keeping to: going down through a narrow tile and on does not
    /// drift sideways. A sideways move forgets it.
    pub fn step(&self, from: Option<usize>, to: Move, goal: &mut Option<f32>) -> Option<usize> {
        let last = self.tiles.len().checked_sub(1)?;
        let Some(from) = from.filter(|&i| i <= last) else {
            *goal = None;
            return Some(if to == Move::End { last } else { 0 });
        };
        let by = match to {
            Move::Left | Move::Right | Move::Home | Move::End => {
                *goal = None;
                return Some(match to {
                    Move::Left => from.saturating_sub(1),
                    Move::Right => (from + 1).min(last),
                    Move::Home => 0,
                    _ => last,
                });
            }
            Move::Up => -1,
            Move::Down => 1,
            Move::Page(rows) => rows,
        };
        let row = self.row_of(from);
        let next = row
            .saturating_add_signed(by as isize)
            .min(self.rows.len() - 1);
        if next == row {
            return Some(from);
        }
        let middle = |i: usize| self.tiles[i].x + self.tiles[i].w / 2.0;
        let want = *goal.get_or_insert_with(|| middle(from));
        let off = |i: usize| {
            let t = self.tiles[i];
            // Inside a tile counts as on it, however far its middle is.
            (t.x - want).max(want - t.x - t.w).max(0.0)
        };
        self.rows[next]
            .tiles
            .clone()
            .min_by(|&a, &b| off(a).total_cmp(&off(b)))
    }

    /// The offset that brings tile `i` into a view `view` high now at `scroll`, with `head`
    /// kept free above it for a sticky heading. It moves as little as it can; the first row
    /// shows its heading too.
    pub fn reveal(&self, i: usize, scroll: f32, view: f32, head: f32) -> f32 {
        let Some(t) = self.tile(i) else { return scroll };
        let end = t.y + t.h + self.caption;
        let max = (self.height - view).max(0.0);
        let to = if t.y - head < scroll {
            if self.row_of(i) == 0 { 0.0 } else { t.y - head }
        } else if end > scroll + view {
            // In a view lower than a tile its top counts.
            (end - view).min(t.y - head)
        } else {
            scroll
        };
        to.clamp(0.0, max)
    }

    /// How many rows a view this high holds, at least one: a page of the keyboard.
    pub fn page(&self, view: f32, m: &Measures) -> i32 {
        ((view / (m.tile + m.under)).floor() as i32).max(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: Measures = Measures {
        width: 860.0,
        tile: 132.0,
        gap: 12.0,
        under: 48.0,
        heading: 36.0,
        after: 8.0,
        top: 4.0,
        caption: 40.0,
    };

    fn rows_of(rows: &Rows) -> Vec<Vec<Tile>> {
        rows.rows
            .iter()
            .map(|r| rows.tiles[r.tiles.clone()].to_vec())
            .collect()
    }

    #[test]
    fn every_tile_has_the_rows_height_and_a_width_within_six_percent_of_its_shape() {
        let shapes = [1.77, 1.58, 1.78, 0.76, 1.6, 1.57, 3.55, 0.27, 2.8, 1.33];
        let aspects: Vec<f32> = (0..500).map(|i| shapes[(i * 7 + i / 3) % 10]).collect();
        for width in [400.0, 528.0, 860.0, 1010.0, 1470.0] {
            let m = Measures { width, ..M };
            let rows = Rows::new(&aspects, None, &m);
            assert_eq!(rows.len(), aspects.len());
            for (i, t) in rows.tiles.iter().enumerate() {
                let natural = aspects[i].clamp(SHAPES.0, SHAPES.1) * m.tile;
                assert_eq!(t.h, m.tile);
                // Whole pixels cost at most one on each side of the rounding.
                assert!((t.w - natural).abs() <= natural * FILL + 4.0, "{t:?}");
                assert!(t.x + t.w <= width + 0.5, "{t:?} in {width}");
            }
            for row in rows_of(&rows) {
                for pair in row.windows(2) {
                    assert_eq!(pair[1].x, pair[0].x + pair[0].w + m.gap);
                }
            }
        }
    }

    #[test]
    fn a_nearly_full_row_is_filled_and_a_short_last_row_keeps_its_widths() {
        // Four of 211 with gaps are 880: over by 2.3 %, so narrowed to fill.
        let rows = Rows::new(&[1.6; 6], None, &M);
        let rows = rows_of(&rows);
        assert_eq!(rows[0].len(), 4);
        assert_eq!(rows[0][3].x + rows[0][3].w, M.width);
        assert_eq!(rows[1].len(), 2);
        assert_eq!(rows[1][0].w, (1.6f32 * 132.0).round());
    }

    #[test]
    fn a_tile_wider_than_the_grid_is_held_to_it() {
        let m = Measures { width: 200.0, ..M };
        let rows = Rows::new(&[3.0, f32::NAN], None, &m);
        assert_eq!(rows.tile(0).unwrap().w, 200.0);
        assert_eq!(rows.tile(1).unwrap().w, 132.0);
    }

    #[test]
    fn groups_start_rows_of_their_own_under_headings() {
        let rows = Rows::new(&[1.0; 5], Some(&[0..2, 2..5]), &M);
        assert_eq!(rows.tile(0).unwrap().y, 40.0);
        let sections: Vec<_> = rows.sections(0.0, 1e6).collect();
        assert_eq!(sections[1].1.y, 4.0 + 36.0 + 180.0 + 8.0);
        assert_eq!(rows.tile(2).unwrap().y, sections[1].1.y + 36.0);
        assert_eq!(rows.height(), sections[1].1.end);
        // Only the second is in view here.
        assert_eq!(rows.sections(230.0, 240.0).next().unwrap().0, 1);
    }

    #[test]
    fn only_the_rows_in_view_are_named_however_long_the_list_is() {
        let rows = Rows::new(&vec![1.6; 50_000], None, &M);
        assert_eq!(rows.rows.len(), 12_500);
        let shown = rows.visible(500_000.0, 500_700.0);
        assert!(shown.len() <= 20, "{shown:?}");
        for i in shown.clone() {
            let t = rows.tile(i).unwrap();
            assert!(t.y < 500_700.0 && t.y + t.h + M.caption > 500_000.0);
        }
        let before = rows.tile(shown.start - 1).unwrap();
        assert!(before.y + before.h + M.caption <= 500_000.0);
        assert_eq!(rows.visible(1e9, 2e9), 0..0);
        assert_eq!(Rows::default().visible(0.0, 100.0), 0..0);
    }

    #[test]
    fn a_point_finds_the_tile_and_its_caption_but_not_the_gaps() {
        let rows = Rows::new(&[1.6; 6], None, &M);
        let t = rows.tile(1).unwrap();
        assert_eq!(rows.at(t.x + 1.0, t.y + 1.0), Some(1));
        assert_eq!(rows.at(t.x + 1.0, t.y + t.h + 39.0), Some(1));
        assert_eq!(rows.at(t.x + 1.0, t.y + t.h + 41.0), None);
        assert_eq!(rows.at(t.x - 6.0, t.y + 1.0), None);
        assert_eq!(rows.at(1.0, 0.0), None);
        // Between two tiles there is nothing, whichever way the band was drawn.
        assert!(rows.band((t.x - 6.0, 0.0), (t.x - 2.0, 100.0)).is_empty());
        assert_eq!(rows.band((500.0, 100.0), (0.0, 50.0)), [0, 1, 2]);
    }

    #[test]
    fn arrows_follow_the_rows_and_keep_to_their_column() {
        // Rows of 3 and 4 and 1.
        let aspects = [2.0, 2.0, 2.0, 1.55, 1.55, 1.55, 1.55, 1.0];
        let rows = Rows::new(&aspects, None, &M);
        assert_eq!(
            rows_of(&rows).iter().map(Vec::len).collect::<Vec<_>>(),
            [3, 4, 1]
        );
        let mut goal = None;
        assert_eq!(rows.step(None, Move::Down, &mut goal), Some(0));
        assert_eq!(rows.step(Some(2), Move::Down, &mut goal), Some(6));
        // Through the short last row and back up to where it came from.
        assert_eq!(rows.step(Some(6), Move::Down, &mut goal), Some(7));
        assert_eq!(rows.step(Some(7), Move::Up, &mut goal), Some(6));
        assert_eq!(rows.step(Some(6), Move::Up, &mut goal), Some(2));
        assert_eq!(rows.step(Some(2), Move::Up, &mut goal), Some(2));
        assert_eq!(rows.step(Some(2), Move::Right, &mut goal), Some(3));
        assert_eq!(goal, None);
        assert_eq!(rows.step(Some(0), Move::Left, &mut goal), Some(0));
        assert_eq!(rows.step(Some(0), Move::End, &mut goal), Some(7));
        assert_eq!(rows.step(Some(0), Move::Page(5), &mut goal), Some(7));
        assert_eq!(Rows::default().step(None, Move::Home, &mut goal), None);
    }

    #[test]
    fn revealing_moves_as_little_as_it_can() {
        let rows = Rows::new(&[1.6; 40], Some(&[0..20, 20..40]), &M);
        // Already in view.
        assert_eq!(rows.reveal(0, 0.0, 600.0, 36.0), 0.0);
        // The first row shows its heading too.
        assert_eq!(rows.reveal(2, 300.0, 600.0, 36.0), 0.0);
        let t = rows.tile(16).unwrap();
        let down = rows.reveal(16, 0.0, 600.0, 36.0);
        assert_eq!(down, t.y + t.h + 40.0 - 600.0);
        assert_eq!(
            rows.reveal(8, 1000.0, 600.0, 36.0),
            rows.tile(8).unwrap().y - 36.0
        );
        // A view lower than a tile shows the tile's top.
        assert_eq!(rows.reveal(16, 0.0, 120.0, 36.0), t.y - 36.0);
    }

    #[test]
    fn a_picture_is_cut_from_its_top_when_tall_and_its_middle_when_wide() {
        assert_eq!(cut(800, 2960, 0.8), (0, 0, 800, 1000));
        assert_eq!(cut(5120, 1440, 2.0), (1120, 0, 2880, 1440));
        assert_eq!(cut(100, 100, 1.0), (0, 0, 100, 100));
        assert_eq!(cut(0, 5, 1.0), (0, 0, 0, 5));
        assert_eq!(cut(3, 3000, 2.0), (0, 0, 3, 2));
    }
}
