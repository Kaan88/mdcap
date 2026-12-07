//! Clock fit and drift controller: keeps the resampled sound on the QPC timeline.
//!
//! Model. The capture device reports packets stamped with a device frame position and a QPC
//! time. A *segment* is a run of packets whose device positions are contiguous. Within a
//! segment the controller fits `qpc = q0 + a + x * (1 / in_rate + c)` (`x` = device frames since
//! the segment's first packet) over a rolling 20 s window: the slope gives the device rate
//! against QPC, the line gives the QPC time of any device frame.
//!
//! The output timeline is QPC with paused wall time cut out: output frame `k` is due at
//! `T(k) = start_qpc + k / out_rate + paused`. The controller keeps the resampler's
//! `position()` (in resampler input frames) on the input frame whose fitted QPC time is
//! `T(next output)`, by steering the step: rate feed-forward from the fit plus a proportional
//! phase correction, both slew-limited, so the pitch never jumps.
//!
//! The controller tracks the resampler input itself: for each packet it returns a [`Feed`]
//! that says how many silent frames to feed before the packet, or how many of its leading
//! frames to drop, to place a new segment where its stamps say it belongs. The caller must feed
//! exactly that.

use std::collections::VecDeque;

use crate::resampler::{Resampler, StepOutOfRange};

/// QPC window of the rolling fit.
const FIT_WINDOW_S: f64 = 20.0;
/// The slope is fitted only once the window spans this long; before that the prior rate is
/// used and only the intercept is fitted.
const MIN_SLOPE_SPAN_S: f64 = 5.0;
/// The fit is recomputed at most this often (QPC seconds).
const REFIT_EVERY_S: f64 = 0.25;
/// Residual median (frames) over the last [`STEP_CHECK_S`] that restarts the fit (an offset
/// step in the stamps without a discontinuity).
const STEP_RESIDUAL_FRAMES: f64 = 48.0;
const STEP_CHECK_S: f64 = 0.25;
/// Phase error time constant (seconds of output).
const PHASE_TAU_S: f64 = 10.0;
/// Largest phase correction, relative to the nominal step.
const MAX_CORRECTION: f64 = 500e-6;
/// Largest fitted rate error accepted, relative (beyond it the fit is distrusted).
const MAX_RATE_ERROR: f64 = 2000e-6;
/// Largest change of the step per second of output, relative to the nominal step.
const MAX_SLEW_PER_S: f64 = 200e-6;
/// Time constant of the low-pass on the fitted rate (seconds of output).
const RATE_LP_S: f64 = 10.0;

/// One captured packet as the audio ring delivers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacketStamp {
    /// Device frame position of the packet's first frame.
    pub device_frame: u64,
    /// QPC time of the packet's first frame, in QPC ticks.
    pub qpc: i64,
    /// Number of frames in the packet.
    pub frames: u32,
    /// The device flagged a discontinuity (`AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY`).
    pub discontinuity: bool,
}

/// What the ring delivers, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockInput {
    Packet(PacketStamp),
    /// The stream restarted (device reopened, format change): the next packet starts a new
    /// segment whatever its position.
    SegmentBreak,
}

/// How to feed a packet into the resampler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feed {
    /// Feed `silence` zero frames, then the packet without its first `skip` frames. When `skip`
    /// is at least the packet length, feed nothing of it.
    Frames { silence: u64, skip: u64 },
    /// Do not feed the packet (paused, or no packet expected).
    Drop,
}

/// Something whose step can be steered: the resampler, or a model of it in tests.
pub trait Steerable {
    fn position(&self) -> f64;
    fn step(&self) -> f64;
    fn set_step(&mut self, target: f64, over_output_frames: u64) -> Result<(), StepOutOfRange>;
}

impl Steerable for Resampler {
    fn position(&self) -> f64 {
        Resampler::position(self)
    }
    fn step(&self) -> f64 {
        Resampler::step(self)
    }
    fn set_step(&mut self, target: f64, over: u64) -> Result<(), StepOutOfRange> {
        Resampler::set_step(self, target, over)
    }
}

#[derive(Debug, Clone, Copy)]
struct Point {
    x: f64, // device frames since segment start
    y: f64, // qpc seconds since segment start minus x / in_rate
}

