use std::{
    sync::{
        Arc, Mutex, OnceLock,
        mpsc::{self, Receiver, RecvTimeoutError, TryRecvError},
    },
    time::{Duration, Instant},
};

use crate::{
    Code, Error, GrayImage, OcrEngine, SensitiveDetector, SensitiveError, SensitiveReport, Text,
    catch_panic, codes,
};

const POLL_INTERVAL: Duration = Duration::from_millis(5);
const STOP_GRACE: Duration = Duration::from_millis(100);

/// A cooperative stop signal for engines. Check it before and during expensive work.
pub struct Control {
    cancelled: OnceLock<Instant>,
    deadline: Instant,
}

impl Control {
    pub fn check(&self) -> Result<(), Error> {
        if self.cancelled.get().is_some() {
            Err(Error::Cancelled)
        } else if Instant::now() >= self.deadline {
            Err(Error::TimedOut)
        } else {
            Ok(())
        }
    }

    fn state(&self, now: Instant) -> WorkerState {
        let stop_at = self
            .cancelled
            .get()
            .copied()
            .unwrap_or(self.deadline)
            .min(self.deadline);
        if now.saturating_duration_since(stop_at) >= STOP_GRACE {
            WorkerState::Stalled
        } else {
            WorkerState::Busy
        }
    }
}

pub struct Request {
    pub image: GrayImage,
    /// Preferred BCP 47 language tag, or the Windows profile preference.
    pub language: Option<String>,
    /// Wall-clock budget, including worker startup.
    pub timeout: Duration,
}

pub struct Recognition {
    /// Code results remain available if OCR fails before the job deadline.
    pub text: Result<Text, Error>,
    pub codes: Result<Vec<Code>, Error>,
    /// Detector or OCR failures and limit errors must be shown to the user.
    pub sensitive: Result<SensitiveReport, SensitiveError>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkerState {
    Idle,
    Busy,
    /// The task has not stopped after its deadline or a cancellation request.
    Stalled,
}

/// Own one per recognition host. It has no idle Rust thread and permits one running
/// request at a time, including during cooperative cancellation.
pub struct Recognizer {
    engine: Arc<dyn OcrEngine>,
    detector: Arc<SensitiveDetector>,
    active: Arc<Mutex<Option<Arc<Control>>>>,
}

impl Recognizer {
    pub fn new(engine: impl OcrEngine, detector: SensitiveDetector) -> Self {
        Self {
            engine: Arc::new(engine),
            detector: Arc::new(detector),
            active: Arc::new(Mutex::new(None)),
        }
    }

    pub fn state(&self) -> WorkerState {
        self.active
            .lock()
            .unwrap()
            .as_ref()
            .map_or(WorkerState::Idle, |control| control.state(Instant::now()))
    }

    pub fn start(&self, request: Request) -> Result<Job, Error> {
        let deadline = Instant::now()
            .checked_add(request.timeout)
            .ok_or(Error::TimedOut)?;
        let control = Arc::new(Control {
            cancelled: OnceLock::new(),
            deadline,
        });
        control.check()?;
        {
            let mut active = self.active.lock().unwrap();
            if let Some(current) = active.as_ref() {
                return Err(match current.state(Instant::now()) {
                    WorkerState::Stalled => Error::Stalled,
                    WorkerState::Busy | WorkerState::Idle => Error::Busy,
                });
            }
            *active = Some(control.clone());
        }
        let permit = Permit(self.active.clone());
        let engine = self.engine.clone();
        let detector = self.detector.clone();
        let (send, receive) = mpsc::channel();
        let task = control.clone();
        std::thread::Builder::new()
            .name("mdcap-recognize".into())
            .spawn(move || {
                let result = run(&request, &*engine, &detector, &task);
                drop(permit);
                let _ = send.send(result);
            })
            .map_err(|_| Error::WorkerUnavailable)?;
        Ok(Job { receive, control })
    }
}

struct Permit(Arc<Mutex<Option<Arc<Control>>>>);

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.lock().unwrap().take();
    }
}

fn run(
    request: &Request,
    engine: &dyn OcrEngine,
    detector: &SensitiveDetector,
    control: &Control,
) -> Result<Recognition, Error> {
    run_stages(
        control,
        || {
            let mut text =
                engine.recognize(&request.image, request.language.as_deref(), control)?;
            text.clip_to_image(&request.image, control)?;
            Ok(text)
        },
        || codes::decode(&request.image, control),
        |text| detector.detect_with(text, || control.check()),
    )
}

