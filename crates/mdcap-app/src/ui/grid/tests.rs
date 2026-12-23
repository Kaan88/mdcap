use super::super::look::Look;
use super::input::Reply;
use super::*;
use mdcap_model::search::Moment;
use mdshared_text::bitmap::Bitmap;
use mdshared_ui::a11y;
use mdshared_ui::anim::{Animator, Policy};
use mdshared_ui::gfx::Gfx;
use mdshared_ui::keys::{KeyName, Mods};
use std::sync::{Mutex, MutexGuard};

fn today() -> Day {
    Day::new(2026, 12, 23).unwrap()
}

const SIZES: [(f32, f32); 4] = [
    (1120.0, 740.0),
    (1720.0, 960.0),
    (640.0, 520.0),
    (560.0, 360.0),
];
const CTRL: Mods = Mods {
    ctrl: true,
    shift: false,
    alt: false,
    control: false,
};
const SHIFT: Mods = Mods {
    ctrl: false,
    shift: true,
    alt: false,
    control: false,
};
const NONE: Mods = Mods {
    ctrl: false,
    shift: false,
    alt: false,
    control: false,
};

/// The captures of [`library`] with an HDR original.
fn hdr(items: &[Item]) -> HashSet<CaptureId> {
    let some = items.iter().skip(2).step_by(11);
    some.map(|item| item.id).collect()
}

/// Captures of many shapes, `n` a day, newest first.
fn library(count: usize, n: usize) -> Vec<Item> {
    let shapes = [
        (1624, 920),
        (1520, 960),
        (1920, 1080),
        (880, 1152),
        (1280, 800),
        (1440, 920),
        (5120, 1440),
        (800, 2960),
        (840, 300),
    ];
    let programs = ["Fennel", "Codewright", "Reel", "Terminal", "Waymark"];
    (0..count)
        .map(|i| {
            let (width, height) = shapes[i % shapes.len()];
            let recording = i % 7 == 2;
            let time_ms = 1_797_000_000_000 - i as u64 * 1_000;
            Item {
                id: CaptureId::new(time_ms, 1),
                time_ms,
                recording,
                title: format!("Weekly orders {i}"),
                app: programs[i % programs.len()].into(),
                taken: Moment {
                    day: today().plus(-((i / n) as i32)),
                    minute: 14 * 60 + (59 - i % 60) as u32,
                },
                width,
                height,
                duration_ms: recording.then_some(41_000),
                starred: i % 5 == 1,
                annotated: i % 4 == 0,
                missing: false,
                bytes: Some(1_000 + i as u64),
            }
        })
        .collect()
}

/// One painter at a time: these tests make many, and the font interfaces some systems have do
/// not bear that from several threads (wine's do not).
fn alone() -> MutexGuard<'static, ()> {
    static GATE: Mutex<()> = Mutex::new(());
    GATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct Bench {
    page: Page,
    gfx: Gfx,
    anim: Animator,
    size: (f32, f32),
    look: Look,
    bitmap: Bitmap,
    asked: Vec<Want>,
    // Last, so that it opens once the painter's fonts are gone.
    _alone: MutexGuard<'static, ()>,
}

impl Bench {
    fn new(items: Vec<Item>, size: (f32, f32)) -> Bench {
        let alone = alone();
        let mut anim = Animator::new();
        anim.set_policy(Policy::Never);
        let mut page = Page::new(today());
        let hdr = hdr(&items);
        page.set_items(items, hdr, today());
        page.set_storage(Storage {
            bytes: Some(6_657_199_309),
            ..Storage::default()
        });
        let mut bench = Bench {
            page,
            gfx: Gfx::new(),
            anim,
            size,
            look: Look::new(false),
            bitmap: Bitmap::new(size.0 as u32, size.1 as u32),
            asked: Vec::new(),
            _alone: alone,
        };
        bench.draw();
        bench
    }

    /// One frame, on the chrome and card the window paints.
    fn draw(&mut self) {
        let (w, h) = self.size;
        let mut p = Painter::new(&mut self.bitmap, &mut self.gfx, 1.0);
        p.fill(Rect::new(0.0, 0.0, w, h), self.look.pal.title);
        let left = if w >= LIST_FROM { LIST_W } else { 0.0 };
        let card = Rect::new(left, TITLE_H, w - left + 16.0, h);
        p.frame(card, 8.0, self.look.pal.page, self.look.pal.line);
        self.asked.clear();
        let asked = &mut self.asked;
        let mut thumbs = |want: Want| {
            asked.push(want);
            Thumb::Ready(picture(want))
        };
        self.page
            .draw(&mut p, &self.look, &mut self.anim, (w, h), &mut thumbs);
    }

