//! The recording view: the preview on its stage, the timeline under it and what the pointer, the
//! keyboard and a screen reader do on them.

use super::{
    look::*,
    parts,
    timeline::{self, Control, Lanes, Timeline, TransportRects},
    trimming::frames_of,
    *,
};
use mdshared_text::image::Image;
use mdshared_ui::{
    a11y::{
        self,
        accesskit::{Action as Ask, ActionData, ActionRequest, Node, NodeId, Role},
    },
    cursor::Cursor,
    menu::{Item, MarkedItem},
    tooltip::Over,
};

use bar::{About, Bar};
use commands::{Command, Pick, Place};
use viewer::Hit;

#[derive(Clone, Copy)]
pub(super) struct HandleGrab {
    pub(super) handle: Handle,
    pub(super) pointer: f32,
    pub(super) edge: i64,
}

impl HandleGrab {
    pub(super) fn target(self, x: f32, width: f32, duration: i64) -> i64 {
        let fraction = f64::from(x - self.pointer) / f64::from(width.max(1.));
        let delta = (fraction * duration as f64).round() as i64;
        self.edge.saturating_add(delta).clamp(0, duration)
    }
}

/// What the timeline needs to be laid out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Shape {
    /// How long the recording is, in 100 ns units.
    pub length: i64,
    /// Whether it has sound to show.
    pub sound: bool,
    pub words: timeline::Words,
}

/// Where the timeline panel and its parts are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Panel {
    pub rect: Rect,
    pub lanes: Lanes,
    pub transport: TransportRects,
}

/// Where the recording view's parts are on the card.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RecordingRects {
    /// Everything under the bar down to the card's bottom: the info bars and the view.
    pub content: Rect,
    /// The well the preview lies in.
    pub stage: Rect,
    /// The box the picture is made to fit; the decoder is given its size.
    pub preview: Rect,
    /// `None` for a capture that cannot be played or trimmed.
    pub panel: Option<Panel>,
}

/// Lays the recording view out on the card, with `notices` of the content's top taken by info
/// bars. The picture is fitted under them. Without a `shape` there is no timeline.
pub(super) fn layout(s: &shell::ShellRects, notices: f32, shape: Option<Shape>) -> RecordingRects {
    let card = s.card;
    let content = shell::under(card, shell::bar(card));
    let panel = shape.map(|shape| {
        // The card goes down to the window's edge.
        let short = card.bottom() < shell::TALL;
        let h = timeline::panel_h(short, shape.sound).min(content.h);
        let rect = Rect::new(content.x, content.bottom() - h, content.w, h);
        let lanes = timeline::timeline(rect, shape.length, short, shape.sound);
        Panel {
            rect,
            lanes,
            transport: timeline::transport(&lanes, shape.words),
        }
    });
    let bottom = panel.map_or(content.bottom(), |panel| panel.rect.y);
    let stage = Rect::new(content.x, content.y, content.w, bottom - content.y);
    let free = stage.h - notices.min(stage.h);
    // A low stage gives the picture the room its margin would take.
    let pad = if free < 200. { S3 } else { S6 };
    RecordingRects {
        content,
        stage,
        preview: Rect::new(
            stage.x + pad,
            stage.bottom() - free + pad,
            (stage.w - 2. * pad).max(0.),
            (free - 2. * pad).max(0.),
        ),
        panel,
    }
}

/// Something in the view the pointer can be on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Spot {
    Control(Control),
    Handle(Handle),
    /// The summary, whose tooltip says why the file can be longer than what is kept.
    Result,
}

impl Control {
    /// Its name and its key.
    fn face(self, playing: bool) -> (&'static str, &'static str) {
        match self {
            Self::Previous => ("Previous frame", "Left"),
            Self::Play if playing => ("Pause", "Space"),
            Self::Play => ("Play", "Space"),
            Self::Next => ("Next frame", "Right"),
            Self::Cut => ("Cut out", "X"),
            Self::Restore => ("Put back", "Shift+X"),
            Self::MarkFrom => ("Mark from here", "Shift+I"),
            Self::MarkTo => ("Mark to here", "Shift+O"),
        }
    }

    /// Its row in the timeline's menu.
    fn row(self) -> Item<Pick> {
        let (label, key) = self.face(false);
        let icon = if self == Self::Cut { glyph::CUT } else { "" };
        Item::new(Pick::Time(self), label).hint(key).icon(icon)
    }
}

const RESULT_TIP: &str =
    "A piece starts at the key frame before it, so the file can have a little more than is kept";

impl Panel {
    /// What is at a point, with the words of its tooltip.
    fn over(&self, x: f32, y: f32, kept: Range, playing: bool) -> Option<Over<Spot>> {
        let named = |name: &str, key: &str| format!("{name}{}{key}", bar::DOT);
        let (key, text, anchor) = if let Some(control) = self.transport.hit(x, y) {
            let controls = self.transport.controls();
            let (_, r) = controls.into_iter().find(|(c, _)| *c == control)?;
            let (name, key) = control.face(playing);
            (Spot::Control(control), named(name, key), r)
        } else if let Some(handle) = self.lanes.handle_at(x, y, kept) {
            let text = match handle {
                Handle::Start => named("Start here", "I"),
                Handle::End => named("End here", "O"),
            };
            (Spot::Handle(handle), text, self.lanes.handle(handle, kept))
        } else if self.lanes.summary.contains(x, y) {
            (Spot::Result, RESULT_TIP.into(), self.lanes.summary)
        } else {
            return None;
        };
        Some(Over { key, text, anchor })
    }
}

/// The view laid out: what drawing, hit tests, tooltips and the accessibility tree read.
pub(super) struct Laid {
    pub at: RecordingRects,
    pub bar: Bar<Command>,
}

/// What the bar says and offers over a recording.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Offer {
    pub starred: bool,
    /// It has a file that can be dragged out.
    pub drag: bool,
    /// It can be exported, now or once it is open.
    pub export: bool,
    /// It is not open yet.
    pub opening: bool,
    /// An export runs: its button is the way out, and nothing on the screen is primary.
    pub exporting: bool,
    pub more_open: bool,
}

/// The card's width from which the bar says everything it knows of a recording.
const ABOUT_WIDE: f32 = 860.;

/// The bar's second line: "Reel \u{b7} Today 11:15 \u{b7} 1920 \u{d7} 1080 \u{b7} 60 fps \u{b7}
/// H.264 \u{b7} HDR \u{b7} 48.2 MB", or on a narrow card "Reel \u{b7} 11:15 \u{b7} 48.2 MB".
fn meta(about: &About, facts: &load::Facts, wide: bool) -> String {
    let rate = facts
        .rate
        .map_or_else(String::new, |rate| format!("{rate} fps"));
    let hdr = if facts.hdr { "HDR" } else { "" };
    let mut all = vec![rate.as_str(), facts.codec, hdr];
    all.retain(|fact| !fact.is_empty());
    let mut words = about.meta(wide, &all);
    if facts.bytes > 0 {
        words.push_str(bar::DOT);
        words.push_str(&timeline::size(facts.bytes));
    }
    words
}

