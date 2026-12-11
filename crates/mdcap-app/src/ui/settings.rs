//! Settings in the main window, backed by the lossless per-user store.

use std::{io, path::Path};

use mdcap_model::{
    keytable::{KeyTable, Problem},
    recording::FrameRate,
    settings::{Backdrop, FolderCopyMode, RecordingSound, ScreenshotAfter, Settings, Theme},
};
use mdcap_settings::{Loaded, Store};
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

use super::Msg;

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
const KEY_FIRST: u32 = 1000;
const REMOVE_FIRST: u32 = 100_000;

pub(super) struct PageState {
    form: Form,
    pub(super) settings: Settings,
    store: Option<Store>,
    status: String,
    status_bounds: Rect,
    watch: Option<Watch>,
    new_key: String,
    hotkeys: Vec<(String, String)>,
    pub(super) shown: bool,
}

const UNAVAILABLE: &str = "Not yet available";

fn unavailable(id: u32, label: &str, value: &str) -> Item {
    Item::new(Row::text(id, label, value)).disabled(UNAVAILABLE)
}

fn pages(s: &Settings, new_key: &str, hotkeys: &[(String, String)]) -> Vec<Page> {
    use FolderCopyMode::{All, Explicit, Off};
    let item = Item::new;
    let mut keys = vec![
        item(
            Row::toggle(
                TAKEOVER,
                "Use the Windows capture keys",
                s.windows_key_takeover,
            )
            .help("When enabled, Win+S Search and Win+R Run are disabled after Explorer restarts."),
        ),
        item(Row::action(
            RESTORE,
            "Windows Search, Run and Snipping Tool keys",
            "Restore Windows keys",
        )),
    ];
    for (index, row) in s.keys.rows().iter().enumerate() {
        let Ok(index) = u32::try_from(index) else {
            break;
        };
        let text = row.to_text();
        let status = hotkeys
            .iter()
            .find_map(|(key, status)| (key == &text).then_some(status.as_str()))
            .unwrap_or("");
        keys.push(
            item(Row::text(KEY_FIRST + index, format!("Hotkey {}", index + 1), text).help(status))
                .stacked()
                .button(REMOVE_FIRST + index, "Remove", true),
        );
    }
    keys.push(
        item(
            Row::text(NEW_KEY, "New hotkey", new_key)
                .help("Enter a row such as Ctrl+Shift+F8 = window, quiet."),
        )
        .stacked()
        .button(ADD_KEY, "Add", true),
    );

    vec![
        Page::new("Keys", keys).help_under(),
        Page::new(
            "Screenshots",
            vec![
                item(Row::choice(
                    AFTER,
                    "After a screenshot",
                    &["Annotate in place", "Quiet", "Open editor"],
                    match s.screenshot_after {
                        ScreenshotAfter::Annotate => 0,
                        ScreenshotAfter::Quiet => 1,
                        ScreenshotAfter::Editor => 2,
                    },
                )),
                unavailable(101, "Save format", &format!("{:?}", s.picture_format)),
                unavailable(102, "Image encoding", &format!("{:?}", s.picture_encoding)),
                unavailable(
                    103,
                    "Picture quality",
                    &s.picture_quality
                        .map_or_else(|| "Encoder default".into(), |q| q.to_string()),
                ),
                unavailable(
                    104,
                    "Size presets",
                    &format!("{} configured", s.presets.len()),
                ),
            ],
        ),
        Page::new(
            "Recording",
            vec![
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
                unavailable(105, "Video codec", "H.264 • AV1 and HEVC not yet available"),
                unavailable(106, "Frame rate mode", "Variable"),
                unavailable(107, "HDR recording", "SDR"),
                unavailable(108, "Recording quality", "High"),
            ],
        ),
        Page::new(
            "Library",
            vec![
                item(Row::choice(
                    COPY,
                    "Folder copy",
                    &["All captures", "Explicit saves only", "Off"],
                    match s.folder_copy.mode {
                        All => 0,
                        Explicit => 1,
                        Off => 2,
                    },
                )),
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
                unavailable(
                    109,
                    "Retention age",
                    &format!("{} days", s.retention.max_age_days),
                ),
                unavailable(
                    110,
                    "Library size limit",
                    &format!("{} GB", s.retention.max_bytes / 1_000_000_000),
                ),
                unavailable(
                    111,
                    "Unused captures",
                    &format!("{} days", s.retention.unused_age_days),
                ),
                Item::new(Row::action(301, "Clean library", "Clean now")).disabled(UNAVAILABLE),
                unavailable(
                    112,
                    "Exclude pins from captures",
                    if s.exclude_pins { "On" } else { "Off" },
                ),
                unavailable(
                    113,
                    "Restore pins at startup",
                    if s.restore_pins { "On" } else { "Off" },
                ),
            ],
        ),
        Page::new(
            "Appearance",
            vec![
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
            ],
        ),
        Page::new(
            "About",
            vec![
                item(Row::action(
                    OPEN_FILE,
                    format!("mdcap {}", env!("CARGO_PKG_VERSION")),
                    "Open settings file",
                )),
                unavailable(
                    114,
                    "Check for updates at startup",
                    if s.check_updates_at_start {
                        "On"
                    } else {
                        "Off"
                    },
                ),
                Item::new(Row::action(302, "Updates", "Check now")).disabled(UNAVAILABLE),
            ],
        ),
    ]
}

