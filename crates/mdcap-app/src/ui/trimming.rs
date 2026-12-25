//! Trimming and exporting a recording: the edits, their saves and the export job.

use super::*;
use mdshared_ui::waveform::Peaks;
use timeline::Written;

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

/// How the last export ended, for its info bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Exported {
    Done(PathBuf),
    Failed(String),
    /// It was not begun, and why.
    NotBegun(String),
}

/// How many bytes of samples the runs of a file have: about how large the exported one is.
fn written_bytes(movie: &Movie, runs: &[mdcap_mux::cut::Run]) -> u64 {
    use mdcap_mux::movie::{Kind, from_100ns};
    let mut bytes = 0;
    for track in &movie.tracks {
        for &(first, end, from, to) in runs {
            let samples = if track.kind == Kind::Video {
                first..end
            } else {
                let at = |t: i64| {
                    let t = from_100ns(t, track.timescale);
                    track.samples.partition_point(|s| s.time < t)
                };
                at(from)..at(to)
            };
            let samples = track.samples.get(samples).unwrap_or_default();
            bytes += samples.iter().map(|s| u64::from(s.size)).sum::<u64>();
        }
    }
    bytes
}

impl Shell {
    /// Works out what export would write, when the trim has changed since it last was.
    pub(super) fn settle_written(&mut self) {
        let State::Ready(clip) = &self.state else {
            self.written = None;
            return;
        };
        let trim = &self.transport.trim;
        if self
            .written
            .as_ref()
            .is_some_and(|(kept, _)| kept == trim.kept())
        {
            return;
        }
        let written = if trim.is_full() {
            Written {
                runs: vec![(0, clip.duration)],
                bytes: clip.facts.bytes,
            }
        } else {
            let wanted: Vec<(i64, i64)> = trim.kept().iter().map(|r| (r.start, r.end)).collect();
            let runs = clip.boundaries.resolve(&wanted).unwrap_or_default();
            Written {
                bytes: written_bytes(&clip.movie, &runs),
                runs: runs.iter().map(|&(_, _, from, to)| (from, to)).collect(),
            }
        };
        self.written = Some((trim.kept().to_vec(), written));
    }

    /// Makes the waveform of the open recording, or takes the one it had when it was last open.
    /// The first picture comes before it: a recording opens no slower for its sound.
    pub(super) fn start_outline(&mut self, cx: &Cx<'_, Msg>) {
        let State::Ready(clip) = &self.state else {
            return;
        };
        // One whose picture cannot be shown is still cut by its sound.
        let waiting = self.transport.displayed.is_none() && self.transport.error.is_none();
        if self.outline_begun || waiting || !clip.facts.sound {
            return;
        }
        self.outline_begun = true;
        let key = (clip.path.clone(), clip.facts.bytes);
        if let Some((_, peaks)) = self.outlines.iter().find(|(at, _)| *at == key) {
            self.outline = Some(Arc::clone(peaks));
            return;
        }
        let (movie, length) = (Arc::clone(&clip.movie), clip.duration);
        let (proxy, cancel) = (self.item_sender(cx), Arc::clone(&self.cancel));
        // Without a thread to make it on, the lane stays empty.
        if let Ok(worker) = std::thread::Builder::new()
            .name("recording waveform".into())
            .spawn(move || {
                let make = || sound::outline(&key.0, &movie, length, &cancel);
                let peaks = std::panic::catch_unwind(std::panic::AssertUnwindSafe(make));
                if let Ok(Some(peaks)) = peaks {
                    proxy(Msg::Outline(key, Arc::new(peaks)));
                }
            })
        {
            track_worker(worker);
        }
    }

    /// The waveform is made. The last few are kept, for going back and forth in the strip.
    pub(super) fn receive_outline(&mut self, key: (PathBuf, u64), peaks: Arc<Peaks>) {
        const KEPT: usize = 8;
        self.outline = Some(Arc::clone(&peaks));
        self.outlines.truncate(KEPT - 1);
        self.outlines.push_front((key, peaks));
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
        self.mark_at(cx, handle, self.transport.current_pts());
    }

    /// Moves an end of what is kept by one picture.
    pub(super) fn step_handle(&mut self, cx: &mut Cx<'_, Msg>, handle: Handle, forward: bool) {
        let Some(frames) = frames_of(&self.state) else {
            return;
        };
        let range = self.transport.trim.range();
        let at = match handle {
            Handle::Start => frames.floor(range.start).unwrap_or(range.start),
            // The end is where its last picture ends.
            Handle::End => frames.floor(range.end - 1).unwrap_or(range.end),
        };
        let to = if forward {
            frames.next(at)
        } else {
            frames.previous(at)
        };
        if let Some(to) = to {
            self.mark_at(cx, handle, to);
        }
    }

