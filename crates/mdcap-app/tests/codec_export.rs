#![cfg(windows)]

use std::io::Cursor;

use mdcap_codec::{
    AnimationOptions, DecodedFrame, EncodeContext, Error, RgbaImage, encode, encode_animated_webp,
    encode_with,
};
use mdcap_model::image_export::{ImageFormat, ImageOptions};

const W: u32 = 65;
const H: u32 = 49;
const COLORS: [[u8; 4]; 4] = [
    [230, 30, 70, 255],
    [35, 180, 95, 127],
    [110, 55, 221, 0],
    [20, 100, 220, 224],
];

fn samples() -> Vec<u8> {
    (0..H)
        .flat_map(|y| {
            (0..W).flat_map(move |x| COLORS[usize::from(y >= H / 2) * 2 + usize::from(x >= W / 2)])
        })
        .collect()
}

fn image(pixels: &[u8]) -> RgbaImage<'_> {
    RgbaImage {
        width: W,
        height: H,
        pixels,
    }
}

fn context() -> EncodeContext {
    EncodeContext::with_helper(env!("CARGO_BIN_EXE_mdcap-app").into())
}

fn assert_color(pixel: &[u8], expected: &[u8], tolerance: u8) {
    assert_eq!(pixel.len(), expected.len());
    for (&actual, &expected) in pixel.iter().zip(expected) {
        assert!(
            actual.abs_diff(expected) <= tolerance,
            "sample {actual}, expected {expected} (tolerance {tolerance})"
        );
    }
}

#[test]
fn jpeg_is_srgb_exif_free_and_flattens_against_the_requested_background() {
    let pixels = samples();
    let mut options = ImageOptions::for_format(ImageFormat::Jpeg);
    options.quality = 95;
    options.jpeg_background = [9, 50, 200];
    let bytes = encode(image(&pixels), options).unwrap();
    assert!(!bytes.windows(6).any(|part| part == b"Exif\0\0"));
    assert!(bytes.windows(12).any(|part| part == b"ICC_PROFILE\0"));

    let mut decoder = zune_jpeg::JpegDecoder::new(zune_core::bytestream::ZCursor::new(&bytes));
    let decoded = decoder.decode().unwrap();
    assert_eq!(decoder.dimensions(), Some((W as usize, H as usize)));
    for (x, y, expected) in [
        (10, 10, &COLORS[0][..3]),
        (54, 10, &[26, 136, 160]),
        (10, 36, &options.jpeg_background),
    ] {
        let offset = ((y * W + x) * 3) as usize;
        assert_color(&decoded[offset..offset + 3], expected, 5);
    }
    options.max_size = Some(bytes.len() as u32 - 1);
    assert!(matches!(
        encode(image(&pixels), options),
        Err(Error::SizeLimit)
    ));

    // Relative sanity check on detail, where JPEG quality has a meaningful size effect.
    let detail: Vec<u8> = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .flat_map(|(i, pixel)| {
            let noise = (i as u32).wrapping_mul(2_654_435_761).to_le_bytes();
            [noise[3], noise[2], noise[1], pixel[3]]
        })
        .collect();
    options.max_size = None;
    let high = encode(image(&detail), options).unwrap();
    options.quality = 35;
    let low = encode(image(&detail), options).unwrap();
    assert!(high.len() > low.len());
    assert!(
        options
            .estimated_size(W, H)
            .bytes()
            .abs_diff(low.len() as u64)
            < 2_000
    );
}

#[test]
fn png_round_trips_rgba_and_srgb() {
    let pixels = samples();
    let bytes = encode(image(&pixels), ImageOptions::default()).unwrap();
    let mut reader = png::Decoder::new(Cursor::new(bytes)).read_info().unwrap();
    assert_eq!(
        reader.info().srgb,
        Some(png::SrgbRenderingIntent::Perceptual)
    );
    assert_eq!((reader.info().width, reader.info().height), (W, H));
    let mut buffer = vec![0; reader.output_buffer_size().unwrap()];
    reader.next_frame(&mut buffer).unwrap();
    assert_eq!(buffer, pixels);
}

