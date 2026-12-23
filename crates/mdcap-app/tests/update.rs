//! The update check as a process: when it stays off the network, and what it imports.
#![cfg(windows)]

use mdcap_proto::update::Event;
use std::{fs, path::PathBuf, process::Command};

const APP: &str = env!("CARGO_BIN_EXE_mdcap-app");

struct Profile(PathBuf);

impl Profile {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("mdcap-update-role-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("mdcap")).unwrap();
        Self(path)
    }

    fn settings(&self, text: &str) {
        fs::write(self.0.join("mdcap").join("settings.txt"), text).unwrap();
    }

    /// Runs the check in this profile; what it told the resident.
    fn check(&self) -> Vec<Event> {
        let output = Command::new(APP)
            .args(["update", "--check"])
            .env("APPDATA", &self.0)
            .env("LOCALAPPDATA", &self.0)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| Event::decode(line).unwrap())
            .collect()
    }

    fn folder(&self) -> PathBuf {
        self.0.join("mdcap").join("update")
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn said(events: &[Event], what: &str) -> bool {
    matches!(events, [Event::Diagnostic(text)] if text.contains(what))
}

/// Nothing is asked of the network: the updater's folder is not even made.
#[test]
fn an_undecided_or_refused_check_does_nothing() {
    let profile = Profile::new("undecided");
    assert!(said(&profile.check(), "not turned on"));
    for text in [
        // What 0.5.0 left.
        "version=1\nfolder_copy=all\nwindows_key_takeover=true\nstart_with_windows=true\n",
        "version=1\ncheck_updates_at_start=false\n",
        "version=1\ncheck_updates_at_start=maybe\n",
        "version=1\ncheck_updates_at_start=true\ncheck_updates_at_start=true\n",
        "check_updates_at_start=true\n",
    ] {
        profile.settings(text);
        assert!(said(&profile.check(), "not turned on"), "{text}");
        assert!(!profile.folder().exists(), "{text}");
    }
}

#[test]
fn hubs_marker_keeps_the_check_off_the_network() {
    let profile = Profile::new("hub");
    profile.settings("version=1\ncheck_updates_at_start=true\n");
    let managed = profile.0.join("Hub").join("managed");
    fs::create_dir_all(&managed).unwrap();
    fs::write(managed.join("mdcap"), "hub").unwrap();
    assert!(said(&profile.check(), "updates come through Hub"));
    assert!(!profile.folder().exists());
}

/// The real thing, against GitHub: whatever the newest release is, it can be read.
#[test]
#[ignore = "asks GitHub"]
fn the_newest_release_is_read_by_the_program_itself() {
    let profile = Profile::new("github");
    profile.settings("version=1\ncheck_updates_at_start=true\n");
    let events = profile.check();
    let answered = |event: &Event| match event {
        Event::Newer(_) => true,
        Event::Diagnostic(text) => text.contains("nothing newer") || text.contains("is available"),
    };
    assert!(events.iter().all(answered), "{events:?}");
}

/// The standby child waits all day and must not pay for the updater.
#[test]
#[cfg(target_env = "msvc")]
fn winhttp_is_loaded_only_when_it_is_used() {
    let bytes = fs::read(APP).unwrap();
    let imports = mdcap::pe::imports(&bytes).unwrap();
    let winhttp = |names: &[String]| {
        names
            .iter()
            .any(|name| name.eq_ignore_ascii_case("winhttp.dll"))
    };
    assert!(!winhttp(&imports.normal), "{:?}", imports.normal);
    assert!(winhttp(&imports.delayed), "{:?}", imports.delayed);
}

/// The runner refuses to work from arguments that are not its own.
#[test]
fn a_runner_without_its_arguments_does_nothing() {
    let profile = Profile::new("runner");
    for args in [
        vec!["update", "--setup"],
        vec!["update"],
        vec!["update", "--check", "--check"],
    ] {
        let status = Command::new(APP)
            .args(&args)
            .env("APPDATA", &profile.0)
            .env("LOCALAPPDATA", &profile.0)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(mdcap_proto::exit::BAD_ARGUMENTS));
    }
}
