//! The recording editor. Indexing and preview decoding run off the window thread.
mod export;
mod playback;
mod strip;
mod trim;

use mdcap_media::preview_timing::composition_timing;
use mdcap_model::{ids::CaptureId, journal::CaptureKind};
use mdcap_mux::{cut::FrameBoundaries, movie::Movie};
use mdshared_app::backdrop::Backdrop;
use mdshared_ui::{
    chrome::{self, WinButton},
    gfx::{Face, Painter, Rect},
    host::{self, App, Button, Config, Cx, Event},
    keys::KeyName,
    platform, slider,
    theme::{DARK, LIGHT, Palette},
    window,
};
use playback::{
    Action, CleanPoints, Failure, Frame, PreviewClock, QUEUE_DEPTH, Reply, Worker, clean_points,
    latest_due,
};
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
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use trim::{Cuts, Frames, Handle, Range, Saver, Snapshot, Trim};

thread_local! {
    static EDITOR_WORKERS: RefCell<Vec<JoinHandle<()>>> = const { RefCell::new(Vec::new()) };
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

#[allow(unsafe_code)]
pub fn exit(status: i32) -> ! {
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
    Screenshot,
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
enum Msg {
    Loaded(Box<State>),
    Preview(Reply),
    Thumb(Reply),
    ThumbStopped,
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

#[derive(Default, PartialEq, Eq)]
enum ExportClose {
    #[default]
    Idle,
    Waiting,
    TimedOut,
}

#[derive(Default)]
struct CloseProgress {
    requested: bool,
    force_trim: bool,
    export: ExportClose,
}

impl CloseProgress {
    fn can_close(&self, save: &SaveProgress, exporting: bool) -> bool {
        self.requested
            && (save.status == SaveStatus::Saved || self.force_trim)
            && (!exporting || self.export == ExportClose::TimedOut)
    }

    fn begin_export_wait(&mut self, cancel: &AtomicBool) -> bool {
        if self.export != ExportClose::Idle {
            return false;
        }
        self.export = ExportClose::Waiting;
        cancel.store(true, Ordering::Relaxed);
        true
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
    id: CaptureId,
    root: io::Result<PathBuf>,
    state: State,
    pal: Palette,
    hover: Option<WinButton>,
    pressed: Option<WinButton>,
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
fn load(root: &Path, id: CaptureId, cancel: Arc<AtomicBool>) -> State {
    let result = (|| -> io::Result<State> {
        check_load(&cancel)?;
        let Some(capture) = mdcap_library::capture_by_id(root, id)? else {
            return Ok(State::Error("Recording not found in the library.".into()));
        };
        check_load(&cancel)?;
        if capture.kind == CaptureKind::Screenshot {
            return Ok(State::Screenshot);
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
        let Some(path) =
            mdcap_library::recording_clip_path(root, &capture, || check_load(&cancel))?
        else {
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
    })();
    result.unwrap_or_else(|e| State::Error(format!("Cannot read this recording: {e}")))
}

const TICKS_PER_SECOND: f64 = 10_000_000.;
const PRESENT: &str = "present video";
const OPEN_DEADLINE: &str = "open recording deadline";
const OPEN_TIMEOUT: Duration = Duration::from_secs(60);
const SAVE_DEADLINE: &str = "close after saving trim";
const SAVE_TIMEOUT: Duration = Duration::from_secs(3);
const CLOSE_EXPORT: &str = "close export";
const CLOSE_EXPORT_WAIT: Duration = Duration::from_secs(3);
const DEFAULT_REFRESH: Duration = Duration::from_nanos(16_666_667);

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
    error: Option<String>,
    slider: slider::Slider,
    play_pressed: bool,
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
            error: None,
            slider: slider::Slider::new(0., 1., 0.),
            play_pressed: false,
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
        if self.bounds == bounds {
            return;
        }
        self.bounds = bounds;
        // Rebuild from the current time so pictures prefetched at the old size
        // are decoded again. An in-flight seek applies the latest size on reply.
        if !self.seeking {
            if self.displayed.is_some() {
                self.rebuild_video(cx);
            } else {
                self.seek(cx, self.position);
            }
        }
    }

    fn resize_target(&self, now: Instant) -> i64 {
        if self.clock.is_some() {
            self.seek_target(self.media_time_now(now))
        } else {
            self.displayed
                .as_ref()
                .map_or(self.position, |frame| frame.pts)
        }
    }

    fn rebuild_video(&mut self, cx: &mut Cx<'_, Msg>) {
        // Geometry changes replace only the video generation. The playback
        // clock keeps running and will still stop at the exclusive out point.
        self.request_video_seek(self.resize_target(cx.now()), true);
        self.schedule(cx);
        cx.request_redraw_all();
    }

    fn request_video_seek(&mut self, target: i64, rebuilding: bool) {
        let Some(worker) = &self.worker else { return };
        worker.request(Action::Seek(target), self.bounds);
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
        self.position = self.seek_target(target);
        if let Some(frame) = &self.displayed
            && !self.accepts_picture(frame.pts)
        {
            self.displayed = None;
        }
        self.request_video_seek(self.position, false);
        self.stop_clock(cx);
        cx.request_redraw_all();
    }

    fn seek_thumb(&mut self, cx: &mut Cx<'_, Msg>) {
        let target = (f64::from(self.slider.fraction()) * self.duration as f64).round() as i64;
        self.seek_latest(cx, target);
    }

    /// A seek that follows a drag or a key held down: it does not cancel the seek in
    /// flight, which still shows its picture, and only the latest target goes out once that
    /// has answered.
    fn seek_latest(&mut self, cx: &mut Cx<'_, Msg>, target: i64) {
        if self.seeking {
            self.pending_seek = Some(self.seek_target(target));
        } else {
            self.seek(cx, target);
        }
    }

    /// The kept range of the trim: where playback starts and stops, and the one place the
    /// preview sound (R24) and the export (R25) read it from.
    fn kept(&self) -> Range {
        self.trim.range()
    }

    fn seek_target(&self, target: i64) -> i64 {
        let kept = self.kept();
        if self.play && kept.end > kept.start {
            target.clamp(kept.start, kept.end - 1)
        } else {
            target.clamp(0, self.duration)
        }
    }

    fn accepts_picture(&self, pts: i64) -> bool {
        !self.play || self.kept().contains(pts)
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

    fn media_time_now(&self, now: Instant) -> i64 {
        self.clock
            .map_or(self.position, |clock| clock.media_time_now(now))
            .clamp(0, self.duration)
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
        if self.play
            && (!self.seeking || self.rebuilding_video)
            && let Some(frame) = &self.displayed
        {
            self.position = frame.pts.clamp(0, self.duration);
        }
        self.play = false;
        self.stop_clock(cx);
    }

    fn stop_clock(&mut self, cx: &mut Cx<'_, Msg>) {
        self.clock = None;
        self.next_tick = None;
        self.cadence = None;
        if let Some(worker) = &self.worker {
            worker.set_clock(None);
        }
        cx.cancel_timer(PRESENT);
    }

    fn start_clock(&mut self, cx: &mut Cx<'_, Msg>) {
        if !self.play || self.seeking || self.slider.dragging() || self.displayed.is_none() {
            return;
        }
        if self.clock.is_none() {
            self.clock = Some(PreviewClock {
                started: cx.now(),
                pts: self.position,
            });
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
        let reached = self.media_time_now(now);
        let end = self.kept().end;
        // Nothing at or after the out point is shown.
        let wanted = reached.min(end.saturating_sub(1));
        if let Some(frame) = latest_due(&mut self.queue, wanted, |frame| frame.pts)
            .filter(|frame| self.accepts_picture(frame.pts))
        {
            self.show(frame);
            let (w, h) = cx.size();
            let top = chrome::TITLE_H + 44.;
            cx.request_redraw(Rect::new(0., top, w, h - top));
        }
        if reached >= end {
            // Playback stops at the out point, on its last kept picture.
            self.position = end;
            self.play = false;
            self.stop_clock(cx);
            cx.request_redraw_all();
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
        let Some(clock) = self.clock else { return };
        let now = cx.now();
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
            if let Some(worker) = &self.worker {
                worker.set_clock(Some((clock, self.cadence.expect("read above").period)));
            }
        }
        let cadence = self.cadence.expect("the cadence was just read");
        let stop = clock.due(self.kept().end);
        let due = self
            .queue
            .front()
            .map_or(stop, |frame| clock.due(frame.pts));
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
    fn new(id: CaptureId, root: io::Result<PathBuf>, pal: Palette) -> Self {
        Self {
            id,
            root,
            state: State::Loading { slow: false },
            pal,
            hover: None,
            pressed: None,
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
        transport.stop_clock(cx);
    }

    fn receive_preview(&mut self, cx: &mut Cx<'_, Msg>, reply: Reply) {
        let transport = &mut self.transport;
        if !transport
            .worker
            .as_ref()
            .is_some_and(|worker| worker.is_current(&reply))
        {
            return;
        }
        let seeked = matches!(reply.action, Action::Seek(_));
        if seeked
            && reply.result.is_err()
            && let Some(target) = transport.pending_seek.take()
        {
            transport.seek(cx, target);
            return;
        }
        let redraw = match (reply.action, reply.result) {
            (_, Err(error)) => {
                self.playback_failed(cx, error);
                true
            }
            (Action::Seek(_), Ok(frame)) => {
                if let Some(frame) = frame {
                    if frame.bounds != transport.bounds {
                        if let Some(target) = transport.pending_seek.take() {
                            transport.seek(cx, target);
                        } else if transport.rebuilding_video {
                            transport.rebuild_video(cx);
                        } else {
                            transport.request_video_seek(transport.position, false);
                        }
                        return;
                    }
                    let resizing_at_end = transport.rebuilding_video
                        && transport.position == transport.kept().end
                        && transport
                            .displayed
                            .as_ref()
                            .is_some_and(|old| transport.kept().contains(old.pts));
                    if resizing_at_end && !transport.kept().contains(frame.pts) {
                        // Keep the last displayed picture if damage prevented its rebuild.
                    } else if !transport.accepts_picture(frame.pts) {
                        if let Some(target) = transport.answered() {
                            transport.seek(cx, target);
                        } else {
                            self.playback_failed(
                                cx,
                                Failure::Playback(
                                    "No playable picture at this position in the kept range."
                                        .into(),
                                ),
                            );
                            cx.request_redraw_all();
                        }
                        return;
                    } else {
                        if !transport.rebuilding_video {
                            transport.seek_answer(&frame);
                        }
                        transport.show(frame);
                    }
                }
                if let Some(target) = transport.answered() {
                    transport.seek(cx, target);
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
        self.thumbs.advance(
            (strip_rect(w, h).w, aspect, cx.scale()),
            clip.duration,
            &clip.keys,
            || {
                let proxy = cx.proxy();
                let stopped = cx.proxy();
                Worker::start_indexed(
                    clip.path.clone(),
                    Arc::clone(&clip.movie),
                    Arc::clone(&clip.keys),
                    move |reply| {
                        proxy.send(Msg::Thumb(reply));
                    },
                    move || {
                        stopped.send(Msg::ThumbStopped);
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
                let proxy = cx.proxy();
                self.saver = Some(Saver::start(
                    dir,
                    clip.cuts.clone(),
                    move |edit, result| {
                        proxy.send(Msg::Saved(edit, result));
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

    fn request_close(&mut self, cx: &mut Cx<'_, Msg>) {
        self.begin_close(cx, false);
    }

    fn begin_close(&mut self, cx: &mut Cx<'_, Msg>, force_trim: bool) {
        let was_waiting = self.closing.waiting_for_save(&self.save);
        self.closing.requested = true;
        self.closing.force_trim |= force_trim;
        self.transport.pause(cx);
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
        if let Some(cancel) = &self.exporting
            && self.closing.begin_export_wait(cancel)
        {
            cx.timer_at(CLOSE_EXPORT, cx.now() + CLOSE_EXPORT_WAIT);
        }
        self.finish_close_if_ready(cx);
        cx.request_redraw_all();
    }

    fn finish_close_if_ready(&self, cx: &mut Cx<'_, Msg>) {
        if self.closing.can_close(&self.save, self.exporting.is_some()) {
            close(cx);
        }
    }

    /// After a change of the range: saved, and a playing clock that finds itself outside
    /// the new range goes to the in point.
    fn edited(&mut self, cx: &mut Cx<'_, Msg>) {
        self.clear_export_result();
        self.save_trim(cx);
        let kept = self.transport.kept();
        if self.transport.play
            && (!kept.contains(self.transport.current_pts())
                || !kept.contains(self.transport.media_time_now(cx.now())))
        {
            self.transport.seek(cx, kept.start);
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

fn guarded_load(f: impl FnOnce() -> State) -> State {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|_| {
        State::Error("The recording could not be opened because the indexing worker failed.".into())
    })
}
fn guarded_export<T>(f: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .unwrap_or_else(|_| Err(io::Error::other("Export worker failed")))
}
fn close(cx: &mut Cx<'_, Msg>) {
    cx.hide_window();
    cx.exit();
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
        let full = self.transport.trim.is_full();
        let resolved = (!full).then(|| clip.boundaries.bounds(range.start, range.end));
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
        let proxy = cx.proxy();
        std::thread::spawn(move || {
            let result = guarded_export(|| {
                mdcap_library::recordings_folder().and_then(|folder| {
                    export::run_validated(
                        &path,
                        &folder,
                        &name,
                        &movie,
                        range,
                        full,
                        validated_end,
                        resolved,
                        &cancel,
                        |p| {
                            proxy.send(Msg::ExportProgress(p));
                        },
                    )
                })
            });
            proxy.send(Msg::Exported(result.map_err(|e| e.to_string())));
        });
        cx.request_redraw_all();
    }

    fn on_event(&mut self, cx: &mut Cx<'_, Msg>, event: Event) {
        let (w, h) = cx.size();
        let (play, timeline, _) = transport_rects(w, h);
        let ready = matches!(self.state, State::Ready(_));
        match event {
            Event::Resize { .. } | Event::Scale(_) if ready => {
                self.transport.dimensions(cx);
            }
            Event::Theme { dark } => {
                self.pal = if dark { DARK } else { LIGHT };
                cx.set_dark(dark);
                cx.set_backdrop(Backdrop::Acrylic, &self.pal);
                cx.request_redraw_all();
            }
            Event::PointerMove { x, y } => {
                if ready && self.grab.is_some() {
                    self.drag_handle(cx, strip_rect(w, h), x);
                } else if ready && self.transport.slider.drag(timeline, x, y) {
                    self.transport.seek_thumb(cx);
                }
                let next = [WinButton::Min, WinButton::Max, WinButton::Close]
                    .into_iter()
                    .find(|b| caption(w, *b).contains(x, y));
                if self.hover != next {
                    self.hover = next;
                    cx.request_redraw_all();
                }
            }
            Event::PointerLeave => {
                self.hover = None;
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
                } else if y < chrome::TITLE_H {
                    if clicks == 2 {
                        cx.title_double_click();
                    } else {
                        cx.drag_window();
                    }
                } else if self.closing.requested {
                    // Keep the close controls available while save and export finish.
                } else if ready && export_rect(w).contains(x, y) {
                    self.export(cx);
                } else if ready
                    && self.export_folder.is_some()
                    && self.save_error.is_none()
                    && self.note.is_none()
                    && self.exporting.is_none()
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
                } else if ready && self.transport.duration > 0 {
                    self.press_strip(cx, strip_rect(w, h), timeline, x, y);
                }
            }
            Event::Release {
                x,
                y,
                button: Button::Left,
                ..
            } => {
                if let Some(b) = self.pressed.take() {
                    if caption(w, b).contains(x, y) {
                        match b {
                            WinButton::Close => self.request_close(cx),
                            WinButton::Max => cx.toggle_maximize(),
                            WinButton::Min => cx.minimize(),
                        }
                    }
                    cx.request_redraw_all();
                } else if std::mem::take(&mut self.transport.play_pressed) && ready {
                    if play.contains(x, y) {
                        self.transport.toggle(cx);
                    }
                    cx.request_redraw_all();
                } else if self.grab.is_some() {
                    self.release_handle(cx);
                } else if self.transport.slider.release() {
                    if let Some(target) = self.transport.pending_seek.take() {
                        self.transport.seek(cx, target);
                    } else {
                        self.transport.start_clock(cx);
                    }
                    cx.request_redraw_all();
                }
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
            Event::Key(k) if ready && !self.closing.requested && !k.mods.alt => {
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
                self.release_handle(cx);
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
impl App for Shell {
    type Message = Msg;
    fn start(&mut self, cx: &mut Cx<'_, Msg>) {
        cx.set_backdrop(Backdrop::Acrylic, &self.pal);
        let proxy = cx.proxy();
        let id = self.id;
        let root = self
            .root
            .as_ref()
            .map(Clone::clone)
            .map_err(ToString::to_string);
        let cancel = Arc::clone(&self.cancel);
        // The worker owns only read-only inputs. Detach it so that stalled I/O cannot
        // keep the editor alive after close.
        let started = std::thread::Builder::new()
            .name("recording index".into())
            .spawn(move || {
                let state = guarded_load(|| match root {
                    Ok(root) => load(&root, id, cancel),
                    Err(e) => State::Error(format!("Cannot open the library: {e}")),
                });
                proxy.send(Msg::Loaded(Box::new(state)));
            });
        match started {
            Ok(worker) => {
                track_worker(worker);
                cx.timer_at(OPEN_DEADLINE, Instant::now() + OPEN_TIMEOUT);
            }
            Err(e) => self.state = State::Error(format!("Cannot start recording indexing: {e}")),
        }
    }
    fn message(&mut self, cx: &mut Cx<'_, Msg>, msg: Msg) {
        let state = match msg {
            Msg::Loaded(state) if matches!(self.state, State::Loading { .. }) => {
                cx.cancel_timer(OPEN_DEADLINE);
                *state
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
                if self.closing.requested {
                    cx.cancel_timer(CLOSE_EXPORT);
                    self.finish_close_if_ready(cx);
                    cx.request_redraw_all();
                    return;
                }
                if self.export_range.take().is_none() {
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
                cx.request_redraw_all();
                return;
            }
        };
        if matches!(state, State::Screenshot) {
            eprintln!("screenshot editor not built yet");
            self.request_close(cx);
            return;
        }
        self.state = state;
        if let State::Ready(clip) = &self.state {
            cx.set_title(&format!("{} - mdcap", clip.title));
            self.transport.duration = clip.duration;
            let saved = match &clip.cuts.cuts {
                Cuts::Range(range) => Some(clip.frames.normalize(*range)),
                _ => None,
            };
            self.transport.trim = Trim::new(clip.duration, saved);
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
            let proxy = cx.proxy();
            match Worker::start_indexed(
                clip.path.clone(),
                Arc::clone(&clip.movie),
                Arc::clone(&clip.keys),
                move |reply| {
                    proxy.send(Msg::Preview(reply));
                },
                || {},
            ) {
                Ok(worker) => {
                    self.transport.worker = Some(worker);
                    self.transport.dimensions(cx);
                }
                Err(error) => self.playback_failed(cx, Failure::Playback(error.to_string())),
            }
        }
        cx.request_redraw_all();
    }
    fn timer_fired(&mut self, cx: &mut Cx<'_, Msg>, name: &str) {
        if name == CLOSE_EXPORT && self.closing.export == ExportClose::Waiting {
            self.closing.export = ExportClose::TimedOut;
            self.finish_close_if_ready(cx);
            cx.request_redraw_all();
        } else if name == PRESENT {
            self.transport.refresh(cx);
            self.kick_thumbs(cx);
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
        self.on_event(cx, event);
        // Playing may have stopped: the strip's tiles go on.
        self.kick_thumbs(cx);
    }
    fn draw(&mut self, cx: &mut Cx<'_, Msg>, p: &mut Painter, _: Rect) {
        let (w, h) = cx.size();
        let pal = self.pal;
        p.fill(Rect::new(0., 0., w, h), pal.pane);
        let title = Rect::new(0., 0., w, chrome::TITLE_H);
        p.fill(title, pal.title);
        cx.frost(p, title);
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
        let row = Rect::new(0., chrome::TITLE_H, w, 44.);
        p.fill(row, pal.bar);
        p.text(
            Face::Semibold,
            13.,
            20.,
            row.cy(),
            "Recording",
            pal.text,
            120.,
        );
        p.text(
            Face::Ui,
            12.,
            125.,
            row.cy(),
            self.state
                .clip()
                .map_or("Recording", |clip| clip.title.as_str()),
            pal.muted,
            w - 140.,
        );
        if matches!(self.state, State::Ready(_)) {
            let export = export_rect(w);
            p.frame(export, 6., pal.bar, pal.line);
            p.text_center(
                Face::Semibold,
                12.,
                export,
                if self.exporting.is_some() {
                    "Cancel"
                } else {
                    "Export"
                },
                pal.text,
            );
        }
        let preview = preview_rect(w, h);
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
        if let Some(error) = self.transport.error.as_deref().or(warning.as_deref()) {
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
            p.frame(
                play,
                6.,
                if self.transport.play_pressed {
                    pal.page
                } else {
                    pal.bar
                },
                pal.line,
            );
            p.text_center(
                Face::Semibold,
                12.,
                play,
                if self.transport.play { "Pause" } else { "Play" },
                pal.text,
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
    Rect::new(w - 24. - 84., chrome::TITLE_H + 7., 84., 30.)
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
        let actual = if self.transport.trim.is_full() {
            Some((0, 0, 0, self.transport.duration))
        } else {
            self.state
                .clip()
                .and_then(|c| c.boundaries.bounds(kept.start, kept.end).ok())
        };
        let (shown_start, shown_end) = actual.map_or((start, end), |(_, _, a, b)| (at(a), at(b)));
        // What is trimmed away is dimmed.
        for cut in [
            Rect::new(strip.x, strip.y, shown_start - strip.x, strip.h),
            Rect::new(shown_end, strip.y, strip.right() - shown_end, strip.h),
        ] {
            if cut.w > 0. {
                p.fill_a(cut, pal.pane, 0.78);
            }
        }
        p.restore(clip);
        p.fill(
            Rect::new(start, strip.y - 2., (end - start).max(0.), 2.),
            pal.accent,
        );
        p.fill(
            Rect::new(start, strip.bottom(), (end - start).max(0.), 2.),
            pal.accent,
        );
        for x in [start, end] {
            let handle = Rect::new(x - HANDLE_W / 2., strip.y - 4., HANDLE_W, strip.h + 8.);
            p.rbox(handle, 3., pal.accent);
            p.rbox(
                Rect::new(handle.cx() - 1., handle.cy() - 8., 2., 16.),
                1.,
                pal.on_accent,
            );
        }
        if let Some((_, _, snapped, _)) = actual {
            p.fill(
                Rect::new(at(snapped) - 1., strip.y - 4., 2., strip.h + 8.),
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
        self.draw_footer(p, strip, h, || {
            actual.map_or_else(
                || "No decodable frames in this range".into(),
                |(_, _, a, b)| {
                    format!(
                        "Export: {:.3} to {:.3} s (preceding keyframe; audio uses whole packets)",
                        a as f64 / TICKS_PER_SECOND,
                        b as f64 / TICKS_PER_SECOND
                    )
                },
            )
        });
    }

    fn footer_status(&self) -> Option<String> {
        if let Some(error) = &self.save_error {
            Some(error.clone())
        } else if self.closing.waiting_for_save(&self.save) {
            Some("Saving trim before closing…".into())
        } else if let Some(cancel) = &self.exporting {
            let status = if cancel.load(Ordering::Relaxed) {
                "Cancelling export…".into()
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
        Rect::new(24., y, 66., 34.),
        Rect::new(105., y, (w - 286.).max(0.), 34.),
        Rect::new(w - 168., y, 144., 34.),
    )
}

fn preview_rect(w: f32, h: f32) -> Rect {
    let top = chrome::TITLE_H + 44.;
    Rect::new(
        24.,
        top + 24.,
        (w - 48.).max(0.),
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
        State::Loading { slow: false } => ("Opening recording".to_string(), String::new()),
        State::Loading { slow: true } => ("Still opening recording…".to_string(), String::new()),
        State::Unfinished => (
            "Recording unavailable".to_string(),
            "This recording is still being recorded or waiting for recovery.".to_string(),
        ),
        State::Screenshot => ("Screenshot editor not built yet".to_string(), String::new()),
        State::Error(e) => ("Recording unavailable".to_string(), e.clone()),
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
        if let Some(cancel) = &self.exporting {
            cancel.store(true, Ordering::Relaxed);
        }
        self.cancel.store(true, Ordering::Relaxed);
    }
}
fn open_args(args: &[OsString]) -> Option<(CaptureId, Option<PathBuf>)> {
    let (flag, id, library) = match args {
        [flag, id] => (flag, id, None),
        [flag, id, option, dir] if option == "--library" => (flag, id, Some(PathBuf::from(dir))),
        _ => return None,
    };
    if flag != "--open" {
        return None;
    }
    Some((CaptureId::parse(id.to_str()?)?, library))
}
pub fn run(args: Vec<OsString>) -> i32 {
    let Some((id, library)) = open_args(&args) else {
        return mdcap_proto::exit::BAD_ARGUMENTS;
    };
    let root = library.map_or_else(mdcap_library::default_root, Ok);
    let dark = platform::system_is_dark();
    let shell = Shell::new(id, root, if dark { DARK } else { LIGHT });
    match host::run(
        Config::new("mdcap")
            .size(1000., 700.)
            .min_size(480., 320.)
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn close_requests_cancel_once_and_has_a_bounded_deadline() {
        let cancel = AtomicBool::new(false);
        let mut closing = CloseProgress::default();
        assert!(closing.begin_export_wait(&cancel));
        assert!(cancel.load(Ordering::Relaxed));
        assert!(!closing.begin_export_wait(&cancel));
        assert_eq!(CLOSE_EXPORT_WAIT, Duration::from_secs(3));
    }

    #[test]
    fn close_waits_for_both_latest_trim_and_export() {
        let mut closing = CloseProgress {
            requested: true,
            ..CloseProgress::default()
        };
        let cancel = AtomicBool::new(false);
        assert!(closing.begin_export_wait(&cancel));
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
        closing.export = ExportClose::TimedOut;
        assert!(
            !closing.can_close(&save, true),
            "export timed out but save failed"
        );
        save.status = SaveStatus::Saving;
        save.edit = 3;
        assert!(
            !closing.can_close(&save, true),
            "export timed out but save is still pending"
        );
        assert!(save.acknowledge(3, &Ok(())));
        assert!(closing.can_close(&save, true));

        closing.export = ExportClose::Waiting;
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
        if Factory::new().unwrap().has_hardware_mft() {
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
    fn video_rebuild_keeps_the_running_clock_and_advances_the_generation() {
        let now = Instant::now();
        let worker =
            Worker::start(PathBuf::new(), Arc::new(Movie { tracks: vec![] }), |_| {}).unwrap();
        let mut transport = Transport {
            clock: Some(PreviewClock {
                started: now,
                pts: 20,
            }),
            worker: Some(worker),
            play: true,
            duration: 100,
            trim: Trim::new(100, Some(Range { start: 20, end: 50 })),
            queue: VecDeque::from([Frame::test_picture(22)]),
            outstanding: 1,
            ..Transport::default()
        };
        let late = now + Duration::from_nanos(1_000);
        let target = transport.resize_target(late);
        assert_eq!(target, 30);
        transport.request_video_seek(target, true);
        assert!(transport.seeking && transport.rebuilding_video && transport.play);
        assert_eq!(transport.media_time_now(late), 30);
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
        assert_eq!(ready(&f, id).cuts.cuts, Cuts::Range(trim.range()));
        assert!(trim.redo());
        save(3, trim.saved());
        drop(saver);
        // Close and reopen.
        drop(clip);
        let reopened = ready(&f, id);
        let Cuts::Range(saved) = reopened.cuts.cuts else {
            panic!("no trim was read back: {:?}", reopened.cuts);
        };
        assert_eq!(saved, wanted);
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
    fn open_accepts_an_explicit_library() {
        let id = CaptureId::new(42, 0);
        let args = [
            "--open".into(),
            id.to_string().into(),
            "--library".into(),
            "custom library".into(),
        ];
        assert_eq!(
            open_args(&args),
            Some((id, Some(PathBuf::from("custom library"))))
        );
        assert_eq!(open_args(&args[..2]), Some((id, None)));
        assert_eq!(open_args(&args[..3]), None);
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
            State::Screenshot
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
    fn worker_panic_becomes_error() {
        assert!(matches!(
            guarded_load(|| panic!("test panic")),
            State::Error(_)
        ));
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