fn decode(format: ImageFormat, bytes: &[u8]) -> Vec<u8> {
    match format {
        ImageFormat::WebP => {
            let mut decoder = image_webp::WebPDecoder::new(Cursor::new(bytes)).unwrap();
            assert!(decoder.has_alpha());
            assert_eq!(decoder.dimensions(), (W, H));
            let mut pixels = vec![0; decoder.output_buffer_size().unwrap()];
            decoder.read_image(&mut pixels).unwrap();
            pixels
        }
        ImageFormat::JpegXl => {
            let image = jxl_oxide::JxlImage::builder().read(bytes).unwrap();
            assert_eq!((image.width(), image.height()), (W, H));
            assert_eq!(image.pixel_format(), jxl_oxide::PixelFormat::Rgba);
            let mut pixels = vec![0u8; (W * H * 4) as usize];
            assert_eq!(
                image
                    .render_frame(0)
                    .unwrap()
                    .stream()
                    .write_to_buffer(&mut pixels),
                pixels.len()
            );
            pixels
        }
        _ => unreachable!(),
    }
}

#[test]
fn helper_formats_round_trip_lossless_and_lossy_rgba() {
    let context = context();
    let pixels = samples();
    for format in [ImageFormat::WebP, ImageFormat::JpegXl] {
        let mut options = ImageOptions::for_format(format);
        options.lossless = true;
        let bytes = encode_with(image(&pixels), options, &context)
            .unwrap_or_else(|error| panic!("{format:?} lossless: {error}"));
        let decoded = decode(format, &bytes);
        if decoded != pixels {
            let (index, (actual, expected)) = decoded
                .iter()
                .zip(&pixels)
                .enumerate()
                .find(|(_, (a, b))| a != b)
                .unwrap();
            panic!("{format:?} lossless sample {index}: {actual}, expected {expected}");
        }

        options.lossless = false;
        options.quality = 92;
        let bytes = encode_with(image(&pixels), options, &context)
            .unwrap_or_else(|error| panic!("{format:?} lossy: {error}"));
        let decoded = decode(format, &bytes);
        assert_eq!(decoded.len(), pixels.len());
        for (actual, source) in decoded
            .as_chunks::<4>()
            .0
            .iter()
            .zip(pixels.as_chunks::<4>().0)
        {
            assert_eq!(actual[3], source[3], "{format:?} alpha");
        }
        for (x, y, color) in [
            (10, 10, COLORS[0]),
            (54, 10, COLORS[1]),
            (54, 36, COLORS[3]),
        ] {
            let offset = ((y * W + x) * 4) as usize;
            assert_color(&decoded[offset..offset + 3], &color[..3], 14);
        }
        options.max_size = Some(bytes.len() as u32 - 1);
        assert!(matches!(
            encode_with(image(&pixels), options, &context),
            Err(Error::SizeLimit)
        ));
    }
}

