//! Streaming polyphase windowed-sinc resampler (64 taps per unit of step, 1024 phases, linear
//! phase interpolation).
//!
//! Time model: output frame `k` is the signal evaluated at input time `pos_k`, where `pos_0 = 0`
//! and `pos_{k+1} = pos_k + step_k`. `step` is input frames per output frame (`in_rate / out_rate`
//! nominally). The step can be ramped, so drift is corrected smoothly instead of by jumps. The
//! position is an integer frame plus a fraction in `[0, 1)`, continuous across packets, so any
//! split of the input gives the same output and long recordings do not lose precision.
//!
//! Latency and response: the filter looks 32 input frames ahead (more for steps above one, in
//! proportion), so output is available that much later than the time it describes. At a step
//! of exactly one (48 kHz to 48 kHz) the cutoff is 0.95 of Nyquist, so the response rolls off
//! above about 20 kHz.

const BASE_TAPS: usize = 64;
const PHASES: usize = 1024;
const KAISER_BETA: f64 = 9.0;
const CUTOFF_MARGIN: f64 = 0.95;
/// The largest relative change of the step from its nominal value that `set_step` accepts.
const MAX_STEP_DEVIATION: f64 = 0.01;

/// The step asked for is not finite, or is too far from the nominal step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepOutOfRange;

impl std::fmt::Display for StepOutOfRange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the resampler step is not within 1% of its nominal value"
        )
    }
}

impl std::error::Error for StepOutOfRange {}

fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    for k in 1..60 {
        let h = x / (2.0 * k as f64);
        term *= h * h;
        sum += term;
        if term < 1e-18 * sum {
            break;
        }
    }
    sum
}

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-12 {
        1.0
    } else {
        let a = std::f64::consts::PI * x;
        a.sin() / a
    }
}

/// The unnormalised kernel at distance `x` input frames from the output position.
fn kernel(x: f64, cutoff: f64, half: usize) -> f64 {
    let r = x / half as f64;
    if r.abs() >= 1.0 {
        return 0.0;
    }
    let w = bessel_i0(KAISER_BETA * (1.0 - r * r).sqrt()) / bessel_i0(KAISER_BETA);
    cutoff * sinc(cutoff * x) * w
}

/// The number of taps and the cutoff (of the input Nyquist) for a nominal step.
fn design(nominal_step: f64) -> (usize, f64) {
    let scale = ((nominal_step - 1e-3).ceil() as usize).max(1);
    (
        BASE_TAPS * scale,
        CUTOFF_MARGIN * (1.0 / nominal_step).min(1.0),
    )
}

/// A streaming resampler for interleaved `f32` frames.
pub struct Resampler {
    channels: usize,
    taps: usize,
    half: usize, // half - 1 taps before the position, half after
    /// `PHASES + 1` rows of `taps` coefficients.
    table: Vec<f32>,
    /// Interleaved input history; frame 0 of `buf` is absolute input frame `base`.
    buf: Vec<f32>,
    base: i64,
    cursor: Cursor,
    nominal: f64,
    total_in: i64,
    fade_in: Option<(i64, i64)>,
    // Output frames left until the pause cut, and the fade length in output frames.
    pause_fade: Option<(u64, u64)>,
}

#[derive(Clone, Copy)]
struct Cursor {
    /// Position of the next output frame: `ipos + frac`, with `frac` in `[0, 1)`.
    ipos: i64,
    frac: f64,
    step: f64,
    target: f64,
    /// Change of `step` per output frame while ramping.
    slew: f64,
}

