//! File names for the flat folder copy, from a template.
//!
//! Each finished capture is also written to an ordinary folder (`Pictures\Screenshots` for
//! pictures, `Videos\Screen Recordings` for recordings), named by a template the user can edit.
//! `render` fills a template with the fields of one capture and makes the result a name Windows
//! accepts; `unique` adds ` (2)`, ` (3)` and so on when the folder already holds that name.
//!
//! The default template, as the design writes it, is
//! `{yyyy}-{MM}-{dd} {HH}.{mm}.{ss} {program}`. The date and time are passed in already broken
//! into their parts, because this crate has no clock and does no time-zone work. These fields
//! are understood:
//!
//! | Field | Gives |
//! |---|---|
//! | `{yyyy}` | the year, padded to four digits |
//! | `{MM}` | the month, padded to two |
//! | `{dd}` | the day of the month, padded to two |
//! | `{HH}` | the hour, padded to two |
//! | `{mm}` | the minute, padded to two |
//! | `{ss}` | the second, padded to two |
//! | `{date}` | `{yyyy}-{MM}-{dd}` |
//! | `{time}` | `{HH}.{mm}.{ss}` |
//! | `{app}` or `{program}` | the source program's name |
//! | `{title}` | the window title |
//! | `{w}` and `{h}` | the picture's width and height in pixels |
//! | `{n}` | the counter, for a template that wants one |
//!
//! Names are matched as Windows matches them: the case does not matter. A complete name here
//! is only the stem; an extension is added by the caller when it writes the file.
//!
//! Deliberately not here: the folder path, the extension, any date arithmetic (the parts must
//! already be a real date), and the decision of which captures are copied to the folder at all.

/// How many characters a rendered name may have.
///
/// Windows allows 255 UTF-16 units for a whole file name; 120 leaves room for the extension, a
/// ` (n)` counter and a longer folder, and keeps the name readable. The count is of Unicode
/// characters, so a character outside the basic plane (which takes two UTF-16 units) is counted
/// once and is never cut in half.
pub const MAX_LEN: usize = 120;

/// The values a name template is filled from.
///
/// The date and time are separate numbers, already in the user's time zone; no calendar
/// arithmetic and no validation happens here, so month 13 or hour 25 is written as given. The
/// caller builds this from the capture (see `Fields::default` for an empty one).
#[derive(Clone, Debug, Default, Hash, PartialEq, Eq)]
pub struct Fields {
    /// The year, written with at least four digits.
    pub year: u32,
    /// The month, 1 to 12 for a real date, written with two digits.
    pub month: u32,
    /// The day of the month, written with two digits.
    pub day: u32,
    /// The hour, written with two digits.
    pub hour: u32,
    /// The minute, written with two digits.
    pub minute: u32,
    /// The second, written with two digits.
    pub second: u32,
    /// The source program's name, as the window's process is called.
    pub app: String,
    /// The title of the window the capture came from.
    pub title: String,
    /// The picture's width in pixels.
    pub width: u32,
    /// The picture's height in pixels.
    pub height: u32,
    /// A counter for the caller, written by `{n}`.
    pub n: u32,
}

/// Fill a template and make the result a name Windows accepts.
///
/// Every field above is replaced; an unknown `{...}` and a `{` with no closing `}` are left as
/// they are, so a mistyped field shows in the name rather than disappearing. The result then has
/// these Windows rules applied, in this order:
///
/// - each of `< > : " / \ | ? *` and every control character becomes `_`;
/// - trailing spaces and dots are removed, because Windows silently strips them;
/// - a reserved device name (`CON`, `PRN`, `AUX`, `NUL`, `COM0` to `COM9`, `LPT0` to `LPT9`,
///   their superscript forms, with or without an extension after the first dot, in any case)
///   gets `_` after its stem;
/// - the result is cut to `MAX_LEN` characters, never inside a character, and any trailing space
///   or dot the cut exposed is removed too.
///
/// A template that is empty, or that becomes only spaces and dots, gives an empty name; the
/// caller must not write a file with no name.
pub fn render(template: &str, fields: &Fields) -> String {
    let filled = fill(template, fields);
    sanitize(&filled)
}

/// Reject templates with no usable literal or field, before a capture is published.
pub fn valid_template(template: &str) -> bool {
    let sample = Fields {
        app: "Program".into(),
        title: "Window".into(),
        ..Fields::default()
    };
    !render(template, &sample).is_empty() && !template.chars().any(char::is_control)
}

/// A usable final stem even when optional source fields are empty.
pub fn render_or_fallback(template: &str, fields: &Fields) -> String {
    let stem = render(template, fields);
    if stem.is_empty() {
        "mdcap".into()
    } else {
        stem
    }
}

