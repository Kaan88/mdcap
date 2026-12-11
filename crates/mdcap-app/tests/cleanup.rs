#![cfg(windows)]
//! The `clean` role through the real executable: its settings, its clock, and how it yields.

use mdcap_library::{presence, retention};
use mdcap_model::{
    ids::CaptureId,
    journal::{self, CaptureKind, Record},
    retention::{DAY_MS, Limits},
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::mpsc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Fixture {
    scratch: Scratch,
    user: PathBuf,
    root: PathBuf,
    /// Oldest first; all ten days old, so the first is over a two-day age limit.
    folders: Vec<PathBuf>,
    settings: mdcap_settings::Store,
}

fn now_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

impl Fixture {
    fn new(label: &str) -> Self {
        let scratch = Scratch(
            std::env::temp_dir().join(format!("mdcap-clean-{label}-{}", std::process::id())),
        );
        let _ = fs::remove_dir_all(&scratch.0);
        let user = scratch.0.join("roaming");
        let root = scratch.0.join("test library");
        let settings = mdcap_settings::Store::new(user.join("mdcap"));
        settings
            .update(|settings| settings.retention = Limits::new(2, 0, 0, DAY_MS))
            .unwrap();
        let taken = now_ms() - 10 * DAY_MS;
        let mut text = journal::header();
        let mut folders = Vec::new();
        for seq in 0..=retention::KEEP_NEWEST as u64 {
            let id = CaptureId::new(taken, seq);
            let folder = root
                .join("2026")
                .join("12")
                .join("04")
                .join(format!("140213-{id}"));
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("original.png"), b"fixture").unwrap();
            fs::write(
                folder.join("meta.txt"),
                format!("id={id}\ntime_ms={taken}\nkind=screenshot\nregion=0,0,1,1\n"),
            )
            .unwrap();
            folders.push(folder);
            text.push_str(&journal::encode(&Record::Created {
                id,
                time_ms: taken,
                kind: CaptureKind::Screenshot,
                width: 1,
                height: 1,
                app: String::new(),
                title: String::new(),
                taken: String::new(),
                extra: vec!["region=0,0,1,1".into()],
            }));
        }
        fs::write(root.join("journal.txt"), text).unwrap();
        Self {
            scratch,
            user,
            root,
            folders,
            settings,
        }
    }

    /// A baseline as a pass leaves it once the clock held: what makes the clock trusted.
    fn trust_clock(&self) {
        let now = now_ms();
        let body = format!(
            "mdcap-retention-clock 2\nwall={now}\nuptime={}\nverified=1\ntrusted={now}\n\
             hold=600000\nacknowledged=0\n",
            retention::uptime_ms()
        );
        fs::write(
            self.root.join(retention::CLOCK_FILE),
            retention::sealed(&body),
        )
        .unwrap();
    }

    fn role(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_mdcap-app"));
        command
            .env("APPDATA", &self.user)
            .env("LOCALAPPDATA", self.scratch.0.join("local"))
            .args(args);
        command
    }

    fn clean(&self) -> Output {
        self.role(&["clean", "--library"])
            .arg(&self.root)
            .output()
            .unwrap()
    }

    fn untouched(&self) -> bool {
        self.folders
            .iter()
            .all(|folder| folder.join("original.png").exists())
    }
}

fn said(output: &Output, text: &str) -> bool {
    String::from_utf8_lossy(&output.stdout).contains(text)
}

