use std::time::{Duration, Instant};

use mdcap_library::annotations::{Crop, Document};
use mdcap_recognize::{
    Code, CodeFormat, Direction, Error, IncompleteGeometry, Mark, MarkKind, Point, Recognition,
    Rect as Area, SensitiveKind, SensitiveRegion, SensitiveReport, Text, TextLine, Word,
    inspect_link,
};
use mdshared_ui::gfx::{Face, Gfx, Painter, Rect};

use super::{
    COLUMN, CardAsk, CardCommand, CardView, Finished, OPEN_AFTER, Overlaid, State, TextCommand,
    TextMode, helper::Pending,
};
use crate::annotation::{Command, Session};

pub(crate) fn area(left: f32, top: f32, right: f32, bottom: f32) -> Area {
    Area {
        left,
        top,
        right,
        bottom,
    }
}

fn code(text: &str, corner: Option<(f32, f32)>) -> Code {
    Code {
        format: CodeFormat::QR_CODE,
        text: text.into(),
        quad: corner.map(|(x, y)| {
            [(0., 0.), (40., 0.), (40., 40.), (0., 40.)].map(|(dx, dy)| Point {
                x: x + dx,
                y: y + dy,
            })
        }),
        link: inspect_link(text),
    }
}

/// Two lines with an address in the second, one code with a place and one without.
pub(crate) fn sample() -> Recognition {
    let word = |text: &str, left: f32, top: f32| Word {
        text: text.into(),
        bounds: area(left, top, left + 8. * text.len() as f32, top + 12.),
    };
    let lines = vec![
        TextLine::new(
            "Hello there".into(),
            vec![word("Hello", 10., 10.), word("there", 60., 10.)],
        )
        .unwrap(),
        TextLine::new(
            "a@example.test".into(),
            vec![word("a@example.test", 10., 40.)],
        )
        .unwrap(),
    ];
    Recognition {
        text: Ok(Text::new(None, Direction::LeftToRight, lines)),
        codes: Ok(vec![
            code("https://example.test/a?b=1", Some((200., 20.))),
            code("4006381333931", None),
        ]),
        sensitive: Ok(SensitiveReport {
            regions: vec![SensitiveRegion {
                kind: SensitiveKind::Email,
                bounds: area(10., 40., 122., 52.),
                line: 1,
            }],
            ..Default::default()
        }),
    }
}

/// The same with a match in the first line that has no certain place.
pub(crate) fn sample_with_a_gap() -> Recognition {
    let mut found = sample();
    if let Ok(report) = &mut found.sensitive {
        report.incomplete_geometry.push(IncompleteGeometry {
            kind: SensitiveKind::Phone,
            line: 0,
            range: 0..5,
        });
    }
    found
}

fn mode() -> TextMode {
    TextMode::shown(sample(), (300, 100), &Document::default())
}

fn reading(result: Result<Recognition, String>, document: &Document) -> TextMode {
    let (woke, wakes) = std::sync::mpsc::channel();
    let mode = TextMode {
        state: State::Reading(Pending::with(
            move || {
                let _ = woke.send(());
            },
            move |_| result,
        )),
        size: (300, 100),
        document: document.clone(),
        card: None,
        asked: None,
    };
    wakes.recv_timeout(Duration::from_secs(10)).unwrap();
    mode
}

#[test]
fn a_result_is_taken_once_and_only_for_the_picture_that_was_read() {
    let document = Document::default();
    let mut mode = reading(Ok(sample()), &document);
    assert_eq!(mode.selected(), Err("The text is still being read."));
    assert_eq!(mode.groups().0.len(), 1);
    match mode.poll(&document).unwrap() {
        Finished::Shown(note) => assert_eq!(note, "Found 2 lines, 2 codes, 1 sensitive item."),
        ended => panic!("{ended:?}"),
    }
    assert_eq!(mode.poll(&document), None);

    // The crop moved while it was read: every box would be in the wrong place.
    let moved = Document {
        crop: Some(Crop {
            x: 5,
            y: 5,
            width: 50,
            height: 50,
        }),
        objects: Vec::new(),
    };
    let mut mode = reading(Ok(sample()), &document);
    assert!(matches!(mode.poll(&moved), Some(Finished::Ended(note)) if note.contains("changed")));
    assert!(super::TextMode::redactions(&self::mode(), &moved, [5., 5.]).is_none());

    let mut mode = reading(Err("no".into()), &document);
    assert_eq!(mode.poll(&document), Some(Finished::Ended("no".into())));
    let nothing = Recognition {
        text: Err(Error::NoOcrLanguage),
        codes: Ok(Vec::new()),
        sensitive: Err(mdcap_recognize::SensitiveError::OcrUnavailable),
    };
    let mut mode = reading(Ok(nothing), &document);
    assert!(matches!(
        mode.poll(&document),
        Some(Finished::Ended(note)) if note.contains("no language installed")
    ));
}

