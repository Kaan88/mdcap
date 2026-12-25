//! DisplayConfig monitoring runs independently of capture admission.

use super::*;
use mdcap_capture::{RecordingDisplay, RecordingDisplaySample};
use mdcap_media::convert::SdrWhite;
use std::sync::atomic::{AtomicU8, Ordering};

const INTERVAL: Duration = Duration::from_secs(1);
const CLOSED: u8 = 1;
const HDR_MODE_CHANGED: u8 = 2;

pub(super) type HdrProbe = (Box<dyn Fn() -> Option<bool> + Send>, Option<bool>);
/// Returns `None` when the display probe failed transiently (keep current curve),
/// or `Some(gamma)` for the resolved SDR capture curve (`None` means sRGB).
pub(super) type GammaProbe = (Box<dyn Fn() -> Option<Option<f32>> + Send>, Option<f32>);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Change {
    White(SdrWhite),
    CaptureGamma(Option<f32>),
    Closed,
    HdrModeChanged,
}

pub(super) struct DisplayWatch {
    changes: mpsc::Receiver<Change>,
    terminal: Arc<AtomicU8>,
    // Closing this sender cancels the helper between queries. A Windows call in progress
    // can finish on the helper without delaying Stop or the capture loop.
    _stop: mpsc::Sender<()>,
}

impl DisplayWatch {
    pub(super) fn start(
        display: Option<RecordingDisplay>,
        hdr: Option<HdrProbe>,
        gamma: Option<GammaProbe>,
    ) -> io::Result<Self> {
        let (updates, changes) = mpsc::sync_channel(4);
        let (stop, stopped) = mpsc::channel();
        let terminal = Arc::new(AtomicU8::new(0));
        let publish = Arc::clone(&terminal);
        thread::Builder::new()
            .name("record-display".into())
            .spawn(move || {
                let mut missed = false;
                let mut hdr = hdr;
                let mut gamma = gamma;
                while stopped.recv_timeout(INTERVAL) == Err(mpsc::RecvTimeoutError::Timeout) {
                    if let Some((probe, baseline)) = &mut hdr
                        && observe_hdr(baseline, probe())
                    {
                        publish.store(HDR_MODE_CHANGED, Ordering::Release);
                        break;
                    }
                    if let Some((probe, current)) = &mut gamma
                        && let Some(next) = pending_gamma(*current, probe())
                    {
                        match updates.try_send(Change::CaptureGamma(next)) {
                            Ok(()) => *current = next,
                            Err(mpsc::TrySendError::Full(_)) => {}
                            Err(mpsc::TrySendError::Disconnected(_)) => break,
                        }
                    }
                    if let Some(change) = display
                        .as_ref()
                        .and_then(|d| observe(d.sample(), &mut missed))
                    {
                        if change == Change::Closed {
                            publish.store(CLOSED, Ordering::Release);
                            break;
                        }
                        if matches!(
                            updates.try_send(change),
                            Err(mpsc::TrySendError::Disconnected(_))
                        ) {
                            break;
                        }
                    }
                }
            })?;
        Ok(Self {
            changes,
            terminal,
            _stop: stop,
        })
    }

    pub(super) fn change(&self) -> Option<Change> {
        match self.terminal.load(Ordering::Acquire) {
            CLOSED => Some(Change::Closed),
            HDR_MODE_CHANGED => Some(Change::HdrModeChanged),
            _ => self.changes.try_recv().ok(),
        }
    }
}

fn observe_hdr(baseline: &mut Option<bool>, mode: Option<bool>) -> bool {
    mode.is_some_and(|mode| baseline.replace(mode).is_some_and(|old| old != mode))
}

fn pending_gamma(current: Option<f32>, sampled: Option<Option<f32>>) -> Option<Option<f32>> {
    let next = sampled?;
    (current != next).then_some(next)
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
    fn hdr_mode_change_detects_both_directions_with_an_unknown_initial_sample() {
        let mut initial = None;
        assert!(!observe_hdr(&mut initial, None));
        assert!(!observe_hdr(&mut initial, Some(false)));
        assert!(!observe_hdr(&mut initial, None));
        assert!(observe_hdr(&mut initial, Some(true)));
        assert!(!observe_hdr(&mut initial, Some(true)));
        assert!(observe_hdr(&mut initial, Some(false)));
    }

    #[test]
    fn closure_takes_precedence_over_a_queued_white_update() {
        let (send, changes) = mpsc::sync_channel(1);
        send.send(Change::White(SdrWhite::from_scrgb(3.0).unwrap()))
            .unwrap();
        let watch = DisplayWatch {
            changes,
            terminal: Arc::new(AtomicU8::new(1)),
            _stop: mpsc::channel().0,
        };
        assert_eq!(watch.change(), Some(Change::Closed));
    }

    #[test]
    fn a_resolution_or_rotation_change_closes_the_fixed_canvas() {
        assert_eq!(observe(GeometryChanged, &mut false), Some(Change::Closed));
    }

    #[test]
    fn capture_gamma_ignores_transient_probe_errors_and_reports_only_transitions() {
        assert_eq!(pending_gamma(Some(2.2), None), None);
        assert_eq!(pending_gamma(Some(2.2), Some(Some(2.2))), None);
        assert_eq!(pending_gamma(Some(2.2), Some(None)), Some(None));
        assert_eq!(pending_gamma(None, Some(None)), None);
        assert_eq!(pending_gamma(None, Some(Some(2.4))), Some(Some(2.4)));
    }
}