    fn click(&mut self, at: usize, mods: Mods) {
        let (x, y) = self.middle(at);
        self.page.pressed(x, y, 1, mods);
        self.page.released(x, y);
        self.draw();
    }

    fn middle(&self, at: usize) -> (f32, f32) {
        let r = self.page.tile_rect(at).unwrap();
        (r.cx(), r.cy())
    }

    fn key(&mut self, key: KeyName, mods: Mods) -> Reply {
        let reply = self.page.key(&key, mods);
        self.draw();
        reply
    }

    fn selected(&self) -> Vec<usize> {
        let chosen = self.page.selection();
        (0..self.page.listing.ids.len())
            .filter(|&at| chosen.contains(&self.page.listing.ids[at]))
            .collect()
    }

    fn save(&self, name: &str) {
        if let Some(dir) = std::env::var_os("MDCAP_GRID_OUT").filter(|dir| !dir.is_empty()) {
            let dir = std::path::PathBuf::from(dir);
            std::fs::create_dir_all(&dir).unwrap();
            self.bitmap.write_png(&dir.join(name)).unwrap();
        }
    }
}

/// A made-up capture of the size asked for, a colour for each.
fn picture(want: Want) -> Arc<Image> {
    let n = want.id.time_ms() / 1_000;
    let mut rgba = Vec::with_capacity((want.width * want.height * 4) as usize);
    for y in 0..want.height {
        for x in 0..want.width {
            let bar = y < want.height / 9;
            let line = !bar && (y / 9) % 2 == 1 && x > 12 && x < want.width * 2 / 3;
            let c = match (bar, line) {
                (true, _) => [70, (60 + n * 37 % 140) as u8, 150],
                (_, true) => [150, 156, 170],
                _ => [242, 244, 248],
            };
            rgba.extend([c[0], c[1], c[2], 255]);
        }
    }
    Arc::new(Image::new(want.width, want.height, rgba).unwrap())
}

#[test]
fn the_page_draws_at_every_size_in_both_themes() {
    for size in SIZES {
        for (theme, dark) in [("light", false), ("dark", true)] {
            let name = |what: &str| format!("{what}-{}x{}-{theme}.png", size.0, size.1);
            let mut bench = Bench::new(library(60, 7), size);
            bench.look = Look::new(dark);
            bench.draw();
            bench.save(&name("rest"));
            let empty = bench.bitmap.pixels.clone();
            bench.click(0, NONE);
            bench.click(1, CTRL);
            let (x, y) = bench.middle(2);
            bench.page.pointer_moved(x, y);
            bench.draw();
            assert_ne!(empty, bench.bitmap.pixels);
            bench.save(&name("selected"));
            bench.page.set_search("weekly fennel");
            assert!(!bench.page.listing.ids.is_empty());
            bench.draw();
            bench.save(&name("search"));
            bench.page.set_search("zebra");
            assert!(bench.page.listing.ids.is_empty());
            bench.draw();
            bench.save(&name("nothing-found"));
            bench.page.set_search("");
            bench.page.set_items(Vec::new(), HashSet::new(), today());
            bench.draw();
            bench.save(&name("empty"));
        }
    }
}

#[test]
fn controls_lie_in_the_window_and_never_on_each_other() {
    let _alone = alone();
    let mut bitmap = Bitmap::new(8, 8);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut bitmap, &mut gfx, 1.0);
    let mut page = Page::new(today());
    page.set_items(library(300, 9), HashSet::new(), today());
    page.set_damaged(true);
    for w in (560..1800).step_by(37) {
        for (h, selected) in [(360.0, false), (740.0, false), (360.0, true), (740.0, true)] {
            if selected {
                page.choice.all(&page.listing.ids);
            } else {
                page.choice.clear();
            }
            page.layout(&mut p, w as f32, h);
            let parts = &page.controls;
            for (i, (part, r)) in parts.iter().enumerate() {
                assert!(
                    r.x >= 0.0 && r.right() <= w as f32 && r.bottom() <= h && r.w > 0.0,
                    "{part:?} {r:?} in {w}x{h}"
                );
                for (other, o) in &parts[i + 1..] {
                    let apart = r.right() <= o.x
                        || o.right() <= r.x
                        || r.bottom() <= o.y
                        || o.bottom() <= r.y;
                    assert!(apart, "{part:?} {r:?} on {other:?} {o:?} in {w}x{h}");
                }
            }
        }
    }
}

