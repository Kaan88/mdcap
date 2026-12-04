//! The picture the formats are built from, and the two arithmetic steps several formats share.
//!
//! A [`Pixels`] is 8-bit RGBA with **straight** alpha (the colour bytes are the colour, not the
//! colour already multiplied by the alpha) and rows in the order they are seen, from the top. That
//! is what a capture or a rendered selection gives the clipboard code, and it is what PNG wants.
//!
//! Deliberately not here: premultiplied input, colour spaces, strides with padding between rows,
//! and any conversion of the pixels other than the two compositing helpers below.

use std::slice::Chunks;

/// A picture as four bytes a pixel: red, green, blue, alpha, with straight alpha and rows from
/// the top down.
///
/// Build it with [`Pixels::new`], which is the only way to get one whose length is known to be
/// right; the fields are public so that tests and callers can look at them, but a literal built by
/// hand can lie about its length and the format functions would then panic on an index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pixels<'a> {
    /// The width in pixels; zero is allowed and means no picture.
    pub width: u32,
    /// The height in pixels; zero is allowed and means no picture.
    pub height: u32,
    /// The pixels, row by row from the top left, exactly `width * height * 4` bytes.
    pub rgba: &'a [u8],
}

impl<'a> Pixels<'a> {
    /// A picture of `width` by `height` pixels from `rgba`, or `None` when the slice is not
    /// exactly `width * height * 4` bytes long (or the size does not fit in memory at all).
    ///
    /// A zero width or height with an empty slice is a picture with no pixels and is accepted;
    /// every format says what it makes of one.
    pub fn new(width: u32, height: u32, rgba: &'a [u8]) -> Option<Self> {
        let wanted = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        (rgba.len() == wanted).then_some(Self {
            width,
            height,
            rgba,
        })
    }

    /// The rows, top to bottom, four bytes a pixel. Empty for a picture with no pixels; a
    /// zero-width picture with a height has no rows to give either, since it holds no bytes.
    pub(crate) fn rows(&self) -> Chunks<'_, u8> {
        let stride = self.width as usize * 4;
        self.rgba.chunks(stride.max(1))
    }

    /// The number of bytes of one row: four a pixel, which is already the alignment a bitmap
    /// wants, so nothing is padded.
    pub(crate) fn stride(&self) -> usize {
        self.width as usize * 4
    }
}

/// `colour` laid over white with `alpha`, as a bitmap with no transparency shows it: 0 gives
/// white, 255 gives the colour back, and the steps in between are rounded to nearest.
pub(crate) fn over_white(colour: u8, alpha: u8) -> u8 {
    let colour = u32::from(colour);
    let alpha = u32::from(alpha);
    ((colour * alpha + 255 * (255 - alpha) + 127) / 255) as u8
}

/// `colour` multiplied by `alpha`, rounded to nearest: what a compositor holds, where a colour
/// byte can never exceed its alpha.
pub(crate) fn premultiply(colour: u8, alpha: u8) -> u8 {
    ((u32::from(colour) * u32::from(alpha) + 127) / 255) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_taken_only_when_the_length_is_exact() {
        let bytes = [0u8; 16];
        assert!(Pixels::new(2, 2, &bytes).is_some());
        assert!(Pixels::new(2, 2, &bytes[..15]).is_none());
        assert!(Pixels::new(2, 2, &bytes[..12]).is_none());
        assert!(Pixels::new(1, 1, &bytes).is_none());
        // A size too large for the address space is refused rather than overflowed.
        assert!(Pixels::new(u32::MAX, u32::MAX, &bytes).is_none());
    }

    #[test]
    fn a_picture_with_no_pixels_is_allowed_and_has_no_rows() {
        let empty = Pixels::new(0, 0, &[]).unwrap();
        assert_eq!(empty.rows().count(), 0);
        assert_eq!(empty.stride(), 0);
        let flat = Pixels::new(0, 7, &[]).unwrap();
        assert_eq!(flat.rows().count(), 0);
        // And no part of it panics when asked for rows of a zero-width picture.
        assert_eq!(Pixels::new(u32::MAX, 0, &[]).unwrap().rows().count(), 0);
    }

    #[test]
    fn the_rows_are_four_bytes_a_pixel_from_the_top() {
        let bytes: Vec<u8> = (0..16).collect();
        let picture = Pixels::new(2, 2, &bytes).unwrap();
        let rows: Vec<&[u8]> = picture.rows().collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], &[0, 1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(rows[1], &[8, 9, 10, 11, 12, 13, 14, 15]);
    }

    #[test]
    fn laying_a_colour_on_white_runs_from_white_to_the_colour() {
        assert_eq!(over_white(30, 0), 255);
        assert_eq!(over_white(30, 255), 30);
        assert_eq!(over_white(0, 128), 127);
        assert_eq!(over_white(255, 128), 255);
        // Half of black on white is the middle grey, and never less than the colour itself.
        for c in 0..=255u8 {
            assert!(over_white(c, 128) >= c);
        }
    }

    #[test]
    fn premultiplying_never_exceeds_the_alpha() {
        assert_eq!(premultiply(255, 0), 0);
        assert_eq!(premultiply(255, 255), 255);
        assert_eq!(premultiply(255, 128), 128);
        assert_eq!(premultiply(0, 128), 0);
        for c in 0..=255u8 {
            for a in [0u8, 1, 127, 128, 254, 255] {
                assert!(premultiply(c, a) <= a);
            }
        }
    }
}
