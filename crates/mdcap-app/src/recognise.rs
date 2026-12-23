//! Text recognition as the editor and the overlay offer it: one mode over the picture in
//! which words can be selected and copied, codes looked at, and sensitive items covered.
//!
//! The hosts keep the pointer, the keys and the clipboard. This module keeps the state, does
//! the reading in the helper process ([`helper`]), and draws what is over the picture
//! ([`draw`]). What was read never goes to a log, the journal or a crash report: it lives in
//! [`TextMode`] and is gone with it.

#[path = "recognise/draw.rs"]
mod draw;
#[path = "recognise/helper.rs"]
mod helper;
#[path = "recognise/open.rs"]
mod open;

pub(crate) use draw::{Overlaid, draw_card, draw_marks};
pub(crate) use helper::{MODE, run_worker};
pub(crate) use open::{finish as finish_opening, launch};

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use mdcap_draw::{
    icons,
    toolbar::{Group, Item, Strip},
};
use mdcap_library::annotations::{Crop, Document, Geometry, Object, Point as DocumentPoint};
use mdcap_recognize::{Card, LinkCard, Mark, MarkKind, Point, Press, Reader, Rect as Area};
use mdshared_text::image::Image;
use mdshared_ui::{gfx::Rect, glyph};

use crate::annotation::Command;

/// What the options row offers while the mode is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextCommand {
    /// Copy the selected words, or all of the text when none are selected.
    Copy,
    RedactAll,
    /// Read again in the installed language at this index.
    Language(usize),
    /// Show a code that the decoder found but could not place.
    Code(usize),
    Leave,
}

/// What a code's card offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CardCommand {
    Copy,
    Open,
    Close,
}

/// What pressing a card item asks of the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CardAsk {
    Copy(String),
    /// The inspected target, shown in full on the card before this press.
    Open(String),
    Nothing,
    /// Not done, and why.
    Refused(&'static str),
}

/// How long a card must have been up before its link can be opened: past a double-click, so
/// the click that showed the card never opens what it shows.
const OPEN_AFTER: Duration = Duration::from_millis(700);
/// How many of the installed languages the options row offers.
const LANGUAGES: usize = 4;

/// The language the user last picked, for the rest of this process. Without a pick Windows
/// uses its own order.
static LANGUAGE: Mutex<Option<String>> = Mutex::new(None);

enum State {
    Reading(helper::Pending),
    Shown(Box<Reader>),
}

struct Shown {
    code: usize,
    since: Instant,
}

/// What a finished reading comes to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Finished {
    /// There is something to show; the note says what.
    Shown(String),
    /// There is nothing, and the mode is over; the note says why.
    Ended(String),
}

pub(crate) struct TextMode {
    state: State,
    size: (u32, u32),
    /// The document the picture was made with. When the host's differs, the picture is not
    /// what was read.
    document: Document,
    card: Option<Shown>,
    /// The picked language it is read in.
    asked: Option<String>,
}

