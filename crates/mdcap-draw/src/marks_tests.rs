use super::*;
use crate::icons;
use crate::look::{AMBER, RED};
use mdshared_text::bitmap::Bitmap;
use mdshared_ui::gfx::{Gfx, rgb};
use mdshared_ui::glyph;

const AREA: Rect = Rect::new(0., 0., 400., 300.);
/// The icons the design added.
const ICONS: [&str; 18] = [
    icons::TEXT_SCAN,
    icons::GRIP,
    icons::LIBRARY,
    icons::CAMERA,
    icons::VIDEO,
    icons::STAR,
    icons::PEN_MARK,
    icons::QR,
    icons::REGION,
    icons::WINDOW,
    icons::SCREEN,
    icons::LASSO,
    icons::SCROLL,
    icons::POINTER,
    icons::SIZE,
    icons::END_ONE,
    icons::END_BOTH,
    icons::END_NONE,
];
const GROUND: Rgb = [90, 120, 150];

fn words(_: Face, size: f32, s: &str) -> f32 {
    s.chars().count() as f32 * size * 0.55
}

fn drawn(scale: f32, draw: impl FnOnce(&mut Painter)) -> Bitmap {
    let mut bmp = Bitmap::new((AREA.w * scale) as u32, (AREA.h * scale) as u32);
    bmp.clear(GROUND);
    let mut gfx = Gfx::new();
    draw(&mut Painter::new(&mut bmp, &mut gfx, scale));
    bmp
}

/// A device pixel.
fn at(bmp: &Bitmap, x: i32, y: i32) -> Rgb {
    let i = (y as usize * bmp.width as usize + x as usize) * 4;
    [bmp.pixels[i + 2], bmp.pixels[i + 1], bmp.pixels[i]]
}

/// Whether nothing but the ground is outside `bounds`.
fn kept_to(bmp: &Bitmap, bounds: Rect, scale: f32) -> bool {
    (0..bmp.height as i32).all(|y| {
        (0..bmp.width as i32).all(|x| {
            let point = ((x as f32 + 0.5) / scale, (y as f32 + 0.5) / scale);
            bounds.contains(point.0, point.1) || at(bmp, x, y) == GROUND
        })
    })
}

#[test]
fn a_frame_is_as_thick_on_every_side_with_a_halo_and_leaves_the_inside_alone() {
    // A selection is in device pixels, so at 150 % its logical edges fall between the pixels.
    for scale in [1., 1.25, 1.5, 1.75, 2.] {
        for thick in [1., 2.] {
            let (x0, y0, x1, y1) = (61, 40, 208, 133);
            let r = Rect::new(
                x0 as f32 / scale,
                y0 as f32 / scale,
                (x1 - x0) as f32 / scale,
                (y1 - y0) as f32 / scale,
            );
            let bmp = drawn(scale, |p| frame(p, r, thick, FRAME));
            let t = (thick * scale).round() as i32;
            let (cx, cy) = ((x0 + x1) / 2, (y0 + y1) / 2);
            // From each side outwards: the line, the halo, and nothing.
            let sides = [
                (x0, cy, -1, 0),
                (x1 - 1, cy, 1, 0),
                (cx, y0, 0, -1),
                (cx, y1 - 1, 0, 1),
            ];
            for (x, y, dx, dy) in sides {
                assert_eq!(at(&bmp, x, y), GROUND, "inside at {scale}");
                for i in 1..=t {
                    assert_eq!(at(&bmp, x + dx * i, y + dy * i), FRAME, "line at {scale}");
                }
                let halo = at(&bmp, x + dx * (t + 1), y + dy * (t + 1));
                assert!(halo != GROUND && halo[0] < GROUND[0], "halo at {scale}");
                let far = t + 1 + scale.round() as i32;
                assert_eq!(at(&bmp, x + dx * far, y + dy * far), GROUND);
            }
            assert!(kept_to(&bmp, frame_bounds(r, thick), scale));
        }
    }
}

