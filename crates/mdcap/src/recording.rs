//! Tray-side interpretation of recorder snapshots. No I/O or clocks are read here.
use crate::args::Request;
use crate::standby::ChildId;
use mdcap_model::ids::CaptureId;
use mdcap_model::recording::DEVICE_SOUND_WARNING;
use mdcap_proto::recording::{
    AttemptId, DesiredState, Phase, ProcessIdentity, Reason, Selection, SessionToken, Status,
};

/// The balloon for a request from the completion process, which has no window of its own to
/// show one. Each recording's completion asks at most once.
pub fn completion_text(request: &Request) -> Option<&'static str> {
    match request {
        Request::CompletionLowSpace => Some(
            "Saved in mdcap. Not copied to Videos\\Screen Recordings: not enough space. mdcap will try again next time you record.",
        ),
        Request::CompletionFailed => Some(
            "Saved in mdcap. Could not copy the recording to Videos\\Screen Recordings. mdcap will try again next time you record.",
        ),
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Notice {
    pub text: String,
    pub detail: Option<String>,
}
#[derive(Debug, PartialEq, Eq)]
pub enum KeyAction {
    Stop(SessionToken, Selection, Phase),
    Ignore,
    Start,
}

#[derive(Default)]
pub struct RecordingView {
    status: Option<Status>,
    elapsed_at: u64,
    last_draw_ms: Option<u64>,
    tip: Option<String>,
    notices: Vec<(u128, u8)>,
    contact_unknown: bool,
    launch: Option<Launch>,
}

#[derive(Default)]
struct Launch {
    picker: Option<ChildId>,
    attempt: Option<(SessionToken, AttemptId)>,
    stop_deadline: Option<u64>,
    accepting: Option<ProcessIdentity>,
    capture_id: Option<CaptureId>,
    handed_off: bool,
}

impl Launch {
    fn matches(&self, status: &Status) -> bool {
        match self.attempt {
            Some((session, attempt)) => {
                status.session == session
                    && status
                        .selection
                        .is_some_and(|selection| selection.attempt == attempt)
            }
            None => self.capture_id.is_some() && self.capture_id == status.capture_id,
        }
    }
}

fn terminal(phase: Phase) -> bool {
    matches!(
        phase,
        Phase::Finished | Phase::Cancelled | Phase::Discarded | Phase::Failed
    )
}

fn kept_duration(end_100ns: u64) -> String {
    let ms = end_100ns.div_ceil(10_000);
    format!("{}.{:03} s", ms / 1000, ms % 1000)
}

impl RecordingView {
    pub fn begin_pick(&mut self) {
        self.launch = Some(Launch::default());
    }

    pub fn picker_sent(&mut self, child: ChildId) {
        if let Some(launch) = &mut self.launch {
            launch.picker = Some(child);
            launch.attempt = None;
            launch.accepting = None;
        }
    }

    pub fn picker_attempt(&mut self, child: ChildId, session: SessionToken, attempt: AttemptId) {
        if let Some(launch) = &mut self.launch
            && launch.picker == Some(child)
            && launch.attempt.is_none()
        {
            launch.attempt = Some((session, attempt));
        }
    }

    pub fn picker_accepting(
        &mut self,
        child: ChildId,
        session: SessionToken,
        attempt: AttemptId,
        process: ProcessIdentity,
    ) {
        if let Some(launch) = &mut self.launch
            && launch.picker == Some(child)
            && launch
                .attempt
                .is_none_or(|known| known == (session, attempt))
        {
            launch.attempt = Some((session, attempt));
            launch.accepting = Some(process);
        }
    }

    pub fn picker_handed_off(&mut self, child: ChildId, id: CaptureId) {
        if let Some(launch) = &mut self.launch
            && launch.picker == Some(child)
        {
            launch.handed_off = true;
            launch.capture_id = Some(id);
            self.bind_handoff();
            self.retire_finished_pick();
        }
    }

    pub fn picker_idle(&mut self) {
        if let Some(launch) = &mut self.launch {
            if launch.accepting.is_some() || launch.handed_off {
                // A picker can fail after sending Accept, even if it never reports Done.
                launch.handed_off = true;
                self.retire_finished_pick();
            } else {
                self.launch = None;
            }
        }
    }

    pub fn picker_cancelled(&mut self, child: ChildId) {
        if self
            .launch
            .as_ref()
            .is_some_and(|launch| launch.picker == Some(child))
        {
            self.launch = None;
        }
    }

    pub fn outstanding(&self) -> bool {
        self.launch.is_some()
    }

    pub fn handoff_pending(&self) -> bool {
        self.launch.as_ref().is_some_and(|launch| launch.handed_off)
    }

    fn bind_handoff(&mut self) {
        if let (Some(launch), Some(status)) = (&mut self.launch, &self.status)
            && launch.attempt.is_none()
            && launch.matches(status)
            && let Some(selection) = status.selection
        {
            launch.attempt = Some((status.session, selection.attempt));
        }
    }

    fn retire_finished_pick(&mut self) {
        if let (Some(launch), Some(status)) = (&self.launch, &self.status)
            && launch.handed_off
            && launch.matches(status)
            && terminal(status.phase)
        {
            self.launch = None;
        }
    }

    pub fn reconcile_recorder_exit(
        &mut self,
        process_alive: impl FnOnce(ProcessIdentity) -> bool,
        singleton_stopped: impl FnOnce() -> bool,
    ) -> bool {
        let Some(launch) = self.launch.as_ref().filter(|launch| launch.handed_off) else {
            return false;
        };
        if !launch
            .accepting
            .map_or_else(singleton_stopped, |process| !process_alive(process))
        {
            return false;
        }
        let clear_status = self
            .status
            .as_ref()
            .is_some_and(|status| launch.matches(status));
        self.launch = None;
        if clear_status {
            self.contact_lost();
        }
        true
    }

    pub fn defer_stop(&mut self, now_ms: u64) -> bool {
        if let Some(launch) = &mut self.launch {
            launch
                .stop_deadline
                .get_or_insert(now_ms.saturating_add(12_000));
            true
        } else {
            false
        }
    }

    pub fn stop_deadline(&self) -> Option<u64> {
        self.launch.as_ref()?.stop_deadline
    }

    pub fn expire_stop(&mut self, now_ms: u64) -> bool {
        if let Some(launch) = &mut self.launch
            && launch
                .stop_deadline
                .is_some_and(|deadline| now_ms >= deadline)
        {
            launch.stop_deadline = None;
            true
        } else {
            false
        }
    }

    pub fn take_deferred_stop(&mut self) -> Option<(SessionToken, Selection, Phase)> {
        let stop = self.stop_action()?;
        let launch = self.launch.as_mut()?;
        launch.stop_deadline.take().map(|_| stop)
    }

    fn stop_action(&self) -> Option<(SessionToken, Selection, Phase)> {
        let status = self.status.as_ref()?;
        if self
            .launch
            .as_ref()
            .is_some_and(|launch| !launch.matches(status))
        {
            return None;
        }
        if matches!(
            status.phase,
            Phase::Arming | Phase::Armed | Phase::Starting | Phase::Running | Phase::Paused
        ) && status.desired != Some(DesiredState::Stopped)
        {
            Some((status.session, status.selection?, status.phase))
        } else {
            None
        }
    }

    /// A native popup can remain open while the watcher reports a different take.
    pub fn dispatch_displayed_stop(
        &self,
        displayed: Option<(SessionToken, Selection, Phase)>,
        send: impl FnOnce(SessionToken, Selection, Phase),
    ) {
        if let Some((session, selection, phase)) = displayed
            && self
                .stop_action()
                .is_some_and(|(current_session, current_selection, _)| {
                    (current_session, current_selection) == (session, selection)
                })
        {
            send(session, selection, phase);
        }
    }

    /// Dispatch only the take and direction represented by the menu that was shown.
    pub fn dispatch_displayed_toggle(&self, displayed: Option<(SessionToken, Selection, DesiredState)>, send: impl FnOnce(SessionToken, Selection, DesiredState)) {
        if let Some((session, selection, desired)) = displayed
            && self.matches_pause_action(&(session, selection, desired.clone()))
        { send(session, selection, desired); }
    }
    pub fn matches_pause_action(&self, displayed: &(SessionToken, Selection, DesiredState)) -> bool {
        self.pause_action().as_ref() == Some(displayed)
    }
    pub fn pause_action(&self) -> Option<(SessionToken, Selection, DesiredState)> {
        if self.contact_unknown { return None; }
        let status = self.status.as_ref()?;
        if status.discard_confirmation.is_some() || status.desired == Some(DesiredState::Stopped) { return None; }
        let desired = match status.phase {
            Phase::Running => DesiredState::Paused,
            Phase::Paused => DesiredState::Running,
            _ => return None,
        };
        Some((status.session, status.selection?, desired))
    }
    pub fn update(&mut self, status: Status, now_ms: u64) -> Option<Notice> {
        if let Some(old) = &self.status
            && old.session == status.session
            && status.sequence < old.sequence
        {
            return None;
        }
        let changed = self.status.as_ref().is_none_or(|old| {
            old.session != status.session
                || old.elapsed_100ns != status.elapsed_100ns
                || old.phase != status.phase
                || (old.reason != status.reason && status.phase == Phase::Paused)
        });
        let refresh_paused = status.phase == Phase::Paused && changed;
        if changed {
            self.elapsed_at = now_ms;
        }
        let diagnostic = |operation: &str, detail: &str, code: Option<i32>| {
            format!("{operation}: {detail} (code {code:?})")
        };
        let notice =
            if status.controls_unavailable
                && matches!(
                    status.phase,
                    Phase::Starting | Phase::Running | Phase::Paused
                )
                && !self.notices.contains(&(status.session.0, 7))
            {
                Some((
                    7,
                    Notice {
                        text:
                            "Recording controls could not be shown. Use the tray to stop recording."
                                .into(),
                        detail: None,
                    },
                ))
            } else {
                match (&status.phase, &status.reason, status.kept_100ns) {
            (Phase::Finished, Some(Reason::ControlsUnavailable), _) => Some((
                11,
                Notice {
                    text: "Recording stopped because its controls were unavailable.".into(),
                    detail: None,
                },
            )),
            (Phase::Finished, _, Some(_)) => Some((
                10,
                Notice {
                    text: "Recording saved. The library entry is pending recovery.".into(),
                    detail: None,
                },
            )),

            (
                Phase::Failed,
                Some(Reason::DiscardPending {
                    operation,
                    detail,
                    code,
                }),
                _,
            ) => Some((
                11,
                Notice {
                    text: "Discard will finish the next time mdcap starts.".into(),
                    detail: Some(diagnostic(operation, detail, *code)),
                },
            )),
            (
                Phase::Failed,
                Some(Reason::DiscardFailed {
                    operation,
                    detail,
                    code,
                }),
                kept,
            ) => {
                let (kind, text) = match kept {
                    Some(end) => (
                        6,
                        format!(
                            "Discard failed. The recording was kept ({}).",
                            kept_duration(end)
                        ),
                    ),
                    None => (5, "Discard failed. Details are in the log.".into()),
                };
                Some((
                    kind,
                    Notice {
                        text,
                        detail: Some(diagnostic(operation, detail, *code)),
                    },
                ))
            }
            (Phase::Failed, reason, Some(kept)) => {
                let duration = kept_duration(kept);
                let detail = match reason {
                    Some(Reason::Diagnostic {
                        operation,
                        detail,
                        code,
                    }) => diagnostic(operation, detail, *code),
                    _ => format!("{reason:?}"),
                };
                Some((
                    4,
                    Notice {
                        text: format!("Recording failed. Kept {duration}. Details are in the log."),
                        detail: Some(detail),
                    },
                ))
            }
            (
                Phase::Failed,
                Some(Reason::Diagnostic {
                    operation,
                    detail,
                    code,
                }),
                None,
            ) => Some((
                3,
                Notice {
                    text: if detail == mdcap_model::recording::MEDIA_FEATURE_PACK_REQUIRED {
                        detail.clone()
                    } else {
                        "Recording failed. Details are in the log.".into()
                    },

                    detail: Some(diagnostic(operation, detail, *code)),
                },
            )),
            (Phase::Failed, reason, None) => {
                let text = reason.as_ref().and_then(Reason::window_start_notice);
                Some((
                    3,
                    Notice {
                        text: text
                            .unwrap_or("Recording failed. Details are in the log.")
                            .into(),
                        detail: text.is_none().then(|| format!("{reason:?}")),
                    },
                ))
            }
            (Phase::Paused, Some(Reason::TargetMinimized), _) => Some((
                8,
                Notice {
                    text: "Recording paused: the window was minimized or hidden. Restore it, then Resume.".into(),
                    detail: None,
                },
            )),
            (_, Some(Reason::DiskLow { free_bytes }), _) => Some((
                1,
                Notice {
                    text: if *free_bytes == 0 {
                        "Recording stopped: free disk space is unavailable or exhausted."
                    } else {
                        "Recording stopped: disk space is low."
                    }
                    .into(),
                    detail: None,
                },
            )),
            (_, Some(Reason::TargetClosed), _) => Some((
                2,
                Notice {
                    text: "The capture target changed or closed.".into(),
                    detail: None,
                },
            )),
            (_, Some(Reason::ControlsUnavailable), _) => Some((
                11,
                Notice {
                    text: "Recording stopped because its controls were unavailable.".into(),
                    detail: None,
                },
            )),
            (
                _,
                Some(Reason::Diagnostic {
                    operation,
                    detail,
                    code,
                }),
                _,
            ) if operation == "recording controls" => Some((
                7,
                Notice {
                    text: "Recording controls could not be shown. Use the tray to stop recording."
                        .into(),
                    detail: Some(diagnostic(operation, detail, *code)),
                },
            )),
            _ => None,
        }
            };
        let mut take_notice = |(kind, notice)| {

            let key = (status.session.0, kind);
            if self.notices.contains(&key) {
                None
            } else {
                if self.notices.len() >= 64 {
                    self.notices.remove(0);
                }
                self.notices.push(key);
                Some(notice)
            }
        };
        let mut notice = notice.and_then(&mut take_notice);
        if matches!(
            status.phase,
            Phase::Finalizing | Phase::Finished | Phase::Failed
        ) && let Some(detail) = &status.sound_warning
            && let Some(sound) = take_notice(sound_notice(detail))
        {
            if let Some(existing) = &mut notice {
                existing.text.push(' ');
                existing.text.push_str(&sound.text);
                if let Some(detail) = &sound.detail {
                    let diagnostic = existing.detail.get_or_insert_with(String::new);
                    if !diagnostic.is_empty() {
                        diagnostic.push('\n');
                    }
                    diagnostic.push_str(detail);
                }
            } else {
                notice = Some(sound);
            }
        }
        let was_active = self.active();
        let was_unknown = self.contact_unknown;
        self.contact_unknown = false;
        self.status = Some(status);
        self.bind_handoff();
        self.retire_finished_pick();
        if !self.active() {
            self.tip = None;
            self.last_draw_ms = None;
        } else if !was_active || was_unknown || refresh_paused {
            self.last_draw_ms = None;
            self.refresh_tip(now_ms);
        }
        notice
    }
    pub fn disconnect(&mut self) {
        if self.active() {
            self.contact_unknown = true;
            self.tip = Some("mdcap: recording status unknown".into());
            self.last_draw_ms = None;
            return;
        }
        self.status = None;
        self.tip = None;
        self.last_draw_ms = None;
    }
    pub fn contact_lost(&mut self) {
        self.contact_unknown = false;
        self.status = None;
        self.tip = None;
        self.last_draw_ms = None;
    }
    pub fn timer_needed(&self) -> bool {
        self.active() && !self.contact_unknown && self.status.as_ref().is_none_or(|s| s.phase != Phase::Paused)
    }
    pub fn active(&self) -> bool {
        self.status.as_ref().is_some_and(|s| {
            matches!(
                s.phase,
                Phase::Starting
                    | Phase::Running
                    | Phase::Paused
                    | Phase::Stopping
                    | Phase::Finalizing
            )
        })
    }

    pub(crate) fn live_capture(&self) -> Option<mdcap_model::ids::CaptureId> {
        let status = self.status.as_ref()?;
        if matches!(
            status.phase,
            Phase::Idle | Phase::Finished | Phase::Cancelled | Phase::Discarded | Phase::Failed
        ) {
            None
        } else {
            status.capture_id
        }
    }
    pub fn key_action(&self, connecting: bool, standby_busy: bool) -> KeyAction {
        if let Some((session, selection, phase)) = self.stop_action() {
            return KeyAction::Stop(session, selection, phase);
        }
        if connecting || standby_busy || self.outstanding() {
            return KeyAction::Ignore;
        }
        if let Some(s) = &self.status
            && !matches!(
                s.phase,
                Phase::Idle | Phase::Finished | Phase::Cancelled | Phase::Discarded | Phase::Failed
            )
        {
            return KeyAction::Ignore;
        }
        KeyAction::Start
    }
    /// Called only from the one-second timer, using monotonic milliseconds.
    pub fn refresh_tip(&mut self, now_ms: u64) -> bool {
        if !self.active() {
            let changed = self.tip.take().is_some();
            return changed;
        }
        if self.contact_unknown {
            return false;
        }
        if self
            .last_draw_ms
            .is_some_and(|last| now_ms.saturating_sub(last) < 1000)
        {
            return false;
        }
        let s = self.status.as_ref().unwrap();
        let extra_ms = if s.phase == Phase::Running {
            now_ms.saturating_sub(self.elapsed_at)
        } else {
            0
        };
        let seconds = (s.elapsed_100ns / 10_000).saturating_add(extra_ms) / 1000;
        self.last_draw_ms = Some(now_ms);
        let activity = if s.phase == Phase::Paused {
            if s.reason == Some(Reason::TargetMinimized) {
                "Paused (window minimized or hidden)"
            } else {
                "Paused"
            }
        } else {
            "recording"
        };
        let tip = format!(
            "mdcap: {activity} {:02}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        );
        let changed = self.tip.as_ref() != Some(&tip);
        self.tip = Some(tip);
        changed
    }
    pub fn tip(&self) -> Option<&str> {
        self.tip.as_deref()
    }
}

fn sound_notice(detail: &str) -> (u8, Notice) {
    if detail == DEVICE_SOUND_WARNING {
        (9, Notice { text: detail.into(), detail: None })
    } else {
        (9, Notice {
            text: "System sound is missing or incomplete in this recording.".into(),
            detail: Some(detail.into()),
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn recoverable_and_permanent_sound_notices_share_one_key_per_take() {
        let mut view = RecordingView::default();
        let mut current = status(Phase::Finalizing);
        current.sound_warning = Some(DEVICE_SOUND_WARNING.into());
        assert_eq!(view.update(current.clone(), 0).unwrap().text, DEVICE_SOUND_WARNING);
        current.phase = Phase::Finished;
        current.sequence += 1;
        current.sound_warning = Some("No system sound endpoint opened".into());
        assert!(view.update(current, 1).is_none());
    }

    #[test]
    fn r16b_window_pause_has_a_tip_and_one_notice() {
        let mut view = RecordingView::default();
        let mut paused = status(Phase::Paused);
        paused.reason = Some(Reason::TargetMinimized);
        paused.elapsed_100ns = 10_000_000;
        let notice = view.update(paused.clone(), 0).expect("paused notice");
        assert_eq!(notice.text, "Recording paused: the window was minimized or hidden. Restore it, then Resume.");
        assert_eq!(view.tip(), Some("mdcap: Paused (window minimized or hidden) 00:00:01"));
        assert!(view.update(paused.clone(), 1_000).is_none());
        let mut resumed = paused.clone();
        resumed.phase = Phase::Running;
        resumed.reason = None;
        resumed.sequence += 1;
        assert!(view.update(resumed.clone(), 2_000).is_none());
        paused.sequence = resumed.sequence + 1;
        paused.elapsed_100ns = 20_000_000;
        assert!(view.update(paused, 3_000).is_none());
        assert_eq!(view.tip(), Some("mdcap: Paused (window minimized or hidden) 00:00:02"));
    }

    use super::*;
    use mdcap_model::{
        keytable::Mode,
        recording::{AttemptId, Recorder},
    };
    #[test]
    fn controls_failure_notifies_once_while_recording() {
        let mut view = RecordingView::default();
        let mut value = status(Phase::Running);
        value.reason = Some(Reason::Diagnostic {
            operation: "recording controls".into(),
            detail: "exclusion unavailable".into(),
            code: None,
        });
        assert!(
            view.update(value.clone(), 0)
                .unwrap()
                .text
                .contains("controls")
        );
        assert!(view.update(value, 1).is_none());
    }

    #[test]
    fn retained_controls_failure_is_not_hidden_by_other_warning() {
        let mut view = RecordingView::default();
        let mut value = status(Phase::Running);
        value.controls_unavailable = true;
        value.reason = Some(Reason::Diagnostic {
            operation: "capture border".into(),
            detail: "denied".into(),
            code: None,
        });
        assert!(
            view.update(value.clone(), 0)
                .unwrap()
                .text
                .contains("controls")
        );
        assert!(view.update(value, 1).is_none());
    }

    #[test]
    fn notice_history_is_bounded_across_sessions() {
        let mut view = RecordingView::default();
        for session in 1..=100 {
            let mut value = status(Phase::Stopping);
            value.session = SessionToken(session);
            value.reason = Some(Reason::DiskLow { free_bytes: 1 });
            assert!(view.update(value, 0).is_some());
        }
        assert_eq!(view.notices.len(), 64);
    }

    #[test]
    fn lost_contact_disables_timer_and_inactivates_view() {
        let mut view = RecordingView::default();
        view.update(status(Phase::Running), 0);
        assert!(view.timer_needed());
        view.disconnect();
        assert!(!view.timer_needed());
        view.contact_lost();
        assert!(!view.active());
        assert!(!view.timer_needed());
        assert_eq!(view.key_action(false, false), KeyAction::Start);
    }
    #[test]
    fn active_disconnect_marks_recording_status_unknown_until_reattached() {
        let mut view = RecordingView::default();
        let mut value = status(Phase::Running);
        view.update(value.clone(), 0);
        view.disconnect();
        assert!(view.active());
        assert_eq!(view.tip(), Some("mdcap: recording status unknown"));
        assert!(!view.refresh_tip(5_000));
        value.sequence += 1;
        view.update(value, 6_000);
        assert!(view.tip().unwrap().contains("recording 00:"));
    }
    fn status(phase: Phase) -> Status {
        let mut s = Recorder::new(SessionToken(1)).status().clone();
        s.phase = phase;
        s.selection = Some(Selection {
            attempt: AttemptId(1),
            generation: 1,
        });
        s
    }

    #[test]
    fn displayed_toggle_is_revalidated_against_direction_and_take() {
        let mut view = RecordingView::default();
        let mut current = status(Phase::Running);
        view.update(current.clone(), 0);
        let shown = view.pause_action().unwrap();
        assert!(view.matches_pause_action(&shown));
        let sent = std::cell::Cell::new(false);
        view.dispatch_displayed_toggle(Some(shown.clone()), |_, _, _| sent.set(true));
        assert!(sent.replace(false));
        current.phase = Phase::Paused;
        current.sequence += 1;
        view.update(current.clone(), 1);
        assert!(!view.matches_pause_action(&shown));
        view.dispatch_displayed_toggle(Some(shown.clone()), |_, _, _| sent.set(true));
        assert!(!sent.get());
        current.phase = Phase::Running;
        current.session = SessionToken(2);
        view.update(current, 2);
        assert!(!view.matches_pause_action(&shown));
        view.dispatch_displayed_toggle(Some(shown), |_, _, _| sent.set(true));
        assert!(!sent.get());
    }
    #[test]
    fn record_key_blocks_start_for_armed_and_connecting() {
        let mut view = RecordingView::default();
        assert_eq!(view.key_action(false, false), KeyAction::Start);
        assert_eq!(view.key_action(true, false), KeyAction::Ignore);
        let s = status(Phase::Armed);
        view.update(s.clone(), 0);
        assert_eq!(
            view.key_action(false, false),
            KeyAction::Stop(s.session, s.selection.unwrap(), s.phase)
        );
        let mut idle = status(Phase::Idle);
        idle.sequence = 1;
        view.update(idle, 0);
        assert_eq!(view.key_action(false, false), KeyAction::Start);
        let mut finish = status(Phase::Finalizing);
        finish.sequence = 2;
        view.update(finish, 0);
        assert_eq!(view.key_action(false, false), KeyAction::Ignore);
        let mut finished = status(Phase::Finished);
        finished.sequence = 3;
        view.update(finished, 0);
        assert_eq!(view.key_action(false, false), KeyAction::Start);
    }

    #[test]
    fn displayed_stop_only_targets_the_displayed_session_and_selection() {
        let mut view = RecordingView::default();
        let mut current = status(Phase::Running);
        view.update(current.clone(), 0);
        let shown = view.stop_action();
        let mut sent = None;
        view.dispatch_displayed_stop(shown, |session, selection, phase| {
            sent = Some((session, selection, phase))
        });
        assert_eq!(sent, shown);
        assert!(sent.is_some());

        current.sequence += 1;
        current.selection.as_mut().unwrap().attempt = AttemptId(2);
        view.update(current.clone(), 1);
        view.dispatch_displayed_stop(shown, |_, _, _| panic!("stopped another selection"));

        current.session = SessionToken(2);
        current.selection = shown.map(|(_, selection, _)| selection);
        view.update(current.clone(), 2);
        view.dispatch_displayed_stop(shown, |_, _, _| panic!("stopped another session"));

        let shown = view.stop_action();
        current.sequence += 1;
        current.phase = Phase::Finalizing;
        view.update(current, 3);
        view.dispatch_displayed_stop(shown, |_, _, _| panic!("stopped a finalizing take"));
    }

    #[test]
    fn second_key_before_watch_or_after_picker_done_stops_only_the_outstanding_take() {
        for press_after_done in [false, true] {
            let mut view = RecordingView::default();
            view.begin_pick();
            view.picker_sent(1);
            let mut current = status(Phase::Running);
            let id = CaptureId::new(8, 1);
            current.capture_id = Some(id);
            let attempt = current.selection.unwrap().attempt;
            if press_after_done {
                view.picker_attempt(1, current.session, attempt);
                view.picker_handed_off(1, id);
            }
            assert_eq!(
                view.key_action(!press_after_done, !press_after_done),
                KeyAction::Ignore
            );
            assert!(view.defer_stop(0));
            assert_eq!(view.take_deferred_stop(), None);

            // An idle snapshot and an unrelated take must never consume the deferred key.
            view.update(status(Phase::Idle), 0);
            let mut unrelated = current.clone();
            unrelated.session = SessionToken(7);
            view.update(unrelated, 0);
            assert_eq!(view.take_deferred_stop(), None);
            view.update(current.clone(), 1);
            if !press_after_done {
                assert_eq!(view.take_deferred_stop(), None);
                view.picker_attempt(2, current.session, attempt);
                assert_eq!(view.take_deferred_stop(), None);
                view.picker_attempt(1, current.session, attempt);
                view.picker_handed_off(1, id);
            }
            assert_eq!(
                view.take_deferred_stop(),
                Some((current.session, current.selection.unwrap(), current.phase))
            );
            assert_eq!(view.take_deferred_stop(), None);

            current.phase = Phase::Finished;
            current.sequence += 1;
            view.update(current, 2);
            assert_eq!(view.key_action(false, false), KeyAction::Start);
        }
    }

    #[test]
    fn failed_or_cancelled_pick_does_not_pass_its_deferred_key_to_a_new_pick() {
        let mut view = RecordingView::default();
        view.begin_pick();
        view.picker_sent(1);
        view.picker_attempt(1, SessionToken(1), AttemptId(1));
        assert!(view.defer_stop(0));
        view.picker_idle();
        assert_eq!(view.key_action(false, false), KeyAction::Start);
        view.begin_pick();
        view.picker_sent(2);
        let running = status(Phase::Running);
        view.picker_attempt(2, running.session, running.selection.unwrap().attempt);
        view.update(running, 0);
        assert_eq!(view.take_deferred_stop(), None);
    }

    #[test]
    fn a_lost_picker_during_accept_blocks_start_until_that_recorder_exits() {
        let mut view = RecordingView::default();
        view.begin_pick();
        view.picker_sent(1);
        let recorder = ProcessIdentity {
            pid: 5,
            created_at: 100,
        };
        view.picker_accepting(1, SessionToken(1), AttemptId(1), recorder);
        view.picker_idle();
        assert_eq!(view.key_action(false, false), KeyAction::Ignore);
        assert!(!view.reconcile_recorder_exit(|identity| identity == recorder, || false));
        assert!(view.reconcile_recorder_exit(
            |identity| {
                assert_eq!(identity, recorder);
                false
            },
            || false
        ));
        assert_eq!(view.key_action(false, false), KeyAction::Start);
    }

    #[test]
    fn a_legacy_handoff_binds_only_the_reported_capture_and_expires_an_unanswered_stop() {
        let mut view = RecordingView::default();
        view.begin_pick();
        view.picker_sent(1);
        let id = CaptureId::new(8, 1);
        view.picker_handed_off(1, id);
        assert!(view.defer_stop(10));
        let mut running = status(Phase::Running);
        running.capture_id = Some(CaptureId::new(9, 1));
        view.update(running.clone(), 11);
        assert_eq!(view.take_deferred_stop(), None);
        assert!(!view.expire_stop(12_009));
        assert!(view.expire_stop(12_010));
        assert!(!view.expire_stop(12_011));
        assert!(view.defer_stop(12_012));
        running.capture_id = Some(id);
        running.sequence += 1;
        view.update(running.clone(), 12_013);
        assert_eq!(
            view.take_deferred_stop(),
            Some((running.session, running.selection.unwrap(), Phase::Running))
        );
        running.phase = Phase::Finished;
        running.capture_id = None;
        running.sequence += 1;
        view.update(running, 12_014);
        assert_eq!(view.key_action(false, false), KeyAction::Start);
    }
    #[test]
    fn recoverable_device_warning_uses_the_less_severe_notice() {
        let mut view = RecordingView::default();
        let mut value = status(Phase::Running);
        value.sound_warning = Some(DEVICE_SOUND_WARNING.into());
        assert!(view.update(value.clone(), 0).is_none());
        value.sequence += 1;
        value.phase = Phase::Finished;
        let notice = view.update(value, 1).unwrap();
        assert_eq!(notice.text, DEVICE_SOUND_WARNING);
        assert!(notice.detail.is_none());
    }

    #[test]
    fn sound_warning_waits_until_admission_is_closed() {
        let mut view = RecordingView::default();
        let mut status = status(Phase::Running);
        status.sound_warning = Some("loopback ended".into());
        assert!(view.update(status.clone(), 0).is_none());
        status.sequence += 1;
        status.phase = Phase::Stopping;
        status.reason = Some(Reason::DiskLow { free_bytes: 123 });
        assert!(
            view.update(status.clone(), 0)
                .unwrap()
                .text
                .contains("disk space")
        );
        status.sequence += 1;
        status.phase = Phase::Finalizing;
        let notice = view.update(status.clone(), 0).unwrap();
        assert!(notice.text.contains("System sound"));
        assert_eq!(notice.detail.as_deref(), Some("loopback ended"));
        status.sequence += 1;
        assert!(view.update(status, 0).is_none());
    }

    #[test]
    fn low_disk_notice_is_once_and_does_not_claim_completion() {
        let mut view = RecordingView::default();
        let mut s = status(Phase::Stopping);
        s.reason = Some(Reason::DiskLow { free_bytes: 123 });
        assert_eq!(
            view.update(s.clone(), 0).unwrap().text,
            "Recording stopped: disk space is low."
        );
        s.sequence += 1;
        s.reason = Some(Reason::DiskLow { free_bytes: 100 });
        assert!(view.update(s, 1).is_none());
    }

    #[test]
    fn completion_requests_carry_their_own_notice_and_nothing_else_does() {
        // A completion failure is reported by the completion process, which has no window:
        // the resident shows the words for it.
        assert_eq!(
            completion_text(&Request::CompletionLowSpace).unwrap(),
            "Saved in mdcap. Not copied to Videos\\Screen Recordings: not enough space. mdcap will try again next time you record."
        );
        let failed = completion_text(&Request::CompletionFailed).unwrap();
        assert!(failed.starts_with("Saved in mdcap."), "{failed}");
        assert!(failed.contains("Videos\\Screen Recordings"), "{failed}");
        for other in [
            Request::Menu,
            Request::Quit,
            Request::Capture(Mode::Window),
            Request::Status(String::from("s.txt")),
        ] {
            assert_eq!(completion_text(&other), None);
        }
    }
    #[test]
    fn diagnostics_only_notify_on_failure_and_hide_details() {
        let mut view = RecordingView::default();
        let mut s = status(Phase::Running);
        s.reason = Some(Reason::Diagnostic {
            operation: "encode".into(),
            detail: "secret diagnostic".into(),
            code: Some(7),
        });
        assert!(view.update(s.clone(), 0).is_none());
        s.phase = Phase::Failed;
        s.sequence += 1;
        let notice = view.update(s.clone(), 1).unwrap();
        assert_eq!(notice.text, "Recording failed. Details are in the log.");
        assert!(notice.detail.unwrap().contains("secret diagnostic"));
        s.sequence += 1;
        assert!(view.update(s, 2).is_none());
    }
    #[test]
    fn technical_operation_stays_in_log_not_user_message() {
        let mut view = RecordingView::default();
        let mut value = status(Phase::Failed);
        value.reason = Some(Reason::Diagnostic {
            operation: "QPC".into(),
            detail: "clock failed".into(),
            code: None,
        });
        let notice = view.update(value, 0).unwrap();
        assert!(!notice.text.contains("QPC"));
        assert!(notice.detail.unwrap().contains("QPC"));
    }

    #[test]
    fn a_late_kept_prefix_is_reported_once_at_its_published_duration() {
        let mut view = RecordingView::default();
        let mut failed = status(Phase::Failed);
        failed.durable.end_100ns = 30_000_000;
        let first = view.update(failed.clone(), 0).unwrap();
        assert_eq!(first.text, "Recording failed. Details are in the log.");
        failed.sequence += 1;
        failed.kept_100ns = Some(12_345_678);
        assert_eq!(
            view.update(failed.clone(), 1).unwrap().text,
            "Recording failed. Kept 1.235 s. Details are in the log."
        );
        failed.sequence += 1;
        assert!(view.update(failed, 2).is_none());
    }

    #[test]
    fn a_durable_pending_discard_announces_startup_recovery() {
        let mut view = RecordingView::default();
        let mut failed = status(Phase::Failed);
        failed.reason = Some(Reason::DiscardPending {
            operation: "request discard".into(),
            detail: "journal busy".into(),
            code: None,
        });
        let notice = view.update(failed, 0).unwrap();
        assert_eq!(
            notice.text,
            "Discard will finish the next time mdcap starts."
        );
        assert!(notice.detail.unwrap().contains("journal busy"));
    }

    #[test]
    fn discard_failure_names_the_operation_and_claims_keep_only_after_publication() {
        let mut view = RecordingView::default();
        let mut failed = status(Phase::Failed);
        failed.reason = Some(Reason::DiscardFailed {
            operation: "request discard".into(),
            detail: "journal busy".into(),
            code: None,
        });
        assert_eq!(
            view.update(failed.clone(), 0).unwrap().text,
            "Discard failed. Details are in the log."
        );
        failed.sequence += 1;
        failed.kept_100ns = Some(10_000_001);
        assert_eq!(
            view.update(failed, 1).unwrap().text,
            "Discard failed. The recording was kept (1.001 s)."
        );
    }

    #[test]
    fn a_changed_capture_target_gets_a_neutral_notice() {
        let mut view = RecordingView::default();
        let mut s = status(Phase::Stopping);
        s.reason = Some(Reason::TargetClosed);
        assert_eq!(
            view.update(s, 0).unwrap().text,
            "The capture target changed or closed."
        );
    }

    #[test]
    fn a_window_unavailable_at_start_gets_a_plain_notice() {
        let mut view = RecordingView::default();
        let mut failed = status(Phase::Failed);
        failed.reason = Some(Reason::TargetClosed);
        let notice = view.update(failed, 0).unwrap();
        assert_eq!(notice.text, "The window closed before recording started.");
        assert_eq!(notice.detail, None);
    }
    #[test]
    fn terminal_status_clears_old_recording_tooltip() {
        let mut view = RecordingView::default();
        let mut s = status(Phase::Running);
        view.update(s.clone(), 0);
        assert!(view.tip().is_some());
        s.phase = Phase::Finished;
        s.sequence += 1;
        view.update(s, 20);
        assert_eq!(view.tip(), None);
    }

    #[test]
    fn paused_tooltip_freezes_elapsed_time() {
        let mut view = RecordingView::default();
        let mut s = status(Phase::Running);
        view.update(s.clone(), 0);
        s.phase = Phase::Paused;
        s.sequence += 1;
        s.elapsed_100ns = 12_345_678;
        view.update(s, 1234);
        assert!(!view.timer_needed());
        assert_eq!(view.tip(), Some("mdcap: Paused 00:00:01"));
        assert!(!view.refresh_tip(11_234));
        assert_eq!(view.tip(), Some("mdcap: Paused 00:00:01"));
        let mut updated = status(Phase::Paused);
        updated.sequence = 3;
        updated.elapsed_100ns = 30_000_000;
        view.update(updated, 12_000);
        assert_eq!(view.tip(), Some("mdcap: Paused 00:00:03"));
    }

    #[test]
    fn recovery_can_identify_a_live_take_until_its_terminal_status() {
        let id = mdcap_model::ids::CaptureId::new(7, 1);
        let mut view = RecordingView::default();
        let mut state = status(Phase::Finalizing);
        state.capture_id = Some(id);
        view.update(state.clone(), 0);
        assert_eq!(view.live_capture(), Some(id));
        state.phase = Phase::Discarding;
        state.sequence += 1;
        view.update(state.clone(), 10);
        assert_eq!(view.live_capture(), Some(id));
        state.phase = Phase::Discarded;
        state.sequence += 1;
        view.update(state, 20);
        assert_eq!(view.live_capture(), None);
    }

    #[test]
    fn newly_active_recording_can_show_elapsed_immediately() {
        let mut view = RecordingView::default();
        let mut s = status(Phase::Running);
        view.update(s.clone(), 100);
        assert_eq!(view.tip(), Some("mdcap: recording 00:00:00"));
        s.phase = Phase::Finished;
        s.sequence += 1;
        view.update(s.clone(), 200);
        s.phase = Phase::Running;
        s.session = SessionToken(2);
        s.sequence = 0;
        s.elapsed_100ns = 20_000_000;
        view.update(s, 250);
        assert_eq!(view.tip(), Some("mdcap: recording 00:00:02"));
    }

    #[test]
    fn elapsed_adds_fractional_status_and_is_throttled() {
        let mut view = RecordingView::default();
        let mut s = status(Phase::Running);
        s.elapsed_100ns = 9_000_000;
        view.update(s, 0);
        assert_eq!(view.tip(), Some("mdcap: recording 00:00:00"));
        assert!(!view.refresh_tip(999));
        assert!(view.refresh_tip(1100));
        assert_eq!(view.tip(), Some("mdcap: recording 00:00:02"));
    }
}