impl TextMode {
    /// Starts reading the picture as it is shown. The picture is shared, not copied, so this
    /// takes no time on the interface's thread. `wake` runs on a worker when
    /// [`poll`](Self::poll) has something to answer. Dropping the mode ends the reading and
    /// its process.
    pub(crate) fn start(
        image: Arc<Image>,
        document: &Document,
        wake: impl Fn() + Send + 'static,
    ) -> Self {
        let language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner()).clone();
        Self {
            size: (image.width, image.height),
            state: State::Reading(helper::Pending::start(image, language.clone(), wake)),
            document: document.clone(),
            card: None,
            asked: language,
        }
    }

    #[cfg(test)]
    pub(crate) fn shown(
        found: mdcap_recognize::Recognition,
        size: (u32, u32),
        document: &Document,
    ) -> Self {
        Self {
            state: State::Shown(Box::new(Reader::new(found))),
            size,
            document: document.clone(),
            card: None,
            asked: None,
        }
    }

    /// The result, once: a result for another document than the host's is dropped.
    pub(crate) fn poll(&mut self, document: &Document) -> Option<Finished> {
        let State::Reading(pending) = &self.state else {
            return None;
        };
        let result = pending.poll()?;
        if !self.reads(document) {
            return Some(Finished::Ended(
                "The picture changed while it was read. Try again.".into(),
            ));
        }
        Some(match result {
            Ok(found) => {
                let reader = Reader::new(found);
                let summary = reader.summary();
                if reader.is_empty() {
                    self.forget_language();
                    Finished::Ended(summary)
                } else {
                    self.state = State::Shown(Box::new(reader));
                    Finished::Shown(summary)
                }
            }
            Err(reason) => Finished::Ended(reason),
        })
    }

    /// Goes back to Windows' own order after a reading in the picked language found nothing:
    /// the mode is over, and with it the row on which another language could be picked.
    fn forget_language(&self) {
        let mut picked = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        if self.asked.is_some() && *picked == self.asked {
            *picked = None;
        }
    }

    /// Whether the picture that was read is the one this document makes.
    pub(crate) fn reads(&self, document: &Document) -> bool {
        self.document == *document
    }

    pub(crate) fn reader(&self) -> Option<&Reader> {
        match &self.state {
            State::Shown(reader) => Some(reader),
            State::Reading(_) => None,
        }
    }

    fn reader_mut(&mut self) -> Option<&mut Reader> {
        match &mut self.state {
            State::Shown(reader) => Some(reader),
            State::Reading(_) => None,
        }
    }

    pub(crate) fn select_all(&mut self) {
        if let Some(reader) = self.reader_mut() {
            reader.select_all();
        }
    }

    /// The selected text, for `Ctrl+C`.
    pub(crate) fn selected(&self) -> Result<String, &'static str> {
        let Some(reader) = self.reader() else {
            return Err("The text is still being read.");
        };
        reader.copy().ok_or(if reader.has_text() {
            "Drag over the words to copy, or press Ctrl+A for all of them."
        } else {
            "There is no text to copy."
        })
    }

    /// The selected text, or all of it, for the Copy item.
    pub(crate) fn copy_item(&self) -> Result<String, &'static str> {
        self.reader()
            .and_then(|reader| reader.copy().or_else(|| reader.copy_all()))
            .ok_or("There is no text to copy.")
    }

    /// A press on the picture, in its pixels.
    pub(crate) fn press(&mut self, at: DocumentPoint, tolerance: f32, now: Instant) {
        self.card = None;
        if let Some(reader) = self.reader_mut()
            && let Press::Code(code) = reader.press(point(at), tolerance)
        {
            self.card = Some(Shown { code, since: now });
        }
    }

    /// Answers whether the selection changed. `unit` is one screen pixel in picture pixels.
    pub(crate) fn drag(&mut self, at: DocumentPoint, unit: f32) -> bool {
        self.reader_mut()
            .is_some_and(|reader| reader.drag(point(at), unit))
    }

    pub(crate) fn dragging(&self) -> bool {
        self.reader().is_some_and(Reader::dragging)
    }

    pub(crate) fn release(&mut self) {
        if let Some(reader) = self.reader_mut() {
            reader.release();
        }
    }

    /// Closes the card. Answers whether one was open.
    pub(crate) fn close_card(&mut self) -> bool {
        self.card.take().is_some()
    }

    pub(crate) fn marks(&self) -> Vec<Mark> {
        self.reader().map(Reader::marks).unwrap_or_default()
    }

    /// The outlines of the codes that have a place.
    pub(crate) fn outlines(&self) -> Vec<[Point; 4]> {
        self.reader()
            .map(|reader| reader.codes().iter().filter_map(|code| code.quad).collect())
            .unwrap_or_default()
    }

    /// The options row while the mode is on: what to do with the text, then the way out.
    pub(crate) fn groups(&self) -> (Vec<Group<Command>>, Vec<Group<Command>>) {
        let text = |command| Command::Text(command);
        let mut left = vec![Group::new(vec![Item::caption(
            if self.reader().is_some() {
                "Text"
            } else {
                "Reading the text…"
            },
        )])];
        if let Some(reader) = self.reader() {
            let (label, tip) = if reader.has_selection() {
                ("Copy selected", "Copy the selected text · Ctrl+C")
            } else {
                ("Copy all text", "Copy all the text · Ctrl+A, Ctrl+C")
            };
            let (count, tip_redact) = self.redact_tip(reader);
            left.push(Group::new(vec![
                Item::button(
                    text(TextCommand::Copy),
                    Some(glyph::COPY),
                    label,
                    false,
                    tip,
                )
                .enabled(reader.has_text()),
                Item::button(
                    text(TextCommand::RedactAll),
                    Some(icons::REDACT),
                    if count > 0 {
                        format!("Redact all ({count})")
                    } else {
                        "Redact all".into()
                    },
                    false,
                    tip_redact,
                )
                .enabled(count > 0),
            ]));
            let unplaced: Vec<_> = reader
                .codes()
                .iter()
                .enumerate()
                .filter(|(_, code)| code.quad.is_none())
                .take(3)
                .filter_map(|(i, _)| Some((i, reader.card(i)?)))
                .map(|(i, card)| {
                    Item::text(
                        text(TextCommand::Code(i)),
                        card.title,
                        "Show what this code says",
                    )
                })
                .collect();
            if !unplaced.is_empty() {
                left.push(Group::new(unplaced));
            }
            let (installed, used) = reader.languages();
            if installed.len() > 1 {
                let mut items = vec![Item::caption("Read as")];
                items.extend(
                    installed
                        .iter()
                        .take(LANGUAGES)
                        .enumerate()
                        .map(|(i, tag)| {
                            Item::text(
                                text(TextCommand::Language(i)),
                                tag.clone(),
                                format!("Read the text again as {tag}"),
                            )
                            .on(used == Some(tag))
                        }),
                );
                left.push(Group::joined(items));
            }
        }
        let right = vec![Group::new(vec![Item::button(
            text(TextCommand::Leave),
            None,
            "Done",
            false,
            "Back to the picture · Esc",
        )])];
        (left, right)
    }

    pub(crate) fn redact_tip(&self, reader: &Reader) -> (usize, String) {
        match reader.redactions(self.size) {
            None => (
                0,
                reader
                    .unchecked()
                    .unwrap_or_else(|| "Sensitive items were not looked for.".into()),
            ),
            Some(plan) if plan.boxes.is_empty() && plan.gaps.is_empty() => (
                0,
                "No e-mail addresses, phone or card numbers, IBANs, IP addresses or keys were \
                 found"
                    .into(),
            ),
            Some(plan) if plan.boxes.is_empty() => (
                0,
                format!("Nothing to cover for certain: {}", plan.gaps.join("; ")),
            ),
            Some(plan) => (
                plan.boxes.len(),
                "Put a solid redaction on each marked item".into(),
            ),
        }
    }

    pub(crate) fn show_code(&mut self, code: usize, now: Instant) {
        if self.reader().is_some_and(|r| r.card(code).is_some()) {
            self.card = Some(Shown { code, since: now });
        }
    }

    /// Remembers the installed language at `index` for the next readings. Answers whether it
    /// is another one than was used, so the picture is to be read again.
    pub(crate) fn pick_language(&self, index: usize) -> bool {
        let Some((installed, used)) = self.reader().map(Reader::languages) else {
            return false;
        };
        let Some(tag) = installed.get(index).filter(|tag| used != Some(tag)) else {
            return false;
        };
        *LANGUAGE.lock().unwrap_or_else(|e| e.into_inner()) = Some(tag.clone());
        true
    }

    /// The boxes Redact all covers, as document corners from `origin` (the crop's), and what
    /// to say once they were or were not applied. `None` when nothing can be covered, or the
    /// picture is no longer the one that was read.
    pub(crate) fn redactions(
        &self,
        document: &Document,
        [x, y]: DocumentPoint,
    ) -> Option<Covering> {
        if !self.reads(document) {
            return None;
        }
        let reader = self.reader()?;
        let plan = reader.redactions(self.size)?;
        (!plan.boxes.is_empty()).then(|| Covering {
            leftover: Leftover::new(&reader.marks(), document.crop),
            boxes: plan
                .boxes
                .iter()
                .map(|b| ([b.left + x, b.top + y], [b.right + x, b.bottom + y]))
                .collect(),
            complete: plan.gaps.is_empty(),
            plan,
        })
    }

    /// The open card, laid out in `room` beside its code. `place` turns the picture's pixels
    /// into `room`'s units.
    pub(crate) fn card(&self, room: Rect, place: impl Fn(Point) -> (f32, f32)) -> Option<CardView> {
        let reader = self.reader()?;
        let shown = self.card.as_ref()?;
        let card = reader.card(shown.code)?;
        let anchor = reader.codes()[shown.code].quad.map(|quad| {
            let points = quad.map(&place);
            let x = points.map(|p| p.0);
            let y = points.map(|p| p.1);
            let low = |v: [f32; 4]| v.into_iter().fold(f32::MAX, f32::min);
            let high = |v: [f32; 4]| v.into_iter().fold(f32::MIN, f32::max);
            Rect::new(low(x), low(y), high(x) - low(x), high(y) - low(y))
        });
        CardView::layout(card, room, anchor)
    }

    /// Acts on a card item the user pressed. The host passes the card as it is on screen, so
    /// what opens is what was shown.
    pub(crate) fn card_press(
        &mut self,
        view: &CardView,
        command: CardCommand,
        now: Instant,
    ) -> CardAsk {
        let Some(shown) = &self.card else {
            return CardAsk::Nothing;
        };
        match command {
            CardCommand::Close => {
                self.card = None;
                CardAsk::Nothing
            }
            CardCommand::Copy => self
                .reader()
                .and_then(|reader| reader.code_text(shown.code))
                .map_or(CardAsk::Nothing, |text| CardAsk::Copy(text.into())),
            CardCommand::Open => match view.opens() {
                Some(target) if now.saturating_duration_since(shown.since) >= OPEN_AFTER => {
                    CardAsk::Open(target.into())
                }
                Some(_) => CardAsk::Refused("Look at the link first, then press Open."),
                None => CardAsk::Nothing,
            },
        }
    }
}

