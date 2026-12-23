//! The library window and recording editor. Media loads and preview decoding run off the window thread.
#[path = "ui/closing.rs"]
mod closing;
#[path = "ui/deliver.rs"]
#[allow(unsafe_code)]
mod deliver;
#[path = "ui/editor.rs"]
mod editor;
#[path = "ui/export.rs"]
mod export;
#[path = "ui/library.rs"]
mod library;
#[path = "ui/load.rs"]
mod load;
#[path = "ui/look.rs"]
#[allow(dead_code)] // The views still being rebuilt take the rest.
mod look;
#[path = "ui/open.rs"]
mod open;
#[path = "ui/parts.rs"]
#[allow(dead_code)] // As above.
mod parts;
#[path = "ui/playback.rs"]
mod playback;
#[path = "ui/recording.rs"]
mod recording;
#[path = "ui/repair.rs"]
mod repair;
#[path = "ui/reuse.rs"]
#[allow(unsafe_code)]
mod reuse;
#[path = "ui/settings.rs"]
#[allow(unsafe_code)]
mod settings;
#[path = "ui/sound.rs"]
mod sound;
#[path = "ui/strip.rs"]
mod strip;
#[cfg(test)]
#[path = "ui/tests.rs"]
pub(crate) mod tests;
#[path = "ui/transport.rs"]
mod transport;
#[path = "ui/trim.rs"]
mod trim;
#[path = "ui/trimming.rs"]
mod trimming;
#[path = "ui/viewer.rs"]
mod viewer;

