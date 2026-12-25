use std::collections::HashSet;

use super::{After, Key, KeyCode, KeyTable, Mode, ParseError, Parsed, Problem, Row};

fn key(code: KeyCode) -> Key {
    Key::new(code)
}

fn win_shift(code: KeyCode) -> Key {
    Key::with_mods(code, false, false, true, true)
}

fn default_text() -> String {
    String::from(
        "PrintScreen = select\n\
         Win+Shift+S = select\n\
         Win+Shift+R = record\n\
         Ctrl+Shift+PrintScreen = last-region, quiet\n",
    )
}

fn parse_error(text: &str) -> ParseError {
    let Parsed { table, errors } = KeyTable::parse(text);
    match errors.into_iter().next() {
        Some(error) => error,
        None => panic!("expected an error, read {} rows", table.len()),
    }
}

fn assert_reads_as(text: &str, expected: &KeyTable) {
    let parsed = KeyTable::parse(text);
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);
    assert_eq!(parsed.table, *expected);
}

#[test]
fn the_defaults_are_the_four_rows_of_the_design() {
    let table = KeyTable::defaults();
    assert_eq!(table.len(), 4);
    assert_eq!(
        table.rows()[0],
        Row::new(key(KeyCode::PrintScreen), Mode::Select, After::AsSetting)
    );
    assert_eq!(
        table.rows()[1],
        Row::new(win_shift(KeyCode::S), Mode::Select, After::AsSetting)
    );
    assert_eq!(
        table.rows()[2],
        Row::new(win_shift(KeyCode::R), Mode::Record, After::AsSetting)
    );
    assert_eq!(
        table.rows()[3],
        Row::new(
            Key::with_mods(KeyCode::PrintScreen, true, false, true, false),
            Mode::LastRegion,
            After::Quiet
        )
    );
}

#[test]
fn the_defaults_have_no_problems() {
    assert_eq!(KeyTable::defaults().check(), Vec::new());
}

#[test]
fn every_key_code_has_a_readable_name() {
    for &code in KeyCode::ALL {
        assert!(!code.name().is_empty());
        assert_eq!(KeyCode::parse(code.name()), Some(code));
    }
}

#[test]
fn all_key_codes_are_listed_once_with_distinct_names() {
    let names: HashSet<&str> = KeyCode::ALL.iter().map(|code| code.name()).collect();
    assert_eq!(KeyCode::ALL.len(), 89);
    assert_eq!(names.len(), KeyCode::ALL.len());
}

#[test]
fn key_codes_are_read_ignoring_case() {
    assert_eq!(KeyCode::parse("s"), Some(KeyCode::S));
    assert_eq!(KeyCode::parse("f12"), Some(KeyCode::F12));
    assert_eq!(KeyCode::parse("printscreen"), Some(KeyCode::PrintScreen));
    assert_eq!(KeyCode::parse(" 7 "), Some(KeyCode::Seven));
}

#[test]
fn the_short_names_a_keyboard_prints_are_accepted() {
    assert_eq!(KeyCode::parse("PrtSc"), Some(KeyCode::PrintScreen));
    assert_eq!(KeyCode::parse("Esc"), Some(KeyCode::Escape));
    assert_eq!(KeyCode::parse("Del"), Some(KeyCode::Delete));
    assert_eq!(KeyCode::parse("Ins"), Some(KeyCode::Insert));
    assert_eq!(KeyCode::parse("PgUp"), Some(KeyCode::PageUp));
    assert_eq!(KeyCode::parse("PgDn"), Some(KeyCode::PageDown));
    assert_eq!(KeyCode::parse("Return"), Some(KeyCode::Enter));
    assert_eq!(KeyCode::parse("ArrowLeft"), Some(KeyCode::Left));
}

#[test]
fn an_unknown_key_code_is_none() {
    for text in ["", " ", "F25", "F0", "SS", "Ctrl", "Print Screen", "!"] {
        assert_eq!(KeyCode::parse(text), None, "{text:?}");
    }
}

