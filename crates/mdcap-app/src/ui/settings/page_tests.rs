//! The Settings view drawn and used without a window: into a bitmap, with events of its own.

use super::super::{
    look::Look,
    shell::{self, ShellRects, View, Words},
};
use super::{
    page::{PageRects, layout},
    rows::Item,
    *,
};
use mdshared_text::Bitmap;
use mdshared_ui::{
    a11y::{
        self,
        accesskit::{Action, ActionRequest, NodeId, TreeId},
    },
    gfx::{Gfx, Painter, Rect},
    host::{Button, Event, KeyPress},
    keys::Mods,
};

const SIZES: [(f32, f32); 6] = [
    (560., 360.),
    (640., 520.),
    (819., 600.),
    (820., 360.),
    (1120., 740.),
    (1720., 960.),
];

fn at(w: f32, h: f32) -> ShellRects {
    shell::shell(w, h, View::Settings, Words::default())
}

/// One painter at a time: wine's font interfaces do not bear several threads.
static GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn draw_at(page: &mut PageState, look: &Look, w: f32, h: f32, scale: f32) {
    let _alone = GATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut bitmap = Bitmap::new((w * scale) as u32, (h * scale) as u32);
    bitmap.clear(look.card());
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut bitmap, &mut gfx, scale);
    page.draw(&mut p, look, &at(w, h), 0., true);
}

fn draw(page: &mut PageState, w: f32, h: f32) {
    draw_at(page, &Look::new(false), w, h, 1.);
}

fn open(id: PageId) -> PageState {
    let mut page = PageState::new();
    page.profile = true;
    page.shown = true;
    page.show(id);
    page
}

fn press(name: KeyName) -> Event {
    with(name, Mods::default())
}

fn with(name: KeyName, mods: Mods) -> Event {
    let text = match &name {
        KeyName::Char(c) => Some(c.to_string()),
        _ => None,
    };
    Event::Key(KeyPress {
        name: Some(name),
        mods,
        text,
        repeat: false,
    })
}

fn send(page: &mut PageState, event: Event) -> bool {
    page.event(event, Mods::default(), (0., 0.))
}

fn click(page: &mut PageState, r: Rect) {
    let (x, y) = (r.cx(), r.cy());
    let button = Button::Left;
    send(page, Event::PointerMove { x, y });
    let clicks = 1;
    send(
        page,
        Event::Press {
            x,
            y,
            button,
            clicks,
        },
    );
    send(page, Event::Release { x, y, button });
}

/// The page's nodes: id, name, rectangle, and the one with the keyboard.
fn nodes(page: &PageState) -> (Vec<(NodeId, String, Rect)>, NodeId) {
    let root = NodeId(1);
    let mut tree = a11y::Tree::new(root);
    tree.begin();
    let (mut children, focus) = page.accessibility(&mut tree);
    children.extend((0..page.pages.len()).map(|i| a11y::item_id(a11y::id("settings-groups"), i)));
    let named = children.into_iter().filter_map(|id| {
        let node = tree.get_mut(id)?;
        let name = node.label().or(node.value()).unwrap_or_default().to_owned();
        let r = node.bounds()?;
        let (w, h) = ((r.x1 - r.x0) as f32, (r.y1 - r.y0) as f32);
        Some((id, name, Rect::new(r.x0 as f32, r.y0 as f32, w, h)))
    });
    (named.collect(), focus)
}

fn named(page: &PageState, name: &str) -> NodeId {
    let (all, _) = nodes(page);
    let found = all.iter().find(|(_, one, _)| one == name);
    found
        .unwrap_or_else(|| panic!("no node called {name}: {all:?}"))
        .0
}

fn rect(page: &PageState, name: &str) -> Rect {
    let id = named(page, name);
    let (all, _) = nodes(page);
    all.iter().find(|(one, ..)| *one == id).unwrap().2
}

fn act(page: &mut PageState, name: &str, action: Action) {
    let request = ActionRequest {
        action,
        target_tree: TreeId::ROOT,
        target_node: named(page, name),
        data: None,
    };
    send(page, Event::Action(request));
}