#[test]
fn a_dashed_frame_shows_its_line_and_its_gaps() {
    let r = Rect::new(60., 40., 200., 100.);
    let bmp = drawn(1., |p| frame_dashed(p, r, 2., WHITE));
    let row: Vec<_> = (60..260).map(|x| at(&bmp, x, 38)).collect();
    assert!(row.contains(&WHITE));
    assert!(row.iter().any(|c| c[0] < GROUND[0]));
    assert_eq!(at(&bmp, 160, 90), GROUND);
}

#[test]
fn a_selection_has_eight_handles_and_small_ones_keep_only_their_corners() {
    let count = |w, h| handles(Rect::new(10., 10., w, h)).len();
    assert_eq!(count(200., 100.), 8);
    assert_eq!(count(56., 56.), 8);
    assert_eq!(count(200., 55.), 6);
    assert_eq!(count(55., 200.), 6);
    assert_eq!(count(36., 36.), 4);
    // A thin strip is long enough for middles but has no room for them.
    assert_eq!(count(200., 20.), 4);
    let spots = handles(Rect::new(10., 20., 200., 100.));
    let spot = |h| spots.iter().find(|s| s.handle == h).unwrap();
    let nw = spot(Handle::NW);
    assert_eq!((nw.x, nw.y, nw.radius), (9.5, 19.5, 5.));
    let e = spot(Handle::E);
    assert_eq!((e.x, e.y, e.radius), (210.5, 70., 4.));
    let r = Rect::new(60., 40., 200., 100.);
    let bmp = drawn(2., |p| draw_handles(p, r, FRAME));
    assert_eq!(at(&bmp, 520, 180), FRAME);
    assert!(kept_to(&bmp, frame_bounds(r, 1.), 2.));
}

#[test]
fn a_handle_is_round_at_every_scale() {
    for scale in [1., 1.25, 1.5, 1.75, 2.] {
        let r = Rect::new(60.4, 40.2, 200., 100.);
        let bmp = drawn(scale, |p| draw_handles(p, r, FRAME));
        // The middle of the top: as many pixels of each colour across as down.
        let (x, y) = ((r.cx() * scale) as i32, ((r.y - 0.5) * scale) as i32);
        let near = (-12 * scale as i32)..(12 * scale as i32);
        let across = |c| near.clone().filter(|d| at(&bmp, x + d, y) == c).count();
        let down = |c| near.clone().filter(|d| at(&bmp, x, y + d) == c).count();
        for colour in [FRAME, WHITE] {
            assert!(across(colour) > 0);
            assert_eq!(across(colour), down(colour), "at {scale}");
        }
    }
}

#[test]
fn the_crosshair_crosses_the_display_and_leaves_the_pixel_free() {
    let area = Rect::new(-100., -50., 300., 200.);
    let bars = crosshair(area, 20., 30., 1.);
    assert_eq!(bars[0], Rect::new(-100., 30., 113., 1.));
    assert_eq!(bars[1], Rect::new(28., 30., 172., 1.));
    assert_eq!(bars[2], Rect::new(20., -50., 1., 73.));
    assert_eq!(bars[3], Rect::new(20., 38., 1., 112.));
    // At the display's edge a bar can be gone, never negative.
    for bar in crosshair(area, -99., 149., 1.) {
        assert!(bar.w >= 0. && bar.h >= 0.);
    }
    let bmp = drawn(1., |p| draw_crosshair(p, AREA, 200., 150.));
    for d in -6..=7 {
        assert_eq!(at(&bmp, 200 + d, 150), GROUND);
        assert_eq!(at(&bmp, 200, 150 + d), GROUND);
    }
    assert!(at(&bmp, 5, 150)[0] > GROUND[0] && at(&bmp, 5, 151)[0] < GROUND[0]);
    assert!(at(&bmp, 200, 290)[0] > GROUND[0] && at(&bmp, 201, 290)[0] < GROUND[0]);
}

fn size() -> Tag {
    Tag::new(Plate::Tag, [Bit::Text("780 × 352".into())], words)
}

