//! One application's sound through Windows process loopback.
//!
//! The supervisor owns everything native. Its consumer sees three things: a ring of stamped
//! packets, a level, and an [`ApplicationStatus`]. The status is a state, not a
//! notification: `Opening`, `Capturing`, or `Silent` with its reason. `Silent` is terminal
//! and nothing replaces it, so a reader that looks late or twice still sees why the track is
//! silent.
//!
//! The ring stays open until Stop, whatever happens to the target: the consumer keeps its
//! own clock and writes silence for anything the ring does not deliver. Starting cannot
//! fail. If the supervisor's event or thread cannot be created the capture is a local
//! silent source with the reason as its status.
//!
//! The capture follows the selected root process. Sound of its process tree is recorded up
//! to the instant the root exits ([`ExitGate`]); a child that survives the root is not
//! recorded afterwards.

use crate::{
    AudioResult, Level, Ring,
    loopback::{ComGuard, Endpoint},
    process::{ExitGate, Process, activate},
    recovery::{Event, FINAL_CAPTURE_WAIT},
};
use mdcap_model::recording::{
    APPLICATION_SOUND_EXITED, APPLICATION_SOUND_UNAVAILABLE, ApplicationIdentity, ProcessIdentity,
};
use std::{
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{INFINITE, WaitForMultipleObjects},
};

/// How long the choice of a region's application may take before the track is silent.
pub const APPLICATION_CHOICE_WAIT: Duration = Duration::from_millis(500);
/// Sound queued at the root's exit is read for at most this long.
const EXIT_TAIL: Duration = Duration::from_millis(50);

