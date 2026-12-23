use std::{ffi::c_void, ptr::NonNull, sync::OnceLock, time::Duration};

use windows::{
    Foundation::IReference,
    Globalization::{Language, LanguageLayoutDirection},
    Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::{OcrEngine as NativeEngine, OcrResult},
    Storage::Streams::DataWriter,
    Win32::System::{
        Com::CoIncrementMTAUsage,
        WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
    },
    core::{Error as WinError, HRESULT, HSTRING, Interface},
};

use crate::{
    Control, Direction, Error, GrayImage, OcrEngine, Rect, Text, TextLine, Word,
    sensitive::{MAX_INPUT_BYTES, MAX_OCR_LINES},
    text::{AlignmentBudget, MAX_ALIGNMENT_WORDS},
};

pub struct WindowsOcr;

impl WindowsOcr {
    /// Query OCR capabilities on a background thread. Returns installed BCP 47 tags.
    pub fn installed_languages() -> Result<Vec<String>, Error> {
        let _apartment = Apartment::enter()?;
        Ok(tags(&installed()?)?)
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
        let angle = resolve_angle(native_angle_reference(&result), |angle| angle.Value())?;
        let mut lines = Vec::new();
        let native_lines = result.Lines().map_err(partial_ocr)?;
        let count = native_lines.Size().map_err(partial_ocr)?;
        if count as usize > MAX_OCR_LINES {
            return Err(Error::PartialOcr(
                "Windows OCR exceeded the line limit".into(),
            ));
        }
        let check = || control.check();
        let mut alignment = AlignmentBudget::new(&check);
        let mut geometry = CollectionBudget {
            words: 32 * 1024,
            bytes: MAX_INPUT_BYTES,
        };
        let mut logical_bytes_left = MAX_INPUT_BYTES;
        read_items(
            Ok(count),
            |i| native_lines.GetAt(i),
            |line| {
                control.check()?;
                let value =
                    collect_line_text(&line.Text().map_err(partial_ocr)?, &mut logical_bytes_left)?;
                let native_words = line.Words().map_err(partial_ocr)?;
                let words = collect_words(
                    native_words.Size().map_err(partial_ocr)?,
                    &mut geometry,
                    &check,
                    |i| {
                        let word = native_words.GetAt(i).map_err(partial_ocr)?;
                        let rect = word.BoundingRect().map_err(partial_ocr)?;
                        Ok((
                            word.Text().map_err(partial_ocr)?,
                            Rect {
                                left: rect.X,
                                top: rect.Y,
                                right: rect.X + rect.Width,
                                bottom: rect.Y + rect.Height,
                            },
                        ))
                    },
                )?;
                match words {
                    Some(words) => {
                        lines.extend(TextLine::new_checked(value, words, &mut alignment)?)
                    }
                    None => lines.push(TextLine::without_geometry(value)),
                }
                Ok(())
            },
        )?;
        control.check()?;
        let mut text = Text::new(Some(selected.LanguageTag()?.to_string()), direction, lines);
        if let Some(angle) = angle.filter(|&angle| angle != 0.) {
            text.angle = Some(angle as f32);
            text.map_bounds(|rect| rotate_bounds(rect, width, height, angle as f32));
        }
        // Only a choice: a list that cannot be read takes nothing from the text.
        text.available = tags(&installed().unwrap_or_default()).unwrap_or_default();
        control.check()?;
        Ok(text)
    }
}

struct CollectionBudget {
    words: usize,
    bytes: usize,
}

fn collect_line_text(source: &HSTRING, remaining: &mut usize) -> Result<String, Error> {
    convert_text(source, remaining, String::with_capacity)
        .ok_or_else(|| Error::PartialOcr("Windows OCR exceeded the logical text limit".into()))
}

fn convert_text(
    units: &[u16],
    remaining: &mut usize,
    allocate: impl FnOnce(usize) -> String,
) -> Option<String> {
    // UTF-8 uses at least as many bytes as the number of UTF-16 units.
    // Reject overlong borrowed input before scanning or allocating.
    if units.len() > *remaining {
        return None;
    }
    let chars = || {
        char::decode_utf16(units.iter().copied())
            .map(|ch| ch.unwrap_or(char::REPLACEMENT_CHARACTER))
    };
    let left = chars().try_fold(*remaining, |left, ch| left.checked_sub(ch.len_utf8()))?;
    let mut text = allocate(*remaining - left);
    text.extend(chars());
    *remaining = left;
    Some(text)
}

