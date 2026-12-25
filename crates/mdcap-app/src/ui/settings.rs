//! Settings in the main window, backed by the lossless per-user store.
//!
//! How the page stays right:
//!
//! - **One source of snapshots.** Only the watch thread reads the settings file for the
//!   page, one read after another, and the page shows what it delivers. An edit's reply
//!   carries no snapshot, only whether it was saved, so a reply that arrives late can never
//!   put an older file on screen.
//! - **Edits are drafts against a baseline.** Every edit carries the reading it was drafted
//!   from ([`mdcap_settings::Baseline`]); the store saves it only while the fields it touches
//!   still hold that reading and the file it was made against still exists. A refusal keeps
//!   the draft and says why.
//! - **The three settings that act outside the library** (the folder copy, the Windows
//!   capture keys, start at sign-in) show whether the file decides them. One that is not
//!   decided does nothing, says so, and offers "Keep off" beside the control that turns it
//!   on. What Windows actually holds is shown from the registry journal, with the user's
//!   choices when it was changed outside mdcap.
//! - **Cleaning the library** deletes captures for good, so only the answer to a question turns
//!   it on ([`super::cleanup`]). A limit chosen on the page is asked about, and a yes saves the
//!   decision and exactly the limits the question named, together; a limit is never saved alone
//!   in the hope that something is cleaned by it. While cleaning is off or was never decided
//!   the page shows "Never" and "No limit", whatever limits the file still holds.
//! - **Nothing here waits on the window's thread**: reads, saves, registry work and cleanup
//!   run on workers and come back as messages.
//!
//! This file has the state, what an edit saves and the workers. `settings/rows.rs` says what
//! stands on each page, `settings/keys.rs` is the key table, and `settings/page.rs` lays the
//! view out, draws it and gives it its events.

#[path = "settings/keys.rs"]
mod keys;
#[path = "settings/page.rs"]
mod page;
#[path = "settings/rows.rs"]
mod rows;

use mdcap_model::ids::CaptureId;
use std::{
    io,
    path::{Path, PathBuf},
};

use mdcap_library::retention;
use mdcap_model::{
    keytable::{After, Key, KeyTable, Mode, Problem, Row as KeyRow},
    presets,
    recording::{Codec, FrameRate},
    retention::Limits,
    settings::{
        Backdrop, FolderCopy, FolderCopyMode, Preset, RecordingSound, ScreenshotAfter, Settings,
        Theme,
    },
};
use mdcap_settings::{Baseline, Cleanup as Decision, Loaded, Store};
use mdshared_ui::{
    host::{Cx, Proxy},
    keys::KeyName,
    menu::ChipTone,
    settings::{Form, Outcome, Row, Value},
};

use mdcap::{
    owned::State,
    sys::{Profile, SetReport, Which},
};

use super::{
    Msg,
    updates::{self, Updates},
};
pub(super) use page::content;
use rows::{About, Page, PageId};
#[cfg(test)]
pub(super) use rows::{Item, updates_page};

const TAKEOVER: u32 = 1;
const RESTORE: u32 = 2;
const ADD_KEY: u32 = 3;
const AFTER: u32 = 4;
const COPY: u32 = 5;
const SCREENSHOTS: u32 = 6;
const RECORDINGS: u32 = 7;
const TEMPLATE: u32 = 8;
const RATE: u32 = 9;
const SOUND: u32 = 10;
const POINTER: u32 = 11;
const COUNTDOWN: u32 = 12;
const SILENT: u32 = 13;
const THEME: u32 = 14;
const BACKDROP: u32 = 15;
const STARTUP: u32 = 16;
const OPEN_FILE: u32 = 17;
const RETRY_KEYS: u32 = 20;
const RETRY_STARTUP: u32 = 21;
/// "Keep off" for a safety setting the file does not decide.
const KEEP_COPY_OFF: u32 = 30;
const KEEP_KEYS_OFF: u32 = 31;
const KEEP_STARTUP_OFF: u32 = 32;
/// The user's answers to a registry value changed outside mdcap.
const KEYS_KEEP_WINDOWS: u32 = 33;
const KEYS_TAKE_AGAIN: u32 = 34;
const STARTUP_KEEP_WINDOWS: u32 = 35;
const STARTUP_ON_AGAIN: u32 = 36;
/// Cleaning is on in a way the lists of limits do not show, and this ends it.
const CLEANUP_OFF: u32 = 37;
const PRESETS: u32 = 104;
const CODEC: u32 = 105;
const KEEP_HDR: u32 = 107;
const RETENTION_AGE: u32 = 109;
const RETENTION_SIZE: u32 = 110;
const RETENTION_UNUSED: u32 = 111;
const EXCLUDE_PINS: u32 = 112;
const RESTORE_PINS: u32 = 113;
const CLEAN_NOW: u32 = 301;
const CLEANUP_STATUS: u32 = 303;
const CONFIRM_CLOCK: u32 = 304;
const CLEANUP_HELD: u32 = 305;
const STUCK_STATUS: u32 = 306;
const STUCK_COPY_NOW: u32 = 307;
const STUCK_CHOOSE: u32 = 308;
/// Lines that only say something: nothing is changed or pressed there.
const TAKEOVER_NOTE: u32 = 331;
const STUCK_ONE: u32 = 332;
/// A named instance's line in place of what Windows holds. A row's kind goes with its id, so
/// these are not the ids of the rows they stand for.
const TAKEOVER_NAMED: u32 = 336;
const STARTUP_NAMED: u32 = 337;
const TEMPLATE_NOTE: u32 = 339;
const OPEN_LIBRARY: u32 = 340;
const OPEN_NOTICES: u32 = 341;
/// Further values that were changed outside mdcap, one a line.
const TAKEOVER_ALSO: u32 = 350;
const STARTUP_ALSO: u32 = 360;
const KEY_FIRST: u32 = 1000;
const REMOVE_FIRST: u32 = 100_000;

const GB: u64 = 1_000_000_000;

/// What the page knows of the three settings that act outside the library: for each, why the
/// file does not decide it, or `None` when it does.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Undecided {
    copy: Option<String>,
    keys: Option<String>,
    startup: Option<String>,
}

/// The library's cleanup as the page shows it.
#[derive(Default)]
struct Cleanup {
    /// The user's decision, as the file states it. `None` until first read.
    decision: Option<Decision>,
    /// Why the file as it is now cannot take a decision. A limit it holds damaged is no reason:
    /// a yes is to the limits in the question and writes all of them.
    unreadable: Option<String>,
    /// The question that is being counted.
    asking: Option<Asking>,
    /// The cleaner's last status, or why it cannot be read. `None` until first read.
    status: Option<Result<Option<retention::Status>, String>>,
    /// The bytes under the library, when counted.
    bytes: Option<u64>,
    /// A question about cleaning, "Clean now" or the clock confirmation is running.
    busy: bool,
    /// What the last "Clean now" said.
    said: String,
}

impl Cleanup {
    /// Whether the user has turned cleaning on, also while the file holds it back.
    fn turned_on(&self) -> bool {
        matches!(self.decision, Some(Decision::On(_) | Decision::Doubt(_)))
    }

    /// Whether it is on and the file holds it back.
    fn in_doubt(&self) -> bool {
        matches!(self.decision, Some(Decision::Doubt(_)))
    }
}

/// A limit that was chosen and is being asked about.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Asking {
    /// The row it was chosen in, which says how it goes.
    row: u32,
    /// The reading it was chosen on: a file changed since refuses the yes.
    base: Baseline,
    /// What the page showed then.
    from: Option<Limits>,
    /// What the question names and a yes writes.
    limits: Limits,
}

/// Recordings whose folder copy no retry will make, as the page shows them.
#[derive(Default)]
struct Stuck {
    /// The list, or why it cannot be read. `None` until first read.
    list: Option<Result<Vec<mdcap_library::StuckCopy>, String>>,
    /// "Copy now" is running.
    busy: bool,
}

/// What became of the last thing done on the page.
struct Said {
    /// The row it is about: it is said there, or in an info bar when it has none on the page.
    row: Option<u32>,
    text: String,
    tone: ChipTone,
}

/// How the resident answers for a key.
#[derive(Clone, Debug, PartialEq, Eq)]
enum KeyState {
    Works,
    Paused,
    /// Windows refused it: why.
    Refused(String),
}

/// A folder the page wants chosen in the system's dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Browse {
    /// For the recordings that still owe a copy.
    Owed,
    Screenshots,
    Recordings,
}

impl Browse {
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Owed => "Choose the folder for the recordings that still owe a copy",
            Self::Screenshots => "Choose the folder screenshots are also saved to",
            Self::Recordings => "Choose the folder recordings are also saved to",
        }
    }
}

pub(super) struct PageState {
    form: Form,
    /// The pages this version offers, as they stand now.
    pages: Vec<Page>,
    ui: page::Ui,
    /// What the page shows: the last reading, with earlier values kept for damaged fields.
    pub(super) settings: Settings,
    /// The reading the next edit is drafted against. `None` until the first one arrives.
    base: Option<Baseline>,
    undecided: Undecided,
    /// The folder-copy settings for an export from the editor, when beyond doubt.
    recording_copy: Result<FolderCopy, String>,
    store: Option<Store>,
    root: Option<PathBuf>,
    instance: Option<String>,
    status: Option<Said>,
    warnings: String,
    present: bool,
    saving: bool,
    /// The edit being saved, or saved and not read back yet: the page shows it until the watch
    /// delivers a reading, so a switch never springs back for a moment.
    sent: Option<Settings>,
    /// Text being edited: the text, and the reading it was started from.
    draft: std::collections::BTreeMap<u32, (String, Baseline)>,
    profile: bool,
    proxy: Option<Proxy<Msg>>,
    windows: Option<Result<Profile, String>>,
    /// Looks at the Windows settings asked for and answered: a look that is not answered
    /// after [`mdcap::sys::WINDOWS_STUCK`] means Windows is not answering.
    windows_asked: std::cell::Cell<u64>,
    windows_answered: u64,
    windows_slow: bool,
    cleanup: Cleanup,
    stuck: Stuck,
    /// The updater: its page, and the bar the window shows.
    pub(super) updates: Updates,
    /// A folder was asked for: the window shows the dialog (it owns its parent) and hands what
    /// was chosen to [`PageState::browsed`].
    pub(super) browse: Option<Browse>,
    /// How many captures the library has, when it was read.
    captures: Option<usize>,
    about: About,
    watch: Option<Watch>,
    hotkeys: Vec<(String, KeyState)>,
    pub(super) shown: bool,
    /// A capture the editor shows but could not mark as in use for the cleaner, which
    /// "Clean now" then refuses to run beside. The window sets it before each event.
    pub(super) unprotected_open: Option<CaptureId>,
}

const UNAVAILABLE: &str = "Not yet available";

// Release scope (DESIGN.md, "Release scope"): what is built but not offered stays in the code and
// only its rows are left off the page, so nothing on it says "Not yet available".
/// Rows for settings this release does not act on yet (save format).
const OFFER_UNBUILT: bool = false;
/// The recorder refuses a constant frame rate (`Options::supported_by_v1`): it keeps every
/// picture at the time the compositor made it.
const OFFER_CONSTANT_RATE: bool = false;
/// There is one recording quality.
const OFFER_QUALITY: bool = false;
const NOT_DECIDED: &str = "Not decided yet";

fn plural(count: usize, what: &str) -> String {
    format!("{count} {what}{}", if count == 1 { "" } else { "s" })
}

/// The cleaner's last status in one line. A stop is a pause the user has to know about;
/// waiting is plain information; passes that keep making way are said, not hidden as "ok".
pub(super) fn cleanup_text(status: &retention::Status) -> String {
    use retention::Outcome;
    let mut text = match status.outcome {
        Outcome::Uncertain => format!("Cleanup paused: {}", status.reason),
        Outcome::Waiting => format!("Cleanup is waiting: {}", status.reason),
        Outcome::OutOfBudget => format!("Cleanup will continue: {}", status.reason),
        Outcome::Done | Outcome::Foreground => {
            let mut text = format!("Cleanup ran: {} captures removed", status.deleted);
            if status.kept != 0 {
                text.push_str(&format!(", {} kept for a reason of their own", status.kept));
            }
            if !status.reason.is_empty() {
                text.push_str(&format!(" ({})", status.reason));
            }
            text
        }
    };
    if status.still_over {
        text.push_str(". The library stays over its size limit");
    }
    if status.low_disk {
        text.push_str(". The disk is low");
    }
    if status.deferred != 0 {
        text.push_str(&format!(
            ". Since then it made way for other work {} time{} and has not run",
            status.deferred,
            if status.deferred == 1 { "" } else { "s" }
        ));
    }
    text
}

