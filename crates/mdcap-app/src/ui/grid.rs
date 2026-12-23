//! The library page: the list of kinds and programs, the header that becomes the selection's
//! bar, and every capture as a tile, by day. docs/ui-design.md ("Library") is its design.
//!
//! [`Page`] holds what is listed, selected and scrolled to; it opens no file and knows no
//! window. The window gives it the captures ([`Page::set_items`]), a search's results
//! ([`Page::set_results`]) and its size, passes it the pointer and the keys, and does what the
//! [`Action`]s it gets back say. [`Page::draw`] draws the list and the card's content over the
//! chrome and the card the window has already painted, and asks for the thumbnails of the
//! tiles in view, and no others, through a callback.
//!
//! The rows, the days, the selection and the filters are `mdcap_model::grid`: this module gives
//! them pixels. A search is anything of the shape `mdcap_model::grid::find::Search`;
//! `find::find` is the plain one. Rectangles come from [`Page::layout`]; drawing, hit tests and the accessibility
//! tree all read those.

#[path = "grid/access.rs"]
mod access;
#[path = "grid/draw.rs"]
mod draw;
#[cfg(windows)]
#[path = "grid/entry.rs"]
pub(super) mod entry;
#[path = "grid/input.rs"]
mod input;
#[path = "grid/parts.rs"]
mod parts;
#[cfg(test)]
#[path = "grid/tests.rs"]
mod tests;

use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::sync::Arc;

use mdcap_model::grid::choice::Choice;
use mdcap_model::grid::days::{self, Date, Group};
use mdcap_model::grid::filter::{Counts, Filter, Kind, Sort, program};
use mdcap_model::grid::find::Found;
use mdcap_model::grid::rows::{FILL, Measures, Rows, SHAPES};
use mdcap_model::grid::{Item, rows};
use mdcap_model::ids::CaptureId;
use mdshared_text::image::Image;
use mdshared_ui::controls::{button, menu_button};
use mdshared_ui::gfx::{Face, Painter, Rect, Rgb};
use mdshared_ui::infobar::{ActionKind, InfoBar, Severity};
use mdshared_ui::menu::{Item as Row, MarkedItem};
use mdshared_ui::picture::Picture;
use mdshared_ui::scroll::{SmoothScroll, scrollbar};
use mdshared_ui::{glyph, tooltip::Over};

pub(super) use input::Reply;
use parts::size_text;

/// The window's title row; the page starts under it.
pub(super) const TITLE_H: f32 = 40.0;
/// The list at the left, in a window at least [`SIDE_FROM`] wide.
pub(super) const SIDE_W: f32 = 208.0;
pub(super) const SIDE_FROM: f32 = 820.0;
/// The header, and its title's middle in it.
const HEAD_H: f32 = 60.0;
const HEAD_CY: f32 = 32.0;
const ROW_H: f32 = 30.0;
const ROW_PITCH: f32 = 32.0;
/// The room under a picture for its two lines.
const CAPTION_H: f32 = 40.0;
/// The highest a tile's picture gets, in the widest card. Thumbnails are asked for at this
/// height whatever the card's, so a window that changes its width loads nothing again.
const TILE_MAX: f32 = 156.0;

/// Whether captures can be pinned to the screen. Nothing offers it until they can.
const PINS: bool = false;

/// A thumbnail the page needs: at most this large in device pixels, and of this shape.
/// [`cut_thumbnail`] makes it from the whole picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Want {
    pub id: CaptureId,
    pub width: u32,
    pub height: u32,
}

/// What there is of a thumbnail now.
#[derive(Clone)]
pub(super) enum Thumb {
    Ready(Arc<Image>),
    /// It is being made. The page shows its progress line while a tile in view waits, so an
    /// answer must come.
    Loading,
    /// It cannot be made: a plain block with the capture's kind stands in.
    Failed,
}

/// What the user asked for.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Action {
    Open(CaptureId),
    Do(Command, Vec<CaptureId>),
    /// Star them, or take the stars away.
    Star(Vec<CaptureId>, bool),
    /// Start a file drag of these.
    DragOut(Vec<CaptureId>),
    /// Show this menu ([`Page::menu`]) under or at a place.
    Menu(Menu, Anchor),
    /// Put the keyboard into the search field.
    FocusSearch,
    ClearSearch,
    /// Settings › Library.
    StorageSettings,
    NewScreenshot,
    Record,
    Repair,
}

/// What can be done with captures, from the bar, the menu or a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Command {
    Copy,
    CopyFile,
    CopyPath,
    CopyLink,
    SaveAs,
    Pin,
    ShowInFolder,
    Delete,
}

