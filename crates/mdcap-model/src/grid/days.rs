//! What a day and a run of captures are called: "Today", "Yesterday", a weekday of this week,
//! "Last week", then the month. The days themselves are [`crate::search`]'s.

use std::ops::Range;

use crate::search::{self, Day, Heading, When};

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

fn month_name(month: u32) -> &'static str {
    MONTHS[(month.max(1) as usize - 1).min(11)]
}

impl Day {
    /// "Wednesday".
    pub fn weekday_name(self) -> &'static str {
        WEEKDAYS[self.weekday() as usize]
    }

    /// "23 December".
    pub fn long(self) -> String {
        let (_, month, day) = self.date();
        format!("{day} {}", month_name(month))
    }

    /// "16 Dec", with the year when it is not `today`'s.
    pub fn short(self, today: Day) -> String {
        let (year, month, day) = self.date();
        let month = &month_name(month)[..3];
        if year == today.date().0 {
            format!("{day} {month}")
        } else {
            format!("{day} {month} {year}")
        }
    }
}

/// What a tile's second line says of when it was taken, where no heading names the day: the
/// time alone today, the weekday before it this week, the date in its place before that.
pub fn when(day: Day, clock: &str, today: Day) -> String {
    match When::of(day, today) {
        When::Time => clock.into(),
        When::WeekdayTime => format!("{} {clock}", &day.weekday_name()[..3]),
        When::Date => day.short(today),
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

/// The names of the headings a listing falls under.
pub fn named(groups: &[search::Group], today: Day) -> Vec<Group> {
    groups
        .iter()
        .map(|group| {
            let (from, to) = group.heading.span(today);
            let full = || format!("{} {}", from.weekday_name(), from.long());
            let (name, detail) = match group.heading {
                Heading::Today => ("Today", full()),
                Heading::Yesterday => ("Yesterday", full()),
                Heading::Weekday(_) => (from.weekday_name(), from.long()),
                Heading::LastWeek => ("Last week", between(from, to)),
                Heading::Month { year, month } => {
                    // The month last week began in is named with the days that are left of it.
                    let whole = to.plus(1).date().1 != month;
                    let detail = if whole {
                        year.to_string()
                    } else {
                        between(from, to)
                    };
                    (month_name(month), detail)
                }
            };
            Group {
                name: name.into(),
                detail,
                range: group.range.clone(),
                several: !group.heading.is_one_day(),
            }
        })
        .collect()
}

/// "14 to 20 December", "30 November to 6 December".
fn between(from: Day, to: Day) -> String {
    if from == to {
        from.long()
    } else if from.date().1 == to.date().1 {
        format!("{} to {}", from.date().2, to.long())
    } else {
        format!("{} to {}", from.long(), to.long())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(year: i32, month: u32, day: u32) -> Day {
        Day::new(year, month, day).unwrap()
    }

    fn names(dates: &[(i32, u32, u32)], today: Day) -> Vec<(String, String, Range<usize>)> {
        let days = dates.iter().map(|&(y, m, d)| day(y, m, d));
        named(&search::groups(days, today), today)
            .into_iter()
            .map(|g| (g.name, g.detail, g.range))
            .collect()
    }

    #[test]
    fn a_list_falls_into_days_last_week_and_months() {
        let today = day(2026, 12, 23);
        let found = names(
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
            names(&[(2026, 12, 14), (2026, 12, 20), (2026, 12, 23)], today)[0].2,
            0..2
        );
    }

    #[test]
    fn on_a_monday_yesterday_is_not_part_of_last_week() {
        let found = names(
            &[(2027, 1, 3), (2027, 1, 2), (2026, 12, 27)],
            day(2027, 1, 4),
        );
        assert_eq!(found[0].0, "Yesterday");
        assert_eq!(found[1].1, "28 December to 2 January");
        assert_eq!(
            (found[2].0.as_str(), found[2].1.as_str()),
            ("December", "1 to 27 December")
        );
    }

    #[test]
    fn a_tile_without_a_heading_names_its_own_day() {
        let today = day(2026, 12, 23);
        let at = |y, m, d| when(day(y, m, d), "14:02", today);
        assert_eq!(at(2026, 12, 23), "14:02");
        assert_eq!(at(2026, 12, 22), "Tue 14:02");
        assert_eq!(at(2026, 12, 21), "Mon 14:02");
        assert_eq!(at(2026, 12, 16), "16 Dec");
        assert_eq!(at(2025, 12, 16), "16 Dec 2025");
    }
}
