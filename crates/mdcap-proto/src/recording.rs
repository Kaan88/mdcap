//! Recording commands, acknowledgements and snapshots for the recorder endpoint.
//! Each frame is one escaped v1 line. The standby screenshot endpoint has its own messages.

use std::fmt::{self, Display, Write};
use std::str::FromStr;

use mdcap_model::{
    geom::Rect,
    ids::CaptureId,
    recording::{Effect, Recorder},
};

pub use mdcap_model::recording::{
    ApplicationIdentity, AttemptId, Codec, Command, ControlError, DesiredState, DurableProgress,
    FrameRate, Options, Phase, ProcessIdentity, Reason, Reply, Request, RequestId, Selection,
    SessionToken, Sound, Status, Target,
};

use super::{
    ProtoError, VERSION, escape, field_at, open, strip_ending, unescape_field, whole_number, word,
};

/// What a client shows for `Status.sound_warning`: a headline, and the recorder's own
/// text when it adds something for the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoundNotice {
    pub text: String,
    pub detail: Option<String>,
}

/// The notice for a sound warning, whatever the sound's source. The tray's sound-notice
/// mapper should return exactly this, so its headline names the source that was lost.
pub fn sound_notice(warning: &str) -> SoundNotice {
    use mdcap_model::recording::DEVICE_SOUND_WARNING;
    if warning == DEVICE_SOUND_WARNING {
        return SoundNotice {
            text: warning.into(),
            detail: None,
        };
    }
    SoundNotice {
        text: application_sound_notice(warning)
            .unwrap_or("System sound is missing or incomplete in this recording.")
            .into(),
        detail: Some(warning.into()),
    }
}

/// The headline for an application sound warning, or `None` for any other warning.
pub fn application_sound_notice(warning: &str) -> Option<&'static str> {
    use mdcap_model::recording::{
        APPLICATION_SOUND_EXITED, APPLICATION_SOUND_INTERRUPTED, APPLICATION_SOUND_LATE,
        APPLICATION_SOUND_PENDING, APPLICATION_SOUND_UNAVAILABLE, APPLICATION_SOUND_UNTIMED,
    };
    [
        (
            APPLICATION_SOUND_EXITED,
            "The selected application exited. Its audio is silent.",
        ),
        (
            APPLICATION_SOUND_UNAVAILABLE,
            "Application audio is unavailable. Its track is silent.",
        ),
        (
            APPLICATION_SOUND_PENDING,
            "Application audio is still opening.",
        ),
        (APPLICATION_SOUND_LATE, "Application audio started late."),
        (
            APPLICATION_SOUND_INTERRUPTED,
            "Application audio was interrupted. Some of it is silent.",
        ),
        (
            APPLICATION_SOUND_UNTIMED,
            "Application audio is incomplete in this recording.",
        ),
    ]
    .into_iter()
    .find_map(|(prefix, text)| warning.starts_with(prefix).then_some(text))
}

/// Maximum UTF-8 byte length of a recorder frame, including its required line ending.
/// The transport should apply the same bound while accumulating bytes.
pub const MAX_FRAME_BYTES: usize = 8 * 1024;

/// The recorder's singleton mutex and control pipe names, shared by recorder and tray.
///
/// The mutex lives in the session's `Local\` namespace and marks a live recorder; it is not the
/// recovery lease (the marker lock is). Both names carry the user's SID string, and the
/// machine-wide pipe name also carries the session id. Characters outside `[A-Za-z0-9_-]` become `_`.
pub fn recorder_names(user_sid: &str, session: u32, instance: Option<&str>) -> (String, String) {
    let suffix = instance.map_or_else(String::new, |instance| format!("-{}", name_part(instance)));
    let user = name_part(user_sid);
    (
        format!(r"Local\mdcap-recorder-{user}{suffix}"),
        format!(r"\\.\pipe\mdcap-recorder-{user}-{session}{suffix}"),
    )
}

