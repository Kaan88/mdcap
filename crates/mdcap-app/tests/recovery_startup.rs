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

use mdcap::sys::{child::Job, recovery::StartupRecovery};
use mdcap_library::{CLIP_FILE, RecordingStart, StartedRecording, start_recording};
use mdcap_model::{geom::Rect, ids::CaptureId, names::Fields};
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

fn assert_recovered(events: &[Event], id: CaptureId) {
    assert!(
        matches!(events, [Event::Recovered(actual, label)] if *actual == id && label.len() == 19),
        "{events:?}"
    );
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
    assert_recovered(&root.startup(), take.id);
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
    assert!(
        matches!(root.startup().as_slice(), [Event::Diagnostic(text)] if text.contains("singleton is live"))
    );
    assert!(part.exists());
    drop(singleton);
    let pipe = mdcap_capture::PipeServer::bind(&pipe).unwrap();
    assert!(
        matches!(root.startup().as_slice(), [Event::Diagnostic(text)] if text.contains("control pipe is live"))
    );
    assert!(part.exists());
    drop(pipe);
    assert_recovered(&root.startup(), id);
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
    assert_recovered(&root.startup(), id);
}

#[test]
fn resident_handoff_runs_once_and_offers_the_killed_recorders_clip() {
    let root = Library::new();
    let recorder = root.recorder(true);
    let id = mdcap_library::unfinished_recordings(&root.path).unwrap()[0].id;
    drop(recorder);

    let job = Job::new().unwrap();
    let app = Path::new(env!("CARGO_BIN_EXE_mdcap-app"));
    for expect_offer in [true, false] {
        let (command, options) = mdcap::args::parse([
            "--instance",
            &root.instance,
            "--library",
            root.path.to_str().unwrap(),
        ])
        .unwrap();
        assert_eq!(command, mdcap::args::Command::Run);
        let mut worker = StartupRecovery::new(options.instance, options.library.map(PathBuf::from));
        assert_eq!(worker.wait_handles().count(), 0);
        assert!(worker.poll().offer(None).is_none());
        assert!(worker.standby_ready(app, &job).unwrap().is_some());
        assert_eq!(worker.wait_handles().count(), 2);
        assert!(worker.standby_ready(app, &job).unwrap().is_none());
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let mut update = worker.poll();
            assert!(update.log.is_empty(), "{:?}", update.log);
            if let Some(exit) = update.exit {
                assert_eq!(exit, 0);
                let offer = update.offer(None);
                assert_eq!(offer.is_some(), expect_offer);
                if let Some(offer) = offer {
                    assert!(
                        matches!(offer.clips.as_slice(), [(actual, label)] if *actual == id && label.len() == 19)
                    );
                }
                assert!(update.offer(None).is_none());
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(worker.wait_handles().count(), 0);
    }
}

#[test]
fn retryable_per_take_errors_reach_the_diagnostic_stream() {
    let root = Library::new();
    let bad = take(&root.path, FIXTURE);
    let id = bad.id;
    let part = bad.part_path();
    bad.release();
    fs::remove_file(&part).unwrap();
    fs::create_dir(&part).unwrap();
    assert!(
        matches!(root.startup().as_slice(), [Event::Diagnostic(text)] if text.contains(&id.to_text()) && text.contains("retry needed"))
    );
    assert!(part.is_dir());
}

#[test]
fn recovery_notice_state_ignores_noncanonical_ids_and_prunes_retired_markers() {
    let root = Library::new();
    let bad = take(&root.path, b"damaged header");
    let id = bad.id;
    let part = bad.part_path();
    bad.release();
    let state = root.path.join("recording-recovery-notices.txt");
    let stale = CaptureId::new(9, 0);
    let alias = format!("{}-{:x}", id.time_ms(), id.seq());
    assert_eq!(CaptureId::parse(&alias), Some(id));
    fs::write(&state, format!("{alias}\n{stale}\n")).unwrap();
    assert!(
        matches!(root.startup().as_slice(), [Event::Unrecoverable { id: actual, .. }] if *actual == id)
    );
    assert_eq!(fs::read_to_string(&state).unwrap(), format!("{id}\n"));

    fs::write(part, FIXTURE).unwrap();
    assert_recovered(&root.startup(), id);
    assert_eq!(fs::read_to_string(&state).unwrap(), "");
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
