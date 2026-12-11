//! The resident's one model of the outstanding recorder take.
//!
//! The resident learns about a take from three places that do not share a clock or a queue: the
//! lines its own picker child writes, the snapshots the watcher reads from the recorder's pipe,
//! and probes of the recorder process itself. [`Take`] folds all three into one value, so every
//! decision about the Record key, the tray menu and an editor that wants to open is made from
//! the same state:
//!
//! ```text
//!            press, recorder exists, no snapshot
//!   Idle ───────────────────────────────────────────▶ Probing
//!    │ ▲ ▲                                              │ snapshot: live take ─▶ Live (+ Stop)
//!    │ │ └── picker ended before Accept ── Picking ◀────┤ snapshot: idle ──────▶ Picking (Start)
//!    │ │                                    ▲   │       └ unreachable ─────────▶ Idle (+ notice)
//!    │ │ press, free ───────────────────────┘   │ picker says "accepting", or a snapshot
//!    │ │                                        ▼ shows its attempt past Accept
//!    │ └── terminal snapshot of this take, ── Live
//!    │     a newer snapshot without it, or      ▲
//!    │     the recorder process is gone         │
//!    └── snapshot: someone's take is live ──────┘   (tray restart, another picker)
//! ```
//!
//! The rules the shape gives, each checked in the tests below against a simulated recorder with
//! delayed, reordered and lost observations:
//!
//! - **Never Start over a take.** [`Take::action`] answers [`RecordAction::Start`] only from
//!   `Idle`, with no capture pending, and with either a current snapshot that shows the recorder
//!   at rest or no recorder process at all. `Live` is left only on evidence that the take is
//!   over; losing contact with the recorder is not evidence, so the state survives it.
//! - **A Stop is bound to its take.** A Stop that cannot be addressed yet waits in the `stop`
//!   slot *inside* `Picking` or `Live`. Leaving the variant drops the slot, so a Stop can never
//!   leak into a later take, and a slot that is still waiting at its deadline becomes a notice.
//!   A Stop that can be addressed is handed to the watcher as a [`StopOrder`], and the watcher
//!   answers every order with a delivery, a proof that it is obsolete, or a failure event.
//! - **Record comes back.** `Probing` and the `stop` slot have deadlines, `Picking` ends when the
//!   picker child ends, and `Live` ends when the recorder process ends (probed once a second).
//!   Nothing waits for a message that may never come.
//! - **An editor waits for `Idle`.** [`Take::outstanding`] is the whole question.
//! - **A waiting Stop is never dropped in silence.** A second press in an open picker also
//!   tells the picker to cancel. If a take turns out to be live when that picker ends without
//!   having named it, the take is someone else's: it is not stopped, and the user is told.
//! - **A silent recorder can be ended.** A known recorder process that stays alive without
//!   answering marks `Live` as unresponsive, and only then does the tray offer to end that
//!   process, by its identity.
//!
//! "Finishing" is not a variant: it is `Live` whose current snapshot is past the point where a
//! Stop means anything, and [`Take::action`] answers [`RecordAction::Wait`] for it.
//!
//! No I/O and no clock here: the edge passes the time and carries out the returned [`Effect`]s.

use mdcap_proto::recording::{
    AttemptId, DesiredState, Phase, ProcessIdentity, Selection, SessionToken, Status,
};

use crate::standby::{ChildId, Shot};

/// How long a Stop may wait for its take's identity before the user is told it failed.
pub const STOP_WAIT_MS: u64 = 12_000;
/// How long a press may wait for the recorder to say what it is doing. The watcher reports
/// the end of every attachment episode well inside this (three attempts of at most about
/// six seconds each), so this is only the backstop for a watcher that reports nothing.
pub const PROBE_WAIT_MS: u64 = 30_000;

/// The notice when a Stop could not be delivered.
pub const STOP_FAILED: &str = "Could not stop the recording.";
/// The notice when a recorder process exists, does not answer, and could not be identified,
/// so the tray cannot offer to end it.
pub const UNREACHABLE: &str = "Could not reach the recorder. A recording may still be active. If it does not end, end the mdcap-app.exe process whose command line starts with \"record\" in Task Manager (Details).";
/// How long a silent recorder process may still simply be exiting. A recorder closes its pipe
/// before it has left, so silence alone is not a hang: only a process the exit probe still
/// finds alive after this is called unresponsive.
pub const UNRESPONSIVE_GRACE_MS: u64 = 5_000;