impl Cursor {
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

impl Resampler {
    /// `nominal_step` is `in_rate / out_rate`. The low-pass is designed for it (anti-aliasing
    /// when it is above 1, with the filter widened in proportion) and kept for small changes of
    /// the step around it.
    pub fn new(channels: usize, nominal_step: f64) -> Self {
        assert!(channels > 0 && nominal_step.is_finite() && nominal_step > 0.0);
        let (taps, cutoff) = design(nominal_step);
        let half = taps / 2;
        let mut table = vec![0f32; (PHASES + 1) * taps];
        for p in 0..=PHASES {
            let frac = p as f64 / PHASES as f64;
            let row: Vec<f64> = (0..taps)
                .map(|j| kernel((j as f64 - (half as f64 - 1.0)) - frac, cutoff, half))
                .collect();
            let sum: f64 = row.iter().sum();
            for (j, v) in row.iter().enumerate() {
                table[p * taps + j] = (v / sum) as f32; // unit DC gain in every phase
            }
        }
        Self {
            channels,
            taps,
            half,
            table,
            buf: vec![0.0; (half - 1) * channels],
            base: -((half - 1) as i64),
            cursor: Cursor {
                ipos: 0,
                frac: 0.0,
                step: nominal_step,
                target: nominal_step,
                slew: 0.0,
            },
            nominal: nominal_step,
            total_in: 0,
            fade_in: None,
            pause_fade: None,
        }
    }

    /// Current step (input frames per output frame).
    pub fn step(&self) -> f64 {
        self.cursor.step
    }

    /// Position of the next output frame in input frames (continuous across packets).
    pub fn position(&self) -> f64 {
        self.cursor.ipos as f64 + self.cursor.frac
    }

    /// Moves the step to `target` linearly over `over_output_frames` output frames
    /// (immediately when 0). The target must be finite and within 1% of the nominal step.
    pub fn set_step(&mut self, target: f64, over_output_frames: u64) -> Result<(), StepOutOfRange> {
        if !target.is_finite() || (target - self.nominal).abs() > self.nominal * MAX_STEP_DEVIATION
        {
            return Err(StepOutOfRange);
        }
        let cursor = &mut self.cursor;
        cursor.target = target;
        if over_output_frames == 0 {
            cursor.step = target;
            cursor.slew = 0.0;
        } else {
            cursor.slew = (target - cursor.step) / over_output_frames as f64;
        }
        Ok(())
    }

    /// Feeds interleaved input and appends the output that can be computed to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        self.process_up_to(input, u64::MAX, out);
    }

    /// Feeds interleaved input and appends at most `max_frames` output frames to `out`.
    /// Unconsumed input stays buffered. Pass empty input to drain up to another boundary.
    pub fn process_up_to(&mut self, input: &[f32], max_frames: u64, out: &mut Vec<f32>) {
        assert!(input.len().is_multiple_of(self.channels));
        let appended_at = self.buf.len();
        self.buf.extend_from_slice(input);
        self.apply_fade_in(appended_at);
        self.total_in += (input.len() / self.channels) as i64;
        let avail = self.base + (self.buf.len() / self.channels) as i64;
        self.run(avail, false, max_frames, out);
        // Drop history no later output needs.
        let keep_from = self.cursor.ipos - (self.half as i64 - 1);
        if keep_from > self.base {
            let drop = ((keep_from - self.base) as usize * self.channels).min(self.buf.len());
            self.buf.drain(..drop);
            self.base += (drop / self.channels) as i64;
        }
    }

    /// Exclusive input index needed to produce `frames` more output frames without changing
    /// the current step ramp. Includes the filter's real look-ahead.
    pub(crate) fn input_end_for_output(&self, frames: u64) -> u64 {
        if frames == 0 {
            return 0;
        }
        let mut cursor = self.cursor;
        for _ in 1..frames {
            cursor.advance();
        }
        (cursor.ipos + self.half as i64 + 1) as u64
    }

    pub(crate) fn lookahead_frames(&self) -> u64 {
        self.half as u64
    }

    /// Arms a fade ending at the last output frame before the pause cut.
    pub(crate) fn fade_out_at_pause(&mut self, remaining: u64, fade_frames: u64) {
        self.pause_fade = Some((remaining, fade_frames.min(remaining).max(1)));
    }

