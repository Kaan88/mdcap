//! The two device-independent bitmap formats: `CF_DIB` (a `BITMAPINFOHEADER` and pixels) and
//! `CF_DIBV5` (a `BITMAPV5HEADER` and pixels), both 32 bits a pixel, both bottom-up so that the
//! positive height the header carries matches the order of the rows.
//!
//! `CF_DIB` has no alpha channel: many programs read the fourth byte as padding and ignore it,
//! and the ones that do read it as alpha would show a picture with a zero there as fully
//! transparent. So [`dib`] lays every pixel over white — what the picture looks like on the
//! desktop — and writes 255 in that byte, saying "opaque", which is true of every pixel once it
//! has been composited. `CF_DIBV5` names its masks, so a reader that honours them gets real
//! transparency; [`dibv5`] writes the straight alpha it was given.
//!
//! **Which alpha `CF_DIBV5` readers expect is folklore, not a documented contract.** The programs
//! that read the alpha channel have two habits: Paint, Word, the Office suite and older editors
//! ignore it, while the compositor-shaped readers (the WPF/WinUI/Direct2D stack and Chromium-based
//! browsers, which hold their own pictures premultiplied) want the colour already multiplied by
//! the alpha. GIMP and Firefox treat what they get as straight. There is no way to know from the
//! bytes which kind of reader will paste, so the default is the honest one: [`dibv5`] keeps the
//! straight alpha that came in, and [`dibv5_premultiplied`] is there for the callers that decide
//! the compositor reading is worth more (a fully opaque picture is identical in both).
//!
//! Deliberately not here: 24-bit and palettised bitmaps, top-down rows (a negative height), an ICC
//! profile in `bV5ProfileData` (the picture is sRGB and says so with `LCS_sRGB`), and any row
//! padding (32-bit rows are already a multiple of four).

use crate::pixels::{Pixels, over_white, premultiply};

/// The size of a `BITMAPINFOHEADER` in bytes, which is also what its first field says.
pub const BITMAPINFOHEADER_LEN: usize = 40;

/// The size of a `BITMAPV5HEADER` in bytes, which is also what its first field says.
pub const BITMAPV5HEADER_LEN: usize = 124;

/// `BI_RGB`: no compression, the pixel is a packed `0x00RRGGBB`-shaped value read per the header.
const BI_RGB: u32 = 0;

/// `BI_BITFIELDS`: the colour and alpha channels are named by the masks that follow.
const BI_BITFIELDS: u32 = 3;

/// `LCS_sRGB`, the four characters `sRGB` read as a little-endian number: the picture is sRGB.
const LCS_SRGB: u32 = 0x7352_4742;

/// `LCS_GM_IMAGES`: the intent for pictures, as opposed to business graphics or proofs.
const LCS_GM_IMAGES: u32 = 4;

/// How the colour bytes are written, which is the only thing the two DIB kinds do differently.
#[derive(Clone, Copy)]
enum Alpha {
    /// Lay the colour over white and write 255 in the fourth byte: the pixel is opaque.
    OverWhite,
    /// Keep the colour and the alpha as they came in.
    Straight,
    /// Multiply the colour by the alpha and keep the alpha.
    Premultiplied,
}

/// The `CF_DIB` bytes: a 40-byte `BITMAPINFOHEADER` with a positive height, then the pixels
/// bottom-up as B, G, R and 255, each colour laid over white by its alpha.
///
/// The fourth byte is 255 because the pixel is opaque once it has been laid over white; a reader
/// that treats it as alpha would otherwise see nothing, and one that ignores it sees no difference.
/// The header's `biSizeImage` carries the real size of the pixels (`width * height * 4`), which is
/// what most writers do; `BI_RGB` allows zero there and some readers work it out themselves, so
/// either would do. A picture with no pixels gives the 40-byte header alone, with a zero width or
/// height.
pub fn dib(pixels: &Pixels<'_>) -> Vec<u8> {
    let image = pixels.stride() * pixels.height as usize;
    let mut out = Vec::with_capacity(BITMAPINFOHEADER_LEN + image);
    out.extend_from_slice(&(BITMAPINFOHEADER_LEN as u32).to_le_bytes()); // biSize
    out.extend_from_slice(&(pixels.width as i32).to_le_bytes()); // biWidth
    out.extend_from_slice(&(pixels.height as i32).to_le_bytes()); // biHeight, positive: bottom-up
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&BI_RGB.to_le_bytes()); // biCompression
    out.extend_from_slice(&saturating_u32(image).to_le_bytes()); // biSizeImage
    out.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    out.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant
    push_pixels(&mut out, pixels, Alpha::OverWhite);
    out
}

