//! The capture children as a state machine: events in, actions out.
//!
//! The resident keeps one `mdcap-app shot --standby` child started and asleep, so a hotkey only
//! has to write one line to it. This module decides, from what happened, what the resident does
//! next: start a child, send it the capture, kill one, start a long-lived role, log a line, or
//! raise the tray warning. It holds no handle and reads no clock; the system edge
//! ([`crate::sys`]) owns the processes, the pipes and the time, feeds every event to
//! [`Standby::step`] with the current time in milliseconds, and carries out the returned
//! [`Action`]s in order.
//!
//! Every child has a [`ChildId`] given by this machine in [`Action::Start`]; every event from a
//! child carries it, so a late line or exit from a child the machine has finished with is
//! recognised and ignored.
//!
//! The rules, each tested in `standby_tests.rs`:
//!
//! - There is one *current* child: starting, ready, or busy with a capture. A capture is over for
//!   the resident when the child says `done` or `failed`: the next standby child is started at
//!   once and the next hotkey is accepted, while the old child may *linger* (it fades its notice
//!   pill). A lingering child still alive [`LINGER_MS`] later is killed. So several processes
//!   can exist briefly, but only the current one is ever sent a capture.
//! - A lingering child can say that it stays ([`Event::Staying`]). *In use* moves its end to
//!   [`IN_USE_MS`] from then: the child says it again for as long as the user is at it, and one
//!   that hangs is still killed. *A notice* takes its end away, because a failure is to be read;
//!   nothing is lost with such a child, so the next capture sent and a quit
//!   ([`Event::EndNotices`]) end it. No notice ever keeps the resident busy.
//! - A hotkey with a ready child sends the capture at once (and is logged after the send). A
//!   hotkey while the current child is still starting keeps the capture as the one pending
//!   capture, sent the moment the child says it is ready. With no current child (before the first
//!   start, during a back-off wait, or after giving up), one is started at once for it.
//! - Never more than one pending capture. A press while one is pending, or while the current child
//!   is between the `shot` line and `done`, is ignored with a line in the log.
//! - The exception is a delayed capture whose countdown is still running in the child: no picture
//!   exists yet, so the press is not wasted. The same capture asked for again cancels the
//!   countdown ([`Action::Cancel`]); any other capture is sent to the same child, which takes it
//!   at once in place of the delayed one.
//! - A countdown also ends without a picture when the computer goes to sleep ([`Event::Suspend`])
//!   and when the resident is asked to quit ([`Event::EndCountdown`]). Neither is a failure. The
//!   clock may pass the child's deadline while the computer sleeps, before the child could say
//!   `done`, so that deadline begins again once after the sleep.
//! - Deadlines: a starting child has [`READY_TIMEOUT_MS`] to say `ready`; a busy child has
//!   [`VISIBLE_TIMEOUT_MS`] from the `shot` line to say `visible` (missing it also raises the tray
//!   warning); between `visible` and `done` there is none, because the user may aim for minutes.
//! - A failure (a missed deadline, an exit before `done` or with the child still starting or
//!   ready, a failed start, a failed write) is logged and the child replaced: at once after the
//!   first failure in a row, after [`RETRY_DELAY_MS`] after the second, and after the third
//!   ([`MAX_FAILURES`]) not at all: the tray warning goes up and the next hotkey tries again. A
//!   child that said `failed` of its capture did its job of reporting it and is replaced without
//!   counting.
//! - The count of failures in a row goes back to zero whenever a ready child is sent a capture,
//!   so isolated deaths days apart never add up to giving up. The warning is lowered when a
//!   capture becomes visible.
//! - A `done` with the outcome `opened-in-editor` or `pinned` asks the edge to start the
//!   long-lived role for it ([`Role`]).
//!
//! Deliberately not here: processes, pipes, the line protocol's bytes (that is `mdcap-proto`),
//! the log file, and reading the time.

use mdcap_model::keytable::{After, Mode};
use mdcap_proto::{Outcome, Stay};

/// How long a started child has to say `ready` (a cold start at sign-in can be slow).
pub const READY_TIMEOUT_MS: u64 = 15_000;

/// How long a child sent a capture has to say `visible`.
pub const VISIBLE_TIMEOUT_MS: u64 = 5_000;

/// How long a child may live on after `done` before it is killed.
pub const LINGER_MS: u64 = 10_000;

