use super::{
    Day, Filter, Group, Heading, Index, Item, Listing, Marks, Moment, Place, Program, Query, Sort,
    Storage, View, When, fold,
};
use crate::ids::CaptureId;
use std::time::{Duration, Instant};

fn day(year: i32, month: u32, day: u32) -> Day {
    Day::new(year, month, day).unwrap()
}

/// Wednesday 23 December 2026, the day of the design's pictures.
fn today() -> Day {
    day(2026, 12, 23)
}

/// The n-th capture, taken on this day; a higher n is newer.
fn item(n: u64, taken: Day, app: &str, title: &str) -> Item {
    Item {
        id: CaptureId::new(1_000_000 + n, 0),
        time_ms: 1_000_000 + n,
        taken: Moment {
            day: taken,
            minute: 14 * 60 + 2,
        },
        recording: false,
        app: app.into(),
        title: title.into(),
        starred: false,
        annotated: false,
        width: 812,
        height: 460,
        duration_ms: None,
        bytes: None,
        missing: false,
    }
}

fn id(n: u64) -> CaptureId {
    CaptureId::new(1_000_000 + n, 0)
}

fn index(items: Vec<Item>) -> Index {
    let mut index = Index::new();
    index.refresh(items);
    index
}

fn search(index: &Index, text: &str) -> Vec<CaptureId> {
    let view = View {
        query: Query::parse(text, today()),
        ..View::default()
    };
    index.list(&view, today()).ids
}

fn finds(title: &str, text: &str) -> bool {
    !search(&index(vec![item(1, day(2020, 5, 5), "app", title)]), text).is_empty()
}

fn dated(taken: Day, text: &str) -> bool {
    !search(&index(vec![item(1, taken, "app", "title")]), text).is_empty()
}

// Days.

#[test]
fn a_day_is_its_date_and_its_weekday_for_two_centuries() {
    let mut expected = (1969, 12, 31);
    let mut at = day(1969, 12, 31);
    // 31 December 1969 was a Wednesday.
    let mut weekday = 2;
    while expected.0 < 2170 {
        assert_eq!(at.date(), expected);
        assert_eq!(at.weekday(), weekday, "{expected:?}");
        assert_eq!(Day::new(expected.0, expected.1, expected.2), Some(at));
        expected = if Day::new(expected.0, expected.1, expected.2 + 1).is_some() {
            (expected.0, expected.1, expected.2 + 1)
        } else if expected.1 < 12 {
            (expected.0, expected.1 + 1, 1)
        } else {
            (expected.0 + 1, 1, 1)
        };
        at = at.plus(1);
        weekday = (weekday + 1) % 7;
    }
}

#[test]
fn a_date_no_calendar_has_is_no_day() {
    for (y, m, d) in [
        (2026, 2, 29),
        (2100, 2, 29),
        (2026, 6, 31),
        (2026, 13, 1),
        (2026, 0, 1),
        (2026, 1, 0),
        (0, 1, 1),
        (10_000, 1, 1),
    ] {
        assert_eq!(Day::new(y, m, d), None, "{y}-{m}-{d}");
    }
    assert!(Day::new(2024, 2, 29).is_some() && Day::new(2000, 2, 29).is_some());
}

#[test]
fn a_utc_moment_is_the_day_and_minute_and_survives_any_time() {
    // 2026-12-23 14:02:09 UTC.
    let moment = Moment::utc(1_798_034_529_000);
    assert_eq!(moment.day, today());
    assert_eq!(moment.minute, 14 * 60 + 2);
    assert_eq!(Moment::utc(0).day.date(), (1970, 1, 1));
    assert_eq!(Moment::utc(u64::MAX).day.date(), (9999, 12, 31));
}