/// The notice when a verified recorder process is alive but does not answer. The tray menu
/// then offers "End recording".
pub const UNRESPONSIVE: &str = "The recorder is not responding. To end it, choose End recording in the mdcap tray menu. What it recorded so far is kept.";
/// The notice when an open picker did not obey a second press of Record.
pub const PICK_CANCEL_FAILED: &str =
    "Could not close the recording picker. Press Esc in the picker to cancel it.";

/// One take: an attempt within a recorder session. Stable from Arm to the terminal status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TakeKey {
    pub session: SessionToken,
    pub attempt: AttemptId,
}

impl TakeKey {
    fn of(status: &Status) -> Option<TakeKey> {
        status.selection.map(|selection| TakeKey {
            session: status.session,
            attempt: selection.attempt,
        })
    }
}

/// What a Stop is aimed at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopTarget {
    /// The Record key: this take, whatever its current region, before or after Accept.
    Attempt(TakeKey),
    /// The tray menu: exactly the selection the menu displayed. A retarget makes it obsolete.
    Selection(SessionToken, Selection),
}

impl StopTarget {
    pub fn key(self) -> TakeKey {
        match self {
            StopTarget::Attempt(key) => key,
            StopTarget::Selection(session, selection) => TakeKey {
                session,
                attempt: selection.attempt,
            },
        }
    }
}

/// A Stop for the watcher to deliver.
///
/// `floor` is the recorder's status sequence at which the sender knew the target existed. A
/// snapshot of the same session below it is older than the order and proves nothing about it.
/// `process` is the recorder process that held the target, when known: a snapshot from a newer
/// recorder process proves the target's recorder is gone, and one from an older process proves
/// nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StopOrder {
    pub target: StopTarget,
    pub floor: u64,
    pub process: Option<ProcessIdentity>,
}

/// What the watcher does with a [`StopOrder`] given its latest snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// Cancel the armed attempt.
    Cancel(AttemptId),
    /// Cancel exactly this armed selection, or stop it if Accept crossed.
    StopSelection(Selection),
    /// Ask the running take to stop.
    Stop(Selection),
    /// The snapshot cannot decide yet: it is older than the order, or from an older recorder.
    Wait,
    /// The target is already stopping, over, or was replaced. Nothing is left to stop.
    Obsolete,
}

impl StopOrder {
    /// The command for this order, decided from one snapshot and the recorder process it was
    /// read from.
    pub fn delivery(self, status: &Status, from: Option<ProcessIdentity>) -> Delivery {
        let key = self.target.key();
        if let (Some(ours), Some(seen)) = (self.process, from)
            && ours != seen
        {
            // One recorder runs at a time. A newer process answering means ours has exited,
            // and its take with it. An older one is a connection that has not closed yet.
            return if seen.created_at > ours.created_at {
                Delivery::Obsolete
            } else {
                Delivery::Wait
            };
        }
        if status.session != key.session {
            return Delivery::Wait;
        }
        let shown = status
            .selection
            .filter(|selection| selection.attempt == key.attempt);
        let Some(selection) = shown else {
            return if status.sequence < self.floor {
                Delivery::Wait
            } else {
                Delivery::Obsolete
            };
        };
        if let StopTarget::Selection(_, wanted) = self.target
            && wanted != selection
        {
            // The picker moved on from what the menu displayed, or the snapshot predates it.
            return if wanted.generation > selection.generation {
                Delivery::Wait
            } else {
                Delivery::Obsolete
            };
        }
        if status.desired == Some(DesiredState::Stopped) {
            return Delivery::Obsolete;
        }
        match (status.phase, self.target) {
            (Phase::Arming | Phase::Armed, StopTarget::Attempt(key)) => {
                Delivery::Cancel(key.attempt)
            }
            (Phase::Arming | Phase::Armed, StopTarget::Selection(..)) => {
                Delivery::StopSelection(selection)
            }
            (Phase::Starting | Phase::Running | Phase::Paused, _) => Delivery::Stop(selection),
            _ => Delivery::Obsolete,
        }
    }
}

