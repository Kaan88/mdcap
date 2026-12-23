//! The dock: the one floating panel that holds the annotation tools, in the editor and under a
//! selection on the overlay (`docs/ui-design.md`, "Dock"; `docs/ui-design-overlay.md`, "After
//! the selection"). A row of tools, and beside it, in the same panel, a row of options for the
//! tool in use or the selected object.
//!
//! The caller builds a [`Spec`] of [`Item`]s from its own state, lays it out ([`Dock::layout`])
//! and keeps the answer: hit tests, tooltips, the accessibility tree and [`Dock::draw`] all read
//! the same rectangles, so a press and the picture cannot disagree. Layout needs no painter,
//! only the widths of the words.
//!
//! The tools' row stands at one place whether or not there are options, so choosing a tool
//! never moves the tools under the pointer. What does not fit goes behind a cell: tools behind
//! "More tools" (whose menu the caller shows, from [`Dock::behind_more`]), options behind "…"
//! (whose flyout is laid out and drawn here).

use mdshared_ui::controls::button::{self, Kind};
use mdshared_ui::cover;
use mdshared_ui::gfx::{Face, Painter, Rect, Rgb};
use mdshared_ui::glyph;
use mdshared_ui::overlay::Side as TipSide;
use mdshared_ui::theme::Palette;

use crate::look::{self, Cell, Ground, R_CARD, R_CELL, R_DOCK, R_OPTION};
use crate::toolbar::{Art, Item};

/// The height of the tools' row and the side of a tool's cell in it.
pub const TOOLS_H: f32 = 44.;
pub const CELL: f32 = 36.;
/// The height of the options' row and the side of an option's cell in it.
pub const OPTIONS_H: f32 = 40.;
pub const OPTION: f32 = 30.;
/// The dock's distance from the stage's bottom, and from a selection's inner edge.
pub const MARGIN: f32 = 16.;
/// The dock's distance from a selection it hangs on.
pub const HANG: f32 = 10.;

const PAD: f32 = 4.;
const ICON: f32 = 16.;
/// The gap between two groups, its line in the middle.
const GAP: f32 = 9.;
const COLOUR: f32 = 26.;
/// The space each side of the primary button.
const AROUND: f32 = 6.;
const EDGE: f32 = 8.;
const TEXT: f32 = 12.;
const NAME_X: f32 = 14.;
const NAME_GAP: f32 = 10.;
/// The room kept free at the options' right end.
const TAIL: f32 = 6.;
/// The flyout: a row's height, the names' column, its padding at the sides.
const ROW: f32 = 38.;
const NAMES: f32 = 72.;
const SIDES: f32 = 12.;

/// What a dock shows. Items are the toolbar's own.
#[derive(Clone, Debug, PartialEq)]
pub struct Spec<K> {
    /// The tool groups in order. In a narrow place the last ones go behind "More tools", one
    /// after the other; the first always stays.
    pub tools: Vec<Vec<Item<K>>>,
    pub more: More<K>,
    /// Undo and Redo: they always stay.
    pub history: Vec<Item<K>>,
    /// The options of the tool in use or of the selected object; none leaves the dock one row.
    pub options: Option<Options<K>>,
    /// The overlay's delivery, after the tools. It never folds.
    pub deliver: Option<Deliver<K>>,
}

/// The "More tools" cell. It is there while something is behind it, and shows the tool in use
/// when that is one of them.
#[derive(Clone, Debug, PartialEq)]
pub struct More<K> {
    pub key: K,
    /// The tools that are always behind it (Line, Measure, the colour picker).
    pub items: Vec<Item<K>>,
    /// Its menu is open.
    pub open: bool,
}

/// What the options row holds. A part with no items takes no room.
#[derive(Clone, Debug, PartialEq)]
pub struct Options<K> {
    /// The tool or the object the options change.
    pub name: String,
    pub colours: Vec<Item<K>>,
    /// "+": a colour that is not in the row.
    pub custom: Option<Item<K>>,
    pub widths: Vec<Item<K>>,
    /// The tool's own choices, each with the name it has in the flyout.
    pub choices: Vec<Choice<K>>,
    /// Duplicate, Send backward, Bring forward, Delete: only with an object selected.
    pub arrange: Vec<Item<K>>,
    /// The "…" cell's key, and whether its flyout is open.
    pub rest: K,
    pub open: bool,
}