impl PageState {
    pub(super) fn new() -> Self {
        let settings = Settings::default();
        Self {
            form: Form::new("Settings", pages(&settings, "", &[])),
            settings,
            store: None,
            watch: None,
            new_key: String::new(),
            hotkeys: Vec::new(),
            status: String::new(),
            status_bounds: Rect::new(0., 0., 0., 0.),
            shown: false,
        }
    }

    pub(super) fn start(
        &mut self,
        cx: &mut Cx<'_, Msg>,
        root: Option<&Path>,
        instance: Option<&str>,
    ) {
        match Store::for_run(root, instance) {
            Ok(store) => {
                match Watch::start(store.clone(), cx.proxy()) {
                    Ok(watch) => self.watch = Some(watch),
                    Err(error) => self.status = format!("Live settings updates: {error}"),
                }
                let loaded = store.load();
                self.store = Some(store);
                self.loaded(loaded);
            }
            Err(error) => self.status = error.to_string(),
        }
    }

    pub(super) fn loaded(&mut self, result: io::Result<Loaded>) {
        match result {
            Ok(loaded) => {
                for warning in &loaded.warnings {
                    eprintln!("Settings: {warning}");
                }
                if !loaded.warnings.is_empty() {
                    self.status = loaded.warnings.join(" • ");
                }
                if self.settings != loaded.settings {
                    self.settings = loaded.settings;
                    self.form
                        .set_pages(pages(&self.settings, &self.new_key, &self.hotkeys));
                }
            }
            Err(error) => self.status = error.to_string(),
        }
    }

