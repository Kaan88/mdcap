//! `mdcap-app record`: the recording process and control pipe.
//!
//! The process runs on its own, so a tray crash does not end a recording and a restarted tray
//! reattaches over the control pipe and gets a snapshot. It holds:
//!
//! - the per-user singleton object and pipe (names from `mdcap-proto::recording::recorder_names`,
//!   keyed by user SID and session; recovery honours the marker lock instead);
//! - the state machine (`mdcap-model::recording::Recorder`), fed by the control pipe;
//! - a worker that owns the capture pipeline, reservation and recovery lease.
//!
//! Lifetime contract for spawners (the tray):
//!
//! - With no active client, an Idle recorder exits after [`IDLE_EXIT`]; passive watchers do not
//!   keep it alive. An Arming/Armed attempt is cancelled if its picker disconnects, exits,
//!   or reaches [`ABANDON`].
//! - In a terminal phase the recorder exits after outstanding work settles and no active client
//!   remains. The bounded exit flush delivers final status to passive watchers.
//! - A spawner that finds the singleton taken connects and asks for a snapshot. If the pipe
//!   is missing or refuses while the mutex is held, the old recorder is on its way out: retry
//!   for about two seconds, then start a new recorder.
//!
//! Usage: `mdcap-app record --library <dir> [--instance <name>]`. Until the tray is wired,
//! `--library` is required.

use std::os::windows::ffi::OsStrExt;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    ffi::OsString,
    hash::{BuildHasher, RandomState},
    io,
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, mpsc},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use mdcap_model::{
    ids::CaptureId,
    recording::{
        Client, Command, ControlError, DesiredState, Effect, Reason, Recorder, Selection, Status,
        WorkerEvent,
    },
};
use mdcap_proto::{
    exit,
    recording::{
        AttemptId, FromRecorder, MAX_FRAME_BYTES, Phase, SessionToken, decode_request,
        handle_request_with,
    },
};

#[allow(unsafe_code)]
#[path = "record/ui.rs"]
mod ui;

#[path = "record/video.rs"]
mod video;

/// How long an idle recorder with no active client waits before it exits.
pub const IDLE_EXIT: Duration = Duration::from_secs(60);
/// Maximum picker silence while armed. The picker sends periodic snapshots while choosing.
pub const ABANDON: Duration = Duration::from_secs(30);
/// How often the control loop looks at the clock when no input arrives.
const TICK: Duration = Duration::from_millis(500);
const HDR_STOP_NOTICE: Duration = Duration::from_millis(1_500);
const CONTROLS_GRACE: Duration = Duration::from_secs(10);
/// Replies queued for one client before it counts as stuck and is dropped.
pub const MAX_QUEUED: usize = 32;
/// Frames and connection events waiting for the control thread.
const MAX_INPUTS: usize = 128;
/// How long the exiting recorder waits for writers to send their last lines.
const FLUSH: Duration = Duration::from_millis(500);
/// The pause after a failed accept.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(50);

pub(crate) trait Effects {
    fn require_settings_file(&mut self) {}
    fn dispatch(&mut self, selection: Selection, effect: Effect) -> Dispatch;

    fn reserve_application(
        &mut self,
        selection: Selection,
        effect: Effect,
        _: &mdcap_model::recording::ApplicationIdentity,
    ) -> Dispatch {
        self.dispatch(selection, effect)
    }

    fn validate(&self, _: &Command, _: &Status) -> Result<(), ControlError> {
        Ok(())
    }
}

pub(crate) enum Dispatch {
    Pending,
    Done(Option<WorkerEvent>),
}

struct WorkerUpdate {
    selection: Selection,
    event: Option<WorkerEvent>,
    settled: bool,
    minimized_at: Option<u64>,
}

#[derive(Clone)]
struct WorkerUpdates {
    pending: Arc<Mutex<VecDeque<WorkerUpdate>>>,
    wake: mpsc::SyncSender<Input>,
}

impl WorkerUpdates {
    fn new(wake: mpsc::SyncSender<Input>) -> Self {
        Self {
            pending: Arc::default(),
            wake,
        }
    }

    fn send(&self, update: WorkerUpdate) {
        // Keep the newest cumulative telemetry between state transitions. Control
        // events and settlements stay in order even when the input pipe is full.
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let wake = pending.is_empty();
        let kind = WorkerUpdates::telemetry(&update);
        if let Some(kind) = kind
            && let Some(previous) = pending
                .iter_mut()
                .rev()
                .take_while(|old| {
                    old.selection == update.selection && Self::telemetry(old).is_some()
                })
                .find(|old| Self::telemetry(old) == Some(kind))
        {
            *previous = update;
        } else {
            pending.push_back(update);
        }
        drop(pending);
        if wake {
            let _ = self.wake.try_send(Input::Ui);
        }
    }

