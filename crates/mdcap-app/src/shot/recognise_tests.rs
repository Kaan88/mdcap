use std::{rc::Rc, time::Instant};

use mdcap_library::annotations::{Document, Geometry};
use mdcap_model::geom::{Pt, Rect};
use mdshared_text::image::Image;

use super::{
    super::{Edit, Snapshot},
    Text, TextView, Woken,
};
use crate::{
    annotation::{Command, Tool},
    recognise::{TextMode, tests::sample},
};

const SELECTION: Rect = Rect {
    x: -40,
    y: 15,
    w: 300,
    h: 100,
};

/// An overlay's edit with its selection frozen by `Ctrl+T` and the text already read.
fn reading() -> Edit {
    let mut edit = Edit::new();
    edit.snapshot = Some(Snapshot {
        rect: SELECTION,
        rounded: None,
        outline: None,
        repeat: None,
        coverage: vec![SELECTION],
        base: Image::new(300, 100, [250, 250, 250, 255].repeat(300 * 100))
            .unwrap()
            .into(),
        rendered: None,
        shown_rebuild: false,
    });
    edit.text = Some(Text {
        mode: TextMode::shown(sample(), (300, 100), &Document::default()),
        overlaid: None,
        froze: true,
        pressed: None,
        opening: None,
        view: Default::default(),
    });
    edit.refresh_text();
    edit
}

fn pixel(edit: &Edit, x: i32, y: i32) -> [u8; 4] {
    let layer = edit.layer().unwrap();
    let mut out = [0; 4];
    layer.row(y, x, &mut out);
    out
}

#[test]
fn the_words_are_drawn_over_the_frozen_selection_and_go_with_the_mode() {
    let mut edit = reading();
    assert_eq!(edit.layer().unwrap().rect, SELECTION);
    let (paper, plain) = (pixel(&edit, 150, 90), pixel(&edit, 65, 15));
    assert_eq!(paper, [250, 250, 250, 255]);
    // What was only read has nothing on it; what looks sensitive has.
    assert_eq!(plain, paper);
    assert_ne!(pixel(&edit, 65, 45), paper);
    edit.text
        .as_mut()
        .unwrap()
        .mode
        .press([65., 15.], 2., Instant::now());
    edit.refresh_text();
    // Only the word that was picked is repainted.
    assert_eq!(edit.layer().unwrap().dirty, Some(Rect::new(60, 10, 40, 12)));
    assert_ne!(pixel(&edit, 65, 15), plain);
    // Leaving gives the selection back to aiming, as nothing was drawn.
    edit.leave_text(false);
    assert!(edit.layer().is_none() && !edit.locked());
}

#[test]
fn leaving_puts_the_pointer_back_over_a_selection_that_can_change() {
    let mut edit = reading();
    let cursor = mdcap_capture::Cursor {
        width: 2,
        height: 3,
        hotspot: Pt::new(0, 0),
        rgba: [200, 100, 50, 255].repeat(6),
    };
    edit.captured_pointer(Some(&cursor), Pt::new(0, 40));
    // `Ctrl+T` froze a selection with the pointer showing.
    edit.toggle_waiting_pointer(true);
    let snapshot = edit.snapshot.take().unwrap();
    let base = snapshot.base.clone();
    edit.freeze(snapshot);
    assert_eq!(edit.session.document.objects.len(), 1);
    // It is in what is read and in what the overlay shows meanwhile.
    let read = edit.shown_picture().unwrap();
    assert!(!std::sync::Arc::ptr_eq(&read, &base));
    assert_eq!(read.rgba[(26 * 300 + 41) * 4..][..4], [200, 100, 50, 255]);
    assert_eq!(pixel(&edit, 41, 26), [50, 100, 200, 255]);
    edit.leave_text(false);
    assert!(!edit.locked() && edit.layer().is_none());
    assert!(edit.session.document.is_empty());
    assert_eq!(edit.pointer_sprite().unwrap().rect, Rect::new(0, 40, 2, 3));
    // A pointer the user toggled in the frozen picture is a step to undo: nothing is dropped.
    let mut edit = reading();
    edit.captured_pointer(Some(&cursor), Pt::new(0, 40));
    edit.toggle_pointer(SELECTION);
    edit.leave_text(false);
    assert!(edit.locked() && edit.session.document.objects.len() == 1);
}