#[test]
fn headings_follow_the_design_from_a_wednesday() {
    let of = |y, m, d| Heading::of(day(y, m, d), today());
    assert_eq!(of(2026, 12, 23), Heading::Today);
    assert_eq!(of(2026, 12, 22), Heading::Yesterday);
    assert_eq!(of(2026, 12, 21), Heading::Weekday(0));
    assert_eq!(of(2026, 12, 20), Heading::LastWeek);
    assert_eq!(of(2026, 12, 14), Heading::LastWeek);
    let december = Heading::Month {
        year: 2026,
        month: 12,
    };
    assert_eq!(of(2026, 12, 13), december);
    assert_eq!(
        of(2025, 12, 23),
        Heading::Month {
            year: 2025,
            month: 12
        }
    );
    // The clock was set back since: nothing stands above today.
    assert_eq!(of(2027, 1, 2), Heading::Today);
    assert_eq!(
        Heading::LastWeek.span(today()),
        (day(2026, 12, 14), day(2026, 12, 20))
    );
    assert_eq!(
        Heading::Weekday(0).span(today()),
        (day(2026, 12, 21), day(2026, 12, 21))
    );
    assert_eq!(
        december.span(today()),
        (day(2026, 12, 1), day(2026, 12, 13))
    );
    assert!(Heading::Weekday(0).is_one_day() && Heading::Yesterday.is_one_day());
    assert!(!Heading::LastWeek.is_one_day() && !december.is_one_day());
}

#[test]
fn on_a_monday_yesterday_is_not_part_of_last_week() {
    let monday = day(2026, 12, 21);
    assert_eq!(Heading::of(day(2026, 12, 20), monday), Heading::Yesterday);
    assert_eq!(Heading::of(day(2026, 12, 19), monday), Heading::LastWeek);
    assert_eq!(
        Heading::LastWeek.span(monday),
        (day(2026, 12, 14), day(2026, 12, 19))
    );
}

#[test]
fn every_day_is_inside_the_span_of_its_heading_whatever_day_today_is() {
    for shift in 0..400 {
        let today = day(2026, 1, 1).plus(shift);
        for back in 0..120 {
            let at = today.plus(-back);
            let heading = Heading::of(at, today);
            let (first, last) = heading.span(today);
            assert!(first <= at && at <= last, "{at:?} under {heading:?}");
            assert!(Heading::of(first, today) == heading && Heading::of(last, today) == heading);
        }
    }
}

#[test]
fn a_result_names_its_own_day() {
    let of = |d| When::of(day(2026, 12, d), today());
    assert_eq!(of(23), When::Time);
    assert_eq!(of(22), When::WeekdayTime);
    assert_eq!(of(21), When::WeekdayTime);
    assert_eq!(of(20), When::Date);
    assert_eq!(of(1), When::Date);
}

// Folding.

#[test]
fn folding_makes_case_accents_and_the_turkish_i_equal() {
    for text in [
        "istanbul",
        "İstanbul",
        "ISTANBUL",
        "ıstanbul",
        "I\u{307}stanbul",
    ] {
        assert_eq!(fold(text), "istanbul", "{text}");
    }
    assert_eq!(fold("ŞIŞLİ Çağrı Ödülü"), "sisli cagri odulu");
    assert_eq!(fold("Crème Brûlée cre\u{300}me"), "creme brulee creme");
    assert_eq!(fold("Straße ÆØÅ Łódź"), "strasse aeoa lodz");
    assert_eq!(fold("ΟΔΟΣ οδός"), "οδοσ οδοσ");
    assert_eq!(fold("Ёлка елка"), "елка елка");
    // One letter written in one character or in two.
    for (one, two) in [
        ("\u{212b}", "A\u{30a}"),
        ("Ў", "У\u{306}"),
        ("Й", "И\u{306}"),
        ("Ѓ", "Г\u{301}"),
        ("Ќ", "К\u{301}"),
        ("Ѐ", "Е\u{300}"),
        ("Ѝ", "И\u{300}"),
        ("ğ", "g\u{306}"),
        ("Ş", "S\u{327}"),
        ("Ế", "E\u{302}\u{301}"),
    ] {
        assert_eq!(fold(one), fold(two), "{one}");
        assert_eq!(fold(&fold(one)), fold(one), "{one}");
    }
    assert_eq!(fold("日本語 🎉"), "日本語 🎉");
}

#[test]
fn folding_reads_typography_as_it_is_typed() {
    assert_eq!(
        fold("Weekly orders – “Larkspur’s”…\u{a0}now"),
        "weekly orders - \"larkspur's\"... now"
    );
    // Edge puts a zero-width space into its own name.
    assert_eq!(fold("Microsoft\u{200b} Edge"), "microsoft edge");
}

// Searching.

