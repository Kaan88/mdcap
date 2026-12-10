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
/// How long a press may wait for the recorder to say what it is doing.
pub const PROBE_WAIT_MS: u64 = 6_000;

/// The notice when a Stop could not be delivered.
pub const STOP_FAILED: &str = "Could not stop the recording.";
/// The notice when a recorder process exists but does not answer.
pub const UNREACHABLE: &str = "Could not reach the recorder. A recording may still be active.";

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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StopOrder {
    pub target: StopTarget,
    pub floor: u64,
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
    /// The snapshot cannot decide yet: it is older than the order, or from another session.
    Wait,
    /// The target is already stopping, over, or was replaced. Nothing is left to stop.
    Obsolete,
}

impl StopOrder {
    /// The command for this order, decided from one snapshot alone.
    pub fn delivery(self, status: &Status) -> Delivery {
        let key = self.target.key();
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
        /// Which take. `None` only when a picker reported a start without ever naming it.
        key: Option<TakeKey>,
        /// The recorder process, for the exit probe.
        process: Option<ProcessIdentity>,
        /// Snapshots of the take's session below this sequence predate the take. `None` once a
        /// snapshot has shown the take.
        floor: Option<u64>,
        /// When a Stop pressed before `key` was known gives up.
        stop: Option<u64>,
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

impl Take {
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

    /// The earliest deadline the edge must wake for.
    pub fn deadline(&self) -> Option<u64> {
        match self {
            Take::Probing { deadline, .. } => Some(*deadline),
            Take::Picking { stop, .. } | Take::Live { stop, .. } => *stop,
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

    fn floor(&self) -> u64 {
        match self {
            Take::Picking { armed, .. } => armed.map_or(0, |armed| armed.sequence),
            Take::Live { floor, .. } => floor.unwrap_or(0),
            _ => 0,
        }
    }

    /// What Record does now. Never [`RecordAction::Start`] while a take may be alive.
    pub fn action(&self, env: Env<'_>) -> RecordAction {
        let key_order = |key: TakeKey, floor: u64| StopOrder {
            target: StopTarget::Attempt(key),
            floor,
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
                let shown = env
                    .snapshot
                    .filter(|status| TakeKey::of(status) == Some(key));
                match shown {
                    Some(status) => {
                        let order = key_order(key, status.sequence);
                        match order.delivery(status) {
                            Delivery::Obsolete => RecordAction::Wait,
                            _ => RecordAction::Stop {
                                order,
                                shown: status.selection,
                            },
                        }
                    }
                    // Not in a current snapshot: the watcher finds the take or reports failure.
                    None => RecordAction::Stop {
                        order: key_order(key, self.floor()),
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
                    Some(key) => {
                        let order = key_order(key, status.sequence);
                        match order.delivery(status) {
                            Delivery::Obsolete => RecordAction::Wait,
                            _ => RecordAction::Stop {
                                order,
                                shown: status.selection,
                            },
                        }
                    }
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

    /// Record was pressed (key, tray click or `--capture`).
    pub fn press(&mut self, shot: Shot, env: Env<'_>, now_ms: u64) -> Vec<Effect> {
        match self.action(env) {
            RecordAction::Start => {
                *self = Take::Picking {
                    picker: None,
                    armed: None,
                    stop: None,
                };
                vec![Effect::Dispatch(shot)]
            }
            RecordAction::Stop { order, shown } => {
                if shown.is_some() {
                    vec![Effect::SendStop(order)]
                } else {
                    vec![Effect::SendStop(order), Effect::Reattach]
                }
            }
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

    fn stop_later(&mut self, now_ms: u64) -> Vec<Effect> {
        match self {
            Take::Picking { stop, .. } => {
                stop.get_or_insert(now_ms.saturating_add(STOP_WAIT_MS));
                Vec::new()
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
                })]
            }
            (ShownStop::Take(key), RecordAction::Stop { order, shown })
                if order.target.key() == key =>
            {
                if shown.is_some() {
                    vec![Effect::SendStop(order)]
                } else {
                    vec![Effect::SendStop(order), Effect::Reattach]
                }
            }
            // The unnamed take got its name while the menu was open: it is still that take,
            // because the slot's variant was never left.
            (ShownStop::Unnamed, RecordAction::Stop { order, shown }) => {
                if shown.is_some() {
                    vec![Effect::SendStop(order)]
                } else {
                    vec![Effect::SendStop(order), Effect::Reattach]
                }
            }
            (ShownStop::Unnamed, RecordAction::StopLater) => self.stop_later(now_ms),
            _ => Vec::new(),
        }
    }

    /// The pick line was written to standby child `child`.
    pub fn picker_sent(&mut self, child: ChildId) {
        if let Take::Picking { picker, armed, .. } = self {
            *picker = Some(child);
            *armed = None;
        }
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
                Effect::SendStop(StopOrder {
                    target: StopTarget::Attempt(armed.key),
                    floor: armed.sequence,
                }),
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
                *self = Take::Live {
                    key: Some(armed.key),
                    process: Some(armed.process),
                    floor: Some(armed.sequence),
                    stop: None,
                };
                if waiting {
                    vec![
                        Effect::SendStop(StopOrder {
                            target: StopTarget::Attempt(armed.key),
                            floor: armed.sequence,
                        }),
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
        *self = Take::Live {
            key: armed.map(|armed| armed.key),
            process: armed.map(|armed| armed.process),
            floor: armed.map(|armed| armed.sequence),
            stop: None,
        };
        match (armed, stop) {
            (Some(armed), Some(_)) => vec![
                Effect::SendStop(StopOrder {
                    target: StopTarget::Attempt(armed.key),
                    floor: armed.sequence,
                }),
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
    pub fn picker_ended(&mut self, child: ChildId) {
        if self.is_picker(child) {
            *self = Take::Idle;
        }
    }

    /// No capture is pending in the standby machine, so no picker of ours exists.
    pub fn standby_idle(&mut self) {
        if matches!(self, Take::Picking { .. }) {
            *self = Take::Idle;
        }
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
                    *self = Take::Picking {
                        picker: None,
                        armed: None,
                        stop: None,
                    };
                    return vec![Effect::Dispatch(press)];
                }
                self.adopt(status, process);
                // The press that found the recorder this way is a Stop for what it holds.
                match shown {
                    Some(key) => {
                        let order = StopOrder {
                            target: StopTarget::Attempt(key),
                            floor: status.sequence,
                        };
                        match order.delivery(status) {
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
                        let waiting = matches!(self, Take::Picking { stop: Some(_), .. });
                        *self = Take::Live {
                            key: Some(armed.key),
                            process: process.or(Some(armed.process)),
                            floor: None,
                            stop: None,
                        };
                        if waiting {
                            vec![Effect::SendStop(StopOrder {
                                target: StopTarget::Attempt(armed.key),
                                floor: status.sequence,
                            })]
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
                    // Someone else's take is live; our picker lost and will end. The waiting
                    // Stop was for our pick, not for that take, and goes with the variant.
                    _ => {
                        *self = Take::Idle;
                        self.adopt(status, process);
                        Vec::new()
                    }
                }
            }
            Take::Live {
                key,
                process: held,
                floor,
                stop,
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
            *self = Take::Live {
                key: TakeKey::of(status),
                process,
                floor: None,
                stop: None,
            };
        }
    }

    /// The watcher finished an attachment episode without reaching the recorder.
    pub fn unreachable(&mut self, recorder_exists: bool, standby_busy: bool) -> Vec<Effect> {
        match self {
            Take::Probing { press, .. } => {
                let press = press.clone();
                if recorder_exists {
                    *self = Take::Idle;
                    vec![Effect::Notice(UNREACHABLE)]
                } else if standby_busy {
                    // A capture began while the press waited: it is not interrupted.
                    *self = Take::Idle;
                    Vec::new()
                } else {
                    // No recorder process, so no take: the press is a Start after all.
                    *self = Take::Picking {
                        picker: None,
                        armed: None,
                        stop: None,
                    };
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
    pub fn tick(&mut self, now_ms: u64, recorder_exists: bool, standby_busy: bool) -> Vec<Effect> {
        match self {
            Take::Probing { deadline, .. } if now_ms >= *deadline => {
                self.unreachable(recorder_exists, standby_busy)
            }
            Take::Picking { stop, .. } | Take::Live { stop, .. }
                if stop.is_some_and(|deadline| now_ms >= deadline) =>
            {
                *stop = None;
                vec![Effect::Notice(STOP_FAILED)]
            }
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
#[path = "take_tests.rs"]
mod tests;
