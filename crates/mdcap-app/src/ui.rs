//! The library window and recording editor. Media loads and preview decoding run off the window thread.
#[path = "ui/cleanup.rs"]
mod cleanup;
#[path = "ui/export.rs"]
mod export;
#[path = "ui/library.rs"]
#[allow(unsafe_code)]
mod library;
pub(crate) use library::{choose_path_alone, save as save_picture};
#[path = "ui/closer.rs"]
mod closer;
#[path = "ui/playback.rs"]
mod playback;
#[path = "ui/recognise.rs"]
mod recognise;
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
#[path = "ui/trim.rs"]
mod trim;
#[path = "ui/updates.rs"]
mod updates;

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
    theme::{DARK, LIGHT, Palette},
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

thread_local! {
    static EDITOR_WORKERS: RefCell<Vec<JoinHandle<()>>> = const { RefCell::new(Vec::new()) };
    static SOUND_SHUTDOWN: RefCell<Option<(Receiver<()>, Instant)>> = const { RefCell::new(None) };
}

/// One line naming a capture for the repair's question.
fn capture_line(capture: &mdcap_model::journal::Capture) -> String {
    let kind = match capture.kind {
        CaptureKind::Recording => "Recording",
        _ => "Screenshot",
    };
    let name = [capture.title.trim(), capture.app.trim()]
        .into_iter()
        .find(|text| !text.is_empty())
        .map_or_else(|| capture.id.to_text(), String::from);
    format!("{kind}, {} x {}: {name}", capture.width, capture.height)
}

/// The question a repair asks before it keeps captures deleted.
fn keep_deleted_question(deleted: &[mdcap_model::journal::Capture]) -> String {
    const SHOWN: usize = 8;
    let mut text = String::from(
        "The damaged part of the library's journal includes the deletion of these captures, \
         which the library still lists:\n\n",
    );
    for capture in deleted.iter().take(SHOWN) {
        text.push_str("  ");
        text.push_str(&capture_line(capture));
        text.push('\n');
    }
    if deleted.len() > SHOWN {
        text.push_str(&format!("  and {} more\n", deleted.len() - SHOWN));
    }
    text.push_str(
        "\nRepairing completes their deletion: they leave the library. Without the repair \
         nothing changes and they stay listed.\n\nRepair the library and delete them?",
    );
    text
}

/// Ask the user whether the repair may keep these captures deleted. Declined without asking
/// when the window runs in the background (tests, scripted runs): nobody is there to agree.
fn ask_keep_deleted(deleted: &[mdcap_model::journal::Capture]) -> bool {
    let background = std::env::var(mdshared_ui::host::BACKGROUND_ENV).is_ok_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    });
    if background {
        return false;
    }
    reuse::ask_yes_no(&keep_deleted_question(deleted))
}

/// The Repair library action. One click repairs when nothing the user can see would change.
/// If the repair would keep captures deleted that the library still lists, `ask` is shown
/// them first, and only a yes lets the repair write anything.
fn repair_with_consent(
    root: &Path,
    ask: impl FnOnce(&[mdcap_model::journal::Capture]) -> bool,
) -> io::Result<mdcap_library::Repair> {
    match mdcap_library::repair_journal(root, &[])? {
        mdcap_library::Repair::Confirm { deleted } => {
            if !ask(&deleted) {
                return Ok(mdcap_library::Repair::Confirm { deleted });
            }
            let ids: Vec<_> = deleted.iter().map(|capture| capture.id).collect();
            // If the journal changed while the question was open, this asks again by
            // returning `Confirm`, and nothing is written.
            mdcap_library::repair_journal(root, &ids)
        }
        done => Ok(done),
    }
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

struct Clip {
    path: PathBuf,
    movie: Arc<Movie>,
    duration: i64,
    fragmented: Option<FragmentInfo>,
    title: String,
    /// What `cuts.txt` held when the recording was opened.
    cuts: Snapshot,
    /// Every picture's time, for stepping and snapping.
    frames: Frames,
    keys: CleanPoints,
    boundaries: FrameBoundaries,
    export_name: String,
}
struct FragmentInfo {
    problem: Option<&'static str>,
    lost_bytes: u64,
    truncated_at_eof: bool,
    whole_end: u64,
}

impl FragmentInfo {
    fn warning(&self) -> Option<String> {
        if self.lost_bytes == 0 && self.problem.is_none() {
            return None;
        }
        let reason = if self.truncated_at_eof {
            "incomplete end of file"
        } else {
            self.problem.unwrap_or("unindexed data")
        };
        Some(format!(
            "Preview shows the readable prefix ({reason}, {} bytes skipped).",
            self.lost_bytes
        ))
    }
}
enum State {
    Loading { slow: bool },
    Ready(Clip),
    Unfinished,
    Empty,
    Screenshot(Box<library::Viewer>),
    Error(String),
    DecoderMissing(Clip, String),
}

impl State {
    fn note_slow_open(&mut self) -> bool {
        if let Self::Loading { slow } = self {
            *slow = true;
            return true;
        }
        false
    }
}
/// What a load produced, with the history entry it read.
///
/// The entry is the load's revision tag. When the window's snapshot holds a different entry
/// for the same capture by the time the result arrives, the result describes a superseded
/// state (a screenshot still being aimed, say) and is loaded again from the current entry
/// instead of being shown, whether it is a picture or an error.
struct Loaded {
    state: State,
    /// The snapshot entry the load was given, or the one it looked up itself.
    entry: Option<mdcap_library::HistoryEntry>,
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
    /// The text mode's worker has an answer for it.
    TextRead,
    /// What came of copying text or opening a link.
    TextNote(String),
    Loaded(Box<Loaded>),
    Preview(Reply),
    Thumb(Reply),
    ThumbStopped,
    SoundStatus(Option<u64>, Result<(), String>),
    Saved(u64, io::Result<()>),
    ExportProgress(u8),
    Exported(Result<PathBuf, String>),
}

#[derive(Default, PartialEq, Eq)]
enum SaveStatus {
    #[default]
    Saved,
    Saving,
    Failed,
    Conflict,
}

#[derive(Default)]
struct SaveProgress {
    edit: u64,
    status: SaveStatus,
}

/// What an output that pinned the picture says.
const PINNED: &str = "Pinned to the screen";

/// Who asked the window to close.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Closer {
    User,
    /// The updater, whose Setup is ready. Its close never gives anything up.
    Update,
}

#[derive(Default)]
struct CloseProgress {
    requested: bool,
    force_trim: bool,
    /// Only the updater asked. A close that fails is taken back, so that the window can be used.
    for_update: bool,
}

impl CloseProgress {
    fn can_close(&self, save: &SaveProgress, exporting: bool) -> bool {
        self.requested && (save.status == SaveStatus::Saved || self.force_trim) && !exporting
    }

    fn waiting_for_save(&self, save: &SaveProgress) -> bool {
        self.requested && save.status == SaveStatus::Saving && !self.force_trim
    }

    fn on_save_deadline(&self, save: &SaveProgress) -> Option<&'static str> {
        self.waiting_for_save(save)
            .then_some("The trim save is taking longer than expected.")
    }
}

#[derive(Clone, Copy)]
struct HandleGrab {
    handle: Handle,
    pointer: f32,
    edge: i64,
}

impl HandleGrab {
    fn target(self, x: f32, width: f32, duration: i64) -> i64 {
        let fraction = f64::from(x - self.pointer) / f64::from(width.max(1.));
        let delta = (fraction * duration as f64).round() as i64;
        self.edge.saturating_add(delta).clamp(0, duration)
    }
}

impl SaveProgress {
    fn acknowledge(&mut self, edit: u64, result: &io::Result<()>) -> bool {
        if edit != self.edit || self.status != SaveStatus::Saving {
            return false;
        }
        self.status = match result {
            Ok(()) => SaveStatus::Saved,
            Err(error) if trim::is_conflict(error) => SaveStatus::Conflict,
            Err(_) => SaveStatus::Failed,
        };
        true
    }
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
    /// The close that waits for the output on its way.
    output_close: Option<Closer>,
    screenshot_strip_drag: Option<(CaptureId, f32, f32)>,
    output_error: Option<String>,
    root: io::Result<PathBuf>,
    state: State,
    pal: Palette,
    hover: Option<WinButton>,
    /// The pointer is on the settings gear in the title bar.
    gear_hot: bool,
    pressed: Option<WinButton>,
    /// The screenshot editor's toolbar tip.
    tip: Tooltip<library::Hit>,
    /// The screenshot editor's toolbar item under the pointer.
    lit: Option<library::Hit>,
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

/// Checks cancellation before every bounded read and seek. An in-flight OS call cannot
/// be interrupted, but the next operation stops the walk.
struct CancelReader<R> {
    inner: R,
    cancel: Arc<AtomicBool>,
}
impl<R> CancelReader<R> {
    fn check(&self) -> io::Result<()> {
        check_load(&self.cancel)
    }
}
fn check_load(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(io::Error::other("Indexing cancelled"))
    } else {
        Ok(())
    }
}
impl<R: Read> Read for CancelReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.check()?;
        let len = buf.len().min(64 * 1024);
        self.inner.read(&mut buf[..len])
    }
}
impl<R: Seek> Seek for CancelReader<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.check()?;
        self.inner.seek(pos)
    }
}
fn read_movie<R: Read + Seek>(file: &mut R) -> io::Result<(Movie, Option<FragmentInfo>)> {
    match mdcap_mux::reader::read_index(file) {
        Ok(movie) => Ok((movie, None)),
        Err(original) if original.kind() == io::ErrorKind::InvalidData => {
            match mdcap_mux::reader_frag::read_fragmented_index(file) {
                Ok(f) => {
                    let info = FragmentInfo {
                        problem: f.problem,
                        lost_bytes: f.lost_bytes(),
                        truncated_at_eof: f.truncated_at_eof,
                        whole_end: f.whole_end,
                    };
                    Ok((f.movie, Some(info)))
                }
                Err(e) if e.kind() == io::ErrorKind::InvalidData => Err(original),
                Err(e) => Err(e),
            }
        }
        Err(e) => Err(e),
    }
}
#[cfg(test)]
fn load(root: &Path, id: CaptureId, cancel: Arc<AtomicBool>) -> State {
    load_entry(root, id, None, cancel).state
}

/// Load one capture for the pane. `entry` is the window's snapshot entry when it has one;
/// without it the capture is looked up in the library. The entry that was read comes back
/// with the state.
fn load_entry(
    root: &Path,
    id: CaptureId,
    entry: Option<mdcap_library::HistoryEntry>,
    cancel: Arc<AtomicBool>,
) -> Loaded {
    let mut read = entry.clone();
    let state = load_state(root, id, entry, cancel, &mut read)
        .unwrap_or_else(|e| State::Error(format!("Cannot read this recording: {e}")));
    Loaded { state, entry: read }
}

fn load_state(
    root: &Path,
    id: CaptureId,
    entry: Option<mdcap_library::HistoryEntry>,
    cancel: Arc<AtomicBool>,
    read: &mut Option<mdcap_library::HistoryEntry>,
) -> io::Result<State> {
    {
        check_load(&cancel)?;
        let entry = match entry {
            Some(entry) => Some(entry),
            None => mdcap_library::history_entry(root, id, || check_load(&cancel))?,
        };
        let Some(entry) = entry else {
            return Ok(State::Error("Capture not found in the library.".into()));
        };
        *read = Some(entry.clone());
        check_load(&cancel)?;
        let capture = &entry.capture;
        if capture.kind == CaptureKind::Screenshot {
            // A superseded load gives up here or between rows, so at most the gate's number
            // of decodes hold pixels at once.
            let Some(_permit) = library::DECODE_GATE.acquire(&cancel) else {
                return Err(io::Error::other("Indexing cancelled"));
            };
            // A save that was interrupted after its journal record left the committed
            // revision in the staging slot. Promote it before reading.
            if let Some(directory) = &entry.directory
                && let Err(error) = mdcap_library::annotations::settle(root, capture.id, directory)
            {
                eprintln!("Cannot promote the saved annotations: {error}");
            }
            return Ok(
                match mdcap_library::load_screenshot(&entry, &|| check_load(&cancel)) {
                    Ok((image, source)) => {
                        State::Screenshot(Box::new(library::Viewer::new(image, source)))
                    }
                    Err(error) => State::Error(format!("Screenshot unavailable: {error}")),
                },
            );
        }
        if capture.kind != CaptureKind::Recording {
            return Ok(State::Error("This capture is not a recording.".into()));
        }
        let missing = || {
            check_load(&cancel)?;
            let state = match mdcap_library::capture_by_id(root, id)? {
                None => State::Error("Recording not found in the library.".into()),
                Some(capture) if capture.finished.is_none() => State::Unfinished,
                Some(_) => State::Error("Recording clip is missing.".into()),
            };
            Ok(state)
        };
        let Some(path) = mdcap_library::recording_clip_for_entry(root, &entry)? else {
            return missing();
        };
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return missing(),
            Err(e) => return Err(e),
        };
        if capture.finished.is_none()
            && path.with_file_name(mdcap_library::PART_FILE).try_exists()?
        {
            match mdcap_library::capture_by_id(root, id)? {
                None => return Ok(State::Error("Recording not found in the library.".into())),
                Some(capture) if capture.finished.is_none() => return Ok(State::Unfinished),
                Some(_) => {}
            }
        }
        let mut file = CancelReader {
            inner: file,
            cancel,
        };
        let (movie, fragmented) = read_movie(&mut file)?;
        file.check()?;
        let relative = path.strip_prefix(root).unwrap_or(&path);
        let parts: Vec<_> = relative
            .components()
            .filter_map(|p| p.as_os_str().to_str())
            .collect();
        let date = if parts.len() >= 4 && parts[3].len() >= 6 {
            format!(
                "{}-{}-{} {}:{}:{}",
                parts[0],
                parts[1],
                parts[2],
                &parts[3][..2],
                &parts[3][2..4],
                &parts[3][4..6]
            )
        } else {
            id.to_string()
        };
        let name = if capture.title.is_empty() {
            &capture.app
        } else {
            &capture.title
        };
        let title = if name.is_empty() {
            format!("Recording - {date}")
        } else {
            format!("{name} - {date}")
        };
        let video = movie.video().expect("validated video");
        let duration = video.presentation_end_100ns();
        let cuts = trim::load(path.parent().unwrap_or(Path::new(".")));
        file.check()?;
        let frames = Frames::new(video, duration);
        let current = || !file.cancel.load(Ordering::Relaxed);
        let keys =
            clean_points(video, current).ok_or_else(|| io::Error::other("Indexing cancelled"))?;
        let boundaries = FrameBoundaries::with_clean_points(video, Arc::clone(&keys), current)
            .ok_or_else(|| io::Error::other("Indexing cancelled"))?;
        file.check()?;
        let original = capture
            .copied_to
            .as_ref()
            .and_then(|p| Path::new(p).file_stem())
            .and_then(|p| p.to_str())
            .unwrap_or(&title);
        let export_name = format!("{} (trimmed).mp4", mdcap_model::names::sanitize(original));
        Ok(State::Ready(Clip {
            path,
            movie: Arc::new(movie),
            duration,
            fragmented,
            title,
            cuts,
            frames,
            keys,
            boundaries,
            export_name,
        }))
    }
}

const TICKS_PER_SECOND: f64 = 10_000_000.;
const PRESENT: &str = "present video";
const TIP: &str = "toolbar tip";
const SHOW_WHEN_ADMITTED: &str = "show when capture is idle";
const OPEN_DEADLINE: &str = "open recording deadline";
const OPEN_TIMEOUT: Duration = Duration::from_secs(60);
const SAVE_DEADLINE: &str = "close after saving trim";
const SAVE_TIMEOUT: Duration = Duration::from_secs(3);
const DEFAULT_REFRESH: Duration = Duration::from_nanos(16_666_667);
/// With sound, a play holds its first picture until the device's first reading, but no
/// longer than this; then it runs on the silent clock.
const HOLD: Duration = Duration::from_millis(500);
/// The shared grace period for the preview workers to release their devices.
const PREVIEW_CLOSE_WAIT: Duration = Duration::from_secs(1);
/// A present latency above this is a stall, not the pipeline's depth.
const MAX_LEAD: Duration = Duration::from_millis(100);

enum EditPlayback {
    Seek(i64),
    Stop,
    Schedule,
}

struct Transport {
    worker: Option<Worker>,
    displayed: Option<Frame>,
    queue: VecDeque<Frame>,
    play: bool,
    seeking: bool,
    rebuilding_video: bool,
    skipped_span: Option<(i64, i64)>,
    pending_seek: Option<i64>,
    outstanding: usize,
    ended: bool,
    duration: i64,
    position: i64,
    clock: Option<PreviewClock>,
    cadence: Option<Cadence>,
    next_tick: Option<Instant>,
    bounds: (u32, u32),
    seek_bounds: (u32, u32),
    error: Option<String>,
    slider: slider::Slider,
    play_pressed: bool,
    /// The recording's sound, when it has a track the preview can play.
    sound: Option<Sound>,
    sound_error: Option<String>,
    last_device: Option<PreviewClock>,
    waiting_for_sound: bool,
    /// The measured time from a refresh that drew a picture to its scan-out, once known.
    lead: Option<Duration>,
    /// The frame number a refresh's new picture will be presented in, and that refresh's
    /// instant, while its `Presented` report is awaited.
    presenting: Option<(u64, Instant)>,
    /// The mapping and refresh last given to the picture worker.
    sent: Option<(PreviewClock, Duration)>,
    trim: Trim,
}

impl Default for Transport {
    fn default() -> Self {
        Self {
            worker: None,
            displayed: None,
            queue: VecDeque::new(),
            play: false,
            seeking: false,
            rebuilding_video: false,
            skipped_span: None,
            pending_seek: None,
            outstanding: 0,
            ended: false,
            duration: 0,
            position: 0,
            clock: None,
            cadence: None,
            next_tick: None,
            bounds: (0, 0),
            seek_bounds: (0, 0),
            error: None,
            slider: slider::Slider::new(0., 1., 0.),
            play_pressed: false,
            sound: None,
            sound_error: None,
            last_device: None,
            waiting_for_sound: false,
            lead: None,
            presenting: None,
            sent: None,
            trim: Trim::default(),
        }
    }
}

/// The vertical blanks of the monitor the editor is on, as the compositor reports them.
/// While a recording plays, the interface wakes only on these, and only when a picture
/// is due (see [`next_tick`]).
#[derive(Clone, Copy, PartialEq, Eq)]
struct Cadence {
    /// Where the monitor was, in device pixels: the editor reads its rate again when
    /// the window has moved to another one or the display mode changed.
    monitor: Option<Monitor>,
    /// One vertical blank. Every `phase + n * period` is another.
    phase: Instant,
    period: Duration,
    /// The compositor's refresh period when this was read, `None` when it gave none. The
    /// compositor is asked again at every tick; a change here is a display mode change.
    compositor: Option<Duration>,
}

/// A monitor by its position and size in device pixels.
type Monitor = (i32, i32, u32, u32);

/// A monitor and its own refresh period, when its rate could be read.
type Placement = (Monitor, Option<Duration>);

impl Cadence {
    /// The grid for the monitor the editor is on. `monitor` is its position and size in
    /// device pixels and, when its rate was read, that rate in one refresh.
    fn read(
        now: Instant,
        monitor: Option<Placement>,
        compositor: Option<(Instant, Duration)>,
    ) -> Self {
        let (location, nominal) = monitor.unzip();
        let nominal = nominal.flatten();
        let (phase, period) = composition_grid(now, nominal, compositor);
        Self {
            monitor: location,
            phase,
            period,
            compositor: compositor.map(|(_, period)| period),
        }
    }

    fn stale(self, monitor: Option<Monitor>, compositor: Option<Duration>) -> bool {
        self.monitor != monitor || self.compositor != compositor
    }

    /// The first vertical blank at or after `at`: `at` itself when it is on the grid,
    /// so a picture due at a blank is not shown one refresh late.
    fn vblank(self, at: Instant) -> Instant {
        if at <= self.phase {
            return self.phase;
        }
        let since = at.duration_since(self.phase).as_nanos();
        let period = self.period.as_nanos();
        let into = since % period;
        if into == 0 {
            return at;
        }
        // A period is nanoseconds of a refresh, far below 2^64.
        at + Duration::from_nanos((period - into) as u64)
    }
}

/// The grid the editor wakes on: the compositor's own when it agrees with the monitor's
/// rate, else the monitor's rate from now, else the default. The compositor is asked for
/// the whole desktop, so on a monitor it does not time its phase would be wrong.
fn composition_grid(
    now: Instant,
    nominal: Option<Duration>,
    compositor: Option<(Instant, Duration)>,
) -> (Instant, Duration) {
    if let Some((phase, period)) = compositor.filter(|(_, period)| !period.is_zero())
        && nominal.is_none_or(|nominal| period.abs_diff(nominal) < Duration::from_micros(500))
    {
        return (phase, period);
    }
    (now, nominal.unwrap_or(DEFAULT_REFRESH))
}

/// One reading of the present latency folded into the running one: from the refresh at
/// `tick` to the blank after the one following the present that returned at `presented`.
fn measure_lead(
    lead: Option<Duration>,
    cadence: Cadence,
    tick: Instant,
    presented: Instant,
) -> Duration {
    let seen = cadence.vblank(presented) + cadence.period;
    let sample = seen.saturating_duration_since(tick).min(MAX_LEAD);
    lead.map_or(sample, |lead| (lead * 3 + sample) / 4)
}

/// When to wake for the picture due at `due` (the end of the recording when none is
/// queued): the first vertical blank at or after it, so 30 pictures a second on a 144 Hz
/// display wake about 30 times a second, and never before `now`.
fn next_tick(now: Instant, cadence: Cadence, due: Instant) -> Instant {
    cadence.vblank(due.max(now)).max(now)
}

impl Transport {
    fn dimensions(&mut self, cx: &mut Cx<'_, Msg>) {
        let (w, h) = cx.size();
        let bounds = device_bounds(preview_rect(w, h), cx.scale());
        if !self.resize(bounds, cx.now()) {
            return;
        }
        self.schedule(cx);
        cx.request_redraw_all();
    }

    fn resize(&mut self, bounds: (u32, u32), now: Instant) -> bool {
        if self.bounds == bounds {
            return false;
        }
        self.bounds = bounds;
        self.queue.clear();
        // Rebuild from the current time so pictures prefetched at the old size
        // are decoded again. An in-flight seek applies the latest size on reply.
        if !self.seeking {
            if self.clock.is_some() || self.displayed.is_some() {
                self.rebuild_video(now);
            } else {
                self.request_seek(self.position);
            }
        }
        true
    }

    fn resize_target(&self, now: Instant) -> i64 {
        if let Some(clock) = self.clock {
            self.seek_target(clock.shown(now))
        } else {
            self.displayed
                .as_ref()
                .map_or(self.position, |frame| frame.pts)
        }
    }

    fn rebuild_video(&mut self, now: Instant) {
        // Geometry changes replace only the video generation. The playback
        // clock keeps running and will still stop at the exclusive out point.
        self.request_video_seek(self.resize_target(now), true);
    }

    fn request_video_seek(&mut self, target: i64, rebuilding: bool) {
        let Some(worker) = &self.worker else { return };
        worker.request(Action::Seek(target), self.bounds);
        self.seek_bounds = self.bounds;
        self.queue.clear();
        self.ended = false;
        self.seeking = true;
        self.rebuilding_video = rebuilding;
        self.pending_seek = None;
        self.outstanding = 0;
        self.error = None;
    }

    fn seek(&mut self, cx: &mut Cx<'_, Msg>, target: i64) {
        if self.worker.is_none() {
            return;
        }
        self.stop_clock(cx, false);
        self.request_seek(target);
        cx.request_redraw_all();
    }

    fn request_seek(&mut self, target: i64) {
        self.position = self.seek_target(target);
        if let Some(frame) = &self.displayed
            && !self.accepts_picture(frame.pts)
        {
            self.displayed = None;
        }
        self.request_video_seek(self.position, false);
    }

    fn resubmit_seek(&mut self, cx: &mut Cx<'_, Msg>) {
        self.resubmit_video_seek(cx.now());
        self.schedule(cx);
        cx.request_redraw_all();
    }

    fn resubmit_video_seek(&mut self, now: Instant) {
        if let Some(target) = self.pending_seek.take() {
            self.request_seek(target);
        } else if self.rebuilding_video {
            self.rebuild_video(now);
        } else {
            self.request_seek(self.position);
        }
    }

    fn seek_thumb(&mut self, cx: &mut Cx<'_, Msg>) {
        let target = (f64::from(self.slider.fraction()) * self.duration as f64).round() as i64;
        self.seek_latest(cx, target);
    }

    /// A seek that follows a drag or a key held down: it does not cancel the seek in
    /// flight, which still shows its picture, and only the latest target goes out once that
    /// has answered.
    fn seek_latest(&mut self, cx: &mut Cx<'_, Msg>, target: i64) {
        if self.seeking && !self.rebuilding_video {
            self.pending_seek = Some(self.seek_target(target));
        } else {
            self.seek(cx, target);
        }
    }

    /// The outer edges of the trim: where playback starts and stops, and the range the
    /// preview sound (R24) is muted outside. Pieces cut from the middle are jumped over
    /// ([`Trim::resume_at`]); the export reads the kept pieces.
    fn kept(&self) -> Range {
        self.trim.range()
    }

