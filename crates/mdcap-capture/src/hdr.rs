//! Pixel comparison, rotation and colour conversion without Win32.

use mdcap_model::geom::Rect;

pub(crate) struct Output {
    pub rect: Rect,
    pub gdi: Vec<u32>,
    pub float: Option<Float>,
}

pub(crate) struct Float {
    pub rgba: Vec<u16>,
    pub white: f64,
}

/// The late float and GDI samples, grouped by display.
pub struct LateFrame {
    pub(crate) outputs: Vec<Output>,
    /// Time spent acquiring and copying the displays.
    pub elapsed_ms: u128,
    /// The number of successful acquisitions that carried only the mouse pointer.
    pub pointer_frames: u32,
    /// Time at which the last late GDI copy completed.
    pub sampled_at: std::time::Instant,
}

/// The result of comparing the two GDI samples over the selection.
pub enum FrameDecision {
    /// The selection changed before the late frame.
    Changed(usize),
    /// No HDR display contributes to this selection.
    Sdr,
    /// The late samples do not cover the captured display geometry.
    Incomplete,
    /// The GDI samples agree, so the float frame can supply the selected RGB pixels.
    Exact(Exact),
}

/// The converted selection and optional linear half-float pixels.
pub struct Exact {
    /// Top-down, straight RGBA at device resolution.
    pub rgba: Vec<u8>,
    /// Top-down scRGB half words, kept only for a selection with above-white values.
    pub hdr: Option<Vec<u16>>,
    /// Count of RGB pixels that differ from the hotkey GDI copy.
    pub different: usize,
    /// Count of on-display pixels compared.
    pub compared: usize,
    /// Largest finite RGB scRGB value in the selection.
    pub max_scrgb: f64,
    /// Count of float pixels with a channel above SDR white.
    pub above_white: usize,
}

impl LateFrame {
    /// Checks only the selected region. Off-display pixels stay transparent.
    pub fn decide(
        &self,
        frozen: &[u32],
        desktop: Rect,
        selection: Rect,
        displays: &[Rect],
    ) -> FrameDecision {
        if selection.is_empty()
            || desktop.intersect(selection) != Some(selection)
            || area(desktop) != Some(frozen.len())
        {
            return FrameDecision::Incomplete;
        }
        let mut regions = Vec::new();
        for display in displays {
            let Some(region) = display.intersect(selection) else {
                continue;
            };
            if regions.iter().any(|(area, _)| *area == region) {
                continue;
            }
            let Some(output) = self.outputs.iter().find(|output| output.rect == *display) else {
                return FrameDecision::Incomplete;
            };
            let count = area(*display).unwrap_or_default();
            if output.gdi.len() != count
                || output
                    .float
                    .as_ref()
                    .is_some_and(|f| count.checked_mul(4) != Some(f.rgba.len()))
            {
                return FrameDecision::Incomplete;
            }
            regions.push((region, output));
        }
        if !regions.iter().any(|(_, out)| out.float.is_some()) {
            return FrameDecision::Sdr;
        }
        let mut changed = 0;
        for (region, output) in &regions {
            for y in region.y..region.bottom() {
                let first = offset(desktop, region.x, y);
                let second = offset(output.rect, region.x, y);
                let n = region.w as usize;
                changed += frozen[first..first + n]
                    .iter()
                    .zip(&output.gdi[second..second + n])
                    .filter(|(a, b)| (*a ^ *b) & 0xff_ffff != 0)
                    .count();
            }
        }
        if changed != 0 {
            return FrameDecision::Changed(changed);
        }
        let Some(words) = area(selection).and_then(|n| n.checked_mul(4)) else {
            return FrameDecision::Incomplete;
        };
        let mut exact = Exact {
            rgba: vec![0; words],
            hdr: None,
            different: 0,
            compared: 0,
            max_scrgb: 0.0,
            above_white: 0,
        };
        for (region, output) in &regions {
            let table = output.float.as_ref().map(|f| srgb_table(f.white));
            for y in region.y..region.bottom() {
                for x in region.x..region.right() {
                    let index = offset(output.rect, x, y);
                    let to = offset(selection, x, y) * 4;
                    let [b, g, r, _] = output.gdi[index].to_le_bytes();
                    let base = [r, g, b];
                    let colour = if let (Some(float), Some(table)) = (&output.float, &table) {
                        let rgb = &float.rgba[index * 4..index * 4 + 3];
                        let levels = [half(rgb[0]), half(rgb[1]), half(rgb[2])];
                        let peak = levels
                            .into_iter()
                            .filter(|v| v.is_finite())
                            .fold(0.0_f64, f64::max);
                        exact.max_scrgb = exact.max_scrgb.max(peak);
                        if peak > float.white {
                            exact.above_white += 1;
                            levels.map(|level| srgb(level / peak))
                        } else {
                            [
                                table[rgb[0] as usize],
                                table[rgb[1] as usize],
                                table[rgb[2] as usize],
                            ]
                        }
                    } else {
                        base
                    };
                    exact.different += usize::from(colour != base);
                    exact.compared += 1;
                    exact.rgba[to..to + 3].copy_from_slice(&colour);
                    exact.rgba[to + 3] = 255;
                }
            }
        }
        if exact.above_white != 0 {
            let mut original = vec![0; words];
            let linear = std::array::from_fn::<_, 256, _>(|i| {
                let s = i as f64 / 255.0;
                to_half(if s <= 0.04045 {
                    s / 12.92
                } else {
                    ((s + 0.055) / 1.055).powf(2.4)
                })
            });
            for (region, output) in regions {
                for y in region.y..region.bottom() {
                    for x in region.x..region.right() {
                        let from = offset(output.rect, x, y);
                        let to = offset(selection, x, y) * 4;
                        if let Some(float) = &output.float {
                            original[to..to + 4]
                                .copy_from_slice(&float.rgba[from * 4..from * 4 + 4]);
                        } else {
                            let [b, g, r, _] = output.gdi[from].to_le_bytes();
                            original[to..to + 4].copy_from_slice(&[
                                linear[r as usize],
                                linear[g as usize],
                                linear[b as usize],
                                0x3c00,
                            ]);
                        }
                    }
                }
            }
            exact.hdr = Some(original);
        }
        FrameDecision::Exact(exact)
    }
}

