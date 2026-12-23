//! What Settings says about the library cleanup before and after the user decides on it: the
//! state in one line, what it would delete now, and the question asked before it is turned on.
//!
//! Turning it on is three steps, whatever the page looks like: [`prepare`] counts and words the
//! question for the limits chosen, on a worker; the user answers [`Question::asked`]; a yes is
//! saved with [`decide`] and [`DECISION`], which write exactly [`Question::limits`]. Limits that
//! delete more than the ones in force ([`deletes_more`]) are asked about the same way. The page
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
    pub text: String,
}

impl Question {
    /// As the window asks it: the first line is the question, the rest what a yes means.
    pub fn asked(&self) -> super::dialog::Question {
        let (title, text) = self.text.split_once("\n\n").unwrap_or((&self.text, ""));
        super::dialog::Question {
            title: title.into(),
            text: text.into(),
            yes: "Use these limits",
            no: "Cancel",
            deletes: true,
        }
    }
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
    }
}

/// The user's decision with exactly the limits it was made for, whatever the settings hold for
/// them: on by a yes to the question that named them, or off.
pub(super) fn decide(settings: &mut Settings, limits: Limits, on: bool) {
    settings.library_cleanup = on;
    settings.retention = limits;
}

/// Whether some of these limits delete what the ones in force would have kept. 0 is no limit.
pub(super) fn deletes_more(now: Limits, then: Limits) -> bool {
    let tighter = |now: u64, then: u64| then != 0 && (now == 0 || then < now);
    tighter(now.max_age_days.into(), then.max_age_days.into())
        || tighter(now.max_bytes, then.max_bytes)
        || tighter(now.unused_age_days.into(), then.unused_age_days.into())
}

/// Why the question cannot be asked: there is no file to save the answer in.
pub(super) fn refusal(why: &str) -> String {
    format!("Cleaning can't be changed now: {why}.")
}

/// The free space under which the size limit also deletes, as the page writes sizes.
fn low_disk() -> String {
    format!("{:.1} GB", START_FREE_BYTES as f64 / GB as f64)
}

/// The help under the size limit.
pub(super) fn size_help() -> String {
    format!(
        "The oldest go first. With a limit they also go while the disk has less than {} free.",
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
        "Clean the library with these limits?\n\n{what}{now}\n\nStarred captures, the five newest and captures \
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
        // The window asks all of it.
        let made = Question {
            limits: LIMITS,
            text: text.clone(),
        };
        let asked = made.asked();
        assert_eq!(format!("{}\n\n{}", asked.title, asked.text), text);
        assert!(asked.title.ends_with('?'));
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
    }

    #[test]
    fn a_question_is_made_for_the_limits_it_names_and_a_yes_writes_those() {
        let root = std::env::temp_dir().join(format!("mdcap-question-{}", std::process::id()));
        // No library there: nothing to count, and none is made. A day is the least age.
        let question = prepare(&root, Limits::new(30, 5 * GB, 0, 1));
        assert!(!root.exists());
        assert_eq!(question.limits, Limits::new(30, 5 * GB, 0, DAY_MS));
        assert!(question.text.contains("30 days") && question.text.contains("5 GB"));
        let mut settings = Settings::default();
        decide(&mut settings, question.limits, true);
        assert!(settings.library_cleanup);
        assert_eq!(settings.retention, question.limits);
    }

    #[test]
    fn a_limit_that_is_new_or_smaller_deletes_more_and_none_or_a_larger_one_does_not() {
        for more in [
            Limits::new(30, 20 * GB, 1, DAY_MS),
            Limits::new(90, 10 * GB, 1, DAY_MS),
            // One is looser, but the other is not.
            Limits::new(0, 10 * GB, 1, DAY_MS),
        ] {
            assert!(deletes_more(LIMITS, more), "{more:?}");
        }
        for less in [
            LIMITS,
            Limits::new(365, 20 * GB, 7, DAY_MS),
            Limits::new(0, 50 * GB, 0, DAY_MS),
        ] {
            assert!(!deletes_more(LIMITS, less), "{less:?}");
        }
        let none = Limits::new(0, 0, 0, DAY_MS);
        assert!(deletes_more(none, Limits::new(0, 0, 1, DAY_MS)));
        assert!(!deletes_more(LIMITS, none));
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
