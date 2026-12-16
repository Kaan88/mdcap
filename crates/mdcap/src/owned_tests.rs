use std::collections::BTreeMap;

use super::*;
use crate::takeover::{self, ADVANCED, KEYBOARD};

const HOTKEYS: &str = "DisabledHotkeys";
const PRINT: &str = "PrintScreenKeyForSnippingEnabled";

/// A registry and a journal file in memory. Every write, save and remove is counted, and
/// once the budget is spent each of them fails without effect: what a kill at that point
/// leaves behind.
#[derive(Clone, Default)]
struct World {
    values: BTreeMap<(String, String), Val>,
    journal: Option<String>,
    writes: Vec<String>,
    budget: Option<usize>,
    unreadable: bool,
}

impl World {
    fn with(hotkeys: Val, print: Val) -> Self {
        let mut world = World::default();
        world.set(ADVANCED, HOTKEYS, hotkeys);
        world.set(KEYBOARD, PRINT, print);
        world
    }
    fn set(&mut self, key: &str, value: &str, data: Val) {
        if data == Val::Absent {
            self.values.remove(&(key.into(), value.into()));
        } else {
            self.values.insert((key.into(), value.into()), data);
        }
    }
    fn get(&self, key: &str, value: &str) -> Val {
        self.values
            .get(&(key.into(), value.into()))
            .cloned()
            .unwrap_or(Val::Absent)
    }
    fn pair(&self) -> (Val, Val) {
        (self.get(ADVANCED, HOTKEYS), self.get(KEYBOARD, PRINT))
    }
    fn spend(&mut self) -> Result<(), String> {
        match &mut self.budget {
            Some(0) => Err("killed".into()),
            Some(left) => {
                *left -= 1;
                Ok(())
            }
            None => Ok(()),
        }
    }
    fn run(&mut self, set: &Set, want: Want, decide: bool) -> Result<Outcome, String> {
        let mut store = Store(std::ptr::from_mut(self));
        let mut reg = Reg(std::ptr::from_mut(self));
        reconcile(&mut reg, &mut store, set, want, decide)
    }
    fn look(&mut self, set: &Set, want: Option<Want>) -> State {
        let mut store = Store(std::ptr::from_mut(self));
        let mut reg = Reg(std::ptr::from_mut(self));
        inspect(&mut reg, &mut store, set, want).unwrap()
    }
}

// Two views of one world, as the registry and the journal file are two views of one disk.
struct Reg(*mut World);
struct Store(*mut World);

#[allow(unsafe_code)]
impl Registry for Reg {
    fn read(&mut self, key: &str, value: &str) -> Result<Val, String> {
        // SAFETY: the world outlives both views and is used from one thread.
        let world = unsafe { &mut *self.0 };
        if world.unreadable {
            return Err("access denied".into());
        }
        Ok(world.get(key, value))
    }
    fn write(&mut self, key: &str, value: &str, data: &Val) -> Result<(), String> {
        // SAFETY: as above.
        let world = unsafe { &mut *self.0 };
        world.spend()?;
        world.writes.push(format!("{value}={}", data.to_field()));
        world.set(key, value, data.clone());
        Ok(())
    }
}

#[allow(unsafe_code)]
impl JournalStore for Store {
    fn load(&mut self) -> Result<Option<String>, String> {
        // SAFETY: as above.
        Ok(unsafe { &*self.0 }.journal.clone())
    }
    fn save(&mut self, text: &str) -> Result<(), String> {
        // SAFETY: as above.
        let world = unsafe { &mut *self.0 };
        world.spend()?;
        world.journal = Some(text.to_owned());
        Ok(())
    }
    fn remove(&mut self) -> Result<(), String> {
        // SAFETY: as above.
        let world = unsafe { &mut *self.0 };
        world.spend()?;
        world.journal = None;
        Ok(())
    }
}

fn sz(text: &str) -> Val {
    Val::Sz(text.into())
}