    fn telemetry(update: &WorkerUpdate) -> Option<std::mem::Discriminant<WorkerEvent>> {
        match &update.event {
            Some(
                event @ (WorkerEvent::Flushed(_)
                | WorkerEvent::Progress { .. }
                | WorkerEvent::SoundLevel(_)),
            ) if !update.settled => Some(std::mem::discriminant(event)),
            _ => None,
        }
    }

    fn take(&self) -> VecDeque<WorkerUpdate> {
        std::mem::take(
            &mut *self
                .pending
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        )
    }
}

/// A client connection's number in this process.
pub type ClientId = u64;

/// One message to send.
#[derive(Debug, PartialEq, Eq)]
pub enum Out {
    /// A reply or protocol error, to one client.
    To {
        client: ClientId,
        line: String,
        has_status: bool,
    },
    /// A status push, to every client.
    All(String),
    /// A status push, to every client but the one whose reply already carries it.
    Others(ClientId, String),
}

struct Picker {
    client: ClientId,
    attempt: AttemptId,
    identity: Option<(u32, u64)>,
    armed_at: Instant,
}

/// The recorder serializes client requests and worker updates.
pub(crate) struct Host<W: Effects> {
    recorder: Recorder,
    worker: W,
    pending: usize,
    clients: BTreeSet<ClientId>,
    watchers: BTreeSet<ClientId>,
    picker: Option<Picker>,
    /// Since when no active (non-watcher) client has been connected.
    alone_since: Option<Instant>,
    exit: bool,
    pushed: u64,
    local_sequence: u64,
    completion: Option<(CaptureId, bool)>,
    pub(crate) library_identity: Option<String>,
    stop_on_picker_loss: bool,
    accepted_picker: Option<ClientId>,
    controls_lost_since: Option<Instant>,
    failsafe_triggered: bool,
    resumed_at: Option<u64>,
}

impl<W: Effects> Host<W> {
    pub(crate) fn new(session: SessionToken, worker: W, now: Instant) -> Self {
        let recorder = Recorder::new(session);
        let pushed = recorder.status().sequence;
        Self {
            recorder,
            worker,
            pending: 0,
            clients: BTreeSet::new(),
            watchers: BTreeSet::new(),
            picker: None,
            alone_since: Some(now),
            exit: false,
            pushed,
            local_sequence: 0,
            completion: None,
            library_identity: None,
            stop_on_picker_loss: false,
            accepted_picker: None,
            controls_lost_since: None,
            failsafe_triggered: false,
            resumed_at: None,
        }
    }

    #[cfg(test)]
    pub fn recorder(&self) -> &Recorder {
        &self.recorder
    }

    pub fn connected(&mut self, client: ClientId) {
        self.clients.insert(client);
    }

    pub fn disconnected(&mut self, client: ClientId, now: Instant) -> Vec<Out> {
        let was_watcher = self.watchers.remove(&client);
        if self.clients.remove(&client)
            && self.clients.len() == self.watchers.len()
            && (!was_watcher || self.alone_since.is_none())
        {
            self.alone_since = Some(now);
        }
        if self
            .picker
            .as_ref()
            .is_some_and(|picker| picker.client == client)
        {
            return self.cancel_picker();
        }
        if self.stop_on_picker_loss && self.accepted_picker == Some(client) {
            self.accepted_picker = None;
            return self.local(ui::Action::Stop);
        }
        Vec::new()
    }