#[test]
fn every_word_must_be_in_the_program_or_the_title() {
    let index = index(vec![
        item(3, today(), "Fennel", "Weekly orders – Larkspur"),
        item(2, today(), "Fennel", "Settings"),
        item(1, today(), "Reel", "Larkspur opening"),
    ]);
    assert_eq!(search(&index, "larkspur"), [id(3), id(1)]);
    assert_eq!(search(&index, "LARK fenn"), [id(3)]);
    assert_eq!(search(&index, "spur weekly"), [id(3)]);
    assert_eq!(search(&index, "orders - lark"), [id(3)]);
    assert!(search(&index, "larkspur settings").is_empty());
    // A word cannot run from the program into the title.
    assert!(search(&index, "fennelweekly").is_empty());
    assert_eq!(search(&index, "  \t ").len(), 3);
}

#[test]
fn the_three_spellings_of_istanbul_find_each_other() {
    for title in ["istanbul", "İstanbul", "ISTANBUL"] {
        for text in ["istanbul", "İstanbul", "ISTANBUL", "ıstanbul"] {
            assert!(finds(title, text), "{text} in {title}");
        }
    }
}

#[test]
fn dates_are_found_the_ways_they_are_written() {
    let taken = day(2026, 12, 23);
    for text in [
        "2026-12",
        "2026-12-23",
        "2026/12/23",
        "2026.12.23",
        "23.12.2026",
        "23/12/2026",
        "23-12-2026",
        "23/12",
        "23.12",
        "23.12.",
        "12/2026",
        "2026",
        "2026-",
        "today",
        "TODAY",
        "December",
        "december 2026",
        "dec 2026",
        "23 december",
        "23 dec",
        "dec 23",
        "Dec 23, 2026",
        "2026 dec",
        "2026 dec 23",
        "2026 December 23",
        "december, title",
        "today,",
        "23 December 2026",
        "23. december",
        "title 23/12",
        "december title",
    ] {
        assert!(dated(taken, text), "{text}");
    }
    for text in [
        "2026-11",
        "2026-12-22",
        "12/23",
        "22/12",
        "23/12/2025",
        "2025",
        "yesterday",
        "november",
        "23 november",
        "dec 22",
        "december 2025",
        "2025 dec",
        "2026 nov",
        "2026 dec 22",
        "31/02",
        "2026-13",
        "dec",
        "decem",
        "23",
        "14:02",
        "december other",
    ] {
        assert!(!dated(taken, text), "{text}");
    }
    assert!(dated(day(2026, 12, 22), "yesterday"));
    assert!(dated(day(2024, 2, 29), "29/2") && dated(day(2024, 2, 29), "29 feb"));
    // Not a leap year: such a date is read as text alone.
    assert!(!dated(day(2025, 2, 28), "29/02/2025"));
}

#[test]
fn a_date_is_still_a_word() {
    assert!(finds("Python 3.11 documentation", "3.11"));
    assert!(finds("Report 2026-12", "2026-12"));
    assert!(finds("Plans for 16 december", "16 dec"));
    assert!(finds("Yesterday, the film", "yesterday"));
    assert!(finds("May I?", "may"));
}

#[test]
fn a_month_in_three_letters_alone_is_only_text() {
    assert!(!dated(day(2026, 3, 4), "mar"));
    assert!(dated(day(2026, 3, 4), "march"));
    assert!(dated(day(2026, 3, 4), "4 mar"));
    assert!(finds("Market", "mar"));
}

#[test]
fn marks_are_ranges_of_the_original_text() {
    let title = "Yeni İSTANBUL – ıstanbul, Straße";
    let index = index(vec![item(1, today(), "İstanbul Kart", title)]);
    let marks = |text: &str| index.marks(id(1), &Query::parse(text, today()));
    let cut = |text: &str| -> Vec<&str> {
        marks(text)
            .title
            .into_iter()
            .map(|range| &title[range])
            .collect()
    };
    assert_eq!(cut("istanbul"), ["İSTANBUL", "ıstanbul"]);
    assert_eq!(
        marks("istanbul").app,
        std::iter::once(0..9).collect::<Vec<_>>()
    );
    assert_eq!(cut("yeni -"), ["Yeni", "–"]);
    // Half of a letter that folds to two marks the whole letter.
    assert_eq!(cut("stras"), ["Straß"]);
    // Words that touch or overlap are one mark.
    assert_eq!(cut("yen eni"), ["Yeni"]);
    assert_eq!(marks(""), Marks::default());
    assert_eq!(index.marks(id(9), &Query::default()), Marks::default());
}

