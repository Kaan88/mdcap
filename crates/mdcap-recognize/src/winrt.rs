use std::{sync::OnceLock, time::Duration};

use windows::{
    Globalization::{Language, LanguageLayoutDirection},
    Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine as NativeEngine,
    Storage::Streams::DataWriter,
    Win32::System::{
        Com::CoIncrementMTAUsage,
        WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
    },
    core::Error as WinError,
};

use crate::{Control, Direction, Error, GrayImage, OcrEngine, Rect, Text, TextLine, Word};

pub struct WindowsOcr;

impl WindowsOcr {
    /// Query OCR capabilities on a background thread. Returns installed BCP 47 tags.
    pub fn installed_languages() -> Result<Vec<String>, Error> {
        let _apartment = Apartment::enter()?;
        installed()?
            .iter()
            .map(|lang| Ok(lang.LanguageTag()?.to_string()))
            .collect()
    }
}

impl OcrEngine for WindowsOcr {
    fn recognize(
        &self,
        image: &GrayImage,
        language: Option<&str>,
        control: &Control,
    ) -> Result<Text, Error> {
        control.check()?;
        let _apartment = Apartment::enter()?;
        let engine = select_engine(language)?;
        let selected = engine.RecognizerLanguage()?;
        let direction = if selected.LayoutDirection().ok() == Some(LanguageLayoutDirection::Rtl) {
            Direction::RightToLeft
        } else {
            Direction::LeftToRight
        };
        let max = NativeEngine::MaxImageDimension()?;
        let (width, height) = image.dimensions();
        if width > max || height > max {
            return Err(Error::OcrImageTooLarge(max));
        }
        let writer = DataWriter::new()?;
        writer.WriteBytes(image.pixels())?;
        let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
            &writer.DetachBuffer()?,
            BitmapPixelFormat::Gray8,
            width as i32,
            height as i32,
        )?;
        control.check()?;
        let operation = engine.RecognizeAsync(&bitmap)?;
        finish_native(
            || operation.Status().map(|status| status.0 != 0), // AsyncStatus.Started is zero.
            || {
                let _ = operation.Cancel();
            },
            || control.check(),
            || std::thread::sleep(Duration::from_millis(5)),
        )?;
        let result = operation.GetResults()?;
        let mut lines = Vec::new();
        let native_lines = result.Lines().map_err(partial_ocr)?;
        read_items(
            native_lines.Size(),
            |i| native_lines.GetAt(i),
            |line| {
                control.check()?;
                let mut words = Vec::new();
                let native_words = line.Words().map_err(partial_ocr)?;
                read_items(
                    native_words.Size(),
                    |i| native_words.GetAt(i),
                    |word| {
                        control.check()?;
                        let rect = word.BoundingRect().map_err(partial_ocr)?;
                        words.push(Word {
                            text: word.Text().map_err(partial_ocr)?.to_string(),
                            bounds: Rect {
                                left: rect.X,
                                top: rect.Y,
                                right: rect.X + rect.Width,
                                bottom: rect.Y + rect.Height,
                            },
                        });
                        Ok(())
                    },
                )?;
                let value = line.Text().map_err(partial_ocr)?.to_string();
                if !value.is_empty() && words.is_empty() {
                    return Err(Error::PartialOcr(
                        "Windows returned text without word boxes".into(),
                    ));
                }
                lines.extend(TextLine::new(value, words));
                Ok(())
            },
        )?;
        let mut text = Text::new(Some(selected.LanguageTag()?.to_string()), direction, lines);
        if let Some(angle) = result
            .TextAngle()
            .ok()
            .and_then(|angle| angle.Value().ok())
            .filter(|angle| angle.is_finite() && *angle != 0.0)
        {
            text.map_bounds(|rect| rotate_bounds(rect, width, height, angle as f32));
        }
        Ok(text)
    }
}

fn partial_ocr(error: WinError) -> Error {
    Error::PartialOcr(error.to_string())
}

fn read_items<T>(
    count: windows::core::Result<u32>,
    mut get: impl FnMut(u32) -> windows::core::Result<T>,
    mut visit: impl FnMut(T) -> Result<(), Error>,
) -> Result<(), Error> {
    for i in 0..count.map_err(partial_ocr)? {
        visit(get(i).map_err(partial_ocr)?)?;
    }
    Ok(())
}

fn finish_native(
    mut terminal: impl FnMut() -> windows::core::Result<bool>,
    cancel: impl FnOnce(),
    check: impl Fn() -> Result<(), Error>,
    mut pause: impl FnMut(),
) -> Result<(), Error> {
    let mut stop = None;
    let mut cancel = Some(cancel);
    loop {
        match terminal() {
            Ok(true) => return stop.map_or_else(&check, Err),
            Ok(false) => {
                if stop.is_none() {
                    stop = check().err();
                }
            }
            // A status read error leaves the operation's state unknown.
            Err(error) => {
                stop.get_or_insert_with(|| Error::from(error));
            }
        }
        if stop.is_some()
            && let Some(cancel) = cancel.take()
        {
            cancel();
        }
        pause();
    }
}