    /// One frame (with its newline) from `client`: its reply, then any status pushes.
    pub fn frame(
        &mut self,
        client: ClientId,
        frame: &[u8],
        now: Instant,
        identity: impl FnOnce() -> Option<(u32, u64)>,
    ) -> Vec<Out> {
        if !self.clients.contains(&client) {
            return Vec::new();
        }
        let was_idle = self.recorder.status().phase == Phase::Idle;
        let was_paused = self.recorder.status().desired == Some(DesiredState::Paused);
        let request = std::str::from_utf8(frame)
            .ok()
            .and_then(|line| decode_request(line).ok());
        let (response, effect) =
            handle_request_with(&mut self.recorder, frame, |command, status| {
                if let Command::CheckLibrary { identity } = command {
                    let base = identity
                        .strip_suffix("~settings-present")
                        .unwrap_or(identity);
                    return if self.library_identity.as_deref() == Some(base) {
                        Ok(())
                    } else {
                        Err(ControlError::Unsupported)
                    };
                }
                self.worker.validate(command, status)
            });
        self.note_resume(was_paused);
        if let Some(request) = request
            && matches!(&response, FromRecorder::Reply(reply) if reply.result.is_ok())
        {
            if matches!(&request.command, Command::CheckLibrary { identity } if identity.ends_with("~settings-present"))
            {
                self.worker.require_settings_file();
            }
            if self.stop_on_picker_loss
                && matches!(
                    request.command,
                    Command::Accept { .. } | Command::AcceptApplication { .. }
                )
                && self
                    .picker
                    .as_ref()
                    .is_some_and(|picker| picker.client == client)
            {
                self.accepted_picker = Some(client);
            }
            if request.command == Command::Watch {
                self.watchers.insert(client);
                self.controls_lost_since = None;
                if self.clients.len() == self.watchers.len() && self.alone_since.is_none() {
                    self.alone_since = Some(now);
                }
            } else if matches!(
                request.command,
                Command::Arm { .. }
                    | Command::ArmApplication { .. }
                    | Command::Retarget { .. }
                    | Command::Accept { .. }
                    | Command::AcceptApplication { .. }
            ) && self.watchers.remove(&client)
            {
                self.alone_since = None;
            }
        }
        if let Some(picker) = &mut self.picker
            && picker.client == client
            && matches!(&response, FromRecorder::Reply(reply) if reply.result.is_ok())
        {
            picker.armed_at = now;
        }
        let status = self.recorder.status();
        if was_idle
            && status.phase == Phase::Arming
            && let Some(selection) = status.selection
        {
            self.picker = Some(Picker {
                client,
                attempt: selection.attempt,
                identity: identity(),
                armed_at: now,
            });
        }
        let (line, has_status) = encode(&response);
        let mut out = vec![Out::To {
            client,
            line,
            has_status,
        }];
        if has_status
            && let FromRecorder::Reply(reply) = &response
            && reply.status.sequence != self.pushed
        {
            self.pushed = reply.status.sequence;
            out.push(Out::Others(
                client,
                encode(&FromRecorder::Status(reply.status.clone())).0,
            ));
        }
        self.run(effect);
        if !matches!(self.recorder.status().phase, Phase::Arming | Phase::Armed) {
            self.picker = None;
        }
        self.push(&mut out);
        out
    }

    /// Check the picker process and the time limit even while other clients are connected.
    pub fn tick(&mut self, now: Instant, is_alive: impl FnOnce((u32, u64)) -> bool) -> Vec<Out> {
        if let Some(picker) = &self.picker
            && (now.saturating_duration_since(picker.armed_at) >= ABANDON
                || picker.identity.is_some_and(|identity| !is_alive(identity)))
        {
            return self.cancel_picker();
        }
        let status = self.recorder.status();
        if status.controls_unavailable
            && self.watchers.is_empty()
            && matches!(
                status.phase,
                Phase::Starting | Phase::Running | Phase::Paused
            )
        {
            let since = *self.controls_lost_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= CONTROLS_GRACE
                && let Some(selection) = status.selection
            {
                self.failsafe_triggered = true;
                return self.worker_update(WorkerUpdate {
                    selection,
                    settled: false,
                    minimized_at: None,
                    event: Some(WorkerEvent::ControlsUnavailableStop),
                });
            }
        } else {
            self.controls_lost_since = None;
        }
        Vec::new()
    }

    fn cancel_picker(&mut self) -> Vec<Out> {
        if let Some(picker) = self.picker.take() {
            let effect = self.recorder.client_lost(Client::Picker(picker.attempt));
            self.run(effect);
        }
        let mut out = Vec::new();
        self.push(&mut out);
        out
    }

    fn alone_for(&self, now: Instant) -> Option<Duration> {
        self.alone_since
            .map(|since| now.saturating_duration_since(since))
    }

    fn push(&mut self, out: &mut Vec<Out>) {
        let status = self.recorder.status();
        if status.sequence != self.pushed {
            self.pushed = status.sequence;
            out.push(Out::All(encode(&FromRecorder::Status(status.clone())).0));
        }
    }

    fn run(&mut self, mut effect: Option<Effect>) {
        while let Some(next) = effect.take() {
            let Some(selection) = self.recorder.status().selection else {
                break;
            };
            if next == Effect::Exit {
                self.exit = true;
                break;
            }
            let dispatch = match (next, self.recorder.application()) {
                (Effect::Reserve { .. }, Some(application)) => {
                    self.worker
                        .reserve_application(selection, next, application)
                }
                _ => self.worker.dispatch(selection, next),
            };
            match dispatch {
                Dispatch::Pending => self.pending += 1,
                Dispatch::Done(event) => {
                    effect = event.and_then(|event| self.apply_worker_event(selection, event));
                }
            }
        }
    }

    fn note_resume(&mut self, was_paused: bool) {
        if was_paused && self.recorder.status().desired == Some(DesiredState::Running) {
            self.resumed_at = Some(video::availability_ticks());
        }
    }

