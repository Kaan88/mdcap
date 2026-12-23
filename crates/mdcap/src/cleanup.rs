//! When the resident starts a library cleanup pass: a flag and the user's decision.
//!
//! Events the resident already has ask for a pass ([`Due::ask`]). A pass is wanted only while
//! the settings file is known to hold the user's explicit decision to clean. What was asked for
//! while cleanup is not decided on is forgotten, so turning it on later starts nothing by
//! itself: the next event does.

/// Whether a pass is owed, and whether the user decided on cleanup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Due {
    /// `None` until the settings file has been read once.
    decided: Option<bool>,
    asked: bool,
}

impl Due {
    /// What the settings file says now. Anything but an explicit decision to clean, in a file
    /// that could be read whole, is `false`.
    pub fn decide(&mut self, on: bool) {
        self.decided = Some(on);
        self.asked &= on;
    }

    /// Something happened after which a pass is worth a look.
    pub fn ask(&mut self) {
        self.asked = self.decided != Some(false);
    }

    /// Whether a pass should start as soon as nothing else is going on.
    pub fn wanted(&self) -> bool {
        self.asked && self.decided == Some(true)
    }

    /// The pass starts now: one answer to everything asked so far.
    pub fn take(&mut self) {
        self.asked = false;
    }
}

#[cfg(test)]
mod tests {
    use super::Due;

    #[test]
    fn a_pass_is_wanted_only_after_an_event_and_while_decided_on() {
        let mut due = Due::default();
        assert!(!due.wanted());
        // Startup recovery may end before the settings were read: the event waits for them.
        due.ask();
        assert!(!due.wanted());
        due.decide(true);
        assert!(due.wanted());
        due.take();
        assert!(!due.wanted());
        due.ask();
        due.ask();
        assert!(due.wanted());
        due.take();
        assert!(!due.wanted());
    }

    #[test]
    fn an_event_without_a_decision_is_forgotten() {
        let mut due = Due::default();
        due.ask();
        due.decide(false);
        due.ask();
        assert!(!due.wanted());
        // Turning cleanup on starts nothing by itself.
        due.decide(true);
        assert!(!due.wanted());
        due.ask();
        assert!(due.wanted());
        // Turning it off drops what was owed.
        due.decide(false);
        due.decide(true);
        assert!(!due.wanted());
    }
}