#[test]
fn taking_journals_first_and_giving_back_restores_exactly() {
    let set = takeover::set();
    let mut world = World::with(sz("X"), Val::Dword(1));
    assert_eq!(world.look(&set, Some(Want::On)), State::Off);
    let taken = world.run(&set, Want::On, false).unwrap();
    assert_eq!(taken.state, State::On);
    assert_eq!(taken.changed.len(), 2);
    assert_eq!(world.pair(), (sz("XSR"), Val::Dword(0)));
    assert_eq!(world.look(&set, Some(Want::On)), State::On);
    assert_eq!(world.look(&set, None), State::On);
    // Again: nothing to do, nothing written.
    world.writes.clear();
    assert_eq!(world.run(&set, Want::On, false).unwrap().state, State::On);
    assert!(world.writes.is_empty());

    let back = world.run(&set, Want::Off, false).unwrap();
    assert_eq!(back.state, State::Off);
    assert_eq!(world.pair(), (sz("X"), Val::Dword(1)));
    assert_eq!(world.journal, None);
    // Off with no journal touches nothing, whatever the values are.
    world.set(KEYBOARD, PRINT, Val::Dword(0));
    world.writes.clear();
    assert_eq!(world.run(&set, Want::Off, true).unwrap().state, State::Off);
    assert!(world.writes.is_empty() && world.journal.is_none());
}

#[test]
fn values_already_as_wanted_are_recorded_and_never_written() {
    let set = takeover::set();
    let mut world = World::with(sz("SR"), Val::Dword(0));
    assert_eq!(world.run(&set, Want::On, false).unwrap().state, State::On);
    assert!(world.writes.is_empty());
    assert_eq!(world.run(&set, Want::Off, false).unwrap().state, State::Off);
    assert!(world.writes.is_empty());
    assert_eq!(world.pair(), (sz("SR"), Val::Dword(0)));
}

#[test]
fn an_unreadable_value_changes_nothing() {
    let set = takeover::set();
    let mut world = World::with(Val::Absent, Val::Absent);
    world.unreadable = true;
    assert!(world.run(&set, Want::On, true).is_err());
    assert!(world.writes.is_empty() && world.journal.is_none());
}

/// Astra H3: Print Screen began at 1, mdcap set 0, the user set it back to 1 in Windows.
#[test]
fn a_value_the_user_changed_back_is_a_conflict_and_nothing_is_written() {
    let set = takeover::set();
    let mut world = World::with(Val::Absent, Val::Dword(1));
    world.run(&set, Want::On, false).unwrap();
    world.set(KEYBOARD, PRINT, Val::Dword(1));
    world.writes.clear();
    let journal = world.journal.clone();
    for _ in 0..3 {
        let State::Conflict(found) = world.run(&set, Want::On, false).unwrap().state else {
            panic!("expected a conflict");
        };
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].value, PRINT);
        assert_eq!(found[0].live, Val::Dword(1));
    }
    assert!(world.writes.is_empty());
    assert_eq!(world.journal, journal);
    assert!(matches!(
        world.look(&set, Some(Want::On)),
        State::Conflict(_)
    ));
    assert!(matches!(world.look(&set, None), State::Conflict(_)));

    // The user decides to keep Windows' value: the other value is given back, this one
    // is left exactly as the user set it.
    let mut keep = world.clone();
    assert_eq!(keep.run(&set, Want::Off, true).unwrap().state, State::Off);
    assert_eq!(keep.pair(), (Val::Absent, Val::Dword(1)));
    assert_eq!(keep.writes, ["DisabledHotkeys=absent"]);

    // Or to take the keys again: only then is the value written, and the value the user
    // had set is what a later give-back restores.
    assert_eq!(world.run(&set, Want::On, true).unwrap().state, State::On);
    assert_eq!(world.pair(), (sz("SR"), Val::Dword(0)));
    assert_eq!(world.writes, ["PrintScreenKeyForSnippingEnabled=dword:0"]);
}

