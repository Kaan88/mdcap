//! The mouse pointer as an object of its own.
//!
//! The pointer is never in the captured pixels: `pointer.png` keeps its picture and `meta.txt`
//! its place. Showing it adds an object that carries that picture, so it moves, goes away and
//! reaches every output like any other mark, and the original stays without it. The object
//! holds the pixels themselves and not the name of the file, because the digest that the
//! journal keeps of an object file then covers them too.
use std::{fmt::Write as _, io, sync::Arc};

use mdcap_model::geom::{Pt, Rect};
use mdshared_text::image::{self, Image};

use super::{Geometry, Object, Point, invalid};
use crate::history::{ScreenshotSource, bounded_asset, field};

/// The largest pointer there is a picture of, as the capture reads it.
const MAX_SIDE: u32 = 512;
/// More than a PNG of the largest pointer can take.
const MAX_PNG: usize = 1_200_000;

/// A pointer's pixels and the text they are saved as. The text is kept so that an object
/// file that was read is written again byte for byte.
#[derive(Debug, PartialEq, Eq)]
pub struct Sprite {
    width: i32,
    height: i32,
    /// Straight RGBA, top-down.
    rgba: Vec<u8>,
    /// The PNG of those pixels, in hexadecimal.
    text: String,
}

impl Sprite {
    pub fn new(picture: &Image) -> io::Result<Self> {
        if !(1..=MAX_SIDE).contains(&picture.width) || !(1..=MAX_SIDE).contains(&picture.height) {
            return Err(invalid("the pointer's picture has an impossible size"));
        }
        let png = image::encode_png(picture);
        if png.len() > MAX_PNG {
            return Err(invalid("the pointer's picture is too large"));
        }
        let mut text = String::with_capacity(png.len() * 2);
        for byte in png {
            let _ = write!(text, "{byte:02x}");
        }
        Ok(Self {
            width: picture.width as i32,
            height: picture.height as i32,
            rgba: picture.rgba.clone(),
            text,
        })
    }

    pub(super) fn parse(text: &str) -> Option<Self> {
        if text.len() > MAX_PNG * 2 {
            return None;
        }
        let digit = |byte: u8| (byte as char).to_digit(16);
        let (pairs, []) = text.as_bytes().as_chunks::<2>() else {
            return None;
        };
        let png: Vec<u8> = pairs
            .iter()
            .map(|&[high, low]| Some((digit(high)? * 16 + digit(low)?) as u8))
            .collect::<Option<_>>()?;
        let limits = image::Limits::new(MAX_SIDE, u64::from(MAX_SIDE) * u64::from(MAX_SIDE));
        let picture = image::decode(&png, limits).ok()?;
        Some(Self {
            width: picture.width as i32,
            height: picture.height as i32,
            rgba: picture.rgba,
            text: text.into(),
        })
    }

    pub(super) fn text(&self) -> &str {
        &self.text
    }

    /// The whole pixels the picture covers with its upper left corner at `at`.
    pub(super) fn area(&self, at: Point) -> Rect {
        Rect::new(
            at[0].round() as i32,
            at[1].round() as i32,
            self.width,
            self.height,
        )
    }
}

/// A pointer object whose picture begins at `at`, in the selection's pixels.
pub fn object(picture: &Image, at: Pt) -> io::Result<Object> {
    Ok(Object {
        colour: [0; 3],
        shape: Geometry::Pointer {
            at: [at.x as f32, at.y as f32],
            sprite: Arc::new(Sprite::new(picture)?),
        },
    })
}

/// The pointer as it was stored with a screenshot, at its place in the selection. The error
/// says why there is none to show.
pub fn stored(source: &ScreenshotSource) -> io::Result<Object> {
    let missing = |reason: &str| io::Error::new(io::ErrorKind::NotFound, reason);
    let entry = source.entry();
    let used = entry.capture.extras.used.iter().map(String::as_str);
    if field(used, "outcome") == Some("confirmed-live") {
        return Err(missing(
            "This picture was frozen from the live screen, without the pointer",
        ));
    }
    let directory = entry.directory()?;
    let png = match bounded_asset(directory, crate::owned::POINTER, MAX_PNG as u64) {
        Ok(png) => png,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(missing("No pointer was stored with this screenshot"));
        }
        Err(error) => return Err(error),
    };
    let damaged = || invalid("the stored pointer is damaged");
    let limits = image::Limits::new(MAX_SIDE, u64::from(MAX_SIDE) * u64::from(MAX_SIDE));
    let picture = image::decode(&png, limits).map_err(|_| damaged())?;
    let meta = bounded_asset(directory, crate::owned::META, 1024 * 1024)?;
    let meta = String::from_utf8(meta).map_err(|_| damaged())?;
    let place = |key| {
        let (x, y) = field(meta.lines(), key)?.split_once(',')?;
        let number = |text: &str| {
            let n: i32 = text.parse().ok()?;
            (n.unsigned_abs() <= 262_144).then_some(n)
        };
        Some(Pt::new(number(x)?, number(y)?))
    };
    let tip = place("pointer").ok_or_else(damaged)?;
    let hotspot = place("pointer_hotspot").ok_or_else(damaged)?;
    let selection = source.selection();
    object(
        &picture,
        Pt::new(
            tip.x - hotspot.x - selection.x,
            tip.y - hotspot.y - selection.y,
        ),
    )
}

/// Paints the part of the pointer inside `ink` into `image`, whose first pixel is `region`'s
/// origin. What a freeform selection cut away stays transparent.
pub(super) fn draw(image: &mut Image, sprite: &Sprite, at: Point, region: Rect, ink: Rect) {
    let area = sprite.area(at);
    let Some(ink) = ink.intersect(area) else {
        return;
    };
    let source = sprite.rgba.as_chunks::<4>().0;
    let target = image.rgba.as_chunks_mut::<4>().0;
    for y in ink.y..ink.bottom() {
        for x in ink.x..ink.right() {
            let [r, g, b, alpha] = source[((y - area.y) * area.w) as usize + (x - area.x) as usize];
            let pixel = &mut target
                [(y - region.y) as usize * image.width as usize + (x - region.x) as usize];
            if pixel[3] == 0 {
                continue;
            }
            let alpha = u32::from(alpha);
            for (channel, colour) in pixel[..3].iter_mut().zip([r, g, b]) {
                let mixed = u32::from(*channel) * (255 - alpha) + u32::from(colour) * alpha;
                *channel = ((mixed + 127) / 255) as u8;
            }
        }
    }
}

#[cfg(test)]
#[path = "pointer_tests.rs"]
mod tests;
