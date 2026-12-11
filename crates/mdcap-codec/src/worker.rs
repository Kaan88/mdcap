use std::io;

use mdcap_proto::codec::{self, Codec, Failure, MAX_ANIMATION_MS, Request};

use crate::{RgbaImage, process::View};

mod avif_properties;
mod verify;
#[allow(unsafe_code)]
mod webp;

/// Serve one request on the codec role's inherited pipes.
pub fn run_worker() -> i32 {
    let request = match Request::read(io::stdin().lock()) {
        Ok(request) => request,
        Err(_) => return mdcap_proto::exit::BAD_ARGUMENTS,
    };
    let result = match View::from_request(request) {
        Ok(section) => export(request, section.bytes(), encode),
        Err(_) => Err(Failure::InvalidInput),
    };
    match codec::write_reply(
        io::stdout().lock(),
        result.as_deref().map_err(|error| *error),
    ) {
        Ok(()) => mdcap_proto::exit::OK,
        Err(_) => mdcap_proto::exit::BAD_ARGUMENTS,
    }
}

fn export(
    request: Request,
    source: &[u8],
    encode: impl FnOnce(Request, &[u8]) -> Result<Vec<u8>, Failure>,
) -> Result<Vec<u8>, Failure> {
    let bytes = encode(request, source)?;
    verify::output(request, &bytes, source)?;
    Ok(bytes)
}

fn encode(request: Request, input: &[u8]) -> Result<Vec<u8>, Failure> {
    if request.codec == Codec::AnimatedWebP {
        return webp::animation(request, input);
    }
    if input[..4] != [0; 4] {
        return Err(Failure::InvalidInput);
    }
    let image = RgbaImage {
        width: request.width,
        height: request.height,
        pixels: &input[4..],
    };
    let bytes = match request.codec {
        Codec::WebP => return webp::still(image, request, request.max_output as usize),
        Codec::Avif => avif(image, request)?,
        Codec::JpegXl => jxl(image, request)?,
        Codec::AnimatedWebP => unreachable!("handled above"),
    };
    if bytes.len() > request.max_output as usize {
        Err(Failure::SizeLimit)
    } else {
        Ok(bytes)
    }
}

fn avif(image: RgbaImage<'_>, request: Request) -> Result<Vec<u8>, Failure> {
    let pixels: Vec<_> = image
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&[r, g, b, a]| ravif::RGBA8::new(r, g, b, a))
        .collect();
    // This entry point consumes SDR RGBA8. ravif also accepts native 10-bit
    // planes. HDR export will need its own input contract and colour signaling.
    ravif::Encoder::new()
        .with_bit_depth(ravif::BitDepth::Eight)
        .with_quality(f32::from(request.quality))
        .with_alpha_quality(100.0)
        .with_alpha_color_mode(ravif::AlphaColorMode::UnassociatedDirty)
        .with_speed(10)
        .with_num_threads(Some(4))
        .encode_rgba(ravif::Img::new(
            &pixels[..],
            image.width as usize,
            image.height as usize,
        ))
        .map(|encoded| encoded.avif_file)
        .map_err(|_| Failure::Encoding)
}

fn jxl(image: RgbaImage<'_>, request: Request) -> Result<Vec<u8>, Failure> {
    let options = jixel::EncodeConfig::default()
        .with_quality(f32::from(request.quality))
        .with_lossless(request.lossless)
        .with_fill_invisible(!request.lossless)
        .with_alpha_distance(0.0)
        .with_speed(jixel::Speed::Fast)
        .with_num_threads(2);
    jixel::encode_image_with_alpha(
        image.pixels,
        image.width as usize,
        image.height as usize,
        &options,
    )
    .map_err(|_| Failure::Encoding)
}
