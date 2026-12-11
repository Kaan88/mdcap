//! AV1: temporal units of the low-overhead OBU format turned into MP4 samples, the sequence
//! header read for profile, level, tier, bit depth and chroma, and the `av1C` configuration
//! record built from it.
//!
//! The AV1 binding to ISO BMFF wants samples without temporal delimiters, and padding and tile
//! list and redundant frame header OBUs left out. Every OBU in a sample carries its size.
//! Sync samples carry a sequence header before the first frame header.
//!
//! A sync sample is checked to hold a whole key picture: the frame header of a shown key
//! frame is read to its end, and its tile groups have to cover every tile ([`key_frame`]).
//!
//! Deliberately not here: the headers of other frames, metadata OBUs for HDR (the colour
//! boxes carry it), and operating points past the first.

use crate::Error;
use crate::bits::{Bits, Out, leb128, put_leb128};

/// The OBU types this module tells apart.
pub const OBU_SEQUENCE_HEADER: u8 = 1;
pub const OBU_TEMPORAL_DELIMITER: u8 = 2;
pub const OBU_FRAME_HEADER: u8 = 3;
pub const OBU_TILE_GROUP: u8 = 4;
pub const OBU_FRAME: u8 = 6;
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

const INCOMPLETE: Error = Error::BadCodecHeader("incomplete AV1 key picture");
const BAD_FRAME_HEADER: Error = Error::BadCodecHeader("truncated or malformed AV1 frame header");

/// Whether a temporal unit begins with a whole, shown key frame. `sequence` is the payload
/// of the sequence header in force.
///
/// `Ok(false)` means the first frame is some other frame. A shown key frame that is not all
/// there is an error: its frame header has to end inside its OBU, and its tile groups have
/// to follow on from each other from the first tile through the last, each tile with its
/// data. A unit cut off at an OBU boundary, between two tile groups, parses as OBUs and is
/// caught here.
pub fn key_frame(obus: &[Obu<'_>], sequence: &[u8]) -> Result<bool, Error> {
    let (_, syntax) = read_seq(sequence).ok_or(Error::BadCodecHeader("AV1 sequence header"))?;
    let at = obus
        .iter()
        .position(|o| matches!(o.kind, OBU_FRAME_HEADER | OBU_FRAME))
        .ok_or(Error::BadCodecHeader("AV1 key has no frame payload"))?;
    let frame = &obus[at];
    let Some((tiles, header_end)) = frame_header(&syntax, frame).ok_or(BAD_FRAME_HEADER)? else {
        return Ok(false);
    };
    let mut next = 0;
    if frame.kind == OBU_FRAME {
        // byte_alignment(), then the first tile group in the same OBU.
        let group = frame
            .payload
            .get(header_end.div_ceil(8)..)
            .ok_or(INCOMPLETE)?;
        next = tile_group(&tiles, group, next).ok_or(INCOMPLETE)?;
    } else {
        // A header OBU ends in trailing bits, which begin with a one.
        let mut trailing = Bits::new(frame.payload);
        trailing.skip(header_end).ok_or(BAD_FRAME_HEADER)?;
        if trailing.bit() != Some(1) {
            return Err(BAD_FRAME_HEADER);
        }
    }
    for obu in &obus[at + 1..] {
        if next == tiles.count {
            break;
        }
        match obu.kind {
            OBU_TILE_GROUP => next = tile_group(&tiles, obu.payload, next).ok_or(INCOMPLETE)?,
            // The next frame or temporal unit begins: this picture got no further.
            OBU_TEMPORAL_DELIMITER | OBU_FRAME_HEADER | OBU_FRAME => break,
            _ => {}
        }
    }
    if next == tiles.count {
        Ok(true)
    } else {
        Err(INCOMPLETE)
    }
}

/// The tile layout of one frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Tiles {
    count: u32,
    /// TileColsLog2 + TileRowsLog2: the width of a tile number in a tile group header.
    bits: u32,
    /// TileSizeBytes: the width of the size before every tile but a group's last.
    size_bytes: usize,
}

