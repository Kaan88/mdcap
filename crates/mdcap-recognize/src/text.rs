use std::ops::Range;

use crate::{Control, Error, GrayImage, Rect};

/// A replaceable OCR backend. The recognizer calls this on a worker thread.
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
    spans: Vec<Option<Range<usize>>>,
    bounds: Rect,
}

impl TextLine {
    /// The engine supplies the logical line text, including its punctuation and
    /// spacing. Word boxes may arrive in logical or visual order.
    pub fn new(text: String, words: Vec<Word>) -> Option<Self> {
        let bounds = words.iter().map(|word| word.bounds).reduce(Rect::union)?;
        let mut indexed: Vec<_> = words.into_iter().map(|word| (word, None)).collect();
        let mut cursor = 0;
        for (word, span) in &mut indexed {
            if word.text.is_empty() {
                continue;
            }
            if let Some(offset) = text[cursor..].find(&word.text) {
                let start = cursor + offset;
                cursor = start + word.text.len();
                *span = Some(start..cursor);
            }
        }
        // If the native order differs from the logical order, assign the first
        // nonoverlapping occurrence of each remaining word.
        for i in 0..indexed.len() {
            if indexed[i].1.is_some() || indexed[i].0.text.is_empty() {
                continue;
            }
            indexed[i].1 = text
                .match_indices(&indexed[i].0.text)
                .find_map(|(start, word)| {
                    let end = start + word.len();
                    indexed
                        .iter()
                        .all(|(_, span)| {
                            span.as_ref()
                                .is_none_or(|span| end <= span.start || start >= span.end)
                        })
                        .then_some(start..end)
                });
        }
        indexed.sort_by_key(|(_, span)| span.as_ref().map_or(usize::MAX, |span| span.start));
        let (words, spans) = indexed.into_iter().unzip();
        Some(Self {
            text,
            words,
            spans,
            bounds,
        })
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Words in logical order, for selection and copying.
    pub fn words(&self) -> &[Word] {
        &self.words
    }

    pub fn bounds(&self) -> Rect {
        self.bounds
    }

    pub(crate) fn bounds_for(&self, range: Range<usize>) -> Rect {
        if self.spans.iter().any(Option::is_none) {
            return self.bounds;
        }
        self.spans
            .iter()
            .zip(&self.words)
            .filter(|(span, _)| {
                span.as_ref()
                    .is_some_and(|s| s.start < range.end && range.start < s.end)
            })
            .map(|(_, word)| word.bounds)
            .reduce(Rect::union)
            .unwrap_or(self.bounds)
    }

    fn copy_words(&self, first: usize, last: usize) -> String {
        if first == 0 && last == self.words.len() - 1 {
            return self.text.clone();
        }
        match (&self.spans[first], &self.spans[last]) {
            (Some(a), Some(b)) => self.text[a.start..b.end].to_owned(),
            _ => self.words[first..=last]
                .iter()
                .map(|word| word.text.as_str())
                .collect::<Vec<_>>()
                .join(" "),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Text {
    /// The language that the engine actually used, when available.
    pub language: Option<String>,
    pub direction: Direction,
    lines: Vec<TextLine>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct WordIndex {
    pub line: usize,
    pub word: usize,
}

impl Text {
    pub fn new(language: Option<String>, direction: Direction, mut lines: Vec<TextLine>) -> Self {
        reading_order(&mut lines, direction, 0);
        Self {
            language,
            direction,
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
        self.lines.get(start.line)?.words.get(start.word)?;
        self.lines.get(end.line)?.words.get(end.word)?;
        Some(
            (start.line..=end.line)
                .map(|i| {
                    let line = &self.lines[i];
                    let first = if i == start.line { start.word } else { 0 };
                    let last = if i == end.line {
                        end.word
                    } else {
                        line.words.len() - 1
                    };
                    line.copy_words(first, last)
                })
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }

    #[cfg(windows)]
    pub(crate) fn map_bounds(&mut self, map: impl Fn(Rect) -> Rect) {
        for line in &mut self.lines {
            for word in &mut line.words {
                word.bounds = map(word.bounds);
            }
            if let Some(bounds) = line
                .words
                .iter()
                .map(|word| word.bounds)
                .reduce(Rect::union)
            {
                line.bounds = bounds;
            }
        }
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
                    .map(TextLine::bounds)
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
