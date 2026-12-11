//! Worker for the WGC recording session and the library transactions.

use super::*;
use mdcap_library::{
    CloseReport, RecordingDrops, RecordingStart, StartedRecording, SystemFreeSpace,
    discard_empty_recording, discard_recording, ensure_free_space, finish_active_recording,
    request_recording_discard, start_recording,
};
use mdcap_media::{CaptureSource, WindowSource};
use mdcap_model::{
    geom::Rect,
    recording::{Options, Reason, Target},
};

#[path = "audio.rs"]
mod audio;
#[path = "display.rs"]
mod display;
#[path = "fail.rs"]
mod fail;
#[cfg(test)]
#[path = "fixture.rs"]
mod fixture;
#[path = "output.rs"]
mod output;
#[path = "pipeline.rs"]
mod pipeline;
#[path = "startup.rs"]
mod startup;
#[path = "window.rs"]
#[allow(unsafe_code)] // WinEvent hook and its message loop.
mod window;
#[cfg(test)]
pub(super) use fail::InjectedFault;
#[cfg(test)]
pub(super) use fixture::{CODEC_FALLBACK, CODEC_SETTLE};
use output::Output;
use pipeline::Pipeline;
use std::sync::atomic::{AtomicBool, Ordering};
pub(super) use window::ticks as availability_ticks;

const WORKER_EXIT_WAIT: Duration = Duration::from_millis(250);

trait CapturePipeline {
    fn start(&mut self) -> Result<(), Reason>;
    fn admitting(&self) -> bool;
    fn step_wait(&self) -> Option<Duration> {
        Some(admission_wait(self.admitting()))
    }
    fn step(&mut self, notify: &mut dyn FnMut(WorkerEvent)) -> Result<bool, Reason>;
    fn pause(&mut self, notify: &mut dyn FnMut(WorkerEvent)) -> Result<(), Reason>;
    fn resume(&mut self, notify: &mut dyn FnMut(WorkerEvent)) -> Result<(), Reason>;
    fn stop(&mut self, notify: &mut dyn FnMut(WorkerEvent)) -> Result<(), Reason>;
    fn drain_encoder(&mut self) -> Result<(), Reason>;
    fn output(&mut self) -> &mut Output;
    fn into_output(self: Box<Self>) -> Output;
    fn drops(&self) -> RecordingDrops;

    fn quiesce(&mut self) -> Result<(), Reason> {
        if !self.output().writable() {
            return Ok(());
        }
        // A failed encoder can refuse drain. The mux can still close its buffered fragment.
        let _ = self.drain_encoder();
        self.output().finish(None)
    }
}

pub(super) struct Worker {
    inputs: mpsc::Sender<Input>,
    thread: Option<thread::JoinHandle<()>>,
    done: mpsc::Receiver<()>,
    settings_seen: Arc<AtomicBool>,
}

enum Input {
    Effect(
        Selection,
        Effect,
        Option<mdcap_model::recording::ApplicationIdentity>,
    ),
    Window(Selection, window::Notification),
    #[cfg(test)]
    FixtureWindow(Selection, Result<(), Reason>, bool),
    PipelineWake(Selection, Arc<AtomicBool>),
    Shutdown,
}

fn pipeline_waker(wake: mpsc::Sender<Input>, selection: Selection) -> impl Fn() + Clone + Send {
    let pending = Arc::new(AtomicBool::new(false));
    move || {
        if !pending.swap(true, Ordering::AcqRel) {
            let _ = wake.send(Input::PipelineWake(selection, Arc::clone(&pending)));
        }
    }
}

#[cfg(test)]
#[test]
fn r16b_pipeline_wakes_coalesce_until_consumed() {
    use mdcap_model::recording::AttemptId;
    let selection = Selection {
        attempt: AttemptId(1),
        generation: 2,
    };
    let (send, recv) = mpsc::channel();
    let wake = pipeline_waker(send, selection);
    for _ in 0..500 {
        wake();
    }
    let Input::PipelineWake(queued, pending) = recv.try_recv().unwrap() else {
        panic!("expected a pipeline wake");
    };
    assert_eq!(queued, selection);
    assert!(recv.try_recv().is_err());
    pending.store(false, Ordering::Release);
    wake();
    assert!(matches!(recv.try_recv(), Ok(Input::PipelineWake(..))));
}

