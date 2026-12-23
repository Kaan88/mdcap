//! The Settings view: the list of pages at the left, the open page's title, and the page: the
//! key table or mdcap's own card where it has one, then the toolkit's inline form.
//!
//! The parts scroll as one page. The form is given a rectangle that begins where its place on
//! the page is, above the visible part or not, and ends at the window's bottom, so it never
//! scrolls by itself; when the keyboard makes it, its offset is moved into the page's.
//!
//! [`layout`] has no painter. What is drawn, hit and named to a screen reader comes from the
//! rectangles of the last draw ([`Placed`]).

use super::super::{
    look::*,
    parts,
    shell::{self, Lead, ListRow, ShellRects},
};
use super::{
    keys::{Part, RowAct, Setting, Table, TableRects},
    *,
};
use mdshared_ui::{
    a11y::{
        self,
        accesskit::{Action, ActionData, ActionRequest, Node, NodeId},
    },
    controls::{
        button,
        field::{self, FramedField},
    },
    cursor::Cursor,
    dropdown,
    focus::draw_ring,
    gfx::{Face, Painter, Rect, mix},
    glyph,
    host::{Button, Event, KeyPress},
    keys::Mods,
    menu::{Item as MenuItem, Menu},
    scroll,
    settings::{Slot, Style},
};

/// The widest a page's column gets.
const PAGE_W: f32 = 680.;
/// The room under a page's last card.
const FOOT: f32 = S6;
/// mdcap's own card on the About page.
const ABOUT_H: f32 = 72.;

/// Where the view's parts are, before anything is measured on the page itself.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct PageRects {
    /// The row that leads out of Settings, in the list or before the title.
    pub back: Rect,
    /// The page's title; with no list it is a button whose menu is the list.
    pub title: Rect,
    /// The pages in the left list; empty in a narrow window.
    pub list: Vec<(PageId, Rect)>,
    pub version: Option<Rect>,
    /// What scrolls, from under the header to the window's bottom.
    pub area: Rect,
    /// The page's column in it, as tall as the area.
    pub column: Rect,
}

/// The page's column under the header.
fn column(card: Rect) -> Rect {
    let head = shell::head(card);
    let pad = if card.w < 600. { S4 } else { S6 };
    let w = (card.w - 2. * pad).clamp(0., PAGE_W);
    Rect::new(
        card.x + pad,
        head.bottom(),
        w,
        card.bottom() - head.bottom(),
    )
}

/// Where the info bars go: over the page's column, which they are as wide as.
pub(in super::super) fn content(s: &ShellRects) -> Rect {
    let r = column(s.card);
    // An info bar keeps 12 from what it is given on every side but the bottom.
    Rect::new(r.x - S3, r.y - S3, r.w + 2. * S3, r.h + S3)
}

/// Lays the view out. `title_w` is the width of the title's words, `notices` what the info bars
/// take of [`content`].
pub(super) fn layout(s: &ShellRects, pages: &[PageId], title_w: f32, notices: f32) -> PageRects {
    let mut column = column(s.card);
    if notices > 0. {
        // 16 from the last bar to the page.
        let taken = (notices - S3 + S4).clamp(0., column.h);
        column.y += taken;
        column.h -= taken;
    }
    let card = s.card;
    let area = Rect::new(card.x + 1., column.y, (card.w - 1.).max(0.), column.h);
    let cy = card.y + shell::HEAD_CY;
    let Some(left) = s.left else {
        let back = Rect::new(card.x + S2, cy - 16., 32., 32.);
        // The words, a chevron 6 after them, and 8 round both.
        let title = Rect::new(back.right(), cy - 16., title_w + S2 + 6. + 12. + S2, 32.);
        return PageRects {
            back,
            title,
            list: Vec::new(),
            version: None,
            area,
            column,
        };
    };
    let back = shell::list_row(left, 0);
    let top = back.bottom() + S2 + 2.;
    let list: Vec<_> = pages
        .iter()
        .enumerate()
        .map(|(i, page)| {
            let r = Rect::new(back.x, top + i as f32 * 32., back.w, 30.);
            (*page, r)
        })
        .collect();
    let version = Rect::new(left.x + 20., left.bottom() - 30., left.w - 40., 20.);
    let last = list.last().map_or(back.bottom(), |(_, r)| r.bottom());
    PageRects {
        back,
        title: Rect::new(column.x, cy - 16., column.w, 32.),
        list,
        version: (last <= version.y).then_some(version),
        area,
        column,
    }
}

/// Something the pointer can be on, outside the form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit {
    Back,
    Title,
    Page(PageId),
    Table(Part),
}

/// What the keyboard is on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Focus {
    Back,
    /// The list, or the title that stands for it in a narrow window.
    #[default]
    List,
    Table(Part),
    /// The form's own control.
    Form,
}

/// A menu over the page.
enum Popup {
    Pages(Menu<PageId>),
    Row(usize, Menu<RowAct>),
}

/// Where everything was drawn last.
#[derive(Clone, Debug, Default)]
struct Placed {
    page: PageRects,
    table: Option<TableRects>,
    form: Rect,
    /// The page's height, with the room under its last card.
    content: f32,
}

/// The view's own state: which page is open and how the pointer and the keyboard stand.
pub(super) struct Ui {
    pub page: PageId,
    pub table: Table,
    setting: Option<Setting>,
    scroll: f32,
    focus: Focus,
    /// The focus ring shows once the keyboard has been used.
    ring: bool,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    popup: Option<Popup>,
    /// A press that began in the form is not let go yet.
    in_form: bool,
    /// The scrollbar's thumb in hand: where on it.
    thumb: Option<f32>,
    bar_hot: bool,
    /// The width the form is laid out for.
    form_w: f32,
    at: Placed,
}

impl Default for Ui {
    fn default() -> Self {
        Self {
            page: PageId::Keys,
            table: Table::default(),
            setting: None,
            scroll: 0.,
            focus: Focus::List,
            ring: false,
            hover: None,
            pressed: None,
            popup: None,
            in_form: false,
            thumb: None,
            bar_hot: false,
            form_w: 0.,
            at: Placed::default(),
        }
    }
}

impl Ui {
    /// The view was opened: the page of last time, from its top.
    pub fn enter(&mut self) {
        self.rest();
        self.scroll = 0.;
        self.focus = Focus::List;
        self.ring = false;
    }

    /// Lets go of everything that is only for now: menus, a press, a key being set.
    pub fn rest(&mut self) {
        self.setting = None;
        self.let_go();
    }

    fn let_go(&mut self) -> bool {
        self.hover = None;
        self.in_form = false;
        self.thumb = None;
        let held = self.pressed.take().is_some();
        self.table.close() | self.popup.take().is_some() | held
    }

