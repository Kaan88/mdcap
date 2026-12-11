//! H.264: Annex B byte streams turned into the length-prefixed samples of MP4, the sequence
//! parameter set read for size and profile, and the `avcC` configuration record built from the
//! parameter sets.
//!
//! The Annex B splitter here also serves HEVC, whose byte stream has the same start codes.
//!
//! Deliberately not here: slice parsing (the encoder says which samples are key frames), VUI
//! timing (sample times come from the caller), and more than one sequence parameter set in use.

use crate::Error;
use crate::bits::{Bits, Out, unescape};

/// The H.264 parameters taken from an AVC sample entry for Annex B decoding.
pub struct DecoderConfig {
    nal_length: usize,
    pub parameter_sets: Vec<u8>,
}

impl DecoderConfig {
    pub fn from_entry(entry: &[u8]) -> Result<Self, Error> {
        let bad = Error::BadCodecHeader("AVC decoder configuration");
        let data = entry
            .get(86..)
            .and_then(|children| crate::boxes::child(children, b"avcC"))
            .filter(|data| data.len() >= 7 && data[0] == 1)
            .ok_or_else(|| bad.clone())?;
        let mut rest = &data[6..];
        let mut parameter_sets = Vec::new();
        let sps = data[5] & 31;
        for _ in 0..sps {
            append_nal(&mut rest, 2, &mut parameter_sets).ok_or_else(|| bad.clone())?;
        }
        let (&pps, mut rest) = rest.split_first().ok_or_else(|| bad.clone())?;
        for _ in 0..pps {
            append_nal(&mut rest, 2, &mut parameter_sets).ok_or_else(|| bad.clone())?;
        }
        if sps == 0 || pps == 0 {
            return Err(bad);
        }
        Ok(Self {
            nal_length: usize::from(data[4] & 3) + 1,
            parameter_sets,
        })
    }

    /// Appends a length-prefixed MP4 access unit as start-code-delimited NAL units.
    pub fn append_sample(&self, mut bytes: &[u8], out: &mut Vec<u8>) -> Result<(), Error> {
        while !bytes.is_empty() {
            append_nal(&mut bytes, self.nal_length, out)
                .ok_or(Error::Malformed("invalid H.264 sample NAL length"))?;
        }
        Ok(())
    }
}

fn append_nal(bytes: &mut &[u8], length_size: usize, out: &mut Vec<u8>) -> Option<()> {
    let (length, data) = bytes.split_at_checked(length_size)?;
    let len = length
        .iter()
        .fold(0usize, |n, &b| (n << 8) | usize::from(b));
    let (nal, rest) = data.split_at_checked(len)?;
    if nal.is_empty() {
        return None;
    }
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(nal);
    *bytes = rest;
    Some(())
}

/// Splits an Annex B byte stream into its NAL units (without start codes). Bytes before the
/// first start code are dropped, and zero bytes just before a start code (the first byte of a
/// four-byte start code, or trailing zeros) are not part of the unit before it. A stream with no
/// start code gives no units.
pub fn nal_units(stream: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= stream.len() {
        if stream[i] == 0 && stream[i + 1] == 0 && stream[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::new();
    for (k, &s) in starts.iter().enumerate() {
        let mut e = if k + 1 < starts.len() {
            starts[k + 1] - 3
        } else {
            stream.len()
        };
        while e > s && stream[e - 1] == 0 && k + 1 < starts.len() {
            e -= 1;
        }
        if e > s {
            out.push(&stream[s..e]);
        }
    }
    out
}

/// Writes NAL units as MP4 sample data: each one after its length in four bytes.
pub fn length_prefixed(units: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(units.iter().map(|u| u.len() + 4).sum());
    for u in units {
        out.extend_from_slice(&(u.len() as u32).to_be_bytes());
        out.extend_from_slice(u);
    }
    out
}

/// One H.264 access unit taken apart: the sample data for the file (length-prefixed, without
/// parameter sets and access unit delimiters) and the parameter sets it carried.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AccessUnit {
    pub sample: Vec<u8>,
    pub sps: Vec<Vec<u8>>,
    pub pps: Vec<Vec<u8>>,
}

/// Takes an H.264 Annex B access unit apart. Sequence parameter sets (type 7) and picture
/// parameter sets (type 8) go out of band, as `avc1` wants them in the sample entry; access
/// unit delimiters (type 9), end of sequence and stream (10, 11) and filler (12) are dropped;
/// everything else, SEI included, stays in the sample.
pub fn access_unit(stream: &[u8]) -> AccessUnit {
    let mut au = AccessUnit::default();
    let mut keep = Vec::new();
    for u in nal_units(stream) {
        match u[0] & 0x1f {
            7 => au.sps.push(u.to_vec()),
            8 => au.pps.push(u.to_vec()),
            9..=12 => {}
            _ => keep.push(u),
        }
    }
    au.sample = length_prefixed(&keep);
    au
}

/// What the sequence parameter set says that the file needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sps {
    pub profile: u8,
    pub colour: Option<crate::entry::Colour>,
    pub constraints: u8,
    pub level: u8,
    pub chroma_format: u32,
    pub bit_depth_luma: u32,
    pub bit_depth_chroma: u32,
    /// Picture size in pixels, after the cropping window.
    pub width: u32,
    pub height: u32,
}

