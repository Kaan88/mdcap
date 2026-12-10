//! Selects the published picture and keeps enhancement writes off the clipboard path.

use mdcap_capture::{FrameDecision, GpuCancel, GpuJob, LateFrame, Reconstruction, encode_jxr};
use mdcap_library::Stored;
use mdcap_model::geom::{Pt, Rect};
use mdshared_text::image::Image;
use std::{
    sync::{Arc, OnceLock, atomic::Ordering, mpsc},
    thread::JoinHandle,
    time::{Duration, Instant},
};

pub(super) const CONFIRM_WAIT: Duration = Duration::from_millis(300);
pub(super) const REBUILD_LIMIT: Duration = Duration::from_millis(150);
// The measured cold acquisition range was 205–240 ms on this display.
const MIN_GPU_TIME: Duration = Duration::from_millis(240);

pub(super) fn deadline(available: Instant, confirmed: Instant, quiet: bool) -> Instant {
    if quiet {
        available + CONFIRM_WAIT
    } else {
        confirmed + CONFIRM_WAIT
    }
}
type LateResult = Result<Arc<LateFrame>, String>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Interest {
    Pointer(Option<Rect>),
    Selection(Vec<Rect>),
}

impl Interest {
    pub(super) fn new(displays: &[Rect], selection: Option<Rect>, pointer: Pt) -> Self {
        if let Some(rect) = selection.filter(|r| !r.is_empty()) {
            Self::Selection(super::covered_displays(displays, &[rect]))
        } else {
            Self::Pointer(displays.iter().copied().find(|d| d.contains(pointer)))
        }
    }
}

pub(super) struct DisplayInterest {
    current: Interest,
    hover: Option<(Interest, u32)>,
}

impl DisplayInterest {
    const SETTLE_MS: u32 = 100;

    pub(super) fn new(current: Interest) -> Self {
        Self {
            current,
            hover: None,
        }
    }

    pub(super) fn update(
        &mut self,
        next: Interest,
        dragging: bool,
        now_ms: u32,
    ) -> Option<Interest> {
        if next == self.current || (dragging && matches!(next, Interest::Pointer(_))) {
            self.hover = None;
            return None;
        }
        if matches!(next, Interest::Pointer(_)) {
            match &self.hover {
                Some((candidate, at)) if *candidate == next => {
                    if now_ms < *at {
                        return None;
                    }
                }
                _ => {
                    self.hover = Some((next, now_ms.saturating_add(Self::SETTLE_MS)));
                    return None;
                }
            }
        }
        self.hover = None;
        self.current = next.clone();
        Some(next)
    }

    pub(super) fn wait_ms(&self, now_ms: u32) -> Option<u32> {
        self.hover.as_ref().map(|(_, at)| at.saturating_sub(now_ms))
    }
}

pub(super) type Pictures = Vec<(Rect, Vec<u8>)>;

pub(super) struct Preview {
    pub(super) control: Option<Arc<GpuCancel>>,
    pub(super) pictures: Result<Pictures, &'static str>,
}

struct Sample {
    rect: Rect,
    completed: Instant,
    key_us: Option<u32>,
    result: LateResult,
    preview: Arc<OnceLock<Reconstruction>>,
    control: Arc<GpuCancel>,
}

pub(super) struct Flight {
    rect: Rect,
    control: Arc<GpuCancel>,
    preview: JoinHandle<()>,
}

impl Flight {
    pub(super) fn is_finished(&self) -> bool {
        self.control.is_finished() && self.preview.is_finished()
    }
}

impl Drop for Flight {
    fn drop(&mut self) {
        self.control.cancel();
    }
}

pub(super) struct Jobs<'a> {
    worker: &'a super::Worker,
    frozen: &'a super::Frozen,
    capture_available: Instant,
    rebuild_available: Instant,
    quiet: bool,
    verified_awake: bool,
    injected_panic: bool,
    tx: mpsc::Sender<Sample>,
    rx: mpsc::Receiver<Sample>,
    pending: Vec<Flight>,
    retired: Vec<Flight>,
    ready: Vec<Sample>,
    pub(super) started_us: Option<u128>,
}

