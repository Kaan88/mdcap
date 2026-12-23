//! Calendar days, and what a run of captures is called: "Today", "Yesterday", a weekday of this
//! week, "Last week", then the month.

use std::ops::Range;

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const WEEKDAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

/// A day of the calendar. Months and days count from 1; a value outside the calendar is held
/// to the nearest one inside it, so a name can always be given.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date {
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

impl Date {
    pub fn new(year: i32, month: u32, day: u32) -> Date {
        Date {
            year,
            month: month.clamp(1, 12),
            day: day.clamp(1, 31),
        }
    }

    /// Days since 1 January 1970.
    pub fn number(self) -> i64 {
        // The year starts in March here, so that the leap day is its last.
        let year = i64::from(self.year) - i64::from(self.month <= 2);
        let era = year.div_euclid(400);
        let of_era = year.rem_euclid(400);
        let month = (i64::from(self.month) + 9) % 12;
        let of_year = (153 * month + 2) / 5 + i64::from(self.day) - 1;
        era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468
    }

    /// The day a [`number`](Self::number) names.
    pub fn of_number(number: i64) -> Date {
        let shifted = number + 719_468;
        let era = shifted.div_euclid(146_097);
        let of_era = shifted.rem_euclid(146_097);
        let years = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
        let of_year = of_era - (365 * years + years / 4 - years / 100);
        let month = (5 * of_year + 2) / 153;
        let day = of_year - (153 * month + 2) / 5 + 1;
        let month = if month < 10 { month + 3 } else { month - 9 };
        Date {
            year: (years + era * 400 + i64::from(month <= 2)) as i32,
            month: month as u32,
            day: day as u32,
        }
    }

    /// 0 for Monday to 6 for Sunday.
    pub fn weekday(self) -> usize {
        (self.number() + 3).rem_euclid(7) as usize
    }

    pub fn weekday_name(self) -> &'static str {
        WEEKDAYS[self.weekday()]
    }

    pub fn month_name(self) -> &'static str {
        MONTHS[(self.month as usize - 1).min(11)]
    }

    /// "23 December".
    pub fn long(self) -> String {
        format!("{} {}", self.day, self.month_name())
    }

    /// "16 Dec", with the year when it is not `today`'s.
    pub fn short(self, today: Date) -> String {
        let month = &self.month_name()[..3];
        if self.year == today.year {
            format!("{} {month}", self.day)
        } else {
            format!("{} {month} {}", self.day, self.year)
        }
    }
}

/// What a tile's second line says of when it was taken, where no heading names the day: the
/// time alone today, the weekday before it this week, the date in its place before that.
pub fn when(date: Date, clock: &str, today: Date) -> String {
    let ago = today.number() - date.number();
    if ago == 0 {
        clock.into()
    } else if (1..=today.weekday() as i64).contains(&ago) || ago == 1 {
        format!("{} {clock}", &date.weekday_name()[..3])
    } else {
        date.short(today)
    }
}

/// One heading and the listed captures under it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    /// "Today", "Monday", "Last week", "November".
    pub name: String,
    /// The date or dates it stands for.
    pub detail: String,
    /// The places in the list it covers.
    pub range: Range<usize>,
    /// It covers more than one day, so its tiles name their own.
    pub several: bool,
}

#[derive(PartialEq)]
enum Span {
    Day(i64),
    LastWeek,
    Month(i32, u32),
}

/// Splits a list that is in order of time, either way round, into days, last week and months.
pub fn groups(dates: impl IntoIterator<Item = Date>, today: Date) -> Vec<Group> {
    let now = today.number();
    let monday = now - today.weekday() as i64;
    let span = |date: Date| {
        let day = date.number();
        if day >= monday || day == now - 1 {
            Span::Day(day)
        } else if day >= monday - 7 {
            Span::LastWeek
        } else {
            Span::Month(date.year, date.month)
        }
    };
    let mut out: Vec<Group> = Vec::new();
    let mut last = None;
    for (at, date) in dates.into_iter().enumerate() {
        let this = span(date);
        if last.as_ref() == Some(&this) {
            if let Some(group) = out.last_mut() {
                group.range.end = at + 1;
            }
            continue;
        }
        let (name, detail, several) = match this {
            Span::Day(day) => {
                let full = format!("{} {}", date.weekday_name(), date.long());
                match now - day {
                    0 => ("Today".into(), full, false),
                    1 => ("Yesterday".into(), full, false),
                    // A clock that was set back leaves captures of days still to come.
                    ..0 => (full, date.year.to_string(), false),
                    _ => (date.weekday_name().into(), date.long(), false),
                }
            }
            Span::LastWeek => {
                // Yesterday has a heading of its own, also when it was last week's Sunday.
                let end = (monday - 1).min(now - 2);
                (
                    "Last week".into(),
                    between(Date::of_number(monday - 7), Date::of_number(end)),
                    true,
                )
            }
            Span::Month(year, month) => {
                // The month last week began in is named with the days that are left of it.
                let end = Date::of_number(monday - 8);
                let detail = if (end.year, end.month) == (year, month)
                    && Date::of_number(monday - 7).month == month
                {
                    between(Date::new(year, month, 1), end)
                } else {
                    year.to_string()
                };
                (date.month_name().into(), detail, true)
            }
        };
        out.push(Group {
            name,
            detail,
            range: at..at + 1,
            several,
        });
        last = Some(this);
    }
    out
}