fn collect_words(
    count: u32,
    budget: &mut CollectionBudget,
    check: &impl Fn() -> Result<(), Error>,
    mut get: impl FnMut(u32) -> Result<(HSTRING, Rect), Error>,
) -> Result<Option<Vec<Word>>, Error> {
    check()?;
    let count_usize = count as usize;
    if count_usize > MAX_ALIGNMENT_WORDS || count_usize > budget.words {
        return Ok(None);
    }
    let mut words = Vec::with_capacity(count_usize);
    for i in 0..count {
        check()?;
        let (units, bounds) = get(i)?;
        budget.words -= 1;
        let Some(text) = convert_text(&units, &mut budget.bytes, String::with_capacity) else {
            budget.bytes = 0;
            return Ok(None);
        };
        words.push(Word { text, bounds });
    }
    Ok(Some(words))
}

fn native_angle_reference(result: &OcrResult) -> windows::core::Result<Option<IReference<f64>>> {
    // The generated getter turns successful null into E_POINTER. Check the
    // actual HRESULT before interpreting the nullable out parameter.
    // SAFETY: The live OcrResult's vtable writes an owned IReference<f64> or null.
    unsafe { nullable_angle(|out| (result.vtable().TextAngle)(result.as_raw(), out)) }
}

/// The getter must return an owned IReference<f64> or null on success.
unsafe fn nullable_angle(
    get: impl FnOnce(&mut *mut c_void) -> HRESULT,
) -> windows::core::Result<Option<IReference<f64>>> {
    let mut out = std::ptr::null_mut();
    get(&mut out).ok()?;
    // SAFETY: The caller guarantees the owned interface type. A successful
    // null means Windows could not detect an angle.
    Ok(NonNull::new(out).map(|ptr| unsafe { IReference::from_raw(ptr.as_ptr()) }))
}