fn area(rect: Rect) -> Option<usize> {
    (rect.w as usize).checked_mul(rect.h as usize)
}

fn offset(bounds: Rect, x: i32, y: i32) -> usize {
    (y - bounds.y) as usize * bounds.w as usize + (x - bounds.x) as usize
}

fn srgb_table(white: f64) -> Vec<u8> {
    (0..=u16::MAX)
        .map(|bits| srgb(half(bits) / white))
        .collect()
}

fn srgb(v: f64) -> u8 {
    let x = v.clamp(0.0, 1.0);
    let encoded = if x <= 0.0031308 {
        12.92 * x
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    };
    (255.0 * encoded).round() as u8
}

fn half(bits: u16) -> f64 {
    let sign = if bits & 0x8000 == 0 { 1.0 } else { -1.0 };
    let exponent = i32::from((bits >> 10) & 31);
    let fraction = f64::from(bits & 1023);
    sign * match exponent {
        0 => fraction * (1.0 / 16_777_216.0),
        31 if fraction == 0.0 => f64::INFINITY,
        31 => f64::NAN,
        e => (1.0 + fraction / 1024.0) * 2.0_f64.powi(e - 15),
    }
}

// This encoder is used for finite, nonnegative linear SDR and test-card values.
fn to_half(v: f64) -> u16 {
    if v < 2.0_f64.powi(-14) {
        return (v * 16_777_216.0).round_ties_even() as u16;
    }
    let exponent = v.log2().floor() as i32;
    let significand = (v * 2.0_f64.powi(10 - exponent)).round_ties_even() as u16;
    ((exponent + 14) as u16) * 1024 + significand
}

pub(crate) fn rotate(source: Vec<u16>, width: usize, height: usize, turns: u8) -> Vec<u16> {
    if turns == 0 {
        return source;
    }
    let mut result = vec![0; source.len()];
    let stride = if turns == 2 { width } else { height };
    for y in 0..height {
        for x in 0..width {
            let (u, v) = match turns {
                1 => (height - 1 - y, x),
                2 => (width - 1 - x, height - 1 - y),
                _ => (y, width - 1 - x),
            };
            let a = (y * width + x) * 4;
            let b = (v * stride + u) * 4;
            result[b..b + 4].copy_from_slice(&source[a..a + 4]);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_lifted_sdr_channel_returns_its_original_byte() {
        let table = srgb_table(3.0);
        for i in 0..=255 {
            let s = f64::from(i) / 255.0;
            let l = if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            };
            assert_eq!(table[to_half(l * 3.0) as usize], i as u8);
        }
        assert_eq!(table[0xfc00], 0);
        assert_eq!(table[0x7c00], 255);
        assert_eq!(table[0x7fff], 0);
    }

    #[test]
    fn equality_is_local_and_preserves_above_white_half_words_and_transparent_gaps() {
        let display = Rect::new(-2, 3, 2, 1);
        let desktop = Rect::new(-2, 3, 3, 1);
        let late = LateFrame {
            outputs: vec![Output {
                rect: display,
                gdi: vec![0, 9],
                float: Some(Float {
                    rgba: vec![0x4400, 0x4200, 0x4000, 0x3c00, 0, 0, 0, 0x3c00],
                    white: 3.0,
                }),
            }],
            elapsed_ms: 0,
            pointer_frames: 0,
            sampled_at: std::time::Instant::now(),
        };
        assert!(matches!(
            late.decide(&[0, 8, 42], desktop, desktop, &[display]),
            FrameDecision::Changed(1)
        ));
        assert!(matches!(
            late.decide(&[0, 8, 42], desktop, desktop, &[desktop]),
            FrameDecision::Incomplete
        ));
        let FrameDecision::Exact(picture) = late.decide(&[0, 9, 42], desktop, desktop, &[display])
        else {
            panic!()
        };
        assert_eq!(
            (
                picture.different,
                picture.compared,
                picture.above_white,
                picture.max_scrgb
            ),
            (2, 2, 1, 4.0)
        );
        assert_eq!(&picture.rgba[8..], &[0; 4]);
        assert_eq!(
            &picture.hdr.unwrap()[..4],
            &[0x4400, 0x4200, 0x4000, 0x3c00]
        );
        let FrameDecision::Exact(picture) =
            late.decide(&[0, 9, 42], desktop, Rect::new(-1, 3, 1, 1), &[display])
        else {
            panic!()
        };
        assert!(picture.hdr.is_none());
    }

    #[test]
    fn output_rotation_keeps_pixel_channels_together() {
        let input = [0, 1, 2, 3, 4, 5]
            .into_iter()
            .flat_map(|x| [x; 4])
            .collect::<Vec<_>>();
        for (turns, expect) in [
            (0, [0, 1, 2, 3, 4, 5]),
            (1, [3, 0, 4, 1, 5, 2]),
            (2, [5, 4, 3, 2, 1, 0]),
            (3, [2, 5, 1, 4, 0, 3]),
        ] {
            assert_eq!(
                rotate(input.clone(), 3, 2, turns)
                    .into_iter()
                    .step_by(4)
                    .collect::<Vec<_>>(),
                expect
            );
        }
    }
}
