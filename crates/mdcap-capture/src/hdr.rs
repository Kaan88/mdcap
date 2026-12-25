//! Pixel comparison, rotation and colour conversion without Win32.

use crate::{
    curve::Curve,
    rebuild::{self, Counts, Distortion, Rebuilt, TileKind},
};
use mdcap_model::geom::Rect;
use std::sync::Arc;

pub(crate) struct Output {
    pub rect: Rect,
    pub gdi: Vec<u32>,
    pub float: Option<Float>,
}

pub(crate) struct Float {
    pub rgba: Vec<u16>,
    pub white: f64,
    pub curve: Curve,
}

/// The late float and GDI samples, grouped by display.
pub struct LateFrame {
    /// Performance counter when the GPU texture was available, if a frame was acquired.
    pub acquired_qpc: Option<u64>,
    pub(crate) outputs: Vec<Output>,
    /// Time spent acquiring and copying the displays.
    pub elapsed_ms: u128,
    /// The number of successful acquisitions that carried only the mouse pointer.
    pub pointer_frames: u32,
    /// The number of acquisitions without an image whose metadata was mixed.
    pub unclear_frames: u32,
    /// Time at which the last late GDI copy completed.
    pub sampled_at: std::time::Instant,
}

/// The result of comparing the two GDI samples over the selection.
pub enum FrameDecision {
    /// No HDR display contributes to this selection.
    Sdr,
    /// The late samples do not cover the captured display geometry.
    Incomplete,
    /// Reconstruction ran out of time or was cancelled.
    Budget,
    /// The late frame supplied evidence to rebuild the key-time pixels.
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
    /// Selected displays whose late frame was unavailable; those pixels come from GDI.
    pub missing_displays: usize,
    /// Largest finite RGB scRGB value in the selection.
    pub max_scrgb: f64,
    /// Count of float pixels with a channel above SDR white.
    pub above_white: usize,
    /// Provenance over visible selection pixels.
    pub counts: Counts,
    /// Distortion found in the sampled windows.
    pub profiles: Vec<(Rect, Distortion)>,
}

/// Why complete display tiles could not be calibrated.
pub enum PrepareError {
    /// Some requested output geometry was missing or invalid.
    Incomplete,
    /// Calibration ran out of time or was cancelled.
    Budget,
}

impl From<PrepareError> for FrameDecision {
    fn from(value: PrepareError) -> Self {
        match value {
            PrepareError::Incomplete => Self::Incomplete,
            PrepareError::Budget => Self::Budget,
        }
    }
}

/// Completed calibration and rebuilt tiles for reuse by preview and export.
pub struct Reconstruction {
    frame: Arc<LateFrame>,
    desktop: Rect,
    regions: Vec<Option<Rebuilt>>,
    windows: Vec<Rect>,
}

impl LateFrame {
    /// Rebuilds complete display-aligned tiles, with cooperative deadline checks.
    pub fn prepare(
        self: &Arc<Self>,
        frozen: &[u32],
        desktop: Rect,
        displays: &[Rect],
        windows: &[Rect],
        keep_going: impl Fn() -> bool,
    ) -> Result<Reconstruction, PrepareError> {
        if area(desktop) != Some(frozen.len())
            || displays
                .iter()
                .any(|rect| self.outputs.iter().all(|output| output.rect != *rect))
        {
            return Err(PrepareError::Incomplete);
        }
        let mut regions = Vec::with_capacity(self.outputs.len());
        for output in &self.outputs {
            if !keep_going() {
                return Err(PrepareError::Budget);
            }
            let rect = output.rect;
            if !displays.contains(&rect) {
                regions.push(None);
                continue;
            }
            let Some(float) = &output.float else {
                regions.push(None);
                continue;
            };
            let len = area(rect).ok_or(PrepareError::Incomplete)?;
            if desktop.intersect(rect) != Some(rect)
                || output.gdi.len() != len
                || len.checked_mul(4) != Some(float.rgba.len())
            {
                return Err(PrepareError::Incomplete);
            }
            let table = capture_table(float.white, float.curve);
            let threshold = white_limit(float.white);
            let mut a = Vec::with_capacity(len);
            let mut gpu = Vec::with_capacity(len);
            for y in rect.y..rect.bottom() {
                if !keep_going() {
                    return Err(PrepareError::Budget);
                }
                let start = offset(desktop, rect.x, y);
                a.extend_from_slice(&frozen[start..start + rect.w as usize]);
                let start = offset(rect, rect.x, y) * 4;
                gpu.extend(
                    float.rgba[start..start + rect.w as usize * 4]
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|p| pack_float(p, &table, threshold, float.curve)),
                );
            }
            let rebuilt = rebuild::rebuild_with_curve(
                rect,
                &a,
                &output.gdi,
                &gpu,
                windows,
                (float.white, float.curve),
                &keep_going,
            )
            .ok_or(PrepareError::Budget)?;
            regions.push(Some(rebuilt));
        }
        Ok(Reconstruction {
            frame: Arc::clone(self),
            desktop,
            regions,
            windows: windows.to_vec(),
        })
    }
}

