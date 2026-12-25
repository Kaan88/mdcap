//! Which capture is open: the library's snapshot, choosing another and showing the window.

use super::*;

impl Shell {
    pub(super) fn refresh_history(&mut self, cx: &Cx<'_, Msg>) {
        if self.history.reading {
            self.history.refresh_requested = true;
            return;
        }
        self.history.reading = true;
        self.history.reading_from = self
            .root
            .as_ref()
            .ok()
            .and_then(|root| mdcap_library::journal_stamp(root).ok());
        let proxy = cx.proxy();
        let root = self
            .root
            .as_ref()
            .map(Clone::clone)
            .map_err(ToString::to_string);
        track_worker(std::thread::spawn(move || {
            let result = root
                .map_err(io::Error::other)
                .and_then(|root| mdcap_library::history(&root));
            proxy.send(Msg::History(result));
        }));
    }

    /// The library could not be read. What was listed before stays, with a word about it; without
    /// that the Library page says so and offers to try again. The reason goes to the log.
    pub(super) fn history_unreadable(&mut self, error: &io::Error) {
        eprintln!("Cannot read the library: {error}");
        if self.history.has_snapshot {
            self.history.error = Some(
                "The library could not be read again, so what is listed may be out of date.".into(),
            );
        }
        self.library.page.set_unreadable(true);
        if self.id.is_none() {
            self.state = State::Error("The library can\u{2019}t be read.".into());
        }
    }

    /// Asks for the thumbnails the open view shows, and starts what makes them.
    pub(super) fn visible_thumbnails(&mut self, cx: &Cx<'_, Msg>) {
        let wants = if self.view() == View::Library {
            self.library.page.wanted(cx.scale())
        } else {
            let shown = self.shown_captures(cx);
            let shown = shown.start.min(self.history.entries.len())
                ..shown.end.min(self.history.entries.len());
            self.history.entries[shown]
                .iter()
                .filter(|entry| entry.directory.is_some())
                .map(|entry| grid::want(entry.capture.id, captures::shape(entry), cx.scale()))
                .collect()
        };
        for _ in 0..self.history.want(&wants) {
            let proxy = cx.proxy();
            let queue = self.history.thumbnails.queue();
            let started = std::thread::Builder::new()
                .name("thumbnails".into())
                .spawn(move || {
                    thumbnails::work(
                        &queue,
                        |job| thumbnails::make(job, &library::DECODE_GATE),
                        |report| {
                            proxy.send(Msg::Thumbnail(report));
                        },
                    );
                });
            match started {
                Ok(worker) => track_worker(worker),
                Err(error) => {
                    eprintln!("Cannot make thumbnails: {error}");
                    for report in self.history.thumbnails.no_worker() {
                        self.history.receive(report);
                    }
                }
            }
        }
    }

    /// The captures whose thumbnails the strip shows.
    fn shown_captures(&self, cx: &Cx<'_, Msg>) -> std::ops::Range<usize> {
        let s = self.rects(cx);
        match self.view() {
            View::Settings | View::Library => 0..0,
            _ => s.left.map_or(0..0, |left| self.strip.range(left)),
        }
    }

    /// Scrolls the strip to a capture.
    pub(super) fn reveal(&mut self, cx: &Cx<'_, Msg>, id: CaptureId) {
        let (w, h) = cx.size();
        let entries = &self.history.entries;
        if let Some(left) = shell::shell(w, h, View::Editor, self.words).left
            && let Some(index) = entries.iter().position(|e| e.capture.id == id)
        {
            self.strip.follow(&self.history, bar::today());
            self.strip.reveal(left, index);
        }
    }

    pub(super) fn trim_gestures_allowed(&self) -> bool {
        self.next_item.is_none()
    }

    pub(super) fn queue_selection(&mut self, id: CaptureId) -> bool {
        if self.closing.requested {
            return false;
        }
        if self.id == Some(id) && !matches!(self.state, State::Error(_) | State::Unfinished) {
            self.next_item = None;
            return false;
        }
        self.next_item = Some(id);
        true
    }

    pub(super) fn select(&mut self, cx: &mut Cx<'_, Msg>, id: CaptureId) {
        if let State::Screenshot(viewer) = &mut self.state
            && viewer.conflicted()
            && self.id != Some(id)
        {
            viewer.held_up = Some("Discard them before you open another capture.");
            cx.request_redraw_all();
            return;
        }
        let clean = self.flush_annotations(cx);
        if !self.queue_selection(id) || !clean {
            return;
        }
        self.release_handle(cx);
        if self.save.status == SaveStatus::Failed {
            self.save_trim(cx);
        }
        self.switch_if_saved(cx);
        cx.request_redraw_all();
    }

