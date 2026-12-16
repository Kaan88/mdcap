//! A sample-position timeline for a stamped stream that already has the output rate.
//!
//! The output is a count of frames: frame `k` belongs at position `k` of the caller's active
//! timeline (the caller turns QPC stamps into positions and back). Three rules place sound:
//!
//! 1. **Contiguous by default.** A packet follows the previous one by frame count. Its stamp
//!    only produces an error `e = target - cursor`. Errors of at most [`Limits::tolerance`]
//!    steer the resampler step by at most [`Limits::slew`], so slow clock drift is absorbed
//!    without a splice. One odd stamp therefore never inserts or removes a frame.
//! 2. **A shift needs confirmation.** A packet whose error is beyond the tolerance is held.
//!    Only when [`Limits::confirm`] stamped packets in a row are beyond it with the same sign
//!    does the timeline shift by their median: silence for a hole, a trim for an overlap or
//!    stale input. Held packets that are not confirmed are released contiguously. After
//!    silence there is no run to be contiguous with, so the onset is anchored the same way
//!    with a tolerance of zero.
//!    Stamp jitter of up to half the tolerance on every packet, and isolated excursions,
//!    therefore never splice. Stale stamps inside running sound take the same vote: one or
//!    two are placed like any other jitter, three in a row are removed as an overlap.
//! 3. **The floor is unconditional.** [`SampleTimeline::advance`] pads with silence to the
//!    floor the caller derives from the clock alone. No packet, held or dropped, can stop it.
//!    A decision still open when the floor passes it (or at a cut) is forced from the stamps
//!    held so far.
//!
//! Every output frame is produced through one limited call, so a cut or the end of the take
//! is exact: [`SampleTimeline::seal`] leaves exactly `end` frames.

use crate::Resampler;
use std::collections::VecDeque;

/// Tuning in frames of the stream's rate.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Errors within this are jitter or drift: no splice (10 ms).
    pub tolerance: i64,
    /// Stamped packets in a row that must agree before a shift.
    pub confirm: usize,
    /// Held frames beyond which a decision is forced (100 ms).
    pub hold: u64,
    /// Fade on each side of a splice into running sound (2 ms).
    pub fade: i64,
    /// Largest relative step correction for drift.
    pub slew: f64,
    /// Chunk of silence fed at once (100 ms).
    pub chunk: u64,
}

impl Limits {
    pub fn for_rate(rate: u32) -> Self {
        let rate = i64::from(rate);
        Self {
            tolerance: rate / 100,
            confirm: 3,
            hold: (rate / 10) as u64,
            fade: rate / 500,
            slew: 5e-4,
            chunk: (rate / 10) as u64,
        }
    }
}

/// What the timeline did, for the take's log and for tests.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TimelineStats {
    /// Frames of packets fed to the output.
    pub placed_frames: u64,
    /// Confirmed or forced forward shifts, and their silence.
    pub gaps: u64,
    pub gap_frames: u64,
    /// Frames removed because they overlapped sound or silence already written.
    pub trimmed_frames: u64,
    /// Stampless frames that had no run to follow.
    pub unplaceable_frames: u64,
    /// Held packets released contiguously because the stamps did not stay shifted.
    pub refuted: u64,
    /// Decisions taken before the confirmation was complete.
    pub forced: u64,
    /// Silence written by the floor.
    pub floor_frames: u64,
}

/// What became of a pushed packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pushed {
    /// Placed, or held for a decision that the timeline will take by itself.
    Accepted,
    /// A stampless packet with no running sound to follow: dropped.
    Unplaceable,
}

struct Held {
    /// Position of the first frame according to its stamp.
    target: Option<i64>,
    samples: Vec<f32>,
}

pub struct SampleTimeline {
    channels: usize,
    limits: Limits,
    resampler: Resampler,
    /// Output frames produced.
    out: u64,
    /// Exclusive index of the input fed to the resampler.
    fed: i64,
    /// Sound was placed since the last silence or cut: a stampless packet can follow it.
    live: bool,
    held: VecDeque<Held>,
    held_frames: u64,
    /// Errors of the packets placed in the current run, newest last.
    errors: VecDeque<i64>,
    scratch: Vec<f32>,
    zeros: Vec<f32>,
    stats: TimelineStats,
    /// Position and length of the first shifts, for the take's log.
    gap_log: Vec<(u64, u64)>,
}

const ERROR_WINDOW: usize = 50;
const STEER_AFTER: usize = 8;

impl SampleTimeline {
    pub fn new(channels: usize, rate: u32) -> Self {
        let limits = Limits::for_rate(rate);
        Self {
            channels,
            limits,
            resampler: Resampler::new(channels, 1.0),
            out: 0,
            fed: 0,
            live: false,
            held: VecDeque::new(),
            held_frames: 0,
            errors: VecDeque::new(),
            scratch: Vec::new(),
            zeros: vec![0.0; limits.chunk as usize * channels],
            stats: TimelineStats::default(),
            gap_log: Vec::new(),
        }
    }

