//! HEVC: Annex B access units turned into length-prefixed samples, the sequence parameter set
//! read for the profile, tier, level, chroma format, bit depth and size, and the `hvcC`
//! configuration record built from the video, sequence and picture parameter sets.
//!
//! Parameter set IDs, slice references and VUI colour are checked before muxing.

use crate::Error;
use crate::avc::{length_prefixed, nal_units};
use crate::bits::{Bits, Out, unescape};
use crate::entry::Colour;
use std::collections::BTreeMap;

/// One HEVC access unit taken apart: the sample data (length-prefixed, without parameter sets,
/// delimiters, end markers or filler) and the parameter sets it carried.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AccessUnit {
    pub sample: Vec<u8>,
    pub vps: Vec<Vec<u8>>,
    pub sps: Vec<Vec<u8>>,
    pub pps: Vec<Vec<u8>>,
}

fn nal_type(u: &[u8]) -> u8 {
    (u[0] >> 1) & 0x3f
}

/// Takes an HEVC Annex B access unit apart. Video, sequence and picture parameter sets (types
/// 32, 33, 34) go to the sample entry, as `hvc1` requires; access unit delimiters, end of
/// sequence, end of bitstream and filler data (35 to 38) are dropped; the rest stays. A unit
/// shorter than its two-byte header is dropped.
pub fn access_unit(stream: &[u8]) -> AccessUnit {
    let mut au = AccessUnit::default();
    let mut keep = Vec::new();
    for u in nal_units(stream) {
        if u.len() < 2 {
            continue;
        }
        match nal_type(u) {
            32 => au.vps.push(u.to_vec()),
            33 => au.sps.push(u.to_vec()),
            34 => au.pps.push(u.to_vec()),
            35..=38 => {}
            _ => keep.push(u),
        }
    }
    au.sample = length_prefixed(&keep);
    au
}

/// What the HEVC sequence parameter set says that the file needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sps {
    pub id: u32,
    pub vps_id: u32,
    pub colour: Option<Colour>,
    pub max_sub_layers: u8,
    pub temporal_id_nested: bool,
    /// general_profile_space (2 bits), general_tier_flag (1) and general_profile_idc (5), as
    /// one byte in that order.
    pub profile_byte: u8,
    pub compatibility: u32,
    /// The 48 bits of general constraint indicator flags.
    pub constraints: u64,
    pub level: u8,
    pub chroma_format: u32,
    pub bit_depth_luma: u32,
    pub bit_depth_chroma: u32,
    /// Picture size in pixels, after the conformance window.
    pub width: u32,
    pub height: u32,
}

/// Reads an HEVC sequence parameter set (the NAL unit, two header bytes included) as far as the
/// video signal description. Anything malformed or cut short gives [`Error::BadCodecHeader`].
pub fn parse_sps(nal: &[u8]) -> Result<Sps, Error> {
    let bad = Error::BadCodecHeader("HEVC sequence parameter set");
    if nal.len() < 3 || nal_type(nal) != 33 {
        return Err(bad);
    }
    read_sps(&unescape(&nal[2..])).ok_or(bad)
}

