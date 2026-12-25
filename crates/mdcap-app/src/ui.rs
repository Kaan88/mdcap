//! The library window and recording editor. Media loads and preview decoding run off the window thread.
#[path = "ui/access.rs"]
mod access;
#[path = "ui/bar.rs"]
mod bar;
#[path = "ui/capture_menu.rs"]
pub(crate) mod capture_menu;
#[path = "ui/captures.rs"]
mod captures;
#[path = "ui/cleanup.rs"]
mod cleanup;
#[path = "ui/closer.rs"]
mod closer;
#[path = "ui/closing.rs"]
mod closing;
#[path = "ui/commands.rs"]
mod commands;
#[path = "ui/deliver.rs"]
#[allow(unsafe_code)]
mod deliver;
pub(crate) use deliver::{choose_path_alone, save as save_picture};
#[path = "ui/dialog.rs"]
mod dialog;
#[path = "ui/editor.rs"]
mod editor;
#[path = "ui/export.rs"]
mod export;
#[path = "ui/grid.rs"]
mod grid;
#[path = "ui/library.rs"]
mod library;
#[path = "ui/library_view.rs"]
mod library_view;
#[path = "ui/load.rs"]
mod load;
#[path = "ui/look.rs"]
mod look;
#[path = "ui/notices.rs"]
mod notices;
#[path = "ui/open.rs"]
mod open;
#[path = "ui/outgoing.rs"]
mod outgoing;
#[path = "ui/parts.rs"]
mod parts;
#[path = "ui/playback.rs"]
mod playback;
#[path = "ui/recognise.rs"]
mod recognise;
#[path = "ui/recording.rs"]
mod recording;
#[path = "ui/removal.rs"]
mod removal;
#[path = "ui/repair.rs"]
mod repair;
#[path = "ui/reuse.rs"]
#[allow(unsafe_code)]
mod reuse;
#[path = "ui/settings.rs"]
#[allow(unsafe_code)]
mod settings;
#[path = "ui/shell.rs"]
mod shell;
#[path = "ui/sound.rs"]
mod sound;
#[path = "ui/strip.rs"]
mod strip;
#[cfg(test)]
#[path = "ui/tests.rs"]
pub(crate) mod tests;
#[path = "ui/text.rs"]
mod text;
#[path = "ui/thumbnails.rs"]
mod thumbnails;
#[path = "ui/timeline.rs"]
mod timeline;
#[path = "ui/title.rs"]
mod title;
#[path = "ui/transport.rs"]
mod transport;
#[path = "ui/trim.rs"]
mod trim;
#[path = "ui/trimming.rs"]
mod trimming;
#[path = "ui/updates.rs"]
mod updates;
#[path = "ui/viewer.rs"]
mod viewer;

