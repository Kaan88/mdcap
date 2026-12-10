use std::{
    net::{Ipv4Addr, Ipv6Addr},
    ops::Range,
    sync::LazyLock,
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use regex::{Regex, RegexBuilder};

use crate::{Error, Rect, Text};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SensitiveKind {
    Email,
    Phone,
    Card,
    Iban,
    AwsKey,
    GitHubToken,
    SlackToken,
    Jwt,
    GenericSecret,
    Ipv4,
    Ipv6,
    /// Index into the supplied custom patterns, starting at zero.
    Custom(usize),
}

/// A suggested redaction in image pixels. The match itself is omitted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SensitiveRegion {
    pub kind: SensitiveKind,
    pub bounds: Rect,
    pub line: usize,
}

#[derive(Default)]
pub struct SensitiveDetector {
    custom: Vec<Regex>,
}

impl SensitiveDetector {
    /// Compile user rules once on settings changes. Match each logical OCR line
    /// independently using Rust regex syntax. Empty matches are ignored.
    pub fn new(patterns: &[impl AsRef<str>]) -> Result<Self, regex::Error> {
        let custom = patterns
            .iter()
            .map(|pattern| {
                RegexBuilder::new(pattern.as_ref())
                    .size_limit(256 * 1024)
                    .build()
            })
            .collect::<Result<_, _>>()?;
        Ok(Self { custom })
    }

    pub fn detect(&self, text: &Text) -> Vec<SensitiveRegion> {
        self.detect_with(text, || Ok(()))
            .expect("unbounded detector has no stop signal")
    }

    pub(crate) fn detect_with(
        &self,
        text: &Text,
        check: impl Fn() -> Result<(), Error>,
    ) -> Result<Vec<SensitiveRegion>, Error> {
        let mut regions = Vec::new();
        for (index, line) in text.lines().iter().enumerate() {
            let mut matches = Vec::new();
            let source = line.text();
            for rule in BUILTIN.iter() {
                check()?;
                for captures in rule.regex.captures_iter(source) {
                    check()?;
                    let candidate = captures.get(1).or_else(|| captures.get(0)).unwrap();
                    if let Some(range) = (rule.validate)(source, candidate.range()) {
                        add_match(&mut matches, rule.kind, range);
                    }
                }
            }
            for (rule, regex) in self.custom.iter().enumerate() {
                check()?;
                for hit in regex.find_iter(source).filter(|hit| !hit.is_empty()) {
                    check()?;
                    add_match(&mut matches, SensitiveKind::Custom(rule), hit.range());
                }
            }
            matches.sort_by_key(|(_, range)| (range.start, range.end));
            for (kind, range) in matches {
                let region = SensitiveRegion {
                    kind,
                    bounds: line.bounds_for(range),
                    line: index,
                };
                if !regions.contains(&region) {
                    regions.push(region);
                }
            }
        }
        Ok(regions)
    }
}

fn add_match(
    matches: &mut Vec<(SensitiveKind, Range<usize>)>,
    kind: SensitiveKind,
    range: Range<usize>,
) {
    if !matches
        .iter()
        .any(|(_, previous)| previous.start <= range.start && previous.end >= range.end)
    {
        matches.push((kind, range));
    }
}

struct Rule {
    regex: Regex,
    kind: SensitiveKind,
    validate: fn(&str, Range<usize>) -> Option<Range<usize>>,
}

