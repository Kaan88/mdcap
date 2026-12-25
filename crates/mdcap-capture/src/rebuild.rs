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
    /// Changed tiles taken from the late GPU frame, because GDI's colours there are known to be
    /// off and no table corrects them.
    pub late_tiles: usize,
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
    Late,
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
            TileKind::Late => self.late_tiles += 1,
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
    rebuild_with_curve(
        bounds,
        at_key,
        later,
        gpu,
        windows,
        (white, crate::curve::Curve::Srgb),
        keep_going,
    )
}

pub(crate) fn rebuild_with_curve(
    bounds: Rect,
    at_key: &[u32],
    later: &[u32],
    gpu: &[u32],
    windows: &[Rect],
    (white, curve): (f64, crate::curve::Curve),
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
    // GDI encodes the lifted HDR window with sRGB. Only the destination curve changes.
    let inverse = std::array::from_fn(|i| curve.encode(super::hdr::linear(i as u8) / white));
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
            let (mut corrected, mut kept) = (false, false);
            for i in rows().flatten() {
                let src = rgb(at_key[i]);
                let region = &regions[usize::from(owner[i])];
                rebuilt.rgb[i] = if let Some(table) = &region.mapping {
                    corrected = true;
                    rebuilt.clipped[i] = src.iter().filter(|&&value| value == 255).count() as u8;
                    pack(std::array::from_fn(|c| table[c][usize::from(src[c])]))
                } else if matches!(region.profile, Distortion::Identity | Distortion::Unknown) {
                    // GDI's colours are right here (or nothing says otherwise): the key's pixels.
                    kept = true;
                    at_key[i] & MASK
                } else {
                    // GDI's colours are known to be off and no table corrects them: the key's
                    // pixels would sit as a pale or dark block among GPU tiles (an animation on
                    // an HDR display). The later GPU frame has the right colours.
                    gpu[i] & MASK
                };
            }
            rebuilt.tiles.push(if corrected {
                TileKind::Corrected
            } else if kept {
                TileKind::Uncorrected
            } else {
                TileKind::Late
            });
        }
    }
    Some(rebuilt)
}

/// 64-bit hashes of one display's 64-pixel tiles in a GDI picture, in row order. Two pictures
/// are the same in a tile exactly when its hashes are equal (up to a 64-bit collision), which
/// is the rebuild's own test for an unchanged tile: GDI against GDI, exact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TileHashes {
    display: Rect,
    hashes: Vec<u64>,
}

impl TileHashes {
    /// The tiles compared and how many differ from `other`, or `None` when the two were taken
    /// over different displays.
    pub fn differing(&self, other: &Self) -> Option<(usize, usize)> {
        (self.display == other.display && self.hashes.len() == other.hashes.len()).then(|| {
            let differing = self
                .hashes
                .iter()
                .zip(&other.hashes)
                .filter(|(a, b)| a != b)
                .count();
            (differing, self.hashes.len())
        })
    }
}

