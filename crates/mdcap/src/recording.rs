//! Tray-side interpretation of recorder snapshots. No I/O or clocks are read here.
use crate::args::Request;
use mdcap_model::recording::DEVICE_SOUND_WARNING;
use mdcap_proto::recording::{
    DesiredState, Phase, ProcessIdentity, Reason, Selection, SessionToken, Status,
};

use crate::standby::Shot;
use crate::take::{Effect, Env, RecordAction, ShownStop, Take};

/// What the tray knows at the moment of a decision that the view does not hold.
#[derive(Clone, Copy, Debug)]
pub struct Edge {
    /// A capture is between its key press and its `done`.
    pub standby_busy: bool,
    /// The watcher is attaching.
    pub connecting: bool,
    /// A recorder process holds the instance's singleton.
    pub recorder_exists: bool,
}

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
        Request::CompletionNetworkFolder => Some(
            "Saved in mdcap only. Network folders can't receive copies: mdcap can't verify that it's still the same folder. Choose a local folder in Settings.",
        ),
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Notice {
    pub text: String,
    pub detail: Option<String>,
}
/// The tray's view of the recorder: the outstanding [`Take`], and the latest snapshot for the
/// tooltip, the notices and the pause item.
///
/// `status` is kept for display while the watch connection is interrupted, but only
/// [`RecordingView::snapshot`] (the status of a connection that is up) is used for decisions.
#[derive(Default)]
pub struct RecordingView {
    take: Take,
    status: Option<Status>,
    /// The recorder process `status` was read from.
    process: Option<ProcessIdentity>,
    /// The recorder process the watcher last connected to, answered or not.
    peer: Option<ProcessIdentity>,
    contact: Contact,
    elapsed_at: u64,
    last_draw_ms: Option<u64>,
    tip: Option<String>,
    notices: Vec<(u128, u8)>,
}

/// Whether `status` can be trusted as the recorder's present state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Contact {
    /// No connection delivered a snapshot, or the watcher gave up reconnecting.
    #[default]
    Down,
    /// The connection that delivered `status` is up.
    Up,
    /// The connection dropped and the watcher is reconnecting; `status` may be stale.
    Interrupted,
}

