//! The words the resident `mdcap.exe` and its standby child `mdcap-app shot` exchange.
//!
//! The child is started asleep and reads its standard input; the resident writes to it and reads
//! its standard output. Every message is one UTF-8 line ending in `\n`, and every line starts with
//! the protocol version token, so a mismatch is noticed at once instead of being misread:
//!
//! ```text
//! v1\tshot\tselect\tas-setting\t123456789
//! v1\tquit
//! v1\tready
//! v1\tvisible\t29\t54
//! v1\tdone\t0d6f8c1a\tcopied
//! v1\tfailed\tclipboard busy
//! v1\tstaying\tnotice
//! ```
//!
//! Each `\t` in that block stands for one tab character; the real lines hold the tabs.
//!
//! Fields are separated by single tabs. A field that carries text someone else wrote (a
//! failure reason, a preset's name inside a [`Mode`], a capture id) is escaped, so that a tab, a
//! newline, a carriage return or a backslash inside it cannot split the line or be taken for an
//! escape: they are written `\t`, `\n`, `\r` and `\\`. The escaping is undone when the line is
//! read, so the value comes back exactly as it went in.
//!
//! A reader of this version ignores fields it does not know at the end of a line, so a newer
//! version may add one without breaking an older one. It does not ignore an unknown message word
//! or a wrong version token: those are [`ProtoError::UnknownMessage`] and
//! [`ProtoError::WrongVersion`].
//!
//! The mode and after-capture words are the ones the hotkey table already uses
//! (`select`, `last-region`, `preset:Name`, `delay:5`, `as-setting`, `quiet` and the rest), so the
//! settings file, the tray menu and this protocol say the same things the same way.
//!
//! Deliberately not here: writing or reading the lines, starting the processes, and any time or
//! memory measurement. This crate only turns messages into lines and lines into messages. The
//! separate recorder endpoint uses the same line encoding with its own messages in [`recording`].
//!
//! ```
//! use mdcap_proto::ToChild;
//!
//! let line = ToChild::Quit.encode();
//! assert_eq!(line, format!("{}\tquit\n", mdcap_proto::VERSION));
//! assert_eq!(ToChild::decode(&line), Ok(ToChild::Quit));
//! ```

#![forbid(unsafe_code)]

use std::fmt;
use std::str::FromStr;

use mdcap_model::keytable::{After, Mode};

/// A line of this build's protocol: the version token followed by the literal tail.
#[cfg(test)]
macro_rules! frame {
    ($tail:literal) => {
        concat!(env!("MDCAP_WIRE_VERSION"), $tail)
    };
}

pub mod codec;
pub mod pins;
pub mod recording;
pub mod recovery;
pub mod update;

/// The version token that starts every line: wire revision, package version and build id.
///
/// The resident and the app executable are installed and updated together, so every role must
/// carry exactly this token. A line written with any other token is refused with
/// [`ProtoError::WrongVersion`], and the reader shows [`RESTART_NOTICE`] instead of guessing
/// what an older or newer peer meant. The same token travels in the window messages between
/// the resident and the main window.
pub const VERSION: &str = env!("MDCAP_WIRE_VERSION");

/// What the user is told when two roles of different builds meet.
pub const RESTART_NOTICE: &str = "mdcap was updated; restart it";

/// What the user is told when the recorder that is running is another build. Restarting the
/// tray does not replace it: the recorder is a detached process that ends when its recording
/// is stopped, or by itself about a minute after it went idle.
pub const OTHER_BUILD_RECORDER: &str = "A recorder from another mdcap version is still running. If it is recording, stop it from its bar. Otherwise it closes by itself within a minute. Then record again.";

/// A message from the resident to the standby child, written on the child's standard input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToChild {
    /// Take a capture now.
    ///
    /// `mode` is what to capture and `after` what should happen once it exists; `hotkey_qpc` is
    /// the QueryPerformanceCounter reading taken when the hotkey message arrived, so the child can
    /// report the key-to-visible time without sharing a clock.
    Shot {
        /// What the capture covers, as the hotkey table names it.
        mode: Mode,
        /// What happens once the capture exists.
        after: After,
        /// The counter reading at the moment the hotkey arrived.
        hotkey_qpc: u64,
    },
    /// Leave without doing anything: the resident is quitting, or replacing the standby child.
    Quit,
    /// Cancel the recording picker this child is showing, or its countdown to a delayed
    /// capture, as Escape would. Sent after a `Shot` in a record mode or in the delay mode; a
    /// picker that has already handed Accept to the recorder, and a countdown that has already
    /// ended, ignore it. While a countdown runs, a second `Shot` replaces the delayed one.
    Cancel,
}