use mdcap_media::preview_timing::composition_timing;
use mdcap_model::{ids::CaptureId, journal::CaptureKind};
use mdcap_mux::{cut::FrameBoundaries, movie::Movie};
use mdshared_app::backdrop::Backdrop;
use mdshared_ui::{
    chrome::{self, WinButton},
    controls::{button, icon_button},
    gfx::{Face, Painter, Rect},
    glyph,
    host::{self, App, Button, Config, Cx, Event, Presented},
    keys::KeyName,
    platform, slider,
    theme::Palette,
    tooltip::Tooltip,
    window,
};
#[cfg(test)]
use playback::latest_due;
use playback::{
    Action, CleanPoints, Failure, Frame, PreviewClock, QUEUE_DEPTH, Reply, Worker, clean_points,
    latest_kept_due,
};
use sound::Sound;
use std::{
    cell::RefCell,
    collections::VecDeque,
    ffi::OsString,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::Receiver,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use trim::{Cuts, Frames, Handle, Marks, Range, Saver, Snapshot, Trim};

use closing::{CloseProgress, SaveProgress, SaveStatus};
use load::{FragmentInfo, Loaded, State, check_load, guarded_load, load_entry};
use look::Look;
use recording::{
    HandleGrab, device_bounds, draw_preview, export_rect, preview_rect, strip_rect, transport_rects,
};
use transport::{EditPlayback, TICKS_PER_SECOND, Transport};

thread_local! {
    static EDITOR_WORKERS: RefCell<Vec<JoinHandle<()>>> = const { RefCell::new(Vec::new()) };
    static SOUND_SHUTDOWN: RefCell<Option<(Receiver<()>, Instant)>> = const { RefCell::new(None) };
}

fn track_worker(worker: JoinHandle<()>) {
    EDITOR_WORKERS.with_borrow_mut(|workers| {
        workers.retain(|worker| !worker.is_finished());
        workers.push(worker);
    });
}

fn editor_workers_running() -> bool {
    EDITOR_WORKERS.with_borrow(|workers| workers.iter().any(|worker| !worker.is_finished()))
}

fn finish_sound_shutdown() {
    if let Some((ended, deadline)) = SOUND_SHUTDOWN.with_borrow_mut(Option::take) {
        sound::wait_for_close(ended, deadline);
    }
}

#[allow(unsafe_code)]
pub fn exit(status: i32) -> ! {
    finish_sound_shutdown();
    if editor_workers_running() {
        use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        // SAFETY: This is our own process, after the window loop has exited and
        // the close decision has accounted for the latest trim save.
        unsafe {
            let _ = TerminateProcess(GetCurrentProcess(), status as u32);
        }
    }
    std::process::exit(status)
}

enum Msg {
    /// The inbox has accepted requests to serve.
    Open,
    /// A report from one of the Settings page's workers.
    Settings(settings::Note),
    History(io::Result<mdcap_library::History>),
    /// The Repair library action finished.
    Repaired(Result<mdcap_library::Repair, String>),
    /// A thumbnail batch's report: its id and the jobs it finished.
    Thumbnails(
        u64,
        Vec<(mdcap_library::HistoryEntry, Option<library::Thumbnail>)>,
    ),
    Item(u64, Box<Msg>),
    /// The document that was saved, or why it was not and whether that was a conflict with
    /// another window's revision.
    AnnotationsSaved(
        mdcap_library::annotations::Document,
        Result<(), (bool, String)>,
    ),
    ScreenshotOutput {
        result: Result<String, String>,
        stale: bool,
    },
    Loaded(Box<Loaded>),
    Preview(Reply),
    Thumb(Reply),
    ThumbStopped,
    SoundStatus(Option<u64>, Result<(), String>),
    Saved(u64, io::Result<()>),
    ExportProgress(u8),
    Exported(Result<PathBuf, String>),
}

struct Shell {
    settings: settings::PageState,
    id: Option<CaptureId>,
    next_item: Option<CaptureId>,
    generation: u64,
    history: library::History,
    pointer: (f32, f32),
    endpoint_name: Option<String>,
    endpoint: Option<reuse::Endpoint>,
    /// Open requests accepted from later launches, shared with the endpoint's window.
    inbox: reuse::Inbox,
    instance: Option<String>,
    selection_status: Option<reuse::SelectionStatus>,
    /// The history entry the shown state was loaded from; `None` while nothing is loaded.
    shown_from: Option<mdcap_library::HistoryEntry>,
    /// The capture shown here, marked as in use for the cleaner.
    in_use: Option<mdcap_library::in_use::Open>,
    /// The resident is another build: the window says so instead of waiting for it.
    restart_notice: bool,
    /// Since when the resident has existed without answering the admission question.
    unanswered_since: Option<Instant>,
    /// Since when the window has been kept hidden; sets how often the resident is asked.
    deferred_since: Option<Instant>,
    /// The Repair library action is running.
    repairing: bool,
    screenshot_output: bool,
    annotation_close: bool,
    screenshot_strip_drag: Option<(CaptureId, f32, f32)>,
    output_error: Option<String>,
    root: io::Result<PathBuf>,
    state: State,
    look: Look,
    hover: Option<WinButton>,
    /// The pointer is on the settings gear in the title bar.
    gear_hot: bool,
    pressed: Option<WinButton>,
    /// The screenshot editor's toolbar tip.
    tip: Tooltip<viewer::Hit>,
    /// The screenshot editor's toolbar item under the pointer.
    lit: Option<viewer::Hit>,
    cancel: Arc<AtomicBool>,
    transport: Transport,
    thumbs: strip::Thumbs,
    saver: Option<Saver>,
    /// A trim handle being dragged.
    grab: Option<HandleGrab>,
    /// An unreadable `cuts.txt` on opening.
    note: Option<String>,
    save_error: Option<String>,
    save: SaveProgress,
    closing: CloseProgress,
    exporting: Option<Arc<AtomicBool>>,
    export_progress: u8,
    export_folder: Option<PathBuf>,
    export_note: Option<String>,
    export_range: Option<Range>,
}

const PRESENT: &str = "present video";
const TIP: &str = "toolbar tip";
const SHOW_WHEN_ADMITTED: &str = "show when capture is idle";
const OPEN_DEADLINE: &str = "open recording deadline";
const OPEN_TIMEOUT: Duration = Duration::from_secs(60);
const SAVE_DEADLINE: &str = "close after saving trim";

impl Shell {
    fn new(id: impl Into<Option<CaptureId>>, root: io::Result<PathBuf>, look: Look) -> Self {
        let id = id.into();
        Self {
            settings: settings::PageState::new(),
            id,
            next_item: None,
            generation: 0,
            history: library::History::default(),
            pointer: (0., 0.),
            endpoint_name: None,
            endpoint: None,
            inbox: reuse::Inbox::default(),
            instance: None,
            selection_status: None,
            shown_from: None,
            in_use: None,
            restart_notice: false,
            unanswered_since: None,
            deferred_since: None,
            repairing: false,
            screenshot_output: false,
            annotation_close: false,
            screenshot_strip_drag: None,
            output_error: None,
            root,
            state: if id.is_some() {
                State::Loading { slow: false }
            } else {
                State::Empty
            },
            look,
            hover: None,
            gear_hot: false,
            pressed: None,
            tip: Tooltip::new(),
            lit: None,
            cancel: Arc::new(AtomicBool::new(false)),
            transport: Transport::default(),
            thumbs: strip::Thumbs::default(),
            saver: None,
            grab: None,
            note: None,
            save_error: None,
            save: SaveProgress::default(),
            closing: CloseProgress::default(),
            exporting: None,
            export_progress: 0,
            export_folder: None,
            export_note: None,
            export_range: None,
        }
    }
}

fn caption(w: f32, b: WinButton) -> Rect {
    chrome::win_button_rect(
        w,
        match b {
            WinButton::Close => 0,
            WinButton::Max => 1,
            WinButton::Min => 2,
        },
    )
}

impl Shell {
    fn on_event(&mut self, cx: &mut Cx<'_, Msg>, event: Event) {
        if matches!(
            event,
            Event::Key(_) | Event::Wheel { .. } | Event::Resize { .. } | Event::Scale(_)
        ) {
            // A waiting tip goes too: it would show the old item's words at its old place.
            let shown = self.tip.shown().is_some();
            self.tip.hide();
            if shown {
                cx.request_redraw_all();
            }
        }
        if self.screenshot_input(cx, &event) {
            cx.request_redraw_all();
            return;
        }
        let (w, h) = cx.size();
        let (play, timeline, _) = transport_rects(w, h);
        let ready = matches!(self.state, State::Ready(_));
        match event {
            Event::Resize { .. } | Event::Scale(_) if ready => {
                self.transport.dimensions(cx);
            }
            Event::Theme { dark } => self.apply_appearance(cx, dark),
            Event::Contrast(_) => self.apply_appearance(cx, platform::system_is_dark()),
            Event::PointerMove { x, y } => {
                self.pointer = (x, y);
                if let Some((id, start_x, start_y)) = self.screenshot_strip_drag
                    && (x - start_x).hypot(y - start_y) >= 6.
                {
                    self.screenshot_strip_drag = None;
                    self.drag_screenshot(cx, id);
                }
                if let State::Screenshot(viewer) = &mut self.state
                    && viewer.pan(viewer::Viewer::canvas(w, h), (x, y))
                {
                    cx.request_redraw_all();
                }
                if ready && self.grab.is_some() {
                    self.drag_handle(cx, strip_rect(w, h), x);
                } else if ready && self.transport.slider.drag(timeline, x, y) {
                    self.transport.seek_thumb(cx);
                }
                let over = match &self.state {
                    State::Screenshot(viewer) => viewer.over(w, h, x, y),
                    _ => None,
                };
                // The hover fill follows the pointer; the tip waits until it rests.
                let lit = over.as_ref().map(|o| o.key);
                if lit != self.lit {
                    self.lit = lit;
                    cx.request_redraw_all();
                }
                if self.tip.hover_at(Instant::now(), over, (x, y)) {
                    cx.request_redraw_all();
                }
                if let Some(due) = self.tip.deadline() {
                    cx.timer_at(TIP, due);
                }
                let next = [WinButton::Min, WinButton::Max, WinButton::Close]
                    .into_iter()
                    .find(|b| caption(w, *b).contains(x, y));
                if self.hover != next {
                    self.hover = next;
                    cx.request_redraw_all();
                }
                let gear_hot = gear(w).contains(x, y);
                if self.gear_hot != gear_hot {
                    self.gear_hot = gear_hot;
                    cx.request_redraw_all();
                }
            }
            Event::PointerLeave => {
                self.hover = None;
                self.gear_hot = false;
                self.lit = None;
                self.tip.hover(Instant::now(), None);
                cx.request_redraw_all();
            }
            Event::Press {
                x,
                y,
                button: Button::Left,
                clicks,
            } => {
                if let Some(b) = [WinButton::Min, WinButton::Max, WinButton::Close]
                    .into_iter()
                    .find(|b| caption(w, *b).contains(x, y))
                {
                    self.pressed = Some(b);
                    cx.request_redraw_all();
                } else if gear(w).contains(x, y) {
                    self.open_settings(cx);
                } else if y < chrome::TITLE_H {
                    if clicks == 2 {
                        cx.title_double_click();
                    } else {
                        cx.drag_window();
                    }
                } else if self.closing.requested {
                    // Keep the close controls available while save and export finish.
                } else if self.history.damaged != 0
                    && library::History::repair_button().contains(x, y)
                {
                    self.repair_library(cx);
                    cx.request_redraw_all();
                } else if let Some(id) = self.history.hit(h, x, y) {
                    self.select(cx, id);
                    self.screenshot_strip_drag = Some((id, x, y));
                } else if matches!(self.state, State::Screenshot(_)) {
                    let canvas = viewer::Viewer::canvas(w, h);
                    let hit = match &self.state {
                        State::Screenshot(viewer) => viewer.hit(w, h, x, y),
                        _ => None,
                    };
                    let tool = match hit {
                        Some(viewer::Hit::View(tool)) => Some(tool),
                        _ => None,
                    };
                    if hit.is_some() {
                        self.tip.press(hit);
                    }
                    if hit.is_some() && tool.is_none() {
                        // An annotation item that cannot act now: nothing to do.
                    } else if let Some(tool) = tool {
                        self.screenshot_tool(cx, tool, (canvas.cx(), canvas.cy()));
                    } else if let State::Screenshot(viewer) = &mut self.state
                        && canvas.contains(x, y)
                    {
                        if clicks == 2 {
                            viewer.fit();
                            cx.request_redraw_all();
                        } else {
                            viewer.drag(Some((x, y)));
                        }
                    }
                } else if ready && export_rect(w).contains(x, y) {
                    self.export(cx);
                } else if ready
                    && self.export_folder.is_some()
                    && self.save_error.is_none()
                    && self.note.is_none()
                    && self.exporting.is_none()
                    && x >= library::WIDTH
                    && y >= h - 30.
                {
                    let folder = self.export_folder.clone().unwrap();
                    std::thread::spawn(move || {
                        let _ = std::process::Command::new("explorer.exe")
                            .arg(folder)
                            .spawn();
                    });
                } else if ready && play.contains(x, y) {
                    self.transport.play_pressed = true;
                    cx.request_redraw_all();
                } else if ready && self.transport.duration > 0 && timeline.contains(x, y) {
                    self.transport.slider.press(timeline, x, y);
                    self.transport.seek_thumb(cx);
                } else if ready && self.transport.duration > 0 && self.trim_gestures_allowed() {
                    self.press_strip(cx, strip_rect(w, h), timeline, x, y);
                }
            }
            Event::Release {
                x,
                y,
                button: Button::Left,
                ..
            } => {
                self.screenshot_strip_drag = None;
                if let Some(b) = self.pressed.take() {
                    if caption(w, b).contains(x, y) {
                        match b {
                            WinButton::Close => self.request_close(cx),
                            WinButton::Max => cx.toggle_maximize(),
                            WinButton::Min => cx.minimize(),
                        }
                    }
                    cx.request_redraw_all();
                } else if let State::Screenshot(viewer) = &mut self.state {
                    viewer.drag(None);
                } else if std::mem::take(&mut self.transport.play_pressed) && ready {
                    if play.contains(x, y) {
                        self.transport.toggle(cx);
                    }
                    cx.request_redraw_all();
                } else if self.grab.is_some() {
                    self.release_handle(cx);
                    self.switch_if_saved(cx);
                } else if self.transport.slider.release() {
                    if let Some(target) = self.transport.pending_seek.take() {
                        self.transport.seek(cx, target);
                    } else {
                        self.transport.start_clock(cx);
                    }
                    cx.request_redraw_all();
                }
            }
            Event::Wheel { dy, .. } if dy != 0. && !self.closing.requested => {
                let (x, y) = self.pointer;
                if x < library::WIDTH && y >= library::TOP {
                    self.history.scroll(h, if dy > 0. { -1 } else { 1 });
                    cx.request_redraw_all();
                } else if let State::Screenshot(viewer) = &mut self.state {
                    let canvas = viewer::Viewer::canvas(w, h);
                    if canvas.contains(x, y) {
                        viewer.zoom(canvas, (x, y), if dy > 0. { 1.25 } else { 0.8 });
                        cx.request_redraw_all();
                    }
                }
            }
            Event::Key(k)
                if !k.mods.ctrl
                    && !k.mods.alt
                    && !k.mods.shift
                    && matches!(k.name, Some(KeyName::Up | KeyName::Down)) =>
            {
                let current = self
                    .history
                    .entries
                    .iter()
                    .position(|entry| Some(entry.capture.id) == self.id);
                let index = match (current, k.name) {
                    (Some(index), Some(KeyName::Up)) => index.saturating_sub(1),
                    (Some(index), _) => index + 1,
                    (None, _) => 0,
                };
                if let Some(entry) = self.history.entries.get(index) {
                    self.select(cx, entry.capture.id);
                }
            }
            Event::Key(k)
                if k.mods.ctrl
                    && !k.mods.alt
                    && !k.repeat
                    && matches!(self.state, State::Screenshot(_))
                    && matches!(
                        k.name,
                        Some(KeyName::Char('c' | 's' | '0' | 'r' | '-' | '=' | '+'))
                    ) =>
            {
                let tool = match k.name {
                    Some(KeyName::Char('c')) => viewer::Tool::Copy,
                    Some(KeyName::Char('s')) => viewer::Tool::Save,
                    // Ctrl+R: "Discard my changes and reload", offered after a failed save.
                    Some(KeyName::Char('r')) => viewer::Tool::Reload,
                    Some(KeyName::Char('-')) => viewer::Tool::ZoomOut,
                    Some(KeyName::Char('=' | '+')) => viewer::Tool::ZoomIn,
                    _ => viewer::Tool::Fit,
                };
                let canvas = viewer::Viewer::canvas(w, h);
                self.screenshot_tool(cx, tool, (canvas.cx(), canvas.cy()));
            }
            Event::CloseRequested => self.request_close(cx),
            Event::Key(k)
                if k.name == Some(KeyName::Char('w'))
                    && k.mods.ctrl
                    && k.mods.shift
                    && !k.mods.alt
                    && self.save.status != SaveStatus::Saved
                    && self.save_error.is_some() =>
            {
                self.begin_close(cx, true)
            }
            Event::Key(k)
                if k.name == Some(KeyName::Escape)
                    || (k.name == Some(KeyName::Char('w'))
                        && k.mods.ctrl
                        && !k.mods.shift
                        && !k.mods.alt) =>
            {
                self.request_close(cx)
            }
            Event::Key(k)
                if ready
                    && !self.closing.requested
                    && !k.repeat
                    && k.name == Some(KeyName::Space)
                    && !k.mods.ctrl
                    && !k.mods.alt =>
            {
                self.transport.toggle(cx)
            }
            Event::Key(k)
                if ready
                    && !self.closing.requested
                    && !k.mods.alt
                    && self.trim_gestures_allowed() =>
            {
                let plain = !k.mods.ctrl && !k.mods.shift;
                // A handle in hand is not disturbed by the keyboard.
                let free = self.grab.is_none();
                match k.name {
                    Some(KeyName::Char('i')) if plain && !k.repeat && free => {
                        self.mark(cx, Handle::Start)
                    }
                    Some(KeyName::Char('o')) if plain && !k.repeat && free => {
                        self.mark(cx, Handle::End)
                    }
                    Some(KeyName::Char('i'))
                        if k.mods.shift && !k.mods.ctrl && !k.repeat && free =>
                    {
                        self.mark_cut(cx, Handle::Start)
                    }
                    Some(KeyName::Char('o'))
                        if k.mods.shift && !k.mods.ctrl && !k.repeat && free =>
                    {
                        self.mark_cut(cx, Handle::End)
                    }
                    Some(KeyName::Char('x')) if plain && !k.repeat && free => self.cut_marked(cx),
                    Some(KeyName::Char('x'))
                        if k.mods.shift && !k.mods.ctrl && !k.repeat && free =>
                    {
                        self.restore_cut(cx)
                    }
                    Some(KeyName::Left) if !k.mods.ctrl && free => self.step(cx, false),
                    Some(KeyName::Right) if !k.mods.ctrl && free => self.step(cx, true),
                    Some(KeyName::Char('z')) if k.mods.ctrl && !k.mods.shift => self.undo(cx),
                    Some(KeyName::Char('z')) if k.mods.ctrl && k.mods.shift => self.redo(cx),
                    Some(KeyName::Char('y')) if k.mods.ctrl && !k.mods.shift => self.redo(cx),
                    _ => {}
                }
            }
            Event::PressLost {
                button: Button::Left,
            } => {
                self.pressed = None;
                self.screenshot_strip_drag = None;
                if let State::Screenshot(viewer) = &mut self.state {
                    viewer.drag(None);
                }
                self.release_handle(cx);
                self.switch_if_saved(cx);
                self.transport.play_pressed = false;
                if self.transport.slider.release() {
                    self.transport.start_clock(cx);
                }
                cx.request_redraw_all();
            }
            _ => {}
        }
    }
}
impl Shell {
    fn item_sender(&self, cx: &Cx<'_, Msg>) -> impl Fn(Msg) + use<> {
        let generation = self.generation;
        let proxy = cx.proxy();
        move |message| {
            proxy.send(Msg::Item(generation, Box::new(message)));
        }
    }

    fn open_settings(&mut self, cx: &mut Cx<'_, Msg>) {
        self.transport.pause(cx);
        self.settings.opened();
        self.schedule_hotkey_status(cx);
        cx.accessibility_changed();
        cx.request_redraw_all();
    }

    fn schedule_hotkey_status(&self, cx: &mut Cx<'_, Msg>) {
        if self.settings.shown {
            cx.timer_at(
                "settings-hotkeys",
                Instant::now() + Duration::from_millis(350),
            );
        }
    }

    fn apply_appearance(&mut self, cx: &mut Cx<'_, Msg>, system_dark: bool) {
        use mdcap_model::settings::{Backdrop as Style, Theme};
        let dark = match self.settings.settings.theme {
            Theme::System => system_dark,
            Theme::Light => false,
            Theme::Dark => true,
        };
        self.look = Look::system(dark, cx.high_contrast());
        self.settings.set_high_contrast(self.look.high_contrast);
        cx.set_dark(dark);
        let backdrop = match self.settings.settings.backdrop {
            Style::Off => Backdrop::Off,
            Style::Mica => Backdrop::Mica,
            Style::Acrylic => Backdrop::Acrylic,
        };
        cx.set_backdrop(backdrop, &self.look.pal);
        cx.request_redraw_all();
    }
}

impl App for Shell {
    type Message = Msg;
    fn start(&mut self, cx: &mut Cx<'_, Msg>) {
        self.settings
            .start(cx, self.root.as_deref().ok(), self.instance.as_deref());
        self.schedule_hotkey_status(cx);
        self.apply_appearance(cx, platform::system_is_dark());
        if let Some(name) = self.endpoint_name.take() {
            match reuse::Endpoint::new(&name, cx.proxy(), self.inbox.clone()) {
                Ok(endpoint) => self.endpoint = Some(endpoint),
                Err(error) => {
                    eprintln!("Cannot receive Open requests: {error}");
                    cx.exit();
                    return;
                }
            }
        }
        self.publish_selection(None);
        if let Ok(root) = self.root.as_ref().cloned() {
            // What a killed window or a killed Save As left behind, removed by identity.
            track_worker(std::thread::spawn(move || {
                reuse::sweep_stale_status(&root);
                if let Err(error) = mdcap_library::sweep_save_as(&root) {
                    eprintln!("Cannot sweep Save As leftovers: {error}");
                }
                // Outgoing files nobody is offered any more. Never one the clipboard names.
                let outgoing = mdcap_library::handoff::sweep(&root, &crate::annotation::advertised);
                for name in outgoing.foreign {
                    eprintln!("Left {name:?} in the handoff folder: mdcap did not write it");
                }
            }));
        }
        self.refresh_history(cx);
        if let Some(id) = self.id {
            self.start_load(cx, id);
        } else {
            self.state = State::Loading { slow: false };
        }
        // App::start returns directly to the host's first reveal. Check after
        // preparing the window and starting the load workers.
        if self.endpoint.is_some() {
            let admission = reuse::admission(self.instance.as_deref());
            let show = self.admission_gate(admission, cx.now(), true, cx.background());
            if show == reuse::Show::Defer {
                cx.hide_window();
                cx.timer_at(
                    SHOW_WHEN_ADMITTED,
                    self.next_admission_check(admission, cx.now()),
                );
            }
        }
    }

    fn message(&mut self, cx: &mut Cx<'_, Msg>, msg: Msg) {
        let msg = match msg {
            Msg::Item(generation, msg) if generation == self.generation => *msg,
            Msg::Item(..) => return,
            msg => msg,
        };
        let state = match msg {
            Msg::Settings(note) => {
                self.settings.note(note);
                self.schedule_hotkey_status(cx);
                self.apply_appearance(cx, platform::system_is_dark());
                cx.accessibility_changed();
                return;
            }
            Msg::Open => {
                let requests = self.inbox.take();
                self.serve_opens(cx, requests);
                return;
            }
            Msg::History(result) => {
                self.history.reading = false;
                if std::mem::take(&mut self.history.refresh_requested) {
                    self.refresh_history(cx);
                }
                match result {
                    Ok(history) => {
                        self.history.replace(history.entries);
                        self.history.stamp = history.stamp;
                        self.history.damaged = history.damaged;
                        if history.damaged != 0 && !self.repairing {
                            self.history.error = Some(format!(
                                "Library partially read. {} damaged journal records. Repair \
                                 library removes them and keeps a copy of the journal.",
                                history.damaged
                            ));
                        } else if history.damaged == 0
                            && self
                                .history
                                .error
                                .as_ref()
                                .is_some_and(|error| !error.starts_with("Library repaired"))
                        {
                            self.history.error = None;
                        }
                        if let Some(id) = self.id {
                            self.history.reveal(cx.size().1, id);
                            self.reconcile_screenshot(cx);
                        } else if let Some(first) = self.history.entries.first() {
                            self.select(cx, first.capture.id);
                        } else if let Some(error) = &self.history.error {
                            self.state = State::Error(error.clone());
                        } else {
                            self.state = State::Empty;
                        }
                        self.visible_thumbnails(cx);
                    }
                    Err(error) if self.id.is_none() => {
                        self.state = State::Error(format!("Cannot read the library: {error}"))
                    }
                    Err(error) => self.history.error = Some(format!("Cannot refresh: {error}")),
                }
                cx.request_redraw_all();
                return;
            }
            Msg::Repaired(result) => {
                self.repairing = false;
                self.history.error = Self::repair_note(&result);
                // The journal file was replaced: read it again whatever the stamp says.
                self.refresh_history(cx);
                cx.request_redraw_all();
                return;
            }
            Msg::Thumbnails(batch, thumbnails) => {
                if self.history.finish_batch(batch, thumbnails) {
                    self.visible_thumbnails(cx);
                    cx.request_redraw_all();
                }
                return;
            }
            Msg::AnnotationsSaved(document, result) => {
                let State::Screenshot(viewer) = &mut self.state else {
                    return;
                };
                viewer.saving = false;
                match result {
                    Ok(()) => {
                        viewer.saved = document;
                        viewer.save_failure = None;
                        viewer.discard_on_close = false;
                        if viewer.note.starts_with("Annotation save failed:")
                            || viewer.note == "Wait for the annotations to save before sharing"
                        {
                            viewer.note.clear();
                        }
                        self.start_annotation_save(cx);
                        self.refresh_history(cx);
                        if !matches!(&self.state, State::Screenshot(viewer) if viewer.dirty())
                            && std::mem::take(&mut self.annotation_close)
                        {
                            self.begin_close(cx, false);
                        } else {
                            self.switch_if_saved(cx);
                        }
                    }
                    Err((conflict, error)) => {
                        // The edits stay on screen either way. A close that was waiting for
                        // this save is not repeated behind the user's back: the next close
                        // discards, and the note says so.
                        let closing = std::mem::take(&mut self.annotation_close);
                        self.next_item = None;
                        viewer.save_failed(conflict, &error, closing);
                    }
                }
                cx.request_redraw_all();
                return;
            }
            Msg::ScreenshotOutput { result, stale } => {
                self.record_screenshot_output(&result);
                if stale {
                    // The capture is no longer what was loaded. The refusal stays in the
                    // title bar, and one fresh load decides what the capture is now: another
                    // picture, a view-only one, or an error. It is not repeated.
                    self.refresh_history(cx);
                    if let Some(id) = self
                        .id
                        .filter(|_| matches!(self.state, State::Screenshot(_)))
                    {
                        self.reload(cx, id);
                    }
                } else if let State::Screenshot(viewer) = &mut self.state {
                    viewer.note = result.unwrap_or_else(|error| error);
                }
                cx.request_redraw_all();
                self.switch_if_saved(cx);
                self.reconcile_screenshot(cx);
                return;
            }
            Msg::Item(..) => return,
            Msg::Loaded(loaded) if matches!(self.state, State::Loading { .. }) => {
                if let Some(id) = self.id.filter(|_| self.superseded(loaded.entry.as_ref())) {
                    // The result describes an entry the snapshot has moved past: load the
                    // current one instead of showing it, picture or error alike.
                    self.reload(cx, id);
                    return;
                }
                cx.cancel_timer(OPEN_DEADLINE);
                self.shown_from = loaded.entry;
                loaded.state
            }
            Msg::Loaded(_) => return,
            Msg::Preview(reply) => {
                self.receive_preview(cx, reply);
                self.kick_thumbs(cx);
                return;
            }
            Msg::Thumb(reply) => {
                if self.thumbs.receive(reply) {
                    let (w, h) = cx.size();
                    cx.request_redraw(strip_rect(w, h));
                }
                self.kick_thumbs(cx);
                return;
            }
            Msg::SoundStatus(generation, result) => {
                let transport = &mut self.transport;
                if transport.sound_status(generation, result) {
                    if transport.sound_error.is_none() {
                        transport.sound_heard(cx);
                    }
                    cx.request_redraw_all();
                }
                return;
            }
            Msg::ThumbStopped => {
                self.thumbs.stopped();
                self.kick_thumbs(cx);
                return;
            }
            Msg::Saved(edit, result) => {
                if !self.save.acknowledge(edit, &result) {
                    return;
                }
                cx.cancel_timer(SAVE_DEADLINE);
                match result {
                    Ok(()) => {
                        self.save_error = None;
                        self.note = None;
                    }
                    Err(e) => {
                        self.save_error = Some(format!("The trim could not be saved: {e}"));
                    }
                }
                self.finish_close_if_ready(cx);
                self.switch_if_saved(cx);
                cx.request_redraw_all();
                return;
            }
            Msg::ExportProgress(progress) => {
                self.export_progress = progress;
                cx.request_redraw_all();
                return;
            }
            Msg::Exported(result) => {
                let cancelled = self
                    .exporting
                    .take()
                    .is_some_and(|c| c.load(Ordering::Relaxed));
                if self.export_range.take().is_none() {
                    self.switch_if_saved(cx);
                    cx.request_redraw_all();
                    return;
                }
                match result {
                    Ok(path) => {
                        self.export_folder = path.parent().map(Path::to_path_buf);
                        self.export_note = Some(format!(
                            "Exported {} — click here to open the folder.",
                            path.file_name().unwrap_or_default().to_string_lossy()
                        ));
                    }
                    Err(_) if cancelled => self.export_note = Some("Export cancelled.".into()),
                    Err(e) => self.export_note = Some(format!("Export failed: {e}")),
                }
                self.switch_if_saved(cx);
                cx.request_redraw_all();
                return;
            }
        };
        self.state = state;
        if matches!(
            self.state,
            State::Ready(_) | State::Screenshot(_) | State::DecoderMissing(..)
        ) {
            self.publish_selection(self.id);
        }
        if matches!(self.state, State::Screenshot(_)) {
            cx.set_title("Screenshot - mdcap");
        }
        if let State::Ready(clip) = &self.state {
            cx.set_title(&format!("{} - mdcap", clip.title));
            self.transport.duration = clip.duration;
            let saved = match &clip.cuts.cuts {
                Cuts::Kept(kept) => clip.frames.normalize_kept(kept),
                _ => Vec::new(),
            };
            self.transport.trim = Trim::with_kept(clip.duration, &saved);
            // The first picture is the in point.
            self.transport.position = self.transport.trim.range().start;
            match &clip.cuts.cuts {
                Cuts::Corrupt(why) => {
                    self.note = Some(format!(
                        "cuts.txt could not be understood ({why}); the whole clip is shown."
                    ));
                }
                Cuts::Unreadable(why) => {
                    // The file may be fine: nothing is written until it can be read.
                    self.note = Some(format!(
                        "cuts.txt could not be read ({why}). Existing cuts will be preserved."
                    ));
                }
                _ => {}
            }
            let State::Ready(clip) = &self.state else {
                return;
            };
            let proxy = self.item_sender(cx);
            match Worker::start_indexed(
                clip.path.clone(),
                Arc::clone(&clip.movie),
                Arc::clone(&clip.keys),
                move |reply| {
                    proxy(Msg::Preview(reply));
                },
                || {},
            ) {
                Ok(worker) => {
                    self.transport.worker = Some(worker);
                    let proxy = self.item_sender(cx);
                    match Sound::start(
                        clip.path.clone(),
                        Arc::clone(&clip.movie),
                        move |generation, result| {
                            proxy(Msg::SoundStatus(generation, result));
                        },
                    ) {
                        Ok(sound) => self.transport.sound = sound,
                        Err(error) => {
                            self.transport.sound_error =
                                Some(format!("Preview sound unavailable. {error}"))
                        }
                    }
                    self.transport.dimensions(cx);
                }
                Err(error) => self.playback_failed(cx, Failure::Playback(error.to_string())),
            }
        }
        cx.request_redraw_all();
    }
    fn presented(&mut self, _: &mut Cx<'_, Msg>, report: &Presented) {
        self.transport.presented(report);
    }
    fn timer_fired(&mut self, cx: &mut Cx<'_, Msg>, name: &str) {
        if name == TIP && self.tip.tick(Instant::now()) {
            cx.request_redraw_all();
        }
        if name == "settings-hotkeys" && self.settings.shown {
            self.settings.refresh_hotkeys(self.instance.as_deref());
            cx.accessibility_changed();
            cx.request_redraw_all();
        }
        if name == PRESENT {
            self.transport.refresh(cx);
            self.kick_thumbs(cx);
        }
        if name == SHOW_WHEN_ADMITTED {
            self.show_when_admitted(cx);
        }
        if name == OPEN_DEADLINE && self.state.note_slow_open() {
            cx.request_redraw_all();
        }
        if name == SAVE_DEADLINE
            && let Some(warning) = self.closing.on_save_deadline(&self.save)
        {
            self.save_error = Some(warning.into());
            cx.request_redraw_all();
        }
    }
    fn event(&mut self, cx: &mut Cx<'_, Msg>, event: Event) {
        if matches!(&event, Event::Key(k) if k.mods.ctrl && k.name == Some(KeyName::Char(',')))
            || matches!(&event, Event::Action(action) if action.target_node == mdshared_ui::a11y::id("open-settings"))
        {
            self.open_settings(cx);
            return;
        }
        if let Event::PointerMove { x, y } = &event {
            self.pointer = (*x, *y);
        }
        if self.settings.shown {
            let title = matches!(&event, Event::Press { y, .. } | Event::Release { y, .. } | Event::PointerMove { y, .. } if *y < chrome::TITLE_H)
                || self.pressed.is_some();
            if !title
                && !matches!(
                    &event,
                    Event::CloseRequested | Event::Theme { .. } | Event::Contrast(_)
                )
            {
                self.settings.unprotected_open =
                    self.id.filter(|id| self.open_capture() != Some(*id));
                if self.settings.event(event, cx.mods(), self.pointer) {
                    self.apply_appearance(cx, platform::system_is_dark());
                    cx.accessibility_changed();
                }
                if std::mem::take(&mut self.settings.choose_folder)
                    && let Some(parent) = reuse::hwnd(cx.window())
                    && let Some(folder) = deliver::choose_folder(
                        parent,
                        "Choose the folder for the recordings that still owe a copy",
                    )
                {
                    self.settings.copy_stuck(Some(folder));
                }
                return;
            }
        }
        // Coming to the front re-reads the library only when the journal changed since the
        // snapshot: one stat instead of a replay and a walk of every capture directory.
        if matches!(event, Event::Focus(true))
            && !self.closing.requested
            && !self
                .root
                .as_ref()
                .is_ok_and(|root| self.history.unchanged(mdcap_library::journal_stamp(root)))
        {
            self.refresh_history(cx);
        }
        self.on_event(cx, event);
        self.visible_thumbnails(cx);
        // Playing may have stopped: the strip's tiles go on.
        self.kick_thumbs(cx);
    }
    fn accessibility(
        &mut self,
        cx: &mut Cx<'_, Msg>,
        tree: &mut mdshared_ui::a11y::Tree,
    ) -> mdshared_ui::a11y::accesskit::NodeId {
        use mdshared_ui::a11y;
        let root = tree.root();
        let (children, focus) = if self.settings.shown {
            self.settings.accessibility(tree)
        } else {
            let id = a11y::id("open-settings");
            tree.add(
                id,
                a11y::button("Open settings", "open-settings", gear(cx.size().0), false),
            );
            (vec![id], root)
        };
        tree.add(root, a11y::window(cx.title(), cx.scale(), children));
        focus
    }

    fn draw(&mut self, cx: &mut Cx<'_, Msg>, p: &mut Painter, _: Rect) {
        let (w, h) = cx.size();
        let pal = self.look.pal;
        p.fill(Rect::new(0., 0., w, h), pal.pane);
        let title = Rect::new(0., 0., w, chrome::TITLE_H);
        p.fill(title, pal.title);
        cx.frost(p, title);
        let restart = self
            .restart_notice
            .then(|| mdcap_proto::RESTART_NOTICE.to_string());
        let cleanup = self.settings.cleanup_paused();
        let stuck = self.settings.stuck_copies();
        if let Some(status) = self
            .output_error
            .as_ref()
            .or(restart.as_ref())
            .or(self.history.error.as_ref())
            .or(cleanup.as_ref())
            .or(stuck.as_ref())
        {
            p.text(
                Face::Ui,
                12.,
                100.,
                title.cy(),
                status,
                pal.warn,
                (w - 250.).max(0.),
            );
        }
        p.text(
            Face::Semibold,
            13.,
            16.,
            title.cy(),
            "mdcap",
            pal.text,
            150.,
        );
        for b in [WinButton::Min, WinButton::Max, WinButton::Close] {
            chrome::draw_win_button(
                p,
                &pal,
                b,
                caption(w, b),
                cx.maximized(),
                self.hover == Some(b),
                self.pressed == Some(b),
            );
        }
        let mut max = caption(w, WinButton::Max);
        if !cx.maximized() {
            max.y += window::EDGE;
            max.h -= window::EDGE;
        }
        cx.set_maximize_button(Some(max));
        if self.settings.shown {
            self.settings.draw(p, &pal, w, h);
            return;
        }
        // The toolkit's gear, with its hover, in place of a text glyph that fonts draw apart.
        let gear = gear(w);
        let look = button::Look {
            hovered: self.gear_hot,
            ..Default::default()
        };
        icon_button::draw(p, &pal, gear.inset(4.), glyph::GEAR, look);
        let row = Rect::new(0., chrome::TITLE_H, w, 44.);
        p.fill(row, pal.bar);
        cx.frost(p, row);
        p.text(Face::Semibold, 13., 16., row.cy(), "Recent", pal.text, 120.);
        self.history.draw(p, &pal, h, self.id);
        if self.history.damaged != 0 {
            let button = library::History::repair_button();
            p.rbox(button, 4., pal.field);
            p.text_center(
                Face::Ui,
                11.,
                button,
                if self.repairing {
                    "Repairing\u{2026}"
                } else {
                    "Repair library"
                },
                pal.warn,
            );
        }
        if let State::Screenshot(viewer) = &self.state {
            // A key or a resize can move items under a pointer at rest: the fill goes to
            // what is under the pointer now, never to where the lit item used to be.
            let lit = self.lit.and_then(|_| {
                viewer
                    .over(w, h, self.pointer.0, self.pointer.1)
                    .map(|o| o.key)
            });
            viewer.draw(p, &pal, w, h, lit);
            if let Some(tip) = self.tip.shown() {
                mdshared_ui::overlay::Bubble::tip(p, &tip.text, tip.anchor, w, h).draw(p, &pal);
            }
            return;
        }
        if let Some(clip) = self.state.clip() {
            p.text(
                Face::Ui,
                13.,
                library::WIDTH + 24.,
                row.cy(),
                &clip.title,
                pal.text,
                (w - library::WIDTH - 152.).max(0.),
            );
        }
        if matches!(self.state, State::Ready(_)) {
            // Export leads the trim view; while it runs the same place cancels it.
            let (icon, label, kind) = if self.exporting.is_some() {
                (glyph::CLOSE, "Cancel", button::Kind::Secondary)
            } else {
                (glyph::DOWNLOAD, "Export", button::Kind::Primary)
            };
            button::draw_with_icon(
                p,
                &pal,
                export_rect(w),
                Some(icon),
                label,
                kind,
                button::Look::default(),
            );
        }
        let preview = if self.state.clip().is_some() {
            preview_rect(w, h)
        } else {
            viewer::Viewer::canvas(w, h).inset(12.)
        };
        draw_preview(
            p,
            &pal,
            preview,
            &self.state,
            self.transport.displayed.as_ref(),
        );
        let warning = self
            .state
            .clip()
            .and_then(|clip| clip.fragmented.as_ref())
            .and_then(FragmentInfo::warning);
        if let Some(error) = self
            .transport
            .error
            .as_deref()
            .or(self.transport.sound_error.as_deref())
            .or(warning.as_deref())
        {
            p.text(
                Face::Ui,
                12.,
                preview.x,
                preview.bottom() + 14.,
                error,
                pal.text,
                preview.w,
            );
        }
        if matches!(self.state, State::Ready(_)) {
            let (play, timeline, time) = transport_rects(w, h);
            let (icon, label) = if self.transport.play {
                (glyph::PAUSE, "Pause")
            } else {
                (glyph::PLAY, "Play")
            };
            button::draw_with_icon(
                p,
                &pal,
                play,
                Some(icon),
                label,
                button::Kind::Secondary,
                button::Look {
                    pressed: self.transport.play_pressed,
                    ..Default::default()
                },
            );
            slider::draw(
                p,
                &pal,
                timeline,
                &self.transport.slider,
                slider::Look {
                    pressed: self.transport.slider.dragging(),
                    disabled: self.transport.duration == 0,
                    ..Default::default()
                },
            );
            self.draw_strip(p, strip_rect(w, h), h);
            let position = self
                .transport
                .displayed
                .as_ref()
                .map_or(0, |frame| frame.pts);
            let timecode = format!(
                "{:.3} / {:.3} s",
                position as f64 / TICKS_PER_SECOND,
                self.transport.duration as f64 / TICKS_PER_SECOND
            );
            p.text(
                Face::Ui,
                12.,
                time.x,
                time.cy(),
                &timecode,
                pal.muted,
                time.w,
            );
        } else if self.closing.requested || self.save_error.is_some() {
            self.draw_footer(p, strip_rect(w, h), h, String::new);
        }
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        self.retire_sound();
        if let Some(cancel) = &self.exporting {
            cancel.store(true, Ordering::Relaxed);
        }
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(batch) = &self.history.batch {
            batch.cancel.store(true, Ordering::Relaxed);
        }
    }
}
fn gear(width: f32) -> Rect {
    let close = caption(width, WinButton::Min);
    Rect::new(close.x - 49., 0., 44., chrome::TITLE_H)
}

pub fn run(args: Vec<OsString>) -> i32 {
    let Some(open) = reuse::Open::parse(&args) else {
        return mdcap_proto::exit::BAD_ARGUMENTS;
    };
    let root = open
        .library
        .map_or_else(mdcap_library::default_root, Ok)
        .and_then(|root| {
            std::fs::create_dir_all(&root)?;
            root.canonicalize()
        });
    let route = if open.settings {
        reuse::Route::Settings
    } else {
        open.id.into()
    };
    let launch = match &root {
        Ok(root) => match reuse::rendezvous(root, open.instance, route) {
            Ok(reuse::Launch::Forwarded) => return mdcap_proto::exit::OK,
            Ok(launch) => Some(launch),
            Err(error) => {
                reuse::notify(&error);
                return mdcap_proto::exit::FAILED;
            }
        },
        Err(_) => None,
    };
    let dark = platform::system_is_dark();
    let mut shell = Shell::new(open.id, root, Look::new(dark));
    shell.instance = open.instance.map(str::to_owned);
    shell.settings.shown = open.settings;
    if let Some(reuse::Launch::Host { name, .. }) = &launch {
        shell.endpoint_name = Some(name.clone());
        shell.selection_status = shell
            .root
            .as_ref()
            .ok()
            .and_then(|root| reuse::SelectionStatus::new(root).ok());
    }
    let title = open
        .instance
        .map_or_else(|| "mdcap".into(), |name| format!("mdcap ({name})"));
    match host::run(
        Config::new(&title)
            .size(1120., 740.)
            .min_size(560., 360.)
            .dark(dark)
            .background_from_env(),
        shell,
    ) {
        Ok(()) => mdcap_proto::exit::OK,
        Err(e) => {
            eprintln!("Window: {e}");
            mdcap_proto::exit::FAILED
        }
    }
}
