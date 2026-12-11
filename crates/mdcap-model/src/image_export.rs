//! Format controls shared by Save As, settings and the encoder.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImageFormat {
    #[default]
    Png,
    Jpeg,
    WebP,
    Avif,
    JpegXl,
}

impl ImageFormat {
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::WebP => "webp",
            Self::Avif => "avif",
            Self::JpegXl => "jxl",
        }
    }

    pub const fn supports(self, lossless: bool) -> bool {
        match self {
            Self::Png => lossless,
            Self::Jpeg | Self::Avif => !lossless,
            _ => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageOptions {
    pub format: ImageFormat,
    /// 1–100. Ignored in lossless modes.
    pub quality: u8,
    pub lossless: bool,
    /// Hard limit in bytes, if set. An oversized export returns an error.
    pub max_size: Option<u32>,
    /// Opaque sRGB background for JPEG.
    pub jpeg_background: [u8; 3],
}

impl Default for ImageOptions {
    fn default() -> Self {
        Self::for_format(ImageFormat::Png)
    }
}

impl ImageOptions {
    pub const fn for_format(format: ImageFormat) -> Self {
        Self {
            format,
            quality: 85,
            lossless: matches!(format, ImageFormat::Png),
            max_size: None,
            jpeg_background: [255; 3],
        }
    }

    pub const fn is_valid(self) -> bool {
        self.quality >= 1
            && self.quality <= 100
            && self.format.supports(self.lossless)
            && !matches!(self.max_size, Some(0))
    }

    /// A rough estimate for mixed screenshot content. Flat pixels and noise can vary
    /// widely. Display the actual byte count once an encode for these options finishes.
    pub fn estimated_size(self, width: u32, height: u32) -> SizeEstimate {
        if width == 0 || height == 0 {
            return SizeEstimate::Approximate(0);
        }
        let pixels = u64::from(width) * u64::from(height);
        let (overhead, base, slope) = match (self.format, self.lossless) {
            (ImageFormat::Png, _) => (100, 120, 0),
            (ImageFormat::Jpeg, _) => (1050, 8, 54),
            (ImageFormat::WebP, true) => (60, 68, 0),
            (ImageFormat::WebP, false) => (90, 5, 42),
            (ImageFormat::Avif, _) => (500, 4, 34),
            (ImageFormat::JpegXl, true) => (50, 62, 0),
            (ImageFormat::JpegXl, false) => (60, 4, 38),
        };
        let bytes_per_100_pixels = base + slope * u64::from(self.quality.clamp(1, 100)) / 100;
        SizeEstimate::Approximate(
            (pixels / 100)
                .saturating_mul(bytes_per_100_pixels)
                .saturating_add(pixels % 100 * bytes_per_100_pixels / 100)
                .saturating_add(overhead),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeEstimate {
    Approximate(u64),
    Exact(u64),
}

impl SizeEstimate {
    pub const fn bytes(self) -> u64 {
        match self {
            Self::Approximate(bytes) | Self::Exact(bytes) => bytes,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avif_only_offers_lossy_export() {
        let mut options = ImageOptions::for_format(ImageFormat::Avif);
        assert!(options.is_valid());
        assert!(!options.format.supports(true));
        options.lossless = true;
        assert!(!options.is_valid());
    }

    #[test]
    fn estimates_scale_with_pixels_and_quality_and_are_independent_of_cap() {
        for format in [
            ImageFormat::Jpeg,
            ImageFormat::WebP,
            ImageFormat::Avif,
            ImageFormat::JpegXl,
        ] {
            let mut options = ImageOptions::for_format(format);
            let high = options.estimated_size(1920, 1080).bytes();
            let small = options.estimated_size(960, 540).bytes();
            options.quality = 30;
            let low = options.estimated_size(1920, 1080);
            options.max_size = Some(1);
            assert_eq!(low, options.estimated_size(1920, 1080));
            assert!(high > low.bytes() && high > small * 3);
            assert!(high < 1920 * 1080 * 4);
        }
        assert_eq!(
            ImageOptions::default()
                .estimated_size(u32::MAX, u32::MAX)
                .bytes(),
            u64::MAX
        );
    }
}
