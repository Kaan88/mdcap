use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, Sender, TryRecvError},
    },
    thread::{self, Thread},
    time::{Duration, Instant},
};

use mdcap_model::geom::Rect;

use super::{Element, ElementBatch, geometry::visible_region, uia};
use crate::{BackgroundThread, Metadata, Wake, Window};

const MAX_WINDOWS: usize = 128;
const MAX_DISPLAYS: usize = 64;
const MAX_PIECES_PER_WINDOW: usize = 1024;
const MAX_PIECES_PER_SCAN: usize = 8192;

// A stuck RPC can outlive its scan. Keep its permit until the worker actually returns.
static PROVIDERS: WorkerSlots = WorkerSlots::new(4);

/// Work limits for one frozen screenshot.
#[derive(Clone, Copy, Debug)]
pub struct ScanLimits {
    /// Deadline for a window, including native checks, COM setup and provider calls.
    pub per_window: Duration,
    /// Deadline for the entire scan, measured from start.
    pub overall: Duration,
    /// Maximum control-view depth, with direct children at depth one.
    pub max_depth: usize,
    /// Maximum number of nodes visited per window, including invisible nodes.
    pub max_nodes_per_window: usize,
}

impl Default for ScanLimits {
    fn default() -> Self {
        Self {
            per_window: Duration::from_millis(100),
            overall: Duration::from_millis(450),
            max_depth: 16,
            max_nodes_per_window: 256,
        }
    }
}

impl ScanLimits {
    fn bounded(self) -> Self {
        Self {
            per_window: self.per_window.min(Duration::from_secs(2)),
            overall: self.overall.min(Duration::from_secs(5)),
            max_depth: self.max_depth.min(32),
            max_nodes_per_window: self.max_nodes_per_window.min(1024),
        }
    }
}

/// A scan for a single snapshot. Dropping it cancels outstanding work without joining threads.
pub struct ElementScan {
    results: Receiver<ElementBatch>,
    canceled: Arc<AtomicBool>,
    watchdog: Thread,
}

impl ElementScan {
    /// Starts background element detection using metadata from the frozen screen copy.
    ///
    /// Startup takes bounded copies and spawns the watchdog. Keep the original window list for
    /// fallbacks. Pass the overlay's wake sender to receive a wake on a batch or completion.
    pub fn start(metadata: &Metadata, limits: ScanLimits, wake: Option<Wake>) -> io::Result<Self> {
        let started = Instant::now();
        let windows = metadata.windows.iter().take(MAX_WINDOWS).cloned().collect();
        let displays = metadata.displays.iter().map(|display| display.rect);
        let displays = displays.take(MAX_DISPLAYS).collect();
        Self::spawn(
            started,
            windows,
            displays,
            limits,
            wake,
            &PROVIDERS,
            uia::query,
        )
    }

    /// Reads the next window batch without waiting. Disconnected means the scan is complete.
    pub fn try_recv(&self) -> Result<ElementBatch, TryRecvError> {
        self.results.try_recv()
    }

    /// Cancels the scan and discards unconsumed batches.
    pub fn cancel(self) {
        // Drop signals the watchdog before releasing the receiver.
    }

