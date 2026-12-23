mod iban_registry;

use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashSet},
    net::{Ipv4Addr, Ipv6Addr},
    ops::Range,
    sync::{LazyLock, Mutex},
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use regex::{Regex, RegexBuilder};

use crate::{Error, Rect, Text, catch_panic};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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

const MAX_CUSTOM_RULES: usize = 32;
const MAX_CUSTOM_PATTERN_BYTES: usize = 64 * 1024;
pub(crate) const MAX_INPUT_BYTES: usize = 256 * 1024;
pub(crate) const MAX_OCR_LINES: usize = 8192;
const MAX_WORDS_PER_LINE: usize = 2048;
pub(crate) const MAX_MATCHES: usize = 8192;
const ENTROPY_SAMPLE_BYTES: usize = 192;

#[derive(Debug)]
pub enum SensitiveError {
    TooManyRules,
    PatternBytes,
    InvalidPattern { index: usize, source: regex::Error },
    InputLimit,
    MatchLimit,
    OcrUnavailable,
    Panicked,
    Interrupted(Error),
}

impl std::fmt::Display for SensitiveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooManyRules => write!(
                f,
                "at most {MAX_CUSTOM_RULES} custom redaction rules are supported"
            ),
            Self::PatternBytes => write!(
                f,
                "custom redaction rules exceed {MAX_CUSTOM_PATTERN_BYTES} bytes"
            ),
            Self::InvalidPattern { index, source } => {
                write!(f, "invalid redaction rule {}: {source}", index + 1)
            }
            Self::InputLimit => f.write_str("too much OCR text to check for sensitive content"),
            Self::MatchLimit => f.write_str("too many sensitive text matches to check the image"),
            Self::OcrUnavailable => {
                f.write_str("complete OCR output is required to check for sensitive text")
            }
            Self::Panicked => f.write_str("sensitive-text scan panicked"),
            Self::Interrupted(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for SensitiveError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncompleteGeometry {
    pub kind: SensitiveKind,
    pub line: usize,
    /// UTF-8 byte range in the reported logical line. Contains no secret text.
    pub range: Range<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetectorFailureReason {
    Panicked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DetectorFailure {
    pub kind: SensitiveKind,
    pub reason: DetectorFailureReason,
}

#[derive(Debug, Default)]
pub struct SensitiveReport {
    pub regions: Vec<SensitiveRegion>,
    /// Detected matches with no provably complete pixel coverage.
    pub incomplete_geometry: Vec<IncompleteGeometry>,
    /// OCR lines whose words or logical text could not be reconciled.
    pub unreconciled_lines: Vec<usize>,
    pub failed_detectors: Vec<DetectorFailure>,
}

impl SensitiveReport {
    /// Redact all is complete only when every check and the OCR coverage succeeded.
    pub fn is_complete(&self) -> bool {
        self.incomplete_geometry.is_empty()
            && self.unreconciled_lines.is_empty()
            && self.failed_detectors.is_empty()
    }
}

#[derive(Default)]
pub struct SensitiveDetector {
    custom: Vec<Regex>,
    disabled: Mutex<BTreeMap<usize, DetectorFailure>>,
}
impl SensitiveDetector {
    /// Compile user rules once on settings changes. Match each logical OCR line
    /// independently using Rust regex syntax. Empty matches are ignored.
    pub fn new(patterns: &[impl AsRef<str>]) -> Result<Self, SensitiveError> {
        if patterns.len() > MAX_CUSTOM_RULES {
            return Err(SensitiveError::TooManyRules);
        }
        let mut custom = Vec::with_capacity(patterns.len());
        let mut bytes = 0usize;
        for (index, pattern) in patterns.iter().enumerate() {
            let pattern = pattern.as_ref();
            bytes = bytes.saturating_add(pattern.len());
            if bytes > MAX_CUSTOM_PATTERN_BYTES {
                return Err(SensitiveError::PatternBytes);
            }
            let regex = RegexBuilder::new(pattern)
                .size_limit(128 * 1024)
                .dfa_size_limit(128 * 1024)
                .build()
                .map_err(|source| SensitiveError::InvalidPattern { index, source })?;
            custom.push(regex);
        }
        Ok(Self {
            custom,
            ..Self::default()
        })
    }

    pub fn detect(&self, text: &Text) -> Result<SensitiveReport, SensitiveError> {
        self.detect_with(text, || Ok(()))
    }

    pub(crate) fn detect_with(
        &self,
        text: &Text,
        check: impl Fn() -> Result<(), Error>,
    ) -> Result<SensitiveReport, SensitiveError> {
        self.detect_with_rules(text, &BUILTIN, || {
            check().map_err(SensitiveError::Interrupted)
        })
    }

    fn detect_with_rules(
        &self,
        text: &Text,
        rules: &[Rule],
        check: impl Fn() -> Result<(), SensitiveError>,
    ) -> Result<SensitiveReport, SensitiveError> {
        let mut disabled = self.disabled.lock().unwrap().clone();
        let mut report = SensitiveReport::default();
        let mut bytes = 0usize;
        let mut total_matches = 0;
        if text.lines().len() > MAX_OCR_LINES {
            return Err(SensitiveError::InputLimit);
        }
        for (index, line) in text.lines().iter().enumerate() {
            check()?;
            let source = line.text();
            bytes = bytes.saturating_add(source.len());
            if bytes > MAX_INPUT_BYTES || line.words().len() > MAX_WORDS_PER_LINE {
                return Err(SensitiveError::InputLimit);
            }
            if !line.geometry_complete() {
                report.unreconciled_lines.push(index);
            }
            let mut matches = Vec::new();
            let mut record = |kind, range| {
                total_matches += 1;
                if total_matches > MAX_MATCHES {
                    return Err(SensitiveError::MatchLimit);
                }
                matches.push((kind, range));
                Ok(())
            };
            for (slot, rule) in rules.iter().enumerate() {
                if disabled.contains_key(&slot) {
                    continue;
                }
                check()?;
                let scan = catch_panic(|| {
                    for captures in rule.regex.captures_iter(source) {
                        check()?;
                        let candidate = captures.get(1).or_else(|| captures.get(0)).unwrap();
                        if let Some(range) = (rule.validate)(source, candidate.range()) {
                            record(rule.kind, range)?;
                        }
                    }
                    Ok(())
                });
                self.record_scan(scan, slot, rule.kind, &mut disabled)?;
            }
            for (index, regex) in self.custom.iter().enumerate() {
                let slot = rules.len() + index;
                if disabled.contains_key(&slot) {
                    continue;
                }
                let kind = SensitiveKind::Custom(index);
                check()?;
                let scan = catch_panic(|| {
                    for hit in regex.find_iter(source) {
                        check()?;
                        if !hit.is_empty() {
                            record(kind, hit.range())?;
                        }
                    }
                    Ok(())
                });
                self.record_scan(scan, slot, kind, &mut disabled)?;
            }
            append_regions(line, index, matches, &mut report, &check)?;
        }
        report.failed_detectors = self.disabled.lock().unwrap().values().copied().collect();
        Ok(report)
    }

    fn record_scan(
        &self,
        scan: Result<Result<(), SensitiveError>, ()>,
        slot: usize,
        kind: SensitiveKind,
        disabled: &mut BTreeMap<usize, DetectorFailure>,
    ) -> Result<(), SensitiveError> {
        match scan {
            Ok(result) => result,
            Err(()) => {
                let failure = DetectorFailure {
                    kind,
                    reason: DetectorFailureReason::Panicked,
                };
                self.disabled.lock().unwrap().insert(slot, failure);
                disabled.insert(slot, failure);
                Ok(())
            }
        }
    }
}
fn append_regions(
    line: &crate::TextLine,
    index: usize,
    mut matches: Vec<(SensitiveKind, Range<usize>)>,
    report: &mut SensitiveReport,
    check: &impl Fn() -> Result<(), SensitiveError>,
) -> Result<(), SensitiveError> {
    // Largest end first for each start, so contained matches need only a
    // high-water mark. Overlapping matches still contribute their full boxes.
    matches.sort_by_key(|(_, range)| (range.start, Reverse(range.end)));
    let mut containing: Option<(usize, Rect)> = None;
    let mut seen = HashSet::new();
    for (kind, range) in matches {
        check()?;
        let Some(bounds) = line.bounds_for(range.clone()) else {
            report.incomplete_geometry.push(IncompleteGeometry {
                kind,
                line: index,
                range,
            });
            continue;
        };
        if let Some((end, rect)) = containing
            && range.end <= end
            && rect.contains(bounds)
        {
            continue;
        }
        if containing.is_none_or(|(end, _)| range.end > end) {
            containing = Some((range.end, bounds));
        }
        let key = [bounds.left, bounds.top, bounds.right, bounds.bottom].map(f32::to_bits);
        if seen.insert((kind, key)) {
            report.regions.push(SensitiveRegion {
                kind,
                bounds,
                line: index,
            });
        }
    }
    Ok(())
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
        rule(Iban, r"\b[A-Za-z]{2}[0-9]{2}", iban),
        rule(Ipv6, r"[A-Fa-f0-9:][A-Fa-f0-9:.]*:[A-Fa-f0-9:.]*", ipv6),
        rule(Ipv4, r"\b(?:[0-9]{1,3}\.){3}[0-9]{1,3}\b", ipv4),
        rule(Card, r"[0-9]+", card),
        rule(Phone, r"(?:(?:\+|00)[0-9]{1,3}[ .-]?)?(?:\([0-9]{2,4}\)|[0-9]{2,5})(?:[ .-][0-9]{2,5}){1,4}", phone),
        rule(Phone, r"(?:\+|00)[1-9][0-9]{7,14}\b", phone),
        rule(Phone, r"(?i)\b(?:tel|phone|mobile|fax)\s*[:=]\s*([0-9]{8,15})\b", phone),
        rule(GenericSecret, r"[A-Za-z0-9_+/-]{24,}={0,2}", generic_secret),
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
    let header = text.as_bytes().get(head.clone())?;
    let &[a, b, d1, d2] = header else { return None };
    if !a.is_ascii_alphabetic()
        || !b.is_ascii_alphabetic()
        || !d1.is_ascii_digit()
        || !d2.is_ascii_digit()
    {
        return None;
    }
    let country = [a.to_ascii_uppercase(), b.to_ascii_uppercase()];
    let table = iban_registry::LENGTHS;
    let len = table[table
        .binary_search_by_key(&country, |&(code, _)| code)
        .ok()?]
    .1;
    let mut compact = [0; 34];
    compact[..4].copy_from_slice(header);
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

fn card(text: &str, first_group: Range<usize>) -> Option<Range<usize>> {
    let start = first_group.start;
    if text[..start]
        .ends_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '+' | '-' | '.' | '/'))
    {
        return None;
    }
    let mut digits = [0; 19];
    let mut count = 0;
    let mut endpoint = None;
    let mut chars = text[start..].char_indices().peekable();
    while let Some((offset, c)) = chars.next() {
        if matches!(c, ' ' | '\u{00a0}' | '\u{202f}' | '-')
            && chars.peek().is_some_and(|&(_, next)| next.is_ascii_digit())
        {
            continue;
        }
        if !c.is_ascii_digit() || count == digits.len() {
            break;
        }
        digits[count] = c as u8 - b'0';
        count += 1;
        let end = start + offset + 1;
        let trailing = &text[end..];
        // Never end inside a contiguous group or a dashed run. Whitespace
        // can introduce a new numeric column or an expiry date.
        if count >= 13
            && !trailing
                .starts_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '+' | '-' | '/'))
            && !trailing
                .strip_prefix('.')
                .is_some_and(|s| s.starts_with(|c: char| c.is_ascii_digit()))
            && luhn(&digits[..count])
        {
            endpoint = Some(end);
        }
    }
    endpoint.map(|end| start..end)
}

