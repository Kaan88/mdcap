use super::*;
use crate::icons;
use mdshared_text::bitmap::Bitmap;
use mdshared_ui::gfx::{Gfx, rgb};
use mdshared_ui::theme::{DARK, LIGHT};
use mdshared_ui::tokens::{HIGH_CONTRAST_DARK, HIGH_CONTRAST_LIGHT, accented};

/// A tool or a command by its name.
pub(crate) type Key = &'static str;

fn words(_: Face, size: f32, s: &str) -> f32 {
    s.chars().count() as f32 * size * 0.54
}

fn icon(key: Key, icon: &'static str) -> Item<Key> {
    Item::icon(key, icon, key)
}

const SELECT: [(Key, &str); 2] = [("Select", icons::SELECT), ("Crop", icons::CROP)];
const DRAW: [(Key, &str); 6] = [
    ("Arrow", icons::ARROW),
    ("Rectangle", icons::RECT),
    ("Ellipse", icons::ELLIPSE),
    ("Pen", icons::PEN),
    ("Highlighter", icons::MARKER),
    ("Text", icons::TEXT),
];
const MARK: [(Key, &str); 5] = [
    ("Step", icons::STEP),
    ("Callout", icons::CALLOUT),
    ("Redact", icons::REDACT),
    ("Spotlight", icons::SPOTLIGHT),
    ("Magnifier", icons::MAGNIFIER),
];
const BEHIND: [(Key, &str); 3] = [
    ("Line", icons::LINE),
    ("Measure", icons::MEASURE),
    ("Colour picker", icons::PICK),
];

