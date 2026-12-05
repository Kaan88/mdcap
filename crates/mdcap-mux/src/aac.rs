//! AAC-LC: the AudioSpecificConfig read for the sample rate and channels, and the `esds` box
//! (an MPEG-4 elementary stream descriptor) built around it.
//!
//! Deliberately not here: AAC with SBR or PS (HE-AAC), ADTS headers (Media Foundation gives raw
//! frames), and bit rate fields (written as zero, meaning unknown).

use crate::Error;
use crate::bits::{Bits, Out};

const RATES: [u32; 13] = [
    96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
];

/// What the AudioSpecificConfig says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioConfig {
    pub sample_rate: u32,
    pub channels: u16,
}

/// Reads an AudioSpecificConfig (ISO/IEC 14496-3, 1.6.2.1) as far as the channel configuration.
/// Only AAC-LC (object type 2) with a channel configuration from 1 to 7 is taken; anything else
/// gives [`Error::BadAudioConfig`].
pub fn parse_config(asc: &[u8]) -> Result<AudioConfig, Error> {
    config_and_frame_samples(asc).map(|(config, _)| config)
}

pub(crate) fn config_and_frame_samples(asc: &[u8]) -> Result<(AudioConfig, u32), Error> {
    read(asc).ok_or(Error::BadAudioConfig)
}

fn read(asc: &[u8]) -> Option<(AudioConfig, u32)> {
    let mut b = Bits::new(asc);
    let mut aot = b.bits(5)?;
    if aot == 31 {
        aot = 32 + b.bits(6)?;
    }
    if aot != 2 {
        return None;
    }
    let idx = b.bits(4)?;
    let sample_rate = if idx == 15 {
        b.bits(24)?
    } else {
        *RATES.get(idx as usize)?
    };
    let ch = b.bits(4)?;
    let channels = match ch {
        1..=6 => ch as u16,
        7 => 8,
        _ => return None,
    };
    let samples = if b.bits(1) == Some(1) { 960 } else { 1024 };
    (sample_rate > 0).then_some((
        AudioConfig {
            sample_rate,
            channels,
        },
        samples,
    ))
}

fn descriptor(o: &mut Out, tag: u8, body: &[u8]) {
    o.u8(tag);
    // Four-byte form of the expandable length, as most muxers write it.
    let n = body.len() as u32;
    o.u8(0x80 | ((n >> 21) & 0x7f) as u8);
    o.u8(0x80 | ((n >> 14) & 0x7f) as u8);
    o.u8(0x80 | ((n >> 7) & 0x7f) as u8);
    o.u8((n & 0x7f) as u8);
    o.bytes(body);
}

/// Builds the whole `esds` box for an AAC-LC track: an ES descriptor holding a decoder config
/// descriptor (object type 0x40, audio stream) with the AudioSpecificConfig as its decoder
/// specific info, and the SL config descriptor that MP4 requires.
pub fn esds(asc: &[u8]) -> Vec<u8> {
    let mut dsi = Out::new();
    descriptor(&mut dsi, 0x05, asc);
    let mut dcd = Out::new();
    dcd.u8(0x40);
    dcd.u8(0x15);
    dcd.u24(0);
    dcd.u32(0);
    dcd.u32(0);
    dcd.bytes(&dsi.buf);
    let mut es = Out::new();
    es.u16(0);
    es.u8(0);
    descriptor(&mut es, 0x04, &dcd.buf);
    descriptor(&mut es, 0x06, &[0x02]);
    let mut o = Out::new();
    let b = o.open_full(b"esds", 0, 0);
    descriptor(&mut o, 0x03, &es.buf);
    o.close(b);
    o.buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aac_lc_frame_length_flag_selects_the_packet_sample_count() {
        assert_eq!(config_and_frame_samples(&[0x11, 0x90]).unwrap().1, 1024);
        assert_eq!(config_and_frame_samples(&[0x11, 0x94]).unwrap().1, 960);
    }

    #[test]
    fn the_usual_configs_read_as_their_rate_and_channels() {
        assert_eq!(
            parse_config(&[0x12, 0x10]),
            Ok(AudioConfig {
                sample_rate: 44100,
                channels: 2
            })
        );
        assert_eq!(
            parse_config(&[0x11, 0x90]),
            Ok(AudioConfig {
                sample_rate: 48000,
                channels: 2
            })
        );
        assert_eq!(parse_config(&[0x11, 0x88]).unwrap().channels, 1);
        // Explicit rate (index 15) of 48000.
        let e = [0x17, 0x80, 0x5d, 0xc0, 0x10];
        assert_eq!(parse_config(&e).unwrap().sample_rate, 48000);
    }

    #[test]
    fn other_object_types_and_short_input_are_refused() {
        assert_eq!(parse_config(&[0x2b, 0x92]), Err(Error::BadAudioConfig));
        assert_eq!(parse_config(&[0x12]), Err(Error::BadAudioConfig));
        assert_eq!(parse_config(&[]), Err(Error::BadAudioConfig));
        assert_eq!(parse_config(&[0x12, 0x00]), Err(Error::BadAudioConfig));
    }

    #[test]
    fn the_esds_nests_the_descriptors_with_their_lengths() {
        let e = esds(&[0x11, 0x90]);
        assert_eq!(&e[4..8], b"esds");
        assert_eq!(
            u32::from_be_bytes(e[0..4].try_into().unwrap()) as usize,
            e.len()
        );
        // ES descriptor at 12, its length covers the rest.
        assert_eq!(e[12], 3);
        assert_eq!(e[16] as usize, e.len() - 17);
        // Decoder config descriptor after ES_ID and flags.
        assert_eq!(&e[20..23], &[4, 0x80, 0x80]);
        assert_eq!(&e[25..27], &[0x40, 0x15]);
        // Decoder specific info, then the SL descriptor.
        assert_eq!(&e[38..45], &[5, 0x80, 0x80, 0x80, 2, 0x11, 0x90]);
        assert_eq!(&e[45..], &[6, 0x80, 0x80, 0x80, 1, 2]);
    }
}
