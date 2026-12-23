//! What the user typed in the search field, read as words and dates.

use std::ops::Range;

use super::day::Day;
use super::fold::{find, fold};

const MONTHS: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

/// The parts of a date that were typed; what was left out matches every date.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Dates {
    year: Option<i32>,
    month: Option<u32>,
    day: Option<u32>,
}

impl Dates {
    fn one(day: Day) -> Dates {
        let (year, month, day) = day.date();
        Dates {
            year: Some(year),
            month: Some(month),
            day: Some(day),
        }
    }

    /// `None` when no calendar has such a date, such as 31 June.
    fn of(year: Option<i32>, month: Option<u32>, day: Option<u32>) -> Option<Dates> {
        // 2000 was a leap year, so 29 February stands when no year was typed.
        Day::new(year.unwrap_or(2000), month.unwrap_or(1), day.unwrap_or(1))?;
        Some(Dates { year, month, day })
    }

    fn holds(self, (year, month, day): (i32, u32, u32)) -> bool {
        self.year.is_none_or(|wanted| wanted == year)
            && self.month.is_none_or(|wanted| wanted == month)
            && self.day.is_none_or(|wanted| wanted == day)
    }
}

/// One thing a capture must match: words in its texts or, when the words are a date, that date.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Term {
    words: Vec<String>,
    date: Option<Dates>,
}

/// Where a capture's texts match a query, for the marks in its two lines.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Marks {
    /// Byte ranges of the program's name.
    pub app: Vec<Range<usize>>,
    /// Byte ranges of the window's title.
    pub title: Vec<Range<usize>>,
    /// Whether a date in the query is the capture's date.
    pub date: bool,
}

/// A search, ready to run on every keystroke.
///
/// Every word must be found, in the program's name or the window's title, in any order and
/// anywhere in a word, without regard to case, accents or which Turkish i was typed. A word
/// that reads as a date also finds the captures of that date:
///
/// - `today`, `yesterday`, a month's English name written out (`december`), a year (`2026`);
/// - `2026-12`, `2026-12-23`, `23.12.2026`, `23/12`, `12/2026`: with `-`, `.` or `/`, the day
///   before the month unless the year comes first;
/// - a month beside a number, where three letters of its name are enough: `16 dec`,
///   `december 2026`, `2026 dec`, `16 december 2026`, `dec 16`.
///
/// Such words still match as text, so `3.11` finds "Python 3.11" and the third of November.
///
/// `today` and `yesterday` are settled when the text is read, so a page that is open past
/// midnight reads its text again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    terms: Vec<Term>,
}

impl Query {
    /// Read what was typed. `today` is the local day.
    pub fn parse(text: &str, today: Day) -> Query {
        let words: Vec<String> = text
            .split_whitespace()
            .map(fold)
            .filter(|word| !word.is_empty())
            .collect();
        let mut terms = Vec::new();
        let mut rest = words.as_slice();
        while !rest.is_empty() {
            let (taken, date) = date_at(rest, today);
            terms.push(Term {
                words: rest[..taken].to_vec(),
                date,
            });
            rest = &rest[taken..];
        }
        Query { terms }
    }

    /// Whether nothing was typed: every capture matches, and the page is not searching.
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    /// Whether a capture with these folded texts and this date matches.
    pub(super) fn matches(&self, app: &str, title: &str, date: (i32, u32, u32)) -> bool {
        self.terms.iter().all(|term| {
            term.date.is_some_and(|dates| dates.holds(date))
                || term
                    .words
                    .iter()
                    .all(|word| title.contains(word.as_str()) || app.contains(word.as_str()))
        })
    }

    /// Where the words are in a matching capture's original texts.
    pub(super) fn marks(&self, app: &str, title: &str, date: (i32, u32, u32)) -> Marks {
        let (folded_app, folded_title) = (fold(app), fold(title));
        let mut words = Vec::new();
        let mut on_date = false;
        for term in &self.terms {
            on_date |= term.date.is_some_and(|dates| dates.holds(date));
            // Half of "16 dec" found in a title is not what matched.
            if term.words.iter().all(|word| {
                folded_title.contains(word.as_str()) || folded_app.contains(word.as_str())
            }) {
                words.extend(term.words.iter().map(String::as_str));
            }
        }
        Marks {
            app: find(app, &words),
            title: find(title, &words),
            date: on_date,
        }
    }
}

