//! The text mode on the overlay: the words of the frozen selection, over it.
//!
//! The picture that is read is the annotation layer's own: the selection frozen from the
//! overlay's record of what each display shows, with the objects drawn so far. A selection on
//! a display whose picture is not known cannot be frozen, and so is never read. The keys come
//! as the overlay's registered hotkeys, so nothing here takes the focus; `Ctrl+A` and `Ctrl+C`
//! mean the text only while the mode is on.

use std::{
    cell::RefCell,
    rc::Rc,
    sync::{
        Arc,
        mpsc::{self, Receiver},
    },
    time::Instant,
};

use mdcap_capture::{Event, Key, Overlay, Wake};

use mdcap_draw::{Draw, Sprite, scene::Screen};
use mdcap_model::geom::{Pt, Rect};
use mdshared_text::image::Image;

use super::{super::ResultBox, Action, Aim, Command, Edit, PreviewCache, Tool};
use crate::recognise::{
    CardAsk, CardCommand, CardView, Finished, Leftover, Overlaid, TextCommand, TextMode, draw_card,
    language_name, launch,
};

/// The labels under which the overlay registers the mode's two keys.
const READ: &str = "Recognise text";
const ALL: &str = "Select text";

pub(super) struct Text {
    mode: TextMode,
    /// The boxes in the layer, kept to repaint only what changes.
    pub(super) overlaid: Option<Overlaid>,
    /// Starting froze the selection. Leaving gives it back while nothing was drawn.
    froze: bool,
    /// The card item a held press started on.
    pressed: Option<CardCommand>,
    /// The shell is being handed a link.
    opening: Option<Receiver<Result<(), String>>>,
    /// What the bar shows, with what it was made from: each paint and pointer move asks for it.
    view: RefCell<Option<(Made, Rc<TextView>)>>,
}

/// All that the bar's words depend on besides the picture: whether it has been read, and whether
/// words are selected.
type Made = (bool, bool);

impl Text {
    fn view(&self) -> Rc<TextView> {
        let reader = self.mode.reader();
        let made = (
            reader.is_some(),
            reader.is_some_and(|reader| reader.has_selection()),
        );
        let mut view = self.view.borrow_mut();
        match &*view {
            Some((from, view)) if *from == made => Rc::clone(view),
            _ => {
                let next = Rc::new(TextView::of(&self.mode));
                *view = Some((made, Rc::clone(&next)));
                next
            }
        }
    }
}

/// The lines Redact all left, and their boxes in the layer.
pub(super) struct Uncovered {
    lines: Leftover,
    overlaid: Overlaid,
}

/// The text mode as its bar shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::shot) struct TextView {
    pub reading: bool,
    /// How many words, and in which language they were read.
    pub about: String,
    pub has_text: bool,
    /// The tooltip of Copy text.
    pub copy: &'static str,
    /// How many places Redact covers, and its tooltip or why it covers none.
    pub sensitive: usize,
    pub redact: String,
    /// The codes that have no place in the picture: their number and what they are.
    pub codes: Vec<(usize, &'static str)>,
    /// The languages the picture can be read as, and which one was used.
    pub languages: Vec<(String, bool)>,
}

impl TextView {
    fn of(mode: &TextMode) -> Self {
        let Some(reader) = mode.reader() else {
            return Self {
                reading: true,
                about: "Reading…".into(),
                ..Self::default()
            };
        };
        let (sensitive, redact) = mode.redact_tip(reader);
        let words = reader
            .copy_all()
            .map_or(0, |text| text.split_whitespace().count());
        let (installed, used) = reader.languages();
        let mut about = match words {
            0 => "No text".to_owned(),
            1 => "1 word".to_owned(),
            n => format!("{n} words"),
        };
        if let Some(tag) = used.filter(|_| words > 0) {
            about = format!("{about} · {}", language_name(tag));
        }
        let codes = reader.codes().iter().enumerate();
        Self {
            reading: false,
            about,
            has_text: reader.has_text(),
            copy: if reader.has_selection() {
                "Copy the selected text · Ctrl+C"
            } else {
                "Copy all the text · Ctrl+A, Ctrl+C"
            },
            sensitive,
            redact,
            codes: codes
                .filter(|(_, code)| code.quad.is_none())
                .filter_map(|(i, _)| Some((i, reader.card(i)?.title)))
                .collect(),
            languages: installed
                .iter()
                .map(|tag| (language_name(tag), used == Some(tag)))
                .collect(),
        }
    }
}

/// What a wake came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::shot) enum Woken {
    Nothing,
    Paint,
    /// A link was opened: the overlay closes, as `Esc` would, and leaves the desktop to it.
    Close,
}