fn read_sps(rbsp: &[u8]) -> Option<Sps> {
    let mut b = Bits::new(rbsp);
    let vps_id = b.bits(4)?;
    let sub = b.bits(3)?;
    if sub > 6 {
        return None;
    }
    let nested = b.flag()?;
    let profile_byte = b.bits(8)? as u8;
    let compatibility = b.bits(32)?;
    let constraints = b.bits64(48)?;
    let level = b.bits(8)? as u8;
    let mut present = Vec::new();
    for _ in 0..sub {
        present.push((b.flag()?, b.flag()?));
    }
    if sub > 0 {
        for _ in sub..8 {
            b.bits(2)?;
        }
    }
    for (profile, lvl) in present {
        if profile {
            b.skip(88)?;
        }
        if lvl {
            b.skip(8)?;
        }
    }
    let id = b.ue()?;
    if id > 15 {
        return None;
    }
    let chroma_format = b.ue()?;
    if chroma_format > 3 {
        return None;
    }
    if chroma_format == 3 {
        b.bit()?;
    }
    let w = b.ue()? as u64;
    let h = b.ue()? as u64;
    let (mut l, mut r, mut t, mut bo) = (0u64, 0u64, 0u64, 0u64);
    if b.flag()? {
        l = b.ue()? as u64;
        r = b.ue()? as u64;
        t = b.ue()? as u64;
        bo = b.ue()? as u64;
    }
    let (sw, sh) = match chroma_format {
        1 => (2, 2),
        2 => (2, 1),
        _ => (1, 1),
    };
    let depth_l = b.ue()?.checked_add(8)?;
    let depth_c = b.ue()?.checked_add(8)?;
    if depth_l > 16 || depth_c > 16 {
        return None;
    }
    let poc_bits = b.ue()?.checked_add(4)?;
    if poc_bits > 16 {
        return None;
    }
    let first_layer = if b.flag()? { 0 } else { sub };
    for _ in first_layer..=sub {
        b.ue()?;
        b.ue()?;
        b.ue()?;
    }
    for _ in 0..6 {
        b.ue()?;
    }
    if b.flag()? && b.flag()? {
        skip_scaling_lists(&mut b)?;
    }
    b.skip(2)?; // AMP and SAO
    if b.flag()? {
        b.skip(8)?;
        b.ue()?;
        b.ue()?;
        b.bit()?;
    }
    skip_short_term_sets(&mut b)?;
    if b.flag()? {
        let count = b.ue()?;
        if count > 32 {
            return None;
        }
        b.skip((count * (poc_bits + 1)) as usize)?;
    }
    b.skip(2)?; // temporal MVP and strong intra smoothing
    let colour = if b.flag()? { b.vui_colour()? } else { None };
    Some(Sps {
        id,
        vps_id,
        colour,
        max_sub_layers: sub as u8 + 1,
        temporal_id_nested: nested,
        profile_byte,
        compatibility,
        constraints,
        level,
        chroma_format,
        bit_depth_luma: depth_l,
        bit_depth_chroma: depth_c,
        width: u32::try_from(w.checked_sub(sw * (l + r))?).ok()?,
        height: u32::try_from(h.checked_sub(sh * (t + bo))?).ok()?,
    })
}

fn skip_scaling_lists(b: &mut Bits<'_>) -> Option<()> {
    for size in 0..4 {
        for _ in 0..if size == 3 { 2 } else { 6 } {
            if b.flag()? {
                if size > 1 {
                    b.se()?;
                }
                for _ in 0..(1 << (4 + 2 * size)).min(64) {
                    b.se()?;
                }
            } else {
                b.ue()?;
            }
        }
    }
    Some(())
}

fn skip_short_term_sets(b: &mut Bits<'_>) -> Option<()> {
    let count = b.ue()?;
    if count > 64 {
        return None;
    }
    let mut previous = 0;
    for i in 0..count {
        let entries = if i > 0 && b.flag()? {
            b.bit()?;
            b.ue()?;
            let mut entries = 0;
            for _ in 0..=previous {
                if b.flag()? || b.flag()? {
                    entries += 1;
                }
            }
            entries
        } else {
            let entries = b.ue()?.checked_add(b.ue()?)?;
            if entries > 64 {
                return None;
            }
            for _ in 0..entries {
                b.ue()?;
                b.bit()?;
            }
            entries
        };
        if entries > 64 {
            return None;
        }
        previous = entries;
    }
    Some(())
}

const BAD_REFERENCE: Error =
    Error::BadCodecHeader("HEVC slice or parameter set references an undefined ID");