/// Which process to record.
pub enum ApplicationTarget {
    /// A process the picker or the recorded window identified.
    Process {
        process: ProcessIdentity,
        executable: Option<String>,
    },
    /// Chosen when capture starts (the application under a recorded region). The choice
    /// runs on its own thread, bounded by [`APPLICATION_CHOICE_WAIT`].
    Choose(Choice),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplicationPhase {
    /// The target is being chosen, verified or activated.
    Opening,
    Capturing,
    /// Capture failed while the target runs; the supervisor is trying again. The text
    /// starts with the model's unavailable reason.
    Interrupted(String),
    /// Terminal. The text starts with one of the model's application sound reasons.
    Silent(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplicationStatus {
    pub phase: ApplicationPhase,
    /// The executable's name without its extension, once the process is verified.
    pub name: Option<String>,
    /// How often capture failed and was retried.
    pub interruptions: u32,
}

struct Shared {
    stop: Option<Event>,
    stopping: AtomicBool,
    /// A supervisor thread runs and will close the ring.
    supervised: AtomicBool,
    ring: Ring,
    level: Arc<Level>,
    status: Mutex<ApplicationStatus>,
    settled: Condvar,
    drain_timed_out: AtomicBool,
}

impl Shared {
    fn new(stop: Option<Event>, phase: ApplicationPhase) -> Arc<Self> {
        Arc::new(Self {
            stop,
            stopping: AtomicBool::default(),
            supervised: AtomicBool::default(),
            ring: Ring::new(crate::RATE as usize * 20),
            level: Arc::default(),
            status: Mutex::new(ApplicationStatus {
                phase,
                name: None,
                interruptions: 0,
            }),
            settled: Condvar::new(),
            drain_timed_out: AtomicBool::default(),
        })
    }

    fn stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    fn status(&self) -> ApplicationStatus {
        self.status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Applies a change under the rule that `Silent` is terminal, then wakes readers.
    fn change(&self, change: impl FnOnce(&mut ApplicationStatus)) {
        let mut status = self.status.lock().unwrap_or_else(PoisonError::into_inner);
        let before = status.clone();
        change(&mut status);
        if matches!(before.phase, ApplicationPhase::Silent(_)) {
            status.phase = before.phase.clone();
        }
        let changed = *status != before;
        drop(status);
        if changed {
            self.settled.notify_all();
            self.ring.notify_capture_state();
        }
    }

    fn capturing(&self) {
        self.change(|status| status.phase = ApplicationPhase::Capturing);
    }

    fn interrupted(&self, reason: String) {
        self.change(|status| {
            status.phase = ApplicationPhase::Interrupted(reason);
            status.interruptions += 1;
        });
        self.level.take();
    }

    fn silence(&self, reason: String) {
        self.change(|status| status.phase = ApplicationPhase::Silent(reason));
        self.level.take();
    }

    fn name(&self, executable: &str) {
        let name = std::path::Path::new(executable)
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or("Application")
            .to_owned();
        self.change(|status| status.name = Some(name));
    }

    fn request_stop(&self) {
        self.stopping.store(true, Ordering::Release);
        match &self.stop {
            Some(stop) if self.supervised.load(Ordering::Acquire) => stop.signal(),
            // Nothing else will: the consumer's final drain waits for the close.
            _ => self.ring.close(),
        }
    }
}

/// The reason text for a target that exited.
pub fn application_exited() -> String {
    format!("{APPLICATION_SOUND_EXITED} Its audio is silent.")
}

/// The reason text for capture that could not start or stopped working.
pub fn application_unavailable(detail: &str) -> String {
    format!("{APPLICATION_SOUND_UNAVAILABLE} ({detail}). The audio track is silent.")
}

/// The reason text while capture is being retried. It is the same for every failure, so
/// the warning does not change from one attempt to the next; the cause goes to the log.
pub fn application_retrying() -> String {
    format!(
        "{APPLICATION_SOUND_UNAVAILABLE} (capture failed; retrying). The audio is silent meanwhile."
    )
}

/// A running application capture. Dropping it stops the supervisor.
pub struct ApplicationLoopback {
    shared: Arc<Shared>,
}

/// A reader of the capture's state that outlives nothing: it holds no native resource.
#[derive(Clone)]
pub struct ApplicationState(Arc<Shared>);

impl ApplicationState {
    pub fn status(&self) -> ApplicationStatus {
        self.0.status()
    }
}

impl ApplicationLoopback {
    /// Starts capturing `target`. Never fails: a failure is the capture's status.
    pub fn start(target: ApplicationTarget) -> Self {
        Self::supervised(move |shared| {
            if let Err(error) = capture(shared, target) {
                shared.silence(application_unavailable(&error.to_string()));
            }
        })
    }

    /// A source that needs nothing from Windows: an open ring that stays empty.
    pub fn silent(detail: &str) -> Self {
        Self {
            shared: Shared::new(
                None,
                ApplicationPhase::Silent(application_unavailable(detail)),
            ),
        }
    }

    fn supervised(run: impl FnOnce(&Shared) + Send + 'static) -> Self {
        let stop = match Event::new() {
            Ok(stop) => stop,
            Err(error) => return Self::silent(&format!("create the capture event: {error}")),
        };
        let shared = Shared::new(Some(stop), ApplicationPhase::Opening);
        shared.supervised.store(true, Ordering::Release);
        let worker = shared.clone();
        let spawned = std::thread::Builder::new()
            .name("mdcap-app-loopback".into())
            .spawn(move || {
                // Runs on every exit, a panic included: the consumer learns that nothing
                // more will come.
                struct Close(Ring);
                impl Drop for Close {
                    fn drop(&mut self) {
                        self.0.close();
                    }
                }
                let _close = Close(worker.ring.clone());
                run(&worker);
                let _ = wait_for_stop(&worker);
            });
        if let Err(error) = spawned {
            shared.supervised.store(false, Ordering::Release);
            shared.silence(application_unavailable(&format!(
                "start the capture thread: {error}"
            )));
        }
        Self { shared }
    }

    pub fn state(&self) -> ApplicationState {
        ApplicationState(self.shared.clone())
    }

    pub fn status(&self) -> ApplicationStatus {
        self.shared.status()
    }

    /// Waits until the capture has left `Opening`, at most `timeout`.
    pub fn wait_settled(&self, timeout: Duration) -> ApplicationStatus {
        let status = self
            .shared
            .status
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (status, _) = self
            .shared
            .settled
            .wait_timeout_while(status, timeout, |status| {
                status.phase == ApplicationPhase::Opening
            })
            .unwrap_or_else(PoisonError::into_inner);
        status.clone()
    }

    pub fn ring(&self) -> Ring {
        self.shared.ring.clone()
    }

    pub fn level(&self) -> Arc<Level> {
        self.shared.level.clone()
    }

    /// The consumer found the capture unusable (its supervisor ended, for one).
    pub fn fail(&self, detail: &str) {
        self.shared.silence(application_unavailable(detail));
    }

    /// Asks for the final drain. The ring closes when it is complete.
    pub fn request_stop(&self) {
        self.shared.request_stop();
    }

    /// The supervisor gave up its final drain before WASAPI's queue was empty.
    pub fn final_drain_timed_out(&self) -> bool {
        self.shared.drain_timed_out.load(Ordering::Acquire)
    }

    /// A capture without a supervisor, driven by the returned control.
    #[cfg(feature = "test-hooks")]
    pub fn test_source() -> (Self, TestSource) {
        let shared = Shared::new(None, ApplicationPhase::Opening);
        (
            Self {
                shared: shared.clone(),
            },
            TestSource(shared),
        )
    }

    /// A supervised capture whose thread runs `run` in place of the native capture.
    #[cfg(feature = "test-hooks")]
    pub fn test_supervised(run: impl FnOnce(&TestSource) + Send + 'static) -> Self {
        let capture = Self::supervised(|_| {});
        let source = TestSource(capture.shared.clone());
        std::thread::spawn(move || run(&source));
        capture
    }
}

impl Drop for ApplicationLoopback {
    fn drop(&mut self) {
        self.request_stop();
    }
}

/// Stands in for the supervisor in the recorder's tests.
#[cfg(feature = "test-hooks")]
pub struct TestSource(Arc<Shared>);

#[cfg(feature = "test-hooks")]
impl TestSource {
    pub fn capturing(&self, executable: &str) {
        self.0.name(executable);
        self.0.capturing();
    }

    pub fn exit(&self) {
        self.0.silence(application_exited());
    }

    pub fn fail(&self, detail: &str) {
        self.0.silence(application_unavailable(detail));
    }

    pub fn final_drain_timed_out(&self) {
        self.0.drain_timed_out.store(true, Ordering::Release);
    }

    pub fn stopping(&self) -> bool {
        self.0.stopping()
    }
}

fn wait_for_stop(shared: &Shared) -> windows::core::Result<()> {
    // The flag is checked first because an earlier wait may have consumed the event.
    let Some(stop) = shared.stop.as_ref().filter(|_| !shared.stopping()) else {
        return Ok(());
    };
    if unsafe { WaitForMultipleObjects(&[stop.handle()], false, INFINITE) } == WAIT_OBJECT_0 {
        Ok(())
    } else {
        Err(windows::core::Error::from_thread())
    }
}

type Choice = Box<dyn FnOnce() -> Result<ApplicationIdentity, String> + Send>;
type LookupJob = (Arc<AtomicBool>, Box<dyn FnOnce() + Send>);

/// The one thread that runs region choices, for the life of the process. A choice that
/// hangs in Windows holds this thread and nothing else: later choices queue behind it,
/// time out, and are skipped when it returns. No take can add a thread.
static LOOKUP: Mutex<Option<mpsc::Sender<LookupJob>>> = Mutex::new(None);

fn submit(job: LookupJob) -> AudioResult<()> {
    let mut lookup = LOOKUP.lock().unwrap_or_else(PoisonError::into_inner);
    let job = match lookup.as_ref() {
        Some(jobs) => match jobs.send(job) {
            Ok(()) => return Ok(()),
            // The thread is gone: start another for this job.
            Err(mpsc::SendError(job)) => job,
        },
        None => job,
    };
    let (jobs, queued) = mpsc::channel::<LookupJob>();
    std::thread::Builder::new()
        .name("mdcap-app-choice".into())
        .spawn(move || {
            for (abandoned, run) in queued {
                if !abandoned.load(Ordering::Acquire) {
                    // A panicking choice must not end the thread for later takes.
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
                }
            }
        })?;
    jobs.send(job)
        .map_err(|_| "the choice thread ended at once")?;
    *lookup = Some(jobs);
    Ok(())
}

/// Resolves a chosen target off the supervisor, so a slow desktop walk can only cost the
/// bounded wait.
fn choose(choice: Choice, wait: Duration) -> AudioResult<ApplicationIdentity> {
    let (send, chosen) = mpsc::channel();
    let abandoned = Arc::new(AtomicBool::new(false));
    submit((
        abandoned.clone(),
        Box::new(move || {
            let _ = send.send(choice());
        }),
    ))?;
    match chosen.recv_timeout(wait) {
        Ok(Ok(application)) => Ok(application),
        Ok(Err(reason)) => Err(reason.into()),
        Err(_) => {
            abandoned.store(true, Ordering::Release);
            Err("choosing the region's application took too long".into())
        }
    }
}

/// The first wait before capture is tried again, doubling up to [`RETRY_MAX`].
const RETRY_FIRST: Duration = Duration::from_millis(250);
const RETRY_MAX: Duration = Duration::from_secs(5);

fn capture(shared: &Shared, target: ApplicationTarget) -> AudioResult<()> {
    let (identity, executable) = match target {
        ApplicationTarget::Process {
            process,
            executable,
        } => (process, executable),
        ApplicationTarget::Choose(choice) => {
            let application = choose(choice, APPLICATION_CHOICE_WAIT)?;
            (application.process, Some(application.executable))
        }
    };
    let stop = shared.stop.as_ref().expect("a supervised capture").handle();
    // Declared first, so released last: every interface below is dropped inside COM.
    let _com = ComGuard::enter()?;
    // The handle is opened and its creation time and image compared before the PID is
    // given to any PID-only API, and it is held until the capture ends. A process that is
    // not the selected one is the only failure here, and it is final.
    let process = Process::verified(identity, executable.as_deref())?;
    shared.name(&process.identity(identity.pid)?.executable);
    retry(
        shared,
        |ran| attempt(shared, &process, identity.pid, stop, ran),
        |delay| {
            let events = [stop, process.handle()];
            match unsafe { WaitForMultipleObjects(&events, false, delay.as_millis() as u32) } {
                WAIT_OBJECT_0 => Pause::Stop,
                WAIT_TIMEOUT => Pause::Again,
                // The process handle, or a failed wait: only a process that is seen to
                // have exited is an exit. A failed wait still waits out the delay.
                _ if process.alive().unwrap_or(true) => {
                    std::thread::sleep(delay);
                    Pause::Again
                }
                _ => Pause::Exited,
            }
        },
        || process.alive().unwrap_or(false),
    );
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pause {
    Again,
    Stop,
    Exited,
}

/// A stream must have run this long, and longer than the current pause, before the pause
/// starts over. A stream that fails as soon as it starts does not count as recovered.
const RETRY_RESET: Duration = Duration::from_secs(1);

/// Runs capture attempts until Stop or the target's exit. While the target runs, a failed
/// activation, a slow one, and an error on the running stream are all transient: the state
/// says so and the next attempt follows after a growing pause. The exit is the only end.
/// `attempt` reports how long its stream ran.
fn retry(
    shared: &Shared,
    mut attempt: impl FnMut(&mut Duration) -> AudioResult<End>,
    mut pause: impl FnMut(Duration) -> Pause,
    alive: impl Fn() -> bool,
) {
    let mut delay = RETRY_FIRST;
    loop {
        let mut ran = Duration::ZERO;
        let error = match attempt(&mut ran) {
            Ok(End::Stopped) => return,
            Ok(End::Exited) => break,
            Err(error) => error,
        };
        if shared.stopping() {
            return;
        }
        if !alive() {
            break;
        }
        if ran > delay.max(RETRY_RESET) {
            delay = RETRY_FIRST;
        }
        eprintln!("record: process loopback failed ({error}); retrying in {delay:?}");
        shared.interrupted(application_retrying());
        match pause(delay) {
            Pause::Stop => return,
            Pause::Exited => break,
            Pause::Again => {}
        }
        delay = (delay * 2).min(RETRY_MAX);
    }
    if !shared.stopping() {
        shared.silence(application_exited());
    }
}

/// One activation and its capture. Sets `ran` to how long the stream ran.
fn attempt(
    shared: &Shared,
    process: &Process,
    pid: u32,
    stop: HANDLE,
    ran: &mut Duration,
) -> AudioResult<End> {
    let Some(client) = activate(process, pid, stop)? else {
        return Ok(if shared.stopping() {
            End::Stopped
        } else {
            End::Exited
        });
    };
    let mut endpoint = Endpoint::open_process(client)?;
    if shared.stopping() {
        return Ok(End::Stopped);
    }
    if !process.alive()? {
        return Ok(End::Exited);
    }
    endpoint.start(&shared.ring)?;
    let started = Instant::now();
    // The first read proves the stream works before the state says it is capturing: a
    // stream that fails at once stays "retrying" instead of flipping the warning.
    let mut gate = ExitGate::new(process);
    let end = match endpoint.drain_gated(&shared.level, &shared.ring, Some(&mut gate)) {
        Err(error) if !gate.exited() => Err(error.into()),
        _ => {
            shared.capturing();
            pump(shared, process, &mut endpoint, stop, gate)
        }
    };
    *ran = started.elapsed();
    if let Err(error) = endpoint.stop()
        && !shared.stopping()
    {
        eprintln!("record: stopping process loopback ({error})");
    }
    end
}

enum End {
    Stopped,
    Exited,
}

fn pump(
    shared: &Shared,
    process: &Process,
    endpoint: &mut Endpoint,
    stop: HANDLE,
    mut gate: ExitGate<'_, Process>,
) -> AudioResult<End> {
    let events = [process.handle(), stop, *endpoint.event];
    loop {
        let wake = unsafe { WaitForMultipleObjects(&events, false, INFINITE) };
        let (mut deadline, stopping) = match wake.0.wrapping_sub(WAIT_OBJECT_0.0) {
            0 => (Some(Instant::now() + EXIT_TAIL), false),
            1 => (Some(Instant::now() + FINAL_CAPTURE_WAIT), true),
            2 => (None, false),
            _ => return Err(windows::core::Error::from_thread().into()),
        };
        loop {
            // Every packet passes the gate, so no wake can publish sound from after the
            // root's exit, and sound from before it is kept whichever event woke us.
            let drained = match endpoint.drain_gated(&shared.level, &shared.ring, Some(&mut gate)) {
                Ok(drained) => drained,
                Err(_) if gate.exited() => return Ok(End::Exited),
                Err(error) if stopping => {
                    eprintln!("record: final process loopback drain ({error})");
                    shared.drain_timed_out.store(true, Ordering::Release);
                    return Ok(End::Stopped);
                }
                Err(error) => return Err(error.into()),
            };
            if drained {
                break;
            }
            if gate.exited() && deadline.is_none() {
                deadline = Some(Instant::now() + EXIT_TAIL);
            }
            match deadline {
                // The engine's event is set again: more is queued for the next wake.
                None => break,
                Some(deadline) if Instant::now() < deadline => {}
                Some(_) => {
                    if stopping && !gate.exited() {
                        shared.drain_timed_out.store(true, Ordering::Release);
                    }
                    break;
                }
            }
        }
        if gate.exited() {
            return Ok(End::Exited);
        }
        if stopping {
            return Ok(End::Stopped);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn silent_reason(capture: &ApplicationLoopback) -> String {
        match capture.status().phase {
            ApplicationPhase::Silent(reason) => reason,
            phase => panic!("expected a terminal state, found {phase:?}"),
        }
    }

    #[test]
    fn a_local_silent_source_needs_no_thread_and_closes_on_stop() {
        let capture = ApplicationLoopback::silent("no supervisor");
        assert!(silent_reason(&capture).starts_with(APPLICATION_SOUND_UNAVAILABLE));
        assert!(silent_reason(&capture).contains("no supervisor"));
        let ring = capture.ring();
        assert!(!ring.is_closed());
        capture.request_stop();
        assert!(ring.is_closed());
    }

    #[test]
    fn silent_is_terminal_and_keeps_its_first_reason() {
        let shared = Shared::new(None, ApplicationPhase::Opening);
        shared.capturing();
        assert_eq!(shared.status().phase, ApplicationPhase::Capturing);
        shared.silence(application_exited());
        shared.capturing();
        shared.silence(application_unavailable("later"));
        shared.name(r"C:\Apps\Player.exe");
        assert_eq!(
            shared.status(),
            ApplicationStatus {
                phase: ApplicationPhase::Silent(application_exited()),
                name: Some("Player".into()),
                interruptions: 0,
            }
        );
    }

    #[test]
    fn every_state_change_wakes_a_registered_waker_and_a_late_one() {
        let shared = Shared::new(None, ApplicationPhase::Opening);
        let (send, woken) = mpsc::channel();
        let early = send.clone();
        shared.ring.wake_on_capture_event(move || {
            let _ = early.send("early");
        });
        shared.capturing();
        shared.capturing(); // No change: no wake.
        shared.silence(application_exited());
        assert_eq!(woken.try_iter().collect::<Vec<_>>(), ["early", "early"]);
        shared.ring.wake_on_capture_event(move || {
            let _ = send.send("late");
        });
        assert_eq!(woken.try_iter().collect::<Vec<_>>(), ["late"]);
    }

    #[test]
    fn a_stale_identity_is_silent_with_its_reason_and_the_ring_stays_open() {
        let mut identity = crate::application_identity(std::process::id()).unwrap();
        identity.process.created_at += 1;
        let capture = ApplicationLoopback::start(ApplicationTarget::Process {
            process: identity.process,
            executable: Some(identity.executable),
        });
        let status = capture.wait_settled(Duration::from_secs(5));
        let ApplicationPhase::Silent(reason) = status.phase else {
            panic!("a changed identity must not capture");
        };
        assert!(reason.contains("identity changed"), "{reason}");
        let ring = capture.ring();
        assert!(!ring.is_closed());
        capture.request_stop();
        assert!(ring.wait(Duration::from_secs(5)).closed);
    }

    /// The lookup thread is one per process: tests that occupy it take turns.
    static LOOKUP_TESTS: Mutex<()> = Mutex::new(());

    #[test]
    fn a_choice_that_fails_becomes_a_terminal_reason() {
        let _turn = LOOKUP_TESTS.lock().unwrap_or_else(PoisonError::into_inner);
        let capture = ApplicationLoopback::start(ApplicationTarget::Choose(Box::new(|| {
            Err("no application window is under the centre of the region".into())
        })));
        let status = capture.wait_settled(Duration::from_secs(5));
        assert!(
            matches!(&status.phase, ApplicationPhase::Silent(reason) if reason.contains("centre"))
        );
    }

    /// Review finding 9: a lookup that hangs must not cost one thread per take.
    #[test]
    fn a_hung_choice_holds_one_thread_and_later_choices_time_out_without_running() {
        let _turn = LOOKUP_TESTS.lock().unwrap_or_else(PoisonError::into_inner);
        let identity = crate::application_identity(std::process::id()).unwrap();
        let thread_of = |identity: ApplicationIdentity| {
            let (send, id) = mpsc::channel();
            let chosen = choose(
                Box::new(move || {
                    let _ = send.send(std::thread::current().id());
                    Ok(identity)
                }),
                Duration::from_secs(5),
            );
            assert!(chosen.is_ok());
            id.recv().unwrap()
        };
        let lookup = thread_of(identity.clone());

        let (release, blocked) = mpsc::channel::<()>();
        let started = Instant::now();
        let hung = choose(
            Box::new(move || {
                let _ = blocked.recv();
                Err("released".into())
            }),
            Duration::from_millis(30),
        );
        assert!(hung.unwrap_err().to_string().contains("too long"));
        // Three more takes while the first lookup still hangs.
        let ran = Arc::new(AtomicBool::new(false));
        for _ in 0..3 {
            let ran = ran.clone();
            let queued = choose(
                Box::new(move || {
                    ran.store(true, Ordering::Release);
                    Err("ran".into())
                }),
                Duration::from_millis(30),
            );
            assert!(queued.unwrap_err().to_string().contains("too long"));
        }
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(release);
        // The same thread serves the next take, and the abandoned choices never ran.
        assert_eq!(thread_of(identity), lookup);
        assert!(!ran.load(Ordering::Acquire));
    }

    /// While the target runs, capture errors and slow activations are retried with a
    /// growing pause. Only the exit is final.
    #[test]
    fn capture_failures_are_retried_until_the_target_exits() {
        let shared = Shared::new(None, ApplicationPhase::Opening);
        let mut attempts = 0;
        let mut pauses = Vec::new();
        let mut seen = Vec::new();
        retry(
            &shared,
            |ran| {
                attempts += 1;
                seen.push(shared.status().phase);
                match attempts {
                    // A slow activation, then a failed one.
                    1 | 2 => Err("activation timed out".into()),
                    // Capture runs for a minute, then the endpoint is invalidated.
                    3 => {
                        *ran = Duration::from_secs(60);
                        shared.capturing();
                        Err("AUDCLNT_E_DEVICE_INVALIDATED".into())
                    }
                    4 => Err("activation failed".into()),
                    5 => {
                        shared.capturing();
                        Ok(End::Exited)
                    }
                    _ => panic!("no attempt after the exit"),
                }
            },
            |delay| {
                pauses.push(delay.as_millis());
                Pause::Again
            },
            || true,
        );
        // The pause grows, and starts over after capture had really been running.
        assert_eq!(pauses, [250, 500, 250, 500]);
        assert!(matches!(seen[0], ApplicationPhase::Opening));
        // One text for every failure: the warning does not change between attempts.
        assert_eq!(
            seen[1],
            ApplicationPhase::Interrupted(application_retrying())
        );
        assert_eq!(seen[2], seen[1]);
        assert!(application_retrying().starts_with(APPLICATION_SOUND_UNAVAILABLE));
        assert_eq!(
            shared.status(),
            ApplicationStatus {
                phase: ApplicationPhase::Silent(application_exited()),
                name: None,
                interruptions: 4,
            }
        );

        // An error because the target went away is the exit, not a retry.
        let shared = Shared::new(None, ApplicationPhase::Opening);
        retry(
            &shared,
            |_| Err("the process is gone".into()),
            |_| panic!("no pause after the exit"),
            || false,
        );
        assert_eq!(
            shared.status().phase,
            ApplicationPhase::Silent(application_exited())
        );

        // Stop during a pause ends quietly, with the interruption as the last state.
        let shared = Shared::new(None, ApplicationPhase::Opening);
        retry(&shared, |_| Err("busy".into()), |_| Pause::Stop, || true);
        assert!(matches!(
            shared.status().phase,
            ApplicationPhase::Interrupted(_)
        ));
    }

    /// A stream that starts and fails at once (a broken audio service) is not a
    /// recovery: the pause keeps growing to its cap instead of re-activating three
    /// times a second for the whole take.
    #[test]
    fn a_stream_that_fails_as_it_starts_does_not_reset_the_backoff() {
        let shared = Shared::new(None, ApplicationPhase::Opening);
        let mut pauses = Vec::new();
        let mut ran_for = [0u64, 5, 200, 900, 1_500, 1_500, 4_000, 6_000, 0].into_iter();
        retry(
            &shared,
            |ran| {
                *ran = Duration::from_millis(ran_for.next().unwrap());
                Err("AUDCLNT_E_SERVICE_NOT_RUNNING".into())
            },
            |delay| {
                pauses.push(delay.as_millis());
                if pauses.len() == 9 {
                    Pause::Stop
                } else {
                    Pause::Again
                }
            },
            || true,
        );
        // Runs of 0 to 900 ms never reset. 1.5 s resets only while the pause is shorter
        // than it; at a 4 s pause a 4 s run does not, a 6 s run against 5 s does.
        assert_eq!(
            pauses,
            [250, 500, 1_000, 2_000, 4_000, 5_000, 5_000, 250, 500]
        );
    }

    #[test]
    fn a_supervisor_that_ends_without_stop_closes_the_ring() {
        let capture = ApplicationLoopback::supervised(|_| panic!("supervisor fault"));
        assert!(capture.ring().wait(Duration::from_secs(5)).closed);
        // The consumer reports it; the state then says why the track is silent.
        capture.fail("The capture supervisor stopped");
        assert!(silent_reason(&capture).contains("supervisor stopped"));
    }
}