    fn bar(&self) -> Option<(Rect, Rect)> {
        let area = self.at.page.area;
        scroll::scrollbar(area, self.at.content, area.h, self.scroll)
    }

    fn scroll_to(&mut self, to: f32) -> bool {
        let most = (self.at.content - self.at.page.area.h).max(0.);
        let to = to.clamp(0., most).round();
        std::mem::replace(&mut self.scroll, to) != to
    }

    /// Brings a rectangle of the last draw into view.
    fn reveal(&mut self, r: Rect) {
        let area = self.at.page.area;
        if r.y - S2 < area.y {
            self.scroll_to(self.scroll + r.y - S2 - area.y);
        } else if r.bottom() + S2 > area.bottom() {
            self.scroll_to(self.scroll + r.bottom() + S2 - area.bottom());
        }
    }

    fn table_controls(&self) -> Vec<(Part, Rect)> {
        let typing = self.setting.as_ref().is_some_and(Setting::typing);
        let thens = self.table.thens();
        let table = self.at.table.as_ref();
        table.map_or_else(Vec::new, |table| table.controls(&thens, typing))
    }

    /// The field a hotkey is typed in.
    fn typed(&mut self) -> Option<&mut FramedField> {
        self.setting.as_mut()?.typed.as_mut()
    }

    fn part_rect(&self, part: Part) -> Rect {
        let all = self.table_controls();
        let found = all.iter().find(|(one, _)| *one == part);
        found.map_or(Rect::default(), |(_, r)| *r)
    }

    fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        let page = &self.at.page;
        if page.back.contains(x, y) {
            return Some(Hit::Back);
        }
        if page.list.is_empty() && page.title.contains(x, y) {
            return Some(Hit::Title);
        }
        if let Some((id, _)) = page.list.iter().find(|(_, r)| r.contains(x, y)) {
            return Some(Hit::Page(*id));
        }
        if !page.area.contains(x, y) {
            return None;
        }
        let parts = self.table_controls();
        let part = parts.iter().find(|(_, r)| r.contains(x, y));
        part.map(|(part, _)| Hit::Table(*part))
    }
}

/// The form's look: the chosen segment is a neutral raised pill on a quiet track, so a page of
/// choices has no accent but its switches.
fn style(look: &Look, w: f32) -> Style {
    let pal = &look.pal;
    let mut style = Style::CLASSIC;
    style.radius = R_CARD;
    style.neutral_segments = true;
    if !look.high_contrast {
        let ground = if pal.dark { pal.bar } else { pal.field };
        let (fill, edge) = if pal.dark { (0.07, 0.13) } else { (0.06, 0.11) };
        style.segment_track = Some((mix(ground, pal.text, fill), mix(ground, pal.text, edge)));
    }
    style.text_w = Some((w - 240.).clamp(150., 320.));
    style
}

impl PageState {
    // ---- drawing -----------------------------------------------------------------------------

    /// Draws the view on the shell's card and in its left column. `keyboard` is whether the page
    /// has the window's keyboard.
    pub(in super::super) fn draw(
        &mut self,
        p: &mut Painter,
        look: &Look,
        s: &ShellRects,
        notices: f32,
        keyboard: bool,
    ) {
        let pal = &look.pal;
        let ids: Vec<PageId> = self.pages.iter().map(|page| page.id).collect();
        let name = self.ui.page.name();
        let title_w = p.measure(Face::Semibold, T_TITLE, name).ceil();
        let at = layout(s, &ids, title_w, notices);
        self.place(p, look, at);
        let at = self.ui.at.page.clone();
        let ring = self.ui.ring && keyboard;
        self.draw_list(p, look, &at, ring);
        let cy = at.title.cy();
        let title_x = if at.list.is_empty() {
            at.title.x + S2
        } else {
            at.title.x
        };
        p.text(
            Face::Semibold,
            T_TITLE,
            title_x,
            cy,
            name,
            pal.text,
            title_w + 2.,
        );

        let clip = p.clip(at.area);
        let ui = &mut self.ui;
        if let Some(table) = &ui.at.table {
            let of = |hit: Option<Hit>| match hit {
                Some(Hit::Table(part)) => Some(part),
                _ => None,
            };
            let state = keys::State {
                hover: of(ui.hover),
                pressed: of(ui.pressed),
                focus: match ui.focus {
                    Focus::Table(part) if ring || part == Part::Field => Some(part),
                    _ => None,
                },
                menu: match &ui.popup {
                    Some(Popup::Row(i, _)) => Some(*i),
                    _ => None,
                },
            };
            keys::draw(p, look, table, &ui.table.shown, ui.setting.as_mut(), state);
        }
        if ui.page == PageId::About {
            let r = Rect::new(at.column.x, at.area.y - ui.scroll, at.column.w, ABOUT_H);
            draw_about(p, look, r);
        }
        let caret = keyboard && ui.focus == Focus::Form;
        self.form.draw(p, pal, ui.at.form, caret);
        let ui = &mut self.ui;
        if let Some((track, thumb)) = ui.bar() {
            let active = ui.bar_hot || ui.thumb.is_some();
            scroll::draw_scrollbar(p, pal, track, thumb, active);
        }
        if ui.scroll > 0. && !self.form.popup_open() {
            // What was scrolled up is under the header, not gone.
            parts::hline(p, pal.line, at.area.x, at.area.y, at.area.w);
        }
        p.restore(clip);

        let under = Rect::new(0., s.card.y, s.card.right(), s.card.h);
        if let Some(part) = ui.table.open() {
            ui.table.list(part, |list| {
                list.draw_menu(p, look, under);
                dropdown::Outcome::None
            });
        }
        match &mut ui.popup {
            Some(Popup::Pages(menu)) => {
                menu.set_high_contrast(look.high_contrast);
                menu.draw_in(p, pal, under);
            }
            Some(Popup::Row(_, menu)) => {
                menu.set_high_contrast(look.high_contrast);
                menu.draw_in(p, pal, under);
            }
            None => {}
        }
    }