/// What the picker reported when the recorder acknowledged its Arm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Armed {
    pub key: TakeKey,
    /// The recorder process that holds the attempt.
    pub process: ProcessIdentity,
    /// The status sequence of the Arm acknowledgement.
    pub sequence: u64,
}

impl Armed {
    fn stop(self, floor: u64) -> StopOrder {
        StopOrder {
            target: StopTarget::Attempt(self.key),
            floor,
            process: Some(self.process),
        }
    }
}

/// The outstanding take. See the module text for the transitions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Take {
    /// Nothing is outstanding.
    #[default]
    Idle,
    /// A press found a recorder process the resident holds no snapshot of. The press waits:
    /// it becomes a Stop if a take turns out to be live and a Start if the recorder is at rest.
    Probing { press: Shot, deadline: u64 },
    /// The resident's picker is open. The recorder holds nothing durable for it yet, so the
    /// picker ending (cancel, failure, crash) returns to `Idle`.
    Picking {
        /// The standby child that runs the picker, once the pick line was written to it.
        picker: Option<ChildId>,
        /// The attempt, once the recorder acknowledged Arm.
        armed: Option<Armed>,
        /// When a Stop pressed before `armed` was known gives up.
        stop: Option<u64>,
    },
    /// A take is, or may be, alive in the recorder. Only evidence that it is over leaves here.
    Live {
        /// Which take. `None` when a recorder is known to be alive but has not named a take:
        /// a picker reported a start without naming it, or the recorder does not answer.
        key: Option<TakeKey>,
        /// The recorder process, for the exit probe.
        process: Option<ProcessIdentity>,
        /// Snapshots of the take's session below this sequence predate the take. `None` once a
        /// snapshot has shown the take.
        floor: Option<u64>,
        /// When a Stop pressed before `key` was known gives up.
        stop: Option<u64>,
        /// The recorder process is alive but did not answer a Stop or a question. While this
        /// holds, the tray offers to end that process. Any snapshot from it clears it.
        unresponsive: bool,
        /// The recorder process went silent and may be hanging or merely exiting. If the exit
        /// probe still finds it alive at this time, it is unresponsive.
        suspect: Option<u64>,
    },
}

/// What a press of Record, or the tray's Record item, does right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordAction {
    /// Nothing is in the way: open the picker.
    Start,
    /// A take is outstanding and addressable: stop it.
    Stop {
        /// The order a key press sends.
        order: StopOrder,
        /// The exact selection a current snapshot shows, which the menu binds its item to.
        shown: Option<Selection>,
    },
    /// A take is outstanding but cannot be named yet: the Stop waits in the take's slot.
    StopLater,
    /// A recorder exists that the resident knows nothing about: ask it first.
    Probe,
    /// The take is already finishing, or a capture is in progress: nothing to do.
    Wait,
}

impl RecordAction {
    /// Whether the tray shows "Stop recording" for this action.
    pub fn offers_stop(self) -> bool {
        matches!(self, RecordAction::Stop { .. } | RecordAction::StopLater)
    }
}

/// What the tray menu displayed for its Stop item, kept while the popup is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShownStop {
    /// A current snapshot's exact selection.
    Selection(SessionToken, Selection, u64),
    /// The take the resident knew of without a current snapshot.
    Take(TakeKey),
    /// A take that could not be named yet.
    Unnamed,
}

/// What the edge knows at the moment of a decision.
#[derive(Clone, Copy, Debug)]
pub struct Env<'a> {
    /// The recorder's snapshot, only while the watch connection that delivered it is up.
    pub snapshot: Option<&'a Status>,
    /// The recorder process `snapshot` was read from.
    pub process: Option<ProcessIdentity>,
    /// A capture (screenshot or pick) is between its key press and its `done`.
    pub standby_busy: bool,
    /// The watcher is attaching.
    pub connecting: bool,
    /// A recorder process holds the instance's singleton.
    pub recorder_exists: bool,
}

