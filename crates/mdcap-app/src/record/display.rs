//! DisplayConfig monitoring runs independently of capture admission.

use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use mdcap_capture::{RecordingDisplay, RecordingDisplaySample};
use mdcap_media::convert::SdrWhite;

const INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Change {
    White(SdrWhite),
    Closed,
}

pub(super) struct DisplayWatch {
    changes: mpsc::Receiver<Change>,
    closed: Arc<AtomicBool>,
    // Closing this sender cancels the helper between queries. A Windows call in progress
    // can finish on the helper without delaying Stop or the capture loop.
    _stop: mpsc::Sender<()>,
}

impl DisplayWatch {
    pub(super) fn start(display: RecordingDisplay) -> io::Result<Self> {
        let (updates, changes) = mpsc::sync_channel(1);
        let (stop, stopped) = mpsc::channel();
        let closed = Arc::new(AtomicBool::new(false));
        let terminal = Arc::clone(&closed);
        thread::Builder::new()
            .name("record-display".into())
            .spawn(move || {
                let mut missed = false;
                while stopped.recv_timeout(INTERVAL) == Err(mpsc::RecvTimeoutError::Timeout) {
                    if let Some(change) = observe(display.sample(), &mut missed) {
                        if change == Change::Closed {
                            terminal.store(true, Ordering::Release);
                            break;
                        }
                        if matches!(updates.try_send(change), Err(mpsc::TrySendError::Disconnected(_))) {
                            break;
                        }
                    }
                }
            })?;
        Ok(Self {
            changes,
            closed,
            _stop: stop,
        })
    }

    pub(super) fn change(&self) -> Option<Change> {
        if self.closed.load(Ordering::Acquire) {
            return Some(Change::Closed);
        }
        self.changes.try_recv().ok()
    }
}

fn observe(sample: RecordingDisplaySample, missed: &mut bool) -> Option<Change> {
    let consecutive = *missed && sample == RecordingDisplaySample::Missing;
    *missed = sample == RecordingDisplaySample::Missing;
    match sample {
        RecordingDisplaySample::Present { white: Some(white) } => {
            SdrWhite::from_scrgb(white as f32).ok().map(Change::White)
        }
        RecordingDisplaySample::GeometryChanged => Some(Change::Closed),
        RecordingDisplaySample::Missing if consecutive => Some(Change::Closed),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use RecordingDisplaySample::*;

    #[test]
    fn missing_white_keeps_the_previous_value_and_only_consecutive_display_misses_stop() {
        let mut missed = false;
        assert_eq!(
            observe(Present { white: Some(3.0) }, &mut missed),
            Some(Change::White(SdrWhite::from_scrgb(3.0).unwrap()))
        );
        assert_eq!(observe(Missing, &mut missed), None);
        assert_eq!(observe(Present { white: None }, &mut missed), None);
        assert_eq!(observe(Missing, &mut missed), None);
        assert_eq!(observe(Unavailable, &mut missed), None);
        assert_eq!(observe(Missing, &mut missed), None);
        assert_eq!(observe(Missing, &mut missed), Some(Change::Closed));
    }

    #[test]
    fn closure_takes_precedence_over_a_queued_white_update() {
        let (send, changes) = mpsc::sync_channel(1);
        send.send(Change::White(SdrWhite::from_scrgb(3.0).unwrap())).unwrap();
        let watch = DisplayWatch {
            changes,
            closed: Arc::new(AtomicBool::new(true)),
            _stop: mpsc::channel().0,
        };
        assert_eq!(watch.change(), Some(Change::Closed));
    }

    #[test]
    fn a_resolution_or_rotation_change_closes_the_fixed_canvas() {
        assert_eq!(observe(GeometryChanged, &mut false), Some(Change::Closed));
    }
}
