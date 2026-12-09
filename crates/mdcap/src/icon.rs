//! The tray icon, drawn in code: a camera, with an amber mark when something needs attention.
//!
//! [`camera`] draws the picture at any size into straight-alpha BGRA pixels, top row first,
//! sampling each pixel 4 x 4 times so the edges are smooth. [`resource`] packs those pixels in
//! the layout of an icon resource (a `BITMAPINFOHEADER`, the colour rows bottom first, then the
//! one-bit mask), which `CreateIconFromResourceEx` in `user32.dll` turns into an icon handle. That
//! keeps the resident free of GDI calls and of any icon file or resource compiler.
//! [`size_for_dpi`] picks 16, 20, 24 or 32 pixels for the system's DPI, the sizes the tray uses.
//!
//! Deliberately not here: making the handle, and the look of the toolkit's icons (the resident
//! does not load the toolkit).

/// The tray's icon size for a DPI: 16 at 100 %, 20 at 125 %, 24 at 150 %, 32 from 200 %.
///
/// Between those steps the smaller size is taken, as Windows does for the small icon metric. A
/// DPI of zero is taken as 96.
pub fn size_for_dpi(dpi: u32) -> u32 {
    let dpi = if dpi == 0 { 96 } else { dpi };
    match dpi {
        0..=119 => 16,
        120..=143 => 20,
        144..=191 => 24,
        _ => 32,
    }
}

/// Whether the tray icon must be drawn again when the window's DPI goes from `old` to `new`:
/// only when the size for the two differs.
pub fn redraw_needed(old: u32, new: u32) -> bool {
    size_for_dpi(old) != size_for_dpi(new)
}

/// The light grey of the camera's body: readable on the dark and the light taskbar.
const BODY: [u8; 3] = [0xE8, 0xE8, 0xE8];
/// The dark outline and the lens.
const INK: [u8; 3] = [0x20, 0x20, 0x20];
/// The warning mark (amber).
const AMBER: [u8; 3] = [0xFF, 0xB9, 0x00];

/// The camera at `size` x `size` pixels, as BGRA bytes with straight alpha, top row first.
///
/// With `warning`, an amber dot with a dark ring covers the lower right corner. A size of zero
/// gives no bytes; sizes above 256 are drawn at 256.
pub fn camera(size: u32, warning: bool) -> Vec<u8> {
    let size = size.min(256) as usize;
    let mut out = vec![0u8; size * size * 4];
    if size == 0 {
        return out;
    }
    let n = 4usize;
    for y in 0..size {
        for x in 0..size {
            let mut sum = [0u32; 3];
            let mut alpha = 0u32;
            for sy in 0..n {
                for sx in 0..n {
                    let u = (x as f32 + (sx as f32 + 0.5) / n as f32) / size as f32;
                    let v = (y as f32 + (sy as f32 + 0.5) / n as f32) / size as f32;
                    if let Some(rgb) = sample(u, v, warning) {
                        for (s, c) in sum.iter_mut().zip(rgb) {
                            *s += u32::from(c);
                        }
                        alpha += 1;
                    }
                }
            }
            let at = (y * size + x) * 4;
            // Straight alpha: the colour is the mean of the covered samples.
            if let Some(mean) = sum
                .map(|s| s.checked_div(alpha))
                .into_iter()
                .collect::<Option<Vec<u32>>>()
            {
                out[at] = mean[2] as u8;
                out[at + 1] = mean[1] as u8;
                out[at + 2] = mean[0] as u8;
                out[at + 3] = (alpha * 255 / (n * n) as u32) as u8;
            }
        }
    }
    out
}

/// The recording camera: the same shape with a red body.
pub fn recording(size: u32) -> Vec<u8> {
    let mut pixels = camera(size, false);
    for pixel in pixels.as_chunks_mut::<4>().0 {
        if pixel[0] > 150 && pixel[1] > 150 && pixel[2] > 150 {
            pixel[0] = 0x32;
            pixel[1] = 0x32;
            pixel[2] = 0xe5;
        }
    }
    pixels
}

/// The colour at a point of the unit square, or `None` where the icon is transparent.
fn sample(u: f32, v: f32, warning: bool) -> Option<[u8; 3]> {
    if warning {
        let d = ((u - 0.76).powi(2) + (v - 0.76).powi(2)).sqrt();
        if d < 0.17 {
            return Some(AMBER);
        }
        if d < 0.24 {
            return Some(INK);
        }
    }
    // The lens: a dark ring inside the body.
    let lens = ((u - 0.5).powi(2) + (v - 0.57).powi(2)).sqrt();
    let body = inside_rounded(u, v, 0.06, 0.30, 0.94, 0.86, 0.09);
    let hump = inside_rounded(u, v, 0.32, 0.17, 0.68, 0.34, 0.04);
    if body || hump {
        let edge = !inside_rounded(u, v, 0.11, 0.35, 0.89, 0.81, 0.06)
            && !(hump && !body && inside_rounded(u, v, 0.37, 0.22, 0.63, 0.34, 0.02));
        if edge || (0.12..0.19).contains(&lens) {
            return Some(INK);
        }
        return Some(BODY);
    }
    None
}