    /// The list at the left, or in a narrow window Back and the title's button.
    fn draw_list(&self, p: &mut Painter, look: &Look, at: &PageRects, ring: bool) {
        let ui = &self.ui;
        let pal = &look.pal;
        let on = |focus| ring && ui.focus == focus;
        let button = |hit, focus| button::Look {
            hovered: ui.hover == Some(hit),
            pressed: ui.pressed == Some(hit),
            focused: on(focus),
            high_contrast: look.high_contrast,
            ..Default::default()
        };
        if at.list.is_empty() {
            let state = button(Hit::Back, Focus::Back);
            parts::icon_btn(p, look, at.back, glyph::BACK, state);
            let r = at.title;
            let open = matches!(ui.popup, Some(Popup::Pages(_)));
            if open {
                p.rbox(r, R_CONTROL, pal.press);
            } else if ui.hover == Some(Hit::Title) {
                p.rbox(r, R_CONTROL, look.hover(look.card()));
            }
            if on(Focus::List) {
                draw_ring(p, pal, r, R_CONTROL);
            }
            let x = r.right() - S2 - 6.;
            p.icon(glyph::DOWN, 12., x, r.cy() + 1., pal.muted);
            return;
        }
        let back = at.back;
        if on(Focus::Back) {
            draw_ring(p, pal, back.inset(2.), R_CONTROL);
        }
        if ui.hover == Some(Hit::Back) {
            p.rbox(back, R_CONTROL, look.hover(look.chrome()));
        }
        let (x, cy) = (back.x, back.cy());
        p.icon(glyph::BACK, 16., x + 20., cy, pal.muted);
        p.text(
            Face::Semibold,
            T_STRONG,
            x + 38.,
            cy,
            "Settings",
            pal.text,
            120.,
        );
        for (page, r) in &at.list {
            let chosen = *page == ui.page;
            let row = ListRow {
                lead: Lead::Icon(page.icon()),
                label: page.name(),
                count: "",
                chosen,
                hovered: ui.hover == Some(Hit::Page(*page)),
                focused: chosen && on(Focus::List),
            };
            shell::draw_list_row(p, look, *r, &row);
        }
        if let Some(r) = at.version {
            p.text(Face::Ui, T_MICRO, r.x, r.cy(), VERSION, pal.muted, r.w);
        }
    }

    /// Lays the open page out where it is scrolled to: the table, the form, how tall it is.
    fn place(&mut self, p: &mut Painter, look: &Look, page: PageRects) {
        let (area, column) = (page.area, page.column);
        let ui = &mut self.ui;
        if ui.form_w != column.w {
            ui.form_w = column.w;
            let form = std::mem::replace(&mut self.form, Form::new("", Vec::new()));
            self.form = form.inline(column.w);
        }
        self.form.set_style(style(look, column.w));
        self.form.set_high_contrast(look.high_contrast);
        ui.at.page = page;
        let words = keys::Words::measure(p);
        // Once more when the page turns out too short for where it was scrolled to.
        for _ in 0..2 {
            let top = area.y - ui.scroll;
            let mut y = top;
            ui.at.table = None;
            if ui.page == PageId::Keys {
                let noted = ui.table.noted();
                let setting = ui.setting.as_ref().map(|setting| setting.at(noted.len()));
                let table = keys::layout(column.x, y, column.w, &noted, setting, words);
                y = table.card.bottom() + S4;
                ui.at.table = Some(table);
            } else if ui.page == PageId::About {
                y += ABOUT_H + S4;
            }
            // Past the area's right edge: the form's own scrollbar is never seen or hit.
            let w = area.right() + 20. - column.x;
            ui.at.form = Rect::new(column.x, y, w, (area.bottom() - y).max(1.));
            self.form.layout(p, ui.at.form);
            let rows = self.form.rows().len();
            let end = match rows.checked_sub(1) {
                Some(last) => self.form.rect_of_row(last).bottom() + 1.,
                None => y - S4,
            };
            ui.at.content = end - top + FOOT;
            if !ui.scroll_to(ui.scroll) {
                break;
            }
        }
    }

    // ---- events ------------------------------------------------------------------------------

    /// Whether the page waits for the next key, whatever it is.
    pub(in super::super) fn capturing(&self) -> bool {
        let setting = self.ui.setting.as_ref();
        setting.is_some_and(|setting| !setting.typing())
    }

    /// The pointer's shape over the page.
    pub(in super::super) fn cursor(&self, x: f32, y: f32) -> Option<Cursor> {
        let on_field = self.ui.hover == Some(Hit::Table(Part::Field));
        if on_field {
            return Some(Cursor::Text);
        }
        let inside = self.ui.at.page.area.contains(x, y);
        let form = inside.then(|| self.form.pointer_cursor_at(x, y));
        form.flatten()
    }

    /// The text row the keyboard is in.
    fn text_focus(&self) -> Option<u32> {
        let id = self.form.focus_id()?;
        (self.ui.focus == Focus::Form).then_some(id)
    }

    /// The folder row whose button the keyboard is on, not its box.
    fn on_button(&self) -> Option<u32> {
        match self.form.focus_slot() {
            Some((id, Slot::Button)) => Some(id),
            _ => None,
        }
    }

    /// Gives an event to the page. Returns whether anything changed.
    pub(in super::super) fn event(
        &mut self,
        event: Event,
        mods: Mods,
        pointer: (f32, f32),
    ) -> bool {
        let before = self.text_focus();
        let changed = self.route(event, mods, pointer);
        // Leaving a text row saves what was typed in it.
        let left = before.filter(|id| self.shown && self.text_focus() != Some(*id));
        left.is_some_and(|id| self.commit_draft(id)) || changed
    }

    fn route(&mut self, event: Event, mods: Mods, pointer: (f32, f32)) -> bool {
        match event {
            Event::Focus(false) => {
                let let_go = self.ui.let_go();
                let form = self.form.cancel();
                let changed = self.outcome(form);
                let draft = self.text_focus();
                draft.is_some_and(|id| self.commit_draft(id)) || let_go || changed
            }
            Event::PressLost { .. } => {
                self.ui.pressed = None;
                self.ui.in_form = false;
                self.ui.thumb = None;
                let form = self.form.cancel();
                self.outcome(form);
                true
            }
            Event::Resize { .. } | Event::Scale(_) => self.ui.let_go(),
            Event::Key(key) => self.key(&key),
            Event::Text(text) => self.typed(&text),
            Event::PointerMove { x, y } => self.pointer_move(x, y),
            Event::PointerLeave => self.pointer_move(-1., -1.),
            Event::Press {
                x,
                y,
                button: Button::Left,
                clicks,
            } => self.press(x, y, mods, clicks as u8),
            Event::Release {
                x,
                y,
                button: Button::Left,
            } => self.release(x, y),
            Event::Wheel { dy, .. } => self.wheel(pointer, -dy),
            Event::Action(action) => self.access_action(action),
            _ => false,
        }
    }

