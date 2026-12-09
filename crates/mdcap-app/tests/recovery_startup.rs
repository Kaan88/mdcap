//! The startup recovery role is driven headlessly, with only test-owned processes and libraries.
#![cfg(windows)]

use std::{
    fs,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::atomic::{AtomicU32, Ordering},
    thread,
    time::{Duration, Instant},
};

use mdcap_library::{CLIP_FILE, RecordingStart, StartedRecording, start_recording};
use mdcap_model::{geom::Rect, names::Fields};
use mdcap_proto::{args::RECOVER_RECORDINGS, recovery::Event};

const FIXTURE: &[u8] =
    include_bytes!("../../mdcap-mux/tests/fixtures/no-pause-phase-521-56930bc.fragmented.mp4");
const TIMEOUT: Duration = Duration::from_secs(10);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

struct Library {
    path: PathBuf,
    instance: String,
}

impl Library {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let instance = format!(
            "r14e-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(&instance);
        fs::create_dir(&path).unwrap();
        Self { path, instance }
    }

    fn startup(&self) -> Vec<Event> {
        let output = Command::new(env!("CARGO_BIN_EXE_mdcap-app"))
            .creation_flags(CREATE_NO_WINDOW)
            .args([
                RECOVER_RECORDINGS,
                "--instance",
                &self.instance,
                "--library",
            ])
            .arg(&self.path)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| Event::decode(line).unwrap())
            .collect()
    }

    fn recorder(&self, namespace: bool) -> Recorder {
        let mut recorder = Recorder(
            Command::new(std::env::current_exe().unwrap())
                .creation_flags(CREATE_NO_WINDOW)
                .args(["--exact", "recorder_fixture"])
                .env("MDCAP_RECOVERY_TEST_LIBRARY", &self.path)
                .env(
                    "MDCAP_RECOVERY_TEST_INSTANCE",
                    if namespace { &self.instance } else { "" },
                )
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + TIMEOUT;
        while !self.path.join("ready").exists() {
            assert!(Instant::now() < deadline && recorder.0.try_wait().unwrap().is_none());
            thread::sleep(Duration::from_millis(10));
        }
        recorder
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct Recorder(Child);

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn take(root: &Path, bytes: &[u8]) -> StartedRecording {
    let take = start_recording(
        root,
        &RecordingStart {
            time_ms: 10,
            fields: Fields {
                year: 2026,
                month: 12,
                day: 10,
                ..Fields::default()
            },
            region: Rect::new(0, 0, 1280, 720),
            source: "wgc",
            extra_meta: "",
        },
    )
    .unwrap();
    fs::write(take.part_path(), bytes).unwrap();
    take
}

#[test]
fn recorder_fixture() {
    let Some(path) = std::env::var_os("MDCAP_RECOVERY_TEST_LIBRARY").map(PathBuf::from) else {
        return;
    };
    let instance = std::env::var("MDCAP_RECOVERY_TEST_INSTANCE").unwrap();
    let _singleton = (!instance.is_empty()).then(|| {
        let (mutex, _) = mdcap_capture::recorder_names(Some(&instance)).unwrap();
        mdcap_capture::claim_recorder(&mutex).unwrap().unwrap()
    });
    let _take = take(&path, FIXTURE);
    fs::write(path.join("ready"), b"").unwrap();
    loop {
        thread::park();
    }
}

#[test]
fn killed_recorder_leaves_one_startup_offer_and_a_second_pass_converges() {
    let root = Library::new();
    let recorder = root.recorder(true);
    // Abruptly kill only the recorder owned by this test, leaving the marker and part on disk.
    drop(recorder);
    let mut unfinished = mdcap_library::unfinished_recordings(&root.path).unwrap();
    let take = unfinished.pop().unwrap();
    assert!(!take.leased && unfinished.is_empty());
    assert_eq!(root.startup(), [Event::Recovered(take.id)]);
    assert!(take.directory.unwrap().join(CLIP_FILE).is_file());
    assert!(root.startup().is_empty());
    assert!(
        mdcap_library::unfinished_recordings(&root.path)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn startup_defers_while_the_recorder_holds_its_singleton_or_its_pipe() {
    let root = Library::new();
    let orphan = take(&root.path, FIXTURE);
    let part = orphan.part_path();
    let id = orphan.id;
    orphan.release();
    let (mutex, pipe) = mdcap_capture::recorder_names(Some(&root.instance)).unwrap();
    let singleton = mdcap_capture::claim_recorder(&mutex).unwrap().unwrap();
    assert!(root.startup().is_empty() && part.exists());
    drop(singleton);
    let pipe = mdcap_capture::PipeServer::bind(&pipe).unwrap();
    assert!(root.startup().is_empty() && part.exists());
    drop(pipe);
    assert_eq!(root.startup(), [Event::Recovered(id)]);
}

#[test]
fn startup_never_offers_a_take_with_a_live_per_take_lease() {
    let root = Library::new();
    let recorder = root.recorder(false);
    assert!(root.startup().is_empty());
    let entries = mdcap_library::unfinished_recordings(&root.path).unwrap();
    assert_eq!(entries.len(), 1);
    assert!(entries[0].leased);
    let id = entries[0].id;
    drop(recorder);
    assert_eq!(root.startup(), [Event::Recovered(id)]);
}

#[test]
fn an_unrecoverable_take_is_reported_once_across_startups() {
    let root = Library::new();
    let bad = take(&root.path, b"damaged header");
    let id = bad.id;
    bad.release();
    assert!(
        matches!(root.startup().as_slice(), [Event::Unrecoverable { id: report, detail }] if *report == id && detail.contains("header"))
    );
    assert!(root.startup().is_empty());

    let another = take(&root.path, b"another damaged header");
    let another_id = another.id;
    another.release();
    assert!(
        matches!(root.startup().as_slice(), [Event::Unrecoverable { id, .. }] if *id == another_id)
    );
    assert!(root.startup().is_empty());
}
