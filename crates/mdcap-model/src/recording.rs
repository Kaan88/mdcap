//! Recorder control state. The owner serializes requests and worker events and acts on the
//! returned effects. The model does no work on its own and reads no clocks or files.

use std::collections::BTreeMap;

use crate::{geom::Rect, ids::CaptureId};

/// The caller supplies a fresh token for each recorder lifetime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionToken(pub u128);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttemptId(pub u64);

/// Identifies the picker attempt and its target. Arm assigns generation 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub attempt: AttemptId,
    pub generation: u64,
}

/// A process must be identified by both its PID and its creation time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub created_at: u64,
}

/// A picker-selected executable tied to one process lifetime.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplicationIdentity {
    pub process: ProcessIdentity,
    pub executable: String,
}

impl ApplicationIdentity {
    fn valid(&self) -> bool {
        self.process.pid != 0
            && self.process.created_at != 0
            && !self.executable.is_empty()
            && !self.executable.contains('\0')
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Display(u64),
    /// Physical pixels relative to the selected display.
    Region {
        display: u64,
        rect: Rect,
    },
    Window {
        handle: u64,
        process: ProcessIdentity,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Codec {
    Av1,
    Hevc,
    #[default]
    H264,
}

impl Codec {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Av1 => "AV1",
            Self::Hevc => "HEVC",
            Self::H264 => "H.264",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FrameRate {
    Fps30,
    #[default]
    Fps60,
    Fps120,
    Display,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sound {
    #[default]
    Off,
    System,
    Application(ProcessIdentity),
    /// The application whose window is under the centre of a recorded region, chosen when
    /// capture starts.
    RegionApplication,
}

pub const APPLICATION_SOUND_PENDING: &str = "Application audio is still opening.";
pub const APPLICATION_SOUND_LATE: &str = "Application audio started late.";
pub const APPLICATION_SOUND_EXITED: &str = "The selected application exited.";
pub const APPLICATION_SOUND_UNAVAILABLE: &str = "Process loopback is unavailable";
pub const APPLICATION_SOUND_INTERRUPTED: &str =
    "Application audio was interrupted. Some of it is silent.";
pub const APPLICATION_SOUND_UNTIMED: &str =
    "Application audio arrived without usable timestamps. Some of it is silent.";

/// Shared by recorder and tray so a recoverable device warning keeps its meaning on the wire.
pub const DEVICE_SOUND_WARNING: &str =
    "The system sound device changed. Some audio may be missing.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    pub codec: Codec,
    pub frame_rate: FrameRate,
    pub constant_frame_rate: bool,
    pub keep_hdr: bool,
    pub cursor: bool,
    pub countdown: bool,
    pub sound: Sound,
}

impl Options {
    /// Validates choices that do not depend on the display or encoder.
    pub fn supported_by_v1(&self) -> bool {
        !(self.keep_hdr && self.codec == Codec::H264
            || self.constant_frame_rate
            || matches!(self.sound, Sound::Application(process) if process.pid == 0 || process.created_at == 0))
    }

    /// Whether the options ask only for what this release records: H.264 without HDR. The
    /// recorder's wire parser refuses anything else.
    pub fn is_release_format(&self) -> bool {
        self.codec == Codec::H264 && !self.keep_hdr
    }

    pub(crate) fn validate_for(&self, window: bool) -> Result<(), ControlError> {
        if self.keep_hdr && self.codec == Codec::H264 {
            Err(ControlError::HdrNeedsCodec)
        } else if self.keep_hdr && window {
            Err(ControlError::HdrNeedsDisplay)
        } else if !self.supported_by_v1() {
            Err(ControlError::InvalidOptions)
        } else {
            Ok(())
        }
    }
}

impl Default for Options {
    fn default() -> Self {
        Self {
            codec: Codec::H264,
            frame_rate: FrameRate::Fps60,
            constant_frame_rate: false,
            keep_hdr: false,
            cursor: true,
            countdown: true,
            sound: Sound::Off,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DesiredState {
    Running,
    Paused,
    Stopped,
    /// A desired state reported by a newer recorder.
    Unknown(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// A recognized request envelope carrying a command or choice this version cannot execute.
    Unsupported,
    /// A request whose session and ID were readable but whose command was malformed.
    Malformed,
    Snapshot,
    /// Discover and subscribe as a passive watcher.
    Watch,
    /// Verify the picker and recorder use the same canonical library.
    CheckLibrary {
        identity: String,
    },
    Arm {
        attempt: AttemptId,
        monitor: u64,
    },
    ArmApplication {
        attempt: AttemptId,
        monitor: u64,
        application: ApplicationIdentity,
    },
    Retarget {
        selection: Selection,
        target: Target,
    },
    Accept {
        selection: Selection,
        options: Options,
    },
    AcceptApplication {
        selection: Selection,
        options: Options,
        executable: String,
    },
    Cancel {
        attempt: AttemptId,
    },
    /// Cancel an unaccepted selection or stop it if Accept has already crossed.
    StopSelection {
        selection: Selection,
    },
    SetDesired {
        selection: Selection,
        desired: DesiredState,
    },
    RequestDiscard {
        selection: Selection,
    },
    AnswerDiscard {
        selection: Selection,
        confirmation: u64,
        confirm: bool,
    },
}

/// Sequence numbers order mutations only within a client incarnation. A reconnect keeps the
/// nonce for retries. A restarted client chooses a fresh nonce and may start again at sequence 1.
/// Snapshot queries have correlation IDs and never advance the mutation sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequestId {
    pub client: u64,
    pub session_nonce: u128,
    pub sequence: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// Discovery queries may omit the session token. Sessionless unsupported requests get an
    /// error. The transport authenticates the peer before handing the request to the model.
    pub session: Option<SessionToken>,
    pub id: RequestId,
    pub command: Command,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Arming,
    Armed,
    Starting,
    Running,
    Paused,
    Stopping,
    Finalizing,
    Finished,
    Cancelled,
    Discarding,
    Discarded,
    Failed,
    /// A phase reported by a newer recorder. The local state machine never enters it.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    Diagnostic {
        operation: String,
        detail: String,
        /// The platform error code, when available (for example a signed HRESULT).
        code: Option<i32>,
    },
    /// The discard transaction failed. A separately reported kept duration means publication succeeded.
    DiscardFailed {
        operation: String,
        detail: String,
        code: Option<i32>,
    },
    /// The confirmed discard is durable and startup recovery can finish it.
    DiscardPending {
        operation: String,
        detail: String,
        code: Option<i32>,
    },
    /// Free space fell below the recorder's floor. The recording ended normally and was kept.
    DiskLow {
        free_bytes: u64,
    },
    /// The capture target changed or closed.
    TargetClosed,
    HdrModeChanged,
    /// The recorded window was minimized. The recording is paused until an explicit resume.
    TargetMinimized,
    /// The controls failed and no tray reattached before the grace period elapsed.
    ControlsUnavailable,
    /// The reason kind and raw payload fields reported by a newer recorder.
    Unknown {
        kind: String,
        fields: Vec<String>,
    },
}

pub const MEDIA_FEATURE_PACK_REQUIRED: &str = "Media Feature Pack required";

impl Reason {
    /// Text for a window that became unavailable before capture started.
    pub fn window_start_notice(&self) -> Option<&'static str> {
        match self {
            Self::TargetClosed => Some("The window closed before recording started."),
            _ => None,
        }
    }

    /// A typed notice from the worker rather than a diagnostic or an unreadable newer reason.
    pub fn is_stop_notice(&self) -> bool {
        matches!(
            self,
            Self::DiskLow { .. }
                | Self::TargetClosed
                | Self::HdrModeChanged
                | Self::ControlsUnavailable
        )
    }

    pub fn is_notice(&self) -> bool {
        matches!(
            self,
            Self::DiskLow { .. }
                | Self::TargetClosed
                | Self::HdrModeChanged
                | Self::TargetMinimized
                | Self::ControlsUnavailable
        )
    }
}

/// Absolute progress acknowledged by the file worker after flush. An init-only file has zero
/// fragments and zero recoverable duration, even when its byte count is nonzero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DurableProgress {
    pub end_100ns: u64,
    pub bytes: u64,
    pub fragments: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub session: SessionToken,
    pub sequence: u64,
    pub selection: Option<Selection>,
    pub phase: Phase,
    pub desired: Option<DesiredState>,
    pub capture_id: Option<CaptureId>,
    pub elapsed_100ns: u64,
    pub durable: DurableProgress,
    pub dropped_frames: u64,
    pub discard_confirmation: Option<u64>,
    pub reason: Option<Reason>,
    /// Duration of a playable prefix published after a fault, in 100 ns units.
    pub kept_100ns: Option<u64>,
    /// Recent sound level in percent (0 to 100), when the recording has sound.
    pub sound_level: Option<u8>,
    /// The recorder could not provide usable on-screen controls during this take.
    pub controls_unavailable: bool,
    /// Why requested sound is missing or incomplete.
    pub sound_warning: Option<String>,
    pub video_warning: Option<String>,
    /// Display name of the application selected at media start.
    pub sound_application: Option<String>,
}

impl Status {
    /// Whether this update should replace the last snapshot for the attached session. A client
    /// adopts a different session explicitly using its discovery reply.
    pub fn is_newer_than(&self, last: &Self) -> bool {
        self.session == last.session && self.sequence > last.sequence
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlError {
    Unsupported,
    MalformedRequest,
    WrongSession,
    StaleSelection,
    StaleRequest,
    ConflictingRequest,
    IllegalTransition,
    InvalidTarget,
    InvalidOptions,
    HdrNeedsCodec,
    HdrNeedsDisplay,
    InvalidProgress,
    ConfirmationMismatch,
    /// An error code returned by a newer recorder.
    Unknown(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub request: RequestId,
    pub result: Result<(), ControlError>,
    pub status: Status,
}

/// Work the owner should schedule once, using the current `Status::selection` to tag events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    PrepareTarget(Target),
    CancelTarget,
    Reserve {
        target: Target,
        options: Options,
    },
    PrepareMedia(Options),
    /// Latch the first common gate and start admitting media for the selected target.
    StartAdmission,
    /// Reopen admission on the active timeline after a pause boundary.
    ResumeAdmission,
    /// Close the admission gate at the pause boundary and flush admitted media.
    CloseAdmission,
    /// Close both inputs and drain any admitted data. Settle any outstanding reservation too.
    Stop,
    Finalize,
    /// Quiesce workers, settle any reservation, and delete through the durable discard path.
    Discard,
    /// Quiesce workers and settle any reservation. Delete only after verifying on disk that no
    /// media fragment was written. Report a failure preserving the take if it contains media.
    DiscardEmpty,
    /// End work while preserving the acknowledged prefix and any reservation.
    Quiesce,
    /// Exit after the verified picker loss leaves a failed, unaccepted attempt without an owner.
    Exit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkerEvent {
    TargetReady,
    /// The recording reservation and creation event have been flushed.
    Reserved(CaptureId),
    ReservationFailed(Reason),
    /// Setup and countdown are complete. Admission is still closed until `StartAdmission`.
    StartReady,
    Progress {
        elapsed_100ns: u64,
        dropped_frames: u64,
    },
    Flushed(DurableProgress),
    /// Both inputs have drained and the last media fragment has been flushed.
    /// The corresponding `Flushed` progress message may still be in transit.
    Drained,
    /// Admission is closed and the worker drained without writing a media sample.
    DrainedEmpty,
    /// A playable final file was verified and published.
    Published,
    /// The clip is saved but its library index entry needs recovery.
    PublishedPending {
        end_100ns: u64,
    },
    /// The discard transaction completed, including an empty take found during finalization.
    /// The `Reserved` notification might still be in transit.
    Discarded,
    /// The discard transaction itself failed and may be retried.
    DiscardFailed(Reason),
    /// A playable prefix was published after the recorder failed.
    PrefixKept {
        end_100ns: u64,
    },
    Warning(Option<Reason>),
    Failed(Reason),
    /// Free space fell below the floor. Ends the recording normally with a notice; file kept.
    DiskLow {
        free_bytes: u64,
    },
    /// The capture target changed or closed. Stops the recording and keeps the prefix.
    TargetClosed,
    HdrModeChanged,
    /// The window became minimized, hidden or cloaked. Requires an explicit Resume.
    TargetMinimized,
    /// Stop and keep the take after the controls grace period expires.
    ControlsUnavailableStop,
    /// Recent sound level in percent. Values above 100 are clamped. The worker rate-limits to a
    /// few updates per second and the owner coalesces pushes to clients.
    SoundLevel(Option<u8>),
    /// Requested sound is unavailable or incomplete. Video can still be kept.
    SoundWarning(String),
    VideoWarning(String),
    SoundApplication(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Client {
    Tray,
    /// The caller has verified picker exit by its process identity.
    Picker(AttemptId),
}

#[derive(Clone, Copy)]
enum Completion {
    Drained,
    Discarded,
}

/// One attempt in one recorder lifetime. Only the latest mutation per client incarnation is
/// retained. The owner applies commands from different clients in arrival order.
pub struct Recorder {
    status: Status,
    initial_monitor: Option<u64>,
    armed_application: Option<ApplicationIdentity>,
    application: Option<ApplicationIdentity>,
    target: Option<Target>,
    options: Option<Options>,
    target_ready: bool,
    admission_started: bool,
    picker_exited: bool,
    reservation_pending: bool,
    pending_completion: Option<Completion>,
    requests: BTreeMap<(u64, u128), (Request, Result<(), ControlError>)>,
}

impl Recorder {
    pub fn new(session: SessionToken) -> Self {
        Self {
            status: Status {
                session,
                sequence: 0,
                selection: None,
                phase: Phase::Idle,
                desired: None,
                capture_id: None,
                elapsed_100ns: 0,
                durable: DurableProgress::default(),
                dropped_frames: 0,
                discard_confirmation: None,
                reason: None,
                kept_100ns: None,
                sound_level: None,
                controls_unavailable: false,
                sound_warning: None,
                video_warning: None,
                sound_application: None,
            },
            initial_monitor: None,
            armed_application: None,
            application: None,
            target: None,
            options: None,
            target_ready: false,
            admission_started: false,
            picker_exited: false,
            reservation_pending: false,
            pending_completion: None,
            requests: BTreeMap::new(),
        }
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    /// The accepted recording options, if a take has been accepted.
    pub fn options(&self) -> Option<Options> {
        self.options
    }

    pub fn application(&self) -> Option<&ApplicationIdentity> {
        self.application.as_ref()
    }

    /// The current target, including retargets accepted by the state machine.
    pub fn target(&self) -> Option<Target> {
        self.target
    }

    /// Replay the latest mutation's result with a fresh snapshot. Older mutations are refused so
    /// a delayed pause retry cannot undo a subsequent resume. Retries have no effect to dispatch.
    pub fn request(&mut self, request: Request) -> (Reply, Option<Effect>) {
        self.request_with(request, |_, _| Ok(()))
    }

    /// Applies a host capability check after request identity and replay checks.
    pub fn request_with(
        &mut self,
        request: Request,
        validate: impl FnOnce(&Command, &Status) -> Result<(), ControlError>,
    ) -> (Reply, Option<Effect>) {
        let id = request.id;
        let (result, effect) = self.apply_request(request, validate);
        (
            Reply {
                request: id,
                result,
                status: self.status.clone(),
            },
            effect,
        )
    }

    fn apply_request(
        &mut self,
        request: Request,
        validate: impl FnOnce(&Command, &Status) -> Result<(), ControlError>,
    ) -> (Result<(), ControlError>, Option<Effect>) {
        if request.session.is_none() && request.command == Command::Unsupported {
            return (Err(ControlError::Unsupported), None);
        }
        if request.session != Some(self.status.session)
            && !(request.session.is_none()
                && matches!(request.command, Command::Snapshot | Command::Watch))
        {
            return (Err(ControlError::WrongSession), None);
        }
        if matches!(request.command, Command::Snapshot | Command::Watch) {
            return (Ok(()), None);
        }
        let client_session = (request.id.client, request.id.session_nonce);
        let last = self.requests.get(&client_session);
        if last.is_some_and(|(previous, _)| request.id.sequence < previous.id.sequence) {
            return (Err(ControlError::StaleRequest), None);
        }
        match request.command {
            Command::Unsupported => return (Err(ControlError::Unsupported), None),
            Command::Malformed => return (Err(ControlError::MalformedRequest), None),
            _ => {}
        }
        if let Some((previous, result)) = last
            && request.id.sequence == previous.id.sequence
        {
            return if request == *previous {
                (result.clone(), None)
            } else {
                (Err(ControlError::ConflictingRequest), None)
            };
        }
        let previous = self.status.clone();
        let (result, effect) = match validate(&request.command, &self.status)
            .and_then(|()| self.command(request.command.clone()))
        {
            Ok(effect) => (Ok(()), effect),
            Err(error) => (Err(error), None),
        };
        self.sequence_after(previous);
        self.requests
            .insert(client_session, (request, result.clone()));
        (result, effect)
    }

    /// The picker that owns this attempt disconnected, exited, or timed out.
    pub fn client_lost(&mut self, client: Client) -> Option<Effect> {
        let Client::Picker(attempt) = client else {
            return None;
        };
        if self.status.selection.map(|selection| selection.attempt) != Some(attempt)
            || self.picker_exited
        {
            return None;
        }
        self.picker_exited = true;
        match self.status.phase {
            Phase::Arming | Phase::Armed => {
                self.status.phase = Phase::Cancelled;
                self.status.sequence += 1;
                Some(Effect::CancelTarget)
            }
            Phase::Failed if self.options.is_none() => Some(Effect::Exit),
            _ => None,
        }
    }

    pub fn worker(
        &mut self,
        selection: Selection,
        event: WorkerEvent,
    ) -> Result<Option<Effect>, ControlError> {
        self.check_selection(selection)?;
        let previous = self.status.clone();
        let transition = self.worker_event(event);
        self.sequence_after(previous);
        transition
    }

    fn sequence_after(&mut self, previous: Status) {
        if !matches!(
            self.status.phase,
            Phase::Starting | Phase::Running | Phase::Paused
        ) {
            self.status.sound_level = None;
        }
        if self.status != previous {
            self.status.sequence += 1;
        }
    }

    fn check_selection(&self, selection: Selection) -> Result<(), ControlError> {
        if self.status.selection == Some(selection) {
            Ok(())
        } else {
            Err(ControlError::StaleSelection)
        }
    }

    fn arm(
        &mut self,
        attempt: AttemptId,
        monitor: u64,
        application: Option<ApplicationIdentity>,
    ) -> Result<Option<Effect>, ControlError> {
        use ControlError::{IllegalTransition, InvalidOptions, InvalidTarget};
        use Phase::Idle;
        if self
            .status
            .selection
            .is_some_and(|selection| selection.attempt == attempt)
            && self.initial_monitor == Some(monitor)
            && self.armed_application == application
        {
            return Ok(None);
        }
        if self.status.phase != Idle {
            return Err(IllegalTransition);
        }
        if monitor == 0 {
            return Err(InvalidTarget);
        }
        if application.as_ref().is_some_and(|app| !app.valid()) {
            return Err(InvalidOptions);
        }
        self.armed_application = application;
        self.initial_monitor = Some(monitor);
        Ok(Some(self.select(
            Selection {
                attempt,
                generation: 1,
            },
            Target::Display(monitor),
        )))
    }

    fn accept(
        &mut self,
        selection: Selection,
        options: Options,
        executable: Option<String>,
    ) -> Result<Option<Effect>, ControlError> {
        use ControlError::{IllegalTransition, InvalidOptions};
        use Phase::{Armed, Arming, Starting};
        self.check_selection(selection)?;
        let application = match (options.sound, executable) {
            (Sound::Application(process), Some(executable)) => {
                let application = ApplicationIdentity {
                    process,
                    executable,
                };
                if !application.valid() {
                    return Err(InvalidOptions);
                }
                Some(application)
            }
            (Sound::Application(process), None) => {
                if let Some(application) = self
                    .armed_application
                    .as_ref()
                    .filter(|app| app.process == process)
                {
                    Some(application.clone())
                } else if matches!(self.target, Some(Target::Window { process: owner, .. }) if owner == process)
                {
                    None // Resolve the executable from the verified window process handle.
                } else {
                    return Err(InvalidOptions);
                }
            }
            (Sound::RegionApplication, None)
                if matches!(self.target, Some(Target::Region { .. })) =>
            {
                None
            }
            (Sound::RegionApplication, _) | (_, Some(_)) => return Err(InvalidOptions),
            (_, None) => None,
        };
        if self.options == Some(options) && self.application == application {
            return Ok(None);
        }
        if !matches!(self.status.phase, Arming | Armed) {
            return Err(IllegalTransition);
        }
        options.validate_for(matches!(self.target, Some(Target::Window { .. })))?;
        self.options = Some(options);
        self.status.video_warning = None;
        self.application = application;
        self.reservation_pending = true;
        self.status.phase = Starting;
        self.status.desired = Some(DesiredState::Running);
        Ok(Some(Effect::Reserve {
            target: self.target.expect("selected target"),
            options,
        }))
    }

    fn command(&mut self, command: Command) -> Result<Option<Effect>, ControlError> {
        use Command::*;
        use ControlError::{
            ConfirmationMismatch, IllegalTransition, InvalidTarget, StaleSelection,
        };
        use Phase::*;

        match command {
            Unsupported => Err(ControlError::Unsupported),
            Malformed => Err(ControlError::MalformedRequest),
            Snapshot | Watch | CheckLibrary { .. } => Ok(None),
            Arm { attempt, monitor } => self.arm(attempt, monitor, None),
            ArmApplication {
                attempt,
                monitor,
                application,
            } => self.arm(attempt, monitor, Some(application)),
            Retarget { selection, target } => {
                let current = self.status.selection.ok_or(IllegalTransition)?;
                if selection.attempt != current.attempt || selection.generation < current.generation
                {
                    return Err(StaleSelection);
                }
                if selection == current && self.target == Some(target) {
                    return Ok(None);
                }
                if selection == current || !matches!(self.status.phase, Arming | Armed) {
                    return Err(IllegalTransition);
                }
                let valid = match target {
                    Target::Display(display) => display != 0,
                    Target::Region { display, rect } => display != 0 && !rect.is_empty(),
                    Target::Window { handle, process } => handle != 0 && process.pid != 0,
                };
                if !valid {
                    return Err(InvalidTarget);
                }
                Ok(Some(self.select(selection, target)))
            }
            Accept { selection, options } => self.accept(selection, options, None),
            AcceptApplication {
                selection,
                options,
                executable,
            } => self.accept(selection, options, Some(executable)),
            Cancel { attempt } => {
                if self.status.selection.map(|selection| selection.attempt) != Some(attempt) {
                    return Err(StaleSelection);
                }
                match self.status.phase {
                    Arming | Armed => {
                        self.status.phase = Cancelled;
                        Ok(Some(Effect::CancelTarget))
                    }
                    Starting if self.status.durable.fragments == 0 => {
                        Ok(Some(self.begin_discard(Effect::DiscardEmpty)))
                    }
                    Cancelled => Ok(None),
                    _ => Err(IllegalTransition),
                }
            }
            StopSelection { selection } => {
                self.check_selection(selection)?;
                if matches!(self.status.phase, Arming | Armed) {
                    self.status.phase = Cancelled;
                    Ok(Some(Effect::CancelTarget))
                } else {
                    self.set_desired(DesiredState::Stopped)
                }
            }
            SetDesired { selection, desired } => {
                self.check_selection(selection)?;
                if self.status.discard_confirmation.is_some()
                    && matches!(desired, DesiredState::Running | DesiredState::Paused)
                {
                    return Err(IllegalTransition);
                }
                self.set_desired(desired)
            }
            RequestDiscard { selection } => {
                self.check_selection(selection)?;
                match self.status.phase {
                    Starting | Running | Paused | Stopping | Finalizing => {}
                    Failed if self.status.capture_id.is_some() => {}
                    _ => return Err(IllegalTransition),
                }
                self.status
                    .discard_confirmation
                    .get_or_insert(self.status.sequence + 1);
                Ok(None)
            }
            AnswerDiscard {
                selection,
                confirmation,
                confirm,
            } => {
                self.check_selection(selection)?;
                if self.status.discard_confirmation != Some(confirmation) {
                    return Err(ConfirmationMismatch);
                }
                if confirm {
                    return Ok(Some(self.begin_discard(Effect::Discard)));
                }
                self.status.discard_confirmation = None;
                Ok(None)
            }
        }
    }

    fn select(&mut self, selection: Selection, target: Target) -> Effect {
        self.status.selection = Some(selection);
        self.status.phase = Phase::Arming;
        self.target = Some(target);
        self.target_ready = false;
        Effect::PrepareTarget(target)
    }

    fn set_desired(&mut self, desired: DesiredState) -> Result<Option<Effect>, ControlError> {
        use DesiredState::*;

        let effect = match (self.status.phase, &desired) {
            (_, Unknown(_)) => return Err(ControlError::Unsupported),
            (Phase::Starting | Phase::Running | Phase::Paused, Stopped) => {
                self.status.phase = Phase::Stopping;
                Some(Effect::Stop)
            }
            (Phase::Starting, Running | Paused)
            | (Phase::Running, Running)
            | (Phase::Paused, Paused)
            | (Phase::Stopping | Phase::Finalizing | Phase::Finished, Stopped) => None,
            (Phase::Failed, Stopped) if self.options.is_some() => None,
            (Phase::Running, Paused) => {
                self.status.phase = Phase::Paused;
                Some(Effect::CloseAdmission)
            }
            (Phase::Paused, Running) => Some(self.open_admission()),
            _ => return Err(ControlError::IllegalTransition),
        };
        // An explicit request that leaves the auto-pause retires its notice.
        if matches!(desired, Running | Stopped)
            && self.status.reason == Some(Reason::TargetMinimized)
        {
            self.status.reason = None;
        }
        self.status.desired = Some(desired);
        Ok(effect)
    }

    fn open_admission(&mut self) -> Effect {
        self.status.phase = Phase::Running;
        if self.admission_started {
            Effect::ResumeAdmission
        } else {
            self.admission_started = true;
            Effect::StartAdmission
        }
    }

    fn begin_discard(&mut self, effect: Effect) -> Effect {
        if self.status.reason == Some(Reason::TargetMinimized) {
            self.status.reason = None;
        }
        self.pending_completion = None;
        self.status.discard_confirmation = None;
        self.status.phase = Phase::Discarding;
        self.status.desired = Some(DesiredState::Stopped);
        effect
    }

    fn worker_event(&mut self, event: WorkerEvent) -> Result<Option<Effect>, ControlError> {
        use ControlError::{IllegalTransition, InvalidProgress};
        use WorkerEvent::*;

        let phase = self.status.phase;
        match event {
            TargetReady if matches!(phase, Phase::Arming | Phase::Armed | Phase::Starting) => {
                if self.target_ready {
                    return Ok(None);
                }
                self.target_ready = true;
                if phase == Phase::Arming {
                    self.status.phase = Phase::Armed;
                }
                Ok(self.prepare_media())
            }
            Reserved(id) if self.reservation_pending => {
                self.reservation_pending = false;
                self.status.capture_id = Some(id);
                if let Some(completion) = self.pending_completion.take() {
                    return Ok(self.complete(completion));
                }
                Ok(self.prepare_media())
            }
            ReservationFailed(reason) if self.reservation_pending => {
                self.reservation_pending = false;
                if matches!(phase, Phase::Discarding | Phase::Failed) {
                    self.status.reason.get_or_insert(reason);
                    let completion = self.pending_completion.take();
                    return Ok(completion.and_then(|completion| self.complete(completion)));
                }
                Ok(Some(self.fail(reason)))
            }
            StartReady
                if phase == Phase::Starting
                    && self.target_ready
                    && self.status.capture_id.is_some() =>
            {
                if self.status.desired == Some(DesiredState::Paused) {
                    self.status.phase = Phase::Paused;
                    return Ok(None);
                }
                Ok(Some(self.open_admission()))
            }
            Progress {
                elapsed_100ns,
                dropped_frames,
            } if matches!(
                phase,
                Phase::Running
                    | Phase::Paused
                    | Phase::Stopping
                    | Phase::Finalizing
                    | Phase::Finished
            ) && self.status.capture_id.is_some() =>
            {
                self.status.elapsed_100ns = self.status.elapsed_100ns.max(elapsed_100ns);
                self.status.dropped_frames = self.status.dropped_frames.max(dropped_frames);
                Ok(None)
            }
            Flushed(progress)
                if matches!(
                    phase,
                    Phase::Starting
                        | Phase::Running
                        | Phase::Paused
                        | Phase::Stopping
                        | Phase::Finalizing
                        | Phase::Finished
                        | Phase::Discarding
                        | Phase::Failed
                ) && self.status.capture_id.is_some() =>
            {
                let previous = self.status.durable;
                if progress.end_100ns < previous.end_100ns
                    || progress.bytes < previous.bytes
                    || progress.fragments < previous.fragments
                    || (progress.fragments == 0 && progress.end_100ns != 0)
                    || (progress.fragments > previous.fragments && progress.bytes == previous.bytes)
                    || (progress.end_100ns > previous.end_100ns
                        && progress.fragments == previous.fragments)
                {
                    return Err(InvalidProgress);
                }
                self.status.durable = progress;
                self.status.elapsed_100ns = self.status.elapsed_100ns.max(progress.end_100ns);
                Ok(None)
            }
            Drained if phase == Phase::Stopping => Ok(self.complete(Completion::Drained)),
            DrainedEmpty if phase == Phase::Stopping => {
                Ok(Some(self.begin_discard(Effect::DiscardEmpty)))
            }
            PrefixKept { end_100ns }
                if phase == Phase::Failed && self.status.capture_id.is_some() && end_100ns > 0 =>
            {
                self.status.kept_100ns = Some(end_100ns);
                Ok(None)
            }
            event @ (Published | PublishedPending { .. }) if phase == Phase::Finalizing => {
                if let PublishedPending { end_100ns } = event {
                    self.status.kept_100ns = Some(end_100ns);
                }
                self.status.phase = Phase::Finished;
                self.status.discard_confirmation = None;
                Ok(None)
            }
            Discarded if matches!(phase, Phase::Discarding | Phase::Finalizing) => {
                Ok(self.complete(Completion::Discarded))
            }
            DiscardFailed(reason) if phase == Phase::Discarding => {
                let reason = match reason {
                    Reason::Diagnostic {
                        operation,
                        detail,
                        code,
                    } => Reason::DiscardFailed {
                        operation,
                        detail,
                        code,
                    },
                    _ => reason,
                };
                Ok(Some(self.fail(reason)))
            }
            Failed(reason) if phase == Phase::Discarding => {
                // A queued media failure does not settle the outstanding discard.
                self.status.reason = Some(reason);
                Ok(None)
            }
            DiskLow { free_bytes } if is_active(phase) => {
                Ok(Some(self.stop_with(Reason::DiskLow { free_bytes })))
            }
            TargetClosed if is_active(phase) => Ok(Some(self.stop_with(Reason::TargetClosed))),
            HdrModeChanged if is_active(phase) => Ok(Some(self.stop_with(Reason::HdrModeChanged))),
            ControlsUnavailableStop if is_active(phase) => {
                Ok(Some(self.stop_with(Reason::ControlsUnavailable)))
            }
            TargetMinimized if matches!(phase, Phase::Starting | Phase::Running) => {
                if phase == Phase::Starting && self.status.desired == Some(DesiredState::Paused) {
                    return Ok(None);
                }
                self.status.desired = Some(DesiredState::Paused);
                // Replaces a diagnostic warning, but never a stop notice.
                if !self
                    .status
                    .reason
                    .as_ref()
                    .is_some_and(Reason::is_stop_notice)
                {
                    self.status.reason = Some(Reason::TargetMinimized);
                }
                if phase == Phase::Running {
                    self.status.phase = Phase::Paused;
                    return Ok(Some(Effect::CloseAdmission));
                }
                Ok(None)
            }
            VideoWarning(detail) if self.options.is_some() => {
                let warning = self.status.video_warning.get_or_insert_with(String::new);
                if !warning.split(" | ").any(|old| old == detail) {
                    if !warning.is_empty() {
                        warning.push_str(" | ");
                    }
                    warning.push_str(&detail);
                }
                Ok(None)
            }
            SoundApplication(name) if self.options.is_some() => {
                self.status.sound_application = Some(name);
                Ok(None)
            }
            SoundWarning(detail) if self.options.is_some() => {
                self.status.sound_level = None;
                self.status.sound_warning = Some(detail);
                Ok(None)
            }
            SoundLevel(level)
                if matches!(phase, Phase::Starting | Phase::Running | Phase::Paused)
                    && self
                        .options
                        .is_some_and(|options| options.sound != Sound::Off) =>
            {
                self.status.sound_level = level.map(|level| level.min(100));
                Ok(None)
            }
            DiskLow { .. }
            | TargetClosed
            | HdrModeChanged
            | TargetMinimized
            | ControlsUnavailableStop
            | SoundLevel(_)
                if self.options.is_some() =>
            {
                // Late events racing a stop, a discard, a failure or an earlier pause, and levels
                // for a recording without sound, change nothing.
                Ok(None)
            }
            Warning(reason)
                if matches!(
                    phase,
                    Phase::Starting
                        | Phase::Running
                        | Phase::Paused
                        | Phase::Stopping
                        | Phase::Finalizing
                ) =>
            {
                let controls_failure = matches!(&reason, Some(Reason::Diagnostic { operation, .. }) if operation == "recording controls");
                if controls_failure {
                    self.status.controls_unavailable = true;
                }
                // A warning update never erases a typed notice the user has yet to see.
                let current = self.status.reason.as_ref();
                if !current.is_some_and(Reason::is_notice) {
                    self.status.reason = reason;
                }
                Ok(None)
            }
            Failed(Reason::Diagnostic {
                operation, detail, ..
            }) if phase == Phase::Failed && self.status.capture_id.is_some() => {
                if let Some(Reason::Diagnostic { detail: first, .. }) = &mut self.status.reason
                    && !first.contains(&detail)
                {
                    first.push_str(&format!("\n{operation}: {detail}"));
                }
                Ok(None)
            }
            Failed(reason)
                if matches!(
                    phase,
                    Phase::Arming
                        | Phase::Armed
                        | Phase::Starting
                        | Phase::Running
                        | Phase::Paused
                        | Phase::Stopping
                        | Phase::Finalizing
                ) =>
            {
                Ok(Some(self.fail(reason)))
            }
            _ => Err(IllegalTransition),
        }
    }

    fn complete(&mut self, completion: Completion) -> Option<Effect> {
        if self.reservation_pending {
            self.pending_completion = Some(completion);
            return None;
        }
        match completion {
            Completion::Drained => {
                self.status.phase = Phase::Finalizing;
                Some(Effect::Finalize)
            }
            Completion::Discarded => {
                self.status.phase = Phase::Discarded;
                self.status.discard_confirmation = None;
                self.status.kept_100ns = None;
                None
            }
        }
    }

    fn prepare_media(&self) -> Option<Effect> {
        if self.status.phase == Phase::Starting
            && self.target_ready
            && self.status.capture_id.is_some()
        {
            return self.options.map(Effect::PrepareMedia);
        }
        None
    }

    fn stop_with(&mut self, reason: Reason) -> Effect {
        self.status.reason = Some(reason);
        self.status.phase = Phase::Stopping;
        self.status.desired = Some(DesiredState::Stopped);
        Effect::Stop
    }

    fn fail(&mut self, reason: Reason) -> Effect {
        self.pending_completion = None;
        self.status.phase = Phase::Failed;
        self.status.reason = Some(reason);
        self.status.desired = self.options.map(|_| DesiredState::Stopped);
        self.status.discard_confirmation = None;
        Effect::Quiesce
    }
}

fn is_active(phase: Phase) -> bool {
    matches!(phase, Phase::Starting | Phase::Running | Phase::Paused)
}

#[cfg(test)]
#[path = "recording_tests.rs"]
mod tests;