#[test]
fn the_list_the_title_and_the_page_keep_apart_at_every_size() {
    let all = [
        PageId::Keys,
        PageId::Screenshots,
        PageId::Recording,
        PageId::Library,
        PageId::Appearance,
        PageId::Updates,
        PageId::About,
    ];
    for (w, h) in SIZES {
        for notices in [0., 70.] {
            let s = at(w, h);
            let PageRects {
                back,
                title,
                list,
                version,
                area,
                column,
            } = layout(&s, &all, 60., notices);
            assert_eq!(title.cy(), s.card.y + shell::HEAD_CY, "{w}");
            assert_eq!(back.cy(), title.cy());
            assert!(title.bottom() <= area.y);
            assert_eq!((area.bottom(), column.bottom()), (h, h));
            assert!(column.w <= 680. && column.right() <= w - 16.);
            match s.left {
                Some(left) => {
                    assert_eq!(list.len(), all.len());
                    let mut y = back.bottom();
                    for (_, r) in &list {
                        assert!(r.y > y && r.right() < s.card.x && r.x >= left.x);
                        y = r.bottom();
                    }
                    assert!(y <= h, "{h}: the last page is cut off");
                    assert!(version.is_none_or(|r| r.y >= y));
                }
                None => {
                    assert!(list.is_empty() && version.is_none());
                    assert!(back.right() <= title.x);
                }
            }
            // The page starts under the last info bar, and no higher than under the header.
            let bars = content(&s).y + notices;
            assert!(area.y >= bars.min(h) || notices == 0.);
            assert!(notices > 0. || area.y == shell::head(s.card).bottom());
        }
    }
}

#[test]
fn every_page_draws_at_every_size_and_scale_and_scrolls_to_its_end() {
    for dark in [false, true] {
        let look = Look::new(dark);
        for i in 0..PageState::new().pages.len() {
            let mut page = PageState::new();
            page.shown = true;
            page.show(page.pages[i].id);
            for (w, h) in SIZES {
                for scale in [1., 1.5] {
                    draw_at(&mut page, &look, w, h, scale);
                    let end = Event::Wheel {
                        dx: 0.,
                        dy: -5_000.,
                        precise: false,
                    };
                    send(&mut page, end);
                    draw_at(&mut page, &look, w, h, scale);
                    // The page scrolls, never the form in it, and its last row can be seen.
                    assert_eq!(page.form.scroll(), 0.);
                    let last = page.form.rows().len() - 1;
                    let bottom = page.form.rect_of_row(last).bottom();
                    assert!(bottom < h, "{:?} at {w}x{h}: {bottom}", page.pages[i].id);
                    let up = Event::Wheel {
                        dx: 0.,
                        dy: 5_000.,
                        precise: false,
                    };
                    send(&mut page, up);
                }
            }
        }
    }
}

/// Tab goes through every control of a page and comes round to where it began, each in view
/// when it has the keyboard.
#[test]
fn tab_reaches_every_control_and_brings_it_into_view() {
    for (w, h) in [(560., 360.), (1120., 740.)] {
        for i in 0..PageState::new().pages.len() {
            let id = PageState::new().pages[i].id;
            let mut page = open(id);
            draw(&mut page, w, h);
            let (_, first) = nodes(&page);
            let mut seen = vec![first];
            // The first Tab shows the ring where the keyboard is.
            send(&mut page, press(KeyName::Tab));
            for _ in 0..60 {
                send(&mut page, press(KeyName::Tab));
                draw(&mut page, w, h);
                let (all, focus) = nodes(&page);
                if focus == first {
                    break;
                }
                assert!(!seen.contains(&focus), "{id:?}: {focus:?} twice");
                assert!(
                    all.iter().any(|(node, _, r)| *node == focus && r.h >= 18.),
                    "{id:?} at {w}x{h}: the control with the keyboard is out of view"
                );
                seen.push(focus);
            }
            let usable = |item: &&Item| !item.is_note() && !item.is_value() && !item.is_disabled();
            let items = page.items().iter().filter(usable);
            // A folder's button is a stop of its own beside its box.
            let stops = items.filter(|item| item.id().is_some());
            let rows: usize = stops
                .map(|item| 1 + usize::from(!item.suffix_word().is_empty()))
                .sum();
            let table = if id == PageId::Keys {
                // Three controls a key, but a recording has no Then; a narrow table none.
                let thens = if w < 820. { 0 } else { 3 };
                4 * 2 + thens + 1
            } else {
                0
            };
            // Back and the list besides.
            assert_eq!(seen.len(), 2 + table + rows, "{id:?} at {w}");
        }
    }
}

