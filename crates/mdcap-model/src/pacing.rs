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
/// The shortest hold before a held screen gets a maintenance frame (50 ms), so a frame still in
/// the capture pipeline is not pre-empted by a repeat.
pub const MIN_HOLD: u64 = 500_000;

/// The frame-rate ceiling chosen per recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ceiling {
    /// The display's own rate: every new frame is eligible (plain VFR).
    Display,
    /// At most this many frames a second (30, 60 or 120), by rational deadlines. Must not be 0.
    Fps(u32),
}

/// What to do with an offered frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Encode it at `pts` (90 kHz); `key` asks the encoder for a key frame.
    Encode { pts: u64, key: bool },
    /// Skip it (see the counters for why).
    Skip,
}

/// Counters by cause.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub encoded: u64,
    /// Skipped because it came before the next ceiling deadline.
    pub skipped_ceiling: u64,
    /// Skipped because its pts equals the last emitted pts (same 90 kHz tick).
    pub same_tick: u64,
    /// Skipped because its pts is earlier than the last emitted pts (stale capture time).
    pub non_monotonic: u64,
    /// Skipped because it was captured before a pending resume point.
    pub before_resume: u64,
    /// Captured before a maintenance frame's pts and encoded at the last pts plus one tick.
    pub restamped: u64,
    /// Ceiling-skipped last frames flushed by `tick` after the screen held.
    pub trailing: u64,
    pub maintenance: u64,
    pub dropped_queue: u64,
}

/// A frame `tick` asks the recorder to encode: its newest captured picture at `pts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Emit {
    pub pts: u64,
    pub key: bool,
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

enum Reject {
    SameTick,
    NonMonotonic,
}

/// The pacing state for one recording.
#[derive(Clone, Debug)]
pub struct Pacer {
    ceiling: Ceiling,
    hold: u64,
    /// Index of the next rational deadline (Fps only).
    next_slot: u64,
    next_checkpoint: u64,
    last_pts: Option<u64>,
    /// Latest capture time offered, skipped or not.
    last_offer: Option<u64>,
    pending_key: bool,
    resume_at: Option<u64>,
    /// Capture time of a ceiling-skipped frame not yet covered by a later encode.
    trailing: Option<u64>,
    /// Active time of the last maintenance frame, until a real frame is encoded.
    last_repeat: Option<u64>,
    last_flush: Option<u64>,
    counters: Counters,
}

impl Pacer {
    /// `None` for `Ceiling::Fps(0)`.
    pub fn new(ceiling: Ceiling) -> Option<Self> {
        let hold = match ceiling {
            Ceiling::Fps(0) => return None,
            Ceiling::Fps(fps) => (2 * HNS_PER_SEC).div_ceil(fps as u64).max(MIN_HOLD),
            Ceiling::Display => MIN_HOLD,
        };
        Some(Pacer {
            ceiling,
            hold,
            next_slot: 0,
            next_checkpoint: 0,
            last_pts: None,
            last_offer: None,
            pending_key: false,
            resume_at: None,
            trailing: None,
            last_repeat: None,
            last_flush: None,
            counters: Counters::default(),
        })
    }

    pub fn counters(&self) -> Counters {
        self.counters
    }

