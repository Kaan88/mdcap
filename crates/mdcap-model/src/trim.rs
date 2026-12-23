//! The trim of a recording: which pieces of it are kept, the undo history of edits to them, and
//! the text of `cuts.txt`. Nothing here reads a file or a clock; the editor passes positions in
//! and saves what [`Trim::saved`] gives.
//!
//! # Model
//!
//! Times are 100 ns units on the movie timeline. The kept pieces are `[start, end)` ranges,
//! in order, with a gap between each two (a gap is a piece cut from the middle). The outer
//! edges, the start of the first piece and the end of the last, are the in and out points the
//! handles and `I`/`O` move, as with a single range. Moving an edge into a gap puts back the
//! part of the gap inside the new edges: the picture on screen at `I` stays in the clip.
//!
//! A piece is cut from the middle by marking it (`Shift+I`, `Shift+O`) and cutting (`X`).
//! The marks are not part of the trim and are not saved. Putting a cut piece back is undo, or
//! [`Trim::restore`] at a position in it.
//!
//! # `cuts.txt`
//!
//! ```text
//! mdcap-cuts 2
//! keep 12000000 56000000
//! keep 80000000 95000000
//! ```
//!
//! A header line, then one `keep START END` line per kept piece, in 100 ns units. Blank lines
//! and `#` comments are ignored. A single piece is written with the version 1 header, which
//! mdcap 0.2.0 reads; several pieces need version 2. Version 1 holds exactly one piece.
//! Version 2 holds one or more, read in any order; pieces that overlap or touch are read as one,
//! so a hand edit cannot make a trim the editor would not.

use std::collections::VecDeque;

/// The shortest kept range: 10 ms.
pub const MIN_SPAN: i64 = 100_000;
/// How many edits Ctrl+Z can take back.
pub const UNDO_DEPTH: usize = 100;
const HEADER_ONE: &str = "mdcap-cuts 1";
const HEADER_MANY: &str = "mdcap-cuts 2";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub start: i64,
    pub end: i64,
}

impl Range {
    pub fn contains(self, pts: i64) -> bool {
        pts >= self.start && pts < self.end
    }

    pub fn len(self) -> i64 {
        self.end - self.start
    }

    pub fn is_empty(self) -> bool {
        self.end <= self.start
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    Start,
    End,
}

/// The editable kept pieces with their undo history.
#[derive(Debug)]
pub struct Trim {
    duration: i64,
    /// In order, each non-empty, with a gap between each two. Never empty.
    kept: Vec<Range>,
    undo: VecDeque<Vec<Range>>,
    redo: Vec<Vec<Range>>,
    /// The pieces when a handle drag began; it becomes one undo step when the drag ends.
    grab: Option<Vec<Range>>,
    /// The piece marked for a cut, by its start and its end, either set first.
    marks: (Option<i64>, Option<i64>),
}

impl Default for Trim {
    fn default() -> Self {
        Self::new(0, None)
    }
}

impl Trim {
    /// A trim of a clip `duration` long. A saved range is clamped to the clip; one that is
    /// empty after clamping (the file belongs to a longer clip) is ignored.
    pub fn new(duration: i64, saved: Option<Range>) -> Self {
        Self::with_kept(duration, saved.as_slice())
    }

    /// A trim of a clip `duration` long keeping the saved pieces, clamped to the clip, in order
    /// and joined where they overlap or touch. With none left, the whole clip is kept.
    pub fn with_kept(duration: i64, saved: &[Range]) -> Self {
        let duration = duration.max(0);
        let clamped: Vec<Range> = saved
            .iter()
            .map(|r| Range {
                start: r.start.clamp(0, duration),
                end: r.end.clamp(0, duration),
            })
            .collect();
        let mut kept = normalize(&clamped);
        if kept.is_empty() {
            kept.push(Range {
                start: 0,
                end: duration,
            });
        }
        Self {
            duration,
            kept,
            undo: VecDeque::new(),
            redo: Vec::new(),
            grab: None,
            marks: (None, None),
        }
    }

    pub fn duration(&self) -> i64 {
        self.duration
    }

    /// The outer edges: the start of the first kept piece and the end of the last. Playback
    /// starts and stops here.
    pub fn range(&self) -> Range {
        Range {
            start: self.kept[0].start,
            end: self.kept[self.kept.len() - 1].end,
        }
    }

    /// The kept pieces, in order.
    pub fn kept(&self) -> &[Range] {
        &self.kept
    }

    /// The pieces cut from the middle, in order: the gaps between kept pieces.
    pub fn holes(&self) -> Vec<Range> {
        self.kept
            .windows(2)
            .map(|w| Range {
                start: w[0].end,
                end: w[1].start,
            })
            .collect()
    }

    /// How long the kept pieces last together.
    pub fn kept_len(&self) -> i64 {
        self.kept.iter().map(|r| r.len()).sum()
    }

    pub fn is_full(&self) -> bool {
        self.kept
            == [Range {
                start: 0,
                end: self.duration,
            }]
    }