#[test]
fn animated_webp_decodes_selected_scaled_frames_with_trimmed_cadence_and_cap() {
    let red = [232, 20, 62, 255, 10, 80, 248, 0].repeat((W * H).div_ceil(2) as usize);
    let green = [16, 222, 50, 127].repeat((W * H) as usize);
    let blue = [16, 30, 230, 224].repeat((W * H) as usize);
    let frames = [
        DecodedFrame {
            pts_ms: 0,
            image: image(&red[..(W * H * 4) as usize]),
        },
        DecodedFrame {
            pts_ms: 52,
            image: image(&green),
        },
        DecodedFrame {
            pts_ms: 115,
            image: image(&blue),
        },
    ];
    let mut options = AnimationOptions {
        range_ms: 30..157,
        fps: 20,
        max_width: 32,
        max_height: 32,
        quality: 85,
        lossless: true,
        max_size: None,
    };
    let context = context();
    let bytes = encode_animated_webp(&frames, &options, &context).unwrap();
    let mut decoder = image_webp::WebPDecoder::new(Cursor::new(&bytes)).unwrap();
    assert!(decoder.is_animated());
    assert!(decoder.has_alpha());
    assert_eq!(decoder.dimensions(), (32, 24));
    assert_eq!(decoder.num_frames(), 3);
    let mut pixels = vec![0; decoder.output_buffer_size().unwrap()];
    for (duration, color) in [
        (50, [232, 20, 62, 128]),
        (50, [16, 222, 50, 127]),
        (27, [16, 30, 230, 224]),
    ] {
        assert_eq!(decoder.read_frame(&mut pixels).unwrap(), duration);
        assert_eq!(pixels[..4], color);
    }
    options.max_size = Some(bytes.len() as u32);
    assert_eq!(
        encode_animated_webp(&frames, &options, &context).unwrap(),
        bytes
    );
    options.max_size = Some(bytes.len() as u32 - 1);
    assert!(matches!(
        encode_animated_webp(&frames, &options, &context),
        Err(Error::SizeLimit)
    ));

    // A clipped final frame remains valid even when it is the only frame.
    options.range_ms = 115..126;
    options.max_size = None;
    options.lossless = false;
    let bytes = encode_animated_webp(&frames, &options, &context).unwrap();
    let mut decoder = image_webp::WebPDecoder::new(Cursor::new(bytes)).unwrap();
    assert_eq!(decoder.read_frame(&mut pixels).unwrap(), 11);
    assert_color(&pixels[..4], &[16, 30, 230, 224], 5);
}

