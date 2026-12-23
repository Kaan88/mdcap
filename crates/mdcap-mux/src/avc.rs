//! H.264: Annex B byte streams turned into the length-prefixed samples of MP4, the sequence
//! parameter set read for size and profile, and the `avcC` configuration record built from the
//! parameter sets.
//!
//! The Annex B splitter here also serves HEVC, whose byte stream has the same start codes.
//!
//! The desktop recording path edits only SPS colour signalling. Its SPS parser keeps the exact
//! RBSP bit ranges for every field outside the video signal description.

use crate::Error;
use crate::bits::{Bits, Out, unescape};
use crate::entry::Colour;
use std::ops::Range;

/// The H.264 parameters taken from an AVC sample entry for Annex B decoding.
pub struct DecoderConfig {
    pub(crate) nal_length: usize,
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

pub(crate) fn append_nal(bytes: &mut &[u8], length_size: usize, out: &mut Vec<u8>) -> Option<()> {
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
        append_unit(&mut out, u);
    }
    out
}

fn append_unit(out: &mut Vec<u8>, nal: &[u8]) {
    out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
    out.extend_from_slice(nal);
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
    extract_access_unit(stream, false, <[u8]>::to_vec, |sei| Some(sei.to_vec()))
}

/// One access unit of a desktop sRGB recording.
pub(crate) struct RecordingUnit {
    pub unit: AccessUnit,
    /// A subset SPS was kept as the encoder wrote it.
    pub subset_sps: bool,
    /// An SEI states a preferred transfer function. It now states sRGB.
    pub alternative_transfer: bool,
}

/// The transfer function of desktop sRGB (IEC 61966-2-1).
pub(crate) const SRGB_TRANSFER: u8 = 13;

/// `avc3` keeps parameter sets in the samples as well as supplying an initial `avcC`.
///
/// Every statement of the transfer function is made to say sRGB: the SPS, and an
/// alternative_transfer_characteristics SEI, which a decoder prefers over the SPS. An SEI
/// unit that cannot be read whole is left out of the sample, because what it states is
/// unknown and SEI is not needed to decode.
pub(crate) fn recording_access_unit(stream: &[u8], logged_fallback: &mut bool) -> RecordingUnit {
    let mut subset_sps = false;
    let mut alternative_transfer = false;
    let unit = extract_access_unit(
        stream,
        true,
        |nal| match desktop_srgb_sps(nal) {
            Some(sps) => sps,
            None => {
                subset_sps |= nal[0] & 31 == 15;
                if !*logged_fallback {
                    eprintln!(
                        "record: preserving original H.264 SPS because its RBSP could not be verified"
                    );
                    *logged_fallback = true;
                }
                nal.to_vec()
            }
        },
        |nal| match crate::sei::with_alternative_transfer(nal, 1, SRGB_TRANSFER) {
            Some((_, false)) => Some(nal.to_vec()),
            Some((rbsp, true)) => {
                alternative_transfer = true;
                Some([&nal[..1], &escape(&rbsp)[..]].concat())
            }
            None => {
                eprintln!("record: leaving out an H.264 SEI that could not be read");
                None
            }
        },
    );
    RecordingUnit {
        unit,
        subset_sps,
        alternative_transfer,
    }
}

/// The preferred transfer functions stated by the SEI of an access unit. An SEI that
/// cannot be read whole is an error: what it states is unknown.
pub(crate) fn alternative_transfers(stream: &[u8]) -> Result<Vec<u8>, Error> {
    let mut found = Vec::new();
    for nal in nal_units(stream) {
        if nal[0] & 0x1f == 6 {
            found.extend(
                crate::sei::alternative_transfers(nal, 1)
                    .ok_or(Error::BadCodecHeader("unreadable H.264 SEI"))?,
            );
        }
    }
    Ok(found)
}

