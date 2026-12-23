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
//! - **Nothing here waits on the window's thread**: reads, saves, registry work and cleanup
//!   run on workers and come back as messages.

use mdcap_model::ids::CaptureId;
use std::{
    io,
    path::{Path, PathBuf},
};

use mdcap_library::retention;
use mdcap_model::{
    keytable::{KeyTable, Mode, Problem},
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
    a11y::{
        self,
        accesskit::{Node, NodeId, Role},
    },
    gfx::{Painter, Rect},
    host::{Button, Cx, Event, Proxy},
    keys::{KeyName, Mods},
    settings::{
        Outcome, Row, Value,
        pages::{Form, Item, Page},
    },
};

use mdcap::{
    owned::State,
    sys::{Profile, SetReport, Which},
};

use super::{
    Msg,
    updates::{self, Updates},
};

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
const NEW_KEY: u32 = 18;
const RETRY_KEYS: u32 = 20;
const RETRY_STARTUP: u32 = 21;
const CAPTURE_KEY: u32 = 22;
/// "Keep off" for a safety setting the file does not decide.
const KEEP_COPY_OFF: u32 = 30;
const KEEP_KEYS_OFF: u32 = 31;
const KEEP_STARTUP_OFF: u32 = 32;
/// The user's answers to a registry value changed outside mdcap.
const KEYS_KEEP_WINDOWS: u32 = 33;
const KEYS_TAKE_AGAIN: u32 = 34;
const STARTUP_KEEP_WINDOWS: u32 = 35;
const STARTUP_ON_AGAIN: u32 = 36;
const KEEP_CLEANUP_OFF: u32 = 37;
const CLEANUP: u32 = 38;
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
const CLEANUP_FORECAST: u32 = 309;
const KEY_FIRST: u32 = 1000;
const REMOVE_FIRST: u32 = 100_000;

const GB: u64 = 1_000_000_000;

/// What the page knows of the settings that act outside the library or delete from it: for
/// each, why the
/// file does not decide it, or `None` when it does.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Undecided {
    copy: Option<String>,
    keys: Option<String>,
    startup: Option<String>,
    cleanup: Option<String>,
}

/// The library's cleanup as the page shows it.
#[derive(Default)]
struct Cleanup {
    /// The user's decision, as the file states it. `None` until first read.
    decision: Option<Decision>,
    /// The limits a question may name, or why there are none: the file's own, not an earlier
    /// value the page keeps showing for a damaged one. `None` until first read.
    limits: Option<Result<Limits, String>>,
    /// The question being counted: the reading it is made from, and the limits it will name.
    asking: Option<(Baseline, Limits)>,
    /// What these limits would delete now, counted while cleanup is not on. `None` until
    /// counted.
    preview: Option<(Limits, Result<retention::Preview, String>)>,
    /// The cleaner's last status, or why it cannot be read. `None` until first read.
    status: Option<Result<Option<retention::Status>, String>>,
    /// The bytes under the library, when counted.
    bytes: Option<u64>,
    /// A question about cleanup, "Clean now" or the clock confirmation is running.
    busy: bool,
    /// What the last "Clean now" said.
    said: String,
}

impl Cleanup {
    fn limits(&self) -> Result<Limits, &str> {
        match &self.limits {
            None => Err("the settings are still being read"),
            Some(limits) => limits.as_ref().copied().map_err(String::as_str),
        }
    }
}

/// Recordings whose folder copy no retry will make, as the page shows them.
#[derive(Default)]
struct Stuck {
    /// The list, or why it cannot be read. `None` until first read.
    list: Option<Result<Vec<mdcap_library::StuckCopy>, String>>,
    /// "Copy now" is running.
    busy: bool,
    /// What the last "Copy now" said.
    said: String,
}

pub(super) struct PageState {
    form: Form,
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
    status: String,
    warnings: String,
    present: bool,
    saving: bool,
    /// Text being edited: the text, and the reading it was started from.
    draft: std::collections::BTreeMap<u32, (String, Baseline)>,
    profile: bool,
    capturing: bool,
    proxy: Option<Proxy<Msg>>,
    windows: Option<Result<Profile, String>>,
    /// Looks at the Windows settings asked for and answered: a look that is not answered
    /// after [`mdcap::sys::WINDOWS_STUCK`] means Windows is not answering.
    windows_asked: std::cell::Cell<u64>,
    windows_answered: u64,
    windows_slow: bool,
    cleanup: Cleanup,
    stuck: Stuck,
    /// The updater: its page, and the bar the window can show.
    pub(super) updates: Updates,
    /// "Choose folder" was pressed: the window asks for a folder (it owns the dialog's
    /// parent) and hands it to [`PageState::copy_stuck`].
    pub(super) choose_folder: bool,
    status_bounds: Rect,
    watch: Option<Watch>,
    new_key: String,
    hotkeys: Vec<(String, String)>,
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
/// What the codecs differ in, without a promise about this PC: the recorder finds out.
const CODEC_HELP: &str =
    "H.264 plays anywhere. AV1 and HEVC may need a Windows video extension to play.";
const HDR_HELP: &str = "For a display in HDR mode. A followed window is recorded in SDR.";
const NOT_DECIDED: &str = "Not decided yet";

fn unavailable(id: u32, label: &str, value: &str) -> Item {
    Item::new(Row::text(id, label, value)).disabled(UNAVAILABLE)
}

/// The row that says a safety setting is not decided, with the button that decides "off".
pub(super) fn keep_off(id: u32, what: &str, why: &str) -> Item {
    Item::new(Row::action(
        id,
        format!("{NOT_DECIDED}: {what} ({why}). Nothing happens until you choose."),
        "Keep off",
    ))
    .stacked()
}

/// What the page says about one of the two things in Windows.
fn windows_text(
    which: Which,
    windows: &Option<Result<Profile, String>>,
    slow: bool,
    profile: bool,
) -> String {
    if !profile {
        return "A named instance changes nothing in Windows.".into();
    }
    if slow {
        return "Windows is not answering. A change you make waits until it does.".into();
    }
    match windows {
        None => "Checking the registry\u{2026}".into(),
        Some(Err(why)) => format!("Not verified: {why}"),
        Some(Ok(state)) => report(which, state).text(which),
    }
}

/// What is wrong with a hotkey row whose preset is not in the list.
fn missing_preset(mode: &Mode, list: &[Preset]) -> Option<String> {
    match mode {
        Mode::Preset(name) if presets::by_name(list, name).is_none() => {
            Some(format!("No size preset is called \"{name}\"."))
        }
        _ => None,
    }
}

fn report(which: Which, profile: &Profile) -> &SetReport {
    match which {
        Which::Takeover => &profile.takeover,
        Which::Startup => &profile.startup,
    }
}

fn conflict(which: Which, windows: &Option<Result<Profile, String>>) -> bool {
    matches!(windows, Some(Ok(profile)) if matches!(report(which, profile).state, Ok(State::Conflict(_))))
}

/// The captures an interrupted drawing save holds back from cleanup, each with the file
/// that holds it; `None` when there are none.
fn held_text(status: &retention::Status) -> Option<(String, String)> {
    const SHOWN: usize = 3;
    if status.held == 0 {
        return None;
    }
    let label = format!(
        "Held: interrupted drawing save ({} capture{})",
        status.held,
        if status.held == 1 { "" } else { "s" }
    );
    let mut value = status
        .held_captures
        .iter()
        .take(SHOWN)
        .map(|held| format!("{} ({})", held.id, held.file))
        .collect::<Vec<_>>()
        .join(", ");
    let more = status
        .held
        .saturating_sub(SHOWN.min(status.held_captures.len()) as u64);
    if more != 0 {
        value.push_str(&format!(" and {more} more"));
    }
    Some((label, value))
}

fn cleanup_rows(cleanup: &Cleanup) -> Vec<Item> {
    let mut rows = Vec::new();
    let mut size = match cleanup.bytes {
        Some(bytes) => format!("Library size: {:.2} GB", bytes as f64 / GB as f64),
        None => "Library size: counting\u{2026}".into(),
    };
    let on = matches!(cleanup.decision, Some(Decision::On(_)));
    if !matches!(cleanup.decision, Some(Decision::On(_) | Decision::Doubt(_))) {
        let limits = cleanup.limits();
        let counted = cleanup
            .preview
            .as_ref()
            .filter(|(counted, _)| limits == Ok(*counted))
            .map(|(_, preview)| preview);
        rows.push(
            Item::new(Row::action(
                CLEANUP_FORECAST,
                super::cleanup::forecast(limits, counted),
                "Count again",
            ))
            .stacked(),
        );
        rows.push(
            Item::new(Row::action(CLEAN_NOW, size, "Clean now"))
                .stacked()
                .disabled("Turn on cleanup first"),
        );
        return rows;
    }
    let mut clock = false;
    let mut held = None;
    let held_back = cleanup
        .decision
        .as_ref()
        .and_then(super::cleanup::held_back);
    let state = match &cleanup.status {
        _ if held_back.is_some() => held_back.unwrap_or_default(),
        None => "Cleanup: reading its status\u{2026}".to_owned(),
        Some(Err(why)) => format!("Cleanup status cannot be read: {why}"),
        Some(Ok(None)) => "Cleanup has not run yet.".to_owned(),
        Some(Ok(Some(status))) => {
            if status.unmanaged != 0 {
                size.push_str(&format!(
                    ". Not managed by cleanup: {} captures, {:.2} GB",
                    status.unmanaged,
                    status.unmanaged_bytes as f64 / GB as f64
                ));
            }
            if status.orphans != 0 {
                size.push_str(&format!(
                    ". {} folders of deleted captures are still on disk",
                    status.orphans
                ));
            }
            clock = status.outcome == retention::Outcome::Uncertain && status.clock;
            held = held_text(status);
            cleanup_text(status)
        }
    };
    rows.push(Item::new(Row::action(CLEANUP_STATUS, state, "Refresh")).stacked());
    if let Some((label, value)) = held {
        rows.push(Item::new(Row::text(CLEANUP_HELD, label, value)).stacked());
    }
    if clock {
        rows.push(
            Item::new(Row::action(
                CONFIRM_CLOCK,
                "If the date and time of this computer are right, confirm them.",
                "The clock is right",
            ))
            .stacked(),
        );
    }
    let clean = Item::new(Row::action(
        CLEAN_NOW,
        if cleanup.said.is_empty() {
            size
        } else {
            format!("{size}. {}", cleanup.said)
        },
        "Clean now",
    ))
    .stacked();
    rows.push(if cleanup.busy {
        clean.disabled("Cleanup is running")
    } else if !on {
        clean.disabled("The settings need repair")
    } else {
        clean
    });
    rows
}

/// The recordings whose folder copy waits for the user, with "Copy now" and "Choose
/// folder". Nothing is shown while there are none.
fn stuck_rows(stuck: &Stuck, folder: &Result<PathBuf, String>) -> Vec<Item> {
    const SHOWN: usize = 3;
    let list = match &stuck.list {
        None => return Vec::new(),
        Some(Ok(list)) if list.is_empty() => {
            return if stuck.said.is_empty() {
                Vec::new()
            } else {
                vec![Item::new(Row::text(STUCK_STATUS, "Folder copies", &stuck.said)).stacked()]
            };
        }
        Some(Err(why)) => {
            return vec![
                Item::new(Row::action(
                    STUCK_STATUS,
                    format!("Recordings that still owe a folder copy can't be listed: {why}"),
                    "Refresh",
                ))
                .stacked(),
            ];
        }
        Some(Ok(list)) => list,
    };
    let mut text = format!(
        "{} still owe{} a folder copy: ",
        plural(list.len(), "recording"),
        if list.len() == 1 { "s" } else { "" }
    );
    text.push_str(
        &list
            .iter()
            .take(SHOWN)
            .map(|stuck| format!("{} ({})", stuck.id, stuck.reason.text()))
            .collect::<Vec<_>>()
            .join("; "),
    );
    if list.len() > SHOWN {
        text.push_str(&format!("; and {} more", list.len() - SHOWN));
    }
    text.push_str(
        ". A folder that comes back (a drive plugged in again) gets its copy then; otherwise \
         nothing is copied until you choose.",
    );
    if !stuck.said.is_empty() {
        text.push_str(&format!(" {}", stuck.said));
    }
    let busy = |item: Item| {
        if stuck.busy {
            item.disabled("Copying")
        } else {
            item
        }
    };
    let copy_now = match folder {
        Ok(folder) => busy(Item::new(Row::action(
            STUCK_COPY_NOW,
            format!("Copy them to {}", folder.display()),
            "Copy now",
        ))),
        Err(why) => {
            Item::new(Row::action(STUCK_COPY_NOW, "Copy them now", "Copy now")).disabled(why)
        }
    };
    let choose = Item::new(Row::action(
        STUCK_CHOOSE,
        "Or copy them to another folder",
        "Choose folder\u{2026}",
    ));
    // The name template comes from the same settings, so another folder needs them too.
    let choose = match folder {
        Ok(_) => busy(choose),
        Err(why) => choose.disabled(why),
    };
    vec![
        Item::new(Row::action(STUCK_STATUS, text, "Refresh")).stacked(),
        copy_now.stacked(),
        choose.stacked(),
    ]
}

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

struct View<'a> {
    s: &'a Settings,
    undecided: &'a Undecided,
    new_key: &'a str,
    hotkeys: &'a [(String, String)],
    windows: &'a Option<Result<Profile, String>>,
    windows_slow: bool,
    profile: bool,
    cleanup: &'a Cleanup,
    stuck: &'a Stuck,
    updates: &'a Updates,
    /// Where "Copy now" copies, or why it can't.
    copy_folder: Result<PathBuf, String>,
}

