//! The registry values mdcap changes for the user, and the journal that says which are its own.
//!
//! mdcap changes three values of the user's Windows account: the two that give it the
//! Windows capture keys ([`crate::takeover`]) and its `Run` entry. For each value the journal
//! keeps what was there before (`original`), what mdcap wrote (`written`) and how far that
//! step got. A change is journalled, with the result it expects, before it is made, and
//! marked once it is verified. Reading the journal together with the live registry then
//! answers every question without inference:
//!
//! | step | live value | wanted on | wanted off |
//! |---|---|---|---|
//! | `applying` | original | write `written` | mark `restored` (never ran) |
//! | `applying` | written | mark `applied` | write original |
//! | `applied` | written | nothing | write original |
//! | `applied` | original | **conflict** (changed back outside mdcap) | mark `restored` |
//! | `restoring` | written | mark `applied` (never ran) | write original |
//! | `restoring` | original | take again from the live value | mark `restored` |
//! | `restored` | anything | take again from the live value | nothing |
//! | any but `restored` | neither | **conflict** | **conflict** |
//!
//! "Original" and "written" compare by the target's [`Target::same`]: exactly, except
//! Explorer's `DisabledHotkeys`, where the same letters in any order are the same value.
//!
//! A conflict means the user or Windows changed the value after mdcap did. The automatic
//! paths (the resident at start, a changed settings file) then write nothing at all, for any
//! value of the set, and report it; Settings shows it and the user decides. An explicit
//! command (the tray's two items, `--takeover`, `--restore`, uninstalling, the buttons the
//! conflict shows) is that decision: giving back leaves a conflicting value as it is and
//! drops mdcap's claim on it, taking again starts over from the value that is there now.
//! No path ever overwrites a value that is neither what mdcap wrote nor the original.
//!
//! When every value is `restored` the journal is removed: mdcap owns nothing.
//!
//! This module holds the rules only. The registry and the journal file are reached through
//! two small traits, so every row of the table, and a kill between any two steps, is tested
//! without touching Windows.

use crate::takeover::Val;

/// The registry under `HKEY_CURRENT_USER`, or a stand-in.
pub trait Registry {
    fn read(&mut self, key: &str, value: &str) -> Result<Val, String>;
    fn write(&mut self, key: &str, value: &str, data: &Val) -> Result<(), String>;
}

/// Where one set's journal is kept. `save` must be durable and atomic.
pub trait JournalStore {
    fn load(&mut self) -> Result<Option<String>, String>;
    fn save(&mut self, text: &str) -> Result<(), String>;
    fn remove(&mut self) -> Result<(), String>;
}

/// How far the change of one value got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// `written` is about to be written; the live value says whether it was.
    Applying,
    /// `written` was written and read back.
    Applied,
    /// `original` is about to be written back.
    Restoring,
    /// `original` is back, or mdcap gave the value up. It is not mdcap's any more.
    Restored,
}

impl Step {
    fn word(self) -> &'static str {
        match self {
            Step::Applying => "applying",
            Step::Applied => "applied",
            Step::Restoring => "restoring",
            Step::Restored => "restored",
        }
    }

    fn parse(word: &str) -> Option<Step> {
        [
            Step::Applying,
            Step::Applied,
            Step::Restoring,
            Step::Restored,
        ]
        .into_iter()
        .find(|step| step.word() == word)
    }
}

/// One journalled value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub key: String,
    pub value: String,
    pub step: Step,
    /// What was there before mdcap, and what giving back writes.
    pub original: Val,
    /// What mdcap wrote, or was about to.
    pub written: Val,
}

/// What taking a value means, from the value that is there now: `(original, written)`.
/// An error is a value mdcap must not take (another program's `Run` command).
pub type Plan = Box<dyn Fn(&Val) -> Result<(Val, Val), String>>;

/// Reads a journal of an earlier format into entries, given the live values in target order;
/// `None` when the text is not one.
pub type Legacy = fn(&str, &[Val]) -> Option<Vec<Entry>>;

/// One value of a set.
pub struct Target {
    pub key: String,
    pub value: String,
    pub plan: Plan,
    /// With no journal, whether the live value is one an earlier mdcap wrote without one,
    /// and so may be given back: `(original, written)`. Only the `Run` entry has this (the
    /// old installer wrote it).
    pub adopt: Option<Plan>,
    /// Whether the live value counts as the given one. [`exact`] for most values; Explorer's
    /// `DisabledHotkeys` is a set of letters, so its order does not matter.
    pub same: fn(&Val, &Val) -> bool,
}

/// The values are identical.
pub fn exact(live: &Val, other: &Val) -> bool {
    live == other
}