    pub(super) fn refresh_hotkeys(&mut self, instance: Option<&str>) {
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

    fn refresh_form(&mut self) {
        self.form
            .set_pages(pages(&self.settings, &self.new_key, &self.hotkeys));
    }

    fn change(&mut self, id: u32, value: Value) -> io::Result<()> {
        let store = self
            .store
            .as_ref()
            .ok_or_else(|| io::Error::other("The settings store is unavailable"))?;
        let snapshot = &self.settings;
        let loaded = store.try_update(|settings| apply(settings, snapshot, id, value))?;
        self.loaded(Ok(loaded));
        Ok(())
    }

    fn open_file(&self) -> io::Result<()> {
        let store = self
            .store
            .as_ref()
            .ok_or_else(|| io::Error::other("The settings store is unavailable"))?;
        if !store.path().try_exists()? {
            store.update(|_| {})?;
        }
        std::process::Command::new("notepad.exe")
            .arg(store.path())
            .spawn()?;
        Ok(())
    }

    fn outcome(&mut self, result: Outcome) -> bool {
        let result = match result {
            Outcome::Changed {
                id: NEW_KEY,
                value: Value::Text(text),
            } => {
                self.new_key = text;
                return true;
            }
            Outcome::Changed { id, value } => self.change(id, value),
            Outcome::Action(ADD_KEY) => {
                let text = match self.form.value(NEW_KEY) {
                    Some(Value::Text(text)) => text,
                    _ => self.new_key.clone(),
                };
                let result = self.change(ADD_KEY, Value::Text(text));
                if result.is_ok() {
                    self.new_key.clear();
                    self.refresh_form();
                }
                result
            }
            Outcome::Action(RESTORE) => self.change(TAKEOVER, Value::Bool(false)),
            Outcome::Action(OPEN_FILE) => self.open_file(),
            Outcome::Action(id) if id >= REMOVE_FIRST => self.change(id, Value::Bool(false)),
            Outcome::Closed => {
                self.shown = false;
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

    pub(super) fn reload(&mut self, result: io::Result<()>) {
        if let Some(store) = &self.store {
            self.loaded(result.and_then(|()| store.load()));
        }
    }

    pub(super) fn event(&mut self, event: Event, mods: Mods, pointer: (f32, f32)) -> bool {
        let result = match event {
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
            Event::Action(action) => return self.access_action(action),
            _ => return false,
        };
        self.outcome(result)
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
        if !self.status.is_empty() {
            p.text(
                mdshared_ui::gfx::Face::Ui,
                12.,
                self.status_bounds.x,
                self.status_bounds.cy(),
                &self.status,
                pal.warn,
                self.status_bounds.w,
            );
        }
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
                node.add_action(a11y::accesskit::Action::Increment);
                node.add_action(a11y::accesskit::Action::Decrement);
                node.add_action(a11y::accesskit::Action::SetValue);
            }
            if item.is_disabled() {
                node.set_disabled();
                node.set_description(UNAVAILABLE);
            } else if let Row::Text { help, .. } = row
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
        if !self.status.is_empty() {
            let id = a11y::id("settings-status");
            let mut node = Node::new(Role::Status);
            node.set_label(&self.status);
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
    if !Path::new(text).is_absolute() || text.chars().any(char::is_control) {
        return Err(invalid(
            "Enter an absolute folder path or leave it blank to use the default.",
        ));
    }
    Ok(Some(text.to_owned()))
}

fn apply(settings: &mut Settings, snapshot: &Settings, id: u32, value: Value) -> io::Result<()> {
    match (id, value) {
        (TAKEOVER, Value::Bool(on)) => settings.windows_key_takeover = on,
        (STARTUP, Value::Bool(on)) => settings.start_with_windows = on,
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
        (RECORDINGS, Value::Text(text)) => settings.folder_copy.recordings_folder = folder(text)?,
        (TEMPLATE, Value::Text(text)) if !text.trim().is_empty() => {
            settings.folder_copy.filename_template = text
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
        (COUNTDOWN, Value::Bool(on)) => settings.recording.countdown = on,
        (SILENT, Value::Bool(on)) => settings.silent_recording_stop = on,
        (THEME, Value::Choice(index)) => {
            settings.theme = [Theme::System, Theme::Light, Theme::Dark][index]
        }
        (BACKDROP, Value::Choice(index)) => {
            settings.backdrop = [Backdrop::Off, Backdrop::Mica, Backdrop::Acrylic][index]
        }
        (id, Value::Text(text)) if id == ADD_KEY || (KEY_FIRST..REMOVE_FIRST).contains(&id) => {
            if settings.keys != snapshot.keys {
                return Err(invalid(
                    "Hotkeys changed on disk. Reopen Settings before editing this row.",
                ));
            }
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
            if settings.keys != snapshot.keys
                || settings.keys.remove((id - REMOVE_FIRST) as usize).is_none()
            {
                return Err(invalid(
                    "Hotkeys changed on disk. Reopen Settings before editing this row.",
                ));
            }
        }
        _ => return Err(invalid("Enter a valid setting value.")),
    }
    Ok(())
}

struct Watch {
    stop: mdcap::sys::Owned,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Watch {
    fn start(store: Store, proxy: Proxy<Msg>) -> io::Result<Self> {
        use windows::Win32::{
            Foundation::{HANDLE, WAIT_OBJECT_0},
            System::Threading::{CreateEventW, INFINITE, WaitForMultipleObjects},
        };
        // SAFETY: the event is owned until the worker exits.
        let stop = mdcap::sys::Owned(unsafe { CreateEventW(None, true, false, None) }?);
        let stop_handle = stop.raw().0 as isize;
        let (ready, started) = std::sync::mpsc::sync_channel(1);
        let worker = std::thread::Builder::new()
            .name("ui-settings-watch".into())
            .spawn(move || {
                let watcher = match store.watch() {
                    Ok(watcher) => {
                        let _ = ready.send(Ok(()));
                        watcher
                    }
                    Err(error) => {
                        let _ = ready.send(Err(error));
                        return;
                    }
                };
                let handles = [
                    HANDLE(stop_handle as *mut _),
                    HANDLE(watcher.raw_handle() as *mut _),
                ];
                // SAFETY: the worker owns the watcher and the caller retains the stop event.
                loop {
                    let result = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                    if result == WAIT_OBJECT_0 {
                        break;
                    }
                    let update = if result.0 == WAIT_OBJECT_0.0 + 1 {
                        watcher.rearm()
                    } else {
                        Err(io::Error::last_os_error())
                    };
                    let failed = update.is_err();
                    if !proxy.send(Msg::SettingsChanged(update)) || failed {
                        break;
                    }
                }
            })?;
        let watch = Self {
            stop,
            worker: Some(worker),
        };
        started.recv().map_err(io::Error::other)??;
        Ok(watch)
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

    #[test]
    fn key_edits_validate_without_replacing_concurrent_rows() {
        let before = Settings::default();
        let mut now = before.clone();
        for text in ["PrtSc = select", "S = select", "F8 = record, quiet"] {
            assert!(apply(&mut now, &before, ADD_KEY, Value::Text(text.into())).is_err());
            assert_eq!(now, before);
        }
        apply(
            &mut now,
            &before,
            ADD_KEY,
            Value::Text("F8 = window, quiet".into()),
        )
        .unwrap();
        assert_eq!(now.keys.len(), before.keys.len() + 1);
        assert!(apply(&mut now, &before, REMOVE_FIRST, Value::Bool(false)).is_err());
        assert_eq!(now.keys.len(), before.keys.len() + 1);
    }
}