/// The picture can be large, and this runs on the overlay's thread.
#[test]
fn a_picture_with_nothing_on_it_is_read_without_a_copy() {
    let mut edit = reading();
    let read = edit.shown_picture().unwrap();
    let base = &edit.snapshot.as_ref().unwrap().base;
    assert!(std::sync::Arc::ptr_eq(&read, base) && edit.cache.image().is_none());
}

#[test]
fn a_tool_ends_the_mode_and_keeps_the_frozen_selection() {
    let mut edit = reading();
    edit.leave_text(true);
    assert!(edit.locked() && edit.text.is_none());
    edit.session.command(Command::Tool(Tool::Pen));
    edit.render().unwrap();
    // The boxes are gone from the layer that stays.
    assert_eq!(pixel(&edit, 65, 15), [250, 250, 250, 255]);
}

#[test]
fn redact_all_covers_the_marked_word_in_what_is_shown_and_delivered() {
    let mut edit = reading();
    edit.redact_text().unwrap();
    assert!(edit.text.is_none() && edit.locked());
    assert!(
        edit.note
            .as_deref()
            .unwrap()
            .starts_with("Covered 1 place.")
    );
    assert_eq!(edit.session.tool, Tool::Select);
    assert_eq!(pixel(&edit, 60, 45), [0x1A, 0x17, 0x15, 255]);
    let (snapshot, document) = edit.finish();
    let picture = snapshot.unwrap().rendered.unwrap();
    assert_eq!(
        picture.rgba[(45 * 300 + 60) * 4..][..4],
        [0x15, 0x17, 0x1A, 255]
    );
    assert!(matches!(
        document.objects[..],
        [ref object] if matches!(object.shape, Geometry::Redact { .. })
    ));
}

/// The amber boxes of what was not covered are on the overlay, and never in the picture.
#[test]
fn what_redact_all_left_stays_marked_on_the_overlay_only() {
    let mut edit = reading();
    edit.text.as_mut().unwrap().mode = TextMode::shown(
        crate::recognise::tests::sample_with_a_gap(),
        (300, 100),
        &Document::default(),
    );
    edit.redact_text().unwrap();
    let paper = [250, 250, 250, 255];
    assert!(
        edit.note
            .as_deref()
            .unwrap()
            .starts_with("Not everything is covered: 1 match")
    );
    assert_eq!(edit.session.tool, Tool::Redact);
    assert_ne!(pixel(&edit, 55, 15), paper);
    assert_eq!(pixel(&edit, 150, 90), paper);
    // Covering the line by hand takes its box away, and its undo brings it back.
    edit.session.picture = Some([300., 100.]);
    edit.session.press([5., 5.], 2.);
    edit.session.moved([110., 30.], false);
    edit.session.release();
    edit.render().unwrap();
    assert!(
        edit.leftover
            .as_ref()
            .unwrap()
            .lines
            .marks(&edit.session.document)
            .is_empty()
    );
    assert_eq!(pixel(&edit, 55, 15), [0x1A, 0x17, 0x15, 255]);
    edit.session.command(Command::Undo);
    edit.render().unwrap();
    assert_ne!(pixel(&edit, 55, 15), paper);
    // Without its redactions nothing is left to say.
    edit.session.command(Command::Undo);
    edit.render().unwrap();
    assert_eq!(pixel(&edit, 55, 15), paper);
    edit.session.command(Command::Redo);
    edit.render().unwrap();
    assert_ne!(pixel(&edit, 55, 15), paper);
    let (snapshot, _) = edit.finish();
    let picture = snapshot.unwrap().rendered.unwrap();
    assert_eq!(picture.rgba[(15 * 300 + 55) * 4..][..4], paper);
}

#[test]
fn copied_text_goes_out_once_and_its_answer_is_a_note() {
    let mut edit = reading();
    let copied = edit.text.as_ref().unwrap().mode.copy_item();
    edit.copy_text(copied);
    assert_eq!(
        edit.take_clip().as_deref(),
        Some("Hello there\na@example.test")
    );
    assert_eq!(edit.take_clip(), None);
    assert!(!edit.delivered("Copied #102030"));
    assert!(edit.delivered(crate::shot::TEXT_COPIED));
    assert_eq!(edit.note.as_deref(), Some("Text copied"));
    edit.copy_text(Err("why not"));
    assert_eq!(
        (edit.take_clip(), edit.note.as_deref()),
        (None, Some("why not"))
    );
}

