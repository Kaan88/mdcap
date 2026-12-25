//! What each page of Settings holds, as rows for the toolkit's inline form. A row's id is what
//! [`super::apply`] saves and [`super::PageState::outcome`] answers.
//!
//! A page whose features are not in this version is not in [`pages`] at all, and neither is a
//! row behind one of the `OFFER_` constants: nothing here says "not yet".

use super::super::{cleanup, look::*, parts::icons};
use super::*;
use mdcap::owned::Conflict;
use mdcap_model::keytable::Row as KeyRow;
use mdshared_ui::{
    glyph,
    menu::ChipTone,
    settings::{FieldSuffix, Form, ThemeCard, ThemePreview},
};

/// A page of Settings, in the order of the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum PageId {
    Keys,
    Screenshots,
    Recording,
    Library,
    Appearance,
    Updates,
    About,
}

impl PageId {
    pub fn name(self) -> &'static str {
        match self {
            Self::Keys => "Keys",
            Self::Screenshots => "Screenshots",
            Self::Recording => "Recording",
            Self::Library => "Library",
            Self::Appearance => "Appearance",
            Self::Updates => "Updates",
            Self::About => "About",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Keys => glyph::KEYBOARD,
            Self::Screenshots => icons::CAMERA,
            Self::Recording => icons::VIDEO,
            Self::Library => icons::APPS,
            Self::Appearance => glyph::SUN,
            Self::Updates => glyph::DOWNLOAD,
            Self::About => glyph::INFO,
        }
    }
}

/// How a row of the form is drawn, beside what it is.
#[derive(Clone, Debug, Default, PartialEq)]
struct Marks {
    child: bool,
    note: bool,
    value: bool,
    dropdown: bool,
    segments: bool,
    disabled: Option<String>,
    help: String,
    suffix: &'static str,
}

/// A row of a page.
#[derive(Clone, PartialEq)]
pub(in super::super) struct Item {
    row: Row,
    marks: Marks,
}

impl Item {
    pub fn new(row: Row) -> Self {
        Self {
            row,
            marks: Marks::default(),
        }
    }

    pub fn row(&self) -> &Row {
        &self.row
    }

    pub fn id(&self) -> Option<u32> {
        self.row.id()
    }

    /// Shows what is being typed instead of the value that is saved.
    pub fn set_text(&mut self, text: &str) {
        if let Row::Text { value, .. } = &mut self.row {
            *value = text.into();
        }
    }

    pub fn is_disabled(&self) -> bool {
        self.marks.disabled.is_some()
    }

    pub fn is_note(&self) -> bool {
        self.marks.note
    }

    pub fn is_value(&self) -> bool {
        self.marks.value
    }

    /// The word on the button after a text row's box, or nothing.
    pub fn suffix_word(&self) -> &'static str {
        self.marks.suffix
    }

    /// The line under the label as it is drawn, but for a status.
    pub fn help(&self) -> &str {
        if let Some(why) = &self.marks.disabled {
            return why;
        }
        match &self.row {
            Row::Toggle { help, .. }
            | Row::Choice { help, .. }
            | Row::Number { help, .. }
            | Row::Text { help, .. } => help,
            _ => &self.marks.help,
        }
    }

    /// Under the row it belongs to.
    fn child(mut self) -> Self {
        self.marks.child = true;
        self
    }

    /// One muted line with no control.
    fn note(id: u32, text: impl Into<String>) -> Self {
        let mut item = Self::new(Row::action(id, text, ""));
        item.marks.note = true;
        item
    }

    /// Read, not changed here.
    fn value(id: u32, label: &str, value: impl Into<String>) -> Self {
        let mut item = Self::new(Row::text(id, label, value));
        item.marks.value = true;
        item
    }

    fn dropdown(mut self) -> Self {
        self.marks.dropdown = true;
        self
    }

    fn segments(mut self) -> Self {
        self.marks.segments = true;
        self
    }

    pub fn disabled(mut self, why: impl Into<String>) -> Self {
        self.marks.disabled = Some(why.into());
        self
    }

    /// A line under an action row's label.
    fn describe(mut self, text: impl Into<String>) -> Self {
        self.marks.help = text.into();
        self
    }

    /// A button after a text row's box.
    fn suffix(mut self, word: &'static str) -> Self {
        self.marks.suffix = word;
        self
    }
}

