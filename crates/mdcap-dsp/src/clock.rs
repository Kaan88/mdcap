//! Clock fit and drift controller: keeps the resampled sound on the QPC timeline.
//!
//! Model. The capture device reports packets stamped with a device frame position and a QPC
//! time. A *segment* is a run of packets on one device clock. Within a segment the controller
//! fits `qpc = q0 + a + x * (1 / in_rate + c)` (`x` = device frames since the segment's first
//! packet) over a rolling 20 s window: the slope gives the device rate against QPC, the line
//! gives the QPC time of any device frame. Device frame `d` of a segment sits at resampler input
//! index `i0 + (d - d0)`: holes of dropped device frames inside a segment are filled with exactly
//! that many silent frames, so the fit survives them.
//!
//! The output timeline is QPC with paused wall time cut out: output frame `k` is due at
//! [`DriftController::due_qpc`]`(k) = start_qpc + k / out_rate + paused`. The controller keeps
//! the resampler's `position()` (in resampler input frames) on the input frame whose fitted QPC
//! time is the due time of the next output, by steering the step: low-passed rate feed-forward
//! from the fit plus a proportional phase correction, both slew-limited, so the pitch never
//! jumps.
//!
//! The controller tracks the resampler input itself: for each packet it returns a [`Feed`]
//! that says how many silent frames to feed before the packet, or how many of its leading
//! frames to drop, to place it where its stamps say it belongs. The caller must feed exactly
//! that. Feed large silence counts in chunks of at most 100 ms, draining output between
//! chunks. [`DriftController::silence_until`] already returns at most 100 ms per call.
//!
//! Accuracy. In the steady-state white-jitter tests, phase stays within 12 output frames.
//! A slow wander of the stamps themselves (correlated jitter) passes into the phase like clock
//! wander. With a ±20-frame wander (larger than the ±13 seen in the S5 traces), the error stays
//! within 32 frames over hours.
//!
//! Pausing. R16 pauses at the end `B` of a whole AAC block: [`DriftController::pause_at_output`]
//! `(B)` pauses the timeline at `due_qpc(B)`. Produce frames before `B` with
//! [`Resampler::process_up_to`], using [`DriftController::pad_for_output`] if input runs short.
//! [`DriftController::resume`] cuts the buffered PCM at the output cursor and makes frame `B`
//! due at the same instant the video restarts.

use std::collections::VecDeque;
use std::ops::Range;

use crate::resampler::{Resampler, StepOutOfRange};

/// QPC window of the rolling fit.
const FIT_WINDOW_S: f64 = 20.0;
/// The slope is fitted only once the window spans this long; before that the prior rate is
/// used and only the intercept is fitted.
const MIN_SLOPE_SPAN_S: f64 = 5.0;
/// The fit is recomputed at most this often (QPC seconds).
const REFIT_EVERY_S: f64 = 0.25;
/// Residual median (frames) over the last [`STEP_CHECK_S`] that restarts the fit (an offset
/// step in the stamps within a segment). Checked only once the slope is fitted, so a rate far
/// from the prior cannot look like a step.
const STEP_RESIDUAL_FRAMES: f64 = 48.0;
const STEP_CHECK_S: f64 = 0.25;
/// A forward position gap whose stamp is within this of the fitted line is a hole of dropped
/// device frames on the same clock (same rule as the ring's `phase_consistent`).
const PHASE_CONSISTENT_S: f64 = 0.004;
/// Longest hole filled with silence inside a segment; a longer gap starts a new segment.
const MAX_HOLE_S: f64 = 10.0;
/// Without a stamp, only a short gap of at most three packet lengths is a hole.
const MAX_STAMPLESS_HOLE_PACKETS: u64 = 3;
/// A new segment whose placement is off by at most this many input frames is fed right after
/// what was fed; the phase loop absorbs the difference instead of a splice.
const NEW_SEGMENT_DEADBAND: i64 = 48;
/// Largest piece of silence `silence_until` hands out per call.
const SILENCE_CHUNK_S: f64 = 0.1;
/// After a fit restart, splice phase errors above the recorder's 20 ms sync budget.
const SPLICE_PHASE_S: f64 = 0.020;
/// Fade duration at a splice or pause cut.
const SPLICE_FADE_S: f64 = 0.002;
/// Phase error time constant (seconds of output).
const PHASE_TAU_S: f64 = 10.0;
/// Largest phase correction, relative to the nominal step.
const MAX_CORRECTION: f64 = 500e-6;
/// Largest fitted rate error accepted, relative (beyond it the fit is rejected and flagged).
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
    /// QPC time of the packet's first frame, in QPC ticks; `None` when the packet came without
    /// a usable stamp (it is fed by position and adds no fit point).
    pub qpc: Option<i64>,
    /// Number of frames in the packet.
    pub frames: u32,
}

/// Why the ring broke the stream. Mirrors `mdcap_audio::BreakReason` (this crate has no
/// dependencies).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakReason {
    /// The position went backwards or reset: new segment.
    DeviceReset,
    /// The position is not where the previous packet ended. With `phase_consistent` the next
    /// packet is a hole on the same clock: silence of exactly the gap, fit kept. Otherwise a
    /// new segment.
    PositionGap { phase_consistent: bool },
    /// The QPC-to-device offset stepped: new segment.
    PhaseStep,
    /// A stamp was dropped (the packet comes stampless): no break by itself.
    BadStamp,
    /// Entries were dropped: the positions of the next packet decide (hole or new segment).
    Overflow,
}

/// What the ring delivers, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockInput {
    Packet(PacketStamp),
    SegmentBreak(BreakReason),
}

/// How to feed a packet into the resampler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feed {
    /// Call [`Feed::prepare_resampler`] once, then feed `silence` zero frames followed by the
    /// packet without its first `skip` and last `trim` frames. Feed long silence in chunks of
    /// at most 100 ms and drain output between chunks.
    Frames {
        silence: u64,
        skip: u64,
        trim: u64,
        fade_frames: u64,
    },
    /// Do not feed the packet (paused, or a stampless packet that cannot be placed).
    Drop,
}

