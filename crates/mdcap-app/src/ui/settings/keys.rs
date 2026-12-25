//! The key table of Settings › Keys: a card with a row a key, what the key captures and what
//! happens then. The toolkit's form has no row like it, so it is laid out ([`layout`]), drawn
//! and answered here; the page keeps it above its form.
//!
//! [`layout`] has no painter: drawing, hit tests and the accessibility tree read the rectangles
//! it returns.

use super::super::{look::*, parts};
use mdcap_model::{
    keytable::{After, Mode, Row},
    settings::{Preset, ScreenshotAfter, Settings},
};
use mdshared_ui::{
    controls::{
        button::{self, Kind},
        field::{self, FramedField},
    },
    dropdown::{self, DROPDOWN_H, Dropdown},
    gfx::{Face, Painter, Rect},
    glyph,
    infobar::{Severity, severity_colors_in},
    keys::{KeyName, Mods},
    menu::{Item, Menu},
};

pub(super) const HEAD: f32 = 34.;
pub(super) const ROW: f32 = 44.;
/// What a line under a row (a key that does not work, an edit that was refused) adds to it.
pub(super) const NOTE: f32 = 20.;
/// Under this width the Then column goes and its choice moves into the row's menu.
pub(super) const WIDE: f32 = 640.;
const PAD: f32 = 14.;
const MORE_W: f32 = 28.;
const THEN_W: f32 = 204.;
const KIND_W: f32 = 196.;

/// A control of the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Part {
    Kind(usize),
    Then(usize),
    More(usize),
    Add,
    /// The buttons and the field of the row a key is being set on.
    TypeIt,
    Field,
    Save,
    Cancel,
}

/// Where a row's parts are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct KeyRow {
    pub row: Rect,
    /// The key caps, or "Press the new key" and its field while the key is being set.
    pub caps: Rect,
    pub kind: Rect,
    /// `None` in a narrow table.
    pub then: Option<Rect>,
    pub more: Rect,
    pub note: Option<Rect>,
}

/// Where the row a key is being set on has its parts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SetRow {
    pub row: Rect,
    pub words: Rect,
    /// "Type it" while a key is waited for, "Save" while it is typed.
    pub second: Rect,
    pub cancel: Rect,
    pub note: Rect,
}

/// The table laid out.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct TableRects {
    pub card: Rect,
    pub kind_x: f32,
    pub then_x: Option<f32>,
    pub rows: Vec<KeyRow>,
    /// The row a key is being set on: the row in this place, or a new one under the last.
    pub set: Option<(usize, SetRow)>,
    /// "Add a key" and the row it stands in, while no new key is being set.
    pub add: Option<(Rect, Rect)>,
}

/// The widths of the table's own words, measured once by the caller.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Words {
    pub add: f32,
    pub type_it: f32,
    pub save: f32,
    pub cancel: f32,
}

impl Words {
    pub fn measure(p: &mut Painter) -> Self {
        Self {
            add: button::width_with_icon(p, ADD, Kind::Subtle),
            type_it: button::width(p, TYPE_IT, Kind::Secondary),
            save: button::width(p, SAVE, Kind::Secondary),
            cancel: button::width(p, CANCEL, Kind::Subtle),
        }
    }
}

pub(super) const ADD: &str = "Add a key";
pub(super) const TYPE_IT: &str = "Type it";
pub(super) const SAVE: &str = "Save";
pub(super) const CANCEL: &str = "Cancel";