impl PageState {
    pub(super) fn new() -> Self {
        let settings = Settings::default();
        let mut page = Self {
            form: Form::new("", Vec::new()),
            pages: Vec::new(),
            ui: page::Ui::default(),
            settings,
            base: None,
            undecided: Undecided::default(),
            recording_copy: Err("the settings are still being read".into()),
            store: None,
            root: None,
            instance: None,
            watch: None,
            hotkeys: Vec::new(),
            status: None,
            warnings: String::new(),
            present: false,
            saving: false,
            sent: None,
            draft: Default::default(),
            profile: false,
            proxy: None,
            windows: None,
            windows_asked: Default::default(),
            windows_answered: 0,
            windows_slow: false,
            cleanup: Cleanup::default(),
            stuck: Stuck::default(),
            updates: Updates::new(),
            browse: None,
            captures: None,
            about: About::default(),
            shown: false,
            unprotected_open: None,
        };
        page.refresh_form();
        page
    }

    pub(super) fn start(
        &mut self,
        cx: &mut Cx<'_, Msg>,
        root: Option<&Path>,
        instance: Option<&str>,
    ) {
        self.profile = instance.is_none();
        self.proxy = Some(cx.proxy());
        self.root = root.map(Path::to_owned);
        self.instance = instance.map(str::to_owned);
        self.request_windows_state();
        self.request_cleanup_status(false);
        self.request_stuck_copies();
        self.updates.start(cx.proxy(), instance.is_none());
        match Store::for_run(root, instance) {
            Ok(store) => {
                match Watch::start(store.clone(), cx.proxy()) {
                    Ok(watch) => self.watch = Some(watch),
                    Err(error) => self.failed(None, format!("Live settings updates: {error}")),
                }
                self.store = Some(store);
            }
            Err(error) => self.failed(None, error.to_string()),
        }
        self.about = About {
            settings: self.store.as_ref().map(|store| store.path().to_owned()),
            library: self.root.clone(),
            notices: std::env::current_exe()
                .ok()
                .and_then(|exe| Some(exe.parent()?.join("THIRD-PARTY-NOTICES.txt")))
                .filter(|path| path.is_file()),
        };
        self.refresh_form();
    }

    /// Says what went wrong with a row's edit, or with something that has no row.
    fn failed(&mut self, row: Option<u32>, text: String) {
        let tone = ChipTone::Error;
        self.status = Some(Said { row, text, tone });
    }

    /// What is not about a row of the page that is open, for the info bars: what failed (`true`)
    /// or was done, and what the settings file itself has wrong with it.
    pub(super) fn notices(&self) -> (Option<(&str, bool)>, Option<&str>) {
        let said = self.status.as_ref().filter(|said| {
            let row = said.row.filter(|row| self.has_row(*row));
            // A row with a box has no room for a sentence: it says that it failed, the bar why.
            row.is_none_or(|row| self.has_box(row)) && said.tone != ChipTone::Success
        });
        let warnings = Some(self.warnings.as_str()).filter(|text| !text.is_empty());
        let said = said.map(|said| (said.text.as_str(), said.tone == ChipTone::Error));
        (said, warnings)
    }

    /// How many captures the library has now.
    pub(super) fn set_captures(&mut self, count: Option<usize>) {
        if self.captures != count {
            self.captures = count;
            if self.shown {
                self.refresh_form();
            }
        }
    }

    /// The limits the library is cleaned by: only the user's own decision has any.
    pub(super) fn cleaning(&self) -> Option<Limits> {
        match self.cleanup.decision {
            Some(Decision::On(limits)) => Some(limits),
            _ => None,
        }
    }

    /// The notice for the main window while cleanup is paused: the cleaner stopped because
    /// something is wrong, and says why. Waiting and making way are not shown there.
    pub(super) fn cleanup_paused(&self) -> Option<String> {
        // Cleaning that is off, or was never decided, has nothing to be paused.
        let decision = self.cleanup.decision.as_ref()?;
        if let Some(why) = super::cleanup::held_back(decision) {
            return Some(format!("{why}. See Settings, Library."));
        }
        if !matches!(decision, Decision::On(_)) {
            return None;
        }
        match &self.cleanup.status {
            Some(Ok(Some(status))) if status.outcome == retention::Outcome::Uncertain => {
                Some(format!("{}. See Settings, Library.", cleanup_text(status)))
            }
            _ => None,
        }
    }

    /// The notice for the main window while recordings wait for the user's "Copy now".
    pub(super) fn stuck_copies(&self) -> Option<String> {
        match &self.stuck.list {
            Some(Ok(list)) if !list.is_empty() => Some(format!(
                "{} still owe{} a folder copy. See Settings, Library.",
                plural(list.len(), "recording"),
                if list.len() == 1 { "s" } else { "" }
            )),
            _ => None,
        }
    }

    /// Leaves the page. A key or a text that was not committed is dropped.
    pub(super) fn close(&mut self) {
        self.shown = false;
        self.drop_question();
        self.ui.rest();
        self.draft.clear();
        self.status = None;
        self.refresh_form();
    }

    /// Closes the page if it is open.
    pub(super) fn leave(&mut self) {
        if self.shown {
            self.close();
        }
    }

    /// The page was opened: look at Windows and the cleanup again.
    pub(super) fn opened(&mut self) {
        if !self.shown {
            self.ui.enter();
        }
        self.shown = true;
        self.request_windows_state();
        self.request_cleanup_status(true);
        self.request_stuck_copies();
        self.updates.look();
        self.refresh_form();
    }

    /// The button of the window's bar for a newer release ([`Updates::bar`]) was pressed. The
    /// window calls it by its own `press_update`, which also closes or stays open accordingly.
    pub(super) fn press_update(&mut self) {
        self.updates.press();
        self.refresh_form();
    }

    /// The window is about to close: see [`Updates::withdraw_for_pins`].
    pub(super) fn withdraw_update_for_pins(&mut self) -> bool {
        let more = self.updates.withdraw_for_pins();
        if more {
            self.refresh_form();
        }
        more
    }

    /// Shows the Updates page, now or when Settings is opened.
    pub(super) fn show_updates(&mut self) {
        self.show(PageId::Updates);
    }

    /// The folder chosen in the system's dialog.
    pub(super) fn browsed(&mut self, what: Browse, folder: PathBuf) {
        let row = match what {
            Browse::Owed => return self.copy_stuck(Some(folder)),
            Browse::Screenshots => SCREENSHOTS,
            Browse::Recordings => RECORDINGS,
        };
        self.draft.remove(&row);
        let text = folder.display().to_string();
        let base = self.base.clone();
        self.save(row, Value::Text(text), base, None);
    }

    fn request_stuck_copies(&self) {
        if let (Some(proxy), Some(root)) = (self.proxy.clone(), self.root.clone()) {
            std::thread::spawn(move || {
                let list = mdcap_library::stuck_copies(&root).map_err(|error| error.to_string());
                proxy.send(Msg::Settings(Note::Stuck(list)));
            });
        }
    }

    /// Where "Copy now" copies: the recording folder the settings name now, verified, with
    /// their name template.
    fn copy_target(&self) -> Result<(PathBuf, String), String> {
        let copy = self.recording_copy.as_ref().map_err(Clone::clone)?;
        let folder = match &copy.recordings_folder {
            Some(folder) => PathBuf::from(folder),
            None if self.instance.is_some() => self
                .root
                .as_ref()
                .map(|root| root.join("exports"))
                .ok_or("the library is unavailable")?,
            None => mdcap_library::recordings_folder().map_err(|error| error.to_string())?,
        };
        Ok((folder, copy.filename_template.clone()))
    }

    /// The user's "Copy now" (`folder` `None`) or "Choose folder": copy every recording that
    /// waits for the user, deciding the folder now. Nothing else copies them.
    pub(super) fn copy_stuck(&mut self, folder: Option<PathBuf>) {
        let target = match folder {
            Some(folder) => self.copy_target().map(|(_, template)| (folder, template)),
            None => self.copy_target(),
        };
        let (folder, template) = match target {
            Ok(target) => target,
            Err(why) => {
                self.failed(None, format!("Not copied: {why}."));
                self.refresh_form();
                return;
            }
        };
        let (Some(proxy), Some(root), Some(Ok(list))) = (
            self.proxy.clone(),
            self.root.clone(),
            self.stuck.list.clone(),
        ) else {
            return;
        };
        if list.is_empty() || std::mem::replace(&mut self.stuck.busy, true) {
            return;
        }
        self.refresh_form();
        std::thread::spawn(move || {
            use mdcap_library::StuckCopied;
            let mut copied = 0;
            let mut already = Vec::new();
            let mut waiting = Vec::new();
            let mut failed = Vec::new();
            for stuck in &list {
                match mdcap_library::copy_stuck_now(&root, stuck, folder.clone(), template.clone())
                {
                    Ok(StuckCopied::Now(_)) => copied += 1,
                    Ok(StuckCopied::Already(path)) => {
                        already.push(format!("{} (in {})", stuck.id, path.display()));
                    }
                    Ok(StuckCopied::Not(mdcap_library::ExportOutcome::NotPending)) => {}
                    Ok(StuckCopied::Not(other)) => {
                        waiting.push(format!("{} ({other:?})", stuck.id));
                    }
                    // One recording that can't be copied doesn't hold the others back.
                    Err(error) => failed.push(format!("{} ({error})", stuck.id)),
                }
            }
            let mut said = format!(
                "Copied {} to {}.",
                plural(copied, "recording"),
                folder.display()
            );
            if !already.is_empty() {
                said.push_str(&format!(" Already copied: {}.", already.join(", ")));
            }
            if !waiting.is_empty() {
                said.push_str(&format!(" Still waiting: {}.", waiting.join(", ")));
            }
            if !failed.is_empty() {
                said.push_str(&format!(" Not copied: {}.", failed.join(", ")));
            }
            proxy.send(Msg::Settings(Note::StuckDone(said)));
            let list = mdcap_library::stuck_copies(&root).map_err(|error| error.to_string());
            proxy.send(Msg::Settings(Note::Stuck(list)));
        });
    }

    /// The folder and name template for an export the user asks for in the editor, only
    /// when the settings were read and leave no doubt about them. Otherwise the reason: the
    /// editor then asks for a folder and never falls back to a default.
    pub(super) fn recording_export(&self) -> Result<(Option<PathBuf>, String), String> {
        let copy = self.recording_copy.as_ref().map_err(Clone::clone)?;
        Ok((
            copy.recordings_folder.as_ref().map(PathBuf::from),
            copy.filename_template.clone(),
        ))
    }

    /// A reading from the watch thread: the only way a snapshot reaches the page.
    fn loaded(&mut self, result: io::Result<Loaded>) {
        let state = |page: &Self| {
            (
                page.settings.clone(),
                page.undecided.clone(),
                page.cleanup.decision.clone(),
            )
        };
        let before = state(self);
        let sent = if self.saving { None } else { self.sent.take() };
        // A file that has gone decides nothing about updates either.
        let updates = result
            .as_ref()
            .is_ok_and(|loaded| self.updates.loaded(loaded));
        match result {
            Ok(loaded) if self.present && !loaded.present() => {
                // The baseline stays the one of the file that was there: an edit made now
                // is refused by the store instead of starting a new file with one field.
                self.warnings = "The settings file is missing. The last good settings are \
                                 shown; nothing is saved, copied out of the library or \
                                 changed in Windows until it is back."
                    .into();
                let why = Some(String::from("there is no settings file"));
                self.undecided = Undecided {
                    copy: why.clone(),
                    keys: why.clone(),
                    startup: why.clone(),
                };
                self.cleanup.decision = why.clone().map(Decision::Undecided);
                self.cleanup.unreadable = why;
                self.recording_copy = Err("the settings file is missing".into());
            }
            Ok(loaded) => {
                self.present |= loaded.present();
                self.warnings = loaded.warnings.join(" \u{2022} ");
                for warning in &loaded.warnings {
                    eprintln!("Settings: {warning}");
                }
                self.undecided = Undecided {
                    copy: loaded.undecided_reason("folder_copy"),
                    keys: loaded.undecided_reason("windows_key_takeover"),
                    startup: loaded.undecided_reason("start_with_windows"),
                };
                self.cleanup.decision = Some(loaded.cleanup());
                self.cleanup.unreadable = None;
                self.recording_copy = loaded.folder_copy(true).cloned();
                self.settings = loaded.effective(self.base.is_some().then_some(&self.settings));
                self.base = Some(loaded.baseline());
            }
            Err(error) => {
                self.warnings = format!("Settings could not be read: {error}");
                self.recording_copy = Err(format!("the settings could not be read: {error}"));
                self.cleanup.unreadable = Some("the settings could not be read".into());
            }
        }
        if sent.is_some() || updates || before != state(self) {
            self.refresh_form();
        }
    }

