//! Turns one recovery report into a tray offer and coalesces its diagnostics.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use mdcap_model::ids::CaptureId;
use mdcap_proto::recovery::Event;

use crate::standby::Role;

pub(crate) fn editor_for(
    id: CaptureId,
    recovered: &[(CaptureId, String)],
    live: Option<CaptureId>,
    library: Option<&std::path::Path>,
) -> Option<Role> {
    (recovered.iter().any(|(recovered, _)| *recovered == id) && live != Some(id)).then(|| {
        match library {
            Some(root) => Role::LibraryEditor(id.to_text(), root.to_path_buf()),
            None => Role::Editor(id.to_text()),
        }
    })
}

#[derive(Default)]
pub struct Batch {
    recovered: BTreeMap<CaptureId, String>,
    issues: BTreeSet<CaptureId>,
    controls_unavailable: bool,
}

pub struct Offer {
    pub clips: Vec<(CaptureId, String)>,
    pub text: String,
    pub warning: bool,
}

impl Batch {
    pub fn receive(&mut self, event: Event) -> Option<String> {
        match event {
            Event::Recovered(id, label) => {
                self.recovered.insert(id, label);
                None
            }
            Event::Unrecoverable { id, detail } => {
                self.issues.insert(id);
                Some(format!("recording recovery: {id}: {detail}"))
            }
            Event::Diagnostic(detail) => Some(format!("recording recovery: {detail}")),
            Event::OfferReady => None,
            Event::ControlsUnavailableStop => {
                self.controls_unavailable = true;
                None
            }
        }
    }

    pub fn offer(mut self, live: Option<CaptureId>) -> Option<Offer> {
        if let Some(id) = live {
            self.recovered.remove(&id);
            self.issues.remove(&id);
        }
        let count = self.recovered.len();
        // Leave room for one entry filtered by the current recorder when the menu opens.
        let clips = self
            .recovered
            .into_iter()
            .rev()
            .take(MENU_LIMIT + 1)
            .collect();
        let warnings = self.issues.len();
        let mut text = match count {
            0 => String::new(),
            1 => "Recovered a recording. Click to open it.".into(),
            count => format!(
                "Recovered {count} recordings. Click to open the latest, or choose one from the tray menu."
            ),
        };
        if self.controls_unavailable {
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str("Recording stopped because its controls were unavailable.");
        }
        if warnings != 0 {
            if !text.is_empty() {
                text.push(' ');
            }
            if warnings == 1 {
                text.push_str("A recording could not be recovered.");
            } else {
                text.push_str(&format!("{warnings} recordings could not be recovered."));
            }
        }
        (!text.is_empty()).then_some(Offer {
            clips,
            text,
            warning: warnings != 0,
        })
    }
}

pub(crate) const MENU_LIMIT: usize = 10;

pub(crate) fn recent(
    recovered: &[(CaptureId, String)],
    live: Option<CaptureId>,
) -> Vec<(CaptureId, String)> {
    recovered
        .iter()
        .filter(|(id, _)| Some(*id) != live)
        .take(MENU_LIMIT)
        .cloned()
        .collect()
}

#[derive(Clone)]
pub(crate) struct Balloon {
    pub text: String,
    pub warning: bool,
    /// What clicking the balloon opens.
    pub open: Option<Open>,
}

/// What clicking a balloon opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Open {
    /// A recovered recording, in the editor.
    Recovered(CaptureId),
    /// The Settings page, for a Windows setting the user has to look at.
    Settings,
    /// The Settings page's Updates, for a newer release.
    Updates,
}

/// How long a balloon has to be confirmed on screen; after that a later notice may take
/// its place, since Explorer may never confirm one at all.
const SHOW_GRACE_MS: u64 = 2_000;

#[derive(Default)]
pub(crate) struct Balloons {
    pending: Option<Balloon>,
    /// Whether `pending` yields to other notices (a completion notice).
    pending_behind: bool,
    current: Option<Balloon>,
    /// Whether `current` yields to other notices.
    current_behind: bool,
    shown: bool,
    /// When the current balloon was submitted, in monotonic milliseconds.
    since: Option<u64>,
    /// Distinct completion notices waiting for the current balloon to go.
    held: VecDeque<Balloon>,
}