#[test]
fn print_screen_reads_prtsc_to_a_person_and_print_screen_in_the_file() {
    assert_eq!(KeyCode::PrintScreen.label(), "PrtSc");
    assert_eq!(KeyCode::PrintScreen.name(), "PrintScreen");
    assert_eq!(KeyCode::S.label(), "S");
}

#[test]
fn display_lists_the_modifiers_as_the_user_reads_them() {
    let combo = Key::with_mods(KeyCode::S, false, false, true, true);
    assert_eq!(combo.display(), ["Win", "Shift", "S"]);
    assert_eq!(
        Key::with_mods(KeyCode::PrintScreen, true, false, true, false).display(),
        ["Ctrl", "Shift", "PrtSc"]
    );
    assert_eq!(key(KeyCode::F5).display(), ["F5"]);
    assert_eq!(
        Key::with_mods(KeyCode::A, true, true, true, true).display(),
        ["Win", "Ctrl", "Alt", "Shift", "A"]
    );
}

#[test]
fn every_key_round_trips_through_its_text() {
    for &code in KeyCode::ALL {
        let key = Key::with_mods(code, true, true, true, true);
        assert_eq!(Key::parse(&key.to_text()), Ok(key), "{code:?}");
    }
}

#[test]
fn a_key_reads_modifiers_in_any_order_and_case() {
    let expected = Key::with_mods(KeyCode::S, true, false, true, true);
    assert_eq!(Key::parse("shift+WIN+ctrl+s"), Ok(expected));
    assert_eq!(
        Key::parse("  Control + Shift + Windows + S  "),
        Ok(expected)
    );
}

#[test]
fn a_key_with_no_modifier_writes_only_its_code() {
    assert_eq!(key(KeyCode::PrintScreen).to_text(), "PrintScreen");
    assert_eq!(Key::parse("PrintScreen"), Ok(key(KeyCode::PrintScreen)));
}

#[test]
fn a_bad_key_says_what_is_wrong() {
    assert_eq!(Key::parse("").unwrap_err(), "the key is empty");
    assert_eq!(
        Key::parse("Ctrl+").unwrap_err(),
        "the key has an empty part (is there a doubled '+')?"
    );
    assert_eq!(
        Key::parse("Ctrl+Ctrl+S").unwrap_err(),
        "Ctrl is given twice"
    );
    assert_eq!(
        Key::parse("Shift+S+Shift").unwrap_err(),
        "Shift is given twice"
    );
    assert_eq!(Key::parse("Alt+Alt").unwrap_err(), "Alt is given twice");
    assert_eq!(Key::parse("Win+Win").unwrap_err(), "Win is given twice");
    assert_eq!(
        Key::parse("S+A").unwrap_err(),
        "only one key can be given, and \"A\" is a second one"
    );
    assert_eq!(Key::parse("Foo").unwrap_err(), "unknown key \"Foo\"");
    assert_eq!(
        Key::parse("Ctrl").unwrap_err(),
        "the key needs a name such as S, F5 or PrintScreen"
    );
}

#[test]
fn every_mode_round_trips_through_its_text() {
    let modes = [
        Mode::Select,
        Mode::Window,
        Mode::Display,
        Mode::AllDisplays,
        Mode::LastRegion,
        Mode::Preset(String::from("720p")),
        Mode::Preset(String::from("Portrait 9:16")),
        Mode::SelectAfterDelay(0),
        Mode::SelectAfterDelay(10),
        Mode::Scroll,
        Mode::Record,
        Mode::RecordLastRegion,
    ];
    for mode in modes {
        assert_eq!(Mode::parse(&mode.to_text()), Ok(mode.clone()), "{mode:?}");
    }
}

#[test]
fn modes_are_read_ignoring_case_and_spaces() {
    assert_eq!(Mode::parse(" Select "), Ok(Mode::Select));
    assert_eq!(Mode::parse("ALL-DISPLAYS"), Ok(Mode::AllDisplays));
    assert_eq!(
        Mode::parse("PRESET: My Size "),
        Ok(Mode::Preset(String::from("My Size")))
    );
    assert_eq!(Mode::parse("Delay:15"), Ok(Mode::SelectAfterDelay(15)));
}

