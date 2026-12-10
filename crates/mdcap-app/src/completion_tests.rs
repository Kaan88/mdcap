use super::*;
use std::cell::RefCell;

fn words(line: &[&str]) -> Vec<OsString> {
    line.iter().map(OsString::from).collect()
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
    let quiet = parse(words(&["--library", "lib", "--no-editor", "--id", &id.to_text()])).unwrap();
    assert!(matches!(quiet.job, Job::One(found) if found == id));
    assert!(!quiet.editor);
    assert!(one.editor, "a recording the user stopped opens in the editor");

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
        words(&["--library", "lib", "--thumbnail", "--id", &id.to_text(), "--no-editor"]),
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
        || {
            ran.step(
                "copy",
                Ok(ExportOutcome::Exported(PathBuf::from("copy"))),
            )
        },
        || ran.step("editor", Ok(())),
    );
    assert_eq!(ran.0.borrow().as_slice(), ["frame", "copy", "editor"]);
    assert!(notices.is_empty());
    assert!(lines.borrow().is_empty(), "nothing failed, nothing is logged");
}

#[test]
fn a_frame_that_cannot_be_made_is_logged_and_never_shown() {
    let lines = lines();
    let notices = coordinate(
        &note(&lines),
        true,
        false,
        || Err(io::Error::other("no thumbnail handler")),
        || Ok(ExportOutcome::Exported(PathBuf::from("copy"))),
        || Ok(()),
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
        || Ok(ExportOutcome::Exported(PathBuf::from("copy"))),
        || panic!("no editor was wanted"),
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
        || Ok(ExportOutcome::Pending),
        || ran.step("editor", Ok(())),
    );
    assert_eq!(notices, [Notice::LowSpace]);
    assert_eq!(ran.0.borrow().as_slice(), ["editor"]);
    assert_eq!(lines.borrow().len(), 1);
}

#[test]
fn a_failed_copy_is_logged_with_one_plain_notice() {
    let lines = lines();
    let notices = coordinate(
        &note(&lines),
        false,
        true,
        || Ok(()),
        || Err(io::Error::other("folder denied")),
        || Ok(()),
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
        || Ok(ExportOutcome::Pending),
        || Err(io::Error::other("no editor")),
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
        || Ok(ExportOutcome::NotPending),
        || Ok(()),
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
        || Ok(ExportOutcome::Exported(PathBuf::from("copy"))),
        || Err(io::Error::other("no editor")),
    );
    assert!(notices.is_empty());
    assert_eq!(*lines.borrow(), ["editor: no editor"]);
}
