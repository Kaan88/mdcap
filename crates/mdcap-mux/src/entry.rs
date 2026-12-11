//! Sample entries: the `avc1`, `hvc1`, `av01` and `mp4a` boxes that describe a track's coding,
//! and the colour boxes a video entry may carry (`colr` of type `nclx`, and for HDR10 `mdcv`
//! and `clli`).
//!
//! The caller gives colour as the code points of ITU-T H.273 (the numbers every codec uses);
//! this module only places them.
//!
//! Deliberately not here: pixel aspect (`pasp`, square pixels are assumed), bit rate boxes, and
//! ICC profiles.

use crate::Error;
use crate::aac;
use crate::bits::Out;

/// An integer-pixel clean aperture inside a visual sample entry's coded raster.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Aperture {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Reads the coded size and clean aperture. Recordings use whole pixels, with a
/// half-pixel center offset when one column or row was added at the right or bottom.
pub fn visual_aperture(entry: &[u8]) -> Result<((u32, u32), Aperture), Error> {
    let bad = Error::Malformed("invalid video clean aperture or coded size");
    let children = entry.get(86..).ok_or_else(|| bad.clone())?;
    let (w, h) = (
        u32::from(u16::from_be_bytes([entry[32], entry[33]])),
        u32::from(u16::from_be_bytes([entry[34], entry[35]])),
    );
    if w == 0 || h == 0 {
        return Err(bad);
    }
    let mut aperture = Aperture {
        x: 0,
        y: 0,
        width: w,
        height: h,
    };
    if let Some(clap) = crate::boxes::child(children, b"clap") {
        let fields: [u8; 32] = clap.try_into().map_err(|_| bad.clone())?;
        let fields = std::array::from_fn(|i| u32::from_be_bytes(fields.as_chunks::<4>().0[i]));
        (aperture.x, aperture.width) =
            aperture_axis(w, &fields, 0, 4).ok_or_else(|| bad.clone())?;
        (aperture.y, aperture.height) = aperture_axis(h, &fields, 2, 6).ok_or(bad)?;
    }
    Ok(((w, h), aperture))
}

fn aperture_axis(coded: u32, f: &[u32; 8], extent: usize, offset: usize) -> Option<(u32, u32)> {
    let denom = f[extent + 1];
    let offset_denom = i64::from(f[offset + 1]);
    if denom == 0 || offset_denom == 0 || !f[extent].is_multiple_of(denom) {
        return None;
    }
    let visible = f[extent] / denom;
    let margin = coded.checked_sub(visible)?;
    let origin = i64::from(margin) * offset_denom + 2 * i64::from(f[offset] as i32);
    let divisor = 2 * offset_denom;
    if visible == 0 || origin < 0 || origin % divisor != 0 || origin / divisor > i64::from(margin) {
        return None;
    }
    Some(((origin / divisor) as u32, visible))
}

/// Colour description in H.273 code points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Colour {
    pub primaries: u16,
    pub transfer: u16,
    pub matrix: u16,
    pub full_range: bool,
}

impl Colour {
    /// BT.709 primaries, transfer and matrix, limited range: SDR screen recordings.
    pub fn bt709() -> Colour {
        Colour {
            primaries: 1,
            transfer: 1,
            matrix: 1,
            full_range: false,
        }
    }
    /// Desktop sRGB transfer with BT.709 primaries and limited-range matrix.
    pub fn desktop_sdr() -> Self {
        Self {
            transfer: 13,
            ..Self::bt709()
        }
    }

    /// Checks explicit bitstream values against the file description.
    pub fn check_bitstream(self, coded: Option<Self>) -> Result<(), crate::Error> {
        if let Some(coded) = coded {
            if coded.full_range != self.full_range {
                return Err(crate::Error::ColourConflict(
                    "range",
                    u16::from(coded.full_range),
                    u16::from(self.full_range),
                ));
            }
            for (field, actual, expected) in [
                ("primaries", coded.primaries, self.primaries),
                ("transfer", coded.transfer, self.transfer),
                ("matrix", coded.matrix, self.matrix),
            ] {
                if actual != 2 && actual != expected {
                    return Err(crate::Error::ColourConflict(field, actual, expected));
                }
            }
        }
        Ok(())
    }

