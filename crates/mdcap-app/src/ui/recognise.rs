//! The text mode in the screenshot editor: its events, its results, and where it stands on
//! the stage. The mode itself is [`crate::recognise`]; its options are the dock while it is on
//! (`annotation::text_dock`), and `Shell::edit` ends it before anything changes the picture.

use std::{sync::Arc, time::Instant};

use mdshared_ui::{
    gfx::Painter,
    host::{Button, Cx, Event},
    keys::KeyName,
};

use super::{
    Msg, Shell, State, deliver,
    look::Look,
    parts, track_worker,
    viewer::{EditorRects, Laid, Viewer},
};
use crate::{
    annotation::{Command, Tool},
    recognise::{
        CardAsk, CardView, Finished, TextCommand, TextMode, draw_card, draw_marks, launch,
    },
};

impl Viewer {
    /// Where the picture that is shown starts in the document: the crop's corner.
    fn text_origin(&self) -> [f32; 2] {
        self.edit
            .document
            .crop
            .map_or([0., 0.], |crop| [crop.x as f32, crop.y as f32])
    }

    /// A window point in the pixels of the picture that is shown.
    fn text_point(&self, at: &EditorRects, to: (f32, f32)) -> Option<[f32; 2]> {
        let [x, y] = self.point(at, to, true)?;
        let [left, top] = self.text_origin();
        Some([x - left, y - top])
    }

    fn text_card(&self, at: &EditorRects) -> Option<CardView> {
        let placed = self.picture(at);
        let scale = placed.w / self.rendered().width as f32;
        self.text.as_ref()?.card(at.room, |p| {
            (placed.x + p.x * scale, placed.y + p.y * scale)
        })
    }

    /// Ends the mode. Its reading stops with it.
    pub(super) fn leave_text(&mut self) {
        self.text = None;
        self.edit.reading = false;
    }

    /// Draws the mode's boxes over the picture. The caller has clipped to the stage.
    pub(super) fn draw_text_marks(&self, p: &mut Painter, at: &EditorRects) {
        let (marks, outlines) = match (&self.text, &self.leftover) {
            (Some(text), _) => (text.marks(), text.outlines()),
            (None, Some(left)) => (left.marks(&self.edit.document), Vec::new()),
            (None, None) => return,
        };
        let placed = self.picture(at);
        let scale = placed.w / self.rendered().width as f32;
        draw_marks(p, &marks, &outlines, |of| {
            (placed.x + of.x * scale, placed.y + of.y * scale)
        });
    }

    /// Esc: closes the card, or else ends the mode. Whether there was one of them.
    pub(super) fn text_steps_back(&mut self) -> bool {
        let Some(text) = &mut self.text else {
            return false;
        };
        if !text.close_card() {
            self.leave_text();
        }
        true
    }

    /// Draws the card of a code, over everything of the editor.
    pub(super) fn draw_text_card(
        &self,
        p: &mut Painter,
        look: &Look,
        at: &EditorRects,
        pointer: (f32, f32),
    ) {
        if let Some(view) = self.text_card(at) {
            parts::floating(p, look, view.rect, 8.);
            draw_card(p, &look.pal, &view, view.strip.hit(pointer.0, pointer.1));
        }
    }
}

impl Shell {
    /// The Text button and `Ctrl+T`: reads the picture as it is shown, or ends the mode.
    pub(super) fn toggle_text(&mut self, cx: &mut Cx<'_, Msg>) {
        let State::Screenshot(viewer) = &mut self.state else {
            return;
        };
        if viewer.text.is_some() {
            viewer.leave_text();
        } else if !viewer.edit.active() {
            self.start_text(cx);
        }
        cx.accessibility_changed();
        cx.request_redraw_all();
    }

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
    pub(super) fn text_read(&mut self, cx: &mut Cx<'_, Msg>) {
        let State::Screenshot(viewer) = &mut self.state else {
            return;
        };
        let Some(text) = &mut viewer.text else {
            return;
        };
        match text.poll(&viewer.edit.document) {
            None => {}
            Some(Finished::Shown(note)) => self.say(cx, note),
            Some(Finished::Ended(note)) => {
                viewer.leave_text();
                viewer.note = note;
            }
        }
    }

