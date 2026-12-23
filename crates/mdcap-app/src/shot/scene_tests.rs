//! The overlay's scene: what is in it in each state, and pictures of the states for a person.

use std::path::{Path, PathBuf};

use mdcap_capture::{Display, Event, HINT_FREEFORM, Key, Modifiers, Window};
use mdcap_model::{keytable::Mode as Take, presets::parse_list, recording};
use mdcap_recognize::{
    Code, CodeFormat, Direction, Point, Recognition, Rect as Area, SensitiveKind, SensitiveRegion,
    SensitiveReport, Text, TextLine, Word, inspect_link,
};
use mdshared_text::{
    bitmap::Bitmap,
    image::{self, Image, Limits},
};

use super::super::{
    chrome::{Control, tests::click},
    notice::{Card, Quick, words},
};
use super::*;
use mdcap_draw::modes::Mode;

const MODS: Modifiers = Modifiers {
    shift: false,
    ctrl: false,
    space: false,
};
const PICTURE: View = View {
    live: false,
    quiet: false,
    annotation: true,
};
/// The mockups' desktop, in logical pixels.
const SIZE: (i32, i32) = (1440, 810);
const WORK: i32 = 766;
const PRESETS: &str = "Blog 1280x720; Card 800x600; Banner 1200x630; Wide 16:9; Square 1:1";

/// One state of the overlay on a desktop, made by the events that lead to it.
struct Stage<'a> {
    aim: Aim<'a>,
    edit: Edit,
    record: Option<recording::Options>,
    chrome: Chrome,
    draw: Draw,
    view: View,
    count: Option<Count>,
    said: Option<String>,
    s: f32,
    /// The desktop's pixels, for the loupe.
    desk: &'a Image,
}

impl<'a> Stage<'a> {
    fn new(draw: Draw, displays: &'a [Display], windows: &'a [Window], desk: &'a Image) -> Self {
        let bounds = displays.iter().map(|d| d.rect).reduce(Rect::union).unwrap();
        let s = displays[0].dpi as f32 / 96.;
        let mut aim = Aim::new(bounds, Pt::new(0, 0), windows, displays, &Take::Select);
        aim.aim_at_frozen_picture(None);
        aim.offer_presets(parse_list(PRESETS).unwrap());
        let mut chrome = Chrome::default();
        chrome.stage = super::Stage::FULL;
        Self {
            aim,
            edit: Edit::new(),
            record: None,
            chrome,
            draw,
            view: PICTURE,
            count: None,
            said: None,
            s,
            desk,
        }
    }

    fn at(&self, x: f32, y: f32) -> Pt {
        let first = self.aim.displays[0].rect;
        Pt::new(
            first.x + (x * self.s).round() as i32,
            first.y + (y * self.s).round() as i32,
        )
    }

    fn rect(&self, x: f32, y: f32, w: f32, h: f32) -> Rect {
        let (from, to) = (self.at(x, y), self.at(x + w, y + h));
        Rect::new(from.x, from.y, to.x - from.x, to.y - from.y)
    }

    fn event(&mut self, event: Event) {
        self.aim.event(event);
    }

    fn go(&mut self, x: f32, y: f32) {
        let held = self.aim.dragging();
        let at = self.at(x, y);
        self.event(Event::Move(at, MODS, held));
    }

    fn drag(&mut self, points: &[(f32, f32)]) {
        let points: Vec<_> = points.iter().map(|&(x, y)| self.at(x, y)).collect();
        self.event(Event::Down(points[0], MODS));
        for &at in &points[1..] {
            self.event(Event::Move(at, MODS, true));
        }
    }

    fn select(&mut self, x: f32, y: f32, w: f32, h: f32) -> Rect {
        let rect = self.rect(x, y, w, h);
        self.aim.selection.set_rect(Some(rect));
        rect
    }

    fn paint(&mut self) -> Scene {
        let first = self.aim.displays[0].rect;
        let desk = self.desk;
        let host = match self.record {
            Some(options) => Host::Record { options, hdr: true },
            None => Host::Shot(&self.edit),
        };
        let about = (self.view, self.count, self.said.clone());
        scene(
            &mut self.draw,
            &self.aim,
            &host,
            &mut self.chrome,
            about,
            |at| {
                if !first.contains(at) {
                    return None;
                }
                let (x, y) = ((at.x - first.x) as usize, (at.y - first.y) as usize);
                let p = desk.rgba.get((y * desk.width as usize + x) * 4..)?;
                Some(u32::from_be_bytes([0, p[0], p[1], p[2]]))
            },
        )
    }