#[test]
fn only_the_tiles_near_the_view_ask_for_thumbnails_however_long_the_library_is() {
    let mut bench = Bench::new(library(10_000, 12), (1120.0, 740.0));
    let page = bench.page.grid.height();
    assert!(page > 100_000.0);
    for to in [0.0, 50_000.0, page] {
        let view = bench.page.body.h;
        bench.page.scroll.jump_to(to, page, view);
        bench.draw();
        assert!(
            (4..40).contains(&bench.asked.len()),
            "{}",
            bench.asked.len()
        );
        assert!(bench.page.shown.len() < 100);
    }
}

#[test]
fn a_thumbnail_is_asked_for_at_one_size_whatever_the_window() {
    let mut bench = Bench::new(library(9, 9), (1720.0, 960.0));
    let wide = bench.asked.clone();
    bench.size = (560.0, 900.0);
    bench.bitmap = Bitmap::new(560, 900);
    bench.draw();
    for want in &bench.asked {
        assert!(wide.contains(want));
        assert_eq!(want.height, TILE_MAX as u32);
    }
}

#[test]
fn a_thumbnail_is_cut_to_the_shapes_tiles_have_and_never_enlarged() {
    let want = |width, height| {
        let mut item = library(1, 1).remove(0);
        (item.width, item.height) = (width, height);
        want(item.id, item.aspect(), 1.0)
    };
    let blank = |w: u32, h: u32| Image::new(w, h, vec![9; (w * h * 4) as usize]).unwrap();
    // A plain screenshot is only scaled.
    let made = cut_thumbnail(&blank(1600, 900), want(1600, 900)).unwrap();
    assert_eq!((made.width, made.height), (278, 156));
    // A tall one keeps its top, in the narrowest shape a tile takes.
    let made = cut_thumbnail(&blank(400, 2_000), want(400, 2_000)).unwrap();
    assert_eq!((made.width, made.height), (118, 156));
    // A small one keeps its pixels.
    let made = cut_thumbnail(&blank(60, 40), want(60, 40)).unwrap();
    assert_eq!((made.width, made.height), (60, 40));
}

#[test]
fn a_click_selects_and_a_double_click_opens() {
    let mut bench = Bench::new(library(20, 5), (1120.0, 740.0));
    bench.click(1, NONE);
    assert_eq!(bench.selected(), [1]);
    bench.click(3, SHIFT);
    assert_eq!(bench.selected(), [1, 2, 3]);
    bench.click(2, CTRL);
    assert_eq!(bench.selected(), [1, 3]);
    // Letting go on one of several selects it alone.
    bench.click(3, NONE);
    assert_eq!(bench.selected(), [3]);
    let (x, y) = bench.middle(3);
    let id = bench.page.listing.ids[3];
    let opened = bench.page.pressed(x, y, 2, NONE);
    assert_eq!(opened.action, Some(Action::Open(id)));
}

#[test]
fn a_drag_takes_the_whole_selection_out_or_the_tile_alone() {
    let mut bench = Bench::new(library(20, 5), (1120.0, 740.0));
    bench.click(0, NONE);
    bench.click(1, CTRL);
    let ids = bench.page.selection();
    let (x, y) = bench.middle(1);
    bench.page.pressed(x, y, 1, NONE);
    assert_eq!(bench.page.pointer_moved(x + 2.0, y).action, None);
    let drag = bench.page.pointer_moved(x + 9.0, y).action;
    assert_eq!(drag, Some(Action::DragOut(ids)));
    bench.page.press_ended();
    // From the bar's chip too, once the pointer has moved a little.
    let ids = bench.page.selection();
    let chip = bench.page.rect(Part::Drag).unwrap();
    bench.page.pressed(chip.cx(), chip.cy(), 1, NONE);
    assert_eq!(
        bench.page.pointer_moved(chip.cx() + 1.0, chip.cy()).action,
        None
    );
    let drag = bench.page.pointer_moved(chip.cx() + 9.0, chip.cy()).action;
    assert_eq!(drag, Some(Action::DragOut(ids)));
    bench.page.press_ended();
    let (x, y) = bench.middle(2);
    let id = bench.page.listing.ids[2];
    bench.page.pressed(x, y, 1, NONE);
    let drag = bench.page.pointer_moved(x, y + 9.0).action;
    assert_eq!(drag, Some(Action::DragOut(vec![id])));
}