/// One choice of a tool: Ends, Size, Style.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice<K> {
    pub name: String,
    pub items: Vec<Item<K>>,
}

/// The overlay's delivery: icons, the one accent button, and what follows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Deliver<K> {
    pub cells: Vec<Item<K>>,
    /// An [`Item::button`] whose `primary` is set.
    pub primary: Item<K>,
    pub tail: Vec<Item<K>>,
}

/// Where a dock goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Place {
    /// At the bottom of the editor's stage, centred.
    Stage(Rect),
    /// On a selection: under it, over it, or inside its bottom edge, wherever there is room for
    /// both rows, inside the display's work area.
    On { selection: Rect, work: Rect },
}

/// The side of its place a dock is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Under,
    Over,
    Inside,
}

/// The part of the dock an item is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Tool,
    /// The "More tools" cell.
    More,
    Option,
    /// The "…" cell of the options.
    Rest,
    /// In the flyout of the "…" cell.
    Flyout,
    Deliver,
}

/// An item where it was placed.
#[derive(Clone, Debug, PartialEq)]
pub struct Placed<K> {
    pub item: Item<K>,
    pub rect: Rect,
    pub part: Part,
    /// What it opens is open: the menu of "More tools", the flyout of "…".
    pub open: bool,
}

/// What a tooltip needs: its words, what it points at (as deep as the panel, so that it covers
/// none of it) and the side it goes on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tip<'a> {
    pub text: &'a str,
    pub anchor: Rect,
    pub side: TipSide,
}

/// How the dock is drawn now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct State<K> {
    /// The item under the pointer, the one a held press started on, the one with the keyboard.
    pub hover: Option<K>,
    pub pressed: Option<K>,
    pub focus: Option<K>,
    /// How far the options row has grown out of the tools' row, 0 to 1.
    pub grown: f32,
    /// The system's own contrast theme is on (the toolkit's two palettes are known without it).
    pub high_contrast: bool,
}

impl<K> Default for State<K> {
    fn default() -> Self {
        Self {
            hover: None,
            pressed: None,
            focus: None,
            grown: 1.,
            high_contrast: false,
        }
    }
}

/// The widths of an options row's parts, for [`options_fit`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Widths {
    /// The name's words.
    pub name: f32,
    /// How many colour cells there are, "+" included.
    pub colours: usize,
    pub widths: f32,
    pub choices: Vec<f32>,
    pub arrange: f32,
}

/// What of an options row shows; the rest is behind its "…" cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Shown {
    /// How many colour cells, and how many of the tool's own choices.
    pub colours: usize,
    pub choices: usize,
    pub widths: bool,
    pub arrange: bool,
}

/// What shows of the options in a row `w` wide. As the row narrows its parts leave in this
/// order: the tool's own choices from the last, the widths, the arranging buttons, then the
/// colours from the right, of which two always stay.
pub fn options_fit(w: f32, parts: &Widths) -> Shown {
    let after = |v: f32| if v > 0. { GAP + v } else { 0. };
    let fixed = NAME_X + parts.name + NAME_GAP + TAIL;
    let total = |shown: Shown| {
        fixed
            + shown.colours as f32 * COLOUR
            + if shown.widths {
                after(parts.widths)
            } else {
                0.
            }
            + parts.choices[..shown.choices]
                .iter()
                .map(|&v| after(v))
                .sum::<f32>()
            + if shown.arrange && parts.arrange > 0. {
                parts.arrange + TAIL
            } else {
                0.
            }
    };
    let mut shown = Shown {
        colours: parts.colours,
        choices: parts.choices.len(),
        widths: true,
        arrange: true,
    };
    if total(shown) <= w {
        return shown;
    }
    // From here on the "…" cell has its place.
    let w = w - OPTION - PAD;
    while total(shown) > w {
        if shown.choices > 0 {
            shown.choices -= 1;
        } else if shown.widths && parts.widths > 0. {
            shown.widths = false;
        } else if shown.arrange && parts.arrange > 0. {
            shown.arrange = false;
        } else if shown.colours > 2 {
            shown.colours -= 1;
        } else {
            break;
        }
    }
    shown
}