fn wait_for(what: &str, condition: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn dir_is(path: &Path) -> bool {
    path.exists()
}

#[test]
#[ignore = "the clean role is unavailable in the first release; see DESIGN.md Release scope"]
fn settings_that_leave_any_doubt_delete_nothing() {
    let fixture = Fixture::new("settings");
    fixture.trust_clock();
    for doubtful in [
        "version=9\nretention_days=1\n",
        "version=1\nretention_days=%GG\n",
        "version=1\nretention_days=1\nretention_days=2\n",
        // A misspelt limit would otherwise silently become the default.
        "version=1\nretention_dayz=3650\n",
        "version=1\nretention_days=3650\nsomething_new=1\n",
        "version=1\nretention_days=3650\ntheme=purple\n",
    ] {
        fs::write(fixture.settings.path(), doubtful).unwrap();
        let output = fixture.clean();
        assert!(!output.status.success(), "{doubtful:?}: {output:?}");
        assert!(said(&output, "settings need repair"), "{output:?}");
        assert!(fixture.untouched(), "{doubtful:?}");
    }
}

#[test]
#[ignore = "the clean role is unavailable in the first release; see DESIGN.md Release scope"]
fn the_first_pass_waits_without_failing_and_a_trusted_clock_lets_the_next_one_work() {
    let fixture = Fixture::new("clock");
    // Expected states succeed: the first pass, and a baseline that has not held yet.
    let output = fixture.clean();
    assert!(output.status.success(), "{output:?}");
    assert!(said(&output, "waiting: first pass"), "{output:?}");
    let output = fixture.clean();
    assert!(output.status.success(), "{output:?}");
    assert!(said(&output, "minutes old"), "{output:?}");
    assert!(fixture.untouched());
    let status = retention::read_status(&fixture.root).unwrap().unwrap();
    assert_eq!(status.outcome, retention::Outcome::Waiting);

    fixture.trust_clock();
    let output = fixture.clean();
    assert!(output.status.success(), "{output:?}");
    assert!(said(&output, "removed 1 captures"), "{output:?}");
    assert!(!dir_is(&fixture.folders[0]));
    assert!(fixture.folders[1..].iter().all(|folder| dir_is(folder)));
    let status = retention::read_status(&fixture.root).unwrap().unwrap();
    assert_eq!(
        (status.outcome, status.deleted),
        (retention::Outcome::Done, 1)
    );
}

#[test]
#[ignore = "the clean role is unavailable in the first release; see DESIGN.md Release scope"]
fn a_wrong_clock_fails_visibly_and_confirm_clock_is_the_way_out() {
    let fixture = Fixture::new("confirm");
    // The last cleanup trusted a time a year from now: the clock is behind it.
    let ahead = now_ms() + 365 * DAY_MS;
    let body = format!(
        "mdcap-retention-clock 2\nwall={ahead}\nuptime=0\nverified=1\ntrusted={ahead}\n\
         hold=600000\nacknowledged=0\n"
    );
    let baseline = fixture.root.join(retention::CLOCK_FILE);
    fs::write(&baseline, retention::sealed(&body)).unwrap();
    for _ in 0..2 {
        let output = fixture.clean();
        assert!(!output.status.success(), "{output:?}");
        assert!(said(&output, "clean --confirm-clock"), "{output:?}");
    }
    let status = retention::read_status(&fixture.root).unwrap().unwrap();
    assert_eq!(status.outcome, retention::Outcome::Uncertain);
    assert!(status.reason.contains("behind the last verified cleanup"));

    let output = fixture
        .role(&["clean", "--confirm-clock", "--library"])
        .arg(&fixture.root)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(said(&output, "the clock was confirmed"), "{output:?}");
    // Confirming deletes nothing and trusts nothing at once: the hold still applies.
    let output = fixture.clean();
    assert!(output.status.success(), "{output:?}");
    assert!(said(&output, "waiting:"), "{output:?}");
    assert!(fixture.untouched());

    for bad in [
        &["clean", "--confirm-clock", "--confirm-clock"][..],
        &["clean", "--library"],
        &["clean", "--library", ""],
        &["clean", "now"],
    ] {
        let output = fixture.role(bad).output().unwrap();
        assert_eq!(output.status.code(), Some(mdcap_proto::exit::BAD_ARGUMENTS));
    }
}

#[test]
#[ignore = "the clean role is unavailable in the first release; see DESIGN.md Release scope"]
fn the_cleaner_yields_to_a_real_foreground_role_and_to_an_announced_one() {
    let fixture = Fixture::new("yield");
    fixture.trust_clock();
    let scope = fixture.user.as_os_str();
    assert!(!presence::active_in(scope));

    // A real role process: the on-demand encoder, which waits for its request on stdin.
    let mut role = fixture
        .role(&["codec", "--worker"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    wait_for("the role to announce itself", || presence::active_in(scope));
    let output = fixture.clean();
    assert!(output.status.success(), "{output:?}");
    assert!(said(&output, "deferred: a foreground mdcap role is active"));
    assert!(fixture.untouched());
    // Killed, not closed down: the announcement goes with the process.
    role.kill().unwrap();
    role.wait().unwrap();
    wait_for("the announcement to end", || !presence::active_in(scope));

    let held = presence::announce_in(scope);
    let output = fixture.clean();
    assert!(said(&output, "deferred: a foreground mdcap role is active"));
    assert!(fixture.untouched());
    drop(held);

    // The cleaner itself is not foreground work.
    let output = fixture.clean();
    assert!(output.status.success(), "{output:?}");
    assert!(!presence::active_in(scope));
    assert!(!dir_is(&fixture.folders[0]));
}

#[test]
#[ignore = "the clean role is unavailable in the first release; see DESIGN.md Release scope"]
fn the_cleaner_neither_waits_for_nor_takes_the_settings_lock() {
    let fixture = Fixture::new("settings-lock");
    fixture.trust_clock();
    std::thread::scope(|scope| {
        let (locked, waiting) = mpsc::channel();
        let (release, held) = mpsc::channel::<()>();
        let settings = &fixture.settings;
        scope.spawn(move || {
            settings
                .update(|_| {
                    locked.send(()).unwrap();
                    let _ = held.recv_timeout(Duration::from_secs(30));
                })
                .unwrap();
        });
        waiting.recv().unwrap();
        let started = Instant::now();
        let output = fixture.clean();
        let took = started.elapsed();
        drop(release);
        assert!(output.status.success(), "{output:?}");
        assert!(
            took < Duration::from_secs(15),
            "the cleaner waited {took:?}"
        );
        assert!(!dir_is(&fixture.folders[0]));
    });
}

#[test]
fn the_clean_role_is_unavailable_and_leaves_an_old_library_untouched() {
    let fixture = Fixture::new("unavailable");
    fixture.trust_clock();
    for args in [&["clean"][..], &["clean", "--confirm-clock"]] {
        let mut command = fixture.role(args);
        let output = command
            .arg("--library")
            .arg(&fixture.root)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(mdcap_proto::exit::FAILED));
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("cleanup is not available in this version")
        );
    }
    assert!(fixture.untouched());
}