impl Balloons {
    /// Queues a notice to show next; it replaces whatever balloon is up. A completion notice
    /// it displaces, waiting or on screen, is not lost: it is held and shown after this one.
    pub fn notify(&mut self, notice: Balloon) {
        let displaced = if self.pending_behind {
            self.pending.take()
        } else if std::mem::take(&mut self.current_behind) {
            self.current.clone()
        } else {
            None
        };
        if let Some(displaced) = displaced {
            self.held.retain(|notice| notice.text != displaced.text);
            self.held.push_front(displaced);
        }
        self.pending = Some(notice);
        self.pending_behind = false;
    }

    /// Queues a notice that yields to the balloon on screen, as a completion notice does to
    /// a recording's stop notice: it is shown once that balloon is dismissed, timed out or
    /// clicked, and never over it.
    pub fn notify_behind(&mut self, notice: Balloon, now: u64) {
        // A notice still waiting to be shown (the icon may be gone while Explorer restarts)
        // is not replaced either.
        if self.on_screen(now) || self.pending.is_some() || !self.held.is_empty() {
            if !self.held.iter().any(|held| held.text == notice.text) {
                self.held.push_back(notice);
            }
        } else {
            self.pending = Some(notice);
            self.pending_behind = true;
        }
    }

    /// Whether a balloon is on screen, or may still be about to appear.
    fn on_screen(&self, now: u64) -> bool {
        self.current.is_some()
            && (self.shown
                || self
                    .since
                    .is_some_and(|since| now.saturating_sub(since) < SHOW_GRACE_MS))
    }

    /// How long until a held notice may take its turn without any further event: while the
    /// balloon in its way is unconfirmed, the rest of the grace. `None` when nothing is held
    /// or a confirmed balloon is up (its dismissal or timeout is an event of its own).
    pub fn held_wait(&self, now: u64, icon_added: bool) -> Option<u64> {
        if !icon_added || self.held.is_empty() || self.pending.is_some() || self.shown {
            return None;
        }
        let since = self.since.filter(|_| self.current.is_some())?;
        Some(
            SHOW_GRACE_MS
                .saturating_sub(now.saturating_sub(since))
                .max(1),
        )
    }

    pub fn present(&mut self, now: u64, submit: impl FnOnce(&Balloon) -> bool) {
        // A balloon Explorer never confirmed gives way once the grace is over.
        if self.pending.is_none() && !self.on_screen(now) {
            self.pending = self.held.pop_front();
            self.pending_behind = self.pending.is_some();
        }
        if self.pending.as_ref().is_some_and(submit) {
            self.current = self.pending.take();
            self.current_behind = std::mem::take(&mut self.pending_behind);
            self.shown = false;
            self.since = Some(now);
        }
    }

    pub fn shown(&mut self) {
        self.shown = self.current.is_some();
    }

    pub fn dismiss(&mut self) {
        if std::mem::take(&mut self.shown) {
            self.current = None;
            self.current_behind = false;
        }
    }

    pub fn click(&mut self) -> Option<Open> {
        if std::mem::take(&mut self.shown) {
            self.current_behind = false;
            self.current.take().and_then(|notice| notice.open)
        } else {
            None
        }
    }

