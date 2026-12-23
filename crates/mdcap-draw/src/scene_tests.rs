use std::collections::HashSet;

use mdcap_model::recording::{Options, Sound};
use mdshared_text::bitmap::Bitmap;
use mdshared_text::image::{self, Image, Limits};

use super::*;
use crate::chooser::{Choose, chooser};
use crate::dock::{Dock, Place};
use crate::modes::{Mode, Modes};
use crate::running::Running;

const RED: Rgb = look::RED;

fn screen(dpi: u32) -> Screen {
    let s = dpi as f32 / 96.;
    let px = |v: f32| (v * s).round() as i32;
    Screen {
        rect: Rect::new(-px(1440.), 0, px(1440.), px(810.)),
        work: Rect::new(-px(1440.), 0, px(1440.), px(766.)),
        dpi,
    }
}

/// `rect` of a 96 dpi display at the origin, on `screen`.
fn on(screen: &Screen, x: f32, y: f32, w: f32, h: f32) -> Rect {
    screen.device(BoxRect::new(x, y, w, h))
}

/// The colour a sprite has at a desktop pixel: BGRA, or nothing outside it.
fn pixel(sprites: &[Rc<Sprite>], at: Pt) -> Option<[u8; 4]> {
    let sprite = sprites.iter().rfind(|s| s.rect.contains(at))?;
    let (x, y) = (at.x - sprite.rect.x, at.y - sprite.rect.y);
    let i = (y * sprite.rect.w + x) as usize;
    Some(sprite.bgra.as_chunks::<4>().0[i])
}

fn solid(c: Rgb) -> Option<[u8; 4]> {
    Some([c[2], c[1], c[0], 255])
}

#[test]
fn a_frame_lies_outside_what_is_taken_at_every_scale() {
    for dpi in [96, 120, 144, 192] {
        let screen = screen(dpi);
        let rect = on(&screen, 300., 200., 240., 160.);
        let mut draw = Draw::new(true);
        for thick in [1., 2.] {
            let sprites = draw.frame(&screen, 0, &Frame::new(rect, thick, look::FRAME));
            assert_eq!(sprites.len(), 4);
            for sprite in &sprites {
                assert_eq!(sprite.rect.intersect(rect), None, "{dpi}");
            }
            // The line touches what is taken on every side, and it is as thick on each.
            let (cx, cy) = (rect.x + rect.w / 2, rect.y + rect.h / 2);
            let line = (thick * dpi as f32 / 96. + 0.501).floor() as i32;
            for i in 0..line {
                for at in [
                    Pt::new(cx, rect.y - 1 - i),
                    Pt::new(cx, rect.bottom() + i),
                    Pt::new(rect.x - 1 - i, cy),
                    Pt::new(rect.right() + i, cy),
                ] {
                    assert_eq!(pixel(&sprites, at), solid(look::FRAME), "{dpi} {thick}");
                }
            }
            let halo = pixel(&sprites, Pt::new(cx, rect.y - 1 - line)).unwrap();
            assert!(halo[..3] == [0; 3] && (80..120).contains(&halo[3]));
        }
    }
}

#[test]
fn the_frame_of_a_whole_display_lies_inside_it() {
    let screen = screen(144);
    let sprites = Draw::new(false).frame(&screen, 0, &Frame::new(screen.rect, 1., look::FRAME));
    for corner in [
        Pt::new(screen.rect.x, 0),
        Pt::new(screen.rect.right() - 1, screen.rect.bottom() - 1),
    ] {
        assert_eq!(pixel(&sprites, corner), solid(look::FRAME));
    }
    for sprite in &sprites {
        assert_eq!(sprite.rect.intersect(screen.rect), Some(sprite.rect));
    }
}

#[test]
fn the_parts_of_a_repeated_capture_each_have_their_frame() {
    let screen = screen(96);
    let parts = [
        on(&screen, 100., 100., 48., 46.),
        on(&screen, 300., 90., 48., 30.),
    ];
    let mut draw = Draw::new(false);
    let sprites: Vec<_> = (0..)
        .zip(parts)
        .flat_map(|(i, part)| draw.frame(&screen, i, &Frame::new(part, 1., look::FRAME)))
        .collect();
    assert_eq!(sprites.len(), 8);
    let near = |part: Rect| Rect::new(part.x - 2, part.y - 2, part.w + 4, part.h + 4);
    for sprite in sprites {
        let inside = |part: &Rect| near(*part).intersect(sprite.rect) == Some(sprite.rect);
        assert!(parts.iter().any(inside));
    }
}

