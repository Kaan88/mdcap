use super::*;
use mdcap_proto::exit;

fn shot(qpc: u64) -> Shot {
    Shot {
        mode: Mode::Select,
        after: After::AsSetting,
        qpc,
    }
}

fn starts(actions: &[Action]) -> Vec<ChildId> {
    actions
        .iter()
        .filter_map(|a| match a {
            Action::Start(c) => Some(*c),
            _ => None,
        })
        .collect()
}

fn sends(actions: &[Action]) -> Vec<Shot> {
    actions
        .iter()
        .filter_map(|a| match a {
            Action::Send(_, s) => Some(s.clone()),
            _ => None,
        })
        .collect()
}

fn kills(actions: &[Action]) -> Vec<ChildId> {
    actions
        .iter()
        .filter_map(|a| match a {
            Action::Kill(c) => Some(*c),
            _ => None,
        })
        .collect()
}

fn cur(m: &Standby) -> ChildId {
    m.current().expect("a current child")
}

fn ready(m: &mut Standby, now: u64) -> Vec<Action> {
    let c = cur(m);
    m.step(Event::Ready(c), now)
}

fn exited(m: &mut Standby, code: u32, now: u64) -> Vec<Action> {
    let c = cur(m);
    m.step(Event::Exited(c, code), now)
}

fn visible(m: &mut Standby, now: u64) -> Vec<Action> {
    let child = cur(m);
    m.step(
        Event::Visible {
            child,
            pixels_ms: 29,
            visible_ms: 54,
        },
        now,
    )
}

fn done(m: &mut Standby, outcome: Outcome, now: u64) -> Vec<Action> {
    let child = cur(m);
    m.step(
        Event::Done {
            child,
            id: String::from("x"),
            outcome,
        },
        now,
    )
}

fn ready_machine() -> Standby {
    let mut m = Standby::new();
    m.step(Event::Begin, 0);
    ready(&mut m, 20);
    assert!(matches!(m.phase(), Phase::Ready { .. }));
    m
}

fn busy_machine() -> Standby {
    let mut m = ready_machine();
    m.step(Event::Hotkey(shot(1)), 100);
    m
}

#[test]
fn begin_starts_the_first_child_with_a_new_id_and_nothing_else() {
    let mut m = Standby::new();
    assert_eq!(m.step(Event::Begin, 0), vec![Action::Start(1)]);
    assert_eq!(m.word(), "starting");
    assert_eq!(m.current(), Some(1));
    assert_eq!(m.step(Event::Begin, 1), vec![]);
}

#[test]
fn a_hotkey_with_a_ready_child_sends_first_and_logs_after() {
    let mut m = ready_machine();
    let out = m.step(Event::Hotkey(shot(777)), 100);
    assert_eq!(
        out[0],
        Action::Send(1, shot(777)),
        "the send comes before any log line"
    );
    assert!(starts(&out).is_empty());
    assert_eq!(m.word(), "busy");
}

#[test]
fn a_cancelled_recording_pick_ends_cleanly_without_a_failure() {
    let mut m = busy_machine();
    visible(&mut m, 130);
    let line = mdcap_proto::FromChild::record_cancelled().encode();
    let Ok(mdcap_proto::FromChild::Done { id, outcome }) = mdcap_proto::FromChild::decode(&line)
    else {
        panic!("the cancel line must decode as done");
    };
    let child = cur(&m);
    let out = m.step(Event::Done { child, id, outcome }, 150);
    assert_eq!(starts(&out), vec![2]);
    assert_eq!(m.failures(), 0);
    let out = m.step(Event::Exited(child, 0), 200);
    assert!(starts(&out).is_empty());
    assert_eq!(m.failures(), 0);
}

#[test]
fn recording_picks_use_standby_and_rearm_without_launching_an_editor() {
    let mut m = ready_machine();
    for (child, mode) in [(1, Mode::Record), (2, Mode::RecordLastRegion)] {
        let shot = Shot { mode, ..shot(777) };
        let out = m.step(Event::Hotkey(shot.clone()), child * 100);
        assert_eq!(out[0], Action::Send(child, shot));
        visible(&mut m, child * 100 + 10);
        let out = done(&mut m, Outcome::RecordingStarted, child * 100 + 20);
        assert_eq!(starts(&out), vec![child + 1]);
        assert!(
            !out.iter()
                .any(|action| matches!(action, Action::StartRole(_)))
        );
        m.step(Event::Exited(child, 0), child * 100 + 25);
        ready(&mut m, child * 100 + 30);
        assert_eq!(m.word(), "ready");
        assert_eq!(m.failures(), 0);
    }
}

