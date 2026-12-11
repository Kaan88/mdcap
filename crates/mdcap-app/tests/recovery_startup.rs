//! The startup recovery role is driven headlessly, with only test-owned processes and libraries.
#![cfg(windows)]

use std::{
    fs,
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use mdcap::sys::{
    child::{Child as RecoveryChild, Job},
    recovery::StartupRecovery,
};
use mdcap_library::{
    CLIP_FILE, CopyDestination, RecordingStart, StartedRecording, start_recording,
};
use mdcap_model::{geom::Rect, ids::CaptureId, names::Fields};
use mdcap_proto::{
    args::RECOVER_RECORDINGS,
    recovery::{ACKNOWLEDGED, Event, OFFER_ACK_ARG},
};
use windows::Win32::{
    Foundation::{HANDLE, WAIT_OBJECT_0},
    System::Threading::WaitForSingleObject,
};

const FIXTURE: &[u8] =
    include_bytes!("../../mdcap-mux/tests/fixtures/no-pause-phase-521-56930bc.fragmented.mp4");
const TIMEOUT: Duration = Duration::from_secs(60);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(30);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[test]
fn controls_stop_notice_survives_until_tray_acknowledges() {
    let root = Library::new();
    let marker = root.path.join("controls-failsafe-notice");
    fs::write(&marker, b"controls-unavailable-stop\n").unwrap();
    assert!(
        root.run_startup(false)
            .contains(&Event::ControlsUnavailableStop)
    );
    assert!(marker.exists());
    assert!(root.startup().contains(&Event::ControlsUnavailableStop));
    assert!(!marker.exists());
    assert!(!root.startup().contains(&Event::ControlsUnavailableStop));
}

#[test]
fn unrelated_controls_marker_is_not_removed_or_reported_and_offers_are_acknowledged() {
    for directory in [false, true] {
        let root = Library::new();
        let marker = root.path.join("controls-failsafe-notice");
        if directory {
            fs::create_dir(&marker).unwrap();
        } else {
            fs::write(&marker, b"controls-unavailable-stop?").unwrap();
        }
        let recording = take(&root.path, FIXTURE);
        let id = recording.id;
        recording.release();
        let events = root.startup();
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::Recovered(found, _) if *found == id))
        );
        assert!(!events.contains(&Event::ControlsUnavailableStop));
        assert!(marker.exists());
        assert!(root.startup().is_empty());
    }
}

#[test]
fn locked_controls_notice_does_not_prevent_offer_acknowledgement() {
    use std::os::windows::fs::OpenOptionsExt;
    let root = Library::new();
    let marker = root.path.join("controls-failsafe-notice");
    fs::write(&marker, b"controls-unavailable-stop\n").unwrap();
    let locked = fs::OpenOptions::new()
        .read(true)
        .share_mode(1 | 2)
        .open(&marker)
        .unwrap();
    let recording = take(&root.path, FIXTURE);
    let id = recording.id;
    recording.release();
    let first = root.startup();
    assert!(
        first
            .iter()
            .any(|event| matches!(event, Event::Recovered(found, _) if *found == id))
    );
    assert!(first.contains(&Event::ControlsUnavailableStop));
    assert!(first.iter().any(|event| matches!(event, Event::Diagnostic(detail) if detail.contains("could not remove controls notice"))));
    assert!(marker.exists());
    drop(locked);
    let second = root.startup();
    assert_eq!(second, vec![Event::ControlsUnavailableStop]);
    assert!(!marker.exists());
}

struct Library {
    path: PathBuf,
    instance: String,
    job: Arc<Job>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StartupInput {
    Acknowledge,
    Closed,
    Legacy,
}

impl Library {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let instance = format!(
            "r14e-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(&instance);
        fs::create_dir(&path).unwrap_or_else(|error| panic!("create {}: {error}", path.display()));
        Self {
            path,
            instance,
            job: Arc::new(Job::new_fixture().unwrap()),
        }
    }

    fn startup(&self) -> Vec<Event> {
        self.run_startup(true)
    }

    fn run_startup(&self, acknowledge: bool) -> Vec<Event> {
        self.startup_with_input(if acknowledge {
            StartupInput::Acknowledge
        } else {
            StartupInput::Closed
        })
    }

