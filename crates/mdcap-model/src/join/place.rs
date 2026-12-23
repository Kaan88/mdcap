//! Finding the place of a picture in the page joined so far.

use super::Joiner;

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
/// The same for a picture that lies on the page to the pixel.
const PRINT_SAME: u8 = 1;
/// The least number of tiles, and of rows of tiles, that must fit to place a picture.
const EVIDENCE: usize = 12;
const EVIDENCE_ROWS: usize = 4;
/// The most tiles a spot is high and wide, as a clock, a badge or a small moving picture is.
const SPOT: usize = 6;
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
/// How many places are looked up with all of them, after a few have ruled out the rest.
const ROUGH: usize = 256;
/// How many places are looked at pixel by pixel.
const TRIED: usize = 12;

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
        for y in 0..shape.height {
            let row = shape.row(&luma, y).as_chunks::<TILE_W>().0;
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
        Self { luma, print }
    }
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
    /// The columns right beside a side column that stayed, which hold its edge as well as the
    /// page's.
    at_side: Sides,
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
    /// What changed was empty before, and next to nothing that was shown there went.
    filled_in: bool,
    /// Of what was shown above and below what changed, as much is still there as went. Where
    /// all of it went, the rest that stayed is a side column and says nothing.
    beside_stayed: bool,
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
    /// The first and the last tile in which one thing took the place of another.
    other: Option<(usize, usize)>,
}

