//! Capture ids: the short name a capture has in the journal, in its folder and in the library.
//!
//! An id is made from the time the capture was taken and a counter for the captures taken in the
//! same millisecond, so two captures of one millisecond never share a name. The text form uses
//! only digits, lowercase hexadecimal letters and a hyphen, which every file system accepts and
//! which sorts in the same order as the ids themselves.
//!
//! The generator remembers the last id it gave out. When the clock stands still the counter
//! rises; when the clock steps backwards the counter rises too, on the later time, so the ids
//! keep coming in creation order even though the system time went the wrong way. The time in the
//! id is therefore the latest time seen, not always the time passed in; the journal keeps the
//! real time of each capture separately.
//!
//! Deliberately not here: the date and time of day (that needs a time zone, which this crate
//! does not know), the capture's folder path, and uniqueness across restarts of the program.

use std::fmt;

/// The id of one capture, ordered by its creation.
///
/// The time is in milliseconds since the Unix epoch, as passed to `Ids::next`. The counter
/// separates captures of the same millisecond. The derived order is time first and counter
/// second, which is the order the captures were made in.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(
    feature = "journal-checkpoint",
    derive(serde::Serialize, serde::Deserialize),
    serde(into = "String", try_from = "String")
)]
pub struct CaptureId {
    time_ms: u64,
    seq: u64,
}

#[cfg(feature = "journal-checkpoint")]
impl From<CaptureId> for String {
    fn from(id: CaptureId) -> Self {
        id.to_text()
    }
}

#[cfg(feature = "journal-checkpoint")]
impl TryFrom<String> for CaptureId {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::parse(&text).ok_or("invalid capture id in retention checkpoint")
    }
}

impl CaptureId {
    /// The id for a time and counter, for reading a journal by hand and for tests.
    ///
    /// A normal caller uses `Ids::next` instead. Any values are accepted; the generator is what
    /// keeps them increasing.
    pub const fn new(time_ms: u64, seq: u64) -> CaptureId {
        CaptureId { time_ms, seq }
    }

    /// The time the id carries, in milliseconds since the Unix epoch.
    ///
    /// This is the latest time the generator had seen, which is the time given unless the clock
    /// stepped backwards.
    pub const fn time_ms(self) -> u64 {
        self.time_ms
    }

    /// How many captures the generator had already made at this time.
    pub const fn seq(self) -> u64 {
        self.seq
    }

    /// The id as it is written in a file name and in the journal.
    ///
    /// The time is padded to twenty digits and the counter to sixteen lowercase hexadecimal
    /// digits, separated by a hyphen: `00000000173331133300-000000000000beef`. Both widths hold
    /// every `u64`, so comparing the text compares the ids even when the counter has grown large.
    /// The result is ASCII and has no path separator, and `parse` reads it back to the same id.
    pub fn to_text(self) -> String {
        format!("{:020}-{:016x}", self.time_ms, self.seq)
    }

    /// Read an id written by `to_text`.
    ///
    /// The time must be decimal digits and the counter hexadecimal digits, in either case.
    /// Anything else, including extra hyphens and an empty part, gives `None`; a leading zero is
    /// allowed, so a hand-written id reads as the same capture.
    pub fn parse(text: &str) -> Option<CaptureId> {
        let (time, seq) = text.split_once('-')?;
        if time.is_empty()
            || seq.is_empty()
            || seq.contains('-')
            || !time.bytes().all(|b| b.is_ascii_digit())
            || !seq.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return None;
        }
        Some(CaptureId {
            time_ms: time.parse().ok()?,
            seq: u64::from_str_radix(seq, 16).ok()?,
        })
    }
}

impl fmt::Display for CaptureId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_text())
    }
}

/// The maker of capture ids: the last id given out, and nothing else.
///
/// The application owns one of these for the life of the program and calls `next` for every
/// capture. A fresh generator starts as if no capture had been made, so the first id has
/// counter zero.
#[derive(Clone, Debug, Default, Hash, PartialEq, Eq)]
pub struct Ids {
    last: Option<CaptureId>,
}