#[test]
fn a_tag_is_over_its_rectangle_or_inside_it_near_the_top() {
    let tag = size();
    assert_eq!(tag.rect().h, TAG_H);
    assert_eq!(
        tag.rect().w,
        (words(Face::Semibold, 12., "780 × 352") + 18.).ceil()
    );
    let over = tag.clone().over(Rect::new(50., 35., 200., 100.), AREA);
    assert_eq!((over.rect().x, over.rect().bottom()), (49., 35. - 7.));
    let inside = tag.clone().over(Rect::new(50., 34., 200., 100.), AREA);
    assert_eq!((inside.rect().x, inside.rect().y), (58., 42.));
    // A whole display, and a selection at its right edge.
    let whole = tag.clone().over(Rect::new(-2., -2., 404., 304.), AREA);
    assert_eq!((whole.rect().x, whole.rect().y), (8., 8.));
    let edge = tag.over(Rect::new(390., 100., 8., 8.), AREA);
    assert_eq!(edge.rect().right(), 396.);
}

#[test]
fn a_plate_beside_the_pointer_changes_sides_at_the_displays_edges() {
    let tag = size();
    let r = tag.clone().beside(100., 100., AREA).rect();
    assert_eq!((r.x, r.y), (114., 114.));
    let r = tag.beside(390., 295., AREA).rect();
    assert_eq!((r.right(), r.bottom()), (376., 281.));
}

#[test]
fn a_notice_has_its_action_after_a_line_and_nothing_else_is_pressed() {
    let bits = [
        done(),
        Bit::Text("Saved".into()),
        Bit::Soft("Pictures".into()),
        Bit::Action("Show".into()),
    ];
    let notice = Tag::new(Plate::Notice, bits, words).at(20., 40.);
    let (r, action) = (notice.rect(), notice.action().unwrap());
    assert_eq!(
        (r.h, action.h, action.right()),
        (NOTICE_H, NOTICE_H, r.right())
    );
    assert!(action.x > r.x + 14. + 14. + 7. + words(Face::Semibold, 12., "Saved"));
    assert_eq!(size().action(), None);
    for scale in [1., 1.5] {
        let bmp = drawn(scale, |p| notice.draw(p));
        assert!(kept_to(&bmp, notice.bounds(), scale));
        let ground = ((r.x + 8.) * scale, r.cy() * scale);
        assert_eq!(at(&bmp, ground.0 as i32, ground.1 as i32), PLATE);
    }
}

#[test]
fn a_notice_on_a_sprite_is_see_through_outside_its_plate() {
    use mdcap_model::geom::Rect as Device;
    let mut draw = crate::Draw::new(false);
    let bits = [done(), Bit::Text("Copied".into())];
    let notice = Tag::new(Plate::Notice, bits, |f, s, t| draw.measure(144, f, s, t)).at(40., 40.);
    let rect = Device::new(0, 0, 400, 200);
    let sprite = draw
        .sprite(rect, rect, 144, |p, _, _| notice.draw(p))
        .unwrap();
    let alpha =
        |x: f32, y: f32| sprite.bgra[((y * 1.5) as usize * 400 + (x * 1.5) as usize) * 4 + 3];
    let r = notice.rect();
    assert_eq!(alpha(r.x + 8., r.cy()), 255);
    assert_eq!(alpha(2., 2.), 0);
    let shadow = alpha(r.cx(), r.bottom() + 4.);
    assert!(shadow > 0 && shadow < 255);
}

#[test]
fn the_loupe_keeps_clear_of_the_pointer_and_inside_the_display() {
    let area = Rect::new(0., 0., 800., 600.);
    let first = Loupe::place(100., 100., area).unwrap();
    assert_eq!((first.pixels.x, first.pixels.y), (122., 122.));
    assert_eq!(first.pixels.w, 132.);
    for (x, y) in [(5., 5.), (795., 5.), (5., 595.), (795., 595.), (400., 300.)] {
        let l = Loupe::place(x, y, area).unwrap();
        assert!(!l.plate.contains(x, y));
        assert!(l.plate.x >= 0. && l.plate.right() <= 800.);
        assert!(l.plate.y >= 0. && l.plate.bottom() <= 600.);
    }
    assert_eq!(
        Loupe::place(100., 100., Rect::new(0., 0., 200., 200.)),
        None
    );
}

