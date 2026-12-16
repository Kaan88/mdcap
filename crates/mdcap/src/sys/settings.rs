//! The resident's view of the settings file, and the Windows settings that follow it.
//!
//! Two things in Windows follow the settings file: the capture keys' two registry values and
//! the `Run` entry. The file holds the user's decision for each ([`Loaded::takeover`],
//! [`Loaded::start_with_windows`]); [`crate::owned`]'s journals hold what mdcap wrote. Every
//! function here reads the decision from the file at the moment it acts, takes the profile
//! mutex with a bounded wait, and lets [`crate::owned`] decide what may be written:
//!
//! - a decision that is not there changes nothing (the set is only looked at);
//! - an explicit command saves the decision first and changes the registry second, so a kill
//!   between the two is finished, not contradicted, by the next start;
//! - the capture keys are registered as hotkeys only while the set is verified as taken
//!   ([`SetReport::holds_keys`]).
//!
//! The resident's message thread calls none of this. It owns a [`Worker`], sends it jobs and
//! receives reports; the worker waits on the locks, keeps failed work and tries it again.

use std::{
    io,
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

use mdcap_settings::{Loaded, Reload, Store, Watcher};
use windows::Win32::{
    Foundation::{HANDLE, WAIT_OBJECT_0},
    System::Threading::{CreateEventW, SetEvent, WaitForSingleObject},
};

use super::{
    Owned, backup_path,
    registry::{self, FileJournal, Hkcu},
};
use crate::{
    owned::{self, Entry, State, Want},
    startup, takeover,
};

#[derive(Default)]
pub(super) struct Subscription {
    store: Option<Store>,
    watcher: Option<Watcher>,
    reload: Option<Reload>,
    due: Option<u64>,
}

impl Subscription {
    pub(super) fn start(store: io::Result<Store>, mut log: impl FnMut(&str)) -> Self {
        let store = match store {
            Ok(store) => store,
            Err(error) => {
                log(&format!("settings: {error}"));
                return Self::default();
            }
        };
        let (watcher, reload) = match store.subscribe() {
            Ok((watcher, reload)) => (Some(watcher), Some(reload)),
            Err(error) => {
                log(&format!("settings subscription: {error}"));
                (None, super::reload_settings_for_resident(&store).ok())
            }
        };
        Self {
            store: Some(store),
            watcher,
            reload,
            due: None,
        }
    }

    pub(super) fn handles(&self) -> impl Iterator<Item = HANDLE> {
        self.watcher
            .iter()
            .map(|w| HANDLE(w.raw_handle() as *mut _))
            .chain(self.reload.iter().map(|r| HANDLE(r.raw_handle() as *mut _)))
    }

    pub(super) fn deadline(&self) -> Option<u64> {
        self.due.filter(|_| self.reload.is_none())
    }

    pub(super) fn poll(&mut self, mut log: impl FnMut(&str)) -> Option<io::Result<Loaded>> {
        if let Some(watcher) = &self.watcher {
            match watcher.wait(0).and_then(|signalled| {
                if signalled {
                    watcher.rearm()?;
                }
                Ok(signalled)
            }) {
                Ok(true) => self.due = Some(super::now_ms() + 120),
                Ok(false) => {}
                Err(error) => {
                    self.watcher = None;
                    self.due = Some(super::now_ms() + 120);
                    log(&format!("settings watcher: {error}"));
                }
            }
        }
        let loaded = if self.reload.as_ref().is_some_and(|reload| {
            // SAFETY: the reload owns this thread handle until after the wait.
            unsafe {
                WaitForSingleObject(HANDLE(reload.raw_handle() as *mut _), 0) == WAIT_OBJECT_0
            }
        }) {
            let result = self.reload.take().unwrap().finish();
            self.due.is_none().then_some(result)
        } else {
            None
        };
        if self.reload.is_none()
            && self.due.is_some_and(|due| due <= super::now_ms())
            && let Some(store) = &self.store
        {
            self.due = None;
            match super::reload_settings_for_resident(store) {
                Ok(reload) => self.reload = Some(reload),
                Err(error) => log(&format!("settings reload: {error}")),
            }
        }
        loaded
    }
}

/// The two things in Windows that follow a setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    /// The capture keys: `windows_key_takeover`.
    Takeover,
    /// The `Run` entry: `start_with_windows`.
    Startup,
}