/// What the bar holds. `state` takes the second line's place.
pub(super) fn bar_content(
    about: &About,
    facts: &load::Facts,
    state: String,
    wide: bool,
    offer: Offer,
) -> bar::Content<Command> {
    use bar::{Art, Part};
    let mut star = Command::Star.part();
    if offer.starred {
        star.art = Art::Star(true);
        star.name = "Remove the star".into();
    }
    let mut parts = vec![star, Command::DragOut.part().enabled(offer.drag).line()];
    if offer.exporting {
        let art = Art::Button {
            icon: "",
            kind: button::Kind::Secondary,
            folds: false,
        };
        parts.push(Part::new(Command::Export, art, "Cancel", ""));
    } else if offer.export {
        let export = Command::Export.button(button::Kind::Primary, false);
        parts.push(export.enabled(!offer.opening));
    }
    parts.push(Command::More.part().open(offer.more_open));
    bar::Content {
        title: about.title.clone(),
        meta: if state.is_empty() {
            meta(about, facts, wide)
        } else {
            String::new()
        },
        state,
        parts,
    }
}

impl Shell {
    pub(super) fn playback_failed(&mut self, cx: &mut Cx<'_, Msg>, failure: Failure) {
        if !matches!(self.state, State::Ready(_)) {
            return;
        }
        let transport = &mut self.transport;
        match failure {
            Failure::Cancelled => return,
            Failure::DecoderMissing(error) if transport.displayed.is_none() => {
                let State::Ready(clip) =
                    std::mem::replace(&mut self.state, State::Loading { slow: false })
                else {
                    return;
                };
                self.state = State::DecoderMissing(clip, error);
            }
            Failure::DecoderMissing(error)
            | Failure::Playback(error)
            | Failure::Transform(error) => {
                transport.error = Some(error);
            }
        }
        transport.position = transport.media_time_now(cx.now());
        transport.play = false;
        transport.seeking = false;
        transport.rebuilding_video = false;
        transport.pending_seek = None;
        transport.outstanding = 0;
        transport.queue.clear();
        transport.stop_clock(cx, false);
    }

    pub(super) fn receive_preview(&mut self, cx: &mut Cx<'_, Msg>, reply: Reply) {
        if self.closing.requested {
            return;
        }
        let transport = &mut self.transport;
        if !transport
            .worker
            .as_ref()
            .is_some_and(|worker| worker.is_current(&reply))
        {
            return;
        }
        if let Action::Seek(asked) = reply.action {
            // A trim or a geometry change can supersede the requested picture while
            // the decoder is busy. Re-issue video work without touching audio.
            let target = if transport.rebuilding_video {
                asked
            } else {
                transport.position
            };
            let target_moved = transport.seek_target(target) != target;
            let bounds_moved = transport.seek_bounds != transport.bounds
                || matches!(&reply.result, Ok(Some(frame)) if frame.bounds != transport.bounds);
            if target_moved
                || bounds_moved
                || (reply.result.is_err() && transport.pending_seek.is_some())
            {
                transport.resubmit_seek(cx);
                return;
            }
        }
        let redraw = match (reply.action, reply.result) {
            (_, Err(error)) => {
                self.playback_failed(cx, error);
                true
            }
            (Action::Seek(_), Ok(frame)) => {
                if transport.play
                    && frame
                        .as_ref()
                        .is_none_or(|f| !transport.accepts_picture(f.pts))
                {
                    if transport.pending_seek.is_some() {
                        transport.resubmit_seek(cx);
                    } else {
                        self.playback_failed(
                            cx,
                            Failure::Playback(
                                "No playable picture at this position in the kept range.".into(),
                            ),
                        );
                        cx.request_redraw_all();
                    }
                    return;
                }
                let resizing_at_end = transport.rebuilding_video
                    && transport.position == transport.kept().end
                    && transport
                        .displayed
                        .as_ref()
                        .is_some_and(|old| transport.kept().contains(old.pts));
                if let Some(frame) = frame
                    && (!resizing_at_end || transport.kept().contains(frame.pts))
                {
                    if !transport.rebuilding_video {
                        transport.seek_answer(&frame);
                    }
                    transport.show(frame);
                }
                if let Some(target) = transport.answered() {
                    transport.request_seek(target);
                } else {
                    transport.start_clock(cx);
                }
                true
            }
            (Action::Next, Ok(frame)) => {
                transport.outstanding = transport.outstanding.saturating_sub(1);
                transport.ended = frame.is_none();
                // One made for bounds that have since moved is not shown (see `dimensions`).
                if let Some(frame) = frame.filter(|frame| frame.bounds == transport.bounds) {
                    transport.queue.push_back(frame);
                }
                transport.refill();
                transport.schedule(cx);
                false
            }
        };
        if redraw {
            cx.request_redraw_all();
        }
    }

    pub(super) fn kick_thumbs(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.transport.play || self.closing.requested {
            self.thumbs.cancel();
            return;
        }
        if self.transport.seeking || self.transport.scrubbing || self.grab.is_some() {
            self.thumbs.suspend();
            return;
        }
        let State::Ready(clip) = &self.state else {
            return;
        };
        if self.transport.displayed.is_none() {
            return;
        }
        let Some(panel) = self.recording_rects(cx).panel else {
            return;
        };
        let frames = panel.lanes.frames;
        let track = clip.movie.video();
        let aspect = track
            .filter(|track| track.height > 0)
            .map_or(16. / 9., |track| track.width as f32 / track.height as f32);
        let proxy = self.item_sender(cx);
        let stopped = self.item_sender(cx);
        self.thumbs.advance(
            ((frames.w, frames.h), aspect, cx.scale()),
            clip.duration,
            &clip.keys,
            || {
                Worker::start_indexed(
                    clip.path.clone(),
                    Arc::clone(&clip.movie),
                    Arc::clone(&clip.keys),
                    move |reply| {
                        proxy(Msg::Thumb(reply));
                    },
                    move || {
                        stopped(Msg::ThumbStopped);
                    },
                )
            },
        );
    }

    /// A press on the timeline: a handle is taken, or the playhead goes there.
    fn press_timeline(&mut self, cx: &mut Cx<'_, Msg>, lanes: &Lanes, x: f32, y: f32) {
        let kept = self.transport.trim.range();
        let handle = lanes
            .handle_at(x, y, kept)
            .filter(|_| self.trim_gestures_allowed());
        if let Some(handle) = handle {
            if self.transport.play {
                self.transport.toggle(cx);
            }
            self.transport.trim.begin_drag();
            let edge = match handle {
                Handle::Start => kept.start,
                Handle::End => kept.end,
            };
            self.grab = Some(HandleGrab {
                handle,
                pointer: x,
                edge,
            });
        } else if lanes.seeks(x, y) {
            self.transport.scrubbing = true;
            self.transport.seek_latest(cx, lanes.t_of(x));
        }
    }