fn installed() -> Result<Vec<Language>, Error> {
    let view = NativeEngine::AvailableRecognizerLanguages()?;
    Ok((0..view.Size()?)
        .map(|index| view.GetAt(index))
        .collect::<Result<_, _>>()?)
}

fn select_engine(preferred: Option<&str>) -> Result<NativeEngine, Error> {
    let languages = installed()?;
    if languages.is_empty() {
        return Err(Error::NoOcrLanguage);
    }
    if let Some(preferred) = preferred {
        let tags = languages
            .iter()
            .map(|lang| lang.LanguageTag().map(|tag| tag.to_string()))
            .collect::<Result<Vec<_>, _>>()?;
        for i in language_matches(&tags, preferred) {
            if let Ok(engine) = NativeEngine::TryCreateFromLanguage(&languages[i]) {
                return Ok(engine);
            }
        }
    }
    if let Ok(engine) = NativeEngine::TryCreateFromUserProfileLanguages() {
        return Ok(engine);
    }
    languages
        .iter()
        .find_map(|lang| NativeEngine::TryCreateFromLanguage(lang).ok())
        .ok_or_else(|| Error::Backend("could not create an installed Windows OCR engine".into()))
}

/// RFC 4647-style lookup, from the exact request through parent tags.
/// Prefer exact tags at each level, then try installed regional variants.
fn language_matches(tags: &[String], preferred: &str) -> Vec<usize> {
    let mut result = Vec::new();
    let mut tag = preferred.trim().to_ascii_lowercase();
    let tags: Vec<_> = tags.iter().map(|tag| tag.to_ascii_lowercase()).collect();
    while !tag.is_empty() {
        let prefix = format!("{tag}-");
        for exact in [true, false] {
            for (i, installed) in tags.iter().enumerate() {
                let matches = if exact {
                    *installed == tag
                } else {
                    installed.starts_with(&prefix)
                };
                if matches && !result.contains(&i) {
                    result.push(i);
                }
            }
        }
        let Some((parent, _)) = tag.rsplit_once('-') else {
            break;
        };
        tag.truncate(parent.len());
    }
    result
}

fn rotate_bounds(rect: Rect, width: u32, height: u32, angle: f32) -> Rect {
    let (sin, cos) = angle.to_radians().sin_cos();
    let (cx, cy) = (width as f32 * 0.5, height as f32 * 0.5);
    let corner = |x: f32, y: f32| {
        let (x, y) = (x - cx, y - cy);
        let x2 = (cx + cos * x - sin * y).clamp(0.0, width as f32);
        let y2 = (cy + sin * x + cos * y).clamp(0.0, height as f32);
        Rect {
            left: x2,
            top: y2,
            right: x2,
            bottom: y2,
        }
    };
    corner(rect.left, rect.top)
        .union(corner(rect.right, rect.top))
        .union(corner(rect.right, rect.bottom))
        .union(corner(rect.left, rect.bottom))
}

struct Apartment;

impl Apartment {
    fn enter() -> Result<Self, Error> {
        // The generated bindings cache agile factories process-wide. Keep the
        // MTA alive after the first use so those factories survive the gap
        // between short-lived workers and language queries.
        static MTA: OnceLock<Result<(), WinError>> = OnceLock::new();
        MTA.get_or_init(|| {
            // SAFETY: The process owns this increment for the life of the
            // factory cache. This API can be called from any apartment.
            unsafe { CoIncrementMTAUsage() }.map(|_| ())
        })
        .as_ref()
        .map_err(|error| Error::Backend(error.to_string()))?;
        // SAFETY: This thread owns the initialization count. The guard balances
        // the successful call on the same thread after WinRT objects are dropped.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: The guard is local to the thread that initialized WinRT.
        unsafe { RoUninitialize() };
    }
}

