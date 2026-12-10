//! One decoder worker per window, with bounded decode credits and retained pictures.

use mdcap_media::decoder::{
    Backend, Converter, Crop, DecodeError, Decoded, Decoder, Factory, Packet, PictureError,
};
#[cfg(test)]
use mdcap_media::decoder::PicturePath;
use mdcap_mux::{
    avc::DecoderConfig,
    entry::visual_aperture,
    movie::{Movie, Sample, Track, to_100ns},
    reader::read_sample,
};
use mdshared_text::bitmap::Bitmap;
use std::{
    collections::VecDeque,
    fs::File,
    io,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// How many pictures the interface may hold, queued and not yet answered by the worker
/// together. Three keeps the worker a refresh or two ahead of the clock without holding
/// many decoder surfaces.
pub(super) const QUEUE_DEPTH: usize = 3;

/// The preview's time base while a recording plays: the recording timestamp that was
/// heard (or, without sound, on screen) when the monotonic clock read `started`.
/// Timestamps are in 100 ns units, as in the file. While it runs the clock does not go
/// backwards, except once at the start of a play with sound, by the device's start-up
/// delay (see below): a picture that arrives late is dropped, and the time it should have
/// had is kept.
///
/// # Sound drives this clock (R24)
///
/// There is one clock, not one for the picture and one for the sound:
///
/// 1. **The audio device is the master.** While sound plays, the sound worker
///    (`ui/sound.rs`) reads `IAudioClock::GetPosition` on its render stream, with the
///    counter reading that comes with it, and publishes the mapping as a `PreviewClock`
///    at each of the engine's periods. The interface adopts the newest at each refresh
///    (`Transport::sync_clock`), so what is shown cannot drift from what is heard. Until
///    the device has begun to play (its position still 0), and whenever there is no
///    sound, no device or the device failed, the interface keeps its own mapping, started
///    from [`Instant`] at play or continued from the last one the device gave: that is
///    the silent clock R22 used.
/// 2. **Video leads by the present latency.** A picture drawn at a tick reaches the
///    screen some blanks later. With sound, [`due`](PreviewClock::due) is `lead` *before*
///    the time the clock reads a picture's timestamp, and [`shown`](PreviewClock::shown)
///    is the timestamp that should be on screen for a picture drawn now. The interface
///    measures `lead` from the host's `Presented` reports on the compositor's blank grid
///    (`Transport::presented`). Without sound it is zero: the picture is its own
///    reference, and clips without sound play exactly as in R22.
/// 3. **One publication point.** The worker learns the clock only through
///    [`Worker::set_clock`], which the interface calls from `Transport::schedule` when the
///    clock starts, is re-anchored by the device, the monitor changes, or the clock
///    stops. "Too late to be worth converting" (`Work::wanted`) and "due now"
///    (`Transport::schedule` in `ui.rs`) therefore read the same mapping.
/// 4. **Seek and pause.** Both stop the clock, drop queued pictures by generation, and
///    start a new sound generation, which halts and resets the render stream before
///    anything else (`Transport::seek` and `Transport::toggle` through `stop_clock`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PreviewClock {
    pub started: Instant,
    pub pts: i64,
    /// How long a drawn picture takes to reach the screen; zero without sound.
    pub lead: Duration,
}

impl PreviewClock {
    /// The recording timestamp heard at a monotonic instant, including while video falls
    /// behind.
    pub fn media_time_now(self, now: Instant) -> i64 {
        let elapsed = now.saturating_duration_since(self.started).as_nanos() / 100;
        self.pts
            .saturating_add(elapsed.min(i64::MAX as u128) as i64)
    }

    /// The timestamp that should be on screen when a picture drawn at `now` is seen. The
    /// worker's dropping and the interface's choice of picture both read this.
    pub fn shown(self, now: Instant) -> i64 {
        self.media_time_now(now + self.lead)
    }

    /// When the clock reads this timestamp.
    pub fn at(self, pts: i64) -> Instant {
        self.started + Duration::from_nanos((pts.saturating_sub(self.pts).max(0) as u64).saturating_mul(100))
    }

    /// When the picture with this timestamp is due: `lead` before the clock reads it.
    pub fn due(self, pts: i64) -> Instant {
        let at = self.at(pts);
        at.checked_sub(self.lead).unwrap_or(at)
    }

