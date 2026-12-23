//! Items that the edge of a page, a cell or a terminal broke over lines. Each line was checked
//! on its own already. Here a line is joined with the ones below it, and a match that runs over
//! the break is kept when its own form or the page shows that it does.
//!
//! A checksum or a fixed length proves an item by itself. A random string has neither, so it
//! has to fill its line, and what follows has to look like more of it. Where that stays open,
//! the lines are reported as a gap, so that nothing claims they were covered.

use std::ops::Range;

use super::{Match, Rule, SensitiveError, SensitiveKind, phone_label};
use crate::TextLine;

/// How many lines on the next line of a column can be, with the lines of another one between.
const NEAR: usize = 8;

/// Part of an item on one line, as a byte range of the line's text.
pub(super) struct Piece {
    pub line: usize,
    pub range: Range<usize>,
    /// Whether it is certainly part of the item. If not, it is only a reason that covering
    /// what was found is not everything.
    pub sure: bool,
}

/// Which line goes on under which.
pub(super) struct Layout<'a> {
    lines: &'a [TextLine],
    below: Vec<Option<usize>>,
    above: Vec<Option<usize>>,
}

/// One line's part of the joined text.
struct Part {
    line: usize,
    /// Where it starts in the joined text, and in its line.
    joined: usize,
    own: usize,
    len: usize,
}

/// A match in the joined text that ends on its last line.
struct Crossing<'a> {
    /// The joined text to the end of the last line.
    text: &'a str,
    range: Range<usize>,
    /// The part on the lines before, without what joined them.
    left: &'a str,
    /// The part on the last line.
    head: &'a str,
    /// It was a match already when the text ended with the line before.
    standing: bool,
    /// Its part on the last line is a match by itself.
    alone: bool,
    /// Every line it leaves is filled to its edge, as a line broken inside a word is.
    full: bool,
    /// Its parts are rows of a longer column of figures or names of one length.
    column: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Covered,
    Open,
    No,
}

impl<'a> Layout<'a> {
    pub fn new(lines: &'a [TextLine]) -> Self {
        let below: Vec<_> = (0..lines.len())
            .map(|i| {
                (i + 1..lines.len().min(i + 1 + NEAR)).find(|&k| follows(&lines[i], &lines[k]))
            })
            .collect();
        let mut above = vec![None; lines.len()];
        for (i, k) in below.iter().enumerate() {
            if let Some(k) = *k {
                above[k].get_or_insert(i);
            }
        }
        Self {
            lines,
            below,
            above,
        }
    }

    /// Whether an item of this kind can start on this line and go on below it.
    pub fn may_wrap(&self, kind: SensitiveKind, line: usize) -> bool {
        let text = self.lines[line].text().trim_end();
        if self.below[line].is_none() || text.is_empty() {
            return false;
        }
        match kind {
            // The start of these is a fixed word, which can be broken itself.
            SensitiveKind::Jwt => {
                text.contains("eyJ") || text.ends_with('e') || text.ends_with("ey")
            }
            SensitiveKind::GitHubToken => {
                text.contains("gh") || text.contains("git") || text.ends_with('g')
            }
            SensitiveKind::SlackToken => {
                text.contains("xo") || text.contains("xa") || text.ends_with('x')
            }
            // A string is followed from its first line only.
            SensitiveKind::GenericSecret => !self.above[line].is_some_and(|above| {
                unbroken(self.lines[above].text()) && unbroken(text) && self.fills(above, line)
            }),
            SensitiveKind::Custom(_) => false,
            _ => true,
        }
    }

    /// Joins the lines under `first` to it one by one and reports what a rule finds over the
    /// breaks. `found` is what each line holds by itself.
    pub fn follow(
        &self,
        rule: &Rule,
        slot: usize,
        first: usize,
        found: &[Vec<Match>],
        check: &impl Fn() -> Result<(), SensitiveError>,
        mut report: impl FnMut(Piece) -> Result<(), SensitiveError>,
    ) -> Result<(), SensitiveError> {
        // A telephone number is broken between its groups, or inside one.
        let glue: &[&str] = if rule.kind == SensitiveKind::Phone {
            &[" ", ""]
        } else {
            &[""]
        };
        for glue in glue {
            self.follow_with(glue, rule, slot, first, found, check, &mut report)?;
        }
        Ok(())
    }

