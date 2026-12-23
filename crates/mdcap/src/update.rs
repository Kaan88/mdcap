//! When the resident looks for a newer release: once in its life, and only if the user decided so.

/// The one look at start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Once {
    done: bool,
    decided: bool,
}

impl Once {
    /// What the settings file says now: `None` when it decides nothing, which leaves the
    /// question open (a new installation's first settings are written a moment after the
    /// start). A "no" settles it for this run: turning the look on later starts nothing by
    /// itself, because Settings has "Check now" beside it.
    pub fn decide(&mut self, on: Option<bool>) {
        self.decided = on == Some(true);
        self.done |= on == Some(false);
    }

    /// Whether the look should start as soon as nothing more urgent is going on.
    pub fn wanted(&self) -> bool {
        self.decided && !self.done
    }

    /// It starts now, or will never.
    pub fn take(&mut self) {
        self.done = true;
    }
}

#[cfg(test)]
mod tests {
    use super::Once;

    #[test]
    fn it_looks_once_and_only_after_a_yes() {
        let mut once = Once::default();
        assert!(!once.wanted());
        once.decide(None);
        assert!(!once.wanted());
        once.decide(Some(true));
        assert!(once.wanted());
        // The file is damaged before the look could start.
        once.decide(None);
        assert!(!once.wanted());
        once.decide(Some(true));
        once.take();
        assert!(!once.wanted());
        // Settings are read again after every change.
        once.decide(Some(true));
        assert!(!once.wanted());
    }

    #[test]
    fn a_no_settles_it_for_this_run() {
        let mut once = Once::default();
        once.decide(Some(false));
        once.decide(Some(true));
        assert!(!once.wanted());
    }
}
