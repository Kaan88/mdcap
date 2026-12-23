//! What the resident is told while this child outlives its capture.
//!
//! The resident is free for the next key as soon as it has `done` or `failed`, and gives the
//! child ten seconds more. The card can be used for longer than that, and what went wrong is to
//! be read whenever somebody looks: both are said here ([`mdcap_proto::Stay`]).

use std::time::{Duration, Instant};

use mdcap_library::presence::Foreground;
use mdcap_proto::{FromChild, Stay};

/// How often a use is said again. The resident ends a child that is silent for three times as
/// long.
const AGAIN: Duration = Duration::from_secs(20);

pub(super) struct Staying {
    /// There is a resident to tell.
    resident: bool,
    said: Option<Instant>,
    /// Keeps the library's cleaner away while the child works.
    foreground: Option<Foreground>,
}

impl Staying {
    pub fn new(resident: bool, foreground: Foreground) -> Self {
        Self {
            resident,
            said: None,
            foreground: Some(foreground),
        }
    }

    /// The child is not to be ended now. Call it for as long as that is so; it says it no more
    /// often than it has to.
    pub fn in_use(&mut self) {
        let now = Instant::now();
        if due(self.said, now) {
            self.said = Some(now);
            self.tell(Stay::InUse);
        }
    }

    /// All work is done and only a notice is left: the child may be ended at any moment, and
    /// nothing waits for it. Ended so, it must not look like one that a driver took down.
    pub fn notice(&mut self) {
        super::warm_start::remove_live_markers();
        self.foreground = None;
        self.tell(Stay::Notice);
    }

    fn tell(&self, stay: Stay) {
        // A resident that is gone ends the child with its job.
        if self.resident {
            let _ = super::send(FromChild::Staying(stay));
        }
    }
}

fn due(said: Option<Instant>, now: Instant) -> bool {
    said.is_none_or(|said| now.saturating_duration_since(said) >= AGAIN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_use_is_said_at_once_and_again_well_before_the_resident_gives_up() {
        let start = Instant::now();
        assert!(due(None, start));
        assert!(!due(Some(start), start + AGAIN - Duration::from_millis(1)));
        assert!(due(Some(start), start + AGAIN));
        let patience = Duration::from_millis(mdcap::standby::IN_USE_MS);
        assert!(AGAIN * 2 < patience);
    }
}