fn head(text: &str) -> Item {
    Item::new(Row::header(text))
}

fn action(id: u32, label: impl Into<String>, button: &str) -> Item {
    Item::new(Row::action(id, label, button))
}

/// A setting that is built but that nothing acts on yet; see `OFFER_UNBUILT`.
fn unavailable(id: u32, label: &str, value: &str) -> Item {
    Item::value(id, label, value).disabled(UNAVAILABLE)
}

/// A page: its rows under their headings.
#[derive(Clone)]
pub(super) struct Page {
    pub id: PageId,
    pub items: Vec<Item>,
}

/// Puts a page's rows and their looks into the form. What is the same stays as it is, so a
/// press in hand, a caret and an open list outlive a refresh. `said` is a line for one row:
/// what became of its last edit.
pub(super) fn fill(form: &mut Form, items: &[Item], said: Option<(u32, &str, ChipTone)>) {
    let rows: Vec<Row> = items.iter().map(|item| item.row.clone()).collect();
    if form.rows() != rows {
        form.set_rows(rows);
    }
    for item in items {
        let Some(id) = item.id() else { continue };
        let marks = &item.marks;
        if marks.child {
            form.show_as_child(id);
        }
        if marks.note {
            form.show_as_note(id);
        }
        if marks.value {
            form.show_as_value(id);
        }
        if marks.dropdown {
            form.show_as_dropdown(id);
        }
        if marks.segments {
            form.show_as_segments(id);
        }
        if !marks.suffix.is_empty() {
            form.show_with_suffix(id, FieldSuffix::new().button(marks.suffix));
        }
        if form.disabled_reason(id) != marks.disabled.as_deref() {
            form.set_disabled(id, marks.disabled.clone());
        }
        if matches!(item.row, Row::Action { .. }) {
            form.describe_action(id, marks.help.clone());
        }
        let line = said.filter(|(row, ..)| *row == id);
        form.set_status(id, line.map(|(_, text, tone)| (text.to_owned(), tone)));
        if id == THEME {
            let of = |dark| ThemePreview::of(&Look::new(dark).pal);
            let cards = vec![
                ThemeCard::new("Light", of(false)),
                ThemeCard::new("Dark", of(true)),
                ThemeCard::split("Windows", of(false), of(true)),
            ];
            form.show_as_theme_cards(id, cards);
        }
    }
}

/// The row that says a safety setting is not decided, with the button that decides "off".
fn keep_off(id: u32, why: &str) -> Item {
    action(id, format!("{NOT_DECIDED}: {why}"), "Keep off")
        .describe("Nothing happens until you choose.")
        .child()
}

/// What Windows holds of one of the two things mdcap sets there, in a label and a line under
/// it, and whether that is what the setting asks for.
pub(super) fn windows_text(
    which: Which,
    windows: &Option<Result<Profile, String>>,
    slow: bool,
    wanted: bool,
) -> (String, String, bool) {
    let keys = which == Which::Takeover;
    let say = |label: &str, line: String| (label.to_owned(), line, false);
    if slow {
        let line = "A change you make waits until it does.";
        return say("Windows is not answering", line.into());
    }
    let state = match windows {
        // Being read; there is nothing to say yet.
        None => return (String::new(), String::new(), true),
        Some(Err(why)) => return say("What Windows holds can't be read", why.clone()),
        Some(Ok(profile)) => &report(which, profile).state,
    };
    match state {
        Err(why) => say("Not checked yet; trying again", why.clone()),
        Ok(State::On) => {
            let label = if keys {
                "Windows still leaves these keys to mdcap"
            } else {
                "Windows still starts mdcap at sign-in"
            };
            (label.into(), "Checked in the registry.".into(), wanted)
        }
        Ok(State::Off) => {
            let label = if keys {
                "Windows still has these keys itself"
            } else {
                "Windows does not start mdcap yet"
            };
            (label.into(), "Checked in the registry.".into(), !wanted)
        }
        Ok(State::Unfinished) => say("A change in Windows is not finished", String::new()),
        Ok(State::Conflict(conflicts)) => {
            let first = conflicts.first().map(Conflict::text);
            let label = "Changed outside mdcap, so mdcap wrote nothing";
            say(label, first.unwrap_or_default())
        }
        Ok(State::Damaged(why)) => say("mdcap can't read its own record of this", why.clone()),
    }
}