    fn pause_gain(&mut self) -> f32 {
        self.pause_fade.as_mut().map_or(1.0, |(remaining, span)| {
            *remaining = remaining.saturating_sub(1);
            (*remaining).min(*span) as f32 / *span as f32
        })
    }

    /// Discards pre-pause PCM and look-ahead while keeping the output cursor and ramp.
    /// Returns the input index for fresh PCM and arms its fade-in.
    pub(crate) fn cut_input(&mut self, fade_frames: i64) -> u64 {
        let cut = self.cursor.ipos + i64::from(self.cursor.frac > 0.0);
        self.base = self.cursor.ipos - (self.half as i64 - 1);
        self.buf.clear();
        self.buf
            .resize((cut - self.base) as usize * self.channels, 0.0);
        self.total_in = cut;
        self.pause_fade = None;
        self.fade_in = Some((cut, cut + fade_frames));
        cut as u64
    }

    /// Fades the pending input down at a splice, then fades fresh PCM in after `silence`
    /// input frames. The fade-in follows input indices across feed calls.
    pub(crate) fn fade_at_splice(&mut self, silence: u64, fade_frames: i64) {
        let start = (self.total_in - fade_frames).max(self.cursor.ipos);
        let span = (self.total_in - start).max(1) as f32;
        for i in start..self.total_in {
            let gain = (self.total_in - i - 1) as f32 / span;
            let offset = (i - self.base) as usize * self.channels;
            for sample in &mut self.buf[offset..offset + self.channels] {
                *sample *= gain;
            }
        }
        let first = self.total_in + silence as i64;
        self.fade_in = Some((first, first + fade_frames));
    }

    fn apply_fade_in(&mut self, appended_at: usize) {
        let Some((start, end)) = self.fade_in else {
            return;
        };
        for (i, frame) in self.buf[appended_at..]
            .chunks_exact_mut(self.channels)
            .enumerate()
        {
            let index = self.total_in + i as i64;
            if index >= end {
                self.fade_in = None;
                break;
            }
            if index >= start {
                let gain = (index - start) as f32 / (end - start) as f32;
                for sample in frame {
                    *sample *= gain;
                }
            }
        }
    }

    /// Ends the stream (consuming the resampler): outputs the remaining frames whose position
    /// is inside the input received.
    pub fn finish(mut self, out: &mut Vec<f32>) {
        self.buf
            .extend(std::iter::repeat_n(0.0, (self.half + 1) * self.channels));
        let avail = self.base + (self.buf.len() / self.channels) as i64;
        self.run(avail, true, u64::MAX, out);
    }

