//! Picker-side recorder client. All pipe and process operations stay off the overlay thread.

use super::pick::{LinkEvent, RecorderLink};
use mdcap_capture::{PipeConn, Wake, connect_recorder, recorder_names, start_recorder_process};
use mdcap_model::{
    ids::CaptureId,
    picker::{Decision, Reject},
    recording::Target,
};
use mdcap_proto::recording::{
    AttemptId, Command, FromRecorder, MAX_FRAME_BYTES, Phase, Request, RequestId, Selection,
    SessionToken, Status, encode_request,
};
use std::{
    hash::{BuildHasher, RandomState},
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const WAIT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(25);
fn recovery_deadline(accept_deadline: Instant, now: Instant) -> Instant {
    (accept_deadline + Duration::from_secs(2)).max(now + Duration::from_secs(1))
}
fn recovery_command(phase: Phase, selection: Selection) -> Option<Command> {
    match phase {
        Phase::Arming | Phase::Armed | Phase::Starting => Some(Command::Cancel {
            attempt: selection.attempt,
        }),
        Phase::Running | Phase::Paused => Some(Command::SetDesired {
            selection,
            desired: mdcap_model::recording::DesiredState::Stopped,
        }),
        _ => None,
    }
}

struct UiPulse {
    epoch: Instant,
    last_ms: AtomicU64,
}
impl UiPulse {
    fn new() -> Self {
        Self {
            epoch: Instant::now(),
            last_ms: AtomicU64::new(0),
        }
    }
    fn tick(&self) {
        self.last_ms.store(
            self.epoch
                .elapsed()
                .as_millis()
                .min(u128::from(u64::MAX - 1)) as u64
                + 1,
            Ordering::Relaxed,
        );
    }
    fn fresh(&self) -> bool {
        let last = self.last_ms.load(Ordering::Relaxed);
        last != 0 && (self.epoch.elapsed().as_millis() as u64).saturating_sub(last - 1) <= 5_000
    }
}

#[derive(Clone, Copy)]
enum Input {
    Arm(u64),
    Retarget(Target),
    Accept(Decision, Instant),
    Cancel,
}

pub(super) struct Client {
    root: PathBuf,
    instance: Option<String>,
    sender: Option<Sender<Input>>,
    events: Receiver<LinkEvent>,
    notify: Sender<LinkEvent>,
    id: Option<CaptureId>,
    cancelled: Arc<AtomicBool>,
    pulse: Arc<UiPulse>,
    accept_gate: Arc<AtomicU8>,
    output: super::RecordingOutput,
}

impl Client {
    pub fn new(root: PathBuf, instance: Option<String>, output: super::RecordingOutput) -> Self {
        let (notify, events) = mpsc::channel();
        Self {
            root,
            instance,
            sender: None,
            events,
            notify,
            id: None,
            cancelled: Arc::new(AtomicBool::new(false)),
            pulse: Arc::new(UiPulse::new()),
            accept_gate: Arc::new(AtomicU8::new(0)),
            output,
        }
    }

    pub fn capture_id(&self) -> Option<CaptureId> {
        self.id
    }

    fn send(&self, input: Input) {
        if self
            .sender
            .as_ref()
            .is_none_or(|sender| sender.send(input).is_err())
        {
            let event = if matches!(input, Input::Cancel) {
                LinkEvent::Cancelled
            } else {
                LinkEvent::Failed("Recorder is unavailable".into())
            };
            let _ = self.notify.send(event);
        }
    }
}

impl RecorderLink for Client {
    fn visible(&mut self, message: mdcap_proto::FromChild) {
        let _ = self.output.send(message);
    }
    fn arm(&mut self, monitor: u64) {
        if monitor == 0 || self.sender.is_some() {
            return;
        }
        let (sender, inputs) = mpsc::channel();
        self.sender = Some(sender);
        let root = self.root.clone();
        let instance = self.instance.clone();
        let notify = self.notify.clone();
        let wake = Wake::current();
        let cancelled = self.cancelled.clone();
        let pulse = self.pulse.clone();
        let accept_gate = self.accept_gate.clone();
        let output = self.output.clone();
        thread::spawn(move || {
            let result = connect_or_start(&root, instance.as_deref(), &cancelled, &output)
                .and_then(|protocol| match protocol {
                    Some(protocol) => {
                        let session = protocol
                            .session
                            .ok_or("Recorder session was not verified")?;
                        let attempt = AttemptId(protocol.id.client);
                        let server_pid = protocol
                            .transport
                            .pipe
                            .server_process_id()
                            .map_err(|error| format!("Cannot identify recorder: {error}"))?;
                        let (pid, created_at) = mdcap_capture::process_identity_of(server_pid)
                            .map_err(|error| format!("Cannot identify recorder: {error}"))?;
                        drive_with_heartbeat(
                            protocol,
                            inputs,
                            &cancelled,
                            &accept_gate,
                            Duration::from_secs(10),
                            || pulse.fresh(),
                            |progress| {
                                let held = |sequence| mdcap_proto::PickerAttempt {
                                    session,
                                    attempt,
                                    sequence,
                                    process: mdcap_proto::recording::ProcessIdentity {
                                        pid,
                                        created_at,
                                    },
                                };
                                match progress {
                                    PickerProgress::Armed(sequence) => output
                                        .send(mdcap_proto::FromChild::RecordingAttempt(held(
                                            sequence,
                                        )))
                                        .map_err(|error| error.to_string()),
                                    // The resident must hold the take's identity before the
                                    // recorder can own a take: the picker may die right after
                                    // Accept. The line goes through the ordered output worker
                                    // and is waited for only until the accept deadline, so a
                                    // reader that does not drain the pipe makes the pick fail
                                    // without Accept instead of blocking it.
                                    PickerProgress::Accepting(sequence, deadline) => output
                                        .publish(
                                            mdcap_proto::FromChild::RecordingAccepting(held(
                                                sequence,
                                            )),
                                            deadline,
                                        )
                                        .map_err(|error| {
                                            format!(
                                                "The resident did not take the accept notice \
                                                 ({error}); recording was not started"
                                            )
                                        }),
                                }
                            },
                        )
                    }
                    None => Ok(LinkEvent::Cancelled),
                });
            let event = result.unwrap_or_else(|detail| {
                eprintln!("record picker: {detail}");
                let _ = output.send(mdcap_proto::FromChild::Diagnostic {
                    detail: format!("record picker: {detail}"),
                });
                let message = user_failure_message(&detail);
                LinkEvent::Failed(message.into())
            });
            let _ = notify.send(event);
            wake.post();
        });
        self.send(Input::Arm(monitor));
    }
    fn retarget(&mut self, target: Target) {
        self.send(Input::Retarget(target));
    }
    fn accept(&mut self, decision: &Decision) {
        self.send(Input::Accept(
            *decision,
            Instant::now() + Duration::from_secs(8),
        ));
    }
    fn cancel(&mut self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.send(Input::Cancel);
    }
    fn no_monitor(&mut self) {
        let _ = self.notify.send(LinkEvent::Failed(
            "No display is available for recording".into(),
        ));
    }
    fn ui_tick(&mut self) {
        self.pulse.tick();
    }
    fn abort_pending_accept(&mut self) -> bool {
        self.accept_gate
            .compare_exchange(0, 2, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }
    fn poll(&mut self) -> Option<LinkEvent> {
        let event = self.events.try_recv().ok()?;
        if let LinkEvent::Accepted(id) = event {
            self.id = Some(id);
        }
        Some(event)
    }
}

/// Marks a failure detail as "the recorder is another build".
const OTHER_BUILD: &str = "recorder of another build";

/// Why a recorder frame could not be read. A recorder of another build is named as such, so
/// the user is told to restart instead of "the recorder stopped".
fn frame_failure(error: mdcap_proto::recording::FrameError) -> String {
    match error {
        mdcap_proto::recording::FrameError::Protocol(mdcap_proto::ProtoError::WrongVersion(
            version,
        )) => format!(
            "{OTHER_BUILD}: the recorder is build {version}, this helper is {}",
            mdcap_proto::VERSION
        ),
        other => other.to_string(),
    }
}

fn user_failure_message(detail: &str) -> &str {
    if detail.contains(OTHER_BUILD) {
        // Restarting the tray would not help: the recorder is a detached process.
        mdcap_proto::OTHER_BUILD_RECORDER
    } else if detail.contains("may still be active") {
        "Recorder communication failed. Recording may still be active."
    } else if detail.contains("HdrNeedsCodec") {
        Reject::HdrNeedsCodec.hint()
    } else if detail.contains("HdrNeedsDisplay") {
        Reject::HdrNeedsDisplay.hint()
    } else if detail == "Recorder is already busy" {
        "A recording is already in progress"
    } else if detail == "Recorder library could not be verified" {
        "The available recorder uses a different library or cannot verify it"
    } else {
        "The recorder stopped or could not start"
    }
}

fn connect_or_start(
    root: &Path,
    instance: Option<&str>,
    cancelled: &AtomicBool,
    output: &super::RecordingOutput,
) -> Result<Option<Protocol<PipeTransport>>, String> {
    let (root, library_identity) = crate::record::canonical_library(root)
        .map_err(|e| format!("Cannot access recording library: {e}"))?;
    let (mutex, name) = recorder_names(instance).map_err(|e| format!("Recorder identity: {e}"))?;
    let executable = std::env::current_exe().map_err(|e| format!("Recorder executable: {e}"))?;
    let mut args = vec![
        "record".into(),
        "--library".into(),
        root.as_os_str().to_owned(),
    ];
    // A self-test's recorder ends with its picker and may stay in the test harness's job.
    let mut owner = mdcap_capture::RecorderOwner::User;
    if let Some(instance) = instance {
        args.extend(["--instance".into(), instance.into()]);
        if instance.starts_with("selftest-") {
            args.extend(["--stop-on-picker-loss".into(), "1".into()]);
            owner = mdcap_capture::RecorderOwner::Test;
        }
    }
    let began = Instant::now();
    let deadline = began + Duration::from_secs(8);
    acquire(
        cancelled,
        || match connect_recorder(&name, 100) {
            Ok(pipe) => {
                let Some((mut protocol, phase)) = discover_until(
                    Protocol::new(PipeTransport::named(pipe, name.clone())),
                    deadline,
                )?
                else {
                    return Ok(None);
                };
                let phase =
                    verify_library_until(&mut protocol, phase, &library_identity, deadline)?;
                Ok(Some((protocol, phase)))
            }
            Err(error) if retryable(&error) => Ok(None),
            Err(error) => Err(format!("Cannot connect to recorder: {error}")),
        },
        || {
            let process = start_recorder_process(&executable, &args, owner)
                .map_err(|e| format!("Cannot start recorder: {e}"))?;
            if process.used_breakaway_fallback() {
                let detail =
                    "Recorder breakaway was denied by an external job; started within that job";
                eprintln!("{detail}");
                let _ = output.send(mdcap_proto::FromChild::Diagnostic {
                    detail: detail.into(),
                });
            }
            Ok(process)
        },
        mdcap_capture::RecorderProcess::has_exited,
        || {
            mdcap_capture::recorder_exists(&mutex)
                .map_err(|e| format!("Cannot inspect recorder: {e}"))
        },
        || began.elapsed(),
        || thread::sleep(Duration::from_millis(40)),
    )
}

#[cfg(test)]
fn verify_library<T: Transport>(
    protocol: &mut Protocol<T>,
    phase: Phase,
    identity: &str,
) -> Result<Phase, String> {
    verify_library_until(protocol, phase, identity, Instant::now() + WAIT)
}
fn verify_library_until<T: Transport>(
    protocol: &mut Protocol<T>,
    phase: Phase,
    identity: &str,
    deadline: Instant,
) -> Result<Phase, String> {
    if phase != Phase::Idle {
        return Ok(phase);
    }
    protocol
        .command_until(
            Command::CheckLibrary {
                identity: identity.to_owned(),
            },
            deadline,
        )
        .map(|status| status.phase)
        .map_err(|_| "Recorder library could not be verified".to_owned())
}

#[cfg(test)]
fn discover<T: Transport>(protocol: Protocol<T>) -> Result<Option<(Protocol<T>, Phase)>, String> {
    discover_until(protocol, Instant::now() + WAIT)
}
fn discover_until<T: Transport>(
    mut protocol: Protocol<T>,
    deadline: Instant,
) -> Result<Option<(Protocol<T>, Phase)>, String> {
    let snapshot = match protocol.command_until(Command::Snapshot, deadline) {
        Ok(snapshot) => snapshot,
        Err(error) if error.starts_with("Recorder disconnected") => return Ok(None),
        Err(error) => return Err(error),
    };
    protocol.session = Some(snapshot.session);
    Ok(Some((protocol, snapshot.phase)))
}

/// Discovery and retry policy, independent of the pipe and clock for headless testing.
fn acquire<T, P>(
    cancelled: &AtomicBool,
    mut connect: impl FnMut() -> Result<Option<(T, Phase)>, String>,
    mut spawn: impl FnMut() -> Result<P, String>,
    mut exited: impl FnMut(&P) -> bool,
    mut held: impl FnMut() -> Result<bool, String>,
    mut now: impl FnMut() -> Duration,
    mut pause: impl FnMut(),
) -> Result<Option<T>, String> {
    let mut child = None;
    let mut last_spawn: Option<Duration> = None;
    loop {
        if cancelled.load(Ordering::SeqCst) {
            return Ok(None);
        }
        if now() >= Duration::from_secs(8) {
            return Err("Recorder did not become available".into());
        }
        match connect()? {
            Some((connection, Phase::Idle)) => return Ok(Some(connection)),
            Some((_, Phase::Cancelled | Phase::Finished | Phase::Discarded | Phase::Failed)) => {}
            Some(_) => return Err("Recorder is already busy".into()),
            None => {
                let elapsed = now();
                if (!held()? || elapsed >= Duration::from_secs(2))
                    && child.as_ref().is_none_or(&mut exited)
                    && last_spawn.is_none_or(|last| {
                        elapsed.saturating_sub(last) >= Duration::from_millis(150)
                    })
                {
                    child = Some(spawn()?);
                    last_spawn = Some(elapsed);
                }
            }
        }
        if now() >= Duration::from_secs(8) {
            return Err("Recorder did not become available".into());
        }
        pause();
    }
}

fn retryable(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound
            | io::ErrorKind::TimedOut
            | io::ErrorKind::WouldBlock
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::NotConnected
    ) || matches!(error.raw_os_error(), Some(87 | 109 | 231 | 232 | 233))
}

trait Transport {
    fn send(&mut self, request: &Request) -> Result<(), String>;
    fn send_until(&mut self, request: &Request, deadline: Instant) -> Result<(), String> {
        if Instant::now() >= deadline {
            return Err("Recorder request deadline expired".into());
        }
        self.send(request)
    }
    fn receive(&mut self, timeout: Duration) -> Result<Option<FromRecorder>, String>;
    fn reconcile(&mut self, _: SessionToken, _: Selection, _: Instant) -> Result<bool, String> {
        Err("Recorder state is unknown".into())
    }
}

struct PipeTransport {
    pipe: PipeConn,
    incoming: Receiver<Result<FromRecorder, String>>,
    name: Option<String>,
}

impl PipeTransport {
    fn new(pipe: PipeConn) -> Self {
        let reader = pipe.clone();
        let (sender, incoming) = mpsc::channel();
        thread::spawn(move || {
            let mut pending = Vec::new();
            let mut bytes = [0; 4096];
            loop {
                let count = match reader.read(&mut bytes) {
                    Ok(0) => {
                        let _ = sender.send(Err("Recorder disconnected".into()));
                        break;
                    }
                    Ok(count) => count,
                    Err(error) => {
                        let _ = sender.send(Err(format!("Recorder disconnected: {error}")));
                        break;
                    }
                };
                pending.extend_from_slice(&bytes[..count]);
                while let Some(end) = pending.iter().position(|b| *b == b'\n') {
                    let line: Vec<_> = pending.drain(..=end).collect();
                    let parsed = if line.len() > MAX_FRAME_BYTES {
                        Err("Recorder frame too long".into())
                    } else {
                        std::str::from_utf8(&line)
                            .map_err(|e| e.to_string())
                            .and_then(|line| FromRecorder::decode(line).map_err(frame_failure))
                    };
                    if sender.send(parsed).is_err() {
                        return;
                    }
                }
                if pending.len() > MAX_FRAME_BYTES {
                    let _ = sender.send(Err("Recorder frame too long".into()));
                    break;
                }
            }
        });
        Self {
            pipe,
            incoming,
            name: None,
        }
    }
    fn named(pipe: PipeConn, name: String) -> Self {
        let mut transport = Self::new(pipe);
        transport.name = Some(name);
        transport
    }
}

impl Drop for PipeTransport {
    fn drop(&mut self) {
        self.pipe.shutdown();
    }
}

impl Transport for PipeTransport {
    fn send(&mut self, request: &Request) -> Result<(), String> {
        self.send_until(request, Instant::now() + WAIT)
    }
    fn send_until(&mut self, request: &Request, deadline: Instant) -> Result<(), String> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("Recorder request deadline expired".into());
        }
        let line = encode_request(request).map_err(|e| e.to_string())?;
        let pipe = self.pipe.clone();
        let (done, result) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let _ = done.send(pipe.write_all(line.as_bytes()));
        });
        match result.recv_timeout(remaining) {
            Ok(result) => result.map_err(|e| format!("Recorder disconnected: {e}")),
            Err(_) => {
                self.pipe.shutdown();
                Err("Recorder did not receive the request".into())
            }
        }
    }
    fn receive(&mut self, timeout: Duration) -> Result<Option<FromRecorder>, String> {
        match self.incoming.recv_timeout(timeout) {
            Ok(message) => message.map(Some),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err("Recorder disconnected".into()),
        }
    }
    fn reconcile(
        &mut self,
        session: SessionToken,
        selection: Selection,
        deadline: Instant,
    ) -> Result<bool, String> {
        let name = self.name.as_ref().ok_or("Recorder name unavailable")?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("Recovery deadline expired".into());
        }
        let pipe = connect_recorder(name, remaining.as_millis().min(1000) as u32)
            .map_err(|e| format!("Cannot reconnect: {e}"))?;
        let mut protocol = Protocol::new(PipeTransport::new(pipe));
        let snapshot = protocol.command_until(Command::Snapshot, deadline)?;
        if snapshot.session != session || snapshot.selection != Some(selection) {
            return Err("Recorder session or selection changed".into());
        }
        protocol.session = Some(session);
        match snapshot.phase {
            Phase::Cancelled => return Ok(true),
            Phase::Arming | Phase::Armed => {
                protocol.command_until(
                    Command::Cancel {
                        attempt: selection.attempt,
                    },
                    deadline,
                )?;
            }
            Phase::Starting
                if snapshot.desired != Some(mdcap_model::recording::DesiredState::Stopped) =>
            {
                if protocol
                    .command_until(
                        recovery_command(snapshot.phase, selection).unwrap(),
                        deadline,
                    )
                    .is_err()
                {
                    protocol.command_until(
                        Command::SetDesired {
                            selection,
                            desired: mdcap_model::recording::DesiredState::Stopped,
                        },
                        deadline,
                    )?;
                }
            }
            Phase::Running | Phase::Paused
                if snapshot.desired != Some(mdcap_model::recording::DesiredState::Stopped) =>
            {
                protocol.command_until(
                    Command::SetDesired {
                        selection,
                        desired: mdcap_model::recording::DesiredState::Stopped,
                    },
                    deadline,
                )?;
            }
            Phase::Starting | Phase::Running | Phase::Paused => {}
            Phase::Stopping
            | Phase::Finalizing
            | Phase::Finished
            | Phase::Discarded
            | Phase::Failed => {}
            _ => return Err("Recorder state cannot be reconciled".into()),
        }
        Ok(false)
    }
}