/// A message from the standby child to the resident, written on the child's standard output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FromChild {
    /// The standby child is loaded and waiting for a line.
    Ready,
    /// The overlay is on screen on every display.
    ///
    /// The times are milliseconds from the [`ToChild::Shot`] message's `hotkey_qpc`: `pixels_ms`
    /// when the desktop copy was held, `visible_ms` when the overlay was shown.
    Visible {
        /// Milliseconds from the key until the pixels were in memory.
        pixels_ms: u32,
        /// Milliseconds from the key until the overlay was on screen.
        visible_ms: u32,
    },
    /// The capture finished.
    Done {
        /// The capture id in its text form, as the library writes it.
        id: String,
        /// What happened to the capture.
        outcome: Outcome,
    },
    /// The user asked to edit a screenshot from its post-capture thumbnail.
    Edit { id: String },
    /// Something failed; `reason` is one line for the tray notice.
    Failed {
        /// Why it failed, in plain words; a line break inside it is escaped, so it still
        /// arrives as one line.
        reason: String,
    },
    /// Diagnostic detail for the resident log, without a user-facing failure notice.
    Diagnostic { detail: String },
    /// The recorder acknowledged the picker's Arm: this attempt exists in that recorder process.
    RecordingAttempt(PickerAttempt),
    /// The picker is about to send Accept. It may lose the reply or exit, and the recorder may
    /// own a take from here on. The picker sends Accept only after this line was written.
    RecordingAccepting(PickerAttempt),
    /// After `done` or `failed`: the child still shows something and is not to be ended for it
    /// yet.
    Staying(Stay),
}

/// Why a child is still there after its capture is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stay {
    /// The user is using what it shows (a pointer on the card, a drag, a deletion that can still
    /// be taken back), or it finishes what they asked for. Ending the child now would lose that.
    /// It is said again every so often for as long as it is true.
    InUse,
    /// Only a notice is left, for somebody to read. All of the child's work is done, so it may
    /// be ended at any moment.
    Notice,
}

impl Stay {
    const fn to_text(self) -> &'static str {
        match self {
            Stay::InUse => "in-use",
            Stay::Notice => "notice",
        }
    }
}

/// The attempt a record picker holds in the recorder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PickerAttempt {
    pub session: recording::SessionToken,
    pub attempt: recording::AttemptId,
    /// The recorder's status sequence when it acknowledged Arm. A snapshot of this session
    /// with a lower sequence is older than the attempt.
    pub sequence: u64,
    /// The recorder process, so its exit can be told from a lost connection.
    pub process: recording::ProcessIdentity,
}

/// What happened to a finished capture.
///
/// The words are the ones the tray notice and the journal use, so a reader never has to translate
/// between two spellings of the same event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Copied to the clipboard and nothing more.
    Copied,
    /// Saved to the library and nothing more.
    Saved,
    /// Copied and saved.
    CopiedAndSaved,
    /// Pinned on screen.
    Pinned,
    /// Opened in the main window's editor.
    OpenedInEditor,
    /// Cancelled before the capture was finished.
    Cancelled,
    /// Thrown away: nothing was copied and nothing was kept.
    Discarded,
    /// The recorder has reserved the take and owns it now.
    RecordingStarted,
}

impl Outcome {
    /// The outcome in the protocol's word, which is also the journal's.
    pub const fn to_text(self) -> &'static str {
        match self {
            Outcome::Copied => "copied",
            Outcome::Saved => "saved",
            Outcome::CopiedAndSaved => "copied-and-saved",
            Outcome::Pinned => "pinned",
            Outcome::OpenedInEditor => "opened-in-editor",
            Outcome::Cancelled => "cancelled",
            Outcome::Discarded => "discarded",
            Outcome::RecordingStarted => "recording-started",
        }
    }

    /// Read an outcome written as [`Outcome::to_text`] writes it, ignoring case.
    ///
    /// `None` when the word is not one this version knows.
    pub fn parse(text: &str) -> Option<Outcome> {
        match text.trim().to_ascii_lowercase().as_str() {
            "copied" => Some(Outcome::Copied),
            "saved" => Some(Outcome::Saved),
            "copied-and-saved" => Some(Outcome::CopiedAndSaved),
            "pinned" => Some(Outcome::Pinned),
            "opened-in-editor" => Some(Outcome::OpenedInEditor),
            "cancelled" => Some(Outcome::Cancelled),
            "discarded" => Some(Outcome::Discarded),
            "recording-started" => Some(Outcome::RecordingStarted),
            _ => None,
        }
    }
}

