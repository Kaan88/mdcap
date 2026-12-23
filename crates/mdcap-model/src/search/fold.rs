//! Folding text for search: what differs only in case, accents or typography becomes equal.
//!
//! Accented Latin letters lose their marks, the four Turkish i (`I ı İ i`) are one letter, so
//! "istanbul", "İstanbul" and "ISTANBUL" find each other, and `ß æ œ þ` become two letters.
//! Curly quotes and long dashes become the ones on a keyboard. Combining marks and the
//! invisible characters some programs put in their titles are dropped. Greek and Cyrillic lose
//! the accents their keyboards leave out. Everything else is lower-cased.

use std::ops::Range;

/// The Latin letters with marks, in runs that fold to the same letters. Sorted.
const RUNS: &[(char, char, &str)] = &[
    ('\u{c0}', '\u{c5}', "a"),
    ('\u{c6}', '\u{c6}', "ae"),
    ('\u{c7}', '\u{c7}', "c"),
    ('\u{c8}', '\u{cb}', "e"),
    ('\u{cc}', '\u{cf}', "i"),
    ('\u{d0}', '\u{d0}', "d"),
    ('\u{d1}', '\u{d1}', "n"),
    ('\u{d2}', '\u{d6}', "o"),
    ('\u{d8}', '\u{d8}', "o"),
    ('\u{d9}', '\u{dc}', "u"),
    ('\u{dd}', '\u{dd}', "y"),
    ('\u{de}', '\u{de}', "th"),
    ('\u{df}', '\u{df}', "ss"),
    ('\u{e0}', '\u{e5}', "a"),
    ('\u{e6}', '\u{e6}', "ae"),
    ('\u{e7}', '\u{e7}', "c"),
    ('\u{e8}', '\u{eb}', "e"),
    ('\u{ec}', '\u{ef}', "i"),
    ('\u{f0}', '\u{f0}', "d"),
    ('\u{f1}', '\u{f1}', "n"),
    ('\u{f2}', '\u{f6}', "o"),
    ('\u{f8}', '\u{f8}', "o"),
    ('\u{f9}', '\u{fc}', "u"),
    ('\u{fd}', '\u{fd}', "y"),
    ('\u{fe}', '\u{fe}', "th"),
    ('\u{ff}', '\u{ff}', "y"),
    ('\u{100}', '\u{105}', "a"),
    ('\u{106}', '\u{10d}', "c"),
    ('\u{10e}', '\u{111}', "d"),
    ('\u{112}', '\u{11b}', "e"),
    ('\u{11c}', '\u{123}', "g"),
    ('\u{124}', '\u{127}', "h"),
    ('\u{128}', '\u{131}', "i"),
    ('\u{132}', '\u{133}', "ij"),
    ('\u{134}', '\u{135}', "j"),
    ('\u{136}', '\u{138}', "k"),
    ('\u{139}', '\u{142}', "l"),
    ('\u{143}', '\u{14b}', "n"),
    ('\u{14c}', '\u{151}', "o"),
    ('\u{152}', '\u{153}', "oe"),
    ('\u{154}', '\u{159}', "r"),
    ('\u{15a}', '\u{161}', "s"),
    ('\u{162}', '\u{167}', "t"),
    ('\u{168}', '\u{173}', "u"),
    ('\u{174}', '\u{175}', "w"),
    ('\u{176}', '\u{178}', "y"),
    ('\u{179}', '\u{17e}', "z"),
    ('\u{17f}', '\u{17f}', "s"),
    ('\u{1a0}', '\u{1a1}', "o"),
    ('\u{1af}', '\u{1b0}', "u"),
    ('\u{1cd}', '\u{1ce}', "a"),
    ('\u{1cf}', '\u{1d0}', "i"),
    ('\u{1d1}', '\u{1d2}', "o"),
    ('\u{1d3}', '\u{1dc}', "u"),
    ('\u{1de}', '\u{1e1}', "a"),
    ('\u{1e2}', '\u{1e3}', "ae"),
    ('\u{1e4}', '\u{1e7}', "g"),
    ('\u{1e8}', '\u{1e9}', "k"),
    ('\u{1ea}', '\u{1ed}', "o"),
    ('\u{1f0}', '\u{1f0}', "j"),
    ('\u{1f4}', '\u{1f5}', "g"),
    ('\u{1f8}', '\u{1f9}', "n"),
    ('\u{1fa}', '\u{1fb}', "a"),
    ('\u{1fc}', '\u{1fd}', "ae"),
    ('\u{1fe}', '\u{1ff}', "o"),
    ('\u{200}', '\u{203}', "a"),
    ('\u{204}', '\u{207}', "e"),
    ('\u{208}', '\u{20b}', "i"),
    ('\u{20c}', '\u{20f}', "o"),
    ('\u{210}', '\u{213}', "r"),
    ('\u{214}', '\u{217}', "u"),
    ('\u{218}', '\u{219}', "s"),
    ('\u{21a}', '\u{21b}', "t"),
    ('\u{21e}', '\u{21f}', "h"),
    ('\u{226}', '\u{227}', "a"),
    ('\u{228}', '\u{229}', "e"),
    ('\u{22a}', '\u{231}', "o"),
    ('\u{232}', '\u{233}', "y"),
    ('\u{1e00}', '\u{1e01}', "a"),
    ('\u{1e02}', '\u{1e07}', "b"),
    ('\u{1e08}', '\u{1e09}', "c"),
    ('\u{1e0a}', '\u{1e13}', "d"),
    ('\u{1e14}', '\u{1e1d}', "e"),
    ('\u{1e1e}', '\u{1e1f}', "f"),
    ('\u{1e20}', '\u{1e21}', "g"),
    ('\u{1e22}', '\u{1e2b}', "h"),
    ('\u{1e2c}', '\u{1e2f}', "i"),
    ('\u{1e30}', '\u{1e35}', "k"),
    ('\u{1e36}', '\u{1e3d}', "l"),
    ('\u{1e3e}', '\u{1e43}', "m"),
    ('\u{1e44}', '\u{1e4b}', "n"),
    ('\u{1e4c}', '\u{1e53}', "o"),
    ('\u{1e54}', '\u{1e57}', "p"),
    ('\u{1e58}', '\u{1e5f}', "r"),
    ('\u{1e60}', '\u{1e69}', "s"),
    ('\u{1e6a}', '\u{1e71}', "t"),
    ('\u{1e72}', '\u{1e7b}', "u"),
    ('\u{1e7c}', '\u{1e7f}', "v"),
    ('\u{1e80}', '\u{1e89}', "w"),
    ('\u{1e8a}', '\u{1e8d}', "x"),
    ('\u{1e8e}', '\u{1e8f}', "y"),
    ('\u{1e90}', '\u{1e95}', "z"),
    ('\u{1e96}', '\u{1e96}', "h"),
    ('\u{1e97}', '\u{1e97}', "t"),
    ('\u{1e98}', '\u{1e98}', "w"),
    ('\u{1e99}', '\u{1e99}', "y"),
    ('\u{1e9a}', '\u{1e9a}', "a"),
    ('\u{1e9b}', '\u{1e9b}', "s"),
    ('\u{1e9e}', '\u{1e9e}', "ss"),
    ('\u{1ea0}', '\u{1eb7}', "a"),
    ('\u{1eb8}', '\u{1ec7}', "e"),
    ('\u{1ec8}', '\u{1ecb}', "i"),
    ('\u{1ecc}', '\u{1ee3}', "o"),
    ('\u{1ee4}', '\u{1ef1}', "u"),
    ('\u{1ef2}', '\u{1ef9}', "y"),
    // The angstrom sign, which some programs write for Å.
    ('\u{212b}', '\u{212b}', "a"),
];