struct Protocol<T> {
    transport: T,
    session: Option<SessionToken>,
    id: RequestId,
    status: Option<Status>,
}

impl<T: Transport> Protocol<T> {
    fn new(transport: T) -> Self {
        let random = RandomState::new();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let client = random.hash_one((now, std::process::id(), 1u8));
        let nonce = (u128::from(random.hash_one((now, 2u8))) << 64)
            | u128::from(random.hash_one((now, 3u8)));
        Self {
            transport,
            session: None,
            id: RequestId {
                client,
                session_nonce: nonce,
                sequence: 0,
            },
            status: None,
        }
    }

    fn remember(&mut self, status: Status) -> Result<(), String> {
        if self
            .session
            .is_some_and(|session| session != status.session)
        {
            return Err("Recorder session changed".into());
        }
        if self
            .status
            .as_ref()
            .is_none_or(|old| status.session != old.session || status.sequence >= old.sequence)
        {
            self.status = Some(status);
        }
        Ok(())
    }

    fn command(&mut self, command: Command) -> Result<Status, String> {
        self.command_until(command, Instant::now() + WAIT)
    }
    fn command_until(&mut self, command: Command, deadline: Instant) -> Result<Status, String> {
        self.id.sequence += 1;
        let id = self.id;
        self.transport.send_until(
            &Request {
                session: self.session,
                id,
                command,
            },
            deadline,
        )?;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("Recorder did not answer".into());
            }
            match self.transport.receive(remaining)? {
                Some(FromRecorder::Reply(reply)) if reply.request == id => {
                    let status = reply.status;
                    self.remember(status.clone())?;
                    reply
                        .result
                        .map_err(|error| format!("Recorder refused the request: {error:?}"))?;
                    return Ok(status);
                }
                Some(FromRecorder::Status(status)) => self.remember(status)?,
                Some(FromRecorder::ProtocolError(error)) => {
                    return Err(format!("Recorder protocol: {error}"));
                }
                Some(FromRecorder::Reply(_)) | None => {}
            }
        }
    }

    fn check_status(&self) -> Result<(), String> {
        if let Some(status) = &self.status
            && matches!(
                status.phase,
                Phase::Failed | Phase::Cancelled | Phase::Discarded
            )
        {
            return Err(status
                .reason
                .as_ref()
                .and_then(|reason| match reason {
                    mdcap_model::recording::Reason::Diagnostic { detail, .. }
                        if detail == mdcap_model::recording::MEDIA_FEATURE_PACK_REQUIRED =>
                    {
                        Some(mdcap_model::recording::MEDIA_FEATURE_PACK_REQUIRED)
                    }
                    _ => reason.window_start_notice(),
                })
                .map_or_else(
                    || format!("Recorder stopped: {:?}", status.reason),
                    str::to_owned,
                ));
        }
        Ok(())
    }

    fn externally_cancelled(&self, attempt: AttemptId) -> bool {
        self.status.as_ref().is_some_and(|status| {
            status.phase == Phase::Cancelled
                && Some(status.session) == self.session
                && status
                    .selection
                    .is_some_and(|selection| selection.attempt == attempt)
        })
    }

    /// After sending Accept the picker waits for the reply: a slow reservation must not be
    /// reported as a failure while a recording is being created.
    fn accept_and_wait(
        &mut self,
        selection: Selection,
        options: mdcap_proto::recording::Options,
        deadline: Instant,
    ) -> Result<bool, String> {
        self.id.sequence += 1;
        let id = self.id;
        self.transport.send_until(
            &Request {
                session: self.session,
                id,
                command: Command::Accept { selection, options },
            },
            deadline,
        )?;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(false);
            }
            match self.transport.receive(remaining)? {
                Some(FromRecorder::Reply(reply)) if reply.request == id => {
                    self.remember(reply.status.clone())?;
                    reply
                        .result
                        .map_err(|e| format!("Recorder refused the request: {e:?}"))?;
                    return Ok(true);
                }
                Some(FromRecorder::Status(status)) => self.remember(status)?,
                Some(FromRecorder::ProtocolError(error)) => {
                    return Err(format!("Recorder protocol: {error}"));
                }
                Some(FromRecorder::Reply(_)) | None => {}
            }
        }
    }

    fn wait_reservation(
        &mut self,
        selection: Selection,
        deadline: Instant,
    ) -> Result<Option<CaptureId>, String> {
        loop {
            self.check_status()?;
            if let Some(status) = &self.status
                && let Some(id) = status.capture_id
            {
                if status.selection != Some(selection)
                    || !matches!(
                        status.phase,
                        Phase::Starting | Phase::Running | Phase::Paused
                    )
                    || status.desired == Some(mdcap_model::recording::DesiredState::Stopped)
                {
                    return Err("Recorder stopped before the take was handed off".into());
                }
                return Ok(Some(id));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            match self.transport.receive(remaining)? {
                Some(FromRecorder::Status(status)) => self.remember(status)?,
                Some(FromRecorder::ProtocolError(error)) => {
                    return Err(format!("Recorder protocol: {error}"));
                }
                Some(FromRecorder::Reply(_)) | None => {}
            }
        }
    }

    /// Queue Stop after an Accept whose reservation is late. Keep the connection alive until
    /// the recorder acknowledges the stop, so the picker cannot report failure and orphan it.
    fn stop_late_accept_until(
        &mut self,
        selection: Selection,
        deadline: Instant,
    ) -> Result<(), String> {
        self.id.sequence += 1;
        let id = self.id;
        self.transport.send_until(
            &Request {
                session: self.session,
                id,
                command: Command::SetDesired {
                    selection,
                    desired: mdcap_model::recording::DesiredState::Stopped,
                },
            },
            deadline,
        )?;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("Recorder did not acknowledge Stop; recording state is unknown".into());
            }
            match self.transport.receive(remaining)? {
                Some(FromRecorder::Reply(reply)) if reply.request == id => {
                    return reply
                        .result
                        .map_err(|e| format!("Recorder could not stop: {e:?}"));
                }
                Some(FromRecorder::Status(status)) => self.remember(status)?,
                Some(FromRecorder::ProtocolError(error)) => {
                    return Err(format!("Recorder protocol: {error}"));
                }
                Some(FromRecorder::Reply(_)) | None => {}
            }
        }
    }

    fn finish_accept(
        &mut self,
        selection: Selection,
        options: mdcap_proto::recording::Options,
        deadline: Instant,
    ) -> Result<CaptureId, AcceptFailure> {
        let result: Result<CaptureId, String> = (|| {
            if self.accept_and_wait(selection, options, deadline)?
                && let Some(id) = self.wait_reservation(selection, deadline)?
            {
                return Ok(id);
            }
            self.stop_late_accept_until(selection, deadline + Duration::from_secs(2))?;
            Err("Recorder took too long to reserve; the recording was stopped".into())
        })();
        match result {
            Ok(id) => Ok(id),
            Err(error) if error.contains("recording was stopped") => {
                Err(AcceptFailure::Failed(error))
            }
            Err(_)
                if self.status.as_ref().is_some_and(|status| {
                    status.selection == Some(selection) && status.phase == Phase::Cancelled
                }) =>
            {
                Err(AcceptFailure::Cancelled)
            }
            Err(error)
                if self.status.as_ref().is_some_and(|status| {
                    status.selection == Some(selection)
                        && matches!(
                            status.phase,
                            Phase::Failed | Phase::Cancelled | Phase::Discarded | Phase::Finished
                        )
                }) =>
            {
                Err(AcceptFailure::Failed(error))
            }
            Err(error) => {
                let reconciled = self
                    .session
                    .ok_or_else(|| "Missing recorder session".to_owned())
                    .and_then(|session| {
                        self.transport.reconcile(
                            session,
                            selection,
                            recovery_deadline(deadline, Instant::now()),
                        )
                    });
                match reconciled {
                    Ok(true) => Err(AcceptFailure::Cancelled),
                    Ok(false) => Err(AcceptFailure::Failed(format!(
                        "Recorder communication failed; the take was stopped: {error}"
                    ))),
                    Err(reason) => Err(AcceptFailure::Failed(format!(
                        "Recorder communication failed; recording may still be active ({reason})"
                    ))),
                }
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum AcceptFailure {
    Cancelled,
    Failed(String),
}
#[cfg(test)]
impl AcceptFailure {
    fn contains(&self, text: &str) -> bool {
        matches!(self, Self::Failed(message) if message.contains(text))
    }
}

#[cfg(test)]
fn drive<T: Transport>(transport: T, inputs: Receiver<Input>) -> Result<LinkEvent, String> {
    let mut protocol = Protocol::new(transport);
    let snapshot = protocol.command(Command::Snapshot)?;
    if snapshot.phase != Phase::Idle {
        return Err("Recorder is already busy".into());
    }
    protocol.session = Some(snapshot.session);
    drive_connected(protocol, inputs, &AtomicBool::new(false))
}

#[cfg(test)]
fn drive_connected<T: Transport>(
    protocol: Protocol<T>,
    inputs: Receiver<Input>,
    cancelled: &AtomicBool,
) -> Result<LinkEvent, String> {
    drive_with_heartbeat(
        protocol,
        inputs,
        cancelled,
        &AtomicU8::new(0),
        Duration::from_secs(10),
        || true,
        |_| Ok(()),
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PickerProgress {
    /// Arm was acknowledged at this status sequence.
    Armed(u64),
    /// Accept is next; the notice must be out by the deadline.
    Accepting(u64, Instant),
}

fn drive_with_heartbeat<T: Transport>(
    mut protocol: Protocol<T>,
    inputs: Receiver<Input>,
    cancelled: &AtomicBool,
    accept_gate: &AtomicU8,
    interval: Duration,
    mut ui_active: impl FnMut() -> bool,
    mut report: impl FnMut(PickerProgress) -> Result<(), String>,
) -> Result<LinkEvent, String> {
    let attempt = AttemptId(protocol.id.client);
    let mut selection = Selection {
        attempt,
        generation: 1,
    };
    let mut target = None;
    let mut armed_at = 0;
    let mut heartbeat = Instant::now();
    loop {
        match inputs.try_recv() {
            Ok(Input::Arm(monitor)) if monitor != 0 && target.is_none() => {
                if cancelled.load(Ordering::SeqCst) {
                    return Ok(LinkEvent::Cancelled);
                }
                armed_at = protocol
                    .command(Command::Arm { attempt, monitor })?
                    .sequence;
                report(PickerProgress::Armed(armed_at))?;
                target = Some(Target::Display(monitor));
                heartbeat = Instant::now();
            }
            Ok(Input::Retarget(next)) if target.is_some() => {
                if !ui_active() {
                    continue;
                }
                if target != Some(next) {
                    selection.generation = selection
                        .generation
                        .checked_add(1)
                        .ok_or("Too many target changes")?;
                    if let Err(error) = protocol.command(Command::Retarget {
                        selection,
                        target: next,
                    }) {
                        if protocol.externally_cancelled(attempt) {
                            return Ok(LinkEvent::Cancelled);
                        }
                        return Err(error);
                    }
                    target = Some(next);
                }
            }
            Ok(Input::Accept(decision, deadline)) if target.is_some() => {
                if target != Some(decision.target) {
                    selection.generation = selection
                        .generation
                        .checked_add(1)
                        .ok_or("Too many target changes")?;
                    if let Err(error) = protocol.command(Command::Retarget {
                        selection,
                        target: decision.target,
                    }) {
                        if protocol.externally_cancelled(attempt) {
                            return Ok(LinkEvent::Cancelled);
                        }
                        return Err(error);
                    }
                }
                // Publish before claiming the gate: while the notice is not out, the picker
                // window can still time the accept out, and Accept is never sent.
                report(PickerProgress::Accepting(armed_at, deadline))?;
                if Instant::now() >= deadline
                    || accept_gate
                        .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
                        .is_err()
                {
                    return Err("Recorder was not ready in time; recording was not started".into());
                }
                let mut options = decision.options;
                options.countdown = false;
                return match protocol.finish_accept(selection, options, deadline) {
                    Ok(id) => Ok(LinkEvent::Accepted(id)),
                    Err(AcceptFailure::Cancelled) => Ok(LinkEvent::Cancelled),
                    Err(AcceptFailure::Failed(error)) => Err(error),
                };
            }
            Ok(Input::Cancel) => {
                if target.is_some() {
                    protocol.command(Command::Cancel { attempt })?;
                }
                return Ok(LinkEvent::Cancelled);
            }
            Ok(_) => return Err("Recorder has no valid display to arm".into()),
            Err(mpsc::TryRecvError::Disconnected) => return Err("Picker disconnected".into()),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        if target.is_some() && heartbeat.elapsed() >= interval && ui_active() {
            protocol.command(Command::Snapshot)?;
            if protocol.externally_cancelled(attempt) {
                return Ok(LinkEvent::Cancelled);
            }
            protocol.check_status()?;
            heartbeat = Instant::now();
        }
        match protocol.transport.receive(POLL)? {
            Some(FromRecorder::Status(status)) => {
                protocol.remember(status)?;
                if protocol.externally_cancelled(attempt) {
                    return Ok(LinkEvent::Cancelled);
                }
                protocol.check_status()?;
            }
            Some(FromRecorder::ProtocolError(error)) => {
                return Err(format!("Recorder protocol: {error}"));
            }
            Some(FromRecorder::Reply(_)) | None => {}
        }
    }
}

/// End the isolated recorder created by the executable's scripted self-test.
pub(crate) fn stop_scripted_recorder(instance: &str) -> Result<(), String> {
    let (_, name) = recorder_names(Some(instance)).map_err(|e| e.to_string())?;
    let pipe = match connect_recorder(&name, 1000) {
        Ok(pipe) => pipe,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.to_string()),
    };
    let mut protocol = Protocol::new(PipeTransport::new(pipe));
    let snapshot = protocol.command(Command::Snapshot)?;
    protocol.session = Some(snapshot.session);
    if let Some(selection) = snapshot.selection {
        match snapshot.phase {
            Phase::Arming | Phase::Armed => {
                protocol.command(Command::Cancel {
                    attempt: selection.attempt,
                })?;
            }
            Phase::Starting | Phase::Running | Phase::Paused => {
                protocol.command(Command::SetDesired {
                    selection,
                    desired: mdcap_model::recording::DesiredState::Stopped,
                })?;
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uncertain_recording_notice_hides_os_error() {
        let message = user_failure_message("recording may still be active (os error 2)");
        assert_eq!(
            message,
            "Recorder communication failed. Recording may still be active."
        );
        assert!(!message.contains("os error"));
    }
    #[test]
    fn reconciliation_gets_a_fresh_bounded_budget() {
        let now = Instant::now();
        assert_eq!(
            recovery_deadline(now - Duration::from_secs(5), now),
            now + Duration::from_secs(1)
        );
    }
    #[test]
    fn starting_recovery_first_uses_cancel() {
        let selection = Selection {
            attempt: AttemptId(3),
            generation: 1,
        };
        assert_eq!(
            recovery_command(Phase::Starting, selection),
            Some(Command::Cancel {
                attempt: selection.attempt
            })
        );
    }
    #[test]
    fn refused_accept_after_external_cancel_reports_cancelled() {
        let mut protocol = Protocol::new(FakeTransport::new(Shared::default()));
        let snapshot = protocol.command(Command::Snapshot).unwrap();
        protocol.session = Some(snapshot.session);
        let selection = Selection {
            attempt: AttemptId(31),
            generation: 1,
        };
        protocol
            .command(Command::Arm {
                attempt: selection.attempt,
                monitor: 8,
            })
            .unwrap();
        protocol
            .command(Command::Cancel {
                attempt: selection.attempt,
            })
            .unwrap();
        assert_eq!(
            protocol
                .finish_accept(
                    selection,
                    Options::default(),
                    Instant::now() + Duration::from_secs(1)
                )
                .unwrap_err(),
            AcceptFailure::Cancelled
        );
    }
    #[test]
    fn cancelled_reconciliation_reports_cancelled() {
        struct CancelledRecovery;
        impl Transport for CancelledRecovery {
            fn send(&mut self, _: &Request) -> Result<(), String> {
                Err("disconnected".into())
            }
            fn receive(&mut self, _: Duration) -> Result<Option<FromRecorder>, String> {
                unreachable!()
            }
            fn reconcile(
                &mut self,
                _: SessionToken,
                _: Selection,
                _: Instant,
            ) -> Result<bool, String> {
                Ok(true)
            }
        }
        let mut protocol = Protocol::new(CancelledRecovery);
        protocol.session = Some(SessionToken(42));
        let selection = Selection {
            attempt: AttemptId(31),
            generation: 1,
        };
        assert_eq!(
            protocol
                .finish_accept(
                    selection,
                    Options::default(),
                    Instant::now() + Duration::from_secs(1)
                )
                .unwrap_err(),
            AcceptFailure::Cancelled
        );
    }
    use crate::{
        record::{Dispatch, Effects, Host, Out},
        shot::{
            aim::Aim,
            pick::{Outcome, Session},
        },
    };
    use mdcap_capture::{Display, Event, Key, Modifiers};
    use mdcap_model::{
        geom::{Pt, Rect},
        keytable::Mode,
        recording::{Options, Reason},
    };
    use mdcap_proto::recording::decode_request;
    use std::{
        collections::VecDeque,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
    };

    #[derive(Clone, Default)]
    struct Shared {
        events: Arc<Mutex<Vec<String>>>,
        reservations: Arc<AtomicUsize>,
        target: Arc<Mutex<Option<Target>>>,
        options: Arc<Mutex<Option<Options>>>,
        dead: Arc<AtomicBool>,
        fail_reservation: Arc<AtomicBool>,
        withhold_reservation: Arc<AtomicBool>,
    }

    struct FakeReserve(Shared);
    impl Effects for FakeReserve {
        fn dispatch(&mut self, _: Selection, effect: mdcap_model::recording::Effect) -> Dispatch {
            use mdcap_model::recording::{Effect, WorkerEvent};
            let Effect::Reserve { target, options } = effect else {
                return Dispatch::Done(match effect {
                    Effect::PrepareTarget(_) => Some(WorkerEvent::TargetReady),
                    Effect::PrepareMedia(_) => Some(WorkerEvent::StartReady),
                    _ => None,
                });
            };
            self.0.reservations.fetch_add(1, Ordering::SeqCst);
            if self.0.fail_reservation.load(Ordering::SeqCst) {
                return Dispatch::Done(Some(WorkerEvent::ReservationFailed(Reason::Diagnostic {
                    operation: "reserve".into(),
                    detail: "test failure".into(),
                    code: None,
                })));
            }
            *self.0.target.lock().unwrap() = Some(target);
            *self.0.options.lock().unwrap() = Some(options);
            Dispatch::Done(Some(WorkerEvent::Reserved(CaptureId::new(7, 1))))
        }
    }

    struct FakeTransport {
        host: Host<FakeReserve>,
        shared: Shared,
        outgoing: VecDeque<FromRecorder>,
    }

    impl FakeTransport {
        fn new(shared: Shared) -> Self {
            let mut host = Host::new(
                SessionToken(42),
                FakeReserve(shared.clone()),
                Instant::now(),
            );
            host.connected(1);
            Self {
                host,
                shared,
                outgoing: VecDeque::new(),
            }
        }
    }

    impl Transport for FakeTransport {
        fn send(&mut self, request: &Request) -> Result<(), String> {
            if self.shared.dead.load(Ordering::SeqCst) {
                return Err("Recorder disconnected".into());
            }
            // Exercise the actual wire encoding and the recorder's decoder as well as its host.
            let frame = encode_request(request).unwrap();
            let decoded = decode_request(&frame).unwrap();
            let name = match decoded.command {
                Command::Snapshot => "snapshot",
                Command::Arm { .. } => "arm",
                Command::Retarget { .. } => "retarget",
                Command::Accept { .. } => "accept",
                Command::Cancel { .. } => "cancel",
                Command::SetDesired { .. } => "stop",
                _ => "other",
            };
            self.shared.events.lock().unwrap().push(name.into());
            for output in self
                .host
                .frame(1, frame.as_bytes(), Instant::now(), || None)
            {
                let line = match output {
                    Out::To { line, .. } | Out::All(line) | Out::Others(_, line) => line,
                };
                self.outgoing
                    .push_back(FromRecorder::decode(&line).unwrap());
            }
            Ok(())
        }
        fn receive(&mut self, timeout: Duration) -> Result<Option<FromRecorder>, String> {
            if self.shared.dead.load(Ordering::SeqCst) {
                return Err("Recorder disconnected".into());
            }
            if let Some(message) = self.outgoing.pop_front() {
                if self.shared.withhold_reservation.load(Ordering::SeqCst)
                    && matches!(&message, FromRecorder::Status(status) if status.capture_id.is_some())
                {
                    thread::sleep(timeout.min(Duration::from_millis(50)));
                    return Ok(None);
                }
                return Ok(Some(message));
            }
            thread::sleep(timeout.min(Duration::from_millis(5)));
            if self.shared.dead.load(Ordering::SeqCst) {
                return Err("Recorder disconnected".into());
            }
            Ok(None)
        }
    }

    struct TestLink {
        input: Sender<Input>,
        output: Receiver<LinkEvent>,
    }
    impl RecorderLink for TestLink {
        fn arm(&mut self, monitor: u64) {
            self.input.send(Input::Arm(monitor)).unwrap();
        }
        fn retarget(&mut self, target: Target) {
            self.input.send(Input::Retarget(target)).unwrap();
        }
        fn accept(&mut self, decision: &Decision) {
            self.input
                .send(Input::Accept(
                    *decision,
                    Instant::now() + Duration::from_secs(8),
                ))
                .unwrap();
        }
        fn cancel(&mut self) {
            self.input.send(Input::Cancel).unwrap();
        }
    }

    fn fake(shared: Shared) -> TestLink {
        let (input, inputs) = mpsc::channel();
        let (outputs, output) = mpsc::channel();
        thread::spawn(move || {
            let result =
                drive(FakeTransport::new(shared), inputs).unwrap_or_else(LinkEvent::Failed);
            let _ = outputs.send(result);
        });
        TestLink { input, output }
    }

    fn display() -> [Display; 1] {
        [Display {
            rect: Rect::new(0, 0, 1920, 1080),
            dpi: 96,
            id: 8,
        }]
    }
    fn aim(displays: &[Display]) -> Aim<'_> {
        Aim::new(
            Rect::new(0, 0, 1920, 1080),
            Pt::new(30, 30),
            &[],
            displays,
            &Mode::Record,
        )
    }
    fn alive(_: usize, _: u32) -> Option<u64> {
        Some(1)
    }
    fn select(aim: &mut Aim<'_>, session: &mut Session, link: &mut TestLink, x: i32) {
        let m = Modifiers::default();
        session.event(aim, Event::Down(Pt::new(x, 100), m), 0, &alive, link);
        session.event(
            aim,
            Event::Move(Pt::new(x + 200, 300), m, true),
            0,
            &alive,
            link,
        );
        session.event(aim, Event::Up(Pt::new(x + 200, 300), m), 0, &alive, link);
    }
    fn event(link: &TestLink) -> LinkEvent {
        link.output.recv_timeout(Duration::from_secs(3)).unwrap()
    }
    fn wait_for(shared: &Shared, name: &str) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !shared
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|event| event == name)
        {
            assert!(Instant::now() < deadline, "missing {name}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn copy_show_arm_retarget_accept_reserves_only_the_final_selection() {
        let shared = Shared::default();
        let d = display();
        let mut aim = aim(&d);
        let mut session = Session::new(Options {
            countdown: false,
            ..Options::default()
        });
        shared.events.lock().unwrap().push("copy".into());
        shared.events.lock().unwrap().push("show".into());
        let mut link = fake(shared.clone());
        session.start(&aim, &mut link);
        select(&mut aim, &mut session, &mut link, 100);
        select(&mut aim, &mut session, &mut link, 500);
        let result = session.event(&mut aim, Event::Key(Key::Enter), 0, &alive, &mut link);
        assert!(matches!(result, Some(Outcome::Decision(_))));
        assert!(matches!(event(&link), LinkEvent::Accepted(id) if id == CaptureId::new(7, 1)));
        assert_eq!(shared.reservations.load(Ordering::SeqCst), 1);
        assert!(!shared.options.lock().unwrap().unwrap().countdown);
        assert_eq!(
            *shared.target.lock().unwrap(),
            Some(Target::Region {
                display: 8,
                rect: Rect::new(500, 100, 200, 200)
            })
        );
        let events = shared.events.lock().unwrap().clone();
        assert_eq!(
            events,
            [
                "copy", "show", "snapshot", "arm", "retarget", "retarget", "accept"
            ]
        );
    }

    #[test]
    fn cancel_before_accept_never_reserves() {
        let shared = Shared::default();
        let d = display();
        let mut aim = aim(&d);
        let mut session = Session::new(Options::default());
        let mut link = fake(shared.clone());
        session.start(&aim, &mut link);
        assert_eq!(
            session.event(&mut aim, Event::Key(Key::Escape), 0, &alive, &mut link),
            Some(Outcome::Cancelled)
        );
        assert!(matches!(event(&link), LinkEvent::Cancelled));
        assert_eq!(shared.reservations.load(Ordering::SeqCst), 0);
        assert_eq!(
            *shared.events.lock().unwrap(),
            ["snapshot", "arm", "cancel"]
        );
    }

    #[test]
    fn recorder_death_before_accept_reports_failure_without_reservation() {
        let shared = Shared::default();
        let d = display();
        let aim = aim(&d);
        let mut session = Session::new(Options::default());
        let mut link = fake(shared.clone());
        session.start(&aim, &mut link);
        wait_for(&shared, "arm");
        shared.dead.store(true, Ordering::SeqCst);
        assert!(
            matches!(event(&link), LinkEvent::Failed(reason) if reason.contains("disconnected"))
        );
        assert_eq!(shared.reservations.load(Ordering::SeqCst), 0);
        assert!(
            !shared
                .events
                .lock()
                .unwrap()
                .iter()
                .any(|event| event == "accept")
        );
    }

    #[test]
    fn accept_reply_alone_is_not_mistaken_for_a_durable_reservation() {
        let shared = Shared::default();
        shared.fail_reservation.store(true, Ordering::SeqCst);
        let mut link = fake(shared.clone());
        link.arm(8);
        link.accept(&Decision {
            target: Target::Display(8),
            options: Options::default(),
        });
        assert!(
            matches!(event(&link), LinkEvent::Failed(reason) if reason.contains("test failure"))
        );
        assert_eq!(shared.reservations.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn accept_does_not_repeat_the_picker_countdown() {
        let shared = Shared::default();
        let mut link = fake(shared.clone());
        link.arm(8);
        link.accept(&Decision {
            target: Target::Display(8),
            options: Options::default(),
        });
        assert!(matches!(event(&link), LinkEvent::Accepted(_)));
        assert!(!shared.options.lock().unwrap().unwrap().countdown);
    }

    #[test]
    fn cancellation_before_arm_does_not_send_arm() {
        let shared = Shared::default();
        let mut protocol = Protocol::new(FakeTransport::new(shared.clone()));
        let snapshot = protocol.command(Command::Snapshot).unwrap();
        protocol.session = Some(snapshot.session);
        let (sender, receiver) = mpsc::channel();
        sender.send(Input::Arm(8)).unwrap();
        sender.send(Input::Cancel).unwrap();
        assert!(matches!(
            drive_connected(protocol, receiver, &AtomicBool::new(true)),
            Ok(LinkEvent::Cancelled)
        ));
        assert_eq!(*shared.events.lock().unwrap(), ["snapshot"]);
    }

    #[test]
    fn an_unchanged_pick_sends_heartbeat_snapshots() {
        let shared = Shared::default();
        let mut protocol = Protocol::new(FakeTransport::new(shared.clone()));
        let snapshot = protocol.command(Command::Snapshot).unwrap();
        protocol.session = Some(snapshot.session);
        let (sender, receiver) = mpsc::channel();
        let worker = thread::spawn(move || {
            drive_with_heartbeat(
                protocol,
                receiver,
                &AtomicBool::new(false),
                &AtomicU8::new(0),
                Duration::from_millis(10),
                || true,
                |_| Ok(()),
            )
        });
        sender.send(Input::Arm(8)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while shared
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|event| *event == "snapshot")
            .count()
            < 2
        {
            assert!(Instant::now() < deadline, "missing heartbeat");
            thread::sleep(Duration::from_millis(5));
        }
        sender.send(Input::Cancel).unwrap();
        assert!(matches!(worker.join().unwrap(), Ok(LinkEvent::Cancelled)));
    }

    #[test]
    fn a_recorder_of_another_build_is_reported_as_a_restart_notice() {
        let line = "v1\trecord-status\n";
        let detail = FromRecorder::decode(line)
            .map_err(frame_failure)
            .unwrap_err();
        assert_eq!(
            user_failure_message(&format!("Cannot verify recorder: {detail}")),
            mdcap_proto::OTHER_BUILD_RECORDER
        );
        // The notice must not send the user to restart the tray: that leaves the detached
        // recorder running.
        assert!(!mdcap_proto::OTHER_BUILD_RECORDER.contains("restart"));
        assert!(mdcap_proto::OTHER_BUILD_RECORDER.encode_utf16().count() <= 255);
        // Any other unreadable frame keeps the general message.
        let detail = FromRecorder::decode(&format!("{}\tnonsense\n", mdcap_proto::VERSION))
            .map_err(frame_failure)
            .unwrap_err();
        assert_eq!(
            user_failure_message(&detail),
            "The recorder stopped or could not start"
        );
    }

    #[test]
    fn a_refused_arm_never_announces_an_attempt_and_accept_requires_publication() {
        for refuse_arm in [true, false] {
            let shared = Shared::default();
            let mut protocol = Protocol::new(FakeTransport::new(shared.clone()));
            let snapshot = protocol.command(Command::Snapshot).unwrap();
            protocol.session = Some(snapshot.session);
            if refuse_arm {
                protocol
                    .command(Command::Arm {
                        attempt: AttemptId(88),
                        monitor: 8,
                    })
                    .unwrap();
            }
            let (sender, inputs) = mpsc::channel();
            sender.send(Input::Arm(8)).unwrap();
            sender
                .send(Input::Accept(
                    Decision {
                        target: Target::Display(8),
                        options: Options::default(),
                    },
                    Instant::now() + WAIT,
                ))
                .unwrap();
            let mut reported = Vec::new();
            let gate = AtomicU8::new(0);
            let result = drive_with_heartbeat(
                protocol,
                inputs,
                &AtomicBool::new(false),
                &gate,
                Duration::from_secs(10),
                || true,
                |progress| {
                    reported.push(progress);
                    if matches!(progress, PickerProgress::Accepting(..)) {
                        Err("resident pipe closed".into())
                    } else {
                        Ok(())
                    }
                },
            );
            assert!(result.is_err());
            if refuse_arm {
                assert!(reported.is_empty());
            } else {
                // The notice carries the sequence of the Arm acknowledgement, and it is asked
                // for before the accept gate is claimed: a notice that cannot be delivered
                // leaves the picker free to time the accept out.
                let [
                    PickerProgress::Armed(armed),
                    PickerProgress::Accepting(accepting, _),
                ] = reported.as_slice()
                else {
                    panic!("unexpected progress {reported:?}");
                };
                assert_eq!(armed, accepting);
                assert_eq!(gate.load(Ordering::SeqCst), 0);
            }
            assert!(
                !shared
                    .events
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|event| event == "accept")
            );
        }
    }

    #[test]
    fn a_hung_overlay_does_not_send_heartbeats() {
        let shared = Shared::default();
        let mut protocol = Protocol::new(FakeTransport::new(shared.clone()));
        let snapshot = protocol.command(Command::Snapshot).unwrap();
        protocol.session = Some(snapshot.session);
        let (sender, receiver) = mpsc::channel();
        let worker = thread::spawn(move || {
            drive_with_heartbeat(
                protocol,
                receiver,
                &AtomicBool::new(false),
                &AtomicU8::new(0),
                Duration::from_millis(5),
                || false,
                |_| Ok(()),
            )
        });
        sender.send(Input::Arm(8)).unwrap();
        wait_for(&shared, "arm");
        thread::sleep(Duration::from_millis(40));
        sender.send(Input::Cancel).unwrap();
        assert!(matches!(worker.join().unwrap(), Ok(LinkEvent::Cancelled)));
        assert_eq!(
            shared
                .events
                .lock()
                .unwrap()
                .iter()
                .filter(|event| *event == "snapshot")
                .count(),
            1
        );
    }

    #[test]
    fn startup_retries_terminal_and_exited_spawns_but_refuses_busy() {
        use std::cell::Cell;
        let clock = Cell::new(Duration::ZERO);
        let connects = Cell::new(0);
        let spawns = Cell::new(0);
        let result = acquire(
            &AtomicBool::new(false),
            || {
                let n = connects.get();
                connects.set(n + 1);
                if n == 0 {
                    Ok(Some((1, Phase::Finished)))
                } else if spawns.get() >= 2 {
                    Ok(Some((7, Phase::Idle)))
                } else {
                    Ok(None)
                }
            },
            || {
                spawns.set(spawns.get() + 1);
                Ok(())
            },
            |_| true,
            || Ok(true),
            || clock.get(),
            || clock.set(clock.get() + Duration::from_millis(200)),
        )
        .unwrap();
        assert_eq!(result, Some(7));
        assert_eq!(spawns.get(), 2);
        assert!(clock.get() >= Duration::from_secs(2));
        let mut spawned = false;
        let busy = acquire(
            &AtomicBool::new(false),
            || Ok(Some(((), Phase::Running))),
            || {
                spawned = true;
                Ok(())
            },
            |_| false,
            || Ok(true),
            || Duration::ZERO,
            || {},
        );
        assert!(matches!(busy, Err(reason) if reason == "Recorder is already busy"));
        assert!(!spawned);
    }

    #[test]
    fn cold_start_spawns_without_waiting_for_the_grace_period() {
        let started = std::cell::Cell::new(false);
        let clock = std::cell::Cell::new(Duration::ZERO);
        let started_at = std::cell::Cell::new(None);
        let result = acquire(
            &AtomicBool::new(false),
            || {
                if started.get() {
                    Ok(Some((7, Phase::Idle)))
                } else {
                    Ok(None)
                }
            },
            || {
                started_at.set(Some(clock.get()));
                started.set(true);
                Ok(())
            },
            |_| false,
            || Ok(false),
            || clock.get(),
            || clock.set(clock.get() + Duration::from_millis(200)),
        )
        .unwrap();
        assert_eq!(result, Some(7));
        assert!(started.get());
        assert_eq!(started_at.get(), Some(Duration::ZERO));
    }

    #[test]
    fn snapshot_connection_closed_before_reply_is_retryable() {
        struct Closed;
        impl Transport for Closed {
            fn send(&mut self, _: &Request) -> Result<(), String> {
                Ok(())
            }
            fn receive(&mut self, _: Duration) -> Result<Option<FromRecorder>, String> {
                Err("Recorder disconnected".into())
            }
        }
        assert!(discover(Protocol::new(Closed)).unwrap().is_none());
        let name = recorder_names(Some(&format!("picker-exiting-{}", std::process::id())))
            .unwrap()
            .1;
        let mut server = mdcap_capture::PipeServer::bind(&name).unwrap();
        let worker = thread::spawn(move || {
            let conn = server.accept().unwrap();
            let mut bytes = [0; 1024];
            assert!(conn.read(&mut bytes).unwrap() > 0);
        });
        let conn = connect_recorder(&name, 1000).unwrap();
        assert!(
            discover(Protocol::new(PipeTransport::new(conn)))
                .unwrap()
                .is_none()
        );
        worker.join().unwrap();
    }

    #[test]
    fn late_stop_without_acknowledgement_has_a_deadline() {
        struct Silent;
        impl Transport for Silent {
            fn send(&mut self, _: &Request) -> Result<(), String> {
                Ok(())
            }
            fn receive(&mut self, timeout: Duration) -> Result<Option<FromRecorder>, String> {
                thread::sleep(timeout);
                Ok(None)
            }
        }
        let mut protocol = Protocol::new(Silent);
        let selection = Selection {
            attempt: AttemptId(1),
            generation: 1,
        };
        let result =
            protocol.stop_late_accept_until(selection, Instant::now() + Duration::from_millis(20));
        assert!(matches!(result, Err(reason) if reason.contains("state is unknown")));
    }

    #[test]
    fn matching_external_cancel_ends_the_link() {
        struct ExternalCancel {
            fake: FakeTransport,
            armed: bool,
            emitted: bool,
        }
        impl Transport for ExternalCancel {
            fn send(&mut self, request: &Request) -> Result<(), String> {
                self.armed |= matches!(request.command, Command::Arm { .. });
                self.fake.send(request)
            }
            fn receive(&mut self, timeout: Duration) -> Result<Option<FromRecorder>, String> {
                if self.armed && !self.emitted && self.fake.outgoing.is_empty() {
                    self.emitted = true;
                    let mut status = self.fake.host.recorder().status().clone();
                    status.phase = Phase::Cancelled;
                    status.sequence += 1;
                    return Ok(Some(FromRecorder::Status(status)));
                }
                self.fake.receive(timeout)
            }
        }
        let (sender, inputs) = mpsc::channel();
        sender.send(Input::Arm(8)).unwrap();
        let event = drive(
            ExternalCancel {
                fake: FakeTransport::new(Shared::default()),
                armed: false,
                emitted: false,
            },
            inputs,
        )
        .unwrap();
        assert!(matches!(event, LinkEvent::Cancelled));
    }

    #[test]
    fn external_cancel_winning_over_accept_retarget_is_cancelled() {
        struct CancelOnRetarget(FakeTransport);
        impl Transport for CancelOnRetarget {
            fn send(&mut self, request: &Request) -> Result<(), String> {
                if matches!(request.command, Command::Retarget { .. }) {
                    let mut status = self.0.host.recorder().status().clone();
                    status.phase = Phase::Cancelled;
                    status.sequence += 1;
                    self.0
                        .outgoing
                        .push_back(FromRecorder::Reply(mdcap_model::recording::Reply {
                            request: request.id,
                            result: Err(mdcap_model::recording::ControlError::IllegalTransition),
                            status,
                        }));
                    Ok(())
                } else {
                    self.0.send(request)
                }
            }
            fn receive(&mut self, timeout: Duration) -> Result<Option<FromRecorder>, String> {
                self.0.receive(timeout)
            }
        }
        let (sender, inputs) = mpsc::channel();
        sender.send(Input::Arm(8)).unwrap();
        sender
            .send(Input::Accept(
                Decision {
                    target: Target::Display(9),
                    options: Options::default(),
                },
                Instant::now() + Duration::from_secs(2),
            ))
            .unwrap();
        let result = drive(
            CancelOnRetarget(FakeTransport::new(Shared::default())),
            inputs,
        );
        assert!(matches!(result, Ok(LinkEvent::Cancelled)));
    }

    #[test]
    fn idle_recorder_requires_matching_library() {
        let root_a = std::env::temp_dir().join(format!("mdcap-id-a-{}", std::process::id()));
        let root_b = std::env::temp_dir().join(format!("mdcap-id-b-{}", std::process::id()));
        let (_, a) = crate::record::canonical_library(&root_a).unwrap();
        let (_, b) = crate::record::canonical_library(&root_b).unwrap();
        assert_ne!(a, b);
        let mut fake = FakeTransport::new(Shared::default());
        fake.host.library_identity = Some(a.clone());
        let (mut protocol, phase) = discover(Protocol::new(fake)).unwrap().unwrap();
        assert_eq!(verify_library(&mut protocol, phase, &a), Ok(Phase::Idle));
        assert!(verify_library(&mut protocol, phase, &b).is_err());
    }

    #[test]
    fn ambiguous_accept_attempts_reconciliation_and_warns_if_unavailable() {
        struct Broken {
            attempted: Arc<AtomicBool>,
            succeeds: bool,
        }
        impl Transport for Broken {
            fn send(&mut self, _: &Request) -> Result<(), String> {
                Err("connection lost".into())
            }
            fn receive(&mut self, _: Duration) -> Result<Option<FromRecorder>, String> {
                unreachable!()
            }
            fn reconcile(
                &mut self,
                _: SessionToken,
                _: Selection,
                _: Instant,
            ) -> Result<bool, String> {
                self.attempted.store(true, Ordering::SeqCst);
                if self.succeeds {
                    Ok(false)
                } else {
                    Err("not reachable".into())
                }
            }
        }
        for succeeds in [false, true] {
            let attempted = Arc::new(AtomicBool::new(false));
            let mut protocol = Protocol::new(Broken {
                attempted: attempted.clone(),
                succeeds,
            });
            protocol.session = Some(SessionToken(42));
            let selection = Selection {
                attempt: AttemptId(4),
                generation: 1,
            };
            let error = protocol
                .finish_accept(
                    selection,
                    Options::default(),
                    Instant::now() + Duration::from_millis(20),
                )
                .unwrap_err();
            assert!(attempted.load(Ordering::SeqCst));
            assert!(error.contains(if succeeds {
                "take was stopped"
            } else {
                "may still be active"
            }));
        }
    }

    #[test]
    fn lost_accept_reply_reconnects_and_stops_the_same_take() {
        use std::io::{BufRead, BufReader, Read};
        struct Reader(PipeConn);
        impl Read for Reader {
            fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
                self.0.read(bytes)
            }
        }
        let instance = format!("accept-reconcile-{}", std::process::id());
        let (_, name) = recorder_names(Some(&instance)).unwrap();
        let mut server = mdcap_capture::PipeServer::bind(&name).unwrap();
        let stop = server.stop_handle();
        let shared = Shared::default();
        let host_shared = shared.clone();
        let serving = thread::spawn(move || {
            let mut host = Host::new(SessionToken(42), FakeReserve(host_shared), Instant::now());
            for client in 1..=2 {
                let Ok(conn) = server.accept() else {
                    break;
                };
                host.connected(client);
                let mut reader = BufReader::new(Reader(conn.clone()));
                loop {
                    let mut frame = String::new();
                    if reader.read_line(&mut frame).unwrap() == 0 {
                        break;
                    }
                    let request = decode_request(&frame).unwrap();
                    let outputs = host.frame(client, frame.as_bytes(), Instant::now(), || None);
                    if matches!(request.command, Command::Accept { .. }) {
                        conn.shutdown();
                        break;
                    }
                    for output in outputs {
                        if let Out::To { line, .. } = output {
                            conn.write_all_timeout(line.as_bytes(), 500).unwrap();
                        }
                    }
                    if matches!(request.command, Command::SetDesired { .. }) {
                        break;
                    }
                }
                host.disconnected(client, Instant::now());
            }
        });
        let pipe = connect_recorder(&name, 1000).unwrap();
        let mut protocol = Protocol::new(PipeTransport::named(pipe, name));
        let snapshot = protocol.command(Command::Snapshot).unwrap();
        protocol.session = Some(snapshot.session);
        let selection = Selection {
            attempt: AttemptId(123),
            generation: 1,
        };
        protocol
            .command(Command::Arm {
                attempt: selection.attempt,
                monitor: 8,
            })
            .unwrap();
        let result = protocol.finish_accept(
            selection,
            Options::default(),
            Instant::now() + Duration::from_secs(2),
        );
        if !matches!(&result, Err(reason) if reason.contains("take was stopped")) {
            let _ = stop.stop();
        }
        serving.join().unwrap();
        assert!(matches!(result, Err(reason) if reason.contains("take was stopped")));
        assert_eq!(shared.reservations.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn stopped_reservation_is_not_announced_as_started() {
        let mut protocol = Protocol::new(FakeTransport::new(Shared::default()));
        let selection = Selection {
            attempt: AttemptId(4),
            generation: 1,
        };
        let mut status = protocol.transport.host.recorder().status().clone();
        status.selection = Some(selection);
        status.capture_id = Some(CaptureId::new(7, 1));
        status.phase = Phase::Stopping;
        status.desired = Some(mdcap_model::recording::DesiredState::Stopped);
        protocol.status = Some(status);
        assert!(
            protocol
                .wait_reservation(selection, Instant::now())
                .is_err()
        );
    }

    #[test]
    fn stale_ui_retargets_do_not_renew_the_picker_lease() {
        let shared = Shared::default();
        let mut protocol = Protocol::new(FakeTransport::new(shared.clone()));
        let snapshot = protocol.command(Command::Snapshot).unwrap();
        protocol.session = Some(snapshot.session);
        let (sender, inputs) = mpsc::channel();
        sender.send(Input::Arm(8)).unwrap();
        sender.send(Input::Retarget(Target::Display(9))).unwrap();
        sender.send(Input::Cancel).unwrap();
        let result = drive_with_heartbeat(
            protocol,
            inputs,
            &AtomicBool::new(false),
            &AtomicU8::new(0),
            Duration::from_secs(10),
            || false,
            |_| Ok(()),
        )
        .unwrap();
        assert!(matches!(result, LinkEvent::Cancelled));
        assert!(
            !shared
                .events
                .lock()
                .unwrap()
                .iter()
                .any(|event| event == "retarget")
        );
    }

    #[test]
    fn command_write_and_reply_share_one_deadline() {
        struct SlowSend {
            received: Arc<AtomicBool>,
        }
        impl Transport for SlowSend {
            fn send(&mut self, _: &Request) -> Result<(), String> {
                thread::sleep(Duration::from_millis(30));
                Ok(())
            }
            fn receive(&mut self, _: Duration) -> Result<Option<FromRecorder>, String> {
                self.received.store(true, Ordering::SeqCst);
                Err("unexpected read".into())
            }
        }
        let received = Arc::new(AtomicBool::new(false));
        let mut protocol = Protocol::new(SlowSend {
            received: received.clone(),
        });
        assert!(
            protocol
                .command_until(
                    Command::Snapshot,
                    Instant::now() + Duration::from_millis(10)
                )
                .is_err()
        );
        assert!(!received.load(Ordering::SeqCst));
    }

    #[test]
    fn vanished_recorder_identity_lookup_is_retryable() {
        assert!(retryable(&io::Error::from_raw_os_error(87)));
        assert!(!retryable(&io::Error::from_raw_os_error(5)));
    }

    #[test]
    fn late_reservation_queues_stop_and_does_not_report_a_running_take_as_failed() {
        let shared = Shared::default();
        shared.withhold_reservation.store(true, Ordering::SeqCst);
        let mut protocol = Protocol::new(FakeTransport::new(shared.clone()));
        let snapshot = protocol.command(Command::Snapshot).unwrap();
        protocol.session = Some(snapshot.session);
        let selection = Selection {
            attempt: AttemptId(123),
            generation: 1,
        };
        protocol
            .command(Command::Arm {
                attempt: selection.attempt,
                monitor: 8,
            })
            .unwrap();
        let result = protocol.finish_accept(
            selection,
            Options::default(),
            Instant::now() + Duration::from_millis(20),
        );
        assert!(matches!(result, Err(reason) if reason.contains("recording was stopped")));
        assert_eq!(
            *shared.events.lock().unwrap(),
            ["snapshot", "arm", "accept", "stop"]
        );
        let (output, _written) = super::super::recording_output(|_| Ok(()));
        let mut client = Client::new(PathBuf::new(), None, output);
        client.accept_gate.store(1, Ordering::SeqCst);
        assert!(!client.abort_pending_accept());
    }

    #[test]
    fn queued_accept_past_its_deadline_is_never_sent() {
        let shared = Shared::default();
        let mut protocol = Protocol::new(FakeTransport::new(shared.clone()));
        let snapshot = protocol.command(Command::Snapshot).unwrap();
        protocol.session = Some(snapshot.session);
        let (sender, receiver) = mpsc::channel();
        sender.send(Input::Arm(8)).unwrap();
        sender
            .send(Input::Accept(
                Decision {
                    target: Target::Display(8),
                    options: Options::default(),
                },
                Instant::now() - Duration::from_secs(1),
            ))
            .unwrap();
        assert!(drive_connected(protocol, receiver, &AtomicBool::new(false)).is_err());
        assert!(
            !shared
                .events
                .lock()
                .unwrap()
                .iter()
                .any(|event| event == "accept")
        );
    }

    #[test]
    fn sid_checked_pipe_client_talks_to_an_in_process_recorder() {
        let shared = Shared::default();
        let name = recorder_names(Some(&format!("picker-test-{}", std::process::id())))
            .unwrap()
            .1;
        let mut server = mdcap_capture::PipeServer::bind(&name).unwrap();
        let server_shared = shared.clone();
        let handle = thread::spawn(move || {
            let pipe = server.accept().unwrap();
            let mut host = Host::new(SessionToken(17), FakeReserve(server_shared), Instant::now());
            host.connected(1);
            let mut framer = crate::record::Framer::default();
            let mut bytes = [0; 4096];
            while let Ok(n) = pipe.read(&mut bytes) {
                if n == 0 {
                    break;
                }
                let (frames, too_long) = framer.push(&bytes[..n]);
                assert!(!too_long);
                for frame in frames {
                    for out in host.frame(1, &frame, Instant::now(), || None) {
                        match out {
                            Out::To { line, .. } | Out::All(line) => {
                                pipe.write_all(line.as_bytes()).unwrap()
                            }
                            Out::Others(..) => {}
                        }
                    }
                }
            }
        });
        let pipe = connect_recorder(&name, 1000).unwrap();
        let (input, inputs) = mpsc::channel();
        input.send(Input::Arm(8)).unwrap();
        input
            .send(Input::Accept(
                Decision {
                    target: Target::Display(8),
                    options: Options::default(),
                },
                Instant::now() + Duration::from_secs(8),
            ))
            .unwrap();
        assert!(matches!(
            drive(PipeTransport::new(pipe), inputs),
            Ok(LinkEvent::Accepted(_))
        ));
        handle.join().unwrap();
        assert_eq!(shared.reservations.load(Ordering::SeqCst), 1);
    }
}
