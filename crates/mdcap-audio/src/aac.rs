//! AAC-LC encoder (step R12): the Windows Media Foundation AAC MFT, 48 kHz stereo.
//!
//! Input is interleaved stereo f32 at 48 kHz (the R10 output). It is clamped to +-1.0 (sums of
//! several sources can exceed it) and converted to 16-bit PCM, the MFT's input format.
//! Output is raw access units (no ADTS) plus the AudioSpecificConfig for the muxer.
//!
//! Input must be 48 kHz stereo, as the R10 resampler delivers it.
//!
//! Time is an absolute sample counter. Output packet `n` carries decoded samples
//! `n * 1024 ..` and is stamped from an emitted-packet counter (the MFT's own stamp is only
//! checked against it). The encoder delays sound by [`PRIMING_SAMPLES`], so
//! `AacPacket::time_100ns` is `n * 1024 - PRIMING_SAMPLES` in 100 ns units: a decoder that
//! plays the packets from that time reproduces each input sample at its input time. The first
//! packets would get negative times. Independently, the first packet always starts at
//! [`PRE_ROLL_SAMPLES`] before sample 0 (a silent lead-in block fed by `new()`, because the
//! encoder mutes its first ~500 samples), so its time is negative: `push_audio` counts it as
//! an expected trim (a time below the muxer's origin is trimmed). The recorder adds the audio
//! origin.
//! PCM is handed to the MFT only in whole 1,024-sample blocks.
//!
//! Pause contract (mdcap-mux NOTES.md): [`AacEncoder::pause`] stops feeding at the end of a
//! whole block and returns that block end. The encoder is left running and is not drained;
//! about two pre-pause packets stay inside it and come out with their pre-pause timestamps
//! after resumed PCM arrives. Resumed PCM is stamped continuously from the block end.
//! [`AacEncoder::finish`] drains once, at stop (also while paused).

use crate::AudioResult;
use std::mem::ManuallyDrop;
use windows::{
    Win32::{Media::MediaFoundation::*, System::Com::*},
    core::GUID,
};

pub const RATE: u32 = 48_000;
pub const AAC_BLOCK: usize = 1024;
/// Encoder delay in samples, measured with `tests::priming_is_measured` (impulse delay of
/// encode then Media Foundation decode).
pub const PRIMING_SAMPLES: i64 = 0;
/// The encoder mutes roughly its first 500 input samples (measured: a burst at sample 100 is
/// gone, one at 500 survives). `new()` therefore feeds one block of silence first; the packet
/// that carries it starts at user sample -1024, so its time is negative and the muxer trims it.
pub const PRE_ROLL_SAMPLES: i64 = 1024;
const CH: usize = 2;

/// One raw AAC access unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AacPacket {
    pub data: Vec<u8>,
    /// Start sample on the user's counter (a multiple of 1,024; -1,024 for the first packet).
    pub start_sample: i64,
    /// Presentation time in 100 ns units on the encoder's clock, priming removed (see the
    /// module doc); would be negative for the first packets if priming were not 0.
    pub time_100ns: i64,
}

/// Result of [`AacEncoder::pause`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PauseBlock {
    /// End of the last whole block fed, in samples. Resumed PCM continues from here.
    pub end_sample: u64,
    /// The same in 100 ns units: the video checkpoint and first resumed key time.
    pub end_100ns: i64,
    /// Samples of a partial block that were pending and are discarded (less than 1,024).
    pub discarded_samples: usize,
}

pub fn samples_to_100ns(samples: i64) -> i64 {
    let v =
        ((samples.unsigned_abs() as u128 * 10_000_000 + RATE as u128 / 2) / RATE as u128) as i64;
    if samples < 0 { -v } else { v }
}

fn hns_to_samples(hns: i64) -> u64 {
    ((hns.max(0) as u128 * RATE as u128 + 5_000_000) / 10_000_000) as u64
}

pub struct AacEncoder {
    mft: IMFTransform,
    out_cap: u32,
    asc: Vec<u8>,
    /// Interleaved pending samples, always less than one block between calls.
    pending: Vec<f32>,
    /// Samples handed to the MFT (a multiple of 1,024).
    fed: u64,
    /// Packets taken out of the MFT.
    emitted: u64,
    finished: bool,
    /// Packets already produced by the lead-in block, returned by the first call.
    backlog: Vec<AacPacket>,
    /// A terminal error happened; later calls return an error.
    failed: bool,
    // Dropped in this order after `mft`: MF shutdown, then COM.
    _mf: MfGuard,
    _com: ComGuard,
}