impl Stillness {
    /// `bars` are the rows of the header and the footer that are known by now. They stay
    /// wherever the page goes, so they are no sign that it stayed.
    pub fn between(shape: Shape, now: &[u8], before: &[u8], bars: [usize; 2]) -> Self {
        let columns = shape.columns;
        let mut moved = Vec::with_capacity(shape.lines * columns);
        let mut stayed = Vec::with_capacity(shape.lines * columns);
        let mut replaced = Vec::with_capacity(shape.lines * columns);
        let mut lines = Vec::with_capacity(shape.lines);
        let mut tiles = vec![Tile::default(); columns];
        for line in 0..shape.lines {
            tiles.fill(Tile::default());
            for y in line * TILE_H..(line + 1) * TILE_H {
                let (a, b) = (shape.row(now, y), shape.row(before, y));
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
            lines.push(change);
        }
        let [top, bottom] = bars.map(|rows| rows / TILE_H);
        let body = &lines[top..shape.lines - bottom.min(shape.lines - top)];
        let shown = || body.iter().filter(|line| line.shown);
        let run = |lines: &mut dyn Iterator<Item = &Change>| {
            let (mut all, mut to_ink) = (0, 0);
            for line in lines {
                // One tile in a line may change by itself without the line moving.
                if line.changed > 1 + columns / 32 || (all + 1) * TILE_H > shape.height / 2 {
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
        let at_side = [
            beside_side(&stayed, &moved, columns, 0..columns),
            beside_side(&stayed, &moved, columns, (0..columns).rev()),
        ];
        Self {
            moved,
            stayed,
            at_side,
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
                || self.filled_in && self.spots.or_pictures)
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

/// The first of these columns in which something moved, when enough stayed in those before it.
fn beside_side(
    stayed: &[bool],
    moved: &[bool],
    columns: usize,
    mut run: impl Iterator<Item = usize>,
) -> Option<usize> {
    let count = |tiles: &[bool], column: usize| {
        let column = tiles.iter().skip(column).step_by(columns);
        column.filter(|&&tile| tile).count()
    };
    let mut shown = 0;
    run.find(|&at| {
        let found = count(moved, at) > 0;
        if !found {
            shown += count(stayed, at);
        }
        found
    })
    .filter(|_| shown >= EVIDENCE_ROWS)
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
    painted_over * 4 <= sum(|line| line.changed) && painted_over * 2 <= sum(|line| line.before)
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
        mostly_whole(self.whole, self.lines)
            && (self.against <= 1
                || self.against <= 1 + (all / 50).min(SPOT) && self.in_line <= 3
                || self.against <= 1 + all / 20
                    && self.spot.is_some_and(|[top, bottom, left, right]| {
                        let (high, wide) = (bottom + 1 - top, right + 1 - left);
                        high.max(wide) <= SPOT && high * wide * 10 <= all
                    }))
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
            && self.wide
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
        let all = self.all();
        let expected = best.bad * all / best.all().max(1);
        self.bad > expected + 3.max((all / 100).min(SPOT)).max(expected / 2)
    }
}

/// The column right of a side column at the left, and the one left of one at the right.
type Sides = [Option<usize>; 2];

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
    At(i64),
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
    counts: Vec<u8>,
    all: usize,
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
                .max_by_key(|&(shown, y)| (shown, std::cmp::Reverse(y)))?;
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
                Probe {
                    row,
                    print: print(row).to_vec(),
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
        let shape = self.shape;
        let height = shape.height as i64;
        let end = self.rows - foot;
        let probes = probes(shape, frame, still, 0..shape.height, PROBES, false);
        let least = OVERLAP as i64;
        let places = self.base as i64 - (height - least)..=end as i64 - least;
        let page = self.sheet();
        let mut fits: Vec<Fit> = Vec::new();
        // A tall region has more than enough lines: every other one is looked at.
        let step = if shape.lines > 100 { 2 } else { 1 };
        let mut first = None;
        for ((off, _), top) in self.likely(&probes, places, self.base..end, 65, 3, 3) {
            // With so much less of its print right it cannot rival one that fits.
            if first.is_some_and(|first| off > first + PARTS * 3 / 10) {
                break;
            }
            // Between two rows the print may be nearer to the wrong one of them.
            let near = [top, top - 1, top + 1];
            let tried = if off < PARTS * 3 / 10 {
                &near[..]
            } else {
                &near[..1]
            };
            let mut found: Option<Fit> = None;
            let mut aligned = false;
            for &top in tried {
                let sides = self.sides(frame, still, top);
                let counts =
                    |start: usize, column: usize| self.counts(still, sides, top, start, column);
                let lines = page.lines(shape, top, (shape.height, end), step);
                let fit = fit(shape, &frame.luma, page, top, lines, counts);
                let first = top.max(self.base as i64);
                let shared = ((end as i64).min(top + height) - first) * 100 / height;
                // Once lost, it is not found again by some lines at the page's end, and that
                // the user is back above its start is not said by a few lines either.
                let enough = if self.strayed {
                    shared >= 75
                } else {
                    shared >= 50 || top == first
                };
                let accepted = (enough && fit.accepted(shared as usize)).then_some(fit);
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
            .any(|fit| fit.top.abs_diff(best.top) > 2 && !fit.worse_than(best))
        {
            return Found::Unsure;
        }
        // Half a pixel can make the neighbour look as good: take the nearest of the three.
        let top = (best.top - 1..=best.top + 1)
            .min_by_key(|&top| {
                (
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
        Found::At(top)
    }

    /// The places whose prints fit, best first: at most `percent` of the columns differ, and
    /// no two are within `apart` rows of each other. Rows of the page outside `rows` are not
    /// compared, and `least` of the probes must be on them.
    fn likely(
        &self,
        probes: &[Probe],
        places: std::ops::RangeInclusive<i64>,
        rows: std::ops::Range<usize>,
        percent: usize,
        apart: u64,
        least: usize,
    ) -> Vec<((usize, u32), i64)> {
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
        // A few of them, from all over the picture, rule out most places.
        let mut rough: Vec<(usize, i64)> = Vec::new();
        for top in places {
            let inside = on_page(top);
            if inside.is_empty() || inside.len() < least.min(probes.len()) {
                continue;
            }
            let (mut few, mut few_off) = (0, 0);
            for probe in inside.iter().step_by(if inside.len() < 16 { 1 } else { 5 }) {
                few += probe.all;
                few_off += off(top, probe);
            }
            if few > 0 && few_off * 100 <= few * (percent + 10) {
                rough.push((few_off * PARTS / few, top));
            }
        }
        if rough.len() > ROUGH {
            rough.select_nth_unstable(ROUGH);
            rough.truncate(ROUGH);
            rough.sort_unstable_by_key(|&(_, top)| top);
        }
        let mut found: Vec<((usize, u32), i64)> = Vec::new();
        for (_, top) in rough {
            let inside = on_page(top);
            let all: usize = inside.iter().map(|probe| probe.all).sum();
            let most = all * percent / 100;
            let mut sum = 0;
            for probe in inside {
                sum += off(top, probe);
                if sum > most {
                    break;
                }
            }
            if sum <= most {
                // The same number of columns fits a row or two beside the right place as well.
                let far: u32 = (inside.iter())
                    .map(|probe| probe.distance(row(top, probe)))
                    .sum();
                let rate = (sum * PARTS / all, far * 100 / all as u32);
                match found.last_mut() {
                    Some(last) if last.1.abs_diff(top) < apart => {
                        if rate < last.0 {
                            *last = (rate, top);
                        }
                    }
                    _ => found.push((rate, top)),
                }
            }
        }
        found.sort_by_key(|&(rate, top)| (rate, std::cmp::Reverse(top)));
        found.truncate(TRIED);
        found
    }

    /// The rows of the page that are held.
    fn sheet(&self) -> Sheet<'_> {
        Sheet {
            luma: &self.luma,
            base: self.base,
            rows: self.rows - self.base,
        }
    }

    /// The columns beside a side column that stayed, for a picture at `top`. The same words in
    /// every row of a table stay too when it moves by whole rows. They fit the page there, as a
    /// side column does not, and the column beside them has the rows' numbers.
    fn sides(&self, frame: &Frame, still: &Stillness, top: i64) -> Sides {
        let columns = self.shape.columns;
        let is_bar = |side: std::ops::Range<usize>| {
            let (mut all, mut off) = (0, 0);
            for y in (0..self.shape.height).step_by(TILE_H / 2) {
                let at = usize::try_from(top + y as i64).ok();
                let Some(at) = at.filter(|&at| at < self.rows) else {
                    continue;
                };
                let own = &frame.print[y * columns..][side.clone()];
                let page = &self.print[at * columns..][side.clone()];
                all += side.len();
                off += own
                    .iter()
                    .zip(page)
                    .filter(|(a, b)| a.abs_diff(**b) > PRINT_NEAR)
                    .count();
            }
            off * 20 > all
        };
        let [left, right] = still.at_side;
        [
            left.filter(|&column| is_bar(0..column)),
            right.filter(|&column| is_bar(column + 1..columns)),
        ]
    }

    /// Whether a tile of a picture at `top` tells its place. It does not where it stayed, or
    /// changes by itself, or where the page has not the page itself: what stayed in the region
    /// was drawn over it there.
    fn counts(
        &self,
        still: &Stillness,
        sides: Sides,
        top: i64,
        start: usize,
        column: usize,
    ) -> bool {
        let columns = self.shape.columns;
        // Eight rows that do not begin with a line of tiles lie on two.
        let lines = [start / TILE_H, start.div_ceil(TILE_H)];
        let tiles = lines.map(|line| line * columns + column);
        if !tiles.iter().any(|&tile| still.moved[tile])
            || tiles.iter().any(|&tile| self.restless.region(tile))
            || lines.iter().any(|&line| still.at_bar(line))
            || sides.contains(&Some(column))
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
        if probes.is_empty() {
            return true;
        }
        let head = self.head.max(still.head_ink).min(shared);
        // Half of it in sight is enough, at the page's start or the picture's end.
        let half = head + (shared - head) / 2;
        let least = probes.len().div_ceil(2);
        let foot = self.rows - end;
        let sides = self.sides(frame, still, top);
        let counts = |start: usize, column: usize| self.counts(still, sides, top, start, column);
        let same = |sheet: Sheet<'_>, place: i64| {
            let lines = sheet.lines(shape, place, (shared, usize::MAX), 1);
            let fit = fit(shape, &frame.luma, sheet, place, lines, counts);
            fit.good >= EVIDENCE && !fit.worse_than(best)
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
            self.likely(&probes, places, start..end, 25, 1, least)
                .iter()
                .any(|&(_, place)| place.abs_diff(top) > 2 && same(page, place))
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
                .any(|&(_, down)| same(own, down as i64))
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
        let places = top + 3..=end as i64 - 3 * TILE_H as i64;
        self.likely(&probes, places, self.base..end, 25, 1, 2)
            .iter()
            .any(|&(_, place)| {
                let sides = self.sides(frame, still, place);
                let counts =
                    |start: usize, column: usize| self.counts(still, sides, place, start, column);
                let lines = self.sheet().lines(shape, place, (shared, end), 1);
                let fit = fit(shape, &frame.luma, self.sheet(), place, lines, counts);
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
            .likely(&probes, places, 0..self.rows, 12, 3, probes.len() / 2)
            .iter()
            .map(|&(_, top)| self.fit_print(frame, still, top, foot))
            .filter(|fit| fit.accepted(100))
            .collect();
        let Some(best) = fits.iter().min_by_key(|fit| fit.bad * 1000 / fit.all()) else {
            return Found::Nowhere;
        };
        let rival = |fit: &Fit| fit.top.abs_diff(best.top) > 2 && !fit.worse_than(*best);
        if fits.iter().any(rival) {
            Found::Unsure
        } else {
            Found::At(best.top)
        }
    }

    /// Lays the whole print of a picture over the page's.
    fn fit_print(&self, frame: &Frame, still: &Stillness, top: i64, foot: usize) -> Fit {
        let columns = self.shape.columns;
        let sides = self.sides(frame, still, top);
        let mut tally = Tally::new(top, columns);
        // The page's first rows and its last are a header's and a footer's. The print of the very
        // first was softened without the row above it.
        let rows = still.head.max(1) as i64..(self.rows - foot) as i64;
        let mut off = vec![0u8; columns];
        let mut apart = vec![0u8; columns];
        let mut low = vec![0u8; columns];
        let mut high = vec![0u8; columns];
        for line in 0..self.shape.lines {
            let start = top + (line * TILE_H) as i64;
            if start < rows.start || start + TILE_H as i64 > rows.end || still.at_bar(line) {
                continue;
            }
            off.fill(0);
            apart.fill(0);
            low.fill(255);
            high.fill(0);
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
                    apart[i] += u8::from(a.abs_diff(b) > PRINT_SAME);
                    low[i] = low[i].min(b);
                    high[i] = high[i].max(b);
                }
            }
            for (i, &moved) in still.line(line).iter().enumerate() {
                if !moved || self.restless.region(line * columns + i) || sides.contains(&Some(i)) {
                    continue;
                }
                let laid = |off: u8| {
                    if off > 0 {
                        Laid::Against
                    } else if high[i] - low[i] > PRINT_NEAR {
                        Laid::Fits
                    } else {
                        Laid::Blank
                    }
                };
                tally.tile(i, laid(off[i]), laid(apart[i]));
            }
            tally.end_line(line * TILE_H);
        }
        // A print is no proof that what differs in a spot is not another title.
        Fit {
            spot: None,
            ..tally.finish()
        }
    }
}

/// Lays lines of tiles of a picture over a sheet, with the picture's top at row `top` of it.
/// `lines` are the rows of the picture the lines begin with, and `counts` says of such a row and
/// a column whether the tile is to be looked at.
fn fit(
    shape: Shape,
    picture: &[u8],
    sheet: Sheet<'_>,
    top: i64,
    lines: impl Iterator<Item = usize>,
    counts: impl Fn(usize, usize) -> bool,
) -> Fit {
    let mut tiles = vec![Tile::default(); shape.columns];
    let mut looked = Vec::with_capacity(shape.columns);
    let most = lines.size_hint().1.unwrap_or(shape.lines + 1);
    let mut tally = Tally::new(top, shape.columns);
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
        for &column in &looked {
            let sum = tiles[column].sum();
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
            tally.tile(column, near, if sum.apart { other } else { same });
        }
        tally.end_line(start);
        // It will not be accepted, and most places are not.
        let [fit, _] = &tally.fits;
        if fit.against > 2 * EVIDENCE && !mostly_whole(most - (fit.lines - fit.whole), most) {
            break;
        }
    }
    tally.finish()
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
    /// Tiles that are the same to the pixel, in lines that are not shifted.
    to_pixel: usize,
}

impl Tally {
    fn new(top: i64, columns: usize) -> Self {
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
            to_pixel: 0,
        }
    }

    /// Adds a tile: what it comes to with room for rounding, and without.
    fn tile(&mut self, column: usize, near: Laid, exact: Laid) {
        if near != Laid::Blank || exact != Laid::Blank {
            self.line.push((column, [near, exact]));
        }
    }

    /// Ends the line of tiles that begins at row `start` of the picture.
    fn end_line(&mut self, start: usize) {
        if self.line.is_empty() {
            return;
        }
        let at = start / TILE_H;
        // The page holds rows of several pictures, of which some may lie a part of a pixel off
        // this one. Such a line is off as a whole.
        let exact = self.line.iter().filter(|(_, l)| l[1] == Laid::Fits).count();
        let shifted = self.line.len() >= SPOT && exact * 5 < self.line.len() * 4;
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
            fit.lines += 1;
            if let Some([count, first, last]) = against {
                fit.against += count;
                fit.in_line = fit.in_line.max(count);
                let [top, _, left, right] = fit.spot.unwrap_or([at, at, first, last]);
                fit.spot = Some([top, at, left.min(first), right.max(last)]);
            } else {
                fit.whole += 1;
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
                if high >= PICTURE && wide > WIDE {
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
