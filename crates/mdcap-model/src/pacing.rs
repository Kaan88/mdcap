//! Pure frame pacing for the recorder: which captured frames to encode, when to force a key for
//! a checkpoint, when a static screen needs a maintenance frame, a bounded drop-oldest queue,
//! per-cause counters and the age of the last flush.
//!
//! All times are active time in 100 ns units: the recorder removes pauses before calling in.
//! Output timestamps are in the MP4 video timescale of 90 kHz.

use std::collections::VecDeque;

/// 100 ns units per second.
pub const HNS_PER_SEC: u64 = 10_000_000;
/// The video timescale.
pub const TIMESCALE: u64 = 90_000;

/// The frame-rate ceiling chosen per recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ceiling {
    /// The display's own rate: every new frame is eligible (plain VFR).
    Display,
    /// At most this many frames a second (30, 60 or 120), by rational deadlines.
    Fps(u32),
}

/// What to do with an offered frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Encode it at `pts` (90 kHz); `key` asks the encoder for a key frame (checkpoint).
    Encode { pts: u64, key: bool },
    /// Skip it: it came before the next deadline.
    Skip,
}

/// Counters by cause.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub encoded: u64,
    pub skipped_ceiling: u64,
    pub maintenance: u64,
    pub dropped_queue: u64,
}

/// Converts 100 ns to 90 kHz, rounding to nearest.
pub fn to_timescale(hns: u64) -> u64 {
    ((hns as u128 * TIMESCALE as u128 + HNS_PER_SEC as u128 / 2) / HNS_PER_SEC as u128) as u64
}

/// The n-th checkpoint time: 250 ms, 500 ms, then every whole second.
pub fn checkpoint_at(n: u64) -> u64 {
    match n {
        0 => HNS_PER_SEC / 4,
        1 => HNS_PER_SEC / 2,
        n => (n - 1) * HNS_PER_SEC,
    }
}

/// The pacing state for one recording.
#[derive(Clone, Debug)]
pub struct Pacer {
    ceiling: Ceiling,
    /// Index of the next rational deadline (Fps only).
    next_slot: u64,
    next_checkpoint: u64,
    last_pts: Option<u64>,
    last_flush: Option<u64>,
    counters: Counters,
}

impl Pacer {
    pub fn new(ceiling: Ceiling) -> Self {
        Pacer {
            ceiling,
            next_slot: 0,
            next_checkpoint: 0,
            last_pts: None,
            last_flush: None,
            counters: Counters::default(),
        }
    }

    pub fn counters(&self) -> Counters {
        self.counters
    }

    /// Deadline of slot `k` for `fps`: ceil(k * 1e7 / fps), exact rational arithmetic.
    fn slot_time(fps: u32, k: u64) -> u64 {
        (k as u128 * HNS_PER_SEC as u128).div_ceil(fps as u128) as u64
    }

    /// First slot whose deadline is strictly after `t`: no catch-up burst.
    fn slot_after(fps: u32, t: u64) -> u64 {
        (t as u128 * fps as u128 / HNS_PER_SEC as u128) as u64 + 1
    }

    fn key_due(&mut self, t: u64) -> bool {
        let due = t >= checkpoint_at(self.next_checkpoint);
        // Skip every checkpoint the frame has passed: one key, no catch-up.
        while t >= checkpoint_at(self.next_checkpoint) {
            self.next_checkpoint += 1;
        }
        due
    }

    fn emit(&mut self, t: u64) -> Option<u64> {
        let pts = to_timescale(t);
        if self.last_pts.is_some_and(|p| pts <= p) {
            return None; // would not be strictly increasing
        }
        self.last_pts = Some(pts);
        Some(pts)
    }

    /// Offer the newest captured frame at active time `t`.
    pub fn offer(&mut self, t: u64) -> Decision {
        let first = self.last_pts.is_none();
        if let Ceiling::Fps(fps) = self.ceiling
            && !first
            && Self::slot_time(fps, self.next_slot) > t
        {
            self.counters.skipped_ceiling += 1;
            return Decision::Skip;
        }
        let Some(pts) = self.emit(t) else {
            self.counters.skipped_ceiling += 1;
            return Decision::Skip;
        };
        if let Ceiling::Fps(fps) = self.ceiling {
            self.next_slot = Self::slot_after(fps, t);
        }
        let key = self.key_due(t) | first;
        self.counters.encoded += 1;
        Decision::Encode { pts, key }
    }

    /// Called on a timer with the current active time. On a held screen, returns a maintenance
    /// frame (repeat the last picture as a key at the returned pts) when a checkpoint is due.
    pub fn tick(&mut self, now: u64) -> Option<u64> {
        self.last_pts?;
        if now < checkpoint_at(self.next_checkpoint) {
            return None;
        }
        let pts = self.emit(now)?;
        self.key_due(now);
        if let Ceiling::Fps(fps) = self.ceiling {
            self.next_slot = Self::slot_after(fps, now);
        }
        self.counters.maintenance += 1;
        Some(pts)
    }

    /// Records that the muxer flushed durably at active time `t`.
    pub fn record_flush(&mut self, t: u64) {
        self.last_flush = Some(t);
    }

    /// Age of the last durable flush at `now`, or `None` before the first.
    pub fn flush_age(&self, now: u64) -> Option<u64> {
        self.last_flush.map(|f| now.saturating_sub(f))
    }

    /// Adds drops counted by the frame queue.
    pub fn note_queue_drops(&mut self, n: u64) {
        self.counters.dropped_queue += n;
    }
}