use mdcap_media::preview_timing::composition_timing;
use mdcap_model::{ids::CaptureId, journal::CaptureKind};
use mdcap_mux::{cut::FrameBoundaries, movie::Movie};
use mdshared_app::backdrop::Backdrop;
use mdshared_text::bitmap::Bitmap;
use mdshared_ui::{
    chrome::WinButton,
    controls::{button, field::FramedField},
    gfx::{Face, Gfx, Painter, Rect},
    glyph,
    host::{self, App, Button, Config, Cx, Event, KeyPress, Presented},
    infobar::Severity,
    keys::KeyName,
    menu::Menu,
    platform,
    textfield::FieldInput,
    tooltip::Tooltip,
    waveform::Peaks,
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

use capture_menu::Ask;
use closing::{CloseProgress, Closer, SaveProgress, SaveStatus};
use load::{FragmentInfo, Loaded, State, check_load, guarded_load, load_entry};
use look::Look;
use notices::{Act, Notice, Notices, Topic};
use recording::{HandleGrab, device_bounds};
use shell::{Part, ShellRects, View, Words};
use transport::{EditPlayback, TICKS_PER_SECOND, Transport};

thread_local! {
    static EDITOR_WORKERS: RefCell<Vec<JoinHandle<()>>> = const { RefCell::new(Vec::new()) };
    static PLACE_WORKERS: RefCell<Vec<JoinHandle<()>>> = const { RefCell::new(Vec::new()) };
    static SOUND_SHUTDOWN: RefCell<Option<(Receiver<()>, Instant)>> = const { RefCell::new(None) };
}

fn track_worker(worker: JoinHandle<()>) {
    EDITOR_WORKERS.with_borrow_mut(|workers| {
        workers.retain(|worker| !worker.is_finished());
        workers.push(worker);
    });
}

fn track_place_worker(worker: JoinHandle<()>) {
    PLACE_WORKERS.with_borrow_mut(|workers| {
        workers.retain(|worker| !worker.is_finished());
        workers.push(worker);
    });
}

fn finish_place_workers() {
    for worker in PLACE_WORKERS.with_borrow_mut(std::mem::take) {
        let _ = worker.join();
    }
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
    finish_place_workers();
    removal::finish_deletions();
    crate::recognise::finish_opening();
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
    /// A worker needs an answer from the user before it goes on.
    Ask(dialog::Asked),
    /// The inbox has accepted requests to serve.
    Open,
    /// A report from one of the Settings page's workers.
    Settings(settings::Note),
    History(io::Result<mdcap_library::History>),
    /// The Repair library action finished.
    Repaired(Result<mdcap_library::Repair, String>),
    /// A thumbnail was made, or could not be.
    Thumbnail(thumbnails::Report),
    /// A report from one of the Library view's workers.
    Library(library_view::Note),
    Item(u64, Box<Msg>),
    /// The document that was saved, or why it was not and whether that was a conflict with
    /// another window's revision.
    AnnotationsSaved(
        mdcap_library::annotations::Document,
        Result<(), (bool, String)>,
    ),
    ScreenshotOutput {
        drag: Option<(u64, mdcap_library::handoff::Handoff)>,
        result: Result<String, String>,
        stale: bool,
    },
    /// The text mode's worker has an answer for it.
    TextRead,
    /// What came of copying text or opening a link: what was done, or why it was not.
    TextNote(Result<String, String>),
    Loaded(Box<Loaded>),
    Preview(Reply),
    Thumb(Reply),
    ThumbStopped,
    SoundStatus(Option<u64>, Result<(), String>),
    Saved(u64, io::Result<()>),
    /// Why something asked of the system for the open capture was not done.
    Refused(String),
    /// Whether the resident took a capture asked for from the Capture menu.
    CaptureAsked(Result<(), String>),
    /// The waveform of a recording's sound, and the file it is of.
    Outline((PathBuf, u64), Arc<Peaks>),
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
    /// The close that waits for the annotations to be saved.
    annotation_close: Option<Closer>,
    /// The close that waits for what is on its way out.
    output_close: Option<Closer>,
    screenshot_strip_drag: Option<(CaptureId, f32, f32)>,
    output_error: Option<String>,
    root: io::Result<PathBuf>,
    state: State,
    look: Look,
    /// The Library is open. Settings covers it and gives it back; see [`Shell::view`].
    in_library: bool,
    /// The title row's words as they were last measured.
    words: Words,
    /// The shell's control under the pointer, and the one a held press began on.
    hover: Option<Part>,
    pressed: Option<Part>,
    search: FramedField,
    search_input: FieldInput,
    search_focused: bool,
    capture_menu: Option<Menu<Ask>>,
    /// Why the last capture asked for here could not be started.
    capture_error: Option<String>,
    notices: Notices,
    /// What the user is asked over the window.
    dialogs: dialog::Dialogs,
    library: library_view::Library,
    /// What the pointer is on in the strip.
    strip_hot: Option<captures::Hit>,
    /// Where the strip's captures are and where it is scrolled to.
    strip: captures::Strip,
    /// The tip of what is under the pointer in a view of one capture: its bar, its strip, what
    /// floats on it.
    tip: Tooltip<viewer::Hit>,
    /// What of such a view is under the pointer, what a held press began on and where, and what
    /// the keyboard is on.
    lit: Option<viewer::Hit>,
    held: Option<(viewer::Hit, (f32, f32))>,
    ring: Option<viewer::Hit>,
    /// The open menu of such a view.
    menu: Option<commands::Open>,
    /// What of the screenshot editor is laid out and open.
    desk: editor::Desk,
    /// A delivery asked for before the capture was open or its edits were saved.
    queued: Option<(CaptureId, commands::Command)>,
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
    /// How the last export ended.
    exported: Option<trimming::Exported>,
    export_range: Option<Range>,
    /// A close was asked for while an export runs.
    close_refused: bool,
    /// What to do next while a piece is being marked, in the timeline's summary.
    hint: Option<String>,
    /// What export writes for the kept pieces it was worked out for.
    written: Option<(Vec<Range>, timeline::Written)>,
    /// The waveform of the open recording is made or being made.
    outline_begun: bool,
    /// That waveform, and of the last ones that were open.
    outline: Option<Arc<Peaks>>,
    outlines: VecDeque<Outline>,
    timeline_words: timeline::Words,
    /// The recording view as it is drawn and hit. `None` while another view is open.
    film: Option<recording::Laid>,
    drag_gesture: u64,
    window_place: mdshared_ui::window_state::Saver,
    last_window_place: Option<mdshared_ui::window_state::WindowState>,
    pending_place: Option<String>,
    latest_place: Arc<std::sync::Mutex<Option<String>>>,
    place_writing: Arc<AtomicBool>,
    place_io: Arc<std::sync::Mutex<()>>,
}

/// A waveform and the file it was made from: its path and its length.
type Outline = ((PathBuf, u64), Arc<Peaks>);

/// What an output that pinned the picture says.
const PINNED: &str = "Pinned to the screen";

const DEFAULT_WINDOW_W: f32 = 1120.;
const DEFAULT_WINDOW_H: f32 = 740.;
const MIN_WINDOW_W: f32 = 560.;
const MIN_WINDOW_H: f32 = 360.;

const PRESENT: &str = "present video";
const TIP: &str = "toolbar tip";
const SHOW_WHEN_ADMITTED: &str = "show when capture is idle";
const ASIDE: &str = "come back after a capture";
const OPEN_DEADLINE: &str = "open recording deadline";
const OPEN_TIMEOUT: Duration = Duration::from_secs(60);
const SAVE_DEADLINE: &str = "close after saving trim";
const WINDOW_PLACE: &str = "save window place";

fn valid_window_place(saved: &str) -> bool {
    mdshared_ui::window_state::WindowState::from_setting(saved)
        .is_some_and(|state| state.rect.w >= MIN_WINDOW_W && state.rect.h >= MIN_WINDOW_H)
}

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
            annotation_close: None,
            output_close: None,
            screenshot_strip_drag: None,
            output_error: None,
            root,
            state: if id.is_some() {
                State::Loading { slow: false }
            } else {
                State::Empty
            },
            look,
            in_library: false,
            words: Words::default(),
            hover: None,
            pressed: None,
            search: shell::search_field(),
            search_input: FieldInput::new(),
            search_focused: false,
            capture_menu: None,
            capture_error: None,
            notices: Notices::default(),
            dialogs: dialog::Dialogs::default(),
            strip_hot: None,
            library: library_view::Library::new(),
            strip: captures::Strip::default(),
            tip: Tooltip::new(),
            lit: None,
            held: None,
            ring: None,
            menu: None,
            desk: editor::Desk::default(),
            queued: None,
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
            exported: None,
            export_range: None,
            close_refused: false,
            hint: None,
            written: None,
            outline_begun: false,
            outline: None,
            outlines: VecDeque::new(),
            timeline_words: timeline::Words::default(),
            film: None,
            drag_gesture: 0,
            window_place: mdshared_ui::window_state::Saver::new(),
            last_window_place: None,
            pending_place: None,
            latest_place: Arc::new(std::sync::Mutex::new(None)),
            place_writing: Arc::new(AtomicBool::new(false)),
            place_io: Arc::new(std::sync::Mutex::new(())),
        }
    }

    fn queue_window_place(&self, place: String) {
        let Ok(root) = &self.root else { return };
        if root.as_os_str().is_empty() {
            return;
        }
        *self.latest_place.lock().unwrap_or_else(|e| e.into_inner()) = Some(place);
        if self.place_writing.swap(true, Ordering::AcqRel) {
            return;
        }
        let root = root.clone();
        let latest = Arc::clone(&self.latest_place);
        let writing = Arc::clone(&self.place_writing);
        let io = Arc::clone(&self.place_io);
        track_place_worker(std::thread::spawn(move || {
            loop {
                let wrote = {
                    let _guard = io.lock().unwrap_or_else(|e| e.into_inner());
                    let next = latest.lock().unwrap_or_else(|e| e.into_inner()).take();
                    if let Some(place) = next {
                        let _ = mdcap_library::write_window_place(&root, &place);
                        true
                    } else {
                        false
                    }
                };
                if !wrote {
                    writing.store(false, Ordering::Release);
                    if latest.lock().unwrap_or_else(|e| e.into_inner()).is_none()
                        || writing.swap(true, Ordering::AcqRel)
                    {
                        break;
                    }
                }
            }
        }));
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

    /// The view that is open. The open capture's kind tells the Editor from the Recording view;
    /// a library with nothing in it opens as the Library.
    fn view(&self) -> View {
        if self.settings.shown {
            return View::Settings;
        }
        if self.in_library {
            return View::Library;
        }
        match &self.state {
            State::Empty => View::Library,
            // Nothing is open: the library itself has a word to say.
            State::Error(_) if self.id.is_none() => View::Library,
            State::Screenshot(_) => View::Editor,
            State::Ready(_) | State::DecoderMissing(..) => View::Recording,
            _ => match self.current_entry() {
                Some(e) if e.capture.kind == CaptureKind::Recording => View::Recording,
                _ => View::Editor,
            },
        }
    }

    /// The shell's rectangles in the window as it is.
    fn rects(&self, cx: &Cx<'_, Msg>) -> ShellRects {
        let (w, h) = cx.size();
        shell::shell(w, h, self.view(), self.words)
    }

    /// The open view's content under its bars, whose top the info bars take.
    fn content(&self, s: &ShellRects) -> Rect {
        match (self.view(), &self.state) {
            (View::Settings, _) => settings::content(s),
            (View::Library, _) => shell::under(s.card, shell::head(s.card)),
            (View::Editor, _) => viewer::stage(s, self.foot()),
            _ => recording::layout(s, 0., None).content,
        }
    }

    /// Brings what is measured in line with the state after an event, a message or a timer: the
    /// title row's words, the info bars, and the size the preview's pictures are made for.
    fn settle(&mut self, cx: &mut Cx<'_, Msg>) {
        let scale = cx.scale();
        let measure = |gfx: &mut Gfx, lay: &mut dyn FnMut(&mut Painter)| {
            let mut bitmap = Bitmap::new(1, 1);
            lay(&mut Painter::new(&mut bitmap, gfx, scale));
        };
        if let Some(gfx) = cx.gfx() {
            measure(gfx, &mut |p| {
                self.words = Words::measure(p);
                self.timeline_words = timeline::Words::measure(p);
            });
        }
        let known = self.history.has_snapshot;
        self.settings
            .set_captures(known.then_some(self.history.entries.len()));
        self.settle_written();
        let content = self.content(&self.rects(cx));
        let notices = self.wanted_notices();
        if let Some(gfx) = cx.gfx() {
            let changed = self
                .notices
                .place(notices, content, scale, |lay| measure(gfx, lay));
            if changed {
                cx.accessibility_changed();
                cx.request_redraw_all();
            }
        }
        self.strip.follow(&self.history, bar::today());
        if self.view() == View::Editor {
            let s = self.rects(cx);
            if let Some(gfx) = cx.gfx() {
                measure(gfx, &mut |p| {
                    let px = p.px();
                    self.lay_editor(&s, px, &mut |face, size, words| {
                        p.measure(face, size, words)
                    });
                });
            }
            self.film = None;
        } else {
            // The Details card is every capture's.
            let details = self.desk.details && self.view() == View::Recording;
            self.desk = editor::Desk {
                details,
                ..Default::default()
            };
            let s = self.rects(cx);
            if let Some(gfx) = cx.gfx() {
                measure(gfx, &mut |p| {
                    self.lay_recording(&s, &mut |face, size, words| p.measure(face, size, words));
                });
            }
        }
        // A thing that is gone cannot keep the keyboard.
        if let (Some(viewer::Hit::Do(_) | viewer::Hit::Dock(_) | viewer::Hit::Text(_)), Some(laid)) =
            (self.ring, &self.desk.laid)
            && !laid.items().iter().any(|(hit, ..)| Some(*hit) == self.ring)
        {
            self.ring = None;
        }
        if self.view() == View::Recording && matches!(self.state, State::Ready(_)) {
            let preview = self.recording_rects(cx).preview;
            self.transport.dimensions(cx, preview);
        }
    }

    /// What the info bars say, worst first.
    fn wanted_notices(&self) -> Vec<Notice> {
        let view = self.view();
        let mut all = if view == View::Editor {
            self.editor_notices()
        } else {
            Vec::new()
        };
        for (topic, error) in [
            (Topic::Delivery, &self.output_error),
            (Topic::Capture, &self.capture_error),
        ] {
            if let Some(error) = error {
                let (title, text) = editor::delivery_words(error);
                all.push(Notice::new(topic, Severity::Error, title, text));
            }
        }
        // A trim that is not saved is news in every view.
        let recording = self.recording_notices().into_iter();
        all.extend(recording.filter(|n| n.topic == Topic::Trim || view == View::Recording));
        if let Some(text) = &self.library.removal.kept {
            all.push(Notice::new(Topic::Removal, Severity::Warning, "", text));
        }
        if self.restart_notice {
            let (title, text) = ("mdcap was updated", "Restart it to carry on.");
            all.push(Notice::new(Topic::Restart, Severity::Warning, title, text).stays());
        }
        let repairable = self.history.damaged != 0 && !self.repairing;
        // The Library says that by itself, with the button where the keyboard finds it.
        let said = repairable && view == View::Library;
        if let Some(text) = self.history.error.as_ref().filter(|_| !said) {
            let (severity, title) = if repairable {
                (Severity::Warning, "Some history could not be read")
            } else if self.repairing {
                (Severity::Info, "")
            } else if text.starts_with("Library repaired") {
                (Severity::Success, "")
            } else {
                (Severity::Warning, "")
            };
            let mut notice = Notice::new(Topic::History, severity, title, text);
            if repairable {
                notice = notice.act(Act::Repair);
            }
            all.push(notice);
        }
        // A newer release is said in every view, with the button that installs it.
        if let Some(bar) = self.settings.updates.bar() {
            let severity = if bar.warning {
                Severity::Warning
            } else {
                Severity::Info
            };
            let act = Act::of_update(bar.act);
            let notice = Notice::new(Topic::Update, severity, &bar.title, bar.text).act(act);
            // What is under way stays until it is over, or stopped.
            let under_way = act == Act::StopUpdate;
            all.push(if under_way { notice.stays() } else { notice });
        }
        if view == View::Settings {
            let (said, warnings) = self.settings.notices();
            if let Some((text, failed)) = said {
                let severity = if failed {
                    Severity::Error
                } else {
                    Severity::Info
                };
                all.push(Notice::new(Topic::Settings, severity, "", text));
            }
            if let Some(text) = warnings {
                let title = "The settings file needs a look";
                let notice = Notice::new(Topic::SettingsFile, Severity::Warning, title, text);
                all.push(notice.act(Act::SettingsFile));
            }
        } else {
            // Settings shows these two in full on its own page.
            for (topic, text) in [
                (Topic::Cleanup, self.settings.cleanup_paused()),
                (Topic::FolderCopies, self.settings.stuck_copies()),
            ] {
                if let Some(text) = text {
                    let notice = Notice::new(topic, Severity::Warning, "", text);
                    all.push(notice.act(Act::Settings));
                }
            }
        }
        all
    }

    /// Sends an event to whoever it is for, from the top down: an open menu, the search field,
    /// the window's own keys, the title row, the info bars, then the open view.
    fn route(&mut self, cx: &mut Cx<'_, Msg>, event: Event) {
        if matches!(
            &event,
            Event::Press { .. } | Event::Release { .. } | Event::Focus(false)
        ) {
            self.drag_gesture = self.drag_gesture.wrapping_add(1);
        }
        if matches!(&event, Event::Moved { .. } | Event::Resize { .. })
            && !cx.hidden()
            && self.pending_place.is_none()
            && !self.closing.requested
        {
            if let Some(state) = mdshared_ui::window_state::capture(cx.window()) {
                self.last_window_place = Some(state);
            }
            let at = self.window_place.changed(cx.now());
            cx.timer_at(WINDOW_PLACE, at);
        }
        if let Event::PointerMove { x, y } = &event {
            self.pointer = (*x, *y);
        }
        if self.dialog_event(cx, &event) {
            return;
        }
        match &event {
            Event::Theme { dark } => return self.apply_appearance(cx, *dark),
            Event::Contrast(_) => return self.apply_appearance(cx, platform::system_is_dark()),
            Event::CloseRequested => return self.request_close(cx),
            Event::Action(action)
                if self.shell_action(cx, action)
                    || self.toast_access(cx, action)
                    || self.library_access(cx, action)
                    || self.capture_action(cx, action)
                    || self.recording_action(cx, action) =>
            {
                cx.accessibility_changed();
                return;
            }
            Event::Focus(true) => self.library_day(),
            _ => {}
        }
        match &event {
            // Coming to the front re-reads the library only when the journal changed since the
            // snapshot: one stat instead of a replay and a walk of every capture directory.
            Event::Focus(true)
                if !self.closing.requested
                    && !self.root.as_ref().is_ok_and(|root| {
                        self.history.unchanged(mdcap_library::journal_stamp(root))
                    }) =>
            {
                self.refresh_history(cx);
            }
            _ => {}
        }
        if self.menu_event(cx, &event)
            || self.command_menu_event(cx, &event)
            || self.page_menu_event(cx, &event)
            || self.toast_event(cx, &event)
            || self.search_event(cx, &event)
            || self.shell_key(cx, &event)
            || self.title_event(cx, &event)
            || self.notice_event(cx, &event)
        {
            return;
        }
        match self.view() {
            View::Settings => self.settings_event(cx, event),
            View::Library => self.library_event(cx, &event),
            _ => {
                if !self.strip_event(cx, &event) && !self.capture_key(cx, &event) {
                    // Each has its own state to answer for; the other's leaves the event alone.
                    self.editor_event(cx, &event);
                    self.recording_event(cx, &event);
                }
            }
        }
    }

    /// Gives an event to the settings page.
    fn settings_event(&mut self, cx: &mut Cx<'_, Msg>, event: Event) {
        let shown = self.settings.shown;
        self.settings.unprotected_open = self.id.filter(|id| self.open_capture() != Some(*id));
        if self.settings.event(event, cx.mods(), self.pointer) {
            self.apply_appearance(cx, platform::system_is_dark());
            cx.accessibility_changed();
        }
        let (x, y) = self.pointer;
        if let Some(cursor) = self.settings.cursor(x, y) {
            cx.set_cursor(cursor);
        }
        if let Some(what) = self.settings.browse.take()
            && let Some(parent) = reuse::hwnd(cx.window())
            && let Some(folder) = deliver::choose_folder(parent, what.title())
        {
            self.settings.browsed(what, folder);
            cx.request_redraw_all();
        }
        if shown != self.settings.shown {
            self.view_changed(cx);
        }
    }

    /// Gives an event to the strip at the left of a capture. Returns whether it was the strip's
    /// alone.
    fn strip_event(&mut self, cx: &mut Cx<'_, Msg>, event: &Event) -> bool {
        let Some(left) = self.rects(cx).left else {
            return false;
        };
        match event {
            Event::PointerMove { x, y } => {
                let at = (*x, *y);
                if let Some((id, from_x, from_y)) = self.screenshot_strip_drag
                    && (x - from_x).hypot(y - from_y) >= 6.
                {
                    self.screenshot_strip_drag = None;
                    self.drag_out(cx, vec![id]);
                }
                if self.strip.pointer(left, Some(at)) {
                    cx.request_redraw_all();
                }
                // What is held in the view goes on over the strip.
                if !left.contains(*x, *y) || self.dragging() {
                    self.strip_hot = None;
                    return false;
                }
                let hot = self.strip.hit(&self.history, left, *x, *y);
                if hot != self.strip_hot {
                    self.strip_hot = hot;
                    cx.request_redraw_all();
                }
                let over = self.strip_tip(left, hot);
                self.hover(cx, hot.map(viewer::Hit::Strip), over, at);
                true
            }
            Event::PointerLeave => {
                self.strip.pointer(left, None);
                self.strip_hot = None;
                cx.request_redraw_all();
                false
            }
            Event::Press {
                x,
                y,
                button: Button::Left,
                ..
            } if !self.closing.requested && left.contains(*x, *y) => {
                self.ring = None;
                self.tip.press(self.lit);
                if self.strip.press_bar(left, *x, *y) {
                    cx.request_redraw_all();
                    return true;
                }
                match self.strip.hit(&self.history, left, *x, *y) {
                    Some(captures::Hit::Library) => self.open_library(cx),
                    Some(captures::Hit::Capture(id)) => {
                        self.select(cx, id);
                        self.screenshot_strip_drag = Some((id, *x, *y));
                    }
                    None => {}
                }
                true
            }
            Event::Press {
                x,
                y,
                button: Button::Right,
                ..
            } if !self.closing.requested && left.contains(*x, *y) => {
                if let Some(captures::Hit::Capture(id)) =
                    self.strip.hit(&self.history, left, *x, *y)
                {
                    self.thumb_menu(cx, id, (*x, *y));
                }
                true
            }
            Event::Release { .. } | Event::PressLost { .. } => {
                self.screenshot_strip_drag = None;
                self.strip.release()
            }
            Event::Wheel { dy, .. } if *dy != 0. && !self.closing.requested => {
                let (x, y) = self.pointer;
                if !left.contains(x, y) {
                    return false;
                }
                self.tip.hide();
                self.strip.wheel(left, *dy);
                cx.request_redraw_all();
                true
            }
            _ => false,
        }
    }

    /// What a thumbnail's tooltip says, beside the strip.
    fn strip_tip(
        &self,
        left: Rect,
        hot: Option<captures::Hit>,
    ) -> Option<mdshared_ui::tooltip::Over<viewer::Hit>> {
        let hit = hot?;
        let captures::Hit::Capture(id) = hit else {
            return None;
        };
        let entry = self.history.entry(id)?;
        Some(mdshared_ui::tooltip::Over {
            key: viewer::Hit::Strip(hit),
            text: captures::tip(entry, bar::today()),
            anchor: self.strip.place(&self.history, left, id)?,
        })
    }

    /// The menu of a thumbnail. It is for the capture it is on, which opens.
    fn thumb_menu(&mut self, cx: &mut Cx<'_, Msg>, id: CaptureId, (x, y): (f32, f32)) {
        self.select(cx, id);
        if self.id != Some(id) {
            // The open one waits for the user's decision, or for its save: no menu for another.
            return;
        }
        let rows = commands::capture_rows(self.can(), None, commands::Pick::Do);
        self.show_menu(cx, rows, commands::Place::At(x, y), None);
    }

    /// Opens the capture before or after the open one in the strip.
    fn select_next(&mut self, cx: &mut Cx<'_, Msg>, down: bool) {
        let entries = &self.history.entries;
        let current = entries.iter().position(|e| Some(e.capture.id) == self.id);
        let index = match current {
            Some(index) if down => index + 1,
            Some(index) => index.saturating_sub(1),
            None => 0,
        };
        if let Some(id) = entries.get(index).map(|e| e.capture.id) {
            self.select(cx, id);
            // The keyboard's place in the strip goes with it.
            if let Some(viewer::Hit::Strip(captures::Hit::Capture(at))) = &mut self.ring {
                *at = id;
            }
        }
    }

    /// Goes to the Library. The open capture stays open under it, with its edits saved as they
    /// are when another capture is chosen.
    fn open_library(&mut self, cx: &mut Cx<'_, Msg>) {
        self.rest_capture(cx);
        self.settings.leave();
        self.enter_library(cx);
        self.in_library = true;
        self.view_changed(cx);
    }

    /// Goes back from the Library to the open capture, if there is one.
    fn leave_library(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.id.is_some() {
            self.in_library = false;
            self.forget_origin();
            self.view_changed(cx);
        }
    }

    /// Opens a capture in its own view.
    fn show_capture(&mut self, cx: &mut Cx<'_, Msg>, id: CaptureId) {
        self.select(cx, id);
        self.settings.leave();
        self.in_library = false;
        self.forget_origin();
        self.reveal(cx, id);
        self.view_changed(cx);
    }

    /// Before another view covers the open capture: playing pauses, a drag in hand ends, and an
    /// edit that was being drawn is given up.
    fn rest_capture(&mut self, cx: &mut Cx<'_, Msg>) {
        self.transport.pause(cx);
        self.release_handle(cx);
        self.screenshot_strip_drag = None;
        if let State::Screenshot(viewer) = &mut self.state {
            viewer.drag(None);
            if viewer.edit.active() {
                viewer.edit.cancel();
                let _ = viewer.render();
            }
        }
    }

    /// Another view is open: nothing of the last one is under the pointer any more.
    fn view_changed(&mut self, cx: &mut Cx<'_, Msg>) {
        self.unlight(cx);
        self.held = None;
        self.ring = None;
        self.close_command_menu(cx);
        self.strip_hot = None;
        self.leave_page(cx);
        cx.accessibility_changed();
        cx.request_redraw_all();
    }

    fn open_settings(&mut self, cx: &mut Cx<'_, Msg>) {
        self.rest_capture(cx);
        self.settings.opened();
        self.schedule_hotkey_status(cx);
        self.view_changed(cx);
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

impl Shell {
    fn receive(&mut self, cx: &mut Cx<'_, Msg>, msg: Msg) {
        let msg = match msg {
            Msg::Item(generation, msg) if generation == self.generation => *msg,
            Msg::Item(..) => return,
            msg => msg,
        };
        let state = match msg {
            Msg::Settings(note) => {
                self.settings.note(note);
                self.update_step(cx);
                self.schedule_hotkey_status(cx);
                self.apply_appearance(cx, platform::system_is_dark());
                // The keys an empty library names, and the storage line's limits.
                if self.view() == View::Library {
                    self.list_captures();
                }
                cx.accessibility_changed();
                return;
            }
            Msg::Ask(asked) => return self.asked(cx, asked),
            Msg::Library(note) => return self.library_note(cx, note),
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
                        self.before_snapshot(&history.entries);
                        self.history.replace(history.entries);
                        self.history.stamp = history.stamp;
                        self.history.damaged = history.damaged;
                        if history.damaged != 0 && !self.repairing {
                            self.history.error = Some(format!(
                                "{} damaged journal {}. Captures listed here are safe. \
                                 Repairing rewrites the journal and keeps a copy.",
                                history.damaged,
                                if history.damaged == 1 {
                                    "record"
                                } else {
                                    "records"
                                }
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
                            self.reveal(cx, id);
                            self.reconcile_screenshot(cx);
                        } else if let Some(first) = self.history.entries.first() {
                            self.select(cx, first.capture.id);
                        } else if let Some(error) = &self.history.error {
                            self.state = State::Error(error.clone());
                        } else {
                            self.state = State::Empty;
                        }
                        self.list_captures();
                        self.measure_captures(cx);
                        self.visible_thumbnails(cx);
                    }
                    Err(error) => self.history_unreadable(&error),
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
            Msg::Thumbnail(report) => {
                if self.history.receive(report) {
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
                        viewer.saved_well();
                        self.start_annotation_save(cx);
                        self.run_queued(cx);
                        self.refresh_history(cx);
                        if !matches!(&self.state, State::Screenshot(viewer) if viewer.dirty())
                            && let Some(closer) = self.annotation_close.take()
                        {
                            self.begin_close(cx, closer, false);
                        } else {
                            self.switch_if_saved(cx);
                        }
                    }
                    Err((conflict, error)) => {
                        if self.annotations_not_saved(conflict, &error) {
                            self.view_changed(cx);
                        }
                    }
                }
                cx.request_redraw_all();
                return;
            }
            Msg::ScreenshotOutput {
                mut result,
                stale,
                drag,
            } => {
                if let Some((gesture, file)) = drag {
                    let can_drag = !self.closing.requested && self.output_close.is_none();
                    if result.is_ok() && can_drag {
                        if gesture == self.drag_gesture {
                            match mdcap_capture::drag_file(file.path()) {
                                Ok(true) => {}
                                Ok(false) => result = Ok("Released too soon. Drag again.".into()),
                                Err(error) => result = Err(format!("The drag failed: {error}")),
                            }
                        } else {
                            result = Ok("Released too soon. Drag again.".into());
                        }
                    }
                    cx.forget_click();
                }
                self.record_screenshot_output(&result);
                let closer = self.close_after_output(result.as_deref() == Ok(PINNED), &result);
                if stale {
                    // The capture is no longer what was loaded. The refusal stays in
                    // its info bar, and one fresh load decides what the capture is now: another
                    // picture, a view-only one, or an error. It is not repeated.
                    self.refresh_history(cx);
                    if let Some(id) = self
                        .id
                        .filter(|_| matches!(self.state, State::Screenshot(_)))
                    {
                        self.reload(cx, id);
                    }
                } else if let Ok(words) = result
                    && !words.is_empty()
                {
                    self.say(cx, words);
                }
                cx.request_redraw_all();
                if let Some(closer) = closer {
                    self.close_for(cx, closer);
                }
                self.switch_if_saved(cx);
                self.reconcile_screenshot(cx);
                return;
            }
            Msg::TextRead => {
                self.text_read();
                cx.request_redraw_all();
                return;
            }
            Msg::TextNote(result) => {
                self.text_note(cx, result);
                cx.request_redraw_all();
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
                self.start_outline(cx);
                self.kick_thumbs(cx);
                return;
            }
            Msg::Thumb(reply) => {
                if self.thumbs.receive(reply)
                    && self.view() == View::Recording
                    && let Some(panel) = self.recording_rects(cx).panel
                {
                    cx.request_redraw(panel.lanes.frames);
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
                        if self.closing.requested {
                            self.close_failed();
                            self.view_changed(cx);
                        }
                    }
                }
                self.finish_close_if_ready(cx);
                self.switch_if_saved(cx);
                cx.request_redraw_all();
                return;
            }
            Msg::Refused(why) => {
                self.output_error = Some(why);
                cx.request_redraw_all();
                return;
            }
            Msg::CaptureAsked(result) => {
                self.capture_asked(cx, result);
                return;
            }
            Msg::Outline(file, peaks) => {
                self.receive_outline(file, peaks);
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
                self.close_refused = false;
                if self.export_range.take().is_none() {
                    self.switch_if_saved(cx);
                    cx.request_redraw_all();
                    return;
                }
                match result {
                    Ok(path) => self.exported = Some(trimming::Exported::Done(path)),
                    Err(_) if cancelled => self.hint = Some("Export cancelled".into()),
                    Err(e) => self.exported = Some(trimming::Exported::Failed(e)),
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
            self.run_queued(cx);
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
                }
                Err(error) => self.playback_failed(cx, Failure::Playback(error.to_string())),
            }
        }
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
        self.watch_library(cx);
        self.refresh_history(cx);
        if let Some(id) = self.id {
            self.start_load(cx, id);
        } else {
            self.state = State::Loading { slow: false };
        }
        // App::start returns directly to the host's first reveal. Check after
        // preparing the window and starting the load workers.
        let saved_place = self
            .root
            .as_deref()
            .ok()
            .and_then(mdcap_library::read_window_place)
            .filter(|saved| valid_window_place(saved));
        if let Some(saved) = &saved_place {
            self.window_place = mdshared_ui::window_state::Saver::new().with_saved(saved);
        }
        let mut deferred = false;
        if self.endpoint.is_some() {
            let admission = reuse::admission(self.instance.as_deref());
            let show = self.admission_gate(admission, cx.now(), true, cx.background());
            if show == reuse::Show::Defer {
                deferred = true;
                cx.hide_window();
                cx.timer_at(
                    SHOW_WHEN_ADMITTED,
                    self.next_admission_check(admission, cx.now()),
                );
            }
        }
        if deferred {
            self.pending_place = saved_place;
        } else if let Some(saved) = &saved_place {
            cx.restore_place(saved);
        }
    }

    fn message(&mut self, cx: &mut Cx<'_, Msg>, msg: Msg) {
        // The pictures of a playing recording change nothing a screen reader reads.
        let picture = matches!(&msg, Msg::Item(_, msg)
            if matches!(**msg, Msg::Preview(_) | Msg::Thumb(_) | Msg::ThumbStopped));
        self.receive(cx, msg);
        if !picture {
            cx.accessibility_changed();
        }
        self.settle(cx);
    }
    fn presented(&mut self, _: &mut Cx<'_, Msg>, report: &Presented) {
        self.transport.presented(report);
    }
    fn timer_fired(&mut self, cx: &mut Cx<'_, Msg>, name: &str) {
        self.search_timer(cx, name);
        self.library_timer(cx, name);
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
        if name == WINDOW_PLACE
            && !cx.hidden()
            && self.pending_place.is_none()
            && !self.closing.requested
        {
            let state = mdshared_ui::window_state::capture(cx.window())
                .or_else(|| self.last_window_place.clone());
            if let Some(place) = self.window_place.settle(cx.now(), state.as_ref()) {
                self.queue_window_place(place);
            }
        }
        if name == ASIDE {
            self.look_for_the_end(cx);
        }
        if name == OPEN_DEADLINE && self.state.note_slow_open() {
            cx.request_redraw_all();
        }
        if name == SAVE_DEADLINE
            && let Some(warning) = self.closing.on_save_deadline(&self.save)
        {
            self.save_error = Some(warning.into());
            // It goes on waiting. The key that does not wait is not Settings'.
            self.show_why();
            self.view_changed(cx);
        }
        self.settle(cx);
    }
    fn event(&mut self, cx: &mut Cx<'_, Msg>, event: Event) {
        self.route(cx, event);
        self.update_step(cx);
        if self.view() != View::Library {
            self.visible_thumbnails(cx);
        }
        // Playing may have stopped: the strip's tiles go on.
        self.kick_thumbs(cx);
        self.settle(cx);
    }
    fn accessibility(
        &mut self,
        cx: &mut Cx<'_, Msg>,
        tree: &mut mdshared_ui::a11y::Tree,
    ) -> mdshared_ui::a11y::accesskit::NodeId {
        use mdshared_ui::a11y;
        let root = tree.root();
        if let Some((card, focus)) = self.dialog_nodes(cx, tree) {
            tree.add(root, a11y::window(cx.title(), cx.scale(), vec![card]));
            return focus;
        }
        let mut children = self.shell_nodes(cx, tree);
        let mut focus = if self.search_focused {
            title::node(Part::Search)
        } else {
            root
        };
        let s = self.rects(cx);
        if self.view().of_capture() {
            children.extend(self.capture_nodes(&s, tree));
            if let Some(at) = self.ring_node().filter(|_| !self.search_focused) {
                focus = at;
            }
        }
        if self.settings.shown {
            let (page, at) = self.settings.accessibility(tree);
            children.extend(page);
            if !self.search_focused {
                focus = at;
            }
        }
        if self.view() == View::Library {
            let (page, at) = self.library_nodes(tree);
            children.extend(page);
            if !self.search_focused {
                focus = at.unwrap_or(focus);
            }
        }
        children.extend(self.library.toasts.nodes(tree));
        children.extend(self.menu_nodes(tree));
        tree.add(root, a11y::window(cx.title(), cx.scale(), children));
        focus
    }

    /// Draws the window: the chrome, the card, the open view on them, then what floats.
    fn draw(&mut self, cx: &mut Cx<'_, Msg>, p: &mut Painter, _: Rect) {
        let (w, h) = cx.size();
        let window = Rect::new(0., 0., w, h);
        let look = self.look;
        let s = self.rects(cx);
        let view = self.view();
        p.fill(window, look.chrome());
        // The backdrop shows through the chrome: the title row, the left column and the corner
        // the card rounds off.
        cx.frost(p, Rect::new(0., 0., w, shell::TITLE_H));
        if let Some(left) = s.left {
            cx.frost(p, left);
            cx.frost(p, Rect::new(s.card.x, s.card.y, look::R_CARD, look::R_CARD));
        }
        shell::draw_card(p, &look, &s);
        if view.of_capture()
            && let Some(left) = s.left
        {
            self.draw_captures(cx, p, left);
        }
        match (view, &self.state) {
            (View::Settings, _) => {
                let keyboard = cx.focused() && !self.search_focused;
                let room = self.notices.room();
                self.settings.draw(p, &look, &s, room, keyboard);
            }
            (View::Library, _) => {
                self.draw_library(p, cx.anim(), (w, h));
                // The page has just worked out what it shows, also while it glides.
                self.visible_thumbnails(cx);
            }
            (View::Editor, _) => {
                let px = p.px();
                self.frame_text(cx.anim(), px);
                self.lay_editor(&s, px, &mut |face, size, words| {
                    p.measure(face, size, words)
                });
                let pose = self.editor_pose(cx);
                self.draw_editor(p, pose);
                self.draw_review_bar(p, cx.anim());
            }
            _ => {
                self.lay_recording(&s, &mut |face, size, words| p.measure(face, size, words));
                let (opening, _) = self.editor_pose(cx);
                self.draw_recording(p, opening);
            }
        }
        self.notices.draw(p, &look);
        self.draw_title(cx, p, &s);
        self.draw_floating(cx, p, &s);
        self.search_input.draw_menu(p, &look.pal, window);
        if let Some(menu) = &mut self.capture_menu {
            menu.draw_in(p, &look.pal, window);
        }
        self.draw_dialog(cx, p);
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        self.retire_sound();
        if let Some(cancel) = &self.exporting {
            cancel.store(true, Ordering::Relaxed);
        }
        self.cancel.store(true, Ordering::Relaxed);
        self.history.thumbnails.stop();
    }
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
    let route = if open.updates {
        reuse::Route::Updates
    } else if open.settings {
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
    if open.updates {
        shell.settings.show_updates();
    }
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
            .size(DEFAULT_WINDOW_W, DEFAULT_WINDOW_H)
            .min_size(MIN_WINDOW_W, MIN_WINDOW_H)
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