impl Edit {
    /// Text for the clipboard. The shot's worker writes it, once the original is on disk.
    pub(in crate::shot) fn take_clip(&mut self) -> Option<String> {
        self.clip.take()
    }

    /// The worker's answer about that text. Answers whether it was one.
    pub(in crate::shot) fn delivered(&mut self, message: &str) -> bool {
        let ours = message == super::super::TEXT_COPIED || message == super::super::TEXT_NOT_COPIED;
        if ours {
            self.note = Some(message.into());
        }
        ours
    }

    fn start_text(
        &mut self,
        overlay: &Overlay<'_>,
        aim: &mut Aim<'_>,
        coverage: &[Rect],
    ) -> ResultBox<()> {
        let froze = !self.locked();
        if let Err(error) = self.capture(overlay, aim, coverage) {
            self.note = Some(error.to_string());
            return Ok(());
        }
        self.scale = (aim.selection.rect())
            .and_then(|rect| aim.control_display(rect))
            .map_or(1., |display| display.dpi as f32 / 96.);
        self.session.rest();
        self.session.reading = true;
        aim.size.clear();
        aim.hint = None;
        self.note = None;
        self.drop_leftover();
        let picture = self.shown_picture()?;
        let wake = Wake::current();
        self.text = Some(Text {
            mode: TextMode::start(picture, &self.session.document, move || wake.post()),
            overlaid: None,
            froze,
            pressed: None,
            opening: None,
            view: RefCell::default(),
        });
        Ok(())
    }

    /// The frozen selection as the overlay shows it, which is what is read. Freezing can have
    /// laid the pointer into it; then the layer is painted now, or the pointer would vanish from
    /// the screen for as long as the mode is on. Without any object nothing is copied.
    fn shown_picture(&mut self) -> ResultBox<Arc<Image>> {
        if !self.session.document.is_empty() {
            self.render()?;
        }
        let snapshot = self
            .snapshot
            .as_ref()
            .ok_or("There is no frozen selection")?;
        Ok(Arc::clone(self.cache.image().unwrap_or(&snapshot.base)))
    }

    /// Ends the mode and its reading. With `keep` the selection stays frozen for a tool.
    pub(super) fn leave_text(&mut self, keep: bool) {
        let Some(text) = self.text.take() else {
            return;
        };
        self.session.reading = false;
        self.touch(Overlaid::changed(text.overlaid.as_ref(), None));
        if text.froze && !keep && self.session.untouched() {
            // The pointer that `Ctrl+T` laid into the picture goes back to its own tile, so the
            // selection can change under it again.
            self.session.pointer_waits = self.session.pointer_shown();
            self.session.document.objects.clear();
            self.cache = PreviewCache::default();
            self.snapshot = None;
            self.dirty.set(None);
        }
    }

    fn touch(&self, area: Option<Rect>) {
        let old = self.dirty.get();
        self.dirty.set(match (old, area) {
            (Some(a), Some(b)) => Some(a.union(b)),
            (a, b) => a.or(b),
        });
    }

    /// Brings the layer's boxes in line with the selection.
    fn refresh_text(&mut self) {
        if let Some(text) = &mut self.text {
            let next = Overlaid::scaled(&text.mode.marks(), &text.mode.outlines(), self.scale);
            let changed = Overlaid::changed(text.overlaid.as_ref(), Some(&next));
            text.overlaid = Some(next);
            self.touch(changed);
        }
    }

    /// The boxes over the picture: the mode's, or what Redact all left.
    pub(super) fn text_marks(&self) -> Option<&Overlaid> {
        match &self.text {
            Some(text) => text.overlaid.as_ref(),
            None => self.leftover.as_ref().map(|left| &left.overlaid),
        }
    }

    /// Takes the box off each line that a redaction holds now.
    pub(super) fn refresh_leftover(&mut self) {
        if let Some(left) = &mut self.leftover {
            let next = Overlaid::scaled(&left.lines.marks(&self.session.document), &[], self.scale);
            let changed = Overlaid::changed(Some(&left.overlaid), Some(&next));
            left.overlaid = next;
            self.touch(changed);
        }
    }

    fn drop_leftover(&mut self) {
        if let Some(left) = self.leftover.take() {
            self.touch(Overlaid::changed(Some(&left.overlaid), None));
        }
    }