impl Which {
    fn field(self) -> &'static str {
        match self {
            Which::Takeover => "windows_key_takeover",
            Which::Startup => "start_with_windows",
        }
    }

    /// For messages.
    pub fn name(self) -> &'static str {
        match self {
            Which::Takeover => "Windows capture keys",
            Which::Startup => "Start at sign-in",
        }
    }
}

/// Where one set stands: the decision in the settings file and what the journal and the
/// live registry say together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetReport {
    /// The user's decision; `None` when the file does not hold one, and then nothing was
    /// changed.
    pub decision: Option<bool>,
    /// Why there is no decision.
    pub undecided: Option<String>,
    /// The verified state, or what stood in the way of reading or finishing it (kept and
    /// tried again by the resident's worker).
    pub state: Result<State, String>,
    /// The values written by this call.
    pub changed: Vec<String>,
    /// The journal's entries after the call.
    pub journal: Vec<Entry>,
}

impl SetReport {
    /// Whether mdcap may hold the Windows capture keys as hotkeys: the takeover is verified
    /// in the registry and the user has not decided against it. A decision that is missing
    /// keeps a verified takeover as it is (the last good state) and changes nothing.
    pub fn holds_keys(&self) -> bool {
        self.decision != Some(false) && self.state == Ok(State::On)
    }

    /// One line for the Settings page and the log.
    pub fn text(&self, which: Which) -> String {
        let state = match &self.state {
            Ok(state) => state.text(which.name()),
            Err(why) => format!("{}: not verified yet ({why}); trying again", which.name()),
        };
        match &self.undecided {
            Some(why) => {
                format!("{state}. Not decided: {why}; nothing is changed until you choose")
            }
            None => state,
        }
    }
}

/// Both sets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub takeover: SetReport,
    pub startup: SetReport,
    /// The capture keys' values as the pass read them, for the tray's "Take the Windows
    /// screenshot keys…" box, so the message thread never reads the registry itself.
    pub takeover_live: Vec<Result<takeover::Val, takeover::Unreadable>>,
}

/// Something in the Windows settings that the user has to look at: mdcap writes nothing
/// there until they decide, or it could not finish.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attention {
    /// Values were changed outside mdcap.
    Conflict(Which),
    /// mdcap's record of what it wrote cannot be read.
    Damaged(Which),
    /// A change was started and is not finished.
    Unfinished(Which),
    /// The decision is off, but mdcap's values are still in place.
    StillHeld(Which),
}

impl Attention {
    /// The tray balloon. Clicking it opens Settings.
    pub fn text(self) -> String {
        match self {
            Attention::Conflict(Which::Takeover) => "The Windows capture keys were changed \
                 outside mdcap, so mdcap changed nothing. Click to open Settings and choose."
                .into(),
            Attention::Conflict(Which::Startup) => "Start at sign-in was changed outside \
                 mdcap, so mdcap changed nothing. Click to open Settings and choose."
                .into(),
            Attention::Damaged(which) => format!(
                "mdcap can't read its record of {}, so it changed nothing. Click to open \
                 Settings.",
                which.name()
            ),
            Attention::Unfinished(which) => format!(
                "A change to {} isn't finished. Click to open Settings.",
                which.name()
            ),
            Attention::StillHeld(Which::Takeover) => "Print Screen and Win+Shift+S are still \
                 mdcap's though the takeover is off in Settings. Click to open Settings."
                .into(),
            Attention::StillHeld(Which::Startup) => "mdcap still starts at sign-in though \
                 that's off in Settings. Click to open Settings."
                .into(),
        }
    }
}

impl SetReport {
    fn attention(&self, which: Which) -> Option<Attention> {
        match &self.state {
            Ok(State::Conflict(_)) => Some(Attention::Conflict(which)),
            Ok(State::Damaged(_)) => Some(Attention::Damaged(which)),
            Ok(State::Unfinished) => Some(Attention::Unfinished(which)),
            Ok(State::On) if self.decision == Some(false) => Some(Attention::StillHeld(which)),
            // Not verified yet: the worker tries again, and a pass that never comes back is
            // reported by the resident (`Worker::stuck`).
            Ok(State::On | State::Off) | Err(_) => None,
        }
    }
}