    #[expect(clippy::too_many_arguments, reason = "one step of `follow`")]
    fn follow_with(
        &self,
        glue: &str,
        rule: &Rule,
        slot: usize,
        first: usize,
        found: &[Vec<Match>],
        check: &impl Fn() -> Result<(), SensitiveError>,
        report: &mut impl FnMut(Piece) -> Result<(), SensitiveError>,
    ) -> Result<(), SensitiveError> {
        let own = |line: usize| {
            found[line]
                .iter()
                .filter(move |m| m.slot == slot)
                .map(|m| m.range.clone())
        };
        let mut text = self.lines[first].text().trim_end().to_owned();
        let start = text.len();
        let mut parts = vec![Part {
            line: first,
            joined: 0,
            own: 0,
            len: start,
        }];
        let mut full = true;
        let mut standing: Vec<usize> = own(first)
            .filter(|range| range.end == start)
            .map(|range| range.start)
            .collect();
        // Where a match was told apart from what follows it, more lines change nothing.
        let mut refused: Vec<usize> = Vec::new();
        let mut next = self.below[first];
        while let Some(line) = next {
            check()?;
            let source = self.lines[line].text();
            let part = source.trim();
            // Between its first and its last line an item is at most this long.
            if part.is_empty() || text.len() - start > longest(rule.kind) {
                break;
            }
            let before = text.len();
            full &= self.fills(parts.last().unwrap().line, line);
            text.push_str(glue);
            let joined = text.len();
            text.push_str(part);
            let skipped = source.len() - source.trim_start().len();
            parts.push(Part {
                line,
                joined,
                own: skipped,
                len: part.len(),
            });
            let mut ended = Vec::new();
            // A number under its label starts on the second line.
            let limit = if rule.kind == SensitiveKind::Phone && phone_label(&text[..start]) {
                joined + 1
            } else {
                start
            };
            rule.scan(&text, limit, check, |range| {
                if range.end <= joined || refused.contains(&range.start) {
                    // The lines before had it already, or ended it.
                    return Ok(());
                }
                if range.end == text.len() {
                    ended.push(range.start);
                }
                let crossing = Crossing {
                    text: &text,
                    left: text.get(range.start..before).unwrap_or_default(),
                    head: &text[range.start.max(joined)..range.end],
                    standing: standing.contains(&range.start),
                    alone: own(line).any(|m| m.start == skipped),
                    full,
                    column: self.column(&parts),
                    range: range.clone(),
                };
                let verdict = crossing.judge(rule.kind);
                if verdict == Verdict::No {
                    refused.push(range.start);
                    return Ok(());
                }
                for part in &parts {
                    let end = part.joined + part.len;
                    let (from, to) = (range.start.max(part.joined), range.end.min(end));
                    if from >= to {
                        continue;
                    }
                    let piece = from - part.joined + part.own..to - part.joined + part.own;
                    let sure = verdict == Verdict::Covered;
                    let known =
                        own(part.line).any(|m| m.start <= piece.start && piece.end <= m.end);
                    if sure || !known {
                        report(Piece {
                            line: part.line,
                            range: piece,
                            sure,
                        })?;
                    }
                }
                Ok(())
            })?;
            standing = ended;
            if !goes_on(part) {
                break;
            }
            next = self.below[line];
        }
        Ok(())
    }

    /// Whether a line reaches as far as the one below it, within about a character: only then
    /// was it broken for want of room inside a word.
    fn fills(&self, line: usize, below: usize) -> bool {
        let edge = |i: usize| self.lines[i].bounds().map(|b| (b.right, b.bottom - b.top));
        let (Some((right, height)), Some((other, next))) = (edge(line), edge(below)) else {
            return false;
        };
        right >= other - height.max(next)
    }

    /// Whether the parts are whole lines of one length, with another such line beside them.
    fn column(&self, parts: &[Part]) -> bool {
        let row = |line: usize| {
            let text = self.lines[line].text().trim();
            unbroken(text).then_some(text.len())
        };
        let Some(len) = row(parts[0].line) else {
            return false;
        };
        let same = |line: usize| row(line) == Some(len);
        let last = parts.last().unwrap().line;
        parts.iter().all(|part| same(part.line))
            && (parts.len() > 2
                || self.above[parts[0].line].is_some_and(same)
                || self.below[last].is_some_and(same))
    }
}

