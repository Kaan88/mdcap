//! The overlay's controls: the mode bar while aiming, the dock or the text bar on a selection,
//! and the menus they open.
//!
//! They are laid out when the overlay paints, and the pointer is matched against those same
//! rectangles. The overlay's windows never have the focus, so keys arrive as the registered
//! hotkeys and an open menu is given the few it needs here.

use mdcap_capture::{Event, HINT_FREEFORM, Key};
use mdcap_draw::{
    Draw,
    bar::{Bar, Fill, Ink, Part},
    chooser::{Choice, Choose, choices, chooser},
    dock::{self, Deliver, Dock, Place, Side, Spec, Tip},
    icons,
    look::AMBER,
    modes::{Mode, Modes},
    scene::Screen,
    spoken,
    toolbar::Item,
};
use mdcap_model::geom::Pt;
use mdshared_ui::gfx::{Face, Rect as BoxRect};
use mdshared_ui::glyph;
use mdshared_ui::menu::{self, Menu};

use super::{
    Aim,
    annotate::{Edit, TextView},
};
use crate::annotation::{Command, DockKey, Tool};
use crate::recognise::TextCommand;

/// A control of the overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Control {
    Mode(Mode),
    Dock(DockKey),
    Copy,
    Save,
    More,
    Close,
    /// An item of the text bar.
    Text(TextCommand),
    TextMore,
    /// What a recording is made with.
    Record(Choose),
}

/// Whose overlay this is, with what its controls show.
pub(super) enum Host<'a> {
    Shot(&'a Edit),
    /// The recording picker: the choices in force, and whether Keep HDR is one.
    Record {
        options: mdcap_model::recording::Options,
        hdr: bool,
    },
}

impl<'a> Host<'a> {
    pub fn edit(&self) -> Option<&'a Edit> {
        match self {
            Self::Shot(edit) => Some(edit),
            Self::Record { .. } => None,
        }
    }
}

/// A row of a menu.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Row {
    AnySize,
    /// A preset by its place in the list, from 0.
    Preset(usize),
    LastRegion,
    EditSizes,
    /// Seconds to wait; 0 is none.
    Delay(u32),
    Command(Command),
    CopyFile,
    /// Scroll what is selected and join it to one page.
    Scroll,
    Edit,
    Discard,
    /// What the recording is made with, in the picker.
    Record(Choice),
}

/// The delays the bar offers, in seconds.
const DELAYS: [u32; 4] = [0, 3, 5, 10];

/// What the pointer or a key asked for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Asked {
    Control(Control),
    Row(Row),
}

/// What became of an event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Answer {
    /// It is not for the controls.
    Pass,
    /// It ends here; the overlay paints.
    Taken,
    Asked(Asked),
}

/// The panel that is up, where it was painted.
pub(super) enum Body {
    Bar(Bar<Control>),
    Dock(Box<Dock<Control>>),
}

pub(super) struct Panel {
    pub screen: Screen,
    pub body: Body,
}

impl Panel {
    pub fn rect(&self) -> BoxRect {
        match &self.body {
            Body::Bar(bar) => bar.rect(),
            Body::Dock(dock) => dock.rect(),
        }
    }

    fn contains(&self, at: Pt) -> bool {
        let (x, y) = self.screen.point(at);
        self.screen.rect.contains(at)
            && match &self.body {
                Body::Bar(bar) => bar.contains(x, y),
                Body::Dock(dock) => dock.contains(x, y),
            }
    }

    fn hit(&self, at: Pt) -> Option<Control> {
        let (x, y) = self.screen.point(at);
        match &self.body {
            Body::Bar(bar) => bar.hit(x, y),
            Body::Dock(dock) => dock.hit(x, y),
        }
    }

    /// The control under a point, also one that cannot be used: it has its tooltip.
    fn over(&self, at: Pt) -> Option<Control> {
        let (x, y) = self.screen.point(at);
        match &self.body {
            Body::Bar(bar) => bar.over(x, y),
            Body::Dock(dock) => dock
                .items()
                .find(|placed| placed.rect.contains(x, y))
                .and_then(|placed| placed.item.key)
                .or_else(|| dock.hit(x, y)),
        }
    }

    pub fn item(&self, control: Control) -> Option<BoxRect> {
        match &self.body {
            Body::Bar(bar) => bar.item(control),
            Body::Dock(dock) => dock.item(control).map(|(_, r)| r),
        }
    }