/// Reads one tile group that has to begin at tile `expected`. Returns the tile after its
/// last, or `None` when the group is out of place or any of its tiles is not all there.
fn tile_group(tiles: &Tiles, data: &[u8], expected: u32) -> Option<u32> {
    let mut b = Bits::new(data);
    let (start, end) = if tiles.count > 1 && b.flag()? {
        (b.bits(tiles.bits)?, b.bits(tiles.bits)?)
    } else {
        (0, tiles.count - 1)
    };
    if start != expected || end < start || end >= tiles.count {
        return None;
    }
    let mut rest = data.get(b.position().div_ceil(8)..)?;
    for tile in start..=end {
        if tile == end {
            // The last tile of a group takes what is left, and no tile is empty.
            if rest.is_empty() {
                return None;
            }
        } else {
            let (size, data) = rest.split_at_checked(tiles.size_bytes)?;
            let size = size
                .iter()
                .rev()
                .fold(0usize, |size, &byte| (size << 8) | usize::from(byte));
            rest = data.get(size.checked_add(1)?..)?;
        }
    }
    Some(end + 1)
}

fn tile_log2(block: u32, target: u32) -> u32 {
    let mut k = 0;
    while (block << k) < target {
        k += 1;
    }
    k
}

/// AV1's `ns(n)`: a number below `n` in as few bits as it takes.
fn ns(b: &mut Bits<'_>, n: u32) -> Option<u32> {
    let w = 32 - n.leading_zeros();
    let m = (1u32 << w) - n;
    let v = b.bits(w - 1)?;
    if v < m {
        return Some(v);
    }
    Some((v << 1) - m + b.bit()?)
}

/// AV1's `su(n)`: a signed number of `n` bits.
fn su(b: &mut Bits<'_>, n: u32) -> Option<i32> {
    let value = b.bits(n)? as i32;
    Some(if value & (1 << (n - 1)) != 0 {
        value - (1 << n)
    } else {
        value
    })
}

fn delta_q(b: &mut Bits<'_>) -> Option<i32> {
    if b.flag()? { su(b, 7) } else { Some(0) }
}

/// `tile_info()` of the AV1 specification (5.9.15) for a frame of the given size.
fn tile_info(b: &mut Bits<'_>, s: &FrameSyntax, width: u32, height: u32) -> Option<Tiles> {
    const MAX_TILE_WIDTH: u32 = 4096;
    const MAX_TILE_AREA: u32 = 4096 * 2304;
    const MAX_TILES: u32 = 64;
    let mi = |pixels: u32| 2 * ((pixels + 7) >> 3);
    let (shift, round) = if s.sb128 { (5, 31) } else { (4, 15) };
    let sb_cols = (mi(width) + round) >> shift;
    let sb_rows = (mi(height) + round) >> shift;
    let sb_size = shift + 2;
    let max_width_sb = MAX_TILE_WIDTH >> sb_size;
    let mut max_area_sb = MAX_TILE_AREA >> (2 * sb_size);
    let min_cols_log2 = tile_log2(max_width_sb, sb_cols);
    let max_cols_log2 = tile_log2(1, sb_cols.min(MAX_TILES));
    let max_rows_log2 = tile_log2(1, sb_rows.min(MAX_TILES));
    let min_log2 = min_cols_log2.max(tile_log2(max_area_sb, sb_rows * sb_cols));
    let (cols, rows, cols_log2, rows_log2);
    if b.flag()? {
        let mut log2 = min_cols_log2;
        while log2 < max_cols_log2 && b.flag()? {
            log2 += 1;
        }
        cols_log2 = log2;
        cols = sb_cols.div_ceil((sb_cols + (1 << log2) - 1) >> log2);
        let mut log2 = min_log2.saturating_sub(cols_log2);
        while log2 < max_rows_log2 && b.flag()? {
            log2 += 1;
        }
        rows_log2 = log2;
        rows = sb_rows.div_ceil((sb_rows + (1 << log2) - 1) >> log2);
    } else {
        let (mut widest, mut start, mut count) = (0, 0, 0);
        while start < sb_cols {
            let size = ns(b, (sb_cols - start).min(max_width_sb))? + 1;
            widest = widest.max(size);
            start += size;
            count += 1;
        }
        cols = count;
        cols_log2 = tile_log2(1, cols);
        max_area_sb = if min_log2 > 0 {
            (sb_rows * sb_cols) >> (min_log2 + 1)
        } else {
            sb_rows * sb_cols
        };
        let max_height_sb = (max_area_sb / widest).max(1);
        let (mut start, mut count) = (0, 0);
        while start < sb_rows {
            start += ns(b, (sb_rows - start).min(max_height_sb))? + 1;
            count += 1;
        }
        rows = count;
        rows_log2 = tile_log2(1, rows);
    }
    if cols == 0 || rows == 0 || cols > MAX_TILES || rows > MAX_TILES {
        return None;
    }
    let bits = cols_log2 + rows_log2;
    let size_bytes = if bits > 0 {
        b.skip(bits as usize)?; // context_update_tile_id
        b.bits(2)? as usize + 1
    } else {
        // One tile: there is never a size to read.
        0
    };
    Some(Tiles {
        count: cols * rows,
        bits,
        size_bytes,
    })
}