/// Balances a successful `CoInitializeEx`; absent when the thread already had another mode.
struct ComGuard(bool);
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() }
        }
    }
}

struct MfGuard;
impl Drop for MfGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

fn media(sub: GUID) -> windows::core::Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        t.SetGUID(&MF_MT_SUBTYPE, &sub)?;
        t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
        t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, CH as u32)?;
        if sub == MFAudioFormat_PCM {
            t.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
            t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 192_000)?;
        } else {
            t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 16_000)?;
            t.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
            t.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?;
        }
        Ok(t)
    }
}

impl AacEncoder {
    pub fn new() -> AudioResult<Self> {
        unsafe {
            // An STA thread answers RPC_E_CHANGED_MODE: MF works there too, nothing to undo.
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let com = if hr == windows::Win32::Foundation::RPC_E_CHANGED_MODE {
                ComGuard(false)
            } else {
                hr.ok()?;
                ComGuard(true)
            };
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
            let mf = MfGuard;
            let mft: IMFTransform = CoCreateInstance(&AACMFTEncoder, None, CLSCTX_INPROC_SERVER)?;
            mft.SetInputType(0, &media(MFAudioFormat_PCM)?, 0)?;
            mft.SetOutputType(0, &media(MFAudioFormat_AAC)?, 0)?;
            let t = mft.GetOutputCurrentType(0)?;
            let mut blob = vec![0; t.GetBlobSize(&MF_MT_USER_DATA)? as usize];
            t.GetBlob(&MF_MT_USER_DATA, &mut blob, None)?;
            // The 12-byte HEAACWAVEINFO extension precedes the AudioSpecificConfig.
            let asc = blob
                .get(12..)
                .filter(|a| !a.is_empty())
                .ok_or("AAC type has no AudioSpecificConfig")?
                .to_vec();
            let out_cap = mft.GetOutputStreamInfo(0)?.cbSize.max(8192);
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            let mut enc = Self {
                mft,
                out_cap,
                asc,
                pending: Vec::new(),
                fed: 0,
                emitted: 0,
                finished: false,
                failed: false,
                backlog: Vec::new(),
                _mf: mf,
                _com: com,
            };
            let mut backlog = Vec::new();
            enc.feed_block(&vec![0.0; AAC_BLOCK * CH], &mut backlog)?;
            enc.backlog = backlog;
            Ok(enc)
        }
    }

    /// The AudioSpecificConfig for `FragmentWriter::new`.
    pub fn audio_specific_config(&self) -> &[u8] {
        &self.asc
    }

    /// Whole-block end on the counter: where [`pause`](Self::pause) would stop.
    pub fn block_end(&self) -> u64 {
        self.fed - PRE_ROLL_SAMPLES as u64
    }

    /// Feeds interleaved stereo f32. A trailing odd sample is ignored. Returns the packets
    /// the MFT has ready (none until its first 64 ms or so of input).
    pub fn push(&mut self, pcm: &[f32]) -> AudioResult<Vec<AacPacket>> {
        // Interleaved stereo at 48 kHz is the caller's contract (R10 output).
        if self.failed {
            return Err("AAC encoder failed earlier".into());
        }
        if self.finished {
            return Err("AAC encoder already finished".into());
        }
        self.pending.extend_from_slice(&pcm[..pcm.len() & !1]);
        let mut out = std::mem::take(&mut self.backlog);
        while self.pending.len() >= AAC_BLOCK * CH {
            let block: Vec<f32> = self.pending.drain(..AAC_BLOCK * CH).collect();
            self.feed_block(&block, &mut out)?;
        }
        Ok(out)
    }

    /// Pause: stop feeding at the end of the last whole block, drop the partial tail, leave
    /// the MFT running and undrained. Packets still inside it appear on later `push` calls.
    pub fn pause(&mut self) -> PauseBlock {
        let discarded = self.pending.len() / CH;
        self.pending.clear();
        PauseBlock {
            end_sample: self.block_end(),
            end_100ns: samples_to_100ns(self.block_end() as i64),
            discarded_samples: discarded,
        }
    }