/// Something for the edge to carry out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Send this pick to the standby child.
    Dispatch(Shot),
    /// Tell the picker in this standby child to cancel, as Escape would.
    CancelPick(ChildId),
    /// Hand this Stop to the watcher.
    SendStop(StopOrder),
    /// Ask the watcher for one bounded rediscovery of the recorder.
    Reattach,
    /// Tell the user.
    Notice(&'static str),
}

fn at_rest(phase: Phase) -> bool {
    matches!(
        phase,
        Phase::Idle | Phase::Finished | Phase::Cancelled | Phase::Discarded | Phase::Failed
    )
}

fn arming(phase: Phase) -> bool {
    matches!(phase, Phase::Arming | Phase::Armed)
}

/// Past Accept and not at rest. An unknown phase counts: never Start over what is not understood.
fn live(phase: Phase) -> bool {
    !at_rest(phase) && !arming(phase)
}

const PICKING: Take = Take::Picking {
    picker: None,
    armed: None,
    stop: None,
};

impl Take {
    fn alive(key: Option<TakeKey>, process: Option<ProcessIdentity>, floor: Option<u64>) -> Take {
        Take::Live {
            key,
            process,
            floor,
            stop: None,
            unresponsive: false,
            suspect: None,
        }
    }

    /// Whether anything is outstanding. An editor may open only when nothing is.
    pub fn outstanding(&self) -> bool {
        !matches!(self, Take::Idle)
    }

    /// Whether a take is, or may be, alive in the recorder.
    pub fn is_live(&self) -> bool {
        matches!(self, Take::Live { .. })
    }

    /// The recorder process to probe, and whether the probe should run at all.
    pub fn probe_target(&self) -> Option<Option<ProcessIdentity>> {
        match self {
            Take::Live { process, .. } => Some(*process),
            _ => None,
        }
    }

    /// The recorder process the tray may offer to end: alive by the probe, known by identity,
    /// and silent. `None` in every other state, so the item cannot appear otherwise.
    pub fn end_offer(&self) -> Option<ProcessIdentity> {
        match self {
            Take::Live {
                process: Some(process),
                unresponsive: true,
                ..
            } => Some(*process),
            _ => None,
        }
    }

    /// The take's recorder went silent: a Stop was not answered, or nothing named the take.
    /// With a known recorder process this starts the wait that tells a hang from an exit
    /// ([`UNRESPONSIVE_GRACE_MS`]); whether it did. Without one there is nothing to wait for
    /// and the caller reports the failure itself.
    pub fn suspect(&mut self, now_ms: u64) -> bool {
        match self {
            Take::Live {
                process: Some(_),
                unresponsive,
                suspect,
                ..
            } => {
                if !*unresponsive {
                    suspect.get_or_insert(now_ms.saturating_add(UNRESPONSIVE_GRACE_MS));
                }
                true
            }
            _ => false,
        }
    }

    /// The earliest deadline the edge must wake for.
    pub fn deadline(&self) -> Option<u64> {
        match self {
            Take::Probing { deadline, .. } => Some(*deadline),
            Take::Picking { stop, .. } => *stop,
            Take::Live { stop, suspect, .. } => [*stop, *suspect].into_iter().flatten().min(),
            Take::Idle => None,
        }
    }

    /// The take's identity, when it is known.
    pub fn key(&self) -> Option<TakeKey> {
        match self {
            Take::Picking { armed, .. } => armed.map(|armed| armed.key),
            Take::Live { key, .. } => *key,
            _ => None,
        }
    }

    /// Whether a Stop is waiting in this state's slot.
    pub fn stop_waiting(&self) -> bool {
        matches!(
            self,
            Take::Picking { stop: Some(_), .. } | Take::Live { stop: Some(_), .. }
        )
    }

    fn floor(&self) -> u64 {
        match self {
            Take::Picking { armed, .. } => armed.map_or(0, |armed| armed.sequence),
            Take::Live { floor, .. } => floor.unwrap_or(0),
            _ => 0,
        }
    }

    fn process(&self) -> Option<ProcessIdentity> {
        match self {
            Take::Picking { armed, .. } => armed.map(|armed| armed.process),
            Take::Live { process, .. } => *process,
            _ => None,
        }
    }

