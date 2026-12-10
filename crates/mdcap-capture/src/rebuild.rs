//! Bounded, window-local calibration and key-time tiles.

use mdcap_model::geom::Rect;

const MASK: u32 = 0xff_ffff;
const TILE: usize = 64;
const TOLERANCE: u8 = 2;

/// Counts of tiles in the rebuilt picture and retained saturated channels.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    /// Entire tiles taken from the late GPU frame.
    pub gpu_tiles: usize,
    /// Key-time tiles with at least one calibrated region.
    pub corrected_tiles: usize,
    /// Key-time tiles without a calibrated region.
    pub uncorrected_tiles: usize,
    /// Saturated GDI channels retained at 255 in calibrated regions.
    pub clipped_kept: usize,
}

/// Confidence in a region’s GDI transfer table.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Distortion {
    /// Too little evidence.
    #[default]
    Unknown,
    /// Unchanged channels already agree with the GPU.
    Identity,
    /// Several unclipped, informative levels support HDR scaling.
    HdrPresenting,
    /// A monotone mapping exists but lacks evidence for the HDR transfer.
    Other,
    /// Inconsistent or nonmonotone samples.
    Rejected,
}

/// Region-aligned sRGB pixels, tiles and evidence for one output.
pub struct Rebuilt {
    /// Packed top-down sRGB (0x00RRGGBB).
    pub rgb: Vec<u32>,
    pub(crate) tiles: Vec<TileKind>,
    pub(crate) clipped: Vec<u8>,
    pub(crate) stride: usize,
    /// Window profiles in Z order, then the desktop background.
    pub profiles: Vec<Distortion>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TileKind {
    Gpu,
    Corrected,
    Uncorrected,
}

impl Rebuilt {
    /// Counts this rebuild’s complete tiles and saturated channels.
    pub fn counts(&self) -> Counts {
        let mut counts = Counts {
            clipped_kept: self.clipped.iter().map(|&n| usize::from(n)).sum(),
            ..Counts::default()
        };
        for tile in &self.tiles {
            counts.tile(*tile);
        }
        counts
    }

    pub(crate) fn tile(&self, i: usize) -> usize {
        i / self.stride / TILE * self.stride.div_ceil(TILE) + i % self.stride / TILE
    }
}

impl Counts {
    pub(crate) fn tile(&mut self, kind: TileKind) {
        match kind {
            TileKind::Gpu => self.gpu_tiles += 1,
            TileKind::Corrected => self.corrected_tiles += 1,
            TileKind::Uncorrected => self.uncorrected_tiles += 1,
        }
    }
}

#[derive(Clone, Copy)]
struct Sample {
    low: u8,
    high: u8,
    count: u32,
    sum: u64,
}
impl Default for Sample {
    fn default() -> Self {
        Self {
            low: 255,
            high: 0,
            count: 0,
            sum: 0,
        }
    }
}

struct Evidence {
    channels: [[Sample; 256]; 3],
}
impl Default for Evidence {
    fn default() -> Self {
        Self {
            channels: [[Sample::default(); 256]; 3],
        }
    }
}

impl Evidence {
    fn observe(&mut self, gdi: u32, gpu: u32) {
        for ((channel, input), output) in self.channels.iter_mut().zip(rgb(gdi)).zip(rgb(gpu)) {
            if input == 255 {
                continue;
            }
            let sample = &mut channel[usize::from(input)];
            sample.low = sample.low.min(output);
            sample.high = sample.high.max(output);
            sample.sum += u64::from(output);
            sample.count += 1;
        }
    }