#[test]
fn a_windows_frame_follows_its_corners() {
    let screen = screen(96);
    let rect = on(&screen, 100., 100., 200., 120.);
    let frame = Frame {
        rounded: Some(Rounded {
            frame: rect,
            radius: 8,
        }),
        ..Frame::new(rect, 2., look::FRAME)
    };
    let sprites = Draw::new(false).frame(&screen, 0, &frame);
    // Nothing at the corner itself, the line past the corner's end.
    let corner = pixel(&sprites, Pt::new(rect.x - 2, rect.y - 2)).unwrap();
    assert!(corner[3] < 30, "{corner:?}");
    assert_eq!(
        pixel(&sprites, Pt::new(rect.x + 60, rect.y - 1)),
        solid(look::FRAME)
    );
}

#[test]
fn a_paused_recordings_frame_is_dashed_and_see_through_between() {
    let screen = screen(96);
    let rect = on(&screen, 100., 100., 400., 200.);
    let frame = Frame {
        dashed: true,
        ..Frame::new(rect, 2., [255; 3])
    };
    let sprites = Draw::new(true).frame(&screen, 0, &frame);
    let row: Vec<_> = (rect.x..rect.right())
        .map(|x| pixel(&sprites, Pt::new(x, rect.y - 1)).unwrap())
        .collect();
    assert!(row.iter().any(|p| p[0] > 240));
    assert!(row.iter().any(|p| p[0] < 20 && p[3] < 140));
}

/// What has not changed is the same picture, down to its serial, so its window is left alone.
#[test]
fn a_piece_that_did_not_change_is_the_same_sprite() {
    let screen = screen(96);
    let mut draw = Draw::new(true);
    let sel = on(&screen, 300., 200., 240., 160.);
    let all = |draw: &mut Draw, sel: Rect, at: Pt| {
        let mut sprites = draw.frame(&screen, 0, &Frame::new(sel, 1., look::FRAME));
        sprites.extend(draw.handles(&screen, sel, look::FRAME, false));
        sprites.extend(draw.small_cross(&screen, at));
        sprites.iter().map(|s| s.serial).collect::<Vec<_>>()
    };
    let at = Pt::new(-500, 300);
    let first = all(&mut draw, sel, at);
    assert_eq!(all(&mut draw, sel, at), first);
    let unique: HashSet<_> = first.iter().collect();
    assert_eq!(unique.len(), first.len());
    // Only the cross moved.
    let moved = all(&mut draw, sel, Pt::new(-499, 300));
    assert_eq!(moved[..first.len() - 1], first[..first.len() - 1]);
    assert_ne!(moved.last(), first.last());
    let sized = all(
        &mut draw,
        Rect {
            w: sel.w + 1,
            ..sel
        },
        at,
    );
    assert_ne!(sized[0], first[0]);
}

#[test]
fn the_crosshair_leaves_the_pointer_free_and_crosses_the_whole_display() {
    let screen = screen(144);
    let at = Pt::new(-700, 500);
    let sprites = Draw::new(true).crosshair(&screen, at);
    assert_eq!(pixel(&sprites, at), None);
    let r = screen.rect;
    for end in [
        Pt::new(r.x, at.y),
        Pt::new(r.right() - 1, at.y),
        Pt::new(at.x, r.y),
        Pt::new(at.x, r.bottom() - 1),
    ] {
        assert!(pixel(&sprites, end).is_some(), "{end:?}");
    }
    assert!(sprites.iter().all(|s| s.rect.w.min(s.rect.h) <= 4));
}

#[test]
fn a_growing_freeform_line_paints_only_where_it_grows() {
    let screen = screen(96);
    let mut draw = Draw::new(true);
    // Right along the top, then down: the way back is far from the first part.
    let mut points: Vec<_> = (0..300).map(|i| Pt::new(-1400 + 4 * i, 60)).collect();
    points.extend((0..150).map(|i| Pt::new(-200, 60 + 4 * i)));
    let before: HashSet<_> = draw
        .stroke(&screen, &points, false, look::FRAME)
        .iter()
        .map(|s| s.serial)
        .collect();
    points.push(Pt::new(-203, 668));
    let after = draw.stroke(&screen, &points, false, look::FRAME);
    let new = after.iter().filter(|s| !before.contains(&s.serial)).count();
    assert!(new < after.len(), "{new} of {}", after.len());
}

