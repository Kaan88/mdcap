//! Turns one recovery report into a tray offer and coalesces its diagnostics.

use std::collections::BTreeSet;

use mdcap_model::ids::CaptureId;
use mdcap_proto::recovery::Event;

use crate::standby::Role;

pub(crate) fn editor_for(
    id: CaptureId,
    recovered: &[CaptureId],
    live: Option<CaptureId>,
) -> Option<Role> {
    (recovered.contains(&id) && live != Some(id)).then(|| Role::Editor(id.to_text()))
}

#[derive(Default)]
pub(crate) struct Batch {
    recovered: BTreeSet<CaptureId>,
    issues: BTreeSet<CaptureId>,
}

pub(crate) struct Offer {
    pub ids: Vec<CaptureId>,
    pub text: String,
    pub warning: bool,
}

impl Batch {
    pub fn receive(&mut self, event: Event) -> Option<String> {
        match event {
            Event::Recovered(id) => {
                self.recovered.insert(id);
                None
            }
            Event::Unrecoverable { id, detail } => {
                self.issues.insert(id);
                Some(format!("recording recovery: {id}: {detail}"))
            }
            Event::Diagnostic(detail) => Some(format!("recording recovery: {detail}")),
        }
    }

    pub fn offer(mut self, live: Option<CaptureId>) -> Option<Offer> {
        if let Some(id) = live {
            self.recovered.remove(&id);
            self.issues.remove(&id);
        }
        let ids: Vec<_> = self.recovered.into_iter().rev().collect();
        let warnings = self.issues.len();
        let mut text = match ids.len() {
            0 => String::new(),
            1 => "Recovered a recording. Click to open it.".into(),
            count => format!(
                "Recovered {count} recordings. Click to open the latest, or choose one from the tray menu."
            ),
        };
        if warnings != 0 {
            if !text.is_empty() {
                text.push(' ');
            }
            if warnings == 1 {
                text.push_str("A recording could not be recovered. Details are in the log.");
            } else {
                text.push_str(&format!(
                    "{warnings} recordings could not be recovered. Details are in the log."
                ));
            }
        }
        (!text.is_empty()).then_some(Offer {
            ids,
            text,
            warning: warnings != 0,
        })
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
            batch.receive(Event::Recovered(id));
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
        assert_eq!(offer.ids, [newer, older]);
        assert!(offer.warning && offer.text.contains("A recording could not be recovered"));
        assert!(!offer.text.contains("no init"));
    }

    #[test]
    fn clicking_a_recovery_offer_uses_the_editor_role_and_rechecks_liveness() {
        let id = CaptureId::new(12, 1);
        assert_eq!(
            editor_for(id, &[id], None).unwrap().args(),
            ["ui".into(), "--open".into(), id.to_text()]
        );
        assert!(editor_for(id, &[id], Some(id)).is_none());
        assert!(editor_for(id, &[], None).is_none());
    }
}