#[test]
fn copying_takes_the_selection_and_the_item_takes_all_without_one() {
    let mut mode = mode();
    assert!(mode.selected().is_err());
    assert_eq!(
        mode.copy_item().as_deref(),
        Ok("Hello there\na@example.test")
    );
    let now = Instant::now();
    mode.press([65., 15.], 2., now);
    assert!(mode.dragging());
    assert_eq!(mode.selected().as_deref(), Ok("there"));
    assert!(mode.drag([12., 45.], 1.));
    mode.release();
    assert_eq!(mode.copy_item().as_deref(), Ok("there\na@example.test"));
    mode.select_all();
    assert_eq!(
        mode.selected().as_deref(),
        Ok("Hello there\na@example.test")
    );
}

#[test]
fn redact_all_is_one_undo_step_of_ordinary_solid_objects() {
    use mdcap_library::annotations::{Geometry, Redaction};
    let mut edit = Session::new(Document {
        crop: Some(Crop {
            x: 100,
            y: 200,
            width: 300,
            height: 100,
        }),
        objects: Vec::new(),
    });
    let mut found = sample();
    if let Ok(report) = &mut found.sensitive {
        report.regions.push(SensitiveRegion {
            kind: SensitiveKind::Phone,
            bounds: area(10., 10., 50., 22.),
            line: 0,
        });
    }
    let mode = TextMode::shown(found, (300, 100), &edit.document);
    let covering = mode.redactions(&edit.document, [100., 200.]).unwrap();
    assert!(covering.complete);
    // In document points, with room round the word, and inside the picture.
    assert_eq!(
        covering.boxes,
        [([108., 238.], [224., 254.]), ([108., 208.], [152., 224.])]
    );
    let before = edit.document.clone();
    assert!(edit.redact_all(&covering.boxes));
    assert_eq!(edit.document.objects.len(), 2);
    assert!(edit.document.objects.iter().all(|object| matches!(
        object.shape,
        Geometry::Redact {
            style: Redaction::Solid,
            ..
        }
    )));
    assert!(covering.told(true).contains("Covered 2 places"));
    // Each can go on its own.
    let both = edit.document.clone();
    edit.command(Command::Tool(crate::annotation::Tool::Select));
    edit.press([110., 210.], 2.);
    edit.release();
    edit.command(Command::Delete);
    assert_eq!(edit.document.objects.len(), 1);
    edit.command(Command::Undo);
    assert_eq!(edit.document, both);
    // And one undo takes all of them back.
    edit.command(Command::Undo);
    assert_eq!(edit.document, before);

    // A document that has no room for them all takes none, and nothing claims otherwise.
    let mut full = Session::new(Document {
        crop: None,
        objects: vec![both.objects[0].clone(); 4095],
    });
    assert!(!full.redact_all(&covering.boxes));
    assert_eq!(full.document.objects.len(), 4095);
    assert!(covering.told(false).starts_with("Nothing was covered"));
    assert!(!Session::new(Document::default()).redact_all(&[]));
}

