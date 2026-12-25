//! Finding the place of a picture in the page joined so far.

use super::Joiner;
use std::cmp::Reverse;

/// The tiles a picture is compared in.
const TILE_W: usize = 16;
const TILE_H: usize = 8;
/// How far two brightnesses may be apart and still be the same.
const NEAR: u8 = 12;
/// How far they are apart when one thing took the place of another. A row under the pointer
/// that is shaded changes by less.
const OTHER: u8 = 48;
/// How many pixels of a tile may differ before the tile does.
const SPOTS: u8 = 2;
/// The least range of brightness in a tile that shows something.
const INK: u8 = 16;
/// How far two entries of a print may be apart.
const PRINT_NEAR: u8 = 10;
/// What each pixel of a tile's row counts in its mark.
const MARKS: [u16; TILE_W] = {
    let mut marks = [0; TILE_W];
    let mut i = 0;
    while i < TILE_W {
        marks[i] = 40_503u16.wrapping_mul(2 * i as u16 + 1) | 1;
        i += 1;
    }
    marks
};
/// The least number of tiles, and of rows of tiles, that must fit to place a picture.
const EVIDENCE: usize = 12;
const EVIDENCE_ROWS: usize = 4;
/// The most tiles a spot is high and wide, as a clock, a badge or a small moving picture is.
const SPOT: usize = 6;
/// In how many rows of tiles all must be the same to the pixel for a clock among them to be a
/// clock. In fewer it may be the number of another row, or the price of another card.
const CLEAR: usize = 16;
/// How far a row that is shaded because the pointer is over it is from the same row without.
const SHADE: i16 = 48;
/// How many rows past a shaded one its edge lies, and how many may lie in a shaded row without
/// showing it.
const SHADE_EDGE: usize = 3;
/// The most lines from side to side that the edges of such rows leave.
const RULED: usize = 6;
/// The most rows that the letters of a line of text are high.
const LETTERS: usize = 16;
/// The most tiles that may be painted over by what came where nothing was: less than a title.
const FEW: usize = 4;
/// In how many columns something must fit.
const WIDE: usize = 2;
/// The least height of a picture that loads late.
const PICTURE: usize = 32;
/// The least number of rows a picture must share with the page.
const OVERLAP: usize = 32;
/// How many rows of a picture are looked up first, by their prints.
const PROBES: usize = 96;
/// What the share of columns that do not fit is counted in. It is fine enough for one column of
/// a wide region, which may be all that tells two rows apart.
const PARTS: usize = 1_000_000;
/// How many columns are looked up with all of them, after a few have ruled out most places.
const ROUGH: usize = 120_000;
/// How many tiles more are taken not to be the same to the pixel, so that a few rows that all
/// are do not go before a whole picture in which a line is drawn over some.
const MORE: usize = 4;
/// How many places are compared by the marks of all their rows.
const WHOLE: usize = 64;
/// How many places are looked at pixel by pixel.
const TRIED: usize = 16;

/// The size of the pictures, and of what is compared of them.
#[derive(Clone, Copy, Debug)]
pub(super) struct Shape {
    pub width: usize,
    pub height: usize,
    /// Tile columns. The right edge, where a scroll bar moves its own way, is left out.
    pub columns: usize,
    /// Tile rows.
    lines: usize,
}

impl Shape {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            columns: (width - (width / 16).min(32)) / TILE_W,
            lines: height / TILE_H,
        }
    }

    fn row(self, luma: &[u8], y: usize) -> &[u8] {
        &luma[y * self.width..][..self.columns * TILE_W]
    }
}

/// A picture's brightness and its prints.
#[derive(Default)]
pub(super) struct Frame {
    pub luma: Vec<u8>,
    /// The print of each row: the mean brightness of each tile column, softened with the rows
    /// beside it.
    pub print: Vec<u8>,
    /// For each of them what the pixels show there: see [`mark_of`].
    pub mark: Vec<u8>,
}

impl Frame {
    pub fn read(shape: Shape, picture: &[u32]) -> Self {
        let luma: Vec<u8> = picture
            .iter()
            .map(|&p| {
                let [b, g, r, _] = p.to_le_bytes();
                // It fits 16 bits, which twice as many are worked on at a time.
                ((u16::from(r) * 77 + u16::from(g) * 150 + u16::from(b) * 29) >> 8) as u8
            })
            .collect();
        let mut means = Vec::with_capacity(shape.height * shape.columns);
        let mut mark = Vec::with_capacity(shape.height * shape.columns);
        for y in 0..shape.height {
            let row = shape.row(&luma, y).as_chunks::<TILE_W>().0;
            mark.extend(row.iter().map(mark_of));
            means.extend(row.iter().map(|tile| {
                let sum: u32 = tile.iter().map(|&v| u32::from(v)).sum();
                (sum / TILE_W as u32) as u8
            }));
        }
        let mut print = Vec::with_capacity(means.len());
        for y in 0..shape.height {
            let row = |y: usize| &means[y * shape.columns..][..shape.columns];
            let (up, own, down) = (
                row(y.saturating_sub(1)),
                row(y),
                row((y + 1).min(shape.height - 1)),
            );
            print.extend(up.iter().zip(own).zip(down).map(|((&a, &b), &c)| {
                ((u16::from(a) + 2 * u16::from(b) + u16::from(c)) / 4) as u8
            }));
        }
        Self { luma, print, mark }
    }
}

/// A byte that is another one when a row of a tile shows something else, and none when it shows
/// nothing. It is made of which pixels are paper and which are ink, so a row that is shaded has
/// the marks it had before.
fn mark_of(tile: &Lanes) -> u8 {
    let (mut low, mut high) = (255, 0);
    for &v in tile {
        low = v.min(low);
        high = v.max(high);
    }
    let middle = low + (high - low) / 2;
    let mut sum = 0u16;
    for i in 0..TILE_W {
        sum = sum.wrapping_add(u16::from(tile[i] > middle).wrapping_mul(MARKS[i]));
    }
    let mark = ((sum >> 8) as u8).max(1);
    if high - low > INK { mark } else { 0 }
}

/// What stayed where it was between two pictures of the region.
pub(super) struct Stillness {
    /// For each tile, whether it changed.
    moved: Vec<bool>,
    /// For each tile, whether it shows something and stayed.
    stayed: Vec<bool>,
    /// For each tile, whether something it showed was replaced.
    replaced: Vec<bool>,
    columns: usize,
    /// Rows at the top that stayed, and the same up to the last of them that shows something.
    pub head: usize,
    pub head_ink: usize,
    /// Rows at the bottom that stayed.
    pub foot: usize,
    /// Of the page between the bars: rows of tiles that show something, and those of them that
    /// stayed whole.
    ink_lines: usize,
    whole_lines: usize,
    /// Tiles of the later picture that show something.
    ink: usize,
    spots: Spots,
    /// Tiles that showed something else before.
    other_ink: usize,
    /// What changed was empty before, and next to nothing that was shown there went.
    filled_in: bool,
    /// Of what was shown above and below what changed, as much is still there as went. Where
    /// all of it went, the rest that stayed is a side column and says nothing.
    beside_stayed: bool,
}

/// Whether a tile shows something else than before in most of the rows in which it shows
/// something. Above and below a picture that came, the rows are as they were.
fn is_other_ink(now: &Frame, before: &Frame, columns: usize, line: usize, column: usize) -> bool {
    let (mut other, mut same) = (0, 0);
    for y in line * TILE_H..(line + 1) * TILE_H {
        let [now, before] = [now, before].map(|frame| frame.mark[y * columns + column]);
        if now > 0 && before > 0 {
            other += u32::from(now != before);
            same += u32::from(now == before);
        }
    }
    other > 0 && other >= same
}

/// How much of a row of tiles changed where it stands.
#[derive(Clone, Copy, Default)]
struct Change {
    changed: usize,
    /// The row shows something, in either picture.
    shown: bool,
    /// Tiles that show something now.
    now: usize,
    /// Tiles that showed something before, and those of them that changed.
    before: usize,
    painted_over: usize,
    /// Those that show something else now, and nothing of what they showed.
    other_ink: usize,
    /// The first and the last tile in which one thing took the place of another.
    other: Option<(usize, usize)>,
}

impl Stillness {
    /// `bars` are the rows of the header and the footer that are known by now. They stay
    /// wherever the page goes, so they are no sign that it stayed.
    pub fn between(shape: Shape, now: &Frame, before: &Frame, bars: [usize; 2]) -> Self {
        let columns = shape.columns;
        let mut moved = Vec::with_capacity(shape.lines * columns);
        let mut stayed = Vec::with_capacity(shape.lines * columns);
        let mut replaced = Vec::with_capacity(shape.lines * columns);
        let mut lines = Vec::with_capacity(shape.lines);
        let mut tiles = vec![Tile::default(); columns];
        for line in 0..shape.lines {
            tiles.fill(Tile::default());
            for y in line * TILE_H..(line + 1) * TILE_H {
                let (a, b) = (shape.row(&now.luma, y), shape.row(&before.luma, y));
                for ((tile, a), b) in tiles
                    .iter_mut()
                    .zip(a.as_chunks::<TILE_W>().0)
                    .zip(b.as_chunks::<TILE_W>().0)
                {
                    tile.add(a, b);
                }
            }
            let mut change = Change::default();
            for (column, sum) in tiles.iter().map(Tile::sum).enumerate() {
                if sum.far {
                    let (first, _) = change.other.unwrap_or((column, column));
                    change.other = Some((first, column));
                }
                change.shown |= sum.shows[0] || sum.shows[1];
                change.changed += usize::from(sum.differs);
                change.before += usize::from(sum.shows[1]);
                change.painted_over += usize::from(sum.differs && sum.shows[1]);
                change.now += usize::from(sum.shows[0]);
                moved.push(sum.differs);
                stayed.push(!sum.differs && sum.shows[1]);
                replaced.push(sum.differs && sum.shows[1]);
            }
            // What came where nothing was may lie over the ends of a line of text at its sides.
            let changed = &moved[line * columns..];
            let first = changed.iter().position(|&moved| moved).unwrap_or(0);
            let last = changed.iter().rposition(|&moved| moved).unwrap_or(0);
            change.other_ink = (first + 1..last)
                .filter(|&column| replaced[line * columns + column])
                .filter(|&column| is_other_ink(now, before, columns, line, column))
                .count();
            lines.push(change);
        }
        let [top, bottom] = bars.map(|rows| rows / TILE_H);
        let body = &lines[top..shape.lines - bottom.min(shape.lines - top)];
        let shown = || body.iter().filter(|line| line.shown);
        let run = |lines: &mut dyn Iterator<Item = &Change>| {
            let (mut all, mut to_ink, mut changed) = (0, 0, 0);
            for line in lines {
                // One tile in a line may change by itself without the line moving, but where one
                // does in line after line these are rows of a table that differ in a number.
                changed += line.changed;
                if line.changed > 1 + columns / 32
                    || changed > SPOT / 2 + columns / 32
                    || (all + 1) * TILE_H > shape.height / 2
                {
                    break;
                }
                all += 1;
                if line.shown {
                    to_ink = all;
                }
            }
            // Empty lines alone are no header.
            if to_ink == 0 { (0, 0) } else { (all, to_ink) }
        };
        let (head, head_ink) = run(&mut lines.iter());
        let (foot, _) = run(&mut lines.iter().rev());
        let beside_stayed = {
            let rows = top * columns..(top + body.len()) * columns;
            let changed = |column: &usize| {
                let column = moved[rows.clone()].iter().skip(*column).step_by(columns);
                column.into_iter().any(|&moved| moved)
            };
            let across = (0..columns).find(changed).unwrap_or(0)
                ..(0..columns).rfind(changed).map_or(0, |last| last + 1);
            let count = |tiles: &[bool]| {
                (tiles[rows.clone()].chunks(columns))
                    .flat_map(|line| &line[across.clone()])
                    .filter(|&&tile| tile)
                    .count()
            };
            count(&replaced) <= count(&stayed).max(2)
        };
        Self {
            moved,
            stayed,
            replaced,
            columns,
            head: head * TILE_H,
            head_ink: head_ink * TILE_H,
            // With the line above it, which may hold the first rows of it.
            foot: if foot == 0 {
                0
            } else {
                (foot + 1) * TILE_H + shape.height % TILE_H
            },
            ink_lines: shown().count(),
            whole_lines: shown().filter(|line| line.changed == 0).count(),
            ink: body.iter().map(|line| line.now).sum(),
            spots: spots(body),
            other_ink: body.iter().map(|line| line.other_ink).sum(),
            filled_in: filled_in(body),
            beside_stayed,
        }
    }