#[test]
fn a_combining_mark_belongs_to_its_letter() {
    let title = "cafe\u{301}s";
    let index = index(vec![item(1, today(), "", title)]);
    let marks = index.marks(id(1), &Query::parse("café", today()));
    assert_eq!(&title[marks.title[0].clone()], "cafe\u{301}");
}

#[test]
fn marks_are_on_character_boundaries_whatever_the_text() {
    let titles = [
        "",
        "\u{301}\u{200b}",
        "\u{200b}e\u{301}\u{302}\u{200d}",
        "ßß ŒŒ ĲĲ … “q”",
        "👩\u{200d}💻 1\u{fe0f}\u{20e3} İİ I\u{307}ı",
        "aaaa",
    ];
    for title in titles {
        let index = index(vec![item(1, today(), title, title)]);
        for word in [
            "a", "aa", "e", "s", "ss s", "i", "ii j", "oe", "...", ".", "\"", "q 1",
        ] {
            let marks = index.marks(id(1), &Query::parse(word, today()));
            assert_eq!(marks.app, marks.title);
            let mut end = None;
            for range in marks.title {
                assert!(range.start < range.end && end.is_none_or(|end| end < range.start));
                assert!(!title[range.clone()].is_empty(), "{word} in {title}");
                end = Some(range.end);
            }
        }
    }
}

#[test]
fn a_capture_without_texts_is_listed_and_found_by_its_date_alone() {
    let index = index(vec![
        item(1, today(), "", ""),
        item(2, today(), "\u{200b}", ""),
    ]);
    assert_eq!(index.list(&View::default(), today()).ids.len(), 2);
    assert!(index.programs(Filter::All).is_empty());
    assert_eq!(search(&index, "today").len(), 2);
    assert!(search(&index, "a").is_empty());
}

#[test]
fn a_date_marks_the_date_and_not_half_a_word() {
    let index = index(vec![item(1, today(), "Fennel", "Plan 23")]);
    let marks = |text: &str| index.marks(id(1), &Query::parse(text, today()));
    let of_date = marks("23 dec");
    assert!(of_date.date && of_date.title.is_empty() && of_date.app.is_empty());
    assert!(!marks("plan").date);
    let both = marks("fennel today");
    assert!(both.date && both.app.len() == 1);
}

// Listing.

fn varied() -> Vec<Item> {
    vec![
        item(1, day(2026, 11, 2), "Reel", "a"),
        Item {
            starred: true,
            bytes: Some(10),
            ..item(2, day(2026, 12, 15), "Fennel", "b")
        },
        Item {
            recording: true,
            bytes: Some(900),
            ..item(3, day(2026, 12, 21), "Fennel", "c")
        },
        Item {
            annotated: true,
            bytes: Some(20),
            ..item(4, day(2026, 12, 23), "FENNEL", "d")
        },
        item(5, day(2026, 12, 23), "", "e"),
    ]
}

#[test]
fn a_listing_is_newest_first_by_day() {
    let index = index(varied());
    let listing = index.list(&View::default(), today());
    assert_eq!(listing.ids, [id(5), id(4), id(3), id(2), id(1)]);
    assert_eq!(listing.searched, 5);
    let group = |heading, range| Group { heading, range };
    let november = Heading::Month {
        year: 2026,
        month: 11,
    };
    assert_eq!(
        listing.groups,
        [
            group(Heading::Today, 0..2),
            group(Heading::Weekday(0), 2..3),
            group(Heading::LastWeek, 3..4),
            group(november, 4..5),
        ]
    );
    let oldest = index.list(
        &View {
            sort: Sort::Oldest,
            ..View::default()
        },
        today(),
    );
    assert_eq!(oldest.ids, [id(1), id(2), id(3), id(4), id(5)]);
    assert_eq!(oldest.groups[0], group(november, 0..1));
    assert_eq!(oldest.groups[3], group(Heading::Today, 3..5));
}

