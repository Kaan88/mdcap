//! `mdcap-app record`: the recording process shell (plan step R14a).
//!
//! The process runs on its own, so a tray crash does not end a recording and a restarted tray
//! reattaches over the control pipe and gets a snapshot. It holds:
//!
//! - the per-user singleton object and pipe name from `mdcap-proto::recording` (for the tray to
//!   find the recorder; recovery honours the marker lock instead);
//! - the state machine (`mdcap-model::recording::Recorder`), fed by the control pipe;
//! - the workers. In this step they are fakes that answer each effect at once; only the
//!   reservation is real: Accept runs the R1 start transaction and keeps its
//!   [`StartedRecording`] (the recovery lease) for the life of the process.
//!
//! Usage: `mdcap-app record [--library <dir>] [--instance <name>]`.

use std::{
    collections::{BTreeMap, VecDeque},
    ffi::OsString,
    hash::{BuildHasher, RandomState},
    io,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use mdcap_library::{RecordingStart, StartedRecording, start_recording};
use mdcap_model::{
    geom::Rect,
    ids::CaptureId,
    recording::{Effect, Recorder, WorkerEvent},
};
use mdcap_proto::{
    exit,
    recording::{
        FromRecorder, MAX_FRAME_BYTES, Options, Phase, Reason, SessionToken, Target,
        handle_request, recorder_mutex_name, recorder_pipe_name,
    },
};

/// How long a recorder with no client and nothing armed waits before it exits.
const IDLE_EXIT: Duration = Duration::from_secs(60);

/// Where Accept reserves the recording. A trait so the tests can count calls.
pub trait Reserve {
    type Lease;
    fn reserve(
        &mut self,
        target: Target,
        options: Options,
    ) -> Result<(CaptureId, Self::Lease), Reason>;
}

/// The real reservation: the R1 start transaction in a library folder.
pub struct Library(pub PathBuf);

impl Reserve for Library {
    type Lease = StartedRecording;

    fn reserve(
        &mut self,
        target: Target,
        options: Options,
    ) -> Result<(CaptureId, StartedRecording), Reason> {
        let diagnostic = |error: io::Error| Reason::Diagnostic {
            operation: "reserve".into(),
            detail: error.to_string(),
            code: error.raw_os_error(),
        };
        let time_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        let fields = mdcap_library::local_fields(time_ms).map_err(diagnostic)?;
        let region = match target {
            Target::Region { rect, .. } => rect,
            // The real bounds come with the capture worker (R14b).
            Target::Display(_) | Target::Window { .. } => mdcap_capture::display_bounds()
                .ok()
                .and_then(|bounds| bounds.first().copied())
                .filter(|rect| !rect.is_empty())
                .unwrap_or(Rect {
                    x: 0,
                    y: 0,
                    w: 1,
                    h: 1,
                }),
        };
        let extra = format!(
            "codec={:?}\nframe_rate={:?}\ncursor={}\n",
            options.codec,
            options.frame_rate,
            u8::from(options.cursor)
        );
        let started = start_recording(
            &self.0,
            &RecordingStart {
                time_ms,
                fields,
                region,
                source: "wgc",
                extra_meta: &extra,
            },
        )
        .map_err(diagnostic)?;
        Ok((started.id, started))
    }
}

/// A client connection's number in this process.
pub type ClientId = u64;

/// One message to send: to one client, or to every client.
#[derive(Debug, PartialEq, Eq)]
pub enum Out {
    To(ClientId, String),
    All(String),
}

/// The recorder's logic without the system: commands in, lines out, fake workers in between.
pub struct Host<R: Reserve> {
    recorder: Recorder,
    reserve: R,
    /// The recovery lease, kept until the process exits (R3a will release it after publishing).
    lease: Option<R::Lease>,
    clients: usize,
    exit: bool,
    pushed: u64,
}

impl<R: Reserve> Host<R> {
    pub fn new(session: SessionToken, reserve: R) -> Self {
        Self {
            recorder: Recorder::new(session),
            reserve,
            lease: None,
            clients: 0,
            exit: false,
            pushed: 0,
        }
    }

    #[cfg(test)]
    pub fn recorder(&self) -> &Recorder {
        &self.recorder
    }

    #[cfg(test)]
    pub fn lease(&self) -> Option<&R::Lease> {
        self.lease.as_ref()
    }

    pub fn connected(&mut self) {
        self.clients += 1;
    }

    /// A transport loss is never taken as a verified picker exit (the model's rule).
    pub fn disconnected(&mut self) {
        self.clients = self.clients.saturating_sub(1);
    }

    /// One frame (with its newline) from `client`: its reply, then any status push.
    pub fn frame(&mut self, client: ClientId, frame: &[u8]) -> Vec<Out> {
        let (response, effect) = handle_request(&mut self.recorder, frame);
        let mut out = vec![Out::To(client, encode(&response))];
        if let FromRecorder::Reply(reply) = &response {
            self.pushed = self.pushed.max(reply.status.sequence);
        }
        self.run(effect);
        self.push(&mut out);
        out
    }

    fn push(&mut self, out: &mut Vec<Out>) {
        let status = self.recorder.status();
        if status.sequence != self.pushed {
            self.pushed = status.sequence;
            out.push(Out::All(encode(&FromRecorder::Status(status.clone()))));
        }
    }

    /// The fake workers: each effect answered at once, until no effect is left.
    fn run(&mut self, effect: Option<Effect>) {
        let mut queue: VecDeque<Effect> = effect.into_iter().collect();
        while let Some(effect) = queue.pop_front() {
            let Some(selection) = self.recorder.status().selection else {
                continue;
            };
            let event = match effect {
                Effect::PrepareTarget(_) => Some(WorkerEvent::TargetReady),
                Effect::Reserve { target, options } => {
                    Some(match self.reserve.reserve(target, options) {
                        Ok((id, lease)) => {
                            self.lease = Some(lease);
                            WorkerEvent::Reserved(id)
                        }
                        Err(reason) => WorkerEvent::ReservationFailed(reason),
                    })
                }
                Effect::PrepareMedia(_) => Some(WorkerEvent::StartReady),
                Effect::Stop => Some(WorkerEvent::Drained),
                Effect::Finalize => Some(WorkerEvent::Failed(Reason::Diagnostic {
                    operation: "finish".into(),
                    detail: "this recorder build has no media pipeline yet".into(),
                    code: None,
                })),
                // Nothing on disk to delete yet besides the reservation, which stays leased.
                Effect::Discard | Effect::DiscardEmpty => Some(WorkerEvent::Discarded),
                Effect::Exit => {
                    self.exit = true;
                    None
                }
                Effect::CancelTarget
                | Effect::StartAdmission
                | Effect::ResumeAdmission
                | Effect::CloseAdmission
                | Effect::Quiesce => None,
            };
            if let Some(event) = event
                && let Ok(Some(next)) = self.recorder.worker(selection, event)
            {
                queue.push_back(next);
            }
        }
    }

    /// Whether the process should end: told to, or done with nobody left to read the result.
    pub fn should_exit(&self, idle_timeout: bool) -> bool {
        let phase = self.recorder.status().phase;
        self.exit
            || (self.clients == 0
                && (matches!(
                    phase,
                    Phase::Finished | Phase::Cancelled | Phase::Discarded | Phase::Failed
                ) || (idle_timeout && phase == Phase::Idle)))
    }
}

fn encode(message: &FromRecorder) -> String {
    message.encode().unwrap_or_else(|error| {
        FromRecorder::ProtocolError(error.to_string())
            .encode()
            .expect("a short protocol error encodes")
    })
}

/// A session token no earlier recorder used: random keys from the standard library, the
/// process id and the time.
fn new_session() -> SessionToken {
    let state = RandomState::new();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let high = state.hash_one((std::process::id(), now, 1u8));
    let low = state.hash_one((now, std::process::id(), 2u8));
    SessionToken((u128::from(high) << 64) | u128::from(low))
}

/// Splits a byte stream into frames, each with its newline. A frame longer than the limit is
/// passed on as is (the decoder answers it with a protocol error) and the client is dropped.
#[derive(Default)]
pub struct Framer(Vec<u8>);

impl Framer {
    /// Frames completed by `bytes`, and whether the stream went over the limit.
    pub fn push(&mut self, bytes: &[u8]) -> (Vec<Vec<u8>>, bool) {
        self.0.extend_from_slice(bytes);
        let mut frames = Vec::new();
        while let Some(end) = self.0.iter().position(|&b| b == b'\n') {
            let rest = self.0.split_off(end + 1);
            frames.push(std::mem::replace(&mut self.0, rest));
        }
        if self.0.len() > MAX_FRAME_BYTES {
            frames.push(std::mem::take(&mut self.0));
            return (frames, true);
        }
        (frames, false)
    }
}

enum Input {
    Connected(ClientId, mpsc::Sender<String>),
    Frame(ClientId, Vec<u8>),
    Gone(ClientId),
}

/// The pipe and singleton names for this user and instance.
pub fn names(instance: Option<&str>) -> (String, String) {
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "user".into());
    (
        recorder_mutex_name(instance),
        recorder_pipe_name(&user, instance),
    )
}