/// The options row says what cannot be done and why.
#[test]
fn the_row_offers_what_the_result_allows() {
    let item = |mode: &TextMode, command: TextCommand| {
        mode.groups()
            .0
            .into_iter()
            .flat_map(|group| group.items)
            .find(|item| item.key == Some(Command::Text(command)))
    };
    let mode = mode();
    let redact = item(&mode, TextCommand::RedactAll).unwrap();
    assert!(redact.enabled);
    assert!(format!("{:?}", redact.art).contains("Redact all (1)"));
    // Only the code that has no outline to press gets an item.
    assert!(item(&mode, TextCommand::Code(1)).is_some());
    assert!(item(&mode, TextCommand::Code(0)).is_none());
    let mut found = sample();
    found.sensitive = Err(mdcap_recognize::SensitiveError::MatchLimit);
    let mode = TextMode::shown(found, (300, 100), &Document::default());
    let redact = item(&mode, TextCommand::RedactAll).unwrap();
    assert!(!redact.enabled && redact.tip.contains("too many"));
    let mut found = sample();
    found.sensitive = Ok(SensitiveReport::default());
    let mode = TextMode::shown(found, (300, 100), &Document::default());
    let redact = item(&mode, TextCommand::RedactAll).unwrap();
    assert!(!redact.enabled && redact.tip.contains("were found"));
}

/// The pick is one for the whole process, so the tests that make one take turns.
static LANGUAGE_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// With one language installed there is nothing to choose. A pick is for a different one.
#[test]
fn the_row_offers_the_other_installed_languages() {
    let read_as = |mode: &TextMode| {
        mode.groups()
            .0
            .into_iter()
            .flat_map(|group| group.items)
            .filter(|item| matches!(item.key, Some(Command::Text(TextCommand::Language(_)))))
            .map(|item| item.on)
            .collect::<Vec<_>>()
    };
    assert!(read_as(&mode()).is_empty());
    let mut found = sample();
    if let Ok(text) = &mut found.text {
        text.language = Some("en-US".into());
        text.available = ["tr-TR", "en-US", "de-DE", "fr-FR", "it-IT"]
            .map(Into::into)
            .into();
    }
    let _alone = LANGUAGE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let mode = TextMode::shown(found, (300, 100), &Document::default());
    assert_eq!(read_as(&mode), [false, true, false, false]);
    assert!(!mode.pick_language(1) && !mode.pick_language(9));
    assert!(mode.pick_language(0));
    assert_eq!(
        super::LANGUAGE.lock().unwrap().take().as_deref(),
        Some("tr-TR")
    );
}

/// A pick that reads nothing would otherwise stay: the mode ends, and its row with it.
#[test]
fn a_picked_language_that_reads_nothing_is_forgotten() {
    let _alone = LANGUAGE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let nothing = || {
        Ok(Recognition {
            text: Ok(Text::new(None, Direction::LeftToRight, Vec::new())),
            codes: Ok(Vec::new()),
            sensitive: Ok(SensitiveReport::default()),
        })
    };
    let document = Document::default();
    let picked = || super::LANGUAGE.lock().unwrap().clone();
    let pick = |tag: &str| *super::LANGUAGE.lock().unwrap() = Some(tag.into());
    let asked = |result, tag: &str| TextMode {
        asked: Some(tag.into()),
        ..reading(result, &document)
    };
    pick("tr-TR");
    // Something was read: the pick stays, and the row to change it is there.
    asked(Ok(sample()), "tr-TR").poll(&document);
    assert_eq!(picked().as_deref(), Some("tr-TR"));
    // Another pick than the one this reading was in is not this reading's to forget.
    asked(nothing(), "de-DE").poll(&document);
    reading(nothing(), &document).poll(&document);
    assert_eq!(picked().as_deref(), Some("tr-TR"));
    assert!(matches!(
        asked(nothing(), "tr-TR").poll(&document),
        Some(Finished::Ended(_))
    ));
    assert_eq!(picked(), None);
}

/// The lines that are left stay marked until a redaction holds them.
#[test]
fn what_redact_all_left_stays_marked_until_it_is_covered() {
    use mdcap_library::annotations::{Geometry, Object, Redaction};
    let crop = Some(Crop {
        x: 100,
        y: 200,
        width: 300,
        height: 100,
    });
    let mut document = Document {
        crop,
        objects: Vec::new(),
    };
    let covering = |found| {
        TextMode::shown(found, (300, 100), &document)
            .redactions(&document, [100., 200.])
            .unwrap()
    };
    assert!(covering(sample()).leftover.is_none());
    let covering = covering(sample_with_a_gap());
    assert!(!covering.complete);
    let left = covering.leftover.as_ref().unwrap();
    assert!(left.marks(&document).is_empty());
    let redact = |from, to| Object {
        colour: [25; 3],
        shape: Geometry::Redact {
            from,
            to,
            block: 8.,
            style: Redaction::Solid,
        },
    };
    for &(from, to) in &covering.boxes {
        document.objects.push(redact(from, to));
    }
    let line = Mark {
        kind: MarkKind::Doubtful,
        bounds: area(10., 10., 100., 22.),
    };
    assert_eq!(left.marks(&document), [line]);
    // Half of it is not enough. A box drawn from its far corner counts.
    document.objects.push(redact([105., 205.], [150., 230.]));
    assert_eq!(left.marks(&document), [line]);
    document.objects.push(redact([205., 230.], [105., 205.]));
    assert!(left.marks(&document).is_empty());
    document.objects.pop();
    document.crop = None;
    assert!(left.marks(&document).is_empty());
}