#[test]
fn high_contrast_marks_take_the_systems_highlight() {
    let draw = Draw::system(true, true);
    assert_eq!(draw.frame_colour(), draw.palette().accent);
    assert_eq!(Draw::new(true).frame_colour(), look::FRAME);
}

#[test]
fn a_device_rectangle_holds_the_logical_one_at_every_scale() {
    for dpi in [96, 120, 144, 168, 192] {
        let screen = screen(dpi);
        let r = BoxRect::new(10.3, 20.7, 100.1, 44.);
        let d = screen.device(r);
        let back = screen.logical(d);
        assert!(back.x <= r.x + 0.01 && back.y <= r.y + 0.01);
        assert!(back.right() >= r.right() - 0.02 && back.bottom() >= r.bottom() - 0.02);
        assert!(d.w as f32 <= (r.w + 2.) * screen.scale() + 1.);
    }
}

/// The recorder keeps one renderer for hours: old times are let go of.
#[test]
fn a_running_bar_paints_hundreds_of_times_without_keeping_sprites() {
    let screen = screen(96);
    let mut draw = Draw::new(true);
    let mut serials = HashSet::new();
    for second in 0..200 {
        let state = Running {
            time: format!("{}:{:02}", second / 60, second % 60),
            level: Some((second % 100) as u8),
            pause: true,
            ..Default::default()
        };
        let bar = state
            .layout(900., |face, size, s| draw.measure(96, face, size, s))
            .at(100., 40., false);
        let rect = screen.device(bar.rect().inset(-1.));
        let sprite = draw
            .running(&screen, &bar, &Default::default(), rect)
            .unwrap();
        // See-through outside the round corners, solid in the middle.
        assert!(sprite.bgra[3] < 128);
        let middle = (sprite.rect.h / 2 * sprite.rect.w + sprite.rect.w / 2) as usize * 4;
        assert_eq!(sprite.bgra[middle + 3], 255);
        assert!(serials.insert(sprite.serial));
    }
    assert!(draw.kept.is_empty());
}

// ---- Pictures compared with ones kept in the repository ----------------------------------------

/// Marks and icons without a word, so that they are the same with every system's fonts.
fn references(dark: bool, dpi: u32) {
    let screen = Screen {
        rect: Rect::new(0, 0, 460, 330),
        work: Rect::new(0, 0, 460, 300),
        dpi,
    };
    let mut draw = Draw::new(dark);
    let sel = Rect::new(60, 40, 130, 90);
    let window = Rect::new(230, 40, 130, 90);
    let mut sprites = draw.frame(&screen, 0, &Frame::new(sel, 1., look::FRAME));
    sprites.extend(draw.handles(&screen, sel, look::FRAME, false));
    let round = Frame {
        rounded: Some(Rounded {
            frame: window,
            radius: 8,
        }),
        ..Frame::new(window, 2., look::FRAME)
    };
    sprites.extend(draw.frame(&screen, 1, &round));
    let paused = Frame {
        dashed: true,
        ..Frame::new(Rect::new(60, 160, 130, 60), 2., [255; 3])
    };
    sprites.extend(draw.frame(&screen, 2, &paused));
    sprites.extend(draw.crosshair(&screen, Pt::new(210, 150)));
    sprites.extend(draw.object_handles(&screen, &[Pt::new(100, 80), Pt::new(140, 100)]));
    let line = [
        Pt::new(240, 170),
        Pt::new(300, 190),
        Pt::new(280, 230),
        Pt::new(236, 210),
    ];
    sprites.extend(draw.stroke(&screen, &line, true, look::FRAME));
    let cells = [
        (Mode::Region, crate::icons::REGION, look::Cell::On),
        (Mode::Window, crate::icons::WINDOW, look::Cell::Rest),
        (Mode::Screen, crate::icons::SCREEN, look::Cell::Red),
        (Mode::Freeform, crate::icons::LASSO, look::Cell::Off),
    ];
    let mut parts: Vec<_> = cells
        .into_iter()
        .map(|(key, icon, state)| crate::bar::Part::Cell {
            key,
            icon,
            state,
            tip: String::new(),
        })
        .collect();
    parts.insert(2, crate::bar::Part::Divider);
    let bar = Bar::new(parts, |_, _, _| 0.).at(20., screen.area().h - 60., false);
    let state = bar::State {
        hover: Some(Mode::Window),
        ..Default::default()
    };
    sprites.extend(draw.bar(&screen, "modes", &bar, &state));

    let mut page = Bitmap::new(screen.rect.w as u32, screen.rect.h as u32);
    page.clear(if dark { [40, 44, 60] } else { [190, 205, 225] });
    for sprite in &sprites {
        lay(&mut page, screen.rect, sprite);
    }
    let rgba: Vec<u8> = page
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[b, g, r, _]| [r, g, b, 255])
        .collect();
    let rendered = Image::new(page.width, page.height, rgba).unwrap();
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/reference");
    let theme = if dark { "dark" } else { "light" };
    let path = dir.join(format!("marks-{theme}-{dpi}.png"));
    if std::env::var("MDCAP_REGEN_PIXELS").as_deref() == Ok("1") {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, image::encode_png(&rendered)).unwrap();
    }
    let expected = image::decode(&std::fs::read(&path).unwrap(), Limits::DEFAULT).unwrap();
    assert_eq!(rendered.width, expected.width);
    // One step of a channel is rounding, which another processor may do otherwise.
    let differs = |(a, b): (&u8, &u8)| a.abs_diff(*b) > 1;
    let diff = rendered.rgba.iter().zip(&expected.rgba).position(differs);
    assert!(diff.is_none(), "{}: byte {diff:?}", path.display());
}

