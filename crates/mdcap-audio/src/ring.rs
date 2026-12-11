use crate::Entry;
use crate::segment::BreakReason;
use std::{
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

/// The packets (and segment breaks) waiting for their consumer. Bounded in frames: if the
/// consumer falls behind, the oldest entries are dropped and counted, and an
/// `Entry::Break(Overflow)` stands where they were. `wait` is the wakeup for the consumer.
/// What `Ring::wait` returns. `closed` means the capture has ended and `entries` is the
/// last of it: the ring is drained for good, so a consumer loops until it sees `closed`
/// (an empty batch with `closed` false is only a timeout).
#[derive(Debug)]
pub struct Batch {
    pub entries: Vec<Entry>,
    pub closed: bool,
}

#[derive(Clone)]
pub struct Ring(Arc<Shared>);

struct Shared {
    inner: Mutex<Inner>,
    ready: Condvar,
}

struct Inner {
    queue: VecDeque<Entry>,
    frames: usize,
    capacity: usize,
    dropped: u64,
    closed: bool,
    woken: bool,
    capture_notice: bool,
    capture_waker: Option<Arc<dyn Fn() + Send + Sync>>,
    on_close: Option<Box<dyn FnOnce() + Send>>,
}

impl Ring {
    pub fn new(capacity_frames: usize) -> Self {
        Ring(Arc::new(Shared {
            inner: Mutex::new(Inner {
                queue: VecDeque::new(),
                frames: 0,
                capacity: capacity_frames.max(1),
                dropped: 0,
                closed: false,
                woken: false,
                capture_notice: false,
                capture_waker: None,
                on_close: None,
            }),
            ready: Condvar::new(),
        }))
    }

    // A panic elsewhere must not take the consumer down with it.
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn push(&self, entry: Entry) {
        let mut g = self.lock();
        if let Entry::Packet(p) = &entry {
            g.frames += p.frames as usize;
        }
        if matches!(entry, Entry::Endpoint { .. })
            && matches!(g.queue.back(), Some(Entry::Endpoint { .. }))
        {
            g.queue.pop_back();
        }
        g.queue.push_back(entry);
        let mut overflowed = false;
        let mut endpoint = None;
        while g.frames > g.capacity && g.queue.len() > 1 {
            match g.queue.pop_front() {
                Some(Entry::Packet(p)) => {
                    g.frames -= p.frames as usize;
                    g.dropped += u64::from(p.frames);
                }
                entry @ Some(Entry::Endpoint { .. }) => endpoint = entry,
                _ => {}
            }
            overflowed = true;
        }
        if overflowed && !matches!(g.queue.front(), Some(Entry::Break(_))) {
            g.queue.push_front(Entry::Break(BreakReason::Overflow));
        }
        if let Some(endpoint) = endpoint {
            g.queue.push_front(endpoint);
        }
        drop(g);
        self.0.ready.notify_one();
    }

    /// Everything waiting now (possibly nothing).
    pub fn take(&self) -> Vec<Entry> {
        let mut g = self.lock();
        g.frames = 0;
        g.queue.drain(..).collect()
    }

    /// Waits until something is waiting, the capture has ended, or the time is up, then
    /// takes everything. Never returns at once forever: after `closed` there is nothing more.
    pub fn wait(&self, timeout: Duration) -> Batch {
        let g = self.lock();
        let (mut g, _) = self
            .0
            .ready
            .wait_timeout_while(g, timeout, |i| i.queue.is_empty() && !i.closed && !i.woken)
            .unwrap_or_else(PoisonError::into_inner);
        g.frames = 0;
        g.woken = false;
        Batch {
            entries: g.queue.drain(..).collect(),
            closed: g.closed,
        }
    }

    /// Interrupt a consumer's wait for a recorder control command.
    pub fn wake(&self) {
        self.lock().woken = true;
        self.0.ready.notify_one();
    }

    /// Changes the bound (in frames); used once the mix rate is known.
    pub fn set_capacity(&self, frames: usize) {
        self.lock().capacity = frames.max(1);
    }

    pub fn dropped_frames(&self) -> u64 {
        self.lock().dropped
    }

    /// The capture has ended; waiting consumers wake up.
    pub fn close(&self) {
        let (wake, on_close) = {
            let mut inner = self.lock();
            let wake = (!inner.closed)
                .then(|| inner.capture_waker.take())
                .flatten();
            inner.closed = true;
            (wake, inner.on_close.take())
        };
        self.0.ready.notify_all();
        if let Some(wake) = wake {
            wake();
        }
        if let Some(on_close) = on_close {
            on_close();
        }
    }

    /// Wake a suspended recorder on the take's first endpoint warning and on terminal close.
    /// Registration also observes a warning or close that raced with it.
    pub fn wake_on_capture_event(&self, wake: impl Fn() + Clone + Send + 'static) {
        // Clone before calling so the callback can signal another capture event safely.
        let wake = Mutex::new(wake);
        let wake = Arc::new(move || {
            let callback = wake.lock().unwrap_or_else(PoisonError::into_inner).clone();
            callback();
        });
        let mut inner = self.lock();
        inner.capture_waker = Some(wake.clone());
        let pending = inner.capture_notice || inner.closed;
        drop(inner);
        if pending {
            wake();
        }
    }

    /// A capture state changed. Wakes the registered waker every time and makes a later
    /// registration observe the change.
    pub(super) fn notify_capture_state(&self) {
        let mut inner = self.lock();
        inner.capture_notice = true;
        let wake = inner.capture_waker.clone();
        drop(inner);
        if let Some(wake) = wake {
            wake();
        }
    }

    pub(super) fn notify_capture_change(&self) {
        let mut inner = self.lock();
        let wake = (!inner.capture_notice)
            .then(|| inner.capture_waker.clone())
            .flatten();
        inner.capture_notice = true;
        drop(inner);
        if let Some(wake) = wake {
            wake();
        }
    }

    /// Installs the capture-end callback, or calls it immediately if already closed.
    pub fn wake_on_close(&self, wake: impl FnOnce() + Send + 'static) {
        let mut inner = self.lock();
        if inner.closed {
            drop(inner);
            wake();
        } else {
            inner.on_close = Some(Box::new(wake));
        }
    }

    #[cfg(feature = "test-hooks")]
    pub fn notify_capture_change_for_test(&self) {
        self.notify_capture_change();
    }

    pub fn is_closed(&self) -> bool {
        self.lock().closed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Packet;

    fn packet(frames: u32) -> Entry {
        Entry::Packet(Packet {
            frames,
            device_frame: 0,
            qpc: None,
            discontinuity: false,
            silent: false,
            samples: vec![0.0; frames as usize * 2],
        })
    }

    #[test]
    fn drops_the_oldest_and_marks_where() {
        let ring = Ring::new(100);
        ring.push(packet(60));
        ring.push(packet(60));
        assert_eq!(ring.dropped_frames(), 60);
        let got = ring.take();
        assert_eq!(got.len(), 2);
        assert!(matches!(got[0], Entry::Break(BreakReason::Overflow)));
        assert!(ring.take().is_empty());
    }

    #[test]
    fn paused_waker_observes_first_change_and_close() {
        for register_after_change in [false, true] {
            let ring = Ring::new(100);
            let (send, recv) = std::sync::mpsc::channel();
            if register_after_change {
                ring.notify_capture_change();
            }
            ring.wake_on_capture_event(move || send.send(()).unwrap());
            ring.notify_capture_change();
            assert_eq!(recv.try_recv(), Ok(()));
            assert!(recv.try_recv().is_err());
            assert!(!ring.is_closed());
            ring.close();
            assert_eq!(recv.try_recv(), Ok(()));
            ring.close();
            assert!(recv.try_recv().is_err());
        }
    }

    #[test]
    fn overflow_keeps_the_format_of_retained_packets() {
        let ring = Ring::new(100);
        ring.push(packet(10));
        let endpoint = Entry::Endpoint {
            generation: 1,
            format: Some(crate::EndpointFormat {
                rate: 44_100,
                period: Duration::from_millis(10),
                delivery_latency: Duration::from_millis(210),
            }),
        };
        ring.push(endpoint.clone());
        ring.push(packet(60));
        ring.push(packet(60));
        assert_eq!(
            ring.take(),
            [endpoint, Entry::Break(BreakReason::Overflow), packet(60)]
        );
    }

    #[test]
    fn wait_wakes_on_push_close_and_timeout() {
        let ring = Ring::new(100);
        let b = ring.wait(Duration::from_millis(5));
        assert!(b.entries.is_empty() && !b.closed);
        let r = ring.clone();
        let t = std::thread::spawn(move || r.wait(Duration::from_secs(10)));
        std::thread::sleep(Duration::from_millis(20));
        ring.push(packet(10));
        assert_eq!(t.join().unwrap().entries.len(), 1);
        let r = ring.clone();
        let t = std::thread::spawn(move || r.wait(Duration::from_secs(10)));
        std::thread::sleep(Duration::from_millis(20));
        ring.close();
        let b = t.join().unwrap();
        assert!(b.entries.is_empty() && b.closed);
        assert!(ring.wait(Duration::from_secs(10)).closed); // does not block again
    }

    #[test]
    fn close_wakes_the_observer_once_even_if_it_attaches_late() {
        for already_closed in [false, true] {
            let ring = Ring::new(100);
            let (wake, observed) = std::sync::mpsc::channel();
            if already_closed {
                ring.close();
            }
            ring.wake_on_close(move || wake.send(()).unwrap());
            if already_closed {
                assert_eq!(observed.try_recv(), Ok(()));
            } else {
                assert!(observed.try_recv().is_err());
            }
            ring.close();
            ring.close();
            assert_eq!(observed.try_iter().count(), usize::from(!already_closed));
        }
    }

    #[test]
    fn a_poisoned_lock_does_not_panic_the_consumer() {
        let ring = Ring::new(100);
        let r = ring.clone();
        let _ = std::thread::spawn(move || {
            let _g = r.0.inner.lock().unwrap();
            panic!("poison");
        })
        .join();
        ring.push(packet(5));
        assert_eq!(ring.take().len(), 1);
    }
}