#[test]
fn a_bad_mode_says_what_is_wrong() {
    assert_eq!(
        Mode::parse("everything").unwrap_err(),
        "unknown mode \"everything\""
    );
    assert_eq!(
        Mode::parse("preset:").unwrap_err(),
        "a preset mode needs a name after \"preset:\""
    );
    assert_eq!(
        Mode::parse("preset:   ").unwrap_err(),
        "a preset mode needs a name after \"preset:\""
    );
    assert_eq!(
        Mode::parse("delay:").unwrap_err(),
        "a delay needs a number of seconds after \"delay:\""
    );
    assert_eq!(
        Mode::parse("delay:soon").unwrap_err(),
        "the delay \"soon\" is not a whole number of seconds"
    );
    assert_eq!(
        Mode::parse("delay:-1").unwrap_err(),
        "the delay \"-1\" is not a whole number of seconds"
    );
    assert_eq!(
        Mode::parse("delay:99999999999").unwrap_err(),
        "the delay \"99999999999\" is too large"
    );
}

#[test]
fn every_after_choice_round_trips_through_its_text() {
    for after in [
        After::AsSetting,
        After::Annotate,
        After::Quiet,
        After::OpenEditor,
        After::AutoCopy,
    ] {
        assert_eq!(After::parse(after.to_text()), Ok(after), "{after:?}");
    }
    assert_eq!(After::parse(" Quiet "), Ok(After::Quiet));
}

#[test]
fn an_unknown_after_choice_says_what_is_wrong() {
    assert_eq!(
        After::parse("later").unwrap_err(),
        "unknown after-capture choice \"later\""
    );
    assert_eq!(
        After::parse("").unwrap_err(),
        "unknown after-capture choice \"\""
    );
}

#[test]
fn a_row_writes_the_after_choice_only_when_it_is_not_the_setting() {
    let plain = Row::new(key(KeyCode::PrintScreen), Mode::Select, After::AsSetting);
    assert_eq!(plain.to_text(), "PrintScreen = select");
    let quiet = Row::new(
        Key::with_mods(KeyCode::PrintScreen, true, false, true, false),
        Mode::LastRegion,
        After::Quiet,
    );
    assert_eq!(
        quiet.to_text(),
        "Ctrl+Shift+PrintScreen = last-region, quiet"
    );
}

#[test]
fn a_row_round_trips() {
    let rows = [
        Row::new(key(KeyCode::PrintScreen), Mode::Select, After::AsSetting),
        Row::new(win_shift(KeyCode::S), Mode::Select, After::Annotate),
        Row::new(win_shift(KeyCode::R), Mode::Record, After::AsSetting),
        Row::new(
            Key::with_mods(KeyCode::F12, true, true, false, false),
            Mode::Window,
            After::OpenEditor,
        ),
    ];
    for row in rows {
        assert_eq!(Row::parse(&row.to_text()), Ok(row.clone()), "{row:?}");
    }
}

#[test]
fn a_row_reads_with_and_without_an_after_choice() {
    assert_eq!(
        Row::parse("Ctrl+S = select"),
        Ok(Row::new(
            Key::with_mods(KeyCode::S, true, false, false, false),
            Mode::Select,
            After::AsSetting
        ))
    );
    assert_eq!(
        Row::parse("Ctrl+S = select, as-setting"),
        Ok(Row::new(
            Key::with_mods(KeyCode::S, true, false, false, false),
            Mode::Select,
            After::AsSetting
        ))
    );
}