    fn table(self, inverse: &[u8; 256]) -> Region {
        let mut tables = [[0; 256]; 3];
        let mut tails = [(0, 0); 3];
        let mut distinct = [false; 256];
        let (mut levels, mut identity_votes, mut hdr_votes, mut identity_error, mut hdr_error) =
            (0, 0, 0, 0, 0);
        for ((channel, table), tail) in self.channels.iter().zip(&mut tables).zip(&mut tails) {
            let mut previous = (0usize, 0u8);
            for (input, sample) in channel.iter().enumerate() {
                if sample.count == 0 {
                    continue;
                }
                let count = u64::from(sample.count);
                let value = ((sample.sum + count / 2) / count) as u8;
                if sample.high - sample.low > TOLERANCE
                    || previous.1.saturating_sub(value) > TOLERANCE
                {
                    return Region {
                        profile: Distortion::Rejected,
                        mapping: None,
                    };
                }
                let identity = value.abs_diff(input as u8);
                let hdr = value.abs_diff(inverse[input]);
                if input >= 8 && inverse[input].abs_diff(input as u8) >= 8 {
                    levels += 1;
                    distinct[input] = true;
                    identity_votes += usize::from(identity <= TOLERANCE);
                    hdr_votes += usize::from(hdr <= TOLERANCE);
                    identity_error += usize::from(identity);
                    hdr_error += usize::from(hdr);
                }
                let corrected = value.max(previous.1);
                interpolate(table, previous, (input, corrected));
                previous = (input, corrected);
            }
            *tail = previous;
        }
        let profile = if distinct.iter().filter(|&&seen| seen).take(2).count() == 2
            && hdr_votes * 10 >= levels * 9
            && hdr_error * 3 < identity_error
        {
            Distortion::HdrPresenting
        } else if levels != 0 && identity_votes * 10 >= levels * 9 {
            Distortion::Identity
        } else if levels == 0 {
            Distortion::Unknown
        } else {
            Distortion::Other
        };
        for (table, tail) in tables.iter_mut().zip(tails) {
            let end = if profile == Distortion::HdrPresenting {
                inverse[255].max(tail.1)
            } else {
                255
            };
            interpolate(table, tail, (255, end));
            table[255] = 255;
        }
        // Sparse neutral or blended evidence cannot safely move an unseen hover colour.
        let mapping = (profile == Distortion::HdrPresenting
            || (profile == Distortion::Other
                && levels >= 6
                && identity_error > levels * usize::from(TOLERANCE)))
        .then_some(tables);
        Region { profile, mapping }
    }
}

fn interpolate(table: &mut [u8; 256], (start, a): (usize, u8), (end, b): (usize, u8)) {
    let width = end - start;
    if width == 0 {
        table[end] = b;
        return;
    }
    for (i, channel) in table[start..=end].iter_mut().enumerate() {
        *channel = a + ((usize::from(b - a) * i + width / 2) / width) as u8;
    }
}

struct Region {
    profile: Distortion,
    mapping: Option<[[u8; 256]; 3]>,
}

/// Rebuilds the image. The caller supplies a checkpoint that returns false to stop work.
/// Window rectangles are topmost first, and both GDI samples use packed XRGB.
pub fn rebuild(
    bounds: Rect,
    at_key: &[u32],
    later: &[u32],
    gpu: &[u32],
    windows: &[Rect],
    white: f64,
    keep_going: impl Fn() -> bool,
) -> Option<Rebuilt> {
    if bounds.is_empty() || !white.is_finite() || white <= 0.0 || !keep_going() {
        return None;
    }
    let stride = bounds.w as usize;
    let height = bounds.h as usize;
    let length = stride.checked_mul(height)?;
    if [at_key.len(), later.len(), gpu.len()] != [length; 3] {
        return None;
    }
    let background = u16::try_from(windows.len()).ok()?;
    let mut owner = vec![background; length];
    // The successor array skips already assigned pixels, so even overlapping windows
    // do not repeatedly walk covered spans. The final pixel of each row leads to a sentinel.
    let width = stride + 1;
    let count = u32::try_from(height.checked_mul(width)?).ok()?;
    let mut successors: Vec<_> = (0..count).collect();
    for (id, window) in windows.iter().enumerate() {
        if !keep_going() {
            return None;
        }
        let Some(r) = bounds.intersect(*window) else {
            continue;
        };
        let left = (r.x - bounds.x) as usize;
        let right = left + r.w as usize;
        for y in (r.y - bounds.y) as usize..(r.bottom() - bounds.y) as usize {
            let row = y * width;
            let mut i = next(&mut successors, row + left);
            while i < row + right {
                owner[y * stride + i - row] = id as u16;
                let successor = next(&mut successors, i + 1);
                successors[i] = successor as u32;
                i = successor;
            }
        }
    }
    drop(successors);
    let mut evidence: Vec<_> = (0..=windows.len()).map(|_| Evidence::default()).collect();
    for (i, ((&a, &b), &c)) in at_key.iter().zip(later).zip(gpu).enumerate() {
        if i % 8192 == 0 && !keep_going() {
            return None;
        }
        if (a ^ b) & MASK == 0 {
            evidence[usize::from(owner[i])].observe(a, c);
        }
    }
    let inverse = std::array::from_fn(|i| super::hdr::srgb(super::hdr::linear(i as u8) / white));
    let regions: Vec<_> = evidence.into_iter().map(|e| e.table(&inverse)).collect();
    let profiles = regions.iter().map(|region| region.profile).collect();
    let mut rebuilt = Rebuilt {
        rgb: vec![0; length],
        clipped: vec![0; length],
        stride,
        profiles,
        tiles: Vec::with_capacity(height.div_ceil(TILE) * stride.div_ceil(TILE)),
    };
    for y in (0..height).step_by(TILE) {
        for x in (0..stride).step_by(TILE) {
            if !keep_going() {
                return None;
            }
            let bottom = (y + TILE).min(height);
            let right = (x + TILE).min(stride);
            let rows = || (y..bottom).map(|y| y * stride + x..y * stride + right);
            let use_gpu = rows().all(|range| {
                range.into_iter().all(|i| {
                    (at_key[i] ^ later[i]) & MASK == 0
                        && (regions[usize::from(owner[i])].profile != Distortion::HdrPresenting
                            || rgb(at_key[i])
                                .into_iter()
                                .zip(rgb(gpu[i]))
                                .all(|(key, converted)| key != 255 || converted >= inverse[255]))
                })
            });
            if use_gpu {
                for range in rows() {
                    rebuilt.rgb[range.clone()].copy_from_slice(&gpu[range]);
                }
                rebuilt.tiles.push(TileKind::Gpu);
                continue;
            }
            let mut corrected = false;
            for i in rows().flatten() {
                let src = rgb(at_key[i]);
                rebuilt.rgb[i] = if let Some(table) = &regions[usize::from(owner[i])].mapping {
                    corrected = true;
                    rebuilt.clipped[i] = src.iter().filter(|&&value| value == 255).count() as u8;
                    pack(std::array::from_fn(|c| table[c][usize::from(src[c])]))
                } else {
                    at_key[i] & MASK
                };
            }
            rebuilt.tiles.push(if corrected {
                TileKind::Corrected
            } else {
                TileKind::Uncorrected
            });
        }
    }
    Some(rebuilt)
}

/// How a converted held image compares with the key-time GDI copy, tile by tile.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TileCheck {
    /// Display-aligned tiles compared.
    pub tiles: usize,
    /// Tiles with a pixel further than the rebuild's tolerance from the GDI copy.
    pub differing: usize,
    /// The largest channel difference seen, in levels.
    pub worst: u8,
}