fn enough_time(available: Instant, confirmed: Option<Instant>, quiet: bool, now: Instant) -> bool {
    confirmed.is_none_or(|at| {
        deadline(available, at, quiet).saturating_duration_since(now) >= MIN_GPU_TIME
    })
}

fn waits_for_retired(
    speculative: bool,
    rect: Rect,
    mut retired: impl Iterator<Item = (Rect, bool)>,
) -> bool {
    const MAX_RETIRED_FOR_SPECULATION: usize = 2;
    let mut outstanding = 0;
    retired.any(|(display, finished)| {
        if finished {
            return false;
        }
        outstanding += 1;
        display == rect || (speculative && outstanding >= MAX_RETIRED_FOR_SPECULATION)
    })
}

impl<'a> Jobs<'a> {
    pub(super) fn new(
        worker: &'a super::Worker,
        frozen: &'a super::Frozen,
        available: Instant,
        rebuild_available: Instant,
        options: &super::Options,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            worker,
            frozen,
            capture_available: available,
            rebuild_available,
            quiet: options.after == Some(mdcap_model::keytable::After::Quiet),
            verified_awake: options.script.is_some()
                && options.no_clipboard
                && crate::selftest::verified_awake(),
            injected_panic: matches!(options.inject, Some(super::Injection::PreviewPanic)),
            tx,
            rx,
            pending: Vec::new(),
            retired: Vec::new(),
            ready: Vec::new(),
            started_us: None,
        }
    }

    /// Reconciles work with the latest interest and returns whether a cancellation is still draining.
    pub(super) fn update(&mut self, interest: &Interest, confirmed: Option<Instant>) -> bool {
        let (rects, speculative) = match interest {
            Interest::Pointer(rect) => (rect.as_slice(), true),
            Interest::Selection(rects) => (rects.as_slice(), false),
        };
        let mut index = self.pending.len();
        while index != 0 {
            index -= 1;
            if !rects.contains(&self.pending[index].rect) {
                self.retire(index);
            }
        }
        self.retired.retain(|flight| !flight.is_finished());
        self.ready.retain(|sample| {
            self.pending
                .iter()
                .any(|flight| Arc::ptr_eq(&flight.control, &sample.control))
        });
        while let Ok(sample) = self.rx.try_recv() {
            if self
                .pending
                .iter()
                .any(|flight| Arc::ptr_eq(&flight.control, &sample.control))
            {
                self.ready.push(sample);
            }
        }
        if !self.worker.run_gpu
            || self.worker.cancelled.load(Ordering::Acquire)
            || !enough_time(
                self.rebuild_available,
                confirmed,
                self.quiet,
                Instant::now(),
            )
        {
            return false;
        }
        let mut waiting = false;
        for &rect in rects {
            if self.pending.iter().any(|flight| flight.rect == rect) {
                continue;
            }
            if waits_for_retired(
                speculative,
                rect,
                self.retired
                    .iter()
                    .map(|flight| (flight.rect, flight.is_finished())),
            ) {
                waiting = true;
                continue;
            }
            self.started_us
                .get_or_insert_with(|| self.capture_available.elapsed().as_micros());
            let (job, guard) = GpuJob::start(rect, self.verified_awake);
            let control = Arc::new(guard);
            let worker_control = Arc::clone(&control);
            let tx = self.tx.clone();
            let preview = self.worker.preview.clone();
            let preview_cancel = Arc::clone(&self.worker.preview_cancel);
            let (clock, key, wake) = (self.worker.clock, self.worker.key, self.worker.wake);
            let (bounds, windows, pixels) = (
                self.frozen.bounds,
                self.frozen.windows.clone(),
                self.frozen.pixels.clone(),
            );
            let (quiet, inject) = (self.quiet, self.injected_panic);
            let thread = std::thread::spawn(move || {
                let result = job
                    .until(Instant::now() + Duration::from_millis(430))
                    .map(Arc::new);
                let key_us = result
                    .as_ref()
                    .ok()
                    .and_then(|frame| frame.acquired_qpc)
                    .map(|acquired| clock.us(key, acquired));
                let cached = Arc::new(OnceLock::new());
                if tx
                    .send(Sample {
                        rect,
                        completed: Instant::now(),
                        key_us,
                        result: result.clone(),
                        preview: Arc::clone(&cached),
                        control: Arc::clone(&worker_control),
                    })
                    .is_err()
                {
                    return;
                }
                if !quiet && let Ok(frame) = result {
                    let stop = Instant::now() + REBUILD_LIMIT;
                    let going = || {
                        !preview_cancel.load(Ordering::Acquire)
                            && !worker_control.is_cancelled()
                            && Instant::now() < stop
                    };
                    let preview_result = protected(|| {
                        assert!(!inject, "Injected preview panic");
                        if let Ok(rebuilt) =
                            frame.prepare(pixels.as_ref(), bounds, &[rect], &windows, going)
                        {
                            let rebuilt = cached.get_or_init(|| rebuilt);
                            if let Some(pictures) = rebuilt.preview(going) {
                                let _ = preview.send(Preview {
                                    control: Some(Arc::clone(&worker_control)),
                                    pictures: Ok(pictures),
                                });
                                wake.post();
                            }
                        }
                    });
                    if let Err(reason) = preview_result {
                        let _ = preview.send(Preview {
                            control: Some(worker_control),
                            pictures: Err(reason),
                        });
                        wake.post();
                    }
                }
            });
            self.pending.push(Flight {
                rect,
                control,
                preview: thread,
            });
        }
        waiting
    }

    fn retire(&mut self, index: usize) {
        let job = self.pending.swap_remove(index);
        job.control.cancel();
        self.retired.push(job);
    }

    pub(super) fn cancel(&mut self) {
        while !self.pending.is_empty() {
            self.retire(self.pending.len() - 1);
        }
    }

    fn collect(&mut self, confirmed: Instant) -> (Vec<Sample>, Vec<String>) {
        let deadline = deadline(self.rebuild_available, confirmed, self.quiet);
        let mut frames = Vec::new();
        let mut failures = Vec::new();
        while !self.pending.is_empty() {
            let sample = if let Some(sample) = self.ready.pop() {
                sample
            } else {
                let Ok(sample) = self
                    .rx
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                else {
                    break;
                };
                sample
            };
            let Some(index) = self
                .pending
                .iter()
                .position(|flight| Arc::ptr_eq(&flight.control, &sample.control))
            else {
                continue;
            };
            if sample.completed <= deadline {
                match &sample.result {
                    Ok(_) => frames.push(sample),
                    Err(reason) => failures.push(reason.clone()),
                }
                self.retire(index);
            }
        }
        if !self.pending.is_empty() {
            failures.push(format!(
                "{} display(s) missed the capture deadline",
                self.pending.len()
            ));
        }
        self.cancel();
        (frames, failures)
    }

    pub(super) fn choose(
        &mut self,
        targets: Vec<Rect>,
        selection: Selection<'_>,
    ) -> (Option<ExactPicture>, String, Option<u32>) {
        let interest = Interest::Selection(targets);
        while self.update(&interest, Some(selection.confirmed)) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let (frames, failures) = self.collect(selection.confirmed);
        let key_us = frames.iter().filter_map(|sample| sample.key_us).max();
        let (picture, message) = choose(&frames, selection);
        let message = if failures.is_empty() {
            if self.started_us.is_none() {
                "GDI copy used: GPU disabled or insufficient time to start a device".into()
            } else {
                message
            }
        } else {
            format!("{message}; GPU outputs: {}", failures.join("; "))
        };
        (picture, message, key_us)
    }
}