#[test]
fn at_midnight_the_headings_and_the_word_today_move_on() {
    let index = index(varied());
    let tomorrow = today().plus(1);
    let headings: Vec<Heading> = index
        .list(&View::default(), tomorrow)
        .groups
        .iter()
        .map(|group| group.heading)
        .collect();
    assert_eq!(headings[..2], [Heading::Yesterday, Heading::Weekday(0)]);
    let list = |text| {
        let view = View {
            query: Query::parse(text, tomorrow),
            ..View::default()
        };
        index.list(&view, tomorrow).ids
    };
    assert!(list("today").is_empty());
    assert_eq!(list("yesterday"), [id(5), id(4)]);
}

/// The hour that clocks going back repeat: the order is the time's, not the clock's.
#[test]
fn an_hour_that_comes_twice_stays_in_order_under_one_day() {
    let at = |n, minute| Item {
        taken: Moment {
            day: today(),
            minute,
        },
        ..item(n, today(), "", "")
    };
    let index = index(vec![at(3, 65), at(1, 70), at(2, 118)]);
    let listing = index.list(&View::default(), today());
    assert_eq!(listing.ids, [id(3), id(2), id(1)]);
    assert_eq!(listing.groups.len(), 1);
}

#[test]
fn the_largest_first_and_the_unmeasured_last_in_one_flow() {
    let listing = index(varied()).list(
        &View {
            sort: Sort::Largest,
            ..View::default()
        },
        today(),
    );
    assert_eq!(listing.ids, [id(3), id(4), id(2), id(5), id(1)]);
    assert!(listing.groups.is_empty());
}

#[test]
fn a_filter_a_program_and_a_search_narrow_each_other() {
    let index = index(varied());
    let list = |filter, program: Option<&str>, text: &str| {
        index.list(
            &View {
                filter,
                program: program.map(String::from),
                query: Query::parse(text, today()),
                sort: Sort::Newest,
            },
            today(),
        )
    };
    assert_eq!(list(Filter::Screenshots, None, "").ids.len(), 4);
    assert_eq!(list(Filter::Recordings, None, "").ids, [id(3)]);
    assert_eq!(list(Filter::Starred, None, "").ids, [id(2)]);
    assert_eq!(list(Filter::Annotated, None, "").ids, [id(4)]);
    assert_eq!(
        list(Filter::All, Some("fennel"), "").ids,
        [id(4), id(3), id(2)]
    );
    assert!(list(Filter::Starred, Some("reel"), "").ids.is_empty());
    let found = list(Filter::Screenshots, Some("fennel"), "today");
    assert_eq!(found.ids, [id(4)]);
    assert_eq!(
        found.searched, 2,
        "the filter and the program, not the search"
    );
    assert!(found.groups.is_empty(), "results are one flow");
}

#[test]
fn counts_and_programs_are_of_the_whole_library() {
    let index = index(varied());
    let counts = index.counts();
    let of = Filter::ALL.map(|filter| counts.of(filter));
    assert_eq!(of, [5, 4, 1, 1, 1]);
    let program = |key: &str, name: &str, count| Program {
        key: key.into(),
        name: name.into(),
        count,
    };
    // One program in two spellings is one row, named as its newest capture has it.
    assert_eq!(
        index.programs(Filter::All),
        [program("fennel", "FENNEL", 3), program("reel", "Reel", 1)]
    );
    assert_eq!(
        index.programs(Filter::Recordings),
        [program("fennel", "Fennel", 1)]
    );
    assert_eq!(
        index.storage(),
        Storage {
            bytes: 930,
            unmeasured: 2
        }
    );
    // Equal counts are in the order of the names.
    let tied = super::tests::index(vec![
        item(1, today(), "Zebra", ""),
        item(2, today(), "Élan", ""),
    ]);
    assert_eq!(
        tied.programs(Filter::All)
            .iter()
            .map(|program| program.name.as_str())
            .collect::<Vec<_>>(),
        ["Élan", "Zebra"]
    );
}

// Refreshing.

#[test]
fn a_refresh_says_whether_anything_changed_and_keeps_what_was_measured() {
    let mut index = index(varied());
    assert!(!index.refresh(varied()), "the same library");
    index.set_bytes(id(1), 77);
    assert!(!index.refresh(varied()));
    assert_eq!(index.get(id(1)).unwrap().bytes, Some(77));

    let mut changed = varied();
    changed[0].title = "Renamed".into();
    assert!(index.refresh(changed.clone()));
    assert_eq!(search(&index, "renamed"), [id(1)]);

    changed.remove(1);
    assert!(index.refresh(changed.clone()));
    assert!(index.get(id(2)).is_none());

    changed.push(item(6, today(), "New", "one"));
    assert!(index.refresh(changed));
    assert_eq!(search(&index, "new")[0], id(6));
    assert!(index.refresh(Vec::new()));
    assert_eq!(index.list(&View::default(), today()), Listing::default());
}

