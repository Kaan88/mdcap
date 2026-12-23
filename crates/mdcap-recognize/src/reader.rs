//! What the user does with a recognition result: pick words by dragging, copy them, look at a
//! code, and cover what looks sensitive. State and decisions only. The editor and the overlay
//! draw it and give it points in the pixels of the picture that was read.

use std::ops::Range;

use crate::{
    Code, CodeFormat, Error, InspectedLink, LinkFlag, Point, Recognition, Rect, SensitiveError,
    SensitiveKind, TextLine, WordIndex,
};

/// How far a pointer moves before a press beside the text becomes a selection.
const SLOP: f32 = 3.;
/// Room left round a covered region, in picture pixels: glyph edges are drawn a little
/// outside the box an engine gives for a word.
const REDACTION_PAD: f32 = 2.;
/// From this many degrees on, text counts as turned: the box of a word is then an upright box
/// worked out from the angle, not one the engine measured.
const TURNED: f32 = 0.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Picked {
    Nothing,
    All,
    /// The two ends of the drag, either first.
    Words(WordIndex, WordIndex),
}

/// What a press landed on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Press {
    /// The code at this index: show its card.
    Code(usize),
    Text,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum MarkKind {
    /// A line that was read.
    Line,
    /// Selected words of a line.
    Selected,
    /// Something that looks sensitive.
    Sensitive,
    /// A line that could not be checked, or that holds a match with no certain place.
    Doubtful,
}

/// A box to draw over the picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mark {
    pub kind: MarkKind,
    pub bounds: Rect,
}

/// The boxes Redact all covers, and whether that is everything that was found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Redactions {
    pub boxes: Vec<Rect>,
    /// Why covering `boxes` is not everything. Empty only when every check finished and every
    /// match has a certain place.
    pub gaps: Vec<String>,
}

impl Redactions {
    /// What to tell the user once `boxes` were turned into redactions, or could not be.
    pub fn told(&self, applied: bool) -> String {
        let n = self.boxes.len();
        if !applied {
            return "Nothing was covered: the redactions could not be added.".into();
        }
        if self.gaps.is_empty() {
            return format!(
                "Covered {}. Reading can miss text, so check the picture before you share it.",
                places(n)
            );
        }
        // What is missing comes first: a long note is cut at its end.
        format!(
            "Not everything is covered: {}. Covered {}. Drag over what is left to cover it.",
            self.gaps.join("; "),
            places(n)
        )
    }
}

fn places(n: usize) -> String {
    counted(n, "place", "places")
}

fn counted(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// A place that looks sensitive, for a list in which the user picks what to cover.
#[derive(Clone, Debug, PartialEq)]
pub struct Piece {
    /// What it looks like: "Bank account".
    pub kind: &'static str,
    /// The words that were found there, made safe to show.
    pub text: String,
    /// The words' own box.
    pub bounds: Rect,
    /// What a redaction covers: a little more than the words.
    pub covered: Rect,
}

/// A line that was read, for a list of the text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    /// The line's words in reading order. One whose words could not be told apart has a single
    /// word that is all of it, and `whole` set.
    pub words: Vec<RowWord>,
    pub whole: bool,
    pub bounds: Option<Rect>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RowWord {
    /// The word with what the engine wrote right behind it, made safe to show.
    pub text: String,
    /// There is a space before it.
    pub spaced: bool,
    /// A redaction lies over it: its text is gone from here too.
    pub covered: bool,
}

/// What stands for words under a redaction, on the clipboard and in the list.
pub const COVERED: &str = "[redacted]";

/// The user's name for what a piece looks like.
fn kind_name(kind: SensitiveKind) -> &'static str {
    match kind {
        SensitiveKind::Email => "E-mail address",
        SensitiveKind::Phone => "Telephone number",
        SensitiveKind::Card => "Card number",
        SensitiveKind::Iban => "Bank account",
        SensitiveKind::AwsKey => "AWS key",
        SensitiveKind::GitHubToken => "GitHub token",
        SensitiveKind::SlackToken => "Slack token",
        SensitiveKind::Jwt => "Sign-in token",
        SensitiveKind::GenericSecret => "Password or key",
        SensitiveKind::Ipv4 | SensitiveKind::Ipv6 => "IP address",
        SensitiveKind::Custom(_) => "Your own pattern",
    }
}

/// What a code's card shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    /// The kind of code: "QR code".
    pub title: &'static str,
    /// The decoded text on one line, made safe to show. Copy gives the text itself.
    pub text: String,
    pub link: Option<LinkCard>,
}

/// A link before it may be opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkCard {
    /// The whole canonical target. It is what would be opened, so it is shown in full.
    pub target: String,
    /// The destination host, for a web address.
    pub host: Option<String>,
    pub warnings: Vec<&'static str>,
}

impl LinkCard {
    fn new(link: &InspectedLink) -> Option<Self> {
        // The canonical form is ASCII. Anything else could be drawn as something it is not.
        [Some(&link.target), link.host.as_ref()]
            .into_iter()
            .flatten()
            .all(|part| part.bytes().all(|b| b.is_ascii_graphic()))
            .then(|| Self {
                target: link.target.clone(),
                host: link.host.clone(),
                warnings: link.flags.iter().map(|&flag| warning(flag)).collect(),
            })
    }

    /// The target cut into rows of at most `columns` characters: together they are all of it.
    pub fn rows(&self, columns: usize) -> Vec<&str> {
        let mut rest = self.target.as_str();
        let mut rows = Vec::new();
        while !rest.is_empty() {
            let (row, after) = rest.split_at(rest.len().min(columns.max(1)));
            rows.push(row);
            rest = after;
        }
        rows
    }