#[test]
fn a_bad_row_says_what_is_wrong() {
    assert_eq!(
        Row::parse("Ctrl+S select").unwrap_err(),
        "the line needs a '=' between the key and the mode"
    );
    assert_eq!(
        Row::parse("Ctrl+S = select = quiet").unwrap_err(),
        "the line has more than one '='"
    );
    assert_eq!(Row::parse("Ctrl+S = ").unwrap_err(), "the mode is missing");
    assert_eq!(
        Row::parse("Ctrl+S = select, ").unwrap_err(),
        "the after-capture part is empty (remove the comma)"
    );
    assert_eq!(
        Row::parse("Ctrl+S = select, quiet, later").unwrap_err(),
        "the line has more than a mode and an after-capture part"
    );
}

#[test]
fn the_default_table_writes_the_text_of_the_design() {
    assert_eq!(KeyTable::defaults().to_text(), default_text());
}

#[test]
fn the_default_text_parses_to_the_default_table() {
    assert_reads_as(&default_text(), &KeyTable::defaults());
}

#[test]
fn an_empty_table_writes_nothing_and_reads_back_empty() {
    let table = KeyTable::new();
    assert!(table.is_empty());
    assert_eq!(table.to_text(), "");
    assert_reads_as("", &table);
    assert_eq!(KeyTable::default(), KeyTable::new());
}

#[test]
fn blank_lines_and_comments_are_skipped() {
    let text = "\n# the keys\n   \nWin+Shift+S = select\n\n# another\nCtrl+S = select, quiet\n";
    let table = KeyTable::parse(text).table;
    assert_eq!(table.len(), 2);
    assert_eq!(table.rows()[0].mode, Mode::Select);
    assert_eq!(table.rows()[1].after, After::Quiet);
}

#[test]
fn a_comment_may_follow_a_row() {
    let parsed = KeyTable::parse("Ctrl+S = select # used every day\n");
    let table = parsed.table;
    assert!(parsed.errors.is_empty());
    assert_eq!(table.len(), 1);
    assert_eq!(table.rows()[0].mode, Mode::Select);
}

#[test]
fn a_table_round_trips_with_comments_and_windows_line_endings() {
    let text = "PrintScreen = select\r\n\r\n# mine\r\nCtrl+S = window, quiet\r\n";
    let table = KeyTable::parse(text).table;
    assert_eq!(table.len(), 2);
    let again = table.to_text();
    assert_reads_as(&again, &table);
}

#[test]
fn a_parse_error_counts_every_line() {
    let error = parse_error("# comment\n\nPrintScreen = select\nCtrl+S = nonsense\n");
    assert_eq!(error.line, 4);
    assert_eq!(error.reason, "unknown mode \"nonsense\"");
    assert_eq!(error.to_string(), "line 4: unknown mode \"nonsense\"");
}

#[test]
fn a_parse_error_names_the_first_bad_line() {
    let error = parse_error("Ctrl+S = select\nbad row\nCtrl+A = select\n");
    assert_eq!(error.line, 2);
    assert_eq!(
        error.reason,
        "the line needs a '=' between the key and the mode"
    );
}

#[test]
fn every_kind_of_bad_line_is_reported() {
    let cases = [
        ("Crl+S = select", "unknown key \"Crl\""),
        (
            "Ctrl+ = select",
            "the key has an empty part (is there a doubled '+')?",
        ),
        (" = select", "the key is empty"),
        (
            "Ctrl+S = preset:",
            "a preset mode needs a name after \"preset:\"",
        ),
        (
            "Ctrl+S = delay:x",
            "the delay \"x\" is not a whole number of seconds",
        ),
        (
            "Ctrl+S = select, later",
            "unknown after-capture choice \"later\"",
        ),
    ];
    for (line, reason) in cases {
        let error = parse_error(line);
        assert_eq!(error.line, 1);
        assert_eq!(error.reason, reason, "{line:?}");
    }
}

#[test]
fn a_duplicate_key_is_read_and_then_reported_by_check() {
    let table = KeyTable::parse("Ctrl+S = select\nCtrl+S = window\n").table;
    assert_eq!(table.len(), 2);
    assert_eq!(
        table.check(),
        [Problem::DuplicateKey {
            row: 1,
            first: 0,
            key: Key::with_mods(KeyCode::S, true, false, false, false),
        }]
    );
}

