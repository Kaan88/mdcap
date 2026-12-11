//! AV1: temporal units of the low-overhead OBU format turned into MP4 samples, the sequence
//! header read for profile, level, tier, bit depth and chroma, and the `av1C` configuration
//! record built from it.
//!
//! The AV1 binding to ISO BMFF wants samples without temporal delimiters, and padding and tile
//! list and redundant frame header OBUs left out. Every OBU in a sample carries its size.
//! Sync samples carry a sequence header before the first frame header.
//!
//! Deliberately not here: frame header parsing (the encoder says which samples are key frames),
//! metadata OBUs for HDR (the colour boxes carry it), and operating points past the first.

use crate::Error;
use crate::bits::{Bits, Out, leb128, put_leb128};

/// The OBU types this module tells apart.
pub const OBU_SEQUENCE_HEADER: u8 = 1;
pub const OBU_TEMPORAL_DELIMITER: u8 = 2;
pub const OBU_REDUNDANT_FRAME_HEADER: u8 = 7;
pub const OBU_TILE_LIST: u8 = 8;
pub const OBU_PADDING: u8 = 15;

/// One OBU as found in a temporal unit: its type, the whole OBU (header, extension and size
/// field included) and its payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Obu<'a> {
    pub kind: u8,
    pub whole: &'a [u8],
    pub header: &'a [u8],
    pub payload: &'a [u8],
}

/// Splits a temporal unit into OBUs. An OBU without a size field runs to the end of the data
/// (as allowed for the last OBU). A forbidden bit set, or a size past the end, stops the list
/// there; what was read before is returned.
pub fn obus(data: &[u8]) -> Vec<Obu<'_>> {
    let mut rest = data;
    std::iter::from_fn(|| take_obu(&mut rest)).collect()
}

/// Parses the entire encoder packet. A malformed tail makes the whole packet unusable.
pub fn checked_obus(mut data: &[u8]) -> Result<Vec<Obu<'_>>, Error> {
    let mut obus = Vec::new();
    while !data.is_empty() {
        obus.push(
            take_obu(&mut data).ok_or(Error::BadCodecHeader("truncated or malformed AV1 OBU"))?,
        );
    }
    Ok(obus)
}

fn take_obu<'a>(data: &mut &'a [u8]) -> Option<Obu<'a>> {
    let h = *data.first()?;
    if h & 0x81 != 0 {
        return None;
    }
    let hlen = if h & 4 != 0 { 2 } else { 1 };
    let (header, rest) = data.split_at_checked(hlen)?;
    if header.get(1).is_some_and(|ext| ext & 7 != 0) {
        return None;
    }
    let (size, len) = if h & 2 != 0 {
        let (size, len) = leb128(rest)?;
        (usize::try_from(size).ok()?, len)
    } else {
        (rest.len(), 0)
    };
    let (whole, rest) = data.split_at_checked(hlen.checked_add(len)?.checked_add(size)?)?;
    *data = rest;
    Some(Obu {
        kind: (h >> 3) & 15,
        whole,
        header,
        payload: &whole[hlen + len..],
    })
}

pub fn check_key_payload(obus: &[Obu<'_>]) -> Result<(), Error> {
    let present = obus
        .iter()
        .position(|o| matches!(o.kind, 3 | 6))
        .is_some_and(|at| {
            let frame = &obus[at];
            if frame.kind == 6 {
                frame.payload.len() > 1
            } else {
                !frame.payload.is_empty()
                    && obus[at + 1..]
                        .iter()
                        .take_while(|o| !matches!(o.kind, 2 | 3 | 6))
                        .any(|o| o.kind == 4 && !o.payload.is_empty())
            }
        });
    present
        .then_some(())
        .ok_or(Error::BadCodecHeader("AV1 key has no frame payload"))
}

/// One AV1 temporal unit made into an MP4 sample: the sample data, and the sequence header OBU
/// if the unit had one (whole, with its size field).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TemporalUnit {
    pub sample: Vec<u8>,
    pub sequence_header: Option<Vec<u8>>,
}

/// Makes a temporal unit into a sample: temporal delimiters, padding and tile lists are left
/// out, and an OBU written without its size field gets one.
pub fn temporal_unit(data: &[u8]) -> TemporalUnit {
    pack_obus(&obus(data))
}

