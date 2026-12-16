//! Live aiming transitions and conversion of the chosen live frame.

use super::hdr::ExactPicture;
use mdcap_capture::{LiveCapture, LiveFrame, LiveNotice, LiveSample, Overlay, Wake};
use mdcap_model::{geom::Rect, overlay::Rounded};
use mdshared_text::image::Image;
use std::{
    sync::{
        Arc, Mutex,
        mpsc::{Receiver, TryRecvError},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

type Sample = Receiver<Result<LiveSample, String>>;

/// One display's bytes of a frozen live sample, for the overlay to keep while it shows them.
struct FrameBytes(Arc<LiveSample>, usize);

impl AsRef<[u8]> for FrameBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0.frames[self.1].bgra
    }
}

pub(super) enum PickedPicture {
    Key,
    Refrozen(Arc<LiveSample>),
    Live(Sample),
}

pub(super) enum View {
    Key,
    Starting(Option<Arc<LiveSample>>),
    Live,
    Freezing(Sample),
    Refrozen(Arc<LiveSample>),
}

pub(super) struct LiveAim {
    view: View,
    service: Option<LiveCapture>,
    first_frame: Option<Instant>,
    last_frozen: Option<Arc<LiveSample>>,
    consent_declined: bool,
}

impl Default for LiveAim {
    fn default() -> Self {
        Self {
            view: View::Key,
            service: None,
            first_frame: None,
            last_frozen: None,
            consent_declined: false,
        }
    }
}

impl LiveAim {
    pub(super) fn transparent(&self) -> bool {
        matches!(self.view, View::Live | View::Freezing(_))
    }

    pub(super) fn accepts_key_preview(&self) -> bool {
        matches!(self.view, View::Key | View::Starting(None))
    }

    /// Starts holding the live pixels once, so a following confirmation can use the preview.
    pub(super) fn freeze_for_output(&mut self, displays: &[Rect]) -> bool {
        if matches!(self.view, View::Live) {
            self.toggle(displays);
        }
        self.transparent()
    }

    pub(super) fn first_frame(&self) -> Option<Instant> {
        self.first_frame
    }

    pub(super) fn toggle(&mut self, displays: &[Rect]) {
        match &self.view {
            View::Key => self.view = View::Starting(None),
            View::Refrozen(previous) => self.view = View::Starting(Some(Arc::clone(previous))),
            View::Starting(previous) => {
                self.view = previous
                    .as_ref()
                    .map_or(View::Key, |frame| View::Refrozen(Arc::clone(frame)));
                self.service = None;
                self.first_frame = None;
            }
            View::Live => {
                if let Some(service) = &self.service {
                    self.view = View::Freezing(service.sample_to_freeze(displays.to_vec()));
                }
            }
            View::Freezing(_) => self.view = View::Live,
        }
    }