    fn seek_target(&self, target: i64) -> i64 {
        let kept = self.kept();
        if self.play && kept.end > kept.start {
            let target = target.clamp(kept.start, kept.end - 1);
            self.trim.resume_at(target).unwrap_or(target)
        } else {
            target.clamp(0, self.duration)
        }
    }

    fn accepts_picture(&self, pts: i64) -> bool {
        !self.play || self.trim.keeps(pts)
    }

    /// Where the kept piece playing at `t` ends: playback is timed to stop or jump there.
    fn piece_end(&self, t: i64) -> i64 {
        self.trim
            .kept()
            .iter()
            .find(|piece| piece.end > t)
            .map_or(self.kept().end, |piece| piece.end)
    }

    /// The picture a key acts on: the one on screen, or the target of the seek on its way,
    /// so quick presses of an arrow key add up.
    fn current_pts(&self) -> i64 {
        self.pending_seek.unwrap_or_else(|| {
            if self.seeking && !self.rebuilding_video {
                self.position
            } else {
                self.displayed
                    .as_ref()
                    .map_or(self.position, |frame| frame.pts)
            }
        })
    }

    /// A seek has been answered. Gives the target a drag held back for that moment,
    /// which goes out next, or `None` when the clock should simply resume.
    fn answered(&mut self) -> Option<i64> {
        self.seeking = false;
        self.rebuilding_video = false;
        self.pending_seek.take()
    }

    fn seek_answer(&mut self, frame: &Frame) {
        // The requested time may be inside this picture's span or precede the
        // first decoded picture (a late track start or damaged GOP).
        self.position = self.position.max(frame.pts).clamp(0, self.duration);
    }

    fn show(&mut self, frame: Frame) {
        if let Some(span) = frame.skipped_span {
            self.skipped_span = Some(span);
        }
        if !self.slider.dragging() && self.duration > 0 {
            self.slider
                .set((frame.pts as f64 / self.duration as f64) as f32);
        }
        self.displayed = Some(frame);
    }

    /// The present latency video leads by: measured, or two refreshes until it is; zero
    /// without sound (see [`PreviewClock`]).
    fn lead(&self) -> Duration {
        if self.sound.is_none() {
            return Duration::ZERO;
        }
        self.lead.unwrap_or_else(|| {
            2 * self
                .cadence
                .map_or(DEFAULT_REFRESH, |cadence| cadence.period)
        })
    }

    /// Moves the clock toward the sound device's newest reading for this play, when there
    /// is one ([`PreviewClock::follow`]: no judder, never back), with the current lead.
    /// Without one the clock runs on as it is: held at play until the device speaks, then
    /// from play or from the device's last reading after a failure.
    fn sync_clock(&mut self, now: Instant) {
        let Some(clock) = self.clock else { return };
        let mut next = PreviewClock {
            lead: self.lead(),
            ..clock
        };
        if let Some(device) = self.sound.as_ref().and_then(Sound::clock)
            && self.last_device != Some(device)
        {
            next = next.follow(device, now, self.waiting_for_sound);
            self.last_device = Some(device);
            self.waiting_for_sound = false;
        }
        self.clock = Some(next);
    }

    /// The device's first reading of a play is out: the next tick is planned on it.
    fn sound_heard(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.clock.is_some() {
            self.schedule(cx);
        }
    }

    /// A device may report failure or recovery just as the user seeks elsewhere.
    fn sound_status(&mut self, generation: Option<u64>, result: Result<(), String>) -> bool {
        if generation.is_some_and(|g| !self.sound.as_ref().is_some_and(|s| s.is_current(g))) {
            return false;
        }
        self.sound_error = result
            .err()
            .map(|error| format!("Preview sound unavailable. {error}"));
        true
    }

    /// Half a refresh: a picture due this close after a tick is shown at that tick.
    fn half_refresh(&self) -> Duration {
        if self.sound.is_some() {
            self.cadence
                .map_or(DEFAULT_REFRESH, |cadence| cadence.period)
                / 2
        } else {
            Duration::ZERO
        }
    }

    /// A present ended. The first one that shows the picture a refresh chose measures the
    /// lead: from that refresh to the blank after the one following the present (the
    /// compositor takes the window's pixels at a blank and shows them at the next).
    fn presented(&mut self, report: &Presented) {
        let Some((frame, tick)) = self.presenting else {
            return;
        };
        if report.frame < frame {
            return;
        }
        self.presenting = None;
        let Some(cadence) = self.cadence.filter(|_| report.ok && report.on_screen) else {
            return;
        };
        self.lead = Some(measure_lead(self.lead, cadence, tick, report.at));
    }

    fn media_time_now(&self, now: Instant) -> i64 {
        self.clock
            .map_or(self.position, |clock| clock.media_time_now(now))
            .clamp(0, self.duration)
    }

    fn heard_position(&self, now: Instant) -> i64 {
        self.sound
            .as_ref()
            .and_then(Sound::clock)
            .map_or_else(
                || self.media_time_now(now),
                |clock| clock.media_time_now(now),
            )
            .clamp(0, self.duration)
    }

    fn pause_position(&self, now: Instant) -> i64 {
        if (self.seeking && !self.rebuilding_video) || self.clock.is_none() {
            self.pending_seek.unwrap_or(self.position)
        } else if self.sound.is_some() {
            self.heard_position(now).min(self.kept().end)
        } else {
            self.current_pts().clamp(0, self.duration)
        }
    }

    /// Re-prime a running audio preview without disturbing the picture decoder. The
    /// displayed picture can lead what was heard, so a new in point can be ahead of
    /// the audio. The new range's envelope supplies silence until that in point.
    fn edit_playback(&mut self, now: Instant) -> EditPlayback {
        let kept = self.kept();
        if let (Some(sound), Some(clock)) = (&self.sound, self.clock) {
            let heard = self.heard_position(now);
            if heard >= kept.end {
                self.position = kept.end;
                self.play = false;
                return EditPlayback::Stop;
            }
            // A cut can move the in point past the picture on screen, or take away the piece
            // that is playing: go there rather than wait through silence. A new in point
            // between the sound and the picture (the picture leads it) is left to the
            // envelope below.
            if self.current_pts() < kept.start {
                return EditPlayback::Seek(kept.start);
            }
            if let Some(next) = self.trim.resume_at(heard) {
                return EditPlayback::Seek(next);
            }
            let started = if self.waiting_for_sound {
                clock.started.max(now)
            } else {
                now
            };
            sound.reprime(
                PreviewClock {
                    pts: heard,
                    started,
                    ..clock
                },
                kept,
            );
            self.last_device = None;
        } else if !kept.contains(self.current_pts()) {
            return EditPlayback::Seek(kept.start);
        } else if let Some(next) = self.trim.resume_at(self.current_pts()) {
            return EditPlayback::Seek(next);
        }
        EditPlayback::Schedule
    }

    fn toggle(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.worker.is_none() {
            return;
        }
        if self.play {
            self.pause(cx);
        } else {
            self.play = true;
            // From outside the kept range (before the in point, or at the out point where a
            // play stopped) playback starts at the in point. From inside, it goes on from
            // where it is.
            let kept = self.kept();
            let inside = kept.contains(self.position);
            let excluded = self
                .displayed
                .as_ref()
                .is_some_and(|frame| !self.accepts_picture(frame.pts));
            if !inside || excluded || self.error.is_some() {
                self.seek(cx, if inside { self.position } else { kept.start });
            } else {
                self.start_clock(cx);
            }
        }
        cx.request_redraw_all();
    }

    fn pause(&mut self, cx: &mut Cx<'_, Msg>) {
        self.pause_at(cx.now(), true);
        cx.cancel_timer(PRESENT);
    }

    fn pause_at(&mut self, now: Instant, fade: bool) {
        if self.play && (!self.seeking || self.rebuilding_video) {
            self.position = self.pause_position(now);
        }
        self.play = false;
        self.clear_clock(fade);
    }

    fn stop_clock(&mut self, cx: &mut Cx<'_, Msg>, fade: bool) {
        self.clear_clock(fade);
        cx.cancel_timer(PRESENT);
    }

    fn clear_clock(&mut self, fade: bool) {
        self.clock = None;
        self.next_tick = None;
        self.cadence = None;
        self.presenting = None;
        self.sent = None;
        self.last_device = None;
        self.waiting_for_sound = false;
        if let Some(sound) = &self.sound {
            sound.pause(fade);
        }
        if let Some(worker) = &self.worker {
            worker.set_clock(None);
        }
    }

    fn start_clock(&mut self, cx: &mut Cx<'_, Msg>) {
        if !self.play || self.seeking || self.slider.dragging() || self.displayed.is_none() {
            return;
        }
        if self.clock.is_none() {
            // With sound the first picture is held until the device's first reading
            // (`sync_clock`), so the picture does not run ahead while the device starts.
            let hold = if self.sound.is_some() {
                HOLD
            } else {
                Duration::ZERO
            };
            let clock = PreviewClock {
                started: cx.now() + hold,
                pts: self.position,
                lead: self.lead(),
            };
            self.clock = Some(clock);
            if let Some(sound) = &self.sound {
                self.waiting_for_sound = true;
                sound.play(clock, self.kept());
            }
        }
        self.refill();
        self.schedule(cx);
    }

    fn refill(&mut self) {
        // Credits cover queued and outstanding pictures together.
        if self.clock.is_some()
            && !self.seeking
            && !self.ended
            && let Some(worker) = &self.worker
        {
            self.outstanding +=
                worker.prefetch(QUEUE_DEPTH.saturating_sub(self.queue.len() + self.outstanding));
        }
    }

    fn refresh(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.next_tick.take().is_none() {
            return;
        }
        let now = cx.now();
        self.sync_clock(now);
        let reached = self.media_time_now(now);
        let end = self.kept().end;
        let shown = self.clock.map_or(self.position, |clock| {
            clock.shown(now + self.half_refresh())
        });
        // Nothing at or after the end of the piece playing is shown, so the last picture
        // before a cut is not passed over with the cut pictures due in the same tick. In a
        // cut piece only pictures before it are shown: the seek below brings the next
        // piece's first picture, and a later one shown now would step back.
        let (play, trim) = (self.play, &self.trim);
        let hole_start = (play && trim.resume_at(reached).is_some())
            .then(|| {
                trim.kept()
                    .iter()
                    .take_while(|piece| piece.end <= reached)
                    .last()
                    .map(|piece| piece.end)
            })
            .flatten();
        let limit = hole_start.unwrap_or_else(|| self.piece_end(reached));
        let wanted = shown.min(limit.saturating_sub(1));
        let due = latest_kept_due(
            &mut self.queue,
            wanted,
            |frame| frame.pts,
            |pts| !play || trim.keeps(pts),
        );
        if let Some(frame) = due {
            self.show(frame);
            let (w, h) = cx.size();
            let top = chrome::TITLE_H + 44.;
            cx.request_redraw(Rect::new(0., top, w, h - top));
            if self.sound.is_some() {
                self.presenting = Some((cx.next_frame(), now));
            }
        }
        if reached >= end {
            // Playback stops at the out point, on its last kept picture.
            self.position = end;
            self.play = false;
            self.stop_clock(cx, false);
            cx.request_redraw_all();
        } else if let Some(next) = self.trim.resume_at(reached) {
            // A piece cut from the middle is jumped over to the next kept piece.
            self.seek(cx, next);
        } else {
            self.refill();
            self.schedule(cx);
        }
    }

    /// The monitor the editor is on, by position and size in device pixels. Cheap enough
    /// to ask at every tick, unlike its rate.
    fn monitor(cx: &Cx<'_, Msg>) -> Option<Monitor> {
        cx.window().current_monitor().map(|monitor| {
            let position = monitor.position();
            let size = monitor.size();
            (position.x, position.y, size.width, size.height)
        })
    }

    fn schedule(&mut self, cx: &mut Cx<'_, Msg>) {
        let now = cx.now();
        self.sync_clock(now);
        let Some(clock) = self.clock else { return };
        let compositor = composition_timing();
        let period = compositor.map(|(_, period)| period);
        let monitor = Self::monitor(cx);
        if self
            .cadence
            .is_none_or(|cadence| cadence.stale(monitor, period))
        {
            // The monitor's rate is the dearer read, so it is made only here: when
            // playback starts, the window has moved to another monitor, or the display
            // mode changed (which shows in the compositor's period).
            let rate = cx
                .window()
                .current_monitor()
                .and_then(|monitor| monitor.refresh_rate_millihertz())
                .filter(|rate| *rate >= 1000)
                .map(|rate| Duration::from_secs_f64(1000. / f64::from(rate)));
            self.cadence = Some(Cadence::read(now, monitor.map(|at| (at, rate)), compositor));
        }
        let cadence = self.cadence.expect("the cadence was just read");
        // The worker reads the mapping this uses: given again when it or the refresh moved.
        let given = Some((clock, cadence.period));
        if self.sent != given
            && let Some(worker) = &self.worker
        {
            worker.set_clock(given);
            self.sent = given;
        }
        // The stop is when the out point (or the end of the playing piece, before a cut) is
        // heard, not `lead` before it.
        let end = self.piece_end(clock.media_time_now(now).clamp(0, self.duration));
        let stop = clock.at(end);
        let half = self.half_refresh();
        let due = self
            .queue
            .front()
            .filter(|frame| frame.pts < end)
            .map_or(stop, |frame| {
                let due = clock.due(frame.pts);
                due.checked_sub(half).unwrap_or(due)
            });
        let next = next_tick(now, cadence, due.min(stop));
        if self.next_tick != Some(next) {
            self.next_tick = Some(next);
            cx.timer_at(PRESENT, next);
        }
    }
}

impl State {
    fn clip(&self) -> Option<&Clip> {
        match self {
            Self::Ready(clip) | Self::DecoderMissing(clip, _) => Some(clip),
            _ => None,
        }
    }
}

impl Shell {
    fn new(id: impl Into<Option<CaptureId>>, root: io::Result<PathBuf>, pal: Palette) -> Self {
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
            pal,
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

    fn playback_failed(&mut self, cx: &mut Cx<'_, Msg>, failure: Failure) {
        if !matches!(self.state, State::Ready(_)) {
            return;
        }
        let transport = &mut self.transport;
        match failure {
            Failure::Cancelled => return,
            Failure::DecoderMissing(error) if transport.displayed.is_none() => {
                let State::Ready(clip) =
                    std::mem::replace(&mut self.state, State::Loading { slow: false })
                else {
                    return;
                };
                self.state = State::DecoderMissing(clip, error);
            }
            Failure::DecoderMissing(error)
            | Failure::Playback(error)
            | Failure::Transform(error) => {
                transport.error = Some(error);
            }
        }
        transport.position = transport.media_time_now(cx.now());
        transport.play = false;
        transport.seeking = false;
        transport.rebuilding_video = false;
        transport.pending_seek = None;
        transport.outstanding = 0;
        transport.queue.clear();
        transport.stop_clock(cx, false);
    }

    fn receive_preview(&mut self, cx: &mut Cx<'_, Msg>, reply: Reply) {
        if self.closing.requested {
            return;
        }
        let transport = &mut self.transport;
        if !transport
            .worker
            .as_ref()
            .is_some_and(|worker| worker.is_current(&reply))
        {
            return;
        }
        if let Action::Seek(asked) = reply.action {
            // A trim or a geometry change can supersede the requested picture while
            // the decoder is busy. Re-issue video work without touching audio.
            let target = if transport.rebuilding_video {
                asked
            } else {
                transport.position
            };
            let target_moved = transport.seek_target(target) != target;
            let bounds_moved = transport.seek_bounds != transport.bounds
                || matches!(&reply.result, Ok(Some(frame)) if frame.bounds != transport.bounds);
            if target_moved
                || bounds_moved
                || (reply.result.is_err() && transport.pending_seek.is_some())
            {
                transport.resubmit_seek(cx);
                return;
            }
        }
        let redraw = match (reply.action, reply.result) {
            (_, Err(error)) => {
                self.playback_failed(cx, error);
                true
            }
            (Action::Seek(_), Ok(frame)) => {
                if transport.play
                    && frame
                        .as_ref()
                        .is_none_or(|f| !transport.accepts_picture(f.pts))
                {
                    if transport.pending_seek.is_some() {
                        transport.resubmit_seek(cx);
                    } else {
                        self.playback_failed(
                            cx,
                            Failure::Playback(
                                "No playable picture at this position in the kept range.".into(),
                            ),
                        );
                        cx.request_redraw_all();
                    }
                    return;
                }
                let resizing_at_end = transport.rebuilding_video
                    && transport.position == transport.kept().end
                    && transport
                        .displayed
                        .as_ref()
                        .is_some_and(|old| transport.kept().contains(old.pts));
                if let Some(frame) = frame
                    && (!resizing_at_end || transport.kept().contains(frame.pts))
                {
                    if !transport.rebuilding_video {
                        transport.seek_answer(&frame);
                    }
                    transport.show(frame);
                }
                if let Some(target) = transport.answered() {
                    transport.request_seek(target);
                } else {
                    transport.start_clock(cx);
                }
                true
            }
            (Action::Next, Ok(frame)) => {
                transport.outstanding = transport.outstanding.saturating_sub(1);
                transport.ended = frame.is_none();
                // One made for bounds that have since moved is not shown (see `dimensions`).
                if let Some(frame) = frame.filter(|frame| frame.bounds == transport.bounds) {
                    transport.queue.push_back(frame);
                }
                transport.refill();
                transport.schedule(cx);
                false
            }
        };
        if redraw {
            cx.request_redraw_all();
        }
    }

    fn kick_thumbs(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.transport.play || self.closing.requested {
            self.thumbs.cancel();
            return;
        }
        if self.transport.seeking || self.transport.slider.dragging() || self.grab.is_some() {
            self.thumbs.suspend();
            return;
        }
        let State::Ready(clip) = &self.state else {
            return;
        };
        if self.transport.displayed.is_none() {
            return;
        }
        let (w, h) = cx.size();
        let track = clip.movie.video();
        let aspect = track
            .filter(|track| track.height > 0)
            .map_or(16. / 9., |track| track.width as f32 / track.height as f32);
        let proxy = self.item_sender(cx);
        let stopped = self.item_sender(cx);
        self.thumbs.advance(
            (strip_rect(w, h).w, aspect, cx.scale()),
            clip.duration,
            &clip.keys,
            || {
                Worker::start_indexed(
                    clip.path.clone(),
                    Arc::clone(&clip.movie),
                    Arc::clone(&clip.keys),
                    move |reply| {
                        proxy(Msg::Thumb(reply));
                    },
                    move || {
                        stopped(Msg::ThumbStopped);
                    },
                )
            },
        );
    }

    fn save_trim(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.save.status == SaveStatus::Conflict {
            return;
        }
        self.save.edit += 1;
        let result = (|| {
            if self.saver.is_none() {
                let clip = self.state.clip().expect("an edited recording");
                let dir = clip.path.parent().expect("recording folder").to_owned();
                let proxy = self.item_sender(cx);
                self.saver = Some(Saver::start(
                    dir,
                    clip.cuts.clone(),
                    move |edit, result| {
                        proxy(Msg::Saved(edit, result));
                    },
                )?);
            }
            self.saver
                .as_ref()
                .expect("active saver")
                .save(self.save.edit, self.transport.trim.saved())
        })();
        match result {
            Ok(()) => {
                self.save.status = SaveStatus::Saving;
                self.save_error = None;
            }
            Err(e) => {
                self.save.status = SaveStatus::Failed;
                self.save_error = Some(format!("The trim could not be saved: {e}"));
            }
        }
    }

    /// The user closes the window.
    fn request_close(&mut self, cx: &mut Cx<'_, Msg>) {
        self.close_for(cx, Closer::User);
    }

    fn close_for(&mut self, cx: &mut Cx<'_, Msg>, closer: Closer) {
        if self.update_costs_more(cx) {
            return;
        }
        if !self.may_close(closer) {
            cx.accessibility_changed();
            cx.request_redraw_all();
            return;
        }
        if self.flush_annotations(cx) {
            self.begin_close(cx, closer, false);
        } else if self.annotation_close != Some(Closer::User) {
            self.annotation_close = Some(closer);
        }
    }

    /// Whether the shown capture lets the window close. Edits that could not be saved never
    /// keep the window open for good, and are never dropped without the user having been told:
    /// the first close says what closing will do, the second one does it. It is said under the
    /// picture, which Settings covers, so Settings is left for it.
    fn may_close(&mut self, closer: Closer) -> bool {
        let State::Screenshot(viewer) = &mut self.state else {
            return true;
        };
        let may = match closer {
            Closer::User => viewer.close_requested(),
            Closer::Update => viewer.update_requested(),
        };
        if !may {
            self.settings.leave();
        }
        may
    }

    /// The annotations could not be saved. The edits stay on screen. A close that was waiting
    /// for them is not repeated behind the user's back: if it was the user's, the next one
    /// discards, and the note says so.
    fn annotations_not_saved(&mut self, conflict: bool, error: &str) {
        let closer = self.annotation_close.take();
        self.next_item = None;
        if let State::Screenshot(viewer) = &mut self.state {
            viewer.save_failed(conflict, error, closer == Some(Closer::User));
        }
        if closer.is_some() {
            self.settings.leave();
        }
    }

    /// The window was to close and stays open because of the trim or an export. The line under
    /// the picture says why, and Settings covers it.
    fn close_failed(&mut self) {
        self.settings.leave();
        if self.closing.for_update {
            self.take_back_close();
        }
    }

    fn allows_close(&mut self) -> bool {
        if self.exporting.is_some() {
            self.export_note =
                Some("Export in progress. Wait for it to finish before closing.".into());
            false
        } else {
            true
        }
    }

    fn begin_close(&mut self, cx: &mut Cx<'_, Msg>, closer: Closer, force_trim: bool) {
        if self.waits_for_output(closer) {
            cx.accessibility_changed();
            cx.request_redraw_all();
            return;
        }
        if !self.allows_close() {
            self.close_failed();
            cx.accessibility_changed();
            cx.request_redraw_all();
            return;
        }
        self.next_item = None;
        let was_waiting = self.closing.waiting_for_save(&self.save);
        self.close_wanted(closer);
        self.pause_for_close(cx.now(), force_trim);
        cx.cancel_timer(PRESENT);
        self.release_handle(cx);
        if self.closing.force_trim {
            cx.cancel_timer(SAVE_DEADLINE);
            self.save_error = None;
        } else if self.save.status == SaveStatus::Failed {
            self.save_trim(cx);
        }
        if self.closing.waiting_for_save(&self.save) && !was_waiting {
            cx.timer_at(SAVE_DEADLINE, cx.now() + SAVE_TIMEOUT);
        }
        self.finish_close_if_ready(cx);
        if self.closing.requested && self.save_error.is_some() {
            self.close_failed();
            cx.accessibility_changed();
        }
        cx.request_redraw_all();
    }

    /// "Stop" was pressed while the updater's close still waited for a save: the window stays.
    fn update_withdrawn(&mut self) {
        if self.annotation_close == Some(Closer::Update) {
            self.annotation_close = None;
        }
        if self.output_close == Some(Closer::Update) {
            self.output_close = None;
        }
        if self.closing.for_update {
            self.take_back_close();
        }
    }

    /// The user's close stays the user's when the updater asks too.
    fn close_wanted(&mut self, closer: Closer) {
        self.closing.for_update =
            closer == Closer::Update && (self.closing.for_update || !self.closing.requested);
    }

    fn pause_for_close(&mut self, now: Instant, force_trim: bool) {
        self.closing.requested = true;
        self.settings.drop_question();
        self.closing.force_trim |= force_trim;
        self.transport.play_pressed = false;
        self.transport.pause_at(now, false);
    }

    fn finish_close_if_ready(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.closing.can_close(&self.save, self.exporting.is_some()) {
            self.close(cx);
        }
    }

    fn close(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.update_costs_more(cx) {
            return;
        }
        // This is the close that the updater may still be waiting to ask for.
        self.settings.updates.take_close();
        // From here later launches are refused and take over once this process is gone. A
        // request accepted before this point is served instead of being lost with the window.
        let accepted = self.inbox.close();
        if !accepted.is_empty() {
            self.serve_opens(cx, accepted);
            return;
        }
        self.retire_sound();
        self.transport.worker = None;
        self.thumbs.cancel();
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(batch) = &self.history.batch {
            batch.cancel.store(true, Ordering::Relaxed);
        }
        self.endpoint.take();
        cx.hide_window();
        cx.exit();
    }

    fn retire_sound(&mut self) {
        let deadline = Instant::now() + PREVIEW_CLOSE_WAIT;
        if let Some(ended) = self
            .transport
            .sound
            .take()
            .and_then(Sound::close_completion)
        {
            // Closing only signals the worker here. The deadline is consumed after
            // the window loop exits, so no driver wait runs in a window callback.
            SOUND_SHUTDOWN.with_borrow_mut(|pending| *pending = Some((ended, deadline)));
        }
    }

    /// Saves the new range and updates any active preview.
    fn edited(&mut self, cx: &mut Cx<'_, Msg>) {
        self.clear_export_result();
        self.save_trim(cx);
        let transport = &mut self.transport;
        if transport.play {
            match transport.edit_playback(cx.now()) {
                EditPlayback::Seek(target) => transport.seek(cx, target),
                EditPlayback::Stop => transport.stop_clock(cx, false),
                EditPlayback::Schedule => transport.schedule(cx),
            }
        }
        cx.request_redraw_all();
    }

    /// `I` or `O` at the picture on screen.
    fn mark(&mut self, cx: &mut Cx<'_, Msg>, handle: Handle) {
        let Some(frames) = frames_of(&self.state) else {
            return;
        };
        let changed = self
            .transport
            .trim
            .mark(handle, self.transport.current_pts(), frames);
        if changed {
            self.edited(cx);
        }
        cx.request_redraw_all();
    }

    /// `Shift+I` or `Shift+O` at the picture on screen: where the piece to cut starts or
    /// ends. Not an edit until `X`.
    fn mark_cut(&mut self, cx: &mut Cx<'_, Msg>, handle: Handle) {
        let Some(frames) = frames_of(&self.state) else {
            return;
        };
        self.transport
            .trim
            .mark_cut(handle, self.transport.current_pts(), frames);
        if self.exporting.is_none() {
            self.clear_export_result();
            self.export_note = match self.transport.trim.marks() {
                (Some(_), Some(_)) if self.transport.trim.marked().is_none() => {
                    Some("The piece to cut must start before it ends.".into())
                }
                (Some(_), None) => Some("Cut starts here. Shift+O marks its end, X cuts.".into()),
                (None, Some(_)) => Some("Cut ends here. Shift+I marks its start, X cuts.".into()),
                _ => Some("X cuts the marked piece.".into()),
            };
        }
        cx.request_redraw_all();
    }

    /// `X`: cuts the marked piece out of the kept pieces.
    fn cut_marked(&mut self, cx: &mut Cx<'_, Msg>) {
        let trim = &self.transport.trim;
        let hint = match trim.marked() {
            None => Some("Mark the piece to cut with Shift+I and Shift+O, then press X."),
            Some(piece)
                if !trim
                    .kept()
                    .iter()
                    .any(|r| r.start < piece.end && piece.start < r.end) =>
            {
                Some("Nothing kept is inside the marked piece.")
            }
            Some(_) if self.transport.trim.cut_marked() => {
                self.edited(cx);
                None
            }
            Some(_) => Some("That cut would leave nothing kept."),
        };
        if self.exporting.is_none() && hint.is_some() {
            self.clear_export_result();
            self.export_note = hint.map(Into::into);
        }
        cx.request_redraw_all();
    }

    /// `Shift+X`: puts back the cut piece at the play position.
    fn restore_cut(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.transport.trim.restore(self.transport.current_pts()) {
            self.edited(cx);
        }
        cx.request_redraw_all();
    }

    /// Left or Right: one picture, by real presentation time.
    fn step(&mut self, cx: &mut Cx<'_, Msg>, forward: bool) {
        if self.transport.play {
            self.transport.toggle(cx);
        }
        let Some(frames) = frames_of(&self.state) else {
            return;
        };
        let raw = self.transport.current_pts();
        let at = frames.floor(raw).unwrap_or(raw);
        let target = if forward {
            frames.next(at)
        } else {
            previous_playable_frame(frames, at, self.transport.skipped_span)
        };
        if let Some(target) = target {
            self.transport.seek_latest(cx, target);
        }
    }

    fn undo(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.transport.trim.undo() {
            self.edited(cx);
        }
    }

    fn redo(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.transport.trim.redo() {
            self.edited(cx);
        }
    }

    /// A press on the strip: a handle is taken, or the play position jumps there.
    fn press_strip(&mut self, cx: &mut Cx<'_, Msg>, strip: Rect, timeline: Rect, x: f32, y: f32) {
        let kept = self.transport.trim.range();
        let at = |t: i64| strip.x + strip.w * (t as f64 / self.transport.duration as f64) as f32;
        let (start, end) = (at(kept.start), at(kept.end));
        let near = |hx: f32| {
            (x - hx).abs() <= HANDLE_GRAB && y >= strip.y - 6. && y <= strip.bottom() + 6.
        };
        let handle = match (near(start), near(end)) {
            (true, true) => Some(if x <= start {
                Handle::Start
            } else {
                Handle::End
            }),
            (true, false) => Some(Handle::Start),
            (false, true) => Some(Handle::End),
            _ => None,
        };
        if let Some(handle) = handle {
            if self.transport.play {
                self.transport.toggle(cx);
            }
            self.transport.trim.begin_drag();
            let edge = match handle {
                Handle::Start => kept.start,
                Handle::End => kept.end,
            };
            self.grab = Some(HandleGrab {
                handle,
                pointer: x,
                edge,
            });
        } else if strip.contains(x, y) {
            self.transport.slider.press(timeline, x, timeline.cy());
            self.transport.seek_thumb(cx);
        }
    }

    /// The handle follows the pointer, snapped to a picture, and the preview shows the
    /// picture it would keep.
    fn drag_handle(&mut self, cx: &mut Cx<'_, Msg>, strip: Rect, x: f32) {
        let Some(grab) = self.grab else { return };
        let Some(frames) = frames_of(&self.state) else {
            return;
        };
        let handle = grab.handle;
        let t = grab.target(x, strip.w, self.transport.duration);
        let range = self.transport.trim.range();
        // The range keeps at least one picture, and the handle previews the picture it ends
        // up on, not the one under the pointer when it is held back.
        let (edge, limit) = match handle {
            Handle::Start => (
                frames.nearest(t).map_or(t, |p| frames.in_edge(p)),
                frames.latest_in(range.end),
            ),
            Handle::End => (frames.out_edge(t), frames.earliest_out(range.start)),
        };
        let (edge, limit) = if t == grab.edge {
            (t, Some(t))
        } else {
            (edge, limit)
        };
        self.transport.trim.drag(handle, edge, limit);
        let new_range = self.transport.trim.range();
        if range == new_range {
            return;
        }
        let shown = match handle {
            Handle::Start => new_range.start,
            Handle::End => frames.floor(new_range.end - 1).unwrap_or(new_range.end),
        };
        self.clear_export_result();
        self.transport.seek_latest(cx, shown);
        cx.request_redraw_all();
    }

    fn release_handle(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.grab.take().is_some() {
            if self.transport.trim.end_drag() {
                self.edited(cx);
            }
            cx.request_redraw_all();
        }
    }
}

/// The pictures of the open recording by presentation time. Borrows only the state, so the
/// trim can be edited while it is held.
fn frames_of(state: &State) -> Option<&Frames> {
    Some(&state.clip()?.frames)
}

fn previous_playable_frame(frames: &Frames, at: i64, skipped: Option<(i64, i64)>) -> Option<i64> {
    let previous = frames.previous(at)?;
    if let Some((start, end)) = skipped
        && (start..end).contains(&previous)
    {
        return frames.previous(start);
    }
    Some(previous)
}

/// Run a load, turning a panic into an error for the entry the load was given.
///
/// The error carries `entry`, the load's revision tag. A result without it would look
/// superseded to the window, which would load again, panic again and never stop.
fn guarded_load(entry: Option<mdcap_library::HistoryEntry>, f: impl FnOnce() -> Loaded) -> Loaded {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|_| Loaded {
        state: State::Error("The capture could not be opened because its loader failed.".into()),
        entry,
    })
}

