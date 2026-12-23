//! The text mode as the editor shows it: what was read and looks sensitive marked on the
//! picture, the review of it in a panel at the card's right, and the text bar in the dock's
//! place. A card too narrow for the panel has a sheet over the stage's foot instead, one
//! section at a time under tabs, and no bar.
//!
//! [`Found`] is what is shown, plain data made from a reading. [`Panel`] is how the user stands
//! on it: ticks, the tab, the scrolling. [`Laid::new`] places everything without a painter;
//! drawing, presses, tooltips and the accessibility tree read that. What a press does to the
//! picture is `recognise.rs`.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use mdcap_draw::{dock, icons as tools};
use mdcap_recognize::{Card, Mark, MarkKind, Piece, Point, Rect as Area, Row, WordIndex};
use mdshared_ui::{
    anim::Animator,
    check::{Tick, draw_tick},
    controls::button::{self, Kind},
    focus,
    gfx::{Face, Painter, Rect, Rgb, mix, rgb},
    glyph,
    scroll::{SmoothScroll, draw_scrollbar_animated, offset_for_thumb, scrollbar},
    segments::{SEGMENT_PAD, Segment, UNDERLINE_H, UnderlineState, draw_segments_underline},
};

use super::{look::*, parts, shell};
use crate::recognise::{CodeWords, TextMode, language_name};

/// The panel's width.
const PANEL_W: f32 = 288.;
/// The line round a piece that looks sensitive: the star's amber, deep enough for a white
/// picture.
const AMBER_DEEP: Rgb = rgb(0xC27A00);
const PIECE_H: f32 = 44.;
const HEAD_H: f32 = 28.;
const TICK: f32 = 18.;
/// Where the words of a row start, after its tick or icon.
const LEAD: f32 = 28.;
const LINE_H: f32 = 18.;
/// The lines of a code, and of what is said about it.
const CODE_LINE: f32 = 16.;
/// How long a link must have stood still in full before it can be opened: past a double click,
/// so that no press meant for something else opens it.
const OPEN_AFTER: Duration = Duration::from_millis(700);

/// The card's part under the command bar, shared between the stage and the review.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Split {
    pub stage: Rect,
    pub panel: Rect,
    /// The review is a panel at the right, not a sheet at the foot.
    pub side: bool,
}

pub(super) fn split(full: Rect) -> Split {
    let side = full.w >= shell::CARD_WIDE;
    if side {
        let stage = Rect::new(full.x, full.y, full.w - PANEL_W, full.h);
        return Split {
            stage,
            panel: Rect::new(stage.right(), full.y, PANEL_W, full.h),
            side,
        };
    }
    let h = (full.h * 0.46).round().clamp(180., 238.).min(full.h);
    let stage = Rect::new(full.x, full.y, full.w, full.h - h);
    Split {
        stage,
        panel: Rect::new(full.x, stage.bottom(), full.w, h),
        side,
    }
}

/// The sections of the review.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Tab {
    #[default]
    Sensitive,
    Codes,
    Text,
}

impl Tab {
    const ALL: [Self; 3] = [Self::Sensitive, Self::Codes, Self::Text];

    fn title(self) -> &'static str {
        match self {
            Self::Sensitive => "Looks sensitive",
            Self::Codes => "Codes",
            Self::Text => "Text",
        }
    }

    fn short(self) -> &'static str {
        match self {
            Self::Sensitive => "Sensitive",
            other => other.title(),
        }
    }
}

/// Something of the mode that can be pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Spot {
    Language,
    SelectAll,
    CopyText,
    Close,
    Tab(Tab),
    /// The tick of a piece, by its place in the list.
    Piece(usize),
    /// Takes the redaction of a piece away again.
    Undo(usize),
    /// Redacts the ticked pieces.
    Redact,
    CopyCode(usize),
    OpenCode(usize),
    /// The words that were read.
    Words,
}

impl Spot {
    /// Whether it is on the bar, or in the sheet's first row, and not in the review.
    pub fn on_bar(self) -> bool {
        matches!(
            self,
            Self::Language | Self::SelectAll | Self::CopyText | Self::Close
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Phase {
    #[default]
    Reading,
    Read,
    Failed,
}

/// A code that was found.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Code {
    pub card: Card,
    /// Its corners in the picture, when they are known.
    pub quad: Option<[Point; 4]>,
}

impl Code {
    /// "QR code · link".
    fn title(&self) -> String {
        match self.card.link {
            Some(_) => format!("{}{}link", self.card.title, super::bar::DOT),
            None => self.card.title.into(),
        }
    }

    /// The word on its tag over the picture.
    fn tag(&self) -> &'static str {
        let title = self.card.title;
        if title.contains("QR") {
            "QR"
        } else if title.contains("arcode") {
            "Barcode"
        } else {
            title.split(' ').next().unwrap_or(title)
        }
    }
}

/// What a reading came to, as it is shown.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Found {
    pub phase: Phase,
    /// The language it was read in, and all that Windows can read in.
    pub language: String,
    pub languages: Vec<String>,
    pub used: Option<usize>,
    pub pieces: Vec<Piece>,
    /// Which of them a redaction made here lies over.
    pub redacted: Vec<bool>,
    /// What stands in a section that has nothing.
    pub no_pieces: String,
    pub no_codes: String,
    pub no_text: String,
    /// Why it could not be read. An info bar says it too, but over a sheet it may not have the
    /// room.
    pub failure: String,
    /// What was not checked for sensitive text.
    pub caution: String,
    pub codes: Vec<Code>,
    pub rows: Vec<Row>,
    pub words: usize,
    pub right_to_left: bool,
}

impl Found {
    /// What the mode has read by now. `redacted` says which pieces are covered.
    pub fn of(mode: &TextMode, redacted: impl Fn(&Piece) -> bool) -> Self {
        let (tags, used) = mode.languages();
        let mut found = Self {
            language: match used {
                Some(tag) => language_name(tag),
                None if mode.failure().is_some() => "Not read".into(),
                None => "Text".into(),
            },
            languages: tags.iter().map(|tag| language_name(tag)).collect(),
            used: tags.iter().position(|tag| Some(tag.as_str()) == used),
            ..Self::default()
        };
        if mode.reading() {
            return found;
        }
        found.phase = if mode.failure().is_some() {
            Phase::Failed
        } else {
            Phase::Read
        };
        found.failure = mode.failure().unwrap_or_default();
        let Some(reader) = mode.reader() else {
            found.no_pieces = "Not checked".into();
            found.no_codes = "Not looked for".into();
            found.no_text = "Not read".into();
            return found;
        };
        found.pieces = mode.pieces();
        found.redacted = found.pieces.iter().map(redacted).collect();
        found.no_pieces = reader
            .unchecked()
            .unwrap_or_else(|| "Nothing looks sensitive".into());
        let gaps = reader.gaps();
        if !gaps.is_empty() {
            found.caution = format!(
                "Not everything could be checked: {}. Look for yourself too.",
                gaps.join("; ")
            );
        }
        found.no_codes = reader.codes_failure().unwrap_or_else(|| "No codes".into());
        found.codes = (0..reader.codes().len())
            .filter_map(|i| {
                Some(Code {
                    card: reader.card(i)?,
                    quad: reader.codes()[i].quad,
                })
            })
            .collect();
        found.no_text = match found.phase {
            Phase::Failed => "Not read",
            _ => "No text found",
        }
        .into();
        if reader.has_text() {
            found.rows = reader.rows();
            found.words = reader.word_count();
        }
        found.right_to_left = reader.right_to_left();
        found
    }