const ROOM: Rect = Rect {
    x: 0.,
    y: 0.,
    w: 900.,
    h: 600.,
};

fn card(mode: &TextMode) -> CardView {
    mode.card(ROOM, |p| (p.x, p.y)).unwrap()
}

#[test]
fn a_link_opens_only_from_its_card_and_never_with_the_click_that_showed_it() {
    let mut mode = mode();
    let shown = Instant::now();
    assert!(mode.card(ROOM, |p| (p.x, p.y)).is_none());
    mode.press([220., 40.], 2., shown);
    let view = card(&mode);
    assert_eq!(view.title, "QR code");
    assert_eq!(view.rows.concat(), "https://example.test/a?b=1");
    assert_eq!(view.host, ["Goes to example.test"]);
    // The card is beside its code, not under the pointer.
    assert!(view.rect.x >= 240. && view.rect.right() <= ROOM.w);
    assert!(view.rect.bottom() <= ROOM.h);
    let press =
        |mode: &mut TextMode, command, after| mode.card_press(&view, command, shown + after);
    assert!(matches!(
        press(&mut mode, CardCommand::Open, Duration::from_millis(200)),
        CardAsk::Refused(_)
    ));
    assert_eq!(
        press(&mut mode, CardCommand::Open, OPEN_AFTER),
        CardAsk::Open("https://example.test/a?b=1".into())
    );
    assert_eq!(
        press(&mut mode, CardCommand::Copy, Duration::ZERO),
        CardAsk::Copy("https://example.test/a?b=1".into())
    );
    press(&mut mode, CardCommand::Close, Duration::ZERO);
    assert!(mode.card(ROOM, |p| (p.x, p.y)).is_none());

    // A code that is no link has nothing to open.
    mode.show_code(1, shown);
    let view = card(&mode);
    assert!(view.host.is_empty());
    assert!(view.strip.item(CardCommand::Open).is_none());
    assert_eq!(
        mode.card_press(&view, CardCommand::Open, shown + OPEN_AFTER),
        CardAsk::Nothing
    );
    assert!(mode.close_card() && !mode.close_card());
}

#[test]
fn a_link_that_does_not_fit_on_the_card_can_only_be_copied() {
    let long = format!("https://example.test/{}", "a".repeat(4000));
    let mut found = sample();
    found.codes = Ok(vec![code(&long, Some((200., 20.)))]);
    let mut mode = TextMode::shown(found, (300, 100), &Document::default());
    let now = Instant::now();
    mode.press([220., 40.], 2., now);
    let view = card(&mode);
    assert!(view.strip.item(CardCommand::Open).is_none());
    assert!(view.warnings[0].contains("too long"));
    assert!(view.rows.last().unwrap().ends_with('…'));
    assert_eq!(
        mode.card_press(&view, CardCommand::Open, now + OPEN_AFTER),
        CardAsk::Nothing
    );
    assert_eq!(
        mode.card_press(&view, CardCommand::Copy, now),
        CardAsk::Copy(long)
    );
    // Too small a place for any card.
    assert!(
        mode.card(Rect::new(0., 0., 100., 600.), |p| (p.x, p.y))
            .is_none()
    );
}