#[test]
fn the_quick_actions_act_on_their_own_tile_and_leave_the_selection() {
    let mut bench = Bench::new(library(20, 5), (1120.0, 740.0));
    bench.click(0, NONE);
    let id = bench.page.listing.ids[2];
    let r = bench.page.tile_rect(2).unwrap();
    for (part, q) in quick_actions(r, 2) {
        bench.page.pointer_moved(q.cx(), q.cy());
        assert_eq!(bench.page.hot, Some(part));
        let down = bench.page.pressed(q.cx(), q.cy(), 1, NONE).action;
        let up = bench.page.released(q.cx(), q.cy()).action;
        match part {
            Part::TileCopy(_) => {
                assert_eq!(up, Some(Action::Do(Command::Copy, vec![id])));
                assert_eq!(bench.selected(), [0]);
            }
            Part::TileStar(_) => {
                assert_eq!(up, Some(Action::Star(vec![id], true)));
                assert_eq!(bench.selected(), [0]);
            }
            _ => {
                assert!(matches!(down, Some(Action::Menu(Menu::Capture, _))));
                assert_eq!(bench.selected(), [2]);
                bench.click(0, NONE);
            }
        }
    }
    let tick = tick_rect(r);
    bench.page.pressed(tick.cx(), tick.cy(), 1, NONE);
    bench.page.released(tick.cx(), tick.cy());
    assert_eq!(bench.selected(), [0, 2]);
}

#[test]
fn a_rubber_band_selects_what_it_touches_and_scrolls_past_an_edge() {
    let mut bench = Bench::new(library(60, 3), (1120.0, 740.0));
    // Right of the first day's three tiles there is room.
    let r = bench.page.tile_rect(2).unwrap();
    let from = (r.right() + 8.0, r.cy());
    bench.page.pressed(from.0, from.1, 1, NONE);
    bench.page.pointer_moved(r.x + 4.0, r.y + 4.0);
    bench.draw();
    assert_eq!(bench.selected(), [2]);
    bench.page.pointer_moved(240.0, 760.0);
    let before = bench.page.scroll.target();
    for _ in 0..5 {
        bench.draw();
    }
    assert!(bench.page.scroll.target() > before);
    assert!(bench.selected().len() > 4);
    bench.page.released(240.0, 760.0);
    // A press on nothing clears it.
    let r = bench.page.body;
    bench
        .page
        .pressed(r.right() - 24.0, r.bottom() - 2.0, 1, NONE);
    assert!(bench.page.selection().is_empty());
}

#[test]
fn keys_move_by_rows_and_run_the_commands() {
    let mut bench = Bench::new(library(40, 8), (1120.0, 740.0));
    bench.key(KeyName::Down, NONE);
    assert_eq!(bench.selected(), [0]);
    bench.key(KeyName::Right, SHIFT);
    bench.key(KeyName::Right, SHIFT);
    assert_eq!(bench.selected(), [0, 1, 2]);
    let ids = bench.page.selection();
    let does = |bench: &mut Bench, key, mods| bench.key(key, mods).action;
    let command = |command| Some(Action::Do(command, ids.clone()));
    assert_eq!(
        does(&mut bench, KeyName::Char('c'), CTRL),
        command(Command::Copy)
    );
    assert_eq!(
        does(&mut bench, KeyName::Char('s'), CTRL),
        command(Command::SaveAs)
    );
    assert_eq!(
        does(&mut bench, KeyName::Delete, NONE),
        command(Command::Delete)
    );
    assert_eq!(
        does(&mut bench, KeyName::Char('s'), NONE),
        Some(Action::Star(ids.clone(), true))
    );
    bench.key(KeyName::End, NONE);
    assert_eq!(bench.selected(), [39]);
    let r = bench.page.tile_rect(39).unwrap();
    assert!(r.y >= bench.page.body.y && r.bottom() + CAPTION_H <= bench.page.body.bottom() + 1.0);
    // Escape clears first, then belongs to the window.
    assert!(bench.key(KeyName::Escape, NONE).used);
    assert!(!bench.key(KeyName::Escape, NONE).used);
    bench.page.set_search("zebra");
    assert_eq!(
        does(&mut bench, KeyName::Escape, NONE),
        Some(Action::ClearSearch)
    );
}

