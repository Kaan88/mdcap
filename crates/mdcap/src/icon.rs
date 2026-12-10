//! Pre-rendered tray icons generated from the owner's logo by packaging/logo/make-icons.py.
//! Pixels are straight-alpha BGRA, top row first. [`resource`] packs them for
//! `CreateIconFromResourceEx`, keeping the resident free of image decoders and GDI.
//! [`size_for_dpi`] selects one of the four embedded tray sizes.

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

/// Returns the embedded pixels for a supported tray size, or an empty vector otherwise.
pub fn camera(size: u32, warning: bool) -> Vec<u8> {
    pixels(size, if warning { "warning" } else { "normal" }).to_vec()
}

/// Returns the recording badge at a supported tray size, or an empty vector otherwise.
pub fn recording(size: u32) -> Vec<u8> {
    pixels(size, "recording").to_vec()
}

fn pixels(size: u32, state: &str) -> &'static [u8] {
    match (state, size) {
        ("normal", 16) => include_bytes!("../../../packaging/logo/tray/normal-16.bgra"),
        ("normal", 20) => include_bytes!("../../../packaging/logo/tray/normal-20.bgra"),
        ("normal", 24) => include_bytes!("../../../packaging/logo/tray/normal-24.bgra"),
        ("normal", 32) => include_bytes!("../../../packaging/logo/tray/normal-32.bgra"),
        ("warning", 16) => include_bytes!("../../../packaging/logo/tray/warning-16.bgra"),
        ("warning", 20) => include_bytes!("../../../packaging/logo/tray/warning-20.bgra"),
        ("warning", 24) => include_bytes!("../../../packaging/logo/tray/warning-24.bgra"),
        ("warning", 32) => include_bytes!("../../../packaging/logo/tray/warning-32.bgra"),
        ("recording", 16) => include_bytes!("../../../packaging/logo/tray/recording-16.bgra"),
        ("recording", 20) => include_bytes!("../../../packaging/logo/tray/recording-20.bgra"),
        ("recording", 24) => include_bytes!("../../../packaging/logo/tray/recording-24.bgra"),
        ("recording", 32) => include_bytes!("../../../packaging/logo/tray/recording-32.bgra"),
        _ => &[],
    }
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
    fn embedded_tray_states_have_expected_sizes_and_visible_distinct_pixels() {
        for size in [16u32, 20, 24, 32] {
            let normal = camera(size, false);
            let warning = camera(size, true);
            let recording = recording(size);
            for pixels in [&normal, &warning, &recording] {
                assert_eq!(pixels.len(), (size * size * 4) as usize);
                assert!(pixels.as_chunks::<4>().0.iter().any(|pixel| pixel[3] > 0));
            }
            assert_ne!(normal, warning);
            assert_ne!(normal, recording);
            assert_ne!(warning, recording);
        }
        assert!(camera(0, false).is_empty());
        assert!(recording(100).is_empty());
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