pub(crate) fn pack_obus(obus: &[Obu<'_>]) -> TemporalUnit {
    let mut tu = TemporalUnit::default();
    for o in obus {
        if matches!(
            o.kind,
            OBU_TEMPORAL_DELIMITER | OBU_REDUNDANT_FRAME_HEADER | OBU_PADDING | OBU_TILE_LIST
        ) {
            continue;
        }
        let whole = sized(o);
        if o.kind == OBU_SEQUENCE_HEADER && tu.sequence_header.is_none() {
            tu.sequence_header = Some(whole.clone());
        }
        tu.sample.extend_from_slice(&whole);
    }
    tu
}

fn sized(o: &Obu) -> Vec<u8> {
    if o.header[0] & 0x02 != 0 {
        return o.whole.to_vec();
    }
    let mut v = o.header.to_vec();
    v[0] |= 0x02;
    put_leb128(&mut v, o.payload.len() as u64);
    v.extend_from_slice(o.payload);
    v
}

/// What the sequence header says that the file needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SequenceHeader {
    pub profile: u8,
    pub level: u8,
    pub tier: u8,
    pub high_bitdepth: bool,
    pub twelve_bit: bool,
    pub monochrome: bool,
    pub subsampling_x: bool,
    pub subsampling_y: bool,
    pub chroma_sample_position: u8,
    pub colour: crate::entry::Colour,
    /// The largest frame size, in pixels.
    pub width: u32,
    pub height: u32,
}

/// Reads the payload of a sequence header OBU (section 5.5 of the AV1 specification) as far as
/// the colour configuration. Anything malformed or cut short gives [`Error::BadCodecHeader`].
pub fn parse_sequence_header(payload: &[u8]) -> Result<SequenceHeader, Error> {
    read_seq(payload).ok_or(Error::BadCodecHeader("AV1 sequence header"))
}

fn read_seq(p: &[u8]) -> Option<SequenceHeader> {
    let mut b = Bits::new(p);
    let profile = b.bits(3)? as u8;
    if profile > 2 {
        return None;
    }
    b.bit()?;
    let reduced = b.flag()?;
    let (mut level, mut tier) = (0u8, 0u8);
    let mut order_hint = false;
    if reduced {
        level = b.bits(5)? as u8;
    } else {
        let mut decoder_model = false;
        let mut delay_len = 0;
        if b.flag()? {
            b.skip(64)?;
            if b.flag()? {
                b.uvlc()?;
            }
            decoder_model = b.flag()?;
            if decoder_model {
                delay_len = b.bits(5)? + 1;
                b.skip(32 + 5 + 5)?;
            }
        }
        let initial_delay = b.flag()?;
        let points = b.bits(5)? + 1;
        for i in 0..points {
            b.bits(12)?;
            let l = b.bits(5)? as u8;
            let t = if l > 7 { b.bit()? as u8 } else { 0 };
            if i == 0 {
                level = l;
                tier = t;
            }
            if decoder_model && b.flag()? {
                b.skip(2 * delay_len as usize + 1)?;
            }
            if initial_delay && b.flag()? {
                b.bits(4)?;
            }
        }
    }
    let wb = b.bits(4)? + 1;
    let hb = b.bits(4)? + 1;
    let width = b.bits(wb)? + 1;
    let height = b.bits(hb)? + 1;
    if !reduced && b.flag()? {
        b.bits(4)?;
        b.bits(3)?;
    }
    b.skip(3)?;
    if !reduced {
        b.skip(4)?;
        order_hint = b.flag()?;
        if order_hint {
            b.skip(2)?;
        }
        let force_sct = if b.flag()? { 2 } else { b.bit()? };
        if force_sct > 0 && !b.flag()? {
            b.bit()?;
        }
        if order_hint {
            b.bits(3)?;
        }
    }
    let _ = order_hint;
    b.skip(3)?;
    let high = b.flag()?;
    let twelve = profile == 2 && high && b.flag()?;
    let mono = profile != 1 && b.flag()?;
    let (mut cp, mut tc, mut mc) = (2, 2, 2);
    if b.flag()? {
        cp = b.bits(8)?;
        tc = b.bits(8)?;
        mc = b.bits(8)?;
    }
    let (sx, sy, mut csp, full_range);
    csp = 0;
    if mono {
        full_range = b.flag()?;
        (sx, sy) = (true, true);
    } else if cp == 1 && tc == 13 && mc == 0 {
        full_range = true;
        (sx, sy) = (false, false);
    } else {
        full_range = b.flag()?;
        if profile == 0 {
            (sx, sy) = (true, true);
        } else if profile == 1 {
            (sx, sy) = (false, false);
        } else if twelve {
            let x = b.flag()?;
            let y = if x { b.flag()? } else { false };
            (sx, sy) = (x, y);
        } else {
            (sx, sy) = (true, false);
        }
        if sx && sy {
            csp = b.bits(2)? as u8;
        }
    }
    Some(SequenceHeader {
        profile,
        level,
        tier,
        high_bitdepth: high,
        twelve_bit: twelve,
        monochrome: mono,
        subsampling_x: sx,
        subsampling_y: sy,
        chroma_sample_position: csp,
        colour: crate::entry::Colour {
            primaries: cp as u16,
            transfer: tc as u16,
            matrix: mc as u16,
            full_range,
        },
        width,
        height,
    })
}