    fn line(&self, line: usize) -> &[bool] {
        &self.moved[line * self.columns..][..self.columns]
    }

    /// The line of tiles right under a header or right above a footer, which holds the bar's
    /// last rows as well as the page's.
    fn at_bar(&self, line: usize) -> bool {
        let lines = self.moved.len() / self.columns;
        (self.head > 0 && line == self.head / TILE_H)
            || (self.foot > 0 && line == lines - self.foot / TILE_H)
    }

    /// Enough of the region stayed where it was to say that it did not move.
    pub fn in_place(&self) -> bool {
        enough_lines(self.whole_lines, self.ink_lines) && !self.blank()
    }

    /// The region did not move, and what changed in it is hardly anything, or a picture that
    /// came where nothing was. Rows of a table put beside other rows of it do not look like
    /// that, and neither do cards of which each has its own title.
    pub fn same_page(&self) -> bool {
        self.in_place()
            && self.beside_stayed
            && (mostly_whole(self.whole_lines, self.ink_lines)
                && self.spots.count <= 2
                && self.spots.small
                && self.other_ink <= WIDE
                || self.filled_in && self.spots.or_pictures)
    }

    /// All that changed is one small spot, as a clock or a badge is.
    pub fn small_piece(&self) -> bool {
        self.one_piece() && self.spots.small
    }

    /// All that changed lies in one piece, and most of the region stayed: a moving picture may
    /// be there. Whether it is one shows when it goes on moving.
    pub fn one_piece(&self) -> bool {
        self.in_place() && mostly_whole(self.whole_lines, self.ink_lines) && self.spots.count <= 1
    }

    /// Too little is shown to tell anything by it.
    pub fn blank(&self) -> bool {
        self.ink < EVIDENCE
    }
}

/// Whether enough of the rows of tiles fit as a whole. Rows of a table that differ in one cell
/// do not, wherever they are put beside each other; one picture that changed beside text that
/// did not leaves enough.
fn enough_lines(whole: usize, all: usize) -> bool {
    whole > 0 && whole * 100 >= all * 35
}

/// Whether so many of the rows of tiles fit as a whole that they are the same rows. In a table
/// whose rows differ in nothing but a number, the lines with the numbers are half of them or
/// more. The wider the region, the less such a number is of all that is compared.
fn mostly_whole(whole: usize, all: usize) -> bool {
    whole * 10 >= all * 7
}

/// Where one thing took the place of another.
#[derive(Clone, Copy)]
struct Spots {
    /// In how many places above each other.
    count: usize,
    /// Each of them is a small spot.
    small: bool,
    /// Each of them is that or as high as a picture. A line of text is neither.
    or_pictures: bool,
}

fn spots(lines: &[Change]) -> Spots {
    let mut spots: Vec<(usize, usize, usize, usize)> = Vec::new();
    for (line, (left, right)) in lines
        .iter()
        .enumerate()
        .filter_map(|(line, change)| Some((line, change.other?)))
    {
        match spots.last_mut() {
            Some((_, last, l, r)) if line - *last <= 2 => {
                (*last, *l, *r) = (line, left.min(*l), right.max(*r));
            }
            _ => spots.push((line, line, left, right)),
        }
    }
    let small = |&(first, last, left, right): &(usize, usize, usize, usize)| {
        (last - first).max(right - left) < SPOT
    };
    Spots {
        count: spots.len(),
        small: spots.iter().all(small),
        or_pictures: spots
            .iter()
            .all(|spot| small(spot) || (spot.1 + 1 - spot.0) * TILE_H >= PICTURE),
    }
}

/// Whether nearly all that changed was empty before, and most of what was shown is still there.
fn filled_in(lines: &[Change]) -> bool {
    let sum = |of: fn(&Change) -> usize| lines.iter().map(of).sum::<usize>();
    let painted_over = sum(|line| line.painted_over);
    painted_over * 4 <= sum(|line| line.changed)
        && painted_over * 2 <= sum(|line| line.before)
        && sum(|line| line.other_ink) <= WIDE
}

/// One value for each pixel column of a tile. What a tile comes to is summed up column by
/// column over its rows and only then across, which lets the compiler use vectors throughout.
type Lanes = [u8; TILE_W];

/// Two tiles laid over each other.
#[derive(Clone, Copy)]
struct Tile {
    low: [Lanes; 2],
    high: [Lanes; 2],
    /// Pixels that differ, and those of them that no shade and no part of a pixel's move
    /// explains.
    off: Lanes,
    far: Lanes,
    /// Pixels that are not the same.
    apart: Lanes,
}

/// What two tiles come to.
#[derive(Clone, Copy, Default)]
struct Sum {
    differs: bool,
    far: bool,
    /// Only when laid with the rows beside: whether a single pixel is not the same.
    apart: bool,
    /// Whether the first and the second show something.
    shows: [bool; 2],
}

impl Default for Tile {
    fn default() -> Self {
        Self {
            low: [[255; TILE_W]; 2],
            high: [[0; TILE_W]; 2],
            off: [0; TILE_W],
            far: [0; TILE_W],
            apart: [0; TILE_W],
        }
    }
}

impl Tile {
    #[inline]
    fn range(&mut self, a: &Lanes, b: &Lanes) {
        for i in 0..TILE_W {
            self.low[0][i] = self.low[0][i].min(a[i]);
            self.high[0][i] = self.high[0][i].max(a[i]);
            self.low[1][i] = self.low[1][i].min(b[i]);
            self.high[1][i] = self.high[1][i].max(b[i]);
        }
    }

    /// Adds a row of two pictures of the same place.
    #[inline]
    fn add(&mut self, a: &Lanes, b: &Lanes) {
        self.range(a, b);
        for i in 0..TILE_W {
            let past = a[i].abs_diff(b[i]);
            self.off[i] += u8::from(past > NEAR);
            self.far[i] += u8::from(past > OTHER);
        }
    }

    /// Adds a row of a picture and the row of the page it is laid over, each with the rows
    /// beside it, where either may lie part of a row off. A pixel differs when it is outside
    /// the range of the three it is laid over, either way round. A thin line or gap that
    /// falls between two rows loses up to half of its contrast and no more: past that the two
    /// are not the same line.
    #[inline]
    fn add_near(&mut self, own: [&Lanes; 3], page: [&Lanes; 3]) {
        self.range(own[1], page[1]);
        for i in 0..TILE_W {
            let own_low = own[0][i].min(own[1][i]).min(own[2][i]);
            let own_high = own[0][i].max(own[1][i]).max(own[2][i]);
            let page_low = page[0][i].min(page[1][i]).min(page[2][i]);
            let page_high = page[0][i].max(page[1][i]).max(page[2][i]);
            let (a, b) = (own[1][i], page[1][i]);
            let past = a
                .saturating_sub(page_high)
                .max(page_low.saturating_sub(a))
                .max(b.saturating_sub(own_high))
                .max(own_low.saturating_sub(b));
            let half = (own_high.max(page_high) - own_low.min(page_low)) / 2;
            self.off[i] += u8::from(past > NEAR);
            self.far[i] += u8::from(past > half.saturating_add(NEAR));
            self.apart[i] += u8::from(a.abs_diff(b) > NEAR);
        }
    }

    /// The same for a row of which one of the two is shaded by `shade`. Paper takes the whole of
    /// it and ink next to nothing, so what is between the two is the same thing.
    fn add_shaded(&mut self, own: [&Lanes; 3], page: [&Lanes; 3], shade: i16) {
        let (up, down) = (shade.max(0) as u8, (-shade).max(0) as u8);
        let mut plain = *own[1];
        for i in 0..TILE_W {
            let (a, b) = (own[1][i], page[1][i]);
            let within = |a: u8, low: u8, high: u8| {
                (a.saturating_sub(high.saturating_add(up)))
                    .max(low.saturating_sub(down).saturating_sub(a))
            };
            let low = page[0][i].min(b).min(page[2][i]);
            let high = page[0][i].max(b).max(page[2][i]);
            let own_low = own[0][i].min(a).min(own[2][i]);
            let own_high = own[0][i].max(a).max(own[2][i]);
            let past = within(a, low, high).max(
                (b.saturating_sub(own_high.saturating_add(down)))
                    .max(own_low.saturating_sub(up).saturating_sub(b)),
            );
            let half = (own_high.max(high) - own_low.min(low)) / 2;
            self.off[i] += u8::from(past > NEAR);
            self.far[i] += u8::from(past > half.saturating_add(NEAR));
            if within(a, b, b) > NEAR {
                self.apart[i] += 1;
            } else {
                plain[i] = b;
            }
        }
        self.range(&plain, page[1]);
    }