#[test]
fn the_loupe_rings_its_middle_pixel() {
    let l = Loupe::place(20., 20., AREA).unwrap();
    let middle = rgb(0x5B5BD6);
    let pixel = |i, j| {
        if (i, j) == (5, 5) {
            middle
        } else {
            rgb(0xEEEEEE)
        }
    };
    for scale in [1., 1.5, 2.] {
        let bmp = drawn(scale, |p| l.draw(p, pixel, (983, 421)));
        assert!(kept_to(&bmp, l.bounds(), scale));
        let (x, y) = (l.pixels.cx() * scale, l.pixels.cy() * scale);
        assert_eq!(at(&bmp, x as i32, y as i32), middle);
        // The white ring is outside the black one, which is outside the cell.
        let line = scale.round() as i32;
        let out = (LOUPE_CELL / 2. * scale) as i32 + line + 1;
        assert_eq!(at(&bmp, x as i32 - out, y as i32), WHITE);
    }
}

#[test]
fn a_card_fits_the_picture_and_always_holds_its_actions() {
    let work = Rect::new(0., 0., 1440., 766.);
    let card = CornerCard::place((1624, 920), work).picture;
    assert_eq!((card.w, card.h), (232., 131.));
    assert_eq!((card.right(), card.bottom()), (1424., 750.));
    for size in [(300, 9000), (9000, 40), (1, 1), (1920, 1080)] {
        let card = CornerCard::place(size, work);
        let r = card.picture;
        assert!(r.w >= CARD_MIN.0 && r.w <= CARD_MAX.0);
        assert!(r.h >= CARD_MIN.1 && r.h <= CARD_MAX.1);
        let actions = card.actions(4);
        assert_eq!(actions.len(), 4);
        assert!(actions[0].x >= r.x + 6. && actions[3].right() == r.right() - 6.);
        let tag = card.tag(size_tag());
        assert!(tag.rect().y >= actions[0].bottom());
    }
}

fn size_tag() -> Tag {
    size()
}

#[test]
fn a_card_shows_the_picture_with_round_corners_on_an_edge() {
    let card = CornerCard::place((400, 300), AREA);
    for scale in [1., 1.5] {
        let bmp = drawn(scale, |p| card.draw(p, |p, r, k| p.rbox(r, k, RED)));
        assert!(kept_to(&bmp, card.bounds(), scale));
        let r = card.picture;
        let on = |x: f32, y: f32| at(&bmp, (x * scale) as i32, (y * scale) as i32);
        assert_eq!(on(r.cx(), r.cy()), RED);
        assert_eq!(on(r.cx(), r.y - 0.5), WHITE);
        // The desktop shows at the very corner, in the shadow.
        assert!(on(r.x - 0.5, r.y - 0.5)[0] <= GROUND[0]);
    }
}

#[test]
fn icons_stay_inside_their_grid_and_leave_ink_at_both_sizes() {
    for icon in ICONS {
        for scale in [1., 2.] {
            let bmp = drawn(scale, |p| p.icon(icon, 16., 50., 50., WHITE));
            assert!(
                kept_to(&bmp, Rect::new(41., 41., 18., 18.), scale),
                "{icon}"
            );
            let ink = bmp.pixels.as_chunks::<4>().0;
            assert!(ink.iter().any(|p| p[0] > 190), "{icon} is faint at {scale}");
        }
    }
}