    fn run(&mut self, avail: i64, to_end: bool, max_frames: u64, out: &mut Vec<f32>) {
        let ch = self.channels;
        let taps = self.taps;
        for _ in 0..max_frames {
            let i = self.cursor.ipos;
            if i + self.half as i64 >= avail || (to_end && i >= self.total_in) {
                break;
            }
            let ph = self.cursor.frac * PHASES as f64;
            let p = ph as usize;
            let w = (ph - p as f64) as f32;
            let gain = self.pause_gain();
            let a = &self.table[p * taps..(p + 1) * taps];
            let b = &self.table[(p + 1) * taps..(p + 2) * taps];
            let start = (i - (self.half as i64 - 1) - self.base) as usize * ch;
            for c in 0..ch {
                let mut acc = 0f32;
                for j in 0..taps {
                    acc += (a[j] + (b[j] - a[j]) * w) * self.buf[start + j * ch + c];
                }
                out.push(acc * gain);
            }
            self.cursor.advance();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(n: usize, freq: f64, rate: f64) -> Vec<f32> {
        (0..n)
            .map(|i| (2.0 * std::f64::consts::PI * freq * i as f64 / rate).sin() as f32)
            .collect()
    }

    /// Interleaves two different sines.
    fn stereo(n: usize, rate: f64) -> Vec<f32> {
        let (l, r) = (sine(n, 1000.0, rate), sine(n, 3300.0, rate));
        l.iter().zip(&r).flat_map(|(a, b)| [*a, *b]).collect()
    }

    fn offline(ch: usize, step: f64, input: &[f32]) -> Vec<f32> {
        let mut r = Resampler::new(ch, step);
        let mut out = Vec::new();
        r.process(input, &mut out);
        out
    }

    fn offline_finished(ch: usize, step: f64, input: &[f32]) -> Vec<f32> {
        let mut r = Resampler::new(ch, step);
        let mut out = Vec::new();
        r.process(input, &mut out);
        r.finish(&mut out);
        out
    }

    fn rms(x: &[f32]) -> f64 {
        (x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
    }

    /// Direct evaluation without the table: sum of x[n] h(pos - n) in f64, normalised to unit
    /// DC gain at each position, with zero outside the input.
    fn direct(ch: usize, step: f64, input: &[f32], k: usize, c: usize) -> f64 {
        let (taps, cutoff) = design(step);
        let half = taps / 2;
        let pos = k as f64 * step;
        let n0 = pos.floor() as i64 - (half as i64 - 1);
        let (mut acc, mut norm) = (0.0, 0.0);
        for n in n0..n0 + taps as i64 {
            let h = kernel(pos - n as f64, cutoff, half);
            norm += h;
            if n >= 0 && (n as usize) < input.len() / ch {
                acc += input[n as usize * ch + c] as f64 * h;
            }
        }
        acc / norm
    }

    #[test]
    fn arbitrary_splits_equal_offline_at_three_rates() {
        for (rin, rout) in [(44100.0, 48000.0), (48000.0, 48000.0), (96000.0, 48000.0)] {
            let step = rin / rout;
            let input = stereo(20000, rin);
            let reference = offline_finished(2, step, &input);
            let mut r = Resampler::new(2, step);
            let mut out = Vec::new();
            let (mut at, mut n) = (0, 1usize);
            while at < input.len() {
                let len = (n * 2).min(input.len() - at);
                r.process(&input[at..at + len], &mut out);
                at += len;
                n = n * 7 % 311 + 1; // odd sizes, including 1 frame
            }
            r.finish(&mut out);
            assert_eq!(out, reference, "{rin}");
        }
    }

    #[test]
    fn matches_an_independent_direct_reference_including_the_tail() {
        for (rin, rout) in [(44100.0, 48000.0), (48000.0, 48000.0), (96000.0, 48000.0)] {
            let step = rin / rout;
            let input = stereo(6000, rin);
            let out = offline_finished(2, step, &input);
            assert_eq!(out.len() / 2, (6000.0 / step).ceil() as usize, "{rin}");
            for k in 0..out.len() / 2 {
                for c in 0..2 {
                    let want = direct(2, step, &input, k, c);
                    assert!(
                        (out[k * 2 + c] as f64 - want).abs() < 1e-4,
                        "{rin} k={k} c={c}: {} vs {want}",
                        out[k * 2 + c]
                    );
                }
            }
        }
    }

    #[test]
    fn dc_gain_is_unity() {
        for step in [44100.0 / 48000.0, 1.0, 2.0, 4.0, 1.0002] {
            let out = offline(1, step, &vec![0.5f32; 5000]);
            for v in &out[100..out.len() - 100] {
                assert!((v - 0.5).abs() < 1e-5, "{step}: {v}");
            }
        }
    }

    #[test]
    fn passband_sine_matches_ideal() {
        let (rin, rout) = (44100.0, 48000.0);
        let out = offline(1, rin / rout, &sine(20000, 1000.0, rin));
        let ideal = sine(out.len(), 1000.0, rout);
        for k in 200..out.len() - 200 {
            assert!((out[k] - ideal[k]).abs() < 2e-3, "{k}");
        }
    }

    #[test]
    fn stopband_is_attenuated_when_downsampling() {
        // A tone just above the output Nyquist folds into the passband unless filtered:
        // 26.5 kHz at 96 kHz folds to 21.5 kHz; 27 kHz at 192 kHz folds to 21 kHz.
        for (rin, freq) in [(96000.0, 26500.0), (96000.0, 30000.0), (192000.0, 27000.0)] {
            let out = offline(1, rin / 48000.0, &sine(60000, freq, rin));
            let level = 20.0 * (rms(&out[300..out.len() - 300]) / (1.0 / 2f64.sqrt())).log10();
            assert!(level < -60.0, "{rin} {freq}: {level} dB");
        }
    }

    #[test]
    fn impulse_delay_is_zero_in_input_time() {
        let mut x = vec![0f32; 2000];
        x[1000] = 1.0;
        for step in [1.0, 2.0, 44100.0 / 48000.0] {
            let out = offline(1, step, &x);
            let peak = out
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
                .unwrap()
                .0;
            let expect = (1000.0 / step).round() as usize;
            assert!(peak.abs_diff(expect) <= 1, "{step}: {peak} vs {expect}");
        }
    }

    #[test]
    fn output_count_follows_ratio_and_finish_flushes() {
        let n = 48000;
        let step = 44100.0 / 48000.0;
        let out = offline_finished(1, step, &vec![0.0; n]);
        let expect = (n as f64 / step).ceil() as usize;
        assert!(out.len().abs_diff(expect) <= 1, "{} vs {expect}", out.len());
    }

    #[test]
    fn ratio_ramp_is_smooth_and_has_the_closed_form_position() {
        let (s0, s1, ramp) = (1.0, 1.0002, 24000u64);
        let mut r = Resampler::new(1, s0);
        r.set_step(s1, ramp).unwrap();
        let mut out = Vec::new();
        r.process(&sine(60000, 440.0, 48000.0), &mut out);
        let max_jump = out[200..]
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0f32, f32::max);
        let slope = 2.0 * std::f32::consts::PI * 440.0 / 48000.0;
        assert!(max_jump < slope * 1.01, "{max_jump} vs {slope}");
        assert_eq!(r.step(), s1);
        // pos_n = sum of the first n steps: s0 + k slew for k < ramp, then s1.
        let n = out.len() as f64;
        let (rf, slew) = (ramp as f64, (s1 - s0) / ramp as f64);
        let expect = rf * s0 + slew * rf * (rf - 1.0) / 2.0 + (n - rf) * s1 + 0.0;
        // The ramp's last step already equals s1 at k = ramp, so sum over k < ramp is exact.
        assert!(
            (r.position() - expect).abs() < 1e-6,
            "{} vs {expect}",
            r.position()
        );
    }

    #[test]
    fn ramp_split_independent() {
        let input = sine(10000, 500.0, 48000.0);
        let mut a = Resampler::new(1, 1.0);
        a.set_step(0.999, 5000).unwrap();
        let mut oa = Vec::new();
        a.process(&input, &mut oa);
        let mut b = Resampler::new(1, 1.0);
        b.set_step(0.999, 5000).unwrap();
        let mut ob = Vec::new();
        for c in input.chunks(333) {
            b.process(c, &mut ob);
        }
        assert_eq!(oa, ob);
    }

    #[test]
    fn set_step_rejects_bad_values() {
        let mut r = Resampler::new(1, 1.0);
        assert_eq!(r.set_step(f64::NAN, 0), Err(StepOutOfRange));
        assert_eq!(r.set_step(f64::INFINITY, 0), Err(StepOutOfRange));
        assert_eq!(r.set_step(0.0, 0), Err(StepOutOfRange));
        assert_eq!(r.set_step(1.02, 0), Err(StepOutOfRange));
        assert_eq!(r.set_step(0.98, 10), Err(StepOutOfRange));
        assert_eq!(r.step(), 1.0);
        assert!(r.set_step(1.005, 0).is_ok());
    }
}