/// The rows under one of the two settings that change Windows: what is undecided, what Windows
/// holds when that is not what the setting asks for, and the user's answers to it.
fn windows_rows(which: Which, view: &View<'_>) -> Vec<Item> {
    let keys = which == Which::Takeover;
    let (undecided, wanted) = if keys {
        (&view.undecided.keys, view.s.windows_key_takeover)
    } else {
        (&view.undecided.startup, view.s.start_with_windows)
    };
    let [off, retry, also, named] = if keys {
        [KEEP_KEYS_OFF, RETRY_KEYS, TAKEOVER_ALSO, TAKEOVER_NAMED]
    } else {
        [KEEP_STARTUP_OFF, RETRY_STARTUP, STARTUP_ALSO, STARTUP_NAMED]
    };
    let mut rows = Vec::new();
    if let Some(why) = undecided {
        rows.push(keep_off(off, why));
    }
    if !view.profile {
        let text = "This is a named instance: it changes nothing in Windows.";
        rows.push(Item::note(named, text).child());
        return rows;
    }
    let (label, line, agreed) = windows_text(which, view.windows, view.windows_slow, wanted);
    if agreed {
        return rows;
    }
    rows.push(action(retry, label, "Check again").describe(line).child());
    let conflicts = conflicts(which, view.windows);
    for (i, more) in conflicts.iter().skip(1).enumerate() {
        rows.push(Item::note(also + i as u32, more.text()).child());
    }
    let answers = match (keys, !conflicts.is_empty()) {
        (true, true) => vec![
            action(KEYS_KEEP_WINDOWS, "Leave them as Windows has them", "Keep")
                .describe("mdcap gives the rest back and the setting goes off."),
            action(KEYS_TAKE_AGAIN, "Set them for mdcap again", "Take again"),
        ],
        (false, true) => vec![
            action(STARTUP_KEEP_WINDOWS, "Leave it as Windows has it", "Keep")
                .describe("The setting goes off."),
            action(
                STARTUP_ON_AGAIN,
                "Write mdcap's entry again",
                "Turn on again",
            ),
        ],
        (true, false) => vec![
            action(RESTORE, "Give Windows its keys back", "Restore")
                .describe("Search, Run and the Snipping Tool's."),
        ],
        (false, false) => Vec::new(),
    };
    rows.extend(answers.into_iter().map(Item::child));
    rows
}

fn report(which: Which, profile: &Profile) -> &SetReport {
    match which {
        Which::Takeover => &profile.takeover,
        Which::Startup => &profile.startup,
    }
}