fn resolve_angle<T>(
    reference: windows::core::Result<Option<T>>,
    value: impl FnOnce(T) -> windows::core::Result<f64>,
) -> Result<Option<f64>, Error> {
    let angle = reference
        .map_err(partial_ocr)?
        .map(value)
        .transpose()
        .map_err(partial_ocr)?;
    if angle.is_some_and(|n| !n.is_finite() || n.abs() > 360.) {
        return Err(Error::PartialOcr(
            "Windows returned an invalid text angle".into(),
        ));
    }
    Ok(angle)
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

fn tags(languages: &[Language]) -> windows::core::Result<Vec<String>> {
    languages
        .iter()
        .map(|language| Ok(language.LanguageTag()?.to_string()))
        .collect()
}

fn select_engine(preferred: Option<&str>) -> Result<NativeEngine, Error> {
    let languages = installed()?;
    if languages.is_empty() {
        return Err(Error::NoOcrLanguage);
    }
    if let Some(preferred) = preferred {
        let tags = tags(&languages)?;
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
        // Keep the unclipped box so the shared recognizer can detect loss
        // of coverage at the image edge.
        let x2 = cx + cos * x - sin * y;
        let y2 = cy + sin * x + cos * y;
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
    fn nullable_angle_distinguishes_absence_from_getter_and_value_failure() {
        use windows::{Foundation::PropertyValue, core::HRESULT};
        let _apartment = Apartment::enter().unwrap();
        let absent = unsafe { nullable_angle(|_| HRESULT(0)) };
        assert_eq!(resolve_angle(absent, |angle| angle.Value()), Ok(None));
        let reference: IReference<f64> = PropertyValue::CreateDouble(17.5).unwrap().cast().unwrap();
        // SAFETY: The mock writes an owned reference of the exact ABI type.
        let present = unsafe {
            nullable_angle(|out| {
                *out = reference.into_raw();
                HRESULT(0)
            })
        };
        assert_eq!(
            resolve_angle(present, |angle| angle.Value()),
            Ok(Some(17.5))
        );
        let pointer_error = HRESULT(0x80004003_u32 as i32);
        let failed = unsafe { nullable_angle(|_| pointer_error) };
        assert!(matches!(
            resolve_angle(failed, |angle| angle.Value()),
            Err(Error::PartialOcr(_))
        ));
        assert!(matches!(
            resolve_angle(Ok(Some(())), |_| Err(WinError::from(pointer_error))),
            Err(Error::PartialOcr(_))
        ));
    }

    #[test]
    fn native_collection_bounds_work_and_checks_cancellation_before_each_fetch() {
        let mut budget = CollectionBudget {
            words: 100,
            bytes: 5,
        };
        let too_many = collect_words(101, &mut budget, &|| Ok(()), |_| {
            panic!("must not enumerate")
        });
        assert!(too_many.unwrap().is_none());
        let word = || {
            (
                HSTRING::from("text"),
                Rect {
                    left: 1.,
                    top: 1.,
                    right: 2.,
                    bottom: 2.,
                },
            )
        };
        let oversized = collect_words(3, &mut budget, &|| Ok(()), |i| {
            assert!(i < 2);
            Ok(word())
        });
        assert!(oversized.unwrap().is_none());
        let calls = std::cell::Cell::new(0);
        let mut budget = CollectionBudget {
            words: 100,
            bytes: 100,
        };
        let stopped = collect_words(
            4,
            &mut budget,
            &|| {
                calls.set(calls.get() + 1);
                if calls.get() == 3 {
                    Err(Error::TimedOut)
                } else {
                    Ok(())
                }
            },
            |i| {
                assert_eq!(i, 0);
                Ok(word())
            },
        );
        assert_eq!(stopped, Err(Error::TimedOut));
    }

    #[test]
    fn native_line_and_word_conversion_enforce_borrowed_and_exact_utf8_budgets() {
        let ascii = HSTRING::from("abcde");
        let multibyte = HSTRING::from("é🦀");
        assert_eq!(multibyte.len(), 3);
        for source in [&ascii, &multibyte] {
            let mut remaining = 4;
            assert!(matches!(
                collect_line_text(source, &mut remaining),
                Err(Error::PartialOcr(_))
            ));
            assert_eq!(remaining, 4);

            let mut budget = CollectionBudget { words: 2, bytes: 4 };
            let bounds = Rect {
                left: 0.,
                top: 0.,
                right: 1.,
                bottom: 1.,
            };
            let words = collect_words(2, &mut budget, &|| Ok(()), |i| {
                assert_eq!(i, 0, "stop enumerating after the rejected word");
                Ok((source.clone(), bounds))
            })
            .unwrap();
            assert!(words.is_none());
            assert_eq!(budget.words, 1);
            assert_eq!(budget.bytes, 0);

            // ASCII must fail its UTF-16 precheck. The multibyte case passes
            // that check but neither case may allocate a UTF-8 buffer.
            assert!(
                convert_text(source, &mut remaining, |_| panic!(
                    "over budget before allocation"
                ))
                .is_none()
            );
        }

        let mut remaining = 6;
        let converted = convert_text(&multibyte, &mut remaining, |size| {
            assert_eq!(size, 6);
            String::with_capacity(size)
        });
        assert_eq!(converted.as_deref(), Some("é🦀"));
        assert_eq!(remaining, 0);

        let malformed = HSTRING::from_wide(&[0xd800, b'a' as u16]);
        let mut remaining = 4;
        assert_eq!(
            collect_line_text(&malformed, &mut remaining).as_deref(),
            Ok("�a")
        );
        assert_eq!(remaining, 0);
    }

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
        let expected = [54.7015_f32, -0.0301, 98.5149, 29.6412];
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
    #[ignore = "needs an English Windows OCR language"]
    fn windows_ocr_installed_english_renders_and_reads_words() {
        let tags = WindowsOcr::installed_languages().unwrap();
        let tag = language_matches(&tags, "en-US")
            .first()
            .map(|&i| tags[i].clone())
            .expect("an English Windows OCR language is installed");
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
            assert_eq!(result.available, tags);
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
