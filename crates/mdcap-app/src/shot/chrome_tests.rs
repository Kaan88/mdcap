use mdcap_capture::{Display, Modifiers};
use mdcap_model::{geom::Rect, keytable::Mode as Take, presets::parse_list};

use super::*;

const DESK: Rect = Rect::new(-1440, 0, 1440, 810);
const MODS: Modifiers = Modifiers {
    shift: false,
    ctrl: false,
    space: false,
};
const ALL: Shows = Shows {
    modes: true,
    dock: true,
};

fn middle(screen: &Screen, r: BoxRect) -> Pt {
    let r = screen.device(r);
    Pt::new(r.x + r.w / 2, r.y + r.h / 2)
}

/// The press and release on a control of the panel that is up.
pub(crate) fn click(chrome: &Chrome, control: Control) -> [Event; 2] {
    let panel = chrome.panel.as_ref().expect("a panel is up");
    let r = panel.item(control).expect("the control is there");
    let at = middle(&panel.screen, r);
    [Event::Down(at, MODS), Event::Up(at, MODS)]
}

/// The press and release on a row of the open menu.
pub(crate) fn choose(chrome: &Chrome, row: Row) -> [Event; 2] {
    let open = chrome.open.as_ref().expect("a menu is open");
    let at = (0..40)
        .map(|i| middle(&open.screen, open.menu.row_rect(i)))
        .find(|&at| {
            let mut menu = open.menu.clone();
            let (x, y) = open.screen.point(at);
            menu.pointer(x, y);
            menu.chosen() == Some(row)
        })
        .expect("the row is there");
    [Event::Down(at, MODS), Event::Up(at, MODS)]
}

fn displays(dpi: u32) -> [Display; 1] {
    [Display {
        id: 1,
        rect: DESK,
        dpi,
    }]
}

struct Desk<'a> {
    aim: Aim<'a>,
    edit: Edit,
    chrome: Chrome,
    draw: Draw,
}

impl<'a> Desk<'a> {
    fn new(displays: &'a [Display]) -> Self {
        let mut aim = Aim::new(DESK, Pt::new(-700, 400), &[], displays, &Take::Select);
        aim.offer_presets(parse_list("Blog 1280x720; Wide 16:9").unwrap());
        let mut desk = Self {
            aim,
            edit: Edit::new(),
            chrome: Chrome::default(),
            draw: Draw::new(true),
        };
        desk.chrome.stage = Stage::FULL;
        desk.lay();
        desk
    }

    fn lay(&mut self) {
        let host = Host::Shot(&self.edit);
        self.chrome.lay(&self.aim, &host, &mut self.draw, ALL);
    }

    fn select(&mut self, rect: Rect) {
        self.aim.selection.set_rect(Some(rect));
        self.lay();
    }

    fn send(&mut self, event: Event) -> Answer {
        let host = Host::Shot(&self.edit);
        let answer = self.chrome.event(event, &mut self.aim, &host);
        self.lay();
        answer
    }

    fn click(&mut self, control: Control) -> Answer {
        let [down, up] = click(&self.chrome, control);
        assert_eq!(self.send(down), Answer::Taken);
        self.send(up)
    }
}

const SELECTED: Rect = Rect::new(-1100, 100, 600, 300);

#[test]
fn pressing_and_releasing_a_control_requires_the_same_control() {
    let displays = displays(96);
    let mut desk = Desk::new(&displays);
    desk.select(SELECTED);
    let [down, _] = click(&desk.chrome, Control::Save);
    let [_, up] = click(&desk.chrome, Control::Copy);
    assert_eq!(desk.send(down), Answer::Taken);
    assert_eq!(desk.chrome.pressed, Some(Control::Save));
    assert_eq!(desk.send(up), Answer::Taken);
    assert_eq!(desk.chrome.pressed, None);
    assert_eq!(
        desk.click(Control::Save),
        Answer::Asked(Asked::Control(Control::Save))
    );
    // A quiet capture has none.
    let host = Host::Shot(&desk.edit);
    let quiet = Shows { dock: false, ..ALL };
    desk.chrome.lay(&desk.aim, &host, &mut desk.draw, quiet);
    assert!(desk.chrome.panel.is_none());
}

