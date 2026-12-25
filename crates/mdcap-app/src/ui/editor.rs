//! The screenshot editor: what it shows of the open capture, its input, its saves and its
//! deliveries.

use super::*;
use super::{
    bar::{About, Content, Progress, today},
    commands::{Can, Command, Place},
    look::*,
    viewer::{Foot, Hit, Laid, Pose, Shown},
};
use crate::annotation::{Command as Edit, DockKey, Tool};
use mdcap_library::{Output, ViewOnly};
use mdshared_ui::{
    colour_picker::{self, Picker},
    cursor::Cursor,
    flyout::Flyout,
    host::WHEEL_LINE,
    slider,
    tooltip::Over,
};
use std::rc::Rc;

/// What of the editor is open or laid out now, beside the capture itself.
#[derive(Default)]
pub(super) struct Desk {
    /// The view as it is drawn and hit. `None` while another view is open.
    pub laid: Option<Rc<Laid>>,
    /// The dock's options have their flyout open.
    pub flyout: bool,
    /// In a window too low for the options' row, a second press on the tool shows it.
    pub options: bool,
    pub picker: Option<Colours>,
    /// The Details card is open.
    pub details: bool,
}

/// The colour picker behind the options' "+".
pub(super) struct Colours {
    picker: Picker,
    place: Flyout,
    cache: colour_picker::Cache,
}

impl Colours {
    fn layout(&self) -> colour_picker::Layout {
        colour_picker::Layout::new(self.place.content_rect())
    }
}

/// How far the pointer goes with a button held before it is a drag.
const DRAG_FROM: f32 = 4.;

/// The words of a view-only capture's info bar and the button that helps, if one does.
/// `unreadable` says that the annotation file itself could not be verified; `copy` that the
/// capture's copy in the user's folder is there.
pub(super) fn view_only_words(
    output: Output,
    unreadable: bool,
    copy: bool,
) -> Option<(String, Option<Act>)> {
    let Output::ViewOnly(reason) = output else {
        return unreadable.then(|| {
            let words = "Its annotations can\u{2019}t be verified.";
            (words.into(), Some(Act::Repair))
        });
    };
    Some(match reason {
        ViewOnly::Unused => (
            "The selection was never finished, so this is the whole screen. It can\u{2019}t be \
             copied, saved or annotated."
                .into(),
            None,
        ),
        ViewOnly::UnverifiedOrigin | ViewOnly::UnverifiedCorners => {
            let mut words = String::from(
                "Taken by an older mdcap, so it can\u{2019}t be copied, saved or annotated.",
            );
            if copy {
                words.push_str(" The copy in your folder is fine.");
            }
            (words, copy.then_some(Act::ShowCopy))
        }
        ViewOnly::OutlineDamaged => (
            "Its freeform outline can\u{2019}t be read, so the whole rectangle round it is \
             shown. It can\u{2019}t be copied, saved or annotated."
                .into(),
            None,
        ),
        ViewOnly::JournalDamaged | ViewOnly::AnnotationDamaged => (
            "Its record in the library is damaged.".into(),
            Some(Act::Repair),
        ),
    })
}

/// The info bar of a picture whose text could not be read.
pub(super) fn text_failed(why: String) -> Notice {
    let title = "Could not read this capture";
    Notice::new(Topic::Text, Severity::Error, title, why).act(Act::ReadAgain)
}

/// A failed delivery's words as an info bar's title and text.
pub(super) fn delivery_words(error: &str) -> (&'static str, &str) {
    for (lead, title) in [
        ("Copy failed: ", "Not copied"),
        ("Not deleted: ", "Not deleted"),
        ("Not pinned: ", "Not pinned"),
        ("Save failed for ", "Not saved"),
    ] {
        if let Some(rest) = error.strip_prefix(lead) {
            return (title, rest);
        }
    }
    ("", error)
}

/// Run a Copy or Save As job, turning a panic into its failure. The window always gets a
/// result, so its output state cannot stay busy for good.
pub(super) fn guarded_output(
    what: &str,
    f: impl FnOnce() -> (Result<String, String>, bool),
) -> (Result<String, String>, bool) {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .unwrap_or_else(|_| (Err(format!("{what} failed unexpectedly")), false))
}

impl Shell {
    pub(super) fn record_screenshot_output(&mut self, result: &Result<String, String>) {
        self.screenshot_output = false;
        self.output_error = result.as_ref().err().cloned();
    }

    pub(super) fn flush_annotations(&mut self, cx: &mut Cx<'_, Msg>) -> bool {
        if let State::Screenshot(viewer) = &mut self.state {
            let cancelled = viewer.edit.active();
            viewer.edit.cancel();
            // A conflicting save is not repeated: it cannot succeed.
            if !viewer.conflicted() && (cancelled || viewer.saved != viewer.edit.document) {
                self.persist_annotations(cx);
            }
        }
        !matches!(&self.state, State::Screenshot(viewer) if viewer.dirty())
    }

    pub(super) fn persist_annotations(&mut self, cx: &mut Cx<'_, Msg>) {
        let State::Screenshot(viewer) = &mut self.state else {
            return;
        };
        if let Some(error) = viewer.edit.take_error() {
            viewer.note = error;
        }
        if let Err(error) = viewer.render() {
            viewer.note = error.to_string();
            cx.request_redraw_all();
            return;
        }
        cx.request_redraw_all();
        self.start_annotation_save(cx);
    }

    pub(super) fn start_annotation_save(&mut self, cx: &mut Cx<'_, Msg>) {
        let State::Screenshot(viewer) = &mut self.state else {
            return;
        };
        if !viewer.may_save() {
            return;
        }
        let Ok(root) = self.root.as_ref().cloned() else {
            return;
        };
        let source = viewer.source.clone();
        let previous = viewer.saved.clone();
        let next = viewer.edit.document.clone();
        viewer.saving = true;
        let proxy = self.item_sender(cx);
        track_worker(std::thread::spawn(move || {
            let result = mdcap_library::annotations::save(&root, &source, &previous, &next);
            log_annotation_save(&root, &source, &result);
            let result = result
                .map(|_| ())
                .map_err(|e| (mdcap_library::annotations::is_conflict(&e), why(&e)));
            proxy(Msg::AnnotationsSaved(next, result));
        }));
    }

    /// Whether the open screenshot can be drawn on.
    pub(super) fn docked(&self) -> bool {
        matches!(&self.state, State::Screenshot(viewer) if viewer.can_edit())
    }

    /// What stands at the stage's foot now.
    pub(super) fn foot(&self) -> Foot {
        match &self.state {
            State::Screenshot(viewer) if viewer.can_edit() && viewer.text.is_some() => Foot::Text,
            State::Screenshot(viewer) if viewer.can_edit() => Foot::Dock,
            // An opening capture keeps the room of the dock it is about to get.
            State::Loading { .. } => Foot::Dock,
            _ => Foot::Bare,
        }
    }