    /// HDR10: BT.2020 primaries, the PQ transfer (SMPTE ST 2084), the BT.2020 non-constant
    /// luminance matrix, limited range.
    pub fn hdr10() -> Colour {
        Colour {
            primaries: 9,
            transfer: 16,
            matrix: 9,
            full_range: false,
        }
    }
}

/// The mastering display of SMPTE ST 2086, in the units of the HEVC SEI message: chromaticity
/// in steps of 0.00002, luminance in steps of 0.0001 cd/m². Primaries are in the order green,
/// blue, red, as in that SEI message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mastering {
    pub primaries: [(u16, u16); 3],
    pub white_point: (u16, u16),
    pub max_luminance: u32,
    pub min_luminance: u32,
}

/// Content light level: the brightest pixel and the brightest frame average, in cd/m².
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LightLevel {
    pub max_content: u16,
    pub max_frame_average: u16,
}

/// The colour boxes of a video sample entry; each is written only when given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ColourBoxes {
    pub colour: Option<Colour>,
    pub mastering: Option<Mastering>,
    pub light: Option<LightLevel>,
}

/// Writes the colour boxes, in the order `colr`, `mdcv`, `clli`.
pub fn colour_boxes(c: &ColourBoxes) -> Vec<u8> {
    let mut o = Out::new();
    if let Some(col) = c.colour {
        let b = o.open(b"colr");
        o.bytes(b"nclx");
        o.u16(col.primaries);
        o.u16(col.transfer);
        o.u16(col.matrix);
        o.u8(if col.full_range { 0x80 } else { 0 });
        o.close(b);
    }
    if let Some(m) = c.mastering {
        let b = o.open(b"mdcv");
        for (x, y) in m.primaries {
            o.u16(x);
            o.u16(y);
        }
        o.u16(m.white_point.0);
        o.u16(m.white_point.1);
        o.u32(m.max_luminance);
        o.u32(m.min_luminance);
        o.close(b);
    }
    if let Some(l) = c.light {
        let b = o.open(b"clli");
        o.u16(l.max_content);
        o.u16(l.max_frame_average);
        o.close(b);
    }
    o.buf
}

/// Writes a visual sample entry (ISO/IEC 14496-12, 12.1.3) of the given type (`avc1`, `hvc1`,
/// `av01`) and size, holding the codec's configuration box and the colour boxes.
pub fn visual(
    kind: &[u8; 4],
    width: u32,
    height: u32,
    config_kind: &[u8; 4],
    config: &[u8],
    colour: &ColourBoxes,
) -> Vec<u8> {
    visual_with_aperture(
        kind,
        (width, height),
        config_kind,
        config,
        colour,
        (width, height),
    )
}

pub(crate) fn visual_with_aperture(
    kind: &[u8; 4],
    (width, height): (u32, u32),
    config_kind: &[u8; 4],
    config: &[u8],
    colour: &ColourBoxes,
    (visible_width, visible_height): (u32, u32),
) -> Vec<u8> {
    let mut o = Out::new();
    let b = o.open(kind);
    o.zeros(6);
    o.u16(1);
    o.u16(0);
    o.u16(0);
    o.zeros(12);
    o.u16(width.min(65535) as u16);
    o.u16(height.min(65535) as u16);
    o.u32(0x0048_0000);
    o.u32(0x0048_0000);
    o.u32(0);
    o.u16(1);
    o.zeros(32);
    o.u16(0x0018);
    o.u16(0xffff);
    let c = o.open(config_kind);
    o.bytes(config);
    o.close(c);
    o.bytes(&colour_boxes(colour));
    if (width, height) != (visible_width, visible_height) {
        let clap = o.open(b"clap");
        o.u32(visible_width);
        o.u32(1);
        o.u32(visible_height);
        o.u32(1);
        // The crop is anchored at the top left. Offsets are signed, in half pixels.
        o.u32(visible_width.wrapping_sub(width));
        o.u32(2);
        o.u32(visible_height.wrapping_sub(height));
        o.u32(2);
        o.close(clap);
    }
    o.close(b);
    o.buf
}