/// The values that are changed and given back together.
pub struct Set {
    /// For messages: "Windows capture keys", "Start at sign-in".
    pub name: &'static str,
    pub targets: Vec<Target>,
    /// The reader of an earlier journal format, if the set had one.
    pub legacy: Option<Legacy>,
}

/// A value that is neither what mdcap wrote nor the original.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub key: String,
    pub value: String,
    pub live: Val,
    pub original: Val,
    pub written: Val,
}

impl Conflict {
    /// One line for a person.
    pub fn text(&self) -> String {
        format!(
            "{} is {} (mdcap set {}, before that it was {})",
            self.value,
            self.live.show(),
            self.written.show(),
            self.original.show()
        )
    }
}

/// What the journal and the live registry say together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// No journal: mdcap owns nothing here.
    Off,
    /// Every value holds what mdcap wrote.
    On,
    /// Steps are journalled that have not been carried out (seen when only looking).
    Unfinished,
    /// Values were changed outside mdcap. Nothing is written until the user decides.
    Conflict(Vec<Conflict>),
    /// The journal cannot be read. Nothing is written; the text says what to do by hand.
    Damaged(String),
}

impl State {
    /// For the Settings page and the log.
    pub fn text(&self, name: &str) -> String {
        match self {
            State::Off => format!("{name}: off (Windows has its own values)"),
            State::On => format!("{name}: on, verified in the registry"),
            State::Unfinished => format!("{name}: a change is not finished yet"),
            State::Conflict(conflicts) => format!(
                "{name}: changed outside mdcap, nothing was written: {}",
                conflicts
                    .iter()
                    .map(Conflict::text)
                    .collect::<Vec<_>>()
                    .join("; ")
            ),
            State::Damaged(why) => format!("{name}: {why}"),
        }
    }
}

/// What is wanted of a set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Want {
    On,
    Off,
}

/// The result of [`reconcile`]: where the set stands and the values written on the way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub state: State,
    /// One line per registry value written, for the log and the Explorer-restart notice.
    pub changed: Vec<String>,
}

const HEAD: &str = "mdcap-owned-registry 1";

fn field_ok(text: &str) -> bool {
    !text.contains(['\t', '\r', '\n'])
}

/// The journal's text. Refused when a value cannot be written on one line.
pub fn encode(entries: &[Entry]) -> Result<String, String> {
    let mut text = format!("{HEAD}\n");
    for entry in entries {
        let fields = [
            entry.step.word().to_owned(),
            entry.key.clone(),
            entry.value.clone(),
            entry.original.to_field(),
            entry.written.to_field(),
        ];
        if !fields.iter().all(|field| field_ok(field)) {
            return Err(format!(
                "{} holds a value that cannot be journalled",
                entry.value
            ));
        }
        text.push_str(&fields.join("\t"));
        text.push('\n');
    }
    Ok(text)
}

fn strict_val(field: &str) -> Option<Val> {
    (field == "absent" || field.starts_with("dword:") || field.starts_with("sz:"))
        .then(|| Val::from_field(field))
        .flatten()
        .filter(|val| val.to_field() == field)
}

/// Read a journal of this format: `None` when the text is something else, an error when it
/// has the header but is not a whole journal of exactly this set.
fn decode(text: &str, set: &Set) -> Option<Result<Vec<Entry>, String>> {
    let mut lines = text.lines();
    if lines.next() != Some(HEAD) {
        return None;
    }
    let damaged = || format!("the {} journal is damaged", set.name);
    let mut entries = Vec::new();
    for line in lines {
        let fields: Vec<&str> = line.split('\t').collect();
        let [step, key, value, original, written] = fields[..] else {
            return Some(Err(damaged()));
        };
        let (Some(step), Some(original), Some(written)) =
            (Step::parse(step), strict_val(original), strict_val(written))
        else {
            return Some(Err(damaged()));
        };
        entries.push(Entry {
            key: key.to_owned(),
            value: value.to_owned(),
            step,
            original,
            written,
        });
    }
    Some(in_target_order(entries, set).ok_or_else(damaged))
}

/// Exactly one entry for each target, in the set's order.
fn in_target_order(entries: Vec<Entry>, set: &Set) -> Option<Vec<Entry>> {
    if entries.len() != set.targets.len() {
        return None;
    }
    set.targets
        .iter()
        .map(|target| {
            let mut found = entries
                .iter()
                .filter(|entry| entry.key == target.key && entry.value == target.value);
            let entry = found.next()?.clone();
            found.next().is_none().then_some(entry)
        })
        .collect()
}