#[test]
fn diagnostic_details_are_logged_without_marking_the_pick_failed() {
    let mut m = busy_machine();
    let child = cur(&m);
    let out = m.step(Event::Diagnostic(child, "recorder detail".into()), 120);
    assert!(
        out.iter()
            .any(|action| matches!(action, Action::Log(text) if text.contains("recorder detail")))
    );
    assert_eq!(m.word(), "busy");
    assert_eq!(m.failures(), 0);
}

#[test]
fn done_ends_the_capture_starts_the_next_child_at_once_and_the_old_one_lingers() {
    let mut m = busy_machine();
    visible(&mut m, 130);
    let out = done(&mut m, Outcome::Copied, 150);
    assert_eq!(starts(&out), vec![2]);
    assert_eq!(m.captures(), 1);
    let until = Some(150 + LINGER_MS);
    assert_eq!(m.lingering(), &[Lingering { child: 1, until }]);
    assert_eq!(m.current(), Some(2));
    // The lingering child's exit is only logged.
    let out = m.step(Event::Exited(1, 0), 200);
    assert!(starts(&out).is_empty());
    assert!(m.lingering().is_empty());
    assert_eq!(m.failures(), 0);
}

#[test]
fn a_lingering_child_is_killed_ten_seconds_after_done_and_not_before() {
    let mut m = busy_machine();
    visible(&mut m, 130);
    done(&mut m, Outcome::Copied, 150);
    ready(&mut m, 170);
    assert_eq!(m.deadline(), Some(150 + LINGER_MS));
    assert!(kills(&m.step(Event::Tick, 150 + LINGER_MS - 1)).is_empty());
    let out = m.step(Event::Tick, 150 + LINGER_MS);
    assert_eq!(kills(&out), vec![1]);
    assert!(m.lingering().is_empty());
    assert_eq!(
        m.deadline(),
        None,
        "only a ready child is left: no time limit"
    );
    assert_eq!(m.current(), Some(2), "the new standby child is untouched");
}

#[test]
fn the_next_hotkey_after_done_goes_to_the_new_child_while_the_old_one_lingers() {
    let mut m = busy_machine();
    visible(&mut m, 130);
    done(&mut m, Outcome::Copied, 150);
    m.step(Event::Hotkey(shot(5)), 160);
    let out = ready(&mut m, 180);
    assert_eq!(out[0], Action::Send(2, shot(5)));
    assert_eq!(m.lingering().len(), 1);
}

#[test]
fn a_hotkey_between_shot_and_done_is_ignored_and_logged() {
    let mut m = busy_machine();
    let out = m.step(Event::Hotkey(shot(2)), 120);
    assert!(sends(&out).is_empty() && starts(&out).is_empty());
    assert!(
        out.iter()
            .any(|a| matches!(a, Action::Log(t) if t.contains("in progress")))
    );
    visible(&mut m, 130);
    let out = m.step(Event::Hotkey(shot(3)), 140);
    assert!(sends(&out).is_empty() && starts(&out).is_empty());
}

#[test]
fn no_visible_within_five_seconds_kills_replaces_and_warns() {
    let mut m = busy_machine();
    assert_eq!(m.deadline(), Some(100 + VISIBLE_TIMEOUT_MS));
    assert!(m.step(Event::Tick, 100 + VISIBLE_TIMEOUT_MS - 1).is_empty());
    let out = m.step(Event::Tick, 100 + VISIBLE_TIMEOUT_MS);
    assert_eq!(kills(&out), vec![1]);
    assert!(out.contains(&Action::Warn(true)));
    assert_eq!(starts(&out), vec![2]);
    assert_eq!(m.failures(), 1);
    assert!(m.warned());
}

#[test]
fn after_visible_there_is_no_deadline_however_long_the_user_aims() {
    let mut m = busy_machine();
    visible(&mut m, 130);
    assert_eq!(m.deadline(), None);
    assert!(m.step(Event::Tick, 10_000_000).is_empty());
    assert_eq!(m.word(), "busy");
}

#[test]
fn a_visible_capture_lowers_the_warning() {
    let mut m = busy_machine();
    m.step(Event::Tick, 100 + VISIBLE_TIMEOUT_MS);
    ready(&mut m, 5_200);
    m.step(Event::Hotkey(shot(2)), 5_300);
    let out = visible(&mut m, 5_330);
    assert!(out.contains(&Action::Warn(false)));
    assert!(!m.warned());
}