/// Where a menu hangs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Anchor {
    Point(f32, f32),
    /// Under a button, aligned to its left edge or, with `true`, to its right.
    Under(Rect, bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Menu {
    /// The capture menu, for the selection.
    Capture,
    /// The list at the left, where there is no room for it.
    Filter,
    /// The programs the list has no room for.
    Programs,
    Sort,
}

/// A row of one of the page's menus.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Pick {
    Open,
    Star,
    Do(Command),
    Kind(Kind),
    Program(Option<String>),
    Sort(Sort),
    Heading,
}

/// How big the library is, for the foot of the list.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Storage {
    /// Not known until it was counted.
    pub bytes: Option<u64>,
    /// The size limit the user chose.
    pub limit: Option<u64>,
    /// The age limit in words: "Cleans after 90 days".
    pub rule: Option<String>,
}

impl Storage {
    fn height(&self) -> f32 {
        if self.limit.is_some() || self.rule.is_some() {
            64.0
        } else {
            44.0
        }
    }
}

/// A key combination for the empty library: its caps and what it does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct KeyLine {
    pub caps: Vec<String>,
    pub does: String,
}

/// Something on the page the pointer or the keyboard can be on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Part {
    Kind(Kind),
    /// A program by its place in the counts.
    Program(usize),
    MorePrograms,
    Storage,
    /// The header's title where it is the filter menu.
    Title,
    Sort,
    /// The selection bar.
    Clear,
    Star,
    Delete,
    Drag,
    SaveAs,
    Copy,
    More,
    Repair,
    ClearSearch,
    NewScreenshot,
    Record,
    Scrollbar,
    /// A tile by its place in the list, and what lies over its picture.
    Tile(usize),
    Tick(usize),
    TileCopy(usize),
    TileStar(usize),
    TileMore(usize),
}

/// The areas `F6` goes through and `Tab` stays in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Region {
    List,
    Header,
    Tiles,
}

/// The page's rectangles for one window size.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Frame {
    w: f32,
    h: f32,
    side: Option<Rect>,
    card: Rect,
}

impl Frame {
    fn of(w: f32, h: f32) -> Frame {
        let left = if w >= SIDE_FROM { SIDE_W } else { 0.0 };
        let h = h.max(TITLE_H);
        Frame {
            w,
            h,
            side: (left > 0.0).then(|| Rect::new(0.0, TITLE_H, left, h - TITLE_H)),
            card: Rect::new(left, TITLE_H, (w - left).max(0.0), h - TITLE_H),
        }
    }

    fn pad(&self) -> f32 {
        if self.card.w < 600.0 { 16.0 } else { 24.0 }
    }
}

/// The measures of the grid in a card this wide. `flat` is a list without day headings.
fn measures(card_w: f32, pad: f32, flat: bool) -> Measures {
    Measures {
        width: (card_w - 2.0 * pad - 4.0).max(40.0),
        tile: if card_w < 600.0 {
            112.0
        } else if card_w >= 1200.0 {
            TILE_MAX
        } else {
            132.0
        },
        gap: 12.0,
        under: CAPTION_H + 8.0,
        heading: 36.0,
        after: 8.0,
        top: if flat { 8.0 } else { 4.0 },
        caption: CAPTION_H,
    }
}

/// A thumbnail cut and scaled to the size it is drawn at.
struct Shown {
    from: Arc<Image>,
    size: (u32, u32),
    picture: Picture,
}

struct Band {
    /// Where it began, in the grid's own coordinates.
    from: (f32, f32),
    before: Choice,
}

/// A button that is down, and what it is down on.
enum Press {
    Part(Part),
    /// On a tile: `alone` when letting go without a drag selects it alone.
    Tile {
        at: usize,
        alone: bool,
    },
    Band(Band),
    /// The scrollbar's thumb, held this far under its top.
    Thumb(f32),
    /// Something was done at the press; nothing more happens until it is let go.
    Spent,
}

pub(super) struct Page {
    items: Vec<Item>,
    places: HashMap<CaptureId, usize>,
    today: Date,
    /// The library has not been read yet.
    reading: bool,
    damaged: bool,
    /// The height the window's own info bars take under the header.
    room: f32,
    high_contrast: bool,
    storage: Storage,
    keys: Vec<KeyLine>,

    filter: Filter,
    sort: Sort,
    query: Option<String>,
    found: HashMap<CaptureId, Found>,
    counts: Counts,
    colours: HashMap<String, Rgb>,

    /// The listed captures, and where they lie.
    listed: Vec<CaptureId>,
    groups: Vec<Group>,
    grid: Rows,
    frame: Frame,
    measures: Measures,
    body: Rect,
    controls: Vec<(Part, Rect)>,
    /// The header's buttons without and with a selection. One of the two is in `controls`; the
    /// other is still drawn while they change places.
    title_bar: Vec<(Part, Rect)>,
    choice_bar: Vec<(Part, Rect)>,
    repair: Option<(InfoBar, Rect)>,

    choice: Choice,
    /// How many the selection bar says are selected, also while it fades away.
    selected: usize,
    goal: Option<f32>,
    scroll: SmoothScroll,
    /// The offset the last frame drew, on whole device pixels.
    offset: f32,