    fn sum(&self) -> Sum {
        let total = |lanes: &Lanes| lanes.iter().sum::<u8>() > SPOTS;
        let shows = |i: usize| {
            let low = self.low[i].iter().fold(255, |a: u8, &b| a.min(b));
            let high = self.high[i].iter().fold(0, |a: u8, &b| a.max(b));
            high.saturating_sub(low) > INK
        };
        Sum {
            differs: total(&self.off),
            far: total(&self.far),
            apart: self.apart.iter().any(|&n| n > 0),
            shows: [shows(0), shows(1)],
        }
    }
}

/// How well a picture fits at one place. Only tiles that moved and show something count.
#[derive(Clone, Copy, Debug, Default)]
struct Fit {
    top: i64,
    /// It lies on the page to the pixel, but for what is counted here.
    exact: bool,
    good: usize,
    bad: usize,
    /// Of the bad ones, those where the page shows something else, not nothing.
    against: usize,
    /// Rows of tiles with something to compare, and those without a tile against.
    lines: usize,
    whole: usize,
    /// The tiles that show something where the page shows nothing, but for one spot and for
    /// those of a picture: one that loaded late is some lines high. A line of text that is not
    /// in the page is not.
    lines_new: usize,
    /// More than one column fits. The last digit of a number comes again every ten rows.
    wide: bool,
    /// The most tiles against in one column or in one row. The numbers of a table's rows are
    /// below each other, and those of a row of cards beside; what is off by the rounding of a
    /// pixel is anywhere.
    in_line: usize,
    /// The tiles against, as first and last line and column.
    spot: Option<[usize; 4]>,
    /// It does not fit, whatever else is counted here: more was off than there is room for, or
    /// its rows are shaded in turn, the page's and its own.
    refused: bool,
    /// Tiles at the sides of shaded rows that do not fit, and are not looked at.
    excused: usize,
}

impl Fit {
    fn all(self) -> usize {
        self.good + self.bad
    }

    /// The pictures show the same thing where both show something, but for one small spot. A
    /// line of a log that differs in a digit, or a card with another title, is not the same
    /// thing: what differs there is spread over the lines, or is more than a spot. How much that
    /// is does not depend on how much else is shown: beside the columns of a wide region a title
    /// is next to nothing.
    fn same(self) -> bool {
        let all = self.all();
        if self.exact {
            // To the pixel all else is there, and what is not is a caret or a clock.
            return self.is_shown()
                && mostly_whole(self.whole, self.lines)
                && (self.against <= 1
                    || self.against <= FEW
                        && self.whole >= CLEAR
                        && self.spot.is_some_and(|[top, bottom, left, right]| {
                            bottom - top < 3 && right - left < 3
                        }));
        }
        self.is_shown()
            && mostly_whole(self.whole, self.lines)
            && (self.against <= 1
                || self.against <= 1 + (all / 50).min(SPOT) && self.in_line <= 3
                || self.against <= 1 + all / 20
                    && self.spot.is_some_and(|[top, bottom, left, right]| {
                        let (high, wide) = (bottom + 1 - top, right + 1 - left);
                        high.max(wide) <= SPOT && high * wide * 10 <= all
                    }))
    }

    /// What is looked at is most of what there is. Of rows that are shaded in turn it is not.
    fn is_shown(self) -> bool {
        !self.refused && self.excused * 4 <= self.good
    }

    /// `shared` is how much of the picture lies on the page, in percent. The less that is, the
    /// less may be new in it.
    fn accepted(self, shared: usize) -> bool {
        let new = self.bad - self.against;
        let (good, whole) = if shared < 50 {
            (2 * EVIDENCE, EVIDENCE_ROWS + 1)
        } else {
            (EVIDENCE, EVIDENCE_ROWS)
        };
        self.good >= good
            && self.whole >= whole
            && (self.wide || self.exact)
            && self.same()
            && self.lines_new <= 1 + (self.all() / 50).min(SPOT)
            && new
                <= if shared < 50 {
                    self.good / 2
                } else {
                    2 * self.good
                }
    }

    /// Whether this one, which fits less well, fits so much less well that it is no rival.
    fn worse_than(self, best: Self) -> bool {
        if best.exact {
            // Nothing was off by rounding there, so what is off here is another thing.
            return self.bad > best.bad + 1;
        }
        let all = self.all();
        let expected = best.bad * all / best.all().max(1);
        self.bad > expected + 3.max((all / 100).min(SPOT)).max(expected / 2)
    }
}

/// Rows of brightness a picture is laid over: `rows` rows, of which the first is row `base`.
#[derive(Clone, Copy)]
struct Sheet<'a> {
    luma: &'a [u8],
    base: usize,
    rows: usize,
}

impl<'a> Sheet<'a> {
    /// A row and the two beside it. Text that moved by part of a pixel lies between them.
    fn beside(self, shape: Shape, y: usize) -> [&'a [u8]; 3] {
        let y = y - self.base;
        [y.max(1) - 1, y, (y + 1).min(self.rows - 1)].map(|y| shape.row(self.luma, y))
    }

    /// Where the lines of tiles of a picture at `top` begin that lie on it, and before both the
    /// picture's row `last` and the sheet's row `end`; every `step`th of them. The last eight
    /// rows are always among them: what tells one card from another may be just there.
    fn lines(
        self,
        shape: Shape,
        top: i64,
        (last, end): (usize, usize),
        step: usize,
    ) -> impl Iterator<Item = usize> + use<> {
        let end = end.min(self.base + self.rows) as i64;
        let first = usize::try_from(self.base as i64 - top).unwrap_or(0);
        let last = usize::try_from(end - top)
            .unwrap_or(0)
            .min(last)
            .min(shape.lines * TILE_H);
        let tail = last
            .checked_sub(TILE_H)
            .filter(|&tail| tail >= first && tail % TILE_H != 0);
        (first.div_ceil(TILE_H) * TILE_H..(last + 1).saturating_sub(TILE_H))
            .step_by(step * TILE_H)
            .chain(tail)
    }
}

/// What changes by itself, learned while the region did not move.
#[derive(Default)]
pub(super) struct Restless {
    /// For each tile of the region a count that rises when it changes and falls when not.
    region: Vec<u8>,
    /// For each row and tile column of the page, whether it was seen to change.
    page: Vec<bool>,
}

impl Restless {
    /// The page has this many rows now. What was seen to move in it goes on moving, also where
    /// its rows were taken anew.
    pub fn grow(&mut self, shape: Shape, rows: usize) {
        self.page.resize(rows * shape.columns, false);
    }

    /// The region stood at `top`, and these tiles changed.
    pub fn learn(&mut self, shape: Shape, still: &Stillness, top: i64) {
        self.region.resize(still.moved.len(), 0);
        for (i, count) in self.region.iter_mut().enumerate() {
            if !still.replaced[i] {
                *count = count.saturating_sub(1);
                continue;
            }
            *count = (*count + 2).min(8);
            let (line, column) = (i / shape.columns, i % shape.columns);
            for y in (line * TILE_H..(line + 1) * TILE_H)
                .filter_map(|y| usize::try_from(top + y as i64).ok())
            {
                if let Some(cell) = self.page.get_mut(y * shape.columns + column) {
                    *cell = true;
                }
            }
        }
    }

    fn region(&self, tile: usize) -> bool {
        self.region.get(tile).is_some_and(|&count| count >= 2)
    }
}

/// How well the prints and marks of a picture fit at a place, best first: how much of what it
/// shows is not the same to the pixel and how much it shows there, then how many columns of the
/// prints are off, and by how much.
type Rate = ((usize, Reverse<usize>), usize, u32);

/// The first part of a [`Rate`].
fn share(off: usize, shown: usize) -> (usize, Reverse<usize>) {
    ((off + MORE) * PARTS / (shown + MORE), Reverse(shown))
}

/// A row of prints with the two beside it.
struct Beside<'a> {
    up: &'a [u8],
    own: &'a [u8],
    down: &'a [u8],
}

impl<'a> Beside<'a> {
    fn of(print: &'a [u8], columns: usize, y: usize) -> Self {
        let row = |y: usize| &print[y * columns..][..columns];
        Self {
            up: row(y.max(1) - 1),
            own: row(y),
            down: row((y + 1).min(print.len() / columns - 1)),
        }
    }

    fn range(&self, i: usize) -> (u8, u8) {
        let (a, b, c) = (self.up[i], self.own[i], self.down[i]);
        (a.min(b).min(c), a.max(b).max(c))
    }
}

pub(super) enum Found {
    /// The page's row at the picture's top, and whether it lies there to the pixel.
    At(i64, bool),
    Unsure,
    Nowhere,
}

/// A row of a picture by which its place is looked up, and the tile columns that count.
struct Probe {
    row: usize,
    /// What each column of the page's row may be. A row that moved by half a pixel lies half
    /// way to the next one, so the edge of a line of text is given more room than its middle.
    low: Vec<u8>,
    high: Vec<u8>,
    print: Vec<u8>,
    mark: Vec<u8>,
    counts: Vec<u8>,
    all: usize,
    /// The columns of those that show something in this row, and how many they are.
    ink: Vec<u8>,
    inked: usize,
}

impl Probe {
    /// In how many columns a row's print does not fit.
    fn off(&self, print: &[u8]) -> usize {
        // Summed in lanes, as the tiles are: every place is asked this many times.
        let mut lanes = [0u8; TILE_W];
        for (((low, high), counts), own) in (self.low.as_chunks::<TILE_W>().0.iter())
            .zip(self.high.as_chunks::<TILE_W>().0)
            .zip(self.counts.as_chunks::<TILE_W>().0)
            .zip(print.as_chunks::<TILE_W>().0)
        {
            for i in 0..TILE_W {
                lanes[i] += u8::from((own[i] < low[i]) | (own[i] > high[i])) & counts[i];
            }
        }
        let whole = print.len() / TILE_W * TILE_W;
        let rest: usize = (whole..print.len())
            .map(|i| {
                usize::from((print[i] < self.low[i]) | (print[i] > self.high[i]))
                    * usize::from(self.counts[i])
            })
            .sum();
        rest + lanes.iter().map(|&n| usize::from(n)).sum::<usize>()
    }

    /// In how many of the columns that show something a row is not the same to the pixel.
    fn other(&self, mark: &[u8]) -> usize {
        let mut lanes = [0u8; TILE_W];
        let (own, own_rest) = self.mark.as_chunks::<TILE_W>();
        let (page, page_rest) = mark.as_chunks::<TILE_W>();
        let (ink, ink_rest) = self.ink.as_chunks::<TILE_W>();
        for ((own, page), ink) in own.iter().zip(page).zip(ink) {
            for i in 0..TILE_W {
                lanes[i] += u8::from(own[i] != page[i]) & ink[i];
            }
        }
        let rest = (own_rest.iter().zip(page_rest).zip(ink_rest))
            .map(|((own, page), &ink)| usize::from(own != page) * usize::from(ink))
            .sum::<usize>();
        rest + lanes.iter().map(|&n| usize::from(n)).sum::<usize>()
    }