#[test]
fn a_hotkey_in_the_gap_is_held_and_sent_the_moment_the_child_is_ready() {
    let mut m = Standby::new();
    m.step(Event::Begin, 0);
    let out = m.step(Event::Hotkey(shot(5)), 5);
    assert!(sends(&out).is_empty() && starts(&out).is_empty());
    assert_eq!(sends(&ready(&mut m, 20)), vec![shot(5)]);
}

#[test]
fn never_more_than_one_capture_waits() {
    let mut m = Standby::new();
    m.step(Event::Begin, 0);
    m.step(Event::Hotkey(shot(1)), 1);
    let out = m.step(Event::Hotkey(shot(2)), 2);
    assert!(
        out.iter()
            .any(|a| matches!(a, Action::Log(t) if t.contains("ignored")))
    );
    assert_eq!(sends(&ready(&mut m, 3)), vec![shot(1)]);
}

#[test]
fn a_child_that_dies_while_standing_by_is_replaced_at_once_the_first_time() {
    let mut m = ready_machine();
    let out = exited(&mut m, 1, 500);
    assert_eq!(starts(&out), vec![2]);
    assert_eq!(m.failures(), 1);
}

#[test]
fn the_second_failure_waits_before_the_replacement_and_tick_starts_it() {
    let mut m = Standby::new();
    m.step(Event::Begin, 0);
    exited(&mut m, 9, 10);
    let out = exited(&mut m, 9, 20);
    assert!(starts(&out).is_empty());
    assert_eq!(
        m.phase(),
        &Phase::Waiting {
            until: 20 + RETRY_DELAY_MS,
            pending: None
        }
    );
    assert!(starts(&m.step(Event::Tick, 20 + RETRY_DELAY_MS - 1)).is_empty());
    assert_eq!(starts(&m.step(Event::Tick, 20 + RETRY_DELAY_MS)).len(), 1);
}

#[test]
fn three_failures_in_a_row_stop_restarts_and_raise_the_warning() {
    let mut m = Standby::new();
    m.step(Event::Begin, 0);
    exited(&mut m, 9, 10);
    exited(&mut m, 9, 20);
    m.step(Event::Tick, 2_000);
    let out = exited(&mut m, 9, 2_010);
    assert!(starts(&out).is_empty());
    assert!(out.contains(&Action::Warn(true)));
    assert_eq!(m.phase(), &Phase::Stopped);
    assert_eq!(m.deadline(), None);
    assert!(m.step(Event::Tick, 1_000_000).is_empty());
}

#[test]
fn a_hotkey_after_giving_up_retries_with_the_capture_waiting() {
    let mut m = Standby::new();
    m.step(Event::Begin, 0);
    exited(&mut m, 9, 10);
    exited(&mut m, 9, 20);
    m.step(Event::Tick, 5_000);
    exited(&mut m, 9, 5_010);
    let out = m.step(Event::Hotkey(shot(3)), 6_000);
    assert_eq!(starts(&out).len(), 1);
    assert_eq!(m.failures(), 0);
    assert_eq!(sends(&ready(&mut m, 6_020)), vec![shot(3)]);
    assert!(m.warned(), "the warning stays until a capture is visible");
    visible(&mut m, 6_050);
    assert!(!m.warned());
}

#[test]
fn a_child_not_ready_in_fifteen_seconds_is_killed_and_replaced_keeping_the_capture() {
    assert_eq!(READY_TIMEOUT_MS, 15_000);
    let mut m = Standby::new();
    m.step(Event::Begin, 1_000);
    m.step(Event::Hotkey(shot(4)), 1_100);
    assert_eq!(m.deadline(), Some(1_000 + READY_TIMEOUT_MS));
    assert!(m.step(Event::Tick, 1_000 + READY_TIMEOUT_MS - 1).is_empty());
    let out = m.step(Event::Tick, 1_000 + READY_TIMEOUT_MS);
    assert_eq!(kills(&out), vec![1]);
    assert_eq!(starts(&out), vec![2]);
    assert_eq!(sends(&ready(&mut m, 16_100)), vec![shot(4)]);
}