/// Writes an `mp4a` audio sample entry (ISO/IEC 14496-12, 12.2.3, and 14496-14) for the given
/// AAC-LC AudioSpecificConfig, with sixteen-bit samples and the rate in 16.16 fixed point. A
/// configuration that is not AAC-LC gives [`Error::BadAudioConfig`].
pub fn audio(asc: &[u8]) -> Result<(Vec<u8>, aac::AudioConfig), Error> {
    let cfg = aac::parse_config(asc)?;
    let mut o = Out::new();
    let b = o.open(b"mp4a");
    o.zeros(6);
    o.u16(1);
    o.zeros(8);
    o.u16(cfg.channels);
    o.u16(16);
    o.u16(0);
    o.u16(0);
    o.u32(if cfg.sample_rate <= 65535 {
        cfg.sample_rate << 16
    } else {
        0
    });
    o.bytes(&aac::esds(asc));
    o.close(b);
    Ok((o.buf, cfg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr10_writes_all_three_colour_boxes_with_their_fields() {
        let m = Mastering {
            primaries: [(13250, 34500), (7500, 3000), (34000, 16000)],
            white_point: (15635, 16450),
            max_luminance: 10_000_000,
            min_luminance: 50,
        };
        let l = LightLevel {
            max_content: 1000,
            max_frame_average: 400,
        };
        let c = ColourBoxes {
            colour: Some(Colour::hdr10()),
            mastering: Some(m),
            light: Some(l),
        };
        let b = colour_boxes(&c);
        assert_eq!(
            &b[..19],
            &[
                0, 0, 0, 19, b'c', b'o', b'l', b'r', b'n', b'c', b'l', b'x', 0, 9, 0, 16, 0, 9, 0
            ]
        );
        assert_eq!(&b[19..27], &[0, 0, 0, 32, b'm', b'd', b'c', b'v']);
        assert_eq!(&b[27..29], &13250u16.to_be_bytes());
        assert_eq!(&b[47..51], &50u32.to_be_bytes());
        assert_eq!(
            &b[51..],
            &[0, 0, 0, 12, b'c', b'l', b'l', b'i', 3, 0xe8, 1, 0x90]
        );
        assert!(colour_boxes(&ColourBoxes::default()).is_empty());
        let full = Colour {
            full_range: true,
            ..Colour::bt709()
        };
        assert_eq!(
            colour_boxes(&ColourBoxes {
                colour: Some(full),
                ..Default::default()
            })[18],
            0x80
        );
    }

    #[test]
    fn a_visual_entry_has_the_fixed_layout_then_its_config_box() {
        let e = visual(
            b"avc1",
            1920,
            1080,
            b"avcC",
            &[1, 2, 3],
            &ColourBoxes::default(),
        );
        assert_eq!(e.len(), 86 + 11);
        assert_eq!(&e[4..8], b"avc1");
        assert_eq!(&e[14..16], &[0, 1]);
        assert_eq!(&e[32..36], &[0x07, 0x80, 0x04, 0x38]);
        assert_eq!(&e[82..86], &[0, 0x18, 0xff, 0xff]);
        assert_eq!(&e[86..], &[0, 0, 0, 11, b'a', b'v', b'c', b'C', 1, 2, 3]);
    }

    #[test]
    fn an_audio_entry_carries_channels_rate_and_esds() {
        let (e, cfg) = audio(&[0x11, 0x90]).unwrap();
        assert_eq!(cfg.sample_rate, 48000);
        assert_eq!(&e[4..8], b"mp4a");
        assert_eq!(&e[24..28], &[0, 2, 0, 16]);
        assert_eq!(&e[32..36], &(48000u32 << 16).to_be_bytes());
        assert_eq!(&e[40..44], b"esds");
        assert_eq!(audio(&[0x2b, 0x92]), Err(Error::BadAudioConfig));
    }
}