    /// The host cut into rows of at most `columns` characters. The last row is as full as it
    /// can be and starts at a dot where there is one, because the end of a host says whose it
    /// is.
    pub fn host_rows(&self, columns: usize) -> Vec<&str> {
        let columns = columns.max(1);
        let mut rest = self.host.as_deref().unwrap_or_default();
        let mut rows = Vec::new();
        while !rest.is_empty() {
            let mut cut = rest.len().saturating_sub(columns);
            // A host is ASCII, as the target it is from.
            if cut > 0
                && let Some(dot) = rest[cut - 1..].find('.')
                && cut + dot < rest.len()
            {
                cut += dot;
            }
            let (before, row) = rest.split_at(cut);
            rows.insert(0, row);
            rest = before;
        }
        rows
    }
}

fn warning(flag: LinkFlag) -> &'static str {
    match flag {
        LinkFlag::Punycode => "The host is written in an encoded form of another alphabet.",
        LinkFlag::LookAlike => "The host may imitate another site's name.",
        LinkFlag::Shortener => "This is a short link: it does not say where it leads.",
        LinkFlag::UserInfo => "A name before the host can make the link look like another site.",
    }
}

/// The user's name for a kind of code.
pub(crate) fn format_name(format: CodeFormat) -> &'static str {
    match format {
        CodeFormat::QR_CODE => "QR code",
        CodeFormat::MICRO_QR_CODE | CodeFormat::RECTANGULAR_MICRO_QR_CODE => "Micro QR code",
        CodeFormat::DATA_MATRIX => "Data Matrix code",
        CodeFormat::AZTEC => "Aztec code",
        CodeFormat::PDF_417 => "PDF417 code",
        CodeFormat::MAXICODE => "MaxiCode",
        CodeFormat::EAN_8 | CodeFormat::EAN_13 => "EAN barcode",
        CodeFormat::UPC_A | CodeFormat::UPC_E => "UPC barcode",
        CodeFormat::CODE_39 | CodeFormat::CODE_93 | CodeFormat::CODE_128 => "Code barcode",
        _ => "Barcode",
    }
}

/// A finished result and what the user has picked in it.
pub struct Reader {
    found: Recognition,
    picked: Picked,
    /// Where the button went down, until it is up again.
    down: Option<Point>,
    /// What redactions made since the reading lie over.
    covered: Vec<Rect>,
}

impl Reader {
    pub fn new(found: Recognition) -> Self {
        Self {
            found,
            picked: Picked::Nothing,
            down: None,
            covered: Vec::new(),
        }
    }

    pub fn codes(&self) -> &[Code] {
        self.found.codes.as_deref().unwrap_or_default()
    }

    fn lines(&self) -> &[crate::TextLine] {
        self.found.text.as_ref().map_or(&[], |text| text.lines())
    }

    /// Whether there is any text to copy.
    pub fn has_text(&self) -> bool {
        self.lines()
            .iter()
            .any(|line| !line.text().trim().is_empty())
    }

    /// Whether the result has anything to show. Without, the view closes with
    /// [`summary`](Self::summary) as its note.
    pub fn is_empty(&self) -> bool {
        !self.has_text() && self.codes().is_empty()
    }

    /// The languages Windows could have read in, and which of them it did.
    pub fn languages(&self) -> (&[String], Option<&str>) {
        self.found.text.as_ref().map_or((&[], None), |text| {
            (&text.available, text.language.as_deref())
        })
    }

