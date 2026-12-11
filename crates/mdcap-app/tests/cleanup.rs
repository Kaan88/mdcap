#![cfg(windows)]

use mdcap_model::{
    ids::CaptureId,
    journal::{self, CaptureKind, Record},
    retention::{DAY_MS, Limits},
};
use std::{
    fs,
    path::PathBuf,
    process::Command,
    sync::mpsc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn clean_role_uses_stored_settings_and_yields_to_busy_roles_and_settings_writers() {
    let scratch =
        Scratch(std::env::temp_dir().join(format!("mdcap-clean-role-{}", std::process::id())));
    let user = scratch.0.join("roaming");
    let root = scratch.0.join("test library");
    let settings = mdcap_settings::Store::new(user.join("mdcap"));
    settings
        .update(|settings| settings.retention = Limits::new(2, 0, 0, DAY_MS))
        .unwrap();
    let now = u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();
    let mut text = journal::header();
    let mut folders = Vec::new();
    for seq in 0..=mdcap_library::retention::KEEP_NEWEST as u64 {
        let id = CaptureId::new(now - 10 * DAY_MS, seq);
        let folder = root
            .join("2026")
            .join("12")
            .join("04")
            .join(format!("140213-{id}"));
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("original.png"), b"fixture").unwrap();
        folders.push(folder);
        text.push_str(&journal::encode(&Record::Created {
            id,
            time_ms: now - 10 * DAY_MS,
            kind: CaptureKind::Screenshot,
            width: 1,
            height: 1,
            app: String::new(),
            title: String::new(),
            taken: String::new(),
            extra: vec![],
        }));
    }
    fs::write(root.join("journal.txt"), text).unwrap();

    let clean = || {
        Command::new(env!("CARGO_BIN_EXE_mdcap-app"))
            .env("APPDATA", &user)
            .env("LOCALAPPDATA", scratch.0.join("local"))
            .args(["clean", "--library"])
            .arg(&root)
            .output()
            .unwrap()
    };
    let valid = fs::read(settings.path()).unwrap();
    for damaged in [
        "version=9\nretention_days=1\n",
        "version=1\nretention_days=%GG\n",
        "version=1\nretention_days=1\nretention_days=2\n",
    ] {
        fs::write(settings.path(), damaged).unwrap();
        let output = clean();
        assert!(!output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("settings need repair"));
        assert!(folders[0].exists());
    }
    fs::write(settings.path(), valid).unwrap();
    let active = mdcap_library::retention::protect(&root).unwrap();
    let output = clean();
    assert!(output.status.success(), "{output:?}");
    assert!(folders[0].exists());
    drop(active);

    std::thread::scope(|scope| {
        let (locked, waiting) = mpsc::channel();
        let (release, held) = mpsc::channel::<()>();
        scope.spawn(move || {
            settings
                .update(|_| {
                    locked.send(()).unwrap();
                    let _ = held.recv_timeout(Duration::from_secs(10));
                })
                .unwrap();
        });
        waiting.recv().unwrap();
        let output = clean();
        drop(release);
        assert!(!output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("settings store is busy"));
        assert!(folders[0].exists());
    });

    let output = clean(); // Establish the clock baseline.
    assert!(output.status.success(), "{output:?}");
    assert!(folders[0].exists());
    let output = clean();
    assert!(output.status.success(), "{output:?}");
    assert!(!folders[0].exists());
    assert!(folders[1..].iter().all(|folder| folder.exists()));
}
