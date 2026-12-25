//! Closing the window: what a close waits for, and how the workers are let go.

use super::*;

#[derive(Default, PartialEq, Eq)]
pub(super) enum SaveStatus {
    #[default]
    Saved,
    Saving,
    Failed,
    Conflict,
}

#[derive(Default)]
pub(super) struct SaveProgress {
    pub(super) edit: u64,
    pub(super) status: SaveStatus,
}

/// Who asked the window to close.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Closer {
    User,
    /// The updater, whose Setup is ready. Its close never gives anything up.
    Update,
}

#[derive(Default)]
pub(super) struct CloseProgress {
    pub(super) requested: bool,
    pub(super) force_trim: bool,
    /// Only the updater asked. A close that fails is taken back, so that the window can be used.
    pub(super) for_update: bool,
}

impl CloseProgress {
    pub(super) fn can_close(&self, save: &SaveProgress, exporting: bool) -> bool {
        self.requested && (save.status == SaveStatus::Saved || self.force_trim) && !exporting
    }

    pub(super) fn waiting_for_save(&self, save: &SaveProgress) -> bool {
        self.requested && save.status == SaveStatus::Saving && !self.force_trim
    }

    pub(super) fn on_save_deadline(&self, save: &SaveProgress) -> Option<&'static str> {
        self.waiting_for_save(save)
            .then_some("The trim save is taking longer than expected.")
    }
}

impl SaveProgress {
    pub(super) fn acknowledge(&mut self, edit: u64, result: &io::Result<()>) -> bool {
        if edit != self.edit || self.status != SaveStatus::Saving {
            return false;
        }
        self.status = match result {
            Ok(()) => SaveStatus::Saved,
            Err(error) if trim::is_conflict(error) => SaveStatus::Conflict,
            Err(_) => SaveStatus::Failed,
        };
        true
    }
}

pub(super) const SAVE_TIMEOUT: Duration = Duration::from_secs(3);

/// What a close says that waits for something on its way out.
const CLOSES_LATER: &str = "The window closes when this is done";

/// The shared grace period for the preview workers to release their devices.
pub(super) const PREVIEW_CLOSE_WAIT: Duration = Duration::from_secs(1);

impl Shell {
    /// The user closes the window.
    pub(super) fn request_close(&mut self, cx: &mut Cx<'_, Msg>) {
        // Closing is a no to whatever is being asked.
        self.dialogs.close();
        self.close_for(cx, Closer::User);
    }

    pub(super) fn close_for(&mut self, cx: &mut Cx<'_, Msg>, closer: Closer) {
        if self.update_costs_more(cx) {
            return;
        }
        if !self.may_close(closer) {
            self.view_changed(cx);
            return;
        }
        if self.flush_annotations(cx) {
            self.begin_close(cx, closer, false);
        } else if self.annotation_close != Some(Closer::User) {
            self.annotation_close = Some(closer);
        }
    }

    /// Whether the shown capture lets the window close. Edits that could not be saved never
    /// keep the window open for good, and are never dropped without the user having been told:
    /// the first close says what closing will do, the second one does it.
    pub(super) fn may_close(&mut self, closer: Closer) -> bool {
        let State::Screenshot(viewer) = &mut self.state else {
            return true;
        };
        let may = match closer {
            Closer::User => viewer.close_requested(),
            Closer::Update => viewer.update_requested(),
        };
        if !may {
            self.show_why();
        }
        may
    }

    /// Shows the open capture. Why the window stays is said over it, in info bars that Settings
    /// and the Library cover: unseen, the next close would do what it was to be warned of.
    pub(super) fn show_why(&mut self) {
        self.settings.leave();
        if self.id.is_some() {
            self.in_library = false;
            self.forget_origin();
        }
    }

    /// The annotations could not be saved. The edits stay on screen. A close that was waiting
    /// for them is not repeated behind the user's back: if it was the user's, the next one
    /// discards, and the info bar says so. What waited for the save is given up with it.
    /// Whether a close was waiting: another view is open then.
    pub(super) fn annotations_not_saved(&mut self, conflict: bool, error: &str) -> bool {
        let closer = self.annotation_close.take();
        self.next_item = None;
        self.queued = None;
        if let State::Screenshot(viewer) = &mut self.state {
            viewer.save_failed(conflict, error, closer == Some(Closer::User));
        }
        if closer.is_some() {
            self.show_why();
        }
        closer.is_some()
    }