fn conflicts(which: Which, windows: &Option<Result<Profile, String>>) -> &[Conflict] {
    match windows {
        Some(Ok(profile)) => match &report(which, profile).state {
            Ok(State::Conflict(all)) => all,
            _ => &[],
        },
        _ => &[],
    }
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

/// What the library holds: "6.2 GB in 214 captures".
fn usage(cleanup: &Cleanup, captures: Option<usize>) -> String {
    let count = captures.map(|count| plural(count, "capture"));
    match (cleanup.bytes, count) {
        (Some(bytes), Some(count)) => format!("{} in {count}", size(bytes)),
        (Some(bytes), None) => size(bytes),
        (None, Some(count)) => count,
        (None, None) => "Counting\u{2026}".into(),
    }
}

/// A size for a person: gigabytes, or megabytes below one of them.
pub(super) fn size(bytes: u64) -> String {
    let (gb, mb) = (bytes as f64 / GB as f64, bytes as f64 / 1e6);
    match bytes {
        0..995_000_000 => format!("{mb:.0} MB"),
        995_000_000..99_950_000_000 => format!("{gb:.1} GB"),
        _ => format!("{gb:.0} GB"),
    }
}

/// The limits the lists offer, with the file's own when it is another. 0 is no limit.
pub(super) fn age_choices(own: u32) -> Vec<u32> {
    with_own([0, 30, 90, 365], own)
}

pub(super) fn size_choices(own: u64) -> Vec<u64> {
    with_own([0, 10 * GB, 20 * GB, 50 * GB], own)
}

pub(super) fn unused_choices(own: u32) -> Vec<u32> {
    with_own([0, 1, 7, 30], own)
}

fn with_own<T: Ord + Copy, const N: usize>(offered: [T; N], own: T) -> Vec<T> {
    let mut all = offered.to_vec();
    if !all.contains(&own) {
        all.push(own);
        all.sort_unstable();
    }
    all
}

fn days(count: u32) -> String {
    match count {
        365 => "1 year".into(),
        1 => "1 day".into(),
        _ => format!("{count} days"),
    }
}

/// A drop-down of limits, the one in force chosen.
fn limit<T: PartialEq>(
    id: u32,
    label: &str,
    choices: Vec<T>,
    own: &T,
    name: impl Fn(&T) -> String,
) -> Row {
    let names: Vec<String> = choices.iter().map(name).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let at = choices.iter().position(|one| one == own).unwrap_or(0);
    Row::choice(id, label, &names, at)
}

/// These limits with no age and no size to clean by.
pub(super) fn no_limits(own: Limits) -> Limits {
    Limits {
        max_age_days: 0,
        max_bytes: 0,
        ..own
    }
}

/// The limits after a choice in one of the lists, which were made from `from`.
pub(super) fn chosen(from: Limits, id: u32, index: usize) -> io::Result<Limits> {
    let mut limits = from;
    match id {
        RETENTION_AGE => {
            limits.max_age_days = choice(&age_choices(from.max_age_days), index)?;
        }
        RETENTION_SIZE => limits.max_bytes = choice(&size_choices(from.max_bytes), index)?,
        _ => limits.unused_age_days = choice(&unused_choices(from.unused_age_days), index)?,
    }
    Ok(limits)
}

/// The Cleaning group. "Never" and "No limit" stand for a library that is not cleaned: nothing
/// is ever removed until the user has turned cleaning on by a limit, and "Clean now" waits for
/// that.
pub(super) fn cleaning_rows(view: &View<'_>) -> Vec<Item> {
    let cleanup = view.cleanup;
    let on = view.cleaned;
    let limits = if on {
        view.s.retention
    } else {
        no_limits(view.s.retention)
    };
    let list = |row| {
        let item = Item::new(row).dropdown();
        if cleanup.busy {
            item.disabled("One thing at a time: cleaning is busy.")
        } else {
            item
        }
    };
    let mut rows = vec![
        head("Cleaning"),
        list(
            limit(
                RETENTION_AGE,
                "Remove captures older than",
                age_choices(limits.max_age_days),
                &limits.max_age_days,
                |&count| {
                    if count == 0 {
                        "Never".into()
                    } else {
                        days(count)
                    }
                },
            )
            .help("Starred captures are never removed."),
        ),
        list(
            limit(
                RETENTION_SIZE,
                "Keep the library under",
                size_choices(limits.max_bytes),
                &limits.max_bytes,
                |&bytes| match bytes {
                    0 => "No limit".into(),
                    _ => format!("{} GB", cleanup::size_limit(bytes)),
                },
            )
            .help(cleanup::size_help()),
        ),
    ];
    if on {
        rows.push(list(
            limit(
                RETENTION_UNUSED,
                "Remove screenshots you cancelled after",
                unused_choices(limits.unused_age_days),
                &limits.unused_age_days,
                |&count| match count {
                    0 => "As the others".into(),
                    _ => days(count),
                },
            )
            .help("Only ones you cancelled yourself."),
        ));
    }
    let usage = usage(cleanup, view.captures);
    let clean = action(CLEAN_NOW, usage, "Clean now");
    let held_back = cleanup.decision.as_ref().and_then(cleanup::held_back);
    rows.push(if !on {
        clean.disabled("Choose an age or a size first.")
    } else if held_back.is_some() {
        clean.disabled("The settings file needs repair.")
    } else if cleanup.busy {
        clean.disabled("Cleaning is busy.")
    } else {
        clean.describe(cleanup.said.clone())
    });
    if !on {
        return rows;
    }
    // "Never" and "No limit" chosen again say nothing, so what they don't show has its own end.
    let unseen = limits.max_age_days == 0 && limits.max_bytes == 0;
    if held_back.is_some() || unseen {
        let label = held_back.unwrap_or_else(|| "Only cancelled screenshots are removed".into());
        let off = action(CLEANUP_OFF, label, "Turn off cleaning");
        rows.push(off.describe("Nothing is removed then.").child());
    }
    if matches!(cleanup.decision, Some(Decision::On(_))) {
        rows.extend(cleanup_rows(cleanup));
    }
    rows
}

/// How cleaning is getting on, for a library with a limit.
fn cleanup_rows(cleanup: &Cleanup) -> Vec<Item> {
    let mut rows = Vec::new();
    let mut line = String::new();
    let mut clock = false;
    let mut held = None;
    let state = match &cleanup.status {
        None => "Reading how the last cleaning went\u{2026}".to_owned(),
        Some(Err(why)) => {
            line = why.clone();
            "How the last cleaning went can't be read".to_owned()
        }
        Some(Ok(None)) => "Nothing has been cleaned yet".to_owned(),
        Some(Ok(Some(status))) => {
            if status.unmanaged != 0 {
                line = format!(
                    "Not managed by cleaning: {} captures, {}.",
                    status.unmanaged,
                    size(status.unmanaged_bytes)
                );
            }
            if status.orphans != 0 {
                let space = if line.is_empty() { "" } else { " " };
                line.push_str(&format!(
                    "{space}{} folders of deleted captures are still on disk.",
                    status.orphans
                ));
            }
            clock = status.outcome == retention::Outcome::Uncertain && status.clock;
            held = held_text(status);
            cleanup_text(status)
        }
    };
    rows.push(action(CLEANUP_STATUS, state, "Refresh").describe(line));
    if let Some((label, value)) = held {
        rows.push(Item::note(CLEANUP_HELD, format!("{label}: {value}")).child());
    }
    if clock {
        rows.push(
            action(
                CONFIRM_CLOCK,
                "Is this computer's clock right?",
                "It is right",
            )
            .describe("Cleaning stopped because the date and time looked wrong.")
            .child(),
        );
    }
    rows
}

/// A recording by the day and time it was made.
fn taken(id: CaptureId) -> String {
    mdcap_library::local_fields(id.time_ms()).map_or_else(
        |_| id.to_text(),
        |f| {
            let (day, month, year) = (f.day, f.month, f.year);
            format!("{day:02}/{month:02}/{year} {:02}:{:02}", f.hour, f.minute)
        },
    )
}

/// The recordings whose folder copy waits for the user, with "Copy now" and "Choose
/// folder". Nothing is shown while there are none.
fn stuck_rows(stuck: &Stuck, folder: &Result<PathBuf, String>) -> Vec<Item> {
    const SHOWN: usize = 3;
    let list = match &stuck.list {
        None => return Vec::new(),
        Some(Ok(list)) if list.is_empty() => return Vec::new(),
        Some(Err(why)) => {
            return vec![
                head("Copies still owed"),
                action(
                    STUCK_STATUS,
                    "Recordings that owe a copy can't be listed",
                    "Try again",
                )
                .describe(why),
            ];
        }
        Some(Ok(list)) => list,
    };
    let mut rows = vec![
        head("Copies still owed"),
        action(
            STUCK_STATUS,
            format!(
                "{} still owe{} a folder copy",
                plural(list.len(), "recording"),
                if list.len() == 1 { "s" } else { "" }
            ),
            "Check again",
        )
        .describe("A drive that comes back gets its copies then. The rest wait for you."),
    ];
    for (i, stuck) in list.iter().take(SHOWN).enumerate() {
        let text = format!("{}: {}", taken(stuck.id), stuck.reason.text());
        rows.push(Item::note(STUCK_ONE + i as u32, text).child());
    }
    if list.len() > SHOWN {
        let text = format!("and {} more", list.len() - SHOWN);
        rows.push(Item::note(STUCK_ONE + SHOWN as u32, text).child());
    }
    let busy = |item: Item| {
        if stuck.busy {
            item.disabled("Copying\u{2026}")
        } else {
            item
        }
    };
    let copy_now = match folder {
        Ok(folder) => busy(
            action(
                STUCK_COPY_NOW,
                "Copy them to the recordings folder",
                "Copy now",
            )
            .describe(folder.display().to_string()),
        ),
        Err(why) => action(STUCK_COPY_NOW, "Copy them now", "Copy now").disabled(why),
    };
    let choose = action(
        STUCK_CHOOSE,
        "Copy them to another folder",
        "Choose\u{2026}",
    );
    // The name template comes from the same settings, so another folder needs them too.
    let choose = match folder {
        Ok(_) => busy(choose),
        Err(why) => choose.disabled(why),
    };
    rows.extend([copy_now, choose]);
    rows
}

pub(super) struct View<'a> {
    pub s: &'a Settings,
    pub undecided: &'a Undecided,
    pub windows: &'a Option<Result<Profile, String>>,
    pub windows_slow: bool,
    pub profile: bool,
    pub cleanup: &'a Cleanup,
    /// Cleaning is on, or was just turned on or off and the file is not read back yet.
    pub cleaned: bool,
    pub stuck: &'a Stuck,
    pub updates: &'a Updates,
    /// Whether mdcap checks for a newer release when it starts.
    pub update_check: bool,
    /// Where "Copy now" copies, or why it can't.
    pub copy_folder: Result<PathBuf, String>,
    /// How many captures the library has, when it was read.
    pub captures: Option<usize>,
    pub about: &'a About,
}

