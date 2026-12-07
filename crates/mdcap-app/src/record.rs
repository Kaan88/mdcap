//! `mdcap-app record`: the recording process shell (plan step R14a).
//!
//! The process runs on its own, so a tray crash does not end a recording and a restarted tray
//! reattaches over the control pipe and gets a snapshot. It holds:
//!
//! - the per-user singleton object and pipe (names from `mdcap-proto::recording::recorder_names`,
//!   keyed by user SID and session; recovery honours the marker lock instead);
//! - the state machine (`mdcap-model::recording::Recorder`), fed by the control pipe;
//! - the workers. In this step they are fakes that answer each effect at once; only the
//!   reservation is real: Accept runs the R1 start transaction and keeps its
//!   [`StartedRecording`] (the recovery lease) for the life of the process. The marker's meta
//!   records the recorder's pid and creation time so a reattaching tray can check it.
//!
//! Lifetime contract for spawners (the tray):
//!
//! - With no client, an Idle recorder exits after [`IDLE_EXIT`]; an Arming/Armed one cancels
//!   the attempt and exits after [`ABANDON`] (nothing is on disk in those phases).
//! - Once the take reaches a terminal phase (finished, cancelled, discarded, failed) the
//!   recorder exits as soon as no client is connected. A client that wants the result reads it
//!   from the reply or status push before it disconnects.
//! - A spawner that finds the singleton taken connects and asks for a snapshot. If the pipe
//!   is missing or refuses while the mutex is held, the old recorder is on its way out: retry
//!   for about two seconds, then start a new recorder.
//!
//! Usage: `mdcap-app record --library <dir> [--instance <name>]`. Until R14c wires the tray,
//! `--library` is required so the fake workers never touch the default library.

use std::{
    collections::{BTreeMap, VecDeque},
    ffi::OsString,
    hash::{BuildHasher, RandomState},
    io,
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, mpsc},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use mdcap_library::{RecordingStart, StartedRecording, start_recording};
use mdcap_model::{
    geom::Rect,
    ids::CaptureId,
    recording::{Client, Effect, Recorder, WorkerEvent},
};
use mdcap_proto::{
    exit,
    recording::{
        FromRecorder, MAX_FRAME_BYTES, Options, Phase, Reason, SessionToken, Target, handle_request,
    },
};