impl From<WinError> for Error {
    fn from(error: WinError) -> Self {
        Self::Backend(error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Recognizer, Request, SensitiveDetector};
    use ab_glyph::{Font, FontRef, PxScale, ScaleFont, point};

    #[test]
    fn a_failed_winrt_size_or_index_read_is_reported_as_partial_ocr() {
        let failure = || WinError::from(windows::core::HRESULT(0x80004005_u32 as i32));
        let mut visited = Vec::new();
        let result = read_items(
            Ok(3),
            |i| if i == 1 { Err(failure()) } else { Ok(i) },
            |value| {
                visited.push(value);
                Ok(())
            },
        );
        assert!(matches!(result, Err(Error::PartialOcr(_))));
        assert_eq!(visited, [0]);
        let result = read_items::<()>(
            Err(failure()),
            |_| panic!("size failed"),
            |_| panic!("size failed"),
        );
        assert!(matches!(result, Err(Error::PartialOcr(_))));
    }

    #[test]
    fn native_cancel_waits_for_terminal_status_even_if_a_status_read_fails() {
        let failure = || WinError::from(windows::core::HRESULT(0x80004005_u32 as i32));
        let mut statuses = [Ok(false), Err(failure()), Ok(false), Ok(true)].into_iter();
        let mut cancels = 0;
        let mut pauses = 0;
        let result = finish_native(
            || statuses.next().unwrap(),
            || cancels += 1,
            || Err(Error::Cancelled),
            || pauses += 1,
        );
        assert_eq!(result, Err(Error::Cancelled));
        assert_eq!(cancels, 1);
        assert_eq!(pauses, 3);
        assert!(statuses.next().is_none());
    }

    #[test]
    fn reprojects_off_center_bounds_in_a_non_square_image() {
        let rotated = rotate_bounds(
            Rect {
                left: 50.,
                top: 25.,
                right: 90.,
                bottom: 45.,
            },
            300,
            100,
            15.,
        );
        let actual = [rotated.left, rotated.top, rotated.right, rotated.bottom];
        let expected = [54.7015_f32, 0., 98.5149, 29.6412];
        for (a, e) in actual.into_iter().zip(expected) {
            assert!((a - e).abs() < 0.01, "{actual:?}");
        }
    }

    #[test]
    fn language_preference_prioritizes_exact_then_script_then_base() {
        let tags = ["zh-TW", "zh-Hant-HK", "zh-Hant", "en-US"].map(String::from);
        assert_eq!(language_matches(&tags, "ZH-hant-TW"), [2, 1, 0]);
        assert_eq!(language_matches(&tags, "en-us"), [3]);
        assert!(language_matches(&tags, "de").is_empty());
    }

    #[test]
    fn reprojects_ocr_bounds_to_image_pixels() {
        let upright = Rect {
            left: 30.,
            top: 40.,
            right: 55.,
            bottom: 50.,
        };
        let rotated = rotate_bounds(upright, 100, 100, 90.);
        assert_eq!(
            rotated,
            Rect {
                left: 50.,
                top: 30.,
                right: 60.,
                bottom: 55.
            }
        );
    }

    /// Requires an installed English OCR language pack. Uses only a memory bitmap.
    #[test]
    fn windows_ocr_installed_english_renders_and_reads_words() {
        let tags = WindowsOcr::installed_languages().unwrap();
        let Some(tag) = language_matches(&tags, "en-US")
            .first()
            .map(|&i| tags[i].clone())
        else {
            eprintln!("skipped: install an English Windows OCR language pack to run this fixture");
            return;
        };
        let fonts = std::path::PathBuf::from(std::env::var_os("WINDIR").unwrap()).join("Fonts");
        let bytes = std::fs::read(fonts.join("segoeui.ttf")).unwrap();
        let font = FontRef::try_from_slice(&bytes)
            .unwrap()
            .into_scaled(PxScale::from(44.));
        const WIDTH: usize = 860;
        const HEIGHT: usize = 200;
        let mut pixels = vec![255u8; WIDTH * HEIGHT];
        for (text, mut pen, baseline) in [
            ("Quiet morning", 36., 72.),
            ("Clear skies", 36., 141.),
            ("Gentle breeze", 500., 72.),
            ("Blue water", 500., 141.),
        ] {
            for c in text.chars() {
                let id = font.glyph_id(c);
                let glyph = id.with_scale_and_position(font.scale(), point(pen, baseline));
                if let Some(outline) = font.outline_glyph(glyph) {
                    let bounds = outline.px_bounds();
                    outline.draw(|x, y, coverage| {
                        let px = x as usize + bounds.min.x as usize;
                        let py = y as usize + bounds.min.y as usize;
                        pixels[py * WIDTH + px] = ((1. - coverage.min(1.)) * 255.) as u8;
                    });
                }
                pen += font.h_advance(id);
            }
        }
        let image = GrayImage::new(WIDTH as u32, HEIGHT as u32, pixels).unwrap();
        let recognizer = Recognizer::new(WindowsOcr, SensitiveDetector::default());
        for preferred in [tag.as_str(), "zz-ZZ"] {
            let result = recognizer
                .start(Request {
                    image: image.clone(),
                    language: Some(preferred.into()),
                    timeout: Duration::from_secs(10),
                })
                .unwrap()
                .wait()
                .unwrap()
                .text
                .unwrap();
            assert!(tags.contains(result.language.as_ref().unwrap()));
            if preferred == tag {
                assert_eq!(result.language.as_deref(), Some(tag.as_str()));
                assert_eq!(
                    result.copy_all(),
                    "Quiet morning\nClear skies\nGentle breeze\nBlue water",
                );
                let first = &result.lines()[0].words()[0];
                assert!(first.bounds.left >= 32. && first.bounds.left <= 50.);
                assert!(first.bounds.top > 35. && first.bounds.bottom < 90.);
            }
        }
    }
}
