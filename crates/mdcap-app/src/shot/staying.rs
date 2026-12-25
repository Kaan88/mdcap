//! What the resident is told while this child outlives its capture.
//!
//! The resident is free for the next key as soon as it has `done` or `failed`, and gives the
//! child ten seconds more. The card can be used for longer than that, and what went wrong is to
//! be read whenever somebody looks: both are said here ([`mdcap_proto::Stay`]).

use std::{
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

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

    /// Keeps telling the resident while the interface thread is inside OLE's modal drag loop.
    pub fn while_blocked(&mut self) -> BlockedUse<'_> {
        self.in_use();
        let worker = self.resident.then(|| {
            spawn_blocked_heartbeat(AGAIN, || drop(super::send(FromChild::Staying(Stay::InUse))))
        });
        BlockedUse {
            staying: self,
            worker,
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

fn spawn_blocked_heartbeat(
    interval: Duration,
    mut tick: impl FnMut() + Send + 'static,
) -> (mpsc::Sender<()>, thread::JoinHandle<()>) {
    let (stop, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        while rx.recv_timeout(interval) == Err(mpsc::RecvTimeoutError::Timeout) {
            tick();
        }
    });
    (stop, handle)
}

fn due(said: Option<Instant>, now: Instant) -> bool {
    said.is_none_or(|said| now.saturating_duration_since(said) >= AGAIN)
}

pub(super) struct BlockedUse<'a> {
    staying: &'a mut Staying,
    worker: Option<(mpsc::Sender<()>, thread::JoinHandle<()>)>,
}

impl Drop for BlockedUse<'_> {
    fn drop(&mut self) {
        if let Some((stop, handle)) = self.worker.take() {
            drop(stop);
            let _ = handle.join();
            self.staying.said = Some(Instant::now());
        }
    }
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

    #[test]
    fn blocked_heartbeat_ticks_on_timeout_and_joins_immediately_on_disconnect() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let ticks = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&ticks);
        let (stop, handle) = spawn_blocked_heartbeat(Duration::from_millis(10), move || {
            count.fetch_add(1, Ordering::Relaxed);
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while ticks.load(Ordering::Relaxed) < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(ticks.load(Ordering::Relaxed) >= 2);
        let dropped_at = Instant::now();
        drop(stop);
        handle.join().unwrap();
        assert!(dropped_at.elapsed() < Duration::from_secs(1));
    }
}