impl Drop for Jobs<'_> {
    fn drop(&mut self) {
        self.cancel();
        self.worker
            .gpu_flights
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .append(&mut self.retired);
    }
}

pub(super) struct ExactPicture {
    pub image: Image,
    pub hdr: Option<Vec<u16>>,
}

pub(super) struct Selection<'a> {
    pub confirmed: Instant,
    pub rect: Rect,
    pub pixels: &'a [u32],
    pub bounds: Rect,
    pub coverage: &'a [Rect],
    pub pieces: &'a [Rect],
    pub windows: &'a [Rect],
    pub panic: bool,
}

fn choose(
    frames: &[Sample],
    Selection {
        confirmed,
        rect,
        pixels,
        bounds,
        coverage,
        pieces,
        windows,
        panic: inject_panic,
    }: Selection<'_>,
) -> (Option<ExactPicture>, String) {
    if frames.is_empty() {
        return (None, "GDI copy used: no timely GPU frame".into());
    }
    let successful = frames
        .iter()
        .filter_map(|sample| sample.result.as_ref().ok());
    let diagnostic = format!(
        "worker_ms={} pointer_only={} unclear={} sampled_before_confirm={}",
        successful
            .clone()
            .map(|late| late.elapsed_ms)
            .max()
            .unwrap_or_default(),
        successful
            .clone()
            .map(|late| late.pointer_frames)
            .sum::<u32>(),
        successful
            .clone()
            .map(|late| late.unclear_frames)
            .sum::<u32>(),
        successful.clone().all(|late| late.sampled_at <= confirmed)
    );
    let expires = Instant::now() + REBUILD_LIMIT;
    let going = || Instant::now() < expires;
    let result = protected(|| {
        assert!(!inject_panic, "Injected rebuild panic");
        for sample in frames {
            if sample.preview.get().is_none()
                && let Ok(frame) = &sample.result
            {
                match frame.prepare(pixels, bounds, &[sample.rect], windows, going) {
                    Ok(rebuilt) => {
                        let _ = sample.preview.set(rebuilt);
                    }
                    Err(mdcap_capture::PrepareError::Budget) => return FrameDecision::Budget,
                    Err(mdcap_capture::PrepareError::Incomplete) => {}
                }
            }
        }
        let prepared: Vec<_> = frames
            .iter()
            .filter_map(|sample| sample.preview.get())
            .collect();
        Reconstruction::crop_pieces(&prepared, bounds, pixels, rect, coverage, pieces, going)
    });
    let exact = match result {
        Err(reason) => return (None, format!("GDI copy used: {reason}")),
        Ok(FrameDecision::Budget) => {
            return (None, "GDI copy used: 150 ms rebuild budget expired".into());
        }
        Ok(FrameDecision::Exact(exact)) => exact,
        Ok(FrameDecision::Sdr) => return (None, "GDI copy used: selection is SDR".into()),
        Ok(FrameDecision::Incomplete) => {
            return (
                None,
                "GDI copy used: late display geometry did not match".into(),
            );
        }
    };
    let Some(image) = Image::new(rect.w as u32, rect.h as u32, exact.rgba) else {
        return (None, "GDI copy used: invalid rebuilt dimensions".into());
    };
    let c = exact.counts;
    let distortion = exact
        .profiles
        .iter()
        .map(|(rect, profile)| format!("{},{},{},{}:{profile:?}", rect.x, rect.y, rect.w, rect.h))
        .collect::<Vec<_>>()
        .join(";");
    let detail = format!(
        "GPU frame used: gpu_tiles={} corrected_tiles={} uncorrected_tiles={} clipped_kept={} differing_pixels={} compared_pixels={} missing_displays={} above_white={} max_scrgb={:.4} distortion=[{distortion}] {diagnostic}",
        c.gpu_tiles,
        c.corrected_tiles,
        c.uncorrected_tiles,
        c.clipped_kept,
        exact.different,
        exact.compared,
        exact.missing_displays,
        exact.above_white,
        exact.max_scrgb
    );
    (
        Some(ExactPicture {
            image,
            hdr: exact.hdr,
        }),
        detail,
    )
}