    pub fn tip(&self, control: Control) -> Option<Tip<'_>> {
        match &self.body {
            Body::Bar(bar) => bar.tip(control),
            Body::Dock(dock) => dock.tip(control),
        }
    }

    /// The side its menus and tooltips go to: up, or down.
    fn opens_up(&self) -> bool {
        match &self.body {
            Body::Bar(bar) => bar.opens_up(),
            Body::Dock(dock) => dock.side() != Side::Under,
        }
    }
}

/// An open menu, with the control that opened it.
pub(super) struct Open {
    pub from: Control,
    pub screen: Screen,
    pub menu: Menu<Row>,
    placed: bool,
    /// Counts the changes of its highlight, which is all that changes in it.
    pub turn: u32,
}

/// How much of the overlay may be drawn yet. The first frame shows only what needs no fonts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Stage {
    #[default]
    First,
    /// Words and the loupe.
    Words,
    /// The mode bar too, however much it has faded in.
    Bar(u8),
}

impl Stage {
    pub const FULL: Self = Self::Bar(255);
}

/// When the first words may be drawn. Input that is there before that is dealt with first.
const WORDS_AFTER_MS: u32 = 12;
/// When the mode bar begins to show after the first frame, and how long that takes.
const BAR_AFTER_MS: u32 = 120;
const BAR_FADE_MS: u32 = 120;

/// Something that comes up by itself where the pointer may already rest. A press there was meant
/// for what was there before, so it does not count as pointed at until the pointer has been
/// somewhere else.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Arrival {
    clear: bool,
}

impl Arrival {
    /// Takes in where the pointer is, on it or not. Answers whether it may be used now.
    pub fn clear(&mut self, on_it: bool) -> bool {
        self.clear |= !on_it;
        self.clear
    }
}

#[derive(Default)]
pub(super) struct Chrome {
    pub stage: Stage,
    /// The delay this picture was taken after, in seconds.
    pub delay: Option<u32>,
    pub panel: Option<Panel>,
    pub open: Option<Open>,
    /// The options' "…" flyout is open.
    flyout: bool,
    pub hover: Option<Control>,
    pub pressed: Option<Control>,
    /// A press on a panel's own surface: it and its drag stay here.
    idle: bool,
    /// The display the mode bar comes up on, and whether it may show there yet: it is on the
    /// screen without being asked for.
    arrival: Option<(mdcap_model::geom::Rect, Arrival)>,
}

/// What of the controls may show now.
#[derive(Clone, Copy)]
pub(super) struct Shows {
    /// The mode bar.
    pub modes: bool,
    /// The dock or the text bar.
    pub dock: bool,
}

impl Chrome {
    /// The controls of an overlay that came after a delay, or at once.
    pub fn after(delay: Option<u32>) -> Self {
        Self {
            delay,
            ..Self::default()
        }
    }

    /// Moves on to what may be drawn `elapsed` ms after the first frame. Answers whether that
    /// is more than before, and when to ask again.
    pub fn advance(&mut self, elapsed: u32, still: bool) -> (bool, Option<u32>) {
        let stage = if elapsed < WORDS_AFTER_MS {
            Stage::First
        } else if elapsed < BAR_AFTER_MS {
            Stage::Words
        } else if still || elapsed >= BAR_AFTER_MS + BAR_FADE_MS {
            Stage::FULL
        } else {
            let part = (elapsed - BAR_AFTER_MS + 16) * 255 / BAR_FADE_MS;
            Stage::Bar(part.min(255) as u8)
        };
        let next = match stage {
            Stage::FULL => None,
            Stage::Bar(_) => Some(16),
            Stage::Words => Some(BAR_AFTER_MS - elapsed),
            Stage::First => Some(WORDS_AFTER_MS - elapsed),
        };
        let more = stage > self.stage;
        self.stage = self.stage.max(stage);
        (more, next)
    }

    /// Lays out what is up now. Everything after this, painting and the pointer, reads it.
    pub fn lay(&mut self, aim: &Aim<'_>, host: &Host<'_>, draw: &mut Draw, shows: Shows) {
        self.panel = self.panel_for(aim, host, draw, shows);
        self.hold_back_modes(aim.pointer);
        let from = |panel: &Panel, open: &Open| {
            panel.screen == open.screen && panel.item(open.from).is_some()
        };
        let stays = self
            .open
            .as_ref()
            .zip(self.panel.as_ref())
            .is_some_and(|(open, panel)| from(panel, open));
        if !stays {
            self.open = None;
        }
        if let Some(open) = &mut self.open
            && !open.placed
        {
            draw.place_menu(&open.screen, &mut open.menu);
            open.placed = true;
        }
        if self.panel.is_none() {
            (self.pressed, self.idle, self.flyout) = (None, false, false);
        }
        self.point(aim.pointer);
    }

