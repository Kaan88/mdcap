use std::ops::Range;

use mdcap_proto::codec::{MAX_ANIMATION_MS, MAX_FRAMES};

use crate::{Error, RgbaImage, linear_to_srgb, srgb_to_linear_table};

const MIN_DELAY_MS: u64 = 11;

/// A decoded presentation frame. Timestamps must be strictly increasing.
#[derive(Debug, Clone, Copy)]
pub struct DecodedFrame<'a> {
    pub pts_ms: u64,
    pub image: RgbaImage<'a>,
}

#[derive(Debug, Clone)]
pub struct AnimationOptions {
    /// Half-open range on the frames' presentation timeline, at least 11 milliseconds.
    pub range_ms: Range<u64>,
    /// Cadence from the start of the range, 1–30 frames per second.
    pub fps: u8,
    /// Fit inside this box, preserving the aspect ratio and avoiding enlargement.
    pub max_width: u32,
    pub max_height: u32,
    pub quality: u8,
    pub lossless: bool,
    pub max_size: Option<u32>,
}

pub(crate) struct Plan {
    pub width: u32,
    pub height: u32,
    pub frames: Vec<(usize, u32)>,
}

pub(crate) fn plan(frames: &[DecodedFrame<'_>], options: &AnimationOptions) -> Result<Plan, Error> {
    let range = &options.range_ms;
    let duration = range
        .end
        .checked_sub(range.start)
        .ok_or(Error::InvalidInput)?;
    if duration < MIN_DELAY_MS
        || duration > u64::from(MAX_ANIMATION_MS)
        || !(1..=30).contains(&options.fps)
        || !(1..=100).contains(&options.quality)
        || options.max_width == 0
        || options.max_height == 0
        || options.max_size == Some(0)
        || frames
            .windows(2)
            .any(|pair| pair[0].pts_ms >= pair[1].pts_ms)
    {
        return Err(Error::InvalidInput);
    }

    // Sampling uses the frame visible at that instant, including a frame that
    // started before the range. Callers decoding a trim must supply that frame.
    let first = frames.partition_point(|frame| frame.pts_ms <= range.start);
    let mut index = first.checked_sub(1).ok_or(Error::InvalidInput)?;
    let source = frames[index].image;
    source.validate()?;
    let (width, height) = fit(source, options.max_width, options.max_height);
    let cadence = u64::from(options.fps);
    let mut selected: Vec<(usize, u32)> = Vec::new();
    for tick in 0..(duration * cadence).div_ceil(1000) {
        let offset = tick * 1000 / cadence;
        let end = ((tick + 1) * 1000 / cadence).min(duration);
        // Players may clamp 1–10 ms delays. Hold the previous frame through this tail.
        if end - offset < MIN_DELAY_MS {
            selected.last_mut().unwrap().1 += (end - offset) as u32;
            break;
        }
        while index + 1 < frames.len() && frames[index + 1].pts_ms <= range.start + offset {
            index += 1;
        }
        let delay = (end - offset) as u32;
        if let Some((previous, total)) = selected.last_mut()
            && *previous == index
        {
            *total += delay;
        } else {
            let image = frames[index].image;
            image.validate()?;
            if (image.width, image.height) != (source.width, source.height)
                || selected.len() == MAX_FRAMES as usize
            {
                return Err(Error::InvalidInput);
            }
            selected.push((index, delay));
        }
    }
    Ok(Plan {
        width,
        height,
        frames: selected,
    })
}

fn fit(source: RgbaImage<'_>, max_width: u32, max_height: u32) -> (u32, u32) {
    let w = source.width.min(max_width);
    let h = source.height.min(max_height);
    if w * source.height <= h * source.width {
        (w, (source.height * w / source.width).max(1))
    } else {
        ((source.width * h / source.height).max(1), h)
    }
}

/// Box downsample with alpha-weighted colour to avoid fringes at transparent edges.
pub(crate) fn scale(
    image: RgbaImage<'_>,
    width: u32,
    height: u32,
    output: &mut [u8],
    check: impl Fn() -> Result<(), Error>,
) -> Result<(), Error> {
    if (width, height) == (image.width, image.height) {
        output.copy_from_slice(image.pixels);
        return Ok(());
    }
    let linear = srgb_to_linear_table();
    for (y, row) in output.chunks_exact_mut(width as usize * 4).enumerate() {
        check()?;
        let y = y as u32;
        let top = y * image.height / height;
        let bottom = (y + 1) * image.height / height;
        for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let x = x as u32;
            let left = x * image.width / width;
            let right = (x + 1) * image.width / width;
            let mut sum = [0.0f64; 3];
            let mut alpha = 0u64;
            for sy in top..bottom {
                let start = ((sy * image.width + left) * 4) as usize;
                let end = start + (right - left) as usize * 4;
                for source in image.pixels[start..end].as_chunks::<4>().0 {
                    let a = u64::from(source[3]);
                    alpha += a;
                    for (total, channel) in sum.iter_mut().zip(&source[..3]) {
                        *total += f64::from(linear[*channel as usize]) * a as f64;
                    }
                }
            }
            let count = u64::from((bottom - top) * (right - left));
            pixel[3] = ((alpha + count / 2) / count) as u8;
            for (channel, total) in pixel[..3].iter_mut().zip(sum) {
                *channel = if alpha == 0 {
                    0
                } else {
                    linear_to_srgb((total / alpha as f64) as f32)
                };
            }
        }
    }
    Ok(())
}
