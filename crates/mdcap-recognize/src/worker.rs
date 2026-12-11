use std::{
    sync::{
        Arc, Mutex, OnceLock,
        mpsc::{self, Receiver, RecvTimeoutError, TryRecvError},
    },
    time::{Duration, Instant},
};

use crate::{
    Code, Error, GrayImage, OcrEngine, SensitiveDetector, SensitiveError, SensitiveReport, Text,
    codes,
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
    pub codes: Vec<Code>,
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
    control.check()?;
    let text = engine.recognize(&request.image, request.language.as_deref(), control);
    control.check()?;
    let codes = codes::decode(&request.image, control)?;
    let sensitive = match &text {
        Ok(text) => detector.detect_with(text, || control.check()),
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
        assert!(result.codes.is_empty());
        assert!(matches!(
            result.sensitive,
            Err(SensitiveError::OcrUnavailable)
        ));
    }
}