    /// What Record does now. Never [`RecordAction::Start`] while a take may be alive.
    pub fn action(&self, env: Env<'_>) -> RecordAction {
        let stop_shown = |key: TakeKey, status: &Status, process| {
            let order = StopOrder {
                target: StopTarget::Attempt(key),
                floor: status.sequence,
                process,
            };
            match order.delivery(status, env.process) {
                Delivery::Obsolete => RecordAction::Wait,
                _ => RecordAction::Stop {
                    order,
                    shown: status.selection,
                },
            }
        };
        match self {
            Take::Probing { .. } => RecordAction::Wait,
            Take::Picking { .. } | Take::Live { .. } => {
                let Some(key) = self.key() else {
                    // Unnamed. A current snapshot that names nothing either shows a recorder
                    // with nothing a Stop could be addressed to.
                    return match env.snapshot {
                        Some(status) if status.selection.is_none() && self.is_live() => {
                            RecordAction::Wait
                        }
                        _ => RecordAction::StopLater,
                    };
                };
                match env
                    .snapshot
                    .filter(|status| TakeKey::of(status) == Some(key))
                {
                    Some(status) => stop_shown(key, status, self.process()),
                    // Not in a current snapshot: the watcher finds the take or reports failure.
                    None => RecordAction::Stop {
                        order: StopOrder {
                            target: StopTarget::Attempt(key),
                            floor: self.floor(),
                            process: self.process(),
                        },
                        shown: None,
                    },
                }
            }
            Take::Idle => match env.snapshot {
                Some(status) if at_rest(status.phase) => {
                    if env.standby_busy {
                        RecordAction::Wait
                    } else {
                        RecordAction::Start
                    }
                }
                // Another picker is arming, or a take the model has not folded in yet.
                Some(status) => match TakeKey::of(status) {
                    Some(key) => stop_shown(key, status, env.process),
                    None => RecordAction::Wait,
                },
                None if env.standby_busy => RecordAction::Wait,
                None if env.connecting || env.recorder_exists => RecordAction::Probe,
                None => RecordAction::Start,
            },
        }
    }

    /// What the menu's Stop item is bound to, for the action the menu was built from.
    pub fn shown_stop(&self, action: RecordAction, env: Env<'_>) -> Option<ShownStop> {
        match action {
            RecordAction::Stop { order, shown } => Some(match (shown, env.snapshot) {
                (Some(selection), Some(status)) => {
                    ShownStop::Selection(status.session, selection, status.sequence)
                }
                _ => ShownStop::Take(order.target.key()),
            }),
            RecordAction::StopLater => Some(ShownStop::Unnamed),
            _ => None,
        }
    }

    fn send(order: StopOrder, shown: Option<Selection>) -> Vec<Effect> {
        if shown.is_some() {
            vec![Effect::SendStop(order)]
        } else {
            vec![Effect::SendStop(order), Effect::Reattach]
        }
    }

    /// Record was pressed (key, tray click or `--capture`).
    pub fn press(&mut self, shot: Shot, env: Env<'_>, now_ms: u64) -> Vec<Effect> {
        match self.action(env) {
            RecordAction::Start => {
                *self = PICKING;
                vec![Effect::Dispatch(shot)]
            }
            RecordAction::Stop { order, shown } => Self::send(order, shown),
            RecordAction::StopLater => self.stop_later(now_ms),
            RecordAction::Probe => {
                *self = Take::Probing {
                    press: shot,
                    deadline: now_ms.saturating_add(PROBE_WAIT_MS),
                };
                vec![Effect::Reattach]
            }
            RecordAction::Wait => Vec::new(),
        }
    }

    /// A Stop for a take that cannot be named yet. In an open picker that has not armed, it
    /// also cancels the picker itself, as Escape would: nothing is recording, so the second
    /// press must not end in a "could not stop" notice twelve seconds later.
    fn stop_later(&mut self, now_ms: u64) -> Vec<Effect> {
        match self {
            Take::Picking { picker, stop, .. } => {
                stop.get_or_insert(now_ms.saturating_add(STOP_WAIT_MS));
                picker.map(Effect::CancelPick).into_iter().collect()
            }
            Take::Live { stop, .. } => {
                stop.get_or_insert(now_ms.saturating_add(STOP_WAIT_MS));
                vec![Effect::Reattach]
            }
            _ => Vec::new(),
        }
    }