/// Reads the frame header of a shown key frame to its end (`uncompressed_header()`, 5.9.2).
/// The outer `None` is a header that is cut short or cannot be one. The inner `None` is
/// another kind of frame. Otherwise: the tile layout and the header's length in bits.
fn frame_header(s: &FrameSyntax, obu: &Obu<'_>) -> Option<Option<(Tiles, usize)>> {
    // Bits and signedness of the segmentation features, in order (5.9.14).
    const FEATURES: [(u32, bool); 8] = [
        (8, true),
        (6, true),
        (6, true),
        (6, true),
        (6, true),
        (3, false),
        (0, false),
        (0, false),
    ];
    let mut b = Bits::new(obu.payload);
    if !s.reduced {
        // show_existing_frame, then frame_type (0 is a key frame) and show_frame.
        if b.flag()? || b.bits(2)? != 0 || !b.flag()? {
            return Some(None);
        }
        if let Some(model) = &s.decoder_model
            && !model.equal_picture_interval
        {
            b.skip(model.presentation_bits)?;
        }
    }
    // A shown key frame implies showable_frame, error_resilient_mode, primary_ref_frame
    // and refresh_frame_flags: none of them is coded.
    let disable_cdf_update = b.flag()?;
    let screen_content = match s.force_screen_content {
        2 => b.flag()?,
        forced => forced == 1,
    };
    if screen_content && s.force_integer_mv == 2 {
        b.bit()?;
    }
    if let Some(bits) = s.frame_id_bits {
        b.skip(bits)?;
    }
    let size_override = !s.reduced && b.flag()?;
    b.skip(s.order_hint_bits)?;
    if let Some(model) = &s.decoder_model
        && b.flag()?
    {
        let (temporal, spatial) = obu
            .header
            .get(1)
            .map_or((0, 0), |ext| (ext >> 5, (ext >> 3) & 3));
        for &(idc, present) in &s.points {
            let in_layers = (idc >> temporal) & 1 == 1 && (idc >> (spatial + 8)) & 1 == 1;
            if present && (idc == 0 || in_layers) {
                b.skip(model.removal_bits)?;
            }
        }
    }
    let (upscaled, height) = if size_override {
        (b.bits(s.width_bits)? + 1, b.bits(s.height_bits)? + 1)
    } else {
        (s.max_width, s.max_height)
    };
    let mut width = upscaled;
    if s.superres && b.flag()? {
        let denominator = b.bits(3)? + 9;
        width = (upscaled * 8 + denominator / 2) / denominator;
    }
    if b.flag()? {
        b.skip(32)?; // render size
    }
    let intrabc = screen_content && upscaled == width && b.flag()?;
    if !s.reduced && !disable_cdf_update {
        b.bit()?; // disable_frame_end_update_cdf
    }
    let tiles = tile_info(&mut b, s, width, height)?;

    // quantization_params()
    let base_q = b.bits(8)? as i32;
    let mut no_deltas = delta_q(&mut b)? == 0;
    if s.planes > 1 {
        let separate = s.separate_uv_delta_q && b.flag()?;
        for _ in 0..if separate { 4 } else { 2 } {
            no_deltas &= delta_q(&mut b)? == 0;
        }
    }
    if b.flag()? {
        b.skip(if s.separate_uv_delta_q { 12 } else { 8 })?;
    }
    // segmentation_params(): a key frame codes every feature when segmentation is on.
    let mut segment_q = [base_q; 8];
    if b.flag()? {
        for q in &mut segment_q {
            for (feature, &(bits, signed)) in FEATURES.iter().enumerate() {
                if !b.flag()? {
                    continue;
                }
                let value = if signed {
                    su(&mut b, bits + 1)?
                } else {
                    b.bits(bits)? as i32
                };
                if feature == 0 {
                    *q = (base_q + value.clamp(-255, 255)).clamp(0, 255);
                }
            }
        }
    }
    // delta_q_params() and delta_lf_params()
    if base_q > 0 && b.flag()? {
        b.skip(2)?;
        if !intrabc && b.flag()? {
            b.skip(3)?;
        }
    }
    let coded_lossless = no_deltas && segment_q.iter().all(|&q| q == 0);
    let all_lossless = coded_lossless && width == upscaled;
    // loop_filter_params()
    if !coded_lossless && !intrabc {
        let levels = b.bits(12)?;
        if s.planes > 1 && levels != 0 {
            b.skip(12)?;
        }
        b.skip(3)?;
        if b.flag()? && b.flag()? {
            for _ in 0..8 + 2 {
                if b.flag()? {
                    b.skip(7)?;
                }
            }
        }
    }
    // cdef_params()
    if !coded_lossless && !intrabc && s.cdef {
        b.skip(2)?;
        let strengths = 1 << b.bits(2)?;
        b.skip(strengths * if s.planes > 1 { 12 } else { 6 })?;
    }
    // lr_params()
    if !all_lossless && !intrabc && s.restoration {
        let (mut used, mut chroma) = (false, false);
        for plane in 0..s.planes {
            if b.bits(2)? != 0 {
                used = true;
                chroma |= plane > 0;
            }
        }
        if used {
            if s.sb128 || b.flag()? {
                b.bit()?;
            }
            if s.subsampled && chroma {
                b.bit()?;
            }
        }
    }
    if !coded_lossless {
        b.bit()?; // tx_mode_select
    }
    b.bit()?; // reduced_tx_set
    // film_grain_params(): the frame is shown, and a key frame always updates the grain.
    if s.film_grain && b.flag()? {
        b.skip(16)?;
        let luma_points = b.bits(4)? as usize;
        b.skip(16 * luma_points)?;
        let from_luma = s.planes > 1 && b.flag()?;
        let (mut cb, mut cr) = (0, 0);
        if s.planes > 1 && !from_luma && !(s.subsampled && luma_points == 0) {
            cb = b.bits(4)? as usize;
            b.skip(16 * cb)?;
            cr = b.bits(4)? as usize;
            b.skip(16 * cr)?;
        }
        b.skip(2)?;
        let lag = b.bits(2)? as usize;
        let luma = 2 * lag * (lag + 1);
        let chroma = if luma_points > 0 {
            b.skip(8 * luma)?;
            luma + 1
        } else {
            luma
        };
        if from_luma || cb > 0 {
            b.skip(8 * chroma)?;
        }
        if from_luma || cr > 0 {
            b.skip(8 * chroma)?;
        }
        b.skip(4)?;
        b.skip(25 * (usize::from(cb > 0) + usize::from(cr > 0)))?;
        b.skip(2)?;
    }
    Some(Some((tiles, b.position())))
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
    read_seq(payload)
        .map(|(header, _)| header)
        .ok_or(Error::BadCodecHeader("AV1 sequence header"))
}