    /// This clock moved toward the device's reading `device` at `now`, keeping its lead.
    /// The time it reads never goes back:
    ///
    /// - While it holds (it starts later than `now`: a play waiting for the device's first
    ///   sound, see `Transport::start_clock`), the device's reading is taken as it is.
    /// - Within [`DEADBAND`] of the device it is left alone, so the device's coarse
    ///   position steps make no judder.
    /// - Up to [`HARD`] off it moves a quarter of the way at each refresh; further off it
    ///   moves all the way at once.
    /// - A move back becomes a hold: the clock stays where it is until the device has
    ///   caught up.
    pub fn follow(self, device: PreviewClock, now: Instant, startup: bool) -> Self {
        let current = self.media_time_now(now);
        let difference = device.media_time_now(now).saturating_sub(current);
        let step = if (startup && self.started > now) || difference.abs() > HARD {
            difference
        } else if difference.abs() <= DEADBAND {
            return self;
        } else {
            difference / 4
        };
        if step >= 0 {
            Self {
                started: now,
                pts: current.saturating_add(step),
                lead: self.lead,
            }
        } else {
            Self {
                started: now + Duration::from_nanos(step.unsigned_abs().saturating_mul(100)),
                pts: current,
                lead: self.lead,
            }
        }
    }
}

/// How far the preview clock may sit from the device's before it moves (3 ms).
pub(super) const DEADBAND: i64 = 30_000;

/// How far off the preview clock moves to the device's at once rather than in steps
/// (20 ms).
pub(super) const HARD: i64 = 200_000;

#[derive(Clone, Copy)]
pub(super) enum Action {
    /// A new generation, at the picture with this timestamp or the one before it.
    Seek(i64),
    /// The next picture. Costs one credit; see [`Worker::prefetch`].
    Next,
    /// The picture with this id again, at the bounds now set. The same generation, so
    /// a seek in flight is neither cancelled nor answered twice.
    Reconvert(u64),
}

#[derive(Clone, Copy)]
struct Request {
    generation: u64,
    action: Action,
    bounds: (u32, u32),
    displayed: Option<u64>,
    restart: bool,
}

#[derive(Debug, Clone)]
pub(super) enum Failure {
    DecoderMissing(String),
    Playback(String),
    Transform(String),
    Cancelled,
}

impl Failure {
    fn playback(error: impl std::fmt::Display) -> Self {
        Self::Playback(error.to_string())
    }

    fn transform(error: impl std::fmt::Display) -> Self {
        Self::Transform(error.to_string())
    }
}

pub(super) struct Frame {
    pub id: u64,
    pub pts: i64,
    /// The bounds this picture was made for; one made for others is not shown after a resize.
    pub bounds: (u32, u32),
    /// Which way the pixels were made: the video processor or the processor. The editor
    /// does not branch on it; the release measurement reports it.
    #[cfg(test)]
    pub path: PicturePath,
    pub picture: Bitmap,
    recycle: SyncSender<Vec<u8>>,
    #[cfg(test)]
    pub backend: Backend,
    #[cfg(test)]
    pub conversion: Duration,
    #[cfg(test)]
    pub skipped: usize,
}

impl Drop for Frame {
    fn drop(&mut self) {
        let _ = self
            .recycle
            .try_send(std::mem::take(&mut self.picture.pixels));
    }
}

pub(super) struct Reply {
    pub generation: u64,
    pub action: Action,
    pub result: Result<Option<Frame>, Failure>,
}

#[derive(Default)]
struct Work {
    pending: Mutex<Pending>,
    clock: Mutex<Option<(PreviewClock, Duration)>>,
    generation: AtomicU64,
    closed: AtomicBool,
}

#[derive(Default)]
struct Pending {
    seek: Option<i64>,
    reconvert: Option<u64>,
    credits: usize,
    video_done: bool,
    bounds: (u32, u32),
    displayed: Option<u64>,
}

impl Work {
    fn current(&self, generation: u64) -> bool {
        !self.closed.load(Ordering::Acquire)
            && self.generation.load(Ordering::Acquire) == generation
    }

    fn wanted(&self) -> Option<i64> {
        let (clock, refresh) = (*self.clock.lock().unwrap())?;
        // Allow one refresh for conversion and delivery near the playhead.
        Some(
            clock
                .shown(Instant::now())
                .saturating_sub((refresh.as_nanos() / 100) as i64),
        )
    }

