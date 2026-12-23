//! Pictures made ready for the engines: luminance from what the user sees, and a smaller copy
//! when a picture is over a limit, with the boxes put back at the picture's own size.

use crate::{Control, Error, GrayImage, OcrEngine, Point, Recognition, Rect, Text};

/// The luminance of a straight-alpha RGBA picture on white, which is what a program that
/// shows it puts behind it. A picture over [`GrayImage::MAX_PIXELS`] is made smaller. The
/// second value is how much smaller: 1 when it was not.
pub fn gray(width: u32, height: u32, rgba: &[u8]) -> Result<(GrayImage, f32), Error> {
    let count = u64::from(width) * u64::from(height);
    if count == 0 || count.checked_mul(4) != Some(rgba.len() as u64) {
        return Err(Error::InvalidImage);
    }
    let luminance: Vec<u8> = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&[r, g, b, a]| {
            let light = (u32::from(r) * 54 + u32::from(g) * 183 + u32::from(b) * 19) >> 8;
            let a = u32::from(a);
            ((light * a + 255 * (255 - a) + 127) / 255) as u8
        })
        .collect();
    if count <= GrayImage::MAX_PIXELS as u64 {
        return Ok((GrayImage::new(width, height, luminance)?, 1.));
    }
    let scale = (GrayImage::MAX_PIXELS as f64 / count as f64).sqrt();
    shrink(width, height, &luminance, scale)
}

/// A smaller copy: each new pixel is the mean of the pixels it stands for. Answers the scale
/// that was really used on the longer side, after rounding to whole pixels.
fn shrink(width: u32, height: u32, pixels: &[u8], scale: f64) -> Result<(GrayImage, f32), Error> {
    let side = |n: u32| ((f64::from(n) * scale).floor() as u32).clamp(1, n);
    let (w, h) = (side(width), side(height));
    // The source range of each new row or column: together they cover the picture, and none is
    // empty, because the copy is never larger.
    let range = |i: u32, new: u32, old: u32| {
        let at = |i: u32| (u64::from(i) * u64::from(old) / u64::from(new)) as usize;
        at(i)..at(i + 1).max(at(i) + 1)
    };
    let columns: Vec<_> = (0..w).map(|x| range(x, w, width)).collect();
    let mut out = Vec::with_capacity(w as usize * h as usize);
    let mut sums = vec![0u32; w as usize];
    for y in 0..h {
        let rows = range(y, h, height);
        sums.fill(0);
        for row in rows.clone() {
            let line = &pixels[row * width as usize..][..width as usize];
            for (sum, column) in sums.iter_mut().zip(&columns) {
                *sum += line[column.clone()]
                    .iter()
                    .map(|&p| u32::from(p))
                    .sum::<u32>();
            }
        }
        out.extend(sums.iter().zip(&columns).map(|(&sum, column)| {
            let n = (column.len() * rows.len()) as u32;
            ((sum + n / 2) / n) as u8
        }));
    }
    let used = if width >= height {
        w as f32 / width as f32
    } else {
        h as f32 / height as f32
    };
    Ok((GrayImage::new(w, h, out)?, used))
}

/// An engine that reads a picture over the wrapped engine's size limit from a smaller copy
/// instead of refusing it. Boxes come back in the pixels of the picture that was asked about,
/// and [`Text::scale`] says that small text may have been lost.
pub struct FitOcr<E>(pub E);