/// How long it may live on after it last said that the user is using what it shows. The child
/// says so again well within this time.
pub const IN_USE_MS: u64 = 60_000;

/// The wait before the replacement after the second failure in a row.
pub const RETRY_DELAY_MS: u64 = 1_000;

/// After this many failures in a row the resident stops starting children until the next hotkey.
pub const MAX_FAILURES: u32 = 3;

/// The machine's name for one child process.
pub type ChildId = u64;

/// One capture to be taken: what, what afterwards, and the counter reading at the key press.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shot {
    /// What the capture covers.
    pub mode: Mode,
    /// What happens once the capture exists.
    pub after: After,
    /// The QueryPerformanceCounter reading taken first thing when the hotkey arrived.
    pub qpc: u64,
}

/// A long-lived role of `mdcap-app` the resident starts after a capture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Role {
    /// The main window without an explicit selection.
    Main,
    Settings,
    /// Settings, at its Updates page.
    Updates,
    /// The main window, opened on this capture id: `mdcap-app ui --open <id>`.
    Editor(String),
    /// Opens a recovered recording from an isolated resident's library.
    LibraryEditor(String, std::path::PathBuf),
    /// The pin process, given this capture id: `mdcap-app pin --add <id>`.
    Pin(String),
    /// The pin process, to bring back the pins of the last run: `mdcap-app pin --restore`. It
    /// ends at once when there are none.
    RestorePins,
}

impl Role {
    /// Whether this is the pin process. It shows no window that takes focus, so it starts at
    /// once and never waits its turn as an editor does.
    pub fn pins(&self) -> bool {
        matches!(self, Role::Pin(_) | Role::RestorePins)
    }

    /// The role's command-line arguments, after the program's name.
    pub fn args(&self) -> Vec<String> {
        match self {
            Role::Main => vec![String::from(mdcap_proto::args::UI)],
            Role::Settings => vec![
                mdcap_proto::args::UI.into(),
                "--page".into(),
                "settings".into(),
            ],
            Role::Updates => vec![
                mdcap_proto::args::UI.into(),
                "--page".into(),
                "updates".into(),
            ],
            Role::Editor(id) => vec![
                String::from(mdcap_proto::args::UI),
                String::from("--open"),
                id.clone(),
            ],
            Role::LibraryEditor(id, root) => {
                let mut args = Role::Editor(id.clone()).args();
                args.extend(["--library".into(), root.to_string_lossy().into_owned()]);
                args
            }
            Role::Pin(id) => vec![
                String::from(mdcap_proto::args::PIN),
                String::from(mdcap_proto::args::PIN_ADD),
                id.clone(),
            ],
            Role::RestorePins => vec![
                String::from(mdcap_proto::args::PIN),
                String::from(mdcap_proto::args::PIN_RESTORE),
            ],
        }
    }
}

/// Something that happened to a child or to the resident.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The resident has started; the first child should be started.
    Begin,
    /// The edge could not start the child it was asked to start; the reason is the system's.
    StartFailed(ChildId, String),
    /// The child printed its `ready` line.
    Ready(ChildId),
    /// A hotkey (or the tray, or `--capture`) asks for a capture.
    Hotkey(Shot),
    /// The child printed `visible` with its two times.
    Visible {
        /// Which child.
        child: ChildId,
        /// Milliseconds from the key until the pixels were held.
        pixels_ms: u32,
        /// Milliseconds from the key until the overlay was on screen.
        visible_ms: u32,
    },
    /// The child printed `done`.
    Done {
        /// Which child.
        child: ChildId,
        /// The capture id the child reported.
        id: String,
        /// What happened to the capture.
        outcome: Outcome,
    },
    /// A child that finished its shot asked to open it from the thumbnail.
    Edit(ChildId, String),
    /// The child printed `failed` with a reason.
    Failed(ChildId, String),
    /// A child whose capture is over says why it is still there.
    Staying(ChildId, Stay),
    /// The child provided diagnostic detail for the log only.
    Diagnostic(ChildId, String),
    /// The recorder acknowledged this picker's Arm.
    RecordingArmed(ChildId, crate::take::Armed),
    /// This picker is about to send Accept.
    RecordingAccepting(ChildId, crate::take::Armed),
    /// The child printed a line the protocol could not read; the text says what was wrong.
    BadLine(ChildId, String),
    /// Writing the capture line to the child's standard input failed.
    WriteFailed(ChildId, String),
    /// The child process ended with this exit code (its output already read).
    Exited(ChildId, u32),
    /// Time has passed; the edge sends this when the [`Standby::deadline`] it was given is reached.
    Tick,
    /// The computer is about to sleep: a countdown must not run out while it does.
    Suspend,
    /// The user wants to quit: a countdown is ended for it, and nothing else is.
    EndCountdown,
    /// Nothing but a notice stands in the way of a quit: it goes.
    EndNotices,
    /// The resident is quitting.
    Quit,
}

