use crate::CHANNELS;

/// The endpoint's mix format, as far as this crate needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MixFormat {
    pub sample_rate: u32,
    pub channels: u16,
    /// Bits in one stored sample (the container, for 32-bit PCM carrying 24 valid bits).
    pub bits: u16,
    pub float: bool,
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

/// Interleaved stereo f32 from one buffer of the mix format. Channels only, no rate change:
/// mono is copied to both sides, stereo passes through, more than two channels keep front
/// left and right plus the third channel (the centre in the usual layouts) at -3 dB, and
/// the rest are left out.
pub fn to_stereo_f32(data: &[u8], fmt: &MixFormat) -> Vec<f32> {
    let width = fmt.bits as usize / 8;
    let ch = fmt.channels as usize;
    let mut out = Vec::with_capacity(data.len() / fmt.frame_bytes().max(1) * CHANNELS);
    for frame in data.chunks_exact(fmt.frame_bytes()) {
        let s = |i: usize| fmt.sample(&frame[i * width..(i + 1) * width]);
        match ch {
            1 => {
                let m = s(0);
                out.extend([m, m]);
            }
            2 => out.extend([s(0), s(1)]),
            _ => {
                let c = s(2) * std::f32::consts::FRAC_1_SQRT_2;
                out.extend([s(0) + c, s(1) + c]);
            }
        }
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

    #[test]
    fn mono_is_copied_and_surround_keeps_front_and_centre() {
        let mono: Vec<u8> = 0.5f32.to_le_bytes().to_vec();
        assert_eq!(to_stereo_f32(&mono, &fmt(1, 32, true)), [0.5, 0.5]);
        let six: Vec<u8> = [0.1f32, 0.2, 0.0, 0.9, 0.9, 0.9]
            .iter()
            .flat_map(|f| f.to_le_bytes())
            .collect();
        assert_eq!(to_stereo_f32(&six, &fmt(6, 32, true)), [0.1, 0.2]);
        let with_centre: Vec<u8> = [0.0f32, 0.0, 1.0]
            .iter()
            .flat_map(|f| f.to_le_bytes())
            .collect();
        let out = to_stereo_f32(&with_centre, &fmt(3, 32, true));
        assert!((out[0] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6 && out[0] == out[1]);
    }

    #[test]
    fn only_known_layouts_are_supported() {
        assert!(fmt(2, 32, true).supported());
        assert!(!fmt(2, 16, true).supported());
        assert!(!fmt(0, 16, false).supported());
    }
}
