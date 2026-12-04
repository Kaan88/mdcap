//! The list of formats that goes on the clipboard for each thing mdcap copies, and in which order.
//!
//! A clipboard has one slot per format, and a program pastes the first format it understands from
//! its own preference order, not ours; the order here is still the order the formats are set in,
//! and it is the design's: the picture as `PNG` first (the only form every modern program reads
//! with its transparency intact), then `CF_DIBV5` (the 32-bit form with named masks), then
//! `CF_DIB` (the oldest, and a fallback for programs that know nothing else). A file copy is
//! `CF_HDROP` and the drop effect beside it, and text is `CF_UNICODETEXT`.
//!
//! The caller puts each pair on the clipboard as it is and in the order given: there is no system
//! call in this crate, so nothing here opens the clipboard or checks that a paste worked.
//!
//! Deliberately not here: the order in which a *reader* prefers formats, delayed rendering (every
//! byte is complete here, as the design asks), and the file's own bytes (a file copy carries its
//! path, not a copy of the file).

use crate::dib::{dib, dibv5};
use crate::drag::{HdropError, hdrop, preferred_drop_effect_copy};
use crate::pixels::Pixels;
use crate::png::png;
use crate::text::unicode_text;

/// One clipboard format, as the system knows it.
///
/// The names are the ones the Windows clipboard uses: the four `CF_*` constants are numbered
/// formats with fixed names, and `PNG` is a registered format whose number the system chooses
/// (registered under that exact name, which is why it is spelled in capitals).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FormatId {
    /// `CF_DIB`: a `BITMAPINFOHEADER` and 32-bit pixels over white, no transparency.
    Dib,
    /// `CF_DIBV5`: a `BITMAPV5HEADER` and 32-bit pixels with an alpha mask.
    DibV5,
    /// The registered format `PNG`: a whole PNG file's bytes.
    Png,
    /// `CF_HDROP`: a `DROPFILES` header and the names of the files.
    HDrop,
    /// `Preferred DropEffect`: the 32-bit mask of what a drop should do.
    PreferredDropEffect,
    /// `CF_UNICODETEXT`: text as UTF-16LE with a terminating zero.
    UnicodeText,
}

impl FormatId {
    /// The name to register or to look the format up by: `CF_DIB`, `CF_DIBV5`, `PNG`, `CF_HDROP`,
    /// `Preferred DropEffect` or `CF_UNICODETEXT`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Dib => "CF_DIB",
            Self::DibV5 => "CF_DIBV5",
            Self::Png => "PNG",
            Self::HDrop => "CF_HDROP",
            Self::PreferredDropEffect => "Preferred DropEffect",
            Self::UnicodeText => "CF_UNICODETEXT",
        }
    }
}

/// The formats of each thing that can be copied, in the order they should be set.
///
/// A plain struct with no state: the functions are the whole surface, and nothing here allocates
/// beyond the byte vectors themselves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Formats;

impl Formats {
    /// A picture: `PNG`, then `CF_DIBV5`, then `CF_DIB`, each built from `pixels`.
    ///
    /// The PNG bytes are the ones [`crate::png`] writes today; [`Formats::picture_with_png`] takes
    /// bytes from a faster writer instead, which is what the application will do once its own PNG
    /// encoder is wired in. A picture with no pixels leaves the PNG out (an empty format is not a
    /// picture); the two DIBs are still listed as their headers alone, and a caller with nothing
    /// to copy should not ask for the list at all.
    pub fn picture(pixels: &Pixels<'_>) -> Vec<(FormatId, Vec<u8>)> {
        Self::picture_with_png(pixels, png(pixels))
    }

    /// A picture with PNG bytes the caller encoded: same order and same two DIBs, but the `PNG`
    /// entry is whatever was passed, so a compressing writer can stand in for [`crate::png`].
    ///
    /// `png_bytes` that are empty are left out of the list, as in [`Formats::picture`].
    pub fn picture_with_png(pixels: &Pixels<'_>, png_bytes: Vec<u8>) -> Vec<(FormatId, Vec<u8>)> {
        let mut formats = Vec::with_capacity(3);
        if !png_bytes.is_empty() {
            formats.push((FormatId::Png, png_bytes));
        }
        formats.push((FormatId::DibV5, dibv5(pixels)));
        formats.push((FormatId::Dib, dib(pixels)));
        formats
    }