/// Run a Copy or Save As job, turning a panic into its failure. The window always gets a
/// result, so its output state cannot stay busy for good.
fn guarded_output(
    what: &str,
    f: impl FnOnce() -> (Result<String, String>, bool),
) -> (Result<String, String>, bool) {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .unwrap_or_else(|_| (Err(format!("{what} failed unexpectedly")), false))
}
fn guarded_export<T>(f: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .unwrap_or_else(|_| Err(io::Error::other("Export worker failed")))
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
/// Where an export asked for in the editor goes.
enum ExportTo {
    /// The recording folder of verified settings (`None`: the system's), named by the
    /// settings' template.
    Settings {
        folder: Option<PathBuf>,
        template: String,
    },
    /// The file the user named in a dialog, because the settings were not certain.
    Chosen(PathBuf),
}

impl Shell {
    fn clear_export_result(&mut self) {
        self.export_note = None;
        self.export_folder = None;
        self.export_range = None;
    }

    fn export(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.closing.requested {
            return;
        }
        if let Some(cancel) = &self.exporting {
            cancel.store(true, Ordering::Relaxed);
            cx.request_redraw_all();
            return;
        }
        let Some(clip) = self.state.clip() else {
            return;
        };
        let range = self.transport.kept();
        let kept = self.transport.trim.kept().to_vec();
        let full = self.transport.trim.is_full();
        let pieces: Vec<(i64, i64)> = kept.iter().map(|r| (r.start, r.end)).collect();
        let resolved = (!full).then(|| clip.boundaries.resolve(&pieces));
        if resolved.as_ref().is_some_and(Result::is_err) {
            self.export_note = Some("No decodable frames in this range.".into());
            self.export_folder = None;
            cx.request_redraw_all();
            return;
        }
        let resolved = resolved.and_then(Result::ok);
        let (path, movie, name) = (
            clip.path.clone(),
            Arc::clone(&clip.movie),
            clip.export_name.clone(),
        );
        let capture = self.shown_from.as_ref().map(|entry| entry.capture.clone());
        // Where the export goes: the recording folder of settings that were read and leave
        // no doubt, or a file the user names now. While the settings are still being read,
        // or are missing or damaged, there is no default to fall back to.
        let destination = match self.settings.recording_export() {
            Ok((folder, template)) => {
                let folder = folder.or_else(|| {
                    self.instance.as_ref()?;
                    Some(self.root.as_ref().ok()?.join("exports"))
                });
                ExportTo::Settings { folder, template }
            }
            Err(why) => {
                let Some(parent) = reuse::hwnd(cx.window()) else {
                    return;
                };
                match library::choose_export_path(parent, &name) {
                    Ok(Some(path)) => ExportTo::Chosen(path),
                    Ok(None) => {
                        self.export_note = Some(format!(
                            "Not exported: no folder was chosen, and the recording folder \
                             is not certain ({why})."
                        ));
                        self.export_folder = None;
                        cx.request_redraw_all();
                        return;
                    }
                    Err(error) => {
                        self.export_note = Some(error.to_string());
                        self.export_folder = None;
                        cx.request_redraw_all();
                        return;
                    }
                }
            }
        };
        let validated_end = clip
            .fragmented
            .as_ref()
            .filter(|f| f.lost_bytes > 0 || f.problem.is_some())
            .map(|f| f.whole_end);
        let cancel = Arc::new(AtomicBool::new(false));
        self.exporting = Some(cancel.clone());
        self.export_progress = 0;
        self.clear_export_result();
        self.export_range = Some(range);
        let proxy = self.item_sender(cx);
        std::thread::spawn(move || {
            let result = guarded_export(|| {
                let (folder, name) = match destination {
                    ExportTo::Settings { folder, template } => (
                        folder.map_or_else(mdcap_library::recordings_folder, Ok)?,
                        match capture {
                            Some(capture) => format!(
                                "{} (trimmed).mp4",
                                mdcap_library::recording_export_stem_with_template(
                                    &capture, &template
                                )?
                            ),
                            None => name,
                        },
                    ),
                    ExportTo::Chosen(path) => {
                        let invalid = || io::Error::other("The chosen file has no folder");
                        (
                            path.parent().ok_or_else(invalid)?.to_owned(),
                            path.file_name()
                                .and_then(|name| name.to_str())
                                .ok_or_else(invalid)?
                                .to_owned(),
                        )
                    }
                };
                export::run_validated(
                    &path,
                    &folder,
                    &name,
                    &movie,
                    &kept,
                    full,
                    validated_end,
                    resolved,
                    &cancel,
                    |p| {
                        proxy(Msg::ExportProgress(p));
                    },
                )
            });
            proxy(Msg::Exported(result.map_err(|e| e.to_string())));
        });
        cx.request_redraw_all();
    }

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
            Event::PointerMove { x, y } => {
                self.pointer = (x, y);
                if let Some((id, start_x, start_y)) = self.screenshot_strip_drag
                    && (x - start_x).hypot(y - start_y) >= 6.
                {
                    self.screenshot_strip_drag = None;
                    self.drag_screenshot(cx, id);
                }
                if let State::Screenshot(viewer) = &mut self.state
                    && viewer.pan(library::Viewer::canvas(w, h), (x, y))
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
                    let canvas = library::Viewer::canvas(w, h);
                    let hit = match &self.state {
                        State::Screenshot(viewer) => viewer.hit(w, h, x, y),
                        _ => None,
                    };
                    let tool = match hit {
                        Some(library::Hit::View(tool)) => Some(tool),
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
                    let canvas = library::Viewer::canvas(w, h);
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
                    Some(KeyName::Char('c')) => library::Tool::Copy,
                    Some(KeyName::Char('s')) => library::Tool::Save,
                    // Ctrl+R: "Discard my changes and reload", offered after a failed save.
                    Some(KeyName::Char('r')) => library::Tool::Reload,
                    Some(KeyName::Char('-')) => library::Tool::ZoomOut,
                    Some(KeyName::Char('=' | '+')) => library::Tool::ZoomIn,
                    _ => library::Tool::Fit,
                };
                let canvas = library::Viewer::canvas(w, h);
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
                self.begin_close(cx, Closer::User, true)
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

    fn refresh_history(&mut self, cx: &Cx<'_, Msg>) {
        if self.history.reading {
            self.history.refresh_requested = true;
            return;
        }
        self.history.reading = true;
        let proxy = cx.proxy();
        let root = self
            .root
            .as_ref()
            .map(Clone::clone)
            .map_err(ToString::to_string);
        track_worker(std::thread::spawn(move || {
            let result = root
                .map_err(io::Error::other)
                .and_then(|root| mdcap_library::history(&root));
            proxy.send(Msg::History(result));
        }));
    }

    fn visible_thumbnails(&mut self, cx: &Cx<'_, Msg>) {
        let Ok(root) = self.root.as_ref().cloned() else {
            return;
        };
        let Some((batch, cancel, jobs)) = self.history.next_batch(cx.size().1) else {
            return;
        };
        /// Sends the batch's report when the worker ends, however it ends, so the window
        /// always learns that the batch is over.
        struct Report {
            proxy: mdshared_ui::host::Proxy<Msg>,
            batch: u64,
            results: Vec<(mdcap_library::HistoryEntry, Option<library::Thumbnail>)>,
        }
        impl Drop for Report {
            fn drop(&mut self) {
                let results = std::mem::take(&mut self.results);
                self.proxy.send(Msg::Thumbnails(self.batch, results));
            }
        }
        let report = Report {
            proxy: cx.proxy(),
            batch,
            results: Vec::new(),
        };
        track_worker(std::thread::spawn(move || {
            // The whole report moves into the worker: it is sent when the worker ends.
            let mut report = report;
            report.results = library::thumbnails(jobs, &cancel, |entry| {
                library::thumbnail(&root, entry, &library::DECODE_GATE, &cancel)
            });
        }));
    }

    fn trim_gestures_allowed(&self) -> bool {
        self.next_item.is_none()
    }

    fn queue_selection(&mut self, id: CaptureId) -> bool {
        if self.closing.requested {
            return false;
        }
        if self.id == Some(id) && !matches!(self.state, State::Error(_) | State::Unfinished) {
            self.next_item = None;
            return false;
        }
        self.next_item = Some(id);
        true
    }

    fn select(&mut self, cx: &mut Cx<'_, Msg>, id: CaptureId) {
        if let State::Screenshot(viewer) = &mut self.state
            && viewer.conflicted()
            && self.id != Some(id)
        {
            viewer.note = "Your changes conflict with another window. Discard them and reload \
                           before opening another capture."
                .into();
            cx.request_redraw_all();
            return;
        }
        let clean = self.flush_annotations(cx);
        if !self.queue_selection(id) || !clean {
            return;
        }
        self.release_handle(cx);
        if self.exporting.is_some() {
            self.export_note = Some("Switching captures after export finishes.".into());
        }
        if self.save.status == SaveStatus::Failed {
            self.save_trim(cx);
        }
        self.switch_if_saved(cx);
        cx.request_redraw_all();
    }

    fn take_ready_selection(&mut self) -> Option<CaptureId> {
        if self.grab.is_some()
            || self.save.status != SaveStatus::Saved
            || self.screenshot_output
            || matches!(&self.state, State::Screenshot(viewer) if viewer.dirty())
            || self.closing.requested
            || self.exporting.is_some()
        {
            return None;
        }
        self.next_item.take()
    }

    fn switch_if_saved(&mut self, cx: &mut Cx<'_, Msg>) {
        let Some(id) = self.take_ready_selection() else {
            return;
        };
        self.retire_sound();
        self.thumbs.cancel();
        for timer in [PRESENT, OPEN_DEADLINE, SAVE_DEADLINE] {
            cx.cancel_timer(timer);
        }
        self.transport = Transport::default();
        self.thumbs = strip::Thumbs::default();
        self.saver = None;
        self.save = SaveProgress::default();
        self.save_error = None;
        self.note = None;
        self.clear_export_result();
        self.id = Some(id);
        cx.set_title("mdcap");
        self.history.reveal(cx.size().1, id);
        self.visible_thumbnails(cx);
        self.reload(cx, id);
    }

    /// Marks the capture being opened as in use for the cleaner, and releases the one shown
    /// before. "Clean now" withdraws this window's foreground announcement for its pass, so
    /// without this an old capture open here could be deleted under the editor.
    fn hold_open(&mut self, id: CaptureId) {
        if self.in_use.as_ref().is_some_and(|open| open.id() == id) {
            return;
        }
        let Ok(root) = self.root.as_ref() else {
            self.in_use = None;
            return;
        };
        self.in_use = match mdcap_library::in_use::hold(root, id) {
            Ok(open) => Some(open),
            Err(error) => {
                // The scheduled cleaner still yields to this window's announcement;
                // "Clean now", which withdraws it, refuses to run without the mark.
                eprintln!("Could not mark {id} as open for cleanup: {error}");
                None
            }
        };
    }

    /// The capture this window holds open for the cleaner, if any.
    pub(crate) fn open_capture(&self) -> Option<CaptureId> {
        self.in_use.as_ref().map(mdcap_library::in_use::Open::id)
    }

    fn reload(&mut self, cx: &mut Cx<'_, Msg>, id: CaptureId) {
        self.publish_selection(None);
        self.cancel.store(true, Ordering::Relaxed);
        self.generation += 1;
        self.cancel = Arc::new(AtomicBool::new(false));
        self.state = State::Loading { slow: false };
        self.start_load(cx, id);
    }

    fn publish_selection(&mut self, id: Option<CaptureId>) {
        if let Some(status) = &mut self.selection_status
            && let Err(error) = status.publish(id)
        {
            eprintln!("Cannot publish the main window selection: {error}");
        }
    }

    /// The window's next step for the resident's answer at `now`. It keeps how long the
    /// resident has gone unanswered and remembers a version mismatch for the notice.
    fn admission_gate(
        &mut self,
        admission: reuse::Admission,
        now: Instant,
        hidden: bool,
        background: bool,
    ) -> reuse::Show {
        let unanswered_for = if admission == reuse::Admission::Unanswered {
            now.saturating_duration_since(*self.unanswered_since.get_or_insert(now))
        } else {
            self.unanswered_since = None;
            Duration::ZERO
        };
        let gate = reuse::gate(admission, unanswered_for, hidden, background);
        self.restart_notice |= gate.restart_notice;
        if gate.show == reuse::Show::Defer {
            self.deferred_since.get_or_insert(now);
        } else {
            self.deferred_since = None;
        }
        gate.show
    }

    /// When a deferred window asks the resident again.
    fn next_admission_check(&self, admission: reuse::Admission, now: Instant) -> Instant {
        let deferred_for = self
            .deferred_since
            .map_or(Duration::ZERO, |since| now.saturating_duration_since(since));
        now + reuse::defer_delay(admission, deferred_for)
    }

    /// Start the Repair library action: remove the journal's unreadable lines, keeping a
    /// copy of the journal as it was. It is an explicit action because it rewrites the
    /// user's journal; nothing does that unasked.
    fn repair_library(&mut self, cx: &Cx<'_, Msg>) {
        if self.repairing || self.history.damaged == 0 {
            return;
        }
        let Ok(root) = self.root.as_ref().cloned() else {
            return;
        };
        self.repairing = true;
        self.history.error = Some("Repairing the library\u{2026}".into());
        let proxy = cx.proxy();
        track_worker(std::thread::spawn(move || {
            let result = std::panic::catch_unwind(|| repair_with_consent(&root, ask_keep_deleted))
                .unwrap_or_else(|_| Err(io::Error::other("the repair failed unexpectedly")))
                .map_err(|error| error.to_string());
            proxy.send(Msg::Repaired(result));
        }));
    }

    /// What the title bar says after a repair.
    fn repair_note(result: &Result<mdcap_library::Repair, String>) -> Option<String> {
        match result {
            Ok(mdcap_library::Repair::Clean) => None,
            Ok(mdcap_library::Repair::Confirm { deleted }) => Some(format!(
                "The library was not repaired: the repair would delete {} and was not \
                 confirmed. Nothing was changed.",
                match deleted.len() {
                    1 => String::from("1 capture"),
                    n => format!("{n} captures"),
                }
            )),
            Ok(mdcap_library::Repair::Repaired {
                backup,
                dropped,
                kept_deleted,
                kept_starred,
            }) => {
                // A damaged star is never read as "not starred": say that it was kept.
                let starred = match kept_starred.len() {
                    0 => String::new(),
                    1 => String::from(" 1 capture whose star was damaged is kept starred."),
                    n => format!(" {n} captures whose star was damaged are kept starred."),
                };
                // A damaged deletion is never undone by a repair: say that it was kept.
                let deleted = match kept_deleted.len() {
                    0 => String::new(),
                    1 => String::from(" 1 capture whose deletion was damaged stays deleted."),
                    n => format!(" {n} captures whose deletion was damaged stay deleted."),
                };
                Some(format!(
                    "Library repaired: {dropped} damaged journal records removed.{deleted}{starred} \
                     The journal as it was is kept as {}.",
                    backup.file_name().unwrap_or_default().to_string_lossy()
                ))
            }
            Err(error) => Some(format!("The library was not changed: {error}")),
        }
    }

    fn show_when_admitted(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.closing.requested {
            return;
        }
        let admission = reuse::admission(self.instance.as_deref());
        let noticed = self.restart_notice;
        match self.admission_gate(admission, cx.now(), cx.hidden(), cx.background()) {
            reuse::Show::Defer => cx.timer_at(
                SHOW_WHEN_ADMITTED,
                self.next_admission_check(admission, cx.now()),
            ),
            reuse::Show::Reveal => cx.show_window(),
            reuse::Show::Activate => reuse::activate(cx.window()),
            reuse::Show::Stay => {}
        }
        if noticed != self.restart_notice {
            cx.request_redraw_all();
        }
    }

    /// The snapshot's entry for the selected capture.
    fn current_entry(&self) -> Option<&mdcap_library::HistoryEntry> {
        let id = self.id?;
        self.history
            .entries
            .iter()
            .find(|entry| entry.capture.id == id)
    }

    /// Whether a load that read `entry` is out of date: the snapshot now holds a different
    /// entry for the selected capture.
    fn superseded(&self, entry: Option<&mdcap_library::HistoryEntry>) -> bool {
        self.history.has_snapshot
            && self
                .current_entry()
                .is_some_and(|current| Some(current) != entry)
    }

    /// Bring the pane in line with a new snapshot or a finished output. A shown screenshot
    /// whose journal state changed, and an error that was produced from an older entry, are
    /// loaded again from the current entry. That load reads exactly the current entry, so it
    /// is not repeated until the entry changes again.
    fn reconcile_screenshot(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.screenshot_output
            || !self.history.has_snapshot
            || matches!(&self.state, State::Screenshot(viewer) if viewer.dirty())
        {
            return;
        }
        let Some(id) = self.id else { return };
        let reload = match (&self.state, self.current_entry()) {
            (State::Screenshot(_), None) => {
                self.publish_selection(None);
                self.shown_from = None;
                self.state = State::Error("The screenshot was removed from the library.".into());
                false
            }
            (State::Screenshot(viewer), Some(entry)) => !viewer.source.matches(entry),
            (State::Error(_), Some(entry)) => {
                entry.capture.kind == CaptureKind::Screenshot
                    && self.shown_from.as_ref() != Some(entry)
            }
            _ => false,
        };
        if reload {
            self.reload(cx, id);
        }
    }

    fn start_load(&mut self, cx: &mut Cx<'_, Msg>, id: CaptureId) {
        self.shown_from = None;
        self.hold_open(id);
        let entry = self.current_entry().cloned();
        let given = entry.clone();
        let proxy = self.item_sender(cx);
        let root = self
            .root
            .as_ref()
            .map(Clone::clone)
            .map_err(ToString::to_string);
        let cancel = Arc::clone(&self.cancel);
        // The worker owns only read-only inputs. Detach it so that stalled I/O cannot
        // keep the editor alive after close.
        let started = std::thread::Builder::new()
            .name("capture open".into())
            .spawn(move || {
                let loaded = guarded_load(given, || match root {
                    Ok(root) => load_entry(&root, id, entry, cancel),
                    Err(e) => Loaded {
                        state: State::Error(format!("Cannot open the library: {e}")),
                        entry: None,
                    },
                });
                proxy(Msg::Loaded(Box::new(loaded)));
            });
        match started {
            Ok(worker) => {
                track_worker(worker);
                cx.timer_at(OPEN_DEADLINE, Instant::now() + OPEN_TIMEOUT);
            }
            Err(e) => self.state = State::Error(format!("Cannot start opening capture: {e}")),
        }
    }

    /// Serve the open requests the inbox accepted: the latest named capture is selected and
    /// the window comes up when capture allows.
    fn serve_opens(&mut self, cx: &mut Cx<'_, Msg>, requests: Vec<reuse::Route>) {
        if requests.is_empty() || self.endpoint.is_none() {
            return;
        }
        self.take_back_close();
        self.annotation_close = None;
        self.output_close = None;
        cx.cancel_timer(SAVE_DEADLINE);
        self.refresh_history(cx);
        let mut capture = None;
        let mut page = None;
        for route in requests {
            match route {
                reuse::Route::Main => {}
                reuse::Route::Settings => page = Some(true),
                reuse::Route::Updates => {
                    self.settings.show_updates();
                    page = Some(true);
                }
                reuse::Route::Capture(id) => {
                    capture = Some(id);
                    page = Some(false);
                }
            }
        }
        if let Some(id) = capture {
            self.select(cx, id);
        }
        match page {
            Some(true) => self.open_settings(cx),
            Some(false) => {
                self.settings.shown = false;
                self.settings.drop_question();
            }
            None => {}
        }
        self.show_when_admitted(cx);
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
        self.pal = if dark { DARK } else { LIGHT };
        cx.set_dark(dark);
        let backdrop = match self.settings.settings.backdrop {
            Style::Off => Backdrop::Off,
            Style::Mica => Backdrop::Mica,
            Style::Acrylic => Backdrop::Acrylic,
        };
        cx.set_backdrop(backdrop, &self.pal);
        cx.request_redraw_all();
    }

    fn record_screenshot_output(&mut self, result: &Result<String, String>) {
        self.screenshot_output = false;
        self.output_error = result.as_ref().err().cloned();
    }

    fn drag_screenshot(&mut self, cx: &mut Cx<'_, Msg>, id: CaptureId) {
        if self.screenshot_output || self.closing.requested {
            return;
        }
        let Some((entry, Some(thumbnail))) = self.history.thumbnails.get(&id).cloned() else {
            return;
        };
        if entry.capture.kind != CaptureKind::Screenshot {
            return;
        }
        let Ok(root) = self.root.as_ref().cloned() else {
            return;
        };
        self.screenshot_output = true;
        self.output_error = None;
        let proxy = cx.proxy();
        track_worker(std::thread::spawn(move || {
            let result = (|| {
                let source = mdcap_library::screenshot_source(&entry).map_err(|e| e.to_string())?;
                let prepared =
                    library::output_pixels(&root, &source, None).map_err(|e| e.to_string())?;
                let shown = prepared
                    .image()
                    .scaled_to_fit(248, 144)
                    .ok_or("Invalid thumbnail pixels")?;
                let original = &thumbnail.image;
                if Some(prepared.base_digest().map_err(|e| e.to_string())?) != thumbnail.base
                    || (shown.width, shown.height, &shown.rgba)
                        != (original.width, original.height, &original.rgba)
                {
                    return Err("The screenshot changed after the thumbnail was drawn".into());
                }
                library::handoff(&root, &prepared, true)
            })();
            proxy.send(Msg::ScreenshotOutput {
                result,
                stale: false,
            });
        }));
    }

    fn flush_annotations(&mut self, cx: &mut Cx<'_, Msg>) -> bool {
        if let State::Screenshot(viewer) = &mut self.state {
            let cancelled = viewer.edit.active();
            viewer.edit.cancel();
            // A conflicting save is not repeated: it cannot succeed.
            if !viewer.conflicted() && (cancelled || viewer.saved != viewer.edit.document) {
                self.persist_annotations(cx);
            }
        }
        !matches!(&self.state, State::Screenshot(viewer) if viewer.dirty())
    }

    fn persist_annotations(&mut self, cx: &mut Cx<'_, Msg>) {
        let State::Screenshot(viewer) = &mut self.state else {
            return;
        };
        if let Some(error) = viewer.edit.take_error() {
            viewer.note = error;
        }
        if let Err(error) = viewer.render() {
            viewer.note = error.to_string();
            cx.request_redraw_all();
            return;
        }
        cx.request_redraw_all();
        self.start_annotation_save(cx);
    }

    fn start_annotation_save(&mut self, cx: &mut Cx<'_, Msg>) {
        let State::Screenshot(viewer) = &mut self.state else {
            return;
        };
        if !viewer.may_save() {
            return;
        }
        let Ok(root) = self.root.as_ref().cloned() else {
            return;
        };
        let source = viewer.source.clone();
        let previous = viewer.saved.clone();
        let next = viewer.edit.document.clone();
        viewer.saving = true;
        let proxy = self.item_sender(cx);
        track_worker(std::thread::spawn(move || {
            let result = mdcap_library::annotations::save(&root, &source, &previous, &next);
            log_annotation_save(&root, &source, &result);
            let result = result
                .map(|_| ())
                .map_err(|e| (mdcap_library::annotations::is_conflict(&e), e.to_string()));
            proxy(Msg::AnnotationsSaved(next, result));
        }));
    }

    fn screenshot_input(&mut self, cx: &mut Cx<'_, Msg>, event: &Event) -> bool {
        use crate::annotation::{Command, Tool};
        let State::Screenshot(viewer) = &mut self.state else {
            return false;
        };
        if !viewer.can_edit()
            || self.closing.requested
            || self.annotation_close.is_some()
            || self.screenshot_output
        {
            return false;
        }
        if self.text_input(cx, event) {
            return true;
        }
        let State::Screenshot(viewer) = &mut self.state else {
            return false;
        };
        let (w, h) = cx.size();
        let canvas = library::Viewer::canvas(w, h);
        let tolerance = viewer.tolerance(canvas);
        let command = match event {
            Event::Press {
                x,
                y,
                button: Button::Left,
                ..
            } => match viewer.hit(w, h, *x, *y) {
                Some(library::Hit::Edit(command)) => {
                    self.tip.press(Some(library::Hit::Edit(command)));
                    Some(command)
                }
                _ => None,
            },
            Event::Key(k) if !k.mods.alt && !k.repeat => {
                match (k.name.as_ref(), k.mods.ctrl, k.mods.shift) {
                    (Some(KeyName::Char('z')), true, false) => Some(Command::Undo),
                    (Some(KeyName::Char('z' | 'y')), true, _) => Some(Command::Redo),
                    (Some(KeyName::Char('d')), true, false) => Some(Command::Duplicate),
                    (Some(KeyName::Char('c')), true, true) => Some(Command::File),
                    (Some(KeyName::Delete), false, _) => Some(Command::Delete),
                    (Some(KeyName::Char(']')), false, _) => Some(Command::Forward),
                    (Some(KeyName::Char('[')), false, _) => Some(Command::Backward),
                    (Some(KeyName::Char('p')), false, false) => Some(Command::Pointer),
                    (Some(KeyName::Char(ch)), false, shift) => {
                        Tool::key(*ch, shift).map(Command::Tool)
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some(command) = command {
            match command {
                Command::File | Command::Drag | Command::Pin => {
                    self.screenshot_tool(
                        cx,
                        match command {
                            Command::File => library::Tool::CopyFile,
                            Command::Drag => library::Tool::Drag,
                            _ => library::Tool::Pin,
                        },
                        (canvas.cx(), canvas.cy()),
                    );
                }
                command => {
                    // A further edit withdraws the "close again to discard" warning.
                    viewer.discard_on_close = false;
                    if command == Command::Pointer {
                        viewer.toggle_pointer();
                    } else {
                        viewer.edit.command(command);
                    }
                    if let Event::Key(k) = event
                        && command == Command::Tool(Tool::Eyedropper)
                    {
                        viewer.edit.use_sample = k.mods.shift;
                    }
                    self.persist_annotations(cx);
                }
            }
            return true;
        }
        match event {
            Event::Press {
                x,
                y,
                button: Button::Left,
                clicks,
            } if canvas.contains(*x, *y) => {
                let Some(point) = viewer.point(canvas, (*x, *y), false) else {
                    return false;
                };
                viewer.edit.picture = Some([viewer.image.width as f32, viewer.image.height as f32]);
                match viewer.edit.tool {
                    Tool::Text | Tool::Callout => {
                        let owner = reuse::hwnd(cx.window());
                        viewer.edit.edit_text(point, tolerance, |value| {
                            crate::annotation::prompt(owner, value)
                        });
                        self.persist_annotations(cx);
                    }
                    Tool::Eyedropper => {
                        if let Some([r, g, b]) = viewer.pixel(point) {
                            if viewer.edit.use_sample {
                                viewer.edit.set_sample([r, g, b]);
                            } else {
                                let value = format!("#{r:02X}{g:02X}{b:02X}");
                                viewer.note = library::copy_colour(&value)
                                    .map_or_else(|error| error, |()| format!("Copied {value}"));
                            }
                        }
                    }
                    Tool::Select if *clicks == 2 => {
                        let owner = reuse::hwnd(cx.window());
                        viewer.edit.edit_text(point, tolerance, |value| {
                            crate::annotation::prompt(owner, value)
                        });
                        self.persist_annotations(cx);
                    }
                    _ => {
                        viewer.edit.press(point, tolerance);
                        if let Some(error) = viewer.edit.take_error() {
                            viewer.note = error;
                        }
                        if !viewer.edit.active() && viewer.edit.tool == Tool::Select {
                            viewer.drag(Some((*x, *y)));
                        }
                    }
                }
                true
            }
            Event::PointerMove { x, y }
            | Event::Release {
                x,
                y,
                button: Button::Left,
                ..
            } if viewer.edit.active() => {
                if let Some(point) = viewer.point(canvas, (*x, *y), true) {
                    viewer.edit.moved(point, crate::annotation::shift_held());
                }
                if matches!(event, Event::Release { .. }) {
                    viewer.edit.release();
                    self.persist_annotations(cx);
                } else {
                    let _ = viewer.render();
                }
                true
            }
            Event::PressLost {
                button: Button::Left,
            } if viewer.edit.active() => {
                viewer.edit.cancel();
                let _ = viewer.render();
                true
            }
            Event::Key(k) if k.name == Some(KeyName::Escape) && viewer.edit.active() => {
                viewer.edit.cancel();
                let _ = viewer.render();
                true
            }
            _ => false,
        }
    }

    fn screenshot_tool(&mut self, cx: &mut Cx<'_, Msg>, tool: library::Tool, at: (f32, f32)) {
        use library::Tool;
        let State::Screenshot(viewer) = &mut self.state else {
            return;
        };
        let (w, h) = cx.size();
        match tool {
            Tool::Fit => viewer.fit(),
            Tool::ZoomIn | Tool::ZoomOut => {
                viewer.zoom(
                    library::Viewer::canvas(w, h),
                    at,
                    if matches!(tool, Tool::ZoomIn) {
                        1.25
                    } else {
                        0.8
                    },
                );
            }
            Tool::Reload => {
                // The user's explicit choice: the edits that could not be saved are given
                // up, and the capture is loaded as the library has it now.
                if viewer.save_failure.is_none() || viewer.saving {
                    return;
                }
                viewer.abandon_edits();
                self.annotation_close = None;
                self.refresh_history(cx);
                if let Some(id) = self.id {
                    self.reload(cx, id);
                }
            }
            Tool::Copy | Tool::Save | Tool::CopyFile | Tool::Drag | Tool::Pin => {
                // A view-only picture has no output: the buttons are drawn disabled and the
                // reason is in the status line, so nothing is attempted.
                if self.screenshot_output || !viewer.can_edit() {
                    return;
                }
                let source = viewer.source.clone();
                let Ok(root) = self.root.as_ref().cloned() else {
                    return;
                };
                if viewer.edit.active() {
                    return;
                }
                if viewer.conflicted() {
                    viewer.note = "These changes conflict with another window and cannot be \
                                   shared. Discard them and reload first."
                        .into();
                    cx.request_redraw_all();
                    return;
                }
                if viewer.dirty() {
                    viewer.note = "Wait for the annotations to save before sharing".into();
                    cx.request_redraw_all();
                    self.start_annotation_save(cx);
                    return;
                }
                let document = viewer.saved.clone();
                let base = Arc::clone(&viewer.image);
                let shown = (!document.is_empty()).then(|| viewer.rendered().clone());
                let job = if matches!(tool, Tool::Save) {
                    let Some((parent, id)) = reuse::hwnd(cx.window()).zip(self.id) else {
                        return;
                    };
                    match library::choose_path(parent, id) {
                        Ok(Some(chosen)) => Some(chosen),
                        Ok(None) => return,
                        Err(error) => {
                            viewer.note = error.to_string();
                            cx.request_redraw_all();
                            return;
                        }
                    }
                } else {
                    None
                };
                viewer.note = if job.is_some() {
                    "Saving…"
                } else {
                    "Copying…"
                }
                .into();
                self.screenshot_output = true;
                self.output_error = None;
                let proxy = self.item_sender(cx);
                let instance = self.instance.clone();
                track_worker(std::thread::spawn(move || {
                    let what = if job.is_some() { "Save" } else { "Copy" };
                    let (result, stale) = guarded_output(what, move || {
                        let verified =
                            library::output_pixels(&root, &source, Some((&base, &document)))
                                .and_then(|prepared| {
                                    if let Some(shown) = &shown {
                                        prepared.check_preview(shown)?;
                                    }
                                    Ok(prepared)
                                });
                        let stale = verified.is_err();
                        let result = verified
                            .map_err(|error| match &job {
                                Some((path, _)) => {
                                    format!("Save failed for {}: {error}", path.display())
                                }
                                None => format!("Copy failed: {error}"),
                            })
                            .and_then(|prepared| match job {
                                Some((path, replace)) => {
                                    library::save(prepared.image(), &path, &root, replace)
                                        .map(|()| {
                                            format!(
                                                "Saved {}",
                                                path.file_name()
                                                    .unwrap_or_default()
                                                    .to_string_lossy()
                                            )
                                        })
                                        .map_err(|error| {
                                            format!("Save failed for {}: {error}", path.display())
                                        })
                                }
                                None if matches!(tool, Tool::Pin) => {
                                    crate::pin::start(&root, instance.as_deref(), prepared.id())
                                        .map(|()| PINNED.into())
                                        .map_err(|error| format!("Not pinned: {error}"))
                                }
                                None if matches!(tool, Tool::CopyFile | Tool::Drag) => {
                                    library::handoff(&root, &prepared, matches!(tool, Tool::Drag))
                                }
                                None => library::copy(prepared.image())
                                    .map(|()| "Copied".into())
                                    .map_err(|error| format!("Copy failed: {error}")),
                            });
                        (result, stale)
                    });
                    proxy(Msg::ScreenshotOutput { result, stale });
                }));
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
                self.update_step(cx);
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
                            && let Some(closer) = self.annotation_close.take()
                        {
                            self.begin_close(cx, closer, false);
                        } else {
                            self.switch_if_saved(cx);
                        }
                    }
                    Err((conflict, error)) => {
                        self.annotations_not_saved(conflict, &error);
                        cx.accessibility_changed();
                    }
                }
                cx.request_redraw_all();
                return;
            }
            Msg::ScreenshotOutput { result, stale } => {
                self.record_screenshot_output(&result);
                let closer = self.close_after_output(&result);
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
            Msg::TextNote(note) => {
                if let State::Screenshot(viewer) = &mut self.state {
                    viewer.note = note;
                }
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
                        if self.closing.requested {
                            self.close_failed();
                            cx.accessibility_changed();
                        }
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
            // It goes on waiting. The line that says so, and the key that does not wait, are
            // under the picture.
            self.settings.leave();
            cx.accessibility_changed();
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
                self.update_step(cx);
                if std::mem::take(&mut self.settings.choose_folder)
                    && let Some(parent) = reuse::hwnd(cx.window())
                    && let Some(folder) = library::choose_folder(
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
        self.update_step(cx);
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
        let pal = self.pal;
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
            viewer.draw_text_card(p, &pal, library::Viewer::canvas(w, h), self.pointer);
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
            library::Viewer::canvas(w, h).inset(12.)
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

/// How close to a handle a press takes it, in logical pixels.
const HANDLE_GRAB: f32 = 8.;
const HANDLE_W: f32 = 10.;
/// The room under the preview for the strip, the transport row and the line of hints.
const BOTTOM: f32 = 170.;

/// The strip of frames, above the transport row. Its left and right ends are where the
/// scrubber's thumb is at the start and at the end, so both read the same time at an x.
fn strip_rect(w: f32, h: f32) -> Rect {
    let (_, timeline, _) = transport_rects(w, h);
    let inset = slider::THUMB / 2.;
    Rect::new(
        timeline.x + inset,
        timeline.y - 8. - strip::STRIP_H,
        (timeline.w - 2. * inset).max(0.),
        strip::STRIP_H,
    )
}

fn export_rect(w: f32) -> Rect {
    Rect::new(w - 24. - 96., chrome::TITLE_H + 7., 96., 30.)
}

impl Shell {
    fn draw_strip(&self, p: &mut Painter, strip: Rect, h: f32) {
        let pal = self.pal;
        let transport = &self.transport;
        if transport.duration <= 0 || strip.w <= 0. {
            self.draw_footer(p, strip, h, String::new);
            return;
        }
        let at = |t: i64| strip.x + strip.w * (t as f64 / transport.duration as f64) as f32;
        p.fill(strip, pal.page);
        let tiles = self.thumbs.tiles();
        let clip = p.clip(strip);
        if !tiles.is_empty() {
            let cell = strip.w / tiles.len() as f32;
            for (i, tile) in tiles.iter().enumerate() {
                let (Some(picture), cell) = (
                    tile,
                    Rect::new(strip.x + i as f32 * cell, strip.y, cell, strip.h),
                ) else {
                    continue;
                };
                let (x, y, right, bottom) = p.dev_rect(cell);
                let (pw, ph) = (picture.width as i32, picture.height as i32);
                let inner = p.clip(cell);
                p.blit(
                    picture,
                    0,
                    ph,
                    x + (right - x - pw) / 2,
                    y + (bottom - y - ph) / 2,
                );
                p.restore(inner);
            }
        }
        let kept = transport.kept();
        let (start, end) = (at(kept.start), at(kept.end));
        let pieces = transport.trim.kept();
        // What export writes: each kept piece from its preceding keyframe.
        let actual: Option<Vec<(i64, i64)>> = if transport.trim.is_full() {
            Some(vec![(0, transport.duration)])
        } else {
            let wanted: Vec<(i64, i64)> = pieces.iter().map(|r| (r.start, r.end)).collect();
            self.state.clip().and_then(|c| {
                c.boundaries
                    .resolve(&wanted)
                    .ok()
                    .map(|runs| runs.iter().map(|&(_, _, a, b)| (a, b)).collect())
            })
        };
        // What is trimmed away is dimmed: before the first piece, between pieces and after
        // the last.
        let shown: Vec<(f32, f32)> = match &actual {
            Some(runs) => runs.iter().map(|&(a, b)| (at(a), at(b))).collect(),
            None => pieces.iter().map(|r| (at(r.start), at(r.end))).collect(),
        };
        let mut from = strip.x;
        for &(a, b) in &shown {
            let cut = Rect::new(from, strip.y, a - from, strip.h);
            if cut.w > 0. {
                p.fill_a(cut, pal.pane, 0.78);
            }
            from = from.max(b);
        }
        let tail = Rect::new(from, strip.y, strip.right() - from, strip.h);
        if tail.w > 0. {
            p.fill_a(tail, pal.pane, 0.78);
        }
        p.restore(clip);
        for r in pieces {
            let (a, b) = (at(r.start), at(r.end));
            p.fill(Rect::new(a, strip.y - 2., (b - a).max(0.), 2.), pal.accent);
            p.fill(
                Rect::new(a, strip.bottom(), (b - a).max(0.), 2.),
                pal.accent,
            );
        }
        for x in [start, end] {
            let handle = Rect::new(x - HANDLE_W / 2., strip.y - 4., HANDLE_W, strip.h + 8.);
            p.rbox(handle, 3., pal.accent);
            p.rbox(
                Rect::new(handle.cx() - 1., handle.cy() - 8., 2., 16.),
                1.,
                pal.on_accent,
            );
        }
        if let Some(runs) = &actual {
            for &(snapped, _) in runs {
                p.fill(
                    Rect::new(at(snapped) - 1., strip.y - 4., 2., strip.h + 8.),
                    pal.warn,
                );
            }
        }
        // The marks of a piece about to be cut, as brackets under the strip.
        let marks = transport.trim.marks();
        for (mark, inward) in [(marks.0, 1.), (marks.1, -1.)] {
            let Some(t) = mark else { continue };
            let x = at(t);
            p.fill(Rect::new(x - 1., strip.bottom() + 2., 2., 6.), pal.warn);
            let (lo, hi) = if inward > 0. {
                (x, x + 6.)
            } else {
                (x - 6., x)
            };
            p.fill(Rect::new(lo, strip.bottom() + 6., hi - lo, 2.), pal.warn);
        }
        if let Some(piece) = transport.trim.marked() {
            let (a, b) = (at(piece.start), at(piece.end));
            p.fill(
                Rect::new(a, strip.bottom() + 6., (b - a).max(0.), 2.),
                pal.warn,
            );
        }
        let head = transport
            .displayed
            .as_ref()
            .map_or(transport.position, |frame| frame.pts);
        p.fill(
            Rect::new(at(head) - 1., strip.y - 6., 2., strip.h + 12.),
            pal.text,
        );
        self.draw_footer(p, strip, h, || match actual.as_deref() {
            None | Some([]) => "No decodable frames in this range".into(),
            Some([(a, b)]) => format!(
                "Export: {:.3} to {:.3} s (preceding keyframe; audio uses whole packets)",
                *a as f64 / TICKS_PER_SECOND,
                *b as f64 / TICKS_PER_SECOND
            ),
            Some(runs) => {
                let total: i64 = runs.iter().map(|(a, b)| b - a).sum();
                format!(
                    "Export: {} pieces, {:.3} s (each from its preceding keyframe; audio uses whole packets)",
                    runs.len(),
                    total as f64 / TICKS_PER_SECOND
                )
            }
        });
    }

    fn footer_status(&self) -> Option<String> {
        if let Some(error) = &self.save_error {
            Some(error.clone())
        } else if self.next_item.is_some() && self.save.status == SaveStatus::Saving {
            Some("Saving trim before switching…".into())
        } else if self.closing.waiting_for_save(&self.save) {
            Some("Saving trim before closing…".into())
        } else if let Some(cancel) = &self.exporting {
            let status = if cancel.load(Ordering::Relaxed) {
                "Cancelling export…".into()
            } else if let Some(note) = &self.export_note {
                note.clone()
            } else {
                format!("Exporting {}% — press Cancel to stop", self.export_progress)
            };
            Some(status)
        } else {
            self.note.clone().or_else(|| self.export_note.clone())
        }
    }

    fn draw_footer(&self, p: &mut Painter, strip: Rect, h: f32, idle: impl FnOnce() -> String) {
        let pal = self.pal;
        let status = self.footer_status();
        let warn = status.is_some();
        let line = status.unwrap_or_else(idle);
        let offer_force = self.save_error.is_some()
            && self.save.status != SaveStatus::Saved
            && !self.closing.force_trim;
        p.text(
            Face::Ui,
            12.,
            strip.x - slider::THUMB / 2.,
            h - if offer_force { 25. } else { 14. },
            &line,
            if warn { pal.warn } else { pal.muted },
            (strip.w + slider::THUMB).max(0.),
        );
        if offer_force {
            p.text(
                Face::Ui,
                12.,
                strip.x - slider::THUMB / 2.,
                h - 11.,
                "Ctrl+Shift+W closes without waiting for the trim to save.",
                pal.warn,
                (strip.w + slider::THUMB).max(0.),
            );
        }
    }
}

fn transport_rects(w: f32, h: f32) -> (Rect, Rect, Rect) {
    let y = h - 63.;
    (
        Rect::new(library::WIDTH + 24., y, 84., 34.),
        Rect::new(
            library::WIDTH + 123.,
            y,
            (w - library::WIDTH - 304.).max(0.),
            34.,
        ),
        Rect::new(w - 168., y, 144., 34.),
    )
}

fn preview_rect(w: f32, h: f32) -> Rect {
    let top = chrome::TITLE_H + 44.;
    Rect::new(
        library::WIDTH + 24.,
        top + 24.,
        (w - library::WIDTH - 48.).max(0.),
        (h - top - BOTTOM).max(0.),
    )
}

fn device_bounds(rect: Rect, scale: f32) -> (u32, u32) {
    (
        ((rect.right() * scale).round() - (rect.x * scale).round()).max(1.) as u32,
        ((rect.bottom() * scale).round() - (rect.y * scale).round()).max(1.) as u32,
    )
}

fn draw_preview(
    p: &mut Painter,
    pal: &Palette,
    preview: Rect,
    state: &State,
    frame: Option<&Frame>,
) {
    if let Some(frame) = frame {
        paint_picture(p, pal, preview, &frame.picture);
        return;
    }
    p.fill(preview, pal.page);
    let (message, detail) = match state {
        State::Loading { slow: false } => ("Opening capture".to_string(), String::new()),
        State::Loading { slow: true } => ("Still opening capture…".to_string(), String::new()),
        State::Unfinished => (
            "Recording unavailable".to_string(),
            "This recording is still being recorded or waiting for recovery.".to_string(),
        ),
        State::Empty => (
            "No captures yet".to_string(),
            "Take a screenshot to start your library.".into(),
        ),
        State::Screenshot(_) => return,
        State::Error(e) => ("Capture unavailable".to_string(), e.clone()),
        State::DecoderMissing(_, e) => ("Playback unavailable".to_string(), e.clone()),
        State::Ready(_) => ("Loading preview".to_string(), String::new()),
    };
    p.text_center(
        Face::Semibold,
        16.,
        Rect::new(preview.x, preview.cy() - 24., preview.w, 24.),
        &message,
        pal.text,
    );
    p.text_center(
        Face::Ui,
        13.,
        Rect::new(
            preview.x + 12.,
            preview.cy() + 4.,
            (preview.w - 24.).max(0.),
            30.,
        ),
        &detail,
        pal.muted,
    );
}

fn paint_picture(
    p: &mut Painter,
    pal: &Palette,
    preview: Rect,
    picture: &mdshared_text::bitmap::Bitmap,
) {
    p.fill(preview, pal.page);
    let (x, y, right, bottom) = p.dev_rect(preview);
    let (w, h) = (picture.width as i32, picture.height as i32);
    let clip = p.clip(preview);
    p.blit(
        picture,
        0,
        h,
        x + (right - x - w) / 2,
        y + (bottom - y - h) / 2,
    );
    p.restore(clip);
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
    let mut shell = Shell::new(open.id, root, if dark { DARK } else { LIGHT });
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

/// The log of the editor's annotation saves, one line each, in the library's `log` folder.
const ANNOTATION_SAVE_LOG: &str = "annotation-save.log";
const ANNOTATION_SAVE_LOG_MAX: u64 = 256 * 1024;

/// One line per save: the capture, how long the journal lock was held, or why it failed.
/// The live batch reads the lock time; nothing depends on the line being written.
fn log_annotation_save(
    root: &Path,
    source: &mdcap_library::ScreenshotSource,
    result: &io::Result<mdcap_library::annotations::Saved>,
) {
    use std::io::Write as _;
    let id = source.entry().capture.id.to_text();
    let line = match result {
        Ok(saved) => format!(
            "annotation_save id={id} lock_held_us={}",
            saved.lock_held.as_micros()
        ),
        Err(error) => format!(
            "annotation_save id={id} failed: {}",
            error.to_string().replace(['\r', '\n'], " ")
        ),
    };
    let dir = root.join("log");
    let path = dir.join(ANNOTATION_SAVE_LOG);
    if std::fs::metadata(&path).is_ok_and(|metadata| metadata.len() > ANNOTATION_SAVE_LOG_MAX) {
        let _ = std::fs::rename(&path, dir.join("annotation-save.old.log"));
    }
    let written = std::fs::create_dir_all(&dir).and_then(|()| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .and_then(|mut file| writeln!(file, "{line}"))
    });
    if let Err(error) = written {
        eprintln!("Cannot log the annotation save: {error}");
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn a_pending_switch_blocks_new_trim_gestures_and_waits_for_the_active_drag_save() {
        let current = CaptureId::new(2, 0);
        let next = CaptureId::new(3, 0);
        let mut shell = Shell::new(current, Ok(PathBuf::new()), LIGHT);
        shell.save.status = SaveStatus::Saving;
        shell.save.edit = 1;
        assert!(shell.queue_selection(next));
        assert!(!shell.trim_gestures_allowed());
        shell.grab = Some(HandleGrab {
            handle: Handle::Start,
            pointer: 0.,
            edge: 0,
        });
        assert!(shell.save.acknowledge(1, &Ok(())));
        assert_eq!(shell.take_ready_selection(), None);
        shell.grab = None;
        shell.save.status = SaveStatus::Saving;
        shell.save.edit = 2;
        assert_eq!(shell.take_ready_selection(), None);
        assert!(!shell.save.acknowledge(1, &Ok(())));
        assert!(shell.save.acknowledge(2, &Ok(())));
        assert_eq!(shell.take_ready_selection(), Some(next));
    }

    #[test]
    fn a_later_open_replaces_the_pending_id_while_export_and_trim_are_busy() {
        let mut shell = Shell::new(CaptureId::new(2, 0), Ok(PathBuf::new()), LIGHT);
        let first = CaptureId::new(3, 0);
        let latest = CaptureId::new(4, 0);
        shell.exporting = Some(Arc::new(AtomicBool::new(false)));
        assert!(shell.queue_selection(first));
        assert!(shell.queue_selection(latest));
        assert_eq!(shell.take_ready_selection(), None);
        shell.exporting = None;
        shell.save.status = SaveStatus::Saving;
        assert_eq!(shell.take_ready_selection(), None);
        shell.save.status = SaveStatus::Saved;
        assert_eq!(shell.take_ready_selection(), Some(latest));
    }

    #[test]
    fn screenshot_save_failure_survives_a_queued_switch() {
        let mut shell = Shell::new(CaptureId::new(2, 0), Ok(PathBuf::new()), LIGHT);
        shell.screenshot_output = true;
        let next = CaptureId::new(4, 0);
        shell.queue_selection(next);
        assert_eq!(shell.take_ready_selection(), None);
        let error = "Save failed for existing.png: file exists";
        shell.record_screenshot_output(&Err(error.into()));
        assert_eq!(shell.take_ready_selection(), Some(next));
        shell.clear_export_result();
        assert_eq!(shell.output_error.as_deref(), Some(error));
    }

    fn history_entry(id: CaptureId, used: bool) -> mdcap_library::HistoryEntry {
        let mut capture = mdcap_model::journal::Capture::new(id, 1, CaptureKind::Screenshot);
        capture.used = used;
        mdcap_library::HistoryEntry {
            capture,
            directory: None,
            journal_uncertain: false,
            annotation_uncertain: false,
            stray_damage: false,
        }
    }

    #[test]
    fn a_load_result_from_a_superseded_entry_is_never_shown() {
        let id = CaptureId::new(2, 0);
        let mut shell = Shell::new(id, Ok(PathBuf::new()), LIGHT);
        let aiming = history_entry(id, false);
        let confirmed = history_entry(id, true);
        // Before any snapshot there is nothing to compare with: the result stands.
        assert!(!shell.superseded(Some(&aiming)));
        assert!(!shell.superseded(None));
        // Edit opened the capture while it was being aimed; the snapshot then learns the
        // confirmed entry while that load still runs.
        shell.history.replace(vec![confirmed.clone()]);
        assert!(shell.superseded(Some(&aiming)));
        // A load that looked the capture up itself and found nothing is just as stale.
        assert!(shell.superseded(None));
        // The reload reads the current entry, so its result, error or not, is shown.
        assert!(!shell.superseded(Some(&confirmed)));
        // A capture the snapshot does not list has no newer entry to prefer.
        shell.history.replace(Vec::new());
        assert!(!shell.superseded(Some(&aiming)));
    }

    #[test]
    fn a_silent_resident_delays_the_window_for_a_bounded_time_only() {
        use reuse::{Admission, Show};
        let mut shell = Shell::new(None, Ok(PathBuf::new()), LIGHT);
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        assert_eq!(
            shell.admission_gate(Admission::Unanswered, at(0), true, false),
            Show::Defer
        );
        assert_eq!(
            shell.admission_gate(Admission::Unanswered, at(4_000), true, false),
            Show::Defer
        );
        // An answer in between starts the count again.
        assert_eq!(
            shell.admission_gate(Admission::Busy, at(4_500), true, false),
            Show::Defer
        );
        assert_eq!(
            shell.admission_gate(Admission::Unanswered, at(5_500), true, false),
            Show::Defer
        );
        assert_eq!(
            shell.admission_gate(Admission::Unanswered, at(10_400), true, false),
            Show::Defer
        );
        assert_eq!(
            shell.admission_gate(Admission::Unanswered, at(10_500), true, false),
            Show::Reveal
        );
        assert!(!shell.restart_notice);
        // A resident that says a capture is active is believed for as long as it says so.
        assert_eq!(
            shell.admission_gate(Admission::Busy, at(3_600_000), true, false),
            Show::Defer
        );
    }

    #[test]
    fn a_resident_of_another_build_shows_the_window_with_the_restart_notice() {
        use reuse::{Admission, Show};
        let mut shell = Shell::new(None, Ok(PathBuf::new()), LIGHT);
        let now = Instant::now();
        assert_eq!(
            shell.admission_gate(Admission::VersionMismatch, now, true, false),
            Show::Reveal
        );
        assert!(shell.restart_notice);
        // The notice stays for the life of the window.
        assert_eq!(
            shell.admission_gate(Admission::Admit, now, false, false),
            Show::Activate
        );
        assert!(shell.restart_notice);
    }

    fn editor_playing_sound(now: Instant) -> Shell {
        let mut shell = Shell::new(CaptureId::new(0, 0), Ok(PathBuf::new()), LIGHT);
        let transport = &mut shell.transport;
        let heard = PreviewClock {
            started: now,
            pts: 450_000,
            lead: Duration::ZERO,
        };
        transport.clock = Some(PreviewClock {
            pts: 480_000,
            ..heard
        });
        transport.displayed = Some(Frame::test_picture(500_000));
        transport.duration = 1_000_000;
        transport.trim = Trim::new(transport.duration, None);
        transport.play = true;
        transport.next_tick = Some(now);
        transport.play_pressed = true;
        let sound = Sound::detached();
        sound.play(heard, transport.kept());
        sound.publish_current(heard);
        transport.sound = Some(sound);
        shell
    }

    /// A window on Settings, over a screenshot with an annotation that is not saved.
    fn editing_behind_settings(directory: &crate::annotation::TestDirectory) -> Shell {
        use crate::annotation::{Command, Tool};
        let mut viewer = recognise::tests::viewer(directory, 40, 30);
        viewer.edit.command(Command::Tool(Tool::Line));
        viewer.edit.press([2., 2.], 5.);
        viewer.edit.moved([30., 20.], false);
        viewer.edit.release();
        assert!(viewer.dirty());
        let mut shell = Shell::new(CaptureId::new(2, 0), Ok(PathBuf::new()), LIGHT);
        shell.state = State::Screenshot(Box::new(viewer));
        shell.settings.shown = true;
        shell
    }

    fn viewer(shell: &Shell) -> &library::Viewer {
        let State::Screenshot(viewer) = &shell.state else {
            panic!("no screenshot");
        };
        viewer
    }

    /// The note about closing is under the picture, so it is only said once Settings is gone.
    fn told_to_close_again(shell: &Shell) -> bool {
        !shell.settings.shown && viewer(shell).note.to_lowercase().contains("close again")
    }

    #[test]
    fn a_close_from_settings_shows_why_the_window_stays() {
        let directory = crate::annotation::TestDirectory::new("close-settings");
        let mut shell = editing_behind_settings(&directory);
        shell.annotations_not_saved(true, "conflict");
        // Nobody is closing: Settings stays.
        assert!(shell.settings.shown);
        assert!(!shell.may_close(Closer::User));
        assert!(told_to_close_again(&shell) && viewer(&shell).dirty());
        assert!(shell.may_close(Closer::User));
        assert!(!viewer(&shell).dirty());

        // The save that a close was waiting for fails.
        let directory = crate::annotation::TestDirectory::new("close-settings-save");
        let mut shell = editing_behind_settings(&directory);
        shell.annotation_close = Some(Closer::User);
        shell.annotations_not_saved(false, "disk full");
        assert!(told_to_close_again(&shell) && viewer(&shell).dirty());

        // The trim's line and an export's are under the picture too.
        let mut shell = editor_playing_sound(Instant::now());
        shell.settings.shown = true;
        shell.exporting = Some(Arc::new(AtomicBool::new(false)));
        assert!(!shell.allows_close());
        shell.close_failed();
        assert!(!shell.settings.shown);
        assert!(shell.footer_status().unwrap().contains("before closing"));
    }

    /// "Restart to update" with Settings open and annotations that cannot be saved: whatever the
    /// order, the user's own closes are two, and the first one says what the second does.
    #[test]
    fn the_updaters_close_is_neither_of_the_two_that_discard_edits() {
        // The edits are in conflict already.
        let directory = crate::annotation::TestDirectory::new("update-conflict");
        let mut shell = editing_behind_settings(&directory);
        shell.annotations_not_saved(true, "conflict");
        assert!(!shell.may_close(Closer::Update));
        assert!(!shell.settings.shown && viewer(&shell).dirty());
        assert!(
            viewer(&shell)
                .note
                .contains("Discard my changes and reload")
        );
        assert!(!told_to_close_again(&shell));
        assert!(!shell.may_close(Closer::User));
        assert!(told_to_close_again(&shell) && viewer(&shell).dirty());
        // Asked again after the user was warned, it does not discard, and takes the warning
        // it writes over back.
        shell.settings.shown = true;
        assert!(!shell.may_close(Closer::Update));
        assert!(viewer(&shell).dirty() && !told_to_close_again(&shell));
        assert!(!shell.may_close(Closer::User));
        assert!(told_to_close_again(&shell) && viewer(&shell).dirty());
        assert!(shell.may_close(Closer::User));
        assert!(!viewer(&shell).dirty());

        // The save it waits for fails, by a conflict or otherwise.
        for conflict in [false, true] {
            let directory = crate::annotation::TestDirectory::new("update-save");
            let mut shell = editing_behind_settings(&directory);
            assert!(shell.may_close(Closer::Update));
            shell.annotation_close = Some(Closer::Update);
            shell.annotations_not_saved(conflict, "disk full");
            assert!(!shell.settings.shown && viewer(&shell).dirty());
            assert!(!viewer(&shell).note.is_empty() && !told_to_close_again(&shell));
            // The user's first close: told, or the save is tried once more. Never discarded.
            assert_eq!(shell.may_close(Closer::User), !conflict);
            assert!(viewer(&shell).dirty());
        }
        // Told by a failed save of their own close, the user still has both.
        let directory = crate::annotation::TestDirectory::new("update-armed");
        let mut shell = editing_behind_settings(&directory);
        shell.annotation_close = Some(Closer::User);
        shell.annotations_not_saved(false, "disk full");
        assert!(shell.may_close(Closer::Update));
        assert!(viewer(&shell).dirty() && !viewer(&shell).discard_on_close);
    }

    #[test]
    fn the_updaters_close_is_taken_back_when_it_fails_or_is_stopped() {
        let now = Instant::now();
        let mut shell = editor_playing_sound(now);
        shell.close_wanted(Closer::Update);
        shell.pause_for_close(now, false);
        assert!(shell.closing.requested && shell.closing.for_update);
        // The trim could not be saved: the window can be used again.
        shell.close_failed();
        assert!(!shell.closing.requested);

        shell.annotation_close = Some(Closer::Update);
        shell.close_wanted(Closer::Update);
        shell.pause_for_close(now, false);
        shell.update_withdrawn();
        assert!(!shell.closing.requested && shell.annotation_close.is_none());

        // The user's own close is not the updater's to take back, whoever asked first.
        for order in [
            [Closer::User, Closer::Update],
            [Closer::Update, Closer::User],
        ] {
            let mut shell = editor_playing_sound(now);
            for closer in order {
                shell.close_wanted(closer);
                shell.pause_for_close(now, false);
            }
            shell.annotation_close = Some(Closer::User);
            shell.update_withdrawn();
            shell.close_failed();
            assert!(shell.closing.requested, "{order:?}");
            assert_eq!(shell.annotation_close, Some(Closer::User));
        }
    }

    #[test]
    fn requesting_close_pauses_sound_immediately_and_keeps_the_heard_position() {
        let now = Instant::now();
        let mut shell = editor_playing_sound(now);
        shell.pause_for_close(now, false);
        assert!(shell.closing.requested);
        assert!(!shell.transport.play && !shell.transport.play_pressed);
        assert_eq!(shell.transport.position, 450_000);
        assert!(shell.transport.clock.is_none() && shell.transport.next_tick.is_none());
        let sound = shell.transport.sound.as_ref().unwrap();
        assert!(
            sound.is_current(2),
            "close should pause, leaving shutdown to final close"
        );
        assert!(sound.play_command().is_none());
        assert!(sound.clock().is_none());
    }

    #[test]
    fn external_close_during_export_shows_feedback_without_cancelling() {
        let mut shell = editor_playing_sound(Instant::now());
        let cancel = Arc::new(AtomicBool::new(false));
        shell.exporting = Some(Arc::clone(&cancel));
        assert!(!shell.allows_close());
        assert!(!shell.closing.requested);
        assert!(!cancel.load(Ordering::Relaxed));
        assert!(shell.footer_status().unwrap().contains("before closing"));
        shell.exporting = None;
        assert!(shell.allows_close());
    }

    #[test]
    fn sound_stays_paused_until_the_trim_close_gate_is_clear() {
        let now = Instant::now();
        let mut shell = editor_playing_sound(now);
        shell.save = SaveProgress {
            edit: 2,
            status: SaveStatus::Saving,
        };
        shell.pause_for_close(now, false);
        assert!(!shell.closing.can_close(&shell.save, false));
        assert!(!shell.save.acknowledge(1, &Ok(())));
        assert!(shell.save.acknowledge(2, &Ok(())));
        assert!(shell.closing.can_close(&shell.save, false));

        shell.save.status = SaveStatus::Conflict;
        assert!(
            !shell.closing.can_close(&shell.save, false),
            "trim still pending"
        );
        shell.pause_for_close(now, true);
        assert!(shell.closing.can_close(&shell.save, false));
        let sound = shell.transport.sound.as_ref().unwrap();
        assert!(sound.is_current(2) && sound.play_command().is_none());
        shell.retire_sound();
        assert!(shell.transport.sound.is_none());
    }

    #[test]
    fn close_waits_for_both_latest_trim_and_export() {
        let mut closing = CloseProgress {
            requested: true,
            ..CloseProgress::default()
        };
        let mut save = SaveProgress {
            edit: 2,
            status: SaveStatus::Saving,
        };
        assert!(!save.acknowledge(1, &Ok(())));
        assert!(!closing.can_close(&save, true));
        assert!(
            !closing.can_close(&save, false),
            "export finished before save"
        );
        assert!(save.acknowledge(2, &Err(io::Error::other("disk error"))));
        assert!(
            !closing.can_close(&save, false),
            "export finished but save failed"
        );
        assert!(
            !closing.can_close(&save, true),
            "export still running and save failed"
        );

        closing.force_trim = true;
        assert!(
            !closing.can_close(&save, true),
            "forcing trim still waits for export"
        );
        assert!(closing.can_close(&save, false));
        closing.force_trim = false;
        save.status = SaveStatus::Saving;
        save.edit = 3;
        assert!(save.acknowledge(3, &Ok(())));
        assert!(
            !closing.can_close(&save, true),
            "save completed before export"
        );
        assert!(closing.can_close(&save, false));
    }

    #[test]
    fn export_feedback_clears_with_trim_and_save_errors_win() {
        let mut shell = Shell::new(CaptureId::new(0, 0), Ok(PathBuf::new()), LIGHT);
        shell.export_folder = Some(PathBuf::from("folder"));
        shell.export_note = Some("Exported".into());
        shell.export_range = Some(Range { start: 0, end: 10 });
        assert_eq!(shell.footer_status().as_deref(), Some("Exported"));
        shell.save_error = Some("save error".into());
        shell.note = Some("note".into());
        shell.exporting = Some(Arc::new(AtomicBool::new(false)));
        assert_eq!(shell.footer_status().as_deref(), Some("save error"));
        shell.clear_export_result();
        assert!(
            shell.export_note.is_none()
                && shell.export_folder.is_none()
                && shell.export_range.is_none()
        );
        shell.save_error = None;
        shell.note = None;
        shell.exporting = None;
        shell.export_note = Some("No decodable frames".into());
        shell.clear_export_result();
        assert_eq!(shell.footer_status(), None);
    }
    #[test]
    fn export_panic_becomes_completion_error() {
        let error = guarded_export::<()>(|| panic!("export panic")).unwrap_err();
        assert_eq!(error.to_string(), "Export worker failed");
    }
    use mdcap_model::journal::{self, CaptureKind, Record};
    use std::fs;
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "mdcap-ui-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn add(&self, id: CaptureId, bytes: &[u8]) {
            self.add_kind(id, bytes, CaptureKind::Recording);
        }
        fn add_kind(&self, id: CaptureId, bytes: &[u8], kind: CaptureKind) {
            let dir = self.0.join("2026/12/10").join(format!("120000-{id}"));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("clip.mp4"), bytes).unwrap();
            let record = Record::Created {
                id,
                time_ms: id.time_ms(),
                kind,
                width: 1280,
                height: 720,
                app: String::new(),
                title: String::new(),
                taken: String::new(),
                extra: vec![],
            };
            use std::io::Write;
            let mut journal = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.0.join("journal.txt"))
                .unwrap();
            writeln!(journal, "{}", journal::encode(&record)).unwrap();
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn media_tool(name: &str) -> std::process::Command {
        use std::os::windows::process::CommandExt;
        let on_path = std::env::var_os("PATH")
            .into_iter()
            .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
            .map(|dir| dir.join(name))
            .find(|exe| exe.is_file());
        let bundled = Path::new("C:/Program Files/Shutter Encoder/app/Library").join(name);
        let mut command = std::process::Command::new(on_path.unwrap_or(bundled));
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        command
    }

    fn media_output(command: &mut std::process::Command) -> String {
        let out = command
            .output()
            .unwrap_or_else(|e| panic!("{command:?}: {e}"));
        assert!(
            out.status.success(),
            "{command:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    #[test]
    #[ignore = "requires Windows Media Foundation and ffmpeg/ffprobe"]
    fn preview_pts_match_ffprobe_for_ordinary_and_fragmented_clips() {
        use mdcap_media::decoder::{Backend, Factory};
        let mut backends = vec![None, Some(Backend::Software)];
        if Factory::new(mdcap_media::decoder::Stream::H264)
            .unwrap()
            .has_hardware_mft()
        {
            backends.push(Some(Backend::HardwareMft));
        } else {
            eprintln!("No dedicated H.264 hardware MFT enumerated");
        }
        let fixture = Fixture::new();
        let source = fixture.0.join("vfr-h264.mp4");
        media_output(
            media_tool("ffmpeg.exe")
                .args([
                    "-v",
                    "error",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=162x90:rate=12:duration=3",
                    "-vf",
                    r"select=not(eq(mod(n\,5)\,1))",
                    "-fps_mode",
                    "vfr",
                    "-c:v",
                    "libx264",
                    "-g",
                    "8",
                    "-sc_threshold",
                    "0",
                    "-bf",
                    "2",
                    "-pix_fmt",
                    "yuv420p",
                    "-colorspace",
                    "bt709",
                    "-color_trc",
                    "bt709",
                    "-color_primaries",
                    "bt709",
                    "-color_range",
                    "tv",
                    "-chroma_sample_location",
                    "left",
                    "-use_editlist",
                    "0",
                    "-movflags",
                    "+faststart+negative_cts_offsets",
                ])
                .arg(&source),
        );

        let bytes = fs::read(&source).unwrap();
        let mut movie = mdcap_mux::reader::read_index(&mut io::Cursor::new(&bytes)).unwrap();
        let video = movie.tracks.first_mut().unwrap();
        assert!(video.samples.iter().any(|s| !s.key));
        assert!(video.samples.iter().any(|s| s.cto != 0));
        // Use the recorder's top-left aperture on a real, inter-frame coded video.
        let entry = &mut video.entry;
        entry.extend_from_slice(&40u32.to_be_bytes());
        entry.extend_from_slice(b"clap");
        for field in [161u32, 1, 89, 1, u32::MAX, 2, u32::MAX, 2] {
            entry.extend_from_slice(&field.to_be_bytes());
        }
        let size = entry.len() as u32;
        entry[..4].copy_from_slice(&size.to_be_bytes());
        let ordinary = mdcap_mux::movie::progressive(&movie)
            .unwrap()
            .assemble(&bytes)
            .unwrap();
        // The first frame of the ordinary clip per backend, at 1:1 (the preview bounds
        // are the aperture itself), so the GPU video processor and the CPU converter can
        // be compared on colour alone.
        let mut firsts: Vec<(Backend, Vec<u8>)> = Vec::new();
        for (id, bytes, size, fragmented) in [
            (CaptureId::new(50, 0), ordinary.as_slice(), (161, 89), false),
            (
                CaptureId::new(51, 0),
                include_bytes!(
                    "../../mdcap-mux/tests/fixtures/no-pause-phase-521-56930bc.fragmented.mp4"
                )
                .as_slice(),
                (1280, 720),
                true,
            ),
        ] {
            fixture.add(id, bytes);
            let State::Ready(clip) = load(&fixture.0, id, Arc::new(AtomicBool::new(false))) else {
                panic!("fixture did not open");
            };
            assert_eq!(clip.fragmented.is_some(), fragmented);
            let reference: Vec<_> = media_output(
                media_tool("ffprobe.exe")
                    .args([
                        "-v",
                        "error",
                        "-select_streams",
                        "v:0",
                        "-show_entries",
                        "frame=best_effort_timestamp_time",
                        "-of",
                        "csv=p=0",
                    ])
                    .arg(&clip.path),
            )
            .lines()
            .filter_map(|line| {
                line.split(',')
                    .next()?
                    .parse::<f64>()
                    .ok()
                    .map(|s| (s * TICKS_PER_SECOND).round() as i64)
            })
            .collect();
            assert!(reference.len() >= 4);
            for &backend in &backends {
                let (send, recv) = std::sync::mpsc::channel();
                let worker = Worker::start_with_backend(
                    clip.path.clone(),
                    Arc::clone(&clip.movie),
                    backend,
                    move |reply| send.send(reply).unwrap(),
                )
                .unwrap();
                let at_size = |action, bounds| {
                    worker.request(action, bounds);
                    let reply = recv.recv_timeout(Duration::from_secs(15)).unwrap();
                    assert!(worker.is_current(&reply));
                    reply.result.unwrap()
                };
                let request = |action| at_size(action, size);
                let check = |frame: Frame, expected: i64| {
                    assert!(
                        (frame.pts - expected).abs() <= 5,
                        "actual {}, expected {expected}",
                        frame.pts
                    );
                    assert_eq!((frame.picture.width, frame.picture.height), size);
                    assert!(
                        frame
                            .picture
                            .pixels
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .any(|px| px[..3].iter().any(|&channel| channel > 32))
                    );
                };
                let first = request(Action::Seek(0)).unwrap();
                if let Some(backend) = backend {
                    assert_eq!(first.backend, backend);
                }
                use mdcap_media::decoder::PicturePath;
                match first.backend {
                    Backend::Dxva => assert_eq!(first.path, PicturePath::VideoProcessor),
                    Backend::Software => assert_eq!(first.path, PicturePath::Processor),
                    Backend::HardwareMft => {}
                }
                eprintln!(
                    "Media Foundation {:?} via {:?} for {size:?}",
                    first.backend, first.path
                );
                if !fragmented {
                    firsts.push((first.backend, first.picture.pixels.clone()));
                }
                let (w, h) = size;
                let mut bitmap = mdshared_text::bitmap::Bitmap::new(w + 4, h + 4);
                let mut gfx = mdshared_ui::gfx::Gfx::new();
                let mut painter = Painter::new(&mut bitmap, &mut gfx, 1.0);
                paint_picture(
                    &mut painter,
                    &DARK,
                    Rect::new(0., 0., (w + 4) as f32, h as f32),
                    &first.picture,
                );
                let offset = (h / 2 * w + w / 2) as usize;
                let pixel = first.picture.pixels.as_chunks::<4>().0[offset];
                let offset = (h / 2 * (w + 4) + w / 2 + 2) as usize;
                assert_eq!(bitmap.pixels.as_chunks::<4>().0[offset], pixel);
                check(first, reference[0]);
                let resized = at_size(Action::Seek(0), (w / 2, h)).unwrap();
                assert!((resized.pts - reference[0]).abs() <= 5);
                assert_eq!(resized.picture.width, w / 2);
                assert!(resized.picture.height < h);
                for &expected in &reference[1..] {
                    check(request(Action::Next).unwrap(), expected);
                }
                assert!(request(Action::Next).is_none());
                for i in [reference.len() - 2, 1, reference.len() / 2, 0] {
                    let mid = (reference[i] + reference[i + 1]) / 2;
                    check(request(Action::Seek(mid)).unwrap(), reference[i]);
                    check(request(Action::Next).unwrap(), reference[i + 1]);
                }
                if !fragmented {
                    request(Action::Seek(0)).unwrap();
                    let ahead = reference[reference.len() / 2];
                    worker.set_clock(Some((
                        PreviewClock {
                            started: Instant::now(),
                            pts: ahead,
                            lead: Duration::ZERO,
                        },
                        DEFAULT_REFRESH,
                    )));
                    let caught_up = request(Action::Next).unwrap();
                    assert!(caught_up.skipped > 0);
                    assert!(caught_up.pts >= ahead - 200_000);
                    worker.set_clock(None);
                }
                eprintln!(
                    "{} frames matched ffprobe for {size:?}, fragmented={fragmented}",
                    reference.len()
                );
            }
            // Both paths converted the same first frame at 1:1 (the preview bounds are
            // the aperture), so ffmpeg's own BT.709 limited conversion is the
            // reference: neither path may carry a systematic shift, and both stay
            // close to it. The absolute part is looser than rounding because the video
            // processor's chroma filter differs from swscale's on hard colour edges.
            if !fragmented {
                let reference = media_tool("ffmpeg.exe")
                    .args([
                        "-v",
                        "error",
                        "-y",
                        "-i",
                        source.to_str().unwrap(),
                        "-frames:v",
                        "1",
                        "-f",
                        "rawvideo",
                        "-pix_fmt",
                        "rgb24",
                        "-",
                    ])
                    .output()
                    .unwrap()
                    .stdout;
                // This ffmpeg build applies the container's clean aperture and rounds
                // the result to even sizes, so the 162 x 90 raster is taken whole from
                // the source before assembly and the aperture is cut here.
                let (raster, crop) = ((162usize, 90usize), (161usize, 89usize));
                assert_eq!(reference.len(), raster.0 * raster.1 * 3);
                for (backend, pixels) in &firsts {
                    assert_eq!(pixels.len(), crop.0 * crop.1 * 4);
                    let (mut abs, mut signed) = ([0f64; 3], [0f64; 3]);
                    for y in 0..crop.1 {
                        for x in 0..crop.0 {
                            for (c, channel) in (0..3).enumerate() {
                                // The frame is BGRA, ffmpeg's reference is RGB.
                                let ours = f64::from(pixels[(y * crop.0 + x) * 4 + 2 - c]);
                                let theirs = f64::from(reference[(y * raster.0 + x) * 3 + c]);
                                abs[channel] += (ours - theirs).abs();
                                signed[channel] += ours - theirs;
                            }
                        }
                    }
                    let per = (crop.0 * crop.1) as f64;
                    eprintln!(
                        "{backend:?} against ffmpeg, mean channel difference: abs [{:.2} {:.2} {:.2}], signed [{:.2} {:.2} {:.2}]",
                        abs[0] / per,
                        abs[1] / per,
                        abs[2] / per,
                        signed[0] / per,
                        signed[1] / per,
                        signed[2] / per
                    );
                    for c in 0..3 {
                        assert!(
                            signed[c].abs() / per <= 3.,
                            "{backend:?} carries a systematic shift of {:.2} levels on channel {c}",
                            signed[c].abs() / per
                        );
                        assert!(
                            abs[c] / per <= 15.,
                            "{backend:?} strays {:.2} levels from the reference on channel {c}",
                            abs[c] / per
                        );
                    }
                }
            }
            firsts.clear();
            if !fragmented {
                use std::io::Write;
                let corrupt = fixture.0.join("corrupt-sample.mp4");
                fs::copy(&clip.path, &corrupt).unwrap();
                let offset = clip.movie.video().unwrap().samples[0].offset;
                let mut file = fs::OpenOptions::new().write(true).open(&corrupt).unwrap();
                file.seek(SeekFrom::Start(offset)).unwrap();
                file.write_all(&[0xff; 4]).unwrap();
                drop(file);
                let (send, recv) = std::sync::mpsc::channel();
                let worker = Worker::start(corrupt, Arc::clone(&clip.movie), move |reply| {
                    send.send(reply).unwrap();
                })
                .unwrap();
                let seek = |pts| {
                    worker.request(Action::Seek(pts), size);
                    recv.recv_timeout(Duration::from_secs(15)).unwrap().result
                };
                let backend = seek(clip.duration).unwrap().unwrap().backend;
                let recovered = seek(0).unwrap().unwrap();
                assert!(recovered.pts > reference[0]);
                assert_eq!(seek(clip.duration).unwrap().unwrap().backend, backend);
            }
        }
    }
    #[test]
    fn late_refreshes_skip_queued_frames_without_moving_the_clock() {
        let start = Instant::now();
        let clock = PreviewClock {
            started: start,
            pts: 500_000,
            lead: Duration::ZERO,
        };
        let period = Duration::from_millis(16);
        let cadence = Cadence {
            monitor: Some((0, 0, 1280, 720)),
            phase: start,
            period,
            compositor: Some(period),
        };
        let mut queue = VecDeque::from([660_000, 820_000, 980_000]);
        let stalled = start + Duration::from_millis(51);
        assert_eq!(
            latest_due(&mut queue, clock.media_time_now(stalled), |pts| *pts),
            Some(980_000)
        );
        assert!(queue.is_empty());
        queue.extend([1_140_000, 1_300_000, 1_460_000]);
        // The first of these is due 14 ms after the stall: its tick is that picture's
        // own time (64 ms, a blank here), not one refresh after the late tick.
        let due = clock.due(1_140_000);
        assert_eq!(due, start + Duration::from_millis(64));
        let next = next_tick(stalled, cadence, due);
        assert_eq!(next, start + Duration::from_millis(64));
        assert_eq!(
            latest_due(&mut queue, clock.media_time_now(next), |pts| *pts),
            Some(1_140_000)
        );
        assert_eq!(queue.len(), 2);
    }

    fn grid(phase: Instant, period: Duration) -> Cadence {
        Cadence {
            monitor: Some((0, 0, 3440, 1440)),
            phase,
            period,
            compositor: Some(period),
        }
    }

    #[test]
    fn present_ticks_wait_for_the_picture_and_land_on_a_vertical_blank() {
        let start = Instant::now();
        // 144 Hz blanks that do not share a phase with the pictures.
        let period = Duration::from_nanos(1_000_000_000 / 144);
        let cadence = grid(start + Duration::from_millis(3), period);
        let frame = Duration::from_nanos(1_000_000_000 / 60);
        for n in 0..240u32 {
            let due = start + frame * n;
            let tick = next_tick(start, cadence, due);
            assert!(tick >= due, "tick before picture {n}");
            assert!(tick - due < period, "tick {n} skipped a blank");
            assert_eq!((tick - cadence.phase).as_nanos() % period.as_nanos(), 0);
        }
        // A picture that is late already waits for the next blank rather than waking at once.
        let now = start + Duration::from_secs(10);
        let tick = next_tick(now, cadence, now - Duration::from_millis(50));
        assert!(tick >= now);
        assert!(tick - now < period);
        // One that is not due yet is not shown early, however near the blank is.
        let due = now + Duration::from_millis(20);
        assert!(next_tick(now, cadence, due) >= due);
    }

    #[test]
    fn thirty_pictures_a_second_wake_thirty_times_on_a_144_hz_display() {
        let start = Instant::now();
        let period = Duration::from_nanos(1_000_000_000 / 144);
        let cadence = grid(start + Duration::from_millis(3), period);
        let frame = Duration::from_nanos(1_000_000_000 / 30);
        let (mut wakes, mut last) = (0, start);
        for n in 0..300u32 {
            let tick = next_tick(last, cadence, start + frame * n);
            if tick > last {
                wakes += 1;
                last = tick;
            }
        }
        assert!((300..=301).contains(&wakes), "{wakes} wakes in ten seconds");
        // And 144 pictures a second still get every blank.
        let (mut wakes, mut last) = (0, start);
        for n in 0..1440u32 {
            let tick = next_tick(last, cadence, start + period * n);
            if tick > last {
                wakes += 1;
                last = tick;
            }
        }
        assert!(
            (1439..=1440).contains(&wakes),
            "{wakes} wakes in ten seconds"
        );
    }

    #[test]
    fn cadence_follows_the_monitor_and_the_display_mode() {
        let start = Instant::now();
        let period = Duration::from_nanos(6_944_445);
        let cadence = grid(start, period);
        assert!(!cadence.stale(Some((0, 0, 3440, 1440)), Some(period)));
        // The window moved to another monitor, or the desktop was rearranged.
        assert!(cadence.stale(Some((3440, 0, 1920, 1080)), Some(period)));
        assert!(cadence.stale(None, Some(period)));
        // The same monitor changed its refresh rate.
        assert!(cadence.stale(Some((0, 0, 3440, 1440)), Some(DEFAULT_REFRESH)));
        assert!(cadence.stale(Some((0, 0, 3440, 1440)), None));
    }

    #[test]
    fn composition_grid_trusts_the_compositor_only_on_the_monitors_rate() {
        let start = Instant::now();
        let period = Duration::from_nanos(6_944_445);
        let blank = start + Duration::from_millis(3);
        // Agrees with the monitor within half a millisecond: its phase is used.
        assert_eq!(
            composition_grid(
                start,
                Some(period + Duration::from_micros(400)),
                Some((blank, period))
            ),
            (blank, period)
        );
        // The compositor times another monitor: the monitor's rate, counted from now.
        let slow = Duration::from_nanos(16_666_667);
        assert_eq!(
            composition_grid(start, Some(slow), Some((blank, period))),
            (start, slow)
        );
        // No monitor and no compositor.
        assert_eq!(
            composition_grid(start, None, None),
            (start, DEFAULT_REFRESH)
        );
        assert_eq!(
            composition_grid(start, None, Some((blank, Duration::ZERO))),
            (start, DEFAULT_REFRESH)
        );
        // No monitor: the compositor's own grid.
        assert_eq!(
            composition_grid(start, None, Some((blank, period))),
            (blank, period)
        );
    }

    #[test]
    fn the_sound_device_drives_the_clock_and_the_silent_clock_takes_over_without_it() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        let silent = PreviewClock {
            started: start,
            pts: 1_000_000,
            lead: Duration::ZERO,
        };
        // No sound track: the clock is R22's, untouched, with no lead.
        let mut transport = Transport {
            clock: Some(silent),
            ..Transport::default()
        };
        transport.sync_clock(start + ms(5));
        assert_eq!(transport.clock, Some(silent));
        assert_eq!(transport.clock.unwrap().due(1_160_000), start + ms(16));

        // With sound, a play holds its first picture until the device's first reading,
        // leading by two refreshes until a present is measured. The kept range goes with
        // the play.
        let held = PreviewClock {
            started: start + HOLD,
            ..silent
        };
        let mut transport = Transport {
            clock: Some(held),
            waiting_for_sound: true,
            sound: Some(Sound::detached()),
            duration: 100_000_000,
            ..Transport::default()
        };
        let kept = Range {
            start: 0,
            end: 100_000_000,
        };
        let sound = transport.sound.as_ref().unwrap();
        sound.play(held, kept);
        assert_eq!(sound.kept_range(), Some(kept));
        transport.sync_clock(start + ms(40));
        let lead = 2 * DEFAULT_REFRESH;
        assert_eq!(transport.clock, Some(PreviewClock { lead, ..held }));
        assert_eq!(transport.media_time_now(start + ms(100)), 1_000_000);

        // The device's first sound was heard 30 ms after play: from then on its clock is
        // the master, taken as it is.
        let device = PreviewClock {
            started: start + ms(30),
            pts: 1_000_000,
            lead: Duration::ZERO,
        };
        transport.sound.as_ref().unwrap().publish_current(device);
        transport.sync_clock(start + ms(40));
        assert_eq!(
            transport.clock,
            Some(PreviewClock {
                started: start + ms(40),
                pts: 1_100_000,
                lead
            })
        );
        assert_eq!(transport.media_time_now(start + ms(130)), 2_000_000);
        // A coarse reading 2 ms off moves nothing.
        let followed = transport.clock;
        transport
            .sound
            .as_ref()
            .unwrap()
            .publish_current(PreviewClock {
                started: start + ms(50),
                pts: 1_220_000,
                lead: Duration::ZERO,
            });
        transport.sync_clock(start + ms(60));
        assert_eq!(transport.clock, followed);

        // The device fails and publishes no more: the last reading runs on as the silent
        // clock, so the picture neither jumps nor stops.
        transport.sync_clock(start + ms(1030));
        assert_eq!(transport.media_time_now(start + ms(1030)), 11_000_000);

        // A pause or seek starts a new generation: the old device reading is not taken
        // for the new play, which holds on its own.
        let sound = transport.sound.as_ref().unwrap();
        sound.pause(true);
        let resumed = PreviewClock {
            started: start + ms(2000) + HOLD,
            pts: 5_000_000,
            lead,
        };
        transport.clock = Some(resumed);
        sound.play(resumed, kept);
        transport.sync_clock(start + ms(2010));
        assert_eq!(transport.clock, Some(resumed));

        // A measured lead replaces the estimate.
        transport.lead = Some(ms(25));
        transport.sync_clock(start + ms(2010));
        assert_eq!(transport.clock.unwrap().lead, ms(25));
    }

    #[test]
    fn pause_saves_heard_time_during_a_held_picture_and_preserves_a_seek() {
        let now = Instant::now();
        let position = PreviewClock {
            started: now,
            pts: 7_500_000,
            lead: 2 * DEFAULT_REFRESH,
        };
        let mut transport = Transport {
            clock: Some(PreviewClock {
                pts: 8_000_000,
                ..position
            }),
            position: 0, // The static picture began at zero.
            sound: Some(Sound::detached()),
            duration: 10_000_000,
            trim: Trim::new(10_000_000, None),
            ..Default::default()
        };
        let sound = transport.sound.as_ref().unwrap();
        sound.play(position, transport.kept());
        sound.publish_current(position);
        assert_eq!(transport.pause_position(now), 7_500_000);
        transport.seeking = true;
        transport.pending_seek = Some(9_000_000);
        assert_eq!(transport.pause_position(now), 9_000_000);
    }

    #[test]
    fn each_device_reading_corrects_once_even_during_a_correction_hold() {
        let now = Instant::now();
        let clock = PreviewClock {
            started: now,
            pts: 1_000_000,
            lead: 2 * DEFAULT_REFRESH,
        };
        let mut transport = Transport {
            clock: Some(clock),
            sound: Some(Sound::detached()),
            ..Default::default()
        };
        let behind = PreviewClock {
            pts: 900_000,
            ..clock
        };
        transport.sound.as_ref().unwrap().publish_current(behind);
        transport.sync_clock(now);
        let corrected = transport.clock.unwrap();
        assert_eq!(corrected.started, now + Duration::from_micros(2500));
        transport.sync_clock(now + Duration::from_millis(1));
        assert_eq!(transport.clock, Some(corrected));
        let later = now + Duration::from_millis(1);
        transport
            .sound
            .as_ref()
            .unwrap()
            .publish_current(PreviewClock {
                started: later,
                pts: 905_000,
                ..behind
            });
        transport.sync_clock(later);
        let next = transport.clock.unwrap();
        assert_eq!(next.started, later + Duration::from_micros(2375));
        assert_eq!(next.pts, corrected.pts);
    }

    #[test]
    fn silent_presentation_uses_the_unshifted_vblank() {
        let now = Instant::now();
        let cadence = grid(now, DEFAULT_REFRESH);
        let due = now + Duration::from_millis(20);
        let mut transport = Transport {
            cadence: Some(cadence),
            ..Default::default()
        };
        assert_eq!(
            next_tick(now, cadence, due - transport.half_refresh()),
            now + 2 * DEFAULT_REFRESH
        );
        transport.sound = Some(Sound::detached());
        assert_eq!(
            next_tick(now, cadence, due - transport.half_refresh()),
            now + DEFAULT_REFRESH
        );
    }

    #[test]
    fn playing_scrubs_stay_inside_the_kept_range() {
        let mut transport = Transport {
            duration: 1_000_000,
            trim: Trim::new(
                1_000_000,
                Some(Range {
                    start: 200_000,
                    end: 700_000,
                }),
            ),
            play: true,
            ..Default::default()
        };
        assert_eq!(transport.seek_target(850_000), 699_999);
        assert_eq!(transport.seek_target(0), 200_000);
        transport.play = false;
        assert_eq!(transport.seek_target(850_000), 850_000);
    }

    #[test]
    fn a_live_in_point_ahead_of_the_sound_reprimes_without_a_picture_seek() {
        let now = Instant::now();
        let picture = PreviewClock {
            started: now,
            pts: 1_600_000,
            lead: 2 * DEFAULT_REFRESH,
        };
        let heard = PreviewClock {
            pts: 1_350_000,
            lead: Duration::ZERO,
            ..picture
        };
        let mut transport = Transport {
            play: true,
            position: picture.pts,
            clock: Some(picture),
            sound: Some(Sound::detached()),
            last_device: Some(heard),
            trim: Trim::new(4_000_000, None),
            duration: 4_000_000,
            ..Default::default()
        };
        let sound = transport.sound.as_ref().unwrap();
        sound.play(picture, transport.kept());
        sound.publish_current(heard);
        assert!(transport.trim.set_in(picture.pts));
        let kept = transport.kept();
        assert!(heard.pts < kept.start);
        assert!(matches!(
            transport.edit_playback(now),
            EditPlayback::Schedule
        ));
        let sound = transport.sound.as_ref().unwrap();
        assert_eq!(
            sound.play_command(),
            Some((
                PreviewClock {
                    pts: heard.pts,
                    ..picture
                },
                kept
            ))
        );
        assert!(sound.is_current(2));
        assert!(transport.play && !transport.seeking);
        assert_eq!(transport.clock, Some(picture));
        assert_eq!(transport.last_device, None);
    }

    #[test]
    fn a_live_cut_far_ahead_of_or_around_the_sound_seeks_to_what_is_kept() {
        let now = Instant::now();
        let heard = PreviewClock {
            started: now,
            pts: 5_000_000,
            lead: Duration::ZERO,
        };
        let playing = |trim: Trim| {
            let transport = Transport {
                play: true,
                position: heard.pts,
                clock: Some(heard),
                sound: Some(Sound::detached()),
                last_device: Some(heard),
                trim,
                duration: 100_000_000,
                ..Default::default()
            };
            let sound = transport.sound.as_ref().unwrap();
            sound.play(heard, transport.kept());
            sound.publish_current(heard);
            transport
        };
        // The start up to 60 s is cut while 0.5 s is playing.
        let mut transport = playing(Trim::new(100_000_000, None));
        assert!(transport.trim.cut(Range {
            start: 0,
            end: 60_000_000
        }));
        assert!(matches!(
            transport.edit_playback(now),
            EditPlayback::Seek(60_000_000)
        ));
        // The piece that is playing is cut.
        let mut transport = playing(Trim::new(100_000_000, None));
        assert!(transport.trim.cut(Range {
            start: 1_000_000,
            end: 20_000_000
        }));
        assert!(matches!(
            transport.edit_playback(now),
            EditPlayback::Seek(20_000_000)
        ));
    }

    #[test]
    fn a_live_out_point_at_heard_time_stops_without_starting_another_run() {
        let now = Instant::now();
        let heard = PreviewClock {
            started: now,
            pts: 2_000_000,
            lead: Duration::ZERO,
        };
        let mut transport = Transport {
            play: true,
            position: 1_900_000,
            clock: Some(heard),
            sound: Some(Sound::detached()),
            trim: Trim::new(4_000_000, None),
            duration: 4_000_000,
            ..Default::default()
        };
        let sound = transport.sound.as_ref().unwrap();
        sound.play(heard, transport.kept());
        sound.publish_current(heard);
        assert!(transport.trim.set_out(heard.pts));
        assert!(matches!(transport.edit_playback(now), EditPlayback::Stop));
        assert!(!transport.play);
        assert_eq!(transport.position, heard.pts);
        assert!(transport.sound.as_ref().unwrap().is_current(1));
    }

    #[test]
    fn an_edit_outside_a_silent_playback_position_seeks_to_the_in_point() {
        let now = Instant::now();
        let mut transport = Transport {
            play: true,
            position: 1_000_000,
            trim: Trim::new(
                4_000_000,
                Some(Range {
                    start: 2_000_000,
                    end: 3_000_000,
                }),
            ),
            ..Default::default()
        };
        assert!(matches!(
            transport.edit_playback(now),
            EditPlayback::Seek(2_000_000)
        ));
        transport.position = 2_500_000;
        assert!(matches!(
            transport.edit_playback(now),
            EditPlayback::Schedule
        ));
    }

    #[test]
    fn sound_status_is_visible_and_an_old_generation_cannot_clear_it() {
        let mut transport = Transport {
            sound: Some(Sound::detached()),
            ..Default::default()
        };
        let sound = transport.sound.as_ref().unwrap();
        let clock = PreviewClock {
            started: Instant::now(),
            pts: 0,
            lead: Duration::ZERO,
        };
        sound.play(clock, transport.kept());
        assert!(transport.sound_status(Some(1), Err("Endpoint disconnected".into())));
        assert!(
            transport
                .sound_error
                .as_ref()
                .unwrap()
                .contains("Endpoint disconnected")
        );
        transport.sound.as_ref().unwrap().pause(false);
        assert!(!transport.sound_status(Some(1), Ok(())));
        assert!(transport.sound_error.is_some());
        transport
            .sound
            .as_ref()
            .unwrap()
            .play(clock, transport.kept());
        assert!(transport.sound_status(Some(3), Ok(())));
        assert!(transport.sound_error.is_none());
    }

    #[test]
    fn the_lead_is_measured_from_the_refresh_to_the_blank_after_the_compositor_takes_it() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        let cadence = grid(start, ms(16));
        // Drawn at 1 ms, presented by 5 ms: taken at the 16 ms blank, seen at 32 ms.
        assert_eq!(
            measure_lead(None, cadence, start + ms(1), start + ms(5)),
            ms(31)
        );
        // Later readings move it a quarter of the way.
        assert_eq!(
            measure_lead(Some(ms(31)), cadence, start + ms(17), start + ms(21)),
            ms(31)
        );
        assert_eq!(
            measure_lead(Some(ms(31)), cadence, start + ms(1), start + ms(17)),
            ms(35)
        );
        // A stalled present is capped.
        assert_eq!(
            measure_lead(None, cadence, start, start + ms(500)),
            MAX_LEAD
        );
    }

    /// Click onsets (recording time) in what one run of the sound worker wrote: the first
    /// loud frame after at least 10 ms of quiet.
    fn click_onsets(written: &[sound::Written], run: u64, rate: u32) -> Vec<i64> {
        let mut onsets = Vec::new();
        let mut quiet = u64::MAX / 2;
        for chunk in written.iter().filter(|w| w.run == run) {
            for (i, frame) in chunk.samples.as_chunks::<2>().0.iter().enumerate() {
                if frame[0].abs() > 0.3 {
                    if quiet >= u64::from(rate) / 100 {
                        let at = chunk.first + i as u64;
                        onsets.push(chunk.start + mdcap_mux::movie::to_100ns(at, rate));
                    }
                    quiet = 0;
                } else {
                    quiet += 1;
                }
            }
        }
        onsets
    }

    #[test]
    #[ignore = "opens the real editor and captures default-endpoint audio; needs a desktop and ffmpeg"]
    fn flash_and_click_play_in_step_and_a_seek_leaves_no_stale_sound() {
        let mut cargo = std::process::Command::new(env!("CARGO"));
        cargo.args(["test", "--locked"]);
        if !cfg!(debug_assertions) {
            cargo.arg("--release");
        }
        let status = cargo
            .args(["--test", "preview_sound_live", "--", "--run-live-r24"])
            .status()
            .unwrap();
        assert!(status.success(), "live preview test exited with {status}");
    }

    #[derive(Default)]
    struct LiveRun {
        flashes: Vec<(i64, Instant)>,
        clocks: Vec<PreviewClock>,
    }

    #[derive(Default)]
    struct LiveResult {
        runs: [LiveRun; 2],
        written: Vec<sound::Written>,
        completed: bool,
    }

    struct LiveEditor {
        shell: Shell,
        run: usize,
        result: Arc<std::sync::Mutex<LiveResult>>,
    }

    impl LiveEditor {
        fn reading(&self) {
            if let Some(device) = self.shell.transport.sound.as_ref().and_then(Sound::clock) {
                let mut result = self.result.lock().unwrap();
                let clocks = &mut result.runs[self.run].clocks;
                if clocks.last() != Some(&device) {
                    clocks.push(device);
                }
            }
        }
    }

    impl App for LiveEditor {
        type Message = Msg;

        fn start(&mut self, cx: &mut Cx<'_, Msg>) {
            self.shell.start(cx);
            cx.timer_at("test deadline", cx.now() + Duration::from_secs(12));
        }

        fn event(&mut self, cx: &mut Cx<'_, Msg>, event: Event) {
            self.shell.event(cx, event);
        }

        fn message(&mut self, cx: &mut Cx<'_, Msg>, message: Msg) {
            self.shell.message(cx, message);
            self.reading();
        }

        fn draw(&mut self, cx: &mut Cx<'_, Msg>, painter: &mut Painter, damage: Rect) {
            self.shell.draw(cx, painter, damage);
        }

        fn presented(&mut self, cx: &mut Cx<'_, Msg>, report: &Presented) {
            self.shell.presented(cx, report);
            if !report.ok || !report.on_screen {
                return;
            }
            let transport = &mut self.shell.transport;
            let Some(frame) = &transport.displayed else {
                return;
            };
            if !transport.play {
                transport.toggle(cx);
                return;
            }
            let Some(cadence) = transport.cadence else {
                return;
            };
            let (w, h) = (frame.picture.width, frame.picture.height);
            let white =
                frame.picture.pixels.as_chunks::<4>().0[(h / 2 * w + w / 2) as usize][1] > 200;
            if white && !report.repeat {
                let shown = cadence.vblank(report.at) + cadence.period;
                let mut result = self.result.lock().unwrap();
                let flashes = &mut result.runs[self.run].flashes;
                if flashes.last().is_none_or(|&(pts, _)| pts != frame.pts) {
                    flashes.push((frame.pts, shown));
                    if flashes.len() == 2 {
                        cx.timer_at("test advance", shown + Duration::from_millis(70));
                    }
                }
            }
            self.reading();
        }

        fn timer_fired(&mut self, cx: &mut Cx<'_, Msg>, name: &str) {
            match name {
                "test advance" if self.run == 0 => {
                    assert!(self.shell.transport.play);
                    self.run = 1;
                    self.shell.transport.seek_latest(cx, 22_000_000);
                }
                "test advance" | "test deadline" => {
                    let mut result = self.result.lock().unwrap();
                    if let Some(sound) = &self.shell.transport.sound {
                        result.written = sound.written();
                    }
                    result.completed = name == "test advance";
                    self.shell.close(cx);
                }
                _ => {
                    self.shell.timer_fired(cx, name);
                    self.reading();
                }
            }
        }
    }

    /// A device publication is a running correlation. Unlike a preview hold, it can
    /// be evaluated in both directions around its timestamp.
    fn device_time_at(device: PreviewClock, pts: i64) -> Instant {
        let delta = pts - device.pts;
        let span = Duration::from_nanos(delta.unsigned_abs() * 100);
        if delta < 0 {
            device.started - span
        } else {
            device.started + span
        }
    }

    fn elapsed_ms(shown: Instant, heard: Instant) -> f64 {
        if shown >= heard {
            shown.duration_since(heard).as_secs_f64() * 1000.0
        } else {
            -heard.duration_since(shown).as_secs_f64() * 1000.0
        }
    }

    fn check_loopback_offsets(offsets: &[f64]) -> Result<(), String> {
        if offsets.iter().any(|offset| !(0.0..=25.0).contains(offset)) {
            return Err(format!(
                "loopback minus render click times {offsets:.2?} ms outside 0–25 ms"
            ));
        }
        let min = offsets.iter().copied().fold(f64::INFINITY, f64::min);
        let max = offsets.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        if max - min > 3.0 {
            return Err(format!(
                "endpoint loopback timing spread {:.2} ms",
                max - min
            ));
        }
        Ok(())
    }

    #[test]
    fn loopback_check_rejects_absolute_offsets_and_spread_across_the_seek() {
        assert!(check_loopback_offsets(&[16.31, 16.31, 16.98, 16.98]).is_ok());
        assert!(check_loopback_offsets(&[0.0, 3.0]).is_ok());
        assert!(check_loopback_offsets(&[22.0, 25.0]).is_ok());
        assert!(check_loopback_offsets(&[-0.01, 0.0]).is_err());
        assert!(check_loopback_offsets(&[25.01, 25.01]).is_err());
        assert!(check_loopback_offsets(&[50.0; 4]).is_err());
        assert!(check_loopback_offsets(&[16.0, 14.0, 18.0, 16.0]).is_err());
    }

    /// Locate the fixture's two-tone bursts in the system mix. An amplitude threshold
    /// alone also counts notifications and any other audio the desktop plays.
    fn loopback_clicks(entries: Vec<mdcap_audio::Entry>, rate: u32) -> Vec<Instant> {
        let clock = mdcap_capture::Clock::new().unwrap();
        let before = Instant::now();
        let qpc = clock.hundred_ns(0, clock.now());
        let anchor = before + before.elapsed() / 2;
        let mut mix = Vec::new();
        for entry in entries {
            if let mdcap_audio::Entry::Packet(packet) = entry {
                for (i, &[left, right]) in packet.samples.as_chunks::<2>().0.iter().enumerate() {
                    let time = packet
                        .qpc
                        .map(|start| start + i as u64 * 10_000_000 / u64::from(rate));
                    mix.push(((left + right) / 2.0, time));
                }
            }
        }
        let width = (rate / 500) as usize;
        let template: Vec<_> = (0..width)
            .map(|i| {
                let phase = std::f32::consts::TAU * i as f32 / rate as f32;
                let (s1, c1) = (phase * 4700.).sin_cos();
                let (s2, c2) = (phase * 6100.).sin_cos();
                [s1, c1, s2, c2]
            })
            .collect();
        let threshold = (width as f32 * 0.10).powi(2);
        let mut clicks = Vec::new();
        let mut next = 0;
        for (first, window) in mix.windows(width).enumerate().step_by((width / 6).max(1)) {
            if first < next {
                continue;
            }
            let mut sums = [0.; 4];
            for (&(sample, _), coefficients) in window.iter().zip(&template) {
                for (sum, coefficient) in sums.iter_mut().zip(coefficients) {
                    *sum += sample * coefficient;
                }
            }
            let [s1, c1, s2, c2] = sums;
            if s1 * s1 + c1 * c1 > threshold && s2 * s2 + c2 * c2 > threshold {
                let ticks = window[width / 2]
                    .1
                    .expect("the loopback click needs a timestamp");
                let span = Duration::from_nanos(ticks.abs_diff(qpc) * 100);
                clicks.push(if ticks < qpc {
                    anchor - span
                } else {
                    anchor + span
                });
                next = first + (rate / 100) as usize;
            }
        }
        clicks
    }

    #[test]
    fn a_device_clock_can_date_a_click_before_its_reading() {
        let now = Instant::now();
        let device = PreviewClock {
            started: now,
            pts: 1_000_000,
            lead: Duration::ZERO,
        };
        assert_eq!(
            device_time_at(device, 850_000),
            now - Duration::from_millis(15)
        );
    }

    #[allow(dead_code)] // Main-thread entry for the harnessless test binary.
    pub(crate) fn run_flash_click() {
        use mdcap_audio::{Loopback, Source};
        let fixture = Fixture::new();
        let path = fixture.0.join("flash-click.mp4");
        // One white frame and one 6 ms two-tone click at 0.5 s into every second. Without an edit
        // list ffmpeg moves both streams by the encoder's 1024-sample priming.
        media_output(
            media_tool("ffmpeg.exe")
                .args([
                    "-v", "error", "-y",
                    "-f", "lavfi", "-i",
                    r"color=c=black:s=160x90:r=60:d=4,drawbox=x=0:y=0:w=iw:h=ih:color=white:t=fill:enable='between(mod(t\,1)\,0.5\,0.51)'",
                    "-f", "lavfi", "-i",
                    r"aevalsrc='if(between(mod(t\,1)\,0.5\,0.506)\,0.44*(sin(2*PI*4700*t)+sin(2*PI*6100*t))\,0)':s=48000:d=4",
                    "-c:v", "libx264", "-g", "30", "-bf", "0", "-pix_fmt", "yuv420p",
                    "-c:a", "aac", "-b:a", "128k", "-use_editlist", "0",
                ])
                .arg(&path),
        );
        let id = CaptureId::new(1, 0);
        fixture.add(id, &fs::read(&path).unwrap());
        let result = Arc::new(std::sync::Mutex::new(LiveResult::default()));
        let app = LiveEditor {
            shell: Shell::new(id, Ok(fixture.0.clone()), LIGHT),
            run: 0,
            result: Arc::clone(&result),
        };
        let output = Loopback::start(Source::System).unwrap().unwrap();
        let ring = output.ring();
        let rate = output.sample_rate();
        host::run(
            Config::new("mdcap preview sync test")
                .size(640., 480.)
                .dark(false),
            app,
        )
        .unwrap();
        finish_sound_shutdown();
        let counters = output.stop().unwrap();
        assert_eq!(counters.dropped_frames, 0);
        let result = result.lock().unwrap();
        let mut render_offsets = Vec::new();
        let ms = |d: i64| d as f64 / 10_000.0;
        for (i, run) in result.runs.iter().enumerate() {
            let n = i as u64 + 1;
            let clicks = click_onsets(&result.written, n, 48_000);
            eprintln!(
                "run {n}: {} submitted clicks, {} presented flashes, {} clock readings",
                clicks.len(),
                run.flashes.len(),
                run.clocks.len()
            );
            assert_eq!(
                run.flashes.len(),
                2,
                "two flashed pictures reached the window"
            );
            assert_eq!(
                clicks.len(),
                run.flashes.len(),
                "one submitted click per flash"
            );
            for (&click, &(flash, shown)) in clicks.iter().zip(&run.flashes) {
                assert!(
                    (click - flash).abs() <= 10_000,
                    "content offset {} ms",
                    ms(click - flash)
                );
                let device = *run
                    .clocks
                    .iter()
                    .min_by_key(|c| c.pts.abs_diff(click))
                    .expect("the device clock never took over");
                render_offsets.push(elapsed_ms(shown, device_time_at(device, click)));
            }
        }
        assert!(result.completed, "the editor hit the test deadline");
        let second = result.written.iter().find(|write| write.run == 2).unwrap();
        assert_eq!(
            second.queued_before,
            Some(0),
            "stale PCM was queued after the seek"
        );
        assert_eq!(second.start, 22_000_000);
        assert!(
            result
                .written
                .iter()
                .skip_while(|write| write.run != 2)
                .all(|write| write.run == 2 && write.start == second.start)
        );

        // Check the output independently of the submitted-PCM instrumentation.
        let actual_clicks = loopback_clicks(ring.take(), rate);
        assert_eq!(
            actual_clicks.len(),
            4,
            "the endpoint should play exactly four clicks across the seek"
        );
        let loopback_offsets: Vec<_> = result
            .runs
            .iter()
            .flat_map(|run| &run.flashes)
            .zip(actual_clicks)
            .map(|(&(_, shown), heard)| elapsed_ms(shown, heard))
            .collect();
        // The endpoint tap supplies an independent timestamp. Check both its absolute
        // offset from the render clock and the spread across playback and the seek.
        let tap_offsets: Vec<_> = render_offsets
            .iter()
            .zip(&loopback_offsets)
            .map(|(render, tap)| render - tap)
            .collect();
        let worst_render = render_offsets.iter().map(|o| o.abs()).fold(0f64, f64::max);
        eprintln!(
            "A/V offsets (ms): render clock {render_offsets:.2?}, endpoint loopback {loopback_offsets:.2?}; \
             loopback minus render click times {tap_offsets:.2?}"
        );
        eprintln!("Seek check: zero queued PCM on restart and no extra click in endpoint loopback");
        assert!(
            worst_render <= 20.0,
            "render-clock A/V offset {worst_render:.2} ms"
        );
        check_loopback_offsets(&tap_offsets).unwrap_or_else(|error| panic!("{error}"));
    }

    #[test]
    fn a_drag_keeps_only_its_latest_target_until_the_seek_has_answered() {
        let mut transport = Transport {
            seeking: true,
            ..Transport::default()
        };
        transport.pending_seek = Some(1_000_000);
        // Pointer moves during the drag keep the last one only.
        transport.pending_seek = Some(2_000_000);
        // The in-flight seek is answered: its picture is shown and the target goes out.
        assert_eq!(transport.answered(), Some(2_000_000));
        assert!(!transport.seeking);
        assert_eq!(transport.answered(), None);
        // Released with nothing held back: the clock simply resumes.
        transport.seeking = true;
        assert_eq!(transport.answered(), None);
        assert!(!transport.seeking);
    }

    #[test]
    #[ignore = "release timing uses the Windows decoder and ffmpeg"]
    fn measure_3440x1440_preview_playback() {
        use mdcap_media::decoder::PicturePath;
        let fixture = Fixture::new();
        let path = fixture.0.join("wide-60.mp4");
        media_output(
            media_tool("ffmpeg.exe")
                .args([
                    "-v",
                    "error",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=3440x1440:rate=60:duration=6",
                    "-c:v",
                    "libx264",
                    "-preset",
                    "ultrafast",
                    "-crf",
                    "24",
                    "-g",
                    "60",
                    "-bf",
                    "0",
                    "-pix_fmt",
                    "yuv420p",
                    "-colorspace",
                    "bt709",
                    "-color_range",
                    "tv",
                    "-chroma_sample_location",
                    "left",
                    "-movflags",
                    "+faststart",
                ])
                .arg(&path),
        );
        let (movie, _) = read_movie(&mut File::open(&path).unwrap()).unwrap();
        let video = movie.video().unwrap();
        assert_eq!(video.samples.len(), 360);
        let duration = video.presentation_end_100ns();
        let (send, recv) = std::sync::mpsc::channel();
        let worker = Worker::start(path, Arc::new(movie), move |reply| {
            let _ = send.send(reply);
        })
        .unwrap();
        let bounds = (1920, 1080);
        worker.request(Action::Seek(0), bounds);
        let first = recv
            .recv_timeout(Duration::from_secs(15))
            .unwrap()
            .result
            .unwrap()
            .unwrap();
        let image_size = (first.picture.width, first.picture.height);
        let backend = first.backend;
        let mut video_processor = usize::from(first.path == PicturePath::VideoProcessor);
        let mut bitmap = mdshared_text::bitmap::Bitmap::new(bounds.0, bounds.1);
        let mut gfx = mdshared_ui::gfx::Gfx::new();
        let viewport = Rect::new(0., 0., bounds.0 as f32, bounds.1 as f32);
        let mut draw = |frame: &Frame| {
            let start = Instant::now();
            let mut painter = Painter::new(&mut bitmap, &mut gfx, 1.0);
            paint_picture(&mut painter, &DARK, viewport, &frame.picture);
            std::hint::black_box(&bitmap.pixels);
            start.elapsed()
        };
        let mut convert = vec![first.conversion];
        let mut paint = vec![draw(&first)];
        let mut combined = vec![convert[0] + paint[0]];
        let mut lag = vec![0];
        let mut skipped = 0;
        let mut displayed = first.pts;
        let mut queue: VecDeque<Frame> = VecDeque::new();
        let (mut ended, mut outstanding) = (false, 0usize);
        // The editor runs the worker ahead on credits (see `Transport::refill`); the
        // measurement replays that, not one request per frame.
        outstanding += worker.prefetch(QUEUE_DEPTH);
        let clock = PreviewClock {
            started: Instant::now(),
            pts: first.pts,
            lead: Duration::ZERO,
        };
        worker.set_clock(Some((clock, DEFAULT_REFRESH)));
        let mut tick = clock.started + DEFAULT_REFRESH;
        let elapsed = loop {
            let now = Instant::now();
            if now >= tick {
                let wanted = clock.media_time_now(now);
                if let Some(frame) = latest_due(&mut queue, wanted, |f| f.pts) {
                    displayed = frame.pts;
                    lag.push(wanted - displayed);
                    let paint_time = draw(&frame);
                    paint.push(paint_time);
                    combined.push(frame.conversion + paint_time);
                    video_processor += usize::from(frame.path == PicturePath::VideoProcessor);
                }
                if wanted >= duration {
                    break now.duration_since(clock.started);
                }
                tick += DEFAULT_REFRESH;
            }
            if !ended {
                outstanding +=
                    worker.prefetch(QUEUE_DEPTH.saturating_sub(queue.len() + outstanding));
            }
            match recv.recv_timeout(tick.saturating_duration_since(Instant::now())) {
                Ok(reply) => {
                    outstanding = outstanding.saturating_sub(1);
                    match reply.result.unwrap() {
                        Some(frame) => {
                            convert.push(frame.conversion);
                            skipped += frame.skipped;
                            queue.push_back(frame);
                        }
                        None => ended = true,
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(error) => panic!("{error}"),
            }
        };
        worker.set_clock(None);
        let frames = paint.len();
        let stats = |mut measures: Vec<Duration>| {
            measures.sort_unstable();
            let ms = |d: Duration| d.as_secs_f64() * 1000.;
            (
                ms(measures[measures.len() / 2]),
                ms(measures[measures.len() * 95 / 100]),
            )
        };
        lag.sort_unstable();
        let p95_lag_ms = lag[lag.len() * 95 / 100] as f64 / 10_000.;
        eprintln!(
            "{backend:?} 3440×1440 → {image_size:?}, {video_processor}/{frames} via the video processor, median/p95 ms readback+convert {:?}, toolkit paint {:?}, combined {:?}",
            stats(convert),
            stats(paint),
            stats(combined)
        );
        eprintln!(
            "{} pictures displayed, {skipped} skipped before readback, 6.000 s media in {:.3} s wall, p95 picture lag {p95_lag_ms:.1} ms, last PTS {:.3} s",
            frames,
            elapsed.as_secs_f64(),
            displayed as f64 / TICKS_PER_SECOND
        );
        assert!(elapsed.as_secs_f64() < 6.2);
        assert!(p95_lag_ms < 100.);
        assert!(duration - displayed < 1_000_000);
        assert!(frames > 240);

        // Measure native-size conversion and paint independently of the playback
        // clock. The sustained playback result above uses the editor viewport.
        let native = (3440, 1440);
        let mut bitmap = mdshared_text::bitmap::Bitmap::new(native.0, native.1);
        let viewport = Rect::new(0., 0., native.0 as f32, native.1 as f32);
        let mut native_combined = Vec::new();
        let mut native_convert = Vec::new();
        let mut native_paint = Vec::new();
        let mut native_path = None;
        for i in 0..30 {
            let action = if i == 0 {
                Action::Seek(0)
            } else {
                Action::Next
            };
            worker.request(action, native);
            // Playback credits may still be answering; only the current run counts.
            let reply = loop {
                let reply = recv.recv_timeout(Duration::from_secs(15)).unwrap();
                if worker.is_current(&reply) {
                    break reply;
                }
            };
            let frame = reply.result.unwrap().unwrap();
            assert_eq!((frame.picture.width, frame.picture.height), native);
            native_path = Some(frame.path);
            let start = Instant::now();
            let mut painter = Painter::new(&mut bitmap, &mut gfx, 1.0);
            paint_picture(&mut painter, &DARK, viewport, &frame.picture);
            std::hint::black_box(&bitmap.pixels);
            if i > 0 {
                native_convert.push(frame.conversion);
                native_paint.push(start.elapsed());
                native_combined.push(frame.conversion + start.elapsed());
            }
        }
        eprintln!(
            "3440×1440 native output via {:?}, median/p95 ms convert {:?}, toolkit paint {:?}, combined {:?}",
            native_path,
            stats(native_convert),
            stats(native_paint),
            stats(native_combined)
        );
    }

    #[test]
    fn opens_two_ids_and_fragmented_clip() {
        let f = Fixture::new();
        let a = CaptureId::new(1, 0);
        let b = CaptureId::new(2, 0);
        f.add(
            a,
            include_bytes!("../../mdcap-mux/tests/fixtures/no-pause-56930bc.progressive.mp4"),
        );
        f.add(
            b,
            include_bytes!("../../mdcap-mux/tests/fixtures/no-pause-56930bc.fragmented.mp4"),
        );
        for id in [a, b, a] {
            assert!(matches!(
                load(&f.0, id, Arc::new(AtomicBool::new(false))),
                State::Ready(_)
            ));
        }
    }
    #[test]
    fn a_selection_uses_its_resolved_recording_entry_without_replaying_the_journal() {
        let fixture = Fixture::new();
        let id = CaptureId::new(12, 0);
        fixture.add(
            id,
            include_bytes!("../../mdcap-mux/tests/fixtures/no-pause-56930bc.progressive.mp4"),
        );
        let entry = mdcap_library::history(&fixture.0)
            .unwrap()
            .entries
            .remove(0);
        std::fs::remove_file(fixture.0.join("journal.txt")).unwrap();
        assert!(matches!(
            load_entry(
                &fixture.0,
                id,
                Some(entry),
                Arc::new(AtomicBool::new(false))
            )
            .state,
            State::Ready(_)
        ));
        assert!(matches!(
            load(&fixture.0, id, Arc::new(AtomicBool::new(false))),
            State::Error(_)
        ));
    }

    fn ready(f: &Fixture, id: CaptureId) -> Clip {
        match load(&f.0, id, Arc::new(AtomicBool::new(false))) {
            State::Ready(clip) => clip,
            _ => panic!("the recording did not open"),
        }
    }

    #[test]
    fn resize_after_out_stop_keeps_the_last_visible_picture() {
        let transport = Transport {
            duration: 100,
            position: 50,
            displayed: Some(Frame::test_picture(45)),
            trim: Trim::new(100, Some(Range { start: 20, end: 50 })),
            ..Transport::default()
        };
        assert_eq!(transport.resize_target(Instant::now()), 45);
        assert_eq!(transport.position, 50);
    }

    #[test]
    fn resizing_and_resubmitting_video_keep_the_running_sound_generation() {
        use std::sync::mpsc;
        let now = Instant::now();
        let (send, replies) = mpsc::channel();
        let worker = Worker::start(
            PathBuf::new(),
            Arc::new(Movie { tracks: vec![] }),
            move |reply| {
                let _ = send.send(reply);
            },
        )
        .unwrap();
        let clock = PreviewClock {
            started: now,
            pts: 200_000,
            lead: Duration::from_millis(10),
        };
        let mut transport = Transport {
            clock: Some(clock),
            sound: Some(Sound::detached()),
            worker: Some(worker),
            play: true,
            duration: 1_000_000,
            trim: Trim::new(1_000_000, None),
            bounds: (160, 90),
            queue: VecDeque::from([Frame::test_picture(220_000)]),
            outstanding: 1,
            ..Transport::default()
        };
        let kept = transport.kept();
        let sound = transport.sound.as_ref().unwrap();
        sound.play(clock, kept);
        sound.publish_current(clock);
        let late = now + Duration::from_millis(1);
        assert!(transport.resize((320, 180), late));
        let first = replies.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(first.action, Action::Seek(310_000)));
        assert_eq!(transport.seek_bounds, (320, 180));
        // A geometry change while that request was in flight requires a new
        // video request, even when the old one replies with an error.
        assert!(first.result.is_err());
        assert!(transport.resize((640, 360), late));
        transport.resubmit_video_seek(late);
        let second = replies.recv_timeout(Duration::from_secs(5)).unwrap();
        let worker = transport.worker.as_ref().unwrap();
        assert!(!worker.is_current(&first));
        assert!(worker.is_current(&second));
        assert_eq!(transport.seek_bounds, (640, 360));
        assert!(transport.seeking && transport.rebuilding_video && transport.play);
        assert_eq!(transport.clock, Some(clock));
        let sound = transport.sound.as_ref().unwrap();
        assert!(sound.is_current(1), "resize stopped or restarted the sound");
        assert_eq!(sound.play_command(), Some((clock, kept)));
        assert_eq!(sound.clock(), Some(clock));
        assert!(transport.queue.is_empty());
        assert_eq!(transport.outstanding, 0);
    }

    #[test]
    fn backward_step_jumps_over_the_skipped_gop() {
        let fixture = Fixture::new();
        let id = CaptureId::new(908, 0);
        fixture.add(
            id,
            include_bytes!("../../mdcap-mux/tests/fixtures/no-pause-56930bc.progressive.mp4"),
        );
        let clip = ready(&fixture, id);
        let frames = &clip.frames;
        let first = frames.first().unwrap();
        let start = frames.next(first).unwrap();
        let recovered = frames.next(start).unwrap();
        assert_eq!(
            previous_playable_frame(frames, recovered, None),
            Some(start)
        );
        assert_eq!(
            previous_playable_frame(frames, recovered, Some((start, recovered))),
            Some(first)
        );
    }

    #[test]
    fn editor_shutdown_tracks_a_worker_until_its_thread_finishes() {
        std::thread::spawn(|| {
            let (release, wait) = std::sync::mpsc::channel();
            assert!(!editor_workers_running());
            track_worker(std::thread::spawn(move || wait.recv().unwrap()));
            assert!(editor_workers_running());
            release.send(()).unwrap();
            let until = Instant::now() + Duration::from_secs(5);
            while editor_workers_running() {
                assert!(Instant::now() < until);
                std::thread::yield_now();
            }
        })
        .join()
        .unwrap();
    }

    #[test]
    fn slow_open_stays_eligible_to_receive_the_loaded_clip() {
        let mut state = State::Loading { slow: false };
        assert!(state.note_slow_open());
        assert!(matches!(state, State::Loading { slow: true }));
        assert!(!State::Unfinished.note_slow_open());
    }

    #[test]
    fn active_seeks_and_replies_stay_inside_the_kept_range() {
        let mut transport = Transport {
            duration: 100,
            trim: Trim::new(100, Some(Range { start: 20, end: 50 })),
            play: true,
            ..Transport::default()
        };
        assert_eq!(transport.seek_target(5), 20);
        assert_eq!(transport.seek_target(80), 49);
        assert!(!transport.accepts_picture(19));
        assert!(transport.accepts_picture(20));
        assert!(!transport.accepts_picture(50));
        transport.play = false;
        assert_eq!(transport.seek_target(80), 80);
        assert!(transport.accepts_picture(50));
    }

    #[test]
    fn a_handle_grab_preserves_the_pointer_offset() {
        let grab = HandleGrab {
            handle: Handle::End,
            pointer: 508.,
            edge: 5_000,
        };
        assert_eq!(grab.target(508., 1_000., 10_000), 5_000);
        assert_eq!(grab.target(500., 1_000., 10_000), 4_920);
    }

    #[test]
    fn close_requires_acknowledgement_for_the_latest_trim() {
        let mut save = SaveProgress {
            edit: 2,
            status: SaveStatus::Saving,
        };
        let closing = CloseProgress {
            requested: true,
            ..CloseProgress::default()
        };
        assert!(!save.acknowledge(1, &Ok(())));
        assert!(save.status == SaveStatus::Saving);
        assert!(save.acknowledge(2, &Err(io::Error::other("disk error"))));
        assert!(save.status == SaveStatus::Failed);
        assert!(!save.acknowledge(2, &Ok(())));
        save.edit = 3;
        save.status = SaveStatus::Saving;
        assert!(closing.on_save_deadline(&save).is_some());
        assert!(save.acknowledge(3, &Ok(())));
        assert!(save.status == SaveStatus::Saved);
        assert!(closing.can_close(&save, false));
    }

    #[test]
    fn a_trimmed_recording_reopens_with_the_same_range_and_the_source_is_untouched() {
        let f = Fixture::new();
        let id = CaptureId::new(7, 0);
        let source: &[u8] =
            include_bytes!("../../mdcap-mux/tests/fixtures/no-pause-56930bc.progressive.mp4");
        f.add(id, source);
        let clip = ready(&f, id);
        assert_eq!(clip.cuts.cuts, Cuts::None);
        let dir = clip.path.parent().unwrap().to_path_buf();
        let frames = Frames::new(clip.movie.video().unwrap(), clip.duration);
        // Trim by key: in at the second picture, out after the third.
        let mut trim = Trim::new(clip.duration, None);
        let first = frames.next(frames.nearest(0).unwrap()).unwrap();
        let last = frames.next(first).unwrap();
        assert!(trim.mark(Handle::Start, first, &frames));
        assert!(trim.mark(Handle::End, last, &frames));
        let wanted = trim.range();
        let (send, replies) = std::sync::mpsc::channel();
        let saver = Saver::start(dir.clone(), clip.cuts.clone(), move |edit, result| {
            send.send((edit, result)).unwrap();
        })
        .unwrap();
        let save = |edit, range| {
            saver.save(edit, range).unwrap();
            let (answered, result) = replies.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(answered, edit);
            result.unwrap();
        };
        save(1, trim.saved());
        // Undo and redo the same edit: the file follows each.
        assert!(trim.undo());
        save(2, trim.saved());
        assert_eq!(ready(&f, id).cuts.cuts, Cuts::Kept(vec![trim.range()]));
        assert!(trim.redo());
        save(3, trim.saved());
        drop(saver);
        // Close and reopen.
        drop(clip);
        let reopened = ready(&f, id);
        let Cuts::Kept(saved) = reopened.cuts.cuts.clone() else {
            panic!("no trim was read back: {:?}", reopened.cuts);
        };
        assert_eq!(saved, vec![wanted]);
        let saved = saved[0];
        assert_eq!(Trim::new(reopened.duration, Some(saved)).range(), wanted);
        assert_eq!(
            fs::read(&reopened.path).unwrap(),
            source,
            "the source file is never modified"
        );
        // Playback of the kept range: it starts at the in point, from outside it, and
        // does not begin at the end of one.
        let kept = Trim::new(reopened.duration, Some(saved)).range();
        assert!(kept.contains(kept.start) && !kept.contains(kept.end));
        // A corrupt file opens as the whole clip, with the reason.
        fs::write(dir.join(trim::FILE_NAME), "not a trim").unwrap();
        assert!(matches!(ready(&f, id).cuts.cuts, Cuts::Corrupt(_)));
    }

    #[test]
    fn stepping_the_real_recording_visits_every_picture_by_presentation_time() {
        let f = Fixture::new();
        let id = CaptureId::new(8, 0);
        f.add(
            id,
            include_bytes!("../../mdcap-mux/tests/fixtures/no-pause-56930bc.progressive.mp4"),
        );
        let clip = ready(&f, id);
        let track = clip.movie.video().unwrap();
        let mut expected: Vec<_> = track
            .samples
            .iter()
            .map(|s| playback::pts(s, track.timescale))
            .collect();
        expected.sort_unstable();
        let frames = Frames::new(track, clip.duration);
        let mut seen = vec![expected[0]];
        while let Some(next) = frames.next(*seen.last().unwrap()) {
            seen.push(next);
        }
        assert_eq!(seen, expected);
    }

    #[test]
    fn missing_and_unreadable_are_errors() {
        let f = Fixture::new();
        let id = CaptureId::new(3, 0);
        assert!(matches!(
            load(&f.0, id, Arc::new(AtomicBool::new(false))),
            State::Error(_)
        ));
        f.add(id, b"broken");
        assert!(matches!(
            load(&f.0, id, Arc::new(AtomicBool::new(false))),
            State::Error(_)
        ));
    }
    #[test]
    fn unverified_clip_with_part_waits_for_recovery() {
        let f = Fixture::new();
        let id = CaptureId::new(42, 0);
        f.add(
            id,
            include_bytes!("../../mdcap-mux/tests/fixtures/no-pause-56930bc.progressive.mp4"),
        );
        let path = mdcap_library::recording_clip(&f.0, id).unwrap().unwrap();
        fs::write(
            path.with_file_name(mdcap_library::PART_FILE),
            b"source part",
        )
        .unwrap();
        assert!(matches!(
            load(&f.0, id, Arc::new(AtomicBool::new(false))),
            State::Unfinished
        ));
    }
    #[test]
    fn errors_render_in_both_palettes() {
        use mdshared_text::bitmap::Bitmap;
        use mdshared_ui::gfx::Gfx;
        let fixture = Fixture::new();
        let id = CaptureId::new(42, 0);
        fixture.add(
            id,
            include_bytes!("../../mdcap-mux/tests/fixtures/no-pause-56930bc.progressive.mp4"),
        );
        for pal in [LIGHT, DARK] {
            let State::Ready(clip) = load(&fixture.0, id, Arc::new(AtomicBool::new(false))) else {
                panic!("fixture did not open");
            };
            for state in [
                State::Error("Recording not found".into()),
                State::Error("Unreadable clip".into()),
                State::DecoderMissing(clip, "Decoder unavailable".into()),
            ] {
                let mut bitmap = Bitmap::new(640, 400);
                let mut gfx = Gfx::new();
                let mut painter = Painter::new(&mut bitmap, &mut gfx, 1.0);
                draw_preview(
                    &mut painter,
                    &pal,
                    Rect::new(0., 0., 640., 400.),
                    &state,
                    None,
                );
                let bgra = [pal.page[2], pal.page[1], pal.page[0], 255];
                assert!(
                    bitmap
                        .pixels
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .any(|pixel| *pixel != bgra)
                );
            }
        }
    }
    #[test]
    fn opens_clip_published_by_crash_recovery() {
        use mdcap_library::{FreeSpace, RecordingStart, SCRATCH_MARGIN};
        use mdcap_model::{geom::Rect as Region, names::Fields};
        struct Low;
        impl FreeSpace for Low {
            fn free_bytes(&self, _: &std::path::Path) -> std::io::Result<u64> {
                Ok(SCRATCH_MARGIN)
            }
        }
        let f = Fixture::new();
        let start = RecordingStart {
            time_ms: 10,
            fields: Fields {
                year: 2026,
                month: 12,
                day: 10,
                ..Fields::default()
            },
            region: Region::new(0, 0, 1280, 720),
            source: "wgc",
            extra_meta: "codec=h264\n",
        };
        let lease = mdcap_library::start_recording(&f.0, &start).unwrap();
        let id = lease.id;
        fs::write(
            lease.part_path(),
            include_bytes!(
                "../../mdcap-mux/tests/fixtures/no-pause-phase-521-56930bc.fragmented.mp4"
            ),
        )
        .unwrap();
        lease.release();
        let result = mdcap_library::recover_recordings(
            &f.0,
            &Low,
            std::time::Instant::now() + std::time::Duration::from_secs(20),
        )
        .unwrap();
        assert_eq!(result.recovered.len(), 1, "{:?}", result.unrecoverable);
        let path = mdcap_library::recording_clip(&f.0, id).unwrap().unwrap();
        let mut file = File::open(path).unwrap();
        assert!(mdcap_mux::reader::read_index(&mut file).is_err());
        assert!(mdcap_mux::reader_frag::read_fragmented_index(&mut file).is_ok());
        match load(&f.0, id, Arc::new(AtomicBool::new(false))) {
            State::Ready(clip) => {
                let info = clip.fragmented.expect("fragmented metadata");
                assert_eq!(info.lost_bytes, 0);
                assert_eq!(info.problem, None);
            }
            _ => panic!("recovered clip did not open"),
        }
    }
    #[test]
    fn screenshot_unfinished_and_deleted_are_distinct() {
        use std::io::Write;
        let f = Fixture::new();
        let shot = CaptureId::new(40, 0);
        f.add_kind(shot, b"", CaptureKind::Screenshot);
        assert!(mdcap_library::recording_clip(&f.0, shot).unwrap().is_none());
        assert!(matches!(
            load(&f.0, shot, Arc::new(AtomicBool::new(false))),
            State::Error(_)
        ));
        let recording = CaptureId::new(41, 0);
        f.add(recording, b"");
        fs::remove_file(
            f.0.join("2026/12/10")
                .join(format!("120000-{recording}"))
                .join("clip.mp4"),
        )
        .unwrap();
        assert!(matches!(
            load(&f.0, recording, Arc::new(AtomicBool::new(false))),
            State::Unfinished
        ));
        let mut journal = fs::OpenOptions::new()
            .append(true)
            .open(f.0.join("journal.txt"))
            .unwrap();
        writeln!(
            journal,
            "{}",
            journal::encode(&Record::Deleted {
                id: recording,
                extra: vec![]
            })
        )
        .unwrap();
        assert!(matches!(
            load(&f.0, recording, Arc::new(AtomicBool::new(false))),
            State::Error(_)
        ));
        assert!(
            mdcap_library::recording_clip(&f.0, recording)
                .unwrap()
                .is_none()
        );
    }
    #[test]
    fn cancellation_stops_reads_and_seeks_and_drop_signals_worker() {
        let cancel = Arc::new(AtomicBool::new(false));
        let mut reader = CancelReader {
            inner: std::io::Cursor::new(vec![1; 100]),
            cancel: cancel.clone(),
        };
        assert_eq!(reader.read(&mut [0; 1]).unwrap(), 1);
        cancel.store(true, Ordering::Relaxed);
        assert!(reader.read(&mut [0; 1]).is_err());
        assert!(reader.seek(SeekFrom::Start(0)).is_err());
        let cancel = Arc::new(AtomicBool::new(false));
        let mut shell = Shell::new(CaptureId::new(0, 0), Ok(PathBuf::new()), LIGHT);
        shell.cancel = cancel.clone();
        drop(shell);
        assert!(cancel.load(Ordering::Relaxed));
    }
    #[test]
    fn a_loader_panic_is_an_error_for_its_entry_and_is_not_loaded_again() {
        let id = CaptureId::new(2, 0);
        let mut shell = Shell::new(id, Ok(PathBuf::new()), LIGHT);
        let entry = history_entry(id, true);
        shell.history.replace(vec![entry.clone()]);
        let loaded = guarded_load(Some(entry), || panic!("test panic"));
        assert!(matches!(loaded.state, State::Error(_)));
        // The window sees the error as the answer for the current entry. Without the entry
        // it would look superseded and be loaded again, forever.
        assert!(!shell.superseded(loaded.entry.as_ref()));
        assert!(shell.superseded(None));
    }

    #[test]
    fn an_output_worker_panic_ends_the_output_with_a_failure() {
        let mut shell = Shell::new(CaptureId::new(2, 0), Ok(PathBuf::new()), LIGHT);
        shell.screenshot_output = true;
        let (result, stale) = guarded_output("Save", || panic!("test panic"));
        assert!(!stale);
        assert_eq!(result.as_ref().unwrap_err(), "Save failed unexpectedly");
        shell.record_screenshot_output(&result);
        assert!(!shell.screenshot_output);
        assert_eq!(
            shell.output_error.as_deref(),
            Some("Save failed unexpectedly")
        );
    }

    #[test]
    fn a_window_hidden_by_a_recording_asks_once_a_second_after_the_first_two() {
        use reuse::{Admission, Show};
        let mut shell = Shell::new(None, Ok(PathBuf::new()), LIGHT);
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut asked = 0;
        let mut now = at(0);
        // One minute of recording.
        while now < at(60_000) {
            assert_eq!(
                shell.admission_gate(Admission::Busy, now, true, false),
                Show::Defer
            );
            asked += 1;
            now = shell.next_admission_check(Admission::Busy, now);
        }
        assert!(asked <= 16 + 59, "asked {asked} times in a minute");
        // The recording ends: the window comes up at the next question, and a later
        // deferral starts quick again.
        assert_eq!(
            shell.admission_gate(Admission::Admit, now, true, false),
            Show::Reveal
        );
        assert_eq!(
            shell.admission_gate(Admission::Busy, now, true, false),
            Show::Defer
        );
        assert_eq!(
            shell.next_admission_check(Admission::Busy, now),
            now + Duration::from_millis(125)
        );
    }

    fn capture(n: u64, title: &str) -> mdcap_model::journal::Capture {
        let mut capture =
            mdcap_model::journal::Capture::new(CaptureId::new(n, 0), n, CaptureKind::Screenshot);
        capture.title = title.into();
        capture.width = 3;
        capture.height = 2;
        capture
    }

    #[test]
    fn a_repair_that_would_delete_a_listed_capture_asks_first_and_one_that_would_not_does_not() {
        use mdcap_library::Repair;
        use mdcap_model::journal::{self, Record};
        let library = |tag: &str, torn_deletion: bool| {
            let root = std::env::temp_dir()
                .join(format!("mdcap-repair-consent-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            let created = |n: u64| {
                journal::encode(&Record::Created {
                    id: CaptureId::new(n, 0),
                    time_ms: n,
                    kind: CaptureKind::Screenshot,
                    width: 3,
                    height: 2,
                    app: String::new(),
                    title: format!("shot {n}"),
                    taken: "gdi-sdr".into(),
                    extra: vec![],
                })
            };
            let damage = if torn_deletion {
                format!("deleted\t{}\t\n", CaptureId::new(1, 0).to_text())
            } else {
                String::from("garbage\n")
            };
            let text = format!("{}{}{}{damage}", journal::header(), created(1), created(2));
            std::fs::write(root.join("journal.txt"), &text).unwrap();
            (root, text)
        };
        // Ordinary damage: one click, nobody is asked.
        let (root, _) = library("plain", false);
        let done = repair_with_consent(&root, |_| panic!("asked without need")).unwrap();
        assert!(matches!(done, Repair::Repaired { dropped: 1, .. }));
        // A damaged deletion: the user is shown the capture. No leaves everything as it was.
        let (root, text) = library("declined", true);
        let mut shown = Vec::new();
        let declined = repair_with_consent(&root, |deleted| {
            shown = deleted.to_vec();
            false
        })
        .unwrap();
        assert!(matches!(declined, Repair::Confirm { .. }));
        assert_eq!(shown.len(), 1);
        assert_eq!(capture_line(&shown[0]), "Screenshot, 3 x 2: shot 1");
        assert_eq!(
            std::fs::read_to_string(root.join("journal.txt")).unwrap(),
            text
        );
        // Yes repairs and keeps it deleted.
        let agreed = repair_with_consent(&root, |_| true).unwrap();
        let Repair::Repaired { kept_deleted, .. } = agreed else {
            panic!("the confirmed repair did not run");
        };
        assert_eq!(kept_deleted, [CaptureId::new(1, 0)]);
        // The Repair action on a library whose star record is damaged: one click, and the
        // capture is still starred afterwards, which the title bar says.
        let root =
            std::env::temp_dir().join(format!("mdcap-repair-consent-star-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let created = journal::encode(&Record::Created {
            id: CaptureId::new(1, 0),
            time_ms: 1,
            kind: CaptureKind::Screenshot,
            width: 3,
            height: 2,
            app: String::new(),
            title: String::from("starred shot"),
            taken: "gdi-sdr".into(),
            extra: vec![],
        });
        std::fs::write(
            root.join("journal.txt"),
            format!(
                "{}{created}starred\t{}\ttrue\t00\n",
                journal::header(),
                CaptureId::new(1, 0).to_text()
            ),
        )
        .unwrap();
        let done = repair_with_consent(&root, |_| panic!("a star needs no question"));
        let note = Shell::repair_note(&done.as_ref().map(Clone::clone).map_err(|e| e.to_string()));
        let Ok(Repair::Repaired { kept_starred, .. }) = done else {
            panic!("the repair did not run");
        };
        assert_eq!(kept_starred, [CaptureId::new(1, 0)]);
        assert!(
            note.unwrap()
                .contains("1 capture whose star was damaged is kept starred.")
        );
        let after = journal::replay(&std::fs::read_to_string(root.join("journal.txt")).unwrap());
        assert_eq!(after.damaged, 0);
        assert!(
            after.captures[0].starred,
            "Repair left a damaged star unstarred"
        );
        // The question lists what it is about and says what No means.
        let many: Vec<_> = (1..=11).map(|n| capture(n, "")).collect();
        let question = keep_deleted_question(&many);
        assert!(question.contains("and 3 more"));
        assert!(question.contains(&CaptureId::new(1, 0).to_text()));
        assert!(question.contains("Without the repair nothing changes"));
    }

    #[test]
    fn the_repair_result_is_told_in_the_title_bar() {
        use mdcap_library::Repair;
        assert_eq!(Shell::repair_note(&Ok(Repair::Clean)), None);
        let note = Shell::repair_note(&Ok(Repair::Repaired {
            backup: PathBuf::from("C:\\lib\\journal-damaged-7.txt"),
            dropped: 2,
            kept_deleted: vec![],
            kept_starred: vec![],
        }))
        .unwrap();
        assert!(!note.contains("deleted") && !note.contains("starred"));
        let kept = Shell::repair_note(&Ok(Repair::Repaired {
            backup: PathBuf::from("C:\\lib\\journal-damaged-7.txt"),
            dropped: 2,
            kept_deleted: vec![CaptureId::new(1, 0)],
            kept_starred: vec![CaptureId::new(2, 0), CaptureId::new(3, 0)],
        }))
        .unwrap();
        assert!(kept.contains("2 captures whose star was damaged are kept starred."));
        assert!(kept.contains("1 capture whose deletion was damaged stays deleted."));
        assert!(note.starts_with("Library repaired: 2 damaged journal records removed."));
        assert!(note.contains("journal-damaged-7.txt") && !note.contains("C:\\lib"));
        let declined = Shell::repair_note(&Ok(Repair::Confirm {
            deleted: vec![capture(1, "a.png"), capture(2, "b.png")],
        }))
        .unwrap();
        assert!(
            declined.contains("would delete 2 captures")
                && declined.contains("Nothing was changed")
        );
        let note = Shell::repair_note(&Err("locked".into())).unwrap();
        assert_eq!(note, "The library was not changed: locked");
    }
    #[test]
    fn non_format_io_error_is_not_retried_as_fragmented() {
        struct Fail {
            seeks: usize,
        }
        impl Seek for Fail {
            fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
                self.seeks += 1;
                Err(io::Error::new(io::ErrorKind::PermissionDenied, "original"))
            }
        }
        impl Read for Fail {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                unreachable!()
            }
        }
        let mut file = Fail { seeks: 0 };
        let error = match read_movie(&mut file) {
            Err(e) => e,
            Ok(_) => panic!("expected failure"),
        };
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(error.to_string(), "original");
        assert_eq!(file.seeks, 1);
    }
    #[test]
    fn malformed_format_preserves_the_ordinary_reader_error() {
        let data = b"not an mp4";
        let original = mdcap_mux::reader::read_index(&mut std::io::Cursor::new(data)).unwrap_err();
        let error = match read_movie(&mut std::io::Cursor::new(data)) {
            Err(e) => e,
            Ok(_) => panic!("expected error"),
        };
        assert_eq!(error.kind(), original.kind());
        assert_eq!(error.to_string(), original.to_string());
    }
    #[test]
    fn fragmented_tail_diagnostics_are_retained() {
        let mut data =
            include_bytes!("../../mdcap-mux/tests/fixtures/no-pause-56930bc.fragmented.mp4")
                .to_vec();
        data.extend_from_slice(b"torn");
        let (_, info) = read_movie(&mut std::io::Cursor::new(data)).unwrap();
        let info = info.unwrap();
        assert!(info.lost_bytes > 0);
        assert!(info.warning().unwrap().contains("incomplete end of file"));
    }
    #[test]
    fn fragment_retry_reports_the_io_error() {
        struct FailsOnRetry {
            inner: std::io::Cursor<&'static [u8]>,
            seeks: usize,
        }
        impl Seek for FailsOnRetry {
            fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
                self.seeks += 1;
                if self.seeks > 2 {
                    Err(io::Error::new(io::ErrorKind::PermissionDenied, "retry"))
                } else {
                    self.inner.seek(pos)
                }
            }
        }
        impl Read for FailsOnRetry {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.inner.read(buf)
            }
        }
        let mut file = FailsOnRetry {
            inner: std::io::Cursor::new(b"not an mp4"),
            seeks: 0,
        };
        let actual = match read_movie(&mut file) {
            Err(e) => e,
            Ok(_) => panic!("expected failure"),
        };
        assert_eq!(actual.to_string(), "retry");
        assert_eq!(actual.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(file.seeks, 3);
    }
}