/// Lays the table out from `(x, y)`, `w` wide. `noted` says of each key whether it has a line
/// under it; `setting` is the row a key is being set on, `noted.len()` for a new one.
pub(super) fn layout(
    x: f32,
    y: f32,
    w: f32,
    noted: &[bool],
    setting: Option<(usize, bool)>,
    words: Words,
) -> TableRects {
    let wide = w >= WIDE;
    let more_x = x + w - PAD - MORE_W;
    let then_x = wide.then_some(more_x - S2 - THEN_W);
    let kind_w = if wide {
        KIND_W
    } else {
        (w - PAD - 150. - 60.).clamp(120., 220.)
    };
    let kind_x = then_x.unwrap_or(more_x) - S2 - kind_w;
    let mut top = y + HEAD;
    let mut rows = Vec::with_capacity(noted.len());
    let mut set = None;
    let mut set_row = |place: usize, typing: bool, top: f32| {
        let row = Rect::new(x, top, w, ROW + NOTE);
        let cy = top + ROW / 2.;
        let cancel = Rect::new(
            x + w - PAD - words.cancel,
            cy - button::HEIGHT / 2.,
            words.cancel,
            button::HEIGHT,
        );
        let second_w = if typing { words.save } else { words.type_it };
        let second = Rect::new(cancel.x - S2 - second_w, cancel.y, second_w, cancel.h);
        let from = x + PAD;
        let words = Rect::new(from, cy - 14., (second.x - S3 - from).max(0.), 28.);
        let note = Rect::new(from, top + ROW - 5., (w - 2. * PAD).max(0.), 18.);
        set = Some((
            place,
            SetRow {
                row,
                words,
                second,
                cancel,
                note,
            },
        ));
        row
    };
    for (i, &note) in noted.iter().enumerate() {
        let here = setting.filter(|(place, _)| *place == i);
        let row = match here {
            Some((_, typing)) => set_row(i, typing, top),
            None => Rect::new(x, top, w, ROW + if note { NOTE } else { 0. }),
        };
        let cy = top + ROW / 2.;
        let field = |x: f32, w: f32| Rect::new(x, cy - DROPDOWN_H / 2., w, DROPDOWN_H);
        rows.push(KeyRow {
            row,
            caps: Rect::new(x + PAD, cy - 11., (kind_x - S2 - x - PAD).max(0.), 22.),
            kind: field(kind_x, kind_w),
            then: then_x.map(|x| field(x, THEN_W)),
            more: Rect::new(more_x, cy - 14., MORE_W, 28.),
            note: (note && here.is_none())
                .then(|| Rect::new(x + PAD, top + ROW - 5., (w - 2. * PAD).max(0.), 18.)),
        });
        top = row.bottom();
    }
    let add = match setting.filter(|(place, _)| *place >= noted.len()) {
        Some((_, typing)) => {
            top = set_row(noted.len(), typing, top).bottom();
            None
        }
        None => {
            let row = Rect::new(x, top, w, ROW);
            top = row.bottom();
            let cy = row.cy();
            Some((
                row,
                Rect::new(x + S2, cy - 16., words.add.min(w - 2. * S2), button::HEIGHT),
            ))
        }
    };
    TableRects {
        card: Rect::new(x, y, w, top - y),
        kind_x,
        then_x,
        rows,
        set,
        add,
    }
}

impl TableRects {
    /// The controls in tab order with where they are. A recording's Then is no control: its row
    /// says so with `thens`.
    pub fn controls(&self, thens: &[bool], typing: bool) -> Vec<(Part, Rect)> {
        let mut all = Vec::new();
        let set_parts = |all: &mut Vec<(Part, Rect)>, set: &SetRow| {
            if typing {
                all.push((Part::Field, field_rect(set)));
                all.push((Part::Save, set.second));
            } else {
                all.push((Part::TypeIt, set.second));
            }
            all.push((Part::Cancel, set.cancel));
        };
        for (i, row) in self.rows.iter().enumerate() {
            if let Some((place, set)) = &self.set
                && *place == i
            {
                set_parts(&mut all, set);
                continue;
            }
            all.push((Part::Kind(i), row.kind));
            if let Some(then) = row.then.filter(|_| thens.get(i) == Some(&true)) {
                all.push((Part::Then(i), then));
            }
            all.push((Part::More(i), row.more));
        }
        if let Some((_, set)) = self.set.as_ref().filter(|(i, _)| *i >= self.rows.len()) {
            set_parts(&mut all, set);
        }
        if let Some((_, add)) = self.add {
            all.push((Part::Add, add));
        }
        all
    }
}

/// The field a key is typed in.
pub(super) fn field_rect(set: &SetRow) -> Rect {
    Rect::new(set.words.x, set.words.y, set.words.w.min(260.), set.words.h)
}

/// What a key captures, in the words of the Capture menu.
pub(super) fn mode_label(mode: &Mode) -> String {
    match mode {
        Mode::Select => "Region or window".into(),
        Mode::Window => "Window under the pointer".into(),
        Mode::Display => "Whole screen".into(),
        Mode::AllDisplays => "All screens".into(),
        Mode::LastRegion => "Last region again".into(),
        Mode::Preset(name) => format!("Preset: {name}"),
        Mode::SelectAfterDelay(seconds) => format!("Region after {seconds} s"),
        Mode::Scroll => "Scrolling capture".into(),
        Mode::Record => "Record a region".into(),
        Mode::RecordLastRegion => "Record the last region".into(),
    }
}