    /// Stop: zero-pads a pending partial block, drains once and returns the remaining
    /// packets. Works the same while paused. The encoder cannot be used afterwards.
    pub fn finish(&mut self) -> AudioResult<Vec<AacPacket>> {
        if self.failed {
            return Err("AAC encoder failed earlier".into());
        }
        if self.finished {
            return Ok(Vec::new());
        }
        let mut out = std::mem::take(&mut self.backlog);
        if !self.pending.is_empty() {
            let mut block = std::mem::take(&mut self.pending);
            block.resize(AAC_BLOCK * CH, 0.0);
            self.feed_block(&block, &mut out)?;
        }
        self.finished = true;
        unsafe {
            self.mft
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)?;
            self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
        }
        self.receive(&mut out)?;
        Ok(out)
    }

    fn feed_block(&mut self, block: &[f32], out: &mut Vec<AacPacket>) -> AudioResult<()> {
        let mut bytes = Vec::with_capacity(block.len() * 2);
        for &s in block {
            let s = if s.is_nan() { 0.0 } else { s.clamp(-1.0, 1.0) };
            bytes.extend(((s * 32767.0).round() as i16).to_le_bytes());
        }
        unsafe {
            let buffer = MFCreateMemoryBuffer(bytes.len() as u32)?;
            let mut ptr = std::ptr::null_mut();
            buffer.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(bytes.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            let start = samples_to_100ns(self.fed as i64);
            sample.SetSampleTime(start)?;
            sample.SetSampleDuration(
                samples_to_100ns((self.fed + AAC_BLOCK as u64) as i64) - start,
            )?;
            if let Err(e) = self.mft.ProcessInput(0, &sample, 0) {
                self.finished = true;
                self.failed = true;
                return Err(e.into());
            }
        }
        self.fed += AAC_BLOCK as u64;
        self.receive(out)
    }

    fn receive(&mut self, out: &mut Vec<AacPacket>) -> AudioResult<()> {
        unsafe {
            loop {
                let sample = MFCreateSample()?;
                sample.AddBuffer(&MFCreateMemoryBuffer(self.out_cap)?)?;
                let mut o = MFT_OUTPUT_DATA_BUFFER {
                    pSample: ManuallyDrop::new(Some(sample)),
                    ..Default::default()
                };
                let r = self
                    .mft
                    .ProcessOutput(0, std::slice::from_mut(&mut o), &mut 0);
                let sample = ManuallyDrop::take(&mut o.pSample);
                ManuallyDrop::drop(&mut o.pEvents);
                match r {
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                    r => r?,
                }
                let sample = sample.ok_or("AAC encoder returned no sample")?;
                let buf = sample.ConvertToContiguousBuffer()?;
                let (mut ptr, mut len) = (std::ptr::null_mut(), 0);
                buf.Lock(&mut ptr, None, Some(&mut len))?;
                let data = std::slice::from_raw_parts(ptr, len as usize).to_vec();
                buf.Unlock()?;
                let stream_sample = self.emitted * AAC_BLOCK as u64;
                let start_sample = stream_sample as i64 - PRE_ROLL_SAMPLES;
                let mft_sample = hns_to_samples(sample.GetSampleTime()?);
                if mft_sample != stream_sample {
                    self.finished = true;
                    self.failed = true;
                    return Err(format!(
                        "AAC packet {} is stamped at sample {mft_sample}, expected {stream_sample}",
                        self.emitted
                    )
                    .into());
                }
                self.emitted += 1;
                out.push(AacPacket {
                    data,
                    start_sample,
                    time_100ns: samples_to_100ns(start_sample - PRIMING_SAMPLES),
                });
            }
        }
    }
}

impl Drop for AacEncoder {
    fn drop(&mut self) {
        // The MFT field is released after this, then `_mf`, then `_com`.
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
    }
}

