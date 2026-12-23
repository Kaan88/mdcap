//! One recognition request and its reply as bytes, for the helper process that runs the
//! engines. The picture itself travels in a section the parent fills; the request names it.
//!
//! The parent treats the reply as untrusted: every count and length is bounded before anything
//! is allocated, every box must lie in the picture that was asked about, every range must be
//! whole characters of its line, and nothing may follow the last field. A link is not sent: the
//! parent inspects a code's text itself with [`inspect_link`](crate::inspect_link).

use std::{
    io::{self, Read, Write},
    ops::Range,
    time::Duration,
};

use crate::{
    Code, CodeFormat, DetectorFailure, DetectorFailureReason, Direction, Error, GrayImage,
    IncompleteGeometry, Point, Recognition, Rect, SensitiveError, SensitiveKind, SensitiveRegion,
    SensitiveReport, Text, TextLine, Word, inspect_link,
    sensitive::{MAX_INPUT_BYTES, MAX_MATCHES, MAX_OCR_LINES},
};

const MAGIC: [u8; 4] = *b"MR\x01\0";
const HEADER: usize = 28;
/// The longest language tag a request or a reply may name.
pub const MAX_LANGUAGE: usize = 64;
/// The longest time a request may ask for.
pub const MAX_TIMEOUT: Duration = Duration::from_secs(60);
/// The largest reply: room for the engines' own limits on text, words and matches.
pub const MAX_REPLY: usize = 8 * 1024 * 1024;
const MAX_LANGUAGES: usize = 64;
const MAX_WORDS: usize = 64 * 1024;
const MAX_CODES: usize = 256;
const MAX_CODE_TEXT: usize = 64 * 1024;
const MAX_MESSAGE: usize = 512;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid recognition frame")
}

/// What the helper is asked: the picture's size, where it is, and how long to try.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    pub width: u32,
    pub height: u32,
    pub timeout: Duration,
    /// Preferred BCP 47 tag, or the Windows profile's own order.
    pub language: Option<String>,
    /// The handle of the section with the pixels, valid in the helper.
    pub section: u64,
}

impl Ask {
    /// The section's length: one byte of luminance a pixel, no padding.
    pub fn input_len(&self) -> io::Result<usize> {
        let count = u64::from(self.width) * u64::from(self.height);
        if count == 0
            || count > GrayImage::MAX_PIXELS as u64
            || self.section == 0
            || self.timeout < Duration::from_millis(1)
            || self.timeout > MAX_TIMEOUT
            || self.language.as_deref().is_some_and(|tag| !is_tag(tag))
        {
            return Err(invalid());
        }
        Ok(count as usize)
    }

    pub fn write(&self, mut out: impl Write) -> io::Result<()> {
        self.input_len()?;
        let tag = self.language.as_deref().unwrap_or_default().as_bytes();
        let mut frame = Vec::with_capacity(HEADER + tag.len());
        frame.extend(MAGIC);
        frame.extend(self.width.to_le_bytes());
        frame.extend(self.height.to_le_bytes());
        frame.extend((self.timeout.as_millis() as u32).to_le_bytes());
        frame.extend((tag.len() as u32).to_le_bytes());
        frame.extend(self.section.to_le_bytes());
        frame.extend(tag);
        out.write_all(&frame)
    }

    pub fn read(mut input: impl Read) -> io::Result<Self> {
        let mut header = [0; HEADER];
        input.read_exact(&mut header)?;
        let word = |at: usize| u32::from_le_bytes(header[at..at + 4].try_into().unwrap());
        let len = word(16) as usize;
        if header[..4] != MAGIC || len > MAX_LANGUAGE {
            return Err(invalid());
        }
        let mut tag = vec![0; len];
        input.read_exact(&mut tag)?;
        let ask = Self {
            width: word(4),
            height: word(8),
            timeout: Duration::from_millis(u64::from(word(12))),
            language: (len > 0)
                .then(|| String::from_utf8(tag).map_err(|_| invalid()))
                .transpose()?,
            section: u64::from_le_bytes(header[20..].try_into().unwrap()),
        };
        ask.input_len()?;
        Ok(ask)
    }
}