/// Options with their widths, and those that left the row under their part's name.
type Measured<K> = Vec<(Item<K>, f32)>;
type Left<K> = Vec<(String, Measured<K>)>;

/// The flyout of the "…" cell.
#[derive(Clone, Debug)]
struct Flyout {
    rect: Rect,
    names: Vec<(String, Rect)>,
}

/// A dock laid out.
#[derive(Clone, Debug)]
pub struct Dock<K> {
    side: Side,
    ground: Ground,
    rect: Rect,
    tools: Rect,
    options: Option<Rect>,
    name: Option<(String, Rect)>,
    placed: Vec<Placed<K>>,
    /// The lines between groups, with the row they are in.
    dividers: Vec<(Rect, Part)>,
    flyout: Option<Flyout>,
    behind: Vec<Item<K>>,
}

/// The width of a cell of the options, `words` wide when it shows words.
fn option_width(art: &Art, words: f32) -> f32 {
    match art {
        Art::Swatch(_) => COLOUR,
        Art::Text(_) | Art::Button { .. } => (words + 14.).round().max(OPTION),
        _ => OPTION,
    }
}

impl<K: Copy + PartialEq> Dock<K> {
    /// Lays `spec` out at `place`. `measure` answers the width of some words in a face and size:
    /// `|face, size, words| painter.measure(face, size, words)`.
    pub fn layout(
        spec: Spec<K>,
        place: Place,
        mut measure: impl FnMut(Face, f32, &str) -> f32,
    ) -> Self {
        let Spec {
            mut tools,
            more,
            mut history,
            options,
            deliver,
        } = spec;
        tools.retain(|group| !group.is_empty());
        let room = match place {
            Place::Stage(stage) => stage.w - 2. * MARGIN,
            Place::On { work, .. } => work.w - 2. * EDGE,
        };
        let mut tool_width = |item: &Item<K>| match &item.art {
            Art::Button {
                icon,
                label,
                primary,
            } => {
                let face = if *primary { Face::Semibold } else { Face::Ui };
                let lead = if icon.is_some() {
                    button::LEADING_ICON + button::LEADING_GAP
                } else {
                    0.
                };
                (measure(face, button::TEXT, label) + 2. * button::PAD).round() + lead
            }
            Art::Text(label) | Art::Caption(label) => {
                (measure(Face::Ui, TEXT, label) + 20.).round().max(CELL)
            }
            _ => CELL,
        };
        let deliver_w = deliver.as_ref().map_or(0., |d| {
            let cells = d.cells.iter().chain(&d.tail);
            GAP + cells.map(&mut tool_width).sum::<f32>() + 2. * AROUND + tool_width(&d.primary)
        });

        // Fold the last groups away until the rest fits; the first and the history stay.
        let mut behind = more.items;
        let mut widths: Vec<f32> = tools
            .iter()
            .map(|g| g.iter().map(&mut tool_width).sum())
            .collect();
        let history_w: f32 = history.iter().map(&mut tool_width).sum();
        let width = |widths: &[f32], behind: bool| {
            let more = if behind { CELL } else { 0. };
            let groups = widths.iter().copied().chain([more, history_w]);
            let (n, sum) = groups
                .filter(|&w| w > 0.)
                .fold((0, 0.), |(n, sum), w| (n + 1, sum + w));
            2. * PAD + sum + GAP * f32::max(n as f32 - 1., 0.) + deliver_w
        };
        while tools.len() > 1 && width(&widths, !behind.is_empty()) > room {
            widths.pop();
            behind.splice(0..0, tools.pop().unwrap_or_default());
        }
        let w = width(&widths, !behind.is_empty());

        // Where the panel is. Room is asked for both rows, so that a tool that has options
        // never makes the dock change sides.
        let has_options = options.is_some();
        let (side, ground, x, y) = match place {
            Place::Stage(stage) => (
                Side::Inside,
                Ground::Stage,
                (stage.cx() - w / 2.).round(),
                (stage.bottom() - MARGIN - TOOLS_H).round(),
            ),
            Place::On { selection, work } => {
                let need = HANG + TOOLS_H + OPTIONS_H + EDGE;
                let (side, y) = if selection.bottom() + need <= work.bottom() {
                    (Side::Under, selection.bottom() + HANG)
                } else if selection.y - need >= work.y {
                    (Side::Over, selection.y - HANG - TOOLS_H)
                } else {
                    let low = selection.bottom().min(work.bottom()) - MARGIN - TOOLS_H;
                    (Side::Inside, low.max(work.y + EDGE + OPTIONS_H))
                };
                let x = (selection.cx() - w / 2.)
                    .min(work.right() - EDGE - w)
                    .max(work.x + EDGE);
                (side, Ground::Desktop, x.round(), y.round())
            }
        };
        let row = Rect::new(x, y, w, TOOLS_H);
        let under = side == Side::Under;
        let options_row = has_options.then(|| {
            let y = if under {
                row.bottom()
            } else {
                row.y - OPTIONS_H
            };
            Rect::new(x, y, w, OPTIONS_H)
        });
        let mut dock = Self {
            side,
            ground,
            rect: options_row.map_or(row, |o| {
                Rect::new(x, o.y.min(row.y), w, TOOLS_H + OPTIONS_H)
            }),
            tools: row,
            options: options_row,
            name: None,
            placed: Vec::new(),
            dividers: Vec::new(),
            flyout: None,
            behind,
        };

        // The tools' row.
        let mut groups: Vec<(Vec<Item<K>>, Part)> =
            tools.into_iter().map(|g| (g, Part::Tool)).collect();
        if !dock.behind.is_empty() {
            let used = dock.behind.iter().find(|item| item.on);
            let icon = match used.map(|item| &item.art) {
                Some(&Art::Icon(icon)) => icon,
                _ => glyph::MORE,
            };
            let cell = Item::icon(more.key, icon, "More tools").on(used.is_some());
            groups.push((vec![cell], Part::More));
        }
        if !history.is_empty() {
            groups.push((std::mem::take(&mut history), Part::Tool));
        }
        let mut x = row.x + PAD;
        for (i, (group, part)) in groups.into_iter().enumerate() {
            if i > 0 {
                x = dock.divide(x, row, Part::Tool);
            }
            for item in group {
                x = dock.put(item, x, row, part, &mut tool_width);
            }
        }
        if let Some(cell) = dock.placed.iter_mut().find(|p| p.part == Part::More) {
            cell.open = more.open;
        }
        if let Some(Deliver {
            cells,
            primary,
            tail,
        }) = deliver
        {
            x = dock.divide(x, row, Part::Deliver);
            for item in cells {
                x = dock.put(item, x, row, Part::Deliver, &mut tool_width);
            }
            x = dock.put(primary, x + AROUND, row, Part::Deliver, &mut tool_width) + AROUND;
            for item in tail {
                x = dock.put(item, x, row, Part::Deliver, &mut tool_width);
            }
        }
        if let (Some(options), Some(row)) = (options, options_row) {
            let area = match place {
                Place::Stage(stage) => stage,
                Place::On { work, .. } => work,
            };
            dock.lay_options(options, row, area, &mut measure);
        }
        dock
    }

