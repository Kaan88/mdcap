//! The take model against its rules: single scenarios first, then a simulated recorder whose
//! observations reach the model late, out of order across channels, or not at all.

use std::collections::VecDeque;

use mdcap_model::keytable::{After, Mode};
use mdcap_model::recording::Recorder;
use mdcap_proto::recording::{
    AttemptId, DesiredState, Phase, ProcessIdentity, Selection, SessionToken, Status,
};

use super::*;
use crate::recording::RecordingView;

fn shot() -> Shot {
    Shot {
        mode: Mode::Record,
        after: After::AsSetting,
        qpc: 7,
    }
}

fn process(pid: u32) -> ProcessIdentity {
    ProcessIdentity {
        pid,
        created_at: u64::from(pid) * 10,
    }
}

fn status(session: u128, sequence: u64, phase: Phase, attempt: Option<(u64, u64)>) -> Status {
    let mut status = Recorder::new(SessionToken(session)).status().clone();
    status.sequence = sequence;
    status.phase = phase;
    status.selection = attempt.map(|(attempt, generation)| Selection {
        attempt: AttemptId(attempt),
        generation,
    });
    status
}

fn key(session: u128, attempt: u64) -> TakeKey {
    TakeKey {
        session: SessionToken(session),
        attempt: AttemptId(attempt),
    }
}

fn armed(session: u128, attempt: u64, pid: u32, sequence: u64) -> Armed {
    Armed {
        key: key(session, attempt),
        process: process(pid),
        sequence,
    }
}

fn env(snapshot: Option<&Status>) -> Env<'_> {
    Env {
        snapshot,
        process: None,
        standby_busy: false,
        connecting: false,
        recorder_exists: true,
    }
}

fn no_recorder() -> Env<'static> {
    Env {
        snapshot: None,
        process: None,
        standby_busy: false,
        connecting: false,
        recorder_exists: false,
    }
}

fn stop_for(key: TakeKey, floor: u64) -> Effect {
    // The fixtures below hold their takes in recorder process 9.
    Effect::SendStop(StopOrder {
        target: StopTarget::Attempt(key),
        floor,
        process: Some(process(9)),
    })
}

/// A picker that armed attempt 4 of session 1 at sequence 5 on process 9.
fn picking() -> Take {
    let mut take = Take::Idle;
    assert_eq!(
        take.press(shot(), no_recorder(), 0),
        vec![Effect::Dispatch(shot())]
    );
    take.picker_sent(1);
    assert!(take.picker_armed(1, armed(1, 4, 9, 5)).is_empty());
    take
}

/// A take whose recorder stayed silent and alive past the grace.
fn unresponsive(mut take: Take) -> Take {
    assert!(take.suspect(0));
    assert_eq!(
        take.end_offer(),
        None,
        "offered before the exit probe had its say"
    );
    assert_eq!(
        take.tick(UNRESPONSIVE_GRACE_MS, true, false),
        vec![Effect::Notice(UNRESPONSIVE)]
    );
    take
}

fn live() -> Take {
    let mut take = picking();
    assert!(take.picker_accepting(1, armed(1, 4, 9, 5)).is_empty());
    take
}

#[test]
fn a_stop_order_is_decided_from_one_snapshot() {
    let order = StopOrder {
        target: StopTarget::Attempt(key(1, 4)),
        floor: 5,
        process: None,
    };
    let running = status(1, 6, Phase::Running, Some((4, 2)));
    let selection = running.selection.unwrap();
    assert_eq!(order.delivery(&running, None), Delivery::Stop(selection));
    // The key follows its attempt across a retarget and across Accept.
    assert_eq!(
        order.delivery(&status(1, 5, Phase::Armed, Some((4, 3))), None),
        Delivery::Cancel(AttemptId(4))
    );
    // A snapshot from before the Arm proves nothing; a later one without the attempt does.
    assert_eq!(
        order.delivery(&status(1, 4, Phase::Idle, None), None),
        Delivery::Wait
    );
    assert_eq!(
        order.delivery(&status(1, 4, Phase::Finished, Some((3, 1))), None),
        Delivery::Wait
    );
    assert_eq!(
        order.delivery(&status(1, 5, Phase::Idle, None), None),
        Delivery::Obsolete
    );
    assert_eq!(
        order.delivery(&status(1, 9, Phase::Running, Some((5, 1))), None),
        Delivery::Obsolete
    );
    // Another session is another recorder: never stopped on this order's behalf.
    assert_eq!(
        order.delivery(&status(2, 9, Phase::Running, Some((4, 2))), None),
        Delivery::Wait
    );
    for phase in [
        Phase::Stopping,
        Phase::Finalizing,
        Phase::Finished,
        Phase::Cancelled,
        Phase::Failed,
        Phase::Discarded,
    ] {
        assert_eq!(
            order.delivery(&status(1, 7, phase, Some((4, 2))), None),
            Delivery::Obsolete
        );
    }
    let mut stopping = running.clone();
    stopping.desired = Some(DesiredState::Stopped);
    assert_eq!(order.delivery(&stopping, None), Delivery::Obsolete);
}

#[test]
fn a_menu_stop_reaches_only_the_selection_it_displayed() {
    let shown = Selection {
        attempt: AttemptId(4),
        generation: 2,
    };
    let order = StopOrder {
        target: StopTarget::Selection(SessionToken(1), shown),
        floor: 6,
        process: None,
    };
    assert_eq!(
        order.delivery(&status(1, 6, Phase::Armed, Some((4, 2))), None),
        Delivery::StopSelection(shown)
    );
    assert_eq!(
        order.delivery(&status(1, 8, Phase::Running, Some((4, 2))), None),
        Delivery::Stop(shown)
    );
    // The picker retargeted after the menu was drawn: the displayed selection is gone.
    assert_eq!(
        order.delivery(&status(1, 7, Phase::Armed, Some((4, 3))), None),
        Delivery::Obsolete
    );
    // An older snapshot than the one the menu was drawn from.
    assert_eq!(
        order.delivery(&status(1, 5, Phase::Armed, Some((4, 1))), None),
        Delivery::Wait
    );
}

