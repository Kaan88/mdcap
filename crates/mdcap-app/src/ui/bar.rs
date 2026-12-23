//! The command bar over a capture: what it is at the left, what can be done with it at the
//! right, one of them the screen's primary button.
//!
//! A view says what its bar holds ([`Content`]: a title, a second line, the state's words and
//! the [`Part`]s in the order they stand), lays it out once ([`Bar::layout`], which needs no
//! painter, only the widths of words) and keeps the answer: drawing, hit tests, tooltips and the
//! accessibility tree all read the same rectangles. The Editor and the Recording view differ
//! only in their parts.

use super::{
    look::*,
    parts,
    shell::{self, CARD_WIDE},
};
use mdcap_library::HistoryEntry;
use mdcap_model::grid::days::Date;
use mdshared_text::image::Image;
use mdshared_ui::{
    controls::button::{self, Kind},
    gfx::{Face, Painter, Rect, Rgb},
    slider,
    tooltip::Over,
};

/// The side of an icon button.
const ICON: f32 = 32.;

/// How a part looks.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Art {
    Icon(&'static str),
    /// The star, filled when it is on.
    Star(bool),
    /// The drag-out chip with the capture's small picture.
    Drag,
    /// A button with an icon, which may be empty, and a word. One that folds is its icon alone on a narrow card.
    Button {
        icon: &'static str,
        kind: Kind,
        folds: bool,
    },
}

/// One thing at the bar's right end.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Part<K> {
    pub key: K,
    pub art: Art,
    /// The button's word, and its name for a screen reader.
    pub name: String,
    /// The tooltip; an empty one shows none.
    pub tip: String,
    pub enabled: bool,
    /// Chosen, as a mode that is on: the accent's tint.
    pub on: bool,
    /// What it opened is open.
    pub open: bool,
    /// A line stands before it, closing off the group.
    pub line: bool,
}

impl<K> Part<K> {
    pub fn new(key: K, art: Art, name: impl Into<String>, tip: impl Into<String>) -> Self {
        Self {
            key,
            art,
            name: name.into(),
            tip: tip.into(),
            enabled: true,
            on: false,
            open: false,
            line: false,
        }
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn on(mut self, on: bool) -> Self {
        self.on = on;
        self
    }

    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    /// The same part after a line.
    pub fn line(mut self) -> Self {
        self.line = true;
        self
    }

    /// Whether it is an icon with nothing round it. Those stand side by side; what has a frame
    /// stands 8 from another frame and 4 from an icon.
    fn bare(&self) -> bool {
        matches!(self.art, Art::Icon(_) | Art::Star(_))
    }

    /// Whether its word is drawn.
    fn worded(&self, folded: bool) -> bool {
        matches!(self.art, Art::Button { folds, .. } if !(folds && folded))
    }
}

/// What a bar holds.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Content<K> {
    pub title: String,
    /// The second line: program, when, size.
    pub meta: String,
    /// What state it is in: "Saved", "View only". It keeps its room when the line is short.
    pub state: String,
    /// Left to right.
    pub parts: Vec<Part<K>>,
}

/// A bar laid out.
#[derive(Clone, Debug)]
pub(super) struct Bar<K> {
    rect: Rect,
    /// The room of the two lines of words.
    words: Rect,
    /// The second line's own part of the room; the state's words follow it.
    meta_w: f32,
    title: String,
    meta: String,
    state: String,
    placed: Vec<(Part<K>, Rect)>,
    lines: Vec<Rect>,
    folded: bool,
}

/// How a bar is drawn now.
#[derive(Clone, Copy, Debug)]
pub(super) struct State<'a, K> {
    pub hover: Option<K>,
    pub pressed: Option<K>,
    /// The part the keyboard is visibly on.
    pub focus: Option<K>,
    /// The capture's small picture, for the chip.
    pub picture: Option<&'a Image>,
    pub progress: Option<Progress>,
}

impl<K> Default for State<'_, K> {
    fn default() -> Self {
        Self {
            hover: None,
            pressed: None,
            focus: None,
            picture: None,
            progress: None,
        }
    }
}

