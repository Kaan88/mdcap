//! Calendar days, and the names the library's page gives them.
//!
//! A day is a count of days, so "yesterday" and "last week" are arithmetic. Nothing here knows
//! a time zone or a clock: the caller passes local days in, today's among them.

/// A calendar day, as days since 1 January 1970.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub struct Day(i32);

impl Day {
    /// The day of this date, or `None` when there is no such date.
    pub fn new(year: i32, month: u32, day: u32) -> Option<Day> {
        if !(1..=9999).contains(&year) || !(1..=12).contains(&month) {
            return None;
        }
        if day == 0 || day > month_days(year, month) {
            return None;
        }
        // Years that start in March put the leap day last. An era is 400 of them.
        let y = if month <= 2 { year - 1 } else { year };
        let era = y.div_euclid(400);
        let year_of_era = y.rem_euclid(400);
        let from_march = (month as i32 + 9) % 12;
        let day_of_year = (153 * from_march + 2) / 5 + day as i32 - 1;
        let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
        Some(Day(era * 146_097 + day_of_era - 719_468))
    }

    /// The year, the month (1 to 12) and the day of the month (from 1).
    pub fn date(self) -> (i32, u32, u32) {
        let days = self.0 + 719_468;
        let era = days.div_euclid(146_097);
        let day_of_era = days.rem_euclid(146_097);
        let year_of_era =
            (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let from_march = (5 * day_of_year + 2) / 153;
        let day = (day_of_year - (153 * from_march + 2) / 5 + 1) as u32;
        let month = (from_march + 2) % 12 + 1;
        let year = era * 400 + year_of_era + i32::from(month <= 2);
        (year, month as u32, day)
    }

    /// The day of the week: 0 is Monday, 6 is Sunday.
    pub fn weekday(self) -> u32 {
        // 1 January 1970 was a Thursday.
        (self.0 + 3).rem_euclid(7) as u32
    }

    /// The day this many days later, or earlier when negative.
    pub fn plus(self, days: i32) -> Day {
        Day(self.0.saturating_add(days))
    }

    /// How many days this one is after `earlier`; negative when it is before it.
    pub fn since(self, earlier: Day) -> i32 {
        self.0.saturating_sub(earlier.0)
    }

    /// The Monday of this day's week.
    fn monday(self) -> Day {
        self.plus(-(self.weekday() as i32))
    }
}

fn month_days(year: i32, month: u32) -> u32 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// When a capture was taken, on the clock on the wall.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub struct Moment {
    pub day: Day,
    /// Minutes since midnight.
    pub minute: u32,
}

impl Moment {
    /// "14:02".
    pub fn clock(self) -> String {
        format!("{:02}:{:02}", self.minute / 60, self.minute % 60)
    }

    /// The moment of a Unix time in milliseconds in UTC, for a caller whose system cannot say
    /// what the local time was.
    pub fn utc(time_ms: u64) -> Moment {
        const DAY_MS: u64 = 24 * 60 * 60 * 1000;
        // The year 9999 is as far as a date goes.
        let days = (time_ms / DAY_MS).min(2_932_896);
        Moment {
            day: Day(days as i32),
            minute: (time_ms % DAY_MS / 60_000) as u32,
        }
    }
}

/// The name over a group of captures.
///
/// Weeks start on Monday. A day in the future (the clock was set back, or the time zone
/// changed) is under `Today`, so that nothing stands above today.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum Heading {
    Today,
    Yesterday,
    /// An earlier day of this week: 0 is Monday.
    Weekday(u32),
    /// The week before this one, without yesterday.
    LastWeek,
    /// Everything before that, a month at a time (1 to 12).
    Month {
        year: i32,
        month: u32,
    },
}

impl Heading {
    /// The heading a day is under.
    pub fn of(day: Day, today: Day) -> Heading {
        let week = today.monday();
        if day >= today {
            Heading::Today
        } else if day == today.plus(-1) {
            Heading::Yesterday
        } else if day >= week {
            Heading::Weekday(day.weekday())
        } else if day >= week.plus(-7) {
            Heading::LastWeek
        } else {
            let (year, month, _) = day.date();
            Heading::Month { year, month }
        }
    }

    /// The first and the last day the heading stands for, whether or not they hold a capture:
    /// the date beside the name ("14 to 20 December").
    pub fn span(self, today: Day) -> (Day, Day) {
        let week = today.monday();
        let before_yesterday = today.plus(-2);
        match self {
            Heading::Today => (today, today),
            Heading::Yesterday => (today.plus(-1), today.plus(-1)),
            Heading::Weekday(weekday) => {
                let day = week.plus(weekday as i32);
                (day, day)
            }
            Heading::LastWeek => (week.plus(-7), week.plus(-1).min(before_yesterday)),
            Heading::Month { year, month } => {
                let first = Day::new(year, month, 1).unwrap_or_default();
                let last = first.plus(month_days(year, month) as i32 - 1);
                (first, last.min(week.plus(-8)))
            }
        }
    }

    /// Whether the heading stands for one day, so that its captures show their time. Under a
    /// heading of several days they show their date.
    pub fn is_one_day(self) -> bool {
        !matches!(self, Heading::LastWeek | Heading::Month { .. })
    }
}

/// What a capture's second line says of its time where no heading names the day: in search
/// results and under [`Sort::Largest`](super::Sort::Largest).
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum When {
    /// Today: the time alone ("14:02").
    Time,
    /// Yesterday or earlier this week: the weekday and the time ("Tue 16:05").
    WeekdayTime,
    /// Before that: the date ("16 Dec"), with its year when that is not this year.
    Date,
}

impl When {
    /// How to name a day seen from today.
    pub fn of(day: Day, today: Day) -> When {
        match Heading::of(day, today) {
            Heading::Today => When::Time,
            Heading::Yesterday | Heading::Weekday(_) => When::WeekdayTime,
            Heading::LastWeek | Heading::Month { .. } => When::Date,
        }
    }
}