static BUILTIN: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    use SensitiveKind::*;
    [
        rule(Email, r"[A-Za-z0-9.!#$%&'*+/=?^_`{|}~-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+", email),
        rule(AwsKey, r"\b(?:AKIA|ASIA|ABIA|ACCA)[A-Z0-9]{16}\b", accept),
        rule(AwsKey, r#"(?i)\baws_secret_access_key\s*["']?\s*[:=]\s*["']?([A-Z0-9/+=]{40})"#, token_boundary),
        rule(GitHubToken, r"\b(?:gh[pousr]_[A-Za-z0-9]{36}|github_pat_[A-Za-z0-9]{22}_[A-Za-z0-9]{59})\b", accept),
        rule(SlackToken, r"\b(?:xox[bp]-[0-9]{8,16}-(?:[0-9]{8,16}-){0,2}[A-Za-z0-9]{24,64}|xox[asr]-[0-9]{8,16}-(?:[0-9]{8,16}-){0,2}[A-Za-z0-9]{24,64}|xapp-[0-9]+-[A-Z0-9]+-[0-9]+-[A-Za-z0-9]{24,128})", token_boundary),
        rule(Jwt, r"\beyJ[A-Za-z0-9_-]{5,512}\.[A-Za-z0-9_-]{3,8192}\.[A-Za-z0-9_-]{8,1024}", jwt),
        rule(Iban, r"(?i)\b[A-Z]{2}[0-9]{2}", iban),
        rule(Ipv6, r"[A-Fa-f0-9:][A-Fa-f0-9:.]*:[A-Fa-f0-9:.]*", ipv6),
        rule(Ipv4, r"\b(?:[0-9]{1,3}\.){3}[0-9]{1,3}\b", ipv4),
        rule(Card, r"[0-9](?:[ \u{00a0}\u{202f}-]?[0-9]){12,18}", card),
        rule(Phone, r"(?:(?:\+|00)[0-9]{1,3}[ .-]?)?(?:\([0-9]{2,4}\)|[0-9]{2,5})(?:[ .-][0-9]{2,5}){1,4}", phone),
        rule(Phone, r"(?:\+|00)[1-9][0-9]{7,14}\b", phone),
        rule(Phone, r"(?i)\b(?:tel|phone|mobile|fax)\s*[:=]\s*([0-9]{8,15})\b", phone),
        rule(GenericSecret, r"[A-Za-z0-9_+/-]{24,192}={0,2}", generic_secret),
    ].into()
});

fn rule(
    kind: SensitiveKind,
    pattern: &str,
    validate: fn(&str, Range<usize>) -> Option<Range<usize>>,
) -> Rule {
    Rule {
        regex: Regex::new(pattern).expect("built-in detector is valid"),
        kind,
        validate,
    }
}

fn accept(_: &str, range: Range<usize>) -> Option<Range<usize>> {
    Some(range)
}

fn boundary(text: &str, range: &Range<usize>, disallowed: impl Fn(char) -> bool) -> bool {
    !text[..range.start]
        .chars()
        .next_back()
        .is_some_and(&disallowed)
        && !text[range.end..].chars().next().is_some_and(disallowed)
}

fn token_boundary(text: &str, range: Range<usize>) -> Option<Range<usize>> {
    boundary(text, &range, |c| {
        c.is_alphanumeric() || matches!(c, '_' | '-' | '/' | '+')
    })
    .then_some(range)
}

fn email(text: &str, range: Range<usize>) -> Option<Range<usize>> {
    let (name, domain) = text[range.clone()].split_once('@')?;
    let (_, tld) = domain.rsplit_once('.')?;
    let valid = name.len() <= 64
        && domain.len() <= 253
        && !name.starts_with('.')
        && !name.ends_with('.')
        && !name.contains("..")
        && ((2..=63).contains(&tld.len()) && tld.bytes().all(|c| c.is_ascii_alphabetic())
            || tld.starts_with("xn--"))
        && domain
            .split('.')
            .all(|label| label.len() <= 63 && !label.starts_with('-') && !label.ends_with('-'))
        && boundary(text, &range, |c| {
            c.is_alphanumeric() || matches!(c, '@' | '_' | '-')
        })
        && !text[range.end..].starts_with("..");
    valid.then_some(range)
}

fn jwt(text: &str, range: Range<usize>) -> Option<Range<usize>> {
    let range = token_boundary(text, range)?;
    if text[range.end..].strip_prefix('.').is_some_and(|tail| {
        tail.starts_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
    }) {
        return None;
    }
    let (header, remaining) = text[range.clone()].split_once('.')?;
    let (payload, signature) = remaining.split_once('.')?;
    let decode_json = |part| {
        let bytes = URL_SAFE_NO_PAD.decode(part).ok()?;
        serde_json::from_slice::<serde_json::Value>(&bytes).ok()
    };
    let header = decode_json(header)?;
    if header.get("alg")?.as_str()?.eq_ignore_ascii_case("none")
        || !decode_json(payload)?.is_object()
        || URL_SAFE_NO_PAD.decode(signature).is_err()
    {
        return None;
    }
    Some(range)
}

