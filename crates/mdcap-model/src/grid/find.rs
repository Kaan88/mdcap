//! Finding captures by the words of a query: a plain matcher over the window's title, the
//! program and the date. It has the shape the page calls a search by ([`Search`]), so another
//! search can take its place without the page knowing.

use std::ops::Range;

use super::{Item, days::Date, filter::program};
use crate::ids::CaptureId;

/// One capture a search found, and the bytes of its two lines to mark.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub id: CaptureId,
    pub title: Vec<Range<usize>>,
    pub program: Vec<Range<usize>>,
}

/// A search as the page calls it: the captures a query finds, newest first, or `None` when the
/// text asks for nothing (it is blank) and the library shows itself.
pub type Search<'a> = dyn Fn(&str) -> Option<Vec<Found>> + 'a;

/// Finds the captures that have every word of `query` in their title, program or date.
pub fn find(items: &[Item], today: Date, query: &str) -> Option<Vec<Found>> {
    let words: Vec<&str> = query.split_whitespace().collect();
    if words.is_empty() {
        return None;
    }
    let found = items.iter().filter_map(|item| {
        let mut out = Found {
            id: item.id,
            title: Vec::new(),
            program: Vec::new(),
        };
        let name = program(item);
        let mut dates = None;
        for word in &words {
            let title = position(&item.title, word);
            let program = position(name, word);
            if title.is_none() && program.is_none() {
                let dates = dates.get_or_insert_with(|| date_words(item.date, today));
                if !dates.iter().any(|date| starts(date, word)) {
                    return None;
                }
            }
            out.title.extend(title);
            out.program.extend(program);
        }
        merge(&mut out.title);
        merge(&mut out.program);
        Some(out)
    });
    Some(found.collect())
}

/// What a date answers to: "today", "tuesday", "december", "23.12", "23/12/2026", "2026-12-23".
fn date_words(date: Date, today: Date) -> Vec<String> {
    let Date { year, month, day } = date;
    let mut words = vec![
        date.weekday_name().to_lowercase(),
        date.month_name().to_lowercase(),
        year.to_string(),
        format!("{day}.{month}.{year}"),
        format!("{day:02}.{month:02}.{year}"),
        format!("{day}/{month}/{year}"),
        format!("{day:02}/{month:02}/{year}"),
        format!("{year}-{month:02}-{day:02}"),
    ];
    match today.number() - date.number() {
        0 => words.push("today".into()),
        1 => words.push("yesterday".into()),
        _ => {}
    }
    words
}

fn starts(text: &str, word: &str) -> bool {
    // A lone digit would be the start of most dates.
    let short = word.chars().count() < 2;
    !short && position(text, word).is_some_and(|found| found.start == 0)
}

/// One character as the search compares it: without case, and with the dotted and the dotless i
/// as one letter.
fn fold(c: char) -> impl Iterator<Item = char> {
    let c = match c {
        'İ' | 'ı' => 'i',
        other => other,
    };
    c.to_lowercase()
}

/// The bytes of `text` that first match `word`, without regard to case.
pub fn position(text: &str, word: &str) -> Option<Range<usize>> {
    let wanted: Vec<char> = word.chars().flat_map(fold).collect();
    if wanted.is_empty() {
        return None;
    }
    text.char_indices().find_map(|(start, _)| {
        let mut at = 0;
        for (offset, letter) in text[start..].char_indices() {
            for c in fold(letter) {
                if wanted.get(at) != Some(&c) {
                    return None;
                }
                at += 1;
            }
            if at == wanted.len() {
                return Some(start..start + offset + letter.len_utf8());
            }
        }
        None
    })
}

/// Sorted, with those that touch made one.
fn merge(ranges: &mut Vec<Range<usize>>) {
    ranges.sort_by_key(|r| (r.start, r.end));
    let mut out: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for r in ranges.drain(..) {
        match out.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => out.push(r),
        }
    }
    *ranges = out;
}

#[cfg(test)]
mod tests {
    use super::super::sample;
    use super::*;

    fn library() -> (Vec<Item>, Date) {
        let today = Date::new(2026, 12, 23);
        (
            vec![
                sample(4, "Fennel", "Weekly orders – Larkspur", today),
                sample(
                    3,
                    "Codewright",
                    "layout.rs – shelf",
                    Date::new(2026, 12, 22),
                ),
                sample(2, "Fennel", "İnvoice 2041", Date::new(2026, 12, 16)),
                sample(1, "Reel", "Harbour", Date::new(2026, 11, 3)),
            ],
            today,
        )
    }

    fn ids(query: &str) -> Vec<u64> {
        let (items, today) = library();
        find(&items, today, query)
            .unwrap()
            .iter()
            .map(|found| found.id.time_ms() - 1_000)
            .collect()
    }

    #[test]
    fn a_blank_query_asks_for_nothing() {
        let (items, today) = library();
        assert_eq!(find(&items, today, "  "), None);
        assert_eq!(find(&items, today, "zebra"), Some(vec![]));
    }

    #[test]
    fn titles_programs_and_dates_are_searched_and_every_word_must_match() {
        assert_eq!(ids("fennel"), [4, 2]);
        assert_eq!(ids("FENNEL weekly"), [4]);
        assert_eq!(ids("today"), [4]);
        assert_eq!(ids("yesterday"), [3]);
        assert_eq!(ids("december fennel"), [4, 2]);
        assert_eq!(ids("dec"), [4, 3, 2]);
        assert_eq!(ids("16.12"), [2]);
        assert_eq!(ids("2026-11"), [1]);
        assert_eq!(ids("fennel november"), [] as [u64; 0]);
        assert_eq!(ids("invoice"), [2]);
    }

    #[test]
    fn the_marks_are_ranges_of_the_text_as_it_is_written() {
        let (items, today) = library();
        let found = find(&items, today, "invoice fen 20 2041").unwrap();
        assert_eq!(found[0].title, [0..8, 9..13]);
        assert_eq!(&items[2].title[0..8], "İnvoice");
        assert_eq!(found[0].program.first(), Some(&(0..3)));
        assert_eq!(position("Straße", "SS"), None);
        assert_eq!(position("aab", "ab"), Some(1..3));
    }
}
