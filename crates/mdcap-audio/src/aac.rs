//! AAC-LC encoder (step R12): the Windows Media Foundation AAC MFT, 48 kHz stereo.
//!
//! Input is interleaved stereo f32 at 48 kHz (the R10 output). It is clamped to +-1.0 (sums of
//! several sources can exceed it) and converted to 16-bit PCM, the MFT's input format.
//! Output is raw access units (no ADTS) plus the AudioSpecificConfig for the muxer.
//!
//! Time is an absolute sample counter. Packet `n` starts at sample `n * 1024` (relative to the
//! encoder's own origin; the recorder adds the origin) and `AacPacket::time_100ns` is that
//! sample position in 100 ns units, ready for `push_audio`. PCM is handed to the MFT only in
//! whole 1,024-sample blocks.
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
const CH: usize = 2;

/// One raw AAC access unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AacPacket {
    pub data: Vec<u8>,
    /// Start sample on the encoder's counter (a multiple of 1,024).
    pub start_sample: u64,
    /// Start in 100 ns units on the encoder's clock.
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

pub fn samples_to_100ns(samples: u64) -> i64 {
    ((samples as u128 * 10_000_000 + RATE as u128 / 2) / RATE as u128) as i64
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
    finished: bool,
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
            // S_FALSE or a different apartment model are fine: MF works in either.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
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
            let out_cap = mft.GetOutputStreamInfo(0)?.cbSize.max(1024);
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self {
                mft,
                out_cap,
                asc,
                pending: Vec::new(),
                fed: 0,
                finished: false,
            })
        }
    }

    /// The AudioSpecificConfig for `FragmentWriter::new`.
    pub fn audio_specific_config(&self) -> &[u8] {
        &self.asc
    }

    /// Whole-block end on the counter: where [`pause`](Self::pause) would stop.
    pub fn block_end(&self) -> u64 {
        self.fed
    }

    /// Feeds interleaved stereo f32. A trailing odd sample is ignored. Returns the packets
    /// the MFT has ready (none until its first 64 ms or so of input).
    pub fn push(&mut self, pcm: &[f32]) -> AudioResult<Vec<AacPacket>> {
        if self.finished {
            return Err("AAC encoder already finished".into());
        }
        self.pending.extend_from_slice(&pcm[..pcm.len() & !1]);
        let mut out = Vec::new();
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
            end_sample: self.fed,
            end_100ns: samples_to_100ns(self.fed),
            discarded_samples: discarded,
        }
    }

    /// Stop: zero-pads a pending partial block, drains once and returns the remaining
    /// packets. Works the same while paused. The encoder cannot be used afterwards.
    pub fn finish(&mut self) -> AudioResult<Vec<AacPacket>> {
        if self.finished {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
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
            let start = samples_to_100ns(self.fed);
            sample.SetSampleTime(start)?;
            sample.SetSampleDuration(samples_to_100ns(self.fed + AAC_BLOCK as u64) - start)?;
            self.mft.ProcessInput(0, &sample, 0)?;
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
                let start_sample = hns_to_samples(sample.GetSampleTime()?) / AAC_BLOCK as u64
                    * AAC_BLOCK as u64;
                out.push(AacPacket {
                    data,
                    start_sample,
                    time_100ns: samples_to_100ns(start_sample),
                });
            }
        }
    }
}

impl Drop for AacEncoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = MFShutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn check_clock(p: &[AacPacket]) {
        for (i, w) in p.windows(2).enumerate() {
            assert_eq!(
                w[1].start_sample,
                w[0].start_sample + AAC_BLOCK as u64,
                "gap at {i}"
            );
        }
        assert!(p.iter().all(|p| !p.data.is_empty() && p.start_sample % 1024 == 0));
    }

    #[test]
    fn config_is_lc_48k_stereo() {
        let e = AacEncoder::new().unwrap();
        assert_eq!(&e.audio_specific_config()[..2], &[0x11, 0x90]);
    }

    #[test]
    fn continuous_clock_and_single_drain() {
        let mut e = AacEncoder::new().unwrap();
        let mut all = Vec::new();
        // Odd chunk sizes, over-range input and NaN.
        let mut pos = 0;
        for n in [700, 5000, 333, 12_000, 1] {
            let mut pcm = tone(pos, n, 3.0);
            pcm[0] = f32::NAN;
            all.extend(e.push(&pcm).unwrap());
            pos += n as u64;
        }
        let live = all.len();
        all.extend(e.finish().unwrap());
        check_clock(&all);
        assert_eq!(all[0].start_sample, 0);
        assert!(all.len() > live);
        // 18034 samples is 17 whole blocks and a padded 18th.
        assert_eq!(all.len(), 18);
        assert!(e.finish().unwrap().is_empty());
        assert!(e.push(&[0.0, 0.0]).is_err());
    }

    #[test]
    fn pause_reports_block_end_and_resumes_continuously() {
        let mut e = AacEncoder::new().unwrap();
        let mut all = e.push(&tone(0, 12 * 1024 + 500, 0.5)).unwrap();
        let p = e.pause();
        assert_eq!(p.end_sample, 12 * 1024);
        assert_eq!(p.discarded_samples, 500);
        assert_eq!(p.end_100ns, samples_to_100ns(12 * 1024));
        // Pausing again changes nothing; nothing was drained.
        assert_eq!(
            e.pause(),
            PauseBlock {
                discarded_samples: 0,
                ..p
            }
        );
        all.extend(e.push(&tone(12 * 1024, 12 * 1024, 0.5)).unwrap());
        all.extend(e.finish().unwrap());
        check_clock(&all);
        // 24 blocks fed, one clock: the resumed blocks continue from the block end.
        assert_eq!(all.len(), 24);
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
        assert_eq!(all.len(), 12);
    }
}
