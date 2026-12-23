//! The window's shell, the same round every view: the title row, the left column and the card.
//!
//! [`shell`] works out the rectangles from the window's size, the view and two text widths, with
//! no painter. Drawing, hit tests and the accessibility tree all read the [`ShellRects`] it
//! returns, so a picture and a click cannot disagree. What stands in the left column and on the
//! card is each view's own; the measures views share are here ([`bar`], [`stage`], [`list_row`]).

use super::{look::*, parts};
use mdshared_ui::{
    chrome::{self, WIN_BTN_W, WinButton},
    controls::{
        button,
        field::{self, FramedField},
    },
    focus,
    gfx::{Face, Painter, Rect, Rgb, mix},
    glyph,
};

/// The views that share the window. Text mode is a state of the Editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum View {
    /// A screenshot, or a capture that is still opening or could not be opened.
    Editor,
    Recording,
    Library,
    Settings,
}

impl View {
    /// Whether the view shows one capture, with the strip at its left.
    pub fn of_capture(self) -> bool {
        matches!(self, Self::Editor | Self::Recording)
    }

    /// The least window width at which the view keeps its left column, and the column's width.
    fn left(self) -> (f32, f32) {
        if self.of_capture() {
            (NARROW, STRIP_W)
        } else {
            (LIST_FROM, LIST_W)
        }
    }
}

pub(super) const TITLE_H: f32 = chrome::TITLE_H;
/// The command bar over a capture.
pub(super) const BAR_H: f32 = 48.;
/// The header of the Library and of a Settings page, and its title's centre line in it.
pub(super) const HEAD_H: f32 = 60.;
pub(super) const HEAD_CY: f32 = 32.;
/// The left column over a capture (the strip) and beside a list of captures or pages.
pub(super) const STRIP_W: f32 = 128.;
pub(super) const LIST_W: f32 = 208.;
/// Under this window width the strip goes and Back takes its place, and the title row's name
/// and "Capture" lose their words.
pub(super) const NARROW: f32 = 720.;
/// Under this window width the Library's and Settings' list goes.
pub(super) const LIST_FROM: f32 = 820.;
/// From this card width on a bar shows its buttons and its meta line in full.
pub(super) const CARD_WIDE: f32 = 760.;
/// From this window height on there is room for the dock's options and the timeline's sound.
pub(super) const TALL: f32 = 600.;
/// Where the left list's first row starts: its centre is the header title's.
pub(super) const LIST_TOP: f32 = TITLE_H + HEAD_CY - 15.;

const SEARCH_W: f32 = 440.;
const SEARCH_H: f32 = 28.;
const NAME_X: f32 = 38.;

/// The widths of the title row's words, measured once by the caller.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Words {
    pub name: f32,
    pub capture: f32,
}

impl Default for Words {
    /// About what Segoe UI gives; used until the first measure.
    fn default() -> Self {
        Self {
            name: 43.,
            capture: 48.,
        }
    }
}

impl Words {
    pub fn measure(p: &mut Painter) -> Self {
        Self {
            name: p.measure(Face::Semibold, T_BODY, NAME).ceil(),
            capture: p.measure(Face::Ui, T_BODY, CAPTURE).ceil(),
        }
    }
}

const NAME: &str = "mdcap";
const CAPTURE: &str = "Capture";
const SEARCH: &str = "Search captures";
const SEARCH_KEY: &str = "Ctrl+F";

/// A control of the shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Part {
    Search,
    Capture,
    Gear,
    Caption(WinButton),
    /// The way to the library while a narrow window has no strip.
    Back,
}

/// Where the shell's parts are, in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ShellRects {
    pub mark: Rect,
    /// `None` in a narrow window.
    pub name: Option<Rect>,
    pub search: Rect,
    pub capture: Rect,
    pub gear: Rect,
    /// Minimise, maximise, close.
    pub captions: [Rect; 3],
    /// `None` where the window is too narrow for the view's column.
    pub left: Option<Rect>,
    /// The content card, to the window's right and bottom edges.
    pub card: Rect,
    /// At the bar's left end over a capture, only while there is no strip.
    pub back: Option<Rect>,
}