    pub fn explorer_restarted(&mut self) {
        let current = self.current.take();
        let behind = std::mem::take(&mut self.current_behind);
        if self.pending.is_none() {
            self.pending = current;
            self.pending_behind = behind;
        }
        self.shown = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_offer_keeps_only_dead_ids_and_combines_issues_in_one_notice() {
        let live = CaptureId::new(4, 0);
        let older = CaptureId::new(1, 0);
        let newer = CaptureId::new(3, 0);
        let broken = CaptureId::new(2, 0);
        let mut batch = Batch::default();
        for id in [older, live, newer, older] {
            batch.receive(Event::Recovered(id, id.to_text()));
        }
        let log = batch.receive(Event::Unrecoverable {
            id: broken,
            detail: "no init".into(),
        });
        assert!(log.unwrap().contains("no init"));
        batch.receive(Event::Unrecoverable {
            id: live,
            detail: "leased".into(),
        });
        let offer = batch.offer(Some(live)).unwrap();
        assert_eq!(
            offer.clips,
            [(newer, newer.to_text()), (older, older.to_text())]
        );
        assert!(offer.warning && offer.text.contains("A recording could not be recovered"));
        assert!(!offer.text.contains("no init"));
    }

    #[test]
    fn clicking_a_recovery_offer_uses_the_editor_role_and_rechecks_liveness() {
        let id = CaptureId::new(12, 1);
        let recovered = [(id, "2026-12-10 12:19:02".into())];
        assert_eq!(
            editor_for(id, &recovered, None, None).unwrap().args(),
            ["ui".into(), "--open".into(), id.to_text()]
        );
        assert!(editor_for(id, &recovered, Some(id), None).is_none());
        assert!(editor_for(id, &[], None, None).is_none());
        let library = std::path::Path::new(r"C:\Isolated Recovery\library");
        assert_eq!(
            editor_for(id, &recovered, None, Some(library))
                .unwrap()
                .args(),
            [
                "ui".to_owned(),
                "--open".into(),
                id.to_text(),
                "--library".into(),
                library.to_string_lossy().into_owned()
            ]
        );
    }

    #[test]
    fn a_new_balloon_replaces_an_unacknowledged_one_and_owns_the_click() {
        let id = CaptureId::new(1, 0);
        let newer = CaptureId::new(2, 0);
        let mut balloons = Balloons::default();
        balloons.notify(Balloon {
            text: "recovered".into(),
            warning: false,
            open: Some(Open::Recovered(id)),
        });
        balloons.present(0, |notice| {
            assert_eq!(notice.open, Some(Open::Recovered(id)));
            true
        });
        // Explorer might never send a show, timeout or hide for the first balloon.
        balloons.notify(Balloon {
            text: "disk warning".into(),
            warning: true,
            open: None,
        });
        let mut submitted = false;
        balloons.present(0, |notice| {
            submitted = true;
            assert_eq!(notice.text, "disk warning");
            true
        });
        assert!(submitted);
        assert_eq!(balloons.click(), None);
        balloons.shown();
        assert_eq!(balloons.click(), None);

        balloons.notify(Balloon {
            text: "latest recovery".into(),
            warning: false,
            open: Some(Open::Recovered(newer)),
        });
        balloons.present(0, |_| true);
        balloons.dismiss(); // A late hide for the old warning must leave the new notice pending show.
        balloons.shown();
        assert_eq!(balloons.click(), Some(Open::Recovered(newer)));
    }

    fn stop_notice() -> Balloon {
        Balloon {
            text: String::from("Recording stopped: disk space is low."),
            warning: true,
            open: None,
        }
    }

    fn completion_notice() -> Balloon {
        Balloon {
            text: String::from("Saved in mdcap. Not copied."),
            warning: true,
            open: None,
        }
    }

    /// What `present` submits now.
    fn submitted(balloons: &mut Balloons, now: u64) -> Option<String> {
        let mut shown = None;
        balloons.present(now, |notice| {
            shown = Some(notice.text.clone());
            true
        });
        shown
    }

    #[test]
    fn a_completion_notice_never_replaces_a_stop_notice_on_screen() {
        let mut balloons = Balloons::default();
        balloons.notify(stop_notice());
        assert_eq!(
            submitted(&mut balloons, 0).as_deref(),
            Some("Recording stopped: disk space is low.")
        );
        balloons.shown();
        // The recording is finished and its copy found no room while the stop notice is up.
        balloons.notify_behind(completion_notice(), 500);
        assert_eq!(submitted(&mut balloons, 500), None);
        assert_eq!(submitted(&mut balloons, 9_000), None);
        // The stop notice times out; only then does the completion notice follow.
        balloons.dismiss();
        assert_eq!(
            submitted(&mut balloons, 20_000).as_deref(),
            Some("Saved in mdcap. Not copied.")
        );
    }

    #[test]
    fn a_held_completion_notice_survives_a_newer_recording_notice() {
        let mut balloons = Balloons::default();
        balloons.notify(stop_notice());
        submitted(&mut balloons, 0);
        balloons.shown();
        balloons.notify_behind(completion_notice(), 100);
        // Another recording fails in the meantime: its notice is shown at once.
        balloons.notify(Balloon {
            text: String::from("Recording failed."),
            warning: true,
            open: None,
        });
        assert_eq!(
            submitted(&mut balloons, 200).as_deref(),
            Some("Recording failed.")
        );
        balloons.shown();
        assert_eq!(submitted(&mut balloons, 300), None);
        balloons.dismiss();
        assert_eq!(
            submitted(&mut balloons, 400).as_deref(),
            Some("Saved in mdcap. Not copied.")
        );
    }

    #[test]
    fn a_completion_notice_waits_only_a_moment_for_an_unconfirmed_balloon() {
        // Explorer may never confirm a balloon. The held notice waits a grace period for
        // that confirmation and then takes its turn.
        let mut balloons = Balloons::default();
        balloons.notify(stop_notice());
        submitted(&mut balloons, 0);
        balloons.notify_behind(completion_notice(), 100);
        assert_eq!(submitted(&mut balloons, 100), None);
        assert_eq!(
            submitted(&mut balloons, SHOW_GRACE_MS + 100).as_deref(),
            Some("Saved in mdcap. Not copied.")
        );
    }

    #[test]
    fn a_completion_notice_never_replaces_a_stop_notice_not_yet_shown() {
        // The icon is away (Explorer restarting): the stop notice waits to be submitted.
        let mut balloons = Balloons::default();
        balloons.notify(stop_notice());
        balloons.notify_behind(completion_notice(), 0);
        assert_eq!(
            submitted(&mut balloons, 10).as_deref(),
            Some("Recording stopped: disk space is low.")
        );
        balloons.shown();
        assert_eq!(submitted(&mut balloons, 20), None);
        balloons.dismiss();
        assert_eq!(
            submitted(&mut balloons, 30).as_deref(),
            Some("Saved in mdcap. Not copied.")
        );
    }

    #[test]
    fn a_completion_notice_displaced_by_a_stop_notice_follows_it() {
        // Waiting to be shown when the stop notice arrives.
        let mut balloons = Balloons::default();
        balloons.notify_behind(completion_notice(), 0);
        balloons.notify(stop_notice());
        assert_eq!(
            submitted(&mut balloons, 10).as_deref(),
            Some("Recording stopped: disk space is low.")
        );
        balloons.shown();
        balloons.dismiss();
        assert_eq!(
            submitted(&mut balloons, 20).as_deref(),
            Some("Saved in mdcap. Not copied.")
        );

        // Already on screen when the stop notice arrives.
        let mut balloons = Balloons::default();
        balloons.notify_behind(completion_notice(), 0);
        submitted(&mut balloons, 0);
        balloons.shown();
        balloons.notify(stop_notice());
        assert_eq!(
            submitted(&mut balloons, 10).as_deref(),
            Some("Recording stopped: disk space is low.")
        );
        balloons.shown();
        balloons.dismiss();
        assert_eq!(
            submitted(&mut balloons, 20).as_deref(),
            Some("Saved in mdcap. Not copied.")
        );
        balloons.shown();
        balloons.dismiss();
        assert_eq!(
            submitted(&mut balloons, 30),
            None,
            "shown again once, not for ever"
        );
    }

    #[test]
    fn a_held_notice_says_when_it_may_take_its_turn() {
        let mut balloons = Balloons::default();
        assert_eq!(balloons.held_wait(0, true), None);
        balloons.notify(stop_notice());
        submitted(&mut balloons, 1_000);
        balloons.notify_behind(completion_notice(), 1_500);
        // Unconfirmed: the rest of the grace, so a timer can present it with no event.
        assert_eq!(balloons.held_wait(1_500, true), Some(SHOW_GRACE_MS - 500));
        assert_eq!(balloons.held_wait(9_000, true), Some(1));
        assert_eq!(balloons.held_wait(9_000, false), None);
        // Confirmed: its dismissal is the event to wait for.
        balloons.shown();
        assert_eq!(balloons.held_wait(1_600, true), None);
        balloons.dismiss();
        assert_eq!(
            submitted(&mut balloons, 1_700).as_deref(),
            Some("Saved in mdcap. Not copied.")
        );
        assert_eq!(balloons.held_wait(1_700, true), None);
    }

    #[test]
    fn held_completion_notices_each_take_a_turn() {
        let mut balloons = Balloons::default();
        balloons.notify(stop_notice());
        submitted(&mut balloons, 0);
        balloons.shown();
        balloons.notify_behind(completion_notice(), 10);
        let mut other = completion_notice();
        other.text = "The folder copy failed.".into();
        balloons.notify_behind(other, 20);
        balloons.dismiss();
        assert_eq!(
            submitted(&mut balloons, 30).as_deref(),
            Some("Saved in mdcap. Not copied.")
        );
        balloons.shown();
        balloons.dismiss();
        assert_eq!(
            submitted(&mut balloons, 40).as_deref(),
            Some("The folder copy failed.")
        );
    }

    #[test]
    fn a_completion_notice_with_nothing_on_screen_is_shown_at_once() {
        let mut balloons = Balloons::default();
        balloons.notify_behind(completion_notice(), 0);
        assert_eq!(
            submitted(&mut balloons, 0).as_deref(),
            Some("Saved in mdcap. Not copied.")
        );
        // And once shown it is an ordinary balloon: the next notice replaces it.
        balloons.shown();
        balloons.notify(stop_notice());
        assert_eq!(
            submitted(&mut balloons, 5).as_deref(),
            Some("Recording stopped: disk space is low.")
        );
    }

    #[test]
    fn explorer_restart_requeues_the_latest_balloon_and_requires_a_fresh_show() {
        let id = CaptureId::new(2, 0);
        let mut balloons = Balloons::default();
        balloons.notify(Balloon {
            text: "recovered".into(),
            warning: false,
            open: Some(Open::Recovered(id)),
        });
        balloons.present(0, |_| true);
        balloons.shown();
        balloons.explorer_restarted();
        assert_eq!(balloons.click(), None);
        let mut submitted = false;
        balloons.present(0, |notice| {
            submitted = true;
            assert_eq!(notice.open, Some(Open::Recovered(id)));
            true
        });
        assert!(submitted);
        balloons.shown();
        assert_eq!(balloons.click(), Some(Open::Recovered(id)));
        assert_eq!(balloons.click(), None);
    }

    #[test]
    fn clicking_after_the_balloon_is_dismissed_leaves_the_offer_in_the_menu() {
        let id = CaptureId::new(1, 0);
        let mut balloons = Balloons::default();
        balloons.notify(Balloon {
            text: "recovered".into(),
            warning: false,
            open: Some(Open::Recovered(id)),
        });
        balloons.present(0, |_| true);
        balloons.shown();
        balloons.dismiss();
        assert_eq!(balloons.click(), None);
        assert!(editor_for(id, &[(id, "date".into())], None, None).is_some());
    }

    #[test]
    fn recent_menu_takes_only_the_ten_newest_dead_clips() {
        let recovered: Vec<_> = (1..=15)
            .rev()
            .map(|time| (CaptureId::new(time, 0), time.to_string()))
            .collect();
        let menu = recent(&recovered, Some(recovered[0].0));
        assert_eq!(menu, recovered[1..11]);
        for index in 0..menu.len() as u32 {
            let id = crate::menu::RECOVERED_MENU_BASE + index;
            assert!(u16::try_from(id).is_ok());
            assert!(crate::menu::Command::from_id(id).is_none());
        }
        let mut batch = Batch::default();
        for (id, label) in recovered {
            batch.receive(Event::Recovered(id, label));
        }
        let offer = batch.offer(None).unwrap();
        assert_eq!(offer.clips.len(), MENU_LIMIT + 1);
        assert!(offer.text.contains("Recovered 15 recordings"));
    }
}