    /// The menu's Stop item was chosen. Only the take the menu displayed is stopped.
    pub fn menu_stop(&mut self, shown: ShownStop, env: Env<'_>, now_ms: u64) -> Vec<Effect> {
        let current = self.action(env);
        match (shown, current) {
            (
                ShownStop::Selection(session, selection, sequence),
                RecordAction::Stop { order, .. },
            ) if order.target.key().session == session
                && order.target.key().attempt == selection.attempt =>
            {
                vec![Effect::SendStop(StopOrder {
                    target: StopTarget::Selection(session, selection),
                    floor: sequence,
                    process: order.process,
                })]
            }
            (ShownStop::Take(key), RecordAction::Stop { order, shown })
                if order.target.key() == key =>
            {
                Self::send(order, shown)
            }
            // The unnamed take got its name while the menu was open: it is still that take,
            // because the slot's variant was never left.
            (ShownStop::Unnamed, RecordAction::Stop { order, shown }) => Self::send(order, shown),
            (ShownStop::Unnamed, RecordAction::StopLater) => self.stop_later(now_ms),
            _ => Vec::new(),
        }
    }

    /// The pick line was written to standby child `child`. A Stop pressed while the pick was
    /// still waiting for its child cancels the picker now.
    pub fn picker_sent(&mut self, child: ChildId) -> Vec<Effect> {
        if let Take::Picking {
            picker,
            armed,
            stop,
        } = self
        {
            *picker = Some(child);
            *armed = None;
            if stop.is_some() {
                return vec![Effect::CancelPick(child)];
            }
        }
        Vec::new()
    }

    fn is_picker(&self, child: ChildId) -> bool {
        matches!(self, Take::Picking { picker, .. } if *picker == Some(child))
    }

    /// The picker's Arm was acknowledged.
    pub fn picker_armed(&mut self, child: ChildId, armed: Armed) -> Vec<Effect> {
        if !self.is_picker(child) {
            return Vec::new();
        }
        let Take::Picking {
            armed: slot, stop, ..
        } = self
        else {
            return Vec::new();
        };
        *slot = Some(armed);
        if stop.take().is_some() {
            return vec![
                Effect::SendStop(armed.stop(armed.sequence)),
                Effect::Reattach,
            ];
        }
        Vec::new()
    }