    pointer: Option<(f32, f32)>,
    hot: Option<Part>,
    press: Option<Press>,
    /// Where the press began.
    down: (f32, f32),
    focus: Option<Part>,
    /// The keyboard was used last, so its place shows.
    ring: bool,
    open: Option<Menu>,
    /// The button the open menu hangs from; a menu at the pointer has none.
    opener: Option<Part>,

    shown: HashMap<CaptureId, Shown>,
    /// A tile in view waits for its thumbnail.
    waiting: bool,
}

/// The name of the page's scroll offset in the window's animator.
const SCROLL: &str = "library-scroll";

/// How far beyond the view thumbnails are asked for.
const AHEAD: f32 = TILE_MAX + CAPTION_H;

impl Page {
    pub fn new(today: Date) -> Page {
        Page {
            items: Vec::new(),
            places: HashMap::new(),
            today,
            reading: true,
            damaged: false,
            room: 0.0,
            high_contrast: false,
            storage: Storage::default(),
            keys: Vec::new(),
            filter: Filter::default(),
            sort: Sort::default(),
            query: None,
            found: HashMap::new(),
            counts: Counts::default(),
            colours: HashMap::new(),
            listed: Vec::new(),
            groups: Vec::new(),
            grid: Rows::default(),
            frame: Frame::default(),
            measures: measures(900.0, 24.0, false),
            body: Rect::new(0.0, 0.0, 0.0, 0.0),
            controls: Vec::new(),
            title_bar: Vec::new(),
            choice_bar: Vec::new(),
            repair: None,
            choice: Choice::default(),
            selected: 0,
            goal: None,
            scroll: SmoothScroll::new(),
            offset: 0.0,
            pointer: None,
            hot: None,
            press: None,
            down: (0.0, 0.0),
            focus: None,
            ring: false,
            open: None,
            opener: None,
            shown: HashMap::new(),
            waiting: false,
        }
    }

    // ---- What is listed ----------------------------------------------------------------------

    /// The library as it is now, newest first, and today's date. The selection and the place
    /// scrolled to stay with the captures they were on. Search results are the caller's to
    /// renew afterwards ([`Page::set_results`]).
    pub fn set_items(&mut self, items: Vec<Item>, today: Date) {
        self.reading = false;
        self.today = today;
        self.colours = parts::program_colours(items.iter().map(program).collect::<BTreeSet<_>>());
        self.places = items.iter().enumerate().map(|(i, x)| (x.id, i)).collect();
        self.items = items;
        self.shown.retain(|id, _| self.places.contains_key(id));
        self.rearrange(true);
    }

    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// The journal has lines that could not be read: the page says so and offers the repair.
    pub fn set_damaged(&mut self, damaged: bool) {
        self.damaged = damaged;
    }

    /// The room the window's info bars take under the header; the page starts below it.
    pub fn set_room(&mut self, room: f32) {
        self.room = room;
    }

    pub fn set_high_contrast(&mut self, on: bool) {
        self.high_contrast = on;
    }

    pub fn today(&self) -> Date {
        self.today
    }

    pub fn set_storage(&mut self, storage: Storage) {
        self.storage = storage;
    }

    /// The keys the empty library names, as they are set now.
    pub fn set_keys(&mut self, keys: Vec<KeyLine>) {
        self.keys = keys;
    }

    /// Shows what a search found for `query`; `None` shows the library itself.
    pub fn set_results(&mut self, query: &str, found: Option<Vec<Found>>) {
        let query = found.is_some().then(|| query.trim().to_owned());
        let same = self.query == query;
        self.query = query;
        self.found = found
            .into_iter()
            .flatten()
            .map(|found| (found.id, found))
            .collect();
        self.rearrange(same);
    }

    pub fn set_filter(&mut self, filter: Filter) {
        if self.filter != filter {
            self.filter = filter;
            self.rearrange(false);
        }
    }

    pub fn set_sort(&mut self, sort: Sort) {
        if self.sort != sort {
            self.sort = sort;
            self.rearrange(false);
        }
    }

    fn item(&self, id: CaptureId) -> Option<&Item> {
        self.items.get(*self.places.get(&id)?)
    }

    fn listed_item(&self, at: usize) -> Option<&Item> {
        self.item(*self.listed.get(at)?)
    }

    /// Without day headings: search results, and an order that is not one of time.
    fn flat(&self) -> bool {
        self.query.is_some() || self.sort == Sort::Largest
    }