    /// Notes the line of the gap that starts at `x` and answers where the next group starts.
    fn divide(&mut self, x: f32, row: Rect, part: Part) -> f32 {
        let (h, over) = match part {
            Part::Option => (18., !self.under()),
            _ => (20., false),
        };
        let line = Rect::new(x + 4., middle(row, over) - h / 2., 1., h);
        self.dividers.push((line, part));
        x + GAP
    }

    fn put(
        &mut self,
        item: Item<K>,
        x: f32,
        row: Rect,
        part: Part,
        width: &mut impl FnMut(&Item<K>) -> f32,
    ) -> f32 {
        let w = width(&item);
        let h = if matches!(item.art, Art::Button { .. }) {
            button::HEIGHT
        } else {
            CELL
        };
        let rect = Rect::new(x, row.cy() - h / 2., w, h);
        self.add(item, rect, part);
        x + w
    }

    fn lay_options(
        &mut self,
        options: Options<K>,
        row: Rect,
        area: Rect,
        measure: &mut impl FnMut(Face, f32, &str) -> f32,
    ) {
        let Options {
            name,
            colours,
            custom,
            widths,
            choices,
            arrange,
            rest,
            open,
        } = options;
        let mut width = |item: &Item<K>| {
            let words = match &item.art {
                Art::Text(label) | Art::Button { label, .. } => measure(Face::Ui, TEXT, label),
                _ => 0.,
            };
            option_width(&item.art, words)
        };
        // Every option with its width, so that the row and the flyout agree.
        let sized = |items: Vec<Item<K>>, width: &mut dyn FnMut(&Item<K>) -> f32| {
            items
                .into_iter()
                .map(|item| {
                    let w = width(&item);
                    (item, w)
                })
                .collect::<Vec<_>>()
        };
        let sum = |items: &[(Item<K>, f32)]| items.iter().map(|(_, w)| w).sum::<f32>();
        let mut colours: Vec<_> = sized(colours, &mut width);
        colours.extend(custom.map(|item| (item, COLOUR)));
        let widths = sized(widths, &mut width);
        let mut choices: Vec<(String, Vec<_>)> = choices
            .into_iter()
            .filter(|c| !c.items.is_empty())
            .map(|c| (c.name, sized(c.items, &mut width)))
            .collect();
        let arrange = sized(arrange, &mut width);
        let name_w = measure(Face::Ui, TEXT, &name);
        let shown = options_fit(
            row.w,
            &Widths {
                name: name_w,
                colours: colours.len(),
                widths: sum(&widths),
                choices: choices.iter().map(|(_, items)| sum(items)).collect(),
                arrange: sum(&arrange),
            },
        );

        // The chosen colour stays: it takes the last place left when its own is gone.
        let mut left_colours = colours.split_off(shown.colours);
        if let Some(at) = left_colours.iter().position(|(item, _)| item.on)
            && let Some(last) = colours.last_mut()
        {
            std::mem::swap(last, &mut left_colours[at]);
            let back = left_colours.remove(at);
            left_colours.insert(0, back);
        }
        let mut left: Left<K> = Vec::new();
        if !left_colours.is_empty() {
            left.push(("Colour".into(), left_colours));
        }
        let mut groups = Vec::new();
        if !widths.is_empty() {
            if shown.widths {
                groups.push(widths);
            } else {
                left.push(("Width".into(), widths));
            }
        }
        let gone = choices.split_off(shown.choices);
        groups.extend(choices.into_iter().map(|(_, items)| items));
        left.extend(gone);
        let mut ending = Vec::new();
        if shown.arrange {
            ending = arrange;
        } else if !arrange.is_empty() {
            left.push(("Arrange".into(), arrange));
        }

        let cy = middle(row, !self.under());
        let cell = |x: f32, w: f32| Rect::new(x, cy - OPTION / 2., w, OPTION);
        let mut x = row.x + NAME_X;
        // Room for the name: all it needs, less only when two colours would not fit beside it.
        let after = colours.len() as f32 * COLOUR + if left.is_empty() { 0. } else { OPTION + PAD };
        let name_w = name_w.min((row.w - NAME_X - NAME_GAP - TAIL - after).max(0.));
        self.name = Some((name, Rect::new(x, cy - 10., name_w, 20.)));
        x += name_w + NAME_GAP;
        let mut first = colours.is_empty();
        for (item, w) in colours {
            self.add(item, cell(x, w), Part::Option);
            x += w;
        }
        for group in groups {
            if !first {
                x = self.divide(x, row, Part::Option);
            }
            first = false;
            for (item, w) in group {
                self.add(item, cell(x, w), Part::Option);
                x += w;
            }
        }
        let mut right = row.right() - PAD;
        let mut anchor = None;
        if !left.is_empty() {
            let r = cell(right - OPTION, OPTION);
            anchor = Some(r);
            right = r.x;
        }
        if !ending.is_empty() {
            if anchor.is_some() {
                self.dividers
                    .push((Rect::new(right - 3., cy - 9., 1., 18.), Part::Option));
                right -= TAIL;
            }
            let mut x = right - sum(&ending);
            for (item, w) in ending {
                self.add(item, cell(x, w), Part::Option);
                x += w;
            }
        }
        if let Some(anchor) = anchor {
            let item = Item::icon(rest, glyph::MORE, "More options");
            self.placed.push(Placed {
                item,
                rect: anchor,
                part: Part::Rest,
                open,
            });
            if open {
                self.lay_flyout(left, anchor, area);
            }
        }
    }

