use std::{io::Write, mem::MaybeUninit};

use libwebp_sys::{
    WEBP_ENCODER_ABI_VERSION, WEBP_PRESET_DEFAULT, WebPConfig, WebPConfigInitInternal,
    WebPConfigLosslessPreset, WebPEncode, WebPPicture, WebPPictureFree, WebPPictureImportRGBA,
    WebPPictureInitInternal,
};

use super::{Failure, MAX_ANIMATION_MS, Request, codec};
use crate::{CappedOutput, RgbaImage};

struct Picture(WebPPicture);

impl Drop for Picture {
    fn drop(&mut self) {
        // SAFETY: this picture was initialized once by libwebp.
        unsafe { WebPPictureFree(&mut self.0) };
    }
}

extern "C" fn write_webp(data: *const u8, len: usize, picture: *const WebPPicture) -> i32 {
    if len == 0 {
        return 1;
    }
    // SAFETY: libwebp supplies the live picture and a nonempty chunk. The
    // synchronous encoder calls this on one thread with our CappedOutput pointer.
    let output = unsafe { &mut *(*picture).custom_ptr.cast::<CappedOutput>() };
    let bytes = unsafe { std::slice::from_raw_parts(data, len) };
    i32::from(output.write_all(bytes).is_ok())
}

pub(super) fn still(
    image: RgbaImage<'_>,
    request: Request,
    cap: usize,
) -> Result<Vec<u8>, Failure> {
    let mut config = MaybeUninit::<WebPConfig>::uninit();
    let mut picture = MaybeUninit::<WebPPicture>::uninit();
    let mut output = CappedOutput::new(cap);
    // SAFETY: libwebp initializes both structures on success. Dimensions and
    // stride are bounded and the RGBA slice holds the full image. The picture is
    // owned until the synchronous encode returns and its allocations are freed.
    unsafe {
        if WebPConfigInitInternal(
            config.as_mut_ptr(),
            WEBP_PRESET_DEFAULT,
            f32::from(request.quality),
            WEBP_ENCODER_ABI_VERSION,
        ) == 0
            || WebPPictureInitInternal(picture.as_mut_ptr(), WEBP_ENCODER_ABI_VERSION) == 0
        {
            return Err(Failure::Encoding);
        }
        let mut config = config.assume_init();
        let mut picture = Picture(picture.assume_init());
        if request.lossless {
            if WebPConfigLosslessPreset(&mut config, 3) == 0 {
                return Err(Failure::Encoding);
            }
            config.exact = 1;
        } else {
            config.use_sharp_yuv = 1;
            config.alpha_quality = 100;
        }
        picture.0.use_argb = 1;
        picture.0.width = image.width as i32;
        picture.0.height = image.height as i32;
        picture.0.writer = Some(write_webp);
        picture.0.custom_ptr = (&mut output as *mut CappedOutput).cast();
        if WebPPictureImportRGBA(
            &mut picture.0,
            image.pixels.as_ptr(),
            image.width as i32 * 4,
        ) == 0
            || WebPEncode(&config, &mut picture.0) == 0
        {
            return Err(if output.exceeded {
                Failure::SizeLimit
            } else {
                Failure::Encoding
            });
        }
    }
    Ok(output.bytes)
}

pub(super) fn animation(request: Request, input: &[u8]) -> Result<Vec<u8>, Failure> {
    let cap = request.max_output as usize;
    let stride = codec::rgba_len(request.width, request.height).unwrap() as usize + 4;
    let frames = input.chunks_exact(stride);
    let mut duration = 0u32;
    for frame in frames.clone() {
        let delay = u32::from_le_bytes(frame[..4].try_into().unwrap());
        if delay == 0 || delay > MAX_ANIMATION_MS - duration {
            return Err(Failure::InvalidInput);
        }
        duration += delay;
    }

    // RIFF, extended canvas and infinite loop with transparent background.
    let mut out = Vec::from(*b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\x02\0\0\0");
    out.extend_from_slice(&u24(request.width - 1));
    out.extend_from_slice(&u24(request.height - 1));
    out.extend_from_slice(b"ANIM\x06\0\0\0\0\0\0\0\0\0");
    for frame in frames {
        let remaining = cap.checked_sub(out.len()).ok_or(Failure::SizeLimit)?;
        if remaining <= 24 {
            return Err(Failure::SizeLimit);
        }
        let delay = u32::from_le_bytes(frame[..4].try_into().unwrap());
        let image = RgbaImage {
            width: request.width,
            height: request.height,
            pixels: &frame[4..],
        };
        let encoded = still(image, request, remaining + 30)?;
        let chunks = image_chunks(&encoded)?;
        if chunks.len() + 24 > remaining {
            return Err(Failure::SizeLimit);
        }
        if image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel[3] != 255)
        {
            out[20] |= 0x10; // VP8X alpha flag
        }
        out.extend_from_slice(b"ANMF");
        out.extend_from_slice(&((chunks.len() + 16) as u32).to_le_bytes());
        out.extend_from_slice(&[0; 6]); // top-left offset
        out.extend_from_slice(&u24(request.width - 1));
        out.extend_from_slice(&u24(request.height - 1));
        out.extend_from_slice(&u24(delay));
        out.push(2); // replace the full previous canvas
        out.extend_from_slice(chunks);
    }
    let size = out.len() as u32 - 8;
    out[4..8].copy_from_slice(&size.to_le_bytes());
    Ok(out)
}

fn u24(value: u32) -> [u8; 3] {
    let [a, b, c, _] = value.to_le_bytes();
    [a, b, c]
}

/// libwebp emits a simple VP8/VP8L file or an extended VP8X + ALPH + VP8 file.
/// ANMF embeds the padded image chunks without their outer RIFF and VP8X headers.
fn image_chunks(encoded: &[u8]) -> Result<&[u8], Failure> {
    if encoded.len() < 20 || &encoded[..4] != b"RIFF" || &encoded[8..12] != b"WEBP" {
        return Err(Failure::Encoding);
    }
    match &encoded[12..16] {
        b"VP8 " | b"VP8L" => Ok(&encoded[12..]),
        b"VP8X" if encoded.get(30..34) == Some(b"ALPH") => Ok(&encoded[30..]),
        _ => Err(Failure::Encoding),
    }
}