fn iban(text: &str, head: Range<usize>) -> Option<Range<usize>> {
    // Country lengths from the ISO 13616 registry published by Swift.
    let len = match text[head.start..head.start + 2]
        .to_ascii_uppercase()
        .as_str()
    {
        "NO" => 15,
        "BE" => 16,
        "DK" | "FI" | "FO" | "GL" | "NL" | "SD" => 18,
        "MK" | "SI" => 19,
        "AT" | "BA" | "EE" | "KZ" | "LT" | "LU" | "MN" | "XK" => 20,
        "CH" | "HR" | "LI" | "LV" => 21,
        "BH" | "BG" | "CR" | "DE" | "GB" | "GE" | "IE" | "ME" | "RS" | "VA" => 22,
        "AE" | "GI" | "IL" | "IQ" | "SO" | "TL" => 23,
        "AD" | "CZ" | "ES" | "MD" | "PK" | "RO" | "SA" | "SE" | "SK" | "TN" | "VG" => 24,
        "LY" | "PT" | "ST" => 25,
        "IS" | "TR" => 26,
        "BI" | "DJ" | "FR" | "GR" | "IT" | "MC" | "MR" | "SM" => 27,
        "AL" | "AZ" | "CY" | "DO" | "GT" | "HN" | "HU" | "LB" | "PL" | "SV" => 28,
        "BR" | "EG" | "PS" | "QA" | "UA" => 29,
        "JO" | "KW" | "MU" => 30,
        "MT" | "SC" => 31,
        "LC" | "NI" => 32,
        "RU" => 33,
        _ => return None,
    };
    let mut compact = [0; 34];
    compact[..4].copy_from_slice(text[head.clone()].as_bytes());
    let mut count = 4;
    for (i, c) in text[head.end..].char_indices().take(64) {
        if matches!(c, ' ' | '\u{00a0}' | '\u{202f}') && count % 4 == 0 {
            continue;
        }
        if !c.is_ascii_alphanumeric() {
            break;
        }
        compact[count] = c.to_ascii_uppercase() as u8;
        count += 1;
        if count == len {
            let range = head.start..head.end + i + 1;
            let valid = boundary(text, &range, |c| c.is_alphanumeric() || c == '_')
                && compact[4..len].iter().any(u8::is_ascii_digit)
                && compact[4..len]
                    .iter()
                    .chain(&compact[..4])
                    .fold(0, |modulo, &b| {
                        if b.is_ascii_digit() {
                            (modulo * 10 + u16::from(b - b'0')) % 97
                        } else {
                            (modulo * 100 + u16::from(b.to_ascii_uppercase() - b'A' + 10)) % 97
                        }
                    })
                    == 1;
            return valid.then_some(range);
        }
    }
    None
}

fn ipv4(text: &str, range: Range<usize>) -> Option<Range<usize>> {
    let tail = &text[range.end..];
    (boundary(text, &range, |c| c.is_alphanumeric() || c == '_')
        && !text[..range.start].ends_with('.')
        && !tail
            .strip_prefix('.')
            .is_some_and(|suffix| suffix.starts_with(char::is_alphanumeric))
        && text[range.clone()].parse::<Ipv4Addr>().is_ok())
    .then_some(range)
}

fn ipv6(text: &str, range: Range<usize>) -> Option<Range<usize>> {
    let candidate = text[range.clone()].trim_end_matches('.');
    let mut range = range.start..range.start + candidate.len();
    // Accept common tight key:value labels without accepting a suffix of an
    // invalid address. The main regexp otherwise consumes the label colon.
    if candidate.starts_with(':')
        && !candidate.starts_with("::")
        && text[..range.start].ends_with(|c: char| c.is_alphabetic())
    {
        range.start += 1;
    }
    let bracketed = text[..range.start].ends_with('[') && text[range.end..].starts_with(']');
    (boundary(text, &range, |c| c.is_alphanumeric() || c == '_')
        && (bracketed || text[range.clone()].bytes().any(|b| b.is_ascii_hexdigit()))
        && text[range.clone()].parse::<Ipv6Addr>().is_ok())
    .then_some(range)
}

fn card(text: &str, range: Range<usize>) -> Option<Range<usize>> {
    let tail = &text[range.end..];
    let separators = [' ', '\u{00a0}', '\u{202f}', '.'];
    if !boundary(text, &range, |c| {
        c.is_alphanumeric() || matches!(c, '_' | '+' | '-')
    }) || text[..range.start].ends_with('.')
        || tail.starts_with(separators)
            && tail
                .trim_start_matches(separators)
                .starts_with(|c: char| c.is_ascii_digit())
    {
        return None;
    }
    let digits: Vec<_> = text[range.clone()]
        .bytes()
        .filter(u8::is_ascii_digit)
        .collect();
    let unique = digits
        .iter()
        .fold(0u16, |mask, digit| mask | (1 << (digit - b'0')))
        .count_ones();
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(i, d)| {
            let d = u32::from(d - b'0');
            if i % 2 == 0 {
                d
            } else if d >= 5 {
                d * 2 - 9
            } else {
                d * 2
            }
        })
        .sum();
    (unique >= 2 && digits[0] != b'0' && sum.is_multiple_of(10)).then_some(range)
}

