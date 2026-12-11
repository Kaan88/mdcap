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
    self, Command, DesiredState, FromRecorder, MAX_FRAME_BYTES, Phase, ProcessIdentity, Request,
    RequestId, Selection, SessionToken, Status,
};
use mdcap_recorder_ipc::{
    Signal, connect_recorder, process_identity_of, recorder_names, recorder_signal_name,
    wait_signals, wait_signals_timeout,
};

use crate::take::{Delivery, StopOrder};

#[cfg(not(test))]
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(test)]
const REQUEST_TIMEOUT: Duration = Duration::from_millis(300);

/// How long a Stop may wait on a live connection for a snapshot that can decide it. Time
/// spent reconnecting does not count: that is bounded by the retry budget.
const UNDECIDED_LIMIT: Duration = Duration::from_millis(REQUEST_TIMEOUT.as_millis() as u64 * 3);

#[derive(Debug)]
pub enum Event {
    /// A snapshot, and the recorder process it was read from.
    Status(Box<Status>, Option<ProcessIdentity>),
    Disconnected,
    Error(String),
    /// The watcher connected to this recorder process. It may not answer.
    Attached(ProcessIdentity),
    /// A Stop could not be delivered. Every [`StopOrder`] ends in a delivery, a snapshot that
    /// makes it obsolete, or this. `answered` is whether the recorder was answering at the
    /// time: a recorder that refused is not a recorder that hangs.
    StopFailed {
        detail: String,
        answered: bool,
    },
    ToggleFailed(String),
    /// Reconnecting to a recorder that was recording gave up.
    ContactLost {
        stop_undelivered: bool,
    },
    /// The watcher is at rest again after trying to reach the recorder. Sent after every
    /// attachment episode, so nothing waits on an attempt that quietly failed.
    Settled,
    /// The recorder speaks another build's protocol.
    VersionMismatch,
}

/// The take a pause or resume is aimed at.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Stop {
    pub session: SessionToken,
    pub selection: Selection,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PendingStop {
    order: StopOrder,
    /// Set while the latest snapshot cannot decide the order.
    undecided_until: Option<Instant>,
}

enum WakeRequest {
    Stop(StopOrder),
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
    /// Hand over a Stop. The worker keeps it across reconnects until a snapshot decides it,
    /// and answers with [`Event::StopFailed`] or [`Event::ContactLost`] if none can.
    pub fn stop(&self, order: StopOrder) -> bool {
        self.request(WakeRequest::Stop(order))
    }
    /// Ask for one bounded rediscovery. A connected watcher repeats its latest snapshot; any
    /// other outcome ends in [`Event::Settled`].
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
    matches!(
        phase,
        Phase::Starting | Phase::Running | Phase::Paused | Phase::Stopping | Phase::Finalizing
    )
}
fn exhausted_event(uncertain: bool, pending: bool) -> Option<Event> {
    if uncertain {
        Some(Event::ContactLost {
            stop_undelivered: pending,
        })
    } else {
        pending.then(|| Event::StopFailed {
            detail: "Stop was not acknowledged after reconnecting".into(),
            answered: false,
        })
    }
}

fn queue_stop(pending: &mut VecDeque<PendingStop>, order: StopOrder) {
    if !pending.iter().any(|stop| stop.order == order) {
        pending.push_back(PendingStop {
            order,
            undecided_until: None,
        });
    }
}

fn may_retry_disconnect(status: Option<&Status>) -> bool {
    status.is_none_or(|s| s.phase != Phase::Idle && !terminal(s.phase))
}

fn stop_matches(status: &Status, stop: Stop) -> bool {
    status.session == stop.session && status.selection == Some(stop.selection)
}