/// Where a link leads is at the end of its host, and that end is always on the card.
#[test]
fn a_long_host_is_on_the_card_to_its_end() {
    let host = format!("{}evil.test", "accounts.bank.example.".repeat(10));
    let link = format!("https://{host}/");
    let shown = |link: &str, room: Rect| {
        let mut found = sample();
        found.codes = Ok(vec![code(link, Some((200., 20.)))]);
        let mut mode = TextMode::shown(found, (300, 100), &Document::default());
        mode.press([220., 40.], 2., Instant::now());
        mode.card(room, |p| (p.x, p.y))
    };
    let view = shown(&link, ROOM).unwrap();
    assert_eq!(view.host[0], "Goes to");
    assert_eq!(view.host[1..].concat(), host);
    assert!(view.host.last().unwrap().ends_with(".evil.test"));
    assert!(view.strip.item(CardCommand::Open).is_some());
    // Each row is drawn inside the card.
    let mut bitmap = mdshared_text::Bitmap::new(8, 8);
    let mut gfx = Gfx::new();
    let mut painter = Painter::new(&mut bitmap, &mut gfx, 1.);
    for row in &view.host {
        assert!(painter.measure(Face::Semibold, 12., row) < 2. * view.rect.w);
    }

    // Where the card has no room for all of it, the end is what is left, and nothing opens.
    for height in [140., 160., 200., 230.] {
        let room = Rect::new(0., 0., 300., height);
        let view = shown(&format!("{link}{}", "a".repeat(900)), room).unwrap();
        assert!(view.strip.item(CardCommand::Open).is_none());
        assert!(view.host[0].starts_with('…'), "{:?}", view.host);
        assert!(view.host.last().unwrap().ends_with("evil.test"));
        assert!(view.rect.h <= height && view.warnings[0].contains("too long"));
    }
}

/// A row of a link is drawn whole: the card counts on this width for a character.
#[test]
fn a_link_rows_characters_are_no_wider_than_the_card_counts_on() {
    let mut bitmap = mdshared_text::Bitmap::new(8, 8);
    let mut gfx = Gfx::new();
    let mut painter = Painter::new(&mut bitmap, &mut gfx, 1.);
    for text in ["W", "i", "%", "/"] {
        let width = painter.measure(Face::Mono, 12., &text.repeat(50)) / 50.;
        assert!(width <= COLUMN, "{text} is {width} wide");
    }
}

#[test]
fn the_overlays_boxes_blend_over_the_picture_and_repaint_only_what_changed() {
    let mark = |kind, bounds| Mark { kind, bounds };
    let line = mark(MarkKind::Line, area(2., 2., 30., 10.));
    let old = Overlaid::new(&[line], &[]);
    let picked = mark(MarkKind::Selected, area(4.5, 3., 9.5, 8.));
    let new = Overlaid::new(&[line, picked], &[]);
    let rect = mdcap_model::geom::Rect::new;
    // Only the selection differs; its box is grown to whole pixels.
    assert_eq!(
        Overlaid::changed(Some(&old), Some(&new)),
        Some(rect(4, 3, 6, 5))
    );
    assert_eq!(Overlaid::changed(Some(&new), Some(&new)), None);
    assert_eq!(Overlaid::changed(Some(&new), None), Some(rect(2, 2, 28, 8)));
    let row = |marks: &Overlaid, y: i32, x: i32, pixels: usize| {
        let mut out = [255, 255, 255, 255].repeat(pixels);
        marks.blend(y, x, &mut out);
        out
    };
    // Outside: untouched. A row asked for in part gets the same pixels as the whole one.
    assert_eq!(row(&new, 1, 0, 40), [255; 160]);
    let whole = row(&new, 5, 0, 40);
    assert_eq!(whole[..8], [255; 8]);
    // A line that was only read has nothing on it.
    assert_eq!(whole[8..12], [255; 4]);
    assert_eq!(row(&new, 5, 6, 10), whole[24..64]);
    assert!(whole[4 * 6 + 2] < whole[4 * 20 + 2]);

    let quad = [(10., 10.), (30., 10.), (30., 30.), (10., 30.)].map(|(x, y)| Point { x, y });
    let codes = Overlaid::new(&[], &[quad]);
    let middle = row(&codes, 20, 0, 40);
    let green = |x: usize| middle[4 * x + 1] > middle[4 * x + 2];
    // The outline stands 3 pixels off the code.
    assert!(green(7) && green(32) && !green(10) && !green(20) && !green(3));
    assert_eq!(
        Overlaid::changed(None, Some(&codes)),
        Some(rect(5, 5, 30, 30))
    );
}
