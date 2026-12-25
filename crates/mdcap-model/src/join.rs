//! Joins the pictures of a region that scrolls into one tall picture.
//!
//! The caller passes in what the region shows, again and again, while the user scrolls. Each
//! picture is looked up in the page joined so far, and what it shows below the page's end is
//! added. Nothing is added on a guess: a picture that fits in two places, or shows too little
//! to be placed, is left out, and the next one is tried. A picture that fits nowhere is
//! [`Step::Lost`]; the page stays as it is until a picture fits again.
//!
//! A picture is compared in tiles of 16 by 8 pixels, on its brightness. Most programs move a
//! page by whole pixels. Once one has, a picture must lie on the page to the pixel: the numbers
//! by which the rows of a list are told apart differ in no more than that. Four things in it are
//! not the page moving, and each has its own answer:
//!
//! - **What stays where it is** while the rest moves (a header, a footer, a side column) is
//!   told by comparing with the last picture placed. Such tiles say nothing about the place, as
//!   long as they are in one piece: single digits that stay do say that the page did not move
//!   to where others stand.
//! - **The row under the pointer** is shaded, and stays where the pointer is while the page
//!   moves. The page keeps such a row here and there. The shade is measured on the paper of a
//!   row and taken off before anything in it is compared; what is left at its two ends or
//!   around it, a bar or a line, is not looked at.
//! - **What changes by itself** (a caret, a clock, a moving picture) is learned while the region
//!   does not move, and is not looked at. Only a small spot, or one piece of the region that
//!   goes on changing, counts as that: the numbers and titles by which look-alike rows are told
//!   apart also change where they stand when the user jumps by whole rows. A spot of a digit or
//!   two that was not learned is let pass, and so is something that came where nothing was, as a picture that
//!   loads late does. Anything more, and the picture is not placed: it may as well be another
//!   row of the same table.
//! - **What repeats** (table rows, lines of dashes, empty paper) fits in more than one place.
//!   A second place that fits about as well makes the picture [`Step::Unsure`], and so does a
//!   part shared with the page that is found again elsewhere.
//!
//! [`Step::Still`] and [`Step::Back`] say that what the region shows is in the page, so they
//! take as much proof as adding to it. Where that is missing the answer is [`Step::Unsure`] or
//! [`Step::Lost`], and the user is told to scroll back: a stretch that is missing is never
//! passed over in silence.
//!
//! The page's rows are taken again from each picture that extends it, from a third of the way
//! down. A row therefore ends up as it looked in the middle of the region, not at its lower
//! edge: a footer, a floating button or an empty frame of a picture still loading is painted
//! over by the next one, and the last picture's footer stays, once, at the end. The header is
//! there once because only the first picture's top is ever used.
//!
//! Rows that no later picture can change are handed to the caller ([`Joiner::settled`]) and
//! then forgotten here, except for a small print of them by which a place further up is still
//! recognised. Memory stays at a few pictures, however long the page gets.
//!
//! Only downward scrolling adds to the page. Rows above the place where the user began are
//! not taken.

mod mini;
mod place;
#[cfg(test)]
mod tests;

pub use mini::{Mini, Part};

use place::{Frame, Restless, Shape, Stillness};
use std::ops::Range;

/// The smallest region that can be joined, in device pixels: less than this shows too little
/// to recognise a place by.
pub const MIN_WIDTH: usize = 64;
/// See [`MIN_WIDTH`].
pub const MIN_HEIGHT: usize = 64;

/// How often a region must change where it stands before that is a part of it that moves by
/// itself, and how many pictures may pass from one change to the next.
const STIRS: u8 = 4;
const STIRS_WITHIN: u8 = 8;

/// How large a page may get. It ends there and says so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub rows: usize,
    pub pixels: usize,
}

impl Limits {
    /// Below what the library reads back as one picture (67 million pixels), and few enough
    /// rows for the programs a picture is pasted into, many of which stop at 32,767.
    pub const PRODUCT: Self = Self {
        rows: 32_000,
        pixels: 50_000_000,
    };

    fn rows_at(self, width: usize) -> usize {
        self.rows.min(self.pixels / width.max(1))
    }
}

/// What one picture came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The first picture. It is the page so far.
    Started,
    /// The region did not move.
    Still,
    /// The page grew by this many rows.
    Joined(usize),
    /// The region shows a part that is already joined, or lies above the start.
    Back,
    /// Too little to tell the place by, or more than one place fits.
    Unsure,
    /// The region shows nothing that is joined.
    Lost,
    /// The page is as large as it may get.
    Full,
}

