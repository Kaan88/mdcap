//! What a screen reader is told of the recording bar: its controls, whether it is paused or
//! something is wrong, and the question before a discard. Not the time, which changes all the
//! while.

use mdcap_model::recording::{Phase, Reason, Status};

use super::{Action, hdr_stop_message, sound_warning_label};

/// The name the bar's window is made with.
pub(super) const BAR: &str = "mdcap recording controls";

/// The bar's name. `confirm` is the question about discarding, `pause` the button beside Stop.
pub(super) fn words(status: &Status, confirm: bool, pause: Option<Action>) -> String {
    if confirm {
        return format!("{BAR}: Discard recording? Discard, Keep recording");
    }
    let controls = match pause {
        Some(Action::Pause) => "Pause, Stop, Discard",
        Some(Action::Resume) => "Resume, Stop, Discard",
        _ => "Stop, Discard",
    };
    let paused = match (&status.phase, &status.reason) {
        (Phase::Paused, Some(Reason::TargetMinimized)) => "Paused, the window is hidden",
        (Phase::Paused, _) => "Paused",
        _ => "",
    };
    let mut words = format!("{BAR}: {controls}");
    for state in [
        paused,
        hdr_stop_message(status).unwrap_or_default(),
        sound_warning_label(status).trim(),
        status.video_warning.as_deref().unwrap_or_default(),
    ] {
        if !state.is_empty() {
            words.push_str(". ");
            words.push_str(&mdcap_draw::spoken::sentences(state));
        }
    }
    words
}

/// Whether a new name is spoken. The first ones, while the recording starts, are not: the picker
/// has said that it starts, and the speech would be in a recording with sound.
pub(super) fn aloud(before: &str, words: &str) -> bool {
    let quiet = |name: &str| {
        name.strip_prefix(BAR)
            .is_some_and(|rest| matches!(rest, "" | ": Stop, Discard"))
    };
    !quiet(before) || !words.ends_with(", Discard")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status() -> Status {
        mdcap_model::recording::Recorder::new(mdcap_model::recording::SessionToken(3))
            .status()
            .clone()
    }

    #[test]
    fn the_bar_says_its_controls_and_what_is_the_matter() {
        let mut status = status();
        status.phase = Phase::Running;
        let running = words(&status, false, Some(Action::Pause));
        assert_eq!(running, "mdcap recording controls: Pause, Stop, Discard");
        // Nothing new while it runs.
        status.elapsed_100ns = 90_000_000;
        assert_eq!(words(&status, false, Some(Action::Pause)), running);
        status.phase = Phase::Paused;
        assert_eq!(
            words(&status, false, Some(Action::Resume)),
            "mdcap recording controls: Resume, Stop, Discard. Paused"
        );
        status.reason = Some(Reason::TargetMinimized);
        status.sound_warning = Some("the endpoint is gone".into());
        status.video_warning = Some("HEVC unavailable \u{b7} H.264 SDR".into());
        assert_eq!(
            words(&status, false, None),
            "mdcap recording controls: Stop, Discard. Paused, the window is hidden. \
             Sound warning. HEVC unavailable. H.264 SDR"
        );
        assert_eq!(
            words(&status, true, None),
            "mdcap recording controls: Discard recording? Discard, Keep recording"
        );
    }

    #[test]
    fn only_the_start_is_not_spoken() {
        let running = "mdcap recording controls: Pause, Stop, Discard";
        let paused = "mdcap recording controls: Resume, Stop, Discard. Paused";
        let question = "mdcap recording controls: Discard recording? Discard, Keep recording";
        assert!(!aloud(BAR, "mdcap recording controls: Stop, Discard"));
        assert!(!aloud("mdcap recording controls: Stop, Discard", running));
        assert!(aloud(running, paused) && aloud(paused, running));
        assert!(aloud(running, question) && aloud(question, running));
        // Something is wrong from the first moment on.
        assert!(aloud(BAR, &format!("{running}. Sound warning")));
    }
}
