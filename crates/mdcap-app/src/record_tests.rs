use super::*;
use mdcap_library::StartedRecording;
use mdcap_model::{
    geom::Rect,
    recording::{Options, Reason},
};
use mdcap_proto::recording::{
    AttemptId, Command, ControlError, DesiredState, Request, RequestId, Selection, Status,
    encode_request, recorder_names,
};
use std::cell::Cell;
use std::io::{BufRead, BufReader, Read};
use std::sync::atomic::{AtomicU32, Ordering};

struct FakeWorker {
    root: PathBuf,
    lease: Option<StartedRecording>,
}

impl Effects for FakeWorker {
    fn dispatch(&mut self, _: Selection, effect: Effect) -> Dispatch {
        Dispatch::Done(match effect {
            Effect::PrepareTarget(_) => Some(WorkerEvent::TargetReady),
            Effect::Reserve { options, .. } => Some(
                match video::reserve(
                    &self.root,
                    Some((1234, 5678)),
                    Rect::new(0, 0, 1, 1),
                    options,
                    mdcap_capture::Source::default(),
                ) {
                    Ok(lease) => {
                        let id = lease.id;
                        self.lease = Some(lease);
                        WorkerEvent::Reserved(id)
                    }
                    Err(reason) => WorkerEvent::ReservationFailed(reason),
                },
            ),
            Effect::PrepareMedia(_) => Some(WorkerEvent::StartReady),
            Effect::Stop => Some(WorkerEvent::Drained),
            Effect::Finalize => Some(WorkerEvent::Failed(Reason::Diagnostic {
                operation: "finish".into(),
                detail: "test worker has no media".into(),
                code: None,
            })),
            Effect::Discard | Effect::DiscardEmpty => Some(WorkerEvent::Discarded),
            _ => None,
        })
    }
}

impl Host<FakeWorker> {
    fn lease(&self) -> Option<&StartedRecording> {
        self.worker.lease.as_ref()
    }
}

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn scratch() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "mdcap-record-test-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// Every file under `dir`, relative.
fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_owned()];
    while let Some(next) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path.clone());
            }
            out.push(path.strip_prefix(dir).unwrap().to_owned());
        }
    }
    out
}

struct TestClient {
    id: ClientId,
    nonce: u128,
    sequence: u64,
    session: Option<SessionToken>,
}

const ATTEMPT: AttemptId = AttemptId(4);
const SELECTION: Selection = Selection {
    attempt: ATTEMPT,
    generation: 1,
};

impl TestClient {
    fn new(id: ClientId) -> Self {
        Self {
            id,
            nonce: u128::from(id) * 1000 + 7,
            sequence: 0,
            session: None,
        }
    }

    fn request(&mut self, command: Command) -> Request {
        self.sequence += 1;
        Request {
            session: if matches!(command, Command::Snapshot | Command::Watch) {
                None
            } else {
                self.session
            },
            id: RequestId {
                client: self.id,
                session_nonce: self.nonce,
                sequence: self.sequence,
            },
            command,
        }
    }

    fn line(&mut self, command: Command) -> String {
        encode_request(&self.request(command)).unwrap()
    }
}

/// Send a request and return the reply's result and status, and every output.
fn send<W: Effects>(
    host: &mut Host<W>,
    client: &mut TestClient,
    command: Command,
) -> (Result<(), ControlError>, Status, Vec<Out>) {
    let line = client.line(command);
    resend(host, client, &line)
}

fn resend<W: Effects>(
    host: &mut Host<W>,
    client: &mut TestClient,
    line: &str,
) -> (Result<(), ControlError>, Status, Vec<Out>) {
    let out = host.frame(client.id, line.as_bytes(), Instant::now(), || {
        Some((123, 456))
    });
    let Out::To {
        client: to,
        line: reply,
        has_status: true,
    } = &out[0]
    else {
        panic!("first output is the reply")
    };
    assert_eq!(*to, client.id);
    let FromRecorder::Reply(reply) = FromRecorder::decode(reply).unwrap() else {
        panic!("a reply")
    };
    client.session = Some(reply.status.session);
    (reply.result, reply.status, out)
}

fn host(root: &Path) -> Host<FakeWorker> {
    Host::new(
        SessionToken(99),
        FakeWorker {
            root: root.to_owned(),
            lease: None,
        },
        Instant::now(),
    )
}

fn arm(host: &mut Host<FakeWorker>, client: &mut TestClient) {
    let _ = send(host, client, Command::Snapshot);
    let (result, status, _) = send(
        host,
        client,
        Command::Arm {
            attempt: ATTEMPT,
            monitor: 1,
        },
    );
    assert_eq!(result, Ok(()));
    assert_eq!(status.phase, Phase::Arming);
    // The fake target worker is ready at once.
    assert_eq!(host.recorder().status().phase, Phase::Armed);
}

fn accept(host: &mut Host<FakeWorker>, client: &mut TestClient) -> String {
    let line = client.line(Command::Accept {
        selection: SELECTION,
        options: Options::default(),
    });
    let (result, _, _) = resend(host, client, &line);
    assert_eq!(result, Ok(()));
    line
}

#[test]
fn failed_controls_stop_after_grace_unless_a_tray_attaches() {
    for attach in [false, true] {
        let root = scratch();
        let mut host = host(&root);
        host.connected(1);
        let mut picker = TestClient::new(1);
        arm(&mut host, &mut picker);
        accept(&mut host, &mut picker);
        assert_eq!(host.recorder().status().phase, Phase::Running);
        let now = Instant::now();
        // Temporary hiding emits no Unavailable event, so it cannot start the grace period.
        host.tick(now + CONTROLS_GRACE + CONTROLS_GRACE, |_| true);
        assert_eq!(host.recorder().status().phase, Phase::Running);
        host.local(ui::Action::Unavailable);
        host.tick(now, |_| true);
        host.tick(now + CONTROLS_GRACE - Duration::from_millis(1), |_| true);
        assert_eq!(host.recorder().status().phase, Phase::Running);
        if attach {
            host.connected(2);
            let mut tray = TestClient::new(2);
            assert!(send(&mut host, &mut tray, Command::Watch).0.is_ok());
        }
        host.tick(now + CONTROLS_GRACE, |_| true);
        assert_eq!(host.recorder().status().phase == Phase::Running, attach);
        if !attach {
            assert_eq!(
                host.recorder().status().reason,
                Some(Reason::Diagnostic {
                    operation: "finish".into(),
                    detail: "test worker has no media".into(),
                    code: None,
                })
            );
        }
        drop(host);
        let _ = std::fs::remove_dir_all(root);
    }
}

#[test]
fn watch_never_injects_a_previous_recorders_stop_reason() {
    let root = scratch();
    let mut host = host(&root);
    host.connected(2);
    let mut tray = TestClient::new(2);
    let (result, status, _) = send(&mut host, &mut tray, Command::Watch);
    assert_eq!(result, Ok(()));
    assert_eq!(status.reason, None);
    assert_eq!(send(&mut host, &mut tray, Command::Watch).1.reason, None);
    let mut picker = TestClient::new(1);
    host.connected(1);
    arm(&mut host, &mut picker);
    accept(&mut host, &mut picker);
    host.recorder
        .worker(SELECTION, WorkerEvent::DiskLow { free_bytes: 1 })
        .unwrap();
    assert_eq!(
        send(&mut host, &mut tray, Command::Watch).1.reason,
        Some(Reason::DiskLow { free_bytes: 1 })
    );
    drop(host);
    let _ = std::fs::remove_dir_all(root);
}

/// The phase in a status push.
fn pushed_phase(line: &str) -> Phase {
    let FromRecorder::Status(status) = FromRecorder::decode(line).unwrap() else {
        panic!("a status push")
    };
    status.phase
}

#[test]
fn arm_then_cancel_leaves_no_artifact() {
    let root = scratch();
    let mut host = host(&root);
    host.connected(1);
    let mut client = TestClient::new(1);
    arm(&mut host, &mut client);
    let (result, _, out) = send(&mut host, &mut client, Command::Cancel { attempt: ATTEMPT });
    assert_eq!(result, Ok(()));
    assert_eq!(host.recorder().status().phase, Phase::Cancelled);
    assert!(host.lease().is_none());
    assert!(files(&root).is_empty(), "{:?}", files(&root));
    assert!(
        matches!(&out[1..], [Out::Others(1, line)] if pushed_phase(line) == Phase::Cancelled),
        "{out:?}"
    );
    // A duplicate cancel is harmless.
    let (result, _, _) = send(&mut host, &mut client, Command::Cancel { attempt: ATTEMPT });
    assert_eq!(result, Ok(()));
    assert!(!host.should_exit(Instant::now()));
    host.disconnected(1, Instant::now());
    assert!(host.should_exit(Instant::now()));
}

#[test]
fn accept_reserves_exactly_one_id_and_holds_the_lease() {
    let root = scratch();
    let mut host = host(&root);
    host.connected(1);
    let mut client = TestClient::new(1);
    arm(&mut host, &mut client);
    let line = accept(&mut host, &mut client);
    let status = host.recorder().status().clone();
    assert_eq!(status.phase, Phase::Running, "{:?}", status.reason);
    let id = status.capture_id.expect("reserved");
    let lease = host.lease().expect("lease held");
    assert_eq!(lease.id, id);
    assert!(lease.marker.exists());
    let before = files(&root);
    let meta = before
        .iter()
        .find(|path| path.extension().is_some_and(|e| e == "meta" || e == "txt"))
        .map(|path| std::fs::read_to_string(root.join(path)).unwrap_or_default());
    let all: String = before
        .iter()
        .filter(|path| root.join(path).is_file())
        .map(|path| std::fs::read_to_string(root.join(path)).unwrap_or_default())
        .collect();
    assert!(
        all.contains("recorder_pid=1234") && all.contains("recorder_created=5678"),
        "{meta:?}"
    );

    // The same request again replays its result; a new accept with the same options too.
    let (result, _, _) = resend(&mut host, &mut client, &line);
    assert_eq!(result, Ok(()));
    let (result, _, _) = send(
        &mut host,
        &mut client,
        Command::Accept {
            selection: SELECTION,
            options: Options::default(),
        },
    );
    assert_eq!(result, Ok(()));
    // The same sequence with another command conflicts.
    let mut other = client.request(Command::Cancel { attempt: ATTEMPT });
    other.id.sequence = client.sequence - 1;
    let (result, _, _) = resend(&mut host, &mut client, &encode_request(&other).unwrap());
    assert_eq!(result, Err(ControlError::ConflictingRequest));
    assert_eq!(files(&root), before);
    assert_eq!(host.recorder().status().capture_id, Some(id));
    let folders = std::fs::read_dir(&root)
        .unwrap()
        .flatten()
        .filter(|e| e.path().is_dir() && e.file_name() != "tmp")
        .count();
    assert_eq!(folders, 1);
}

#[test]
fn late_cancel_cannot_erase_an_accepted_take() {
    let root = scratch();
    let mut host = host(&root);
    host.connected(1);
    let mut client = TestClient::new(1);
    arm(&mut host, &mut client);
    accept(&mut host, &mut client);
    let before = files(&root);
    let (result, status, _) = send(&mut host, &mut client, Command::Cancel { attempt: ATTEMPT });
    assert_eq!(result, Err(ControlError::IllegalTransition));
    assert_eq!(status.phase, Phase::Running);
    assert!(status.capture_id.is_some());
    assert_eq!(files(&root), before);
    assert!(host.lease().is_some());
}

#[test]
fn a_new_client_reattaches_with_a_snapshot_and_controls_still_work() {
    let root = scratch();
    let mut host = host(&root);
    host.connected(1);
    let mut tray = TestClient::new(1);
    arm(&mut host, &mut tray);
    accept(&mut host, &mut tray);
    // The tray dies; a new tray connects.
    let now = Instant::now();
    host.disconnected(1, now);
    assert!(
        !host.should_exit(now + IDLE_EXIT + ABANDON),
        "a running recording outlives its tray"
    );
    assert!(host.tick(now + IDLE_EXIT + ABANDON, |_| false).is_empty());
    host.connected(2);
    let mut again = TestClient::new(2);
    let (result, status, _) = send(&mut host, &mut again, Command::Snapshot);
    assert_eq!(result, Ok(()));
    assert_eq!(status, *host.recorder().status());
    assert_eq!(status.phase, Phase::Running);
    let (result, _, _) = send(
        &mut host,
        &mut again,
        Command::SetDesired {
            selection: SELECTION,
            desired: DesiredState::Paused,
        },
    );
    assert_eq!(result, Ok(()));
    assert_eq!(host.recorder().status().phase, Phase::Paused);
    // Stop: the fake pipeline drains and, having no media, reports a failure; the take and
    // its lease stay for R3a and recovery.
    let (result, _, out) = send(
        &mut host,
        &mut again,
        Command::SetDesired {
            selection: SELECTION,
            desired: DesiredState::Stopped,
        },
    );
    assert_eq!(result, Ok(()));
    assert_eq!(host.recorder().status().phase, Phase::Failed);
    assert!(matches!(out.last(), Some(Out::All(line)) if pushed_phase(line) == Phase::Failed));
    assert!(host.lease().is_some());
    // A duplicate stop is accepted.
    let (result, _, _) = send(
        &mut host,
        &mut again,
        Command::SetDesired {
            selection: SELECTION,
            desired: DesiredState::Stopped,
        },
    );
    assert_eq!(result, Ok(()));
}

