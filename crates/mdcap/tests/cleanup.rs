#![cfg(windows)]
//! The real resident with the fake app: when it starts the library cleanup role, and when not.

use std::{
    fs,
    path::PathBuf,
    process::{Child, Command},
    time::{Duration, Instant},
};

use mdcap_model::retention::{DAY_MS, Limits};
use mdcap_settings::Store;

const LIMIT: Duration = Duration::from_secs(30);

struct Resident {
    dir: PathBuf,
    instance: String,
    process: Child,
}

impl Resident {
    /// A resident of its own library, whose settings file is what `prepare` leaves.
    fn start(label: &str, prepare: impl FnOnce(&Store)) -> Self {
        let instance = format!("clean-{label}-{}", std::process::id());
        let dir = std::env::temp_dir().join(format!("mdcap-{instance}"));
        let _ = fs::remove_dir_all(&dir);
        let library = dir.join("library");
        fs::create_dir_all(&library).unwrap();
        // One key nobody presses, so that the test takes no real one.
        let keys = dir.join("keys.txt");
        fs::write(&keys, "Ctrl+Alt+Shift+F11 = select\n").unwrap();
        prepare(&store(&library, &instance));
        let process = Command::new(env!("CARGO_BIN_EXE_mdcap"))
            .args(["--instance", &instance, "--library"])
            .arg(&library)
            .arg("--keys")
            .arg(&keys)
            .args(["--app", env!("CARGO_BIN_EXE_mdcap-fake-app"), "--log"])
            .arg(dir.join("resident.log"))
            .env("MDCAP_FAKE_LIBRARY", &library)
            .env("MDCAP_FAKE_INSTANCE", &instance)
            .env("MDCAP_FAKE_LIBRARY_ROLES", dir.join("roles.txt"))
            .env_remove("MDCAP_FAKE_CONTROL")
            .spawn()
            .unwrap();
        Self {
            dir,
            instance,
            process,
        }
    }

    fn store(&self) -> Store {
        store(&self.dir.join("library"), &self.instance)
    }

    fn log(&self) -> String {
        fs::read_to_string(self.dir.join("resident.log")).unwrap_or_default()
    }

    /// The library roles started so far, one line each.
    fn roles(&self, role: &str) -> Vec<String> {
        fs::read_to_string(self.dir.join("roles.txt"))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.split(' ').next() == Some(role))
            .map(String::from)
            .collect()
    }

    #[track_caller]
    fn wait(&self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + LIMIT;
        while !done(self) {
            assert!(Instant::now() < deadline, "no {what}\n{}", self.log());
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn passes_ended(&self) -> usize {
        self.log()
            .lines()
            .filter(|line| line.contains("cleanup: pid") && line.contains("exited with code 0"))
            .count()
    }

    fn standby_ready(&self) -> bool {
        let path = self.dir.join("status.txt");
        let _ = fs::remove_file(&path);
        self.send(&["--status", path.to_str().unwrap()])
            && fs::read_to_string(&path)
                .is_ok_and(|text| text.lines().any(|line| line == "standby=ready"))
    }

    fn send(&self, request: &[&str]) -> bool {
        Command::new(env!("CARGO_BIN_EXE_mdcap"))
            .args(["--instance", &self.instance])
            .args(request)
            .status()
            .unwrap()
            .success()
    }

    /// One screenshot, up to the next standby child being ready.
    #[track_caller]
    fn screenshot(&self) {
        let done = |r: &Self| r.log().matches("capture select").count();
        self.wait("ready standby", Self::standby_ready);
        let before = done(self);
        assert!(self.send(&["--capture", "select"]));
        self.wait("capture", |r| done(r) > before);
        self.wait("next standby", Self::standby_ready);
    }

    #[track_caller]
    fn quit(&mut self) {
        self.wait("quit", |r| r.send(&["--quit"]));
        let deadline = Instant::now() + LIMIT;
        while self.process.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "still running\n{}", self.log());
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Resident {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn store(library: &std::path::Path, instance: &str) -> Store {
    Store::for_run(Some(library), Some(instance)).unwrap()
}

fn decide(store: &Store, on: bool) {
    store
        .update(|settings| {
            settings.library_cleanup = on;
            settings.retention = Limits::new(2, 0, 0, DAY_MS);
        })
        .unwrap();
}

#[test]
fn decided_on_a_pass_follows_recovery_and_each_screenshot() {
    let mut resident = Resident::start("on", |store| decide(store, true));
    resident.wait("pass after recovery", |r| r.passes_ended() == 1);
    assert_eq!(resident.roles("recover-recordings").len(), 1);
    let library = resident.dir.join("library");
    assert_eq!(
        resident.roles("clean"),
        [format!(
            "clean --library {} --instance {}",
            library.display(),
            resident.instance
        )]
    );
    assert!(
        resident.log().contains("Library cleanup (fake)"),
        "what the cleaner says is in the log"
    );
    // The slot was emptied: the next event gets a pass of its own.
    resident.screenshot();
    resident.wait("pass after the screenshot", |r| r.passes_ended() == 2);
    // Turned off while the resident runs: it hears of it from the settings file.
    decide(&resident.store(), false);
    std::thread::sleep(Duration::from_secs(2));
    resident.screenshot();
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(resident.roles("clean").len(), 2);
    resident.quit();
}

/// The hard rule of the cleanup: a profile whose owner has decided nothing loses nothing, with
/// whatever limits an older version wrote, and a damaged decision is no decision.
#[test]
fn without_an_explicit_decision_the_cleaner_is_never_started() {
    type Prepare = fn(&Store);
    let undecided: Prepare = |_| {};
    let limits: Prepare = |store| {
        // A file of an earlier version: limits, and no word about cleanup.
        decide(store, true);
        let text = fs::read_to_string(store.path()).unwrap();
        let old: String = text
            .lines()
            .filter(|line| !line.starts_with("library_cleanup"))
            .map(|line| format!("{line}\n"))
            .collect();
        assert_ne!(old.lines().count(), text.lines().count());
        assert!(old.contains("retention_days"));
        fs::write(store.path(), old).unwrap();
    };
    let off: Prepare = |store| decide(store, false);
    let damaged: Prepare = |store| {
        decide(store, true);
        let text = fs::read_to_string(store.path()).unwrap();
        let bad = text.replace("library_cleanup=true", "library_cleanup=perhaps");
        assert_ne!(bad, text);
        fs::write(store.path(), bad).unwrap();
    };
    for (label, prepare) in [
        ("none", undecided),
        ("limits", limits),
        ("off", off),
        ("damaged", damaged),
    ] {
        let mut resident = Resident::start(label, prepare);
        resident.wait("recovery", |r| r.roles("recover-recordings").len() == 1);
        resident.screenshot();
        resident.screenshot();
        std::thread::sleep(Duration::from_secs(1));
        assert_eq!(resident.roles("clean"), [""; 0], "{label}");
        // Not even tried. (A damaged record is named in the log, as every settings warning is.)
        for tried in ["cleanup: started", "cleanup: could not start"] {
            assert!(
                !resident.log().contains(tried),
                "{label}\n{}",
                resident.log()
            );
        }
        resident.quit();
    }
}