#[test]
fn a_ready_line_read_before_the_tick_beats_the_ready_limit() {
    // The edge reads the pipe before it checks a deadline; this is the order it then gives.
    let mut m = Standby::new();
    m.step(Event::Begin, 0);
    ready(&mut m, READY_TIMEOUT_MS + 500);
    assert!(kills(&m.step(Event::Tick, READY_TIMEOUT_MS + 500)).is_empty());
    assert_eq!(m.word(), "ready");
}

#[test]
fn a_capture_that_exits_before_done_is_a_failure() {
    let mut m = busy_machine();
    visible(&mut m, 130);
    let out = exited(&mut m, 0, 200);
    assert_eq!(m.failures(), 1);
    assert_eq!(starts(&out).len(), 1);
    assert_eq!(m.captures(), 0);
}

#[test]
fn a_reported_failure_with_the_failed_exit_code_is_replaced_without_counting() {
    let mut m = busy_machine();
    let c = cur(&m);
    let out = m.step(Event::Failed(c, String::from("clipboard busy")), 150);
    assert_eq!(starts(&out), vec![c + 1]);
    let out = m.step(Event::Exited(c, exit::FAILED as u32), 160);
    assert_eq!(m.failures(), 0);
    assert!(starts(&out).is_empty());
    assert_eq!(m.last_failure(), Some("clipboard busy"));
    assert_eq!(m.captures(), 0);
}

/// A machine whose first capture failed and whose child holds the notice of it.
fn noticing_machine() -> Standby {
    let mut m = busy_machine();
    visible(&mut m, 130);
    m.step(Event::Failed(1, String::from("the disk is full")), 150);
    m.step(Event::Staying(1, Stay::Notice), 200);
    m
}

#[test]
fn a_notice_that_waits_to_be_read_never_costs_a_key() {
    let mut m = noticing_machine();
    assert!(!m.capture_pending() && m.only_a_notice(1));
    ready(&mut m, 220);
    // It may be read for as long as it takes, and no timer runs for it.
    assert_eq!(m.deadline(), None);
    assert!(m.step(Event::Tick, 10_000_000).is_empty());
    // The next key takes its picture and replaces the notice.
    let out = m.step(Event::Hotkey(shot(2)), 10_000_001);
    assert_eq!(kills(&out), vec![1]);
    assert_eq!(sends(&out), vec![shot(2)]);
    assert!(m.lingering().is_empty());
}

#[test]
fn a_key_pressed_before_the_next_child_is_ready_replaces_the_notice_too() {
    let mut m = noticing_machine();
    m.step(Event::Hotkey(shot(2)), 210);
    assert!(m.only_a_notice(1));
    let out = ready(&mut m, 220);
    assert_eq!(kills(&out), vec![1]);
    assert_eq!(sends(&out), vec![shot(2)]);
}

#[test]
fn a_notice_that_comes_to_rest_during_the_next_capture_goes() {
    let mut m = busy_machine();
    m.step(Event::Failed(1, String::from("the disk is full")), 150);
    ready(&mut m, 160);
    // The child still finishes its work when the key is pressed again.
    assert!(kills(&m.step(Event::Hotkey(shot(2)), 170)).is_empty());
    assert_eq!(
        kills(&m.step(Event::Staying(1, Stay::Notice), 180)),
        vec![1]
    );
    assert_eq!(m.word(), "busy");
}

#[test]
fn a_quit_ends_a_notice_and_no_other_child() {
    let mut m = noticing_machine();
    ready(&mut m, 220);
    m.step(Event::Hotkey(shot(2)), 230);
    done(&mut m, Outcome::Copied, 240);
    ready(&mut m, 245);
    m.step(Event::Staying(2, Stay::InUse), 250);
    let before = m.clone();
    assert!(m.step(Event::EndNotices, 260).is_empty());
    assert_eq!(m, before);
    m.step(Event::Staying(2, Stay::Notice), 270);
    assert_eq!(kills(&m.step(Event::EndNotices, 280)), vec![2]);
    assert!(m.lingering().is_empty());
}

#[test]
fn a_child_in_use_outlives_the_linger_time_for_as_long_as_it_says_so() {
    let mut m = busy_machine();
    visible(&mut m, 130);
    done(&mut m, Outcome::Copied, 150);
    ready(&mut m, 170);
    for now in [9_000, 29_000, 49_000, 69_000] {
        m.step(Event::Staying(1, Stay::InUse), now);
        assert!(m.step(Event::Tick, now + 20_000).is_empty());
        assert_eq!(m.deadline(), Some(now + IN_USE_MS));
    }
    // Another capture leaves it alone: something of the user's is still to be done.
    assert!(kills(&m.step(Event::Hotkey(shot(2)), 90_000)).is_empty());
    visible(&mut m, 90_030);
    // One that hangs falls silent, and is ended.
    assert_eq!(kills(&m.step(Event::Tick, 69_000 + IN_USE_MS)), vec![1]);
}