/// Every page this version offers, in the list's order.
pub(super) fn pages(view: &View<'_>) -> Vec<Page> {
    let page = |id, items| Page { id, items };
    let mut all = vec![
        page(PageId::Keys, keys_page(view)),
        page(PageId::Screenshots, screenshots_page(view)),
        page(PageId::Recording, recording_page(view)),
        page(PageId::Library, library_page(view)),
        // Text recognition goes here: language, what counts as sensitive, own patterns.
        page(PageId::Appearance, appearance_page(view)),
    ];
    all.push(page(
        PageId::Updates,
        updates_page(view.updates, view.update_check),
    ));
    all.push(page(PageId::About, about_page(view)));
    all
}

/// What holds for all keys; the table of them stands above, drawn by the page itself.
fn keys_page(view: &View<'_>) -> Vec<Item> {
    let s = view.s;
    let mut rows = vec![
        head("All keys"),
        Item::new(
            Row::toggle(
                TAKEOVER,
                "Take these keys from Windows",
                s.windows_key_takeover,
            )
            .help("Also turns off Win+S and Win+R. Turning it off gives them back."),
        ),
    ];
    if view.profile {
        let text = "A change applies after Explorer restarts or you sign in again.";
        rows.push(Item::note(TAKEOVER_NOTE, text).child());
    }
    rows.extend(windows_rows(Which::Takeover, view));
    rows.push(Item::new(
        Row::text(PRESETS, "Size presets", presets::list_text(&s.presets))
            .placeholder("Banner 1200x630; Wide 16:9")
            .help("For the overlay's keys 1 to 9."),
    ));
    rows.push(Item::new(
        Row::toggle(
            STARTUP,
            "Start mdcap when you sign in",
            s.start_with_windows,
        )
        .help("The keys work only while mdcap is in the tray."),
    ));
    rows.extend(windows_rows(Which::Startup, view));
    rows
}

