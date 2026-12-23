use std::time::Instant;

use mdcap_library::annotations::{Document, Geometry};
use mdcap_model::geom::Rect;
use mdshared_text::image::Image;

use super::{
    super::{Edit, Snapshot},
    Text, Woken,
};
use crate::{
    annotation::{Command, Tool},
    recognise::{TextCommand, TextMode, tests::sample},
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
        repeat: None,
        coverage: vec![SELECTION],
        base: Image::new(300, 100, [250, 250, 250, 255].repeat(300 * 100)).unwrap(),
        rendered: None,
        shown_rebuild: false,
    });
    edit.text = Some(Text {
        mode: TextMode::shown(sample(), (300, 100), &Document::default()),
        overlaid: None,
        froze: true,
        pressed: None,
        opening: None,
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
    assert_ne!(plain, paper);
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
    assert_eq!(pixel(&edit, 60, 45), [25, 25, 25, 255]);
    let (snapshot, document) = edit.finish();
    let picture = snapshot.unwrap().rendered.unwrap();
    assert_eq!(picture.rgba[(45 * 300 + 60) * 4..][..4], [25, 25, 25, 255]);
    assert!(matches!(
        document.objects[..],
        [ref object] if matches!(object.shape, Geometry::Redact { .. })
    ));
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
fn the_options_row_is_the_modes_while_it_is_on() {
    let mut edit = reading();
    let keys: Vec<_> = edit
        .text_row()
        .unwrap()
        .left
        .into_iter()
        .flat_map(|group| group.items)
        .filter_map(|item| item.key)
        .collect();
    assert_eq!(
        keys,
        [
            Command::Text(TextCommand::Copy),
            Command::Text(TextCommand::RedactAll),
            Command::Text(TextCommand::Code(1)),
        ]
    );
    edit.leave_text(false);
    assert!(edit.text_row().is_none());
}
