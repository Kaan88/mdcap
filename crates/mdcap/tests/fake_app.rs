//! The fake capture child speaks the standby protocol the resident expects.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

use mdcap_model::keytable::{After, Mode};
use mdcap_proto::{FromChild, ToChild};

fn start() -> std::process::Child {
    Command::new(env!("CARGO_BIN_EXE_mdcap-fake-app"))
        .args(["shot", "--standby"])
        .env_remove("MDCAP_FAKE_CONTROL")
        .env_remove("MDCAP_FAKE_LIBRARY")
        .env_remove("MDCAP_FAKE_INSTANCE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap()
}

#[test]
fn the_fake_child_says_ready_then_visible_and_done_for_a_shot_and_exits_with_zero() {
    let mut child = start();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    assert_eq!(FromChild::decode(&line), Ok(FromChild::Ready));
    let shot = ToChild::Shot {
        mode: Mode::Select,
        after: After::AsSetting,
        hotkey_qpc: 0,
    };
    child
        .stdin
        .take()
        .unwrap()
        .write_all(shot.encode().as_bytes())
        .unwrap();
    line.clear();
    out.read_line(&mut line).unwrap();
    assert!(
        matches!(FromChild::decode(&line), Ok(FromChild::Visible { .. })),
        "{line:?}"
    );
    line.clear();
    out.read_line(&mut line).unwrap();
    assert!(
        matches!(FromChild::decode(&line), Ok(FromChild::Done { .. })),
        "{line:?}"
    );
    assert_eq!(child.wait().unwrap().code(), Some(0));
}

#[test]
fn the_fake_child_quits_on_quit_and_on_the_end_of_its_input() {
    let mut child = start();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(ToChild::Quit.encode().as_bytes())
        .unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(0));
    let mut child = start();
    drop(child.stdin.take());
    assert_eq!(child.wait().unwrap().code(), Some(0));
}

#[test]
fn the_fake_editor_records_the_named_launcher_arguments() {
    let log = std::env::temp_dir().join(format!("mdcap-fake-roles-{}.txt", std::process::id()));
    let status = Command::new(env!("CARGO_BIN_EXE_mdcap-fake-app"))
        .args(["ui", "--open", "fake-3", "--instance", "selftest-12"])
        .env("MDCAP_FAKE_ROLES", &log)
        .status()
        .unwrap();
    assert!(status.success());
    let roles = std::fs::read_to_string(&log).unwrap();
    std::fs::remove_file(log).unwrap();
    assert_eq!(roles.trim(), "ui --open fake-3 --instance selftest-12");
}

#[test]
fn the_fake_child_refuses_other_arguments() {
    let status = Command::new(env!("CARGO_BIN_EXE_mdcap-fake-app"))
        .args(["ui", "--instance"])
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(mdcap_proto::exit::BAD_ARGUMENTS));
}

#[test]
fn the_named_fake_requires_the_expected_library_exports_and_instance() {
    let root = std::path::Path::new("a test library");
    let exports = root.join("exports");
    let named = [
        "--library",
        root.to_str().unwrap(),
        "--folder",
        exports.to_str().unwrap(),
        "--recorder-instance",
        "expected",
        "--no-clipboard",
    ];
    let launch = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_mdcap-fake-app"))
            .args(["shot", "--standby"])
            .args(extra)
            .env("MDCAP_FAKE_LIBRARY", root)
            .env("MDCAP_FAKE_INSTANCE", "expected")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let output = launch(&named);
    assert!(output.status.success());
    assert_eq!(
        FromChild::decode(std::str::from_utf8(&output.stdout).unwrap()),
        Ok(FromChild::Ready)
    );
    assert_eq!(
        launch(&[]).status.code(),
        Some(mdcap_proto::exit::BAD_ARGUMENTS)
    );
    for field in [1, 3, 5] {
        let mut wrong = named;
        wrong[field] = "wrong";
        assert_eq!(
            launch(&wrong).status.code(),
            Some(mdcap_proto::exit::BAD_ARGUMENTS)
        );
    }
}
