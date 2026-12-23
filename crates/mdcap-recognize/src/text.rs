use std::{
    collections::{BTreeMap, HashMap},
    ops::Range,
};

use crate::{Control, Error, GrayImage, Rect};

/// A replaceable OCR backend. The recognizer calls this on a worker thread.
/// Backends must observe the stop signal and retain ownership of outstanding
/// native work until it reaches a terminal state.
pub trait OcrEngine: Send + Sync + 'static {
    fn recognize(
        &self,
        image: &GrayImage,
        language: Option<&str>,
        control: &Control,
    ) -> Result<Text, Error>;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Direction {
    #[default]
    LeftToRight,
    RightToLeft,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub text: String,
    pub bounds: Rect,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextLine {
    text: String,
    words: Vec<Word>,
    spans: Vec<Range<usize>>,
    bounds: Rect,
    redaction_bounds: Vec<Option<Rect>>,
    reliable_spans: bool,
    engine_index: usize,
}

pub(crate) const MAX_ALIGNMENT_WORDS: usize = 2048;
const MAX_ALIGNMENT_LINE_BYTES: usize = 32 * 1024;
const MAX_ALIGNMENT_WORK: usize = 8 * 1024 * 1024;

pub(crate) struct AlignmentBudget<'a> {
    left: usize,
    check: &'a dyn Fn() -> Result<(), Error>,
}

impl<'a> AlignmentBudget<'a> {
    pub(crate) fn new(check: &'a dyn Fn() -> Result<(), Error>) -> Self {
        Self {
            left: MAX_ALIGNMENT_WORK,
            check,
        }
    }

    fn spend(&mut self, work: usize) -> Result<bool, Error> {
        (self.check)()?;
        if let Some(left) = self.left.checked_sub(work) {
            self.left = left;
            Ok(true)
        } else {
            self.left = 0;
            Ok(false)
        }
    }
}

impl TextLine {
    /// The engine supplies the logical line text and the geometry of words in
    /// either logical or visual order. Text is retained even if geometry cannot
    /// be proved. A backend must supply whole-word boxes in input pixels.
    pub fn new(text: String, words: Vec<Word>) -> Option<Self> {
        Self::new_checked(text, words, &mut AlignmentBudget::new(&|| Ok(())))
            .expect("an unchecked alignment has no stop signal")
    }

