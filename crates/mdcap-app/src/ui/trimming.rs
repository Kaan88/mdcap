//! Trimming and exporting a recording: the edits, their saves and the export job.

use super::*;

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