impl<E: OcrEngine> OcrEngine for FitOcr<E> {
    fn recognize(
        &self,
        image: &GrayImage,
        language: Option<&str>,
        control: &Control,
    ) -> Result<Text, Error> {
        let max = match self.0.recognize(image, language, control) {
            Err(Error::OcrImageTooLarge(max)) if max > 0 => max,
            result => return result,
        };
        control.check()?;
        let (width, height) = image.dimensions();
        let longest = width.max(height);
        if longest <= max {
            return Err(Error::OcrImageTooLarge(max));
        }
        let scale = f64::from(max) / f64::from(longest);
        let (small, used) = shrink(width, height, image.pixels(), scale)?;
        control.check()?;
        let mut text = self.0.recognize(&small, language, control)?;
        let (w, h) = small.dimensions();
        text.map_bounds(|rect| {
            enlarge(
                rect,
                (w as f32, h as f32),
                (width as f32 / w as f32, height as f32 / h as f32),
            )
        });
        text.scale *= used;
        Ok(text)
    }
}

/// Windows reads nothing in a very low or very narrow picture, and a selection round one line
/// of text is one.
const ROOM: u32 = 100;

/// An engine that gets a picture too low or too narrow to read with a plain border above and
/// below, or at both sides. Boxes come back in the pixels of the picture that was asked about.
pub struct PadOcr<E>(pub E);

impl<E: OcrEngine> OcrEngine for PadOcr<E> {
    fn recognize(
        &self,
        image: &GrayImage,
        language: Option<&str>,
        control: &Control,
    ) -> Result<Text, Error> {
        let (width, height) = image.dimensions();
        // The other side is left alone, so a long line is not made too long for the engine.
        let border = |side: u32| ROOM.saturating_sub(side).div_ceil(2);
        let (x, y) = (border(width), border(height));
        if (x, y) == (0, 0) {
            return self.0.recognize(image, language, control);
        }
        let padded = pad(image, x, y)?;
        control.check()?;
        let mut text = self.0.recognize(&padded, language, control)?;
        let (x, y) = (x as f32, y as f32);
        let frame = Rect {
            left: 0.,
            top: 0.,
            right: width as f32,
            bottom: height as f32,
        };
        // Nothing is drawn in the border, so the part of a box that is over it covers nothing,
        // and what is left still covers all of the word.
        text.map_bounds(|rect| {
            Rect {
                left: rect.left - x,
                top: rect.top - y,
                right: rect.right - x,
                bottom: rect.bottom - y,
            }
            .clamped_to(frame)
        });
        Ok(text)
    }
}

/// The picture with a border in the colour most of its edge has.
fn pad(image: &GrayImage, x: u32, y: u32) -> Result<GrayImage, Error> {
    let (width, height) = image.dimensions();
    let rows = || image.pixels().chunks_exact(width as usize);
    let mut counts = [0u32; 256];
    let sides = rows().flat_map(|row| [row[0], row[row.len() - 1]]);
    for &pixel in rows()
        .next()
        .into_iter()
        .chain(rows().next_back())
        .flatten()
    {
        counts[usize::from(pixel)] += 1;
    }
    for pixel in sides {
        counts[usize::from(pixel)] += 1;
    }
    let plain = (0..=255u8)
        .max_by_key(|&shade| counts[usize::from(shade)])
        .unwrap_or(255);
    let (w, h) = (width + 2 * x, height + 2 * y);
    let mut out = vec![plain; w as usize * h as usize];
    for (row, line) in rows().enumerate() {
        let at = (row + y as usize) * w as usize + x as usize;
        out[at..at + line.len()].copy_from_slice(line);
    }
    GrayImage::new(w, h, out)
}

impl Recognition {
    /// The result of a picture that was made smaller before it was sent, in the pixels of the
    /// picture it was made from.
    pub fn enlarged(mut self, from: (u32, u32), to: (u32, u32)) -> Self {
        if from == to {
            return self;
        }
        let size = (from.0 as f32, from.1 as f32);
        let by = (to.0 as f32 / size.0, to.1 as f32 / size.1);
        if let Ok(text) = &mut self.text {
            text.map_bounds(|rect| enlarge(rect, size, by));
            text.scale *= (size.0 / to.0 as f32).max(size.1 / to.1 as f32).min(1.);
        }
        for quad in self
            .codes
            .iter_mut()
            .flatten()
            .filter_map(|code| code.quad.as_mut())
        {
            for point in quad {
                *point = Point {
                    x: (point.x * by.0).min(to.0 as f32),
                    y: (point.y * by.1).min(to.1 as f32),
                };
            }
        }
        for region in self.sensitive.iter_mut().flat_map(|r| &mut r.regions) {
            region.bounds = enlarge(region.bounds, size, by);
        }
        self
    }
}