    fn take(&self) -> Option<Request> {
        let mut pending = self.pending.lock().unwrap();
        let action = if let Some(pts) = pending.seek.take() {
            Action::Seek(pts)
        } else if let Some(id) = pending.reconvert.take() {
            Action::Reconvert(id)
        } else if pending.credits > 0 {
            pending.credits -= 1;
            Action::Next
        } else {
            return None;
        };
        Some(Request {
            action,
            generation: self.generation.load(Ordering::Acquire),
            bounds: pending.bounds,
            displayed: pending.displayed,
            restart: false,
        })
    }

    fn end_video(&self, generation: u64) {
        let mut pending = self.pending.lock().unwrap();
        if self.current(generation) {
            pending.credits = 0;
            pending.video_done = true;
        }
    }
}

pub(super) struct Worker {
    work: Arc<Work>,
    thread: Option<JoinHandle<()>>,
    ended: Receiver<()>,
}

impl Worker {
    pub fn start(
        path: PathBuf,
        movie: Arc<Movie>,
        deliver: impl Fn(Reply) + Send + 'static,
    ) -> io::Result<Self> {
        Self::start_with_backend(path, movie, None, deliver)
    }

    pub fn start_with_backend(
        path: PathBuf,
        movie: Arc<Movie>,
        backend: Option<Backend>,
        deliver: impl Fn(Reply) + Send + 'static,
    ) -> io::Result<Self> {
        Self::spawn(move |work| {
            let mut preview = Preview::open(path, &movie, backend, || {
                !work.closed.load(Ordering::Acquire)
            });
            serve(
                work,
                |request, current| match &mut preview {
                    Ok(preview) => preview.frame(request, current, || work.wanted()),
                    Err(error) => Err(error.clone()),
                },
                deliver,
            );
        })
    }

    fn spawn(run: impl FnOnce(&Work) + Send + 'static) -> io::Result<Self> {
        let work = Arc::new(Work::default());
        let shared = Arc::clone(&work);
        let (alive, ended) = mpsc::channel::<()>();
        let thread = thread::Builder::new()
            .name("recording-preview".into())
            .spawn(move || {
                let _alive = alive;
                run(&shared);
            })?;
        Ok(Self {
            work,
            thread: Some(thread),
            ended,
        })
    }

    pub fn request(&self, action: Action, bounds: (u32, u32)) {
        let mut pending = self.work.pending.lock().unwrap();
        pending.bounds = bounds;
        match action {
            Action::Seek(pts) => {
                self.work.generation.fetch_add(1, Ordering::AcqRel);
                pending.seek = Some(pts);
                pending.reconvert = None;
                pending.credits = 0;
                pending.video_done = false;
            }
            Action::Reconvert(id) => pending.reconvert = Some(id),
            Action::Next if !pending.video_done => pending.credits = (pending.credits + 1).min(QUEUE_DEPTH),
            Action::Next => return,
        }
        drop(pending);
        self.wake();
    }

    pub fn prefetch(&self, credits: usize) -> usize {
        let mut pending = self.work.pending.lock().unwrap();
        if pending.video_done {
            return 0;
        }
        let admitted = credits.min(QUEUE_DEPTH - pending.credits);
        pending.credits += admitted;
        drop(pending);
        if admitted > 0 {
            self.wake();
        }
        admitted
    }

    pub fn set_bounds(&self, bounds: (u32, u32)) {
        self.work.pending.lock().unwrap().bounds = bounds;
    }

    pub fn displayed(&self, id: u64) {
        self.work.pending.lock().unwrap().displayed = Some(id);
    }

    fn wake(&self) {
        if let Some(worker) = &self.thread {
            worker.thread().unpark();
        }
    }

    pub fn set_clock(&self, clock: Option<(PreviewClock, Duration)>) {
        *self.work.clock.lock().unwrap() = clock;
    }

    pub fn is_current(&self, reply: &Reply) -> bool {
        self.work.current(reply.generation)
    }

    pub fn close(&self) {
        self.work.closed.store(true, Ordering::Release);
        self.wake();
    }

    pub fn finish(&mut self, deadline: Instant) {
        self.close();
        let Some(thread) = self.thread.take() else { return };
        let _ = self.ended.recv_timeout(deadline.saturating_duration_since(Instant::now()));
        if thread.is_finished() {
            let _ = thread.join();
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.finish(Instant::now() + super::PREVIEW_CLOSE_WAIT);
    }
}

const WORKER_FAILED: &str = "The preview worker failed while decoding a picture.";

fn serve(
    work: &Work,
    mut frame: impl FnMut(Request, &dyn Fn() -> bool) -> Result<Option<Frame>, Failure>,
    deliver: impl Fn(Reply),
) {
    let mut restart = false;
    while !work.closed.load(Ordering::Acquire) {
        let request = work.take();
        let Some(mut request) = request else {
            thread::park();
            continue;
        };
        let current = || work.current(request.generation);
        if current() {
            request.restart = restart;
            let outcome =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| frame(request, &current)));
            restart = outcome.is_err();
            let result = outcome.unwrap_or_else(|_| Err(Failure::playback(WORKER_FAILED)));
            if current() {
                if !matches!(request.action, Action::Reconvert(_)) && !matches!(result, Ok(Some(_))) {
                    work.end_video(request.generation);
                }
                deliver(Reply {
                    generation: request.generation,
                    action: request.action,
                    result,
                });
            }
        }
    }
}