#[test]
fn record_starts_only_when_nothing_can_be_alive() {
    let take = Take::Idle;
    assert_eq!(take.action(no_recorder()), RecordAction::Start);
    let idle = status(1, 3, Phase::Idle, None);
    assert_eq!(take.action(env(Some(&idle))), RecordAction::Start);
    for phase in [
        Phase::Finished,
        Phase::Cancelled,
        Phase::Discarded,
        Phase::Failed,
    ] {
        let rest = status(1, 3, phase, Some((2, 1)));
        assert_eq!(take.action(env(Some(&rest))), RecordAction::Start);
    }
    // A recorder process with no snapshot, or a watcher still attaching: ask first.
    assert_eq!(take.action(env(None)), RecordAction::Probe);
    let mut connecting = no_recorder();
    connecting.connecting = true;
    assert_eq!(take.action(connecting), RecordAction::Probe);
    // A screenshot in progress is never interrupted by a pick.
    let mut busy = env(Some(&idle));
    busy.standby_busy = true;
    assert_eq!(take.action(busy), RecordAction::Wait);
    // Phases this build does not know are treated as a take.
    let unknown = status(1, 3, Phase::Unknown, Some((2, 1)));
    assert_ne!(take.action(env(Some(&unknown))), RecordAction::Start);
}

#[test]
fn a_second_press_before_the_picker_armed_waits_in_the_pick_and_follows_it() {
    let mut take = Take::Idle;
    take.press(shot(), no_recorder(), 0);
    take.picker_sent(1);
    assert_eq!(take.action(env(None)), RecordAction::StopLater);
    assert_eq!(
        take.press(shot(), env(None), 100),
        vec![Effect::CancelPick(1)]
    );
    // An idle snapshot, an unrelated attempt and another child's line never consume it.
    assert!(
        take.observe(&status(1, 1, Phase::Idle, None), Some(process(9)), true)
            .is_empty()
    );
    assert!(take.picker_armed(2, armed(1, 8, 9, 2)).is_empty());
    assert_eq!(take.deadline(), Some(100 + STOP_WAIT_MS));
    assert_eq!(
        take.picker_armed(1, armed(1, 4, 9, 5)),
        vec![stop_for(key(1, 4), 5), Effect::Reattach]
    );
    assert_eq!(take.deadline(), None);
}

#[test]
fn a_waiting_stop_dies_with_its_pick_and_never_reaches_the_next_one() {
    let mut take = Take::Idle;
    take.press(shot(), no_recorder(), 0);
    take.picker_sent(1);
    take.press(shot(), env(None), 1);
    assert!(take.deadline().is_some());
    take.picker_ended(1);
    assert_eq!(take, Take::Idle);
    take.press(shot(), no_recorder(), 2);
    take.picker_sent(2);
    assert!(take.picker_armed(2, armed(1, 5, 9, 9)).is_empty());
    assert!(take.picker_accepting(2, armed(1, 5, 9, 9)).is_empty());
    assert_eq!(take.tick(u64::MAX, true, false), Vec::new());
}

#[test]
fn an_unanswered_stop_becomes_one_notice() {
    let mut take = Take::Idle;
    take.press(shot(), no_recorder(), 0);
    take.picker_sent(1);
    take.press(shot(), env(None), 10);
    assert!(take.tick(10 + STOP_WAIT_MS - 1, true, false).is_empty());
    // Nothing is recording: the notice is about the picker, not about a recording.
    assert_eq!(
        take.tick(10 + STOP_WAIT_MS, true, false),
        vec![Effect::Notice(PICK_CANCEL_FAILED)]
    );
    assert!(take.tick(u64::MAX, true, false).is_empty());
    assert!(matches!(take, Take::Picking { stop: None, .. }));
}

#[test]
fn a_refused_or_crashed_pick_frees_record_at_once() {
    // Refused Arm, a crash before Arm, a cancel: the picker ends and nothing is outstanding.
    let mut take = Take::Idle;
    take.press(shot(), no_recorder(), 0);
    take.standby_idle();
    assert_eq!(take, Take::Idle);
    let mut take = picking();
    take.picker_ended(1);
    assert_eq!(take.action(no_recorder()), RecordAction::Start);
    // Another child's ending is not ours.
    let mut take = picking();
    take.picker_ended(2);
    assert!(take.outstanding());
}

#[test]
fn a_picker_lost_during_accept_holds_record_until_the_recorder_proves_the_take_over() {
    let mut take = live();
    take.picker_ended(1);
    take.standby_idle();
    assert!(take.is_live());
    assert!(take.action(env(None)).offers_stop());
    assert!(!take.probe(|p| p == process(9), || panic!("the process is known")));
    assert!(take.probe(|_| false, || panic!("the process is known")));
    assert_eq!(take.action(no_recorder()), RecordAction::Start);
}

#[test]
fn an_accept_that_never_took_is_cleared_by_a_newer_snapshot_not_an_older_one() {
    let mut take = live();
    // Queued before the Arm (sequence below the floor): stale.
    take.observe(&status(1, 4, Phase::Idle, None), Some(process(9)), false);
    assert!(take.is_live());
    // The recorder cancelled the attempt after the picker died.
    take.observe(
        &status(1, 6, Phase::Cancelled, Some((4, 1))),
        Some(process(9)),
        false,
    );
    assert_eq!(take, Take::Idle);
    // Or it simply went back to idle without the attempt.
    let mut take = live();
    take.observe(&status(1, 7, Phase::Idle, None), Some(process(9)), false);
    assert_eq!(take, Take::Idle);
}

#[test]
fn done_and_the_active_snapshot_may_arrive_in_either_order() {
    let running = status(1, 6, Phase::Running, Some((4, 1)));
    // The snapshot first: the pick becomes the take before the picker's line is read.
    let mut take = picking();
    take.observe(&running, Some(process(9)), true);
    assert!(take.is_live());
    assert!(take.picker_accepting(1, armed(1, 4, 9, 5)).is_empty());
    assert!(take.picker_started(1).is_empty());
    take.standby_idle();
    assert_eq!(take.key(), Some(key(1, 4)));
    // The line first.
    let mut take = live();
    assert!(take.picker_started(1).is_empty());
    take.standby_idle();
    assert!(
        take.outstanding(),
        "an editor must not open before the snapshot"
    );
    take.observe(&running, Some(process(9)), false);
    assert_eq!(take.key(), Some(key(1, 4)));
    take.observe(
        &status(1, 9, Phase::Finished, Some((4, 1))),
        Some(process(9)),
        false,
    );
    assert_eq!(take, Take::Idle);
}