fn pages(view: &View<'_>) -> Vec<Page> {
    use FolderCopyMode::{All, Explicit, Off};
    let s = view.s;
    let item = Item::new;
    let mut keys = vec![item(
        Row::toggle(
            TAKEOVER,
            "Use the Windows capture keys",
            s.windows_key_takeover,
        )
        .help("When enabled, Win+S Search and Win+R Run are disabled after Explorer restarts."),
    )];
    if let Some(why) = &view.undecided.keys {
        keys.push(keep_off(KEEP_KEYS_OFF, "the Windows capture keys", why));
    }
    keys.push(
        item(Row::action(
            RETRY_KEYS,
            windows_text(
                Which::Takeover,
                view.windows,
                view.windows_slow,
                view.profile,
            ),
            "Check again",
        ))
        .stacked(),
    );
    if conflict(Which::Takeover, view.windows) {
        keys.push(item(Row::action(
            KEYS_KEEP_WINDOWS,
            "Leave those values as Windows has them and give the rest back",
            "Keep the Windows values",
        )));
        keys.push(item(Row::action(
            KEYS_TAKE_AGAIN,
            "Set the values for mdcap again",
            "Take the keys again",
        )));
    }
    keys.push(item(Row::action(
        RESTORE,
        "Windows Search, Run and Snipping Tool keys",
        "Restore Windows keys",
    )));
    for (index, row) in s.keys.rows().iter().enumerate() {
        let Ok(index) = u32::try_from(index) else {
            break;
        };
        let text = row.to_text();
        let status = view
            .hotkeys
            .iter()
            .find_map(|(key, status)| (key == &text).then_some(status.as_str()))
            .unwrap_or("");
        let status = missing_preset(&row.mode, &s.presets).unwrap_or_else(|| status.into());
        keys.push(
            item(Row::text(KEY_FIRST + index, format!("Hotkey {}", index + 1), text).help(status))
                .stacked()
                .button(REMOVE_FIRST + index, "Remove", true),
        );
    }
    keys.push(item(Row::action(
        CAPTURE_KEY,
        "Capture a chord for the new hotkey",
        "Capture key",
    )));
    keys.push(
        item(
            Row::text(NEW_KEY, "New hotkey", view.new_key)
                .help("Enter a row such as Ctrl+Shift+F8 = window, quiet."),
        )
        .stacked()
        .button(ADD_KEY, "Add", true),
    );

    let mut library = vec![item(Row::choice(
        COPY,
        "Folder copy",
        &["All captures", "Explicit saves only", "Off"],
        match s.folder_copy.mode {
            All => 0,
            Explicit => 1,
            Off => 2,
        },
    ))];
    if let Some(why) = &view.undecided.copy {
        library.push(keep_off(KEEP_COPY_OFF, "the folder copy", why));
    }
    library.extend([
        item(
            Row::text(
                SCREENSHOTS,
                "Screenshot folder",
                s.folder_copy.screenshots_folder.as_deref().unwrap_or(""),
            )
            .placeholder(r"Pictures\Screenshots"),
        ),
        item(
            Row::text(
                RECORDINGS,
                "Recording folder",
                s.folder_copy.recordings_folder.as_deref().unwrap_or(""),
            )
            .placeholder(r"Videos\Screen Recordings"),
        ),
        item(
            Row::text(
                TEMPLATE,
                "File name template",
                &s.folder_copy.filename_template,
            )
            .help("{yyyy} {MM} {dd} {HH} {mm} {ss} {program} {title} {w} {h} {n}"),
        )
        .stacked(),
    ]);
    library.push(item(Row::toggle(
        CLEANUP,
        "Delete old captures automatically",
        matches!(
            view.cleanup.decision,
            Some(Decision::On(_) | Decision::Doubt(_))
        ),
    )));
    if let Some(why) = &view.undecided.cleanup {
        // The other safety settings say it the same way: undecided is off.
        library.push(keep_off(KEEP_CLEANUP_OFF, "deleting old captures", why));
    }
    library.extend([
        item(
            Row::text(
                RETENTION_AGE,
                "Delete captures older than (days)",
                s.retention.max_age_days.to_string(),
            )
            .help("0 keeps captures however old. Starred captures are never cleaned."),
        ),
        item(
            Row::text(
                RETENTION_SIZE,
                "Library size limit (GB)",
                super::cleanup::size_limit(s.retention.max_bytes),
            )
            .help(super::cleanup::size_help()),
        ),
        item(
            Row::text(
                RETENTION_UNUSED,
                "Delete cancelled screenshots after (days)",
                s.retention.unused_age_days.to_string(),
            )
            .help("Only a screenshot you cancelled yourself. 0 treats it like any other."),
        ),
    ]);
    library.extend(cleanup_rows(view.cleanup));
    library.extend(stuck_rows(view.stuck, &view.copy_folder));
    library.extend([
        item(
            Row::toggle(EXCLUDE_PINS, "Exclude pins from captures", s.exclude_pins)
                .help("Screenshots and recordings show what is under a pin."),
        ),
        item(
            Row::toggle(RESTORE_PINS, "Restore pins at startup", s.restore_pins).help(
                "Keeps a copy of each pinned picture in the library until you close the pin.",
            ),
        ),
    ]);

    let mut appearance = vec![
        item(Row::choice(
            THEME,
            "Theme",
            &["System", "Light", "Dark"],
            match s.theme {
                Theme::System => 0,
                Theme::Light => 1,
                Theme::Dark => 2,
            },
        )),
        item(Row::choice(
            BACKDROP,
            "Window backdrop",
            &["Off", "Mica", "Acrylic"],
            match s.backdrop {
                Backdrop::Off => 0,
                Backdrop::Mica => 1,
                Backdrop::Acrylic => 2,
            },
        )),
        item(Row::toggle(
            STARTUP,
            "Start at sign-in",
            s.start_with_windows,
        )),
    ];
    if let Some(why) = &view.undecided.startup {
        appearance.push(keep_off(KEEP_STARTUP_OFF, "starting at sign-in", why));
    }
    appearance.push(
        item(Row::action(
            RETRY_STARTUP,
            windows_text(
                Which::Startup,
                view.windows,
                view.windows_slow,
                view.profile,
            ),
            "Check again",
        ))
        .stacked(),
    );
    if conflict(Which::Startup, view.windows) {
        appearance.push(item(Row::action(
            STARTUP_KEEP_WINDOWS,
            "Leave the Run entry as Windows has it",
            "Keep it as it is",
        )));
        appearance.push(item(Row::action(
            STARTUP_ON_AGAIN,
            "Write mdcap's Run entry again",
            "Turn it on again",
        )));
    }

    let mut screenshots = vec![item(Row::choice(
        AFTER,
        "After a screenshot",
        &["Annotate in place", "Quiet", "Open editor"],
        match s.screenshot_after {
            ScreenshotAfter::Annotate => 0,
            ScreenshotAfter::Quiet => 1,
            ScreenshotAfter::Editor => 2,
        },
    ))];
    if OFFER_UNBUILT {
        screenshots.extend([
            unavailable(101, "Save format", &format!("{:?}", s.picture_format)),
            unavailable(102, "Image encoding", &format!("{:?}", s.picture_encoding)),
            unavailable(
                103,
                "Picture quality",
                &s.picture_quality
                    .map_or_else(|| "Encoder default".into(), |q| q.to_string()),
            ),
        ]);
    }
    screenshots.push(
        item(
            Row::text(
                PRESETS,
                "Size presets, on the overlay's keys 1 to 9",
                presets::list_text(&s.presets),
            )
            .placeholder("Banner 1200x630; Wide 16:9")
            .help(
                "A name and a size in pixels or an aspect ratio, with a semicolon between presets. \
                 A hotkey row can name one: Ctrl+Shift+F8 = preset:Banner.",
            ),
        )
        .stacked(),
    );

    let mut recording = vec![
        item(Row::choice(
            RATE,
            "Frame rate",
            &["30 fps", "60 fps", "120 fps", "Display"],
            match s.recording.frame_rate {
                FrameRate::Fps30 => 0,
                FrameRate::Fps60 => 1,
                FrameRate::Fps120 => 2,
                FrameRate::Display => 3,
            },
        )),
        item(Row::choice(
            SOUND,
            "Sound source",
            &["Off", "System", "One application"],
            match s.recording.sound {
                RecordingSound::Off => 0,
                RecordingSound::System => 1,
                RecordingSound::Application => 2,
            },
        )),
        item(Row::toggle(
            POINTER,
            "Capture the pointer",
            s.recording.cursor,
        )),
        item(Row::toggle(COUNTDOWN, "Countdown", s.recording.countdown)),
        item(Row::toggle(
            SILENT,
            "Stop without opening the editor",
            s.silent_recording_stop,
        )),
    ];
    recording.push(item(
        Row::choice(
            CODEC,
            "Video codec",
            &["H.264", "AV1", "HEVC"],
            match s.recording.codec {
                Codec::H264 => 0,
                Codec::Av1 => 1,
                Codec::Hevc => 2,
            },
        )
        .help(CODEC_HELP),
    ));
    recording.push(item(
        Row::toggle(KEEP_HDR, "Keep HDR (AV1 or HEVC)", s.recording.keep_hdr).help(HDR_HELP),
    ));
    if OFFER_CONSTANT_RATE {
        recording.push(unavailable(106, "Frame rate mode", "Variable"));
    }
    if OFFER_QUALITY {
        recording.push(unavailable(108, "Recording quality", "High"));
    }

    let about = vec![item(Row::action(
        OPEN_FILE,
        format!("mdcap {}", env!("CARGO_PKG_VERSION")),
        "Open settings file",
    ))];

    vec![
        Page::new("Keys", keys).help_under(),
        Page::new("Screenshots", screenshots),
        Page::new("Recording", recording).help_under(),
        Page::new("Library", library).help_under(),
        Page::new("Appearance", appearance),
        view.updates.page(),
        Page::new("About", about),
    ]
}