impl Feed {
    /// Applies the transition at a splice before feeding any part of this plan.
    pub fn prepare_resampler(self, r: &mut Resampler) {
        if let Self::Frames {
            silence,
            fade_frames,
            ..
        } = self
            && fade_frames > 0
        {
            r.fade_at_splice(silence, fade_frames as i64);
        }
    }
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
    i0: i64,
    next_device: u64,
    points: VecDeque<Point>,
    /// Fit `y = a + c x`.
    a: f64,
    c: f64,
    /// Slope used until the slope itself is fitted.
    prior: f64,
    slope_fitted: bool,
    /// The last slope fit was beyond [`MAX_RATE_ERROR`] and was rejected.
    rate_rejected: bool,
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
    /// Cutoff for stale PCM delivered after resuming.
    last_resume: Option<i64>,
    break_pending: bool,
    phase_step_pending: bool,
    /// Idle silence was fed ahead of the last accepted packet.
    idle_padded: bool,
    /// Input interval covered by idle silence, retained until a packet contributes PCM.
    idle_padding: Option<Range<i64>>,
    idle_replaced_frames: u64,
    /// The ring reported a phase-consistent position gap before the next packet.
    gap_ok: bool,
    seg: Option<Segment>,
    /// Prior for `c` (relative rate term) used before the slope is fitted.
    c_prior: f64,
    /// Exclusive resampler input index as planned by `Feed`, reset to the cut on resume.
    fed: u64,
    /// Output frame at the previous `steer`.
    last_steer: Option<u64>,
    /// Low-passed fitted rate (device frames per QPC second over `in_rate`).
    rate_lp: Option<f64>,
    /// The low-pass has been seeded from a slope fit (not just the prior).
    lp_from_fit: bool,
    segments: u32,
    /// Leading frames still to drop from coming packets (fed ahead of them).
    pending_skip: u64,
    holes: u32,
    hole_frames: u64,
    rejected_fits: u32,
    step_errors: u32,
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
            last_resume: None,
            break_pending: false,
            phase_step_pending: false,
            idle_padded: false,
            idle_padding: None,
            idle_replaced_frames: 0,
            gap_ok: false,
            seg: None,
            c_prior: 0.0,
            fed: 0,
            last_steer: None,
            rate_lp: None,
            lp_from_fit: false,
            segments: 0,
            pending_skip: 0,
            holes: 0,
            hole_frames: 0,
            rejected_fits: 0,
            step_errors: 0,
        }
    }

    /// The nominal resampler step (`in_rate / out_rate`).
    pub fn nominal_step(&self) -> f64 {
        self.nominal
    }

    /// Start a fresh device fit and input cursor on the same active output timeline.
    /// The caller finishes and replaces the resampler along with its endpoint.
    pub fn restart_endpoint(&mut self, in_rate: f64, r: &mut Resampler, next_output: u64) {
        *self = Self {
            paused_ticks: self.paused_ticks,
            paused_at: self.paused_at,
            last_resume: self.last_resume,
            segments: self.segments,
            holes: self.holes,
            hole_frames: self.hole_frames,
            idle_replaced_frames: self.idle_replaced_frames,
            rejected_fits: self.rejected_fits,
            step_errors: self.step_errors,
            ..Self::new(in_rate, self.out_rate, self.ticks as i64, self.start_qpc)
        };
        if self.segments > 0 {
            r.cut_input(self.input_fade_frames() as i64);
        }
        if let Some(at) = self.paused_at {
            let cut = ((at - self.due_qpc(0)) as f64 * self.out_rate / self.ticks).round() as u64;
            r.fade_out_at_pause(
                cut.saturating_sub(next_output),
                (SPLICE_FADE_S * self.out_rate).ceil() as u64,
            );
        }
    }

    /// Exclusive resampler input index, including planned feeds and padding.
    pub fn fed(&self) -> u64 {
        self.fed
    }

    /// Captured input frames skipped because idle padding already covered their positions.
    pub fn idle_replaced_frames(&self) -> u64 {
        self.idle_replaced_frames
    }

    /// Segments started so far (first one included).
    pub fn segments(&self) -> u32 {
        self.segments
    }

    /// Holes inside segments filled with silence, and their total frames.
    pub fn holes(&self) -> (u32, u64) {
        (self.holes, self.hole_frames)
    }

    /// Fit restarts in the current segment after an offset step in the stamps.
    pub fn fit_restarts(&self) -> u32 {
        self.seg.as_ref().map_or(0, |s| s.restarts)
    }

    /// The latest slope fit put the device rate beyond ±2000 ppm of QPC and was rejected; the
    /// controller runs on the previous rate. A device this far off is broken or misreported.
    pub fn rate_out_of_range(&self) -> bool {
        self.seg.as_ref().is_some_and(|s| s.rate_rejected)
    }

    /// Slope fits rejected as out of range so far.
    pub fn rejected_fits(&self) -> u32 {
        self.rejected_fits
    }

    /// `set_step` calls the steerable refused (never expected: the step stays within 1%).
    pub fn step_errors(&self) -> u32 {
        self.step_errors
    }

    /// Fitted device rate error against QPC, in ppm (positive: device runs fast).
    pub fn rate_error_ppm(&self) -> f64 {
        let c = self.seg.as_ref().map_or(self.c_prior, |s| s.c);
        // device frames per QPC second = 1 / (1/in + c)
        (1.0 / (1.0 / self.in_rate + c) / self.in_rate - 1.0) * 1e6
    }

    /// QPC tick at which output frame `k` is due (paused spans cut out).
    pub fn due_qpc(&self, k: u64) -> i64 {
        self.start_qpc + self.paused_ticks + (k as f64 * self.ticks / self.out_rate).round() as i64
    }

    fn due_qpc_s(&self, k: u64) -> f64 {
        (self.start_qpc + self.paused_ticks) as f64 / self.ticks + k as f64 / self.out_rate
    }

    /// Pause at QPC tick `qpc`: packets stamped from then on are dropped until `resume`, and
    /// the paused span is cut out of the timeline (it is never fitted). Packets stamped before
    /// it that are still queued are fed up to the cut. The caller must cap output at the pause
    /// boundary. Use [`Self::pause_at_output`] to arm the resampler's block-end fade.
    pub fn pause(&mut self, qpc: i64) {
        if self.paused_at.is_none() {
            self.paused_at = Some(qpc);
        }
    }

    /// Pauses at the due time of output frame `k`, the end of a whole AAC block. Fades the
    /// last 2 ms before `k`, or the remaining output if `next_output` is closer. Produce
    /// output up to `k`, then call `resume` when the recording continues.
    pub fn pause_at_output(&mut self, k: u64, r: &mut Resampler, next_output: u64) {
        if !self.is_paused() {
            self.pause(self.due_qpc(k));
            r.fade_out_at_pause(
                k.saturating_sub(next_output),
                (SPLICE_FADE_S * self.out_rate).ceil() as u64,
            );
        }
    }

    /// Resumes at the later of `qpc` and the pause tick. The boundary output frame becomes
    /// due at that tick and the next packet starts a new segment. Call after producing up to
    /// the pause boundary. Discards buffered pre-pause PCM and fades in fresh PCM over 2 ms.
    pub fn resume(&mut self, qpc: i64, r: &mut Resampler) {
        if self.is_paused() {
            self.resume_timeline(qpc, r.cut_input(self.input_fade_frames() as i64));
        }
    }

    fn resume_timeline(&mut self, qpc: i64, fed: u64) {
        if let Some(p) = self.paused_at.take() {
            let qpc = qpc.max(p);
            self.paused_ticks += qpc - p;
            self.last_resume = Some(qpc);
            self.break_pending = true;
            self.phase_step_pending = false;
            self.idle_padded = false;
            self.idle_padding = None;
            self.gap_ok = false;
            self.fed = fed;
            self.pending_skip = 0;
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused_at.is_some()
    }

    /// Pads the input with silence so output can reach boundary `k`. Wait until at least the
    /// delivery latency has elapsed after `due_qpc(k)` and drain arrived pre-pause packets
    /// before padding. Uses the actual cursor, ramp and look-ahead, with a nominal-rate
    /// estimate as a lower bound when there is no fit.
    /// Feed the returned silence with [`Resampler::process_up_to`] limited to `k - next_output`.
    /// Any overlap with queued packets comes back as `skip`.
    pub fn pad_for_output(&mut self, k: u64, r: &Resampler, next_output: u64) -> u64 {
        if k <= next_output {
            return 0;
        }
        let required = r.input_end_for_output(k - next_output);
        let target = if self.input_due(k).is_none() {
            let due = self.input_at_or_nominal(self.due_qpc_s(k), r.position(), next_output);
            required.max(due.ceil() as u64 + r.lookahead_frames())
        } else {
            required
        };
        self.pad_input_to(target)
    }

    fn pad_input_to(&mut self, target: u64) -> u64 {
        let n = target.saturating_sub(self.fed);
        self.fed += n;
        self.pending_skip += n;
        n
    }

    /// Silence for a stretch without packets (idle loopback, or the tail at stop): returns how
    /// many silent frames to feed so the input reaches QPC tick `qpc`, at most 100 ms per call.
    /// Call it again until it returns 0, producing output in between. For live idle detection,
    /// wait at least 200 ms without packets and keep `qpc` at least the delivery latency behind
    /// now. At stop, drain captured packets first. A contiguous, stamp-consistent packet keeps
    /// the existing segment and loses only the overlap with silence already fed.
    pub fn silence_until(&mut self, qpc: i64, position: f64, next_output: u64) -> u64 {
        if self.paused_at.is_some() {
            return 0;
        }
        let t = qpc as f64 / self.ticks;
        let target = self.input_at_or_nominal(t, position, next_output);
        let chunk = (self.in_rate * SILENCE_CHUNK_S) as i64;
        let n = (target.floor() as i64 - self.fed as i64).clamp(0, chunk) as u64;
        if n > 0 {
            let start = self.fed as i64;
            self.fed += n;
            self.pending_skip += n;
            self.idle_padded = true;
            self.idle_padding.get_or_insert(start..start).end = self.fed as i64;
        }
        n
    }

    /// Takes the next ring input and, for a packet, says how to feed it. `position` is the
    /// resampler's current `position()` and `next_output` the index of the next output frame
    /// it will produce (used to place sound after a clock discontinuity).
    pub fn push(&mut self, input: ClockInput, position: f64, next_output: u64) -> Feed {
        let mut p = match input {
            ClockInput::SegmentBreak(reason) => {
                match reason {
                    BreakReason::PositionGap {
                        phase_consistent: true,
                    } => self.gap_ok = true,
                    // The positions of the next packet show what happened.
                    BreakReason::BadStamp | BreakReason::Overflow => {}
                    reason => {
                        self.break_pending = true;
                        self.phase_step_pending = reason == BreakReason::PhaseStep;
                    }
                }
                return Feed::Drop;
            }
            ClockInput::Packet(p) => p,
        };
        let (mut skip, mut trim) = (0, 0);
        if let Some(at) = self.paused_at {
            let Some(before) = self.frames_before(&p, at) else {
                return Feed::Drop;
            };
            if before == 0 {
                return Feed::Drop;
            }
            trim = u64::from(p.frames - before);
            p.frames = before;
        }
        if let Some(to) = self.last_resume
            && let Some(q) = p.qpc.filter(|&q| q < to)
        {
            let before = self.frames_before(&p, to).expect("stamped packet");
            if before == p.frames {
                return Feed::Drop;
            }
            skip = u64::from(before);
            p.frames -= before;
            p.device_frame += skip;
            p.qpc = Some(q + (skip as f64 * self.frame_period() * self.ticks).round() as i64);
        }
        let gap_ok = std::mem::take(&mut self.gap_ok);
        let expected = self.seg.as_ref().map(|s| s.next_device).filter(|&e| {
            !self.break_pending
                && (!self.idle_padded || p.device_frame == e && self.stamp_consistent(&p))
        });
        self.idle_padded = false;
        let feed = match expected {
            Some(e) if p.device_frame == e || self.is_hole(&p, e, gap_ok) => {
                self.feed_in_segment(p, p.device_frame - e, position, next_output)
            }
            _ if p.qpc.is_some() => self.start_segment(p, position, next_output),
            _ => {
                // A stampless packet cannot be placed: wait for a stamped one.
                self.break_pending = true;
                self.gap_ok = gap_ok;
                Feed::Drop
            }
        };
        match feed {
            Feed::Frames {
                silence,
                skip: overlap,
                fade_frames,
                ..
            } => {
                let fade_frames = if self.recover_from_idle(p, overlap) {
                    self.input_fade_frames()
                } else {
                    fade_frames
                };
                Feed::Frames {
                    silence,
                    skip: skip + overlap,
                    trim,
                    fade_frames,
                }
            }
            Feed::Drop => Feed::Drop,
        }
    }

    /// Accounts only skipped frames that coincide with idle fill, including fully skipped
    /// packets. The first packet that adds PCM gets the fade.
    fn recover_from_idle(&mut self, p: PacketStamp, skipped: u64) -> bool {
        let Some(padding) = &self.idle_padding else {
            return false;
        };
        let s = self.seg.as_ref().expect("segment for accepted packet");
        let start = s.i0 + (p.device_frame - s.d0) as i64;
        let end = start + skipped as i64;
        self.idle_replaced_frames += end
            .min(padding.end)
            .saturating_sub(start.max(padding.start))
            .max(0) as u64;
        if skipped < u64::from(p.frames) {
            self.idle_padding = None;
            return true;
        }
        false
    }

    fn frame_period(&self) -> f64 {
        1.0 / self.in_rate + self.seg.as_ref().map_or(self.c_prior, |s| s.c)
    }

    fn frames_before(&self, p: &PacketStamp, boundary: i64) -> Option<u32> {
        let seconds = match p.qpc {
            Some(q) => (boundary as i128 - q as i128) as f64 / self.ticks,
            None => boundary as f64 / self.ticks - self.fitted_qpc_s(p.device_frame)?,
        };
        Some(((seconds / self.frame_period()).ceil() as u32).min(p.frames))
    }

    /// QPC seconds of device frame `d` on the current segment's fitted line.
    fn fitted_qpc_s(&self, d: u64) -> Option<f64> {
        let s = self.seg.as_ref()?;
        let x = d as f64 - s.d0 as f64;
        Some(s.q0 as f64 / self.ticks + s.a + x * (1.0 / self.in_rate + s.c))
    }

    /// The current fit's QPC estimate for an accepted device position without a stamp.
    pub fn fitted_qpc(&self, device_frame: u64) -> Option<i64> {
        self.fitted_qpc_s(device_frame)
            .map(|seconds| (seconds * self.ticks).round() as i64)
    }

    /// Input index whose fitted time is QPC second `t` (`None` without a usable segment).
    fn input_at(&self, t: f64) -> Option<f64> {
        if self.break_pending || self.idle_padded {
            return None;
        }
        let s = self.seg.as_ref()?;
        let x = (t - s.q0 as f64 / self.ticks - s.a) / (1.0 / self.in_rate + s.c);
        Some(s.i0 as f64 + x)
    }

    /// Input index due at output frame `k` (`None` before a segment, during idle padding,
    /// or while a break is pending).
    pub fn input_due(&self, k: u64) -> Option<f64> {
        self.input_at(self.due_qpc_s(k))
    }

    fn input_at_or_nominal(&self, t: f64, position: f64, next_output: u64) -> f64 {
        self.input_at(t)
            .unwrap_or_else(|| position + (t - self.due_qpc_s(next_output)) * self.in_rate)
    }

    fn stamp_consistent(&self, p: &PacketStamp) -> bool {
        p.qpc
            .zip(self.fitted_qpc_s(p.device_frame))
            .is_some_and(|(q, t)| (q as f64 / self.ticks - t).abs() <= PHASE_CONSISTENT_S)
    }

    fn is_hole(&self, p: &PacketStamp, expected: u64, gap_ok: bool) -> bool {
        if p.device_frame <= expected {
            return false;
        }
        let gap = p.device_frame - expected;
        gap as f64 <= MAX_HOLE_S * self.in_rate
            && if p.qpc.is_some() {
                gap_ok || self.stamp_consistent(p)
            } else {
                gap <= MAX_STAMPLESS_HOLE_PACKETS * u64::from(p.frames)
            }
    }

    /// Silence and skip that put the next fed frame at input index `want`.
    fn place(&mut self, want: i64) -> (u64, u64) {
        self.pending_skip = 0;
        let fed = self.fed as i64;
        if want >= fed {
            ((want - fed) as u64, 0)
        } else {
            (0, (fed - want) as u64)
        }
    }

    fn feed_in_segment(
        &mut self,
        p: PacketStamp,
        gap: u64,
        position: f64,
        next_output: u64,
    ) -> Feed {
        let restarted = self.add_point(p);
        let shift = if restarted {
            self.phase_error(position, next_output)
                .filter(|err| err.abs() > SPLICE_PHASE_S * self.in_rate)
                .map_or(0, |err| err.round() as i64)
        } else {
            0
        };
        if gap > 0 {
            self.holes += 1;
            self.hole_frames += gap;
        }
        let (silence, skip) = if gap > 0 || shift != 0 {
            let s = self.seg.as_mut().expect("segment");
            s.i0 += shift;
            let want = s.i0 + (p.device_frame - s.d0) as i64;
            self.place(want)
        } else {
            (0, 0)
        };
        self.fed += silence;
        let skip = self.feed_packet(p.frames as u64, skip);
        self.frames(silence, skip, shift != 0 || silence > 0)
    }

    fn start_segment(&mut self, p: PacketStamp, position: f64, next_output: u64) -> Feed {
        let qpc = p.qpc.expect("a new segment needs a stamp");
        let contiguous_step = std::mem::take(&mut self.phase_step_pending)
            && self
                .seg
                .as_ref()
                .is_some_and(|s| s.next_device == p.device_frame);
        self.break_pending = false;
        if let Some(s) = self.seg.as_ref().filter(|s| s.slope_fitted) {
            self.c_prior = s.c;
        }
        self.segments += 1;
        // Input index where the packet's first frame belongs: the next output reads `position`
        // and is due at `due_qpc_s(next_output)`. May be before what was fed (sound from
        // before the start gate, or overlap after a pause): then leading frames are skipped.
        let late_s = qpc as f64 / self.ticks - self.due_qpc_s(next_output);
        let mut want = (position + late_s * self.in_rate).round() as i64;
        let fed = self.fed as i64;
        let contiguous = fed - self.pending_skip as i64;
        let smooth_step =
            contiguous_step && (want - contiguous).abs() as f64 <= SPLICE_PHASE_S * self.in_rate;
        if smooth_step {
            want = contiguous;
        } else if self.seg.is_some() && (want - fed).abs() <= NEW_SEGMENT_DEADBAND {
            want = fed;
        }
        let (silence, skip) = self.place(want);
        self.seg = Some(Segment {
            d0: p.device_frame,
            q0: qpc,
            i0: want,
            next_device: p.device_frame,
            points: VecDeque::new(),
            a: 0.0,
            c: self.c_prior,
            prior: self.c_prior,
            slope_fitted: false,
            rate_rejected: false,
            last_fit_y: f64::NEG_INFINITY,
            restarts: 0,
        });
        self.add_point(p);
        self.fed += silence;
        let skip = self.feed_packet(p.frames as u64, skip);
        self.frames(
            silence,
            skip,
            !smooth_step && self.segments > 1 && (silence > 0 || skip > 0),
        )
    }

    fn frames(&self, silence: u64, skip: u64, splice: bool) -> Feed {
        Feed::Frames {
            silence,
            skip,
            trim: 0,
            fade_frames: if splice { self.input_fade_frames() } else { 0 },
        }
    }

    fn input_fade_frames(&self) -> u64 {
        (SPLICE_FADE_S * self.in_rate).ceil() as u64
    }

    /// Accounts a packet fed with `skip` leading frames dropped (a surplus carries to later
    /// packets); returns the frames to drop from this one.
    fn feed_packet(&mut self, frames: u64, skip: u64) -> u64 {
        let skip = skip + std::mem::take(&mut self.pending_skip);
        self.fed += frames.saturating_sub(skip);
        self.pending_skip = skip.saturating_sub(frames);
        skip.min(frames)
    }

    /// Updates the fit and reports an offset-step restart.
    fn add_point(&mut self, p: PacketStamp) -> bool {
        let in_rate = self.in_rate;
        let ticks = self.ticks;
        let s = self.seg.as_mut().expect("segment");
        s.next_device = p.device_frame + p.frames as u64;
        let Some(qpc) = p.qpc else { return false };
        let x = (p.device_frame - s.d0) as f64;
        let y = (qpc - s.q0) as f64 / ticks - x / in_rate;
        s.points.push_back(Point { x, y });
        let ty = y + x / in_rate;
        while s
            .points
            .front()
            .is_some_and(|f| ty - (f.y + f.x / in_rate) > FIT_WINDOW_S)
        {
            s.points.pop_front();
        }
        let mut restarted = false;
        if ty - s.last_fit_y >= REFIT_EVERY_S || s.points.len() <= 32 {
            s.last_fit_y = ty;
            if s.slope_fitted && s.offset_stepped(in_rate) {
                // An offset step in the stamps within the segment: restart the fit on the
                // recent points, keeping the rate.
                s.prior = s.c;
                s.slope_fitted = false;
                s.points
                    .retain(|f| ty - (f.y + f.x / in_rate) <= STEP_CHECK_S);
                s.restarts += 1;
                restarted = true;
            }
            if s.fit(in_rate) {
                self.rejected_fits += 1;
            }
        }
        restarted
    }

    /// Steers the resampler's step so its position follows the fitted clock. Call after each
    /// batch of output; `next_output` is the index of the next output frame.
    pub fn steer(&mut self, r: &mut impl Steerable, next_output: u64) {
        let elapsed = match self.last_steer.replace(next_output) {
            Some(prev) => next_output.saturating_sub(prev),
            None => 0,
        };
        if self.paused_at.is_some() {
            return;
        }
        let Some(err) = self.phase_error(r.position(), next_output) else {
            return;
        };
        let s = self.seg.as_ref().expect("segment");
        let rate = (1.0 / (1.0 / self.in_rate + s.c)) / self.in_rate; // device/QPC, relative
        let rate = rate.clamp(1.0 - MAX_RATE_ERROR, 1.0 + MAX_RATE_ERROR);
        // Low-pass the fitted rate so refits do not wobble the pitch.
        let smooth = match self.rate_lp {
            // The first slope fit replaces the prior at once (the slew limit still applies).
            _ if s.slope_fitted && !self.lp_from_fit => {
                self.lp_from_fit = true;
                rate
            }
            Some(lp) => {
                let alpha = (elapsed as f64 / (RATE_LP_S * self.out_rate)).min(1.0);
                lp + (rate - lp) * alpha
            }
            None => rate,
        };
        self.rate_lp = Some(smooth);
        let ff = self.nominal * smooth;
        let tau = PHASE_TAU_S * self.out_rate;
        let corr = (-err / tau).clamp(
            -MAX_CORRECTION * self.nominal,
            MAX_CORRECTION * self.nominal,
        );
        let want = ff + corr;
        let cur = r.step();
        let max_delta = MAX_SLEW_PER_S * self.nominal * elapsed as f64 / self.out_rate;
        let target = cur + (want - cur).clamp(-max_delta, max_delta);
        if r.set_step(target, elapsed.max(1)).is_err() {
            // Within 0.25% of nominal by construction.
            self.step_errors += 1;
            debug_assert!(false, "set_step refused {target}");
        }
    }

    /// Phase error in input frames: `position` minus the input frame due at the next output
    /// (positive: the resampler is ahead, reading sound captured later than due). `None`
    /// before the first segment, during idle padding, and while a break is pending.
    pub fn phase_error(&self, position: f64, next_output: u64) -> Option<f64> {
        Some(position - self.input_due(next_output)?)
    }
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

impl Segment {
    fn x_span(&self) -> f64 {
        match (self.points.front(), self.points.back()) {
            (Some(f), Some(b)) => b.x - f.x,
            _ => 0.0,
        }
    }

    /// The median residual (frames) of the last `STEP_CHECK_S` differs from the median
    /// residual of the rest of the window by more than the threshold: the stamps changed level,
    /// not just wandered (a slow wander shifts both medians, and a fit bias cancels).
    fn offset_stepped(&self, in_rate: f64) -> bool {
        if self.points.len() < 16 || self.x_span() < 2.0 * STEP_CHECK_S * in_rate {
            return false;
        }
        let last = self.points.back().unwrap().x;
        let (mut recent, mut older): (Vec<f64>, Vec<f64>) = (Vec::new(), Vec::new());
        for p in &self.points {
            let r = (p.y - (self.a + self.c * p.x)) * in_rate;
            if last - p.x <= STEP_CHECK_S * in_rate {
                recent.push(r)
            } else {
                older.push(r)
            }
        }
        if recent.len() < 4 || older.len() < 4 {
            return false;
        }
        (median(&mut recent) - median(&mut older)).abs() > STEP_RESIDUAL_FRAMES
    }

    /// Refits; returns true when a slope fit was rejected as out of range.
    fn fit(&mut self, in_rate: f64) -> bool {
        let n = self.points.len() as f64;
        if n == 0.0 {
            return false;
        }
        let mut rejected = false;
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
            // c is -rate_error / in_rate to first order.
            if (c * in_rate).abs() <= MAX_RATE_ERROR {
                self.c = c;
                self.a = my - c * (mx + x0);
                self.slope_fitted = true;
                self.rate_rejected = false;
                return false;
            }
            rejected = true;
            self.rate_rejected = true;
        }
        // Intercept only, slope from the prior.
        self.c = self.prior;
        self.slope_fitted = false;
        let prior = self.prior;
        let mut ys: Vec<f64> = self.points.iter().map(|p| p.y - prior * p.x).collect();
        ys.sort_by(f64::total_cmp);
        self.a = ys[ys.len() / 2];
        rejected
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
        nominal: f64,
        ipos: i64,
        frac: f64,
        step: f64,
        target: f64,
        slew: f64,
        max_slew: f64,
    }

    impl Model {
        fn new(nominal: f64) -> Self {
            Self {
                nominal,
                ipos: 0,
                frac: 0.0,
                step: nominal,
                target: nominal,
                slew: 0.0,
                max_slew: 0.0,
            }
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
            if (target / self.nominal - 1.0).abs() > 0.01 {
                return Err(StepOutOfRange);
            }
            if target != self.step {
                let rate = if over == 0 {
                    f64::INFINITY
                } else {
                    (target - self.step).abs() / over as f64
                };
                self.max_slew = self.max_slew.max(rate / self.nominal);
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

    fn qpc(t: f64) -> i64 {
        (t * TICKS as f64).round() as i64
    }

    /// A simulated device (rate `in_rate * (1 + ppm)`, stamp jitter of ±40 frames) feeding the
    /// controller.
    struct Sim {
        ctl: DriftController,
        r: Model,
        in_rate: f64,
        packet: u32,
        fd: f64,
        start_s: f64,
        t_base: f64,
        j: u64,
        dev_extra: i64,
        offset_s: f64,
        rng: u64,
        /// Correlated jitter: a bounded random walk instead of white noise.
        walk: Option<f64>,
        /// Packets delivered at once.
        burst: usize,
        /// Every n-th packet comes without a stamp (0: never).
        stampless_every: u64,
        queue: VecDeque<(PacketStamp, f64)>,
        fed: u64,
        next_out: u64,
        /// Input index and true time of the last packet's first frame.
        map: (f64, f64),
        paused_s: f64,
        pause_qpc: Option<i64>,
        /// Output stops at this frame while paused.
        pause_out: Option<u64>,
        last_feed: Feed,
    }

    impl Sim {
        fn new(ppm: f64, start_s: f64, first_s: f64) -> Self {
            Self::with_rate(RATE, PACKET, ppm, start_s, first_s)
        }

        fn with_rate(in_rate: f64, packet: u32, ppm: f64, start_s: f64, first_s: f64) -> Self {
            Self {
                ctl: DriftController::new(in_rate, RATE, TICKS, qpc(start_s)),
                r: Model::new(in_rate / RATE),
                in_rate,
                packet,
                fd: in_rate * (1.0 + ppm * 1e-6),
                start_s,
                t_base: first_s,
                j: 0,
                dev_extra: 0,
                offset_s: 0.0,
                rng: 0x9E37_79B9_7F4A_7C15,
                walk: None,
                burst: 1,
                stampless_every: 0,
                queue: VecDeque::new(),
                fed: 0,
                next_out: 0,
                map: (0.0, 0.0),
                paused_s: 0.0,
                pause_qpc: None,
                pause_out: None,
                last_feed: Feed::Drop,
            }
        }

        fn uniform(&mut self) -> f64 {
            self.rng = self
                .rng
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.rng >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
        }

        fn jitter_frames(&mut self) -> f64 {
            let u = self.uniform();
            match self.walk {
                None => u * 40.0,
                Some(w) => {
                    // The S5 R2 trace has residuals of ±25 frames whose 0.25 s medians wander
                    // over ±13; this wanders over ±20 plus ±25 white.
                    let w = (w + u).clamp(-20.0, 20.0);
                    self.walk = Some(w);
                    w + self.uniform() * 25.0
                }
            }
        }

        fn now(&self) -> f64 {
            self.t_base + (self.packet as u64 * self.j) as f64 / self.fd + self.offset_s
        }

        fn pause_at_block(&mut self) {
            let b = (self.next_out / 1024 + 2) * 1024;
            self.ctl.pause(self.ctl.due_qpc(b));
            self.pause_qpc = Some(self.ctl.due_qpc(b));
            self.pause_out = Some(b);
        }

        fn resume(&mut self) {
            let q = qpc(self.now());
            self.fed = self.r.position().ceil() as u64;
            self.ctl.resume_timeline(q, self.fed);
            self.paused_s += (q - self.pause_qpc.take().unwrap()) as f64 / TICKS as f64;
            self.pause_out = None;
        }

        fn push(&mut self, input: ClockInput) -> Feed {
            self.ctl.push(input, self.r.position(), self.next_out)
        }

        /// One packet into the delivery queue; delivered when a burst is complete.
        fn packet(&mut self) {
            let t = self.now();
            let jit = self.jitter_frames();
            let stamped = self.stampless_every == 0 || !self.j.is_multiple_of(self.stampless_every);
            let stamp = PacketStamp {
                device_frame: (self.packet as i64 * self.j as i64 + self.dev_extra) as u64,
                qpc: stamped.then(|| qpc(t + jit / self.in_rate)),
                frames: self.packet,
            };
            self.j += 1;
            self.queue.push_back((stamp, t));
            if self.queue.len() >= self.burst {
                self.deliver();
            }
        }

        fn deliver(&mut self) {
            while let Some((stamp, t)) = self.queue.pop_front() {
                let feed = self.push(ClockInput::Packet(stamp));
                self.last_feed = feed;
                if let Feed::Frames {
                    silence,
                    skip,
                    trim,
                    ..
                } = feed
                {
                    let idx0 = self.fed as f64 + silence as f64 - skip as f64;
                    self.fed += silence + stamp.frames as u64 - skip - trim;
                    self.map = (idx0, t);
                    assert_eq!(self.fed, self.ctl.fed());
                }
            }
            self.produce();
        }

        fn produce(&mut self) {
            let limit = self.pause_out.unwrap_or(u64::MAX);
            while self.r.ipos + LOOKAHEAD < self.fed as i64 && self.next_out < limit {
                self.r.advance();
                self.next_out += 1;
            }
            self.ctl.steer(&mut self.r, self.next_out);
        }

        /// True phase error (output frames) of the next output against its due time.
        fn error(&self) -> f64 {
            let true_t = self.map.1 + (self.r.position() - self.map.0) / self.fd;
            let due = self.start_s + self.paused_s + self.next_out as f64 / RATE;
            (true_t - due) * RATE
        }

        fn run(&mut self, seconds: f64, mut each: impl FnMut(&mut Sim)) {
            let end = self.now() + seconds;
            while self.now() < end {
                self.packet();
                each(self);
            }
        }

        fn check(&self) {
            assert!(
                self.r.max_slew <= MAX_SLEW_PER_FRAME,
                "slew {}",
                self.r.max_slew
            );
            assert_eq!(self.ctl.step_errors(), 0);
        }
    }

    fn settle_and_check(sim: &mut Sim, settle_s: f64, check_s: f64, bound: f64) {
        sim.run(settle_s, |_| {});
        let mut worst = 0f64;
        sim.run(check_s, |s| worst = worst.max(s.error().abs()));
        assert!(
            worst <= bound,
            "phase error {worst} frames over {bound} (restarts {})",
            sim.ctl.fit_restarts()
        );
    }

    #[test]
    fn drift_200ppm_each_polarity_for_two_hours() {
        for ppm in [200.0, -200.0] {
            let mut sim = Sim::new(ppm, 1.0, 1.003);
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
            assert!(
                (lo - want).abs() < 10e-6 && (hi - want).abs() < 10e-6,
                "{ppm}: {lo} {hi}"
            );
            assert!(
                (sim.ctl.rate_error_ppm() - ppm).abs() < 6.0,
                "{}",
                sim.ctl.rate_error_ppm()
            );
            sim.check();
            assert_eq!(sim.ctl.segments(), 1);
        }
    }

    #[test]
    fn large_drift_500_and_1000ppm_converges_without_restarts() {
        for ppm in [500.0, -500.0, 1000.0, -1000.0] {
            let mut sim = Sim::new(ppm, 1.0, 1.003);
            settle_and_check(&mut sim, 60.0, 600.0, 12.0);
            assert_eq!(sim.ctl.fit_restarts(), 0, "{ppm}");
            assert!(!sim.ctl.rate_out_of_range());
            assert!(
                (sim.ctl.rate_error_ppm() - ppm).abs() < 6.0,
                "{}",
                sim.ctl.rate_error_ppm()
            );
            sim.check();
        }
    }

    #[test]
    fn rate_beyond_2000ppm_is_flagged() {
        let mut sim = Sim::new(3000.0, 1.0, 1.003);
        sim.run(30.0, |_| {});
        assert!(sim.ctl.rate_out_of_range());
        assert!(sim.ctl.rejected_fits() > 0);
        sim.check();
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
            sim.check();
        }
    }

    #[test]
    fn large_unflagged_offset_steps_splice_after_the_fit_restarts() {
        for jump in [0.050, -0.050] {
            let mut sim = Sim::new(200.0, 1.0, 1.003);
            settle_and_check(&mut sim, 60.0, 1.0, 12.0);
            sim.offset_s += jump;
            let mut silence = 0;
            let mut skip = 0;
            sim.run(1.0, |s| {
                let Feed::Frames {
                    silence: added,
                    skip: dropped,
                    ..
                } = s.last_feed
                else {
                    panic!("contiguous packets should keep their segment");
                };
                silence += added;
                skip += dropped;
            });
            assert_eq!(sim.ctl.fit_restarts(), 1);
            assert_eq!(sim.ctl.segments(), 1);
            assert!(sim.error().abs() < 48.0, "{jump}: {} frames", sim.error());
            assert!(
                if jump > 0.0 {
                    silence > 2300 && skip == 0
                } else {
                    skip > 2300 && silence == 0
                },
                "{jump}: silence {silence}, skip {skip}"
            );
            sim.check();
        }
    }

    #[test]
    fn phase_consistent_holes_keep_the_fit_and_get_exact_silence() {
        let mut sim = Sim::new(150.0, 1.0, 1.003);
        settle_and_check(&mut sim, 60.0, 60.0, 12.0);
        // A hole every 2 s (1 to 3 packets dropped), half of them announced by the ring.
        let mut n = 0u64;
        for i in 0..300u64 {
            sim.run(2.0, |_| {});
            let lost = 1 + i % 3;
            sim.j += lost;
            if i % 2 == 0 {
                sim.push(ClockInput::SegmentBreak(BreakReason::PositionGap {
                    phase_consistent: true,
                }));
            }
            sim.packet();
            let Feed::Frames { silence, skip, .. } = sim.last_feed else {
                panic!()
            };
            assert_eq!((silence, skip), (lost * PACKET as u64, 0));
            n += lost;
            if i >= 30 {
                assert!(sim.error().abs() <= 12.0, "{}", sim.error());
            }
        }
        assert_eq!(sim.ctl.segments(), 1);
        assert_eq!(sim.ctl.holes(), (300, n * PACKET as u64));
        assert!((sim.ctl.rate_error_ppm() - 150.0).abs() < 6.0);
        sim.check();
    }

    #[test]
    fn replacement_places_a_24_frame_gap_and_overlap_at_48khz() {
        for delta in [24i64, -24] {
            let mut clock = DriftController::new(48_000.0, 48_000.0, 10_000_000, 0);
            clock.push(
                ClockInput::Packet(PacketStamp {
                    device_frame: 0,
                    qpc: Some(0),
                    frames: 9_600,
                }),
                0.0,
                0,
            );
            let mut replacement = Resampler::new(2, 1.0);
            clock.restart_endpoint(48_000.0, &mut replacement, 9_600);
            let at = clock.due_qpc((9_600 + delta) as u64);
            let Feed::Frames { silence, skip, .. } = clock.push(
                ClockInput::Packet(PacketStamp {
                    device_frame: 0,
                    qpc: Some(at),
                    frames: 480,
                }),
                replacement.position(),
                9_600,
            ) else {
                panic!("replacement packet should establish its fit")
            };
            assert_eq!(
                (silence, skip),
                (delta.max(0) as u64, (-delta).max(0) as u64),
                "delta {delta}"
            );
            assert_eq!(clock.segments(), 2);
        }
    }

    #[test]
    fn breaks_and_position_jumps_start_segments() {
        let mut sim = Sim::new(150.0, 1.0, 1.003);
        settle_and_check(&mut sim, 60.0, 60.0, 12.0);

        // A 0.5 s hole the ring calls inconsistent: a new segment placed by its stamp.
        sim.j += 50;
        sim.push(ClockInput::SegmentBreak(BreakReason::PositionGap {
            phase_consistent: false,
        }));
        sim.packet();
        let Feed::Frames { silence, skip, .. } = sim.last_feed else {
            panic!()
        };
        assert_eq!(skip, 0);
        assert!(
            (silence as f64 - 24_000.0).abs() < 100.0,
            "silence {silence}"
        );
        assert_eq!(sim.ctl.segments(), 2);
        settle_and_check(&mut sim, 60.0, 60.0, 12.0);

        // A position jump of 2,000 frames with time running on: stamps disagree, no hole.
        sim.dev_extra += 2000;
        sim.packet();
        let Feed::Frames { silence, .. } = sim.last_feed else {
            panic!()
        };
        assert_eq!(silence, 0, "within the dead-band");
        assert_eq!(sim.ctl.segments(), 3);
        settle_and_check(&mut sim, 60.0, 60.0, 12.0);

        // A backward position also starts a segment.
        sim.dev_extra -= 960;
        sim.packet();
        assert_eq!(sim.ctl.segments(), 4);
        settle_and_check(&mut sim, 60.0, 60.0, 12.0);

        // A device reset from the ring; BadStamp and Overflow alone do not break.
        sim.push(ClockInput::SegmentBreak(BreakReason::BadStamp));
        sim.push(ClockInput::SegmentBreak(BreakReason::Overflow));
        sim.packet();
        assert_eq!(sim.ctl.segments(), 4);
        sim.push(ClockInput::SegmentBreak(BreakReason::DeviceReset));
        assert_eq!(sim.ctl.phase_error(sim.r.position(), sim.next_out), None);
        sim.packet();
        assert_eq!(sim.ctl.segments(), 5);
        settle_and_check(&mut sim, 60.0, 60.0, 12.0);
        assert_eq!(sim.ctl.holes().0, 0);
        sim.check();
    }

    #[test]
    fn stampless_packets_are_fed_by_position() {
        let mut sim = Sim::new(-200.0, 1.0, 1.003);
        sim.stampless_every = 3;
        settle_and_check(&mut sim, 60.0, 300.0, 12.0);
        assert_eq!(sim.ctl.segments(), 1);
        // A stampless hole is a hole.
        while !sim.j.is_multiple_of(3) {
            sim.packet();
        }
        sim.j += 3;
        sim.packet();
        let Feed::Frames { silence, .. } = sim.last_feed else {
            panic!()
        };
        assert!(silence > 0);
        assert_eq!(sim.ctl.segments(), 1);
        // A stampless packet after a break waits for a stamped one.
        sim.push(ClockInput::SegmentBreak(BreakReason::DeviceReset));
        sim.j = sim.j.next_multiple_of(3);
        sim.packet();
        assert_eq!(sim.last_feed, Feed::Drop);
        sim.packet();
        assert!(matches!(sim.last_feed, Feed::Frames { .. }));
        assert_eq!(sim.ctl.segments(), 2);
        settle_and_check(&mut sim, 60.0, 60.0, 12.0);
        sim.check();
    }

    #[test]
    fn long_stampless_gaps_wait_for_a_new_anchor() {
        for marker in [
            None,
            Some(BreakReason::BadStamp),
            Some(BreakReason::Overflow),
        ] {
            let mut sim = Sim::new(0.0, 1.0, 1.0);
            sim.run(1.0, |_| {});
            sim.j += 200;
            if let Some(reason) = marker {
                sim.push(ClockInput::SegmentBreak(reason));
            }
            let fed = sim.fed;
            sim.stampless_every = 1;
            sim.packet();
            assert_eq!(sim.last_feed, Feed::Drop, "{marker:?}");
            assert_eq!(sim.fed, fed);
            sim.stampless_every = 0;
            sim.packet();
            assert_eq!(sim.ctl.segments(), 2);
            assert_eq!(sim.ctl.holes(), (0, 0));
        }
    }

    #[test]
    fn block_aligned_pause_with_queued_packets_and_ten_pauses() {
        let mut sim = Sim::new(-200.0, 1.0, 1.003);
        sim.burst = 4;
        settle_and_check(&mut sim, 60.0, 120.0, 12.0);
        for round in 0..10 {
            // Pause at a block end while packets that complete it are still queued.
            while sim.queue.is_empty() {
                sim.packet();
            }
            sim.pause_at_block();
            let b = sim.pause_out.unwrap();
            let due = sim.ctl.input_due(b).unwrap().ceil() as u64;
            let pad = sim.ctl.pad_input_to(due + LOOKAHEAD as u64 + 64);
            sim.fed += pad;
            sim.produce();
            assert_eq!(sim.next_out, b, "block completes before the pause");
            // The queued packets arrive late; the padded frames come back as skips.
            sim.run(3.0 + round as f64, |s| assert!(s.next_out == b));
            assert_eq!(sim.fed, sim.ctl.fed());
            sim.resume();
            assert_eq!(
                sim.ctl.due_qpc(b),
                qpc(sim.now()),
                "output B restarts at resume"
            );
            // Measured once sound stamped after the resume is mapped (before that the
            // pre-pause tail plays).
            let resumed = sim.now();
            let mut worst = 0f64;
            sim.run(10.0, |s| {
                if s.map.1 >= resumed {
                    worst = worst.max(s.error().abs())
                }
            });
            assert!(worst < 60.0, "round {round}: {worst}");
            settle_and_check(&mut sim, 30.0, 20.0, 12.0);
        }
        assert_eq!(sim.ctl.segments(), 11);
        // Not cumulatively late, and the paused gaps never reached the fit.
        settle_and_check(&mut sim, 0.0, 300.0, 12.0);
        assert!(
            (sim.ctl.rate_error_ppm() + 200.0).abs() < 6.0,
            "{}",
            sim.ctl.rate_error_ppm()
        );
        sim.check();
    }

    #[test]
    fn idle_silence_comes_in_chunks_and_sound_resumes_on_time() {
        let mut sim = Sim::new(100.0, 1.0, 1.003);
        settle_and_check(&mut sim, 60.0, 60.0, 12.0);
        // 2 s without packets (idle loopback); the device position keeps counting.
        let idle_end = sim.now() + 2.0;
        let mut t = sim.now();
        while t < idle_end {
            t += 0.01;
            loop {
                let n = sim
                    .ctl
                    .silence_until(qpc(t - 0.2), sim.r.position(), sim.next_out);
                assert!(n <= 4800);
                if n == 0 {
                    break;
                }
                sim.fed += n;
                sim.produce();
            }
        }
        sim.j += (2.0 * sim.fd / PACKET as f64) as u64;
        sim.packet();
        assert_eq!(sim.ctl.segments(), 2);
        let mut worst = 0f64;
        sim.run(5.0, |s| worst = worst.max(s.error().abs()));
        assert!(worst < 60.0, "{worst}");
        settle_and_check(&mut sim, 60.0, 60.0, 12.0);
        sim.check();
    }

    #[test]
    fn a_delivery_stall_keeps_the_fit_and_skips_only_the_padded_frames() {
        let mut sim = Sim::new(200.0, 1.0, 1.003);
        settle_and_check(&mut sim, 60.0, 1.0, 12.0);
        // Force an early idle fill with a 30 ms cushion during a 100 ms delivery stall.
        // Packets retain their original stamps and device positions when the delivery resumes.
        let before = sim.fed;
        for ms in [44, 61, 84, 100] {
            sim.fed += sim.ctl.silence_until(
                qpc(sim.now() + (ms - 30) as f64 / 1000.0),
                sim.r.position(),
                sim.next_out,
            );
            sim.produce();
        }
        let overlap = sim.fed - before;
        assert!(overlap > u64::from(PACKET));
        let mut remaining = overlap;
        let mut recovered = false;
        for _ in 0..10 {
            sim.packet();
            let skip = remaining.min(u64::from(PACKET));
            let fade = !recovered && skip < u64::from(PACKET);
            recovered |= fade;
            assert_eq!(
                sim.last_feed,
                Feed::Frames {
                    silence: 0,
                    skip,
                    trim: 0,
                    fade_frames: if fade { 96 } else { 0 }
                }
            );
            remaining -= skip;
            assert_eq!(sim.ctl.idle_replaced_frames(), overlap - remaining);
        }
        assert_eq!(remaining, 0);
        assert_eq!(sim.fed, before + 10 * u64::from(PACKET));
        assert_eq!(sim.ctl.segments(), 1);
        assert_eq!(sim.ctl.holes(), (0, 0));
        assert!(sim.error().abs() < 12.0, "{} frames", sim.error());
    }

    #[test]
    fn bursty_delivery_and_correlated_jitter() {
        for (burst, walk) in [(5, false), (1, true), (8, true)] {
            let mut sim = Sim::new(200.0, 1.0, 1.003);
            sim.burst = burst;
            sim.walk = walk.then_some(0.0);
            // A wander of the stamps themselves cannot be told from a wander of the clock: it
            // passes into the phase, up to its ±20 frames.
            let bound = if walk { 12.0 + 20.0 } else { 12.0 };
            settle_and_check(&mut sim, 60.0, 900.0, bound);
            if walk {
                // Bounded, not growing: two more hours, each within the same bound.
                for _ in 0..2 {
                    let mut worst = 0f64;
                    sim.run(3600.0, |s| worst = worst.max(s.error().abs()));
                    eprintln!("burst {burst} walk: hour worst {worst:.1} frames");
                    assert!(worst <= bound, "{worst}");
                }
            }
            assert_eq!(sim.ctl.fit_restarts(), 0);
            assert_eq!(sim.ctl.segments(), 1);
            sim.check();
        }
    }

    #[test]
    fn non_unity_ratio_44100_to_48000() {
        for ppm in [200.0, -300.0] {
            let mut sim = Sim::with_rate(44_100.0, 441, ppm, 1.0, 1.003);
            settle_and_check(&mut sim, 60.0, 900.0, 12.0);
            let want = 44_100.0 / RATE * (1.0 + ppm * 1e-6);
            assert!(
                (sim.r.step() / want - 1.0).abs() < 10e-6,
                "{}",
                sim.r.step()
            );
            sim.check();
        }
    }

    #[test]
    fn pause_gap_is_not_fitted() {
        let mut sim = Sim::new(-200.0, 1.0, 1.003);
        settle_and_check(&mut sim, 60.0, 240.0, 12.0);
        sim.pause_at_block();
        sim.run(30.0, |s| assert!(s.next_out <= s.pause_out.unwrap()));
        sim.resume();
        sim.packet();
        assert_eq!(sim.ctl.segments(), 2);
        let resumed = sim.now();
        let mut worst = 0f64;
        sim.run(10.0, |s| {
            if s.map.1 >= resumed {
                worst = worst.max(s.error().abs())
            }
        });
        assert!(worst < 60.0, "{worst}");
        assert!(
            (sim.ctl.rate_error_ppm() + 200.0).abs() < 6.0,
            "{}",
            sim.ctl.rate_error_ppm()
        );
        settle_and_check(&mut sim, 50.0, 300.0, 12.0);
        sim.check();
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
        sim.packet();
        let Feed::Frames { silence, skip, .. } = sim.last_feed else {
            panic!()
        };
        assert_eq!(skip, 0);
        assert!((silence as f64 - 4800.0).abs() < 50.0, "{silence}");
    }

    /// Replays a packet trace captured by the S5 spike (`device_frame,qpc_100ns,frames,flags`)
    /// against the model resampler; returns the controller and the worst own phase error
    /// (input frames) after `settle_s`.
    fn replay(csv: &str, settle_s: f64) -> (DriftController, f64, Model) {
        let rows: Vec<[i64; 4]> = csv
            .lines()
            .skip(1)
            .filter(|l| !l.trim().is_empty())
            .map(|l| {
                let v: Vec<i64> = l.trim().split(',').map(|f| f.parse().unwrap()).collect();
                [v[0], v[1], v[2], v[3]]
            })
            .collect();
        let q_first = rows[0][1];
        let mut ctl = DriftController::new(RATE, RATE, TICKS, q_first + TICKS / 20);
        let mut r = Model::new(1.0);
        let (mut fed, mut out, mut worst) = (0u64, 0u64, 0f64);
        for row in &rows {
            let p = PacketStamp {
                device_frame: row[0] as u64,
                qpc: Some(row[1]),
                frames: row[2] as u32,
            };
            if let Feed::Frames {
                silence,
                skip,
                trim,
                ..
            } = ctl.push(ClockInput::Packet(p), r.position(), out)
            {
                fed += silence + p.frames as u64 - skip - trim;
            }
            assert_eq!(fed, ctl.fed());
            while r.ipos + LOOKAHEAD < fed as i64 {
                r.advance();
                out += 1;
            }
            ctl.steer(&mut r, out);
            if (row[1] - q_first) as f64 / TICKS as f64 >= settle_s
                && let Some(e) = ctl.phase_error(r.position(), out)
            {
                worst = worst.max(e.abs());
            }
        }
        assert!(r.max_slew <= MAX_SLEW_PER_FRAME);
        assert_eq!(ctl.step_errors(), 0);
        (ctl, worst, r)
    }

    #[test]
    fn replays_real_s5_traces() {
        // 60 s of a steady event-driven capture (R2): fitted rate matches the trace's own.
        let (ctl, worst, _) = replay(include_str!("../testdata/s5-R2-drift-60s.csv"), 20.0);
        assert!(worst <= 12.0, "R2 {worst}");
        assert_eq!(ctl.segments(), 1);
        assert!(
            ctl.rate_error_ppm().abs() < 10.0,
            "R2 {}",
            ctl.rate_error_ppm()
        );

        // 24 s with a short first packet and a position gap at the start (B6).
        let (ctl, worst, _) = replay(include_str!("../testdata/s5-B6-long.csv"), 10.0);
        assert!(worst <= 12.0, "B6 {worst}");
        assert!(ctl.segments() <= 2, "B6 {}", ctl.segments());

        // 4 s with a stream pause inside (A5): a long gap that is not a hole.
        let (ctl, _, _) = replay(include_str!("../testdata/s5-A5-pause.csv"), 0.0);
        assert!(ctl.segments() >= 2, "A5 {}", ctl.segments());
    }

    #[test]
    fn steers_the_real_resampler() {
        for (in_rate, packet, ppm) in [(RATE, 480u32, 200.0), (44_100.0, 441, -200.0)] {
            let mut ctl = DriftController::new(in_rate, RATE, TICKS, TICKS);
            let mut r = Resampler::new(1, in_rate / RATE);
            let fd = in_rate * (1.0 + ppm * 1e-6);
            let mut out = Vec::new();
            let mut produced = 0u64;
            let input = vec![0f32; packet as usize];
            let mut fed = 0u64;
            let mut worst = 0f64;
            for j in 0..9000u64 {
                let t = 1.0 + (packet as u64 * j) as f64 / fd;
                let p = PacketStamp {
                    device_frame: packet as u64 * j,
                    qpc: Some(qpc(t)),
                    frames: packet,
                };
                let Feed::Frames {
                    silence,
                    skip,
                    trim,
                    ..
                } = ctl.push(ClockInput::Packet(p), r.position(), produced)
                else {
                    panic!()
                };
                let map = (fed as f64 + silence as f64 - skip as f64, t);
                fed += silence + packet as u64 - skip - trim;
                out.clear();
                r.process(&vec![0f32; silence as usize], &mut out);
                r.process(&input[skip as usize..input.len() - trim as usize], &mut out);
                produced += out.len() as u64;
                ctl.steer(&mut r, produced);
                if j >= 6000 {
                    let true_t = map.1 + (r.position() - map.0) / fd;
                    let due = 1.0 + produced as f64 / RATE;
                    worst = worst.max(((true_t - due) * RATE).abs());
                }
            }
            assert!(worst <= 12.0, "{in_rate}: {worst}");
            let want = in_rate / RATE * (1.0 + ppm * 1e-6);
            assert!((r.step() / want - 1.0).abs() < 10e-6, "{}", r.step());
            assert_eq!(ctl.step_errors(), 0);
        }
    }
}