/// The decoder model fields a frame header depends on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DecoderModel {
    equal_picture_interval: bool,
    /// Bits of a frame's buffer_removal_time and frame_presentation_time.
    removal_bits: usize,
    presentation_bits: usize,
}

/// What a sequence header says about the syntax of its frame headers.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FrameSyntax {
    reduced: bool,
    decoder_model: Option<DecoderModel>,
    /// operating_point_idc and decoder_model_present_for_this_op of every operating point.
    points: Vec<(u32, bool)>,
    width_bits: u32,
    height_bits: u32,
    max_width: u32,
    max_height: u32,
    /// The length of a frame ID when frames carry one.
    frame_id_bits: Option<usize>,
    sb128: bool,
    order_hint_bits: usize,
    /// 0 or 1 when the sequence fixes the choice, 2 when each frame makes it.
    force_screen_content: u32,
    force_integer_mv: u32,
    superres: bool,
    cdef: bool,
    restoration: bool,
    planes: u32,
    /// 4:2:0.
    subsampled: bool,
    separate_uv_delta_q: bool,
    film_grain: bool,
}

fn read_seq(p: &[u8]) -> Option<(SequenceHeader, FrameSyntax)> {
    let mut b = Bits::new(p);
    let profile = b.bits(3)? as u8;
    if profile > 2 {
        return None;
    }
    b.bit()?;
    let reduced = b.flag()?;
    let (mut level, mut tier) = (0u8, 0u8);
    let mut decoder_model = None;
    let mut operating_points = vec![(0, false)];
    if reduced {
        level = b.bits(5)? as u8;
    } else {
        let mut delay_len = 0;
        if b.flag()? {
            b.skip(64)?;
            let equal_picture_interval = b.flag()?;
            if equal_picture_interval {
                b.uvlc()?;
            }
            if b.flag()? {
                delay_len = b.bits(5)? + 1;
                b.skip(32)?;
                decoder_model = Some(DecoderModel {
                    equal_picture_interval,
                    removal_bits: b.bits(5)? as usize + 1,
                    presentation_bits: b.bits(5)? as usize + 1,
                });
            }
        }
        let initial_delay = b.flag()?;
        let points = b.bits(5)? + 1;
        operating_points.clear();
        for i in 0..points {
            let idc = b.bits(12)?;
            let l = b.bits(5)? as u8;
            let t = if l > 7 { b.bit()? as u8 } else { 0 };
            if i == 0 {
                level = l;
                tier = t;
            }
            let model_present = decoder_model.is_some() && b.flag()?;
            if model_present {
                b.skip(2 * delay_len as usize + 1)?;
            }
            operating_points.push((idc, model_present));
            if initial_delay && b.flag()? {
                b.bits(4)?;
            }
        }
    }
    let wb = b.bits(4)? + 1;
    let hb = b.bits(4)? + 1;
    let width = b.bits(wb)? + 1;
    let height = b.bits(hb)? + 1;
    let frame_id_bits = if !reduced && b.flag()? {
        // delta_frame_id_length_minus_2 and additional_frame_id_length_minus_1.
        Some((b.bits(4)? + 2 + b.bits(3)? + 1) as usize)
    } else {
        None
    };
    let sb128 = b.flag()?;
    b.skip(2)?;
    // A reduced header leaves both choices to each frame and has no order hint.
    let (mut force_screen_content, mut force_integer_mv, mut order_hint_bits) = (2, 2, 0);
    if !reduced {
        b.skip(4)?;
        let order_hint = b.flag()?;
        if order_hint {
            b.skip(2)?;
        }
        force_screen_content = if b.flag()? { 2 } else { b.bit()? };
        if force_screen_content > 0 && !b.flag()? {
            force_integer_mv = b.bit()?;
        }
        if order_hint {
            order_hint_bits = b.bits(3)? as usize + 1;
        }
    }
    let superres = b.flag()?;
    let cdef = b.flag()?;
    let restoration = b.flag()?;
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
    let mut separate_uv_delta_q = false;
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
    if !mono {
        separate_uv_delta_q = b.flag()?;
    }
    let syntax = FrameSyntax {
        reduced,
        decoder_model,
        points: operating_points,
        width_bits: wb,
        height_bits: hb,
        max_width: width,
        max_height: height,
        frame_id_bits,
        sb128,
        order_hint_bits,
        force_screen_content,
        force_integer_mv,
        superres,
        cdef,
        restoration,
        planes: if mono { 1 } else { 3 },
        subsampled: sx && sy,
        separate_uv_delta_q,
        film_grain: b.flag()?,
    };
    let header = SequenceHeader {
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
    };
    Some((header, syntax))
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

    const INCOMPLETE_KEY: Result<bool, Error> = Err(INCOMPLETE);

    fn key(unit: &[u8]) -> Result<bool, Error> {
        let obus = checked_obus(unit).unwrap();
        let sequence = obus
            .iter()
            .find(|obu| obu.kind == OBU_SEQUENCE_HEADER)
            .unwrap();
        key_frame(&obus, sequence.payload)
    }

    #[test]
    fn a_real_encoder_key_is_read_to_its_last_tile() {
        let unit = include_bytes!("../tests/fixtures/s4-nvidia-av1-key.obu");
        assert_eq!(key(unit), Ok(true));
        let obus = checked_obus(unit).unwrap();
        let sequence = obus[1].payload;
        let (_, syntax) = read_seq(sequence).unwrap();
        let frame = obus.iter().find(|obu| obu.kind == OBU_FRAME).unwrap();
        let (tiles, header_end) = frame_header(&syntax, frame).unwrap().unwrap();
        // The header ends inside the OBU, and the one tile group runs to the OBU's end.
        assert!(header_end.div_ceil(8) < frame.payload.len());
        assert_eq!(tiles.count, 1);
        // Every way of cutting the frame OBU short and resizing it to match parses as
        // OBUs. None of them is a key: the header or the tile is not all there.
        let header_bytes = header_end.div_ceil(8);
        for keep in 0..=header_bytes {
            let cut = [
                obus[0].whole,
                obus[1].whole,
                &obu(OBU_FRAME, &frame.payload[..keep]),
            ]
            .concat();
            assert!(checked_obus(&cut).is_ok());
            assert!(key(&cut).is_err(), "{keep} of {header_bytes} header bytes");
        }
        // With one byte of tile data it is whole again, as far as a muxer can tell.
        let shortest = [
            obus[0].whole,
            obus[1].whole,
            &obu(OBU_FRAME, &frame.payload[..header_bytes + 1]),
        ]
        .concat();
        assert_eq!(key(&shortest), Ok(true));
    }

    #[test]
    fn a_key_split_into_tile_groups_needs_every_tile_through_the_last() {
        // Four tile columns: a frame header OBU and tile groups for tiles 0, 1 to 2 and 3.
        let sequence = av1_sequence_header_obu(1278, 718, false);
        let header = obu(
            OBU_FRAME_HEADER,
            &av1_key_frame_header(1278, 718, 2).finish(),
        );
        let group = |first: u64, last: u64, tiles: &[&[u8]]| {
            let mut bits = BitW::default();
            bits.bit(1); // tile_start_and_end_present_flag
            bits.bits(2, first);
            bits.bits(2, last);
            let mut payload = bits.aligned();
            for (index, tile) in tiles.iter().enumerate() {
                if index + 1 < tiles.len() {
                    payload.push(tile.len() as u8 - 1); // tile_size_minus_1, one byte
                }
                payload.extend_from_slice(tile);
            }
            obu(OBU_TILE_GROUP, &payload)
        };
        let groups = [
            group(0, 0, &[&[1, 2, 3]]),
            group(1, 2, &[&[4, 5], &[6]]),
            group(3, 3, &[&[7, 8]]),
        ];
        let unit = |parts: &[&[u8]]| {
            [&sequence[..], &header[..]]
                .concat()
                .into_iter()
                .chain(parts.iter().flat_map(|part| part.iter().copied()))
                .collect::<Vec<u8>>()
        };
        assert_eq!(key(&unit(&[&groups[0], &groups[1], &groups[2]])), Ok(true));
        // Astra's M5: cut at an OBU boundary, between two tile groups. Every OBU that
        // is left is well formed.
        for kept in 0..groups.len() {
            let parts: Vec<&[u8]> = groups[..kept].iter().map(Vec::as_slice).collect();
            let cut = unit(&parts);
            assert!(checked_obus(&cut).is_ok());
            assert_eq!(key(&cut), INCOMPLETE_KEY, "{kept} of 3 tile groups");
        }
        // A group missing from the middle, a repeated group and groups out of order.
        assert_eq!(key(&unit(&[&groups[0], &groups[2]])), INCOMPLETE_KEY);
        assert_eq!(
            key(&unit(&[&groups[0], &groups[0], &groups[1], &groups[2]])),
            INCOMPLETE_KEY
        );
        assert_eq!(
            key(&unit(&[&groups[1], &groups[0], &groups[2]])),
            INCOMPLETE_KEY
        );
        // A tile cut short inside its group: the size says two bytes and one is there.
        let torn = obu(OBU_TILE_GROUP, &[0b1011_0000, 1, 4]);
        assert_eq!(key(&unit(&[&groups[0], &torn])), INCOMPLETE_KEY);
        // A last tile with no data at all.
        let empty = obu(OBU_TILE_GROUP, &[0b1111_1000]);
        assert_eq!(
            key(&unit(&[&groups[0], &groups[1], &empty])),
            INCOMPLETE_KEY
        );
        // The next temporal unit's delimiter does not stand in for the missing tiles, and
        // metadata between tile groups does not end the picture.
        assert_eq!(
            key(&unit(&[
                &groups[0],
                &obu(OBU_TEMPORAL_DELIMITER, &[]),
                &groups[1],
                &groups[2]
            ])),
            INCOMPLETE_KEY
        );
        assert_eq!(
            key(&unit(&[&groups[0], &obu(5, &[1]), &groups[1], &groups[2]])),
            Ok(true)
        );
        // One group may also hold every tile, without saying which.
        let mut all = vec![0];
        for tile in [&[1u8, 2][..], &[3], &[4, 5, 6]] {
            all.push(tile.len() as u8 - 1);
            all.extend_from_slice(tile);
        }
        all.push(7);
        assert_eq!(key(&unit(&[&obu(OBU_TILE_GROUP, &all)])), Ok(true));
        assert_eq!(
            key(&unit(&[&obu(OBU_TILE_GROUP, &all[..all.len() - 1])])),
            INCOMPLETE_KEY
        );
    }

    #[test]
    fn the_frame_header_has_to_end_inside_its_obu_and_be_a_shown_key() {
        let sequence = av1_sequence_header_obu(1278, 718, false);
        let unit = |frame: Vec<u8>| [sequence.clone(), frame].concat();
        let whole = av1_key_frame_header(1278, 718, 0).finish();
        let tiles = obu(OBU_TILE_GROUP, &[9]);
        assert_eq!(
            key(&[unit(obu(OBU_FRAME_HEADER, &whole)), tiles.clone()].concat()),
            Ok(true)
        );
        // A header OBU cut anywhere, and one that stops without its trailing bit.
        for keep in 0..whole.len() {
            let cut = [unit(obu(OBU_FRAME_HEADER, &whole[..keep])), tiles.clone()].concat();
            assert_eq!(key(&cut), Err(BAD_FRAME_HEADER), "{keep} bytes");
        }
        let unterminated = av1_key_frame_header(1278, 718, 0).aligned();
        assert!(unterminated.len() < whole.len() || unterminated != whole);
        // The same header in a frame OBU with nothing after it has no tile.
        assert_eq!(
            key(&unit(obu(
                OBU_FRAME,
                &av1_key_frame_header(1278, 718, 0).aligned()
            ))),
            INCOMPLETE_KEY
        );
        assert_eq!(key(&unit(av1_key_frame(1278, 718, &[1]))), Ok(true));
        // Other frames are not keys: an inter frame, a hidden key and a repeated frame.
        for first in [0b0011_0000u8, 0b0000_0000, 0b1000_0000] {
            assert_eq!(key(&unit(obu(OBU_FRAME, &[first, 0, 0, 0]))), Ok(false));
        }
        // No frame at all.
        assert_eq!(
            key(&sequence),
            Err(Error::BadCodecHeader("AV1 key has no frame payload"))
        );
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