impl Reconstruction {
    /// Returns one BGRA buffer per reconstructed display without cropping or recalibrating.
    pub fn preview(&self, keep_going: impl Fn() -> bool) -> Option<Vec<(Rect, Vec<u8>)>> {
        let mut pictures = Vec::new();
        for (output, region) in self.frame.outputs.iter().zip(&self.regions) {
            let Some(region) = region else { continue };
            let mut buffer = Vec::with_capacity(region.rgb.len() * 4);
            for chunk in region.rgb.chunks(8192) {
                if !keep_going() {
                    return None;
                }
                for colour in chunk {
                    buffer.extend_from_slice(&(colour | 0xff00_0000).to_le_bytes());
                }
            }
            pictures.push((output.rect, buffer));
        }
        Some(pictures)
    }

    /// Crops already calibrated tiles, normalizing HDR to the first selected HDR display’s white.
    pub fn crop(
        &self,
        frozen: &[u32],
        selection: Rect,
        displays: &[Rect],
        keep_going: impl Fn() -> bool,
    ) -> FrameDecision {
        Self::crop_across(
            &[self],
            self.desktop,
            frozen,
            selection,
            displays,
            keep_going,
        )
    }

    /// Composes independently sampled displays, using the key image for unavailable outputs.
    pub fn crop_across(
        samples: &[&Self],
        desktop: Rect,
        frozen: &[u32],
        selection: Rect,
        displays: &[Rect],
        keep_going: impl Fn() -> bool,
    ) -> FrameDecision {
        Self::crop_pieces(
            samples,
            desktop,
            frozen,
            selection,
            displays,
            &[selection],
            keep_going,
        )
    }