/// A language's name in the user's own language, "English" for `en-US`, or the tag where
/// Windows has none.
pub(crate) fn language_name(tag: &str) -> String {
    use windows::{
        Win32::Globalization::{GetLocaleInfoEx, LOCALE_SLOCALIZEDLANGUAGENAME},
        core::HSTRING,
    };
    let mut name = [0u16; 128];
    // SAFETY: The tag is a live, terminated string, and Windows writes at most the buffer.
    let len = unsafe {
        GetLocaleInfoEx(
            &HSTRING::from(tag),
            LOCALE_SLOCALIZEDLANGUAGENAME,
            Some(&mut name),
        )
    };
    match usize::try_from(len) {
        Ok(len) if len > 1 => String::from_utf16_lossy(&name[..len - 1]),
        _ => tag.into(),
    }
}

/// What Redact all is about to cover.
pub(crate) struct Covering {
    pub boxes: Vec<(DocumentPoint, DocumentPoint)>,
    /// Whether everything found is covered once `boxes` are.
    pub complete: bool,
    /// The lines that hold what the boxes do not cover for certain.
    pub leftover: Option<Leftover>,
    plan: mdcap_recognize::Redactions,
}

impl Covering {
    pub(crate) fn told(&self, applied: bool) -> String {
        self.plan.told(applied)
    }
}