    /// Puts the pointer on a control, once the panel is laid out.
    fn hover(&mut self, control: Control) {
        self.paint();
        let [Event::Down(at, _), _] = click(&self.chrome, control) else {
            unreachable!()
        };
        self.send(Event::Move(at, MODS, false));
    }

    fn press(&mut self, control: Control) {
        self.paint();
        for event in click(&self.chrome, control) {
            self.send(event);
        }
    }

    fn send(&mut self, event: Event) {
        let host = match self.record {
            Some(options) => Host::Record { options, hdr: true },
            None => Host::Shot(&self.edit),
        };
        self.chrome.event(event, &mut self.aim, &host);
        if let Event::Move(..) = event {
            self.aim.event(event);
        }
    }

    /// The selection's own pixels.
    fn cut(&self, rect: Rect) -> Image {
        let first = self.aim.displays[0].rect;
        let mut rgba = Vec::new();
        for y in rect.y..rect.bottom() {
            let from = ((y - first.y) as usize * self.desk.width as usize
                + (rect.x - first.x) as usize)
                * 4;
            rgba.extend_from_slice(&self.desk.rgba[from..from + rect.w as usize * 4]);
        }
        Image::new(rect.w as u32, rect.h as u32, rgba).unwrap()
    }
}

fn blank(w: i32, h: i32) -> Image {
    Image::new(
        w as u32,
        h as u32,
        [240, 240, 240, 255].repeat((w * h) as usize),
    )
    .unwrap()
}

fn display(rect: Rect, dpi: u32) -> Display {
    Display { id: 1, rect, dpi }
}

/// What the overlay's windows show together, over the desktop.
fn compose(stage: &mut Stage<'_>, desk: &Image) -> Bitmap {
    let scene = stage.paint();
    let mut page = page(desk);
    let first = stage.aim.displays[0].rect;
    let width = desk.width as i32;
    if let Some(bright) = &scene.bright {
        // Alpha says what is inside.
        let mut inside = vec![0; page.pixels.len()];
        let mut fill = |r: Rect| {
            for y in r.y - first.y..r.bottom() - first.y {
                let at = ((y * width + r.x - first.x) * 4) as usize;
                inside[at..at + r.w as usize * 4].fill(255);
            }
        };
        match bright {
            Bright::Pieces(pieces, _) => pieces.iter().copied().for_each(fill),
            Bright::Line(_) => {}
            Bright::Outline(cut) => {
                fill(cut.bounds());
                cut.apply(first, &mut inside);
            }
        }
        for (dst, inside) in (page.pixels.chunks_mut(4)).zip(inside.chunks(4)) {
            for c in &mut dst[..3] {
                *c = (u32::from(*c) * (255 * 255 - 115 * (255 - u32::from(inside[3]))) / 65025)
                    as u8;
            }
        }
    }
    if let Some(layer) = stage.edit.layer() {
        let r = layer.rect;
        for y in 0..r.h {
            let at = (((r.y - first.y + y) * width + r.x - first.x) * 4) as usize;
            layer.row(y, 0, &mut page.pixels[at..at + r.w as usize * 4]);
        }
    }
    for sprite in &scene.sprites {
        lay(&mut page, first, sprite);
    }
    page
}

fn page(desk: &Image) -> Bitmap {
    let mut page = Bitmap::new(desk.width, desk.height);
    let to = page.pixels.as_chunks_mut::<4>().0.iter_mut();
    for (dst, src) in to.zip(desk.rgba.as_chunks::<4>().0) {
        *dst = [src[2], src[1], src[0], 255];
    }
    page
}

fn lay(page: &mut Bitmap, bounds: Rect, sprite: &Sprite) {
    let width = page.width as i32;
    let pixels = page.pixels.as_chunks_mut::<4>().0;
    for (i, src) in sprite.bgra.as_chunks::<4>().0.iter().enumerate() {
        let x = sprite.rect.x - bounds.x + i as i32 % sprite.rect.w;
        let y = sprite.rect.y - bounds.y + i as i32 / sprite.rect.w;
        if !(0..width).contains(&x) || !(0..page.height as i32).contains(&y) {
            continue;
        }
        let dst = &mut pixels[(y * width + x) as usize];
        for c in 0..3 {
            let under = u16::from(dst[c]) * u16::from(255 - src[3]) / 255;
            dst[c] = src[c].saturating_add(under as u8);
        }
    }
}