/// A bounded queue that drops the oldest item when full.
#[derive(Clone, Debug)]
pub struct DropOldest<T> {
    items: VecDeque<T>,
    cap: usize,
    dropped: u64,
}

impl<T> DropOldest<T> {
    pub fn new(cap: usize) -> Self {
        assert!(cap > 0);
        DropOldest {
            items: VecDeque::with_capacity(cap),
            cap,
            dropped: 0,
        }
    }

    /// Pushes, returning the dropped oldest item if the queue was full.
    pub fn push(&mut self, item: T) -> Option<T> {
        let out = if self.items.len() == self.cap {
            self.dropped += 1;
            self.items.pop_front()
        } else {
            None
        };
        self.items.push_back(item);
        out
    }

    pub fn pop(&mut self) -> Option<T> {
        self.items.pop_front()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn dropped(&self) -> u64 {
        self.dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Frame arrival times for a display at `num/den` Hz over `secs`.
    fn display(num: u64, den: u64, secs: u64) -> Vec<u64> {
        let n = secs * num / den;
        (0..n)
            .map(|i| (i as u128 * HNS_PER_SEC as u128 * den as u128 / num as u128) as u64)
            .collect()
    }

    fn run(c: Ceiling, frames: &[u64]) -> (Pacer, Vec<(u64, u64, bool)>) {
        let mut p = Pacer::new(c);
        let mut out = vec![];
        for &t in frames {
            if let Decision::Encode { pts, key } = p.offer(t) {
                out.push((t, pts, key));
            }
        }
        (p, out)
    }

    fn check_rate(num: u64, den: u64, fps: u32) {
        let frames = display(num, den, 10);
        let (_, out) = run(Ceiling::Fps(fps), &frames);
        let hz = num as f64 / den as f64;
        let expect = 10.0 * (fps as f64).min(hz);
        assert!(
            (out.len() as f64 - expect).abs() <= expect * 0.02 + 2.0,
            "{hz} {fps}: {}",
            out.len()
        );
        for w in out.windows(2) {
            assert!(w[1].1 > w[0].1);
        }
        for &(t, pts, _) in &out {
            let exact = t as f64 * 9.0 / 1000.0;
            assert!((pts as f64 - exact).abs() <= 1.0);
        }
    }

    #[test]
    fn ceilings_at_odd_rates() {
        for (num, den) in [(60_000, 1001), (119_991, 1000), (143_975, 1000)] {
            for fps in [30, 60, 120] {
                check_rate(num, den, fps);
            }
        }
    }

    #[test]
    fn display_ceiling_takes_every_frame() {
        let frames = display(143_975, 1000, 2);
        let (p, out) = run(Ceiling::Display, &frames);
        assert_eq!(out.len(), frames.len());
        assert_eq!(p.counters().skipped_ceiling, 0);
    }

    #[test]
    fn burst_after_gap_does_not_catch_up() {
        let mut frames = vec![0, 333_334];
        // 2 s gap, then a 144 Hz burst for about 100 ms.
        for i in 0..15 {
            frames.push(20_000_000 + i * 69_444);
        }
        let (_, out) = run(Ceiling::Fps(30), &frames);
        let after = out.iter().filter(|o| o.0 >= 20_000_000).count();
        assert!(after <= 4, "{after}");
    }

    #[test]
    fn checkpoint_schedule_and_keys() {
        assert_eq!(checkpoint_at(0), 2_500_000);
        assert_eq!(checkpoint_at(1), 5_000_000);
        assert_eq!(checkpoint_at(2), 10_000_000);
        assert_eq!(checkpoint_at(3), 20_000_000);
        let (_, out) = run(Ceiling::Fps(60), &display(60, 1, 4));
        let keys: Vec<u64> = out.iter().filter(|o| o.2).map(|o| o.0).collect();
        assert_eq!(keys.len(), 6); // first, 0.25, 0.5, 1, 2, 3 s
        assert_eq!(keys[0], 0);
    }

    #[test]
    fn held_screen_gets_maintenance_keys() {
        let mut p = Pacer::new(Ceiling::Fps(60));
        assert_eq!(p.tick(0), None); // nothing to repeat yet
        assert!(matches!(p.offer(0), Decision::Encode { key: true, .. }));
        let mut m = vec![];
        for ms in (0..5000u64).step_by(16) {
            if let Some(pts) = p.tick(ms * 10_000) {
                m.push(pts);
            }
        }
        assert_eq!(m.len(), 6); // 0.25, 0.5, 1, 2, 3, 4 s
        assert_eq!(p.counters().maintenance, 6);
        assert!(m.windows(2).all(|w| w[1] > w[0]));
        // The next real frame is not forced to be a key.
        assert!(matches!(
            p.offer(45_000_000),
            Decision::Encode { key: false, .. }
        ));
    }

    #[test]
    fn encoder_stall_bounds_queue() {
        let mut q = DropOldest::new(3);
        let mut p = Pacer::new(Ceiling::Fps(60));
        for t in display(143_975, 1000, 1) {
            if let Decision::Encode { pts, .. } = p.offer(t) {
                q.push(pts); // encoder stalled: nothing popped
                assert!(q.len() <= 3);
            }
        }
        p.note_queue_drops(q.dropped());
        assert_eq!(p.counters().dropped_queue, p.counters().encoded - 3);
        let a = q.pop().unwrap();
        let b = q.pop().unwrap();
        assert!(b > a);
    }

    #[test]
    fn flush_age() {
        let mut p = Pacer::new(Ceiling::Display);
        assert_eq!(p.flush_age(5), None);
        p.record_flush(10_000_000);
        assert_eq!(p.flush_age(25_000_000), Some(15_000_000));
    }
}
