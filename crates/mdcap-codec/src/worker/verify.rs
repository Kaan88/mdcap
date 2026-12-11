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
    let format = if decoder.has_alpha() {
        PixelFormat::Rgba
    } else {
        PixelFormat::Rgb
    };
    for frame in frames {
        if animated {
            let delay = u32::from_le_bytes(frame[..4].try_into().ok()?);
            if decoder.read_frame(&mut decoded).ok()? != delay {
                return None;
            }
        } else {
            decoder.read_image(&mut decoded).ok()?;
        }
        if !matches_pixels(&decoded, &frame[4..], format, request.lossless) {
            return None;
        }
    }
    Some(())
}

fn matches_pixels(decoded: &[u8], expected: &[u8], format: PixelFormat, lossless: bool) -> bool {
    let (colors, has_alpha) = match format {
        PixelFormat::Gray => (1, false),
        PixelFormat::Graya => (1, true),
        PixelFormat::Rgb => (3, false),
        PixelFormat::Rgba => (3, true),
        _ => return false,
    };
    if lossless && format == PixelFormat::Rgba {
        return decoded == expected;
    }
    let channels = colors + usize::from(has_alpha);
    let rgba = expected.as_chunks::<4>().0;
    if decoded.len() != channels * rgba.len() {
        return false;
    }
    // Both encoders store lossless alpha, including at lossy colour settings.
    decoded
        .chunks_exact(channels)
        .zip(rgba)
        .all(|(pixel, source)| {
            pixel.get(colors).copied().unwrap_or(255) == source[3]
                && (!lossless
                    || if colors == 1 {
                        source[..3] == [pixel[0]; 3]
                    } else {
                        source[..3] == pixel[..3]
                    })
        })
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
    let format = image.pixel_format();
    let channels = match format {
        PixelFormat::Gray if !transparent => 1,
        PixelFormat::Graya => 2,
        PixelFormat::Rgb if !transparent => 3,
        PixelFormat::Rgba => 4,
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
            || !matches_pixels(decoded, pixels, format, request.lossless)
        {
            return None;
        }
    }
    (stream.write_to_buffer(&mut buffer) == 0).then_some(())
}

fn avif(request: Request, bytes: &[u8], transparent: bool) -> Option<()> {
    let (primary, alpha) = super::avif_properties::items(bytes, transparent)?;
    let items = avif_parse::read_avif(&mut &bytes[..]).ok()?;
    if items.alpha_item.is_some() != transparent || items.premultiplied_alpha {
        return None;
    }
    av1(request, &items.primary_item, primary, false)?;
    if let Some(alpha_bytes) = items.alpha_item {
        av1(request, &alpha_bytes, alpha?, true)?;
    }
    Some(())
}

#[allow(unsafe_code)]
fn av1(
    request: Request,
    bytes: &[u8],
    item: super::avif_properties::Item,
    alpha: bool,
) -> Option<()> {
    use rav1d::include::dav1d::{data::Dav1dData, dav1d::Dav1dSettings, picture::Dav1dPicture};
    use rav1d::src::lib::{
        dav1d_close, dav1d_data_create, dav1d_data_unref, dav1d_default_settings,
        dav1d_get_picture, dav1d_open, dav1d_picture_unref, dav1d_send_data,
    };
    use std::{mem::MaybeUninit, ptr::NonNull};

    if bytes.is_empty() || item.dimensions != (request.width, request.height) {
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
        let matches = sent.0 == 0
            && decoded.0 == 0
            && picture.p.w as u32 == request.width
            && picture.p.h as u32 == request.height
            && picture.p.bpc == 8
            && picture.p.bpc == i32::from(item.depth)
            && picture.seq_hdr.is_some_and(|header| {
                // The returned header remains owned by the live picture.
                let header = header.as_ref();
                header.monochrome == u8::from(alpha) && av1_config(header) == Some(item.config)
            });
        dav1d_picture_unref(Some(NonNull::from(&mut picture)));
        dav1d_close(Some(NonNull::from(&mut ctx)));
        matches.then_some(())
    }
}