fn extract_access_unit(
    stream: &[u8],
    in_band: bool,
    mut rewrite: impl FnMut(&[u8]) -> Vec<u8>,
    mut sei: impl FnMut(&[u8]) -> Option<Vec<u8>>,
) -> AccessUnit {
    let mut au = AccessUnit::default();
    au.sample.reserve(stream.len());
    for u in nal_units(stream) {
        match u[0] & 0x1f {
            6 => {
                if let Some(sei) = sei(u) {
                    append_unit(&mut au.sample, &sei);
                }
            }
            7 => {
                let sps = rewrite(u);
                if in_band {
                    append_unit(&mut au.sample, &sps);
                }
                au.sps.push(sps);
            }
            8 => {
                if in_band {
                    append_unit(&mut au.sample, u);
                }
                au.pps.push(u.to_vec());
            }
            9..=12 => {}
            15 if in_band => append_unit(&mut au.sample, &rewrite(u)),
            _ => append_unit(&mut au.sample, u),
        }
    }
    au
}

/// What the sequence parameter set says that the file needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sps {
    pub profile: u8,
    pub colour: Option<Colour>,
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
    let mut bits = Bits::new(&rbsp);
    let mut info = read_sps_prefix(&mut bits).ok_or(bad)?;
    // A damaged tail can still leave both the raster and the video signal description
    // readable. This path never rewrites an SPS based on the partial information.
    if nal[0] & 0x80 == 0 && escape(&rbsp) == nal[1..] && bits.flag() == Some(true) {
        info.colour = bits.vui_colour().flatten();
    }
    Ok(info)
}

fn high_syntax(profile: u8) -> bool {
    matches!(
        profile,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135 | 144
    )
}