impl ToChild {
    /// The message as one line ending in `\n`.
    ///
    /// A preset's name is escaped, so it cannot split the line or be misread as an escape.
    pub fn encode(&self) -> String {
        match self {
            ToChild::Shot {
                mode,
                after,
                hotkey_qpc,
            } => format!(
                "{VERSION}\tshot\t{}\t{}\t{hotkey_qpc}\n",
                escape(&mode.to_text()),
                after.to_text()
            ),
            ToChild::Quit => format!("{VERSION}\tquit\n"),
            ToChild::Cancel => format!("{VERSION}\tcancel\n"),
        }
    }

    /// Read one line, with or without its `\n` or `\r\n`.
    ///
    /// Fields after the ones this version knows are ignored, and a missing one is an error rather
    /// than a guess.
    pub fn decode(line: &str) -> Result<ToChild, ProtoError> {
        let fields = open(line)?;
        match word(&fields)? {
            "shot" => Ok(ToChild::Shot {
                mode: mode_at(&fields, 1)?,
                after: after_at(&fields, 2)?,
                hotkey_qpc: whole_number(&fields, 3, "hotkey_qpc")?,
            }),
            "quit" => Ok(ToChild::Quit),
            "cancel" => Ok(ToChild::Cancel),
            other => Err(ProtoError::UnknownMessage(String::from(other))),
        }
    }
}

impl FromChild {
    /// The clean ending of a recording pick or a countdown that was cancelled: no capture
    /// exists, so the id is a dash. The resident counts it like any finished capture and sees no failure.
    pub fn record_cancelled() -> FromChild {
        FromChild::Done {
            id: String::from("-"),
            outcome: Outcome::Cancelled,
        }
    }

    /// The message as one line ending in `\n`.
    ///
    /// The id and the reason are escaped, so they cannot split the line or be misread as escapes.
    pub fn encode(&self) -> String {
        match self {
            FromChild::Ready => format!("{VERSION}\tready\n"),
            FromChild::Visible {
                pixels_ms,
                visible_ms,
            } => format!("{VERSION}\tvisible\t{pixels_ms}\t{visible_ms}\n"),
            FromChild::Done { id, outcome } => {
                format!("{VERSION}\tdone\t{}\t{}\n", escape(id), outcome.to_text())
            }
            FromChild::Edit { id } => format!("{VERSION}\tedit\t{}\n", escape(id)),
            FromChild::Failed { reason } => format!("{VERSION}\tfailed\t{}\n", escape(reason)),
            FromChild::Diagnostic { detail } => {
                format!("{VERSION}\tdiagnostic\t{}\n", escape(detail))
            }
            FromChild::RecordingAttempt(attempt) => attempt.encode("recording-attempt"),
            FromChild::RecordingAccepting(attempt) => attempt.encode("recording-accepting"),
            FromChild::Staying(stay) => format!("{VERSION}\tstaying\t{}\n", stay.to_text()),
        }
    }

    /// Read one line, with or without its `\n` or `\r\n`.
    ///
    /// Fields after the ones this version knows are ignored, and a missing one is an error rather
    /// than a guess.
    pub fn decode(line: &str) -> Result<FromChild, ProtoError> {
        let fields = open(line)?;
        match word(&fields)? {
            "ready" => Ok(FromChild::Ready),
            "visible" => Ok(FromChild::Visible {
                pixels_ms: whole_number(&fields, 1, "pixels_ms")?,
                visible_ms: whole_number(&fields, 2, "visible_ms")?,
            }),
            "done" => Ok(FromChild::Done {
                id: unescape_field(&fields, 1, "id")?,
                outcome: outcome_at(&fields, 2)?,
            }),
            "edit" => Ok(FromChild::Edit {
                id: unescape_field(&fields, 1, "id")?,
            }),
            "failed" => Ok(FromChild::Failed {
                reason: unescape_field(&fields, 1, "reason")?,
            }),
            "diagnostic" => Ok(FromChild::Diagnostic {
                detail: unescape_field(&fields, 1, "detail")?,
            }),
            "recording-attempt" => Ok(FromChild::RecordingAttempt(PickerAttempt::decode(&fields)?)),
            "recording-accepting" => Ok(FromChild::RecordingAccepting(PickerAttempt::decode(
                &fields,
            )?)),
            "staying" => match fields.get(1).copied() {
                Some("in-use") => Ok(FromChild::Staying(Stay::InUse)),
                Some("notice") => Ok(FromChild::Staying(Stay::Notice)),
                _ => Err(ProtoError::BadField {
                    message: "is not a reason to stay",
                    field: "stay",
                }),
            },
            other => Err(ProtoError::UnknownMessage(String::from(other))),
        }
    }
}