fn luhn(digits: &[u8]) -> bool {
    if digits[0] == 0 || digits.iter().all(|digit| *digit == digits[0]) {
        return false;
    }
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(i, &digit)| {
            let digit = u32::from(digit);
            if i % 2 == 0 {
                digit
            } else if digit >= 5 {
                digit * 2 - 9
            } else {
                digit * 2
            }
        })
        .sum();
    sum.is_multiple_of(10)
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
        && (value.len() > ENTROPY_SAMPLE_BYTES
            || value.bytes().all(|b| b.is_ascii_hexdigit())
            || value.split('-').map(str::len).eq([8, 4, 4, 4, 12])
            || text[..range.start].ends_with('.')
            || text[range.end..].starts_with('.'))
    {
        return None;
    }
    let sample = &value[..value.len().min(ENTROPY_SAMPLE_BYTES)];
    let mut counts = [0u16; 128];
    for b in sample.bytes() {
        counts[b as usize] += 1;
    }
    let length = sample.len() as f32;
    let entropy: f32 = counts
        .into_iter()
        .filter(|&count| count != 0)
        .map(|count| {
            let p = f32::from(count) / length;
            -p * p.log2()
        })
        .sum();
    let upper = sample.bytes().any(|b| b.is_ascii_uppercase());
    let lower = sample.bytes().any(|b| b.is_ascii_lowercase());
    let digits = sample.bytes().filter(u8::is_ascii_digit).count();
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
                .unwrap()
                .regions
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
            assert!(
                detector.detect(&text(line)).unwrap().regions.is_empty(),
                "{line}"
            );
        }
    }

    #[test]
    fn maps_multiword_and_custom_matches_to_word_unions() {
        let detector = SensitiveDetector::new(&[r"CASE-[0-9]+", r"^"]).unwrap();
        let line = "ref CASE-239 card 4111 1111 1111 1111 end";
        let results = detector.detect(&text(line)).unwrap().regions;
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

    #[test]
    fn contextual_redaction_covers_both_plausible_boxes_for_reverse_order_words() {
        let source = "source 1234 bridge target 1234 end";
        let mut words = text(source).lines()[0].words().to_vec();
        words.reverse();
        let line = TextLine::new(source.into(), words).unwrap();
        let ocr = Text::new(None, Direction::RightToLeft, vec![line]);
        let report = SensitiveDetector::new(&["target 1234"])
            .unwrap()
            .detect(&ocr)
            .unwrap();
        assert_eq!(
            report.regions,
            [SensitiveRegion {
                kind: SensitiveKind::Custom(0),
                line: 0,
                bounds: Rect {
                    left: 35.,
                    top: 20.,
                    right: 150.,
                    bottom: 35.
                },
            }]
        );
    }

    #[test]
    fn card_ends_at_pan_before_expiry_and_can_start_after_a_numeric_column() {
        let detector = SensitiveDetector::default();
        for (before, pan, after) in [
            ("Card ", "4111 1111 1111 1111", " 04/29"),
            ("9 ", "4111 1111 1111 1111", " 04/29"),
            ("99 ", "3782-822463-10005", " 07/30"),
            ("Count 8 ", "4000-0000-0000-0002", " 06/29 27"),
        ] {
            let report = detector
                .detect(&text(&format!("{before}{pan}{after}")))
                .unwrap();
            assert!(
                report.regions.iter().any(|r| r.kind == SensitiveKind::Card
                    && r.bounds.left == before.len() as f32 * 5.
                    && r.bounds.right == (before.len() + pan.len()) as f32 * 5.),
                "{before}{pan}{after}: {:?}",
                report.regions
            );
        }
    }

    #[test]
    fn unicode_case_folds_and_multibyte_characters_do_not_escape_the_iban_header() {
        let detector = SensitiveDetector::default();
        for a in ['K', '\u{212a}', '\u{017f}', 'İ', 'ß', '🤍', 'é', '中', 'א'] {
            for b in ['Z', '\u{212a}', '\u{017f}', '\u{0307}', 'ø', '🤍'] {
                let ocr = text(&format!("{a}{b}12 0123 4567 8901 email user@example.test"));
                let report = detector.detect(&ocr).unwrap();
                assert!(report.failed_detectors.is_empty(), "{a}{b}");
                assert!(
                    report
                        .regions
                        .iter()
                        .any(|r| r.kind == SensitiveKind::Email)
                );
                assert!(!report.regions.iter().any(|r| r.kind == SensitiveKind::Iban));
            }
        }
    }

    #[test]
    fn swift_release_103_covers_every_registered_length_and_checksums() {
        let detector = SensitiveDetector::default();
        assert_eq!(iban_registry::EXAMPLES.len(), 89);
        assert_eq!(iban_registry::LENGTHS.len(), 89);
        for compact in iban_registry::EXAMPLES
            .iter()
            .copied()
            .chain(["BY13NBRB3600900000002Z00AB00"])
        {
            let printed = (0..compact.len())
                .step_by(4)
                .map(|i| &compact[i..(i + 4).min(compact.len())])
                .collect::<Vec<_>>()
                .join(" ");
            let mut wrong = printed.clone().into_bytes();
            wrong[3] = if wrong[3] == b'9' { b'8' } else { wrong[3] + 1 };
            let wrong = String::from_utf8(wrong).unwrap();
            for (input, expected) in [
                (compact, true),
                (printed.as_str(), true),
                (wrong.as_str(), false),
            ] {
                let report = detector.detect(&text(input)).unwrap();
                assert_eq!(
                    report.regions.iter().any(|r| r.kind == SensitiveKind::Iban),
                    expected,
                    "{input}"
                );
            }
        }
    }

    #[test]
    fn labelled_opaque_token_region_reaches_the_last_character() {
        let opaque = "V7m9xN4pQ5rM8sK2tF6aH1cR3zL0jWqE".repeat(30);
        let line = format!("prefix access_token={opaque} suffix");
        let report = SensitiveDetector::default().detect(&text(&line)).unwrap();
        let region = report
            .regions
            .iter()
            .find(|r| r.kind == SensitiveKind::GenericSecret)
            .unwrap();
        assert_eq!(
            region.bounds.right,
            (line.len() - " suffix".len()) as f32 * 5.
        );
    }

    #[test]
    fn a_panicking_detector_is_reported_and_other_matches_survive() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static INVOCATIONS: AtomicUsize = AtomicUsize::new(0);
        static PAYLOAD_DROPS: AtomicUsize = AtomicUsize::new(0);
        struct Payload;
        impl Drop for Payload {
            fn drop(&mut self) {
                PAYLOAD_DROPS.fetch_add(1, Ordering::Relaxed);
            }
        }
        let rules = [
            rule(SensitiveKind::Iban, "bad", |_, _| {
                INVOCATIONS.fetch_add(1, Ordering::Relaxed);
                std::panic::panic_any(Payload);
            }),
            rule(SensitiveKind::Email, r"good@example\.test", accept),
        ];
        let detector = SensitiveDetector::default();
        for _ in 0..3 {
            let report = detector
                .detect_with_rules(&text("bad good@example.test"), &rules, || Ok(()))
                .unwrap();
            assert_eq!(
                report.failed_detectors,
                [DetectorFailure {
                    kind: SensitiveKind::Iban,
                    reason: DetectorFailureReason::Panicked
                }]
            );
            assert_eq!(report.regions.len(), 1);
            assert_eq!(report.regions[0].kind, SensitiveKind::Email);
            assert!(!report.is_complete());
        }
        assert_eq!(INVOCATIONS.load(Ordering::Relaxed), 1);
        assert_eq!(PAYLOAD_DROPS.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn aggregate_rule_input_and_match_limits_return_explicit_errors() {
        assert!(matches!(
            SensitiveDetector::new(&["a"; MAX_CUSTOM_RULES + 1]),
            Err(SensitiveError::TooManyRules)
        ));
        assert!(matches!(
            SensitiveDetector::new(&[format!(
                "(?:a){{1}}{}",
                " ".repeat(MAX_CUSTOM_PATTERN_BYTES)
            )]),
            Err(SensitiveError::PatternBytes)
        ));
        let detector = SensitiveDetector::new(&["x", "x"]).unwrap();
        assert!(matches!(
            detector.detect(&text(&"x".repeat(MAX_MATCHES))),
            Err(SensitiveError::MatchLimit)
        ));
        assert!(matches!(
            detector.detect(&text(&"x".repeat(MAX_INPUT_BYTES + 1))),
            Err(SensitiveError::InputLimit)
        ));
    }

    #[test]
    fn region_conversion_observes_cancellation_and_indexes_duplicate_boxes() {
        let ocr = text("abcdefghi");
        let line = &ocr.lines()[0];
        let candidates = || {
            (0..9)
                .map(|i| (SensitiveKind::Custom(0), i..i + 1))
                .collect()
        };
        let mut report = SensitiveReport::default();
        let calls = std::cell::Cell::new(0);
        let stopped = append_regions(line, 0, candidates(), &mut report, &|| {
            let count = calls.get() + 1;
            calls.set(count);
            if count == 5 {
                Err(SensitiveError::Interrupted(Error::Cancelled))
            } else {
                Ok(())
            }
        });
        assert!(matches!(
            stopped,
            Err(SensitiveError::Interrupted(Error::Cancelled))
        ));
        assert_eq!(report.regions.len(), 1);
        assert_eq!(calls.get(), 5);
    }

    #[test]
    fn missing_boxes_and_missing_logical_text_report_explicit_incomplete_geometry() {
        let addr = "a@example.test";
        let detector = SensitiveDetector::default();
        for (source, supplied) in [
            ("send a@example.test", "send"),
            ("a@example.test send", "send"),
            ("", addr),
        ] {
            let words = text(supplied).lines()[0].words().to_vec();
            let line = TextLine::new(source.into(), words).unwrap();
            let start = line.text().find(addr).unwrap();
            let ocr = Text::new(None, Direction::LeftToRight, vec![line]);
            let report = detector.detect(&ocr).unwrap();
            assert!(!report.is_complete(), "{source:?}");
            assert!(report.regions.is_empty());
            assert_eq!(report.unreconciled_lines, [0]);
            assert_eq!(
                report.incomplete_geometry,
                [IncompleteGeometry {
                    kind: SensitiveKind::Email,
                    line: 0,
                    range: start..start + addr.len(),
                }]
            );
        }
        let source = "a@example.test";
        let ocr = Text::new(
            None,
            Direction::LeftToRight,
            vec![TextLine::new(source.into(), Vec::new()).unwrap()],
        );
        let report = detector.detect(&ocr).unwrap();
        assert_eq!(report.incomplete_geometry[0].range, 0..source.len());
        assert!(!report.is_complete());
    }

    #[test]
    fn every_detected_match_has_pixel_coverage_or_an_explicit_incomplete_geometry_record() {
        let source = "left écho écho right";
        let oracle = text(source);
        let words = oracle.lines()[0].words();
        let spans = [0..4, 5..10, 11..16, 17..22];
        assert_eq!(source.len(), spans[3].end);
        // Whole and partial UTF-8 words, matches crossing word boundaries,
        // repeated values, every subset of missing boxes and every order.
        let needles = [
            "left",
            "écho",
            "cho",
            "écho right",
            "left écho",
            "cho écho ri",
            source,
        ];
        let detectors: Vec<_> = needles
            .iter()
            .map(|needle| SensitiveDetector::new(&[regex::escape(needle)]).unwrap())
            .collect();
        for a in 0..4 {
            for b in (0..4).filter(|&b| b != a) {
                for c in (0..4).filter(|&c| c != a && c != b) {
                    let order = [a, b, c, 6 - a - b - c];
                    for mask in 0..16 {
                        let supplied = order
                            .into_iter()
                            .filter(|&i| mask & (1 << i) != 0)
                            .map(|i| words[i].clone())
                            .collect();
                        let ocr = Text::new(
                            None,
                            Direction::RightToLeft,
                            vec![TextLine::new(source.into(), supplied).unwrap()],
                        );
                        for (needle, detector) in needles.iter().zip(&detectors) {
                            let report = detector.detect(&ocr).unwrap();
                            for (start, value) in source.match_indices(needle) {
                                let range = start..start + value.len();
                                let oracle_rects = spans.iter().zip(words).filter(|(span, _)| {
                                    span.start < range.end && range.start < span.end
                                });
                                let covered = oracle_rects.clone().all(|(_, word)| {
                                    report.regions.iter().any(|region| {
                                        region.line == 0 && region.bounds.contains(word.bounds)
                                    })
                                });
                                let missing = report.incomplete_geometry.iter().any(|m| {
                                    m.line == 0
                                        && m.kind == SensitiveKind::Custom(0)
                                        && m.range == range
                                });
                                assert!(
                                    covered || missing,
                                    "order={order:?} mask={mask} range={range:?} report={report:?}"
                                );
                                if missing {
                                    assert!(!report.is_complete());
                                }
                                if mask == 15 {
                                    assert!(covered && report.is_complete(), "{report:?}");
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
