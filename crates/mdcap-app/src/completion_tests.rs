use super::*;
use std::cell::RefCell;

#[test]
#[ignore = "child of the R19c live deferred editor evidence test"]
fn live_batch_editor_child() {
    let root = PathBuf::from(std::env::var_os("MDCAP_EDITOR_LIBRARY").unwrap());
    let app = PathBuf::from(std::env::var_os("MDCAP_EDITOR_APP").unwrap());
    let marker = PathBuf::from(std::env::var_os("MDCAP_EDITOR_MARKER").unwrap());
    let instance = std::env::var("MDCAP_EDITOR_INSTANCE").unwrap();
    let id = CaptureId::parse(&std::env::var("MDCAP_EDITOR_ID").unwrap()).unwrap();
    let launched = editor_with(&root, id, Some(&instance), &app, || {
        std::fs::write(
            marker.with_extension("waiting"),
            "resident registered the deferred editor",
        )
        .unwrap();
    })
    .unwrap();
    std::fs::write(
        marker.with_extension("result"),
        launched.map_or_else(|| "suppressed".into(), |pid| pid.to_string()),
    )
    .unwrap();
}

fn words(line: &[&str]) -> Vec<OsString> {
    line.iter().map(OsString::from).collect()
}

#[test]
fn instance_requires_one_valid_value() {
    for args in [
        words(&["--library", "lib", "--retry", "--instance"]),
        words(&["--library", "lib", "--retry", "--instance", ""]),
        words(&[
            "--library",
            "lib",
            "--retry",
            "--instance",
            "one",
            "--instance",
            "two",
        ]),
    ] {
        assert!(parse(args).is_err());
    }
}

#[test]
fn only_an_explicit_busy_answer_defers_the_editor() {
    for answer in [None, Some(0), Some(1), Some(99)] {
        assert!(!editor_is_busy(answer));
    }
    assert!(editor_is_busy(Some(2)));
    for answer in [None, Some(0)] {
        assert_eq!(
            wait_for_editor(|| answer, || panic!("legacy tray must not wait")).unwrap(),
            Some(false)
        );
    }
    assert_eq!(
        wait_for_editor(|| Some(2), || Ok(Some(false))).unwrap(),
        None
    );
    assert_eq!(
        wait_for_editor(|| Some(2), || Ok(None)).unwrap(),
        Some(true)
    );
}
#[test]
fn newer_finished_recording_supersedes_only_an_older_editor() {
    use mdcap_model::journal::{Capture, CaptureKind, Finished};
    let old = CaptureId::new(1, 0);
    let new = CaptureId::new(2, 0);
    let mut capture = Capture::new(new, 2, CaptureKind::Recording);
    assert!(!newer_finished_recording(&[capture.clone()], old));
    capture.finished = Some(Finished::new(100, 200));
    assert!(newer_finished_recording(&[capture.clone()], old));
    assert!(!newer_finished_recording(&[capture], new));
}

#[test]
fn the_command_line_names_one_recording_a_frame_or_a_retry() {
    let id = CaptureId::new(1733311333000, 7);
    let one = parse(words(&["--library", r"C:\lib", "--id", &id.to_text()])).unwrap();
    assert!(matches!(one.job, Job::One(found) if found == id));
    assert_eq!(one.root, PathBuf::from(r"C:\lib"));
    assert_eq!(one.instance, None);

    let frame = parse(words(&[
        "--library",
        "lib",
        "--thumbnail",
        "--instance",
        "r20",
        "--id",
        &id.to_text(),
    ]))
    .unwrap();
    assert!(matches!(frame.job, Job::Frame(found) if found == id));
    assert_eq!(frame.instance.as_deref(), Some("r20"));

    let retry = parse(words(&["--library", "lib", "--retry"])).unwrap();
    assert!(matches!(retry.job, Job::Retry));

    // A recovered clip is completed without opening the editor.
    let quiet = parse(words(&[
        "--library",
        "lib",
        "--no-editor",
        "--id",
        &id.to_text(),
    ]))
    .unwrap();
    assert!(matches!(quiet.job, Job::One(found) if found == id));
    assert!(!quiet.editor);
    assert!(
        one.editor,
        "a recording the user stopped opens in the editor"
    );

    for bad in [
        words(&[]),
        words(&["--id", &id.to_text()]),
        words(&["--library", "lib"]),
        words(&["--library", "lib", "--id"]),
        words(&["--library", "lib", "--id", "nonsense"]),
        words(&["--library", "lib", "--thumbnail"]),
        words(&["--library", "lib", "--retry", "--id", &id.to_text()]),
        words(&["--library", "lib", "--retry", "--thumbnail"]),
        words(&["--library", "lib", "--retry", "--no-editor"]),
        words(&[
            "--library",
            "lib",
            "--thumbnail",
            "--id",
            &id.to_text(),
            "--no-editor",
        ]),
        words(&[
            "--library",
            "lib",
            "--id",
            &id.to_text(),
            "--id",
            &id.to_text(),
        ]),
        words(&["--library", "", "--retry"]),
        words(&["--library", "lib", "--frobnicate"]),
    ] {
        assert!(parse(bad).is_err());
    }
}