fn phone(text: &str, range: Range<usize>) -> Option<Range<usize>> {
    if !boundary(text, &range, |c| {
        c.is_alphanumeric() || matches!(c, '_' | '+' | '-')
    }) {
        return None;
    }
    let candidate = &text[range.clone()];
    let digits = candidate.bytes().filter(u8::is_ascii_digit).count();
    let groups: Vec<_> = candidate
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .collect();
    let international = candidate.starts_with('+') || candidate.starts_with("00");
    let label = text[..range.start].trim_end_matches([' ', '\t', ':', '=']);
    let labelled = ["phone", "mobile", "tel", "fax"].iter().any(|word| {
        label
            .rsplit(|c: char| !c.is_alphabetic())
            .next()
            .is_some_and(|last| last.eq_ignore_ascii_case(word))
    });
    let plausible = match groups.as_slice() {
        [area, exchange, local] => area.len() == 3 && exchange.len() == 3 && local.len() == 4,
        [prefix, area, exchange, local] => {
            (prefix.starts_with('0') || *prefix == "1")
                && (2..=4).contains(&area.len())
                && (2..=4).contains(&exchange.len())
                && (2..=4).contains(&local.len())
        }
        _ => false,
    };
    let date =
        groups.len() == 3 && groups[0].len() == 4 && groups[1].len() == 2 && groups[2].len() == 2;
    let mixed_dots =
        candidate.contains('.') && !candidate.bytes().all(|c| c.is_ascii_digit() || c == b'.');
    let looks_numeric_context = mixed_dots
        || text[..range.start].ends_with('.')
        || text[range.end..]
            .strip_prefix('.')
            .is_some_and(|suffix| suffix.starts_with(|c: char| c.is_ascii_digit()));
    ((8..=15 + usize::from(candidate.starts_with("00")) * 2).contains(&digits)
        && (international || labelled || plausible)
        && !date
        && !looks_numeric_context)
        .then_some(range)
}

fn generic_secret(text: &str, range: Range<usize>) -> Option<Range<usize>> {
    let range = token_boundary(text, range)?;
    let value = text[range.clone()].trim_end_matches('=');
    // Scoped names, UUIDs and common hashes are frequent in screenshots.
    let prefix = text[..range.start].trim_end_matches([' ', '\t', '\'', '"', ':', '=']);
    let label = prefix
        .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
        .next()?
        .to_ascii_lowercase();
    let labelled = matches!(
        label.as_str(),
        "authorization"
            | "bearer"
            | "token"
            | "secret"
            | "password"
            | "api_key"
            | "apikey"
            | "access_token"
            | "client_secret"
    ) || label.ends_with("_token")
        || label.ends_with("_secret")
        || label.ends_with("_api_key");
    if !labelled
        && (value.bytes().all(|b| b.is_ascii_hexdigit())
            || value.split('-').map(str::len).eq([8, 4, 4, 4, 12])
            || text[..range.start].ends_with('.')
            || text[range.end..].starts_with('.'))
    {
        return None;
    }
    let mut counts = [0u16; 128];
    for b in value.bytes() {
        counts[b as usize] += 1;
    }
    let length = value.len() as f32;
    let entropy: f32 = counts
        .into_iter()
        .filter(|&count| count != 0)
        .map(|count| {
            let p = f32::from(count) / length;
            -p * p.log2()
        })
        .sum();
    let upper = value.bytes().any(|b| b.is_ascii_uppercase());
    let lower = value.bytes().any(|b| b.is_ascii_lowercase());
    let digits = value.bytes().filter(u8::is_ascii_digit).count();
    ((labelled && digits >= 1 && entropy >= 3.5)
        || (value.len() >= 32 && upper && lower && digits >= 4 && entropy >= 4.25))
        .then_some(range)
}

#[cfg(test)]
mod tests {
    use crate::{Direction, TextLine, Word};

    use super::*;

    fn text(line: &str) -> Text {
        let mut offset = 0;
        let words = line
            .split_whitespace()
            .map(|word| {
                let left = line[offset..].find(word).unwrap() + offset;
                offset = left + word.len();
                Word {
                    text: word.into(),
                    bounds: Rect {
                        left: left as f32 * 5.,
                        top: 20.,
                        right: offset as f32 * 5.,
                        bottom: 35.,
                    },
                }
            })
            .collect();
        Text::new(
            None,
            Direction::LeftToRight,
            vec![TextLine::new(line.into(), words).unwrap()],
        )
    }