#[test]
fn reference_light_96() {
    references(false, 96);
}
#[test]
fn reference_dark_96() {
    references(true, 96);
}
#[test]
fn reference_light_144() {
    references(false, 144);
}
#[test]
fn reference_dark_144() {
    references(true, 144);
}

/// Composites a sprite as the system does with a layered window.
fn lay(page: &mut Bitmap, bounds: Rect, sprite: &Sprite) {
    let width = page.width as usize;
    let pixels = page.pixels.as_chunks_mut::<4>().0;
    for (i, src) in sprite.bgra.as_chunks::<4>().0.iter().enumerate() {
        let x = (sprite.rect.x - bounds.x) as usize + i % sprite.rect.w as usize;
        let y = (sprite.rect.y - bounds.y) as usize + i / sprite.rect.w as usize;
        let dst = &mut pixels[y * width + x];
        for c in 0..3 {
            let under = u16::from(dst[c]) * u16::from(255 - src[3]) / 255;
            dst[c] = src[c].saturating_add(under as u8);
        }
    }
}

// ---- Pictures for a person ---------------------------------------------------------------------

/// Bars over a desktop, to look at beside the mockups 40, 58 and 60 to 65:
/// `MDCAP_DESK=<folder of desk-video-light.png …> cargo test -p mdcap-draw specimen_of_the_bars
/// -- --ignored`. The folder also gets the pictures.
#[test]
#[ignore = "writes pictures to look at"]
fn specimen_of_the_bars() {
    let dir = std::path::PathBuf::from(std::env::var("MDCAP_DESK").unwrap());
    for (dpi, sub) in [(96, ""), (144, "1.5x"), (192, "2x")] {
        for dark in [false, true] {
            for desk_dark in [dark, !dark] {
                if dark != desk_dark && dpi != 96 {
                    continue;
                }
                let name = |dark| if dark { "dark" } else { "light" };
                let desk = dir
                    .join(sub)
                    .join(format!("desk-video-{}.png", name(desk_dark)));
                let desk = image::decode(&std::fs::read(desk).unwrap(), Limits::DEFAULT).unwrap();
                let mut page = Bitmap::new(desk.width, desk.height);
                for (dst, src) in page
                    .pixels
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(desk.rgba.as_chunks::<4>().0)
                {
                    *dst = [src[2], src[1], src[0], 255];
                }
                let s = dpi as f32 / 96.;
                let screen = Screen {
                    rect: Rect::new(0, 0, desk.width as i32, desk.height as i32),
                    work: Rect::new(0, 0, desk.width as i32, (766. * s) as i32),
                    dpi,
                };
                let mut draw = Draw::new(dark);
                for sprite in bars(&mut draw, &screen) {
                    lay(&mut page, screen.rect, &sprite);
                }
                let out = dir.join("out");
                std::fs::create_dir_all(&out).unwrap();
                let file = format!("bars-{}-on-{}-{dpi}.png", name(dark), name(desk_dark));
                page.write_png(&out.join(file)).unwrap();
            }
        }
    }
}

