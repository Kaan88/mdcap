//! The countdown before a delayed capture: how long it may be, what it shows and when that
//! changes next. The caller passes the time in; nothing here reads a clock.

use std::ops::RangeInclusive;

/// The delays a capture can have, in whole seconds.
///
/// Zero would be an ordinary capture with a countdown nobody sees. The upper end is far past
/// arranging a screen by hand, and keeps a mistyped number from holding Esc and the capture
/// helper for hours.
pub const SECONDS: RangeInclusive<u32> = 1..=600;

/// The delay as a duration in milliseconds, or why it is refused.
pub fn milliseconds(seconds: u32) -> Result<u64, String> {
    if SECONDS.contains(&seconds) {
        Ok(u64::from(seconds) * 1000)
    } else {
        Err(format!(
            "a delay is from {} to {} seconds, not {seconds}",
            SECONDS.start(),
            SECONDS.end()
        ))
    }
}

/// What the countdown shows at one moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tick {
    /// The seconds left, rounded up, so the first is the whole delay and the last is 1.
    pub seconds: u32,
    /// Milliseconds until the number changes or the countdown ends.
    pub wait_ms: u32,
}

/// The countdown `elapsed_ms` after it began, or `None` once it has ended.
pub fn tick(total_ms: u64, elapsed_ms: u64) -> Option<Tick> {
    let left = total_ms.checked_sub(elapsed_ms).filter(|left| *left > 0)?;
    let seconds = left.div_ceil(1000);
    Some(Tick {
        seconds: u32::try_from(seconds).unwrap_or(u32::MAX),
        // Down to the next whole second. The last wait is what is left.
        wait_ms: u32::try_from(left - (seconds - 1) * 1000).unwrap_or(1000),
    })
}

/// The number as the pill writes it: seconds alone, or minutes and seconds.
pub fn text(seconds: u32) -> String {
    if seconds < 60 {
        seconds.to_string()
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_delay_is_one_second_to_ten_minutes() {
        assert_eq!(milliseconds(1), Ok(1000));
        assert_eq!(milliseconds(600), Ok(600_000));
        for refused in [0, 601, u32::MAX] {
            let reason = milliseconds(refused).unwrap_err();
            assert!(reason.contains("from 1 to 600 seconds"), "{reason}");
        }
    }

    #[test]
    fn the_countdown_shows_every_number_for_a_second_and_then_ends() {
        let mut now = 0;
        let mut shown = Vec::new();
        while let Some(tick) = tick(3000, now) {
            shown.push(tick.seconds);
            assert_eq!(tick.wait_ms, 1000);
            now += u64::from(tick.wait_ms);
        }
        assert_eq!((shown, now), (vec![3, 2, 1], 3000));
        assert_eq!(tick(3000, 9000), None);
        assert_eq!(tick(0, 0), None);
    }

    #[test]
    fn a_late_start_shows_what_is_left_and_wakes_on_the_second() {
        assert_eq!(
            tick(5000, 130),
            Some(Tick {
                seconds: 5,
                wait_ms: 870
            })
        );
        assert_eq!(
            tick(5000, 4999),
            Some(Tick {
                seconds: 1,
                wait_ms: 1
            })
        );
    }

    #[test]
    fn a_minute_or_more_is_written_with_minutes() {
        assert_eq!(text(9), "9");
        assert_eq!(text(59), "59");
        assert_eq!(text(60), "1:00");
        assert_eq!(text(600), "10:00");
    }
}
