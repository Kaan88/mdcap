use percent_encoding::percent_decode_str;
use rxing::{
    BarcodeFormat, BinaryBitmap, DecodeHints, Luma8Source, LuminanceSource, MultiFormatReader,
    RXingResult,
    common::{BitMatrix, HybridBinarizer},
    multi::MultipleBarcodeReader,
    qrcode::cpp_port::QrReader,
};
use unicode_security::{MixedScript, confusable_detection::skeleton};
use url::Url;

use crate::{Control, Error, GrayImage, Point, Rect};

/// Symbology reported by the decoder.
pub use rxing::BarcodeFormat as CodeFormat;

#[derive(Clone, Debug, PartialEq)]
pub struct Code {
    pub format: CodeFormat,
    pub text: String,
    /// Clockwise corners in input-image pixels. Linear barcodes have an
    /// estimated extent. Some decoder results provide no usable position.
    pub quad: Option<[Point; 4]>,
    pub link: Option<InspectedLink>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkScheme {
    Http,
    Https,
    Mailto,
    Tel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkFlag {
    Punycode,
    LookAlike,
    Shortener,
    UserInfo,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InspectedLink {
    pub scheme: LinkScheme,
    /// Canonical URL. Show this in full before offering activation.
    pub target: String,
    /// Canonical ASCII destination host, with IPv6 brackets if applicable.
    /// For mailto, recipients are visible in the full target.
    pub host: Option<String>,
    pub flags: Vec<LinkFlag>,
}

const SHORTENERS: &[&str] = &[
    "amzn.to",
    "bit.do",
    "bit.ly",
    "buff.ly",
    "cutt.ly",
    "goo.gl",
    "is.gd",
    "lnkd.in",
    "ow.ly",
    "rb.gy",
    "rebrand.ly",
    "shorturl.at",
    "t.co",
    "tiny.cc",
    "tinyurl.com",
    "trib.al",
];

/// Offline, allowlist-only link inspection. No resolution or redirect following.
pub fn inspect_link(text: &str) -> Option<InspectedLink> {
    let text = text.trim_matches(' ');
    if text.chars().any(|c| c.is_control() || c.is_whitespace() || matches!(
        c, '\\' | '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    )) {
        return None;
    }
    let (_, destination) = text.split_once(':')?;
    let url = Url::parse(text).ok()?;
    let scheme = match url.scheme() {
        "http" => LinkScheme::Http,
        "https" => LinkScheme::Https,
        "mailto" => LinkScheme::Mailto,
        "tel" => LinkScheme::Tel,
        _ => return None,
    };
    let mut flags = Vec::new();
    let host = match scheme {
        LinkScheme::Http | LinkScheme::Https => {
            let authority = destination.strip_prefix("//")?;
            if authority.starts_with('/') {
                return None;
            }
            if authority.split(['/', '?', '#']).next()?.contains('@') {
                flags.push(LinkFlag::UserInfo);
            }
            let host = url.host_str()?;
            let labels = host.trim_end_matches('.');
            if labels.split('.').any(|label| label.starts_with("xn--")) {
                flags.push(LinkFlag::Punycode);
            }
            let (unicode, _) = idna::domain_to_unicode(labels);
            let authority_host = authority
                .split(['/', '?', '#'])
                .next()?
                .rsplit('@')
                .next()?;
            let source_host = if authority_host.starts_with('[') {
                authority_host.split_once(']')?.0
            } else {
                authority_host.split(':').next()?
            };
            // URL parsing already rejects malformed percent escapes in the
            // host. Decode that component before inspecting IDNA mappings.
            let decoded_host = percent_decode_str(source_host).decode_utf8().ok()?;
            if unicode.split('.').any(looks_confusable)
                || (!decoded_host.is_ascii() && unicode.is_ascii())
            {
                flags.push(LinkFlag::LookAlike);
            }
            if SHORTENERS.iter().any(|entry| {
                labels == *entry
                    || labels
                        .strip_suffix(entry)
                        .is_some_and(|prefix| prefix.ends_with('.'))
            }) {
                flags.push(LinkFlag::Shortener);
            }
            Some(host.to_owned())
        }
        LinkScheme::Mailto => {
            // No authority form or encoded control characters reaching a mail handler.
            if !url.cannot_be_a_base()
                || url.fragment().is_some()
                || encoded_control(text)
                || !url.path().split(',').all(|recipient| {
                    recipient
                        .rsplit_once('@')
                        .is_some_and(|(name, domain)| !name.is_empty() && !domain.is_empty())
                })
            {
                return None;
            }
            None
        }
        LinkScheme::Tel => {
            let number = url.path().strip_prefix('+').unwrap_or(url.path());
            if !url.cannot_be_a_base()
                || url.query().is_some()
                || url.fragment().is_some()
                || !number.bytes().any(|c| c.is_ascii_digit())
                || !number
                    .bytes()
                    .all(|c| c.is_ascii_digit() || matches!(c, b'-' | b'.' | b'(' | b')'))
            {
                return None;
            }
            None
        }
    };
    Some(InspectedLink {
        scheme,
        target: url.into(),
        host,
        flags,
    })
}

fn looks_confusable(label: &str) -> bool {
    !label.is_ascii()
        && (!label.is_single_script()
            || skeleton(label).all(|c| c.is_ascii_alphanumeric() || c == '-'))
}

fn encoded_control(text: &str) -> bool {
    text.as_bytes().windows(3).any(|part| {
        part[0] == b'%'
            && std::str::from_utf8(&part[1..])
                .ok()
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                .is_some_and(|byte| byte.is_ascii_control())
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Area {
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
}

impl Area {
    fn width(self) -> u32 {
        self.right - self.left
    }
    fn height(self) -> u32 {
        self.bottom - self.top
    }

    fn around(self, quad: [Point; 4]) -> Self {
        let bounds = quad_bounds(quad);
        Self {
            left: (bounds.left.floor() as u32).clamp(self.left, self.right),
            top: (bounds.top.floor() as u32).clamp(self.top, self.bottom),
            right: (bounds.right.ceil() as u32).clamp(self.left, self.right),
            bottom: (bounds.bottom.ceil() as u32).clamp(self.top, self.bottom),
        }
    }

    fn remaining(self, symbol: Self) -> [Self; 4] {
        [
            Self {
                right: symbol.left,
                ..self
            },
            Self {
                left: symbol.right,
                ..self
            },
            Self {
                bottom: symbol.top,
                ..self
            },
            Self {
                top: symbol.bottom,
                ..self
            },
        ]
    }

    fn quadrants(self) -> [Self; 4] {
        // Overlap seams so a symbol near the center can still have a quiet zone.
        let (x, y) = (self.width(), self.height());
        let left = Self {
            right: self.left + x * 3 / 5,
            ..self
        };
        let right = Self {
            left: self.left + x * 2 / 5,
            ..self
        };
        [
            Self {
                bottom: self.top + y * 3 / 5,
                ..left
            },
            Self {
                bottom: self.top + y * 3 / 5,
                ..right
            },
            Self {
                top: self.top + y * 2 / 5,
                ..left
            },
            Self {
                top: self.top + y * 2 / 5,
                ..right
            },
        ]
    }
}

pub fn decode(image: &GrayImage, control: &Control) -> Result<Vec<Code>, Error> {
    let (width, height) = image.dimensions();
    // rxing 0.9.4 accumulates QR runs and sums diagonal runs in u16.
    // Leave headroom for multiple runs and signed decoder intermediates.
    const MAX_DECODER_DIMENSION: u32 = 16_384;
    if width.max(height) > MAX_DECODER_DIMENSION {
        return Err(Error::CodeImageTooLarge(MAX_DECODER_DIMENSION));
    }
    let source = Luma8Source::new_with_slice(image.pixels(), width, height)
        .map_err(|_| Error::InvalidImage)?;
    let hints = DecodeHints {
        TryHarder: Some(true),
        AlsoInverted: Some(true),
        ..DecodeHints::default()
    };
    let full = Area {
        left: 0,
        top: 0,
        right: width,
        bottom: height,
    };
    if width < 8 || height < 8 {
        return Ok(Vec::new());
    }
    let mut codes = Vec::new();
    let mut full_bitmap = BinaryBitmap::new(HybridBinarizer::new(source.clone()));
    control.check()?;
    if let Ok(results) = QrReader.decode_multiple_with_hints(&mut full_bitmap, &hints) {
        for result in results {
            insert(
                &mut codes,
                code(&result, full, full_bitmap.get_black_matrix()),
            );
        }
    }
    drop(full_bitmap);

    let mut reader = MultiFormatReader::default();
    reader.set_hints(&hints);
    let mut search = vec![full];
    let mut next = 0;
    // Bound repeated binarization even for dense or ambiguous images.
    while let Some(&area) = search.get(next).filter(|_| next < 40) {
        next += 1;
        control.check()?;
        let crop = source
            .crop(
                area.left as usize,
                area.top as usize,
                area.width() as usize,
                area.height() as usize,
            )
            .map_err(|_| Error::InvalidImage)?;
        let mut bitmap = BinaryBitmap::new(HybridBinarizer::new(crop));
        let remainder = match reader.decode_with_state(&mut bitmap) {
            Ok(result) => {
                let found = code(&result, area, bitmap.get_black_matrix());
                let remaining = found.quad.map(|quad| area.remaining(area.around(quad)));
                insert(&mut codes, found);
                remaining
            }
            Err(_) if area == full && width >= 80 && height >= 80 => Some(full.quadrants()),
            Err(_) => None,
        };
        for piece in remainder.into_iter().flatten() {
            if piece != area
                && piece.width() >= 16
                && piece.height() >= 12
                && !search.contains(&piece)
            {
                search.push(piece);
            }
        }
    }
    codes.sort_by(|a, b| match (a.quad, b.quad) {
        (Some(a), Some(b)) => {
            let (a, b) = (quad_bounds(a), quad_bounds(b));
            a.top
                .total_cmp(&b.top)
                .then_with(|| a.left.total_cmp(&b.left))
        }
        _ => a.quad.is_none().cmp(&b.quad.is_none()),
    });
    Ok(codes)
}

fn insert(codes: &mut Vec<Code>, found: Code) {
    let duplicate = codes.iter().any(|code| {
        code.format == found.format
            && code.text == found.text
            && match (code.quad, found.quad) {
                (Some(a), Some(b)) => {
                    let (a, b) = (quad_bounds(a), quad_bounds(b));
                    let overlap = (a.right.min(b.right) - a.left.max(b.left)).max(0.)
                        * (a.bottom.min(b.bottom) - a.top.max(b.top)).max(0.);
                    let area = |r: Rect| (r.right - r.left) * (r.bottom - r.top);
                    overlap > 0.35 * area(a).min(area(b))
                }
                _ => true,
            }
    });
    if !duplicate {
        codes.push(found);
    }
}

fn code(result: &RXingResult, area: Area, black: &BitMatrix) -> Code {
    let format = *result.getBarcodeFormat();
    let text = result.getText().to_owned();
    let mut points: Vec<_> = result
        .getPoints()
        .iter()
        .filter(|point| point.x.is_finite() && point.y.is_finite())
        .map(|point| Point {
            x: point.x,
            y: point.y,
        })
        .collect();
    let quad = match points.as_slice() {
        [] | [_] => None,
        [a, b, ..] if is_linear(format) => linear_quad(*a, *b, black, result),
        [a, b] => linear_quad(*a, *b, black, result),
        [bl, tl, tr] if format == BarcodeFormat::QR_CODE => {
            // The traditional QR reader reports three finder centers.
            let fourth = Point {
                x: tr.x + bl.x - tl.x,
                y: tr.y + bl.y - tl.y,
            };
            Some([*tl, *tr, fourth, *bl])
        }
        [_, _, _, _] => {
            let center = Point {
                x: points.iter().map(|p| p.x).sum::<f32>() / 4.,
                y: points.iter().map(|p| p.y).sum::<f32>() / 4.,
            };
            let angle = |p: &Point| (p.y - center.y).atan2(p.x - center.x);
            points.sort_by(|a, b| angle(a).total_cmp(&angle(b)));
            Some([points[0], points[1], points[2], points[3]])
        }
        _ => {
            let bounds = points
                .iter()
                .map(|p| Rect {
                    left: p.x,
                    top: p.y,
                    right: p.x,
                    bottom: p.y,
                })
                .reduce(Rect::union)
                .unwrap();
            Some(rect_quad(bounds))
        }
    }
    .map(|quad| {
        quad.map(|p| Point {
            x: p.x.clamp(0., area.width() as f32) + area.left as f32,
            y: p.y.clamp(0., area.height() as f32) + area.top as f32,
        })
    });
    Code {
        format,
        link: inspect_link(&text),
        text,
        quad,
    }
}

fn is_linear(format: CodeFormat) -> bool {
    !matches!(
        format,
        BarcodeFormat::QR_CODE
            | BarcodeFormat::MICRO_QR_CODE
            | BarcodeFormat::RECTANGULAR_MICRO_QR_CODE
            | BarcodeFormat::DATA_MATRIX
            | BarcodeFormat::AZTEC
            | BarcodeFormat::MAXICODE
            | BarcodeFormat::PDF_417
    )
}

fn linear_quad(a: Point, b: Point, black: &BitMatrix, result: &RXingResult) -> Option<[Point; 4]> {
    let length = (b.x - a.x).hypot(b.y - a.y);
    if length < 1. {
        return None;
    }
    let (dx, dy) = ((b.x - a.x) / length, (b.y - a.y) / length);
    let position = |along: f32, normal: f32| Point {
        x: a.x + dx * along - dy * normal,
        y: a.y + dy * along + dx * normal,
    };
    let inverted = result
        .getRXingResultMetadata()
        .contains_key(&rxing::RXingResultMetadataType::IS_INVERTED);
    let ink = |p: Point| {
        p.x >= 0.
            && p.y >= 0.
            && p.x < black.width() as f32
            && p.y < black.height() as f32
            && black.get(p.x as u32, p.y as u32) != inverted
    };
    let probes = 24;
    let active = |normal: f32| {
        (1..=probes)
            .filter(|i| ink(position(length * *i as f32 / (probes + 1) as f32, normal)))
            .count()
            >= 5
    };
    let edge = |sign: f32| {
        ((1..=black.width().max(black.height()).min(2048))
            .take_while(|&i| active(i as f32 * sign))
            .last()
            .unwrap_or(0) as f32
            + 1.)
            * sign
    };
    let (low, high) = (edge(-1.), edge(1.));
    let padding = (length * 0.025).clamp(2., 12.);
    Some([
        position(-padding, low),
        position(length + padding, low),
        position(length + padding, high),
        position(-padding, high),
    ])
}

fn quad_bounds(quad: [Point; 4]) -> Rect {
    quad.into_iter()
        .map(|p| Rect {
            left: p.x,
            top: p.y,
            right: p.x,
            bottom: p.y,
        })
        .reduce(Rect::union)
        .unwrap()
}

fn rect_quad(r: Rect) -> [Point; 4] {
    [
        Point {
            x: r.left,
            y: r.top,
        },
        Point {
            x: r.right,
            y: r.top,
        },
        Point {
            x: r.right,
            y: r.bottom,
        },
        Point {
            x: r.left,
            y: r.bottom,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{OcrEngine, Recognizer, Request, SensitiveDetector, Text};
    use rxing::{MultiFormatWriter, Writer};
    use std::time::Duration;

    struct NoOcr;
    impl OcrEngine for NoOcr {
        fn recognize(&self, _: &GrayImage, _: Option<&str>, _: &Control) -> Result<Text, Error> {
            Err(Error::NoOcrLanguage)
        }
    }

    #[test]
    fn decodes_qr_and_linear_barcodes_in_one_image_including_duplicate_payloads() {
        let (width, height) = (760, 520);
        let mut pixels = vec![255; (width * height) as usize];
        let cases = [
            (
                "https://example.com/path",
                BarcodeFormat::QR_CODE,
                20,
                30,
                168,
                168,
            ),
            (
                "https://example.com/path",
                BarcodeFormat::QR_CODE,
                350,
                34,
                168,
                168,
            ),
            ("MDCAP128", BarcodeFormat::CODE_128, 280, 268, 360, 70),
            ("MDCAP128", BarcodeFormat::CODE_128, 280, 394, 360, 70),
        ];
        for (value, format, left, top, w, h) in cases {
            let bits = MultiFormatWriter.encode(value, &format, w, h).unwrap();
            for y in 0..bits.height() {
                for x in 0..bits.width() {
                    if bits.get(x, y) {
                        pixels[((top + y) * width + left + x) as usize] = 0;
                    }
                }
            }
        }
        let runner = Recognizer::new(NoOcr, SensitiveDetector::default());
        let result = runner
            .start(Request {
                image: GrayImage::new(width, height, pixels).unwrap(),
                language: None,
                timeout: Duration::from_secs(8),
            })
            .unwrap()
            .wait()
            .unwrap();
        let codes = result.codes.unwrap();
        assert_eq!(codes.len(), cases.len(), "{codes:?}");
        for (code, (value, format, x, y, w, h)) in codes.iter().zip(cases) {
            assert_eq!((code.text.as_str(), code.format), (value, format));
            let bounds = quad_bounds(code.quad.unwrap());
            assert!(
                bounds.left >= x as f32 - 10. && bounds.right <= x as f32 + w as f32 + 10.,
                "{bounds:?}"
            );
            assert!(
                bounds.top >= y as f32 - 10. && bounds.bottom <= y as f32 + h as f32 + 10.,
                "{bounds:?}"
            );
            assert!(bounds.right - bounds.left > w as f32 * 0.45, "{bounds:?}");
            assert!(bounds.bottom - bounds.top > h as f32 * 0.45, "{bounds:?}");
        }
        assert_eq!(
            codes[0].link.as_ref().unwrap().host.as_deref(),
            Some("example.com")
        );
    }

    #[test]
    fn link_allowlist_and_browser_canonicalization() {
        let link = inspect_link("HTTPS://trusted.example@www.bit.ly./a").unwrap();
        assert_eq!(link.scheme, LinkScheme::Https);
        assert_eq!(link.host.as_deref(), Some("www.bit.ly."));
        assert_eq!(link.flags, [LinkFlag::UserInfo, LinkFlag::Shortener]);
        assert_eq!(
            inspect_link("http://0x7f.1/a").unwrap().host.as_deref(),
            Some("127.0.0.1")
        );
        assert_eq!(
            inspect_link("https://[::1]/").unwrap().host.as_deref(),
            Some("[::1]")
        );
        assert_eq!(
            inspect_link("mailto:test@example.com?subject=Hello%20there")
                .unwrap()
                .scheme,
            LinkScheme::Mailto
        );
        assert_eq!(
            inspect_link("tel:+1-202-555-0123").unwrap().scheme,
            LinkScheme::Tel
        );
        for bad in [
            "javascript:alert(1)",
            "data:text/plain,hello",
            "file:///C:/hi",
            "//example.com",
            "https:example.com",
            "https:///example.com",
            "https://",
            "https://good.example\\@bad.example",
            "https://good.example\u{202e}",
            "https://ex\nample.com",
            "mailto://example.com",
            "mailto:a@b.com?subject=x%0AY",
            "tel:hello",
            "tel:+",
        ] {
            assert!(inspect_link(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn percent_encoded_idn_and_literal_host_get_identical_warnings() {
        let literal = inspect_link("https://user@ａｐｐｌｅ.com:8443/").unwrap();
        let encoded =
            percent_encoding::utf8_percent_encode("ａｐｐｌｅ", percent_encoding::NON_ALPHANUMERIC);
        let escaped = inspect_link(&format!("https://user@{encoded}.com:8443/")).unwrap();
        assert_eq!(escaped, literal);
        assert_eq!(escaped.host.as_deref(), Some("apple.com"));
        assert_eq!(escaped.flags, [LinkFlag::UserInfo, LinkFlag::LookAlike]);
        let userinfo_only = inspect_link(&format!("https://{encoded}@apple.com:8443/")).unwrap();
        assert_eq!(userinfo_only.flags, [LinkFlag::UserInfo]);
        assert!(inspect_link("https://apple%ff.com/").is_none());
    }

    #[test]
    fn long_target_keeps_the_canonical_host_and_complete_path() {
        let path = "a".repeat(4096);
        let link = inspect_link(&format!("https://user@example.test/{path}?final=1")).unwrap();
        assert_eq!(link.host.as_deref(), Some("example.test"));
        assert_eq!(
            link.target,
            format!("https://user@example.test/{path}?final=1")
        );
        assert_eq!(
            Url::parse(&link.target).unwrap().host_str(),
            link.host.as_deref()
        );
    }

    #[test]
    fn detects_idn_lookalikes_without_flagging_all_idns_as_confusable() {
        let spoof = inspect_link("https://аpple.com").unwrap();
        assert_eq!(spoof.flags, [LinkFlag::Punycode, LinkFlag::LookAlike]);
        assert_eq!(spoof.host.as_deref(), Some("xn--pple-43d.com"));
        assert_eq!(inspect_link(&spoof.target), Some(spoof));
        assert_eq!(
            inspect_link("https://例え.jp").unwrap().flags,
            [LinkFlag::Punycode]
        );
        assert_eq!(
            inspect_link("https://ａｐｐｌｅ.com").unwrap().flags,
            [LinkFlag::LookAlike]
        );
        assert!(inspect_link("https://notbit.ly").unwrap().flags.is_empty());
    }
}
