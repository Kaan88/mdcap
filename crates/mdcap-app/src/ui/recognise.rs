//! The text mode in the screenshot editor: its events, its results, and where it stands on
//! the canvas. The mode itself is [`crate::recognise`].

use std::{sync::Arc, time::Instant};

use mdshared_ui::{
    gfx::{Painter, Rect},
    host::{Button, Cx, Event},
    keys::KeyName,
    theme::Palette,
};

use super::{Msg, Shell, State, library, track_worker};
use crate::{
    annotation::{Command, Tool},
    recognise::{
        CardAsk, CardView, Finished, TextCommand, TextMode, draw_card, draw_marks, launch,
    },
};

impl library::Viewer {
    /// Where the picture that is shown starts in the document: the crop's corner.
    fn text_origin(&self) -> [f32; 2] {
        self.edit
            .document
            .crop
            .map_or([0., 0.], |crop| [crop.x as f32, crop.y as f32])
    }

    /// A window point in the pixels of the picture that is shown.
    fn text_point(&self, canvas: Rect, at: (f32, f32), clamp: bool) -> Option<[f32; 2]> {
        let [x, y] = self.point(canvas, at, clamp)?;
        let [left, top] = self.text_origin();
        Some([x - left, y - top])
    }

    fn text_card(&self, canvas: Rect) -> Option<CardView> {
        let placed = self.placed(canvas);
        let scale = placed.w / self.rendered().width as f32;
        self.text
            .as_ref()?
            .card(canvas, |p| (placed.x + p.x * scale, placed.y + p.y * scale))
    }

    /// Ends the mode. Its reading stops with it.
    pub(super) fn leave_text(&mut self) {
        self.text = None;
        self.edit.reading = false;
    }

    /// Draws the mode's boxes over the picture. The caller has clipped to the canvas.
    pub(super) fn draw_text_marks(&self, p: &mut Painter, canvas: Rect) {
        let (marks, outlines) = match (&self.text, &self.leftover) {
            (Some(text), _) => (text.marks(), text.outlines()),
            (None, Some(left)) => (left.marks(&self.edit.document), Vec::new()),
            (None, None) => return,
        };
        let placed = self.placed(canvas);
        let scale = placed.w / self.rendered().width as f32;
        draw_marks(p, &marks, &outlines, |at| {
            (placed.x + at.x * scale, placed.y + at.y * scale)
        });
    }

    pub(super) fn draw_text_card(
        &self,
        p: &mut Painter,
        pal: &Palette,
        canvas: Rect,
        pointer: (f32, f32),
    ) {
        if let Some(view) = self.text_card(canvas) {
            p.shadow(view.rect, 8., pal.dark);
            p.frame(view.rect, 8., pal.popup, pal.popup_line);
            draw_card(p, pal, &view, view.strip.hit(pointer.0, pointer.1));
        }
    }
}

impl Shell {
    fn start_text(&mut self, cx: &Cx<'_, Msg>) {
        let proxy = self.item_sender(cx);
        let State::Screenshot(viewer) = &mut self.state else {
            return;
        };
        viewer.edit.rest();
        viewer.edit.reading = true;
        viewer.drag(None);
        viewer.note.clear();
        viewer.leftover = None;
        let picture = Arc::clone(viewer.rendered());
        viewer.text = Some(TextMode::start(picture, &viewer.edit.document, move || {
            proxy(Msg::TextRead)
        }));
    }

    /// A worker has the text, or has none.
    pub(super) fn text_read(&mut self) {
        let State::Screenshot(viewer) = &mut self.state else {
            return;
        };
        let Some(text) = &mut viewer.text else {
            return;
        };
        match text.poll(&viewer.edit.document) {
            None => {}
            Some(Finished::Shown(note)) => viewer.note = note,
            Some(Finished::Ended(note)) => {
                viewer.leave_text();
                viewer.note = note;
            }
        }
    }