    /// A saved file: `CF_HDROP` with the paths in the order given, then `Preferred DropEffect`
    /// saying the drop is a copy.
    ///
    /// The `CF_HDROP` error comes back unchanged ([`HdropError`]): no paths, an empty path or a
    /// path holding a NUL character gives `Err`, and then there is no list to put on the clipboard
    /// at all — a drop effect without a file list would paste nothing.
    pub fn files(paths: &[&str]) -> Result<Vec<(FormatId, Vec<u8>)>, HdropError> {
        Ok(vec![
            (FormatId::HDrop, hdrop(paths)?),
            (FormatId::PreferredDropEffect, preferred_drop_effect_copy()),
        ])
    }

    /// Plain text: `CF_UNICODETEXT` alone, with its line ends in the Windows form. This is what
    /// "copy path" and "copy Markdown link" hand over.
    pub fn text(text: &str) -> Vec<(FormatId, Vec<u8>)> {
        vec![(FormatId::UnicodeText, unicode_text(text))]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FOUR_COLOURS: [u8; 16] = [
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
    ];

    fn ids(formats: &[(FormatId, Vec<u8>)]) -> Vec<FormatId> {
        formats.iter().map(|(id, _)| *id).collect()
    }

    #[test]
    fn a_picture_is_png_then_dibv5_then_dib() {
        let picture = Pixels::new(2, 2, &FOUR_COLOURS).unwrap();
        let formats = Formats::picture(&picture);
        assert_eq!(
            ids(&formats),
            [FormatId::Png, FormatId::DibV5, FormatId::Dib],
            "the order the design asks for"
        );
        // The bytes are exactly what the single-format functions write.
        assert_eq!(formats[0].1, png(&picture));
        assert_eq!(formats[1].1, dibv5(&picture));
        assert_eq!(formats[2].1, dib(&picture));
    }

    #[test]
    fn the_png_entry_can_come_from_another_encoder() {
        let picture = Pixels::new(2, 2, &FOUR_COLOURS).unwrap();
        let formats = Formats::picture_with_png(&picture, vec![0x89, b'P', b'N', b'G']);
        assert_eq!(
            ids(&formats),
            [FormatId::Png, FormatId::DibV5, FormatId::Dib]
        );
        assert_eq!(formats[0].1, [0x89, b'P', b'N', b'G']);
    }

    #[test]
    fn a_picture_with_no_pixels_has_no_png_entry() {
        let empty = Pixels::new(0, 0, &[]).unwrap();
        let formats = Formats::picture(&empty);
        assert_eq!(ids(&formats), [FormatId::DibV5, FormatId::Dib]);
        let still_empty = Formats::picture_with_png(&empty, Vec::new());
        assert_eq!(ids(&still_empty), [FormatId::DibV5, FormatId::Dib]);
    }

    #[test]
    fn a_file_is_hdrop_then_the_copy_effect() {
        let formats = Formats::files(&["C:\\a.png", "C:\\b c.png"]).unwrap();
        assert_eq!(
            ids(&formats),
            [FormatId::HDrop, FormatId::PreferredDropEffect]
        );
        assert_eq!(formats[0].1, hdrop(&["C:\\a.png", "C:\\b c.png"]).unwrap());
        assert_eq!(formats[1].1, preferred_drop_effect_copy());
        assert_eq!(formats[1].1, [1, 0, 0, 0]);
    }

    #[test]
    fn a_file_list_that_cannot_be_written_is_not_written_at_all() {
        // No list and no drop effect: half of a file copy would paste nothing.
        assert_eq!(Formats::files(&[]), Err(HdropError::NoPaths));
        assert_eq!(
            Formats::files(&["C:\\a.png", ""]),
            Err(HdropError::EmptyPath { index: 1 })
        );
        assert_eq!(
            Formats::files(&["C:\\b\u{0}.png"]),
            Err(HdropError::NulInPath { index: 0 })
        );
    }

    #[test]
    fn text_is_one_unicode_text() {
        let formats = Formats::text("a\nb");
        assert_eq!(ids(&formats), [FormatId::UnicodeText]);
        assert_eq!(formats[0].1, unicode_text("a\nb"));
    }

    #[test]
    fn every_format_has_the_name_the_clipboard_knows() {
        let names: Vec<&str> = [
            FormatId::Dib,
            FormatId::DibV5,
            FormatId::Png,
            FormatId::HDrop,
            FormatId::PreferredDropEffect,
            FormatId::UnicodeText,
        ]
        .iter()
        .map(|id| id.name())
        .collect();
        assert_eq!(
            names,
            [
                "CF_DIB",
                "CF_DIBV5",
                "PNG",
                "CF_HDROP",
                "Preferred DropEffect",
                "CF_UNICODETEXT"
            ]
        );
    }
}