/// The two pixels at the bar's foot while something runs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Progress {
    /// No end is known; the run's phase from 0 to 1, or none where nothing may move.
    Running(Option<f32>),
    /// This much is done, 0 to 1.
    Done(f32),
}

/// What stands between two facts of a second line, and between a name and its key.
pub(super) const DOT: &str = " \u{b7} ";

/// Today in the user's own time zone.
pub(super) fn today() -> Date {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64);
    date(now).0
}

/// The day and the time of day of a capture, in the user's own time zone.
pub(super) fn date(time_ms: u64) -> (Date, String) {
    let f = mdcap_library::local_fields(time_ms).unwrap_or_default();
    (
        Date::new(f.year as i32, f.month, f.day),
        format!("{:02}:{:02}", f.hour, f.minute),
    )
}

/// What a day is called in a line of facts: "Today", "Yesterday", a weekday of this week, or
/// its date.
fn day(date: Date, today: Date) -> String {
    match today.number() - date.number() {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        ago if (2..=today.weekday() as i64).contains(&ago) => date.weekday_name().into(),
        _ => date.short(today),
    }
}

/// What a bar says of a capture.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct About {
    pub title: String,
    /// The program, when the title is not already its name.
    pub program: String,
    pub day: String,
    pub clock: String,
    /// The shown picture's size.
    pub size: Option<(u32, u32)>,
}

impl About {
    pub fn of(entry: &HistoryEntry, today: Date) -> Self {
        let capture = &entry.capture;
        let (taken, clock) = date(capture.time_ms);
        let (title, app) = (capture.title.trim(), capture.app.trim());
        let kind = match capture.kind {
            mdcap_model::journal::CaptureKind::Recording => "Recording",
            _ => "Screenshot",
        };
        let (title, program) = match (title, app) {
            ("", "") => (kind, ""),
            ("", app) => (app, ""),
            both => both,
        };
        Self {
            title: title.into(),
            program: program.into(),
            day: day(taken, today),
            clock,
            size: None,
        }
    }

    pub fn sized(mut self, (w, h): (u32, u32)) -> Self {
        self.size = (w > 0 && h > 0).then_some((w, h));
        self
    }

    /// The second line: "Fennel \u{b7} Today 14:02 \u{b7} 1624 \u{d7} 920" with `facts` after
    /// it, or on a narrow card "Fennel \u{b7} 14:02".
    pub fn meta(&self, wide: bool, facts: &[&str]) -> String {
        let mut all = Vec::new();
        if !self.program.is_empty() {
            all.push(self.program.clone());
        }
        // The time alone says nothing of a capture of another day.
        if wide || self.day != "Today" {
            all.push(format!("{} {}", self.day, self.clock));
        } else {
            all.push(self.clock.clone());
        }
        if wide {
            all.extend(self.size.map(|(w, h)| format!("{w} \u{d7} {h}")));
            all.extend(facts.iter().map(|fact| fact.to_string()));
        }
        all.join(DOT)
    }

    /// Three short lines for a thumbnail's tooltip.
    pub fn tip(&self) -> String {
        let when = format!("{} {}", self.day, self.clock);
        if self.program.is_empty() {
            format!("{}\n{when}", self.title)
        } else {
            format!("{}\n{}{DOT}{when}", self.title, self.program)
        }
    }
}