pub(super) fn records(mode: &Mode) -> bool {
    matches!(mode, Mode::Record | Mode::RecordLastRegion)
}

pub(super) const ANNOTATE: &str = "Annotate in place";
pub(super) const AUTO_COPY: &str = "Automatically copy screenshots";
pub(super) const QUIET: &str = "Copy and save, no toolbar";
pub(super) const OPEN: &str = "Open in mdcap";

/// What happens after a capture. `usual` is the choice of the Screenshots page, which a key
/// without one of its own follows.
pub(super) fn after_label(after: After, usual: ScreenshotAfter) -> &'static str {
    match (after, usual) {
        (After::Annotate, _) => ANNOTATE,
        (After::Quiet, _) => QUIET,
        (After::AutoCopy, _) => AUTO_COPY,
        (After::AsSetting, ScreenshotAfter::AutoCopy) => "Default: automatically copy",
        (After::OpenEditor, _) => OPEN,
        (After::AsSetting, ScreenshotAfter::Annotate) => "Default: annotate in place",
        (After::AsSetting, ScreenshotAfter::Quiet) => "Default: copy and save",
        (After::AsSetting, ScreenshotAfter::Editor) => "Default: open in mdcap",
    }
}

/// The captures a key can be given: those this version can take, and the row's own.
fn modes(presets: &[Preset], own: &Mode) -> Vec<Mode> {
    let mut all = vec![
        Mode::Select,
        Mode::Window,
        Mode::Display,
        Mode::AllDisplays,
        Mode::LastRegion,
        Mode::SelectAfterDelay(3),
        Mode::SelectAfterDelay(5),
        Mode::SelectAfterDelay(10),
        Mode::Scroll,
    ];
    all.extend(presets.iter().map(|p| Mode::Preset(p.name.clone())));
    all.extend([Mode::Record, Mode::RecordLastRegion]);
    all.retain(|mode| mode.available() || mode == own);
    if !all.contains(own) {
        all.push(own.clone());
    }
    all
}

const AFTERS: [After; 5] = [
    After::AsSetting,
    After::Annotate,
    After::Quiet,
    After::OpenEditor,
    After::AutoCopy,
];

/// One key as the table shows it.
pub(super) struct Shown {
    pub row: Row,
    pub kind: Dropdown<Mode>,
    /// `None` for a recording, whose end is set for all of them on the Recording page.
    pub then: Option<Dropdown<After>>,
    /// What the Then column says, chosen here or not.
    pub then_text: &'static str,
    /// What is wrong with the key, and whether it is an error or plain information.
    pub note: Option<(String, bool)>,
}

/// The table's rows for `settings`; `note` says what is wrong with the key in a place.
pub(super) fn shown(
    settings: &Settings,
    note: impl Fn(usize, &Row) -> Option<(String, bool)>,
) -> Vec<Shown> {
    let rows = settings.keys.rows().iter().enumerate();
    rows.map(|(i, row)| {
        let modes = modes(&settings.presets, &row.mode);
        let at = modes.iter().position(|mode| *mode == row.mode).unwrap_or(0);
        let options = modes.into_iter().map(|mode| {
            let label = mode_label(&mode);
            (mode, label)
        });
        let usual = settings.screenshot_after;
        let then = (!records(&row.mode)).then(|| {
            let at = AFTERS.iter().position(|after| *after == row.after);
            let options = AFTERS.map(|after| (after, after_label(after, usual)));
            Dropdown::new(options, at.unwrap_or(0))
        });
        let then_text = match (&then, settings.silent_recording_stop) {
            (Some(_), _) => after_label(row.after, usual),
            (None, true) => "Save quietly",
            (None, false) => OPEN,
        };
        Shown {
            row: row.clone(),
            kind: Dropdown::new(options, at),
            then,
            then_text,
            note: note(i, row),
        }
    })
    .collect()
}

/// The row with another capture. A recording has no choice of its own afterwards.
pub(super) fn with_mode(row: &Row, mode: Mode) -> Row {
    let after = if records(&mode) {
        After::AsSetting
    } else {
        row.after
    };
    Row::new(row.key, mode, after)
}

/// What a row's menu does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RowAct {
    Change,
    Then(After),
    Remove,
}