#[test]
fn a_child_can_only_stay_once_its_capture_is_over() {
    for stay in [Stay::InUse, Stay::Notice] {
        let mut m = busy_machine();
        let before = m.clone();
        let out = m.step(Event::Staying(1, stay), 120);
        assert!(matches!(out.as_slice(), [Action::Log(_)]));
        assert_eq!(m, before);
    }
}

#[test]
fn a_ready_child_serving_a_key_forgets_earlier_failures() {
    let mut m = Standby::new();
    m.step(Event::Begin, 0);
    exited(&mut m, 9, 10);
    assert_eq!(m.failures(), 1);
    ready(&mut m, 20);
    assert_eq!(m.failures(), 1, "being ready alone is not enough");
    m.step(Event::Hotkey(shot(1)), 30);
    assert_eq!(m.failures(), 0);
    // Days later an isolated death counts as the first again.
    let c = cur(&m);
    m.step(
        Event::Visible {
            child: c,
            pixels_ms: 1,
            visible_ms: 2,
        },
        40,
    );
    m.step(
        Event::Done {
            child: c,
            id: String::from("i"),
            outcome: Outcome::Copied,
        },
        50,
    );
    ready(&mut m, 60);
    exited(&mut m, 9, 100_000_000);
    assert_eq!(m.failures(), 1);
}

#[test]
fn a_failed_write_kills_the_child_and_carries_the_capture_to_the_replacement() {
    let mut m = busy_machine();
    let out = m.step(Event::WriteFailed(1, String::from("broken pipe")), 101);
    assert_eq!(out[0], Action::Kill(1));
    assert_eq!(starts(&out), vec![2]);
    assert_eq!(sends(&ready(&mut m, 130)), vec![shot(1)]);
}

#[test]
fn a_start_that_fails_counts_and_the_third_drops_the_waiting_capture() {
    let mut m = Standby::new();
    m.step(Event::Begin, 0);
    m.step(Event::Hotkey(shot(8)), 1);
    m.step(Event::StartFailed(cur(&m), String::from("no file")), 2);
    m.step(Event::StartFailed(cur(&m), String::from("no file")), 3);
    assert!(matches!(
        m.phase(),
        Phase::Waiting {
            pending: Some(_),
            ..
        }
    ));
    m.step(Event::Tick, 5_000);
    let out = m.step(Event::StartFailed(cur(&m), String::from("no file")), 5_001);
    assert!(
        out.iter()
            .any(|a| matches!(a, Action::Log(t) if t.contains("dropped")))
    );
    assert_eq!(m.phase(), &Phase::Stopped);
}

#[test]
fn done_with_editor_or_pin_starts_the_role_with_its_arguments() {
    let mut m = busy_machine();
    let out = done(&mut m, Outcome::OpenedInEditor, 150);
    assert!(out.contains(&Action::StartRole(Role::Editor(String::from("x")))));
    ready(&mut m, 160);
    m.step(Event::Hotkey(shot(2)), 170);
    let out = done(&mut m, Outcome::Pinned, 180);
    assert!(out.contains(&Action::StartRole(Role::Pin(String::from("x")))));
    assert_eq!(
        Role::Editor(String::from("a")).args(),
        vec!["ui", "--open", "a"]
    );
    assert_eq!(
        Role::Pin(String::from("b")).args(),
        vec!["pin", "--add", "b"]
    );
    assert_eq!(Role::RestorePins.args(), vec!["pin", "--restore"]);
    // Pins take no focus, so they never wait their turn behind an editor.
    assert!(Role::RestorePins.pins() && Role::Pin(String::new()).pins());
    assert!(!Role::Main.pins());
    ready(&mut m, 190);
    m.step(Event::Hotkey(shot(3)), 200);
    let out = done(&mut m, Outcome::Copied, 210);
    assert!(!out.iter().any(|a| matches!(a, Action::StartRole(_))));
}