    /// Keeps the mode bar away from a display for as long as the pointer has not left the place
    /// where it goes.
    fn hold_back_modes(&mut self, pointer: Pt) {
        let modes = self.panel.as_ref().filter(|panel| {
            let Body::Bar(bar) = &panel.body else {
                return false;
            };
            bar.item(Control::Mode(Mode::Region)).is_some()
        });
        let Some(panel) = modes else {
            self.arrival = None;
            return;
        };
        let (place, on_it) = (panel.screen.rect, panel.contains(pointer));
        let same = self.arrival.filter(|(rect, _)| *rect == place);
        let (_, arrival) = self
            .arrival
            .insert(same.unwrap_or((place, Arrival::default())));
        if !arrival.clear(on_it) {
            self.panel = None;
        }
    }

    fn panel_for(
        &self,
        aim: &Aim<'_>,
        host: &Host<'_>,
        draw: &mut Draw,
        shows: Shows,
    ) -> Option<Panel> {
        if aim.dragging() {
            return None;
        }
        let Some(rect) = aim.selection.rect() else {
            if !shows.modes || self.stage < Stage::Bar(0) {
                return None;
            }
            let screen = aim.screen_at(aim.pointer)?;
            let bar = self
                .modes(aim, host.edit().is_none())
                .layout(screen.area(), |f, s, t| draw.measure(screen.dpi, f, s, t));
            return Some(Panel {
                screen,
                body: Body::Bar(bar.map(Control::Mode)),
            });
        };
        if !shows.dock {
            return None;
        }
        let screen = aim.screen(&aim.control_display(rect)?);
        let on = screen.logical(rect.intersect(screen.rect).unwrap_or(rect));
        let measure = |f: Face, s: f32, t: &str| draw.measure(screen.dpi, f, s, t);
        let edit = match host {
            Host::Shot(edit) => edit,
            Host::Record { options, hdr } => {
                let bar = chooser(options, *hdr, screen.work().w - 16., measure)?;
                let bar = bar.map(Control::Record).on(on, screen.work(), 0.);
                return Some(Panel {
                    screen,
                    body: Body::Bar(bar),
                });
            }
        };
        let body = if let Some(view) = edit.text_view() {
            Body::Bar(text_bar(&view, screen.work().w - 16., measure).on(on, screen.work(), 0.))
        } else {
            let open = self.open.as_ref().map(|open| open.from);
            let place = Place::On {
                selection: on,
                work: screen.work(),
            };
            Body::Dock(Box::new(Dock::layout(
                spec(edit, open, self.flyout),
                place,
                measure,
            )))
        };
        Some(Panel { screen, body })
    }

    fn modes(&self, aim: &Aim<'_>, video: bool) -> Modes {
        Modes {
            mode: if aim.drawing() {
                Mode::Freeform
            } else if aim.scrolling {
                Mode::Scroll
            } else if aim.whole_windows {
                Mode::Window
            } else {
                Mode::Region
            },
            size: aim.armed_size(),
            delay: self.delay.map(|s| format!("{s} s")),
            video,
        }
    }

    /// Whether the pointer is on a control's surface, where nothing of the picture is aimed at.
    pub fn covers(&self, at: Pt) -> bool {
        self.panel.as_ref().is_some_and(|panel| panel.contains(at)) || self.menu_at(at)
    }

    fn menu_at(&self, at: Pt) -> bool {
        self.open.as_ref().is_some_and(|open| {
            let (x, y) = open.screen.point(at);
            open.menu.contains(x, y)
        })
    }

    fn point(&mut self, at: Pt) {
        let in_menu = self.menu_at(at);
        self.hover = self
            .panel
            .as_ref()
            .filter(|panel| !in_menu && panel.contains(at))
            .and_then(|panel| panel.over(at));
    }