#[test]
fn a_new_capture_leaves_the_view_and_the_selection_where_they_were() {
    let items = library(80, 6);
    let mut bench = Bench::new(items[1..].to_vec(), (1120.0, 740.0));
    bench.click(4, NONE);
    let id = bench.page.selection()[0];
    let height = bench.page.grid.height();
    bench.page.scroll.jump_to(600.0, height, bench.page.body.h);
    bench.draw();
    let first = bench.page.grid.visible(600.0, 601.0).start;
    let first = bench.page.listing.ids[first];
    let place = |bench: &Bench| {
        let at = bench
            .page
            .listing
            .ids
            .iter()
            .position(|&id| id == first)
            .unwrap();
        bench.page.tile_rect(at).unwrap().y
    };
    let before = place(&bench);
    bench.page.set_items(items, HashSet::new(), today());
    bench.draw();
    assert_eq!(place(&bench), before);
    assert_eq!(bench.page.selection(), [id]);
}

#[test]
fn a_filter_starts_at_the_top_and_the_programs_that_do_not_fit_are_in_a_menu() {
    let mut items = library(120, 6);
    for (i, item) in items.iter_mut().enumerate() {
        item.app = format!("Program {:02}", i % 20);
    }
    let mut bench = Bench::new(items, (1120.0, 740.0));
    assert!(bench.page.rect(Part::MorePrograms).is_some());
    assert_eq!(bench.page.menu(Menu::Programs).len(), 20);
    bench.page.wheel(-900.0);
    // The pointer is not on the tiles: the wheel is not theirs.
    assert_eq!(bench.page.scroll.target(), 0.0);
    bench.page.pointer_moved(700.0, 400.0);
    assert!(bench.page.wheel(-900.0).used);
    bench.page.pick(Pick::Program(Some("program 19".into())));
    bench.draw();
    assert_eq!(bench.page.scroll.target(), 0.0);
    assert_eq!(bench.page.listing.ids.len(), 6);
    // It takes a place in the list, though it is not among the first.
    assert_eq!(bench.page.title(), "Program 19");
    let at = bench.page.chosen_program();
    assert!(bench.page.rect(Part::Program(at.unwrap())).is_some());
    // Without a list the title is the menu of the same rows.
    bench.size = (640.0, 520.0);
    bench.bitmap = Bitmap::new(640, 520);
    bench.draw();
    assert!(bench.page.rect(Part::Title).is_some());
    assert_eq!(bench.page.menu(Menu::Filter).len(), 5 + 1 + 20);
}

#[test]
fn a_capture_without_files_can_only_be_starred_or_deleted() {
    let mut items = library(6, 6);
    items[1].missing = true;
    let mut bench = Bench::new(items, (1120.0, 740.0));
    assert!(
        bench
            .asked
            .iter()
            .all(|want| want.id != bench.page.listing.ids[1])
    );
    bench.click(1, NONE);
    let id = bench.page.listing.ids[1];
    assert!(!bench.key(KeyName::Char('c'), CTRL).used);
    assert!(!bench.key(KeyName::Enter, NONE).used);
    assert_eq!(
        bench.key(KeyName::Delete, NONE).action,
        Some(Action::Do(Command::Delete, vec![id]))
    );
    // With others selected they are copied without it.
    bench.click(0, CTRL);
    assert_eq!(
        bench.key(KeyName::Char('c'), CTRL).action,
        Some(Action::Do(Command::Copy, vec![bench.page.listing.ids[0]]))
    );
}

#[test]
fn a_waiting_thumbnail_keeps_the_progress_line_and_a_rested_page_asks_for_no_frame() {
    let mut bench = Bench::new(library(8, 8), (1120.0, 740.0));
    assert!(!bench.page.waiting);
    bench.anim = Animator::new();
    bench.anim.set_policy(Policy::Always);
    let start = std::time::Instant::now();
    bench.anim.begin_frame(start);
    bench.draw();
    assert_eq!(bench.anim.end_frame(), None);
    let mut p = Painter::new(&mut bench.bitmap, &mut bench.gfx, 1.0);
    let mut loading = |_: Want| Thumb::Loading;
    bench.anim.begin_frame(start);
    bench.page.draw(
        &mut p,
        &bench.look,
        &mut bench.anim,
        (1120.0, 740.0),
        &mut loading,
    );
    assert!(bench.page.waiting);
    assert!(bench.anim.end_frame().is_some());
}