fn name_part(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrameError {
    TooLong,
    MissingTerminator,
    MultipleLines,
    InvalidUtf8,
    Protocol(ProtoError),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLong => write!(f, "the recorder frame exceeds {MAX_FRAME_BYTES} bytes"),
            Self::MissingTerminator => f.write_str("the recorder frame must end with a newline"),
            Self::MultipleLines => {
                f.write_str("the recorder frame contains an unescaped line break")
            }
            Self::InvalidUtf8 => f.write_str("the recorder frame is not valid UTF-8"),
            Self::Protocol(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for FrameError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Protocol(error) => Some(error),
            _ => None,
        }
    }
}

impl From<ProtoError> for FrameError {
    fn from(error: ProtoError) -> Self {
        Self::Protocol(error)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestDecodeError {
    Uncorrelated(FrameError),
    InvalidSession(RequestId),
}

impl fmt::Display for RequestDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Uncorrelated(error) => error.fmt(f),
            Self::InvalidSession(_) => unrecognized("session").fmt(f),
        }
    }
}

impl std::error::Error for RequestDecodeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Uncorrelated(error) => Some(error),
            Self::InvalidSession(_) => None,
        }
    }
}

/// Dispatch a request frame and produce a response even when the request cannot be read.
pub fn handle_request(recorder: &mut Recorder, frame: &[u8]) -> (FromRecorder, Option<Effect>) {
    handle_request_with(recorder, frame, |_, _| Ok(()))
}

pub fn handle_request_with(
    recorder: &mut Recorder,
    frame: &[u8],
    validate: impl FnOnce(&Command, &Status) -> Result<(), ControlError>,
) -> (FromRecorder, Option<Effect>) {
    let decoded = if frame.len() > MAX_FRAME_BYTES {
        Err(RequestDecodeError::Uncorrelated(FrameError::TooLong))
    } else {
        str::from_utf8(frame)
            .map_err(|_| RequestDecodeError::Uncorrelated(FrameError::InvalidUtf8))
            .and_then(decode_request)
    };
    match decoded {
        Ok(request) => {
            let (reply, effect) = recorder.request_with(request, validate);
            (FromRecorder::Reply(reply), effect)
        }
        Err(RequestDecodeError::InvalidSession(request)) => (
            FromRecorder::Reply(Reply {
                request,
                result: Err(ControlError::MalformedRequest),
                status: recorder.status().clone(),
            }),
            None,
        ),
        Err(RequestDecodeError::Uncorrelated(error)) => {
            (FromRecorder::ProtocolError(error.to_string()), None)
        }
    }
}

pub fn encode_request(request: &Request) -> Result<String, FrameError> {
    let mut line = Line::new("record-command");
    line.optional(request.session.map(|session| session.0));
    line.request_id(request.id);
    match request.command {
        Command::Unsupported => line.field("unsupported"),
        Command::Malformed => {}
        Command::Snapshot => line.field("snapshot"),
        Command::Watch => line.field("watch"),
        Command::CheckLibrary { ref identity } => {
            line.field("check-library");
            line.token("library_identity", identity)?;
        }
        Command::Arm { attempt, monitor } => {
            line.field("arm");
            line.field(attempt.0);
            line.field(monitor);
        }
        Command::ArmApplication {
            attempt,
            monitor,
            ref application,
        } => {
            line.field("arm-application");
            line.field(attempt.0);
            line.field(monitor);
            line.process(application.process);
            line.field(escape(&application.executable));
        }
        Command::Retarget { selection, target } => {
            line.field("retarget");
            line.selection(selection);
            line.target(target);
        }
        Command::Accept { selection, options } => {
            line.field("accept");
            line.selection(selection);
            line.options(options);
        }
        Command::AcceptApplication {
            selection,
            options,
            ref executable,
        } => {
            line.field("accept-application");
            line.selection(selection);
            line.options(options);
            line.field(escape(executable));
        }
        Command::Cancel { attempt } => {
            line.field("cancel");
            line.field(attempt.0);
        }
        Command::StopSelection { selection } => {
            line.field("stop-selection");
            line.selection(selection);
        }
        Command::SetDesired {
            selection,
            ref desired,
        } => {
            line.field("set-desired");
            line.selection(selection);
            line.desired(desired)?;
        }
        Command::RequestDiscard { selection } => {
            line.field("request-discard");
            line.selection(selection);
        }
        Command::AnswerDiscard {
            selection,
            confirmation,
            confirm,
        } => {
            line.field("answer-discard");
            line.selection(selection);
            line.field(confirmation);
            line.field(u8::from(confirm));
        }
    }
    line.finish()
}