    #[test]
    fn positive_corpus_has_expected_categories_and_no_secondary_match() {
        use SensitiveKind::*;
        let jwt = format!(
            "{}.{}.{}",
            URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#),
            URL_SAFE_NO_PAD.encode(br#"{"sub":"synthetic"}"#),
            URL_SAFE_NO_PAD.encode([42; 32])
        );
        let cases = [
            (Email, "E-mail: alice+capture@example.test.".into()),
            (Phone, "Phone: +90 (532) 123 45 67".into()),
            (Phone, "Call (202) 555-0123".into()),
            (Phone, "Tel +442079460123".into()),
            (Phone, "phone: 2025550123".into()),
            (Card, "Card 4111 1111 1111 1111.".into()),
            (Card, "Card 3782-822463-10005".into()),
            (Iban, "IBAN: GB82 WEST 1234 5698 7654 32".into()),
            (Iban, "IBAN: de89370400440532013000".into()),
            (Iban, "IBAN: TR33 0006 1005 1978 6457 8413 26".into()),
            (Ipv4, "IP: 192.0.2.25:8080".into()),
            (Ipv6, "IPv6 [2001:db8::8a2e:370:7334]:443".into()),
            (Ipv6, "IPv6 [::]:443".into()),
            (Ipv6, "value=::ffff:192.0.2.128.".into()),
            (Ipv6, "ip:fe80::1234%12".into()),
            (AwsKey, "Access key ID AKIA0123456789ABCDEF".into()),
            (
                AwsKey,
                format!("aws_secret_access_key = '{}'", "aB9/+".repeat(8)),
            ),
            (GitHubToken, format!("token=ghp_{}", "aB9".repeat(12))),
            (
                GitHubToken,
                format!("github_pat_{}_{}", "a".repeat(22), "N".repeat(59)),
            ),
            (
                SlackToken,
                format!("xoxb-12345678901-12345678902-{}", "d9B".repeat(8)),
            ),
            (Jwt, format!("Authorization: Bearer {jwt}")),
            (GenericSecret, "api_key=nx7qszvaxp4rw19d6cfjwtvg".into()),
            (GenericSecret, "V7m9xN4pQ5rM8sK2tF6aH1cR3zL0jWqE".into()),
        ];
        let detector = SensitiveDetector::default();
        for (kind, line) in cases {
            let got: Vec<_> = detector
                .detect(&text(&line))
                .into_iter()
                .map(|region| region.kind)
                .collect();
            assert_eq!(got, [kind], "{line}");
        }
    }

    #[test]
    fn negative_corpus_avoids_common_ocr_false_positives() {
        let lines = [
            "Version v1.2.3.4 updated at 12:34:56",
            "1.2.3.4.5",
            "256.1.1.1",
            "MAC aa:bb:cc:dd:ee:ff",
            "operator :: and placeholder foo@example",
            "Broken x..y@example.test and x@-example.test",
            "meeting 2026-12-11",
            "coordinates 12.345 77.456",
            "Card 4111 1111 1111 1112",
            "test 0000000000000000",
            "Card 41111111111111110000",
            "GB82 WEST 1234 5698 7654 33",
            "GB82WEST12345698765432X",
            "Tracking 8712094869201457",
            "commit e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            "id 550e8400-e29b-41d4-a716-446655440000",
            "ThisIsALongHumanReadableIdentifier",
            "ghp_short AKIA_NOT_A_KEY xoxb-123-1234-fake",
            "eyJabcdefgh.abcdefgh.abcdefgh",
            "token=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ];
        let detector = SensitiveDetector::default();
        for line in lines {
            assert!(detector.detect(&text(line)).is_empty(), "{line}");
        }
    }

    #[test]
    fn maps_multiword_and_custom_matches_to_word_unions() {
        let detector = SensitiveDetector::new(&[r"CASE-[0-9]+", r"^"]).unwrap();
        let line = "ref CASE-239 card 4111 1111 1111 1111 end";
        let results = detector.detect(&text(line));
        assert_eq!(results.len(), 2);
        assert_eq!(
            results[0],
            SensitiveRegion {
                kind: SensitiveKind::Custom(0),
                line: 0,
                bounds: Rect {
                    left: 20.,
                    top: 20.,
                    right: 60.,
                    bottom: 35.
                },
            }
        );
        assert_eq!(
            results[1],
            SensitiveRegion {
                kind: SensitiveKind::Card,
                line: 0,
                bounds: Rect {
                    left: 90.,
                    top: 20.,
                    right: 185.,
                    bottom: 35.
                },
            }
        );
        assert!(SensitiveDetector::new(&["["]).is_err());
    }
}