    fn local(&mut self, action: ui::Action) -> Vec<Out> {
        use mdcap_model::recording::{Request, RequestId};
        let status = self.recorder.status();
        if status.reason == Some(Reason::HdrModeChanged) {
            return Vec::new();
        }
        let Some(selection) = status.selection else {
            return Vec::new();
        };
        if action == ui::Action::Unavailable {
            return self.worker_update(WorkerUpdate {
                selection,
                settled: false,
                minimized_at: None,
                event: Some(WorkerEvent::Warning(Some(
                    mdcap_model::recording::Reason::Diagnostic {
                        operation: "recording controls".into(),
                        detail: "controls could not be presented safely".into(),
                        code: None,
                    },
                ))),
            });
        }
        let command = match action {
            ui::Action::Stop => Command::SetDesired {
                selection,
                desired: DesiredState::Stopped,
            },
            ui::Action::Pause | ui::Action::Resume => Command::SetDesired {
                selection,
                desired: if action == ui::Action::Pause {
                    DesiredState::Paused
                } else {
                    DesiredState::Running
                },
            },
            ui::Action::Discard => Command::RequestDiscard { selection },
            ui::Action::Answer(confirm, confirmation) => Command::AnswerDiscard {
                selection,
                confirmation,
                confirm,
            },
            ui::Action::Unavailable => unreachable!(),
        };
        self.local_sequence += 1;
        let request = Request {
            session: Some(status.session),
            id: RequestId {
                client: u64::MAX,
                session_nonce: status.session.0,
                sequence: self.local_sequence,
            },
            command,
        };
        let was_paused = status.desired == Some(DesiredState::Paused);
        let (_, effect) = self.recorder.request_with(request, |command, status| {
            self.worker.validate(command, status)
        });
        self.note_resume(was_paused);
        self.run(effect);
        let mut out = Vec::new();
        self.push(&mut out);
        out
    }

    fn worker_update(&mut self, update: WorkerUpdate) -> Vec<Out> {
        if update.settled {
            self.pending -= 1;
        }
        // Native edges queued before Resume cannot close the new admission. The result
        // of the fresh availability check on Resume itself carries no event timestamp.
        if update
            .minimized_at
            .zip(self.resumed_at)
            .is_some_and(|(event, resume)| event <= resume)
        {
            return Vec::new();
        }
        let effect = update
            .event
            .and_then(|event| self.apply_worker_event(update.selection, event));
        self.run(effect);
        let mut out = Vec::new();
        self.push(&mut out);
        out
    }

    fn apply_worker_event(&mut self, selection: Selection, event: WorkerEvent) -> Option<Effect> {
        let status = self.recorder.status();
        if status.selection == Some(selection)
            && status.reason == Some(Reason::TargetMinimized)
            && let WorkerEvent::Warning(Some(Reason::Diagnostic {
                operation,
                detail,
                code,
            })) = &event
        {
            eprintln!(
                "record: warning during automatic pause: {operation}: {detail} (code {code:?})"
            );
        }
        let editor = match event {
            WorkerEvent::Published => Some(true),
            WorkerEvent::PrefixKept { .. }
                if !matches!(
                    self.recorder.status().reason,
                    Some(
                        mdcap_model::recording::Reason::DiscardFailed { .. }
                            | mdcap_model::recording::Reason::DiscardPending { .. }
                    )
                ) =>
            {
                Some(false)
            }
            _ => None,
        };
        let effect = self.recorder.worker(selection, event).ok()?;
        if let Some(editor) = editor
            && let Some(id) = self.recorder.status().capture_id
        {
            self.completion = Some((id, editor));
        }
        effect
    }

    /// Exit only once workers settle and no active clients remain; flush passive watchers.
    pub fn should_exit(&self, now: Instant) -> bool {
        let phase = self.recorder.status().phase;
        self.pending == 0
            && (self.exit
                || (self.clients.len() == self.watchers.len()
                    && matches!(
                        phase,
                        Phase::Finished | Phase::Cancelled | Phase::Discarded | Phase::Failed
                    ))
                || (phase == Phase::Idle
                    && self.clients.len() == self.watchers.len()
                    && self.alone_for(now) >= Some(IDLE_EXIT)))
    }
}