/// The overlay closes only when the shell took the link; a failure is said and it stays.
#[test]
fn the_overlay_closes_for_an_opened_link_and_stays_for_a_failed_one() {
    let mut edit = reading();
    assert_eq!(edit.wake(), Woken::Nothing);
    let (send, opening) = std::sync::mpsc::channel();
    edit.text.as_mut().unwrap().opening = Some(opening);
    assert_eq!(edit.wake(), Woken::Nothing);
    send.send(Err("no browser".into())).unwrap();
    assert_eq!(edit.wake(), Woken::Paint);
    assert_eq!(edit.note.as_deref(), Some("no browser"));
    let (send, opening) = std::sync::mpsc::channel();
    edit.text.as_mut().unwrap().opening = Some(opening);
    send.send(Ok(())).unwrap();
    assert_eq!(edit.wake(), Woken::Close);
    assert!(edit.text.is_none());
}

#[test]
fn the_bar_is_the_modes_while_it_is_on() {
    let mut edit = reading();
    let view = edit.text_view().unwrap();
    assert!(view.has_text && !view.reading);
    assert_eq!(view.sensitive, 1);
    assert_eq!(
        view.codes.iter().map(|code| code.0).collect::<Vec<_>>(),
        [1]
    );
    assert!(view.about.starts_with("3 words"), "{}", view.about);
    // One installed language is no choice, and it is not named when it is not known.
    assert!(view.languages.len() < 2);
    // It is made once, and again only when words are selected or no longer are.
    assert!(Rc::ptr_eq(&view, &edit.text_view().unwrap()));
    edit.text.as_mut().unwrap().mode.select_all();
    let selected = edit.text_view().unwrap();
    assert!(selected.copy.starts_with("Copy the selected"));
    assert!(Rc::ptr_eq(&selected, &edit.text_view().unwrap()));
    edit.text
        .as_mut()
        .unwrap()
        .mode
        .press([1., 1.], 0., Instant::now());
    assert_eq!(edit.text_view().unwrap(), view);
    edit.leave_text(false);
    assert!(edit.text_view().is_none());
}

/// Every installed language is offered, and the one that was read is ticked.
#[test]
fn the_bar_offers_the_installed_languages() {
    let mut found = sample();
    if let Ok(text) = &mut found.text {
        text.language = Some("en-US".into());
        text.available = ["tr-TR", "en-US", "de-DE", "fr-FR", "it-IT"]
            .map(Into::into)
            .into();
    }
    let mode = TextMode::shown(found, (300, 100), &Document::default());
    let used: Vec<bool> = TextView::of(&mode).languages.iter().map(|l| l.1).collect();
    assert_eq!(used, [false, true, false, false, false]);
}