    /// Lists and places everything again. `stay` keeps the first tile in view where it is;
    /// without it the grid goes back to its top.
    fn rearrange(&mut self, stay: bool) {
        let anchor = (stay && self.scroll.target() > 0.0)
            .then(|| {
                let top = self.scroll.target();
                let first = self.grid.visible(top, top + 1.0e4).next()?;
                Some((*self.listed.get(first)?, self.grid.tile(first)?.y - top))
            })
            .flatten();
        self.counts = Counts::of(&self.items, self.filter.kind);
        if let Some(name) = &self.filter.program
            && !self.counts.programs.iter().any(|(other, _)| other == name)
            && !self.items.iter().any(|item| program(item) == name)
        {
            // Its last capture is gone.
            self.filter.program = None;
        }
        let mut order = self.filter.order(&self.items, self.sort);
        if self.query.is_some() {
            order.retain(|&i| self.found.contains_key(&self.items[i].id));
        }
        self.listed = order.iter().map(|&i| self.items[i].id).collect();
        let cursor = self.choice.cursor();
        self.choice.retain(&self.listed);
        if !stay && self.choice.cursor() != cursor {
            // Another list, without the capture the keyboard was on: it starts at the top.
            self.choice.look_at(&self.listed, 0);
        }
        self.goal = None;
        if self.hot.is_some_and(Part::is_tile) {
            self.hot = None;
        }
        if self.focus.is_some_and(|part| !part.is_tile()) && self.items.is_empty() {
            self.focus = None;
        }
        let flat = self.flat();
        self.measures = measures(self.frame.card.w, self.frame.pad(), flat);
        self.groups = if flat {
            Vec::new()
        } else {
            days::groups(order.iter().map(|&i| self.items[i].date), self.today)
        };
        self.place(&order);
        let view = self.body.h;
        let to = anchor.map_or(0.0, |(id, under)| {
            let at = self.listed.iter().position(|&other| other == id);
            at.and_then(|at| self.grid.tile(at))
                .map_or(self.scroll.target(), |tile| tile.y - under)
        });
        if anchor.is_some() || !stay {
            self.scroll.jump_to(to, self.grid.height(), view);
        }
    }

    fn place(&mut self, order: &[usize]) {
        let shapes: Vec<f32> = order.iter().map(|&i| self.items[i].aspect()).collect();
        let ranges: Vec<Range<usize>> = self.groups.iter().map(|g| g.range.clone()).collect();
        let groups = (!self.flat()).then_some(ranges.as_slice());
        self.grid = Rows::new(&shapes, groups, &self.measures);
    }

    // ---- The selection -----------------------------------------------------------------------

    /// The selected captures as they are listed.
    pub fn selection(&self) -> Vec<CaptureId> {
        self.choice.in_order(&self.listed)
    }

    /// Selects these, as far as they are listed: what Undo brought back.
    pub fn select_all(&mut self, ids: &[CaptureId]) {
        let places: Vec<usize> = (0..self.listed.len())
            .filter(|&at| ids.contains(&self.listed[at]))
            .collect();
        let Some(&first) = places.first() else {
            return;
        };
        self.choice.only(&self.listed, first);
        let before = self.choice.clone();
        self.choice.band(&self.listed, &before, &places);
        self.reveal(first);
    }

    /// Puts the keyboard's place on a capture and scrolls to it, without selecting it.
    pub fn look_at(&mut self, id: CaptureId) {
        if let Some(at) = self.listed.iter().position(|&other| other == id) {
            self.choice.look_at(&self.listed, at);
            self.reveal(at);
            let to = self.scroll.target();
            self.scroll.jump_to(to, self.grid.height(), self.body.h);
        }
    }

    /// The keyboard went elsewhere: its place no longer shows.
    pub fn blur(&mut self) {
        self.ring = false;
        self.focus = None;
    }

    pub fn clear_selection(&mut self) -> bool {
        let any = !self.choice.is_empty();
        self.choice.clear();
        any
    }

    /// What a command acts on: the selection, or else the capture the keyboard is visibly on.
    fn acted(&self) -> Vec<CaptureId> {
        if self.choice.is_empty() && self.ring && self.focus.is_none() {
            self.choice.cursor().into_iter().collect()
        } else {
            self.selection()
        }
    }

    fn reveal(&mut self, at: usize) {
        let view = self.body.h;
        let head = if self.flat() {
            8.0
        } else {
            self.measures.heading
        };
        let to = self.grid.reveal(at, self.scroll.target(), view, head);
        self.scroll.scroll_to(to, self.grid.height(), view);
    }

    /// Whether every one of them is starred, so that starring takes the stars away.
    fn all_starred(&self, ids: &[CaptureId]) -> bool {
        !ids.is_empty()
            && ids
                .iter()
                .all(|&id| self.item(id).is_some_and(|item| item.starred))
    }

    /// Those with files to copy, save or drag.
    fn present(&self, ids: Vec<CaptureId>) -> Vec<CaptureId> {
        ids.into_iter()
            .filter(|&id| self.item(id).is_some_and(|item| !item.missing))
            .collect()
    }

    fn command(&self, command: Command, ids: Vec<CaptureId>) -> Option<Action> {
        let ids = if command == Command::Delete {
            ids
        } else {
            self.present(ids)
        };
        (!ids.is_empty()).then_some(Action::Do(command, ids))
    }