impl TileCheck {
    /// Whether every tile agrees with the GDI copy.
    pub fn matches(&self) -> bool {
        self.differing == 0
    }
}

/// Compares `bgra` (top-down BGRA over `display`, converted from FP16 as the rebuild converts
/// the GPU frame) with the GDI copy `gdi` (XRGB over `desktop`), in the rebuild's
/// display-aligned 64-pixel tiles. A tile differs when any channel of any pixel is more than
/// the rebuild's tolerance from the GDI copy: the rebuild takes a GPU tile only when the whole
/// tile is unchanged, and this asks the same of an image that was not taken at the key. `None`
/// when the sizes disagree or the GDI copy does not cover the display.
pub fn compare_tiles(display: Rect, bgra: &[u8], desktop: Rect, gdi: &[u32]) -> Option<TileCheck> {
    let (width, height) = (display.w as usize, display.h as usize);
    if display.is_empty()
        || desktop.intersect(display) != Some(display)
        || bgra.len() != width.checked_mul(height)?.checked_mul(4)?
        || gdi.len() != (desktop.w as usize).checked_mul(desktop.h as usize)?
    {
        return None;
    }
    let columns = width.div_ceil(TILE);
    let mut differs = vec![false; columns * height.div_ceil(TILE)];
    let mut worst = 0;
    let left = (display.x - desktop.x) as usize;
    for y in 0..height {
        let start = ((display.y - desktop.y) as usize + y) * desktop.w as usize + left;
        let image = bgra[y * width * 4..(y + 1) * width * 4].as_chunks::<4>().0;
        for (x, (&key, pixel)) in gdi[start..start + width].iter().zip(image).enumerate() {
            let held = rgb(u32::from_le_bytes(*pixel));
            let difference = rgb(key)
                .into_iter()
                .zip(held)
                .map(|(a, b)| a.abs_diff(b))
                .max()
                .unwrap_or_default();
            worst = worst.max(difference);
            if difference > TOLERANCE {
                differs[y / TILE * columns + x / TILE] = true;
            }
        }
    }
    Some(TileCheck {
        tiles: differs.len(),
        differing: differs.iter().filter(|&&differs| differs).count(),
        worst,
    })
}

