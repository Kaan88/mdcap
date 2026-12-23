//! The recording view: the preview, the strip of frames, trimming and export.

use super::*;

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
/// The room under the preview for the strip, the transport row and the line of hints.
pub(super) const BOTTOM: f32 = 170.;

/// The strip of frames, above the transport row. Its left and right ends are where the
/// scrubber's thumb is at the start and at the end, so both read the same time at an x.
pub(super) fn strip_rect(w: f32, h: f32) -> Rect {
    let (_, timeline, _) = transport_rects(w, h);
    let inset = slider::THUMB / 2.;
    Rect::new(
        timeline.x + inset,
        timeline.y - 8. - strip::STRIP_H,
        (timeline.w - 2. * inset).max(0.),
        strip::STRIP_H,
    )
}

pub(super) fn export_rect(w: f32) -> Rect {
    Rect::new(w - 24. - 96., chrome::TITLE_H + 7., 96., 30.)
}

/// The pictures of the open recording by presentation time. Borrows only the state, so the
/// trim can be edited while it is held.
pub(super) fn frames_of(state: &State) -> Option<&Frames> {
    Some(&state.clip()?.frames)
}

pub(super) fn previous_playable_frame(
    frames: &Frames,
    at: i64,
    skipped: Option<(i64, i64)>,
) -> Option<i64> {
    let previous = frames.previous(at)?;
    if let Some((start, end)) = skipped
        && (start..end).contains(&previous)
    {
        return frames.previous(start);
    }
    Some(previous)
}

pub(super) fn guarded_export<T>(f: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .unwrap_or_else(|_| Err(io::Error::other("Export worker failed")))
}