/// The real overlay over one display with a page of ours on it, the real helper process and
/// the overlay's own events, from `Ctrl+T` to the covered address. No system input, hotkey or
/// clipboard is involved, and no window of ours may be activated.
#[test]
#[ignore = "needs a desktop and an English Windows OCR language"]
fn live_overlay_reads_copies_and_redacts_without_taking_focus() {
    use mdcap_capture::{
        Capture, Clock, EarlyKeys, Event, Key, Modifiers, Overlay, activation_count, next_event,
    };
    use mdcap_draw::Draw;
    use mdcap_model::{geom::Pt, keytable::Mode};
    use mdshared_ui::gfx::{Face, Gfx, Painter};
    use std::{rc::Rc, time::Duration};

    use super::super::super::{Aim, live, paint};

    let clock = Clock::new().unwrap();
    let capture = Capture::take(clock).unwrap();
    capture.flush(clock).unwrap();
    let displays = [mdcap_capture::displays().unwrap()[0]];
    let display = displays[0].rect;
    let mut overlay =
        Overlay::open(&capture, &[display], clock, EarlyKeys::register(false)).unwrap();
    // What the display shows from here on is this page, as after an HDR rebuild.
    let mut page = mdshared_text::Bitmap::new(display.w as u32, display.h as u32);
    page.clear([255; 3]);
    let mut gfx = Gfx::new();
    let mut painter = Painter::new(&mut page, &mut gfx, 2.);
    for (row, text) in ["Quiet morning at the lake", "Write to mail@example.com"]
        .iter()
        .enumerate()
    {
        let y = 40. + 34. * row as f32;
        painter.text(Face::Ui, 16., 30., y, text, [20; 3], 400.);
    }
    for pixel in page.pixels.as_chunks_mut::<4>().0 {
        pixel[3] = 255;
    }
    overlay
        .present(vec![(display, Rc::new(page.pixels))])
        .unwrap();

    let selection = Rect::new(display.x + 20, display.y + 20, 700, 190);
    let mut aim = Aim::new(
        display,
        Pt::new(selection.x, selection.y),
        &[],
        &displays,
        &Mode::Select,
    );
    aim.selection.set_rect(Some(selection));
    let mut edit = Edit::new();
    let mut draw = Draw::new(true);
    let mut chrome = super::super::super::Chrome::default();
    let view = live::LiveAim::default();
    let activations = activation_count();
    let mut send = |edit: &mut Edit, overlay: &mut Overlay<'_>, event: Event| {
        let action = edit
            .event(event, overlay, &mut aim, &[display])
            .unwrap()
            .expect("the text mode has the event");
        assert_eq!(action, None);
        paint(
            overlay,
            &mut aim,
            &mut draw,
            false,
            &mut chrome,
            (&view, edit),
        )
        .unwrap();
    };
    let key = |label| Event::Key(Key::Unavailable(label));
    send(&mut edit, &mut overlay, key("Recognise text"));
    assert!(edit.locked() && edit.text.is_some());
    let deadline = Instant::now() + Duration::from_secs(40);
    while edit.wake() == Woken::Nothing {
        assert!(Instant::now() < deadline, "nothing was read");
        next_event(Some(20)).unwrap();
    }
    assert_eq!(
        edit.note.as_deref(),
        Some("Found 2 lines, 1 sensitive item.")
    );

    send(&mut edit, &mut overlay, key("Select text"));
    send(&mut edit, &mut overlay, Event::Key(Key::Copy));
    assert_eq!(
        edit.take_clip().as_deref(),
        Some("Quiet morning at the lake\nWrite to mail@example.com")
    );
    // A drag over the first line, from its first word to its second.
    let word = |edit: &Edit, index: usize| {
        let mark = edit.text.as_ref().unwrap().mode.marks()[0].bounds;
        let x = mark.left + 10. + 90. * index as f32;
        Pt::new(
            selection.x + x as i32,
            selection.y + ((mark.top + mark.bottom) / 2.) as i32,
        )
    };
    let mods = Modifiers::default();
    let (from, to) = (word(&edit, 0), word(&edit, 1));
    send(&mut edit, &mut overlay, Event::Down(from, mods));
    send(&mut edit, &mut overlay, Event::Move(to, mods, true));
    send(&mut edit, &mut overlay, Event::Up(to, mods));
    send(&mut edit, &mut overlay, Event::Key(Key::Copy));
    assert_eq!(edit.take_clip().as_deref(), Some("Quiet morning"));

    // The address is covered in what is shown and in what would be delivered.
    let address = edit
        .text
        .as_ref()
        .unwrap()
        .mode
        .redactions(&Document::default(), [0., 0.])
        .unwrap()
        .boxes[0];
    edit.redact_text().unwrap();
    assert!(
        edit.note
            .as_deref()
            .unwrap()
            .starts_with("Covered 1 place.")
    );
    let (snapshot, _) = edit.finish();
    let picture = snapshot.unwrap().rendered.unwrap();
    for y in address.0[1] as u32..address.1[1] as u32 {
        for x in address.0[0] as u32..address.1[0] as u32 {
            let at = ((y * picture.width + x) * 4) as usize;
            assert_eq!(picture.rgba[at..at + 3], [0x15, 0x17, 0x1A]);
        }
    }
    assert_eq!(activation_count(), activations);
}