/// A row's menu under its button. In a narrow table it also holds the Then choices.
pub(super) fn row_menu(
    button: Rect,
    shown: &Shown,
    usual: ScreenshotAfter,
    narrow: bool,
) -> Menu<RowAct> {
    let mut items = vec![Item::new(RowAct::Change, "Change the key").icon(glyph::KEYBOARD)];
    if narrow && shown.then.is_some() {
        for (i, after) in AFTERS.into_iter().enumerate() {
            let item = Item::new(RowAct::Then(after), after_label(after, usual))
                .checked(after == shown.row.after);
            items.push(if i == 0 { item.sep() } else { item });
        }
    }
    items.push(
        Item::new(RowAct::Remove, "Remove")
            .icon(glyph::DELETE)
            .sep(),
    );
    // Its right edge is the button's, as a row's lists stand under their fields.
    Menu::new(items, button.right(), button.bottom() + S1, true)
}

/// The table as it stands, with its lists' own state.
#[derive(Default)]
pub(super) struct Table {
    pub shown: Vec<Shown>,
}

impl Table {
    /// Shows `new`. A table that says the same stays as it is, so an open list and a press in
    /// hand outlive a refresh.
    pub fn set(&mut self, new: Vec<Shown>) {
        let same = |a: &Shown, b: &Shown| {
            a.row == b.row
                && a.note == b.note
                && a.then_text == b.then_text
                && a.kind.options() == b.kind.options()
                && a.kind.selected() == b.kind.selected()
                && a.then
                    .as_ref()
                    .map(|then| (then.options(), then.selected()))
                    == b.then
                        .as_ref()
                        .map(|then| (then.options(), then.selected()))
        };
        let kept = self.shown.len() == new.len();
        if !kept || !self.shown.iter().zip(&new).all(|(a, b)| same(a, b)) {
            self.shown = new;
        }
    }

    /// Which rows have a line under them, for [`layout`].
    pub fn noted(&self) -> Vec<bool> {
        self.shown.iter().map(|key| key.note.is_some()).collect()
    }

    /// Which rows have a list in the Then column.
    pub fn thens(&self) -> Vec<bool> {
        self.shown.iter().map(|key| key.then.is_some()).collect()
    }

    /// The control whose list is open.
    pub fn open(&self) -> Option<Part> {
        self.shown.iter().enumerate().find_map(|(i, key)| {
            if key.kind.is_open() {
                return Some(Part::Kind(i));
            }
            let then = key.then.as_ref()?;
            then.is_open().then_some(Part::Then(i))
        })
    }

    pub fn close(&mut self) -> bool {
        let mut closed = false;
        for key in &mut self.shown {
            key.kind.cancel();
            closed |= key.kind.close();
            if let Some(then) = &mut key.then {
                then.cancel();
                closed |= then.close();
            }
        }
        closed
    }

    /// Gives a list what `with` does to it, and says the row it asks for.
    pub fn list(
        &mut self,
        part: Part,
        with: impl FnOnce(&mut dyn List) -> dropdown::Outcome,
    ) -> (dropdown::Outcome, Option<(usize, Row)>) {
        let (Part::Kind(i) | Part::Then(i)) = part else {
            return (dropdown::Outcome::Unused, None);
        };
        let Some(key) = self.shown.get_mut(i) else {
            return (dropdown::Outcome::Unused, None);
        };
        let outcome = match (part, &mut key.then) {
            (Part::Kind(_), _) => with(&mut key.kind),
            (_, Some(then)) => with(then),
            _ => dropdown::Outcome::Unused,
        };
        let row = matches!(outcome, dropdown::Outcome::Changed(_)).then(|| {
            let row = match (part, &key.then) {
                (Part::Kind(_), _) => {
                    let mode = key.kind.selected_value().cloned();
                    with_mode(&key.row, mode.unwrap_or(Mode::Select))
                }
                (_, then) => {
                    let after = then.as_ref().and_then(|then| then.selected_value());
                    let after = after.copied().unwrap_or(After::AsSetting);
                    Row::new(key.row.key, key.row.mode.clone(), after)
                }
            };
            (i, row)
        });
        (outcome, row)
    }
}