    fn add(&mut self, item: Item<K>, rect: Rect, part: Part) {
        self.placed.push(Placed {
            item,
            rect,
            part,
            open: false,
        });
    }

    /// Each part that left as a row of its own, on the side of the "…" cell away from the
    /// tools, or on the other when there is no room there.
    fn lay_flyout(&mut self, left: Left<K>, anchor: Rect, area: Rect) {
        let cells = left
            .iter()
            .map(|(_, items)| items.iter().map(|(_, w)| w).sum::<f32>())
            .fold(0., f32::max);
        let w = NAMES + cells + 2. * SIDES;
        let h = left.len() as f32 * ROW + 2. * PAD;
        let x = (anchor.right() - w)
            .min(area.right() - EDGE - w)
            .max(area.x + EDGE)
            .round();
        let (above, below) = (anchor.y - EDGE - h, anchor.bottom() + EDGE);
        let y = if self.under() && below + h <= area.bottom() || above < area.y {
            below
        } else {
            above
        };
        let rect = Rect::new(x, y.round(), w, h);
        let mut names = Vec::new();
        for (i, (name, items)) in left.into_iter().enumerate() {
            let cy = rect.y + PAD + (i as f32 + 0.5) * ROW;
            names.push((
                name,
                Rect::new(rect.x + SIDES + 2., cy - 10., NAMES - 6., 20.),
            ));
            let mut x = rect.x + SIDES + NAMES;
            for (item, w) in items {
                let r = Rect::new(x, cy - OPTION / 2., w, OPTION);
                self.add(item, r, Part::Flyout);
                x += w;
            }
        }
        self.flyout = Some(Flyout { rect, names });
    }