    /// The picker is about to send Accept: from here the recorder may hold a take even if the
    /// picker dies.
    pub fn picker_accepting(&mut self, child: ChildId, armed: Armed) -> Vec<Effect> {
        let ours = self.is_picker(child);
        match self {
            Take::Picking { stop, .. } if ours => {
                let waiting = stop.is_some();
                *self = Take::alive(Some(armed.key), Some(armed.process), Some(armed.sequence));
                if waiting {
                    vec![
                        Effect::SendStop(armed.stop(armed.sequence)),
                        Effect::Reattach,
                    ]
                } else {
                    Vec::new()
                }
            }
            // A snapshot already promoted this take; the line only adds the process.
            Take::Live { key, process, .. } if *key == Some(armed.key) => {
                process.get_or_insert(armed.process);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// The picker reported that the recorder owns the take now.
    pub fn picker_started(&mut self, child: ChildId) -> Vec<Effect> {
        if !self.is_picker(child) {
            return Vec::new();
        }
        let Take::Picking { armed, stop, .. } = self else {
            return Vec::new();
        };
        let (armed, stop) = (*armed, *stop);
        *self = Take::alive(
            armed.map(|armed| armed.key),
            armed.map(|armed| armed.process),
            armed.map(|armed| armed.sequence),
        );
        match (armed, stop) {
            (Some(armed), Some(_)) => vec![
                Effect::SendStop(armed.stop(armed.sequence)),
                Effect::Reattach,
            ],
            // Still unnamed: keep waiting for a snapshot to name it.
            (None, Some(deadline)) => {
                if let Take::Live { stop, .. } = self {
                    *stop = Some(deadline);
                }
                vec![Effect::Reattach]
            }
            _ => Vec::new(),
        }
    }

    /// The picker `child` ended without the recorder owning a take: cancelled, failed or gone.
    /// Whether this was our picker.
    pub fn picker_ended(&mut self, child: ChildId) -> bool {
        let ours = self.is_picker(child);
        if ours {
            *self = Take::Idle;
        }
        ours
    }

    /// No capture is pending in the standby machine, so no picker of ours exists. Whether a
    /// pick was dropped.
    pub fn standby_idle(&mut self) -> bool {
        let picking = matches!(self, Take::Picking { .. });
        if picking {
            *self = Take::Idle;
        }
        picking
    }

    /// A snapshot arrived from the recorder process `process`.
    pub fn observe(
        &mut self,
        status: &Status,
        process: Option<ProcessIdentity>,
        standby_busy: bool,
    ) -> Vec<Effect> {
        let shown = TakeKey::of(status);
        match self {
            Take::Idle => {
                self.adopt(status, process);
                Vec::new()
            }
            Take::Probing { press, .. } => {
                let press = press.clone();
                *self = Take::Idle;
                if at_rest(status.phase) {
                    if standby_busy {
                        return Vec::new();
                    }
                    *self = PICKING;
                    return vec![Effect::Dispatch(press)];
                }
                self.adopt(status, process);
                // The press that found the recorder this way is a Stop for what it holds.
                match shown {
                    Some(key) => {
                        let order = StopOrder {
                            target: StopTarget::Attempt(key),
                            floor: status.sequence,
                            process,
                        };
                        match order.delivery(status, process) {
                            Delivery::Obsolete => Vec::new(),
                            _ => vec![Effect::SendStop(order)],
                        }
                    }
                    None => Vec::new(),
                }
            }
            Take::Picking { armed, .. } => {
                if !live(status.phase) {
                    return Vec::new();
                }
                match *armed {
                    // Accept crossed before the picker's line was read.
                    Some(armed) if shown == Some(armed.key) => {
                        let waiting = self.stop_waiting();
                        *self = Take::alive(Some(armed.key), process.or(Some(armed.process)), None);
                        if waiting {
                            vec![Effect::SendStop(armed.stop(status.sequence))]
                        } else {
                            Vec::new()
                        }
                    }
                    Some(armed)
                        if status.session == armed.key.session
                            && status.sequence < armed.sequence =>
                    {
                        // Older than our Arm: says nothing about now.
                        Vec::new()
                    }
                    // Our attempt was replaced: someone else's take is live and our picker
                    // will end. (No Stop can be waiting: the Arm line released it.)
                    Some(_) => {
                        *self = Take::Idle;
                        self.adopt(status, process);
                        Vec::new()
                    }
                    // A take is live and our picker has not said which attempt is its own.
                    // The snapshot may be ahead of the picker's lines, so this may be our
                    // take: stay, with any waiting Stop, until the picker names its attempt
                    // or ends. The edge reads the held snapshot again at either.
                    None => Vec::new(),
                }
            }
            Take::Live {
                key,
                process: held,
                floor,
                stop,
                unresponsive,
                suspect,
            } => {
                if let (Some(held), Some(seen)) = (*held, process)
                    && held != seen
                {
                    if seen.created_at < held.created_at {
                        // A snapshot from the recorder process before ours.
                        return Vec::new();
                    }
                    // A newer recorder process holds the singleton: ours is gone.
                    *self = Take::Idle;
                    self.adopt(status, process);
                    return Vec::new();
                }
                // The recorder answered.
                *unresponsive = false;
                *suspect = None;
                match *key {
                    None => {
                        if live(status.phase) {
                            let waiting = stop.take().is_some();
                            *key = shown;
                            *floor = None;
                            if held.is_none() {
                                *held = process;
                            }
                            if let (true, Some(key)) = (waiting, shown) {
                                return vec![Effect::SendStop(StopOrder {
                                    target: StopTarget::Attempt(key),
                                    floor: status.sequence,
                                    process: *held,
                                })];
                            }
                        } else {
                            *self = Take::Idle;
                        }
                        Vec::new()
                    }
                    Some(ours) if shown == Some(ours) => {
                        if at_rest(status.phase) {
                            *self = Take::Idle;
                        } else {
                            *floor = None;
                            if held.is_none() {
                                *held = process;
                            }
                        }
                        Vec::new()
                    }
                    Some(ours) => {
                        let stale = status.session == ours.session
                            && floor.is_some_and(|floor| status.sequence < floor);
                        if !stale {
                            // The recorder has moved on: our take ended while unobserved.
                            *self = Take::Idle;
                            self.adopt(status, process);
                        }
                        Vec::new()
                    }
                }
            }
        }
    }

    /// From `Idle`: a snapshot showing a take past Accept makes it the outstanding take.
    fn adopt(&mut self, status: &Status, process: Option<ProcessIdentity>) {
        if live(status.phase) {
            *self = Take::alive(TakeKey::of(status), process, None);
        }
    }

    /// The watcher finished an attachment episode without reaching the recorder. `peer` is
    /// the recorder process the watcher connected to without getting an answer, if it did.
    pub fn unreachable(
        &mut self,
        recorder_exists: bool,
        standby_busy: bool,
        peer: Option<ProcessIdentity>,
        now_ms: u64,
    ) -> Vec<Effect> {
        match self {
            Take::Probing { press, .. } => {
                let press = press.clone();
                if recorder_exists {
                    match peer {
                        // A verified recorder process that does not answer. It may be
                        // recording, so it is held as a take; it may also be exiting, so it
                        // is only suspected until the exit probe has had its say.
                        Some(process) => {
                            *self = Take::alive(None, Some(process), None);
                            self.suspect(now_ms);
                            Vec::new()
                        }
                        None => {
                            *self = Take::Idle;
                            vec![Effect::Notice(UNREACHABLE)]
                        }
                    }
                } else if standby_busy {
                    // A capture began while the press waited: it is not interrupted.
                    *self = Take::Idle;
                    Vec::new()
                } else {
                    // No recorder process, so no take: the press is a Start after all.
                    *self = PICKING;
                    vec![Effect::Dispatch(press)]
                }
            }
            _ => Vec::new(),
        }
    }

    /// The exit probe's answer. `process_alive` is asked when the recorder process is known,
    /// `singleton_gone` otherwise.
    pub fn probe(
        &mut self,
        process_alive: impl FnOnce(ProcessIdentity) -> bool,
        singleton_gone: impl FnOnce() -> bool,
    ) -> bool {
        let Take::Live { process, .. } = self else {
            return false;
        };
        let gone = match *process {
            Some(process) => !process_alive(process),
            None => singleton_gone(),
        };
        if gone {
            *self = Take::Idle;
        }
        gone
    }

    /// A deadline may have passed.
    ///
    /// The probing backstop never marks a recorder unresponsive: that needs the watcher to
    /// have used up its whole retry budget on a verified process, which only its settled
    /// episode ([`Take::unreachable`] with a peer) can say. A recorder that is merely slow to
    /// answer is never offered for ending.
    pub fn tick(&mut self, now_ms: u64, recorder_exists: bool, standby_busy: bool) -> Vec<Effect> {
        match self {
            Take::Probing { deadline, .. } if now_ms >= *deadline => {
                self.unreachable(recorder_exists, standby_busy, None, now_ms)
            }
            // The picker was told to cancel and neither ended nor armed.
            Take::Picking { stop, .. } if stop.is_some_and(|deadline| now_ms >= deadline) => {
                *stop = None;
                vec![Effect::Notice(PICK_CANCEL_FAILED)]
            }
            Take::Live { stop, .. } if stop.is_some_and(|deadline| now_ms >= deadline) => {
                *stop = None;
                // Nothing named the take in time. With a known recorder process the wait
                // for the exit probe starts; without one the failure is reported now.
                if self.suspect(now_ms) {
                    Vec::new()
                } else {
                    vec![Effect::Notice(STOP_FAILED)]
                }
            }
            // The edge runs the exit probe before every tick: a process that had exited
            // would have ended this state. It is alive, silent, and past the grace.
            Take::Live {
                suspect,
                unresponsive,
                ..
            } if suspect.is_some_and(|deadline| now_ms >= deadline) => {
                *suspect = None;
                *unresponsive = true;
                vec![Effect::Notice(UNRESPONSIVE)]
            }
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
#[path = "take_tests.rs"]
mod tests;