impl Event {
    /// The child an event is about, for the events that come from a child.
    pub fn child(&self) -> Option<ChildId> {
        match self {
            Event::StartFailed(c, _)
            | Event::Ready(c)
            | Event::Edit(c, _)
            | Event::Failed(c, _)
            | Event::Staying(c, _)
            | Event::Diagnostic(c, _)
            | Event::RecordingArmed(c, ..)
            | Event::RecordingAccepting(c, ..)
            | Event::BadLine(c, _)
            | Event::WriteFailed(c, _)
            | Event::Exited(c, _)
            | Event::Visible { child: c, .. }
            | Event::Done { child: c, .. } => Some(*c),
            Event::Begin
            | Event::Hotkey(_)
            | Event::Tick
            | Event::Suspend
            | Event::EndCountdown
            | Event::EndNotices
            | Event::Quit => None,
        }
    }
}

/// What the edge must do, in the order given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Start a new `mdcap-app shot --standby` child, known from now on by this id.
    Start(ChildId),
    /// Write this capture's `shot` line to the child.
    Send(ChildId, Shot),
    /// Write the `cancel` line to the child, which is counting down to a delayed capture.
    Cancel(ChildId),
    /// End the child at once and forget it; no event will follow for it.
    Kill(ChildId),
    /// Write the `quit` line to the child.
    SendQuit(ChildId),
    /// Start a long-lived role, outside the job and with no inherited handles.
    StartRole(Role),
    /// Write this line to the resident's log.
    Log(String),
    /// Raise (`true`) or clear (`false`) the tray warning for the capture child.
    Warn(bool),
}

/// Where the current child is in its life.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    /// No child and none wanted yet: before [`Event::Begin`].
    Idle,
    /// A child was started at `since` and has not said `ready`; `pending` is the capture to send
    /// it as soon as it does.
    Starting {
        /// The child.
        child: ChildId,
        /// When the child was started, in the caller's milliseconds.
        since: u64,
        /// The one capture waiting for this child.
        pending: Option<Shot>,
    },
    /// A child is asleep and ready for a capture.
    Ready {
        /// The child.
        child: ChildId,
    },
    /// A capture was sent to the child, which has not said `done` yet.
    Busy {
        /// The child.
        child: ChildId,
        /// The capture that was sent.
        shot: Shot,
        /// When it was sent.
        sent_at: u64,
        /// The child said `visible`.
        visible: bool,
    },
    /// No child, after a failure: the next one is started at `until`.
    Waiting {
        /// When to start the replacement, in the caller's milliseconds.
        until: u64,
        /// A capture asked for during the wait.
        pending: Option<Shot>,
    },
    /// No child: the resident gave up after [`MAX_FAILURES`] failures in a row.
    Stopped,
    /// The resident is quitting; nothing is started again.
    Quitting,
}

/// A child whose capture is over and which may still be running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lingering {
    /// The child.
    pub child: ChildId,
    /// When it is killed, in the caller's milliseconds. `None` for one that only shows a notice.
    pub until: Option<u64>,
}

/// The children's state, changed only by [`Standby::step`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Standby {
    phase: Phase,
    lingering: Vec<Lingering>,
    next_id: ChildId,
    failures: u32,
    captures: u64,
    warned: bool,
    last_failure: Option<String>,
    /// The child whose countdown a sleep cancelled, until its deadline has begun again.
    slept: Option<ChildId>,
}

impl Default for Standby {
    fn default() -> Self {
        Standby::new()
    }
}