    fn pointer_move(&mut self, x: f32, y: f32) -> bool {
        let ui = &mut self.ui;
        if let Some(part) = ui.table.open() {
            let mut moved = false;
            ui.table.list(part, |list| {
                moved = list.pointer(x, y);
                dropdown::Outcome::None
            });
            return moved;
        }
        match &mut ui.popup {
            Some(Popup::Pages(menu)) => return menu.pointer(x, y),
            Some(Popup::Row(_, menu)) => return menu.pointer(x, y),
            None => {}
        }
        if let (Some(grab), Some((track, thumb))) = (ui.thumb, ui.bar()) {
            let view = ui.at.page.area.h;
            let to = scroll::offset_for_thumb(track, thumb.h, y - grab, ui.at.content, view);
            return ui.scroll_to(to);
        }
        let hover = ui.hit(x, y);
        let hot = ui.bar().is_some_and(|(track, _)| track.contains(x, y));
        let mut changed = std::mem::replace(&mut ui.hover, hover) != hover;
        changed |= std::mem::replace(&mut ui.bar_hot, hot) != hot;
        // Under the header the form is not there, but a drag in it goes on.
        let there =
            ui.in_form || self.form.popup_open() || (ui.at.page.area.contains(x, y) && !hot);
        let (x, y) = if there { (x, y) } else { (-1., -1.) };
        self.form.pointer_move(x, y) || changed
    }

    fn press(&mut self, x: f32, y: f32, mods: Mods, clicks: u8) -> bool {
        self.ui.ring = false;
        if let Some(part) = self.ui.table.open() {
            let field = self.ui.part_rect(part);
            self.ui.table.list(part, |list| list.press(field, x, y));
            return true;
        }
        let on_menu = match &mut self.ui.popup {
            Some(Popup::Pages(menu)) => Some(menu.contains(x, y)),
            Some(Popup::Row(_, menu)) => Some(menu.contains(x, y)),
            None => None,
        };
        if let Some(on_menu) = on_menu {
            if !on_menu {
                self.ui.popup = None;
            }
            return true;
        }
        if self.form.popup_open() {
            self.ui.in_form = true;
            let outcome = self.form.press(x, y, mods, clicks);
            self.outcome(outcome);
            return true;
        }
        let ui = &mut self.ui;
        if let Some((track, thumb)) = ui.bar().filter(|(track, _)| track.contains(x, y)) {
            let grab = if thumb.contains(x, y) {
                y - thumb.y
            } else {
                let (view, half) = (ui.at.page.area.h, thumb.h / 2.);
                let to = scroll::offset_for_thumb(track, thumb.h, y - half, ui.at.content, view);
                ui.scroll_to(to);
                half
            };
            ui.thumb = Some(grab);
            return true;
        }
        let hit = ui.hit(x, y);
        // A press anywhere but on its own row ends the setting of a key.
        let own = matches!(
            hit,
            Some(Hit::Table(
                Part::Field | Part::TypeIt | Part::Save | Part::Cancel
            ))
        );
        if !own {
            ui.setting = None;
        }
        if let Some(hit) = hit {
            self.blur_form();
            let ui = &mut self.ui;
            ui.pressed = Some(hit);
            ui.focus = match hit {
                Hit::Back => Focus::Back,
                Hit::Title | Hit::Page(_) => Focus::List,
                Hit::Table(part) => Focus::Table(part),
            };
            if let Hit::Table(part) = hit {
                let r = ui.part_rect(part);
                ui.table.list(part, |list| list.press(r, x, y));
                if let Some(field) = ui.typed().filter(|_| part == Part::Field) {
                    field.press(r, x, y);
                }
            }
            return true;
        }
        if !ui.at.page.area.contains(x, y) {
            return !own;
        }
        ui.in_form = true;
        let on = self.form.focus_id();
        let outcome = self.form.press(x, y, mods, clicks);
        if outcome != Outcome::None || self.form.focus_id() != on {
            self.ui.focus = Focus::Form;
        }
        self.outcome(outcome);
        true
    }

    fn release(&mut self, x: f32, y: f32) -> bool {
        let ui = &mut self.ui;
        if ui.thumb.take().is_some() {
            return true;
        }
        if std::mem::take(&mut ui.in_form) {
            let outcome = self.form.release(x, y);
            return self.outcome(outcome) || self.shown;
        }
        let pressed = ui.pressed.take();
        if pressed == Some(Hit::Table(Part::Field)) {
            let r = ui.part_rect(Part::Field);
            // Its clear button is the one thing in it a release presses.
            return ui.typed().is_some_and(|field| field.release(r, x, y));
        }
        let listed = match pressed {
            Some(Hit::Table(part @ (Part::Kind(_) | Part::Then(_)))) => Some(part),
            _ => ui.table.open(),
        };
        if let Some(part) = listed {
            let field = ui.part_rect(part);
            let (_, row) = ui.table.list(part, |list| list.release(field, x, y));
            self.save_row(row);
            return true;
        }
        if let Some(popup) = &ui.popup {
            // The release of the press that opened a menu is on its button, not on a row.
            let on = match popup {
                Popup::Pages(menu) => menu.contains(x, y),
                Popup::Row(_, menu) => menu.contains(x, y),
            };
            if on {
                self.choose();
            }
            return true;
        }
        let Some(hit) = pressed else { return false };
        if self.ui.hit(x, y) == Some(hit) {
            self.activate(hit);
        }
        true
    }

    fn wheel(&mut self, (x, y): (f32, f32), dy: f32) -> bool {
        let ui = &mut self.ui;
        if let Some(part) = ui.table.open() {
            let mut moved = false;
            ui.table.list(part, |list| {
                moved = list.wheel(x, y, dy);
                dropdown::Outcome::None
            });
            return moved;
        }
        match &mut ui.popup {
            Some(Popup::Pages(menu)) => return menu.scroll_by(dy),
            Some(Popup::Row(_, menu)) => return menu.scroll_by(dy),
            None => {}
        }
        if self.form.popup_open() {
            return self.form.wheel(x, y, dy);
        }
        ui.scroll_to(ui.scroll + dy)
    }

    /// Does what a control of the view is for.
    fn activate(&mut self, hit: Hit) {
        match hit {
            Hit::Back => self.close(),
            Hit::Title => self.open_pages(),
            Hit::Page(page) => self.show(page),
            Hit::Table(part) => self.activate_part(part),
        }
    }

    fn activate_part(&mut self, part: Part) {
        let ui = &mut self.ui;
        match part {
            // The lists answer for themselves.
            Part::Kind(_) | Part::Then(_) | Part::Field => {}
            Part::More(i) => {
                let button = ui.part_rect(part);
                let narrow = ui
                    .at
                    .table
                    .as_ref()
                    .is_some_and(|table| table.then_x.is_none());
                if let Some(key) = ui.table.shown.get(i) {
                    let usual = self.settings.screenshot_after;
                    let menu = keys::row_menu(button, key, usual, narrow);
                    ui.popup = Some(Popup::Row(i, menu));
                }
            }
            Part::Add => self.set_key(None),
            Part::TypeIt => self.type_key(),
            Part::Save => self.save_typed(),
            Part::Cancel => self.stop_setting(),
        }
    }