fn next(successors: &mut [u32], mut i: usize) -> usize {
    while i != successors[i] as usize {
        let p = successors[i] as usize;
        successors[i] = successors[p];
        i = p;
    }
    i
}

pub(crate) fn rgb(word: u32) -> [u8; 3] {
    let [b, g, r, _] = word.to_le_bytes();
    [r, g, b]
}
pub(crate) fn pack([r, g, b]: [u8; 3]) -> u32 {
    u32::from_le_bytes([b, g, r, 0])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hdr::{linear, srgb};

    fn grey(v: u8) -> u32 {
        pack([v; 3])
    }
    fn lift(v: u8) -> u32 {
        grey(srgb(linear(v) * 3.0))
    }

    /// The BGRA bytes of packed pixels, as a converted held frame carries them.
    fn bgra(words: &[u32]) -> Vec<u8> {
        words
            .iter()
            .flat_map(|word| (word | 0xff00_0000).to_le_bytes())
            .collect()
    }

    #[test]
    fn a_held_image_matches_the_gdi_copy_only_within_the_rebuild_tolerance_in_every_tile() {
        // A display right of the desktop's origin, three tiles wide and two high.
        let desktop = Rect::new(-10, -5, 150, 75);
        let display = Rect::new(-10 + 8, -5 + 4, 130, 70);
        let gdi: Vec<u32> = (0..desktop.w * desktop.h)
            .map(|i| pack([(i % 251) as u8, (i % 13) as u8 * 19, 200]))
            .collect();
        let held = |change: &dyn Fn(usize, usize, [u8; 3]) -> [u8; 3]| {
            let mut words = Vec::new();
            for y in 0..display.h as usize {
                for x in 0..display.w as usize {
                    let i = (y + 4) * desktop.w as usize + x + 8;
                    words.push(pack(change(x, y, rgb(gdi[i]))));
                }
            }
            bgra(&words)
        };
        let same = compare_tiles(display, &held(&|_, _, c| c), desktop, &gdi).unwrap();
        assert_eq!(
            same,
            TileCheck {
                tiles: 6,
                differing: 0,
                worst: 0
            }
        );
        assert!(same.matches());
        // Off by the rebuild's tolerance everywhere: still the same picture.
        let near = held(&|_, _, [r, g, b]| [r.saturating_add(TOLERANCE), g, b.saturating_sub(2)]);
        assert!(
            compare_tiles(display, &near, desktop, &gdi)
                .unwrap()
                .matches()
        );
        // One pixel one level past the tolerance in the last tile.
        let changed = held(&|x, y, [r, g, b]| {
            if (x, y) == (129, 69) {
                [r, g, b - TOLERANCE - 1]
            } else {
                [r, g, b]
            }
        });
        let check = compare_tiles(display, &changed, desktop, &gdi).unwrap();
        assert_eq!((check.differing, check.worst), (1, TOLERANCE + 1));
        assert!(!check.matches());
        // A changed clock-sized patch straddling tiles marks each tile it touches.
        let patch = held(&|x, y, c| {
            if (60..70).contains(&x) && (60..66).contains(&y) {
                [255 - c[0], c[1], c[2]]
            } else {
                c
            }
        });
        assert_eq!(
            compare_tiles(display, &patch, desktop, &gdi)
                .unwrap()
                .differing,
            4
        );
    }

    #[test]
    fn a_held_image_the_gdi_copy_does_not_cover_cannot_be_checked() {
        let desktop = Rect::new(0, 0, 4, 2);
        let gdi = vec![0; 8];
        let image = vec![0; 4 * 4 * 2];
        assert!(compare_tiles(Rect::new(0, 0, 4, 2), &image, desktop, &gdi).is_some());
        assert!(compare_tiles(Rect::new(1, 0, 4, 2), &image, desktop, &gdi).is_none());
        assert!(compare_tiles(Rect::new(0, 0, 4, 2), &image[4..], desktop, &gdi).is_none());
        assert!(compare_tiles(Rect::new(0, 0, 4, 2), &image, desktop, &gdi[1..]).is_none());
        assert!(compare_tiles(Rect::new(0, 0, 0, 2), &[], desktop, &gdi).is_none());
    }

    #[test]
    fn hdr_scroll_rebuilds_whole_tile_and_interpolates_unseen_colours() {
        let r = Rect::new(-64, 0, 128, 1);
        let mut a = vec![lift(50); 128];
        let mut b = a.clone();
        let mut gpu = vec![grey(50); 128];
        for i in 64..128 {
            let v = if i % 2 == 0 { 50 } else { 100 };
            a[i] = lift(v);
            b[i] = lift(v);
            gpu[i] = grey(v);
        }
        a[..64].fill(lift(75));
        let rebuilt = rebuild(r, &a, &b, &gpu, &[r], 3.0, || true).unwrap();
        assert!(
            rebuilt.rgb[..64]
                .iter()
                .all(|&v| rgb(v)[0].abs_diff(75) <= 1)
        );
        assert_eq!(
            rebuilt.counts(),
            Counts {
                gpu_tiles: 1,
                corrected_tiles: 1,
                ..Counts::default()
            }
        );
    }

    #[test]
    fn video_region_without_samples_keeps_all_pixels_at_key() {
        let r = Rect::new(0, 0, 64, 2);
        let a = (0..128).map(|i| grey(i as u8)).collect::<Vec<_>>();
        let b = vec![grey(204); 128];
        let gpu = vec![grey(61); 128];
        let rebuilt = rebuild(r, &a, &b, &gpu, &[r], 3.0, || true).unwrap();
        assert_eq!(rebuilt.rgb, a);
        assert_eq!(rebuilt.counts().uncorrected_tiles, 1);
    }

    #[test]
    fn neighbour_window_does_not_borrow_hdr_table() {
        let r = Rect::new(0, 0, 128, 1);
        let windows = [Rect::new(0, 0, 64, 1), Rect::new(64, 0, 64, 1)];
        let (mut a, mut b, mut gpu) = (
            vec![grey(25); 128],
            vec![grey(25); 128],
            vec![grey(25); 128],
        );
        a[2] = lift(75);
        for i in 64..128 {
            let v = if i % 2 == 0 { 50 } else { 100 };
            a[i] = lift(v);
            b[i] = lift(v);
            gpu[i] = grey(v);
        }
        let rebuilt = rebuild(r, &a, &b, &gpu, &windows, 3.0, || true).unwrap();
        assert_eq!(rebuilt.rgb[2], lift(75));
        assert_eq!(
            &rebuilt.profiles[..2],
            &[Distortion::Identity, Distortion::HdrPresenting]
        );
    }

    #[test]
    fn white_black_and_one_near_white_sample_do_not_classify_hdr() {
        let r = Rect::new(0, 0, 128, 1);
        let mut a = vec![grey(255); 128];
        a[64..].fill(0);
        let mut b = a.clone();
        let mut gpu = a.clone();
        a[10] = grey(130);
        a[64] = grey(255);
        a[20] = grey(252);
        b[20] = grey(252);
        gpu[20] = grey(250);
        let result = rebuild(r, &a, &b, &gpu, &[r], 3.0, || true).unwrap();
        assert_eq!(result.rgb, a);
        assert_eq!(result.counts().uncorrected_tiles, 2);
        assert_eq!(result.profiles[0], Distortion::Identity);
    }

    #[test]
    fn still_hdr_page_keeps_white_antialiasing_and_link_blue() {
        let r = Rect::new(0, 0, 64, 1);
        for white in [3.0, 244.0 / 80.0] {
            let mut gpu = vec![grey(255); 64];
            gpu[..4].copy_from_slice(&[grey(224), pack([0, 102, 204]), grey(51), grey(85)]);
            let a: Vec<_> = gpu
                .iter()
                .map(|&pixel| {
                    pack(
                        rgb(pixel)
                            .map(|c| super::super::hdr::srgb(super::super::hdr::linear(c) * white)),
                    )
                })
                .collect();
            assert_eq!(rgb(a[0]), [255; 3]);
            assert_eq!(rgb(a[1])[2], 255);
            let result = rebuild(r, &a, &a, &gpu, &[r], white, || true).unwrap();
            assert_eq!(result.profiles[0], Distortion::HdrPresenting);
            assert_eq!(result.rgb, gpu);
            assert_eq!(result.counts().gpu_tiles, 1);
        }
    }

    #[test]
    fn hdr_tail_interpolates_to_clipping_threshold() {
        let r = Rect::new(0, 0, 4, 1);
        let a = [grey(89), grey(200), grey(240), grey(255)];
        let b = [grey(89), grey(200), 0, grey(255)];
        let gpu = [grey(51), grey(122), 0, grey(224)];
        let result = rebuild(r, &a, &b, &gpu, &[r], 3.0, || true).unwrap();
        assert_eq!(result.profiles[0], Distortion::HdrPresenting);
        assert_eq!(result.rgb, [grey(51), grey(122), grey(147), grey(255)]);
    }

    #[test]
    fn clipping_can_hide_movement_in_an_otherwise_unchanged_hdr_tile() {
        let r = Rect::new(0, 0, 64, 1);
        let mut a = vec![lift(50); 64];
        let mut gpu = vec![grey(50); 64];
        a[0] = lift(100);
        gpu[0] = grey(100);
        a[1] = grey(255);
        gpu[1] = grey(150);
        let result = rebuild(r, &a, &a, &gpu, &[r], 3.0, || true).unwrap();
        assert_eq!(result.rgb[1], grey(255));
        assert_eq!(
            result.counts(),
            Counts {
                corrected_tiles: 1,
                clipped_kept: 3,
                ..Counts::default()
            }
        );
    }

    #[test]
    fn conflicting_and_nonmonotone_tables_are_rejected_and_work_is_cancellable() {
        let r = Rect::new(0, 0, 5, 1);
        let a = [grey(100), grey(100), grey(125), grey(130), grey(77)];
        let b = [grey(100), grey(100), grey(125), grey(130), grey(101)];
        for gpu in [
            [grey(50), grey(80), grey(90), grey(95), 0],
            [grey(50), grey(50), grey(90), grey(71), 0],
        ] {
            let rebuilt = rebuild(r, &a, &b, &gpu, &[r], 3.0, || true).unwrap();
            assert_eq!(rebuilt.profiles[0], Distortion::Rejected);
            assert_eq!(rebuilt.rgb, a);
        }
        let calls = std::cell::Cell::new(0);
        assert!(
            rebuild(r, &a, &b, &b, &[r], 3.0, || {
                calls.set(calls.get() + 1);
                calls.get() < 3
            })
            .is_none()
        );
    }
}
