//! When the resident looks for a newer release: once in its life, and only if the user decided so.

/// The one look at start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Once {
    done: bool,
    decided: bool,
    /// A new installation: its first settings are written a moment after the start.
    new: bool,
}

impl Once {
    /// `new` when nothing of mdcap was on this PC before this start.
    pub fn new(new: bool) -> Self {
        Self {
            new,
            ..Self::default()
        }
    }

    /// What the settings say now, and whether there is a settings file. "No" and "not decided"
    /// both settle it for this run: turning the look on later is about the next start, as
    /// Settings says, and "Check now" is beside it. Only a new installation that has no file yet
    /// leaves the question open.
    pub fn decide(&mut self, on: Option<bool>, file: bool) {
        self.decided = on == Some(true);
        self.done |= match on {
            Some(on) => !on,
            None => file || !self.new,
        };
    }

    /// The settings could not be read, which says nothing: no look until they can be.
    pub fn unread(&mut self) {
        self.decided = false;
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
        once.decide(Some(true), true);
        assert!(once.wanted());
        // The file cannot be read before the look could start.
        once.unread();
        assert!(!once.wanted());
        once.decide(Some(true), true);
        once.take();
        assert!(!once.wanted());
        // Settings are read again after every change.
        once.decide(Some(true), true);
        assert!(!once.wanted());
    }

    /// Turning it on in Settings is about the next start, whatever stood there before.
    #[test]
    fn a_yes_given_later_waits_for_the_next_start() {
        for (new, on, file) in [
            (false, Some(false), true),
            (true, Some(false), true),
            // "Not decided yet", as an upgrade from 0.5.0 leaves it, with and without a file.
            (false, None, true),
            (false, None, false),
            (true, None, true),
        ] {
            let mut once = Once::new(new);
            once.decide(on, file);
            once.decide(Some(true), true);
            assert!(!once.wanted(), "{new} {on:?} {file}");
        }
    }

    #[test]
    fn a_new_installation_looks_once_its_first_settings_are_written() {
        let mut once = Once::new(true);
        once.decide(None, false);
        assert!(!once.wanted());
        once.decide(Some(true), true);
        assert!(once.wanted());
    }
}