    fn startup_with_input(&self, input: StartupInput) -> Vec<Event> {
        let mut args = vec![RECOVER_RECORDINGS];
        if input != StartupInput::Legacy {
            args.push(OFFER_ACK_ARG);
        }
        args.extend([
            "--instance",
            &self.instance,
            "--library",
            self.path.to_str().unwrap(),
        ]);
        // Keep the legacy watchdog shorter than the acknowledgement timeout.
        let timeout = if input == StartupInput::Legacy {
            Duration::from_secs(20)
        } else {
            TIMEOUT
        };
        let deadline = Instant::now() + timeout;
        let mut child = RecoveryChild::start_recovery_fixture(
            Path::new(env!("CARGO_BIN_EXE_mdcap-app")),
            &self.job,
            &args,
            input != StartupInput::Closed,
        )
        .unwrap();
        let mut events = Vec::new();
        let mut acknowledged = false;
        loop {
            let exited = child.has_exited();
            let lines = if exited {
                child.drain_now()
            } else if child.read_ready() {
                child.collect()
            } else {
                Vec::new()
            };
            for line in lines {
                match Event::decode(&line).unwrap() {
                    Event::OfferReady if input == StartupInput::Acknowledge => {
                        // The single acknowledgement fits in the empty stdin pipe.
                        assert!(
                            !acknowledged,
                            "startup helper requested a second acknowledgement"
                        );
                        child.write(ACKNOWLEDGED).unwrap();
                        acknowledged = true;
                    }
                    Event::OfferReady if input == StartupInput::Closed => {}
                    event => events.push(event),
                }
            }
            if exited {
                assert_eq!(child.exit_code(), 0, "{events:?}");
                return events;
            }
            if Instant::now() >= deadline {
                child.kill();
                panic!("startup helper timed out: {events:?}");
            }
            thread::sleep(Duration::from_millis(5));
        }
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
            if let Some(status) = recorder.0.try_wait().unwrap() {
                panic!("recorder fixture exited before readiness: {status}");
            }
            assert!(
                Instant::now() < deadline,
                "recorder fixture readiness timed out"
            );
            thread::sleep(Duration::from_millis(10));
        }
        recorder
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        // On failure a resident launch thread can still be about to start a process.
        // Its job reference keeps the fixture isolated until that launch has returned.
        if thread::panicking() && Arc::strong_count(&self.job) != 1 {
            return;
        }
        let result = self
            .job
            .wait_for_fixture_exit(Instant::now() + CLEANUP_TIMEOUT);
        if !matches!(result, Ok(true)) {
            if !thread::panicking() {
                panic!(
                    "startup processes still using {}: {result:?}",
                    self.path.display()
                );
            }
            return;
        }
        if let Err(error) = fs::remove_dir_all(&self.path)
            && !thread::panicking()
        {
            panic!("remove {}: {error}", self.path.display());
        }
    }
}

struct Recorder(Child);

impl Drop for Recorder {
    fn drop(&mut self) {
        let kill = self.0.kill();
        // SAFETY: Child owns a waitable process handle throughout this call.
        let result = unsafe {
            WaitForSingleObject(
                HANDLE(self.0.as_raw_handle()),
                CLEANUP_TIMEOUT.as_millis() as u32,
            )
        };
        if result != WAIT_OBJECT_0 && !thread::panicking() {
            panic!("recorder fixture did not exit: {kill:?}, {result:?}");
        }
    }
}

fn take(root: &Path, bytes: &[u8]) -> StartedRecording {
    take_at(root, bytes, 10)
}

#[test]
fn a_legacy_resident_can_keep_stdin_open_without_waiting_or_consuming_offers() {
    let root = Library::new();
    let take = take(&root.path, FIXTURE);
    let id = take.id;
    take.release();
    for _ in 0..2 {
        assert!(
            root.startup_with_input(StartupInput::Legacy)
                .iter()
                .all(|event| matches!(event, Event::Diagnostic(_)))
        );
        assert_eq!(
            mdcap_library::pending_recovery_offers(&root.path).unwrap()[0].0,
            id
        );
    }
}

fn take_at(root: &Path, bytes: &[u8], time_ms: u64) -> StartedRecording {
    take_with_copy(root, bytes, time_ms, "")
}

