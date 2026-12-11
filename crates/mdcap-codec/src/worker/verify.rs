//! Independent decoders run here, inside the worker's job and shared deadline.

use std::io::Cursor;

use image_webp::{LoopCount, WebPDecoder};
use jxl_oxide::{AllocTracker, JxlImage, PixelFormat};
use mdcap_proto::codec::{Codec, Failure, Request, rgba_len};

const DECODE_MEMORY: usize = 512 * 1024 * 1024;

pub(super) fn output(request: Request, bytes: &[u8], input: &[u8]) -> Result<(), Failure> {
    crate::validate_output::check(request, bytes).map_err(|_| Failure::Encoding)?;
    let stride = rgba_len(request.width, request.height).ok_or(Failure::InvalidInput)? as usize + 4;
    if input.len() != stride * request.frames as usize {
        return Err(Failure::InvalidInput);
    }
    let frames = input.chunks_exact(stride);
    let transparent = frames.clone().any(|frame| has_transparency(&frame[4..]));
    match request.codec {
        Codec::WebP | Codec::AnimatedWebP => webp(request, bytes, frames, transparent),
        Codec::JpegXl => jxl(request, bytes, &input[4..], transparent),
        Codec::Avif => avif(request, bytes, transparent),
    }
    .ok_or(Failure::Encoding)
}

fn has_transparency(rgba: &[u8]) -> bool {
    rgba.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 255)
}

fn webp(
    request: Request,
    bytes: &[u8],
    frames: std::slice::ChunksExact<'_, u8>,
    transparent: bool,
) -> Option<()> {
    let mut decoder = WebPDecoder::new(Cursor::new(bytes)).ok()?;
    let animated = request.codec == Codec::AnimatedWebP;
    if decoder.dimensions() != (request.width, request.height)
        || decoder.is_animated() != animated
        || (transparent && !decoder.has_alpha())
        || (animated
            && (decoder.num_frames() != request.frames
                || !matches!(decoder.loop_count(), LoopCount::Forever)))
    {
        return None;
    }
    decoder.set_memory_limit(DECODE_MEMORY);
    let mut decoded = vec![0; decoder.output_buffer_size()?];
    let channels = if decoder.has_alpha() { 4 } else { 3 };
    for frame in frames {
        if animated {
            let delay = u32::from_le_bytes(frame[..4].try_into().ok()?);
            if decoder.read_frame(&mut decoded).ok()? != delay {
                return None;
            }
        } else {
            decoder.read_image(&mut decoded).ok()?;
        }
        if request.lossless && !matches_pixels(&decoded, &frame[4..], channels) {
            return None;
        }
    }
    Some(())
}

fn matches_pixels(decoded: &[u8], expected: &[u8], channels: usize) -> bool {
    if channels == 4 {
        decoded == expected
    } else {
        let (rgb, extra) = decoded.as_chunks::<3>();
        let rgba = expected.as_chunks::<4>().0;
        extra.is_empty()
            && rgb.len() == rgba.len()
            && rgb
                .iter()
                .zip(rgba)
                .all(|(decoded, expected)| expected[3] == 255 && decoded[..] == expected[..3])
    }
}

fn jxl(request: Request, bytes: &[u8], expected: &[u8], transparent: bool) -> Option<()> {
    let image = JxlImage::builder()
        .alloc_tracker(AllocTracker::with_limit(DECODE_MEMORY))
        .read(bytes)
        .ok()?;
    if (image.width(), image.height()) != (request.width, request.height)
        || !image.is_loading_done()
        || image.num_loaded_keyframes() != 1
    {
        return None;
    }
    let channels = match image.pixel_format() {
        PixelFormat::Rgba => 4,
        PixelFormat::Rgb if !transparent => 3,
        _ => return None,
    };
    let rendered = image.render_frame(0).ok()?;
    let mut stream = rendered.stream();
    if stream.channels() as usize != channels {
        return None;
    }
    let mut buffer = [0u8; 4096];
    for pixels in expected.chunks(4096) {
        let count = pixels.len() / 4 * channels;
        let decoded = &mut buffer[..count];
        if stream.write_to_buffer(decoded) != count
            || (request.lossless && !matches_pixels(decoded, pixels, channels))
        {
            return None;
        }
    }
    (stream.write_to_buffer(&mut buffer) == 0).then_some(())
}