/// The doubtful lines of a reading after its boxes were covered. They stay marked until the
/// user has covered them too, because the note only says that there are some.
pub(crate) struct Leftover {
    lines: Vec<Mark>,
    crop: Option<Crop>,
}

impl Leftover {
    fn new(marks: &[Mark], crop: Option<Crop>) -> Option<Self> {
        let lines: Vec<_> = marks
            .iter()
            .filter(|mark| mark.kind == MarkKind::Doubtful)
            .copied()
            .collect();
        (!lines.is_empty()).then_some(Self { lines, crop })
    }

    /// The marks to show, in the picture's pixels: those no redaction holds. There are none
    /// with another crop than the one that was read, or once every redaction was taken back.
    pub(crate) fn marks(&self, document: &Document) -> Vec<Mark> {
        let redacted = |object: &Object| matches!(object.shape, Geometry::Redact { .. });
        if document.crop != self.crop || !document.objects.iter().any(redacted) {
            return Vec::new();
        }
        let (x, y) = self
            .crop
            .map_or((0., 0.), |crop| (crop.x as f32, crop.y as f32));
        let covers = |mark: &Mark| {
            let b = mark.bounds;
            document.objects.iter().any(|object| match object.shape {
                Geometry::Redact { from, to, .. } => {
                    from[0].min(to[0]) <= b.left + x
                        && from[1].min(to[1]) <= b.top + y
                        && from[0].max(to[0]) >= b.right + x
                        && from[1].max(to[1]) >= b.bottom + y
                }
                _ => false,
            })
        };
        self.lines
            .iter()
            .filter(|mark| !covers(mark))
            .copied()
            .collect()
    }
}