    /// What a worker reports.
    pub(super) fn note(&mut self, note: Note) {
        match note {
            Note::Changed(loaded) => {
                self.loaded(loaded);
                self.request_windows_state();
            }
            Note::Edited(reply) => self.edited(reply),
            Note::Windows(state) => {
                self.windows_answered = self.windows_asked.get();
                let was_slow = std::mem::replace(&mut self.windows_slow, false);
                if was_slow || self.windows.as_ref() != Some(&state) {
                    self.windows = Some(state);
                    self.refresh_form();
                }
            }
            Note::WindowsSlow(asked) => {
                if self.windows_answered < asked && !self.windows_slow {
                    self.windows_slow = true;
                    self.refresh_form();
                }
            }
            Note::Applied(which, result) => {
                let row = Some(if which == Which::Takeover {
                    TAKEOVER
                } else {
                    STARTUP
                });
                self.status = None;
                match result {
                    Ok(report) => match &report.state {
                        Ok(State::On | State::Off) => {
                            if which == Which::Takeover && !report.changed.is_empty() {
                                self.status = Some(Said {
                                    row,
                                    text: "Changed. Restart Explorer or sign out and in for the \
                                           keys."
                                        .into(),
                                    tone: ChipTone::Success,
                                });
                            }
                        }
                        // The row under the setting says these in full.
                        Ok(_) => {}
                        Err(_) => self.failed(row, report.text(which)),
                    },
                    Err(error) => self.failed(row, format!("{}: {error}", which.name())),
                }
                self.refresh_form();
            }
            Note::Updates(note) => {
                if let updates::Note::Page(why) = &note {
                    self.failed(Some(updates::ACT), why.clone());
                }
                self.updates.note(note);
                self.refresh_form();
            }
            Note::Stuck(list) => {
                self.stuck.list = Some(list);
                self.refresh_form();
            }
            Note::StuckDone(said) => {
                self.stuck.busy = false;
                self.status = Some(Said {
                    row: None,
                    text: said,
                    tone: ChipTone::Info,
                });
                self.refresh_form();
            }
            Note::Cleanup(note) => {
                match note {
                    CleanupNote::Status(status) => self.cleanup.status = Some(status),
                    CleanupNote::Bytes(bytes) => self.cleanup.bytes = Some(bytes),
                    CleanupNote::Question(question) => self.put_question(question),
                    CleanupNote::Answered(yes) => {
                        self.cleanup.busy = false;
                        if let Some(asked) = yes {
                            self.save_limits(asked.row, asked.limits, true, Some(asked.base));
                        }
                    }
                    CleanupNote::Done(said) => {
                        self.cleanup.busy = false;
                        self.cleanup.said = said;
                    }
                }
                self.refresh_form();
            }
        }
    }

    /// Count a look at the Windows settings, and have it reported as slow if no answer has
    /// come by [`mdcap::sys::WINDOWS_STUCK`].
    fn watch_windows(&self, proxy: &Proxy<Msg>) {
        let asked = self.windows_asked.get() + 1;
        self.windows_asked.set(asked);
        let proxy = proxy.clone();
        std::thread::spawn(move || {
            std::thread::sleep(mdcap::sys::WINDOWS_STUCK);
            proxy.send(Msg::Settings(Note::WindowsSlow(asked)));
        });
    }

    fn request_windows_state(&self) {
        if let Some(proxy) = self.proxy.clone()
            && self.profile
        {
            self.watch_windows(&proxy);
            std::thread::spawn(move || {
                proxy.send(Msg::Settings(Note::Windows(mdcap::sys::inspect_profile())));
            });
        }
    }

    /// Reads the cleaner's status, which the window's notice needs too, and for the page
    /// (`size`) walks the library for its size.
    fn request_cleanup_status(&self, size: bool) {
        // Only while the page that says it is open.
        let size = size && self.shown && self.ui.page == PageId::Library;
        if let (Some(proxy), Some(root)) = (self.proxy.clone(), self.root.clone()) {
            std::thread::spawn(move || post_cleanup_state(&proxy, &root, size));
        }
    }

    /// Bring Windows to the saved decision (`decide`: the user's explicit answer to a
    /// conflict), on a worker.
    fn apply_windows(&mut self, which: Which, decide: bool) {
        if !self.profile {
            self.failed(None, "A named instance changes nothing in Windows.".into());
            return;
        }
        if let Some(proxy) = self.proxy.clone() {
            self.watch_windows(&proxy);
            std::thread::spawn(move || {
                let result = mdcap::sys::apply_windows_setting(which, decide);
                proxy.send(Msg::Settings(Note::Applied(which, result)));
                proxy.send(Msg::Settings(Note::Windows(mdcap::sys::inspect_profile())));
            });
        }
    }

    /// The limits as the page shows them: none while cleaning is not on.
    fn shown_limits(&self) -> Limits {
        let own = self.settings.retention;
        if self.cleanup.turned_on() {
            own
        } else {
            rows::no_limits(own)
        }
    }

    /// A limit was chosen in one of the lists. What would delete more than now is asked about;
    /// "Never" and "No limit" together turn cleaning off, and that needs no question.
    fn choose_limit(&mut self, row: u32, index: usize) {
        if self.cleanup.busy {
            return;
        }
        self.status = None;
        let from = self.shown_limits();
        match rows::chosen(from, row, index) {
            Err(error) => self.failed(Some(row), error.to_string()),
            // What the list shows for a limit the file lost or damaged can be chosen as it is.
            Ok(limits) if limits == from && !self.cleanup.in_doubt() => {}
            Ok(limits) if limits.max_age_days == 0 && limits.max_bytes == 0 => {
                return self.save_limits(row, limits, false, self.base.clone());
            }
            Ok(limits)
                if self.cleaning().is_some() && !super::cleanup::deletes_more(from, limits) =>
            {
                return self.save_limits(row, limits, true, self.base.clone());
            }
            Ok(limits) => self.ask_cleanup(row, limits),
        }
        // The lists show what is saved until the answer is.
        self.refresh_form();
    }

    /// Saves the decision and these limits together.
    fn save_limits(&mut self, row: u32, limits: Limits, on: bool, base: Option<Baseline>) {
        self.status = None;
        let saved = self.save_edit(
            row,
            super::cleanup::DECISION,
            None,
            base,
            None,
            move |settings| {
                super::cleanup::decide(settings, limits, on);
                Ok(())
            },
        );
        if let Err(error) = saved {
            self.failed(Some(row), error.to_string());
        }
        self.refresh_form();
    }

    /// Counts what the limits would delete, then asks; only a yes is saved.
    fn ask_cleanup(&mut self, row: u32, limits: Limits) {
        if let Some(limits) = self.begin_question(row, limits)
            && let (Some(proxy), Some(root)) = (self.proxy.clone(), self.root.clone())
        {
            std::thread::spawn(move || {
                let question = super::cleanup::prepare(&root, limits);
                proxy.send(Msg::Settings(Note::Cleanup(CleanupNote::Question(
                    question,
                ))));
            });
        }
    }

    /// Starts counting for the question, or says why it cannot be asked.
    fn begin_question(&mut self, row: u32, limits: Limits) -> Option<Limits> {
        let limits = limits.at_least_a_day();
        let why = match (&self.cleanup.unreadable, &self.base) {
            (Some(why), _) => why.clone(),
            (None, None) => "the settings are still being read".into(),
            (None, Some(_)) if self.root.is_none() => "the library is unavailable".into(),
            (None, Some(base)) => {
                self.cleanup.asking = Some(Asking {
                    row,
                    base: base.clone(),
                    from: self.cleaning(),
                    limits,
                });
                self.cleanup.busy = true;
                self.status = Some(Said {
                    row: Some(row),
                    text: super::cleanup::COUNTING.into(),
                    tone: ChipTone::Info,
                });
                return Some(limits);
            }
        };
        self.failed(Some(row), super::cleanup::refusal(&why));
        None
    }

    /// The question is counted: show it, unless the page was closed or the limits changed.
    fn put_question(&mut self, question: super::cleanup::Question) {
        let words = question.asked();
        if let Some((asked, _)) = self.take_question(question)
            && let Some(proxy) = self.proxy.clone()
        {
            std::thread::spawn(move || {
                let yes = super::dialog::ask(|msg| proxy.send(msg), words);
                proxy.send(Msg::Settings(Note::Cleanup(CleanupNote::Answered(
                    yes.then_some(asked),
                ))));
            });
        }
    }

    /// The counted question when it is still the one to ask: what a yes saves, and its text.
    /// It stays `busy` until the answer.
    fn take_question(&mut self, question: super::cleanup::Question) -> Option<(Asking, String)> {
        // One counted for an earlier choice that was dropped answers nothing.
        let limits = question.limits;
        let asked = self
            .cleanup
            .asking
            .take_if(|asked| asked.limits == limits)?;
        self.status = None;
        if self.cleaning() != asked.from || self.cleanup.unreadable.is_some() {
            self.cleanup.busy = false;
            let text = "The settings changed while this was counted. Nothing was saved; choose \
                        again.";
            self.failed(Some(asked.row), text.into());
            return None;
        }
        Some((asked, question.text))
    }

    /// The page or the window was closed: a question still being counted is not asked.
    pub(super) fn drop_question(&mut self) {
        if self.cleanup.asking.take().is_some() {
            self.cleanup.busy = false;
            self.status = None;
        }
    }

    fn clean_now(&mut self) {
        if self.cleaning().is_none() {
            return;
        }
        let (Some(proxy), Some(root)) = (self.proxy.clone(), self.root.clone()) else {
            return;
        };
        // The pass withdraws this window's announcement, so a capture open in the editor is
        // kept only by its mark in the library. Without one, the pass does not start.
        if let Some(id) = self.unprotected_open {
            self.cleanup.said = format!(
                "Clean now did not run: the capture open in the editor ({id}) could not be \
                 marked as in use. Switch to another capture or close the window, then try \
                 again."
            );
            self.refresh_form();
            return;
        }
        if std::mem::replace(&mut self.cleanup.busy, true) {
            return;
        }
        self.cleanup.said = "Cleaning\u{2026}".into();
        self.refresh_form();
        let instance = self.instance.clone();
        std::thread::spawn(move || {
            let said = run_cleaner(&root, instance.as_deref());
            proxy.send(Msg::Settings(Note::Cleanup(CleanupNote::Done(said))));
            post_cleanup_state(&proxy, &root, true);
        });
    }

    /// "The clock is right": show the date and time, and on yes record a new baseline.
    fn confirm_clock(&mut self) {
        let (Some(proxy), Some(root)) = (self.proxy.clone(), self.root.clone()) else {
            return;
        };
        if std::mem::replace(&mut self.cleanup.busy, true) {
            return;
        }
        self.refresh_form();
        std::thread::spawn(move || {
            let said = if super::dialog::ask(|msg| proxy.send(msg), clock_question()) {
                match retention::confirm_clock(&root) {
                    Ok(said) => format!("Cleanup: {said}"),
                    Err(error) => format!("The clock was not confirmed: {error}"),
                }
            } else {
                String::new()
            };
            proxy.send(Msg::Settings(Note::Cleanup(CleanupNote::Done(said))));
            post_cleanup_state(&proxy, &root, true);
        });
    }