fn screenshots_page(view: &View<'_>) -> Vec<Item> {
    let mut rows = vec![
        Item::new(
            Row::choice(
                AFTER,
                "After a screenshot",
                &[keys::ANNOTATE, keys::QUIET, keys::OPEN, keys::AUTO_COPY],
                match view.s.screenshot_after {
                    ScreenshotAfter::Annotate => 0,
                    ScreenshotAfter::Quiet => 1,
                    ScreenshotAfter::Editor => 2,
                    ScreenshotAfter::AutoCopy => 3,
                },
            )
            .help(if view.s.screenshot_after == ScreenshotAfter::AutoCopy {
                "Copy on selection without a toolbar or thumbnail. Keys can override this."
            } else {
                "A key can have a choice of its own, on the Keys page."
            }),
        )
        .dropdown(),
    ];
    rows.extend([
        head("Pins"),
        Item::new(
            Row::toggle(
                EXCLUDE_PINS,
                "Leave pins out of captures",
                view.s.exclude_pins,
            )
            .help("Screenshots and recordings show what is under a pin."),
        ),
        Item::new(
            Row::toggle(
                RESTORE_PINS,
                "Bring pins back at start",
                view.s.restore_pins,
            )
            .help("Keeps a copy of each pinned picture in the library until you close the pin."),
        ),
    ]);
    rows
}

