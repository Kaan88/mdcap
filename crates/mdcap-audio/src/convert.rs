use crate::CHANNELS;

/// The endpoint's mix format, as far as this crate needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MixFormat {
    pub sample_rate: u32,
    pub channels: u16,
    /// Bits in one stored sample (the container, for 32-bit PCM carrying 24 valid bits).
    pub bits: u16,
    pub float: bool,
    /// WAVEFORMATEXTENSIBLE's `dwChannelMask`; 0 when the format has none.
    pub channel_mask: u32,
}

impl MixFormat {
    pub fn supported(&self) -> bool {
        self.channels >= 1
            && self.sample_rate > 0
            && matches!((self.float, self.bits), (true, 32) | (false, 16 | 24 | 32))
    }

    pub fn frame_bytes(&self) -> usize {
        self.channels as usize * (self.bits as usize / 8)
    }

    fn sample(&self, b: &[u8]) -> f32 {
        match (self.float, self.bits) {
            (true, _) => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            (false, 16) => i16::from_le_bytes([b[0], b[1]]) as f32 / 32_768.0,
            (false, 24) => i32::from_le_bytes([0, b[0], b[1], b[2]]) as f32 / 2_147_483_648.0,
            _ => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
        }
    }
}

const FRAC: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// How much of each source channel goes to (left, right). Channel `i` is the i-th set bit
/// of the mask, as WASAPI orders them. ITU-style: front left/right at 1, centre and the
/// surround and back channels at 0.707 to their side (centre and back centre to both),
/// LFE left out. With no usable mask only the first two channels are used.
fn coefficients(fmt: &MixFormat) -> Vec<(f32, f32)> {
    let ch = fmt.channels as usize;
    match ch {
        1 => return vec![(1.0, 1.0)],
        2 => return vec![(1.0, 0.0), (0.0, 1.0)],
        _ => {}
    }
    let mut out = vec![(0.0, 0.0); ch];
    out[0] = (1.0, 0.0);
    out[1] = (0.0, 1.0);
    if fmt.channel_mask.count_ones() as usize != ch {
        return out;
    }
    let mut slot = 0;
    for bit in 0..32 {
        if fmt.channel_mask & (1 << bit) == 0 {
            continue;
        }
        out[slot] = match bit {
            0 => (1.0, 0.0),                // front left
            1 => (0.0, 1.0),                // front right
            2 | 8 => (FRAC, FRAC),          // front centre, back centre
            3 => (0.0, 0.0),                // LFE
            4 | 6 | 9 | 14 => (FRAC, 0.0),  // back left, front left of centre, side left
            5 | 7 | 10 | 15 => (0.0, FRAC), // back right, front right of centre, side right
            _ => (0.0, 0.0),
        };
        slot += 1;
    }
    out
}