    /// What a screen reader finds here: the panel, a bar called `title`, and an open menu.
    pub fn spoken(&self, title: &str) -> Vec<(mdcap_model::geom::Rect, String)> {
        let panel = self.panel.as_ref().map(|panel| {
            let words = match &panel.body {
                Body::Bar(bar) => spoken::bar(title, bar),
                Body::Dock(dock) => spoken::dock(spoken::TOOLS, dock),
            };
            (panel.screen.device(panel.rect()), words)
        });
        let menu = self.open.as_ref().map(|open| {
            let place = open.screen.device(open.menu.rect());
            (place, spoken::menu(&open.menu))
        });
        panel.into_iter().chain(menu).collect()
    }

    /// Whether a press on the controls is held.
    pub fn held(&self) -> bool {
        self.pressed.is_some() || self.idle
    }

    /// Gives the controls an event. `aim` only has its pointer moved.
    pub fn event(&mut self, event: Event, aim: &mut Aim<'_>, host: &Host<'_>) -> Answer {
        if self.open.is_some()
            && let Some(answer) = self.menu_event(event, aim)
        {
            return answer;
        }
        match event {
            Event::Down(at, _) if self.panel.as_ref().is_some_and(|p| p.contains(at)) => {
                aim.pointer = at;
                self.point(at);
                self.pressed = self.panel.as_ref().and_then(|panel| panel.hit(at));
                self.idle = self.pressed.is_none();
                if self.pressed == Some(Control::Dock(DockKey::Do(Command::Drag))) {
                    // The shell's drag takes the held button over.
                    self.pressed = None;
                    let drag = Control::Dock(DockKey::Do(Command::Drag));
                    return Answer::Asked(Asked::Control(drag));
                }
                Answer::Taken
            }
            Event::Move(at, _, held) if self.held() => {
                aim.pointer = at;
                self.point(at);
                if !held {
                    (self.pressed, self.idle) = (None, false);
                }
                Answer::Taken
            }
            Event::Up(at, _) if self.held() => {
                aim.pointer = at;
                self.point(at);
                self.idle = false;
                let hit = self.panel.as_ref().and_then(|panel| panel.hit(at));
                match self.pressed.take().filter(|&control| Some(control) == hit) {
                    Some(control) => self.press(control, aim, host),
                    None => Answer::Taken,
                }
            }
            Event::Move(at, ..) => {
                self.point(at);
                Answer::Pass
            }
            _ => Answer::Pass,
        }
    }

    /// An event while a menu is open. None is for what lies under it.
    fn menu_event(&mut self, event: Event, aim: &mut Aim<'_>) -> Option<Answer> {
        if let Event::Move(at, ..) | Event::Down(at, _) | Event::Up(at, _) = event {
            aim.pointer = at;
            self.point(at);
        }
        let on_menu = self.menu_at(aim.pointer);
        let open = self.open.as_mut()?;
        let (x, y) = open.screen.point(aim.pointer);
        match event {
            Event::Move(..) => open.turn += u32::from(open.menu.pointer(x, y)),
            Event::Down(..) if on_menu => {}
            Event::Down(..) => {
                // A press on another control goes on to it; one on the menu's own control, or
                // beside everything, only closes.
                let from = open.from;
                self.open = None;
                self.idle = self.hover.is_none() || self.hover == Some(from);
                return self.idle.then_some(Answer::Taken);
            }
            Event::Up(..) if on_menu => {
                open.menu.pointer(x, y);
                return Some(self.choose());
            }
            // The release of the press that opened it.
            Event::Up(..) => (self.idle, self.pressed) = (false, None),
            Event::Key(Key::Nudge(_, dy, false)) if dy != 0 => {
                open.menu.step(dy > 0);
                open.turn += 1;
            }
            Event::Key(Key::Enter) => return Some(self.choose()),
            Event::Key(Key::Escape) | Event::Right => self.open = None,
            Event::Wake | Event::Key(Key::Swallow) => return Some(Answer::Pass),
            // A key that does something else does it, and the menu goes.
            _ => {
                self.open = None;
                return None;
            }
        }
        Some(Answer::Taken)
    }

    fn choose(&mut self) -> Answer {
        let row = self.open.as_ref().and_then(|open| open.menu.chosen());
        if let Some(row) = row {
            self.open = None;
            Answer::Asked(Asked::Row(row))
        } else {
            Answer::Taken
        }
    }