impl Profile {
    /// What the user has to look at, the capture keys first.
    pub fn attention(&self) -> Option<Attention> {
        self.takeover
            .attention(Which::Takeover)
            .or_else(|| self.startup.attention(Which::Startup))
    }

    /// Whether a later attempt may get further.
    fn unfinished(&self) -> bool {
        [&self.takeover, &self.startup]
            .into_iter()
            .any(|set| matches!(set.state, Err(_) | Ok(State::Unfinished)))
    }
}

fn executable() -> Result<PathBuf, String> {
    std::env::current_exe()
        .map(|path| path.with_file_name("mdcap.exe"))
        .map_err(|error| error.to_string())
}

fn load() -> Result<Loaded, String> {
    Store::per_user()
        .and_then(|store| store.load())
        .map_err(|error| format!("the settings could not be read: {error}"))
}

/// Carry out one set under the profile mutex the caller holds. `want` of `None` only looks.
fn run(
    which: Which,
    want: Option<Want>,
    decide: bool,
) -> (Result<State, String>, Vec<String>, Vec<Entry>) {
    let backup = backup_path();
    let (set, mut store) = match which {
        Which::Takeover => (takeover::set(), FileJournal::takeover(&backup)),
        Which::Startup => match executable().and_then(|exe| startup::set(&exe)) {
            Ok(set) => (set, FileJournal::startup(&backup)),
            Err(why) => return (Err(why), Vec::new(), Vec::new()),
        },
    };
    let mut reg = Hkcu;
    let (state, changed) = match want {
        Some(want) => match owned::reconcile(&mut reg, &mut store, &set, want, decide) {
            Ok(outcome) => (Ok(outcome.state), outcome.changed),
            Err(why) => (Err(why), Vec::new()),
        },
        None => (owned::inspect(&mut reg, &mut store, &set, None), Vec::new()),
    };
    let journal = owned::journal(&mut reg, &mut store, &set).unwrap_or_default();
    (state, changed, journal)
}

fn decision(which: Which, loaded: &Loaded) -> (Option<bool>, Option<String>) {
    let decision = match which {
        Which::Takeover => loaded.takeover(),
        Which::Startup => loaded.start_with_windows(),
    };
    (decision, loaded.undecided_reason(which.field()))
}

fn follow(which: Which, loaded: &Loaded, decide: bool, look_only: bool) -> SetReport {
    let (decision, undecided) = decision(which, loaded);
    let want = decision.map(|on| if on { Want::On } else { Want::Off });
    let (state, changed, journal) = if look_only {
        let backup = backup_path();
        let looked = match which {
            Which::Takeover => Ok((takeover::set(), FileJournal::takeover(&backup))),
            Which::Startup => executable()
                .and_then(|exe| startup::set(&exe))
                .map(|set| (set, FileJournal::startup(&backup))),
        };
        match looked {
            Ok((set, mut store)) => (
                owned::inspect(&mut Hkcu, &mut store, &set, want),
                Vec::new(),
                owned::journal(&mut Hkcu, &mut store, &set).unwrap_or_default(),
            ),
            Err(why) => (Err(why), Vec::new(), Vec::new()),
        }
    } else {
        run(which, want, decide)
    };
    SetReport {
        decision,
        undecided,
        state,
        changed,
        journal,
    }
}

/// Bring both sets to the decisions in the settings file, as far as nothing is in doubt.
/// This is the automatic path: a conflict or a missing decision writes nothing.
pub fn reconcile_profile() -> Result<Profile, String> {
    registry::with_profile_lock(|| {
        let loaded = load()?;
        Ok(Profile {
            takeover: follow(Which::Takeover, &loaded, false, false),
            startup: follow(Which::Startup, &loaded, false, false),
            takeover_live: registry::current(),
        })
    })
}