/// Sanitize a literal filename without interpreting template placeholders.
pub fn sanitize(filled: &str) -> String {
    let mut name = String::with_capacity(filled.len());
    for c in filled.chars() {
        if is_forbidden(c) {
            name.push('_');
        } else {
            name.push(c);
        }
    }
    trim_end(&mut name);
    let mut name = avoid_reserved(&name);
    if name.chars().count() > MAX_LEN {
        name = name.chars().take(MAX_LEN).collect();
        trim_end(&mut name);
    }
    avoid_reserved(&name)
}

/// Remove the trailing spaces and dots Windows would remove anyway.
fn trim_end(name: &mut String) {
    let trimmed = name.trim_end_matches([' ', '.']);
    if trimmed.len() != name.len() {
        name.truncate(trimmed.len());
    }
}

/// Add ` (2)`, ` (3)` and so on until the name is not in `exists`.
///
/// The counter goes before the extension, so `shot.png` becomes `shot (2).png` and a name with
/// no extension becomes `shot (2)`. A name that starts with a dot (`.config`) is treated as
/// having no extension, as Windows does, and a dot at the end is not an extension either.
///
/// The comparison folds case the way the file system does: each character is upper-cased when
/// that gives exactly one character, and kept as it is when it would give several (so `ß` stays
/// `ß`, while `σ` and `ς` both fold to `Σ`). The search is bounded by the length of `exists`:
/// with more candidates than names in the folder, one is always free. When there is no collision
/// the name comes back unchanged.
pub fn unique(name: &str, exists: &[&str]) -> String {
    if !contains(exists, name) {
        return String::from(name);
    }
    let (stem, extension) = split_extension(name);
    let last = exists.len().saturating_add(2);
    for n in 2..=last {
        let candidate = format!("{stem} ({n}){extension}");
        if !contains(exists, &candidate) {
            return candidate;
        }
    }
    String::from(name)
}

/// Split a name at its extension, treating a leading or trailing dot as part of the stem.
fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(index) if index > 0 && index + 1 < name.len() => (&name[..index], &name[index..]),
        _ => (name, ""),
    }
}

/// Whether the list holds `name`, folding case as the file system does.
fn contains(names: &[&str], name: &str) -> bool {
    names.iter().any(|other| same_name(other, name))
}

/// Whether two names are the same to the file system, by simple per-character upper-casing.
fn same_name(a: &str, b: &str) -> bool {
    a.chars().map(fold_char).eq(b.chars().map(fold_char))
}

/// Upper-case one character if that gives exactly one character, otherwise keep it.
///
/// This is the comparison Windows makes for ordinary names: `ο`/`σ`/`ς` all match `Ο`, while
/// `ß` does not become `SS` and so does not match an `ss` in another name.
fn fold_char(c: char) -> char {
    let mut upper = c.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(single), None) => single,
        _ => c,
    }
}

/// Whether Windows forbids this character in a file name.
fn is_forbidden(c: char) -> bool {
    c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
}

