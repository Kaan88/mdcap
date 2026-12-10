//! Event-driven recorder watcher. The resident never performs pipe I/O.
use std::collections::VecDeque;
use std::io;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc::{self, Receiver, Sender, TryRecvError},
};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mdcap_proto::recording::{
    self, Command, DesiredState, FromRecorder, MAX_FRAME_BYTES, Phase, Request, RequestId,
    Selection, SessionToken, Status,
};
use mdcap_recorder_ipc::{
    Signal, connect_recorder, recorder_names, recorder_signal_name, wait_signals,
    wait_signals_timeout,
};

#[cfg(not(test))]
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(test)]
const REQUEST_TIMEOUT: Duration = Duration::from_millis(300);

#[derive(Debug)]
pub enum Event {
    Status(Box<Status>),
    Disconnected,
    Error(String),
    StopFailed(String),
    ToggleFailed(String),
    ContactLost { stop_undelivered: bool },
    AttachmentIdle,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Stop {
    pub session: SessionToken,
    pub selection: Selection,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StopSource {
    Menu,
    Key,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StopRequest {
    take: Stop,
    source: StopSource,
    observed: Phase,
}

enum WakeRequest {
    Stop(StopRequest),
    Reattach,
}

pub struct Watcher {
    tx: Sender<WakeRequest>,
    toggle: Sender<(Stop, DesiredState)>,
    command: Signal,
    alive: Arc<AtomicBool>,
    connecting: Arc<AtomicBool>,
    #[cfg(test)]
    iterations: Arc<AtomicUsize>,
    pub events: Receiver<Event>,
}

impl Watcher {
    pub fn start(instance: Option<String>, wake: impl Fn() + Send + 'static) -> io::Result<Self> {
        let (_, pipe) = recorder_names(instance.as_deref())?;
        // If the shared event is unavailable, still try to reattach at startup. The private
        // fallback never signals, so explicit Stop can also request discovery.
        let signal = recorder_signal_name(instance.as_deref())
            .and_then(|name| Signal::named(&name))
            .or_else(|_| Signal::new())?;
        Self::start_pipe(pipe, signal, wake)
    }
    pub fn start_pipe(
        name: String,
        up: Signal,
        wake: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        let (tx, commands) = mpsc::channel();
        let (toggle, toggles) = mpsc::channel();
        let (events, rx) = mpsc::channel();
        let command = Signal::new()?;
        let worker_command = command.clone();
        let alive = Arc::new(AtomicBool::new(true));
        let worker_alive = alive.clone();
        let wake_alive = alive.clone();
        let connecting = Arc::new(AtomicBool::new(true));
        let worker_connecting = connecting.clone();
        let iterations = Arc::new(AtomicUsize::new(0));
        let worker_iterations = iterations.clone();
        thread::Builder::new()
            .name("recorder-watcher".into())
            .spawn(move || {
                run(
                    &name,
                    up,
                    worker_command,
                    (commands, toggles),
                    events,
                    WorkerState {
                        alive: worker_alive,
                        connecting: worker_connecting,
                        iterations: worker_iterations,
                    },
                    move || {
                        if wake_alive.load(Ordering::Acquire) {
                            wake();
                        }
                    },
                )
            })?;
        Ok(Self {
            tx,
            toggle,
            command,
            alive,
            connecting,
            #[cfg(test)]
            iterations,
            events: rx,
        })
    }
    pub fn stop(&self, take: Stop, source: StopSource, observed: Phase) -> bool {
        self.request(WakeRequest::Stop(StopRequest {
            take,
            source,
            observed,
        }))
    }
    pub fn reattach(&self) -> bool {
        self.request(WakeRequest::Reattach)
    }
    fn request(&self, request: WakeRequest) -> bool {
        self.tx.send(request).is_ok() && self.command.set().is_ok()
    }
    pub fn set_running(&self, stop: Stop, desired: DesiredState) {
        let _ = self.toggle.send((stop, desired));
        let _ = self.command.set();
    }
    pub fn connecting(&self) -> bool {
        self.connecting.load(Ordering::Acquire)
    }
    pub fn shutdown(&self) {
        self.alive.store(false, Ordering::Release);
        let _ = self.command.set();
    }
}
impl Drop for Watcher {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn terminal(phase: Phase) -> bool {
    matches!(
        phase,
        Phase::Finished | Phase::Cancelled | Phase::Discarded | Phase::Failed
    )
}
fn uncertain_recording(phase: Phase) -> bool {
    matches!(phase, Phase::Starting | Phase::Running | Phase::Paused | Phase::Stopping | Phase::Finalizing)
}
fn exhausted_event(uncertain: bool, pending: bool) -> Option<Event> {
    if uncertain {
        Some(Event::ContactLost {
            stop_undelivered: pending,
        })
    } else {
        pending.then(|| Event::StopFailed("Stop was not acknowledged after reconnecting".into()))
    }
}

fn queue_stop(pending: &mut VecDeque<StopRequest>, stop: StopRequest) {
    if !pending.contains(&stop) {
        pending.push_back(stop);
    }
}

fn may_retry_disconnect(status: Option<&Status>) -> bool {
    status.is_none_or(|s| s.phase != Phase::Idle && !terminal(s.phase))
}

fn stop_matches(status: &Status, stop: Stop) -> bool {
    status.session == stop.session && status.selection == Some(stop.selection)
}

impl StopRequest {
    fn command(self, status: &Status) -> Option<Command> {
        let selection = status.selection?;
        let follows_attempt = matches!(self.source, StopSource::Key)
            && matches!(self.observed, Phase::Arming | Phase::Armed);
        if status.session != self.take.session
            || !(selection == self.take.selection
                || (follows_attempt && selection.attempt == self.take.selection.attempt))
            || status.desired == Some(DesiredState::Stopped)
        {
            return None;
        }
        match status.phase {
            Phase::Arming | Phase::Armed if follows_attempt => Some(Command::Cancel {
                attempt: selection.attempt,
            }),
            Phase::Arming | Phase::Armed => Some(Command::StopSelection { selection }),
            Phase::Starting | Phase::Running | Phase::Paused => Some(Command::SetDesired {
                selection,
                desired: DesiredState::Stopped,
            }),
            _ => None,
        }
    }

    fn crossed_accept(self, status: &Status) -> bool {
        matches!(
            status.phase,
            Phase::Starting | Phase::Running | Phase::Paused
        ) && self.command(status).is_some()
    }
}

fn send(conn: &mdcap_recorder_ipc::PipeConn, request: Request) -> io::Result<()> {
    let frame = recording::encode_request(&request).map_err(io::Error::other)?;
    conn.write_all_timeout(frame.as_bytes(), 250)
}

fn send_watch(connecting: &AtomicBool, send: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    let result = send();
    if result.is_err() {
        connecting.store(false, Ordering::Release);
    }
    result
}

struct WorkerState {
    alive: Arc<AtomicBool>,
    connecting: Arc<AtomicBool>,
    iterations: Arc<AtomicUsize>,
}

fn run(
    name: &str,
    up: Signal,
    command: Signal,
    (commands, toggles): (Receiver<WakeRequest>, Receiver<(Stop, DesiredState)>),
    events: Sender<Event>,
    state: WorkerState,
    wake: impl Fn(),
) {
    let WorkerState {
        alive,
        connecting,
        iterations,
    } = state;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        ^ u128::from(std::process::id());
    let mut id = RequestId {
        client: u64::from(std::process::id()),
        session_nonce: nonce,
        sequence: 0,
    };
    let mut attempt = true;
    let mut pending = VecDeque::new();
    let mut retries = 0u8;
    let mut retrying = false;
    let mut uncertain = false;
    let mut explicit_reattach = false;
    loop {
        iterations.fetch_add(1, Ordering::Relaxed);
        if !alive.load(Ordering::Acquire) {
            return;
        }
        if !attempt {
            connecting.store(false, Ordering::Release);
            if retries == 0 && retrying {
                if let Some(event) = exhausted_event(uncertain, !pending.is_empty()) {
                    let _ = events.send(event);
                    wake();
                }
                if std::mem::take(&mut explicit_reattach) {
                    let _ = events.send(Event::AttachmentIdle);
                    wake();
                }
                pending.clear();
                uncertain = false;
                retrying = false;
            }
            let waited = if retries > 0 {
                wait_signals_timeout(&up, &command, 650)
            } else {
                wait_signals(&up, &command).map(Some)
            };
            match waited {
                Ok(Some(0)) => {
                    attempt = true;
                    retries = 2;
                    retrying = true;
                }
                Ok(Some(_)) => {
                    let mut reattach = false;
                    while let Ok(request) = commands.try_recv() {
                        match request {
                            WakeRequest::Stop(stop) => queue_stop(&mut pending, stop),
                            WakeRequest::Reattach => {
                                reattach = true;
                                explicit_reattach = true;
                            }
                        }
                    }
                    if (reattach || !pending.is_empty()) && !retrying {
                        attempt = true;
                        retries = 2;
                        retrying = true;
                    }
                }
                Ok(None) => {
                    retries -= 1;
                    attempt = true;
                }
                Err(_) => return,
            }
            continue;
        }
        attempt = false;
        connecting.store(true, Ordering::Release);
        // Consume only signals already present before this attempt. A later startup must remain
        // signaled if this connection closes during attachment.
        if up.take() {
            retries = retries.max(2);
            retrying = true;
        }
        let result = connect_recorder(name, 200);
        let conn = match result {
            Ok(conn) => conn,
            Err(error) => {
                connecting.store(false, Ordering::Release);
                if error.kind() == io::ErrorKind::PermissionDenied && alive.load(Ordering::Acquire)
                {
                    let _ = events.send(Event::Error(
                        "Cannot attach to the recorder: access denied.".into(),
                    ));
                    wake();
                }
                continue;
            }
        };
        id.sequence += 1;
        let watch_id = id;
        if send_watch(&connecting, || {
            send(
                &conn,
                Request {
                    session: None,
                    id,
                    command: Command::Watch,
                },
            )
        })
        .is_err()
        {
            conn.shutdown();
            connecting.store(false, Ordering::Release);
            if !retrying {
                retries = 3;
                retrying = true;
            }
            continue;
        }
        let connected_at = Instant::now();
        let mut watch_deadline = Some(connected_at + REQUEST_TIMEOUT);
        let mut stop_deadline = None;
        let mut retry_disconnect = true;
        let mut latest: Option<Status> = None;
        let mut in_flight: Option<(RequestId, StopRequest, bool)> = None;
        let mut toggle_flight: Option<(RequestId, Stop, DesiredState, Instant)> = None;
        let mut bytes = Vec::new();
        let mut legacy = false;
        'connected: loop {
            iterations.fetch_add(1, Ordering::Relaxed);
            if !alive.load(Ordering::Acquire) {
                conn.shutdown();
                return;
            }
            // A genuinely stable connection earns a fresh recovery budget, but never reset a
            // budget while a user-requested stop is awaiting delivery or acknowledgement.
            if connected_at.elapsed() >= Duration::from_secs(2)
                && watch_deadline.is_none()
                && pending.is_empty()
                && in_flight.is_none()
            {
                retries = 0;
                retrying = false;
            }
            loop {
                match commands.try_recv() {
                    Ok(WakeRequest::Stop(stop)) => {
                        if !in_flight.is_some_and(|(_, current, _)| current == stop) {
                            queue_stop(&mut pending, stop);
                        }
                    }
                    Ok(WakeRequest::Reattach) => {}
                    Err(TryRecvError::Disconnected) => {
                        conn.shutdown();
                        return;
                    }
                    Err(TryRecvError::Empty) => break,
                }
            }
            while let Ok((take, desired)) = toggles.try_recv() {
              if let Some(status) = &latest {
                let allowed = matches!((status.phase, &desired),
                    (Phase::Running, DesiredState::Paused) | (Phase::Paused, DesiredState::Running));
                if stop_matches(status, take) && allowed && status.desired != Some(DesiredState::Stopped)
                    && status.discard_confirmation.is_none() && pending.is_empty() && in_flight.is_none() && toggle_flight.is_none() {
                    id.sequence += 1;
                    if send(&conn, Request { session: Some(take.session), id, command: Command::SetDesired { selection: take.selection, desired: desired.clone() } }).is_err() {
                        let _ = events.send(Event::ToggleFailed("Recording pause/resume could not be delivered.".into()));
                        wake();
                        break 'connected;
                    }
                    toggle_flight = Some((id, take, desired, Instant::now() + REQUEST_TIMEOUT));
                }
              }
            }
            while in_flight.is_none()
                && let Some(status) = &latest
                && let Some(stop) = pending.pop_front()
            {
                if let Some(action) = stop.command(status) {
                    let was_cancel = matches!(action, Command::Cancel { .. });
                    id.sequence += 1;
                    if send(
                        &conn,
                        Request {
                            session: Some(stop.take.session),
                            id,
                            command: action,
                        },
                    )
                    .is_err()
                    {
                        queue_stop(&mut pending, stop);
                        break 'connected;
                    }
                    in_flight = Some((id, stop, was_cancel));
                    stop_deadline = Some(Instant::now() + REQUEST_TIMEOUT);
                }
            }
            let mut buf = [0u8; 2048];
            let deadline = watch_deadline.into_iter().chain(stop_deadline).chain(toggle_flight.as_ref().map(|(_, _, _, deadline)| *deadline)).min();
            let result = if let Some(deadline) = deadline {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    Err(io::ErrorKind::TimedOut.into())
                } else {
                    let millis = remaining
                        .as_millis()
                        .saturating_add(1)
                        .min(u128::from(u32::MAX - 1)) as u32;
                    conn.read_or_signal_timeout(&mut buf, &command, millis)
                }
            } else {
                conn.read_or_signal(&mut buf, &command)
            };
            match result {
                Ok(0) => {
                    retry_disconnect = may_retry_disconnect(latest.as_ref());
                    break;
                }
                Ok(n) => {
                    bytes.extend_from_slice(&buf[..n]);
                    while let Some(end) = bytes.iter().position(|b| *b == b'\n') {
                        let frame: Vec<_> = bytes.drain(..=end).collect();
                        let Ok(line) = std::str::from_utf8(&frame) else {
                            break 'connected;
                        };
                        let status = match FromRecorder::decode(line) {
                            Ok(FromRecorder::Status(status)) => Some(status),
                            Ok(FromRecorder::Reply(reply)) => {
                                if toggle_flight.as_ref().is_some_and(|(request, _, _, _)| *request == reply.request) {
                                    if let Err(error) = &reply.result {
                                        let _ = events.send(Event::ToggleFailed(format!("Recording pause/resume failed: {error:?}")));
                                        wake();
                                    }
                                    toggle_flight = None;
                                }
                                if reply.request == watch_id {
                                    watch_deadline = None;
                                    if reply.result.is_err() {
                                        legacy = true;
                                    }
                                }
                                if let Some((request, stop, was_cancel)) = in_flight
                                    && reply.request == request
                                {
                                    if let Err(error) = reply.result {
                                        if was_cancel && stop.crossed_accept(&reply.status) {
                                            queue_stop(&mut pending, stop);
                                        } else if stop.command(&reply.status).is_some() {
                                            let _ = events
                                                .send(Event::StopFailed(format!("{error:?}")));
                                            wake();
                                        }
                                    }
                                    in_flight = None;
                                    stop_deadline = None;
                                }
                                Some(reply.status)
                            }
                            Ok(FromRecorder::ProtocolError(error)) => {
                                let _ = events.send(Event::Error(format!(
                                    "Recorder communication error: {error}"
                                )));
                                wake();
                                None
                            }
                            Err(_) => None,
                        };
                        if let Some(status) = status {
                            if toggle_flight.as_ref().is_some_and(|(_, take, desired, _)| stop_matches(&status, *take) && status.desired.as_ref() == Some(desired)) {
                                toggle_flight = None;
                            }
                            uncertain = false;
                            explicit_reattach = false;
                            if let Some((_, stop, _)) = in_flight
                                && stop.command(&status).is_none()
                            {
                                in_flight = None;
                                stop_deadline = None;
                            }
                            connecting.store(false, Ordering::Release);
                            if latest.as_ref().is_none_or(|old| {
                                old.session != status.session || status.sequence > old.sequence
                            }) {
                                latest = Some(status.clone());
                                if events
                                    .send(Event::Status(Box::new(status.clone())))
                                    .is_err()
                                {
                                    conn.shutdown();
                                    return;
                                }
                                if alive.load(Ordering::Acquire) {
                                    wake();
                                }
                            }
                            if legacy && (status.phase == Phase::Idle || terminal(status.phase)) {
                                retry_disconnect = false;
                                break 'connected;
                            }
                        }
                    }
                    if bytes.len() > MAX_FRAME_BYTES {
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == io::ErrorKind::TimedOut => {
                    retry_disconnect = true;
                    break;
                }
                Err(_) => {
                    retry_disconnect = may_retry_disconnect(latest.as_ref());
                    break;
                }
            }
        }
        conn.shutdown();
        if toggle_flight.is_some() {
            let _ = events.send(Event::ToggleFailed("Recording pause/resume was not acknowledged.".into()));
            wake();
        }
        while toggles.try_recv().is_ok() {}
        connecting.store(false, Ordering::Release);
        if let Some((_, stop, _)) = in_flight {
            queue_stop(&mut pending, stop);
        }
        retry_disconnect |= !pending.is_empty();
        if retry_disconnect {
            // Only a stable connection starts a new recovery budget. A peer that accepts,
            // answers, and immediately drops must not turn retries into idle polling.
            if !retrying
                || (watch_deadline.is_none()
                    && pending.is_empty()
                    && connected_at.elapsed() >= Duration::from_secs(2))
            {
                retries = 3;
                retrying = true;
            }
        } else {
            retries = 0;
            retrying = false;
        }
        if latest.is_some()
            && events.send(Event::Disconnected).is_ok()
            && alive.load(Ordering::Acquire)
        {
            if retry_disconnect
                && latest.as_ref().is_some_and(|s| uncertain_recording(s.phase))
            {
                uncertain = true;
            }
            wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_model::recording::{AttemptId, Recorder};
    use mdcap_proto::recording::{ControlError, Reply};
    use mdcap_recorder_ipc::{PipeConn, PipeServer, PipeStop};
    use std::sync::{Mutex, atomic::AtomicUsize};
    use std::time::{Duration, Instant};

    #[test]
    fn exhausted_recovery_emits_one_appropriate_notice() {
        assert!(!uncertain_recording(Phase::Armed));
        assert!(uncertain_recording(Phase::Running));
        assert!(matches!(exhausted_event(true, true), Some(Event::ContactLost { stop_undelivered: true })));
        assert!(matches!(exhausted_event(false, true), Some(Event::StopFailed(_))));
        assert!(exhausted_event(false, false).is_none());
    }

    fn names() -> (String, Signal) {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let instance = format!(
            "r19a-event-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        (
            recorder_names(Some(&instance)).unwrap().1,
            Signal::named(&recorder_signal_name(Some(&instance)).unwrap()).unwrap(),
        )
    }
    fn running() -> Status {
        let mut status = Recorder::new(SessionToken(71)).status().clone();
        status.phase = Phase::Running;
        status.selection = Some(Selection {
            attempt: AttemptId(17),
            generation: 1,
        });
        status
    }
    #[test]
    fn an_armed_key_stop_follows_accept_but_a_menu_stop_cannot_follow_retarget() {
        let mut status = running();
        let stop = Stop {
            session: status.session,
            selection: status.selection.unwrap(),
        };
        let key = StopRequest {
            take: stop,
            source: StopSource::Key,
            observed: Phase::Armed,
        };
        let menu = StopRequest {
            source: StopSource::Menu,
            ..key
        };
        status.phase = Phase::Armed;
        assert_eq!(
            menu.command(&status),
            Some(Command::StopSelection {
                selection: stop.selection,
            })
        );
        status.selection.as_mut().unwrap().generation += 1;
        assert_eq!(menu.command(&status), None);
        status.phase = Phase::Running;
        assert_eq!(
            key.command(&status),
            Some(Command::SetDesired {
                selection: status.selection.unwrap(),
                desired: DesiredState::Stopped,
            })
        );
        assert_eq!(menu.command(&status), None);
        assert_eq!(
            StopRequest {
                observed: Phase::Running,
                ..key
            }
            .command(&status),
            None
        );
        status.session = SessionToken(72);
        assert_eq!(key.command(&status), None);
        status.session = stop.session;
        status.selection.as_mut().unwrap().attempt = AttemptId(18);
        assert_eq!(key.command(&status), None);
    }
    struct Fake {
        peer: Arc<Mutex<Option<PipeConn>>>,
        status: Arc<Mutex<Status>>,
        requests: Arc<AtomicUsize>,
        stops: Arc<AtomicUsize>,
        mutations: Arc<Mutex<Vec<Command>>>,
        finish_on_stop: Arc<AtomicBool>,
        close_on_stop: Arc<AtomicBool>,
        reject_stop: Arc<AtomicBool>,
        accept_on_cancel: Arc<AtomicBool>,
        ignore_watch: Arc<AtomicBool>,
        ignore_mutations: Arc<AtomicBool>,
        drop_stops: Arc<AtomicUsize>,
        accept_before_drop: Arc<AtomicBool>,
        stop: PipeStop,
        thread: Option<thread::JoinHandle<()>>,
    }
    impl Fake {
        fn new(name: &str, initial: Status, legacy: bool) -> Self {
            let mut server = PipeServer::bind(name).unwrap();
            let stop = server.stop_handle();
            let peer = Arc::new(Mutex::new(None));
            let status = Arc::new(Mutex::new(initial));
            let requests = Arc::new(AtomicUsize::new(0));
            let stops = Arc::new(AtomicUsize::new(0));
            let mutations = Arc::new(Mutex::new(Vec::new()));
            let observed = mutations.clone();
            let finish_on_stop = Arc::new(AtomicBool::new(false));
            let close_on_stop = Arc::new(AtomicBool::new(false));
            let reject_stop = Arc::new(AtomicBool::new(false));
            let accept_on_cancel = Arc::new(AtomicBool::new(false));
            let accept_cancel = accept_on_cancel.clone();
            let ignore_watch = Arc::new(AtomicBool::new(false));
            let ignore_mutations = Arc::new(AtomicBool::new(false));
            let silent_watch = ignore_watch.clone();
            let silent_mutations = ignore_mutations.clone();
            let drop_stops = Arc::new(AtomicUsize::new(0));
            let drop_remaining = drop_stops.clone();
            let accept_before_drop = Arc::new(AtomicBool::new(false));
            let accept_drop = accept_before_drop.clone();
            let close = close_on_stop.clone();
            let reject = reject_stop.clone();
            let p = peer.clone();
            let st = status.clone();
            let count = requests.clone();
            let stopped = stops.clone();
            let finish = finish_on_stop.clone();
            let thread = thread::spawn(move || {
                while let Ok(conn) = server.accept() {
                    *p.lock().unwrap() = Some(conn.clone());
                    let mut bytes = Vec::new();
                    'client: loop {
                        let mut buffer = [0u8; 1024];
                        match conn.read(&mut buffer) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => bytes.extend_from_slice(&buffer[..n]),
                        }
                        while let Some(end) = bytes.iter().position(|b| *b == b'\n') {
                            let frame: Vec<_> = bytes.drain(..=end).collect();
                            let req =
                                recording::decode_request(std::str::from_utf8(&frame).unwrap())
                                    .unwrap();
                            count.fetch_add(1, Ordering::SeqCst);
                            if (matches!(req.command, Command::Watch)
                                && silent_watch.load(Ordering::SeqCst))
                                || (matches!(
                                    req.command,
                                    Command::Cancel { .. } | Command::SetDesired { .. }
                                ) && silent_mutations.load(Ordering::SeqCst))
                            {
                                continue;
                            }
                            let mut s = st.lock().unwrap();
                            let result = match &req.command {
                                Command::Watch if legacy => Err(ControlError::Unsupported),
                                Command::SetDesired { .. } | Command::Cancel { .. } => {
                                    stopped.fetch_add(1, Ordering::SeqCst);
                                    observed.lock().unwrap().push(req.command.clone());
                                    if matches!(req.command, Command::Cancel { .. })
                                        && accept_cancel.swap(false, Ordering::SeqCst)
                                    {
                                        s.phase = Phase::Running;
                                        s.selection.as_mut().unwrap().generation += 1;
                                        s.sequence += 1;
                                        let reply = FromRecorder::Reply(Reply {
                                            request: req.id,
                                            result: Err(ControlError::IllegalTransition),
                                            status: s.clone(),
                                        })
                                        .encode()
                                        .unwrap();
                                        drop(s);
                                        let _ = conn.write_all_timeout(reply.as_bytes(), 200);
                                        continue;
                                    }
                                    if drop_remaining
                                        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                                            n.checked_sub(1)
                                        })
                                        .is_ok()
                                    {
                                        if accept_drop.load(Ordering::SeqCst) {
                                            s.phase = Phase::Stopping;
                                            s.desired = Some(DesiredState::Stopped);
                                            s.sequence += 1;
                                        }
                                        drop(s);
                                        conn.shutdown();
                                        break 'client;
                                    }
                                    if reject.load(Ordering::SeqCst) {
                                        drop(s);
                                        let reply = FromRecorder::Reply(Reply {
                                            request: req.id,
                                            result: Err(ControlError::IllegalTransition),
                                            status: st.lock().unwrap().clone(),
                                        })
                                        .encode()
                                        .unwrap();
                                        let _ = conn.write_all_timeout(reply.as_bytes(), 200);
                                        continue;
                                    }
                                    if finish.load(Ordering::SeqCst) {
                                        s.phase = Phase::Finished;
                                        s.sequence += 1;
                                    } else {
                                        s.phase = Phase::Stopping;
                                        s.desired = Some(DesiredState::Stopped);
                                        s.sequence += 1;
                                    }
                                    Ok(())
                                }
                                _ => Ok(()),
                            };
                            let reply = FromRecorder::Reply(Reply {
                                request: req.id,
                                result,
                                status: s.clone(),
                            })
                            .encode()
                            .unwrap();
                            drop(s);
                            if conn.write_all_timeout(reply.as_bytes(), 200).is_err() {
                                break;
                            }
                            if matches!(
                                req.command,
                                Command::SetDesired { .. } | Command::Cancel { .. }
                            ) && close.load(Ordering::SeqCst)
                            {
                                conn.shutdown();
                                break 'client;
                            }
                        }
                    }
                    *p.lock().unwrap() = None;
                }
            });
            Self {
                peer,
                status,
                requests,
                stops,
                mutations,
                finish_on_stop,
                close_on_stop,
                reject_stop,
                accept_on_cancel,
                ignore_watch,
                ignore_mutations,
                drop_stops,
                accept_before_drop,
                stop,
                thread: Some(thread),
            }
        }
        fn push(&self, status: Status) {
            *self.status.lock().unwrap() = status.clone();
            let line = FromRecorder::Status(status).encode().unwrap();
            self.peer
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .write_all_timeout(line.as_bytes(), 200)
                .unwrap();
        }
        fn disconnect(&self) {
            if let Some(conn) = self.peer.lock().unwrap().as_ref() {
                conn.shutdown();
            }
        }
    }
    impl Drop for Fake {
        fn drop(&mut self) {
            self.disconnect();
            self.stop.stop().unwrap();
            self.thread.take().unwrap().join().unwrap();
        }
    }
    fn next_status(watcher: &Watcher) -> Status {
        loop {
            if let Event::Status(s) = watcher.events.recv_timeout(Duration::from_secs(4)).unwrap() {
                return *s;
            }
        }
    }
    #[test]
    fn tray_toggle_reports_rejection_and_timeout() {
        for reject in [true, false] {
            let (name, up) = names();
            let fake = Fake::new(&name, running(), false);
            fake.reject_stop.store(reject, Ordering::SeqCst);
            fake.ignore_mutations.store(!reject, Ordering::SeqCst);
            let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
            let status = next_status(&watcher);
            watcher.set_running(Stop { session: status.session, selection: status.selection.unwrap() }, DesiredState::Paused);
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                let event = watcher.events.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap();
                if matches!(event, Event::ToggleFailed(_)) { break; }
            }
        }
    }
    #[test]
    fn idle_has_zero_wakes_and_start_event_connects_promptly() {
        let (name, up) = names();
        let watcher = Watcher::start_pipe(name.clone(), up.clone(), || {}).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while watcher.connecting() || watcher.iterations.load(Ordering::SeqCst) < 2 {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        let before = watcher.iterations.load(Ordering::SeqCst);
        thread::sleep(Duration::from_secs(2));
        assert_eq!(before, watcher.iterations.load(Ordering::SeqCst));
        let fake = Fake::new(&name, running(), false);
        let now = Instant::now();
        up.set().unwrap();
        assert_eq!(next_status(&watcher).phase, Phase::Running);
        assert!(now.elapsed() < Duration::from_secs(2));
        drop(watcher);
        drop(fake);
    }
    #[test]
    fn tray_restart_reattaches_and_connected_watcher_does_not_poll() {
        let (name, up) = names();
        let fake = Fake::new(&name, running(), false);
        let first = Watcher::start_pipe(name.clone(), up.clone(), || {}).unwrap();
        let initial = next_status(&first);
        drop(first);
        let second = Watcher::start_pipe(name, up, || {}).unwrap();
        let attached = next_status(&second);
        assert_eq!(initial.session, attached.session);
        let deadline = Instant::now() + Duration::from_secs(2);
        while second.iterations.load(Ordering::SeqCst) < 3 {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        let before = fake.requests.load(Ordering::SeqCst);
        let iterations = second.iterations.load(Ordering::SeqCst);
        thread::sleep(Duration::from_millis(1200));
        assert_eq!(fake.requests.load(Ordering::SeqCst), before);
        assert_eq!(second.iterations.load(Ordering::SeqCst), iterations);
        fake.push(attached.clone());
        assert!(
            second
                .events
                .recv_timeout(Duration::from_millis(200))
                .is_err()
        );
        let mut changed = attached;
        changed.sequence += 1;
        fake.push(changed.clone());
        assert_eq!(next_status(&second).sequence, changed.sequence);
        drop(second);
        drop(fake);
    }
    #[test]
    fn low_disk_push_produces_one_notice() {
        let (name, up) = names();
        let fake = Fake::new(&name, running(), false);
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        let mut status = next_status(&watcher);
        let mut view = crate::recording::RecordingView::default();
        view.update(status.clone(), 0);
        status.sequence += 1;
        status.phase = Phase::Stopping;
        status.reason = Some(mdcap_proto::recording::Reason::DiskLow { free_bytes: 100 });
        fake.push(status.clone());
        assert_eq!(
            view.update(next_status(&watcher), 1).unwrap().text,
            "Recording stopped: disk space is low."
        );
        status.sequence += 1;
        status.reason = Some(mdcap_proto::recording::Reason::DiskLow { free_bytes: 90 });
        fake.push(status);
        assert!(view.update(next_status(&watcher), 2).is_none());
        drop(watcher);
        drop(fake);
    }

    #[test]
    fn armed_hotkey_cancels_the_current_attempt() {
        let (name, up) = names();
        let mut armed = running();
        armed.phase = Phase::Armed;
        let fake = Fake::new(&name, armed, false);
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        let observed = next_status(&watcher);
        watcher.stop(
            Stop {
                session: observed.session,
                selection: observed.selection.unwrap(),
            },
            StopSource::Key,
            observed.phase,
        );
        next_status(&watcher);
        assert_eq!(
            *fake.mutations.lock().unwrap(),
            vec![Command::Cancel {
                attempt: observed.selection.unwrap().attempt
            }]
        );
        drop(watcher);
        drop(fake);
    }

    #[test]
    fn unanswered_watch_retries_without_idle_polling() {
        let (name, up) = names();
        let fake = Fake::new(&name, running(), false);
        fake.ignore_watch.store(true, Ordering::SeqCst);
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        let until = Instant::now() + Duration::from_secs(4);
        while fake.requests.load(Ordering::SeqCst) < 2 && Instant::now() < until {
            thread::sleep(Duration::from_millis(20));
        }
        let attempts = fake.requests.load(Ordering::SeqCst);
        drop(watcher);
        drop(fake);
        assert!(attempts >= 2, "silent Watch did not reconnect");
    }

    #[test]
    fn unanswered_stop_or_cancel_is_retried() {
        for phase in [Phase::Armed, Phase::Running] {
            let (name, up) = names();
            let mut initial = running();
            initial.phase = phase;
            let fake = Fake::new(&name, initial, false);
            fake.ignore_mutations.store(true, Ordering::SeqCst);
            let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
            let status = next_status(&watcher);
            watcher.stop(
                Stop {
                    session: status.session,
                    selection: status.selection.unwrap(),
                },
                StopSource::Key,
                status.phase,
            );
            let until = Instant::now() + Duration::from_secs(4);
            while fake.requests.load(Ordering::SeqCst) < 3 && Instant::now() < until {
                thread::sleep(Duration::from_millis(20));
            }
            let requests = fake.requests.load(Ordering::SeqCst);
            drop(watcher);
            drop(fake);
            assert!(requests >= 3, "silent {phase:?} command did not reconnect");
        }
    }
    #[test]
    fn cancel_crossing_accept_reconciles_to_stop() {
        let (name, up) = names();
        let mut armed = running();
        armed.phase = Phase::Armed;
        let fake = Fake::new(&name, armed, false);
        fake.accept_on_cancel.store(true, Ordering::SeqCst);
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        let observed = next_status(&watcher);
        let selection = observed.selection.unwrap();
        watcher.stop(
            Stop {
                session: observed.session,
                selection,
            },
            StopSource::Key,
            observed.phase,
        );
        assert_eq!(next_status(&watcher).phase, Phase::Running);
        assert_eq!(next_status(&watcher).phase, Phase::Stopping);
        assert_eq!(
            *fake.mutations.lock().unwrap(),
            vec![
                Command::Cancel {
                    attempt: selection.attempt
                },
                Command::SetDesired {
                    selection: Selection { generation: selection.generation + 1, ..selection },
                    desired: DesiredState::Stopped
                }
            ]
        );
    }

    #[test]
    fn armed_key_consumed_after_accept_stops_the_new_generation() {
        let (name, up) = names();
        let mut armed = running();
        armed.phase = Phase::Armed;
        let fake = Fake::new(&name, armed, false);
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        let observed = next_status(&watcher);
        let mut active = observed.clone();
        active.sequence += 1;
        active.phase = Phase::Running;
        active.selection.as_mut().unwrap().generation += 1;
        fake.push(active.clone());
        assert_eq!(next_status(&watcher).selection, active.selection);

        watcher.stop(
            Stop {
                session: observed.session,
                selection: observed.selection.unwrap(),
            },
            StopSource::Key,
            observed.phase,
        );
        assert_eq!(next_status(&watcher).phase, Phase::Stopping);
        assert_eq!(
            *fake.mutations.lock().unwrap(),
            vec![Command::SetDesired {
                selection: active.selection.unwrap(),
                desired: DesiredState::Stopped,
            }]
        );
    }
    #[test]
    fn shutdown_suppresses_future_window_wakes() {
        let (name, up) = names();
        let fake = Fake::new(&name, running(), false);
        let wakes = Arc::new(AtomicUsize::new(0));
        let called = wakes.clone();
        let watcher = Watcher::start_pipe(name, up, move || {
            called.fetch_add(1, Ordering::SeqCst);
        })
        .unwrap();
        let mut s = next_status(&watcher);
        watcher.shutdown();
        let count = wakes.load(Ordering::SeqCst);
        s.sequence += 1;
        // The peer may close immediately after shutdown; either outcome is acceptable.
        if let Some(conn) = fake.peer.lock().unwrap().as_ref() {
            let _ =
                conn.write_all_timeout(FromRecorder::Status(s).encode().unwrap().as_bytes(), 200);
        }
        thread::sleep(Duration::from_millis(100));
        assert_eq!(count, wakes.load(Ordering::SeqCst));
        drop(watcher);
        drop(fake);
    }

    #[test]
    fn stop_racing_finish_and_terminal_wait_for_server_close() {
        let (name, up) = names();
        let fake = Fake::new(&name, running(), false);
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        let observed = next_status(&watcher);
        fake.finish_on_stop.store(true, Ordering::SeqCst);
        watcher.stop(
            Stop {
                session: observed.session,
                selection: observed.selection.unwrap(),
            },
            StopSource::Key,
            observed.phase,
        );
        assert_eq!(next_status(&watcher).phase, Phase::Finished);
        assert_eq!(fake.stops.load(Ordering::SeqCst), 1);
        assert!(
            watcher
                .events
                .recv_timeout(Duration::from_millis(300))
                .is_err()
        );
        fake.disconnect();
        assert!(matches!(
            watcher.events.recv_timeout(Duration::from_secs(2)).unwrap(),
            Event::Disconnected
        ));
        drop(watcher);
        drop(fake);
    }
    #[test]
    fn inaccessible_discovery_event_still_attempts_startup_attachment() {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let instance = format!(
            "no-signal-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let event = recorder_signal_name(Some(&instance)).unwrap();
        let _conflict = mdcap_recorder_ipc::claim_recorder(&event).unwrap().unwrap();
        let pipe = recorder_names(Some(&instance)).unwrap().1;
        let fake = Fake::new(&pipe, running(), false);
        let watcher = Watcher::start(Some(instance), || {}).unwrap();
        assert_eq!(next_status(&watcher).phase, Phase::Running);
        drop(watcher);
        drop(fake);
    }

    #[test]
    fn startup_signal_retries_until_recorder_pipe_appears() {
        let (name, up) = names();
        let watcher = Watcher::start_pipe(name.clone(), up.clone(), || {}).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while watcher.connecting() || watcher.iterations.load(Ordering::SeqCst) < 2 {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        up.set().unwrap();
        thread::sleep(Duration::from_millis(300));
        let fake = Fake::new(&name, running(), false);
        assert_eq!(next_status(&watcher).phase, Phase::Running);
        drop(watcher);
        drop(fake);
    }
    #[test]
    fn error_disconnect_retries_without_a_new_start_signal() {
        let (name, up) = names();
        let fake = Fake::new(&name, running(), false);
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        let first = next_status(&watcher);
        fake.disconnect();
        assert!(matches!(
            watcher.events.recv_timeout(Duration::from_secs(2)).unwrap(),
            Event::Disconnected
        ));
        assert_eq!(next_status(&watcher).session, first.session);
        drop(watcher);
        drop(fake);
    }
    #[test]
    fn exhausted_recovery_reports_unknown_active_recording() {
        let (name, up) = names();
        let fake = Fake::new(&name, running(), false);
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        next_status(&watcher);
        fake.disconnect();
        drop(fake);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut notified = false;
        while Instant::now() < deadline {
            if matches!(
                watcher.events.recv_timeout(Duration::from_millis(100)),
                Ok(Event::ContactLost { stop_undelivered: false })
            ) {
                notified = true;
                break;
            }
        }
        assert!(notified, "lost active recording was not reported");
    }

    #[test]
    fn deferred_stop_wakes_an_exhausted_watcher_without_a_startup_signal() {
        use crate::recording::RecordingView;
        use mdcap_model::ids::CaptureId;
        let (name, up) = names();
        let mut active = running();
        let id = CaptureId::new(9, 2);
        active.capture_id = Some(id);
        let fake = Fake::new(&name, active.clone(), false);
        let watcher = Watcher::start_pipe(name.clone(), up, || {}).unwrap();
        let mut view = RecordingView::default();
        view.begin_pick();
        view.picker_sent(1);
        view.picker_handed_off(1, id);
        view.update(next_status(&watcher), 0);
        drop(fake);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if matches!(
                watcher
                    .events
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap(),
                Event::ContactLost {
                    stop_undelivered: false
                }
            ) {
                break;
            }
        }
        view.contact_lost();
        let restored = Fake::new(&name, active.clone(), false);
        assert!(view.defer_stop(100));
        assert_eq!(view.take_deferred_stop(), None);
        assert!(watcher.reattach());
        view.update(next_status(&watcher), 101);
        let (session, selection, phase) = view.take_deferred_stop().unwrap();
        assert_eq!(session, active.session);
        assert!(watcher.stop(Stop { session, selection }, StopSource::Key, phase));
        assert_eq!(next_status(&watcher).phase, Phase::Stopping);
        assert_eq!(restored.stops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn queued_stale_menu_stop_cannot_replace_key_stop_even_during_reattachment() {
        for reconnect in [false, true] {
            let (name, up) = names();
            let mut active = running();
            let displayed = Stop {
                session: active.session,
                selection: active.selection.unwrap(),
            };
            active.selection.as_mut().unwrap().generation += 1;
            active.sequence += 1;
            let watcher;
            let fake;
            if reconnect {
                watcher = Watcher::start_pipe(name.clone(), up, || {}).unwrap();
                let deadline = Instant::now() + Duration::from_secs(3);
                while watcher.connecting() || watcher.iterations.load(Ordering::SeqCst) < 2 {
                    assert!(Instant::now() < deadline);
                    thread::yield_now();
                }
                fake = Fake::new(&name, active.clone(), false);
            } else {
                fake = Fake::new(&name, active.clone(), false);
                watcher = Watcher::start_pipe(name, up, || {}).unwrap();
                assert_eq!(next_status(&watcher), active);
            }
            for source in [StopSource::Key, StopSource::Menu] {
                watcher
                    .tx
                    .send(WakeRequest::Stop(StopRequest {
                        take: displayed,
                        source,
                        observed: Phase::Armed,
                    }))
                    .unwrap();
            }
            watcher.command.set().unwrap();
            if reconnect {
                assert_eq!(next_status(&watcher), active);
            }
            assert_eq!(next_status(&watcher).phase, Phase::Stopping);
            assert_eq!(
                *fake.mutations.lock().unwrap(),
                vec![Command::SetDesired {
                    selection: active.selection.unwrap(),
                    desired: DesiredState::Stopped,
                }]
            );
        }
    }
    #[test]
    fn repeated_handshake_failures_stop_retrying_and_return_to_idle() {
        let (name, up) = names();
        let mut server = PipeServer::bind(&name).unwrap();
        let stop = server.stop_handle();
        let attempts = Arc::new(AtomicUsize::new(0));
        let count = attempts.clone();
        let accept = thread::spawn(move || {
            while let Ok(conn) = server.accept() {
                count.fetch_add(1, Ordering::SeqCst);
                conn.shutdown();
            }
        });
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        thread::sleep(Duration::from_millis(2800));
        let observed = attempts.load(Ordering::SeqCst);
        assert!((2..=4).contains(&observed), "attempts: {observed}");
        assert!(!watcher.connecting());
        let iterations = watcher.iterations.load(Ordering::SeqCst);
        thread::sleep(Duration::from_millis(900));
        assert_eq!(attempts.load(Ordering::SeqCst), observed);
        assert_eq!(watcher.iterations.load(Ordering::SeqCst), iterations);
        drop(watcher);
        stop.stop().unwrap();
        accept.join().unwrap();
    }

    #[test]
    fn repeated_answer_then_disconnect_exhausts_retries() {
        let (name, up) = names();
        let mut server = PipeServer::bind(&name).unwrap();
        let stop = server.stop_handle();
        let attempts = Arc::new(AtomicUsize::new(0));
        let count = attempts.clone();
        let accept = thread::spawn(move || {
            while let Ok(conn) = server.accept() {
                count.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 1024];
                if let Ok(n) = conn.read_timeout(&mut buf, 500)
                    && let Ok(line) = std::str::from_utf8(&buf[..n])
                    && let Ok(req) = recording::decode_request(line)
                {
                    let reply = FromRecorder::Reply(Reply {
                        request: req.id,
                        result: Ok(()),
                        status: running(),
                    })
                    .encode()
                    .unwrap();
                    let _ = conn.write_all_timeout(reply.as_bytes(), 200);
                }
                conn.shutdown();
            }
        });
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        thread::sleep(Duration::from_millis(2800));
        let observed = attempts.load(Ordering::SeqCst);
        assert!((2..=4).contains(&observed), "attempts: {observed}");
        let iterations = watcher.iterations.load(Ordering::SeqCst);
        thread::sleep(Duration::from_millis(900));
        assert_eq!(attempts.load(Ordering::SeqCst), observed);
        assert_eq!(watcher.iterations.load(Ordering::SeqCst), iterations);
        drop(watcher);
        stop.stop().unwrap();
        accept.join().unwrap();
    }

    #[test]
    fn failed_watch_write_clears_connecting() {
        let connecting = AtomicBool::new(true);
        assert!(send_watch(&connecting, || Err(io::ErrorKind::BrokenPipe.into())).is_err());
        assert!(!connecting.load(Ordering::Acquire));
    }
    #[test]
    fn failed_stop_request_emits_user_notice_event() {
        let (name, up) = names();
        let fake = Fake::new(&name, running(), false);
        fake.reject_stop.store(true, Ordering::SeqCst);
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        let s = next_status(&watcher);
        watcher.stop(
            Stop {
                session: s.session,
                selection: s.selection.unwrap(),
            },
            StopSource::Key,
            s.phase,
        );
        assert!(matches!(
            watcher.events.recv_timeout(Duration::from_secs(2)).unwrap(),
            Event::StopFailed(_)
        ));
        drop(watcher);
        drop(fake);
    }
    #[test]
    fn idle_server_eof_is_a_normal_exit_without_retries() {
        let (name, up) = names();
        let idle = Recorder::new(SessionToken(71)).status().clone();
        let fake = Fake::new(&name, idle, false);
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        assert_eq!(next_status(&watcher).phase, Phase::Idle);
        fake.disconnect();
        assert!(matches!(
            watcher.events.recv_timeout(Duration::from_secs(2)).unwrap(),
            Event::Disconnected
        ));
        let count = fake.requests.load(Ordering::SeqCst);
        thread::sleep(Duration::from_millis(800));
        assert_eq!(fake.requests.load(Ordering::SeqCst), count);
        drop(watcher);
        drop(fake);
    }
    #[test]
    fn rejection_after_finish_or_stop_does_not_show_stop_failure() {
        for (phase, desired) in [
            (Phase::Finished, None),
            (Phase::Running, Some(DesiredState::Stopped)),
        ] {
            let (name, up) = names();
            let fake = Fake::new(&name, running(), false);
            fake.reject_stop.store(true, Ordering::SeqCst);
            let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
            let observed = next_status(&watcher);
            {
                let mut s = fake.status.lock().unwrap();
                s.phase = phase;
                s.desired = desired;
                s.sequence += 1;
            }
            watcher.stop(
                Stop {
                    session: observed.session,
                    selection: observed.selection.unwrap(),
                },
                StopSource::Key,
                observed.phase,
            );
            match watcher.events.recv_timeout(Duration::from_secs(2)).unwrap() {
                Event::Status(s) => assert_eq!(s.phase, phase),
                other => panic!("unexpected notice before status: {other:?}"),
            }
            assert!(
                watcher
                    .events
                    .recv_timeout(Duration::from_millis(150))
                    .is_err()
            );
            drop(watcher);
            drop(fake);
        }
    }
    #[test]
    fn lost_stop_ack_retries_without_a_premature_notice() {
        let (name, up) = names();
        let fake = Fake::new(&name, running(), false);
        fake.drop_stops.store(1, Ordering::SeqCst);
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        let observed = next_status(&watcher);
        watcher.stop(
            Stop {
                session: observed.session,
                selection: observed.selection.unwrap(),
            },
            StopSource::Key,
            observed.phase,
        );
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            match watcher
                .events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
            {
                Event::StopFailed(_) => panic!("notice before retry completed"),
                Event::Status(s) if s.phase == Phase::Stopping => break,
                _ => {}
            }
        }
        assert_eq!(fake.stops.load(Ordering::SeqCst), 2);
        assert!(
            watcher
                .events
                .recv_timeout(Duration::from_millis(150))
                .is_err()
        );
        drop(watcher);
        drop(fake);
    }
    #[test]
    fn lost_ack_followed_by_stopped_snapshot_does_not_retry_or_warn() {
        let (name, up) = names();
        let fake = Fake::new(&name, running(), false);
        fake.drop_stops.store(1, Ordering::SeqCst);
        fake.accept_before_drop.store(true, Ordering::SeqCst);
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        let observed = next_status(&watcher);
        watcher.stop(
            Stop {
                session: observed.session,
                selection: observed.selection.unwrap(),
            },
            StopSource::Key,
            observed.phase,
        );
        assert_eq!(next_status(&watcher).phase, Phase::Stopping);
        assert_eq!(fake.stops.load(Ordering::SeqCst), 1);
        assert!(
            watcher
                .events
                .recv_timeout(Duration::from_millis(150))
                .is_err()
        );
        drop(watcher);
        drop(fake);
    }
    #[test]
    fn lost_stop_ack_notifies_once_after_retry_exhaustion() {
        let (name, up) = names();
        let fake = Fake::new(&name, running(), false);
        fake.drop_stops.store(20, Ordering::SeqCst);
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        let observed = next_status(&watcher);
        let started = Instant::now();
        watcher.stop(
            Stop {
                session: observed.session,
                selection: observed.selection.unwrap(),
            },
            StopSource::Key,
            observed.phase,
        );
        let deadline = started + Duration::from_secs(6);
        loop {
            if let Event::ContactLost { stop_undelivered: true } = watcher
                .events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
            {
                break;
            }
        }
        assert!(started.elapsed() >= Duration::from_millis(1500));
        assert_eq!(fake.stops.load(Ordering::SeqCst), 4);
        assert!(
            watcher
                .events
                .recv_timeout(Duration::from_millis(200))
                .is_err()
        );
        drop(watcher);
        drop(fake);
    }

    #[test]
    fn watch_connection_receives_terminal_stop_then_server_closes() {
        let (name, up) = names();
        let fake = Fake::new(&name, running(), false);
        fake.finish_on_stop.store(true, Ordering::SeqCst);
        fake.close_on_stop.store(true, Ordering::SeqCst);
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        let s = next_status(&watcher);
        watcher.stop(
            Stop {
                session: s.session,
                selection: s.selection.unwrap(),
            },
            StopSource::Key,
            s.phase,
        );
        assert_eq!(next_status(&watcher).phase, Phase::Finished);
        assert!(matches!(
            watcher.events.recv_timeout(Duration::from_secs(2)).unwrap(),
            Event::Disconnected
        ));
        let count = fake.requests.load(Ordering::SeqCst);
        thread::sleep(Duration::from_millis(800));
        assert_eq!(count, fake.requests.load(Ordering::SeqCst));
        drop(watcher);
        drop(fake);
    }
    #[test]
    fn legacy_terminal_disconnects_without_retries() {
        let (name, up) = names();
        let mut s = running();
        s.phase = Phase::Finished;
        let fake = Fake::new(&name, s, true);
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        assert_eq!(next_status(&watcher).phase, Phase::Finished);
        assert!(matches!(
            watcher.events.recv_timeout(Duration::from_secs(2)).unwrap(),
            Event::Disconnected
        ));
        let count = fake.requests.load(Ordering::SeqCst);
        thread::sleep(Duration::from_millis(800));
        assert_eq!(count, fake.requests.load(Ordering::SeqCst));
        drop(watcher);
        drop(fake);
    }

    #[test]
    fn start_signal_during_connection_is_preserved_until_disconnect() {
        let (name, up) = names();
        let fake = Fake::new(&name, running(), false);
        let watcher = Watcher::start_pipe(name, up.clone(), || {}).unwrap();
        let first = next_status(&watcher);
        up.set().unwrap();
        fake.disconnect();
        assert!(matches!(
            watcher.events.recv_timeout(Duration::from_secs(2)).unwrap(),
            Event::Disconnected
        ));
        let second = next_status(&watcher);
        assert_eq!(first.session, second.session);
        drop(watcher);
        drop(fake);
    }

    #[test]
    fn old_recorder_idle_is_disconnected_until_next_start_signal() {
        let (name, up) = names();
        let fake = Fake::new(
            &name,
            Recorder::new(SessionToken(71)).status().clone(),
            true,
        );
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        assert_eq!(next_status(&watcher).phase, Phase::Idle);
        assert!(matches!(
            watcher.events.recv_timeout(Duration::from_secs(2)).unwrap(),
            Event::Disconnected
        ));
        let count = fake.requests.load(Ordering::SeqCst);
        thread::sleep(Duration::from_millis(300));
        assert_eq!(count, fake.requests.load(Ordering::SeqCst));
        drop(watcher);
        drop(fake);
    }
}
