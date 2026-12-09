//! Background recorder watcher. The resident never performs pipe I/O.
use std::io;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mdcap_capture::{connect_recorder, recorder_names};
use mdcap_proto::recording::{
    self, Command, DesiredState, FromRecorder, MAX_FRAME_BYTES, Phase, Request, RequestId,
    Selection, SessionToken, Status,
};

#[derive(Debug)]
pub enum Event {
    Status(Status),
    Disconnected,
    Error(String),
}
#[derive(Clone, Copy, Debug)]
pub struct Stop {
    pub session: SessionToken,
    pub selection: Selection,
}

pub struct Watcher {
    tx: Sender<Stop>,
    pub events: Receiver<Event>,
}

impl Watcher {
    pub fn start(instance: Option<String>, wake: impl Fn() + Send + 'static) -> io::Result<Self> {
        let (_, name) = recorder_names(instance.as_deref())?;
        Self::start_pipe(name, wake)
    }
    pub fn start_pipe(name: String, wake: impl Fn() + Send + 'static) -> io::Result<Self> {
        let (tx, commands) = mpsc::channel();
        let (events, rx) = mpsc::channel();
        thread::Builder::new()
            .name("recorder-watcher".into())
            .spawn(move || run(&name, commands, events, wake))?;
        Ok(Self { tx, events: rx })
    }
    pub fn stop(&self, stop: Stop) {
        let _ = self.tx.send(stop);
    }
}

fn send(conn: &mdcap_capture::PipeConn, request: Request) -> io::Result<()> {
    let frame = recording::encode_request(&request).map_err(io::Error::other)?;
    conn.write_all_timeout(frame.as_bytes(), 250)
}