#[test]
fn check_reports_a_duplicate_on_every_later_row() {
    let mut table = KeyTable::defaults();
    table.add(Row::new(
        key(KeyCode::PrintScreen),
        Mode::Window,
        After::AsSetting,
    ));
    let problems = table.check();
    assert_eq!(
        problems,
        [Problem::DuplicateKey {
            row: 4,
            first: 0,
            key: key(KeyCode::PrintScreen),
        }]
    );
}

#[test]
fn check_reports_a_bare_letter_or_digit() {
    let mut table = KeyTable::new();
    table.add(Row::new(key(KeyCode::S), Mode::Select, After::AsSetting));
    table.add(Row::new(key(KeyCode::Five), Mode::Select, After::AsSetting));
    assert_eq!(
        table.check(),
        [
            Problem::KeyWithoutModifier {
                row: 0,
                key: key(KeyCode::S),
            },
            Problem::KeyWithoutModifier {
                row: 1,
                key: key(KeyCode::Five),
            },
        ]
    );
}

#[test]
fn shift_does_not_make_a_letter_harmless() {
    let mut table = KeyTable::new();
    table.add(Row::new(
        Key::with_mods(KeyCode::S, false, false, true, false),
        Mode::Select,
        After::AsSetting,
    ));
    assert_eq!(
        table.check(),
        [Problem::KeyWithoutModifier {
            row: 0,
            key: Key::with_mods(KeyCode::S, false, false, true, false),
        }]
    );
}

#[test]
fn control_alt_or_win_makes_a_letter_or_digit_fine() {
    for modifier in 0..3 {
        let mut table = KeyTable::new();
        let key = match modifier {
            0 => Key::with_mods(KeyCode::S, true, false, false, false),
            1 => Key::with_mods(KeyCode::Five, false, true, false, false),
            _ => Key::with_mods(KeyCode::A, false, false, false, true),
        };
        table.add(Row::new(key, Mode::Select, After::AsSetting));
        assert!(table.check().is_empty(), "{key:?}");
    }
}

#[test]
fn print_screen_pause_scroll_lock_and_function_keys_need_no_modifier() {
    let mut table = KeyTable::new();
    for code in [
        KeyCode::PrintScreen,
        KeyCode::Pause,
        KeyCode::ScrollLock,
        KeyCode::F1,
        KeyCode::F12,
        KeyCode::F24,
    ] {
        table.add(Row::new(key(code), Mode::Select, After::AsSetting));
    }
    assert!(table.check().is_empty());
}

#[test]
fn check_reports_bare_navigation_keys_and_punctuation() {
    let mut table = KeyTable::new();
    let codes = [
        KeyCode::Space,
        KeyCode::Enter,
        KeyCode::Tab,
        KeyCode::Backspace,
        KeyCode::Delete,
        KeyCode::Insert,
        KeyCode::Escape,
        KeyCode::Up,
        KeyCode::Left,
        KeyCode::Home,
        KeyCode::End,
        KeyCode::PageUp,
        KeyCode::PageDown,
        KeyCode::Comma,
        KeyCode::Period,
        KeyCode::Slash,
        KeyCode::Equal,
    ];
    for (row, code) in codes.into_iter().enumerate() {
        table.add(Row::new(key(code), Mode::Select, After::AsSetting));
        assert_eq!(
            table.check().last(),
            Some(&Problem::KeyWithoutModifier {
                row,
                key: key(code),
            }),
            "{code:?}"
        );
    }
}

#[test]
fn shift_only_still_counts_for_the_keys_a_person_uses() {
    for code in [KeyCode::Tab, KeyCode::Space, KeyCode::Semicolon] {
        let mut table = KeyTable::new();
        let shifted = Key::with_mods(code, false, false, true, false);
        table.add(Row::new(shifted, Mode::Select, After::AsSetting));
        assert_eq!(
            table.check(),
            [Problem::KeyWithoutModifier {
                row: 0,
                key: shifted,
            }],
            "{code:?}"
        );
    }
}