    /// Opens a page of the list, from its top.
    pub(super) fn show(&mut self, page: PageId) {
        if self.ui.page == page {
            return;
        }
        if let Some(id) = self.text_focus() {
            self.commit_draft(id);
        }
        self.blur_form();
        self.ui.rest();
        self.ui.page = page;
        self.ui.scroll = 0.;
        self.ui.focus = Focus::List;
        self.drop_question();
        self.status = None;
        self.draft.clear();
        self.refresh_form();
        if page == PageId::Library {
            self.request_cleanup_status(true);
        }
    }

    /// The menu of the pages, in a window too narrow for their list.
    fn open_pages(&mut self) {
        let pages = self.pages.iter().map(|page| page.id);
        let items = pages.map(|page| {
            let chosen = page == self.ui.page;
            MenuItem::new(page, page.name()).radio(chosen)
        });
        let r = self.ui.at.page.title;
        let around = Rect::new(r.x, r.y, r.w, r.h + S1);
        let mut menu =
            Menu::new_marked(items.collect::<Vec<_>>(), r.x, around.bottom(), false).around(around);
        let at = self.pages.iter().position(|page| page.id == self.ui.page);
        menu.highlight(at.unwrap_or(0));
        self.ui.popup = Some(Popup::Pages(menu));
    }

    /// Takes the highlighted row of the open menu.
    fn choose(&mut self) {
        match self.ui.popup.take() {
            Some(Popup::Pages(menu)) => {
                if let Some(page) = menu.chosen() {
                    self.show(page);
                }
            }
            Some(Popup::Row(i, menu)) => {
                let Some(key) = self.ui.table.shown.get(i) else {
                    return;
                };
                let row = key.row.clone();
                match menu.chosen() {
                    Some(RowAct::Change) => self.set_key(Some((i, row))),
                    Some(RowAct::Then(after)) => {
                        self.save_row(Some((i, KeyRow { after, ..row })));
                    }
                    Some(RowAct::Remove) => {
                        let base = self.base.clone();
                        let id = REMOVE_FIRST + i as u32;
                        self.save(id, Value::Bool(false), base, None);
                    }
                    None => {}
                }
            }
            None => {}
        }
    }

    fn save_row(&mut self, row: Option<(usize, KeyRow)>) {
        if let Some((i, row)) = row {
            let base = self.base.clone();
            let id = KEY_FIRST + i as u32;
            self.save(id, Value::Text(row.to_text()), base, None);
        }
    }

    /// Waits for the key of a row, or of a new one.
    fn set_key(&mut self, of: Option<(usize, KeyRow)>) {
        self.status = None;
        self.refresh_form();
        self.ui.setting = Some(Setting::new(of));
        self.ui.focus = Focus::Table(Part::TypeIt);
        self.ui.ring = false;
    }

    fn type_key(&mut self) {
        if let Some(setting) = &mut self.ui.setting {
            setting.type_it();
            self.ui.focus = Focus::Table(Part::Field);
        }
    }

    fn save_typed(&mut self) {
        let setting = self.ui.setting.as_ref();
        let Some(field) = setting.and_then(|setting| setting.typed.as_ref()) else {
            return;
        };
        match KeyText::read(field.text()) {
            Ok(key) => self.finish_key(key),
            Err(why) => self.set_error(why),
        }
    }

    /// Saves the key and goes back to the table, or says why it can't be used and waits on.
    fn finish_key(&mut self, key: KeyText) {
        let keys = self.settings.keys.len();
        let Some(setting) = &self.ui.setting else {
            return;
        };
        let (place, _) = setting.at(keys);
        match self.save_key(place, key) {
            Ok(()) => {
                self.ui.setting = None;
                self.ui.focus = Focus::Table(Part::Kind(place));
                self.refresh_form();
            }
            Err(why) => self.set_error(why),
        }
    }

    fn set_error(&mut self, why: String) {
        if let Some(setting) = &mut self.ui.setting {
            setting.error = why;
        }
    }

    fn stop_setting(&mut self) {
        if let Some(setting) = self.ui.setting.take() {
            self.ui.focus = Focus::Table(match setting.of {
                Some((i, _)) => Part::More(i),
                None => Part::Add,
            });
        }
    }

    // ---- the keyboard ------------------------------------------------------------------------

    /// Text that came without a key of its own.
    fn typed(&mut self, text: &str) -> bool {
        self.type_in(&KeyName::Char('\0'), Mods::default(), Some(text), false)
    }

    /// Gives a key to the field a hotkey is typed in, or to the form.
    fn type_in(&mut self, name: &KeyName, mods: Mods, text: Option<&str>, repeat: bool) -> bool {
        if self.ui.focus == Focus::Table(Part::Field) {
            return self.ui.typed().is_some_and(|field| {
                field.key(name, mods, text, true, repeat) != field::Outcome::Unused
            });
        }
        if self.ui.focus != Focus::Form {
            return false;
        }
        let outcome = self.form.key_with_repeat(name, mods, text, repeat);
        let used = outcome != Outcome::Unused;
        self.follow_form();
        self.outcome(outcome) || used
    }

    /// Moves what the form scrolled by itself into the page, and brings its row into view.
    fn follow_form(&mut self) {
        if self.form.popup_open() {
            return;
        }
        let by = self.form.scroll();
        if by != 0. {
            self.form.wheel(0., 0., -by);
            // The form knows how far its end is; the page clamps when it is laid out.
            self.ui.scroll += by;
        }
        let id = self.form.focus_id();
        let row = self.form.rows().iter().position(|row| row.id() == id);
        if let Some(row) = row.filter(|_| by == 0.) {
            let r = self.form.rect_of_row(row);
            self.ui.reveal(r);
        }
    }