/// Lays out the shell of a `w` by `h` window showing `view`.
pub(super) fn shell(w: f32, h: f32, view: View, words: Words) -> ShellRects {
    let cy = TITLE_H / 2.;
    let narrow = w < NARROW;
    let captions = [2, 1, 0].map(|n| chrome::win_button_rect(w, n));
    let gear = Rect::new(w - 3. * WIN_BTN_W - S1 - 32., cy - 16., 32., 32.);
    // Capture: the camera, the word and a chevron. The word goes first.
    let label = if narrow { 0. } else { words.capture + 6. };
    let capture_w = 10. + 16. + label + 6. + 12. + 8.;
    let capture = Rect::new(gear.x - S1 - capture_w, cy - 16., capture_w, 32.);
    let name = (!narrow).then(|| Rect::new(NAME_X, cy - 10., words.name, 20.));
    // The field is centred on the window where there is room between the name and Capture.
    let from = name.map_or(44., |name| (name.right() + S4).max(104.));
    let room = (capture.x - S3 - from).max(0.);
    let search_w = room.min(SEARCH_W);
    let x = ((w - search_w) / 2.)
        .round()
        .clamp(from, from + room - search_w);
    let search = Rect::new(x, cy - SEARCH_H / 2., search_w, SEARCH_H);

    let (from, left_w) = view.left();
    let left = (w >= from).then(|| Rect::new(0., TITLE_H, left_w, (h - TITLE_H).max(0.)));
    let card_x = left.map_or(0., |left| left.w);
    let card = Rect::new(card_x, TITLE_H, (w - card_x).max(0.), (h - TITLE_H).max(0.));
    let back = (view.of_capture() && left.is_none())
        .then(|| Rect::new(card.x + S2, card.y + BAR_H / 2. - 16., 32., 32.));
    ShellRects {
        mark: Rect::new(11., cy - 10., 20., 20.),
        name,
        search,
        capture,
        gear,
        captions,
        left,
        card,
        back,
    }
}

impl ShellRects {
    /// The shell's controls with their names for a screen reader, in tab order.
    pub fn controls(&self) -> Vec<(Part, Rect, &'static str)> {
        let [min, max, close] = self.captions;
        let mut all = vec![
            (Part::Search, self.search, SEARCH),
            (Part::Capture, self.capture, CAPTURE),
            (Part::Gear, self.gear, "Open settings"),
            (Part::Caption(WinButton::Min), min, "Minimize"),
            (Part::Caption(WinButton::Max), max, "Maximize"),
            (Part::Caption(WinButton::Close), close, "Close"),
        ];
        if let Some(back) = self.back {
            all.push((Part::Back, back, "Back to the library"));
        }
        all
    }

    /// The control at a point.
    pub fn hit(&self, x: f32, y: f32) -> Option<Part> {
        self.controls()
            .into_iter()
            .find(|(_, r, _)| r.contains(x, y))
            .map(|(part, ..)| part)
    }

    /// Where a bar's own content may start: 16 in, or after Back.
    pub fn bar_x(&self) -> f32 {
        self.back.map_or(self.card.x + S4, |back| back.right() + S2)
    }
}

/// The command bar of a card that shows a capture. A line of one pixel closes it off.
pub(super) fn bar(card: Rect) -> Rect {
    Rect::new(card.x, card.y, card.w, BAR_H.min(card.h))
}

/// The header of a card that shows the Library or a Settings page.
pub(super) fn head(card: Rect) -> Rect {
    Rect::new(card.x, card.y, card.w, HEAD_H.min(card.h))
}

/// What is under a card's bar or header `top`, inside the card's own edges.
pub(super) fn under(card: Rect, top: Rect) -> Rect {
    let y = top.bottom() + 1.;
    Rect::new(
        card.x + 1.,
        y,
        (card.w - 1.).max(0.),
        (card.bottom() - y).max(0.),
    )
}

/// The Library row at the strip's top: its centre is the command bar's.
pub(super) fn library_row(left: Rect) -> Rect {
    let cy = left.y + BAR_H / 2.;
    Rect::new(left.x + S2, cy - 16., left.w - 2. * S2 + S1, 32.)
}

/// Row `index` of a left list: kinds, programs or pages. Rows are 30 high on a 32 pitch.
pub(super) fn list_row(left: Rect, index: usize) -> Rect {
    let y = LIST_TOP + index as f32 * 32.;
    Rect::new(left.x + S2, y, left.w - 2. * S2, 30.)
}