    fn star(&self, ids: Vec<CaptureId>) -> Option<Action> {
        let on = !self.all_starred(&ids);
        (!ids.is_empty()).then_some(Action::Star(ids, on))
    }

    // ---- Menus -------------------------------------------------------------------------------

    /// The rows of one of the page's menus. The window shows it, tells the page with
    /// [`Page::set_open`] while it is open, and gives the row picked to [`Page::pick`].
    pub fn menu(&self, menu: Menu) -> Vec<MarkedItem<Pick>> {
        match menu {
            Menu::Capture => self.capture_menu(),
            Menu::Filter => {
                let mut rows: Vec<MarkedItem<Pick>> = Kind::EVERY
                    .iter()
                    .map(|&kind| {
                        Row::new(Pick::Kind(kind), kind.label())
                            .hint(self.counts.kind(kind).to_string())
                            .radio(self.filter.program.is_none() && self.filter.kind == kind)
                    })
                    .collect();
                if !self.counts.programs.is_empty() {
                    rows.push(Row::new(Pick::Heading, "Programs").sep().heading());
                    rows.extend(self.program_rows(0));
                }
                rows
            }
            Menu::Programs => self.program_rows(0),
            Menu::Sort => Sort::EVERY
                .iter()
                .map(|&sort| Row::new(Pick::Sort(sort), sort.label()).radio(self.sort == sort))
                .collect(),
        }
    }

    fn program_rows(&self, from: usize) -> Vec<MarkedItem<Pick>> {
        self.counts.programs[from..]
            .iter()
            .map(|(name, count)| {
                let on = self.filter.program.as_ref() == Some(name);
                Row::new(Pick::Program(Some(name.clone())), name.as_str())
                    .hint(count.to_string())
                    .radio(on)
            })
            .collect()
    }

    fn capture_menu(&self) -> Vec<MarkedItem<Pick>> {
        let ids = self.acted();
        let files = !self.present(ids.clone()).is_empty();
        let star = if self.all_starred(&ids) {
            "Remove the star"
        } else {
            "Star"
        };
        let row = |command, label: &str| Row::new(Pick::Do(command), label).enabled(files);
        let mut rows = vec![
            Row::new(Pick::Open, "Open")
                .hint("Enter")
                .icon(glyph::OPEN)
                .enabled(files && ids.len() == 1)
                .into(),
            row(Command::Copy, "Copy")
                .hint("Ctrl+C")
                .icon(glyph::COPY)
                .sep()
                .into(),
            row(Command::CopyFile, "Copy as a file")
                .hint("Ctrl+Shift+C")
                .into(),
            row(Command::CopyPath, "Copy path").into(),
            row(Command::CopyLink, "Copy Markdown link").into(),
            row(Command::SaveAs, "Save as…")
                .hint("Ctrl+S")
                .icon(glyph::SAVE_AS)
                .sep()
                .into(),
            Row::new(Pick::Star, star)
                .hint("S")
                .icon(parts::I_STAR)
                .into(),
            row(Command::ShowInFolder, "Show in the folder")
                .icon(glyph::FOLDER_OPEN)
                .into(),
            Row::new(Pick::Do(Command::Delete), "Delete")
                .hint("Del")
                .icon(glyph::DELETE)
                .sep()
                .danger(),
        ];
        if PINS {
            let pin = row(Command::Pin, "Pin to the screen");
            rows.insert(6, pin.hint("P").icon(glyph::PIN).into());
        }
        rows
    }

    /// Does what a row of [`Page::menu`] stands for.
    pub fn pick(&mut self, pick: Pick) -> Option<Action> {
        let ids = self.acted();
        match pick {
            Pick::Open => ids.first().copied().map(Action::Open),
            Pick::Star => self.star(ids),
            Pick::Do(command) => self.command(command, ids),
            Pick::Kind(kind) => {
                self.set_filter(Filter {
                    kind,
                    program: None,
                });
                None
            }
            Pick::Program(program) => {
                self.set_filter(Filter {
                    kind: self.filter.kind,
                    program,
                });
                None
            }
            Pick::Sort(sort) => {
                self.set_sort(sort);
                None
            }
            Pick::Heading => None,
        }
    }

    /// Which of the page's menus is open now, so that its button stays lit.
    pub fn set_open(&mut self, menu: Option<Menu>) {
        self.open = menu;
        if menu.is_none() {
            self.opener = None;
        }
    }

    // ---- Layout ------------------------------------------------------------------------------

