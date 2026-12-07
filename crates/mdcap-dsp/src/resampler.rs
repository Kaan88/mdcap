//! Streaming polyphase windowed-sinc resampler (64 taps, 1024 phases, linear phase interpolation).
//!
//! Time model: output frame `k` is the signal evaluated at input time `pos_k`, where `pos_0 = 0`
//! and `pos_{k+1} = pos_k + step_k`. `step` is input frames per output frame (`in_rate / out_rate`
//! nominally). The step can be ramped, so drift is corrected smoothly instead of by jumps. The
//! position is continuous across packets, so any split of the input gives the same output.

const TAPS: usize = 64;
const HALF: usize = TAPS / 2; // HALF-1 taps before the position, HALF after
const PHASES: usize = 1024;
const KAISER_BETA: f64 = 9.0;
const CUTOFF_MARGIN: f64 = 0.95;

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

/// A streaming resampler for interleaved `f32` frames.
pub struct Resampler {
    channels: usize,
    /// `PHASES + 1` rows of `TAPS` coefficients.
    table: Vec<f32>,
    /// Interleaved input history; frame 0 of `buf` is absolute input frame `base`.
    buf: Vec<f32>,
    base: i64,
    pos: f64,
    step: f64,
    target: f64,
    /// Change of `step` per output frame while ramping.
    slew: f64,
    total_in: i64,
}

impl Resampler {
    /// `nominal_step` is `in_rate / out_rate`. The low-pass is designed for it (anti-aliasing
    /// when it is above 1) and kept for small ratio changes around it.
    pub fn new(channels: usize, nominal_step: f64) -> Self {
        assert!(channels > 0 && nominal_step > 0.0);
        let cutoff = CUTOFF_MARGIN * (1.0 / nominal_step).min(1.0); // of the input Nyquist
        let i0b = bessel_i0(KAISER_BETA);
        let mut table = vec![0f32; (PHASES + 1) * TAPS];
        for p in 0..=PHASES {
            let frac = p as f64 / PHASES as f64;
            let row: Vec<f64> = (0..TAPS)
                .map(|j| {
                    let x = (j as f64 - (HALF as f64 - 1.0)) - frac;
                    let r = x / HALF as f64;
                    let w = if r.abs() >= 1.0 {
                        0.0
                    } else {
                        bessel_i0(KAISER_BETA * (1.0 - r * r).sqrt()) / i0b
                    };
                    cutoff * sinc(cutoff * x) * w
                })
                .collect();
            let sum: f64 = row.iter().sum();
            for (j, v) in row.iter().enumerate() {
                table[p * TAPS + j] = (v / sum) as f32; // unit DC gain in every phase
            }
        }
        Self {
            channels,
            table,
            buf: vec![0.0; (HALF - 1) * channels],
            base: -((HALF - 1) as i64),
            pos: 0.0,
            step: nominal_step,
            target: nominal_step,
            slew: 0.0,
            total_in: 0,
        }
    }

    /// Current step (input frames per output frame).
    pub fn step(&self) -> f64 {
        self.step
    }

    /// Position of the next output frame in input frames (continuous across packets).
    pub fn position(&self) -> f64 {
        self.pos
    }

    /// Moves the step to `target` linearly over `over_output_frames` output frames
    /// (immediately when 0).
    pub fn set_step(&mut self, target: f64, over_output_frames: u64) {
        assert!(target > 0.0);
        self.target = target;
        if over_output_frames == 0 {
            self.step = target;
            self.slew = 0.0;
        } else {
            self.slew = (target - self.step) / over_output_frames as f64;
        }
    }