    /// Opens what a control opens; every other one is the caller's.
    fn press(&mut self, control: Control, aim: &Aim<'_>, host: &Host<'_>) -> Answer {
        let rows = match control {
            // Pressed again, the size in hand is put away.
            Control::Mode(Mode::Size) if aim.armed_size().is_some() => {
                return Answer::Asked(Asked::Row(Row::AnySize));
            }
            Control::Mode(Mode::Size) => sizes(aim),
            Control::Mode(Mode::Delay) => delays(self.delay),
            Control::Dock(DockKey::MoreTools) => match self.panel.as_ref().map(|p| &p.body) {
                Some(Body::Dock(dock)) => tools(dock.behind_more()),
                _ => Vec::new(),
            },
            Control::Dock(DockKey::MoreOptions) => {
                self.flyout = !self.flyout;
                return Answer::Taken;
            }
            Control::More => host.edit().map(more).unwrap_or_default(),
            Control::TextMore => {
                let view = host.edit().and_then(Edit::text_view);
                view.as_deref().map(text_rows).unwrap_or_default()
            }
            Control::Record(key @ (Choose::Sound | Choose::Rate | Choose::Codec)) => match host {
                Host::Record { options, .. } => choices(key, options)
                    .into_iter()
                    .map(|item| menu::Item {
                        id: Row::Record(item.id),
                        label: item.label,
                        hint: item.hint,
                        icon: item.icon,
                        enabled: item.enabled,
                        checked: item.checked,
                        checkable: item.checkable,
                        separator_before: item.separator_before,
                    })
                    .collect(),
                Host::Shot(_) => Vec::new(),
            },
            _ => {
                self.flyout &= matches!(
                    control,
                    Control::Dock(DockKey::Do(Command::Pick(..) | Command::Colour(_)))
                );
                return Answer::Asked(Asked::Control(control));
            }
        };
        self.open(control, rows);
        Answer::Taken
    }

    /// Opens a menu on a control of the panel, clear of the panel.
    pub fn open(&mut self, from: Control, rows: Vec<menu::Item<Row>>) {
        let Some(panel) = self.panel.as_ref().filter(|_| !rows.is_empty()) else {
            return;
        };
        let Some(r) = panel.item(from) else {
            return;
        };
        let menu = menu_on(rows, r, panel.rect(), panel.screen.work(), panel.opens_up());
        self.open = Some(Open {
            from,
            screen: panel.screen,
            menu,
            placed: false,
            turn: 0,
        });
    }
}

/// A menu at the item `r` of a panel, clear of all of the panel.
pub(super) fn menu_on<T: Clone>(
    rows: Vec<menu::Item<T>>,
    r: BoxRect,
    whole: BoxRect,
    work: BoxRect,
    up: bool,
) -> Menu<T> {
    let anchor = BoxRect::new(r.x, whole.y - 2., r.w, whole.h + 4.);
    let left = r.x + 200. <= work.right();
    let x = if left { r.x } else { r.right() };
    let menu = Menu::new(rows, x, whole.bottom() + 6., !left).around(anchor);
    if up { menu.above() } else { menu }
}

/// The mode bar's Size menu: the fixed sizes, then the ratios, each with its digit.
fn sizes(aim: &Aim<'_>) -> Vec<menu::Item<Row>> {
    let mut rows = vec![menu::Item::new(Row::AnySize, "Any size").checked(true)];
    for ratios in [false, true] {
        let presets = aim.presets().iter().enumerate();
        let mut first = true;
        for (i, preset) in presets.filter(|(_, p)| p.aspect_ratio == ratios) {
            let label = if preset.name.is_empty() {
                measure(&preset.measure())
            } else {
                format!("{} · {}", preset.name, measure(&preset.measure()))
            };
            let mut row = menu::Item::new(Row::Preset(i), label);
            if i < 9 {
                row = row.hint((i + 1).to_string());
            }
            rows.push(if std::mem::take(&mut first) {
                row.sep()
            } else {
                row
            });
        }
    }
    rows.push(
        menu::Item::new(Row::LastRegion, "Last region")
            .icon(glyph::RECENT)
            .hint("L")
            .sep(),
    );
    rows.push(menu::Item::new(Row::EditSizes, "Edit sizes…").icon(glyph::GEAR));
    rows
}

/// A preset's measure as the tags write it: "1280 × 720", "16 : 9".
pub(super) fn measure(text: &str) -> String {
    let spaced = |c: char| format!(" {c} ");
    text.chars()
        .map(|c| match c {
            'x' | 'X' | '×' => spaced('×'),
            ':' => spaced(':'),
            c => c.to_string(),
        })
        .collect::<String>()
        .replace("  ", " ")
}