/// On a refresh, only the newest due picture is useful.
pub(super) fn latest_due<T>(
    queue: &mut std::collections::VecDeque<T>,
    wanted: i64,
    pts: impl Fn(&T) -> i64,
) -> Option<T> {
    let mut latest = None;
    while queue.front().is_some_and(|frame| pts(frame) <= wanted) {
        latest = queue.pop_front();
    }
    latest
}

fn too_late(pts: i64, wanted: Option<i64>) -> bool {
    wanted.is_some_and(|wanted| pts < wanted)
}

struct Index<'a> {
    track: &'a Track,
    // One entry per clean point, sharing the sample table with the editor.
    keys: Vec<(i64, usize)>,
    config: DecoderConfig,
    raster: (u32, u32),
    crop: Crop,
}

impl<'a> Index<'a> {
    fn new(track: &'a Track, current: impl Fn() -> bool) -> Result<Self, Failure> {
        if !matches!(track.entry.get(4..8), Some(b"avc1" | b"avc3")) {
            return Err(Failure::DecoderMissing(
                "This recording's video codec is unavailable in the preview.".into(),
            ));
        }
        let config = DecoderConfig::from_entry(&track.entry).map_err(Failure::playback)?;
        let (raster, aperture) = visual_aperture(&track.entry).map_err(Failure::playback)?;
        let crop = Crop {
            x: aperture.x,
            y: aperture.y,
            width: aperture.width,
            height: aperture.height,
        };
        let mut keys = Vec::new();
        for (i, sample) in track.samples.iter().enumerate() {
            if i % 4096 == 0 && !current() {
                return Err(Failure::playback("Preview closed"));
            }
            if sample.key {
                keys.push((pts(sample, track.timescale), i));
            }
        }
        if keys.is_empty() {
            return Err(Failure::playback("Recording has no clean point"));
        }
        keys.sort_unstable();
        Ok(Self {
            track,
            keys,
            config,
            raster,
            crop,
        })
    }

    fn clean_point(&self, target: i64) -> usize {
        self.keys[self
            .keys
            .partition_point(|&(time, _)| time <= target)
            .saturating_sub(1)]
        .1
    }

    fn packet(
        &self,
        file: &mut File,
        cursor: &mut usize,
        first: bool,
    ) -> io::Result<Option<Packet>> {
        let Some(sample) = self.track.samples.get(*cursor) else {
            return Ok(None);
        };
        let bytes = read_sample(file, sample)?;
        if bytes.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Empty H.264 access unit",
            ));
        }
        let mut annex_b = Vec::with_capacity(bytes.len() + self.config.parameter_sets.len());
        if first {
            annex_b.extend_from_slice(&self.config.parameter_sets);
        }
        self.config
            .append_sample(&bytes, &mut annex_b)
            .map_err(io::Error::other)?;
        let ts = self.track.timescale;
        *cursor += 1;
        Ok(Some(Packet {
            annex_b,
            pts: pts(sample, ts),
            dts: to_100ns(sample.time, ts),
            duration: to_100ns(u64::from(sample.duration), ts),
            key: sample.key,
        }))
    }
}

pub(super) fn pts(sample: &Sample, timescale: u32) -> i64 {
    to_100ns(
        sample.time.saturating_add_signed(i64::from(sample.cto)),
        timescale,
    )
}

struct Run {
    lookahead: Option<Decoded>,
    selected: Option<Decoded>,
    decoder: Decoder,
    cursor: usize,
    reset: bool,
    last_picture: Option<i64>,
}

#[derive(Clone)]
struct PictureSource {
    id: u64,
    decoded: Decoded,
    #[cfg(test)]
    backend: Backend,
}

