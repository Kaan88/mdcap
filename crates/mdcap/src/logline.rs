//! The resident's log: how a line looks and when the file is rotated.
//!
//! The log is written only when something happens (start, each registration, each notification,
//! each capture, each failure), never on a timer. It is capped at [`CAP`] bytes: when a line
//! would take the file past the cap, the file becomes `resident.old.log` (replacing the older
//! one) and a new file is started, so at most two files and about twice the cap are ever kept.
//!
//! Deliberately not here: opening, renaming and writing the files, and reading the clock; the
//! system edge does those and passes the time in.

/// The largest size of the log file before it is rotated, in bytes.
pub const CAP: u64 = 256 * 1024;

/// A moment of local time, as the edge reads it from the system.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stamp {
    /// The year, such as 2026.
    pub year: u16,
    /// The month, 1 to 12.
    pub month: u16,
    /// The day of the month, 1 to 31.
    pub day: u16,
    /// The hour, 0 to 23.
    pub hour: u16,
    /// The minute, 0 to 59.
    pub minute: u16,
    /// The second, 0 to 59.
    pub second: u16,
    /// The millisecond, 0 to 999.
    pub milli: u16,
}

/// One line of the log, ending in `\r\n`: the time, two spaces, then the text with every line
/// break and control character inside it replaced by a space, so a reason that came from another
/// program cannot forge a second line.
pub fn line(at: Stamp, text: &str) -> String {
    let clean: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}  {}\r\n",
        at.year, at.month, at.day, at.hour, at.minute, at.second, at.milli, clean
    )
}

/// Whether the file of `size` bytes must be rotated before a line of `adding` bytes is written,
/// with the cap `cap`.
///
/// An empty file is never rotated, even for a line longer than the cap, so one huge line cannot
/// make the log rotate forever; the next line then rotates it.
pub fn must_rotate(size: u64, adding: u64, cap: u64) -> bool {
    size > 0 && size.saturating_add(adding) > cap
}

/// What to do with one line, given the file's size and whether a rotation that was needed
/// succeeded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Write {
    /// Append the line, after this note when lines were dropped before.
    Append(Option<String>),
    /// Do not write: the file is full and could not be rotated. The line is counted.
    Drop,
}

/// The count of lines dropped because the full log could not be rotated, kept in memory and
/// reported in the next line that is written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Dropped(pub u64);

impl Dropped {
    /// Decide for one line of `adding` bytes in a file of `size` bytes with the cap `cap`.
    /// `rotate` is called only when the file must be rotated and says whether the rotation
    /// worked (the old copy removed and the file renamed). If it did not, the line is dropped
    /// rather than written past the cap, so a file that cannot be rotated never grows past it.
    pub fn decide(
        &mut self,
        size: u64,
        adding: u64,
        cap: u64,
        rotate: impl FnOnce() -> bool,
    ) -> Write {
        if must_rotate(size, adding, cap) && !rotate() {
            self.0 = self.0.saturating_add(1);
            return Write::Drop;
        }
        let note = (self.0 > 0).then(|| {
            format!(
                "{} log line(s) dropped: the full log could not be rotated",
                self.0
            )
        });
        self.0 = 0;
        Write::Append(note)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_starts_with_the_padded_time_and_ends_in_crlf() {
        let at = Stamp {
            year: 2026,
            month: 12,
            day: 4,
            hour: 9,
            minute: 5,
            second: 3,
            milli: 7,
        };
        assert_eq!(line(at, "start"), "2026-12-04 09:05:03.007  start\r\n");
    }

    #[test]
    fn line_breaks_inside_the_text_become_spaces() {
        let text = line(Stamp::default(), "a\r\nb\tc\u{0}");
        assert_eq!(text.matches('\n').count(), 1);
        assert!(text.ends_with("a  b c \r\n"));
    }

    #[test]
    fn a_file_that_cannot_be_rotated_drops_lines_and_the_next_write_reports_them() {
        let mut d = Dropped::default();
        assert_eq!(
            d.decide(10, 5, 100, || panic!("no rotation needed")),
            Write::Append(None)
        );
        assert_eq!(d.decide(99, 5, 100, || false), Write::Drop);
        assert_eq!(d.decide(99, 5, 100, || false), Write::Drop);
        assert_eq!(d.0, 2);
        match d.decide(99, 5, 100, || true) {
            Write::Append(Some(note)) => assert!(note.starts_with("2 log line(s) dropped")),
            other => panic!("{other:?}"),
        }
        assert_eq!(d, Dropped(0));
        assert_eq!(d.decide(0, 5, 100, || false), Write::Append(None));
    }

    #[test]
    fn rotation_happens_only_when_the_line_would_pass_the_cap() {
        assert!(!must_rotate(0, 10, 100));
        assert!(!must_rotate(90, 10, 100));
        assert!(must_rotate(91, 10, 100));
        assert!(
            !must_rotate(0, 1_000, 100),
            "an empty file takes even a huge line"
        );
        assert!(must_rotate(1, 1_000, 100));
        assert!(must_rotate(u64::MAX, u64::MAX, CAP));
        assert!(!must_rotate(0, 0, 0));
    }
}