    /// How far a row's print is from this one's.
    fn distance(&self, print: &[u8]) -> u32 {
        self.print
            .iter()
            .zip(print)
            .zip(&self.counts)
            .map(|((&a, &b), &count)| u32::from(a.abs_diff(b)) * u32::from(count))
            .sum()
    }
}

/// Picks the row that shows most from each of `most` equal parts of `rows`. Unless `exact`, they
/// also fit rows that moved by part of a pixel.
fn probes(
    shape: Shape,
    frame: &Frame,
    still: &Stillness,
    rows: std::ops::Range<usize>,
    most: usize,
    exact: bool,
) -> Vec<Probe> {
    let print = |y: usize| &frame.print[y * shape.columns..][..shape.columns];
    let part = rows.len().div_ceil(most).max(1);
    rows.clone()
        .step_by(part)
        .filter_map(|start| {
            let (shown, row) = (start.max(1)..(start + part).min(rows.end))
                .filter(|y| y / TILE_H < shape.lines)
                .map(|y| {
                    let moved = still.line(y / TILE_H);
                    let shown: u32 = print(y)
                        .iter()
                        .zip(print(y - 1))
                        .zip(moved)
                        .filter(|(_, moved)| **moved)
                        .map(|((&a, &b), _)| u32::from(a.abs_diff(b)))
                        .sum();
                    (shown, y)
                })
                .max_by_key(|&(shown, y)| (shown, Reverse(y)))?;
            (shown >= 8).then(|| {
                let counts: Vec<u8> = still.line(row / TILE_H).iter().map(|&m| m.into()).collect();
                let room = |column: usize| {
                    let own = print(row)[column];
                    let next = print((row + 1).min(shape.height - 1))[column];
                    let step = own.abs_diff(print(row - 1)[column]).max(own.abs_diff(next));
                    PRINT_NEAR.saturating_add(if exact { 0 } else { step / 2 })
                };
                let limit = |of: fn(u8, u8) -> u8| {
                    (print(row).iter().enumerate())
                        .map(|(column, &own)| of(own, room(column)))
                        .collect()
                };
                let mark = &frame.mark[row * shape.columns..][..shape.columns];
                let ink: Vec<u8> = (mark.iter().zip(&counts))
                    .map(|(&mark, &count)| count * u8::from(mark > 0))
                    .collect();
                Probe {
                    inked: ink.iter().map(|&i| usize::from(i)).sum(),
                    ink,
                    row,
                    print: print(row).to_vec(),
                    mark: mark.to_vec(),
                    low: limit(u8::saturating_sub),
                    high: limit(u8::saturating_add),
                    all: counts.iter().map(|&c| usize::from(c)).sum(),
                    counts,
                }
            })
        })
        .collect()
}

impl Joiner {
    /// The place of a picture near the page's end, checked pixel by pixel.
    pub(super) fn locate(&self, frame: &Frame, still: &Stillness, foot: usize) -> Found {
        let height = self.shape.height as i64;
        let least = OVERLAP as i64;
        let first = self.base as i64 - (height - least);
        let last = (self.rows - foot) as i64 - least;
        match self.locate_in(
            first..=last,
            frame,
            still,
            foot,
            self.to_pixel == Some(true),
        ) {
            // The page may stop between two pixels now and then. That is looked for only near
            // the last place: with room for rounding, other rows look alike as well.
            Found::Nowhere if self.to_pixel == Some(true) && !self.strayed => {
                let first = first.max(self.top - height / 2);
                let last = last.min(self.top + height / 2);
                match self.locate_in(first..=last, frame, still, foot, false) {
                    Found::At(top, _) => Found::At(top, false),
                    _ => Found::Nowhere,
                }
            }
            found => found,
        }
    }

    fn locate_in(
        &self,
        places: std::ops::RangeInclusive<i64>,
        frame: &Frame,
        still: &Stillness,
        foot: usize,
        strict: bool,
    ) -> Found {
        let shape = self.shape;
        let height = shape.height as i64;
        let end = self.rows - foot;
        let probes = probes(shape, frame, still, 0..shape.height, PROBES, false);
        let page = self.sheet();
        // The bars are the same wherever the page is, so they are no part that is shared.
        let bars = [
            if self.first_head > 0 {
                self.head
            } else {
                still.head_ink
            },
            foot,
        ]
        .map(|rows| rows as i64);
        let body = (height - bars[0] - bars[1]).max(1);
        let mut fits: Vec<Fit> = Vec::new();
        // Places that share too little to be taken, and may be the right ones all the same.
        let mut small: Vec<Fit> = Vec::new();
        let mut first = None;
        let percent = if strict { 0 } else { 65 };
        let likely = self.likely(
            (frame, still, &probes),
            places,
            self.base..end,
            percent,
            3,
            3,
        );
        for ((_, off, _), top) in likely {
            // With so much less of its print right it cannot rival one that fits.
            if first.is_some_and(|first| off > first + PARTS * 3 / 10) && !strict {
                break;
            }
            // Between two rows the print may be nearer to the wrong one of them.
            let near = [top, top - 1, top + 1];
            let tried = if off < PARTS * 3 / 10 && !strict {
                &near[..]
            } else {
                &near[..1]
            };
            let mut found: Option<Fit> = None;
            let mut aligned = false;
            for &top in tried {
                let counts = |start: usize, column: usize| self.counts(still, top, start, column);
                let lines = page.lines(shape, top, (shape.height, end), 1);
                let fit = fit(
                    shape,
                    (&frame.luma, top),
                    page,
                    lines,
                    strict.then_some(FEW),
                    counts,
                    |y| self.shade(frame, y, page, &self.mark, top + y as i64),
                );
                let first = top.max(self.base as i64);
                let shared = ((end as i64).min(top + height - bars[1]) - first.max(top + bars[0]))
                    * 100
                    / body;
                let shared = shared.max(0);
                // Once lost, it is not found again by some lines at the page's end, and that
                // the user is back above its start is not said by a few lines either.
                let enough = if self.strayed {
                    shared >= 75
                } else {
                    shared >= 50 || top == first
                };
                let accepted = fit.accepted(shared as usize).then_some(fit);
                let accepted = accepted.filter(|fit| self.is_borne_out(fit, frame, still, foot));
                if !enough || accepted.is_none() {
                    let is_rival = |fit: &Fit| {
                        fit.same()
                            && fit.lines_new <= 1
                            && self.is_borne_out(fit, frame, still, foot)
                    };
                    small.extend(Some(fit).filter(is_rival));
                    continue;
                }
                aligned |= fit.exact;
                found = found.or(accepted);
                if fit.exact && accepted.is_some() {
                    found = accepted;
                    break;
                }
            }
            // Where it lies on the page to the pixel, what is off is another number. A row
            // further up or down that would pass for rounding.
            let found = found.filter(|fit| fit.exact || !aligned);
            if let Some(fit) = found {
                first.get_or_insert(off);
                fits.push(fit);
            }
        }
        let Some(&best) = fits.iter().min_by(|a, b| {
            (a.bad * b.all())
                .cmp(&(b.bad * a.all()))
                .then(b.good.cmp(&a.good))
        }) else {
            return Found::Nowhere;
        };
        if fits
            .iter()
            .chain(small.iter().filter(|fit| fit.good * 2 >= best.good))
            .any(|fit| {
                // A few lines that fit as well are no rival of a whole picture.
                fit.top.abs_diff(best.top) > 2 && !fit.worse_than(best) && fit.good * 4 >= best.good
            })
        {
            return Found::Unsure;
        }
        // Half a pixel can make the neighbour look as good: take the nearest of the three.
        let near = i64::from(!best.exact);
        let top = (best.top - near..=best.top + near)
            .min_by_key(|&top| {
                // A shaded row is as far off at each of them, but only in brightness.
                let (off, shown) = self.marks_off(frame, still, top, self.base..end);
                let off = if off * 4 <= shown {
                    off * PARTS / shown.max(1)
                } else {
                    PARTS
                };
                (
                    off,
                    self.distance(frame, still, top, end),
                    top.abs_diff(best.top),
                )
            })
            .unwrap_or(best.top);
        let shared = (end as i64 - top).min(height) as usize;
        if top + height > self.rows as i64
            && top != self.top
            && (self.repeats(frame, still, top, end, best)
                || shared < shape.height / 2 && self.fits_shorter(frame, still, top, end, best))
        {
            return Found::Unsure;
        }
        Found::At(top, best.exact)
    }