impl Standby {
    /// A machine with no child, waiting for [`Event::Begin`].
    pub const fn new() -> Standby {
        Standby {
            phase: Phase::Idle,
            lingering: Vec::new(),
            next_id: 1,
            failures: 0,
            captures: 0,
            warned: false,
            last_failure: None,
            slept: None,
        }
    }

    /// Where the current child is now.
    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    /// The children whose capture is over and which may still be running.
    pub fn lingering(&self) -> &[Lingering] {
        &self.lingering
    }

    /// Whether a child only shows a notice, so that nothing has to wait for it.
    pub fn only_a_notice(&self, child: ChildId) -> bool {
        self.lingering
            .iter()
            .any(|l| l.child == child && l.until.is_none())
    }

    /// How many failures in a row there have been.
    pub fn failures(&self) -> u32 {
        self.failures
    }

    /// How many captures have finished (`done`).
    pub fn captures(&self) -> u64 {
        self.captures
    }

    /// Whether the tray warning for the capture child is up.
    pub fn warned(&self) -> bool {
        self.warned
    }

    /// The reason of the last failure, for the tray and the status file.
    pub fn last_failure(&self) -> Option<&str> {
        self.last_failure.as_deref()
    }

    /// The current child, if there is one.
    pub fn current(&self) -> Option<ChildId> {
        match self.phase {
            Phase::Starting { child, .. } | Phase::Ready { child } | Phase::Busy { child, .. } => {
                Some(child)
            }
            _ => None,
        }
    }

    /// Whether a current child exists.
    pub fn has_child(&self) -> bool {
        self.current().is_some()
    }

    /// Whether a capture is active or waiting for a helper.
    pub fn capture_pending(&self) -> bool {
        matches!(
            self.phase,
            Phase::Busy { .. }
                | Phase::Starting {
                    pending: Some(_),
                    ..
                }
                | Phase::Waiting {
                    pending: Some(_),
                    ..
                }
        )
    }

    /// Whether the capture that is active or waiting is a delayed one of which no picture exists
    /// at `now`: the user is still arranging the screen.
    pub fn counting(&self, now: u64) -> bool {
        match &self.phase {
            Phase::Busy {
                shot,
                sent_at,
                visible: false,
                ..
            } => now < counting_until(shot, *sent_at),
            Phase::Starting {
                pending: Some(shot),
                ..
            }
            | Phase::Waiting {
                pending: Some(shot),
                ..
            } => matches!(shot.mode, Mode::SelectAfterDelay(_)),
            _ => false,
        }
    }