    /// Output frames produced so far.
    pub fn position(&self) -> u64 {
        self.out
    }

    pub fn stats(&self) -> TimelineStats {
        self.stats
    }

    /// Where the first sixteen holes were written: output position and frames of silence.
    pub fn gaps(&self) -> &[(u64, u64)] {
        &self.gap_log
    }

    /// Relative step correction in ppm (positive: the source runs fast against the stamps).
    pub fn slew_ppm(&self) -> f64 {
        (self.resampler.step() - 1.0) * 1e6
    }

    /// Output position at which the next fed input frame will sound.
    fn cursor(&self) -> i64 {
        let ahead = (self.fed as f64 - self.resampler.position()) / self.resampler.step();
        self.out as i64 + ahead.round() as i64
    }

    /// Takes one packet. `target` is the position of its first frame according to its stamp,
    /// or `None` without a usable stamp. Output never passes `limit`.
    pub fn push<E>(
        &mut self,
        target: Option<i64>,
        samples: &[f32],
        limit: u64,
        sink: &mut dyn FnMut(&[f32]) -> Result<(), E>,
    ) -> Result<Pushed, E> {
        let frames = (samples.len() / self.channels) as u64;
        if frames == 0 {
            return Ok(Pushed::Accepted);
        }
        if self.held.is_empty() {
            match target {
                None if !self.live => {
                    self.stats.unplaceable_frames += frames;
                    return Ok(Pushed::Unplaceable);
                }
                None => {}
                Some(target) if self.live => {
                    let error = target - self.cursor();
                    if error.abs() <= self.limits.tolerance {
                        self.place(Some(error), samples, limit, sink)?;
                        return Ok(Pushed::Accepted);
                    }
                }
                Some(_) => {}
            }
        }
        self.held.push_back(Held {
            target,
            samples: samples.to_vec(),
        });
        self.held_frames += frames;
        self.settle(false, limit, sink)?;
        Ok(Pushed::Accepted)
    }

    /// Guarantees `position() >= min(floor, limit)`: the clock, not the packets, drives the
    /// track. Call on every wake with the position the delivery window has passed.
    pub fn advance<E>(
        &mut self,
        floor: i64,
        limit: u64,
        sink: &mut dyn FnMut(&[f32]) -> Result<(), E>,
    ) -> Result<(), E> {
        let target = (floor.max(0) as u64).min(limit);
        if self.out >= target {
            return Ok(());
        }
        if let Some(onset) = self.held.iter().find_map(|held| held.target) {
            // The clock has passed the cursor, so silence belongs there whatever the held
            // stamps turn out to mean. Silence up to the held sound's own stamp decides
            // nothing about it; it then anchors as an onset. Stay short of the
            // resampler's look-ahead so a forced anchor does not clip the onset.
            let before = onset - 2 * self.resampler.lookahead_frames() as i64;
            self.pad_to((before.max(0) as u64).min(target), sink)?;
            if self.out >= target {
                return Ok(());
            }
        }
        // The floor has passed whatever is held: the stream stalled before confirming it.
        self.settle(true, limit, sink)?;
        self.pad_to(target, sink)
    }

    /// Decides everything held and pads so that exactly `end` frames exist. Sound beyond
    /// `end` stays in the resampler until [`Self::cut`] discards it.
    pub fn seal<E>(
        &mut self,
        end: u64,
        sink: &mut dyn FnMut(&[f32]) -> Result<(), E>,
    ) -> Result<(), E> {
        self.advance(end.min(i64::MAX as u64) as i64, end, sink)
    }

    /// Continues after a pause sealed at `position()`: buffered and held sound from before
    /// the pause is discarded and the next stamped packet anchors a new run.
    pub fn cut(&mut self) {
        self.fed = self.resampler.cut_input(self.limits.fade) as i64;
        self.held.clear();
        self.held_frames = 0;
        self.errors.clear();
        self.live = false;
    }

    fn error_of(&self, index: usize) -> Option<i64> {
        let before: usize = self
            .held
            .iter()
            .take(index)
            .map(|held| held.samples.len() / self.channels)
            .sum();
        self.held[index]
            .target
            .map(|target| target - self.cursor() - before as i64)
    }

    /// Error of the first stamped packet held, as if everything held were contiguous.
    fn first_error(&self) -> Option<i64> {
        (0..self.held.len()).find_map(|index| self.error_of(index))
    }