/// Where an export asked for in the editor goes.
pub(super) enum ExportTo {
    /// The recording folder of verified settings (`None`: the system's), named by the
    /// settings' template.
    Settings {
        folder: Option<PathBuf>,
        template: String,
    },
    /// The file the user named in a dialog, because the settings were not certain.
    Chosen(PathBuf),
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
        let (w, h) = cx.size();
        let track = clip.movie.video();
        let aspect = track
            .filter(|track| track.height > 0)
            .map_or(16. / 9., |track| track.width as f32 / track.height as f32);
        let proxy = self.item_sender(cx);
        let stopped = self.item_sender(cx);
        self.thumbs.advance(
            (strip_rect(w, h).w, aspect, cx.scale()),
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

    pub(super) fn save_trim(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.save.status == SaveStatus::Conflict {
            return;
        }
        self.save.edit += 1;
        let result = (|| {
            if self.saver.is_none() {
                let clip = self.state.clip().expect("an edited recording");
                let dir = clip.path.parent().expect("recording folder").to_owned();
                let proxy = self.item_sender(cx);
                self.saver = Some(Saver::start(
                    dir,
                    clip.cuts.clone(),
                    move |edit, result| {
                        proxy(Msg::Saved(edit, result));
                    },
                )?);
            }
            self.saver
                .as_ref()
                .expect("active saver")
                .save(self.save.edit, self.transport.trim.saved())
        })();
        match result {
            Ok(()) => {
                self.save.status = SaveStatus::Saving;
                self.save_error = None;
            }
            Err(e) => {
                self.save.status = SaveStatus::Failed;
                self.save_error = Some(format!("The trim could not be saved: {e}"));
            }
        }
    }

    /// Saves the new range and updates any active preview.
    pub(super) fn edited(&mut self, cx: &mut Cx<'_, Msg>) {
        self.clear_export_result();
        self.save_trim(cx);
        let transport = &mut self.transport;
        if transport.play {
            match transport.edit_playback(cx.now()) {
                EditPlayback::Seek(target) => transport.seek(cx, target),
                EditPlayback::Stop => transport.stop_clock(cx, false),
                EditPlayback::Schedule => transport.schedule(cx),
            }
        }
        cx.request_redraw_all();
    }

    /// `I` or `O` at the picture on screen.
    pub(super) fn mark(&mut self, cx: &mut Cx<'_, Msg>, handle: Handle) {
        let Some(frames) = frames_of(&self.state) else {
            return;
        };
        let changed = self
            .transport
            .trim
            .mark(handle, self.transport.current_pts(), frames);
        if changed {
            self.edited(cx);
        }
        cx.request_redraw_all();
    }

    /// `Shift+I` or `Shift+O` at the picture on screen: where the piece to cut starts or
    /// ends. Not an edit until `X`.
    pub(super) fn mark_cut(&mut self, cx: &mut Cx<'_, Msg>, handle: Handle) {
        let Some(frames) = frames_of(&self.state) else {
            return;
        };
        self.transport
            .trim
            .mark_cut(handle, self.transport.current_pts(), frames);
        if self.exporting.is_none() {
            self.clear_export_result();
            self.export_note = match self.transport.trim.marks() {
                (Some(_), Some(_)) if self.transport.trim.marked().is_none() => {
                    Some("The piece to cut must start before it ends.".into())
                }
                (Some(_), None) => Some("Cut starts here. Shift+O marks its end, X cuts.".into()),
                (None, Some(_)) => Some("Cut ends here. Shift+I marks its start, X cuts.".into()),
                _ => Some("X cuts the marked piece.".into()),
            };
        }
        cx.request_redraw_all();
    }

    /// `X`: cuts the marked piece out of the kept pieces.
    pub(super) fn cut_marked(&mut self, cx: &mut Cx<'_, Msg>) {
        let trim = &self.transport.trim;
        let hint = match trim.marked() {
            None => Some("Mark the piece to cut with Shift+I and Shift+O, then press X."),
            Some(piece)
                if !trim
                    .kept()
                    .iter()
                    .any(|r| r.start < piece.end && piece.start < r.end) =>
            {
                Some("Nothing kept is inside the marked piece.")
            }
            Some(_) if self.transport.trim.cut_marked() => {
                self.edited(cx);
                None
            }
            Some(_) => Some("That cut would leave nothing kept."),
        };
        if self.exporting.is_none() && hint.is_some() {
            self.clear_export_result();
            self.export_note = hint.map(Into::into);
        }
        cx.request_redraw_all();
    }

    /// `Shift+X`: puts back the cut piece at the play position.
    pub(super) fn restore_cut(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.transport.trim.restore(self.transport.current_pts()) {
            self.edited(cx);
        }
        cx.request_redraw_all();
    }

    /// Left or Right: one picture, by real presentation time.
    pub(super) fn step(&mut self, cx: &mut Cx<'_, Msg>, forward: bool) {
        if self.transport.play {
            self.transport.toggle(cx);
        }
        let Some(frames) = frames_of(&self.state) else {
            return;
        };
        let raw = self.transport.current_pts();
        let at = frames.floor(raw).unwrap_or(raw);
        let target = if forward {
            frames.next(at)
        } else {
            previous_playable_frame(frames, at, self.transport.skipped_span)
        };
        if let Some(target) = target {
            self.transport.seek_latest(cx, target);
        }
    }

    pub(super) fn undo(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.transport.trim.undo() {
            self.edited(cx);
        }
    }

    pub(super) fn redo(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.transport.trim.redo() {
            self.edited(cx);
        }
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
    pub(super) fn clear_export_result(&mut self) {
        self.export_note = None;
        self.export_folder = None;
        self.export_range = None;
    }

    pub(super) fn export(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.closing.requested {
            return;
        }
        if let Some(cancel) = &self.exporting {
            cancel.store(true, Ordering::Relaxed);
            cx.request_redraw_all();
            return;
        }
        let Some(clip) = self.state.clip() else {
            return;
        };
        let range = self.transport.kept();
        let kept = self.transport.trim.kept().to_vec();
        let full = self.transport.trim.is_full();
        let pieces: Vec<(i64, i64)> = kept.iter().map(|r| (r.start, r.end)).collect();
        let resolved = (!full).then(|| clip.boundaries.resolve(&pieces));
        if resolved.as_ref().is_some_and(Result::is_err) {
            self.export_note = Some("No decodable frames in this range.".into());
            self.export_folder = None;
            cx.request_redraw_all();
            return;
        }
        let resolved = resolved.and_then(Result::ok);
        let (path, movie, name) = (
            clip.path.clone(),
            Arc::clone(&clip.movie),
            clip.export_name.clone(),
        );
        let capture = self.shown_from.as_ref().map(|entry| entry.capture.clone());
        // Where the export goes: the recording folder of settings that were read and leave
        // no doubt, or a file the user names now. While the settings are still being read,
        // or are missing or damaged, there is no default to fall back to.
        let destination = match self.settings.recording_export() {
            Ok((folder, template)) => {
                let folder = folder.or_else(|| {
                    self.instance.as_ref()?;
                    Some(self.root.as_ref().ok()?.join("exports"))
                });
                ExportTo::Settings { folder, template }
            }
            Err(why) => {
                let Some(parent) = reuse::hwnd(cx.window()) else {
                    return;
                };
                match deliver::choose_export_path(parent, &name) {
                    Ok(Some(path)) => ExportTo::Chosen(path),
                    Ok(None) => {
                        self.export_note = Some(format!(
                            "Not exported: no folder was chosen, and the recording folder \
                             is not certain ({why})."
                        ));
                        self.export_folder = None;
                        cx.request_redraw_all();
                        return;
                    }
                    Err(error) => {
                        self.export_note = Some(error.to_string());
                        self.export_folder = None;
                        cx.request_redraw_all();
                        return;
                    }
                }
            }
        };
        let validated_end = clip
            .fragmented
            .as_ref()
            .filter(|f| f.lost_bytes > 0 || f.problem.is_some())
            .map(|f| f.whole_end);
        let cancel = Arc::new(AtomicBool::new(false));
        self.exporting = Some(cancel.clone());
        self.export_progress = 0;
        self.clear_export_result();
        self.export_range = Some(range);
        let proxy = self.item_sender(cx);
        std::thread::spawn(move || {
            let result = guarded_export(|| {
                let (folder, name) = match destination {
                    ExportTo::Settings { folder, template } => (
                        folder.map_or_else(mdcap_library::recordings_folder, Ok)?,
                        match capture {
                            Some(capture) => format!(
                                "{} (trimmed).mp4",
                                mdcap_library::recording_export_stem_with_template(
                                    &capture, &template
                                )?
                            ),
                            None => name,
                        },
                    ),
                    ExportTo::Chosen(path) => {
                        let invalid = || io::Error::other("The chosen file has no folder");
                        (
                            path.parent().ok_or_else(invalid)?.to_owned(),
                            path.file_name()
                                .and_then(|name| name.to_str())
                                .ok_or_else(invalid)?
                                .to_owned(),
                        )
                    }
                };
                export::run_validated(
                    &path,
                    &folder,
                    &name,
                    &movie,
                    &kept,
                    full,
                    validated_end,
                    resolved,
                    &cancel,
                    |p| {
                        proxy(Msg::ExportProgress(p));
                    },
                )
            });
            proxy(Msg::Exported(result.map_err(|e| e.to_string())));
        });
        cx.request_redraw_all();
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
        p.fill(strip, pal.page);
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
                p.fill_a(cut, pal.pane, 0.78);
            }
            from = from.max(b);
        }
        let tail = Rect::new(from, strip.y, strip.right() - from, strip.h);
        if tail.w > 0. {
            p.fill_a(tail, pal.pane, 0.78);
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

pub(super) fn transport_rects(w: f32, h: f32) -> (Rect, Rect, Rect) {
    let y = h - 63.;
    (
        Rect::new(library::WIDTH + 24., y, 84., 34.),
        Rect::new(
            library::WIDTH + 123.,
            y,
            (w - library::WIDTH - 304.).max(0.),
            34.,
        ),
        Rect::new(w - 168., y, 144., 34.),
    )
}

pub(super) fn preview_rect(w: f32, h: f32) -> Rect {
    let top = chrome::TITLE_H + 44.;
    Rect::new(
        library::WIDTH + 24.,
        top + 24.,
        (w - library::WIDTH - 48.).max(0.),
        (h - top - BOTTOM).max(0.),
    )
}

pub(super) fn device_bounds(rect: Rect, scale: f32) -> (u32, u32) {
    (
        ((rect.right() * scale).round() - (rect.x * scale).round()).max(1.) as u32,
        ((rect.bottom() * scale).round() - (rect.y * scale).round()).max(1.) as u32,
    )
}

pub(super) fn draw_preview(
    p: &mut Painter,
    pal: &Palette,
    preview: Rect,
    state: &State,
    frame: Option<&Frame>,
) {
    if let Some(frame) = frame {
        paint_picture(p, pal, preview, &frame.picture);
        return;
    }
    p.fill(preview, pal.page);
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
    pal: &Palette,
    preview: Rect,
    picture: &mdshared_text::bitmap::Bitmap,
) {
    p.fill(preview, pal.page);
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