    pub(crate) fn new_checked(
        mut text: String,
        mut words: Vec<Word>,
        budget: &mut AlignmentBudget<'_>,
    ) -> Result<Option<Self>, Error> {
        (budget.check)()?;
        if text.is_empty() && words.is_empty() {
            return Ok(None);
        }
        let bounds = word_bounds(&words);
        let within_limits = words.len() <= MAX_ALIGNMENT_WORDS
            && text.len() <= MAX_ALIGNMENT_LINE_BYTES
            && words
                .iter()
                .fold(0usize, |n, w| n.saturating_add(w.text.len()))
                <= MAX_ALIGNMENT_LINE_BYTES;
        let missing_text = text.trim().is_empty() && !words.is_empty();
        // Inspect the native word text if the native logical text is absent,
        // while marking the line as incomplete for redaction.
        if missing_text && within_limits {
            text = words
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
        }
        let mut spans = Vec::new();
        let mut redaction_bounds = Vec::new();
        let mut reliable_spans = false;
        if within_limits
            && !missing_text
            && let Some(mut alignment) = align(&text, &words, budget)?
        {
            alignment.sort_by_key(|(range, _, _)| range.start);
            let old_words = std::mem::take(&mut words);
            let mut old_words: Vec<_> = old_words.into_iter().map(Some).collect();
            for (range, i, rect) in alignment {
                spans.push(range);
                redaction_bounds.push(Some(rect));
                words.push(old_words[i].take().unwrap());
            }
            reliable_spans = true;
        }
        Ok(Some(Self {
            text,
            words,
            spans,
            bounds,
            redaction_bounds,
            reliable_spans,
            engine_index: 0,
        }))
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// A line that another process sent, with its words and their byte ranges in `text`.
    /// Refuses ranges that are out of order, overlap, or are not whole characters of the
    /// text. It keeps no redaction coverage: suggested regions are worked out where the OCR
    /// ran, from boxes this line does not carry.
    pub(crate) fn from_ranges(text: String, words: Vec<(Range<usize>, Rect)>) -> Option<Self> {
        let mut end = 0;
        let mut spans = Vec::with_capacity(words.len());
        let mut out = Vec::with_capacity(words.len());
        for (range, bounds) in words {
            if range.start < end || range.is_empty() {
                return None;
            }
            end = range.end;
            out.push(Word {
                text: text.get(range.clone())?.to_owned(),
                bounds,
            });
            spans.push(range);
        }
        Some(Self {
            text,
            bounds: word_bounds(&out),
            redaction_bounds: vec![None; out.len()],
            words: out,
            spans,
            reliable_spans: true,
            engine_index: 0,
        })
    }

    /// The same for a line whose words could not be matched to its text.
    pub(crate) fn from_loose_words(text: String, words: Vec<Word>) -> Self {
        Self {
            text,
            bounds: word_bounds(&words),
            redaction_bounds: Vec::new(),
            words,
            spans: Vec::new(),
            reliable_spans: false,
            engine_index: 0,
        }
    }

    /// Each word's byte range in the line, when they were all matched to its text.
    pub(crate) fn ranges(&self) -> Option<&[Range<usize>]> {
        self.reliable_spans.then_some(self.spans.as_slice())
    }

    #[cfg(windows)]
    pub(crate) fn without_geometry(text: String) -> Self {
        Self {
            text,
            words: Vec::new(),
            spans: Vec::new(),
            redaction_bounds: Vec::new(),
            bounds: word_bounds(&[]),
            reliable_spans: false,
            engine_index: 0,
        }
    }

    /// Words in logical order when their alignment could be established.
    pub fn words(&self) -> &[Word] {
        &self.words
    }

    pub fn bounds(&self) -> Option<Rect> {
        self.bounds.valid().then_some(self.bounds)
    }

    pub(crate) fn geometry_complete(&self) -> bool {
        self.reliable_spans
            && self.redaction_bounds.iter().all(Option::is_some)
            && self.covers(0..self.text.len()).is_some()
    }

    pub(crate) fn bounds_for(&self, range: Range<usize>) -> Option<Rect> {
        if !self.reliable_spans {
            return None;
        }
        let (first, end) = self.covers(range)?;
        let (first, rest) = self.redaction_bounds[first..end].split_first()?;
        let mut bounds = (*first)?;
        for &word in rest {
            bounds = bounds.union(word?);
        }
        Some(bounds)
    }

    fn covers(&self, range: Range<usize>) -> Option<(usize, usize)> {
        let first = self.spans.partition_point(|span| span.end <= range.start);
        let mut covered = range.start;
        let mut end = first;
        for span in &self.spans[first..] {
            if span.start >= range.end {
                break;
            }
            if span.start > covered
                && !self.text[covered..span.start]
                    .chars()
                    .all(char::is_whitespace)
            {
                return None;
            }
            covered = span.end.min(range.end);
            end += 1;
        }
        self.text[covered..range.end]
            .chars()
            .all(char::is_whitespace)
            .then_some((first, end))
    }
    pub(crate) fn copy_words(&self, first: usize, last: usize) -> String {
        if first == 0 && last == self.words.len() - 1 {
            return self.text.clone();
        }
        match (self.spans.get(first), self.spans.get(last)) {
            (Some(a), Some(b)) => self.text[a.start..b.end].to_owned(),
            _ => self.words[first..=last]
                .iter()
                .map(|word| word.text.as_str())
                .collect::<Vec<_>>()
                .join(" "),
        }
    }
}

type AlignedWord = (Range<usize>, usize, Rect);

fn align(
    text: &str,
    words: &[Word],
    budget: &mut AlignmentBudget<'_>,
) -> Result<Option<Vec<AlignedWord>>, Error> {
    let mut labels: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, word) in words.iter().enumerate() {
        if !budget.spend(word.text.len() + 1)?
            || word.text.trim().is_empty()
            || !word.bounds.valid()
        {
            return Ok(None);
        }
        labels.entry(&word.text).or_default().push(i);
    }
    let mut labels: Vec<_> = labels.into_iter().collect();
    labels.sort_by_key(|(word, _)| (std::cmp::Reverse(word.len()), *word));
    let mut proven = BTreeMap::<usize, usize>::new();
    let mut alignment = Vec::with_capacity(words.len());
    for (word, indices) in labels {
        let mut positions = Vec::new();
        let mut cursor = 0;
        loop {
            if !budget.spend(word.len() + 1)? {
                return Ok(None);
            }
            let Some(offset) = text[cursor..].find(word) else {
                if !budget.spend(text.len() - cursor)? {
                    return Ok(None);
                }
                break;
            };
            if !budget.spend(offset)? {
                return Ok(None);
            }
            let start = cursor + offset;
            let end = start + word.len();
            // Check overlapping occurrences too. A shorter literal within a
            // previously proved longer word cannot be a separate OCR word.
            cursor = start + text[start..].chars().next().unwrap().len_utf8();
            if proven
                .range(..=start)
                .next_back()
                .is_some_and(|(&a, &b)| a <= start && b >= end && b - a > word.len())
            {
                continue;
            }
            positions.push(start..end);
            if positions.len() > indices.len() {
                return Ok(None);
            }
        }
        if positions.len() != indices.len() {
            return Ok(None);
        }
        // Repeated words can exchange boxes. Any of their occurrences must
        // cover the union of every box carrying that literal.
        let bounds = indices
            .iter()
            .map(|&i| words[i].bounds)
            .reduce(Rect::union)
            .unwrap();
        for (range, i) in positions.into_iter().zip(indices) {
            if proven
                .range(..range.end)
                .next_back()
                .is_some_and(|(_, &end)| end > range.start)
            {
                return Ok(None);
            }
            proven.insert(range.start, range.end);
            alignment.push((range, i, bounds));
        }
    }
    Ok(Some(alignment))
}

