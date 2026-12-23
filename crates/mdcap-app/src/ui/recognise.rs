//! The text mode in the screenshot editor: its events, its results, and what it does to the
//! picture. The mode itself is [`crate::recognise`], what is shown of it `text.rs`. `Shell::edit`
//! ends it before anything else changes the picture; its own redactions leave it on.

use std::{sync::Arc, time::Instant};

use mdcap_library::annotations::{Document, Geometry, Object};
use mdcap_recognize::Rect as Area;
use mdshared_ui::{
    gfx::Painter,
    host::{Button, Cx, Event, KeyPress},
    keys::KeyName,
    menu::{Item, MarkedItem},
};

use super::{
    Msg, Shell, State,
    commands::{Command as Do, Pick, Place},
    deliver,
    look::Look,
    text::{self, Found, Panel, Spot, Tab, Wanted},
    track_worker,
    viewer::{EditorRects, Hit, Laid, Viewer},
};
use crate::{
    annotation::{Command, Tool},
    recognise::{Read, TextMode, launch},
};

/// The mode with how the user stands on it.
pub(super) struct Reading {
    pub mode: TextMode,
    pub panel: Panel,
    /// The redactions made from the list, as they are in the document. What lies under one is
    /// covered on the picture, so it is not in the text any more either.
    made: Vec<Object>,
}

impl Reading {
    pub fn new(mode: TextMode) -> Self {
        let panel = Panel::new(Found::of(&mode, |_| false));
        Self {
            mode,
            panel,
            made: Vec::new(),
        }
    }

    /// The document without the redactions made here: the one whose picture was read.
    fn read_from(&self, document: &Document) -> Document {
        let mut document = document.clone();
        document
            .objects
            .retain(|object| !self.made.contains(object));
        document
    }

    /// Whether the picture that this document makes is the one that was read, but for the
    /// redactions made here.
    fn follows(&self, document: &Document) -> bool {
        self.mode.reads(&self.read_from(document))
    }

    /// Brings the text and the list in line with the reading and with the redactions made here.
    fn refresh(&mut self, document: &Document) {
        let [x, y] = origin(document);
        let boxes: Vec<Area> = document
            .objects
            .iter()
            .filter(|object| self.made.contains(object))
            .filter_map(covers)
            .map(|b| Area {
                left: b.left - x,
                top: b.top - y,
                right: b.right - x,
                bottom: b.bottom - y,
            })
            .collect();
        if let Some(reader) = self.mode.reader_mut() {
            reader.cover(boxes.clone());
        }
        let found = Found::of(&self.mode, |piece| {
            boxes.iter().any(|b| holds(*b, piece.bounds))
        });
        self.panel.show(found);
    }

    /// The redactions made here that lie over a piece.
    fn over(&self, document: &Document, piece: usize) -> Vec<Object> {
        let Some(piece) = self.panel.found.pieces.get(piece) else {
            return Vec::new();
        };
        let [x, y] = origin(document);
        let b = piece.bounds;
        let there = Area {
            left: b.left + x,
            top: b.top + y,
            right: b.right + x,
            bottom: b.bottom + y,
        };
        let made = self.made.iter();
        made.filter(|object| covers(object).is_some_and(|b| holds(b, there)))
            .cloned()
            .collect()
    }

    /// Chooses a code on the picture: its row in the list.
    fn choose_code(&mut self, code: Option<usize>) {
        self.panel.code = code;
        if let Some(code) = code {
            self.panel.choose(Tab::Codes);
            self.panel.wanted = Some(Wanted::Code(code));
        }
    }
}

/// Where the picture that a document makes starts in it: the crop's corner.
fn origin(document: &Document) -> [f32; 2] {
    document
        .crop
        .map_or([0., 0.], |crop| [crop.x as f32, crop.y as f32])
}

fn covers(object: &Object) -> Option<Area> {
    match object.shape {
        Geometry::Redact { from, to, .. } => Some(Area {
            left: from[0].min(to[0]),
            top: from[1].min(to[1]),
            right: from[0].max(to[0]),
            bottom: from[1].max(to[1]),
        }),
        _ => None,
    }
}

fn holds(outer: Area, inner: Area) -> bool {
    outer.left <= inner.left
        && outer.top <= inner.top
        && outer.right >= inner.right
        && outer.bottom >= inner.bottom
}

/// The rows of the menu over recognised text.
fn text_rows() -> Vec<MarkedItem<Pick>> {
    let row = |spot, label: &str, key: &str, icon| {
        Item::new(Pick::Text(spot), label).hint(key).icon(icon)
    };
    let copy = Do::Copy.face();
    vec![
        row(Spot::CopyText, "Copy text", copy.key, copy.icon).into(),
        row(Spot::SelectAll, "Select all", "Ctrl+A", "").into(),
    ]
}

impl Viewer {
    /// A window point in the pixels of the picture that is shown.
    fn text_point(&self, at: &EditorRects, to: (f32, f32)) -> Option<[f32; 2]> {
        let [x, y] = self.point(at, to, true)?;
        let [left, top] = origin(&self.edit.document);
        Some([x - left, y - top])
    }

    /// Ends the mode. Its reading stops with it.
    pub(super) fn leave_text(&mut self) {
        self.text = None;
        self.edit.reading = false;
    }

    /// Draws what the mode marks on the picture. `lit` is the piece that is pointed at. The
    /// caller has clipped to the stage.
    pub(super) fn draw_text_marks(
        &self,
        p: &mut Painter,
        look: &Look,
        at: &EditorRects,
        lit: Option<usize>,
    ) {
        let (marks, panel) = match (&self.text, &self.leftover) {
            (Some(text), _) => (text.mode.marks(), Some((&text.panel, lit))),
            (None, Some(left)) => (left.marks(&self.edit.document), None),
            (None, None) => return,
        };
        let placed = self.picture(at);
        let scale = placed.w / self.rendered().width as f32;
        text::draw_marks(p, look, &marks, panel, at.stage, |of| {
            (placed.x + of.x * scale, placed.y + of.y * scale)
        });
    }

