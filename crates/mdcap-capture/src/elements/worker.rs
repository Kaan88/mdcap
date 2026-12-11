use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError},
    },
    thread::{self, Thread},
    time::{Duration, Instant},
};

use super::{
    Element, ElementBatch, ElementFreeze, ElementIndex, Withdrawal,
    geometry::{FreezeGeometry, WindowCheck, WindowTarget},
    next_freeze, uia,
    verify::Verification,
};
use crate::{BackgroundThread, FrozenPixels, Wake};

const MAX_PIECES_PER_WINDOW: usize = 1024;
const MAX_PIECES_PER_SCAN: usize = 8192;

// A stuck RPC can outlive its scan. Keep its permit until the worker actually returns.
static PROVIDERS: WorkerSlots = WorkerSlots::new(4);
// One scan prepares and runs at a time. A second start is refused, not queued.
static SCANS: WorkerSlots = WorkerSlots::new(1);

/// Work limits for one frozen screenshot.
#[derive(Clone, Copy, Debug)]
pub struct ScanLimits {
    /// Deadline for reading the display colour state and building the freeze geometry.
    pub prepare: Duration,
    /// Deadline for a window, including native checks, UIA and pixel verification.
    pub per_window: Duration,
    /// Deadline for all windows, measured from the end of preparation.
    pub overall: Duration,
    /// Maximum control-view depth, with direct children at depth one.
    pub max_depth: usize,
    /// Maximum number of nodes visited per window, including invisible nodes.
    pub max_nodes_per_window: usize,
}

impl Default for ScanLimits {
    fn default() -> Self {
        Self {
            prepare: Duration::from_millis(250),
            per_window: Duration::from_millis(100),
            overall: Duration::from_millis(450),
            max_depth: 16,
            max_nodes_per_window: 256,
        }
    }
}

impl ScanLimits {
    /// Prepares the visible edges and compares window frames, but asks no program for
    /// its controls.
    pub fn edges_only() -> Self {
        Self {
            max_nodes_per_window: 0,
            ..Self::default()
        }
    }

    fn bounded(self) -> Self {
        Self {
            prepare: self.prepare.min(Duration::from_secs(1)),
            per_window: self.per_window.min(Duration::from_secs(2)),
            overall: self.overall.min(Duration::from_secs(5)),
            max_depth: self.max_depth.min(32),
            max_nodes_per_window: self.max_nodes_per_window.min(1024),
        }
    }
}

/// What a scan reports, in order. Each one arrives with a wake, and one more wake follows
/// the end of the scan.
pub enum ScanEvent {
    /// Preparation finished. The index starts with visible window edges and no controls.
    Ready(ElementIndex),
    /// The verified controls of one window.
    Elements(ElementBatch),
    /// A window of the freeze has moved, changed size, been hidden or gone.
    Withdrawn(Withdrawal),
}

/// What one walked window came to.
pub(super) enum Outcome {
    Elements(Vec<Element>),
    /// No controls can be offered. The window itself is as the freeze recorded it.
    Nothing,
    /// The window is no longer where the freeze recorded it.
    Moved,
}

/// The desktop side of a scan, so the scheduling can be tested without one.
pub(super) trait Work: Send + Sync + 'static {
    fn prepare(&self, keep_going: &dyn Fn() -> bool) -> Option<FreezeGeometry>;
    fn moved(&self, check: &WindowCheck) -> bool;
    fn query(&self, geometry: &FreezeGeometry, target: &WindowTarget, attempt: &Attempt)
    -> Outcome;
}

struct Desktop {
    freeze: ElementFreeze,
    verification: Verification,
}

impl Work for Desktop {
    fn prepare(&self, keep_going: &dyn Fn() -> bool) -> Option<FreezeGeometry> {
        // Without an answer no display counts as SDR, and only window edges are prepared.
        let sdr = crate::warm::Warm::sdr_outputs(keep_going).unwrap_or_default();
        FreezeGeometry::new(
            next_freeze(),
            self.freeze.windows.clone(),
            &self.freeze.stacking,
            &self.freeze.displays,
            &sdr,
            keep_going,
        )
    }

    fn moved(&self, check: &WindowCheck) -> bool {
        uia::window_state(check.identity, check.frame) == uia::State::Moved
    }