    pub(super) fn take_ready_selection(&mut self) -> Option<CaptureId> {
        if self.grab.is_some()
            || self.save.status != SaveStatus::Saved
            || self.screenshot_output
            || matches!(&self.state, State::Screenshot(viewer) if viewer.dirty())
            || self.closing.requested
            || self.exporting.is_some()
        {
            return None;
        }
        self.next_item.take()
    }

    pub(super) fn switch_if_saved(&mut self, cx: &mut Cx<'_, Msg>) {
        let Some(id) = self.take_ready_selection() else {
            return;
        };
        self.leave_capture(cx);
        self.id = Some(id);
        cx.set_title("mdcap");
        self.reveal(cx, id);
        self.visible_thumbnails(cx);
        self.reload(cx, id);
    }

    /// Lets go of what the open capture's view holds.
    pub(super) fn leave_capture(&mut self, cx: &mut Cx<'_, Msg>) {
        self.retire_sound();
        self.thumbs.cancel();
        for timer in [PRESENT, OPEN_DEADLINE, SAVE_DEADLINE] {
            cx.cancel_timer(timer);
        }
        self.transport = Transport::default();
        self.thumbs = strip::Thumbs::default();
        self.saver = None;
        self.save = SaveProgress::default();
        self.save_error = None;
        self.note = None;
        self.clear_export_result();
        // What was said of this one's picture is not the next one's.
        self.output_error = None;
        self.queued = None;
    }

    /// Marks the capture being opened as in use for the cleaner, and releases the one shown
    /// before. "Clean now" withdraws this window's foreground announcement for its pass, so
    /// without this an old capture open here could be deleted under the editor.
    pub(super) fn hold_open(&mut self, id: CaptureId) {
        if self.in_use.as_ref().is_some_and(|open| open.id() == id) {
            return;
        }
        let Ok(root) = self.root.as_ref() else {
            self.in_use = None;
            return;
        };
        self.in_use = match mdcap_library::in_use::hold(root, id) {
            Ok(open) => Some(open),
            Err(error) => {
                // The scheduled cleaner still yields to this window's announcement;
                // "Clean now", which withdraws it, refuses to run without the mark.
                eprintln!("Could not mark {id} as open for cleanup: {error}");
                None
            }
        };
    }

    /// The capture this window holds open for the cleaner, if any.
    pub(crate) fn open_capture(&self) -> Option<CaptureId> {
        self.in_use.as_ref().map(mdcap_library::in_use::Open::id)
    }

    pub(super) fn reload(&mut self, cx: &mut Cx<'_, Msg>, id: CaptureId) {
        self.publish_selection(None);
        self.outline = None;
        self.outline_begun = false;
        self.written = None;
        self.cancel.store(true, Ordering::Relaxed);
        self.generation += 1;
        self.cancel = Arc::new(AtomicBool::new(false));
        self.state = State::Loading { slow: false };
        self.start_load(cx, id);
    }

    pub(super) fn publish_selection(&mut self, id: Option<CaptureId>) {
        if let Some(status) = &mut self.selection_status
            && let Err(error) = status.publish(id)
        {
            eprintln!("Cannot publish the main window selection: {error}");
        }
    }

    /// The window's next step for the resident's answer at `now`. It keeps how long the
    /// resident has gone unanswered and remembers a version mismatch for the notice.
    pub(super) fn admission_gate(
        &mut self,
        admission: reuse::Admission,
        now: Instant,
        hidden: bool,
        background: bool,
    ) -> reuse::Show {
        let unanswered_for = if admission == reuse::Admission::Unanswered {
            now.saturating_duration_since(*self.unanswered_since.get_or_insert(now))
        } else {
            self.unanswered_since = None;
            Duration::ZERO
        };
        let gate = reuse::gate(admission, unanswered_for, hidden, background);
        self.restart_notice |= gate.restart_notice;
        if gate.show == reuse::Show::Defer {
            self.deferred_since.get_or_insert(now);
        } else {
            self.deferred_since = None;
        }
        gate.show
    }

    /// When a deferred window asks the resident again.
    pub(super) fn next_admission_check(
        &self,
        admission: reuse::Admission,
        now: Instant,
    ) -> Instant {
        let deferred_for = self
            .deferred_since
            .map_or(Duration::ZERO, |since| now.saturating_duration_since(since));
        now + reuse::defer_delay(admission, deferred_for)
    }

    pub(super) fn show_when_admitted(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.closing.requested {
            return;
        }
        let admission = reuse::admission(self.instance.as_deref());
        let noticed = self.restart_notice;
        match self.admission_gate(admission, cx.now(), cx.hidden(), cx.background()) {
            reuse::Show::Defer => cx.timer_at(
                SHOW_WHEN_ADMITTED,
                self.next_admission_check(admission, cx.now()),
            ),
            reuse::Show::Reveal => {
                if let Some(saved) = self.pending_place.take() {
                    cx.restore_place(&saved);
                }
                cx.show_window();
            }
            reuse::Show::Activate => {
                if let Some(saved) = self.pending_place.take() {
                    cx.restore_place(&saved);
                }
                reuse::activate(cx.window());
            }
            reuse::Show::Stay => {}
        }
        if noticed != self.restart_notice {
            cx.request_redraw_all();
        }
    }