#[test]
fn a_key_is_set_by_pressing_or_typing_it_and_a_refusal_is_said_in_its_row() {
    let mut page = open(PageId::Keys);
    draw(&mut page, 1120., 740.);
    let add = rect(&page, "Add a key");
    click(&mut page, add);
    assert!(page.capturing());
    draw(&mut page, 1120., 740.);
    // Pressing a key another row has, or one that types, is refused and it waits on.
    send(&mut page, press(KeyName::Char('s')));
    let said = |page: &PageState| {
        let (all, _) = nodes(page);
        assert!(all.iter().any(|(_, name, _)| name == "Cancel"));
        page.status.is_none()
    };
    assert!(page.capturing() && said(&page));
    // Enter types it instead, Escape goes back to the table and not out of Settings.
    send(&mut page, press(KeyName::Enter));
    assert!(!page.capturing());
    draw(&mut page, 1120., 740.);
    for letter in "nokey".chars() {
        send(&mut page, press(KeyName::Char(letter)));
    }
    send(&mut page, press(KeyName::Enter));
    draw(&mut page, 1120., 740.);
    assert!(rect(&page, "The new key").w > 100.);
    send(&mut page, press(KeyName::Escape));
    assert!(page.shown);
    draw(&mut page, 1120., 740.);
    let (all, focus) = nodes(&page);
    assert_eq!(focus, named(&page, "Add a key"));
    assert!(!all.iter().any(|(_, name, _)| name == "Cancel"));
    send(&mut page, press(KeyName::Escape));
    assert!(!page.shown);
}

#[test]
fn a_typed_key_reads_alone_or_as_a_whole_row() {
    let key = KeyText::read("ctrl+shift+f8").unwrap();
    assert_eq!(key, KeyText::Key(Key::parse("Ctrl+Shift+F8").unwrap()));
    let row = "F8 = window, quiet";
    assert_eq!(KeyText::read(row), Ok(KeyText::Row(row.into())));
    let why = KeyText::read("Ctrl+").unwrap_err();
    assert!(why.starts_with("The key") && why.ends_with('.'), "{why}");
}

/// An edit that is refused is said on its own row while that row is shown, else in an info bar.
#[test]
fn a_refused_edit_is_said_on_its_row_or_in_an_info_bar() {
    let mut page = open(PageId::Library);
    draw(&mut page, 1120., 740.);
    // Nothing is loaded: the change is refused, and the switch goes back.
    page.outcome(Outcome::Changed {
        id: COPY,
        value: Value::Choice(0),
    });
    let said = page.status.as_ref().unwrap();
    assert_eq!(said.row, Some(COPY));
    assert_eq!(page.notices(), (None, None));
    assert_eq!(
        page.form.value(COPY).map(|v| v == Value::Choice(2)),
        Some(true)
    );
    // The same about a row of another page has no row here.
    page.failed(Some(TAKEOVER), "not saved".into());
    assert_eq!(page.notices().0, Some(("not saved", true)));
    // A row with a box says only that it failed; the bar has the room to say why.
    page.failed(Some(RECORDINGS), "no such folder".into());
    assert_eq!(page.notices().0, Some(("no such folder", true)));
    // Removing a key is said on the key, which is still there.
    page.show(PageId::Keys);
    assert_eq!(page.notices().0, None, "what another page said is over");
    page.failed(Some(said_on(REMOVE_FIRST + 1)), "not saved".into());
    page.refresh_form();
    assert_eq!(page.notices().0, None);
    let note = page.ui.table.shown[1].note.clone();
    assert_eq!(note, Some(("not saved".into(), true)));
    page.failed(Some(ADD_KEY), "not saved".into());
    assert_eq!(page.notices().0, Some(("not saved", true)));
}

/// What was just changed stays on the page until the file is read back, and a refusal takes it
/// off again.
#[test]
fn an_edit_shows_at_once_and_a_refused_one_goes_back() {
    let mut page = open(PageId::Recording);
    page.saving = true;
    let mut sent = page.settings.clone();
    apply(&mut sent, COUNTDOWN, Value::Bool(false)).unwrap();
    page.sent = Some(sent);
    page.refresh_form();
    let shown = |page: &PageState| page.form.value(COUNTDOWN) == Some(Value::Bool(true));
    assert!(page.settings.recording.countdown && !shown(&page));
    page.edited(EditReply {
        id: COUNTDOWN,
        draft: None,
        result: Err("the disk is full".into()),
    });
    assert!(shown(&page));
    assert_eq!(page.status.as_ref().unwrap().row, Some(COUNTDOWN));
}