/// Whether a character leaves nothing behind: combining marks, soft hyphens, joiners and
/// direction marks.
fn is_dropped(c: char) -> bool {
    matches!(
        c,
        '\u{ad}'
            | '\u{300}'..='\u{36f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2069}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
    )
}

/// Append what one character folds to.
fn push(c: char, out: &mut String) {
    if c.is_ascii() {
        out.push(c.to_ascii_lowercase());
        return;
    }
    if is_dropped(c) {
        return;
    }
    let run = RUNS.partition_point(|&(_, last, _)| last < c);
    if let Some(&(first, _, plain)) = RUNS.get(run)
        && first <= c
    {
        out.push_str(plain);
        return;
    }
    match c {
        '\u{a0}' | '\u{2007}' | '\u{202f}' => out.push(' '),
        '\u{2018}' | '\u{2019}' | '\u{2bc}' => out.push('\''),
        '\u{201c}'..='\u{201e}' => out.push('"'),
        '\u{2010}'..='\u{2015}' | '\u{2212}' => out.push('-'),
        '\u{2026}' => out.push_str("..."),
        _ => {
            for lower in c.to_lowercase() {
                match lower {
                    'ά' => out.push('α'),
                    'έ' => out.push('ε'),
                    'ή' => out.push('η'),
                    'ί' | 'ϊ' | 'ΐ' => out.push('ι'),
                    'ό' => out.push('ο'),
                    'ύ' | 'ϋ' | 'ΰ' => out.push('υ'),
                    'ώ' => out.push('ω'),
                    'ς' => out.push('σ'),
                    'ё' | 'ѐ' => out.push('е'),
                    'й' | 'ѝ' => out.push('и'),
                    'ў' => out.push('у'),
                    'ѓ' => out.push('г'),
                    'ќ' => out.push('к'),
                    'ї' => out.push('і'),
                    other if is_dropped(other) => {}
                    other => out.push(other),
                }
            }
        }
    }
}

/// The folded text.
pub fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        push(c, &mut out);
    }
    out
}

/// Where the folded words stand in the original text: byte ranges on character boundaries, in
/// order, none touching another.
///
/// A range takes whole characters: a word that ends inside `ß` marks all of it, and the marks
/// that follow a letter go with it.
pub(super) fn find(text: &str, words: &[&str]) -> Vec<Range<usize>> {
    // Where each byte of the folded text came from, and where that character ends.
    let mut folded = String::with_capacity(text.len());
    let mut from: Vec<(usize, usize)> = Vec::with_capacity(text.len());
    for (start, c) in text.char_indices() {
        let end = start + c.len_utf8();
        let before = folded.len();
        push(c, &mut folded);
        if folded.len() == before {
            // Nothing of its own: it belongs to the character before it.
            if let Some((_, last_end)) = from.last().copied() {
                for source in from.iter_mut().rev().take_while(|s| s.1 == last_end) {
                    source.1 = end;
                }
            }
        }
        from.resize(folded.len(), (start, end));
    }
    let mut found: Vec<Range<usize>> = Vec::new();
    for word in words.iter().filter(|word| !word.is_empty()) {
        found.extend(
            folded
                .match_indices(word)
                .map(|(at, _)| from[at].0..from[at + word.len() - 1].1),
        );
    }
    found.sort_by_key(|range| (range.start, range.end));
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(found.len());
    for range in found {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}