    /// Takes in what a worker finished.
    pub(in crate::shot) fn wake(&mut self) -> Woken {
        let Some(text) = &mut self.text else {
            return Woken::Nothing;
        };
        if let Some(opening) = &text.opening {
            match opening.try_recv() {
                Ok(Ok(())) => {
                    self.leave_text(false);
                    return Woken::Close;
                }
                Ok(Err(reason)) => {
                    text.opening = None;
                    self.note = Some(reason);
                    return Woken::Paint;
                }
                Err(mpsc::TryRecvError::Disconnected) => text.opening = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        match text.mode.poll(&self.session.document) {
            None => Woken::Nothing,
            Some(Finished::Shown(note)) => {
                self.refresh_text();
                self.note = Some(note);
                Woken::Paint
            }
            Some(Finished::Ended(note)) => {
                self.leave_text(false);
                self.note = Some(note);
                Woken::Paint
            }
        }
    }

    /// The card, in the units of the display that has the controls, with that display.
    pub(super) fn text_card(&self, aim: &Aim<'_>) -> Option<(Screen, CardView)> {
        let text = self.text.as_ref()?;
        let rect = aim.selection.rect()?;
        let screen = aim.screen(&aim.control_display(rect)?);
        let on = screen.logical(rect);
        let scale = screen.scale();
        let view = text
            .mode
            .card(screen.work(), |p| (on.x + p.x / scale, on.y + p.y / scale))?;
        Some((screen, view))
    }

    /// The card item at a desktop point, and whether the card is there at all.
    fn text_card_at(&self, aim: &Aim<'_>, at: Pt) -> Option<(CardView, Option<CardCommand>)> {
        let (screen, view) = self.text_card(aim)?;
        let (x, y) = screen.point(at);
        view.rect.contains(x, y).then(|| {
            let item = view.strip.hit(x, y);
            (view, item)
        })
    }

    /// Whether a press at a point is the card's, which lies over the controls.
    pub(in crate::shot) fn on_card(&self, aim: &Aim<'_>, at: Pt) -> bool {
        self.text_card_at(aim, at).is_some()
    }

    /// What the text bar says and offers while the mode is on.
    pub(in crate::shot) fn text_view(&self) -> Option<Rc<TextView>> {
        Some(self.text.as_ref()?.view())
    }

    pub(in crate::shot) fn text_card_sprite(
        &self,
        draw: &mut Draw,
        aim: &Aim<'_>,
    ) -> Option<Rc<Sprite>> {
        let (screen, view) = self.text_card(aim)?;
        let hover = self
            .text_card_at(aim, aim.pointer)
            .and_then(|(_, item)| item);
        let model = (view.rect, &view.rows, &view.host, &view.warnings, hover);
        draw.panel(&screen, "card", view.rect, &model, |p, pal| {
            draw_card(p, pal, &view, hover);
        })
    }

    /// Handles an event for the mode. Outer `Some` means it is dealt with. `rect` is the
    /// selection.
    pub(super) fn text_event(
        &mut self,
        event: Event,
        overlay: &Overlay<'_>,
        aim: &mut Aim<'_>,
        coverage: &[Rect],
        rect: Rect,
    ) -> ResultBox<Option<Option<Action>>> {
        if matches!(event, Event::Down(..)) && !self.locked() {
            self.note = None;
        }
        if matches!(event, Event::Key(Key::Unavailable(READ))) {
            if !self.session.active() {
                self.text_command(Command::Recognise, overlay, aim, coverage)?;
            }
            return Ok(Some(None));
        }
        let Some(text) = &mut self.text else {
            return Ok(None);
        };
        let point = |at: Pt| {
            [
                (at.x - rect.x).clamp(0, rect.w) as f32,
                (at.y - rect.y).clamp(0, rect.h) as f32,
            ]
        };
        let unit = aim
            .displays
            .iter()
            .find(|display| display.rect.contains(aim.pointer))
            .map_or(1., |display| display.dpi as f32 / 96.);
        let now = Instant::now();
        match event {
            Event::Key(Key::Unavailable(ALL)) => {
                text.mode.select_all();
                self.note = None;
                self.refresh_text();
            }
            Event::Key(Key::Copy) => {
                let copied = text.mode.selected();
                self.copy_text(copied);
            }
            Event::Key(Key::Escape) | Event::Right => {
                if !text.mode.close_card() {
                    self.note = None;
                    self.leave_text(false);
                }
            }
            Event::Down(at, _) => {
                text.pressed = None;
                if let Some((_, item)) = self.text_card_at(aim, at) {
                    if let Some(text) = &mut self.text {
                        text.pressed = item;
                    }
                } else if rect.contains(at) {
                    self.note = None;
                    if let Some(text) = &mut self.text {
                        text.mode.press(point(at), 4. * unit, now);
                    }
                    self.refresh_text();
                } else if let Some(text) = &mut self.text {
                    text.mode.close_card();
                }
            }
            Event::Move(at, _, true) if text.mode.dragging() => {
                let changed = text.mode.drag(point(at), unit);
                aim.pointer = at;
                if changed {
                    self.refresh_text();
                }
            }
            Event::Up(at, _) if text.mode.dragging() => {
                text.mode.release();
                aim.pointer = at;
            }
            Event::Up(at, _) if text.pressed.is_some() => {
                let pressed = text.pressed.take();
                aim.pointer = at;
                if let Some((view, item)) = self.text_card_at(aim, at)
                    && item == pressed
                    && let Some(command) = item
                {
                    self.press_card(&view, command, now);
                }
            }
            _ => return Ok(None),
        }
        Ok(Some(None))
    }

    fn press_card(&mut self, view: &CardView, command: CardCommand, now: Instant) {
        let Some(text) = &mut self.text else {
            return;
        };
        if text.opening.is_some() {
            return;
        }
        match text.mode.card_press(view, command, now) {
            CardAsk::Nothing => {}
            CardAsk::Refused(why) => self.note = Some(why.into()),
            CardAsk::Copy(value) => self.copy_text(Ok(value)),
            CardAsk::Open(target) => {
                let (send, opening) = mpsc::channel();
                let wake = Wake::current();
                text.opening = Some(opening);
                self.note = Some("Opening the link…".into());
                launch(target, move |result| {
                    let _ = send.send(result);
                    wake.post();
                });
            }
        }
    }

    fn copy_text(&mut self, text: Result<String, &'static str>) {
        match text {
            Ok(text) => {
                self.note = None;
                self.clip = Some(text);
            }
            Err(why) => self.note = Some(why.into()),
        }
    }

    /// Puts a redaction on each marked item, and ends the mode.
    fn redact_text(&mut self) -> ResultBox<()> {
        let Some(mut covering) = self
            .text
            .as_ref()
            .and_then(|text| text.mode.redactions(&self.session.document, [0., 0.]))
        else {
            return Ok(());
        };
        let applied = self.session.redact_all(&covering.boxes);
        self.leave_text(true);
        if applied {
            // What is left over is covered by hand, so the tool for it is ready.
            self.session.command(Command::Tool(if covering.complete {
                Tool::Select
            } else {
                Tool::Redact
            }));
            self.leftover = covering.leftover.take().map(|lines| Uncovered {
                lines,
                overlaid: Overlaid::new(&[], &[]),
            });
        }
        self.render()?;
        self.note = Some(covering.told(applied));
        Ok(())
    }

    /// Acts on a command of the mode, or ends the mode for any other. Answers whether the
    /// command was dealt with.
    pub(super) fn text_command(
        &mut self,
        command: Command,
        overlay: &Overlay<'_>,
        aim: &mut Aim<'_>,
        coverage: &[Rect],
    ) -> ResultBox<bool> {
        match (command, &mut self.text) {
            (Command::Recognise, None) => self.start_text(overlay, aim, coverage)?,
            (Command::Recognise | Command::Text(TextCommand::Leave), Some(_)) => {
                self.note = None;
                self.leave_text(false);
            }
            (Command::Text(TextCommand::Copy), Some(text)) => {
                let copied = text.mode.copy_item();
                self.copy_text(copied);
            }
            (Command::Text(TextCommand::Language(index)), Some(text)) => {
                if text.mode.pick_language(index) {
                    let froze = text.froze;
                    self.leave_text(true);
                    self.start_text(overlay, aim, coverage)?;
                    if let Some(text) = &mut self.text {
                        text.froze = froze;
                    }
                }
            }
            (Command::Text(TextCommand::Code(code)), Some(text)) => {
                text.mode.show_code(code, Instant::now());
            }
            (Command::Text(TextCommand::RedactAll), Some(_)) => self.redact_text()?,
            (Command::Text(_), None) => {}
            _ => {
                self.leave_text(true);
                return Ok(false);
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
impl Edit {
    /// The mode on what was found, with the first code's card open and a drag made.
    pub(super) fn read_as(
        &mut self,
        found: mdcap_recognize::Recognition,
        drag: Option<([f32; 2], [f32; 2])>,
    ) {
        let base = &self.snapshot.as_ref().unwrap().base;
        let mut mode = TextMode::shown(found, (base.width, base.height), &self.session.document);
        let now = Instant::now();
        if let Some((from, to)) = drag {
            mode.press(from, 4., now);
            mode.drag(to, 1.);
            mode.release();
            mode.show_code(0, now);
        }
        self.session.reading = true;
        self.text = Some(Text {
            mode,
            overlaid: None,
            froze: true,
            pressed: None,
            opening: None,
            view: RefCell::default(),
        });
        self.refresh_text();
    }
}

#[cfg(test)]
#[path = "recognise_tests.rs"]
mod tests;