/// Builds the payload of an `av1C` box (the AV1CodecConfigurationRecord) from a whole sequence
/// header OBU, which is also stored as the record's configuration OBU.
pub fn config(sequence_header_obu: &[u8]) -> Result<(Vec<u8>, SequenceHeader), Error> {
    let bad = Error::BadCodecHeader("AV1 sequence header");
    let o = obus(sequence_header_obu)
        .into_iter()
        .next()
        .ok_or(bad.clone())?;
    if o.kind != OBU_SEQUENCE_HEADER {
        return Err(bad);
    }
    let s = parse_sequence_header(o.payload)?;
    let mut out = Out::new();
    out.u8(0x81);
    out.u8((s.profile << 5) | (s.level & 0x1f));
    out.u8((s.tier << 7)
        | ((s.high_bitdepth as u8) << 6)
        | ((s.twelve_bit as u8) << 5)
        | ((s.monochrome as u8) << 4)
        | ((s.subsampling_x as u8) << 3)
        | ((s.subsampling_y as u8) << 2)
        | s.chroma_sample_position);
    out.u8(0);
    out.bytes(&sized(&o));
    Ok((out.buf, s))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;

    #[test]
    fn a_temporal_unit_loses_its_delimiter_and_padding_and_keeps_the_rest_in_order() {
        let seq = av1_sequence_header_obu(1920, 1080, false);
        let frame = obu(6, &[0x10, 1, 2, 3]);
        let data = [obu(2, &[]), seq.clone(), obu(15, &[0; 3]), frame.clone()].concat();
        let tu = temporal_unit(&data);
        assert_eq!(tu.sample, [seq.clone(), frame].concat());
        assert_eq!(tu.sequence_header, Some(seq));
        assert_eq!(obus(&data).len(), 4);
    }

    #[test]
    fn an_obu_without_a_size_field_gets_one_and_a_broken_tail_is_dropped() {
        let data = [obu(2, &[]), vec![(6 << 3), 9, 9, 9]].concat();
        let tu = temporal_unit(&data);
        assert_eq!(tu.sample, vec![(6 << 3) | 2, 3, 9, 9, 9]);
        assert!(tu.sequence_header.is_none());
        assert_eq!(obus(&[0x32, 5, 1]).len(), 0);
        assert_eq!(obus(&[0x80, 0]).len(), 0);
        assert!(temporal_unit(&[]).sample.is_empty());
        let ext = [(6 << 3) | 4 | 2, 0x20, 1, 7];
        assert_eq!(obus(&ext)[0].header, &[(6 << 3) | 4 | 2, 0x20]);
        assert_eq!(obus(&ext)[0].payload, &[7]);
    }

    #[test]
    fn the_sequence_header_gives_profile_level_depth_and_chroma() {
        let o = av1_sequence_header_obu(1920, 1080, false);
        let s = parse_sequence_header(obus(&o)[0].payload).unwrap();
        assert_eq!(
            (s.profile, s.level, s.tier, s.width, s.height),
            (0, 8, 0, 1920, 1080)
        );
        assert!(!s.high_bitdepth && !s.monochrome && s.subsampling_x && s.subsampling_y);
        let o = av1_sequence_header_obu(3440, 1440, true);
        let s = parse_sequence_header(obus(&o)[0].payload).unwrap();
        assert!(s.high_bitdepth);
        assert_eq!((s.width, s.height), (3440, 1440));
        assert!(parse_sequence_header(&[0xff]).is_err());
        assert!(parse_sequence_header(&[]).is_err());
    }

    #[test]
    fn the_config_record_starts_with_marker_and_version_and_holds_the_sequence_header() {
        let o = av1_sequence_header_obu(1280, 720, true);
        let (c, _) = config(&o).unwrap();
        assert_eq!(&c[..4], &[0x81, 8, 0x4c, 0]);
        assert_eq!(&c[4..], &o[..]);
        assert!(config(&obu(6, &[1])).is_err());
        assert!(config(&[]).is_err());
    }
}