const STATUS_UNKNOWN: &str = "mdcap: recording status unknown";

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
    /// The outstanding take.
    pub fn take(&self) -> &Take {
        &self.take
    }

    /// The outstanding take, for the events that change it.
    pub fn take_mut(&mut self) -> &mut Take {
        &mut self.take
    }

    /// The recorder's present state, when a live connection vouches for it.
    pub fn snapshot(&self) -> Option<&Status> {
        self.status.as_ref().filter(|_| self.contact == Contact::Up)
    }

    /// What the edge knows, for [`Take::action`].
    pub fn env(&self, standby_busy: bool, connecting: bool, recorder_exists: bool) -> Env<'_> {
        Env {
            snapshot: self.snapshot(),
            process: self.process.filter(|_| self.contact == Contact::Up),
            standby_busy,
            connecting,
            recorder_exists,
        }
    }

    /// The watcher connected to this recorder process.
    pub fn attached(&mut self, process: ProcessIdentity) {
        self.peer = Some(process);
    }

    /// The recorder process the watcher connected to in the attachment episode that is
    /// running or has just settled.
    pub fn peer(&self) -> Option<ProcessIdentity> {
        self.peer
    }

    /// An attachment episode is over and its outcome was acted on: what it reached says
    /// nothing about the next one.
    pub fn episode_over(&mut self) {
        self.peer = None;
    }

    /// A picker ended (`end` says whether it was ours). The snapshot already held is read
    /// again, so a take it shows becomes the outstanding take. A Stop that was waiting in
    /// that pick is gone with it; if a take is live all the same, it is not this pick's and
    /// was not stopped, and the user is told.
    pub fn picker_over(
        &mut self,
        end: impl FnOnce(&mut Take) -> bool,
        standby_busy: bool,
    ) -> Vec<Effect> {
        let waiting = self.take.stop_waiting();
        if !end(&mut self.take) {
            return Vec::new();
        }
        let mut effects = self.picker(|_| Vec::new(), standby_busy);
        if waiting && self.take.is_live() {
            effects.push(Effect::Notice(crate::take::STOP_FAILED));
        }
        effects
    }

    fn edge_env(&self, edge: Edge) -> Env<'_> {
        self.env(edge.standby_busy, edge.connecting, edge.recorder_exists)
    }

    /// What Record does now.
    pub fn action(&self, edge: Edge) -> RecordAction {
        self.take.action(self.edge_env(edge))
    }

    /// What the menu's Stop item is bound to.
    pub fn shown_stop(&self, action: RecordAction, edge: Edge) -> Option<ShownStop> {
        self.take.shown_stop(action, self.edge_env(edge))
    }

    /// Record was pressed.
    pub fn press(&mut self, shot: Shot, edge: Edge, now_ms: u64) -> Vec<Effect> {
        let env = Env {
            snapshot: self.status.as_ref().filter(|_| self.contact == Contact::Up),
            process: self.process.filter(|_| self.contact == Contact::Up),
            standby_busy: edge.standby_busy,
            connecting: edge.connecting,
            recorder_exists: edge.recorder_exists,
        };
        self.take.press(shot, env, now_ms)
    }

    /// A line from picker `child` changed the take. The snapshot already held is then read
    /// again: it may have arrived before the line and already tell how the attempt ended.
    pub fn picker(
        &mut self,
        change: impl FnOnce(&mut Take) -> Vec<Effect>,
        standby_busy: bool,
    ) -> Vec<Effect> {
        let mut effects = change(&mut self.take);
        if self.contact == Contact::Up
            && let Some(status) = &self.status
        {
            effects.extend(self.take.observe(status, self.process, standby_busy));
        }
        effects
    }

    /// The menu's Stop item was chosen.
    pub fn menu_stop(&mut self, shown: ShownStop, edge: Edge, now_ms: u64) -> Vec<Effect> {
        let env = Env {
            snapshot: self.status.as_ref().filter(|_| self.contact == Contact::Up),
            process: self.process.filter(|_| self.contact == Contact::Up),
            standby_busy: edge.standby_busy,
            connecting: edge.connecting,
            recorder_exists: edge.recorder_exists,
        };
        self.take.menu_stop(shown, env, now_ms)
    }

    /// Whether a take or a pick is outstanding: no editor may open, and Record may not start.
    pub fn outstanding(&self) -> bool {
        self.take.outstanding()
            || self
                .snapshot()
                .is_some_and(|status| !terminal(status.phase) && status.phase != Phase::Idle)
    }

    /// Dispatch only the take and direction represented by the menu that was shown.
    pub fn dispatch_displayed_toggle(
        &self,
        displayed: Option<(SessionToken, Selection, DesiredState)>,
        send: impl FnOnce(SessionToken, Selection, DesiredState),
    ) {
        if let Some((session, selection, desired)) = displayed
            && self.matches_pause_action(&(session, selection, desired.clone()))
        {
            send(session, selection, desired);
        }
    }
    pub fn matches_pause_action(
        &self,
        displayed: &(SessionToken, Selection, DesiredState),
    ) -> bool {
        self.pause_action().as_ref() == Some(displayed)
    }
    pub fn pause_action(&self) -> Option<(SessionToken, Selection, DesiredState)> {
        let status = self.snapshot()?;
        if status.discard_confirmation.is_some() || status.desired == Some(DesiredState::Stopped) {
            return None;
        }
        let desired = match status.phase {
            Phase::Running => DesiredState::Paused,
            Phase::Paused => DesiredState::Running,
            _ => return None,
        };
        Some((status.session, status.selection?, desired))
    }
    /// A snapshot without its process, as the tests feed it.
    pub fn update(&mut self, status: Status, now_ms: u64) -> Option<Notice> {
        self.observe(status, None, false, now_ms).0
    }

    /// A snapshot from the recorder process `process`: the notice it calls for, and what the
    /// take model wants done.
    pub fn observe(
        &mut self,
        status: Status,
        process: Option<ProcessIdentity>,
        standby_busy: bool,
        now_ms: u64,
    ) -> (Option<Notice>, Vec<Effect>) {
        if let Some(old) = &self.status
            && old.session == status.session
            && status.sequence < old.sequence
        {
            return (None, Vec::new());
        }
        let was_active = self.active();
        let effects = self.take.observe(&status, process, standby_busy);
        self.process = process;
        if process.is_some() {
            self.peer = process;
        }
        (self.display(status, was_active, now_ms), effects)
    }

    fn display(&mut self, status: Status, was_active: bool, now_ms: u64) -> Option<Notice> {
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
        let notice = if status.controls_unavailable
            && matches!(
                status.phase,
                Phase::Starting | Phase::Running | Phase::Paused
            )
            && !self.notices.contains(&(status.session.0, 7))
        {
            Some((
                7,
                Notice {
                    text: "Recording controls could not be shown. Use the tray to stop recording."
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
        let was_unknown = self.contact != Contact::Up;
        self.contact = Contact::Up;
        self.status = Some(status);
        if !self.active() {
            self.tip = None;
            self.last_draw_ms = None;
        } else if !was_active || was_unknown || refresh_paused {
            self.last_draw_ms = None;
            self.refresh_tip(now_ms);
        }
        notice
    }

    /// The watch connection dropped; the watcher is reconnecting.
    pub fn disconnect(&mut self) {
        // The next attachment episode starts with no peer of its own yet.
        self.peer = None;
        self.last_draw_ms = None;
        if self.active() {
            self.contact = Contact::Interrupted;
            self.tip = Some(STATUS_UNKNOWN.into());
        } else {
            self.contact = Contact::Down;
            self.status = None;
            self.tip = None;
        }
    }

    /// The watcher gave up reconnecting. The take, if one may be alive, stays outstanding:
    /// losing contact is not evidence that it ended.
    pub fn contact_lost(&mut self) {
        self.contact = Contact::Down;
        self.status = None;
        self.last_draw_ms = None;
        self.sync_tip();
    }

    /// The take model changed without a snapshot (a probe, a picker line): bring the tooltip
    /// in line with it.
    pub fn sync_tip(&mut self) {
        if !self.active() {
            self.tip = None;
            self.last_draw_ms = None;
        } else if self.snapshot().is_none() {
            self.tip = Some(STATUS_UNKNOWN.into());
        }
    }

    /// The recorder process is gone: whatever snapshot is held describes nothing.
    pub fn recorder_gone(&mut self) {
        self.contact = Contact::Down;
        self.status = None;
        self.process = None;
        self.peer = None;
        self.sync_tip();
    }

    pub fn status_unknown(&self) -> bool {
        self.tip.as_deref() == Some(STATUS_UNKNOWN)
    }

    pub fn timer_needed(&self) -> bool {
        self.snapshot().is_some_and(|status| {
            matches!(
                status.phase,
                Phase::Starting | Phase::Running | Phase::Stopping | Phase::Finalizing
            )
        })
    }

    /// Whether the tray shows a recording: a take is or may be alive.
    pub fn active(&self) -> bool {
        self.take.is_live()
            || self.status.as_ref().is_some_and(|s| {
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
    /// Called only from the one-second timer, using monotonic milliseconds.
    pub fn refresh_tip(&mut self, now_ms: u64) -> bool {
        if !self.active() {
            let changed = self.tip.take().is_some();
            return changed;
        }
        let Some(s) = self.status.as_ref().filter(|_| self.contact == Contact::Up) else {
            return false;
        };
        if self
            .last_draw_ms
            .is_some_and(|last| now_ms.saturating_sub(last) < 1000)
        {
            return false;
        }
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
        (
            9,
            Notice {
                text: detail.into(),
                detail: None,
            },
        )
    } else {
        (
            9,
            Notice {
                text: "System sound is missing or incomplete in this recording.".into(),
                detail: Some(detail.into()),
            },
        )
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn recoverable_and_permanent_sound_notices_share_one_key_per_take() {
        let mut view = RecordingView::default();
        let mut current = status(Phase::Finalizing);
        current.sound_warning = Some(DEVICE_SOUND_WARNING.into());
        assert_eq!(
            view.update(current.clone(), 0).unwrap().text,
            DEVICE_SOUND_WARNING
        );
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
        assert_eq!(
            notice.text,
            "Recording paused: the window was minimized or hidden. Restore it, then Resume."
        );
        assert_eq!(
            view.tip(),
            Some("mdcap: Paused (window minimized or hidden) 00:00:01")
        );
        assert!(view.update(paused.clone(), 1_000).is_none());
        let mut resumed = paused.clone();
        resumed.phase = Phase::Running;
        resumed.reason = None;
        resumed.sequence += 1;
        assert!(view.update(resumed.clone(), 2_000).is_none());
        paused.sequence = resumed.sequence + 1;
        paused.elapsed_100ns = 20_000_000;
        assert!(view.update(paused, 3_000).is_none());
        assert_eq!(
            view.tip(),
            Some("mdcap: Paused (window minimized or hidden) 00:00:02")
        );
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
    fn lost_contact_stops_the_timer_and_a_dead_recorder_clears_the_view() {
        let mut view = RecordingView::default();
        view.update(status(Phase::Running), 0);
        assert!(view.timer_needed());
        view.disconnect();
        assert!(!view.timer_needed());
        view.contact_lost();
        assert!(!view.timer_needed());
        assert!(view.take_mut().probe(|_| false, || true));
        view.recorder_gone();
        assert!(!view.active());
        assert_eq!(view.tip(), None);
        assert_eq!(
            view.take().action(view.env(false, false, false)),
            RecordAction::Start
        );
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
    fn env(view: &RecordingView) -> Env<'_> {
        view.env(false, false, true)
    }

    #[test]
    fn the_view_trusts_a_snapshot_only_while_its_connection_is_up() {
        let mut view = RecordingView::default();
        assert_eq!(
            view.take().action(view.env(false, false, false)),
            RecordAction::Start
        );
        view.update(status(Phase::Running), 0);
        assert!(view.snapshot().is_some());
        assert!(view.take().is_live());
        view.disconnect();
        assert!(view.snapshot().is_none());
        assert!(view.active());
        view.contact_lost();
        // Contact is gone, the take is not: the tray still shows a recording and offers Stop.
        assert!(view.active());
        assert!(view.outstanding());
        assert!(view.status_unknown());
        assert!(view.take().action(env(&view)).offers_stop());
    }

    #[test]
    fn a_take_past_the_point_of_stopping_offers_neither_stop_nor_start() {
        let mut view = RecordingView::default();
        let mut current = status(Phase::Finalizing);
        view.update(current.clone(), 0);
        assert_eq!(view.take().action(env(&view)), RecordAction::Wait);
        current.phase = Phase::Finished;
        current.sequence += 1;
        view.update(current, 1);
        assert!(!view.outstanding());
        assert_eq!(view.take().action(env(&view)), RecordAction::Start);
    }

    #[test]
    fn an_armed_foreign_pick_blocks_editors_and_start_without_becoming_a_take() {
        let mut view = RecordingView::default();
        view.update(status(Phase::Armed), 0);
        assert!(!view.take().is_live());
        assert!(view.outstanding());
        assert!(view.take().action(env(&view)).offers_stop());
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