fn read_sps_prefix(b: &mut Bits<'_>) -> Option<Sps> {
    let profile = b.bits(8)? as u8;
    let constraints = b.bits(8)? as u8;
    let level = b.bits(8)? as u8;
    if b.ue()? > 31 {
        return None;
    }
    let (mut chroma_format, mut depth_l, mut depth_c) = (1, 8, 8);
    let mut separate_colour_plane = false;
    if high_syntax(profile) {
        chroma_format = b.ue()?;
        if chroma_format > 3 {
            return None;
        }
        if chroma_format == 3 {
            separate_colour_plane = b.flag()?;
        }
        depth_l = b.ue()?.checked_add(8)?;
        depth_c = b.ue()?.checked_add(8)?;
        if depth_l > 14 || depth_c > 14 {
            return None;
        }
        b.bit()?;
        if b.flag()? {
            for i in 0..if chroma_format != 3 { 8 } else { 12 } {
                if b.flag()? {
                    let size = if i < 6 { 16 } else { 64 };
                    let (mut last, mut next) = (8i64, 8i64);
                    for _ in 0..size {
                        if next != 0 {
                            let delta = b.se()?;
                            if !(-128..=127).contains(&delta) {
                                return None;
                            }
                            next = (last + i64::from(delta)).rem_euclid(256);
                        }
                        if next != 0 {
                            last = next;
                        }
                    }
                }
            }
        }
    } else if !matches!(profile, 66 | 77 | 88) {
        return None;
    }
    if b.ue()? > 12 {
        // log2_max_frame_num_minus4
        return None;
    }
    match b.ue()? {
        0 => {
            if b.ue()? > 12 {
                return None;
            }
        }
        1 => {
            b.bit()?;
            b.se()?;
            b.se()?;
            let cycle = b.ue()?;
            if cycle > 255 {
                return None;
            }
            for _ in 0..cycle {
                b.se()?;
            }
        }
        2 => {}
        _ => return None,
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
    let (cx, cy) = if chroma_format == 0 || separate_colour_plane {
        (1, field)
    } else {
        (sub_w, sub_h * field)
    };
    let width = (w_mbs * 16).checked_sub(cx * (l + r))?;
    let height = (h_units * 16 * field).checked_sub(cy * (t + bo))?;
    Some(Sps {
        profile,
        colour: None,
        constraints,
        level,
        chroma_format,
        bit_depth_luma: depth_l,
        bit_depth_chroma: depth_c,
        width: u32::try_from(width).ok()?,
        height: u32::try_from(height).ok()?,
    })
}

/// A validated ordinary AVC SPS, stored as syntax bit ranges. Keeping the original bits
/// preserves even unrelated fields such as custom scaling lists and HRD timing exactly.
struct SpsLayout {
    header: u8,
    rbsp: Vec<u8>,
    vui_flag: usize,
    signal: Option<(Range<usize>, u32)>,
    end: usize,
}

impl SpsLayout {
    fn parse(nal: &[u8]) -> Option<Self> {
        let (&header, ebsp) = nal.split_first()?;
        if header & 0x9f != 7 || header & 0x60 == 0 {
            return None;
        }
        let rbsp = unescape(ebsp);
        if escape(&rbsp) != ebsp {
            return None;
        }
        let mut bits = Bits::new(&rbsp);
        let info = read_sps_prefix(&mut bits)?;
        // Keep extension profiles intact. Their NALs can depend on syntax outside the
        // ordinary AVC SPS contract used by this rewriter.
        if !matches!(info.profile, 66 | 77 | 88 | 44 | 100 | 110 | 122 | 244)
            || info.constraints & 3 != 0
        {
            return None;
        }
        let vui_flag = bits.position();
        let signal = if bits.flag()? {
            Some(read_vui(&mut bits)?)
        } else {
            None
        };
        let end = bits.position();
        if !bits.flag()? {
            return None;
        }
        while !bits.position().is_multiple_of(8) {
            if bits.flag()? {
                return None;
            }
        }
        (bits.position() == rbsp.len() * 8).then_some(Self {
            header,
            rbsp,
            vui_flag,
            signal,
            end,
        })
    }

    fn write(&self, colour: Option<Colour>) -> Vec<u8> {
        let mut bits = SpsBits::default();
        let copy = |bits: &mut SpsBits, range: Range<usize>| {
            let mut original = Bits::new(&self.rbsp);
            original.skip(range.start).expect("validated SPS range");
            for _ in range {
                bits.put(1, original.bit().expect("validated SPS bit"));
            }
        };
        if let Some(colour) = colour {
            let video_format = match &self.signal {
                Some((signal, format)) => {
                    copy(&mut bits, 0..signal.start);
                    *format
                }
                None => {
                    copy(&mut bits, 0..self.vui_flag);
                    bits.put(3, 0b100); // VUI present, aspect ratio and overscan absent
                    5 // unspecified video format, the inferred value when absent
                }
            };
            bits.put(1, 1); // video_signal_type_present_flag
            bits.put(3, video_format);
            bits.put(1, u32::from(colour.full_range));
            bits.put(1, 1); // colour_description_present_flag
            for value in [colour.primaries, colour.transfer, colour.matrix] {
                bits.put(8, value.into());
            }
            if let Some((signal, _)) = &self.signal {
                copy(&mut bits, signal.end..self.end);
            } else {
                bits.put(6, 0); // chroma location, timing, both HRDs, pic_struct, restriction
            }
        } else {
            copy(&mut bits, 0..self.end);
        }
        bits.put(1, 1); // rbsp_stop_one_bit; the writer zero-fills the last byte
        let mut nal = vec![self.header];
        nal.extend(escape(&bits.bytes));
        nal
    }
}

fn read_vui(b: &mut Bits<'_>) -> Option<(Range<usize>, u32)> {
    if b.flag()? && b.bits(8)? == 255 {
        b.skip(32)?; // extended sample aspect ratio
    }
    if b.flag()? {
        b.bit()?; // overscan appropriate
    }
    let start = b.position();
    let format = if b.flag()? {
        let format = b.bits(3)?;
        b.bit()?; // full range
        if b.flag()? {
            b.skip(24)?;
        }
        format
    } else {
        5
    };
    let signal = start..b.position();
    if b.flag()? {
        b.ue()?;
        b.ue()?;
    }
    if b.flag()? {
        b.skip(65)?; // num_units_in_tick, time_scale, fixed_frame_rate_flag
    }
    let nal_hrd = b.flag()?;
    if nal_hrd {
        read_hrd(b)?;
    }
    let vcl_hrd = b.flag()?;
    if vcl_hrd {
        read_hrd(b)?;
    }
    if nal_hrd || vcl_hrd {
        b.bit()?; // low_delay_hrd_flag
    }
    b.bit()?; // pic_struct_present_flag
    if b.flag()? {
        b.bit()?; // motion_vectors_over_pic_boundaries_flag
        for _ in 0..6 {
            b.ue()?;
        }
    }
    Some((signal, format))
}

fn read_hrd(b: &mut Bits<'_>) -> Option<()> {
    let count_minus_one = b.ue()?;
    if count_minus_one > 31 {
        return None;
    }
    b.skip(8)?; // rate and CPB scales
    for _ in 0..=count_minus_one {
        b.ue()?;
        b.ue()?;
        b.bit()?;
    }
    b.skip(20) // four delay bit lengths
}

#[derive(Default)]
struct SpsBits {
    bytes: Vec<u8>,
    len: usize,
}

impl SpsBits {
    fn put(&mut self, count: u32, value: u32) {
        for shift in (0..count).rev() {
            if self.len.is_multiple_of(8) {
                self.bytes.push(0);
            }
            let last = self.bytes.last_mut().unwrap();
            *last |= (((value >> shift) & 1) as u8) << (7 - self.len % 8);
            self.len += 1;
        }
    }
}

fn escape(rbsp: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(rbsp.len());
    let mut zeros = 0;
    for &byte in rbsp {
        if zeros == 2 && byte <= 3 {
            bytes.push(3);
            zeros = 0;
        }
        bytes.push(byte);
        zeros = if byte == 0 { zeros + 1 } else { 0 };
    }
    bytes
}

/// Returns a new SPS with limited-range desktop sRGB. Failure leaves the caller's original NAL
/// available for muxing and for reading its original colour, if known.
pub fn desktop_srgb_sps(nal: &[u8]) -> Option<Vec<u8>> {
    Some(SpsLayout::parse(nal)?.write(Some(Colour::desktop_sdr())))
}

/// Builds the payload of an `avcC` box (the AVCDecoderConfigurationRecord of ISO/IEC 14496-15)
/// from the sequence and picture parameter sets, with four-byte NAL lengths. The first sequence
/// parameter set gives profile and level; the high profiles get the chroma and bit depth fields.
pub fn config(sps: &[Vec<u8>], pps: &[Vec<u8>]) -> Result<(Vec<u8>, Sps), Error> {
    let first = sps.first().ok_or(Error::MissingParameterSets)?;
    make_config(sps, pps, parse_sps(first)?)
}

/// The recorder negotiates High, 8-bit 4:2:0, and knows the raster even if the encoder's SPS
/// tail or profile extension is unreadable. Keep the encoder's NAL and use those media-type
/// dimensions when the bitstream cannot independently provide them.
pub(crate) fn recording_config(
    sps: &[Vec<u8>],
    pps: &[Vec<u8>],
    raster: Option<(u32, u32)>,
) -> Result<(Vec<u8>, Sps), Error> {
    let first = sps.first().ok_or(Error::MissingParameterSets)?;
    let info = parse_sps(first).or_else(|error| {
        let (width, height) = raster.ok_or(error)?;
        Ok(Sps {
            profile: first.get(1).copied().unwrap_or(100),
            constraints: first.get(2).copied().unwrap_or(0),
            level: first.get(3).copied().unwrap_or(0),
            colour: None,
            chroma_format: 1,
            bit_depth_luma: 8,
            bit_depth_chroma: 8,
            width,
            height,
        })
    })?;
    make_config(sps, pps, info)
}

fn make_config(sps: &[Vec<u8>], pps: &[Vec<u8>], info: Sps) -> Result<(Vec<u8>, Sps), Error> {
    if pps.is_empty() {
        return Err(Error::MissingParameterSets);
    }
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

    // Independent fixtures exercise POC type 1, cropping, custom scaling lists,
    // extended SAR, timing, both HRDs and all bitstream-restriction fields.
    fn complex_sps(profile: u8, seed: u32) -> Vec<u8> {
        let mut bits = BitW::default();
        bits.bits(8, profile.into());
        bits.bits(8, 0);
        bits.bits(8, 42);
        bits.ue(seed % 32); // SPS ID
        let chroma = if profile == 244 { 3 } else { 1 };
        bits.ue(chroma);
        if chroma == 3 {
            bits.bit(seed % 2);
        }
        let depth = u32::from(profile == 110) * 2;
        bits.ue(depth);
        bits.ue(depth);
        bits.bit(0);
        bits.bit(1); // scaling matrix
        for list in 0..if chroma == 3 { 12 } else { 8 } {
            let present = matches!(list, 0 | 6);
            bits.bit(u32::from(present));
            if present {
                for index in 0..if list == 0 { 16 } else { 64 } {
                    bits.ue((seed + index) % 3); // signed 0, 1, -1
                }
            }
        }
        bits.ue(2); // log2_max_frame_num_minus4
        bits.ue(1); // POC type
        bits.bit(0);
        bits.ue(2); // signed -1
        bits.ue(0);
        bits.ue(3);
        for offset in [1, 4, 0] {
            bits.ue(offset);
        }
        bits.ue(4);
        bits.bit(0);
        bits.ue(79);
        bits.ue(44);
        bits.bit(seed % 2);
        if seed.is_multiple_of(2) {
            bits.bit(0);
        }
        bits.bit(1); // direct 8x8 inference
        bits.bit(1); // frame cropping
        for offset in [0, seed % 8, 2, 1] {
            bits.ue(offset);
        }
        bits.bit(1); // VUI
        bits.bit(1);
        bits.bits(8, 255);
        bits.bits(16, 4);
        bits.bits(16, 3);
        bits.bits(2, 0b11); // overscan present and appropriate
        let signal_present = !seed.is_multiple_of(3);
        bits.bit(u32::from(signal_present));
        if signal_present {
            bits.bits(3, 2); // PAL
            bits.bit(1); // full range
            let describe = !seed.is_multiple_of(5);
            bits.bit(u32::from(describe));
            if describe {
                for value in [9, 1, 9] {
                    bits.bits(8, value);
                }
            }
        }
        bits.bit(1); // chroma location
        bits.ue(0);
        bits.ue(2);
        bits.bit(1); // timing
        bits.bits(32, 1001);
        bits.bits(32, 60_000);
        bits.bit(1);
        for hrd in 0..2 {
            bits.bit(1);
            bits.ue(1); // two CPB entries
            bits.bits(8, 0x46);
            for rate in [64 + hrd, 199 + hrd] {
                bits.ue(rate);
                bits.ue(399);
                bits.bit(rate % 2);
            }
            bits.bits(20, 0x7bdeb);
        }
        bits.bits(3, 0b011); // low delay, pic struct, bitstream restriction
        bits.bit(1);
        for value in [2, 1, 16, 17, 1, 4] {
            bits.ue(value);
        }
        [vec![0x67], crate::test_support::escape(&bits.finish())].concat()
    }

    #[test]
    fn sps_round_trips_and_changes_only_the_video_signal_bits() {
        let real: Vec<_> = headless_avc_units()
            .into_iter()
            .flat_map(nal_units)
            .filter(|nal| nal[0] & 31 == 7)
            .collect();
        assert_eq!(real.len(), 3);
        let mut corpus: Vec<_> = real.into_iter().map(<[u8]>::to_vec).collect();
        for profile in [100, 110, 122, 244] {
            corpus.extend((0..80).map(|seed| complex_sps(profile, seed)));
        }
        corpus.extend([h264_sps(1920, 1080, false), h264_sps(640, 480, true)]);
        let read = |data: &[u8], range: Range<usize>| {
            let mut bits = Bits::new(data);
            bits.skip(range.start).unwrap();
            range.map(|_| bits.bit().unwrap()).collect::<Vec<_>>()
        };
        for (index, nal) in corpus.iter().enumerate() {
            let layout = SpsLayout::parse(nal).unwrap_or_else(|| panic!("SPS corpus item {index}"));
            assert_eq!(layout.write(None), *nal, "round trip {index}");
            let updated = desktop_srgb_sps(nal).unwrap();
            let after = SpsLayout::parse(&updated).unwrap();
            assert_eq!(after.header, layout.header);
            let (new_signal, new_format) = after.signal.unwrap();
            if let Some((old_signal, old_format)) = &layout.signal {
                assert_eq!(*old_format, new_format);
                assert_eq!(
                    read(&layout.rbsp, 0..old_signal.start),
                    read(&after.rbsp, 0..new_signal.start)
                );
                assert_eq!(
                    read(&layout.rbsp, old_signal.end..layout.end),
                    read(&after.rbsp, new_signal.end..after.end)
                );
            } else {
                assert_eq!(
                    read(&layout.rbsp, 0..layout.vui_flag),
                    read(&after.rbsp, 0..after.vui_flag)
                );
            }
            assert_eq!(
                parse_sps(&updated).unwrap().colour,
                Some(Colour::desktop_sdr())
            );
            assert_eq!(desktop_srgb_sps(&updated).unwrap(), updated);
        }
    }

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