fn run(name: &str, commands: Receiver<Stop>, events: Sender<Event>, wake: impl Fn()) {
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
    let mut pending: Option<Stop> = None;
    let mut denied_reported = false;
    loop {
        match commands.try_recv() {
            Ok(stop) => pending = Some(stop),
            Err(TryRecvError::Disconnected) => return,
            Err(TryRecvError::Empty) => {}
        }
        let conn = match connect_recorder(name, 200) {
            Ok(conn) => {
                denied_reported = false;
                conn
            }
            Err(error) => {
                if error.kind() == io::ErrorKind::PermissionDenied && !denied_reported {
                    let _ = events.send(Event::Error(
                        "Cannot attach to the recorder: access denied.".into(),
                    ));
                    wake();
                    denied_reported = true;
                }
                match commands.recv_timeout(Duration::from_millis(800)) {
                    Ok(stop) => pending = Some(stop),
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
                continue;
            }
        };
        let mut latest: Option<Status> = None;
        let mut sent_stop = false;
        let mut stop_id = None;
        let mut bytes = Vec::new();
        let mut next_snapshot = Instant::now();
        let mut first_snapshot = true;
        let mut last_response = Instant::now();
        'connected: loop {
            loop {
                match commands.try_recv() {
                    Ok(stop) => {
                        pending = Some(stop);
                        sent_stop = false;
                    }
                    Err(TryRecvError::Disconnected) => {
                        conn.shutdown();
                        return;
                    }
                    Err(TryRecvError::Empty) => break,
                }
            }
            if Instant::now() >= next_snapshot {
                id.sequence += 1;
                if send(
                    &conn,
                    Request {
                        session: None,
                        id,
                        command: if first_snapshot {
                            Command::Watch
                        } else {
                            Command::Snapshot
                        },
                    },
                )
                .is_err()
                {
                    break;
                }
                first_snapshot = false;
                next_snapshot = Instant::now() + Duration::from_secs(1);
            }
            if let (Some(stop), Some(status)) = (pending, &latest) {
                if status.session != stop.session
                    || status.selection != Some(stop.selection)
                    || !matches!(
                        status.phase,
                        Phase::Starting | Phase::Running | Phase::Paused
                    )
                    || status.desired == Some(DesiredState::Stopped)
                {
                    pending = None;
                } else if !sent_stop {
                    id.sequence += 1;
                    if send(
                        &conn,
                        Request {
                            session: Some(stop.session),
                            id,
                            command: Command::SetDesired {
                                selection: stop.selection,
                                desired: DesiredState::Stopped,
                            },
                        },
                    )
                    .is_err()
                    {
                        break;
                    }
                    sent_stop = true;
                    stop_id = Some(id);
                }
            }
            let mut buf = [0u8; 2048];
            match conn.read_timeout(&mut buf, 100) {
                Ok(0) => break,
                Ok(n) => {
                    bytes.extend_from_slice(&buf[..n]);
                    while let Some(end) = bytes.iter().position(|b| *b == b'\n') {
                        let frame: Vec<_> = bytes.drain(..=end).collect();
                        let Ok(line) = std::str::from_utf8(&frame) else {
                            break;
                        };
                        let status = match FromRecorder::decode(line) {
                            Ok(FromRecorder::Status(status)) => Some(status),
                            Ok(FromRecorder::Reply(reply)) => {
                                if Some(reply.request) == stop_id {
                                    pending = None;
                                    if let Err(error) = reply.result
                                        && matches!(
                                            reply.status.phase,
                                            Phase::Starting | Phase::Running | Phase::Paused
                                        )
                                    {
                                        let _ = events.send(Event::Error(format!(
                                            "Could not stop recording: {error:?}"
                                        )));
                                        wake();
                                    }
                                    stop_id = None;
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
                            last_response = Instant::now();
                            if latest.as_ref().is_none_or(|old| {
                                old.session != status.session || status.sequence >= old.sequence
                            }) {
                                latest = Some(status.clone());
                                if events.send(Event::Status(status)).is_err() {
                                    conn.shutdown();
                                    return;
                                }
                                wake();
                                // Terminal recorders exit only after watchers disconnect.
                                if matches!(
                                    latest.as_ref().unwrap().phase,
                                    Phase::Finished
                                        | Phase::Cancelled
                                        | Phase::Discarded
                                        | Phase::Failed
                                ) {
                                    break 'connected;
                                }
                            }
                        }
                    }
                    if bytes.len() > MAX_FRAME_BYTES {
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::TimedOut => {}
                Err(_) => break,
            }
            if last_response.elapsed() > Duration::from_secs(3) {
                break;
            }
        }
        conn.shutdown();
        if latest.is_some() && events.send(Event::Disconnected).is_ok() {
            wake();
        }
        // Avoid a hot reconnect loop while a recorder is exiting or a peer is unresponsive.
        match commands.recv_timeout(Duration::from_millis(800)) {
            Ok(stop) => pending = Some(stop),
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::RecordingView;
    use mdcap_capture::{PipeServer, PipeStop};
    use mdcap_model::recording::Recorder;
    use mdcap_proto::recording::{AttemptId, ControlError, Reason, Reply};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    };

    struct Fake {
        name: String,
        status: Arc<Mutex<Status>>,
        stops: Arc<AtomicU32>,
        finish_on_stop: Arc<AtomicBool>,
        force_close: Arc<AtomicBool>,
        connections: Arc<AtomicU32>,
        stop: PipeStop,
        thread: Option<thread::JoinHandle<()>>,
    }
    impl Fake {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let instance = format!(
                "r19a-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let name = recorder_names(Some(&instance)).unwrap().1;
            let mut server = PipeServer::bind(&name).unwrap();
            let stop = server.stop_handle();
            let mut status = Recorder::new(SessionToken(71)).status().clone();
            status.phase = Phase::Running;
            status.selection = Some(Selection {
                attempt: AttemptId(17),
                generation: 1,
            });
            let status = Arc::new(Mutex::new(status));
            let stops = Arc::new(AtomicU32::new(0));
            let st = status.clone();
            let count = stops.clone();
            let finish_on_stop = Arc::new(AtomicBool::new(false));
            let finish = finish_on_stop.clone();
            let force_close = Arc::new(AtomicBool::new(false));
            let close = force_close.clone();
            let connections = Arc::new(AtomicU32::new(0));
            let connection_count = connections.clone();
            let thread = thread::spawn(move || {
                while let Ok(conn) = server.accept() {
                    connection_count.fetch_add(1, Ordering::SeqCst);
                    let mut bytes = Vec::new();
                    loop {
                        if close.swap(false, Ordering::SeqCst) {
                            conn.shutdown();
                            break;
                        }
                        let mut buf = [0u8; 1024];
                        match conn.read_timeout(&mut buf, 100) {
                            Ok(0) => break,
                            Ok(n) => bytes.extend_from_slice(&buf[..n]),
                            Err(e) if e.kind() == io::ErrorKind::TimedOut => continue,
                            Err(_) => break,
                        }
                        while let Some(end) = bytes.iter().position(|b| *b == b'\n') {
                            let frame: Vec<_> = bytes.drain(..=end).collect();
                            let req =
                                recording::decode_request(std::str::from_utf8(&frame).unwrap())
                                    .unwrap();
                            let mut s = st.lock().unwrap();
                            let result =
                                if let Command::SetDesired { selection, desired } = &req.command {
                                    count.fetch_add(1, Ordering::SeqCst);
                                    if finish.load(Ordering::SeqCst) {
                                        s.phase = Phase::Finished;
                                        s.sequence += 1;
                                    }
                                    if req.session != Some(s.session)
                                        || Some(*selection) != s.selection
                                        || *desired != DesiredState::Stopped
                                    {
                                        Err(ControlError::StaleSelection)
                                    } else if s.phase == Phase::Running {
                                        s.phase = Phase::Stopping;
                                        s.desired = Some(DesiredState::Stopped);
                                        s.sequence += 1;
                                        Ok(())
                                    } else {
                                        Err(ControlError::IllegalTransition)
                                    }
                                } else {
                                    Ok(())
                                };
                            let reply = FromRecorder::Reply(Reply {
                                request: req.id,
                                result,
                                status: s.clone(),
                            })
                            .encode()
                            .unwrap();
                            drop(s);
                            if conn.write_all_timeout(reply.as_bytes(), 250).is_err() {
                                break;
                            }
                        }
                    }
                }
            });
            Self {
                name,
                status,
                stops,
                finish_on_stop,
                force_close,
                connections,
                stop,
                thread: Some(thread),
            }
        }
        fn watcher(&self) -> Watcher {
            Watcher::start_pipe(self.name.clone(), || {}).unwrap()
        }
    }
    impl Drop for Fake {
        fn drop(&mut self) {
            self.stop.stop().unwrap();
            self.thread.take().unwrap().join().unwrap();
        }
    }
    fn next_status(watcher: &Watcher, predicate: impl Fn(&Status) -> bool) -> Status {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let event = watcher
                .events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("watcher status timeout");
            if let Event::Status(s) = event
                && predicate(&s)
            {
                return s;
            }
        }
    }
    #[test]
    fn restarted_watcher_reattaches_to_the_same_recorder() {
        let fake = Fake::new();
        let first = fake.watcher();
        let one = next_status(&first, |s| s.phase == Phase::Running);
        drop(first);
        let second = fake.watcher();
        let two = next_status(&second, |s| s.phase == Phase::Running);
        assert_eq!(one.session, two.session);
        assert_eq!(one.selection, two.selection);
        drop(second);
    }
    #[test]
    fn watcher_reconnects_after_a_broken_pipe() {
        let fake = Fake::new();
        let watcher = fake.watcher();
        let before = next_status(&watcher, |s| s.phase == Phase::Running);
        fake.force_close.store(true, Ordering::SeqCst);
        loop {
            if let Event::Disconnected =
                watcher.events.recv_timeout(Duration::from_secs(5)).unwrap()
            {
                break;
            }
        }
        let after = next_status(&watcher, |s| s.phase == Phase::Running);
        assert_eq!(before.session, after.session);
        assert!(fake.connections.load(Ordering::SeqCst) >= 2);
        drop(watcher);
    }

    #[test]
    fn watcher_disconnects_after_receiving_a_terminal_status() {
        let fake = Fake::new();
        let watcher = fake.watcher();
        next_status(&watcher, |s| s.phase == Phase::Running);
        {
            let mut status = fake.status.lock().unwrap();
            status.phase = Phase::Finished;
            status.sequence += 1;
        }
        next_status(&watcher, |s| s.phase == Phase::Finished);
        assert!(matches!(
            watcher.events.recv_timeout(Duration::from_secs(2)).unwrap(),
            Event::Disconnected
        ));
        drop(watcher);
    }

    #[test]
    fn stop_hotkey_sends_stopped_to_the_observed_session() {
        let fake = Fake::new();
        let watcher = fake.watcher();
        let observed = next_status(&watcher, |s| s.phase == Phase::Running);
        watcher.stop(Stop {
            session: observed.session,
            selection: observed.selection.unwrap(),
        });
        let stopped = next_status(&watcher, |s| s.phase == Phase::Stopping);
        assert_eq!(stopped.desired, Some(DesiredState::Stopped));
        assert_eq!(fake.stops.load(Ordering::SeqCst), 1);
        drop(watcher);
    }
    #[test]
    fn stop_hotkey_racing_a_finish_is_harmless() {
        let fake = Fake::new();
        let watcher = fake.watcher();
        let observed = next_status(&watcher, |s| s.phase == Phase::Running);
        fake.finish_on_stop.store(true, Ordering::SeqCst);
        watcher.stop(Stop {
            session: observed.session,
            selection: observed.selection.unwrap(),
        });
        let final_status = next_status(&watcher, |s| s.phase == Phase::Finished);
        assert_eq!(final_status.phase, Phase::Finished);
        assert_eq!(fake.stops.load(Ordering::SeqCst), 1);
        drop(watcher);
    }
    #[test]
    fn fake_low_disk_snapshot_notifies_once_and_time_is_throttled() {
        let fake = Fake::new();
        let watcher = fake.watcher();
        let mut view = RecordingView::default();
        let running = next_status(&watcher, |s| s.phase == Phase::Running);
        view.update(running.clone(), 0);
        assert!(view.refresh_tip(0));
        let mut advanced = running;
        advanced.sequence += 1;
        advanced.elapsed_100ns = 20_000_000;
        view.update(advanced, 999);
        assert!(!view.refresh_tip(999));
        assert_eq!(view.tip(), Some("mdcap: recording 00:00:00"));
        assert!(view.refresh_tip(1000));
        assert_eq!(view.tip(), Some("mdcap: recording 00:00:02"));
        {
            let mut s = fake.status.lock().unwrap();
            s.sequence += 1;
            s.reason = Some(Reason::DiskLow { free_bytes: 900 });
            s.phase = Phase::Stopping;
        }
        let low = next_status(&watcher, |s| {
            matches!(s.reason, Some(Reason::DiskLow { .. }))
        });
        assert!(view.update(low.clone(), 1000).is_some());
        assert!(view.update(low, 1001).is_none());
        drop(watcher);
    }
}