    /// In one line, for a screen reader when the reading ends.
    pub fn summary(&self) -> String {
        match self.phase {
            Phase::Reading => "Reading the text\u{2026}".into(),
            Phase::Failed => "Could not read this capture".into(),
            Phase::Read => {
                let text = match self.words {
                    0 => self.no_text.clone(),
                    n => counted(n, "word", "words"),
                };
                let codes = match self.codes.len() {
                    0 => self.no_codes.clone(),
                    n => counted(n, "code", "codes"),
                };
                let pieces = match self.pieces.len() {
                    0 => self.no_pieces.clone(),
                    1 => "1 place looks sensitive".into(),
                    n => format!("{n} places look sensitive"),
                };
                let all = [text, codes, pieces, self.caution.clone()];
                let said = all.iter().filter(|part| !part.is_empty());
                let said = said.map(|part| part.trim_end_matches('.'));
                said.collect::<Vec<_>>().join(". ")
            }
        }
    }
}

fn counted(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Measures some words: `|face, size, words| p.measure(..)`.
pub(super) type Measure<'a> = &'a mut dyn FnMut(Face, f32, &str) -> f32;

/// The read words set in lines of the review.
#[derive(Clone, Debug, Default, PartialEq)]
struct Set {
    lines: Vec<SetLine>,
    height: f32,
}

#[derive(Clone, Debug, PartialEq)]
struct SetLine {
    /// Its top, from the first line's.
    y: f32,
    /// The line of the picture it is of.
    row: usize,
    words: Vec<SetWord>,
}

/// A word, or a part of one that is wider than the review.
#[derive(Clone, Debug, PartialEq)]
struct SetWord {
    word: usize,
    text: String,
    x: f32,
    w: f32,
    covered: bool,
}

impl Set {
    fn new(found: &Found, w: f32, measure: Measure<'_>) -> Self {
        let space = measure(Face::Ui, T_META, "a a") - measure(Face::Ui, T_META, "aa");
        let mut set = Self::default();
        for (index, row) in found.rows.iter().enumerate() {
            if index > 0 && apart(&found.rows, index) {
                set.height += LINE_H;
            }
            let mut line = Vec::new();
            let mut x = 0.;
            for (word, said) in row.words.iter().enumerate() {
                for (part, text) in said.text.split(' ').enumerate() {
                    let mut text = text;
                    let mut gap = if part > 0 || said.spaced { space } else { 0. };
                    while !text.is_empty() {
                        let mut wide = measure(Face::Ui, T_META, text);
                        if x > 0. && x + gap + wide > w {
                            set.end(index, &mut line, w, found.right_to_left);
                            x = 0.;
                        }
                        if x == 0. {
                            gap = 0.;
                        }
                        let mut end = text.len();
                        if wide > w {
                            let ends = text.char_indices().map(|(i, c)| i + c.len_utf8());
                            let ends: Vec<_> = ends.collect();
                            let fits = ends
                                .partition_point(|&to| measure(Face::Ui, T_META, &text[..to]) <= w);
                            end = ends[fits.max(1) - 1];
                            wide = measure(Face::Ui, T_META, &text[..end]);
                        }
                        line.push(SetWord {
                            word,
                            text: text[..end].into(),
                            x: x + gap,
                            w: wide,
                            covered: said.covered,
                        });
                        x += gap + wide;
                        gap = 0.;
                        text = &text[end..];
                    }
                }
            }
            set.end(index, &mut line, w, found.right_to_left);
        }
        set
    }

    fn end(&mut self, row: usize, words: &mut Vec<SetWord>, w: f32, from_right: bool) {
        let mut words = std::mem::take(words);
        if from_right {
            for word in &mut words {
                word.x = w - word.x - word.w;
            }
        }
        self.lines.push(SetLine {
            y: self.height,
            row,
            words,
        });
        self.height += LINE_H;
    }

    /// The word nearest a point of the list. `None` over a line whose words are not known.
    fn at(&self, found: &Found, x: f32, y: f32) -> Option<WordIndex> {
        let past = self.lines.partition_point(|line| line.y <= y);
        let line = self.lines.get(past.saturating_sub(1))?;
        if found.rows[line.row].whole {
            return None;
        }
        let away = |word: &SetWord| (word.x - x).max(x - word.x - word.w).max(0.);
        let near = |a: &&SetWord, b: &&SetWord| away(a).total_cmp(&away(b));
        line.words.iter().min_by(near).map(|word| WordIndex {
            line: line.row,
            word: word.word,
        })
    }
}

/// Something to scroll into view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Wanted {
    Spot(Spot),
    /// A code with its buttons.
    Code(usize),
}

/// Whether a line stands apart from the one before it on the picture, as a new part of the text
/// does: further than lines that belong together, and further than its neighbours are from each
/// other, which the rows of a table are not.
fn apart(rows: &[Row], index: usize) -> bool {
    // The space above a line, in heights of the line before it.
    let above = |index: usize| {
        let last = rows.get(index.checked_sub(1)?)?.bounds?;
        let now = rows.get(index)?.bounds?;
        Some((now.top - last.bottom) / (last.bottom - last.top).max(1.))
    };
    let Some(gap) = above(index) else {
        return false;
    };
    let near = [above(index - 1), above(index + 1)].into_iter().flatten();
    let near = near.filter(|gap| *gap > 0.).fold(f32::MAX, f32::min);
    // Upwards is the top of another column.
    gap < -1.5 || gap > 0.9 && (near == f32::MAX || gap > 1.3 * near)
}

/// How the user stands on what was found.
pub(super) struct Panel {
    pub found: Arc<Found>,
    /// Which pieces Redact covers.
    pub ticks: Vec<bool>,
    pub tab: Tab,
    /// The code chosen on the picture.
    pub code: Option<usize>,
    /// Where a drag through the words began.
    pub from: Option<WordIndex>,
    /// What the next layout scrolls into view.
    pub wanted: Option<Wanted>,
    /// The piece on the picture that the pointer is on.
    pub hot: Option<usize>,
    /// The read words set for a width.
    set: Option<(f32, Arc<Set>)>,
    scroll: SmoothScroll,
    /// The offset the last frame drew: what a point is on.
    offset: f32,
    /// What scrolls and how much of it is seen, as last laid out.
    sizes: (f32, f32),
    over: bool,
    /// The scrollbar's thumb is held, this far under its top.
    held: Option<f32>,
    /// What stood where, and since when.
    stood: (Rect, f32, Tab),
    since: Instant,
}

/// The review's scroll offset and scrollbar in the window's animator.
const SCROLL: &str = "text-scroll";
const BAR: &str = "text-bar";

impl Panel {
    pub fn new(found: Found) -> Self {
        Self {
            ticks: vec![true; found.pieces.len()],
            found: Arc::new(found),
            tab: Tab::default(),
            code: None,
            from: None,
            wanted: None,
            hot: None,
            set: None,
            scroll: SmoothScroll::new(),
            offset: 0.,
            sizes: (0., 0.),
            over: false,
            held: None,
            stood: (Rect::new(0., 0., 0., 0.), 0., Tab::default()),
            since: Instant::now(),
        }
    }

    /// Takes what is found now: a finished reading, or other redactions over the same one.
    pub fn show(&mut self, found: Found) {
        if self.ticks.len() != found.pieces.len() {
            self.ticks = vec![true; found.pieces.len()];
        }
        self.found = Arc::new(found);
        self.set = None;
        self.since = Instant::now();
    }

    /// Whether a piece is ticked and still to be redacted.
    pub fn picked(&self, piece: usize) -> bool {
        self.ticks.get(piece) == Some(&true) && self.found.redacted.get(piece) == Some(&false)
    }

    fn picked_count(&self) -> usize {
        (0..self.ticks.len()).filter(|i| self.picked(*i)).count()
    }

    pub fn choose(&mut self, tab: Tab) {
        if self.tab != tab {
            self.tab = tab;
            self.scroll = SmoothScroll::new();
            self.offset = 0.;
        }
    }

    /// Moves the scrolling on to this frame.
    pub fn frame(&mut self, anim: &mut Animator, px: f32) {
        let (height, view) = self.sizes;
        let offset = self.scroll.offset(anim, SCROLL, height, view);
        self.offset = (offset / px).round() * px;
    }