impl Ids {
    /// A generator that has given out no ids yet.
    pub const fn new() -> Ids {
        Ids { last: None }
    }

    /// A generator that continues after `last`, from a journal replayed at start-up.
    ///
    /// Every id `next` gives out is greater than `last`, whatever time is passed in: the counter
    /// continues, and a clock behind `last` does not help it go back. Call this with
    /// `Replayed::highest_id` so a restart never reuses an id.
    pub const fn resume(last: CaptureId) -> Ids {
        Ids { last: Some(last) }
    }

    /// The id of a capture taken at `now_ms`, and remember it.
    ///
    /// A later time than the last one starts at counter zero. The same time, or an earlier one
    /// because the clock was corrected or stepped backwards, keeps the last time and raises the
    /// counter, so every id is greater than the one before it. A counter that cannot be raised
    /// because it is already the largest moves to the next millisecond with counter zero, which
    /// keeps the text in order; only the absolute end of both ranges cannot grow.
    pub fn next(&mut self, now_ms: u64) -> CaptureId {
        let id = match self.last {
            Some(last) if now_ms <= last.time_ms => match last.seq.checked_add(1) {
                Some(seq) => CaptureId {
                    time_ms: last.time_ms,
                    seq,
                },
                None => CaptureId {
                    time_ms: last.time_ms.saturating_add(1),
                    seq: 0,
                },
            },
            _ => CaptureId {
                time_ms: now_ms,
                seq: 0,
            },
        };
        self.last = Some(id);
        id
    }

    /// The last id given out, or `None` before the first.
    pub const fn last(&self) -> Option<CaptureId> {
        self.last
    }
}

#[cfg(test)]
mod tests {
    use super::{CaptureId, Ids};

    #[test]
    fn a_fresh_generator_numbers_from_the_first_capture() {
        let mut ids = Ids::new();
        assert_eq!(ids.last(), None);
        let first = ids.next(1_000);
        assert_eq!(first, CaptureId::new(1_000, 0));
        assert_eq!(ids.last(), Some(first));
    }

    #[test]
    fn captures_in_the_same_millisecond_raise_the_counter() {
        let mut ids = Ids::new();
        let a = ids.next(1_000);
        let b = ids.next(1_000);
        let c = ids.next(1_000);
        assert_eq!((a.seq(), b.seq(), c.seq()), (0, 1, 2));
        assert_eq!(b.time_ms(), 1_000);
        assert!(a < b && b < c);
    }

    #[test]
    fn a_new_millisecond_starts_the_counter_again() {
        let mut ids = Ids::new();
        ids.next(1_000);
        ids.next(1_000);
        let third = ids.next(1_001);
        assert_eq!(third, CaptureId::new(1_001, 0));
    }

    #[test]
    fn resuming_after_a_restart_keeps_the_clock_behind() {
        let last = CaptureId::new(10_000, 3);
        let mut ids = Ids::resume(last);
        let first = ids.next(5_000);
        assert!(first > last);
        assert_eq!(first, CaptureId::new(10_000, 4));
    }

    #[test]
    fn resuming_in_the_same_millisecond_raises_the_counter() {
        let last = CaptureId::new(10_000, 3);
        let mut ids = Ids::resume(last);
        let first = ids.next(10_000);
        assert_eq!(first, CaptureId::new(10_000, 4));
        assert_eq!(ids.last(), Some(first));
    }

    #[test]
    fn a_counter_at_its_end_moves_to_the_next_millisecond() {
        let last = CaptureId::new(10_000, u64::MAX);
        let mut ids = Ids::resume(last);
        let first = ids.next(0);
        assert_eq!(first, CaptureId::new(10_001, 0));
        assert!(first > last);
    }