impl PageState {
    pub(super) fn new() -> Self {
        let settings = Settings::default();
        let mut page = Self {
            form: Form::new("Settings", Vec::new()),
            settings,
            base: None,
            undecided: Undecided::default(),
            recording_copy: Err("the settings are still being read".into()),
            store: None,
            root: None,
            instance: None,
            watch: None,
            new_key: String::new(),
            hotkeys: Vec::new(),
            status: String::new(),
            warnings: String::new(),
            present: false,
            saving: false,
            draft: Default::default(),
            profile: false,
            capturing: false,
            proxy: None,
            windows: None,
            windows_asked: Default::default(),
            windows_answered: 0,
            windows_slow: false,
            cleanup: Cleanup::default(),
            stuck: Stuck::default(),
            updates: Updates::new(),
            choose_folder: false,
            status_bounds: Rect::new(0., 0., 0., 0.),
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
                    Err(error) => self.status = format!("Live settings updates: {error}"),
                }
                self.store = Some(store);
            }
            Err(error) => self.status = error.to_string(),
        }
    }

    /// The notice for the main window while cleanup is paused: the cleaner stopped because
    /// something is wrong, and says why. Waiting and making way are not shown there.
    pub(super) fn cleanup_paused(&self) -> Option<String> {
        // Cleanup that is off, or was never decided, has nothing to be paused.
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

    /// Closes the page if it is open. A key or a text that was not committed is dropped.
    pub(super) fn leave(&mut self) {
        if self.shown {
            self.shown = false;
            self.drop_question();
            self.capturing = false;
            self.draft.clear();
            self.new_key.clear();
            self.refresh_form();
        }
    }

    /// The page was opened: look at Windows and the cleanup again.
    pub(super) fn opened(&mut self) {
        self.shown = true;
        self.request_windows_state();
        self.request_cleanup_status(true);
        self.count_cleanup();
        self.request_stuck_copies();
        self.updates.look();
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

    /// Show the Updates page, now or when Settings is opened.
    pub(super) fn show_updates(&mut self) {
        if let Some(index) = self
            .form
            .page_names()
            .into_iter()
            .position(|name| name == updates::TITLE)
        {
            self.form.show_page(index);
        }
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
                self.stuck.said = format!("Not copied: {why}.");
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
        let before = (
            self.settings.clone(),
            self.undecided.clone(),
            self.cleanup.decision.clone(),
            self.cleanup.limits.clone(),
        );
        // A file that has gone decides nothing about updates either.
        if let Ok(loaded) = &result
            && self.updates.loaded(loaded)
        {
            self.refresh_form();
        }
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
                    cleanup: why.clone(),
                };
                self.cleanup.limits = why.clone().map(Err);
                self.cleanup.decision = why.map(Decision::Undecided);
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
                    cleanup: loaded.undecided_reason("library_cleanup"),
                };
                self.cleanup.decision = Some(loaded.cleanup());
                self.cleanup.limits = Some(loaded.cleanup_limits());
                self.recording_copy = loaded.folder_copy(true).cloned();
                self.settings = loaded.effective(self.base.is_some().then_some(&self.settings));
                self.base = Some(loaded.baseline());
            }
            Err(error) => {
                self.warnings = format!("Settings could not be read: {error}");
                self.recording_copy = Err(format!("the settings could not be read: {error}"));
                self.cleanup.limits = Some(Err("the settings could not be read".into()));
            }
        }
        let after = (
            self.settings.clone(),
            self.undecided.clone(),
            self.cleanup.decision.clone(),
            self.cleanup.limits.clone(),
        );
        if before != after {
            if before.2 != after.2 || before.3 != after.3 {
                self.count_cleanup();
            }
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
                self.status = match result {
                    Ok(report) => match &report.state {
                        Ok(State::On | State::Off) if !report.changed.is_empty() => {
                            if which == Which::Takeover {
                                format!(
                                    "{}: changed. Restart Explorer or sign out and in for the keys.",
                                    which.name()
                                )
                            } else {
                                format!("{}: changed.", which.name())
                            }
                        }
                        Ok(State::On | State::Off) => String::new(),
                        _ => report.text(which),
                    },
                    Err(error) => format!("{}: {error}", which.name()),
                };
            }
            Note::Updates(note) => {
                if let updates::Note::Page(why) = &note {
                    self.status = why.clone();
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
                self.stuck.said = said;
                self.refresh_form();
            }
            Note::Cleanup(note) => {
                match note {
                    CleanupNote::Status(status) => self.cleanup.status = Some(status),
                    CleanupNote::Bytes(bytes) => self.cleanup.bytes = Some(bytes),
                    CleanupNote::Preview(limits, preview) => {
                        self.cleanup.preview = Some((limits, preview));
                    }
                    CleanupNote::Question(question) => self.put_question(question),
                    CleanupNote::TurnOn(yes) => {
                        self.cleanup.busy = false;
                        if let Some((base, limits)) = yes
                            && let Err(error) = self.save(
                                CLEANUP,
                                super::cleanup::DECISION,
                                None,
                                Some(base),
                                None,
                                move |settings| {
                                    super::cleanup::turn_on(settings, limits);
                                    Ok(())
                                },
                            )
                        {
                            self.status = error.to_string();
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

    /// Read the cleaner's status, which the main window's notice needs too, and for the page
    /// (`size`) walk the library for its size.
    fn request_cleanup_status(&self, size: bool) {
        if let (Some(proxy), Some(root)) = (self.proxy.clone(), self.root.clone()) {
            std::thread::spawn(move || post_cleanup_state(&proxy, &root, size));
        }
    }

    /// While the page is open and cleanup is not on, count what its limits would delete.
    fn count_cleanup(&self) {
        if !self.shown
            || !matches!(
                self.cleanup.decision,
                Some(Decision::Off | Decision::Undecided(_))
            )
        {
            return;
        }
        if let (Some(proxy), Some(root), Ok(limits)) =
            (self.proxy.clone(), self.root.clone(), self.cleanup.limits())
        {
            std::thread::spawn(move || {
                let preview = super::cleanup::count(&root, limits);
                proxy.send(Msg::Settings(Note::Cleanup(CleanupNote::Preview(
                    limits, preview,
                ))));
            });
        }
    }

    /// The press that turns cleanup on: count, then ask, and only a yes is saved. The draft's
    /// baseline is the reading the question is made from, so limits changed elsewhere in the
    /// meantime refuse it.
    fn ask_cleanup(&mut self) {
        if self.cleanup.busy {
            return;
        }
        if let Some(limits) = self.begin_question()
            && let (Some(proxy), Some(root)) = (self.proxy.clone(), self.root.clone())
        {
            std::thread::spawn(move || {
                let question = super::cleanup::prepare(&root, limits);
                proxy.send(Msg::Settings(Note::Cleanup(CleanupNote::Question(
                    question,
                ))));
            });
        }
        // The toggle shows what is saved until the answer is.
        self.refresh_form();
    }

    /// Start counting for the question, or say why it cannot be asked: with a damaged limit
    /// the page shows another value than the file holds, and a yes must be about one of them.
    fn begin_question(&mut self) -> Option<Limits> {
        let limits = match (self.cleanup.limits(), &self.base) {
            (Ok(limits), Some(base)) if self.root.is_some() => {
                self.cleanup.asking = Some((base.clone(), limits));
                limits
            }
            (Err(why), _) => {
                self.status = super::cleanup::refusal(why);
                return None;
            }
            _ => {
                self.status = "The library is unavailable.".into();
                return None;
            }
        };
        self.cleanup.busy = true;
        self.cleanup.preview = None;
        self.status = super::cleanup::COUNTING.into();
        Some(limits)
    }

    /// The question is counted: show it, unless the page was closed or the limits changed.
    fn put_question(&mut self, question: super::cleanup::Question) {
        if let Some((base, text)) = self.take_question(question)
            && let Some(proxy) = self.proxy.clone()
        {
            std::thread::spawn(move || {
                let yes = super::reuse::ask_yes_no(&text);
                proxy.send(Msg::Settings(Note::Cleanup(CleanupNote::TurnOn(
                    yes.then_some(base),
                ))));
            });
        }
    }

    /// The counted question when it is still the one to ask: what a yes saves, and its text.
    /// It stays `busy` until the answer.
    fn take_question(
        &mut self,
        question: super::cleanup::Question,
    ) -> Option<((Baseline, Limits), String)> {
        let limits = question.limits;
        self.cleanup.preview = Some((limits, question.preview));
        // One counted for an earlier press that was dropped answers nothing.
        let asked = self.cleanup.asking.take_if(|(_, asked)| *asked == limits)?;
        if self.cleanup.limits() != Ok(limits) {
            self.cleanup.busy = false;
            self.status = "The limits changed while they were counted. Cleanup was not turned \
                           on; try again."
                .into();
            return None;
        }
        self.status.clear();
        Some((asked, question.text))
    }

    /// The page or the window was closed: a question still being counted is not asked.
    pub(super) fn drop_question(&mut self) {
        if self.cleanup.asking.take().is_some() {
            self.cleanup.busy = false;
            self.status.clear();
        }
    }

    /// Bring Windows to the saved decision (`decide`: the user's explicit answer to a
    /// conflict), on a worker.
    fn apply_windows(&mut self, which: Which, decide: bool) {
        if !self.profile {
            self.status = "A named instance changes nothing in Windows.".into();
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

    fn clean_now(&mut self) {
        if !matches!(self.cleanup.decision, Some(Decision::On(_))) {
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
            let said = if super::reuse::ask_yes_no(&clock_question()) {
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

    fn refresh_form(&mut self) {
        let pages = pages(&View {
            s: &self.settings,
            undecided: &self.undecided,
            new_key: &self.new_key,
            hotkeys: &self.hotkeys,
            windows: &self.windows,
            windows_slow: self.windows_slow,
            profile: self.profile,
            cleanup: &self.cleanup,
            stuck: &self.stuck,
            updates: &self.updates,
            copy_folder: self.copy_target().map(|(folder, _)| folder),
        });
        self.form.set_pages(pages);
        for (&id, (text, _)) in &self.draft {
            self.form.set_value(id, Value::Text(text.clone()));
        }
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
        self.save(id, edited_fields(id), draft, base, then, move |settings| {
            apply(settings, id, value.clone())
        })
    }

    /// Save an edit of these fields, drafted against `base`, on a worker. `then` is what
    /// follows a save in Windows.
    fn save(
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
        edit(&mut self.settings.clone())?;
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
                if reply.id == ADD_KEY && reply.draft.as_ref() == Some(&self.new_key) {
                    self.new_key.clear();
                }
                if self
                    .draft
                    .get(&reply.id)
                    .is_some_and(|(text, _)| Some(text) == reply.draft.as_ref())
                {
                    self.draft.remove(&reply.id);
                }
                self.status.clear();
                if let Some(watch) = &self.watch {
                    watch.refresh();
                }
            }
            // The draft stays as the user left it, and the page reads the file again: it may
            // have been created or changed since the draft began.
            Err(error) => {
                self.status = error;
                if let Some(watch) = &self.watch {
                    watch.refresh();
                }
            }
        }
        self.refresh_form();
    }

    fn outcome(&mut self, result: Outcome) -> bool {
        let base = self.base.clone();
        let result = match result {
            Outcome::Changed {
                id: NEW_KEY,
                value: Value::Text(text),
            } => {
                self.form.set_value(NEW_KEY, Value::Text(text.clone()));
                self.new_key = text;
                return true;
            }
            Outcome::Changed {
                id,
                value: Value::Text(text),
            } => {
                // A text draft keeps the reading it was started from.
                let Some(base) = base else {
                    self.status = "The settings are still being read.".into();
                    self.refresh_form();
                    return true;
                };
                let entry = self
                    .draft
                    .entry(id)
                    .or_insert_with(|| (String::new(), base));
                entry.0 = text.clone();
                self.form.set_value(id, Value::Text(text));
                return true;
            }
            Outcome::Changed {
                id: id @ (TAKEOVER | STARTUP),
                value,
            } => self.change(id, value, base, Some((which_of(id), false))),
            // Turning it off needs no question.
            Outcome::Changed {
                id: CLEANUP,
                value: Value::Bool(true),
            } => {
                self.ask_cleanup();
                return true;
            }
            Outcome::Changed { id, value } => self.change(id, value, base, None),
            Outcome::Action(ADD_KEY) => {
                self.change(ADD_KEY, Value::Text(self.new_key.clone()), base, None)
            }
            // "Keep off": the same record the control would write, stating "off".
            Outcome::Action(KEEP_COPY_OFF) => self.change(COPY, Value::Choice(2), base, None),
            Outcome::Action(KEEP_CLEANUP_OFF) => {
                self.change(CLEANUP, Value::Bool(false), base, None)
            }
            Outcome::Action(KEEP_KEYS_OFF) => self.change(
                TAKEOVER,
                Value::Bool(false),
                base,
                Some((Which::Takeover, false)),
            ),
            Outcome::Action(KEEP_STARTUP_OFF) => self.change(
                STARTUP,
                Value::Bool(false),
                base,
                Some((Which::Startup, false)),
            ),
            Outcome::Action(updates::KEEP_OFF) => {
                self.change(updates::AT_START, Value::Bool(false), base, None)
            }
            Outcome::Action(id) if self.updates.action(id) => {
                self.refresh_form();
                return true;
            }
            // The user's own answers: saved as the decision, then carried out as one.
            Outcome::Action(RESTORE | KEYS_KEEP_WINDOWS) => self.change(
                TAKEOVER,
                Value::Bool(false),
                base,
                Some((Which::Takeover, true)),
            ),
            Outcome::Action(KEYS_TAKE_AGAIN) => self.change(
                TAKEOVER,
                Value::Bool(true),
                base,
                Some((Which::Takeover, true)),
            ),
            Outcome::Action(STARTUP_KEEP_WINDOWS) => self.change(
                STARTUP,
                Value::Bool(false),
                base,
                Some((Which::Startup, true)),
            ),
            Outcome::Action(STARTUP_ON_AGAIN) => self.change(
                STARTUP,
                Value::Bool(true),
                base,
                Some((Which::Startup, true)),
            ),
            Outcome::Action(RETRY_KEYS) => {
                self.apply_windows(Which::Takeover, false);
                return true;
            }
            Outcome::Action(RETRY_STARTUP) => {
                self.apply_windows(Which::Startup, false);
                return true;
            }
            Outcome::Action(CLEANUP_STATUS) => {
                self.request_cleanup_status(true);
                return true;
            }
            Outcome::Action(CLEANUP_FORECAST) => {
                self.cleanup.preview = None;
                self.count_cleanup();
                self.refresh_form();
                return true;
            }
            Outcome::Action(STUCK_STATUS) => {
                self.stuck.said.clear();
                self.request_stuck_copies();
                return true;
            }
            Outcome::Action(STUCK_COPY_NOW) => {
                self.copy_stuck(None);
                return true;
            }
            Outcome::Action(STUCK_CHOOSE) => {
                self.choose_folder = true;
                return true;
            }
            Outcome::Action(CLEAN_NOW) => {
                self.clean_now();
                return true;
            }
            Outcome::Action(CONFIRM_CLOCK) => {
                self.confirm_clock();
                return true;
            }
            Outcome::Action(CAPTURE_KEY) => {
                self.capturing = true;
                self.status = "Press a hotkey chord. Escape cancels.".into();
                return true;
            }
            Outcome::Action(OPEN_FILE) => self.open_file(),
            Outcome::Action(id) if id >= REMOVE_FIRST => {
                self.change(id, Value::Bool(false), base, None)
            }
            Outcome::Closed => {
                self.leave();
                return true;
            }
            Outcome::Redraw => return true,
            _ => return false,
        };
        match result {
            Ok(()) => self.status.clear(),
            Err(error) => {
                self.status = error.to_string();
                self.refresh_form();
            }
        }
        true
    }

    fn commit_draft(&mut self, id: u32) -> bool {
        let Some((text, base)) = self.draft.get(&id).cloned() else {
            return false;
        };
        match self.change(id, Value::Text(text), Some(base), None) {
            Ok(()) => self.status.clear(),
            Err(error) => self.status = error.to_string(),
        }
        true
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
            let state = match mdcap::sys::single::send_result_with_timeout(
                window,
                &mdcap::args::Request::HotkeyStatus(text.clone()),
                25,
            ) {
                Some(1) => "Registered".into(),
                Some(2) => "Paused or restored to Windows".into(),
                Some(4) => "Windows registration unavailable".into(),
                Some(code) if code >= 0x8000_0000 => windows::core::HRESULT(code as i32).message(),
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

    fn open_file(&self) -> io::Result<()> {
        let store = self
            .store
            .as_ref()
            .ok_or_else(|| io::Error::other("The settings store is unavailable"))?;

        std::process::Command::new("notepad.exe")
            .arg(store.path())
            .spawn()?;
        Ok(())
    }

    pub(super) fn event(&mut self, event: Event, mods: Mods, pointer: (f32, f32)) -> bool {
        if self.capturing
            && let Event::Key(key) = &event
        {
            if key.name == Some(KeyName::Escape) {
                self.capturing = false;
                self.status.clear();
            } else if let Some(chord) = captured_chord(key) {
                self.capturing = false;
                self.status.clear();
                let mode = self
                    .new_key
                    .split_once('=')
                    .map_or("select", |(_, mode)| mode.trim());
                self.new_key = format!("{chord} = {mode}");
                self.form
                    .set_value(NEW_KEY, Value::Text(self.new_key.clone()));
                self.form.focus_row(NEW_KEY);
            }
            return true;
        }
        let focus = self.form.focus_id();
        if matches!(&event, Event::Key(k) if k.name == Some(KeyName::Enter))
            && focus.is_some_and(|id| self.commit_draft(id))
        {
            return true;
        }
        if matches!(&event, Event::Key(k) if k.name == Some(KeyName::Escape))
            && focus.is_some_and(|id| self.draft.remove(&id).is_some())
        {
            self.refresh_form();
            return true;
        }
        let result = match event {
            Event::Focus(false) => return focus.is_some_and(|id| self.commit_draft(id)),
            Event::Key(k) => self.form.key(
                &k.name.unwrap_or(KeyName::Char('\0')),
                k.mods,
                k.text.as_deref(),
            ),
            Event::Text(text) => self
                .form
                .key(&KeyName::Char('\0'), Mods::default(), Some(&text)),
            Event::PressLost { .. } => self.form.cancel(),
            Event::Press {
                x,
                y,
                button: Button::Left,
                clicks,
            } => self.form.press(x, y, mods, clicks as u8),
            Event::Release {
                x,
                y,
                button: Button::Left,
            } => self.form.release(x, y),
            Event::PointerMove { x, y } => return self.form.pointer_move(x, y),
            Event::Wheel { dy, .. } => return self.form.wheel(pointer.0, pointer.1, dy),
            Event::Action(action) => {
                let changed = self.access_action(action);
                return (self.shown
                    && self.form.focus_id() != focus
                    && focus.is_some_and(|id| self.commit_draft(id)))
                    || changed;
            }
            _ => return false,
        };
        let changed = self.outcome(result);
        let committed = self.shown
            && focus != self.form.focus_id()
            && focus.is_some_and(|id| self.commit_draft(id));
        changed || committed
    }

    pub(super) fn draw(&mut self, p: &mut Painter, pal: &super::Palette, w: f32, h: f32) {
        let area = Rect::new(
            0.,
            super::chrome::TITLE_H,
            w,
            (h - super::chrome::TITLE_H - 34.).max(0.),
        );
        self.form.draw(p, pal, area, true);
        self.status_bounds = Rect::new(16., h - 34., (w - 32.).max(0.), 34.);
        let message = self.message();
        if !message.is_empty() {
            p.text(
                mdshared_ui::gfx::Face::Ui,
                12.,
                self.status_bounds.x,
                self.status_bounds.cy(),
                &message,
                pal.warn,
                self.status_bounds.w,
            );
        }
    }

    fn message(&self) -> String {
        [self.status.as_str(), self.warnings.as_str()]
            .into_iter()
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join(" • ")
    }

    fn access_action(&mut self, action: a11y::accesskit::ActionRequest) -> bool {
        use a11y::accesskit::{Action, ActionData};
        let id = action.target_node;
        if id == a11y::id("close-settings") && action.action == Action::Click {
            return self.outcome(Outcome::Closed);
        }
        for index in 0..self.form.pages().len() {
            if id == a11y::item_id(a11y::id("settings-groups"), index) {
                return self.form.show_page(index);
            }
        }
        let Some(item) = self.form.pages()[self.form.page()]
            .items
            .iter()
            .find_map(|item| {
                let row_id = item.row().id()?;
                (id == control_id(row_id) && !item.is_disabled())
                    .then_some((row_id, item.row().clone()))
            })
        else {
            for index in 0..self.settings.keys.len() {
                let row = REMOVE_FIRST + index as u32;
                if id == control_id(row) && action.action == Action::Click {
                    return self.outcome(Outcome::Action(row));
                }
            }
            return id == control_id(ADD_KEY)
                && action.action == Action::Click
                && self.outcome(Outcome::Action(ADD_KEY));
        };
        match (action.action, action.data, item.1) {
            (Action::Click, _, Row::Action { .. }) => self.outcome(Outcome::Action(item.0)),
            (Action::Click, _, Row::Toggle { value, .. }) => self.outcome(Outcome::Changed {
                id: item.0,
                value: Value::Bool(!value),
            }),
            (Action::SetValue, Some(ActionData::Value(value)), Row::Text { .. }) => {
                self.outcome(Outcome::Changed {
                    id: item.0,
                    value: Value::Text(value.into()),
                })
            }
            (Action::Increment, _, Row::Choice { value, options, .. }) => {
                self.outcome(Outcome::Changed {
                    id: item.0,
                    value: Value::Choice((value + 1).min(options.len() - 1)),
                })
            }
            (Action::Decrement, _, Row::Choice { value, .. }) => self.outcome(Outcome::Changed {
                id: item.0,
                value: Value::Choice(value.saturating_sub(1)),
            }),
            (Action::SetValue, Some(ActionData::Value(value)), Row::Choice { options, .. }) => {
                options
                    .iter()
                    .position(|text| text == value.as_ref())
                    .is_some_and(|index| {
                        self.outcome(Outcome::Changed {
                            id: item.0,
                            value: Value::Choice(index),
                        })
                    })
            }
            (Action::Focus | Action::Click, _, _) => self.form.focus_row(item.0),
            _ => false,
        }
    }

    pub(super) fn accessibility(&self, tree: &mut a11y::Tree) -> (Vec<NodeId>, NodeId) {
        let close = a11y::id("close-settings");
        tree.add(
            close,
            a11y::button(
                "Close settings",
                "close-settings",
                self.form.close_rect(),
                false,
            ),
        );
        let tab_list = a11y::id("settings-groups");
        let mut tabs = Vec::new();
        for (index, name) in self.form.page_names().into_iter().enumerate() {
            let node = a11y::item_id(tab_list, index);
            tree.add(
                node,
                a11y::tab(
                    name,
                    name,
                    self.form.list_item_rect(index),
                    index == self.form.page(),
                    index,
                ),
            );
            tabs.push(node);
        }
        tree.add(
            tab_list,
            a11y::tab_list(
                "Settings groups",
                "settings-groups",
                self.form.rect(),
                tabs.clone(),
            ),
        );
        let mut children = vec![close, tab_list];
        for item in &self.form.pages()[self.form.page()].items {
            let row = item.row();
            let Some(id) = row.id() else { continue };
            let node_id = control_id(id);
            let Some(rect) = a11y::clip(self.form.control_rect(id), self.form.page_rect()) else {
                continue;
            };
            let author = format!("settings-{id}");
            let mut node = match row {
                Row::Toggle { label, value, .. } => {
                    a11y::switch(label, &author, rect, *value, item.is_disabled())
                }
                Row::Choice {
                    label,
                    options,
                    value,
                    ..
                } => a11y::combo_box(
                    label,
                    &author,
                    rect,
                    options.get(*value).map_or("", String::as_str),
                    false,
                ),
                Row::Text { label, value, .. } => {
                    a11y::text_input(label, &author, rect, value, false)
                }
                Row::Action { label, button, .. } => a11y::button(
                    &format!("{button}. {label}"),
                    &author,
                    rect,
                    item.is_disabled(),
                ),
                _ => continue,
            };
            if matches!(row, Row::Choice { .. }) {
                node.remove_action(a11y::accesskit::Action::Expand);
                node.remove_action(a11y::accesskit::Action::Collapse);
                node.add_action(a11y::accesskit::Action::Increment);
                node.add_action(a11y::accesskit::Action::Decrement);
                node.add_action(a11y::accesskit::Action::SetValue);
            }
            // Rows for what is not built are left off the page (`OFFER_UNBUILT`), so a disabled
            // item is busy or blocked, not "not yet available": it keeps its help like the rest.
            if item.is_disabled() {
                node.set_disabled();
            }
            if let Row::Toggle { help, .. } | Row::Choice { help, .. } | Row::Text { help, .. } =
                row
                && !help.is_empty()
            {
                node.set_description(help.as_str());
            }
            tree.add(node_id, node);
            children.push(node_id);
        }
        for (id, label) in std::iter::once((ADD_KEY, "Add hotkey".to_string())).chain(
            (0..self.settings.keys.len()).map(|index| {
                (
                    REMOVE_FIRST + index as u32,
                    format!("Remove hotkey {}", index + 1),
                )
            }),
        ) {
            if let Some(rect) = a11y::clip(self.form.button_rect(id), self.form.page_rect()) {
                let node = control_id(id);
                tree.add(node, a11y::button(&label, &label, rect, false));
                children.push(node);
            }
        }
        let message = self.message();
        if !message.is_empty() {
            let id = a11y::id("settings-status");
            let mut node = Node::new(Role::Status);
            node.set_label(message);
            node.set_live(a11y::accesskit::Live::Polite);
            tree.add(id, node);
            children.push(id);
        }
        let focus = self
            .form
            .focus_id()
            .map(control_id)
            .filter(|id| children.contains(id))
            .or_else(|| self.form.focus_in_list().then(|| tabs[self.form.page()]))
            .unwrap_or(close);
        (children, focus)
    }
}

fn captured_chord(key: &mdshared_ui::host::KeyPress) -> Option<String> {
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
    mdcap_model::keytable::Key::parse(&parts.join("+"))
        .ok()
        .map(|key| key.to_text())
}

fn control_id(id: u32) -> NodeId {
    a11y::item_id(a11y::id("settings-controls"), id as usize)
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

fn whole_number(text: &str, what: &str) -> io::Result<u32> {
    text.trim()
        .parse()
        .map_err(|_| invalid(&format!("{what}: enter a whole number, 0 or more.")))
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
        // Turning it on is the answer to a question: see `cleanup::turn_on`.
        (CLEANUP, Value::Bool(false)) => settings.library_cleanup = false,
        (RETENTION_AGE, Value::Text(text)) => {
            settings.retention.max_age_days = whole_number(&text, "Age limit")?
        }
        (RETENTION_SIZE, Value::Text(text)) => {
            settings.retention.max_bytes = u64::from(whole_number(&text, "Size limit")?) * GB
        }
        (RETENTION_UNUSED, Value::Text(text)) => {
            settings.retention.unused_age_days = whole_number(&text, "Cancelled screenshots")?
        }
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
                RecordingSound::Off,
                RecordingSound::System,
                RecordingSound::Application,
            ][index]
        }
        (POINTER, Value::Bool(on)) => settings.recording.cursor = on,
        (EXCLUDE_PINS, Value::Bool(on)) => settings.exclude_pins = on,
        (RESTORE_PINS, Value::Bool(on)) => settings.restore_pins = on,
        (COUNTDOWN, Value::Bool(on)) => settings.recording.countdown = on,
        (CODEC, Value::Choice(index)) => {
            let codec = [Codec::H264, Codec::Av1, Codec::Hevc][index];
            if codec == Codec::H264 && settings.recording.keep_hdr {
                return Err(invalid("Turn off Keep HDR before choosing H.264."));
            }
            settings.recording.codec = codec;
        }
        (KEEP_HDR, Value::Bool(on)) => {
            if on && settings.recording.codec == Codec::H264 {
                return Err(invalid("Choose AV1 or HEVC before turning on Keep HDR."));
            }
            settings.recording.keep_hdr = on;
        }
        (SILENT, Value::Bool(on)) => settings.silent_recording_stop = on,
        (THEME, Value::Choice(index)) => {
            settings.theme = [Theme::System, Theme::Light, Theme::Dark][index]
        }
        (BACKDROP, Value::Choice(index)) => {
            settings.backdrop = [Backdrop::Off, Backdrop::Mica, Backdrop::Acrylic][index]
        }
        (id, Value::Text(text)) if id == ADD_KEY || (KEY_FIRST..REMOVE_FIRST).contains(&id) => {
            let parsed = KeyTable::parse(&text);
            if !parsed.errors.is_empty() || parsed.table.len() != 1 {
                return Err(invalid(&parsed.errors.first().map_or_else(
                    || "Enter one complete hotkey row.".into(),
                    ToString::to_string,
                )));
            }
            if let Some(problem) = parsed.table.check().first() {
                let message = match problem {
                    Problem::DuplicateKey { .. } => {
                        "That hotkey is already assigned to another row."
                    }
                    Problem::KeyWithoutModifier { .. } => {
                        "Add Control, Alt or Windows to a typing or navigation key."
                    }
                    Problem::AfterOnRecording { .. } => {
                        "Recording hotkeys use the recording flow without an after-action."
                    }
                };
                return Err(invalid(message));
            }
            let row = parsed.table.rows()[0].clone();
            if !row.mode.available() {
                return Err(invalid("This capture mode is not yet available."));
            }
            if let Some(missing) = missing_preset(&row.mode, &settings.presets) {
                return Err(invalid(&format!(
                    "{missing} Add it under Screenshots first."
                )));
            }
            let editing = (id != ADD_KEY).then(|| (id - KEY_FIRST) as usize);
            if settings
                .keys
                .rows()
                .iter()
                .enumerate()
                .any(|(index, other)| Some(index) != editing && other.key == row.key)
            {
                return Err(invalid("That hotkey is already assigned to another row."));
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
        // Off alone: turning it on is `cleanup::DECISION`, with the limits asked about.
        CLEANUP => &["library_cleanup"],
        RETENTION_AGE => &["retention_days"],
        RETENTION_SIZE => &["retention_bytes"],
        RETENTION_UNUSED => &["retention_unused_days"],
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
    /// What these limits would delete now.
    Preview(Limits, Result<retention::Preview, String>),
    /// The question before turning cleanup on is counted and can be asked.
    Question(super::cleanup::Question),
    /// It was answered: on yes, the reading it was made from and the limits it named; nothing
    /// on no.
    TurnOn(Option<(Baseline, Limits)>),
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

fn clock_question() -> String {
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
    format!(
        "This computer's date and time are:\n\n    {shown}\n\nCleanup stopped because the \
         clock looked wrong. If this is the right date and time, choose Yes: cleanup then \
         waits ten minutes and goes on. Captures dated later are kept until their own time \
         has passed.\n\nIf it is wrong, choose No and correct the clock in Windows first."
    )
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
mod tests {
    use super::*;
    use mdcap_model::retention::DAY_MS;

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

    #[test]
    fn presets_are_edited_as_one_line_and_hotkeys_may_only_name_one_of_them() {
        let mut now = Settings::default();
        let row = "Ctrl+Shift+F8 = preset:Banner";
        let refused = apply(&mut now, ADD_KEY, Value::Text(row.into())).unwrap_err();
        assert!(refused.to_string().contains("No size preset is called"));
        apply(
            &mut now,
            PRESETS,
            Value::Text("Banner 1200x630; Wide 16:9".into()),
        )
        .unwrap();
        assert_eq!(now.presets.len(), 2);
        apply(&mut now, ADD_KEY, Value::Text(row.into())).unwrap();

        // A list that cannot be read changes nothing and says which entry is wrong.
        let before = now.clone();
        let refused = apply(&mut now, PRESETS, Value::Text("Banner".into())).unwrap_err();
        assert!(refused.to_string().contains("Banner"));
        assert_eq!(now, before);

        // A row that lost its preset says so.
        let mode = Mode::Preset("banner".into());
        assert_eq!(missing_preset(&mode, &now.presets), None);
        apply(&mut now, PRESETS, Value::Text(String::new())).unwrap();
        assert!(missing_preset(&mode, &now.presets).is_some());
        assert_eq!(missing_preset(&Mode::Select, &now.presets), None);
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
            windows_text(Which::Takeover, &page.windows, page.windows_slow, true)
                .starts_with("Windows is not answering")
        );
        page.note(Note::Windows(Err("busy".into())));
        assert!(!page.windows_slow);
        assert_eq!(page.windows_answered, 1);
        // The timer of a look that was answered comes later and is ignored.
        page.note(Note::WindowsSlow(1));
        assert!(!page.windows_slow);
        // A named instance never looks.
        assert!(!windows_text(Which::Takeover, &None, true, false).starts_with("Windows is not"));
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
    fn retention_limits_are_whole_numbers_and_the_size_is_in_gigabytes() {
        let mut settings = Settings::default();
        apply(&mut settings, RETENTION_AGE, Value::Text(" 30 ".into())).unwrap();
        apply(&mut settings, RETENTION_SIZE, Value::Text("5".into())).unwrap();
        apply(&mut settings, RETENTION_UNUSED, Value::Text("0".into())).unwrap();
        assert_eq!(settings.retention.max_age_days, 30);
        assert_eq!(settings.retention.max_bytes, 5 * GB);
        assert_eq!(settings.retention.unused_age_days, 0);
        for bad in ["", "-1", "1.5", "ten", "99999999999"] {
            assert!(apply(&mut settings, RETENTION_AGE, Value::Text(bad.into())).is_err());
        }
        assert_eq!(settings.retention.max_age_days, 30);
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
            RETENTION_AGE,
            RETENTION_SIZE,
            RETENTION_UNUSED,
            PRESETS,
            RATE,
            SOUND,
            POINTER,
            EXCLUDE_PINS,
            RESTORE_PINS,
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
            apply(settings, THEME, Value::Choice(2))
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
        assert!(page.status.contains("changed somewhere else"));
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
                |settings| apply(settings, THEME, Value::Choice(1)),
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

    #[test]
    fn the_two_pin_switches_change_their_own_setting() {
        let mut settings = Settings::default();
        assert!(settings.exclude_pins && !settings.restore_pins);
        apply(&mut settings, EXCLUDE_PINS, Value::Bool(false)).unwrap();
        assert!(!settings.exclude_pins && !settings.restore_pins);
        apply(&mut settings, RESTORE_PINS, Value::Bool(true)).unwrap();
        assert!(!settings.exclude_pins && settings.restore_pins);
    }

    /// Release scope: nothing "Not yet available".
    #[test]
    fn the_page_offers_nothing_outside_the_release_scope() {
        let (store, dir) = scratch("release-scope");
        let mut page = PageState::new();
        page.loaded(store.load());
        let ids: Vec<u32> = page
            .form
            .pages()
            .iter()
            .flat_map(|group| &group.items)
            .filter_map(|item| item.row().id())
            .collect();
        for hidden in [
            // Nothing ran yet, so there is no status to show or repair.
            CLEANUP_STATUS,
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
            CLEANUP,
            RETENTION_AGE,
            RETENTION_SIZE,
            RETENTION_UNUSED,
            CLEANUP_FORECAST,
            CLEAN_NOW,
            updates::AT_START,
            EXCLUDE_PINS,
            RESTORE_PINS,
            OPEN_FILE,
        ] {
            assert!(ids.contains(&offered), "row {offered} is left off");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_updates_page_is_shown_when_it_is_asked_for() {
        let mut page = PageState::new();
        assert_eq!(page.form.page(), 0);
        page.show_updates();
        assert_eq!(page.form.page_names()[page.form.page()], updates::TITLE);
        // Its rows change under it without moving the page.
        page.refresh_form();
        assert_eq!(page.form.page_names()[page.form.page()], updates::TITLE);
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
            page.form
                .pages()
                .iter()
                .flat_map(|group| &group.items)
                .any(|item| item.row().id() == Some(id))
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

    fn row(page: &PageState, id: u32) -> Option<&Item> {
        page.form
            .pages()
            .iter()
            .flat_map(|group| &group.items)
            .find(|item| item.row().id() == Some(id))
    }

    /// An upgrade shows "Not decided yet" with its limits, whatever they are, and offers no
    /// pass; the user's own press records the decision with the limits it was made for.
    #[test]
    fn cleanup_is_undecided_until_the_user_turns_it_on_and_off_ends_it() {
        let (store, dir) = scratch("cleanup-decision");
        for old in [
            "version=1\nfolder_copy=all\n",
            "version=1\nfolder_copy=all\nretention_days=30\nretention_bytes=5000000000\n\
             retention_unused_days=1\n",
        ] {
            std::fs::write(store.path(), old).unwrap();
            let mut page = PageState::new();
            page.loaded(store.load());
            assert!(page.undecided.cleanup.is_some());
            assert!(row(&page, KEEP_CLEANUP_OFF).is_some());
            let toggle = |page: &PageState| {
                matches!(
                    row(page, CLEANUP).unwrap().row(),
                    Row::Toggle { value: true, .. }
                )
            };
            assert!(!toggle(&page));
            assert!(row(&page, CLEAN_NOW).unwrap().is_disabled());
            // The limits can be set before the decision; that decides nothing.
            assert!(!row(&page, RETENTION_AGE).unwrap().is_disabled());
            store
                .edit(
                    &page.base.clone().unwrap(),
                    edited_fields(RETENTION_AGE),
                    |settings| apply(settings, RETENTION_AGE, Value::Text("60".into())),
                )
                .unwrap();
            page.loaded(store.load());
            assert!(matches!(store.cleanup().unwrap(), Decision::Undecided(_)));
            // A stop of some earlier cleanup is no notice while there is no decision.
            page.cleanup.status = Some(Ok(Some(stopped())));
            assert_eq!(page.cleanup_paused(), None);

            // The row's own edit can only turn it off: on is the answer to the question.
            assert!(apply(&mut page.settings.clone(), CLEANUP, Value::Bool(true)).is_err());
            let limits = page.cleanup.limits().unwrap();
            yes(&store, page.base.as_ref().unwrap(), limits).unwrap();
            page.loaded(store.load());
            let limits = page.settings.retention;
            assert_eq!(limits.max_age_days, 60);
            assert_eq!(store.cleanup().unwrap(), Decision::On(limits));
            assert!(toggle(&page) && row(&page, KEEP_CLEANUP_OFF).is_none());
            assert!(!row(&page, CLEAN_NOW).unwrap().is_disabled());
            assert!(row(&page, CLEANUP_FORECAST).is_none());
            assert!(row(&page, CLEANUP_STATUS).is_some());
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
            assert!(row(&page, CLEAN_NOW).unwrap().is_disabled());
            assert!(page.cleanup_paused().unwrap().contains("retention_days"));
            std::fs::write(store.path(), whole).unwrap();
            page.loaded(store.load());

            store
                .edit(
                    &page.base.clone().unwrap(),
                    edited_fields(CLEANUP),
                    |settings| apply(settings, CLEANUP, Value::Bool(false)),
                )
                .unwrap();
            page.loaded(store.load());
            assert_eq!(store.cleanup().unwrap(), Decision::Off);
            assert!(!toggle(&page) && row(&page, KEEP_CLEANUP_OFF).is_none());
            assert!(row(&page, CLEAN_NOW).unwrap().is_disabled());
            assert_eq!(page.cleanup_paused(), None);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The question is about the limits shown: if they changed since, the yes is refused.
    #[test]
    fn a_yes_to_other_limits_than_the_files_is_not_saved() {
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
        let refused = yes(&store, &asked, Limits::new(3650, 0, 0, DAY_MS));
        assert!(matches!(
            refused,
            Err(mdcap_settings::EditError::Changed("retention_days"))
        ));
        assert!(matches!(store.cleanup().unwrap(), Decision::Undecided(_)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// What a yes to the question saves, as the page saves it.
    fn yes(
        store: &Store,
        base: &Baseline,
        limits: Limits,
    ) -> Result<Loaded, mdcap_settings::EditError> {
        store.edit(base, super::super::cleanup::DECISION, |settings| {
            super::super::cleanup::turn_on(settings, limits);
            Ok(())
        })
    }

    fn question(limits: Limits) -> super::super::cleanup::Question {
        super::super::cleanup::Question {
            limits,
            preview: Ok(retention::Preview::default()),
            text: "Turn on cleanup?".into(),
        }
    }

    /// Review finding 1: the page keeps showing 3650 days for `retention_days=ten`, while the
    /// file reads as the default of 90. Neither is asked about until the limit is repaired,
    /// and a yes writes the limits it was asked, never what the file reads as.
    #[test]
    fn a_damaged_limit_is_not_asked_about_and_never_saved_as_its_default() {
        let (store, dir) = scratch("cleanup-damaged");
        let mut page = PageState::new();
        page.root = Some(dir.clone());
        assert_eq!(page.begin_question(), None, "before the first reading");
        let whole = "version=1\nretention_days=3650\nretention_bytes=0\nretention_unused_days=0\n";
        std::fs::write(store.path(), whole).unwrap();
        page.loaded(store.load());
        std::fs::write(store.path(), whole.replace("3650", "ten")).unwrap();
        page.loaded(store.load());
        assert_eq!(page.settings.retention.max_age_days, 3650);
        assert_eq!(store.load().unwrap().settings.retention.max_age_days, 90);
        assert_eq!(page.begin_question(), None);
        assert!(page.cleanup.asking.is_none() && !page.cleanup.busy);
        assert!(page.status.contains("retention_days"), "{}", page.status);
        let Row::Action { label, .. } = row(&page, CLEANUP_FORECAST).unwrap().row() else {
            panic!("an action row")
        };
        assert!(label.contains("can't be turned on yet"), "{label}");

        // "Keep off" states only that: the damaged limit stays for the user to see.
        store
            .edit(
                page.base.as_ref().unwrap(),
                edited_fields(CLEANUP),
                |settings| apply(settings, CLEANUP, Value::Bool(false)),
            )
            .unwrap();
        let text = std::fs::read_to_string(store.path()).unwrap();
        assert!(text.contains("retention_days=ten"), "{text}");
        page.loaded(store.load());
        assert_eq!(page.begin_question(), None);

        // Whatever the file reads as, a yes writes the limits it was given for.
        let asked = Limits::new(400, 7 * GB, 3, DAY_MS);
        yes(&store, page.base.as_ref().unwrap(), asked).unwrap();
        assert_eq!(store.cleanup().unwrap(), Decision::On(asked));

        // Entered again, the limit can be asked about.
        std::fs::write(store.path(), whole.replace("3650", "ten")).unwrap();
        page.loaded(store.load());
        store
            .edit(
                page.base.as_ref().unwrap(),
                edited_fields(RETENTION_AGE),
                |settings| apply(settings, RETENTION_AGE, Value::Text("30".into())),
            )
            .unwrap();
        page.loaded(store.load());
        let limits = Limits::new(30, 0, 0, DAY_MS);
        assert_eq!(page.begin_question(), Some(limits));
        let (answer, _) = page.take_question(question(limits)).unwrap();
        assert_eq!(answer, (page.base.clone().unwrap(), limits));

        // The file is gone: what is shown is only a memory of it.
        page.cleanup.busy = false;
        std::fs::remove_file(store.path()).unwrap();
        page.loaded(store.load());
        assert_eq!(page.begin_question(), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The count can take seconds: it is shown, and a page closed meanwhile asks nothing.
    #[test]
    fn a_question_is_counted_visibly_and_dropped_when_the_page_closes() {
        let (store, dir) = scratch("cleanup-counting");
        std::fs::write(store.path(), "version=1\nretention_days=30\n").unwrap();
        let mut page = PageState::new();
        page.root = Some(dir.clone());
        page.loaded(store.load());
        page.shown = true;
        let limits = page.begin_question().unwrap();
        page.refresh_form();
        assert!(page.status.contains("Counting"), "{}", page.status);
        let Row::Action { label, .. } = row(&page, CLEANUP_FORECAST).unwrap().row() else {
            panic!("an action row")
        };
        assert!(label.contains("Counting"), "{label}");
        assert!(page.cleanup.busy);

        assert!(page.outcome(Outcome::Closed));
        assert!(!page.shown && !page.cleanup.busy && page.status.is_empty());
        assert!(page.take_question(question(limits)).is_none());
        // Its count is still a count.
        assert!(page.cleanup.preview.is_some());

        // Limits that changed while they were counted are not the ones to ask about.
        page.begin_question().unwrap();
        store
            .update(|settings| settings.retention.max_age_days = 5)
            .unwrap();
        page.loaded(store.load());
        assert!(page.take_question(question(limits)).is_none());
        assert!(!page.cleanup.busy && page.status.contains("changed"));

        // Undisturbed, it is asked once, and stays busy until the answer.
        let limits = page.begin_question().unwrap();
        assert_eq!(limits.max_age_days, 5);
        assert!(page.take_question(question(limits)).is_some());
        assert!(page.status.is_empty() && page.cleanup.busy);
        assert!(page.take_question(question(limits)).is_none());
        page.note(Note::Cleanup(CleanupNote::TurnOn(None)));
        assert!(!page.cleanup.busy);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A count for limits that are not the shown ones is not shown as theirs.
    #[test]
    fn a_count_belongs_to_the_limits_it_was_made_for() {
        let (store, dir) = scratch("cleanup-count");
        std::fs::write(store.path(), "version=1\nretention_days=30\n").unwrap();
        let mut page = PageState::new();
        page.loaded(store.load());
        let label = |page: &PageState| match row(page, CLEANUP_FORECAST).unwrap().row() {
            Row::Action { label, .. } => label.clone(),
            _ => panic!("an action row"),
        };
        assert!(label(&page).contains("Counting"));
        let preview = retention::Preview {
            captures: 3,
            bytes: 2 * GB,
            low_disk: 0,
            still_over: false,
        };
        page.note(Note::Cleanup(CleanupNote::Preview(
            page.settings.retention,
            Ok(preview),
        )));
        assert!(label(&page).contains("3 captures (2.00 GB)"));
        store
            .update(|settings| settings.retention.max_age_days = 90)
            .unwrap();
        page.loaded(store.load());
        assert!(label(&page).contains("Counting"));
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
