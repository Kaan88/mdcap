//! Test-only Media Foundation AAC decoder, used to measure and check the encoder.
use crate::aac::AacPacket;
use std::mem::ManuallyDrop;
use windows::Win32::{Media::MediaFoundation::*, System::Com::*};

/// Decodes raw access units to mono-per-channel f32 `(left, right)`. `type_` is the
/// encoder's output media type (it carries the AudioSpecificConfig).
pub fn decode(type_: &IMFMediaType, packets: &[AacPacket]) -> (Vec<f32>, Vec<f32>) {
    unsafe {
        let dec: IMFTransform =
            CoCreateInstance(&CMSAACDecMFT, None, CLSCTX_INPROC_SERVER).unwrap();
        dec.SetInputType(0, type_, 0).unwrap();
        let mut i = 0;
        loop {
            let o = dec
                .GetOutputAvailableType(0, i)
                .expect("no PCM16 decoder output");
            if o.GetGUID(&MF_MT_SUBTYPE).unwrap() == MFAudioFormat_PCM
                && o.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE).unwrap() == 16
            {
                dec.SetOutputType(0, &o, 0).unwrap();
                break;
            }
            i += 1;
        }
        dec.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
            .unwrap();
        dec.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
            .unwrap();
        let cap = dec.GetOutputStreamInfo(0).unwrap().cbSize.max(65536);
        let mut pcm: Vec<f32> = Vec::new();
        let drain = |dec: &IMFTransform, pcm: &mut Vec<f32>| {
            loop {
                let s = MFCreateSample().unwrap();
                s.AddBuffer(&MFCreateMemoryBuffer(cap).unwrap()).unwrap();
                let mut o = MFT_OUTPUT_DATA_BUFFER {
                    pSample: ManuallyDrop::new(Some(s)),
                    ..Default::default()
                };
                let r = dec.ProcessOutput(0, std::slice::from_mut(&mut o), &mut 0);
                let s = ManuallyDrop::take(&mut o.pSample);
                ManuallyDrop::drop(&mut o.pEvents);
                match r {
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return,
                    r => r.unwrap(),
                }
                let b = s.unwrap().ConvertToContiguousBuffer().unwrap();
                let (mut p, mut n) = (std::ptr::null_mut(), 0);
                b.Lock(&mut p, None, Some(&mut n)).unwrap();
                let v = std::slice::from_raw_parts(p, n as usize);
                pcm.extend(
                    v.as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| i16::from_le_bytes(*c) as f32 / 32768.0),
                );
                b.Unlock().unwrap();
            }
        };
        for p in packets {
            let b = MFCreateMemoryBuffer(p.data.len() as u32).unwrap();
            let mut ptr = std::ptr::null_mut();
            b.Lock(&mut ptr, None, None).unwrap();
            std::ptr::copy_nonoverlapping(p.data.as_ptr(), ptr, p.data.len());
            b.Unlock().unwrap();
            b.SetCurrentLength(p.data.len() as u32).unwrap();
            let s = MFCreateSample().unwrap();
            s.AddBuffer(&b).unwrap();
            dec.ProcessInput(0, &s, 0).unwrap();
            drain(&dec, &mut pcm);
        }
        dec.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)
            .unwrap();
        dec.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0).unwrap();
        drain(&dec, &mut pcm);
        // Drop the encoder's silent lead-in block so indices are the user's sample numbers.
        let l = pcm.iter().step_by(2).skip(1024).copied().collect();
        let r = pcm.iter().skip(1).step_by(2).skip(1024).copied().collect();
        (l, r)
    }
}

/// Deterministic noise burst of `len` samples, amplitude up to `amp`.
pub fn burst(seed: u32, len: usize, amp: f32) -> Vec<f32> {
    let mut x = seed;
    (0..len)
        .map(|_| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((x >> 8) as f32 / 8_388_608.0 - 1.0) * amp
        })
        .collect()
}

/// Best lag in samples (-8..max) of `reference` in `decoded` from `at`, with the normalised
/// correlation there (1.0 is a perfect match).
pub fn lag_of(decoded: &[f32], reference: &[f32], at: usize, max: usize) -> (i64, f32) {
    let e_ref: f32 = reference.iter().map(|r| r * r).sum();
    let mut best = (0, f32::MIN);
    for lag in -8..max as i64 {
        let start = (at as i64 + lag) as usize;
        let seg = decoded.get(start..start + reference.len());
        let Some(seg) = seg else { continue };
        let dot: f32 = reference.iter().zip(seg).map(|(r, d)| r * d).sum();
        let e_seg: f32 = seg.iter().map(|d| d * d).sum();
        let score = dot / (e_ref * e_seg).sqrt().max(1e-12);
        if score > best.1 {
            best = (lag, score);
        }
    }
    best
}