#[test]
fn local_controls_cancel_confirmation_and_stop_without_a_client() {
    let root = scratch();
    let mut host = host(&root);
    host.connected(1);
    let mut client = TestClient::new(1);
    arm(&mut host, &mut client);
    accept(&mut host, &mut client);
    host.disconnected(1, Instant::now());
    host.local(ui::Action::Discard);
    assert!(host.recorder().status().discard_confirmation.is_some());
    let confirmation = host.recorder().status().discard_confirmation.unwrap();
    host.local(ui::Action::Answer(false, confirmation));
    assert_eq!(host.recorder().status().discard_confirmation, None);
    assert_eq!(host.recorder().status().phase, Phase::Running);
    host.local(ui::Action::Stop);
    // The fake worker reports a publication failure after its stop effect.
    assert_eq!(host.recorder().status().phase, Phase::Failed);
}

#[test]
fn local_confirm_discards_the_take() {
    let root = scratch();
    let mut host = host(&root);
    host.connected(1);
    let mut client = TestClient::new(1);
    arm(&mut host, &mut client);
    accept(&mut host, &mut client);
    host.local(ui::Action::Discard);
    let confirmation = host.recorder().status().discard_confirmation.unwrap();
    host.local(ui::Action::Answer(true, confirmation));
    assert_eq!(host.recorder().status().phase, Phase::Discarded);
}

#[test]
fn isolated_selftest_stops_accepted_take_when_picker_disappears() {
    let root = scratch();
    let mut host = host(&root);
    host.stop_on_picker_loss = true;
    host.connected(1);
    let mut client = TestClient::new(1);
    arm(&mut host, &mut client);
    accept(&mut host, &mut client);
    assert_eq!(host.recorder().status().phase, Phase::Running);
    host.disconnected(1, Instant::now());
    assert_ne!(host.recorder().status().phase, Phase::Running);
}

#[test]
fn controls_failure_survives_a_later_warning_and_wire_roundtrip() {
    let root = scratch();
    let mut host = host(&root);
    host.connected(1);
    let mut client = TestClient::new(1);
    arm(&mut host, &mut client);
    accept(&mut host, &mut client);
    host.local(ui::Action::Unavailable);
    host.worker_update(WorkerUpdate {
        selection: SELECTION,
        settled: false,
        minimized_at: None,
        event: Some(WorkerEvent::Warning(Some(Reason::Diagnostic {
            operation: "capture border".into(),
            detail: "denied".into(),
            code: None,
        }))),
    });
    let status = host.recorder().status().clone();
    assert!(status.controls_unavailable);
    assert!(
        matches!(&status.reason, Some(Reason::Diagnostic { operation, .. }) if operation == "capture border")
    );
    let encoded = FromRecorder::Status(status.clone()).encode().unwrap();
    assert_eq!(
        FromRecorder::decode(&encoded).unwrap(),
        FromRecorder::Status(status)
    );
}

#[test]
fn stale_local_confirmation_cannot_discard_a_new_prompt() {
    let root = scratch();
    let mut host = host(&root);
    host.connected(1);
    let mut client = TestClient::new(1);
    arm(&mut host, &mut client);
    accept(&mut host, &mut client);
    host.local(ui::Action::Discard);
    let old = host.recorder().status().discard_confirmation.unwrap();
    host.local(ui::Action::Answer(false, old));
    host.local(ui::Action::Discard);
    let current = host.recorder().status().discard_confirmation.unwrap();
    assert_ne!(old, current);
    host.local(ui::Action::Answer(true, old));
    assert_eq!(host.recorder().status().discard_confirmation, Some(current));
    assert_eq!(host.recorder().status().phase, Phase::Running);
}

#[test]
fn repeated_arm_does_not_replace_the_retargeted_frame() {
    use mdcap_model::recording::Target;
    let root = scratch();
    let mut host = host(&root);
    host.connected(1);
    let mut client = TestClient::new(1);
    arm(&mut host, &mut client);
    let target = Target::Region {
        display: 1,
        rect: Rect::new(10, 20, 300, 200),
    };
    let selection = Selection {
        attempt: ATTEMPT,
        generation: 2,
    };
    assert_eq!(
        send(
            &mut host,
            &mut client,
            Command::Retarget { selection, target }
        )
        .0,
        Ok(())
    );
    assert_eq!(
        send(
            &mut host,
            &mut client,
            Command::Arm {
                attempt: ATTEMPT,
                monitor: 1
            }
        )
        .0,
        Ok(())
    );
    assert_eq!(host.recorder.target(), Some(target));
}

#[test]
fn a_change_by_one_client_is_pushed_to_the_others() {
    let root = scratch();
    let mut host = host(&root);
    host.connected(1);
    host.connected(2);
    let mut first = TestClient::new(1);
    let mut second = TestClient::new(2);
    arm(&mut host, &mut first);
    accept(&mut host, &mut first);
    let _ = send(&mut host, &mut second, Command::Snapshot);
    let (result, _, out) = send(
        &mut host,
        &mut first,
        Command::SetDesired {
            selection: SELECTION,
            desired: DesiredState::Paused,
        },
    );
    assert_eq!(result, Ok(()));
    // The requester has its reply; everyone else gets the Paused status.
    assert!(
        matches!(&out[..], [Out::To { client: 1, .. }, Out::Others(1, line)] if pushed_phase(line) == Phase::Paused),
        "{out:?}"
    );
}

#[test]
fn picker_disconnect_cancels_while_the_tray_is_attached() {
    let root = scratch();
    let mut host = host(&root);
    host.connected(1);
    host.connected(2);
    arm(&mut host, &mut TestClient::new(1));
    let now = Instant::now();
    assert!(host.disconnected(2, now).is_empty());
    host.connected(3);
    let out = host.disconnected(1, now);
    assert!(matches!(&out[..], [Out::All(line)] if pushed_phase(line) == Phase::Cancelled));
    assert!(!host.should_exit(now));
    assert!(files(&root).is_empty());
    host.disconnected(3, now);
    assert!(host.should_exit(now));
}

#[test]
fn terminal_recorder_exits_with_only_passive_watchers() {
    let mut host = host(&scratch());
    host.connected(1);
    host.connected(2);
    let mut picker = TestClient::new(1);
    let mut watcher = TestClient::new(2);
    arm(&mut host, &mut picker);
    let (result, _, _) = send(&mut host, &mut watcher, Command::Watch);
    assert_eq!(result, Ok(()));
    let (_, _, out) = send(&mut host, &mut picker, Command::Cancel { attempt: ATTEMPT });
    assert!(out.iter().any(
        |item| matches!(item, Out::Others(1, line) if pushed_phase(line) == Phase::Cancelled)
    ));
    let now = Instant::now();
    assert!(!host.should_exit(now));
    host.disconnected(1, now);
    assert!(host.should_exit(now));
}

#[test]
fn watcher_stop_remains_passive_until_terminal_workers_settle() {
    let mut host = host(&scratch());
    host.connected(1);
    let mut picker = TestClient::new(1);
    arm(&mut host, &mut picker);
    accept(&mut host, &mut picker);
    host.disconnected(1, Instant::now());
    host.connected(2);
    let mut watcher = TestClient::new(2);
    assert_eq!(send(&mut host, &mut watcher, Command::Watch).0, Ok(()));
    let (result, _, _) = send(
        &mut host,
        &mut watcher,
        Command::SetDesired {
            selection: SELECTION,
            desired: DesiredState::Stopped,
        },
    );
    assert_eq!(result, Ok(()));
    assert!(host.watchers.contains(&2));
    assert!(matches!(
        host.recorder().status().phase,
        Phase::Finished | Phase::Failed
    ));
    assert!(host.should_exit(Instant::now()));
}

#[test]
fn passive_watcher_waits_for_pending_terminal_worker() {
    struct DeferredQuiesce(FakeWorker);
    impl Effects for DeferredQuiesce {
        fn dispatch(&mut self, selection: Selection, effect: Effect) -> Dispatch {
            if effect == Effect::Quiesce {
                Dispatch::Pending
            } else {
                self.0.dispatch(selection, effect)
            }
        }
    }
    let worker = DeferredQuiesce(FakeWorker {
        root: scratch(),
        lease: None,
    });
    let mut host = Host::new(SessionToken(1), worker, Instant::now());
    host.connected(1);
    let mut picker = TestClient::new(1);
    assert_eq!(send(&mut host, &mut picker, Command::Snapshot).0, Ok(()));
    assert_eq!(
        send(
            &mut host,
            &mut picker,
            Command::Arm {
                attempt: ATTEMPT,
                monitor: 1
            }
        )
        .0,
        Ok(())
    );
    assert_eq!(
        send(
            &mut host,
            &mut picker,
            Command::Accept {
                selection: SELECTION,
                options: Options::default()
            }
        )
        .0,
        Ok(())
    );
    host.disconnected(1, Instant::now());
    host.connected(2);
    let mut watcher = TestClient::new(2);
    assert_eq!(send(&mut host, &mut watcher, Command::Watch).0, Ok(()));
    assert_eq!(
        send(
            &mut host,
            &mut watcher,
            Command::SetDesired {
                selection: SELECTION,
                desired: DesiredState::Stopped
            }
        )
        .0,
        Ok(())
    );
    assert_eq!(host.recorder().status().phase, Phase::Failed);
    assert!(host.watchers.contains(&2));
    assert_eq!(host.pending, 1);
    assert!(!host.should_exit(Instant::now()));
    host.worker_update(WorkerUpdate {
        selection: SELECTION,
        event: None,
        settled: true,
        minimized_at: None,
    });
    assert_eq!(host.pending, 0);
    assert!(host.should_exit(Instant::now()));
}

#[test]
fn watcher_cancel_is_passive_but_arm_makes_it_active() {
    let mut host = host(&scratch());
    host.connected(1);
    host.connected(2);
    let mut picker = TestClient::new(1);
    let mut watcher = TestClient::new(2);
    arm(&mut host, &mut picker);
    assert_eq!(send(&mut host, &mut watcher, Command::Watch).0, Ok(()));
    assert_eq!(
        send(
            &mut host,
            &mut watcher,
            Command::Cancel { attempt: ATTEMPT }
        )
        .0,
        Ok(())
    );
    assert!(host.watchers.contains(&2));
    host.disconnected(1, Instant::now());
    assert!(host.should_exit(Instant::now()));

    let mut host = self::host(&scratch());
    host.connected(3);
    let mut client = TestClient::new(3);
    assert_eq!(send(&mut host, &mut client, Command::Watch).0, Ok(()));
    arm(&mut host, &mut client);
    assert!(!host.watchers.contains(&3));
}

#[test]
fn tick_cancels_if_the_picker_process_exits_with_the_connection_still_open() {
    let mut host = host(&scratch());
    host.connected(1);
    host.connected(2);
    arm(&mut host, &mut TestClient::new(1));
    let now = Instant::now();
    assert!(host.tick(now, |_| true).is_empty());
    let out = host.tick(now, |identity| {
        assert_eq!(identity, (123, 456));
        false
    });
    assert!(matches!(&out[..], [Out::All(line)] if pushed_phase(line) == Phase::Cancelled));
}

#[test]
fn abandonment_timeout_applies_even_with_clients_connected() {
    let mut host = host(&scratch());
    host.connected(1);
    host.connected(2);
    let mut picker = TestClient::new(1);
    let _ = send(&mut host, &mut picker, Command::Snapshot);
    let now = Instant::now();
    let line = picker.line(Command::Arm {
        attempt: ATTEMPT,
        monitor: 1,
    });
    host.frame(1, line.as_bytes(), now, || None);
    assert!(host.tick(now + ABANDON / 2, |_| true).is_empty());
    let out = host.tick(now + ABANDON, |_| true);
    assert!(matches!(&out[..], [Out::All(line)] if pushed_phase(line) == Phase::Cancelled));
    assert!(!host.should_exit(now + ABANDON));
}