/// Reads an H.264 sequence parameter set (the NAL unit, header byte included) as far as the
/// picture size. Anything malformed or cut short gives [`Error::BadCodecHeader`].
pub fn parse_sps(nal: &[u8]) -> Result<Sps, Error> {
    let bad = Error::BadCodecHeader("H.264 sequence parameter set");
    if nal.len() < 4 || nal[0] & 0x1f != 7 {
        return Err(bad);
    }
    let rbsp = unescape(&nal[1..]);
    read_sps(&rbsp).ok_or(bad)
}

fn read_sps(rbsp: &[u8]) -> Option<Sps> {
    let mut b = Bits::new(rbsp);
    let profile = b.bits(8)? as u8;
    let constraints = b.bits(8)? as u8;
    let level = b.bits(8)? as u8;
    b.ue()?;
    let (mut chroma_format, mut depth_l, mut depth_c) = (1, 8, 8);
    if matches!(
        profile,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        chroma_format = b.ue()?;
        if chroma_format > 3 {
            return None;
        }
        if chroma_format == 3 {
            b.bit()?;
        }
        depth_l = b.ue()?.checked_add(8)?;
        depth_c = b.ue()?.checked_add(8)?;
        b.bit()?;
        if b.flag()? {
            for i in 0..if chroma_format != 3 { 8 } else { 12 } {
                if b.flag()? {
                    let size = if i < 6 { 16 } else { 64 };
                    let (mut last, mut next) = (8i32, 8i32);
                    for _ in 0..size {
                        if next != 0 {
                            next = (last + b.se()? + 256) % 256;
                        }
                        if next != 0 {
                            last = next;
                        }
                    }
                }
            }
        }
    }
    b.ue()?; // log2_max_frame_num_minus4
    match b.ue()? {
        0 => {
            b.ue()?;
        }
        1 => {
            b.bit()?;
            b.se()?;
            b.se()?;
            for _ in 0..b.ue()?.min(255) {
                b.se()?;
            }
        }
        _ => {}
    }
    b.ue()?; // max_num_ref_frames
    b.bit()?;
    let w_mbs = b.ue()? as u64 + 1;
    let h_units = b.ue()? as u64 + 1;
    let frame_mbs_only = b.flag()?;
    if !frame_mbs_only {
        b.bit()?;
    }
    b.bit()?;
    let (mut l, mut r, mut t, mut bo) = (0u64, 0u64, 0u64, 0u64);
    if b.flag()? {
        l = b.ue()? as u64;
        r = b.ue()? as u64;
        t = b.ue()? as u64;
        bo = b.ue()? as u64;
    }
    let field = if frame_mbs_only { 1 } else { 2 };
    let (sub_w, sub_h) = match chroma_format {
        1 => (2, 2),
        2 => (2, 1),
        _ => (1, 1),
    };
    let (cx, cy) = if chroma_format == 0 {
        (1, field)
    } else {
        (sub_w, sub_h * field)
    };
    let width = (w_mbs * 16).checked_sub(cx * (l + r))?;
    let height = (h_units * 16 * field).checked_sub(cy * (t + bo))?;
    let colour = if b.flag()? { b.vui_colour()? } else { None };
    Some(Sps {
        profile,
        colour,
        constraints,
        level,
        chroma_format,
        bit_depth_luma: depth_l,
        bit_depth_chroma: depth_c,
        width: u32::try_from(width).ok()?,
        height: u32::try_from(height).ok()?,
    })
}