// ---- What is in the scene ----------------------------------------------------------------------

const SCREEN: Rect = Rect::new(-1440, 0, 1440, 810);

fn on_one(check: impl FnOnce(&mut Stage<'_>)) {
    let displays = [display(SCREEN, 96)];
    let desk = blank(SCREEN.w, SCREEN.h);
    let windows = [Window {
        identity: (0, 0),
        rect: Rect::new(-892, 118, 812, 492),
        rounded: None,
        pass_through: None,
    }];
    check(&mut Stage::new(
        Draw::new(false),
        &displays,
        &windows,
        &desk,
    ));
}

#[test]
fn the_first_paint_is_the_dimming_the_frame_and_the_crosshair() {
    on_one(|stage| {
        stage.go(983., 421.);
        stage.chrome.stage = super::Stage::First;
        let first = stage.paint();
        assert!(stage.chrome.panel.is_none());
        assert_eq!(first.cursor, Cursor::Hidden);
        assert!(matches!(first.bright, Some(Bright::Pieces(ref r, _)) if r.len() == 1));
        // Nothing with words, a shadow or a loupe is in it.
        let area = |sprite: &Rc<Sprite>| sprite.rect.w * sprite.rect.h;
        assert!(first.sprites.iter().all(|sprite| area(sprite) < 8000));
        stage.chrome.stage = super::Stage::FULL;
        let all = stage.paint();
        assert!(all.sprites.len() > first.sprites.len());
        assert!(stage.chrome.panel.is_some());
    });
}

#[test]
fn a_drag_has_the_frame_the_size_and_the_crosshair_and_no_bar() {
    on_one(|stage| {
        stage.drag(&[(100., 100.), (500., 300.), (900., 500.)]);
        let scene = stage.paint();
        assert!(stage.chrome.panel.is_none());
        assert_eq!(scene.cursor, Cursor::Hidden);
        assert_eq!(scene.outline, None);
        let selected = stage.aim.selection.rect().unwrap();
        assert_eq!(scene.bright, Some(Bright::Pieces(vec![selected], None)));
    });
}

#[test]
fn on_the_controls_nothing_is_offered_and_the_pointer_is_an_arrow() {
    on_one(|stage| {
        stage.go(983., 421.);
        stage.hover(Control::Mode(Mode::Screen));
        let scene = stage.paint();
        assert_eq!(scene.cursor, Cursor::Arrow);
        assert_eq!(scene.outline, None);
        assert_eq!(scene.bright, Some(Bright::Pieces(Vec::new(), None)));
    });
}

#[test]
fn a_quiet_or_live_overlay_has_no_dock() {
    on_one(|stage| {
        stage.select(564., 246., 780., 352.);
        stage.paint();
        assert!(stage.chrome.panel.is_some());
        stage.view.quiet = true;
        stage.paint();
        assert!(stage.chrome.panel.is_none());
        stage.view = View {
            live: true,
            ..PICTURE
        };
        let live = stage.paint();
        // The desktop itself shows, so it is not dimmed.
        assert_eq!(live.bright, None);
        assert!(stage.chrome.panel.is_none());
    });
}

#[test]
fn what_did_not_change_keeps_its_sprite_between_two_paints() {
    on_one(|stage| {
        stage.select(564., 246., 780., 352.);
        let serials = |scene: &Scene| scene.sprites.iter().map(|s| s.serial).collect::<Vec<_>>();
        let before = serials(&stage.paint());
        assert_eq!(serials(&stage.paint()), before);
        // Only the dock is drawn again when a cell of it lights up; the tooltip is new.
        stage.hover(Control::Save);
        let after = serials(&stage.paint());
        let kept = before
            .iter()
            .filter(|serial| after.contains(serial))
            .count();
        assert_eq!(kept, before.len() - 1);
        assert_eq!(after.len(), before.len() + 1);
    });
}

#[test]
fn every_sprite_of_a_selection_at_any_place_stays_on_its_display() {
    for dpi in [96, 144, 192] {
        let rect = Rect::new(-3440, -200, 3440, 1440);
        let displays = [display(rect, dpi)];
        let desk = blank(rect.w, rect.h);
        let mut stage = Stage::new(Draw::new(true), &displays, &[], &desk);
        for selected in [
            Rect::new(rect.x, rect.y, 9, 9),
            Rect::new(-9, 1231, 9, 9),
            Rect::new(rect.x, 1200, 700, 40),
            Rect::new(-1800, 400, 400, 200),
            rect,
        ] {
            stage.aim.selection.set_rect(Some(selected));
            for sprite in &stage.paint().sprites {
                assert_eq!(
                    sprite.rect.intersect(rect),
                    Some(sprite.rect),
                    "{selected:?}"
                );
            }
            let panel = stage.chrome.panel.as_ref().unwrap();
            let dock = panel.screen.device(panel.rect());
            assert_eq!(dock.intersect(rect), Some(dock));
        }
    }
}

#[test]
fn a_selection_over_two_displays_has_its_frame_on_both_at_their_own_scale() {
    let left = display(Rect::new(-1920, 0, 1920, 1080), 96);
    let right = Display {
        id: 2,
        rect: Rect::new(0, 0, 3840, 2160),
        dpi: 192,
    };
    let displays = [left, right];
    let desk = blank(1920, 1080);
    let mut stage = Stage::new(Draw::new(false), &displays, &[], &desk);
    stage
        .aim
        .selection
        .set_rect(Some(Rect::new(-600, 200, 1400, 600)));
    let scene = stage.paint();
    for display in &displays {
        assert!((scene.sprites.iter()).any(|s| s.rect.intersect(display.rect) == Some(s.rect)));
    }
    let panel = stage.chrome.panel.as_ref().unwrap();
    // The dock is on one of them, whole.
    let dock = panel.screen.device(panel.rect());
    assert_eq!(dock.intersect(panel.screen.rect), Some(dock));
}

// ---- Pictures for a person ---------------------------------------------------------------------

type Setup = fn(&mut Stage<'_>);

/// The mockups' states, by the number of the mockup, on the desktop each is over.
const STATES: [(&str, &str, Setup); 19] = [
    ("40-aim", "web", |s| s.go(983., 421.)),
    ("41-aim-window", "web", |s| {
        s.aim.outline_windows(true);
        s.hover(Control::Mode(Mode::Screen));
    }),
    ("42-aim-drag", "web", |s| {
        s.drag(&[(572., 262.), (900., 500.), (1100., 588.)]);
    }),
    ("43-selected", "web", |s| {
        s.select(564., 246., 780., 352.);
    }),
    ("44-selected-tool", "web", tool),
    ("45-selected-low", "web", |s| {
        let rect = s.select(564., 350., 780., 392.);
        let base = s.cut(rect);
        s.edit = Edit::drawn(rect, base, &[(Tool::Rectangle, [0.; 2], [0.; 2])]);
    }),
    ("46-selected-tiny", "web", |s| {
        s.select(1308., 160., 36., 36.);
    }),
    ("47-selected-screen", "web", |s| {
        s.select(0., 0., 1440., 810.);
    }),
    ("49-text", "invoice", text),
    ("49-text-reading", "invoice", |s| {
        s.select(700., 96., 440., 576.);
        s.said = Some("Text recognition stopped. Try again.".into());
    }),
    ("50-freeform-draw", "web", |s| {
        s.event(Event::Key(Key::Unavailable(HINT_FREEFORM)));
        s.drag(&LASSO.map(|(x, y)| (x + 548., y + 150.))[..12]);
    }),
    ("51-freeform", "web", |s| {
        s.event(Event::Key(Key::Unavailable(HINT_FREEFORM)));
        let points = LASSO.map(|(x, y)| (x + 548., y + 150.));
        s.drag(&points);
        let last = points[points.len() - 1];
        let at = s.at(last.0, last.1);
        s.event(Event::Up(at, MODS));
    }),
    ("52-presets", "web", |s| {
        s.go(983., 421.);
        s.press(Control::Mode(Mode::Size));
    }),
    ("52-delays", "web", |s| {
        s.go(983., 421.);
        s.press(Control::Mode(Mode::Delay));
    }),
    ("53-preset-place", "web", |s| {
        s.event(Event::Key(Key::Size('2')));
        s.go(836., 420.);
    }),
    ("58-record-choose", "video", |s| {
        s.record = Some(options());
        s.select(420., 170., 800., 450.);
    }),
    ("59-record-countdown", "video", |s| {
        s.record = Some(options());
        s.select(420., 170., 800., 450.);
        s.count = Some(Count {
            digit: 2,
            left: 0.62,
        });
    }),
    ("44-more", "web", |s| {
        s.select(564., 246., 780., 352.);
        s.press(Control::More);
    }),
    ("44-tools", "web", |s| {
        s.select(564., 246., 780., 352.);
        s.press(Control::Dock(crate::annotation::DockKey::MoreTools));
    }),
];

const LASSO: [(f32, f32); 17] = [
    (60., 250.),
    (120., 228.),
    (210., 222.),
    (300., 214.),
    (390., 190.),
    (470., 196.),
    (520., 232.),
    (538., 300.),
    (530., 372.),
    (500., 420.),
    (410., 432.),
    (300., 436.),
    (190., 434.),
    (96., 428.),
    (46., 398.),
    (34., 330.),
    (40., 280.),
];

fn options() -> recording::Options {
    recording::Options {
        sound: recording::Sound::System,
        ..Default::default()
    }
}

fn tool(s: &mut Stage<'_>) {
    let rect = s.select(564., 246., 780., 352.);
    let base = s.cut(rect);
    let k = s.s;
    let at = |x: f32, y: f32| [(x - 564.) * k, (y - 246.) * k];
    s.edit = Edit::drawn(
        rect,
        base,
        &[
            (Tool::Rectangle, at(1096., 266.), at(1340., 346.)),
            (Tool::Arrow, at(834., 428.), at(917., 497.)),
        ],
    );
    s.hover(Control::Copy);
}

/// What is read in the mockups' invoice.
fn text(s: &mut Stage<'_>) {
    let k = s.s;
    let area = |(x, y, w): (f32, f32, f32), h: f32| Area {
        left: x * k,
        top: (y - h / 2.) * k,
        right: (x + w) * k,
        bottom: (y + h / 2.) * k,
    };
    let (iban, mail, phone) = ((32., 440., 160.), (32., 491., 172.), (32., 509., 96.));
    let billed = [(32., 124., 84.), (32., 142., 152.)];
    let line = |text: &str, place| {
        let word = Word {
            text: text.into(),
            bounds: area(place, 14.),
        };
        TextLine::new(text.into(), vec![word]).unwrap()
    };
    let lines = vec![
        line("Halden", billed[0]),
        line("14-Quarry-Row", billed[1]),
        line("NL00EXMP0123456789", iban),
        line("accounts@cinder-rye.example", mail),
        line("+31205550142", phone),
    ];
    let link = "https://pay.cinder-rye.example/i/2041?ref=qr";
    let corners = [(324., 420.), (408., 420.), (408., 504.), (324., 504.)];
    let kinds = [
        (SensitiveKind::Iban, iban),
        (SensitiveKind::Email, mail),
        (SensitiveKind::Phone, phone),
    ];
    let found = Recognition {
        text: Ok(Text::new(None, Direction::LeftToRight, lines)),
        codes: Ok(vec![Code {
            format: CodeFormat::QR_CODE,
            text: link.into(),
            quad: Some(corners.map(|(x, y)| Point { x: x * k, y: y * k })),
            link: inspect_link(link),
        }]),
        sensitive: Ok(SensitiveReport {
            regions: (kinds.into_iter().enumerate())
                .map(|(i, (kind, place))| SensitiveRegion {
                    kind,
                    bounds: area(place, 12.),
                    line: i + 2,
                })
                .collect(),
            ..Default::default()
        }),
    };
    let rect = s.select(700., 96., 440., 576.);
    let base = s.cut(rect);
    let drag = ([33. * k, 124. * k], [183. * k, 143. * k]);
    s.edit = Edit::read(rect, base, found, k, Some(drag));
    s.go(890., 238.);
}

fn picture_of(path: &Path) -> Image {
    image::decode(&std::fs::read(path).unwrap(), Limits::DEFAULT).unwrap()
}

/// Every state over the mockups' desktops, to look at beside `mockups/out`:
/// `MDCAP_DESK=<folder of desk-web-light.png …>`, which also gets the pictures. `MDCAP_ONLY`
/// picks states by the start of their names, `MDCAP_CONTRAST` draws them in a contrast theme.
#[test]
#[ignore = "writes pictures to look at"]
fn specimen_of_the_overlay() {
    let dir = PathBuf::from(std::env::var("MDCAP_DESK").unwrap());
    let only = std::env::var("MDCAP_ONLY").unwrap_or_default();
    let contrast = std::env::var_os("MDCAP_CONTRAST").is_some();
    let out = dir.join("app");
    std::fs::create_dir_all(&out).unwrap();
    let name = |dark| if dark { "dark" } else { "light" };
    let all = [
        (
            96,
            "",
            [(false, false), (true, true), (false, true), (true, false)].as_slice(),
        ),
        (144, "1.5x", &[(false, false), (true, true)]),
        (192, "2x", &[(false, false), (true, true)]),
    ];
    for (dpi, sub, looks) in all {
        for &(dark, on) in looks {
            for (state, desk, setup) in STATES.iter().filter(|s| s.0.starts_with(&only)) {
                let desk = dir.join(sub).join(format!("desk-{desk}-{}.png", name(on)));
                let desk = picture_of(&desk);
                let s = dpi as f32 / 96.;
                let px = |v: i32| (v as f32 * s) as i32;
                let displays = [display(Rect::new(0, 0, px(SIZE.0), px(SIZE.1)), dpi)];
                let windows = [Window {
                    identity: (0, 0),
                    rect: Rect::new(px(548), px(118), px(812), px(492)),
                    rounded: None,
                    pass_through: None,
                }];
                let draw = if contrast {
                    Draw::system(dark, true)
                } else {
                    Draw::new(dark)
                };
                let mut stage = Stage::new(draw, &displays, &windows, &desk);
                stage
                    .aim
                    .work_in(vec![Rect::new(0, 0, px(SIZE.0), px(WORK))]);
                setup(&mut stage);
                let page = compose(&mut stage, &desk);
                let file = format!("{state}-{}-on-{}-{dpi}.png", name(dark), name(on));
                page.write_png(&out.join(file)).unwrap();
            }
        }
    }
}

/// The quiet flow's card, the notices beside the pointer and the delay's pill, on one desktop.
#[test]
#[ignore = "writes pictures to look at"]
fn specimen_of_the_card_and_the_notices() {
    let dir = PathBuf::from(std::env::var("MDCAP_DESK").unwrap());
    let out = dir.join("app");
    std::fs::create_dir_all(&out).unwrap();
    for (dpi, sub) in [(96, ""), (144, "1.5x"), (192, "2x")] {
        for on in ["light", "dark"] {
            let desk = picture_of(&dir.join(sub).join(format!("desk-web-{on}.png")));
            let s = dpi as f32 / 96.;
            let screen = Screen {
                rect: Rect::new(0, 0, desk.width as i32, desk.height as i32),
                work: Rect::new(0, 0, desk.width as i32, (WORK as f32 * s) as i32),
                dpi,
            };
            let mut draw = Draw::new(on == "dark");
            let cards = [
                ("66-card", Card::default(), "Copied and saved"),
                (
                    "67-card-hover",
                    Card {
                        under_pointer: true,
                        hot: Some(Quick::Edit),
                        deleting: false,
                    },
                    "Copied and saved",
                ),
                (
                    "67-card-deleted",
                    Card {
                        under_pointer: true,
                        hot: None,
                        deleting: true,
                    },
                    "",
                ),
            ];
            for (name, card, said) in cards {
                let mut page = page(&desk);
                let laid = card.lay(&mut draw, &screen, (desk.width, desk.height), said);
                let sprite = card.paint(&mut draw, &screen, &laid, &desk).unwrap();
                lay(&mut page, screen.rect, &sprite);
                page.write_png(&out.join(format!("{name}-{on}-{dpi}.png")))
                    .unwrap();
            }
            let mut page = page(&desk);
            let said = [
                ("Copied", None),
                ("Saved", None),
                (
                    "Copied, but could not be saved",
                    Some("There is not enough space on the disk"),
                ),
                ("Screenshot failed", Some("The display could not be read")),
            ];
            for (i, (message, failure)) in said.into_iter().enumerate() {
                let (_, bits) = words(message, failure, true);
                let y = 160. + 70. * i as f32;
                let tag = draw
                    .plate(&screen, Plate::Notice, bits)
                    .beside(560., y, screen.area());
                let sprite = draw.own(&screen, tag.bounds(), |p, _| tag.draw(p)).unwrap();
                lay(&mut page, screen.rect, &sprite);
            }
            page.write_png(&out.join(format!("69-notices-{on}-{dpi}.png")))
                .unwrap();
        }
    }
}