#[test]
fn a_press_between_the_controls_never_reaches_the_picture() {
    let displays = displays(144);
    let mut desk = Desk::new(&displays);
    desk.select(SELECTED);
    let panel = desk.chrome.panel.as_ref().unwrap();
    let r = panel.screen.device(panel.rect());
    let corner = Pt::new(r.x + 1, r.y + 1);
    assert_eq!(desk.send(Event::Down(corner, MODS)), Answer::Taken);
    // Its drag and its release stay with it, wherever they go.
    let away = Pt::new(-1000, 200);
    assert_eq!(desk.send(Event::Move(away, MODS, true)), Answer::Taken);
    assert_eq!(desk.send(Event::Up(away, MODS)), Answer::Taken);
    assert_eq!(desk.send(Event::Down(away, MODS)), Answer::Pass);
}

#[test]
fn the_dock_hangs_under_the_selection_then_over_it_then_inside_it() {
    let displays = displays(96);
    let mut desk = Desk::new(&displays);
    let mut rect = |r: Rect| {
        desk.select(r);
        let panel = desk.chrome.panel.as_ref().unwrap();
        let up = panel.opens_up();
        (panel.screen.device(panel.rect()), up)
    };
    let (under, up) = rect(SELECTED);
    assert_eq!((under.y, up), (SELECTED.bottom() + 10, false));
    let (over, up) = rect(Rect::new(-1100, 300, 600, 480));
    assert_eq!((over.bottom(), up), (300 - 10, true));
    let (inside, up) = rect(DESK);
    assert_eq!((inside.bottom(), up), (DESK.bottom() - 16, true));
    // A small one at the edge pushes it in, all of it.
    let (small, _) = rect(Rect::new(-60, 100, 36, 36));
    assert_eq!(small.right(), -8);
    assert!(small.w > 700);
}

#[test]
fn a_drag_and_a_selection_put_the_mode_bar_away() {
    let displays = displays(96);
    let mut desk = Desk::new(&displays);
    let modes = |desk: &Desk<'_>| {
        let panel = desk.chrome.panel.as_ref();
        panel.is_some_and(|panel| panel.item(Control::Mode(Mode::Region)).is_some())
    };
    assert!(modes(&desk));
    let at = Pt::new(-900, 300);
    assert_eq!(desk.send(Event::Down(at, MODS)), Answer::Pass);
    desk.aim.event(Event::Down(at, MODS));
    desk.lay();
    assert!(desk.chrome.panel.is_none());
    desk.aim.event(Event::Move(Pt::new(-700, 500), MODS, true));
    desk.aim.event(Event::Up(Pt::new(-700, 500), MODS));
    desk.lay();
    assert!(!modes(&desk) && desk.chrome.panel.is_some());
}

/// A click there was meant for the window under the bar.
#[test]
fn the_mode_bar_waits_until_the_pointer_has_left_its_place() {
    let displays = [(1, DESK), (2, Rect::new(0, 0, 1440, 810))].map(|(id, rect)| Display {
        id,
        rect,
        dpi: 96,
    });
    let mut desk = Desk::new(&displays);
    let place = |desk: &Desk<'_>| {
        let panel = desk.chrome.panel.as_ref().expect("the bar is up");
        panel.screen.device(panel.rect())
    };
    let first = place(&desk);
    let on = Pt::new(first.x + first.w / 2, first.y + first.h / 2);
    let to = |desk: &mut Desk<'_>, at: Pt| {
        desk.aim.event(Event::Move(at, MODS, false));
        desk.lay();
        desk.chrome.panel.is_some()
    };
    // Once it is up the pointer comes to it as to any control.
    assert!(to(&mut desk, on));
    // It is away during a drag. Let go of on its place, it stays away and takes no press.
    desk.chrome.panel = None;
    desk.chrome.arrival = None;
    assert!(!to(&mut desk, on) && !desk.chrome.covers(on));
    assert_eq!(desk.send(Event::Down(on, MODS)), Answer::Pass);
    assert!(!to(&mut desk, Pt::new(on.x + 4, on.y)));
    assert!(to(&mut desk, Pt::new(on.x, first.bottom() + 40)));
    assert!(to(&mut desk, on));
    // On another display it comes up anew.
    let other = Pt::new(on.x + 1440, on.y);
    assert!(!to(&mut desk, other));
    assert!(to(&mut desk, Pt::new(other.x, 400)) && to(&mut desk, other));
}