    /// Whether it moved. `dy` is positive when the content moves down.
    pub fn scroll_by(&mut self, dy: f32) -> bool {
        let (height, view) = self.sizes;
        self.scroll.scroll_by(-dy, height, view)
    }

    /// The height that is seen at once.
    pub fn page(&self) -> f32 {
        self.sizes.1
    }

    /// Scrolls as little as shows `r`, a rectangle of `laid`, with a little air.
    fn reveal(&mut self, view_y: f32, r: Rect) {
        let (height, view) = self.sizes;
        let top = r.y - view_y + self.offset;
        let to = self.scroll.target();
        let to = to.min(top - S2).max((top + r.h + S2 - view).min(top - S2));
        self.scroll.scroll_to(to, height, view);
    }

    /// The pointer moved or left. Whether the review's look changed.
    pub fn pointer(&mut self, laid: &Laid, at: Option<(f32, f32)>) -> bool {
        if let (Some(under), Some((_, y))) = (self.held, at) {
            self.drag_bar(laid, y - under);
            return true;
        }
        let over = at.is_some_and(|(x, y)| laid.panel.contains(x, y));
        std::mem::replace(&mut self.over, over) != over
    }

    /// A press at a point. Whether it was the scrollbar's.
    pub fn press_bar(&mut self, laid: &Laid, x: f32, y: f32) -> bool {
        let Some((track, thumb)) = laid.scrollbar() else {
            return false;
        };
        if !track.contains(x, y) {
            return false;
        }
        let under = if (thumb.y..thumb.bottom()).contains(&y) {
            y - thumb.y
        } else {
            thumb.h / 2.
        };
        self.held = Some(under);
        self.drag_bar(laid, y - under);
        true
    }

    fn drag_bar(&mut self, laid: &Laid, y: f32) {
        if let Some((track, thumb)) = laid.scrollbar() {
            let (height, view) = self.sizes;
            let to = offset_for_thumb(track, thumb.h, y, height, view);
            self.scroll.jump_to(to, height, view);
        }
    }

    pub fn holds_bar(&self) -> bool {
        self.held.is_some()
    }

    /// The press ended. Whether it held the scrollbar or the words.
    pub fn release(&mut self) -> bool {
        let bar = self.held.take().is_some();
        self.from.take().is_some() || bar
    }

    /// The link of a code when it may be opened: all of it and its host have stood in view for
    /// a moment.
    pub fn openable(&self, laid: &Laid, code: usize, now: Instant) -> Option<String> {
        let (words, r) = laid.blocks.iter().find_map(|block| match block {
            Block::Code { index, words, r } if *index == code => Some((words, *r)),
            _ => None,
        })?;
        let seen = r.y >= laid.view.y && r.bottom() <= laid.view.bottom();
        let long = now.saturating_duration_since(self.since) >= OPEN_AFTER;
        words.opens.clone().filter(|_| seen && long)
    }
}

/// A button of the mode where it is.
#[derive(Clone, Debug, PartialEq)]
struct Control {
    spot: Spot,
    r: Rect,
    label: String,
    icon: Option<&'static str>,
    kind: Kind,
    enabled: bool,
}

/// What stands in the review, top to bottom, where it is scrolled to.
#[derive(Clone, Debug, PartialEq)]
enum Block {
    Head {
        tab: Tab,
        count: usize,
        right: String,
        r: Rect,
    },
    Rule(Rect),
    Piece(usize, Rect),
    Note {
        lines: Vec<String>,
        warn: bool,
        r: Rect,
    },
    /// Stands for what is still being read.
    Blank(Rect),
    Code {
        index: usize,
        words: CodeWords,
        r: Rect,
    },
    Text(Rect),
}

/// The mode laid out.
#[derive(Clone, Debug)]
pub(super) struct Laid {
    pub side: bool,
    pub panel: Rect,
    /// The part of the panel that scrolls.
    pub view: Rect,
    /// The text bar on the stage, beside a panel.
    pub bar: Option<Rect>,
    /// The sheet's tabs.
    tabs: Vec<(Tab, Rect)>,
    controls: Vec<Control>,
    blocks: Vec<Block>,
    set: Arc<Set>,
    height: f32,
    offset: f32,
}

/// Where a button of this face goes, as the toolkit measures it.
fn button_w(icon: bool, label: &str, kind: Kind, measure: Measure<'_>) -> f32 {
    let face = match kind {
        Kind::Primary => Face::Semibold,
        _ => Face::Ui,
    };
    let lead = if icon {
        button::LEADING_ICON + button::LEADING_GAP
    } else {
        0.
    };
    (measure(face, button::TEXT, label) + 2. * button::PAD).round() + lead
}

/// `text` in lines of at most `w`, broken at spaces.
pub(super) fn wrap(text: &str, size: f32, w: f32, measure: Measure<'_>) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        if let Some(last) = lines.last_mut() {
            let longer = format!("{last} {word}");
            if measure(Face::Ui, size, &longer) <= w {
                *last = longer;
                continue;
            }
        }
        lines.push(word.into());
    }
    lines
}

/// The tabs' rectangles as the toolkit's underline tabs are drawn.
fn tab_rects(row: Rect, segments: &[Segment], measure: Measure<'_>) -> Vec<Rect> {
    const EDGE: f32 = 20.;
    const GAP: f32 = 4.;
    const H: f32 = 14. * 1.3 + 16.;
    let mut x = row.x + EDGE;
    let end = row.right() - EDGE;
    segments
        .iter()
        .map(|tab| {
            let pill = tab
                .pill_text()
                .map_or(0., |text| 7. + measure(Face::Semibold, 11., &text) + 12.);
            let w = (2. * SEGMENT_PAD + measure(Face::Ui, 14., tab.label()) + pill)
                .min((end - x).max(0.));
            let r = Rect::new(x, row.y + (row.h - H) / 2., w, H);
            x += w + GAP;
            r
        })
        .collect()
}

fn segments(found: &Found) -> [Segment<'static>; 3] {
    Tab::ALL.map(|tab| {
        let count = match tab {
            Tab::Sensitive => found.pieces.len(),
            Tab::Codes => found.codes.len(),
            Tab::Text => 0,
        };
        match count {
            0 => Segment::new(tab.short()),
            n => Segment::new(tab.short()).with_count(n as u64),
        }
    })
}

/// Puts blocks and buttons under each other.
struct Flow<'a> {
    x: f32,
    w: f32,
    y: f32,
    view: f32,
    panel: &'a Panel,
    measure: Measure<'a>,
    blocks: Vec<Block>,
    controls: Vec<Control>,
}