    /// Lays the editor out for what it shows now, on the shell `s` of the window. Called after
    /// everything that happens and before every frame, so what is hit is what is drawn. `px` is
    /// a device pixel in logical px.
    pub(super) fn lay_editor(
        &mut self,
        s: &ShellRects,
        px: f32,
        measure: &mut dyn FnMut(Face, f32, &str) -> f32,
    ) {
        if self.view() != View::Editor {
            self.desk = Desk::default();
            return;
        }
        if let State::Screenshot(viewer) = &mut self.state {
            viewer.set_px(px);
        }
        let tall = s.card.bottom() >= shell::TALL;
        let open = if self.desk.flyout {
            Some(DockKey::MoreOptions)
        } else if self.desk.picker.is_some() {
            Some(DockKey::Custom)
        } else {
            let from = self.menu.as_ref().and_then(|menu| menu.from);
            (from == Some(Hit::Dock(DockKey::MoreTools))).then_some(DockKey::MoreTools)
        };
        let foot = self.foot();
        let content = self.bar_content(s);
        let room = self.notices.room();
        let (spec, text) = match &mut self.state {
            State::Screenshot(viewer) if viewer.can_edit() => match &mut viewer.text {
                Some(text) => (None, Some(&mut text.panel)),
                None => (
                    Some(viewer.edit.dock(tall || self.desk.options, open)),
                    None,
                ),
            },
            _ => (None, None),
        };
        let mut laid = Laid::new(s, room, content, spec, foot, text, measure);
        if !matches!(self.state, State::Screenshot(_)) {
            laid.zoom = None;
        }
        // Everything fits again: there is nothing behind the "…" cell to show.
        self.desk.flyout &= laid.dock.as_ref().is_some_and(|d| d.flyout().is_some());
        if laid.dock.is_none() {
            self.desk.picker = None;
        }
        self.desk.laid = Some(Rc::new(laid));
    }

    /// What the command bar holds for the open capture.
    fn bar_content(&self, s: &ShellRects) -> Content<Command> {
        let entry = self.current_entry();
        let about = entry.map(|entry| About::of(entry, today()));
        let mut facts = Vec::new();
        let mut size = entry.map_or((0, 0), captures::size);
        if let State::Screenshot(viewer) = &self.state {
            size = (viewer.rendered().width, viewer.rendered().height);
            if viewer.hdr && s.card.w >= 900. {
                facts.push("HDR");
            }
            if !viewer.edit.document.is_empty() && s.card.w >= 900. {
                facts.push("Annotated");
            }
        }
        let wide = s.card.w >= shell::CARD_WIDE;
        let (title, meta) = about.map_or_else(
            || ("Screenshot".into(), String::new()),
            |about| {
                let about = about.sized(size);
                (about.title.clone(), about.meta(wide, &facts))
            },
        );
        let deliver = self.docked();
        let reading = self.in_text();
        let there = entry.is_some();
        let starred = entry.is_some_and(|entry| entry.capture.starred);
        let more = self.menu.as_ref().and_then(|menu| menu.from) == Some(Hit::Do(Command::More));
        let mut star = Command::Star.part().enabled(there);
        if starred {
            star.art = bar::Art::Star(true);
            star.name = commands::star_words(true).into();
        }
        Content {
            title,
            meta,
            state: self.state_words().into(),
            parts: vec![
                star,
                Command::Text.part().enabled(deliver).on(reading),
                Command::DragOut.part().enabled(deliver).line(),
                Command::SaveAs
                    .button(button::Kind::Secondary, true)
                    .enabled(deliver),
                Command::Copy
                    .button(
                        // What the text mode delivers is the text.
                        if reading {
                            button::Kind::Secondary
                        } else {
                            button::Kind::Primary
                        },
                        false,
                    )
                    .enabled(deliver),
                Command::More
                    .part()
                    .enabled(there)
                    .open(more || self.desk.details),
            ],
        }
    }