/// How the pointer and the keyboard stand on the shell.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ShellState {
    pub maximized: bool,
    pub hover: Option<Part>,
    pub pressed: Option<Part>,
    /// The Capture menu is open.
    pub capture_open: bool,
    /// Settings is open.
    pub gear_on: bool,
}

/// Draws the title row's parts and Back; the search field is [`draw_search`]'s. The chrome and
/// the card are drawn before it.
pub(super) fn draw_controls(p: &mut Painter, look: &Look, s: &ShellRects, state: &ShellState) {
    let pal = &look.pal;
    logo(p, s.mark.cx(), s.mark.cy(), s.mark.w);
    if let Some(name) = s.name {
        p.text(
            Face::Semibold,
            T_BODY,
            name.x,
            name.cy(),
            NAME,
            pal.text,
            name.w + 2.,
        );
    }
    let kinds = [WinButton::Min, WinButton::Max, WinButton::Close];
    for (kind, r) in kinds.into_iter().zip(s.captions) {
        let part = Some(Part::Caption(kind));
        let (hover, pressed) = (state.hover == part, state.pressed == part);
        chrome::draw_win_button(p, pal, kind, r, state.maximized, hover, pressed);
    }
    let of = |part| button::Look {
        hovered: state.hover == Some(part),
        pressed: state.pressed == Some(part),
        high_contrast: look.high_contrast,
        ..Default::default()
    };
    if state.gear_on {
        parts::icon_on(p, look, s.gear, glyph::GEAR, look.chrome());
    } else {
        parts::icon_btn(p, look, s.gear, glyph::GEAR, of(Part::Gear));
    }
    let capture = s.capture;
    if state.capture_open {
        p.rbox(capture, R_CONTROL, pal.press);
    } else if state.hover == Some(Part::Capture) {
        p.rbox(capture, R_CONTROL, look.hover(look.chrome()));
    }
    let cy = capture.cy();
    p.icon(parts::icons::CAMERA, 16., capture.x + 18., cy, pal.text);
    if s.name.is_some() {
        let room = capture.w - 32. - 20.;
        p.text(
            Face::Ui,
            T_BODY,
            capture.x + 32.,
            cy,
            CAPTURE,
            pal.text,
            room,
        );
    }
    p.icon(glyph::DOWN, 12., capture.right() - 14., cy, pal.muted);
    if let Some(back) = s.back {
        parts::icon_btn(p, look, back, glyph::BACK, of(Part::Back));
    }
}

/// The search field's model as the title row draws it.
pub(super) fn search_field() -> FramedField {
    FramedField::new()
        .with_icon(glyph::SEARCH)
        .with_placeholder(SEARCH)
}

/// How the search field is drawn for the keyboard and the pointer now.
pub(super) fn search_look(look: &Look, search: &FramedField, focused: bool) -> field::Look {
    field::Look {
        focused,
        pressed_clear: search.clear_held(),
        high_contrast: look.high_contrast,
        ..Default::default()
    }
}

/// Draws the search field's key over the field while it is empty and has the room.
pub(super) fn draw_search_key(p: &mut Painter, look: &Look, r: Rect, search: &FramedField) {
    if !search.is_empty() || r.w <= 220. {
        return;
    }
    let pal = &look.pal;
    let w = p.measure(Face::Ui, T_MICRO, SEARCH_KEY) + 10.;
    let key = Rect::new(r.right() - w - 5., r.cy() - 9., w, 18.);
    let (fill, line) = if look.high_contrast {
        (pal.field, pal.line)
    } else {
        (
            mix(pal.field, pal.text, 0.05),
            mix(pal.field, pal.text, 0.18),
        )
    };
    p.frame(key, R_SMALL, fill, line);
    p.text_center(Face::Ui, T_MICRO, key, SEARCH_KEY, pal.muted);
}

/// Draws the card: its top left corner is rounded where it meets a left column.
pub(super) fn draw_card(p: &mut Painter, look: &Look, s: &ShellRects) {
    let r = s.card;
    let radius = if s.left.is_some() { R_CARD } else { 0. };
    let clip = p.clip(r);
    let past = Rect::new(r.x, r.y, r.w + 16., r.h + 16.);
    p.frame(past, radius, look.card(), look.pal.line);
    p.restore(clip);
}