impl Flow<'_> {
    fn take(&mut self, h: f32) -> Rect {
        let r = Rect::new(self.x, self.y, self.w, h);
        self.y += h;
        r
    }

    fn head(&mut self, tab: Tab, count: usize, right: String) {
        let r = self.take(HEAD_H);
        self.blocks.push(Block::Head {
            tab,
            count,
            right,
            r,
        });
    }

    fn rule(&mut self) {
        let r = self.take(S4);
        self.blocks.push(Block::Rule(Rect::new(r.x, r.y, r.w, 1.)));
    }

    fn note(&mut self, text: &str, warn: bool) {
        let size = if warn { T_META } else { T_BODY };
        let lines = wrap(text, size, self.w, self.measure);
        let r = self.take(lines.len() as f32 * LINE_H);
        self.blocks.push(Block::Note { lines, warn, r });
    }

    fn blank(&mut self, share: f32) {
        let r = self.take(LINE_H);
        let bar = Rect::new(r.x, r.y + 4., (r.w.min(PANEL_W) * share).round(), 10.);
        self.blocks.push(Block::Blank(bar));
    }

    fn button(&mut self, spot: Spot, x: f32, y: f32, w: Option<f32>, label: String) -> Rect {
        let (icon, kind) = match spot {
            Spot::Redact => (Some(tools::REDACT), Kind::Secondary),
            Spot::CopyCode(_) => (Some(glyph::COPY), Kind::Subtle),
            Spot::OpenCode(_) => (Some(glyph::GLOBE), Kind::Subtle),
            _ => (None, Kind::Subtle),
        };
        let w = w.unwrap_or_else(|| button_w(icon.is_some(), &label, kind, self.measure));
        let r = Rect::new(x, y, w, button::HEIGHT);
        self.controls.push(Control {
            spot,
            r,
            label,
            icon,
            kind,
            enabled: spot != Spot::Redact || self.panel.picked_count() > 0,
        });
        r
    }

    fn sensitive(&mut self) {
        let found = &self.panel.found;
        if found.pieces.is_empty() {
            self.note(&found.no_pieces, false);
        }
        let wide = self.w;
        self.w = wide.min(420.);
        for (i, redacted) in found.redacted.iter().enumerate() {
            let r = self.take(PIECE_H);
            let row = Rect::new(r.x - S2, r.y, r.w + 2. * S2, r.h);
            self.blocks.push(Block::Piece(i, row));
            if *redacted {
                let w = button_w(false, UNDO, Kind::Subtle, self.measure);
                let y = r.cy() - button::HEIGHT / 2.;
                self.button(Spot::Undo(i), row.right() - S1 - w, y, Some(w), UNDO.into());
            }
        }
        if !found.pieces.is_empty() {
            self.y += S2;
            let label = match self.panel.picked_count() {
                0 => "Redact".into(),
                n => format!("Redact {n}"),
            };
            let w = self.w.min(PANEL_W - 2. * S4);
            self.button(Spot::Redact, self.x, self.y, Some(w), label);
            self.y += button::HEIGHT;
        }
        self.w = wide;
        if !found.caution.is_empty() {
            self.y += S2;
            self.note(&found.caution, true);
        }
    }

    fn codes(&mut self) {
        let found = &self.panel.found;
        if found.codes.is_empty() {
            self.note(&found.no_codes, false);
            return;
        }
        // The widest a letter of the fixed face is taken to be: the drawing makes the letters
        // smaller where it is wider, so a row of a link is never cut.
        let letter = (self.measure)(Face::Mono, T_MICRO, "0").max(6.);
        let columns = ((self.w - LEAD) / letter).floor().max(12.) as usize;
        // What fits in view with the row's title and buttons.
        let most = ((self.view - 88.) / CODE_LINE).floor().max(1.) as usize;
        for (index, code) in found.codes.iter().enumerate() {
            if index > 0 {
                self.y += S2;
            }
            let mut words = CodeWords::new(&code.card, columns, most);
            let warnings = words.warnings.iter();
            let room = self.w - LEAD;
            let said: usize = warnings
                .map(|text| wrap(text, T_META, room, self.measure).len())
                .sum();
            let lines = words.rows.len() + words.host.len() + said;
            if words.rows.is_empty() {
                words.rows.push(String::new());
            }
            let r = self.take(PIECE_H - 4. + lines.saturating_sub(1) as f32 * CODE_LINE);
            let opens = words.opens.is_some();
            self.blocks.push(Block::Code { index, words, r });
            self.y += S2;
            let copy = self.button(
                Spot::CopyCode(index),
                self.x + LEAD - S2,
                self.y,
                None,
                "Copy".into(),
            );
            if opens {
                let x = copy.right() + S1;
                self.button(Spot::OpenCode(index), x, self.y, None, "Open link".into());
            }
            self.y += button::HEIGHT;
        }
    }
}

const UNDO: &str = "Undo";
/// The widest the language's name gets on the bar.
const LANGUAGE_W: f32 = 140.;

impl Laid {
    /// Lays the mode out on the parts of the card. Remembers in `panel` how much there is to
    /// scroll and since when everything has stood where it is.
    pub fn new(at: Split, panel: &mut Panel, now: Instant, measure: Measure<'_>) -> Self {
        let r = at.panel;
        let view = if at.side {
            r
        } else {
            let top = UNDERLINE_H + 1.;
            Rect::new(r.x, r.y + top, r.w, (r.h - top).max(0.))
        };
        let w = (r.w - 2. * S4).max(40.);
        let set = match &panel.set {
            Some((of, set)) if *of == w => Arc::clone(set),
            _ => {
                let set = Arc::new(Set::new(&panel.found, w, measure));
                panel.set = Some((w, Arc::clone(&set)));
                set
            }
        };
        let offset = panel.offset;
        let found = Arc::clone(&panel.found);
        let reading = found.phase == Phase::Reading;
        let top = view.y + if at.side { S4 } else { S2 - 1. } - offset;
        let mut flow = Flow {
            x: r.x + S4,
            w,
            y: top,
            view: view.h,
            panel,
            measure,
            blocks: Vec::new(),
            controls: Vec::new(),
        };
        for tab in Tab::ALL {
            if !at.side && tab != flow.panel.tab {
                continue;
            }
            if at.side {
                if tab != Tab::Sensitive {
                    flow.y += if tab == Tab::Codes { S4 } else { S3 };
                    flow.rule();
                }
                let (count, right) = match tab {
                    Tab::Sensitive => (found.pieces.len(), String::new()),
                    Tab::Codes => (found.codes.len(), String::new()),
                    Tab::Text if found.words > 0 => (0, counted(found.words, "word", "words")),
                    Tab::Text => (0, String::new()),
                };
                flow.head(tab, count, right);
            } else if tab == Tab::Text {
                let (x, y) = (flow.x, flow.y);
                bar_language(&mut flow, &found, x - S2, y);
                let w = button_w(false, SELECT_ALL, Kind::Subtle, flow.measure);
                let r = Rect::new(x + flow.w + S2 - w, y, w, button::HEIGHT);
                flow.controls.push(select_all(&found, r));
                flow.y += button::HEIGHT + S1;
            }
            if reading {
                let shares: &[f32] = match tab {
                    Tab::Text => &[0.5, 0.7, 0.62, 0.8],
                    _ => &[0.42, 0.66],
                };
                for share in shares {
                    flow.blank(*share);
                }
                continue;
            }
            match tab {
                Tab::Sensitive => flow.sensitive(),
                Tab::Codes => flow.codes(),
                Tab::Text if !at.side && !found.failure.is_empty() => {
                    flow.y += S1;
                    flow.note(&found.failure, false);
                }
                Tab::Text if found.rows.is_empty() => flow.note(&found.no_text, false),
                Tab::Text => {
                    let r = flow.take(set.height);
                    flow.blocks.push(Block::Text(r));
                }
            }
        }
        let height = flow.y - top + if at.side { S4 + S4 } else { S2 + S2 };
        let Flow {
            measure,
            blocks,
            mut controls,
            ..
        } = flow;
        let ready = !found.rows.is_empty();
        let (mut tabs, mut bar) = (Vec::new(), None);
        let mut own = Vec::new();
        if at.side {
            bar = text_bar(at.stage, &found, ready, &mut own, measure);
        } else {
            let row = Rect::new(r.x, r.y, r.w, UNDERLINE_H);
            let close = Rect::new(r.right() - S2 - 32., row.cy() - 16., 32., 32.);
            let w = button_w(true, COPY_TEXT, Kind::Primary, measure);
            let copy = Rect::new(close.x - S1 - w, close.y, w, button::HEIGHT);
            let room = Rect::new(r.x + S2, r.y, copy.x - S2 - r.x - S2, UNDERLINE_H);
            let rects = tab_rects(room, &segments(&found), measure);
            tabs = Tab::ALL.into_iter().zip(rects).collect();
            own.push(copy_text(copy, ready));
            own.push(close_button(close));
        }
        controls.extend(own);
        panel.sizes = (height, view.h);
        let stands = (r, offset, panel.tab);
        if std::mem::replace(&mut panel.stood, stands) != stands {
            panel.since = now;
        }
        let laid = Self {
            side: at.side,
            panel: r,
            view,
            bar,
            tabs,
            controls,
            blocks,
            set,
            height,
            offset,
        };
        if let Some(wanted) = panel.wanted.take()
            && let Some(r) = laid.place(wanted)
        {
            panel.reveal(view.y, r);
        }
        laid
    }