/// Builds the payload of an `avcC` box (the AVCDecoderConfigurationRecord of ISO/IEC 14496-15)
/// from the sequence and picture parameter sets, with four-byte NAL lengths. The first sequence
/// parameter set gives profile and level; the high profiles get the chroma and bit depth fields.
pub fn config(sps: &[Vec<u8>], pps: &[Vec<u8>]) -> Result<(Vec<u8>, Sps), Error> {
    let first = sps.first().ok_or(Error::MissingParameterSets)?;
    if pps.is_empty() {
        return Err(Error::MissingParameterSets);
    }
    let info = parse_sps(first)?;
    let mut o = Out::new();
    o.u8(1);
    o.u8(info.profile);
    o.u8(info.constraints);
    o.u8(info.level);
    o.u8(0xfc | 3);
    o.u8(0xe0 | sps.len().min(31) as u8);
    for s in sps.iter().take(31) {
        o.u16(s.len() as u16);
        o.bytes(s);
    }
    o.u8(pps.len().min(255) as u8);
    for p in pps.iter().take(255) {
        o.u16(p.len() as u16);
        o.bytes(p);
    }
    if matches!(info.profile, 100 | 110 | 122 | 144) {
        o.u8(0xfc | info.chroma_format as u8);
        o.u8(0xf8 | (info.bit_depth_luma - 8) as u8);
        o.u8(0xf8 | (info.bit_depth_chroma - 8) as u8);
        o.u8(0);
    }
    Ok((o.buf, info))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;

    #[test]
    fn start_codes_of_three_and_four_bytes_both_split_the_stream() {
        let s = [
            9, 0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2, 0, 0, 0, 0, 1, 0x65, 0, 0,
        ];
        let u = nal_units(&s);
        assert_eq!(u, vec![&[0x67, 1][..], &[0x68, 2], &[0x65, 0, 0]]);
        assert!(nal_units(&[1, 2, 3]).is_empty());
        assert!(nal_units(&[]).is_empty());
    }

    #[test]
    fn units_are_written_after_their_four_byte_lengths() {
        assert_eq!(
            length_prefixed(&[&[7, 8], &[9]]),
            vec![0, 0, 0, 2, 7, 8, 0, 0, 0, 1, 9]
        );
    }

    #[test]
    fn an_access_unit_loses_its_parameter_sets_and_delimiter_but_keeps_sei_and_slices() {
        let (sps, pps) = (h264_sps(1920, 1080, false), h264_pps());
        let s = annex_b(&[
            &[0x09, 0xf0],
            &sps,
            &pps,
            &[0x06, 5, 1, 0x80],
            &[0x65, 0x88, 1, 2],
        ]);
        let au = access_unit(&s);
        assert_eq!(au.sps, vec![sps]);
        assert_eq!(au.pps, vec![pps]);
        assert_eq!(
            au.sample,
            length_prefixed(&[&[0x06, 5, 1, 0x80], &[0x65, 0x88, 1, 2]])
        );
    }

    #[test]
    fn the_sequence_parameter_set_gives_the_cropped_size_and_profile() {
        let s = parse_sps(&h264_sps(1920, 1080, false)).unwrap();
        assert_eq!(
            (s.profile, s.level, s.width, s.height),
            (66, 42, 1920, 1080)
        );
        let s = parse_sps(&h264_sps(1278, 718, true)).unwrap();
        assert_eq!((s.profile, s.chroma_format, s.bit_depth_luma), (100, 1, 8));
        assert_eq!((s.width, s.height), (1278, 718));
        assert!(parse_sps(&[0x67, 66]).is_err());
        assert!(parse_sps(&h264_pps()).is_err());
        assert!(parse_sps(&[]).is_err());
    }

    #[test]
    fn the_config_record_holds_the_parameter_sets_and_high_profile_fields() {
        let (sps, pps) = (h264_sps(640, 480, false), h264_pps());
        let (c, info) = config(std::slice::from_ref(&sps), std::slice::from_ref(&pps)).unwrap();
        assert_eq!(&c[..6], &[1, 66, sps[2], 42, 0xff, 0xe1]);
        assert_eq!(&c[6..8], &(sps.len() as u16).to_be_bytes());
        assert_eq!(&c[8..8 + sps.len()], &sps[..]);
        assert_eq!(c[8 + sps.len()], 1);
        assert_eq!(c.len(), 8 + sps.len() + 3 + pps.len());
        assert_eq!(info.width, 640);
        let (c, _) = config(&[h264_sps(640, 480, true)], std::slice::from_ref(&pps)).unwrap();
        assert_eq!(&c[c.len() - 4..], &[0xfd, 0xf8, 0xf8, 0]);
        assert_eq!(config(&[], &[pps]), Err(Error::MissingParameterSets));
        assert_eq!(config(&[sps], &[]), Err(Error::MissingParameterSets));
    }
}