fn take_with_copy(root: &Path, bytes: &[u8], time_ms: u64, decision: &str) -> StartedRecording {
    let take = start_recording(
        root,
        &RecordingStart {
            time_ms,
            fields: Fields {
                year: 2026,
                month: 12,
                day: 10,
                ..Fields::default()
            },
            region: Rect::new(0, 0, 1280, 720),
            source: "wgc",
            extra_meta: decision,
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
        assert!(worker.standby_ready(app, &root.job).unwrap());
        assert_eq!(worker.wait_handles().count(), 1);
        assert!(!worker.standby_ready(app, &root.job).unwrap());
        let deadline = Instant::now() + TIMEOUT;
        let mut offered = false;
        loop {
            let mut update = worker.poll();
            assert!(update.log.is_empty(), "{:?}", update.log);
            if update.ready {
                let offer = update.offer(None);
                assert!(
                    matches!(offer.unwrap().clips.as_slice(), [(actual, label)] if *actual == id && label.len() == 19)
                );
                offered = true;
                assert!(update.offer(None).is_none());
                worker.acknowledge().unwrap();
            }
            if let Some(exit) = update.exit {
                assert_eq!(exit, 0);
                assert_eq!(offered, expect_offer);
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(worker.wait_handles().count(), 0);
    }
}

#[test]
fn replayed_recovery_spawns_a_detached_completion_that_exports() {
    let root = Library::new();
    let copy = CopyDestination::decide(root.path.join("exports"), "confirmed-{n}".into()).unwrap();
    let take = take_with_copy(&root.path, FIXTURE, 10, &copy.record());
    let id = take.id;
    take.release();
    // Simulate a startup that recovered the clip and exited before handing it off.
    mdcap_library::recover_startup_recordings(&root.path, &mdcap_library::SystemFreeSpace, TIMEOUT)
        .unwrap();
    assert_eq!(
        mdcap_library::pending_recovery_offers(&root.path).unwrap()[0].0,
        id
    );
    // The folder was made when the take's copy was decided; nothing is in it yet.
    assert_eq!(
        std::fs::read_dir(root.path.join("exports"))
            .unwrap()
            .count(),
        0
    );

    // The real helper calls completion::spawn and immediately drops the process handle.
    assert_recovered(&root.startup(), id);
    assert_detached_export(&root, id);
}

#[test]
fn startup_retries_a_finished_recording_with_only_a_journal_obligation() {
    let root = Library::new();
    let copy = CopyDestination::decide(root.path.join("exports"), "confirmed-{n}".into()).unwrap();
    let take = take_with_copy(&root.path, FIXTURE, 10, &copy.record());
    let id = take.id;
    let close = mdcap_library::CloseReport {
        status: mdcap_library::RecFileStatus::default(),
        finished: true,
    };
    let finished =
        mdcap_library::finish_recording(&root.path, take, &close, &mdcap_library::SystemFreeSpace)
            .unwrap()
            .unwrap();
    // No mutable copy receipt exists until completion starts.
    assert!(
        !finished
            .path
            .with_file_name(mdcap_library::PENDING)
            .exists()
    );
    assert!(
        mdcap_library::pending_recovery_offers(&root.path)
            .unwrap()
            .is_empty()
    );
    assert!(root.startup().is_empty());
    assert_detached_export(&root, id);
}

#[test]
fn recovery_keeps_missing_and_disabled_copy_decisions_inside_the_library() {
    for decision in ["", "folder-copy=off\n"] {
        let root = Library::new();
        let take = take_with_copy(&root.path, FIXTURE, 10, decision);
        let id = take.id;
        take.release();
        assert_recovered(&root.startup(), id);
        assert!(
            !mdcap_library::pending_completions(&root.path)
                .unwrap()
                .iter()
                .any(|pending| pending.export)
        );
        assert!(!root.path.join("exports").exists());
    }
}

fn assert_detached_export(root: &Library, id: CaptureId) {
    let deadline = Instant::now() + TIMEOUT;
    let destination = root.path.join("exports");
    loop {
        let log = fs::read_to_string(root.path.join("journal.txt")).unwrap();
        if let Some(copy) =
            log.lines()
                .find_map(|line| match mdcap_model::journal::decode_line(line) {
                    Ok(mdcap_model::journal::Record::Exported {
                        id: found, path, ..
                    }) if found == id => Some(PathBuf::from(path)),
                    _ => None,
                })
        {
            assert_eq!(copy.parent(), Some(destination.as_path()));
            let clip = mdcap_library::recording_clip(&root.path, id)
                .unwrap()
                .unwrap();
            assert_eq!(fs::read(copy).unwrap(), fs::read(clip).unwrap());
            break;
        }
        assert!(Instant::now() < deadline, "completion never exported {id}");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn startup_replays_offers_and_warnings_until_they_are_acknowledged() {
    let root = Library::new();
    let first = take(&root.path, FIXTURE);
    let first_id = first.id;
    first.release();
    let second = take(&root.path, FIXTURE);
    let second_id = second.id;
    second.release();
    let bad = take(&root.path, b"damaged header");
    let warning_id = bad.id;
    bad.release();

    let before_acceptance = root.run_startup(false);
    assert!(
        matches!(before_acceptance.as_slice(), [Event::Recovered(newer, _), Event::Recovered(older, _), Event::Unrecoverable { id, .. }]
        if *newer == second_id && *older == first_id && *id == warning_id)
    );
    assert_eq!(root.run_startup(false), before_acceptance);
    assert_eq!(root.startup(), before_acceptance);
    assert!(root.startup().is_empty());
}

#[test]
fn startup_labels_use_journal_time_when_the_clock_moves_back() {
    let root = Library::new();
    let early = take_at(&root.path, FIXTURE, 65_000);
    early.release();
    let later = take_at(&root.path, FIXTURE, 10);
    let id = later.id;
    assert_eq!(id.time_ms(), 65_000);
    later.release();

    let events = root.startup();
    let time = mdcap_library::local_fields(10).unwrap();
    let expected = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        time.year, time.month, time.day, time.hour, time.minute, time.second
    );
    assert!(
        matches!(&events[0], Event::Recovered(found, label) if *found == id && *label == expected)
    );
}

#[test]
fn notice_lock_contention_is_reported_and_the_next_pass_offers_the_warning() {
    let root = Library::new();
    let bad = take(&root.path, b"damaged header");
    let id = bad.id;
    bad.release();
    let lock = fs::File::create(root.path.join("recording-recovery-notices.lock")).unwrap();
    lock.lock().unwrap();
    assert!(
        matches!(root.startup().as_slice(), [Event::Diagnostic(detail)] if detail.contains("notice state is busy"))
    );
    drop(lock);
    assert!(
        matches!(root.startup().as_slice(), [Event::Unrecoverable { id: seen, .. }] if *seen == id)
    );
    assert!(root.startup().is_empty());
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