    /// The window was to close and stays open because of the trim or an export. The bar that
    /// says why is over the recording.
    pub(super) fn close_failed(&mut self) {
        self.show_why();
        if self.closing.for_update {
            self.take_back_close();
        }
    }

    pub(super) fn allows_close(&mut self) -> bool {
        if self.exporting.is_some() {
            self.close_refused = true;
            false
        } else {
            true
        }
    }

    pub(super) fn begin_close(&mut self, cx: &mut Cx<'_, Msg>, closer: Closer, force_trim: bool) {
        if self.waits_for_output(closer) {
            self.say(cx, CLOSES_LATER);
            return;
        }
        if !self.allows_close() {
            self.close_failed();
            self.view_changed(cx);
            return;
        }
        self.next_item = None;
        let was_waiting = self.closing.waiting_for_save(&self.save);
        self.close_wanted(closer);
        self.pause_for_close(cx.now(), force_trim);
        cx.cancel_timer(PRESENT);
        self.release_handle(cx);
        if self.closing.force_trim {
            cx.cancel_timer(SAVE_DEADLINE);
            self.save_error = None;
        } else if self.save.status == SaveStatus::Failed {
            self.save_trim(cx);
        }
        if self.closing.waiting_for_save(&self.save) && !was_waiting {
            cx.timer_at(SAVE_DEADLINE, cx.now() + SAVE_TIMEOUT);
        }
        self.finish_close_if_ready(cx);
        if self.closing.requested && self.save_error.is_some() {
            self.close_failed();
            self.view_changed(cx);
        }
        cx.request_redraw_all();
    }

    /// "Stop" was pressed while the updater's close still waited for a save: the window stays.
    pub(super) fn update_withdrawn(&mut self) {
        if self.annotation_close == Some(Closer::Update) {
            self.annotation_close = None;
        }
        if self.output_close == Some(Closer::Update) {
            self.output_close = None;
        }
        if self.closing.for_update {
            self.take_back_close();
        }
    }

    /// The user's close stays the user's when the updater asks too.
    pub(super) fn close_wanted(&mut self, closer: Closer) {
        self.closing.for_update =
            closer == Closer::Update && (self.closing.for_update || !self.closing.requested);
    }

    pub(super) fn pause_for_close(&mut self, now: Instant, force_trim: bool) {
        self.closing.requested = true;
        self.settings.drop_question();
        self.closing.force_trim |= force_trim;
        self.held = None;
        self.transport.pause_at(now, false);
    }

    pub(super) fn finish_close_if_ready(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.closing.can_close(&self.save, self.exporting.is_some()) {
            self.close(cx);
        }
    }

    pub(super) fn close(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.update_costs_more(cx) {
            return;
        }
        // This is the close that the updater may still be waiting to ask for.
        self.settings.updates.take_close();
        // From here later launches are refused and take over once this process is gone. A
        // request accepted before this point is served instead of being lost with the window.
        let accepted = self.inbox.close();
        if !accepted.is_empty() {
            self.serve_opens(cx, accepted);
            return;
        }
        self.retire_sound();
        self.transport.worker = None;
        self.thumbs.cancel();
        self.cancel.store(true, Ordering::Relaxed);
        self.history.thumbnails.stop();
        self.delete_before_exit();
        self.endpoint.take();
        if !cx.hidden() && self.pending_place.is_none() {
            let state = mdshared_ui::window_state::capture(cx.window())
                .or_else(|| self.last_window_place.clone());
            if let Some(place) = self.window_place.flush(state.as_ref()) {
                *self.latest_place.lock().unwrap_or_else(|e| e.into_inner()) = Some(place);
            }
        }
        let _io = self.place_io.lock().unwrap_or_else(|e| e.into_inner());
        if let (Ok(root), Some(place)) = (
            &self.root,
            self.latest_place
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take(),
        ) && !root.as_os_str().is_empty()
        {
            let _ = mdcap_library::write_window_place(root, &place);
        }
        cx.hide_window();
        cx.exit();
    }

    pub(super) fn retire_sound(&mut self) {
        let deadline = Instant::now() + PREVIEW_CLOSE_WAIT;
        if let Some(ended) = self
            .transport
            .sound
            .take()
            .and_then(Sound::close_completion)
        {
            // Closing only signals the worker here. The deadline is consumed after
            // the window loop exits, so no driver wait runs in a window callback.
            SOUND_SHUTDOWN.with_borrow_mut(|pending| *pending = Some((ended, deadline)));
        }
    }
}