fn recording_page(view: &View<'_>) -> Vec<Item> {
    let s = view.s;
    let mut rows = vec![head("Picture")];
    rows.push(
        Item::new(
            Row::choice(
                CODEC,
                "Codec",
                &["H.264", "HEVC", "AV1"],
                match s.recording.codec {
                    Codec::H264 => 0,
                    Codec::Hevc => 1,
                    Codec::Av1 => 2,
                },
            )
            // What they differ in, without a promise about this PC: the recorder finds out.
            .help("H.264 plays anywhere. HEVC and AV1 may need a Windows extension."),
        )
        .segments(),
    );
    rows.push(
        Item::new(Row::choice(
            RATE,
            "Frames a second",
            &["30", "60", "120", "Display"],
            match s.recording.frame_rate {
                FrameRate::Fps30 => 0,
                FrameRate::Fps60 => 1,
                FrameRate::Fps120 => 2,
                FrameRate::Display => 3,
            },
        ))
        .segments(),
    );
    if OFFER_CONSTANT_RATE {
        rows.push(unavailable(106, "Frame rate mode", "Variable"));
    }
    if OFFER_QUALITY {
        rows.push(unavailable(108, "Quality", "High"));
    }
    let hdr = Item::new(
        Row::toggle(KEEP_HDR, "Record HDR as HDR10", s.recording.keep_hdr).help(
            "On a display in HDR mode, with HEVC or AV1. A followed window is recorded in SDR.",
        ),
    );
    rows.push(
        if s.recording.codec == Codec::H264 && !s.recording.keep_hdr {
            hdr.disabled("Choose HEVC or AV1 first.")
        } else {
            hdr
        },
    );
    rows.extend([
        Item::new(Row::toggle(POINTER, "Show the pointer", s.recording.cursor)),
        head("Sound"),
        Item::new(Row::choice(
            SOUND,
            "Record",
            &["System sound", "One program", "Nothing"],
            match s.recording.sound {
                RecordingSound::System => 0,
                RecordingSound::Application => 1,
                RecordingSound::Off => 2,
            },
        ))
        .dropdown(),
        head("Start"),
        Item::new(Row::toggle(
            COUNTDOWN,
            "Count down from 3",
            s.recording.countdown,
        )),
        Item::new(Row::choice(
            SILENT,
            "After stopping",
            &[keys::OPEN, "Save quietly"],
            usize::from(s.silent_recording_stop),
        ))
        .dropdown(),
    ]);
    rows
}

fn library_page(view: &View<'_>) -> Vec<Item> {
    use FolderCopyMode::{All, Explicit, Off};
    let copy = &view.s.folder_copy;
    let mut rows = cleaning_rows(view);
    rows.extend([
        head("Folder copy"),
        Item::new(
            Row::choice(
                COPY,
                "Also save captures to a folder",
                &["Every capture", "Only when I save", "Never"],
                match copy.mode {
                    All => 0,
                    Explicit => 1,
                    Off => 2,
                },
            )
            .help("A flat picture, with its annotations burned in."),
        )
        .dropdown(),
    ]);
    if let Some(why) = &view.undecided.copy {
        rows.push(keep_off(KEEP_COPY_OFF, why));
    }
    let folder = |id, label: &str, own: &Option<String>, usual: &str| {
        Item::new(Row::text(id, label, own.as_deref().unwrap_or("")).placeholder(usual))
            .suffix("Change\u{2026}")
    };
    rows.extend([
        folder(
            SCREENSHOTS,
            "Screenshots",
            &copy.screenshots_folder,
            r"Pictures\Screenshots",
        ),
        folder(
            RECORDINGS,
            "Recordings",
            &copy.recordings_folder,
            r"Videos\Screen Recordings",
        ),
        Item::new(Row::text(TEMPLATE, "File names", &copy.filename_template)),
        Item::note(
            TEMPLATE_NOTE,
            "{yyyy} {MM} {dd} {HH} {mm} {ss} {program} {title} {w} {h} {n}",
        )
        .child(),
    ]);
    if OFFER_UNBUILT {
        let quality = view.s.picture_quality;
        let quality = quality.map_or_else(|| "The format's own".into(), |q| q.to_string());
        rows.extend([
            unavailable(101, "Format", &format!("{:?}", view.s.picture_format)),
            unavailable(102, "Encoding", &format!("{:?}", view.s.picture_encoding)),
            unavailable(103, "Quality", &quality),
        ]);
    }
    rows.extend(stuck_rows(view.stuck, &view.copy_folder));
    rows
}