    /// Where something that scrolls is.
    fn place(&self, wanted: Wanted) -> Option<Rect> {
        match wanted {
            Wanted::Spot(Spot::Words) => None,
            Wanted::Spot(spot) if self.scrolls(spot) => self
                .items()
                .into_iter()
                .find(|(s, _)| *s == spot)
                .map(|(_, r)| r),
            Wanted::Spot(_) => None,
            Wanted::Code(code) => self.blocks.iter().find_map(|block| match block {
                Block::Code { index, r, .. } if *index == code => {
                    Some(Rect::new(r.x, r.y, r.w, r.h + S2 + button::HEIGHT))
                }
                _ => None,
            }),
        }
    }

    fn scrollbar(&self) -> Option<(Rect, Rect)> {
        scrollbar(self.view, self.height, self.view.h, self.offset)
    }

    /// Whether a point is the mode's and not the picture's.
    pub fn contains(&self, x: f32, y: f32) -> bool {
        self.panel.contains(x, y) || self.bar.is_some_and(|bar| bar.contains(x, y))
    }

    /// Whether a button is one of what scrolls.
    pub fn scrolls(&self, spot: Spot) -> bool {
        match spot {
            Spot::Language | Spot::SelectAll => !self.side,
            Spot::CopyText | Spot::Close | Spot::Tab(_) => false,
            _ => true,
        }
    }

    /// The usable thing at a point.
    pub fn hit(&self, x: f32, y: f32) -> Option<Spot> {
        let tabs = self.tabs.iter();
        if let Some((tab, _)) = tabs.clone().find(|(_, r)| r.contains(x, y)) {
            return Some(Spot::Tab(*tab));
        }
        let shown = |spot| !self.scrolls(spot) || self.view.contains(x, y);
        let control = self.controls.iter().find(|c| c.r.contains(x, y));
        if let Some(c) = control.filter(|c| shown(c.spot)) {
            return c.enabled.then_some(c.spot);
        }
        if !self.view.contains(x, y) {
            return None;
        }
        self.blocks.iter().find_map(|block| match block {
            Block::Piece(i, r) if r.contains(x, y) => Some(Spot::Piece(*i)),
            Block::Text(r) if r.inset(-S1).contains(x, y) => Some(Spot::Words),
            _ => None,
        })
    }

    /// The thing at a point with its tooltip.
    pub fn over(&self, x: f32, y: f32) -> Option<(Spot, &'static str, Rect)> {
        let c = self
            .controls
            .iter()
            .find(|c| c.r.contains(x, y) && (!self.scrolls(c.spot) || self.view.contains(x, y)))?;
        let tip = match c.spot {
            Spot::Language if c.enabled => "Read in another language",
            Spot::SelectAll => "Select all \u{b7} Ctrl+A",
            Spot::CopyText => "Copy the selection, or all of the text",
            Spot::Close => "Back to the picture \u{b7} Esc",
            Spot::Redact => "Each can be removed again",
            _ => return None,
        };
        Some((c.spot, tip, c.r))
    }

    /// The word of the list at a point.
    pub fn word_at(&self, found: &Found, x: f32, y: f32) -> Option<WordIndex> {
        let r = self.words_rect()?;
        self.set.at(found, x - r.x, y - r.y)
    }

    /// Where the words are, scrolled as they are.
    pub fn words_rect(&self) -> Option<Rect> {
        self.blocks.iter().find_map(|block| match block {
            Block::Text(r) => Some(*r),
            _ => None,
        })
    }

    /// Everything that can be used, in tab order, with its place.
    pub fn items(&self) -> Vec<(Spot, Rect)> {
        let mut all: Vec<_> = self.tabs.iter().map(|(t, r)| (Spot::Tab(*t), *r)).collect();
        let usable = |spot: Spot| {
            let c = self.controls.iter().find(|c| c.spot == spot)?;
            c.enabled.then_some((spot, c.r))
        };
        let (mut sensitive, mut codes, mut text) = (Vec::new(), Vec::new(), Vec::new());
        for block in &self.blocks {
            match block {
                Block::Piece(i, r) => {
                    let undo = usable(Spot::Undo(*i));
                    sensitive.push(undo.unwrap_or((Spot::Piece(*i), *r)));
                }
                Block::Code { index, .. } => {
                    codes.extend(usable(Spot::CopyCode(*index)));
                    codes.extend(usable(Spot::OpenCode(*index)));
                }
                Block::Text(r) => text.push((Spot::Words, *r)),
                _ => {}
            }
        }
        sensitive.extend(usable(Spot::Redact));
        for part in [sensitive, codes, text] {
            all.extend(part);
        }
        let bar = [Spot::Language, Spot::SelectAll, Spot::CopyText, Spot::Close];
        all.extend(bar.into_iter().filter_map(usable));
        all
    }

    /// What the review says beside its buttons, in words: its notes and the codes in full.
    pub fn said(&self, panel: &Panel) -> Vec<(String, Rect)> {
        let blocks = self.blocks.iter();
        blocks
            .filter_map(|block| match block {
                Block::Note { lines, r, .. } => Some((lines.join(" "), *r)),
                Block::Code { index, words, r } => {
                    let code = &panel.found.codes[*index];
                    let mut all = vec![code.title(), code.card.text.clone()];
                    let link = code.card.link.as_ref();
                    let host = link.and_then(|link| link.host.as_ref());
                    all.extend(host.map(|host| format!("Goes to {host}")));
                    all.extend(words.warnings.iter().map(|text| text.to_string()));
                    all.retain(|text| !text.is_empty());
                    Some((all.join(". "), *r))
                }
                _ => None,
            })
            .collect()
    }

    /// The name of a thing for a screen reader.
    pub fn name(&self, panel: &Panel, spot: Spot) -> String {
        let found = &panel.found;
        let code = |i: usize| {
            let title = found.codes[i].card.title;
            match found.codes.len() {
                1 => title.to_owned(),
                _ => format!("{title} {}", i + 1),
            }
        };
        match spot {
            Spot::Language => format!("Read in {}", found.language),
            Spot::SelectAll => "Select all of the text".into(),
            Spot::CopyText => COPY_TEXT.into(),
            Spot::Close => "Leave the text".into(),
            Spot::Tab(tab) => tab.title().into(),
            Spot::Piece(i) => {
                let piece = &found.pieces[i];
                if found.redacted[i] {
                    format!("{}, redacted", piece.kind)
                } else {
                    format!("{}, {}", piece.kind, piece.text)
                }
            }
            Spot::Undo(i) => {
                let kind = found.pieces[i].kind;
                format!("{kind}, redacted. Undo")
            }
            Spot::Redact => format!("Redact {}", panel.picked_count()),
            Spot::CopyCode(i) => format!("Copy what the {} says", code(i)),
            Spot::OpenCode(i) => {
                let link = found.codes[i].card.link.as_ref();
                let to = link.map_or("", |link| link.host.as_deref().unwrap_or(&link.target));
                format!("Open the link of the {} to {to}", code(i))
            }
            Spot::Words => "The text in the picture".into(),
        }
    }
}

const SELECT_ALL: &str = "Select all";
const COPY_TEXT: &str = "Copy text";

fn select_all(found: &Found, r: Rect) -> Control {
    Control {
        spot: Spot::SelectAll,
        r,
        label: SELECT_ALL.into(),
        icon: None,
        kind: Kind::Subtle,
        enabled: !found.rows.is_empty(),
    }
}

fn copy_text(r: Rect, enabled: bool) -> Control {
    Control {
        spot: Spot::CopyText,
        r,
        label: COPY_TEXT.into(),
        icon: Some(glyph::COPY),
        kind: Kind::Primary,
        enabled,
    }
}

fn close_button(r: Rect) -> Control {
    Control {
        spot: Spot::Close,
        r,
        label: String::new(),
        icon: Some(glyph::CLOSE),
        kind: Kind::Subtle,
        enabled: true,
    }
}