impl Worker {
    pub(super) fn spawn(
        root: &Path,
        updates: WorkerUpdates,
        instance: Option<&str>,
    ) -> io::Result<Self> {
        Self::spawn_with(
            root,
            updates,
            fail::Hooks::default(),
            Some((
                mdcap_settings::Store::for_run(Some(root), instance),
                instance.map(str::to_owned),
            )),
        )
    }

    /// A worker on the real pipeline with one fault injected.
    #[cfg(test)]
    pub(super) fn spawn_fault(
        root: &Path,
        updates: WorkerUpdates,
        fault: InjectedFault,
    ) -> io::Result<Self> {
        Self::spawn_with(root, updates, fail::Hooks::inject(fault), None)
    }

    /// A worker on the fixture pipeline.
    #[cfg(test)]
    pub(super) fn spawn_fixture(
        root: &Path,
        updates: WorkerUpdates,
        fault: Option<InjectedFault>,
    ) -> io::Result<Self> {
        Self::spawn_with(root, updates, fail::Hooks::fixture(fault), None)
    }

    fn spawn_with(
        root: &Path,
        updates: WorkerUpdates,
        hooks: fail::Hooks,
        settings: Option<(io::Result<mdcap_settings::Store>, Option<String>)>,
    ) -> io::Result<Self> {
        let (inputs, received) = mpsc::channel();
        let wake = inputs.clone();
        let (finished, done) = mpsc::channel();
        let root = root.to_owned();
        let settings_seen = Arc::new(AtomicBool::new(false));
        let session_settings_seen = Arc::clone(&settings_seen);
        let thread = thread::Builder::new()
            .name("record-video".into())
            .spawn(move || {
                Session {
                    root,
                    settings,
                    settings_seen: session_settings_seen,
                    identity: mdcap_capture::process_identity().ok(),
                    target: None,
                    recording: None,
                    reservation_made: false,
                    pipeline: None,
                    prepared_window: None,
                    window_watch: None,
                    window_selection: None,
                    #[cfg(test)]
                    fixture_window: Ok(()),
                    window_canvas: None,
                    options: None,
                    application: None,
                    admitted: false,
                    closed: None,
                    drops: RecordingDrops::default(),
                    running: None,
                    published: false,
                    discard_confirmed: false,
                    hooks,
                }
                .run(received, wake, updates);
                let _ = finished.send(());
            })?;
        Ok(Self {
            inputs,
            thread: Some(thread),
            done,
            settings_seen,
        })
    }

    fn dispatch_with_application(
        &self,
        selection: Selection,
        effect: Effect,
        application: Option<mdcap_model::recording::ApplicationIdentity>,
    ) -> Dispatch {
        if self
            .inputs
            .send(Input::Effect(selection, effect, application))
            .is_ok()
        {
            Dispatch::Pending
        } else {
            let reason = diagnostic("recording worker", "The worker has exited");
            Dispatch::Done(Some(fail::effect_failure(effect, reason)))
        }
    }