#[test]
fn a_third_value_is_a_conflict_in_both_directions_and_survives_every_path() {
    let set = takeover::set();
    let mut world = World::with(sz("X"), Val::Dword(1));
    world.run(&set, Want::On, false).unwrap();
    world.set(ADVANCED, HOTKEYS, sz("XSRQ"));
    world.writes.clear();
    for want in [Want::On, Want::Off] {
        assert!(matches!(
            world.run(&set, want, false).unwrap().state,
            State::Conflict(_)
        ));
        assert!(world.writes.is_empty(), "{want:?}");
    }
    // An explicit give-back restores what is still mdcap's and keeps the user's value.
    assert_eq!(world.run(&set, Want::Off, true).unwrap().state, State::Off);
    assert_eq!(world.pair(), (sz("XSRQ"), Val::Dword(1)));
}

/// Explorer reads `DisabledHotkeys` as a set of letters: the same letters in another order
/// are still what mdcap wrote, and giving back restores the original.
#[test]
fn the_same_hotkey_letters_in_another_order_are_still_mdcaps() {
    let set = takeover::set();
    let mut world = World::with(Val::Absent, Val::Dword(1));
    world.run(&set, Want::On, false).unwrap();
    world.set(ADVANCED, HOTKEYS, sz("RS"));
    world.writes.clear();
    assert_eq!(world.look(&set, Some(Want::On)), State::On);
    assert_eq!(world.run(&set, Want::On, false).unwrap().state, State::On);
    assert!(world.writes.is_empty());
    assert_eq!(world.run(&set, Want::Off, false).unwrap().state, State::Off);
    assert_eq!(world.pair(), (Val::Absent, Val::Dword(1)));

    // An original kept in another order counts as the original.
    let mut world = World::with(sz("XQ"), Val::Dword(1));
    world.run(&set, Want::On, false).unwrap();
    world.set(ADVANCED, HOTKEYS, sz("QX"));
    world.writes.clear();
    assert_eq!(world.run(&set, Want::Off, false).unwrap().state, State::Off);
    assert_eq!(world.writes, ["PrintScreenKeyForSnippingEnabled=dword:1"]);
    assert_eq!(world.get(ADVANCED, HOTKEYS), sz("QX"));
}

#[test]
fn hotkey_letters_compare_as_a_set_and_nothing_else_does() {
    assert!(takeover::same_letters(&sz("SR"), &sz("RS")));
    assert!(takeover::same_letters(&sz("SRR"), &sz("RS")));
    assert!(!takeover::same_letters(&sz("SRQ"), &sz("RS")));
    assert!(!takeover::same_letters(&sz(""), &Val::Absent));
    assert!(!takeover::same_letters(&sz("s"), &sz("S")));
    assert!(takeover::same_letters(&Val::Dword(0), &Val::Dword(0)));
}

#[test]
fn a_value_set_back_to_the_original_is_given_back_without_a_write() {
    let set = takeover::set();
    let mut world = World::with(sz("X"), Val::Dword(1));
    world.run(&set, Want::On, false).unwrap();
    world.set(KEYBOARD, PRINT, Val::Dword(1));
    world.writes.clear();
    assert_eq!(world.run(&set, Want::Off, false).unwrap().state, State::Off);
    assert_eq!(world.writes, ["DisabledHotkeys=sz:X"]);
}