    fn under(&self) -> bool {
        self.side == Side::Under
    }

    /// The whole panel.
    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// The tools' row and the options' row of the panel.
    pub fn rows(&self) -> (Rect, Option<Rect>) {
        (self.tools, self.options)
    }

    /// The side of the selection it hangs on; always inside on a stage.
    pub fn side(&self) -> Side {
        self.side
    }

    /// The open flyout of the "…" cell.
    pub fn flyout(&self) -> Option<Rect> {
        self.flyout.as_ref().map(|f| f.rect)
    }

    /// Everything the dock can touch, shadows included: the part to repaint, or its sprite.
    pub fn bounds(&self) -> Rect {
        let b = look::panel_bounds(self.rect, self.ground);
        self.flyout.as_ref().map_or(b, |f| {
            let f = look::panel_bounds(f.rect, self.ground);
            let (x, y) = (b.x.min(f.x), b.y.min(f.y));
            Rect::new(
                x,
                y,
                b.right().max(f.right()) - x,
                b.bottom().max(f.bottom()) - y,
            )
        })
    }

    /// Whether a point is on the panel or its flyout: a press there that hits no item does
    /// nothing, and never reaches the picture.
    pub fn contains(&self, x: f32, y: f32) -> bool {
        self.rect.contains(x, y) || self.flyout().is_some_and(|f| f.contains(x, y))
    }

    /// The usable item at a point. The flyout covers what is under it.
    pub fn hit(&self, x: f32, y: f32) -> Option<K> {
        let over = self.flyout().is_some_and(|f| f.contains(x, y));
        self.placed
            .iter()
            .filter(|p| (p.part == Part::Flyout) == over)
            .find(|p| p.item.enabled && p.rect.contains(x, y))
            .and_then(|p| p.item.key)
    }