fn is_tag(tag: &str) -> bool {
    (1..=MAX_LANGUAGE).contains(&tag.len())
        && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Writes the helper's whole answer: a length, then either the stages' results or why the job
/// as a whole gave none.
pub fn write_reply(mut out: impl Write, result: &Result<Recognition, Error>) -> io::Result<()> {
    let mut body = Body::default();
    match result {
        Ok(recognition) => {
            body.byte(0);
            body.recognition(recognition);
        }
        Err(error) => {
            body.byte(1);
            body.error(error);
        }
    }
    if body.0.len() > MAX_REPLY {
        // Past every limit the engines keep to. Say so in place of a frame the parent refuses.
        body = Body::default();
        body.byte(1);
        body.error(&Error::Backend("the result was too large".into()));
    }
    let mut frame = Vec::with_capacity(8 + body.0.len());
    frame.extend(MAGIC);
    frame.extend((body.0.len() as u32).to_le_bytes());
    frame.append(&mut body.0);
    out.write_all(&frame)?;
    out.flush()
}

/// Reads one reply for a picture of this size and checks all of it.
pub fn read_reply(
    mut input: impl Read,
    (width, height): (u32, u32),
) -> io::Result<Result<Recognition, Error>> {
    let mut header = [0; 8];
    input.read_exact(&mut header)?;
    let len = u32::from_le_bytes(header[4..].try_into().unwrap()) as usize;
    if header[..4] != MAGIC || !(2..=MAX_REPLY).contains(&len) {
        return Err(invalid());
    }
    let mut body = vec![0; len];
    input.read_exact(&mut body)?;
    let mut parse = Parse {
        rest: &body,
        right: width as f32,
        bottom: height as f32,
    };
    let result = match parse.byte()? {
        0 => Ok(parse.recognition()?),
        1 => Err(parse.error()?),
        _ => return Err(invalid()),
    };
    if !parse.rest.is_empty() {
        return Err(invalid());
    }
    Ok(result)
}

#[derive(Default)]
struct Body(Vec<u8>);

impl Body {
    fn byte(&mut self, value: u8) {
        self.0.push(value);
    }

    fn number(&mut self, value: usize) {
        self.0.extend((value as u32).to_le_bytes());
    }

    fn real(&mut self, value: f32) {
        self.0.extend(value.to_le_bytes());
    }

    fn string(&mut self, value: &str) {
        self.number(value.len());
        self.0.extend(value.as_bytes());
    }

    fn rect(&mut self, rect: Rect) {
        for value in [rect.left, rect.top, rect.right, rect.bottom] {
            self.real(value);
        }
    }

    fn range(&mut self, range: &Range<usize>) {
        self.number(range.start);
        self.number(range.end);
    }

    /// Words of an error. Windows' own messages only: no recognised text is ever in one.
    fn message(&mut self, message: &str) {
        let mut end = message.len().min(MAX_MESSAGE);
        while !message.is_char_boundary(end) {
            end -= 1;
        }
        self.string(&message[..end]);
    }

    fn error(&mut self, error: &Error) {
        match error {
            Error::InvalidImage => self.byte(1),
            Error::Busy => self.byte(2),
            Error::Stalled => self.byte(3),
            Error::Cancelled => self.byte(4),
            Error::TimedOut => self.byte(5),
            Error::WorkerUnavailable => self.byte(6),
            Error::NoOcrLanguage => self.byte(7),
            Error::OcrImageTooLarge(max) => {
                self.byte(8);
                self.number(*max as usize);
            }
            Error::CodeImageTooLarge(max) => {
                self.byte(9);
                self.number(*max as usize);
            }
            Error::OcrPanicked => self.byte(10),
            Error::DecoderPanicked => self.byte(11),
            Error::PartialOcr(message) => {
                self.byte(12);
                self.message(message);
            }
            Error::Backend(message) => {
                self.byte(13);
                self.message(message);
            }
        }
    }

    fn kind(&mut self, kind: SensitiveKind) {
        use SensitiveKind::*;
        let (tag, index) = match kind {
            Email => (1, 0),
            Phone => (2, 0),
            Card => (3, 0),
            Iban => (4, 0),
            AwsKey => (5, 0),
            GitHubToken => (6, 0),
            SlackToken => (7, 0),
            Jwt => (8, 0),
            GenericSecret => (9, 0),
            Ipv4 => (10, 0),
            Ipv6 => (11, 0),
            Custom(index) => (12, index),
        };
        self.byte(tag);
        self.number(index);
    }

    fn recognition(&mut self, recognition: &Recognition) {
        match &recognition.text {
            Ok(text) => {
                self.byte(0);
                self.text(text);
            }
            Err(error) => {
                self.byte(1);
                self.error(error);
            }
        }
        match &recognition.codes {
            Ok(codes) => {
                self.byte(0);
                let sent = || {
                    codes
                        .iter()
                        .filter(|code| {
                            code.text.len() <= MAX_CODE_TEXT
                                && CodeFormat::from(code.format.to_string()) == code.format
                        })
                        .take(MAX_CODES)
                };
                self.number(sent().count());
                for code in sent() {
                    self.string(&code.format.to_string());
                    self.string(&code.text);
                    self.byte(u8::from(code.quad.is_some()));
                    for point in code.quad.into_iter().flatten() {
                        self.real(point.x);
                        self.real(point.y);
                    }
                }
            }
            Err(error) => {
                self.byte(1);
                self.error(error);
            }
        }
        match &recognition.sensitive {
            Ok(report) => {
                self.byte(0);
                self.report(report);
            }
            Err(error) => {
                self.byte(match error {
                    SensitiveError::InputLimit => 1,
                    SensitiveError::MatchLimit => 2,
                    SensitiveError::OcrUnavailable => 3,
                    SensitiveError::Interrupted(_) => 5,
                    // The rest are answers to bad custom rules, which the helper has none of.
                    _ => 4,
                });
                if let SensitiveError::Interrupted(error) = error {
                    self.error(error);
                }
            }
        }
    }

    fn text(&mut self, text: &Text) {
        self.string(text.language.as_deref().unwrap_or_default());
        self.byte(u8::from(text.direction == Direction::RightToLeft));
        self.real(text.angle.unwrap_or_default());
        self.real(text.scale);
        let available = || {
            text.available
                .iter()
                .filter(|tag| is_tag(tag))
                .take(MAX_LANGUAGES)
        };
        self.number(available().count());
        for tag in available() {
            self.string(tag);
        }
        self.number(text.lines().len());
        for line in text.lines() {
            self.string(line.text());
            let ranges = line.ranges();
            self.byte(u8::from(ranges.is_some()));
            self.number(line.words().len());
            for (i, word) in line.words().iter().enumerate() {
                match ranges {
                    Some(ranges) => self.range(&ranges[i]),
                    None => self.string(&word.text),
                }
                self.rect(word.bounds);
            }
        }
    }

    fn report(&mut self, report: &SensitiveReport) {
        self.number(report.regions.len());
        for region in &report.regions {
            self.kind(region.kind);
            self.number(region.line);
            self.rect(region.bounds);
        }
        self.number(report.incomplete_geometry.len());
        for gap in &report.incomplete_geometry {
            self.kind(gap.kind);
            self.number(gap.line);
            self.range(&gap.range);
        }
        self.number(report.unreconciled_lines.len());
        for &line in &report.unreconciled_lines {
            self.number(line);
        }
        self.number(report.failed_detectors.len());
        for failure in &report.failed_detectors {
            let DetectorFailureReason::Panicked = failure.reason;
            self.kind(failure.kind);
        }
    }
}

struct Parse<'a> {
    rest: &'a [u8],
    right: f32,
    bottom: f32,
}