fn appearance_page(view: &View<'_>) -> Vec<Item> {
    vec![
        head("Theme"),
        Item::new(Row::choice(
            THEME,
            "Theme",
            &["Light", "Dark", "Windows"],
            match view.s.theme {
                Theme::Light => 0,
                Theme::Dark => 1,
                Theme::System => 2,
            },
        )),
        head("Window"),
        Item::new(
            Row::choice(
                BACKDROP,
                "Transparency",
                &["Off", "Mica", "Acrylic"],
                match view.s.backdrop {
                    Backdrop::Off => 0,
                    Backdrop::Mica => 1,
                    Backdrop::Acrylic => 2,
                },
            )
            .help("What shows through the title row and the left column."),
        )
        .segments(),
    ]
}

/// The Updates page: this version with "Check now", the newer release with its button, and
/// whether mdcap looks for one when it starts, which is `at_start`.
pub(in super::super) fn updates_page(updates: &Updates, at_start: bool) -> Vec<Item> {
    let model = updates.model();
    // The first sentence is the row, the rest stands under it.
    let row = |id, line: String, button: &str| match line.split_once(". ") {
        Some((label, rest)) => action(id, label, button).describe(rest),
        None => action(id, line, button),
    };
    let check = row(updates::CHECK, model.line(), "Check now");
    if !updates.offered() {
        return vec![check.disabled("Only the ordinary mdcap updates itself.")];
    }
    let mut rows = vec![if model.can_check() {
        check
    } else if model.checking() {
        check.disabled("Checking\u{2026}")
    } else {
        check.disabled("Updating\u{2026}")
    }];
    if let (Some(line), Some(act)) = (model.offer_line(), model.act()) {
        rows.push(row(updates::ACT, line, act.label()));
    }
    rows.push(Item::new(
        Row::toggle(updates::AT_START, "Check when mdcap starts", at_start).help(
            "Asks GitHub once for the newest release. Nothing about you or this PC is sent, and \
             nothing is installed until you press the button.",
        ),
    ));
    if let Some(why) = updates.undecided() {
        rows.push(keep_off(updates::KEEP_OFF, why));
    }
    rows
}

/// The files the About page opens.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct About {
    pub settings: Option<PathBuf>,
    pub library: Option<PathBuf>,
    /// The licence notices the installer puts beside the program.
    pub notices: Option<PathBuf>,
}

fn about_page(view: &View<'_>) -> Vec<Item> {
    let about = view.about;
    let row = |id, label: &str, button, path: &Option<PathBuf>, none: &str| {
        let item = action(id, label, button);
        match path {
            Some(path) => item.describe(shown_path(path)),
            None => item.disabled(none),
        }
    };
    vec![
        head("Files"),
        row(
            OPEN_FILE,
            "Settings file",
            "Open",
            &about.settings,
            "The settings store is unavailable.",
        ),
        row(
            OPEN_LIBRARY,
            "Library",
            "Show folder",
            &about.library,
            "The library is unavailable.",
        ),
        match &about.notices {
            Some(_) => action(OPEN_NOTICES, "Licences", "Open")
                .describe("The libraries mdcap is built from, and their notices."),
            None => action(OPEN_NOTICES, "Licences", "Open")
                .disabled("THIRD-PARTY-NOTICES.txt is not beside the program."),
        },
    ]
}

/// A path without the prefix Windows gives a resolved one.
fn shown_path(path: &Path) -> String {
    let text = path.display().to_string();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => rest.into(),
        _ => text,
    }
}

/// What the key table says under a key, and whether it is an error.
pub(super) fn key_note(
    row: &KeyRow,
    list: &[Preset],
    states: &[(String, KeyState)],
) -> Option<(String, bool)> {
    if let Some(missing) = missing_preset(&row.mode, list) {
        return Some((missing, true));
    }
    let text = row.to_text();
    match &states.iter().find(|(key, _)| *key == text)?.1 {
        KeyState::Works => None,
        KeyState::Paused => Some(("Paused, or given back to Windows.".into(), false)),
        KeyState::Refused(why) => Some((format!("This key does not work: {why}"), true)),
    }
}