impl PickerAttempt {
    fn encode(&self, word: &str) -> String {
        format!(
            "{VERSION}\t{word}\t{}\t{}\t{}\t{}\t{}\n",
            self.session.0,
            self.attempt.0,
            self.sequence,
            self.process.pid,
            self.process.created_at
        )
    }

    fn decode(fields: &[&str]) -> Result<Self, ProtoError> {
        Ok(Self {
            session: recording::SessionToken(whole_number(fields, 1, "session")?),
            attempt: recording::AttemptId(whole_number(fields, 2, "attempt")?),
            sequence: whole_number(fields, 3, "sequence")?,
            process: recording::ProcessIdentity {
                pid: whole_number(fields, 4, "pid")?,
                created_at: whole_number(fields, 5, "created_at")?,
            },
        })
    }
}

/// Why a line could not be read.
///
/// The variants are the four kinds of trouble a reader can meet, so the child can tell the
/// resident "this is not a line of ours" from "this line of ours is broken".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProtoError {
    /// The line was empty.
    Empty,
    /// The line started with some other version token, such as `v2`; the token is carried.
    WrongVersion(String),
    /// The line's message word, such as `shot` or `ready`, is not one this version knows.
    UnknownMessage(String),
    /// A field the message needs was missing or could not be read.
    BadField {
        /// What was wrong with the field, in plain words, as a phrase after the field's name.
        message: &'static str,
        /// The field's name in this protocol, such as `mode` or `reason`.
        field: &'static str,
    },
}

impl fmt::Display for ProtoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProtoError::Empty => f.write_str("the line is empty"),
            ProtoError::WrongVersion(token) => write!(
                f,
                "the line starts with protocol version \"{token}\", not \"{VERSION}\""
            ),
            ProtoError::UnknownMessage(word) => write!(
                f,
                "the message word \"{word}\" is not one this version knows"
            ),
            ProtoError::BadField { message, field } => write!(f, "the {field} field {message}"),
        }
    }
}

impl std::error::Error for ProtoError {}

/// The exit codes of `mdcap-app`, shared so the resident can tell a crash from a refusal.
pub mod exit {
    /// The role did what it was started for.
    pub const OK: i32 = 0;
    /// Something failed while doing it; the reason went to the tray or the journal.
    pub const FAILED: i32 = 1;
    /// The command line did not make sense; nothing was attempted.
    pub const BAD_ARGUMENTS: i32 = 2;
    /// The line on standard input was not one of ours; nothing was attempted.
    pub const PROTOCOL: i32 = 3;
}

/// The command-line words the resident uses to start the roles, so neither side spells them twice.
pub mod args {
    /// The one-capture child: copy, overlay, annotate, copy and save.
    pub const SHOT: &str = "shot";
    /// The main window: library, editor, trim, settings.
    pub const UI: &str = "ui";
    /// The one-recording child.
    pub const RECORD: &str = "record";
    /// The one-shot startup recording recovery child.
    pub const RECOVER_RECORDINGS: &str = "recover-recordings";
    /// The completion child: thumbnail, folder copy and editor launch of a finished recording.
    pub const COMPLETE: &str = "complete";
    /// The bounded, idle library cleanup child.
    pub const CLEAN: &str = "clean";
    /// The on-demand encoder child.
    pub const CODEC: &str = "codec";
    /// The one-shot look for a newer release, and the copy of the program that runs its Setup.
    pub const UPDATE: &str = "update";
    /// The process that holds the pins.
    pub const PIN: &str = "pin";
    /// The flag of `pin` that names the capture to pin.
    pub const PIN_ADD: &str = "--add";
    /// The flag of `pin` that brings back the pins of the last run.
    pub const PIN_RESTORE: &str = "--restore";
    /// The flag that starts `shot` asleep, waiting for a line instead of taking a capture.
    pub const STANDBY: &str = "--standby";
}