/// The recorder command for a decided delivery; `None` for the two that send nothing.
fn stop_command(delivery: Delivery) -> Option<Command> {
    match delivery {
        Delivery::Cancel(attempt) => Some(Command::Cancel { attempt }),
        Delivery::StopSelection(selection) => Some(Command::StopSelection { selection }),
        Delivery::Stop(selection) => Some(Command::SetDesired {
            selection,
            desired: DesiredState::Stopped,
        }),
        Delivery::Wait | Delivery::Obsolete => None,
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
    let emit = |event: Event| {
        let _ = events.send(event);
        wake();
    };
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
    let mut pending: VecDeque<PendingStop> = VecDeque::new();
    let mut retries = 0u8;
    let mut retrying = false;
    let mut uncertain = false;
    // An attachment was tried, or asked for, and its outcome has not been reported yet.
    let mut unsettled = false;
    loop {
        iterations.fetch_add(1, Ordering::Relaxed);
        if !alive.load(Ordering::Acquire) {
            return;
        }
        if !attempt {
            connecting.store(false, Ordering::Release);
            if retries == 0 {
                if retrying {
                    if let Some(event) = exhausted_event(uncertain, !pending.is_empty()) {
                        emit(event);
                    }
                    pending.clear();
                    uncertain = false;
                    retrying = false;
                }
                if std::mem::take(&mut unsettled) {
                    emit(Event::Settled);
                }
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
                            WakeRequest::Stop(order) => queue_stop(&mut pending, order),
                            WakeRequest::Reattach => reattach = true,
                        }
                    }
                    if reattach {
                        unsettled = true;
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
        unsettled = true;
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
                    emit(Event::Error(
                        "Cannot attach to the recorder: access denied.".into(),
                    ));
                }
                continue;
            }
        };
        // The recorder process behind this connection, so the tray can tell its exit from a
        // lost pipe and an old recorder's snapshot from a new one's.
        let process = conn
            .server_process_id()
            .and_then(process_identity_of)
            .ok()
            .map(|(pid, created_at)| ProcessIdentity { pid, created_at });
        if let Some(process) = process {
            emit(Event::Attached(process));
        }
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
        let mut in_flight: Option<(RequestId, PendingStop, bool)> = None;
        let mut toggle_flight: Option<(RequestId, Stop, DesiredState, Instant)> = None;
        let mut bytes = Vec::new();
        let mut mismatch = false;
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
                    Ok(WakeRequest::Stop(order)) => {
                        if !in_flight.is_some_and(|(_, current, _)| current.order == order) {
                            queue_stop(&mut pending, order);
                        }
                    }
                    // Already attached: the answer is the snapshot held.
                    Ok(WakeRequest::Reattach) => {
                        if let Some(status) = &latest {
                            emit(Event::Status(Box::new(status.clone()), process));
                        }
                    }
                    Err(TryRecvError::Disconnected) => {
                        conn.shutdown();
                        return;
                    }
                    Err(TryRecvError::Empty) => break,
                }
            }
            while let Ok((take, desired)) = toggles.try_recv() {
                if let Some(status) = &latest {
                    let allowed = matches!(
                        (status.phase, &desired),
                        (Phase::Running, DesiredState::Paused)
                            | (Phase::Paused, DesiredState::Running)
                    );
                    if stop_matches(status, take)
                        && allowed
                        && status.desired != Some(DesiredState::Stopped)
                        && status.discard_confirmation.is_none()
                        && pending.is_empty()
                        && in_flight.is_none()
                        && toggle_flight.is_none()
                    {
                        id.sequence += 1;
                        if send(
                            &conn,
                            Request {
                                session: Some(take.session),
                                id,
                                command: Command::SetDesired {
                                    selection: take.selection,
                                    desired: desired.clone(),
                                },
                            },
                        )
                        .is_err()
                        {
                            emit(Event::ToggleFailed(
                                "Recording pause/resume could not be delivered.".into(),
                            ));
                            break 'connected;
                        }
                        toggle_flight = Some((id, take, desired, Instant::now() + REQUEST_TIMEOUT));
                    }
                }
            }
            // Decide every pending order from the latest snapshot: send it, keep it for a
            // newer snapshot, or drop it as obsolete. One command is in flight at a time. An
            // order no snapshot could decide in time is a failure the user hears about.
            if let Some(status) = &latest {
                let now = Instant::now();
                let mut kept = VecDeque::new();
                while let Some(mut stop) = pending.pop_front() {
                    let action = match stop.order.delivery(status, process) {
                        Delivery::Obsolete => continue,
                        Delivery::Wait => {
                            if now >= *stop.undecided_until.get_or_insert(now + UNDECIDED_LIMIT) {
                                emit(Event::StopFailed {
                                    detail: "no recorder snapshot named the take in time".into(),
                                    answered: true,
                                });
                            } else {
                                kept.push_back(stop);
                            }
                            continue;
                        }
                        delivery => stop_command(delivery),
                    };
                    stop.undecided_until = None;
                    let Some(action) = action.filter(|_| in_flight.is_none()) else {
                        kept.push_back(stop);
                        continue;
                    };
                    let was_cancel = matches!(action, Command::Cancel { .. });
                    id.sequence += 1;
                    if send(
                        &conn,
                        Request {
                            session: Some(status.session),
                            id,
                            command: action,
                        },
                    )
                    .is_err()
                    {
                        kept.push_back(stop);
                        kept.extend(pending.drain(..));
                        pending = kept;
                        break 'connected;
                    }
                    in_flight = Some((id, stop, was_cancel));
                    stop_deadline = Some(Instant::now() + REQUEST_TIMEOUT);
                }
                pending = kept;
            }
            let mut buf = [0u8; 2048];
            let deadline = watch_deadline
                .into_iter()
                .chain(stop_deadline)
                .chain(toggle_flight.as_ref().map(|(_, _, _, deadline)| *deadline))
                .min();
            // An undecided order only needs the loop to come round again at its expiry.
            let expiry = pending.iter().filter_map(|stop| stop.undecided_until).min();
            let wake_at = deadline.into_iter().chain(expiry).min();
            let result = if let Some(wake_at) = wake_at {
                let remaining = wake_at.saturating_duration_since(Instant::now());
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
                                if toggle_flight
                                    .as_ref()
                                    .is_some_and(|(request, _, _, _)| *request == reply.request)
                                {
                                    if let Err(error) = &reply.result {
                                        emit(Event::ToggleFailed(format!(
                                            "Recording pause/resume failed: {error:?}"
                                        )));
                                    }
                                    toggle_flight = None;
                                }
                                if reply.request == watch_id {
                                    watch_deadline = None;
                                    if let Err(error) = &reply.result {
                                        emit(Event::Error(format!(
                                            "The recorder refused to be watched: {error:?}"
                                        )));
                                    }
                                }
                                if let Some((request, stop, was_cancel)) = in_flight
                                    && reply.request == request
                                {
                                    if let Err(error) = reply.result {
                                        match stop.order.delivery(&reply.status, process) {
                                            // Cancel crossed Accept: the take runs, stop it.
                                            Delivery::Stop(_) if was_cancel => {
                                                pending.push_front(stop);
                                            }
                                            Delivery::Wait | Delivery::Obsolete => {}
                                            _ => emit(Event::StopFailed {
                                                detail: format!("{error:?}"),
                                                answered: true,
                                            }),
                                        }
                                    }
                                    in_flight = None;
                                    stop_deadline = None;
                                }
                                Some(reply.status)
                            }
                            Ok(FromRecorder::ProtocolError(error)) => {
                                emit(Event::Error(format!(
                                    "Recorder communication error: {error}"
                                )));
                                None
                            }
                            // The recorder is another build: say so, and do not retry.
                            Err(recording::FrameError::Protocol(
                                mdcap_proto::ProtoError::WrongVersion(_),
                            )) => {
                                mismatch = true;
                                break 'connected;
                            }
                            Err(_) => None,
                        };
                        if let Some(status) = status {
                            if toggle_flight.as_ref().is_some_and(|(_, take, desired, _)| {
                                stop_matches(&status, *take)
                                    && status.desired.as_ref() == Some(desired)
                            }) {
                                toggle_flight = None;
                            }
                            uncertain = false;
                            unsettled = false;
                            if let Some((_, stop, _)) = in_flight
                                && stop.order.delivery(&status, process) == Delivery::Obsolete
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
                                    .send(Event::Status(Box::new(status.clone()), process))
                                    .is_err()
                                {
                                    conn.shutdown();
                                    return;
                                }
                                if alive.load(Ordering::Acquire) {
                                    wake();
                                }
                            }
                        }
                    }
                    if bytes.len() > MAX_FRAME_BYTES {
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == io::ErrorKind::TimedOut => {
                    // Only an unanswered request ends the connection. An undecided order's
                    // expiry just brings the loop round.
                    let now = Instant::now();
                    if deadline.is_some_and(|deadline| now >= deadline) {
                        retry_disconnect = true;
                        break;
                    }
                }
                Err(_) => {
                    retry_disconnect = may_retry_disconnect(latest.as_ref());
                    break;
                }
            }
        }
        conn.shutdown();
        if toggle_flight.is_some() {
            emit(Event::ToggleFailed(
                "Recording pause/resume was not acknowledged.".into(),
            ));
        }
        while toggles.try_recv().is_ok() {}
        connecting.store(false, Ordering::Release);
        if let Some((_, stop, _)) = in_flight
            && !pending.iter().any(|other| other.order == stop.order)
        {
            pending.push_front(stop);
        }
        if mismatch {
            emit(Event::VersionMismatch);
            if !pending.is_empty() {
                emit(Event::StopFailed {
                    detail: "the recorder is another build of mdcap".into(),
                    answered: true,
                });
            }
            pending.clear();
            retries = 0;
            retrying = false;
            uncertain = false;
            if latest.is_some() {
                emit(Event::Disconnected);
            }
            continue;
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
                && latest
                    .as_ref()
                    .is_some_and(|s| uncertain_recording(s.phase))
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

    use crate::take::{StopTarget, TakeKey};

    /// Where a test's Stop comes from: the key follows its attempt, the menu its selection.
    #[derive(Clone, Copy)]
    enum StopSource {
        Menu,
        Key,
    }

    fn order(take: Stop, source: StopSource) -> StopOrder {
        StopOrder {
            target: match source {
                StopSource::Key => StopTarget::Attempt(TakeKey {
                    session: take.session,
                    attempt: take.selection.attempt,
                }),
                StopSource::Menu => StopTarget::Selection(take.session, take.selection),
            },
            floor: 0,
            process: None,
        }
    }

    impl Watcher {
        fn stop_as(&self, take: Stop, source: StopSource, _observed: Phase) -> bool {
            self.stop(order(take, source))
        }
    }

    #[test]
    fn exhausted_recovery_emits_one_appropriate_notice() {
        assert!(!uncertain_recording(Phase::Armed));
        assert!(uncertain_recording(Phase::Running));
        assert!(matches!(
            exhausted_event(true, true),
            Some(Event::ContactLost {
                stop_undelivered: true
            })
        ));
        assert!(matches!(
            exhausted_event(false, true),
            Some(Event::StopFailed { .. })
        ));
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
        fn new(name: &str, initial: Status) -> Self {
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
            if let Event::Status(s, _) =
                watcher.events.recv_timeout(Duration::from_secs(4)).unwrap()
            {
                return *s;
            }
        }
    }
    #[test]
    fn tray_toggle_reports_rejection_and_timeout() {
        for reject in [true, false] {
            let (name, up) = names();
            let fake = Fake::new(&name, running());
            fake.reject_stop.store(reject, Ordering::SeqCst);
            fake.ignore_mutations.store(!reject, Ordering::SeqCst);
            let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
            let status = next_status(&watcher);
            watcher.set_running(
                Stop {
                    session: status.session,
                    selection: status.selection.unwrap(),
                },
                DesiredState::Paused,
            );
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                let event = watcher
                    .events
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap();
                if matches!(event, Event::ToggleFailed(_)) {
                    break;
                }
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
        let fake = Fake::new(&name, running());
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
        let fake = Fake::new(&name, running());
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
        let fake = Fake::new(&name, running());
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
        let fake = Fake::new(&name, armed);
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        let observed = next_status(&watcher);
        watcher.stop_as(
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
        let fake = Fake::new(&name, running());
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
            let fake = Fake::new(&name, initial);
            fake.ignore_mutations.store(true, Ordering::SeqCst);
            let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
            let status = next_status(&watcher);
            watcher.stop_as(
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
        let fake = Fake::new(&name, armed);
        fake.accept_on_cancel.store(true, Ordering::SeqCst);
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        let observed = next_status(&watcher);
        let selection = observed.selection.unwrap();
        watcher.stop_as(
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
                    selection: Selection {
                        generation: selection.generation + 1,
                        ..selection
                    },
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
        let fake = Fake::new(&name, armed);
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        let observed = next_status(&watcher);
        let mut active = observed.clone();
        active.sequence += 1;
        active.phase = Phase::Running;
        active.selection.as_mut().unwrap().generation += 1;
        fake.push(active.clone());
        assert_eq!(next_status(&watcher).selection, active.selection);

        watcher.stop_as(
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
        let fake = Fake::new(&name, running());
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
        let fake = Fake::new(&name, running());
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        let observed = next_status(&watcher);
        fake.finish_on_stop.store(true, Ordering::SeqCst);
        watcher.stop_as(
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
        let fake = Fake::new(&pipe, running());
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
        let fake = Fake::new(&name, running());
        assert_eq!(next_status(&watcher).phase, Phase::Running);
        drop(watcher);
        drop(fake);
    }
    #[test]
    fn error_disconnect_retries_without_a_new_start_signal() {
        let (name, up) = names();
        let fake = Fake::new(&name, running());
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
        let fake = Fake::new(&name, running());
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        next_status(&watcher);
        fake.disconnect();
        drop(fake);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut notified = false;
        while Instant::now() < deadline {
            if matches!(
                watcher.events.recv_timeout(Duration::from_millis(100)),
                Ok(Event::ContactLost {
                    stop_undelivered: false
                })
            ) {
                notified = true;
                break;
            }
        }
        assert!(notified, "lost active recording was not reported");
    }

    /// The tray was restarted during a take: it never owned the picker and knows the take only
    /// from a snapshot. Contact is then lost for good and the pipe comes back with no startup
    /// signal. Record must still stop that take.
    #[test]
    fn a_stop_after_lost_contact_reaches_the_adopted_take_without_a_startup_signal() {
        use crate::recording::{Edge, RecordingView};
        use crate::take::Effect;
        let (name, up) = names();
        let active = running();
        let fake = Fake::new(&name, active.clone());
        let watcher = Watcher::start_pipe(name.clone(), up, || {}).unwrap();
        let mut view = RecordingView::default();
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
        assert!(
            view.take().is_live(),
            "lost contact is not the end of the take"
        );
        let restored = Fake::new(&name, active.clone());
        let edge = Edge {
            standby_busy: false,
            connecting: false,
            recorder_exists: true,
        };
        let shot = crate::standby::Shot {
            mode: mdcap_model::keytable::Mode::Record,
            after: mdcap_model::keytable::After::AsSetting,
            qpc: 0,
        };
        let effects = view.press(shot, edge, 100);
        let [Effect::SendStop(order), Effect::Reattach] = effects.as_slice() else {
            panic!("the press was not a Stop for the adopted take: {effects:?}");
        };
        assert!(watcher.stop(*order));
        assert!(watcher.reattach());
        loop {
            let status = next_status(&watcher);
            view.update(status.clone(), 101);
            if status.phase == Phase::Stopping {
                break;
            }
            assert_eq!(status.phase, Phase::Running);
        }
        assert_eq!(restored.stops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn every_attachment_episode_settles_even_when_nothing_answers() {
        // No recorder at all: the automatic attachment at start must still report its end,
        // or whoever waits on it (a press, an editor) waits on nothing.
        let (name, up) = names();
        let watcher = Watcher::start_pipe(name.clone(), up, || {}).unwrap();
        assert!(matches!(
            watcher.events.recv_timeout(Duration::from_secs(4)).unwrap(),
            Event::Settled
        ));
        assert!(!watcher.connecting());
        // An explicit rediscovery that finds nothing settles too, with the Stop it carried
        // reported as failed.
        let stop = Stop {
            session: SessionToken(1),
            selection: Selection {
                attempt: AttemptId(1),
                generation: 1,
            },
        };
        assert!(watcher.stop(order(stop, StopSource::Key)));
        assert!(watcher.reattach());
        let mut seen = Vec::new();
        while seen.len() < 2 {
            match watcher.events.recv_timeout(Duration::from_secs(6)).unwrap() {
                Event::StopFailed { .. } => seen.push("stop failed"),
                Event::Settled => seen.push("settled"),
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(seen, ["stop failed", "settled"]);
    }

    #[test]
    fn a_reattach_request_on_a_live_connection_repeats_the_snapshot() {
        let (name, up) = names();
        let active = running();
        let _fake = Fake::new(&name, active.clone());
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        assert_eq!(next_status(&watcher), active);
        assert!(watcher.reattach());
        assert_eq!(next_status(&watcher), active);
    }

    #[test]
    fn a_stop_older_than_the_snapshot_waits_for_a_newer_one() {
        // The picker's Arm was acknowledged at sequence 5, but the watcher still holds the
        // idle snapshot from before. The order must wait, not be dropped as obsolete.
        let (name, up) = names();
        let mut idle = running();
        idle.phase = Phase::Idle;
        idle.selection = None;
        idle.sequence = 3;
        let fake = Fake::new(&name, idle.clone());
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        assert_eq!(next_status(&watcher), idle);
        let mut armed = running();
        armed.phase = Phase::Armed;
        armed.sequence = 5;
        let key = TakeKey {
            session: armed.session,
            attempt: armed.selection.unwrap().attempt,
        };
        assert!(watcher.stop(StopOrder {
            target: StopTarget::Attempt(key),
            floor: 5,
            process: None,
        }));
        thread::sleep(Duration::from_millis(150));
        assert!(fake.mutations.lock().unwrap().is_empty());
        fake.push(armed.clone());
        assert_eq!(next_status(&watcher), armed);
        let deadline = Instant::now() + Duration::from_secs(3);
        while fake.mutations.lock().unwrap().is_empty() {
            assert!(Instant::now() < deadline, "the waiting Stop was never sent");
            thread::yield_now();
        }
        assert_eq!(
            *fake.mutations.lock().unwrap(),
            vec![Command::Cancel {
                attempt: key.attempt
            }]
        );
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
                fake = Fake::new(&name, active.clone());
            } else {
                fake = Fake::new(&name, active.clone());
                watcher = Watcher::start_pipe(name, up, || {}).unwrap();
                assert_eq!(next_status(&watcher), active);
            }
            for source in [StopSource::Key, StopSource::Menu] {
                watcher
                    .tx
                    .send(WakeRequest::Stop(order(displayed, source)))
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
        let fake = Fake::new(&name, running());
        fake.reject_stop.store(true, Ordering::SeqCst);
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        let s = next_status(&watcher);
        watcher.stop_as(
            Stop {
                session: s.session,
                selection: s.selection.unwrap(),
            },
            StopSource::Key,
            s.phase,
        );
        assert!(matches!(
            watcher.events.recv_timeout(Duration::from_secs(2)).unwrap(),
            Event::StopFailed { .. }
        ));
        drop(watcher);
        drop(fake);
    }
    #[test]
    fn idle_server_eof_is_a_normal_exit_without_retries() {
        let (name, up) = names();
        let idle = Recorder::new(SessionToken(71)).status().clone();
        let fake = Fake::new(&name, idle);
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
            let fake = Fake::new(&name, running());
            fake.reject_stop.store(true, Ordering::SeqCst);
            let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
            let observed = next_status(&watcher);
            {
                let mut s = fake.status.lock().unwrap();
                s.phase = phase;
                s.desired = desired;
                s.sequence += 1;
            }
            watcher.stop_as(
                Stop {
                    session: observed.session,
                    selection: observed.selection.unwrap(),
                },
                StopSource::Key,
                observed.phase,
            );
            match watcher.events.recv_timeout(Duration::from_secs(2)).unwrap() {
                Event::Status(s, _) => assert_eq!(s.phase, phase),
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
        let fake = Fake::new(&name, running());
        fake.drop_stops.store(1, Ordering::SeqCst);
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        let observed = next_status(&watcher);
        watcher.stop_as(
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
                Event::StopFailed { .. } => panic!("notice before retry completed"),
                Event::Status(s, _) if s.phase == Phase::Stopping => break,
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
        let fake = Fake::new(&name, running());
        fake.drop_stops.store(1, Ordering::SeqCst);
        fake.accept_before_drop.store(true, Ordering::SeqCst);
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        let observed = next_status(&watcher);
        watcher.stop_as(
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
        let fake = Fake::new(&name, running());
        fake.drop_stops.store(20, Ordering::SeqCst);
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        let observed = next_status(&watcher);
        let started = Instant::now();
        watcher.stop_as(
            Stop {
                session: observed.session,
                selection: observed.selection.unwrap(),
            },
            StopSource::Key,
            observed.phase,
        );
        let deadline = started + Duration::from_secs(6);
        loop {
            if let Event::ContactLost {
                stop_undelivered: true,
            } = watcher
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
        let fake = Fake::new(&name, running());
        fake.finish_on_stop.store(true, Ordering::SeqCst);
        fake.close_on_stop.store(true, Ordering::SeqCst);
        let watcher = Watcher::start_pipe(name, up, || {}).unwrap();
        let s = next_status(&watcher);
        watcher.stop_as(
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
    fn start_signal_during_connection_is_preserved_until_disconnect() {
        let (name, up) = names();
        let fake = Fake::new(&name, running());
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
}