/// Whether one line is the next one of the other's column or paragraph.
fn follows(line: &TextLine, next: &TextLine) -> bool {
    let (Some(a), Some(b)) = (line.bounds(), next.bounds()) else {
        return false;
    };
    let (small, large) = {
        let (a, b) = (a.bottom - a.top, b.bottom - b.top);
        (a.min(b), a.max(b))
    };
    large <= small * 2.5
        && b.top > (a.top + a.bottom) / 2.
        && b.top - a.bottom <= large * 1.6
        && a.left < b.right
        && b.left < a.right
}

/// One run of characters with no space in it.
fn unbroken(text: &str) -> bool {
    let text = text.trim();
    !text.is_empty() && !text.contains(char::is_whitespace)
}

/// Whether a whole line can be the middle of an item: one run, or printed groups of figures
/// and capitals.
fn goes_on(text: &str) -> bool {
    unbroken(text)
        || text.split_whitespace().all(|group| {
            group.len() <= 6
                && group
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase() || b == b'-')
        })
}

/// The most bytes of an item that can lie between its first and its last line.
fn longest(kind: SensitiveKind) -> usize {
    match kind {
        SensitiveKind::Jwt => 10 * 1024,
        SensitiveKind::GenericSecret => 4 * 1024,
        SensitiveKind::Email | SensitiveKind::SlackToken => 320,
        SensitiveKind::GitHubToken => 96,
        _ => 64,
    }
}

