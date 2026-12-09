//! Worker for the WGC recording session and the library transactions.

use super::*;
use mdcap_library::{
    CloseReport, RecordingDrops, RecordingStart, StartedRecording, SystemFreeSpace,
    discard_empty_recording, ensure_free_space, finish_recording_with_drops, start_recording,
};
use mdcap_model::{
    geom::Rect,
    recording::{DesiredState, Options, Reason, Sound, Target},
};

#[path = "pipeline.rs"]
mod pipeline;
use pipeline::Pipeline;

pub(super) struct Worker {
    effects: Option<mpsc::Sender<(Selection, Effect)>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Worker {
    pub(super) fn spawn(root: &Path, updates: mpsc::SyncSender<Input>) -> io::Result<Self> {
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
                    pipeline: None,
                    closed: None,
                    drops: RecordingDrops::default(),
                    running: None,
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
            Dispatch::Done(Some(if matches!(effect, Effect::Reserve { .. }) {
                WorkerEvent::ReservationFailed(reason)
            } else {
                WorkerEvent::Failed(reason)
            }))
        }
    }

    fn validate(&self, command: &Command, status: &Status) -> Result<(), ControlError> {
        match command {
            Command::Retarget {
                target: Target::Window { .. },
                ..
            }
            | Command::SetDesired {
                desired: DesiredState::Paused,
                ..
            }
            | Command::RequestDiscard { .. }
            | Command::AnswerDiscard { .. } => Err(ControlError::Unsupported),
            Command::Accept { options, .. } if options.sound != Sound::Off => {
                Err(ControlError::InvalidOptions)
            }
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
    pipeline: Option<Pipeline>,
    closed: Option<CloseReport>,
    drops: RecordingDrops,
    running: Option<Selection>,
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
                        Some(if matches!(effect, Effect::Reserve { .. }) {
                            WorkerEvent::ReservationFailed(reason)
                        } else {
                            WorkerEvent::Failed(reason)
                        })
                    }
                };
                send(&updates, selection, event, true);
            } else if let (Some(selection), Some(video)) = (self.running, &mut self.pipeline) {
                let mut notify = |event| send(&updates, selection, Some(event), false);
                if let Err(reason) = guard(|| video.step(&mut notify)) {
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
        notify: &mut impl FnMut(WorkerEvent),
    ) -> Result<Option<WorkerEvent>, Reason> {
        use WorkerEvent::*;
        Ok(match effect {
            Effect::PrepareTarget(target) => {
                self.target = None;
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
                let started = reserve(&self.root, self.identity, target.bounds, options)?;
                let id = started.id;
                self.recording = Some(started);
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
                self.pipeline = Some(Pipeline::prepare(target, options, recording)?);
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
                if let Some(mut pipeline) = self.pipeline.take() {
                    self.closed = Some(pipeline.close(notify)?);
                    self.drops = pipeline.drops();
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
                let close = self
                    .closed
                    .as_ref()
                    .filter(|report| report.status.durable_end > 0)
                    .ok_or_else(|| diagnostic("finish", "The recording has no video samples"))?;
                let recording = self
                    .recording
                    .take()
                    .ok_or_else(|| diagnostic("finish", "The reservation is missing"))?;
                let finished = finish_recording_with_drops(
                    &self.root,
                    recording,
                    close,
                    &SystemFreeSpace,
                    self.drops,
                )
                .map_err(|e| io_diagnostic("finish", e))?;
                if let Some(finished) = finished {
                    eprintln!(
                        "record: published {} bytes ({} ms)",
                        finished.bytes, finished.duration_ms
                    );
                    Some(Published)
                } else {
                    Some(Discarded)
                }
            }
            Effect::DiscardEmpty => {
                if let Some(recording) = self.recording.take() {
                    discard_empty_recording(&self.root, recording)
                        .map_err(|e| io_diagnostic("discard empty recording", e))?;
                }
                Some(Discarded)
            }
            Effect::Quiesce => {
                self.running = None;
                if let Some(mut pipeline) = self.pipeline.take() {
                    pipeline.close(notify)?;
                }
                None
            }
            Effect::ResumeAdmission | Effect::CloseAdmission | Effect::Discard | Effect::Exit => {
                return Err(diagnostic(
                    "recording control",
                    "This effect is unavailable",
                ));
            }
        })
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
    display: Rect,
    source: mdcap_media::Target,
    bounds: Rect,
}

impl PreparedTarget {
    fn resolve(request: Target) -> Result<Self, Reason> {
        let (id, region) = match request {
            Target::Display(id) => (id, None),
            Target::Region { display, rect } => (display, Some(rect)),
            Target::Window { .. } => {
                return Err(diagnostic("target", "Window recording is unavailable"));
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
        let source = if local_region.is_some() {
            mdcap_media::Target::DisplayRegion {
                display,
                region: bounds,
            }
        } else {
            mdcap_media::Target::Display(display)
        };
        Ok(Self {
            request,
            display,
            source,
            bounds,
        })
    }
}

pub(super) fn reserve(
    root: &Path,
    identity: Option<(u32, u64)>,
    bounds: Rect,
    options: Options,
) -> Result<StartedRecording, Reason> {
    std::fs::create_dir_all(root).map_err(|e| io_diagnostic("reserve", e))?;
    ensure_free_space(root, &SystemFreeSpace).map_err(|e| diagnostic("free space", e))?;
    let time_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let fields = mdcap_library::local_fields(time_ms).map_err(|e| io_diagnostic("reserve", e))?;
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