/// Look at both sets and write nothing, for the Settings page.
pub fn inspect_profile() -> Result<Profile, String> {
    registry::with_profile_lock(|| {
        let loaded = load()?;
        Ok(Profile {
            takeover: follow(Which::Takeover, &loaded, false, true),
            startup: follow(Which::Startup, &loaded, false, true),
            takeover_live: registry::current(),
        })
    })
}

/// Bring one set to the decision the settings file holds now. `decide` is the user's
/// explicit answer to a conflict Settings showed.
pub fn apply(which: Which, decide: bool) -> Result<SetReport, String> {
    registry::with_profile_lock(|| Ok(follow(which, &load()?, decide, false)))
}

/// An explicit command of the user (the tray's items, `--takeover`, `--restore`, the
/// installer's start-at-sign-in answer): the decision is saved first, then carried out.
///
/// When the decision cannot be saved nothing is changed, with one exception: giving back
/// goes ahead unless the file still says "on", because it only undoes mdcap's own writes
/// and a file that does not say "on" will not take them again.
pub fn decide(which: Which, enabled: bool) -> Result<SetReport, String> {
    let store = Store::per_user().map_err(|error| error.to_string())?;
    let saved = store.update_resetting(&[which.field()], |settings| match which {
        Which::Takeover => settings.windows_key_takeover = enabled,
        Which::Startup => settings.start_with_windows = enabled,
    });
    if let Err(error) = saved {
        let still_on = load().map_or(true, |loaded| decision(which, &loaded).0 == Some(true));
        if enabled || still_on {
            return Err(format!(
                "The choice could not be saved, so nothing was changed: {error}"
            ));
        }
    }
    explicit(which, enabled)
}

/// Carry out an explicit command without a settings file to follow: a named instance's
/// `--takeover` and `--restore`.
pub fn explicit(which: Which, enabled: bool) -> Result<SetReport, String> {
    registry::with_profile_lock(|| {
        let want = if enabled { Want::On } else { Want::Off };
        let (state, changed, journal) = run(which, Some(want), true);
        Ok(SetReport {
            decision: Some(enabled),
            undecided: None,
            state,
            changed,
            journal,
        })
    })
}

/// Uninstalling: give back everything that is still mdcap's, whatever the settings say.
/// Values changed since are left as they are. Refused only when a journal cannot be read
/// or a value cannot be written.
pub(super) fn uninstall_windows_settings() -> Result<Vec<String>, String> {
    registry::with_profile_lock(|| {
        let mut lines = Vec::new();
        for which in [Which::Takeover, Which::Startup] {
            let (state, changed, _) = run(which, Some(Want::Off), true);
            match state? {
                State::Off => lines.extend(changed),
                State::Damaged(why) if which == Which::Takeover => {
                    return Err(format!(
                        "{why}; to undo by hand:\n{}",
                        takeover::manual_undo()
                    ));
                }
                other => return Err(other.text(which.name())),
            }
        }
        // The keys were given back on the user's word. An existing settings file is told so,
        // so that installing again does not take them without being asked. Best effort: the
        // registry is already as it should be.
        if let Ok(store) = Store::per_user()
            && store.load().is_ok_and(|loaded| loaded.present())
        {
            let _ = store.update_resetting(&[Which::Takeover.field()], |settings| {
                settings.windows_key_takeover = false;
            });
        }
        Ok(lines)
    })
}

/// A result line set for the console: what was written, or why not.
pub(super) fn console_lines(which: Which, report: SetReport) -> Result<Vec<String>, String> {
    match report.state? {
        State::On | State::Off => Ok(report.changed),
        State::Damaged(why) if which == Which::Takeover => Err(format!(
            "{why}; to undo by hand:\n{}",
            takeover::manual_undo()
        )),
        other => Err(other.text(which.name())),
    }
}

pub(super) fn windows_capture_key(key: mdcap_model::keytable::Key) -> bool {
    use mdcap_model::keytable::KeyCode;
    if key.ctrl || key.alt {
        return false;
    }
    (!key.win && !key.shift && key.code == KeyCode::PrintScreen)
        || (key.win && key.shift && matches!(key.code, KeyCode::S | KeyCode::R))
}