    /// Places everything for a window of this size. `p` measures the buttons' words; nothing is
    /// drawn.
    pub fn layout(&mut self, p: &mut Painter, w: f32, h: f32) {
        let frame = Frame::of(w, h);
        if frame != self.frame {
            let card = self.frame.card.w;
            self.frame = frame;
            if card != frame.card.w {
                self.rearrange(true);
            }
        }
        let card = frame.card;
        self.controls.clear();
        self.repair = self.damaged.then(|| repair_bar(p, card));
        let mut top = card.y + HEAD_H;
        if self.room > 0.0 {
            top += self.room + 8.0;
            if let Some((_, r)) = &mut self.repair {
                r.y = top;
            }
        }
        if let Some((bar, r)) = &self.repair {
            if let Some(action) = bar.action_rect(p, *r, 1) {
                self.controls.push((Part::Repair, action));
            }
            top = r.bottom() + 8.0;
        }
        self.body = Rect::new(card.x, top, card.w, (card.bottom() - top).max(0.0));
        self.lay_list();
        if self.items.is_empty() && !self.reading && self.query.is_none() {
            self.lay_empty(p);
        } else {
            self.lay_header(p);
            if self.query.is_some() && self.listed.is_empty() {
                let w = button::width(p, "Clear search", button::Kind::Secondary);
                let r = Rect::new(card.cx() - w / 2.0, self.middle() + 64.0, w, button::HEIGHT);
                self.controls.push((Part::ClearSearch, r));
            }
        }
        if let Some((track, _)) = self.scrollbar() {
            self.controls.push((Part::Scrollbar, track));
        }
        // A button the keyboard was on may be gone: the area's first takes its place.
        if let Some(focus) = self.focus
            && self.rect(focus).is_none()
        {
            let first = self.in_region(input::region_of(focus)).next();
            self.focus = first;
        }
    }

    /// How many programs the list shows, and whether the rest are behind "More…".
    fn programs_shown(&self) -> (usize, bool) {
        let Some(side) = self.frame.side else {
            return (0, false);
        };
        let room = side.bottom() - self.storage.height() - 8.0 - self.programs_top();
        let fits = (room / ROW_PITCH).floor().max(0.0) as usize;
        let all = self.counts.programs.len();
        if all <= fits {
            (all, false)
        } else {
            (fits.saturating_sub(1), fits > 0)
        }
    }

    fn programs_top(&self) -> f32 {
        TITLE_H + HEAD_CY - ROW_H / 2.0 + 5.0 * ROW_PITCH + 4.0 + 32.0
    }

    /// The programs in the list, by place in the counts: the first ones, with the chosen one in
    /// the last place when it is not among them.
    fn programs_listed(&self) -> Vec<usize> {
        let (n, _) = self.programs_shown();
        let mut listed: Vec<usize> = (0..n).collect();
        let chosen = self.filter.program.as_ref().and_then(|name| {
            self.counts
                .programs
                .iter()
                .position(|(other, _)| other == name)
        });
        if let (Some(chosen), Some(last)) = (chosen, listed.last_mut())
            && chosen >= n
        {
            *last = chosen;
        }
        listed
    }

    fn lay_list(&mut self) {
        let Some(side) = self.frame.side else {
            return;
        };
        let row = |y: f32| Rect::new(8.0, y, SIDE_W - 16.0, ROW_H);
        let top = TITLE_H + HEAD_CY - ROW_H / 2.0;
        for (i, kind) in Kind::EVERY.into_iter().enumerate() {
            let r = row(top + i as f32 * ROW_PITCH);
            self.controls.push((Part::Kind(kind), r));
        }
        let mut y = self.programs_top();
        for at in self.programs_listed() {
            self.controls.push((Part::Program(at), row(y)));
            y += ROW_PITCH;
        }
        if self.programs_shown().1 {
            self.controls.push((Part::MorePrograms, row(y)));
        }
        let foot = self.storage.height();
        self.controls.push((
            Part::Storage,
            Rect::new(8.0, side.bottom() - foot + 4.0, SIDE_W - 16.0, foot - 8.0),
        ));
    }

    fn lay_header(&mut self, p: &mut Painter) {
        let card = self.frame.card;
        let cy = card.y + HEAD_CY;
        let square = |x: f32| Rect::new(x, cy - 16.0, 32.0, 32.0);
        let mut right = card.right() - 16.0;

        let w = menu_button::menu_button_w(p, self.sort.label(), button::Kind::Subtle);
        self.title_bar.clear();
        if self.title_is_menu() {
            let w = p
                .measure(Face::Semibold, parts::T_TITLE, self.filter.title())
                .min(self.title_room());
            let x = card.x + self.frame.pad() - 8.0;
            let r = Rect::new(x, cy - 16.0, w + 8.0 + 26.0, 32.0);
            self.title_bar.push((Part::Title, r));
        }
        let sort = Rect::new(right - w, cy - 16.0, w, 32.0);
        self.title_bar.push((Part::Sort, sort));

        let bar = &mut self.choice_bar;
        bar.clear();
        bar.push((Part::Clear, square(card.x + 16.0)));
        let more = square(right - 32.0);
        let w = button::width_with_icon(p, "Copy", button::Kind::Primary);
        let copy = Rect::new(more.x - 4.0 - w, cy - 16.0, w, 32.0);
        right = copy.x - 8.0;
        let save = (card.w >= 640.0).then(|| {
            let w = button::width_with_icon(p, "Save as…", button::Kind::Secondary);
            Rect::new(right - w, cy - 16.0, w, 32.0)
        });
        right = save.map_or(right, |r| r.x - 8.0);
        let drag = Rect::new(right - parts::DRAG_W, cy - 16.0, parts::DRAG_W, 32.0);
        // From left to right: the way Tab goes.
        bar.push((Part::Star, square(drag.x - 8.0 - 64.0)));
        bar.push((Part::Delete, square(drag.x - 8.0 - 32.0)));
        bar.push((Part::Drag, drag));
        bar.extend(save.map(|r| (Part::SaveAs, r)));
        bar.push((Part::Copy, copy));
        bar.push((Part::More, more));

        self.controls.extend(if self.choice.is_empty() {
            &self.title_bar
        } else {
            &self.choice_bar
        });
    }