    fn query(
        &self,
        geometry: &FreezeGeometry,
        target: &WindowTarget,
        attempt: &Attempt,
    ) -> Outcome {
        uia::query(
            target,
            attempt,
            &self.verification,
            geometry.bounds,
            self.freeze.fixture,
        )
    }
}

/// The scan for the first freeze. Dropping it cancels preparation and outstanding work
/// without joining threads.
pub struct ElementScan {
    results: Receiver<ScanEvent>,
    canceled: Arc<AtomicBool>,
    watchdog: Thread,
}

impl ElementScan {
    #[cfg(feature = "test-hooks")]
    pub(super) fn test_stream() -> (Self, Sender<ScanEvent>, Arc<AtomicBool>) {
        let (send, results) = mpsc::channel();
        let canceled = Arc::new(AtomicBool::new(false));
        (
            Self {
                results,
                canceled: Arc::clone(&canceled),
                watchdog: thread::current(),
            },
            send,
            canceled,
        )
    }

    /// Starts the background work for the first freeze: preparation, then one look at
    /// every window frame, then the controls of the eligible windows, front to back.
    ///
    /// Call it only while the overlay is open and after its first presentation. Pass the
    /// overlay's wake sender to be woken for each event and at the end. Fails when
    /// another scan is still running.
    pub fn start(
        freeze: ElementFreeze,
        limits: ScanLimits,
        wake: Option<Wake>,
    ) -> io::Result<Self> {
        let verification = Verification::new(freeze.clock, &freeze.pixels, freeze.displays.clone());
        let pixels = freeze.pixels.clone();
        Self::spawn(
            limits,
            wake,
            (&SCANS, &PROVIDERS),
            Some(pixels),
            Desktop {
                freeze,
                verification,
            },
        )
    }

    /// Reads the next event without waiting. Disconnected means the scan is complete.
    pub fn try_recv(&self) -> Result<ScanEvent, TryRecvError> {
        self.results.try_recv()
    }

    /// Waits for the next event. For callers that replay a script and want the edges in
    /// place before its first event; the interface never waits.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<ScanEvent, RecvTimeoutError> {
        self.results.recv_timeout(timeout)
    }

    /// Cancels the scan and discards unconsumed events.
    pub fn cancel(self) {
        // Drop signals the watchdog before releasing the receiver.
    }

    fn spawn(
        limits: ScanLimits,
        wake: Option<Wake>,
        (scans, providers): (&'static WorkerSlots, &'static WorkerSlots),
        pixels: Option<FrozenPixels>,
        work: impl Work,
    ) -> io::Result<Self> {
        let permit = scans
            .acquire()
            .ok_or_else(|| io::Error::other("An element scan is still running"))?;
        let limits = limits.bounded();
        let (send, results) = mpsc::channel();
        let canceled = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&canceled);
        let watchdog = thread::Builder::new()
            .name("mdcap-element-watchdog".into())
            .spawn(move || {
                let _permit = permit;
                let _background = BackgroundThread::enter();
                // A stalled UIA worker holds only a weak reference until it can compare pixels.
                let _pixels = pixels;
                let scan = Watchdog {
                    limits,
                    canceled: stop,
                    slots: providers,
                    work: Arc::new(work),
                    wake,
                };
                scan.run(&send);
                drop(send);
                if let Some(wake) = wake {
                    wake.post();
                }
            })?;
        Ok(Self {
            results,
            canceled,
            watchdog: watchdog.thread().clone(),
        })
    }
}

impl Drop for ElementScan {
    fn drop(&mut self) {
        self.canceled.store(true, Ordering::Release);
        self.watchdog.unpark();
    }
}

struct Watchdog<W> {
    limits: ScanLimits,
    canceled: Arc<AtomicBool>,
    slots: &'static WorkerSlots,
    work: Arc<W>,
    wake: Option<Wake>,
}

impl<W: Work> Watchdog<W> {
    fn publish(&self, send: &Sender<ScanEvent>, event: ScanEvent) -> bool {
        let sent = send.send(event).is_ok();
        if sent && let Some(wake) = self.wake {
            wake.post();
        }
        sent
    }