impl<K: Copy + PartialEq> Bar<K> {
    /// Lays the bar out on a card. Its words start at `x` ([`shell::ShellRects::bar_x`]).
    /// `measure` answers the width of some words: `|face, size, words| p.measure(..)`.
    pub fn layout(
        card: Rect,
        x: f32,
        content: Content<K>,
        mut measure: impl FnMut(Face, f32, &str) -> f32,
    ) -> Self {
        let rect = shell::bar(card);
        let folded = card.w < CARD_WIDE;
        let cy = card.y + shell::BAR_H / 2.;
        let mut placed: Vec<(Part<K>, Rect)> = Vec::new();
        let mut lines = Vec::new();
        let mut right = card.right() - S3;
        // From the right: the last part ends the bar, 12 from the card's edge.
        for part in content.parts.into_iter().rev() {
            let w = match &part.art {
                Art::Drag => parts::DRAG_W,
                Art::Button { kind, icon, .. } if part.worded(folded) => {
                    let face = if *kind == Kind::Primary {
                        Face::Semibold
                    } else {
                        Face::Ui
                    };
                    let word = measure(face, button::TEXT, &part.name);
                    let lead = match icon.is_empty() {
                        true => 0.,
                        false => button::LEADING_ICON + button::LEADING_GAP,
                    };
                    (word + 2. * button::PAD).round() + lead
                }
                _ => ICON,
            };
            if let Some((next, r)) = placed.last() {
                right = if next.line {
                    lines.push(Rect::new(r.x - S3, cy - 10., 1., 20.));
                    r.x - S3 - S2
                } else {
                    r.x - match (part.bare(), next.bare()) {
                        (true, true) => 0.,
                        (false, false) => S2,
                        _ => S1,
                    }
                };
            }
            let r = Rect::new(right - w, cy - button::HEIGHT / 2., w, button::HEIGHT);
            placed.push((part, r));
        }
        placed.reverse();
        let end = placed.first().map_or(right, |(_, r)| r.x - S3);
        let words = Rect::new(x, rect.y, (end - x).max(0.), rect.h);
        let mut meta_w = measure(Face::Ui, T_META, &content.meta);
        let mut state = content.state;
        if !state.is_empty() && !content.meta.is_empty() {
            state.insert_str(0, DOT);
        }
        if !state.is_empty() {
            // The state is never cut away: the line before it is.
            meta_w = meta_w.min((words.w - measure(Face::Ui, T_META, &state)).max(0.));
        }
        Self {
            rect,
            words,
            meta_w,
            title: content.title,
            meta: content.meta,
            state,
            placed,
            lines,
            folded,
        }
    }

    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// The parts with their places, left to right: the tab order.
    pub fn parts(&self) -> &[(Part<K>, Rect)] {
        &self.placed
    }

    /// Where a part is.
    pub fn part(&self, key: K) -> Option<Rect> {
        self.placed
            .iter()
            .find(|(part, _)| part.key == key)
            .map(|(_, r)| *r)
    }

    /// The usable part at a point.
    pub fn hit(&self, x: f32, y: f32) -> Option<K> {
        self.at(x, y)
            .filter(|(part, _)| part.enabled)
            .map(|(part, _)| part.key)
    }

    fn at(&self, x: f32, y: f32) -> Option<&(Part<K>, Rect)> {
        self.placed.iter().find(|(_, r)| r.contains(x, y))
    }

    /// The part at a point with its tooltip. A part that cannot be used has one too.
    pub fn over(&self, x: f32, y: f32) -> Option<Over<K>> {
        let (part, r) = self.at(x, y)?;
        (!part.tip.is_empty()).then(|| Over {
            key: part.key,
            text: part.tip.clone(),
            anchor: *r,
        })
    }

    /// Everything the bar says in words, for a screen reader.
    pub fn words(&self) -> String {
        format!("{}. {}{}", self.title, self.meta, self.state)
    }

    pub fn words_rect(&self) -> Rect {
        self.words
    }

    /// Draws the bar on the card, whose colour it stands on.
    pub fn draw(&self, p: &mut Painter, look: &Look, state: &State<'_, K>) {
        let pal = &look.pal;
        let ground = look.card();
        let at = self.words;
        let cy = self.rect.y + shell::BAR_H / 2.;
        p.text(
            Face::Semibold,
            T_STRONG,
            at.x,
            cy - 8.,
            &self.title,
            pal.text,
            at.w,
        );
        // A pixel of room each, so that a word that fits is never elided by a rounding.
        let w = self.meta_w + 1.;
        let y = cy + 10.;
        p.text(Face::Ui, T_META, at.x, y, &self.meta, pal.muted, w);
        let room = (at.w - self.meta_w).max(0.) + 1.;
        let x = at.x + self.meta_w;
        p.text(Face::Ui, T_META, x, y, &self.state, pal.muted, room);
        for line in &self.lines {
            parts::vline(p, pal.line, line.x, line.y, line.h);
        }
        for (part, r) in &self.placed {
            self.draw_part(p, look, part, *r, ground, state);
        }
        let foot = Rect::new(self.rect.x + 1., self.rect.bottom(), self.rect.w - 1., 1.);
        parts::hline(p, pal.line, foot.x, foot.y, foot.w);
        let run = Rect::new(foot.x, foot.y - 1., foot.w, 2.);
        match state.progress {
            Some(Progress::Running(phase)) => {
                slider::draw_progress_indeterminate_at(p, pal, run, phase);
            }
            Some(Progress::Done(part)) => slider::draw_progress(p, pal, run, part),
            None => {}
        }
    }