#[test]
fn picker_frames_refresh_the_abandonment_deadline() {
    let mut host = host(&scratch());
    host.connected(1);
    let mut picker = TestClient::new(1);
    let _ = send(&mut host, &mut picker, Command::Snapshot);
    let now = Instant::now();
    let arm = picker.line(Command::Arm {
        attempt: ATTEMPT,
        monitor: 1,
    });
    host.frame(1, arm.as_bytes(), now, || None);
    let heartbeat = picker.line(Command::Snapshot);
    host.frame(1, heartbeat.as_bytes(), now + ABANDON / 2, || None);
    assert!(host.tick(now + ABANDON, |_| true).is_empty());
    let out = host.tick(now + ABANDON + ABANDON / 2, |_| true);
    assert!(matches!(&out[..], [Out::All(line)] if pushed_phase(line) == Phase::Cancelled));
}

#[test]
fn queued_frame_from_a_dropped_client_cannot_accept() {
    let root = scratch();
    let mut host = host(&root);
    host.connected(1);
    host.connected(2);
    arm(&mut host, &mut TestClient::new(1));
    let mut dropped = TestClient::new(2);
    let _ = send(&mut host, &mut dropped, Command::Snapshot);
    let line = dropped.line(Command::Accept {
        selection: SELECTION,
        options: Options::default(),
    });
    let now = Instant::now();
    host.disconnected(2, now);
    assert!(host.frame(2, line.as_bytes(), now, || None).is_empty());
    assert_eq!(host.recorder().status().phase, Phase::Armed);
    assert!(files(&root).is_empty());
}

#[test]
fn an_idle_recorder_exits_only_after_the_idle_time() {
    let start = Instant::now();
    let host = Host::new(
        SessionToken(1),
        FakeWorker {
            root: scratch(),
            lease: None,
        },
        start,
    );
    assert!(!host.should_exit(start + IDLE_EXIT / 2));
    assert!(host.should_exit(start + IDLE_EXIT));
}

#[test]
fn passive_watcher_does_not_keep_an_idle_recorder_alive() {
    let start = Instant::now();
    let mut host = Host::new(
        SessionToken(1),
        FakeWorker {
            root: scratch(),
            lease: None,
        },
        start,
    );
    host.connected(1);
    let mut watcher = TestClient::new(1);
    let line = watcher.line(Command::Watch);
    let out = host.frame(1, line.as_bytes(), start, || None);
    assert!(matches!(&out[..], [Out::To { .. }]));
    assert!(!host.should_exit(start + IDLE_EXIT / 2));
    assert!(host.should_exit(start + IDLE_EXIT));
    host.connected(2);
    assert!(!host.should_exit(start + IDLE_EXIT * 2));
    host.disconnected(2, start + IDLE_EXIT * 2);
    assert!(!host.should_exit(start + IDLE_EXIT * 2));
    assert!(host.should_exit(start + IDLE_EXIT * 3));
}

#[test]
fn failed_recorder_waits_for_quiesce_after_client_leaves() {
    #[derive(Default)]
    struct Deferred(Vec<Effect>);
    impl Effects for Deferred {
        fn dispatch(&mut self, _: Selection, effect: Effect) -> Dispatch {
            self.0.push(effect);
            Dispatch::Pending
        }
    }

    let now = Instant::now();
    let mut host = Host::new(SessionToken(1), Deferred::default(), now);
    host.connected(1);
    let mut client = TestClient::new(1);
    assert_eq!(send(&mut host, &mut client, Command::Snapshot).0, Ok(()));
    let (result, _, _) = send(
        &mut host,
        &mut client,
        Command::Arm {
            attempt: ATTEMPT,
            monitor: 1,
        },
    );
    assert_eq!(result, Ok(()));
    let update = |event, settled| WorkerUpdate {
        selection: SELECTION,
        event,
        settled,
        minimized_at: None,
    };
    host.worker_update(update(Some(WorkerEvent::TargetReady), true));
    let (result, _, _) = send(
        &mut host,
        &mut client,
        Command::Accept {
            selection: SELECTION,
            options: Options::default(),
        },
    );
    assert_eq!(result, Ok(()));
    host.worker_update(update(
        Some(WorkerEvent::Reserved(mdcap_model::ids::CaptureId::new(
            1, 0,
        ))),
        true,
    ));
    host.worker_update(update(Some(WorkerEvent::StartReady), true));
    host.worker_update(update(None, true));
    host.worker_update(update(
        Some(WorkerEvent::Failed(Reason::Diagnostic {
            operation: "capture".into(),
            detail: "injected device loss".into(),
            code: None,
        })),
        false,
    ));
    assert_eq!(host.worker.0.last(), Some(&Effect::Quiesce));
    host.disconnected(1, now);
    assert_eq!(host.recorder().status().phase, Phase::Failed);
    assert!(!host.should_exit(now));

    let progress = mdcap_model::recording::DurableProgress {
        end_100ns: 5_000_000,
        bytes: 600,
        fragments: 1,
    };
    host.worker_update(update(Some(WorkerEvent::Flushed(progress)), false));
    assert_eq!(host.recorder().status().durable, progress);
    assert!(!host.should_exit(now));
    host.worker_update(update(
        Some(WorkerEvent::PrefixKept {
            end_100ns: progress.end_100ns,
        }),
        true,
    ));
    assert!(host.should_exit(now));
    assert_eq!(host.completion, Some((CaptureId::new(1, 0), false)));
}

#[test]
fn a_bad_frame_gets_a_protocol_error() {
    let mut host = host(&scratch());
    host.connected(3);
    let out = host.frame(3, b"nonsense\n", Instant::now(), || None);
    assert!(
        matches!(&out[..], [Out::To { client: 3, line, has_status: false }]
        if line.contains("record-protocol-error"))
    );
}

#[test]
fn framer_splits_lines_and_stops_at_the_limit() {
    let mut framer = Framer::default();
    assert_eq!(framer.push(b"a\nb"), (vec![b"a\n".to_vec()], false));
    assert_eq!(framer.push(b"c\n"), (vec![b"bc\n".to_vec()], false));
    let (frames, overflow) = framer.push(&vec![b'x'; MAX_FRAME_BYTES + 1]);
    assert!(overflow);
    assert_eq!(frames.len(), 1);
}

#[test]
fn a_completed_frame_enforces_the_limit_including_its_newline() {
    let mut framer = Framer::default();
    let mut at_limit = vec![b'x'; MAX_FRAME_BYTES - 1];
    at_limit.push(b'\n');
    assert_eq!(framer.push(&at_limit), (vec![at_limit.clone()], false));

    let mut over_limit = vec![b'x'; MAX_FRAME_BYTES];
    assert_eq!(framer.push(&over_limit), (Vec::new(), false));
    over_limit.push(b'\n');
    assert_eq!(framer.push(b"\nignored\n"), (vec![over_limit], true));
}

#[test]
fn outbox_coalesces_status_and_bounds_replies() {
    let outbox = Outbox::default();
    outbox.status("s1".into());
    outbox.status("s2".into());
    assert!(outbox.reply("r1".into(), false));
    assert_eq!(outbox.next().as_deref(), Some("r1"));
    assert_eq!(outbox.next().as_deref(), Some("s2"));
    for n in 0..MAX_QUEUED {
        assert!(outbox.reply(n.to_string(), true));
    }
    assert!(
        !outbox.reply("over".into(), true),
        "a stuck client overflows"
    );
}

#[test]
fn reply_supersedes_pending_status_but_protocol_error_preserves_it() {
    let outbox = Outbox::default();
    outbox.status("sequence 1".into());
    assert!(outbox.reply("protocol error".into(), false));
    outbox.close();
    assert_eq!(outbox.next().as_deref(), Some("protocol error"));
    assert_eq!(outbox.next().as_deref(), Some("sequence 1"));

    let outbox = Outbox::default();
    outbox.status("sequence 2".into());
    assert!(outbox.reply("reply with sequence 3".into(), true));
    outbox.close();
    assert_eq!(outbox.next().as_deref(), Some("reply with sequence 3"));
    assert_eq!(outbox.next(), None);
}

#[test]
fn closing_flushes_the_final_reply_to_the_client() {
    let outbox = Arc::new(Outbox::default());
    let received = Arc::new(Mutex::new(Vec::new()));
    let writer = {
        let (outbox, received) = (outbox.clone(), received.clone());
        thread::spawn(move || {
            while let Some(line) = outbox.next() {
                thread::sleep(Duration::from_millis(20));
                received.lock().unwrap().push(line);
            }
            outbox.finish();
        })
    };
    assert!(outbox.reply("final reply".into(), true));
    outbox.status("final status".into());
    outbox.close();
    assert!(outbox.wait_drained(Instant::now() + Duration::from_millis(500)));
    assert_eq!(*received.lock().unwrap(), ["final reply", "final status"]);
    writer.join().unwrap();
    // A writer that never finishes costs at most the deadline.
    let stuck = Outbox::default();
    stuck.close();
    assert!(!stuck.wait_drained(Instant::now() + Duration::from_millis(50)));
}

#[test]
fn the_accept_loop_survives_errors_and_panics() {
    let calls = Cell::new(0);
    let mut delivered = Vec::new();
    accept_loop(
        || {
            calls.set(calls.get() + 1);
            match calls.get() {
                1 => Err(io::Error::from(io::ErrorKind::PermissionDenied)),
                2 => panic!("accept blew up"),
                n => Ok(n),
            }
        },
        |n| {
            if n == 4 {
                panic!("deliver blew up");
            }
            delivered.push(n);
            n < 6
        },
        Duration::ZERO,
    );
    assert_eq!(delivered, [3, 5, 6]);
}