impl<'a> Parse<'a> {
    fn take(&mut self, len: usize) -> io::Result<&'a [u8]> {
        let (taken, rest) = self.rest.split_at_checked(len).ok_or_else(invalid)?;
        self.rest = rest;
        Ok(taken)
    }

    fn byte(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn flag(&mut self) -> io::Result<bool> {
        match self.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(invalid()),
        }
    }

    fn number(&mut self) -> io::Result<usize> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()) as usize)
    }

    /// A count of things that each take at least `size` more bytes: checked against what is
    /// left before anything is allocated for them.
    fn count(&mut self, max: usize, size: usize) -> io::Result<usize> {
        let count = self.number()?;
        if count > max || count * size > self.rest.len() {
            return Err(invalid());
        }
        Ok(count)
    }

    fn real(&mut self) -> io::Result<f32> {
        let value = f32::from_le_bytes(self.take(4)?.try_into().unwrap());
        value.is_finite().then_some(value).ok_or_else(invalid)
    }

    fn string(&mut self, max: usize) -> io::Result<String> {
        let len = self.number()?;
        if len > max {
            return Err(invalid());
        }
        let bytes = self.take(len)?;
        Ok(std::str::from_utf8(bytes)
            .map_err(|_| invalid())?
            .to_owned())
    }

    fn range(&mut self) -> io::Result<Range<usize>> {
        let (start, end) = (self.number()?, self.number()?);
        if start > end {
            return Err(invalid());
        }
        Ok(start..end)
    }

    /// A box inside the picture. It may be empty: a word whose box was cut away keeps its text.
    fn rect(&mut self) -> io::Result<Rect> {
        let rect = Rect {
            left: self.real()?,
            top: self.real()?,
            right: self.real()?,
            bottom: self.real()?,
        };
        let inside = 0. <= rect.left
            && rect.left <= rect.right
            && rect.right <= self.right
            && 0. <= rect.top
            && rect.top <= rect.bottom
            && rect.bottom <= self.bottom;
        inside.then_some(rect).ok_or_else(invalid)
    }

    fn error(&mut self) -> io::Result<Error> {
        Ok(match self.byte()? {
            1 => Error::InvalidImage,
            2 => Error::Busy,
            3 => Error::Stalled,
            4 => Error::Cancelled,
            5 => Error::TimedOut,
            6 => Error::WorkerUnavailable,
            7 => Error::NoOcrLanguage,
            8 => Error::OcrImageTooLarge(self.number()? as u32),
            9 => Error::CodeImageTooLarge(self.number()? as u32),
            10 => Error::OcrPanicked,
            11 => Error::DecoderPanicked,
            12 => Error::PartialOcr(self.string(MAX_MESSAGE)?),
            13 => Error::Backend(self.string(MAX_MESSAGE)?),
            _ => return Err(invalid()),
        })
    }

    fn kind(&mut self) -> io::Result<SensitiveKind> {
        use SensitiveKind::*;
        let (tag, index) = (self.byte()?, self.number()?);
        if tag != 12 && index != 0 {
            return Err(invalid());
        }
        Ok(match tag {
            1 => Email,
            2 => Phone,
            3 => Card,
            4 => Iban,
            5 => AwsKey,
            6 => GitHubToken,
            7 => SlackToken,
            8 => Jwt,
            9 => GenericSecret,
            10 => Ipv4,
            11 => Ipv6,
            12 => Custom(index),
            _ => return Err(invalid()),
        })
    }

    fn recognition(&mut self) -> io::Result<Recognition> {
        let text = if self.flag()? {
            Err(self.error()?)
        } else {
            Ok(self.text()?)
        };
        let codes = if self.flag()? {
            Err(self.error()?)
        } else {
            Ok(self.codes()?)
        };
        let sensitive = match self.byte()? {
            // Regions are places in the text: without text there can be none.
            0 => Ok(self.report(text.as_ref().map_err(|_| invalid())?)?),
            1 => Err(SensitiveError::InputLimit),
            2 => Err(SensitiveError::MatchLimit),
            3 => Err(SensitiveError::OcrUnavailable),
            4 => Err(SensitiveError::Panicked),
            5 => Err(SensitiveError::Interrupted(self.error()?)),
            _ => return Err(invalid()),
        };
        Ok(Recognition {
            text,
            codes,
            sensitive,
        })
    }

    fn text(&mut self) -> io::Result<Text> {
        let language = self.string(MAX_LANGUAGE)?;
        if !language.is_empty() && !is_tag(&language) {
            return Err(invalid());
        }
        let direction = if self.flag()? {
            Direction::RightToLeft
        } else {
            Direction::LeftToRight
        };
        let (angle, scale) = (self.real()?, self.real()?);
        if angle.abs() > 360. || !(scale > 0. && scale <= 1.) {
            return Err(invalid());
        }
        let available = (0..self.count(MAX_LANGUAGES, 5)?)
            .map(|_| {
                let tag = self.string(MAX_LANGUAGE)?;
                is_tag(&tag).then_some(tag).ok_or_else(invalid)
            })
            .collect::<io::Result<_>>()?;
        let count = self.count(MAX_OCR_LINES, 9)?;
        let mut lines = Vec::with_capacity(count);
        let (mut bytes, mut words) = (0usize, 0usize);
        for _ in 0..count {
            let text = self.string(MAX_INPUT_BYTES)?;
            bytes += text.len();
            let matched = self.flag()?;
            let len = self.count(MAX_WORDS, if matched { 24 } else { 20 })?;
            words += len;
            if bytes > MAX_INPUT_BYTES || words > MAX_WORDS {
                return Err(invalid());
            }
            lines.push(if matched {
                let ranges = (0..len)
                    .map(|_| Ok((self.range()?, self.rect()?)))
                    .collect::<io::Result<_>>()?;
                TextLine::from_ranges(text, ranges).ok_or_else(invalid)?
            } else {
                let loose = (0..len)
                    .map(|_| {
                        Ok(Word {
                            text: self.string(MAX_INPUT_BYTES)?,
                            bounds: self.rect()?,
                        })
                    })
                    .collect::<io::Result<_>>()?;
                TextLine::from_loose_words(text, loose)
            });
        }
        let mut text = Text::in_order((!language.is_empty()).then_some(language), direction, lines);
        text.angle = (angle != 0.).then_some(angle);
        text.scale = scale;
        text.available = available;
        Ok(text)
    }

    fn codes(&mut self) -> io::Result<Vec<Code>> {
        (0..self.count(MAX_CODES, 9)?)
            .map(|_| {
                let name = self.string(32)?;
                let format = CodeFormat::from(name.as_str());
                if format == CodeFormat::UNSUPORTED_FORMAT {
                    return Err(invalid());
                }
                let text = self.string(MAX_CODE_TEXT)?;
                let quad = if self.flag()? {
                    let mut quad = [Point { x: 0., y: 0. }; 4];
                    for point in &mut quad {
                        *point = Point {
                            x: self.real()?,
                            y: self.real()?,
                        };
                        if !(0. ..=self.right).contains(&point.x)
                            || !(0. ..=self.bottom).contains(&point.y)
                        {
                            return Err(invalid());
                        }
                    }
                    Some(quad)
                } else {
                    None
                };
                Ok(Code {
                    format,
                    link: inspect_link(&text),
                    text,
                    quad,
                })
            })
            .collect()
    }

    fn report(&mut self, text: &Text) -> io::Result<SensitiveReport> {
        let line = |index: usize| {
            text.lines()
                .get(index)
                .map(|line| (index, line.text().len()))
                .ok_or_else(invalid)
        };
        let regions = (0..self.count(MAX_MATCHES, 25)?)
            .map(|_| {
                let kind = self.kind()?;
                let (line, _) = line(self.number()?)?;
                let bounds = self.rect()?;
                if !bounds.valid() {
                    return Err(invalid());
                }
                Ok(SensitiveRegion { kind, bounds, line })
            })
            .collect::<io::Result<_>>()?;
        let incomplete_geometry = (0..self.count(MAX_MATCHES, 17)?)
            .map(|_| {
                let kind = self.kind()?;
                let (line, len) = line(self.number()?)?;
                let range = self.range()?;
                if range.end > len {
                    return Err(invalid());
                }
                Ok(IncompleteGeometry { kind, line, range })
            })
            .collect::<io::Result<_>>()?;
        let unreconciled_lines = (0..self.count(MAX_OCR_LINES, 4)?)
            .map(|_| Ok(line(self.number()?)?.0))
            .collect::<io::Result<_>>()?;
        let failed_detectors = (0..self.count(256, 5)?)
            .map(|_| {
                Ok(DetectorFailure {
                    kind: self.kind()?,
                    reason: DetectorFailureReason::Panicked,
                })
            })
            .collect::<io::Result<_>>()?;
        Ok(SensitiveReport {
            regions,
            incomplete_geometry,
            unreconciled_lines,
            failed_detectors,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: f32, top: f32, right: f32, bottom: f32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    fn sample() -> Recognition {
        let word = |text: &str, x: f32| Word {
            text: text.into(),
            bounds: rect(x, 10., x + 40., 22.),
        };
        let matched = TextLine::new(
            "Şifre: a@example.test".into(),
            vec![word("Şifre:", 5.), word("a@example.test", 50.)],
        )
        .unwrap();
        // The engine's words are not in its line: the line keeps its text and loose boxes.
        let loose = TextLine::new("one two".into(), vec![word("three", 100.)]).unwrap();
        let bare = TextLine::new("no boxes at all".into(), Vec::new()).unwrap();
        let mut text = Text::new(
            Some("tr-TR".into()),
            Direction::LeftToRight,
            vec![matched, loose, bare],
        );
        text.angle = Some(-7.5);
        text.scale = 0.5;
        text.available = vec!["tr-TR".into(), "en-US".into()];
        Recognition {
            sensitive: Ok(SensitiveReport {
                regions: vec![SensitiveRegion {
                    kind: SensitiveKind::Email,
                    bounds: rect(50., 10., 90., 22.),
                    line: 0,
                }],
                incomplete_geometry: vec![IncompleteGeometry {
                    kind: SensitiveKind::Custom(3),
                    line: 1,
                    range: 0..3,
                }],
                unreconciled_lines: vec![1, 2],
                failed_detectors: vec![DetectorFailure {
                    kind: SensitiveKind::Iban,
                    reason: DetectorFailureReason::Panicked,
                }],
            }),
            text: Ok(text),
            codes: Ok(vec![
                Code {
                    format: CodeFormat::QR_CODE,
                    text: "https://example.test/a".into(),
                    quad: Some([
                        Point { x: 1., y: 2. },
                        Point { x: 30., y: 2. },
                        Point { x: 30., y: 31. },
                        Point { x: 1., y: 31. },
                    ]),
                    link: inspect_link("https://example.test/a"),
                },
                Code {
                    format: CodeFormat::EAN_13,
                    text: "4006381333931".into(),
                    quad: None,
                    link: None,
                },
            ]),
        }
    }

    fn sent(result: &Result<Recognition, Error>) -> Vec<u8> {
        let mut bytes = Vec::new();
        write_reply(&mut bytes, result).unwrap();
        bytes
    }

    fn same(a: &Recognition, b: &Recognition) {
        assert_eq!(format!("{:?}", a.codes), format!("{:?}", b.codes));
        assert_eq!(format!("{:?}", a.sensitive), format!("{:?}", b.sensitive));
        match (&a.text, &b.text) {
            (Ok(a), Ok(b)) => {
                assert_eq!(
                    (&a.language, a.direction, a.angle, a.scale, &a.available),
                    (&b.language, b.direction, b.angle, b.scale, &b.available)
                );
                assert_eq!(a.copy_all(), b.copy_all());
                assert_eq!(a.lines().len(), b.lines().len());
                for (a, b) in a.lines().iter().zip(b.lines()) {
                    assert_eq!((a.words(), a.ranges()), (b.words(), b.ranges()));
                    assert_eq!(a.bounds(), b.bounds());
                }
            }
            (a, b) => assert_eq!(a.as_ref().err(), b.as_ref().err()),
        }
    }

    #[test]
    fn a_reply_comes_back_as_it_was_sent() {
        let first = sample();
        let bytes = sent(&Ok(sample()));
        same(
            &first,
            &read_reply(&bytes[..], (200, 100)).unwrap().unwrap(),
        );
        // Each stage's own failure travels with the others' results.
        for (text, codes) in [
            (Error::NoOcrLanguage, Error::CodeImageTooLarge(16_384)),
            (Error::OcrImageTooLarge(10_000), Error::DecoderPanicked),
            (Error::OcrPanicked, Error::InvalidImage),
            (
                Error::PartialOcr("words: 0x80004005".into()),
                Error::WorkerUnavailable,
            ),
            (Error::Backend("ı".repeat(400)), Error::Busy),
        ] {
            let failed = Recognition {
                text: Err(text.clone()),
                codes: Err(codes),
                sensitive: Err(SensitiveError::OcrUnavailable),
            };
            let bytes = sent(&Ok(failed));
            let back = read_reply(&bytes[..], (200, 100)).unwrap().unwrap();
            match (text, back.text.unwrap_err()) {
                // A long message is cut at a whole character.
                (Error::Backend(long), Error::Backend(cut)) => {
                    assert_eq!(cut.len(), MAX_MESSAGE);
                    assert!(long.starts_with(&cut));
                }
                (sent, back) => assert_eq!(sent, back),
            }
            assert!(back.codes.is_err());
        }
        for error in [Error::Cancelled, Error::TimedOut, Error::Stalled] {
            let bytes = sent(&Err(error.clone()));
            assert_eq!(
                read_reply(&bytes[..], (9, 9)).unwrap().err().unwrap(),
                error
            );
        }
        for error in [
            SensitiveError::InputLimit,
            SensitiveError::MatchLimit,
            SensitiveError::Panicked,
            SensitiveError::Interrupted(Error::TimedOut),
        ] {
            let told = error.to_string();
            let bytes = sent(&Ok(Recognition {
                sensitive: Err(error),
                ..sample()
            }));
            let back = read_reply(&bytes[..], (200, 100)).unwrap().unwrap();
            assert_eq!(back.sensitive.unwrap_err().to_string(), told);
        }
    }

    #[test]
    fn a_reply_with_a_box_outside_the_picture_is_refused() {
        let bytes = sent(&Ok(sample()));
        // The same bytes are a fine answer about the picture they describe, and none about a
        // smaller one.
        assert!(read_reply(&bytes[..], (140, 31)).is_ok());
        assert!(read_reply(&bytes[..], (139, 31)).is_err());
        assert!(read_reply(&bytes[..], (140, 30)).is_err());
    }

    /// Any cut and any changed byte is refused or read as something that keeps every rule:
    /// nothing panics, and nothing asks for more memory than the frame holds.
    #[test]
    fn a_damaged_reply_never_panics_and_keeps_the_rules() {
        let bytes = sent(&Ok(sample()));
        for len in 0..bytes.len() {
            assert!(read_reply(&bytes[..len], (200, 100)).is_err(), "{len}");
        }
        let mut longer = bytes.clone();
        longer[4..8].copy_from_slice(&((bytes.len() - 8 + 1) as u32).to_le_bytes());
        longer.push(0);
        assert!(read_reply(&longer[..], (200, 100)).is_err());
        for at in 0..bytes.len() {
            for value in [0, 1, 2, 0x7f, 0x80, 0xc0, 0xff] {
                let mut bad = bytes.clone();
                bad[at] = value;
                if let Ok(Ok(result)) = read_reply(&bad[..], (200, 100))
                    && let Ok(text) = &result.text
                {
                    let _ = text.copy_all();
                    for line in text.lines() {
                        for word in line.words() {
                            assert!(word.bounds.left >= 0. && word.bounds.right <= 200.);
                        }
                    }
                    if let Ok(report) = &result.sensitive {
                        for region in &report.regions {
                            assert!(region.bounds.valid() && region.line < text.lines().len());
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_request_is_checked_on_both_sides() {
        let ask = Ask {
            width: 640,
            height: 480,
            timeout: Duration::from_secs(12),
            language: Some("en-GB".into()),
            section: 0x1234,
        };
        let mut bytes = Vec::new();
        ask.write(&mut bytes).unwrap();
        assert_eq!(Ask::read(&bytes[..]).unwrap(), ask);
        assert_eq!(ask.input_len().unwrap(), 640 * 480);
        let plain = Ask {
            language: None,
            ..ask.clone()
        };
        let mut short = Vec::new();
        plain.write(&mut short).unwrap();
        assert_eq!(short.len(), HEADER);
        assert_eq!(Ask::read(&short[..]).unwrap(), plain);
        for bad in [
            Ask {
                width: 0,
                ..ask.clone()
            },
            Ask {
                width: u32::MAX,
                height: u32::MAX,
                ..ask.clone()
            },
            Ask {
                section: 0,
                ..ask.clone()
            },
            Ask {
                timeout: Duration::ZERO,
                ..ask.clone()
            },
            Ask {
                timeout: MAX_TIMEOUT + Duration::from_millis(1),
                ..ask.clone()
            },
            Ask {
                language: Some("en GB".into()),
                ..ask.clone()
            },
            Ask {
                language: Some("a".repeat(65)),
                ..ask.clone()
            },
        ] {
            assert!(bad.write(Vec::new()).is_err(), "{bad:?}");
        }
        for (at, value) in [(0, 0), (2, 9), (16, 200), (30, b' ')] {
            let mut bad = bytes.clone();
            bad[at] = value;
            assert!(Ask::read(&bad[..]).is_err(), "{at}");
        }
        assert!(Ask::read(&bytes[..bytes.len() - 1]).is_err());
    }
}