/// The line to transmit and whether it is a reply carrying a full snapshot.
fn encode(message: &FromRecorder) -> (String, bool) {
    match message.encode() {
        Ok(line) => (line, matches!(message, FromRecorder::Reply(_))),
        Err(error) => (
            FromRecorder::ProtocolError(error.to_string())
                .encode()
                .expect("a short protocol error encodes"),
            false,
        ),
    }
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
            if end >= MAX_FRAME_BYTES {
                self.0.clear();
                return (frames, true);
            }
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
    pub fn reply(&self, line: String, has_status: bool) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.replies.len() >= MAX_QUEUED {
            return false;
        }
        if has_status {
            state.status = None;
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
/// control loop is gone or accept is interrupted for shutdown.
pub fn accept_loop<C>(
    mut accept: impl FnMut() -> io::Result<C>,
    mut deliver: impl FnMut(C) -> bool,
    backoff: Duration,
) {
    loop {
        match panic::catch_unwind(AssertUnwindSafe(|| accept().map(&mut deliver))) {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => return,
            Ok(Err(error)) if error.kind() == io::ErrorKind::Interrupted => return,
            Ok(Err(_)) | Err(_) => thread::sleep(backoff),
        }
    }
}

enum Input {
    Connected(ClientId, Arc<Outbox>, mdcap_capture::PipeConn),
    Frame(ClientId, Vec<u8>),
    Gone(ClientId),
    Ui,
}
fn publish_controls_ready<T>(
    ready: &mpsc::SyncSender<T>,
    result: T,
    wake: &mpsc::SyncSender<Input>,
) {
    let _ = ready.send(result);
    let _ = wake.try_send(Input::Ui);
}
fn start_controls_async<T: Send + 'static>(
    start: impl FnOnce() -> io::Result<T> + Send + 'static,
    wake: mpsc::SyncSender<Input>,
    timeout: Duration,
) -> (mpsc::Receiver<io::Result<T>>, Instant) {
    let (tx, rx) = mpsc::sync_channel(1);
    thread::spawn(move || publish_controls_ready(&tx, start(), &wake));
    (rx, Instant::now() + timeout)
}
fn poll_controls_start<T>(
    rx: &mpsc::Receiver<io::Result<T>>,
    deadline: Instant,
    now: Instant,
) -> Option<io::Result<T>> {
    match rx.try_recv() {
        Ok(result) => Some(result),
        Err(mpsc::TryRecvError::Disconnected) => {
            Some(Err(io::Error::other("controls thread stopped")))
        }
        Err(mpsc::TryRecvError::Empty) if now >= deadline => {
            Some(Err(io::Error::other("controls startup timed out")))
        }
        Err(mpsc::TryRecvError::Empty) => None,
    }
}

#[cfg(not(test))]
const INITIAL_COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(test)]
const INITIAL_COMMAND_TIMEOUT: Duration = Duration::from_millis(300);

/// Start both workers before publishing the connection. The reader waits until Connected
/// is queued so that a fast peer cannot send frames or leave before the host sees it.
fn attach(
    id: ClientId,
    conn: mdcap_capture::PipeConn,
    inputs: &mpsc::SyncSender<Input>,
    mut spawn: impl FnMut(Box<dyn FnOnce() + Send>) -> io::Result<thread::JoinHandle<()>>,
) -> bool {
    let outbox = Arc::new(Outbox::default());
    let writer = conn.clone();
    let outgoing = outbox.clone();
    let writer = match spawn(Box::new(move || {
        while let Some(line) = outgoing.next() {
            if writer.write_all(line.as_bytes()).is_err() {
                break;
            }
        }
        outgoing.finish();
        writer.shutdown();
    })) {
        Ok(writer) => writer,
        Err(error) => {
            eprintln!("record: cannot start a pipe writer: {error}");
            return true;
        }
    };
    let (start, ready) = mpsc::channel();
    let incoming = inputs.clone();
    let reader = conn.clone();
    let reader = match spawn(Box::new(move || {
        if ready.recv().is_err() {
            return;
        }
        let mut framer = Framer::default();
        let mut buffer = [0u8; 4096];
        let deadline = Instant::now() + INITIAL_COMMAND_TIMEOUT;
        let mut registered = false;
        loop {
            let result = if registered {
                reader.read(&mut buffer)
            } else {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    Err(io::ErrorKind::TimedOut.into())
                } else {
                    reader.read_timeout(
                        &mut buffer,
                        remaining
                            .as_millis()
                            .saturating_add(1)
                            .min(u128::from(u32::MAX - 1)) as u32,
                    )
                }
            };
            let n = match result {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            let (frames, overflow) = framer.push(&buffer[..n]);
            for frame in frames {
                registered |= std::str::from_utf8(&frame)
                    .ok()
                    .and_then(|line| decode_request(line).ok())
                    .is_some_and(|request| {
                        !matches!(
                            request.command,
                            Command::Snapshot
                                | Command::CheckLibrary { .. }
                                | Command::Malformed
                                | Command::Unsupported
                        )
                    });
                if incoming.send(Input::Frame(id, frame)).is_err() {
                    return;
                }
            }
            if overflow {
                break;
            }
        }
        let _ = incoming.send(Input::Gone(id));
    })) {
        Ok(reader) => reader,
        Err(error) => {
            eprintln!("record: cannot start a pipe reader: {error}");
            outbox.close();
            conn.shutdown();
            let _ = writer.join();
            return true;
        }
    };
    // A full queue should backpressure readers without blocking the listener during shutdown.
    if let Err(error) = inputs.try_send(Input::Connected(id, outbox.clone(), conn.clone())) {
        drop(start);
        outbox.close();
        conn.shutdown();
        let _ = reader.join();
        let _ = writer.join();
        return matches!(error, mpsc::TrySendError::Full(_));
    }
    let _ = start.send(());
    true
}