fn read_live(reg: &mut dyn Registry, set: &Set) -> Result<Vec<Val>, String> {
    set.targets
        .iter()
        .map(|target| {
            reg.read(&target.key, &target.value).map_err(|why| {
                format!(
                    "HKCU\\{}\\{} could not be read ({why})",
                    target.key, target.value
                )
            })
        })
        .collect()
}

enum Journal {
    None,
    Entries(Vec<Entry>),
    Damaged(String),
}

fn load(store: &mut dyn JournalStore, set: &Set, live: &[Val]) -> Result<Journal, String> {
    let Some(text) = store.load()? else {
        return Ok(Journal::None);
    };
    Ok(match decode(&text, set) {
        Some(Ok(entries)) => Journal::Entries(entries),
        Some(Err(why)) => Journal::Damaged(why),
        None => match set
            .legacy
            .and_then(|legacy| legacy(&text, live))
            .and_then(|entries| in_target_order(entries, set))
        {
            Some(entries) => Journal::Entries(entries),
            None => Journal::Damaged(format!("the {} journal is damaged", set.name)),
        },
    })
}

/// The journal's entries as they are now, for telling the user what giving back restores.
/// Empty when there is no journal or it cannot be read.
pub fn journal(
    reg: &mut dyn Registry,
    store: &mut dyn JournalStore,
    set: &Set,
) -> Result<Vec<Entry>, String> {
    let live = read_live(reg, set)?;
    Ok(match load(store, set, &live)? {
        Journal::Entries(entries) => entries,
        Journal::None | Journal::Damaged(_) => Vec::new(),
    })
}

/// What one entry needs, by the module's table.
#[derive(Debug, PartialEq, Eq)]
enum Need {
    Nothing,
    /// Only the journal changes.
    Mark(Step),
    /// Journal `via`, write the value, verify, journal `then`.
    Write {
        via: Step,
        then: Step,
    },
    /// Take the value again from what is there now.
    Replan,
    Conflict,
}

fn need(entry: &Entry, live: &Val, want: Want, same: fn(&Val, &Val) -> bool) -> Need {
    let original = same(live, &entry.original);
    let written = same(live, &entry.written);
    match (want, entry.step) {
        (Want::On, Step::Restored) => Need::Replan,
        (Want::On, Step::Applied) if written => Need::Nothing,
        (Want::On, Step::Applying | Step::Restoring) if written => Need::Mark(Step::Applied),
        (Want::On, Step::Applying) if original => Need::Write {
            via: Step::Applying,
            then: Step::Applied,
        },
        (Want::On, Step::Restoring) if original => Need::Replan,
        (Want::Off, Step::Restored) => Need::Nothing,
        (Want::Off, _) if original => Need::Mark(Step::Restored),
        (Want::Off, _) if written => Need::Write {
            via: Step::Restoring,
            then: Step::Restored,
        },
        _ => Need::Conflict,
    }
}

fn conflicts(set: &Set, entries: &[Entry], live: &[Val], want: Want) -> Vec<Conflict> {
    entries
        .iter()
        .zip(live)
        .zip(&set.targets)
        .filter(|((entry, live), target)| need(entry, live, want, target.same) == Need::Conflict)
        .map(|((entry, live), _)| Conflict {
            key: entry.key.clone(),
            value: entry.value.clone(),
            live: live.clone(),
            original: entry.original.clone(),
            written: entry.written.clone(),
        })
        .collect()
}

/// Look only: where the set stands for what is wanted. With nothing wanted (the setting is
/// not decided) the journal's own direction is taken. Nothing is written anywhere.
pub fn inspect(
    reg: &mut dyn Registry,
    store: &mut dyn JournalStore,
    set: &Set,
    want: Option<Want>,
) -> Result<State, String> {
    let live = read_live(reg, set)?;
    let entries = match load(store, set, &live)? {
        Journal::None => return Ok(State::Off),
        Journal::Damaged(why) => return Ok(State::Damaged(why)),
        Journal::Entries(entries) => entries,
    };
    let want = want.unwrap_or_else(|| {
        if entries
            .iter()
            .any(|entry| matches!(entry.step, Step::Restoring | Step::Restored))
        {
            Want::Off
        } else {
            Want::On
        }
    });
    let found = conflicts(set, &entries, &live, want);
    if !found.is_empty() {
        return Ok(State::Conflict(found));
    }
    let settled = entries
        .iter()
        .zip(&live)
        .zip(&set.targets)
        .all(|((entry, live), target)| need(entry, live, want, target.same) == Need::Nothing);
    Ok(match (settled, want) {
        (true, Want::On) => State::On,
        (true, Want::Off) => State::Off,
        _ => State::Unfinished,
    })
}