#[test]
fn a_size_is_forgotten_when_the_files_are_others() {
    let changes: [fn(&mut Item); 3] = [
        |item| item.duration_ms = Some(4000),
        |item| item.annotated = true,
        |item| item.missing = true,
    ];
    for change in changes {
        let mut one = Item {
            recording: true,
            ..item(1, today(), "Reel", "")
        };
        let mut index = index(vec![one.clone()]);
        index.set_bytes(id(1), 77);
        one.starred = true;
        index.refresh(vec![one.clone()]);
        assert_eq!(index.storage().bytes, 77, "a star changes no file");
        change(&mut one);
        assert!(index.refresh(vec![one.clone()]));
        assert_eq!(index.get(id(1)).unwrap().bytes, None);
        one.bytes = Some(90);
        index.refresh(vec![one]);
        assert_eq!(index.storage().bytes, 90);
    }
}

#[test]
fn a_star_shows_at_once_and_the_library_has_the_last_word() {
    let mut index = index(varied());
    index.set_starred(&[id(1), id(99)], true);
    assert_eq!(index.counts().of(Filter::Starred), 2);
    assert!(index.refresh(varied()));
    assert_eq!(index.counts().of(Filter::Starred), 1);
}

#[test]
fn hidden_captures_are_nowhere_until_they_are_shown_again() {
    let mut index = index(varied());
    index.hide(&[id(3), id(4), id(99)]);
    assert_eq!(index.hidden(), [id(4), id(3)]);
    assert_eq!(index.list(&View::default(), today()).ids.len(), 3);
    assert_eq!(index.counts().of(Filter::All), 3);
    assert_eq!(index.programs(Filter::All)[0].count, 1);
    assert_eq!(index.storage().bytes, 10);
    assert!(search(&index, "today").contains(&id(5)));
    assert!(!search(&index, "today").contains(&id(4)));
    // A refresh while the undo is still offered does not bring them back.
    index.refresh(varied());
    assert_eq!(index.hidden(), [id(4), id(3)]);
    index.unhide(&[id(4)]);
    assert_eq!(index.list(&View::default(), today()).ids.len(), 4);
    // Once deleted, nothing of them is kept.
    let mut left = varied();
    left.remove(2);
    index.refresh(left);
    assert!(index.hidden().is_empty());
}

#[test]
fn a_place_is_carried_by_capture() {
    let mut index = index(varied());
    let old = index.list(&View::default(), today());
    let place = Place {
        selected: vec![id(4), id(2)],
        cursor: Some(id(3)),
        anchor: Some(id(4)),
    };
    // A new capture on top moves every position and no id.
    let mut items = varied();
    items.push(item(6, today(), "New", ""));
    index.refresh(items.clone());
    let new = index.list(&View::default(), today());
    assert_eq!(new.carry(&old, &place), place);
    assert_eq!(new.position(id(4)), Some(2));

    // Deleted captures: the next one down takes the cursor and the anchor.
    index.hide(&[id(4), id(3)]);
    let after = index.list(&View::default(), today());
    assert_eq!(
        after.carry(&new, &place),
        Place {
            selected: vec![id(2)],
            cursor: Some(id(2)),
            anchor: Some(id(2)),
        }
    );
    // At the end of the list it is the one before.
    index.hide(&[id(2), id(1)]);
    let end = index.list(&View::default(), today());
    let last = Place {
        selected: vec![id(1)],
        cursor: Some(id(1)),
        anchor: None,
    };
    assert_eq!(
        end.carry(&after, &last),
        Place {
            selected: vec![],
            cursor: Some(id(5)),
            anchor: None,
        }
    );
    // A capture the old listing did not have, and an empty library, leave nothing to go by.
    assert_eq!(Listing::default().carry(&end, &last), Place::default());
    let stranger = Place {
        cursor: Some(id(99)),
        ..Place::default()
    };
    assert_eq!(end.carry(&after, &stranger).cursor, None);
}