/// A kill between any two steps, then the same call again, ends where an undisturbed call
/// ends; and a step that was journalled but never ran is told apart from one that ran and
/// was undone by the user.
#[test]
fn a_kill_at_every_step_is_finished_by_the_next_call() {
    let set = takeover::set();
    let start = World::with(sz("X"), Val::Dword(1));
    let mut whole = start.clone();
    whole.run(&set, Want::On, false).unwrap();
    let taken = whole.clone();
    let steps_on = 1 + 2 * 2;
    for budget in 0..=steps_on {
        let mut world = start.clone();
        world.budget = Some(budget);
        let first = world.run(&set, Want::On, false);
        assert_eq!(first.is_err(), budget < steps_on, "budget {budget}");
        // Whatever was reached, looking at it never reports a conflict.
        world.budget = None;
        assert!(
            !matches!(world.look(&set, Some(Want::On)), State::Conflict(_)),
            "budget {budget}"
        );
        assert_eq!(world.run(&set, Want::On, false).unwrap().state, State::On);
        assert_eq!(world.pair(), taken.pair(), "budget {budget}");
        assert_eq!(world.journal, taken.journal, "budget {budget}");
        // No value was written twice.
        let mut writes = world.writes.clone();
        writes.sort();
        writes.dedup();
        assert_eq!(writes.len(), world.writes.len(), "budget {budget}");
    }
    // Giving back: journal the intent, write, mark, for each value, then remove the journal.
    let steps_off = 2 * 3 + 1;
    for budget in 0..=steps_off {
        let mut world = taken.clone();
        world.writes.clear();
        world.budget = Some(budget);
        let first = world.run(&set, Want::Off, false);
        assert_eq!(first.is_err(), budget < steps_off, "budget {budget}");
        world.budget = None;
        assert!(
            !matches!(world.look(&set, Some(Want::Off)), State::Conflict(_)),
            "budget {budget}"
        );
        assert_eq!(world.run(&set, Want::Off, false).unwrap().state, State::Off);
        assert_eq!(world.pair(), start.pair(), "budget {budget}");
        assert_eq!(world.journal, None);
        let mut writes = world.writes.clone();
        writes.sort();
        writes.dedup();
        assert_eq!(writes.len(), world.writes.len(), "budget {budget}");
    }
}

/// A give-back killed part way, after which the setting says "on" again: the values that
/// were given back are taken again, and none of it reads as a change from outside.
#[test]
fn a_killed_give_back_followed_by_taking_again_is_not_a_conflict() {
    let set = takeover::set();
    let start = World::with(sz("X"), Val::Dword(1));
    let mut taken = start.clone();
    taken.run(&set, Want::On, false).unwrap();
    for budget in 0..7 {
        let mut world = taken.clone();
        world.budget = Some(budget);
        let _ = world.run(&set, Want::Off, false);
        world.budget = None;
        assert_eq!(
            world.run(&set, Want::On, false).unwrap().state,
            State::On,
            "budget {budget}"
        );
        assert_eq!(world.pair(), taken.pair(), "budget {budget}");
        assert_eq!(world.run(&set, Want::Off, false).unwrap().state, State::Off);
        assert_eq!(world.pair(), start.pair(), "budget {budget}");
    }
}

/// A kill during a give-back, then the user changes a value mdcap had not reached yet:
/// the replay restores nothing over it.
#[test]
fn a_replayed_give_back_never_overwrites_a_newer_value() {
    let set = takeover::set();
    let mut world = World::with(sz("X"), Val::Dword(1));
    world.run(&set, Want::On, false).unwrap();
    // Journal "restoring", write, mark for the first value; killed before the second.
    world.budget = Some(3);
    assert!(world.run(&set, Want::Off, false).is_err());
    world.budget = None;
    assert_eq!(world.pair(), (sz("X"), Val::Dword(0)));
    world.set(KEYBOARD, PRINT, Val::Dword(7));
    world.set(ADVANCED, HOTKEYS, sz("Y"));
    world.writes.clear();
    // The first value is no longer mdcap's (restored, then changed): left alone. The
    // second is a conflict: automatic paths stop, an explicit give-back keeps it.
    assert!(matches!(
        world.run(&set, Want::Off, false).unwrap().state,
        State::Conflict(_)
    ));
    assert_eq!(world.run(&set, Want::Off, true).unwrap().state, State::Off);
    assert!(world.writes.is_empty());
    assert_eq!(world.pair(), (sz("Y"), Val::Dword(7)));
}