    fn draw_part(
        &self,
        p: &mut Painter,
        look: &Look,
        part: &Part<K>,
        r: Rect,
        ground: Rgb,
        state: &State<'_, K>,
    ) {
        let is = |key: Option<K>| part.enabled && key == Some(part.key);
        let pose = button::Look {
            hovered: is(state.hover),
            pressed: is(state.pressed),
            open: part.open,
            focused: is(state.focus),
            disabled: !part.enabled,
            high_contrast: look.high_contrast,
            ..Default::default()
        };
        match &part.art {
            Art::Star(true) if part.enabled => {
                // The button's own fill and ring under the filled star.
                parts::icon_btn(p, look, r, "", pose);
                parts::star(p, r.cx(), r.cy());
            }
            Art::Star(_) => parts::icon_btn(p, look, r, parts::icons::STAR, pose),
            Art::Icon(icon) if part.on => {
                parts::icon_on(p, look, r, icon, ground);
                if pose.focused {
                    mdshared_ui::focus::draw_ring(p, &look.pal, r, R_CONTROL);
                }
            }
            Art::Icon(icon) => parts::icon_btn(p, look, r, icon, pose),
            Art::Drag => {
                parts::drag_chip(p, look, r, state.picture, ground, false, pose);
                if pose.focused {
                    mdshared_ui::focus::draw_ring(p, &look.pal, r, R_CONTROL);
                }
            }
            Art::Button { icon, kind, .. } => {
                if part.worded(self.folded) {
                    let pal = &look.pal;
                    let icon = (!icon.is_empty()).then_some(*icon);
                    button::draw_with_icon(p, pal, r, icon, &part.name, *kind, pose);
                } else {
                    parts::icon_btn(p, look, r, icon, pose);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::shell::{View, Words};
    use super::*;
    use mdshared_ui::glyph;

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Key {
        Star,
        Drag,
        Save,
        Copy,
        More,
    }

    fn words(_: Face, size: f32, s: &str) -> f32 {
        s.chars().count() as f32 * size * 0.54
    }

    fn content(title: &str) -> Content<Key> {
        let button = |icon, kind, folds| Art::Button { icon, kind, folds };
        Content {
            title: title.into(),
            meta: "Fennel \u{b7} Today 14:02 \u{b7} 1624 \u{d7} 920".into(),
            state: "Not saved".into(),
            parts: vec![
                Part::new(Key::Star, Art::Star(false), "Star", "Star \u{b7} S"),
                Part::new(Key::Drag, Art::Drag, "Drag out", "Drag out").line(),
                Part::new(
                    Key::Save,
                    button(glyph::SAVE_AS, Kind::Secondary, true),
                    "Save as\u{2026}",
                    "Ctrl+S",
                ),
                Part::new(
                    Key::Copy,
                    button(glyph::COPY, Kind::Primary, false),
                    "Copy",
                    "Ctrl+C",
                ),
                Part::new(Key::More, Art::Icon(glyph::MORE), "More", "More"),
            ],
        }
    }

    fn at(w: f32, title: &str) -> (shell::ShellRects, Bar<Key>) {
        let s = shell::shell(w, 740., View::Editor, Words::default());
        let bar = Bar::layout(s.card, s.bar_x(), content(title), words);
        (s, bar)
    }

    #[test]
    fn save_as_is_a_button_on_a_wide_card_and_an_icon_on_a_narrow_one() {
        // The strip takes 128 of the window, so the card is 760 wide at 888.
        for (w, folded) in [(887., true), (888., false), (719., true), (1720., false)] {
            let (_, bar) = at(w, "Weekly orders");
            let save = bar.part(Key::Save).unwrap();
            assert_eq!(save.w == ICON, folded, "{w}");
            assert!(
                bar.part(Key::Copy).unwrap().w > 70.,
                "the primary never folds"
            );
        }
    }

    #[test]
    fn parts_stand_in_their_order_apart_from_each_other_and_from_the_words() {
        for w in [560., 640., 719., 720., 888., 1120., 1720.] {
            let (s, bar) = at(w, &"A long title of a window ".repeat(12));
            let words = bar.words_rect();
            assert!(words.w > 0. && words.x == s.bar_x(), "{w}");
            let mut from = words.right();
            for (_, r) in bar.parts() {
                assert!(r.x >= from - 0.01, "{w}: {r:?}");
                assert_eq!(r.cy(), shell::bar(s.card).cy());
                from = r.right();
            }
            assert_eq!(from, s.card.right() - S3);
            if let Some(left) = s.left {
                assert_eq!(shell::library_row(left).cy(), bar.parts()[0].1.cy());
            }
        }
    }

    #[test]
    fn the_words_room_never_goes_negative_and_the_state_keeps_its_own() {
        let card = Rect::new(0., 40., 200., 300.);
        let bar = Bar::layout(card, 48., content("A title"), words);
        assert_eq!(bar.words_rect().w, 0.);
        let (_, bar) = at(560., "A title");
        let state = words(Face::Ui, T_META, " \u{b7} Not saved");
        assert!(bar.meta_w + state <= bar.words_rect().w + 0.01);
        assert!(bar.words().ends_with("Not saved"));
    }

    #[test]
    fn the_second_line_has_a_long_and_a_short_form() {
        use mdcap_model::{
            ids::CaptureId,
            journal::{Capture, CaptureKind},
        };
        let now = 1_797_000_000_000;
        let mut entry = HistoryEntry {
            capture: Capture::new(CaptureId::new(now, 1), now, CaptureKind::Screenshot),
            directory: None,
            journal_uncertain: false,
            annotation_uncertain: false,
            stray_damage: false,
        };
        entry.capture.title = "Weekly orders".into();
        entry.capture.app = "Fennel".into();
        let (today, clock) = date(now);
        let about = About::of(&entry, today).sized((1624, 920));
        assert_eq!(
            about.meta(true, &["Annotated"]),
            format!("Fennel \u{b7} Today {clock} \u{b7} 1624 \u{d7} 920 \u{b7} Annotated")
        );
        assert_eq!(
            about.meta(false, &["Annotated"]),
            format!("Fennel \u{b7} {clock}")
        );
        // Another day is always named: the time alone would be taken for today's.
        let later = Date::of_number(today.number() + 40);
        assert!(!About::of(&entry, later).meta(false, &[]).contains("Today"));
        // With no title the program is the title and is not said twice.
        entry.capture.title.clear();
        let about = About::of(&entry, today);
        assert_eq!(about.title, "Fennel");
        assert_eq!(about.meta(false, &[]), clock);
        entry.capture.app.clear();
        assert_eq!(About::of(&entry, today).title, "Screenshot");
    }

    #[test]
    fn days_are_named_until_they_are_a_week_old() {
        // 23 December 2026 is a Wednesday.
        let today = Date::new(2026, 12, 23);
        let named = |d| day(Date::new(2026, 12, d), today);
        assert_eq!(named(23), "Today");
        assert_eq!(named(22), "Yesterday");
        assert_eq!(named(21), "Monday");
        assert_eq!(named(20), "20 Dec");
    }

    #[test]
    fn a_part_is_hit_where_it_is_drawn_and_a_disabled_one_only_says_what_it_is() {
        let s = shell::shell(1120., 740., View::Editor, Words::default());
        let mut content = content("A title");
        content.parts[3].enabled = false;
        let bar = Bar::layout(s.card, s.bar_x(), content, words);
        for (part, r) in bar.parts() {
            let hit = bar.hit(r.cx(), r.cy());
            assert_eq!(hit, (part.key != Key::Copy).then_some(part.key));
            assert_eq!(bar.over(r.cx(), r.cy()).unwrap().key, part.key);
        }
        assert_eq!(bar.hit(s.card.x + 20., bar.rect().cy()), None);
    }
}