    /// The state in the bar's second line.
    fn state_words(&self) -> &'static str {
        match &self.state {
            State::Loading { slow: false } => "Opening\u{2026}",
            State::Loading { slow: true } => "Still opening\u{2026}",
            State::Screenshot(viewer) if !viewer.can_edit() => "View only",
            State::Screenshot(viewer) if viewer.saving => "Saving\u{2026}",
            State::Screenshot(viewer) if viewer.save_failure.is_some() => "Not saved",
            State::Screenshot(_) => "Saved",
            _ => "",
        }
    }

    /// The info bars of the open screenshot, worst first.
    pub(super) fn editor_notices(&self) -> Vec<Notice> {
        let State::Screenshot(viewer) = &self.state else {
            return Vec::new();
        };
        let mut all = Vec::new();
        if let Some(words) = viewer.save_words() {
            let title = "Changes not saved";
            let mut notice = Notice::new(Topic::Save, Severity::Error, title, words).stays();
            // Saving over another window's revision cannot succeed, so it is not offered.
            if !viewer.conflicted() {
                notice = notice.act(Act::Retry);
            }
            all.push(notice.act(Act::Discard));
        }
        let unreadable = viewer.annotations_unreadable();
        let words = view_only_words(viewer.output(), unreadable, viewer.copy.is_some());
        if let Some((words, act)) = words {
            let title = "View only";
            let mut notice = Notice::new(Topic::ViewOnly, Severity::Warning, title, words).stays();
            // The repair has something to do only while the journal has damaged lines.
            let repairable = self.history.damaged != 0 && !self.repairing;
            if let Some(act) = act.filter(|act| *act != Act::Repair || repairable) {
                notice = notice.act(act);
            }
            all.push(notice);
        }
        if let Some(why) = self.text_failure() {
            all.push(text_failed(why));
        }
        if !viewer.note.is_empty() {
            let notice = Notice::new(Topic::Edit, Severity::Warning, "", viewer.note.clone());
            all.push(notice);
        }
        all
    }

    /// What a menu may offer for the open capture.
    pub(super) fn can(&self) -> Can {
        let entry = self.current_entry();
        let recording = entry.is_some_and(|e| e.capture.kind == CaptureKind::Recording);
        let files = entry.is_some_and(|e| e.directory.is_some());
        let deliver = match &self.state {
            // Asked for while it opens, it is done once the capture is there.
            State::Loading { .. } => true,
            State::Screenshot(viewer) => viewer.can_edit(),
            _ => false,
        };
        Can {
            deliver: deliver
                || recording && files && entry.is_some_and(|e| e.capture.finished.is_some()),
            files,
            starred: entry.is_some_and(|entry| entry.capture.starred),
            recording,
            pin: deliver && !recording,
            exporting: self.exporting.is_some(),
        }
    }

    /// Takes the pointer's place in a view of one capture: what is lit, its tooltip and the
    /// cursor. The strip and the open view call it, so they share one tooltip.
    pub(super) fn hover(
        &mut self,
        cx: &mut Cx<'_, Msg>,
        lit: Option<Hit>,
        over: Option<Over<Hit>>,
        at: (f32, f32),
    ) {
        // The fill follows the pointer; the tip waits until it rests.
        if lit != self.lit {
            self.lit = lit;
            cx.request_redraw_all();
        }
        if self.tip.hover_at(Instant::now(), over, at) {
            cx.request_redraw_all();
        }
        if let Some(due) = self.tip.deadline() {
            cx.timer_at(TIP, due);
        }
    }

    /// Gives an event to the editor. The shell, the info bars and the strip had it first.
    pub(super) fn editor_event(&mut self, cx: &mut Cx<'_, Msg>, event: &Event) {
        if matches!(
            event,
            Event::Key(_) | Event::Wheel { .. } | Event::Resize { .. } | Event::Scale(_)
        ) {
            self.hide_tip(cx);
        }
        if self.picker_event(cx, event) || self.details_event(cx, event) {
            return;
        }
        // The layout stays in place: a menu hangs from its button while the event is handled.
        if let Some(laid) = self.desk.laid.clone() {
            self.desk_event(cx, event, &laid);
        }
    }

    fn desk_event(&mut self, cx: &mut Cx<'_, Msg>, event: &Event, laid: &Laid) {
        if self.text_input(cx, event, laid) {
            cx.request_redraw_all();
            return;
        }
        match event {
            Event::PointerMove { x, y } => {
                let at = (*x, *y);
                if let Some((Hit::Do(Command::DragOut), from)) = self.held
                    && (x - from.0).hypot(y - from.1) >= DRAG_FROM
                {
                    self.held = None;
                    self.run(cx, Command::DragOut);
                }
                if self.draw_on(cx, event, laid) {
                    cx.request_redraw_all();
                    return;
                }
                if let State::Screenshot(viewer) = &mut self.state
                    && viewer.pan(&laid.at, at)
                {
                    cx.request_redraw_all();
                }
                self.hover(cx, laid.hit(*x, *y), laid.over(*x, *y), at);
                let cursor = self.cursor(laid, at);
                if cursor != Cursor::Default {
                    cx.set_cursor(cursor);
                }
            }
            Event::PointerLeave => self.unlight(cx),
            Event::Press {
                x,
                y,
                button: Button::Left,
                ..
            } if !self.closing.requested => {
                self.ring = None;
                let hit = laid.hit(*x, *y);
                if let Some(hit) = hit {
                    self.tip.press(Some(hit));
                    self.press(cx, hit, (*x, *y));
                } else if laid.on_stage(*x, *y) {
                    self.desk.flyout = false;
                    if !self.draw_on(cx, event, laid) {
                        self.press_picture(event);
                    }
                }
                cx.request_redraw_all();
            }
            Event::Press {
                x,
                y,
                button: Button::Middle,
                ..
            } if laid.on_stage(*x, *y) => {
                if let State::Screenshot(viewer) = &mut self.state {
                    viewer.drag(Some((*x, *y)));
                }
            }
            Event::Press {
                x,
                y,
                button: Button::Right,
                ..
            } if laid.on_stage(*x, *y) && !self.closing.requested => {
                self.picture_menu(cx, laid, (*x, *y));
            }
            Event::Release { x, y, button } => {
                if self.draw_on(cx, event, laid) {
                    cx.request_redraw_all();
                    return;
                }
                if let State::Screenshot(viewer) = &mut self.state {
                    viewer.drag(None);
                }
                if *button == Button::Left
                    && let Some((hit, _)) = self.held.take()
                {
                    if laid.hit(*x, *y) == Some(hit) {
                        self.activate(cx, hit);
                    }
                    cx.request_redraw_all();
                }
            }
            Event::PressLost { .. } => {
                self.held = None;
                if self.draw_on(cx, event, laid) {
                    cx.request_redraw_all();
                } else if let State::Screenshot(viewer) = &mut self.state {
                    viewer.drag(None);
                }
            }
            Event::Wheel { dx, dy, .. } if !self.closing.requested => {
                let (x, y) = self.pointer;
                if !laid.on_stage(x, y) {
                    return;
                }
                let ctrl = cx.mods().ctrl;
                let State::Screenshot(viewer) = &mut self.state else {
                    return;
                };
                if ctrl && *dy != 0. {
                    viewer.zoom(&laid.at, (x, y), 1.25_f32.powf(dy / WHEEL_LINE));
                    cx.request_redraw_all();
                } else if viewer.pan_by(&laid.at, (*dx, *dy)) {
                    cx.request_redraw_all();
                }
            }
            Event::Key(k) => self.editor_key(cx, k),
            _ => {}
        }
    }

    /// The cursor over the stage: what a press there would do.
    fn cursor(&self, laid: &Laid, (x, y): (f32, f32)) -> Cursor {
        if self.lit == Some(Hit::Do(Command::DragOut)) {
            return Cursor::Grab;
        }
        let State::Screenshot(viewer) = &self.state else {
            return Cursor::Default;
        };
        if viewer.panning() {
            return Cursor::Grabbing;
        }
        if viewer.text.is_some() {
            if self.lit == Some(Hit::Text(text::Spot::Words)) {
                return Cursor::Text;
            }
            let picture = laid.on_stage(x, y) && viewer.picture(&laid.at).contains(x, y);
            return match self.text_under(laid, (x, y)).filter(|_| picture) {
                Some(recognise::Under::Word) => Cursor::Text,
                Some(recognise::Under::Code) => Cursor::Hand,
                None => Cursor::Default,
            };
        }
        let draws = viewer.can_edit() && viewer.edit.tool != Tool::Select;
        if draws && laid.on_stage(x, y) && viewer.picture(&laid.at).contains(x, y) {
            return match viewer.edit.tool {
                Tool::Text => Cursor::Text,
                _ => Cursor::Crosshair,
            };
        }
        Cursor::Default
    }

    /// A press on something of the view. The dock acts at once, a menu opens at once, a button
    /// acts when it is let go.
    fn press(&mut self, cx: &mut Cx<'_, Msg>, hit: Hit, at: (f32, f32)) {
        match hit {
            Hit::Dock(_) | Hit::Do(Command::More) | Hit::Text(text::Spot::Language) => {
                self.activate(cx, hit);
            }
            _ => self.held = Some((hit, at)),
        }
    }

    /// Does what a thing of the view is for, asked by the pointer, the keyboard or a reader.
    pub(super) fn activate(&mut self, cx: &mut Cx<'_, Msg>, hit: Hit) {
        match hit {
            Hit::Do(command) => self.run(cx, command),
            Hit::Dock(DockKey::Do(command)) => {
                // Where the options have no row of their own, the tool in use shows them.
                let low = cx.size().1 < shell::TALL;
                let again = matches!((&self.state, command), (State::Screenshot(viewer), Edit::Tool(tool)) if viewer.edit.tool == tool);
                if matches!(command, Edit::Tool(_)) {
                    self.desk.options = low && again && !self.desk.options;
                }
                self.edit(cx, command, false);
            }
            Hit::Dock(DockKey::MoreTools) => {
                let dock = self.desk.laid.as_ref().and_then(|laid| laid.dock.as_ref());
                let Some((rows, r)) = dock.and_then(|dock| {
                    let (_, r) = dock.item(DockKey::MoreTools)?;
                    Some((commands::tool_rows(dock.behind_more()), r))
                }) else {
                    return;
                };
                self.show_menu(cx, rows, Place::Over(r), Some(hit));
            }
            Hit::Dock(DockKey::MoreOptions) => {
                self.desk.flyout = !self.desk.flyout;
                self.tip.hide();
            }
            Hit::Dock(DockKey::Custom) => self.open_picker(cx),
            Hit::Text(spot) => self.text_press(cx, spot),
            Hit::Strip(captures::Hit::Library) => self.open_library(cx),
            Hit::Strip(captures::Hit::Capture(id)) => self.select(cx, id),
            Hit::Time(recording::Spot::Control(control)) => self.control(cx, control),
            Hit::Time(_) | Hit::Page(_) => {}
        }
        cx.request_redraw_all();
    }

    /// A press on the picture that draws nothing: a second one fits it, a first one moves it.
    fn press_picture(&mut self, event: &Event) {
        let State::Screenshot(viewer) = &mut self.state else {
            return;
        };
        if let Event::Press { x, y, clicks, .. } = event {
            if *clicks == 2 {
                viewer.fit();
            } else {
                viewer.drag(Some((*x, *y)));
            }
        }
    }

    /// The menu of what is under a point of the stage: an object, or the picture.
    fn picture_menu(&mut self, cx: &mut Cx<'_, Msg>, laid: &Laid, at: (f32, f32)) {
        let can = self.can();
        let State::Screenshot(viewer) = &mut self.state else {
            return;
        };
        if viewer.held() {
            return;
        }
        let point = viewer.point(&laid.at, at, false);
        let tolerance = viewer.tolerance(&laid.at);
        let object =
            viewer.can_edit() && point.is_some_and(|point| viewer.edit.select_at(point, tolerance));
        let rows = if object {
            commands::object_rows()
        } else {
            commands::picture_rows(can)
        };
        self.show_menu(cx, rows, Place::At(at.0, at.1), None);
    }

    /// The menu key: the menu of the thumbnail the keyboard is on, else the selected object's,
    /// or the picture's.
    pub(super) fn editor_menu_key(&mut self, cx: &mut Cx<'_, Msg>) {
        if let (Some(Hit::Strip(captures::Hit::Capture(id))), Some(left)) =
            (self.ring, self.rects(cx).left)
            && let Some(r) = self.strip.place(&self.history, left, id)
        {
            return self.thumb_menu(cx, id, (r.cx(), r.cy()));
        }
        if self.view() == View::Recording {
            return self.recording_menu_key(cx);
        }
        let Some(at) = self.desk.laid.as_ref().map(|laid| laid.at) else {
            return;
        };
        let can = self.can();
        let State::Screenshot(viewer) = &self.state else {
            return;
        };
        let (rows, r) = if viewer.can_edit() && viewer.edit.has_selection() {
            (commands::object_rows(), viewer.selection(&at))
        } else {
            (commands::picture_rows(can), Some(viewer.picture(&at)))
        };
        let r = r.unwrap_or(at.room);
        self.show_menu(cx, rows, Place::At(r.cx(), r.cy()), None);
    }

    fn editor_key(&mut self, cx: &mut Cx<'_, Msg>, k: &KeyPress) {
        if k.mods.alt || self.closing.requested {
            return;
        }
        let once = !k.repeat;
        match (k.name.as_ref(), k.mods.ctrl, k.mods.shift) {
            (Some(KeyName::Char('c')), true, true) if once => self.run(cx, Command::CopyFile),
            (Some(KeyName::Char('c')), true, false) if once => self.run(cx, Command::Copy),
            (Some(KeyName::Char('s')), true, false) if once => self.run(cx, Command::SaveAs),
            // Offered after a failed save.
            (Some(KeyName::Char('r')), true, false) if once => self.run(cx, Command::Discard),
            (Some(KeyName::Char('-')), true, _) => self.run(cx, Command::ZoomOut),
            (Some(KeyName::Char('=' | '+')), true, _) => self.run(cx, Command::ZoomIn),
            (Some(KeyName::Char('0')), true, _) if once => self.run(cx, Command::Fit),
            (Some(KeyName::Char('1')), true, _) if once => self.run(cx, Command::ActualSize),
            (Some(KeyName::Char('z')), true, false) => self.edit(cx, Edit::Undo, false),
            (Some(KeyName::Char('z' | 'y')), true, _) => self.edit(cx, Edit::Redo, false),
            (Some(KeyName::Char('d')), true, false) if once => {
                self.edit(cx, Edit::Duplicate, false);
            }
            (Some(KeyName::Char('t')), true, false) if once => self.run(cx, Command::Text),
            // `Ctrl+P` is the overlay's, where `P` shows the pointer.
            (Some(KeyName::Char('p')), _, false) if once => self.run(cx, Command::Pin),
            (Some(KeyName::Char(']')), false, _) if once => self.edit(cx, Edit::Forward, false),
            (Some(KeyName::Char('[')), false, _) if once => self.edit(cx, Edit::Backward, false),
            (Some(KeyName::Char(ch)), false, shift) if once => {
                if let Some(tool) = Tool::key(*ch, shift) {
                    self.edit(cx, Edit::Tool(tool), shift);
                }
            }
            _ => {}
        }
    }

    /// Whether an object of the open screenshot is selected and may be changed.
    pub(super) fn object_selected(&self) -> bool {
        matches!(&self.state, State::Screenshot(viewer)
            if viewer.can_edit() && viewer.edit.has_selection())
    }

    /// Changes the annotations, or chooses a tool. `shift` is the colour picker's: draw with
    /// what it picks instead of copying it.
    pub(super) fn edit(&mut self, cx: &mut Cx<'_, Msg>, command: Edit, shift: bool) {
        let busy =
            self.closing.requested || self.annotation_close.is_some() || self.screenshot_output;
        let State::Screenshot(viewer) = &mut self.state else {
            return;
        };
        // A tool can be chosen while a copy is on its way; the picture cannot be changed.
        if !viewer.can_edit() || (busy && !matches!(command, Edit::Tool(_))) {
            return;
        }
        // A further edit withdraws the "close again to discard" warning.
        viewer.discard_on_close = false;
        viewer.note.clear();
        match command {
            Edit::Recognise => return self.toggle_text(cx),
            // The text mode's own are `text_press`.
            Edit::Text(_) => return,
            Edit::Undo | Edit::Redo if viewer.text.is_some() => {
                viewer.edit.command(command);
                self.text_follows(cx);
                self.persist_annotations(cx);
                cx.accessibility_changed();
                return;
            }
            _ => viewer.leave_text(),
        }
        if command == Edit::Pointer {
            viewer.toggle_pointer();
        } else {
            viewer.edit.command(command);
        }
        if command == Edit::Tool(Tool::Eyedropper) {
            viewer.edit.use_sample = shift;
        }
        self.persist_annotations(cx);
        cx.accessibility_changed();
    }

    /// Takes the tip away. A waiting one goes too: it would show the old item's words at its
    /// old place.
    pub(super) fn hide_tip(&mut self, cx: &mut Cx<'_, Msg>) {
        let shown = self.tip.shown().is_some();
        self.tip.hide();
        if shown {
            cx.request_redraw_all();
        }
    }

    /// Nothing in the view is under the pointer any more.
    pub(super) fn unlight(&mut self, cx: &mut Cx<'_, Msg>) {
        self.tip.hover(Instant::now(), None);
        self.lit = None;
        cx.request_redraw_all();
    }

    /// Esc in the editor with nothing being drawn: closes what is open over it, lets go of the
    /// keyboard's place, then of the selected object, then of the tool. False when there was
    /// none of them, so the key goes on to the window.
    pub(super) fn editor_steps_back(&mut self, cx: &mut Cx<'_, Msg>) -> bool {
        let stepped = self.desk.picker.take().is_some()
            || std::mem::take(&mut self.desk.details)
            || std::mem::take(&mut self.desk.flyout)
            || self.ring.take().is_some()
            || match &mut self.state {
                State::Screenshot(viewer) => {
                    viewer.text_steps_back() || viewer.can_edit() && viewer.edit.step_back()
                }
                _ => false,
            };
        if stepped {
            cx.request_redraw_all();
        }
        stepped
    }

    /// How the view is drawn just now.
    pub(super) fn editor_pose(&self, cx: &mut Cx<'_, Msg>) -> (Option<Progress>, f32) {
        let opening = matches!(self.state, State::Loading { .. });
        let reading = matches!(&self.state, State::Screenshot(viewer)
            if viewer.text.as_ref().is_some_and(|text| text.mode.reading()));
        let anim = cx.anim();
        let progress = (opening || reading).then(|| {
            let moves = anim.animates();
            Progress::Running(moves.then(|| anim.cycle("opening", slider::PROGRESS_RUN)))
        });
        let dock = self.desk.laid.as_ref().and_then(|laid| laid.dock.as_ref());
        let options = dock.is_some_and(|dock| dock.rows().1.is_some());
        let grown = anim.toggle("dock-options", options, mdshared_ui::anim::fluent::MOVE);
        (progress, if options { grown } else { 1. })
    }

    /// Draws the open screenshot on the card, or what stands in for one that is opening or could
    /// not be opened.
    pub(super) fn draw_editor(&self, p: &mut Painter, (progress, grown): (Option<Progress>, f32)) {
        let Some(laid) = &self.desk.laid else {
            return;
        };
        let thumbnail = self.id.and_then(|id| self.history.picture(id));
        let shown = match &self.state {
            State::Screenshot(viewer) => Shown::Capture(viewer),
            State::Loading { .. } => {
                let size = self.current_entry().map(captures::size);
                let size = size.filter(|(w, h)| *w > 0 && *h > 0);
                Shown::Opening(thumbnail, size.unwrap_or((1600, 1000)))
            }
            State::Error(why) => Shown::Trouble {
                title: "This capture can\u{2019}t be shown",
                text: why,
            },
            _ => Shown::Trouble {
                title: "Nothing to show",
                text: "",
            },
        };
        let pose = Pose {
            // A key or a resize can move items under a pointer at rest: the fill goes to what
            // is under the pointer now, never to where the lit item used to be.
            hover: self
                .lit
                .and_then(|_| laid.hit(self.pointer.0, self.pointer.1)),
            pressed: self.held.map(|(hit, _)| hit),
            focus: self.ring,
            thumbnail,
            progress,
            grown,
            languages: self.menu_from_language(),
        };
        viewer::draw(p, &self.look, laid, &shown, &pose);
    }

    /// Gives a pointer event on the stage to the annotations. Whether it was theirs.
    fn draw_on(&mut self, cx: &mut Cx<'_, Msg>, event: &Event, laid: &Laid) -> bool {
        let at = &laid.at;
        let State::Screenshot(viewer) = &mut self.state else {
            return false;
        };
        if !viewer.can_edit()
            || self.closing.requested
            || self.annotation_close.is_some()
            || self.screenshot_output
        {
            return false;
        }
        let tolerance = viewer.tolerance(at);
        match event {
            // With Space held a press moves the picture, whatever the tool.
            Event::Press { .. } if crate::annotation::space_held() => false,
            Event::Press {
                x,
                y,
                button: Button::Left,
                clicks,
            } => {
                let Some(point) = viewer.point(at, (*x, *y), false) else {
                    // Beside the picture: the selected object is let go.
                    return viewer.edit.tool == Tool::Select && viewer.edit.step_back();
                };
                viewer.note.clear();
                viewer.edit.picture = Some([viewer.image.width as f32, viewer.image.height as f32]);
                match viewer.edit.tool {
                    Tool::Text | Tool::Callout => {
                        let owner = reuse::hwnd(cx.window());
                        viewer.edit.edit_text(point, tolerance, |value| {
                            crate::annotation::prompt(owner, value)
                        });
                        self.persist_annotations(cx);
                    }
                    Tool::Eyedropper => {
                        let Some([r, g, b]) = viewer.pixel(point) else {
                            return true;
                        };
                        if viewer.edit.use_sample {
                            viewer.edit.set_sample([r, g, b]);
                        } else {
                            let value = format!("#{r:02X}{g:02X}{b:02X}");
                            match deliver::copy_text(&value) {
                                Ok(()) => self.say(cx, format!("Copied {value}")),
                                Err(error) => {
                                    self.output_error = Some(format!("Copy failed: {error}"));
                                }
                            }
                        }
                    }
                    Tool::Select if *clicks == 2 => {
                        let owner = reuse::hwnd(cx.window());
                        viewer.edit.edit_text(point, tolerance, |value| {
                            crate::annotation::prompt(owner, value)
                        });
                        let nothing = !viewer.edit.has_selection();
                        if nothing {
                            viewer.fit();
                        }
                        self.persist_annotations(cx);
                    }
                    _ => {
                        viewer.edit.press(point, tolerance);
                        if let Some(error) = viewer.edit.take_error() {
                            viewer.note = error;
                        }
                        if !viewer.edit.active() && viewer.edit.tool == Tool::Select {
                            viewer.drag(Some((*x, *y)));
                        }
                    }
                }
                true
            }
            Event::PointerMove { x, y }
            | Event::Release {
                x,
                y,
                button: Button::Left,
                ..
            } if viewer.edit.active() => {
                if let Some(point) = viewer.point(at, (*x, *y), true) {
                    viewer.edit.moved(point, crate::annotation::shift_held());
                }
                if matches!(event, Event::Release { .. }) {
                    viewer.edit.release();
                    self.persist_annotations(cx);
                } else {
                    let _ = viewer.render();
                }
                true
            }
            Event::PressLost { .. } if viewer.edit.active() => {
                viewer.edit.cancel();
                let _ = viewer.render();
                true
            }
            _ => false,
        }
    }

    /// Esc while an annotation is being drawn gives it up.
    pub(super) fn cancel_drawing(&mut self, cx: &mut Cx<'_, Msg>) -> bool {
        let State::Screenshot(viewer) = &mut self.state else {
            return false;
        };
        if !viewer.edit.active() {
            return false;
        }
        viewer.edit.cancel();
        let _ = viewer.render();
        cx.request_redraw_all();
        true
    }

    // ---- The colour picker ---------------------------------------------------------------------

    fn open_picker(&mut self, cx: &mut Cx<'_, Msg>) {
        let (State::Screenshot(viewer), Some(laid)) = (&self.state, &self.desk.laid) else {
            return;
        };
        let dock = laid.dock.as_ref();
        let Some((_, anchor)) = dock.and_then(|dock| dock.item(DockKey::Custom)) else {
            return;
        };
        let mut place = colour_picker::flyout(anchor)
            .side(mdshared_ui::flyout::Side::Above)
            .gap(S2);
        place.place_in(laid.at.stage);
        self.desk.flyout = false;
        self.desk.picker = Some(Colours {
            picker: Picker::new(viewer.edit.shown_colour(), Default::default()),
            place,
            cache: colour_picker::Cache::new(),
        });
        self.tip.hide();
        cx.request_redraw_all();
    }

    /// Gives an event to the open colour picker. The colour is used when the pointer lets go of
    /// it, so a drag through the square is one step to undo; a press outside closes it.
    fn picker_event(&mut self, cx: &mut Cx<'_, Msg>, event: &Event) -> bool {
        use colour_picker::Outcome;
        let Some(open) = &mut self.desk.picker else {
            return false;
        };
        let layout = open.layout();
        let before = open.picker.rgb();
        let (outcome, done) = match event {
            Event::PointerMove { x, y } => {
                let held = open.picker.held().is_some();
                let over = open.place.contains(*x, *y);
                let outcome = open.picker.drag(&layout, *x, *y);
                if outcome != Outcome::None {
                    cx.request_redraw_all();
                }
                return held || over;
            }
            Event::Press { x, y, .. } if !open.place.contains(*x, *y) => {
                self.desk.picker = None;
                cx.request_redraw_all();
                return true;
            }
            Event::Press { x, y, .. } => {
                let swatch = open.picker.press(&layout, *x, *y);
                (swatch, open.picker.held().is_none())
            }
            Event::Release { .. } => {
                let held = open.picker.release();
                (Outcome::Colour, held)
            }
            Event::Key(k) => {
                let Some(name) = &k.name else {
                    return true;
                };
                let outcome = open.picker.key(name, k.mods, k.text.as_deref());
                if matches!(outcome, Outcome::Accept | Outcome::Cancel) {
                    self.desk.picker = None;
                    cx.request_redraw_all();
                    return true;
                }
                // Keys with Ctrl the picker has no use for are the editor's: undo, copy.
                if outcome == Outcome::Unused {
                    return !k.mods.ctrl;
                }
                (outcome, true)
            }
            Event::Resize { .. } | Event::Scale(_) => {
                self.desk.picker = None;
                return false;
            }
            Event::Wheel { .. } => return true,
            _ => return false,
        };
        cx.request_redraw_all();
        let colour = open.picker.rgb();
        let used = match &self.state {
            State::Screenshot(viewer) => viewer.edit.shown_colour(),
            _ => before,
        };
        if done && outcome == Outcome::Colour && colour != used {
            self.edit(cx, Edit::Colour(colour), false);
        }
        true
    }

    /// Draws what is open over the editor: the colour picker, the Details card.
    pub(super) fn draw_over_editor(&mut self, p: &mut Painter) {
        let look = self.look;
        if let Some(open) = &mut self.desk.picker {
            let layout = open.layout();
            let pose = colour_picker::Look {
                ring: false,
                caret_on: true,
            };
            colour_picker::draw_picker(
                p,
                &look.pal,
                open.place.rect(),
                &layout,
                &mut open.picker,
                &mut open.cache,
                pose,
            );
        }
        if self.desk.details {
            self.draw_details(p);
        }
    }

    /// Draws the strip at the left of a capture.
    pub(super) fn draw_captures(&mut self, cx: &mut Cx<'_, Msg>, p: &mut Painter, left: Rect) {
        self.strip.frame(cx.anim(), left, p.px());
        let strip_ring = match self.ring {
            Some(Hit::Strip(hit)) => Some(hit),
            _ => None,
        };
        let look = self.look;
        let marks = (self.strip_hot, strip_ring);
        self.strip
            .draw(p, &look, left, &self.history, self.id, marks);
        self.strip.draw_bar(p, &look, cx.anim(), left);
    }

    /// Draws what floats over a view: what is open over the editor, the toasts, the tooltip and
    /// the open menu.
    pub(super) fn draw_floating(&mut self, cx: &mut Cx<'_, Msg>, p: &mut Painter, s: &ShellRects) {
        use mdshared_ui::overlay::{Bubble, Side};
        let (w, h) = cx.size();
        let window = Rect::new(0., 0., w, h);
        let look = self.look;
        let view = self.view();
        if view.of_capture() {
            self.draw_over_editor(p);
        }
        let area = self.toast_area(s);
        self.library.toasts.draw(p, &look, cx.anim(), area);
        if self.menu.is_none()
            && self.library.menu.is_none()
            && let Some(tip) = self.tip.shown()
        {
            let side = match tip.key {
                Hit::Strip(_) => Side::Right,
                Hit::Dock(_)
                | Hit::Text(_)
                | Hit::Time(_)
                | Hit::Do(Command::ZoomIn | Command::ZoomOut | Command::Fit) => Side::Above,
                Hit::Do(_) | Hit::Page(_) => Side::Below,
            };
            let gap = if side == Side::Right { S3 } else { 6. };
            let tip = Bubble::tip_beside(p, &tip.text, tip.anchor, window, 320., side, gap);
            tip.draw(p, &look.pal);
        }
        if let Some(open) = &mut self.menu {
            open.menu.draw_in(p, &look.pal, window);
        }
        if let Some(menu) = &mut self.library.menu {
            menu.draw_in(p, &look.pal, window);
        }
    }

    // ---- Details -------------------------------------------------------------------------------

    /// The open capture's facts, each a name and a value.
    fn details(&self) -> Vec<(&'static str, String)> {
        let Some(entry) = self.current_entry() else {
            return Vec::new();
        };
        let capture = &entry.capture;
        let (date, clock) = bar::date(capture.time_ms);
        let mut all = vec![("Title", capture.title.trim().to_owned())];
        all.push(("Program", capture.app.trim().to_owned()));
        let day = date.weekday_name();
        all.push((
            "Taken",
            format!("{day}, {} {}, {clock}", date.long(), date.date().0),
        ));
        let (w, h) = match &self.state {
            State::Screenshot(viewer) => (viewer.rendered().width, viewer.rendered().height),
            _ => captures::size(entry),
        };
        all.push(("Size", format!("{w} \u{d7} {h}")));
        if let State::Screenshot(viewer) = &self.state {
            let format = if viewer.hdr {
                "PNG, HDR original kept"
            } else {
                "PNG"
            };
            all.push(("Format", format.into()));
            let count = viewer.edit.document.objects.len();
            all.push((
                "Annotations",
                match count {
                    0 => "None".into(),
                    n => n.to_string(),
                },
            ));
        }
        if let Some(clip) = self.state.clip() {
            let facts = &clip.facts;
            all.push(("Length", timeline::clock(clip.duration)));
            let rate = facts.rate.map(|rate| format!("{rate} fps"));
            let hdr = facts.hdr.then(|| "HDR".to_owned());
            let codec = Some(facts.codec.to_owned()).filter(|codec| !codec.is_empty());
            let known: Vec<String> = codec.into_iter().chain(rate).chain(hdr).collect();
            all.push(("Format", known.join(bar::DOT)));
            all.push(("File", timeline::size(facts.bytes)));
        }
        let copy = capture.copied_to.clone();
        all.push(("Copy", copy.unwrap_or_else(|| "Only in the library".into())));
        all.retain(|(_, value)| !value.is_empty());
        all
    }

    /// Where the Details card is, under the More button that opened it.
    fn details_rect(&self) -> Option<Rect> {
        const W: f32 = 372.;
        let (bar, stage) = self.capture_bar()?;
        let more = bar.part(Command::More)?;
        let w = W.min(stage.w - 2. * S2);
        let h = self.details().len() as f32 * 24. + 52.;
        let x = more.right() - w;
        Some(Rect::new(x, more.bottom() + S1, w, h.min(stage.h - S2)))
    }

    /// Gives an event to the open Details card: a press beside it only closes it.
    fn details_event(&mut self, cx: &mut Cx<'_, Msg>, event: &Event) -> bool {
        if !self.desk.details {
            return false;
        }
        let Some(r) = self.details_rect() else {
            self.desk.details = false;
            return false;
        };
        match event {
            Event::Press { x, y, .. } => {
                self.desk.details = r.contains(*x, *y);
                cx.request_redraw_all();
                true
            }
            Event::PointerMove { x, y } => r.contains(*x, *y),
            _ => false,
        }
    }

    fn draw_details(&self, p: &mut Painter) {
        let Some(r) = self.details_rect() else {
            return;
        };
        let look = &self.look;
        let pal = &look.pal;
        parts::floating(p, look, r, R_CARD);
        let clip = p.clip(r);
        let (x, w) = (r.x + S4, r.w - 2. * S4);
        p.text(
            Face::Semibold,
            T_STRONG,
            x,
            r.y + 22.,
            "Details",
            pal.text,
            w,
        );
        for (i, (name, value)) in self.details().iter().enumerate() {
            let y = r.y + 52. + i as f32 * 24.;
            p.text(Face::Ui, T_META, x, y, name, pal.muted, 84.);
            let room = w - 88.;
            // A path says most at its end.
            let value = if *name == "Copy" {
                parts::end_of(p, T_META, value, room)
            } else {
                value.clone()
            };
            p.text(Face::Ui, T_META, x + 88., y, &value, pal.text, room);
        }
        p.restore(clip);
    }

    /// Does what a command says to the open screenshot's view or its picture.
    pub(super) fn screenshot_command(&mut self, cx: &mut Cx<'_, Msg>, command: Command) {
        let at = self.desk.laid.as_ref().map(|laid| laid.at);
        let State::Screenshot(viewer) = &mut self.state else {
            // Asked for from a menu while the capture opens: done once it is there.
            if command.delivers() && matches!(self.state, State::Loading { .. }) {
                self.queued = self.id.map(|id| (id, command));
            }
            return;
        };
        match command {
            Command::Fit => viewer.fit(),
            Command::ZoomIn | Command::ZoomOut | Command::ActualSize => {
                let Some(at) = at else {
                    return;
                };
                let middle = (at.room.cx(), at.room.cy());
                match command {
                    Command::ZoomIn => viewer.zoom(&at, middle, 1.25),
                    Command::ZoomOut => viewer.zoom(&at, middle, 0.8),
                    _ => viewer.actual_size(&at),
                }
            }
            Command::Text => return self.edit(cx, Edit::Recognise, false),
            Command::Pointer => return self.edit(cx, Edit::Pointer, false),
            Command::Retry => {
                viewer.discard_on_close = false;
                self.start_annotation_save(cx);
            }
            Command::Discard => {
                // The user's explicit choice: the edits that could not be saved are given
                // up, and the capture is loaded as the library has it now.
                if viewer.save_failure.is_none() || viewer.saving {
                    return;
                }
                viewer.abandon_edits();
                self.annotation_close = None;
                self.refresh_history(cx);
                if let Some(id) = self.id {
                    self.reload(cx, id);
                }
            }
            Command::Copy
            | Command::SaveAs
            | Command::CopyFile
            | Command::DragOut
            | Command::Pin => {
                // A view-only picture has no output: the buttons are drawn disabled and the
                // reason is in its info bar, so nothing is attempted.
                if self.screenshot_output || !viewer.can_edit() {
                    return;
                }
                let source = viewer.source.clone();
                let Ok(root) = self.root.as_ref().cloned() else {
                    return;
                };
                if viewer.edit.active() {
                    return;
                }
                if viewer.conflicted() {
                    viewer.held_up = Some("Discard them before you share this capture.");
                    cx.request_redraw_all();
                    return;
                }
                if viewer.dirty() {
                    // Only what is saved leaves, so the picture goes out as soon as it is. A
                    // drag cannot wait: its button would be up by then.
                    if command == Command::DragOut {
                        self.say(cx, "Still saving. Drag again.");
                    } else {
                        self.queued = self.id.map(|id| (id, command));
                    }
                    self.start_annotation_save(cx);
                    cx.request_redraw_all();
                    return;
                }
                let document = viewer.saved.clone();
                let base = Arc::clone(&viewer.image);
                let shown = (!document.is_empty()).then(|| Arc::clone(viewer.rendered()));
                let job = if command == Command::SaveAs {
                    let Some((parent, id)) = reuse::hwnd(cx.window()).zip(self.id) else {
                        return;
                    };
                    match deliver::choose_path(parent, id) {
                        Ok(Some(chosen)) => Some(chosen),
                        Ok(None) => return,
                        Err(error) => {
                            self.output_error = Some(error.to_string());
                            cx.request_redraw_all();
                            return;
                        }
                    }
                } else {
                    None
                };
                self.screenshot_output = true;
                self.output_error = None;
                let proxy = self.item_sender(cx);
                let instance = self.instance.clone();
                let gesture = self.drag_gesture;
                track_worker(std::thread::spawn(move || {
                    let what = if job.is_some() { "Save" } else { "Copy" };
                    let mut drag = None;
                    let (result, stale) = guarded_output(what, || {
                        let verified =
                            deliver::output_pixels(&root, &source, Some((&base, &document)))
                                .and_then(|prepared| {
                                    if let Some(shown) = &shown {
                                        prepared.check_preview(shown)?;
                                    }
                                    Ok(prepared)
                                });
                        let stale = verified.is_err();
                        let result = verified
                            .map_err(|error| match &job {
                                Some((path, _)) => {
                                    format!("Save failed for {}: {error}", path.display())
                                }
                                None if command == Command::Pin => format!("Not pinned: {error}"),
                                None => format!("Copy failed: {error}"),
                            })
                            .and_then(|prepared| match job {
                                Some((path, replace)) => {
                                    deliver::save(prepared.image(), &path, &root, replace)
                                        .map(|()| deliver::saved_words(&path))
                                        .map_err(|error| {
                                            format!("Save failed for {}: {error}", path.display())
                                        })
                                }
                                None if command == Command::Pin => {
                                    crate::pin::start(&root, instance.as_deref(), prepared.id())
                                        .map(|()| PINNED.into())
                                        .map_err(|error| format!("Not pinned: {error}"))
                                }
                                None if command != Command::Copy => {
                                    let staged = deliver::handoff(&root, &prepared)?;
                                    if command == Command::DragOut {
                                        drag = Some((gesture, staged));
                                        Ok(String::new())
                                    } else {
                                        crate::annotation::copy_file(staged.path())?;
                                        Ok("Copied as a file".into())
                                    }
                                }
                                None => deliver::copy(prepared.image())
                                    .map(|()| {
                                        let image = prepared.image();
                                        format!("Copied {} \u{d7} {}", image.width, image.height)
                                    })
                                    .map_err(|error| format!("Copy failed: {error}")),
                            });
                        (result, stale)
                    });
                    proxy(Msg::ScreenshotOutput {
                        result,
                        stale,
                        drag,
                    });
                }));
            }
            _ => {}
        }
        cx.request_redraw_all();
    }

    /// Does what waited for the capture to open or for its edits to be saved.
    pub(super) fn run_queued(&mut self, cx: &mut Cx<'_, Msg>) {
        let ready = matches!(&self.state, State::Screenshot(viewer) if !viewer.dirty());
        if let Some((id, command)) = self.queued.take_if(|_| ready)
            && self.id == Some(id)
        {
            self.screenshot_command(cx, command);
        }
    }
}

