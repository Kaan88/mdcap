//! The recording editor. Indexing and preview decoding run off the window thread.
#[path = "ui/playback.rs"]
mod playback;
#[path = "ui/sound.rs"]
mod sound;
#[path = "ui/strip.rs"]
mod strip;
#[path = "ui/trim.rs"]
mod trim;

use mdcap_media::preview_timing::composition_timing;
use mdcap_model::{ids::CaptureId, journal::CaptureKind};
use mdcap_mux::movie::Movie;
use mdshared_app::backdrop::Backdrop;
use mdshared_ui::{
    chrome::{self, WinButton},
    gfx::{Face, Painter, Rect},
    host::{self, App, Button, Config, Cx, Event, Presented},
    keys::KeyName,
    platform, slider,
    theme::{DARK, LIGHT, Palette},
    window,
};
use playback::{Action, Failure, Frame, PreviewClock, QUEUE_DEPTH, Reply, Worker, latest_due};
use sound::Sound;
use trim::{Cuts, Frames, Handle, Range, Saver, Trim};
use std::{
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

struct Clip {
    path: PathBuf,
    movie: Arc<Movie>,
    duration: i64,
    #[allow(dead_code)] // Retained with the index for recovered clips.
    fragmented: Option<FragmentInfo>,
    title: String,
    /// What `cuts.txt` held when the recording was opened.
    cuts: Cuts,
    /// Every picture's time, for stepping and snapping.
    frames: Frames,
}
#[allow(dead_code)]
struct FragmentInfo {
    problem: Option<&'static str>,
    lost_bytes: u64,
}
enum State {
    Loading,
    Ready(Clip),
    Unfinished,
    Screenshot,
    Error(String),
    DecoderMissing(Clip, String),
}
enum Msg {
    Loaded(State),
    Preview(Reply),
    Thumb(Reply),
    Saved(Result<(), String>),
    SoundStatus(Option<u64>, Result<(), String>),
}
struct Shell {
    id: CaptureId,
    root: io::Result<PathBuf>,
    state: State,
    pal: Palette,
    hover: Option<WinButton>,
    pressed: Option<WinButton>,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    transport: Transport,
    thumbs: strip::Thumbs,
    saver: Option<Saver>,
    /// A trim handle being dragged.
    grab: Option<Handle>,
    /// An unreadable `cuts.txt` on opening.
    note: Option<String>,
    save_error: Option<String>,
    /// The recording's folder, where `cuts.txt` is.
    cuts_dir: Option<PathBuf>,
    /// `cuts.txt` could not be read when the recording was opened.
    unreadable: bool,
}

/// Checks cancellation before every bounded read and seek. An in-flight OS call cannot
/// be interrupted, but the next operation stops the walk.
struct CancelReader<R> {
    inner: R,
    cancel: Arc<AtomicBool>,
}
impl<R> CancelReader<R> {
    fn check(&self) -> io::Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            Err(io::Error::other("Indexing cancelled"))
        } else {
            Ok(())
        }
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
                    };
                    Ok((f.movie, Some(info)))
                }
                Err(_) => Err(original),
            }
        }
        Err(e) => Err(e),
    }
}
fn load(root: &Path, id: CaptureId, cancel: Arc<AtomicBool>) -> State {
    let result = (|| -> io::Result<State> {
        let Some(capture) = mdcap_library::capture_by_id(root, id)? else {
            return Ok(State::Error("Recording not found in the library.".into()));
        };
        if capture.kind == CaptureKind::Screenshot {
            return Ok(State::Screenshot);
        }
        if capture.kind != CaptureKind::Recording {
            return Ok(State::Error("This capture is not a recording.".into()));
        }
        let path = mdcap_library::recording_clip(root, id)?;
        let Some(path) = path else {
            return Ok(if capture.finished.is_none() {
                State::Unfinished
            } else {
                State::Error("Recording clip is missing.".into())
            });
        };
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound && capture.finished.is_none() => {
                return Ok(State::Unfinished);
            }
            Err(e) => return Err(e),
        };
        let mut file = CancelReader {
            inner: file,
            cancel,
        };
        let (movie, fragmented) = read_movie(&mut file)?;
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
        let duration = movie
            .video()
            .expect("validated video")
            .presentation_end_100ns();
        let cuts = trim::load(path.parent().unwrap_or(Path::new(".")));
        let frames = Frames::new(movie.video().expect("validated video"), duration);
        Ok(State::Ready(Clip {
            path,
            movie: Arc::new(movie),
            duration,
            fragmented,
            title,
            cuts,
            frames,
        }))
    })();
    result.unwrap_or_else(|e| State::Error(format!("Cannot read this recording: {e}")))
}