fn group(list: &[(Key, &'static str)], tool: Key) -> Vec<Item<Key>> {
    list.iter()
        .map(|&(k, i)| icon(k, i).on(k == tool))
        .collect()
}

const COLOURS: [(Key, u32); 6] = [
    ("Red", 0xE5484D),
    ("Amber", 0xF2A31B),
    ("Green", 0x2E9E5B),
    ("Blue", 0x2F7BF6),
    ("Black", 0x15171A),
    ("White", 0xFFFFFF),
];

pub(crate) fn options(name: &str, colour: Key, object: bool) -> Options<Key> {
    Options {
        name: name.into(),
        colours: COLOURS
            .iter()
            .map(|&(k, hex)| Item::swatch(k, rgb(hex), k).on(k == colour))
            .collect(),
        custom: Some(icon("Other colour", glyph::PLUS)),
        widths: [("2", 2.), ("4", 4.), ("6", 6.), ("9", 9.)]
            .iter()
            .map(|&(k, w)| Item::weight(k, w, k).on(k == "4"))
            .collect(),
        choices: vec![Choice {
            name: "Ends".into(),
            items: vec![
                icon("One end", icons::END_ONE).on(true),
                icon("Both ends", icons::END_BOTH),
                icon("No end", icons::END_NONE),
            ],
        }],
        arrange: if object {
            vec![
                icon("Duplicate", icons::DUPLICATE),
                icon("Send backward", icons::BACKWARD),
                icon("Bring forward", icons::FORWARD),
                icon("Delete", glyph::DELETE),
            ]
        } else {
            Vec::new()
        },
        rest: "More options",
        open: false,
    }
}

fn history() -> Vec<Item<Key>> {
    vec![
        icon("Undo", glyph::UNDO),
        icon("Redo", glyph::REDO).enabled(false),
    ]
}

fn editor(tool: Key, options: Option<Options<Key>>) -> Spec<Key> {
    Spec {
        tools: vec![group(&SELECT, tool), group(&DRAW, tool), group(&MARK, tool)],
        more: More {
            key: "More tools",
            items: group(&BEHIND, tool),
            open: false,
        },
        history: history(),
        options,
        deliver: None,
    }
}

pub(crate) fn overlay(tool: Key, options: Option<Options<Key>>) -> Spec<Key> {
    Spec {
        tools: vec![
            group(&SELECT[..1], tool),
            group(&DRAW, tool),
            group(&MARK, tool),
        ],
        more: More {
            key: "More tools",
            items: group(&BEHIND[..2], tool),
            open: false,
        },
        history: history(),
        options,
        deliver: Some(Deliver {
            cells: vec![
                icon("Copy text", icons::TEXT_SCAN),
                icon("Pin", glyph::PIN),
                icon("Drag out", icons::GRIP),
                icon("Save", glyph::SAVE),
            ],
            primary: Item::button("Copy", Some(glyph::COPY), "Copy", true, "Copy · Enter"),
            tail: vec![icon("More", glyph::MORE), icon("Close", glyph::CLOSE)],
        }),
    }
}

fn stage(w: f32) -> Place {
    Place::Stage(Rect::new(129., 89., w, 651.))
}

const WORK: Rect = Rect::new(0., 0., 1440., 766.);

fn on(selection: Rect) -> Place {
    Place::On {
        selection,
        work: WORK,
    }
}

fn keys(dock: &Dock<Key>, part: Part) -> Vec<Key> {
    dock.items()
        .filter(|p| p.part == part)
        .filter_map(|p| p.item.key)
        .collect()
}

fn inside(inner: Rect, outer: Rect) -> bool {
    inner.x >= outer.x - 0.01
        && inner.y >= outer.y - 0.01
        && inner.right() <= outer.right() + 0.01
        && inner.bottom() <= outer.bottom() + 0.01
}

fn apart(a: Rect, b: Rect) -> bool {
    a.right() <= b.x + 0.01
        || b.right() <= a.x + 0.01
        || a.bottom() <= b.y + 0.01
        || b.bottom() <= a.y + 0.01
}

fn sound(dock: &Dock<Key>) {
    let (tools, options) = dock.rows();
    let placed: Vec<_> = dock.items().collect();
    for (i, a) in placed.iter().enumerate() {
        let room = match a.part {
            Part::Option | Part::Rest => options.unwrap(),
            Part::Flyout => dock.flyout().unwrap(),
            _ => tools,
        };
        assert!(inside(a.rect, room), "{a:?} leaves {room:?}");
        for b in &placed[i + 1..] {
            let layered = (a.part == Part::Flyout) != (b.part == Part::Flyout);
            assert!(layered || apart(a.rect, b.rect), "{a:?} meets {b:?}");
        }
        let covered = a.part != Part::Flyout
            && dock
                .flyout()
                .is_some_and(|f| f.contains(a.rect.cx(), a.rect.cy()));
        let hit = dock.hit(a.rect.cx(), a.rect.cy());
        if a.item.enabled && !covered {
            assert_eq!(hit, a.item.key);
        } else {
            assert_ne!(hit, a.item.key);
        }
    }
}

#[test]
fn every_item_is_hit_where_it_is_drawn_at_every_width() {
    for w in (240..1700).step_by(7) {
        for object in [false, true] {
            for open in [false, true] {
                let mut o = options("Highlighter", "Blue", object);
                o.open = open;
                sound(&Dock::layout(
                    editor("Arrow", Some(o.clone())),
                    stage(w as f32),
                    words,
                ));
                let place = Place::On {
                    selection: Rect::new(100., 200., 300., 200.),
                    work: Rect::new(0., 0., w as f32, 766.),
                };
                if w > 520 {
                    sound(&Dock::layout(overlay("Arrow", Some(o)), place, words));
                }
            }
        }
    }
}

#[test]
fn the_editors_dock_is_as_wide_as_its_tools_and_centred_over_the_stages_bottom() {
    let dock = Dock::layout(editor("Select", None), stage(991.), words);
    // 16 cells, four gaps and the padding, as in the design's measures.
    assert_eq!(dock.rect().w, 16. * CELL + 4. * 9. + 8.);
    assert_eq!(dock.rect().h, TOOLS_H);
    assert_eq!(dock.rect().bottom(), 740. - 16.);
    assert!((dock.rect().cx() - (129. + 991. / 2.)).abs() <= 1.);
    assert_eq!(dock.rows(), (dock.rect(), None));
}

#[test]
fn the_overlays_dock_ends_in_delivery_and_folds_only_the_tools() {
    let sel = Rect::new(564., 246., 780., 352.);
    let full = Dock::layout(overlay("Select", None), on(sel), words);
    let narrow = Place::On {
        selection: sel,
        work: Rect::new(0., 0., 900., 766.),
    };
    let folded = Dock::layout(overlay("Select", None), narrow, words);
    // The five marking tools and their gap went.
    assert_eq!(full.rect().w - folded.rect().w, 5. * CELL + 9.);
    assert_eq!(
        keys(&full, Part::Deliver),
        [
            "Copy text",
            "Pin",
            "Drag out",
            "Save",
            "Copy",
            "More",
            "Close"
        ]
    );
    assert_eq!(keys(&full, Part::Deliver), keys(&folded, Part::Deliver));
    let behind: Vec<_> = folded.behind_more().iter().filter_map(|i| i.key).collect();
    assert_eq!(behind[..5], MARK.map(|(k, _)| k));
    assert_eq!(behind[5..], ["Line", "Measure"]);
}

#[test]
fn the_marking_tools_go_behind_more_tools_and_then_the_drawing_tools() {
    let at = |room: f32| Dock::layout(editor("Arrow", None), stage(room + 32.), words);
    let all = at(620.);
    assert_eq!(keys(&all, Part::Tool).len(), 15);
    assert_eq!(all.behind_more().len(), 3);
    let less = at(619.);
    assert!(less.item("Step").is_none() && less.item("Arrow").is_some());
    let least = at(430.);
    assert_eq!(keys(&least, Part::Tool), ["Select", "Crop", "Undo", "Redo"]);
    assert_eq!(keys(&least, Part::More), ["More tools"]);
    let behind: Vec<_> = least.behind_more().iter().filter_map(|i| i.key).collect();
    let order: Vec<_> = DRAW
        .iter()
        .chain(&MARK)
        .chain(&BEHIND)
        .map(|t| t.0)
        .collect();
    assert_eq!(behind, order);
}

#[test]
fn more_tools_shows_the_tool_in_use_when_it_is_behind_it() {
    let cell = |tool, room| {
        let dock = Dock::layout(editor(tool, None), stage(room), words);
        let (item, _) = dock.item("More tools").unwrap();
        (item.art.clone(), item.on)
    };
    assert_eq!(cell("Arrow", 991.), (Art::Icon(glyph::MORE), false));
    assert_eq!(cell("Line", 991.), (Art::Icon(icons::LINE), true));
    assert_eq!(cell("Redact", 991.), (Art::Icon(glyph::MORE), false));
    assert_eq!(cell("Redact", 600.), (Art::Icon(icons::REDACT), true));
}

#[test]
fn nothing_behind_more_tools_leaves_the_cell_out() {
    let mut spec = editor("Arrow", None);
    spec.more.items.clear();
    let dock = Dock::layout(spec, stage(991.), words);
    assert!(dock.item("More tools").is_none());
    assert_eq!(dock.rect().w, 15. * CELL + 3. * 9. + 8.);
}

#[test]
fn options_leave_as_ends_widths_arranging_and_colours_and_two_colours_stay() {
    let parts = Widths {
        name: 32.,
        colours: 7,
        widths: 120.,
        choices: vec![90.],
        arrange: 120.,
    };
    let mut seen = Vec::new();
    for w in (120..700).rev() {
        let shown = options_fit(w as f32, &parts);
        if seen.last() != Some(&shown) {
            seen.push(shown);
        }
    }
    let shown = |colours, choices, widths, arrange| Shown {
        colours,
        choices,
        widths,
        arrange,
    };
    assert_eq!(
        seen,
        [
            shown(7, 1, true, true),
            shown(7, 0, true, true),
            shown(7, 0, false, true),
            shown(7, 0, false, false),
            shown(6, 0, false, false),
            shown(5, 0, false, false),
            shown(4, 0, false, false),
            shown(3, 0, false, false),
            shown(2, 0, false, false),
        ]
    );
    // A tool with two choices loses the last one first.
    let two = Widths {
        choices: vec![90., 60.],
        widths: 0.,
        ..parts
    };
    let wide = 14. + 32. + 10. + 6. + 7. * 26. + 9. + 90. + 9. + 60. + 126.;
    assert_eq!(options_fit(wide, &two), shown(7, 2, true, true));
    assert_eq!(options_fit(wide - 1., &two), shown(7, 1, true, true));
}

#[test]
fn the_chosen_colour_stays_in_the_row_however_narrow_it_is() {
    for (k, _) in COLOURS {
        let mut o = options("Highlighter", k, true);
        o.open = true;
        // The least dock there is: Select, Crop, More tools, Undo and Redo.
        let dock = Dock::layout(editor("Highlighter", Some(o)), stage(240.), words);
        let row = keys(&dock, Part::Option);
        assert_eq!(row.len(), 2);
        assert!(row.contains(&k), "{k} left: {row:?}");
        // What is not in the row is in the flyout, once.
        let all = keys(&dock, Part::Flyout);
        assert_eq!(row.len() + all.len(), 7 + 4 + 3 + 4);
        assert!(all.iter().all(|k| !row.contains(k)));
    }
}

#[test]
fn choosing_a_tool_never_moves_the_tools() {
    let places = [
        stage(991.),
        on(Rect::new(564., 246., 780., 352.)),
        on(Rect::new(564., 350., 780., 392.)),
        on(Rect::new(0., 0., 1440., 810.)),
    ];
    for place in places {
        for spec in [editor, overlay] {
            let rest = Dock::layout(spec("Arrow", None), place, words);
            let o = options("Arrow", "Red", true);
            let open = Dock::layout(spec("Arrow", Some(o)), place, words);
            assert_eq!(rest.rows().0, open.rows().0);
            assert_eq!(rest.side(), open.side());
            for part in [Part::Tool, Part::More, Part::Deliver] {
                for key in keys(&rest, part) {
                    assert_eq!(rest.item(key).unwrap().1, open.item(key).unwrap().1);
                }
            }
            assert_eq!(open.rect().h, TOOLS_H + OPTIONS_H);
        }
    }
}

#[test]
fn the_dock_hangs_under_the_selection_or_over_it_or_lies_inside_it() {
    let layout = |r| {
        Dock::layout(
            overlay("Arrow", Some(options("Arrow", "Red", false))),
            on(r),
            words,
        )
    };
    let under = layout(Rect::new(564., 246., 780., 352.));
    assert_eq!(under.side(), Side::Under);
    let (tools, options) = under.rows();
    assert_eq!(tools.y, 246. + 352. + HANG);
    assert_eq!(options.unwrap().y, tools.bottom());

    let over = layout(Rect::new(564., 350., 780., 392.));
    assert_eq!(over.side(), Side::Over);
    let (tools, options) = over.rows();
    assert_eq!(tools.bottom(), 350. - HANG);
    assert_eq!(options.unwrap().bottom(), tools.y);

    // A whole display: inside, over the taskbar.
    let whole = layout(Rect::new(0., 0., 1440., 810.));
    assert_eq!(whole.side(), Side::Inside);
    assert_eq!(whole.rows().0.bottom(), WORK.bottom() - MARGIN);

    // Room is asked for both rows: 102 under the selection.
    let edge = WORK.bottom() - 102.;
    assert_eq!(
        layout(Rect::new(500., edge - 300., 300., 300.)).side(),
        Side::Under
    );
    assert_eq!(
        layout(Rect::new(500., edge - 299., 300., 300.)).side(),
        Side::Over
    );
}

#[test]
fn the_dock_is_pushed_in_from_the_displays_edges() {
    for x in [0., 1404.] {
        let dock = Dock::layout(
            overlay("Select", None),
            on(Rect::new(x, 160., 36., 36.)),
            words,
        );
        assert!(inside(dock.rect(), WORK.inset(EDGE)));
    }
    // On a second display the work area does not start at zero.
    let work = Rect::new(-1920., -200., 1920., 1040.);
    let selection = Rect::new(-1910., -190., 40., 1020.);
    let place = Place::On { selection, work };
    let dock = Dock::layout(overlay("Select", None), place, words);
    assert!(inside(dock.rect(), work));
    assert_eq!(dock.side(), Side::Inside);
}

#[test]
fn a_press_on_the_panel_that_hits_no_item_is_still_on_the_dock() {
    let dock = Dock::layout(editor("Arrow", None), stage(991.), words);
    let r = dock.rect();
    assert!(dock.contains(r.x + 1., r.y + 1.));
    assert_eq!(dock.hit(r.x + 1., r.y + 1.), None);
    assert!(!dock.contains(r.x - 1., r.y));
    let (redo, at) = dock.item("Redo").unwrap();
    assert!(!redo.enabled);
    assert_eq!(dock.hit(at.cx(), at.cy()), None);
}

#[test]
fn the_open_flyout_covers_what_is_under_it_and_opens_away_from_the_tools() {
    let mut o = options("Arrow", "Red", true);
    o.open = true;
    let dock = Dock::layout(editor("Arrow", Some(o.clone())), stage(511.), words);
    let flyout = dock.flyout().unwrap();
    let (_, cell) = dock.item("More options").unwrap();
    assert_eq!(flyout.bottom(), cell.y - 8.);
    assert_eq!(flyout.right(), cell.right());
    assert!(inside(flyout, dock.bounds()));
    assert!(dock.items().all(|p| p.open == (p.part == Part::Rest)));
    assert!(dock.contains(flyout.x + 2., flyout.y + 2.));
    assert_eq!(dock.hit(flyout.x + 2., flyout.y + 2.), None);

    let place = Place::On {
        selection: Rect::new(20., 100., 300., 200.),
        work: Rect::new(0., 0., 520., 766.),
    };
    let dock = Dock::layout(overlay("Arrow", Some(o)), place, words);
    let (flyout, (_, cell)) = (dock.flyout().unwrap(), dock.item("More options").unwrap());
    assert_eq!(flyout.y, cell.bottom() + 8.);
    // Closed, there is none, and the cell is still there.
    let dock = Dock::layout(
        editor("Arrow", Some(options("Arrow", "Red", true))),
        stage(511.),
        words,
    );
    assert!(dock.flyout().is_none() && dock.item("More options").is_some());
}

#[test]
fn a_tooltip_points_at_the_whole_panel_away_from_the_selection() {
    let dock = Dock::layout(
        editor("Arrow", Some(options("Arrow", "Red", false))),
        stage(991.),
        words,
    );
    let tip = dock.tip("Redact").unwrap();
    assert_eq!(tip.text, "Redact");
    assert_eq!((tip.anchor.y, tip.side), (dock.rect().y, TipSide::Above));
    assert_eq!(tip.anchor.x, dock.item("Redact").unwrap().1.x);
    let under = on(Rect::new(564., 246., 780., 352.));
    let dock = Dock::layout(overlay("Arrow", None), under, words);
    let tip = dock.tip("Copy").unwrap();
    assert_eq!((tip.text, tip.side), ("Copy · Enter", TipSide::Below));
    assert_eq!(dock.tip("Nothing"), None);
}

#[test]
fn a_word_takes_the_room_it_needs() {
    let mut o = options("Redact", "Black", false);
    o.widths.clear();
    o.choices = vec![Choice {
        name: "Style".into(),
        items: ["Solid", "Pixelate", "Blur"]
            .map(|k| Item::text(k, k, k))
            .into(),
    }];
    let dock = Dock::layout(editor("Redact", Some(o)), stage(991.), words);
    let w = |k| dock.item(k).unwrap().1.w;
    assert_eq!(
        w("Pixelate"),
        (words(Face::Ui, 12., "Pixelate") + 14.).round()
    );
    assert!(w("Blur") >= OPTION && w("Pixelate") > w("Solid"));
}

// ---- Pixels ------------------------------------------------------------------------------------

fn teal(dark: bool) -> Palette {
    if dark {
        accented(&DARK, rgb(0x56C2D6))
    } else {
        accented(&LIGHT, rgb(0x136F84))
    }
}

fn drawn(dock: &Dock<Key>, pal: &Palette, state: &State<Key>, scale: f32) -> Bitmap {
    let mut bmp = Bitmap::new((1440. * scale) as u32, (810. * scale) as u32);
    bmp.clear(pal.page);
    let mut gfx = Gfx::new();
    dock.draw(&mut Painter::new(&mut bmp, &mut gfx, scale), pal, state);
    bmp
}

fn pixel(bmp: &Bitmap, x: f32, y: f32, scale: f32) -> Rgb {
    let at = ((y * scale) as usize * bmp.width as usize + (x * scale) as usize) * 4;
    [bmp.pixels[at + 2], bmp.pixels[at + 1], bmp.pixels[at]]
}

#[test]
fn the_width_of_the_primary_button_is_the_toolkits() {
    let mut bmp = Bitmap::new(1, 1);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.);
    let place = on(Rect::new(564., 246., 780., 352.));
    let dock = Dock::layout(overlay("Select", None), place, |f, s, t| p.measure(f, s, t));
    let w = dock.item("Copy").unwrap().1.w;
    assert_eq!(w, button::width_with_icon(&mut p, "Copy", Kind::Primary));
}

#[test]
fn a_cell_shows_its_state_and_a_disabled_one_shows_none() {
    let dock = Dock::layout(editor("Arrow", None), stage(991.), words);
    for (scale, dark) in [(1., false), (1.5, true), (2., false)] {
        let pal = teal(dark);
        let corner = |bmp: &Bitmap, key| {
            let (_, r) = dock.item(key).unwrap();
            pixel(bmp, r.x + 5., r.cy(), scale)
        };
        let rest = drawn(&dock, &pal, &State::default(), scale);
        assert_eq!(corner(&rest, "Arrow"), look::tint(&pal, pal.popup));
        assert_eq!(corner(&rest, "Pen"), pal.popup);
        let state = |key| State {
            hover: Some(key),
            ..Default::default()
        };
        let hover = drawn(&dock, &pal, &state("Pen"), scale);
        assert_eq!(corner(&hover, "Pen"), pal.hover);
        assert_eq!(corner(&hover, "Ellipse"), pal.popup);
        let pressed = State {
            pressed: Some("Pen"),
            ..state("Pen")
        };
        let pressed = drawn(&dock, &pal, &pressed, scale);
        assert_eq!(corner(&pressed, "Pen"), pal.press);
        // Redo has nothing to redo: the pointer over it changes nothing.
        let off = drawn(&dock, &pal, &state("Redo"), scale);
        assert_eq!(off.pixels, rest.pixels);
        let focus = State {
            focus: Some("Pen"),
            ..Default::default()
        };
        let focus = drawn(&dock, &pal, &focus, scale);
        let (_, r) = dock.item("Pen").unwrap();
        assert_eq!(pixel(&focus, r.x + 0.75, r.cy(), scale), pal.accent);
        assert_eq!(pixel(&focus, r.x + 5., r.cy(), scale), pal.popup);
        assert_eq!(pixel(&focus, r.x - 1., r.cy(), scale), pal.popup);
    }
}

#[test]
fn drawing_stays_inside_the_bounds() {
    let mut o = options("Arrow", "Red", true);
    o.open = true;
    let docks = [
        Dock::layout(editor("Arrow", Some(o.clone())), stage(511.), words),
        Dock::layout(
            overlay("Arrow", Some(o)),
            on(Rect::new(400., 246., 300., 252.)),
            words,
        ),
    ];
    for dock in &docks {
        for scale in [1., 1.5] {
            for pal in [
                teal(false),
                teal(true),
                HIGH_CONTRAST_LIGHT,
                HIGH_CONTRAST_DARK,
            ] {
                let bmp = drawn(dock, &pal, &State::default(), scale);
                let b = dock.bounds();
                for (i, px) in bmp.pixels.as_chunks::<4>().0.iter().enumerate() {
                    let (x, y) = (i as u32 % bmp.width, i as u32 / bmp.width);
                    let (x, y) = ((x as f32 + 0.5) / scale, (y as f32 + 0.5) / scale);
                    assert!(
                        b.contains(x, y) || [px[2], px[1], px[0]] == pal.page,
                        "{x}, {y} is outside {b:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn high_contrast_has_an_edge_and_no_shadow_and_a_solid_choice() {
    let dock = Dock::layout(editor("Arrow", None), stage(991.), words);
    for pal in [HIGH_CONTRAST_LIGHT, HIGH_CONTRAST_DARK] {
        let bmp = drawn(&dock, &pal, &State::default(), 1.);
        let r = dock.rect();
        assert_eq!(pixel(&bmp, r.cx(), r.bottom() - 0.5, 1.), pal.popup_line);
        assert_eq!(pixel(&bmp, r.cx(), r.bottom() + 1.5, 1.), pal.page);
        let (_, arrow) = dock.item("Arrow").unwrap();
        assert_eq!(pixel(&bmp, arrow.x + 5., arrow.cy(), 1.), pal.accent);
    }
}

#[test]
fn the_options_row_grows_out_of_the_tools_row() {
    let with = Dock::layout(
        editor("Arrow", Some(options("Arrow", "Red", true))),
        stage(991.),
        words,
    );
    let without = Dock::layout(editor("Arrow", None), stage(991.), words);
    let pal = teal(false);
    let grown = |grown| State {
        grown,
        ..Default::default()
    };
    let closed = drawn(&with, &pal, &grown(0.), 1.);
    assert!(closed.pixels == drawn(&without, &pal, &State::default(), 1.).pixels);
    let half = drawn(&with, &pal, &grown(0.5), 1.);
    let row = with.rows().1.unwrap();
    assert_eq!(pixel(&half, row.cx(), row.bottom() - 6., 1.), pal.popup);
    assert_ne!(pixel(&half, row.cx(), row.y + 6., 1.), pal.popup);
}

/// Writes the docks for a person to look at: `MDCAP_SPECIMEN=dir cargo test -p mdcap-draw
/// specimen -- --ignored`.
#[test]
#[ignore = "writes pictures to look at"]
fn specimen_of_the_docks() {
    let dir = std::path::PathBuf::from(
        std::env::var("MDCAP_SPECIMEN").unwrap_or_else(|_| "/tmp/mdcap-specimen".into()),
    );
    std::fs::create_dir_all(&dir).unwrap();
    let mut gfx = Gfx::new();
    for (theme, pal) in [
        ("light", teal(false)),
        ("dark", teal(true)),
        ("hc-light", HIGH_CONTRAST_LIGHT),
        ("hc-dark", HIGH_CONTRAST_DARK),
    ] {
        for scale in [1., 1.5, 2.] {
            let mut bmp = Bitmap::new((1000. * scale) as u32, (1080. * scale) as u32);
            let mut p = Painter::new(&mut bmp, &mut gfx, scale);
            let ground = if look::high_contrast(&pal, false) {
                pal.page
            } else if pal.dark {
                mdshared_ui::gfx::mix(pal.page, [0; 3], 0.34)
            } else {
                mdshared_ui::gfx::mix(pal.page, [0; 3], 0.085)
            };
            p.fill(Rect::new(0., 0., 1000., 1080.), ground);
            let at = |y: f32, w: f32| Place::Stage(Rect::new(0., y, w, 130.));
            let mut show = |spec, place, state: State<Key>| {
                let dock = Dock::layout(spec, place, |f, s, t| p.measure(f, s, t));
                dock.draw(&mut p, &pal, &state);
                if let Some(tip) = state.hover.and_then(|k| dock.tip(k)) {
                    let area = Rect::new(0., 0., 1000., 1080.);
                    mdshared_ui::overlay::Bubble::tip_beside(
                        &mut p, tip.text, tip.anchor, area, 300., tip.side, 6.,
                    )
                    .draw(&mut p, &pal);
                }
            };
            let object = || Some(options("Arrow", "Red", true));
            show(editor("Arrow", object()), at(0., 1000.), State::default());
            show(
                editor("Select", None),
                at(80., 1000.),
                State {
                    hover: Some("Redact"),
                    focus: Some("Pen"),
                    ..Default::default()
                },
            );
            let mut o = object().unwrap();
            o.open = true;
            show(
                editor("Arrow", Some(o)),
                Place::Stage(Rect::new(0., 200., 480., 260.)),
                State::default(),
            );
            let mut redact = options("Redact", "Black", true);
            redact.widths.clear();
            redact.choices = vec![
                Choice {
                    name: "Style".into(),
                    items: ["Solid", "Pixelate", "Blur"]
                        .map(|k| Item::text(k, k, k).on(k == "Solid"))
                        .into(),
                },
                Choice {
                    name: "Block".into(),
                    items: ["8", "12", "16", "24"]
                        .map(|k| Item::text(k, k, k).on(k == "12"))
                        .into(),
                },
            ];
            redact.open = true;
            show(
                editor("Redact", Some(redact)),
                Place::Stage(Rect::new(480., 200., 520., 260.)),
                State::default(),
            );
            // The overlay's, over a light and a dark half of a dimmed desktop.
            p.fill(Rect::new(0., 480., 500., 600.), rgb(0x8A8F96));
            p.fill(Rect::new(500., 480., 500., 600.), rgb(0x0E1116));
            let work = Rect::new(0., 480., 1000., 600.);
            let mut show = |spec, selection: Rect, state: State<Key>| {
                let place = Place::On { selection, work };
                p.fill(selection, [255; 3]);
                crate::marks::frame(&mut p, selection, 1., look::FRAME);
                crate::marks::draw_handles(&mut p, selection, look::FRAME);
                let dock = Dock::layout(spec, place, |f, s, t| p.measure(f, s, t));
                dock.draw(&mut p, &pal, &state);
            };
            show(
                overlay("Arrow", object()),
                Rect::new(300., 520., 400., 90.),
                State {
                    hover: Some("Copy"),
                    ..Default::default()
                },
            );
            show(
                overlay("Select", None),
                Rect::new(940., 760., 36., 36.),
                State::default(),
            );
            show(
                overlay("Rectangle", Some(options("Rectangle", "White", false))),
                Rect::new(200., 1000., 600., 50.),
                State::default(),
            );
            let path = dir.join(format!("dock-{theme}-{scale}.png"));
            bmp.write_png(&path).unwrap();
        }
    }
}