    /// The snapshot's entry for the selected capture.
    pub(super) fn current_entry(&self) -> Option<&mdcap_library::HistoryEntry> {
        self.history.entry(self.id?)
    }

    /// Whether a load that read `entry` is out of date: the snapshot now holds a different
    /// entry for the selected capture.
    pub(super) fn superseded(&self, entry: Option<&mdcap_library::HistoryEntry>) -> bool {
        self.history.has_snapshot
            && self
                .current_entry()
                .is_some_and(|current| Some(current) != entry)
    }

    /// Bring the pane in line with a new snapshot or a finished output. A shown screenshot
    /// whose journal state changed, and an error that was produced from an older entry, are
    /// loaded again from the current entry. That load reads exactly the current entry, so it
    /// is not repeated until the entry changes again.
    pub(super) fn reconcile_screenshot(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.screenshot_output
            || !self.history.has_snapshot
            || matches!(&self.state, State::Screenshot(viewer) if viewer.dirty())
        {
            return;
        }
        let Some(id) = self.id else { return };
        let reload = match (&self.state, self.current_entry()) {
            (State::Screenshot(_), None) => {
                self.publish_selection(None);
                self.shown_from = None;
                self.state = State::Error("It was removed from the library.".into());
                // The next older one takes its place, as when it is deleted here.
                let entries = &self.history.entries;
                let next = entries.iter().find(|entry| entry.capture.id < id);
                if let Some(next) = next.or(entries.last()).map(|entry| entry.capture.id) {
                    self.say(cx, "This capture was deleted");
                    self.select(cx, next);
                }
                false
            }
            (State::Screenshot(viewer), Some(entry)) => !viewer.source.matches(entry),
            (State::Error(_), Some(entry)) => {
                entry.capture.kind == CaptureKind::Screenshot
                    && self.shown_from.as_ref() != Some(entry)
            }
            _ => false,
        };
        if reload {
            self.reload(cx, id);
        }
    }

    pub(super) fn start_load(&mut self, cx: &mut Cx<'_, Msg>, id: CaptureId) {
        self.shown_from = None;
        self.hold_open(id);
        let entry = self.current_entry().cloned();
        let given = entry.clone();
        let proxy = self.item_sender(cx);
        let root = self
            .root
            .as_ref()
            .map(Clone::clone)
            .map_err(ToString::to_string);
        let cancel = Arc::clone(&self.cancel);
        // The worker owns only read-only inputs. Detach it so that stalled I/O cannot
        // keep the editor alive after close.
        let started = std::thread::Builder::new()
            .name("capture open".into())
            .spawn(move || {
                let loaded = guarded_load(given, || match root {
                    Ok(root) => load_entry(&root, id, entry, cancel),
                    Err(e) => Loaded {
                        state: State::Error(format!("Cannot open the library: {e}")),
                        entry: None,
                    },
                });
                proxy(Msg::Loaded(Box::new(loaded)));
            });
        match started {
            Ok(worker) => {
                track_worker(worker);
                cx.timer_at(OPEN_DEADLINE, Instant::now() + OPEN_TIMEOUT);
            }
            Err(e) => self.state = State::Error(format!("Cannot start opening capture: {e}")),
        }
    }

    /// Serve the open requests the inbox accepted: the latest named capture is selected and
    /// the window comes up when capture allows.
    pub(super) fn serve_opens(&mut self, cx: &mut Cx<'_, Msg>, requests: Vec<reuse::Route>) {
        if requests.is_empty() || self.endpoint.is_none() {
            return;
        }
        self.take_back_close();
        self.annotation_close = None;
        self.output_close = None;
        cx.cancel_timer(SAVE_DEADLINE);
        self.refresh_history(cx);
        let mut capture = None;
        let mut page = None;
        for route in requests {
            match route {
                reuse::Route::Main => {}
                reuse::Route::Settings => page = Some(true),
                reuse::Route::Updates => {
                    self.settings.show_updates();
                    page = Some(true);
                }
                reuse::Route::Capture(id) => {
                    capture = Some(id);
                    page = Some(false);
                }
            }
        }
        if let Some(id) = capture {
            self.keep_asked_for(cx, id);
            self.select(cx, id);
        }
        match page {
            Some(true) => self.open_settings(cx),
            Some(false) => {
                self.settings.shown = false;
                self.settings.drop_question();
                self.in_library = false;
            }
            None => {}
        }
        self.show_when_admitted(cx);
    }
}