/// Hashes the tiles of `display` in the GDI picture `gdi` (XRGB words over `desktop`) with a
/// 64-bit SipHash per display-aligned 64-pixel tile. The unspecified upper byte is ignored.
/// `None` when the picture does not cover the display or its size disagrees.
pub fn tile_hashes(display: Rect, desktop: Rect, gdi: &[u32]) -> Option<TileHashes> {
    use std::hash::{DefaultHasher, Hasher};
    let (width, height) = (display.w as usize, display.h as usize);
    if display.is_empty()
        || desktop.intersect(display) != Some(display)
        || gdi.len() != (desktop.w as usize).checked_mul(desktop.h as usize)?
    {
        return None;
    }
    let columns = width.div_ceil(TILE);
    let left = (display.x - desktop.x) as usize;
    let mut hashes = Vec::with_capacity(columns * height.div_ceil(TILE));
    let mut band: Vec<DefaultHasher> = Vec::new();
    let mut bytes = Vec::with_capacity(TILE * 4);
    for y in 0..height {
        if y % TILE == 0 {
            band = (0..columns).map(|_| DefaultHasher::new()).collect();
        }
        let start = ((display.y - desktop.y) as usize + y) * desktop.w as usize + left;
        for (hasher, words) in band.iter_mut().zip(gdi[start..start + width].chunks(TILE)) {
            bytes.clear();
            bytes.extend(words.iter().flat_map(|word| (word & MASK).to_le_bytes()));
            hasher.write(&bytes);
        }
        if y % TILE == TILE - 1 || y + 1 == height {
            hashes.extend(band.iter().map(Hasher::finish));
        }
    }
    Some(TileHashes { display, hashes })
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

    #[test]
    fn tile_hashes_find_exactly_the_changed_tiles_and_ignore_the_unused_byte() {
        // A display right of the desktop's origin, three tiles wide and two high.
        let desktop = Rect::new(-10, -5, 150, 75);
        let display = Rect::new(-2, -1, 130, 70);
        let gdi: Vec<u32> = (0..desktop.w * desktop.h)
            .map(|i| pack([(i % 251) as u8, (i % 13) as u8 * 19, 200]))
            .collect();
        let at = |x: usize, y: usize| (y + 4) * desktop.w as usize + x + 8;
        let before = tile_hashes(display, desktop, &gdi).unwrap();
        assert_eq!(before.differing(&before), Some((0, 6)));
        // GDI leaves the top byte unspecified: it must not count as a change.
        let mut top = gdi.clone();
        top.iter_mut().for_each(|word| *word |= 0xff00_0000);
        assert_eq!(
            tile_hashes(display, desktop, &top)
                .unwrap()
                .differing(&before),
            Some((0, 6))
        );
        // One level in one pixel of the last tile is a change: no tolerance.
        let mut one = gdi.clone();
        one[at(129, 69)] ^= 1;
        assert_eq!(
            tile_hashes(display, desktop, &one)
                .unwrap()
                .differing(&before),
            Some((1, 6))
        );
        // A clock-sized patch straddling four tiles.
        let mut patch = gdi.clone();
        for y in 60..66 {
            for x in 60..70 {
                patch[at(x, y)] = pack([255, 255, 255]);
            }
        }
        assert_eq!(
            tile_hashes(display, desktop, &patch)
                .unwrap()
                .differing(&before),
            Some((4, 6))
        );
        // A change outside the display is not this display's.
        let mut outside = gdi.clone();
        outside[0] ^= 0xff;
        assert_eq!(
            tile_hashes(display, desktop, &outside)
                .unwrap()
                .differing(&before),
            Some((0, 6))
        );
        // Hashes of another display never compare equal.
        let other = tile_hashes(Rect::new(-10, -5, 130, 70), desktop, &gdi).unwrap();
        assert_eq!(other.differing(&before), None);
    }

    #[test]
    fn tile_hashes_need_a_gdi_picture_that_covers_the_display() {
        let desktop = Rect::new(0, 0, 4, 2);
        let gdi = vec![0; 8];
        assert!(tile_hashes(Rect::new(0, 0, 4, 2), desktop, &gdi).is_some());
        assert!(tile_hashes(Rect::new(1, 0, 4, 2), desktop, &gdi).is_none());
        assert!(tile_hashes(Rect::new(0, 0, 4, 2), desktop, &gdi[1..]).is_none());
        assert!(tile_hashes(Rect::new(0, 0, 0, 2), desktop, &gdi).is_none());
    }

    #[test]
    fn recognizes_the_measured_gamma_22_edge_ramp() {
        let gdi = [4, 18, 33, 47, 74, 101, 152, 202].map(grey);
        let gpu = [8, 16, 24, 32, 48, 64, 96, 128].map(grey);
        let bounds = Rect::new(0, 0, gdi.len() as i32, 1);
        let result = rebuild_with_curve(
            bounds,
            &gdi,
            &gdi,
            &gpu,
            &[bounds],
            (2.7, crate::curve::Curve::Gamma(2.2)),
            || true,
        )
        .unwrap();
        assert_eq!(result.profiles[0], Distortion::HdrPresenting);
        assert_eq!(result.rgb, gpu);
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
            // No table: the changed tile takes the GPU frame rather than GDI's wrong colours.
            assert_eq!(rebuilt.rgb, gpu);
            assert_eq!(rebuilt.counts().late_tiles, 1);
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

    /// Owner's report, 2026-12-15: on an HDR display GDI sees Edge 40 to 55 levels too bright,
    /// the window's table is rejected, and an animated 2x2-tile patch came out as a pale box.
    #[test]
    fn an_animated_patch_in_a_rejected_window_takes_the_gpu_frame_and_leaves_no_box() {
        let r = Rect::new(0, 0, 192, 64);
        let n = 192 * 64;
        // Unchanged everywhere, GDI lifted; two GDI values disagree about their GPU value,
        // so the window's table is rejected.
        let mut gpu: Vec<u32> = (0..n).map(|i| grey(40 + (i % 7) as u8 * 10)).collect();
        let mut a: Vec<u32> = gpu.iter().map(|&p| lift(rgb(p)[0])).collect();
        gpu[1] = grey(rgb(gpu[1])[0] + 9);
        let mut b = a.clone();
        // The animation: the middle tile changed between the key and the later GDI copy.
        for y in 0..64 {
            for x in 64..128 {
                a[y * 192 + x] = grey(250);
                b[y * 192 + x] = grey(30);
            }
        }
        let rebuilt = rebuild(r, &a, &b, &gpu, &[r], 3.0, || true).unwrap();
        assert_eq!(rebuilt.profiles[0], Distortion::Rejected);
        assert_eq!(rebuilt.rgb, gpu);
        assert_eq!(
            rebuilt.counts(),
            Counts {
                gpu_tiles: 2,
                late_tiles: 1,
                ..Counts::default()
            }
        );
    }
}