#[test]
fn a_snapshot_that_arrived_before_the_pickers_line_still_ends_the_take() {
    // The picker died around Accept and the recorder cancelled the attempt. That snapshot
    // was read while the model was still Picking; the "accepting" line came after it. No
    // further snapshot will come, so the one already held must be read again.
    let mut view = RecordingView::default();
    let effects = view.press(
        shot(),
        crate::recording::Edge {
            standby_busy: false,
            connecting: false,
            recorder_exists: false,
        },
        0,
    );
    assert_eq!(effects, vec![Effect::Dispatch(shot())]);
    view.take_mut().picker_sent(1);
    view.picker(|take| take.picker_armed(1, armed(1, 4, 9, 5)), true);
    view.observe(
        status(1, 6, Phase::Cancelled, Some((4, 1))),
        Some(process(9)),
        true,
        1,
    );
    assert!(matches!(view.take(), Take::Picking { .. }));
    view.picker(|take| take.picker_accepting(1, armed(1, 4, 9, 5)), true);
    assert_eq!(*view.take(), Take::Idle);
}

#[test]
fn a_restarted_tray_adopts_the_take_and_keeps_it_across_lost_contact() {
    let mut view = RecordingView::default();
    let running = status(1, 6, Phase::Running, Some((4, 1)));
    view.observe(running.clone(), Some(process(9)), false, 0);
    assert_eq!(view.take().key(), Some(key(1, 4)));
    view.disconnect();
    view.contact_lost();
    // No snapshot, no picker of ours, and still: Stop for that take, never Start.
    let effects = {
        let env = Env {
            snapshot: None,
            process: None,
            standby_busy: false,
            connecting: false,
            recorder_exists: true,
        };
        let mut take = view.take().clone();
        let effects = take.press(shot(), env, 50);
        *view.take_mut() = take;
        effects
    };
    assert_eq!(effects, vec![stop_for(key(1, 4), 0), Effect::Reattach]);
    // The pipe recovers with no startup signal: the same take is still the target.
    let mut later = running;
    later.sequence = 9;
    view.observe(later, Some(process(9)), false, 60);
    assert!(
        view.take()
            .action(view.env(false, false, true))
            .offers_stop()
    );
}

#[test]
fn a_press_on_an_unknown_recorder_becomes_stop_or_start_once_it_answers() {
    // A take is live: the press stops it.
    let mut take = Take::Idle;
    assert_eq!(take.press(shot(), env(None), 0), vec![Effect::Reattach]);
    assert_eq!(take.action(env(None)), RecordAction::Wait);
    let running = status(1, 6, Phase::Running, Some((4, 1)));
    assert_eq!(
        take.observe(&running, Some(process(9)), false),
        vec![stop_for(key(1, 4), 6)]
    );
    assert!(take.is_live());
    // The recorder is idle: the press starts a pick.
    let mut take = Take::Idle;
    take.press(shot(), env(None), 0);
    assert_eq!(
        take.observe(&status(1, 2, Phase::Idle, None), Some(process(9)), false),
        vec![Effect::Dispatch(shot())]
    );
    assert!(matches!(take, Take::Picking { .. }));
    // It never answers but is alive: a notice, and the next press asks again.
    let mut take = Take::Idle;
    take.press(shot(), env(None), 0);
    assert!(take.tick(PROBE_WAIT_MS - 1, true, false).is_empty());
    assert_eq!(
        take.tick(PROBE_WAIT_MS, true, false),
        vec![Effect::Notice(UNREACHABLE)]
    );
    assert_eq!(take, Take::Idle);
    // It is gone by the time the watcher gives up: no recorder, so the press starts.
    let mut take = Take::Idle;
    take.press(shot(), env(None), 0);
    assert_eq!(
        take.unreachable(false, false, None, 0),
        vec![Effect::Dispatch(shot())]
    );
}

#[test]
fn a_replacement_recorder_retires_the_old_take_and_an_older_one_cannot() {
    let mut take = live();
    // A snapshot still queued from the recorder process before ours.
    take.observe(&status(7, 30, Phase::Idle, None), Some(process(3)), false);
    assert_eq!(take.key(), Some(key(1, 4)));
    // A newer process holds the singleton: our recorder died. Its take becomes the take.
    take.observe(
        &status(2, 1, Phase::Running, Some((8, 1))),
        Some(process(12)),
        false,
    );
    assert_eq!(take.key(), Some(key(2, 8)));
    let mut take = live();
    take.observe(&status(2, 0, Phase::Idle, None), Some(process(12)), false);
    assert_eq!(take, Take::Idle);
}

#[test]
fn the_menu_stops_only_the_take_it_displayed() {
    let mut view = RecordingView::default();
    let running = status(1, 6, Phase::Running, Some((4, 1)));
    view.observe(running, Some(process(9)), false, 0);
    let shown = {
        let env = view.env(false, false, true);
        view.take()
            .shown_stop(view.take().action(env), env)
            .unwrap()
    };
    let selection = Selection {
        attempt: AttemptId(4),
        generation: 1,
    };
    assert_eq!(shown, ShownStop::Selection(SessionToken(1), selection, 6));
    let mut take = view.take().clone();
    assert_eq!(
        take.menu_stop(shown, view.env(false, false, true), 0),
        vec![Effect::SendStop(StopOrder {
            target: StopTarget::Selection(SessionToken(1), selection),
            floor: 6,
            process: Some(process(9)),
        })]
    );
    // While the popup was open the take ended and another began.
    view.observe(
        status(1, 9, Phase::Running, Some((5, 1))),
        Some(process(9)),
        false,
        1,
    );
    let mut take = view.take().clone();
    assert!(
        take.menu_stop(shown, view.env(false, false, true), 1)
            .is_empty()
    );
    // A menu drawn without a snapshot is bound to the take it knew.
    let mut take = live();
    let action = take.action(env(None));
    let shown = take.shown_stop(action, env(None)).unwrap();
    assert_eq!(shown, ShownStop::Take(key(1, 4)));
    assert_eq!(
        take.menu_stop(shown, env(None), 0),
        vec![stop_for(key(1, 4), 5), Effect::Reattach]
    );
    take.observe(
        &status(2, 1, Phase::Running, Some((8, 1))),
        Some(process(12)),
        false,
    );
    assert!(take.menu_stop(shown, env(None), 0).is_empty());
}

