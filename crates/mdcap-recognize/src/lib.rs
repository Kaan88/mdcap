#![deny(unsafe_code)]
//! On-demand recognition of an in-memory screenshot or crop. All coordinates are
//! relative to that image, with the origin at the top left and units in pixels.

mod codes;
mod sensitive;
mod text;
#[cfg(windows)]
#[allow(unsafe_code)] // WinRT apartment initialization and teardown.
mod winrt;
mod worker;

pub use codes::{Code, CodeFormat, InspectedLink, LinkFlag, LinkScheme, inspect_link};
pub use sensitive::{
    SensitiveDetector, SensitiveError, SensitiveKind, SensitiveRegion, SensitiveReport,
};
pub use text::{Direction, OcrEngine, Text, TextLine, Word, WordIndex};
#[cfg(windows)]
pub use winrt::WindowsOcr;
pub use worker::{Control, Job, Recognition, Recognizer, Request, WorkerState};

use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl Rect {
    fn union(self, b: Self) -> Self {
        Self {
            left: self.left.min(b.left),
            top: self.top.min(b.top),
            right: self.right.max(b.right),
            bottom: self.bottom.max(b.bottom),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidImage,
    Busy,
    Stalled,
    Cancelled,
    TimedOut,
    WorkerUnavailable,
    NoOcrLanguage,
    /// The engine's maximum supported width or height in pixels.
    OcrImageTooLarge(u32),
    /// Windows reported an error while collecting lines or words. The OCR text
    /// is unreliable and is withheld.
    PartialOcr(String),
    Backend(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidImage => f.write_str("invalid recognition image"),
            Self::Busy => f.write_str("a recognition job is still running"),
            Self::Stalled => f.write_str("the recognition worker has stopped responding"),
            Self::Cancelled => f.write_str("recognition cancelled"),
            Self::TimedOut => f.write_str("recognition deadline elapsed"),
            Self::WorkerUnavailable => f.write_str("recognition worker unavailable"),
            Self::NoOcrLanguage => f.write_str("no Windows OCR language installed"),
            Self::OcrImageTooLarge(max) => write!(f, "OCR image dimension exceeds {max} pixels"),
            Self::PartialOcr(message) => write!(f, "incomplete OCR output: {message}"),
            Self::Backend(message) => write!(f, "OCR engine: {message}"),
        }
    }
}

impl std::error::Error for Error {}

/// Tightly packed, top-down, one byte of luminance per pixel. Composite any
/// transparency on the intended background before converting to luminance.
#[derive(Clone)]
pub struct GrayImage {
    width: u32,
    height: u32,
    pixels: Arc<[u8]>,
}

impl GrayImage {
    /// Limit transient allocations in the decoders, including for non-OCR engines.
    pub const MAX_PIXELS: usize = 32 * 1024 * 1024;

    pub fn new(
        width: u32,
        height: u32,
        pixels: impl AsRef<[u8]> + Into<Arc<[u8]>>,
    ) -> Result<Self, Error> {
        let count = width as u64 * height as u64;
        if count == 0 || count > Self::MAX_PIXELS as u64 || count != pixels.as_ref().len() as u64 {
            return Err(Error::InvalidImage);
        }
        Ok(Self {
            width,
            height,
            pixels: pixels.into(),
        })
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MustNotConvert(Vec<u8>);

    impl AsRef<[u8]> for MustNotConvert {
        fn as_ref(&self) -> &[u8] {
            &self.0
        }
    }

    impl From<MustNotConvert> for Arc<[u8]> {
        fn from(_: MustNotConvert) -> Self {
            panic!("rejected images must not be converted")
        }
    }

    #[test]
    fn rejects_dimensions_and_large_length_mismatches_before_conversion() {
        assert!(matches!(
            GrayImage::new(u32::MAX, u32::MAX, MustNotConvert(Vec::new())),
            Err(Error::InvalidImage)
        ));
        assert!(matches!(
            GrayImage::new(1, 1, MustNotConvert(vec![0; GrayImage::MAX_PIXELS + 1])),
            Err(Error::InvalidImage)
        ));
    }

    #[test]
    fn validates_image_dimensions_and_stride() {
        assert!(matches!(
            GrayImage::new(2, 2, vec![0; 3]),
            Err(Error::InvalidImage)
        ));
        assert!(matches!(
            GrayImage::new(0, 2, vec![]),
            Err(Error::InvalidImage)
        ));
        assert!(matches!(
            GrayImage::new(u32::MAX, u32::MAX, vec![]),
            Err(Error::InvalidImage)
        ));
        let image = GrayImage::new(2, 2, vec![1, 2, 3, 4]).unwrap();
        assert_eq!(image.dimensions(), (2, 2));
        assert_eq!(image.pixels(), [1, 2, 3, 4]);
    }
}