fn run_stages(
    control: &Control,
    ocr: impl FnOnce() -> Result<Text, Error>,
    decode: impl FnOnce() -> Result<Vec<Code>, Error>,
    detect: impl FnOnce(&Text) -> Result<SensitiveReport, SensitiveError>,
) -> Result<Recognition, Error> {
    control.check()?;
    let text = catch_panic(ocr).unwrap_or(Err(Error::OcrPanicked));
    control.check()?;
    let codes = catch_panic(decode).unwrap_or(Err(Error::DecoderPanicked));
    control.check()?;
    let sensitive = match &text {
        Ok(text) => catch_panic(|| detect(text)).unwrap_or(Err(SensitiveError::Panicked)),
        Err(_) => Err(SensitiveError::OcrUnavailable),
    };
    control.check()?;
    Ok(Recognition {
        text,
        codes,
        sensitive,
    })
}

/// Dropping a job requests cancellation. The worker releases its slot after it
/// returns from the engine or decoder. It cannot publish stale UI results.
pub struct Job {
    receive: Receiver<Result<Recognition, Error>>,
    control: Arc<Control>,
}

impl Job {
    pub fn cancel(&self) {
        self.control.cancelled.get_or_init(Instant::now);
    }

    /// Nonblocking, single-consumer result retrieval. Discard the handle once
    /// this returns a value.
    pub fn poll(&self) -> Option<Result<Recognition, Error>> {
        if self.control.cancelled.get().is_some() {
            return Some(Err(Error::Cancelled));
        }
        match self.receive.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Disconnected) => Some(Err(Error::WorkerUnavailable)),
            Err(TryRecvError::Empty) => self.control.check().err().map(Err),
        }
    }

    /// Blocking retrieval for callers that already own a background thread.
    pub fn wait(self) -> Result<Recognition, Error> {
        loop {
            if let Some(result) = self.poll() {
                return result;
            }
            let remaining = self
                .control
                .deadline
                .saturating_duration_since(Instant::now());
            match self.receive.recv_timeout(remaining.min(POLL_INTERVAL)) {
                Ok(result) => return result,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(Error::WorkerUnavailable),
            }
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Direction, Rect, TextLine, Word};

    struct FixtureOcr;

    impl OcrEngine for FixtureOcr {
        fn recognize(&self, _: &GrayImage, _: Option<&str>, _: &Control) -> Result<Text, Error> {
            let value = "a@example.test";
            Ok(Text::new(
                None,
                Direction::LeftToRight,
                vec![
                    TextLine::new(
                        value.into(),
                        vec![Word {
                            text: value.into(),
                            bounds: Rect {
                                left: 1.,
                                top: 1.,
                                right: 30.,
                                bottom: 7.,
                            },
                        }],
                    )
                    .unwrap(),
                ],
            ))
        }
    }

    struct PanickingOcr;

    impl OcrEngine for PanickingOcr {
        fn recognize(&self, _: &GrayImage, _: Option<&str>, _: &Control) -> Result<Text, Error> {
            panic!("injected OCR failure");
        }
    }

    #[test]
    fn boxes_from_replaceable_ocr_are_clipped_and_incomplete_matches_are_reported() {
        use crate::{IncompleteGeometry, SensitiveKind};

        struct EdgeOcr(Rect);
        const EMAIL: &str = "a@example.test";
        const IP: &str = "192.0.2.1";
        const IP_BOUNDS: Rect = Rect {
            left: 1.,
            top: 24.,
            right: 30.,
            bottom: 31.,
        };
        impl OcrEngine for EdgeOcr {
            fn recognize(
                &self,
                _: &GrayImage,
                _: Option<&str>,
                _: &Control,
            ) -> Result<Text, Error> {
                let line = TextLine::new(
                    format!("{EMAIL} {IP}"),
                    vec![
                        Word {
                            text: EMAIL.into(),
                            bounds: self.0,
                        },
                        Word {
                            text: IP.into(),
                            bounds: IP_BOUNDS,
                        },
                    ],
                )
                .unwrap();
                Ok(Text::new(None, Direction::LeftToRight, vec![line]))
            }
        }

        let rect = |left, top, right, bottom| Rect {
            left,
            top,
            right,
            bottom,
        };
        for (supplied, clipped) in [
            (rect(35., 1., 50., 8.), rect(32., 1., 32., 8.)),
            (rect(-8., 1., -1., 8.), rect(0., 1., 0., 8.)),
            (rect(-1., 1., 20., 8.), rect(0., 1., 20., 8.)),
            (rect(12., 1., 33., 8.), rect(12., 1., 32., 8.)),
            (rect(12., -2., 20., 8.), rect(12., 0., 20., 8.)),
            (rect(12., 29., 20., 36.), rect(12., 29., 20., 32.)),
        ] {
            let result = Recognizer::new(EdgeOcr(supplied), SensitiveDetector::default())
                .start(request(Duration::from_secs(3)))
                .unwrap()
                .wait()
                .unwrap();
            let text = result.text.unwrap();
            assert_eq!(text.copy_all(), format!("{EMAIL} {IP}"));
            assert_eq!(text.lines()[0].words()[0].bounds, clipped);
            let report = result.sensitive.unwrap();
            assert!(!report.is_complete(), "{supplied:?}");
            assert_eq!(
                report.incomplete_geometry,
                [IncompleteGeometry {
                    kind: SensitiveKind::Email,
                    line: 0,
                    range: 0..EMAIL.len(),
                }]
            );
            assert_eq!(report.regions.len(), 1);
            assert_eq!(report.regions[0].kind, SensitiveKind::Ipv4);
            assert_eq!(report.regions[0].bounds, IP_BOUNDS);
        }
        let result = Recognizer::new(
            EdgeOcr(rect(0., 0., 32., 12.)),
            SensitiveDetector::default(),
        )
        .start(request(Duration::from_secs(3)))
        .unwrap()
        .wait()
        .unwrap();
        let report = result.sensitive.unwrap();
        assert!(report.is_complete());
        assert_eq!(report.regions.len(), 2);

        let width = (1u32 << 24) + 3;
        let rounded_up = width as f32;
        let engine = Recognizer::new(
            EdgeOcr(rect(rounded_up - 10., 0., rounded_up, 1.)),
            SensitiveDetector::default(),
        );
        let mut strip = request(Duration::from_secs(3));
        strip.image = GrayImage::new(width, 1, vec![255; width as usize]).unwrap();
        let result = engine.start(strip).unwrap().wait().unwrap();
        let word = &result.text.as_ref().unwrap().lines()[0].words()[0];
        assert_eq!(word.bounds.right, rounded_up.next_down());
        assert_eq!(
            result.sensitive.unwrap().incomplete_geometry[0].kind,
            SensitiveKind::Email
        );
    }

    #[test]
    fn overwide_strips_return_a_decoder_error_and_keep_text_and_redaction() {
        let engine = Recognizer::new(FixtureOcr, SensitiveDetector::default());
        let mut job_request = request(Duration::from_secs(3));
        let width = u32::from(u16::MAX) + 9;
        job_request.image = GrayImage::new(width, 32, vec![255; width as usize * 32]).unwrap();
        let result = engine.start(job_request).unwrap().wait().unwrap();
        assert!(matches!(result.codes, Err(Error::CodeImageTooLarge(_))));
        assert!(result.text.is_ok());
        let sensitive = result.sensitive.unwrap();
        assert!(sensitive.is_complete());
        assert_eq!(sensitive.regions.len(), 1);
    }

    #[test]
    fn panicking_ocr_engine_does_not_discard_a_real_decoded_qr_code() {
        use rxing::{BarcodeFormat, MultiFormatWriter, Writer};
        let bits = MultiFormatWriter
            .encode("panics are isolated", &BarcodeFormat::QR_CODE, 160, 160)
            .unwrap();
        let pixels: Vec<_> = (0..bits.height())
            .flat_map(|y| {
                let image = &bits;
                (0..bits.width()).map(move |x| if image.get(x, y) { 0 } else { 255 })
            })
            .collect();
        let job = Recognizer::new(PanickingOcr, SensitiveDetector::default())
            .start(Request {
                image: GrayImage::new(bits.width(), bits.height(), pixels).unwrap(),
                language: None,
                timeout: Duration::from_secs(5),
            })
            .unwrap();
        let result = job.wait().unwrap();
        assert!(matches!(result.text, Err(Error::OcrPanicked)));
        assert!(matches!(
            result.sensitive,
            Err(SensitiveError::OcrUnavailable)
        ));
        assert_eq!(result.codes.unwrap()[0].text, "panics are isolated");
    }

    #[test]
    fn decoder_and_detection_unwinds_preserve_other_stage_outputs() {
        let control = Control {
            cancelled: OnceLock::new(),
            deadline: Instant::now() + Duration::from_secs(5),
        };
        let image = request(Duration::from_secs(2)).image;
        let ocr = || FixtureOcr.recognize(&image, None, &control);
        let detector = SensitiveDetector::default();
        let result = run_stages(
            &control,
            ocr,
            || panic!("injected decoder failure"),
            |text| detector.detect(text),
        )
        .unwrap();
        assert!(result.text.is_ok());
        assert!(matches!(result.codes, Err(Error::DecoderPanicked)));
        assert_eq!(result.sensitive.unwrap().regions.len(), 1);
        let result = run_stages(
            &control,
            ocr,
            || Ok(Vec::new()),
            |_| panic!("injected detection failure"),
        )
        .unwrap();
        assert!(result.text.is_ok());
        assert!(result.codes.is_ok());
        assert!(matches!(result.sensitive, Err(SensitiveError::Panicked)));
    }

    struct Blocking {
        started: mpsc::Sender<std::thread::ThreadId>,
        release: Mutex<Receiver<()>>,
    }

    impl OcrEngine for Blocking {
        fn recognize(
            &self,
            _: &GrayImage,
            _: Option<&str>,
            control: &Control,
        ) -> Result<Text, Error> {
            self.started.send(std::thread::current().id()).unwrap();
            self.release.lock().unwrap().recv().unwrap();
            control.check()?;
            Err(Error::NoOcrLanguage)
        }
    }

    fn request(timeout: Duration) -> Request {
        Request {
            image: GrayImage::new(32, 32, vec![255; 1024]).unwrap(),
            language: None,
            timeout,
        }
    }

    fn blocking() -> (
        Recognizer,
        Receiver<std::thread::ThreadId>,
        mpsc::Sender<()>,
    ) {
        let (started, running) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let engine = Blocking {
            started,
            release: Mutex::new(gate),
        };
        (
            Recognizer::new(engine, SensitiveDetector::default()),
            running,
            release,
        )
    }

    #[test]
    fn timeout_is_observable_even_when_the_engine_is_blocked() {
        let (recognizer, running, release) = blocking();
        let job = recognizer
            .start(request(Duration::from_millis(150)))
            .unwrap();
        assert_ne!(
            running.recv_timeout(Duration::from_secs(2)).unwrap(),
            std::thread::current().id()
        );
        let busy = recognizer.start(request(Duration::from_secs(2)));
        let result = job.wait();
        release.send(()).unwrap();
        assert!(matches!(result, Err(Error::TimedOut)));
        assert!(matches!(busy, Err(Error::Busy)));
        assert!(matches!(
            recognizer.start(request(Duration::ZERO)),
            Err(Error::TimedOut)
        ));
    }

    #[test]
    fn an_unresponsive_engine_exposes_a_stalled_state_and_rejects_retries() {
        let (recognizer, running, release) = blocking();
        let job = recognizer.start(request(Duration::from_secs(10))).unwrap();
        running.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(recognizer.state(), WorkerState::Busy);
        job.cancel();
        assert!(matches!(job.poll(), Some(Err(Error::Cancelled))));

        let limit = Instant::now() + Duration::from_secs(2);
        while recognizer.state() == WorkerState::Busy && Instant::now() < limit {
            std::thread::sleep(POLL_INTERVAL);
        }
        assert_eq!(recognizer.state(), WorkerState::Stalled);
        for _ in 0..3 {
            assert!(matches!(
                recognizer.start(request(Duration::from_secs(1))),
                Err(Error::Stalled)
            ));
        }
        assert!(running.try_recv().is_err());
        release.send(()).unwrap();
    }

    #[test]
    fn cancelled_result_is_discarded_and_worker_slot_can_be_reused() {
        let (recognizer, running, release) = blocking();
        let job = recognizer.start(request(Duration::from_secs(3))).unwrap();
        running.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(job.poll().is_none());
        job.cancel();
        assert!(matches!(job.poll(), Some(Err(Error::Cancelled))));
        release.send(()).unwrap();
        let limit = Instant::now() + Duration::from_secs(2);
        let next = loop {
            match recognizer.start(request(Duration::from_secs(3))) {
                Err(Error::Busy) if Instant::now() < limit => std::thread::yield_now(),
                other => break other.unwrap(),
            }
        };
        running.recv_timeout(Duration::from_secs(2)).unwrap();
        release.send(()).unwrap();
        let result = next.wait().unwrap();
        assert!(matches!(result.text, Err(Error::NoOcrLanguage)));
        assert!(result.codes.unwrap().is_empty());
        assert!(matches!(
            result.sensitive,
            Err(SensitiveError::OcrUnavailable)
        ));
    }
}