    fn key(&mut self, k: &KeyPress) -> bool {
        let plain = !k.mods.ctrl && !k.mods.alt;
        if self.capturing() {
            match k.name {
                Some(KeyName::Escape) if plain && !k.mods.shift => self.stop_setting(),
                Some(KeyName::Enter) if plain && !k.mods.shift => self.type_key(),
                _ => {
                    let Some(key) = pressed_key(k).filter(|_| !k.repeat) else {
                        return false;
                    };
                    self.finish_key(KeyText::Key(key));
                }
            }
            return true;
        }
        let Some(name) = k.name.clone() else {
            return self.type_in(&KeyName::Char('\0'), k.mods, k.text.as_deref(), k.repeat);
        };
        if let Some(part) = self.ui.table.open() {
            return self.list_key(part, &name, k.mods);
        }
        if self.ui.popup.is_some() {
            return self.menu_key(&name, k.repeat);
        }
        if self.form.popup_open() {
            return self.type_in(&name, k.mods, k.text.as_deref(), k.repeat);
        }
        match name {
            KeyName::Escape if !k.repeat => {
                if self.ui.setting.is_some() {
                    self.stop_setting();
                } else if let Some(id) = self
                    .text_focus()
                    .filter(|id| self.draft.remove(id).is_some())
                {
                    if self
                        .status
                        .as_ref()
                        .is_some_and(|said| said.row == Some(id))
                    {
                        self.status = None;
                    }
                    self.refresh_form();
                } else {
                    self.close();
                }
                return true;
            }
            KeyName::Enter
                if self.on_button().is_none()
                    && self.text_focus().is_some_and(|id| self.commit_draft(id)) =>
            {
                return true;
            }
            KeyName::Tab if plain => {
                let forward = !k.mods.shift;
                // The form goes through its own controls first.
                let used =
                    self.ui.focus == Focus::Form && self.type_in(&name, k.mods, None, k.repeat);
                if !used {
                    self.step_focus(forward);
                }
                self.ui.ring = true;
                return true;
            }
            _ => {}
        }
        let used = match self.ui.focus {
            Focus::Form | Focus::Table(Part::Field) if name != KeyName::Enter => {
                self.type_in(&name, k.mods, k.text.as_deref(), k.repeat)
            }
            Focus::Form => self.type_in(&name, k.mods, k.text.as_deref(), k.repeat),
            Focus::Table(part @ (Part::Kind(_) | Part::Then(_))) => {
                self.list_key(part, &name, k.mods)
            }
            Focus::List => plain && self.list_step(&name),
            _ => false,
        };
        if used {
            self.ui.ring = true;
            return true;
        }
        match name {
            KeyName::Enter | KeyName::Space if plain && !k.repeat => {
                let hit = match self.ui.focus {
                    Focus::Back => Hit::Back,
                    Focus::List if self.ui.at.page.list.is_empty() => Hit::Title,
                    Focus::Table(Part::Field) => Hit::Table(Part::Save),
                    Focus::Table(part) => Hit::Table(part),
                    _ => return false,
                };
                self.activate(hit);
                self.ui.ring = true;
                true
            }
            KeyName::PageDown => self
                .ui
                .scroll_to(self.ui.scroll + self.ui.at.page.area.h - 40.),
            KeyName::PageUp => self
                .ui
                .scroll_to(self.ui.scroll - self.ui.at.page.area.h + 40.),
            _ => false,
        }
    }

    /// Up, Down, Home and End in the list of pages.
    fn list_step(&mut self, name: &KeyName) -> bool {
        if self.ui.at.page.list.is_empty() {
            return false;
        }
        let last = self.pages.len() - 1;
        let at = self.pages.iter().position(|page| page.id == self.ui.page);
        let at = at.unwrap_or(0);
        let to = match name {
            KeyName::Up => at.saturating_sub(1),
            KeyName::Down => (at + 1).min(last),
            KeyName::Home => 0,
            KeyName::End => last,
            _ => return false,
        };
        self.show(self.pages[to].id);
        true
    }

    fn list_key(&mut self, part: Part, name: &KeyName, mods: Mods) -> bool {
        let field = self.ui.part_rect(part);
        let (outcome, row) = self.ui.table.list(part, |list| list.key(field, name, mods));
        self.save_row(row);
        outcome != dropdown::Outcome::Unused
    }

    fn menu_key(&mut self, name: &KeyName, repeat: bool) -> bool {
        match name {
            KeyName::Escape | KeyName::Tab => self.ui.popup = None,
            KeyName::Enter | KeyName::Space if !repeat => {
                self.choose();
            }
            KeyName::Up | KeyName::Down => {
                let down = *name == KeyName::Down;
                match &mut self.ui.popup {
                    Some(Popup::Pages(menu)) => menu.step(down),
                    Some(Popup::Row(_, menu)) => menu.step(down),
                    None => {}
                }
            }
            _ => {}
        }
        true
    }

    /// Every stop of the keyboard but the form's own, in order; the form stands for its rows.
    fn stops(&self) -> Vec<Focus> {
        let mut stops = vec![Focus::Back, Focus::List];
        let parts = self.ui.table_controls();
        stops.extend(parts.iter().map(|(part, _)| Focus::Table(*part)));
        stops.push(Focus::Form);
        stops
    }

    fn step_focus(&mut self, forward: bool) {
        // The first Tab shows where the keyboard is.
        let shown = self.ui.ring || self.ui.focus == Focus::Form;
        let stops = self.stops();
        let at = stops.iter().position(|stop| *stop == self.ui.focus);
        let Some(mut at) = at else {
            self.ui.focus = Focus::List;
            return;
        };
        if !shown {
            return;
        }
        if self.ui.focus == Focus::Form {
            self.blur_form();
        }
        for _ in 0..stops.len() {
            at = (at + if forward { 1 } else { stops.len() - 1 }) % stops.len();
            if stops[at] != Focus::Form || self.enter_form(forward) {
                break;
            }
        }
        self.ui.focus = stops[at];
        if let Focus::Table(part) = stops[at] {
            let r = self.ui.part_rect(part);
            self.ui.reveal(r);
        }
    }

    /// Puts the keyboard on the form's first or last control. Returns whether it has one.
    fn enter_form(&mut self, first: bool) -> bool {
        let mut ids: Vec<u32> = self.form.rows().iter().filter_map(Row::id).collect();
        if !first {
            ids.reverse();
        }
        let entered = ids.into_iter().any(|id| self.form.focus_row(id));
        if entered {
            // On a form whose ring is off, Tab only shows it.
            self.form.key(&KeyName::Tab, Mods::default(), None);
            self.follow_form();
        }
        entered
    }

    /// Takes the focus ring off the form: the keyboard goes elsewhere on the page.
    fn blur_form(&mut self) {
        self.form.press(-1., -1., Mods::default(), 1);
        self.form.cancel();
    }

    /// Puts the keyboard on a row of the form.
    fn focus_form(&mut self, id: u32) -> bool {
        if !self.form.focus_row(id) {
            return false;
        }
        self.ui.focus = Focus::Form;
        self.follow_form();
        true
    }

    /// The table changed under a key being set, or lost the control the keyboard was on.
    pub(super) fn settle_table(&mut self) {
        let shown = &self.ui.table.shown;
        let keys = shown.len();
        if let Some(setting) = &self.ui.setting
            && !setting.stands(shown)
        {
            self.ui.setting = None;
        }
        if let Some(Popup::Row(i, _)) = &self.ui.popup
            && *i >= keys
        {
            self.ui.popup = None;
        }
        if let Focus::Table(Part::Kind(i) | Part::Then(i) | Part::More(i)) = self.ui.focus {
            let then = shown.get(i).is_some_and(|key| key.then.is_some());
            if i >= keys {
                self.ui.focus = Focus::Table(Part::Add);
            } else if self.ui.focus == Focus::Table(Part::Then(i)) && !then {
                self.ui.focus = Focus::Table(Part::Kind(i));
            }
        }
    }