/// "14 to 20 December", "30 November to 6 December".
fn between(from: Date, to: Date) -> String {
    if from == to {
        from.long()
    } else if from.month == to.month {
        format!("{} to {}", from.day, to.long())
    } else {
        format!("{} to {}", from.long(), to.long())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(dates: &[(i32, u32, u32)], today: Date) -> Vec<(String, String, Range<usize>)> {
        groups(dates.iter().map(|&(y, m, d)| Date::new(y, m, d)), today)
            .into_iter()
            .map(|g| (g.name, g.detail, g.range))
            .collect()
    }

    #[test]
    fn day_numbers_and_weekdays_agree_with_the_calendar() {
        assert_eq!(Date::new(1970, 1, 1).number(), 0);
        assert_eq!(Date::new(1970, 1, 1).weekday_name(), "Thursday");
        assert_eq!(Date::new(2000, 3, 1).number(), 11_017);
        assert_eq!(Date::new(2026, 12, 23).weekday_name(), "Wednesday");
        for number in -200_000..200_000 {
            assert_eq!(Date::of_number(number).number(), number);
        }
    }

    #[test]
    fn a_list_falls_into_days_last_week_and_months() {
        let today = Date::new(2026, 12, 23);
        let found = named(
            &[
                (2026, 12, 23),
                (2026, 12, 23),
                (2026, 12, 22),
                (2026, 12, 21),
                (2026, 12, 20),
                (2026, 12, 14),
                (2026, 12, 13),
                (2026, 11, 30),
                (2025, 12, 1),
            ],
            today,
        );
        let expect = [
            ("Today", "Wednesday 23 December", 0..2),
            ("Yesterday", "Tuesday 22 December", 2..3),
            ("Monday", "21 December", 3..4),
            ("Last week", "14 to 20 December", 4..6),
            ("December", "1 to 13 December", 6..7),
            ("November", "2026", 7..8),
            ("December", "2025", 8..9),
        ];
        assert_eq!(found.len(), expect.len());
        for (found, (name, detail, range)) in found.iter().zip(expect) {
            assert_eq!((found.0.as_str(), found.1.as_str()), (name, detail));
            assert_eq!(found.2, range);
        }
        // The other way round the same groups come in the other order.
        assert_eq!(
            named(&[(2026, 12, 14), (2026, 12, 20), (2026, 12, 23)], today)[0].2,
            0..2
        );
    }

    #[test]
    fn on_a_monday_yesterday_is_not_part_of_last_week() {
        let found = named(
            &[(2027, 1, 3), (2027, 1, 2), (2026, 12, 27)],
            Date::new(2027, 1, 4),
        );
        assert_eq!(found[0].0, "Yesterday");
        assert_eq!(found[1].1, "28 December to 2 January");
        assert_eq!(
            (found[2].0.as_str(), found[2].1.as_str()),
            ("December", "1 to 27 December")
        );
    }

    #[test]
    fn a_day_still_to_come_is_named_by_its_date() {
        let found = named(&[(2026, 12, 25)], Date::new(2026, 12, 23));
        assert_eq!(found[0].0, "Friday 25 December");
    }

    #[test]
    fn a_tile_without_a_heading_names_its_own_day() {
        let today = Date::new(2026, 12, 23);
        let at = |y, m, d| when(Date::new(y, m, d), "14:02", today);
        assert_eq!(at(2026, 12, 23), "14:02");
        assert_eq!(at(2026, 12, 22), "Tue 14:02");
        assert_eq!(at(2026, 12, 21), "Mon 14:02");
        assert_eq!(at(2026, 12, 16), "16 Dec");
        assert_eq!(at(2025, 12, 16), "16 Dec 2025");
    }
}
