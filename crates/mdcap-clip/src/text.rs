//! `CF_UNICODETEXT`: the characters of a string as UTF-16LE with a terminating zero, with the line
//! ends the Windows clipboard and its readers expect.
//!
//! The clipboard's text formats are line-based in the Windows sense: a line ends with a carriage
//! return and a line feed, and a program that pastes a lone line feed shows the text as one long
//! line (Notepad before version 2018 did exactly that). So every `\n` that does not already follow
//! a `\r` gets a `\r` put in front of it, and a `\r` that is already part of a pair is left alone;
//! a lone `\r` is left alone too, because it is a carriage return the author asked for and not a
//! line ending this module should guess at.
//!
//! A NUL character is written as U+FFFD, the replacement character. The clipboard's text ends at
//! the first NUL, so a NUL that was passed through would cut the paste short and everything after
//! it would be lost; the replacement character says "there was something here" and keeps the rest.
//!
//! Deliberately not here: `CF_TEXT` (the ANSI form, which loses characters and which no program
//! mdcap targets needs), a UTF-8 or UTF-16 byte-order mark, wrapping to a fixed width, and
//! normalising the Unicode (the other characters are passed through as they are).

/// The `CF_UNICODETEXT` bytes for `text`.
///
/// The result is always an even number of bytes, ends with two zero bytes, and holds `\r\n` where
/// the text had a line feed not already preceded by a carriage return. A NUL in the text becomes
/// U+FFFD. An empty string gives the terminator alone, which is an empty clipboard text rather
/// than no text.
pub fn unicode_text(text: &str) -> Vec<u8> {
    // Two bytes a unit, plus the terminator, plus one for each line feed that gains a carriage
    // return; the capacity is only a guess and the vector grows if it is wrong.
    let mut out = Vec::with_capacity(text.len() * 2 + 2);
    let mut previous = None;
    for character in text.chars() {
        if character == '\n' && previous != Some('\r') {
            out.extend_from_slice(&[b'\r', 0]);
        }
        // A NUL would end the paste where it stands, so it is written as the replacement character.
        let character = if character == '\0' {
            '\u{FFFD}'
        } else {
            character
        };
        let mut units = [0u16; 2];
        for unit in character.encode_utf16(&mut units) {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        previous = Some(character);
    }
    out.extend_from_slice(&[0, 0]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The text in the bytes, read back the way a pasting program would.
    fn read(bytes: &[u8]) -> String {
        assert_eq!(bytes.len() % 2, 0, "UTF-16 is a whole number of units");
        assert_eq!(&bytes[bytes.len() - 2..], &[0, 0], "a terminating zero");
        let units: Vec<u16> = bytes[..bytes.len() - 2]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&[low, high]| u16::from_le_bytes([low, high]))
            .collect();
        assert!(!units.contains(&0), "no zero inside the text");
        String::from_utf16(&units).unwrap()
    }

    #[test]
    fn plain_ascii_is_utf16le_with_a_terminator() {
        assert_eq!(unicode_text("ab"), [b'a', 0, b'b', 0, 0, 0]);
        assert_eq!(unicode_text(""), [0, 0], "an empty text is one terminator");
    }

    #[test]
    fn a_line_feed_becomes_a_carriage_return_and_a_line_feed() {
        assert_eq!(read(&unicode_text("a\nb")), "a\r\nb");
        assert_eq!(read(&unicode_text("\n")), "\r\n");
        assert_eq!(
            read(&unicode_text("a\n\nb")),
            "a\r\n\r\nb",
            "two lines, two pairs"
        );
    }

    #[test]
    fn a_line_end_already_in_the_windows_form_is_left_alone() {
        assert_eq!(read(&unicode_text("a\r\nb")), "a\r\nb");
        assert_eq!(
            read(&unicode_text("a\r\r\nb")),
            "a\r\r\nb",
            "a carriage return of its own"
        );
        assert_eq!(read(&unicode_text("a\r\n\r\nb")), "a\r\n\r\nb");
    }

    #[test]
    fn mixed_line_ends_all_come_out_as_pairs() {
        let mixed = "one\ntwo\r\nthree\rfour\n\nfive\r\n";
        assert_eq!(
            read(&unicode_text(mixed)),
            "one\r\ntwo\r\nthree\rfour\r\n\r\nfive\r\n"
        );
        // The same text with every pair already in place is unchanged.
        assert_eq!(read(&unicode_text("a\r\nb\r\n")), "a\r\nb\r\n");
    }

    #[test]
    fn characters_beyond_ascii_and_outside_the_basic_plane_survive() {
        let text = "şeker \u{1F600} fin";
        assert_eq!(read(&unicode_text(text)), text);
        // The emoji is a surrogate pair, so the bytes are longer than two a character.
        assert!(unicode_text(text).len() > text.chars().count() * 2);
        assert_eq!(read(&unicode_text("caf\u{e9}")), "caf\u{e9}");
    }

    #[test]
    fn a_nul_inside_the_text_becomes_the_replacement_character() {
        // A NUL would end the paste at that character, so the rest of the text must survive.
        assert_eq!(read(&unicode_text("a\u{0}b")), "a\u{FFFD}b");
        assert_eq!(read(&unicode_text("\u{0}")), "\u{FFFD}");
        // Nothing else changes: the line ends are still made into pairs.
        assert_eq!(read(&unicode_text("a\nb\u{0}c")), "a\r\nb\u{FFFD}c");
        // Only the terminating zero at the very end is a zero: the body holds none.
        assert_eq!(unicode_text("a\u{0}b").len(), 3 * 2 + 2);
    }

    #[test]
    fn no_character_of_the_text_is_dropped() {
        let text = "tab\there, zero-width\u{200B}, quote \" and backslash \\";
        assert_eq!(read(&unicode_text(text)), text);
    }
}
