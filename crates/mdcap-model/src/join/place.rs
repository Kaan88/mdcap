//! Finding the place of a picture in the page joined so far.

use super::Joiner;

/// The tiles a picture is compared in.
const TILE_W: usize = 16;
const TILE_H: usize = 8;
/// How far two brightnesses may be apart and still be the same.
const NEAR: u8 = 12;
/// How many pixels of a tile may differ before the tile does.
const SPOTS: u8 = 2;
/// The least range of brightness in a tile that shows something.
const INK: u8 = 16;
/// How far two entries of a print may be apart.
const PRINT_NEAR: u8 = 10;
/// The least number of tiles, and of rows of tiles, that must fit to place a picture.
const EVIDENCE: usize = 12;
const EVIDENCE_ROWS: usize = 4;
/// The least number of rows a picture must share with the page.
const OVERLAP: usize = 32;
/// How many rows of a picture are looked up first, by their prints.
const PROBES: usize = 96;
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
                ((u32::from(r) * 77 + u32::from(g) * 150 + u32::from(b) * 29) >> 8) as u8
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
    /// Rows at the top that stayed, and the same up to the last of them that shows something.
    pub head: usize,
    pub head_ink: usize,
    /// Rows at the bottom that stayed.
    pub foot: usize,
    /// Rows of tiles that show something, and those of them that stayed whole.
    ink_lines: usize,
    whole_lines: usize,
    /// Tiles of the later picture that show something.
    ink: usize,
    /// Nearly all that changed was empty before.
    filled_in: bool,
}

impl Stillness {
    pub fn between(shape: Shape, now: &[u8], before: &[u8]) -> Self {
        let columns = shape.columns;
        let mut moved = Vec::with_capacity(shape.lines * columns);
        let mut stayed = Vec::with_capacity(shape.lines * columns);
        let mut replaced = Vec::with_capacity(shape.lines * columns);
        let mut lines = Vec::with_capacity(shape.lines);
        let (mut ink, mut ink_lines, mut whole_lines) = (0, 0, 0);
        let (mut all_changed, mut painted_over) = (0, 0);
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
            let (mut shown, mut changed) = (0, 0);
            for sum in tiles.iter().map(Tile::sum) {
                shown += usize::from(sum.shows[0] || sum.shows[1]);
                changed += usize::from(sum.differs);
                ink += usize::from(sum.shows[0]);
                painted_over += usize::from(sum.differs && sum.shows[1]);
                moved.push(sum.differs);
                stayed.push(!sum.differs && sum.shows[1]);
                replaced.push(sum.differs && sum.shows[1]);
            }
            all_changed += changed;
            if shown > 0 {
                ink_lines += 1;
                whole_lines += usize::from(changed == 0);
            }
            // One tile in a line may change by itself without the line moving.
            lines.push((changed <= 1 + columns / 32, shown > 0));
        }
        let run = |lines: &mut dyn Iterator<Item = &(bool, bool)>| {
            let (mut all, mut to_ink) = (0, 0);
            for &(stayed, shown) in lines {
                if !stayed || (all + 1) * TILE_H > shape.height / 2 {
                    break;
                }
                all += 1;
                if shown {
                    to_ink = all;
                }
            }
            // Empty lines alone are no header.
            if to_ink == 0 { (0, 0) } else { (all, to_ink) }
        };
        let (head, head_ink) = run(&mut lines.iter());
        let (foot, _) = run(&mut lines.iter().rev());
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
            ink_lines,
            whole_lines,
            ink,
            filled_in: painted_over * 4 <= all_changed,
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

    /// What changed is hardly anything, or a picture that came where nothing was. Rows of a
    /// table put beside other rows of it do not look like that.
    pub fn same_page(&self) -> bool {
        self.whole_lines * 10 >= self.ink_lines * 7 || self.filled_in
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

/// One value for each pixel column of a tile. What a tile comes to is summed up column by
/// column over its rows and only then across, which lets the compiler use vectors throughout.
type Lanes = [u8; TILE_W];

/// Two tiles laid over each other.
#[derive(Clone, Copy)]
struct Tile {
    low: [Lanes; 2],
    high: [Lanes; 2],
    /// Pixels that differ, and those of them that no part of a pixel's move explains.
    off: Lanes,
    far: Lanes,
}

/// What two tiles come to.
#[derive(Clone, Copy, Default)]
struct Sum {
    differs: bool,
    far: bool,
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
            self.off[i] += u8::from(a[i].abs_diff(b[i]) > NEAR);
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
            shows: [shows(0), shows(1)],
        }
    }
}