    #[cfg(test)]
    pub(super) fn fixture_window(
        &self,
        selection: Selection,
        state: Result<(), Reason>,
        notify: bool,
    ) {
        self.inputs
            .send(Input::FixtureWindow(selection, state, notify))
            .ok()
            .unwrap();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.inputs.send(Input::Shutdown);
        if let Some(thread) = self.thread.take()
            && self.done.recv_timeout(WORKER_EXIT_WAIT) != Err(mpsc::RecvTimeoutError::Timeout)
        {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
#[test]
fn recorder_exit_releases_a_worker_stuck_in_native_io() {
    let (inputs, _received) = mpsc::channel();
    let (release, blocked) = mpsc::channel();
    let (finished, done) = mpsc::channel();
    let worker = Worker {
        settings_seen: Arc::new(AtomicBool::new(false)),
        inputs,
        thread: Some(thread::spawn(move || {
            let _ = blocked.recv();
            let _ = finished.send(());
        })),
        done,
    };
    let (dropped, observed) = mpsc::channel();
    let dropper = thread::spawn(move || {
        drop(worker);
        dropped.send(()).unwrap();
    });
    let result = observed.recv_timeout(Duration::from_secs(2));
    release.send(()).unwrap();
    dropper.join().unwrap();
    assert!(result.is_ok(), "worker drop waited for blocked native I/O");
}

#[cfg(test)]
#[test]
fn fingerprintless_display_requires_unambiguous_bounds() {
    let first = mdcap_capture::Display {
        id: 0,
        rect: Rect::new(0, 0, 640, 480),
        dpi: 96,
    };
    let mut second = mdcap_capture::Display {
        id: 1,
        rect: first.rect,
        dpi: 96,
    };
    assert_eq!(target_display(&[first], 0), Some(first.rect));
    assert_eq!(target_display(&[first, second], 0), None);
    second.rect.x += 640;
    assert_eq!(target_display(&[first, second], 0), Some(first.rect));
    second.id = 0;
    assert_eq!(target_display(&[first, second], 0), None);
}

impl Effects for Worker {
    fn require_settings_file(&mut self) {
        self.settings_seen.store(true, Ordering::Release);
    }
    fn dispatch(&mut self, selection: Selection, effect: Effect) -> Dispatch {
        self.dispatch_with_application(selection, effect, None)
    }

    fn reserve_application(
        &mut self,
        selection: Selection,
        effect: Effect,
        application: &mdcap_model::recording::ApplicationIdentity,
    ) -> Dispatch {
        self.dispatch_with_application(selection, effect, Some(application.clone()))
    }

    fn validate(&self, command: &Command, status: &Status) -> Result<(), ControlError> {
        match command {
            Command::Cancel { .. } if status.phase == Phase::Starting => {
                Err(ControlError::IllegalTransition)
            }
            _ => Ok(()),
        }
    }
}

struct Session {
    root: PathBuf,
    settings: Option<(io::Result<mdcap_settings::Store>, Option<String>)>,
    settings_seen: Arc<AtomicBool>,
    identity: Option<(u32, u64)>,
    target: Option<PreparedTarget>,
    recording: Option<StartedRecording>,
    reservation_made: bool,
    pipeline: Option<Box<dyn CapturePipeline>>,
    prepared_window: Option<Result<WindowSource, Reason>>,
    window_watch: Option<window::WindowWatch>,
    window_selection: Option<Selection>,
    #[cfg(test)]
    fixture_window: Result<(), Reason>,
    window_canvas: Option<(u32, u32)>,
    options: Option<Options>,
    application: Option<mdcap_model::recording::ApplicationIdentity>,
    admitted: bool,
    closed: Option<CloseReport>,
    drops: RecordingDrops,
    running: Option<Selection>,
    published: bool,
    discard_confirmed: bool,
    hooks: fail::Hooks,
}

const PAUSED_CHECK: Duration = Duration::from_millis(200);

fn admission_wait(admitting: bool) -> Duration {
    if admitting {
        Duration::ZERO
    } else {
        PAUSED_CHECK
    }
}

impl Session {
    fn run(
        &mut self,
        received: mpsc::Receiver<Input>,
        wake: mpsc::Sender<Input>,
        updates: WorkerUpdates,
    ) {
        loop {
            let wait = self
                .running
                .and_then(|_| self.pipeline.as_ref()?.step_wait());
            let input = if let Some(wait) = wait {
                received.recv_timeout(wait)
            } else {
                received
                    .recv()
                    .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
            };
            match input {
                Ok(Input::Effect(selection, effect, application)) => {
                    if matches!(effect, Effect::Reserve { .. }) {
                        self.application = application;
                    }
                    let mut notify = |event| send(&updates, selection, Some(event), false);
                    let result = guard(|| self.effect(selection, effect, &wake, &mut notify));
                    let event = match result {
                        Ok(event) => event,
                        Err(reason) => {
                            if reason != Reason::TargetMinimized {
                                self.running = None;
                            }
                            Some(fail::effect_failure(effect, reason))
                        }
                    };
                    send(&updates, selection, event, true);
                }
                Ok(Input::Window(selection, event)) if self.window_selection == Some(selection) => {
                    self.window_event(&updates, selection, event);
                }
                Ok(Input::Window(..)) => {}
                #[cfg(test)]
                Ok(Input::FixtureWindow(selection, state, notify)) => {
                    self.fixture_window = state;
                    if notify && self.window_selection == Some(selection) {
                        let event = match self.fixture_window {
                            Err(Reason::TargetMinimized) => {
                                Some(window::Notification::MinimizedAt(availability_ticks()))
                            }
                            Err(Reason::TargetClosed) => Some(window::Notification::Closed),
                            _ => None,
                        };
                        if let Some(event) = event {
                            self.window_event(&updates, selection, event);
                        }
                    }
                }
                Ok(Input::PipelineWake(selection, pending)) => {
                    pending.store(false, Ordering::Release);
                    if self.running == Some(selection)
                        && self
                            .pipeline
                            .as_ref()
                            .is_some_and(|video| !video.admitting())
                    {
                        self.step(&updates);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => self.step(&updates),
                Ok(Input::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        if let Some(recording) = self.recording.take() {
            if self.discard_confirmed {
                // A failed discard may have left only the export revocation. Retry the
                // full intent before releasing the lease so startup can finish the discard.
                if !recording.discard_requested(&self.root).unwrap_or(false)
                    && let Err(error) = request_recording_discard(&self.root, &recording)
                {
                    eprintln!("record: {error}");
                }
            } else if self.published
                && let Err(error) = recording.retire_published(&self.root)
            {
                eprintln!("record: {error}");
            }
        }
    }

    fn window_event(
        &mut self,
        updates: &WorkerUpdates,
        selection: Selection,
        event: window::Notification,
    ) {
        use window::Notification::*;
        match event {
            MinimizedAt(tick) if self.check_window() != Err(Reason::TargetClosed) => {
                send_minimized(updates, selection, tick);
            }
            Closed | MinimizedAt(_) => {
                self.running = None;
                self.window_selection = None;
                send(updates, selection, Some(WorkerEvent::TargetClosed), false);
            }
            MonitorFailed(reason) => {
                eprintln!("record: {reason:?}");
                send(
                    updates,
                    selection,
                    Some(WorkerEvent::Warning(Some(reason))),
                    false,
                );
            }
        }
    }

    fn step(&mut self, updates: &WorkerUpdates) {
        if let (Some(selection), Some(video)) = (self.running, &mut self.pipeline) {
            let observing = video.admitting().then(availability_ticks);
            let mut notify = |event| {
                if event == WorkerEvent::TargetMinimized
                    && let Some(tick) = observing
                {
                    send_minimized(updates, selection, tick);
                } else {
                    send(updates, selection, Some(event), false);
                }
            };
            match guard(|| video.step(&mut notify)) {
                Ok(true) => {}
                Ok(false) => self.running = None,
                Err(Reason::TargetClosed) => {
                    self.running = None;
                    notify(WorkerEvent::TargetClosed);
                }
                Err(reason) => {
                    self.running = None;
                    notify(WorkerEvent::Failed(reason));
                }
            }
        }
    }

    fn effect(
        &mut self,
        selection: Selection,
        effect: Effect,
        wake: &mpsc::Sender<Input>,
        notify: &mut impl FnMut(WorkerEvent),
    ) -> Result<Option<WorkerEvent>, Reason> {
        use WorkerEvent::*;
        Ok(match effect {
            Effect::PrepareTarget(target) => {
                self.target = None;
                #[cfg(test)]
                if self.hooks.is_fixture() {
                    self.target = Some(fixture::target(target));
                    return Ok(Some(TargetReady));
                }
                self.target = Some(PreparedTarget::resolve(target)?);
                Some(TargetReady)
            }
            Effect::CancelTarget => {
                self.target = None;
                None
            }
            Effect::Reserve { target, options } => {
                self.hooks.require_media_foundation()?;
                #[cfg(test)]
                if self.hooks.is_fixture() && matches!(target, Target::Window { .. }) {
                    self.window_selection = Some(selection);
                }
                let target = self
                    .target
                    .as_ref()
                    .filter(|prepared| prepared.request == target)
                    .ok_or_else(|| diagnostic("reserve", "The target is unavailable"))?;
                let mut bounds = target.bounds;
                let prepared_window = match &target.source {
                    PreparedSource::Window(window) => {
                        self.window_selection = Some(selection);
                        let closed = wake.clone();
                        window.wake_on_close(move || {
                            let _ =
                                closed.send(Input::Window(selection, window::Notification::Closed));
                        });
                        let events = wake.clone();
                        match window.watch(move |event| {
                            let _ = events.send(Input::Window(selection, event));
                        }) {
                            Ok(watch) => self.window_watch = Some(watch),
                            Err(reason) => eprintln!("record: {reason:?}"),
                        }
                        let source = window
                            .check_available()
                            .and_then(|()| window.prepare(options.cursor, None));
                        if let Ok(source) = &source {
                            bounds = window.bounds().unwrap_or(bounds);
                            let (width, height) = source.visible_size();
                            bounds.w = width as i32;
                            bounds.h = height as i32;
                        }
                        self.window_canvas = Some((bounds.w as u32, bounds.h as u32));
                        Some(source)
                    }
                    PreparedSource::Display { .. } => None,
                };
                let copy = self.settings.as_ref().and_then(|(store, instance)| {
                    let destination = store
                        .as_ref()
                        .map_err(|error| io::Error::other(error.to_string()))
                        .and_then(|store| {
                            crate::folder_copy::load(
                                store,
                                true,
                                self.settings_seen.load(Ordering::Acquire),
                            )
                        })
                        .and_then(|loaded| {
                            self.settings_seen
                                .fetch_or(loaded.present(), Ordering::Release);
                            crate::folder_copy::resolve(
                                &loaded.settings.folder_copy,
                                true,
                                None,
                                || {
                                    if instance.is_some() {
                                        Ok(self.root.join("exports"))
                                    } else {
                                        mdcap_library::recordings_folder()
                                    }
                                },
                            )
                        });
                    match destination {
                        Ok(plan) => plan.destination,
                        Err(error) => {
                            crate::completion::log(&self.root, &format!("Folder copy: {error}"));
                            crate::completion::notify_uncertain(instance.as_deref());
                            None
                        }
                    }
                });
                let started = reserve_with_copy(
                    &self.root,
                    self.identity,
                    bounds,
                    options,
                    target.source_metadata(),
                    copy.as_ref(),
                )?;
                self.prepared_window = prepared_window;
                let id = started.id;
                self.recording = Some(started);
                self.reservation_made = true;
                Some(Reserved(id))
            }
            Effect::PrepareMedia(options) => {
                self.running = Some(selection);
                self.options = Some(options);
                match self.prepare_pipeline(selection, wake, notify) {
                    Ok(()) => {}
                    Err(Reason::TargetMinimized) => notify(TargetMinimized),
                    Err(reason) => return Err(reason),
                }
                // The picker completes its countdown before sending Accept.
                Some(StartReady)
            }
            Effect::StartAdmission | Effect::ResumeAdmission => {
                self.check_window()?;
                if self.pipeline.is_none() {
                    self.prepare_pipeline(selection, wake, notify)?;
                    self.check_window()?;
                }
                let pipeline = self.pipeline.as_mut().expect("prepared pipeline");
                if self.admitted {
                    pipeline.resume(notify)?;
                } else {
                    pipeline.start()?;
                    self.admitted = true;
                }
                self.running = Some(selection);
                None
            }
            Effect::Stop => {
                self.running = None;
                self.window_selection = None;
                self.window_watch = None;
                if let Some(pipeline) = &mut self.pipeline {
                    pipeline.stop(notify)?;
                }
                self.close_pipeline(notify, false);
                if let Some(reason) = self.closed.as_ref().and_then(fail::file_failure) {
                    return Err(reason);
                }
                Some(
                    if self
                        .closed
                        .as_ref()
                        .is_some_and(|close| close.status.durable_end > 0)
                    {
                        Drained
                    } else {
                        DrainedEmpty
                    },
                )
            }
            Effect::Finalize => {
                let (end_100ns, pending) = self.publish()?;
                Some(if pending {
                    PublishedPending { end_100ns }
                } else {
                    Published
                })
            }
            Effect::Discard | Effect::DiscardEmpty => {
                self.running = None;
                self.window_selection = None;
                self.window_watch = None;
                self.discard_confirmed |= effect == Effect::Discard;
                self.prepared_window = None;
                if effect == Effect::Discard
                    && let Some(recording) = &self.recording
                {
                    request_recording_discard(&self.root, recording).map_err(|error| {
                        if recording.discard_revoked(&self.root).unwrap_or(false) {
                            Reason::DiscardPending {
                                operation: "request discard".into(),
                                detail: error.to_string(),
                                code: error.raw_os_error(),
                            }
                        } else {
                            io_diagnostic("request discard", error)
                        }
                    })?;
                }
                self.close_pipeline(notify, true);
                if let Some(recording) = &self.recording {
                    let discard = if effect == Effect::Discard {
                        discard_recording
                    } else {
                        discard_empty_recording
                    };
                    discard(&self.root, recording)
                        .map_err(|e| io_diagnostic("discard recording", e))?;
                    self.recording = None;
                } else if self.reservation_made {
                    return Err(diagnostic(
                        "discard recording",
                        "The recording lease is missing",
                    ));
                }
                Some(Discarded)
            }
            Effect::Quiesce => {
                self.running = None;
                self.window_selection = None;
                self.window_watch = None;
                self.prepared_window = None;
                if self.closed.as_ref().is_some_and(|close| !close.finished) {
                    // The volume may still be stuck in the writer. Leave its lease and files alone.
                    return Ok(None);
                }
                // Either durable record authorizes startup to finish the discard.
                if self.recording.as_ref().is_some_and(|recording| {
                    recording.discard_requested(&self.root).unwrap_or(true)
                        || recording.discard_revoked(&self.root).unwrap_or(true)
                }) {
                    self.close_pipeline(notify, true);
                    return Ok(None);
                }
                if let Some(pipeline) = &mut self.pipeline
                    && let Err(reason) = pipeline.quiesce()
                {
                    eprintln!("record: mux tail during quiesce: {reason:?}");
                }
                self.close_pipeline(notify, false);
                if let Some(reason) = self.closed.as_ref().and_then(fail::file_failure) {
                    notify(Failed(reason));
                }
                if self
                    .closed
                    .as_ref()
                    .is_some_and(|close| close.finished && close.status.durable_end > 0)
                {
                    match self.publish() {
                        Ok((end_100ns, _)) => return Ok(Some(PrefixKept { end_100ns })),
                        Err(reason) => eprintln!("record: prefix left for recovery: {reason:?}"),
                    }
                }
                // Keep Failed and its notice visible to clients even when the prefix publishes.
                None
            }
            Effect::CloseAdmission => {
                if let Some(pipeline) = &mut self.pipeline {
                    pipeline.pause(notify)?;
                }
                None
            }
            Effect::Exit => {
                return Err(diagnostic(
                    "recording control",
                    "This effect is unavailable",
                ));
            }
        })
    }

    fn check_window(&self) -> Result<(), Reason> {
        #[cfg(test)]
        if self.hooks.is_fixture() && self.window_selection.is_some() {
            return self.fixture_window.clone();
        }
        if self
            .window_watch
            .as_ref()
            .is_some_and(window::WindowWatch::destroyed)
        {
            return Err(Reason::TargetClosed);
        }
        if let Some(PreparedSource::Window(window)) = self.target.as_ref().map(|t| &t.source) {
            window.check_available()?;
        }
        Ok(())
    }

    fn prepare_pipeline(
        &mut self,
        selection: Selection,
        wake: &mpsc::Sender<Input>,
        notify: &mut impl FnMut(WorkerEvent),
    ) -> Result<(), Reason> {
        let target = self
            .target
            .as_ref()
            .ok_or_else(|| diagnostic("prepare media", "The target is unavailable"))?;
        let recording = self
            .recording
            .as_ref()
            .ok_or_else(|| diagnostic("prepare media", "The reservation is missing"))?;
        #[cfg(test)]
        if self.hooks.is_fixture() {
            self.check_window()?;
            let mut fixture = fixture::Fixture::prepare(recording, &self.hooks)?;
            if let Some(warning) = fixture.video_warning.take() {
                notify(WorkerEvent::VideoWarning(warning.into()));
            }
            if matches!(target.request, Target::Window { .. }) {
                fixture.watch_file(pipeline_waker(wake.clone(), selection));
            }
            self.pipeline = Some(Box::new(fixture));
            return Ok(());
        }
        let options = self.options.expect("accepted options");
        // Nothing about the sound's target is resolved here: the capture verifies or
        // chooses its process off this worker and reports the name and any reason.
        use mdcap_model::recording::Sound;
        let sound = match options.sound {
            Sound::Off => None,
            Sound::System => Some(audio::SoundSource::System),
            Sound::Application(process) => Some(audio::SoundSource::Application {
                process,
                executable: self
                    .application
                    .as_ref()
                    .filter(|application| application.process == process)
                    .map(|application| application.executable.clone()),
            }),
            Sound::RegionApplication => {
                let bounds = target.bounds;
                Some(audio::SoundSource::Choose(Box::new(move || {
                    region_application(bounds)
                })))
            }
        };
        let prepared_window = match (&target.source, self.prepared_window.take()) {
            (PreparedSource::Window(_), Some(source)) => Some(source?),
            (PreparedSource::Window(window), None) => {
                self.check_window()?;
                Some(window.prepare(options.cursor, self.window_canvas)?)
            }
            (PreparedSource::Display { .. }, _) => None,
        };
        let mut pipeline = Pipeline::prepare(
            target,
            options,
            sound,
            recording,
            &self.hooks,
            prepared_window,
        )?;
        for warning in pipeline.video_warnings.drain(..) {
            notify(WorkerEvent::VideoWarning(warning));
        }
        if matches!(target.source, PreparedSource::Window(_)) {
            pipeline.set_paused_waker(pipeline_waker(wake.clone(), selection));
            pipeline.report_audio_warning(notify);
        }
        self.pipeline = Some(Box::new(pipeline));
        Ok(())
    }

    fn close_pipeline(&mut self, notify: &mut impl FnMut(WorkerEvent), discard: bool) {
        if let Some(pipeline) = self.pipeline.take() {
            self.drops = pipeline.drops();
            self.closed = Some(pipeline.into_output().close(notify, discard));
        }
    }

    fn publish(&mut self) -> Result<(u64, bool), Reason> {
        let close = self
            .closed
            .take()
            .filter(|report| report.status.durable_end > 0)
            .ok_or_else(|| diagnostic("finish", "The recording has no video samples"))?;
        let recording = self
            .recording
            .as_ref()
            .ok_or_else(|| diagnostic("finish", "The reservation is missing"))?;
        let finished =
            finish_active_recording(&self.root, recording, &close, &SystemFreeSpace, self.drops)
                .map_err(|e| io_diagnostic("finish", e))?;
        self.published = !finished.journal_pending;
        eprintln!(
            "record: published {} bytes ({} ms)",
            finished.bytes, finished.duration_ms
        );
        Ok((finished.duration_100ns, finished.journal_pending))
    }
}

fn send(updates: &WorkerUpdates, selection: Selection, event: Option<WorkerEvent>, settled: bool) {
    updates.send(WorkerUpdate {
        selection,
        event,
        settled,
        minimized_at: None,
    });
}

fn send_minimized(updates: &WorkerUpdates, selection: Selection, tick: u64) {
    updates.send(WorkerUpdate {
        selection,
        event: Some(WorkerEvent::TargetMinimized),
        settled: false,
        minimized_at: Some(tick),
    });
}

fn guard<T>(work: impl FnOnce() -> Result<T, Reason>) -> Result<T, Reason> {
    panic::catch_unwind(AssertUnwindSafe(work))
        .unwrap_or_else(|_| Err(diagnostic("recording worker", "The worker panicked")))
}

fn diagnostic(operation: &str, error: impl std::fmt::Display) -> Reason {
    Reason::Diagnostic {
        operation: operation.into(),
        detail: error.to_string(),
        code: None,
    }
}

fn io_diagnostic(operation: &str, error: io::Error) -> Reason {
    Reason::Diagnostic {
        operation: operation.into(),
        detail: error.to_string(),
        code: error.raw_os_error(),
    }
}

struct PreparedTarget {
    request: Target,
    source: PreparedSource,
    bounds: Rect,
}

enum PreparedSource {
    Display {
        id: u64,
        display: Rect,
        capture: mdcap_media::Target,
    },
    Window(window::WindowTarget),
}

/// The application recorded with a region: the owner of the window under the region's
/// centre (DESIGN.md, "What is recorded"). Runs on the capture's choice thread.
fn region_application(bounds: Rect) -> Result<mdcap_model::recording::ApplicationIdentity, String> {
    // Read before the desktop is looked at: a process created later only reuses a PID.
    let snapshot = mdcap_audio::system_time();
    let (window, pid) = mdcap_capture::recording_region_owner(bounds)?;
    // The process handle is open while the window is asked again for its owner.
    mdcap_audio::bind_application(pid, snapshot, || {
        mdcap_capture::window_process_created(window, pid).is_some()
    })
    .map_err(|error| error.to_string())
}

impl PreparedTarget {
    fn source_metadata(&self) -> mdcap_capture::Source {
        let handle = match self.request {
            Target::Window { handle, .. } => handle as usize,
            Target::Display(_) | Target::Region { .. } => {
                let foreground = mdcap_capture::foreground();
                if !mdcap_capture::recording_window_bounds(foreground)
                    .is_ok_and(|bounds| bounds.intersect(self.bounds).is_some())
                {
                    return mdcap_capture::Source::default();
                }
                foreground
            }
        };
        mdcap_capture::foreground_source(handle)
    }

    fn resolve(request: Target) -> Result<Self, Reason> {
        let (id, region) = match request {
            Target::Display(id) => (id, None),
            Target::Region { display, rect } => (display, Some(rect)),
            Target::Window { handle, process } => {
                let (window, bounds) = window::WindowTarget::resolve(handle, process)?;
                return Ok(Self {
                    request,
                    source: PreparedSource::Window(window),
                    bounds,
                });
            }
        };
        let displays =
            mdcap_capture::displays().map_err(|e| diagnostic("enumerate displays", e))?;
        let display = target_display(&displays, id).ok_or(Reason::TargetClosed)?;
        let local = Rect::new(0, 0, display.w, display.h);
        let local_region = region.and_then(|region| local.intersect(region));
        if region.is_some() && local_region.is_none() {
            return Err(diagnostic(
                "target",
                "The region is outside the selected display",
            ));
        }
        let bounds = local_region.map_or(display, |r| r.translate(display.x, display.y));
        let capture = if local_region.is_some() {
            mdcap_media::Target::DisplayRegion {
                display,
                region: bounds,
            }
        } else {
            mdcap_media::Target::Display(display)
        };
        Ok(Self {
            request,
            source: PreparedSource::Display {
                id,
                display,
                capture,
            },
            bounds,
        })
    }
}

pub(super) fn target_display(displays: &[mdcap_capture::Display], id: u64) -> Option<Rect> {
    let mut candidates = displays.iter().filter(|display| display.id == id);
    let bounds = candidates.next()?.rect;
    if candidates.next().is_some()
        || (id == 0
            && displays
                .iter()
                .filter(|display| display.rect == bounds)
                .count()
                != 1)
    {
        return None;
    }
    Some(bounds)
}

#[cfg(test)]
pub(super) fn reserve(
    root: &Path,
    identity: Option<(u32, u64)>,
    bounds: Rect,
    options: Options,
    source: mdcap_capture::Source,
) -> Result<StartedRecording, Reason> {
    reserve_with_copy(root, identity, bounds, options, source, None)
}

fn reserve_with_copy(
    root: &Path,
    identity: Option<(u32, u64)>,
    bounds: Rect,
    options: Options,
    source: mdcap_capture::Source,
    copy: Option<&mdcap_library::CopyDestination>,
) -> Result<StartedRecording, Reason> {
    std::fs::create_dir_all(root).map_err(|e| io_diagnostic("reserve", e))?;
    ensure_free_space(root, &SystemFreeSpace).map_err(|e| diagnostic("free space", e))?;
    let time_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let mut fields =
        mdcap_library::local_fields(time_ms).map_err(|e| io_diagnostic("reserve", e))?;
    fields.app = source.app;
    fields.title = source.title;
    let mut extra = format!(
        "requested_codec={:?}\nframe_rate={:?}\ncursor={}\n",
        options.codec,
        options.frame_rate,
        u8::from(options.cursor)
    );
    if let Some((pid, created)) = identity {
        extra.push_str(&format!("recorder_pid={pid}\nrecorder_created={created}\n"));
    }
    extra.push_str(&copy.map_or_else(
        || "folder-copy=off\n".into(),
        mdcap_library::CopyDestination::record,
    ));
    start_recording(
        root,
        &RecordingStart {
            time_ms,
            fields,
            region: bounds,
            source: "wgc",
            extra_meta: &extra,
        },
    )
    .map_err(|e| io_diagnostic("reserve", e))
}