#[test]
fn a_damaged_journal_stops_everything() {
    let set = takeover::set();
    let mut world = World::with(sz("X"), Val::Dword(1));
    world.run(&set, Want::On, false).unwrap();
    let good = world.journal.clone().unwrap();
    world.writes.clear();
    for bad in [
        good.replace("applied", "appled"),
        good.lines().take(2).collect::<Vec<_>>().join("\n"),
        format!("{good}{}", good.lines().nth(1).unwrap()),
        good.replace("dword:1", "dword:x"),
        good.replace(PRINT, "SomethingElse"),
        "mdcap-owned-registry 1\n".to_owned(),
        "not a journal".to_owned(),
    ] {
        world.journal = Some(bad.clone());
        for (want, decide) in [(Want::On, false), (Want::Off, true), (Want::On, true)] {
            assert!(
                matches!(
                    world.run(&set, want, decide).unwrap().state,
                    State::Damaged(_)
                ),
                "{bad}"
            );
        }
        assert!(matches!(world.look(&set, None), State::Damaged(_)));
        assert!(world.writes.is_empty());
        assert_eq!(world.journal.as_deref(), Some(bad.as_str()));
    }
}

fn old_backup(hotkeys: &Val, print: &Val) -> String {
    format!(
        "{ADVANCED}\t{HOTKEYS}\t{}\n{KEYBOARD}\t{PRINT}\t{}\n",
        hotkeys.to_field(),
        print.to_field()
    )
}

/// Astra H5: the first builds saved `X` and wrote `SR` over it.
#[test]
fn a_backup_of_the_first_format_is_recognised_when_the_registry_confirms_it() {
    let set = takeover::set();
    let mut world = World::with(sz("SR"), Val::Dword(0));
    world.journal = Some(old_backup(&sz("X"), &Val::Dword(1)));
    assert_eq!(world.look(&set, Some(Want::On)), State::On);
    assert_eq!(world.run(&set, Want::On, false).unwrap().state, State::On);
    assert!(world.writes.is_empty());
    assert_eq!(world.run(&set, Want::Off, false).unwrap().state, State::Off);
    assert_eq!(world.pair(), (sz("X"), Val::Dword(1)));
    assert_eq!(world.journal, None);

    // The later build that merged the letters, with and without its "applied" lines.
    for applied in [false, true] {
        let mut world = World::with(sz("XSR"), Val::Dword(0));
        let mut text = old_backup(&sz("X"), &Val::Dword(1));
        if applied {
            for line in old_backup(&sz("XSR"), &Val::Dword(0)).lines() {
                text.push_str(&format!("# applied\t{line}\n"));
            }
        }
        world.journal = Some(text);
        assert_eq!(world.look(&set, Some(Want::On)), State::On, "{applied}");
        assert_eq!(world.run(&set, Want::Off, false).unwrap().state, State::Off);
        assert_eq!(world.pair(), (sz("X"), Val::Dword(1)));
    }
}

#[test]
fn an_old_backup_the_registry_does_not_confirm_is_a_conflict_not_a_dead_end() {
    let set = takeover::set();
    // The user set Print Screen back to 1 before upgrading (H3 through the old format).
    let mut world = World::with(sz("SR"), Val::Dword(1));
    world.journal = Some(old_backup(&Val::Absent, &Val::Dword(1)));
    assert!(matches!(
        world.run(&set, Want::On, false).unwrap().state,
        State::Conflict(_)
    ));
    assert!(world.writes.is_empty());
    // Giving back still works, and removes the old file: Search and Run come back.
    assert_eq!(world.run(&set, Want::Off, false).unwrap().state, State::Off);
    assert_eq!(world.pair(), (Val::Absent, Val::Dword(1)));
    assert_eq!(world.writes, ["DisabledHotkeys=absent"]);

    // A value neither build could have written.
    let mut world = World::with(sz("XYZ"), Val::Dword(0));
    world.journal = Some(old_backup(&sz("X"), &Val::Dword(1)));
    for want in [Want::On, Want::Off] {
        assert!(matches!(
            world.run(&set, want, false).unwrap().state,
            State::Conflict(_)
        ));
    }
    assert!(world.writes.is_empty());
    assert_eq!(world.run(&set, Want::Off, true).unwrap().state, State::Off);
    assert_eq!(world.pair(), (sz("XYZ"), Val::Dword(1)));

    // A restore the earlier build had begun is carried on, never turned round.
    let mut world = World::with(sz("X"), Val::Dword(0));
    world.journal = Some(format!(
        "{}\n{}",
        takeover::LEGACY_RESTORING,
        old_backup(&sz("X"), &Val::Dword(1))
    ));
    assert_eq!(world.look(&set, None), State::Unfinished);
    assert_eq!(world.run(&set, Want::Off, false).unwrap().state, State::Off);
    assert_eq!(world.pair(), (sz("X"), Val::Dword(1)));
}