    /// Whether a position is in a kept piece.
    pub fn keeps(&self, pts: i64) -> bool {
        let i = self.kept.partition_point(|r| r.end <= pts);
        self.kept.get(i).is_some_and(|r| r.contains(pts))
    }

    /// Where playback goes on from a position in a piece cut from the middle: the start of the
    /// next kept piece. `None` in a kept piece, before the in point and at or after the out
    /// point.
    pub fn resume_at(&self, pts: i64) -> Option<i64> {
        let i = self.kept.partition_point(|r| r.end <= pts);
        match (i.checked_sub(1), self.kept.get(i)) {
            (Some(_), Some(next)) if pts < next.start => Some(next.start),
            _ => None,
        }
    }

    /// What goes in `cuts.txt`: `None` (no file) when the whole clip is kept.
    pub fn saved(&self) -> Option<Vec<Range>> {
        (!self.is_full()).then(|| self.kept.clone())
    }

    fn span(&self) -> i64 {
        MIN_SPAN.min(self.duration)
    }

    fn commit(&mut self, new: Vec<Range>) -> bool {
        if new == self.kept {
            return false;
        }
        let old = std::mem::replace(&mut self.kept, new);
        self.undo.push_back(old);
        if self.undo.len() > UNDO_DEPTH {
            self.undo.pop_front();
        }
        self.redo.clear();
        true
    }

    pub fn set_in(&mut self, t: i64) -> bool {
        self.set_edge(Handle::Start, t, self.span())
    }

    pub fn set_out(&mut self, t: i64) -> bool {
        self.set_edge(Handle::End, t, self.span())
    }

    /// Moves the in or out point to `t`, keeping at least `span` between them. Crossing the
    /// opposite edge resets it to the corresponding clip edge. Pieces cut from the middle
    /// stay cut where they are still between the edges.
    pub fn set_edge(&mut self, handle: Handle, t: i64, span: i64) -> bool {
        let span = span.min(self.duration);
        let range = self.range();
        let outer = match handle {
            Handle::Start => {
                let start = t.clamp(0, self.duration - span);
                let end = if range.end - start < span {
                    self.duration
                } else {
                    range.end
                };
                Range { start, end }
            }
            Handle::End => {
                let end = t.clamp(span, self.duration);
                let start = if end - range.start < span {
                    0
                } else {
                    range.start
                };
                Range { start, end }
            }
        };
        let new = reshape(&self.kept, outer);
        self.commit(new)
    }

    /// A handle drag begins: all its moves are one undo step.
    pub fn begin_drag(&mut self) {
        if self.grab.is_none() {
            self.grab = Some(self.kept.clone());
        }
    }

    /// A handle is dragged to `t`. Handles never cross, and the range always holds a
    /// picture: `limit` is the furthest the handle may go (the last picture before the out
    /// point for the in handle, the end of the first picture after the in point for the out
    /// handle). Without picture data (`None`), a minimum span of 10 ms is kept. Gaps the
    /// handle passes over are put back, and cut again if it is dragged back over them.
    pub fn drag(&mut self, handle: Handle, t: i64, limit: Option<i64>) {
        let Some(grab) = &self.grab else {
            return;
        };
        let mut outer = self.range();
        match handle {
            Handle::Start => {
                let most = limit.unwrap_or(outer.end - self.span()).min(outer.end - 1);
                outer.start = t.clamp(0, most.max(0));
            }
            Handle::End => {
                let least = limit
                    .unwrap_or(outer.start + self.span())
                    .max(outer.start + 1)
                    .min(self.duration);
                outer.end = t.clamp(least, self.duration);
            }
        }
        self.kept = reshape(grab, outer);
    }

    /// The drag is over. Whether it changed the trim.
    pub fn end_drag(&mut self) -> bool {
        let Some(before) = self.grab.take() else {
            return false;
        };
        if before == self.kept {
            return false;
        }
        self.undo.push_back(before);
        if self.undo.len() > UNDO_DEPTH {
            self.undo.pop_front();
        }
        self.redo.clear();
        true
    }

    /// Marks where the piece to cut starts (`Handle::Start`) or ends (`Handle::End`). Not an
    /// edit: nothing changes until [`cut_marked`](Self::cut_marked).
    pub fn set_mark(&mut self, handle: Handle, t: i64) {
        let t = t.clamp(0, self.duration);
        match handle {
            Handle::Start => self.marks.0 = Some(t),
            Handle::End => self.marks.1 = Some(t),
        }
    }

    /// The marks as they were set, either missing.
    pub fn marks(&self) -> (Option<i64>, Option<i64>) {
        self.marks
    }

    /// The marked piece, when both marks are set and the start is before the end.
    pub fn marked(&self) -> Option<Range> {
        match self.marks {
            (Some(start), Some(end)) if start < end => Some(Range { start, end }),
            _ => None,
        }
    }

    pub fn clear_marks(&mut self) {
        self.marks = (None, None);
    }