    /// Brings the page in line with what is known: its rows, the key table and what is said of
    /// an edit.
    fn refresh_form(&mut self) {
        let shown = self.sent.clone().unwrap_or_else(|| self.settings.clone());
        let cleaned = match &self.sent {
            Some(sent) if self.cleanup.decision.is_some() => sent.library_cleanup,
            _ => self.cleanup.turned_on(),
        };
        let update_check = match &self.sent {
            Some(sent) => sent.check_updates_at_start,
            None => self.updates.at_start(),
        };
        self.pages = rows::pages(&rows::View {
            s: &shown,
            undecided: &self.undecided,
            windows: &self.windows,
            windows_slow: self.windows_slow,
            profile: self.profile,
            cleanup: &self.cleanup,
            cleaned,
            stuck: &self.stuck,
            updates: &self.updates,
            update_check,
            copy_folder: self.copy_target().map(|(folder, _)| folder),
            captures: self.captures,
            about: &self.about,
        });
        for page in &mut self.pages {
            for item in &mut page.items {
                if let Some((text, _)) = item.id().and_then(|id| self.draft.get(&id)) {
                    item.set_text(text);
                }
            }
        }
        if !self.pages.iter().any(|page| page.id == self.ui.page) {
            self.ui.page = self.pages[0].id;
        }
        let said = self.status.as_ref().and_then(|said| {
            let row = said.row?;
            let text = if self.has_box(row) {
                "Not saved"
            } else {
                said.text.as_str()
            };
            Some((row, text, said.tone))
        });
        let page = self.pages.iter().find(|page| page.id == self.ui.page);
        if let Some(page) = page {
            rows::fill(&mut self.form, &page.items, said);
        }
        self.ui.table.set(keys::shown(&shown, |i, row| {
            let said = said.filter(|(id, ..)| *id == KEY_FIRST + i as u32);
            said.map(|(_, text, _)| (text.to_owned(), true))
                .or_else(|| rows::key_note(row, &shown.presets, &self.hotkeys))
        }));
        self.settle_table();
    }

    /// The rows of the page that is open.
    fn items(&self) -> &[rows::Item] {
        let page = self.pages.iter().find(|page| page.id == self.ui.page);
        page.map_or(&[], |page| &page.items)
    }

    /// Whether the page that is open has a place for what is said about `id`.
    fn has_row(&self, id: u32) -> bool {
        match id {
            KEY_FIRST..REMOVE_FIRST => {
                let place = (id - KEY_FIRST) as usize;
                self.ui.page == PageId::Keys && place < self.ui.table.shown.len()
            }
            _ => self.items().iter().any(|item| item.id() == Some(id)),
        }
    }

    /// Whether `id` is a row of the open page with a box to type in.
    fn has_box(&self, id: u32) -> bool {
        let mut items = self.items().iter().filter(|item| item.id() == Some(id));
        items.any(|item| matches!(item.row(), Row::Text { .. }))
    }

    /// [`Self::change`], with a refusal said on the row.
    fn save(
        &mut self,
        id: u32,
        value: Value,
        base: Option<Baseline>,
        then: Option<(Which, bool)>,
    ) -> bool {
        self.status = None;
        let result = self.change(id, value, base, then);
        let saved = result.is_ok();
        if let Err(error) = result {
            self.failed(Some(said_on(id)), error.to_string());
        }
        self.refresh_form();
        saved
    }

    /// Save one row's edit, drafted against `base`.
    fn change(
        &mut self,
        id: u32,
        value: Value,
        base: Option<Baseline>,
        then: Option<(Which, bool)>,
    ) -> io::Result<()> {
        let draft = if let Value::Text(text) = &value {
            Some(text.clone())
        } else {
            None
        };
        self.save_edit(id, edited_fields(id), draft, base, then, move |settings| {
            apply(settings, id, value.clone())
        })
    }

    /// Save an edit of these fields, drafted against `base`, on a worker. `then` is what
    /// follows a save in Windows.
    fn save_edit(
        &mut self,
        id: u32,
        fields: &'static [&'static str],
        draft: Option<String>,
        base: Option<Baseline>,
        then: Option<(Which, bool)>,
        edit: impl Fn(&mut Settings) -> io::Result<()> + Send + 'static,
    ) -> io::Result<()> {
        if self.saving {
            return Err(io::Error::other(
                "A settings edit is still being saved. Your change is kept here.",
            ));
        }
        let base = base.ok_or_else(|| {
            io::Error::other("The settings are still being read. Try again in a moment.")
        })?;
        let store = self
            .store
            .clone()
            .ok_or_else(|| io::Error::other("The settings store is unavailable"))?;
        let proxy = self
            .proxy
            .clone()
            .ok_or_else(|| io::Error::other("The settings window is unavailable"))?;
        // Checked here against what the page shows, and again by the store, under its lock,
        // against the same legacy-aware reading as it is then.
        let mut sent = self.settings.clone();
        edit(&mut sent)?;
        let pins = self.root.clone().filter(|_| id == RESTORE_PINS);
        let then = then.filter(|_| self.profile);
        if then.is_some() {
            self.watch_windows(&proxy);
        }
        std::thread::Builder::new()
            .name("ui-settings-edit".into())
            .spawn(move || {
                let result = store
                    .edit(&base, fields, edit)
                    .map(|loaded| loaded.baseline())
                    .map_err(|error| error.to_string());
                let saved = result.is_ok();
                if let Some(root) = pins.filter(|_| saved) {
                    crate::pin::forget_when_off(&store, &root);
                }
                proxy.send(Msg::Settings(Note::Edited(EditReply { id, draft, result })));
                if let Some((which, decide)) = then.filter(|_| saved) {
                    let result = mdcap::sys::apply_windows_setting(which, decide);
                    proxy.send(Msg::Settings(Note::Applied(which, result)));
                    proxy.send(Msg::Settings(Note::Windows(mdcap::sys::inspect_profile())));
                }
            })?;
        self.saving = true;
        self.sent = Some(sent);
        Ok(())
    }

    /// An edit's reply says only whether it was saved. What the file holds now comes from
    /// the watch thread, which is asked to read it.
    fn edited(&mut self, reply: EditReply) {
        self.saving = false;
        match reply.result {
            Ok(saved) => {
                // The page's own first save created the file: until the watch reads it, the
                // next draft is made against the file this edit left, not against no file.
                if self.base.as_ref().is_some_and(|base| !base.present()) {
                    self.base = Some(saved);
                }
                if self
                    .draft
                    .get(&reply.id)
                    .is_some_and(|(text, _)| Some(text) == reply.draft.as_ref())
                {
                    self.draft.remove(&reply.id);
                }
                if let Some(watch) = &self.watch {
                    watch.refresh();
                }
            }
            // The draft stays as the user left it, and the page reads the file again: it may
            // have been created or changed since the draft began.
            Err(error) => {
                self.sent = None;
                self.failed(Some(said_on(reply.id)), error);
                if let Some(watch) = &self.watch {
                    watch.refresh();
                }
            }
        }
        self.refresh_form();
    }

    /// Does what the form reports.
    fn outcome(&mut self, result: Outcome) -> bool {
        let base = self.base.clone();
        let decide = |id, on, which| (id, Value::Bool(on), Some((which, true)));
        let (id, value, then) = match result {
            Outcome::Changed {
                id,
                value: Value::Text(text),
            } => {
                // A text draft keeps the reading it was started from.
                let Some(base) = base else {
                    self.failed(Some(id), "The settings are still being read.".into());
                    self.refresh_form();
                    return true;
                };
                let entry = self
                    .draft
                    .entry(id)
                    .or_insert_with(|| (String::new(), base));
                entry.0 = text;
                self.refresh_form();
                return true;
            }
            Outcome::Changed {
                id: id @ (TAKEOVER | STARTUP),
                value,
            } => (id, value, Some((which_of(id), false))),
            Outcome::Changed {
                id: id @ (RETENTION_AGE | RETENTION_SIZE | RETENTION_UNUSED),
                value: Value::Choice(index),
            } => {
                self.choose_limit(id, index);
                return true;
            }
            Outcome::Changed { id, value } => (id, value, None),
            // "Keep off": the same record the control would write, stating "off".
            Outcome::Action(KEEP_COPY_OFF) => (COPY, Value::Choice(2), None),
            Outcome::Action(KEEP_KEYS_OFF) => {
                (TAKEOVER, Value::Bool(false), Some((Which::Takeover, false)))
            }
            Outcome::Action(KEEP_STARTUP_OFF) => {
                (STARTUP, Value::Bool(false), Some((Which::Startup, false)))
            }
            Outcome::Action(updates::KEEP_OFF) => (updates::AT_START, Value::Bool(false), None),
            // The user's own answers: saved as the decision, then carried out as one.
            Outcome::Action(RESTORE | KEYS_KEEP_WINDOWS) => {
                decide(TAKEOVER, false, Which::Takeover)
            }
            Outcome::Action(KEYS_TAKE_AGAIN) => decide(TAKEOVER, true, Which::Takeover),
            Outcome::Action(STARTUP_KEEP_WINDOWS) => decide(STARTUP, false, Which::Startup),
            Outcome::Action(STARTUP_ON_AGAIN) => decide(STARTUP, true, Which::Startup),
            Outcome::Action(id) => return self.act(id),
            Outcome::Redraw => return true,
            Outcome::None | Outcome::Unused | Outcome::Closed => return false,
        };
        self.save(id, value, base, then);
        true
    }

    /// Does what a button that saves nothing is for.
    fn act(&mut self, id: u32) -> bool {
        match id {
            RETRY_KEYS => self.apply_windows(Which::Takeover, false),
            RETRY_STARTUP => self.apply_windows(Which::Startup, false),
            CLEANUP_STATUS => self.request_cleanup_status(true),
            CLEANUP_OFF => {
                self.save(id, Value::Bool(false), self.base.clone(), None);
            }
            STUCK_STATUS => {
                self.request_stuck_copies();
            }
            STUCK_COPY_NOW => self.copy_stuck(None),
            STUCK_CHOOSE => self.browse = Some(Browse::Owed),
            SCREENSHOTS => self.browse = Some(Browse::Screenshots),
            RECORDINGS => self.browse = Some(Browse::Recordings),
            CLEAN_NOW => self.clean_now(),
            CONFIRM_CLOCK => self.confirm_clock(),
            OPEN_FILE => self.open(id, "notepad.exe", self.about.settings.clone()),
            OPEN_NOTICES => self.open(id, "notepad.exe", self.about.notices.clone()),
            OPEN_LIBRARY => self.open(id, "explorer.exe", self.about.library.clone()),
            id if self.updates.action(id) => {
                self.status = None;
                self.refresh_form();
            }
            _ => return false,
        }
        true
    }

    /// Opens a file or a folder in a program of Windows.
    fn open(&mut self, row: u32, program: &str, path: Option<PathBuf>) {
        let Some(path) = path else { return };
        self.status = None;
        if let Err(error) = std::process::Command::new(program).arg(path).spawn() {
            self.failed(Some(row), format!("It could not be opened: {error}"));
        }
        self.refresh_form();
    }

    /// Opens the settings file, for the info bar that says what is wrong with it.
    pub(super) fn open_file(&mut self) {
        self.act(OPEN_FILE);
    }

    fn commit_draft(&mut self, id: u32) -> bool {
        let Some((text, base)) = self.draft.get(&id).cloned() else {
            return false;
        };
        self.save(id, Value::Text(text), Some(base), None);
        true
    }

    /// Saves the key that was pressed or typed for the row in `place`; one past the last is a
    /// new key. The error says why it can't be used.
    fn save_key(&mut self, place: usize, key: KeyText) -> Result<(), String> {
        let rows = self.settings.keys.rows();
        let id = match rows.get(place) {
            Some(_) => KEY_FIRST + place as u32,
            None => ADD_KEY,
        };
        let text = match (key, rows.get(place)) {
            (KeyText::Row(text), _) => text,
            (KeyText::Key(key), Some(row)) => {
                KeyRow::new(key, row.mode.clone(), row.after).to_text()
            }
            (KeyText::Key(key), None) => KeyRow::new(key, Mode::Select, After::AsSetting).to_text(),
        };
        self.status = None;
        let base = self.base.clone();
        self.change(id, Value::Text(text), base, None)
            .map_err(|error| error.to_string())
    }

    pub(super) fn refresh_hotkeys(&mut self, instance: Option<&str>) {
        self.request_windows_state();
        let (_, title) = mdcap::args::names(instance);
        let Some(window) = mdcap::sys::single::find(&title, 0) else {
            return;
        };
        let mut statuses = Vec::new();
        for row in self.settings.keys.rows() {
            let text = row.to_text();
            let refused = |why: String| KeyState::Refused(why);
            let state = match mdcap::sys::single::send_result_with_timeout(
                window,
                &mdcap::args::Request::HotkeyStatus(text.clone()),
                25,
            ) {
                Some(1) => KeyState::Works,
                Some(2) => KeyState::Paused,
                Some(4) => refused("Windows did not register it.".into()),
                Some(code) if code >= 0x8000_0000 => {
                    refused(windows::core::HRESULT(code as i32).message())
                }
                Some(_) => continue,
                None => break,
            };
            statuses.push((text, state));
        }
        if self.hotkeys != statuses {
            self.hotkeys = statuses;
            self.refresh_form();
        }
    }
}

