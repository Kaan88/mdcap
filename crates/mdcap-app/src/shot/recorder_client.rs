//! Picker-side recorder client. All pipe and process operations stay off the overlay thread.

use super::pick::{LinkEvent, RecorderLink};
use mdcap_capture::{PipeConn, Wake, connect_recorder, recorder_names, start_recorder_process};
use mdcap_model::{ids::CaptureId, picker::Decision, recording::Target};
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
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const WAIT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(25);

#[derive(Clone, Copy)]
enum Input {
    Arm(u64),
    Retarget(Target),
    Accept(Decision),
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
}

impl Client {
    pub fn new(root: PathBuf, instance: Option<String>) -> Self {
        let (notify, events) = mpsc::channel();
        Self {
            root,
            instance,
            sender: None,
            events,
            notify,
            id: None,
            cancelled: Arc::new(AtomicBool::new(false)),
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
        thread::spawn(move || {
            let result =
                connect_or_start(&root, instance.as_deref(), &cancelled).and_then(|protocol| {
                    match protocol {
                        Some(protocol) => drive_connected(protocol, inputs, &cancelled),
                        None => Ok(LinkEvent::Cancelled),
                    }
                });
            let event = result.unwrap_or_else(|detail| {
                eprintln!("record picker: {detail}");
                let _ = super::send(mdcap_proto::FromChild::Diagnostic {
                    detail: format!("record picker: {detail}"),
                });
                let message = if detail == "Recorder is already busy" {
                    "A recording is already in progress"
                } else {
                    "The recorder stopped or could not start"
                };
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
        self.send(Input::Accept(*decision));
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
    fn poll(&mut self) -> Option<LinkEvent> {
        let event = self.events.try_recv().ok()?;
        if let LinkEvent::Accepted(id) = event {
            self.id = Some(id);
        }
        Some(event)
    }
}

fn connect_or_start(
    root: &Path,
    instance: Option<&str>,
    cancelled: &AtomicBool,
) -> Result<Option<Protocol<PipeTransport>>, String> {
    let (_, name) = recorder_names(instance).map_err(|e| format!("Recorder identity: {e}"))?;
    let executable = std::env::current_exe().map_err(|e| format!("Recorder executable: {e}"))?;
    let mut args = vec![
        "record".into(),
        "--library".into(),
        root.as_os_str().to_owned(),
    ];
    if let Some(instance) = instance {
        args.extend(["--instance".into(), instance.into()]);
    }
    let began = Instant::now();
    acquire(
        cancelled,
        || match connect_recorder(&name, 100) {
            Ok(pipe) => {
                let mut protocol = Protocol::new(PipeTransport::new(pipe));
                let snapshot = protocol.command(Command::Snapshot)?;
                protocol.session = Some(snapshot.session);
                Ok(Some((protocol, snapshot.phase)))
            }
            Err(error) if retryable(&error) => Ok(None),
            Err(error) => Err(format!("Cannot connect to recorder: {error}")),
        },
        || {
            start_recorder_process(&executable, &args)
                .map_err(|e| format!("Cannot start recorder: {e}"))
        },
        mdcap_capture::RecorderProcess::has_exited,
        || began.elapsed(),
        || thread::sleep(Duration::from_millis(40)),
    )
}

/// Discovery and retry policy, independent of the pipe and clock for headless testing.
fn acquire<T, P>(
    cancelled: &AtomicBool,
    mut connect: impl FnMut() -> Result<Option<(T, Phase)>, String>,
    mut spawn: impl FnMut() -> Result<P, String>,
    mut exited: impl FnMut(&P) -> bool,
    mut now: impl FnMut() -> Duration,
    mut pause: impl FnMut(),
) -> Result<Option<T>, String> {
    let mut child = None;
    let mut last_spawn: Option<Duration> = None;
    loop {
        if cancelled.load(Ordering::SeqCst) {
            return Ok(None);
        }
        match connect()? {
            Some((connection, Phase::Idle)) => return Ok(Some(connection)),
            Some((_, Phase::Cancelled | Phase::Finished | Phase::Discarded | Phase::Failed)) => {}
            Some(_) => return Err("Recorder is already busy".into()),
            None => {
                let elapsed = now();
                if elapsed >= Duration::from_secs(2)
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
        io::ErrorKind::NotFound | io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    ) || error.raw_os_error() == Some(231) // ERROR_PIPE_BUSY
}

trait Transport {
    fn send(&mut self, request: &Request) -> Result<(), String>;
    fn receive(&mut self, timeout: Duration) -> Result<Option<FromRecorder>, String>;
}

struct PipeTransport {
    pipe: PipeConn,
    incoming: Receiver<Result<FromRecorder, String>>,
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
                            .and_then(|line| FromRecorder::decode(line).map_err(|e| e.to_string()))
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
        Self { pipe, incoming }
    }
}

impl Drop for PipeTransport {
    fn drop(&mut self) {
        self.pipe.shutdown();
    }
}

impl Transport for PipeTransport {
    fn send(&mut self, request: &Request) -> Result<(), String> {
        let line = encode_request(request).map_err(|e| e.to_string())?;
        let pipe = self.pipe.clone();
        let (done, result) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let _ = done.send(pipe.write_all(line.as_bytes()));
        });
        match result.recv_timeout(WAIT) {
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
        self.id.sequence += 1;
        let id = self.id;
        self.transport.send(&Request {
            session: self.session,
            id,
            command,
        })?;
        let deadline = Instant::now() + WAIT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("Recorder did not answer".into());
            }
            match self.transport.receive(remaining)? {
                Some(FromRecorder::Reply(reply)) if reply.request == id => {
                    reply
                        .result
                        .map_err(|error| format!("Recorder refused the request: {error:?}"))?;
                    let status = reply.status;
                    self.remember(status.clone())?;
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
            return Err(format!("Recorder stopped: {:?}", status.reason));
        }
        Ok(())
    }

    fn wait_reservation(&mut self) -> Result<CaptureId, String> {
        let deadline = Instant::now() + WAIT;
        loop {
            self.check_status()?;
            if let Some(id) = self.status.as_ref().and_then(|s| s.capture_id) {
                return Ok(id);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("Recorder did not confirm the reservation".into());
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

fn drive_connected<T: Transport>(
    protocol: Protocol<T>,
    inputs: Receiver<Input>,
    cancelled: &AtomicBool,
) -> Result<LinkEvent, String> {
    drive_with_heartbeat(protocol, inputs, cancelled, Duration::from_secs(10))
}

fn drive_with_heartbeat<T: Transport>(
    mut protocol: Protocol<T>,
    inputs: Receiver<Input>,
    cancelled: &AtomicBool,
    interval: Duration,
) -> Result<LinkEvent, String> {
    let attempt = AttemptId(protocol.id.client);
    let mut selection = Selection {
        attempt,
        generation: 1,
    };
    let mut target = None;
    let mut heartbeat = Instant::now();
    loop {
        match inputs.try_recv() {
            Ok(Input::Arm(monitor)) if monitor != 0 && target.is_none() => {
                if cancelled.load(Ordering::SeqCst) {
                    return Ok(LinkEvent::Cancelled);
                }
                protocol.command(Command::Arm { attempt, monitor })?;
                target = Some(Target::Display(monitor));
                heartbeat = Instant::now();
            }
            Ok(Input::Retarget(next)) if target.is_some() => {
                if target != Some(next) {
                    selection.generation = selection
                        .generation
                        .checked_add(1)
                        .ok_or("Too many target changes")?;
                    protocol.command(Command::Retarget {
                        selection,
                        target: next,
                    })?;
                    target = Some(next);
                }
            }
            Ok(Input::Accept(decision)) if target.is_some() => {
                if target != Some(decision.target) {
                    selection.generation = selection
                        .generation
                        .checked_add(1)
                        .ok_or("Too many target changes")?;
                    protocol.command(Command::Retarget {
                        selection,
                        target: decision.target,
                    })?;
                }
                let mut options = decision.options;
                options.countdown = false;
                protocol.command(Command::Accept { selection, options })?;
                return protocol.wait_reservation().map(LinkEvent::Accepted);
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
        if target.is_some() && heartbeat.elapsed() >= interval {
            protocol.command(Command::Snapshot)?;
            protocol.check_status()?;
            heartbeat = Instant::now();
        }
        match protocol.transport.receive(POLL)? {
            Some(FromRecorder::Status(status)) => {
                protocol.remember(status)?;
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
    let pipe = connect_recorder(&name, 1000).map_err(|e| e.to_string())?;
    let mut protocol = Protocol::new(PipeTransport::new(pipe));
    let snapshot = protocol.command(Command::Snapshot)?;
    protocol.session = Some(snapshot.session);
    let selection = snapshot
        .selection
        .ok_or("Scripted recorder has no selection")?;
    protocol.command(Command::SetDesired {
        selection,
        desired: mdcap_model::recording::DesiredState::Stopped,
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        record::{Host, Out, Reserve},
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
    use mdcap_proto::recording::{Options as RecordingOptions, decode_request};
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
    }

    struct FakeReserve(Shared);
    impl Reserve for FakeReserve {
        type Lease = ();
        fn reserve(
            &mut self,
            target: Target,
            options: RecordingOptions,
        ) -> Result<(CaptureId, ()), Reason> {
            self.0.reservations.fetch_add(1, Ordering::SeqCst);
            if self.0.fail_reservation.load(Ordering::SeqCst) {
                return Err(Reason::Diagnostic {
                    operation: "reserve".into(),
                    detail: "test failure".into(),
                    code: None,
                });
            }
            *self.0.target.lock().unwrap() = Some(target);
            *self.0.options.lock().unwrap() = Some(options);
            Ok((CaptureId::new(7, 1), ()))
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
            self.input.send(Input::Accept(*decision)).unwrap();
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
    fn cancelling_a_real_host_never_creates_its_library_directory() {
        let root = std::env::temp_dir().join(format!(
            "mdcap-picker-cancel-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        assert!(!root.exists());
        let mut host = Host::new(
            SessionToken(77),
            crate::record::Library {
                root: root.clone(),
                identity: None,
            },
            Instant::now(),
        );
        host.connected(1);
        let attempt = AttemptId(3);
        for (sequence, command) in [
            (
                1,
                Command::Arm {
                    attempt,
                    monitor: 8,
                },
            ),
            (2, Command::Cancel { attempt }),
        ] {
            let request = Request {
                session: Some(SessionToken(77)),
                id: RequestId {
                    client: 1,
                    session_nonce: 2,
                    sequence,
                },
                command,
            };
            let frame = encode_request(&request).unwrap();
            let responses = host.frame(1, frame.as_bytes(), Instant::now(), || None);
            assert!(responses.iter().any(|out| matches!(out, Out::To { line, .. }
                if matches!(FromRecorder::decode(line), Ok(FromRecorder::Reply(reply)) if reply.result.is_ok()))));
        }
        assert!(!root.exists());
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
                Duration::from_millis(10),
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
            || Duration::ZERO,
            || {},
        );
        assert!(matches!(busy, Err(reason) if reason == "Recorder is already busy"));
        assert!(!spawned);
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
            .send(Input::Accept(Decision {
                target: Target::Display(8),
                options: Options::default(),
            }))
            .unwrap();
        assert!(matches!(
            drive(PipeTransport::new(pipe), inputs),
            Ok(LinkEvent::Accepted(_))
        ));
        handle.join().unwrap();
        assert_eq!(shared.reservations.load(Ordering::SeqCst), 1);
    }
}