    /// The word at a point, or the nearest one with how far it is.
    fn nearest(&self, at: Point) -> Option<(WordIndex, f32)> {
        self.lines()
            .iter()
            .enumerate()
            .flat_map(|(line, text)| {
                text.words()
                    .iter()
                    .enumerate()
                    .filter(|(_, word)| word.bounds.valid())
                    .map(move |(word, value)| (WordIndex { line, word }, value.bounds))
            })
            .map(|(index, r)| {
                let dx = (r.left - at.x).max(at.x - r.right).max(0.);
                let dy = (r.top - at.y).max(at.y - r.bottom).max(0.);
                // A line above or below is further than a word on the same line.
                (index, dx.hypot(dy * 2.))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
    }

    /// Whether a press at the point picks a word.
    pub fn on_word(&self, at: Point, tolerance: f32) -> bool {
        self.nearest(at)
            .is_some_and(|(_, distance)| distance <= tolerance)
    }

    /// The code whose outline holds the point.
    pub fn code_at(&self, at: Point) -> Option<usize> {
        self.codes()
            .iter()
            .position(|code| code.quad.is_some_and(|quad| holds(quad, at)))
    }

    /// The button went down. A word under it is picked at once, as a click on it means it;
    /// beside the text the old selection goes and a drag starts a new one.
    pub fn press(&mut self, at: Point, tolerance: f32) -> Press {
        if let Some(code) = self.code_at(at) {
            self.down = None;
            return Press::Code(code);
        }
        self.down = Some(at);
        self.picked = match self.nearest(at) {
            Some((word, distance)) if distance <= tolerance => Picked::Words(word, word),
            _ => Picked::Nothing,
        };
        Press::Text
    }

    /// The pointer moved with the button down. Answers whether the selection changed.
    pub fn drag(&mut self, at: Point, unit: f32) -> bool {
        let Some(down) = self.down else {
            return false;
        };
        let before = self.picked;
        if matches!(before, Picked::Nothing) && (at.x - down.x).hypot(at.y - down.y) < SLOP * unit {
            return false;
        }
        if let (Some((from, _)), Some((to, _))) = (self.nearest(down), self.nearest(at)) {
            self.picked = Picked::Words(from, to);
        }
        self.picked != before
    }

    pub fn release(&mut self) {
        self.down = None;
    }

    pub fn dragging(&self) -> bool {
        self.down.is_some()
    }

    pub fn select_all(&mut self) {
        if self.has_text() {
            self.picked = Picked::All;
        }
    }

    pub fn has_selection(&self) -> bool {
        self.picked != Picked::Nothing
    }

    /// The selected text: everything in reading order with its line breaks, or the range.
    pub fn copy(&self) -> Option<String> {
        let text = self.found.text.as_ref().ok()?;
        match self.picked {
            Picked::Nothing => None,
            Picked::All => self.copy_all(),
            Picked::Words(..) if !self.covered.is_empty() => Some(self.copy_uncovered()),
            Picked::Words(a, b) => text.copy_words(a, b),
        }
        .filter(|text| !text.is_empty())
    }

    /// All text, selected or not.
    pub fn copy_all(&self) -> Option<String> {
        let text = self.found.text.as_ref().ok()?;
        self.has_text().then(|| {
            if self.covered.is_empty() {
                text.copy_all()
            } else {
                let lines = self.lines().iter();
                let lines = lines.map(|line| self.uncovered(line, 0..line.words().len()));
                lines.collect::<Vec<_>>().join("\n")
            }
        })
    }

    /// Tells what redactions now lie over the picture that was read, in its pixels. The words
    /// under them are no longer copied or listed.
    pub fn cover(&mut self, boxes: Vec<Rect>) {
        self.covered = boxes;
    }

    /// Whether a redaction hides a word. One that only touches the box of a word on the next
    /// line does not.
    fn hidden(&self, word: Rect) -> bool {
        let area = |r: Rect| (r.right - r.left).max(0.) * (r.bottom - r.top).max(0.);
        self.covered.iter().any(|c| {
            let both = Rect {
                left: c.left.max(word.left),
                top: c.top.max(word.top),
                right: c.right.min(word.right),
                bottom: c.bottom.min(word.bottom),
            };
            area(both) > area(word) / 4.
        })
    }

    /// The picked words' text without what is covered, one line of the picture on a line.
    fn copy_uncovered(&self) -> String {
        let lines = self.lines().iter().enumerate();
        let picked = lines.filter_map(|(i, line)| Some(self.uncovered(line, self.picked(i)?)));
        picked.collect::<Vec<_>>().join("\n")
    }

    /// Some words of a line, each run of covered ones as [`COVERED`].
    fn uncovered(&self, line: &TextLine, range: Range<usize>) -> String {
        let words = line.words().get(range.clone()).unwrap_or_default();
        if !words.iter().any(|word| self.hidden(word.bounds)) {
            return match range.len() {
                0 => line.text().into(),
                _ => line.copy_words(range.start, range.end - 1),
            };
        }
        let mut out = String::new();
        let mut under = false;
        for (i, word) in range.zip(words) {
            let hidden = self.hidden(word.bounds);
            if hidden && under {
                continue;
            }
            if !out.is_empty() && spaced(line, i) {
                out.push(' ');
            }
            out.push_str(if hidden { COVERED } else { &word.text });
            under = hidden;
        }
        out
    }

    /// The words of a line that are picked.
    pub fn picked(&self, line: usize) -> Option<Range<usize>> {
        let words = self.lines().get(line)?.words().len();
        match self.picked {
            Picked::Nothing => None,
            Picked::All => Some(0..words),
            Picked::Words(a, b) => {
                let (from, to) = (a.min(b), a.max(b));
                (from.line <= line && line <= to.line).then(|| {
                    let first = if line == from.line { from.word } else { 0 };
                    let last = if line == to.line { to.word + 1 } else { words };
                    first.min(words)..last.min(words).max(first.min(words))
                })
            }
        }
    }

    /// Picks the words from one to another, either first, as a drag through a list of the
    /// text does.
    pub fn pick(&mut self, from: WordIndex, to: WordIndex) {
        self.picked = Picked::Words(from, to);
    }

    pub fn pick_nothing(&mut self) {
        self.picked = Picked::Nothing;
    }

    /// The lines for a list of the text, in reading order.
    pub fn rows(&self) -> Vec<Row> {
        self.lines()
            .iter()
            .map(|line| Row {
                whole: line.words().is_empty(),
                bounds: line.bounds(),
                words: if line.words().is_empty() {
                    vec![RowWord {
                        text: shown(line.text()),
                        spaced: false,
                        covered: false,
                    }]
                } else {
                    let words = line.words().iter().enumerate();
                    words
                        .map(|(i, word)| {
                            let covered = self.hidden(word.bounds);
                            let text = match (covered, written(line, i)) {
                                (true, _) => COVERED,
                                (_, Some(text)) => text,
                                _ => &word.text,
                            };
                            RowWord {
                                text: shown(text),
                                spaced: i > 0 && spaced(line, i),
                                covered,
                            }
                        })
                        .collect()
                },
            })
            .collect()
    }

    /// How many words were read.
    pub fn word_count(&self) -> usize {
        let lines = self.lines().iter();
        lines.map(|l| l.text().split_whitespace().count()).sum()
    }

    /// Whether the text reads from right to left.
    pub fn right_to_left(&self) -> bool {
        self.found
            .text
            .as_ref()
            .is_ok_and(|text| text.direction == crate::Direction::RightToLeft)
    }

    /// Why the text could not be read, in the user's words, when it could not.
    pub fn text_failure(&self) -> Option<String> {
        self.found.text.as_ref().err().map(told)
    }

    /// Why codes were not looked for, when they were not.
    pub fn codes_failure(&self) -> Option<String> {
        self.found.codes.as_ref().err().map(codes_told)
    }

    /// The boxes to draw, in the order to draw them: what is on top comes last.
    pub fn marks(&self) -> Vec<Mark> {
        let mut marks: Vec<Mark> = self
            .lines()
            .iter()
            .filter_map(|line| line.bounds())
            .map(|bounds| Mark {
                kind: MarkKind::Line,
                bounds,
            })
            .collect();
        for (index, line) in self.lines().iter().enumerate() {
            let picked = self
                .picked(index)
                .map(|range| line.words().get(range).unwrap_or_default());
            let bounds = picked
                .into_iter()
                .flatten()
                .map(|word| word.bounds)
                .filter(|bounds| bounds.valid())
                .reduce(Rect::union);
            marks.extend(bounds.map(|bounds| Mark {
                kind: MarkKind::Selected,
                bounds,
            }));
        }
        if let Ok(report) = &self.found.sensitive {
            let mut doubtful: Vec<usize> = report
                .incomplete_geometry
                .iter()
                .map(|gap| gap.line)
                .chain(report.unreconciled_lines.iter().copied())
                .collect();
            doubtful.sort_unstable();
            doubtful.dedup();
            marks.extend(
                doubtful
                    .into_iter()
                    .filter_map(|line| self.lines().get(line)?.bounds())
                    .map(|bounds| Mark {
                        kind: MarkKind::Doubtful,
                        bounds,
                    }),
            );
            marks.extend(report.regions.iter().map(|region| Mark {
                kind: MarkKind::Sensitive,
                bounds: region.bounds,
            }));
        }
        marks
    }

    /// What Redact all would cover in a picture of this size, and what it would leave.
    /// `None` when the text was not checked, with [`unchecked`](Self::unchecked) saying why.
    pub fn redactions(&self, size: (u32, u32)) -> Option<Redactions> {
        self.redactions_of(size, |_| true)
    }

    /// The same for some of the [`pieces`](Self::pieces).
    pub fn redactions_of(
        &self,
        size: (u32, u32),
        picked: impl Fn(usize) -> bool,
    ) -> Option<Redactions> {
        self.found.sensitive.as_ref().ok()?;
        self.found.text.as_ref().ok()?;
        let pieces = self.pieces(size).into_iter().enumerate();
        Some(Redactions {
            boxes: pieces
                .filter(|(i, _)| picked(*i))
                .map(|(_, piece)| piece.covered)
                .collect(),
            gaps: self.gaps(),
        })
    }

    /// What looks sensitive and has a certain place in a picture of this size.
    pub fn pieces(&self, (width, height): (u32, u32)) -> Vec<Piece> {
        let (Ok(report), Ok(text)) = (&self.found.sensitive, &self.found.text) else {
            return Vec::new();
        };
        // A box from a smaller copy is only as exact as that copy's pixels.
        let pad = REDACTION_PAD.max((1. / text.scale.max(0.01)).ceil());
        let mut pieces: Vec<Piece> = Vec::new();
        for region in &report.regions {
            let b = region.bounds;
            let covered = Rect {
                left: (b.left - pad).floor().max(0.),
                top: (b.top - pad).floor().max(0.),
                right: (b.right + pad).ceil().min(width as f32),
                bottom: (b.bottom + pad).ceil().min(height as f32),
            };
            // Two rules can mark one word. One object covers it.
            if pieces.iter().any(|other| other.covered.contains(covered)) {
                continue;
            }
            pieces.retain(|other| !covered.contains(other.covered));
            let words = self.lines().get(region.line).map_or(&[][..], |l| l.words());
            let within = words.iter().filter(|word| {
                let w = word.bounds;
                let middle = Point {
                    x: (w.left + w.right) / 2.,
                    y: (w.top + w.bottom) / 2.,
                };
                (b.left..=b.right).contains(&middle.x) && (b.top..=b.bottom).contains(&middle.y)
            });
            let words: Vec<_> = within.map(|word| word.text.as_str()).collect();
            pieces.push(Piece {
                kind: kind_name(region.kind),
                text: shown(&words.join(" ")),
                bounds: b,
                covered,
            });
        }
        pieces
    }

    /// Why covering what was found is not covering everything.
    pub fn gaps(&self) -> Vec<String> {
        let mut gaps = Vec::new();
        let (Ok(report), Ok(text)) = (&self.found.sensitive, &self.found.text) else {
            return gaps;
        };
        let unplaced = report.incomplete_geometry.len();
        if unplaced > 0 {
            gaps.push(format!(
                "{} without a certain place",
                counted(unplaced, "match", "matches")
            ));
        }
        let lines = report.unreconciled_lines.len();
        if lines > 0 {
            gaps.push(format!(
                "{} could not be checked reliably",
                counted(lines, "line", "lines")
            ));
        }
        let failed = report.failed_detectors.len();
        if failed > 0 {
            gaps.push(format!("{} failed", counted(failed, "check", "checks")));
        }
        if text.scale < 1. {
            gaps.push("the picture was read at a smaller size".into());
        }
        if turned(text).is_some() {
            gaps.push("the text is turned, so its boxes are approximate".into());
        }
        gaps
    }

    /// Why sensitive text was not looked for, when it was not.
    pub fn unchecked(&self) -> Option<String> {
        match &self.found.sensitive {
            Ok(_) => None,
            Err(SensitiveError::InputLimit) => {
                Some("There is too much text to check for sensitive items.".into())
            }
            Err(SensitiveError::MatchLimit) => {
                Some("There are too many sensitive items to mark them all.".into())
            }
            Err(SensitiveError::OcrUnavailable) => {
                Some("Without the text, sensitive items cannot be found.".into())
            }
            Err(_) => Some("The check for sensitive items failed.".into()),
        }
    }

    /// The card of a code.
    pub fn card(&self, index: usize) -> Option<Card> {
        let code = self.codes().get(index)?;
        Some(Card {
            title: format_name(code.format),
            text: shown(&code.text),
            link: code.link.as_ref().and_then(LinkCard::new),
        })
    }

    /// The exact text of a code, for Copy.
    pub fn code_text(&self, index: usize) -> Option<&str> {
        self.codes().get(index).map(|code| code.text.as_str())
    }

    /// What was found, and what went wrong, in one or a few short sentences.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        // What was not checked comes first: a long note is cut at its end.
        if self.has_text() {
            if self.gaps().is_empty() {
                parts.extend(self.unchecked());
            } else {
                parts.push(
                    "Not all of it could be checked for sensitive items, so look for them \
                     yourself too."
                        .into(),
                );
            }
        }
        let codes = self.codes().len();
        match &self.found.text {
            Ok(text) if self.has_text() => {
                let lines = self
                    .lines()
                    .iter()
                    .filter(|line| !line.text().trim().is_empty())
                    .count();
                let mut found = vec![counted(lines, "line", "lines")];
                if codes > 0 {
                    found.push(counted(codes, "code", "codes"));
                }
                let sensitive = self
                    .found
                    .sensitive
                    .as_ref()
                    .map_or(0, |report| report.regions.len());
                if sensitive > 0 {
                    found.push(counted(sensitive, "sensitive item", "sensitive items"));
                }
                parts.push(format!("Found {}.", found.join(", ")));
                if let Some(angle) = turned(text) {
                    parts.push(format!(
                        "The text is turned by {:.0}°, so its outlines are approximate.",
                        // Half a degree is not "0°".
                        angle.max(1.)
                    ));
                }
                if text.scale < 1. {
                    parts.push(SMALLER.into());
                }
            }
            Ok(text) => {
                parts.push(if codes > 0 {
                    format!("Found {}. No text.", counted(codes, "code", "codes"))
                } else {
                    "No text or codes found.".into()
                });
                if text.scale < 1. {
                    parts.push(SMALLER.into());
                }
            }
            Err(error) => {
                if codes > 0 {
                    parts.push(format!("Found {}.", counted(codes, "code", "codes")));
                }
                parts.push(told(error));
            }
        }
        if let Err(error) = &self.found.codes {
            parts.push(codes_told(error));
        }
        parts.join(" ")
    }
}

const SMALLER: &str = "The picture is larger than Windows reads at once and was read at a smaller size, so small \
     text may be missing.";

/// How far the text is turned, in degrees, when that is enough to matter.
fn turned(text: &crate::Text) -> Option<f32> {
    text.angle.map(f32::abs).filter(|&angle| angle >= TURNED)
}

/// A failure in the user's words.
pub fn told(error: &Error) -> String {
    match error {
        Error::NoOcrLanguage => "Windows has no language installed that it can read text in. Add \
                                 one in Windows Settings under Time & language, Language & region."
            .into(),
        Error::OcrImageTooLarge(_) | Error::InvalidImage => {
            "The picture is too large to read: select a smaller part.".into()
        }
        Error::TimedOut | Error::Stalled | Error::Busy => {
            "Reading the text took too long and was stopped. Try again, or select a smaller part."
                .into()
        }
        Error::Cancelled => "Reading the text was stopped.".into(),
        Error::WorkerUnavailable | Error::OcrPanicked | Error::DecoderPanicked => {
            "Text recognition stopped unexpectedly. Try again.".into()
        }
        Error::CodeImageTooLarge(_) => {
            "The picture is too large to look for codes: select a smaller part.".into()
        }
        Error::PartialOcr(message) | Error::Backend(message) => {
            format!("Windows could not read the text: {}", shown(message))
        }
    }
}

fn codes_told(error: &Error) -> String {
    match error {
        Error::CodeImageTooLarge(_) => {
            "The picture is too large to look for codes: select a smaller part.".into()
        }
        _ => "Codes could not be looked for.".into(),
    }
}

/// Whether there is a space before a line's word.
fn spaced(line: &TextLine, word: usize) -> bool {
    match (line.ranges(), word.checked_sub(1)) {
        (Some(ranges), Some(before)) => line.text()[ranges[before].end..ranges[word].start]
            .chars()
            .any(char::is_whitespace),
        _ => true,
    }
}

/// A word with what the line has before the next one, and the first with what is before it.
/// `None` where the words were not matched to the line's text.
fn written(line: &TextLine, word: usize) -> Option<&str> {
    let ranges = line.ranges()?;
    let from = if word == 0 { 0 } else { ranges[word].start };
    let to = ranges.get(word + 1).map_or(line.text().len(), |r| r.start);
    Some(line.text()[from..to].trim())
}

/// Text on one line with nothing in it that moves or hides what is beside it.
fn shown(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .filter(|c| {
            !matches!(c, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{2069}' | '\u{feff}')
        })
        .collect()
}

/// Whether a clockwise or counter-clockwise quadrilateral holds a point, its edges included.
fn holds(quad: [Point; 4], at: Point) -> bool {
    let side = |a: Point, b: Point| (b.x - a.x) * (at.y - a.y) - (b.y - a.y) * (at.x - a.x);
    let sides = [0, 1, 2, 3].map(|i| side(quad[i], quad[(i + 1) % 4]));
    sides.iter().any(|&s| s != 0.)
        && (sides.iter().all(|&s| s >= 0.) || sides.iter().all(|&s| s <= 0.))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        DetectorFailure, DetectorFailureReason, Direction, IncompleteGeometry, LinkScheme,
        SensitiveKind, SensitiveRegion, SensitiveReport, Text, TextLine, Word, inspect_link,
    };

    fn rect(left: f32, top: f32, right: f32, bottom: f32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    fn at(x: f32, y: f32) -> Point {
        Point { x, y }
    }

    /// Words 10 px a character and 10 px high, each line 20 px below the last.
    fn page(lines: &[&str]) -> Text {
        let lines = lines
            .iter()
            .enumerate()
            .map(|(row, line)| {
                let top = row as f32 * 20.;
                let mut x = 0.;
                let words = line
                    .split(' ')
                    .map(|word| {
                        let left = x;
                        x += word.len() as f32 * 10. + 10.;
                        Word {
                            text: word.into(),
                            bounds: rect(left, top, x - 10., top + 10.),
                        }
                    })
                    .collect();
                TextLine::new((*line).into(), words).unwrap()
            })
            .collect();
        Text::new(None, Direction::LeftToRight, lines)
    }

    fn reader(
        text: Result<Text, Error>,
        sensitive: Result<SensitiveReport, SensitiveError>,
    ) -> Reader {
        Reader::new(Recognition {
            text,
            codes: Ok(Vec::new()),
            sensitive,
        })
    }

    fn plain(lines: &[&str]) -> Reader {
        reader(Ok(page(lines)), Ok(SensitiveReport::default()))
    }

    fn marked(reader: &Reader, kind: MarkKind) -> Vec<Rect> {
        reader
            .marks()
            .into_iter()
            .filter(|mark| mark.kind == kind)
            .map(|mark| mark.bounds)
            .collect()
    }

    #[test]
    fn a_drag_picks_words_and_copies_them_in_reading_order() {
        let mut r = plain(&["one two three", "four five", "six"]);
        assert_eq!(r.copy(), None);
        // From "two" down to "four".
        assert_eq!(r.press(at(45., 5.), 2.), Press::Text);
        assert_eq!(r.copy().as_deref(), Some("two"));
        assert!(r.drag(at(12., 24.), 1.));
        assert_eq!(r.copy().as_deref(), Some("two three\nfour"));
        assert_eq!(
            marked(&r, MarkKind::Selected),
            [rect(40., 0., 130., 10.), rect(0., 20., 40., 30.)]
        );
        // Back over the start: the range runs the other way, and nothing is left behind.
        assert!(r.drag(at(5., 5.), 1.));
        assert_eq!(r.copy().as_deref(), Some("one two"));
        r.release();
        assert!(!r.drag(at(12., 44.), 1.));
        assert_eq!(r.copy().as_deref(), Some("one two"));
        // Everything, with its line breaks.
        r.select_all();
        assert_eq!(r.copy().as_deref(), Some("one two three\nfour five\nsix"));
        assert_eq!(r.copy(), r.copy_all());
        assert_eq!(marked(&r, MarkKind::Selected).len(), 3);
    }

    #[test]
    fn a_press_beside_the_text_clears_and_only_a_real_drag_from_there_selects() {
        let mut r = plain(&["one two", "three"]);
        r.select_all();
        assert_eq!(r.press(at(200., 60.), 2.), Press::Text);
        assert!(!r.has_selection());
        assert!(!r.drag(at(201., 61.), 1.));
        assert!(!r.has_selection());
        assert!(r.drag(at(200., 5.), 1.));
        // From nearest "three" to nearest "two".
        assert_eq!(r.copy().as_deref(), Some("two\nthree"));
    }

    #[test]
    fn select_all_takes_lines_that_have_no_boxes() {
        let line = TextLine::new("words nobody placed".into(), Vec::new()).unwrap();
        let mut r = reader(
            Ok(Text::new(None, Direction::LeftToRight, vec![line])),
            Ok(SensitiveReport::default()),
        );
        assert!(!r.is_empty());
        r.press(at(5., 5.), 100.);
        r.drag(at(90., 90.), 1.);
        assert_eq!(r.copy(), None);
        r.select_all();
        assert_eq!(r.copy().as_deref(), Some("words nobody placed"));
        assert!(r.marks().is_empty());
    }

    fn code(text: &str, quad: Option<[Point; 4]>) -> Code {
        Code {
            format: CodeFormat::QR_CODE,
            text: text.into(),
            quad,
            link: inspect_link(text),
        }
    }

    #[test]
    fn a_press_on_a_code_answers_the_code_and_leaves_the_selection_alone() {
        let quad = [at(10., 50.), at(60., 60.), at(50., 110.), at(0., 100.)];
        let mut r = Reader::new(Recognition {
            text: Ok(page(&["one two"])),
            codes: Ok(vec![
                code("Wi-Fi\n\u{202e}secret", Some(quad)),
                code("https://example.test/", None),
            ]),
            sensitive: Ok(SensitiveReport::default()),
        });
        r.press(at(5., 5.), 1.);
        r.release();
        assert_eq!(r.press(at(30., 80.), 1.), Press::Code(0));
        assert!(!r.dragging());
        assert_eq!(r.copy().as_deref(), Some("one"));
        // Inside the box round the code but outside its turned outline.
        assert_eq!(r.press(at(1., 51.), 1.), Press::Text);
        let card = r.card(0).unwrap();
        assert_eq!(
            (card.title, card.text.as_str()),
            ("QR code", "Wi-Fi secret")
        );
        assert_eq!(card.link, None);
        assert_eq!(r.code_text(0), Some("Wi-Fi\n\u{202e}secret"));
        assert_eq!(
            r.card(1).unwrap().link.unwrap().target,
            "https://example.test/"
        );
        assert!(r.card(2).is_none() && r.code_text(2).is_none());
        assert!(r.summary().starts_with("Found 1 line, 2 codes."));
    }

    #[test]
    fn a_links_card_shows_all_of_the_target_with_its_host_and_every_warning() {
        let link = inspect_link("https://user@bit.ly/\u{0430}?q=1").unwrap();
        let card = LinkCard::new(&link).unwrap();
        assert_eq!(card.host.as_deref(), Some("bit.ly"));
        assert_eq!(card.warnings.len(), 2);
        for columns in [0, 1, 7, 1000] {
            let rows = card.rows(columns);
            assert_eq!(rows.concat(), link.target);
            assert!(rows.iter().all(|row| row.len() <= columns.max(1)));
        }
        // The host's end is on the last row, whole from a dot where that is possible.
        let hosted = |host: &str| LinkCard {
            target: format!("https://{host}/"),
            host: Some(host.into()),
            warnings: Vec::new(),
        };
        let host = "secure.login.bank.example.accounts.evil.test";
        for columns in [1, 9, 12, 20, 43, 44, 1000] {
            let card = hosted(host);
            let rows = card.host_rows(columns);
            assert_eq!(rows.concat(), host);
            assert!(rows.iter().all(|row| (1..=columns).contains(&row.len())));
            if columns >= 9 {
                assert!(rows.last().unwrap().ends_with("evil.test"), "{rows:?}");
            }
        }
        assert_eq!(
            hosted(host).host_rows(20),
            ["secure.", "login.bank.example.", "accounts.evil.test"]
        );
        let label = "a".repeat(60);
        assert_eq!(hosted(&label).host_rows(50), [&label[..10], &label[..50]]);
        // A target that is not plain ASCII is never offered to open.
        let odd = InspectedLink {
            scheme: LinkScheme::Https,
            target: "https://example.test/\u{202e}".into(),
            host: None,
            flags: Vec::new(),
        };
        assert_eq!(LinkCard::new(&odd), None);
    }

    fn region(kind: SensitiveKind, bounds: Rect) -> SensitiveRegion {
        SensitiveRegion {
            kind,
            bounds,
            line: 0,
        }
    }

    #[test]
    fn redact_all_covers_whole_pixels_with_room_and_one_box_for_one_word() {
        let word = rect(20.4, 20.6, 60.2, 30.1);
        let r = reader(
            Ok(page(&["a b"])),
            Ok(SensitiveReport {
                regions: vec![
                    region(SensitiveKind::Card, word),
                    region(SensitiveKind::Phone, rect(25., 21., 50., 30.)),
                    region(SensitiveKind::Email, rect(0., 0., 10., 10.)),
                ],
                ..Default::default()
            }),
        );
        let plan = r.redactions((62, 200)).unwrap();
        assert_eq!(
            plan.boxes,
            [rect(18., 18., 62., 33.), rect(0., 0., 12., 12.)]
        );
        assert!(plan.gaps.is_empty());
        assert!(plan.told(true).starts_with("Covered 2 places."));
        assert!(plan.told(false).starts_with("Nothing was covered"));
        assert_eq!(marked(&r, MarkKind::Sensitive).len(), 3);
    }

    #[test]
    fn every_line_with_a_gap_is_marked_once() {
        let gap = |line| IncompleteGeometry {
            kind: SensitiveKind::Email,
            line,
            range: 0..1,
        };
        let r = reader(
            Ok(page(&["a", "b", "c", "d"])),
            Ok(SensitiveReport {
                incomplete_geometry: vec![gap(2), gap(0), gap(2)],
                unreconciled_lines: vec![2, 3],
                ..Default::default()
            }),
        );
        assert_eq!(
            marked(&r, MarkKind::Doubtful),
            [0., 40., 60.].map(|top| rect(0., top, 10., top + 10.))
        );
    }

    /// It never says that everything is covered while any check or place is missing.
    #[test]
    fn redact_all_names_every_reason_it_is_not_complete() {
        let gap = IncompleteGeometry {
            kind: SensitiveKind::Email,
            line: 0,
            range: 0..1,
        };
        let failure = DetectorFailure {
            kind: SensitiveKind::Iban,
            reason: DetectorFailureReason::Panicked,
        };
        let cases = [
            SensitiveReport {
                incomplete_geometry: vec![gap],
                ..Default::default()
            },
            SensitiveReport {
                unreconciled_lines: vec![0, 1],
                ..Default::default()
            },
            SensitiveReport {
                failed_detectors: vec![failure],
                ..Default::default()
            },
        ];
        for (report, reason) in cases.into_iter().zip([
            "1 match without a certain place",
            "2 lines could not be checked reliably",
            "1 check failed",
        ]) {
            assert!(!report.is_complete());
            let r = reader(Ok(page(&["a b", "c"])), Ok(report));
            let plan = r.redactions((100, 100)).unwrap();
            assert_eq!(plan.gaps, [reason]);
            // What is missing comes before what was found and what was covered.
            assert!(r.summary().starts_with("Not all of it could be checked"));
            assert!(r.summary().contains("Found 2 lines."));
            let told = plan.told(true);
            assert!(
                told.starts_with(&format!("Not everything is covered: {reason}. Covered")),
                "{told}"
            );
        }
        for (angle, gaps) in [(0.49, 0), (0.5, 1), (-0.5, 1), (-12., 1), (90., 1)] {
            let mut text = page(&["a b"]);
            text.angle = Some(angle);
            let r = reader(Ok(text), Ok(SensitiveReport::default()));
            assert_eq!(r.redactions((9, 9)).unwrap().gaps.len(), gaps, "{angle}");
            assert_eq!(r.summary().starts_with("Not all"), gaps == 1);
        }
        let mut small = page(&["a b"]);
        small.scale = 0.5;
        let r = reader(Ok(small), Ok(SensitiveReport::default()));
        assert_eq!(r.redactions((9, 9)).unwrap().gaps.len(), 1);
        for error in [
            SensitiveError::InputLimit,
            SensitiveError::MatchLimit,
            SensitiveError::OcrUnavailable,
            SensitiveError::Panicked,
        ] {
            let r = reader(Ok(page(&["a"])), Err(error));
            assert!(r.redactions((9, 9)).is_none());
            assert!(r.summary().starts_with(&r.unchecked().unwrap()));
        }
    }

    #[test]
    fn every_way_to_find_nothing_has_its_own_plain_words() {
        let empty = || Ok(Text::new(None, Direction::LeftToRight, Vec::new()));
        let none = reader(empty(), Ok(SensitiveReport::default()));
        assert!(none.is_empty() && none.copy_all().is_none());
        assert_eq!(none.summary(), "No text or codes found.");
        let failed = |error| reader(Err(error), Err(SensitiveError::OcrUnavailable));
        let language = failed(Error::NoOcrLanguage);
        assert!(language.is_empty());
        assert!(language.summary().contains("Windows Settings"));
        assert!(!language.summary().contains("sensitive"));
        assert!(
            failed(Error::OcrImageTooLarge(10_000))
                .summary()
                .contains("smaller part")
        );
        assert!(
            failed(Error::Backend("0x80070005\r\nAccess is denied.".into()))
                .summary()
                .ends_with("0x80070005  Access is denied.")
        );
        let mut turned = page(&["tilted words"]);
        turned.angle = Some(-12.3);
        let turned = reader(Ok(turned), Ok(SensitiveReport::default()));
        assert!(turned.summary().contains("turned by 12°"));
        let mut small = page(&["words"]);
        small.scale = 0.4;
        let small = reader(Ok(small), Ok(SensitiveReport::default()));
        assert!(small.summary().contains("smaller size"));
        // No language, and a code: the code is still there to use.
        let r = Reader::new(Recognition {
            text: Err(Error::NoOcrLanguage),
            codes: Ok(vec![code("x", None)]),
            sensitive: Err(SensitiveError::OcrUnavailable),
        });
        assert!(!r.is_empty());
        assert!(
            r.summary()
                .starts_with("Found 1 code. Windows has no language")
        );
        let r = Reader::new(Recognition {
            text: empty(),
            codes: Err(Error::CodeImageTooLarge(9)),
            sensitive: Ok(SensitiveReport::default()),
        });
        assert!(r.summary().contains("too large to look for codes"));
        for error in [
            Error::TimedOut,
            Error::Stalled,
            Error::Cancelled,
            Error::WorkerUnavailable,
        ] {
            assert!(!told(&error).is_empty());
        }
    }

    fn piece(kind: SensitiveKind, bounds: Rect, line: usize) -> SensitiveRegion {
        SensitiveRegion { kind, bounds, line }
    }

    #[test]
    fn the_pieces_are_what_redact_all_covers_and_any_of_them_can_be_left_out() {
        let report = SensitiveReport {
            regions: vec![
                piece(SensitiveKind::Email, rect(50., 0., 140., 10.), 0),
                piece(SensitiveKind::Phone, rect(0., 20., 70., 30.), 1),
                piece(SensitiveKind::Card, rect(0., 20., 30., 30.), 1),
            ],
            ..Default::default()
        };
        let r = reader(Ok(page(&["mail me@ex.org", "+31 555"])), Ok(report));
        let size = (300, 100);
        let pieces = r.pieces(size);
        let said: Vec<_> = pieces.iter().map(|p| (p.kind, p.text.as_str())).collect();
        assert_eq!(
            said,
            [
                ("E-mail address", "me@ex.org"),
                ("Telephone number", "+31 555")
            ]
        );
        let all = r.redactions(size).unwrap();
        assert_eq!(all.boxes, [pieces[0].covered, pieces[1].covered]);
        let some = r.redactions_of(size, |i| i == 1).unwrap();
        assert_eq!(some.boxes, [pieces[1].covered]);
        assert!(r.redactions_of(size, |_| false).unwrap().boxes.is_empty());
    }

    /// Text that was covered on the picture must not leave by the clipboard.
    #[test]
    fn covered_words_are_neither_copied_nor_listed() {
        let mut r = plain(&["mail me@ex.org now", "+31 555 12", "bye"]);
        r.select_all();
        // The mail address, and the whole of the second line; it touches the third's box.
        r.cover(vec![
            rect(48., 0., 142., 12.),
            rect(0., 18., 100., 32.),
            rect(0., 18., 100., 41.),
        ]);
        let covered = "mail [redacted] now\n[redacted]\nbye";
        assert_eq!(r.copy().as_deref(), Some(covered));
        assert_eq!(r.copy_all().as_deref(), Some(covered));
        let ends = |line, word| WordIndex { line, word };
        r.pick(ends(1, 1), ends(0, 1));
        assert_eq!(r.copy().as_deref(), Some("[redacted] now\n[redacted]"));
        assert_eq!((r.picked(0), r.picked(2)), (Some(1..3), None));
        let rows = r.rows();
        assert!(rows[0].words[1].covered && rows[0].words[1].text == COVERED);
        assert!(rows[2].words.iter().all(|word| !word.covered));
        // The redaction was taken back: the text is there again.
        r.cover(Vec::new());
        assert_eq!(r.copy().as_deref(), Some("me@ex.org now\n+31 555"));
        r.pick_nothing();
        assert_eq!(r.copy(), None);
    }

    #[test]
    fn a_row_holds_every_letter_of_its_line() {
        let word = |text: &str, x: f32| Word {
            text: text.into(),
            bounds: rect(x, 0., x + 8., 10.),
        };
        let line = TextLine::new("(a) b, c".into(), vec![word("a", 0.), word("b", 20.)]).unwrap();
        let loose = TextLine::new("no boxes".into(), Vec::new()).unwrap();
        let text = Text::new(None, Direction::LeftToRight, vec![line, loose]);
        let r = reader(Ok(text), Ok(SensitiveReport::default()));
        let rows = r.rows();
        let words = |row: &Row| -> Vec<(String, bool)> {
            let words = row.words.iter();
            words.map(|w| (w.text.clone(), w.spaced)).collect()
        };
        let with = rows.iter().find(|row| !row.whole).unwrap();
        assert_eq!(words(with), [("(a)".into(), false), ("b, c".into(), true)]);
        let without = rows.iter().find(|row| row.whole).unwrap();
        assert_eq!(words(without), [("no boxes".into(), false)]);
        assert_eq!(r.word_count(), 5);
    }
}