    /// Crops to the selected screen pieces, leaving other pixels in the canvas transparent.
    pub fn crop_pieces(
        samples: &[&Self],
        desktop: Rect,
        frozen: &[u32],
        selection: Rect,
        displays: &[Rect],
        pieces: &[Rect],
        keep_going: impl Fn() -> bool,
    ) -> FrameDecision {
        if selection.is_empty()
            || desktop.intersect(selection) != Some(selection)
            || area(desktop) != Some(frozen.len())
            || samples.iter().any(|sample| sample.desktop != desktop)
        {
            return FrameDecision::Incomplete;
        }
        let mut targets = Vec::new();
        let intersections = displays.iter().flat_map(|display| {
            pieces.iter().filter_map(move |piece| {
                Some((display, display.intersect(*piece)?.intersect(selection)?))
            })
        });
        for (display, rect) in intersections {
            if targets.iter().any(|(_, prior, _)| *prior == rect) {
                continue;
            }
            let sample = samples.iter().find_map(|sample| {
                sample
                    .frame
                    .outputs
                    .iter()
                    .zip(&sample.regions)
                    .find(|(output, _)| output.rect == *display)
                    .map(|(output, rebuilt)| (output, rebuilt.as_ref(), sample.windows.as_slice()))
            });
            targets.push((*display, rect, sample));
        }
        let Some(reference) = targets.iter().find_map(|(_, _, sample)| {
            let (output, _, _) = sample.as_ref()?;
            output.float.as_ref().map(|f| f.white)
        }) else {
            return if targets.iter().any(|(_, _, sample)| sample.is_none()) {
                FrameDecision::Incomplete
            } else {
                FrameDecision::Sdr
            };
        };
        let Some(words) = area(selection).and_then(|n| n.checked_mul(4)) else {
            return FrameDecision::Incomplete;
        };
        let mut exact = Exact {
            rgba: vec![0; words],
            hdr: None,
            different: 0,
            compared: 0,
            missing_displays: targets
                .iter()
                .filter(|(_, _, sample)| sample.is_none())
                .count(),
            max_scrgb: 0.0,
            above_white: 0,
            counts: Counts::default(),
            profiles: Vec::new(),
        };
        for &(display, rect, sample) in &targets {
            let rebuilt = sample.and_then(|(_, rebuilt, _)| rebuilt);
            let float = sample.and_then(|(output, _, _)| output.float.as_ref());
            let mut counted = rebuilt.map_or_else(Vec::new, |r| vec![false; r.tiles.len()]);
            let threshold = float.map_or(u16::MAX, |f| white_limit(f.white));
            for y in rect.y..rect.bottom() {
                if !keep_going() {
                    return FrameDecision::Budget;
                }
                for x in rect.x..rect.right() {
                    let i = offset(display, x, y);
                    let key = frozen[offset(desktop, x, y)] & 0xff_ffff;
                    let mut colour = key;
                    if let Some(r) = rebuilt {
                        colour = r.rgb[i];
                        let tile = r.tile(i);
                        if !counted[tile] {
                            counted[tile] = true;
                            exact.counts.tile(r.tiles[tile]);
                        }
                        exact.counts.clipped_kept += usize::from(r.clipped[i]);
                        if matches!(r.tiles[tile], TileKind::Gpu | TileKind::Late)
                            && let Some(f) = float
                        {
                            let peak = peak(&f.rgba[i * 4..i * 4 + 3]);
                            exact.max_scrgb = exact.max_scrgb.max(half(peak));
                            exact.above_white += usize::from(peak > threshold);
                        }
                    }
                    let to = offset(selection, x, y) * 4;
                    exact.rgba[to..to + 3].copy_from_slice(&rebuild::rgb(colour));
                    exact.rgba[to + 3] = 255;
                    exact.different += usize::from(colour != key);
                    exact.compared += 1;
                }
            }
            if let Some((_, Some(r), windows)) = sample {
                exact.profiles.extend(
                    windows
                        .iter()
                        .copied()
                        .zip(r.profiles.iter().copied())
                        .filter(|(window, profile)| {
                            window.intersect(rect).is_some() && *profile != Distortion::Unknown
                        }),
                );
                if let Some(profile) = r.profiles.last() {
                    exact.profiles.push((display, *profile));
                }
            }
        }
        if exact.above_white != 0 {
            let mut hdr = vec![0; words];
            for (display, rect, sample) in targets {
                let rebuilt = sample.and_then(|(_, rebuilt, _)| rebuilt);
                let float = sample.and_then(|(output, _, _)| output.float.as_ref());
                let curve = float.map_or(Curve::Srgb, |f| f.curve);
                let table = std::array::from_fn::<_, 256, _>(|i| {
                    to_half(curve.decode(i as u8) * reference)
                });
                for y in rect.y..rect.bottom() {
                    if !keep_going() {
                        return FrameDecision::Budget;
                    }
                    for x in rect.x..rect.right() {
                        let i = offset(display, x, y);
                        let to = offset(selection, x, y) * 4;
                        if rebuilt.is_some_and(|r| {
                            matches!(r.tiles[r.tile(i)], TileKind::Gpu | TileKind::Late)
                        }) && let Some(f) = float
                        {
                            let source = &f.rgba[i * 4..i * 4 + 4];
                            if f.white == reference {
                                hdr[to..to + 4].copy_from_slice(source);
                            } else {
                                for channel in 0..3 {
                                    hdr[to + channel] =
                                        signed_half(half(source[channel]) * reference / f.white);
                                }
                                hdr[to + 3] = source[3];
                            }
                        } else {
                            let [r, g, b, _] =
                                exact.rgba[to..to + 4].try_into().expect("RGBA pixel");
                            hdr[to..to + 4].copy_from_slice(&[
                                table[r as usize],
                                table[g as usize],
                                table[b as usize],
                                0x3c00,
                            ]);
                        }
                    }
                }
            }
            exact.hdr = Some(hdr);
        }
        FrameDecision::Exact(exact)
    }
}