/// Why a write failed, in the user's words where there are any.
fn why(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::StorageFull => "The disk the library is on is full.".into(),
        io::ErrorKind::PermissionDenied => {
            "Windows does not let mdcap write to the library.".into()
        }
        _ => error.to_string(),
    }
}

/// The log of the editor's annotation saves, one line each, in the library's `log` folder.
pub(super) const ANNOTATION_SAVE_LOG: &str = "annotation-save.log";
pub(super) const ANNOTATION_SAVE_LOG_MAX: u64 = 256 * 1024;

/// One line per save: the capture, how long the journal lock was held, or why it failed.
/// The live batch reads the lock time; nothing depends on the line being written.
pub(super) fn log_annotation_save(
    root: &Path,
    source: &mdcap_library::ScreenshotSource,
    result: &io::Result<mdcap_library::annotations::Saved>,
) {
    use std::io::Write as _;
    let id = source.entry().capture.id.to_text();
    let line = match result {
        Ok(saved) => format!(
            "annotation_save id={id} lock_held_us={}",
            saved.lock_held.as_micros()
        ),
        Err(error) => format!(
            "annotation_save id={id} failed: {}",
            error.to_string().replace(['\r', '\n'], " ")
        ),
    };
    let dir = root.join("log");
    let path = dir.join(ANNOTATION_SAVE_LOG);
    if std::fs::metadata(&path).is_ok_and(|metadata| metadata.len() > ANNOTATION_SAVE_LOG_MAX) {
        let _ = std::fs::rename(&path, dir.join("annotation-save.old.log"));
    }
    let written = std::fs::create_dir_all(&dir).and_then(|()| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .and_then(|mut file| writeln!(file, "{line}"))
    });
    if let Err(error) = written {
        eprintln!("Cannot log the annotation save: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_view_only_capture_says_why_and_offers_what_helps() {
        let words = |reason, copy| view_only_words(Output::ViewOnly(reason), false, copy).unwrap();
        for reason in [
            ViewOnly::Unused,
            ViewOnly::JournalDamaged,
            ViewOnly::AnnotationDamaged,
            ViewOnly::UnverifiedOrigin,
            ViewOnly::UnverifiedCorners,
        ] {
            assert!(!words(reason, false).0.is_empty(), "{reason:?}");
        }
        assert_eq!(words(ViewOnly::Unused, true).1, None);
        assert_eq!(words(ViewOnly::JournalDamaged, false).1, Some(Act::Repair));
        // The copy is offered only when there is one.
        assert_eq!(words(ViewOnly::UnverifiedOrigin, false).1, None);
        let (text, act) = words(ViewOnly::UnverifiedOrigin, true);
        assert!(text.contains("copy in your folder"));
        assert_eq!(act, Some(Act::ShowCopy));
        assert_eq!(view_only_words(Output::Allowed, false, true), None);
        assert!(view_only_words(Output::Allowed, true, false).is_some());
    }

    #[test]
    fn a_failed_delivery_keeps_its_reason_under_a_title() {
        let (title, text) = delivery_words("Copy failed: the clipboard is busy");
        assert_eq!((title, text), ("Not copied", "the clipboard is busy"));
        assert_eq!(
            delivery_words("Save failed for a.png: file exists").0,
            "Not saved"
        );
        assert_eq!(delivery_words("Something else"), ("", "Something else"));
    }
}