#[test]
fn thumbnail_edit_routes_only_after_the_shot_finishes() {
    let mut machine = busy_machine();
    let child = cur(&machine);
    let edit = Event::Edit(child, "1000-0".into());
    assert!(
        !machine
            .step(edit.clone(), 149)
            .iter()
            .any(|action| matches!(action, Action::StartRole(_)))
    );
    done(&mut machine, Outcome::Saved, 150);
    let current = machine.current();
    assert_eq!(
        machine.step(edit.clone(), 151),
        vec![Action::StartRole(Role::Editor("1000-0".into()))]
    );
    assert_eq!(machine.current(), current);
    machine.step(Event::Exited(child, 0), 152);
    assert!(
        !machine
            .step(edit, 153)
            .iter()
            .any(|action| matches!(action, Action::StartRole(_)))
    );
}

#[test]
fn events_from_unknown_children_are_logged_and_change_nothing() {
    let mut m = ready_machine();
    let before = m.clone();
    for event in [
        Event::Ready(99),
        Event::Exited(99, 0),
        Event::Visible {
            child: 99,
            pixels_ms: 1,
            visible_ms: 2,
        },
        Event::Done {
            child: 99,
            id: String::from("i"),
            outcome: Outcome::Copied,
        },
        Event::WriteFailed(99, String::new()),
    ] {
        let out = m.step(event.clone(), 50);
        assert_eq!(m, before, "{event:?}");
        assert!(out.iter().all(|a| matches!(a, Action::Log(_))));
    }
}

#[test]
fn quit_sends_the_quit_line_to_the_current_child_and_then_ignores_everything() {
    let mut m = ready_machine();
    assert_eq!(m.step(Event::Quit, 1), vec![Action::SendQuit(1)]);
    assert_eq!(m.word(), "quitting");
    assert!(m.step(Event::Exited(1, 0), 2).is_empty());
    assert!(m.step(Event::Hotkey(shot(1)), 3).is_empty());
    assert!(m.step(Event::Tick, 1_000_000).is_empty());
    let mut fresh = Standby::new();
    assert!(fresh.step(Event::Quit, 0).is_empty());
}

#[test]
fn backoff_is_zero_then_one_second_then_doubling_and_never_overflows() {
    assert_eq!(backoff(0), 0);
    assert_eq!(backoff(1), 0);
    assert_eq!(backoff(2), RETRY_DELAY_MS);
    assert_eq!(backoff(3), 2 * RETRY_DELAY_MS);
    assert!(backoff(u32::MAX) > 0);
}

/// A small linear congruential generator with a fixed seed, as the house style asks.
struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }
}