/// What the worker tells the message thread.
pub(super) enum Done {
    /// Where both sets stand after an automatic pass, or why the pass could not run.
    Profile(Result<Profile, String>),
    /// The answer to a [`Worker::decide`].
    Decided {
        which: Which,
        enabled: bool,
        result: Result<SetReport, String>,
        /// The outcome of restarting Explorer, when the user asked for it.
        explorer: Option<Result<(), String>>,
    },
    /// A line for the log.
    Note(String),
}

enum Job {
    Reconcile,
    Decide {
        which: Which,
        enabled: bool,
        restart_explorer: bool,
    },
}

/// What the worker runs: the registry and the settings file for the resident, something
/// that can be made to hang or fail in tests.
pub(super) struct Backend {
    /// Once, first: give a new installation its default choices; a line for the log.
    pub first_run: Box<dyn FnOnce() -> Option<String> + Send>,
    /// An automatic pass ([`reconcile_profile`]).
    pub reconcile: Box<dyn FnMut() -> Result<Profile, String> + Send>,
    /// An explicit decision ([`decide`]) and, when asked, restarting Explorer after it.
    #[allow(clippy::type_complexity)]
    pub decide: Box<
        dyn FnMut(Which, bool, bool) -> (Result<SetReport, String>, Option<Result<(), String>>)
            + Send,
    >,
}

impl Backend {
    /// The real thing. `prior_state` is what the caller found of earlier use.
    fn windows(prior_state: bool) -> Self {
        Self {
            first_run: Box::new(move || {
                match Store::per_user()
                    // The installer writes the first settings itself (`--configure-startup`)
                    // with the user's answer about starting at sign-in, so a first start that
                    // finds none is the portable build: it does not add itself to sign-in.
                    .and_then(|store| store.initialize_fresh_install(prior_state, Some(false)))
                {
                    Ok(true) => {
                        Some("settings: new installation, the default choices were written".into())
                    }
                    Ok(false) => None,
                    Err(error) => Some(format!("settings: first-run check: {error}")),
                }
            }),
            reconcile: Box::new(reconcile_profile),
            decide: Box::new(|which, enabled, restart_explorer| {
                let result = decide(which, enabled);
                let explorer = (restart_explorer
                    && matches!(&result, Ok(report) if report.state.is_ok()))
                .then(registry::restart_explorer);
                (result, explorer)
            }),
        }
    }
}

/// How long the worker may be in one call before the resident says Windows is not
/// answering.
pub const STUCK: Duration = Duration::from_secs(10);

/// The thread that does everything in this module for the resident.
///
/// The message thread sends jobs and reads reports; it never waits for the worker. A pass
/// that could not finish (another process holds the mutex, a value could not be read, a
/// step was interrupted) is kept and tried again with a growing pause, up to half a minute.
/// A call that does not come back at all (a registry read that hangs) is seen by
/// [`Worker::busy_for`]: jobs sent meanwhile stay queued and run once it returns.
pub(super) struct Worker {
    jobs: mpsc::Sender<Job>,
    done: mpsc::Receiver<Done>,
    ready: Owned,
    /// When the call under way started; `None` between calls.
    busy: Arc<Mutex<Option<Instant>>>,
}

const FIRST_RETRY: Duration = Duration::from_secs(1);
const LAST_RETRY: Duration = Duration::from_secs(30);

impl Worker {
    /// Start the worker. Its first act gives a profile mdcap has never used the choices of a
    /// new installation (`prior_state` is what the caller found of earlier use); then it
    /// makes a first pass.
    pub(super) fn start(prior_state: bool) -> io::Result<Self> {
        Self::with(Backend::windows(prior_state))
    }

