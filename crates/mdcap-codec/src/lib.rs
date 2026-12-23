//! Still image and animated WebP export from straight, row-major sRGB RGBA8.
//! Call from a background worker. JPEG and PNG encode locally. The Windows helper
//! handles the remaining formats and exits after each request.

#![deny(unsafe_code)]

use std::fmt;
use std::io::{self, Write};

use mdcap_model::image_export::{ImageFormat, ImageOptions};
use mdcap_proto::codec::{Failure, MAX_OUTPUT_BYTES, rgba_len};

#[cfg(windows)]
mod animation;
#[cfg(windows)]
#[allow(unsafe_code)]
mod process;
#[cfg(windows)]
mod validate_output;
#[cfg(all(windows, feature = "worker"))]
mod worker;

#[cfg(windows)]
pub use animation::{AnimationOptions, DecodedFrame};
#[cfg(all(windows, feature = "worker"))]
pub use process::SectionView;
#[cfg(windows)]
pub use process::{Cancellation, EncodeContext, Errand, encode_animated_webp, encode_with};
#[cfg(all(windows, feature = "worker"))]
pub use worker::run_worker;

/// A tightly packed, top-down image with straight alpha.
#[derive(Debug, Clone, Copy)]
pub struct RgbaImage<'a> {
    pub width: u32,
    pub height: u32,
    pub pixels: &'a [u8],
}

impl RgbaImage<'_> {
    fn validate(self) -> Result<(), Error> {
        if rgba_len(self.width, self.height).map(|n| n as usize) == Some(self.pixels.len()) {
            Ok(())
        } else {
            Err(Error::InvalidInput)
        }
    }
}

#[derive(Debug)]
pub enum Error {
    InvalidInput,
    /// The result would exceed the requested or protocol-wide limit.
    SizeLimit,
    Cancelled,
    TimedOut,
    /// The encoder rejected the job.
    Encoding,
    /// The helper could not complete the exchange after a restart.
    Helper(io::Error),
    UnsupportedPlatform,
}

impl From<Failure> for Error {
    fn from(value: Failure) -> Self {
        match value {
            Failure::InvalidInput => Self::InvalidInput,
            Failure::Encoding => Self::Encoding,
            Failure::SizeLimit => Self::SizeLimit,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput => f.write_str("invalid image data or export options"),
            Self::SizeLimit => f.write_str("the export exceeds the size limit"),
            Self::Cancelled => f.write_str("the export was cancelled"),
            Self::TimedOut => f.write_str("the codec helper timed out"),
            Self::Encoding => f.write_str("the image encoder failed"),
            Self::Helper(error) => write!(f, "codec helper failed: {error}"),
            Self::UnsupportedPlatform => f.write_str("the codec helper requires Windows"),
        }
    }
}

impl std::error::Error for Error {}

/// Encode using the installed mdcap-app executable alongside the caller.
pub fn encode(image: RgbaImage<'_>, options: ImageOptions) -> Result<Vec<u8>, Error> {
    validate(image, options)?;
    if let Some(result) = local_encode(image, options) {
        return result;
    }
    #[cfg(windows)]
    {
        let context = EncodeContext::installed()?;
        process::encode_remote(image, options, &context)
    }
    #[cfg(not(windows))]
    Err(Error::UnsupportedPlatform)
}

fn validate(image: RgbaImage<'_>, options: ImageOptions) -> Result<(), Error> {
    image.validate()?;
    if !options.is_valid() {
        return Err(Error::InvalidInput);
    }
    Ok(())
}

fn output_limit(options: ImageOptions) -> u32 {
    options
        .max_size
        .unwrap_or(MAX_OUTPUT_BYTES)
        .min(MAX_OUTPUT_BYTES)
}

fn local_encode(image: RgbaImage<'_>, options: ImageOptions) -> Option<Result<Vec<u8>, Error>> {
    let mut output = CappedOutput::new(output_limit(options) as usize);
    let result = match options.format {
        ImageFormat::Png => png(image, &mut output),
        ImageFormat::Jpeg => jpeg(image, options, &mut output),
        _ => return None,
    };
    Some(if output.exceeded {
        Err(Error::SizeLimit)
    } else {
        result.map(|()| output.bytes)
    })
}

fn png(image: RgbaImage<'_>, output: &mut CappedOutput) -> Result<(), Error> {
    let mut encoder = png::Encoder::new(output, image.width, image.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    let mut writer = encoder.write_header().map_err(|_| Error::Encoding)?;
    writer
        .write_image_data(image.pixels)
        .map_err(|_| Error::Encoding)?;
    writer.finish().map_err(|_| Error::Encoding)
}

fn jpeg(
    image: RgbaImage<'_>,
    options: ImageOptions,
    output: &mut CappedOutput,
) -> Result<(), Error> {
    use jpeg_encoder::{ColorType, Encoder, SamplingFactor};

    let background = options.jpeg_background;
    let linear = srgb_to_linear_table();
    let mut rgb = Vec::with_capacity(image.pixels.len() / 4 * 3);
    for pixel in image.pixels.as_chunks::<4>().0 {
        match pixel[3] {
            255 => rgb.extend_from_slice(&pixel[..3]),
            0 => rgb.extend_from_slice(&background),
            alpha => {
                let weight = f32::from(alpha) / 255.0;
                for (foreground, background) in pixel[..3].iter().copied().zip(background) {
                    let light = linear[foreground as usize] * weight
                        + linear[background as usize] * (1.0 - weight);
                    rgb.push(linear_to_srgb(light));
                }
            }
        }
    }
    let mut encoder = Encoder::new(output, options.quality);
    // Keep chroma detail in high-quality UI captures. Lower qualities prioritize size.
    encoder.set_sampling_factor(if options.quality >= 85 {
        SamplingFactor::F_1_1
    } else {
        SamplingFactor::F_2_2
    });
    let srgb = moxcms::ColorProfile::new_srgb()
        .encode()
        .map_err(|_| Error::Encoding)?;
    encoder
        .add_icc_profile(&srgb)
        .map_err(|_| Error::Encoding)?;
    encoder
        .encode(
            &rgb,
            image.width as u16,
            image.height as u16,
            ColorType::Rgb,
        )
        .map_err(|_| Error::Encoding)
}

fn srgb_to_linear_table() -> [f32; 256] {
    std::array::from_fn(|i| {
        let s = i as f32 / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    })
}

fn linear_to_srgb(light: f32) -> u8 {
    let srgb = if light <= 0.0031308 {
        light * 12.92
    } else {
        1.055 * light.powf(1.0 / 2.4) - 0.055
    };
    (srgb * 255.0).round() as u8
}

struct CappedOutput {
    bytes: Vec<u8>,
    limit: usize,
    exceeded: bool,
}

impl CappedOutput {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
            exceeded: false,
        }
    }
}

impl Write for CappedOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            self.exceeded = true;
            return Err(io::Error::other("codec output exceeds limit"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