    /// Esc: lets go of the selected words, or else ends the mode. Whether there was one of them.
    pub(super) fn text_steps_back(&mut self) -> bool {
        let Some(text) = &mut self.text else {
            return false;
        };
        match text.mode.reader_mut() {
            Some(reader) if reader.has_selection() => reader.pick_nothing(),
            _ => self.leave_text(),
        }
        true
    }
}

impl Shell {
    fn reading(&mut self) -> Option<&mut Reading> {
        match &mut self.state {
            State::Screenshot(viewer) => viewer.text.as_mut(),
            _ => None,
        }
    }

    /// Whether the text mode is on.
    pub(super) fn in_text(&self) -> bool {
        matches!(&self.state, State::Screenshot(viewer) if viewer.text.is_some())
    }

    /// Why the open picture could not be read, for its info bar.
    pub(super) fn text_failure(&self) -> Option<String> {
        match &self.state {
            State::Screenshot(viewer) => viewer.text.as_ref()?.mode.failure(),
            _ => None,
        }
    }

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

    /// Reads the open picture, for the first time or again.
    pub(super) fn start_text(&mut self, cx: &Cx<'_, Msg>) {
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
        let mode = TextMode::start(picture, &viewer.edit.document, move || proxy(Msg::TextRead));
        let tab = viewer.text.take().map(|text| text.panel.tab);
        let text = viewer.text.insert(Reading::new(mode));
        text.panel.choose(tab.unwrap_or_default());
    }