// Speed.

/// Ten thousand captures over two years with titles of ordinary length, some in Turkish.
fn large() -> Vec<Item> {
    const APPS: [&str; 7] = [
        "Fennel",
        "Reel",
        "Visual Studio Code",
        "Dosya Gezgini",
        "Terminal",
        "Çizim",
        "Kestrel",
    ];
    const TITLES: [&str; 6] = [
        "Weekly orders – Larkspur, all shops and their deliveries",
        "library.rs - mdcap - a window title as long as an editor makes them",
        "İstanbul Büyükşehir Belediyesi | Ulaşım haritası ve seferler",
        "Pull requests · checks are running on the last commit",
        "Yeni klasör (2)",
        "Quarterly report 2026.xlsx - the third version of it",
    ];
    (0..10_000u64)
        .map(|n| {
            let at = n as usize;
            Item {
                recording: n % 9 == 0,
                starred: n % 31 == 0,
                annotated: n % 5 == 0,
                bytes: Some(n * 7919 % 1_000_003),
                ..item(
                    n,
                    today().plus(-((10_000 - n) as i32) / 14),
                    APPS[at % APPS.len()],
                    &format!("{} {n}", TITLES[at % TITLES.len()]),
                )
            }
        })
        .collect()
}

/// Every keystroke of a few searches, each a parse and a listing: the worst and the mean.
fn keystrokes(index: &Index) -> (Duration, Duration) {
    let mut worst = Duration::ZERO;
    let mut total = Duration::ZERO;
    let mut count = 0;
    for text in [
        "quarterly report 99",
        "istanbul ulasim",
        "larkspur 23 december",
    ] {
        for (end, c) in text.char_indices() {
            for sort in [Sort::Newest, Sort::Largest] {
                let start = Instant::now();
                let view = View {
                    query: Query::parse(&text[..end + c.len_utf8()], today()),
                    sort,
                    ..View::default()
                };
                std::hint::black_box(index.list(&view, today()));
                let took = start.elapsed();
                worst = worst.max(took);
                total += took;
                count += 1;
            }
        }
    }
    (worst, total / count)
}

/// Not a measurement: a bound far above what a slow debug build needs, so that a search whose
/// cost grows with the square of the library cannot pass unseen.
#[test]
fn ten_thousand_captures_are_searched_without_a_wait() {
    let index = index(large());
    let (_, mean) = keystrokes(&index);
    assert!(mean < Duration::from_millis(250), "{mean:?} a keystroke");
}

#[test]
#[ignore = "prints timings: cargo test --release -p mdcap-model search -- --ignored --nocapture"]
fn time_a_keystroke_over_ten_thousand_captures() {
    let items = large();
    let start = Instant::now();
    let mut index = index(items.clone());
    println!("first index:    {:?}", start.elapsed());
    let start = Instant::now();
    index.refresh(items);
    println!("refresh:        {:?}", start.elapsed());
    let start = Instant::now();
    let listing = index.list(&View::default(), today());
    println!("no search:      {:?}", start.elapsed());
    let start = Instant::now();
    std::hint::black_box((index.counts(), index.programs(Filter::All), index.storage()));
    println!("counts:         {:?}", start.elapsed());
    let place = Place {
        selected: listing.ids.clone(),
        cursor: listing.ids.last().copied(),
        anchor: listing.ids.last().copied(),
    };
    let start = Instant::now();
    std::hint::black_box(listing.carry(&listing, &place));
    println!("carry a place:  {:?}", start.elapsed());
    let (worst, mean) = keystrokes(&index);
    println!("keystroke:      {mean:?} mean, {worst:?} worst");
    assert!(worst < Duration::from_millis(5), "{worst:?} a keystroke");
}

#[test]
fn a_length_reads_as_minutes_and_gains_hours_when_there_are_any() {
    let mut item = item(1, Day::default(), "Reel", "Harbour");
    assert_eq!(item.length(), None);
    for (ms, text) in [
        (0, "0:00"),
        (41_999, "0:41"),
        (63_000, "1:03"),
        (3_729_000, "1:02:09"),
    ] {
        item.duration_ms = Some(ms);
        assert_eq!(item.length().as_deref(), Some(text));
    }
    (item.width, item.height) = (1600, 0);
    assert_eq!(item.aspect(), 1.6);
}