/// Checks the SEI of an access unit against the transfer function the file states. An
/// alternative_transfer_characteristics message is what a decoder prefers over the VUI, so
/// one that names another transfer function contradicts the file. An SEI that cannot be
/// read whole is an error too: what it states is unknown.
pub fn check_alternative_transfer(stream: &[u8], colour: Colour) -> Result<(), Error> {
    for nal in nal_units(stream) {
        if !matches!(nal_type(nal), 39 | 40) {
            continue;
        }
        split(nal)?;
        let stated = crate::sei::alternative_transfers(nal, 2)
            .ok_or(Error::BadCodecHeader("unreadable HEVC SEI"))?;
        if let Some(&other) = stated
            .iter()
            .find(|&&transfer| transfer != 2 && u16::from(transfer) != colour.transfer)
        {
            return Err(Error::ColourConflict(
                "alternative transfer",
                u16::from(other),
                colour.transfer,
            ));
        }
    }
    Ok(())
}

const BAD_HEADER: Error = Error::BadCodecHeader("invalid single-layer HEVC NAL unit header");

/// Splits a NAL unit of a single-layer stream into its type and its payload. The whole
/// two-byte header is checked: forbidden_zero_bit clear, nuh_layer_id zero and
/// nuh_temporal_id_plus1 not zero.
fn split(nal: &[u8]) -> Result<(u8, &[u8]), Error> {
    let [first, second, payload @ ..] = nal else {
        return Err(BAD_HEADER);
    };
    if first & 0x81 != 0 || second >> 3 != 0 || second & 7 == 0 {
        return Err(BAD_HEADER);
    }
    Ok(((first >> 1) & 0x3f, payload))
}

/// Complete parameter sets for a single-layer recording.
#[derive(Debug, Default)]
pub struct ParameterSets {
    vps: BTreeMap<u32, Vec<u8>>,
    sps: BTreeMap<u32, (Sps, Vec<u8>)>,
    pps: BTreeMap<u32, (u32, Vec<u8>)>,
}

fn insert<T: PartialEq>(map: &mut BTreeMap<u32, T>, id: u32, def: T) -> Result<(), Error> {
    use std::collections::btree_map::Entry;
    match map.entry(id) {
        Entry::Occupied(entry) if entry.get() != &def => {
            Err(Error::BadCodecHeader("conflicting HEVC parameter set ID"))
        }
        Entry::Occupied(_) => Ok(()),
        Entry::Vacant(entry) => {
            entry.insert(def);
            Ok(())
        }
    }
}

impl ParameterSets {
    /// Merges definitions by ID, including sets absent from an inline key.
    pub fn merge(&mut self, stream: &[u8]) -> Result<(), Error> {
        for nal in nal_units(stream) {
            if !nal
                .first()
                .is_some_and(|first| (32..=34).contains(&((first >> 1) & 0x3f)))
            {
                continue;
            }
            let (kind, payload) = split(nal)?;
            // Annex B trailing_zero_8bits are outside the definition. Only the payload is
            // trimmed: a header byte is never taken for padding. A parameter set ends in
            // its stop bit, so a payload of zeros alone is not one.
            let end = payload
                .iter()
                .rposition(|&byte| byte != 0)
                .ok_or(Error::BadCodecHeader("empty HEVC parameter set"))?;
            let nal = &nal[..2 + end + 1];
            let rbsp = unescape(&nal[2..]);
            let mut bits = Bits::new(&rbsp);
            match kind {
                32 => insert(
                    &mut self.vps,
                    bits.bits(4).ok_or(BAD_REFERENCE)?,
                    nal.to_vec(),
                )?,
                33 => {
                    let sps = parse_sps(nal)?;
                    insert(&mut self.sps, sps.id, (sps, nal.to_vec()))?;
                }
                34 => {
                    let pps = bits.ue().filter(|&id| id <= 63).ok_or(BAD_REFERENCE)?;
                    let sps = bits.ue().filter(|&id| id <= 15).ok_or(BAD_REFERENCE)?;
                    insert(&mut self.pps, pps, (sps, nal.to_vec()))?;
                }
                _ => unreachable!(),
            }
        }
        Ok(())
    }