/// What is wrong, in the words of [`ProtoError::BadField`], when a field could not be read.
const MISSING: &str = "is missing";
const NOT_A_NUMBER: &str = "is not a whole number";
const BAD_ESCAPE: &str = "has a backslash that does not start an escape (\\t, \\n, \\r or \\\\)";
const UNKNOWN_MODE: &str = "is not a mode this version knows";
const UNKNOWN_AFTER: &str = "is not an after-capture choice this version knows";
const UNKNOWN_OUTCOME: &str = "is not an outcome this version knows";

/// The line without its ending: one trailing `\n`, then one trailing `\r`, are dropped.
fn strip_ending(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

/// The fields after the version token, with the version already checked.
///
/// The first field returned is the message word. An empty line is [`ProtoError::Empty`] and any
/// other version token is [`ProtoError::WrongVersion`].
fn open(line: &str) -> Result<Vec<&str>, ProtoError> {
    let line = strip_ending(line);
    if line.is_empty() {
        return Err(ProtoError::Empty);
    }
    let mut parts = line.split('\t');
    let version = parts.next().unwrap_or("");
    if version != VERSION {
        return Err(ProtoError::WrongVersion(String::from(version)));
    }
    Ok(parts.collect())
}

/// The message word, which every line but a bare version token has.
fn word<'a>(fields: &[&'a str]) -> Result<&'a str, ProtoError> {
    fields.first().copied().ok_or(ProtoError::BadField {
        message: MISSING,
        field: "message",
    })
}

/// The field at `index`, or an error naming it when there is none.
fn field_at<'a>(
    fields: &[&'a str],
    index: usize,
    field: &'static str,
) -> Result<&'a str, ProtoError> {
    fields.get(index).copied().ok_or(ProtoError::BadField {
        message: MISSING,
        field,
    })
}

/// The whole number at `index`, or an error naming it when it is missing or not a number.
fn whole_number<T: FromStr>(
    fields: &[&str],
    index: usize,
    field: &'static str,
) -> Result<T, ProtoError> {
    field_at(fields, index, field)?
        .parse()
        .map_err(|_| ProtoError::BadField {
            message: NOT_A_NUMBER,
            field,
        })
}

/// The escaped text at `index`, unescaped, or an error naming it.
fn unescape_field(
    fields: &[&str],
    index: usize,
    field: &'static str,
) -> Result<String, ProtoError> {
    let escaped = field_at(fields, index, field)?;
    unescape(escaped).ok_or(ProtoError::BadField {
        message: BAD_ESCAPE,
        field,
    })
}

/// The mode at `index`, written as the hotkey table writes it.
fn mode_at(fields: &[&str], index: usize) -> Result<Mode, ProtoError> {
    let text = unescape_field(fields, index, "mode")?;
    Mode::parse(&text).map_err(|_| ProtoError::BadField {
        message: UNKNOWN_MODE,
        field: "mode",
    })
}

/// The after-capture choice at `index`, written as the hotkey table writes it.
fn after_at(fields: &[&str], index: usize) -> Result<After, ProtoError> {
    let text = field_at(fields, index, "after")?;
    After::parse(text).map_err(|_| ProtoError::BadField {
        message: UNKNOWN_AFTER,
        field: "after",
    })
}

/// The outcome at `index`, written as [`Outcome::to_text`] writes it.
fn outcome_at(fields: &[&str], index: usize) -> Result<Outcome, ProtoError> {
    let text = field_at(fields, index, "outcome")?;
    Outcome::parse(text).ok_or(ProtoError::BadField {
        message: UNKNOWN_OUTCOME,
        field: "outcome",
    })
}

/// `text` with a tab, a newline, a carriage return and a backslash written as `\t`, `\n`, `\r` and
/// `\\`, so the result holds no character that could end the field or the line.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '\t' => escaped.push_str("\\t"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// `escaped` the other way round, or `None` when a backslash does not start one of the four
/// escapes.
fn unescape(escaped: &str) -> Option<String> {
    let mut text = String::with_capacity(escaped.len());
    let mut characters = escaped.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            text.push(character);
            continue;
        }
        match characters.next()? {
            't' => text.push('\t'),
            'n' => text.push('\n'),
            'r' => text.push('\r'),
            '\\' => text.push('\\'),
            _ => return None,
        }
    }
    Some(text)
}

#[cfg(test)]
#[path = "proto_tests.rs"]
mod tests;