    /// Where the list has no room its rows are a menu under the header's title.
    fn title_is_menu(&self) -> bool {
        self.frame.side.is_none() && self.query.is_none() && !self.reading
    }

    fn title_room(&self) -> f32 {
        (self.frame.card.w - 220.0).max(60.0)
    }

    /// The middle line of what a page without tiles says.
    fn middle(&self) -> f32 {
        let card = self.frame.card;
        // In a low window the words still clear the header.
        (card.y + card.h * 0.44).max(self.body.y + 80.0)
    }

    fn lay_empty(&mut self, p: &mut Painter) {
        let y = self.empty_top().buttons;
        let shot = button::width_with_icon(p, "New screenshot", button::Kind::Primary);
        let record = button::width_with_icon(p, "Record", button::Kind::Secondary);
        let x = (self.frame.card.cx() - (shot + 8.0 + record) / 2.0).round();
        self.controls
            .push((Part::NewScreenshot, Rect::new(x, y - 16.0, shot, 32.0)));
        self.controls.push((
            Part::Record,
            Rect::new(x + shot + 8.0, y - 16.0, record, 32.0),
        ));
    }

    fn empty_top(&self) -> Empty {
        let card = self.frame.card;
        let logo = card.h >= 372.0;
        let foot = card.h >= 300.0;
        let lines = self.keys.len() as f32 * 34.0;
        let block = 254.0 + lines + if logo { 0.0 } else { -84.0 } - if foot { 0.0 } else { 24.0 };
        let top = (card.y + ((card.h - block) / 2.0).max(4.0)).round();
        let words = if logo { top } else { top - 84.0 };
        Empty {
            logo: logo.then_some(top + 36.0),
            words,
            keys: words + 176.0,
            buttons: words + 176.0 + lines + 28.0,
            foot: foot.then_some(words + 176.0 + lines + 64.0),
        }
    }

    fn scrollbar(&self) -> Option<(Rect, Rect)> {
        let area = Rect::new(
            self.body.x,
            self.body.y,
            self.body.w - 1.0,
            self.body.h - 2.0,
        );
        scrollbar(area, self.grid.height(), self.body.h, self.offset)
    }

    fn rect(&self, part: Part) -> Option<Rect> {
        self.controls
            .iter()
            .find(|(other, _)| *other == part)
            .map(|(_, r)| *r)
    }

    /// Where a tile's picture is on the screen.
    fn tile_rect(&self, at: usize) -> Option<Rect> {
        let t = self.grid.tile(at)?;
        Some(Rect::new(
            self.origin().0 + t.x,
            self.origin().1 + t.y,
            t.w,
            t.h,
        ))
    }

    /// The grid's own zero on the screen.
    fn origin(&self) -> (f32, f32) {
        (self.body.x + self.frame.pad(), self.body.y - self.offset)
    }

    /// The control under the pointer that has a tip.
    pub fn tip(&self) -> Option<Over<Part>> {
        let part = self.hot?;
        let text = match part {
            Part::Clear => "Clear the selection · Esc",
            Part::Star if self.all_starred(&self.selection()) => "Remove the star · S",
            Part::Star => "Star · S",
            Part::Delete => "Delete · Del",
            Part::Drag => "Drag out",
            Part::SaveAs => "Ctrl+S",
            Part::Copy => "Ctrl+C",
            Part::More | Part::TileMore(_) => "More",
            Part::TileCopy(_) => "Copy",
            Part::TileStar(at) if self.listed_item(at).is_some_and(|item| item.starred) => {
                "Remove the star"
            }
            Part::TileStar(_) => "Star",
            _ => return None,
        };
        let anchor = match part {
            Part::TileCopy(at) | Part::TileStar(at) | Part::TileMore(at) => {
                let r = self.tile_rect(at)?;
                quick_actions(r, at)
                    .into_iter()
                    .find(|(other, _)| *other == part)?
                    .1
            }
            _ => self.rect(part)?,
        };
        Some(Over {
            key: part,
            text: text.into(),
            anchor,
        })
    }

