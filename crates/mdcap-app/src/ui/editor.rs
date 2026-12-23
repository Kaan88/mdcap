//! The screenshot editor: its input, its saves and its deliveries.

use super::*;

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

    pub(super) fn drag_screenshot(&mut self, cx: &mut Cx<'_, Msg>, id: CaptureId) {
        if self.screenshot_output || self.closing.requested {
            return;
        }
        let Some((entry, Some(thumbnail))) = self.history.thumbnails.get(&id).cloned() else {
            return;
        };
        if entry.capture.kind != CaptureKind::Screenshot {
            return;
        }
        let Ok(root) = self.root.as_ref().cloned() else {
            return;
        };
        self.screenshot_output = true;
        self.output_error = None;
        let proxy = cx.proxy();
        track_worker(std::thread::spawn(move || {
            let result = (|| {
                let source = mdcap_library::screenshot_source(&entry).map_err(|e| e.to_string())?;
                let prepared =
                    deliver::output_pixels(&root, &source, None).map_err(|e| e.to_string())?;
                let shown = prepared
                    .image()
                    .scaled_to_fit(248, 144)
                    .ok_or("Invalid thumbnail pixels")?;
                let original = &thumbnail.image;
                if Some(prepared.base_digest().map_err(|e| e.to_string())?) != thumbnail.base
                    || (shown.width, shown.height, &shown.rgba)
                        != (original.width, original.height, &original.rgba)
                {
                    return Err("The screenshot changed after the thumbnail was drawn".into());
                }
                deliver::handoff(&root, &prepared, true)
            })();
            proxy.send(Msg::ScreenshotOutput {
                result,
                stale: false,
            });
        }));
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
                .map_err(|e| (mdcap_library::annotations::is_conflict(&e), e.to_string()));
            proxy(Msg::AnnotationsSaved(next, result));
        }));
    }

    /// The editor's rectangles in the window as it is.
    pub(super) fn editor_rects(&self, cx: &Cx<'_, Msg>) -> viewer::EditorRects {
        let (w, h) = cx.size();
        let shell = shell::shell(w, h, View::Editor, self.words);
        viewer::layout(&shell, self.notices.room())
    }

    /// Gives an event to the editor. The shell, the info bars and the strip had it first.
    pub(super) fn editor_event(&mut self, cx: &mut Cx<'_, Msg>, event: &Event) {
        if matches!(
            event,
            Event::Key(_) | Event::Wheel { .. } | Event::Resize { .. } | Event::Scale(_)
        ) {
            // A waiting tip goes too: it would show the old item's words at its old place.
            let shown = self.tip.shown().is_some();
            self.tip.hide();
            if shown {
                cx.request_redraw_all();
            }
        }
        if self.screenshot_input(cx, event) {
            cx.request_redraw_all();
            return;
        }
        let at = self.editor_rects(cx);
        let centre = (at.canvas.cx(), at.canvas.cy());
        let State::Screenshot(viewer) = &mut self.state else {
            return;
        };
        match event {
            Event::PointerMove { x, y } => {
                if viewer.pan(at.canvas, (*x, *y)) {
                    cx.request_redraw_all();
                }
                let over = viewer.over(&at, *x, *y);
                // The hover fill follows the pointer; the tip waits until it rests.
                let lit = over.as_ref().map(|o| o.key);
                if lit != self.lit {
                    self.lit = lit;
                    cx.request_redraw_all();
                }
                if self.tip.hover_at(Instant::now(), over, (*x, *y)) {
                    cx.request_redraw_all();
                }
                if let Some(due) = self.tip.deadline() {
                    cx.timer_at(TIP, due);
                }
            }
            Event::PointerLeave => self.unlight(cx),
            Event::Press {
                x,
                y,
                button: Button::Left,
                clicks,
            } if !self.closing.requested => {
                let hit = viewer.hit(&at, *x, *y);
                if hit.is_some() {
                    self.tip.press(hit);
                }
                match hit {
                    Some(viewer::Hit::View(tool)) => self.screenshot_tool(cx, tool, centre),
                    // An annotation item that cannot act now: nothing to do.
                    Some(viewer::Hit::Edit(_)) => {}
                    None if !at.canvas.contains(*x, *y) => {}
                    None if *clicks == 2 => {
                        viewer.fit();
                        cx.request_redraw_all();
                    }
                    None => viewer.drag(Some((*x, *y))),
                }
            }
            Event::Release {
                button: Button::Left,
                ..
            }
            | Event::PressLost {
                button: Button::Left,
            } => viewer.drag(None),
            Event::Wheel { dy, .. } if *dy != 0. && !self.closing.requested => {
                let (x, y) = self.pointer;
                if at.canvas.contains(x, y) {
                    viewer.zoom(at.canvas, (x, y), if *dy > 0. { 1.25 } else { 0.8 });
                    cx.request_redraw_all();
                }
            }
            Event::Key(k) if k.mods.ctrl && !k.mods.alt && !k.repeat => {
                let tool = match k.name {
                    Some(KeyName::Char('c')) => viewer::Tool::Copy,
                    Some(KeyName::Char('s')) => viewer::Tool::Save,
                    // Ctrl+R: "Discard my changes and reload", offered after a failed save.
                    Some(KeyName::Char('r')) => viewer::Tool::Reload,
                    Some(KeyName::Char('-')) => viewer::Tool::ZoomOut,
                    Some(KeyName::Char('=' | '+')) => viewer::Tool::ZoomIn,
                    Some(KeyName::Char('0')) => viewer::Tool::Fit,
                    _ => return,
                };
                self.screenshot_tool(cx, tool, centre);
            }
            _ => {}
        }
    }

    /// Nothing in the editor is under the pointer any more.
    pub(super) fn unlight(&mut self, cx: &mut Cx<'_, Msg>) {
        self.tip.hover(Instant::now(), None);
        self.lit = None;
        cx.request_redraw_all();
    }

    /// Esc in the editor with nothing being drawn: lets go of the selected object, then of the
    /// tool. False when there was neither, so the key goes on to the window.
    pub(super) fn editor_steps_back(&mut self, cx: &mut Cx<'_, Msg>) -> bool {
        let State::Screenshot(viewer) = &mut self.state else {
            return false;
        };
        let stepped = viewer.can_edit() && viewer.edit.step_back();
        if stepped {
            cx.request_redraw_all();
        }
        stepped
    }

    /// Draws the open screenshot on the card.
    pub(super) fn draw_editor(
        &self,
        p: &mut Painter,
        s: &shell::ShellRects,
        viewer: &viewer::Viewer,
    ) {
        let at = viewer::layout(s, self.notices.room());
        // A key or a resize can move items under a pointer at rest: the fill goes to what is
        // under the pointer now, never to where the lit item used to be.
        let lit = self.lit.and_then(|_| {
            let (x, y) = self.pointer;
            viewer.over(&at, x, y).map(|o| o.key)
        });
        viewer.draw(p, &self.look, &at, lit);
    }

    pub(super) fn screenshot_input(&mut self, cx: &mut Cx<'_, Msg>, event: &Event) -> bool {
        use crate::annotation::{Command, Tool};
        let at = self.editor_rects(cx);
        let State::Screenshot(viewer) = &mut self.state else {
            return false;
        };
        if !viewer.can_edit()
            || self.closing.requested
            || self.annotation_close
            || self.screenshot_output
        {
            return false;
        }
        let canvas = at.canvas;
        let tolerance = viewer.tolerance(canvas);
        let command = match event {
            Event::Press {
                x,
                y,
                button: Button::Left,
                ..
            } => match viewer.hit(&at, *x, *y) {
                Some(viewer::Hit::Edit(command)) => {
                    self.tip.press(Some(viewer::Hit::Edit(command)));
                    Some(command)
                }
                _ => None,
            },
            Event::Key(k) if !k.mods.alt && !k.repeat => {
                match (k.name.as_ref(), k.mods.ctrl, k.mods.shift) {
                    (Some(KeyName::Char('z')), true, false) => Some(Command::Undo),
                    (Some(KeyName::Char('z' | 'y')), true, _) => Some(Command::Redo),
                    (Some(KeyName::Char('d')), true, false) => Some(Command::Duplicate),
                    (Some(KeyName::Char('c')), true, true) => Some(Command::File),
                    (Some(KeyName::Delete), false, _) => Some(Command::Delete),
                    (Some(KeyName::Char(']')), false, _) => Some(Command::Forward),
                    (Some(KeyName::Char('[')), false, _) => Some(Command::Backward),
                    (Some(KeyName::Char(ch)), false, shift) => {
                        Tool::key(*ch, shift).map(Command::Tool)
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some(command) = command {
            match command {
                Command::File | Command::Drag => {
                    self.screenshot_tool(
                        cx,
                        if command == Command::File {
                            viewer::Tool::CopyFile
                        } else {
                            viewer::Tool::Drag
                        },
                        (canvas.cx(), canvas.cy()),
                    );
                }
                command => {
                    // A further edit withdraws the "close again to discard" warning.
                    viewer.discard_on_close = false;
                    viewer.edit.command(command);
                    if let Event::Key(k) = event
                        && command == Command::Tool(Tool::Eyedropper)
                    {
                        viewer.edit.use_sample = k.mods.shift;
                    }
                    self.persist_annotations(cx);
                }
            }
            return true;
        }
        match event {
            Event::Press {
                x,
                y,
                button: Button::Left,
                clicks,
            } if canvas.contains(*x, *y) => {
                let Some(point) = viewer.point(canvas, (*x, *y), false) else {
                    return false;
                };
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
                        if let Some([r, g, b]) = viewer.pixel(point) {
                            if viewer.edit.use_sample {
                                viewer.edit.set_sample([r, g, b]);
                            } else {
                                let value = format!("#{r:02X}{g:02X}{b:02X}");
                                viewer.note = deliver::copy_colour(&value)
                                    .map_or_else(|error| error, |()| format!("Copied {value}"));
                            }
                        }
                    }
                    Tool::Select if *clicks == 2 => {
                        let owner = reuse::hwnd(cx.window());
                        viewer.edit.edit_text(point, tolerance, |value| {
                            crate::annotation::prompt(owner, value)
                        });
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
                if let Some(point) = viewer.point(canvas, (*x, *y), true) {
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
            Event::PressLost {
                button: Button::Left,
            } if viewer.edit.active() => {
                viewer.edit.cancel();
                let _ = viewer.render();
                true
            }
            Event::Key(k) if k.name == Some(KeyName::Escape) && viewer.edit.active() => {
                viewer.edit.cancel();
                let _ = viewer.render();
                true
            }
            _ => false,
        }
    }

    pub(super) fn screenshot_tool(
        &mut self,
        cx: &mut Cx<'_, Msg>,
        tool: viewer::Tool,
        at: (f32, f32),
    ) {
        use viewer::Tool;
        let canvas = self.editor_rects(cx).canvas;
        let State::Screenshot(viewer) = &mut self.state else {
            return;
        };
        match tool {
            Tool::Fit => viewer.fit(),
            Tool::ZoomIn | Tool::ZoomOut => {
                viewer.zoom(
                    canvas,
                    at,
                    if matches!(tool, Tool::ZoomIn) {
                        1.25
                    } else {
                        0.8
                    },
                );
            }
            Tool::Reload => {
                // The user's explicit choice: the edits that could not be saved are given
                // up, and the capture is loaded as the library has it now.
                if viewer.save_failure.is_none() || viewer.saving {
                    return;
                }
                viewer.abandon_edits();
                self.annotation_close = false;
                self.refresh_history(cx);
                if let Some(id) = self.id {
                    self.reload(cx, id);
                }
            }
            Tool::Copy | Tool::Save | Tool::CopyFile | Tool::Drag => {
                // A view-only picture has no output: the buttons are drawn disabled and the
                // reason is in the status line, so nothing is attempted.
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
                    viewer.note = "These changes conflict with another window and cannot be \
                                   shared. Discard them and reload first."
                        .into();
                    cx.request_redraw_all();
                    return;
                }
                if viewer.dirty() {
                    viewer.note = "Wait for the annotations to save before sharing".into();
                    cx.request_redraw_all();
                    self.start_annotation_save(cx);
                    return;
                }
                let document = viewer.saved.clone();
                let base = Arc::clone(&viewer.image);
                let shown = (!document.is_empty()).then(|| viewer.rendered().clone());
                let job = if matches!(tool, Tool::Save) {
                    let Some((parent, id)) = reuse::hwnd(cx.window()).zip(self.id) else {
                        return;
                    };
                    match deliver::choose_path(parent, id) {
                        Ok(Some(chosen)) => Some(chosen),
                        Ok(None) => return,
                        Err(error) => {
                            viewer.note = error.to_string();
                            cx.request_redraw_all();
                            return;
                        }
                    }
                } else {
                    None
                };
                viewer.note = if job.is_some() {
                    "Saving…"
                } else {
                    "Copying…"
                }
                .into();
                self.screenshot_output = true;
                self.output_error = None;
                let proxy = self.item_sender(cx);
                track_worker(std::thread::spawn(move || {
                    let what = if job.is_some() { "Save" } else { "Copy" };
                    let (result, stale) = guarded_output(what, move || {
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
                                None => format!("Copy failed: {error}"),
                            })
                            .and_then(|prepared| match job {
                                Some((path, replace)) => {
                                    deliver::save(prepared.image(), &path, &root, replace)
                                        .map(|()| {
                                            format!(
                                                "Saved {}",
                                                path.file_name()
                                                    .unwrap_or_default()
                                                    .to_string_lossy()
                                            )
                                        })
                                        .map_err(|error| {
                                            format!("Save failed for {}: {error}", path.display())
                                        })
                                }
                                None if matches!(tool, Tool::CopyFile | Tool::Drag) => {
                                    deliver::handoff(&root, &prepared, matches!(tool, Tool::Drag))
                                }
                                None => deliver::copy(prepared.image())
                                    .map(|()| "Copied".into())
                                    .map_err(|error| format!("Copy failed: {error}")),
                            });
                        (result, stale)
                    });
                    proxy(Msg::ScreenshotOutput { result, stale });
                }));
            }
        }
        cx.request_redraw_all();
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