    #[test]
    fn a_clock_that_steps_backwards_still_gives_increasing_ids() {
        let mut ids = Ids::new();
        let a = ids.next(2_000);
        let b = ids.next(1_000);
        let c = ids.next(500);
        assert!(a < b && b < c);
        assert_eq!(b.time_ms(), 2_000);
        assert_eq!(c.time_ms(), 2_000);
        assert_eq!((b.seq(), c.seq()), (1, 2));
    }

    #[test]
    fn a_program_restarted_after_the_epoch_gets_ordered_ids_from_its_first_time() {
        let mut ids = Ids::new();
        assert_eq!(ids.next(0), CaptureId::new(0, 0));
        assert_eq!(ids.next(0), CaptureId::new(0, 1));
    }

    #[test]
    fn the_text_form_round_trips() {
        for id in [
            CaptureId::new(0, 0),
            CaptureId::new(1_733_311_333_000, 0xa41f),
            CaptureId::new(u64::MAX, u64::MAX),
        ] {
            let text = id.to_text();
            assert_eq!(CaptureId::parse(&text), Some(id), "{text}");
        }
    }

    #[test]
    fn the_text_form_is_safe_as_a_file_name() {
        let text = CaptureId::new(1_733_311_333_000, 0xbeef).to_text();
        assert_eq!(text, "00000001733311333000-000000000000beef");
        assert!(text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
        assert_eq!(text.len(), 37);
    }

    #[test]
    fn the_text_form_sorts_like_the_ids() {
        let mut ids = Ids::new();
        let mut made = Vec::new();
        for now in [5_000, 5_000, 4_000, 5_001, 5_001, 1] {
            made.push(ids.next(now));
        }
        let mut texts: Vec<String> = made.iter().map(|id| id.to_text()).collect();
        texts.sort();
        assert_eq!(
            texts,
            made.iter().map(|id| id.to_text()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_hundred_thousand_ids_in_one_millisecond_stay_sorted_as_text() {
        let mut ids = Ids::new();
        let mut made = Vec::with_capacity(100_000);
        for _ in 0..100_000 {
            made.push(ids.next(7));
        }
        let mut texts: Vec<String> = made.iter().map(|id| id.to_text()).collect();
        texts.sort();
        assert_eq!(
            texts,
            made.iter().map(|id| id.to_text()).collect::<Vec<_>>()
        );
        assert_eq!(texts.len(), 100_000);
    }

    #[test]
    fn parse_reads_leading_zeros_and_either_case() {
        assert_eq!(
            CaptureId::parse("0000000001000-BEEF"),
            Some(CaptureId::new(1_000, 0xbeef))
        );
        assert_eq!(CaptureId::parse("1000-0"), Some(CaptureId::new(1_000, 0)));
    }

    #[test]
    fn parse_rejects_anything_else() {
        for text in [
            "",
            "-",
            "1000",
            "1000-",
            "-1",
            "1000-1-2",
            "12a4-1",
            "1000-xyz",
            "1000-0x1f",
            " 1000-1",
            "1000-1 ",
            "１０００-1",
        ] {
            assert_eq!(CaptureId::parse(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_pseudo_random_clock_never_makes_two_equal_or_decreasing_ids() {
        let mut ids = Ids::new();
        let mut seed = 0x1234_5678_9abc_def0_u64;
        let mut last = None;
        for _ in 0..1_000 {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let now = seed % 10_000;
            let id = ids.next(now);
            if let Some(previous) = last {
                assert!(previous < id, "{previous:?} then {id:?}");
            }
            assert_eq!(CaptureId::parse(&id.to_text()), Some(id));
            last = Some(id);
        }
    }

    #[test]
    fn the_display_form_is_the_text_form() {
        let id = CaptureId::new(1_000, 2);
        assert_eq!(id.to_string(), id.to_text());
    }

    #[test]
    fn the_largest_values_do_not_panic() {
        let mut ids = Ids::new();
        let a = ids.next(u64::MAX);
        let b = ids.next(u64::MAX);
        assert!(a < b);
        assert_eq!(CaptureId::parse(&b.to_text()), Some(b));
    }
}