    /// Counts a coalesced capture against the source when the display is uncapped or the
    /// picture would have passed pacing. Leaves the real deadlines untouched.
    pub fn counts_coalesced_picture(&self, t: u64) -> bool {
        self.ceiling == Ceiling::Display || matches!(self.clone().offer(t), Decision::Encode { .. })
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

    fn emit(&mut self, t: u64) -> Result<u64, Reject> {
        let pts = to_timescale(t);
        match self.last_pts {
            Some(p) if pts == p => Err(Reject::SameTick),
            Some(p) if pts < p => Err(Reject::NonMonotonic),
            _ => {
                self.last_pts = Some(pts);
                if let Ceiling::Fps(fps) = self.ceiling {
                    self.next_slot = Self::slot_after(fps, t);
                }
                Ok(pts)
            }
        }
    }

    /// The last timestamp allocated to a picture, even if admission later refused it.
    pub fn last_emitted_pts(&self) -> Option<u64> {
        self.last_pts
    }

    /// Offer the newest captured frame at active time `t`.
    pub fn offer(&mut self, t: u64) -> Decision {
        self.last_offer = Some(self.last_offer.map_or(t, |l| l.max(t)));
        if self.resume_at.is_some_and(|r| t < r) {
            // The muxer rejects a key before the checkpoint end.
            self.counters.before_resume += 1;
            return Decision::Skip;
        }
        let first = self.last_pts.is_none();
        let resuming = self.resume_at.is_some();
        if !resuming
            && let (Some(m), Some(last)) = (self.last_repeat, self.last_pts)
            && t <= m
        {
            // Slow content: captured before the repeat went out; show it just after.
            let pts = last + 1;
            self.last_pts = Some(pts);
            self.last_repeat = None;
            self.trailing = None;
            let key = self.pending_key;
            self.pending_key = false;
            self.counters.restamped += 1;
            self.counters.encoded += 1;
            return Decision::Encode { pts, key };
        }
        if let Ceiling::Fps(fps) = self.ceiling
            && !first
            && !resuming
            && Self::slot_time(fps, self.next_slot) > t
        {
            self.counters.skipped_ceiling += 1;
            self.trailing = Some(t);
            return Decision::Skip;
        }
        let pts = match self.emit(self.resume_at.unwrap_or(t)) {
            Ok(pts) => pts,
            Err(Reject::SameTick) => {
                self.counters.same_tick += 1;
                return Decision::Skip;
            }
            Err(Reject::NonMonotonic) => {
                self.counters.non_monotonic += 1;
                return Decision::Skip;
            }
        };
        let key = self.key_due(t) | first | self.pending_key | resuming;
        self.pending_key = false;
        self.resume_at = None;
        self.trailing = None;
        self.last_repeat = None;
        self.counters.encoded += 1;
        Decision::Encode { pts, key }
    }

    /// Called on a timer with the current active time; the recorder encodes its newest captured
    /// picture at the returned pts. Nothing is returned while frames keep arriving (within the
    /// hold time). After the hold, in order:
    /// - a pending resume at `r` returns a key stamped at `r` (R16 must tick promptly after the
    ///   hold so the key lands within a nominal frame of the checkpoint);
    /// - a ceiling-skipped last frame whose next slot deadline has passed returns that frame at
    ///   its capture time, keyed only if a checkpoint is due;
    /// - a due checkpoint returns a maintenance key (a repeat) at `now`.
    pub fn tick(&mut self, now: u64) -> Option<Emit> {
        let last = self.last_offer?;
        self.last_pts?;
        if let Some(r) = self.resume_at {
            if now < r.max(last) + self.hold {
                return None;
            }
            let pts = self.emit(r).ok()?;
            self.key_due(r);
            self.pending_key = false;
            self.resume_at = None;
            self.trailing = None;
            self.last_repeat = Some(r);
            self.counters.maintenance += 1;
            return Some(Emit { pts, key: true });
        }
        if now.saturating_sub(last) < self.hold {
            return None;
        }
        if self.trailing.is_some()
            && let Ceiling::Fps(fps) = self.ceiling
            && now >= Self::slot_time(fps, self.next_slot)
        {
            // The next slot follows the flushed picture's own time, as for any encode. Pacing
            // it from `now` would skip a new picture that arrives just after this tick although
            // it is a hold or more after the last one in the file.
            return self.finish_trailing();
        }
        if now < checkpoint_at(self.next_checkpoint) {
            return None;
        }
        let pts = self.emit(now).ok()?;
        self.key_due(now);
        self.pending_key = false;
        self.last_repeat = Some(now);
        self.counters.maintenance += 1;
        Some(Emit { pts, key: true })
    }

    /// The next encoded frame is a key (for example, a dropped key's flag carried forward).
    pub fn force_key(&mut self) {
        self.pending_key = true;
    }

    /// Retries a requested key with the latest picture, even if the screen is holding.
    pub fn retry_key(&mut self, now: u64) -> Option<Emit> {
        if !self.pending_key || self.resume_at.is_some() {
            return None;
        }
        self.last_pts?;
        if let Some(emit) = self.finish_trailing() {
            return Some(emit);
        }
        let pts = self.emit(now).ok()?;
        self.key_due(now);
        self.pending_key = false;
        self.last_repeat = Some(now);
        self.counters.maintenance += 1;
        Some(Emit { pts, key: true })
    }

    /// At Stop the final ceiling-skipped picture can be shown at its original time
    /// without waiting for another slot or a hold.
    pub fn finish_trailing(&mut self) -> Option<Emit> {
        let time = self.trailing.take()?;
        let pts = self.emit(time).ok()?;
        let key = self.key_due(time) | self.pending_key;
        self.pending_key = false;
        self.counters.trailing += 1;
        self.counters.encoded += 1;
        Some(Emit { pts, key })
    }

    /// After a pause: the next frame offered at or after `t` is encoded as a key stamped at
    /// `t`, bypassing the ceiling. If none comes within the hold, `tick` repeats a picture at
    /// the same timestamp.
    pub fn resume(&mut self, t: u64) {
        self.resume_at = Some(t);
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

    /// Like `push`, but if the dropped item is a key (`is_key`), marks the new oldest item as a
    /// key (`make_key`) so the key is not lost.
    pub fn push_keyed(
        &mut self,
        item: T,
        is_key: impl Fn(&T) -> bool,
        make_key: impl FnOnce(&mut T),
    ) -> Option<T> {
        let out = self.push(item);
        if out.as_ref().is_some_and(is_key)
            && let Some(front) = self.items.front_mut()
        {
            make_key(front);
        }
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

    fn pacer(c: Ceiling) -> Pacer {
        Pacer::new(c).unwrap()
    }

    /// Frame arrival times for a display at `num/den` Hz over `secs`.
    fn display(num: u64, den: u64, secs: u64) -> Vec<u64> {
        let n = secs * num / den;
        (0..n)
            .map(|i| (i as u128 * HNS_PER_SEC as u128 * den as u128 / num as u128) as u64)
            .collect()
    }

    fn run(p: &mut Pacer, frames: &[u64]) -> Vec<(u64, u64, bool)> {
        let mut out = vec![];
        for &t in frames {
            if let Decision::Encode { pts, key } = p.offer(t) {
                out.push((t, pts, key));
            }
        }
        out
    }

    fn check_rate(num: u64, den: u64, fps: u32) {
        let frames = display(num, den, 10);
        let out = run(&mut pacer(Ceiling::Fps(fps)), &frames);
        let hz = num as f64 / den as f64;
        let expect = 10.0 * (fps as f64).min(hz);
        assert!(
            (out.len() as f64 - expect).abs() <= expect * 0.02 + 2.0,
            "{hz} {fps}: {}",
            out.len()
        );
        let display_interval = (HNS_PER_SEC * den / num) as f64;
        for w in out.windows(2) {
            assert!(w[1].1 > w[0].1);
            // Minimum spacing: at least one display interval, and at most one frame per slot.
            assert!((w[1].0 - w[0].0) as f64 >= display_interval - 1.0);
            let slot = |t: u64| t as u128 * fps as u128 / HNS_PER_SEC as u128;
            assert!(slot(w[1].0) > slot(w[0].0));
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
    fn zero_fps_is_rejected() {
        assert!(Pacer::new(Ceiling::Fps(0)).is_none());
    }

    #[test]
    fn display_ceiling_takes_every_frame() {
        let frames = display(143_975, 1000, 2);
        let mut p = pacer(Ceiling::Display);
        assert_eq!(run(&mut p, &frames).len(), frames.len());
        assert_eq!(p.counters().skipped_ceiling, 0);
    }

    #[test]
    fn burst_after_gap_does_not_catch_up() {
        let mut frames = vec![0, 333_334];
        for i in 0..15 {
            frames.push(20_000_000 + i * 69_444);
        }
        let out = run(&mut pacer(Ceiling::Fps(30)), &frames);
        let after = out.iter().filter(|o| o.0 >= 20_000_000).count();
        assert!(after <= 4, "{after}");
    }

    #[test]
    fn key_times_follow_the_checkpoint_schedule() {
        assert_eq!(checkpoint_at(0), 2_500_000);
        assert_eq!(checkpoint_at(1), 5_000_000);
        assert_eq!(checkpoint_at(2), 10_000_000);
        assert_eq!(checkpoint_at(3), 20_000_000);
        let frames = display(60_000, 1001, 4);
        let out = run(&mut pacer(Ceiling::Fps(60)), &frames);
        let keys: Vec<u64> = out.iter().filter(|o| o.2).map(|o| o.0).collect();
        let mut expect = vec![0];
        for n in 0..5 {
            let c = checkpoint_at(n);
            expect.push(*out.iter().map(|o| &o.0).find(|&&t| t >= c).unwrap());
        }
        assert_eq!(keys, expect);
    }

    #[test]
    fn a_long_gap_gives_a_single_key() {
        let mut p = pacer(Ceiling::Fps(60));
        assert!(matches!(p.offer(0), Decision::Encode { key: true, .. }));
        assert!(matches!(
            p.offer(100_000_000),
            Decision::Encode { key: true, .. }
        ));
        assert!(matches!(
            p.offer(100_166_667),
            Decision::Encode { key: false, .. }
        ));
    }

    #[test]
    fn motion_with_ticks_gives_no_maintenance_and_skips_nothing() {
        let mut p = pacer(Ceiling::Fps(60));
        let frames = display(60_000, 1001, 5);
        let mut fi = 0;
        for ms in 0..5000u64 {
            let now = ms * 10_000;
            while fi < frames.len() && frames[fi] <= now {
                assert!(matches!(p.offer(frames[fi]), Decision::Encode { .. }));
                fi += 1;
            }
            assert_eq!(p.tick(now), None);
        }
        let c = p.counters();
        assert_eq!(c.maintenance, 0);
        assert_eq!(c.skipped_ceiling + c.same_tick + c.non_monotonic, 0);
        assert_eq!(c.encoded, frames.len() as u64);
    }

    #[test]
    fn held_screen_gets_maintenance_keys() {
        let mut p = pacer(Ceiling::Fps(60));
        assert_eq!(p.tick(0), None); // nothing to repeat yet
        assert!(matches!(p.offer(0), Decision::Encode { key: true, .. }));
        let mut m = vec![];
        for ms in (0..5000u64).step_by(16) {
            if let Some(e) = p.tick(ms * 10_000) {
                assert!(e.key);
                m.push(e.pts);
            }
        }
        assert_eq!(m.len(), 6); // 0.25, 0.5, 1, 2, 3, 4 s
        assert_eq!(p.counters().maintenance, 6);
        assert!(m.windows(2).all(|w| w[1] > w[0]));
        assert!(matches!(
            p.offer(45_000_000),
            Decision::Encode { key: false, .. }
        ));
    }

    #[test]
    fn stale_and_same_tick_times_are_counted_apart() {
        let mut p = pacer(Ceiling::Display);
        p.offer(0);
        assert_eq!(p.offer(50), Decision::Skip); // same 90 kHz tick
        p.offer(1_000_000);
        assert_eq!(p.offer(900_000), Decision::Skip); // stale capture time
        let c = p.counters();
        assert_eq!((c.same_tick, c.non_monotonic, c.skipped_ceiling), (1, 1, 0));
    }

    #[test]
    fn a_frame_captured_before_a_repeat_is_restamped_after_it() {
        let mut p = pacer(Ceiling::Fps(60));
        p.offer(0);
        let e = p.tick(2_500_000).unwrap();
        assert_eq!(
            p.offer(2_400_000),
            Decision::Encode {
                pts: e.pts + 1,
                key: false
            }
        );
        assert_eq!(p.counters().restamped, 1);
        // A later frame is paced normally again.
        assert!(matches!(p.offer(2_700_000), Decision::Encode { .. }));
    }

    #[test]
    fn a_skipped_last_frame_is_flushed_after_a_hold() {
        let mut p = pacer(Ceiling::Fps(30));
        p.offer(0);
        assert_eq!(p.offer(100_000), Decision::Skip);
        let mut got = vec![];
        for ms in 0..200u64 {
            if let Some(e) = p.tick(ms * 10_000) {
                got.push((ms, e));
            }
        }
        // Slot 1 is at 33.3 ms; the hold after the 10 ms offer ends at 76.7 ms.
        let emit = Emit {
            pts: to_timescale(100_000),
            key: false,
        };
        assert_eq!(got, vec![(77, emit)]);
        assert_eq!(p.counters().trailing, 1);
    }

    #[test]
    fn a_picture_just_after_a_flushed_one_is_paced_from_the_flushed_picture() {
        let mut p = pacer(Ceiling::Fps(60));
        p.offer(0);
        assert_eq!(p.offer(100_000), Decision::Skip);
        // The screen held for 50 ms after the skipped picture: it is flushed at 10 ms.
        let flushed = p.tick(600_000).unwrap();
        assert_eq!(flushed.pts, to_timescale(100_000));
        // A new picture 1 ms after the tick is 51 ms after the last one in the file.
        assert_eq!(
            p.offer(610_000),
            Decision::Encode {
                pts: to_timescale(610_000),
                key: false
            }
        );
        // The one after it is paced from that picture again.
        assert_eq!(p.offer(620_000), Decision::Skip);
        let c = p.counters();
        assert_eq!((c.trailing, c.skipped_ceiling, c.encoded), (1, 2, 3));
    }

    #[test]
    fn stop_emits_the_last_ceiling_skipped_picture_at_its_capture_time() {
        let mut p = pacer(Ceiling::Fps(30));
        p.offer(0);
        assert_eq!(p.offer(100_000), Decision::Skip);
        assert_eq!(
            p.finish_trailing(),
            Some(Emit {
                pts: 900,
                key: false
            })
        );
        assert_eq!(p.finish_trailing(), None);
        assert_eq!(p.counters().trailing, 1);
    }

    #[test]
    fn a_forced_key_is_retried_on_the_next_tick_even_on_a_held_screen() {
        let mut p = pacer(Ceiling::Fps(30));
        p.offer(0);
        p.force_key();
        assert_eq!(
            p.retry_key(50_000),
            Some(Emit {
                pts: 450,
                key: true
            })
        );
        assert_eq!(p.retry_key(100_000), None);
        assert_eq!(p.counters().maintenance, 1);

        assert_eq!(p.offer(110_000), Decision::Skip);
        p.force_key();
        assert_eq!(
            p.retry_key(120_000),
            Some(Emit {
                pts: 990,
                key: true
            })
        );
        assert_eq!(p.finish_trailing(), None);
    }

    #[test]
    fn only_a_due_coalesced_picture_counts_against_the_ceiling() {
        let mut p = pacer(Ceiling::Fps(30));
        p.offer(0);
        assert!(!p.counts_coalesced_picture(200_000));
        assert!(p.counts_coalesced_picture(400_000));
        assert!(matches!(p.offer(410_000), Decision::Encode { .. }));

        let mut display = pacer(Ceiling::Display);
        display.offer(0);
        assert!(display.counts_coalesced_picture(200_000));
        assert!(display.counts_coalesced_picture(0));
    }

    #[test]
    fn frames_before_a_pending_resume_are_skipped() {
        let mut p = pacer(Ceiling::Display);
        p.offer(0);
        p.resume(10_000_000);
        assert_eq!(p.offer(9_000_000), Decision::Skip);
        assert_eq!(p.counters().before_resume, 1);
        assert!(matches!(
            p.offer(10_000_000),
            Decision::Encode { key: true, .. }
        ));
    }

    #[test]
    fn resume_on_a_static_screen_keys_at_the_resume_point() {
        let mut p = pacer(Ceiling::Fps(60));
        p.offer(0);
        p.offer(1_000_000);
        p.resume(1_100_000);
        let hold = 500_000;
        assert_eq!(p.tick(1_100_000), None);
        assert_eq!(p.tick(1_100_000 + hold - 1), None);
        let emit = Emit {
            pts: to_timescale(1_100_000),
            key: true,
        };
        assert_eq!(p.tick(1_100_000 + hold), Some(emit));
        assert_eq!(p.tick(1_100_000 + hold + 10_000), None);
    }

    #[test]
    fn a_resumed_frame_in_motion_takes_the_key_not_the_tick() {
        let mut p = pacer(Ceiling::Fps(60));
        p.offer(0);
        p.resume(1_000_000);
        for ms in 100..200u64 {
            let now = ms * 10_000;
            if ms == 105 {
                assert_eq!(
                    p.offer(now),
                    Decision::Encode {
                        pts: to_timescale(1_000_000),
                        key: true
                    }
                );
            }
            assert_eq!(p.tick(now), None);
        }
        assert_eq!(p.counters().maintenance, 0);
    }

    #[test]
    fn resume_frame_bypasses_the_ceiling_as_a_key() {
        let mut p = pacer(Ceiling::Fps(30));
        p.offer(0);
        p.resume(100_000);
        assert_eq!(p.offer(50_000), Decision::Skip);
        assert!(matches!(
            p.offer(100_000),
            Decision::Encode { key: true, .. }
        ));
        assert!(matches!(
            p.offer(400_000),
            Decision::Encode { key: false, .. }
        ));
    }

    #[test]
    fn force_key_marks_the_next_frame() {
        let mut p = pacer(Ceiling::Display);
        p.offer(0);
        p.force_key();
        assert!(matches!(
            p.offer(100_000),
            Decision::Encode { key: true, .. }
        ));
        assert!(matches!(
            p.offer(200_000),
            Decision::Encode { key: false, .. }
        ));
    }

    #[test]
    fn a_dropped_key_is_carried_to_the_next_frame() {
        let mut q = DropOldest::new(2);
        let push = |q: &mut DropOldest<(u64, bool)>, f| q.push_keyed(f, |f| f.1, |f| f.1 = true);
        push(&mut q, (0, true));
        push(&mut q, (1, false));
        assert_eq!(push(&mut q, (2, false)), Some((0, true)));
        assert_eq!(push(&mut q, (3, false)), Some((1, true)));
        assert_eq!(q.pop(), Some((2, true)));
        assert_eq!(q.pop(), Some((3, false)));
        assert_eq!(q.dropped(), 2);
    }

    #[test]
    fn encoder_stall_bounds_queue() {
        let mut q = DropOldest::new(3);
        let mut p = pacer(Ceiling::Fps(60));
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
    fn two_hour_run_stays_exact() {
        let secs = 7200;
        let mut p = pacer(Ceiling::Fps(60));
        let mut keys = 0u64;
        let mut last = (0, 0);
        for t in display(143_975, 1000, secs) {
            if let Decision::Encode { pts, key } = p.offer(t) {
                keys += key as u64;
                assert!((pts as f64 - t as f64 * 9.0 / 1000.0).abs() <= 1.0);
                last = (t, pts);
            }
        }
        let enc = p.counters().encoded as f64;
        assert!((enc - 60.0 * secs as f64).abs() <= 60.0 * secs as f64 * 0.001);
        assert_eq!(keys, 3 + (secs - 1)); // first, 0.25, 0.5, then 1..=7199 s
        assert!(last.1 > (secs - 1) * TIMESCALE);
    }

    #[test]
    fn flush_age() {
        let mut p = pacer(Ceiling::Display);
        assert_eq!(p.flush_age(5), None);
        p.record_flush(10_000_000);
        assert_eq!(p.flush_age(25_000_000), Some(15_000_000));
    }
}