    /// What the pointer is on.
    pub fn under(&self) -> Option<Part> {
        self.hot
    }

    /// Whether the pointer is on something that is dragged out: the cursor is the open hand.
    pub fn grabs(&self) -> bool {
        self.hot == Some(Part::Drag)
    }
}

impl Page {
    /// What the page needs at this scale: the tiles in view first, then those a row beyond, and
    /// the picture on the drag chip.
    pub fn wanted(&self, scale: f32) -> Vec<Want> {
        if self.reading || self.listed.is_empty() {
            return Vec::new();
        }
        let (top, bottom) = (self.offset, self.offset + self.body.h);
        let seen = self.grid.visible(top, bottom);
        let near = self.grid.visible(top - AHEAD, bottom + AHEAD);
        let beyond = (seen.end..near.end).chain(near.start..seen.start);
        let chip = self.selection().first().copied();
        let listed = seen.clone().chain(beyond).map(|at| self.listed[at]);
        listed
            .chain(chip)
            .filter_map(|id| self.item(id))
            .filter(|item| !item.missing)
            .map(|item| want(item.id, item.aspect(), scale))
            .collect()
    }
}

/// The heights of the empty library's parts.
struct Empty {
    logo: Option<f32>,
    words: f32,
    keys: f32,
    buttons: f32,
    foot: Option<f32>,
}

impl Part {
    /// The tile it is, or lies over.
    fn tile(self) -> Option<usize> {
        match self {
            Part::Tile(at)
            | Part::Tick(at)
            | Part::TileCopy(at)
            | Part::TileStar(at)
            | Part::TileMore(at) => Some(at),
            _ => None,
        }
    }

    fn is_tile(self) -> bool {
        self.tile().is_some()
    }
}

/// The tick at a picture's top left.
fn tick_rect(r: Rect) -> Rect {
    Rect::new(r.x + 8.0, r.y + 8.0, 18.0, 18.0)
}

/// The quick actions at a picture's top right, from the right. A narrow tile has no star.
fn quick_actions(r: Rect, at: usize) -> Vec<(Part, Rect)> {
    let star = (r.w >= 150.0).then_some(Part::TileStar(at));
    [Some(Part::TileMore(at)), star, Some(Part::TileCopy(at))]
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(k, part)| {
            let x = r.right() - 32.0 - 30.0 * k as f32;
            (part, Rect::new(x, r.y + 6.0, 26.0, 26.0))
        })
        .collect()
}

fn repair_bar(p: &mut Painter, card: Rect) -> (InfoBar, Rect) {
    let bar = InfoBar::new(
        Severity::Warning,
        "Some history could not be read",
        "Captures listed here are safe. Repairing rewrites the journal and keeps a copy.",
    )
    .action_with(1, "Repair library", ActionKind::Secondary)
    .side_actions(true)
    .closable(false);
    let pad = if card.w < 600.0 { 16.0 } else { 24.0 };
    let w = card.w - 2.0 * pad;
    let h = bar.height(p, w);
    (bar, Rect::new(card.x + pad, card.y + HEAD_H, w, h))
}

/// The thumbnail a capture is asked for with, on a screen of this scale: whole, unless its shape
/// is one no tile has. It is also what the strip at a capture's left cuts its pictures from: they
/// are 104 wide and no higher than that, and nothing here is narrower.
pub(super) fn want(id: CaptureId, aspect: f32, scale: f32) -> Want {
    let height = (TILE_MAX * scale).ceil();
    let shapes = (SHAPES.0 * (1.0 - FILL), SHAPES.1 * (1.0 + FILL));
    Want {
        id,
        width: (height * aspect.clamp(shapes.0, shapes.1)).ceil() as u32,
        height: height as u32,
    }
}

/// Cuts a whole picture to the shape `want` asks for and scales it down to its size: the top of
/// a tall one, the middle of a wide one. A smaller picture keeps its own pixels.
pub(super) fn cut_thumbnail(whole: &Image, want: Want) -> Option<Image> {
    let part = cut(whole, want.width as f32 / want.height.max(1) as f32)?;
    if part.width > want.width || part.height > want.height {
        part.scaled(want.width.min(part.width), want.height.min(part.height))
    } else {
        Some(part)
    }
}

/// The part of a picture a tile of this shape shows.
fn cut(image: &Image, aspect: f32) -> Option<Image> {
    let (x, y, w, h) = rows::cut(image.width, image.height, aspect);
    let line = image.width as usize * 4;
    let mut rgba = Vec::with_capacity(w as usize * h as usize * 4);
    for row in y..y + h {
        let start = row as usize * line + x as usize * 4;
        rgba.extend_from_slice(image.rgba.get(start..start + w as usize * 4)?);
    }
    Image::new(w, h, rgba)
}
