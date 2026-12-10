//! Worker for the WGC recording session and the library transactions.

use super::*;
use mdcap_library::{
    CloseReport, RecordingDrops, RecordingStart, StartedRecording, SystemFreeSpace,
    discard_empty_recording, discard_recording, ensure_free_space, finish_active_recording,
    request_recording_discard, start_recording,
};
use mdcap_model::{
    geom::Rect,
    recording::{DesiredState, Options, Reason, Target},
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
#[path = "window.rs"]
mod window;
#[cfg(test)]
pub(super) use fail::InjectedFault;
use output::Output;
use pipeline::Pipeline;

trait CapturePipeline {
    fn start(&mut self) -> Result<(), Reason>;
    fn step(&mut self, notify: &mut dyn FnMut(WorkerEvent)) -> Result<bool, Reason>;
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
    effects: Option<mpsc::Sender<(Selection, Effect)>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Worker {
    pub(super) fn spawn(root: &Path, updates: mpsc::SyncSender<Input>) -> io::Result<Self> {
        Self::spawn_with(root, updates, fail::Hooks::default())
    }

    /// A worker on the real pipeline with one fault injected.
    #[cfg(test)]
    pub(super) fn spawn_fault(
        root: &Path,
        updates: mpsc::SyncSender<Input>,
        fault: InjectedFault,
    ) -> io::Result<Self> {
        Self::spawn_with(root, updates, fail::Hooks::inject(fault))
    }

    /// A worker on the fixture pipeline.
    #[cfg(test)]
    pub(super) fn spawn_fixture(
        root: &Path,
        updates: mpsc::SyncSender<Input>,
        fault: Option<InjectedFault>,
    ) -> io::Result<Self> {
        Self::spawn_with(root, updates, fail::Hooks::fixture(fault))
    }

    fn spawn_with(
        root: &Path,
        updates: mpsc::SyncSender<Input>,
        hooks: fail::Hooks,
    ) -> io::Result<Self> {
        let (send, effects) = mpsc::channel();
        let root = root.to_owned();
        let thread = thread::Builder::new()
            .name("record-video".into())
            .spawn(move || {
                Session {
                    root,
                    identity: mdcap_capture::process_identity().ok(),
                    target: None,
                    recording: None,
                    reservation_made: false,
                    pipeline: None,
                    closed: None,
                    drops: RecordingDrops::default(),
                    running: None,
                    published: false,
                    discard_confirmed: false,
                    hooks,
                }
                .run(effects, updates);
            })?;
        Ok(Self {
            effects: Some(send),
            thread: Some(thread),
        })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.effects.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Effects for Worker {
    fn dispatch(&mut self, selection: Selection, effect: Effect) -> Dispatch {
        if self
            .effects
            .as_ref()
            .expect("open worker")
            .send((selection, effect))
            .is_ok()
        {
            Dispatch::Pending
        } else {
            let reason = diagnostic("recording worker", "The worker has exited");
            Dispatch::Done(Some(fail::effect_failure(effect, reason)))
        }
    }

    fn validate(&self, command: &Command, status: &Status) -> Result<(), ControlError> {
        match command {
            Command::SetDesired {
                desired: DesiredState::Paused,
                ..
            } => Err(ControlError::Unsupported),
            Command::Cancel { .. } if status.phase == Phase::Starting => {
                Err(ControlError::IllegalTransition)
            }
            _ => Ok(()),
        }
    }
}

struct Session {
    root: PathBuf,
    identity: Option<(u32, u64)>,
    target: Option<PreparedTarget>,
    recording: Option<StartedRecording>,
    reservation_made: bool,
    pipeline: Option<Box<dyn CapturePipeline>>,
    closed: Option<CloseReport>,
    drops: RecordingDrops,
    running: Option<Selection>,
    published: bool,
    discard_confirmed: bool,
    hooks: fail::Hooks,
}

impl Session {
    fn run(
        &mut self,
        effects: mpsc::Receiver<(Selection, Effect)>,
        updates: mpsc::SyncSender<Input>,
    ) {
        loop {
            let work = if self.running.is_some() {
                match effects.try_recv() {
                    Ok(work) => Some(work),
                    Err(mpsc::TryRecvError::Empty) => None,
                    Err(mpsc::TryRecvError::Disconnected) => break,
                }
            } else {
                let Ok(work) = effects.recv() else { break };
                Some(work)
            };
            if let Some((selection, effect)) = work {
                let mut notify = |event| send(&updates, selection, Some(event), false);
                let result = guard(|| self.effect(selection, effect, &mut notify));
                let event = match result {
                    Ok(event) => event,
                    Err(reason) => {
                        self.running = None;
                        Some(fail::effect_failure(effect, reason))
                    }
                };
                send(&updates, selection, event, true);
            } else if let (Some(selection), Some(video)) = (self.running, &mut self.pipeline) {
                let mut notify = |event| send(&updates, selection, Some(event), false);
                match guard(|| video.step(&mut notify)) {
                    Ok(true) => {}
                    Ok(false) => self.running = None,
                    Err(reason) => {
                        self.running = None;
                        notify(WorkerEvent::Failed(reason));
                    }
                }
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

    fn effect(
        &mut self,
        selection: Selection,
        effect: Effect,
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
                let target = self
                    .target
                    .as_ref()
                    .filter(|prepared| prepared.request == target)
                    .ok_or_else(|| diagnostic("reserve", "The target is unavailable"))?;
                let started = reserve(
                    &self.root,
                    self.identity,
                    target.bounds,
                    options,
                    target.source_metadata(),
                )?;
                let id = started.id;
                self.recording = Some(started);
                self.reservation_made = true;
                Some(Reserved(id))
            }
            Effect::PrepareMedia(options) => {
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
                    self.pipeline =
                        Some(Box::new(fixture::Fixture::prepare(recording, &self.hooks)?));
                    return Ok(Some(StartReady));
                }
                self.pipeline = Some(Box::new(Pipeline::prepare(
                    target,
                    options,
                    recording,
                    &self.hooks,
                )?));
                // The picker completes its countdown before sending Accept.
                Some(StartReady)
            }
            Effect::StartAdmission => {
                self.pipeline
                    .as_mut()
                    .ok_or_else(|| diagnostic("start", "The pipeline is missing"))?
                    .start()?;
                self.running = Some(selection);
                None
            }
            Effect::Stop => {
                self.running = None;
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
                self.publish()?;
                Some(Published)
            }
            Effect::Discard | Effect::DiscardEmpty => {
                self.running = None;
                self.discard_confirmed |= effect == Effect::Discard;
                if effect == Effect::Discard
                    && let Some(recording) = &self.recording
                {
                    request_recording_discard(&self.root, recording)
                        .map_err(|e| io_diagnostic("request discard", e))?;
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
                // Salvage is available when there is no durable discard intent.
                if self.recording.as_ref().is_some_and(|recording| {
                    recording.discard_requested(&self.root).unwrap_or(true)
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
                if self
                    .closed
                    .as_ref()
                    .is_some_and(|close| close.finished && close.status.durable_end > 0)
                {
                    match self.publish() {
                        Ok(end_100ns) => return Ok(Some(PrefixKept { end_100ns })),
                        Err(reason) => eprintln!("record: prefix left for recovery: {reason:?}"),
                    }
                }
                // Keep Failed and its notice visible to clients even when the prefix publishes.
                None
            }
            Effect::ResumeAdmission | Effect::CloseAdmission | Effect::Exit => {
                return Err(diagnostic(
                    "recording control",
                    "This effect is unavailable",
                ));
            }
        })
    }

    fn close_pipeline(&mut self, notify: &mut impl FnMut(WorkerEvent), discard: bool) {
        if let Some(pipeline) = self.pipeline.take() {
            self.drops = pipeline.drops();
            self.closed = Some(pipeline.into_output().close(notify, discard));
        }
    }

    fn publish(&mut self) -> Result<u64, Reason> {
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
        self.published = true;
        eprintln!(
            "record: published {} bytes ({} ms)",
            finished.bytes, finished.duration_ms
        );
        Ok(finished.duration_100ns)
    }
}

fn send(
    updates: &mpsc::SyncSender<Input>,
    selection: Selection,
    event: Option<WorkerEvent>,
    settled: bool,
) {
    let _ = updates.send(Input::Worker(WorkerUpdate {
        selection,
        event,
        settled,
    }));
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
        display: Rect,
        capture: mdcap_media::Target,
    },
    Window(window::WindowTarget),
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
        let display = mdcap_capture::displays()
            .map_err(|e| diagnostic("enumerate displays", e))?
            .into_iter()
            .find(|display| display.id == id)
            .ok_or_else(|| diagnostic("target", "The selected display is unavailable"))?
            .rect;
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
            source: PreparedSource::Display { display, capture },
            bounds,
        })
    }
}

pub(super) fn reserve(
    root: &Path,
    identity: Option<(u32, u64)>,
    bounds: Rect,
    options: Options,
    source: mdcap_capture::Source,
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
        "codec={:?}\nframe_rate={:?}\ncursor={}\n",
        options.codec,
        options.frame_rate,
        u8::from(options.cursor)
    );
    if let Some((pid, created)) = identity {
        extra.push_str(&format!("recorder_pid={pid}\nrecorder_created={created}\n"));
    }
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