    /// The phase in one word, for the status file and the tray menu: `idle`, `starting`, `ready`,
    /// `busy`, `waiting`, `stopped` or `quitting`.
    pub fn word(&self) -> &'static str {
        match self.phase {
            Phase::Idle => "idle",
            Phase::Starting { .. } => "starting",
            Phase::Ready { .. } => "ready",
            Phase::Busy { .. } => "busy",
            Phase::Waiting { .. } => "waiting",
            Phase::Stopped => "stopped",
            Phase::Quitting => "quitting",
        }
    }

    /// When the edge must send [`Event::Tick`] next, in its milliseconds, or `None` when nothing
    /// is timed.
    ///
    /// Timed are: a starting child, a busy child that has not said `visible`, a back-off wait, and
    /// each lingering child. A resident with only a ready child waits with no time limit at all.
    pub fn deadline(&self) -> Option<u64> {
        let current = match self.phase {
            Phase::Starting { since, .. } => Some(since.saturating_add(READY_TIMEOUT_MS)),
            Phase::Busy {
                sent_at,
                visible: false,
                ref shot,
                ..
            } => Some(visible_by(shot, sent_at)),
            Phase::Waiting { until, .. } => Some(until),
            _ => None,
        };
        self.lingering
            .iter()
            .filter_map(|l| l.until)
            .chain(current)
            .min()
    }

    /// Take in one event at time `now` (milliseconds on any clock that only goes forward) and say
    /// what to do.
    ///
    /// An event that makes no sense (a `ready` from a child the machine does not know, an exit
    /// after a kill) is logged and otherwise ignored, so a confused edge cannot break the machine.
    pub fn step(&mut self, event: Event, now: u64) -> Vec<Action> {
        let mut out = Vec::new();
        if self.phase == Phase::Quitting {
            if let Event::Exited(c, _) = event {
                self.lingering.retain(|l| l.child != c);
            }
            return out;
        }
        match event {
            Event::Quit => {
                if let Some(c) = self.current() {
                    out.push(Action::SendQuit(c));
                }
                self.phase = Phase::Quitting;
            }
            Event::Begin => {
                if self.phase == Phase::Idle {
                    self.phase = self.start(now, None, &mut out);
                }
            }
            Event::Tick => self.tick(now, &mut out),
            Event::Suspend => {
                if self.end_countdown("the computer goes to sleep", now, &mut out)
                    && let Phase::Busy { child, .. } = self.phase
                {
                    self.slept = Some(child);
                }
            }
            Event::EndCountdown => {
                self.end_countdown("mdcap is asked to quit", now, &mut out);
            }
            Event::EndNotices => self.end_notices("mdcap is asked to quit", &mut out),
            Event::Hotkey(shot) => {
                let phase = std::mem::replace(&mut self.phase, Phase::Idle);
                self.phase = self.hotkey(phase, shot, now, &mut out);
            }
            event => {
                let child = event.child().unwrap_or(0);
                if self.lingering.iter().any(|l| l.child == child) {
                    self.lingering_event(child, event, now, &mut out);
                } else if self.current() == Some(child) {
                    let phase = std::mem::replace(&mut self.phase, Phase::Idle);
                    self.phase = self.current_event(phase, event, now, &mut out);
                } else {
                    out.push(Action::Log(format!(
                        "child {child}: {event:?} from a child no longer followed; ignored"
                    )));
                }
            }
        }
        out
    }

    /// An event from a child that has said `done` or `failed`.
    fn lingering_event(&mut self, child: ChildId, event: Event, now: u64, out: &mut Vec<Action>) {
        match event {
            Event::Staying(_, stay) => {
                let until = match stay {
                    Stay::InUse => Some(now.saturating_add(IN_USE_MS)),
                    Stay::Notice => None,
                };
                for lingering in &mut self.lingering {
                    if lingering.child == child {
                        lingering.until = until;
                    }
                }
                // A capture that began meanwhile has taken its place.
                if matches!(self.phase, Phase::Busy { .. }) {
                    self.end_notices("another capture is in progress", out);
                }
            }
            Event::Edit(_, id) => out.push(Action::StartRole(Role::Editor(id))),
            Event::Exited(_, code) => {
                self.lingering.retain(|l| l.child != child);
                out.push(Action::Log(format!(
                    "child {child}: exited with code {code} after its capture"
                )));
            }
            other => out.push(Action::Log(format!(
                "child {child}: {other:?} after done; ignored"
            ))),
        }
    }

    /// An event from the current child.
    fn current_event(
        &mut self,
        phase: Phase,
        event: Event,
        now: u64,
        out: &mut Vec<Action>,
    ) -> Phase {
        match (phase, event) {
            (Phase::Starting { child, pending, .. }, Event::Ready(_)) => match pending {
                Some(shot) => self.send(
                    child,
                    shot,
                    now,
                    "the new child is ready; the waiting capture is sent",
                    out,
                ),
                None => Phase::Ready { child },
            },
            (Phase::Starting { pending, .. }, Event::StartFailed(_, error)) => self.fail(
                format!("could not start the child: {error}"),
                pending,
                now,
                out,
            ),
            (Phase::Starting { pending, .. }, Event::Exited(_, code)) => self.fail(
                format!("the child exited with code {code} before it was ready"),
                pending,
                now,
                out,
            ),
            (Phase::Ready { .. }, Event::Exited(_, code)) => self.fail(
                format!("the standby child exited with code {code} while waiting"),
                None,
                now,
                out,
            ),
            (
                Phase::Busy {
                    child,
                    shot,
                    sent_at,
                    ..
                },
                Event::Visible {
                    pixels_ms,
                    visible_ms,
                    ..
                },
            ) => {
                out.push(Action::Log(format!(
                    "capture visible: mode={} pixels_ms={pixels_ms} visible_ms={visible_ms}",
                    shot.mode.to_text()
                )));
                self.clear_warning(out);
                Phase::Busy {
                    child,
                    shot,
                    sent_at,
                    visible: true,
                }
            }
            (Phase::Busy { child, .. }, Event::Done { id, outcome, .. }) => {
                self.captures += 1;
                self.failures = 0;
                self.last_failure = None;
                out.push(Action::Log(format!(
                    "capture done: id={id} outcome={} (capture {})",
                    outcome.to_text(),
                    self.captures
                )));
                self.linger(child, now);
                match outcome {
                    Outcome::OpenedInEditor => out.push(Action::StartRole(Role::Editor(id))),
                    Outcome::Pinned => out.push(Action::StartRole(Role::Pin(id))),
                    _ => {}
                }
                self.start(now, None, out)
            }
            // The capture is over with it, as with `done`: what the child still shows about it
            // must not take a key from the user.
            (Phase::Busy { child, .. }, Event::Failed(_, reason)) => {
                out.push(Action::Log(format!("capture failed: {reason}")));
                self.last_failure = Some(reason);
                self.linger(child, now);
                self.start(now, None, out)
            }
            (Phase::Busy { child, shot, .. }, Event::WriteFailed(_, error)) => {
                out.push(Action::Kill(child));
                self.fail(
                    format!("could not write to the child: {error}"),
                    Some(shot),
                    now,
                    out,
                )
            }
            (Phase::Busy { .. }, Event::Exited(_, code)) => self.fail(
                format!("the child exited with code {code} during a capture, before done"),
                None,
                now,
                out,
            ),
            (phase, Event::BadLine(_, text)) => {
                out.push(Action::Log(format!("child: unreadable line: {text}")));
                phase
            }
            (phase, Event::Diagnostic(_, text)) => {
                out.push(Action::Log(format!("child: {text}")));
                phase
            }
            (phase, event) => {
                out.push(Action::Log(format!(
                    "child: {event:?} while {}; ignored",
                    describe(&phase)
                )));
                phase
            }
        }
    }

    /// Cancels the countdown to a delayed capture, or drops a delayed capture that still waits
    /// for its child. Says whether there was one.
    fn end_countdown(&mut self, why: &str, now: u64, out: &mut Vec<Action>) -> bool {
        if !self.counting(now) {
            return false;
        }
        match &mut self.phase {
            Phase::Busy {
                child,
                shot,
                sent_at,
                ..
            } => {
                out.push(Action::Cancel(*child));
                // Had it just ended, it is on its way to the screen: from now on this is a
                // capture in progress with the ordinary deadline.
                shot.mode = Mode::Select;
                *sent_at = now;
            }
            Phase::Starting { pending, .. } | Phase::Waiting { pending, .. } => *pending = None,
            _ => {}
        }
        out.push(Action::Log(format!(
            "delayed capture: its countdown is cancelled ({why})"
        )));
        true
    }

    /// The child's capture is over; it has a moment to end by itself.
    fn linger(&mut self, child: ChildId, now: u64) {
        self.lingering.push(Lingering {
            child,
            until: Some(now.saturating_add(LINGER_MS)),
        });
    }

    /// Forgets the children that only show a notice, and names them. The caller has them killed.
    fn take_notices(&mut self) -> Vec<ChildId> {
        let (notices, keep): (Vec<_>, Vec<_>) =
            self.lingering.iter().partition(|l| l.until.is_none());
        self.lingering = keep;
        notices.into_iter().map(|l| l.child).collect()
    }

    fn end_notices(&mut self, why: &str, out: &mut Vec<Action>) {
        let notices = self.take_notices();
        out.extend(notices.iter().map(|&notice| Action::Kill(notice)));
        Self::log_notices(&notices, why, out);
    }

    fn log_notices(notices: &[ChildId], why: &str, out: &mut Vec<Action>) {
        for child in notices {
            out.push(Action::Log(format!(
                "child {child}: its notice is taken away ({why})"
            )));
        }
    }

    /// Time has passed: kill lingering children past their time and act on a missed deadline.
    fn tick(&mut self, now: u64, out: &mut Vec<Action>) {
        let (late, keep): (Vec<_>, Vec<_>) = self
            .lingering
            .iter()
            .partition(|l| l.until.is_some_and(|until| now >= until));
        self.lingering = keep;
        for Lingering { child, .. } in late {
            out.push(Action::Kill(child));
            out.push(Action::Log(format!(
                "child {child}: its capture is over and its time is up; killed"
            )));
        }
        let phase = std::mem::replace(&mut self.phase, Phase::Idle);
        self.phase = match phase {
            Phase::Busy {
                child,
                shot,
                sent_at,
                visible: false,
            } if now >= visible_by(&shot, sent_at) && self.slept == Some(child) => {
                self.slept = None;
                out.push(Action::Log(String::from(
                    "child: its deadline passed over a sleep; it begins again",
                )));
                Phase::Busy {
                    child,
                    shot,
                    sent_at: now,
                    visible: false,
                }
            }
            Phase::Starting {
                child,
                since,
                pending,
            } if now >= since.saturating_add(READY_TIMEOUT_MS) => {
                out.push(Action::Kill(child));
                self.fail(
                    format!(
                        "the child did not say ready within {} s",
                        READY_TIMEOUT_MS / 1000
                    ),
                    pending,
                    now,
                    out,
                )
            }
            Phase::Busy {
                child,
                ref shot,
                sent_at,
                visible: false,
                ..
            } if now >= visible_by(shot, sent_at) => {
                out.push(Action::Kill(child));
                if !self.warned {
                    self.warned = true;
                    out.push(Action::Warn(true));
                }
                self.fail(
                    format!(
                        "the child showed no overlay (no visible) within {} s of the key",
                        VISIBLE_TIMEOUT_MS / 1000
                    ),
                    None,
                    now,
                    out,
                )
            }
            Phase::Waiting { until, pending } if now >= until => self.start(now, pending, out),
            other => other,
        };
    }

    /// A capture was asked for in `phase`.
    fn hotkey(&mut self, phase: Phase, shot: Shot, now: u64, out: &mut Vec<Action>) -> Phase {
        let ignored = |out: &mut Vec<Action>, why: &str| {
            out.push(Action::Log(format!("hotkey: {why}; this press is ignored")));
        };
        match phase {
            Phase::Ready { child } => {
                self.send(child, shot, now, "the standby child is ready", out)
            }
            Phase::Starting {
                child,
                since,
                pending: None,
            } => {
                out.push(Action::Log(String::from(
                    "hotkey: the child is still starting; the capture is sent when it is ready (gap)",
                )));
                Phase::Starting {
                    child,
                    since,
                    pending: Some(shot),
                }
            }
            p @ Phase::Starting {
                pending: Some(_), ..
            } => {
                ignored(out, "a capture is already waiting for the child");
                p
            }
            Phase::Busy {
                child,
                shot: counting,
                sent_at,
                visible: false,
            } if now < counting_until(&counting, sent_at) => {
                if counting.mode == shot.mode && counting.after == shot.after {
                    out.push(Action::Cancel(child));
                    out.push(Action::Log(format!(
                        "hotkey: the same delayed capture again; its countdown is cancelled ({})",
                        counting.mode.to_text()
                    )));
                    // Cancelled or, had it just ended, on its way to the screen: either way this
                    // is from now on a capture in progress with the ordinary deadline.
                    Phase::Busy {
                        child,
                        shot: Shot {
                            mode: Mode::Select,
                            ..counting
                        },
                        sent_at: now,
                        visible: false,
                    }
                } else {
                    self.send(
                        child,
                        shot,
                        now,
                        "in place of the delayed capture that was counting down",
                        out,
                    )
                }
            }
            p @ Phase::Busy { .. } => {
                ignored(out, "a capture is in progress");
                p
            }
            Phase::Waiting { pending: None, .. } => {
                out.push(Action::Log(String::from(
                    "hotkey: no child during the back-off; one is started now for this capture",
                )));
                self.start(now, Some(shot), out)
            }
            p @ Phase::Waiting {
                pending: Some(_), ..
            } => {
                ignored(out, "a capture is already waiting for the child");
                p
            }
            Phase::Stopped => {
                out.push(Action::Log(String::from(
                    "hotkey: restarts had stopped; trying again with a new child",
                )));
                self.failures = 0;
                self.start(now, Some(shot), out)
            }
            Phase::Idle => {
                out.push(Action::Log(String::from(
                    "hotkey: no child yet; one is started now for this capture",
                )));
                self.start(now, Some(shot), out)
            }
            Phase::Quitting => Phase::Quitting,
        }
    }

    /// Ask for a new child and wait for its ready line.
    fn start(&mut self, now: u64, pending: Option<Shot>, out: &mut Vec<Action>) -> Phase {
        let child = self.next_id;
        self.next_id += 1;
        out.push(Action::Start(child));
        Phase::Starting {
            child,
            since: now,
            pending,
        }
    }

    /// Send a capture to the ready child. The send comes first and the log line after it, so
    /// nothing but the end of an old notice stands between the key and the line on the pipe. A ready child serving a key also
    /// ends any run of failures.
    fn send(
        &mut self,
        child: ChildId,
        shot: Shot,
        now: u64,
        why: &str,
        out: &mut Vec<Action>,
    ) -> Phase {
        // One notice at a time, and the overlay needs the `Esc` one may hold.
        let notices = self.take_notices();
        out.extend(notices.iter().map(|&notice| Action::Kill(notice)));
        out.push(Action::Send(child, shot.clone()));
        Self::log_notices(&notices, "another capture begins", out);
        if self.failures > 0 {
            out.push(Action::Log(format!(
                "child: a ready child served the key; {} earlier failure(s) forgotten",
                self.failures
            )));
            self.failures = 0;
        }
        out.push(Action::Log(format!(
            "capture sent: mode={} after={} ({why})",
            shot.mode.to_text(),
            shot.after.to_text()
        )));
        Phase::Busy {
            child,
            shot,
            sent_at: now,
            visible: false,
        }
    }

    /// Lower the warning if it is up: a capture worked again.
    fn clear_warning(&mut self, out: &mut Vec<Action>) {
        if self.warned {
            self.warned = false;
            out.push(Action::Warn(false));
        }
    }

    /// Count a failure and decide on the replacement: now, after a wait, or not until a hotkey.
    fn fail(
        &mut self,
        reason: String,
        pending: Option<Shot>,
        now: u64,
        out: &mut Vec<Action>,
    ) -> Phase {
        self.failures += 1;
        out.push(Action::Log(format!(
            "child failed ({} in a row): {reason}",
            self.failures
        )));
        self.last_failure = Some(reason);
        if self.failures >= MAX_FAILURES {
            out.push(Action::Log(format!(
                "child: {MAX_FAILURES} failures in a row; no more restarts until the next hotkey"
            )));
            if pending.is_some() {
                out.push(Action::Log(String::from(
                    "child: the waiting capture is dropped",
                )));
            }
            if !self.warned {
                self.warned = true;
                out.push(Action::Warn(true));
            }
            return Phase::Stopped;
        }
        match backoff(self.failures) {
            0 => self.start(now, pending, out),
            delay => {
                out.push(Action::Log(format!("child: replaced in {delay} ms")));
                Phase::Waiting {
                    until: now.saturating_add(delay),
                    pending,
                }
            }
        }
    }
}

