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

/// Whether a new name is spoken. Speech would be in a recording with sound (`sound`), so then
/// only a paused one speaks. That a recording simply runs, or starts, is not said at all: the
/// picker has said that it starts, and after a pause the user has just asked for it. The name
/// is there for a reader that looks.
pub(super) fn aloud(words: &str, status: &Status, sound: bool) -> bool {
    let heard = sound && status.phase != Phase::Paused;
    !heard && !words.ends_with(", Discard")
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
    fn nothing_is_spoken_into_a_recording_with_sound() {
        let mut status = status();
        let paused = "mdcap recording controls: Resume, Stop, Discard. Paused";
        let running = "mdcap recording controls: Pause, Stop, Discard";
        let question = "mdcap recording controls: Discard recording? Discard, Keep recording";
        let wrong = "mdcap recording controls: Pause, Stop, Discard. Sound warning";
        let starting = "mdcap recording controls: Stop, Discard";
        for phase in [Phase::Starting, Phase::Running] {
            status.phase = phase;
            for words in [starting, running, question, wrong] {
                assert!(!aloud(words, &status, true), "{words}");
            }
            // Without sound what is new is said, but not that it runs.
            assert!(!aloud(starting, &status, false) && !aloud(running, &status, false));
            assert!(aloud(question, &status, false) && aloud(wrong, &status, false));
        }
        // Nothing is recorded in a pause.
        status.phase = Phase::Paused;
        for sound in [false, true] {
            assert!(aloud(paused, &status, sound) && aloud(question, &status, sound));
        }
    }
}