fn run_value(world: &World) -> Val {
    world.get(crate::startup::KEY, crate::startup::NAME)
}

#[test]
fn the_run_entry_is_written_only_where_there_is_none_and_removed_only_when_its_own() {
    let exe = std::path::Path::new(r"C:\Program Files\mdcap\mdcap.exe");
    let set = crate::startup::set(exe).unwrap();
    let command = sz("\"C:\\Program Files\\mdcap\\mdcap.exe\"");
    let mut world = World::default();
    assert_eq!(world.run(&set, Want::On, false).unwrap().state, State::On);
    assert_eq!(run_value(&world), command);
    assert_eq!(world.run(&set, Want::Off, false).unwrap().state, State::Off);
    assert_eq!(run_value(&world), Val::Absent);

    // The user removed the entry (or Windows did) while the setting was on: not recreated.
    world.run(&set, Want::On, false).unwrap();
    world.set(crate::startup::KEY, crate::startup::NAME, Val::Absent);
    world.writes.clear();
    assert!(matches!(
        world.run(&set, Want::On, false).unwrap().state,
        State::Conflict(_)
    ));
    assert!(world.writes.is_empty());
    // Turning it off settles it without a write; turning it on again is a new decision.
    assert_eq!(world.run(&set, Want::Off, false).unwrap().state, State::Off);
    assert!(world.writes.is_empty());

    // Another command under mdcap's name is never replaced or removed.
    let other = sz("\"D:\\portable\\mdcap.exe\" --flag");
    let mut world = World::default();
    world.set(crate::startup::KEY, crate::startup::NAME, other.clone());
    for (want, decide) in [(Want::On, false), (Want::On, true), (Want::Off, true)] {
        let state = world.run(&set, want, decide).unwrap().state;
        assert_eq!(
            matches!(state, State::Conflict(_)),
            want == Want::On,
            "{state:?}"
        );
        assert_eq!(run_value(&world), other);
    }
    assert!(world.writes.is_empty() && world.journal.is_none());

    // The entry the old installer wrote (unquoted, other case) is adopted: on writes
    // nothing, off removes it.
    let installed = sz(r"c:\program files\mdcap\MDCAP.exe");
    let mut world = World::default();
    world.set(crate::startup::KEY, crate::startup::NAME, installed.clone());
    assert_eq!(world.run(&set, Want::On, false).unwrap().state, State::On);
    assert!(world.writes.is_empty());
    assert_eq!(world.run(&set, Want::Off, false).unwrap().state, State::Off);
    assert_eq!(run_value(&world), Val::Absent);
    world.set(crate::startup::KEY, crate::startup::NAME, installed);
    assert_eq!(world.run(&set, Want::Off, false).unwrap().state, State::Off);
    assert_eq!(run_value(&world), Val::Absent);
}

#[test]
fn the_journal_round_trips_and_refuses_values_it_cannot_hold() {
    let set = takeover::set();
    let mut world = World::with(sz("a b"), Val::Dword(u32::MAX));
    world.run(&set, Want::On, false).unwrap();
    let text = world.journal.clone().unwrap();
    assert!(text.starts_with("mdcap-owned-registry 1\napplied\t"));
    let entries = decode(&text, &set).unwrap().unwrap();
    assert_eq!(encode(&entries).unwrap(), text);
    let mut bad = entries;
    bad[0].original = sz("two\tfields");
    assert!(encode(&bad).is_err());
}