/// One page being joined.
pub struct Joiner {
    shape: Shape,
    most: usize,
    /// How many rows the page has.
    rows: usize,
    /// The page's row at the start of `pixels` and `luma`.
    base: usize,
    pixels: Vec<u32>,
    luma: Vec<u8>,
    /// The print of every row of the page: a byte for each tile column.
    print: Vec<u8>,
    /// The mark of every row, by which one is told from another that has the same print.
    mark: Vec<u8>,
    /// Rows the caller has taken.
    written: usize,
    /// The last picture that was placed, and the page's row at its top.
    anchor: Frame,
    top: i64,
    /// The brightness of the last picture, when that one was not placed.
    seen: Option<Vec<u8>>,
    /// The page's row at the top of the region now, as far as it is known.
    place: i64,
    /// How many rows of the region a header takes, as far as it is known.
    head: usize,
    /// The most rows a header ever took. The page's first rows still show it.
    first_head: usize,
    /// How many of the page's last rows may show a footer instead of the page.
    foot: usize,
    /// The place was lost, and nothing was placed since.
    strayed: bool,
    /// Whether the page moved by whole pixels the last time it moved.
    to_pixel: Option<bool>,
    /// Which tile columns stay where they are while the page moves, once it has moved.
    sides: Vec<bool>,
    restless: Restless,
    /// How often the region changed where it stands, in a row, and the pictures since that
    /// were the same.
    stirred: (u8, u8),
    step: Step,
    changed: Range<usize>,
}

impl Joiner {
    /// Starts a page for a region of this size, or `None` for one too small to recognise a
    /// place by, or larger than the page may get.
    pub fn new(width: usize, height: usize, limits: Limits) -> Option<Self> {
        let most = limits.rows_at(width);
        (width >= MIN_WIDTH && height >= MIN_HEIGHT && height <= most).then(|| Self {
            shape: Shape::new(width, height),
            most,
            rows: 0,
            base: 0,
            pixels: Vec::new(),
            luma: Vec::new(),
            print: Vec::new(),
            mark: Vec::new(),
            written: 0,
            anchor: Frame::default(),
            top: 0,
            seen: None,
            place: 0,
            head: 0,
            first_head: 0,
            foot: 0,
            strayed: false,
            to_pixel: None,
            sides: Vec::new(),
            restless: Restless::default(),
            stirred: (0, 0),
            step: Step::Started,
            changed: 0..0,
        })
    }

    /// Takes one picture of the region: its rows from the top, as XRGB words whose upper byte
    /// is not looked at.
    ///
    /// # Panics
    /// When the picture has another size than the region.
    pub fn push(&mut self, picture: &[u32]) -> Step {
        assert_eq!(picture.len(), self.shape.width * self.shape.height);
        self.changed = 0..0;
        if self.step == Step::Full {
            return Step::Full;
        }
        let frame = Frame::read(self.shape, picture);
        self.step = if self.rows == 0 {
            self.write(0, 0..self.shape.height, picture, &frame);
            self.anchor = frame;
            Step::Started
        } else if self.seen.as_ref().unwrap_or(&self.anchor.luma) == &frame.luma {
            self.stirred.1 = self.stirred.1.saturating_add(1);
            match self.step {
                Step::Started | Step::Joined(_) => Step::Still,
                step => step,
            }
        } else {
            self.find(picture, frame)
        };
        self.step
    }

    fn find(&mut self, picture: &[u32], frame: Frame) -> Step {
        let still = Stillness::between(self.shape, &frame, &self.anchor, [self.head, self.foot]);
        let foot = still.foot.max(self.foot);
        match self.locate(&frame, &still, foot) {
            place::Found::At(top, _) if self.is_torn(&frame, &still, top) => {
                self.unplaced(frame, Step::Unsure)
            }
            place::Found::At(top, exact) => {
                if top != self.top {
                    self.stirred = (0, 0);
                    self.to_pixel = Some(exact);
                    if exact {
                        self.sides = self.side_columns(&frame, &still, top);
                    }
                }
                self.land(top, picture, frame, &still, foot)
            }
            place::Found::Unsure => self.unplaced(frame, Step::Unsure),
            // What only changed in a spot is learned, and what goes on changing, and nothing
            // else is. The column that tells one row of a table from another also changes where
            // it stands when the user jumps to other rows, and once that is not looked at any
            // more, any row fits.
            place::Found::Nowhere
                if !self.tail_tore(&frame, &still)
                    && (still.same_page() || self.goes_on(&still)) =>
            {
                self.place = self.top;
                self.restless.learn(self.shape, &still, self.top);
                self.land(self.top, picture, frame, &still, foot)
            }
            place::Found::Nowhere if still.blank() => self.unplaced(frame, Step::Unsure),
            place::Found::Nowhere => match self.recognise(&frame, &still, foot) {
                place::Found::At(top, _) => {
                    self.place = top;
                    // Past the page's end it would be added, and for that it is not sure.
                    let past = top + self.shape.height as i64 > self.rows as i64;
                    self.unplaced(frame, if past { Step::Unsure } else { Step::Back })
                }
                place::Found::Unsure => self.unplaced(frame, Step::Unsure),
                // Much of it changed where it stands. That may be a picture that loaded, and it
                // may be another part of a page of look-alike rows.
                place::Found::Nowhere if still.in_place() => self.unplaced(frame, Step::Unsure),
                place::Found::Nowhere => self.unplaced(frame, Step::Lost),
            },
        }
    }