fn strict_av1_dimensions(bytes: &[u8]) -> (u32, u32) {
    use rav1d::include::dav1d::{data::Dav1dData, dav1d::Dav1dSettings, picture::Dav1dPicture};
    use rav1d::src::lib::{
        dav1d_close, dav1d_data_create, dav1d_data_unref, dav1d_default_settings,
        dav1d_get_picture, dav1d_open, dav1d_picture_unref, dav1d_send_data,
    };
    use std::{mem::MaybeUninit, ptr::NonNull};

    // SAFETY: rav1d initializes the settings and owns the data allocation. Each
    // decoder, data and picture reference is released through the corresponding API.
    unsafe {
        let mut settings = MaybeUninit::<Dav1dSettings>::uninit();
        dav1d_default_settings(NonNull::from(&mut settings).cast());
        let mut settings = settings.assume_init();
        settings.n_threads = 4;
        settings.max_frame_delay = 1;
        settings.strict_std_compliance = 1;
        let mut ctx = None;
        assert_eq!(
            dav1d_open(
                Some(NonNull::from(&mut ctx)),
                Some(NonNull::from(&mut settings))
            )
            .0,
            0
        );
        let mut data = Dav1dData::default();
        let dst = dav1d_data_create(Some(NonNull::from(&mut data)), bytes.len());
        if dst.is_null() {
            dav1d_close(Some(NonNull::from(&mut ctx)));
            panic!("dav1d could not allocate the test bitstream");
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
        let sent = dav1d_send_data(ctx, Some(NonNull::from(&mut data)));
        dav1d_data_unref(Some(NonNull::from(&mut data)));
        let mut picture = Dav1dPicture::default();
        let decoded = dav1d_get_picture(ctx, Some(NonNull::from(&mut picture)));
        let geometry = (picture.p.w as u32, picture.p.h as u32);
        dav1d_picture_unref(Some(NonNull::from(&mut picture)));
        dav1d_close(Some(NonNull::from(&mut ctx)));
        assert_eq!(sent.0, 0, "strict dav1d rejected the AV1 item");
        assert_eq!(decoded.0, 0, "strict dav1d did not decode the AV1 item");
        geometry
    }
}

#[test]
fn dav1d_decodes_avif_color_and_alpha_at_wide_sizes() {
    use avif_decode::{Decoder, Image};

    let context = context();
    let options = ImageOptions::for_format(ImageFormat::Avif);
    for (width, height, grayscale, transparent, quality) in [
        (65, 49, false, true, 100),
        (79, 43, true, false, 85),
        (5120, 1440, true, true, 85),
        (7680, 2160, false, true, 85),
    ] {
        let colors = if grayscale {
            [[40; 3], [180; 3]]
        } else {
            [[230, 30, 70], [35, 180, 95]]
        };
        let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
        for y in 0..height {
            for x in 0..width {
                let color = colors[usize::from(x >= width / 2)];
                let alpha = if transparent && y >= height / 2 {
                    if x < width / 2 { 0 } else { 127 }
                } else {
                    255
                };
                pixels.extend([color[0], color[1], color[2], alpha]);
            }
        }
        let encoded = encode_with(
            RgbaImage {
                width,
                height,
                pixels: &pixels,
            },
            ImageOptions { quality, ..options },
            &context,
        )
        .unwrap_or_else(|error| panic!("{width}x{height} AVIF encode: {error}"));
        let items = avif_parse::read_avif(&mut &encoded[..]).unwrap();
        assert_eq!(strict_av1_dimensions(&items.primary_item), (width, height));
        assert_eq!(items.alpha_item.is_some(), transparent);
        if let Some(alpha) = items.alpha_item {
            assert_eq!(strict_av1_dimensions(&alpha), (width, height));
        }
        let decoded = Decoder::from_avif(&encoded)
            .unwrap()
            .to_image()
            .unwrap_or_else(|error| panic!("{width}x{height} dav1d decode: {error}"));
        let positions = [
            (width / 4, height / 4),
            (width / 4, height * 3 / 4),
            (width * 3 / 4, height * 3 / 4),
        ];
        match decoded {
            Image::Rgba8(img) if transparent => {
                assert_eq!(
                    (img.width(), img.height()),
                    (width as usize, height as usize)
                );
                let view = img.as_ref();
                for ((x, y), alpha) in positions.into_iter().zip([255, 0, 127]) {
                    let p = view[(x as usize, y as usize)];
                    assert_color(&[p.a], &[alpha], 4);
                    if alpha != 0 {
                        assert_color(&[p.r, p.g, p.b], &colors[usize::from(x >= width / 2)], 15);
                    }
                }
            }
            Image::Rgb8(img) if !transparent => {
                assert_eq!(
                    (img.width(), img.height()),
                    (width as usize, height as usize)
                );
                for (x, y) in positions {
                    let p = img.as_ref()[(x as usize, y as usize)];
                    assert_color(&[p.r, p.g, p.b], &colors[usize::from(x >= width / 2)], 8);
                }
            }
            Image::Gray8(img) if grayscale && !transparent => {
                assert_eq!(
                    (img.width(), img.height()),
                    (width as usize, height as usize)
                );
                for (x, y) in positions {
                    let gray = img.as_ref()[(x as usize, y as usize)].value();
                    assert_color(&[gray], &colors[usize::from(x >= width / 2)][..1], 8);
                }
            }
            _ => panic!("wrong decoded pixel format for {width}x{height}"),
        }
    }
}

#[test]
fn jpeg_xl_lossless_grayscale_preserves_hidden_gray_and_alpha() {
    use jxl_oxide::{JxlImage, PixelFormat};

    let context = context();
    let mut options = ImageOptions::for_format(ImageFormat::JpegXl);
    options.lossless = true;
    for transparent in [false, true] {
        let pixels: Vec<_> = (0..W * H)
            .flat_map(|index| {
                let gray = (index * 37 + 13) as u8;
                let alpha = if transparent {
                    [0, 39, 157, 255][index as usize % 4]
                } else {
                    255
                };
                [gray, gray, gray, alpha]
            })
            .collect();
        let bytes = encode_with(image(&pixels), options, &context).unwrap();
        let decoded = JxlImage::builder().read(bytes.as_slice()).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (W, H));
        let channels = match decoded.pixel_format() {
            PixelFormat::Graya => 2,
            PixelFormat::Gray if !transparent => 1,
            format => panic!("expected grayscale JPEG XL, got {format:?}"),
        };
        let mut gray = vec![0u8; (W * H) as usize * channels];
        let frame = decoded.render_frame(0).unwrap();
        assert_eq!(frame.stream().write_to_buffer(&mut gray), gray.len());
        for (sample, expected) in gray.chunks_exact(channels).zip(pixels.as_chunks::<4>().0) {
            assert_eq!(
                [
                    sample[0],
                    sample[0],
                    sample[0],
                    sample.get(1).copied().unwrap_or(255)
                ],
                *expected
            );
        }
    }
}