/// What the page does with either of a row's lists.
pub(super) trait List {
    fn key(&mut self, field: Rect, key: &KeyName, mods: Mods) -> dropdown::Outcome;
    fn press(&mut self, field: Rect, x: f32, y: f32) -> dropdown::Outcome;
    fn release(&mut self, field: Rect, x: f32, y: f32) -> dropdown::Outcome;
    fn pointer(&mut self, x: f32, y: f32) -> bool;
    fn wheel(&mut self, x: f32, y: f32, dy: f32) -> bool;
    /// Chooses an option as a screen reader asks for it.
    fn choose(&mut self, at: usize) -> dropdown::Outcome;
    fn chosen(&self) -> usize;
    fn labels(&self) -> Vec<String>;
    fn draw_menu(&mut self, p: &mut Painter, look: &Look, area: Rect);
}

impl<T> List for Dropdown<T> {
    fn key(&mut self, field: Rect, key: &KeyName, mods: Mods) -> dropdown::Outcome {
        Dropdown::key(self, field, key, mods)
    }
    fn press(&mut self, field: Rect, x: f32, y: f32) -> dropdown::Outcome {
        Dropdown::press(self, field, x, y)
    }
    fn release(&mut self, field: Rect, x: f32, y: f32) -> dropdown::Outcome {
        Dropdown::release(self, field, x, y)
    }
    fn pointer(&mut self, x: f32, y: f32) -> bool {
        Dropdown::pointer(self, x, y)
    }
    fn wheel(&mut self, x: f32, y: f32, dy: f32) -> bool {
        Dropdown::wheel(self, x, y, dy)
    }
    fn choose(&mut self, at: usize) -> dropdown::Outcome {
        if self.select(at) {
            dropdown::Outcome::Changed(at)
        } else {
            dropdown::Outcome::None
        }
    }
    fn chosen(&self) -> usize {
        self.selected().unwrap_or(0)
    }
    fn labels(&self) -> Vec<String> {
        let options = self.options().iter();
        options.map(|(_, label)| label.clone()).collect()
    }
    fn draw_menu(&mut self, p: &mut Painter, look: &Look, area: Rect) {
        if let Some(menu) = self.menu_mut() {
            menu.set_high_contrast(look.high_contrast);
        }
        dropdown::draw_dropdown_menu(p, &look.pal, self, area);
    }
}

/// A key being set: pressed, or typed for the keys Windows keeps to itself.
pub(super) struct Setting {
    /// The row whose key is changed, as it was when that began; `None` for a new key.
    pub of: Option<(usize, Row)>,
    /// `Some` while the key is typed.
    pub typed: Option<FramedField>,
    pub error: String,
}

impl Setting {
    pub fn new(of: Option<(usize, Row)>) -> Self {
        Self {
            of,
            typed: None,
            error: String::new(),
        }
    }

    /// The row it stands in, in a table of `len` keys, and whether the key is typed.
    pub fn at(&self, len: usize) -> (usize, bool) {
        let place = self.of.as_ref().map_or(len, |(place, _)| *place);
        (place, self.typing())
    }

    /// Whether its row is still the one it began with.
    pub fn stands(&self, shown: &[Shown]) -> bool {
        self.of
            .as_ref()
            .is_none_or(|(place, row)| shown.get(*place).is_some_and(|key| key.row == *row))
    }

    pub fn typing(&self) -> bool {
        self.typed.is_some()
    }

    /// Goes from pressing the key to typing it, starting with the key there is.
    pub fn type_it(&mut self) {
        let mut field = FramedField::new().with_placeholder("Win+Shift+S");
        if let Some((_, row)) = &self.of {
            field.field_mut().set_text(&row.key.to_text());
            field.field_mut().select_all();
        }
        self.typed = Some(field);
        self.error.clear();
    }

    /// The line under the row: what was wrong with the last try, or what to do.
    pub fn hint(&self) -> (&str, bool) {
        if !self.error.is_empty() {
            return (&self.error, true);
        }
        if self.typing() {
            (
                "Win, Ctrl, Alt and Shift, then the key. Enter saves, Esc cancels.",
                false,
            )
        } else {
            (
                "Esc cancels. Enter lets you type it, for PrtSc and keys Windows takes itself.",
                false,
            )
        }
    }
}

/// How the pointer and the keyboard stand on the table.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct State {
    pub hover: Option<Part>,
    pub pressed: Option<Part>,
    pub focus: Option<Part>,
    /// The row whose menu is open.
    pub menu: Option<usize>,
}