const TICKS_PER_SECOND: f64 = 10_000_000.;
const PRESENT: &str = "present video";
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
    /// The recording's sound, when it has a track the preview can play.
    sound: Option<Sound>,
    sound_error: Option<String>,
    last_device: Option<PreviewClock>,
    waiting_for_sound: bool,
    close_deadline: Option<Instant>,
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
            sound: None,
            sound_error: None,
            last_device: None,
            waiting_for_sound: false,
            close_deadline: None,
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
    fn read(now: Instant, monitor: Option<Placement>, compositor: Option<(Instant, Duration)>) -> Self {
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
fn measure_lead(lead: Option<Duration>, cadence: Cadence, tick: Instant, presented: Instant) -> Duration {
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
        if self.bounds == bounds {
            return;
        }
        self.bounds = bounds;
        let Some(worker) = &self.worker else { return };
        worker.set_bounds(bounds);
        // A resize does not seek, so the clock runs on. Pictures made for the old bounds
        // would be shown letterboxed or clipped, so they are dropped, and the one on
        // screen is made again from the decoded sample it came from.
        self.queue.retain(|frame| frame.bounds == bounds);
        if let Some(frame) = &self.displayed {
            worker.request(Action::Reconvert(frame.id), bounds);
        } else if !self.seeking {
            self.seek(cx, self.position);
            return;
        }
        self.refill();
        self.schedule(cx);
    }

    fn seek(&mut self, cx: &mut Cx<'_, Msg>, target: i64) {
        if self.worker.is_none() {
            return;
        }
        self.position = self.seek_target(target);
        self.stop_clock(cx, false);
        let worker = self.worker.as_ref().expect("checked above");
        worker.request(Action::Seek(self.position), self.bounds);
        self.queue.clear();
        self.ended = false;
        self.seeking = true;
        self.pending_seek = None;
        self.outstanding = 0;
        self.error = None;
        cx.request_redraw_all();
    }

    fn seek_target(&self, target: i64) -> i64 {
        if self.play {
            let range = self.kept();
            target.clamp(range.start, range.end.saturating_sub(1).max(range.start))
        } else {
            target.clamp(0, self.duration)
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

    /// The picture a key acts on: the one on screen, or the target of the seek on its way,
    /// so quick presses of an arrow key add up.
    fn current_pts(&self) -> i64 {
        if self.seeking {
            self.pending_seek.unwrap_or(self.position)
        } else {
            self.displayed.as_ref().map_or(self.position, |frame| frame.pts)
        }
    }

    /// A seek has been answered. Gives the target a drag held back for that moment,
    /// which goes out next, or `None` when the clock should simply resume.
    fn answered(&mut self) -> Option<i64> {
        self.seeking = false;
        self.pending_seek.take()
    }

    fn show(&mut self, frame: Frame) {
        if !self.slider.dragging() && self.duration > 0 {
            self.slider
                .set((frame.pts as f64 / self.duration as f64) as f32);
        }
        if let Some(worker) = &self.worker {
            worker.displayed(frame.id);
            // The bounds moved while this picture was on its way.
            if frame.bounds != self.bounds {
                worker.request(Action::Reconvert(frame.id), self.bounds);
            }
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
            2 * self.cadence.map_or(DEFAULT_REFRESH, |cadence| cadence.period)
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
        self.sound_error = result.err().map(|error| format!("Preview sound unavailable. {error}"));
        true
    }

    /// Half a refresh: a picture due this close after a tick is shown at that tick.
    fn half_refresh(&self) -> Duration {
        if self.sound.is_some() {
            self.cadence.map_or(DEFAULT_REFRESH, |cadence| cadence.period) / 2
        } else {
            Duration::ZERO
        }
    }

    /// A present ended. The first one that shows the picture a refresh chose measures the
    /// lead: from that refresh to the blank after the one following the present (the
    /// compositor takes the window's pixels at a blank and shows them at the next).
    fn presented(&mut self, report: &Presented) {
        let Some((frame, tick)) = self.presenting else { return };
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
            .map_or_else(|| self.media_time_now(now), |clock| clock.media_time_now(now))
            .clamp(0, self.duration)
    }

    fn pause_position(&self, now: Instant) -> i64 {
        if self.seeking || self.clock.is_none() {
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
        }
        EditPlayback::Schedule
    }

    fn toggle(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.worker.is_none() {
            return;
        }
        self.play = !self.play;
        if !self.play {
            if !self.seeking {
                self.position = self.pause_position(cx.now());
            }
            self.stop_clock(cx, true);
        } else {
            // From outside the kept range (before the in point, or at the out point where a
            // play stopped) playback starts at the in point. From inside, it goes on from
            // where it is.
            let kept = self.kept();
            let inside = kept.contains(self.position);
            if !inside || self.error.is_some() {
                self.seek(cx, if inside { self.position } else { kept.start });
            } else {
                self.start_clock(cx);
            }
        }
        cx.request_redraw_all();
    }

    fn stop_clock(&mut self, cx: &mut Cx<'_, Msg>, fade: bool) {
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
        cx.cancel_timer(PRESENT);
    }

    fn start_clock(&mut self, cx: &mut Cx<'_, Msg>) {
        if !self.play || self.seeking || self.slider.dragging() || self.displayed.is_none() {
            return;
        }
        if self.clock.is_none() {
            // With sound the first picture is held until the device's first reading
            // (`sync_clock`), so the picture does not run ahead while the device starts.
            let hold = if self.sound.is_some() { HOLD } else { Duration::ZERO };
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
            && !self.ended
            && let Some(worker) = &self.worker
        {
            self.outstanding += worker.prefetch(QUEUE_DEPTH.saturating_sub(self.queue.len() + self.outstanding));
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
        let shown = self
            .clock
            .map_or(self.position, |clock| clock.shown(now + self.half_refresh()));
        // Nothing at or after the out point is shown.
        let wanted = shown.min(end.saturating_sub(1));
        if let Some(frame) = latest_due(&mut self.queue, wanted, |frame| frame.pts) {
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
        // The stop is when the out point is heard, not `lead` before it.
        let end = self.kept().end;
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

    fn close_workers(&mut self) -> Instant {
        *self.close_deadline.get_or_insert_with(|| {
            let deadline = Instant::now() + PREVIEW_CLOSE_WAIT;
            if let Some(sound) = &self.sound {
                sound.close();
            }
            if let Some(worker) = &self.worker {
                worker.close();
            }
            deadline
        })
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
    fn playback_failed(&mut self, cx: &mut Cx<'_, Msg>, failure: Failure) {
        if !matches!(self.state, State::Ready(_)) {
            return;
        }
        let transport = &mut self.transport;
        match failure {
            Failure::Cancelled => return,
            Failure::DecoderMissing(error) if transport.displayed.is_none() => {
                let State::Ready(clip) = std::mem::replace(&mut self.state, State::Loading) else {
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
        transport.pending_seek = None;
        transport.outstanding = 0;
        transport.queue.clear();
        transport.stop_clock(cx, false);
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
        let redraw = match (reply.action, reply.result) {
            (_, Err(error)) => {
                self.playback_failed(cx, error);
                true
            }
            (Action::Seek(_), Ok(frame)) => {
                // The kept range or play state may have changed while decoding.
                let target = transport.seek_target(transport.position);
                if target != transport.position {
                    let target = transport.pending_seek.unwrap_or(target);
                    transport.seek(cx, target);
                    return;
                }
                if let Some(frame) = frame.filter(|frame| !transport.play || frame.pts < transport.kept().end) {
                    transport.show(frame);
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
            (Action::Reconvert(id), Ok(frame)) => {
                // Another picture may have replaced the one this was asked for.
                let shown = transport
                    .displayed
                    .as_ref()
                    .is_some_and(|displayed| displayed.id == id);
                if let (true, Some(frame)) = (shown, frame) {
                    transport.show(frame);
                }
                shown
            }
        };
        if redraw {
            if seeked {
                // The first picture is up: now the strip of frames may be made.
                self.layout_thumbs(cx);
            }
            cx.request_redraw_all();
        }
    }

    fn layout_thumbs(&mut self, cx: &mut Cx<'_, Msg>) {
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
        let (path, movie, proxy) = (clip.path.clone(), Arc::clone(&clip.movie), cx.proxy());
        self.thumbs.layout(
            strip_rect(w, h).w,
            aspect,
            cx.scale(),
            clip.duration,
            self.transport.play,
            || track.map(strip::key_times).unwrap_or_default(),
            || {
                Worker::start(path, movie, move |reply| {
                    proxy.send(Msg::Thumb(reply));
                })
            },
        );
    }

    /// The strip's tiles go on once nothing is playing.
    fn kick_thumbs(&mut self) {
        self.thumbs.kick(self.transport.play);
    }

    fn start_saver(&mut self, cx: &mut Cx<'_, Msg>, quarantine: bool) {
        let Some(dir) = self.cuts_dir.clone() else { return };
        let proxy = cx.proxy();
        match Saver::start(dir, quarantine, move |result| {
            proxy.send(Msg::Saved(result.map_err(|e| e.to_string())));
        }) {
            Ok(saver) => self.saver = Some(saver),
            Err(e) => self.save_error = Some(format!("The trim cannot be saved: {e}")),
        }
    }

    /// Writes the trim. When `cuts.txt` could not be read at opening, it is read again first:
    /// a file that turns out to be fine is loaded instead of being written over.
    fn save_trim(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.unreadable
            && let Some(dir) = self.cuts_dir.clone()
        {
            match trim::load(&dir) {
                Cuts::Unreadable(why) => {
                    self.save_error = Some(format!("cuts.txt still cannot be read ({why}); the trim is not saved."));
                    return;
                }
                Cuts::Range(range) => {
                    self.unreadable = false;
                    self.transport.trim = Trim::new(self.transport.duration, Some(range));
                    self.note = Some("cuts.txt can be read now and was loaded; your last edit was dropped.".into());
                    self.save_error = None;
                    self.start_saver(cx, false);
                    return;
                }
                found => {
                    self.unreadable = false;
                    self.save_error = None;
                    self.start_saver(cx, matches!(found, Cuts::Corrupt(_)));
                }
            }
        }
        if let Some(saver) = &self.saver {
            saver.save(self.transport.trim.saved());
        }
    }

    /// Saves the new range and updates any active preview.
    fn edited(&mut self, cx: &mut Cx<'_, Msg>) {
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
        let Some(frames) = frames_of(&self.state) else { return };
        let raw = self.transport.current_pts();
        // A seek on its way is not necessarily on a picture: snap to the one at or before.
        let at = frames.floor(raw).unwrap_or(raw);
        let changed = match handle {
            Handle::Start => self.transport.trim.set_in(frames.in_edge(at)),
            // The picture on screen stays in: the range ends where it stops being shown.
            Handle::End => self.transport.trim.set_out(frames.frame_end(at)),
        };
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
        let Some(frames) = frames_of(&self.state) else { return };
        let raw = self.transport.current_pts();
        let at = frames.floor(raw).unwrap_or(raw);
        let target = if forward { frames.next(at) } else { frames.previous(at) };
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
        let near = |hx: f32| (x - hx).abs() <= HANDLE_GRAB && y >= strip.y - 6. && y <= strip.bottom() + 6.;
        let handle = match (near(start), near(end)) {
            (true, true) => Some(if x <= start { Handle::Start } else { Handle::End }),
            (true, false) => Some(Handle::Start),
            (false, true) => Some(Handle::End),
            _ => None,
        };
        if let Some(handle) = handle {
            if self.transport.play {
                self.transport.toggle(cx);
            }
            self.transport.trim.begin_drag();
            self.grab = Some(handle);
            self.drag_handle(cx, strip, x);
        } else if strip.contains(x, y) {
            self.transport.slider.press(timeline, x, timeline.cy());
            self.transport.seek_thumb(cx);
        }
    }

    /// The handle follows the pointer, snapped to a picture, and the preview shows the
    /// picture it would keep.
    fn drag_handle(&mut self, cx: &mut Cx<'_, Msg>, strip: Rect, x: f32) {
        let Some(handle) = self.grab else { return };
        let Some(frames) = frames_of(&self.state) else { return };
        let fraction = f64::from(((x - strip.x) / strip.w.max(1.)).clamp(0., 1.));
        let t = (fraction * self.transport.duration as f64) as i64;
        let range = self.transport.trim.range();
        // The range keeps at least one picture, and the handle previews the picture it ends
        // up on, not the one under the pointer when it is held back.
        let (edge, limit) = match handle {
            Handle::Start => (
                frames.nearest(t).map_or(t, |p| frames.in_edge(p)),
                frames.latest_in(range.end),
            ),
            Handle::End => (
                frames.floor(t).map_or(t, |p| frames.frame_end(p)),
                frames.earliest_out(range.start),
            ),
        };
        self.transport.trim.drag(handle, edge, limit);
        let range = self.transport.trim.range();
        let shown = match handle {
            Handle::Start => range.start,
            Handle::End => frames.floor(range.end - 1).unwrap_or(range.end),
        };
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

fn guarded_load(f: impl FnOnce() -> State) -> State {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|_| {
        State::Error("The recording could not be opened because the indexing worker failed.".into())
    })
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
    fn new(id: CaptureId, root: io::Result<PathBuf>, dark: bool) -> Self {
        Self {
            id,
            root,
            state: State::Loading,
            cancel: Arc::new(AtomicBool::new(false)),
            pal: if dark { DARK } else { LIGHT },
            hover: None,
            pressed: None,
            worker: None,
            transport: Transport::default(),
            thumbs: strip::Thumbs::default(),
            saver: None,
            grab: None,
            note: None,
            save_error: None,
            cuts_dir: None,
            unreadable: false,
        }
    }

    fn close(&mut self, cx: &mut Cx<'_, Msg>) {
        self.transport.close_workers();
        self.thumbs.close();
        self.cancel.store(true, Ordering::Relaxed);
        cx.hide_window();
        cx.exit();
    }

    fn on_event(&mut self, cx: &mut Cx<'_, Msg>, event: Event) {
        let (w, h) = cx.size();
        let (play, timeline, _) = transport_rects(w, h);
        let ready = matches!(self.state, State::Ready(_));
        match event {
            Event::Resize { .. } | Event::Scale(_) if ready => {
                self.transport.dimensions(cx);
                self.layout_thumbs(cx);
            }
            Event::Theme { dark } => {
                self.pal = if dark { DARK } else { LIGHT };
                cx.set_dark(dark);
                cx.set_backdrop(Backdrop::Mica, &self.pal);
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
                } else if ready && export_rect(w).contains(x, y) {
                    self.note = Some("Export comes in the next version.".into());
                    cx.request_redraw_all();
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
                            WinButton::Close => self.close(cx),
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
                    self.transport.start_clock(cx);
                    cx.request_redraw_all();
                }
            }
            Event::CloseRequested => self.close(cx),
            Event::Key(k)
                if k.name == Some(KeyName::Escape)
                    || (k.name == Some(KeyName::Char('w'))
                        && k.mods.ctrl
                        && !k.mods.shift
                        && !k.mods.alt) =>
            {
                self.close(cx)
            }
            Event::Key(k)
                if ready
                    && !k.repeat
                    && k.name == Some(KeyName::Space)
                    && !k.mods.ctrl
                    && !k.mods.alt =>
            {
                self.transport.toggle(cx)
            }
            Event::Key(k) if ready && !k.mods.alt => {
                let plain = !k.mods.ctrl && !k.mods.shift;
                // A handle in hand is not disturbed by the keyboard.
                let free = self.grab.is_none();
                match k.name {
                    Some(KeyName::Char('i')) if plain && !k.repeat && free => self.mark(cx, Handle::Start),
                    Some(KeyName::Char('o')) if plain && !k.repeat && free => self.mark(cx, Handle::End),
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
        cx.set_backdrop(Backdrop::Mica, &self.pal);
        let proxy = cx.proxy();
        let id = self.id;
        let root = self
            .root
            .as_ref()
            .map(Clone::clone)
            .map_err(|e| e.to_string());
        let cancel = Arc::clone(&self.cancel);
        self.worker = Some(std::thread::spawn(move || {
            let state = guarded_load(|| match root {
                Ok(root) => load(&root, id, cancel),
                Err(e) => State::Error(format!("Cannot open the library: {e}")),
            });
            proxy.send(Msg::Loaded(state));
        }));
    }
    fn message(&mut self, cx: &mut Cx<'_, Msg>, msg: Msg) {
        let state = match msg {
            Msg::Loaded(state) => state,
            Msg::Preview(reply) => {
                self.receive_preview(cx, reply);
                self.kick_thumbs();
                return;
            }
            Msg::Thumb(reply) => {
                if self.thumbs.receive(reply, self.transport.play) {
                    let (w, h) = cx.size();
                    cx.request_redraw(strip_rect(w, h));
                }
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
            Msg::Saved(result) => {
                self.save_error = result.err().map(|e| format!("The trim could not be saved: {e}"));
                if self.save_error.is_none() {
                    self.note = None;
                }
                cx.request_redraw_all();
                return;
            }
        };
        if matches!(state, State::Screenshot) {
            eprintln!("screenshot editor not built yet");
            self.close(cx);
            return;
        }
        self.state = state;
        if let State::Ready(clip) = &self.state {
            cx.set_title(&format!("{} - mdcap", clip.title));
            self.transport.duration = clip.duration;
            let saved = match &clip.cuts {
                Cuts::Range(range) => Some(*range),
                _ => None,
            };
            self.transport.trim = Trim::new(clip.duration, saved);
            // The first picture is the in point.
            self.transport.position = self.transport.trim.range().start;
            self.cuts_dir = clip.path.parent().map(Path::to_path_buf);
            let cuts = clip.cuts.clone();
            match &cuts {
                Cuts::Corrupt(why) => {
                    self.note = Some(format!("cuts.txt could not be understood ({why}); the whole clip is shown."));
                    self.start_saver(cx, true);
                }
                Cuts::Unreadable(why) => {
                    // The file may be fine: nothing is written until it can be read.
                    self.note = Some(format!("cuts.txt could not be read ({why}); edits are not saved until it can."));
                    self.unreadable = true;
                }
                _ => self.start_saver(cx, false),
            }
            let State::Ready(clip) = &self.state else {
                return;
            };
            let proxy = cx.proxy();
            match Worker::start(clip.path.clone(), Arc::clone(&clip.movie), move |reply| {
                proxy.send(Msg::Preview(reply));
            }) {
                Ok(worker) => {
                    self.transport.worker = Some(worker);
                    let proxy = cx.proxy();
                    match Sound::start(
                        clip.path.clone(),
                        Arc::clone(&clip.movie),
                        move |generation, result| {
                            proxy.send(Msg::SoundStatus(generation, result));
                        },
                    ) {
                        Ok(sound) => self.transport.sound = sound,
                        Err(error) => self.transport.sound_error = Some(format!("Preview sound unavailable. {error}")),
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
        if name == PRESENT {
            self.transport.refresh(cx);
            self.kick_thumbs();
        }
    }
    fn event(&mut self, cx: &mut Cx<'_, Msg>, event: Event) {
        self.on_event(cx, event);
        // Playing may have stopped: the strip's tiles go on.
        self.kick_thumbs();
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
            // R25 adds the export; until then the button stands here, disabled.
            let export = export_rect(w);
            p.frame(export, 6., pal.bar, pal.line);
            p.text_center(Face::Semibold, 12., export, "Export", pal.faint);
        }
        let preview = preview_rect(w, h);
        draw_preview(
            p,
            &pal,
            preview,
            &self.state,
            self.transport.displayed.as_ref(),
        );
        if let Some(error) = self
            .transport
            .error
            .as_ref()
            .or(self.transport.sound_error.as_ref())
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
            return;
        }
        let at = |t: i64| strip.x + strip.w * (t as f64 / transport.duration as f64) as f32;
        p.fill(strip, pal.page);
        let tiles = self.thumbs.tiles();
        let clip = p.clip(strip);
        if !tiles.is_empty() {
            let cell = strip.w / tiles.len() as f32;
            for (i, tile) in tiles.iter().enumerate() {
                let (Some(picture), cell) = (tile, Rect::new(strip.x + i as f32 * cell, strip.y, cell, strip.h)) else {
                    continue;
                };
                let (x, y, right, bottom) = p.dev_rect(cell);
                let (pw, ph) = (picture.width as i32, picture.height as i32);
                let inner = p.clip(cell);
                p.blit(picture, 0, ph, x + (right - x - pw) / 2, y + (bottom - y - ph) / 2);
                p.restore(inner);
            }
        }
        let kept = transport.kept();
        let (start, end) = (at(kept.start), at(kept.end));
        // What is trimmed away is dimmed.
        for cut in [Rect::new(strip.x, strip.y, start - strip.x, strip.h), Rect::new(end, strip.y, strip.right() - end, strip.h)] {
            if cut.w > 0. {
                p.fill_a(cut, pal.pane, 0.78);
            }
        }
        p.restore(clip);
        p.fill(Rect::new(start, strip.y - 2., (end - start).max(0.), 2.), pal.accent);
        p.fill(Rect::new(start, strip.bottom(), (end - start).max(0.), 2.), pal.accent);
        for x in [start, end] {
            let handle = Rect::new(x - HANDLE_W / 2., strip.y - 4., HANDLE_W, strip.h + 8.);
            p.rbox(handle, 3., pal.accent);
            p.rbox(Rect::new(handle.cx() - 1., handle.cy() - 8., 2., 16.), 1., pal.on_accent);
        }
        let head = transport
            .displayed
            .as_ref()
            .map_or(transport.position, |frame| frame.pts);
        p.fill(Rect::new(at(head) - 1., strip.y - 6., 2., strip.h + 12.), pal.text);
        let line = if let Some(error) = &self.save_error {
            error.clone()
        } else if let Some(note) = &self.note {
            note.clone()
        } else {
            format!(
                "Keep {:.3} to {:.3} s ({:.3} s)      I and O set the in and out points      Left and Right step a picture      Ctrl+Z undoes, Ctrl+Y redoes",
                kept.start as f64 / TICKS_PER_SECOND,
                kept.end as f64 / TICKS_PER_SECOND,
                (kept.end - kept.start) as f64 / TICKS_PER_SECOND,
            )
        };
        let warn = self.save_error.is_some() || self.note.is_some();
        p.text(
            Face::Ui,
            12.,
            strip.x - slider::THUMB / 2.,
            h - 14.,
            &line,
            if warn { pal.warn } else { pal.muted },
            (strip.w + slider::THUMB).max(0.),
        );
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
    Rect::new(24., top + 24., (w - 48.).max(0.), (h - top - BOTTOM).max(0.))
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
        State::Loading => ("Opening recording".to_string(), String::new()),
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
        let deadline = self.transport.close_workers();
        self.thumbs.close();
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(mut sound) = self.transport.sound.take() {
            sound.finish(deadline);
        }
        if let Some(mut worker) = self.transport.worker.take() {
            worker.finish(deadline);
        }
        self.thumbs.finish(deadline);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
fn is_screenshot(root: &Path, id: CaptureId) -> bool {
    matches!(mdcap_library::capture_by_id(root, id), Ok(Some(c)) if c.kind == CaptureKind::Screenshot)
}
pub fn run(args: Vec<OsString>) -> i32 {
    let [flag, id] = args.as_slice() else {
        return mdcap_proto::exit::BAD_ARGUMENTS;
    };
    let Some(id) = id.to_str().and_then(CaptureId::parse) else {
        return mdcap_proto::exit::BAD_ARGUMENTS;
    };
    if flag != "--open" {
        return mdcap_proto::exit::BAD_ARGUMENTS;
    }
    let root = mdcap_library::default_root();
    if root.as_ref().is_ok_and(|root| is_screenshot(root, id)) {
        eprintln!("screenshot editor not built yet");
        return mdcap_proto::exit::OK;
    }
    let dark = platform::system_is_dark();
    let shell = Shell::new(id, root, dark);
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
pub(crate) mod tests {
    use super::*;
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
                eprintln!("Media Foundation {:?} for {size:?}", first.backend);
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
            if firsts.len() == 2 {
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
                assert!(matches!(seek(0), Err(Failure::Playback(_))));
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
        assert!((1439..=1440).contains(&wakes), "{wakes} wakes in ten seconds");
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
            composition_grid(start, Some(period + Duration::from_micros(400)), Some((blank, period))),
            (blank, period)
        );
        // The compositor times another monitor: the monitor's rate, counted from now.
        let slow = Duration::from_nanos(16_666_667);
        assert_eq!(composition_grid(start, Some(slow), Some((blank, period))), (start, slow));
        // No monitor and no compositor.
        assert_eq!(composition_grid(start, None, None), (start, DEFAULT_REFRESH));
        assert_eq!(
            composition_grid(start, None, Some((blank, Duration::ZERO))),
            (start, DEFAULT_REFRESH)
        );
        // No monitor: the compositor's own grid.
        assert_eq!(composition_grid(start, None, Some((blank, period))), (blank, period));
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
        transport.sound.as_ref().unwrap().publish_current(PreviewClock {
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
        let position = PreviewClock { started: now, pts: 7_500_000, lead: 2 * DEFAULT_REFRESH };
        let mut transport = Transport {
            clock: Some(PreviewClock { pts: 8_000_000, ..position }),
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
        let clock = PreviewClock { started: now, pts: 1_000_000, lead: 2 * DEFAULT_REFRESH };
        let mut transport = Transport {
            clock: Some(clock),
            sound: Some(Sound::detached()),
            ..Default::default()
        };
        let behind = PreviewClock { pts: 900_000, ..clock };
        transport.sound.as_ref().unwrap().publish_current(behind);
        transport.sync_clock(now);
        let corrected = transport.clock.unwrap();
        assert_eq!(corrected.started, now + Duration::from_micros(2500));
        transport.sync_clock(now + Duration::from_millis(1));
        assert_eq!(transport.clock, Some(corrected));
        let later = now + Duration::from_millis(1);
        transport.sound.as_ref().unwrap().publish_current(PreviewClock {
            started: later, pts: 905_000, ..behind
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
        let mut transport = Transport { cadence: Some(cadence), ..Default::default() };
        assert_eq!(next_tick(now, cadence, due - transport.half_refresh()), now + 2 * DEFAULT_REFRESH);
        transport.sound = Some(Sound::detached());
        assert_eq!(next_tick(now, cadence, due - transport.half_refresh()), now + DEFAULT_REFRESH);
    }

    #[test]
    fn playing_scrubs_stay_inside_the_kept_range() {
        let mut transport = Transport {
            duration: 1_000_000,
            trim: Trim::new(1_000_000, Some(Range { start: 200_000, end: 700_000 })),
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
        let mut transport = Transport { sound: Some(Sound::detached()), ..Default::default() };
        let sound = transport.sound.as_ref().unwrap();
        let clock = PreviewClock { started: Instant::now(), pts: 0, lead: Duration::ZERO };
        sound.play(clock, transport.kept());
        assert!(transport.sound_status(Some(1), Err("Endpoint disconnected".into())));
        assert!(transport.sound_error.as_ref().unwrap().contains("Endpoint disconnected"));
        transport.sound.as_ref().unwrap().pause(false);
        assert!(!transport.sound_status(Some(1), Ok(())));
        assert!(transport.sound_error.is_some());
        transport.sound.as_ref().unwrap().play(clock, transport.kept());
        assert!(transport.sound_status(Some(3), Ok(())));
        assert!(transport.sound_error.is_none());
    }

    #[test]
    fn the_lead_is_measured_from_the_refresh_to_the_blank_after_the_compositor_takes_it() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        let cadence = grid(start, ms(16));
        // Drawn at 1 ms, presented by 5 ms: taken at the 16 ms blank, seen at 32 ms.
        assert_eq!(measure_lead(None, cadence, start + ms(1), start + ms(5)), ms(31));
        // Later readings move it a quarter of the way.
        assert_eq!(measure_lead(Some(ms(31)), cadence, start + ms(17), start + ms(21)), ms(31));
        assert_eq!(measure_lead(Some(ms(31)), cadence, start + ms(1), start + ms(17)), ms(35));
        // A stalled present is capped.
        assert_eq!(measure_lead(None, cadence, start, start + ms(500)), MAX_LEAD);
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
        let status = std::process::Command::new(env!("CARGO"))
            .args(["test", "--locked", "--test", "preview_sound_live", "--", "--run-live-r24"])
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
            let Some(frame) = &transport.displayed else { return };
            if !transport.play {
                transport.toggle(cx);
                return;
            }
            let Some(cadence) = transport.cadence else { return };
            let (w, h) = (frame.picture.width, frame.picture.height);
            let white = frame.picture.pixels.as_chunks::<4>().0[(h / 2 * w + w / 2) as usize][1] > 200;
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
        if delta < 0 { device.started - span } else { device.started + span }
    }

    fn elapsed_ms(shown: Instant, heard: Instant) -> f64 {
        if shown >= heard {
            shown.duration_since(heard).as_secs_f64() * 1000.0
        } else {
            -heard.duration_since(shown).as_secs_f64() * 1000.0
        }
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
                    let time = packet.qpc.map(|start| start + i as u64 * 10_000_000 / u64::from(rate));
                    mix.push(((left + right) / 2.0, time));
                }
            }
        }
        let width = (rate / 500) as usize;
        let template: Vec<_> = (0..width).map(|i| {
            let phase = std::f32::consts::TAU * i as f32 / rate as f32;
            let (s1, c1) = (phase * 4700.).sin_cos();
            let (s2, c2) = (phase * 6100.).sin_cos();
            [s1, c1, s2, c2]
        }).collect();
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
                let ticks = window[width / 2].1.expect("the loopback click needs a timestamp");
                let span = Duration::from_nanos(ticks.abs_diff(qpc) * 100);
                clicks.push(if ticks < qpc { anchor - span } else { anchor + span });
                next = first + (rate / 100) as usize;
            }
        }
        clicks
    }

    #[test]
    fn a_device_clock_can_date_a_click_before_its_reading() {
        let now = Instant::now();
        let device = PreviewClock { started: now, pts: 1_000_000, lead: Duration::ZERO };
        assert_eq!(device_time_at(device, 850_000), now - Duration::from_millis(15));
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
            shell: Shell::new(id, Ok(fixture.0.clone()), false),
            run: 0,
            result: Arc::clone(&result),
        };
        let output = Loopback::start(Source::System).unwrap().unwrap();
        let ring = output.ring();
        let rate = output.sample_rate();
        host::run(Config::new("mdcap preview sync test").size(640., 480.).dark(false), app).unwrap();
        let counters = output.stop().unwrap();
        assert_eq!(counters.dropped_frames, 0);
        let result = result.lock().unwrap();
        let mut render_offsets = Vec::new();
        let ms = |d: i64| d as f64 / 10_000.0;
        for (i, run) in result.runs.iter().enumerate() {
            let n = i as u64 + 1;
            let clicks = click_onsets(&result.written, n, 48_000);
            eprintln!("run {n}: {} submitted clicks, {} presented flashes, {} clock readings",
                clicks.len(), run.flashes.len(), run.clocks.len());
            assert_eq!(run.flashes.len(), 2, "two flashed pictures reached the window");
            assert_eq!(clicks.len(), run.flashes.len(), "one submitted click per flash");
            for (&click, &(flash, shown)) in clicks.iter().zip(&run.flashes) {
                assert!((click - flash).abs() <= 10_000, "content offset {} ms", ms(click - flash));
                let device = *run.clocks.iter().min_by_key(|c| c.pts.abs_diff(click))
                    .expect("the device clock never took over");
                render_offsets.push(elapsed_ms(shown, device_time_at(device, click)));
            }
        }
        assert!(result.completed, "the editor hit the test deadline");
        let second = result.written.iter().find(|write| write.run == 2).unwrap();
        assert_eq!(second.queued_before, Some(0), "stale PCM was queued after the seek");
        assert_eq!(second.start, 22_000_000);
        assert!(result.written.iter().skip_while(|write| write.run != 2)
            .all(|write| write.run == 2 && write.start == second.start));

        // Check the output independently of the submitted-PCM instrumentation.
        let actual_clicks = loopback_clicks(ring.take(), rate);
        assert_eq!(actual_clicks.len(), 4, "the endpoint should play exactly four clicks across the seek");
        let loopback_offsets: Vec<_> = result.runs.iter().flat_map(|run| &run.flashes)
            .zip(actual_clicks).map(|(&(_, shown), heard)| elapsed_ms(shown, heard)).collect();
        let worst = render_offsets.iter().chain(&loopback_offsets).fold(0f64, |m, o| m.max(o.abs()));
        eprintln!("A/V offsets (ms): render clock {render_offsets:.2?}, endpoint loopback {loopback_offsets:.2?}; worst {worst:.2} ms");
        eprintln!("Seek check: zero queued PCM on restart and no extra click in endpoint loopback");
        assert!(worst <= 20.0, "A/V offset {worst:.2} ms");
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
    fn ready(f: &Fixture, id: CaptureId) -> Clip {
        match load(&f.0, id, Arc::new(AtomicBool::new(false))) {
            State::Ready(clip) => clip,
            _ => panic!("the recording did not open"),
        }
    }

    #[test]
    fn a_trimmed_recording_reopens_with_the_same_range_and_the_source_is_untouched() {
        let f = Fixture::new();
        let id = CaptureId::new(7, 0);
        let source: &[u8] =
            include_bytes!("../../mdcap-mux/tests/fixtures/no-pause-56930bc.progressive.mp4");
        f.add(id, source);
        let clip = ready(&f, id);
        assert_eq!(clip.cuts, Cuts::None);
        let dir = clip.path.parent().unwrap().to_path_buf();
        let frames = Frames::new(clip.movie.video().unwrap(), clip.duration);
        // Trim by key: in at the second picture, out after the third.
        let mut trim = Trim::new(clip.duration, None);
        let first = frames.next(frames.nearest(0).unwrap()).unwrap();
        let last = frames.next(first).unwrap();
        assert!(trim.set_in(first));
        assert!(trim.set_out(frames.frame_end(last)));
        let wanted = trim.range();
        let saver = Saver::start(dir.clone(), false, |result| assert!(result.is_ok())).unwrap();
        saver.save(trim.saved());
        // Undo and redo the same edit: the file follows each.
        assert!(trim.undo());
        saver.save(trim.saved());
        assert!(trim.set_out(frames.frame_end(last)));
        saver.save(trim.saved());
        drop(saver);
        // Close and reopen.
        drop(clip);
        let reopened = ready(&f, id);
        let Cuts::Range(saved) = reopened.cuts.clone() else {
            panic!("no trim was read back: {:?}", reopened.cuts);
        };
        assert_eq!(saved, wanted);
        assert_eq!(Trim::new(reopened.duration, Some(saved)).range(), wanted);
        assert_eq!(fs::read(&reopened.path).unwrap(), source, "the source file is never modified");
        // Playback of the kept range: it starts at the in point, from outside it, and
        // does not begin at the end of one.
        let kept = Trim::new(reopened.duration, Some(saved)).range();
        assert!(kept.contains(kept.start) && !kept.contains(kept.end));
        // A corrupt file opens as the whole clip, with the reason.
        fs::write(dir.join(trim::FILE_NAME), "not a trim").unwrap();
        assert!(matches!(ready(&f, id).cuts, Cuts::Corrupt(_)));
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
    fn closing_joins_the_index_worker() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let finished = Arc::new(AtomicBool::new(false));
        let done = finished.clone();
        let worker = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            done.store(true, Ordering::SeqCst);
        });
        let shell = Shell {
            id: CaptureId::new(0, 0),
            root: Ok(PathBuf::new()),
            cancel: Arc::new(AtomicBool::new(false)),
            state: State::Loading,
            pal: LIGHT,
            hover: None,
            pressed: None,
            worker: Some(worker),
            transport: Transport::default(),
            thumbs: strip::Thumbs::default(),
            saver: None,
            grab: None,
            note: None,
            save_error: None,
            cuts_dir: None,
            unreadable: false,
        };
        drop(shell);
        assert!(finished.load(Ordering::SeqCst));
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
        assert!(is_screenshot(&f.0, shot));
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
        let worker_cancel = cancel.clone();
        let worker = std::thread::spawn(move || {
            let mut reader = CancelReader {
                inner: std::io::Cursor::new(vec![0; 64]),
                cancel: worker_cancel,
            };
            while reader.seek(SeekFrom::Start(0)).is_ok() {
                std::thread::yield_now();
            }
        });
        let shell = Shell {
            id: CaptureId::new(0, 0),
            root: Ok(PathBuf::new()),
            state: State::Loading,
            pal: LIGHT,
            hover: None,
            pressed: None,
            cancel: cancel.clone(),
            worker: Some(worker),
            transport: Transport::default(),
            thumbs: strip::Thumbs::default(),
            saver: None,
            grab: None,
            note: None,
            save_error: None,
            cuts_dir: None,
            unreadable: false,
        };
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
    }
    #[test]
    fn failed_fragment_retry_keeps_the_original_format_error() {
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
        let expected =
            mdcap_mux::reader::read_index(&mut std::io::Cursor::new(b"not an mp4")).unwrap_err();
        let actual = match read_movie(&mut file) {
            Err(e) => e,
            Ok(_) => panic!("expected failure"),
        };
        assert_eq!(actual.to_string(), expected.to_string());
        assert_eq!(actual.kind(), expected.kind());
        assert_eq!(file.seeks, 3);
    }
}