fn point([x, y]: DocumentPoint) -> Point {
    Point { x, y }
}

const CARD_W: f32 = 292.;
/// What a link gets that would need more than [`NARROW_ROWS`] rows.
const WIDE_W: f32 = 440.;
const NARROW_ROWS: usize = 4;
/// Between the outline of a code and its card.
const CARD_GAP: f32 = 15.;
const CARD_PAD: f32 = 12.;
const TITLE_ROW: f32 = 22.;
const ROW: f32 = 17.;
const BUTTONS: f32 = 38.;
/// The widest a fixed-width character is taken to be at the card's size. The drawing makes the
/// letters smaller where a font is wider, so a row of a link is never cut.
const COLUMN: f32 = 7.4;
/// How many rows of a text that is only copied are shown.
const TEXT_ROWS: usize = 6;

/// A code's card laid out: what it says, and where its buttons are.
pub(crate) struct CardView {
    pub rect: Rect,
    pub title: &'static str,
    pub rows: Vec<String>,
    /// Where the link goes, on as many rows as its host needs.
    pub host: Vec<String>,
    pub warnings: Vec<&'static str>,
    pub strip: Strip<CardCommand>,
    /// The link, when all of it is on the card.
    target: Option<String>,
}

impl CardView {
    fn layout(card: Card, room: Rect, anchor: Option<Rect>) -> Option<Self> {
        let fits = |w: f32| ((w - 2. * CARD_PAD) / COLUMN).floor() as usize * NARROW_ROWS;
        let long = card.text.chars().count() > fits(CARD_W);
        let w = if long { WIDE_W } else { CARD_W }.min(room.w - 16.);
        let columns = ((w - 2. * CARD_PAD) / COLUMN).floor();
        if columns < 12. || room.h < 140. {
            return None;
        }
        let columns = columns as usize;
        let mut host = Vec::new();
        let mut warnings = Vec::new();
        let mut target = None;
        let height = |rows: usize, lines: usize| {
            2. * CARD_PAD + TITLE_ROW + (rows + lines) as f32 * ROW + BUTTONS
        };
        let rows = match card.link {
            Some(link) => {
                let rows: Vec<String> = link.rows(columns).into_iter().map(Into::into).collect();
                host = host_lines(&link, columns);
                warnings = link.warnings;
                if height(rows.len(), host.len() + warnings.len()) <= room.h - 16. {
                    target = Some(link.target);
                    rows
                } else {
                    // Not all of it fits, so it is not offered to open.
                    warnings = vec!["This link is too long to show in full: copy it instead."];
                    // The end of the host says whose it is, so that part is what stays.
                    let fits = ((room.h - 16. - height(0, 1)) / ROW).max(1.) as usize;
                    if host.len() > fits {
                        host.drain(..host.len() - fits);
                        host[0].insert(0, '…');
                    }
                    first_rows(rows, (fits - host.len()).min(3))
                }
            }
            None => {
                let chars: Vec<char> = card.text.chars().collect();
                let rows = chars.chunks(columns).map(|row| row.iter().collect());
                first_rows(rows.collect(), TEXT_ROWS)
            }
        };
        let h = height(rows.len(), host.len() + warnings.len());
        // Beside the code, where it covers neither the text nor the bar under the selection.
        let (x, y) = match anchor {
            Some(a) if a.right() + CARD_GAP + w <= room.right() - 8. => {
                (a.right() + CARD_GAP, a.y - 9.)
            }
            Some(a) if a.x - CARD_GAP - w >= room.x + 8. => (a.x - CARD_GAP - w, a.y - 9.),
            Some(a) if a.bottom() + 8. + h <= room.bottom() - 8. => (a.x, a.bottom() + 8.),
            Some(a) if a.y - 8. - h >= room.y + 8. => (a.x, a.y - 8. - h),
            Some(a) => (a.right() + 8., a.y),
            None => (room.cx() - w / 2., room.cy() - h / 2.),
        };
        let inside = |v: f32, low: f32, high: f32| v.min(high).max(low);
        let rect = Rect::new(
            inside(x, room.x + 8., room.right() - 8. - w).round(),
            inside(y, room.y + 8., room.bottom() - 8. - h).round(),
            w,
            h,
        );
        // Neither is the accent's: that is the bar's Copy text.
        let mut items = vec![Item::button(
            CardCommand::Copy,
            Some(glyph::COPY),
            "Copy",
            false,
            "",
        )];
        if target.is_some() {
            items.push(Item::button(CardCommand::Open, None, "Open", false, ""));
        }
        items.push(Item::icon(CardCommand::Close, glyph::CLOSE, "Close"));
        let strip = Strip::layout(
            Rect::new(
                rect.x + 4.,
                rect.bottom() - BUTTONS - 4.,
                rect.w - 8.,
                BUTTONS,
            ),
            mdcap_draw::toolbar::Row {
                left: Vec::new(),
                right: vec![Group::new(items)],
            },
        );
        Some(Self {
            rect,
            title: card.title,
            rows,
            host,
            warnings,
            strip,
            target,
        })
    }