// ---------------------------------------------------------------------------------------------
// The simulation.
// ---------------------------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn chance(&mut self, one_in: u64) -> bool {
        self.below(one_in) == 0
    }
}

struct Rec {
    process: ProcessIdentity,
    status: Status,
    /// Whether a picker still holds the armed attempt.
    owner: Owner,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Owner {
    None,
    Ours,
    Foreign,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pick {
    Connecting,
    Armed(Armed),
}

enum WatchMsg {
    Snapshot(Box<Status>, ProcessIdentity),
    /// The connection dropped; the watcher retries.
    Dropped,
    /// The watcher gave up.
    Lost,
    /// An attachment episode ended without reaching the recorder.
    Settled,
}

enum ChildMsg {
    Armed(Armed),
    Accepting(Armed),
    Started,
    Ended,
}

/// The truth (recorder, pickers), the two channels to the resident, and the resident's view.
struct World {
    rng: Rng,
    now: u64,
    recorder: Option<Rec>,
    connected: bool,
    picker: Option<(ChildId, Pick)>,
    next_id: u64,
    watch: VecDeque<WatchMsg>,
    child: VecDeque<(ChildId, ChildMsg)>,
    orders: Vec<StopOrder>,
    view: RecordingView,
    menu: Option<ShownStop>,
    notices: usize,
    dispatched: usize,
    /// Takes the user's Stop reached.
    stopped: Vec<TakeKey>,
    /// How often a running take fails on its own: one step in this many, never when zero.
    fail_one_in: u64,
    /// A cancel the resident sent to this picker child, not yet acted on.
    cancel: Option<ChildId>,
    /// Every attempt our own pickers armed.
    ours: Vec<TakeKey>,
}

impl World {
    fn new(seed: u64) -> World {
        World {
            rng: Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1),
            now: 0,
            recorder: None,
            connected: false,
            picker: None,
            next_id: 1,
            watch: VecDeque::new(),
            child: VecDeque::new(),
            orders: Vec::new(),
            view: RecordingView::default(),
            menu: None,
            notices: 0,
            dispatched: 0,
            stopped: Vec::new(),
            fail_one_in: 8,
            cancel: None,
            ours: Vec::new(),
        }
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn standby_busy(&self) -> bool {
        self.picker.is_some() || !self.child.is_empty()
    }

    fn env(&self) -> Env<'_> {
        self.view
            .env(self.standby_busy(), false, self.recorder.is_some())
    }

    fn truth_live(&self) -> bool {
        self.recorder
            .as_ref()
            .is_some_and(|recorder| super::live(recorder.status.phase))
    }

    fn push_snapshot(&mut self) {
        if self.connected
            && let Some(recorder) = &self.recorder
        {
            self.watch.push_back(WatchMsg::Snapshot(
                Box::new(recorder.status.clone()),
                recorder.process,
            ));
        }
    }

    /// Change the recorder's status as one mutation and push it to a connected watcher.
    fn mutate(&mut self, change: impl FnOnce(&mut Rec)) {
        if let Some(recorder) = &mut self.recorder {
            change(recorder);
            recorder.status.sequence += 1;
        }
        self.push_snapshot();
        self.deliver_orders();
    }

    fn start_recorder(&mut self) {
        let n = self.id();
        self.recorder = Some(Rec {
            process: ProcessIdentity {
                pid: n as u32,
                created_at: n,
            },
            status: status(u128::from(n), 0, Phase::Idle, None),
            owner: Owner::None,
        });
        // The startup signal makes the watcher attach, usually.
        if !self.rng.chance(4) {
            self.connected = true;
            self.push_snapshot();
            self.deliver_orders();
        }
    }

    fn arm(&mut self, owner: Owner) -> Option<Armed> {
        let attempt = self.id();
        let recorder = self.recorder.as_ref()?;
        if !super::at_rest(recorder.status.phase) {
            return None;
        }
        self.mutate(|recorder| {
            recorder.status.phase = Phase::Armed;
            recorder.status.desired = None;
            recorder.status.selection = Some(Selection {
                attempt: AttemptId(attempt),
                generation: 1,
            });
            recorder.owner = owner;
        });
        let recorder = self.recorder.as_ref()?;
        Some(Armed {
            key: TakeKey::of(&recorder.status)?,
            process: recorder.process,
            sequence: recorder.status.sequence,
        })
    }

    fn holds(&self, armed: Armed) -> bool {
        self.recorder.as_ref().is_some_and(|recorder| {
            recorder.process == armed.process
                && TakeKey::of(&recorder.status) == Some(armed.key)
                && super::arming(recorder.status.phase)
        })
    }

    fn end_picker(&mut self) {
        if let Some((child, _)) = self.picker.take() {
            self.child.push_back((child, ChildMsg::Ended));
        }
    }

    fn picker_step(&mut self) {
        let Some((child, pick)) = self.picker else {
            return;
        };
        if self.cancel.take_if(|asked| *asked == child).is_some() {
            // As Escape: an armed attempt is cancelled in the recorder, then the picker ends.
            if let Pick::Armed(armed) = pick
                && self.holds(armed)
            {
                self.mutate(|recorder| {
                    recorder.status.phase = Phase::Cancelled;
                    recorder.owner = Owner::None;
                });
            }
            self.end_picker();
            return;
        }
        match pick {
            Pick::Connecting => {
                if self.recorder.is_none() {
                    self.start_recorder();
                }
                match self.arm(Owner::Ours) {
                    Some(armed) => {
                        self.ours.push(armed.key);
                        self.picker = Some((child, Pick::Armed(armed)));
                        self.child.push_back((child, ChildMsg::Armed(armed)));
                    }
                    // The recorder is busy.
                    None => self.end_picker(),
                }
            }
            Pick::Armed(armed) => {
                if !self.holds(armed) {
                    // Cancelled from outside, or the recorder died.
                    self.end_picker();
                    return;
                }
                match self.rng.below(4) {
                    0 => self.mutate(|recorder| {
                        if let Some(selection) = &mut recorder.status.selection {
                            selection.generation += 1;
                        }
                    }),
                    1 => {
                        self.mutate(|recorder| {
                            recorder.status.phase = Phase::Cancelled;
                            recorder.owner = Owner::None;
                        });
                        self.end_picker();
                    }
                    _ => {
                        self.child.push_back((child, ChildMsg::Accepting(armed)));
                        if self.rng.chance(4) {
                            // The picker died around Accept, and Accept never arrived.
                            self.end_picker();
                            if let Some(recorder) = &mut self.recorder {
                                recorder.owner = Owner::None;
                            }
                        } else {
                            self.mutate(|recorder| {
                                recorder.status.phase = Phase::Starting;
                                recorder.owner = Owner::None;
                            });
                            if self.rng.chance(4) {
                                // Accept arrived, the picker died before saying so.
                                self.end_picker();
                            } else {
                                self.child.push_back((child, ChildMsg::Started));
                                self.picker = None;
                            }
                        }
                    }
                }
            }
        }
    }

    fn recorder_step(&mut self) {
        let Some(recorder) = &self.recorder else {
            return;
        };
        let (phase, owner) = (recorder.status.phase, recorder.owner);
        let fail = self.fail_one_in != 0 && self.rng.chance(self.fail_one_in);
        match phase {
            // An armed attempt whose picker is gone is cancelled by the recorder.
            Phase::Armed if owner == Owner::None => {
                self.mutate(|recorder| recorder.status.phase = Phase::Cancelled);
            }
            Phase::Armed if owner == Owner::Foreign => self.mutate(|recorder| {
                recorder.status.phase = Phase::Starting;
                recorder.owner = Owner::None;
            }),
            Phase::Starting | Phase::Running | Phase::Paused if fail => {
                self.mutate(|recorder| recorder.status.phase = Phase::Failed);
            }
            Phase::Starting => self.mutate(|recorder| recorder.status.phase = Phase::Running),
            Phase::Stopping => self.mutate(|recorder| recorder.status.phase = Phase::Finalizing),
            Phase::Finalizing => self.mutate(|recorder| recorder.status.phase = Phase::Finished),
            _ => {}
        }
    }

    fn recorder_dies(&mut self, crash: bool) {
        if self.recorder.take().is_none() {
            return;
        }
        if self.connected {
            self.connected = false;
            self.watch.push_back(WatchMsg::Dropped);
            if crash {
                self.fail_orders();
                self.watch.push_back(WatchMsg::Lost);
            }
        }
    }

    fn lose_contact(&mut self) {
        if self.connected {
            self.connected = false;
            self.watch.push_back(WatchMsg::Dropped);
            self.fail_orders();
            self.watch.push_back(WatchMsg::Lost);
        }
    }

    fn reattach(&mut self, reliable: bool) {
        if self.connected {
            self.deliver_orders();
            return;
        }
        if self.recorder.is_some() && (reliable || !self.rng.chance(3)) {
            self.connected = true;
            self.push_snapshot();
            self.deliver_orders();
        } else {
            self.fail_orders();
            self.watch.push_back(WatchMsg::Settled);
        }
    }

    /// The watcher gave up with orders pending: each becomes a failure notice.
    fn fail_orders(&mut self) {
        self.notices += self.orders.len();
        self.orders.clear();
    }

    /// The watcher's part: decide every pending order from the recorder's current status.
    fn deliver_orders(&mut self) {
        if !self.connected {
            return;
        }
        let orders = std::mem::take(&mut self.orders);
        for order in orders {
            let Some(recorder) = &self.recorder else {
                self.orders.push(order);
                continue;
            };
            let target = TakeKey::of(&recorder.status);
            match order.delivery(&recorder.status, Some(recorder.process)) {
                Delivery::Wait => self.orders.push(order),
                Delivery::Obsolete => {}
                Delivery::Cancel(_) | Delivery::StopSelection(_) | Delivery::Stop(_) => {
                    assert_eq!(target, Some(order.target.key()), "a Stop hit another take");
                    self.stopped.push(order.target.key());
                    let arming = super::arming(recorder.status.phase);
                    if let Some(recorder) = &mut self.recorder {
                        if arming {
                            recorder.status.phase = Phase::Cancelled;
                            recorder.owner = Owner::None;
                        } else {
                            recorder.status.phase = Phase::Stopping;
                            recorder.status.desired = Some(DesiredState::Stopped);
                        }
                        recorder.status.sequence += 1;
                    }
                    self.push_snapshot();
                }
            }
        }
    }

    fn run(&mut self, effects: Vec<Effect>, from_press: bool) {
        for effect in effects {
            match effect {
                Effect::Dispatch(_) => {
                    assert!(
                        self.picker.is_none(),
                        "a second picker was dispatched over the first"
                    );
                    let child = self.id();
                    self.picker = Some((child, Pick::Connecting));
                    let cancel = self.view.take_mut().picker_sent(child);
                    self.dispatched += 1;
                    self.run(cancel, from_press);
                }
                // The line is written; the picker acts on it at its next step. Half the time
                // it is too late (the picker is already handing over its Accept) and ignored.
                Effect::CancelPick(child) => {
                    if self.rng.chance(2) {
                        self.cancel = Some(child);
                    }
                }
                Effect::SendStop(order) => {
                    if !from_press && self.view.take().outstanding() {
                        // A Stop released from a slot is for an attempt of our own picker, or
                        // for the take the model holds. (With nothing outstanding it is a
                        // probing press cancelling an armed pick it found.)
                        let key = order.target.key();
                        assert!(
                            self.ours.contains(&key) || self.view.take().key() == Some(key),
                            "a slot released a Stop for a foreign take {key:?}"
                        );
                    }
                    self.orders.push(order);
                    self.deliver_orders();
                }
                Effect::Reattach => self.reattach(false),
                Effect::Notice(_) => self.notices += 1,
            }
        }
    }

    fn press(&mut self) {
        let mut take = self.view.take().clone();
        let effects = take.press(shot(), self.env(), self.now);
        *self.view.take_mut() = take;
        self.run(effects, true);
    }

    fn deliver_watch(&mut self) {
        let Some(message) = self.watch.pop_front() else {
            return;
        };
        match message {
            WatchMsg::Snapshot(status, process) => {
                let busy = self.standby_busy();
                let (_, effects) = self.view.observe(*status, Some(process), busy, self.now);
                self.run(effects, false);
            }
            WatchMsg::Dropped => self.view.disconnect(),
            WatchMsg::Lost => self.view.contact_lost(),
            WatchMsg::Settled => {
                let exists = self.recorder.is_some();
                let busy = self.standby_busy();
                let effects = self
                    .view
                    .take_mut()
                    .unreachable(exists, busy, None, self.now);
                self.run(effects, false);
            }
        }
    }

    fn deliver_child(&mut self) {
        let Some((child, message)) = self.child.pop_front() else {
            return;
        };
        let busy = self.standby_busy();
        let effects = match message {
            ChildMsg::Armed(armed) => self
                .view
                .picker(|take| take.picker_armed(child, armed), busy),
            ChildMsg::Accepting(armed) => self
                .view
                .picker(|take| take.picker_accepting(child, armed), busy),
            ChildMsg::Started => self.view.picker(|take| take.picker_started(child), busy),
            ChildMsg::Ended => self.view.picker_over(|take| take.picker_ended(child), busy),
        };
        self.run(effects, false);
        if !self.standby_busy() {
            let effects = self.view.picker_over(Take::standby_idle, false);
            self.run(effects, false);
        }
    }

    fn tick(&mut self, ms: u64) {
        self.now += ms;
        let recorder = self.recorder.as_ref().map(|recorder| recorder.process);
        let gone = self
            .view
            .take_mut()
            .probe(|process| recorder == Some(process), || recorder.is_none());
        if gone {
            self.view.recorder_gone();
        }
        let exists = self.recorder.is_some();
        let busy = self.standby_busy();
        let effects = self.view.take_mut().tick(self.now, exists, busy);
        self.run(effects, false);
    }

    fn restart_tray(&mut self) {
        // The picker is in the old resident's job and dies with it.
        self.picker = None;
        if let Some(recorder) = &mut self.recorder
            && recorder.owner == Owner::Ours
        {
            recorder.owner = Owner::None;
        }
        self.child.clear();
        self.watch.clear();
        self.orders.clear();
        self.menu = None;
        self.cancel = None;
        self.connected = false;
        self.view = RecordingView::default();
        self.reattach(false);
    }

    fn step(&mut self) {
        match self.rng.below(28) {
            0..=3 => self.press(),
            4..=8 => self.deliver_watch(),
            9..=12 => self.deliver_child(),
            13..=15 => self.picker_step(),
            16 => self.end_picker(),
            17..=19 => self.recorder_step(),
            20 => {
                if self.rng.chance(3) {
                    self.recorder_dies(true);
                    self.end_picker();
                }
            }
            21 => {
                // The idle exit.
                if self
                    .recorder
                    .as_ref()
                    .is_some_and(|r| super::at_rest(r.status.phase))
                {
                    self.recorder_dies(false);
                }
            }
            22 => self.lose_contact(),
            23 => {
                // Another picker (a second resident's, or a test's) arms the recorder.
                if self.rng.chance(3) {
                    if self.recorder.is_none() {
                        self.start_recorder();
                    }
                    self.arm(Owner::Foreign);
                }
            }
            24 => {
                let ms = 1_000 + self.rng.below(6_000);
                self.tick(ms);
            }
            25 => {
                if self.rng.chance(3) {
                    self.restart_tray();
                }
            }
            26 => {
                let env = self.env();
                self.menu = self
                    .view
                    .take()
                    .shown_stop(self.view.take().action(env), env);
            }
            _ => {
                if let Some(shown) = self.menu.take() {
                    let mut take = self.view.take().clone();
                    let effects = take.menu_stop(shown, self.env(), self.now);
                    *self.view.take_mut() = take;
                    self.run(effects, true);
                }
            }
        }
    }

    /// The rules that must hold at every moment.
    fn check(&self, seed: u64, at: usize) {
        // The resident's knowledge lags the recorder by what is still queued on the watch
        // channel. With that channel drained, Start is never offered over a live take.
        if self.watch.is_empty() && self.truth_live() {
            let action = self.view.take().action(self.env());
            assert_ne!(
                action,
                RecordAction::Start,
                "seed {seed} step {at}: Start offered over a live take in {:?}",
                self.view.take()
            );
        }
        // The same for our own open picker, drained or not.
        if self.picker.is_some() {
            assert_ne!(
                self.view.take().action(self.env()),
                RecordAction::Start,
                "seed {seed} step {at}: Start offered over our own picker"
            );
        }
    }

    /// Let everything in flight land, with the recorder reachable or dead.
    fn settle(&mut self, seed: u64) {
        self.end_picker();
        for round in 0..200 {
            self.picker_step();
            self.recorder_step();
            self.deliver_watch();
            self.deliver_child();
            if round % 5 == 4 {
                self.tick(2_000);
                // The edge's heartbeat: a take without a snapshot asks the recorder again.
                if self.view.snapshot().is_none() && self.view.outstanding() {
                    self.reattach(true);
                }
            }
            self.check(seed, 10_000 + round);
        }
        assert!(self.watch.is_empty() && self.child.is_empty());
    }
}

#[test]
fn start_is_never_offered_over_a_live_take_and_record_always_comes_back() {
    for seed in 1..=4_000u64 {
        let mut world = World::new(seed);
        let steps = 20 + (seed % 60) as usize;
        for at in 0..steps {
            world.step();
            world.check(seed, at);
        }
        // A take that is recording runs until someone stops it. The user does.
        world.settle(seed);
        for _ in 0..3 {
            if world.truth_live() {
                world.press();
                world.reattach(true);
                world.settle(seed);
            }
        }
        assert!(
            !world.truth_live(),
            "seed {seed}: the take could not be stopped; view {:?}",
            world.view.take()
        );
        assert_eq!(
            *world.view.take(),
            Take::Idle,
            "seed {seed}: the model did not return to idle"
        );
        // And Record starts again: at once, or after one question to a recorder that answers.
        let before = world.dispatched;
        for _ in 0..3 {
            if world.dispatched == before {
                world.press();
                world.reattach(true);
                world.settle(seed);
            }
        }
        assert_eq!(
            world.dispatched,
            before + 1,
            "seed {seed}: Record did not become available; view {:?}",
            world.view.take()
        );
    }
}

#[test]
fn a_waiting_stop_ends_in_a_delivery_a_finished_take_or_a_notice() {
    // Press Record, press again before the picker armed, then let the picker lines and the
    // recorder's snapshots arrive in any order. Takes never end on their own here, and nobody
    // presses again: a take of that pick that is still recording at the end can only mean the
    // waiting Stop was neither delivered nor reported.
    let mut started = 0;
    for seed in 1..=3_000u64 {
        let mut world = World::new(seed ^ 0xABCD);
        world.fail_one_in = 0;
        world.press();
        world.press();
        let Take::Picking { stop: Some(_), .. } = world.view.take() else {
            panic!("seed {seed}: the second press did not wait in the pick");
        };
        for at in 0..(seed % 25) as usize {
            match world.rng.below(8) {
                0 | 1 => world.picker_step(),
                2 => world.deliver_child(),
                3 => world.deliver_watch(),
                4 => world.recorder_step(),
                5 => world.lose_contact(),
                6 => world.tick(3_000),
                _ => world.reattach(false),
            }
            world.check(seed, at);
        }
        world.settle(seed);
        world.tick(STOP_WAIT_MS);
        world.settle(seed);
        let recording = world
            .recorder
            .as_ref()
            .filter(|recorder| super::live(recorder.status.phase))
            .and_then(|recorder| TakeKey::of(&recorder.status))
            .filter(|key| world.ours.contains(key));
        started += usize::from(world.ours.iter().any(|key| world.stopped.contains(key)));
        assert!(
            recording.is_none() || world.notices > 0,
            "seed {seed}: the waiting Stop vanished while take {recording:?} records on; \
             view {:?}",
            world.view.take()
        );
    }
    // The scenario must really occur: in many runs the pick armed and the Stop reached it.
    assert!(
        started > 200,
        "only {started} runs delivered the waiting Stop"
    );
}

#[test]
fn a_stop_waiting_in_an_unarmed_pick_survives_a_snapshot_that_is_ahead_of_the_pickers_lines() {
    // The recorder's snapshot of the started take is read before the picker's lines.
    let running = status(1, 6, Phase::Running, Some((4, 1)));
    let edge = crate::recording::Edge {
        standby_busy: false,
        connecting: false,
        recorder_exists: false,
    };
    let waiting = || {
        let mut view = RecordingView::default();
        view.press(shot(), edge, 0);
        view.take_mut().picker_sent(1);
        view.press(shot(), edge, 1);
        assert!(view.take().stop_waiting());
        assert!(
            view.observe(running.clone(), Some(process(9)), true, 2)
                .1
                .is_empty()
        );
        assert!(
            matches!(view.take(), Take::Picking { stop: Some(_), .. }),
            "the waiting Stop was dropped: {:?}",
            view.take()
        );
        view
    };
    // The picker's line arrives: it was our take, and the Stop goes to it.
    let mut view = waiting();
    assert_eq!(
        view.picker(|take| take.picker_armed(1, armed(1, 4, 9, 5)), true),
        vec![
            stop_for(key(1, 4), 5),
            Effect::Reattach,
            // (the Arm line released the Stop; the held snapshot then made the pick the take)
        ]
    );
    assert_eq!(view.take().key(), Some(key(1, 4)));
    assert!(!view.take().stop_waiting());
    // The picker ends without naming it: the take is someone else's. It is not stopped, it
    // becomes the outstanding take, and the user is told the Stop reached nothing.
    let mut view = waiting();
    assert_eq!(
        view.picker_over(|take| take.picker_ended(1), false),
        vec![Effect::Notice(STOP_FAILED)]
    );
    assert_eq!(view.take().key(), Some(key(1, 4)));
    // With no take live at the end, a cancelled pick is silent.
    let mut view = RecordingView::default();
    view.press(shot(), edge, 0);
    view.take_mut().picker_sent(1);
    view.press(shot(), edge, 1);
    assert!(
        view.picker_over(|take| take.picker_ended(1), false)
            .is_empty()
    );
    assert_eq!(*view.take(), Take::Idle);
}

#[test]
fn a_second_press_in_an_open_picker_cancels_the_picker() {
    // The picker is open and has not armed: the press tells it to cancel.
    let mut take = Take::Idle;
    take.press(shot(), no_recorder(), 0);
    assert!(take.picker_sent(3).is_empty());
    assert_eq!(
        take.press(shot(), env(None), 1),
        vec![Effect::CancelPick(3)]
    );
    // It obeys: nothing is outstanding and nothing is said later.
    assert!(take.picker_ended(3));
    assert_eq!(take, Take::Idle);
    assert!(take.tick(u64::MAX, false, false).is_empty());
    // Pressed while the pick still waits for its child: cancelled the moment it is sent.
    let mut take = Take::Idle;
    take.press(shot(), no_recorder(), 0);
    assert!(take.press(shot(), env(None), 1).is_empty());
    assert_eq!(take.picker_sent(4), vec![Effect::CancelPick(4)]);
    // An armed pick is cancelled in the recorder instead, by its attempt.
    let mut take = picking();
    assert_eq!(
        take.press(shot(), env(None), 1),
        vec![stop_for(key(1, 4), 5), Effect::Reattach]
    );
}

#[test]
fn a_stop_for_a_take_whose_recorder_was_replaced_is_obsolete_at_once() {
    let order = StopOrder {
        target: StopTarget::Attempt(key(1, 4)),
        floor: 5,
        process: Some(process(9)),
    };
    let other = status(2, 1, Phase::Running, Some((8, 1)));
    // A newer recorder process answers: ours has exited and its take with it. Nothing waits.
    assert_eq!(
        order.delivery(&other, Some(process(12))),
        Delivery::Obsolete
    );
    assert_eq!(
        order.delivery(&status(2, 0, Phase::Idle, None), Some(process(12))),
        Delivery::Obsolete
    );
    // An older process is a connection that has not closed yet: it proves nothing.
    assert_eq!(order.delivery(&other, Some(process(3))), Delivery::Wait);
    // Without the process the session alone cannot decide.
    assert_eq!(order.delivery(&other, None), Delivery::Wait);
    // The same process decides by the snapshot as before.
    assert_eq!(
        order.delivery(
            &status(1, 6, Phase::Running, Some((4, 1))),
            Some(process(9))
        ),
        Delivery::Stop(Selection {
            attempt: AttemptId(4),
            generation: 1,
        })
    );
    // And never a command against the replacement's take.
    for from in [Some(process(12)), Some(process(3)), None] {
        assert!(matches!(
            order.delivery(&other, from),
            Delivery::Wait | Delivery::Obsolete
        ));
    }
}

#[test]
fn ending_the_recorder_is_offered_only_for_a_known_process_that_does_not_answer() {
    // Never in any ordinary state.
    for take in [Take::Idle, picking(), live()] {
        assert_eq!(take.end_offer(), None, "{take:?}");
    }
    let mut probing = Take::Idle;
    probing.press(shot(), env(None), 0);
    assert_eq!(probing.end_offer(), None);
    // A Stop went unanswered: offered for exactly that process.
    let mut take = unresponsive(live());
    assert_eq!(take.end_offer(), Some(process(9)));
    // Still Stop for the key; the offer is in addition.
    assert!(take.action(env(None)).offers_stop());
    // A snapshot from an older recorder process does not count as an answer.
    take.observe(&status(7, 30, Phase::Idle, None), Some(process(3)), false);
    assert_eq!(take.end_offer(), Some(process(9)));
    // Any snapshot from that process does, and withdraws the offer.
    take.observe(
        &status(1, 6, Phase::Running, Some((4, 1))),
        Some(process(9)),
        false,
    );
    assert_eq!(take.end_offer(), None);
    // The process ending withdraws it too.
    let mut take = unresponsive(live());
    assert!(take.probe(|_| false, || panic!("the process is known")));
    assert_eq!(take.end_offer(), None);
    // A recorder that answers inside the grace was never unresponsive.
    let mut take = live();
    assert!(take.suspect(0));
    take.observe(
        &status(1, 6, Phase::Running, Some((4, 1))),
        Some(process(9)),
        false,
    );
    assert!(take.tick(u64::MAX, true, false).is_empty());
    assert_eq!(take.end_offer(), None);
    // Without a known process there is nothing that could be ended by identity.
    let mut unnamed = Take::Idle;
    unnamed.press(shot(), no_recorder(), 0);
    unnamed.picker_sent(1);
    unnamed.picker_started(1);
    assert!(unnamed.is_live());
    assert!(!unnamed.suspect(0));
    assert_eq!(unnamed.end_offer(), None);
    for other in [Take::Idle, picking()] {
        let mut other = other;
        assert!(!other.suspect(0));
    }
}

#[test]
fn a_silent_recorder_found_by_a_press_becomes_a_take_that_can_be_ended() {
    // The watcher connected to a recorder process that never answered.
    let mut take = Take::Idle;
    take.press(shot(), env(None), 0);
    // The watcher is still inside its retry budget when the backstop passes: a recorder that
    // is merely slow is not offered for ending, whatever process the watcher reached.
    let mut slow = take.clone();
    assert_eq!(
        slow.tick(PROBE_WAIT_MS, true, false),
        vec![Effect::Notice(UNREACHABLE)]
    );
    assert_eq!(slow.end_offer(), None);
    // The watcher's episode settled without an answer from a verified process: now it is.
    // It is held as a take, but not offered for ending yet: it may only be exiting.
    assert!(
        take.unreachable(true, false, Some(process(9)), 100)
            .is_empty()
    );
    assert!(take.is_live());
    assert_eq!(take.end_offer(), None);
    assert_eq!(take.deadline(), Some(100 + UNRESPONSIVE_GRACE_MS));
    // It was exiting: the probe finds it gone inside the grace, and nothing is ever said.
    let mut exiting = take.clone();
    assert!(exiting.probe(|_| false, || panic!("the process is known")));
    assert_eq!(exiting, Take::Idle);
    assert!(exiting.tick(u64::MAX, false, false).is_empty());
    // It is still alive after the grace: now it is unresponsive.
    assert!(
        take.tick(100 + UNRESPONSIVE_GRACE_MS - 1, true, false)
            .is_empty()
    );
    assert!(!take.probe(|_| true, || panic!("the process is known")));
    assert_eq!(
        take.tick(100 + UNRESPONSIVE_GRACE_MS, true, false),
        vec![Effect::Notice(UNRESPONSIVE)]
    );
    assert_eq!(take.end_offer(), Some(process(9)));
    assert_eq!(take.deadline(), None);
    // Settled with no process that could be verified: the notice says how to end it by hand.
    let mut unknown = Take::Idle;
    unknown.press(shot(), env(None), 0);
    assert_eq!(
        unknown.unreachable(true, false, None, 0),
        vec![Effect::Notice(UNREACHABLE)]
    );
    assert!(UNREACHABLE.contains("Task Manager") && UNREACHABLE.contains("record"));
    assert!(UNREACHABLE.encode_utf16().count() <= 255);
    assert!(UNRESPONSIVE.encode_utf16().count() <= 255);
    assert_ne!(take.action(env(None)), RecordAction::Start);
    // It answers after all, at rest: Record is free again.
    let idle = status(1, 2, Phase::Idle, None);
    take.observe(&idle, Some(process(9)), false);
    assert_eq!(take, Take::Idle);
    assert_eq!(take.action(env(Some(&idle))), RecordAction::Start);
    // A named take whose Stop slot ran out with the process alive is marked the same way.
    let mut take = Take::Idle;
    take.press(shot(), no_recorder(), 0);
    take.picker_sent(1);
    take.picker_started(1);
    take.observe(
        &status(1, 6, Phase::Running, Some((4, 1))),
        Some(process(9)),
        false,
    );
    assert_eq!(take.end_offer(), None);
}
