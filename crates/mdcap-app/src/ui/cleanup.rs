//! What Settings says about the library cleanup before and after the user decides on it: the
//! state in one line, what it would delete now, and the question asked before it is turned on.
//! Words only; the page owns the rows, and `mdcap_library::retention` the rule.

use mdcap_library::retention::Preview;
use mdcap_model::retention::Limits;
use mdcap_settings::Cleanup as Decision;

const GB: u64 = 1_000_000_000;

/// The size limit as the page's text field shows it: whole gigabytes, or the exact fraction a
/// file edited by hand holds. A small limit must not read as 0, which means none.
pub(super) fn size_limit(bytes: u64) -> String {
    if bytes.is_multiple_of(GB) {
        return (bytes / GB).to_string();
    }
    let fraction = format!("{:09}", bytes % GB);
    format!("{}.{}", bytes / GB, fraction.trim_end_matches('0'))
}

fn days(count: u32) -> String {
    format!("{count} day{}", if count == 1 { "" } else { "s" })
}

fn captures(preview: Preview) -> String {
    let what = if preview.captures == 1 {
        "1 capture".to_owned()
    } else {
        format!("{} captures", preview.captures)
    };
    format!("{what} ({:.2} GB)", preview.bytes as f64 / GB as f64)
}

/// Each limit that is set, as something cleanup deletes.
fn rules(limits: Limits) -> Vec<String> {
    let mut rules = Vec::new();
    if limits.max_age_days != 0 {
        rules.push(format!("captures older than {}", days(limits.max_age_days)));
    }
    if limits.max_bytes != 0 {
        rules.push(format!(
            "the oldest captures while the library is larger than {} GB",
            size_limit(limits.max_bytes)
        ));
    }
    if limits.unused_age_days != 0 {
        rules.push(format!(
            "screenshots you cancelled, after {}",
            days(limits.unused_age_days)
        ));
    }
    rules
}

/// What turning cleanup on would do now, for the row under the limits while it is not on.
pub(super) fn forecast(limits: Limits, preview: Option<&Result<Preview, String>>) -> String {
    if rules(limits).is_empty() {
        return "Cleanup is not on, and with no limit set it would delete nothing.".into();
    }
    let effect = match preview {
        None => "Counting what these limits would delete\u{2026}".to_owned(),
        Some(Err(why)) => format!("What these limits would delete now can't be counted: {why}"),
        Some(Ok(preview)) if preview.captures == 0 => {
            "With these limits nothing would be deleted now".to_owned()
        }
        Some(Ok(preview)) => format!(
            "With these limits {} would be deleted now, for good",
            captures(*preview)
        ),
    };
    format!("Cleanup is not on: nothing is deleted. {effect}.").replace("\u{2026}.", "\u{2026}")
}

/// The question asked before cleanup is turned on. It names the saved limits, what they mean
/// for this library now, and that nothing brings a capture back.
pub(super) fn question(limits: Limits, preview: &Result<Preview, String>) -> String {
    let rules = rules(limits);
    let (what, now) = if rules.is_empty() {
        (
            "No limit is set, so nothing is deleted until you set one.".to_owned(),
            String::new(),
        )
    } else {
        let now = match preview {
            Ok(preview) if preview.captures == 0 => "Nothing is over these limits now.".into(),
            Ok(preview) => format!("Now that is {}.", captures(*preview)),
            Err(why) => format!("How many that is now can't be counted: {why}."),
        };
        (
            format!(
                "mdcap then deletes these for good, by itself, while it is idle:\n\n    {}",
                rules.join("\n    ")
            ),
            format!("\n\n{now}"),
        )
    };
    format!(
        "Turn on cleanup?\n\n{what}{now}\n\nStarred captures, the five newest and captures \
         less than a day old always stay. Copies in other folders are not touched. A deleted \
         capture can't be brought back."
    )
}

/// Why cleanup that is turned on is held back by the settings file itself.
pub(super) fn held_back(decision: &Decision) -> Option<String> {
    match decision {
        Decision::Doubt(why) => Some(format!("Cleanup paused: the settings need repair: {why}")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_model::retention::DAY_MS;

    const LIMITS: Limits = Limits::new(90, 20 * GB, 1, DAY_MS);
    const SOME: Preview = Preview {
        captures: 12,
        bytes: 1_300_000_000,
        still_over: false,
    };

    #[test]
    fn a_size_limit_reads_as_it_is() {
        for (bytes, text) in [
            (0, "0"),
            (20 * GB, "20"),
            (GB / 2, "0.5"),
            (12, "0.000000012"),
            (GB + 50_000_000, "1.05"),
        ] {
            assert_eq!(size_limit(bytes), text);
        }
    }

    #[test]
    fn the_question_names_every_limit_the_count_and_that_it_is_final() {
        let text = question(LIMITS, &Ok(SOME));
        for part in [
            "older than 90 days",
            "larger than 20 GB",
            "after 1 day",
            "12 captures (1.30 GB)",
            "can't be brought back",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        let one = Preview {
            captures: 1,
            ..SOME
        };
        assert!(question(LIMITS, &Ok(one)).contains("1 capture (1.30 GB)"));
        // A limit that is not set is not named, and an unknown count is said.
        let age = Limits::new(30, 0, 0, DAY_MS);
        let text = question(age, &Err("the journal is damaged".into()));
        assert!(text.contains("older than 30 days") && text.contains("the journal is damaged"));
        assert!(!text.contains("larger than") && !text.contains("cancelled"));
        let none = question(Limits::new(0, 0, 0, DAY_MS), &Ok(Preview::default()));
        assert!(none.contains("No limit is set"));
    }

    #[test]
    fn the_forecast_says_nothing_is_deleted_yet_and_what_would_be() {
        for preview in [
            None,
            Some(Ok(SOME)),
            Some(Ok(Preview::default())),
            Some(Err("the journal is damaged".to_owned())),
        ] {
            let text = forecast(LIMITS, preview.as_ref());
            assert!(text.starts_with("Cleanup is not on"), "{text}");
            assert!(!text.contains("\u{2026}."), "{text}");
        }
        assert!(forecast(LIMITS, Some(&Ok(SOME))).contains("12 captures (1.30 GB)"));
        assert!(forecast(Limits::new(0, 0, 0, DAY_MS), None).contains("it would delete nothing"));
    }

    #[test]
    fn only_a_decision_in_doubt_is_held_back() {
        assert!(held_back(&Decision::Doubt("x is set twice".into())).is_some());
        for other in [
            Decision::On(LIMITS),
            Decision::Off,
            Decision::Undecided("no".into()),
        ] {
            assert_eq!(held_back(&other), None);
        }
    }
}