/// The hotkey a key press stands for; `None` for a modifier alone and for keys Windows gives no
/// name here.
fn pressed_key(key: &mdshared_ui::host::KeyPress) -> Option<Key> {
    let name = match key.name.as_ref()? {
        KeyName::Char(letter) => letter.to_ascii_uppercase().to_string(),
        KeyName::F(index) => format!("F{index}"),
        other => format!("{other:?}"),
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_LWIN, VK_RWIN};
    // SAFETY: GetKeyState reads the modifier state for this UI thread's input.
    let win =
        unsafe { GetKeyState(i32::from(VK_LWIN.0)) < 0 || GetKeyState(i32::from(VK_RWIN.0)) < 0 };
    let mut parts = Vec::new();
    if key.mods.ctrl {
        parts.push("Ctrl");
    }
    if key.mods.alt {
        parts.push("Alt");
    }
    if key.mods.shift {
        parts.push("Shift");
    }
    if win {
        parts.push("Win");
    }
    parts.push(&name);
    Key::parse(&parts.join("+")).ok()
}

/// A key as it was given for a row: pressed, or typed, alone or as a whole row of the settings
/// file ("Ctrl+Shift+F8 = window, quiet").
#[derive(Clone, Debug, PartialEq)]
enum KeyText {
    Key(Key),
    Row(String),
}

impl KeyText {
    fn read(text: &str) -> Result<Self, String> {
        if text.contains('=') {
            return Ok(Self::Row(text.trim().into()));
        }
        let error = |why: String| {
            let mut letters = why.chars();
            let first = letters.next().map(|c| c.to_uppercase().to_string());
            format!("{}{}.", first.unwrap_or_default(), letters.as_str())
        };
        Key::parse(text).map(Self::Key).map_err(error)
    }
}

/// The row that says what became of an edit of `id`: a key that was to be removed stays where
/// it was, and a new one has no row yet.
fn said_on(id: u32) -> u32 {
    if id >= REMOVE_FIRST {
        KEY_FIRST + (id - REMOVE_FIRST)
    } else {
        id
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn folder(text: String) -> io::Result<Option<String>> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    if mdcap_settings::folder_override(text.to_owned()).is_none() {
        return Err(invalid(
            "Enter an absolute folder path or leave it blank to use the default.",
        ));
    }
    Ok(Some(text.to_owned()))
}

fn which_of(id: u32) -> Which {
    if id == STARTUP {
        Which::Startup
    } else {
        Which::Takeover
    }
}

fn choice<T: Copy>(all: &[T], index: usize) -> io::Result<T> {
    let one = all.get(index).copied();
    one.ok_or_else(|| invalid("Choose one of the list."))
}

/// What is wrong with a key whose preset is not in the list.
fn missing_preset(mode: &Mode, list: &[Preset]) -> Option<String> {
    match mode {
        Mode::Preset(name) if presets::by_name(list, name).is_none() => {
            Some(format!("No size preset is called \"{name}\"."))
        }
        _ => None,
    }
}

/// One edit, applied to the settings as they are when it is saved.
fn apply(settings: &mut Settings, id: u32, value: Value) -> io::Result<()> {
    match (id, value) {
        (TAKEOVER, Value::Bool(on)) => settings.windows_key_takeover = on,
        (STARTUP, Value::Bool(on)) => settings.start_with_windows = on,
        (updates::AT_START, Value::Bool(on)) => settings.check_updates_at_start = on,
        (AFTER, Value::Choice(index)) => {
            settings.screenshot_after = [
                ScreenshotAfter::Annotate,
                ScreenshotAfter::Quiet,
                ScreenshotAfter::Editor,
                ScreenshotAfter::AutoCopy,
            ][index]
        }
        (COPY, Value::Choice(index)) => {
            settings.folder_copy.mode = [
                FolderCopyMode::All,
                FolderCopyMode::Explicit,
                FolderCopyMode::Off,
            ][index]
        }
        (SCREENSHOTS, Value::Text(text)) => settings.folder_copy.screenshots_folder = folder(text)?,
        (RECORDINGS, Value::Text(text)) => {
            let folder = folder(text)?;
            // A recording's copy is checked against its folder's identity later, which a
            // network share does not keep.
            if folder
                .as_deref()
                .is_some_and(|folder| mdcap_library::is_network_folder(Path::new(folder)))
            {
                return Err(io::Error::other(mdcap_library::NETWORK_FOLDER_REFUSED));
            }
            settings.folder_copy.recordings_folder = folder
        }
        (TEMPLATE, Value::Text(text)) if mdcap_model::names::valid_template(&text) => {
            settings.folder_copy.filename_template = text
        }
        // The limits are not here: they are saved with the decision (`choose_limit`), and
        // cleaning is turned on by nothing but the answer to its question.
        (CLEANUP_OFF, Value::Bool(false)) => settings.library_cleanup = false,
        (PRESETS, Value::Text(text)) => {
            settings.presets = presets::parse_list(&text).map_err(|why| invalid(&why))?
        }
        (RATE, Value::Choice(index)) => {
            settings.recording.frame_rate = [
                FrameRate::Fps30,
                FrameRate::Fps60,
                FrameRate::Fps120,
                FrameRate::Display,
            ][index]
        }
        (SOUND, Value::Choice(index)) => {
            settings.recording.sound = [
                RecordingSound::System,
                RecordingSound::Application,
                RecordingSound::Off,
            ][index]
        }
        (POINTER, Value::Bool(on)) => settings.recording.cursor = on,
        (EXCLUDE_PINS, Value::Bool(on)) => settings.exclude_pins = on,
        (RESTORE_PINS, Value::Bool(on)) => settings.restore_pins = on,
        (COUNTDOWN, Value::Bool(on)) => settings.recording.countdown = on,
        (CODEC, Value::Choice(index)) => {
            let codec = [Codec::H264, Codec::Hevc, Codec::Av1][index];
            if codec == Codec::H264 && settings.recording.keep_hdr {
                return Err(invalid("Turn off HDR recording before choosing H.264."));
            }
            settings.recording.codec = codec;
        }
        (KEEP_HDR, Value::Bool(on)) => {
            if on && settings.recording.codec == Codec::H264 {
                return Err(invalid("Choose HEVC or AV1 before recording HDR."));
            }
            settings.recording.keep_hdr = on;
        }
        (SILENT, Value::Choice(index)) => settings.silent_recording_stop = index == 1,
        (THEME, Value::Choice(index)) => {
            settings.theme = [Theme::Light, Theme::Dark, Theme::System][index]
        }
        (BACKDROP, Value::Choice(index)) => {
            settings.backdrop = [Backdrop::Off, Backdrop::Mica, Backdrop::Acrylic][index]
        }
        (id, Value::Text(text)) if id == ADD_KEY || (KEY_FIRST..REMOVE_FIRST).contains(&id) => {
            let parsed = KeyTable::parse(&text);
            if !parsed.errors.is_empty() || parsed.table.len() != 1 {
                return Err(invalid(
                    &parsed
                        .errors
                        .first()
                        .map_or_else(|| "Enter one key.".into(), ToString::to_string),
                ));
            }
            if let Some(problem) = parsed.table.check().first() {
                let message = match problem {
                    Problem::DuplicateKey { .. } => "Another row already has this key.",
                    Problem::KeyWithoutModifier { .. } => {
                        "This key types or moves in other programs. Add Win, Ctrl or Alt."
                    }
                    Problem::AfterOnRecording { .. } => {
                        "A recording has no choice of its own afterwards; the Recording page has it."
                    }
                };
                return Err(invalid(message));
            }
            let row = parsed.table.rows()[0].clone();
            if !row.mode.available() {
                return Err(invalid("This capture mode is not yet available."));
            }
            if let Some(missing) = missing_preset(&row.mode, &settings.presets) {
                return Err(invalid(&format!("{missing} Add it to Size presets first.")));
            }
            let editing = (id != ADD_KEY).then(|| (id - KEY_FIRST) as usize);
            if settings
                .keys
                .rows()
                .iter()
                .enumerate()
                .any(|(index, other)| Some(index) != editing && other.key == row.key)
            {
                return Err(invalid("Another row already has this key."));
            }
            if let Some(index) = editing {
                if !settings.keys.set(index, row) {
                    return Err(invalid("This hotkey row no longer exists."));
                }
            } else {
                settings.keys.add(row);
            }
        }
        (id, _) if id >= REMOVE_FIRST => {
            if settings.keys.remove((id - REMOVE_FIRST) as usize).is_none() {
                return Err(invalid("This hotkey row no longer exists."));
            }
        }
        _ => return Err(invalid("Enter a valid setting value.")),
    }
    Ok(())
}

/// The fields an edit states. They are written even when the typed value is the one shown
/// (that is how "Keep off" turns an undecided setting into a decision) and they are what
/// the store compares with the draft's baseline, together with anything else that changes.
/// A row of the key table is addressed by its place, so every key edit names the table.
fn edited_fields(id: u32) -> &'static [&'static str] {
    match id {
        TAKEOVER => &["windows_key_takeover"],
        STARTUP => &["start_with_windows"],
        updates::AT_START => &["check_updates_at_start"],
        AFTER => &["screenshot_after"],
        COPY => &["folder_copy"],
        SCREENSHOTS => &["screenshots_folder"],
        RECORDINGS => &["recordings_folder"],
        TEMPLATE => &["filename_template"],
        CLEANUP_OFF => &["library_cleanup"],
        PRESETS => &["presets"],
        RATE => &["record_rate"],
        SOUND => &["record_sound"],
        POINTER => &["record_pointer"],
        EXCLUDE_PINS => &["exclude_pins"],
        RESTORE_PINS => &["restore_pins"],
        COUNTDOWN => &["record_countdown"],
        // Each of the two is valid only with the other's value.
        CODEC | KEEP_HDR => &["record_codec", "record_hdr"],
        SILENT => &["silent_recording_stop"],
        THEME => &["theme"],
        BACKDROP => &["backdrop"],
        _ => &["keys"],
    }
}

pub(super) struct EditReply {
    id: u32,
    draft: Option<String>,
    /// The reading the edit left, when it was saved.
    result: Result<mdcap_settings::Baseline, String>,
}

/// What the page's workers report.
pub(super) enum Note {
    /// A reading of the settings file, from the watch thread only.
    Changed(io::Result<Loaded>),
    Edited(EditReply),
    /// What the registry journal and the live registry say.
    Windows(Result<Profile, String>),
    /// The outcome of bringing Windows to a decision.
    Applied(Which, Result<SetReport, String>),
    /// The look with this number may not have been answered yet.
    WindowsSlow(u64),
    /// The recordings whose folder copy waits for the user.
    Stuck(Result<Vec<mdcap_library::StuckCopy>, String>),
    /// "Copy now" ended, with what it said.
    StuckDone(String),
    Cleanup(CleanupNote),
    Updates(updates::Note),
}

pub(super) enum CleanupNote {
    Status(Result<Option<retention::Status>, String>),
    Bytes(u64),
    /// The question before cleaning is turned on, or deletes more, is counted.
    Question(super::cleanup::Question),
    /// It was answered: on yes, what to save; nothing on no.
    Answered(Option<Asking>),
    /// "Clean now" or the clock confirmation ended, with what it said.
    Done(String),
}

fn post_cleanup_state(proxy: &Proxy<Msg>, root: &Path, size: bool) {
    let status = retention::read_status(root).map_err(|error| error.to_string());
    proxy.send(Msg::Settings(Note::Cleanup(CleanupNote::Status(status))));
    if size {
        proxy.send(Msg::Settings(Note::Cleanup(CleanupNote::Bytes(
            library_bytes(root),
        ))));
    }
}

/// The bytes of every file under the library, as far as it can be listed.
fn library_bytes(root: &Path) -> u64 {
    let mut total = 0u64;
    let mut pending = vec![root.to_owned()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(entry.path()),
                Ok(kind) if kind.is_file() => {
                    total = total.saturating_add(entry.metadata().map_or(0, |meta| meta.len()));
                }
                _ => {}
            }
        }
    }
    total
}

/// Run the cleanup role once and return what it said.
///
/// The cleaner makes way for every foreground role, and this window is one. For the pass the
/// user asked for, the window withdraws its own announcement; a capture or a recording in
/// progress still announces itself and still holds the cleaner back.
fn run_cleaner(root: &Path, instance: Option<&str>) -> String {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let run = || -> io::Result<String> {
        let mut command = std::process::Command::new(std::env::current_exe()?);
        command
            .arg(mdcap_proto::args::CLEAN)
            .arg("--library")
            .arg(root);
        if let Some(instance) = instance {
            command.arg("--instance").arg(instance);
        }
        let output = command.creation_flags(CREATE_NO_WINDOW).output()?;
        let said = String::from_utf8_lossy(&output.stdout);
        let lines: Vec<&str> = said.lines().filter(|line| !line.is_empty()).collect();
        Ok(if lines.is_empty() {
            "Cleanup ran; nothing had to be removed.".into()
        } else {
            lines.join(". ")
        })
    };
    mdcap_library::presence::without_process(run)
        .unwrap_or_else(|error| format!("Cleanup could not be started: {error}"))
}