/// What leads a row of the left list.
pub(super) enum Lead<'a> {
    Icon(&'a str),
    /// A program's mark: a small rounded square in a colour of its own.
    Dot(Rgb),
}

/// A row of the left list as it is drawn.
pub(super) struct ListRow<'a> {
    pub lead: Lead<'a>,
    pub label: &'a str,
    /// At the right end; empty when it has none.
    pub count: &'a str,
    pub chosen: bool,
    pub hovered: bool,
    /// The keyboard is visibly on it.
    pub focused: bool,
}

/// Draws a row of the left list at `r` ([`list_row`]).
pub(super) fn draw_list_row(p: &mut Painter, look: &Look, r: Rect, row: &ListRow<'_>) {
    let pal = &look.pal;
    if row.chosen {
        p.rbox(r, R_CONTROL, look.chosen());
        p.rbox(Rect::new(r.x, r.y + 7., 3., r.h - 14.), 1.5, pal.accent);
    } else if row.hovered {
        p.rbox(r, R_CONTROL, look.hover(look.chrome()));
    }
    match row.lead {
        Lead::Icon(icon) => {
            let ink = if row.chosen { pal.text } else { pal.muted };
            p.icon(icon, 16., r.x + 20., r.cy(), ink);
        }
        Lead::Dot(c) => p.rbox(Rect::new(r.x + 14., r.cy() - 6., 12., 12.), 3.5, c),
    }
    let face = if row.chosen { Face::Semibold } else { Face::Ui };
    let count_w = p.measure(Face::Ui, T_META, row.count);
    let room = (r.w - 38. - count_w - 10. - S2).max(0.);
    p.text(face, T_BODY, r.x + 38., r.cy(), row.label, pal.text, room);
    p.text_right(
        Face::Ui,
        T_META,
        r.right() - 10.,
        r.cy(),
        row.count,
        pal.muted,
    );
    if row.focused {
        focus::draw_ring(p, pal, r.inset(3.), R_CONTROL - 1.);
    }
}