#[derive(Debug)]
struct Segment {
    d0: u64,
    q0: i64,
    /// Resampler input index of device frame `d0`.
    i0: f64,
    next_device: u64,
    points: VecDeque<Point>,
    /// Fit `y = a + c x`.
    a: f64,
    c: f64,
    /// Slope used until the slope itself is fitted.
    prior: f64,
    slope_fitted: bool,
    last_fit_y: f64,
    /// Fit restarts after an offset step in the stamps.
    restarts: u32,
}

/// The clock fit and rate controller for one capture stream.
#[derive(Debug)]
pub struct DriftController {
    in_rate: f64,
    out_rate: f64,
    ticks: f64,
    nominal: f64,
    /// Output frame 0 is due at this QPC tick.
    start_qpc: i64,
    /// Total paused QPC ticks.
    paused_ticks: i64,
    paused_at: Option<i64>,
    break_pending: bool,
    seg: Option<Segment>,
    /// Prior for `c` (relative rate term) used before the slope is fitted.
    c_prior: f64,
    /// Input frames handed to the resampler so far (as planned by `Feed`).
    fed: u64,
    /// Output frame at the previous `steer`.
    last_steer: Option<u64>,
    /// Low-passed fitted rate (device frames per QPC second over `in_rate`).
    rate_lp: Option<f64>,
    segments: u32,
    /// Leading frames still to drop from coming packets (a segment placed before what was fed).
    pending_skip: u64,
}

impl DriftController {
    /// `in_rate`/`out_rate` in Hz, `qpc_ticks_per_second` (QPC frequency of the stamps), and the
    /// QPC tick at which output frame 0 is due (the common start gate).
    pub fn new(in_rate: f64, out_rate: f64, qpc_ticks_per_second: i64, start_qpc: i64) -> Self {
        assert!(in_rate > 0.0 && out_rate > 0.0 && qpc_ticks_per_second > 0);
        Self {
            in_rate,
            out_rate,
            ticks: qpc_ticks_per_second as f64,
            nominal: in_rate / out_rate,
            start_qpc,
            paused_ticks: 0,
            paused_at: None,
            break_pending: false,
            seg: None,
            c_prior: 0.0,
            fed: 0,
            last_steer: None,
            rate_lp: None,
            segments: 0,
            pending_skip: 0,
        }
    }

    /// The nominal resampler step (`in_rate / out_rate`).
    pub fn nominal_step(&self) -> f64 {
        self.nominal
    }

    /// Input frames handed to the resampler so far.
    pub fn fed(&self) -> u64 {
        self.fed
    }

    /// Segments started so far (first one included).
    pub fn segments(&self) -> u32 {
        self.segments
    }

    /// Fit restarts in the current segment after an offset step in the stamps.
    pub fn fit_restarts(&self) -> u32 {
        self.seg.as_ref().map_or(0, |s| s.restarts)
    }

    /// Fitted device rate error against QPC, in ppm (positive: device runs fast).
    pub fn rate_error_ppm(&self) -> f64 {
        let c = self.seg.as_ref().map_or(self.c_prior, |s| s.c);
        // device frames per QPC second = 1 / (1/in + c)
        (1.0 / (1.0 / self.in_rate + c) / self.in_rate - 1.0) * 1e6
    }

    /// Pause at QPC tick `qpc`: packets are dropped until `resume`, and the paused span is cut
    /// out of the timeline (it is never fitted).
    pub fn pause(&mut self, qpc: i64) {
        if self.paused_at.is_none() {
            self.paused_at = Some(qpc);
        }
    }