fn bars(draw: &mut Draw, screen: &Screen) -> Vec<Rc<Sprite>> {
    let mut sprites = Vec::new();
    let dpi = screen.dpi;
    let mut modes = Modes {
        mode: Mode::Region,
        size: None,
        delay: None,
        video: false,
    };
    for (i, (mode, size, delay, video)) in [
        (Mode::Region, None, None, false),
        (Mode::Freeform, Some("1280 × 720"), Some("3 s"), false),
        (Mode::Window, None, None, true),
    ]
    .into_iter()
    .enumerate()
    {
        modes.mode = mode;
        modes.size = size.map(str::to_owned);
        modes.delay = delay.map(str::to_owned);
        modes.video = video;
        let area = BoxRect::new(0., 56. * i as f32, 1440., 810.);
        let bar = modes.layout(area, |f, s, t| draw.measure(dpi, f, s, t));
        let state = bar::State {
            hover: Some(Mode::Screen),
            ..Default::default()
        };
        let slot = ["modes", "modes-2", "modes-3"][i];
        sprites.extend(draw.bar(screen, slot, &bar, &state));
        if i == 1 {
            let tip = bar.tip(Mode::Screen).unwrap();
            sprites.extend(draw.tip(screen, tip));
        }
    }
    let options = Options {
        sound: Sound::System,
        ..Options::default()
    };
    for (i, (room, hdr)) in [(1400., false), (1400., true), (560., false), (440., false)]
        .into_iter()
        .enumerate()
    {
        let Some(bar) = chooser(&options, hdr, room, |f, s, t| draw.measure(dpi, f, s, t)) else {
            continue;
        };
        let bar = bar.at(30., 190. + 56. * i as f32, false);
        let state = bar::State {
            hover: Some(Choose::Rate),
            ..Default::default()
        };
        let slot = ["choose", "choose-2", "choose-3", "choose-4"][i];
        sprites.extend(draw.bar(screen, slot, &bar, &state));
    }
    let usual = Running {
        time: "0:41".into(),
        level: Some(60),
        pause: true,
        ..Default::default()
    };
    let states = [
        usual.clone(),
        Running {
            state: "Paused".into(),
            paused: true,
            ..usual.clone()
        },
        Running {
            confirm: true,
            ..usual.clone()
        },
        Running {
            state: "Sound was lost, the video goes on".into(),
            warn: true,
            lost: true,
            ..usual.clone()
        },
        Running {
            state: "4 dropped".into(),
            warn: true,
            ..usual.clone()
        },
    ];
    for (i, state) in states.into_iter().enumerate() {
        for (x, room) in [(800., 620.), (640., 150.)] {
            let bar = state.layout(room, |f, s, t| draw.measure(dpi, f, s, t));
            let bar = bar.at(x, 190. + 56. * i as f32, false);
            let ground = draw.shade(screen, bar.bounds(), |p, pal, hc| {
                bar.draw_ground(p, pal, hc)
            });
            sprites.extend(ground.map(Rc::new));
            let rect = screen.device(bar.rect().inset(-1.));
            let shown = draw.running(screen, &bar, &Default::default(), rect);
            sprites.extend(shown.map(Rc::new));
        }
    }
    for (i, paused) in [false, true].into_iter().enumerate() {
        let mut pill = Resting::new("0:41".into(), paused, screen.work(), |f, s, t| {
            draw.measure(dpi, f, s, t)
        });
        pill.rect.x = 1200. + 80. * i as f32;
        let ground = draw.shade(screen, pill.bounds(), |p, pal, hc| {
            pill.draw_ground(p, pal, hc)
        });
        sprites.extend(ground.map(Rc::new));
        let rect = screen.device(pill.rect.inset(-1.));
        sprites.extend(draw.resting(screen, &pill, rect).map(Rc::new));
    }
    sprites.extend(draw.delay_pill(screen, 2, 2. / 3.).map(Rc::new));
    let region = on(screen, 100., 480., 320., 240.);
    sprites.extend(draw.frame(screen, 0, &Frame::new(region, 2., RED)));
    sprites.extend(draw.countdown(screen, region, 3, 0.7));
    let region = on(screen, 480., 500., 320., 200.);
    let paused = Frame {
        dashed: true,
        ..Frame::new(region, 2., WHITE)
    };
    sprites.extend(draw.frame(screen, 1, &paused));
    let region = on(screen, 860., 500., 320., 200.);
    sprites.extend(draw.frame(screen, 2, &Frame::new(region, 2., RED)));
    sprites.extend(draw.handles(screen, region, RED, false));
    let mut menu = Menu::new(
        crate::chooser::choices(Choose::Sound, &options),
        1210.,
        520.,
        false,
    );
    draw.place_menu(screen, &mut menu);
    sprites.extend(draw.menu(screen, &menu, &0));
    sprites
}