/// Whether `(u, v)` is inside the rectangle from `(x0, y0)` to `(x1, y1)` with corners of
/// radius `r`.
fn inside_rounded(u: f32, v: f32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> bool {
    if u < x0 || u > x1 || v < y0 || v > y1 {
        return false;
    }
    let cx = u.clamp(x0 + r, x1 - r);
    let cy = v.clamp(y0 + r, y1 - r);
    (u - cx).powi(2) + (v - cy).powi(2) <= r * r
}

/// The bytes of an icon resource for `size` x `size` BGRA pixels given top row first, in the
/// layout `CreateIconFromResourceEx` reads: a 40-byte `BITMAPINFOHEADER` with twice the height
/// (colour plus mask), the 32-bit rows bottom first, then a one-bit mask of zeros (the alpha
/// channel decides), each mask row padded to four bytes.
///
/// `None` when `pixels` is not `size * size * 4` bytes long or the size is zero.
pub fn resource(size: u32, pixels: &[u8]) -> Option<Vec<u8>> {
    let s = size as usize;
    if s == 0 || pixels.len() != s * s * 4 {
        return None;
    }
    let mask_row = s.div_ceil(32) * 4;
    let mut out = Vec::with_capacity(40 + pixels.len() + mask_row * s);
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(size as i32).to_le_bytes());
    out.extend_from_slice(&((size * 2) as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&((pixels.len() + mask_row * s) as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 16]); // resolution and palette counts
    for row in (0..s).rev() {
        out.extend_from_slice(&pixels[row * s * 4..(row + 1) * s * 4]);
    }
    out.resize(out.len() + mask_row * s, 0);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha(p: &[u8], size: usize, x: usize, y: usize) -> u8 {
        p[(y * size + x) * 4 + 3]
    }

    #[test]
    fn sizes_follow_the_dpi_steps() {
        assert_eq!(size_for_dpi(0), 16);
        assert_eq!(size_for_dpi(96), 16);
        assert_eq!(size_for_dpi(120), 20);
        assert_eq!(size_for_dpi(144), 24);
        assert_eq!(size_for_dpi(168), 24);
        assert_eq!(size_for_dpi(192), 32);
        assert_eq!(size_for_dpi(u32::MAX), 32);
    }

    #[test]
    fn a_dpi_change_redraws_only_when_the_size_changes() {
        assert!(!redraw_needed(96, 110));
        assert!(redraw_needed(96, 120));
        assert!(redraw_needed(192, 144));
        assert!(!redraw_needed(0, 96));
    }

    #[test]
    fn the_camera_has_transparent_corners_and_an_opaque_body_at_every_size() {
        for size in [16usize, 20, 24, 32] {
            let p = camera(size as u32, false);
            assert_eq!(p.len(), size * size * 4);
            assert_eq!(alpha(&p, size, 0, 0), 0);
            assert_eq!(alpha(&p, size, size - 1, size - 1), 0);
            assert_eq!(alpha(&p, size, size - 1, 0), 0);
            // The body, between the lens and the left edge, is solid.
            assert_eq!(alpha(&p, size, size / 4, size / 2), 255, "size {size}");
        }
        assert!(camera(0, false).is_empty());
        assert_eq!(camera(1000, true).len(), 256 * 256 * 4);
    }

    #[test]
    fn recording_camera_has_a_red_body_at_tray_sizes() {
        for size in [16, 20, 24, 32] {
            let pixels = recording(size);
            let red = pixels
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[2] > 180 && p[0] < 90 && p[1] < 90 && p[3] > 0)
                .count();
            assert!(red > 0, "size {size}");
            assert_eq!(pixels[3], 0);
        }
    }

    #[test]
    fn the_warning_changes_only_the_lower_right_corner() {
        let size = 32;
        let plain = camera(size as u32, false);
        let warn = camera(size as u32, true);
        let mut changed = 0;
        for y in 0..size {
            for x in 0..size {
                let at = (y * size + x) * 4;
                if plain[at..at + 4] != warn[at..at + 4] {
                    changed += 1;
                    assert!(x >= size / 2 && y >= size / 2, "pixel {x},{y} changed");
                }
            }
        }
        assert!(changed > 20);
        // The middle of the dot is amber (BGRA).
        let at = ((size * 76 / 100) * size + size * 76 / 100) * 4;
        assert_eq!(&warn[at..at + 4], &[AMBER[2], AMBER[1], AMBER[0], 255]);
    }

    #[test]
    fn the_resource_has_the_header_the_rows_bottom_first_and_a_padded_mask() {
        let size = 20u32;
        let mut pixels = vec![0u8; 20 * 20 * 4];
        pixels[0] = 7; // top-left blue
        let r = resource(size, &pixels).unwrap();
        assert_eq!(u32::from_le_bytes(r[0..4].try_into().unwrap()), 40);
        assert_eq!(i32::from_le_bytes(r[4..8].try_into().unwrap()), 20);
        assert_eq!(i32::from_le_bytes(r[8..12].try_into().unwrap()), 40);
        assert_eq!(u16::from_le_bytes(r[14..16].try_into().unwrap()), 32);
        assert_eq!(r.len(), 40 + 20 * 20 * 4 + 4 * 20);
        // The top row is the last colour row in the resource.
        assert_eq!(r[40 + 19 * 20 * 4], 7);
        assert_eq!(resource(20, &[0; 3]), None);
        assert_eq!(resource(0, &[]), None);
    }
}