/// What the language's cell says, and its width.
fn language(found: &Found, measure: Measure<'_>) -> (String, f32) {
    let label = match found.phase {
        Phase::Reading => "Reading\u{2026}".into(),
        _ => found.language.clone(),
    };
    let w = measure(Face::Ui, T_BODY, &label).ceil().min(LANGUAGE_W);
    (label, w)
}

/// Whether there is another language to pick.
fn choice(found: &Found) -> bool {
    found.phase != Phase::Reading && found.languages.len() > 1
}

fn language_cell(found: &Found, x: f32, cy: f32, measure: Measure<'_>) -> (Control, f32) {
    let (label, lw) = language(found, measure);
    let w = 32. + lw + if choice(found) { 22. } else { S2 };
    let cell = Control {
        spot: Spot::Language,
        r: Rect::new(x, cy - 16., w, button::HEIGHT),
        label,
        icon: None,
        kind: Kind::Subtle,
        enabled: choice(found),
    };
    (cell, w)
}

fn bar_language(flow: &mut Flow<'_>, found: &Found, x: f32, y: f32) {
    let cy = y + button::HEIGHT / 2.;
    let (cell, _) = language_cell(found, x, cy, flow.measure);
    flow.controls.push(cell);
}

/// The bar in the dock's place: the language, Select all, Copy text and the way out.
fn text_bar(
    stage: Rect,
    found: &Found,
    ready: bool,
    controls: &mut Vec<Control>,
    measure: Measure<'_>,
) -> Option<Rect> {
    let all = button_w(false, SELECT_ALL, Kind::Subtle, measure);
    let copy = button_w(true, COPY_TEXT, Kind::Primary, measure);
    let (_, cell) = language_cell(found, 0., 0., measure);
    let w = 6. + cell + 13. + all + S1 + copy + 13. + 32. + 6.;
    let h = dock::TOOLS_H;
    let r = Rect::new(
        (stage.cx() - w / 2.).round(),
        stage.bottom() - dock::MARGIN - h,
        w,
        h,
    );
    let mut x = r.x + 6.;
    let mut place = |w: f32, gap: f32| {
        let at = Rect::new(x, r.cy() - 16., w, button::HEIGHT);
        x += w + gap;
        at
    };
    let (language, _) = language_cell(found, place(cell, 13.).x, r.cy(), measure);
    controls.push(language);
    controls.push(select_all(found, place(all, S1)));
    controls.push(copy_text(place(copy, 13.), ready));
    controls.push(close_button(place(32., 0.)));
    Some(r)
}

/// How the pointer, the keyboard and the selection stand on the mode.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Pose {
    pub hover: Option<Spot>,
    pub pressed: Option<Spot>,
    pub focus: Option<Spot>,
    /// The language's menu is open.
    pub menu: bool,
}

impl Pose {
    /// The piece that is lit in the list and on the picture.
    pub fn lit(&self, panel: &Panel) -> Option<usize> {
        match (self.hover, self.focus) {
            (Some(Spot::Piece(i) | Spot::Undo(i)), _) => Some(i),
            _ if panel.hot.is_some() => panel.hot,
            (_, Some(Spot::Piece(i) | Spot::Undo(i))) => Some(i),
            _ => None,
        }
    }

    fn of(&self, c: &Control, look: &Look) -> button::Look {
        let on = |spot: Option<Spot>| c.enabled && spot == Some(c.spot);
        button::Look {
            hovered: on(self.hover),
            pressed: on(self.pressed),
            focused: on(self.focus),
            open: self.menu && c.spot == Spot::Language,
            disabled: !c.enabled,
            high_contrast: look.high_contrast,
            ..Default::default()
        }
    }
}

/// Draws the panel or the sheet, and the bar. `picked` answers which words of a line are
/// selected.
pub(super) fn draw(
    p: &mut Painter,
    look: &Look,
    laid: &Laid,
    panel: &Panel,
    pose: &Pose,
    picked: &dyn Fn(usize) -> Option<std::ops::Range<usize>>,
) {
    let pal = &look.pal;
    let r = laid.panel;
    p.fill(r, look.card());
    if laid.side {
        parts::vline(p, pal.line, r.x, r.y, r.h);
    } else {
        parts::hline(p, pal.line, r.x, r.y, r.w);
        parts::hline(p, pal.line, r.x, r.y + UNDERLINE_H, r.w);
        let first = laid.tabs.first().map_or(r.x, |(_, r)| r.x);
        let end = laid.controls.iter().find(|c| c.spot == Spot::CopyText);
        let end = end.map_or(r.right(), |c| c.r.x - S2);
        let row = Rect::new(first - 20., r.y, end - first + 20., UNDERLINE_H);
        let place = |spot: Option<Spot>| {
            let at = |tab: &Tab| Some(Spot::Tab(*tab)) == spot;
            Tab::ALL.iter().position(at)
        };
        let state = UnderlineState {
            selected: place(Some(Spot::Tab(panel.tab))),
            hovered: place(pose.hover),
            pressed: place(pose.pressed),
            focused: place(pose.focus),
        };
        draw_segments_underline(p, pal, row, &segments(&panel.found), state);
    }
    let old = p.clip(laid.view);
    for block in &laid.blocks {
        draw_block(p, look, laid, panel, block, pose, picked);
    }
    for c in laid.controls.iter().filter(|c| laid.scrolls(c.spot)) {
        draw_control(p, look, c, pose);
    }
    p.restore(old);
    if let Some(bar) = laid.bar {
        parts::floating(p, look, bar, 10.);
        let rule = |p: &mut Painter, x: f32| {
            parts::vline(p, pal.popup_line, x, bar.y + S3, bar.h - 2. * S3);
        };
        for c in &laid.controls {
            match c.spot {
                Spot::SelectAll => rule(p, c.r.x - 9.),
                Spot::Close => rule(p, c.r.x - 5.),
                _ => {}
            }
        }
    }
    for c in laid.controls.iter().filter(|c| !laid.scrolls(c.spot)) {
        draw_control(p, look, c, pose);
    }
}

/// Draws the review's scrollbar while the pointer is over it or it scrolls.
pub(super) fn draw_bar(p: &mut Painter, look: &Look, anim: &mut Animator, laid: &Laid, on: &Panel) {
    let gliding = !on.scroll.at_rest(anim, SCROLL);
    if let Some((track, thumb)) = laid.scrollbar()
        && (on.over || gliding || on.held.is_some())
    {
        let held = on.held.is_some();
        draw_scrollbar_animated(p, &look.pal, anim, BAR, track, thumb, held);
    }
}

fn draw_control(p: &mut Painter, look: &Look, c: &Control, pose: &Pose) {
    let pal = &look.pal;
    let state = pose.of(c, look);
    match c.spot {
        Spot::Language => {
            if state.hovered || state.open {
                let fill = if state.pressed || state.open {
                    pal.press
                } else {
                    pal.hover
                };
                p.rbox(c.r, R_CONTROL, fill);
            }
            let cy = c.r.cy();
            p.icon(tools::TEXT_SCAN, 16., c.r.x + 16., cy, pal.muted);
            let w = c.r.w - 32. - if c.enabled { 20. } else { 0. };
            p.text(Face::Ui, T_BODY, c.r.x + 32., cy, &c.label, pal.text, w);
            if c.enabled {
                p.icon(glyph::DOWN, 12., c.r.right() - 12., cy, pal.muted);
            }
            if state.focused {
                focus::draw_ring(p, pal, c.r, R_CONTROL);
            }
        }
        Spot::Close => parts::icon_btn(p, look, c.r, glyph::CLOSE, state),
        // Without the toolkit's frame, which beside frameless buttons reads as a field.
        _ if state.disabled && c.kind == Kind::Subtle => {
            p.text_center(Face::Ui, button::TEXT, c.r, &c.label, pal.faint);
        }
        _ => button::draw_with_icon(p, pal, c.r, c.icon, &c.label, c.kind, state),
    }
}