    /// The handle follows the pointer, snapped to a picture, and the preview shows the
    /// picture it would keep.
    pub(super) fn drag_handle(&mut self, cx: &mut Cx<'_, Msg>, lanes: &Lanes, x: f32) {
        let Some(grab) = self.grab else { return };
        let Some(frames) = frames_of(&self.state) else {
            return;
        };
        let handle = grab.handle;
        let t = grab.target(x, lanes.frames.w, self.transport.duration);
        let range = self.transport.trim.range();
        // The range keeps at least one picture, and the handle previews the picture it ends
        // up on, not the one under the pointer when it is held back.
        let (edge, limit) = match handle {
            Handle::Start => (
                frames.nearest(t).map_or(t, |p| frames.in_edge(p)),
                frames.latest_in(range.end),
            ),
            Handle::End => (frames.out_edge(t), frames.earliest_out(range.start)),
        };
        let (edge, limit) = if t == grab.edge {
            (t, Some(t))
        } else {
            (edge, limit)
        };
        self.transport.trim.drag(handle, edge, limit);
        let new_range = self.transport.trim.range();
        if range == new_range {
            return;
        }
        let shown = match handle {
            Handle::Start => new_range.start,
            Handle::End => frames.floor(new_range.end - 1).unwrap_or(new_range.end),
        };
        self.clear_export_result();
        self.transport.seek_latest(cx, shown);
        cx.request_redraw_all();
    }

    pub(super) fn release_handle(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.grab.take().is_some() {
            if self.transport.trim.end_drag() {
                self.edited(cx);
            }
            cx.request_redraw_all();
        }
    }
}

/// The box itself, `w` by `h` pixels fitted into `room` and centred, on whole logical pixels.
/// Never over 100 %.
fn fitted(room: Rect, (w, h): (u32, u32), scale: f32) -> Rect {
    let (w, h) = (w.max(1) as f32 / scale, h.max(1) as f32 / scale);
    let k = (room.w / w).min(room.h / h).clamp(0., 1.);
    let (w, h) = ((w * k).round(), (h * k).round());
    let x = (room.cx() - w / 2.).round();
    Rect::new(x, (room.cy() - h / 2.).round(), w, h)
}

pub(super) fn device_bounds(rect: Rect, scale: f32) -> (u32, u32) {
    (
        ((rect.right() * scale).round() - (rect.x * scale).round()).max(1.) as u32,
        ((rect.bottom() * scale).round() - (rect.y * scale).round()).max(1.) as u32,
    )
}