    /// The places whose prints fit, best first: at most `percent` of the columns differ, or with
    /// none, only where the picture lies on the page to the pixel but for a few things, and
    /// no two are within `apart` rows of each other. Rows of the page outside `rows` are not
    /// compared, and `least` of the probes must be on them.
    fn likely(
        &self,
        (frame, still, probes): (&Frame, &Stillness, &[Probe]),
        places: std::ops::RangeInclusive<i64>,
        rows: std::ops::Range<usize>,
        percent: usize,
        apart: u64,
        least: usize,
    ) -> Vec<(Rate, i64)> {
        let columns = self.shape.columns;
        // The probes lie in order, so those on the page's rows are a run of them.
        let on_page = |top: i64| {
            let before = |end: usize| probes.partition_point(|p| top + (p.row as i64) < end as i64);
            &probes[before(rows.start)..before(rows.end)]
        };
        let row = |top: i64, probe: &Probe| {
            &self.print[(top + probe.row as i64) as usize * columns..][..columns]
        };
        let off = |top: i64, probe: &Probe| probe.off(row(top, probe));
        // How much of what the picture shows is not on the page to the pixel, when that much is
        // that it may lie there. What lies there to the pixel goes before what is only like it:
        // the prints of a 6 and an 8 are the same. A row of which next to nothing is the same is
        // left out: it changed. Between two pixels it is the prints that tell, unless next to nothing is off.
        let few = if percent == 0 { 4 } else { 20 };
        let to_pixel = |top: i64, probes: &mut dyn Iterator<Item = &Probe>, least: usize| {
            let (mut other, mut shown, mut rows, mut same) = (0, 0, 0, 0);
            for probe in probes.filter(|probe| probe.inked > 0) {
                let at = (top + probe.row as i64) as usize * columns;
                let off = probe.other(&self.mark[at..][..columns]);
                rows += 1;
                if off * 4 < probe.inked * 3 {
                    same += 1;
                    other += off;
                    shown += probe.inked;
                }
            }
            let fits = same * 3 >= rows && same >= 2 && shown >= least && other * few <= shown;
            fits.then_some((other, shown))
        };
        let wide = columns.div_ceil(64);
        // A few of them, from all over the picture, rule out most places.
        let mut rough: Vec<((usize, Reverse<usize>), i64)> = Vec::new();
        for top in places {
            let inside = on_page(top);
            if inside.is_empty() || inside.len() < least.min(probes.len()) {
                continue;
            }
            let (mut few, mut few_off) = (0, 0);
            let step = if inside.len() < 16 { 1 } else { 5 };
            for probe in inside.iter().step_by(step) {
                few += probe.all;
                if percent > 0 {
                    few_off += off(top, probe);
                }
            }
            if few == 0 {
                continue;
            }
            if let Some(other) = to_pixel(top, &mut inside.iter().step_by(step.min(wide)), 1) {
                rough.push(((other.0 * PARTS / other.1, Reverse(other.1)), top));
            } else if percent > 0 && few_off * 100 <= few * (percent + 10) {
                rough.push(((few_off * PARTS / few, Reverse(0)), top));
            }
        }
        let most = ROUGH / columns;
        if rough.len() > most {
            rough.select_nth_unstable(most);
            rough.truncate(most);
            rough.sort_unstable_by_key(|&(_, top)| top);
        }
        let sum_off = |top: i64, most: usize| {
            let mut sum = 0;
            for probe in on_page(top) {
                sum += off(top, probe);
                if sum > most {
                    return None;
                }
            }
            Some(sum)
        };
        let all_of = |top: i64| on_page(top).iter().map(|probe| probe.all).sum::<usize>();
        let mut found: Vec<(Rate, i64)> = Vec::new();
        for (_, top) in rough {
            let inside = on_page(top);
            let rate = if let Some((other, shown)) = to_pixel(top, &mut inside.iter(), SPOT) {
                (share(other, shown), 0, 0)
            } else if percent > 0 {
                let all = all_of(top);
                let Some(sum) = sum_off(top, all * percent / 100) else {
                    continue;
                };
                // The same number of columns fits a row or two beside the right place as well.
                let far: u32 = (inside.iter())
                    .map(|probe| probe.distance(row(top, probe)))
                    .sum();
                let off = sum * PARTS / all;
                ((PARTS, Reverse(0)), off, far * 100 / all as u32)
            } else {
                continue;
            };
            match found.last_mut() {
                Some(last) if last.1.abs_diff(top) < apart => {
                    if rate < last.0 {
                        *last = (rate, top);
                    }
                }
                _ => found.push((rate, top)),
            }
        }
        found.sort_by_key(|&(rate, top)| (rate, Reverse(top)));
        // The rows looked up may miss the one digit by which two places differ. The marks of all
        // rows do not.
        found.truncate(WHOLE);
        for (rate, top) in &mut found {
            let (off, shown) = self.marks_off(frame, still, *top, rows.clone());
            rate.0 = if shown >= SPOT && off * 4 <= shown {
                share(off, shown)
            } else {
                (PARTS, Reverse(0))
            };
            rate.1 = sum_off(*top, usize::MAX).unwrap_or(0) * PARTS / all_of(*top).max(1);
        }
        found.sort_by_key(|&(rate, top)| (rate, Reverse(top)));
        found.truncate(TRIED);
        found
    }

    /// How much of what a picture shows, or the page at `top`, is not the same to the pixel, and
    /// how much that is.
    fn marks_off(
        &self,
        frame: &Frame,
        still: &Stillness,
        top: i64,
        rows: std::ops::Range<usize>,
    ) -> (usize, usize) {
        let first = self.first_head.max(still.head_ink);
        let rows = rows.start.max(if first > 0 { first + TILE_H } else { 0 })..rows.end;
        let columns = self.shape.columns;
        let (mut off, mut shown) = (0, 0);
        // A digit is some rows high, so in a tall region not every row is needed to see it.
        let step = 1 + self.shape.height / 500;
        for y in (0..self.shape.lines * TILE_H).step_by(step) {
            let at = usize::try_from(top + y as i64).unwrap_or(usize::MAX);
            if !rows.contains(&at) || still.at_bar(y / TILE_H) {
                continue;
            }
            let own = &frame.mark[y * columns..][..columns];
            let page = &self.mark[at * columns..][..columns];
            let moved = still.line(y / TILE_H);
            // Summed in lanes, as the tiles are.
            let mut lanes = [[0u8; TILE_W]; 2];
            let (own, own_rest) = own.as_chunks::<TILE_W>();
            let (page, page_rest) = page.as_chunks::<TILE_W>();
            let (moved, moved_rest) = moved.as_chunks::<TILE_W>();
            for ((own, page), moved) in own.iter().zip(page).zip(moved) {
                for i in 0..TILE_W {
                    lanes[0][i] += u8::from(own[i] != page[i]) & u8::from(moved[i]);
                    lanes[1][i] += u8::from(own[i] | page[i] != 0) & u8::from(moved[i]);
                }
            }
            let mut sums = lanes.map(|lanes| lanes.iter().map(|&n| usize::from(n)).sum::<usize>());
            for ((own, page), &moved) in own_rest.iter().zip(page_rest).zip(moved_rest) {
                sums[0] += usize::from(own != page && moved);
                sums[1] += usize::from(own | page != 0 && moved);
            }
            off += sums[0];
            shown += sums[1];
        }
        (off, shown)
    }