/// The `CF_DIBV5` bytes: a 124-byte `BITMAPV5HEADER` naming the BGRA masks and sRGB, then the
/// pixels bottom-up as B, G, R and the straight alpha that came in.
///
/// Use [`dibv5_premultiplied`] instead when the paste target is known to be a compositor-shaped
/// reader; the module doc says why this is the default.
pub fn dibv5(pixels: &Pixels<'_>) -> Vec<u8> {
    dibv5_with(pixels, Alpha::Straight)
}

/// The `CF_DIBV5` bytes with the colour multiplied by the alpha, as a compositor holds a picture.
///
/// The alpha byte stays as it was, so the picture is unchanged where it is opaque and where it is
/// fully transparent, and darker-but-fainter in between; a reader that expects straight alpha
/// would show the edge of a shadow twice as dark, and one that expects premultiplied shows a
/// straight-alpha picture with a bright fringe. See the module doc.
pub fn dibv5_premultiplied(pixels: &Pixels<'_>) -> Vec<u8> {
    dibv5_with(pixels, Alpha::Premultiplied)
}

fn dibv5_with(pixels: &Pixels<'_>, alpha: Alpha) -> Vec<u8> {
    let image = pixels.stride() * pixels.height as usize;
    let mut out = Vec::with_capacity(BITMAPV5HEADER_LEN + image);
    out.extend_from_slice(&(BITMAPV5HEADER_LEN as u32).to_le_bytes()); // bV5Size
    out.extend_from_slice(&(pixels.width as i32).to_le_bytes()); // bV5Width
    out.extend_from_slice(&(pixels.height as i32).to_le_bytes()); // bV5Height, positive: bottom-up
    out.extend_from_slice(&1u16.to_le_bytes()); // bV5Planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bV5BitCount
    out.extend_from_slice(&BI_BITFIELDS.to_le_bytes()); // bV5Compression
    out.extend_from_slice(&saturating_u32(image).to_le_bytes()); // bV5SizeImage
    out.extend_from_slice(&0i32.to_le_bytes()); // bV5XPelsPerMeter
    out.extend_from_slice(&0i32.to_le_bytes()); // bV5YPelsPerMeter
    out.extend_from_slice(&0u32.to_le_bytes()); // bV5ClrUsed
    out.extend_from_slice(&0u32.to_le_bytes()); // bV5ClrImportant
    out.extend_from_slice(&0x00FF_0000u32.to_le_bytes()); // bV5RedMask
    out.extend_from_slice(&0x0000_FF00u32.to_le_bytes()); // bV5GreenMask
    out.extend_from_slice(&0x0000_00FFu32.to_le_bytes()); // bV5BlueMask
    out.extend_from_slice(&0xFF00_0000u32.to_le_bytes()); // bV5AlphaMask
    out.extend_from_slice(&LCS_SRGB.to_le_bytes()); // bV5CSType
    out.extend_from_slice(&[0u8; 36]); // bV5Endpoints: ignored for LCS_sRGB
    out.extend_from_slice(&0u32.to_le_bytes()); // bV5GammaRed
    out.extend_from_slice(&0u32.to_le_bytes()); // bV5GammaGreen
    out.extend_from_slice(&0u32.to_le_bytes()); // bV5GammaBlue
    out.extend_from_slice(&LCS_GM_IMAGES.to_le_bytes()); // bV5Intent
    out.extend_from_slice(&0u32.to_le_bytes()); // bV5ProfileData
    out.extend_from_slice(&0u32.to_le_bytes()); // bV5ProfileSize
    out.extend_from_slice(&0u32.to_le_bytes()); // bV5Reserved
    push_pixels(&mut out, pixels, alpha);
    out
}

/// The pixels bottom-up, B, G, R, alpha, with the alpha rule applied.
fn push_pixels(out: &mut Vec<u8>, pixels: &Pixels<'_>, alpha: Alpha) {
    for row in pixels.rows().rev() {
        for &[r, g, b, a] in row.as_chunks::<4>().0 {
            let (r, g, b, a) = match alpha {
                Alpha::OverWhite => (over_white(r, a), over_white(g, a), over_white(b, a), 255),
                Alpha::Straight => (r, g, b, a),
                Alpha::Premultiplied => {
                    (premultiply(r, a), premultiply(g, a), premultiply(b, a), a)
                }
            };
            out.extend_from_slice(&[b, g, r, a]);
        }
    }
}