    fn run(&self, send: &Sender<ScanEvent>) {
        let canceled = || self.canceled.load(Ordering::Acquire);
        let prepared_by = Instant::now() + self.limits.prepare;
        let Some(geometry) = self
            .work
            .prepare(&|| !canceled() && Instant::now() < prepared_by)
        else {
            return;
        };
        let geometry = Arc::new(geometry);
        if canceled()
            || !self.publish(
                send,
                ScanEvent::Ready(ElementIndex::new(Arc::clone(&geometry))),
            )
        {
            return;
        }
        let finish_by = Instant::now() + self.limits.overall;
        let gone = |index, identity| {
            ScanEvent::Withdrawn(Withdrawal {
                freeze: geometry.id,
                window_index: index,
                window_identity: identity,
            })
        };
        let mut moved = Vec::new();
        for check in &geometry.checks {
            if canceled() || Instant::now() >= finish_by {
                return;
            }
            if self.work.moved(check) {
                moved.push(check.index);
                if !self.publish(send, gone(check.index, check.identity)) {
                    return;
                }
            }
        }
        let mut remaining = MAX_PIECES_PER_SCAN;
        let mut provider = None;
        for target in &geometry.targets {
            if canceled()
                || Instant::now() >= finish_by
                || remaining == 0
                || self.limits.max_depth == 0
                || self.limits.max_nodes_per_window == 0
            {
                break;
            }
            if moved.contains(&target.index) {
                continue;
            }
            let deadline = finish_by.min(Instant::now() + self.limits.per_window);
            let keep_going = || !canceled() && Instant::now() < deadline;
            if provider.is_none() {
                provider = self.provider(&geometry);
            }
            let Some(active) = &provider else {
                // All provider threads are still busy. Keep the remaining windows as fallbacks.
                break;
            };
            let attempt = Attempt {
                deadline,
                canceled: Arc::clone(&self.canceled),
                limits: self.limits,
                piece_limit: remaining.min(MAX_PIECES_PER_WINDOW),
            };
            let outcome = active.ask(target.clone(), &attempt);
            if outcome.is_none() {
                // Stalled in another program, or gone. Leave it behind with its slot; the
                // next window gets a fresh thread.
                provider = None;
            }
            let event = match outcome {
                Some(Outcome::Elements(elements)) if !elements.is_empty() && keep_going() => {
                    remaining -= elements.len();
                    ScanEvent::Elements(ElementBatch {
                        freeze: geometry.id,
                        window_index: target.index,
                        window_identity: target.identity,
                        elements,
                    })
                }
                // A move is reported even when the deadline passed while it was found.
                Some(Outcome::Moved) if !canceled() => gone(target.index, target.identity),
                _ => continue,
            };
            if !self.publish(send, event) {
                break;
            }
        }
    }

    /// Starts a thread that walks one window after another, so that COM and the UI
    /// Automation client are set up once for the scan. `None` when no slot is free.
    fn provider(&self, geometry: &Arc<FreezeGeometry>) -> Option<Provider> {
        let permit = self.slots.acquire()?;
        let (jobs, queue) = mpsc::channel::<(WindowTarget, Attempt)>();
        let (send, results) = mpsc::sync_channel(1);
        let watchdog = thread::current();
        let work = Arc::clone(&self.work);
        let geometry = Arc::clone(geometry);
        thread::Builder::new()
            .name("mdcap-element-uia".into())
            .spawn(move || {
                // Held until this thread returns, however long another program keeps it.
                let _permit = permit;
                let _background = BackgroundThread::enter();
                while let Ok((target, attempt)) = queue.recv() {
                    let outcome = work.query(&geometry, &target, &attempt);
                    if send.send(outcome).is_err() {
                        break;
                    }
                    watchdog.unpark();
                }
            })
            .ok()?;
        Some(Provider { jobs, results })
    }
}

struct Provider {
    jobs: Sender<(WindowTarget, Attempt)>,
    results: Receiver<Outcome>,
}

impl Provider {
    /// Walks one window. `None` when the answer did not come by the attempt's deadline.
    fn ask(&self, target: WindowTarget, attempt: &Attempt) -> Option<Outcome> {
        self.jobs.send((target, attempt.clone())).ok()?;
        while let Some(wait) = attempt.time_left() {
            match self.results.try_recv() {
                Ok(outcome) => return Some(outcome),
                Err(TryRecvError::Disconnected) => break,
                Err(TryRecvError::Empty) => thread::park_timeout(wait),
            }
        }
        None
    }
}

