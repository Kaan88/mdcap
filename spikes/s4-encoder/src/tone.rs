//! A synthetic 440 Hz track from the Windows AAC-LC MFT. No audio device is opened.
use crate::{at, fail};
use std::mem::ManuallyDrop;
use windows::{
    core::*,
    Win32::{Media::MediaFoundation::*, System::Com::*},
};

pub struct Tone {
    pub asc: Vec<u8>,
    pub frames: Vec<Vec<u8>>,
}
pub const RATE: i64 = 48000;
pub const START: i64 = 594; // deliberately not a whole millisecond

pub unsafe fn bytes(s: &IMFSample) -> Result<Vec<u8>> {
    let b = s.ConvertToContiguousBuffer()?;
    let (mut ptr, mut len) = (std::ptr::null_mut(), 0);
    b.Lock(&mut ptr, None, Some(&mut len))?;
    let data = std::slice::from_raw_parts(ptr, len as usize).to_vec();
    b.Unlock()?;
    Ok(data)
}
pub(crate) unsafe fn media(sub: GUID) -> Result<IMFMediaType> {
    let t = MFCreateMediaType()?;
    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
    t.SetGUID(&MF_MT_SUBTYPE, &sub)?;
    t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32)?;
    t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
    t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
    if sub == MFAudioFormat_PCM {
        t.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
        t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 192000)?;
    } else {
        t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 16000)?;
        t.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
        t.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?;
    }
    Ok(t)
}
unsafe fn receive(m: &IMFTransform, cap: u32, frames: &mut Vec<Vec<u8>>) -> Result<()> {
    loop {
        let s = MFCreateSample()?;
        s.AddBuffer(&MFCreateMemoryBuffer(cap)?)?;
        let mut b = MFT_OUTPUT_DATA_BUFFER {
            pSample: ManuallyDrop::new(Some(s)),
            ..Default::default()
        };
        let r = m.ProcessOutput(0, std::slice::from_mut(&mut b), &mut 0);
        let sample = ManuallyDrop::take(&mut b.pSample);
        ManuallyDrop::drop(&mut b.pEvents);
        if matches!(&r,Err(e) if e.code()==MF_E_TRANSFORM_NEED_MORE_INPUT) {
            return Ok(());
        }
        at(r, "AAC output")?;
        frames.push(bytes(&sample.ok_or_else(|| fail("empty AAC sample"))?)?);
    }
}
impl Tone {
    pub unsafe fn new(seconds: u32) -> Result<Self> {
        let m: IMFTransform = CoCreateInstance(&AACMFTEncoder, None, CLSCTX_INPROC_SERVER)?;
        at(
            m.SetInputType(0, &media(MFAudioFormat_PCM)?, 0),
            "AAC PCM input",
        )?;
        at(
            m.SetOutputType(0, &media(MFAudioFormat_AAC)?, 0),
            "AAC raw output",
        )?;
        let t = m.GetOutputCurrentType(0)?;
        let mut data = vec![0; t.GetBlobSize(&MF_MT_USER_DATA)? as usize];
        t.GetBlob(&MF_MT_USER_DATA, &mut data, None)?;
        let asc = data
            .get(12..)
            .ok_or_else(|| fail("AAC type lacks HEAACWAVEINFO extension"))?
            .to_vec();
        let cap = m.GetOutputStreamInfo(0)?.cbSize;
        m.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        m.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        let mut frames = Vec::new();
        for n in 0..(seconds as i64 * RATE / 1024 + 4) {
            let mut pcm = Vec::with_capacity(4096);
            for i in 0..1024 {
                let phase = (n * 1024 + i) as f64 * 440. * std::f64::consts::TAU / RATE as f64;
                let word = (phase.sin() * 8192.) as i16;
                pcm.extend(word.to_le_bytes());
                pcm.extend(word.to_le_bytes());
            }
            let b = MFCreateMemoryBuffer(4096)?;
            let mut ptr = std::ptr::null_mut();
            b.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(pcm.as_ptr(), ptr, pcm.len());
            b.Unlock()?;
            b.SetCurrentLength(4096)?;
            let s = MFCreateSample()?;
            s.AddBuffer(&b)?;
            let stamp = |frame: i64| frame * 1024 * 10_000_000 / RATE;
            s.SetSampleTime(stamp(n))?;
            s.SetSampleDuration(stamp(n + 1) - stamp(n))?;
            m.ProcessInput(0, &s, 0)?;
            receive(&m, cap, &mut frames)?;
        }
        m.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)?;
        m.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
        receive(&m, cap, &mut frames)?;
        m.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0)?;
        Ok(Self { asc, frames })
    }
}