    /// A worker has the text, or has none.
    pub(super) fn text_read(&mut self) {
        let State::Screenshot(viewer) = &mut self.state else {
            return;
        };
        let Some(text) = &mut viewer.text else {
            return;
        };
        match text.mode.settle(&viewer.edit.document) {
            None => {}
            Some(Read::Done) => {
                text.refresh(&viewer.edit.document);
                // The sheet shows one thing at a time: why there is nothing comes first.
                if text.mode.failure().is_some() && text.panel.found.codes.is_empty() {
                    text.panel.choose(Tab::Text);
                }
            }
            Some(Read::Changed) => {
                viewer.leave_text();
                viewer.note = "The picture changed while it was read. Try again.".into();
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
    fn copy_text(&mut self, cx: &mut Cx<'_, Msg>, text: Result<String, &'static str>) {
        let text = match text {
            Ok(text) => text,
            Err(why) => return self.say(cx, why),
        };
        let proxy = self.item_sender(cx);
        track_worker(std::thread::spawn(move || {
            let result = deliver::copy_text(&text)
                .map(|()| "Text copied".to_owned())
                .map_err(|error| format!("The text could not be copied: {error}"));
            proxy(Msg::TextNote(result));
        }));
    }

    /// Does what something of the mode is for.
    pub(super) fn text_press(&mut self, cx: &mut Cx<'_, Msg>, spot: Spot) {
        let laid = self.desk.laid.clone();
        let laid = laid.as_ref().and_then(|laid| laid.text.as_ref());
        let Some(text) = self.reading() else {
            return;
        };
        match spot {
            Spot::Language => {
                let at = laid.and_then(|laid| laid.items().into_iter().find(|(s, _)| *s == spot));
                if let Some((_, r)) = at {
                    let found = &text.panel.found;
                    let names = found.languages.iter().enumerate();
                    let rows = names.map(|(i, name)| {
                        Item::new(Pick::Language(i), name.clone()).radio(found.used == Some(i))
                    });
                    let rows = rows.collect();
                    self.show_menu(cx, rows, Place::Over(r), Some(Hit::Text(spot)));
                }
            }
            Spot::SelectAll => text.mode.select_all(),
            Spot::CopyText => {
                let copied = text.mode.copy_item();
                self.copy_text(cx, copied);
            }
            Spot::Close => self.toggle_text(cx),
            Spot::Tab(tab) => text.panel.choose(tab),
            Spot::Piece(piece) => {
                if let Some(tick) = text.panel.ticks.get_mut(piece) {
                    *tick = !*tick;
                }
            }
            Spot::Redact => self.redact_picked(cx),
            Spot::Undo(piece) => self.uncover(cx, piece),
            Spot::CopyCode(code) => {
                if let Some(said) = text.mode.code_text(code) {
                    self.copy_text(cx, Ok(said));
                }
            }
            Spot::OpenCode(code) => {
                let open = laid.and_then(|laid| text.panel.openable(laid, code, Instant::now()));
                let Some(target) = open else {
                    // It has to be read before it is opened.
                    text.panel.wanted = Some(Wanted::Code(code));
                    return self.say(cx, "Look at the link first, then press Open link.");
                };
                let proxy = self.item_sender(cx);
                launch(target, move |result| {
                    proxy(Msg::TextNote(result.map(|()| "Link opened".into())));
                });
                self.say(cx, "Opening the link\u{2026}");
            }
            Spot::Words => {}
        }
        cx.accessibility_changed();
        cx.request_redraw_all();
    }

    /// Reads the picture again in the installed language at this place in the menu.
    pub(super) fn text_language(&mut self, cx: &mut Cx<'_, Msg>, index: usize) {
        if self
            .reading()
            .is_some_and(|text| text.mode.pick_language(index))
        {
            self.start_text(cx);
            cx.accessibility_changed();
            cx.request_redraw_all();
        }
    }

    /// Whether the picture may be changed from the mode now, as `Shell::edit` has it.
    fn may_cover(&self) -> bool {
        let busy =
            self.closing.requested || self.annotation_close.is_some() || self.screenshot_output;
        !busy && self.docked()
    }

    /// Puts a redaction on each ticked piece. The mode stays on, unless there is more to cover
    /// than could be found: that is covered by hand, so the tool for it is ready.
    fn redact_picked(&mut self, cx: &mut Cx<'_, Msg>) {
        if !self.may_cover() {
            return;
        }
        let State::Screenshot(viewer) = &mut self.state else {
            return;
        };
        let Some(text) = &mut viewer.text else {
            return;
        };
        let read = text.read_from(&viewer.edit.document);
        let picked = |piece| text.panel.picked(piece);
        let Some(mut covering) = text.mode.redactions_of(&read, origin(&read), picked) else {
            return;
        };
        viewer.discard_on_close = false;
        viewer.note.clear();
        let before = viewer.edit.document.objects.len();
        let applied = viewer.edit.redact_all(&covering.boxes);
        let _ = viewer.edit.take_error();
        if applied {
            let made = viewer.edit.document.objects.get(before..);
            text.made.extend_from_slice(made.unwrap_or_default());
            text.refresh(&viewer.edit.document);
            if !covering.complete {
                viewer.leave_text();
                viewer.edit.command(Command::Tool(Tool::Redact));
                viewer.leftover = covering.leftover.take();
            }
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

    /// Takes the redaction of a piece away again.
    fn uncover(&mut self, cx: &mut Cx<'_, Msg>, piece: usize) {
        if !self.may_cover() {
            return;
        }
        let State::Screenshot(viewer) = &mut self.state else {
            return;
        };
        let Some(text) = &mut viewer.text else {
            return;
        };
        let over = text.over(&viewer.edit.document, piece);
        if viewer.edit.take_away(&over) {
            viewer.discard_on_close = false;
            text.refresh(&viewer.edit.document);
            self.persist_annotations(cx);
            self.say(cx, "Redaction removed");
        }
    }

    /// The document went a step back or forth. The mode goes on while only its own redactions
    /// came or went.
    pub(super) fn text_follows(&mut self, cx: &mut Cx<'_, Msg>) {
        let State::Screenshot(viewer) = &mut self.state else {
            return;
        };
        let document = &viewer.edit.document;
        let Some(text) = viewer.text.as_mut().filter(|text| text.follows(document)) else {
            return viewer.leave_text();
        };
        let covered = |text: &Reading| text.panel.found.redacted.iter().filter(|c| **c).count();
        let before = covered(text);
        text.refresh(document);
        let now = covered(text);
        // What was said of the redactions before is not so any more.
        if now != before {
            self.say(
                cx,
                match (before.abs_diff(now), now < before) {
                    (1, true) => "Redaction removed",
                    (_, true) => "Redactions removed",
                    _ => "Redacted again",
                },
            );
        }
    }

    /// The keys that are the mode's while it is on. What the keyboard is on in the review is
    /// gone through with the arrows, and the review is scrolled with the page keys.
    pub(super) fn text_key(&mut self, cx: &mut Cx<'_, Msg>, k: &KeyPress) -> bool {
        let ring = match self.ring {
            Some(Hit::Text(spot)) => Some(spot),
            _ => None,
        };
        let plain = !k.mods.ctrl && !k.mods.alt && !k.mods.shift;
        let Some(text) = self.reading().filter(|_| plain) else {
            return false;
        };
        let page = (text.panel.page() - 2. * 18.).max(18.);
        let by = match (&k.name, ring) {
            (Some(KeyName::PageDown), _) => -page,
            (Some(KeyName::PageUp), _) => page,
            (Some(KeyName::Home), Some(_)) => f32::MAX / 4.,
            (Some(KeyName::End), Some(_)) => f32::MIN / 4.,
            (Some(KeyName::Down), Some(Spot::Words)) => -36.,
            (Some(KeyName::Up), Some(Spot::Words)) => 36.,
            (Some(KeyName::Up | KeyName::Down), Some(_)) => {
                self.tab(cx, k.name == Some(KeyName::Up));
                return true;
            }
            _ => return false,
        };
        text.panel.scroll_by(by);
        cx.request_redraw_all();
        true
    }

    /// The menu of the text at a point.
    pub(super) fn text_menu(&mut self, cx: &mut Cx<'_, Msg>, at: (f32, f32)) {
        let has_text = self
            .reading()
            .and_then(|text| text.mode.reader())
            .is_some_and(|reader| reader.has_text());
        if has_text {
            self.show_menu(cx, text_rows(), Place::At(at.0, at.1), None);
        }
    }

    /// Handles an event for the text mode, with the view as it is laid out. Answers whether it is
    /// dealt with. No picture that cannot leave gets into the mode, for one whose redactions are
    /// not known: its text cannot be copied either.
    pub(super) fn text_input(&mut self, cx: &mut Cx<'_, Msg>, event: &Event, laid: &Laid) -> bool {
        let busy =
            self.closing.requested || self.annotation_close.is_some() || self.screenshot_output;
        let at = &laid.at;
        let pointer = self.pointer;
        let State::Screenshot(viewer) = &mut self.state else {
            return false;
        };
        let Some(review) = laid.text.as_ref() else {
            return false;
        };
        if busy || !viewer.can_edit() || viewer.text.is_none() {
            return false;
        }
        // One window pixel in the picture's: the tools' reach is seven of them.
        let unit = viewer.tolerance(at) / 7.;
        let on_picture = |x: f32, y: f32| laid.on_stage(x, y) && !crate::annotation::space_held();
        let point = match event {
            Event::PointerMove { x, y } | Event::Press { x, y, .. } => {
                viewer.text_point(at, (*x, *y))
            }
            _ => None,
        };
        let inside = |x, y| viewer.picture(at).contains(x, y);
        let over_picture = match event {
            Event::PointerMove { x, y } => laid.on_stage(*x, *y) && inside(*x, *y),
            _ => false,
        };
        let Some(text) = &mut viewer.text else {
            return false;
        };
        match event {
            Event::Key(k)
                if k.mods.ctrl
                    && !k.mods.shift
                    && !k.mods.alt
                    && matches!(k.name, Some(KeyName::Char('a' | 'c'))) =>
            {
                if !k.repeat {
                    if k.name == Some(KeyName::Char('a')) {
                        text.mode.select_all();
                        viewer.note.clear();
                    } else {
                        let copied = text.mode.selected();
                        self.copy_text(cx, copied);
                    }
                    cx.accessibility_changed();
                }
                true
            }
            Event::Press {
                x,
                y,
                button: Button::Left,
                ..
            } if review.contains(*x, *y) => {
                if text.panel.press_bar(review, *x, *y) {
                    return true;
                }
                if review.hit(*x, *y) != Some(Spot::Words) {
                    // A button: the view presses it.
                    return false;
                }
                let word = review.word_at(&text.panel.found, *x, *y);
                text.panel.from = word;
                if let Some(reader) = text.mode.reader_mut() {
                    match word {
                        Some(word) => reader.pick(word, word),
                        None => reader.pick_nothing(),
                    }
                }
                self.ring = None;
                self.tip.press(Some(Hit::Text(Spot::Words)));
                true
            }
            // With Space held a press moves the picture, as it does with any tool.
            Event::Press {
                x,
                y,
                button: Button::Left,
                ..
            } if on_picture(*x, *y) => {
                viewer.note.clear();
                if let Some(point) = point {
                    let code = text.mode.press_on(point, 4. * unit);
                    text.choose_code(code);
                }
                self.ring = None;
                true
            }
            Event::Press {
                x,
                y,
                button: Button::Right,
                ..
            } if laid.on_stage(*x, *y) || review.hit(*x, *y) == Some(Spot::Words) => {
                self.text_menu(cx, (*x, *y));
                true
            }
            Event::PointerMove { x, y } => {
                let changed = text.panel.pointer(review, Some((*x, *y)));
                if text.panel.holds_bar() {
                    return true;
                }
                if let Some(from) = text.panel.from {
                    // Past an edge the list comes along.
                    let (top, end) = (review.view.y, review.view.bottom());
                    let past = (*y - end).max(0.) - (top - *y).max(0.);
                    text.panel.scroll_by(-3. * past);
                    let y = y.clamp(top, (end - 1.).max(top));
                    let word = review.word_at(&text.panel.found, *x, y);
                    if let (Some(word), Some(reader)) = (word, text.mode.reader_mut()) {
                        reader.pick(from, word);
                    }
                    return true;
                }
                if let Some(point) = point
                    && text.mode.dragging()
                {
                    text.mode.drag(point, unit);
                    return true;
                }
                let hot = point
                    .filter(|_| over_picture)
                    .and_then(|point| text::piece_at(&text.panel.found, point));
                let lit = std::mem::replace(&mut text.panel.hot, hot) != hot;
                if changed || lit {
                    cx.request_redraw_all();
                }
                false
            }
            Event::PointerLeave => {
                text.panel.hot = None;
                text.panel.pointer(review, None);
                false
            }
            Event::Release {
                button: Button::Left,
                ..
            }
            | Event::PressLost {
                button: Button::Left,
            } => {
                let held = text.panel.release();
                let dragging = text.mode.dragging();
                text.mode.release();
                if held || dragging {
                    cx.accessibility_changed();
                }
                held || dragging
            }
            Event::Wheel { dy, .. } if review.panel.contains(pointer.0, pointer.1) => {
                text.panel.scroll_by(*dy);
                true
            }
            _ => false,
        }
    }

    /// Whether a press on the picture at a window point would pick a word, or choose a code.
    pub(super) fn text_under(&self, laid: &Laid, to: (f32, f32)) -> Option<Under> {
        let State::Screenshot(viewer) = &self.state else {
            return None;
        };
        let reader = viewer.text.as_ref()?.mode.reader()?;
        let [x, y] = viewer.text_point(&laid.at, to)?;
        let point = mdcap_recognize::Point { x, y };
        if reader.code_at(point).is_some() {
            return Some(Under::Code);
        }
        let reach = viewer.tolerance(&laid.at) * 4. / 7.;
        reader.on_word(point, reach).then_some(Under::Word)
    }

    /// Draws the review, with the scrollbar where it stands.
    pub(super) fn draw_review_bar(&self, p: &mut Painter, anim: &mut mdshared_ui::anim::Animator) {
        if let (State::Screenshot(viewer), Some(laid)) = (&self.state, &self.desk.laid)
            && let (Some(text), Some(review)) = (&viewer.text, &laid.text)
        {
            text::draw_bar(p, &self.look, anim, review, &text.panel);
        }
    }

    /// The text mode's scrolling, brought to this frame.
    pub(super) fn frame_text(&mut self, anim: &mut mdshared_ui::anim::Animator, px: f32) {
        if let Some(text) = self.reading() {
            text.panel.frame(anim, px);
        }
    }
}

/// What of the text the pointer is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Under {
    Word,
    Code,
}

/// Draws the review over the card. Called by the editor's drawing.
pub(super) fn draw_review(
    p: &mut Painter,
    look: &Look,
    laid: &text::Laid,
    text: &Reading,
    pose: &text::Pose,
) {
    let reader = text.mode.reader();
    let picked = |line: usize| reader.and_then(|reader| reader.picked(line));
    text::draw(p, look, laid, &text.panel, pose, &picked);
}

#[cfg(test)]
pub(super) mod tests {
    use mdcap_library::annotations::Crop;
    use mdcap_model::geom::Rect as Area;
    use mdshared_text::{Bitmap, image::Image};
    use mdshared_ui::gfx::{Gfx, Rect};
    use std::time::Duration;

    use super::super::{
        bar::Content,
        shell::{View, Words, shell},
        viewer::{self, Foot, Pose, Shown},
    };
    use super::*;
    use crate::recognise::tests::{sample, sample_with_a_gap};

    /// A viewer on a stored white capture of this size.
    pub(in crate::ui) fn viewer(
        directory: &crate::annotation::TestDirectory,
        w: i32,
        h: i32,
    ) -> Viewer {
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
    fn laid_in(viewer: &mut Viewer, w: f32, h: f32) -> Laid {
        let content = Content {
            title: String::new(),
            meta: String::new(),
            state: String::new(),
            parts: Vec::new(),
        };
        let s = shell(w, h, View::Editor, Words::default());
        let mut measure = |_: mdshared_ui::gfx::Face, size: f32, words: &str| {
            words.chars().count() as f32 * size * 0.5
        };
        match &mut viewer.text {
            Some(text) => {
                let panel = Some(&mut text.panel);
                Laid::new(&s, 0., content, None, Foot::Text, panel, &mut measure)
            }
            None => {
                let dock = Some(viewer.edit.dock(true, None));
                Laid::new(&s, 0., content, dock, Foot::Dock, None, &mut measure)
            }
        }
    }

    fn laid(viewer: &mut Viewer) -> Laid {
        laid_in(viewer, W, H)
    }

    fn draw(viewer: &mut Viewer) -> Bitmap {
        let laid = laid(viewer);
        let mut bitmap = Bitmap::new(W as u32, H as u32);
        let mut gfx = Gfx::new();
        let mut painter = Painter::new(&mut bitmap, &mut gfx, 1.);
        let shown = Shown::Capture(viewer);
        viewer::draw(
            &mut painter,
            &Look::new(false),
            &laid,
            &shown,
            &Pose::default(),
        );
        bitmap
    }

    fn reading(
        found: mdcap_recognize::Recognition,
        size: (u32, u32),
        document: &Document,
    ) -> Reading {
        let mut reading = Reading::new(TextMode::shown(found, size, document));
        reading.refresh(document);
        reading
    }

    fn place(laid: &Laid, spot: Spot) -> Option<Rect> {
        let items = laid.text.as_ref()?.items();
        items.into_iter().find(|(s, _)| *s == spot).map(|(_, r)| r)
    }

    fn picked(viewer: &mut Viewer) -> Result<String, &'static str> {
        viewer.text.as_ref().unwrap().mode.selected()
    }

    /// Marks, presses and redactions agree on where a word is, with a crop in the way.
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
        let mut found = sample();
        let sensitive = std::mem::replace(&mut found.sensitive, Ok(Default::default()));
        viewer.text = Some(reading(found, (300, 100), &viewer.edit.document));
        let plain = draw(&mut viewer);
        let mut found = sample();
        found.sensitive = sensitive;
        viewer.text = Some(reading(found, (300, 100), &viewer.edit.document));
        let shown = draw(&mut viewer);
        let at = laid(&mut viewer).at;
        let placed = viewer.picture(&at);
        let pixel = |bitmap: &Bitmap, x: f32, y: f32| {
            let at = ((placed.y + y) as usize * W as usize + (placed.x + x) as usize) * 4;
            bitmap.pixels[at..at + 3].to_vec()
        };
        // At 100 % the picture's pixels are the window's. The address is at (10, 40), and words
        // that are only words have no mark.
        assert_eq!((placed.w, placed.h), (300., 100.));
        assert_ne!(pixel(&shown, 15., 45.), pixel(&plain, 15., 45.));
        assert_eq!(pixel(&shown, 15., 15.), vec![255; 3]);
        // A press in the window at "Hello" picks it.
        let point = viewer
            .text_point(&at, (placed.x + 15., placed.y + 15.))
            .unwrap();
        assert_eq!(point, [15., 15.]);
        let text = viewer.text.as_mut().unwrap();
        assert_eq!(text.mode.press_on(point, 2.), None);
        assert_eq!(picked(&mut viewer).as_deref(), Ok("Hello"));
        // The redaction lands on the address in the document, under the crop.
        let covering = viewer.text.as_ref().unwrap().mode.redactions_of(
            &viewer.edit.document,
            origin(&viewer.edit.document),
            |_| true,
        );
        assert!(viewer.edit.redact_all(&covering.unwrap().boxes));
        viewer.leave_text();
        viewer.render().unwrap();
        let foot = laid(&mut viewer).at;
        let placed = viewer.picture(&foot);
        let redacted = draw(&mut viewer);
        let at = ((placed.y + 45.) as usize * W as usize + (placed.x + 20.) as usize) * 4;
        // The editor's black, as the bitmap holds it: blue first.
        assert_eq!(redacted.pixels[at..at + 3], [0x1A, 0x17, 0x15]);
        assert!(matches!(
            viewer.edit.document.objects[0].shape,
            Geometry::Redact { from, .. } if from == [158., 158.]
        ));
    }

    /// What Redact left is marked over the picture until it is covered, and the picture that is
    /// read is shared with the worker, not copied.
    #[test]
    fn the_lines_that_are_left_stay_marked_in_the_editor() {
        let directory = crate::annotation::TestDirectory::new("text-left");
        let mut viewer = viewer(&directory, 300, 100);
        assert!(Arc::ptr_eq(viewer.rendered(), &viewer.image));
        let mode = TextMode::shown(sample_with_a_gap(), (300, 100), &Document::default());
        let mut covering = mode.redactions(&viewer.edit.document, [0., 0.]).unwrap();
        assert!(viewer.edit.redact_all(&covering.boxes));
        viewer.render().unwrap();
        let plain = draw(&mut viewer);
        viewer.leftover = covering.leftover.take();
        let marked = draw(&mut viewer);
        let foot = laid(&mut viewer).at;
        let placed = viewer.picture(&foot);
        let at = ((placed.y + 15.) as usize * W as usize + (placed.x + 55.) as usize) * 4;
        assert_ne!(marked.pixels[at..at + 3], plain.pixels[at..at + 3]);
        let shared = Arc::clone(viewer.rendered());
        let before = shared.rgba.clone();
        assert!(viewer.edit.redact_all(&[([5., 5.], [110., 30.])]));
        viewer.render().unwrap();
        let left = viewer.leftover.as_ref().unwrap();
        assert!(left.marks(&viewer.edit.document).is_empty());
        // The share a worker holds is not drawn into.
        assert_eq!(shared.rgba, before);
        assert_ne!(viewer.rendered().rgba, before);
        viewer.abandon_edits();
        assert!(viewer.leftover.is_none());
    }

    /// The bar and the review are beside the picture, reached where they are drawn, and the
    /// whole of it is named.
    #[test]
    fn everything_of_the_mode_is_hit_where_it_is() {
        let directory = crate::annotation::TestDirectory::new("text-row");
        let mut viewer = viewer(&directory, 300, 100);
        viewer.text = Some(reading(sample(), (300, 100), &Document::default()));
        for (w, h) in [(1120., 740.), (640., 640.), (560., 360.)] {
            for tab in [Tab::Sensitive, Tab::Codes, Tab::Text] {
                viewer.text.as_mut().unwrap().panel.choose(tab);
                let laid = laid_in(&mut viewer, w, h);
                let review = laid.text.as_ref().unwrap();
                let side = w > 900.;
                assert_eq!((review.side, review.bar.is_some()), (side, side));
                assert_eq!(laid.zoom.is_some(), side);
                assert!(laid.dock.is_none());
                // The stage and the review share the card and nothing overlaps.
                let stage = laid.at.stage;
                assert!(stage.right() <= review.panel.x || stage.bottom() <= review.panel.y);
                let picture = viewer.picture(&laid.at);
                assert!(stage.contains(picture.x, picture.y));
                assert!(picture.bottom() <= stage.bottom());
                assert!(review.bar.is_none_or(|bar| picture.bottom() <= bar.y));
                let panel = &viewer.text.as_ref().unwrap().panel;
                for (spot, r) in review.items() {
                    assert!(!review.name(panel, spot).is_empty());
                    let (x, y) = (r.cx(), r.cy());
                    let seen = !review.scrolls(spot) || review.view.contains(x, y);
                    if seen {
                        assert_eq!(laid.hit(x, y), Some(Hit::Text(spot)), "{w} {spot:?}");
                        assert!(!laid.on_stage(x, y));
                    }
                }
                let has = |spot| place(&laid, spot).is_some();
                assert!(has(Spot::CopyText) && has(Spot::Close));
                assert_eq!(has(Spot::Redact), side || tab == Tab::Sensitive);
                assert_eq!(has(Spot::CopyCode(1)), side || tab == Tab::Codes);
                // Only a link can be opened.
                assert!(!has(Spot::OpenCode(1)));
                assert_eq!(has(Spot::Words), side || tab == Tab::Text);
            }
        }
    }

    /// The review of a card of 760 is a panel; one pixel narrower it is a sheet.
    #[test]
    fn a_narrow_card_has_a_sheet_for_a_panel() {
        let full = |w: f32, h: f32| Rect::new(0., 88., w, h);
        let wide = text::split(full(760., 652.));
        assert!(wide.side && wide.panel.w == 288. && wide.stage.w == 472.);
        let narrow = text::split(full(759., 552.));
        assert!(!narrow.side && narrow.panel.h == 238. && narrow.stage.h == 314.);
        assert_eq!(text::split(full(560., 272.)).panel.h, 180.);
    }

    /// The words of the list are the picture's: a drag through one is the same as through the
    /// other.
    #[test]
    fn the_list_and_the_picture_have_one_selection() {
        let directory = crate::annotation::TestDirectory::new("text-list");
        let mut viewer = viewer(&directory, 300, 100);
        viewer.text = Some(reading(sample(), (300, 100), &Document::default()));
        let laid = laid(&mut viewer);
        let review = laid.text.as_ref().unwrap();
        let r = review.words_rect().unwrap();
        let text = viewer.text.as_mut().unwrap();
        let at = |x: f32, y: f32| review.word_at(&text.panel.found, x, y);
        // "there" is the second word of the first line; the address is the second line.
        let from = at(r.x + 50., r.y + 9.).unwrap();
        // Below the last line is still the last word.
        let to = at(r.x + 10., r.bottom() + 40.).unwrap();
        assert_eq!((from.line, from.word), (0, 1));
        assert_eq!((to.line, to.word), (1, 0));
        text.mode.reader_mut().unwrap().pick(from, to);
        assert_eq!(picked(&mut viewer).as_deref(), Ok("there\na@example.test"));
        // Esc lets go of the words first, then ends the mode.
        assert!(viewer.text_steps_back() && viewer.text.is_some());
        assert!(picked(&mut viewer).is_err());
        assert!(viewer.text_steps_back() && viewer.text.is_none());
        assert!(!viewer.text_steps_back());
    }

    /// A redacted piece is gone from the text too, each can be taken back on its own, and a
    /// step back in the document keeps the mode while only its own redactions change.
    #[test]
    fn a_redaction_from_the_list_covers_the_text_and_can_be_taken_back() {
        let directory = crate::annotation::TestDirectory::new("text-redact");
        let mut viewer = viewer(&directory, 300, 100);
        let mut found = sample();
        if let Ok(report) = &mut found.sensitive {
            report.regions.push(mdcap_recognize::SensitiveRegion {
                kind: mdcap_recognize::SensitiveKind::Phone,
                bounds: crate::recognise::tests::area(10., 10., 50., 22.),
                line: 0,
            });
        }
        viewer.text = Some(reading(found, (300, 100), &Document::default()));
        let redact = |viewer: &mut Viewer| {
            let text = viewer.text.as_mut().unwrap();
            let read = text.read_from(&viewer.edit.document);
            let picked = |i| text.panel.picked(i);
            let covering = text.mode.redactions_of(&read, [0., 0.], picked).unwrap();
            let before = viewer.edit.document.objects.len();
            assert!(viewer.edit.redact_all(&covering.boxes));
            text.made
                .extend_from_slice(&viewer.edit.document.objects[before..]);
            text.refresh(&viewer.edit.document);
        };
        let state = |viewer: &Viewer| {
            let text = viewer.text.as_ref().unwrap();
            (
                text.panel.found.redacted.clone(),
                text.mode.copy_item().unwrap(),
            )
        };
        viewer.text.as_mut().unwrap().panel.ticks[1] = false;
        redact(&mut viewer);
        assert_eq!(
            state(&viewer),
            (vec![true, false], "Hello there\n[redacted]".into())
        );
        // The rest later: what was read still fits the picture.
        viewer.text.as_mut().unwrap().panel.ticks[1] = true;
        redact(&mut viewer);
        assert_eq!(
            state(&viewer),
            (vec![true; 2], "[redacted] there\n[redacted]".into())
        );
        assert!(viewer.text.as_ref().unwrap().follows(&viewer.edit.document));
        assert!(place(&laid(&mut viewer), Spot::Redact).is_none());
        // Undo on the first row.
        assert!(place(&laid(&mut viewer), Spot::Undo(0)).is_some());
        let over = viewer.text.as_ref().unwrap().over(&viewer.edit.document, 0);
        assert!(viewer.edit.take_away(&over));
        let text = viewer.text.as_mut().unwrap();
        text.refresh(&viewer.edit.document);
        assert_eq!(
            state(&viewer),
            (vec![false, true], "[redacted] there\na@example.test".into())
        );
        // One step back brings it on again; another change ends the mode's fit.
        viewer.edit.command(Command::Undo);
        let text = viewer.text.as_mut().unwrap();
        assert!(text.follows(&viewer.edit.document));
        text.refresh(&viewer.edit.document);
        assert_eq!(state(&viewer).0, [true, true]);
        viewer.edit.redact_all(&[([1., 1.], [5., 5.])]);
        assert!(!viewer.text.as_ref().unwrap().follows(&viewer.edit.document));
    }

    /// A link opens only once all of it has stood in view for a moment.
    #[test]
    fn a_link_is_opened_only_after_it_could_be_read() {
        let directory = crate::annotation::TestDirectory::new("text-link");
        let mut viewer = viewer(&directory, 300, 100);
        viewer.text = Some(reading(sample(), (300, 100), &Document::default()));
        let laid = laid(&mut viewer);
        let review = laid.text.as_ref().unwrap();
        assert!(place(&laid, Spot::OpenCode(0)).is_some());
        let now = Instant::now();
        let later = now + Duration::from_secs(1);
        let panel = &viewer.text.as_ref().unwrap().panel;
        assert_eq!(panel.openable(review, 0, now), None);
        let link = panel.openable(review, 0, later);
        assert_eq!(link.as_deref(), Some("https://example.test/a?b=1"));
        // Text has nothing to open.
        assert_eq!(panel.openable(review, 1, later), None);
        // In a window that shows only a part of it, it is not opened either.
        let low = laid_in(&mut viewer, 1200., 260.);
        let panel = &viewer.text.as_ref().unwrap().panel;
        assert_eq!(panel.openable(low.text.as_ref().unwrap(), 0, later), None);
    }

    /// Nothing found and nothing read are said in the review; the mode stays on for both.
    #[test]
    fn a_reading_without_a_result_says_so() {
        use mdcap_recognize::{Direction, Error, Recognition, SensitiveError, Text};
        let nothing = Recognition {
            text: Ok(Text::new(None, Direction::LeftToRight, Vec::new())),
            codes: Ok(Vec::new()),
            sensitive: Ok(Default::default()),
        };
        let found = reading(nothing, (300, 100), &Document::default())
            .panel
            .found;
        assert_eq!(
            (
                found.no_pieces.as_str(),
                found.no_codes.as_str(),
                found.no_text.as_str()
            ),
            ("Nothing looks sensitive", "No codes", "No text found")
        );
        assert_eq!(
            found.summary(),
            "No text found. No codes. Nothing looks sensitive"
        );
        // Windows has no language to read: the codes are there all the same.
        let mut failed = sample();
        failed.text = Err(Error::NoOcrLanguage);
        failed.sensitive = Err(SensitiveError::OcrUnavailable);
        let reading = reading(failed, (300, 100), &Document::default());
        assert!(
            reading
                .mode
                .failure()
                .unwrap()
                .contains("no language installed")
        );
        let found = &reading.panel.found;
        assert_eq!((found.codes.len(), found.no_text.as_str()), (2, "Not read"));
        assert!(found.no_pieces.contains("cannot be found"));
        // A gap in the check is said where the pieces are.
        let gap = super::tests::reading(sample_with_a_gap(), (300, 100), &Document::default());
        assert!(gap.panel.found.caution.contains("without a certain place"));
    }

    /// An invoice as it was read, with places at twice the mockup's 440 by 576.
    fn invoice(link: &str) -> mdcap_recognize::Recognition {
        use mdcap_recognize::*;
        let lines = [
            (70., 46., 92., 15., "Cinder & Rye"),
            (288., 44., 120., 20., "Invoice 2041"),
            (270., 66., 138., 11., "Issued 21 December 2026"),
            (32., 104., 54., 11., "BILLED TO"),
            (32., 124., 80., 12., "Halden Works"),
            (32., 142., 148., 12., "14 Quarry Row, Alder Quay"),
            (32., 202., 376., 12., "Sourdough, large 40 220.00"),
            (32., 236., 376., 12., "Rye loaf 25 112.50"),
            (32., 270., 376., 12., "Seeded rolls, dozen 12 86.40"),
            (32., 304., 376., 12., "Delivery, weekly 4 48.00"),
            (280., 356., 128., 15., "Total \u{20ac} 466.90"),
            (32., 420., 38., 11., "PAY TO"),
            (32., 440., 160., 12., "NL00 EXMP 0123 4567 89"),
            (32., 472., 62., 11., "QUESTIONS"),
            (32., 491., 176., 12., "accounts@cinder-rye.example"),
            (32., 509., 94., 12., "+31 20 555 0142"),
            (
                32.,
                536.,
                226.,
                12.,
                "Thank you. Payment is due within 14 days.",
            ),
        ];
        let made = lines.iter().map(|(x, cy, w, h, text)| {
            let each = w / text.chars().count() as f32;
            let mut at = 0;
            let words = text.split(' ').map(|word| {
                let from = x + at as f32 * each;
                at += word.chars().count() + 1;
                let to = from + word.chars().count() as f32 * each;
                Word {
                    text: word.into(),
                    bounds: Rect {
                        left: from * 2.,
                        top: (cy - h / 2.) * 2.,
                        right: to * 2.,
                        bottom: (cy + h / 2.) * 2.,
                    },
                }
            });
            let words = words.collect();
            TextLine::new((*text).into(), words).unwrap()
        });
        let made: Vec<_> = made.collect();
        let region = |kind, line: usize| SensitiveRegion {
            kind,
            bounds: made[line].bounds().unwrap(),
            line,
        };
        let regions = vec![
            region(SensitiveKind::Iban, 12),
            region(SensitiveKind::Email, 14),
            region(SensitiveKind::Phone, 15),
        ];
        let (x, y, size) = (648., 840., 168.);
        let corner = |dx: f32, dy: f32| Point {
            x: x + dx * size,
            y: y + dy * size,
        };
        let mut text = Text::new(Some("en-US".into()), Direction::LeftToRight, made);
        text.available = vec!["en-US".into(), "tr-TR".into()];
        Recognition {
            text: Ok(text),
            codes: Ok(vec![Code {
                format: CodeFormat::QR_CODE,
                text: link.into(),
                quad: Some([
                    corner(0., 0.),
                    corner(1., 0.),
                    corner(1., 1.),
                    corner(0., 1.),
                ]),
                link: inspect_link(link),
            }]),
            sensitive: Ok(SensitiveReport {
                regions,
                ..Default::default()
            }),
        }
    }

    /// Draws the text mode in every state into PNGs: `MDCAP_SPECIMEN` is the folder for them,
    /// `MDCAP_SAMPLES` one with `invoice-880x1152.rgba`, and `MDCAP_ONLY` picks by name.
    #[test]
    #[ignore = "draws pictures to look at"]
    fn specimen_of_the_text_mode() {
        use mdcap_recognize::{Direction, Error, Recognition, SensitiveError, Text, WordIndex};
        let env = |name| std::env::var(name).unwrap_or_default();
        let (out, samples, only) = (
            env("MDCAP_SPECIMEN"),
            env("MDCAP_SAMPLES"),
            env("MDCAP_ONLY"),
        );
        let directory = crate::annotation::TestDirectory::new("text-specimen");
        let mut viewer = viewer(&directory, 880, 1152);
        let rgba = std::fs::read(format!("{samples}/invoice-880x1152.rgba")).unwrap();
        viewer.image = Arc::new(Image::new(880, 1152, rgba).unwrap());
        let link = "https://pay.cinder-rye.example/i/2041";
        for (state, w, h, dark) in [
            "read", "reading", "redacted", "nothing", "failed", "doubt", "long", "codes", "words",
        ]
        .into_iter()
        .flat_map(|state| {
            let sizes = [(1120., 740.), (1720., 960.), (640., 640.), (560., 360.)];
            sizes.map(|(w, h)| (state, w, h))
        })
        .flat_map(|(state, w, h)| [false, true].map(|dark| (state, w, h, dark)))
        {
            let theme = if dark { "dark" } else { "light" };
            let name = format!("{state}-{w}x{h}-{theme}.png");
            if !name.contains(&only) {
                continue;
            }
            let mut found = invoice(link);
            match state {
                "nothing" => {
                    found = Recognition {
                        text: Ok(Text::new(
                            Some("en-US".into()),
                            Direction::LeftToRight,
                            vec![],
                        )),
                        codes: Ok(Vec::new()),
                        sensitive: Ok(Default::default()),
                    }
                }
                "failed" => {
                    found.text = Err(Error::NoOcrLanguage);
                    found.sensitive = Err(SensitiveError::OcrUnavailable);
                }
                "doubt" => {
                    if let Ok(report) = &mut found.sensitive {
                        report.regions.truncate(2);
                        report.unreconciled_lines = vec![15];
                    }
                }
                "long" => {
                    found = invoice(
                        "https://xn--pypal-4ve.example/session/renew?next=%2Faccount%2Fbilling&token=0123456789abcdef",
                    );
                }
                _ => {}
            }
            viewer.edit = crate::annotation::Session::new(Document::default());
            viewer.render().unwrap();
            let mut read = if state == "reading" {
                let picture = Arc::new(Image::new(1, 1, vec![0; 4]).unwrap());
                Reading::new(TextMode::start(picture, &Document::default(), || {}))
            } else {
                reading(found, (880, 1152), &Document::default())
            };
            if state == "read"
                && let Some(reader) = read.mode.reader_mut()
            {
                let at = |line, word| WordIndex { line, word };
                reader.pick(at(2, 0), at(3, 4));
            }
            match state {
                "codes" | "long" => read.choose_code(Some(0)),
                "words" | "failed" => read.panel.choose(Tab::Text),
                _ => {}
            }
            if state == "redacted" {
                read.panel.ticks[2] = false;
                let picked = |i| read.panel.picked(i);
                let covering = read
                    .mode
                    .redactions_of(&Document::default(), [0., 0.], picked);
                viewer.edit.redact_all(&covering.unwrap().boxes);
                read.made = viewer.edit.document.objects.clone();
                read.refresh(&viewer.edit.document);
                viewer.render().unwrap();
            }
            viewer.text = Some(read);
            let look = Look::new(dark);
            let mut gfx = Gfx::new();
            let mut bitmap = Bitmap::new(w as u32, h as u32);
            let mut p = Painter::new(&mut bitmap, &mut gfx, 1.);
            let s = shell(w, h, View::Editor, Words::measure(&mut p));
            let about = super::super::bar::About {
                title: "Invoice 2041".into(),
                program: "Fennel".into(),
                day: "Today".into(),
                clock: "11:02".into(),
                size: Some((880, 1152)),
            };
            let content = Content {
                title: about.title.clone(),
                meta: about.meta(s.card.w >= 760., &[]),
                state: "Saved".into(),
                parts: vec![
                    Do::Star.part(),
                    Do::Text.part().on(true),
                    Do::DragOut.part().line(),
                    Do::SaveAs.button(mdshared_ui::controls::button::Kind::Secondary, true),
                    Do::Copy.button(mdshared_ui::controls::button::Kind::Secondary, false),
                    Do::More.part(),
                ],
            };
            let mut notices = super::super::Notices::default();
            let failure = viewer.text.as_ref().unwrap().mode.failure();
            let wanted = failure.map(super::super::editor::text_failed).into_iter();
            let area = viewer::stage(&s, Foot::Text);
            notices.place(wanted.collect(), area, 1., |lay| lay(&mut p));
            let lay = |viewer: &mut Viewer, p: &mut Painter| {
                let panel = &mut viewer.text.as_mut().unwrap().panel;
                panel.frame(&mut mdshared_ui::anim::Animator::new(), 1.);
                let content = content.clone();
                Laid::new(
                    &s,
                    notices.room(),
                    content,
                    None,
                    Foot::Text,
                    Some(panel),
                    &mut |f, s, t| p.measure(f, s, t),
                )
            };
            // The second one is where the first scrolled to.
            lay(&mut viewer, &mut p);
            let laid = lay(&mut viewer, &mut p);
            p.fill(Rect::new(0., 0., w, h), look.chrome());
            super::super::shell::draw_card(&mut p, &look, &s);
            if let Some(left) = s.left {
                super::super::shell::draw_library_row(&mut p, &look, left, 214, false);
            }
            let small = viewer.image.scaled_to_fit(160, 160).unwrap();
            let pose = Pose {
                hover: (state == "read").then_some(Hit::Text(Spot::Piece(1))),
                thumbnail: Some(&small),
                progress: (state == "reading")
                    .then_some(super::super::bar::Progress::Running(Some(0.55))),
                ..Default::default()
            };
            viewer::draw(&mut p, &look, &laid, &Shown::Capture(&viewer), &pose);
            notices.draw(&mut p, &look);
            super::super::shell::draw_controls(&mut p, &look, &s, &Default::default());
            bitmap
                .write_png(&std::path::Path::new(&out).join(name))
                .unwrap();
        }
    }
}