fn word_bounds(words: &[Word]) -> Rect {
    words
        .iter()
        .map(|word| word.bounds)
        .filter(|rect| rect.valid())
        .reduce(Rect::union)
        .unwrap_or(Rect {
            left: 0.,
            top: 0.,
            right: 0.,
            bottom: 0.,
        })
}
#[derive(Clone, Debug, PartialEq)]
pub struct Text {
    /// The language that the engine actually used, when available.
    pub language: Option<String>,
    pub direction: Direction,
    /// How far the engine says the text is turned, in degrees clockwise. Word boxes are then
    /// upright boxes round the turned words, larger than the words themselves.
    pub angle: Option<f32>,
    /// Every language the engine could have read in, as BCP 47 tags, for a choice.
    pub available: Vec<String>,
    /// How much smaller than the request's image the picture was when it was read: 1 when it
    /// was read at its own size.
    pub scale: f32,
    lines: Vec<TextLine>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct WordIndex {
    pub line: usize,
    pub word: usize,
}

impl Text {
    pub fn new(language: Option<String>, direction: Direction, mut lines: Vec<TextLine>) -> Self {
        for (index, line) in lines.iter_mut().enumerate() {
            line.engine_index = index;
        }
        order_positioned_runs(&mut lines, direction);
        Self {
            language,
            direction,
            angle: None,
            available: Vec::new(),
            scale: 1.,
            lines,
        }
    }

    /// Lines that are in reading order already, as another process sent them.
    pub(crate) fn in_order(
        language: Option<String>,
        direction: Direction,
        mut lines: Vec<TextLine>,
    ) -> Self {
        for (index, line) in lines.iter_mut().enumerate() {
            line.engine_index = index;
        }
        Self {
            language,
            direction,
            angle: None,
            available: Vec::new(),
            scale: 1.,
            lines,
        }
    }

    pub fn lines(&self) -> &[TextLine] {
        &self.lines
    }

