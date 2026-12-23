//! What the editor's text mode needs beside what the overlay's does: it stays on when nothing
//! was found or the reading failed, a code's words are laid out for a panel, and a language has
//! a name.

use mdcap_library::annotations::{Document, Point};
use mdcap_recognize::{Card, Piece, Press};
use windows::{
    Win32::Globalization::{GetLocaleInfoEx, LOCALE_SLOCALIZEDLANGUAGENAME},
    core::HSTRING,
};

use super::{State, TextMode, first_rows, host_lines};

/// How a reading ended for the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Read {
    /// There is a result, which may be that nothing was found, or a reason for none.
    Done,
    /// The picture is no longer the one that was read.
    Changed,
}

impl TextMode {
    /// The result, once, for a host that shows also that there is none.
    pub(crate) fn settle(&mut self, document: &Document) -> Option<Read> {
        let State::Reading(pending) = &self.state else {
            return None;
        };
        let result = pending.poll()?;
        if !self.reads(document) {
            return Some(Read::Changed);
        }
        self.state = match result {
            Ok(found) => State::Shown(Box::new(super::Reader::new(found))),
            Err(reason) => {
                // The languages went with the result, so another cannot be picked now.
                self.forget_language();
                State::Failed(reason)
            }
        };
        Some(Read::Done)
    }

    pub(crate) fn reading(&self) -> bool {
        matches!(self.state, State::Reading(_))
    }

    /// Why the picture could not be read, in the user's words. Its codes may be there all the
    /// same.
    pub(crate) fn failure(&self) -> Option<String> {
        match &self.state {
            State::Reading(_) => None,
            State::Shown(reader) => reader.text_failure(),
            State::Failed(reason) => Some(reason.clone()),
        }
    }

    /// The language that was asked for or used, and all there are.
    pub(crate) fn languages(&self) -> (&[String], Option<&str>) {
        match &self.state {
            State::Shown(reader) => reader.languages(),
            _ => (&[], self.asked.as_deref()),
        }
    }

    pub(crate) fn pieces(&self) -> Vec<Piece> {
        self.reader()
            .map(|reader| reader.pieces(self.size))
            .unwrap_or_default()
    }

    /// A press on the picture, in its pixels: the code it chose, or `None` where it is on the
    /// text.
    pub(crate) fn press_on(&mut self, at: Point, tolerance: f32) -> Option<usize> {
        match self.reader_mut()?.press(super::point(at), tolerance) {
            Press::Code(code) => Some(code),
            Press::Text => None,
        }
    }

    /// The exact text of a code, for Copy.
    pub(crate) fn code_text(&self, code: usize) -> Option<String> {
        self.reader()?.code_text(code).map(Into::into)
    }
}

/// What a panel says of a code, in rows that fit it.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct CodeWords {
    /// The link, or the text.
    pub rows: Vec<String>,
    /// Where the link goes, on as many rows as its host needs.
    pub host: Vec<String>,
    pub warnings: Vec<&'static str>,
    /// The link, when `rows` are all of it: the only one that may be opened.
    pub opens: Option<String>,
}

impl CodeWords {
    /// At most `most` rows in all of `columns` letters. A link that needs more is not offered
    /// to open; the end of its host stays, because that says whose it is.
    pub(crate) fn new(card: &Card, columns: usize, most: usize) -> Self {
        let columns = columns.max(1);
        let Some(link) = &card.link else {
            let letters: Vec<char> = card.text.chars().collect();
            let rows = letters.chunks(columns).map(|row| row.iter().collect());
            return Self {
                rows: first_rows(rows.collect(), most.clamp(1, 12)),
                ..Self::default()
            };
        };
        let rows: Vec<String> = link.rows(columns).into_iter().map(Into::into).collect();
        let mut host = host_lines(link, columns);
        // A warning takes two rows in a narrow panel.
        if rows.len() + host.len() + 2 * link.warnings.len() <= most {
            return Self {
                rows,
                host,
                warnings: link.warnings.clone(),
                opens: Some(link.target.clone()),
            };
        }
        let fits = most.saturating_sub(3).max(1);
        if host.len() > fits {
            host.drain(..host.len() - fits);
            host[0].insert(0, '\u{2026}');
        }
        Self {
            rows: first_rows(rows, (most.saturating_sub(host.len() + 2)).clamp(1, 3)),
            host,
            warnings: vec!["This link is too long to show in full: copy it instead."],
            opens: None,
        }
    }
}

/// A language's own words for the user, "English" for `en-US`, from Windows; the tag where it
/// has none.
pub(crate) fn language_name(tag: &str) -> String {
    let mut name = [0u16; 128];
    // SAFETY: the tag is a live, terminated string and the call writes at most the buffer it
    // is given.
    let written = unsafe {
        GetLocaleInfoEx(
            &HSTRING::from(tag),
            LOCALE_SLOCALIZEDLANGUAGENAME,
            Some(&mut name),
        )
    };
    // The count includes the terminator.
    let name = usize::try_from(written - 1)
        .ok()
        .and_then(|n| name.get(..n));
    match name.map(String::from_utf16_lossy) {
        Some(name) if !name.trim().is_empty() => name,
        _ => tag.into(),
    }
}

#[cfg(test)]
mod tests {
    use mdcap_recognize::inspect_link;

    use super::{super::tests::sample, *};

    fn card(text: &str) -> Card {
        let mut found = sample();
        if let Ok(codes) = &mut found.codes {
            codes[0].text = text.into();
            codes[0].link = inspect_link(text);
        }
        super::super::Reader::new(found).card(0).unwrap()
    }

    /// A link may be opened only with every letter of it and its host on the panel.
    #[test]
    fn a_link_is_offered_only_when_all_of_it_shows() {
        let link = "https://pay.example.test/invoices/2041?from=mail";
        let words = CodeWords::new(&card(link), 20, 12);
        assert_eq!(words.rows.concat(), link);
        assert!(words.host.concat().ends_with("pay.example.test"));
        assert_eq!(words.opens.as_deref(), Some(link));

        let long = format!("https://pay.example.test/{}", "a".repeat(400));
        let words = CodeWords::new(&card(&long), 20, 12);
        assert_eq!(words.opens, None);
        assert!(words.rows.len() + words.host.len() < 12);
        assert!(words.host.concat().ends_with("example.test"));
        assert!(words.warnings[0].contains("too long"));

        // A text has nothing to open, and an end.
        let words = CodeWords::new(&card(&"9".repeat(4000)), 20, 12);
        assert_eq!((words.rows.len(), words.opens), (12, None));
    }

    #[test]
    fn a_language_without_a_name_still_shows_its_tag() {
        assert!(!language_name("en-US").is_empty());
        // Windows says "Unknown Language (x-nothing-here)" by itself; a tag it refuses is shown.
        assert!(language_name("x-nothing-here").contains("x-nothing-here"));
        assert_eq!(language_name("not a tag"), "not a tag");
    }
}