fn peak(rgb: &[u16]) -> u16 {
    rgb.iter()
        .copied()
        .filter(|bits| *bits < 0x7c00)
        .max()
        .unwrap_or(0)
}

pub(crate) fn pack_float(pixel: &[u16; 4], table: &[u8], threshold: u16, curve: Curve) -> u32 {
    let max = pixel[0].max(pixel[1]).max(pixel[2]);
    let rgb = if max > threshold && peak(&pixel[..3]) > threshold {
        let max = peak(&pixel[..3]);
        std::array::from_fn(|i| curve.encode(half(pixel[i]) / half(max)))
    } else {
        std::array::from_fn(|i| table[pixel[i] as usize])
    };
    rebuild::pack(rgb)
}

pub(crate) fn signed_half(v: f64) -> u16 {
    let sign = if v.is_sign_negative() { 0x8000 } else { 0 };
    sign | to_half(v.abs().min(65504.0))
}

pub(crate) fn white_limit(white: f64) -> u16 {
    to_half(white).saturating_add(1)
}

pub(crate) fn linear(channel: u8) -> f64 {
    let s = f64::from(channel) / 255.0;
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

fn area(rect: Rect) -> Option<usize> {
    (rect.w as usize).checked_mul(rect.h as usize)
}

fn offset(bounds: Rect, x: i32, y: i32) -> usize {
    (y - bounds.y) as usize * bounds.w as usize + (x - bounds.x) as usize
}

pub(crate) fn srgb_table(white: f64) -> Vec<u8> {
    capture_table(white, Curve::Srgb)
}

pub(crate) fn capture_table(white: f64, curve: Curve) -> Vec<u8> {
    (0..=u16::MAX)
        .map(|bits| curve.encode(half(bits) / white))
        .collect()
}

impl Curve {
    pub(crate) fn encode(self, v: f64) -> u8 {
        match self {
            Self::Srgb => srgb(v),
            Self::Gamma(gamma) => {
                (255.0 * v.clamp(0.0, 1.0).powf(1.0 / f64::from(gamma))).round() as u8
            }
        }
    }

    fn decode(self, channel: u8) -> f64 {
        match self {
            Self::Srgb => linear(channel),
            Self::Gamma(gamma) => (f64::from(channel) / 255.0).powf(f64::from(gamma)),
        }
    }
}

pub(crate) fn srgb(v: f64) -> u8 {
    let x = v.clamp(0.0, 1.0);
    let encoded = if x <= 0.0031308 {
        12.92 * x
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    };
    (255.0 * encoded).round() as u8
}

pub(crate) fn half(bits: u16) -> f64 {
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
pub(crate) fn to_half(v: f64) -> u16 {
    if v < 2.0_f64.powi(-14) {
        return (v * 16_777_216.0).round_ties_even() as u16;
    }
    let exponent = v.log2().floor() as i32;
    let significand = (v * 2.0_f64.powi(10 - exponent)).round_ties_even() as u16;
    ((exponent + 14) as u16) * 1024 + significand
}

pub(crate) fn rotate<T: Copy + Default>(
    source: Vec<T>,
    width: usize,
    height: usize,
    turns: u8,
) -> Vec<T> {
    if turns == 0 {
        return source;
    }
    let mut result = vec![T::default(); source.len()];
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
    fn gamma_capture_round_trips_the_measured_ramp() {
        let curve = Curve::Gamma(2.2);
        let white = 2.7;
        let table = capture_table(white, curve);
        for byte in [0, 8, 16, 24, 32, 48, 64, 96, 128, 192, 255] {
            let captured = to_half(curve.decode(byte) * white);
            let pixel = [captured, captured, captured, 0x3c00];
            assert_eq!(
                rebuild::rgb(pack_float(&pixel, &table, white_limit(white), curve)),
                [byte; 3]
            );
        }
        assert_eq!(srgb(0.01039), 26);
    }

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

    fn decide(
        late: &Arc<LateFrame>,
        pixels: &[u32],
        desktop: Rect,
        region: Rect,
        displays: &[Rect],
    ) -> FrameDecision {
        match late.prepare(pixels, desktop, displays, &[], || true) {
            Ok(rebuilt) => rebuilt.crop(pixels, region, displays, || true),
            Err(e) => e.into(),
        }
    }

    // Same dark greys on both sides of a window boundary. Only Edge has lifted GDI bytes.
    fn gamma_window_pair(display: Rect) {
        let mid = display.w / 2;
        let edge = Rect::new(0, 0, mid, display.h);
        let explorer = Rect::new(mid, 0, mid, display.h);
        let levels = [8, 16, 24, 32, 48, 64, 96, 128];
        let lifted = [4, 18, 33, 47, 74, 101, 152, 202];
        let ramp = levels.map(|v| {
            let h = to_half((f64::from(v) / 255.0).powf(2.2) * 2.7);
            [h, h, h, 0x3c00]
        });
        let row: Vec<_> = (0..display.w)
            .map(|x| {
                let bytes = if x < mid { &lifted } else { &levels };
                rebuild::pack([bytes[x as usize % 8]; 3])
            })
            .collect();
        let len = area(display).unwrap();
        let frozen = row.repeat(display.h as usize);
        let frame = Arc::new(LateFrame {
            acquired_qpc: None,
            outputs: vec![Output {
                rect: display,
                gdi: frozen.clone(),
                float: Some(Float {
                    rgba: ramp.as_flattened().repeat(len / 8),
                    white: 2.7,
                    curve: Curve::Gamma(2.2),
                }),
            }],
            elapsed_ms: 0,
            pointer_frames: 0,
            unclear_frames: 0,
            sampled_at: std::time::Instant::now(),
        });
        let crop = Rect::new(mid - 8, 0, 16, display.h.min(272));
        let start = std::time::Instant::now();
        let Ok(rebuilt) = frame.prepare(&frozen, display, &[display], &[edge, explorer], || true)
        else {
            panic!("failed to rebuild paired windows")
        };
        let FrameDecision::Exact(exact) = rebuilt.crop(&frozen, crop, &[display], || true) else {
            panic!("lost the GPU correction")
        };
        eprintln!("HDR rebuild and crop: {:?}", start.elapsed());
        assert!(exact.profiles.contains(&(edge, Distortion::HdrPresenting)));
        assert!(exact.profiles.contains(&(explorer, Distortion::Identity)));
        for (i, &pixel) in exact.rgba.as_chunks::<4>().0.iter().enumerate() {
            let v = levels[i % 8];
            assert_eq!(pixel, [v, v, v, 255]);
        }
    }

    #[test]
    fn gamma_crop_corrects_edge_and_preserves_explorer() {
        gamma_window_pair(Rect::new(0, 0, 16, 1));
    }

    #[test]
    #[ignore = "manual timing against the 150 ms reconstruction budget"]
    fn gamma_ultrawide_rebuild() {
        gamma_window_pair(Rect::new(0, 0, 3440, 1440));
    }

    #[test]
    fn equality_is_local_and_preserves_above_white_half_words_and_transparent_gaps() {
        let display = Rect::new(-2, 3, 2, 1);
        let desktop = Rect::new(-2, 3, 3, 1);
        let late = Arc::new(LateFrame {
            acquired_qpc: None,
            outputs: vec![Output {
                rect: display,
                gdi: vec![0, 9],
                float: Some(Float {
                    rgba: vec![0x4400, 0x4200, 0x4000, 0x3c00, 0, 0, 0, 0x3c00],
                    white: 3.0,
                    curve: Curve::Srgb,
                }),
            }],
            elapsed_ms: 0,
            pointer_frames: 0,
            unclear_frames: 0,
            sampled_at: std::time::Instant::now(),
        });
        assert!(
            matches!(decide(&late,&[0,8,42],desktop,desktop,&[display]), FrameDecision::Exact(exact) if exact.counts.uncorrected_tiles == 1)
        );
        assert!(matches!(
            decide(&late, &[0, 8, 42], desktop, desktop, &[desktop]),
            FrameDecision::Incomplete
        ));
        let FrameDecision::Exact(picture) =
            decide(&late, &[0, 9, 42], desktop, desktop, &[display])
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
        let FrameDecision::Exact(picture) = decide(
            &late,
            &[0, 9, 42],
            desktop,
            Rect::new(-1, 3, 1, 1),
            &[display],
        ) else {
            panic!()
        };
        assert!(picture.hdr.is_none());
    }

    #[test]
    fn reference_white_has_one_half_ulp_of_headroom() {
        for nits in [80.0, 120.0, 200.0, 240.0, 244.0, 300.0, 480.0] {
            let white = nits / 80.0;
            let bits = to_half(white);
            assert!(bits <= white_limit(white));
            assert_eq!(bits + 1, white_limit(white));
            assert!(bits + 2 > white_limit(white));
        }
    }

    #[test]
    fn mixed_original_represents_sdr_white_at_the_hdr_reference() {
        let hdr = Rect::new(0, 0, 1, 1);
        let sdr = Rect::new(1, 0, 1, 1);
        let frame = Arc::new(LateFrame {
            acquired_qpc: None,
            outputs: vec![
                Output {
                    rect: hdr,
                    gdi: vec![0],
                    float: Some(Float {
                        rgba: vec![0x4400, 0, 0, 0x3c00],
                        white: 3.05,
                        curve: Curve::Srgb,
                    }),
                },
                Output {
                    rect: sdr,
                    gdi: vec![0xff_ffff],
                    float: None,
                },
            ],
            elapsed_ms: 0,
            pointer_frames: 0,
            unclear_frames: 0,
            sampled_at: std::time::Instant::now(),
        });
        let all = hdr.union(sdr);
        let FrameDecision::Exact(exact) = decide(&frame, &[0, 0xff_ffff], all, all, &[hdr, sdr])
        else {
            panic!()
        };
        assert_eq!(&exact.hdr.unwrap()[4..7], &[to_half(3.05); 3]);
    }

    #[test]
    fn above_white_scaling_keeps_channel_ratios() {
        let table = srgb_table(3.0);
        assert_eq!(
            rebuild::rgb(pack_float(
                &[to_half(6.0), to_half(3.0), to_half(1.0), 0x3c00],
                &table,
                white_limit(3.0),
                Curve::Srgb,
            )),
            [255, srgb(0.5), srgb(1.0 / 6.0)]
        );
    }

    #[test]
    fn hdr_outputs_share_the_first_hdr_reference_white() {
        let left = Rect::new(-1, 0, 1, 1);
        let right = Rect::new(0, 0, 1, 1);
        let all = left.union(right);
        let frame = Arc::new(LateFrame {
            acquired_qpc: None,
            outputs: vec![
                Output {
                    rect: left,
                    gdi: vec![0],
                    float: Some(Float {
                        rgba: vec![to_half(6.0), 0, 0, 0x3c00],
                        white: 3.0,
                        curve: Curve::Srgb,
                    }),
                },
                Output {
                    rect: right,
                    gdi: vec![0],
                    float: Some(Float {
                        rgba: vec![to_half(2.0), to_half(1.0), 0, 0x3c00],
                        white: 2.0,
                        curve: Curve::Srgb,
                    }),
                },
            ],
            elapsed_ms: 0,
            pointer_frames: 0,
            unclear_frames: 0,
            sampled_at: std::time::Instant::now(),
        });
        assert!(matches!(
            frame.prepare(&[0, 0], all, &[left, right], &[], || false),
            Err(PrepareError::Budget)
        ));
        let rebuilt = frame
            .prepare(&[0, 0], all, &[left, right], &[], || true)
            .ok()
            .unwrap();
        assert!(rebuilt.preview(|| false).is_none());
        let images = rebuilt.preview(|| true).unwrap();
        assert_eq!(
            images
                .iter()
                .map(|(r, p)| (*r, p.len()))
                .collect::<Vec<_>>(),
            [(left, 4), (right, 4)]
        );
        let FrameDecision::Exact(result) = rebuilt.crop(&[0, 0], all, &[left, right], || true)
        else {
            panic!()
        };
        assert_eq!(
            &result.hdr.unwrap()[4..8],
            &[to_half(3.0), to_half(1.5), 0, 0x3c00]
        );
    }

    #[test]
    fn one_unavailable_display_does_not_discard_the_other_displays_hdr() {
        let left = Rect::new(-2, 0, 1, 1);
        let right = Rect::new(0, 0, 1, 1);
        let all = left.union(right);
        let pixels = [0, 0xaabbcc, 0x808080];
        let frame = Arc::new(LateFrame {
            acquired_qpc: None,
            outputs: vec![Output {
                rect: left,
                gdi: vec![0],
                float: Some(Float {
                    rgba: vec![to_half(6.0), to_half(3.0), 0, 0x3c00],
                    white: 3.0,
                    curve: Curve::Srgb,
                }),
            }],
            elapsed_ms: 0,
            pointer_frames: 0,
            unclear_frames: 0,
            sampled_at: std::time::Instant::now(),
        });
        let rebuilt = frame
            .prepare(&pixels, all, &[left], &[], || true)
            .ok()
            .unwrap();
        let FrameDecision::Exact(result) =
            Reconstruction::crop_across(&[&rebuilt], all, &pixels, all, &[left, right], || true)
        else {
            panic!()
        };
        assert_eq!(result.missing_displays, 1);
        assert_eq!(
            result.rgba,
            [255, srgb(0.5), 0, 255, 0, 0, 0, 0, 128, 128, 128, 255]
        );
        let middle = to_half(linear(128) * 3.0);
        assert_eq!(
            &result.hdr.unwrap()[8..12],
            &[middle, middle, middle, 0x3c00]
        );
    }

    #[test]
    fn rebuilt_repeat_does_not_include_unselected_display_pixels() {
        let display = Rect::new(0, 0, 3, 1);
        let pixels = [0; 3];
        let frame = Arc::new(LateFrame {
            acquired_qpc: None,
            outputs: vec![Output {
                rect: display,
                gdi: pixels.to_vec(),
                float: Some(Float {
                    rgba: vec![0, 0, 0, 0x3c00, to_half(6.0), 0, 0, 0x3c00, 0, 0, 0, 0x3c00],
                    white: 3.0,
                    curve: Curve::Srgb,
                }),
            }],
            elapsed_ms: 0,
            pointer_frames: 0,
            unclear_frames: 0,
            sampled_at: std::time::Instant::now(),
        });
        let rebuilt = frame
            .prepare(&pixels, display, &[display], &[], || true)
            .ok()
            .unwrap();
        let pieces = [Rect::new(0, 0, 1, 1), Rect::new(2, 0, 1, 1)];
        let FrameDecision::Exact(result) = Reconstruction::crop_pieces(
            &[&rebuilt],
            display,
            &pixels,
            display,
            &[display],
            &pieces,
            || true,
        ) else {
            panic!()
        };
        assert_eq!(result.rgba, [0, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 255]);
        assert_eq!(result.compared, 2);
        assert!(result.hdr.is_none());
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