fn draw_block(
    p: &mut Painter,
    look: &Look,
    laid: &Laid,
    panel: &Panel,
    block: &Block,
    pose: &Pose,
    picked: &dyn Fn(usize) -> Option<std::ops::Range<usize>>,
) {
    let pal = &look.pal;
    let found = &panel.found;
    let in_view = |r: &Rect| r.bottom() >= laid.view.y && r.y <= laid.view.bottom();
    match block {
        Block::Head {
            tab,
            count,
            right,
            r,
        } => {
            let cy = r.y + 10.;
            let w = p.text(Face::Semibold, T_BODY, r.x, cy, tab.title(), pal.text, r.w);
            if *count > 0 {
                let count = count.to_string();
                let cw = p.measure(Face::Semibold, T_MICRO, &count) + 12.;
                let c = Rect::new(r.x + w + S2, r.y + 1., cw.max(20.), 18.);
                p.rbox(c, 9., mix(look.card(), pal.text, 0.09));
                p.text_center(Face::Semibold, T_MICRO, c, &count, pal.muted);
            }
            p.text_right(Face::Ui, T_META, r.right(), cy, right, pal.muted);
        }
        Block::Rule(r) => parts::hline(p, pal.line, r.x, r.y, r.w),
        Block::Blank(r) => p.rbox(*r, R_SMALL, look.blank(look.card())),
        Block::Note { lines, warn, r } => {
            let size = if *warn { T_META } else { T_BODY };
            let ink = if *warn { pal.text } else { pal.muted };
            for (i, line) in lines.iter().enumerate() {
                let cy = r.y + LINE_H / 2. + i as f32 * LINE_H;
                p.text(Face::Ui, size, r.x, cy, line, ink, r.w + 2.);
            }
        }
        Block::Piece(i, r) => {
            if !in_view(r) {
                return;
            }
            if pose.lit(panel) == Some(*i) {
                p.rbox(*r, R_CONTROL, look.hover(look.card()));
            }
            let piece = &found.pieces[*i];
            let x = r.x + S2;
            let w = r.w - 2. * S2 - LEAD;
            if found.redacted[*i] {
                p.icon(tools::REDACT, 16., x + TICK / 2., r.cy(), pal.muted);
                let w = w - 56.;
                p.text(
                    Face::Ui,
                    T_BODY,
                    x + LEAD,
                    r.y + 14.,
                    piece.kind,
                    pal.text,
                    w,
                );
                p.text(
                    Face::Ui,
                    T_META,
                    x + LEAD,
                    r.y + 31.,
                    "Redacted",
                    pal.muted,
                    w,
                );
                return;
            }
            let focused = pose.focus == Some(Spot::Piece(*i));
            let tick = Tick {
                on: panel.ticks[*i],
                enabled: true,
                focused: false,
            };
            let at = Rect::new(x, r.cy() - TICK / 2., TICK, TICK);
            draw_tick(p, pal, at, tick);
            p.text(
                Face::Ui,
                T_BODY,
                x + LEAD,
                r.y + 14.,
                piece.kind,
                pal.text,
                w,
            );
            mono(p, x + LEAD, r.y + 31., &piece.text, pal.muted, w);
            if focused {
                focus::draw_ring(p, pal, *r, R_CONTROL);
            }
        }
        Block::Code { index, words, r } => {
            let code = &found.codes[*index];
            if panel.code == Some(*index) {
                let row = Rect::new(r.x - S2, r.y, r.w + 2. * S2, r.h + S2 + button::HEIGHT);
                p.rbox(row, R_CONTROL, look.hover(look.card()));
            }
            let icon = match code.tag() {
                "Barcode" => parts::icons::BARCODE,
                _ => tools::QR,
            };
            p.icon(icon, 16., r.x + TICK / 2., r.y + 14., pal.muted);
            let (x, w) = (r.x + LEAD, r.w - LEAD);
            p.text(Face::Ui, T_BODY, x, r.y + 14., &code.title(), pal.text, w);
            let mut cy = r.y + 31.;
            for row in &words.rows {
                whole(p, (Face::Mono, T_MICRO), (x, cy), row, pal.muted, w);
                cy += CODE_LINE;
            }
            // The end of the host is what says where the link leads, so it is never cut.
            for row in &words.host {
                whole(p, (Face::Ui, T_META), (x, cy), row, pal.text, w);
                cy += CODE_LINE;
            }
            for warning in &words.warnings {
                let lines = wrap(warning, T_META, w, &mut |f, s, t| p.measure(f, s, t));
                for line in lines {
                    p.text(Face::Ui, T_META, x, cy, &line, pal.warn, w + 2.);
                    cy += CODE_LINE;
                }
            }
        }
        Block::Text(r) => {
            let (top, end) = (laid.view.y - r.y, laid.view.bottom() - r.y);
            let from = laid.set.lines.partition_point(|line| line.y + LINE_H < top);
            for line in &laid.set.lines[from..] {
                if line.y > end {
                    break;
                }
                let y = r.y + line.y;
                let row = &found.rows[line.row];
                let range = picked(line.row);
                let on = |word: &SetWord| {
                    range
                        .as_ref()
                        .is_some_and(|range| row.whole || range.contains(&word.word))
                };
                let chosen = line.words.iter().filter(|word| on(word));
                let ends = chosen.map(|w| (w.x, w.x + w.w));
                let ends = ends.reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)));
                if let Some((a, b)) = ends {
                    let r = Rect::new(r.x + a - 2., y, b - a + 4., LINE_H);
                    p.fill_a(r, pal.selection, 0.38);
                }
                for word in &line.words {
                    let ink = match (on(word), word.covered) {
                        (true, _) => pal.text,
                        (_, true) => pal.faint,
                        _ => pal.muted,
                    };
                    let (x, cy) = (r.x + word.x, y + LINE_H / 2.);
                    p.text(Face::Ui, T_META, x, cy, &word.text, ink, word.w + 2.);
                }
            }
            if pose.focus == Some(Spot::Words) {
                let shown = mdshared_ui::a11y::clip(r.inset(-6.), laid.view.inset(2.));
                focus::draw_ring(p, pal, shown.unwrap_or(*r), R_CONTROL);
            }
        }
    }
}

/// Text in the fixed face, or in the window's where there is none.
fn mono(p: &mut Painter, x: f32, cy: f32, text: &str, ink: Rgb, w: f32) {
    let face = if p.measure(Face::Mono, T_MICRO, text) > 0. {
        Face::Mono
    } else {
        Face::Ui
    };
    p.text(face, T_MICRO, x, cy, text, ink, w);
}

/// A row of a link or a host: smaller letters where a font is wider, never an ellipsis, because
/// what is cut could be what says where it leads.
fn whole(
    p: &mut Painter,
    (face, size): (Face, f32),
    (x, cy): (f32, f32),
    row: &str,
    ink: Rgb,
    w: f32,
) {
    let mut face = face;
    let mut wide = p.measure(face, size, row);
    if wide <= 0. && !row.trim().is_empty() {
        face = Face::Ui;
        wide = p.measure(face, size, row);
    }
    let size = if wide > w {
        size * w / wide - 0.1
    } else {
        size
    };
    p.text(face, size, x, cy, row, ink, w + 20.);
}