#[test]
fn the_first_frame_has_no_words_and_the_bar_comes_after_it() {
    let mut chrome = Chrome::default();
    assert_eq!(chrome.stage, Stage::First);
    assert_eq!(chrome.advance(0, false), (false, Some(12)));
    assert_eq!(chrome.advance(12, false), (true, Some(108)));
    assert_eq!(chrome.stage, Stage::Words);
    assert_eq!(chrome.advance(40, false), (false, Some(80)));
    let (more, next) = chrome.advance(130, false);
    assert!(more && next == Some(16) && chrome.stage < Stage::FULL);
    assert_eq!(chrome.advance(300, false), (true, None));
    assert_eq!(chrome.advance(301, false), (false, None));
    // Reduced motion has no fade.
    let mut still = Chrome::default();
    still.advance(120, true);
    assert_eq!(still.stage, Stage::FULL);
}

#[test]
fn the_size_menu_offers_the_presets_and_a_second_press_puts_one_away() {
    let displays = displays(96);
    let mut desk = Desk::new(&displays);
    let size = Control::Mode(Mode::Size);
    assert_eq!(desk.click(size), Answer::Taken);
    let [down, up] = choose(&desk.chrome, Row::Preset(1));
    assert_eq!(desk.send(down), Answer::Taken);
    assert_eq!(desk.send(up), Answer::Asked(Asked::Row(Row::Preset(1))));
    assert!(desk.chrome.open.is_none());
    desk.aim.arm_preset(1);
    desk.lay();
    assert_eq!(desk.aim.armed_size().as_deref(), Some("16 : 9"));
    assert_eq!(desk.click(size), Answer::Asked(Asked::Row(Row::AnySize)));
}

#[test]
fn a_menu_is_used_with_the_arrows_and_closed_with_escape_or_a_press_beside_it() {
    let displays = displays(96);
    let mut desk = Desk::new(&displays);
    let delay = Control::Mode(Mode::Delay);
    desk.click(delay);
    let down = Event::Key(Key::Nudge(0, 1, false));
    let mut asked = Answer::Taken;
    for _ in 0..DELAYS.len() {
        assert_eq!(desk.send(down), Answer::Taken);
        let open = desk.chrome.open.as_ref().unwrap();
        if open.menu.chosen() == Some(Row::Delay(3)) {
            asked = desk.send(Event::Key(Key::Enter));
            break;
        }
    }
    assert_eq!(asked, Answer::Asked(Asked::Row(Row::Delay(3))));
    desk.click(delay);
    assert_eq!(desk.send(Event::Key(Key::Escape)), Answer::Taken);
    assert!(desk.chrome.open.is_none());
    // Escape with no menu is the overlay's.
    assert_eq!(desk.send(Event::Key(Key::Escape)), Answer::Pass);
    desk.click(delay);
    let beside = Pt::new(-1300, 700);
    assert_eq!(desk.send(Event::Down(beside, MODS)), Answer::Taken);
    assert!(desk.chrome.open.is_none());
    assert_eq!(desk.send(Event::Up(beside, MODS)), Answer::Taken);
    // A key with a use of its own closes the menu and does it.
    desk.click(delay);
    assert_eq!(desk.send(Event::Key(Key::Full)), Answer::Pass);
    assert!(desk.chrome.open.is_none());
}