    /// Resume at QPC tick `qpc`; the next packet starts a new segment.
    pub fn resume(&mut self, qpc: i64) {
        if let Some(p) = self.paused_at.take() {
            self.paused_ticks += (qpc - p).max(0);
            self.break_pending = true;
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused_at.is_some()
    }

    /// Takes the next ring input and, for a packet, says how to feed it. `position` is the
    /// resampler's current `position()` and `next_output` the index of the next output frame
    /// it will produce (both used only to place a new segment).
    pub fn push(&mut self, input: ClockInput, position: f64, next_output: u64) -> Feed {
        let p = match input {
            ClockInput::SegmentBreak => {
                self.break_pending = true;
                return Feed::Drop;
            }
            ClockInput::Packet(p) => p,
        };
        if self.paused_at.is_some_and(|at| p.qpc >= at) {
            return Feed::Drop;
        }
        let contiguous = self.seg.as_ref().is_some_and(|s| s.next_device == p.device_frame);
        if self.break_pending || p.discontinuity || !contiguous {
            self.start_segment(p, position, next_output)
        } else {
            self.add_point(p);
            let skip = self.feed_packet(p.frames as u64, 0);
            Feed::Frames { silence: 0, skip }
        }
    }

    fn due_qpc_s(&self, k: u64) -> f64 {
        (self.start_qpc + self.paused_ticks) as f64 / self.ticks + k as f64 / self.out_rate
    }

    fn start_segment(&mut self, p: PacketStamp, position: f64, next_output: u64) -> Feed {
        self.break_pending = false;
        if let Some(s) = self.seg.as_ref().filter(|s| s.slope_fitted) {
            self.c_prior = s.c;
        }
        self.segments += 1;
        // Input index where the packet's first frame belongs: the next output reads `position`
        // and is due at `due_qpc_s(next_output)`.
        let late_s = p.qpc as f64 / self.ticks - self.due_qpc_s(next_output);
        // May be negative: sound from before the start gate is skipped.
        let want = (position + late_s * self.in_rate).round() as i64;
        let fed = self.fed as i64;
        let (silence, skip) =
            if want >= fed { ((want - fed) as u64, 0) } else { (0, (fed - want) as u64) };
        self.pending_skip = 0;
        self.seg = Some(Segment {
            d0: p.device_frame,
            q0: p.qpc,
            i0: want as f64,
            next_device: p.device_frame,
            points: VecDeque::new(),
            a: 0.0,
            c: self.c_prior,
            prior: self.c_prior,
            slope_fitted: false,
            last_fit_y: f64::NEG_INFINITY,
            restarts: 0,
        });
        self.add_point(p);
        self.fed += silence;
        let skip = self.feed_packet(p.frames as u64, skip);
        Feed::Frames { silence, skip }
    }

    /// Accounts a packet fed with `skip` leading frames dropped (a surplus carries to later
    /// packets); returns the frames to drop from this one.
    fn feed_packet(&mut self, frames: u64, skip: u64) -> u64 {
        let skip = skip + std::mem::take(&mut self.pending_skip);
        self.fed += frames.saturating_sub(skip);
        self.pending_skip = skip.saturating_sub(frames);
        skip.min(frames)
    }

    fn add_point(&mut self, p: PacketStamp) {
        let in_rate = self.in_rate;
        let ticks = self.ticks;
        let s = self.seg.as_mut().expect("segment");
        let x = (p.device_frame - s.d0) as f64;
        let y = (p.qpc - s.q0) as f64 / ticks - x / in_rate;
        s.next_device = p.device_frame + p.frames as u64;
        s.points.push_back(Point { x, y });
        let ty = y + x / in_rate;
        while s.points.front().is_some_and(|f| ty - (f.y + f.x / in_rate) > FIT_WINDOW_S) {
            s.points.pop_front();
        }
        if ty - s.last_fit_y >= REFIT_EVERY_S || s.points.len() <= 32 {
            s.last_fit_y = ty;
            if s.offset_stepped(in_rate) {
                // An offset step in the stamps without a discontinuity: restart the fit on the
                // recent points, keeping the rate.
                if s.slope_fitted {
                    s.prior = s.c;
                }
                s.slope_fitted = false;
                s.points.retain(|f| ty - (f.y + f.x / in_rate) <= STEP_CHECK_S);
                s.restarts += 1;
            }
            s.fit(in_rate);
        }
    }


    /// Steers the resampler's step so its position follows the fitted clock. Call after each
    /// batch of output; `next_output` is the index of the next output frame.
    pub fn steer(&mut self, r: &mut impl Steerable, next_output: u64) {
        let elapsed = match self.last_steer.replace(next_output) {
            Some(prev) => next_output.saturating_sub(prev),
            None => 0,
        };
        let Some(err) = self.phase_error(r.position(), next_output) else {
            return;
        };
        if self.paused_at.is_some() {
            return;
        }
        let s = self.seg.as_ref().expect("segment");
        let rate = (1.0 / (1.0 / self.in_rate + s.c)) / self.in_rate; // device/QPC, relative
        let rate = rate.clamp(1.0 - MAX_RATE_ERROR, 1.0 + MAX_RATE_ERROR);
        // Low-pass the fitted rate so refits do not wobble the pitch.
        let smooth = match self.rate_lp {
            Some(lp) => {
                let alpha = (elapsed as f64 / (RATE_LP_S * self.out_rate)).min(1.0);
                lp + (rate - lp) * alpha
            }
            None => rate,
        };
        self.rate_lp = Some(smooth);
        let ff = self.nominal * smooth;
        let tau = PHASE_TAU_S * self.out_rate;
        let corr = (-err / tau).clamp(-MAX_CORRECTION * self.nominal, MAX_CORRECTION * self.nominal);
        let want = ff + corr;
        let cur = r.step();
        let max_delta = MAX_SLEW_PER_S * self.nominal * elapsed as f64 / self.out_rate;
        let target = cur + (want - cur).clamp(-max_delta, max_delta);
        let ramp = elapsed.max(1);
        // Within 1% by construction; ignore the error rather than jump.
        let _ = r.set_step(target, ramp);
    }

    /// Phase error in input frames: `position` minus the input frame due at the next output
    /// (positive: the resampler is ahead, reading sound captured later than due). `None`
    /// before the first segment.
    pub fn phase_error(&self, position: f64, next_output: u64) -> Option<f64> {
        let s = self.seg.as_ref()?;
        let t = self.due_qpc_s(next_output) - s.q0 as f64 / self.ticks;
        let x = (t - s.a) / (1.0 / self.in_rate + s.c);
        Some(position - (s.i0 + x))
    }
}

impl Segment {
    fn x_span(&self) -> f64 {
        match (self.points.front(), self.points.back()) {
            (Some(f), Some(b)) => b.x - f.x,
            _ => 0.0,
        }
    }