    // ---- the accessibility tree --------------------------------------------------------------

    /// The page's nodes and the one the keyboard is on.
    pub(in super::super) fn accessibility(&self, tree: &mut a11y::Tree) -> (Vec<NodeId>, NodeId) {
        let ui = &self.ui;
        let page = &ui.at.page;
        let mut all = Nodes {
            tree,
            children: Vec::new(),
        };
        let back = all.add(BACK, a11y::button("Back", BACK, page.back, false));
        let mut list = all.list(ui, &self.pages);
        if let Some(Popup::Pages(menu)) = &ui.popup {
            for (i, item) in menu.items.iter().enumerate() {
                let author = format!("settings-page-{}", item.id.name());
                let node = a11y::button(&item.label, &author, menu.row_rect(i), false);
                all.add(&author, node);
            }
        }
        for (part, r) in ui.table_controls() {
            let Some(r) = a11y::clip(r, page.area) else {
                continue;
            };
            let author = part_author(part);
            let node = self.part_node(part, &author, r);
            let id = all.add(&author, node);
            if ui.focus == Focus::Table(part) {
                list = id;
            }
        }
        if let Some(Popup::Row(_, menu)) = &ui.popup {
            for (i, item) in menu.items.iter().enumerate() {
                let author = format!("settings-key-{:?}", item.id);
                let node = a11y::button(&item.label, &author, menu.row_rect(i), false);
                all.add(&author, node);
            }
        }
        for (i, item) in self.items().iter().enumerate() {
            let Some(id) = item.id() else { continue };
            let r = if item.is_note() || item.is_value() {
                self.form.rect_of_row(i)
            } else {
                self.form.control_rect(i)
            };
            let Some(r) = a11y::clip(r, page.area) else {
                continue;
            };
            let author = format!("settings-{id}");
            let Some(mut node) = row_node(item, &author, r) else {
                continue;
            };
            let said = self.status.as_ref().filter(|said| said.row == Some(id));
            let help = said.map_or(item.help(), |said| said.text.as_str());
            if !help.is_empty() {
                node.set_description(help);
            }
            let node = all.add(&author, node);
            if ui.focus == Focus::Form && self.form.focus_id() == Some(id) {
                list = node;
            }
            let word = item.suffix_word();
            let slot = self.form.slot_rect(i, Slot::Button);
            if let Some(r) = a11y::clip(slot, page.area).filter(|_| !word.is_empty()) {
                let author = format!("settings-{id}-button");
                let label = format!("{word} {}", label(item.row()));
                let button = all.add(&author, a11y::button(&label, &author, r, false));
                if ui.focus == Focus::Form && self.on_button() == Some(id) {
                    list = button;
                }
            }
        }
        if let Some(said) = &self.status
            && said.row.is_some_and(|row| self.has_row(row))
        {
            // Also spoken when it appears.
            all.add(SAID, a11y::live_text(&said.text, SAID, page.column));
        }
        let focus = if ui.focus == Focus::Back { back } else { list };
        (all.children, focus)
    }

    fn part_node(&self, part: Part, author: &str, r: Rect) -> Node {
        let named = |i: usize| {
            let key = self.ui.table.shown.get(i);
            key.map_or_else(String::new, |key| key.row.key.display().join("+"))
        };
        let shown = &self.ui.table.shown;
        match part {
            Part::Kind(i) => {
                let label = format!("What {} captures", named(i));
                let mut node = choice_node(&label, author, r, shown[i].kind.selected_label());
                if let Some((note, _)) = &shown[i].note {
                    node.set_description(note.as_str());
                }
                node
            }
            Part::Then(i) => {
                let label = format!("What happens after {}", named(i));
                choice_node(&label, author, r, shown[i].then_text)
            }
            Part::More(i) => {
                let open = matches!(self.ui.popup, Some(Popup::Row(at, _)) if at == i);
                let label = format!("Change or remove {}", named(i));
                a11y::menu_button(&label, author, r, open, false)
            }
            Part::Field => {
                let setting = self.ui.setting.as_ref();
                let field = setting.and_then(|setting| setting.typed.as_ref());
                let text = field.map_or("", |field| field.text());
                let mut node = a11y::text_input("The new key", author, r, text, false);
                node.set_description(setting.map_or("", |setting| setting.hint().0));
                node
            }
            Part::Add => a11y::button(keys::ADD, author, r, false),
            Part::TypeIt => {
                let mut node = a11y::button(keys::TYPE_IT, author, r, false);
                let hint = self
                    .ui
                    .setting
                    .as_ref()
                    .map_or("", |setting| setting.hint().0);
                node.set_description(format!("Press the new key. {hint}"));
                node
            }
            Part::Save => a11y::button(keys::SAVE, author, r, false),
            Part::Cancel => a11y::button(keys::CANCEL, author, r, false),
        }
    }

    /// A screen reader acted on a node of the page. Only a click presses a button.
    pub(super) fn access_action(&mut self, request: ActionRequest) -> bool {
        let target = request.target_node;
        let click = request.action == Action::Click;
        let to = |author: &str| target == a11y::id(author);
        if to(BACK) && click {
            self.close();
            return true;
        }
        for i in 0..self.pages.len() {
            let page = self.pages[i].id;
            let listed = target == a11y::item_id(a11y::id(GROUPS), i);
            let in_menu = to(&format!("settings-page-{}", page.name()));
            if listed || (in_menu && click) {
                self.ui.popup = None;
                self.show(page);
                return true;
            }
        }
        if to(TITLE) && click {
            self.open_pages();
            return true;
        }
        if let Some(Popup::Row(_, menu)) = &mut self.ui.popup
            && click
        {
            let row = menu
                .items
                .iter()
                .position(|item| to(&format!("settings-key-{:?}", item.id)));
            if let Some(row) = row {
                menu.highlight(row);
                self.choose();
                return true;
            }
        }
        let parts = self.ui.table_controls();
        if let Some((part, _)) = parts.iter().find(|(part, _)| to(&part_author(*part))) {
            return self.part_action(*part, request);
        }
        let found = self.items().iter().find_map(|item| {
            let id = item.id()?;
            let button = to(&format!("settings-{id}-button"));
            let own = to(&format!("settings-{id}"));
            ((button || own) && !item.is_disabled()).then(|| (id, item.row().clone(), button))
        });
        let Some((id, row, button)) = found else {
            return false;
        };
        if button {
            return click && self.act(id);
        }
        let changed = |value| Outcome::Changed { id, value };
        let outcome = match (request.action, request.data, row) {
            (Action::Click, _, Row::Action { .. }) => Outcome::Action(id),
            (Action::Click, _, Row::Toggle { value, .. }) => changed(Value::Bool(!value)),
            (Action::SetValue, Some(ActionData::Value(value)), Row::Text { .. }) => {
                self.focus_form(id);
                changed(Value::Text(value.into()))
            }
            (action, data, Row::Choice { value, options, .. })
                if step(action, data.as_ref(), value, &options).is_some() =>
            {
                let to = step(action, data.as_ref(), value, &options);
                changed(Value::Choice(to.unwrap_or(value)))
            }
            (Action::Focus | Action::Click, ..) => return self.focus_form(id),
            _ => return false,
        };
        self.outcome(outcome)
    }