fn av1_config(header: &rav1d::include::dav1d::headers::Dav1dSequenceHeader) -> Option<[u8; 4]> {
    if header.num_operating_points == 0 {
        return None;
    }
    let op = header.operating_points[0];
    // rav1d stores the raw three high bits in a reduced still-picture header.
    // For a full header it stores the corresponding major level, starting at 2.
    let major = if header.reduced_still_picture_header != 0 {
        op.major_level
    } else {
        op.major_level.checked_sub(2)?
    };
    let level = (major << 2) | op.minor_level;
    let flags = (op.tier << 7)
        | (u8::from(header.hbd != 0) << 6)
        | (u8::from(header.hbd == 2) << 5)
        | (header.monochrome << 4)
        | (header.ss_hor << 3)
        | (header.ss_ver << 2)
        | header.chr as u8;
    Some([0x81, (header.profile << 5) | level, flags, 0])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(codec: Codec, frames: u32) -> (Request, Vec<u8>) {
        let request = Request {
            codec,
            quality: 85,
            lossless: false,
            width: 32,
            height: 32,
            frames,
            max_output: 128 * 1024,
            section: 1,
        };
        let mut input = vec![0; request.input_len().unwrap()];
        let stride = 32 * 32 * 4 + 4;
        for (index, frame) in input.chunks_exact_mut(stride).enumerate() {
            if frames > 1 {
                frame[..4].copy_from_slice(&40u32.to_le_bytes());
            }
            for pixel in frame[4..].as_chunks_mut::<4>().0 {
                *pixel = [30, 80, 160, if index == 0 { 72 } else { 222 }];
            }
        }
        (request, input)
    }

    #[test]
    fn export_rejects_avif_with_inconsistent_item_properties_and_valid_av1() {
        use super::super::{encode, export};

        let (request, input) = source(Codec::Avif, 1);
        let valid = export(request, &input, encode).unwrap();
        let mdat = valid.windows(4).position(|tag| tag == b"mdat").unwrap();
        for (tag, occurrence, offset, count, mask) in [
            (b"ispe", 0, 11, 1, 1), // shared spatial extent
            (b"av1C", 0, 1, 1, 1),  // primary level
            (b"av1C", 1, 2, 1, 16), // auxiliary monochrome flag
            (b"pixi", 0, 4, 1, 2),  // primary channel count
            (b"pixi", 0, 5, 3, 2),  // primary channel depth
            (b"pixi", 1, 4, 1, 2),  // auxiliary channel count
            (b"pixi", 1, 5, 1, 2),  // auxiliary channel depth
            (b"pixi", 1, 3, 1, 1),  // unsupported full-box flags
        ] {
            let property = valid
                .windows(4)
                .enumerate()
                .filter(|(_, label)| label == tag)
                .nth(occurrence)
                .unwrap()
                .0
                + 4;
            let mut invalid = valid.clone();
            for byte in &mut invalid[property + offset..][..count] {
                *byte ^= mask;
            }
            assert_eq!(invalid[mdat..], valid[mdat..]);
            assert_eq!(
                export(request, &input, |_, _| Ok(invalid)),
                Err(Failure::Encoding)
            );
        }
        let mut missing = valid.clone();
        let pixi = missing.windows(4).position(|tag| tag == b"pixi").unwrap();
        missing[pixi..pixi + 4].copy_from_slice(b"test");
        assert_eq!(
            export(request, &input, |_, _| Ok(missing)),
            Err(Failure::Encoding)
        );
    }

    #[test]
    fn export_rejects_an_unknown_property_only_when_it_is_essential() {
        use super::super::export;

        let (request, input) = source(Codec::Avif, 1);
        let pixels = vec![ravif::RGBA8::new(30, 80, 160, 72); 32 * 32];
        // RGB emits an optional colr property. Reuse its slot without touching the AV1 data.
        let mut bytes = ravif::Encoder::new()
            .with_bit_depth(ravif::BitDepth::Eight)
            .with_internal_color_model(ravif::ColorModel::RGB)
            .with_speed(10)
            .with_num_threads(Some(1))
            .encode_rgba(ravif::Img::new(&pixels, 32, 32))
            .unwrap()
            .avif_file;
        let colr = bytes.windows(4).position(|tag| tag == b"colr").unwrap();
        bytes[colr..colr + 4].copy_from_slice(b"test");
        export(request, &input, |_, _| Ok(bytes.clone())).unwrap();

        let ipma = bytes.windows(4).position(|tag| tag == b"ipma").unwrap() + 4;
        // Skip the full-box header, entry count and primary item ID.
        let association_count = ipma + 4 + 4 + 2;
        assert_eq!(bytes[association_count], 4);
        bytes[association_count + 4] |= 0x80;
        assert_eq!(
            export(request, &input, |_, _| Ok(bytes)),
            Err(Failure::Encoding)
        );
    }

    #[test]
    fn export_checks_exact_alpha_even_with_lossy_rgb_and_on_later_animation_frames() {
        use super::super::{encode, export};

        for (codec, frames) in [
            (Codec::WebP, 1),
            (Codec::JpegXl, 1),
            (Codec::AnimatedWebP, 2),
        ] {
            let (request, input) = source(codec, frames);
            export(request, &input, encode).unwrap();
            let mut altered = input.clone();
            // Change only one alpha byte in the last frame. Alpha is coded losslessly.
            *altered.last_mut().unwrap() ^= 1;
            let wrong_alpha = encode(request, &altered).unwrap();
            assert_eq!(
                export(request, &input, |_, _| Ok(wrong_alpha)),
                Err(Failure::Encoding)
            );
        }
    }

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