    /// The link the card shows in full, which is the only one it can open.
    fn opens(&self) -> Option<&str> {
        self.target.as_deref()
    }
}

/// "Goes to" and the whole host, on one row or on rows of its own.
fn host_lines(link: &LinkCard, columns: usize) -> Vec<String> {
    const GOES_TO: &str = "Goes to ";
    let Some(host) = &link.host else {
        return Vec::new();
    };
    if GOES_TO.len() + host.len() <= columns {
        return vec![format!("{GOES_TO}{host}")];
    }
    std::iter::once(GOES_TO.trim_end().to_owned())
        .chain(link.host_rows(columns).into_iter().map(Into::into))
        .collect()
}

/// The first rows of a longer text, with an ellipsis where it goes on.
fn first_rows(mut rows: Vec<String>, max: usize) -> Vec<String> {
    if rows.len() > max {
        rows.truncate(max);
        if let Some(last) = rows.last_mut() {
            last.pop();
            last.push('…');
        }
    }
    rows
}

/// A box in the picture's pixels as whole pixels that hold all of it.
fn whole(area: Area) -> mdcap_model::geom::Rect {
    let (x, y) = (area.left.floor() as i32, area.top.floor() as i32);
    mdcap_model::geom::Rect::new(
        x,
        y,
        area.right.ceil() as i32 - x,
        area.bottom.ceil() as i32 - y,
    )
}

#[cfg(test)]
#[path = "recognise/tests.rs"]
pub(crate) mod tests;