#[derive(Clone)]
pub(super) struct Attempt {
    deadline: Instant,
    canceled: Arc<AtomicBool>,
    pub limits: ScanLimits,
    pub piece_limit: usize,
}

impl Attempt {
    pub fn time_left(&self) -> Option<Duration> {
        if self.canceled.load(Ordering::Acquire) {
            return None;
        }
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
    }
}

pub(super) struct WorkerSlots {
    active: AtomicUsize,
    max: usize,
}

impl WorkerSlots {
    const fn new(max: usize) -> Self {
        Self {
            active: AtomicUsize::new(0),
            max,
        }
    }

    fn acquire(&'static self) -> Option<WorkerPermit> {
        self.active
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < self.max).then_some(n + 1)
            })
            .ok()?;
        Some(WorkerPermit(self))
    }
}

struct WorkerPermit(&'static WorkerSlots);

impl Drop for WorkerPermit {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use mdcap_model::geom::Rect;
    use std::sync::Mutex;

    use super::*;
    use crate::elements::{
        FreezeId,
        geometry::{
            append_pieces,
            tests::{plain, stacking, window},
        },
    };

    const WAIT: Duration = Duration::from_secs(3);
    const DISPLAY: Rect = Rect::new(-100, 0, 200, 80);

    struct Fake<P, Q> {
        prepare: P,
        moved: Vec<usize>,
        query: Q,
    }

    impl<P, Q> Work for Fake<P, Q>
    where
        P: Fn(&dyn Fn() -> bool) -> bool + Send + Sync + 'static,
        Q: Fn(&WindowTarget, &Attempt) -> Outcome + Send + Sync + 'static,
    {
        fn prepare(&self, keep_going: &dyn Fn() -> bool) -> Option<FreezeGeometry> {
            if !(self.prepare)(keep_going) {
                return None;
            }
            let windows: Vec<_> = [Rect::new(-100, 0, 100, 80), Rect::new(0, 0, 100, 80)]
                .into_iter()
                .enumerate()
                .map(|(id, rect)| window(id, rect))
                .collect();
            let visual = windows.iter().map(plain).collect();
            FreezeGeometry::new(
                FreezeId(1),
                windows,
                &stacking(visual),
                &[DISPLAY],
                &[DISPLAY],
                keep_going,
            )
        }

        fn moved(&self, check: &WindowCheck) -> bool {
            self.moved.contains(&check.index)
        }

        fn query(&self, _: &FreezeGeometry, target: &WindowTarget, attempt: &Attempt) -> Outcome {
            (self.query)(target, attempt)
        }
    }

    fn fake_scan(
        slots: (&'static WorkerSlots, &'static WorkerSlots),
        limits: ScanLimits,
        query: impl Fn(&WindowTarget, &Attempt) -> Outcome + Send + Sync + 'static,
    ) -> ElementScan {
        let work = Fake {
            prepare: |_: &dyn Fn() -> bool| true,
            moved: Vec::new(),
            query,
        };
        let scan = ElementScan::spawn(limits, None, slots, None, work).unwrap();
        assert!(matches!(scan.recv_timeout(WAIT), Ok(ScanEvent::Ready(_))));
        scan
    }

    fn fake_elements(rect: Rect, visible: &[Rect], attempt: &Attempt) -> Outcome {
        let mut elements = Vec::new();
        append_pieces(&mut elements, rect, 1, visible, attempt.piece_limit);
        Outcome::Elements(elements)
    }

    fn batch(scan: &ElementScan) -> ElementBatch {
        match scan.recv_timeout(WAIT) {
            Ok(ScanEvent::Elements(batch)) => batch,
            _ => panic!("expected a batch"),
        }
    }

    fn ended(scan: &ElementScan, within: Duration) -> bool {
        matches!(
            scan.recv_timeout(within),
            Err(RecvTimeoutError::Disconnected)
        )
    }

    #[test]
    fn a_timed_out_window_loses_its_partial_results_and_the_next_window_can_finish() {
        static SCANS: WorkerSlots = WorkerSlots::new(1);
        static SLOTS: WorkerSlots = WorkerSlots::new(2);
        let (release, blocked) = mpsc::channel();
        let blocked = Mutex::new(blocked);
        let (entered, started) = mpsc::channel();
        let scan = fake_scan(
            (&SCANS, &SLOTS),
            ScanLimits {
                // This also covers scheduling the second background thread on a busy runner.
                per_window: Duration::from_secs(1),
                overall: WAIT,
                ..Default::default()
            },
            move |window, attempt| {
                let elements = fake_elements(window.frame, &window.visible, attempt);
                if window.identity.0 == 0 {
                    entered.send(attempt.clone()).unwrap();
                    let _ = blocked.lock().unwrap().recv();
                }
                elements
            },
        );
        let first = started.recv_timeout(WAIT).unwrap();
        let batch = batch(&scan);
        assert_eq!(batch.window_index(), 1);
        assert_eq!(batch.elements().len(), 1);
        assert!(first.time_left().is_none());
        release.send(()).unwrap();
        assert!(ended(&scan, WAIT));
    }

    #[test]
    fn overall_deadline_can_end_a_window_early() {
        static SCANS: WorkerSlots = WorkerSlots::new(1);
        static SLOTS: WorkerSlots = WorkerSlots::new(2);
        let (release, blocked) = mpsc::channel::<()>();
        let blocked = Mutex::new(blocked);
        let (entered, started) = mpsc::channel();
        let scan = fake_scan(
            (&SCANS, &SLOTS),
            ScanLimits {
                per_window: Duration::from_secs(2),
                overall: Duration::from_millis(600),
                ..Default::default()
            },
            move |window, attempt| {
                entered.send((window.identity.0, attempt.clone())).unwrap();
                let _ = blocked.lock().unwrap().recv();
                Outcome::Nothing
            },
        );
        let (id, first) = started.recv_timeout(WAIT).unwrap();
        assert_eq!(id, 0);
        assert!(ended(&scan, Duration::from_millis(1500)));
        assert!(first.time_left().is_none());
        assert!(started.try_recv().is_err());
        release.send(()).unwrap();
    }

    #[test]
    fn cancel_stops_publication_and_stuck_workers_keep_their_permits() {
        static SCANS: WorkerSlots = WorkerSlots::new(2);
        static SLOTS: WorkerSlots = WorkerSlots::new(1);
        let (release, blocked) = mpsc::channel();
        let blocked = Mutex::new(blocked);
        let (entered, started) = mpsc::channel();
        let (returned, returned_notice) = mpsc::channel();
        let limits = ScanLimits {
            per_window: Duration::from_secs(2),
            overall: WAIT,
            ..Default::default()
        };
        let scan = fake_scan((&SCANS, &SLOTS), limits, move |window, attempt| {
            entered.send(attempt.clone()).unwrap();
            let _ = blocked.lock().unwrap().recv();
            returned.send(attempt.time_left().is_none()).unwrap();
            fake_elements(window.frame, &window.visible, attempt)
        });
        let first = started.recv_timeout(WAIT).unwrap();
        scan.cancel();
        assert!(first.canceled.load(Ordering::Acquire));

        let other = fake_scan((&SCANS, &SLOTS), limits, |window, attempt| {
            fake_elements(window.frame, &window.visible, attempt)
        });
        assert!(ended(&other, WAIT));
        release.send(()).unwrap();
        assert!(returned_notice.recv_timeout(WAIT).unwrap());
    }

    #[test]
    fn a_batch_is_available_while_another_window_is_still_spending_its_budget() {
        static SCANS: WorkerSlots = WorkerSlots::new(1);
        static SLOTS: WorkerSlots = WorkerSlots::new(2);
        let (release, blocked) = mpsc::channel();
        let blocked = Mutex::new(blocked);
        let limits = ScanLimits {
            per_window: Duration::from_secs(2),
            overall: WAIT,
            ..Default::default()
        };
        let scan = fake_scan((&SCANS, &SLOTS), limits, move |window, attempt| {
            if window.identity.0 == 1 {
                let _ = blocked.lock().unwrap().recv();
            }
            fake_elements(window.frame, &window.visible, attempt)
        });
        assert_eq!(batch(&scan).window_index(), 0);
        assert!(matches!(scan.try_recv(), Err(TryRecvError::Empty)));
        release.send(()).unwrap();
        assert_eq!(batch(&scan).window_index(), 1);
    }

    #[test]
    fn cancelling_reaches_preparation_and_only_one_scan_prepares_at_a_time() {
        static SCANS: WorkerSlots = WorkerSlots::new(1);
        static SLOTS: WorkerSlots = WorkerSlots::new(2);
        let (entered, started) = mpsc::channel();
        let (left, finished) = mpsc::channel();
        let preparing = move |keep_going: &dyn Fn() -> bool| {
            entered.send(()).unwrap();
            // Stands for the enumeration and geometry loops, which ask before each step.
            while keep_going() {
                thread::sleep(Duration::from_millis(1));
            }
            left.send(Instant::now()).unwrap();
            false
        };
        let limits = ScanLimits {
            prepare: Duration::from_secs(1),
            ..Default::default()
        };
        let work = |prepare| Fake {
            prepare,
            moved: Vec::new(),
            query: |_: &WindowTarget, _: &Attempt| -> Outcome {
                panic!("nothing may be walked without a prepared freeze")
            },
        };
        let slots = (&SCANS, &SLOTS);
        let scan = ElementScan::spawn(limits, None, slots, None, work(preparing.clone())).unwrap();
        started.recv_timeout(WAIT).unwrap();
        // A second scan is refused while the first is still preparing.
        assert!(ElementScan::spawn(limits, None, slots, None, work(preparing.clone())).is_err());
        assert!(started.try_recv().is_err());
        let canceled = Instant::now();
        scan.cancel();
        let stopped = finished.recv_timeout(WAIT).unwrap();
        assert!(stopped.duration_since(canceled) < Duration::from_millis(500));

        // Left alone, preparation gives up at its own deadline and publishes nothing.
        let retry = loop {
            match ElementScan::spawn(limits, None, slots, None, work(preparing.clone())) {
                Ok(scan) => break scan,
                Err(_) => thread::sleep(Duration::from_millis(1)),
            }
        };
        let begun = Instant::now();
        assert!(ended(&retry, WAIT));
        let took = begun.elapsed();
        assert!(
            took >= Duration::from_millis(900) && took < Duration::from_secs(2),
            "{took:?}"
        );
    }

    #[test]
    fn a_moved_window_is_withdrawn_and_never_walked() {
        static SCANS: WorkerSlots = WorkerSlots::new(1);
        static SLOTS: WorkerSlots = WorkerSlots::new(2);
        let work = Fake {
            prepare: |_: &dyn Fn() -> bool| true,
            moved: vec![0],
            query: |window: &WindowTarget, attempt: &Attempt| {
                assert_eq!(window.index, 1);
                if attempt.limits.max_depth == 16 {
                    Outcome::Moved
                } else {
                    Outcome::Nothing
                }
            },
        };
        let scan =
            ElementScan::spawn(ScanLimits::default(), None, (&SCANS, &SLOTS), None, work).unwrap();
        let Ok(ScanEvent::Ready(mut index)) = scan.recv_timeout(WAIT) else {
            panic!("expected the index first");
        };
        // The frame comparison withdraws window 0. The walk then finds window 1 moved.
        for expected in [0, 1] {
            let Ok(ScanEvent::Withdrawn(gone)) = scan.recv_timeout(WAIT) else {
                panic!("expected a withdrawal");
            };
            assert!(index.window_available(expected));
            assert!(index.withdraw(gone));
            assert!(!index.window_available(expected));
        }
        assert!(ended(&scan, WAIT));
    }

    #[test]
    fn edges_only_prepares_and_compares_frames_without_walking() {
        static SCANS: WorkerSlots = WorkerSlots::new(1);
        static SLOTS: WorkerSlots = WorkerSlots::new(2);
        let work = Fake {
            prepare: |_: &dyn Fn() -> bool| true,
            moved: vec![1],
            query: |_: &WindowTarget, _: &Attempt| -> Outcome { panic!("walked") },
        };
        let scan = ElementScan::spawn(ScanLimits::edges_only(), None, (&SCANS, &SLOTS), None, work)
            .unwrap();
        assert!(matches!(scan.recv_timeout(WAIT), Ok(ScanEvent::Ready(_))));
        assert!(matches!(
            scan.recv_timeout(WAIT),
            Ok(ScanEvent::Withdrawn(_))
        ));
        assert!(ended(&scan, WAIT));
    }
}