    pub(super) fn with(backend: Backend) -> io::Result<Self> {
        let Backend {
            first_run,
            mut reconcile,
            decide: mut decide_with,
        } = backend;
        let (jobs, received) = mpsc::channel();
        let (send, done) = mpsc::channel();
        // SAFETY: an unnamed auto-reset event, owned here and by the worker's copy below.
        let ready =
            Owned(unsafe { CreateEventW(None, false, false, None) }.map_err(io::Error::other)?);
        let signal = ready.raw().0 as isize;
        let busy = Arc::new(Mutex::new(None));
        let clock = Arc::clone(&busy);
        std::thread::Builder::new()
            .name("windows-settings".into())
            .spawn(move || {
                let set_busy = |on: bool| {
                    *clock
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) = on.then(Instant::now);
                };
                let tell = |done: Done| {
                    let sent = send.send(done).is_ok();
                    // SAFETY: the event outlives the worker: the resident keeps it until the
                    // process ends.
                    unsafe {
                        let _ = SetEvent(HANDLE(signal as *mut _));
                    }
                    sent
                };
                set_busy(true);
                let note = first_run();
                set_busy(false);
                if let Some(note) = note {
                    tell(Done::Note(note));
                }
                let mut due = Some(Instant::now());
                let mut pause = FIRST_RETRY;
                loop {
                    let job = match due {
                        Some(at) => match received
                            .recv_timeout(at.saturating_duration_since(Instant::now()))
                        {
                            Ok(job) => Some(job),
                            Err(mpsc::RecvTimeoutError::Timeout) => None,
                            Err(mpsc::RecvTimeoutError::Disconnected) => return,
                        },
                        None => match received.recv() {
                            Ok(job) => Some(job),
                            Err(_) => return,
                        },
                    };
                    match job {
                        Some(Job::Decide {
                            which,
                            enabled,
                            restart_explorer,
                        }) => {
                            set_busy(true);
                            let (result, explorer) = decide_with(which, enabled, restart_explorer);
                            // Not busy before the report: the message thread reads both
                            // together.
                            set_busy(false);
                            if !tell(Done::Decided {
                                which,
                                enabled,
                                result,
                                explorer,
                            }) {
                                return;
                            }
                            due = Some(Instant::now());
                            pause = FIRST_RETRY;
                            continue;
                        }
                        Some(Job::Reconcile) => {
                            due = Some(Instant::now());
                            pause = FIRST_RETRY;
                            continue;
                        }
                        None => {}
                    }
                    set_busy(true);
                    let result = reconcile();
                    set_busy(false);
                    let again = result.as_ref().map_or(true, Profile::unfinished);
                    if !tell(Done::Profile(result)) {
                        return;
                    }
                    due = again.then(|| Instant::now() + pause);
                    pause = if again {
                        (pause * 2).min(LAST_RETRY)
                    } else {
                        FIRST_RETRY
                    };
                }
            })?;
        Ok(Self {
            jobs,
            done,
            ready,
            busy,
        })
    }

    /// Signalled when a report is waiting; for the resident's wait set.
    pub(super) fn handle(&self) -> HANDLE {
        self.ready.raw()
    }

    /// The settings file changed: make a pass.
    pub(super) fn request(&self) {
        let _ = self.jobs.send(Job::Reconcile);
    }

    /// The user chose "take" or "give back" in the tray menu.
    pub(super) fn decide(&self, which: Which, enabled: bool, restart_explorer: bool) -> bool {
        self.jobs
            .send(Job::Decide {
                which,
                enabled,
                restart_explorer,
            })
            .is_ok()
    }

    /// The reports that have arrived, without waiting.
    pub(super) fn poll(&self) -> Vec<Done> {
        self.done.try_iter().collect()
    }

    /// How long the call under way has taken; `None` when the worker is not in one.
    pub(super) fn busy_for(&self) -> Option<Duration> {
        self.busy
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .map(|since| since.elapsed())
    }

    /// Whether one call has been under way for [`STUCK`] or longer.
    pub(super) fn stuck(&self) -> bool {
        self.busy_for().is_some_and(|busy| busy >= STUCK)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::owned::Conflict;
    use crate::takeover::Val;

    fn report(decision: Option<bool>, state: Result<State, String>) -> SetReport {
        SetReport {
            decision,
            undecided: decision
                .is_none()
                .then(|| "not in the settings file".into()),
            state,
            changed: Vec::new(),
            journal: Vec::new(),
        }
    }

    /// Astra H4: the capture keys follow the verified state, never a setting alone.
    #[test]
    fn the_capture_keys_are_held_only_while_the_takeover_is_verified() {
        let conflict = State::Conflict(vec![Conflict {
            key: "k".into(),
            value: "v".into(),
            live: Val::Dword(1),
            original: Val::Dword(1),
            written: Val::Dword(0),
        }]);
        for (decision, state, holds) in [
            (Some(true), Ok(State::On), true),
            // Not decided, but verified as taken: the last good state is kept as it is.
            (None, Ok(State::On), true),
            (Some(false), Ok(State::On), false),
            // A setting that says "on" is not enough without the registry.
            (Some(true), Ok(State::Off), false),
            (Some(true), Ok(State::Unfinished), false),
            (Some(true), Ok(conflict), false),
            (Some(true), Ok(State::Damaged("journal".into())), false),
            (Some(true), Err("busy".into()), false),
            (None, Ok(State::Off), false),
            (None, Ok(State::Unfinished), false),
        ] {
            let report = report(decision, state);
            assert_eq!(report.holds_keys(), holds, "{report:?}");
        }
    }

    #[test]
    fn a_pass_with_an_unverified_or_unfinished_set_is_tried_again() {
        let settled = Profile {
            takeover: report(Some(true), Ok(State::On)),
            startup: report(None, Ok(State::Off)),
            takeover_live: Vec::new(),
        };
        assert!(!settled.unfinished());
        for state in [Err("busy".into()), Ok(State::Unfinished)] {
            let profile = Profile {
                startup: report(Some(true), state),
                ..settled.clone()
            };
            assert!(profile.unfinished());
        }
        // A conflict waits for the user, not for a retry.
        let waiting = Profile {
            takeover: report(Some(true), Ok(State::Conflict(Vec::new()))),
            ..settled
        };
        assert!(!waiting.unfinished());
    }

    /// Medium 3: a state the user has to settle raises a notice; a verified one does not.
    #[test]
    fn a_state_only_the_user_can_settle_asks_for_attention() {
        let quiet = Profile {
            takeover: report(Some(true), Ok(State::On)),
            startup: report(Some(false), Ok(State::Off)),
            takeover_live: Vec::new(),
        };
        assert_eq!(quiet.attention(), None);
        // Still being verified: the worker tries again, and a hang has its own notice.
        let retrying = Profile {
            takeover: report(Some(true), Err("busy".into())),
            ..quiet.clone()
        };
        assert_eq!(retrying.attention(), None);
        for (takeover, startup, wanted) in [
            (
                report(Some(true), Ok(State::Conflict(Vec::new()))),
                quiet.startup.clone(),
                Attention::Conflict(Which::Takeover),
            ),
            (
                report(None, Ok(State::Damaged("journal".into()))),
                quiet.startup.clone(),
                Attention::Damaged(Which::Takeover),
            ),
            (
                report(None, Ok(State::Unfinished)),
                quiet.startup.clone(),
                Attention::Unfinished(Which::Takeover),
            ),
            // Off in Settings while the journalled values (Print Screen 0) stay.
            (
                report(Some(false), Ok(State::On)),
                quiet.startup.clone(),
                Attention::StillHeld(Which::Takeover),
            ),
            (
                quiet.takeover.clone(),
                report(Some(true), Ok(State::Conflict(Vec::new()))),
                Attention::Conflict(Which::Startup),
            ),
            (
                quiet.takeover.clone(),
                report(Some(false), Ok(State::On)),
                Attention::StillHeld(Which::Startup),
            ),
        ] {
            let profile = Profile {
                takeover,
                startup,
                takeover_live: Vec::new(),
            };
            assert_eq!(profile.attention(), Some(wanted), "{profile:?}");
            let text = wanted.text();
            assert!(text.contains("Click to open Settings"), "{text}");
            // A balloon takes 255 UTF-16 units at most.
            assert!(text.encode_utf16().count() <= 255, "{text}");
        }
    }

    fn settled() -> Profile {
        Profile {
            takeover: report(Some(true), Ok(State::On)),
            startup: report(None, Ok(State::Off)),
            takeover_live: Vec::new(),
        }
    }

    fn next(worker: &Worker, within: Duration) -> Option<Done> {
        let until = Instant::now() + within;
        loop {
            if let Ok(done) = worker.done.try_recv() {
                return Some(done);
            }
            if Instant::now() >= until {
                return None;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// z.ai medium 1: a registry call that does not come back shows as busy, a decision sent
    /// meanwhile stays queued, and it runs once the call returns.
    #[test]
    fn a_hung_call_is_seen_and_a_decision_waits_for_it() {
        let (release, hold) = mpsc::channel::<()>();
        let (decided, decisions) = mpsc::channel();
        let mut first = true;
        let worker = Worker::with(Backend {
            first_run: Box::new(|| None),
            reconcile: Box::new(move || {
                if std::mem::take(&mut first) {
                    let _ = hold.recv();
                }
                Ok(settled())
            }),
            decide: Box::new(move |which, enabled, restart| {
                decided.send((which, enabled, restart)).unwrap();
                (Ok(report(Some(enabled), Ok(State::On))), None)
            }),
        })
        .unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while worker
            .busy_for()
            .is_none_or(|busy| busy < Duration::from_millis(50))
        {
            assert!(Instant::now() < until, "the worker never started its pass");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!worker.stuck(), "not stuck before {STUCK:?}");
        assert!(worker.decide(Which::Takeover, true, false));
        // Queued, not run, while the pass hangs.
        assert!(next(&worker, Duration::from_millis(200)).is_none());
        assert!(decisions.try_recv().is_err());
        assert!(worker.busy_for().is_some());
        release.send(()).unwrap();
        assert!(matches!(
            next(&worker, Duration::from_secs(5)),
            Some(Done::Profile(Ok(_)))
        ));
        assert!(matches!(
            next(&worker, Duration::from_secs(5)),
            Some(Done::Decided {
                which: Which::Takeover,
                enabled: true,
                result: Ok(_),
                explorer: None,
            })
        ));
        assert_eq!(
            decisions.recv_timeout(Duration::from_secs(1)).unwrap(),
            (Which::Takeover, true, false)
        );
        // A decision is followed by a fresh pass.
        assert!(matches!(
            next(&worker, Duration::from_secs(5)),
            Some(Done::Profile(Ok(_)))
        ));
        assert!(worker.busy_for().is_none());
    }

    /// A pass that failed is tried again after a pause; one that settled is not.
    #[test]
    fn a_failed_pass_is_tried_again_after_a_pause() {
        let (calls, called) = mpsc::channel();
        let mut count = 0;
        let worker = Worker::with(Backend {
            first_run: Box::new(|| Some("first".into())),
            reconcile: Box::new(move || {
                count += 1;
                calls.send(Instant::now()).unwrap();
                if count == 1 {
                    Err("the registry could not be read".into())
                } else {
                    Ok(settled())
                }
            }),
            decide: Box::new(|_, _, _| (Err("not used".into()), None)),
        })
        .unwrap();
        assert!(matches!(
            next(&worker, Duration::from_secs(5)),
            Some(Done::Note(line)) if line == "first"
        ));
        assert!(matches!(
            next(&worker, Duration::from_secs(5)),
            Some(Done::Profile(Err(_)))
        ));
        assert!(matches!(
            next(&worker, Duration::from_secs(5)),
            Some(Done::Profile(Ok(_)))
        ));
        let first = called.recv().unwrap();
        let second = called.recv().unwrap();
        assert!(second - first >= FIRST_RETRY, "{:?}", second - first);
        // Settled: no further pass until asked.
        assert!(next(&worker, FIRST_RETRY * 2).is_none());
        worker.request();
        assert!(matches!(
            next(&worker, Duration::from_secs(5)),
            Some(Done::Profile(Ok(_)))
        ));
    }

    #[test]
    fn only_the_three_windows_keys_are_gated() {
        use mdcap_model::keytable::Key;
        for (text, gated) in [
            ("PrtSc", true),
            ("Win+Shift+S", true),
            ("Win+Shift+R", true),
            ("Ctrl+Shift+PrtSc", false),
            ("Win+S", false),
            ("Ctrl+Alt+F10", false),
        ] {
            assert_eq!(
                windows_capture_key(Key::parse(text).unwrap()),
                gated,
                "{text}"
            );
        }
    }
}