    /// Whether the region changes again and again and stands still otherwise, as with a moving
    /// picture in it. A jump to other rows changes it once.
    fn goes_on(&mut self, still: &Stillness) -> bool {
        let (times, since) = self.stirred;
        let again = if since <= STIRS_WITHIN { times + 1 } else { 1 };
        self.stirred = (
            if still.one_piece() {
                again.min(STIRS)
            } else {
                0
            },
            0,
        );
        // A small spot is known sooner: a new title or row is no such spot three times.
        self.stirred.0 == STIRS || self.stirred.0 + 1 == STIRS && still.small_piece()
    }

    fn unplaced(&mut self, frame: Frame, step: Step) -> Step {
        self.strayed |= step == Step::Lost;
        self.seen = Some(frame.luma);
        step
    }

    /// The region shows the page from row `top` on.
    fn land(
        &mut self,
        top: i64,
        picture: &[u32],
        frame: Frame,
        still: &Stillness,
        foot: usize,
    ) -> Step {
        let height = self.shape.height;
        let third = height / 3;
        let end = top + height as i64;
        let moved = top != self.top;
        self.place = top;
        let step = if end < self.rows as i64 {
            Step::Back
        } else {
            // The page's end is on screen, so its top row is too and `top` is not negative.
            let top = top as usize;
            let added = top + height - self.rows;
            let from = if self.rows == height && added == 0 {
                0
            } else if added == 0 {
                third
            } else {
                // Everything the page has from under a footer is taken again.
                let clean = self.rows - foot - top;
                let head = if still.head <= clean {
                    still.head
                } else {
                    still.head_ink
                };
                third.min(clean).max(head).min(self.rows - top)
            };
            let to = height.min(self.most - top);
            self.write(top + from, from..to, picture, &frame);
            if moved {
                self.head = still.head_ink;
                self.first_head = self.first_head.max(still.head);
                self.foot = still.foot;
            }
            if to < height {
                Step::Full
            } else if added == 0 {
                Step::Still
            } else {
                Step::Joined(added)
            }
        };
        self.anchor = frame;
        self.top = top;
        self.seen = None;
        self.strayed = false;
        step
    }

    /// Puts rows of a picture into the page at `at`, over what is there and past its end.
    fn write(&mut self, at: usize, rows: Range<usize>, picture: &[u32], frame: &Frame) {
        let (width, columns) = (self.shape.width, self.shape.columns);
        let end = at + rows.len();
        let kept = at - self.base;
        self.pixels.truncate(kept * width);
        self.pixels
            .extend_from_slice(&picture[rows.start * width..rows.end * width]);
        self.luma.truncate(kept * width);
        self.luma
            .extend_from_slice(&frame.luma[rows.start * width..rows.end * width]);
        self.print.truncate(at * columns);
        self.print
            .extend_from_slice(&frame.print[rows.start * columns..rows.end * columns]);
        self.mark.truncate(at * columns);
        self.mark
            .extend_from_slice(&frame.mark[rows.start * columns..rows.end * columns]);
        self.restless.grow(self.shape, end);
        self.changed = at..end;
        self.rows = end;
    }

    /// The width of the page.
    pub fn width(&self) -> usize {
        self.shape.width
    }

    /// The height of the page so far.
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// The page's row at the top of the region, as far as it is known. It is negative above
    /// the place where the user began.
    pub fn place(&self) -> i64 {
        self.place
    }

    /// The last picture's outcome.
    pub fn step(&self) -> Step {
        self.step
    }

    /// The rows of the page the last picture changed or added.
    pub fn changed(&self) -> Range<usize> {
        self.changed.clone()
    }

    /// One row of the page, while it is still held here. Every row in [`Joiner::changed`] is.
    pub fn row(&self, y: usize) -> Option<&[u32]> {
        let start = y.checked_sub(self.base)? * self.shape.width;
        self.pixels.get(start..start + self.shape.width)
    }

    /// The rows after those already taken that no later picture can change. Store them, and
    /// call [`Joiner::took_settled`].
    pub fn settled(&self) -> &[u32] {
        self.held(self.written..self.settled_end())
    }

    /// The rows of [`Joiner::settled`] are stored and need not be held any longer.
    pub fn took_settled(&mut self) {
        self.written = self.settled_end();
        let height = self.shape.height;
        let base = self.written.min(self.rows.saturating_sub(2 * height));
        // Moved together, so that not every picture moves the rows that stay.
        if base >= self.base + height {
            let drop = (base - self.base) * self.shape.width;
            self.pixels.drain(..drop);
            self.luma.drain(..drop);
            self.base = base;
        }
    }

    /// Every row not yet taken: the end of the page, once no more pictures come.
    pub fn rest(&self) -> &[u32] {
        self.held(self.written..self.rows)
    }

    fn settled_end(&self) -> usize {
        let height = self.shape.height;
        if self.rows <= height {
            // The first picture is still replaced as a whole while nothing has moved.
            return 0;
        }
        // The next picture's top is above the page's last `height` rows, and it is written
        // from a third of the way down at the earliest, or from under the footer, which is
        // never more than half of it.
        (self.rows - (height - height / 3)).max(self.written)
    }

    fn held(&self, rows: Range<usize>) -> &[u32] {
        let width = self.shape.width;
        &self.pixels[(rows.start - self.base) * width..(rows.end - self.base) * width]
    }
}
