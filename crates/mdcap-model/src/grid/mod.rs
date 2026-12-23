//! The library's grid, without a painter: what is listed, in which order, where each tile lies
//! and what is selected.
//!
//! The application makes one [`Item`] a capture when the library is read, and calls these in
//! turn: [`filter::Filter::order`] says which items are listed and in which order,
//! [`days::groups`] names the days they fall in, [`rows::Rows::new`] places them, and
//! [`choice::Choice`] holds the selection. All of that runs when the list, the filter or the
//! width changes; a frame only asks [`rows::Rows::visible`] and draws what it names.
//!
//! Nothing here knows the time zone or the clock: an item's date and time come in as calendar
//! fields, and so does today.

pub mod choice;
pub mod days;
pub mod filter;
pub mod find;
pub mod leaving;
pub mod rows;

use crate::ids::CaptureId;
use days::Date;

/// One capture as the grid lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub id: CaptureId,
    pub recording: bool,
    /// The title of the window it came from. It may be empty.
    pub title: String,
    /// The program it came from. It is empty when the capture names none.
    pub program: String,
    /// When it was taken, in the user's own time zone.
    pub date: Date,
    pub hour: u32,
    pub minute: u32,
    /// The capture's own size in pixels.
    pub width: u32,
    pub height: u32,
    /// A finished recording's length.
    pub length_ms: Option<u64>,
    pub hdr: bool,
    pub starred: bool,
    pub annotated: bool,
    /// Its folder is gone or there are two of them, so there is nothing to open.
    pub missing: bool,
    /// How much it takes on disk, when known; only "Largest first" reads it.
    pub bytes: u64,
}

impl Item {
    /// Width over height; a capture of no known size counts as 16:10.
    pub fn aspect(&self) -> f32 {
        if self.width == 0 || self.height == 0 {
            1.6
        } else {
            self.width as f32 / self.height as f32
        }
    }

    /// "14:02".
    pub fn clock(&self) -> String {
        format!("{:02}:{:02}", self.hour, self.minute)
    }

    /// "0:41", "1:02:09" for a finished recording.
    pub fn length(&self) -> Option<String> {
        let seconds = self.length_ms? / 1000;
        let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
        Some(if hours > 0 {
            format!("{hours}:{minutes:02}:{seconds:02}")
        } else {
            format!("{minutes}:{seconds:02}")
        })
    }
}

#[cfg(test)]
pub(crate) fn sample(n: u64, program: &str, title: &str, date: Date) -> Item {
    Item {
        id: CaptureId::new(1_000 + n, 1),
        recording: false,
        title: title.into(),
        program: program.into(),
        date,
        hour: 14,
        minute: 2,
        width: 1600,
        height: 900,
        length_ms: None,
        hdr: false,
        starred: false,
        annotated: false,
        missing: false,
        bytes: n,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_length_reads_as_minutes_and_gains_hours_when_there_are_any() {
        let mut item = sample(1, "Reel", "Harbour", Date::new(2026, 12, 23));
        assert_eq!(item.length(), None);
        for (ms, text) in [
            (0, "0:00"),
            (41_999, "0:41"),
            (63_000, "1:03"),
            (3_729_000, "1:02:09"),
        ] {
            item.length_ms = Some(ms);
            assert_eq!(item.length().as_deref(), Some(text));
        }
        assert_eq!(item.clock(), "14:02");
        item.height = 0;
        assert_eq!(item.aspect(), 1.6);
    }
}