    pub(super) fn advance(
        &mut self,
        overlay: &mut Overlay<'_>,
        displays: &[Rect],
        durable: bool,
        workers: &Mutex<Vec<JoinHandle<()>>>,
        wake: Wake,
    ) -> Result<bool, String> {
        while let Some(notice) = self.service.as_ref().and_then(LiveCapture::notice) {
            match notice {
                LiveNotice::Ready(time) => self.first_frame = Some(time),
                LiveNotice::Failed(error) => return self.restore(overlay, error),
                LiveNotice::ConsentDeclined => {
                    self.consent_declined = true;
                    return self
                        .restore(overlay, "The user declined borderless live capture".into());
                }
            }
        }
        match &self.view {
            View::Starting(_) if durable => {
                if self.consent_declined {
                    return self
                        .restore(overlay, "The user declined borderless live capture".into());
                }
                if self.service.is_none() {
                    let (service, worker) = LiveCapture::start(displays.to_vec(), wake);
                    self.service = Some(service);
                    workers
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(worker);
                }
                if self.first_frame.is_none() {
                    return Ok(false);
                }
                if let Err(error) = overlay.set_live(true) {
                    return self.restore(overlay, error.to_string());
                }
                self.view = View::Live;
                Ok(true)
            }
            View::Freezing(sample) => {
                let frames = match sample.try_recv() {
                    Ok(Ok(frames)) => frames,
                    Err(TryRecvError::Empty) => return Ok(false),
                    other => {
                        self.view = View::Live;
                        return Err(match other {
                            Ok(Err(error)) => error,
                            _ => "Live capture stopped".into(),
                        });
                    }
                };
                let frames = Arc::new(frames);
                let pictures = (0..frames.frames.len())
                    .map(|index| {
                        let bytes: mdcap_capture::Raster =
                            std::rc::Rc::new(FrameBytes(Arc::clone(&frames), index));
                        (frames.frames[index].bounds, bytes)
                    })
                    .collect();
                if let Err(error) = overlay
                    .present(pictures)
                    .and_then(|()| overlay.set_live(false))
                {
                    // The overlay put the key-time picture back on these displays (or
                    // records them as unknown). No earlier frozen frame is on screen now.
                    self.last_frozen = None;
                    self.view = View::Live;
                    return Err(error.to_string());
                }
                self.last_frozen = Some(Arc::clone(&frames));
                self.view = View::Refrozen(frames);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn restore(&mut self, overlay: &mut Overlay<'_>, error: String) -> Result<bool, String> {
        let visible = self.transparent();
        self.service = None;
        self.first_frame = None;
        self.view = self
            .last_frozen
            .as_ref()
            .map_or(View::Key, |frame| View::Refrozen(Arc::clone(frame)));
        if visible {
            overlay
                .set_live(false)
                .map_err(|restore| format!("{error}; restore frozen overlay: {restore}"))?;
        }
        Err(error)
    }

    /// The sample frozen on `Tab` when that is the picture on screen.
    pub(super) fn refrozen(&self) -> Option<&LiveSample> {
        match &self.view {
            View::Refrozen(sample) => Some(sample),
            _ => None,
        }
    }
    pub(super) fn pick(&self, pieces: &[Rect], window: bool, displays: &[Rect]) -> PickedPicture {
        if pieces.is_empty() {
            return PickedPicture::Key;
        }
        match &self.view {
            View::Refrozen(frames) | View::Starting(Some(frames)) => {
                PickedPicture::Refrozen(Arc::clone(frames))
            }
            View::Live | View::Freezing(_) => {
                self.service.as_ref().map_or(PickedPicture::Key, |service| {
                    let targets = if window {
                        displays.to_vec()
                    } else {
                        super::covered_displays(displays, pieces)
                    };
                    PickedPicture::Live(service.sample(targets))
                })
            }
            View::Key | View::Starting(None) => PickedPicture::Key,
        }
    }
}

pub(super) struct Confirmation {
    pub(super) rect: Rect,
    pub(super) rounded: Option<Rounded>,
    pub(super) picture: ExactPicture,
    pub(super) label: &'static str,
}

pub(super) fn picture(
    source: PickedPicture,
    rect: Rect,
    displays: &[Rect],
    confirmed: Instant,
    window: Option<(usize, u32)>,
    pieces: Option<&[Rect]>,
) -> Result<Option<Confirmation>, String> {
    let (frames, kind) = match source {
        PickedPicture::Key => return Ok(None),
        PickedPicture::Refrozen(frames) => (frames, "Live frame frozen on Tab"),
        PickedPicture::Live(sample) => {
            let wait =
                (confirmed + Duration::from_millis(300)).saturating_duration_since(Instant::now());
            let frames = sample
                .recv_timeout(wait)
                .map_err(|_| "Live frame missed the capture deadline")??;
            (Arc::new(frames), "Live frame captured on confirmation")
        }
    };
    let (rect, rounded) = match window {
        Some(identity) => {
            let window = frames
                .windows
                .iter()
                .find(|w| w.identity == identity)
                .ok_or("The selected window was no longer visible in the live frame")?;
            // A maximised window is outlined cut to its monitor; the picture is cut alike.
            match frames
                .stacking
                .as_ref()
                .and_then(|stacking| stacking.clip_of(identity))
            {
                Some(monitor) => (
                    window
                        .rect
                        .intersect(monitor)
                        .ok_or("The selected window is off its monitor in the live frame")?,
                    None,
                ),
                None => (window.rect, window.rounded),
            }
        }
        None => (rect, None),
    };
    let pieces = pieces.unwrap_or(std::slice::from_ref(&rect));
    Ok(Some(Confirmation {
        rect,
        rounded,
        picture: crop(rect, &frames.frames, displays, pieces)?,
        label: kind,
    }))
}

pub(super) fn crop(
    selection: Rect,
    frames: &[LiveFrame],
    displays: &[Rect],
    pieces: &[Rect],
) -> Result<ExactPicture, String> {
    if displays.iter().any(|r| {
        pieces.iter().any(|part| part.intersect(*r).is_some())
            && !frames.iter().any(|frame| frame.bounds == *r)
    }) {
        return Err("GPU frame did not cover the selection".into());
    }
    if selection.is_empty() {
        return Err("GPU selection is empty".into());
    }
    let len = (selection.w as usize)
        .checked_mul(selection.h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or("GPU selection is too large")?;
    let mut rgba = vec![0; len];
    for (frame, rect) in frames.iter().flat_map(|frame| {
        pieces.iter().filter_map(move |part| {
            Some((frame, frame.bounds.intersect(*part)?.intersect(selection)?))
        })
    }) {
        for y in rect.y..rect.bottom() {
            let from = ((y - frame.bounds.y) as usize * frame.bounds.w as usize
                + (rect.x - frame.bounds.x) as usize)
                * 4;
            let to = ((y - selection.y) as usize * selection.w as usize
                + (rect.x - selection.x) as usize)
                * 4;
            let n = rect.w as usize * 4;
            for (src, dst) in frame
                .bgra
                .get(from..from + n)
                .ok_or("Incomplete GPU frame")?
                .as_chunks::<4>()
                .0
                .iter()
                .zip(rgba[to..to + n].as_chunks_mut::<4>().0.iter_mut())
            {
                dst.copy_from_slice(&[src[2], src[1], src[0], 255]);
            }
        }
    }
    let image =
        Image::new(selection.w as u32, selection.h as u32, rgba).ok_or("Invalid GPU image")?;
    let hdr = mdcap_capture::live_hdr_ordered(selection, frames, pieces, displays);
    Ok(ExactPicture { image, hdr })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggling_twice_before_the_device_is_ready_keeps_the_frozen_picture() {
        let mut live = LiveAim::default();
        live.toggle(&[]);
        assert!(matches!(live.view, View::Starting(None)));
        assert!(!live.transparent());
        live.toggle(&[]);
        assert!(live.accepts_key_preview());
        let frame = Arc::new(LiveSample {
            frames: Vec::new(),
            windows: Vec::new(),
            stacking: None,
        });
        live.view = View::Refrozen(Arc::clone(&frame));
        assert!(!live.accepts_key_preview());
        assert!(!live.freeze_for_output(&[]));
        live.toggle(&[]);
        live.toggle(&[]);
        assert!(matches!(live.view, View::Refrozen(ref value) if Arc::ptr_eq(value, &frame)));
    }

    #[test]
    fn live_window_confirmation_uses_the_sampled_rectangle_and_corners() {
        let screen = Rect::new(0, 0, 30, 30);
        let moved = Rect::new(11, 12, 12, 12);
        let rounded = Rounded {
            frame: moved,
            radius: 4,
        };
        let sample = Arc::new(LiveSample {
            frames: vec![LiveFrame {
                hdr: false,
                bounds: screen,
                bgra: vec![128; 30 * 30 * 4],
                rgba: vec![0; 30 * 30 * 4],
                white: 1.0,
            }],
            windows: vec![mdcap_capture::Window {
                identity: (12, 15),
                rect: moved,
                rounded: Some(rounded),
                pass_through: None,
            }],
            stacking: None,
        });
        let result = picture(
            PickedPicture::Refrozen(Arc::clone(&sample)),
            Rect::new(0, 0, 10, 10),
            &[screen],
            Instant::now(),
            Some((12, 15)),
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(result.rect, moved);
        assert_eq!(result.rounded, Some(rounded));
        assert_eq!(result.picture.image.width, 12);
        assert!(
            picture(
                PickedPicture::Refrozen(sample),
                screen,
                &[screen],
                Instant::now(),
                Some((12, 20)),
                None,
            )
            .is_err()
        );
    }

    #[test]
    fn a_maximised_window_is_taken_cut_to_its_monitor_as_it_was_outlined() {
        let left = Rect::new(0, 0, 30, 30);
        let right = Rect::new(30, 0, 30, 30);
        // Maximised on the left monitor: its frame overhangs onto the right one.
        let zoomed = mdcap_capture::Window {
            identity: (12, 15),
            rect: Rect::new(0, 0, 34, 30),
            rounded: None,
            pass_through: None,
        };
        let frame = |bounds: Rect| LiveFrame {
            hdr: false,
            bounds,
            bgra: vec![128; 30 * 30 * 4],
            rgba: vec![0; 30 * 30 * 4],
            white: 1.0,
        };
        let sample = Arc::new(LiveSample {
            frames: vec![frame(left), frame(right)],
            windows: vec![zoomed.clone()],
            stacking: Some(mdcap_capture::elements::test_support::stacking_maximised(
                std::slice::from_ref(&zoomed),
                left,
                &[left, right],
            )),
        });
        let result = picture(
            PickedPicture::Refrozen(sample),
            left,
            &[left, right],
            Instant::now(),
            Some(zoomed.identity),
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(result.rect, left);
        assert_eq!(result.picture.image.width, 30);
    }

    #[test]
    fn starting_live_keeps_the_rebuilt_key_preview_available() {
        let mut live = LiveAim::default();
        live.toggle(&[]);
        assert!(live.accepts_key_preview());
        assert!(!live.transparent());
        live.toggle(&[]);
        assert!(live.accepts_key_preview());
    }

    #[test]
    fn live_crop_uses_fresh_pixels_and_leaves_monitor_gaps_transparent() {
        let frame = |x, blue| LiveFrame {
            hdr: false,
            bounds: Rect::new(x, -1, 1, 1),
            bgra: vec![blue, 2, 1, 255],
            rgba: vec![0, 0, 0, 0x3c00],
            white: 1.0,
        };
        let bounds = Rect::new(-1, -1, 3, 1);
        let frames = [frame(-1, 3), frame(1, 9)];
        let picture = crop(
            bounds,
            &frames,
            &frames.each_ref().map(|f| f.bounds),
            &[bounds],
        )
        .unwrap();
        assert_eq!(picture.image.rgba, [1, 2, 3, 255, 0, 0, 0, 0, 1, 2, 9, 255]);
        assert!(picture.hdr.is_none());
    }

    #[test]
    fn live_repeat_ignores_pixels_inside_the_canvas_but_outside_its_pieces() {
        let bounds = Rect::new(0, 0, 3, 1);
        let sampled = LiveFrame {
            hdr: true,
            bounds,
            bgra: vec![255; 12],
            rgba: vec![
                0x3800, 0, 0, 0x3c00, 0x4500, 0, 0, 0x3c00, 0x3800, 0, 0, 0x3c00,
            ],
            white: 1.0,
        };
        let pieces = [Rect::new(0, 0, 1, 1), Rect::new(2, 0, 1, 1)];
        let display = sampled.bounds;
        let result = crop(bounds, &[sampled], &[display], &pieces).unwrap();
        assert_eq!(&result.image.rgba[4..8], &[0; 4]);
        assert!(result.hdr.is_none());
    }
}