    /// The median residual (frames) of the last `STEP_CHECK_S` is beyond the threshold.
    fn offset_stepped(&self, in_rate: f64) -> bool {
        if self.points.len() < 16 || self.x_span() < 2.0 * STEP_CHECK_S * in_rate {
            return false;
        }
        let last = self.points.back().unwrap().x;
        let mut r: Vec<f64> = self
            .points
            .iter()
            .rev()
            .take_while(|p| last - p.x <= STEP_CHECK_S * in_rate)
            .map(|p| (p.y - (self.a + self.c * p.x)) * in_rate)
            .collect();
        if r.len() < 4 {
            return false;
        }
        r.sort_by(f64::total_cmp);
        r[r.len() / 2].abs() > STEP_RESIDUAL_FRAMES
    }

    fn fit(&mut self, in_rate: f64) {
        let n = self.points.len() as f64;
        if n == 0.0 {
            return;
        }
        let x0 = self.points[0].x;
        if self.x_span() >= MIN_SLOPE_SPAN_S * in_rate && self.points.len() >= 2 {
            let (mut sx, mut sy) = (0.0, 0.0);
            for p in &self.points {
                sx += p.x - x0;
                sy += p.y;
            }
            let (mx, my) = (sx / n, sy / n);
            let (mut sxx, mut sxy) = (0.0, 0.0);
            for p in &self.points {
                let dx = p.x - x0 - mx;
                sxx += dx * dx;
                sxy += dx * (p.y - my);
            }
            let c = sxy / sxx;
            if (c * in_rate).abs() <= MAX_RATE_ERROR {
                self.c = c;
                self.a = my - c * (mx + x0);
                self.slope_fitted = true;
                return;
            }
        }
        // Intercept only, slope from the prior.
        self.c = self.prior;
        self.slope_fitted = false;
        let prior = self.prior;
        let mut ys: Vec<f64> = self.points.iter().map(|p| p.y - prior * p.x).collect();
        ys.sort_by(f64::total_cmp);
        self.a = ys[ys.len() / 2];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f64 = 48_000.0;
    const TICKS: i64 = 10_000_000;
    const PACKET: u32 = 480;
    /// The resampler's look-ahead at a step of one.
    const LOOKAHEAD: i64 = 32;
    const MAX_SLEW_PER_FRAME: f64 = MAX_SLEW_PER_S / RATE * 1.000_001;

    /// The resampler's position and step arithmetic, without the filter.
    struct Model {
        ipos: i64,
        frac: f64,
        step: f64,
        target: f64,
        slew: f64,
        max_slew: f64,
    }

    impl Model {
        fn new() -> Self {
            Self { ipos: 0, frac: 0.0, step: 1.0, target: 1.0, slew: 0.0, max_slew: 0.0 }
        }
        fn advance(&mut self) {
            self.frac += self.step;
            let carry = self.frac.floor();
            self.ipos += carry as i64;
            self.frac -= carry;
            if self.slew != 0.0 {
                self.step += self.slew;
                if (self.slew > 0.0 && self.step >= self.target)
                    || (self.slew < 0.0 && self.step <= self.target)
                {
                    self.step = self.target;
                    self.slew = 0.0;
                }
            }
        }
    }

    impl Steerable for Model {
        fn position(&self) -> f64 {
            self.ipos as f64 + self.frac
        }
        fn step(&self) -> f64 {
            self.step
        }
        fn set_step(&mut self, target: f64, over: u64) -> Result<(), StepOutOfRange> {
            if (target - 1.0).abs() > 0.01 {
                return Err(StepOutOfRange);
            }
            if target != self.step {
                let rate =
                    if over == 0 { f64::INFINITY } else { (target - self.step).abs() / over as f64 };
                self.max_slew = self.max_slew.max(rate);
            }
            self.target = target;
            if over == 0 {
                self.step = target;
                self.slew = 0.0;
            } else {
                self.slew = (target - self.step) / over as f64;
            }
            Ok(())
        }
    }

    /// A simulated device (rate `1 + ppm`, stamp jitter of +-40 frames) feeding the controller.
    struct Sim {
        ctl: DriftController,
        r: Model,
        fd: f64,
        start_s: f64,
        t_base: f64,
        j: u64,
        dev_extra: i64,
        offset_s: f64,
        rng: u64,
        fed: u64,
        next_out: u64,
        /// Input index and true time of the last packet's first frame.
        map: (f64, f64),
        paused_s: f64,
        pause_at: Option<f64>,
        last_feed: Feed,
    }

    impl Sim {
        fn new(ppm: f64, start_s: f64, first_s: f64) -> Self {
            Self {
                ctl: DriftController::new(RATE, RATE, TICKS, (start_s * TICKS as f64) as i64),
                r: Model::new(),
                fd: RATE * (1.0 + ppm * 1e-6),
                start_s,
                t_base: first_s,
                j: 0,
                dev_extra: 0,
                offset_s: 0.0,
                rng: 0x9E37_79B9_7F4A_7C15,
                fed: 0,
                next_out: 0,
                map: (0.0, 0.0),
                paused_s: 0.0,
                pause_at: None,
                last_feed: Feed::Drop,
            }
        }

        fn jitter_frames(&mut self) -> f64 {
            self.rng = self
                .rng
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((self.rng >> 11) as f64 / (1u64 << 53) as f64) * 80.0 - 40.0
        }

        fn now(&self) -> f64 {
            self.t_base + (PACKET as u64 * self.j) as f64 / self.fd + self.offset_s
        }

        fn qpc(t: f64) -> i64 {
            (t * TICKS as f64).round() as i64
        }

        /// Pauses between the last packet and the next (stamp jitter is under 1 ms).
        fn pause(&mut self) {
            let t = self.now() - 0.001;
            self.ctl.pause(Self::qpc(t));
            self.pause_at = Some(t);
        }

        fn resume(&mut self) {
            let t = self.now();
            self.ctl.resume(Self::qpc(t));
            let p = self.pause_at.take().unwrap();
            self.paused_s += (Self::qpc(t) - Self::qpc(p)) as f64 / TICKS as f64;
        }

        /// One packet: push, feed, produce, steer.
        fn packet(&mut self, discontinuity: bool) {
            let t = self.now();
            let jit = self.jitter_frames();
            let stamp = PacketStamp {
                device_frame: (PACKET as i64 * self.j as i64 + self.dev_extra) as u64,
                qpc: Self::qpc(t + jit / RATE),
                frames: PACKET,
                discontinuity,
            };
            self.j += 1;
            let feed = self.ctl.push(ClockInput::Packet(stamp), self.r.position(), self.next_out);
            self.last_feed = feed;
            if let Feed::Frames { silence, skip } = feed {
                let idx0 = self.fed as f64 + silence as f64 - skip as f64;
                self.fed += silence + PACKET as u64 - skip;
                self.map = (idx0, t);
                assert_eq!(self.fed, self.ctl.fed());
            }
            while self.r.ipos + LOOKAHEAD < self.fed as i64 {
                self.r.advance();
                self.next_out += 1;
            }
            self.ctl.steer(&mut self.r, self.next_out);
        }

        /// True phase error (frames) of the next output against its due time.
        fn error(&self) -> f64 {
            let true_t = self.map.1 + (self.r.position() - self.map.0) / self.fd;
            let due = self.start_s + self.paused_s + self.next_out as f64 / RATE;
            (true_t - due) * RATE
        }

        fn run(&mut self, seconds: f64, mut each: impl FnMut(&mut Sim)) {
            let end = self.now() + seconds;
            while self.now() < end {
                self.packet(false);
                each(self);
            }
        }
    }

    fn settle_and_check(sim: &mut Sim, settle_s: f64, check_s: f64, bound: f64) {
        sim.run(settle_s, |_| {});
        let mut worst = 0f64;
        sim.run(check_s, |s| worst = worst.max(s.error().abs()));
        assert!(worst <= bound, "phase error {worst} frames over {bound}");
    }

    #[test]
    fn drift_200ppm_each_polarity_for_two_hours() {
        for ppm in [200.0, -200.0] {
            let mut sim = Sim::new(ppm, 1.0, 1.003);
            // Within the plan's budget from 60 s on.
            settle_and_check(&mut sim, 60.0, 3600.0, 12.0);
            // Second hour: no limit cycle, the step sits on the device rate.
            let (mut lo, mut hi, mut worst) = (f64::MAX, f64::MIN, 0f64);
            sim.run(3600.0, |s| {
                lo = lo.min(s.r.step());
                hi = hi.max(s.r.step());
                worst = worst.max(s.error().abs());
            });
            let want = 1.0 + ppm * 1e-6;
            assert!(worst <= 12.0, "{ppm}: {worst}");
            eprintln!("{ppm} ppm: step {:.2}..{:.2} ppm, worst {worst:.2} frames, fit {:.2} ppm",
                (lo - 1.0) * 1e6, (hi - 1.0) * 1e6, sim.ctl.rate_error_ppm());
            assert!((lo - want).abs() < 10e-6 && (hi - want).abs() < 10e-6, "{ppm}: {lo} {hi}");
            assert!((sim.ctl.rate_error_ppm() - ppm).abs() < 6.0, "{}", sim.ctl.rate_error_ppm());
            assert!(sim.r.max_slew <= MAX_SLEW_PER_FRAME, "slew {}", sim.r.max_slew);
            assert_eq!(sim.ctl.segments(), 1);
        }
    }

    #[test]
    fn offset_steps_of_96_frames_are_followed_smoothly() {
        for (ppm, jump) in [(200.0, 96.0), (-200.0, -96.0), (200.0, -96.0), (0.0, 96.0)] {
            let mut sim = Sim::new(ppm, 1.0, 1.003);
            settle_and_check(&mut sim, 60.0, 540.0, 12.0);
            sim.offset_s += jump / RATE;
            settle_and_check(&mut sim, 60.0, 600.0, 12.0);
            assert!(sim.ctl.fit_restarts() >= 1);
            assert_eq!(sim.ctl.segments(), 1);
            assert!(sim.r.max_slew <= MAX_SLEW_PER_FRAME, "slew {}", sim.r.max_slew);
        }
    }

    #[test]
    fn discontinuity_starts_a_segment_and_fills_the_hole() {
        let mut sim = Sim::new(150.0, 1.0, 1.003);
        settle_and_check(&mut sim, 60.0, 240.0, 12.0);

        // A hole: the device delivered nothing for 0.5 s, then a flagged packet.
        sim.j += 50;
        sim.packet(true);
        let Feed::Frames { silence, skip } = sim.last_feed else { panic!() };
        assert_eq!(skip, 0);
        assert!((silence as f64 - 24_000.0).abs() < 100.0, "silence {silence}");
        assert_eq!(sim.ctl.segments(), 2);
        settle_and_check(&mut sim, 60.0, 120.0, 12.0);

        // A flagged position jump of 2,000 frames with time running on: no hole in time.
        sim.dev_extra += 2000;
        sim.packet(true);
        let Feed::Frames { silence, .. } = sim.last_feed else { panic!() };
        assert!(silence < 100, "silence {silence}");
        assert_eq!(sim.ctl.segments(), 3);
        settle_and_check(&mut sim, 60.0, 120.0, 12.0);

        // A backward position without a flag also starts a segment.
        sim.dev_extra -= 960;
        sim.packet(false);
        assert_eq!(sim.ctl.segments(), 4);
        settle_and_check(&mut sim, 60.0, 60.0, 12.0);

        // A segment break from the ring.
        sim.ctl.push(ClockInput::SegmentBreak, sim.r.position(), sim.next_out);
        sim.packet(false);
        assert_eq!(sim.ctl.segments(), 5);
        settle_and_check(&mut sim, 60.0, 60.0, 12.0);
        assert!(sim.r.max_slew <= MAX_SLEW_PER_FRAME);
    }

    #[test]
    fn pause_gap_is_not_fitted() {
        let mut sim = Sim::new(-200.0, 1.0, 1.003);
        settle_and_check(&mut sim, 60.0, 240.0, 12.0);
        sim.pause();
        let out_at_pause = sim.next_out;
        sim.run(30.0, |s| assert_eq!(s.last_feed, Feed::Drop));
        assert_eq!(sim.next_out, out_at_pause);
        sim.resume();
        sim.packet(false);
        assert_eq!(sim.ctl.segments(), 2);
        // Placed by its stamp right away (within the stamp jitter), then held to budget.
        let mut worst = 0f64;
        sim.run(10.0, |s| worst = worst.max(s.error().abs()));
        assert!(worst < 48.0, "{worst}");
        // The fitted rate never saw the 30 s gap.
        assert!((sim.ctl.rate_error_ppm() + 200.0).abs() < 6.0, "{}", sim.ctl.rate_error_ppm());
        settle_and_check(&mut sim, 50.0, 300.0, 12.0);
        assert!(sim.r.max_slew <= MAX_SLEW_PER_FRAME);
    }

    #[test]
    fn start_gate_skips_early_sound_and_pads_late_sound() {
        // Sound starts 0.1 s before the gate: its first 4,800 frames are dropped.
        let mut sim = Sim::new(0.0, 1.0, 0.9);
        let mut skipped = 0;
        sim.run(1.0, |s| {
            if let Feed::Frames { skip, .. } = s.last_feed {
                skipped += skip;
            }
        });
        assert!((skipped as f64 - 4800.0).abs() < 50.0, "{skipped}");
        settle_and_check(&mut sim, 60.0, 30.0, 12.0);

        // Sound starts 0.1 s after the gate: 4,800 silent frames lead.
        let mut sim = Sim::new(0.0, 1.0, 1.1);
        sim.packet(false);
        let Feed::Frames { silence, skip } = sim.last_feed else { panic!() };
        assert_eq!(skip, 0);
        assert!((silence as f64 - 4800.0).abs() < 50.0, "{silence}");
    }

    #[test]
    fn steers_the_real_resampler() {
        let mut ctl = DriftController::new(RATE, RATE, TICKS, TICKS);
        let mut r = Resampler::new(1, 1.0);
        let fd = RATE * (1.0 + 200e-6);
        let mut out = Vec::new();
        let mut produced = 0u64;
        let input = vec![0f32; PACKET as usize];
        let mut fed = 0u64;
        let mut worst = 0f64;
        for j in 0..9000u64 {
            let t = 1.0 + (PACKET as u64 * j) as f64 / fd;
            let p = PacketStamp {
                device_frame: PACKET as u64 * j,
                qpc: (t * TICKS as f64).round() as i64,
                frames: PACKET,
                discontinuity: j == 0,
            };
            let Feed::Frames { silence, skip } =
                ctl.push(ClockInput::Packet(p), r.position(), produced)
            else {
                panic!()
            };
            let map = (fed as f64 + silence as f64 - skip as f64, t);
            fed += silence + PACKET as u64 - skip;
            out.clear();
            r.process(&vec![0f32; silence as usize], &mut out);
            r.process(&input[skip as usize..], &mut out);
            produced += out.len() as u64;
            ctl.steer(&mut r, produced);
            if j >= 6000 {
                let true_t = map.1 + (r.position() - map.0) / fd;
                let due = 1.0 + produced as f64 / RATE;
                worst = worst.max(((true_t - due) * RATE).abs());
            }
        }
        assert!(worst <= 12.0, "{worst}");
        assert!((r.step() - 1.0002).abs() < 10e-6, "{}", r.step());
    }
}