/// A byte count as a header field, which is 32 bits wide even on a machine with more memory than
/// that; a picture past four gigabytes cannot be described by these headers anyway.
fn saturating_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Four different colours, one a corner each, four bytes a pixel.
    ///
    /// ```text
    ///   red    green
    ///   blue   white
    /// ```
    const FOUR_COLOURS: [u8; 16] = [
        255, 0, 0, 255, // red
        0, 255, 0, 255, // green
        0, 0, 255, 255, // blue
        255, 255, 255, 255, // white
    ];

    fn word(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
    }

    fn half(bytes: &[u8], at: usize) -> u16 {
        u16::from_le_bytes([bytes[at], bytes[at + 1]])
    }

    #[test]
    fn the_dib_header_is_forty_bytes_of_the_documented_fields() {
        let picture = Pixels::new(2, 2, &FOUR_COLOURS).unwrap();
        let bytes = dib(&picture);
        assert_eq!(bytes.len(), BITMAPINFOHEADER_LEN + 16);
        assert_eq!(word(&bytes, 0), 40, "biSize");
        assert_eq!(word(&bytes, 4), 2, "biWidth");
        assert_eq!(word(&bytes, 8), 2, "biHeight, positive for bottom-up");
        assert_eq!(half(&bytes, 12), 1, "biPlanes");
        assert_eq!(half(&bytes, 14), 32, "biBitCount");
        assert_eq!(word(&bytes, 16), 0, "biCompression is BI_RGB");
        assert_eq!(word(&bytes, 20), 16, "biSizeImage");
        assert_eq!(word(&bytes, 24), 0, "biXPelsPerMeter");
        assert_eq!(word(&bytes, 28), 0, "biYPelsPerMeter");
        assert_eq!(word(&bytes, 32), 0, "biClrUsed");
        assert_eq!(word(&bytes, 36), 0, "biClrImportant");
    }

    #[test]
    fn the_dib_rows_are_written_bottom_up_and_in_bgra() {
        let picture = Pixels::new(2, 2, &FOUR_COLOURS).unwrap();
        let bytes = dib(&picture);
        let data = &bytes[BITMAPINFOHEADER_LEN..];
        // The last row of the picture comes first: blue, then white.
        assert_eq!(&data[0..4], &[255, 0, 0, 255]);
        assert_eq!(&data[4..8], &[255, 255, 255, 255]);
        // Then the top row: red, then green.
        assert_eq!(&data[8..12], &[0, 0, 255, 255]);
        assert_eq!(&data[12..16], &[0, 255, 0, 255]);
    }

    #[test]
    fn the_dib_lays_alpha_over_white_and_says_every_pixel_is_opaque() {
        let clear = [10u8, 20, 30, 0];
        let half = [10u8, 20, 30, 128];
        let solid = [10u8, 20, 30, 255];
        let pixels = [clear, half, solid, clear].concat();
        let bytes = dib(&Pixels::new(2, 2, &pixels).unwrap());
        let data = &bytes[BITMAPINFOHEADER_LEN..];
        // Bottom-up: the second row of the picture (solid, clear) is written first.
        assert_eq!(&data[0..4], &[30, 20, 10, 255], "opaque keeps its colour");
        assert_eq!(
            &data[4..8],
            &[255, 255, 255, 255],
            "fully transparent is white"
        );
        assert_eq!(
            &data[8..12],
            &[255, 255, 255, 255],
            "fully transparent is white"
        );
        assert_eq!(
            &data[12..16],
            &[
                over_white(30, 128),
                over_white(20, 128),
                over_white(10, 128),
                255
            ],
            "half alpha is laid over white"
        );
        assert!(
            data.iter().skip(3).step_by(4).all(|&a| a == 255),
            "a reader that honours the fourth byte as alpha sees an opaque picture"
        );
    }

    #[test]
    fn the_dibv5_header_is_124_bytes_of_the_documented_fields() {
        let picture = Pixels::new(2, 2, &FOUR_COLOURS).unwrap();
        let bytes = dibv5(&picture);
        assert_eq!(bytes.len(), BITMAPV5HEADER_LEN + 16);
        assert_eq!(word(&bytes, 0), 124, "bV5Size");
        assert_eq!(word(&bytes, 4), 2, "bV5Width");
        assert_eq!(word(&bytes, 8), 2, "bV5Height, positive for bottom-up");
        assert_eq!(half(&bytes, 12), 1, "bV5Planes");
        assert_eq!(half(&bytes, 14), 32, "bV5BitCount");
        assert_eq!(word(&bytes, 16), 3, "bV5Compression is BI_BITFIELDS");
        assert_eq!(word(&bytes, 20), 16, "bV5SizeImage");
        assert_eq!(word(&bytes, 24), 0, "bV5XPelsPerMeter");
        assert_eq!(word(&bytes, 28), 0, "bV5YPelsPerMeter");
        assert_eq!(word(&bytes, 32), 0, "bV5ClrUsed");
        assert_eq!(word(&bytes, 36), 0, "bV5ClrImportant");
        assert_eq!(word(&bytes, 40), 0x00FF_0000, "bV5RedMask");
        assert_eq!(word(&bytes, 44), 0x0000_FF00, "bV5GreenMask");
        assert_eq!(word(&bytes, 48), 0x0000_00FF, "bV5BlueMask");
        assert_eq!(word(&bytes, 52), 0xFF00_0000, "bV5AlphaMask");
        assert_eq!(word(&bytes, 56), 0x7352_4742, "bV5CSType is LCS_sRGB");
        assert_eq!(&bytes[60..96], &[0u8; 36], "bV5Endpoints");
        assert_eq!(word(&bytes, 96), 0, "bV5GammaRed");
        assert_eq!(word(&bytes, 100), 0, "bV5GammaGreen");
        assert_eq!(word(&bytes, 104), 0, "bV5GammaBlue");
        assert_eq!(word(&bytes, 108), 4, "bV5Intent is LCS_GM_IMAGES");
        assert_eq!(word(&bytes, 112), 0, "bV5ProfileData");
        assert_eq!(word(&bytes, 116), 0, "bV5ProfileSize");
        assert_eq!(word(&bytes, 120), 0, "bV5Reserved");
    }

    #[test]
    fn the_dibv5_rows_are_bottom_up_and_keep_straight_alpha() {
        let pixels = [
            [255u8, 0, 0, 255],
            [0, 255, 0, 128],
            [0, 0, 255, 64],
            [255, 255, 255, 0],
        ]
        .concat();
        let bytes = dibv5(&Pixels::new(2, 2, &pixels).unwrap());
        let data = &bytes[BITMAPV5HEADER_LEN..];
        assert_eq!(&data[0..4], &[255, 0, 0, 64], "bottom left, blue");
        assert_eq!(&data[4..8], &[255, 255, 255, 0], "bottom right, white");
        assert_eq!(&data[8..12], &[0, 0, 255, 255], "top left, red");
        assert_eq!(&data[12..16], &[0, 255, 0, 128], "top right, green");
    }

    #[test]
    fn the_premultiplied_dibv5_multiplies_the_colour_but_not_the_alpha() {
        let pixels = [
            [200u8, 100, 50, 128],
            [200, 100, 50, 0],
            [1, 2, 3, 255],
            [0, 0, 0, 255],
        ]
        .concat();
        let straight = dibv5(&Pixels::new(2, 2, &pixels).unwrap());
        let premultiplied = dibv5_premultiplied(&Pixels::new(2, 2, &pixels).unwrap());
        // The headers are the same; only the pixels differ.
        assert_eq!(
            &straight[..BITMAPV5HEADER_LEN],
            &premultiplied[..BITMAPV5HEADER_LEN]
        );
        let data = &premultiplied[BITMAPV5HEADER_LEN..];
        // Bottom-up: the second row of the picture (the two opaque pixels) comes first.
        assert_eq!(&data[0..4], &[3, 2, 1, 255], "opaque colour is unchanged");
        assert_eq!(&data[4..8], &[0, 0, 0, 255], "opaque black is unchanged");
        assert_eq!(
            &data[8..12],
            &[
                premultiply(50, 128),
                premultiply(100, 128),
                premultiply(200, 128),
                128
            ],
            "half alpha is multiplied, its own byte kept"
        );
        assert_eq!(&data[12..16], &[0, 0, 0, 0], "transparent stays black");
    }

    #[test]
    fn a_picture_with_no_pixels_gives_the_header_alone() {
        let empty = Pixels::new(0, 0, &[]).unwrap();
        assert_eq!(dib(&empty).len(), BITMAPINFOHEADER_LEN);
        assert_eq!(dibv5(&empty).len(), BITMAPV5HEADER_LEN);
        assert_eq!(dibv5_premultiplied(&empty).len(), BITMAPV5HEADER_LEN);
        assert_eq!(word(&dib(&empty), 0), 40);
        assert_eq!(word(&dibv5(&empty), 0), 124);
        // A zero width with a height is still just a header.
        let flat = Pixels::new(0, 9, &[]).unwrap();
        assert_eq!(dib(&flat).len(), BITMAPINFOHEADER_LEN);
    }

    #[test]
    fn a_tall_picture_writes_every_row_once_with_no_padding() {
        // Three pixels wide is twelve bytes a row, so nothing would need padding anyway; this
        // checks the row count and that the first byte of the data is the last row's blue.
        let pixels: Vec<u8> = (0..15u32)
            .flat_map(|i| [(i * 4) as u8, (i * 4 + 1) as u8, (i * 4 + 2) as u8, 255])
            .collect();
        let picture = Pixels::new(3, 5, &pixels).unwrap();
        let bytes = dib(&picture);
        assert_eq!(bytes.len(), BITMAPINFOHEADER_LEN + 60);
        assert_eq!(
            word(&bytes, 20),
            60,
            "biSizeImage is the whole stride times height"
        );
        // The last row starts at pixel 12, whose bytes are 48, 49, 50 and an opaque alpha.
        assert_eq!(
            &bytes[BITMAPINFOHEADER_LEN..BITMAPINFOHEADER_LEN + 4],
            &[50, 49, 48, 255]
        );
    }
}
