//! Turns one recovery report into a tray offer and coalesces its diagnostics.

use std::collections::{BTreeMap, BTreeSet};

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
            if !text.is_empty() { text.push(' '); }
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

pub(crate) struct Balloon {
    pub text: String,
    pub warning: bool,
    pub open: Option<CaptureId>,
}

#[derive(Default)]
pub(crate) struct Balloons {
    pending: Option<Balloon>,
    current: Option<Balloon>,
    shown: bool,
}

impl Balloons {
    pub fn notify(&mut self, notice: Balloon) {
        self.pending = Some(notice);
    }

    pub fn present(&mut self, submit: impl FnOnce(&Balloon) -> bool) {
        if self.pending.as_ref().is_some_and(submit) {
            self.current = self.pending.take();
            self.shown = false;
        }
    }

    pub fn shown(&mut self) {
        self.shown = self.current.is_some();
    }

    pub fn dismiss(&mut self) {
        if std::mem::take(&mut self.shown) {
            self.current = None;
        }
    }

    pub fn click(&mut self) -> Option<CaptureId> {
        if std::mem::take(&mut self.shown) {
            self.current.take().and_then(|notice| notice.open)
        } else {
            None
        }
    }

    pub fn explorer_restarted(&mut self) {
        let current = self.current.take();
        if self.pending.is_none() {
            self.pending = current;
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
            open: Some(id),
        });
        balloons.present(|notice| {
            assert_eq!(notice.open, Some(id));
            true
        });
        // Explorer might never send a show, timeout or hide for the first balloon.
        balloons.notify(Balloon {
            text: "disk warning".into(),
            warning: true,
            open: None,
        });
        let mut submitted = false;
        balloons.present(|notice| {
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
            open: Some(newer),
        });
        balloons.present(|_| true);
        balloons.dismiss(); // A late hide for the old warning must leave the new notice pending show.
        balloons.shown();
        assert_eq!(balloons.click(), Some(newer));
    }

    #[test]
    fn explorer_restart_requeues_the_latest_balloon_and_requires_a_fresh_show() {
        let id = CaptureId::new(2, 0);
        let mut balloons = Balloons::default();
        balloons.notify(Balloon {
            text: "recovered".into(),
            warning: false,
            open: Some(id),
        });
        balloons.present(|_| true);
        balloons.shown();
        balloons.explorer_restarted();
        assert_eq!(balloons.click(), None);
        let mut submitted = false;
        balloons.present(|notice| {
            submitted = true;
            assert_eq!(notice.open, Some(id));
            true
        });
        assert!(submitted);
        balloons.shown();
        assert_eq!(balloons.click(), Some(id));
        assert_eq!(balloons.click(), None);
    }

    #[test]
    fn clicking_after_the_balloon_is_dismissed_leaves_the_offer_in_the_menu() {
        let id = CaptureId::new(1, 0);
        let mut balloons = Balloons::default();
        balloons.notify(Balloon {
            text: "recovered".into(),
            warning: false,
            open: Some(id),
        });
        balloons.present(|_| true);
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