    /// Puts text on the clipboard from a worker: another program can hold the clipboard for a
    /// second.
    fn copy_text(&mut self, cx: &Cx<'_, Msg>, text: Result<String, &'static str>) {
        let proxy = self.item_sender(cx);
        let State::Screenshot(viewer) = &mut self.state else {
            return;
        };
        let text = match text {
            Ok(text) => text,
            Err(why) => {
                viewer.note = why.into();
                return;
            }
        };
        track_worker(std::thread::spawn(move || {
            let note = library::copy_text(&text).map_or_else(
                |error| format!("The text could not be copied: {error}"),
                |()| "Text copied".into(),
            );
            proxy(Msg::TextNote(note));
        }));
    }

    fn text_command(&mut self, cx: &mut Cx<'_, Msg>, command: TextCommand) {
        let State::Screenshot(viewer) = &mut self.state else {
            return;
        };
        let origin = viewer.text_origin();
        let Some(text) = &mut viewer.text else {
            return;
        };
        match command {
            TextCommand::Leave => {
                viewer.leave_text();
                viewer.note.clear();
            }
            TextCommand::Copy => {
                let copied = text.copy_item();
                self.copy_text(cx, copied);
            }
            TextCommand::Language(index) => {
                if text.pick_language(index) {
                    self.start_text(cx);
                }
            }
            TextCommand::Code(code) => text.show_code(code, Instant::now()),
            TextCommand::RedactAll => {
                let Some(mut covering) = text.redactions(&viewer.edit.document, origin) else {
                    return;
                };
                viewer.leave_text();
                let applied = viewer.edit.redact_all(&covering.boxes);
                let _ = viewer.edit.take_error();
                if applied {
                    // What is left over is covered by hand, so the tool for it is ready.
                    viewer.edit.command(Command::Tool(if covering.complete {
                        Tool::Select
                    } else {
                        Tool::Redact
                    }));
                    viewer.leftover = covering.leftover.take();
                    viewer.discard_on_close = false;
                }
                viewer.note = covering.told(applied);
                self.persist_annotations(cx);
            }
        }
    }