    /// Cuts the marked piece. Whether the trim changed; the marks are cleared when it did.
    pub fn cut_marked(&mut self) -> bool {
        let Some(piece) = self.marked() else {
            return false;
        };
        let changed = self.cut(piece);
        if changed {
            self.clear_marks();
        }
        changed
    }

    /// Cuts a piece out of the kept pieces. A cut at an edge moves that edge. Refused (no
    /// change) when it would leave less than the minimum span kept or when it removes
    /// nothing. A cut is never made during a drag.
    pub fn cut(&mut self, piece: Range) -> bool {
        if self.grab.is_some() || piece.is_empty() {
            return false;
        }
        let mut new = Vec::with_capacity(self.kept.len() + 1);
        for &r in &self.kept {
            let before = Range {
                start: r.start,
                end: r.end.min(piece.start),
            };
            let after = Range {
                start: r.start.max(piece.end),
                end: r.end,
            };
            for part in [before, after] {
                if !part.is_empty() {
                    new.push(part);
                }
            }
        }
        let left: i64 = new.iter().map(|r| r.len()).sum();
        if new.is_empty() || left < self.span() {
            return false;
        }
        self.commit(new)
    }

    /// Puts back the piece cut from the middle at a position. Whether there was one.
    pub fn restore(&mut self, pts: i64) -> bool {
        if self.grab.is_some() {
            return false;
        }
        let i = self.kept.partition_point(|r| r.end <= pts);
        if i == 0 || i >= self.kept.len() || pts >= self.kept[i].start {
            return false;
        }
        let mut new = self.kept.clone();
        new[i - 1].end = new[i].end;
        new.remove(i);
        self.commit(new)
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// Ctrl+Z. Ignored in the middle of a drag.
    pub fn undo(&mut self) -> bool {
        if self.grab.is_some() {
            return false;
        }
        match self.undo.pop_back() {
            Some(kept) => {
                self.redo.push(std::mem::replace(&mut self.kept, kept));
                true
            }
            None => false,
        }
    }

    /// Ctrl+Y or Ctrl+Shift+Z: puts back what undo took. Any new edit forgets it.
    pub fn redo(&mut self) -> bool {
        if self.grab.is_some() {
            return false;
        }
        match self.redo.pop() {
            Some(kept) => {
                self.undo.push_back(std::mem::replace(&mut self.kept, kept));
                true
            }
            None => false,
        }
    }
}

/// The pieces of `base` between new outer edges: cut gaps stay cut, the first piece is
/// stretched to the new start and the last to the new end. Inside one gap, the new range.
fn reshape(base: &[Range], outer: Range) -> Vec<Range> {
    let mut out: Vec<Range> = base
        .iter()
        .map(|r| Range {
            start: r.start.max(outer.start),
            end: r.end.min(outer.end),
        })
        .filter(|r| !r.is_empty())
        .collect();
    let Some(last) = out.len().checked_sub(1) else {
        return vec![outer];
    };
    out[0].start = outer.start;
    out[last].end = outer.end;
    out
}

/// Ranges in order with empty ones left out and overlapping or touching ones joined.
pub fn normalize(ranges: &[Range]) -> Vec<Range> {
    let mut sorted: Vec<Range> = ranges.iter().copied().filter(|r| !r.is_empty()).collect();
    sorted.sort_unstable_by_key(|r| (r.start, r.end));
    let mut out: Vec<Range> = Vec::with_capacity(sorted.len());
    for r in sorted {
        match out.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => out.push(r),
        }
    }
    out
}

/// The text of `cuts.txt` for these kept pieces (in order, as [`Trim::saved`] gives them).
pub fn render(kept: &[Range]) -> String {
    let header = if kept.len() == 1 {
        HEADER_ONE
    } else {
        HEADER_MANY
    };
    let mut text = format!("{header}\n");
    for r in kept {
        text.push_str(&format!("keep {} {}\n", r.start, r.end));
    }
    text
}

/// Reads the text of `cuts.txt`: the kept pieces, in order, or why it is not a trim.
pub fn parse(text: &str) -> Result<Vec<Range>, String> {
    let mut lines = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    let many = match lines.next() {
        Some(HEADER_ONE) => false,
        Some(HEADER_MANY) => true,
        Some(other) => return Err(format!("unknown header {other:?}")),
        None => return Err("the file is empty".into()),
    };
    let mut found = Vec::new();
    for line in lines {
        let mut fields = line.split_whitespace();
        let (Some("keep"), Some(a), Some(b), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return Err(format!("cannot read the line {line:?}"));
        };
        let number = |s: &str| s.parse::<i64>().map_err(|_| format!("{s:?} is not a time"));
        let (start, end) = (number(a)?, number(b)?);
        if start < 0 || end <= start {
            return Err(format!("the range {start} to {end} is not valid"));
        }
        if !many && !found.is_empty() {
            return Err("more than one kept range needs the mdcap-cuts 2 header".into());
        }
        found.push(Range { start, end });
    }
    if found.is_empty() {
        return Err("no kept range".into());
    }
    Ok(normalize(&found))
}

#[cfg(test)]
#[path = "trim_tests.rs"]
mod tests;