/// How many of the first words make one term, and the date they are, if they are one.
fn date_at(words: &[String], today: Day) -> (usize, Option<Dates>) {
    let bare = |at: usize| words.get(at).map(|word| word.trim_end_matches([',', '.']));
    if let (Some(first), Some(second)) = (bare(0), bare(1)) {
        // A month needs a number beside it to be read from three letters: "mar" alone is
        // more often the start of "market".
        let pair = match (day(first), month(first), day(second), month(second)) {
            (Some(d), _, _, Some(m)) | (_, Some(m), Some(d), _) => Some((d, m)),
            _ => None,
        };
        if let Some((d, m)) = pair {
            if let Some(y) = bare(2).and_then(year)
                && let Some(dates) = Dates::of(Some(y), Some(m), Some(d))
            {
                return (3, Some(dates));
            }
            if let Some(dates) = Dates::of(None, Some(m), Some(d)) {
                return (2, Some(dates));
            }
        }
        if let (Some(m), Some(y)) = (month(first), year(second)) {
            return (2, Dates::of(Some(y), Some(m), None));
        }
        if let (Some(y), Some(m)) = (year(first), month(second)) {
            if let Some(d) = bare(2).and_then(day)
                && let Some(dates) = Dates::of(Some(y), Some(m), Some(d))
            {
                return (3, Some(dates));
            }
            return (2, Dates::of(Some(y), Some(m), None));
        }
    }
    let date = words
        .first()
        .and_then(|word| one_word(word.trim_end_matches(','), today));
    (1, date)
}

fn one_word(word: &str, today: Day) -> Option<Dates> {
    match word {
        "today" => return Some(Dates::one(today)),
        "yesterday" => return Some(Dates::one(today.plus(-1))),
        _ => {}
    }
    if let Some(m) = MONTHS.iter().position(|name| *name == word) {
        return Dates::of(None, Some(m as u32 + 1), None);
    }
    if let Some(y) = year(word) {
        return Dates::of(Some(y), None, None);
    }
    let separator = word.chars().find(|c| matches!(c, '-' | '.' | '/'))?;
    // "23.12." is how a date without its year is written in several languages, and what
    // every longer date is while it is typed.
    let word = word.strip_suffix(separator).unwrap_or(word);
    let parts: Vec<&str> = word.split(separator).collect();
    match parts.as_slice() {
        [y] => Dates::of(Some(year(y)?), None, None),
        [a, b] => match (year(a), year(b)) {
            (Some(y), None) => Dates::of(Some(y), Some(number(b)?), None),
            (None, Some(y)) => Dates::of(Some(y), Some(number(a)?), None),
            _ => Dates::of(None, Some(number(b)?), Some(number(a)?)),
        },
        [a, b, c] => match (year(a), year(c)) {
            (Some(y), None) => Dates::of(Some(y), Some(number(b)?), Some(number(c)?)),
            (None, Some(y)) => Dates::of(Some(y), Some(number(b)?), Some(number(a)?)),
            _ => None,
        },
        _ => None,
    }
}

/// One or two digits.
fn number(text: &str) -> Option<u32> {
    let short = matches!(text.len(), 1 | 2) && text.bytes().all(|b| b.is_ascii_digit());
    short.then(|| text.parse().ok()).flatten()
}

fn day(text: &str) -> Option<u32> {
    number(text).filter(|day| (1..=31).contains(day))
}

/// Four digits of this century: a capture has no other year.
fn year(text: &str) -> Option<i32> {
    let long = text.len() == 4 && text.bytes().all(|b| b.is_ascii_digit());
    long.then(|| text.parse().ok())
        .flatten()
        .filter(|year| (2000..=2099).contains(year))
}

/// A month's name or at least its first three letters, 1 to 12.
fn month(text: &str) -> Option<u32> {
    (text.len() >= 3)
        .then(|| MONTHS.iter().position(|name| name.starts_with(text)))
        .flatten()
        .map(|at| at as u32 + 1)
}