#[test]
fn control_alt_or_win_makes_every_key_fine() {
    for code in [KeyCode::Tab, KeyCode::Space, KeyCode::Comma, KeyCode::Enter] {
        for modifier in 0..3 {
            let mut table = KeyTable::new();
            let key = match modifier {
                0 => Key::with_mods(code, true, false, false, false),
                1 => Key::with_mods(code, false, true, false, false),
                _ => Key::with_mods(code, false, false, false, true),
            };
            table.add(Row::new(key, Mode::Select, After::AsSetting));
            assert!(table.check().is_empty(), "{key:?}");
        }
    }
}

#[test]
fn check_reports_an_after_choice_on_a_recording() {
    let mut table = KeyTable::new();
    table.add(Row::new(win_shift(KeyCode::R), Mode::Record, After::Quiet));
    table.add(Row::new(
        win_shift(KeyCode::F),
        Mode::RecordLastRegion,
        After::OpenEditor,
    ));
    assert_eq!(
        table.check(),
        [
            Problem::AfterOnRecording { row: 0 },
            Problem::AfterOnRecording { row: 1 },
        ]
    );
}

#[test]
fn a_recording_row_with_the_setting_choice_is_fine() {
    let mut table = KeyTable::new();
    table.add(Row::new(
        win_shift(KeyCode::R),
        Mode::Record,
        After::AsSetting,
    ));
    assert!(table.check().is_empty());
}

#[test]
fn add_appends_and_says_the_index() {
    let mut table = KeyTable::new();
    assert_eq!(
        table.add(Row::new(key(KeyCode::F5), Mode::Select, After::AsSetting)),
        0
    );
    assert_eq!(
        table.add(Row::new(key(KeyCode::F6), Mode::Select, After::AsSetting)),
        1
    );
    assert_eq!(table.len(), 2);
    assert!(!table.is_empty());
}

#[test]
fn set_replaces_a_row_and_refuses_an_index_that_is_not_there() {
    let mut table = KeyTable::defaults();
    let replacement = Row::new(key(KeyCode::F5), Mode::Window, After::Quiet);
    assert!(table.set(0, replacement.clone()));
    assert_eq!(table.rows()[0], replacement);
    assert!(!table.set(
        99,
        Row::new(key(KeyCode::F6), Mode::Select, After::AsSetting)
    ));
    assert_eq!(table.len(), 4);
}

#[test]
fn remove_takes_a_row_out_and_refuses_an_index_that_is_not_there() {
    let mut table = KeyTable::defaults();
    let removed = table.remove(1).expect("a row");
    assert_eq!(removed.key, win_shift(KeyCode::S));
    assert_eq!(table.len(), 3);
    assert_eq!(table.remove(99), None);
    assert_eq!(table.len(), 3);
}

#[test]
fn a_table_of_every_mode_and_after_round_trips() {
    let modes = [
        Mode::Select,
        Mode::Window,
        Mode::Display,
        Mode::AllDisplays,
        Mode::LastRegion,
        Mode::Scroll,
        Mode::Record,
        Mode::RecordLastRegion,
    ];
    let codes = [
        KeyCode::F1,
        KeyCode::F2,
        KeyCode::F3,
        KeyCode::F4,
        KeyCode::F5,
        KeyCode::F6,
        KeyCode::F7,
        KeyCode::F8,
        KeyCode::F9,
        KeyCode::F10,
    ];
    let afters = [
        After::AsSetting,
        After::Annotate,
        After::Quiet,
        After::OpenEditor,
    ];
    let mut table = KeyTable::new();
    for (index, mode) in modes.into_iter().enumerate() {
        let row = Row::new(
            Key::with_mods(codes[index], true, false, false, false),
            mode,
            afters[index % afters.len()],
        );
        table.add(row);
    }
    let text = table.to_text();
    assert_reads_as(&text, &table);
    assert_eq!(KeyTable::parse(&text).table.to_text(), text);
}