/// A malformed command with a readable envelope is represented by `Command::Malformed`.
pub fn decode_request(line: &str) -> Result<Request, RequestDecodeError> {
    let fields = request_fields(line).map_err(RequestDecodeError::Uncorrelated)?;
    // Read the ID before interpreting the session token that precedes it on the wire.
    let mut body = Fields(fields.get(2..).unwrap_or_default());
    let id = body
        .request_id()
        .map_err(|error| RequestDecodeError::Uncorrelated(error.into()))?;
    let session = Fields(&fields[1..2])
        .optional("session", str::parse)
        .map_err(|_| RequestDecodeError::InvalidSession(id))?
        .map(SessionToken);
    let command = body.command().unwrap_or(Command::Malformed);
    Ok(Request {
        session,
        id,
        command,
    })
}

fn request_fields(line: &str) -> Result<Vec<&str>, FrameError> {
    let fields = frame_fields(line)?;
    match word(&fields)? {
        "record-command" => Ok(fields),
        other => Err(ProtoError::UnknownMessage(other.into()).into()),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FromRecorder {
    Reply(Reply),
    Status(Status),
    /// A frame rejected before a request ID could be recovered.
    ProtocolError(String),
}

impl FromRecorder {
    pub fn encode(&self) -> Result<String, FrameError> {
        let (mut line, status) = match self {
            Self::Reply(reply) => {
                let mut line = Line::new("record-reply");
                line.request_id(reply.request);
                match &reply.result {
                    Ok(()) => line.field("ok"),
                    Err(ControlError::Unknown(raw)) => line.unknown_token(
                        "result",
                        raw,
                        raw == "ok" || ControlError::parse(raw).is_some(),
                    )?,
                    Err(error) => line.field(error.word()),
                }
                (line, &reply.status)
            }
            Self::Status(status) => (Line::new("record-status"), status),
            Self::ProtocolError(detail) => {
                let mut line = Line::new("record-protocol-error");
                let (detail, _) = escaped_prefix(detail, MAX_FRAME_BYTES - line.0.len() - 2);
                line.field(escape(detail));
                return line.finish();
            }
        };
        line.status(status)?;
        line.finish()
    }

    pub fn decode(line: &str) -> Result<Self, FrameError> {
        let fields = frame_fields(line)?;
        let message = word(&fields)?;
        let mut body = Fields(&fields[1..]);
        match message {
            "record-reply" => {
                let request = body.request_id()?;
                let result = match body.required_word("result")? {
                    "ok" => Ok(()),
                    error => Err(ControlError::parse(error)
                        .unwrap_or_else(|| ControlError::Unknown(error.into()))),
                };
                Ok(Self::Reply(Reply {
                    request,
                    result,
                    status: body.status()?,
                }))
            }
            "record-status" => Ok(Self::Status(body.status()?)),
            "record-protocol-error" => Ok(Self::ProtocolError(body.text("detail")?)),
            other => Err(ProtoError::UnknownMessage(other.into()).into()),
        }
    }
}

fn frame_fields(line: &str) -> Result<Vec<&str>, FrameError> {
    if line.len() > MAX_FRAME_BYTES {
        return Err(FrameError::TooLong);
    }
    if !line.ends_with('\n') {
        return Err(FrameError::MissingTerminator);
    }
    if strip_ending(line).contains(['\n', '\r']) {
        return Err(FrameError::MultipleLines);
    }
    Ok(open(line)?)
}

struct Line(String);

impl Line {
    fn new(message: &str) -> Self {
        Self(format!("{VERSION}\t{message}"))
    }

    fn field(&mut self, value: impl Display) {
        write!(self.0, "\t{value}").expect("writing to a String");
    }

    fn token(&mut self, field: &'static str, value: &str) -> Result<(), FrameError> {
        if self.0.len() + value.len() + 2 > MAX_FRAME_BYTES {
            return Err(FrameError::TooLong);
        }
        if value.contains(['\t', '\r', '\n']) {
            return Err(ProtoError::BadField {
                message: "contains a field or line separator",
                field,
            }
            .into());
        }
        self.field(value);
        Ok(())
    }

    fn unknown_token(
        &mut self,
        field: &'static str,
        value: &str,
        reserved_or_known: bool,
    ) -> Result<(), FrameError> {
        if matches!(value, "" | "-") || reserved_or_known {
            return Err(ProtoError::BadField {
                message: "must be an unknown word",
                field,
            }
            .into());
        }
        self.token(field, value)
    }

    fn desired(&mut self, desired: &DesiredState) -> Result<(), FrameError> {
        match desired {
            DesiredState::Unknown(raw) => {
                self.unknown_token("desired", raw, DesiredState::parse(raw).is_some())
            }
            _ => {
                self.field(desired.word());
                Ok(())
            }
        }
    }

    fn optional(&mut self, value: Option<impl Display>) {
        match value {
            Some(value) => self.field(value),
            None => self.field("-"),
        }
    }

    fn request_id(&mut self, id: RequestId) {
        self.field(id.client);
        self.field(id.session_nonce);
        self.field(id.sequence);
    }

    fn selection(&mut self, selection: Selection) {
        self.field(selection.attempt.0);
        self.field(selection.generation);
    }

    fn process(&mut self, process: ProcessIdentity) {
        self.field(process.pid);
        self.field(process.created_at);
    }

    fn target(&mut self, target: Target) {
        match target {
            Target::Display(display) => {
                self.field("display");
                self.field(display);
            }
            Target::Region { display, rect } => {
                self.field("region");
                self.field(display);
                for value in [rect.x, rect.y, rect.w, rect.h] {
                    self.field(value);
                }
            }
            Target::Window { handle, process } => {
                self.field("window");
                self.field(handle);
                self.process(process);
            }
        }
    }

    fn options(&mut self, options: Options) {
        self.field(options.codec.word());
        self.field(options.frame_rate.word());
        for flag in [
            options.constant_frame_rate,
            options.keep_hdr,
            options.cursor,
            options.countdown,
        ] {
            self.field(u8::from(flag));
        }
        match options.sound {
            Sound::Off => self.field("off"),
            Sound::System => self.field("system"),
            Sound::RegionApplication => self.field("region-application"),
            Sound::Application(process) => {
                self.field("application");
                self.process(process);
            }
        }
    }

    fn status(&mut self, status: &Status) -> Result<(), FrameError> {
        let mut tail = match (status.sound_level, status.kept_100ns) {
            (level, Some(end)) => {
                let level =
                    level.map_or_else(|| "-".to_owned(), |level| level.min(100).to_string());
                format!("\t{level}\tkept\t{end}")
            }
            (Some(level), None) => format!("\t{}", level.min(100)),
            (None, None) => String::new(),
        };
        if let Some(warning) = &status.sound_warning {
            use std::fmt::Write;
            if tail.is_empty() {
                tail.push_str("\t-");
            }
            let (warning, _) = escaped_prefix(warning, 512);
            let _ = write!(tail, "\tsound-warning\t{}", escape(warning));
        }
        if status.controls_unavailable {
            if tail.is_empty() {
                tail.push_str("\t-");
            }
            tail.push_str("\tcontrols-unavailable");
        }
        if let Some(warning) = &status.video_warning {
            use std::fmt::Write;
            if tail.is_empty() {
                tail.push_str("\t-");
            }
            let (warning, _) = escaped_prefix(warning, 512);
            let _ = write!(tail, "\tvideo-warning\t{}", escape(warning));
        }
        if let Some(name) = &status.sound_application {
            if tail.is_empty() {
                tail.push_str("\t-");
            }
            let (name, _) = escaped_prefix(name, 256);
            let _ = write!(tail, "\tsound-application\t{}", escape(name));
        }
        self.field(status.session.0);
        self.field(status.sequence);
        match status.selection {
            Some(selection) => self.selection(selection),
            None => self.field("-"),
        }
        self.field(status.phase.word());
        match &status.desired {
            Some(desired) => self.desired(desired)?,
            None => self.field("-"),
        }
        self.optional(status.capture_id.map(CaptureId::to_text));
        self.field(status.elapsed_100ns);
        self.field(status.durable.end_100ns);
        self.field(status.durable.bytes);
        self.field(status.durable.fragments);
        self.field(status.dropped_frames);
        self.optional(status.discard_confirmation);
        match &status.reason {
            Some(
                Reason::Diagnostic {
                    operation,
                    detail,
                    code,
                }
                | Reason::DiscardFailed {
                    operation,
                    detail,
                    code,
                }
                | Reason::DiscardPending {
                    operation,
                    detail,
                    code,
                },
            ) => {
                self.field(match &status.reason {
                    Some(Reason::DiscardFailed { .. }) => "discard-failed",
                    Some(Reason::DiscardPending { .. }) => "discard-pending",
                    _ => "reason",
                });
                let code = code.map_or_else(|| "-".to_owned(), |code| code.to_string());
                // Reserve the separators, code, optional tail and newline before adding text.
                let budget = MAX_FRAME_BYTES
                    .checked_sub(self.0.len() + code.len() + tail.len() + 4)
                    .ok_or(FrameError::TooLong)?;
                let (operation, used) = escaped_prefix(operation, budget);
                let (detail, _) = escaped_prefix(detail, budget - used);
                self.field(escape(operation));
                self.field(escape(detail));
                self.field(code);
            }
            Some(Reason::DiskLow { free_bytes }) => {
                self.field("disk-low");
                self.field(free_bytes);
            }
            Some(Reason::TargetClosed) => self.field("target-closed"),
            Some(Reason::HdrModeChanged) => self.field("hdr-mode-changed"),
            Some(Reason::TargetMinimized) => self.field("target-minimized"),
            Some(Reason::ControlsUnavailable) => self.field("controls-unavailable-stop"),
            Some(Reason::Unknown { kind, fields }) => {
                self.unknown_token("reason_kind", kind, is_known_reason_kind(kind))?;
                for field in fields {
                    self.token("reason_payload", field)?;
                }
                // An unknown reason owns every remaining field, so the level cannot follow it.
                return Ok(());
            }
            None => self.field("-"),
        }
        // Older readers ignore fields after the sound level.
        self.0.push_str(&tail);
        Ok(())
    }

    fn finish(mut self) -> Result<String, FrameError> {
        self.0.push('\n');
        if self.0.len() > MAX_FRAME_BYTES {
            return Err(FrameError::TooLong);
        }
        Ok(self.0)
    }
}

/// The longest character-aligned prefix whose escaped representation fits the byte budget.
fn escaped_prefix(text: &str, budget: usize) -> (&str, usize) {
    let mut escaped_bytes = 0;
    for (index, character) in text.char_indices() {
        let width = match character {
            '\t' | '\r' | '\n' | '\\' => 2,
            _ => character.len_utf8(),
        };
        if escaped_bytes + width > budget {
            return (&text[..index], escaped_bytes);
        }
        escaped_bytes += width;
    }
    (text, escaped_bytes)
}

struct Fields<'a, 'line>(&'a [&'line str]);

impl<'line> Fields<'_, 'line> {
    fn next<T>(
        &mut self,
        read: impl FnOnce(&[&'line str]) -> Result<T, ProtoError>,
    ) -> Result<T, ProtoError> {
        let value = read(self.0)?;
        self.0 = &self.0[1..];
        Ok(value)
    }

    fn take(&mut self, name: &'static str) -> Result<&'line str, ProtoError> {
        self.next(|fields| field_at(fields, 0, name))
    }

    fn optional_word(&mut self, name: &'static str) -> Result<Option<&'line str>, ProtoError> {
        match self.take(name)? {
            "" => Err(unrecognized(name)),
            "-" => Ok(None),
            value => Ok(Some(value)),
        }
    }

    fn required_word(&mut self, name: &'static str) -> Result<&'line str, ProtoError> {
        self.optional_word(name)?.ok_or_else(|| unrecognized(name))
    }

    fn number<T: FromStr>(&mut self, name: &'static str) -> Result<T, ProtoError> {
        self.next(|fields| whole_number(fields, 0, name))
    }

    fn text(&mut self, name: &'static str) -> Result<String, ProtoError> {
        self.next(|fields| unescape_field(fields, 0, name))
    }

    fn choice<T>(
        &mut self,
        name: &'static str,
        parse: impl FnOnce(&str) -> Option<T>,
    ) -> Result<T, ProtoError> {
        parse(self.take(name)?).ok_or_else(|| unrecognized(name))
    }

    fn optional<T, E>(
        &mut self,
        name: &'static str,
        parse: impl FnOnce(&str) -> Result<T, E>,
    ) -> Result<Option<T>, ProtoError> {
        let value = self.take(name)?;
        if value == "-" {
            return Ok(None);
        }
        parse(value).map(Some).map_err(|_| unrecognized(name))
    }

    fn boolean(&mut self, name: &'static str) -> Result<bool, ProtoError> {
        self.choice(name, |value| match value {
            "0" => Some(false),
            "1" => Some(true),
            _ => None,
        })
    }

    fn request_id(&mut self) -> Result<RequestId, ProtoError> {
        Ok(RequestId {
            client: self.number("client")?,
            session_nonce: self.number("client_session_nonce")?,
            sequence: self.number("request")?,
        })
    }

    fn selection(&mut self) -> Result<Selection, ProtoError> {
        Ok(Selection {
            attempt: AttemptId(self.number("attempt")?),
            generation: self.number("generation")?,
        })
    }

    fn command(&mut self) -> Result<Command, ProtoError> {
        Ok(match self.required_word("command")? {
            "snapshot" => Command::Snapshot,
            "watch" => Command::Watch,
            "check-library" => Command::CheckLibrary {
                identity: self.required_word("library_identity")?.to_owned(),
            },
            "arm" => Command::Arm {
                attempt: AttemptId(self.number("attempt")?),
                monitor: self.number("monitor")?,
            },
            "arm-application" => Command::ArmApplication {
                attempt: AttemptId(self.number("attempt")?),
                monitor: self.number("monitor")?,
                application: ApplicationIdentity {
                    process: self.process()?,
                    executable: self.text("executable")?,
                },
            },
            "retarget" => {
                let selection = self.selection()?;
                self.target()?
                    .map_or(Command::Unsupported, |target| Command::Retarget {
                        selection,
                        target,
                    })
            }
            "accept" => {
                let selection = self.selection()?;
                self.options()?
                    .map_or(Command::Unsupported, |options| Command::Accept {
                        selection,
                        options,
                    })
            }
            "accept-application" => {
                let selection = self.selection()?;
                match self.options()? {
                    Some(options) => Command::AcceptApplication {
                        selection,
                        options,
                        executable: self.text("executable")?,
                    },
                    None => Command::Unsupported,
                }
            }
            "cancel" => Command::Cancel {
                attempt: AttemptId(self.number("attempt")?),
            },
            "stop-selection" => Command::StopSelection {
                selection: self.selection()?,
            },
            "set-desired" => {
                let selection = self.selection()?;
                DesiredState::parse(self.required_word("desired")?).map_or(
                    Command::Unsupported,
                    |desired| Command::SetDesired { selection, desired },
                )
            }
            "request-discard" => Command::RequestDiscard {
                selection: self.selection()?,
            },
            "answer-discard" => Command::AnswerDiscard {
                selection: self.selection()?,
                confirmation: self.number("confirmation")?,
                confirm: self.boolean("confirm")?,
            },
            _ => Command::Unsupported,
        })
    }

    fn process(&mut self) -> Result<ProcessIdentity, ProtoError> {
        Ok(ProcessIdentity {
            pid: self.number("pid")?,
            created_at: self.number("process_created_at")?,
        })
    }

    fn target(&mut self) -> Result<Option<Target>, ProtoError> {
        let target = match self.required_word("target")? {
            "display" => Target::Display(self.number("display")?),
            "region" => {
                let display = self.number("display")?;
                let rect = Rect {
                    x: self.number("x")?,
                    y: self.number("y")?,
                    w: self.number("width")?,
                    h: self.number("height")?,
                };
                Target::Region { display, rect }
            }
            "window" => Target::Window {
                handle: self.number("window")?,
                process: self.process()?,
            },
            _ => return Ok(None),
        };
        Ok(Some(target))
    }

    fn options(&mut self) -> Result<Option<Options>, ProtoError> {
        let Some(codec) = Codec::parse(self.required_word("codec")?) else {
            return Ok(None);
        };
        let Some(frame_rate) = FrameRate::parse(self.required_word("frame_rate")?) else {
            return Ok(None);
        };
        let options = Options {
            codec,
            frame_rate,
            constant_frame_rate: self.boolean("constant_frame_rate")?,
            keep_hdr: self.boolean("keep_hdr")?,
            cursor: self.boolean("cursor")?,
            countdown: self.boolean("countdown")?,
            sound: match self.required_word("sound")? {
                "off" => Sound::Off,
                "system" => Sound::System,
                "application" => Sound::Application(self.process()?),
                "region-application" => Sound::RegionApplication,
                _ => return Ok(None),
            },
        };
        // This release records H.264 without HDR only. Any sender (the picker never asks for
        // more) gets the same answer as for a request this build does not know: `unsupported`.
        // It is refused rather than downgraded, so nobody gets a file other than the one asked
        // for. The AV1, HEVC and HDR10 code stays below this point for later releases.
        Ok(options.is_release_format().then_some(options))
    }

    fn status(&mut self) -> Result<Status, ProtoError> {
        let session = SessionToken(self.number("session")?);
        let sequence = self.number("status_sequence")?;
        let selection = match self.optional("attempt", str::parse)? {
            Some(attempt) => Some(Selection {
                attempt: AttemptId(attempt),
                generation: self.number("generation")?,
            }),
            None => None,
        };
        Ok(Status {
            session,
            sequence,
            selection,
            phase: Phase::parse(self.take("phase")?).unwrap_or(Phase::Unknown),
            desired: self.optional_word("desired")?.map(|value| {
                DesiredState::parse(value).unwrap_or_else(|| DesiredState::Unknown(value.into()))
            }),
            capture_id: self.optional("capture_id", |value| CaptureId::parse(value).ok_or(()))?,
            elapsed_100ns: self.number("elapsed_100ns")?,
            durable: DurableProgress {
                end_100ns: self.number("durable_end_100ns")?,
                bytes: self.number("durable_bytes")?,
                fragments: self.number("durable_fragments")?,
            },
            dropped_frames: self.number("dropped_frames")?,
            discard_confirmation: self.optional("confirmation", str::parse)?,
            reason: match self.optional_word("reason_kind")? {
                None => None,
                Some(kind @ ("reason" | "discard-failed" | "discard-pending")) => {
                    let operation = self.text("operation")?;
                    let detail = self.text("reason")?;
                    let code = self.optional("error_code", str::parse)?;
                    Some(match kind {
                        "discard-failed" => Reason::DiscardFailed {
                            operation,
                            detail,
                            code,
                        },
                        "discard-pending" => Reason::DiscardPending {
                            operation,
                            detail,
                            code,
                        },
                        _ => Reason::Diagnostic {
                            operation,
                            detail,
                            code,
                        },
                    })
                }
                Some("target-closed") => Some(Reason::TargetClosed),
                Some("hdr-mode-changed") => Some(Reason::HdrModeChanged),
                Some("target-minimized") => Some(Reason::TargetMinimized),
                Some("controls-unavailable-stop") => Some(Reason::ControlsUnavailable),
                Some("disk-low") if self.0.first().is_some_and(|f| f.parse::<u64>().is_ok()) => {
                    Some(Reason::DiskLow {
                        free_bytes: self.number("free_bytes")?,
                    })
                }
                Some(kind) => {
                    // Includes a malformed `disk-low`, kept raw rather than rejected.
                    let fields = self.0.iter().map(|&field| field.into()).collect();
                    self.0 = &[];
                    Some(Reason::Unknown {
                        kind: kind.into(),
                        fields,
                    })
                }
            },
            // Absent, `-` or unreadable levels (from other versions) read as no level.
            sound_level: self
                .0
                .first()
                .and_then(|field| field.parse::<u8>().ok())
                .map(|level| level.min(100)),
            sound_warning: match self.0 {
                [_, "kept", _, "sound-warning", warning, ..]
                | [_, "sound-warning", warning, ..] => super::unescape(warning),
                _ => None,
            },
            video_warning: match self.0 {
                [_, tail @ ..] => {
                    let tail = match tail {
                        ["kept", _, rest @ ..] => rest,
                        _ => tail,
                    };
                    let tail = match tail {
                        ["sound-warning", _, rest @ ..] => rest,
                        _ => tail,
                    };
                    match tail {
                        ["video-warning", warning, ..]
                        | ["controls-unavailable", "video-warning", warning, ..] => {
                            super::unescape(warning)
                        }
                        _ => None,
                    }
                }
                [] => None,
            },
            sound_application: {
                let mut tail = self.0.get(1..).unwrap_or_default();
                if let ["kept", _, rest @ ..] = tail {
                    tail = rest;
                }
                if let ["sound-warning", _, rest @ ..] = tail {
                    tail = rest;
                }
                if let ["controls-unavailable", rest @ ..] = tail {
                    tail = rest;
                }
                if let ["video-warning", _, rest @ ..] = tail {
                    tail = rest;
                }
                match tail {
                    ["sound-application", name, ..] => super::unescape(name),
                    _ => None,
                }
            },
            kept_100ns: match self.0 {
                [_, "kept", duration, ..] => duration.parse().ok().filter(|&end| end > 0),
                _ => None,
            },
            controls_unavailable: matches!(
                self.0,
                [_, "controls-unavailable", ..]
                    | [_, "sound-warning", _, "controls-unavailable", ..]
                    | [_, "kept", _, "controls-unavailable", ..]
                    | [_, "kept", _, "sound-warning", _, "controls-unavailable", ..]
            ),
        })
    }
}

fn is_known_reason_kind(kind: &str) -> bool {
    matches!(
        kind,
        "reason"
            | "discard-failed"
            | "discard-pending"
            | "disk-low"
            | "target-closed"
            | "hdr-mode-changed"
            | "target-minimized"
            | "controls-unavailable-stop"
    )
}

fn unrecognized(field: &'static str) -> ProtoError {
    ProtoError::BadField {
        message: "has a value this version does not recognize",
        field,
    }
}

/// Keep the two directions of each word mapping together. These implementations are local to
/// the wire format, so the model doesn't depend on protocol spellings.
macro_rules! wire_words {
    ($kind:ident, $($variant:ident => $word:literal),+ $(,)? $(; $unknown:ident)?) => {
        impl WireWord for $kind {
            fn word(&self) -> &str {
                match self {
                    $(Self::$variant => $word,)+
                    $(Self::$unknown(raw) => raw,)?
                }
            }
            fn parse(word: &str) -> Option<Self> {
                match word { $($word => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

trait WireWord: Sized {
    fn word(&self) -> &str;
    fn parse(word: &str) -> Option<Self>;
}

wire_words!(DesiredState, Running => "running", Paused => "paused", Stopped => "stopped"; Unknown);
wire_words!(Codec, Av1 => "av1", Hevc => "hevc", H264 => "h264");
wire_words!(FrameRate, Fps30 => "30", Fps60 => "60", Fps120 => "120", Display => "display");
wire_words!(Phase,
    Idle => "idle", Arming => "arming", Armed => "armed", Starting => "starting",
    Running => "running", Paused => "paused", Stopping => "stopping", Finalizing => "finalizing",
    Finished => "finished", Cancelled => "cancelled", Discarding => "discarding",
    Discarded => "discarded", Failed => "failed", Unknown => "unknown",
);
wire_words!(ControlError,
    Unsupported => "unsupported", MalformedRequest => "malformed-request",
    WrongSession => "wrong-session", StaleSelection => "stale-selection",
    StaleRequest => "stale-request", ConflictingRequest => "conflicting-request",
    IllegalTransition => "illegal-transition", InvalidTarget => "invalid-target",
    HdrNeedsCodec => "hdr-needs-codec", HdrNeedsDisplay => "hdr-needs-display",
    InvalidOptions => "invalid-options", InvalidProgress => "invalid-progress",
    ConfirmationMismatch => "confirmation-mismatch"; Unknown
);

#[cfg(test)]
#[path = "recording_tests.rs"]
mod tests;