    pub fn nals(&self) -> impl Iterator<Item = &[u8]> {
        self.vps
            .values()
            .map(Vec::as_slice)
            .chain(self.sps.values().map(|(_, nal)| nal.as_slice()))
            .chain(self.pps.values().map(|(_, nal)| nal.as_slice()))
    }

    fn check_definitions(&self) -> Result<(), Error> {
        if self.vps.is_empty() || self.sps.is_empty() || self.pps.is_empty() {
            return Err(Error::MissingParameterSets);
        }
        if self
            .sps
            .values()
            .any(|(sps, _)| !self.vps.contains_key(&sps.vps_id))
            || self
                .pps
                .values()
                .any(|(sps, _)| !self.sps.contains_key(sps))
        {
            return Err(BAD_REFERENCE);
        }
        Ok(())
    }

    /// Resolves every slice against the decoder configuration.
    pub fn active_sps(&self, stream: &[u8]) -> Result<Sps, Error> {
        let mut active = None;
        for nal in nal_units(stream)
            .into_iter()
            .filter(|nal| nal_type(nal) < 32)
        {
            let (kind, body) = split(nal)?;
            let rbsp = unescape(&body[..body.len().min(16)]);
            let mut bits = Bits::new(&rbsp);
            bits.bit().ok_or(BAD_REFERENCE)?;
            if (16..=23).contains(&kind) {
                bits.bit().ok_or(BAD_REFERENCE)?;
            }
            let pps = bits.ue().ok_or(BAD_REFERENCE)?;
            let (sps, _) = self.pps.get(&pps).ok_or(BAD_REFERENCE)?;
            let (sps, _) = self.sps.get(sps).ok_or(BAD_REFERENCE)?;
            if !self.vps.contains_key(&sps.vps_id)
                || active.is_some_and(|old: Sps| old.id != sps.id)
            {
                return Err(BAD_REFERENCE);
            }
            active = Some(*sps);
        }
        active.ok_or(Error::BadCodecHeader("HEVC sample contains no slices"))
    }

    /// Checks every sequence parameter set against the colour the file states.
    pub fn check_colour(&self, colour: Colour) -> Result<(), Error> {
        for (sps, _) in self.sps.values() {
            colour.check_bitstream(sps.colour)?;
        }
        Ok(())
    }

    pub fn config(&self, active: Sps) -> Result<Vec<u8>, Error> {
        self.check_definitions()?;
        for (sps, _) in self.sps.values() {
            let compatible = Sps {
                id: sps.id,
                vps_id: sps.vps_id,
                colour: sps.colour,
                ..active
            };
            if *sps != compatible {
                return Err(Error::BadCodecHeader(
                    "HEVC parameter sets require different sample descriptions",
                ));
            }
        }
        write_config(
            active,
            [
                self.vps.values().map(Vec::as_slice).collect(),
                self.sps.values().map(|(_, n)| n.as_slice()).collect(),
                self.pps.values().map(|(_, n)| n.as_slice()).collect(),
            ],
        )
    }

    pub fn contains(&self, other: &Self) -> bool {
        other
            .vps
            .iter()
            .all(|(id, def)| self.vps.get(id) == Some(def))
            && other
                .sps
                .iter()
                .all(|(id, def)| self.sps.get(id) == Some(def))
            && other
                .pps
                .iter()
                .all(|(id, def)| self.pps.get(id) == Some(def))
    }
}