#[test]
fn jpeg_xl_lossless_keeps_hidden_rgb_across_image_sizes() {
    let context = context();
    let mut options = ImageOptions::for_format(ImageFormat::JpegXl);
    options.lossless = true;
    for (width, height) in [(1u32, 1u32), (257, 17), (5120, 141), (7680, 257)] {
        let pixels: Vec<u8> = (0..width * height)
            .flat_map(|index| {
                let [r, g, b, _] = index.wrapping_mul(2_654_435_761).to_le_bytes();
                [
                    r ^ 137,
                    g ^ 29,
                    b ^ 221,
                    if index % 5 == 0 { 0 } else { 183 },
                ]
            })
            .collect();
        let bytes = encode_with(
            RgbaImage {
                width,
                height,
                pixels: &pixels,
            },
            options,
            &context,
        )
        .unwrap_or_else(|error| panic!("{width}x{height} JPEG XL encode: {error}"));
        let image = jxl_oxide::JxlImage::builder().read(&bytes[..]).unwrap();
        assert_eq!((image.width(), image.height()), (width, height));
        assert_eq!(image.pixel_format(), jxl_oxide::PixelFormat::Rgba);
        let mut decoded = vec![0u8; pixels.len()];
        let count = image
            .render_frame(0)
            .unwrap()
            .stream()
            .write_to_buffer(&mut decoded);
        assert_eq!(count, pixels.len());
        assert!(
            decoded == pixels,
            "lossless RGBA changed at {width}x{height}"
        );
    }
}

#[test]
fn animated_webp_scales_in_linear_light_and_merges_one_millisecond_tail() {
    let first = [0, 0, 0, 255, 255, 255, 255, 255];
    let second = [0, 0, 0, 255, 255, 255, 255, 127];
    let discard_tail = [255, 0, 0, 255, 255, 0, 0, 255];
    let frames =
        [(0, &first), (33, &second), (100, &discard_tail)].map(|(pts_ms, pixels)| DecodedFrame {
            pts_ms,
            image: RgbaImage {
                width: 2,
                height: 1,
                pixels,
            },
        });
    let context = context();
    let mut options = AnimationOptions {
        range_ms: 0..101,
        fps: 30,
        max_width: 1,
        max_height: 1,
        quality: 85,
        lossless: true,
        max_size: None,
    };
    let bytes = encode_animated_webp(&frames, &options, &context).unwrap();
    let mut decoder = image_webp::WebPDecoder::new(Cursor::new(bytes)).unwrap();
    assert_eq!(decoder.num_frames(), 2);
    let mut pixel = [0; 4];
    assert_eq!(decoder.read_frame(&mut pixel).unwrap(), 33);
    assert_eq!(pixel, [188, 188, 188, 255]);
    assert_eq!(decoder.read_frame(&mut pixel).unwrap(), 68);
    assert_eq!(pixel, [156, 156, 156, 191]);
    options.range_ms = 0..10;
    assert!(matches!(
        encode_animated_webp(&frames, &options, &context),
        Err(Error::InvalidInput)
    ));
}