#[test]
fn random_runs_against_a_simulated_edge_keep_every_rule() {
    use std::collections::BTreeMap;
    for seed in 0..300u64 {
        let mut rng = Lcg(seed);
        let mut m = Standby::new();
        // The simulated edge: the processes alive, with the time each said done (if it did).
        let mut alive: BTreeMap<ChildId, Option<u64>> = BTreeMap::new();
        let mut now = 0u64;
        let mut hotkeys = 0u64;
        let mut out = m.step(Event::Begin, 0);
        for _ in 0..400 {
            for action in &out {
                match action {
                    Action::Start(c) => {
                        assert!(alive.insert(*c, None).is_none(), "seed {seed}: id reused");
                    }
                    Action::Kill(c) => {
                        alive.remove(c);
                    }
                    Action::Send(c, s) => {
                        assert_eq!(
                            m.current(),
                            Some(*c),
                            "seed {seed}: sent to a non-current child"
                        );
                        assert!(alive.contains_key(c), "seed {seed}: sent to a dead child");
                        assert!(s.qpc <= hotkeys);
                    }
                    _ => {}
                }
            }
            // Invariants after every step.
            if let Some(c) = m.current() {
                assert!(
                    alive.contains_key(&c),
                    "seed {seed}: current child {c} not alive"
                );
            }
            let lingering = m.lingering().len();
            let current = usize::from(m.has_child());
            if m.word() != "quitting" {
                assert!(
                    alive.len() <= current + lingering,
                    "seed {seed}: untracked child"
                );
            }
            // While quitting, the job object ends lingering children, not a tick.
            for until in m
                .lingering()
                .iter()
                .filter(|_| m.word() != "quitting")
                .filter_map(|l| l.until)
            {
                assert!(
                    now < until + 3_000,
                    "seed {seed}: a child lingered too long"
                );
            }
            assert!(m.failures() <= MAX_FAILURES);
            if m.word() == "stopped" {
                assert!(m.warned());
            }
            now += rng.next() % 3_000;
            let ids: Vec<ChildId> = alive.keys().copied().collect();
            let pick = ids.get((rng.next() as usize) % ids.len().max(1)).copied();
            let event = match (rng.next() % 12, pick) {
                (0, _) => {
                    hotkeys += 1;
                    Event::Hotkey(shot(hotkeys))
                }
                (7, _) => {
                    hotkeys += 1;
                    Event::Hotkey(delayed(5, hotkeys))
                }
                (8, _) if rng.next().is_multiple_of(4) => Event::Suspend,
                (8, _) if rng.next().is_multiple_of(4) => Event::EndCountdown,
                (1, Some(c)) => Event::Ready(c),
                (2, Some(c)) => Event::Visible {
                    child: c,
                    pixels_ms: 1,
                    visible_ms: 2,
                },
                (3, Some(c)) => Event::Done {
                    child: c,
                    id: String::from("i"),
                    outcome: Outcome::Copied,
                },
                (4, Some(c)) => {
                    alive.remove(&c);
                    Event::Exited(c, (rng.next() % 3) as u32)
                }
                (5, Some(c)) => Event::Failed(c, String::from("f")),
                (11, Some(c)) if rng.next().is_multiple_of(2) => Event::Staying(c, Stay::InUse),
                (11, Some(c)) => Event::Staying(c, Stay::Notice),
                (9, _) if rng.next().is_multiple_of(8) => Event::EndNotices,
                (6, _) if rng.next().is_multiple_of(50) => Event::Quit,
                _ => Event::Tick,
            };
            // A tick always arrives in time for a deadline, as the edge's wait guarantees.
            if let Some(d) = m.deadline()
                && now > d
            {
                out = m.step(Event::Tick, d);
                for action in &out {
                    if let Action::Kill(c) = action {
                        alive.remove(c);
                    }
                    if let Action::Start(c) = action {
                        alive.insert(*c, None);
                    }
                }
            }
            out = m.step(event, now);
        }
    }
}

fn delayed(seconds: u32, qpc: u64) -> Shot {
    Shot {
        mode: Mode::SelectAfterDelay(seconds),
        after: After::Annotate,
        qpc,
    }
}

/// A machine whose child was sent a five second delay at 1000 and is counting down.
fn counting_machine() -> Standby {
    let mut m = ready_machine();
    m.step(Event::Hotkey(delayed(5, 1)), 1_000);
    assert_eq!(m.word(), "busy");
    m
}

#[test]
fn a_countdown_moves_the_visible_deadline_by_its_length() {
    let mut m = counting_machine();
    assert_eq!(m.deadline(), Some(1_000 + 5_000 + VISIBLE_TIMEOUT_MS));
    assert!(kills(&m.step(Event::Tick, 10_999)).is_empty());
    visible(&mut m, 6_060);
    assert_eq!(m.deadline(), None);

    let mut m = counting_machine();
    let child = cur(&m);
    assert_eq!(kills(&m.step(Event::Tick, 11_000)), vec![child]);
    assert!(m.warned());
}

#[test]
fn the_same_delayed_capture_again_cancels_its_countdown_once() {
    let mut m = counting_machine();
    let child = cur(&m);
    let out = m.step(Event::Hotkey(delayed(5, 2)), 3_000);
    assert_eq!(out[0], Action::Cancel(child));
    assert!(sends(&out).is_empty() && kills(&out).is_empty());
    // A third press while the child is ending asks for nothing more.
    let out = m.step(Event::Hotkey(delayed(5, 3)), 3_010);
    assert!(!out.contains(&Action::Cancel(child)) && sends(&out).is_empty());
    // A child that does not react is not waited for as long as the countdown.
    assert_eq!(m.deadline(), Some(3_000 + VISIBLE_TIMEOUT_MS));
    let out = done(&mut m, Outcome::Cancelled, 3_020);
    assert_eq!(starts(&out), vec![child + 1]);
    assert_eq!(m.failures(), 0);
    ready(&mut m, 3_050);
    assert_eq!(
        sends(&m.step(Event::Hotkey(delayed(5, 4)), 4_000)),
        vec![delayed(5, 4)]
    );
}