#[test]
fn failed_worker_creation_leaves_no_published_client() {
    for fail_at in [1, 2] {
        let instance = format!(
            "attach-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let (_, name) = mdcap_capture::recorder_names(Some(&instance)).unwrap();
        let mut server = mdcap_capture::PipeServer::bind(&name).unwrap();
        let client = mdcap_capture::connect_recorder(&name, 0).unwrap();
        let conn = server.accept().unwrap();
        let (inputs, received) = mpsc::sync_channel(MAX_INPUTS);
        let mut calls = 0;
        assert!(attach(1, conn, &inputs, |worker| {
            calls += 1;
            if calls == fail_at {
                Err(io::Error::other("injected worker creation failure"))
            } else {
                thread::Builder::new().spawn(worker)
            }
        }));
        assert_eq!(calls, fail_at);
        assert!(matches!(
            received.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        assert!(client.read(&mut [0]).is_err());
    }
}

#[test]
fn silent_new_connection_is_released_before_registration() {
    let instance = format!(
        "silent-client-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let (_, name) = mdcap_capture::recorder_names(Some(&instance)).unwrap();
    let mut server = mdcap_capture::PipeServer::bind(&name).unwrap();
    let client = mdcap_capture::connect_recorder(&name, 0).unwrap();
    let conn = server.accept().unwrap();
    let (inputs, received) = mpsc::sync_channel(MAX_INPUTS);
    assert!(attach(1, conn, &inputs, |worker| thread::Builder::new()
        .spawn(worker)));
    assert!(matches!(
        received.recv_timeout(Duration::from_secs(2)),
        Ok(Input::Connected(1, _, _))
    ));
    let gone = matches!(
        received.recv_timeout(Duration::from_secs(2)),
        Ok(Input::Gone(1))
    );
    client.shutdown();
    assert!(gone, "silent client retained the recorder");
}

#[test]
fn long_library_identity_is_fixed_size_and_distinct() {
    let path = OsString::from("a".repeat(3000));
    let other = OsString::from(format!("{}b", "a".repeat(2999)));
    let id = library_key(&path);
    assert_eq!(id.len(), 32);
    assert_eq!(id, library_key(&path));
    assert_ne!(id, library_key(&other));
    assert_eq!(
        library_key(std::ffi::OsStr::new("abc")),
        "d6016002763c64bf6f105ccc14f3dc15"
    );
}

#[test]
fn ready_controls_wake_the_recorder_loop() {
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let (wake_tx, wake_rx) = mpsc::sync_channel(1);
    publish_controls_ready(&ready_tx, 7, &wake_tx);
    assert_eq!(ready_rx.try_recv().unwrap(), 7);
    assert!(matches!(wake_rx.try_recv(), Ok(Input::Ui)));
}

#[test]
fn stuck_controls_startup_is_async_and_has_a_deadline() {
    let (release, blocked) = mpsc::channel::<()>();
    let releaser = thread::spawn(move || {
        thread::sleep(Duration::from_millis(600));
        let _ = release.send(());
    });
    let (wake, _) = mpsc::sync_channel(1);
    let started = Instant::now();
    let (ready, deadline) = start_controls_async(
        move || {
            let _ = blocked.recv();
            Ok(())
        },
        wake,
        Duration::from_millis(100),
    );
    let returned = started.elapsed() < Duration::from_millis(300);
    let still_waiting = poll_controls_start(&ready, deadline, started).is_none();
    let timed_out =
        poll_controls_start(&ready, deadline, deadline).is_some_and(|value| value.is_err());
    releaser.join().unwrap();
    assert!(returned, "controls startup blocked the recorder");
    assert!(
        still_waiting && timed_out,
        "controls startup had no deadline"
    );
}

#[test]
fn serve_loop_continues_and_reports_a_stuck_controls_startup() {
    let root = scratch();
    let instance = format!(
        "stuck-ui-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let pipe = mdcap_capture::recorder_names(Some(&instance)).unwrap().1;
    let (release, blocked) = mpsc::channel::<()>();
    let blocked = Arc::new(Mutex::new(blocked));
    let server = {
        let root = root.clone();
        let instance = instance.clone();
        let factory: ControlsFactory = Arc::new(move |_, _, _, _| {
            let _ = blocked.lock().unwrap().recv_timeout(Duration::from_secs(5));
            Err(io::Error::other("test startup released"))
        });
        thread::spawn(move || {
            serve_inner(
                &root,
                None,
                Some(&instance),
                false,
                |root, _| {
                    Ok(FakeWorker {
                        root: root.to_owned(),
                        lease: None,
                    })
                },
                factory,
                Duration::from_millis(200),
            )
        })
    };
    let (reported, result) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = connect_pipe(&pipe);
        let mut reader = BufReader::new(PipeReader(conn.clone()));
        let mut picker = TestClient::new(1);
        pipe_exchange(&conn, &mut reader, &mut picker, Command::Snapshot);
        pipe_exchange(
            &conn,
            &mut reader,
            &mut picker,
            Command::Arm {
                attempt: ATTEMPT,
                monitor: 1,
            },
        );
        pipe_exchange(
            &conn,
            &mut reader,
            &mut picker,
            Command::Accept {
                selection: SELECTION,
                options: Options::default(),
            },
        );
        loop {
            let status = pipe_exchange(&conn, &mut reader, &mut picker, Command::Snapshot).status;
            if status.controls_unavailable {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        let _ = reported.send(());
        pipe_exchange(
            &conn,
            &mut reader,
            &mut picker,
            Command::SetDesired {
                selection: SELECTION,
                desired: DesiredState::Stopped,
            },
        );
    });
    let deadline_observed = result.recv_timeout(Duration::from_secs(2)).is_ok();
    let _ = release.send(());
    client.join().unwrap();
    assert_eq!(server.join().unwrap(), exit::OK);
    let _ = std::fs::remove_dir_all(root);
    assert!(
        deadline_observed,
        "the recorder stalled or failed to report the controls deadline"
    );
}

#[test]
fn snapshot_alone_does_not_register_a_client() {
    let instance = format!(
        "snapshot-client-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let (_, name) = mdcap_capture::recorder_names(Some(&instance)).unwrap();
    let mut server = mdcap_capture::PipeServer::bind(&name).unwrap();
    let client = mdcap_capture::connect_recorder(&name, 0).unwrap();
    let conn = server.accept().unwrap();
    let (inputs, received) = mpsc::sync_channel(MAX_INPUTS);
    assert!(attach(1, conn, &inputs, |worker| thread::Builder::new()
        .spawn(worker)));
    assert!(matches!(
        received.recv_timeout(Duration::from_secs(2)),
        Ok(Input::Connected(1, _, _))
    ));
    let mut peer = TestClient::new(1);
    client
        .write_all(peer.line(Command::Snapshot).as_bytes())
        .unwrap();
    assert!(matches!(
        received.recv_timeout(Duration::from_secs(2)),
        Ok(Input::Frame(1, _))
    ));
    let gone = matches!(
        received.recv_timeout(Duration::from_secs(2)),
        Ok(Input::Gone(1))
    );
    client.shutdown();
    assert!(gone, "snapshot-only client retained the recorder");
}

#[test]
fn a_full_input_queue_rejects_a_new_connection_without_blocking() {
    let instance = format!(
        "full-queue-test-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let (_, name) = mdcap_capture::recorder_names(Some(&instance)).unwrap();
    let mut server = mdcap_capture::PipeServer::bind(&name).unwrap();
    let client = mdcap_capture::connect_recorder(&name, 0).unwrap();
    let conn = server.accept().unwrap();
    let (inputs, received) = mpsc::sync_channel(1);
    assert!(inputs.try_send(Input::Gone(1)).is_ok());
    let (done, result) = mpsc::channel();
    let listener_inputs = inputs.clone();
    let attaching = thread::spawn(move || {
        let attached = attach(2, conn, &listener_inputs, |worker| {
            thread::Builder::new().spawn(worker)
        });
        let _ = done.send(attached);
    });
    let attached = result.recv_timeout(Duration::from_secs(2));
    assert!(matches!(received.try_recv(), Ok(Input::Gone(1))));
    attaching.join().unwrap();
    assert!(attached.unwrap(), "the listener can keep accepting");
    assert!(matches!(
        received.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    assert!(client.read(&mut [0]).is_err());
}

#[test]
fn names_carry_user_session_and_instance() {
    let (mutex, pipe) = recorder_names("S-1-5-21-1", 2, Some("t 1"));
    assert_eq!(pipe, r"\\.\pipe\mdcap-recorder-S-1-5-21-1-2-t_1");
    assert_eq!(mutex, r"Local\mdcap-recorder-S-1-5-21-1-t_1");
    assert_eq!(
        recorder_names("S-1", 0, None).0,
        r"Local\mdcap-recorder-S-1"
    );
}

struct PipeReader(mdcap_capture::PipeConn);

impl Read for PipeReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.read(buffer)
    }
}

fn connect_pipe(pipe: &str) -> mdcap_capture::PipeConn {
    for _ in 0..100 {
        if let Ok(conn) = mdcap_capture::connect_recorder(pipe, 1000) {
            return conn;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("no recorder pipe")
}

#[test]
fn old_controls_marker_never_overwrites_watch_or_take_status() {
    let root = scratch();
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("controls-failsafe-notice"),
        b"controls-unavailable-stop\n",
    )
    .unwrap();
    let instance = format!(
        "old-controls-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let pipe = mdcap_capture::recorder_names(Some(&instance)).unwrap().1;
    let server = {
        let root = root.clone();
        let instance = instance.clone();
        thread::spawn(move || {
            serve_with(&root, Some(&instance), |root, _| {
                Ok(FakeWorker {
                    root: root.to_owned(),
                    lease: None,
                })
            })
        })
    };
    let conn = connect_pipe(&pipe);
    let mut reader = BufReader::new(PipeReader(conn.clone()));
    let mut client = TestClient::new(1);
    assert_eq!(
        pipe_exchange(&conn, &mut reader, &mut client, Command::Watch)
            .status
            .reason,
        None
    );
    assert_eq!(
        pipe_exchange(&conn, &mut reader, &mut client, Command::Watch)
            .status
            .reason,
        None
    );
    pipe_exchange(
        &conn,
        &mut reader,
        &mut client,
        Command::Arm {
            attempt: ATTEMPT,
            monitor: 1,
        },
    );
    let cancelled = pipe_exchange(
        &conn,
        &mut reader,
        &mut client,
        Command::Cancel { attempt: ATTEMPT },
    );
    assert_eq!(cancelled.status.phase, Phase::Cancelled);
    assert_eq!(cancelled.status.reason, None);
    drop(reader);
    drop(conn);
    assert_eq!(server.join().unwrap(), exit::OK);
    assert!(root.join("controls-failsafe-notice").exists());
    std::fs::remove_dir_all(root).unwrap();
}

fn read_pipe(reader: &mut BufReader<PipeReader>) -> FromRecorder {
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    FromRecorder::decode(&line).unwrap()
}

fn pipe_exchange(
    conn: &mdcap_capture::PipeConn,
    reader: &mut BufReader<PipeReader>,
    client: &mut TestClient,
    command: Command,
) -> mdcap_proto::recording::Reply {
    conn.write_all(client.line(command).as_bytes()).unwrap();
    loop {
        if let FromRecorder::Reply(reply) = read_pipe(reader) {
            client.session = Some(reply.status.session);
            return reply;
        }
    }
}

#[test]
fn recorder_keeps_serving_when_start_signal_creation_fails() {
    let root = scratch();
    let instance = format!(
        "signal-conflict-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let event_name = mdcap_capture::recorder_signal_name(Some(&instance)).unwrap();
    // A same-name mutex makes Windows reject creation of an event with this name.
    let _conflict = mdcap_capture::claim_recorder(&event_name).unwrap().unwrap();
    let pipe = mdcap_capture::recorder_names(Some(&instance)).unwrap().1;
    let server = {
        let root = root.clone();
        let instance = instance.clone();
        thread::spawn(move || {
            serve_with(&root, Some(&instance), |root, _| {
                Ok(FakeWorker {
                    root: root.to_owned(),
                    lease: None,
                })
            })
        })
    };
    let deadline = Instant::now() + Duration::from_secs(3);
    let conn = loop {
        if let Ok(conn) = mdcap_capture::connect_recorder(&pipe, 0) {
            break conn;
        }
        assert!(
            Instant::now() < deadline,
            "recorder failed to serve without start signal"
        );
        thread::sleep(Duration::from_millis(10));
    };
    let mut client = TestClient::new(1);
    conn.write_all_timeout(client.line(Command::Snapshot).as_bytes(), 200)
        .unwrap();
    let mut buf = [0u8; 8192];
    let n = conn.read_timeout(&mut buf, 1000).unwrap();
    let FromRecorder::Reply(reply) =
        FromRecorder::decode(std::str::from_utf8(&buf[..n]).unwrap()).unwrap()
    else {
        panic!("snapshot reply");
    };
    client.session = Some(reply.status.session);
    conn.write_all_timeout(
        client
            .line(Command::Arm {
                attempt: ATTEMPT,
                monitor: 1,
            })
            .as_bytes(),
        200,
    )
    .unwrap();
    // Closing the picker cancels the armed attempt; no artifact is created.
    drop(conn);
    assert_eq!(server.join().unwrap(), exit::OK);
    assert!(files(&root).is_empty());
}

/// The real process edge: singleton, pipe security, connect/close spam, picker loss with a tray
/// attached, and exit when done. A client of another user (refused at accept, and by
/// the pipe's DACL before that) cannot be made from a test without a second account.
#[test]
fn pipe_end_to_end() {
    let root = scratch();
    let instance = format!(
        "test-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let (mutex, pipe) = mdcap_capture::recorder_names(Some(&instance)).unwrap();
    let startup = mdcap_capture::Signal::named(
        &mdcap_capture::recorder_signal_name(Some(&instance)).unwrap(),
    )
    .unwrap();
    let server = {
        let root = root.clone();
        let instance = instance.clone();
        thread::spawn(move || {
            serve_with(&root, Some(&instance), |root, _| {
                Ok(FakeWorker {
                    root: root.to_owned(),
                    lease: None,
                })
            })
        })
    };
    let connect = || connect_pipe(&pipe);

    let first = connect();
    assert_eq!(first.server_process_id().unwrap(), std::process::id());
    // The singleton is taken while the recorder runs.
    assert!(mdcap_capture::claim_recorder(&mutex).unwrap().is_none());
    let mut reader = BufReader::new(PipeReader(first.clone()));
    let mut picker = TestClient::new(1);
    pipe_exchange(&first, &mut reader, &mut picker, Command::Snapshot);
    assert!(startup.take(), "recorder startup must signal discovery");

    let reply = pipe_exchange(
        &first,
        &mut reader,
        &mut picker,
        Command::Arm {
            attempt: ATTEMPT,
            monitor: 1,
        },
    );
    assert_eq!(reply.result, Ok(()));
    // Connect/close spam does not stop the accept loop.
    for _ in 0..50 {
        drop(connect());
    }
    // A tray can attach during aiming and receive the cancellation when the picker leaves.
    let second = connect();
    let mut watched = BufReader::new(PipeReader(second.clone()));
    let mut tray = TestClient::new(2);
    let reply = pipe_exchange(&second, &mut watched, &mut tray, Command::Watch);
    assert_eq!(reply.status.selection, Some(SELECTION));
    assert_eq!(reply.status.phase, Phase::Armed);

    drop(reader);
    drop(first);
    let (status, result) = mpsc::channel();
    let reading = thread::spawn(move || {
        let _ = status.send(read_pipe(&mut watched));
    });
    let message = result.recv_timeout(Duration::from_secs(5));
    if message.is_err() {
        second.shutdown();
    }
    reading.join().unwrap();
    let FromRecorder::Status(cancelled) = message.unwrap() else {
        panic!("expected the cancellation from picker disconnect");
    };
    assert_eq!(cancelled.phase, Phase::Cancelled);
    assert_eq!(server.join().unwrap(), exit::OK);
    assert!(files(&root).is_empty());
    // The name is free again.
    assert!(mdcap_capture::claim_recorder(&mutex).unwrap().is_some());
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if mdcap_capture::PipeServer::bind(&pipe).is_ok() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the recorder listener kept the pipe"
        );
        thread::sleep(Duration::from_millis(10));
    }
    let next_server = {
        let root = root.clone();
        let instance = instance.clone();
        thread::spawn(move || {
            serve_with(&root, Some(&instance), |root, _| {
                Ok(FakeWorker {
                    root: root.to_owned(),
                    lease: None,
                })
            })
        })
    };
    let next = connect_pipe(&pipe);
    let mut next_reader = BufReader::new(PipeReader(next.clone()));
    let mut next_picker = TestClient::new(3);
    pipe_exchange(&next, &mut next_reader, &mut next_picker, Command::Snapshot);
    assert_eq!(
        pipe_exchange(
            &next,
            &mut next_reader,
            &mut next_picker,
            Command::Arm {
                attempt: ATTEMPT,
                monitor: 1
            }
        )
        .result,
        Ok(())
    );
    drop(next_reader);
    drop(next);
    assert_eq!(next_server.join().unwrap(), exit::OK);
    drop(second);
}

#[test]
fn a_broken_pipe_during_discard_confirmation_keeps_the_recording() {
    let root = scratch();
    let instance = format!(
        "discard-pipe-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let (_, pipe) = mdcap_capture::recorder_names(Some(&instance)).unwrap();
    let server = {
        let root = root.clone();
        thread::spawn(move || {
            serve_with(&root, Some(&instance), |root, updates| {
                video::Worker::spawn_fixture(root, updates, None)
            })
        })
    };
    let first_status = {
        let conn = connect_pipe(&pipe);
        let mut reader = BufReader::new(PipeReader(conn.clone()));
        let mut client = TestClient::new(1);
        let mut exchange = |command| {
            let reply = pipe_exchange(&conn, &mut reader, &mut client, command);
            assert_eq!(reply.result, Ok(()));
            reply.status
        };
        exchange(Command::Snapshot);
        exchange(Command::Arm {
            attempt: ATTEMPT,
            monitor: 1,
        });
        exchange(Command::Accept {
            selection: SELECTION,
            options: Options::default(),
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let running = exchange(Command::Snapshot);
            if running.durable.fragments > 0 {
                break;
            }
            assert!(Instant::now() < deadline, "{running:?}");
            thread::sleep(Duration::from_millis(20));
        }
        let status = exchange(Command::RequestDiscard {
            selection: SELECTION,
        });
        assert!(status.discard_confirmation.is_some());
        conn.shutdown();
        status
    };

    let finished = {
        let conn = connect_pipe(&pipe);
        let mut reader = BufReader::new(PipeReader(conn.clone()));
        let mut client = TestClient::new(2);
        let mut exchange = |command| {
            let reply = pipe_exchange(&conn, &mut reader, &mut client, command);
            assert_eq!(reply.result, Ok(()));
            reply.status
        };
        // The tray watches first. A client that only ever asks for snapshots is let go after
        // INITIAL_COMMAND_TIMEOUT, which the wait below can pass.
        exchange(Command::Watch);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let running = exchange(Command::Snapshot);
            assert_eq!(running.phase, Phase::Running, "{running:?}");
            assert_eq!(running.capture_id, first_status.capture_id);
            if running.durable.fragments > first_status.durable.fragments {
                break;
            }
            assert!(Instant::now() < deadline, "{running:?}");
            thread::sleep(Duration::from_millis(20));
        }
        let stopping = exchange(Command::SetDesired {
            selection: SELECTION,
            desired: DesiredState::Stopped,
        });
        // The recorder flushes its final status and closes the pipe. A new snapshot
        // request can race with that close even when publication succeeded.
        let (send, status) = mpsc::channel();
        let reading = thread::spawn(move || {
            let mut current = stopping;
            while current.phase != Phase::Finished {
                let FromRecorder::Status(pushed) = read_pipe(&mut reader) else {
                    panic!("expected a recording status during Stop");
                };
                current = pushed;
            }
            let _ = send.send(current);
        });
        let final_status = status.recv_timeout(Duration::from_secs(20));
        if final_status.is_err() {
            conn.shutdown();
        }
        reading.join().unwrap();
        final_status.unwrap()
    };
    assert_eq!(server.join().unwrap(), exit::OK);
    let clip = files(&root)
        .into_iter()
        .find(|path| path.file_name().unwrap() == mdcap_library::CLIP_FILE)
        .expect("Stop must publish the recording");
    let movie =
        mdcap_mux::reader::read_index(&mut std::fs::File::open(root.join(clip)).unwrap()).unwrap();
    assert_eq!(
        movie.video().unwrap().end_100ns() as u64,
        finished.durable.end_100ns
    );
    assert!(
        mdcap_library::unfinished_recordings(&root)
            .unwrap()
            .is_empty()
    );
    std::fs::remove_dir_all(root).unwrap();
}

struct MediaTake {
    root: PathBuf,
    host: Host<video::Worker>,
    client: TestClient,
    updates: mpsc::Receiver<Input>,
    mailbox: WorkerUpdates,
    selection: Selection,
}

#[test]
fn telemetry_and_settlement_do_not_wait_for_a_full_input_pipe() {
    let (wake, inputs) = mpsc::sync_channel(1);
    wake.try_send(Input::Ui).unwrap();
    let mailbox = WorkerUpdates::new(wake);
    let (sent, done) = mpsc::channel();
    let sender = mailbox.clone();
    let producer = thread::spawn(move || {
        for end_100ns in 1..=200 {
            sender.send(WorkerUpdate {
                selection: SELECTION,
                event: Some(WorkerEvent::Flushed(
                    mdcap_model::recording::DurableProgress {
                        end_100ns,
                        bytes: end_100ns,
                        fragments: end_100ns,
                    },
                )),
                settled: false,
                minimized_at: None,
            });
        }
        sender.send(WorkerUpdate {
            selection: SELECTION,
            event: Some(WorkerEvent::Published),
            settled: true,
            minimized_at: None,
        });
        let _ = sent.send(());
    });
    let result = done.recv_timeout(Duration::from_secs(2));
    assert!(inputs.try_recv().is_ok());
    drop(inputs);
    producer.join().unwrap();
    assert!(result.is_ok(), "worker delivery waited for pipe capacity");
    let pending = mailbox.take();
    assert_eq!(pending.len(), 2);
    assert!(
        matches!(&pending[0].event, Some(WorkerEvent::Flushed(progress)) if progress.end_100ns == 200)
    );
    assert!(pending[1].settled);
}

impl MediaTake {
    fn start(display: Option<u64>, fault: Option<video::InjectedFault>) -> Self {
        Self::start_in(scratch(), display, fault)
    }

    fn start_in(root: PathBuf, display: Option<u64>, fault: Option<video::InjectedFault>) -> Self {
        Self::start_target(root, display, fault, None)
    }

    fn start_window(fault: Option<video::InjectedFault>, state: Result<(), Reason>) -> Self {
        Self::start_target(scratch(), None, fault, Some(state))
    }

    fn start_target(
        root: PathBuf,
        display: Option<u64>,
        fault: Option<video::InjectedFault>,
        window: Option<Result<(), Reason>>,
    ) -> Self {
        use mdcap_model::recording::FrameRate;

        let (tx, updates) = mpsc::sync_channel(MAX_INPUTS);
        let mailbox = WorkerUpdates::new(tx);
        let worker = if display.is_some() {
            video::Worker::spawn_fault(&root, mailbox.clone(), fault.unwrap())
        } else {
            video::Worker::spawn_fixture(&root, mailbox.clone(), fault)
        }
        .unwrap();
        let mut take = Self {
            root,
            host: Host::new(SessionToken(99), worker, Instant::now()),
            client: TestClient::new(1),
            updates,
            mailbox,
            selection: SELECTION,
        };
        take.host.connected(1);
        take.send(Command::Snapshot);
        take.send(Command::Arm {
            attempt: ATTEMPT,
            monitor: display.unwrap_or(1),
        });
        take.drive(|s, _| s.phase == Phase::Armed);
        if let Some(display) = display {
            take.selection.generation = 2;
            take.send(Command::Retarget {
                selection: take.selection,
                target: mdcap_proto::recording::Target::Region {
                    display,
                    rect: Rect::new(17, 19, 641, 479),
                },
            });
        }
        if let Some(state) = window {
            use mdcap_model::recording::{ProcessIdentity, Target};
            take.selection.generation = 2;
            take.send(Command::Retarget {
                selection: take.selection,
                target: Target::Window {
                    handle: 1,
                    process: ProcessIdentity {
                        pid: 1,
                        created_at: 1,
                    },
                },
            });
            let selection = take.selection;
            take.drive(|s, _| s.phase == Phase::Armed && s.selection == Some(selection));
            take.host
                .worker
                .fixture_window(take.selection, state, false);
        }
        take.send(Command::Accept {
            selection: take.selection,
            options: Options {
                frame_rate: FrameRate::Fps30,
                cursor: false,
                countdown: false,
                // The forced fallback asks for a codec that then cannot start.
                codec: if fault == Some(video::InjectedFault::SlowCodecFallback) {
                    mdcap_model::recording::Codec::Hevc
                } else {
                    Options::default().codec
                },
                sound: if matches!(
                    fault,
                    Some(
                        video::InjectedFault::InvalidAudioConfig
                            | video::InjectedFault::FinalAudioFailure
                            | video::InjectedFault::SlowCodecFallback
                    )
                ) {
                    mdcap_model::recording::Sound::System
                } else {
                    Options::default().sound
                },
                ..Options::default()
            },
        });
        take
    }

    fn send(&mut self, command: Command) -> Status {
        let (result, status, _) = send(&mut self.host, &mut self.client, command);
        assert_eq!(result, Ok(()));
        status
    }

    fn stop(&mut self) {
        self.send(Command::SetDesired {
            selection: self.selection,
            desired: DesiredState::Stopped,
        });
    }

    fn discard(&mut self) {
        let reply = self.send(Command::RequestDiscard {
            selection: self.selection,
        });
        self.send(Command::AnswerDiscard {
            selection: self.selection,
            confirmation: reply.discard_confirmation.unwrap(),
            confirm: true,
        });
    }

    fn drive(&mut self, ready: impl Fn(&Status, bool) -> bool) -> Status {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let status = self.host.recorder().status();
            if ready(status, self.host.pending == 0) {
                return status.clone();
            }
            self.updates
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|error| panic!("{error}, last status {status:?}"));
            for update in self.mailbox.take() {
                self.host.worker_update(update);
            }
        }
    }

    fn settled(&mut self) -> Status {
        self.drive(|s, settled| {
            settled && matches!(s.phase, Phase::Finished | Phase::Failed | Phase::Discarded)
        })
    }

    fn movie(&self) -> mdcap_mux::movie::Movie {
        let clip = files(&self.root)
            .into_iter()
            .find(|path| path.file_name().unwrap() == mdcap_library::CLIP_FILE)
            .expect("the prefix was published");
        mdcap_mux::reader::read_index(&mut std::fs::File::open(self.root.join(clip)).unwrap())
            .unwrap()
    }

    fn complete(mut self) {
        self.host.disconnected(1, Instant::now());
        assert!(self.host.should_exit(Instant::now()));
        drop(self.host);
        assert!(
            mdcap_library::unfinished_recordings(&self.root)
                .unwrap()
                .is_empty()
        );
        std::fs::remove_dir_all(self.root).unwrap();
    }
}

#[test]
fn controls_fail_safe_stops_and_publishes_the_recording() {
    let mut take = MediaTake::start(None, None);
    take.drive(|s, settled| settled && s.phase == Phase::Running && s.durable.fragments > 0);
    take.host.local(ui::Action::Unavailable);
    let now = Instant::now();
    take.host.tick(now, |_| true);
    take.host.tick(now + CONTROLS_GRACE, |_| true);
    let done = take.settled();
    assert_eq!(done.phase, Phase::Finished, "{done:?}");
    assert_eq!(done.reason, Some(Reason::ControlsUnavailable));
    assert!(take.movie().video().is_some());
    let id = done.capture_id.unwrap();
    assert_eq!(take.host.completion, Some((id, true)));
    assert!(take.host.failsafe_triggered);
    take.complete();
}

#[test]
fn paused_take_only_fails_safe_on_real_controls_failure_and_keeps_the_file() {
    let mut take = MediaTake::start(None, None);
    let before =
        take.drive(|s, settled| settled && s.phase == Phase::Running && s.durable.fragments > 0);
    take.send(Command::SetDesired {
        selection: take.selection,
        desired: DesiredState::Paused,
    });
    let paused = take.drive(|s, settled| {
        settled && s.phase == Phase::Paused && s.durable.end_100ns > before.durable.end_100ns
    });
    let now = Instant::now();
    // Temporary hiding does not mark controls unavailable, even while paused.
    take.host.tick(now, |_| true);
    take.host
        .tick(now + CONTROLS_GRACE + CONTROLS_GRACE, |_| true);
    assert_eq!(take.host.recorder().status().phase, Phase::Paused);
    assert_eq!(
        take.host.recorder().status().elapsed_100ns,
        paused.elapsed_100ns
    );
    take.host.local(ui::Action::Unavailable);
    let lost = now + CONTROLS_GRACE + CONTROLS_GRACE;
    take.host.tick(lost, |_| true);
    take.host.tick(lost + CONTROLS_GRACE, |_| true);
    assert_ne!(take.host.recorder().status().phase, Phase::Paused);
    let done = take.settled();
    assert_eq!(done.phase, Phase::Finished, "{done:?}");
    assert_eq!(done.reason, Some(Reason::ControlsUnavailable));
    let movie = take.movie();
    let video = movie.video().unwrap();
    assert_eq!(
        video.end(),
        mdcap_mux::movie::from_100ns(paused.elapsed_100ns as i64, video.timescale)
    );
    take.complete();
}

#[test]
fn prepared_paused_take_detects_target_close_before_admission() {
    let mut take = MediaTake::start(None, Some(video::InjectedFault::PreparedTargetClosed));
    let reply = take.send(Command::SetDesired {
        selection: take.selection,
        desired: DesiredState::Paused,
    });
    assert_eq!(reply.phase, Phase::Starting);
    let done = take.settled();
    assert_eq!(done.phase, Phase::Discarded);
    assert_eq!(done.reason, Some(Reason::TargetClosed));
    assert_eq!(done.durable.end_100ns, 0);

    take.complete();
}

#[test]
fn paused_checkpoint_detects_a_stalled_write_without_another_command() {
    let mut take = MediaTake::start_window(Some(video::InjectedFault::StalledCheckpoint), Ok(()));
    let before = take.drive(|s, settled| settled && s.durable.fragments == 1);
    let reply = take.send(Command::SetDesired {
        selection: take.selection,
        desired: DesiredState::Paused,
    });
    assert_eq!(reply.phase, Phase::Paused);
    assert_eq!(reply.durable, before.durable);
    let failed = take.drive(|s, _| s.phase == Phase::Failed);
    assert_eq!(failed.durable, before.durable);
    assert!(
        matches!(failed.reason, Some(Reason::Diagnostic { detail, .. }) if detail.contains("stalled"))
    );
    // The injected append eventually returns, so recovery can read the part.
    take.settled();
    let root = take.root.clone();
    drop(take);
    let deadline = Instant::now() + Duration::from_secs(3);
    while let Err(error) = std::fs::remove_dir_all(&root) {
        assert!(Instant::now() < deadline, "remove fixture: {error}");
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn r16b_event_driven_window_defers_and_closes_without_a_pipeline() {
    let mut take = MediaTake::start_window(None, Err(Reason::TargetMinimized));
    let paused = take.drive(|s, settled| settled && s.phase == Phase::Paused);
    assert_eq!(paused.reason, Some(Reason::TargetMinimized));
    assert!(
        !files(&take.root)
            .iter()
            .any(|path| path.ends_with(mdcap_library::PART_FILE))
    );
    take.host
        .worker
        .fixture_window(take.selection, Err(Reason::TargetClosed), true);
    let done = take.settled();
    assert_eq!(done.phase, Phase::Discarded);
    assert_eq!(done.reason, Some(Reason::TargetClosed));
    take.complete();
}

#[test]
fn r16b_deferred_resume_starts_once_and_drops_a_stale_minimize() {
    let mut take = MediaTake::start_window(None, Err(Reason::TargetMinimized));
    let paused = take.drive(|s, settled| settled && s.phase == Phase::Paused);
    let resume = Command::SetDesired {
        selection: take.selection,
        desired: DesiredState::Running,
    };
    take.send(resume.clone());
    take.drive(|s, settled| settled && s.phase == Phase::Paused && s.sequence > paused.sequence);
    take.host
        .worker
        .fixture_window(take.selection, Ok(()), false);
    take.send(resume);
    let barrier = take.host.resumed_at.unwrap();
    take.host.worker_update(WorkerUpdate {
        selection: take.selection,
        event: Some(WorkerEvent::TargetMinimized),
        settled: false,
        minimized_at: Some(barrier),
    });
    take.drive(|s, settled| settled && s.phase == Phase::Running && s.durable.fragments > 0);
    // A new observation after the barrier still pauses the take.
    take.host.worker_update(WorkerUpdate {
        selection: take.selection,
        event: Some(WorkerEvent::TargetMinimized),
        settled: false,
        minimized_at: Some(barrier + 1),
    });
    take.drive(|s, settled| settled && s.phase == Phase::Paused && s.durable.end_100ns > 0);
    take.host
        .worker
        .fixture_window(take.selection, Err(Reason::TargetClosed), true);
    let done = take.settled();
    assert_eq!(done.phase, Phase::Finished);
    assert_eq!(done.reason, Some(Reason::TargetClosed));
    take.complete();
}

#[test]
fn r16b_local_resume_ignores_a_queued_minimize_edge() {
    let mut take = MediaTake::start_window(None, Err(Reason::TargetMinimized));
    take.drive(|s, settled| settled && s.phase == Phase::Paused);
    take.host
        .worker
        .fixture_window(take.selection, Ok(()), false);
    take.mailbox.send(WorkerUpdate {
        selection: take.selection,
        event: Some(WorkerEvent::TargetMinimized),
        settled: false,
        minimized_at: Some(video::availability_ticks()),
    });
    take.host.local(ui::Action::Resume);
    for update in take.mailbox.take() {
        take.host.worker_update(update);
    }
    assert_eq!(take.host.recorder().status().phase, Phase::Running);
    take.drive(|s, settled| settled && s.durable.fragments > 0);
    take.stop();
    assert_eq!(take.settled().phase, Phase::Finished);
    take.complete();
}

#[test]
fn paused_worker_checkpoints_then_resumes_stops_or_discards() {
    for (resume, discard) in [(true, false), (false, false), (false, true)] {
        let mut take = MediaTake::start(None, None);
        let before = take.drive(|s, settled| settled && s.durable.fragments > 0);
        take.send(Command::SetDesired {
            selection: take.selection,
            desired: DesiredState::Paused,
        });
        let paused = take.drive(|s, settled| {
            settled && s.phase == Phase::Paused && s.durable.end_100ns > before.durable.end_100ns
        });
        if resume {
            take.send(Command::SetDesired {
                selection: take.selection,
                desired: DesiredState::Running,
            });
            take.drive(|s, settled| settled && s.durable.end_100ns > paused.durable.end_100ns);
        }
        if discard {
            take.discard();
            assert_eq!(take.settled().phase, Phase::Discarded);
        } else {
            take.stop();
            assert_eq!(take.settled().phase, Phase::Finished);
            let movie = take.movie();
            let video = movie.video().unwrap();
            let boundary =
                mdcap_mux::movie::from_100ns(paused.elapsed_100ns as i64, video.timescale);
            if resume {
                assert!(video.samples.iter().any(|s| s.time == boundary && s.key));
            } else {
                assert_eq!(video.end(), boundary);
            }
        }
        take.complete();
    }
}

#[test]
fn running_is_published_only_after_the_codec_has_settled() {
    // Preparation is busy for `CODEC_SETTLE` while the requested codec fails, then H.264
    // takes over. The worker reports `StartReady` only after that.
    let accepted = Instant::now();
    let mut take = MediaTake::start(None, Some(video::InjectedFault::SlowCodecFallback));
    let seen = std::cell::RefCell::new(Vec::new());
    let running = take.drive(|status, _| {
        seen.borrow_mut()
            .push((status.phase, status.video_warning.clone(), Instant::now()));
        status.phase == Phase::Running
    });
    let seen = seen.into_inner();
    let (_, _, published) = *seen.last().unwrap();
    // Every status before Running was Starting, for at least the whole settle.
    assert!(published.duration_since(accepted) >= video::CODEC_SETTLE);
    for (phase, _, at) in &seen[..seen.len() - 1] {
        assert_eq!(*phase, Phase::Starting, "{:?}", at.duration_since(accepted));
    }
    // The first Running status already carries the fallback and has recorded nothing:
    // the take's clock starts after it.
    assert_eq!(
        running.video_warning.as_deref(),
        Some(video::CODEC_FALLBACK)
    );
    assert_eq!(running.elapsed_100ns, 0);
    assert_eq!(running.durable, Default::default());
    assert_eq!(
        files(&take.root)
            .iter()
            .filter(|path| path.ends_with(mdcap_library::PART_FILE))
            .count(),
        1
    );
    take.drive(|status, _| status.durable.fragments > 0);
    take.stop();
    let done = take.settled();
    assert_eq!(done.phase, Phase::Finished);
    assert_eq!(done.video_warning.as_deref(), Some(video::CODEC_FALLBACK));
    // One clip, and nothing left of a second file.
    let media: Vec<_> = files(&take.root)
        .into_iter()
        .filter(|path| {
            path.ends_with(mdcap_library::PART_FILE) || path.ends_with(mdcap_library::CLIP_FILE)
        })
        .collect();
    assert_eq!(media.len(), 1, "{media:?}");
    assert!(media[0].ends_with(mdcap_library::CLIP_FILE));
    take.complete();
}

#[test]
fn stop_and_discard_preempt_a_slow_pause_seal() {
    for discard in [false, true] {
        let mut take = MediaTake::start(None, Some(video::InjectedFault::SlowPauseSeal));
        let before = take.drive(|s, settled| settled && s.durable.fragments > 0);
        let started = Instant::now();
        take.send(Command::SetDesired {
            selection: take.selection,
            desired: DesiredState::Paused,
        });
        let acknowledged = take.drive(|s, settled| settled && s.phase == Phase::Paused);
        assert_eq!(acknowledged.durable, before.durable);
        if discard {
            take.discard();
            assert_eq!(take.settled().phase, Phase::Discarded);
        } else {
            take.stop();
            assert_eq!(take.settled().phase, Phase::Finished);
        }
        assert!(started.elapsed() < Duration::from_secs(4));
        take.complete();
    }
}

#[test]
fn pause_and_resume_settlements_survive_worker_update_coalescing() {
    let (wake, _inputs) = mpsc::sync_channel(1);
    let updates = WorkerUpdates::new(wake);
    for elapsed in [1, 2] {
        updates.send(WorkerUpdate {
            selection: SELECTION,
            event: None,
            settled: true,
            minimized_at: None,
        });
        for elapsed_100ns in [elapsed * 10, elapsed * 10 + 1] {
            updates.send(WorkerUpdate {
                selection: SELECTION,
                event: Some(WorkerEvent::Progress {
                    elapsed_100ns,
                    dropped_frames: 0,
                }),
                settled: false,
                minimized_at: None,
            });
        }
    }
    let pending = updates.take();
    assert_eq!(pending.len(), 4);
    assert!(pending[0].settled && pending[2].settled);
    assert!(matches!(
        pending[1].event,
        Some(WorkerEvent::Progress {
            elapsed_100ns: 11,
            ..
        })
    ));
    assert!(matches!(
        pending[3].event,
        Some(WorkerEvent::Progress {
            elapsed_100ns: 21,
            ..
        })
    ));
}

#[test]

fn missing_media_foundation_fails_before_creating_a_reservation() {
    let mut take = MediaTake::start(None, Some(video::InjectedFault::MissingMediaFoundation));
    let status = take.settled();
    assert_eq!(status.phase, Phase::Failed);
    assert!(matches!(
        status.reason,
        Some(Reason::Diagnostic { detail, .. })
            if detail == mdcap_model::recording::MEDIA_FEATURE_PACK_REQUIRED
    ));
    assert_eq!(status.capture_id, None);
    assert!(!take.root.exists(), "{:?}", files(&take.root));
}

#[test]
fn stop_waits_for_slow_sink_and_publishes_every_sample() {
    let mut take = MediaTake::start(None, Some(video::InjectedFault::SlowStop));
    take.drive(|s, settled| settled && s.phase == Phase::Running);
    let began = Instant::now();
    take.stop();
    let done = take.settled();
    assert_eq!(done.phase, Phase::Finished, "{done:?}");
    assert!(began.elapsed() > Duration::from_secs(5));
    assert_eq!(done.durable.fragments, 4);
    let movie = take.movie();
    let track = movie.video().unwrap();
    assert_eq!(track.samples.len(), 4);
    assert_eq!(track.end_100ns(), 6_000_000);
    take.complete();
}

#[test]
fn reservation_journals_the_source_program_and_title() {
    let root = scratch();
    let take = video::reserve(
        &root,
        None,
        Rect::new(0, 0, 10, 10),
        Options::default(),
        mdcap_capture::Source {
            app: "Editor".into(),
            title: "Notes".into(),
        },
    )
    .unwrap();
    let capture = mdcap_library::capture_by_id(&root, take.id)
        .unwrap()
        .unwrap();
    assert_eq!(capture.app, "Editor");
    assert_eq!(capture.title, "Notes");
    take.release();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_accepted_publication_queues_completion_without_pending_worker_work() {
    let mut take = MediaTake::start(None, None);
    take.drive(|s, settled| settled && s.phase == Phase::Running);
    take.stop();

    let done = take.drive(|s, _| s.phase == Phase::Finished);
    let id = done.capture_id.unwrap();
    assert_eq!(take.host.completion, Some((id, true)));
    assert_eq!(take.host.pending, 0);
    take.complete();
}

#[test]
fn a_confirmed_discard_rejects_publication_and_never_queues_completion() {
    let mut take = MediaTake::start(None, None);
    take.drive(|s, settled| settled && s.phase == Phase::Running);
    let journal = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(take.root.join("journal.lock"))
        .unwrap();
    journal.lock().unwrap();
    take.stop();
    take.drive(|s, _| s.phase == Phase::Finalizing);
    take.discard();
    assert_eq!(take.host.recorder().status().phase, Phase::Discarding);
    drop(journal);
    assert_eq!(take.settled().phase, Phase::Discarded);
    assert!(take.host.completion.is_none());
    assert!(!take.root.join("exports").exists());
    assert!(
        mdcap_library::pending_completions(&take.root)
            .unwrap()
            .is_empty()
    );
    take.complete();
}

#[test]
fn a_recording_without_a_hand_off_still_publishes_and_exits() {
    let mut take = MediaTake::start(None, None);
    take.drive(|s, settled| settled && s.phase == Phase::Running);
    take.stop();
    assert_eq!(take.settled().phase, Phase::Finished);
    take.movie();
    take.complete();
}

#[test]
fn stop_forwards_acks_and_exits_when_a_write_hangs_during_drain() {
    const CHILD_ROOT: &str = "MDCAP_R14C_STALL_CHILD_ROOT";
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        let mut take =
            MediaTake::start_in(root.into(), None, Some(video::InjectedFault::StalledStop));
        take.drive(|s, settled| settled && s.phase == Phase::Running);
        let began = Instant::now();
        take.stop();
        let ack = take.drive(|s, _| s.durable.fragments > 0 || s.phase == Phase::Failed);
        assert_eq!(ack.phase, Phase::Stopping, "{ack:?}");
        assert_eq!(ack.durable.fragments, 1);
        assert!(
            began.elapsed() < Duration::from_secs(2),
            "ack was buffered until the stall alarm"
        );
        let failed = take.settled();
        assert_eq!(failed.phase, Phase::Failed);
        assert_eq!(failed.durable, ack.durable);
        assert_eq!(failed.kept_100ns, None);
        assert!(
            matches!(failed.reason, Some(Reason::Diagnostic { detail, .. }) if detail.contains("disk stalled"))
        );
        take.host.disconnected(1, Instant::now());
        assert!(take.host.should_exit(Instant::now()));
        drop(take.host);
        assert!(
            files(&take.root)
                .iter()
                .any(|p| p.file_name().unwrap() == mdcap_library::PART_FILE)
        );
        assert!(
            !files(&take.root)
                .iter()
                .any(|p| p.file_name().unwrap() == mdcap_library::CLIP_FILE)
        );
        return;
    }

    // Only the child owns the parked file thread. The parent can fail promptly if a
    // regression causes Stop or process teardown to join that thread.
    let root = scratch();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "record::tests::stop_forwards_acks_and_exits_when_a_write_hangs_during_drain",
        ])
        .env(CHILD_ROOT, &root)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            child.wait().unwrap();
            break None;
        }
        thread::sleep(Duration::from_millis(20));
    };
    let prefix = status.filter(|status| status.success()).map(|_| {
        let part = files(&root)
            .into_iter()
            .find(|path| path.file_name().unwrap() == mdcap_library::PART_FILE)
            .unwrap();
        mdcap_mux::reader_frag::read_fragmented_index(
            &mut std::fs::File::open(root.join(part)).unwrap(),
        )
        .unwrap()
    });
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(
        prefix.map(|prefix| prefix.fragments),
        Some(1),
        "stalled Stop did not exit with its recoverable prefix: {status:?}"
    );
}

fn faults_keep_prefix_and_report_reason(display: Option<u64>, fault: video::InjectedFault) {
    use video::InjectedFault;
    let mut take = MediaTake::start(display, Some(fault));
    let notice = take.drive(|s, _| matches!(s.phase, Phase::Stopping | Phase::Failed));
    assert!(notice.durable.fragments > 0, "{fault:?}: {notice:?}");
    assert_eq!(notice.kept_100ns, None);
    match fault {
        InjectedFault::LowDisk => assert_eq!(
            notice.reason,
            Some(Reason::DiskLow {
                free_bytes: mdcap_library::LOW_DISK_BYTES - 1
            })
        ),
        InjectedFault::Encoder => assert!(matches!(&notice.reason, Some(Reason::Diagnostic {
            operation, detail, ..
        }) if operation == "poll encoder" && detail.contains("injected"))),
        InjectedFault::DiskFull => assert!(matches!(
            notice.reason,
            Some(Reason::Diagnostic {
                code: Some(112),
                ..
            })
        )),
        InjectedFault::SlowStop
        | InjectedFault::StalledStop
        | InjectedFault::StalledCheckpoint
        | InjectedFault::SlowPauseSeal
        | InjectedFault::PreparedTargetClosed
        | InjectedFault::StopBeforeDrain
        | InjectedFault::SlowLiveDisk
        | InjectedFault::NoInitialIdr
        | InjectedFault::InvalidAudioConfig
        | InjectedFault::FinalAudioFailure
        | InjectedFault::SlowCodecFallback
        | InjectedFault::MissingMediaFoundation => unreachable!(),
    }
    let done = take.settled();
    assert_eq!(
        done.phase,
        if matches!(fault, InjectedFault::LowDisk) {
            Phase::Finished
        } else {
            Phase::Failed
        }
    );
    assert_eq!(done.reason, notice.reason, "{fault:?}");
    if matches!(fault, InjectedFault::DiskFull) {
        assert_eq!(done.durable, notice.durable);
    } else {
        assert!(
            done.durable.end_100ns > notice.durable.end_100ns,
            "{fault:?}: the recorder must flush the buffered mux tail"
        );
    }
    let movie = take.movie();
    let track = movie.video().unwrap();
    assert_eq!(track.end_100ns() as u64, done.durable.end_100ns);
    assert_eq!(
        done.kept_100ns,
        (done.phase == Phase::Failed).then_some(track.end_100ns() as u64)
    );
    println!(
        "{fault:?}: {} fragments, {} frames, {} ms saved",
        done.durable.fragments,
        track.samples.len(),
        done.durable.end_100ns / 10_000
    );
    take.complete();
}

#[test]
fn low_disk_finishes_and_keeps_the_take() {
    faults_keep_prefix_and_report_reason(None, video::InjectedFault::LowDisk);
}

#[test]
fn encoder_fault_finishes_and_reports_the_published_prefix() {
    faults_keep_prefix_and_report_reason(None, video::InjectedFault::Encoder);
}

#[test]
fn enospc_keeps_and_reports_the_acknowledged_prefix() {
    faults_keep_prefix_and_report_reason(None, video::InjectedFault::DiskFull);
}

fn stop_fault_quiesces_and_publishes(display: Option<u64>) {
    let mut take = MediaTake::start(display, Some(video::InjectedFault::StopBeforeDrain));
    take.drive(|s, _| s.durable.fragments > 0);
    take.stop();
    let failed = take.drive(|s, _| s.phase == Phase::Failed);
    let done = take.settled();
    assert!(
        matches!(&done.reason, Some(Reason::Diagnostic { operation, .. }) if operation == "stop capture")
    );
    let movie = take.movie();
    let track = movie.video().unwrap();
    assert_eq!(done.kept_100ns, Some(track.end_100ns() as u64));
    assert_eq!(
        take.host.completion,
        Some((done.capture_id.unwrap(), false))
    );
    assert!(done.durable.fragments > failed.durable.fragments);
    if display.is_none() {
        assert_eq!(done.durable.fragments, failed.durable.fragments + 2);
    }
    println!(
        "Stop fault: {} fragments, {} frames, {} ms saved",
        done.durable.fragments,
        track.samples.len(),
        track.end_100ns() / 10_000
    );
    take.complete();
}

#[test]
fn quiesce_drains_the_encoder_after_stop_fails() {
    stop_fault_quiesces_and_publishes(None);
}

/// Waits for the worker to release the take's lease and returns the marker's path.
/// Dropping the recorder bounds its worker join (`WORKER_EXIT_WAIT`), so on a slow
/// machine the worker can still be finishing when the drop returns.
fn wait_for_lease_release(root: &Path, id: CaptureId) -> PathBuf {
    let deadline = Instant::now() + Duration::from_secs(10);
    let marker = root.join("tmp").join(format!("{id}.recording"));
    let lease = std::fs::File::open(&marker).unwrap();
    loop {
        match lease.try_lock_shared() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) => {
                assert!(
                    Instant::now() < deadline,
                    "the worker kept the take's lease"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(error) => panic!("checking the take's lease: {error}"),
        }
    }
    marker
}

fn block_publication(take: &MediaTake) -> PathBuf {
    let part = files(&take.root)
        .into_iter()
        .find(|path| path.file_name().unwrap() == mdcap_library::PART_FILE)
        .unwrap();
    let blocked = take
        .root
        .join(part.parent().unwrap())
        .join(mdcap_library::CLIP_FILE);
    std::fs::create_dir(&blocked).unwrap();
    blocked
}

#[test]
fn failed_publication_does_not_claim_to_have_kept_a_clip() {
    let mut take = MediaTake::start(None, Some(video::InjectedFault::StopBeforeDrain));
    take.drive(|s, settled| settled && s.durable.fragments > 0);
    let blocked = block_publication(&take);
    take.stop();
    let done = take.settled();
    assert_eq!(done.phase, Phase::Failed);
    assert!(done.durable.end_100ns > 0);
    assert_eq!(done.kept_100ns, None);
    assert_eq!(
        mdcap_library::unfinished_recordings(&take.root)
            .unwrap()
            .len(),
        1
    );
    std::fs::remove_dir(&blocked).unwrap();
    take.discard();
    assert_eq!(take.settled().phase, Phase::Discarded);
    take.complete();
}

#[test]
fn a_failed_discard_can_retry_using_its_original_reservation() {
    let mut take = MediaTake::start(None, None);
    let running = take.drive(|s, settled| settled && s.durable.fragments > 0);
    let blocked = block_publication(&take);
    take.discard();
    let failed = take.settled();
    assert_eq!(failed.capture_id, running.capture_id);
    assert_eq!(failed.phase, Phase::Failed, "{failed:?}");
    assert_eq!(failed.kept_100ns, None);
    assert!(
        matches!(failed.reason, Some(Reason::DiscardFailed { operation, .. }) if operation == "discard recording")
    );
    let marker = take
        .root
        .join("tmp")
        .join(format!("{}.recording", failed.capture_id.unwrap()));
    assert!(matches!(
        std::fs::File::open(marker).unwrap().try_lock_shared(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    std::fs::remove_dir(&blocked).unwrap();
    take.discard();
    let done = take.settled();
    assert_eq!(done.phase, Phase::Discarded, "{done:?}");
    assert!(
        !files(&take.root)
            .iter()
            .any(|p| p.file_name().unwrap() == mdcap_library::PART_FILE)
    );
    take.complete();
}

#[test]
fn a_confirmed_discard_whose_intent_fails_stays_out_of_completion() {
    let mut take = MediaTake::start(None, None);
    take.drive(|s, settled| settled && s.phase == Phase::Running);
    take.stop();
    let id = take
        .drive(|s, _| s.phase == Phase::Finalizing)
        .capture_id
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let published = loop {
        if let Some(update) = take
            .mailbox
            .take()
            .into_iter()
            .find(|update| update.settled)
        {
            break update;
        }
        take.updates
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
    };
    assert_eq!(published.event, Some(WorkerEvent::Published));
    let journal = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(take.root.join("journal.lock"))
        .unwrap();
    journal.lock().unwrap();
    take.discard();
    take.host.worker_update(published);
    assert_eq!(take.settled().phase, Phase::Failed);
    drop(take.host);
    // Keep the journal locked until the worker's final attempt has failed.
    let marker = wait_for_lease_release(&take.root, id);
    drop(journal);
    assert!(
        take.root
            .join("tmp")
            .join(format!("{id}.recording-no-export"))
            .is_file()
    );
    assert!(marker.is_file());
    assert!(
        !take
            .root
            .join("tmp")
            .join(format!("{id}.recording-discard"))
            .exists()
    );
    let pending = mdcap_library::pending_completions(&take.root).unwrap();
    assert!(!pending.iter().any(|work| work.id == id), "{pending:?}");
    assert!(!take.root.join("exports").exists());
    let offer = take
        .root
        .join("tmp")
        .join(format!("{id}.recording-recovery-offer"));
    std::fs::write(&offer, b"").unwrap();
    let report = mdcap_library::recover_startup_recordings(
        &take.root,
        &mdcap_library::SystemFreeSpace,
        Duration::from_secs(10),
    )
    .unwrap();
    assert!(
        report.recovered.is_empty() && report.retry.is_empty() && report.unrecoverable.is_empty(),
        "{report:?}"
    );
    assert!(
        mdcap_library::capture_by_id(&take.root, id)
            .unwrap()
            .is_none()
    );
    assert!(
        !files(&take.root)
            .iter()
            .any(|path| path.file_name().unwrap() == mdcap_library::CLIP_FILE)
    );
    assert!(!offer.exists());
    for extension in ["recording", "recording-no-export", "recording-discard"] {
        assert!(
            !take
                .root
                .join("tmp")
                .join(format!("{id}.{extension}"))
                .exists()
        );
    }
    std::fs::remove_dir_all(take.root).unwrap();
}

#[test]
fn failure_to_record_discard_intent_leaves_discard_for_startup_without_publishing() {
    let mut take = MediaTake::start(None, None);
    let running = take.drive(|s, settled| settled && s.durable.fragments > 0);
    let id = running.capture_id.unwrap();
    let locked = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(take.root.join("journal.lock"))
        .unwrap();
    locked.try_lock().unwrap();
    take.discard();
    let failed = take.drive(|s, _| s.phase == Phase::Failed);
    assert!(
        matches!(failed.reason, Some(Reason::DiscardPending { operation, .. }) if operation == "request discard")
    );
    assert_eq!(failed.kept_100ns, None);
    drop(locked);
    let failed = take.settled();
    assert_eq!(failed.phase, Phase::Failed);
    assert_eq!(failed.kept_100ns, None);
    assert!(
        !files(&take.root)
            .iter()
            .any(|path| path.file_name().unwrap() == mdcap_library::CLIP_FILE)
    );
    assert!(take.host.completion.is_none());
    drop(take.host);
    // Startup runs once the recorder is gone. Recovery skips a take whose lease is live,
    // so wait for the worker's final discard request and its release of the lease.
    wait_for_lease_release(&take.root, id);
    assert!(
        mdcap_library::pending_completions(&take.root)
            .unwrap()
            .is_empty()
    );
    let report = mdcap_library::recover_startup_recordings(
        &take.root,
        &mdcap_library::SystemFreeSpace,
        Duration::from_secs(10),
    )
    .unwrap();
    assert!(
        report.recovered.is_empty() && report.retry.is_empty() && report.unrecoverable.is_empty(),
        "{report:?}"
    );
    assert!(
        mdcap_library::capture_by_id(&take.root, id)
            .unwrap()
            .is_none()
    );
    std::fs::remove_dir_all(take.root).unwrap();
}

fn live_fault_display() -> u64 {
    mdcap_capture::displays()
        .unwrap()
        .into_iter()
        .find(|display| display.id != 0)
        .unwrap()
        .id
}

#[test]
#[ignore = "requires a Windows desktop and a hardware H.264 MFT"]
#[allow(unsafe_code)]
fn live_slow_disk_recovers_checkpoints_and_counts_admission_drops() {
    use windows::{
        Win32::UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            WindowsAndMessaging::*,
        },
        core::w,
    };

    let display = mdcap_capture::displays()
        .unwrap()
        .into_iter()
        .find(|display| display.id != 0)
        .unwrap();
    thread::scope(|scope| {
        let (stop, stopped) = mpsc::channel::<()>();
        let (ready, started) = mpsc::channel();
        let (x, y) = (display.rect.x + 40, display.rect.y + 40);
        // Maintenance copies on a static desktop reuse the last source QPC. Move a
        // window inside the captured region so the writer can reject fresh pictures.
        // SAFETY: The thread owns the window and pumps its messages until it destroys it.
        scope.spawn(move || unsafe {
            let previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            assert!(
                !previous.0.is_null(),
                "set per-monitor DPI awareness for test window"
            );
            let window = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("mdcap disk pressure"),
                WS_POPUP | WS_VISIBLE | WS_BORDER,
                x,
                y,
                180,
                60,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            ready.send(()).unwrap();
            let mut dx = 0;
            while stopped.recv_timeout(Duration::from_millis(50))
                == Err(mpsc::RecvTimeoutError::Timeout)
            {
                dx = 80 - dx;
                SetWindowPos(
                    window,
                    None,
                    x + dx,
                    y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                )
                .unwrap();
                let mut message = MSG::default();
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = DispatchMessageW(&message);
                }
            }
            DestroyWindow(window).unwrap();
        });
        started.recv_timeout(Duration::from_secs(5)).unwrap();
        let mut take = MediaTake::start(Some(display.id), Some(video::InjectedFault::SlowLiveDisk));
        let first = take.drive(|s, _| s.durable.fragments > 0 || s.phase == Phase::Failed);
        assert_eq!(first.phase, Phase::Running, "{first:?}");
        let pressure = take.drive(|s, _| s.dropped_frames > 0 || s.phase == Phase::Failed);
        assert_eq!(pressure.phase, Phase::Running, "{pressure:?}");
        let resumed = take.drive(|s, _| {
            s.durable.end_100ns > 120_000_000.max(pressure.elapsed_100ns)
                || s.phase == Phase::Failed
        });
        assert_eq!(resumed.phase, Phase::Running, "{resumed:?}");
        take.stop();
        assert_eq!(take.settled().phase, Phase::Finished);
        drop(stop);
        let journal = std::fs::read_to_string(take.root.join("journal.txt")).unwrap();
        let dropped = journal
            .lines()
            .flat_map(|line| line.split_whitespace())
            .find_map(|field| field.strip_prefix("drop_disk=")?.parse::<u64>().ok())
            .unwrap();
        assert!(dropped > 0, "{journal}");
        take.complete();
    });
}

#[test]
#[ignore = "requires a Windows desktop and a hardware H.264 MFT"]
fn live_an_encoder_without_an_initial_idr_fails_instead_of_discarding() {
    let mut take = MediaTake::start(
        Some(live_fault_display()),
        Some(video::InjectedFault::NoInitialIdr),
    );
    take.drive(|s, _| s.elapsed_100ns > 5_000_000);
    take.stop();
    let done = take.settled();
    assert_eq!(done.phase, Phase::Failed);
    assert!(
        matches!(done.reason, Some(Reason::Diagnostic { detail, .. }) if detail.contains("initial IDR"))
    );
    assert_eq!(done.durable.end_100ns, 0);
    drop(take.host);
    std::fs::remove_dir_all(take.root).unwrap();
}

/// A forced codec fallback on the real capture, encoder and sound path: HEVC is asked
/// for and cannot start on any machine, so the take has to be H.264 with the reason on
/// the bar from its first Running status, and sound and picture from the one gate.
#[test]
#[ignore = "requires a Windows desktop, a default audio endpoint and hardware H.264"]
fn live_forced_codec_fallback_records_h264_with_sound_from_the_gate() {
    use mdcap_mux::movie::{Kind, to_100ns};

    let mut take = MediaTake::start(
        Some(live_fault_display()),
        Some(video::InjectedFault::SlowCodecFallback),
    );
    let running = take.drive(|s, _| matches!(s.phase, Phase::Running | Phase::Failed));
    assert_eq!(running.phase, Phase::Running, "{running:?}");
    assert_eq!(
        running.video_warning.as_deref(),
        Some("HEVC first picture timed out · H.264")
    );
    assert_eq!(running.durable, Default::default());
    take.drive(|s, _| s.durable.end_100ns >= 30_000_000 || s.phase == Phase::Failed);
    take.stop();
    let done = take.settled();
    assert_eq!(done.phase, Phase::Finished, "{done:?}");
    assert_eq!(
        done.video_warning.as_deref(),
        Some("HEVC first picture timed out · H.264")
    );
    assert_eq!(done.sound_warning, None);
    // One clip and no second file.
    let media: Vec<_> = files(&take.root)
        .into_iter()
        .filter(|path| {
            path.ends_with(mdcap_library::PART_FILE) || path.ends_with(mdcap_library::CLIP_FILE)
        })
        .collect();
    assert_eq!(media.len(), 1, "{media:?}");
    let movie = take.movie();
    let picture = movie.video().unwrap();
    assert_eq!(&picture.entry[4..8], b"avc3");
    let sound = movie
        .tracks
        .iter()
        .find(|track| track.kind == Kind::Audio)
        .expect("sound track");
    // The sound starts on the gate with the picture's timeline and runs to its end,
    // block after block.
    assert_eq!(sound.samples[0].time, 0);
    assert!(
        sound
            .samples
            .windows(2)
            .all(|pair| pair[1].time == pair[0].time + u64::from(pair[0].duration))
    );
    let tick = to_100ns(1, picture.timescale);
    assert!(to_100ns(sound.end(), sound.timescale) >= picture.end_100ns() - tick);
    assert!(picture.end_100ns() as u64 >= 30_000_000);
    assert!(to_100ns(picture.samples[0].time, picture.timescale) < 5_000_000);
    take.complete();
}

#[test]
#[ignore = "requires a Windows desktop, a default audio endpoint and hardware H.264"]
fn live_audio_setup_and_stop_failures_keep_the_video() {
    for (fault, warning, tracks) in [
        (video::InjectedFault::InvalidAudioConfig, "prepare AAC", 1),
        (
            video::InjectedFault::FinalAudioFailure,
            "injected GetNextPacketSize failure",
            2,
        ),
    ] {
        let mut take = MediaTake::start(Some(live_fault_display()), Some(fault));
        let running = take.drive(|s, _| s.durable.fragments >= 2);
        assert_eq!(running.sound_warning.is_some(), tracks == 1);
        take.stop();
        let done = take.settled();
        assert_eq!(done.phase, Phase::Finished);
        assert!(
            done.sound_warning
                .as_deref()
                .is_some_and(|detail| detail.contains(warning)),
            "{done:?}"
        );
        let movie = take.movie();
        assert_eq!(movie.tracks.len(), tracks);
        if tracks == 2 {
            assert!(
                movie.tracks[0]
                    .end_100ns()
                    .abs_diff(movie.tracks[1].end_100ns())
                    <= 60
            );
        }
        take.complete();
    }
}

#[test]
#[ignore = "requires a Windows desktop and a hardware H.264 MFT"]
fn live_faults_keep_a_playable_prefix_and_report_the_reason() {
    use video::InjectedFault;
    let display = mdcap_capture::displays()
        .unwrap()
        .into_iter()
        .find(|d| d.id != 0)
        .unwrap();
    for fault in [
        InjectedFault::LowDisk,
        InjectedFault::Encoder,
        InjectedFault::DiskFull,
    ] {
        faults_keep_prefix_and_report_reason(Some(display.id), fault);
    }
    stop_fault_quiesces_and_publishes(Some(display.id));
}
