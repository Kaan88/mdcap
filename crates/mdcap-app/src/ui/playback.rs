//! One decoder worker per window, with bounded decode credits and retained pictures.

#[cfg(test)]
use mdcap_media::decoder::PicturePath;
use mdcap_media::decoder::{
    Backend, Converter, Crop, DecodeError, Decoded, Decoder, Factory, Packet, PictureError,
    PlaybackCapability, Stream, playback_capability,
};
use mdcap_model::recording::Codec;
use mdcap_mux::{
    entry::visual_aperture,
    feed::SampleFeed,
    fragment::Codec as MuxCodec,
    movie::{Movie, Sample, Track, to_100ns},
    reader::read_sample,
};
use mdshared_text::bitmap::Bitmap;
use std::{
    fs::File,
    io,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread::{self, Thread},
    time::{Duration, Instant},
};

/// How many pictures the interface may hold, queued and not yet answered by the worker
/// together. Three keeps the worker a refresh or two ahead of the clock without holding
/// many decoder surfaces.
pub(super) const QUEUE_DEPTH: usize = 3;
pub(super) type CleanPoints = Arc<[(i64, usize)]>;

/// Sorted by presentation time but carrying the decode-order index.
pub(super) fn clean_points(track: &Track, current: impl Fn() -> bool) -> Option<CleanPoints> {
    let mut keys = Vec::new();
    for (i, sample) in track.samples.iter().enumerate() {
        if i % 4096 == 0 && !current() {
            return None;
        }
        if sample.key {
            keys.push((pts(sample, track.timescale), i));
        }
    }
    keys.sort_unstable();
    Some(keys.into())
}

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
/// 4. **Seek and pause.** Both stop the clock and invalidate queued sound. A seek
///    also replaces the video generation. Resizing replaces only video work.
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
        self.started
            + Duration::from_nanos((pts.saturating_sub(self.pts).max(0) as u64).saturating_mul(100))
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
}

#[derive(Clone, Copy)]
struct Request {
    generation: u64,
    action: Action,
    bounds: (u32, u32),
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
    pub pts: i64,
    pub skipped_span: Option<(i64, i64)>,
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

#[cfg(test)]
impl Frame {
    pub(super) fn test_picture(pts: i64) -> Self {
        Self {
            pts,
            skipped_span: None,
            bounds: (1, 1),
            path: PicturePath::Processor,
            picture: Bitmap::new(1, 1),
            recycle: mpsc::sync_channel(1).0,
            backend: Backend::Software,
            conversion: Duration::ZERO,
            skipped: 0,
        }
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
    credits: usize,
    video_done: bool,
    bounds: (u32, u32),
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
    thread: Thread,
}

struct NotifyStopped<F: FnOnce()>(Option<F>);

impl<F: FnOnce()> Drop for NotifyStopped<F> {
    fn drop(&mut self) {
        if let Some(stopped) = self.0.take() {
            stopped();
        }
    }
}

impl Worker {
    #[cfg(test)]
    pub fn start(
        path: PathBuf,
        movie: Arc<Movie>,
        deliver: impl Fn(Reply) + Send + 'static,
    ) -> io::Result<Self> {
        Self::start_with_backend(path, movie, None, deliver)
    }

    #[cfg(test)]
    pub fn start_with_backend(
        path: PathBuf,
        movie: Arc<Movie>,
        backend: Option<Backend>,
        deliver: impl Fn(Reply) + Send + 'static,
    ) -> io::Result<Self> {
        Self::start_preview(path, movie, None, backend, deliver, || {})
    }

    pub fn start_indexed(
        path: PathBuf,
        movie: Arc<Movie>,
        keys: CleanPoints,
        deliver: impl Fn(Reply) + Send + 'static,
        stopped: impl FnOnce() + Send + 'static,
    ) -> io::Result<Self> {
        Self::start_preview(path, movie, Some(keys), None, deliver, stopped)
    }