    /// The rows of the page that are held.
    fn sheet(&self) -> Sheet<'_> {
        Sheet {
            luma: &self.luma,
            base: self.base,
            rows: self.rows - self.base,
        }
    }

    /// Whether a tile of a picture at `top` tells its place. It does not where it stayed, or
    /// changes by itself, or where the page has not the page itself: what stayed in the region
    /// was drawn over it there.
    fn counts(&self, still: &Stillness, top: i64, start: usize, column: usize) -> bool {
        let columns = self.shape.columns;
        // Eight rows that do not begin with a line of tiles lie on two.
        let lines = [start / TILE_H, start.div_ceil(TILE_H)];
        let tiles = lines.map(|line| line * columns + column);
        if !tiles.iter().any(|&tile| still.moved[tile])
            || tiles.iter().any(|&tile| self.restless.region(tile))
            || lines.iter().any(|&line| still.at_bar(line))
        {
            return false;
        }
        let first = top + start as i64;
        [first, first + TILE_H as i64 - 1].into_iter().all(|y| {
            let restless = usize::try_from(y)
                .ok()
                .and_then(|y| self.restless.page.get(y * columns + column))
                .is_some_and(|&restless| restless);
            let drawn_over = usize::try_from(y - self.top)
                .ok()
                .map(|y| y / TILE_H * columns + column)
                .is_some_and(|tile| {
                    still.stayed.get(tile).is_some_and(|&stayed| stayed)
                        || self.restless.region(tile)
                });
            !restless && !drawn_over
        })
    }

    /// The columns of a side column: nothing in them moved, although the page did, by as much as
    /// `top` says, and shows something else there.
    pub(super) fn side_columns(&self, frame: &Frame, still: &Stillness, top: i64) -> Vec<bool> {
        let columns = self.shape.columns;
        let foot = still.foot.div_ceil(TILE_H);
        let lines = still.head.div_ceil(TILE_H)..self.shape.lines.saturating_sub(foot);
        let rows =
            (self.first_head.max(still.head) + TILE_H) as i64..(self.rows - still.foot) as i64;
        (0..columns)
            .map(|column| {
                let known = self.sides.get(column).is_some_and(|&side| side);
                lines
                    .clone()
                    .all(|line| !still.moved[line * columns + column])
                    && (known
                        || (lines.start * TILE_H..lines.end * TILE_H).any(|y| {
                            let at = top + y as i64;
                            rows.contains(&at)
                                && frame.mark[y * columns + column]
                                    != self.mark[at as usize * columns + column]
                        }))
            })
            .collect()
    }

    /// Whether `frame` tore mid-paint along a horizontal scanline while scrolling down from
    /// `self.top` to `top`: its upper rows already moved by `top - self.top`, while lower rows not
    /// part of an established footer still hold the previous picture and repeat what just moved up
    /// `shift` rows above the tear seam.
    pub(super) fn is_torn(&self, frame: &Frame, _still: &Stillness, top: i64) -> bool {
        let Ok(shift) = usize::try_from(top - self.top) else {
            return false;
        };
        let shape = self.shape;
        let Shape {
            height, columns, ..
        } = shape;
        if shift == 0 || shift >= height {
            return false;
        }
        let mut frozen_bottom = 0;
        for y in (0..height).rev() {
            if shape.row(&frame.luma, y) == shape.row(&self.anchor.luma, y) {
                frozen_bottom += 1;
            } else {
                break;
            }
        }
        let split = height - frozen_bottom;
        if frozen_bottom > self.foot + TILE_H && split > 0 {
            let mut ink_marks = 0;
            let mut same_rows = 0;
            for y in split.max(shift)..height.min(split + shift) {
                if shape.row(&frame.luma, y) == shape.row(&frame.luma, y - shift) {
                    same_rows += 1;
                    ink_marks += frame.mark[y * columns..(y + 1) * columns]
                        .iter()
                        .filter(|&&m| m > 0)
                        .count();
                }
            }
            if same_rows >= TILE_H && ink_marks >= EVIDENCE {
                return true;
            }
        }
        false
    }

    /// Whether only the bottom `height % TILE_H` remainder rows changed across the region while
    /// all whole tile lines above them stayed identical to the anchor.
    pub(super) fn tail_tore(&self, frame: &Frame, still: &Stillness) -> bool {
        let shape = self.shape;
        let covered = shape.lines * TILE_H;
        if covered >= shape.height || still.moved.iter().any(|&m| m) {
            return false;
        }
        let changed_cols = (0..shape.columns)
            .filter(|&col| {
                (covered..shape.height).any(|y| {
                    frame.mark[y * shape.columns + col] != self.anchor.mark[y * shape.columns + col]
                })
            })
            .count();
        changed_cols > WIDE
    }

    /// Whether what a fit leaves out bears it out. Where the picture lies on the page to the
    /// pixel, next to nothing of it may be at odds with the page. Where it is said to lie
    /// between two pixels, nothing may lie there to the pixel: in a table that moved by whole
    /// rows the words do, and of the numbers a 9 in place of an 8 looks like rounding.
    fn is_borne_out(&self, fit: &Fit, frame: &Frame, still: &Stillness, foot: usize) -> bool {
        if fit.exact {
            return self.at_odds(frame, still, fit.top, foot) <= 1;
        }
        let Shape { columns, lines, .. } = self.shape;
        let is_side = self.stayed_whole(still, foot);
        let rows = self.first_head.max(still.head) as i64..(self.rows - foot) as i64;
        let mut same = 0;
        for line in 0..lines - foot.div_ceil(TILE_H).min(lines) {
            let start = fit.top + (line * TILE_H) as i64;
            if start < rows.start || start + TILE_H as i64 > rows.end || still.at_bar(line) {
                continue;
            }
            for column in (0..columns).filter(|&column| !is_side[column]) {
                let marks = |marks: &[u8], y: usize| marks[y * columns + column];
                let own = line * TILE_H..(line + 1) * TILE_H;
                same += usize::from(
                    still.stayed[line * columns + column]
                        && own.clone().any(|y| marks(&frame.mark, y) > 0)
                        && own
                            .zip(start as usize..)
                            .all(|(y, at)| marks(&frame.mark, y) == marks(&self.mark, at)),
                );
            }
        }
        same < EVIDENCE
    }

    /// The columns in which nothing moved, of those that are not known to go with the page.
    fn stayed_whole(&self, still: &Stillness, foot: usize) -> Vec<bool> {
        let Shape { columns, lines, .. } = self.shape;
        let last = lines - foot.div_ceil(TILE_H).min(lines);
        let first = self.first_head.max(still.head).div_ceil(TILE_H).min(last);
        (0..columns)
            .map(|column| {
                (first..last).all(|line| !still.moved[line * columns + column])
                    && self.sides.get(column).is_none_or(|&side| side)
            })
            .collect()
    }

    /// How many of the tiles that [`Self::counts`] leaves out show something else than the page
    /// does at `top`, although nothing is drawn over the page there. What stayed where it was
    /// while the rest moved is a bar, a side column or a button, and those are all in one piece.
    /// In a table that moved by whole rows, the digits that happen to be the same stay as well,
    /// here and there, and where the page has others there, it did not move by that much.
    fn at_odds(&self, frame: &Frame, still: &Stillness, top: i64, foot: usize) -> usize {
        let Shape { columns, lines, .. } = self.shape;
        let bar = self.first_head.max(still.head);
        let head = bar.div_ceil(TILE_H);
        let last = lines - (foot.div_ceil(TILE_H)).min(lines);
        let first = head.min(last);
        let is_side = self.stayed_whole(still, foot);
        // A bar may end within a line of tiles.
        let bar = if bar > 0 { bar + TILE_H } else { 0 };
        let rows = bar as i64..(self.rows - foot) as i64;
        let mut odd = vec![false; lines * columns];
        for line in first..last {
            let start = top + (line * TILE_H) as i64;
            if start < rows.start || start + TILE_H as i64 > rows.end || still.at_bar(line) {
                continue;
            }
            // The shade of a row under the pointer changes what is grey more than what is black.
            let shades = [0, TILE_H / 2, TILE_H - 1].map(|y| {
                let own = (line * TILE_H + y) * columns..;
                let page = (start as usize + y) * columns..;
                let marks = frame.mark[own.clone()].iter().zip(&self.mark[page.clone()]);
                let prints = frame.print[own].iter().zip(&self.print[page]);
                let apart = (marks.zip(prints).take(columns).enumerate())
                    .filter(|(_, ((a, b), _))| **a == 0 && **b == 0)
                    .map(|(column, (_, (&a, &b)))| (column, i16::from(a) - i16::from(b)));
                common_shade(apart).map_or(0..0, |shade| shade.columns)
            });
            let is_shaded = |column| shades.iter().any(|shade| shade.contains(&column));
            for column in (0..columns).filter(|&column| !is_side[column] && !is_shaded(column)) {
                let tile = line * columns + column;
                odd[tile] = !self.restless.region(tile)
                    && !self.restless.page[start as usize * columns + column]
                    && !self.counts(still, top, line * TILE_H, column)
                    && (0..TILE_H).any(|y| {
                        frame.mark[(line * TILE_H + y) * columns + column]
                            != self.mark[(start as usize + y) * columns + column]
                    });
            }
        }
        // Pieces of it, each a run of tiles beside each other.
        let mut count = 0;
        let mut open = Vec::new();
        for tile in 0..odd.len() {
            if !std::mem::take(&mut odd[tile]) {
                continue;
            }
            open.push(tile);
            let (mut size, mut high) = (0, 0);
            while let Some(at) = open.pop() {
                let (line, column) = (at / columns, at % columns);
                size += 1;
                high = high.max(line + 1 - tile / columns);
                for line in line.max(1) - 1..=(line + 1).min(lines - 1) {
                    for column in column.max(1) - 1..=(column + 1).min(columns - 1) {
                        if std::mem::take(&mut odd[line * columns + column]) {
                            open.push(line * columns + column);
                        }
                    }
                }
            }
            if high * TILE_H < PICTURE {
                count += size;
            }
        }
        count
    }

    /// How a row of a picture is shaded against a row of a sheet, whose marks are these: their
    /// paper differs by the same everywhere, or in one part of the row.
    fn shade(
        &self,
        frame: &Frame,
        y: usize,
        sheet: Sheet<'_>,
        mark: &[u8],
        at: i64,
    ) -> Option<Shade> {
        let columns = self.shape.columns;
        let at = usize::try_from(at).ok()?;
        let row = at.checked_sub(sheet.base).filter(|&row| row < sheet.rows)?;
        let marks = frame.mark[y * columns..][..columns]
            .iter()
            .zip(&mark[at * columns..]);
        let own = self.shape.row(&frame.luma, y).as_chunks::<TILE_W>().0;
        let page = self.shape.row(sheet.luma, row).as_chunks::<TILE_W>().0;
        common_shade(
            (marks.zip(own.iter().zip(page)).enumerate())
                .filter(|(_, ((a, b), _))| **a == 0 && **b == 0)
                .map(|(column, (_, (a, b)))| (column, i16::from(a[0]) - i16::from(b[0]))),
        )
    }

    /// The summed difference in brightness at a place, for telling neighbours apart.
    fn distance(&self, frame: &Frame, still: &Stillness, top: i64, end: usize) -> u64 {
        let (mut sum, mut tiles) = (0, 0);
        let whole = (self.shape.height, end);
        for start in self.sheet().lines(self.shape, top, whole, 1) {
            let moved = still.line(start / TILE_H);
            for y in start..start + TILE_H {
                let own = self.shape.row(&frame.luma, y).as_chunks::<TILE_W>().0;
                let y = (top + y as i64) as usize - self.base;
                let page = self.shape.row(&self.luma, y).as_chunks::<TILE_W>().0;
                for ((own, page), _) in own.iter().zip(page).zip(moved).filter(|(_, m)| **m) {
                    let tile: u32 = own
                        .iter()
                        .zip(page)
                        .map(|(&a, &b)| u32::from(a.abs_diff(b)))
                        .sum();
                    sum += u64::from(tile);
                    tiles += 1;
                }
            }
        }
        // Neighbours may share a different number of lines.
        sum * 1024 / u64::max(tiles, 1)
    }

    /// Whether what a picture shares with the page is also found somewhere else, in the page or
    /// further down in the picture. Then it does not tell which of them is meant: after a jump
    /// the same three lines of another card look like those of the last.
    fn repeats(&self, frame: &Frame, still: &Stillness, top: i64, end: usize, best: Fit) -> bool {
        let shape = self.shape;
        let shared = (end as i64 - top) as usize;
        let probes = probes(shape, frame, still, 0..shared, 24, true);
        let percent = if best.exact { 0 } else { 25 };
        if probes.is_empty() {
            return true;
        }
        let head = self.head.max(still.head_ink).min(shared);
        // Half of it in sight is enough, at the page's start or the picture's end.
        let half = head + (shared - head) / 2;
        let least = probes.len().div_ceil(2);
        let foot = self.rows - end;
        let counts = |start: usize, column: usize| self.counts(still, top, start, column);
        let same = |sheet: Sheet<'_>, place: i64, of_page: bool| {
            let lines = sheet.lines(shape, place, (shared, usize::MAX), 1);
            let shade = |y: usize| {
                let mark = if of_page { &self.mark } else { &frame.mark };
                self.shade(frame, y, sheet, mark, place + y as i64)
            };
            let fit = fit(
                shape,
                (&frame.luma, place),
                sheet,
                lines,
                best.exact.then_some(best.bad + 1),
                counts,
                shade,
            );
            fit.good >= EVIDENCE.max(best.good / 4) && fit.is_shown() && !fit.worse_than(best)
        };
        // The first rows of the page show the header and not the page. One that went as soon as
        // the page moved is not known of, so the search is made again without the first third.
        let bar = self.first_head.max(still.head) + TILE_H;
        let in_page = [bar, bar.max(shape.height / 3)].into_iter().any(|start| {
            let start = self.base.max(start.min(end));
            let page = Sheet {
                luma: &self.luma[(start - self.base) * shape.width..],
                base: start,
                rows: end - start,
            };
            let places = start as i64 - half as i64..=end as i64 - half as i64;
            self.likely(
                (frame, still, &probes),
                places,
                start..end,
                percent,
                1,
                least,
            )
            .iter()
            .any(|&(_, place)| place.abs_diff(top) > 2 && same(page, place, true))
        });
        let own = Sheet {
            luma: &frame.luma,
            base: 0,
            rows: shape.height - foot,
        };
        // How far its rows are from those this much further down in the picture, for telling
        // which of them to look at: in a table of like rows there are many.
        let off = |down: usize| {
            let seen = || probes.iter().filter(|p| p.row + down < own.rows);
            let all: usize = seen().map(|probe| probe.all).sum();
            let mut off = 0;
            let near = seen().count() >= least
                && seen().all(|probe| {
                    let y = probe.row + down;
                    off += probe.off(&frame.print[y * shape.columns..][..shape.columns]);
                    off * 4 <= all
                });
            near.then(|| (off * PARTS / all.max(1), down))
        };
        let in_picture = || {
            let mut near: Vec<_> = (3..own.rows.saturating_sub(half)).filter_map(off).collect();
            near.sort_unstable();
            near.iter()
                .take(TRIED)
                .any(|&(_, down)| same(own, down as i64, false))
        };
        in_page || in_picture()
    }

    /// Whether a picture that shares less than half of itself with the page would also fit with
    /// much less of it. In a log of a few messages the last four lines are found again by
    /// chance, and so are the last two; which of them is meant cannot be told.
    fn fits_shorter(
        &self,
        frame: &Frame,
        still: &Stillness,
        top: i64,
        end: usize,
        best: Fit,
    ) -> bool {
        let shape = self.shape;
        let shared = (end as i64 - top) as usize;
        let probes = probes(shape, frame, still, 0..shared, 24, false);
        let percent = if best.exact { 0 } else { 25 };
        let places = top + 3..=end as i64 - 3 * TILE_H as i64;
        self.likely(
            (frame, still, &probes),
            places,
            self.base..end,
            percent,
            1,
            2,
        )
        .iter()
        .any(|&(_, place)| {
            let counts = |start: usize, column: usize| self.counts(still, place, start, column);
            let lines = self.sheet().lines(shape, place, (shared, end), 1);
            let fit = fit(
                shape,
                (&frame.luma, place),
                self.sheet(),
                lines,
                best.exact.then_some(FEW),
                counts,
                |y| self.shade(frame, y, self.sheet(), &self.mark, place + y as i64),
            );
            fit.good * 3 >= best.good.max(EVIDENCE) && fit.whole >= 2 && fit.same()
        })
    }

    /// Looks for a picture in the whole page by the prints alone. That is enough to say that
    /// the user scrolled back; nothing is joined by it. The few rows by which places are found
    /// are not enough: the rest of the picture must be there as well, and at one place only.
    pub(super) fn recognise(&self, frame: &Frame, still: &Stillness, foot: usize) -> Found {
        let shape = self.shape;
        let probes = probes(shape, frame, still, 0..shape.height, 32, false);
        if probes.len() < 6 {
            return Found::Nowhere;
        }
        let half = shape.height as i64 / 2;
        let places = -half..=self.rows as i64 - half;
        let fits: Vec<Fit> = self
            .likely(
                (frame, still, &probes),
                places,
                0..self.rows,
                if self.to_pixel == Some(false) { 12 } else { 0 },
                3,
                probes.len() / 2,
            )
            .iter()
            .map(|&(_, top)| self.fit_print(frame, still, top, foot))
            .filter(|fit| fit.accepted(100) && (fit.exact || self.to_pixel == Some(false)))
            .filter(|fit| self.is_borne_out(fit, frame, still, foot))
            .collect();
        let Some(best) = fits.iter().min_by_key(|fit| fit.bad * 1000 / fit.all()) else {
            return Found::Nowhere;
        };
        let rival = |fit: &Fit| {
            let elsewhere = fit.top.abs_diff(best.top) > 2;
            elsewhere && !fit.worse_than(*best) && fit.good * 4 >= best.good
        };
        if fits.iter().any(rival) {
            Found::Unsure
        } else {
            Found::At(best.top, best.exact)
        }
    }

    /// Lays the whole print of a picture over the page's.
    fn fit_print(&self, frame: &Frame, still: &Stillness, top: i64, foot: usize) -> Fit {
        let columns = self.shape.columns;
        let mut tally = Tally::new(top, columns, self.to_pixel == Some(true));
        // The page's first rows and its last are a header's and a footer's. The print of the very
        // first was softened without the row above it.
        let rows = still.head.max(1) as i64..(self.rows - foot) as i64;
        let mut bands = Bands::default();
        let mut off = vec![0u8; columns];
        let mut low = vec![[0u8; 2]; columns];
        let mut high = vec![[0u8; 2]; columns];
        for line in 0..self.shape.lines {
            let start = top + (line * TILE_H) as i64;
            if start < rows.start || start + TILE_H as i64 > rows.end || still.at_bar(line) {
                continue;
            }
            off.fill(0);
            low.fill([255; 2]);
            high.fill([0; 2]);
            // The picture's first and last row were softened without the row past them.
            for y in (line * TILE_H).max(1)..((line + 1) * TILE_H).min(self.shape.height - 1) {
                let own = Beside::of(&frame.print, columns, y);
                let page = Beside::of(&self.print, columns, (top + y as i64) as usize);
                for i in 0..columns {
                    let (own_low, own_high) = own.range(i);
                    let (page_low, page_high) = page.range(i);
                    let (a, b) = (own.own[i], page.own[i]);
                    let past = a
                        .saturating_sub(page_high)
                        .max(page_low.saturating_sub(a))
                        .max(b.saturating_sub(own_high))
                        .max(own_low.saturating_sub(b));
                    off[i] += u8::from(past > PRINT_NEAR);
                    low[i] = [low[i][0].min(a), low[i][1].min(b)];
                    high[i] = [high[i][0].max(a), high[i][1].max(b)];
                }
            }
            let differs = |i: usize| {
                let mark = |marks: &[u8], y: usize| marks[y * columns + i];
                (0..TILE_H).any(|y| {
                    mark(&frame.mark, line * TILE_H + y) != mark(&self.mark, start as usize + y)
                })
            };
            let flat = |i: usize| (0..2).all(|k| high[i][k] - low[i][k] <= 1);
            let shade = common_shade(
                (0..columns)
                    .filter(|&i| flat(i))
                    .map(|i| (i, i16::from(low[i][0]) - i16::from(low[i][1]))),
            );
            bands.add(line * TILE_H, shade.as_ref(), |_| None);
            let shaded = shade.map_or(0..0, |shade| shade.columns);
            for (i, &moved) in still.line(line).iter().enumerate() {
                if !moved || self.restless.region(line * columns + i) {
                    continue;
                }
                let laid = |off: bool| {
                    if off {
                        Laid::Against
                    } else if high[i][1] - low[i][1] > PRINT_NEAR {
                        Laid::Fits
                    } else {
                        Laid::Blank
                    }
                };
                let exact = laid(differs(i));
                let shaded = shaded.contains(&i);
                let near = if shaded { exact } else { laid(off[i] > 0) };
                tally.tile(i, near, exact, shaded);
            }
            tally.end_line(line * TILE_H);
        }
        // A print is no proof that what differs in a spot is not another title.
        Fit {
            spot: None,
            refused: bands.many(),
            ..tally.finish()
        }
    }
}