    /// Feeds interleaved input and appends the output that can be computed to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        assert!(input.len().is_multiple_of(self.channels));
        self.buf.extend_from_slice(input);
        self.total_in += (input.len() / self.channels) as i64;
        let avail = self.base + (self.buf.len() / self.channels) as i64;
        self.run(avail, None, out);
        // Drop history no later output needs.
        let keep_from = self.pos.floor() as i64 - (HALF as i64 - 1);
        if keep_from > self.base {
            let drop = ((keep_from - self.base) as usize * self.channels).min(self.buf.len());
            self.buf.drain(..drop);
            self.base += (drop / self.channels) as i64;
        }
    }

    /// Ends the stream: outputs the remaining frames whose position is inside the input received.
    pub fn finish(&mut self, out: &mut Vec<f32>) {
        self.buf.extend(std::iter::repeat_n(0.0, (HALF + 1) * self.channels));
        let avail = self.base + (self.buf.len() / self.channels) as i64;
        self.run(avail, Some(self.total_in as f64), out);
    }

    fn run(&mut self, avail: i64, limit: Option<f64>, out: &mut Vec<f32>) {
        let ch = self.channels;
        loop {
            let i = self.pos.floor() as i64;
            if i + HALF as i64 >= avail || limit.is_some_and(|l| self.pos >= l) {
                break;
            }
            let frac = (self.pos - i as f64) * PHASES as f64;
            let p = frac as usize;
            let w = (frac - p as f64) as f32;
            let a = &self.table[p * TAPS..(p + 1) * TAPS];
            let b = &self.table[(p + 1) * TAPS..(p + 2) * TAPS];
            let start = (i - (HALF as i64 - 1) - self.base) as usize * ch;
            for c in 0..ch {
                let mut acc = 0f32;
                for j in 0..TAPS {
                    acc += (a[j] + (b[j] - a[j]) * w) * self.buf[start + j * ch + c];
                }
                out.push(acc);
            }
            self.pos += self.step;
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(n: usize, freq: f64, rate: f64) -> Vec<f32> {
        (0..n)
            .map(|i| (2.0 * std::f64::consts::PI * freq * i as f64 / rate).sin() as f32)
            .collect()
    }

    fn offline(ch: usize, step: f64, input: &[f32]) -> Vec<f32> {
        let mut r = Resampler::new(ch, step);
        let mut out = Vec::new();
        r.process(input, &mut out);
        out
    }

    fn rms(x: &[f32]) -> f64 {
        (x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
    }

    #[test]
    fn arbitrary_splits_equal_offline_at_three_rates() {
        for (rin, rout) in [(44100.0, 48000.0), (48000.0, 48000.0), (96000.0, 48000.0)] {
            let step = rin / rout;
            let input = sine(20000 * 2, 1000.0, rin); // interleaved stereo
            let reference = offline(2, step, &input);
            let mut r = Resampler::new(2, step);
            let mut out = Vec::new();
            let (mut at, mut n) = (0, 1usize);
            while at < input.len() {
                let len = (n * 2).min(input.len() - at);
                r.process(&input[at..at + len], &mut out);
                at += len;
                n = n * 7 % 311 + 1; // odd sizes, including 1 frame
            }
            assert_eq!(out, reference, "{rin}");
        }
    }

    #[test]
    fn dc_gain_is_unity() {
        for step in [44100.0 / 48000.0, 1.0, 2.0, 1.0002] {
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
        // 30 kHz at 96 kHz would fold to 18 kHz at 48 kHz unless filtered.
        let out = offline(1, 2.0, &sine(40000, 30000.0, 96000.0));
        let level = 20.0 * (rms(&out[200..out.len() - 200]) / (1.0 / 2f64.sqrt())).log10();
        assert!(level < -60.0, "{level} dB");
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
        let mut r = Resampler::new(1, 44100.0 / 48000.0);
        let mut out = Vec::new();
        r.process(&vec![0.0; n], &mut out);
        r.finish(&mut out);
        let expect = (n as f64 * 48000.0 / 44100.0).ceil() as usize;
        assert!(out.len().abs_diff(expect) <= 1, "{} vs {expect}", out.len());
    }

    #[test]
    fn ratio_ramp_is_smooth_and_continuous() {
        let mut r = Resampler::new(1, 1.0);
        r.set_step(1.0002, 24000);
        let mut out = Vec::new();
        r.process(&sine(60000, 440.0, 48000.0), &mut out);
        let max_jump = out[200..].windows(2).map(|w| (w[1] - w[0]).abs()).fold(0f32, f32::max);
        let slope = 2.0 * std::f32::consts::PI * 440.0 / 48000.0;
        assert!(max_jump < slope * 1.01, "{max_jump} vs {slope}");
        assert_eq!(r.step(), 1.0002);
        assert!(r.position() > out.len() as f64);
    }

    #[test]
    fn ramp_split_independent() {
        let input = sine(10000, 500.0, 48000.0);
        let mut a = Resampler::new(1, 1.0);
        a.set_step(0.999, 5000);
        let mut oa = Vec::new();
        a.process(&input, &mut oa);
        let mut b = Resampler::new(1, 1.0);
        b.set_step(0.999, 5000);
        let mut ob = Vec::new();
        for c in input.chunks(333) {
            b.process(c, &mut ob);
        }
        assert_eq!(oa, ob);
    }
}