    /// Moves an end of what is kept to the picture at `t`.
    pub(super) fn mark_at(&mut self, cx: &mut Cx<'_, Msg>, handle: Handle, t: i64) {
        let Some(frames) = frames_of(&self.state) else {
            return;
        };
        let changed = self.transport.trim.mark(handle, t, frames);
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
        self.hint = match self.transport.trim.marks() {
            (Some(_), Some(_)) if self.transport.trim.marked().is_none() => {
                Some("The marked end is before the start".into())
            }
            (Some(_), None) => Some("Now mark its end: Shift+O".into()),
            (None, Some(_)) => Some("Now mark its start: Shift+I".into()),
            _ => None,
        };
        cx.request_redraw_all();
    }

    /// `X`: cuts the marked piece out of the kept pieces.
    pub(super) fn cut_marked(&mut self, cx: &mut Cx<'_, Msg>) {
        let trim = &self.transport.trim;
        let hint = match trim.marked() {
            None => Some("Mark a piece first: Shift+I at its start, Shift+O at its end"),
            Some(piece)
                if !trim
                    .kept()
                    .iter()
                    .any(|r| r.start < piece.end && piece.start < r.end) =>
            {
                Some("Nothing in the marked piece is kept")
            }
            Some(_) if self.transport.trim.cut_marked() => {
                self.edited(cx);
                None
            }
            Some(_) => Some("That would leave nothing"),
        };
        self.hint = hint.map(Into::into);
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
        self.exported = None;
        self.export_range = None;
        self.hint = None;
    }