pub fn run(args: Vec<OsString>) -> i32 {
    let mut library = None;
    let mut instance = None;
    let mut stop_on_picker_loss = false;
    let mut args = args.into_iter().map(|a| a.into_string());
    while let Some(arg) = args.next() {
        let value = args.next().and_then(Result::ok);
        match (arg.as_deref(), value) {
            (Ok("--library"), Some(value)) => library = Some(PathBuf::from(value)),
            (Ok("--instance"), Some(value))
                if instance.is_none() && mdcap::args::valid_instance(&value) =>
            {
                instance = Some(value)
            }
            (Ok("--stop-on-picker-loss"), Some(value)) if value == "1" => {
                stop_on_picker_loss = true
            }
            _ => {
                eprintln!("usage: mdcap-app record --library <dir> [--instance <name>]");
                return exit::BAD_ARGUMENTS;
            }
        }
    }
    // The tray will supply the library when it starts the recorder.
    let Some(library) = library else {
        eprintln!("usage: mdcap-app record --library <dir> [--instance <name>]");
        return exit::BAD_ARGUMENTS;
    };
    if stop_on_picker_loss && instance.is_none() {
        return exit::BAD_ARGUMENTS;
    }
    serve_with_options(&library, instance.as_deref(), stop_on_picker_loss)
}

/// How a recorder hands its finished recordings to the completion process: a detached
/// `mdcap-app complete` that it never waits for.
#[derive(Clone)]
pub(crate) struct Completion {
    /// This recorder's `--instance`, when it is a test recorder.
    instance: Option<String>,
}

impl Completion {
    pub(crate) fn new(instance: Option<&str>) -> Self {
        Self {
            instance: instance.map(str::to_owned),
        }
    }

    /// One pass over what earlier completions left undone, at every recorder start.
    fn retry(&self, root: &Path) {
        if let Err(error) = crate::completion::spawn_retry(root, self.instance.as_deref()) {
            crate::completion::log(root, &format!("Cannot start the completion retry: {error}"));
        }
    }
}

/// Run the recorder until it should exit.
fn serve_with_options(library: &Path, instance: Option<&str>, stop_on_picker_loss: bool) -> i32 {
    let completion = Completion::new(instance);
    serve_inner(
        library,
        Some(&completion),
        instance,
        stop_on_picker_loss,
        |root, updates| video::Worker::spawn(root, updates, instance),
        Arc::new(ui::Controls::start),
        Duration::from_secs(5),
    )
}

pub(crate) fn canonical_library(root: &Path) -> io::Result<(PathBuf, String)> {
    std::fs::create_dir_all(root)?;
    let path = std::fs::canonicalize(root)?;
    let identity = library_key(path.as_os_str());
    Ok((path, identity))
}
fn library_key(path: &std::ffi::OsStr) -> String {
    let mut hash = 0x6c62272e07bb014262b821756295c58du128;
    for byte in path.encode_wide().flat_map(u16::to_le_bytes) {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(0x0000000001000000000000000000013b);
    }
    format!("{hash:032x}")
}

#[cfg(test)]
fn serve_with<W: Effects>(
    library: &Path,
    instance: Option<&str>,
    make_worker: impl FnOnce(&Path, WorkerUpdates) -> io::Result<W>,
) -> i32 {
    serve_inner(
        library,
        None,
        instance,
        false,
        make_worker,
        Arc::new(ui::Controls::start),
        Duration::from_secs(5),
    )
}

type ControlsFactory = Arc<
    dyn Fn(
            mdcap_model::recording::Target,
            Status,
            bool,
            Box<dyn Fn(ui::Action) + Send>,
        ) -> io::Result<ui::Controls>
        + Send
        + Sync,
