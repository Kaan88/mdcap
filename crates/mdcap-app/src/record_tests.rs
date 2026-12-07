use super::*;
use mdcap_proto::recording::{
    AttemptId, Command, ControlError, DesiredState, Request, RequestId, Selection, Status,
    encode_request,
};
use std::sync::atomic::{AtomicU32, Ordering};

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

struct Client {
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

impl Client {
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
            session: if command == Command::Snapshot {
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

/// Send a request and return the reply's result and status, after any pushes.
fn send<R: Reserve>(
    host: &mut Host<R>,
    client: &mut Client,
    command: Command,
) -> (Result<(), ControlError>, Status, Vec<Out>) {
    let line = client.line(command);
    resend(host, client, &line)
}

fn resend<R: Reserve>(
    host: &mut Host<R>,
    client: &mut Client,
    line: &str,
) -> (Result<(), ControlError>, Status, Vec<Out>) {
    let out = host.frame(client.id, line.as_bytes());
    let Out::To(to, reply) = &out[0] else {
        panic!("first output is the reply")
    };
    assert_eq!(*to, client.id);
    let FromRecorder::Reply(reply) = FromRecorder::decode(reply).unwrap() else {
        panic!("a reply")
    };
    client.session = Some(reply.status.session);
    (reply.result, reply.status, out)
}

fn host(root: &Path) -> Host<Library> {
    Host::new(SessionToken(99), Library(root.to_owned()))
}

fn arm(host: &mut Host<Library>, client: &mut Client) {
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

fn accept(host: &mut Host<Library>, client: &mut Client) -> String {
    let line = client.line(Command::Accept {
        selection: SELECTION,
        options: Options::default(),
    });
    let (result, _, _) = resend(host, client, &line);
    assert_eq!(result, Ok(()));
    line
}

#[test]
fn arm_then_cancel_leaves_no_artifact() {
    let root = scratch();
    let mut host = host(&root);
    host.connected();
    let mut client = Client::new(1);
    arm(&mut host, &mut client);
    let (result, _, out) = send(&mut host, &mut client, Command::Cancel { attempt: ATTEMPT });
    assert_eq!(result, Ok(()));
    assert_eq!(host.recorder().status().phase, Phase::Cancelled);
    assert!(host.lease().is_none());
    assert!(files(&root).is_empty(), "{:?}", files(&root));
    assert_eq!(
        out.len(),
        1,
        "the reply already carries the cancelled status"
    );
    // A duplicate cancel is harmless.
    let (result, _, _) = send(&mut host, &mut client, Command::Cancel { attempt: ATTEMPT });
    assert_eq!(result, Ok(()));
    assert!(!host.should_exit(false));
    host.disconnected();
    assert!(host.should_exit(false));
}

#[test]
fn accept_reserves_exactly_one_id_and_holds_the_lease() {
    let root = scratch();
    let mut host = host(&root);
    host.connected();
    let mut client = Client::new(1);
    arm(&mut host, &mut client);
    let line = accept(&mut host, &mut client);
    let status = host.recorder().status().clone();
    assert_eq!(status.phase, Phase::Running, "{:?}", status.reason);
    let id = status.capture_id.expect("reserved");
    let lease = host.lease().expect("lease held");
    assert_eq!(lease.id, id);
    assert!(lease.marker.exists());
    let before = files(&root);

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
    host.connected();
    let mut client = Client::new(1);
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
    host.connected();
    let mut tray = Client::new(1);
    arm(&mut host, &mut tray);
    accept(&mut host, &mut tray);
    // The tray dies; a new tray connects.
    host.disconnected();
    assert!(
        !host.should_exit(true),
        "a running recording outlives its tray"
    );
    host.connected();
    let mut again = Client::new(2);
    let (result, status, _) = send(&mut host, &mut again, Command::Snapshot);
    assert_eq!(result, Ok(()));
    assert_eq!(status, *host.recorder().status());
    assert_eq!(status.phase, Phase::Running);
    let (result, _, out) = send(
        &mut host,
        &mut again,
        Command::SetDesired {
            selection: SELECTION,
            desired: DesiredState::Paused,
        },
    );
    assert_eq!(result, Ok(()));
    assert_eq!(host.recorder().status().phase, Phase::Paused);
    assert_eq!(out.len(), 1);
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
    assert!(matches!(out.last(), Some(Out::All(line)) if line.contains("failed")));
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
fn a_bad_frame_gets_a_protocol_error() {
    let mut host = host(&scratch());
    let out = host.frame(3, b"nonsense\n");
    assert!(matches!(&out[..], [Out::To(3, line)] if line.contains("record-protocol-error")));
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
fn names_are_per_user_and_per_instance() {
    let pipe = recorder_pipe_name("Kaan K", Some("t1"));
    assert_eq!(pipe, r"\\.\pipe\mdcap-recorder-Kaan_K-t1");
    assert_eq!(recorder_mutex_name(None), r"Local\mdcap-recorder");
}

/// The real process edge: singleton, pipe, reattach, and exit when done.
#[test]
fn pipe_end_to_end() {
    use std::io::{BufRead, BufReader, Read};

    struct Reader(mdcap_capture::PipeConn);
    impl Read for Reader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.0.read(buffer)
        }
    }

    let root = scratch();
    let instance = format!(
        "test-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let (mutex, pipe) = names(Some(&instance));
    let server = {
        let root = root.clone();
        let instance = instance.clone();
        thread::spawn(move || serve(&root, Some(&instance), Duration::from_secs(5)))
    };
    let connect = || {
        for _ in 0..100 {
            if let Ok(conn) = mdcap_capture::connect_recorder(&pipe, 1000) {
                return conn;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("no recorder pipe")
    };
    let exchange = |conn: &mdcap_capture::PipeConn,
                    reader: &mut BufReader<Reader>,
                    client: &mut Client,
                    command: Command| {
        conn.write_all(client.line(command).as_bytes()).unwrap();
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if let FromRecorder::Reply(reply) = FromRecorder::decode(&line).unwrap() {
                client.session = Some(reply.status.session);
                return reply;
            }
        }
    };

    let first = connect();
    assert_eq!(first.server_process_id().unwrap(), std::process::id());
    // The singleton is taken while the recorder runs.
    assert!(mdcap_capture::claim_recorder(&mutex).unwrap().is_none());
    let mut reader = BufReader::new(Reader(first.clone()));
    let mut tray = Client::new(1);
    exchange(&first, &mut reader, &mut tray, Command::Snapshot);
    let reply = exchange(
        &first,
        &mut reader,
        &mut tray,
        Command::Arm {
            attempt: ATTEMPT,
            monitor: 1,
        },
    );
    assert_eq!(reply.result, Ok(()));
    drop(reader);
    drop(first);

    // Reattach after the client vanished: the snapshot shows the armed attempt.
    let second = connect();
    let mut reader = BufReader::new(Reader(second.clone()));
    let mut again = Client::new(2);
    let reply = exchange(&second, &mut reader, &mut again, Command::Snapshot);
    assert_eq!(reply.status.selection, Some(SELECTION));
    assert_eq!(reply.status.phase, Phase::Armed);
    let reply = exchange(
        &second,
        &mut reader,
        &mut again,
        Command::Cancel { attempt: ATTEMPT },
    );
    assert_eq!(reply.result, Ok(()));
    drop(reader);
    drop(second);

    assert_eq!(server.join().unwrap(), exit::OK);
    assert!(files(&root).is_empty());
    // The name is free again.
    assert!(mdcap_capture::claim_recorder(&mutex).unwrap().is_some());
}