fn clock_question() -> super::dialog::Question {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|now| u64::try_from(now.as_millis()).ok())
        .and_then(|now| mdcap_library::local_fields(now).ok());
    let shown = now.map_or_else(
        || "(the date and time could not be read)".to_owned(),
        |f| {
            format!(
                "{:04}-{:02}-{:02}  {:02}:{:02}",
                f.year, f.month, f.day, f.hour, f.minute
            )
        },
    );
    let text = format!(
        "This computer's date and time are:\n\n    {shown}\n\nCleanup stopped because the \
         clock looked wrong. If this is the right date and time, choose Yes: cleanup then \
         waits ten minutes and goes on. Captures dated later are kept until their own time \
         has passed.\n\nIf it is wrong, choose No and correct the clock in Windows first."
    );
    super::dialog::Question {
        title: "Is this computer's clock right?".into(),
        text,
        yes: "Yes",
        no: "No",
        deletes: false,
    }
}

/// The one thread that reads the settings file for the page.
///
/// It reads once at the start, after every change of the settings directory (debounced) and
/// whenever the page asks ([`Watch::refresh`]), one read after another, so what it sends is
/// in the order the file had it. If the directory cannot be watched it reads on a timer.
struct Watch {
    stop: mdcap::sys::Owned,
    again: mdcap::sys::Owned,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Watch {
    fn start(store: Store, proxy: Proxy<Msg>) -> io::Result<Self> {
        use windows::Win32::{
            Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
            System::Threading::{CreateEventW, INFINITE, WaitForMultipleObjects},
        };
        const SETTLE_MS: u32 = 120;
        const POLL_MS: u32 = 2_000;
        // SAFETY: both events are owned by the watch until its worker has been joined.
        let stop = mdcap::sys::Owned(unsafe { CreateEventW(None, true, false, None) }?);
        let again = mdcap::sys::Owned(unsafe { CreateEventW(None, false, false, None) }?);
        let (stop_handle, again_handle) = (stop.raw().0 as isize, again.raw().0 as isize);
        let worker = std::thread::Builder::new()
            .name("ui-settings-watch".into())
            .spawn(move || {
                // Subscribed before the first read, so no change falls between the two.
                let mut watcher = store.watch().ok();
                let mut timeout = 0;
                loop {
                    let mut handles = vec![
                        HANDLE(stop_handle as *mut _),
                        HANDLE(again_handle as *mut _),
                    ];
                    if let Some(watcher) = &watcher {
                        handles.push(HANDLE(watcher.raw_handle() as *mut _));
                    }
                    // SAFETY: the events outlive the worker and the watcher is its own.
                    let result = unsafe { WaitForMultipleObjects(&handles, false, timeout) };
                    if result == WAIT_OBJECT_0 {
                        return;
                    }
                    if result.0 == WAIT_OBJECT_0.0 + 2 {
                        // The directory changed: wait until it is quiet, then read.
                        if watcher.as_ref().is_some_and(|w| w.rearm().is_err()) {
                            watcher = None;
                        }
                        timeout = SETTLE_MS;
                        continue;
                    }
                    if result != WAIT_TIMEOUT && result.0 != WAIT_OBJECT_0.0 + 1 {
                        return;
                    }
                    if !proxy.send(Msg::Settings(Note::Changed(store.load()))) {
                        return;
                    }
                    timeout = if watcher.is_some() { INFINITE } else { POLL_MS };
                }
            })?;
        Ok(Self {
            stop,
            again,
            worker: Some(worker),
        })
    }

    /// Read the file again now (after an edit of our own was saved).
    fn refresh(&self) {
        // SAFETY: the event is owned by this watch.
        unsafe {
            let _ = windows::Win32::System::Threading::SetEvent(self.again.raw());
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: the event is owned and stays alive until the worker has returned.
        unsafe {
            let _ = windows::Win32::System::Threading::SetEvent(self.stop.raw());
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
#[path = "settings/page_tests.rs"]
mod page_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_model::retention::DAY_MS;

    #[test]
    fn presets_are_edited_as_one_line_and_hotkeys_may_only_name_one_of_them() {
        let mut now = Settings::default();
        let row = "Ctrl+Shift+F8 = preset:Banner";
        let refused = apply(&mut now, ADD_KEY, Value::Text(row.into())).unwrap_err();
        assert!(refused.to_string().contains("No size preset is called"));
        let list = "Banner 1200x630; Wide 16:9";
        apply(&mut now, PRESETS, Value::Text(list.into())).unwrap();
        assert_eq!(now.presets.len(), 2);
        apply(&mut now, ADD_KEY, Value::Text(row.into())).unwrap();

        // A list that cannot be read changes nothing and says which entry is wrong.
        let before = now.clone();
        let refused = apply(&mut now, PRESETS, Value::Text("Banner".into())).unwrap_err();
        assert!(refused.to_string().contains("Banner"));
        assert_eq!(now, before);

        // A key that lost its preset says so.
        let key = now.keys.rows().last().unwrap().clone();
        assert_eq!(rows::key_note(&key, &now.presets, &[]), None);
        apply(&mut now, PRESETS, Value::Text(String::new())).unwrap();
        assert!(rows::key_note(&key, &now.presets, &[]).unwrap().1);
        assert_eq!(missing_preset(&Mode::Select, &now.presets), None);
    }

    #[test]
    fn key_edits_validate_against_the_table_they_are_applied_to() {
        let before = Settings::default();
        let mut now = before.clone();
        for text in ["PrtSc = select", "S = select", "F8 = record, quiet"] {
            assert!(apply(&mut now, ADD_KEY, Value::Text(text.into())).is_err());
            assert_eq!(now, before);
        }
        apply(&mut now, ADD_KEY, Value::Text("F8 = window, quiet".into())).unwrap();
        assert_eq!(now.keys.len(), before.keys.len() + 1);
        assert!(apply(&mut now, REMOVE_FIRST + 99, Value::Bool(false)).is_err());
        assert_eq!(now.keys.len(), before.keys.len() + 1);
    }

    /// z.ai medium 1: a look at the Windows settings that is not answered in time shows
    /// "Windows is not answering" until an answer comes; a late timer for an answered look
    /// changes nothing.
    #[test]
    fn an_unanswered_look_at_windows_says_windows_is_not_answering() {
        let mut page = PageState::new();
        page.windows_asked.set(1);
        page.note(Note::WindowsSlow(1));
        assert!(page.windows_slow);
        assert!(
            rows::windows_text(Which::Takeover, &page.windows, page.windows_slow, true)
                .0
                .starts_with("Windows is not answering")
        );
        page.note(Note::Windows(Err("busy".into())));
        assert!(!page.windows_slow);
        assert_eq!(page.windows_answered, 1);
        // The timer of a look that was answered comes later and is ignored.
        page.note(Note::WindowsSlow(1));
        assert!(!page.windows_slow);
        // A named instance never looks: its page says that Windows is left alone.
        page.windows_slow = true;
        page.refresh_form();
        let label = |page: &PageState| {
            let items = page.pages[0].items.iter();
            let mut rows = items.map(rows::Item::row);
            let about = [Some(RETRY_KEYS), Some(TAKEOVER_NAMED)];
            match rows.find(|row| about.contains(&row.id())) {
                Some(Row::Action { label, .. }) => label.clone(),
                _ => String::new(),
            }
        };
        assert!(label(&page).contains("changes nothing in Windows"));
        page.profile = true;
        page.refresh_form();
        assert_eq!(label(&page), "Windows is not answering");
        // What Windows holds as it is asked to has no row at all.
        assert!(rows::windows_text(Which::Takeover, &None, false, true).2);
    }

    /// A recording folder on a network share is refused when it is typed; a screenshot
    /// folder there is kept, since a screenshot is copied at once.
    #[test]
    fn a_recording_folder_on_a_network_share_is_refused() {
        let mut settings = Settings::default();
        let error = apply(
            &mut settings,
            RECORDINGS,
            Value::Text(r"\\server\share\Videos".into()),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), mdcap_library::NETWORK_FOLDER_REFUSED);
        assert_eq!(settings.folder_copy.recordings_folder, None);
        apply(
            &mut settings,
            SCREENSHOTS,
            Value::Text(r"\\server\share\Pictures".into()),
        )
        .unwrap();
        apply(&mut settings, RECORDINGS, Value::Text(r"C:\Videos".into())).unwrap();
    }

    #[test]
    fn a_list_of_limits_has_the_files_own_among_its_choices() {
        let own = Limits::new(45, 0, 1, DAY_MS);
        assert_eq!(rows::age_choices(45), [0, 30, 45, 90, 365]);
        let age = |index| rows::chosen(own, RETENTION_AGE, index);
        assert_eq!(age(1).unwrap(), Limits::new(30, 0, 1, DAY_MS));
        assert_eq!(age(2).unwrap(), own);
        assert!(age(5).is_err());
        let size = rows::chosen(own, RETENTION_SIZE, 1).unwrap();
        assert_eq!(size, Limits::new(45, 10 * GB, 1, DAY_MS));
        let unused = rows::chosen(own, RETENTION_UNUSED, 0).unwrap();
        assert_eq!(unused, Limits::new(45, 0, 0, DAY_MS));
    }

    /// Every edit names the fields it states, and those names are real settings.
    #[test]
    fn every_edit_names_fields_the_store_knows() {
        let dir = std::env::temp_dir().join(format!("mdcap-ui-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::new(&dir);
        for id in [
            TAKEOVER,
            STARTUP,
            AFTER,
            COPY,
            SCREENSHOTS,
            RECORDINGS,
            TEMPLATE,
            CLEANUP_OFF,
            PRESETS,
            RATE,
            SOUND,
            POINTER,
            EXCLUDE_PINS,
            RESTORE_PINS,
            updates::AT_START,
            COUNTDOWN,
            CODEC,
            KEEP_HDR,
            SILENT,
            THEME,
            BACKDROP,
            ADD_KEY,
        ] {
            let base = store.load().unwrap().baseline();
            store
                .edit(&base, edited_fields(id), |_| Ok(()))
                .unwrap_or_else(|error| panic!("{id}: {error}"));
        }
        let base = store.load().unwrap().baseline();
        store
            .edit(&base, super::super::cleanup::DECISION, |_| Ok(()))
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The page's "Keep off" writes the record that makes the setting decided.
    #[test]
    fn keep_off_turns_an_undecided_setting_into_a_decision() {
        let dir =
            std::env::temp_dir().join(format!("mdcap-ui-settings-keep-off-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::new(&dir);
        std::fs::write(store.path(), "version=1\ntheme=dark\n").unwrap();
        let loaded = store.load().unwrap();
        assert!(loaded.undecided_reason("folder_copy").is_some());
        for (id, value) in [
            (COPY, Value::Choice(2)),
            (TAKEOVER, Value::Bool(false)),
            (STARTUP, Value::Bool(false)),
        ] {
            let base = store.load().unwrap().baseline();
            store
                .edit(&base, edited_fields(id), |settings| {
                    apply(settings, id, value)
                })
                .unwrap();
        }
        let decided = store.load().unwrap();
        assert_eq!(decided.takeover(), Some(false));
        assert_eq!(decided.start_with_windows(), Some(false));
        assert_eq!(
            decided.folder_copy(false).unwrap().mode,
            FolderCopyMode::Off
        );
        assert_eq!(decided.settings.theme, Theme::Dark);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn scratch(name: &str) -> (Store, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("mdcap-ui-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (Store::new(&dir), dir)
    }

    /// Astra H8: the editor's export has a folder only from settings that were read and
    /// leave no doubt; while loading, and for a missing or damaged file, it has none.
    #[test]
    fn the_editor_gets_a_recording_folder_only_from_verified_settings() {
        let (store, dir) = scratch("export");
        let mut page = PageState::new();
        assert!(page.recording_export().is_err(), "still loading");
        std::fs::write(
            store.path(),
            "version=1\nfolder_copy=off\nrecordings_folder=E:\\Clips\nfilename_template={title}\n",
        )
        .unwrap();
        page.loaded(store.load());
        assert_eq!(
            page.recording_export().unwrap(),
            (Some(PathBuf::from(r"E:\Clips")), "{title}".to_owned())
        );
        for damaged in [
            "version=1\nversion=1\nfolder_copy=off\nrecordings_folder=E:\\Clips\n",
            "version=1\nrecordings_folder=E:\\Clips\n",
            "version=1\nfolder_copy=off\nrecordings_folder=relative\n",
            "version=1\nfolder_copy=off\nrecordings_foldr=E:\\Clips\n",
        ] {
            std::fs::write(store.path(), damaged).unwrap();
            page.loaded(store.load());
            assert!(page.recording_export().is_err(), "{damaged}");
        }
        std::fs::write(store.path(), "version=1\nfolder_copy=all\n").unwrap();
        page.loaded(store.load());
        assert_eq!(page.recording_export().unwrap().0, None);
        // The file disappears: the page keeps showing the last settings, and exports ask.
        std::fs::remove_file(store.path()).unwrap();
        page.loaded(store.load());
        assert!(page.recording_export().is_err());
        assert!(page.undecided.copy.is_some() && page.undecided.keys.is_some());
        assert_eq!(page.settings.folder_copy.mode, FolderCopyMode::All);
        page.loaded(Err(io::Error::other("unreadable")));
        assert!(page.recording_export().is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Astra M1: an edit made after the file disappeared is drafted against the file that
    /// was there, so the store refuses it instead of starting a new file.
    #[test]
    fn an_edit_after_the_file_disappeared_creates_nothing() {
        let (store, dir) = scratch("disappeared");
        std::fs::write(store.path(), "version=1\nfolder_copy=off\ntheme=light\n").unwrap();
        let mut page = PageState::new();
        page.loaded(store.load());
        std::fs::remove_file(store.path()).unwrap();
        page.loaded(store.load());
        assert_eq!(
            page.settings.theme,
            Theme::Light,
            "the last good value stays shown"
        );
        let base = page.base.clone().unwrap();
        let refused = store.edit(&base, edited_fields(THEME), |settings| {
            apply(settings, THEME, Value::Choice(1))
        });
        assert!(matches!(
            refused,
            Err(mdcap_settings::EditError::Disappeared)
        ));
        assert!(!store.path().exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Astra M2: a reply to an edit carries no snapshot, so however late it arrives it
    /// cannot put an older file on the page; a stale draft is refused with the newer value
    /// left in the file.
    #[test]
    fn a_late_edit_reply_installs_nothing_and_a_stale_draft_is_refused() {
        let (store, dir) = scratch("stale");
        std::fs::write(
            store.path(),
            "version=1\nrecordings_folder=D:\\one\ntheme=light\n",
        )
        .unwrap();
        let mut page = PageState::new();
        page.loaded(store.load());
        let drafted = page.base.clone().unwrap();
        // Another window saves a newer folder and theme; the page is told.
        store
            .update(|settings| {
                settings.folder_copy.recordings_folder = Some("D:\\two".into());
                settings.theme = Theme::Dark;
            })
            .unwrap();
        page.loaded(store.load());
        let shown = page.settings.clone();
        // The reply of an edit that was saved before that arrives only now.
        page.saving = true;
        page.edited(EditReply {
            id: BACKDROP,
            draft: None,
            result: Ok(page.base.clone().unwrap()),
        });
        assert_eq!(page.settings, shown);
        assert!(!page.saving);
        // The folder draft started from the older reading is refused.
        let refused = store.edit(&drafted, edited_fields(RECORDINGS), |settings| {
            apply(settings, RECORDINGS, Value::Text("D:\\mine".into()))
        });
        assert!(matches!(
            refused,
            Err(mdcap_settings::EditError::Changed("recordings_folder"))
        ));
        assert_eq!(
            store
                .load()
                .unwrap()
                .settings
                .folder_copy
                .recordings_folder
                .as_deref(),
            Some("D:\\two")
        );
        // A failed save keeps the draft's text on the page.
        page.draft.insert(RECORDINGS, ("D:\\mine".into(), drafted));
        page.saving = true;
        page.edited(EditReply {
            id: RECORDINGS,
            draft: Some("D:\\mine".into()),
            result: Err("recordings_folder was changed somewhere else.".into()),
        });
        assert_eq!(page.draft[&RECORDINGS].0, "D:\\mine");
        assert!(
            page.status
                .as_ref()
                .unwrap()
                .text
                .contains("changed somewhere else")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The page's first save creates the file; a second change made before the watch reads it
    /// is made against the file that save left, so it is not refused as "just created".
    #[test]
    fn a_second_change_right_after_the_first_save_is_not_refused() {
        let (store, dir) = scratch("first-save");
        let mut page = PageState::new();
        page.loaded(store.load());
        assert!(!page.base.as_ref().unwrap().present());
        let first = store
            .edit(
                page.base.as_ref().unwrap(),
                edited_fields(THEME),
                |settings| apply(settings, THEME, Value::Choice(0)),
            )
            .unwrap();
        page.saving = true;
        page.edited(EditReply {
            id: THEME,
            draft: None,
            result: Ok(first.baseline()),
        });
        let second = store.edit(
            page.base.as_ref().unwrap(),
            edited_fields(BACKDROP),
            |settings| apply(settings, BACKDROP, Value::Choice(1)),
        );
        assert!(second.is_ok(), "{second:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Astra M3: the page and the store validate against the same legacy-aware reading.
    #[test]
    fn keep_hdr_is_accepted_when_the_legacy_picker_file_supplies_the_codec() {
        let (_, dir) = scratch("legacy");
        std::fs::write(dir.join("record-choices.txt"), "codec=hevc\n").unwrap();
        let store = Store::new(dir.join("settings")).with_library(&dir);
        let mut page = PageState::new();
        page.loaded(store.load());
        assert_eq!(page.settings.recording.codec, Codec::Hevc);
        // The page's own check, then the store's, under its lock.
        apply(&mut page.settings.clone(), KEEP_HDR, Value::Bool(true)).unwrap();
        store
            .edit(
                &page.base.clone().unwrap(),
                edited_fields(KEEP_HDR),
                |settings| apply(settings, KEEP_HDR, Value::Bool(true)),
            )
            .unwrap();
        page.loaded(store.load());
        assert!(page.settings.recording.keep_hdr);
        assert_eq!(page.settings.recording.codec, Codec::Hevc);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Release scope: nothing "Not yet available".
    #[test]
    fn the_page_offers_nothing_outside_the_release_scope() {
        let (store, dir) = scratch("release-scope");
        let mut page = PageState::new();
        page.loaded(store.load());
        let items = page.pages.iter().flat_map(|page| &page.items);
        let ids: Vec<u32> = items.filter_map(rows::Item::id).collect();
        for hidden in [
            // Cleaning is not on, so there is nothing to say of it.
            RETENTION_UNUSED,
            CLEANUP_STATUS,
            CLEANUP_OFF,
            CONFIRM_CLOCK,
            CLEANUP_HELD,
            101,
            102,
            103,
            106,
            108,
        ] {
            assert!(!ids.contains(&hidden), "row {hidden} is offered");
        }
        for offered in [
            RATE,
            PRESETS,
            CODEC,
            KEEP_HDR,
            COPY,
            RETENTION_AGE,
            RETENTION_SIZE,
            CLEAN_NOW,
            EXCLUDE_PINS,
            RESTORE_PINS,
            updates::CHECK,
            updates::AT_START,
            OPEN_FILE,
        ] {
            assert!(ids.contains(&offered), "row {offered} is left off");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_two_pin_switches_change_their_own_setting() {
        let mut settings = Settings::default();
        assert!(settings.exclude_pins && !settings.restore_pins);
        apply(&mut settings, EXCLUDE_PINS, Value::Bool(false)).unwrap();
        assert!(!settings.exclude_pins && !settings.restore_pins);
        apply(&mut settings, RESTORE_PINS, Value::Bool(true)).unwrap();
        assert!(!settings.exclude_pins && settings.restore_pins);
    }

    #[test]
    fn the_updates_page_is_shown_when_it_is_asked_for() {
        let mut page = PageState::new();
        assert_eq!(page.ui.page, PageId::Keys);
        page.show_updates();
        assert_eq!(page.ui.page, PageId::Updates);
        assert!(page.has_row(updates::CHECK));
        // Its rows change under it without moving the page.
        page.refresh_form();
        assert_eq!(page.ui.page, PageId::Updates);
    }

    /// "Keep off" and the switch write the record that decides about the check at start.
    #[test]
    fn the_check_at_start_is_decided_by_its_own_record() {
        let (store, dir) = scratch("update-check");
        std::fs::write(store.path(), "version=1\n").unwrap();
        for on in [false, true, false] {
            let base = store.load().unwrap().baseline();
            store
                .edit(&base, edited_fields(updates::AT_START), |settings| {
                    apply(settings, updates::AT_START, Value::Bool(on))
                })
                .unwrap();
            assert_eq!(store.load().unwrap().check_updates_at_start(), Some(on));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The page says which of the three outside-reaching settings the file does not decide.
    #[test]
    fn undecided_settings_get_a_keep_off_row_and_decided_ones_do_not() {
        let (store, dir) = scratch("undecided");
        std::fs::write(store.path(), "version=1\nfolder_copy=all\n").unwrap();
        let mut page = PageState::new();
        page.loaded(store.load());
        assert_eq!(page.undecided.copy, None);
        assert!(page.undecided.keys.is_some() && page.undecided.startup.is_some());
        let has = |page: &PageState, id: u32| {
            let mut items = page.pages.iter().flat_map(|page| &page.items);
            items.any(|item| item.id() == Some(id))
        };
        assert!(!has(&page, KEEP_COPY_OFF));
        assert!(has(&page, KEEP_KEYS_OFF) && has(&page, KEEP_STARTUP_OFF));
        std::fs::write(
            store.path(),
            "version=1\nfolder_copy=all\nwindows_key_takeover=false\nstart_with_windows=true\n",
        )
        .unwrap();
        page.loaded(store.load());
        assert!(!has(&page, KEEP_KEYS_OFF) && !has(&page, KEEP_STARTUP_OFF));
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn row(page: &PageState, id: u32) -> Option<&rows::Item> {
        let mut items = page.pages.iter().flat_map(|page| &page.items);
        items.find(|item| item.id() == Some(id))
    }

    /// What a list shows as chosen.
    fn chosen(page: &PageState, id: u32) -> String {
        match row(page, id).unwrap().row() {
            Row::Choice { options, value, .. } => options[*value].clone(),
            _ => panic!("{id} is no list"),
        }
    }

    fn question(limits: Limits) -> super::super::cleanup::Question {
        super::super::cleanup::Question {
            limits,
            text: "Clean?".into(),
        }
    }

    /// Chooses a limit as the page does, up to the question, and answers yes to it.
    fn choose_and_accept(page: &mut PageState, store: &Store, id: u32, index: usize) -> Limits {
        page.choose_limit(id, index);
        let limits = page.cleanup.asking.as_ref().expect("a question").limits;
        assert!(page.cleanup.busy && page.status.is_some());
        let (asked, _) = page.take_question(question(limits)).unwrap();
        assert!(page.status.is_none() && page.cleanup.busy);
        decide(store, &asked.base, asked.limits, true).unwrap();
        page.note(Note::Cleanup(CleanupNote::Answered(None)));
        page.loaded(store.load());
        limits
    }

    /// What a decision on the page saves.
    fn decide(
        store: &Store,
        base: &Baseline,
        limits: Limits,
        on: bool,
    ) -> Result<Loaded, mdcap_settings::EditError> {
        store.edit(base, super::super::cleanup::DECISION, |settings| {
            super::super::cleanup::decide(settings, limits, on);
            Ok(())
        })
    }

    /// An installation nobody decided about, an upgrade with limits in its file and one that is
    /// off all show "Never" and "No limit" and clean nothing. A chosen limit is asked about by
    /// itself: the limits the file still held do not come with it.
    #[test]
    fn a_chosen_limit_is_asked_about_alone_and_a_yes_saves_the_decision_with_it() {
        let (store, dir) = scratch("cleanup-decision");
        for old in [
            "version=1\nfolder_copy=all\n",
            "version=1\nretention_days=30\nretention_bytes=5000000000\nretention_unused_days=1\n",
            "version=1\nlibrary_cleanup=false\nretention_days=30\nretention_bytes=5000000000\n\
             retention_unused_days=1\n",
            // Damaged limits are written over by the ones the question names.
            "version=1\nretention_days=ten\nretention_bytes=5000000000\nretention_unused_days=1\n",
        ] {
            std::fs::write(store.path(), old).unwrap();
            let mut page = PageState::new();
            page.root = Some(dir.clone());
            page.loaded(store.load());
            assert_eq!(chosen(&page, RETENTION_AGE), "Never");
            assert_eq!(chosen(&page, RETENTION_SIZE), "No limit");
            assert_eq!(page.cleaning(), None);
            assert!(row(&page, CLEAN_NOW).unwrap().is_disabled());
            assert!(row(&page, RETENTION_UNUSED).is_none());
            // A stop of some earlier cleaning is no notice while there is no decision.
            page.cleanup.status = Some(Ok(Some(stopped())));
            assert_eq!(page.cleanup_paused(), None);

            let limits = choose_and_accept(&mut page, &store, RETENTION_AGE, 2);
            assert_eq!(limits, Limits::new(90, 0, 1, DAY_MS), "{old}");
            assert_eq!(store.cleanup().unwrap(), Decision::On(limits));
            assert_eq!(page.cleaning(), Some(limits));
            assert_eq!(chosen(&page, RETENTION_AGE), "90 days");
            assert_eq!(chosen(&page, RETENTION_SIZE), "No limit");
            assert!(!row(&page, CLEAN_NOW).unwrap().is_disabled());
            assert!(row(&page, CLEANUP_STATUS).is_some() && row(&page, CLEANUP_OFF).is_none());
            assert!(page.cleanup_paused().unwrap().contains("the journal"));

            // A limit that goes missing suspends it, visibly, and never becomes the default.
            let whole = std::fs::read_to_string(store.path()).unwrap();
            let cut: String = whole
                .lines()
                .filter(|line| !line.starts_with("retention_days"))
                .map(|line| format!("{line}\n"))
                .collect();
            std::fs::write(store.path(), cut).unwrap();
            page.loaded(store.load());
            assert_eq!(page.cleaning(), None);
            assert!(row(&page, CLEAN_NOW).unwrap().is_disabled());
            assert!(row(&page, CLEANUP_OFF).is_some());
            assert!(page.cleanup_paused().unwrap().contains("retention_days"));
            std::fs::write(store.path(), whole).unwrap();
            page.loaded(store.load());

            // A tighter limit is asked about again, and it takes both limits.
            let both = choose_and_accept(&mut page, &store, RETENTION_SIZE, 1);
            assert_eq!(both, Limits::new(90, 10 * GB, 1, DAY_MS));
            assert_eq!(store.cleanup().unwrap(), Decision::On(both));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Without a window behind it the page cannot save, so an edit that needs no question is
    /// told from one that does by whether anything is asked.
    #[test]
    fn a_looser_limit_and_the_end_of_cleaning_need_no_question() {
        let (store, dir) = scratch("cleanup-looser");
        let text = "version=1\nlibrary_cleanup=true\nretention_days=90\nretention_bytes=0\n\
                    retention_unused_days=1\n";
        std::fs::write(store.path(), text).unwrap();
        let mut page = PageState::new();
        page.root = Some(dir.clone());
        page.loaded(store.load());
        for (index, asked) in [(0, false), (1, true), (2, false), (3, false)] {
            page.choose_limit(RETENTION_AGE, index);
            assert_eq!(page.cleanup.asking.is_some(), asked, "choice {index}");
            page.drop_question();
        }
        page.choose_limit(RETENTION_UNUSED, 0);
        assert!(page.cleanup.asking.is_none());
        // The end: off, and no limit left behind that a later choice would bring along.
        let base = page.base.clone().unwrap();
        decide(&store, &base, Limits::new(0, 0, 1, DAY_MS), false).unwrap();
        page.loaded(store.load());
        assert_eq!(store.cleanup().unwrap(), Decision::Off);
        assert_eq!(page.cleaning(), None);
        assert_eq!(chosen(&page, RETENTION_AGE), "Never");

        // Limits written by hand that clean only cancelled screenshots can be ended too, and
        // the row's own edit can do nothing but that.
        std::fs::write(store.path(), text.replace("=90", "=0")).unwrap();
        page.loaded(store.load());
        assert!(page.cleaning().is_some() && row(&page, CLEANUP_OFF).is_some());
        assert!(apply(&mut page.settings.clone(), CLEANUP_OFF, Value::Bool(true)).is_err());
        store
            .edit(
                page.base.as_ref().unwrap(),
                edited_fields(CLEANUP_OFF),
                |settings| apply(settings, CLEANUP_OFF, Value::Bool(false)),
            )
            .unwrap();
        page.loaded(store.load());
        assert_eq!(page.cleaning(), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The question is about the limits as they were when one was chosen: if the file changed
    /// since, the yes is refused.
    #[test]
    fn a_yes_after_the_file_changed_is_not_saved() {
        let (store, dir) = scratch("cleanup-stale");
        std::fs::write(
            store.path(),
            "version=1\nretention_days=3650\nretention_bytes=0\nretention_unused_days=0\n",
        )
        .unwrap();
        let asked = store.load().unwrap().baseline();
        store
            .update(|settings| settings.retention.max_age_days = 1)
            .unwrap();
        let refused = decide(&store, &asked, Limits::new(3650, 0, 0, DAY_MS), true);
        assert!(matches!(
            refused,
            Err(mdcap_settings::EditError::Changed("retention_days"))
        ));
        assert!(matches!(store.cleanup().unwrap(), Decision::Undecided(_)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A limit the file damaged or lost holds the cleaning back. It is not repaired by the way:
    /// the next question names what the page shows for it, and a yes writes that and no more.
    #[test]
    fn a_damaged_limit_is_settled_only_by_a_question_that_names_every_limit() {
        let (store, dir) = scratch("cleanup-damaged");
        let whole = "version=1\nlibrary_cleanup=true\nretention_days=365\nretention_bytes=0\n\
                     retention_unused_days=1\n";
        let damaged = whole.replace("365", "ten");
        for (text, seen, age) in [
            // What the page knew before is what it goes on showing.
            (&damaged, true, 365),
            (&whole.replace("retention_days=365\n", ""), false, 0),
            // On a first reading there is no limit to show, and none is invented.
            (&damaged, false, 0),
        ] {
            let mut page = PageState::new();
            page.root = Some(dir.clone());
            if seen {
                std::fs::write(store.path(), whole).unwrap();
                page.loaded(store.load());
            }
            std::fs::write(store.path(), text).unwrap();
            page.loaded(store.load());
            assert_eq!(page.settings.retention.max_age_days, age);
            assert_eq!(page.cleaning(), None);
            assert!(page.cleanup_paused().unwrap().contains("retention_days"));

            // Another setting leaves the doubt where it is.
            store
                .edit(page.base.as_ref().unwrap(), edited_fields(THEME), |s| {
                    apply(s, THEME, Value::Choice(1))
                })
                .unwrap();
            assert!(matches!(store.cleanup().unwrap(), Decision::Doubt(_)));
            page.loaded(store.load());

            let named = Limits::new(age, 10 * GB, 1, DAY_MS);
            page.choose_limit(RETENTION_SIZE, 1);
            // A count made for other limits is no question about these.
            let other = question(Limits::new(1, 10 * GB, 1, DAY_MS));
            assert!(page.take_question(other).is_none() && page.cleanup.busy);
            let (asked, _) = page.take_question(question(named)).unwrap();
            decide(&store, &asked.base, asked.limits, true).unwrap();
            assert_eq!(store.cleanup().unwrap(), Decision::On(named));
            page.note(Note::Cleanup(CleanupNote::Answered(None)));

            // "Off" states only that, and what is damaged stays for the user to see.
            std::fs::write(store.path(), &damaged).unwrap();
            page.loaded(store.load());
            store
                .edit(
                    page.base.as_ref().unwrap(),
                    edited_fields(CLEANUP_OFF),
                    |settings| apply(settings, CLEANUP_OFF, Value::Bool(false)),
                )
                .unwrap();
            assert_eq!(store.cleanup().unwrap(), Decision::Off);
            let left = std::fs::read_to_string(store.path()).unwrap();
            assert!(left.contains("retention_days=ten"), "{left}");
        }

        // The limit the page shows for a damaged one is asked about when it is chosen again.
        std::fs::write(store.path(), whole).unwrap();
        let mut page = PageState::new();
        page.root = Some(dir.clone());
        page.loaded(store.load());
        page.choose_limit(RETENTION_AGE, 3);
        assert!(page.cleanup.asking.is_none(), "nothing changed");
        std::fs::write(store.path(), &damaged).unwrap();
        page.loaded(store.load());
        let limits = choose_and_accept(&mut page, &store, RETENTION_AGE, 3);
        assert_eq!(store.cleanup().unwrap(), Decision::On(limits));
        assert_eq!(limits.max_age_days, 365);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The count can take seconds: it is shown, and a page closed meanwhile asks nothing.
    #[test]
    fn a_question_is_counted_visibly_and_dropped_when_the_page_closes() {
        let (store, dir) = scratch("cleanup-counting");
        let mut page = PageState::new();
        page.root = Some(dir.clone());
        page.choose_limit(RETENTION_AGE, 1);
        assert!(page.cleanup.asking.is_none(), "before the first reading");
        std::fs::write(store.path(), "version=1\n").unwrap();
        page.loaded(store.load());
        page.shown = true;
        page.choose_limit(RETENTION_AGE, 1);
        let said = page.status.as_ref().unwrap();
        assert!(said.text.contains("Counting") && said.row == Some(RETENTION_AGE));
        // Until the answer the list shows what is saved, and takes no second choice.
        assert_eq!(chosen(&page, RETENTION_AGE), "Never");
        assert!(row(&page, RETENTION_SIZE).unwrap().is_disabled());
        let limits = page.cleanup.asking.as_ref().unwrap().limits;
        page.close();
        assert!(!page.shown && !page.cleanup.busy && page.status.is_none());
        assert!(page.take_question(question(limits)).is_none());

        // Turned on elsewhere meanwhile: another question than the one that was counted.
        page.choose_limit(RETENTION_AGE, 1);
        let base = page.base.clone().unwrap();
        decide(&store, &base, Limits::new(365, 0, 1, DAY_MS), true).unwrap();
        page.loaded(store.load());
        assert!(page.take_question(question(limits)).is_none());
        assert!(!page.cleanup.busy);
        let said = page.status.as_ref().unwrap();
        assert!(said.text.contains("changed") && said.tone == ChipTone::Error);

        // Undisturbed, it is asked once, and stays busy until the answer.
        page.choose_limit(RETENTION_AGE, 1);
        assert!(page.take_question(question(limits)).is_some());
        assert!(page.status.is_none() && page.cleanup.busy);
        assert!(page.take_question(question(limits)).is_none());
        page.note(Note::Cleanup(CleanupNote::Answered(None)));
        assert!(!page.cleanup.busy);

        // The file is gone: what is shown is only a memory of it.
        std::fs::remove_file(store.path()).unwrap();
        page.loaded(store.load());
        page.choose_limit(RETENTION_AGE, 1);
        assert!(page.cleanup.asking.is_none() && !page.cleanup.busy);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn stopped() -> retention::Status {
        retention::Status {
            time_ms: 0,
            outcome: retention::Outcome::Uncertain,
            reason: "the journal is damaged".into(),
            deleted: 0,
            kept: 0,
            unmanaged: 0,
            unmanaged_bytes: 0,
            orphans: 0,
            still_over: false,
            low_disk: false,
            clock: false,
            deferred: 0,
            deferred_since_ms: 0,
            held: 0,
            held_captures: Vec::new(),
        }
    }

    #[test]
    fn a_paused_cleanup_and_repeated_deferral_are_said() {
        let status = |outcome, reason: &str, deferred| retention::Status {
            time_ms: 0,
            outcome,
            reason: reason.into(),
            deleted: 2,
            kept: 0,
            unmanaged: 0,
            unmanaged_bytes: 0,
            orphans: 0,
            still_over: false,
            low_disk: false,
            clock: false,
            deferred,
            deferred_since_ms: 0,
            held: 0,
            held_captures: Vec::new(),
        };
        assert_eq!(
            cleanup_text(&status(
                retention::Outcome::Uncertain,
                "the journal is damaged",
                0
            )),
            "Cleanup paused: the journal is damaged"
        );
        assert!(
            cleanup_text(&status(retention::Outcome::Waiting, "first pass", 0))
                .starts_with("Cleanup is waiting")
        );
        let deferred = cleanup_text(&status(retention::Outcome::Done, "", 3));
        assert!(deferred.contains("2 captures removed"), "{deferred}");
        assert!(
            deferred.contains("made way for other work 3 times"),
            "{deferred}"
        );
    }
}