>;
fn serve_inner<W: Effects>(
    library: &Path,
    completion: Option<&Completion>,
    instance: Option<&str>,
    stop_on_picker_loss: bool,
    make_worker: impl FnOnce(&Path, WorkerUpdates) -> io::Result<W>,
    controls_factory: ControlsFactory,
    controls_timeout: Duration,
) -> i32 {
    let (library, library_identity) = match canonical_library(library) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("record: cannot access library: {error}");
            return exit::FAILED;
        }
    };
    let (mutex, pipe) = match mdcap_capture::recorder_names(instance) {
        Ok(names) => names,
        Err(error) => {
            eprintln!("record: no user identity: {error}");
            return exit::FAILED;
        }
    };
    let singleton = match mdcap_capture::claim_recorder(&mutex) {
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
    // Lets the tray name this process if the control pipe ever stops accepting. Recording
    // does not depend on it.
    let _identity = mdcap_capture::publish_recorder_identity(&mutex)
        .inspect_err(|error| eprintln!("record: identity not published: {error}"))
        .ok();
    let mut server = match mdcap_capture::PipeServer::bind(&pipe) {
        Ok(server) => server,
        Err(error) => {
            eprintln!("record: cannot serve {pipe}: {error}");
            return exit::FAILED;
        }
    };
    let _recorder_up = match mdcap_capture::recorder_signal_name(instance)
        .and_then(|name| mdcap_capture::Signal::named(&name))
        .and_then(|event| {
            event.set()?;
            Ok(event)
        }) {
        Ok(event) => Some(event),
        Err(error) => {
            eprintln!("record: cannot signal startup: {error}");
            None
        }
    };
    // Off the start path: the pipe serves and the start is signalled first, and the process
    // is started from a thread of its own.
    if let Some(completion) = completion {
        let (completion, library) = (completion.clone(), library.to_owned());
        let _ = thread::Builder::new()
            .name("completion-retry".into())
            .spawn(move || completion.retry(&library));
    }
    let (inputs, received) = mpsc::sync_channel(MAX_INPUTS);
    let worker_updates = WorkerUpdates::new(inputs.clone());
    let worker = match make_worker(&library, worker_updates.clone()) {
        Ok(worker) => worker,
        Err(error) => {
            eprintln!("record: cannot start the media worker: {error}");
            return exit::FAILED;
        }
    };
    let stop = server.stop_handle();
    let accept = {
        let inputs = inputs.clone();
        thread::Builder::new().spawn(move || {
            let mut next: ClientId = 0;
            accept_loop(
                || server.accept(),
                |conn| {
                    next += 1;
                    attach(next, conn, &inputs, |worker| {
                        thread::Builder::new().spawn(worker)
                    })
                },
                ACCEPT_BACKOFF,
            );
        })
    };
    let accept = match accept {
        Ok(accept) => accept,
        Err(error) => {
            eprintln!("record: cannot start the pipe listener: {error}");
            return exit::FAILED;
        }
    };

    let mut host = Host::new(new_session(), worker, Instant::now());
    host.library_identity = Some(library_identity);
    host.stop_on_picker_loss = stop_on_picker_loss;
    let mut clients: BTreeMap<ClientId, (Arc<Outbox>, mdcap_capture::PipeConn)> = BTreeMap::new();
    let drop_client = |clients: &mut BTreeMap<_, (Arc<Outbox>, mdcap_capture::PipeConn)>,
                       host: &mut Host<W>,
                       id: ClientId| {
        if let Some((outbox, conn)) = clients.remove(&id) {
            outbox.close();
            conn.shutdown();
            host.disconnected(id, Instant::now())
        } else {
            Vec::new()
        }
    };
    let mut next_tick = Instant::now() + TICK;
    let mut controls: Option<ui::Controls> = None;
    let mut controls_starting = None;
    let (ui_actions, local_actions) = mpsc::channel();
    let mut controls_attempted = false;
    let mut notice_write: Option<(mpsc::Receiver<io::Result<()>>, Instant)> = None;
    let mut notice_started = false;
    let mut hdr_notice_until = None;
    loop {
        // `inputs` is still held here, so the channel never disconnects.
        let input = received.recv_timeout(next_tick.saturating_duration_since(Instant::now()));
        let mut out = VecDeque::from(match input {
            Ok(Input::Connected(id, outbox, conn)) => {
                host.connected(id);
                clients.insert(id, (outbox, conn));
                Vec::new()
            }
            Ok(Input::Frame(id, frame)) => host.frame(id, &frame, Instant::now(), || {
                let (_, conn) = clients.get(&id)?;
                let pid = conn.client_process_id().ok()?;
                mdcap_capture::process_identity_of(pid).ok()
            }),
            Ok(Input::Ui) => Vec::new(),
            Ok(Input::Gone(id)) => drop_client(&mut clients, &mut host, id),
            Err(_) => Vec::new(),
        });
        for update in worker_updates.take() {
            out.extend(host.worker_update(update));
        }
        for action in local_actions.try_iter() {
            out.extend(host.local(action));
        }
        let now = Instant::now();
        if now >= next_tick {
            out.extend(host.tick(now, mdcap_capture::process_identity_is_alive));
            next_tick = now + TICK;
        }
        if host.failsafe_triggered && !notice_started {
            notice_started = true;
            let path = library.join("controls-failsafe-notice");
            let (tx, rx) = mpsc::sync_channel(1);
            thread::spawn(move || {
                use std::io::Write;
                let result = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)
                    .and_then(|mut file| {
                        file.write_all(b"controls-unavailable-stop\n")?;
                        file.sync_all()
                    })
                    .or_else(|error| {
                        if error.kind() == io::ErrorKind::AlreadyExists {
                            Ok(())
                        } else {
                            Err(error)
                        }
                    });
                let _ = tx.send(result);
            });
            notice_write = Some((rx, now + Duration::from_secs(2)));
        }
        if let Some((rx, deadline)) = &notice_write {
            match rx.try_recv() {
                Ok(result) => {
                    if let Err(error) = result {
                        eprintln!("record: cannot persist controls notice: {error}");
                    }
                    notice_write = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    notice_write = None;
                }
                Err(mpsc::TryRecvError::Empty) if now >= *deadline => {
                    eprintln!("record: controls notice write timed out");
                    notice_write = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        while let Some(message) = out.pop_front() {
            match message {
                Out::To {
                    client,
                    line,
                    has_status,
                } => {
                    if let Some((outbox, _)) = clients.get(&client)
                        && !outbox.reply(line, has_status)
                    {
                        out.extend(drop_client(&mut clients, &mut host, client));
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
        let status = host.recorder.status().clone();
        if status.reason == Some(Reason::HdrModeChanged) && controls.is_some() {
            // Stop and publication can complete before the bar gets another paint.
            hdr_notice_until.get_or_insert(now + HDR_STOP_NOTICE);
        }
        let showing_hdr_notice = hdr_notice_until.is_some_and(|until| now < until);
        if matches!(
            status.phase,
            Phase::Starting | Phase::Running | Phase::Paused
        ) {
            if !controls_attempted && let Some(target) = host.recorder.target() {
                controls_attempted = true;
                let sender = inputs.clone();
                let ready_wake = inputs.clone();
                let actions = ui_actions.clone();
                let factory = controls_factory.clone();
                let initial_status = status.clone();
                let sound_enabled = host
                    .recorder
                    .options()
                    .is_some_and(|options| options.sound != mdcap_model::recording::Sound::Off);
                controls_starting = Some(start_controls_async(
                    move || {
                        factory(
                            target,
                            initial_status,
                            sound_enabled,
                            Box::new(move |action| {
                                if actions.send(action).is_ok() {
                                    let _ = sender.try_send(Input::Ui);
                                }
                            }),
                        )
                    },
                    ready_wake,
                    controls_timeout,
                ));
            }
            if let Some((rx, deadline)) = &controls_starting {
                let result = poll_controls_start(rx, *deadline, Instant::now());
                if let Some(result) = result {
                    controls_starting = None;
                    match result {
                        Ok(window) => controls = Some(window),
                        Err(error) => {
                            eprintln!("record: cannot show controls: {error}");
                            if let Some(selection) = status.selection {
                                let update = WorkerUpdate {
                                    selection,
                                    settled: false,
                                    minimized_at: None,
                                    event: Some(WorkerEvent::Warning(Some(
                                        mdcap_model::recording::Reason::Diagnostic {
                                            operation: "recording controls".into(),
                                            detail: error.to_string(),
                                            code: error.raw_os_error(),
                                        },
                                    ))),
                                };
                                for message in host.worker_update(update) {
                                    if let Out::All(line) = message {
                                        for (outbox, _) in clients.values() {
                                            outbox.status(line.clone());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if let Some(controls) = &controls {
                controls.update(status.clone());
            }
        } else if showing_hdr_notice {
            if let Some(controls) = &controls {
                controls.update(status);
            }
        } else {
            controls.take();
            controls_starting = None;
            controls_attempted = false;
        }
        if !showing_hdr_notice
            && notice_write.is_none()
            && (host.should_exit(Instant::now())
                || (completion.is_some() && host.completion.is_some() && host.pending == 0))
        {
            break;
        }
    }
    if let Err(error) = stop.stop() {
        eprintln!("record: cannot stop the pipe listener: {error}");
        return exit::FAILED;
    }
    let _ = accept.join();
    // Flush: let each writer send the final reply and status, for at most FLUSH.
    let deadline = Instant::now() + FLUSH;
    for (outbox, _) in clients.values() {
        outbox.close();
    }
    for (outbox, conn) in clients.values() {
        outbox.wait_drained(deadline);
        conn.shutdown();
    }
    // An accept that raced with exit may have published a connection the host never saw.
    for input in received.try_iter() {
        if let Input::Connected(_, outbox, conn) = input {
            outbox.close();
            conn.shutdown();
        }
    }
    drop(inputs);
    let handoff = host.completion;
    // Another recorder can start as soon as this pipe closes. The finished take remains
    // leased until its media worker retires it, including during a winning discard.
    drop(singleton);
    drop(host);
    if let Some(completion) = completion {
        if let Some((id, editor)) = handoff {
            crate::completion::launch(&library, id, completion.instance.as_deref(), editor);
        } else {
            completion.retry(&library);
        }
    }
    exit::OK
}

#[cfg(test)]
#[path = "record_tests.rs"]
mod tests;