/// A box of a smaller copy in the pixels of the picture. A box inside the copy stays inside
/// the picture whatever the rounding, so its coverage is not lost for a fraction of a pixel.
fn enlarge(rect: Rect, (w, h): (f32, f32), (sx, sy): (f32, f32)) -> Rect {
    let grown = Rect {
        left: rect.left * sx,
        top: rect.top * sy,
        right: rect.right * sx,
        bottom: rect.bottom * sy,
    };
    let inside = rect.left >= 0. && rect.top >= 0. && rect.right <= w && rect.bottom <= h;
    if inside {
        Rect {
            right: grown.right.min((w * sx).round()),
            bottom: grown.bottom.min((h * sy).round()),
            ..grown
        }
    } else {
        grown
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Direction, Recognizer, Request, SensitiveDetector, TextLine, Word};
    use std::time::Duration;

    #[test]
    fn luminance_puts_transparency_on_white_and_refuses_a_wrong_length() {
        let (image, scale) = gray(
            4,
            1,
            &[0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 0, 0, 0, 0, 128],
        )
        .unwrap();
        assert_eq!(scale, 1.);
        assert_eq!(image.dimensions(), (4, 1));
        assert_eq!(image.pixels()[..3], [0, 255, 255]);
        assert!((126..=128).contains(&image.pixels()[3]));
        assert!(matches!(gray(2, 2, &[0; 15]), Err(Error::InvalidImage)));
        assert!(matches!(gray(0, 2, &[]), Err(Error::InvalidImage)));
        assert!(matches!(
            gray(u32::MAX, u32::MAX, &[]),
            Err(Error::InvalidImage)
        ));
    }

    #[test]
    fn a_picture_over_the_pixel_limit_is_made_smaller_and_keeps_its_shape() {
        let (w, h) = (9000u32, 4000u32);
        let mut rgba = vec![255u8; (w * h * 4) as usize];
        for y in 1000..2000 {
            for x in 3000..6000 {
                let at = (y * w as usize + x) * 4;
                rgba[at..at + 3].fill(0);
            }
        }
        let (image, scale) = gray(w, h, &rgba).unwrap();
        let (sw, sh) = image.dimensions();
        assert!(sw as usize * sh as usize <= GrayImage::MAX_PIXELS);
        assert!((0.9..1.).contains(&scale));
        let at = |x: u32, y: u32| {
            let (x, y) = ((x as f32 * scale) as usize, (y as f32 * scale) as usize);
            image.pixels()[y * sw as usize + x]
        };
        assert_eq!(
            (at(4500, 1500), at(100, 100), at(8900, 3900)),
            (0, 255, 255)
        );
    }

    /// Reads nothing over 100 pixels, and answers one word at a fixed place of what it was given.
    struct Small;
    impl OcrEngine for Small {
        fn recognize(
            &self,
            image: &GrayImage,
            _: Option<&str>,
            _: &Control,
        ) -> Result<Text, Error> {
            let (w, h) = image.dimensions();
            if w.max(h) > 100 {
                return Err(Error::OcrImageTooLarge(100));
            }
            Ok(Text::new(
                None,
                Direction::LeftToRight,
                vec![
                    TextLine::new(
                        "a@example.test".into(),
                        vec![Word {
                            text: "a@example.test".into(),
                            bounds: Rect {
                                left: w as f32 / 2.,
                                top: 0.,
                                right: w as f32,
                                bottom: h as f32,
                            },
                        }],
                    )
                    .unwrap(),
                ],
            ))
        }
    }

    #[test]
    fn a_picture_over_the_engines_limit_is_read_smaller_with_its_boxes_put_back() {
        for (w, h) in [(333u32, 77u32), (77, 333), (1001, 999)] {
            let image = GrayImage::new(w, h, vec![255; (w * h) as usize]).unwrap();
            let result = Recognizer::new(FitOcr(Small), SensitiveDetector::default())
                .start(Request {
                    image,
                    language: None,
                    timeout: Duration::from_secs(10),
                })
                .unwrap()
                .wait()
                .unwrap();
            let text = result.text.unwrap();
            assert!(text.scale < 1., "{w} x {h}");
            let bounds = text.lines()[0].words()[0].bounds;
            assert!((bounds.left - w as f32 / 2.).abs() < 6., "{bounds:?}");
            assert_eq!((bounds.right, bounds.bottom), (w as f32, h as f32));
            // The box at the picture's edge still counts as covering its word.
            assert!(result.sensitive.unwrap().is_complete());
        }
        // Within the limit nothing changes.
        let result = Recognizer::new(FitOcr(Small), SensitiveDetector::default())
            .start(Request {
                image: GrayImage::new(90, 20, vec![255; 1800]).unwrap(),
                language: None,
                timeout: Duration::from_secs(10),
            })
            .unwrap()
            .wait()
            .unwrap();
        assert_eq!(result.text.unwrap().scale, 1.);
    }

    #[test]
    fn a_result_for_a_smaller_copy_is_put_back_at_the_pictures_size() {
        use crate::{Code, CodeFormat, SensitiveKind};
        let result = Recognizer::new(FitOcr(Small), SensitiveDetector::default())
            .start(Request {
                image: GrayImage::new(50, 20, vec![255; 1000]).unwrap(),
                language: None,
                timeout: Duration::from_secs(10),
            })
            .unwrap()
            .wait()
            .unwrap();
        let result = Recognition {
            codes: Ok(vec![Code {
                format: CodeFormat::QR_CODE,
                text: "x".into(),
                quad: Some([Point { x: 50., y: 20. }; 4]),
                link: None,
            }]),
            ..result
        }
        .enlarged((50, 20), (200, 80));
        let whole = Rect {
            left: 100.,
            top: 0.,
            right: 200.,
            bottom: 80.,
        };
        let text = result.text.unwrap();
        assert_eq!((text.scale, text.lines()[0].bounds()), (0.25, Some(whole)));
        assert_eq!(result.codes.unwrap()[0].quad.unwrap()[2].x, 200.);
        let region = result.sensitive.unwrap().regions[0];
        assert_eq!((region.kind, region.bounds), (SensitiveKind::Email, whole));
    }

    /// Reads one word where the picture has black pixels.
    struct Ink;
    impl OcrEngine for Ink {
        fn recognize(
            &self,
            image: &GrayImage,
            _: Option<&str>,
            _: &Control,
        ) -> Result<Text, Error> {
            let (w, h) = image.dimensions();
            assert!(w >= 100 && h >= 100, "{w} x {h}");
            let dark = |x: u32, y: u32| image.pixels()[(y * w + x) as usize] == 0;
            let columns: Vec<_> = (0..w).filter(|&x| (0..h).any(|y| dark(x, y))).collect();
            let rows: Vec<_> = (0..h).filter(|&y| (0..w).any(|x| dark(x, y))).collect();
            let edge = image.pixels()[0];
            // As an engine does, the box is a little larger than the ink.
            let bounds = Rect {
                left: columns[0] as f32 - 1.,
                top: rows[0] as f32 - 1.,
                right: *columns.last().unwrap() as f32 + 2.,
                bottom: *rows.last().unwrap() as f32 + 2.,
            };
            let text = String::from("a@example.test");
            let word = Word {
                text: text.clone(),
                bounds,
            };
            Ok(Text::new(
                Some(format!("shade {edge}")),
                Direction::LeftToRight,
                vec![TextLine::new(text, vec![word]).unwrap()],
            ))
        }
    }

    #[test]
    fn a_low_or_narrow_picture_is_read_with_a_border_and_its_boxes_put_back() {
        // The word reaches the picture's own top and bottom edge in the first one.
        for (w, h, ink) in [
            (300u32, 20u32, (30, 0, 90, 20)),
            (301, 27, (0, 4, 301, 20)),
            (31, 300, (2, 100, 29, 120)),
            (24, 24, (4, 4, 20, 20)),
            (200, 120, (10, 10, 50, 30)),
        ] {
            let mut pixels = vec![240u8; (w * h) as usize];
            for y in ink.1..ink.3 {
                for x in ink.0..ink.2 {
                    pixels[(y * w + x) as usize] = 0;
                }
            }
            let result = Recognizer::new(FitOcr(PadOcr(Ink)), SensitiveDetector::default())
                .start(Request {
                    image: GrayImage::new(w, h, pixels).unwrap(),
                    language: None,
                    timeout: Duration::from_secs(10),
                })
                .unwrap()
                .wait()
                .unwrap();
            let text = result.text.unwrap();
            assert_eq!(text.scale, 1.);
            assert_eq!(text.language.as_deref(), Some("shade 240"));
            let expected = Rect {
                left: (ink.0 as f32 - 1.).max(0.),
                top: (ink.1 as f32 - 1.).max(0.),
                right: (ink.2 as f32 + 1.).min(w as f32),
                bottom: (ink.3 as f32 + 1.).min(h as f32),
            };
            assert_eq!(text.lines()[0].words()[0].bounds, expected, "{w} x {h}");
            let report = result.sensitive.unwrap();
            assert!(report.is_complete(), "{w} x {h}");
            assert_eq!(report.regions[0].bounds, expected);
        }
    }

    /// A long line over the engine's limit gets no more length from its border.
    #[test]
    fn a_border_does_not_make_a_long_line_too_long() {
        struct Wide;
        impl OcrEngine for Wide {
            fn recognize(
                &self,
                image: &GrayImage,
                _: Option<&str>,
                _: &Control,
            ) -> Result<Text, Error> {
                let (w, h) = image.dimensions();
                if w.max(h) > 500 {
                    return Err(Error::OcrImageTooLarge(500));
                }
                assert!(h >= 100);
                Ok(Text::new(None, Direction::LeftToRight, Vec::new()))
            }
        }
        let result = Recognizer::new(FitOcr(PadOcr(Wide)), SensitiveDetector::default())
            .start(Request {
                image: GrayImage::new(1000, 40, vec![255; 40_000]).unwrap(),
                language: None,
                timeout: Duration::from_secs(10),
            })
            .unwrap()
            .wait()
            .unwrap();
        assert_eq!(result.text.unwrap().scale, 0.5);
    }

    /// An engine that refuses whatever it is given is not asked for ever.
    #[test]
    fn an_engine_that_refuses_every_size_reports_its_limit() {
        struct Never;
        impl OcrEngine for Never {
            fn recognize(
                &self,
                _: &GrayImage,
                _: Option<&str>,
                _: &Control,
            ) -> Result<Text, Error> {
                Err(Error::OcrImageTooLarge(50))
            }
        }
        for side in [40u32, 400] {
            let result = Recognizer::new(FitOcr(Never), SensitiveDetector::default())
                .start(Request {
                    image: GrayImage::new(side, side, vec![0; (side * side) as usize]).unwrap(),
                    language: None,
                    timeout: Duration::from_secs(10),
                })
                .unwrap()
                .wait()
                .unwrap();
            assert_eq!(result.text.unwrap_err(), Error::OcrImageTooLarge(50));
        }
    }
}
