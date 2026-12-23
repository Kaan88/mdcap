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

#[derive(Default)]
pub(super) struct CloseProgress {
    pub(super) requested: bool,
    pub(super) force_trim: bool,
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

/// The shared grace period for the preview workers to release their devices.
pub(super) const PREVIEW_CLOSE_WAIT: Duration = Duration::from_secs(1);

impl Shell {
    pub(super) fn request_close(&mut self, cx: &mut Cx<'_, Msg>) {
        // Closing is a no to whatever is being asked.
        self.dialogs.close();
        // Edits that could not be saved never keep the window open for good, and are never
        // dropped without the user having been told: the first close says what closing
        // will do, the second one does it.
        if let State::Screenshot(viewer) = &mut self.state
            && !viewer.close_requested()
        {
            cx.request_redraw_all();
            return;
        }
        if self.flush_annotations(cx) {
            self.begin_close(cx, false);
        } else {
            self.annotation_close = true;
        }
    }

    pub(super) fn allows_close(&mut self) -> bool {
        if self.library.taking {
            // It closes when the files are out.
            self.library.close_after = true;
            return false;
        }
        if self.screenshot_output {
            return false;
        }
        if self.exporting.is_some() {
            self.close_refused = true;
            false
        } else {
            true
        }
    }

    pub(super) fn begin_close(&mut self, cx: &mut Cx<'_, Msg>, force_trim: bool) {
        if !self.allows_close() {
            cx.request_redraw_all();
            return;
        }
        self.next_item = None;
        let was_waiting = self.closing.waiting_for_save(&self.save);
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
        cx.request_redraw_all();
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