fn avif(request: Request, bytes: &[u8], transparent: bool) -> Option<()> {
    let items = avif_parse::read_avif(&mut &bytes[..]).ok()?;
    if items.alpha_item.is_some() != transparent || items.premultiplied_alpha {
        return None;
    }
    av1(request, &items.primary_item)?;
    if let Some(alpha) = items.alpha_item {
        av1(request, &alpha)?;
    }
    Some(())
}

#[allow(unsafe_code)]
fn av1(request: Request, bytes: &[u8]) -> Option<()> {
    use rav1d::include::dav1d::{data::Dav1dData, dav1d::Dav1dSettings, picture::Dav1dPicture};
    use rav1d::src::lib::{
        dav1d_close, dav1d_data_create, dav1d_data_unref, dav1d_default_settings,
        dav1d_get_picture, dav1d_open, dav1d_picture_unref, dav1d_send_data,
    };
    use std::{mem::MaybeUninit, ptr::NonNull};

    if bytes.is_empty() {
        return None;
    }
    // SAFETY: dav1d initializes the settings. Its context, data allocation and
    // picture stay within this block and are released through their owning API.
    unsafe {
        let mut settings = MaybeUninit::<Dav1dSettings>::uninit();
        dav1d_default_settings(NonNull::from(&mut settings).cast());
        let mut settings = settings.assume_init();
        settings.n_threads = 2;
        settings.max_frame_delay = 1;
        settings.frame_size_limit = request.width * request.height;
        settings.strict_std_compliance = 1;
        let mut ctx = None;
        if dav1d_open(
            Some(NonNull::from(&mut ctx)),
            Some(NonNull::from(&mut settings)),
        )
        .0 != 0
        {
            return None;
        }
        let mut data = Dav1dData::default();
        let dst = dav1d_data_create(Some(NonNull::from(&mut data)), bytes.len());
        if dst.is_null() {
            dav1d_close(Some(NonNull::from(&mut ctx)));
            return None;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
        let sent = dav1d_send_data(ctx, Some(NonNull::from(&mut data)));
        dav1d_data_unref(Some(NonNull::from(&mut data)));
        let mut picture = Dav1dPicture::default();
        let decoded = dav1d_get_picture(ctx, Some(NonNull::from(&mut picture)));
        let matches = picture.p.w as u32 == request.width
            && picture.p.h as u32 == request.height
            && picture.p.bpc == 8;
        dav1d_picture_unref(Some(NonNull::from(&mut picture)));
        dav1d_close(Some(NonNull::from(&mut ctx)));
        (sent.0 == 0 && decoded.0 == 0 && matches).then_some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quality_one_hundred_avif_decodes_both_items() {
        let request = Request {
            codec: Codec::Avif,
            quality: 100,
            lossless: false,
            width: 32,
            height: 32,
            frames: 1,
            max_output: 4096,
            section: 1,
        };
        let mut source = vec![0; request.input_len().unwrap()];
        for pixel in source[4..].as_chunks_mut::<4>().0 {
            *pixel = [90, 20, 220, 127];
        }
        let bytes = super::super::encode(request, &source).unwrap();
        output(request, &bytes, &source).unwrap();
    }

    #[test]
    fn verifier_rejects_plausible_truncation_wrong_dimensions_and_changed_pixels() {
        let request = Request {
            codec: Codec::JpegXl,
            quality: 90,
            lossless: true,
            width: 2,
            height: 1,
            frames: 1,
            max_output: 4096,
            section: 1,
        };
        let mut input = vec![0, 0, 0, 0, 10, 20, 30, 0, 30, 40, 50, 255];
        let output_bytes = super::super::encode(request, &input).unwrap();
        output(request, &output_bytes, &input).unwrap();
        let truncated = &output_bytes[..output_bytes.len() - 1];
        assert!(crate::validate_output::check(request, truncated).is_ok());
        assert!(output(request, truncated, &input).is_err());
        assert!(
            output(
                Request {
                    width: 1,
                    height: 2,
                    ..request
                },
                &output_bytes,
                &input
            )
            .is_err()
        );
        input[4] ^= 1;
        assert!(output(request, &output_bytes, &input).is_err());
    }
}