    fn settle<E>(
        &mut self,
        force: bool,
        limit: u64,
        sink: &mut dyn FnMut(&[f32]) -> Result<(), E>,
    ) -> Result<(), E> {
        let tolerance = self.limits.tolerance;
        while let Some(front) = self.held.front() {
            let frames = (front.samples.len() / self.channels) as u64;
            let forced = force || self.held_frames > self.limits.hold;
            if !self.live && front.target.is_none() {
                // No run to follow (or the sound it followed was trimmed away).
                self.held.pop_front();
                self.held_frames -= frames;
                self.stats.unplaceable_frames += frames;
                continue;
            }
            // A stampless packet waits for the next stamp: a hole may precede it.
            let Some(error) = self.first_error() else {
                if !forced {
                    return Ok(());
                }
                self.release(limit, sink)?;
                continue;
            };
            if !self.live && error < -tolerance {
                // Silence already covers this stamp: the sound came too late.
                // Nothing runs that it could be contiguous with, so it needs no vote.
                self.trim(error.unsigned_abs().min(frames));
                continue;
            }
            if self.live && error.abs() <= tolerance {
                self.release(limit, sink)?;
                continue;
            }
            let mut run = Vec::with_capacity(self.limits.confirm);
            let mut refuted = false;
            for index in 0..self.held.len() {
                let Some(next) = self.error_of(index) else {
                    continue;
                };
                if self.live && (next.abs() <= tolerance || (next > 0) != (error > 0)) {
                    refuted = true;
                    break;
                }
                run.push(next);
                if run.len() == self.limits.confirm {
                    break;
                }
            }
            if refuted {
                // The stamps did not stay shifted: jitter. Keep every frame where it is.
                self.stats.refuted += 1;
                self.release(limit, sink)?;
                continue;
            }
            let offset = if run.len() == self.limits.confirm {
                run.sort_unstable();
                run[run.len() / 2]
            } else if forced && self.live && run.len() < 2 {
                self.stats.forced += 1;
                if error < -(self.limits.hold as i64) {
                    // The stream stalled on one stamp far behind the cursor. Nothing
                    // follows that it could join, and it cannot belong here.
                    self.trim_from(self.first_stamped(), u64::MAX, 1);
                } else {
                    // One stamp against running sound is not evidence of a shift.
                    self.release(limit, sink)?;
                }
                continue;
            } else if forced {
                self.stats.forced += 1;
                run.into_iter()
                    .min_by_key(|error| error.abs())
                    .expect("a stamped packet is held")
            } else {
                return Ok(());
            };
            self.errors.clear();
            if offset > 0 {
                if self.live {
                    self.resampler
                        .fade_at_splice(offset as u64, self.limits.fade);
                }
                self.stats.gaps += 1;
                self.stats.gap_frames += offset as u64;
                if self.gap_log.len() < 16 {
                    self.gap_log
                        .push((self.cursor().max(0) as u64, offset as u64));
                }
                self.feed_zeros(offset as u64, limit, sink)?;
            } else if self.live {
                // The overlap starts at the first stamped packet: a stampless packet
                // held before it stays contiguous with the running sound.
                self.trim_from(self.first_stamped(), offset.unsigned_abs(), usize::MAX);
                self.resampler.fade_at_splice(0, self.limits.fade);
            } else {
                // The onset overlaps silence already written by at most the tolerance.
                self.trim(offset.unsigned_abs().min(tolerance as u64).min(frames));
            }
            if !self.live {
                // The onset is anchored: its first packet starts the run.
                self.release(limit, sink)?;
            }
        }
        Ok(())
    }

    /// Index of the first stamped packet held.
    fn first_stamped(&self) -> usize {
        self.held
            .iter()
            .position(|held| held.target.is_some())
            .unwrap_or(0)
    }

    /// Removes up to `frames` from the front of the held sound.
    fn trim(&mut self, frames: u64) {
        self.trim_from(0, frames, usize::MAX);
    }

    /// Removes up to `frames` frames, from at most `packets` packets, starting at the held
    /// packet `index`.
    fn trim_from(&mut self, index: usize, mut frames: u64, mut packets: usize) {
        while frames > 0
            && packets > 0
            && let Some(held) = self.held.get_mut(index)
        {
            let length = (held.samples.len() / self.channels) as u64;
            let drop = length.min(frames);
            if drop == length {
                self.held.remove(index);
            } else {
                held.samples.drain(..drop as usize * self.channels);
                if let Some(target) = &mut held.target {
                    *target += drop as i64;
                }
            }
            frames -= drop;
            packets -= 1;
            self.held_frames -= drop;
            self.stats.trimmed_frames += drop;
        }
    }

    fn release<E>(
        &mut self,
        limit: u64,
        sink: &mut dyn FnMut(&[f32]) -> Result<(), E>,
    ) -> Result<(), E> {
        if self.held.is_empty() {
            return Ok(());
        }
        let error = self.error_of(0);
        let Some(held) = self.held.pop_front() else {
            return Ok(());
        };
        self.held_frames -= (held.samples.len() / self.channels) as u64;
        self.place(error, &held.samples, limit, sink)
    }