/// Replace every field of the template, leaving unknown fields as written.
fn fill(template: &str, fields: &Fields) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            out.push_str(&rest[open..]);
            return out;
        };
        let field = &after[..close];
        match field_value(field, fields) {
            Some(value) => out.push_str(&value),
            None => {
                out.push('{');
                out.push_str(field);
                out.push('}');
            }
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

/// What one field stands for, or `None` for a field this version does not know.
fn field_value(field: &str, fields: &Fields) -> Option<String> {
    let value = match field {
        "yyyy" => format!("{:04}", fields.year),
        "MM" => format!("{:02}", fields.month),
        "dd" => format!("{:02}", fields.day),
        "HH" => format!("{:02}", fields.hour),
        "mm" => format!("{:02}", fields.minute),
        "ss" => format!("{:02}", fields.second),
        "date" => format!("{:04}-{:02}-{:02}", fields.year, fields.month, fields.day),
        "time" => format!(
            "{:02}.{:02}.{:02}",
            fields.hour, fields.minute, fields.second
        ),
        "app" | "program" => fields.app.clone(),
        "title" => fields.title.clone(),
        "w" => fields.width.to_string(),
        "h" => fields.height.to_string(),
        "n" => fields.n.to_string(),
        _ => return None,
    };
    Some(value)
}

/// Put `_` after the stem of a name Windows reserves as a device.
///
/// Only the part before the first dot is the stem, and trailing spaces are ignored, because
/// `CON`, `con.txt` and `CON ` all name the console device. A longer name such as `CONSOLE` is
/// fine and is left alone.
fn avoid_reserved(name: &str) -> String {
    let stem_end = name.find('.').unwrap_or(name.len());
    let stem = &name[..stem_end];
    if !is_reserved(stem) {
        return String::from(name);
    }
    let mut out = String::with_capacity(name.len() + 1);
    out.push_str(stem);
    out.push('_');
    out.push_str(&name[stem_end..]);
    out
}

/// Whether a file-name stem (without its extension) is a reserved device name.
fn is_reserved(stem: &str) -> bool {
    let stem = stem.trim_end_matches(' ');
    let folded: String = stem.chars().map(fold_char).collect();
    if matches!(folded.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    let Some(number) = folded
        .strip_prefix("COM")
        .or_else(|| folded.strip_prefix("LPT"))
    else {
        return false;
    };
    matches!(
        number,
        "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
    )
}

#[cfg(test)]
mod tests {
    use super::{Fields, MAX_LEN, render, render_or_fallback, sanitize, unique};

    fn fields() -> Fields {
        Fields {
            year: 2026,
            month: 12,
            day: 4,
            hour: 14,
            minute: 2,
            second: 13,
            app: String::from("firefox"),
            title: String::from("Pull requests"),
            width: 812,
            height: 460,
            n: 3,
        }
    }

    #[test]
    fn final_names_survive_empty_fields_and_truncation_to_a_device_name() {
        let mut long = "CON".to_owned();
        long.push_str(&" ".repeat(MAX_LEN));
        long.push('x');
        assert_eq!(sanitize(&long), "CON_");
        assert_eq!(render_or_fallback("{title}", &Fields::default()), "mdcap");
    }

    #[test]
    fn the_designs_default_template_is_filled() {
        assert_eq!(
            render("{yyyy}-{MM}-{dd} {HH}.{mm}.{ss} {program}", &fields()),
            "2026-12-04 14.02.13 firefox"
        );
    }

    #[test]
    fn every_field_is_understood() {
        let fields = fields();
        assert_eq!(
            render("{date} {time} {app} {program} {title} {w}x{h} {n}", &fields),
            "2026-12-04 14.02.13 firefox firefox Pull requests 812x460 3"
        );
    }

    #[test]
    fn numbers_are_padded_but_not_validated() {
        let fields = Fields {
            year: 7,
            month: 0,
            day: 99,
            hour: 25,
            minute: 1,
            second: 2,
            ..Fields::default()
        };
        assert_eq!(
            render("{yyyy}-{MM}-{dd} {HH}.{mm}.{ss}", &fields),
            "0007-00-99 25.01.02"
        );
    }

    #[test]
    fn an_unknown_field_is_left_as_written() {
        assert_eq!(
            render("{camera} {app} {unclosed", &fields()),
            "{camera} firefox {unclosed"
        );
        assert_eq!(render("{}", &fields()), "{}");
    }

    #[test]
    fn text_without_fields_is_kept() {
        assert_eq!(render("shot", &fields()), "shot");
        assert_eq!(render("", &fields()), "");
    }

    #[test]
    fn every_character_windows_forbids_becomes_an_underscore() {
        assert_eq!(
            render(r#"a<b>c:d"e/f\g|h?i*j"#, &fields()),
            "a_b_c_d_e_f_g_h_i_j"
        );
        assert_eq!(
            render("a\u{0}b\u{1}c\u{1f}d\u{7f}e", &fields()),
            "a_b_c_d_e"
        );
    }

    #[test]
    fn a_percent_sign_and_other_plain_characters_are_kept() {
        assert_eq!(render("100% #1 (a)+b,c;d", &fields()), "100% #1 (a)+b,c;d");
    }

    #[test]
    fn a_title_with_unicode_is_kept() {
        let mut fields = fields();
        fields.title = String::from("Çalışma — 日本語");
        assert_eq!(render("{title}", &fields), "Çalışma — 日本語");
    }

    #[test]
    fn trailing_dots_and_spaces_are_removed() {
        assert_eq!(render("shot.  ", &fields()), "shot");
        assert_eq!(render("shot... ", &fields()), "shot");
        assert_eq!(render(". ", &fields()), "");
        assert_eq!(render(" a . b . ", &fields()), " a . b");
    }

    #[test]
    fn reserved_device_names_get_an_underscore() {
        let cases = [
            ("CON", "CON_"),
            ("con", "con_"),
            ("NUL", "NUL_"),
            ("aux", "aux_"),
            ("PRN", "PRN_"),
            ("CON.txt", "CON_.txt"),
            ("con .txt", "con _.txt"),
            ("NUL .txt", "NUL _.txt"),
            ("con.tar.gz", "con_.tar.gz"),
            ("COM0", "COM0_"),
            ("COM1", "COM1_"),
            ("com9.png", "com9_.png"),
            ("LPT0", "LPT0_"),
            ("LPT1", "LPT1_"),
            ("LPT9.tar.gz", "LPT9_.tar.gz"),
            ("COM¹", "COM¹_"),
            ("com².txt", "com²_.txt"),
            ("LPT³", "LPT³_"),
        ];
        for (template, expected) in cases {
            assert_eq!(render(template, &fields()), expected, "{template:?}");
        }
    }

    #[test]
    fn names_that_only_start_like_a_device_are_left_alone() {
        for name in [
            "CONSOLE",
            "console.txt",
            "COM",
            "COM10",
            "LPT",
            "LPT10",
            "MYCON",
            "NULl",
            "COM⁴",
        ] {
            assert_eq!(render(name, &fields()), name, "{name:?}");
        }
    }

    #[test]
    fn the_cap_is_applied_after_the_reserved_name_step() {
        let template = format!("NUL.{}", "a".repeat(MAX_LEN));
        let name = render(&template, &fields());
        assert_eq!(name.chars().count(), MAX_LEN);
        assert!(name.starts_with("NUL_."));
    }

    #[test]
    fn a_long_name_is_cut_to_the_limit() {
        let template = "a".repeat(MAX_LEN + 50);
        let name = render(&template, &fields());
        assert_eq!(name.chars().count(), MAX_LEN);
        assert_eq!(name, "a".repeat(MAX_LEN));
    }

    #[test]
    fn cutting_never_splits_a_character() {
        let template = "😀".repeat(MAX_LEN + 10);
        let name = render(&template, &fields());
        assert_eq!(name.chars().count(), MAX_LEN);
        assert!(name.chars().all(|c| c == '😀'));
        assert_eq!(name.len(), MAX_LEN * 4);

        let template = format!("{}😀", "a".repeat(MAX_LEN - 1));
        let name = render(&template, &fields());
        assert_eq!(name.chars().count(), MAX_LEN);
        assert!(name.ends_with('😀'));
    }

    #[test]
    fn a_cut_that_lands_on_a_trailing_dot_or_space_removes_it() {
        let template = format!("{}. b", "a".repeat(MAX_LEN - 1));
        let name = render(&template, &fields());
        assert_eq!(name.chars().count(), MAX_LEN - 1);
        assert!(name.ends_with('a'));
    }

    #[test]
    fn unique_leaves_a_free_name_alone() {
        assert_eq!(unique("shot", &[]), "shot");
        assert_eq!(unique("shot", &["other", "SHOT"]), "shot (2)");
    }

    #[test]
    fn unique_adds_the_first_free_counter() {
        assert_eq!(unique("shot", &["shot"]), "shot (2)");
        assert_eq!(unique("shot", &["shot", "shot (2)"]), "shot (3)");
        assert_eq!(
            unique("shot", &["shot", "shot (2)", "shot (3)"]),
            "shot (4)"
        );
    }

    #[test]
    fn unique_ignores_case_like_the_folder_does() {
        assert_eq!(unique("Shot", &["shot"]), "Shot (2)");
        assert_eq!(unique("Shot", &["shot", "SHOT (2)"]), "Shot (3)");
        assert_eq!(unique("ÉTÉ", &["été"]), "ÉTÉ (2)");
        assert_eq!(unique("ΟΔΟΣ", &["οδοσ"]), "ΟΔΟΣ (2)");
        assert_eq!(unique("ΟΔΟΣ", &["οδος"]), "ΟΔΟΣ (2)");
        assert_eq!(unique("straße", &["STRASSE"]), "straße");
        assert_eq!(unique("ß", &["ß"]), "ß (2)");
    }

    #[test]
    fn unique_puts_the_counter_before_the_extension() {
        assert_eq!(unique("shot.png", &["shot.png"]), "shot (2).png");
        assert_eq!(unique("shot.tar.gz", &["shot.tar.gz"]), "shot.tar (2).gz");
        assert_eq!(unique(".config", &[".config"]), ".config (2)");
        assert_eq!(unique("shot", &["shot"]), "shot (2)");
    }

    #[test]
    fn unique_finds_a_free_name_even_when_many_are_taken() {
        let taken: Vec<String> = std::iter::once(String::from("shot"))
            .chain((2..100).map(|n| format!("shot ({n})")))
            .collect();
        let taken: Vec<&str> = taken.iter().map(|name| name.as_str()).collect();
        assert_eq!(unique("shot", &taken), "shot (100)");
    }

    #[test]
    fn unique_with_an_empty_name_still_works() {
        assert_eq!(unique("", &[""]), " (2)");
        assert_eq!(unique("", &[]), "");
    }
}

#[cfg(test)]
mod literal_review_tests {
    #[test]
    fn literal_braces_are_not_a_template() {
        assert_eq!(super::sanitize("Demo {date}"), "Demo {date}");
    }
}