#[test]
fn another_capture_during_a_countdown_goes_to_the_same_child_at_once() {
    for other in [
        shot(9),
        delayed(3, 9),
        Shot {
            after: After::Quiet,
            ..delayed(5, 9)
        },
    ] {
        let mut m = counting_machine();
        let child = cur(&m);
        let out = m.step(Event::Hotkey(other.clone()), 2_000);
        assert_eq!(out[0], Action::Send(child, other.clone()));
        assert!(starts(&out).is_empty() && kills(&out).is_empty());
        let wait = match other.mode {
            Mode::SelectAfterDelay(seconds) => u64::from(seconds) * 1_000,
            _ => 0,
        };
        assert_eq!(m.deadline(), Some(2_000 + wait + VISIBLE_TIMEOUT_MS));
    }
}

#[test]
fn a_press_after_the_countdown_ended_is_a_press_during_a_capture() {
    let mut m = counting_machine();
    for (at, seen) in [(6_000, false), (6_100, true)] {
        if seen {
            visible(&mut m, at);
        }
        for press in [delayed(5, 2), shot(2)] {
            let out = m.step(Event::Hotkey(press), at);
            assert!(matches!(out.as_slice(), [Action::Log(text)] if text.contains("ignored")));
        }
    }
}

#[test]
fn sleep_ends_a_countdown_without_a_failure() {
    let mut m = counting_machine();
    let child = cur(&m);
    assert!(m.counting(3_000));
    let out = m.step(Event::Suspend, 3_000);
    assert_eq!(out[0], Action::Cancel(child));
    assert!(!m.counting(3_000));
    // The child answered before the computer slept or right after it woke.
    let out = done(&mut m, Outcome::Cancelled, 3_020);
    assert_eq!(starts(&out), vec![child + 1]);
    assert_eq!((m.failures(), m.warned()), (0, false));

    // The clock ran on for an hour and the child's answer is not there yet.
    let mut m = counting_machine();
    m.step(Event::Suspend, 3_000);
    let woke = 3_600_000;
    let out = m.step(Event::Tick, woke);
    assert!(kills(&out).is_empty() && !out.contains(&Action::Warn(true)));
    assert_eq!(m.deadline(), Some(woke + VISIBLE_TIMEOUT_MS));
    done(&mut m, Outcome::Cancelled, woke + 20);
    assert_eq!((m.failures(), m.warned()), (0, false));
}

#[test]
fn a_child_that_hangs_after_a_sleep_is_still_replaced() {
    let mut m = counting_machine();
    let child = cur(&m);
    m.step(Event::Suspend, 3_000);
    let woke = 3_600_000;
    m.step(Event::Tick, woke);
    let out = m.step(Event::Tick, woke + VISIBLE_TIMEOUT_MS);
    assert_eq!(kills(&out), vec![child]);
    assert_eq!(m.failures(), 1);
}

#[test]
fn sleep_and_quit_touch_nothing_but_a_countdown() {
    for event in [Event::Suspend, Event::EndCountdown] {
        // A capture in progress, before and after it shows, and one whose countdown is over.
        let mut busy = ready_machine();
        busy.step(Event::Hotkey(shot(1)), 1_000);
        let mut shown = busy.clone();
        visible(&mut shown, 1_050);
        let mut over = counting_machine();
        visible(&mut over, 6_060);
        for mut m in [ready_machine(), busy, shown, over] {
            let before = m.clone();
            assert!(!m.counting(6_100));
            assert_eq!(m.step(event.clone(), 6_100), []);
            assert_eq!(m, before);
        }
    }
}

#[test]
fn a_delayed_capture_that_waits_for_its_child_is_dropped_the_same_way() {
    for event in [Event::Suspend, Event::EndCountdown] {
        let mut m = Standby::new();
        m.step(Event::Begin, 0);
        m.step(Event::Hotkey(delayed(5, 1)), 10);
        assert!(m.counting(10) && m.capture_pending());
        let out = m.step(event, 20);
        assert!(matches!(out.as_slice(), [Action::Log(_)]));
        assert!(!m.capture_pending());
        assert!(sends(&ready(&mut m, 30)).is_empty());
        assert_eq!(m.word(), "ready");
    }
}

#[test]
fn a_quit_ends_a_countdown_with_the_ordinary_deadline() {
    let mut m = counting_machine();
    let child = cur(&m);
    let out = m.step(Event::EndCountdown, 3_000);
    assert_eq!(out[0], Action::Cancel(child));
    assert_eq!(m.deadline(), Some(3_000 + VISIBLE_TIMEOUT_MS));
    assert!(m.step(Event::EndCountdown, 3_010).is_empty());
}