pub fn run(args: Vec<OsString>) -> i32 {
    let mut library = None;
    let mut instance = None;
    let mut args = args.into_iter().map(|a| a.into_string());
    while let Some(arg) = args.next() {
        let value = args.next().and_then(Result::ok);
        match (arg.as_deref(), value) {
            (Ok("--library"), Some(value)) => library = Some(PathBuf::from(value)),
            (Ok("--instance"), Some(value)) => instance = Some(value),
            _ => {
                eprintln!("usage: mdcap-app record [--library <dir>] [--instance <name>]");
                return exit::BAD_ARGUMENTS;
            }
        }
    }
    let library = match library.map_or_else(mdcap_library::default_root, Ok) {
        Ok(library) => library,
        Err(error) => {
            eprintln!("record: no library folder: {error}");
            return exit::FAILED;
        }
    };
    serve(&library, instance.as_deref(), IDLE_EXIT)
}

/// Run the recorder until it should exit.
pub fn serve(library: &Path, instance: Option<&str>, idle: Duration) -> i32 {
    let (mutex, pipe) = names(instance);
    let _singleton = match mdcap_capture::claim_recorder(&mutex) {
        Ok(Some(singleton)) => singleton,
        Ok(None) => {
            eprintln!("record: a recorder is already running");
            return exit::FAILED;
        }
        Err(error) => {
            eprintln!("record: {error}");
            return exit::FAILED;
        }
    };
    let mut server = match mdcap_capture::PipeServer::bind(&pipe) {
        Ok(server) => server,
        Err(error) => {
            eprintln!("record: cannot serve {pipe}: {error}");
            return exit::FAILED;
        }
    };
    let (inputs, received) = mpsc::channel();
    thread::spawn(move || {
        let mut next: ClientId = 0;
        while let Ok(conn) = server.accept() {
            next += 1;
            let id = next;
            let (send, outgoing) = mpsc::channel::<String>();
            if inputs.send(Input::Connected(id, send)).is_err() {
                return;
            }
            let writer = conn.clone();
            thread::spawn(move || {
                for line in outgoing {
                    if writer.write_all(line.as_bytes()).is_err() {
                        break;
                    }
                }
            });
            let inputs = inputs.clone();
            thread::spawn(move || {
                let mut framer = Framer::default();
                let mut buffer = [0u8; 4096];
                loop {
                    let n = match conn.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    let (frames, overflow) = framer.push(&buffer[..n]);
                    for frame in frames {
                        let _ = inputs.send(Input::Frame(id, frame));
                    }
                    if overflow {
                        break;
                    }
                }
                let _ = inputs.send(Input::Gone(id));
            });
        }
    });

    let mut host = Host::new(new_session(), Library(library.to_owned()));
    let mut clients: BTreeMap<ClientId, mpsc::Sender<String>> = BTreeMap::new();
    loop {
        let input = match received.recv_timeout(idle) {
            Ok(input) => input,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if host.should_exit(true) {
                    break;
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        match input {
            Input::Connected(id, send) => {
                host.connected();
                clients.insert(id, send);
            }
            Input::Frame(id, frame) => {
                for out in host.frame(id, &frame) {
                    match out {
                        Out::To(id, line) => {
                            if let Some(send) = clients.get(&id) {
                                let _ = send.send(line);
                            }
                        }
                        Out::All(line) => {
                            for send in clients.values() {
                                let _ = send.send(line.clone());
                            }
                        }
                    }
                }
            }
            Input::Gone(id) => {
                if clients.remove(&id).is_some() {
                    host.disconnected();
                }
            }
        }
        if host.should_exit(false) {
            // Let the writers hand over the last lines before the process ends.
            drop(clients);
            thread::sleep(Duration::from_millis(100));
            break;
        }
    }
    exit::OK
}

#[cfg(test)]
#[path = "record_tests.rs"]
mod tests;