#[test]
fn the_dock_offers_every_tool_and_delivery_with_no_key_of_the_editors_own() {
    let displays = displays(96);
    let mut desk = Desk::new(&displays);
    desk.select(SELECTED);
    let panel = desk.chrome.panel.as_ref().unwrap();
    let Body::Dock(dock) = &panel.body else {
        panic!("no dock");
    };
    let tool = |tool| Control::Dock(DockKey::Do(Command::Tool(tool)));
    for control in [tool(Tool::Select), tool(Tool::Arrow), tool(Tool::Redact)] {
        assert!(dock.item(control).is_some());
    }
    assert!(dock.item(tool(Tool::Crop)).is_none());
    let tip = |control| dock.tip(control).unwrap().text.to_owned();
    // A plain x types a size here.
    assert_eq!(tip(tool(Tool::Redact)), "Redact · Shift+X");
    assert_eq!(tip(Control::Copy), "Copy · Enter");
    let behind: Vec<_> = dock.behind_more().iter().filter_map(|i| i.key).collect();
    assert_eq!(behind, [tool(Tool::Line), tool(Tool::Measure)]);
    // More tools opens them as a menu.
    desk.click(Control::Dock(DockKey::MoreTools));
    let line = Row::Command(Command::Tool(Tool::Line));
    let [down, up] = choose(&desk.chrome, line);
    desk.send(down);
    assert_eq!(desk.send(up), Answer::Asked(Asked::Row(line)));
}

#[test]
fn the_more_menu_has_what_the_dock_has_no_button_for() {
    let displays = displays(96);
    let mut desk = Desk::new(&displays);
    desk.select(SELECTED);
    for row in [
        Row::CopyFile,
        Row::Edit,
        Row::Command(Command::Pointer),
        Row::Discard,
    ] {
        desk.click(Control::More);
        let [down, up] = choose(&desk.chrome, row);
        desk.send(down);
        assert_eq!(desk.send(up), Answer::Asked(Asked::Row(row)));
    }
}

#[test]
fn drag_out_starts_with_the_press_because_the_shell_takes_the_button_over() {
    let displays = displays(96);
    let mut desk = Desk::new(&displays);
    desk.select(SELECTED);
    let drag = Control::Dock(DockKey::Do(Command::Drag));
    let [down, _] = click(&desk.chrome, drag);
    assert_eq!(desk.send(down), Answer::Asked(Asked::Control(drag)));
    assert!(!desk.chrome.held());
}

#[test]
fn a_measure_is_written_with_room_round_its_sign() {
    assert_eq!(measure("1280x720"), "1280 × 720");
    assert_eq!(measure("1280 × 720"), "1280 × 720");
    assert_eq!(measure("16:9"), "16 : 9");
}

fn view(sensitive: usize) -> TextView {
    TextView {
        about: "94 words · English".into(),
        has_text: true,
        copy: "Copy all the text",
        sensitive,
        redact: "Put a solid redaction on each".into(),
        ..TextView::default()
    }
}

#[test]
fn the_text_bar_drops_its_counts_before_its_buttons() {
    let words = |_: Face, size: f32, s: &str| s.chars().count() as f32 * size * 0.55;
    let whole = text_bar(&view(3), 2000., words);
    let narrow = text_bar(&view(3), whole.rect().w - 1., words);
    assert!(narrow.rect().w < whole.rect().w - 100.);
    for bar in [&whole, &narrow] {
        for command in [
            TextCommand::Leave,
            TextCommand::RedactAll,
            TextCommand::Copy,
        ] {
            assert!(bar.item(Control::Text(command)).is_some());
        }
    }
    // Nothing sensitive, nothing to redact.
    let none = text_bar(&view(0), 2000., words);
    assert!(none.item(Control::Text(TextCommand::RedactAll)).is_none());
    assert!(none.item(Control::TextMore).is_none());
}