struct Preview<'a> {
    index: Index<'a>,
    file: File,
    factory: Option<Factory>,
    backend: Option<Backend>,
    forced_backend: bool,
    converter: Converter,
    buffers: Receiver<Vec<u8>>,
    recycle: SyncSender<Vec<u8>>,
    generation: u64,
    next_id: u64,
    sent: VecDeque<PictureSource>,
    presented: Option<PictureSource>,
    run: Option<Run>,
}

impl Drop for Preview<'_> {
    fn drop(&mut self) {
        // Retained pictures hold decoder surfaces and the converter holds video
        // processor objects from the decoder's device: both are released while the
        // transform and Media Foundation are still alive. Only then is the decoder
        // shut down. `factory` is a second reference to the same `Factory` and keeps
        // Media Foundation up until after this, at the field drop that follows.
        self.presented = None;
        self.sent.clear();
        self.converter = Converter::default();
        self.run = None;
    }
}

impl<'a> Preview<'a> {
    fn open(
        path: PathBuf,
        movie: &'a Movie,
        backend: Option<Backend>,
        current: impl Fn() -> bool,
    ) -> Result<Self, Failure> {
        let track = movie
            .video()
            .ok_or_else(|| Failure::playback("Recording has no video track"))?;
        let index = Index::new(track, current)?;
        let file = File::open(path).map_err(Failure::playback)?;
        let (recycle, buffers) = mpsc::sync_channel(QUEUE_DEPTH + 1);
        Ok(Self {
            index,
            file,
            factory: None,
            backend,
            forced_backend: backend.is_some(),
            converter: Converter::default(),
            buffers,
            recycle,
            generation: 0,
            next_id: 0,
            sent: VecDeque::new(),
            presented: None,
            run: None,
        })
    }

    fn frame(
        &mut self,
        request: Request,
        current: &dyn Fn() -> bool,
        wanted: impl Fn() -> Option<i64>,
    ) -> Result<Option<Frame>, Failure> {
        self.acknowledge(request.displayed);
        if self.generation != request.generation {
            self.generation = request.generation;
            self.sent.clear();
        }
        if let Action::Reconvert(id) = request.action {
            let Some(source) = self.presented.as_ref().filter(|source| source.id == id).cloned() else {
                return Ok(None);
            };
            return self.render(&source, request.bounds, current, 0);
        }
        if request.restart {
            self.run = None;
        }
        let mut result = self.frame_once(request, current, &wanted);
        if !current() || self.forced_backend || !matches!(result, Err(Failure::Transform(_))) {
            return result;
        }
        let Some(run) = &self.run else { return result };
        let backends: &[_] = match run.decoder.backend() {
            Backend::Dxva => &[Backend::HardwareMft, Backend::Software],
            Backend::HardwareMft => &[Backend::Dxva, Backend::Software],
            Backend::Software => return result,
        };
        let resume = run.last_picture.unwrap_or(0);
        for &backend in backends {
            self.run = None;
            self.backend = Some(backend);
            result = if matches!(request.action, Action::Next) {
                self.select_seek(resume, current).and_then(|()| self.frame_once(request, current, &wanted))
            } else {
                self.frame_once(request, current, &wanted)
            };
            if !current() || !matches!(result, Err(Failure::Transform(_) | Failure::DecoderMissing(_))) {
                break;
            }
        }
        result
    }

    fn acknowledge(&mut self, displayed: Option<u64>) {
        let Some(id) = displayed else { return };
        while self.sent.front().is_some_and(|source| source.id <= id) {
            let front = self.sent.pop_front();
            if front.as_ref().is_some_and(|source| source.id == id) {
                self.presented = front;
            }
        }
    }

    fn frame_once(
        &mut self,
        request: Request,
        current: &dyn Fn() -> bool,
        wanted: &impl Fn() -> Option<i64>,
    ) -> Result<Option<Frame>, Failure> {
        let skipped = match request.action {
            Action::Seek(target) => {
                self.select_seek(target, current)?;
                0
            }
            Action::Next => {
                let Some(skipped) = self.select_next(current, wanted)? else {
                    return Ok(None);
                };
                skipped
            }
            Action::Reconvert(_) => return Ok(None),
        };
        self.present(request.bounds, current, skipped)
    }