/// How long the overlay's paints take on this machine, for `docs/live-batch.md`: `cargo test
/// --release -p mdcap-draw paint_times -- --ignored --nocapture`. Fifteen fresh renderers a size,
/// as each capture starts one.
#[test]
#[ignore = "measures time"]
fn paint_times() {
    use std::time::Instant;
    for (w, h, dpi) in [(1920, 1080, 96), (3440, 1440, 96), (3840, 2160, 144)] {
        let screen = Screen {
            rect: Rect::new(0, 0, w, h),
            work: Rect::new(0, 0, w, h - 48),
            dpi,
        };
        let sel = Rect::new(w / 4, h / 4, w / 2, h / 2);
        let pixels = [0x3366AA; LOUPE_N * LOUPE_N];
        let mut times: [Vec<u128>; 5] = Default::default();
        for _ in 0..15 {
            let mut lap =
                |slot: usize, start: Instant| times[slot].push(start.elapsed().as_micros());
            let at = Pt::new(w / 3, h / 3);
            let start = Instant::now();
            let mut draw = Draw::new(true);
            draw.frame(&screen, 0, &Frame::new(sel, 2., look::FRAME));
            draw.crosshair(&screen, at);
            lap(0, start);
            let modes = Modes {
                mode: Mode::Region,
                size: None,
                delay: None,
                video: false,
            };
            let furniture = |draw: &mut Draw, at: Pt| {
                let bar = modes.layout(screen.area(), |f, s, t| draw.measure(dpi, f, s, t));
                draw.bar(&screen, "modes", &bar, &Default::default());
                draw.crosshair(&screen, at);
                draw.loupe(&screen, at, &pixels);
                let words = vec![Bit::Text(format!("{} × {}", at.x, at.y))];
                let tag = draw.plate(&screen, Plate::Tag, words);
                let tag = tag.over(screen.logical(sel), screen.area());
                draw.tag(&screen, "size", &tag);
            };
            let start = Instant::now();
            furniture(&mut draw, at);
            lap(1, start);
            let start = Instant::now();
            furniture(&mut draw, Pt::new(at.x + 7, at.y + 3));
            lap(2, start);
            let selected = |draw: &mut Draw, hover| {
                draw.frame(&screen, 0, &Frame::new(sel, 1., look::FRAME));
                draw.handles(&screen, sel, look::FRAME, false);
                let spec = crate::dock::tests::overlay("Arrow", None);
                let place = Place::On {
                    selection: screen.logical(sel),
                    work: screen.work(),
                };
                let dock = Dock::layout(spec, place, |f, s, t| draw.measure(dpi, f, s, t));
                let state = dock::State {
                    hover,
                    ..Default::default()
                };
                draw.dock(&screen, &dock, &state);
            };
            let start = Instant::now();
            selected(&mut draw, None);
            lap(3, start);
            let start = Instant::now();
            selected(&mut draw, Some("Pen"));
            lap(4, start);
        }
        for (name, times) in ["first", "furniture", "move", "selected", "hover"]
            .into_iter()
            .zip(&mut times)
        {
            times.sort();
            let (middle, worst) = (times[times.len() / 2], times[times.len() - 1]);
            println!("{w}x{h}@{dpi} {name}: {middle} µs, worst {worst}");
        }
    }
}