    fn part_action(&mut self, part: Part, request: ActionRequest) -> bool {
        self.ui.focus = Focus::Table(part);
        if matches!(part, Part::Kind(_) | Part::Then(_)) {
            let (_, row) = self.ui.table.list(part, |list| {
                let (at, labels) = (list.chosen(), list.labels());
                let to = step(request.action, request.data.as_ref(), at, &labels);
                to.map_or(dropdown::Outcome::None, |to| list.choose(to))
            });
            self.save_row(row);
            return true;
        }
        if let (Part::Field, Some(ActionData::Value(text))) = (part, &request.data) {
            if let Some(field) = self.ui.typed() {
                field.field_mut().set_text(text);
            }
            return true;
        }
        if matches!(request.action, Action::Click | Action::Expand) {
            self.activate_part(part);
        }
        true
    }
}

const VERSION: &str = concat!("mdcap ", env!("CARGO_PKG_VERSION"));
const BACK: &str = "close-settings";
const GROUPS: &str = "settings-groups";
const TITLE: &str = "settings-page";
const SAID: &str = "settings-status";

/// mdcap's own card on the About page.
fn draw_about(p: &mut Painter, look: &Look, r: Rect) {
    let pal = &look.pal;
    let fill = if pal.dark { pal.bar } else { pal.field };
    p.frame(r, R_CARD, fill, pal.line);
    logo(p, r.x + 14. + 20., r.cy(), 40.);
    let x = r.x + 14. + 40. + 14.;
    let room = r.right() - 14. - x;
    let version = concat!("Version ", env!("CARGO_PKG_VERSION"));
    p.text(
        Face::Semibold,
        T_STRONG,
        x,
        r.cy() - 10.,
        "mdcap",
        pal.text,
        room,
    );
    p.text(Face::Ui, T_META, x, r.cy() + 10., version, pal.muted, room);
}

/// Where a screen reader's step or value leads in a list of choices.
fn step(action: Action, data: Option<&ActionData>, at: usize, all: &[String]) -> Option<usize> {
    let to = match (action, data) {
        (Action::Increment, _) => (at + 1).min(all.len().saturating_sub(1)),
        (Action::Decrement, _) => at.saturating_sub(1),
        (Action::SetValue, Some(ActionData::Value(value))) => {
            return all.iter().position(|text| **text == **value);
        }
        _ => return None,
    };
    (to != at).then_some(to)
}

fn part_author(part: Part) -> String {
    format!("settings-keys-{part:?}")
}

fn label(row: &Row) -> &str {
    match row {
        Row::Header(label)
        | Row::Toggle { label, .. }
        | Row::Choice { label, .. }
        | Row::Number { label, .. }
        | Row::Text { label, .. }
        | Row::Action { label, .. } => label,
    }
}

/// A list of choices a reader steps through or sets: it needs no open list.
fn choice_node(label: &str, author: &str, r: Rect, value: &str) -> Node {
    let mut node = a11y::combo_box(label, author, r, value, false);
    node.remove_action(Action::Expand);
    node.remove_action(Action::Collapse);
    node.add_action(Action::Increment);
    node.add_action(Action::Decrement);
    node.add_action(Action::SetValue);
    node
}

fn row_node(item: &rows::Item, author: &str, r: Rect) -> Option<Node> {
    let mut node = match item.row() {
        _ if item.is_note() => a11y::text(label(item.row()), author, r),
        Row::Text { label, value, .. } if item.is_value() => {
            a11y::text(&format!("{label}: {value}"), author, r)
        }
        Row::Toggle { label, value, .. } => {
            a11y::switch(label, author, r, *value, item.is_disabled())
        }
        Row::Choice {
            label,
            options,
            value,
            ..
        } => {
            let value = options.get(*value).map_or("", String::as_str);
            choice_node(label, author, r, value)
        }
        Row::Text { label, value, .. } => a11y::text_input(label, author, r, value, false),
        Row::Action { label, button, .. } => {
            let label = format!("{button}. {label}");
            a11y::button(&label, author, r, item.is_disabled())
        }
        _ => return None,
    };
    if item.is_disabled() {
        node.set_disabled();
    }
    Some(node)
}

/// The tree with the page's nodes gathered.
struct Nodes<'a> {
    tree: &'a mut a11y::Tree,
    children: Vec<NodeId>,
}

impl Nodes<'_> {
    fn add(&mut self, author: &str, node: Node) -> NodeId {
        let id = a11y::id(author);
        self.tree.add(id, node);
        self.children.push(id);
        id
    }

    /// The pages as tabs, or the title's button where there is no list. Returns the node that
    /// has the keyboard while the list has it.
    fn list(&mut self, ui: &Ui, pages: &[Page]) -> NodeId {
        let at = &ui.at.page;
        if at.list.is_empty() {
            let open = matches!(ui.popup, Some(Popup::Pages(_)));
            let label = format!("Settings page: {}", ui.page.name());
            let node = a11y::menu_button(&label, TITLE, at.title, open, false);
            return self.add(TITLE, node);
        }
        let list = a11y::id(GROUPS);
        let mut tabs = Vec::new();
        let mut chosen = list;
        for (i, (page, r)) in at.list.iter().enumerate() {
            let id = a11y::item_id(list, i);
            let on = *page == ui.page;
            self.tree
                .add(id, a11y::tab(page.name(), page.name(), *r, on, i));
            if on {
                chosen = id;
            }
            tabs.push(id);
        }
        debug_assert_eq!(tabs.len(), pages.len());
        let first = at.list[0].1;
        let last = at.list[at.list.len() - 1].1;
        let r = Rect::new(first.x, first.y, first.w, last.bottom() - first.y);
        let node = a11y::tab_list("Settings pages", GROUPS, r, tabs);
        self.tree.add(list, node);
        self.children.push(list);
        chosen
    }
}