    pub(super) fn export(&mut self, cx: &mut Cx<'_, Msg>, chat: bool) {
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
            let why = "Nothing in this range can be played.".into();
            self.exported = Some(Exported::NotBegun(why));
            cx.request_redraw_all();
            return;
        }
        let resolved = resolved.and_then(Result::ok);
        let hdr = clip.facts.hdr;
        let (path, movie, mut name) = (
            clip.path.clone(),
            Arc::clone(&clip.movie),
            clip.export_name.clone(),
        );
        if chat {
            name = format!(
                "{} (chat).mp4",
                name.trim_end_matches(".mp4").trim_end_matches(" (trimmed)")
            );
        }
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
                        self.exported = Some(Exported::NotBegun(format!(
                            "No folder was chosen, and the recordings folder in Settings is \
                             not certain ({why})."
                        )));
                        cx.request_redraw_all();
                        return;
                    }
                    Err(error) => {
                        self.exported = Some(Exported::Failed(error.to_string()));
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
                                "{} ({}).mp4",
                                mdcap_library::recording_export_stem_with_template(
                                    &capture, &template
                                )?,
                                if chat { "chat" } else { "trimmed" }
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
                if chat {
                    let duration = kept.iter().map(|r| r.end - r.start).sum::<i64>();
                    return export::chat::run(
                        &folder,
                        &name,
                        hdr,
                        duration,
                        &cancel,
                        |scratch| {
                            if full && validated_end.is_none() {
                                return Ok(path);
                            }
                            // Respect the same cuts and recovery boundary as a regular export.
                            export::run_validated(
                                &path,
                                scratch,
                                "selection.mp4",
                                &movie,
                                &kept,
                                full,
                                validated_end,
                                resolved,
                                &cancel,
                                |_| {},
                            )
                        },
                        |p| proxy(Msg::ExportProgress(p)),
                    );
                }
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
    /// What the bar says of the recording's state in place of what it is; empty at rest.
    pub(super) fn recording_state(&self) -> String {
        let waits = self.next_item.is_some() && self.save.status == SaveStatus::Saving
            || self.closing.waiting_for_save(&self.save);
        match (&self.state, &self.exporting) {
            (_, Some(cancel)) if cancel.load(Ordering::Relaxed) => "Cancelling\u{2026}".into(),
            (_, Some(_)) => format!("Exporting\u{2026} {} %", self.export_progress),
            _ if waits => "Saving\u{2026}".into(),
            (State::Loading { slow: false }, _) => "Opening\u{2026}".into(),
            (State::Loading { slow: true }, _) => "Still opening\u{2026}".into(),
            _ => String::new(),
        }
    }

    /// What the recording view has to say in info bars, worst first.
    pub(super) fn recording_notices(&self) -> Vec<Notice> {
        let mut all = Vec::new();
        let mut say = |topic, severity, title: &str, text: &str| {
            all.push(Notice::new(topic, severity, title, text));
            all.len() - 1
        };
        use Severity::{Error, Info, Success, Warning};
        match &self.state {
            State::Error(why) => {
                say(
                    Topic::Open,
                    Error,
                    "This capture can\u{2019}t be opened",
                    why,
                );
            }
            State::Unfinished => {
                let text = "It is still being recorded, or was cut off and waits to be recovered.";
                say(
                    Topic::Open,
                    Warning,
                    "This recording isn\u{2019}t finished",
                    text,
                );
            }
            State::DecoderMissing(_, why) => {
                say(
                    Topic::Open,
                    Warning,
                    "This recording can\u{2019}t be played here",
                    why,
                );
            }
            _ => {}
        }
        if let Some(error) = &self.save_error {
            let mut text = error.clone();
            if self.save.status != SaveStatus::Saved && !self.closing.force_trim {
                text.push_str(" Ctrl+Shift+W closes without waiting for it.");
            }
            say(Topic::Trim, Error, "Trim not saved", &text);
        }
        match &self.exported {
            Some(Exported::Done(path)) => {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                say(Topic::Export, Success, "Exported", &name);
            }
            Some(Exported::Failed(why)) => {
                say(Topic::Export, Error, "Not exported", why);
            }
            Some(Exported::NotBegun(why)) => {
                say(Topic::Export, Warning, "Not exported", why);
            }
            None if self.exporting.is_some() && self.close_refused => {
                let text = "The window can close when it is done, or after Cancel.";
                say(Topic::Export, Info, "Still exporting", text);
            }
            None if self.exporting.is_some() && self.next_item.is_some() => {
                let text = "The other capture opens when it is done, or after Cancel.";
                say(Topic::Export, Info, "Still exporting", text);
            }
            None => {}
        }
        if let Some(note) = &self.note {
            say(Topic::Cuts, Warning, "The saved trim is not shown", note);
        }
        if let Some(error) = &self.transport.error {
            say(
                Topic::Playback,
                Error,
                "This recording can\u{2019}t be played",
                error,
            );
        }
        if let Some(error) = &self.transport.sound_error {
            let why = error.trim_start_matches("Preview sound unavailable. ");
            say(Topic::Sound, Warning, "Playing without sound", why);
        }
        let damage = self.state.clip().and_then(|clip| clip.fragmented.as_ref());
        if let Some(warning) = damage.and_then(FragmentInfo::warning) {
            say(
                Topic::Damage,
                Warning,
                "Part of this recording is missing",
                &warning,
            );
        }
        for notice in &mut all {
            match notice.topic {
                Topic::Export if notice.severity == Success => notice.acts.push(Act::ShowExport),
                Topic::Trim if self.save.status == SaveStatus::Failed => {
                    notice.acts.push(Act::SaveTrim);
                }
                _ => {}
            }
            if notice.topic == Topic::Open {
                notice.closable = false;
            }
        }
        all
    }

    /// Opens the folder the last export went to, with the file chosen in it.
    pub(super) fn show_export(&self, cx: &Cx<'_, Msg>) {
        let Some(Exported::Done(path)) = self.exported.clone() else {
            return;
        };
        let proxy = cx.proxy();
        track_worker(std::thread::spawn(move || {
            if let Err(why) = deliver::show_in_folder(&path) {
                proxy.send(Msg::Refused(why));
            }
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_mux::movie::{Kind, Sample, Track};

    #[test]
    fn the_size_of_an_export_counts_the_samples_of_its_runs_in_both_tracks() {
        let track = |kind, count: u64, size| Track {
            id: 1,
            kind,
            timescale: 1000,
            width: 0,
            height: 0,
            entry: Vec::new(),
            samples: (0..count)
                .map(|i| Sample {
                    offset: 0,
                    size,
                    time: i * 100,
                    duration: 100,
                    cto: 0,
                    key: i % 5 == 0,
                })
                .collect(),
        };
        let movie = Movie {
            tracks: vec![track(Kind::Video, 20, 1000), track(Kind::Audio, 20, 10)],
        };
        let second = 10_000_000;
        assert_eq!(written_bytes(&movie, &[(0, 20, 0, 2 * second)]), 20_200);
        let runs = [(0, 5, 0, second / 2), (10, 13, second, second * 13 / 10)];
        assert_eq!(written_bytes(&movie, &runs), 8 * 1010);
        assert_eq!(written_bytes(&movie, &[]), 0);
    }
}