impl Crossing<'_> {
    fn judge(&self, kind: SensitiveKind) -> Verdict {
        let sure = |yes| if yes { Verdict::Covered } else { Verdict::No };
        // Only its label is on the line before.
        if self.left.is_empty() {
            return Verdict::Covered;
        }
        let digits = |text: &str| text.bytes().filter(u8::is_ascii_digit).count();
        match kind {
            SensitiveKind::AwsKey | SensitiveKind::GitHubToken | SensitiveKind::Iban => {
                Verdict::Covered
            }
            SensitiveKind::Card => sure(
                !(self.standing && digits(self.left) >= 15)
                    && !self.alone
                    && !self.column
                    && self.card_groups(),
            ),
            SensitiveKind::Phone => {
                let abroad = self.left.starts_with('+') || self.left.starts_with("00");
                // With fewer figures than this the number cannot be over yet.
                let whole = match self.left.trim_start_matches(['+', '0', ' ']) {
                    number if !abroad || number.is_empty() => 10,
                    number if number.starts_with("90") => 12,
                    _ => 11,
                } + if self.left.starts_with("00") { 2 } else { 0 };
                let starts = abroad
                    || self.left.starts_with(['0', '('])
                    || self.left.ends_with('-')
                    || phone_label(&self.text[..self.range.start]);
                sure(
                    starts
                        && !(self.standing && digits(self.left) >= whole)
                        && !(self.alone && !abroad),
                )
            }
            SensitiveKind::Email => sure(if self.alone {
                self.left.ends_with(['.', '_', '-', '+'])
                    || self.full && self.left.contains(['.', '_', '-', '+'])
            } else if self.standing {
                // It ended with a domain. More of it is another part, or the rest of a common
                // ending: "example.co" and "m".
                let ending = |text: &str| text.rsplit('.').next().unwrap_or_default().to_owned();
                let first = self.head.split('.').next().unwrap_or_default();
                self.head.starts_with('.')
                    || ["com", "net", "org", "edu", "gov", "info"]
                        .contains(&(ending(self.left) + first).as_str())
            } else if self.left.contains('@') {
                self.full || self.left.ends_with(['@', '.', '-']) || self.head.starts_with('.')
            } else {
                self.full || self.head.starts_with('@')
            }),
            SensitiveKind::Ipv4 => {
                sure(!self.standing && (self.left.ends_with('.') || self.head.starts_with('.')))
            }
            SensitiveKind::Ipv6 => sure(
                self.left.contains(':')
                    && self.left.contains(|c: char| c.is_ascii_hexdigit())
                    && (!self.standing || self.head.contains(':')),
            ),
            SensitiveKind::Jwt if !self.standing => Verdict::Covered,
            SensitiveKind::Jwt if signature(self.left).is_some() => {
                sure(signature(self.left) == Some(false))
            }
            SensitiveKind::SlackToken if !self.standing => Verdict::Covered,
            SensitiveKind::Jwt | SensitiveKind::SlackToken | SensitiveKind::GenericSecret => {
                self.random()
            }
            SensitiveKind::Custom(_) => Verdict::No,
        }
    }

    /// Whether the figures are printed as a card's are, from an issuer that exists.
    fn card_groups(&self) -> bool {
        fn groups(text: &str) -> Vec<usize> {
            text.split(|c: char| !c.is_ascii_digit())
                .filter(|group| !group.is_empty())
                .map(str::len)
                .collect()
        }
        let (left, head) = (groups(self.left), groups(self.head));
        let printed = |len: usize| (4..=6).contains(&len);
        let ([before @ .., a], [b, after @ ..]) = (&left[..], &head[..]) else {
            return false;
        };
        (self.left.starts_with(['2', '3', '4', '5', '6']) || self.left.starts_with("9792"))
            && before.iter().chain(after).all(|&len| printed(len))
            && (printed(*a) && printed(*b)
                || printed(a + b)
                || before.is_empty() && after.is_empty())
    }

    /// Whether a random string goes on over the break.
    fn random(&self) -> Verdict {
        let head = self.head.trim_end_matches('=');
        let rest = &self.text[self.range.end - (self.head.len() - head.len())..];
        // The next line names something of its own: "KEY=value", "name: value".
        let named = match rest.trim_start().chars().next() {
            Some(':') => true,
            Some('=') => !rest.trim_matches('=').trim().is_empty() || rest.starts_with(' '),
            _ => false,
        };
        if named || !(self.full || self.left.ends_with('-')) {
            return Verdict::No;
        }
        let whole_line = |first: bool| {
            if first {
                self.range.start == 0
            } else {
                self.range.end == self.text.len()
            }
        };
        let judged = |piece: &str, first: bool| {
            if looks_random(piece) {
                Verdict::Covered
            } else if whole_line(first) {
                // The last few characters of a string can look like a word.
                Verdict::Open
            } else {
                Verdict::No
            }
        };
        match (self.standing, self.alone) {
            (true, true) => Verdict::No,
            (true, false) => judged(self.head, false),
            (false, true) => judged(self.left, true),
            (false, false) if self.column => Verdict::No,
            (false, false) => match (looks_random(self.left), looks_random(self.head)) {
                (true, true) => Verdict::Covered,
                (false, false) => Verdict::No,
                _ => Verdict::Open,
            },
        }
    }
}

/// Whether a piece of a string is no word: it has a figure, a capital inside, or is too long.
fn looks_random(piece: &str) -> bool {
    piece.len() >= 20
        || piece.bytes().any(|b| b.is_ascii_digit())
        || piece.bytes().skip(1).any(|b| b.is_ascii_uppercase())
            && piece.bytes().any(|b| b.is_ascii_lowercase())
}

/// Whether a token's signature has the length its algorithm gives, so that nothing of it is
/// missing. `None` for an algorithm that is not known.
fn signature(token: &str) -> Option<bool> {
    let mut parts = token.split('.');
    let (header, signature) = (parts.next()?, parts.nth(1)?);
    let header = super::decode_json(header)?;
    let lengths: &[usize] = match header.get("alg")?.as_str()? {
        "HS256" => &[43],
        "HS384" => &[64],
        "HS512" | "ES256" | "ES256K" | "EdDSA" => &[86],
        "ES384" => &[128],
        "ES512" => &[176],
        // Keys of 2048, 3072 and 4096 bits.
        "RS256" | "RS384" | "RS512" | "PS256" | "PS384" | "PS512" => &[342, 512, 683],
        _ => return None,
    };
    let len = signature.len();
    Some(lengths.contains(&len) || lengths.iter().all(|&whole| len > whole))
}