/// Draws the Library row at the strip's top: the way to the grid, and how many captures it has.
pub(super) fn draw_library_row(
    p: &mut Painter,
    look: &Look,
    left: Rect,
    count: usize,
    hovered: bool,
) {
    let pal = &look.pal;
    let r = library_row(left);
    if hovered {
        p.rbox(r, R_CONTROL, look.hover(look.chrome()));
    }
    // The icon's left edge is the thumbnails', the count's right edge too.
    let (x, end) = (left.x + S3, left.right() - S3);
    p.icon(parts::icons::APPS, 16., x + 8., r.cy(), pal.muted);
    p.text(Face::Ui, T_BODY, x + 24., r.cy(), "Library", pal.text, 70.);
    let count = count.to_string();
    p.text_right(Face::Ui, T_META, end, r.cy(), &count, pal.muted);
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEWS: [View; 4] = [View::Editor, View::Recording, View::Library, View::Settings];
    const WIDTHS: [f32; 8] = [560., 640., 719., 720., 819., 820., 1120., 1720.];
    const HEIGHTS: [f32; 3] = [360., 740., 960.];

    fn at(w: f32, view: View) -> ShellRects {
        shell(w, 740., view, Words::default())
    }

    fn apart(a: Rect, b: Rect) -> bool {
        a.right() <= b.x || b.right() <= a.x || a.bottom() <= b.y || b.bottom() <= a.y
    }

    #[test]
    fn nothing_overlaps_and_nothing_leaves_the_window_at_any_width() {
        // Words half as wide again stand for a larger text size.
        let large = Words {
            name: 65.,
            capture: 72.,
        };
        for words in [Words::default(), large] {
            for w in WIDTHS {
                for h in HEIGHTS {
                    for view in VIEWS {
                        let s = shell(w, h, view, words);
                        let mut all: Vec<Rect> = vec![s.mark, s.search, s.capture, s.gear];
                        all.extend(s.captions);
                        all.extend(s.name);
                        for (i, a) in all.iter().enumerate() {
                            assert!(a.x >= 0. && a.right() <= w && a.w > 0., "{view:?} {w}");
                            assert!(a.y >= 0. && a.bottom() <= TITLE_H);
                            for b in &all[i + 1..] {
                                assert!(apart(*a, *b), "{view:?} at {w}: {a:?} on {b:?}");
                            }
                        }
                        let left = s.left.map_or(0., |left| left.w);
                        assert_eq!((s.card.x, s.card.y), (left, TITLE_H));
                        assert_eq!((s.card.right(), s.card.bottom()), (w, h));
                    }
                }
            }
        }
    }

    #[test]
    fn the_search_field_is_centred_and_stays_between_its_clamps() {
        for w in WIDTHS {
            let s = at(w, View::Editor);
            let from = if w < NARROW { 44. } else { 104. };
            assert!(s.search.x >= from, "{w}");
            assert!(s.search.right() <= s.capture.x - S3 + 0.01, "{w}");
            assert!(s.search.w <= SEARCH_W && s.search.w > 150., "{w}");
            assert_eq!(s.search.cy(), TITLE_H / 2.);
        }
        for w in [1120., 1720.] {
            let s = at(w, View::Library);
            assert_eq!((s.search.cx(), s.search.w), (w / 2., SEARCH_W));
        }
    }

    #[test]
    fn columns_and_words_go_at_their_breakpoints() {
        for view in [View::Editor, View::Recording] {
            assert_eq!(at(719., view).left, None);
            assert_eq!(at(720., view).left.unwrap().w, STRIP_W);
            assert!(at(719., view).back.is_some());
            assert_eq!(at(720., view).back, None);
        }
        for view in [View::Library, View::Settings] {
            assert_eq!(at(819., view).left, None);
            assert_eq!(at(820., view).left.unwrap().w, LIST_W);
            assert_eq!(at(560., view).back, None);
        }
        assert_eq!(at(719., View::Library).name, None);
        assert!(at(720., View::Library).name.is_some());
        let word = at(720., View::Editor).capture.w - at(719., View::Editor).capture.w;
        assert_eq!(word, Words::default().capture + 6.);
        // The least window still has room for a capture beside nothing and under one bar.
        let least = shell(560., 360., View::Editor, Words::default());
        assert_eq!(least.card, Rect::new(0., TITLE_H, 560., 320.));
    }

    #[test]
    fn every_control_that_is_drawn_is_hit_where_it_is_drawn_and_has_a_name() {
        for w in WIDTHS {
            for view in VIEWS {
                let s = at(w, view);
                for (part, r, name) in s.controls() {
                    assert_eq!(s.hit(r.cx(), r.cy()), Some(part), "{view:?} {w}");
                    assert!(!name.is_empty());
                }
                assert_eq!(s.hit(s.mark.cx(), s.mark.cy()), None);
                assert_eq!(s.controls().len(), 6 + usize::from(s.back.is_some()));
            }
        }
    }

    #[test]
    fn the_columns_first_rows_stand_on_the_bars_centre_lines() {
        let s = at(1120., View::Editor);
        let row = library_row(s.left.unwrap());
        assert_eq!(row.cy(), bar(s.card).cy());
        assert_eq!(row.cy(), 64.);
        let s = at(1120., View::Library);
        let left = s.left.unwrap();
        assert_eq!(list_row(left, 0).cy(), head(s.card).y + HEAD_CY);
        assert_eq!(list_row(left, 0).cy(), 72.);
        assert_eq!(list_row(left, 3).y - list_row(left, 2).y, 32.);
        assert!(list_row(left, 0).right() < s.card.x);
        // Back stands on the bar's centre line, before the bar's own content.
        let s = at(640., View::Recording);
        let back = s.back.unwrap();
        assert_eq!(back.cy(), bar(s.card).cy());
        assert!(s.bar_x() >= back.right());
        assert_eq!(at(1120., View::Editor).bar_x(), STRIP_W + S4);
    }

    #[test]
    fn a_card_too_low_for_its_bar_gives_no_negative_room() {
        for h in [0., 41., 90.] {
            let s = shell(560., h, View::Editor, Words::default());
            let stage = under(s.card, bar(s.card));
            assert!(stage.w >= 0. && stage.h >= 0.);
        }
    }
}