    fn spawn(
        started: Instant,
        windows: Vec<Window>,
        displays: Vec<Rect>,
        limits: ScanLimits,
        wake: Option<Wake>,
        slots: &'static WorkerSlots,
        query: impl Fn(Window, &[Rect], &Attempt) -> Option<Vec<Element>> + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let limits = limits.bounded();
        let (send, results) = mpsc::channel();
        let canceled = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&canceled);
        let watchdog = thread::Builder::new()
            .name("mdcap-element-watchdog".into())
            .spawn(move || {
                let _background = BackgroundThread::enter();
                let scan = Watchdog {
                    deadline: started + limits.overall,
                    limits,
                    canceled: stop,
                    slots,
                    query: Arc::new(query),
                    wake,
                };
                scan.run(&windows, &displays, &send);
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

struct Watchdog<Q> {
    deadline: Instant,
    limits: ScanLimits,
    canceled: Arc<AtomicBool>,
    slots: &'static WorkerSlots,
    query: Arc<Q>,
    wake: Option<Wake>,
}

impl<Q> Watchdog<Q>
where
    Q: Fn(Window, &[Rect], &Attempt) -> Option<Vec<Element>> + Send + Sync + 'static,
{
    fn run(&self, windows: &[Window], displays: &[Rect], send: &Sender<ElementBatch>) {
        let mut remaining = MAX_PIECES_PER_SCAN;
        for (index, window) in windows.iter().enumerate() {
            if self.canceled.load(Ordering::Acquire)
                || Instant::now() >= self.deadline
                || remaining == 0
                || self.limits.max_depth == 0
                || self.limits.max_nodes_per_window == 0
            {
                break;
            }
            let deadline = self.deadline.min(Instant::now() + self.limits.per_window);
            let keep_going = || !self.canceled.load(Ordering::Acquire) && Instant::now() < deadline;
            let visible = visible_region(window, &windows[..index], displays, keep_going);
            if visible.is_empty() || !keep_going() {
                continue;
            }
            let Some(permit) = self.slots.acquire() else {
                // All provider threads are still busy. Keep the remaining windows as fallbacks.
                break;
            };
            let attempt = Attempt {
                deadline,
                canceled: Arc::clone(&self.canceled),
                limits: self.limits,
                piece_limit: remaining.min(MAX_PIECES_PER_WINDOW),
            };
            let Some(elements) = self.walk(window.clone(), visible, attempt, permit) else {
                continue;
            };
            if elements.is_empty() || !keep_going() {
                continue;
            }
            remaining -= elements.len();
            let batch = ElementBatch {
                window_index: index,
                window_identity: window.identity,
                elements,
            };
            if send.send(batch).is_err() {
                break;
            }
            if let Some(wake) = self.wake {
                wake.post();
            }
        }
    }

    fn walk(
        &self,
        window: Window,
        visible: Vec<Rect>,
        attempt: Attempt,
        permit: WorkerPermit,
    ) -> Option<Vec<Element>> {
        let (send, receive) = mpsc::sync_channel(1);
        let watchdog = thread::current();
        let query = Arc::clone(&self.query);
        let worker_attempt = attempt.clone();
        thread::Builder::new()
            .name("mdcap-element-uia".into())
            .spawn(move || {
                let _background = BackgroundThread::enter();
                let result = query(window, &visible, &worker_attempt);
                drop(permit);
                let _ = send.send(result);
                watchdog.unpark();
            })
            .ok()?;

        while let Some(wait) = attempt.time_left() {
            match receive.try_recv() {
                Ok(elements) => return attempt.time_left().and(elements),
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

    #[cfg(test)]
    pub fn for_fixture() -> Self {
        Self {
            deadline: Instant::now() + Duration::from_secs(5),
            canceled: Arc::new(AtomicBool::new(false)),
            limits: ScanLimits::default(),
            piece_limit: MAX_PIECES_PER_WINDOW,
        }
    }
}

struct WorkerSlots {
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
    use std::sync::Mutex;

    use super::*;
    use crate::elements::geometry::append_pieces;

    const WAIT: Duration = Duration::from_secs(3);
    const DISPLAY: Rect = Rect::new(-100, 0, 200, 80);

    fn fake_scan(
        slots: &'static WorkerSlots,
        limits: ScanLimits,
        query: impl Fn(Window, &[Rect], &Attempt) -> Option<Vec<Element>> + Send + Sync + 'static,
    ) -> ElementScan {
        let windows = [Rect::new(-100, 0, 100, 80), Rect::new(0, 0, 100, 80)]
            .into_iter()
            .enumerate()
            .map(|(id, rect)| Window {
                identity: (id, 1),
                rect,
                rounded: None,
                pass_through: None,
            })
            .collect();
        ElementScan::spawn(
            Instant::now(),
            windows,
            vec![DISPLAY],
            limits,
            None,
            slots,
            query,
        )
        .unwrap()
    }

    fn fake_elements(rect: Rect, visible: &[Rect], attempt: &Attempt) -> Vec<Element> {
        let mut elements = Vec::new();
        append_pieces(&mut elements, rect, 1, visible, attempt.piece_limit);
        elements
    }

    #[test]
    fn a_timed_out_window_loses_its_partial_results_and_the_next_window_can_finish() {
        static SLOTS: WorkerSlots = WorkerSlots::new(2);
        let (release, blocked) = mpsc::channel();
        let blocked = Mutex::new(blocked);
        let (entered, started) = mpsc::channel();
        let scan = fake_scan(
            &SLOTS,
            ScanLimits {
                per_window: Duration::from_millis(200),
                overall: WAIT,
                ..Default::default()
            },
            move |window, visible, attempt| {
                let elements = fake_elements(window.rect, visible, attempt);
                if window.identity.0 == 0 {
                    entered.send(attempt.clone()).unwrap();
                    let _ = blocked.lock().unwrap().recv();
                }
                Some(elements)
            },
        );
        let first = started.recv_timeout(WAIT).unwrap();
        let batch = scan.results.recv_timeout(WAIT).unwrap();
        assert_eq!(batch.window_index(), 1);
        assert_eq!(batch.elements().len(), 1);
        assert!(first.time_left().is_none());
        release.send(()).unwrap();
        assert_eq!(
            scan.results.recv_timeout(WAIT).unwrap_err(),
            mpsc::RecvTimeoutError::Disconnected
        );
    }

    #[test]
    fn overall_deadline_can_end_a_window_early() {
        static SLOTS: WorkerSlots = WorkerSlots::new(2);
        let (release, blocked) = mpsc::channel::<()>();
        let blocked = Mutex::new(blocked);
        let (entered, started) = mpsc::channel();
        let scan = fake_scan(
            &SLOTS,
            ScanLimits {
                per_window: Duration::from_secs(2),
                overall: Duration::from_millis(200),
                ..Default::default()
            },
            move |window, _, attempt| {
                entered.send((window.identity.0, attempt.clone())).unwrap();
                let _ = blocked.lock().unwrap().recv();
                None
            },
        );
        let (id, first) = started.recv_timeout(WAIT).unwrap();
        assert_eq!(id, 0);
        assert_eq!(
            scan.results
                .recv_timeout(Duration::from_secs(1))
                .unwrap_err(),
            mpsc::RecvTimeoutError::Disconnected
        );
        assert!(first.time_left().is_none());
        assert!(started.try_recv().is_err());
        release.send(()).unwrap();
    }

    #[test]
    fn cancel_stops_publication_and_stuck_workers_keep_their_permits() {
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
        let scan = fake_scan(&SLOTS, limits, move |window, visible, attempt| {
            entered.send(attempt.clone()).unwrap();
            let _ = blocked.lock().unwrap().recv();
            returned.send(attempt.time_left().is_none()).unwrap();
            Some(fake_elements(window.rect, visible, attempt))
        });
        let first = started.recv_timeout(WAIT).unwrap();
        scan.cancel();
        assert!(first.canceled.load(Ordering::Acquire));

        let other = fake_scan(&SLOTS, limits, |window, visible, attempt| {
            Some(fake_elements(window.rect, visible, attempt))
        });
        assert_eq!(
            other.results.recv_timeout(WAIT).unwrap_err(),
            mpsc::RecvTimeoutError::Disconnected
        );
        release.send(()).unwrap();
        assert!(returned_notice.recv_timeout(WAIT).unwrap());
    }

    #[test]
    fn a_batch_is_available_while_another_window_is_still_spending_its_budget() {
        static SLOTS: WorkerSlots = WorkerSlots::new(2);
        let (release, blocked) = mpsc::channel();
        let blocked = Mutex::new(blocked);
        let limits = ScanLimits {
            per_window: Duration::from_secs(2),
            overall: WAIT,
            ..Default::default()
        };
        let scan = fake_scan(&SLOTS, limits, move |window, visible, attempt| {
            if window.identity.0 == 1 {
                let _ = blocked.lock().unwrap().recv();
            }
            Some(fake_elements(window.rect, visible, attempt))
        });
        assert_eq!(scan.results.recv_timeout(WAIT).unwrap().window_index(), 0);
        assert_eq!(scan.try_recv().unwrap_err(), TryRecvError::Empty);
        release.send(()).unwrap();
        assert_eq!(scan.results.recv_timeout(WAIT).unwrap().window_index(), 1);
    }
}