/// How well a picture fits at one place. Only tiles that moved and show something count.
#[derive(Clone, Copy, Debug, Default)]
struct Fit {
    top: i64,
    good: usize,
    bad: usize,
    /// Of the bad ones, those where the page shows something else, not nothing.
    against: usize,
    /// Rows of tiles with something to compare, and those without a tile against.
    lines: usize,
    whole: usize,
    /// The tiles against, as first and last line and column.
    spot: Option<[usize; 4]>,
}

impl Fit {
    fn all(self) -> usize {
        self.good + self.bad
    }

    /// The pictures show the same thing where both show something, but for one small spot. A
    /// line of a log that differs in a digit, or a card with another title, is not the same
    /// thing: what differs there is spread over the lines, or is more than a spot.
    fn same(self) -> bool {
        let all = self.all();
        self.against <= 1 + all / 50
            || self.against <= 1 + all / 20
                && self.spot.is_some_and(|[top, bottom, left, right]| {
                    let (high, wide) = (bottom + 1 - top, right + 1 - left);
                    high <= 6 && high * wide * 10 <= all
                })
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
            && self.same()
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
        self.bad > expected + 3.max(all / 100).max(expected / 2)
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
    /// Rows of the page were taken anew from row `at` on, up to `end`.
    pub fn renew(&mut self, shape: Shape, at: usize, end: usize) {
        self.page.truncate(at * shape.columns);
        self.page.resize(end * shape.columns, false);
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
        for (((low, high), counts), own) in (self.low.chunks(TILE_W))
            .zip(self.high.chunks(TILE_W))
            .zip(self.counts.chunks(TILE_W))
            .zip(print.chunks(TILE_W))
        {
            if let (Ok(low), Ok(high), Ok(counts), Ok(own)) = (
                <&Lanes>::try_from(low),
                <&Lanes>::try_from(high),
                <&Lanes>::try_from(counts),
                <&Lanes>::try_from(own),
            ) {
                for i in 0..TILE_W {
                    lanes[i] += u8::from((own[i] < low[i]) | (own[i] > high[i])) & counts[i];
                }
            } else {
                for (i, &own) in own.iter().enumerate() {
                    lanes[i] += u8::from((own < low[i]) | (own > high[i])) & counts[i];
                }
            }
        }
        lanes.iter().map(|&n| usize::from(n)).sum()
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
            if first.is_some_and(|first| off > first + 300) {
                break;
            }
            // Between two rows the print may be nearer to the wrong one of them.
            let near = [top, top - 1, top + 1];
            let tried = if off < 300 { &near[..] } else { &near[..1] };
            let found = tried.iter().find_map(|&top| {
                let counts = |start: usize, column: usize| self.counts(still, top, start, column);
                let lines = page.lines(shape, top, (shape.height, end), step);
                let fit = fit(shape, &frame.luma, page, top, lines, counts);
                let shared = (end as i64 - top).min(height) * 100 / height;
                // Once lost, it is not found again by a few lines at the page's end.
                let enough = !self.lost() || shared >= 50;
                (enough && fit.accepted(shared as usize)).then_some(fit)
            });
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
            && self.repeats(frame, still, top, shared, best)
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
        let mut found: Vec<((usize, u32), i64)> = Vec::new();
        for top in places {
            let inside = |probe: &&Probe| {
                let y = top + probe.row as i64;
                y >= rows.start as i64 && y < rows.end as i64
            };
            let (mut all, mut count) = (0, 0);
            for probe in probes.iter().filter(inside) {
                all += probe.all;
                count += 1;
            }
            if count < least.min(probes.len()) || all == 0 {
                continue;
            }
            // A few of them, from all over the picture, rule out most places.
            let (mut few, mut few_off) = (0, 0);
            for probe in probes.iter().step_by(5).filter(inside) {
                let y = (top + probe.row as i64) as usize;
                few += probe.all;
                few_off += probe.off(&self.print[y * columns..][..columns]);
            }
            if few_off * 100 > few * (percent + 6) && probes.len() >= 32 {
                continue;
            }
            let most = all * percent / 100;
            let mut off = 0;
            for probe in probes.iter().filter(inside) {
                let y = (top + probe.row as i64) as usize;
                off += probe.off(&self.print[y * columns..][..columns]);
                if off > most {
                    break;
                }
            }
            if off <= most {
                // The same number of columns fits a row or two beside the right place as well.
                let far: u32 = probes
                    .iter()
                    .filter(inside)
                    .map(|probe| {
                        let y = (top + probe.row as i64) as usize;
                        probe.distance(&self.print[y * columns..][..columns])
                    })
                    .sum();
                let rate = (off * 1000 / all, far / all as u32);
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
    fn repeats(
        &self,
        frame: &Frame,
        still: &Stillness,
        top: i64,
        shared: usize,
        best: Fit,
    ) -> bool {
        let shape = self.shape;
        let probes = probes(shape, frame, still, 0..shared, 24, true);
        if probes.is_empty() {
            return true;
        }
        // Half of it in sight is enough, at the page's start or the picture's end.
        let half = shared / 2;
        let least = probes.len().div_ceil(2);
        let counts = |start: usize, column: usize| self.counts(still, top, start, column);
        let same = |sheet: Sheet<'_>, place: i64| {
            let lines = sheet.lines(shape, place, (shared, usize::MAX), 1);
            let fit = fit(shape, &frame.luma, sheet, place, lines, counts);
            fit.good >= EVIDENCE && !fit.worse_than(best)
        };
        let page = self.sheet();
        let places = self.base as i64 - half as i64..=self.rows as i64 - half as i64;
        let in_page = self
            .likely(&probes, places, self.base..self.rows, 25, 1, least)
            .iter()
            .any(|&(_, place)| place.abs_diff(top) > 2 && same(page, place));
        let own = Sheet {
            luma: &frame.luma,
            base: 0,
            rows: shape.height,
        };
        let in_picture = |down: usize| {
            let seen = || probes.iter().filter(|p| p.row + down < shape.height);
            let all: usize = seen().map(|probe| probe.all).sum();
            let mut off = 0;
            seen().count() >= least
                && seen().all(|probe| {
                    let y = probe.row + down;
                    off += probe.off(&frame.print[y * shape.columns..][..shape.columns]);
                    off * 4 <= all
                })
                && same(own, down as i64)
        };
        in_page || (3..shape.height - half).any(in_picture)
    }

    /// Looks for a picture in the whole page by the prints alone. That is enough to say that
    /// the user scrolled back; nothing is joined by it.
    pub(super) fn recognise(&self, frame: &Frame, still: &Stillness) -> Option<i64> {
        let shape = self.shape;
        let probes = probes(shape, frame, still, 0..shape.height, 32, false);
        if probes.len() < 6 {
            return None;
        }
        let half = shape.height as i64 / 2;
        self.likely(
            &probes,
            -half..=self.rows as i64 - half,
            0..self.rows,
            12,
            3,
            probes.len() / 2,
        )
        .first()
        .map(|&(_, top)| top)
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
    let mut fit = Fit {
        top,
        ..Fit::default()
    };
    let mut tiles = vec![Tile::default(); shape.columns];
    let mut looked = Vec::with_capacity(shape.columns);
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
        let (mut good, mut bad, mut against) = (0, 0, 0);
        for &column in &looked {
            let sum = tiles[column].sum();
            if !sum.differs {
                good += usize::from(sum.shows[0] || sum.shows[1]);
                continue;
            }
            bad += 1;
            if sum.far && sum.shows[1] {
                against += 1;
                let line = start / TILE_H;
                let [top, _, left, right] = fit.spot.unwrap_or([line, line, column, column]);
                fit.spot = Some([top.min(line), line, left.min(column), right.max(column)]);
            }
        }
        if good + bad > 0 {
            fit.lines += 1;
            fit.whole += usize::from(against == 0);
            fit.good += good;
            fit.bad += bad;
            fit.against += against;
            // It will not be accepted, and most places are not.
            if fit.against > 2 * EVIDENCE + fit.all() / 10 {
                break;
            }
        }
    }
    fit
}