    /// What came of copying text or opening a link.
    pub(super) fn text_note(&mut self, cx: &mut Cx<'_, Msg>, result: Result<String, String>) {
        match result {
            Ok(done) => self.say(cx, done),
            Err(why) => {
                if let State::Screenshot(viewer) = &mut self.state {
                    viewer.note = why;
                }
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
            let result = deliver::copy_text(&text)
                .map(|()| "Text copied".to_owned())
                .map_err(|error| format!("The text could not be copied: {error}"));
            proxy(Msg::TextNote(result));
        }));
    }

    pub(super) fn text_command(&mut self, cx: &mut Cx<'_, Msg>, command: TextCommand) {
        let State::Screenshot(viewer) = &mut self.state else {
            return;
        };
        let origin = viewer.text_origin();
        let Some(text) = &mut viewer.text else {
            return;
        };
        match command {
            TextCommand::Leave => viewer.leave_text(),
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
                let told = covering.told(applied);
                self.persist_annotations(cx);
                // What is not covered stays said until the next edit.
                if applied && covering.complete {
                    self.say(cx, told);
                } else if let State::Screenshot(viewer) = &mut self.state {
                    viewer.note = told;
                }
            }
        }
        cx.accessibility_changed();
        cx.request_redraw_all();
    }

    /// Handles an event for the text mode, with the view as it is laid out. Answers whether it is
    /// dealt with. Its commands come through `Shell::edit`, which lets no picture that cannot
    /// leave the tool, for one whose redactions are not known, into the mode: its text cannot be
    /// copied either.
    pub(super) fn text_input(&mut self, cx: &mut Cx<'_, Msg>, event: &Event, laid: &Laid) -> bool {
        let busy = self.closing.requested || self.annotation_close || self.screenshot_output;
        let at = &laid.at;
        let State::Screenshot(viewer) = &mut self.state else {
            return false;
        };
        if busy || !viewer.can_edit() || viewer.text.is_none() {
            return false;
        }
        // One window pixel in the picture's: the tools' reach is seven of them.
        let unit = viewer.tolerance(at) / 7.;
        match event {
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
            // With Space held a press moves the picture, as it does with any tool.
            Event::Press {
                x,
                y,
                button: Button::Left,
                ..
            } if laid.on_stage(*x, *y) && !crate::annotation::space_held() => {
                let card = viewer
                    .text_card(at)
                    .filter(|card| card.rect.contains(*x, *y));
                if let Some(card) = card {
                    if let Some(command) = card.strip.hit(*x, *y) {
                        self.press_card(cx, &card, command);
                    }
                    return true;
                }
                let point = viewer.text_point(at, (*x, *y));
                viewer.note.clear();
                if let (Some(text), Some(point)) = (&mut viewer.text, point) {
                    text.press(point, 4. * unit, Instant::now());
                }
                true
            }
            Event::PointerMove { x, y } => {
                let point = viewer.text_point(at, (*x, *y));
                if let (Some(text), Some(point)) = (&mut viewer.text, point)
                    && text.dragging()
                {
                    text.drag(point, unit);
                    return true;
                }
                // The card's buttons light up under the pointer.
                if viewer.text_card(at).is_some() {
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
                let proxy = self.item_sender(cx);
                launch(target, move |result| {
                    proxy(Msg::TextNote(result.map(|()| "Link opened".into())));
                });
                self.say(cx, "Opening the link…");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use mdcap_library::annotations::{Crop, Document, Geometry};
    use mdcap_model::geom::Rect as Area;
    use mdshared_text::{Bitmap, image::Image};
    use mdshared_ui::gfx::Gfx;

    use super::super::{
        bar::Content,
        shell::{View, Words, shell},
        viewer::{self, Hit, Pose, Shown},
    };
    use super::*;
    use crate::annotation::{DockKey, text_dock};
    use crate::recognise::{CardCommand, tests::sample};

    /// A viewer on a stored white capture of this size.
    fn viewer(directory: &crate::annotation::TestDirectory, w: i32, h: i32) -> Viewer {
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
        Viewer::new(image, source)
    }

    const W: f32 = 1200.;
    const H: f32 = 700.;

    /// The editor as the window lays it out for this viewer.
    fn laid(viewer: &Viewer) -> Laid {
        let content = Content {
            title: String::new(),
            meta: String::new(),
            state: String::new(),
            parts: Vec::new(),
        };
        let dock = match &viewer.text {
            Some(text) => text_dock(text, None),
            None => viewer.edit.dock(true, None),
        };
        let s = shell(W, H, View::Editor, Words::default());
        Laid::new(&s, 0., content, Some(dock), true, &mut |_, size, words| {
            words.chars().count() as f32 * size * 0.5
        })
    }

    fn draw(viewer: &Viewer) -> Bitmap {
        let mut bitmap = Bitmap::new(W as u32, H as u32);
        let mut gfx = Gfx::new();
        let mut painter = Painter::new(&mut bitmap, &mut gfx, 1.);
        let (look, laid) = (Look::new(false), laid(viewer));
        let shown = Shown::Capture(viewer);
        viewer::draw(&mut painter, &look, &laid, &shown, &Pose::default());
        viewer.draw_text_card(&mut painter, &look, &laid.at, (0., 0.));
        bitmap
    }

    /// The commands on the dock, in order.
    fn offered(viewer: &Viewer) -> Vec<Command> {
        let items = laid(viewer).items().into_iter();
        items
            .filter_map(|(hit, _, r)| {
                assert_eq!(laid(viewer).hit(r.cx(), r.cy()), Some(hit));
                match hit {
                    Hit::Dock(DockKey::Do(command)) => Some(command),
                    _ => None,
                }
            })
            .collect()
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
        let at = laid(&viewer).at;
        let plain = draw(&viewer);
        viewer.text = Some(TextMode::shown(sample(), (300, 100), &viewer.edit.document));
        let shown = draw(&viewer);
        let placed = viewer.picture(&at);
        let pixel = |bitmap: &Bitmap, x: f32, y: f32| {
            let at = ((placed.y + y) as usize * W as usize + (placed.x + x) as usize) * 4;
            bitmap.pixels[at..at + 3].to_vec()
        };
        // At 100 % the picture's pixels are the window's. The address is at (10, 40), and
        // "Hello", which has nothing on it, at (10, 10).
        assert_eq!((placed.w, placed.h), (300., 100.));
        assert_ne!(pixel(&shown, 15., 45.), pixel(&plain, 15., 45.));
        assert_eq!(pixel(&shown, 15., 15.), pixel(&plain, 15., 15.));
        assert_eq!(pixel(&shown, 150., 90.), pixel(&plain, 150., 90.));
        // A press in the window at that word picks it.
        let press = (placed.x + 15., placed.y + 15.);
        let point = viewer.text_point(&at, press).unwrap();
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
        // The editor's black, as the bitmap holds it: blue first.
        assert_eq!(pixel(&redacted, 20., 45.), [0x1A, 0x17, 0x15]);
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
        let placed = viewer.picture(&laid(&viewer).at);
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
    fn the_dock_and_the_card_are_reached_with_the_pointer() {
        let directory = crate::annotation::TestDirectory::new("text-row");
        let mut viewer = viewer(&directory, 300, 100);
        assert!(offered(&viewer).contains(&Command::Tool(Tool::Arrow)));
        viewer.text = Some(TextMode::shown(sample(), (300, 100), &Document::default()));
        assert_eq!(
            offered(&viewer),
            [
                Command::Text(TextCommand::Copy),
                Command::Text(TextCommand::RedactAll),
                Command::Text(TextCommand::Code(1)),
                Command::Text(TextCommand::Leave),
            ]
        );
        let at = laid(&viewer).at;
        assert!(viewer.text_card(&at).is_none());
        let point = [220., 40.];
        viewer
            .text
            .as_mut()
            .unwrap()
            .press(point, 2., Instant::now());
        let card = viewer.text_card(&at).unwrap();
        let (_, open) = card.strip.item(CardCommand::Open).unwrap();
        assert!(card.rect.contains(open.cx(), open.cy()));
        assert!(at.room.contains(card.rect.x, card.rect.y));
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
        // Esc closes the card first, then the mode.
        assert!(viewer.text_steps_back() && viewer.text.is_some());
        assert!(viewer.text_steps_back() && viewer.text.is_none());
        assert!(!viewer.text_steps_back());
    }
}