pub(super) fn draw(
    p: &mut Painter,
    look: &Look,
    at: &TableRects,
    shown: &[Shown],
    setting: Option<&mut Setting>,
    state: State,
) {
    let pal = &look.pal;
    let error_ink = severity_colors_in(Severity::Error, pal, look.high_contrast).ink;
    let fill = if pal.dark { pal.bar } else { pal.field };
    let r = at.card;
    p.frame(r, R_CARD, fill, pal.line);
    let hy = r.y + HEAD / 2. + 1.;
    let mut head = |x: f32, text: &str| {
        p.text(Face::Ui, T_META, x, hy, text, pal.muted, 160.);
    };
    head(r.x + PAD, "Key");
    head(at.kind_x + 2., "Captures");
    if let Some(x) = at.then_x {
        head(x + 2., "Then");
    }
    let button_look = |part: Part| button::Look {
        hovered: state.hover == Some(part),
        pressed: state.pressed == Some(part),
        focused: state.focus == Some(part),
        open: matches!(part, Part::More(i) if state.menu == Some(i)),
        high_contrast: look.high_contrast,
        ..Default::default()
    };
    let field_look = |part: Part| dropdown::Look {
        hovered: state.hover == Some(part),
        focused: state.focus == Some(part),
        disabled: false,
    };
    let lined = |p: &mut Painter, row: Rect| parts::hline(p, pal.line, r.x + 1., row.y, r.w - 2.);
    for (i, (row, key)) in at.rows.iter().zip(shown).enumerate() {
        lined(p, row.row);
        if at.set.as_ref().is_some_and(|(place, _)| *place == i) {
            continue;
        }
        let clip = p.clip(row.caps.inset(-2.));
        let caps = key.row.key.display();
        parts::keycaps(p, look, row.caps.x, row.caps.cy(), &caps, fill);
        p.restore(clip);
        dropdown::draw_dropdown(p, pal, row.kind, &key.kind, field_look(Part::Kind(i)));
        if let Some(r) = row.then {
            match &key.then {
                Some(then) => {
                    dropdown::draw_dropdown(p, pal, r, then, field_look(Part::Then(i)));
                }
                None => {
                    let (x, room) = (r.x + 11., r.w - 22.);
                    p.text(Face::Ui, T_BODY, x, r.cy(), key.then_text, pal.muted, room);
                }
            }
        }
        parts::icon_btn(p, look, row.more, glyph::MORE, button_look(Part::More(i)));
        if let (Some(r), Some((text, error))) = (row.note, &key.note) {
            let ink = if *error { error_ink } else { pal.muted };
            p.text(Face::Ui, T_META, r.x, r.cy(), text, ink, r.w);
        }
    }
    if let (Some((place, set)), Some(setting)) = (&at.set, setting) {
        if *place >= at.rows.len() {
            lined(p, set.row);
        }
        let (hint, error) = setting.hint();
        let ink = if error { error_ink } else { pal.muted };
        let note = set.note;
        p.text(Face::Ui, T_META, note.x, note.cy(), hint, ink, note.w);
        let second = if let Some(field) = &mut setting.typed {
            let focused = matches!(state.focus, None | Some(Part::Field));
            let look = field::Look {
                focused,
                high_contrast: look.high_contrast,
                ..Default::default()
            };
            field::draw(p, pal, field_rect(set), field, look, focused);
            (SAVE, Part::Save)
        } else {
            let r = set.words;
            parts::dot(p, r.x + 5., r.cy(), 4., pal.accent);
            let words = "Press the new key\u{2026}";
            p.text(
                Face::Ui,
                T_BODY,
                r.x + 18.,
                r.cy(),
                words,
                pal.text,
                r.w - 18.,
            );
            (TYPE_IT, Part::TypeIt)
        };
        let kind = Kind::Secondary;
        button::draw(p, pal, set.second, second.0, kind, button_look(second.1));
        let cancel = button_look(Part::Cancel);
        button::draw(p, pal, set.cancel, CANCEL, Kind::Subtle, cancel);
    }
    if let Some((row, add)) = at.add {
        lined(p, row);
        let state = button_look(Part::Add);
        button::draw_with_icon(p, pal, add, Some(glyph::PLUS), ADD, Kind::Subtle, state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_model::keytable::KeyTable;

    const WORDS: Words = Words {
        add: 100.,
        type_it: 66.,
        save: 56.,
        cancel: 66.,
    };

    fn apart(a: Rect, b: Rect) -> bool {
        a.right() <= b.x || b.right() <= a.x || a.bottom() <= b.y || b.bottom() <= a.y
    }

    #[test]
    fn controls_stay_in_the_card_apart_and_the_key_caps_keep_their_room() {
        let noted = [false, true, false, false];
        for w in [300., 512., 592., 639., 640., 680.] {
            for setting in [None, Some((1, false)), Some((1, true)), Some((4, false))] {
                let at = layout(24., 100., w, &noted, setting, WORDS);
                let all = at.controls(&[true; 4], setting.is_some_and(|(_, typing)| typing));
                for (i, (part, r)) in all.iter().enumerate() {
                    assert!(r.w > 0. && r.x >= at.card.x, "{w} {part:?} {r:?}");
                    assert!(r.right() <= at.card.right() && r.bottom() <= at.card.bottom());
                    for (other, b) in &all[i + 1..] {
                        assert!(apart(*r, *b), "{w}: {part:?} on {other:?}");
                    }
                }
                for row in &at.rows {
                    assert!(row.caps.right() <= row.kind.x);
                    assert!(row.caps.w >= if w < 512. { 60. } else { 160. }, "{w}");
                }
                // Rows follow each other without a gap down to the card's end.
                let mut y = 100. + HEAD;
                for row in &at.rows {
                    assert_eq!(row.row.y, y);
                    y = row.row.bottom();
                }
                assert!(at.card.bottom() >= y + ROW);
            }
        }
    }

    #[test]
    fn a_narrow_table_has_no_then_column_and_its_choice_is_in_the_rows_menu() {
        let settings = Settings::default();
        let rows = shown(&settings, |_, _| None);
        let wide = layout(0., 0., 640., &[false; 4], None, WORDS);
        let narrow = layout(0., 0., 639., &[false; 4], None, WORDS);
        assert!(wide.then_x.is_some() && wide.rows.iter().all(|row| row.then.is_some()));
        assert!(narrow.then_x.is_none() && narrow.rows.iter().all(|row| row.then.is_none()));
        let acts = |row: &Shown, narrow| -> Vec<RowAct> {
            let button = Rect::new(0., 0., 28., 28.);
            let menu = row_menu(button, row, settings.screenshot_after, narrow);
            menu.items.iter().map(|item| item.id).collect()
        };
        assert_eq!(acts(&rows[0], false), [RowAct::Change, RowAct::Remove]);
        assert!(acts(&rows[0], true).contains(&RowAct::Then(After::Quiet)));
        // A recording ends as the Recording page says, in either width.
        assert_eq!(rows[2].row.mode, Mode::Record);
        assert!(rows[2].then.is_none());
        assert_eq!(acts(&rows[2], true), [RowAct::Change, RowAct::Remove]);
    }

    #[test]
    fn the_lists_offer_what_this_version_takes_and_keep_a_rows_own_choice() {
        let mut settings = Settings::default();
        let table = KeyTable::parse("F8 = window, quiet\nF9 = record\n").table;
        settings.keys = table;
        let rows = shown(&settings, |_, _| None);
        assert_eq!(rows[0].kind.selected_label(), "Window under the pointer");
        assert_eq!(rows[0].then.as_ref().unwrap().selected_label(), QUIET);
        for (mode, label) in rows[0].kind.options() {
            assert!(mode.available(), "{label}");
        }
        assert_eq!(rows[1].then_text, OPEN);
        // A mode this version can't take stays shown on the row that has it.
        let own = Mode::Preset("Banner".into());
        assert!(modes(&[], &own).contains(&own));
        // Turning a screenshot's key into a recording's drops the choice a recording has not.
        let row = with_mode(&settings.keys.rows()[0], Mode::Record);
        assert_eq!(row.after, After::AsSetting);
        assert_eq!(with_mode(&row, Mode::Display).to_text(), "F8 = display");
    }

    #[test]
    fn a_key_without_its_own_choice_says_the_one_it_follows() {
        let mut settings = Settings {
            screenshot_after: ScreenshotAfter::Editor,
            ..Default::default()
        };
        let rows = shown(&settings, |_, _| None);
        assert_eq!(rows[0].then_text, "Default: open in mdcap");
        settings.silent_recording_stop = true;
        assert_eq!(shown(&settings, |_, _| None)[2].then_text, "Save quietly");
    }
}