/// Builds the payload of an `hvcC` box (the HEVCDecoderConfigurationRecord of ISO/IEC 14496-15)
/// with four-byte NAL lengths and one array each for the video, sequence and picture parameter
/// sets, marked complete. Frame rate fields are zero (unknown): the file's times are per sample.
pub fn config(vps: &[Vec<u8>], sps: &[Vec<u8>], pps: &[Vec<u8>]) -> Result<(Vec<u8>, Sps), Error> {
    if vps.is_empty() || sps.is_empty() || pps.is_empty() {
        return Err(Error::MissingParameterSets);
    }
    let info = parse_sps(&sps[0])?;
    let mut sets = ParameterSets::default();
    for nal in vps.iter().chain(sps).chain(pps) {
        sets.merge(&[&[0, 0, 0, 1][..], nal].concat())?;
    }
    Ok((sets.config(info)?, info))
}

fn write_config(info: Sps, lists: [Vec<&[u8]>; 3]) -> Result<Vec<u8>, Error> {
    let mut o = Out::new();
    o.u8(1);
    o.u8(info.profile_byte);
    o.u32(info.compatibility);
    o.u16((info.constraints >> 32) as u16);
    o.u32(info.constraints as u32);
    o.u8(info.level);
    o.u16(0xf000);
    o.u8(0xfc);
    o.u8(0xfc | info.chroma_format as u8);
    o.u8(0xf8 | (info.bit_depth_luma - 8) as u8);
    o.u8(0xf8 | (info.bit_depth_chroma - 8) as u8);
    o.u16(0);
    o.u8(((info.max_sub_layers & 7) << 3) | ((info.temporal_id_nested as u8) << 2) | 3);
    o.u8(3);
    for (kind, list) in (32..=34).zip(lists) {
        o.u8(0x80 | kind);
        o.u16(list.len() as u16);
        for n in list {
            o.u16(
                u16::try_from(n.len())
                    .map_err(|_| Error::BadCodecHeader("oversized HEVC parameter set"))?,
            );
            o.bytes(n);
        }
    }
    Ok(o.buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;

    #[test]
    fn an_access_unit_sends_its_parameter_sets_out_and_drops_the_delimiter() {
        let (v, s, p) = (hevc_vps(), hevc_sps(1920, 1080, 10), hevc_pps());
        let idr = [0x26, 0x01, 0xaf, 1, 2];
        let stream = annex_b(&[
            &[0x46, 0x01, 0x50],
            &v,
            &s,
            &p,
            &[0x4e, 0x01, 5],
            &idr,
            &[0x4c],
        ]);
        let au = access_unit(&stream);
        assert_eq!((au.vps, au.sps, au.pps), (vec![v], vec![s], vec![p]));
        assert_eq!(au.sample, length_prefixed(&[&[0x4e, 0x01, 5], &idr]));
    }

    #[test]
    fn a_malformed_parameter_set_is_an_error_and_never_a_panic() {
        let bad_header = Err(BAD_HEADER);
        let merge = |nal: &[u8]| ParameterSets::default().merge(&annex_b(&[nal]));
        // Astra's M4: temporal_id_plus1 of zero, then zeros. Trimming the zeros used to
        // eat the second header byte and index past the end.
        assert_eq!(merge(&[0x40, 0x00, 0x00]), bad_header);
        assert_eq!(merge(&[0x42, 0x00, 0x00, 0x00, 0x00]), bad_header);
        // Every type of parameter set, cut to one or two bytes or with a bad header bit.
        for kind in [32u8, 33, 34] {
            let first = kind << 1;
            assert_eq!(merge(&[first]), bad_header, "{kind}: one byte");
            assert_eq!(merge(&[first, 0x00]), bad_header, "{kind}: no temporal ID");
            assert_eq!(
                merge(&[first | 0x80, 0x01, 0x80]),
                bad_header,
                "{kind}: forbidden"
            );
            assert_eq!(merge(&[first | 1, 0x01, 0x80]), bad_header, "{kind}: layer");
            assert_eq!(merge(&[first, 0x09, 0x80]), bad_header, "{kind}: layer");
            // A valid header with nothing, or only padding, after it.
            for nal in [&[first, 0x01][..], &[first, 0x01, 0x00, 0x00]] {
                assert_eq!(
                    merge(nal),
                    Err(Error::BadCodecHeader("empty HEVC parameter set")),
                    "{kind}: {nal:?}"
                );
            }
        }
        // Every prefix of real parameter sets, with and without trailing zeros, is taken
        // or refused without a panic, and trailing zeros do not change the definition.
        for nal in [hevc_vps(), hevc_sps(1920, 1080, 10), hevc_pps()] {
            for cut in 0..=nal.len() {
                let _ = merge(&nal[..cut]);
                let _ = merge(&[&nal[..cut], &[0, 0, 0][..]].concat());
            }
            let mut plain = ParameterSets::default();
            plain.merge(&annex_b(&[&nal])).unwrap();
            let mut padded = ParameterSets::default();
            padded
                .merge(&[annex_b(&[&nal]), vec![0, 0, 0]].concat())
                .unwrap();
            assert_eq!(plain.nals().collect::<Vec<_>>(), [&nal[..]]);
            assert_eq!(padded.nals().collect::<Vec<_>>(), [&nal[..]]);
        }
        // A slice header is held to the same rule.
        let mut sets = ParameterSets::default();
        sets.merge(&annex_b(&[
            &hevc_vps(),
            &hevc_sps(1920, 1080, 10),
            &hevc_pps(),
        ]))
        .unwrap();
        for slice in [&[0x26u8][..], &[0x26, 0x00, 0xaf], &[0x27, 0x01, 0xaf]] {
            assert_eq!(
                sets.active_sps(&annex_b(&[slice])),
                Err(BAD_HEADER),
                "{slice:?}"
            );
        }
        assert!(sets.active_sps(&annex_b(&[&[0x26, 0x01, 0xaf]])).is_ok());
    }

    #[test]
    fn the_sequence_parameter_set_gives_profile_level_depth_and_size() {
        let s = parse_sps(&hevc_sps(1920, 1080, 10)).unwrap();
        assert_eq!(
            (s.profile_byte, s.level, s.width, s.height),
            (2, 153, 1920, 1080)
        );
        assert_eq!(
            (s.bit_depth_luma, s.chroma_format, s.max_sub_layers),
            (10, 1, 1)
        );
        assert_eq!(s.compatibility, 0x2000_0000);
        let s = parse_sps(&hevc_sps(1278, 718, 8)).unwrap();
        assert_eq!((s.width, s.height, s.bit_depth_luma), (1278, 718, 8));
        assert!(parse_sps(&hevc_pps()).is_err());
        assert!(parse_sps(&[0x42, 0x01, 1]).is_err());
        assert!(parse_sps(&[]).is_err());
    }

    #[test]
    fn the_config_record_has_three_complete_arrays_in_order() {
        let (v, s, p) = (hevc_vps(), hevc_sps(1280, 720, 10), hevc_pps());
        let (c, _) = config(
            std::slice::from_ref(&v),
            std::slice::from_ref(&s),
            std::slice::from_ref(&p),
        )
        .unwrap();
        assert_eq!(c[0], 1);
        assert_eq!(c[1], 2);
        assert_eq!(&c[2..6], &[0x20, 0, 0, 0]);
        assert_eq!(c[12], 153);
        assert_eq!(&c[13..22], &[0xf0, 0, 0xfc, 0xfd, 0xfa, 0xfa, 0, 0, 0x0f]);
        assert_eq!(c[22], 3);
        let mut at = 23;
        for (kind, n) in [(32u8, &v), (33, &s), (34, &p)] {
            assert_eq!(c[at], 0x80 | kind);
            assert_eq!(&c[at + 1..at + 3], &[0, 1]);
            assert_eq!(&c[at + 3..at + 5], &(n.len() as u16).to_be_bytes());
            assert_eq!(&c[at + 5..at + 5 + n.len()], &n[..]);
            at += 5 + n.len();
        }
        assert_eq!(at, c.len());
        assert_eq!(config(&[], &[s], &[p]), Err(Error::MissingParameterSets));
    }
}
