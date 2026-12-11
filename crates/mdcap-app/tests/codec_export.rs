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
        ImageFormat::Avif => {
            let decoded = avif_rust::decoder::decode_bytes(bytes).unwrap();
            assert_eq!((decoded.width, decoded.height), (W as usize, H as usize));
            decoded.rgba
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
    for format in [ImageFormat::WebP, ImageFormat::Avif, ImageFormat::JpegXl] {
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
    options.range_ms = 115..121;
    options.max_size = None;
    options.lossless = false;
    let bytes = encode_animated_webp(&frames, &options, &context).unwrap();
    let mut decoder = image_webp::WebPDecoder::new(Cursor::new(bytes)).unwrap();
    assert_eq!(decoder.read_frame(&mut pixels).unwrap(), 6);
    assert_color(&pixels[..4], &[16, 30, 230, 224], 5);
}