    fn place<E>(
        &mut self,
        error: Option<i64>,
        samples: &[f32],
        limit: u64,
        sink: &mut dyn FnMut(&[f32]) -> Result<(), E>,
    ) -> Result<(), E> {
        self.live = true;
        self.stats.placed_frames += (samples.len() / self.channels) as u64;
        if let Some(error) = error {
            if self.errors.len() == ERROR_WINDOW {
                self.errors.pop_front();
            }
            self.errors.push_back(error);
            self.steer();
        }
        self.feed(samples, limit, sink)
    }

    /// Proportional correction on the median error, bounded by the slew limit. A constant
    /// drift of 100 ppm settles about ten frames from the stamps.
    fn steer(&mut self) {
        if self.errors.len() < STEER_AFTER {
            return;
        }
        let mut sorted: Vec<i64> = self.errors.iter().copied().collect();
        sorted.sort_unstable();
        let median = sorted[sorted.len() / 2] as f64;
        let rate = self.limits.chunk as f64 * 10.0;
        let correction = (median / (2.0 * rate)).clamp(-self.limits.slew, self.limits.slew);
        // A positive error means the sound would come out early: read the input slower.
        let _ = self
            .resampler
            .set_step(1.0 - correction, self.limits.chunk / 10);
    }

    fn pad_to<E>(
        &mut self,
        target: u64,
        sink: &mut dyn FnMut(&[f32]) -> Result<(), E>,
    ) -> Result<(), E> {
        if self.out >= target {
            return Ok(());
        }
        self.live = false;
        self.errors.clear();
        let before = self.out;
        while self.out < target {
            let frames = (target - self.out).min(self.limits.chunk);
            self.feed_zeros(frames, target, sink)?;
        }
        self.stats.floor_frames += self.out - before;
        Ok(())
    }

    fn feed_zeros<E>(
        &mut self,
        mut frames: u64,
        limit: u64,
        sink: &mut dyn FnMut(&[f32]) -> Result<(), E>,
    ) -> Result<(), E> {
        while frames > 0 {
            let chunk = frames.min(self.limits.chunk);
            let zeros = std::mem::take(&mut self.zeros);
            let result = self.feed(&zeros[..chunk as usize * self.channels], limit, sink);
            self.zeros = zeros;
            result?;
            frames -= chunk;
        }
        Ok(())
    }

    fn feed<E>(
        &mut self,
        samples: &[f32],
        limit: u64,
        sink: &mut dyn FnMut(&[f32]) -> Result<(), E>,
    ) -> Result<(), E> {
        self.scratch.clear();
        self.resampler
            .process_up_to(samples, limit.saturating_sub(self.out), &mut self.scratch);
        self.fed += (samples.len() / self.channels) as i64;
        if self.scratch.is_empty() {
            return Ok(());
        }
        self.out += (self.scratch.len() / self.channels) as u64;
        sink(&self.scratch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;
    const PACKET: usize = 480;
    /// One packet (10 ms) and the sync limit (20 ms), in frames.
    const ONE_PACKET: i64 = 480;
    const SYNC: f64 = 960.0;
    /// The filter's response at the edge of a sound, in frames of apparent position.
    const EDGE: f64 = 40.0;
    /// The ramp's slope: the left channel carries the frame's true position.
    const SLOPE: f64 = 1e-6;
    const NEVER: u64 = u64::MAX;

    /// Left: the true position as a ramp. Right: a constant, so a gain can be divided out.
    fn sound(true_position: i64, frames: usize) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| [((true_position + i as i64) as f64 * SLOPE) as f32, 1.0f32])
            .collect()
    }

    struct Capture {
        timeline: SampleTimeline,
        output: Vec<f32>,
    }

    impl Capture {
        fn new() -> Self {
            Self {
                timeline: SampleTimeline::new(2, RATE),
                output: Vec::new(),
            }
        }

        fn push(&mut self, target: Option<i64>, samples: &[f32], limit: u64) -> Pushed {
            let output = &mut self.output;
            self.timeline
                .push(target, samples, limit, &mut |pcm: &[f32]| {
                    output.extend_from_slice(pcm);
                    Ok::<(), ()>(())
                })
                .unwrap()
        }

        fn advance(&mut self, floor: i64, limit: u64) {
            let output = &mut self.output;
            self.timeline
                .advance(floor, limit, &mut |pcm: &[f32]| {
                    output.extend_from_slice(pcm);
                    Ok::<(), ()>(())
                })
                .unwrap();
        }

        fn seal(&mut self, end: u64) {
            let output = &mut self.output;
            self.timeline
                .seal(end, &mut |pcm: &[f32]| {
                    output.extend_from_slice(pcm);
                    Ok::<(), ()>(())
                })
                .unwrap();
            assert_eq!(self.timeline.position(), end);
            assert_eq!(self.output.len() as u64, end * 2);
        }

