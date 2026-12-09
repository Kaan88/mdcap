//! Tray-side interpretation of recorder snapshots. No I/O or clocks are read here.
use mdcap_proto::recording::{DesiredState, Phase, Reason, Status};

/// Flip only when the complete recording start pipeline is wired.
pub const RECORD_START_ENABLED: bool = false;

#[derive(Default)]
pub struct RecordingView {
    status: Option<Status>,
    elapsed_at: u64,
    last_draw_ms: Option<u64>,
    tip: Option<String>,
    notices: Vec<(u128, String)>,
}

impl RecordingView {
    pub fn update(&mut self, status: Status, now_ms: u64) -> Option<String> {
        if let Some(old) = &self.status
            && old.session == status.session
            && status.sequence < old.sequence
        {
            return None;
        }
        if self.status.as_ref().is_none_or(|old| {
            old.session != status.session
                || old.elapsed_100ns != status.elapsed_100ns
                || old.phase != status.phase
        }) {
            self.elapsed_at = now_ms;
        }
        let notice = match &status.reason {
            Some(Reason::DiskLow { .. }) => Some((
                "disk-low".to_owned(),
                "Recording stopped because disk space is low. The recording was kept.".to_owned(),
            )),
            Some(Reason::TargetClosed) => Some((
                "target-closed".to_owned(),
                "Recording stopped because the window closed. The recording was kept.".to_owned(),
            )),
            Some(Reason::Diagnostic {
                operation, detail, ..
            }) => Some((
                format!("error:{operation}:{detail}"),
                format!("Recording error: {operation}: {detail}"),
            )),
            _ if status.phase == Phase::Failed => {
                Some(("failed".to_owned(), "Recording failed.".to_owned()))
            }
            _ => None,
        };
        let notice = notice.and_then(|(kind, text)| {
            let key = (status.session.0, kind);
            if self.notices.contains(&key) {
                None
            } else {
                self.notices.push(key);
                Some(text)
            }
        });
        self.status = Some(status);
        notice
    }

    pub fn disconnect(&mut self) {
        self.status = None;
        self.tip = None;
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
    pub fn stop(
        &self,
    ) -> Option<(
        mdcap_proto::recording::SessionToken,
        mdcap_proto::recording::Selection,
    )> {
        let s = self.status.as_ref()?;
        if !matches!(s.phase, Phase::Starting | Phase::Running | Phase::Paused)
            || s.desired == Some(DesiredState::Stopped)
        {
            return None;
        }
        Some((s.session, s.selection?))
    }
    /// Cached tooltip changes no more often than once per second.
    pub fn refresh_tip(&mut self, now_ms: u64) -> bool {
        if !self.active() {
            let changed = self.tip.take().is_some();
            return changed;
        }
        if self
            .last_draw_ms
            .is_some_and(|last| now_ms.saturating_sub(last) < 1000)
        {
            return false;
        }
        let s = self.status.as_ref().unwrap();
        let extra = if s.phase == Phase::Running {
            now_ms.saturating_sub(self.elapsed_at) / 1000
        } else {
            0
        };
        let seconds = s.elapsed_100ns / 10_000_000 + extra;
        self.last_draw_ms = Some(now_ms);
        let tip = format!(
            "mdcap: recording {:02}:{:02}:{:02}",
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

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_model::recording::{AttemptId, Recorder, Selection, SessionToken};
    fn running() -> Status {
        let mut s = Recorder::new(SessionToken(1)).status().clone();
        s.phase = Phase::Running;
        s.selection = Some(Selection {
            attempt: AttemptId(1),
            generation: 1,
        });
        s
    }
    #[test]
    fn stop_is_not_sent_after_finishing() {
        let mut view = RecordingView::default();
        let mut s = running();
        view.update(s.clone(), 0);
        assert!(view.stop().is_some());
        s.sequence += 1;
        s.phase = Phase::Finalizing;
        view.update(s, 0);
        assert!(view.stop().is_none());
    }
    #[test]
    fn low_disk_is_not_repeated_for_snapshots() {
        let mut view = RecordingView::default();
        let mut s = running();
        s.reason = Some(Reason::DiskLow { free_bytes: 123 });
        assert!(view.update(s.clone(), 0).is_some());
        s.sequence += 1;
        s.reason = Some(Reason::DiskLow { free_bytes: 100 });
        assert!(view.update(s, 0).is_none());
    }
    #[test]
    fn closed_window_and_distinct_errors_raise_notices() {
        let mut view = RecordingView::default();
        let mut s = running();
        s.reason = Some(Reason::TargetClosed);
        assert!(view.update(s.clone(), 0).unwrap().contains("window closed"));
        assert!(view.update(s.clone(), 1).is_none());
        s.sequence += 1;
        s.phase = Phase::Failed;
        s.reason = Some(Reason::Diagnostic {
            operation: "encode".into(),
            detail: "failure".into(),
            code: None,
        });
        assert!(view.update(s, 2).unwrap().contains("encode"));
    }

    #[test]
    fn elapsed_updates_are_throttled() {
        let mut view = RecordingView::default();
        view.update(running(), 0);
        assert!(view.refresh_tip(0));
        assert!(!view.refresh_tip(999));
        assert!(view.refresh_tip(1000));
        assert_eq!(view.tip(), Some("mdcap: recording 00:00:01"));
    }
}
