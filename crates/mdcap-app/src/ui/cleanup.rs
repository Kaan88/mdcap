//! What Settings says about the library cleanup before and after the user decides on it: the
//! state in one line, what it would delete now, and the question asked before it is turned on.
//!
//! Turning it on is three steps, whatever the page looks like: [`prepare`] counts and words the
//! question for the limits chosen, on a worker; the user answers [`Question::text`]; a yes is
//! saved with [`turn_on`] and [`DECISION`], which write exactly [`Question::limits`]. The page
//! owns the rows, and `mdcap_library::retention` the rule.

use std::path::Path;

use mdcap_library::{
    START_FREE_BYTES,
    retention::{self, Preview},
};
use mdcap_model::{retention::Limits, settings::Settings};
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

/// What the page says while the question is being counted.
pub(super) const COUNTING: &str = "Counting what these limits would delete\u{2026}";

/// The fields a yes writes: the decision, and the limits it was given for.
pub(super) const DECISION: &[&str] = &[
    "library_cleanup",
    "retention_days",
    "retention_bytes",
    "retention_unused_days",
    "retention_min_age_ms",
];

/// The question before cleanup is turned on, and what it was made from.
pub(super) struct Question {
    /// The limits it names: a yes is a yes to these and to no others.
    pub limits: Limits,
    pub preview: Result<Preview, String>,
    pub text: String,
}

/// Count what these limits would delete now. Reads the library, so not on the window's thread.
pub(super) fn count(root: &Path, limits: Limits) -> Result<Preview, String> {
    retention::preview(root, limits.at_least_a_day()).map_err(|error| error.to_string())
}

/// The question for the limits the user chose, with the count. Reads the library, so not on
/// the window's thread.
pub(super) fn prepare(root: &Path, limits: Limits) -> Question {
    let limits = limits.at_least_a_day();
    let preview = count(root, limits);
    Question {
        limits,
        text: question(limits, &preview),
        preview,
    }
}

/// The user's yes: the decision with exactly the limits the question named, whatever the
/// settings hold for them.
pub(super) fn turn_on(settings: &mut Settings, limits: Limits) {
    settings.library_cleanup = true;
    settings.retention = limits;
}

/// Why the question cannot be asked: what the page shows is not what the file says.
pub(super) fn refusal(why: &str) -> String {
    format!(
        "Cleanup can't be turned on yet: {why}. Enter the limits again, or repair the settings \
         file."
    )
}

/// The free space under which the size limit also deletes, as the page writes sizes.
fn low_disk() -> String {
    format!("{:.1} GB", START_FREE_BYTES as f64 / GB as f64)
}

/// The help under the size limit.
pub(super) fn size_help() -> String {
    format!(
        "0 sets no size limit. The oldest captures go first. With a limit set they also go \
         while the disk has less than {} free.",
        low_disk()
    )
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
    let low = match preview.low_disk {
        0 => String::new(),
        all if all == preview.captures => ", because the disk is low".to_owned(),
        some => format!(", {some} of them because the disk is low"),
    };
    format!("{what} ({:.2} GB){low}", preview.bytes as f64 / GB as f64)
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
        rules.push(format!(
            "the oldest captures, even in a smaller library, while the disk has less than {} \
             free",
            low_disk()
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
/// `limits` are the ones a question may name, or why there are none.
pub(super) fn forecast(
    limits: Result<Limits, &str>,
    preview: Option<&Result<Preview, String>>,
) -> String {
    let limits = match limits {
        Ok(limits) => limits,
        Err(why) => {
            return format!(
                "Cleanup is not on: nothing is deleted. It can't be turned on yet: {why}."
            );
        }
    };
    if rules(limits).is_empty() {
        return "Cleanup is not on, and with no limit set it would delete nothing.".into();
    }
    let effect = match preview {
        None => COUNTING.to_owned(),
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

/// The question asked before cleanup is turned on. It names the limits, all that they delete,
/// what they mean for this library now, and that nothing brings a capture back.
fn question(limits: Limits, preview: &Result<Preview, String>) -> String {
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
        low_disk: 0,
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
        assert!(!text.contains("disk"), "{text}");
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
            let text = forecast(Ok(LIMITS), preview.as_ref());
            assert!(text.starts_with("Cleanup is not on"), "{text}");
            assert!(!text.contains("\u{2026}."), "{text}");
        }
        assert!(forecast(Ok(LIMITS), Some(&Ok(SOME))).contains("12 captures (1.30 GB)"));
        assert!(
            forecast(Ok(Limits::new(0, 0, 0, DAY_MS)), None).contains("it would delete nothing")
        );
        // Without limits to name there is nothing to count either, whatever was counted.
        let text = forecast(Err("retention_days is damaged"), Some(&Ok(SOME)));
        assert!(text.starts_with("Cleanup is not on") && text.contains("retention_days"));
        assert!(!text.contains("12 captures"), "{text}");
    }

    /// A size limit also deletes below that size, for low disk space. A yes that was not told
    /// so is no yes to it.
    #[test]
    fn low_disk_deletion_is_named_wherever_a_size_limit_is_set() {
        assert_eq!(low_disk(), "1.6 GB");
        for limits in [LIMITS, Limits::new(0, 1, 0, DAY_MS)] {
            for preview in [Ok(SOME), Ok(Preview::default()), Err("damaged".to_owned())] {
                let text = question(limits, &preview);
                assert!(
                    text.contains("even in a smaller library")
                        && text.contains("less than 1.6 GB free"),
                    "{text}"
                );
            }
        }
        assert!(size_help().contains("less than 1.6 GB free"));
        let low = |low_disk| Ok(Preview { low_disk, ..SOME });
        assert!(question(LIMITS, &low(3)).contains("(1.30 GB), 3 of them because the disk is low"));
        assert!(question(LIMITS, &low(12)).contains("(1.30 GB), because the disk is low"));
        assert!(forecast(Ok(LIMITS), Some(&low(3))).contains("3 of them because"));
    }

    #[test]
    fn a_question_is_made_for_the_limits_it_names_and_a_yes_writes_those() {
        let root = std::env::temp_dir().join(format!("mdcap-question-{}", std::process::id()));
        // No library there: nothing to count, and none is made. A day is the least age.
        let question = prepare(&root, Limits::new(30, 5 * GB, 0, 1));
        assert!(!root.exists());
        assert_eq!(question.limits, Limits::new(30, 5 * GB, 0, DAY_MS));
        assert_eq!(question.preview, Ok(Preview::default()));
        assert!(question.text.contains("30 days") && question.text.contains("5 GB"));
        let mut settings = Settings::default();
        turn_on(&mut settings, question.limits);
        assert!(settings.library_cleanup);
        assert_eq!(settings.retention, question.limits);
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