/// Draws what the mode marks on the picture. `place` turns the picture's pixels into the
/// window's. The caller has clipped to the stage.
pub(super) fn draw_marks(
    p: &mut Painter,
    look: &Look,
    marks: &[Mark],
    panel: Option<(&Panel, Option<usize>)>,
    stage: Rect,
    place: impl Fn(Point) -> (f32, f32),
) {
    let pal = &look.pal;
    let boxed = |b: Area| {
        let at = |x, y| place(Point { x, y });
        let ((x, y), (right, bottom)) = (at(b.left, b.top), at(b.right, b.bottom));
        Rect::new(x, y, right - x, bottom - y)
    };
    for mark in marks {
        let r = boxed(mark.bounds);
        match mark.kind {
            MarkKind::Selected => p.fill_a(r.inset(-2.), pal.selection, 0.38),
            // What could not be checked is asked to be looked at, not said to be sensitive.
            MarkKind::Doubtful => {
                let r = r.inset(-2.);
                p.rbox_a(r, 3., AMBER, 0.08);
                p.frame_dashed(r, 3., 1.5, 4., 3., AMBER_DEEP);
            }
            MarkKind::Line | MarkKind::Sensitive => {}
        }
    }
    let Some((panel, lit)) = panel else {
        return;
    };
    let found = &panel.found;
    for (i, piece) in found.pieces.iter().enumerate() {
        if found.redacted[i] {
            continue;
        }
        let r = boxed(piece.bounds);
        // On a picture made small the line would be all there is to see.
        let (air, line) = if r.h < 5. { (0.5, 1.) } else { (2., 1.5) };
        let r = r.inset(-air);
        let share = if lit == Some(i) { 0.34 } else { 0.16 };
        p.rbox_a(r, 3., AMBER, share);
        p.frame_dashed(r, 3., line, 1000., 0., AMBER_DEEP);
    }
    let ring = if look.high_contrast {
        pal.accent
    } else {
        mdcap_draw::look::ACCENT_LIGHT
    };
    for code in &found.codes {
        let Some(quad) = code.quad else {
            continue;
        };
        let points = quad.map(&place);
        let r = around(points).inset(-5.);
        if upright(points) {
            p.frame_dashed(r, 5., 2., 1000., 0., ring);
        } else {
            for i in 0..4 {
                side(p, points[i], points[(i + 1) % 4], ring);
            }
        }
        let w = p.measure(Face::Semibold, T_MICRO, code.tag()) + 18.;
        if r.w < w {
            continue;
        }
        let y = (r.y - 22.).max(stage.y + 2.);
        let tag = Rect::new(r.x.max(stage.x + 2.), y, w, 18.);
        p.rbox(tag, R_SMALL, ring);
        let ink = if look.high_contrast {
            pal.on_accent
        } else {
            WHITE
        };
        p.text_center(Face::Semibold, T_MICRO, tag, code.tag(), ink);
    }
}

/// The piece on the picture at a point of it.
pub(super) fn piece_at(found: &Found, at: [f32; 2]) -> Option<usize> {
    let pieces = found.pieces.iter().zip(&found.redacted);
    pieces.into_iter().position(|(piece, redacted)| {
        let b = piece.bounds;
        !redacted && (b.left..=b.right).contains(&at[0]) && (b.top..=b.bottom).contains(&at[1])
    })
}

fn around(points: [(f32, f32); 4]) -> Rect {
    let (x, y) = (points.map(|p| p.0), points.map(|p| p.1));
    let low = |v: [f32; 4]| v.into_iter().fold(f32::MAX, f32::min);
    let high = |v: [f32; 4]| v.into_iter().fold(f32::MIN, f32::max);
    Rect::new(low(x), low(y), high(x) - low(x), high(y) - low(y))
}

/// Whether the corners are those of an upright rectangle, near enough to draw one.
fn upright(points: [(f32, f32); 4]) -> bool {
    let r = around(points);
    points.iter().all(|(x, y)| {
        let near = |v: f32, a: f32, b: f32| (v - a).abs().min((v - b).abs());
        near(*x, r.x, r.right()) <= r.w * 0.06 + 1. && near(*y, r.y, r.bottom()) <= r.h * 0.06 + 1.
    })
}

/// One side of a turned code's outline, as a thin four-cornered shape.
fn side(p: &mut Painter, a: (f32, f32), b: (f32, f32), c: Rgb) {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length = dx.hypot(dy);
    if length <= 0. {
        return;
    }
    let (nx, ny) = (-dy / length, dx / length);
    let corners = [
        (a.0 + nx, a.1 + ny),
        (b.0 + nx, b.1 + ny),
        (b.0 - nx, b.1 - ny),
        (a.0 - nx, a.1 - ny),
    ];
    p.polygon(&corners, c);
}

#[cfg(test)]
mod tests {
    use mdshared_text::Bitmap;
    use mdshared_ui::{gfx::Gfx, segments::underline_rects};

    use super::*;

    /// The tabs are placed without a painter, where the toolkit draws them.
    #[test]
    fn the_sheets_tabs_are_hit_where_the_toolkit_draws_them() {
        let mut bitmap = Bitmap::new(8, 8);
        let mut gfx = Gfx::new();
        let mut p = Painter::new(&mut bitmap, &mut gfx, 1.);
        let piece = Piece {
            kind: "Bank account",
            text: String::new(),
            bounds: Area {
                left: 0.,
                top: 0.,
                right: 9.,
                bottom: 9.,
            },
            covered: Area {
                left: 0.,
                top: 0.,
                right: 9.,
                bottom: 9.,
            },
        };
        let found = Found {
            pieces: vec![piece; 12],
            ..Found::default()
        };
        let row = Rect::new(8., 100., 460., UNDERLINE_H);
        let ours = tab_rects(row, &segments(&found), &mut |f, s, t| p.measure(f, s, t));
        let theirs = underline_rects(&mut p, row, &segments(&found));
        for (a, b) in ours.iter().zip(&theirs) {
            for (a, b) in [(a.x, b.x), (a.y, b.y), (a.w, b.w), (a.h, b.h)] {
                assert!((a - b).abs() < 0.1, "{ours:?} {theirs:?}");
            }
        }
        assert_eq!(theirs.len(), 3);
    }

    fn even(_: Face, size: f32, words: &str) -> f32 {
        words.chars().count() as f32 * size * 0.5
    }

    fn row(words: &[&str], top: f32) -> Row {
        let words = words.iter().enumerate();
        Row {
            words: words
                .map(|(i, text)| mdcap_recognize::RowWord {
                    text: (*text).into(),
                    spaced: i > 0,
                    covered: false,
                })
                .collect(),
            whole: false,
            bounds: Some(Area {
                left: 0.,
                top,
                right: 50.,
                bottom: top + 10.,
            }),
        }
    }

    /// A line of the picture goes on as many lines as it needs, and none of it is lost; parts
    /// that stand apart on the picture stand apart here.
    #[test]
    fn the_read_words_are_set_in_the_width_there_is() {
        let long = "x".repeat(50);
        let found = Found {
            rows: vec![
                row(&["one", "two", "three"], 0.),
                row(&["four"], 12.),
                row(&[&long], 60.),
            ],
            ..Found::default()
        };
        // Ten letters a line.
        let set = Set::new(&found, 60., &mut even);
        let said: Vec<String> = set
            .lines
            .iter()
            .map(|line| line.words.iter().map(|w| w.text.as_str()).collect())
            .collect();
        assert_eq!(said[..3], ["onetwo", "three", "four"]);
        assert_eq!(said[3..].concat(), long);
        assert!(
            set.lines
                .iter()
                .flat_map(|l| &l.words)
                .all(|w| w.x + w.w <= 60.)
        );
        // A gap before the third line, and none before the second.
        assert_eq!(set.lines[2].y, 2. * LINE_H);
        assert_eq!(set.lines[3].y, 4. * LINE_H);
        assert_eq!(set.height, 9. * LINE_H);
        // The part of a word is that word.
        let at = set.at(&found, 5., 8.5 * LINE_H).unwrap();
        assert_eq!((at.line, at.word), (2, 0));
        // Text that reads from the right starts there.
        let turned = Found {
            right_to_left: true,
            ..found
        };
        let set = Set::new(&turned, 60., &mut even);
        assert_eq!(set.lines[0].words[0].x + set.lines[0].words[0].w, 60.);
        assert!(set.lines[0].words[1].x < set.lines[0].words[0].x);
    }

    #[test]
    fn a_long_note_is_wrapped_at_its_spaces() {
        let lines = wrap("aaa bbb cccc d", 10., 40., &mut even);
        assert_eq!(lines, ["aaa bbb", "cccc d"]);
    }
}