fn delays(now: Option<u32>) -> Vec<menu::Item<Row>> {
    let label = |s| match s {
        0 => "No delay".into(),
        s => format!("{s} seconds"),
    };
    DELAYS
        .into_iter()
        .map(|s| menu::Item::new(Row::Delay(s), label(s)).checked(now.unwrap_or(0) == s))
        .collect()
}

/// The tools behind "More tools", with their keys as hints.
fn tools(behind: &[Item<Control>]) -> Vec<menu::Item<Row>> {
    behind
        .iter()
        .filter_map(|item| {
            let Some(Control::Dock(DockKey::Do(command))) = item.key else {
                return None;
            };
            let (name, key) = item.tip.split_once(" · ").unwrap_or((&item.tip, ""));
            let mut row = menu::Item::new(Row::Command(command), name).hint(key);
            if let mdcap_draw::toolbar::Art::Icon(icon) = item.art {
                row = row.icon(icon);
            }
            Some(row.checked(item.on))
        })
        .collect()
}

/// What is done with the capture less often than the dock's own buttons.
fn more(edit: &Edit) -> Vec<menu::Item<Row>> {
    vec![
        menu::Item::new(Row::CopyFile, "Copy as a file")
            .icon(icons::COPY_FILE)
            .hint("Ctrl+Shift+C"),
        menu::Item::new(Row::Scroll, "Scrolling capture")
            .icon(icons::SCROLL)
            .hint("S"),
        menu::Item::new(Row::Edit, "Open in mdcap")
            .icon(glyph::EDIT)
            .hint("Ctrl+E"),
        menu::Item::new(Row::Command(Command::Pointer), "Show the pointer")
            .hint("P")
            .checked(edit.pointer_shown())
            .sep(),
        menu::Item::new(Row::Discard, "Discard")
            .icon(glyph::DELETE)
            .hint("Shift+Esc")
            .sep(),
    ]
}

/// The dock over the desktop: the editor's tools without those that need the window, then what
/// becomes of the capture.
fn spec(edit: &Edit, open: Option<Control>, flyout: bool) -> Spec<Control> {
    let opened = match open {
        Some(Control::Dock(key)) => Some(key),
        _ if flyout => Some(DockKey::MoreOptions),
        _ => None,
    };
    let dock::Spec {
        tools,
        more,
        history,
        options,
        deliver: _,
    } = edit.dock(opened);
    let icon = |control, icon, tip: &str| Item::icon(control, icon, tip);
    let list = |items: Vec<Item<DockKey>>| items.into_iter().map(on_overlay).collect::<Vec<_>>();
    Spec {
        tools: tools.into_iter().map(list).collect(),
        more: dock::More {
            key: Control::Dock(more.key),
            items: list(more.items),
            open: more.open,
        },
        history: list(history),
        options: options.map(|o| dock::Options {
            name: o.name,
            colours: list(o.colours),
            // Another colour is chosen in a window that takes the keyboard: in the editor.
            custom: None,
            widths: list(o.widths),
            choices: o
                .choices
                .into_iter()
                .map(|choice| dock::Choice {
                    name: choice.name,
                    items: list(choice.items),
                })
                .collect(),
            arrange: list(o.arrange),
            rest: Control::Dock(o.rest),
            open: o.open,
        }),
        deliver: Some(Deliver {
            cells: vec![
                icon(
                    Control::Dock(DockKey::Do(Command::Recognise)),
                    icons::TEXT_SCAN,
                    "Copy text · Ctrl+T",
                ),
                icon(
                    Control::Dock(DockKey::Do(Command::Pin)),
                    glyph::PIN,
                    "Pin · Ctrl+P",
                ),
                icon(
                    Control::Dock(DockKey::Do(Command::Drag)),
                    icons::GRIP,
                    "Drag the file into another program",
                ),
                icon(Control::Save, glyph::SAVE, "Save · Ctrl+S"),
            ],
            primary: Item::button(
                Control::Copy,
                Some(glyph::COPY),
                "Copy",
                true,
                "Copy · Enter",
            ),
            tail: vec![
                icon(Control::More, glyph::MORE, "More").on(open == Some(Control::More)),
                icon(Control::Close, glyph::CLOSE, "Close · Esc"),
            ],
        }),
    }
}