/// Writes the marks and the icons for a person to look at: `MDCAP_SPECIMEN=dir cargo test -p
/// mdcap-draw specimen -- --ignored`.
#[test]
#[ignore = "writes pictures to look at"]
fn specimen_of_the_marks() {
    let dir = std::path::PathBuf::from(
        std::env::var("MDCAP_SPECIMEN").unwrap_or_else(|_| "/tmp/mdcap-specimen".into()),
    );
    std::fs::create_dir_all(&dir).unwrap();
    let mut gfx = Gfx::new();
    for scale in [1., 1.5, 2.] {
        let (w, h) = (900., 460.);
        let mut bmp = Bitmap::new((w * scale) as u32, (h * scale) as u32);
        let p = &mut Painter::new(&mut bmp, &mut gfx, scale);
        p.fill(Rect::new(0., 0., w / 2., h), rgb(0xF6F7F9));
        p.fill(Rect::new(w / 2., 0., w / 2., h), rgb(0x0E1116));
        for (i, x0) in [0., w / 2.].into_iter().enumerate() {
            let area = Rect::new(x0, 0., w / 2., h);
            let r = Rect::new(x0 + 20., 50., 130., 80.);
            frame(p, r, 1., FRAME);
            draw_handles(p, r, FRAME);
            let mut tag =
                |plate, bits: Vec<Bit>| Tag::new(plate, bits, |f, s, t| p.measure(f, s, t));
            let over = tag(Plate::Tag, vec![Bit::Text("130 × 80".into())]).over(r, area);
            let part = tag(
                Plate::Tag,
                vec![
                    Bit::Text("Orders by day".into()),
                    Bit::Soft("528 × 232".into()),
                ],
            );
            let warn = tag(
                Plate::Notice,
                vec![
                    Bit::Icon(glyph::WARN, rgb(0xFF8589)),
                    Bit::Text("Not saved".into()),
                    Bit::Soft("The disk is full".into()),
                    Bit::Action("Save as…".into()),
                ],
            );
            let copied = tag(
                Plate::Notice,
                vec![
                    done(),
                    Bit::Text("Copied".into()),
                    Bit::Soft("780 × 352".into()),
                ],
            );
            let live = tag(Plate::Tag, vec![Bit::Dot(RED), Bit::Mono("0:41".into())]);
            let on_card = tag(
                Plate::Tag,
                vec![
                    done(),
                    Bit::Text("Copied".into()),
                    Bit::Soft("Saved".into()),
                ],
            );
            over.draw(p);
            part.at(x0 + 20., 150.).draw(p);
            live.at(x0 + 190., 18.).draw(p);
            copied.at(x0 + 20., 186.).draw(p);
            warn.at(x0 + 20., 230.).draw(p);
            frame(p, Rect::new(x0 + 190., 50., 60., 40.), 2., RED);
            frame_dashed(p, Rect::new(x0 + 190., 110., 60., 40.), 2., WHITE);
            frame(p, Rect::new(x0 + 270., 110., 30., 30.), 2., AMBER);
            draw_handles(p, Rect::new(x0 + 270., 50., 30., 30.), FRAME);
            object_handle(p, x0 + 285., 100., rgb(0x136F84));
            let cross = Rect::new(x0 + 310., 10., 130., 60.);
            draw_crosshair(p, cross, x0 + 340., 40.);
            let bar = rgb(0x5B5BD6);
            let pixel = |i: usize, j: usize| if i > 4 && j > 4 { bar } else { rgb(0xE9ECF0) };
            let loupe = Loupe::place(x0 + 278., 62., area).unwrap();
            loupe.draw(p, pixel, [(983, 421), (-1920, -1079)][i]);
            let card = CornerCard::place((1624, 920), Rect::new(x0, 0., w / 2. - 180., h - 40.));
            card.draw(p, |p, r, k| p.rbox(r, k, rgb(0xB3C6DE)));
            card.tag(on_card).draw(p);
            let icons = [glyph::EDIT, glyph::PIN, glyph::DELETE, glyph::CLOSE];
            for (k, (r, icon)) in card.actions(4).into_iter().zip(icons).enumerate() {
                draw_quick(p, r, icon, k == 1);
            }
            let ink = if i == 0 { rgb(0x1F1F1F) } else { WHITE };
            for (k, icon) in ICONS.into_iter().enumerate() {
                p.icon(icon, 16., x0 + 20. + k as f32 * 24., h - 16., ink);
            }
        }
        let path = dir.join(format!("marks-{scale}.png"));
        bmp.write_png(&path).unwrap();
    }
}

#[test]
fn the_loupes_shadow_stays_in_the_room_kept_for_it() {
    let loupe = Loupe::place(300., 300., Rect::new(0., 0., 1440., 810.)).unwrap();
    let (b, room) = (loupe.bounds(), loupe.plate.inset(-LOUPE_ROOM));
    assert!(b.x >= room.x && b.y >= room.y);
    assert!(b.right() <= room.right() && b.bottom() <= room.bottom());
}