    /// Handles an event for the text mode. Answers whether it is dealt with. The caller has
    /// checked that this picture may be edited, so a picture that cannot leave the tool, for
    /// one whose redactions are not known, cannot have its text copied either.
    pub(super) fn text_input(&mut self, cx: &mut Cx<'_, Msg>, event: &Event) -> bool {
        let State::Screenshot(viewer) = &mut self.state else {
            return false;
        };
        let (w, h) = cx.size();
        let canvas = library::Viewer::canvas(w, h);
        // Which command the event stands for: this mode's, another one, or none.
        let command = match event {
            Event::Press {
                x,
                y,
                button: Button::Left,
                ..
            } if viewer
                .text_card(canvas)
                .is_none_or(|card| !card.rect.contains(*x, *y)) =>
            {
                match viewer.hit(w, h, *x, *y) {
                    Some(library::Hit::Edit(command)) => {
                        self.tip.press(Some(library::Hit::Edit(command)));
                        Some(command)
                    }
                    _ => None,
                }
            }
            Event::Key(k)
                if k.name == Some(KeyName::Char('t'))
                    && k.mods.ctrl
                    && !k.mods.shift
                    && !k.mods.alt =>
            {
                (!k.repeat).then_some(Command::Recognise)
            }
            _ => None,
        };
        match command {
            Some(Command::Recognise) => {
                if viewer.text.is_some() {
                    self.text_command(cx, TextCommand::Leave);
                } else if !viewer.edit.active() {
                    self.start_text(cx);
                }
                return true;
            }
            Some(Command::Text(command)) => {
                self.text_command(cx, command);
                return true;
            }
            Some(_) => {
                viewer.leave_text();
                return false;
            }
            None => {}
        }
        if viewer.text.is_none() {
            return false;
        }
        // One window pixel in the picture's: the tools' reach is seven of them.
        let unit = viewer.tolerance(canvas) / 7.;
        match event {
            Event::Key(k) if k.name == Some(KeyName::Escape) => {
                if let Some(text) = &mut viewer.text
                    && !text.close_card()
                {
                    self.text_command(cx, TextCommand::Leave);
                }
                true
            }
            Event::Key(k)
                if k.mods.ctrl
                    && !k.mods.shift
                    && !k.mods.alt
                    && matches!(k.name, Some(KeyName::Char('a' | 'c'))) =>
            {
                if let Some(text) = &mut viewer.text
                    && !k.repeat
                {
                    if k.name == Some(KeyName::Char('a')) {
                        text.select_all();
                        viewer.note.clear();
                    } else {
                        let copied = text.selected();
                        self.copy_text(cx, copied);
                    }
                }
                true
            }
            // Keys of the tools and of undo end the mode and do what they do.
            Event::Key(k) if !k.mods.alt && is_edit_key(k.name.as_ref(), k.mods.ctrl) => {
                viewer.leave_text();
                false
            }
            Event::Press {
                x,
                y,
                button: Button::Left,
                ..
            } if canvas.contains(*x, *y) => {
                let card = viewer
                    .text_card(canvas)
                    .filter(|card| card.rect.contains(*x, *y));
                if let Some(card) = card {
                    if let Some(command) = card.strip.hit(*x, *y) {
                        self.press_card(cx, &card, command);
                    }
                    return true;
                }
                let point = viewer.text_point(canvas, (*x, *y), true);
                viewer.note.clear();
                if let (Some(text), Some(point)) = (&mut viewer.text, point) {
                    text.press(point, 4. * unit, Instant::now());
                }
                true
            }
            Event::PointerMove { x, y } => {
                let point = viewer.text_point(canvas, (*x, *y), true);
                if let (Some(text), Some(point)) = (&mut viewer.text, point)
                    && text.dragging()
                {
                    text.drag(point, unit);
                    return true;
                }
                // The card's buttons light up under the pointer.
                if viewer.text_card(canvas).is_some() {
                    cx.request_redraw_all();
                }
                false
            }
            Event::Release {
                button: Button::Left,
                ..
            }
            | Event::PressLost {
                button: Button::Left,
            } => {
                if let Some(text) = &mut viewer.text
                    && text.dragging()
                {
                    text.release();
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    fn press_card(
        &mut self,
        cx: &mut Cx<'_, Msg>,
        card: &CardView,
        command: crate::recognise::CardCommand,
    ) {
        let State::Screenshot(viewer) = &mut self.state else {
            return;
        };
        let Some(text) = &mut viewer.text else {
            return;
        };
        match text.card_press(card, command, Instant::now()) {
            CardAsk::Nothing => {}
            CardAsk::Refused(why) => viewer.note = why.into(),
            CardAsk::Copy(value) => self.copy_text(cx, Ok(value)),
            CardAsk::Open(target) => {
                viewer.note = "Opening the link…".into();
                let proxy = self.item_sender(cx);
                launch(target, move |result| {
                    proxy(Msg::TextNote(
                        result.map_or_else(|error| error, |()| "Link opened".into()),
                    ));
                });
            }
        }
    }
}

/// Whether a key is one the editor changes the picture or picks a tool with: `P` shows or hides
/// the pointer in it.
fn is_edit_key(name: Option<&KeyName>, ctrl: bool) -> bool {
    match name {
        Some(KeyName::Delete) => !ctrl,
        Some(KeyName::Char(c)) if ctrl => matches!(c, 'z' | 'y' | 'd'),
        Some(KeyName::Char(c)) => matches!(c, '[' | ']' | 'p') || Tool::key(*c, false).is_some(),
        _ => false,
    }
}

#[cfg(test)]
pub(super) mod tests {
    use mdcap_library::annotations::{Crop, Document, Geometry};
    use mdcap_model::geom::Rect as Area;
    use mdshared_text::{Bitmap, image::Image};
    use mdshared_ui::{gfx::Gfx, theme::LIGHT};

    use super::*;
    use crate::recognise::{CardCommand, tests::sample};

    /// A viewer on a stored white capture of this size.
    pub(in crate::ui) fn viewer(
        directory: &crate::annotation::TestDirectory,
        w: i32,
        h: i32,
    ) -> library::Viewer {
        let root = directory.path().join("library");
        let bounds = Area::new(0, 0, w, h);
        let stored = mdcap_library::store(
            &root,
            &mdcap_library::Shot {
                time_ms: 10,
                fields: mdcap_model::names::Fields {
                    year: 2026,
                    month: 12,
                    day: 23,
                    ..Default::default()
                },
                bounds,
                pointer: None,
                displays: "",
                coverage: &[bounds],
                cursor: None,
            },
            &vec![0x00ffffff; (w * h) as usize],
        )
        .unwrap();
        mdcap_library::finish(
            &root,
            &stored,
            Some(bounds),
            "confirmed-key",
            None,
            "gdi",
            &[
                "selection_rounding=none".into(),
                "picture_file=original.png".into(),
            ],
        )
        .unwrap();
        let (image, source): (Image, _) =
            mdcap_library::load_stored_screenshot(&root, &stored).unwrap();
        library::Viewer::new(image, source)
    }

    const W: f32 = 1200.;
    const H: f32 = 700.;

    fn draw(viewer: &library::Viewer) -> Bitmap {
        let mut bitmap = Bitmap::new(W as u32, H as u32);
        let mut gfx = Gfx::new();
        let mut painter = Painter::new(&mut bitmap, &mut gfx, 1.);
        let canvas = library::Viewer::canvas(W, H);
        viewer.draw(&mut painter, &LIGHT, W, H, None);
        viewer.draw_text_card(&mut painter, &LIGHT, canvas, (0., 0.));
        bitmap
    }

    /// Each key that changes the picture ends the mode, so its boxes never lie over another
    /// picture than the one that was read.
    #[test]
    fn a_key_that_changes_the_picture_ends_the_mode() {
        let edits = |c: char, ctrl| is_edit_key(Some(&KeyName::Char(c)), ctrl);
        assert!(edits('p', false) && edits('r', false) && edits('z', true));
        assert!(!edits('p', true) && !edits('c', true) && !edits('t', true));
        assert!(is_edit_key(Some(&KeyName::Delete), false));
        assert!(!is_edit_key(Some(&KeyName::Escape), false) && !is_edit_key(None, false));
    }

    /// Boxes, presses and redactions agree on where a word is, with a crop in the way.
    #[test]
    fn the_mode_is_placed_on_the_cropped_picture() {
        let directory = crate::annotation::TestDirectory::new("text-mode");
        let mut viewer = viewer(&directory, 500, 300);
        viewer.edit.document.crop = Some(Crop {
            x: 150,
            y: 120,
            width: 300,
            height: 100,
        });
        viewer.render().unwrap();
        let canvas = library::Viewer::canvas(W, H);
        let plain = draw(&viewer);
        viewer.text = Some(TextMode::shown(sample(), (300, 100), &viewer.edit.document));
        let shown = draw(&viewer);
        let placed = viewer.placed(canvas);
        let pixel = |bitmap: &Bitmap, x: f32, y: f32| {
            let at = ((placed.y + y) as usize * W as usize + (placed.x + x) as usize) * 4;
            bitmap.pixels[at..at + 3].to_vec()
        };
        // At 100 % the picture's pixels are the window's. "Hello" is at (10, 10).
        assert_eq!((placed.w, placed.h), (300., 100.));
        assert_ne!(pixel(&shown, 15., 15.), pixel(&plain, 15., 15.));
        assert_eq!(pixel(&shown, 150., 90.), pixel(&plain, 150., 90.));
        // A press in the window at that word picks it.
        let at = (placed.x + 15., placed.y + 15.);
        let point = viewer.text_point(canvas, at, false).unwrap();
        assert_eq!(point, [15., 15.]);
        let text = viewer.text.as_mut().unwrap();
        text.press(point, 2., Instant::now());
        assert_eq!(text.selected().as_deref(), Ok("Hello"));
        // The redaction lands on the word in the document, under the crop.
        let origin = viewer.text_origin();
        let covering = viewer
            .text
            .as_ref()
            .unwrap()
            .redactions(&viewer.edit.document, origin)
            .unwrap();
        assert!(viewer.edit.redact_all(&covering.boxes));
        viewer.leave_text();
        viewer.render().unwrap();
        let redacted = draw(&viewer);
        assert_eq!(pixel(&redacted, 20., 45.), [25, 25, 25]);
        assert_eq!(pixel(&redacted, 20., 60.), pixel(&plain, 20., 60.));
        assert!(matches!(
            viewer.edit.document.objects[0].shape,
            Geometry::Redact { from, .. } if from == [158., 158.]
        ));
    }

    /// What Redact all left is marked over the picture until it is covered, and the picture
    /// that is read is shared with the worker, not copied.
    #[test]
    fn the_lines_that_are_left_stay_marked_in_the_editor() {
        use crate::recognise::tests::sample_with_a_gap;
        let directory = crate::annotation::TestDirectory::new("text-left");
        let mut viewer = viewer(&directory, 300, 100);
        assert!(Arc::ptr_eq(viewer.rendered(), &viewer.image));
        let mode = TextMode::shown(sample_with_a_gap(), (300, 100), &Document::default());
        let mut covering = mode.redactions(&viewer.edit.document, [0., 0.]).unwrap();
        assert!(viewer.edit.redact_all(&covering.boxes));
        viewer.render().unwrap();
        let plain = draw(&viewer);
        viewer.leftover = covering.leftover.take();
        let marked = draw(&viewer);
        let placed = viewer.placed(library::Viewer::canvas(W, H));
        let at = ((placed.y + 15.) as usize * W as usize + (placed.x + 55.) as usize) * 4;
        assert_ne!(marked.pixels[at..at + 3], plain.pixels[at..at + 3]);
        let shared = Arc::clone(viewer.rendered());
        let before = shared.rgba.clone();
        assert!(viewer.edit.redact_all(&[([5., 5.], [110., 30.])]));
        viewer.render().unwrap();
        assert!(
            viewer
                .leftover
                .as_ref()
                .unwrap()
                .marks(&viewer.edit.document)
                .is_empty()
        );
        // The share a worker holds is not drawn into.
        assert_eq!(shared.rgba, before);
        assert_ne!(viewer.rendered().rgba, before);
        viewer.abandon_edits();
        assert!(viewer.leftover.is_none());
    }

    #[test]
    fn the_options_row_and_the_card_are_reached_with_the_pointer() {
        let directory = crate::annotation::TestDirectory::new("text-row");
        let mut viewer = viewer(&directory, 300, 100);
        let canvas = library::Viewer::canvas(W, H);
        // Every item of a row, found by pressing across it.
        let hits = |viewer: &library::Viewer, y: f32| {
            let mut found: Vec<Command> = (library::WIDTH as i32..W as i32)
                .filter_map(|x| match viewer.hit(W, H, x as f32, y) {
                    Some(library::Hit::Edit(command)) => Some(command),
                    _ => None,
                })
                .collect();
            found.dedup();
            found
        };
        let tools = mdshared_ui::chrome::TITLE_H + 22.;
        let options = library::TOP + 20.;
        assert!(hits(&viewer, tools).contains(&Command::Recognise));
        assert!(!hits(&viewer, options).contains(&Command::Text(TextCommand::Leave)));
        viewer.text = Some(TextMode::shown(sample(), (300, 100), &Document::default()));
        assert_eq!(
            hits(&viewer, options),
            [
                Command::Text(TextCommand::Copy),
                Command::Text(TextCommand::RedactAll),
                Command::Text(TextCommand::Code(1)),
                Command::Text(TextCommand::Leave),
            ]
        );
        assert!(viewer.text_card(canvas).is_none());
        let point = [220., 40.];
        viewer
            .text
            .as_mut()
            .unwrap()
            .press(point, 2., Instant::now());
        let card = viewer.text_card(canvas).unwrap();
        let (_, open) = card.strip.item(CardCommand::Open).unwrap();
        assert!(card.rect.contains(open.cx(), open.cy()));
        assert!(canvas.contains(card.rect.x, card.rect.y));
        let shown = draw(&viewer);
        if let Some(path) = std::env::var_os("MDCAP_TEXT_MODE_OUT") {
            let mut rgba = shown.pixels.clone();
            for pixel in rgba.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
                pixel[3] = 255;
            }
            let image = Image::new(W as u32, H as u32, rgba).unwrap();
            std::fs::write(path, mdcap_library::png(&image).unwrap()).unwrap();
        }
    }
}