    fn select_seek(&mut self, target: i64, current: &dyn Fn() -> bool) -> Result<(), Failure> {
        let cursor = self.index.clean_point(target);
        let can_continue = self.run.as_ref().is_some_and(|run| {
            !run.reset
                && run.selected.as_ref().is_some_and(|frame| {
                    frame.pts <= target && self.index.clean_point(frame.pts) == cursor
                })
        });
        if !can_continue {
            if let Some(run) = &mut self.run {
                run.lookahead = None;
                run.selected = None;
                run.last_picture = None;
                // Some drivers cannot fence an outstanding async event. Reopen the
                // same cached backend if that driver's transform cannot be flushed.
                match run.decoder.reset(current) {
                    Ok(()) => {
                        run.cursor = cursor;
                        run.reset = false;
                    }
                    Err(error) if !current() || Decoder::cancelled_reset(&error) => {
                        run.reset = true;
                        return Err(Failure::Cancelled);
                    }
                    Err(_) => self.run = None,
                }
            }
            if !current() {
                return Err(Failure::Cancelled);
            }
            if self.run.is_none() {
                self.open_run(cursor)?;
            }
        }
        loop {
            let run = self.run.as_mut().expect("active seek");
            if run
                .selected
                .as_ref()
                .is_some_and(|frame| frame.pts == target)
            {
                return Ok(());
            }
            let Some(frame) = self.decoded(current)? else {
                return if self.run.as_ref().is_some_and(|r| r.selected.is_some()) {
                    Ok(())
                } else {
                    Err(Failure::playback(
                        "The decoder produced no pictures at this position",
                    ))
                };
            };
            let run = self.run.as_mut().expect("active seek");
            if frame.pts > target && run.selected.is_some() {
                run.lookahead = Some(frame);
                return Ok(());
            }
            let reached = frame.pts >= target;
            run.selected = Some(frame);
            if reached {
                return Ok(());
            }
        }
    }

    fn open_run(&mut self, cursor: usize) -> Result<(), Failure> {
        if self.factory.is_none() {
            self.factory =
                Some(Factory::new().map_err(|e| Failure::DecoderMissing(e.to_string()))?);
        }
        let decoder = self
            .factory
            .as_ref()
            .expect("initialized Media Foundation")
            .open(self.index.raster, self.backend)
            .map_err(|e| Failure::DecoderMissing(e.to_string()))?;
        self.run = Some(Run {
            decoder,
            cursor,
            lookahead: None,
            selected: None,
            reset: false,
            last_picture: None,
        });
        Ok(())
    }

    fn select_next(
        &mut self,
        current: &dyn Fn() -> bool,
        wanted: &impl Fn() -> Option<i64>,
    ) -> Result<Option<usize>, Failure> {
        let mut latest = None;
        let mut skipped = 0;
        while let Some(frame) = self.decoded(current)? {
            let deadline = wanted();
            if !too_late(frame.pts, deadline) {
                let run = self.run.as_mut().expect("active playback");
                // Keep the latest picture before a gap (or EOF). Otherwise there
                // is no reason to read any of the late decoder surfaces back.
                if let Some(late) = latest
                    && deadline.is_some_and(|pts| frame.pts > pts.saturating_add(500_000))
                {
                    run.lookahead = Some(frame);
                    run.selected = Some(late);
                } else {
                    run.selected = Some(frame);
                    return Ok(Some(skipped));
                }
                return Ok(Some(skipped.saturating_sub(1)));
            }
            skipped += 1;
            latest = Some(frame);
        }
        if let Some(frame) = latest {
            self.run.as_mut().expect("active playback").selected = Some(frame);
            return Ok(Some(skipped.saturating_sub(1)));
        }
        Ok(None)
    }

    fn decoded(&mut self, current: &dyn Fn() -> bool) -> Result<Option<Decoded>, Failure> {
        let Some(run) = self.run.as_mut() else {
            return Ok(None);
        };
        if let Some(frame) = run.lookahead.take() {
            return Ok(Some(frame));
        }
        run.decoder
            .next(
                |first| self.index.packet(&mut self.file, &mut run.cursor, first),
                current,
            )
            .map_err(|error| {
                run.reset = true;
                match error {
                    DecodeError::Input(error) => Failure::playback(error),
                    DecodeError::Transform(error) => Failure::transform(error),
                    DecodeError::Cancelled => Failure::Cancelled,
                }
            })
    }