    /// The item named `key` and where it is. A tool behind "More tools" is not on the dock.
    pub fn item(&self, key: K) -> Option<(&Item<K>, Rect)> {
        self.placed
            .iter()
            .find(|p| p.item.key == Some(key))
            .map(|p| (&p.item, p.rect))
    }

    /// Every item placed, in reading order of its row.
    pub fn items(&self) -> impl Iterator<Item = &Placed<K>> {
        self.placed.iter()
    }

    /// The tools behind "More tools", for its menu: those that did not fit, then its own.
    pub fn behind_more(&self) -> &[Item<K>] {
        &self.behind
    }

    /// The tooltip of an item, away from the selection: above the dock, or below one that hangs
    /// under its selection. For `Bubble::tip_beside`.
    pub fn tip(&self, key: K) -> Option<Tip<'_>> {
        let p = self.placed.iter().find(|p| p.item.key == Some(key))?;
        if p.item.tip.is_empty() {
            return None;
        }
        let panel = match &self.flyout {
            Some(f) if p.part == Part::Flyout => f.rect,
            _ => self.rect,
        };
        Some(Tip {
            text: &p.item.tip,
            anchor: Rect::new(p.rect.x, panel.y, p.rect.w, panel.h),
            side: if self.under() {
                TipSide::Below
            } else {
                TipSide::Above
            },
        })
    }

    /// The panel alone, which stays while what is on it changes: all of it, without a flyout.
    pub fn draw_ground(&self, p: &mut Painter, pal: &Palette, high_contrast: bool) {
        let hc = look::high_contrast(pal, high_contrast);
        look::panel(p, pal, self.rect, R_DOCK, self.ground, hc);
    }

    /// Draws the dock and its flyout.
    pub fn draw(&self, p: &mut Painter, pal: &Palette, state: &State<K>) {
        let grown = if state.grown.is_finite() {
            state.grown.clamp(0., 1.)
        } else {
            1.
        };
        let hc = look::high_contrast(pal, state.high_contrast);
        let part = OPTIONS_H * (1. - grown);
        let panel = match self.options {
            Some(_) if self.under() => {
                Rect::new(self.rect.x, self.rect.y, self.rect.w, self.rect.h - part)
            }
            Some(_) => Rect::new(
                self.rect.x,
                self.rect.y + part,
                self.rect.w,
                self.rect.h - part,
            ),
            None => self.rect,
        };
        look::panel(p, pal, panel, R_DOCK, self.ground, hc);
        self.draw_content(p, pal, state, panel, grown);
    }

    /// Everything on the panel, for one that [`Dock::draw_ground`] drew.
    pub fn draw_on_ground(&self, p: &mut Painter, pal: &Palette, state: &State<K>) {
        self.draw_content(p, pal, state, self.rect, 1.);
    }

    fn draw_content(
        &self,
        p: &mut Painter,
        pal: &Palette,
        state: &State<K>,
        panel: Rect,
        grown: f32,
    ) {
        let hc = look::high_contrast(pal, state.high_contrast);
        if let Some(row) = self.options.filter(|_| grown > 0.) {
            // The row is uncovered as the panel grows, and fades in with it.
            let old = p.clip(panel);
            let under = (grown < 1.).then(|| p.snapshot(row));
            let y = if self.under() { row.y } else { row.bottom() };
            let line = Rect::new(row.x + 1., y, row.w - 2., p.px());
            p.fill(line, pal.popup_line);
            if let Some((name, r)) = &self.name {
                p.text(Face::Ui, TEXT, r.x, r.cy(), name, pal.muted, r.w + 2.);
            }
            self.draw_items(p, pal, state, hc, |part| {
                matches!(part, Part::Option | Part::Rest)
            });
            if let Some(under) = under {
                p.fade(&under, grown);
            }
            p.restore(old);
        }
        self.draw_items(p, pal, state, hc, |part| {
            matches!(part, Part::Tool | Part::More | Part::Deliver)
        });
        if let Some(flyout) = &self.flyout {
            look::panel(p, pal, flyout.rect, R_CARD, self.ground, hc);
            for (name, r) in &flyout.names {
                p.text(Face::Ui, TEXT, r.x, r.cy(), name, pal.muted, r.w);
            }
            self.draw_items(p, pal, state, hc, |part| part == Part::Flyout);
        }
    }

    fn draw_items(
        &self,
        p: &mut Painter,
        pal: &Palette,
        state: &State<K>,
        hc: bool,
        wanted: impl Fn(Part) -> bool,
    ) {
        for (r, _) in self.dividers.iter().filter(|(_, part)| wanted(*part)) {
            look::divider(p, pal, r.x, r.y, r.h);
        }
        for placed in self.placed.iter().filter(|placed| wanted(placed.part)) {
            draw_item(p, pal, placed, state, hc);
        }
    }
}