    pub fn copy_all(&self) -> String {
        self.lines
            .iter()
            .map(TextLine::text)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Inclusive endpoints in reading order. The drag can start at either end.
    pub fn copy_words(&self, a: WordIndex, b: WordIndex) -> Option<String> {
        let (start, end) = (a.min(b), a.max(b));
        let first = self.lines.get(start.line)?;
        let last = self.lines.get(end.line)?;
        first.words.get(start.word)?;
        last.words.get(end.word)?;
        if start.line == end.line {
            return Some(first.copy_words(start.word, end.word));
        }

        let mut result = first.copy_words(start.word, first.words.len() - 1);
        for line in &self.lines[start.line + 1..end.line] {
            result.push('\n');
            result.push_str(line.text());
        }
        result.push('\n');
        result.push_str(&last.copy_words(0, end.word));
        Some(result)
    }

    pub(crate) fn clip_to_image(
        &mut self,
        image: &GrayImage,
        control: &Control,
    ) -> Result<(), Error> {
        let (width, height) = image.dimensions();
        // Large strip dimensions can round up in f32. Use the greatest
        // representable coordinate that actually lies inside the image.
        let image_edge = |dimension: u32| {
            let edge = dimension as f32;
            if f64::from(edge) > f64::from(dimension) {
                edge.next_down()
            } else {
                edge
            }
        };
        let frame = Rect {
            left: 0.,
            top: 0.,
            right: image_edge(width),
            bottom: image_edge(height),
        };
        let mut became_unpositioned = false;
        for line in &mut self.lines {
            control.check()?;
            let positioned = line.bounds().is_some();
            for word in &mut line.words {
                control.check()?;
                word.bounds = word.bounds.clamped_to(frame);
            }
            for bounds in &mut line.redaction_bounds {
                // A word box does not locate each glyph. If the image cuts
                // that box (or the union for repeated words), none of its spans
                // have proved full coverage.
                *bounds = bounds.filter(|rect| rect.valid() && frame.contains(*rect));
            }
            line.bounds = word_bounds(&line.words);
            became_unpositioned |= positioned && line.bounds().is_none();
        }
        if became_unpositioned {
            self.lines.sort_by_key(|line| line.engine_index);
            order_positioned_runs(&mut self.lines, self.direction);
        }
        control.check()
    }

    pub(crate) fn map_bounds(&mut self, map: impl Fn(Rect) -> Rect) {
        for line in &mut self.lines {
            for word in &mut line.words {
                if word.bounds.valid() {
                    word.bounds = map(word.bounds);
                }
            }
            for bounds in line.redaction_bounds.iter_mut().flatten() {
                *bounds = map(*bounds);
            }
            line.bounds = word_bounds(&line.words);
            line.reliable_spans &= line.words.iter().all(|word| word.bounds.valid());
        }
    }
}

fn order_positioned_runs(lines: &mut [TextLine], direction: Direction) {
    // A line without geometry anchors its original slot. Positions can only
    // determine reading order within each uninterrupted run of boxed lines.
    for run in lines.split_mut(|line| line.bounds().is_none()) {
        reading_order(run, direction, 0);
    }
}

fn reading_order(lines: &mut [TextLine], direction: Direction, depth: u8) {
    if lines.len() < 2 {
        return;
    }
    if depth < 16 {
        let typical_height = lines
            .iter()
            .map(|l| l.bounds.bottom - l.bounds.top)
            .sum::<f32>()
            / lines.len() as f32;
        lines.sort_by(|a, b| a.bounds.left.total_cmp(&b.bounds.left));
        if let Some(cut) = widest_gap(lines, |r| (r.left, r.right), typical_height * 0.85) {
            let (left, right) = lines.split_at(cut);
            let vertical_extent = |part: &[TextLine]| {
                part.iter()
                    .map(|line| line.bounds)
                    .reduce(Rect::union)
                    .unwrap()
            };
            let (a, b) = (vertical_extent(left), vertical_extent(right));
            if a.top.max(b.top) < a.bottom.min(b.bottom) {
                if direction == Direction::RightToLeft {
                    lines.rotate_left(cut);
                }
                let cut = if direction == Direction::RightToLeft {
                    lines.len() - cut
                } else {
                    cut
                };
                let (first, second) = lines.split_at_mut(cut);
                reading_order(first, direction, depth + 1);
                reading_order(second, direction, depth + 1);
                return;
            }
        }
        lines.sort_by(|a, b| a.bounds.top.total_cmp(&b.bounds.top));
        if let Some(cut) = widest_gap(lines, |r| (r.top, r.bottom), typical_height * 0.4) {
            let (first, second) = lines.split_at_mut(cut);
            reading_order(first, direction, depth + 1);
            reading_order(second, direction, depth + 1);
            return;
        }
    }
    lines.sort_by(|a, b| a.bounds.top.total_cmp(&b.bounds.top));
    // Anchor the row to the first member to keep the comparison transitive.
    let mut remaining = lines;
    while let Some(first) = remaining.first() {
        let midline = (first.bounds.top + first.bounds.bottom) * 0.5;
        let count = 1 + remaining[1..].partition_point(|line| line.bounds.top < midline);
        let (row, rest) = remaining.split_at_mut(count);
        row.sort_by(|a, b| match direction {
            Direction::LeftToRight => a.bounds.left.total_cmp(&b.bounds.left),
            Direction::RightToLeft => b.bounds.right.total_cmp(&a.bounds.right),
        });
        remaining = rest;
    }
}

fn widest_gap(
    lines: &[TextLine],
    axis: impl Fn(Rect) -> (f32, f32),
    min_gap: f32,
) -> Option<usize> {
    let mut edge = axis(lines[0].bounds).1;
    let mut best = (min_gap, None);
    for (index, line) in lines.iter().enumerate().skip(1) {
        let (start, end) = axis(line.bounds);
        if start - edge > best.0 {
            best = (start - edge, Some(index));
        }
        edge = edge.max(end);
    }
    best.1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alignment_budget_preserves_copy_text_and_checks_cancellation_mid_line() {
        let source = "alpha beta gamma";
        let words = vec![
            word("gamma", 60., 0., 20.),
            word("beta", 35., 0., 20.),
            word("alpha", 0., 0., 25.),
        ];
        let check = || Ok(());
        let mut budget = AlignmentBudget {
            left: 7,
            check: &check,
        };
        let line = TextLine::new_checked(source.into(), words.clone(), &mut budget)
            .unwrap()
            .unwrap();
        assert_eq!(line.text(), source);
        assert!(!line.geometry_complete());
        assert!(line.bounds_for(0..5).is_none());
        let calls = std::cell::Cell::new(0);
        let stop = || {
            calls.set(calls.get() + 1);
            if calls.get() == 5 {
                Err(Error::TimedOut)
            } else {
                Ok(())
            }
        };
        let result = TextLine::new_checked(source.into(), words, &mut AlignmentBudget::new(&stop));
        assert_eq!(result, Err(Error::TimedOut));
        assert_eq!(calls.get(), 5);
    }

    fn word(text: &str, x: f32, y: f32, width: f32) -> Word {
        Word {
            text: text.into(),
            bounds: Rect {
                left: x,
                top: y,
                right: x + width,
                bottom: y + 12.,
            },
        }
    }

    fn line(text: &str, x: f32, y: f32, width: f32) -> TextLine {
        TextLine::new(text.into(), vec![word(text, x, y, width)]).unwrap()
    }

    #[test]
    fn columns_with_heading_and_rtl_column_order() {
        let lines = vec![
            line("right two", 200., 85., 80.),
            line("left two", 0., 80., 80.),
            line("heading", 0., 0., 290.),
            line("right one", 200., 49., 80.),
            line("left one", 0., 45., 80.),
        ];
        assert_eq!(
            Text::new(None, Direction::LeftToRight, lines.clone()).copy_all(),
            "heading\nleft one\nleft two\nright one\nright two"
        );
        assert_eq!(
            Text::new(None, Direction::RightToLeft, lines).copy_all(),
            "heading\nright one\nright two\nleft one\nleft two"
        );
    }

    #[test]
    fn word_selections_copy_text_only_interior_lines_in_both_directions() {
        let first = TextLine::new(
            "skip start".into(),
            vec![word("skip", 0., 20., 20.), word("start", 25., 20., 25.)],
        )
        .unwrap();
        let middle = TextLine::new("Text only,  with spacing.".into(), Vec::new()).unwrap();
        let last = TextLine::new(
            "end skip".into(),
            vec![word("end", 0., 60., 20.), word("skip", 25., 60., 25.)],
        )
        .unwrap();
        let text = Text::new(None, Direction::LeftToRight, vec![first, middle, last]);
        let start = WordIndex { line: 0, word: 1 };
        let end = WordIndex { line: 2, word: 0 };
        for (a, b) in [(start, end), (end, start)] {
            assert_eq!(
                text.copy_words(a, b).as_deref(),
                Some("start\nText only,  with spacing.\nend")
            );
        }
        assert!(
            text.copy_words(start, WordIndex { line: 1, word: 0 })
                .is_none()
        );
    }

    #[test]
    fn lines_without_geometry_anchor_positioned_reading_order_runs() {
        let lines = vec![
            line("later in first run", 10., 85., 20.),
            line("earlier in first run", 10., 60., 20.),
            TextLine::new("middle anchor".into(), Vec::new()).unwrap(),
            line("positioned after middle", 10., 10., 20.),
            TextLine::new("end anchor".into(), Vec::new()).unwrap(),
        ];
        for direction in [Direction::LeftToRight, Direction::RightToLeft] {
            let text = Text::new(None, direction, lines.clone());
            assert_eq!(
                text.copy_all(),
                "earlier in first run\nlater in first run\nmiddle anchor\npositioned after middle\nend anchor"
            );
        }
    }

    #[test]
    fn copy_preserves_logical_text_and_punctuation() {
        let line = TextLine::new(
            "שלום, 123 עולם".into(),
            vec![
                word("עולם", 0., 0., 35.),
                word("123", 40., 0., 30.),
                word("שלום", 80., 0., 35.),
            ],
        )
        .unwrap();
        assert_eq!(line.words()[0].text, "שלום");
        let text = Text::new(None, Direction::RightToLeft, vec![line]);
        assert_eq!(
            text.copy_words(
                WordIndex { line: 0, word: 1 },
                WordIndex { line: 0, word: 0 }
            )
            .as_deref(),
            Some("שלום, 123")
        );
        assert_eq!(
            text.copy_words(
                WordIndex { line: 1, word: 0 },
                WordIndex { line: 0, word: 0 }
            ),
            None
        );
    }
}