/// The steps that ran, in order.
#[derive(Default)]
struct Ran(RefCell<Vec<&'static str>>);

impl Ran {
    /// Records a step and passes its result through.
    fn step<T>(&self, name: &'static str, result: T) -> T {
        self.0.borrow_mut().push(name);
        result
    }
}

fn lines() -> RefCell<Vec<String>> {
    RefCell::new(Vec::new())
}

fn note(lines: &RefCell<Vec<String>>) -> impl Fn(&str) + '_ {
    |line| lines.borrow_mut().push(line.to_owned())
}

#[test]
fn one_completion_runs_the_frame_the_copy_and_the_editor_in_order() {
    let ran = Ran::default();
    let lines = lines();
    let notices = coordinate(
        &note(&lines),
        true,
        false,
        || ran.step("frame", Ok(())),
        || ran.step("editor", Ok(())),
        || ran.step("copy", Ok(ExportOutcome::Exported(PathBuf::from("copy")))),
    );
    // The editor never waits for a copy that can take minutes.
    assert_eq!(ran.0.borrow().as_slice(), ["frame", "editor", "copy"]);
    assert!(notices.is_empty());
    assert!(
        lines.borrow().is_empty(),
        "nothing failed, nothing is logged"
    );
}

#[test]
fn a_frame_that_cannot_be_made_is_logged_and_never_shown() {
    let lines = lines();
    let notices = coordinate(
        &note(&lines),
        true,
        false,
        || Err(io::Error::other("no thumbnail handler")),
        || Ok(()),
        || Ok(ExportOutcome::Exported(PathBuf::from("copy"))),
    );
    assert!(notices.is_empty(), "a thumbnail is not worth a notice");
    assert_eq!(*lines.borrow(), ["thumbnail: no thumbnail handler"]);
}

#[test]
fn an_existing_frame_is_not_made_again() {
    let notices = coordinate(
        &|_| {},
        false,
        true,
        || panic!("the clip already has a frame"),
        || panic!("no editor was wanted"),
        || Ok(ExportOutcome::Exported(PathBuf::from("copy"))),
    );
    assert!(notices.is_empty());
}

#[test]
fn low_space_is_pending_with_one_notice_and_the_editor_still_opens() {
    let ran = Ran::default();
    let lines = lines();
    let notices = coordinate(
        &note(&lines),
        true,
        true,
        || Ok(()),
        || ran.step("editor", Ok(())),
        || Ok(ExportOutcome::Pending),
    );
    assert_eq!(notices, [Notice::LowSpace]);
    assert_eq!(ran.0.borrow().as_slice(), ["editor"]);
    assert_eq!(lines.borrow().len(), 1);
}

#[test]
fn a_timed_out_copy_is_logged_without_a_notice() {
    let lines = lines();
    let notices = coordinate(
        &note(&lines),
        false,
        true,
        || Ok(()),
        || Ok(()),
        || Err(io::Error::new(io::ErrorKind::TimedOut, "test timeout")),
    );
    assert!(notices.is_empty());
    assert_eq!(*lines.borrow(), ["folder copy: test timeout"]);
}

#[test]
fn a_copy_deferred_for_recording_is_quiet() {
    let lines = lines();
    let notices = coordinate(
        &note(&lines),
        false,
        true,
        || panic!("the clip already has a thumbnail"),
        || panic!("no editor was requested"),
        || Ok(ExportOutcome::DeferredForRecording),
    );
    assert!(notices.is_empty());
    assert!(lines.borrow().is_empty());
}

#[test]
fn a_failed_copy_is_logged_with_one_plain_notice() {
    let lines = lines();
    let notices = coordinate(
        &note(&lines),
        false,
        true,
        || Ok(()),
        || Ok(()),
        || Err(io::Error::other("folder denied")),
    );
    assert_eq!(notices, [Notice::Failed]);
    assert_eq!(*lines.borrow(), ["folder copy: folder denied"]);
}

#[test]
fn low_space_and_a_failed_editor_still_raise_one_notice() {
    let lines = lines();
    let notices = coordinate(
        &note(&lines),
        true,
        true,
        || Ok(()),
        || Err(io::Error::other("no editor")),
        || Ok(ExportOutcome::Pending),
    );
    assert_eq!(notices, [Notice::LowSpace], "one plain notice, never two");
    assert_eq!(lines.borrow().len(), 2);
}

#[test]
fn a_recording_that_needs_no_copy_is_not_a_failure() {
    let lines = lines();
    let notices = coordinate(
        &note(&lines),
        false,
        true,
        || Ok(()),
        || Ok(()),
        || Ok(ExportOutcome::NotPending),
    );
    assert!(notices.is_empty());
    assert!(lines.borrow().is_empty());
}

#[test]
fn an_editor_that_cannot_open_is_only_logged() {
    // The notice speaks of the copy; an editor that did not open is not that.
    let lines = lines();
    let notices = coordinate(
        &note(&lines),
        true,
        true,
        || Ok(()),
        || Err(io::Error::other("no editor")),
        || Ok(ExportOutcome::Exported(PathBuf::from("copy"))),
    );
    assert!(notices.is_empty());
    assert_eq!(*lines.borrow(), ["editor: no editor"]);
}