pub(super) fn protected<T>(work: impl FnOnce() -> T) -> Result<T, &'static str> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).map_err(|_| "rebuild panicked")
}

pub(super) struct Publication {
    pub exact: bool,
    pub detail: String,
}

pub(super) fn publish(
    stored: &Stored,
    png: &[u8],
    picture: &ExactPicture,
    already_committed: bool,
) -> Publication {
    let stored_png = if already_committed {
        "exact.png".into()
    } else {
        match mdcap_library::publish_exact(stored, png) {
            Ok(()) => "exact.png".into(),
            Err(e) => format!("exact.png failed ({e})"),
        }
    };
    let hdr = match &picture.hdr {
        None => "none".into(),
        Some(words) => match encode_jxr(picture.image.width, picture.image.height, words)
            .map_err(|e| e.to_string())
            .and_then(|jxr| mdcap_library::publish_hdr(stored, &jxr).map_err(|e| e.to_string()))
        {
            Ok(()) => "original.jxr".into(),
            Err(e) => format!("JPEG XR failed ({e})"),
        },
    };
    Publication {
        exact: stored_png == "exact.png",
        detail: format!("enhancement={stored_png} hdr={hdr}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn crossing_displays_does_not_prefetch_until_the_pointer_settles_or_a_drag_reaches_them() {
        let [a, b, c] = [0, 100, 200].map(|x| Rect::new(x, 0, 100, 100));
        let displays = [a, b, c];
        let at = |x| Interest::new(&displays, None, Pt::new(x, 0));
        let mut interest = DisplayInterest::new(at(0));
        assert_eq!(interest.update(at(101), false, 10), None);
        assert_eq!(interest.update(at(201), false, 25), None);
        assert_eq!(interest.update(at(202), false, 124), None);
        assert_eq!(interest.wait_ms(124), Some(1));
        assert_eq!(
            interest.update(at(209), false, 125),
            Some(Interest::Pointer(Some(c)))
        );
        assert_eq!(interest.update(at(101), true, 130), None);
        assert_eq!(interest.wait_ms(131), None);
        let span = Interest::new(&displays, Some(Rect::new(99, 0, 2, 1)), Pt::new(201, 0));
        assert_eq!(
            interest.update(span, true, 131),
            Some(Interest::Selection(vec![a, b]))
        );
    }

    #[test]
    fn speculative_replacement_only_waits_for_its_display_or_the_retired_limit() {
        let a = Rect::new(0, 0, 100, 100);
        let b = Rect::new(100, 0, 100, 100);
        let c = Rect::new(200, 0, 100, 100);
        assert!(waits_for_retired(true, a, [(a, false)].into_iter()));
        assert!(!waits_for_retired(true, b, [(a, false)].into_iter()));
        assert!(waits_for_retired(
            true,
            c,
            [(a, false), (b, false)].into_iter()
        ));
        assert!(!waits_for_retired(
            true,
            c,
            [(a, false), (b, true)].into_iter()
        ));
        assert!(!waits_for_retired(
            false,
            c,
            [(a, false), (b, false)].into_iter()
        ));
        assert!(!waits_for_retired(false, b, [(a, false)].into_iter()));
        assert!(waits_for_retired(false, a, [(a, false)].into_iter()));
    }

    #[test]
    fn quiet_deadline_starts_at_durability_and_capture_plan_checks_a_minimum() {
        let key = Instant::now();
        let ready = key + Duration::from_millis(120);
        assert_eq!(deadline(ready, key, true), ready + CONFIRM_WAIT);
        assert_eq!(deadline(ready, key, false), key + CONFIRM_WAIT);
        assert!(enough_time(ready, Some(key), true, ready));
        assert!(!enough_time(ready, Some(key), false, ready));
        assert!(enough_time(
            ready,
            Some(key),
            false,
            key + Duration::from_millis(60)
        ));
        assert!(!enough_time(
            ready,
            Some(key),
            false,
            key + Duration::from_millis(61)
        ));
    }
    #[test]
    fn rebuild_unwind_becomes_a_fallback_reason() {
        assert_eq!(
            protected(|| panic!("injected")),
            Err::<(), _>("rebuild panicked")
        );
        assert_eq!(protected(|| 42), Ok(42));
    }
}