    fn present(
        &mut self,
        bounds: (u32, u32),
        current: &dyn Fn() -> bool,
        skipped: usize,
    ) -> Result<Option<Frame>, Failure> {
        let Some(run) = self.run.as_ref() else { return Ok(None) };
        let Some(decoded) = run.selected.as_ref().filter(|_| current()).cloned() else {
            return Ok(None);
        };
        self.next_id += 1;
        let source = PictureSource {
            id: self.next_id,
            decoded,
            #[cfg(test)]
            backend: run.decoder.backend(),
        };
        let frame = self.render(&source, bounds, current, skipped)?;
        if frame.is_some() {
            self.run.as_mut().expect("active run").last_picture = Some(source.decoded.pts);
            // Keep outstanding credits plus a picture the UI just acknowledged.
            if self.sent.len() > QUEUE_DEPTH {
                self.sent.pop_front();
            }
            self.sent.push_back(source);
        }
        Ok(frame)
    }

    fn render(
        &mut self,
        source: &PictureSource,
        bounds: (u32, u32),
        current: &dyn Fn() -> bool,
        _skipped: usize,
    ) -> Result<Option<Frame>, Failure> {
        let decoded = &source.decoded;
        let (width, height) = self.index.crop.fit(bounds);
        let mut pixels = self.buffers.try_recv().unwrap_or_default();
        #[cfg(test)]
        let started = Instant::now();
        let conversion = self.converter.picture(decoded, self.index.crop, (width, height), &mut pixels, current);
        // The editor does not branch on which way the pixels were made; the release
        // measurement reports it.
        #[cfg_attr(not(test), allow(unused_variables))]
        let path = match conversion {
            Ok(path) if current() => path,
            Err(PictureError::MediaFoundation(error)) if current() => {
                let _ = self.recycle.try_send(pixels);
                return Err(Failure::transform(error));
            }
            Err(PictureError::InvalidRaster) if current() => {
                let _ = self.recycle.try_send(pixels);
                return Err(Failure::playback("Invalid decoded NV12 raster or clean aperture"));
            }
            _ => {
                let _ = self.recycle.try_send(pixels);
                return Err(Failure::Cancelled);
            }
        };
        Ok(Some(Frame {
            id: source.id,
            bounds,
            pts: decoded.pts,
            picture: Bitmap { width, height, pixels },
            recycle: self.recycle.clone(),
            #[cfg(test)]
            backend: source.backend,
            #[cfg(test)]
            conversion: started.elapsed(),
            #[cfg(test)]
            skipped: _skipped,
            #[cfg(test)]
            path,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, time::Duration};

    #[test]
    fn closing_a_video_worker_with_an_inflight_driver_call_is_bounded() {
        let (entered, waiting) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let mut worker = Worker::spawn(move |work| {
            entered.send(()).unwrap();
            let _ = blocked.recv_timeout(Duration::from_secs(2));
            assert!(work.closed.load(Ordering::Acquire));
        }).unwrap();
        waiting.recv_timeout(Duration::from_secs(2)).unwrap();
        let now = Instant::now();
        worker.finish(now + Duration::from_millis(20));
        assert!(now.elapsed() < Duration::from_secs(1));
        assert!(worker.work.closed.load(Ordering::Acquire));
        release.send(()).unwrap();
    }

    const WAIT: Duration = Duration::from_secs(5);

    #[test]
    fn the_clock_follows_the_device_without_judder_and_never_steps_back() {
        let now = Instant::now();
        let ms = Duration::from_millis;
        let clock = PreviewClock {
            started: now,
            pts: 1_000_000,
            lead: ms(20),
        };
        let device = |pts: i64| PreviewClock {
            started: now,
            pts,
            lead: Duration::ZERO,
        };
        // Within 3 ms: left alone.
        assert_eq!(clock.follow(device(1_025_000), now, false), clock);
        assert_eq!(clock.follow(device(975_000), now, false), clock);
        // 10 ms ahead: a quarter of the way, keeping the lead.
        let ahead = clock.follow(device(1_100_000), now, false);
        assert_eq!((ahead.started, ahead.pts, ahead.lead), (now, 1_025_000, ms(20)));
        // 10 ms behind: a quarter of the way, as a hold of 2.5 ms; the time read never
        // goes back.
        let behind = clock.follow(device(900_000), now, false);
        assert_eq!((behind.started, behind.pts), (now + Duration::from_micros(2500), 1_000_000));
        assert_eq!(behind.media_time_now(now), 1_000_000);
        assert_eq!(behind.media_time_now(now + ms(1)), 1_000_000);
        assert_eq!(behind.media_time_now(now + ms(5)), 1_025_000);
        // 50 ms ahead or behind: all the way at once (behind as a 50 ms hold).
        assert_eq!(clock.follow(device(1_500_000), now, false).pts, 1_500_000);
        let far = clock.follow(device(500_000), now, false);
        assert_eq!((far.started, far.pts), (now + ms(50), 1_000_000));
        // Holding for the device's first sound: its reading is taken as it is, even a
        // millisecond ahead.
        let holding = PreviewClock {
            started: now + ms(500),
            ..clock
        };
        let first = holding.follow(device(1_010_000), now, true);
        assert_eq!((first.started, first.pts, first.lead), (now, 1_010_000, ms(20)));
        // A device reading behind a holding clock keeps holding until it catches up.
        let still = holding.follow(device(990_000), now, true);
        assert_eq!((still.started, still.pts), (now + ms(1), 1_000_000));
    }

    #[test]
    fn seeks_start_at_the_previous_clean_point_in_presentation_time() {
        let bytes =
            include_bytes!("../../../mdcap-mux/tests/fixtures/no-pause-56930bc.progressive.mp4");
        let mut movie = mdcap_mux::reader::read_index(&mut io::Cursor::new(bytes)).unwrap();
        let track = &mut movie.tracks[0];
        let samples = &mut track.samples;
        samples[1].key = false;
        samples[2].cto = samples[2].duration as i32 / 2;
        samples[3].key = false;
        let second_key = pts(&samples[2], track.timescale);
        let index = Index::new(track, || true).unwrap();
        assert_eq!(index.clean_point(second_key - 1), 0);
        assert_eq!(index.clean_point(second_key), 2);
        assert_eq!(index.clean_point(i64::MAX), 2);
    }

    #[test]
    fn stale_decode_is_cancelled_and_queued_seeks_are_coalesced() {
        let (entered, started) = mpsc::channel();
        let (resume, blocked) = mpsc::channel();
        let (deliver, replies) = mpsc::channel();
        let worker = Worker::spawn(move |work| {
            serve(
                work,
                |request, current| {
                    if matches!(request.action, Action::Seek(1)) {
                        entered.send(()).unwrap();
                        blocked.recv_timeout(WAIT).unwrap();
                        assert!(!current());
                        return Err(Failure::playback("stale error"));
                    }
                    assert!(matches!(request.action, Action::Seek(3)));
                    assert!(current());
                    Ok(None)
                },
                |reply| deliver.send(reply).unwrap(),
            )
        })
        .unwrap();
        worker.request(Action::Seek(1), (1280, 720));
        started.recv_timeout(WAIT).unwrap();
        worker.request(Action::Seek(2), (1280, 720));
        worker.request(Action::Seek(3), (1280, 720));
        resume.send(()).unwrap();
        let reply = replies.recv_timeout(WAIT).unwrap();
        assert!(matches!(reply.action, Action::Seek(3)));
        assert!(worker.is_current(&reply));
        assert!(!worker.is_current(&Reply {
            generation: 1,
            action: Action::Next,
            result: Ok(None)
        }));
    }

    #[test]
    fn unsupported_codec_reports_decoder_missing_without_opening_the_file() {
        let (deliver, replies) = mpsc::channel();
        let movie = Movie {
            tracks: vec![Track {
                id: 1,
                kind: mdcap_mux::movie::Kind::Video,
                timescale: 1,
                width: 1280,
                height: 720,
                entry: b"\0\0\0\x08hvc1".to_vec(),
                samples: Vec::new(),
            }],
        };
        let worker = Worker::start(PathBuf::new(), Arc::new(movie), move |reply| {
            deliver.send(reply).unwrap()
        })
        .unwrap();
        worker.request(Action::Seek(0), (1280, 720));
        let reply = replies.recv_timeout(WAIT).unwrap();
        assert!(worker.is_current(&reply));
        assert!(matches!(reply.result, Err(Failure::DecoderMissing(_))));
    }

    #[test]
    fn decoder_panic_reports_playback_error_and_next_seek_restarts() {
        let (send, receive) = mpsc::channel();
        let worker = Worker::spawn(move |work| {
            serve(
                work,
                |request, _| {
                    if matches!(request.action, Action::Seek(1)) {
                        panic!("test decoder failed");
                    }
                    assert!(request.restart);
                    Ok(None)
                },
                |reply| {
                    send.send(reply).unwrap();
                },
            );
        })
        .unwrap();
        worker.request(Action::Seek(1), (10, 10));
        let failed = receive.recv_timeout(WAIT).unwrap();
        assert!(matches!(failed.result, Err(Failure::Playback(error)) if error == WORKER_FAILED));
        worker.request(Action::Seek(2), (10, 10));
        assert!(receive.recv_timeout(WAIT).unwrap().result.is_ok());
    }
}