/// The centre line of a row. The options over the tools stand a pixel lower, clear of the
/// panel's round corners.
fn middle(row: Rect, options_over: bool) -> f32 {
    row.cy() + if options_over { 1. } else { 0. }
}

fn draw_item<K: Copy + PartialEq>(
    p: &mut Painter,
    pal: &Palette,
    placed: &Placed<K>,
    state: &State<K>,
    hc: bool,
) {
    let Placed { item, rect: r, .. } = placed;
    let is = |key: Option<K>| item.enabled && key.is_some() && key == item.key;
    let (hovered, focused) = (is(state.hover), is(state.focus));
    let pressed = hovered && is(state.pressed);
    let in_tools = matches!(placed.part, Part::Tool | Part::More | Part::Deliver);
    if let Art::Button {
        icon,
        label,
        primary,
    } = &item.art
        && in_tools
    {
        let kind = if *primary {
            Kind::Primary
        } else {
            Kind::Subtle
        };
        let look = button::Look {
            hovered,
            pressed,
            focused,
            disabled: !item.enabled,
            high_contrast: hc,
            ..Default::default()
        };
        button::draw_with_icon(p, pal, *r, *icon, label, kind, look);
        return;
    }
    let radius = if in_tools { R_CELL } else { R_OPTION };
    let swatch = matches!(item.art, Art::Swatch(_));
    let cell = if !item.enabled {
        Cell::Off
    } else if item.on && !swatch {
        Cell::On
    } else if pressed || placed.open {
        Cell::Pressed
    } else if hovered {
        Cell::Hover
    } else {
        Cell::Rest
    };
    let ink = look::cell(p, pal, *r, radius, cell, hc);
    match &item.art {
        Art::Icon(icon) => {
            // "+" is a quieter, smaller mark among the colours.
            let custom = !in_tools && r.w == COLOUR;
            let (size, ink) = if custom && cell != Cell::Off {
                (14., pal.muted)
            } else {
                (ICON, ink)
            };
            p.icon(icon, size, r.cx(), r.cy(), ink);
        }
        Art::Swatch(colour) => draw_swatch(p, pal, *r, *colour, item.on),
        Art::Weight(width) => {
            let h = width.clamp(1., 10.);
            p.rbox(Rect::new(r.cx() - 8., r.cy() - h / 2., 16., h), h / 2., ink);
        }
        Art::Text(label) | Art::Caption(label) | Art::Button { label, .. } => {
            p.text_center(Face::Ui, TEXT, *r, label, ink);
        }
    }
    if focused {
        // On a cell filled with the highlight the ring is drawn in what reads on it.
        let c = if hc && cell == Cell::On {
            pal.on_accent
        } else {
            pal.accent
        };
        look::focus_ring(p, *r, radius, c);
    }
}

/// A colour: a disc, ringed in the accent when it is the chosen one, with an edge of its own
/// where it would be lost in the panel.
fn draw_swatch(p: &mut Painter, pal: &Palette, r: Rect, colour: Rgb, on: bool) {
    let (x, y) = (r.cx(), r.cy());
    if on {
        p.ring(x, y, 11., 1.5, pal.accent, 1.);
    }
    look::dot(p, x, y, 8., colour);
    if cover::contrast(colour, pal.popup) < 1.35 {
        p.ring(x, y, 7.5, 1., pal.popup_line, 1.);
    }
}

#[cfg(test)]
#[path = "dock_tests.rs"]
pub(crate) mod tests;