#[test]
fn a_bad_line_after_a_good_one_keeps_the_line_number() {
    let error = parse_error(
        "PrintScreen = select\n\
         Win+Shift+S = select\n\
         Ctrl+Shift+PrintScreen = last-region, quiet, extra\n",
    );
    assert_eq!(error.line, 3);
    assert_eq!(
        error.reason,
        "the line has more than a mode and an after-capture part"
    );
}

#[test]
fn one_bad_line_does_not_lose_the_rows_around_it() {
    let parsed = KeyTable::parse(
        "Ctrl+S = select\n\
         hover = newer syntax\n\
         Ctrl+A = window\n",
    );
    assert_eq!(parsed.table.len(), 2);
    assert_eq!(parsed.errors.len(), 1);
    assert_eq!(parsed.errors[0].line, 2);
    assert_eq!(parsed.table.rows()[1].mode, Mode::Window);
}

#[test]
fn unreadable_lines_are_written_back_where_they_were() {
    let text = "newer one\n\
                Ctrl+S = select\n\
                newer two\n\
                Ctrl+A = window\n";
    let parsed = KeyTable::parse(text);
    assert_eq!(parsed.errors.len(), 2);
    assert_eq!(parsed.table.to_text(), text);
}

#[test]
fn a_newer_versions_rows_survive_an_older_version_saving() {
    let text = "Ctrl+S = select\n\
                Ctrl+Alt+F = open: gallery\n\
                Ctrl+A = window\n";
    let parsed = KeyTable::parse(text);
    let saved = parsed.table.to_text();
    assert!(saved.contains("Ctrl+Alt+F = open: gallery"));
    let again = KeyTable::parse(&saved);
    assert_eq!(again.errors, parsed.errors);
    assert_eq!(again.table, parsed.table);
}

#[test]
fn every_unreadable_line_is_reported_in_line_order() {
    let parsed = KeyTable::parse("bad one\nCtrl+S = select\nbad two\nCtrl+A = window\n");
    let lines: Vec<usize> = parsed.errors.iter().map(|error| error.line).collect();
    assert_eq!(lines, [1, 3]);
    assert_eq!(parsed.table.len(), 2);
}

#[test]
fn delay_rows_work_within_their_bounds_and_say_the_bounds_outside_them() {
    let table = KeyTable::parse("F5=select\nF6=delay:5, quiet\nF7=Delay:600\nF8=delay:0\n");
    assert_eq!(table.table.rows().len(), 3);
    assert_eq!(table.table.rows()[1].mode, Mode::SelectAfterDelay(5));
    assert_eq!(table.table.rows()[1].after, After::Quiet);
    assert!(table.table.rows().iter().all(|row| row.mode.available()));
    assert_eq!(table.errors.len(), 1);
    assert_eq!(table.errors[0].line, 4);
    assert!(table.errors[0].reason.contains("from 1 to 600 seconds"));
    assert!(Mode::parse_available("delay:601").is_err());
    assert!(!Mode::SelectAfterDelay(601).available());
    // The wire form still reads what the table refuses.
    assert_eq!(Mode::parse("delay:0"), Ok(Mode::SelectAfterDelay(0)));
}

#[test]
fn preset_rows_are_read_with_their_name_and_every_aiming_mode_says_so() {
    let table = KeyTable::parse("F5=preset:Blog post, quiet\nF6=PRESET: 720p\n");
    assert!(table.errors.is_empty());
    let modes: Vec<_> = table.table.rows().iter().map(|row| &row.mode).collect();
    assert_eq!(
        modes,
        [
            &Mode::Preset("Blog post".into()),
            &Mode::Preset("720p".into())
        ]
    );
    for (mode, aims) in [
        (Mode::Select, true),
        (Mode::Preset("x".into()), true),
        (Mode::SelectAfterDelay(3), true),
        (Mode::Scroll, true),
        (Mode::Window, false),
        (Mode::LastRegion, false),
        (Mode::Record, false),
    ] {
        assert_eq!(mode.aims(), aims, "{mode:?}");
        assert!(mode.available());
    }
}