#[test]
fn a_narrow_window_reaches_the_pages_from_the_title() {
    let mut page = open(PageId::Keys);
    draw(&mut page, 640., 520.);
    let title = rect(&page, "Settings page: Keys");
    click(&mut page, title);
    draw(&mut page, 640., 520.);
    act(&mut page, "Recording", Action::Click);
    assert_eq!(page.ui.page, PageId::Recording);
    draw(&mut page, 640., 520.);
    let title = rect(&page, "Settings page: Recording");
    click(&mut page, title);
    draw(&mut page, 640., 520.);
    send(&mut page, press(KeyName::Down));
    send(&mut page, press(KeyName::Enter));
    assert_eq!(page.ui.page, PageId::Library);
    // Back leaves Settings.
    draw(&mut page, 640., 520.);
    let back = rect(&page, "Back");
    click(&mut page, back);
    assert!(!page.shown);
}

#[test]
fn the_list_opens_pages_by_mouse_keyboard_and_screen_reader() {
    let mut page = open(PageId::Keys);
    draw(&mut page, 1120., 740.);
    let library = rect(&page, "Library");
    click(&mut page, library);
    assert_eq!(page.ui.page, PageId::Library);
    send(&mut page, press(KeyName::Down));
    assert_eq!(page.ui.page, PageId::Appearance);
    send(&mut page, press(KeyName::End));
    assert_eq!(page.ui.page, PageId::About);
    draw(&mut page, 1120., 740.);
    act(&mut page, "Screenshots", Action::Focus);
    assert_eq!(page.ui.page, PageId::Screenshots);
}

/// The cleaning rows as they stand when they are offered: nothing is removed by default, and
/// "Clean now" waits for a limit.
#[test]
fn cleaning_starts_at_never_and_no_limit_and_clean_now_waits_for_one() {
    let mut settings = Settings::default();
    let mut cleanup = Cleanup {
        bytes: Some(6_200_000_000),
        ..Default::default()
    };
    let rows = |settings: &Settings, cleanup: &Cleanup| {
        rows::cleaning_rows(&rows::View {
            s: settings,
            undecided: &Undecided::default(),
            windows: &None,
            windows_slow: false,
            profile: true,
            cleanup,
            cleaned: cleanup.turned_on(),
            stuck: &Stuck::default(),
            updates: &Updates::new(),
            update_check: false,
            copy_folder: Err(String::new()),
            captures: Some(214),
            about: &About::default(),
        })
    };
    let chosen = |items: &[Item], id: u32| {
        let item = items.iter().find(|item| item.id() == Some(id)).unwrap();
        match item.row() {
            Row::Choice { options, value, .. } => options[*value].clone(),
            _ => panic!("{id} is no list"),
        }
    };
    // Limits a file holds without the decision are no limits.
    settings.retention = Limits::new(90, 20 * GB, 1, 0);
    let items = rows(&settings, &cleanup);
    assert_eq!(chosen(&items, RETENTION_AGE), "Never");
    assert_eq!(chosen(&items, RETENTION_SIZE), "No limit");
    let clean = |items: &[Item]| {
        let clean = items.iter().find(|item| item.id() == Some(CLEAN_NOW));
        clean.unwrap().clone()
    };
    assert!(clean(&items).is_disabled());
    assert_eq!(clean(&items).help(), "Choose an age or a size first.");
    let Row::Action { label, .. } = clean(&items).row().clone() else {
        panic!("Clean now is no button");
    };
    assert_eq!(label, "6.2 GB in 214 captures");
    cleanup.decision = Some(Decision::On(settings.retention));
    let items = rows(&settings, &cleanup);
    assert_eq!(chosen(&items, RETENTION_AGE), "90 days");
    assert_eq!(chosen(&items, RETENTION_SIZE), "20 GB");
    assert!(!clean(&items).is_disabled());
    assert!(items.iter().any(|item| item.id() == Some(CLEANUP_STATUS)));
}

#[test]
fn sizes_read_as_a_person_says_them() {
    for (bytes, text) in [
        (0, "0 MB"),
        (4_300_000, "4 MB"),
        (999_000_000, "1.0 GB"),
        (6_200_000_000, "6.2 GB"),
        (99_990_000_000, "100 GB"),
    ] {
        assert_eq!(rows::size(bytes), text);
    }
}