        /// (output position, true position) of every sounding frame. Dividing by the
        /// right channel removes the gain of a fade or of the filter's edge response.
        fn placed(&self) -> Vec<(usize, f64)> {
            self.output
                .as_chunks::<2>()
                .0
                .iter()
                .enumerate()
                .filter(|(_, frame)| frame[1] > 0.5)
                .map(|(at, frame)| (at, f64::from(frame[0]) / f64::from(frame[1]) / SLOPE))
                .collect()
        }

        /// The largest distance of a sounding frame from its true position.
        fn worst_error(&self) -> f64 {
            self.placed()
                .iter()
                .map(|&(at, truth)| (at as f64 - truth).abs())
                .fold(0.0, f64::max)
        }
    }

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn between(&mut self, low: i64, high: i64) -> i64 {
            low + (self.next() % (high - low + 1) as u64) as i64
        }
        fn chance(&mut self, percent: u64) -> bool {
            self.next() % 100 < percent
        }
    }

    #[test]
    fn a_steady_stream_is_placed_by_its_stamps_and_counts_every_frame() {
        let mut capture = Capture::new();
        capture.advance(2_800, NEVER);
        for i in 0..100i64 {
            let at = 4_800 + i * ONE_PACKET;
            capture.push(Some(at), &sound(at, PACKET), NEVER);
        }
        capture.seal(60_000);
        assert!(capture.worst_error() <= EDGE, "{}", capture.worst_error());
        let stats = capture.timeline.stats();
        assert_eq!(stats.placed_frames, 48_000);
        assert_eq!(stats.gaps, 1);
        assert!((1_900..=2_000).contains(&stats.gap_frames), "{stats:?}");
        assert_eq!(stats.trimmed_frames, 0);
        assert!(capture.output[..4_700 * 2].iter().all(|&s| s == 0.0));
        assert!(capture.output[52_900 * 2..].iter().all(|&s| s == 0.0));
    }

    /// The reviewer's replay: forty contiguous packets, six of them stamped 6 ms late. With
    /// a 4 ms rule each excursion became a hole and the track grew by 36 ms.
    #[test]
    fn isolated_stamp_excursions_insert_and_remove_nothing() {
        for excursion in [
            288i64, -288, 700, -700, 4_000, -4_000, 20_000, -20_000, -144_000,
        ] {
            let mut capture = Capture::new();
            capture.advance(1_000, NEVER);
            for i in 0..40i64 {
                let at = 4_800 + i * ONE_PACKET;
                let stamp = at + if i % 7 == 3 { excursion } else { 0 };
                capture.push(Some(stamp), &sound(at, PACKET), NEVER);
            }
            capture.seal(30_000);
            let stats = capture.timeline.stats();
            assert_eq!(
                (stats.gaps, stats.trimmed_frames, stats.placed_frames),
                (1, 0, 40 * 480),
                "excursion {excursion}: only the onset is anchored"
            );
            assert!(capture.worst_error() <= EDGE, "excursion {excursion}");
            let sounding = capture.placed().len();
            assert!(sounding.abs_diff(40 * 480) <= 4, "{sounding} frames");
        }
    }

    #[test]
    fn a_real_hole_is_confirmed_before_any_of_its_sound_is_written() {
        // Two packets, a 50 ms hole, then sound: all delivered in one burst.
        let mut capture = Capture::new();
        for at in [0, 480] {
            capture.push(Some(at), &sound(at, PACKET), NEVER);
        }
        let resumed = 960 + 2_400;
        for i in 0..2 {
            let at = resumed + i * ONE_PACKET;
            capture.push(Some(at), &sound(at, PACKET), NEVER);
            assert!(
                capture.placed().iter().all(|&(at, _)| at < 1_000),
                "sound after the hole was written before the hole was confirmed"
            );
        }
        for i in 2..10 {
            let at = resumed + i * ONE_PACKET;
            capture.push(Some(at), &sound(at, PACKET), NEVER);
        }
        capture.seal(10_000);
        assert!(capture.worst_error() <= EDGE, "{}", capture.worst_error());
        let stats = capture.timeline.stats();
        assert_eq!((stats.gaps, stats.gap_frames), (1, 2_400));
        assert_eq!(capture.timeline.gaps(), [(960, 2_400)]);
        let onset = capture
            .placed()
            .iter()
            .find(|&&(at, _)| at > 1_000)
            .unwrap()
            .0;
        // The splice fades in over 2 ms: half gain is reached 1 ms after the onset.
        assert!((onset as i64 - resumed - 48).abs() <= 4, "onset {onset}");
    }

    #[test]
    fn a_flagged_packet_between_two_stamped_ones_keeps_its_sound() {
        let mut capture = Capture::new();
        for i in 0..30i64 {
            let at = i * ONE_PACKET;
            let stamp = (i % 5 != 2).then_some(at);
            assert_eq!(
                capture.push(stamp, &sound(at, PACKET), NEVER),
                Pushed::Accepted
            );
        }
        capture.seal(30 * 480 + 480);
        let stats = capture.timeline.stats();
        assert_eq!(stats.placed_frames, 30 * 480);
        assert_eq!((stats.unplaceable_frames, stats.trimmed_frames), (0, 0));
        assert!(capture.worst_error() <= EDGE);
    }

    #[test]
    fn a_flagged_packet_after_a_hole_moves_with_the_sound_that_follows_it() {
        let mut capture = Capture::new();
        for i in 0..10i64 {
            capture.push(Some(i * ONE_PACKET), &sound(i * ONE_PACKET, PACKET), NEVER);
        }
        // A 40 ms hole, and the first packet after it carries no stamp.
        let resumed = 4_800 + 1_920;
        capture.push(None, &sound(resumed, PACKET), NEVER);
        for i in 1..10i64 {
            let at = resumed + i * ONE_PACKET;
            capture.push(Some(at), &sound(at, PACKET), NEVER);
        }
        capture.seal(20_000);
        assert!(capture.worst_error() <= EDGE, "{}", capture.worst_error());
        assert_eq!(capture.timeline.stats().gap_frames, 1_920);
    }

    #[test]
    fn stampless_sound_without_a_run_is_dropped_and_recovers_with_the_stamps() {
        let mut capture = Capture::new();
        for i in 0..100i64 {
            assert_eq!(
                capture.push(None, &sound(i * ONE_PACKET, PACKET), NEVER),
                Pushed::Unplaceable
            );
            capture.advance(i * ONE_PACKET - 2_880, NEVER);
        }
        assert_eq!(capture.timeline.position(), 99 * 480 - 2_880);
        assert!(capture.output.iter().all(|&s| s == 0.0));
        for i in 100..140i64 {
            let at = i * ONE_PACKET;
            capture.push(Some(at), &sound(at, PACKET), NEVER);
            capture.advance(at - 2_880, NEVER);
        }
        capture.seal(141 * 480);
        assert_eq!(capture.timeline.stats().placed_frames, 40 * 480);
        assert!(capture.worst_error() <= EDGE);
    }

    /// Re-check finding 1: stamps three seconds behind a cursor that silence already
    /// passed. The stale sound is trimmed and the silence keeps pace with the clock.
    #[test]
    fn stale_packets_are_trimmed_while_silence_keeps_advancing() {
        let mut capture = Capture::new();
        let window = 2_880;
        let mut now = 5 * 48_000i64;
        capture.advance(now - window, NEVER);
        for i in 0..300i64 {
            now += ONE_PACKET;
            let stale = now - 3 * 48_000 + i;
            capture.push(Some(stale), &sound(stale, PACKET), NEVER);
            capture.advance(now - window, NEVER);
            assert!(
                capture.timeline.position() as i64 >= now - window,
                "silence stalled behind stale packets"
            );
        }
        let stats = capture.timeline.stats();
        assert_eq!((stats.placed_frames, stats.trimmed_frames), (0, 300 * 480));
        assert!(capture.output.iter().all(|&s| s == 0.0));
    }

    /// The same stale input arriving while sound is running: it is confirmed as an overlap
    /// and removed, and the running sound stays where it was.
    #[test]
    fn a_stale_burst_inside_running_sound_is_removed() {
        let mut capture = Capture::new();
        for i in 0..20i64 {
            capture.push(Some(i * ONE_PACKET), &sound(i * ONE_PACKET, PACKET), NEVER);
        }
        for i in 0..6i64 {
            let old = i * ONE_PACKET - 48_000;
            capture.push(Some(old), &vec![-1.0; PACKET * 2], NEVER);
        }
        for i in 20..40i64 {
            capture.push(Some(i * ONE_PACKET), &sound(i * ONE_PACKET, PACKET), NEVER);
        }
        capture.seal(41 * 480);
        assert_eq!(capture.timeline.stats().trimmed_frames, 6 * 480);
        assert!(capture.output.iter().all(|&s| s > -0.5));
        assert!(capture.worst_error() <= EDGE, "{}", capture.worst_error());
    }

    /// A stampless packet held in front of a confirmed overlap is not what overlaps.
    #[test]
    fn an_overlap_is_trimmed_from_its_first_stamped_packet() {
        let mut capture = Capture::new();
        for i in 0..20i64 {
            capture.push(Some(i * ONE_PACKET), &sound(i * ONE_PACKET, PACKET), NEVER);
        }
        // Fresh sound without a stamp, then three stale packets, then the stream goes on.
        capture.push(None, &sound(20 * ONE_PACKET, PACKET), NEVER);
        for i in 0..3i64 {
            let old = i * ONE_PACKET - 48_000;
            capture.push(Some(old), &vec![-1.0; PACKET * 2], NEVER);
        }
        for i in 21..40i64 {
            capture.push(Some(i * ONE_PACKET), &sound(i * ONE_PACKET, PACKET), NEVER);
        }
        capture.seal(41 * 480);
        let stats = capture.timeline.stats();
        assert_eq!(
            (stats.trimmed_frames, stats.placed_frames),
            (3 * 480, 40 * 480)
        );
        assert!(
            capture.output.iter().all(|&s| s > -0.5),
            "stale sound placed"
        );
        assert!(capture.worst_error() <= EDGE, "{}", capture.worst_error());
    }

    #[test]
    fn sound_delivered_after_the_window_loses_only_the_overlap() {
        let mut capture = Capture::new();
        // Silence has reached 10,000 when sound stamped at 9,000 arrives.
        capture.advance(10_000, NEVER);
        for i in 0..20i64 {
            let at = 9_000 + i * ONE_PACKET;
            capture.push(Some(at), &sound(at, PACKET), NEVER);
        }
        capture.seal(20_000);
        assert!(capture.worst_error() <= EDGE, "{}", capture.worst_error());
        let stats = capture.timeline.stats();
        assert!((1_000..=1_064).contains(&stats.trimmed_frames), "{stats:?}");
        let first = capture.placed()[0].0;
        assert!((10_000..10_100).contains(&first), "{first}");
    }

    #[test]
    fn a_lone_onset_is_placed_when_the_floor_reaches_it_without_losing_its_start() {
        let mut capture = Capture::new();
        capture.advance(1_000, NEVER);
        capture.push(Some(5_000), &sound(5_000, PACKET), NEVER);
        // Nothing follows. Silence may approach the onset but not decide it early.
        capture.advance(4_000, NEVER);
        assert_eq!(capture.timeline.position(), 4_000);
        assert!(capture.placed().is_empty());
        capture.advance(9_000, NEVER);
        capture.seal(9_000);
        assert!(capture.worst_error() <= EDGE, "{}", capture.worst_error());
        let stats = capture.timeline.stats();
        assert_eq!((stats.trimmed_frames, stats.forced), (0, 1));
        let sounding = capture.placed().len();
        assert!(sounding.abs_diff(480) <= 2, "{sounding}");
    }

    #[test]
    fn a_cut_is_exact_and_discards_sound_from_before_the_resume() {
        let mut capture = Capture::new();
        let cut = 3 * 1024u64;
        for i in 0..10i64 {
            let at = i * ONE_PACKET;
            capture.push(Some(at), &sound(at, PACKET), cut);
        }
        capture.seal(cut);
        assert!(capture.placed().iter().all(|&(at, _)| at < cut as usize));
        capture.timeline.cut();
        // The active timeline continues at the cut; later sound starts 100 ms after it.
        let resumed = cut as i64 + 4_800;
        for i in 0..10i64 {
            let at = resumed + i * ONE_PACKET;
            capture.push(Some(at), &sound(at + 1_000_000, PACKET), NEVER);
        }
        capture.seal(cut + 12_000);
        let after: Vec<_> = capture
            .placed()
            .into_iter()
            .filter(|&(at, _)| at >= cut as usize)
            .collect();
        assert!(after.iter().all(|&(at, truth)| {
            at as i64 >= resumed - 2 && (at as f64 + 1_000_000.0 - truth).abs() <= EDGE
        }));
        assert!(after.len().abs_diff(4_800) <= 4, "{}", after.len());
    }

    #[test]
    fn clock_drift_is_slewed_without_a_splice() {
        for ppm in [-200.0f64, 200.0] {
            let mut capture = Capture::new();
            // Sixty seconds. The source makes `1 + ppm` frames for each stamped frame.
            let mut produced = 0i64;
            for _ in 0..6_000 {
                let stamp = (produced as f64 / (1.0 + ppm * 1e-6)).round() as i64;
                capture.push(Some(stamp), &sound(stamp, PACKET), NEVER);
                produced += ONE_PACKET;
            }
            let stats = capture.timeline.stats();
            assert_eq!((stats.gaps, stats.trimmed_frames), (0, 0), "{ppm} ppm");
            assert!(
                (capture.timeline.slew_ppm() - ppm).abs() < 60.0,
                "{ppm} ppm steered {}",
                capture.timeline.slew_ppm()
            );
            // The ramp restarts at each packet's stamp, so the error is the distance
            // from the stamped clock.
            assert!(capture.worst_error() <= 48.0, "{}", capture.worst_error());
        }
    }

    /// One simulated take: a source with drift, stamp jitter, isolated excursions, flagged
    /// packets, real holes, late and batched delivery and bursts of stale packets.
    fn simulate(seed: u64) {
        let mut rng = Rng(seed | 1);
        let mut capture = Capture::new();
        let window = 2_880i64; // 60 ms
        let drift = rng.between(-150, 150) as f64 * 1e-6;
        let end_wall = 20 * 48_000i64;
        // (arrival, target, true position, stale)
        let mut deliveries: Vec<(i64, Option<i64>, i64, bool)> = Vec::new();
        let mut source = rng.between(0, 20_000);
        let mut last_excursion = -100i64;
        let mut index = 0i64;
        let mut real_frames = 0u64;
        while source < end_wall - 48_000 {
            // A burst of sound, then a hole.
            let packets = rng.between(5, 400);
            let delay = rng.between(240, 1_400);
            let mut arrival = 0;
            for _ in 0..packets {
                if source >= end_wall - 48_000 {
                    break;
                }
                index += 1;
                let jitter = rng.between(-150, 150);
                let excursion = if index - last_excursion > 4 && rng.chance(4) {
                    last_excursion = index;
                    rng.between(500, 900) * if rng.chance(50) { 1 } else { -1 }
                } else {
                    0
                };
                let stamp = (!rng.chance(3)).then_some(source + jitter + excursion);
                arrival = source + ONE_PACKET + delay + rng.between(0, 200);
                deliveries.push((arrival, stamp, source, false));
                real_frames += PACKET as u64;
                // The source clock drifts against the stamps' clock.
                source += (PACKET as f64 * (1.0 + drift)).round() as i64;
            }
            if rng.chance(30) {
                // Stale input: old packets delivered again, a second behind the cursor.
                for k in 0..rng.between(4, 12) {
                    let old = source - 48_000 + k * ONE_PACKET;
                    deliveries.push((arrival + k, Some(old), old, true));
                }
                source += rng.between(14_400, 100_000);
            } else {
                source += rng.between(1_500, 100_000);
            }
        }
        deliveries.sort_by_key(|&(arrival, ..)| arrival);
        let mut deliveries: VecDeque<_> = deliveries.into();

        let mut now = 0i64;
        while now < end_wall {
            // The worker wakes within 10 ms and takes what has arrived, often in batches.
            now += rng.between(48, 480);
            while let Some(&(arrival, target, truth, stale)) = deliveries.front() {
                if arrival > now {
                    break;
                }
                deliveries.pop_front();
                let samples = if stale {
                    vec![-1.0; PACKET * 2]
                } else {
                    sound(truth, PACKET)
                };
                capture.push(target, &samples, NEVER);
            }
            capture.advance(now - window, NEVER);
            let position = capture.timeline.position() as i64;
            assert!(
                position >= now - window && position <= now + ONE_PACKET,
                "seed {seed}: {position} frames at wall {now}"
            );
        }
        let end = (end_wall as u64).next_multiple_of(1024);
        capture.seal(end);

        // Duration: the track is exactly the wall duration.
        assert_eq!(capture.output.len() as u64, end * 2, "seed {seed}");
        // Sync: every sounding frame is within 20 ms of where its source put it.
        let worst = capture.worst_error();
        assert!(worst <= SYNC, "seed {seed}: {worst:.0} frames off");
        // Stale sound never reaches the track.
        assert!(
            capture.output.iter().all(|&s| s > -0.5),
            "seed {seed}: stale sound was placed"
        );
        // The sound itself survives: jitter and flags cost nothing, a splice costs its
        // fades, and a stampless packet at an onset is the only sound that is dropped.
        let stats = capture.timeline.stats();
        let sounding = capture.placed().len() as u64;
        assert!(
            sounding * 100 >= real_frames * 97,
            "seed {seed}: {sounding} of {real_frames} frames sound, {stats:?}"
        );
    }

    #[test]
    fn random_jitter_gaps_and_overlaps_keep_duration_and_sync() {
        for seed in 1..=40u64 {
            simulate(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        }
    }

    #[test]
    fn jitter_alone_never_changes_the_frame_count() {
        for seed in 1..=20u64 {
            let mut rng = Rng(seed * 77 + 1);
            let mut capture = Capture::new();
            capture.advance(1_000, NEVER);
            for i in 0..2_000i64 {
                let at = 4_800 + i * ONE_PACKET;
                // Up to 4 ms of jitter on every stamp and isolated excursions of 20 ms.
                let jitter = rng.between(-192, 192)
                    + if i % 9 == 4 {
                        rng.between(-960, 960)
                    } else {
                        0
                    };
                capture.push(Some(at + jitter), &sound(at, PACKET), NEVER);
            }
            capture.seal(4_800 + 2_001 * 480);
            let stats = capture.timeline.stats();
            assert_eq!(
                (stats.gaps, stats.trimmed_frames, stats.placed_frames),
                (1, 0, 2_000 * 480),
                "seed {seed}: {stats:?}"
            );
            // The anchor is the median of three jittered stamps.
            assert!(capture.worst_error() <= SYNC, "{}", capture.worst_error());
        }
    }
}