/// Until when a capture sent at `sent_at` counts down before it takes its picture: `sent_at`
/// itself for one without a delay.
fn counting_until(shot: &Shot, sent_at: u64) -> u64 {
    match shot.mode {
        Mode::SelectAfterDelay(seconds) => {
            sent_at.saturating_add(u64::from(seconds).saturating_mul(1000))
        }
        _ => sent_at,
    }
}

/// When a capture sent at `sent_at` must have said `visible`.
fn visible_by(shot: &Shot, sent_at: u64) -> u64 {
    counting_until(shot, sent_at).saturating_add(VISIBLE_TIMEOUT_MS)
}

/// The wait in milliseconds before the replacement after `failures` failures in a row.
///
/// Zero after the first (a crash once is replaced at once, so the next key is still fast),
/// [`RETRY_DELAY_MS`] after the second, and doubling after that (not reached with
/// [`MAX_FAILURES`] at three, but defined so the rule does not change if it is raised).
pub fn backoff(failures: u32) -> u64 {
    match failures {
        0 | 1 => 0,
        n => RETRY_DELAY_MS.saturating_mul(1u64 << (n - 2).min(16)),
    }
}

/// A phase in a few words, for the log.
fn describe(phase: &Phase) -> &'static str {
    match phase {
        Phase::Idle => "no child was started yet",
        Phase::Starting { .. } => "the child is starting",
        Phase::Ready { .. } => "the child is ready",
        Phase::Busy { .. } => "a capture is in progress",
        Phase::Waiting { .. } => "waiting to restart",
        Phase::Stopped => "restarts are stopped",
        Phase::Quitting => "quitting",
    }
}

#[cfg(test)]
#[path = "standby_tests.rs"]
mod tests;