/// Not the page of a library that is being read: nothing moves, and it can be tried again.
#[test]
fn a_library_that_cannot_be_read_says_so_and_rests() {
    let mut bench = Bench::new(library(8, 8), (1120.0, 740.0));
    // Once there are captures, a failure is the window's to tell.
    bench.page.set_unreadable(true);
    bench.draw();
    assert!(bench.page.rect(Part::Retry).is_none() && !bench.page.listing.ids.is_empty());

    bench.page = Page::new(today());
    bench.anim = Animator::new();
    bench.anim.set_policy(Policy::Always);
    let frame = |bench: &mut Bench| {
        bench.anim.begin_frame(std::time::Instant::now());
        bench.draw();
        bench.anim.end_frame().is_some()
    };
    assert!(frame(&mut bench), "it is being read");
    for (w, h) in SIZES {
        bench.size = (w, h);
        bench.page.set_unreadable(true);
        assert!(!frame(&mut bench), "it moves at {w}x{h}");
        let r = bench.page.rect(Part::Retry).unwrap();
        assert!(r.x > 0.0 && r.right() < w && r.bottom() < h, "{r:?}");
    }
    let mut tree = a11y::Tree::new(a11y::id("window"));
    let told = bench.page.accessible(&mut tree);
    for author in ["library-unreadable", "library-retry"] {
        assert!(told.contains(&a11y::id(author)), "{author}");
    }
    assert_eq!(bench.page.act(Part::Retry), Some(Action::Retry));
    // Tried again, it is being read again, and then the captures are there.
    bench.page.set_unreadable(false);
    assert!(frame(&mut bench));
    bench.page.set_items(library(3, 1), HashSet::new(), today());
    bench.draw();
    assert!(bench.page.rect(Part::Retry).is_none() && !bench.page.unreadable);
}

#[test]
fn tab_stays_in_its_area_and_the_ring_follows_buttons_that_change() {
    let mut bench = Bench::new(library(20, 5), (1120.0, 740.0));
    assert_eq!(
        bench.page.regions(),
        [Region::List, Region::Header, Region::Tiles]
    );
    bench.page.enter(Region::List);
    assert_eq!(bench.page.focus, Some(Part::Kind(Filter::All)));
    bench.key(KeyName::Down, NONE);
    bench.key(KeyName::Enter, NONE);
    assert_eq!(bench.page.view.filter, Filter::Screenshots);
    bench.page.enter(Region::Header);
    assert_eq!(bench.page.focus, Some(Part::Sort));
    assert!(!bench.page.tab(false));
    // Selecting turns the header into the bar; the keyboard lands on its first button.
    bench.page.choice.all(&bench.page.listing.ids);
    bench.draw();
    assert_eq!(bench.page.focus, Some(Part::Clear));
    bench.key(KeyName::Enter, NONE);
    assert!(bench.page.selection().is_empty());
    assert_eq!(bench.page.region(), Region::Tiles);
}

#[test]
fn a_reader_hears_what_a_tile_is_and_finds_it_again() {
    use mdshared_ui::a11y::{self, Tree};
    let mut items = library(30, 6);
    items[0].title = "Weekly orders – Larkspur".into();
    let bench = Bench::new(items, (1120.0, 740.0));
    assert_eq!(
        bench.page.words(bench.page.listed_item(0).unwrap()),
        "Weekly orders – Larkspur, Fennel, today 14:59, screenshot, annotated"
    );
    let mut tree = Tree::new(a11y::id("window"));
    tree.begin();
    let nodes = bench.page.accessible(&mut tree);
    let root = a11y::window("mdcap", 1.0, nodes.clone());
    tree.add(tree.root(), root);
    // Every tile near the view is there, and the buttons and rows.
    let update = tree.end(nodes[0]);
    assert_eq!(
        update.nodes.len(),
        1 + nodes.len() + bench.page.told().count()
    );
    for at in [0, 29] {
        let id = bench.page.listing.ids[at];
        let node = a11y::item_id(a11y::id("library-captures"), access::key(id));
        assert_eq!(bench.page.accessible_part(node), Some(Part::Tile(at)));
    }
}