/// Interleaved stereo f32 from one buffer of the mix format. Channels only, no rate change:
/// mono is copied to both sides, stereo passes through, more channels are mixed down by
/// `coefficients`. **The downmix is a plain sum, so a loud surround mix can exceed +-1.0;
/// the encoder (R12) must clamp or attenuate.**
pub fn to_stereo_f32(data: &[u8], fmt: &MixFormat) -> Vec<f32> {
    let width = fmt.bits as usize / 8;
    let coef = coefficients(fmt);
    let mut out = Vec::with_capacity(data.len() / fmt.frame_bytes().max(1) * CHANNELS);
    for frame in data.chunks_exact(fmt.frame_bytes()) {
        let (mut l, mut r) = (0.0, 0.0);
        for (i, &(wl, wr)) in coef.iter().enumerate() {
            if wl != 0.0 || wr != 0.0 {
                let v = fmt.sample(&frame[i * width..(i + 1) * width]);
                l += v * wl;
                r += v * wr;
            }
        }
        out.extend([l, r]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt(channels: u16, bits: u16, float: bool) -> MixFormat {
        MixFormat {
            sample_rate: 44_100,
            channels,
            bits,
            float,
            channel_mask: 0,
        }
    }

    #[test]
    fn float_stereo_passes_through() {
        let data: Vec<u8> = [0.25f32, -0.5, 1.0, 0.0]
            .iter()
            .flat_map(|f| f.to_le_bytes())
            .collect();
        assert_eq!(
            to_stereo_f32(&data, &fmt(2, 32, true)),
            [0.25, -0.5, 1.0, 0.0]
        );
    }

    #[test]
    fn integer_formats_are_normalised() {
        let d16: Vec<u8> = [16_384i16, -32_768]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        assert_eq!(to_stereo_f32(&d16, &fmt(2, 16, false)), [0.5, -1.0]);
        // 24-bit packed: 0x400000 is half scale.
        assert_eq!(
            to_stereo_f32(&[0, 0, 0x40, 0, 0, 0xC0], &fmt(2, 24, false)),
            [0.5, -0.5]
        );
        let d32: Vec<u8> = [1i32 << 30, 0]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        assert_eq!(to_stereo_f32(&d32, &fmt(2, 32, false)), [0.5, 0.0]);
    }

    fn mixed(channels: u16, mask: u32, frame: &[f32]) -> Vec<f32> {
        let f = MixFormat {
            channel_mask: mask,
            ..fmt(channels, 32, true)
        };
        let bytes: Vec<u8> = frame.iter().flat_map(|v| v.to_le_bytes()).collect();
        to_stereo_f32(&bytes, &f)
    }

    fn near(a: &[f32], b: &[f32]) {
        assert!(
            a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-6),
            "{a:?} vs {b:?}"
        );
    }

    #[test]
    fn mono_is_copied() {
        let mono: Vec<u8> = 0.5f32.to_le_bytes().to_vec();
        assert_eq!(to_stereo_f32(&mono, &fmt(1, 32, true)), [0.5, 0.5]);
    }

    #[test]
    fn two_point_one_drops_the_lfe() {
        near(&mixed(3, 0xB, &[0.1, 0.2, 0.9]), &[0.1, 0.2]);
    }

    #[test]
    fn quad_adds_the_backs_at_minus_3_db() {
        // FL FR BL BR
        near(
            &mixed(4, 0x33, &[0.1, 0.2, 1.0, 0.5]),
            &[0.1 + FRAC, 0.2 + FRAC * 0.5],
        );
    }

    #[test]
    fn five_point_one_with_back_or_side_pair() {
        // FL FR FC LFE BL BR
        near(
            &mixed(6, 0x3F, &[0.1, 0.2, 1.0, 0.9, 0.5, 0.0]),
            &[0.1 + FRAC + FRAC * 0.5, 0.2 + FRAC],
        );
        // FL FR FC LFE SL SR
        near(
            &mixed(6, 0x60F, &[0.0, 0.0, 0.0, 0.9, 1.0, 0.5]),
            &[FRAC, FRAC * 0.5],
        );
    }

    #[test]
    fn seven_point_one_sums_centre_back_and_side() {
        // FL FR FC LFE BL BR SL SR
        near(
            &mixed(8, 0x63F, &[0.1, 0.2, 1.0, 0.9, 1.0, 0.0, 1.0, 0.0]),
            &[0.1 + 3.0 * FRAC, 0.2 + FRAC],
        );
    }

    #[test]
    fn the_sum_can_exceed_full_scale() {
        let out = mixed(6, 0x3F, &[1.0, 1.0, 1.0, 0.0, 1.0, 1.0]);
        assert!(out[0] > 1.0);
    }

    #[test]
    fn an_unknown_or_mismatched_mask_uses_front_left_and_right_only() {
        near(&mixed(6, 0, &[0.1, 0.2, 0.0, 0.9, 0.9, 0.9]), &[0.1, 0.2]);
        near(&mixed(6, 0x7, &[0.1, 0.2, 1.0, 0.9, 0.9, 0.9]), &[0.1, 0.2]);
    }

    #[test]
    fn only_known_layouts_are_supported() {
        assert!(fmt(2, 32, true).supported());
        assert!(!fmt(2, 16, true).supported());
        assert!(!fmt(0, 16, false).supported());
    }
}