fn planned(target: &Target, live: &Val, plan: &Plan) -> Result<Entry, Conflict> {
    match plan(live) {
        Ok((original, written)) => Ok(Entry {
            key: target.key.clone(),
            value: target.value.clone(),
            step: Step::Applying,
            original,
            written,
        }),
        Err(_) => Err(Conflict {
            key: target.key.clone(),
            value: target.value.clone(),
            live: live.clone(),
            original: live.clone(),
            written: live.clone(),
        }),
    }
}

/// Bring the set to what is wanted, as far as the module's rules allow.
///
/// `decide` is an explicit command of the user: conflicts are settled as the module's
/// documentation says instead of stopping everything. An error is something that may pass
/// (the registry or the journal could not be read or written); the journal is such that the
/// same call can simply be made again.
pub fn reconcile(
    reg: &mut dyn Registry,
    store: &mut dyn JournalStore,
    set: &Set,
    want: Want,
    decide: bool,
) -> Result<Outcome, String> {
    let live = read_live(reg, set)?;
    let mut changed = Vec::new();
    let done = |state, changed| Ok(Outcome { state, changed });
    let mut entries = match load(store, set, &live)? {
        Journal::Damaged(why) => return done(State::Damaged(why), changed),
        Journal::Entries(entries) => entries,
        Journal::None => {
            let mut entries = Vec::new();
            let mut refused = Vec::new();
            for (target, live) in set.targets.iter().zip(&live) {
                let entry = match (want, &target.adopt) {
                    (Want::On, _) => planned(target, live, &target.plan),
                    (Want::Off, Some(adopt)) => match adopt(live) {
                        Ok((original, written)) => Ok(Entry {
                            key: target.key.clone(),
                            value: target.value.clone(),
                            step: Step::Applied,
                            original,
                            written,
                        }),
                        // Not a value an earlier mdcap wrote: nothing to give back.
                        Err(_) => continue,
                    },
                    (Want::Off, None) => continue,
                };
                match entry {
                    Ok(entry) => entries.push(entry),
                    Err(conflict) => refused.push(conflict),
                }
            }
            if !refused.is_empty() {
                return done(State::Conflict(refused), changed);
            }
            if entries.len() != set.targets.len() {
                return done(State::Off, changed);
            }
            // The intent, with the result it expects, is durable before any value changes.
            store.save(&encode(&entries)?)?;
            entries
        }
    };

    let found = conflicts(set, &entries, &live, want);
    if !found.is_empty() && !decide {
        return done(State::Conflict(found), changed);
    }
    let mut unresolved = Vec::new();
    for index in 0..entries.len() {
        let target = &set.targets[index];
        let mut live = live[index].clone();
        loop {
            match need(&entries[index], &live, want, target.same) {
                Need::Nothing => break,
                Need::Mark(step) => {
                    entries[index].step = step;
                    store.save(&encode(&entries)?)?;
                }
                Need::Write { via, then } => {
                    let data = if then == Step::Applied {
                        entries[index].written.clone()
                    } else {
                        entries[index].original.clone()
                    };
                    if entries[index].step != via {
                        entries[index].step = via;
                        store.save(&encode(&entries)?)?;
                    }
                    reg.write(&target.key, &target.value, &data)
                        .map_err(|why| format!("{}: {why}", target.value))?;
                    live = reg.read(&target.key, &target.value)?;
                    if live != data {
                        return Err(format!("{}: the value did not verify", target.value));
                    }
                    changed.push(format!("{} = {}", target.value, data.show()));
                    entries[index].step = then;
                    store.save(&encode(&entries)?)?;
                }
                // On an explicit command a conflicting value is given up when giving back
                // and taken again from what is there now when taking.
                Need::Conflict if want == Want::Off => {
                    entries[index].step = Step::Restored;
                    store.save(&encode(&entries)?)?;
                }
                Need::Replan | Need::Conflict => match planned(target, &live, &target.plan) {
                    Ok(entry) => {
                        entries[index] = entry;
                        store.save(&encode(&entries)?)?;
                    }
                    Err(conflict) => {
                        unresolved.push(conflict);
                        break;
                    }
                },
            }
        }
    }
    if !unresolved.is_empty() {
        return done(State::Conflict(unresolved), changed);
    }
    if entries.iter().all(|entry| entry.step == Step::Restored) {
        store.remove()?;
        return done(State::Off, changed);
    }
    done(State::On, changed)
}

#[cfg(test)]
#[path = "owned_tests.rs"]
mod tests;