#[test]
fn only_what_is_in_view_is_asked_for_and_that_first() {
    let mut bench = Bench::new(library(5_000, 12), SIZES[0]);
    bench
        .page
        .scroll
        .jump_to(40_000.0, bench.page.grid.height(), bench.page.body.h);
    bench.draw();
    let wanted = bench.page.wanted(1.0);
    assert!(wanted.len() < 60, "{}", wanted.len());
    let seen = bench
        .page
        .grid
        .visible(40_000.0, 40_000.0 + bench.page.body.h);
    let first: Vec<CaptureId> = wanted[..seen.len()].iter().map(|want| want.id).collect();
    assert_eq!(first, bench.page.listing.ids[seen]);
    for want in &bench.asked {
        assert!(wanted.contains(want), "drawn but not asked for");
    }
    // The picture on the drag chip is wanted too, wherever its tile is.
    bench.page.look_at(bench.page.listing.ids[0]);
    bench.page.pressed(-10.0, -10.0, 1, NONE);
    bench.draw();
    bench.click(0, NONE);
    bench
        .page
        .scroll
        .jump_to(40_000.0, bench.page.grid.height(), bench.page.body.h);
    bench.draw();
    assert!(
        bench
            .page
            .wanted(1.0)
            .iter()
            .any(|w| w.id == bench.page.listing.ids[0])
    );
}

#[test]
fn the_window_s_info_bars_push_the_page_down() {
    let mut bench = Bench::new(library(30, 12), SIZES[0]);
    let (_, y) = bench.middle(0);
    bench.page.set_room(72.0);
    bench.draw();
    assert_eq!(bench.middle(0).1, y + 80.0);
    bench.page.set_damaged(true);
    bench.draw();
    let bar = bench.page.rect(Part::Repair).unwrap();
    assert!(bar.y > TITLE_H + HEAD_H + 72.0 && bar.bottom() < bench.page.body.y);
}

#[test]
fn a_tree_of_thousands_names_the_tiles_near_the_view_and_the_one_with_the_keyboard() {
    let mut bench = Bench::new(library(5_000, 12), SIZES[0]);
    bench.key(KeyName::End, NONE);
    bench
        .page
        .scroll
        .jump_to(0.0, bench.page.grid.height(), bench.page.body.h);
    bench.draw();
    let told: Vec<usize> = bench.page.told().collect();
    assert_eq!(told.last(), Some(&4_999));
    assert!(told.len() < 60 && told[0] == 0);
}

#[test]
fn another_list_starts_the_keyboard_at_its_top() {
    let mut bench = Bench::new(library(30, 12), SIZES[0]);
    bench.click(9, NONE);
    let program = bench.page.programs[1].key.clone();
    bench.page.pick(Pick::Program(Some(program)));
    bench.draw();
    assert_eq!(
        bench.page.choice.cursor_place(&bench.page.listing.ids),
        Some(0)
    );
    // The list's own place is the row that is chosen.
    bench.page.enter(Region::List);
    assert!(matches!(bench.page.focus, Some(Part::Program(_))));
    bench.page.menu_key();
    assert_eq!(bench.page.region(), Region::Tiles);
}

/// "today" is settled when the page reads its words, so another day reads them again; the
/// selection and the header follow what is found.
#[test]
fn a_search_reads_dates_and_accents_and_keeps_what_is_selected() {
    let mut items = library(30, 6);
    items[8].title = "\u{130}nvoice 2041".into();
    let mut bench = Bench::new(items.clone(), SIZES[0]);
    bench.page.set_search("today");
    assert_eq!(bench.page.listing.ids.len(), 6);
    assert_eq!(bench.page.listing.searched, 30);
    bench.page.set_search("INVOICE");
    bench.draw();
    assert_eq!(bench.page.listing.ids, [items[8].id]);
    bench.click(0, NONE);
    bench.page.set_search("");
    assert_eq!(bench.selected(), [8]);
    bench.page.set_search("today");
    let tomorrow = today().plus(1);
    bench.page.set_items(items, HashSet::new(), tomorrow);
    assert!(bench.page.listing.ids.is_empty());
}