/// Lays lines of tiles of a picture over a sheet, with the picture's top at row `top` of it, and
/// `shade` answers how a row of the picture is shaded against the one it is laid on. With `room`
/// it must lie there to the pixel, but for so many tiles.
/// `lines` are the rows of the picture the lines begin with, and `counts` says of such a row and
/// a column whether the tile is to be looked at.
fn fit(
    shape: Shape,
    (picture, top): (&[u8], i64),
    sheet: Sheet<'_>,
    lines: impl Iterator<Item = usize>,
    room: Option<usize>,
    counts: impl Fn(usize, usize) -> bool,
    shade: impl Fn(usize) -> Option<Shade>,
) -> Fit {
    let mut tiles = vec![Tile::default(); shape.columns];
    let mut looked = Vec::with_capacity(shape.columns);
    let most = lines.size_hint().1.unwrap_or(shape.lines + 1);
    let mut tally = Tally::new(top, shape.columns, room.is_some());
    let mut bands = Bands::default();
    let mut ruled = 0;
    let mut shades = Shades::new(shade, shape.height);
    for start in lines {
        looked.clear();
        looked.extend((0..shape.columns).filter(|&column| counts(start, column)));
        if looked.is_empty() {
            continue;
        }
        tiles.fill(Tile::default());
        for y in start..start + TILE_H {
            let own = [y.max(1) - 1, y, (y + 1).min(shape.height - 1)]
                .map(|y| shape.row(picture, y).as_chunks::<TILE_W>().0);
            let under = sheet
                .beside(shape, (top + y as i64) as usize)
                .map(|row| row.as_chunks::<TILE_W>().0);
            for &column in &looked {
                tiles[column].add_near(own.map(|r| &r[column]), under.map(|r| &r[column]));
            }
        }
        let mut sums: Vec<Sum> = looked.iter().map(|&column| tiles[column].sum()).collect();
        let mut shaded = 0..0;
        if sums.iter().any(|sum| sum.differs || sum.apart) {
            // Looked at again where a row is shaded, with the shade taken off.
            let rows: Vec<(usize, Option<Shade>)> = (start.saturating_sub(SHADE_EDGE)
                ..(start + TILE_H + SHADE_EDGE).min(shape.height))
                .map(|y| (y, shades.at(y)))
                .collect();
            let is_shade = |shade: &&Shade| !shade.is_line();
            let is_ruled = rows.iter().flat_map(|(_, s)| s).any(Shade::is_line);
            for shade in (rows.iter().filter_map(|(_, s)| s.as_ref())).filter(is_shade) {
                shaded = if shaded.is_empty() {
                    shade.columns.clone()
                } else {
                    shaded.start.min(shade.columns.start)..shaded.end.max(shade.columns.end)
                };
            }
            if !shaded.is_empty() || is_ruled {
                tiles.fill(Tile::default());
                for (y, shade) in rows
                    .iter()
                    .filter(|(y, _)| (start..start + TILE_H).contains(y))
                {
                    let y = *y;
                    ruled += usize::from(shade.as_ref().is_some_and(Shade::is_line));
                    bands.add(y, shade.as_ref(), |y| shades.at(y));
                    // A shaded row may have a line around it.
                    let edge = shade.is_none()
                        && rows.iter().any(|(at, shade)| {
                            shade.as_ref().is_some_and(|shade| !shade.is_line())
                                && at.abs_diff(y) <= SHADE_EDGE
                        });
                    let own = [y.max(1) - 1, y, (y + 1).min(shape.height - 1)]
                        .map(|y| shape.row(picture, y).as_chunks::<TILE_W>().0);
                    let under = sheet
                        .beside(shape, (top + y as i64) as usize)
                        .map(|row| row.as_chunks::<TILE_W>().0);
                    for &column in &looked {
                        let (own, under) = (own.map(|r| &r[column]), under.map(|r| &r[column]));
                        let tile = &mut tiles[column];
                        match shade {
                            Some(shade) if shade.is_line() => {}
                            Some(shade) if shaded.contains(&column) => {
                                tile.add_shaded(own, under, shade.by);
                            }
                            None if edge && shaded.contains(&column) => {}
                            _ => tile.add_near(own, under),
                        }
                    }
                }
                sums = looked.iter().map(|&column| tiles[column].sum()).collect();
            }
        }
        for (&column, sum) in looked.iter().zip(&sums) {
            let same = if sum.shows[0] || sum.shows[1] {
                Laid::Fits
            } else {
                Laid::Blank
            };
            let other = if sum.shows[1] {
                Laid::Against
            } else {
                Laid::New
            };
            let near = match (sum.differs, sum.far) {
                (false, _) => same,
                (true, false) => Laid::Off,
                (true, true) => other,
            };
            let exact = if sum.apart { other } else { same };
            tally.tile(column, near, exact, shaded.contains(&column));
        }
        tally.end_line(start);
        // It will not be accepted, and most places are not.
        let [fit, exact] = &tally.fits;
        if room.is_some_and(|room| exact.against > room) {
            return Fit {
                refused: true,
                ..*exact
            };
        }
        if fit.against > 2 * EVIDENCE && !mostly_whole(most - (fit.lines - fit.whole), most) {
            break;
        }
    }
    let fit = tally.finish();
    Fit {
        refused: bands.many() || ruled > RULED,
        ..fit
    }
}

/// That one of two rows is shaded, as the row under the pointer is.
#[derive(Clone)]
struct Shade {
    /// By how much the first is lighter.
    by: i16,
    /// A good part of the row is shaded, and not one of several things beside each other.
    across: bool,
    /// The tiles in which it is, and those beside them, which may hold its ends.
    columns: std::ops::Range<usize>,
}

impl Shade {
    /// It is no shade but a line drawn from side to side, over whatever was there: the edge
    /// of a row that is marked, which may be left on the page where another picture began.
    fn is_line(&self) -> bool {
        self.by == 0
    }
}