    fn start_preview(
        path: PathBuf,
        movie: Arc<Movie>,
        keys: Option<CleanPoints>,
        backend: Option<Backend>,
        deliver: impl Fn(Reply) + Send + 'static,
        stopped: impl FnOnce() + Send + 'static,
    ) -> io::Result<Self> {
        Self::spawn_with_stop(
            move |work| {
                let mut preview = Preview::open(path, &movie, keys, backend, || {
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
            },
            stopped,
        )
    }

    #[cfg(test)]
    fn spawn(run: impl FnOnce(&Work) + Send + 'static) -> io::Result<Self> {
        Self::spawn_with_stop(run, || {})
    }

    fn spawn_with_stop(
        run: impl FnOnce(&Work) + Send + 'static,
        stopped: impl FnOnce() + Send + 'static,
    ) -> io::Result<Self> {
        let work = Arc::new(Work::default());
        let shared = Arc::clone(&work);
        let thread = thread::Builder::new()
            .name("recording-preview".into())
            .spawn(move || {
                let _stopped = NotifyStopped(Some(stopped));
                run(&shared);
            })?;
        let control = thread.thread().clone();
        super::track_worker(thread);
        Ok(Self {
            work,
            thread: control,
        })
    }

    /// Invalidate any in-flight reply and leave the decoder parked for the next seek.
    pub fn supersede(&self) {
        let mut pending = self.work.pending.lock().unwrap();
        self.work.generation.fetch_add(1, Ordering::AcqRel);
        pending.seek = None;
        pending.credits = 0;
        pending.video_done = false;
        drop(pending);
        self.wake();
    }

    pub fn request(&self, action: Action, bounds: (u32, u32)) {
        let mut pending = self.work.pending.lock().unwrap();
        pending.bounds = bounds;
        match action {
            Action::Seek(pts) => {
                self.work.generation.fetch_add(1, Ordering::AcqRel);
                pending.seek = Some(pts);
                pending.credits = 0;
                pending.video_done = false;
            }
            Action::Next if !pending.video_done => {
                pending.credits = (pending.credits + 1).min(QUEUE_DEPTH)
            }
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

    fn wake(&self) {
        self.thread.unpark();
    }

    pub fn set_clock(&self, clock: Option<(PreviewClock, Duration)>) {
        *self.work.clock.lock().unwrap() = clock;
    }

    pub fn is_current(&self, reply: &Reply) -> bool {
        self.work.current(reply.generation)
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.work.closed.store(true, Ordering::Release);
        self.wake();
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
                if !matches!(result, Ok(Some(_))) {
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
#[cfg(test)]
pub(super) fn latest_due<T>(
    queue: &mut std::collections::VecDeque<T>,
    wanted: i64,
    pts: impl Fn(&T) -> i64,
) -> Option<T> {
    latest_kept_due(queue, wanted, pts, |_| true)
}

/// The newest due picture that `keep` accepts: a picture in a cut piece that comes due with
/// the last one before the cut does not take its place.
pub(super) fn latest_kept_due<T>(
    queue: &mut std::collections::VecDeque<T>,
    wanted: i64,
    pts: impl Fn(&T) -> i64,
    keep: impl Fn(i64) -> bool,
) -> Option<T> {
    let mut latest = None;
    while queue.front().is_some_and(|frame| pts(frame) <= wanted) {
        let frame = queue.pop_front();
        if frame.as_ref().is_some_and(|frame| keep(pts(frame))) {
            latest = frame;
        }
    }
    latest
}

fn too_late(pts: i64, wanted: Option<i64>) -> bool {
    wanted.is_some_and(|wanted| pts < wanted)
}

struct Index<'a> {
    track: &'a Track,
    // One entry per clean point, sharing the sample table with the editor.
    keys: CleanPoints,
    feed: SampleFeed,
    raster: (u32, u32),
    crop: Crop,
}

impl<'a> Index<'a> {
    fn new(
        track: &'a Track,
        keys: Option<CleanPoints>,
        current: impl Fn() -> bool,
    ) -> Result<Self, Failure> {
        if SampleFeed::codec_of(&track.entry).is_none() {
            return Err(Failure::DecoderMissing(
                "This recording's video codec is unavailable in the preview.".into(),
            ));
        }
        let feed = SampleFeed::from_entry(&track.entry).map_err(Failure::playback)?;
        let (raster, aperture) = visual_aperture(&track.entry).map_err(Failure::playback)?;
        let crop = Crop {
            x: aperture.x,
            y: aperture.y,
            width: aperture.width,
            height: aperture.height,
        };
        let keys = keys
            .or_else(|| clean_points(track, current))
            .ok_or_else(|| Failure::playback("Preview closed"))?;
        if keys.is_empty() {
            return Err(Failure::playback("Recording has no clean point"));
        }
        Ok(Self {
            track,
            keys,
            feed,
            raster,
            crop,
        })
    }

    fn stream(&self) -> Stream {
        Stream {
            codec: match self.feed.codec() {
                MuxCodec::H264 => Codec::H264,
                MuxCodec::Hevc => Codec::Hevc,
                MuxCodec::Av1 => Codec::Av1,
            },
            hdr10: self.feed.ten_bit(),
        }
    }

    fn clean_point(&self, target: i64) -> usize {
        self.keys[self
            .keys
            .partition_point(|&(time, _)| time <= target)
            .saturating_sub(1)]
        .1
    }

    fn next_clean_point(&self, cursor: usize, start: usize) -> Option<usize> {
        let first = cursor.max(start.saturating_add(1));
        self.track
            .samples
            .get(first..)?
            .iter()
            .position(|sample| sample.key)
            .map(|offset| first + offset)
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
        *cursor += 1;
        if bytes.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Empty video access unit",
            ));
        }
        let mut data = Vec::with_capacity(bytes.len() + 256);
        self.feed
            .append_sample(&bytes, first, &mut data)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let ts = self.track.timescale;
        Ok(Some(Packet {
            data,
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
    start: usize,
    reset: bool,
    last_picture: Option<i64>,
    damage_start: Option<i64>,
    skipped_span: Option<(i64, i64)>,
}

enum DecodeAttempt {
    Failed(Failure),
    Damaged {
        error: io::Error,
        next: Option<usize>,
    },
}

/// Why a decoded picture was not shown. Only a failure of Media Foundation is worth another
/// decoder. What the display adapter cannot do, no other decoder can, and trying one would
/// end in "no decoder" and hide the real reason.
fn picture_failure(error: PictureError) -> Failure {
    match error {
        PictureError::MediaFoundation(error) => Failure::transform(error),
        PictureError::HdrInMemory => {
            Failure::playback("This decoder does not decode HDR recordings on the display adapter")
        }
        PictureError::HdrAdapter => Failure::playback(
            "The driver cannot convert HDR to SDR for preview. Try More > Export a chat copy.",
        ),
        PictureError::InvalidRaster => {
            Failure::playback("Invalid decoded NV12 raster or clean aperture")
        }
        PictureError::Cancelled => Failure::Cancelled,
    }
}

const MAX_DAMAGED_GOP_RETRIES: usize = 2;

/// Bound recovery between output pictures, then give the backend fallback a chance.
fn decode_with_recovery<T>(
    mut attempt: impl FnMut(Option<usize>) -> Result<Option<T>, DecodeAttempt>,
) -> Result<Option<T>, Failure> {
    let mut next = None;
    let mut retries = 0;
    loop {
        match attempt(next) {
            Ok(frame) => return Ok(frame),
            Err(DecodeAttempt::Failed(error)) => return Err(error),
            Err(DecodeAttempt::Damaged { error, next: clean }) => {
                if retries >= MAX_DAMAGED_GOP_RETRIES {
                    return Err(Failure::transform(error));
                }
                if clean.is_none() {
                    // A Media Foundation stream rejection can reflect the decoder
                    // rather than the recorded data, even at the last clean point.
                    if error
                        .get_ref()
                        .is_some_and(|cause| cause.is::<windows::core::Error>())
                    {
                        return Err(Failure::transform(error));
                    }
                    return Ok(None);
                }
                retries += 1;
                next = clean;
            }
        }
    }
}

/// Why a clip cannot be shown, naming the Windows extension that is missing when one is.
fn missing_decoder(stream: Stream, error: &windows::core::Error) -> String {
    if stream.codec == Codec::H264 {
        return error.to_string();
    }
    missing_decoder_text(stream, playback_capability(stream.codec).ok(), error)
}

fn missing_decoder_text(
    stream: Stream,
    capability: Option<PlaybackCapability>,
    error: &windows::core::Error,
) -> String {
    let codec = stream.codec.name();
    match capability {
        Some(PlaybackCapability::ExtensionRequired { extension }) => format!(
            "Playing this {codec} recording needs the {extension} from the Microsoft Store. \
             The recording is saved and complete."
        ),
        Some(PlaybackCapability::ActivationFailed { code }) => {
            format!("The {codec} decoder could not start (0x{:08X}).", code.0)
        }
        _ => format!("The {codec} decoder could not open this recording: {error}"),
    }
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
    run: Option<Run>,
}

impl Drop for Preview<'_> {
    fn drop(&mut self) {
        // Release the converter's device objects before shutting down the decoder.
        // The factory keeps Media Foundation alive through both.
        self.converter = Converter::default();
        self.run = None;
    }
}

impl<'a> Preview<'a> {
    fn open(
        path: PathBuf,
        movie: &'a Movie,
        keys: Option<CleanPoints>,
        backend: Option<Backend>,
        current: impl Fn() -> bool,
    ) -> Result<Self, Failure> {
        let track = movie
            .video()
            .ok_or_else(|| Failure::playback("Recording has no video track"))?;
        let index = Index::new(track, keys, current)?;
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
            run: None,
        })
    }

    fn frame(
        &mut self,
        request: Request,
        current: &dyn Fn() -> bool,
        wanted: impl Fn() -> Option<i64>,
    ) -> Result<Option<Frame>, Failure> {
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
            Backend::Software => {
                self.backend = None;
                self.run = None;
                return result;
            }
        };
        let resume = run.last_picture.unwrap_or(0);
        for &backend in backends {
            self.converter = Converter::default();
            self.run = None;
            self.factory = None;
            self.backend = Some(backend);
            result = if matches!(request.action, Action::Next) {
                self.select_seek(resume, current)
                    .and_then(|()| self.frame_once(request, current, &wanted))
            } else {
                self.frame_once(request, current, &wanted)
            };
            if current() && result.is_ok() {
                return result;
            }
            self.backend = None;
            self.run = None;
            if !current()
                || !matches!(
                    result,
                    Err(Failure::Transform(_) | Failure::DecoderMissing(_))
                )
            {
                break;
            }
        }
        result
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
                run.damage_start = None;
                run.skipped_span = None;
                // Some drivers cannot fence an outstanding async event. Reopen the
                // same cached backend if that driver's transform cannot be flushed.
                match run.decoder.reset(current) {
                    Ok(()) => {
                        run.cursor = cursor;
                        run.start = cursor;
                        run.reset = false;
                    }
                    Err(_) if !current() => {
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
            crate::mf::require().map_err(|detail| Failure::DecoderMissing(detail.into()))?;
            self.factory = Some(
                Factory::new(self.index.stream())
                    .map_err(|e| Failure::DecoderMissing(e.to_string()))?,
            );
        }
        let decoder = self
            .factory
            .as_ref()
            .expect("initialized Media Foundation")
            .open(self.index.raster, self.backend)
            .map_err(|e| Failure::DecoderMissing(missing_decoder(self.index.stream(), &e)))?;
        self.run = Some(Run {
            decoder,
            cursor,
            start: cursor,
            lookahead: None,
            selected: None,
            reset: false,
            last_picture: None,
            damage_start: None,
            skipped_span: None,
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
        decode_with_recovery(|next| {
            if !current() {
                return Err(DecodeAttempt::Failed(Failure::Cancelled));
            }
            if let Some(next) = next {
                let old = self.run.take().expect("decoder to recover");
                let (last_picture, damage_start, skipped_span) =
                    (old.last_picture, old.damage_start, old.skipped_span);
                drop(old);
                self.open_run(next).map_err(DecodeAttempt::Failed)?;
                let run = self.run.as_mut().expect("reopened decoder");
                run.last_picture = last_picture;
                run.damage_start = damage_start;
                run.skipped_span = skipped_span;
            }
            let Some(run) = &mut self.run else {
                return Ok(None);
            };
            if let Some(frame) = run.lookahead.take() {
                return Ok(Some(frame));
            }
            match run.decoder.next(
                |first| self.index.packet(&mut self.file, &mut run.cursor, first),
                current,
            ) {
                Ok(frame) => {
                    if let Some(frame) = &frame
                        && let Some(start) = run.damage_start.take()
                    {
                        run.skipped_span = Some((start, frame.pts));
                    }
                    Ok(frame)
                }
                Err(_) if !current() => {
                    run.reset = true;
                    Err(DecodeAttempt::Failed(Failure::Cancelled))
                }
                Err(DecodeError::Input(error)) if error.kind() == io::ErrorKind::InvalidData => {
                    run.reset = true;
                    let samples = &self.index.track.samples;
                    let consumed = run.cursor.max(run.start + 1).min(samples.len());
                    let key = samples[run.start..consumed]
                        .iter()
                        .rfind(|sample| sample.key);
                    if let Some(key) = key {
                        let start = pts(key, self.index.track.timescale);
                        let start = run
                            .last_picture
                            .map_or(start, |last| start.max(last.saturating_add(1)));
                        run.damage_start.get_or_insert(start);
                    }
                    Err(DecodeAttempt::Damaged {
                        error,
                        next: self.index.next_clean_point(run.cursor, run.start),
                    })
                }
                Err(error) => {
                    run.reset = true;
                    Err(DecodeAttempt::Failed(match error {
                        DecodeError::Input(error) => Failure::playback(error),
                        DecodeError::Transform(error) => Failure::transform(error),
                        DecodeError::Cancelled => {
                            Failure::transform("The video decoder aborted the current request")
                        }
                    }))
                }
            }
        })
    }

    fn present(
        &mut self,
        bounds: (u32, u32),
        current: &dyn Fn() -> bool,
        _skipped: usize,
    ) -> Result<Option<Frame>, Failure> {
        let Some(run) = self.run.as_ref() else {
            return Ok(None);
        };
        let Some(decoded) = run.selected.as_ref().filter(|_| current()).cloned() else {
            return Ok(None);
        };
        #[cfg(test)]
        let backend = run.decoder.backend();
        let (width, height) = self.index.crop.fit(bounds);
        let mut pixels = self.buffers.try_recv().unwrap_or_default();
        #[cfg(test)]
        let started = Instant::now();
        let conversion = self.converter.picture(
            &decoded,
            self.index.crop,
            (width, height),
            &mut pixels,
            current,
        );
        // The editor does not branch on which way the pixels were made; the release
        // measurement reports it.
        #[cfg_attr(not(test), allow(unused_variables))]
        let path = match conversion {
            Ok(path) if current() => path,
            result => {
                let _ = self.recycle.try_send(pixels);
                return Err(match result {
                    Err(error) if current() => picture_failure(error),
                    _ => Failure::Cancelled,
                });
            }
        };
        let run = self.run.as_mut().expect("active run");
        run.last_picture = Some(decoded.pts);
        let skipped_span = run.skipped_span.filter(|&(_, end)| decoded.pts >= end);
        if skipped_span.is_some() {
            run.skipped_span = None;
        }
        Ok(Some(Frame {
            bounds,
            pts: decoded.pts,
            skipped_span,
            picture: Bitmap {
                width,
                height,
                pixels,
            },
            recycle: self.recycle.clone(),
            #[cfg(test)]
            backend,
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
    fn the_last_kept_picture_is_shown_when_cut_pictures_come_due_with_it() {
        let mut queue: std::collections::VecDeque<i64> = [10, 20, 30, 40, 50].into();
        // 30 and 40 are cut; 20 is the last picture before the cut.
        let kept = |pts: i64| !(25..45).contains(&pts);
        assert_eq!(latest_kept_due(&mut queue, 42, |p| *p, kept), Some(20));
        assert_eq!(queue, [50]);
        assert_eq!(latest_kept_due(&mut queue, 49, |p| *p, kept), None);
        assert_eq!(latest_due(&mut queue, 50, |p| *p), Some(50));
    }

    #[test]
    fn dropping_a_video_worker_cancels_without_waiting_for_the_driver() {
        let (entered, waiting) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let (stopped, stopped_rx) = mpsc::channel();
        let worker = Worker::spawn_with_stop(
            move |work| {
                entered.send(()).unwrap();
                let _ = blocked.recv_timeout(Duration::from_secs(2));
                assert!(work.closed.load(Ordering::Acquire));
            },
            move || stopped.send(()).unwrap(),
        )
        .unwrap();
        let work = Arc::clone(&worker.work);
        waiting.recv_timeout(Duration::from_secs(2)).unwrap();
        let now = Instant::now();
        drop(worker);
        assert!(now.elapsed() < Duration::from_secs(1));
        assert!(work.closed.load(Ordering::Acquire));
        assert!(stopped_rx.try_recv().is_err());
        release.send(()).unwrap();
        stopped_rx.recv_timeout(Duration::from_secs(2)).unwrap();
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
        assert_eq!(
            (ahead.started, ahead.pts, ahead.lead),
            (now, 1_025_000, ms(20))
        );
        // 10 ms behind: a quarter of the way, as a hold of 2.5 ms; the time read never
        // goes back.
        let behind = clock.follow(device(900_000), now, false);
        assert_eq!(
            (behind.started, behind.pts),
            (now + Duration::from_micros(2500), 1_000_000)
        );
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
        assert_eq!(
            (first.started, first.pts, first.lead),
            (now, 1_010_000, ms(20))
        );
        // A device reading behind a holding clock keeps holding until it catches up.
        let still = holding.follow(device(990_000), now, true);
        assert_eq!((still.started, still.pts), (now + ms(1), 1_000_000));
    }

    #[test]
    fn next_picture_skips_two_damaged_gops_and_caps_consecutive_retries() {
        let damage = |next| DecodeAttempt::Damaged {
            error: io::Error::new(io::ErrorKind::InvalidData, "damaged access unit"),
            next: Some(next),
        };
        let mut cursor = 0;
        let mut next_frame = |seek: Option<usize>| {
            cursor = seek.unwrap_or(cursor);
            match cursor {
                0 => Err(damage(10)),
                10 => Err(damage(20)),
                20 => {
                    cursor += 1;
                    Ok(Some(20))
                }
                21 => Ok(None),
                _ => unreachable!(),
            }
        };
        assert_eq!(decode_with_recovery(&mut next_frame).unwrap(), Some(20));
        assert_eq!(decode_with_recovery(&mut next_frame).unwrap(), None);

        let mut attempts = vec![];
        let result = decode_with_recovery(|seek| -> Result<Option<i64>, _> {
            attempts.push(seek);
            assert!(attempts.len() <= 3, "decoder reopened beyond the retry cap");
            Err(damage(seek.unwrap_or(0) + 10))
        });
        assert!(matches!(result, Err(Failure::Transform(_))));
        assert_eq!(attempts, [None, Some(10), Some(20)]);
    }

    #[test]
    fn decoder_stream_rejection_at_last_gop_can_fall_back() {
        let result = decode_with_recovery(|_| -> Result<Option<i64>, _> {
            Err(DecodeAttempt::Damaged {
                error: io::Error::new(
                    io::ErrorKind::InvalidData,
                    windows::core::Error::from_hresult(
                        windows::Win32::Media::MediaFoundation::MF_E_INVALID_STREAM_DATA,
                    ),
                ),
                next: None,
            })
        });
        assert!(matches!(result, Err(Failure::Transform(_))));
    }

    /// Only `Failure::Transform` tries the other decoders, whose last word for an HDR clip is
    /// that there is none: the adapter's refusal must be shown as it is.
    #[test]
    fn an_adapter_that_cannot_show_hdr_is_said_and_no_other_decoder_is_tried() {
        for (error, said) in [
            (PictureError::HdrAdapter, "cannot convert HDR to SDR"),
            (PictureError::HdrInMemory, "does not decode HDR"),
        ] {
            assert!(matches!(
                picture_failure(error),
                Failure::Playback(text) if text.contains(said)
            ));
        }
        let failed = windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL);
        assert!(matches!(
            picture_failure(PictureError::MediaFoundation(failed)),
            Failure::Transform(_)
        ));
    }

    #[test]
    fn preview_stopped_callback_survives_a_startup_panic() {
        let (stopped, received) = mpsc::channel();
        let _worker = Worker::spawn_with_stop(
            |_| panic!("preview startup failed"),
            move || stopped.send(()).unwrap(),
        )
        .unwrap();
        received.recv_timeout(WAIT).unwrap();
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
        let index = Index::new(track, None, || true).unwrap();
        assert_eq!(index.clean_point(second_key - 1), 0);
        assert_eq!(index.clean_point(second_key), 2);
        assert_eq!(index.clean_point(i64::MAX), 2);
        assert_eq!(index.next_clean_point(2, 0), Some(2));
        assert_eq!(index.next_clean_point(2, 2), None);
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
    fn dropping_worker_does_not_wait_for_blocked_decoder() {
        let (entered, started) = mpsc::channel();
        let (resume, blocked) = mpsc::channel();
        let worker = Worker::spawn(move |work| {
            entered.send(()).unwrap();
            blocked.recv_timeout(WAIT).unwrap();
            assert!(work.closed.load(Ordering::Acquire));
        })
        .unwrap();
        started.recv_timeout(WAIT).unwrap();
        let (closed, done) = mpsc::channel();
        let closer = thread::spawn(move || {
            drop(worker);
            closed.send(()).unwrap();
        });
        let result = done.recv_timeout(Duration::from_secs(1));
        resume.send(()).unwrap();
        closer.join().unwrap();
        assert!(result.is_ok(), "closing waited on the decoder");
    }

    #[test]
    fn a_missing_extension_is_named_and_other_failures_say_what_failed() {
        let error = windows::core::Error::from_hresult(windows::core::HRESULT(0x80004005u32 as _));
        for (codec, name) in [
            (Codec::Av1, "AV1 Video Extension"),
            (Codec::Hevc, "HEVC Video Extensions"),
        ] {
            let stream = Stream { codec, hdr10: true };
            let text = |capability| missing_decoder_text(stream, capability, &error);
            let missing = text(Some(PlaybackCapability::ExtensionRequired {
                extension: name,
            }));
            assert!(missing.contains(name) && missing.contains(codec.name()));
            let failed = text(Some(PlaybackCapability::ActivationFailed {
                code: error.code(),
            }));
            assert!(failed.contains("0x80004005"), "{failed}");
            // An installed decoder that refuses this stream is not a missing extension.
            for capability in [Some(PlaybackCapability::Available), None] {
                let refused = text(capability);
                assert!(refused.contains(codec.name()) && !refused.contains("Store"));
            }
        }
        // What this machine answers for a codec is one of those, whatever is installed.
        let _ = missing_decoder(
            Stream {
                codec: Codec::Av1,
                hdr10: false,
            },
            &error,
        );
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
                entry: b"\0\0\0\x08vp09".to_vec(),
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