/// What lies on the stage.
#[derive(Clone, Copy)]
pub(super) enum Shown<'a> {
    /// The picture at the playhead, made for the preview's size.
    Frame(&'a Bitmap),
    /// The library's small picture in its place, at the size the picture will have.
    Small(&'a Image, (u32, u32)),
    /// Neither: what kind of capture it is, and why there is nothing to see.
    Nothing(&'static str, &'a str),
}

/// Draws a picture that was made for `preview` in its middle, lifted off the stage.
pub(super) fn paint_picture(p: &mut Painter, look: &Look, preview: Rect, picture: &Bitmap) {
    // Whole device pixels, so the picture is shown as it was made.
    let (x, y, right, bottom) = p.dev_rect(preview);
    let (w, h) = (picture.width as i32, picture.height as i32);
    let (x, y) = (x + (right - x - w) / 2, y + (bottom - y - h) / 2);
    let scale = p.scale;
    let logical = |v: i32| v as f32 / scale;
    let r = Rect::new(logical(x), logical(y), logical(w), logical(h));
    parts::lift(p, look, r);
    p.blit(picture, 0, h, x, y);
}

/// Draws the stage and what lies on it.
pub(super) fn draw_stage(p: &mut Painter, look: &Look, at: &RecordingRects, shown: Shown<'_>) {
    let pal = &look.pal;
    p.fill(at.stage, look.stage());
    let old = p.clip(at.stage);
    match shown {
        Shown::Frame(picture) => {
            paint_picture(p, look, at.preview, picture);
        }
        Shown::Small(image, size) => {
            let r = fitted(at.preview, size, p.scale);
            if r.w >= 1. && r.h >= 1. {
                parts::lift(p, look, r);
                p.image(&image.rgba, image.width, image.height, r, 0., 1.);
            }
        }
        Shown::Nothing(icon, words) => {
            let r = at.preview;
            let y = r.cy() - 24.;
            p.icon(icon, 32., r.cx(), y, pal.muted);
            let line = Rect::new(r.x, y + 28., r.w, 20.);
            p.text_center(Face::Ui, T_BODY, line, words, pal.muted);
        }
    }
    p.restore(old);
}

/// Draws the timeline panel on the card.
pub(super) fn draw_panel(p: &mut Painter, look: &Look, panel: &Panel, t: &Timeline<'_>) {
    let r = panel.rect;
    parts::hline(p, look.pal.line, r.x, r.y, r.w);
    timeline::draw(p, look, &panel.lanes, &panel.transport, t);
}

impl Shell {
    /// What the timeline is laid out for: the open recording, or the one that is opening as far
    /// as the library knows it, so that nothing jumps when it is open.
    pub(super) fn recording_shape(&self) -> Option<Shape> {
        let (length, sound) = match &self.state {
            State::Ready(clip) => (clip.duration, clip.facts.sound),
            State::Loading { .. } => {
                let capture = &self.current_entry()?.capture;
                if capture.kind != CaptureKind::Recording {
                    return None;
                }
                (capture.finished?.duration_ms as i64 * 10_000, true)
            }
            _ => return None,
        };
        Some(Shape {
            length,
            sound,
            words: self.timeline_words,
        })
    }

    /// The recording view's rectangles in the window as it is.
    pub(super) fn recording_rects(&self, cx: &Cx<'_, Msg>) -> RecordingRects {
        let (w, h) = cx.size();
        let shell = shell::shell(w, h, View::Recording, self.words);
        layout(&shell, self.notices.room(), self.recording_shape())
    }

    /// Lays the view out for the window as it is. `measure` answers the width of some words.
    pub(super) fn lay_recording(
        &mut self,
        s: &shell::ShellRects,
        measure: &mut dyn FnMut(Face, f32, &str) -> f32,
    ) {
        if self.view() != View::Recording {
            self.film = None;
            return;
        }
        let facts = self.state.clip().map(|clip| clip.facts).unwrap_or_default();
        let entry = self.current_entry().or(self.shown_from.as_ref());
        let about = entry.map_or_else(About::default, |entry| {
            let (known, file) = (captures::size(entry), facts.size);
            let size = if file.0 > 0 { file } else { known };
            About::of(entry, bar::today()).sized(size)
        });
        let from = self.menu.as_ref().and_then(|menu| menu.from);
        let can = self.can();
        let offer = Offer {
            starred: can.starred,
            drag: can.deliver,
            export: matches!(self.state, State::Ready(_) | State::Loading { .. }),
            opening: matches!(self.state, State::Loading { .. }),
            exporting: self.exporting.is_some(),
            more_open: from == Some(Hit::Do(Command::More)) || self.desk.details,
        };
        let wide = s.card.w >= ABOUT_WIDE;
        let content = bar_content(&about, &facts, self.recording_state(), wide, offer);
        self.film = Some(Laid {
            at: layout(s, self.notices.room(), self.recording_shape()),
            bar: Bar::layout(s.card, s.bar_x(), content, measure),
        });
    }

    /// The bar of the open view of one capture, and the stage under it.
    pub(super) fn capture_bar(&self) -> Option<(&Bar<Command>, Rect)> {
        let film = self.film.as_ref().map(|film| (&film.bar, film.at.stage));
        let desk = self.desk.laid.as_ref();
        film.or_else(|| desk.map(|laid| (&laid.bar, laid.at.stage)))
    }

    /// What the keyboard can be on in the view: the bar's buttons, then the transport's.
    pub(super) fn recording_items(&self) -> Vec<Hit> {
        let Some(film) = &self.film else {
            return Vec::new();
        };
        let bar = film.bar.parts().iter().filter(|(part, _)| part.enabled);
        let mut all: Vec<Hit> = bar.map(|(part, _)| Hit::Do(part.key)).collect();
        let shown = self.timeline();
        let controls = film.at.panel.map(|panel| panel.transport.controls());
        let controls = controls.into_iter().flatten().map(|(control, _)| control);
        let usable = controls.filter(|control| shown.enabled(*control));
        all.extend(usable.map(|control| Hit::Time(Spot::Control(control))));
        all
    }

    /// What the timeline shows now.
    fn timeline(&self) -> Timeline<'_> {
        let transport = &self.transport;
        let ready = matches!(self.state, State::Ready(_));
        let control = |hit: Option<Hit>| match hit {
            Some(Hit::Time(Spot::Control(control))) => Some(control),
            _ => None,
        };
        Timeline {
            head: transport
                .displayed
                .as_ref()
                .map_or(transport.position, |frame| frame.pts),
            kept: transport.trim.kept(),
            written: self.written.as_ref().map(|(_, written)| written),
            marks: transport.trim.marks(),
            tiles: self.thumbs.tiles(),
            peaks: self.outline.as_deref(),
            playing: transport.play,
            locked: !ready || self.closing.requested,
            hot: control(self.lit),
            held: control(self.held.map(|(hit, _)| hit)),
            ring: control(self.ring),
            hint: self.hint.as_deref(),
        }
    }

    /// Gives an event to the recording view. The shell, the info bars and the strip had it
    /// first. A capture that is opening or could not be opened has its bar and no timeline.
    pub(super) fn recording_event(&mut self, cx: &mut Cx<'_, Msg>, event: &Event) {
        let Some(film) = self.film.take() else {
            return;
        };
        self.film_event(cx, event, &film);
        // Laid out anew when the event is over, unless it opened another view.
        if self.film.is_none() && self.view() == View::Recording {
            self.film = Some(film);
        }
    }

    fn film_event(&mut self, cx: &mut Cx<'_, Msg>, event: &Event, film: &Laid) {
        let ready = matches!(self.state, State::Ready(_));
        let panel = film.at.panel.filter(|_| ready);
        match event {
            Event::PointerMove { x, y } => {
                let lanes = panel.as_ref().map(|panel| &panel.lanes);
                if self.grab.is_some() {
                    cx.set_cursor(Cursor::ResizeEw);
                    if let Some(lanes) = lanes {
                        self.drag_handle(cx, lanes, *x);
                    }
                } else if self.transport.scrubbing {
                    if let Some(lanes) = lanes {
                        self.transport.seek_latest(cx, lanes.t_of(*x));
                    }
                } else {
                    self.point_at(cx, film, panel.as_ref(), (*x, *y));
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
                let hit = self.film_hit(film, *x, *y);
                self.tip.press(hit);
                match hit {
                    Some(Hit::Do(Command::More)) => {
                        // Opened from the bar as it is laid out.
                        self.film = Some(Laid {
                            at: film.at,
                            bar: film.bar.clone(),
                        });
                        self.run(cx, Command::More);
                    }
                    Some(hit @ (Hit::Do(_) | Hit::Time(Spot::Control(_)))) => {
                        self.held = Some((hit, (*x, *y)));
                    }
                    _ => {
                        if let Some(panel) = panel.filter(|_| self.transport.duration > 0) {
                            self.press_timeline(cx, &panel.lanes, *x, *y);
                        }
                    }
                }
                cx.request_redraw_all();
            }
            Event::Press {
                x,
                y,
                button: Button::Right,
                ..
            } if !self.closing.requested => {
                if let Some(panel) = panel.filter(|panel| panel.lanes.seeks(*x, *y)) {
                    // "Here" is where the pointer is.
                    self.transport.seek_latest(cx, panel.lanes.t_of(*x));
                    self.timeline_menu(cx, (*x, *y));
                }
            }
            Event::Release {
                x,
                y,
                button: Button::Left,
            } => {
                if let Some((hit, _)) = self.held.take() {
                    if self.film_hit(film, *x, *y) == Some(hit) {
                        self.activate(cx, hit);
                    }
                    cx.request_redraw_all();
                } else if self.grab.is_some() {
                    self.release_handle(cx);
                    self.switch_if_saved(cx);
                } else if std::mem::take(&mut self.transport.scrubbing) {
                    if let Some(target) = self.transport.pending_seek.take() {
                        self.transport.seek(cx, target);
                    } else {
                        self.transport.start_clock(cx);
                    }
                    cx.request_redraw_all();
                }
            }
            Event::PressLost {
                button: Button::Left,
            } => {
                self.release_handle(cx);
                self.switch_if_saved(cx);
                self.held = None;
                if std::mem::take(&mut self.transport.scrubbing) {
                    self.transport.start_clock(cx);
                }
                cx.request_redraw_all();
            }
            Event::Key(k) if ready && !self.closing.requested => self.recording_key(cx, k),
            _ => {}
        }
    }

    /// What of the view is at a point.
    fn film_hit(&self, film: &Laid, x: f32, y: f32) -> Option<Hit> {
        if let Some(command) = film.bar.hit(x, y) {
            return Some(Hit::Do(command));
        }
        let kept = self.transport.trim.range();
        let spot = film.at.panel?.over(x, y, kept, self.transport.play)?.key;
        match spot {
            Spot::Control(control) if !self.timeline().enabled(control) => None,
            spot => Some(Hit::Time(spot)),
        }
    }

    /// The pointer is at a point of the view and holds nothing but perhaps a button.
    fn point_at(
        &mut self,
        cx: &mut Cx<'_, Msg>,
        film: &Laid,
        panel: Option<&Panel>,
        at: (f32, f32),
    ) {
        const DRAG_FROM: f32 = 6.;
        let (x, y) = at;
        if let Some((Hit::Do(Command::DragOut), from)) = self.held
            && (x - from.0).hypot(y - from.1) >= DRAG_FROM
        {
            self.held = None;
            self.run(cx, Command::DragOut);
        }
        let kept = self.transport.trim.range();
        let playing = self.transport.play;
        let over = film.bar.over(x, y).map(|over| Over {
            key: Hit::Do(over.key),
            text: over.text,
            anchor: over.anchor,
        });
        let over = over.or_else(|| {
            let over = panel?.over(x, y, kept, playing)?;
            Some(Over {
                key: Hit::Time(over.key),
                text: over.text,
                anchor: over.anchor,
            })
        });
        let lit = self.film_hit(film, x, y);
        self.hover(cx, lit, over, at);
        match lit {
            Some(Hit::Time(Spot::Handle(_))) => cx.set_cursor(Cursor::ResizeEw),
            Some(Hit::Do(Command::DragOut)) => cx.set_cursor(Cursor::Grab),
            _ => {}
        }
    }

    /// The timeline's menu, for the place the playhead is at.
    fn timeline_menu(&mut self, cx: &mut Cx<'_, Msg>, (x, y): (f32, f32)) {
        let trims = self.may_trim();
        let trim = &self.transport.trim;
        let in_cut = trim.resume_at(self.transport.current_pts()).is_some();
        let rows: Vec<MarkedItem<Pick>> = vec![
            Control::MarkFrom.row().enabled(trims).into(),
            Control::MarkTo.row().enabled(trims).into(),
            Control::Cut
                .row()
                .enabled(trims && trim.marked().is_some())
                .sep()
                .into(),
            Control::Restore.row().enabled(trims && in_cut).into(),
        ];
        self.show_menu(cx, rows, Place::At(x, y), None);
    }

    /// The menu key: the timeline's menu at the playhead.
    pub(super) fn recording_menu_key(&mut self, cx: &mut Cx<'_, Msg>) {
        if !matches!(self.state, State::Ready(_)) {
            return;
        }
        let panel = self.film.as_ref().and_then(|film| film.at.panel);
        if let Some(panel) = panel {
            let x = panel.lanes.x_of(self.transport.current_pts());
            self.timeline_menu(cx, (x, panel.lanes.frames.cy()));
        }
    }

    /// Does what a control of the timeline is for.
    pub(super) fn control(&mut self, cx: &mut Cx<'_, Msg>, control: Control) {
        if self.timeline().locked {
            return;
        }
        let trims = self.may_trim();
        match control {
            Control::Play => self.transport.toggle(cx),
            Control::Previous => self.step(cx, false),
            Control::Next => self.step(cx, true),
            Control::Cut if trims => self.cut_marked(cx),
            Control::Restore if trims => self.restore_cut(cx),
            Control::MarkFrom if trims => self.mark_cut(cx, Handle::Start),
            Control::MarkTo if trims => self.mark_cut(cx, Handle::End),
            _ => {}
        }
    }

    fn recording_key(&mut self, cx: &mut Cx<'_, Msg>, k: &KeyPress) {
        if k.name == Some(KeyName::Space) && !k.mods.ctrl && !k.mods.alt {
            if !k.repeat {
                self.transport.toggle(cx);
            }
            return;
        }
        if k.name == Some(KeyName::Char('c')) && k.mods.ctrl && k.mods.shift && !k.mods.alt {
            if !k.repeat {
                self.run(cx, Command::CopyFile);
            }
            return;
        }
        if k.mods.alt || !self.trim_gestures_allowed() {
            return;
        }
        let plain = !k.mods.ctrl && !k.mods.shift;
        let shift = k.mods.shift && !k.mods.ctrl;
        // A handle in hand is not disturbed by the keyboard.
        let free = self.grab.is_none();
        let once = !k.repeat && free;
        match k.name {
            Some(KeyName::Char('i')) if plain && once => self.mark(cx, Handle::Start),
            Some(KeyName::Char('o')) if plain && once => self.mark(cx, Handle::End),
            Some(KeyName::Char('i')) if shift && once => self.mark_cut(cx, Handle::Start),
            Some(KeyName::Char('o')) if shift && once => self.mark_cut(cx, Handle::End),
            Some(KeyName::Char('x')) if plain && once => self.cut_marked(cx),
            Some(KeyName::Char('x')) if shift && once => self.restore_cut(cx),
            Some(KeyName::Left) if !k.mods.ctrl && free => self.step(cx, false),
            Some(KeyName::Right) if !k.mods.ctrl && free => self.step(cx, true),
            Some(KeyName::Char('z')) if k.mods.ctrl && !k.mods.shift => self.undo(cx),
            Some(KeyName::Char('z')) if k.mods.ctrl && k.mods.shift => self.redo(cx),
            Some(KeyName::Char('y')) if k.mods.ctrl && !k.mods.shift => self.redo(cx),
            _ => {}
        }
    }

    /// Esc in the recording view: forgets the marks of a piece to cut and what was said about
    /// them. False when there was neither, so the key goes on to the window.
    pub(super) fn recording_steps_back(&mut self, cx: &mut Cx<'_, Msg>) -> bool {
        if !matches!(self.state, State::Ready(_)) {
            return false;
        }
        let marked = self.transport.trim.marks() != (None, None);
        self.transport.trim.clear_marks();
        let said = self.hint.take().is_some();
        if marked || said {
            cx.request_redraw_all();
        }
        marked || said
    }

    /// Draws the recording view on the card, and what stands in for a capture that is opening
    /// or could not be opened.
    pub(super) fn draw_recording(&self, p: &mut Painter, opening: Option<bar::Progress>) {
        let Some(Laid { at, bar }) = &self.film else {
            return;
        };
        let look = &self.look;
        let entry = self.current_entry();
        let small = self.id.and_then(|id| self.history.picture(id));
        let size = self.state.clip().map_or_else(
            || entry.map(|e| (e.capture.width, e.capture.height)),
            |clip| Some(clip.facts.size),
        );
        let shown = if let Some(frame) = &self.transport.displayed {
            Shown::Frame(&frame.picture)
        } else if let (Some(image), Some(size)) = (small, size) {
            Shown::Small(image, size)
        } else {
            let words = match &self.state {
                State::Loading { .. } | State::Ready(_) => "",
                _ => "Nothing to show",
            };
            Shown::Nothing(parts::icons::VIDEO, words)
        };
        draw_stage(p, look, at, shown);
        if let Some(panel) = &at.panel {
            draw_panel(p, look, panel, &self.timeline());
        }
        let command = |hit: Option<Hit>| match hit {
            Some(Hit::Do(command)) => Some(command),
            _ => None,
        };
        let exporting = self.exporting.as_ref();
        let done = exporting.map(|_| bar::Progress::Done(f32::from(self.export_progress) / 100.));
        let state = bar::State {
            hover: command(self.lit),
            pressed: command(self.held.map(|(hit, _)| hit)),
            focus: command(self.ring),
            picture: small,
            progress: done.or(opening),
        };
        bar.draw(p, look, &state);
    }
}

const PLAYHEAD: &str = "playhead";
const RESULT: &str = "trim-result";
const BAR: &str = "recording";
const EXPORT: &str = "export-progress";

fn command_name(command: Command) -> String {
    format!("bar-{command:?}")
}

fn control_name(control: Control) -> String {
    format!("transport-{control:?}")
}

fn handle_name(handle: Handle) -> String {
    format!("trim-{handle:?}")
}

/// A time on the timeline as a slider, in seconds.
fn time_slider(label: &str, author: &str, r: Rect, t: i64, length: i64) -> Node {
    let mut node = Node::new(Role::Slider);
    node.set_label(label);
    node.set_author_id(author);
    node.set_bounds(a11y::bounds(r));
    node.set_min_numeric_value(0.);
    node.set_max_numeric_value(length as f64 / TICKS_PER_SECOND);
    node.set_numeric_value(t as f64 / TICKS_PER_SECOND);
    node.set_value(timeline::clock(t));
    for action in [Ask::SetValue, Ask::Increment, Ask::Decrement] {
        node.add_action(action);
    }
    node
}

impl Shell {
    /// The view's part of the accessibility tree, from the rectangles it is drawn in.
    pub(super) fn recording_nodes(&self, tree: &mut a11y::Tree) -> Vec<NodeId> {
        let Some(film) = &self.film else {
            return Vec::new();
        };
        let mut children = Vec::new();
        let mut add = |tree: &mut a11y::Tree, author: &str, node| {
            let id = a11y::id(author);
            tree.add(id, node);
            children.push(id);
        };
        let words = a11y::live_text(&film.bar.words(), BAR, film.bar.words_rect());
        add(tree, BAR, words);
        for (part, r) in film.bar.parts() {
            let author = command_name(part.key);
            let node = if part.key == Command::More {
                a11y::menu_button(&part.name, &author, *r, part.open, !part.enabled)
            } else {
                a11y::button(&part.name, &author, *r, !part.enabled)
            };
            add(tree, &author, node);
        }
        if let Some(exporting) = &self.exporting {
            let share = f32::from(self.export_progress) / 100.;
            let live = !exporting.load(Ordering::Relaxed);
            let node = a11y::progress("Export", EXPORT, film.bar.rect(), live.then_some(share));
            add(tree, EXPORT, node);
        }
        let Some(panel) = film.at.panel else {
            return children;
        };
        let shown = self.timeline();
        for (control, r) in panel.transport.controls() {
            let author = control_name(control);
            let (name, _) = control.face(shown.playing);
            let off = !shown.enabled(control);
            add(tree, &author, a11y::button(name, &author, r, off));
        }
        if shown.locked {
            return children;
        }
        let (lanes, kept) = (&panel.lanes, self.transport.trim.range());
        let length = lanes.length;
        let head = time_slider("Playhead", PLAYHEAD, lanes.ruler, shown.head, length);
        add(tree, PLAYHEAD, head);
        for (handle, name, t) in [
            (Handle::Start, "Start of the trim", kept.start),
            (Handle::End, "End of the trim", kept.end),
        ] {
            let author = handle_name(handle);
            let r = lanes.handle(handle, kept);
            add(tree, &author, time_slider(name, &author, r, t, length));
        }
        let words = timeline::summary_words(&shown, length);
        add(tree, RESULT, a11y::live_text(&words, RESULT, lanes.summary));
        children
    }

    /// A screen reader acted on a node of the timeline. Returns whether it was one.
    pub(super) fn recording_action(
        &mut self,
        cx: &mut Cx<'_, Msg>,
        request: &ActionRequest,
    ) -> bool {
        let target = request.target_node;
        let Some(film) = &self.film else {
            return false;
        };
        let mut parts = film.bar.parts().iter();
        let part = parts.find(|(part, _)| target == a11y::id(&command_name(part.key)));
        if let Some((part, _)) = part {
            let (key, enabled) = (part.key, part.enabled);
            if request.action == Ask::Click && enabled && !self.closing.requested {
                self.run(cx, key);
            }
            return true;
        }
        if !matches!(self.state, State::Ready(_)) {
            return false;
        }
        let handles = [Handle::Start, Handle::End];
        let handle = handles
            .into_iter()
            .find(|handle| target == a11y::id(&handle_name(*handle)));
        let control = [
            Control::Previous,
            Control::Play,
            Control::Next,
            Control::Cut,
            Control::Restore,
        ]
        .into_iter()
        .find(|control| target == a11y::id(&control_name(*control)));
        if handle.is_none() && control.is_none() && target != a11y::id(PLAYHEAD) {
            return false;
        }
        if self.closing.requested {
            return true;
        }
        if let Some(control) = control {
            if request.action == Ask::Click && self.timeline().enabled(control) {
                self.control(cx, control);
            }
            return true;
        }
        let to = match (request.action, &request.data) {
            (Ask::SetValue, Some(ActionData::NumericValue(seconds))) => {
                Some((seconds * TICKS_PER_SECOND) as i64)
            }
            _ => None,
        };
        let forward = match request.action {
            Ask::Increment => Some(true),
            Ask::Decrement => Some(false),
            _ => None,
        };
        match (handle, to, forward) {
            (None, Some(t), _) => self.transport.seek_latest(cx, t),
            (None, None, Some(forward)) => self.step(cx, forward),
            (Some(handle), Some(t), _) if self.may_trim() => self.mark_at(cx, handle, t),
            (Some(handle), None, Some(forward)) if self.may_trim() => {
                self.step_handle(cx, handle, forward);
            }
            _ => {}
        }
        true
    }

    fn may_trim(&self) -> bool {
        self.trim_gestures_allowed() && self.grab.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shell::Words;

    const SIZES: [(f32, f32); 6] = [
        (560., 360.),
        (640., 520.),
        (720., 599.),
        (720., 600.),
        (1120., 740.),
        (1720., 960.),
    ];

    fn shape(sound: bool) -> Option<Shape> {
        Some(Shape {
            length: 410_000_000,
            sound,
            words: timeline::Words::default(),
        })
    }

    #[test]
    fn the_views_parts_stay_on_the_card_and_apart_at_every_size() {
        for (w, h) in SIZES {
            for notices in [0., 80., 2000.] {
                for shape in [shape(true), shape(false), None] {
                    let s = shell::shell(w, h, View::Recording, Words::default());
                    let at = layout(&s, notices, shape);
                    assert_eq!(at.content.bottom(), h);
                    assert_eq!(at.stage.y, at.content.y);
                    assert!(at.preview.w >= 0. && at.preview.h >= 0.);
                    let Some(panel) = at.panel else {
                        assert_eq!(at.stage, at.content);
                        continue;
                    };
                    assert_eq!(panel.rect.y, at.stage.bottom());
                    assert_eq!(panel.rect.bottom(), h);
                    assert_eq!(
                        panel.lanes.sound.is_some(),
                        h >= 600. && shape.unwrap().sound
                    );
                    if notices == 0. {
                        assert!(at.preview.h >= 80., "{w} {h}: {:?}", at.preview);
                        assert!(at.preview.y >= at.stage.y + S3);
                        assert!(at.preview.bottom() <= at.stage.bottom() - S3);
                    }
                }
            }
        }
        let s = shell::shell(1120., 740., View::Recording, Words::default());
        let (under, plain) = (layout(&s, 80., None), layout(&s, 0., None));
        assert_eq!(under.preview.y, plain.preview.y + 80.);
        assert_eq!(under.preview.bottom(), plain.preview.bottom());
    }

    #[test]
    fn every_part_of_the_timeline_says_what_it_is_and_its_key() {
        let s = shell::shell(1120., 740., View::Recording, Words::default());
        let at = layout(&s, 0., shape(true));
        let panel = at.panel.unwrap();
        let kept = Range {
            start: 26_000_000,
            end: 378_000_000,
        };
        let text = |r: Rect, playing| panel.over(r.cx(), r.cy(), kept, playing).unwrap().text;
        for (control, r) in panel.transport.controls() {
            for playing in [false, true] {
                let (name, key) = control.face(playing);
                assert_eq!(text(r, playing), format!("{name} \u{b7} {key}"));
            }
        }
        assert_eq!(text(panel.transport.play, true), "Pause \u{b7} Space");
        let end = panel.lanes.handle(Handle::End, kept);
        assert_eq!(text(end, false), "End here \u{b7} O");
        assert!(text(panel.lanes.summary, false).contains("key frame"));
        let lane = panel.lanes.frames;
        assert_eq!(panel.over(lane.cx(), lane.cy(), kept, false), None);
    }

    #[test]
    fn a_picture_is_fitted_whole_and_never_enlarged() {
        let room = Rect::new(150., 100., 800., 400.);
        let wide = fitted(room, (1920, 1080), 1.);
        assert_eq!((wide.h, wide.w), (400., 711.));
        assert!((wide.cx() - room.cx()).abs() <= 1.);
        assert_eq!(fitted(room, (320, 200), 1.).w, 320.);
        assert_eq!(fitted(room, (320, 200), 2.).w, 160.);
        assert_eq!(fitted(Rect::new(0., 0., 0., 0.), (320, 200), 1.).w, 0.);
    }

    fn harbour() -> (About, load::Facts) {
        let facts = load::Facts {
            size: (1920, 1080),
            rate: Some(60),
            codec: "H.264",
            hdr: true,
            bytes: 50_541_363,
            sound: true,
        };
        let about = About {
            title: "Harbour walk.mp4".into(),
            program: "Reel".into(),
            day: "Today".into(),
            clock: "11:15".into(),
            size: Some(facts.size),
        };
        (about, facts)
    }

    #[test]
    fn the_bar_says_what_the_recording_is_and_ends_in_one_way_out() {
        let (about, facts) = harbour();
        let ready = Offer {
            drag: true,
            export: true,
            ..Default::default()
        };
        let content =
            |state: &str, wide, offer| bar_content(&about, &facts, state.to_owned(), wide, offer);
        let long = "Reel \u{b7} Today 11:15 \u{b7} 1920 \u{d7} 1080 \u{b7} 60 fps \u{b7} H.264 \u{b7} HDR \u{b7} 48.2 MB";
        assert_eq!(content("", true, ready).meta, long);
        assert_eq!(
            content("", false, ready).meta,
            "Reel \u{b7} 11:15 \u{b7} 48.2 MB"
        );
        let primary = |offer| {
            let parts = content("", true, offer).parts.into_iter();
            let art = |part: bar::Part<Command>| (part.name, part.art, part.enabled);
            let mut buttons = parts.map(art).filter_map(|(name, art, enabled)| match art {
                bar::Art::Button { kind, .. } => Some((name, kind, enabled)),
                _ => None,
            });
            let button = buttons.next();
            assert_eq!(buttons.next(), None);
            button
        };
        use button::Kind::{Primary, Secondary};
        assert_eq!(primary(ready), Some(("Export".into(), Primary, true)));
        let opening = Offer {
            opening: true,
            ..ready
        };
        assert_eq!(primary(opening), Some(("Export".into(), Primary, false)));
        let exporting = Offer {
            exporting: true,
            ..ready
        };
        assert_eq!(primary(exporting), Some(("Cancel".into(), Secondary, true)));
        assert_eq!(primary(Offer::default()), None);
        let busy = content("Exporting\u{2026} 62 %", true, exporting);
        assert_eq!(
            (busy.meta.as_str(), busy.state.as_str()),
            ("", "Exporting\u{2026} 62 %")
        );
    }

    /// Reads a sample picture as the decoder would give it for `size`; a plain ramp without one.
    fn sample(name: &str, (w, h): (u32, u32)) -> Bitmap {
        let dir = std::env::var("MDCAP_SAMPLES").unwrap_or_default();
        let picture = std::fs::read(Path::new(&dir).join(name))
            .ok()
            .and_then(|png| mdshared_text::decode_png_rgba(&png))
            .and_then(|(rgba, width, height)| {
                let image = Image::new(width, height, rgba)?;
                // To the size itself: a pixel of the ratio's rounding does not matter here.
                image.scaled(w.min(width), h.min(height))
            });
        let mut bitmap = Bitmap::new(w, h);
        if let Some(image) = picture {
            bitmap = Bitmap::new(image.width, image.height);
            let from = image.rgba.as_chunks::<4>().0;
            let to = bitmap.pixels.as_chunks_mut::<4>().0;
            for (to, from) in to.iter_mut().zip(from) {
                *to = [from[2], from[1], from[0], 255];
            }
        } else {
            for (i, pixel) in bitmap.pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let shade = (i as u32 % w * 160 / w) as u8;
                *pixel = [90, 60 + shade / 2, 40 + shade, 255];
            }
        }
        bitmap
    }

    /// Sound that looks like speech: syllables that die away, a pause now and then, a quiet
    /// stretch.
    fn speech() -> Peaks {
        let mut seed = 0x2545_f491_u32;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed >> 8) as f32 / 16_777_216.
        };
        let mut builder = mdshared_ui::waveform::PeakBuilder::new(1);
        let (mut loud, mut next, mut pause) = (0_f32, 0, 0);
        for i in 0..8200 {
            if i >= next {
                let quiet = if (3280..4350).contains(&i) { 0.22 } else { 1. };
                if i >= pause {
                    loud = loud.max((0.22 + 0.78 * random() * random().sqrt()) * quiet);
                }
                next = i + 17 + (random() * 80.) as usize;
                if random() < 0.07 {
                    pause = i + 80 + (random() * 200.) as usize;
                }
            }
            loud *= 0.982;
            let s = (loud + 0.025) * (0.55 + 0.45 * random());
            builder.push_interleaved(&[-s, s * (0.8 + 0.2 * random())], 2);
        }
        builder.finish()
    }

    /// Draws the whole view, which no machine without a decoder can show, for a person to look
    /// at: `MDCAP_SPECIMEN=dir MDCAP_SAMPLES=dir cargo test -p mdcap-app specimen -- --ignored`.
    #[test]
    #[ignore = "writes pictures for a person to look at"]
    fn specimen_of_the_recording_view() {
        let out = std::env::var("MDCAP_SPECIMEN").unwrap_or_else(|_| "specimen".into());
        std::fs::create_dir_all(&out).unwrap();
        let at = |s: f64| (s * TICKS_PER_SECOND) as i64;
        let range = |start, end| Range {
            start: at(start),
            end: at(end),
        };
        let length = at(41.);
        let whole = [range(0., 41.)];
        let trimmed = [range(2.6, 17.5), range(21.3, 37.8)];
        let written = |runs: &[Range], bytes| timeline::Written {
            runs: runs.iter().map(|r| (r.start, r.end)).collect(),
            bytes,
        };
        let peaks = speech();
        let (about, facts) = harbour();
        let small = {
            let picture = sample("frame065.png", (248, 144));
            let mut rgba = picture.pixels.clone();
            for pixel in rgba.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
            Image::new(picture.width, picture.height, rgba).unwrap()
        };
        // Only the pictures whose names hold MDCAP_ONLY, when it is set.
        let only = std::env::var("MDCAP_ONLY").unwrap_or_default();
        let mut made: std::collections::HashMap<(usize, (u32, u32)), Bitmap> = Default::default();
        for (theme, dark) in [("light", false), ("dark", true)] {
            for (w, h) in [(1120., 740.), (1720., 960.), (640., 520.), (560., 360.)] {
                let look = Look::new(dark);
                for state in [
                    "trimmed",
                    "exporting",
                    "whole",
                    "early",
                    "marking",
                    "opening",
                    "silent",
                    "missing",
                ] {
                    let name = format!("{state}-{w}x{h}-{theme}.png");
                    if !name.contains(&only) {
                        continue;
                    }
                    let mut gfx = Gfx::new();
                    let mut bitmap = Bitmap::new(w as u32, h as u32);
                    let mut p = Painter::new(&mut bitmap, &mut gfx, 1.);
                    let s = shell::shell(w, h, View::Recording, shell::Words::measure(&mut p));
                    let opening = state == "opening";
                    let shape = (state != "missing").then(|| Shape {
                        length,
                        sound: state != "silent",
                        words: timeline::Words::measure(&mut p),
                    });
                    let mut notices = Notices::default();
                    let mut wanted = Vec::new();
                    if state == "missing" {
                        let mut shell = Shell::new(None, Ok(PathBuf::new()), look);
                        shell.state = State::Unfinished;
                        wanted = shell.recording_notices();
                    } else if state == "early" {
                        let mut shell = Shell::new(None, Ok(PathBuf::new()), look);
                        shell.exported = Some(trimming::Exported::Done(PathBuf::from(
                            "Harbour walk (trimmed).mp4",
                        )));
                        shell.state = State::Empty;
                        wanted = shell.recording_notices();
                    }
                    let content = layout(&s, 0., shape).content;
                    notices.place(wanted, content, 1., |lay| lay(&mut p));
                    let at_ = layout(&s, notices.room(), shape);
                    p.fill(Rect::new(0., 0., w, h), look.chrome());
                    shell::draw_card(&mut p, &look, &s);
                    if let Some(left) = s.left {
                        shell::draw_library_row(&mut p, &look, left, 214, false);
                    }
                    let fit = fitted(at_.preview, facts.size, 1.);
                    let bounds = device_bounds(fit, 1.);
                    let frame = sample("frame065.png", bounds);
                    let size = facts.size;
                    let shown = match state {
                        "opening" => Shown::Small(&small, size),
                        "missing" => Shown::Nothing(parts::icons::VIDEO, "Nothing to show"),
                        _ => Shown::Frame(&frame),
                    };
                    draw_stage(&mut p, &look, &at_, shown);
                    if let Some(panel) = &at_.panel {
                        let r = panel.lanes.frames;
                        let (count, size) = strip::tile_layout((r.w, r.h), 16. / 9., 1.);
                        let tiles: Vec<Option<Bitmap>> = (0..count)
                            .map(|i| {
                                let n = 30 + 60 * i / count;
                                let picture = made.entry((n, size));
                                let make = || sample(&format!("frame{n:03}.png"), size);
                                Some(picture.or_insert_with(make).clone())
                            })
                            .collect();
                        let kept: &[Range] = match state {
                            "whole" | "opening" | "silent" => &whole,
                            _ => &trimmed,
                        };
                        let early = [range(1.2, 17.5), range(20., 37.8)];
                        let written = match state {
                            "early" => written(&early, 40_600_000),
                            _ => written(kept, 38_797_312),
                        };
                        let marks = match state {
                            "marking" => (Some(at(27.)), None),
                            "trimmed" | "exporting" => (Some(at(27.)), Some(at(30.2))),
                            _ => (None, None),
                        };
                        let view = Timeline {
                            head: at(if state == "early" { 19. } else { 14.2 }),
                            kept,
                            written: Some(&written),
                            marks,
                            tiles: if opening { &[] } else { &tiles },
                            peaks: (!opening).then_some(&peaks),
                            playing: state == "whole",
                            locked: opening,
                            hot: None,
                            held: None,
                            ring: None,
                            hint: (state == "marking").then_some("Now mark its end: Shift+O"),
                        };
                        draw_panel(&mut p, &look, panel, &view);
                    }
                    let words = match state {
                        "exporting" => "Exporting\u{2026} 62 %",
                        "opening" => "Opening\u{2026}",
                        _ => "",
                    };
                    let wide = s.card.w >= ABOUT_WIDE;
                    let offer = Offer {
                        drag: state != "missing",
                        export: state != "missing",
                        opening,
                        exporting: state == "exporting",
                        ..Default::default()
                    };
                    let content = bar_content(&about, &facts, words.into(), wide, offer);
                    let bar = bar::Bar::layout(s.card, s.bar_x(), content, |face, size, words| {
                        p.measure(face, size, words)
                    });
                    let progress = match state {
                        "exporting" => Some(bar::Progress::Done(0.62)),
                        "opening" => Some(bar::Progress::Running(Some(0.55))),
                        _ => None,
                    };
                    let bar_state = bar::State {
                        picture: Some(&small),
                        progress,
                        ..Default::default()
                    };
                    bar.draw(&mut p, &look, &bar_state);
                    notices.draw(&mut p, &look);
                    shell::draw_controls(&mut p, &look, &s, &Default::default());
                    bitmap.write_png(&Path::new(&out).join(name)).unwrap();
                }
            }
        }
    }
}