/// The shade by which the paper in these tiles differs, given for each by how much. Grey things
/// in a shaded row take less of it than white paper, so it is the most that two tiles have.
fn common_shade(apart: impl Iterator<Item = (usize, i16)>) -> Option<Shade> {
    // For each amount how many are lighter by it, and how many darker.
    let mut counts = [[0u16; SHADE as usize + 1]; 2];
    let mut ends = [(usize::MAX, 0); 2];
    let mut all = 0;
    let mut line: Option<(i16, u16)> = None;
    for (column, apart) in apart {
        all += 1;
        if apart.abs() > SHADE && line.is_none_or(|(line, _)| apart.abs_diff(line) <= 3) {
            line = Some((apart, line.map_or(1, |(_, n)| n + 1)));
        }
        if (4..=SHADE).contains(&apart.abs()) {
            let sign = usize::from(apart < 0);
            counts[sign][apart.unsigned_abs() as usize] += 1;
            ends[sign] = (ends[sign].0.min(column), column);
        }
    }
    if line.is_some_and(|(_, n)| n >= 4 && n * 4 >= all) {
        return Some(Shade {
            by: 0,
            across: false,
            columns: 0..usize::MAX,
        });
    }
    let sums = counts.map(|counts| counts.iter().sum::<u16>());
    let sign = usize::from(sums[1] > sums[0]);
    let by = counts[sign].iter().rposition(|&count| count >= 2)? as i16;
    Some(Shade {
        by: if sign == 0 { by } else { -by },
        across: sums[sign] * 2 >= all,
        // Where a good part of the row is shaded, what is not paper there is so as well.
        columns: if sums[sign] * 4 >= all {
            0..usize::MAX
        } else {
            ends[sign].0.saturating_sub(2)..ends[sign].1 + 3
        },
    })
}

/// The shades of a picture's rows, each looked for once.
struct Shades<F> {
    of: F,
    rows: Vec<Option<Option<Shade>>>,
}

impl<F: Fn(usize) -> Option<Shade>> Shades<F> {
    fn new(of: F, rows: usize) -> Self {
        Self {
            of,
            rows: vec![None; rows],
        }
    }

    fn own(&mut self, y: usize) -> Option<Shade> {
        let of = &self.of;
        self.rows.get_mut(y)?.get_or_insert_with(|| of(y)).clone()
    }

    /// The shade of a row, which one beside it has as well: a line drawn over things is none.
    /// A row full of letters shows no paper, and has the shade of those above and below it.
    fn at(&mut self, y: usize) -> Option<Shade> {
        let like = |a: &Shade, b: &Shade| a.by.abs_diff(b.by) <= 3;
        if let Some(own) = self.own(y) {
            if own.is_line() {
                return Some(own);
            }
            let beside = [y.checked_sub(1), Some(y + 1)];
            if (beside.into_iter().flatten())
                .any(|y| self.own(y).is_some_and(|other| like(&own, &other)))
            {
                return Some(own);
            }
            // All that is left on the page of a shaded row that another picture was put over.
            if own.across {
                return Some(Shade { by: 0, ..own });
            }
        }
        let up = (y.saturating_sub(LETTERS)..y)
            .rev()
            .find_map(|y| self.own(y).filter(|s| !s.is_line()))?;
        let down = (y + 1..y + LETTERS).find_map(|y| self.own(y).filter(|s| !s.is_line()))?;
        like(&up, &down).then_some(up)
    }
}

/// The shaded rows of a picture laid over a page. The pointer shades one row of the picture, and
/// one of each picture the page was taken from; a table whose every other row is shaded and that
/// is laid one row off has many of both.
#[derive(Default)]
struct Bands {
    /// Where the last one lighter and the last one darker than the page ended, and how many.
    last: [Option<(usize, usize)>; 2],
}

impl Bands {
    /// Adds a row. Rows in which nothing was off are not looked at, so where some were left out
    /// `between` is asked for one of them.
    fn add(
        &mut self,
        y: usize,
        shade: Option<&Shade>,
        between: impl FnOnce(usize) -> Option<Shade>,
    ) {
        let Some(shade) = shade.filter(|shade| shade.across && !shade.is_line()) else {
            return;
        };
        let band = &mut self.last[usize::from(shade.by < 0)];
        *band = match *band {
            Some((end, count))
                if y <= end + 2 * TILE_H
                    || between((end + y) / 2)
                        .is_some_and(|other| (other.by < 0) == (shade.by < 0) && other.by != 0) =>
            {
                Some((y, count))
            }
            Some((_, count)) => Some((y, count + 1)),
            None => Some((y, 1)),
        };
    }

    fn many(&self) -> bool {
        self.last
            .iter()
            .all(|band| band.is_some_and(|(_, n)| n > 1))
    }
}

/// What a tile of a picture comes to where it is laid.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Laid {
    /// Neither the picture nor the page shows anything.
    Blank,
    Fits,
    /// It differs by what a shade or a part of a pixel's move explains.
    Off,
    /// The page shows nothing there.
    New,
    /// The page shows something else there.
    Against,
}

/// Adds up a [`Fit`] tile by tile, once with room for text that moved by a part of a pixel and
/// once without. When most of a picture is on the page to the pixel, nothing there moved by a
/// part of one: what is a little off then is no rounding but, for one, a 6 in place of an 8.
struct Tally {
    fits: [Fit; 2],
    /// For each column, the tiles against and whether one fits.
    columns: [Vec<(usize, bool)>; 2],
    /// Lines with something new in them that follow each other: the first and the last, the
    /// first and the last column, and how much is new there.
    new: [Vec<[usize; 5]>; 2],
    /// The line that is being added: the column of each tile, and what it comes to with room
    /// and without.
    line: Vec<(usize, [Laid; 2])>,
    /// Tiles of the line that are not looked at, at the sides of a shaded row.
    excused: usize,
    /// The columns those are in.
    sides: [Option<usize>; 2],
    /// Tiles that are the same to the pixel, in lines that are not shifted.
    to_pixel: usize,
    /// The page has moved by whole pixels so far, so no line is taken for a shifted one.
    strict: bool,
}

impl Tally {
    fn new(top: i64, columns: usize, strict: bool) -> Self {
        let fit = |exact| Fit {
            top,
            exact,
            ..Fit::default()
        };
        Self {
            fits: [fit(false), fit(true)],
            columns: [vec![(0, false); columns], vec![(0, false); columns]],
            new: Default::default(),
            line: Vec::with_capacity(columns),
            excused: 0,
            sides: [None; 2],
            to_pixel: 0,
            strict,
        }
    }

    /// Adds a tile: what it comes to with room for rounding, and without. At its two sides a
    /// shaded row may have an edge or a mark, which says nothing.
    fn tile(&mut self, column: usize, near: Laid, exact: Laid, shaded: bool) {
        let fits = |laid| matches!(laid, Laid::Fits | Laid::Blank);
        let mut is_side = || {
            let new = self.sides.iter().position(Option::is_none);
            if self.sides.contains(&Some(column)) {
                return true;
            }
            if let Some(side) = new {
                self.sides[side] = Some(column);
            }
            new.is_some()
        };
        if shaded && !(fits(near) && fits(exact)) && is_side() {
            self.excused += 1;
        } else if near != Laid::Blank || exact != Laid::Blank {
            self.line.push((column, [near, exact]));
        }
    }

    /// Ends the line of tiles that begins at row `start` of the picture.
    fn end_line(&mut self, start: usize) {
        let excused = std::mem::take(&mut self.excused);
        let whole = excused == 0;
        for fit in &mut self.fits {
            fit.excused += excused;
        }
        if self.line.is_empty() {
            return;
        }
        let at = start / TILE_H;
        // The page holds rows of several pictures, of which some may lie a part of a pixel off
        // this one. Such a line is off as a whole.
        let exact = self.line.iter().filter(|(_, l)| l[1] == Laid::Fits).count();
        let shifted = !self.strict && self.line.len() >= SPOT && exact * 3 < self.line.len();
        self.to_pixel += if shifted { 0 } else { exact };
        for (i, fit) in self.fits.iter_mut().enumerate() {
            let (mut against, mut new) = (None, None);
            let add = |to: &mut Option<[usize; 3]>, column: usize| {
                let [count, first, _] = to.unwrap_or([0, column, column]);
                *to = Some([count + 1, first, column]);
            };
            for &(column, laid) in &self.line {
                let laid = laid[if shifted { 0 } else { i }];
                match laid {
                    Laid::Fits => {
                        fit.good += 1;
                        self.columns[i][column].1 = true;
                    }
                    Laid::New => add(&mut new, column),
                    Laid::Against => {
                        add(&mut against, column);
                        self.columns[i][column].0 += 1;
                    }
                    Laid::Off | Laid::Blank => {}
                }
                fit.bad += usize::from(!matches!(laid, Laid::Fits | Laid::Blank));
            }
            fit.lines += usize::from(whole);
            if let Some([count, first, last]) = against {
                fit.against += count;
                fit.in_line = fit.in_line.max(count);
                let [top, _, left, right] = fit.spot.unwrap_or([at, at, first, last]);
                fit.spot = Some([top, at, left.min(first), right.max(last)]);
            } else {
                fit.whole += usize::from(whole);
            }
            if let Some([count, first, last]) = new {
                match self.new[i].last_mut() {
                    Some([_, bottom, left, right, n]) if start - *bottom <= 2 * TILE_H => {
                        *bottom = start;
                        *left = first.min(*left);
                        *right = last.max(*right);
                        *n += count;
                    }
                    _ => self.new[i].push([start, start, first, last, count]),
                }
            }
        }
        self.line.clear();
    }

    fn finish(mut self) -> Fit {
        for ((fit, columns), runs) in self.fits.iter_mut().zip(&self.columns).zip(&self.new) {
            let most = columns.iter().map(|&(against, _)| against).max();
            fit.in_line = fit.in_line.max(most.unwrap_or(0));
            let fitting = columns.iter().filter(|(_, fits)| *fits).count();
            fit.wide = fitting >= WIDE.min(columns.len() / 2);
            let mut spots = 0;
            for &[first, last, left, right, count] in runs {
                let (high, wide) = (last + TILE_H - first, right + 1 - left);
                // A picture fills its place. Lines of text below each other do not.
                if high >= PICTURE && wide > WIDE && count * TILE_H * 10 >= high * wide * 7 {
                    continue;
                }
                if high <= SPOT * TILE_H && wide <= SPOT && spots == 0 {
                    spots += 1;
                } else {
                    fit.lines_new += count;
                }
            }
        }
        let [near, exact] = self.fits;
        if self.to_pixel * 2 >= exact.all() {
            exact
        } else {
            near
        }
    }
}