/// An item of the editor's dock as one of the overlay's. A plain `x` types a size here, so
/// Redact has another key, and `[` and `]` are not on every layout's unshifted keys.
fn on_overlay(item: Item<DockKey>) -> Item<Control> {
    let tip = match item.key {
        Some(DockKey::Do(Command::Tool(Tool::Redact))) => "Redact · Shift+X".into(),
        Some(DockKey::Do(Command::Backward)) => "Send backward".into(),
        Some(DockKey::Do(Command::Forward)) => "Bring forward".into(),
        _ => item.tip,
    };
    Item {
        key: item.key.map(Control::Dock),
        art: item.art,
        tip,
        on: item.on,
        enabled: item.enabled,
    }
}

/// The bar of the text mode, in the dock's place, no wider than `room`: the counts go first.
fn text_bar(
    view: &TextView,
    room: f32,
    mut measure: impl FnMut(Face, f32, &str) -> f32,
) -> Bar<Control> {
    let whole = Bar::new(text_parts(view, true), &mut measure);
    if whole.rect().w <= room {
        return whole;
    }
    Bar::new(text_parts(view, false), &mut measure)
}

fn text_parts(view: &TextView, counts: bool) -> Vec<Part<Control>> {
    let cell = |key, icon, tip: &str| Part::Cell {
        key,
        icon,
        state: Default::default(),
        tip: tip.into(),
    };
    let mut parts = vec![
        cell(Control::Text(TextCommand::Leave), glyph::BACK, "Back · Esc"),
        Part::Space(6.),
        Part::words("Text", Face::Semibold, 13., Ink::Text),
        Part::Space(10.),
    ];
    if counts || view.reading {
        parts.extend([
            Part::words(view.about.clone(), Face::Ui, 12., Ink::Muted),
            Part::Space(10.),
        ]);
    }
    if view.sensitive > 0 {
        parts.extend([Part::Divider, Part::Space(4.), Part::Mark(AMBER)]);
        parts.push(Part::Space(8.));
        if counts {
            let words = if view.sensitive == 1 {
                "1 looks sensitive".to_owned()
            } else {
                format!("{} look sensitive", view.sensitive)
            };
            parts.push(Part::words(words, Face::Ui, 13., Ink::Text));
            parts.push(Part::Space(10.));
        }
        parts.extend([
            Part::Button {
                key: Control::Text(TextCommand::RedactAll),
                icon: Some(icons::REDACT),
                label: format!("Redact {}", view.sensitive),
                fill: Fill::Secondary,
                tip: view.redact.clone(),
            },
            Part::Space(4.),
        ]);
    }
    if view.has_text {
        parts.extend([
            Part::Divider,
            Part::Space(6.),
            Part::Button {
                key: Control::Text(TextCommand::Copy),
                icon: Some(glyph::COPY),
                label: "Copy text".into(),
                fill: Fill::Primary,
                tip: view.copy.into(),
            },
            Part::Space(6.),
        ]);
    }
    if !view.codes.is_empty() || view.languages.len() > 1 {
        parts.push(cell(Control::TextMore, glyph::MORE, "More"));
    }
    parts.push(cell(Control::Close, glyph::CLOSE, "Close"));
    parts
}

/// The codes that have no place in the picture, and the languages to read it as.
fn text_rows(view: &TextView) -> Vec<menu::Item<Row>> {
    let command = |command| Row::Command(Command::Text(command));
    let mut rows: Vec<_> = view
        .codes
        .iter()
        .map(|&(i, title)| menu::Item::new(command(TextCommand::Code(i)), title).icon(icons::QR))
        .collect();
    let single = view.languages.len() < 2;
    for (i, (name, used)) in view.languages.iter().enumerate().filter(|_| !single) {
        let row = command(TextCommand::Language(i));
        let row = menu::Item::new(row, format!("Read as {name}")).checked(*used);
        rows.push(if i == 0 && !view.codes.is_empty() {
            row.sep()
        } else {
            row
        });
    }
    rows
}

/// The key that does what a mode of the bar does.
pub(super) fn mode_key(mode: Mode) -> Option<Key> {
    match mode {
        Mode::Screen => Some(Key::Full),
        Mode::Freeform => Some(Key::Unavailable(HINT_FREEFORM)),
        _ => None,
    }
}

#[cfg(test)]
#[path = "chrome_tests.rs"]
pub(super) mod tests;
