//! The recording view: the preview, the strip of frames and what the pointer does on them.

use super::*;
use super::{look::*, parts, trimming::frames_of};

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

/// How close to a handle a press takes it, in logical pixels.
pub(super) const HANDLE_GRAB: f32 = 8.;
pub(super) const HANDLE_W: f32 = 10.;
/// Where the recording view's parts are on the card.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RecordingRects {
    /// The recording's name, in the command bar's place.
    pub title: Rect,
    pub export: Rect,
    /// Everything under the bar down to the card's bottom: the info bars and the view.
    pub content: Rect,
    /// The well the preview lies in.
    pub stage: Rect,
    /// The box the picture is made to fit; the decoder is given its size.
    pub preview: Rect,
    /// The frames. Its ends are where the scrubber's thumb is at the start and at the end, so
    /// both read the same time at an x.
    pub frames: Rect,
    pub play: Rect,
    pub timeline: Rect,
    pub time: Rect,
}

/// The room at the card's bottom for the frames, the transport row and the line of hints.
const PANEL_H: f32 = 146.;

/// Lays the recording view out on the card, with `notices` of the content's top taken by info
/// bars. The picture is fitted under them.
pub(super) fn layout(s: &shell::ShellRects, notices: f32) -> RecordingRects {
    let card = s.card;
    let bar = shell::bar(card);
    let content = shell::under(card, bar);
    let (x, right) = (card.x + S6, card.right() - S6);
    let export = Rect::new(right - 96., bar.cy() - 16., 96., 32.);
    let title_x = s.bar_x();
    let bottom = (card.bottom() - PANEL_H).max(content.y);
    let top = (content.y + notices).min(bottom);
    let preview = Rect::new(
        x,
        top + S6,
        (right - x).max(0.),
        (bottom - top - 2. * S6).max(0.),
    );
    let y = card.bottom() - 63.;
    let timeline = Rect::new(card.x + 123., y, (card.w - 304.).max(0.), 34.);
    let inset = slider::THUMB / 2.;
    RecordingRects {
        title: Rect::new(title_x, bar.y, (export.x - S3 - title_x).max(0.), bar.h),
        export,
        content,
        stage: Rect::new(content.x, content.y, content.w, bottom - content.y),
        preview,
        frames: Rect::new(
            timeline.x + inset,
            y - 8. - strip::STRIP_H,
            (timeline.w - 2. * inset).max(0.),
            strip::STRIP_H,
        ),
        play: Rect::new(x, y, 84., 34.),
        timeline,
        time: Rect::new(card.right() - 168., y, 144., 34.),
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
        if self.transport.seeking || self.transport.slider.dragging() || self.grab.is_some() {
            self.thumbs.suspend();
            return;
        }
        let State::Ready(clip) = &self.state else {
            return;
        };
        if self.transport.displayed.is_none() {
            return;
        }
        let frames = self.recording_rects(cx).frames;
        let track = clip.movie.video();
        let aspect = track
            .filter(|track| track.height > 0)
            .map_or(16. / 9., |track| track.width as f32 / track.height as f32);
        let proxy = self.item_sender(cx);
        let stopped = self.item_sender(cx);
        self.thumbs.advance(
            (frames.w, aspect, cx.scale()),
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

    /// A press on the strip: a handle is taken, or the play position jumps there.
    pub(super) fn press_strip(
        &mut self,
        cx: &mut Cx<'_, Msg>,
        strip: Rect,
        timeline: Rect,
        x: f32,
        y: f32,
    ) {
        let kept = self.transport.trim.range();
        let at = |t: i64| strip.x + strip.w * (t as f64 / self.transport.duration as f64) as f32;
        let (start, end) = (at(kept.start), at(kept.end));
        let near = |hx: f32| {
            (x - hx).abs() <= HANDLE_GRAB && y >= strip.y - 6. && y <= strip.bottom() + 6.
        };
        let handle = match (near(start), near(end)) {
            (true, true) => Some(if x <= start {
                Handle::Start
            } else {
                Handle::End
            }),
            (true, false) => Some(Handle::Start),
            (false, true) => Some(Handle::End),
            _ => None,
        };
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
        } else if strip.contains(x, y) {
            self.transport.slider.press(timeline, x, timeline.cy());
            self.transport.seek_thumb(cx);
        }
    }

    /// The handle follows the pointer, snapped to a picture, and the preview shows the
    /// picture it would keep.
    pub(super) fn drag_handle(&mut self, cx: &mut Cx<'_, Msg>, strip: Rect, x: f32) {
        let Some(grab) = self.grab else { return };
        let Some(frames) = frames_of(&self.state) else {
            return;
        };
        let handle = grab.handle;
        let t = grab.target(x, strip.w, self.transport.duration);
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

impl Shell {
    pub(super) fn draw_strip(&self, p: &mut Painter, strip: Rect, h: f32) {
        let pal = self.look.pal;
        let transport = &self.transport;
        if transport.duration <= 0 || strip.w <= 0. {
            self.draw_footer(p, strip, h, String::new);
            return;
        }
        let at = |t: i64| strip.x + strip.w * (t as f64 / transport.duration as f64) as f32;
        p.fill(strip, self.look.stage());
        let tiles = self.thumbs.tiles();
        let clip = p.clip(strip);
        if !tiles.is_empty() {
            let cell = strip.w / tiles.len() as f32;
            for (i, tile) in tiles.iter().enumerate() {
                let (Some(picture), cell) = (
                    tile,
                    Rect::new(strip.x + i as f32 * cell, strip.y, cell, strip.h),
                ) else {
                    continue;
                };
                let (x, y, right, bottom) = p.dev_rect(cell);
                let (pw, ph) = (picture.width as i32, picture.height as i32);
                let inner = p.clip(cell);
                p.blit(
                    picture,
                    0,
                    ph,
                    x + (right - x - pw) / 2,
                    y + (bottom - y - ph) / 2,
                );
                p.restore(inner);
            }
        }
        let kept = transport.kept();
        let (start, end) = (at(kept.start), at(kept.end));
        let pieces = transport.trim.kept();
        // What export writes: each kept piece from its preceding keyframe.
        let actual: Option<Vec<(i64, i64)>> = if transport.trim.is_full() {
            Some(vec![(0, transport.duration)])
        } else {
            let wanted: Vec<(i64, i64)> = pieces.iter().map(|r| (r.start, r.end)).collect();
            self.state.clip().and_then(|c| {
                c.boundaries
                    .resolve(&wanted)
                    .ok()
                    .map(|runs| runs.iter().map(|&(_, _, a, b)| (a, b)).collect())
            })
        };
        // What is trimmed away is dimmed: before the first piece, between pieces and after
        // the last.
        let shown: Vec<(f32, f32)> = match &actual {
            Some(runs) => runs.iter().map(|&(a, b)| (at(a), at(b))).collect(),
            None => pieces.iter().map(|r| (at(r.start), at(r.end))).collect(),
        };
        let mut from = strip.x;
        for &(a, b) in &shown {
            let cut = Rect::new(from, strip.y, a - from, strip.h);
            if cut.w > 0. {
                p.fill_a(cut, self.look.card(), 0.78);
            }
            from = from.max(b);
        }
        let tail = Rect::new(from, strip.y, strip.right() - from, strip.h);
        if tail.w > 0. {
            p.fill_a(tail, self.look.card(), 0.78);
        }
        p.restore(clip);
        for r in pieces {
            let (a, b) = (at(r.start), at(r.end));
            p.fill(Rect::new(a, strip.y - 2., (b - a).max(0.), 2.), pal.accent);
            p.fill(
                Rect::new(a, strip.bottom(), (b - a).max(0.), 2.),
                pal.accent,
            );
        }
        for x in [start, end] {
            let handle = Rect::new(x - HANDLE_W / 2., strip.y - 4., HANDLE_W, strip.h + 8.);
            p.rbox(handle, 3., pal.accent);
            p.rbox(
                Rect::new(handle.cx() - 1., handle.cy() - 8., 2., 16.),
                1.,
                pal.on_accent,
            );
        }
        if let Some(runs) = &actual {
            for &(snapped, _) in runs {
                p.fill(
                    Rect::new(at(snapped) - 1., strip.y - 4., 2., strip.h + 8.),
                    pal.warn,
                );
            }
        }
        // The marks of a piece about to be cut, as brackets under the strip.
        let marks = transport.trim.marks();
        for (mark, inward) in [(marks.0, 1.), (marks.1, -1.)] {
            let Some(t) = mark else { continue };
            let x = at(t);
            p.fill(Rect::new(x - 1., strip.bottom() + 2., 2., 6.), pal.warn);
            let (lo, hi) = if inward > 0. {
                (x, x + 6.)
            } else {
                (x - 6., x)
            };
            p.fill(Rect::new(lo, strip.bottom() + 6., hi - lo, 2.), pal.warn);
        }
        if let Some(piece) = transport.trim.marked() {
            let (a, b) = (at(piece.start), at(piece.end));
            p.fill(
                Rect::new(a, strip.bottom() + 6., (b - a).max(0.), 2.),
                pal.warn,
            );
        }
        let head = transport
            .displayed
            .as_ref()
            .map_or(transport.position, |frame| frame.pts);
        p.fill(
            Rect::new(at(head) - 1., strip.y - 6., 2., strip.h + 12.),
            pal.text,
        );
        self.draw_footer(p, strip, h, || match actual.as_deref() {
            None | Some([]) => "No decodable frames in this range".into(),
            Some([(a, b)]) => format!(
                "Export: {:.3} to {:.3} s (preceding keyframe; audio uses whole packets)",
                *a as f64 / TICKS_PER_SECOND,
                *b as f64 / TICKS_PER_SECOND
            ),
            Some(runs) => {
                let total: i64 = runs.iter().map(|(a, b)| b - a).sum();
                format!(
                    "Export: {} pieces, {:.3} s (each from its preceding keyframe; audio uses whole packets)",
                    runs.len(),
                    total as f64 / TICKS_PER_SECOND
                )
            }
        });
    }

    pub(super) fn footer_status(&self) -> Option<String> {
        if let Some(error) = &self.save_error {
            Some(error.clone())
        } else if self.next_item.is_some() && self.save.status == SaveStatus::Saving {
            Some("Saving trim before switching…".into())
        } else if self.closing.waiting_for_save(&self.save) {
            Some("Saving trim before closing…".into())
        } else if let Some(cancel) = &self.exporting {
            let status = if cancel.load(Ordering::Relaxed) {
                "Cancelling export…".into()
            } else if let Some(note) = &self.export_note {
                note.clone()
            } else {
                format!("Exporting {}% — press Cancel to stop", self.export_progress)
            };
            Some(status)
        } else {
            self.note.clone().or_else(|| self.export_note.clone())
        }
    }

    pub(super) fn draw_footer(
        &self,
        p: &mut Painter,
        strip: Rect,
        h: f32,
        idle: impl FnOnce() -> String,
    ) {
        let pal = self.look.pal;
        let status = self.footer_status();
        let warn = status.is_some();
        let line = status.unwrap_or_else(idle);
        let offer_force = self.save_error.is_some()
            && self.save.status != SaveStatus::Saved
            && !self.closing.force_trim;
        p.text(
            Face::Ui,
            12.,
            strip.x - slider::THUMB / 2.,
            h - if offer_force { 25. } else { 14. },
            &line,
            if warn { pal.warn } else { pal.muted },
            (strip.w + slider::THUMB).max(0.),
        );
        if offer_force {
            p.text(
                Face::Ui,
                12.,
                strip.x - slider::THUMB / 2.,
                h - 11.,
                "Ctrl+Shift+W closes without waiting for the trim to save.",
                pal.warn,
                (strip.w + slider::THUMB).max(0.),
            );
        }
    }
}

pub(super) fn device_bounds(rect: Rect, scale: f32) -> (u32, u32) {
    (
        ((rect.right() * scale).round() - (rect.x * scale).round()).max(1.) as u32,
        ((rect.bottom() * scale).round() - (rect.y * scale).round()).max(1.) as u32,
    )
}

pub(super) fn draw_preview(
    p: &mut Painter,
    look: &Look,
    preview: Rect,
    state: &State,
    frame: Option<&Frame>,
) {
    if let Some(frame) = frame {
        paint_picture(p, look, preview, &frame.picture);
        return;
    }
    let pal = &look.pal;
    let (message, detail) = match state {
        State::Loading { slow: false } => ("Opening capture".to_string(), String::new()),
        State::Loading { slow: true } => ("Still opening capture…".to_string(), String::new()),
        State::Unfinished => (
            "Recording unavailable".to_string(),
            "This recording is still being recorded or waiting for recovery.".to_string(),
        ),
        State::Empty => (
            "No captures yet".to_string(),
            "Take a screenshot to start your library.".into(),
        ),
        State::Screenshot(_) => return,
        State::Error(e) => ("Capture unavailable".to_string(), e.clone()),
        State::DecoderMissing(_, e) => ("Playback unavailable".to_string(), e.clone()),
        State::Ready(_) => ("Loading preview".to_string(), String::new()),
    };
    p.text_center(
        Face::Semibold,
        16.,
        Rect::new(preview.x, preview.cy() - 24., preview.w, 24.),
        &message,
        pal.text,
    );
    p.text_center(
        Face::Ui,
        13.,
        Rect::new(
            preview.x + 12.,
            preview.cy() + 4.,
            (preview.w - 24.).max(0.),
            30.,
        ),
        &detail,
        pal.muted,
    );
}

pub(super) fn paint_picture(
    p: &mut Painter,
    look: &Look,
    preview: Rect,
    picture: &mdshared_text::bitmap::Bitmap,
) {
    p.fill(preview, look.stage());
    let (x, y, right, bottom) = p.dev_rect(preview);
    let (w, h) = (picture.width as i32, picture.height as i32);
    let clip = p.clip(preview);
    p.blit(
        picture,
        0,
        h,
        x + (right - x - w) / 2,
        y + (bottom - y - h) / 2,
    );
    p.restore(clip);
}

impl Shell {
    /// The recording view's rectangles in the window as it is.
    pub(super) fn recording_rects(&self, cx: &Cx<'_, Msg>) -> RecordingRects {
        let (w, h) = cx.size();
        let shell = shell::shell(w, h, View::Recording, self.words);
        layout(&shell, self.notices.room())
    }

    /// Gives an event to the recording view. The shell, the info bars and the strip had it
    /// first. A capture that is opening or could not be opened has no controls here.
    pub(super) fn recording_event(&mut self, cx: &mut Cx<'_, Msg>, event: &Event) {
        if !matches!(self.state, State::Ready(_)) {
            return;
        }
        let at = self.recording_rects(cx);
        match event {
            Event::PointerMove { x, y } => {
                if self.grab.is_some() {
                    self.drag_handle(cx, at.frames, *x);
                } else if self.transport.slider.drag(at.timeline, *x, *y) {
                    self.transport.seek_thumb(cx);
                }
            }
            Event::Press {
                x,
                y,
                button: Button::Left,
                ..
            } if !self.closing.requested => self.press_recording(cx, &at, *x, *y),
            Event::Release {
                x,
                y,
                button: Button::Left,
            } => {
                if std::mem::take(&mut self.transport.play_pressed) {
                    if at.play.contains(*x, *y) {
                        self.transport.toggle(cx);
                    }
                    cx.request_redraw_all();
                } else if self.grab.is_some() {
                    self.release_handle(cx);
                    self.switch_if_saved(cx);
                } else if self.transport.slider.release() {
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
                self.transport.play_pressed = false;
                if self.transport.slider.release() {
                    self.transport.start_clock(cx);
                }
                cx.request_redraw_all();
            }
            Event::Key(k) if !self.closing.requested => self.recording_key(cx, k),
            _ => {}
        }
    }

    fn press_recording(&mut self, cx: &mut Cx<'_, Msg>, at: &RecordingRects, x: f32, y: f32) {
        if at.export.contains(x, y) {
            self.export(cx);
        } else if let Some(folder) = self.export_folder.clone()
            && self.save_error.is_none()
            && self.note.is_none()
            && self.exporting.is_none()
            && y >= at.content.bottom() - 30.
        {
            std::thread::spawn(move || {
                let _ = std::process::Command::new("explorer.exe")
                    .arg(folder)
                    .spawn();
            });
        } else if at.play.contains(x, y) {
            self.transport.play_pressed = true;
            cx.request_redraw_all();
        } else if self.transport.duration > 0 && at.timeline.contains(x, y) {
            self.transport.slider.press(at.timeline, x, y);
            self.transport.seek_thumb(cx);
        } else if self.transport.duration > 0 && self.trim_gestures_allowed() {
            self.press_strip(cx, at.frames, at.timeline, x, y);
        }
    }

    fn recording_key(&mut self, cx: &mut Cx<'_, Msg>, k: &KeyPress) {
        if k.name == Some(KeyName::Space) && !k.mods.ctrl && !k.mods.alt {
            if !k.repeat {
                self.transport.toggle(cx);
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

    /// Draws the recording view on the card, and what stands in for a capture that is opening
    /// or could not be opened.
    pub(super) fn draw_recording(&self, p: &mut Painter, s: &shell::ShellRects) {
        let look = &self.look;
        let pal = &look.pal;
        let at = layout(s, self.notices.room());
        let bar = shell::bar(s.card);
        parts::hline(p, pal.line, at.content.x, bar.bottom(), at.content.w);
        let Some(clip) = self.state.clip() else {
            p.fill(at.content, look.stage());
            let room = self.notices.room();
            let free = Rect::new(
                at.content.x,
                at.content.y + room,
                at.content.w,
                (at.content.h - room).max(0.),
            );
            draw_preview(p, look, free.inset(S3), &self.state, None);
            if self.closing.requested || self.save_error.is_some() {
                self.draw_footer(p, at.frames, at.content.bottom(), String::new);
            }
            return;
        };
        p.text(
            Face::Semibold,
            T_STRONG,
            at.title.x,
            at.title.cy(),
            &clip.title,
            pal.text,
            at.title.w,
        );
        p.fill(at.stage, look.stage());
        parts::hline(p, pal.line, at.stage.x, at.stage.bottom(), at.stage.w);
        let ready = matches!(self.state, State::Ready(_));
        if ready {
            // Export leads the view; while it runs the same place cancels it.
            let (icon, label, kind) = if self.exporting.is_some() {
                (glyph::CLOSE, "Cancel", button::Kind::Secondary)
            } else {
                (glyph::DOWNLOAD, "Export", button::Kind::Primary)
            };
            let look = button::Look::default();
            button::draw_with_icon(p, pal, at.export, Some(icon), label, kind, look);
        }
        let shown = self.transport.displayed.as_ref();
        draw_preview(p, look, at.preview, &self.state, shown);
        let warning = clip.fragmented.as_ref().and_then(FragmentInfo::warning);
        if let Some(error) = self
            .transport
            .error
            .as_deref()
            .or(self.transport.sound_error.as_deref())
            .or(warning.as_deref())
        {
            p.text(
                Face::Ui,
                T_META,
                at.preview.x,
                at.preview.bottom() + 12.,
                error,
                pal.text,
                at.preview.w,
            );
        }
        if ready {
            self.draw_transport(p, &at);
        } else if self.closing.requested || self.save_error.is_some() {
            self.draw_footer(p, at.frames, at.content.bottom(), String::new);
        }
    }

    fn draw_transport(&self, p: &mut Painter, at: &RecordingRects) {
        let pal = &self.look.pal;
        let (icon, label) = if self.transport.play {
            (glyph::PAUSE, "Pause")
        } else {
            (glyph::PLAY, "Play")
        };
        let look = button::Look {
            pressed: self.transport.play_pressed,
            ..Default::default()
        };
        let kind = button::Kind::Secondary;
        button::draw_with_icon(p, pal, at.play, Some(icon), label, kind, look);
        let look = slider::Look {
            pressed: self.transport.slider.dragging(),
            disabled: self.transport.duration == 0,
            ..Default::default()
        };
        slider::draw(p, pal, at.timeline, &self.transport.slider, look);
        self.draw_strip(p, at.frames, at.content.bottom());
        let position = self.transport.displayed.as_ref().map_or(0, |f| f.pts);
        let timecode = format!(
            "{:.3} / {:.3} s",
            position as f64 / TICKS_PER_SECOND,
            self.transport.duration as f64 / TICKS_PER_SECOND
        );
        let time = at.time;
        p.text(
            Face::Ui,
            T_META,
            time.x,
            time.cy(),
            &timecode,
            pal.muted,
            time.w,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shell::Words;

    #[test]
    fn the_views_parts_stay_on_the_card_and_apart_at_every_width() {
        for (w, h) in [(560., 360.), (720., 520.), (1120., 740.), (1720., 960.)] {
            for notices in [0., 80., 2000.] {
                let s = shell::shell(w, h, View::Recording, Words::default());
                let at = layout(&s, notices);
                for r in [at.export, at.frames, at.play, at.timeline, at.time] {
                    assert!(r.x >= s.card.x && r.right() <= w, "{w}: {r:?}");
                    assert!(r.y >= s.card.y && r.bottom() <= h, "{w}: {r:?}");
                }
                assert!(at.title.x >= s.bar_x() && at.title.right() < at.export.x);
                assert!(at.preview.w >= 0. && at.preview.h >= 0.);
                assert!(at.stage.bottom() <= at.frames.y);
                assert!(at.play.right() < at.timeline.x && at.timeline.right() < at.time.x);
                // The frames read the same time at an x as the scrubber under them.
                let ends = (at.timeline.x, at.timeline.right());
                let inset = slider::THUMB / 2.;
                assert_eq!(at.frames.x, ends.0 + inset);
                assert!((at.frames.right() - (ends.1 - inset)).abs() < 0.01);
            }
        }
        let s = shell::shell(1120., 740., View::Recording, Words::default());
        assert_eq!(layout(&s, 80.).preview.y, layout(&s, 0.).preview.y + 80.);
    }
}