/// How long a recorder with no client and nothing armed waits before it exits.
pub const IDLE_EXIT: Duration = Duration::from_secs(60);
/// How long an armed attempt with no client survives before it is cancelled.
pub const ABANDON: Duration = Duration::from_secs(30);
/// How often the control loop looks at the clock when no input arrives.
const TICK: Duration = Duration::from_millis(500);
/// Replies queued for one client before it counts as stuck and is dropped.
pub const MAX_QUEUED: usize = 32;
/// How long the exiting recorder waits for writers to send their last lines.
const FLUSH: Duration = Duration::from_millis(500);
/// The pause after a failed accept.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(50);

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
pub struct Library {
    pub root: PathBuf,
    /// This recorder's pid and creation time, written into the marker's meta.
    pub identity: Option<(u32, u64)>,
}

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
            // A placeholder: the real bounds come with the capture worker (R14b).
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
        let mut extra = format!(
            "codec={:?}\nframe_rate={:?}\ncursor={}\n",
            options.codec,
            options.frame_rate,
            u8::from(options.cursor)
        );
        if let Some((pid, created)) = self.identity {
            extra.push_str(&format!("recorder_pid={pid}\nrecorder_created={created}\n"));
        }
        let started = start_recording(
            &self.root,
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

/// One message to send.
#[derive(Debug, PartialEq, Eq)]
pub enum Out {
    /// A reply, to one client.
    To(ClientId, String),
    /// A status push, to every client.
    All(String),
    /// A status push, to every client but the one whose reply already carries it.
    Others(ClientId, String),
}

/// The recorder's logic without the system: commands in, lines out, fake workers in between.
pub struct Host<R: Reserve> {
    recorder: Recorder,
    reserve: R,
    /// The recovery lease, kept until the process exits (R3a will release it after publishing).
    lease: Option<R::Lease>,
    clients: usize,
    /// Since when no client has been connected.
    alone_since: Option<Instant>,
    exit: bool,
    pushed: u64,
}

impl<R: Reserve> Host<R> {
    pub fn new(session: SessionToken, reserve: R, now: Instant) -> Self {
        let recorder = Recorder::new(session);
        let pushed = recorder.status().sequence;
        Self {
            recorder,
            reserve,
            lease: None,
            clients: 0,
            alone_since: Some(now),
            exit: false,
            pushed,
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
        self.alone_since = None;
    }

    /// A transport loss is never taken as a verified picker exit (the model's rule); only
    /// [`Host::tick`] gives up on an abandoned attempt.
    pub fn disconnected(&mut self, now: Instant) {
        self.clients = self.clients.saturating_sub(1);
        if self.clients == 0 {
            self.alone_since = Some(now);
        }
    }

    /// One frame (with its newline) from `client`: its reply, then any status pushes.
    pub fn frame(&mut self, client: ClientId, frame: &[u8]) -> Vec<Out> {
        let (response, effect) = handle_request(&mut self.recorder, frame);
        let mut out = vec![Out::To(client, encode(&response))];
        if let FromRecorder::Reply(reply) = &response
            && reply.status.sequence != self.pushed
        {
            self.pushed = reply.status.sequence;
            out.push(Out::Others(
                client,
                encode(&FromRecorder::Status(reply.status.clone())),
            ));
        }
        self.run(effect);
        self.push(&mut out);
        out
    }

    /// The clock: an Arming/Armed attempt alone for [`ABANDON`] is cancelled (client lost).
    pub fn tick(&mut self, now: Instant) -> Vec<Out> {
        let status = self.recorder.status();
        if self.alone_for(now) >= Some(ABANDON)
            && matches!(status.phase, Phase::Arming | Phase::Armed)
            && let Some(selection) = status.selection
        {
            let effect = self.recorder.client_lost(Client::Picker(selection.attempt));
            self.run(effect);
            // Nothing is on disk before Accept; nobody is left to read the result.
            self.exit = true;
        }
        let mut out = Vec::new();
        self.push(&mut out);
        out
    }

    fn alone_for(&self, now: Instant) -> Option<Duration> {
        self.alone_since
            .filter(|_| self.clients == 0)
            .map(|since| now.saturating_duration_since(since))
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

    /// Whether the process should end: told to, done with nobody left to read the result, or
    /// idle and alone for [`IDLE_EXIT`].
    pub fn should_exit(&self, now: Instant) -> bool {
        let phase = self.recorder.status().phase;
        self.exit
            || (self.clients == 0
                && (matches!(
                    phase,
                    Phase::Finished | Phase::Cancelled | Phase::Discarded | Phase::Failed
                ) || (phase == Phase::Idle && self.alone_for(now) >= Some(IDLE_EXIT))))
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

/// One client's outgoing lines: replies in order, bounded, and at most one pending status
/// (a newer status replaces an unsent one, since each is a full snapshot).
#[derive(Default)]
pub struct Outbox {
    state: Mutex<OutState>,
    ready: Condvar,
}

#[derive(Default)]
struct OutState {
    replies: VecDeque<String>,
    status: Option<String>,
    closed: bool,
    drained: bool,
}

impl Outbox {
    /// Queue a reply. `false` when the client has [`MAX_QUEUED`] unsent replies: drop it.
    pub fn reply(&self, line: String) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.replies.len() >= MAX_QUEUED {
            return false;
        }
        state.replies.push_back(line);
        self.ready.notify_one();
        true
    }

    pub fn status(&self, line: String) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.status = Some(line);
        self.ready.notify_one();
    }

    pub fn close(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).closed = true;
        self.ready.notify_all();
    }

    /// The writer is done (sent everything, or its pipe failed).
    pub fn finish(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).drained = true;
        self.ready.notify_all();
    }

    /// Wait until the writer has sent what was queued before [`Outbox::close`], or `deadline`.
    pub fn wait_drained(&self, deadline: Instant) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while !state.drained {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            state = self
                .ready
                .wait_timeout(state, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        true
    }

    /// The next line to write; once closed, what is left and then `None`.
    pub fn next(&self) -> Option<String> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(line) = state.replies.pop_front().or_else(|| state.status.take()) {
                return Some(line);
            }
            if state.closed {
                state.drained = true;
                self.ready.notify_all();
                return None;
            }
            state = self.ready.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// Accept clients for ever: an error or a panic in one accept (or in handing the client on)
/// costs only that attempt; the loop backs off and goes on. Returns when `deliver` says the
/// control loop is gone.
pub fn accept_loop<C>(
    mut accept: impl FnMut() -> io::Result<C>,
    mut deliver: impl FnMut(C) -> bool,
    backoff: Duration,
) {
    loop {
        match panic::catch_unwind(AssertUnwindSafe(|| accept().map(&mut deliver))) {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => return,
            Ok(Err(_)) | Err(_) => thread::sleep(backoff),
        }
    }
}

enum Input {
    Connected(ClientId, Arc<Outbox>, mdcap_capture::PipeConn),
    Frame(ClientId, Vec<u8>),
    Gone(ClientId),
}

/// Spawn the writer and reader threads of one connection.
fn attach(id: ClientId, conn: mdcap_capture::PipeConn, inputs: &mpsc::Sender<Input>) -> bool {
    let outbox = Arc::new(Outbox::default());
    if inputs
        .send(Input::Connected(id, outbox.clone(), conn.clone()))
        .is_err()
    {
        return false;
    }
    let writer = conn.clone();
    thread::spawn(move || {
        while let Some(line) = outbox.next() {
            if writer.write_all(line.as_bytes()).is_err() {
                break;
            }
        }
        outbox.finish();
        writer.shutdown();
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
    true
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
                eprintln!("usage: mdcap-app record --library <dir> [--instance <name>]");
                return exit::BAD_ARGUMENTS;
            }
        }
    }
    // Required until R14c, so the fake workers never touch the default library.
    let Some(library) = library else {
        eprintln!("usage: mdcap-app record --library <dir> [--instance <name>]");
        return exit::BAD_ARGUMENTS;
    };
    serve(&library, instance.as_deref())
}

/// Run the recorder until it should exit.
pub fn serve(library: &Path, instance: Option<&str>) -> i32 {
    let (mutex, pipe) = match mdcap_capture::recorder_names(instance) {
        Ok(names) => names,
        Err(error) => {
            eprintln!("record: no user identity: {error}");
            return exit::FAILED;
        }
    };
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
    {
        let inputs = inputs.clone();
        thread::spawn(move || {
            let mut next: ClientId = 0;
            accept_loop(
                || server.accept(),
                |conn| {
                    next += 1;
                    attach(next, conn, &inputs)
                },
                ACCEPT_BACKOFF,
            );
        });
    }

    let library = Library {
        root: library.to_owned(),
        identity: mdcap_capture::process_identity().ok(),
    };
    let mut host = Host::new(new_session(), library, Instant::now());
    let mut clients: BTreeMap<ClientId, (Arc<Outbox>, mdcap_capture::PipeConn)> = BTreeMap::new();
    let drop_client = |clients: &mut BTreeMap<_, (Arc<Outbox>, mdcap_capture::PipeConn)>,
                       host: &mut Host<Library>,
                       id: ClientId| {
        if let Some((outbox, conn)) = clients.remove(&id) {
            outbox.close();
            conn.shutdown();
            host.disconnected(Instant::now());
        }
    };
    loop {
        // `inputs` is still held here, so the channel never disconnects.
        let out = match received.recv_timeout(TICK) {
            Ok(Input::Connected(id, outbox, conn)) => {
                host.connected();
                clients.insert(id, (outbox, conn));
                Vec::new()
            }
            Ok(Input::Frame(id, frame)) => host.frame(id, &frame),
            Ok(Input::Gone(id)) => {
                drop_client(&mut clients, &mut host, id);
                Vec::new()
            }
            Err(_) => host.tick(Instant::now()),
        };
        let mut stuck = Vec::new();
        for out in out {
            match out {
                Out::To(id, line) => {
                    if let Some((outbox, _)) = clients.get(&id)
                        && !outbox.reply(line)
                    {
                        stuck.push(id);
                    }
                }
                Out::All(line) => {
                    for (outbox, _) in clients.values() {
                        outbox.status(line.clone());
                    }
                }
                Out::Others(except, line) => {
                    for (id, (outbox, _)) in &clients {
                        if *id != except {
                            outbox.status(line.clone());
                        }
                    }
                }
            }
        }
        for id in stuck {
            drop_client(&mut clients, &mut host, id);
        }
        if host.should_exit(Instant::now()) {
            break;
        }
    }
    // Flush: let each writer send the final reply and status, for at most FLUSH.
    let deadline = Instant::now() + FLUSH;
    for (outbox, _) in clients.values() {
        outbox.close();
    }
    for (outbox, conn) in clients.values() {
        outbox.wait_drained(deadline);
        conn.shutdown();
    }
    drop(inputs);
    exit::OK
}

#[cfg(test)]
#[path = "record_tests.rs"]
mod tests;