#[cfg(test)]
impl AacEncoder {
    pub(crate) fn output_type(&self) -> IMFMediaType {
        unsafe { self.mft.GetOutputCurrentType(0).unwrap() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aac_decode::{burst, decode, lag_of};

    fn tone(from: u64, n: usize, amp: f32) -> Vec<f32> {
        (0..n)
            .flat_map(|i| {
                let v = ((from + i as u64) as f32 * 440.0 * std::f32::consts::TAU / RATE as f32)
                    .sin()
                    * amp;
                [v, v]
            })
            .collect()
    }

    /// Silence of `n` samples with a noise burst at `at`.
    fn click(at: usize, n: usize) -> (Vec<f32>, Vec<f32>) {
        let b = burst(at as u32 + 1, 256, 0.8);
        let mut pcm = vec![0f32; 2 * n];
        for (i, v) in b.iter().enumerate() {
            pcm[2 * (at + i)] = *v;
            pcm[2 * (at + i) + 1] = *v;
        }
        (pcm, b)
    }

    fn check_clock(p: &[AacPacket]) {
        for (i, w) in p.windows(2).enumerate() {
            assert_eq!(
                w[1].start_sample,
                w[0].start_sample + AAC_BLOCK as i64,
                "gap at {i}"
            );
        }
        assert!(
            p.iter()
                .all(|p| !p.data.is_empty() && p.start_sample % 1024 == 0)
        );
    }

    fn energy(v: &[f32]) -> f32 {
        v.iter().map(|x| x * x).sum()
    }

    #[test]
    fn config_is_lc_48k_stereo() {
        let e = AacEncoder::new().unwrap();
        assert_eq!(&e.audio_specific_config()[..2], &[0x11, 0x90]);
    }

    #[test]
    fn times_remove_priming() {
        let mut e = AacEncoder::new().unwrap();
        let mut all = e.push(&tone(0, 6 * 1024, 0.5)).unwrap();
        all.extend(e.finish().unwrap());
        for p in &all {
            assert_eq!(
                p.time_100ns,
                samples_to_100ns(p.start_sample - PRIMING_SAMPLES)
            );
        }
    }

    /// Encoder then Media Foundation decoder: an impulse-like burst comes back at the lag
    /// `PRIMING_SAMPLES` (tolerance one sample) at the start, mid-stream, after a pause and
    /// resume, and in the last samples before stop.
    #[test]
    fn priming_is_measured() {
        let near = |l: (i64, f32), what: &str| {
            assert!(l.1 > 0.6, "{what}: weak match {:?}", l);
            assert!(
                (l.0 - PRIMING_SAMPLES).abs() <= 1,
                "{what}: lag {} vs priming {PRIMING_SAMPLES}",
                l.0
            );
        };
        // Start and mid-stream.
        for at in [64usize, 10_000] {
            let mut e = AacEncoder::new().unwrap();
            let (pcm, b) = click(at, 20 * 1024);
            let mut p = e.push(&pcm).unwrap();
            p.extend(e.finish().unwrap());
            let (l, _) = decode(&e.output_type(), &p);
            near(
                lag_of(&l, &b, at, 4096),
                &format!("start/mid at {at} len {}", l.len()),
            );
        }
        // After a pause: 12 blocks, 500 discarded, resume, burst 700 samples after resume.
        let mut e = AacEncoder::new().unwrap();
        let mut p = e.push(&tone(0, 12 * 1024 + 500, 0.3)).unwrap();
        e.pause();
        let (pcm, b) = click(700, 12 * 1024);
        p.extend(e.push(&pcm).unwrap());
        p.extend(e.finish().unwrap());
        let (l, _) = decode(&e.output_type(), &p);
        near(lag_of(&l, &b, 12 * 1024 + 700, 4096), "after resume");
        // End: burst in the last 256 real samples of a partial final block.
        let n = 15 * 1024 + 700;
        let (pcm, b) = click(n - 256, n);
        let mut e = AacEncoder::new().unwrap();
        let mut p = e.push(&pcm).unwrap();
        p.extend(e.finish().unwrap());
        let (l, _) = decode(&e.output_type(), &p);
        near(lag_of(&l, &b, n - 256, 4096), "end");
        assert!(l.len() >= n + PRIMING_SAMPLES as usize);
    }

    #[test]
    fn continuous_clock_and_single_drain() {
        let mut e = AacEncoder::new().unwrap();
        let mut all = Vec::new();
        let mut pos = 0;
        for n in [700, 5000, 333, 12_000, 1] {
            let mut pcm = tone(pos, n, 0.5);
            pcm[0] = f32::NAN;
            all.extend(e.push(&pcm).unwrap());
            pos += n as u64;
        }
        let live = all.len();
        all.extend(e.finish().unwrap());
        check_clock(&all);
        assert_eq!(all[0].start_sample, -PRE_ROLL_SAMPLES);
        assert!(all[0].time_100ns < 0 && all[1].time_100ns == 0);
        assert!(all.len() > live);
        // 18034 samples is 17 whole blocks and a padded 18th.
        assert_eq!(all.len(), 19);
        assert!(e.finish().unwrap().is_empty());
        assert!(e.push(&[0.0, 0.0]).is_err());
    }

    #[test]
    fn pause_holds_packets_and_resumes_continuously() {
        let mut e = AacEncoder::new().unwrap();
        let mut all = e.push(&tone(0, 12 * 1024 + 500, 0.5)).unwrap();
        let before = all.len();
        let p = e.pause();
        assert_eq!(p.end_sample, 12 * 1024);
        assert_eq!(p.discarded_samples, 500);
        assert_eq!(p.end_100ns, samples_to_100ns(12 * 1024));
        assert!(before < 12, "pause drained the encoder: {before} packets");
        assert_eq!(
            e.pause(),
            PauseBlock {
                discarded_samples: 0,
                ..p
            }
        );
        let resumed = e.push(&tone(12 * 1024, 12 * 1024, 0.5)).unwrap();
        // The held pre-pause packets come out first, with pre-pause times.
        assert_eq!(resumed[0].start_sample, before as i64 * 1024 - 1024);
        assert!(resumed[0].time_100ns < p.end_100ns);
        all.extend(resumed);
        all.extend(e.finish().unwrap());
        check_clock(&all);
        assert_eq!(all.len(), 25);
        assert_eq!(e.block_end(), 24 * 1024);
    }

    #[test]
    fn stop_while_paused_drains_held_packets() {
        let mut e = AacEncoder::new().unwrap();
        let live = e.push(&tone(0, 12 * 1024, 0.5)).unwrap();
        e.pause();
        let drained = e.finish().unwrap();
        assert!(!drained.is_empty());
        let mut all = live;
        all.extend(drained);
        check_clock(&all);
        assert_eq!(all.len(), 13);
    }

    #[test]
    fn over_range_input_is_clamped_not_wrapped() {
        let mut e = AacEncoder::new().unwrap();
        let mut p = e.push(&tone(0, 20 * 1024, 3.0)).unwrap();
        p.extend(e.finish().unwrap());
        let (l, _) = decode(&e.output_type(), &p);
        let mid = &l[8 * 1024..16 * 1024];
        let rms = (energy(mid) / mid.len() as f32).sqrt();
        // A sine clamped at +-1 from amplitude 3 is nearly square: RMS about 0.9.
        assert!((0.8..=1.0).contains(&rms), "rms {rms}");
    }

    #[test]
    fn left_and_right_stay_in_place() {
        for left in [true, false] {
            let mut e = AacEncoder::new().unwrap();
            let pcm: Vec<f32> = tone(0, 20 * 1024, 0.5)
                .chunks(2)
                .flat_map(|c| if left { [c[0], 0.0] } else { [0.0, c[1]] })
                .collect();
            let mut p = e.push(&pcm).unwrap();
            p.extend(e.finish().unwrap());
            let (l, r) = decode(&e.output_type(), &p);
            let (loud, quiet) = if left { (&l, &r) } else { (&r, &l) };
            assert!(energy(loud) > 100.0 * energy(quiet).max(1e-9));
        }
    }

    /// Manual cross-check against FFmpeg: ADTS dump of the packets, decoded to f32 stereo.
    /// `cargo test -p mdcap-audio ffmpeg_lag -- --ignored --nocapture`
    #[test]
    #[ignore = "needs Shutter Encoder ffmpeg.exe"]
    fn ffmpeg_lag() {
        let ffmpeg = "C:/Program Files/Shutter Encoder/app/Library/ffmpeg.exe";
        let at = 10_000;
        let (pcm, b) = click(at, 20 * 1024);
        let mut e = AacEncoder::new().unwrap();
        let mut p = e.push(&pcm).unwrap();
        p.extend(e.finish().unwrap());
        let mut adts = Vec::new();
        for pk in &p {
            let len = pk.data.len() + 7;
            adts.extend([
                0xff,
                0xf1,
                0x4c,
                0x80 | (len >> 11) as u8,
                (len >> 3) as u8,
                ((len & 7) << 5) as u8 | 0x1f,
                0xfc,
            ]);
            adts.extend(&pk.data);
        }
        let dir = std::env::temp_dir().join("mdcap-aac-lag");
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("t.aac");
        std::fs::write(&f, adts).unwrap();
        let out = std::process::Command::new(ffmpeg)
            .args(["-nostdin", "-v", "error", "-i"])
            .arg(&f)
            .args(["-f", "f32le", "-"])
            .output()
            .unwrap();
        assert!(out.status.success());
        let mut l: Vec<f32> = out
            .stdout
            .as_chunks::<8>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        l.drain(..PRE_ROLL_SAMPLES as usize);
        let (lag, score) = lag_of(&l, &b, at, 4096);
        println!(
            "ffmpeg decoded {} samples; lag {lag} score {score}",
            l.len()
        );
        assert!(score > 0.6 && (lag - PRIMING_SAMPLES).abs() <= 1);
    }

    #[test]
    fn works_on_an_sta_thread_and_failure_is_sticky() {
        std::thread::spawn(|| {
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
            let mut e = AacEncoder::new().unwrap();
            let mut p = e.push(&tone(0, 4 * 1024, 0.5)).unwrap();
            p.extend(e.finish().unwrap());
            assert_eq!(p.len(), 5);
            drop(e);
            unsafe { CoUninitialize() };
        })
        .join()
        .unwrap();
        let mut e = AacEncoder::new().unwrap();
        e.failed = true;
        assert!(e.push(&[0.0, 0.0]).is_err());
        assert!(e.finish().is_err());
    }
}
