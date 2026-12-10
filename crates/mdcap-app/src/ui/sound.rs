//! Preview sound (R24): the recording's AAC track decoded by Media Foundation and played
//! through a WASAPI shared-mode stream, on one worker thread per editor window.
//!
//! **The device is the master clock.** While sound plays, the worker reads the stream's
//! `IAudioClock` position at each of the engine's periods and publishes it as a
//! [`PreviewClock`] (the recording time heard at a monotonic instant) for the generation
//! it serves, and tells the interface when a run's first reading is out. The interface
//! follows the newest one at each refresh (`Transport::sync_clock`, which slews and never
//! steps back) and passes its own mapping on to the picture worker, so picture and sound
//! read one time base. When there is no sound track, no device, or the device fails or
//! stalls, nothing new is published: the interface keeps the mapping it had and runs on
//! it, which is the silent clock R22 always used.
//!
//! **Generations.** [`Sound::play`] and [`Sound::pause`] each start a new generation. The
//! worker halts the stream (a short fade, then stop and reset, so nothing queued for the
//! old position is heard) before anything else when it sees one, and a clock published
//! for an older generation is never returned. A seek is a pause followed by a play at the
//! new place.
//!
//! **Devices.** A watch on the default output lives as long as the worker. A device that
//! fails or freezes while playing is retried once on the current default at the current
//! time; after that, and whenever the default output changes, the play moves to the new
//! default.
//!
//! **Idle.** Paused, the worker waits on its wake event with no timeout, and the stream is
//! stopped: no timer, no polling and no audio engine work. The device is opened at the
//! first play, not when the editor opens.
//!
//! **Kept range.** The trim's kept range comes with every play and again after every edit
//! ([`Sound::set_kept_range`]). Sound outside it is written as silence, frame by frame, so
//! the clock still runs through it, with a few milliseconds of fade at its edges and at the
//! start of every run.

use super::{playback::PreviewClock, trim::Range};
use mdcap_media::sound::{
    self as edge, AacDecoder, Apartment, Block, DeviceWatch, Render, Wake, Woken,
};
use mdcap_mux::{
    aac,
    movie::{Kind, Movie, Sample, Track, to_100ns},
    reader::read_sample,
};
use std::{
    collections::VecDeque,
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// While playing, the worker wakes at least this often even without device events, so a
/// device that went away is noticed. Never while paused.
const WATCH: Duration = Duration::from_millis(100);

/// A stream that has not begun to play this long after it was started has stalled.
const STALL: Duration = Duration::from_secs(1);

/// A stream whose position stands still this long after it began to play has stopped
/// (a device that hangs rather than fails).
const FROZEN: Duration = Duration::from_millis(400);

/// The fade at the kept range's edges and at the start of a run, in 100 ns units.
const FADE: i64 = 30_000;

/// How long closing the editor waits for the worker, which can be inside a driver call
/// that opens a device. The window is already hidden by then; after this the worker is
/// left to end with the process.
const CLOSE_WAIT: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Default)]
struct Command {
    generation: u64,
    play: Option<i64>,
    range: Option<Range>,
    closed: bool,
}

#[derive(Default)]
struct Published {
    generation: u64,
    clock: Option<PreviewClock>,
}

struct Shared {
    command: Mutex<Command>,
    published: Mutex<Published>,
    wake: Arc<Wake>,
    #[cfg(test)]
    tap: Arc<Mutex<Vec<Written>>>,
}

impl Shared {
    fn new() -> io::Result<Self> {
        Ok(Self {
            command: Mutex::default(),
            published: Mutex::default(),
            wake: Arc::new(Wake::new().map_err(io::Error::other)?),
            #[cfg(test)]
            tap: Arc::default(),
        })
    }

    fn publish(&self, generation: u64, clock: PreviewClock) {
        *self.published.lock().unwrap() = Published {
            generation,
            clock: Some(clock),
        };
    }
}

/// What the recording's sound track is.
#[derive(Clone)]
struct Stream {
    track: usize,
    config: Vec<u8>,
    rate: u32,
    channels: u16,
}

impl Stream {
    fn find(movie: &Movie) -> Option<Self> {
        let (track, entry) = movie
            .tracks
            .iter()
            .enumerate()
            .find(|(_, t)| t.kind == Kind::Audio && !t.samples.is_empty())
            .map(|(i, t)| (i, &t.entry))?;
        let parsed = aac::config_from_entry(entry)
            .and_then(|config| aac::parse_config(&config).map(|c| (config, c)));
        match parsed {
            Ok((config, c)) => Some(Self {
                track,
                config,
                rate: c.sample_rate,
                channels: c.channels,
            }),
            Err(error) => {
                eprintln!(
                    "preview sound: the sound track cannot be played ({error}); the preview is silent"
                );
                None
            }
        }
    }
}

/// The editor's side of the sound worker.
pub(super) struct Sound {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    /// Disconnected when the worker has ended.
    ended: Option<Receiver<()>>,
}

impl Sound {
    /// The sound of `movie`, or `None` when it has no sound track this preview can decode.
    /// The worker starts asleep; nothing opens a device before the first [`play`](Self::play).
    /// `heard` is called on the worker when a run's first device reading is published.
    pub fn start(
        path: PathBuf,
        movie: Arc<Movie>,
        heard: impl Fn() + Send + 'static,
    ) -> Option<Self> {
        let stream = Stream::find(&movie)?;
        let shared = Arc::new(
            Shared::new()
                .inspect_err(|e| eprintln!("preview sound: {e}; the preview is silent"))
                .ok()?,
        );
        let worker = Arc::clone(&shared);
        let (alive, ended) = mpsc::channel::<()>();
        let thread = thread::Builder::new()
            .name("preview-sound".into())
            .spawn(move || {
                let _alive = alive;
                run(&worker, path, &movie, &stream, &heard);
            })
            .inspect_err(|e| eprintln!("preview sound: {e}; the preview is silent"))
            .ok()?;
        Some(Self {
            shared,
            thread: Some(thread),
            ended: Some(ended),
        })
    }

    fn command(&self, change: impl FnOnce(&mut Command) -> bool) {
        let wake = change(&mut self.shared.command.lock().unwrap());
        if wake {
            self.shared.wake.signal();
        }
    }

    /// Plays from `at` (100 ns) within the kept range `range`. Whatever was queued is
    /// dropped first.
    pub fn play(&self, at: i64, range: Range) {
        self.command(|c| {
            c.generation += 1;
            c.play = Some(at);
            c.range = Some(range);
            true
        });
    }

    /// Stops the stream and drops what it held. Nothing happens when already paused.
    pub fn pause(&self) {
        self.command(|c| {
            let playing = c.play.take().is_some();
            if playing {
                c.generation += 1;
            }
            playing
        });
    }

    /// The kept range after an edit: sound outside it is silent from the next write on.
    /// The worker is not woken for it.
    pub fn set_kept_range(&self, range: Range) {
        self.command(|c| {
            c.range = Some(range);
            false
        });
    }

    /// The device's clock for the current play, once its sound has begun to be heard.
    pub fn clock(&self) -> Option<PreviewClock> {
        let generation = self.shared.command.lock().unwrap().generation;
        let published = self.shared.published.lock().unwrap();
        published
            .clock
            .filter(|_| published.generation == generation)
    }

    /// A sound with no worker behind it, for the interface's tests.
    #[cfg(test)]
    pub fn detached() -> Self {
        Self {
            shared: Arc::new(Shared::new().unwrap()),
            thread: None,
            ended: None,
        }
    }

    /// Publishes `clock` as the worker would for the current generation.
    #[cfg(test)]
    pub fn publish_current(&self, clock: PreviewClock) {
        let generation = self.shared.command.lock().unwrap().generation;
        self.shared.publish(generation, clock);
    }

    #[cfg(test)]
    pub fn kept_range(&self) -> Option<Range> {
        self.shared.command.lock().unwrap().range
    }

    /// Everything the worker has written to the device, in order.
    #[cfg(test)]
    pub fn written(&self) -> Vec<Written> {
        self.shared.tap.lock().unwrap().clone()
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        self.command(|c| {
            c.closed = true;
            true
        });
        let Some(thread) = self.thread.take() else {
            return;
        };
        let finished = self.ended.take().is_none_or(|ended| {
            matches!(
                ended.recv_timeout(CLOSE_WAIT),
                Ok(()) | Err(RecvTimeoutError::Disconnected)
            )
        });
        if finished {
            let _ = thread.join();
        } else {
            eprintln!(
                "preview sound: the worker is still in a device call; it ends with the process"
            );
        }
    }
}

/// Where sound goes: the WASAPI stream, or a fake in tests.
trait Output {
    /// Frames it can take now.
    fn free(&mut self) -> Result<usize, String>;
    /// Frames queued and not yet heard.
    fn queued(&mut self) -> Result<usize, String>;
    /// Interleaved stereo, at most `free` frames.
    fn write(&mut self, stereo: &[f32]) -> Result<(), String>;
    fn start(&mut self) -> Result<(), String>;
    /// Stops and drops everything queued; the position starts again at 0.
    fn halt(&mut self) -> Result<(), String>;
    /// How much has been heard since the last halt (100 ns), and when that was read.
    fn position(&mut self) -> Result<(i64, Instant), String>;
}

impl Output for Render {
    fn free(&mut self) -> Result<usize, String> {
        Render::free(self)
            .map(|f| f as usize)
            .map_err(|e| e.to_string())
    }
    fn queued(&mut self) -> Result<usize, String> {
        Render::queued(self)
            .map(|f| f as usize)
            .map_err(|e| e.to_string())
    }
    fn write(&mut self, stereo: &[f32]) -> Result<(), String> {
        Render::write(self, stereo).map_err(|e| e.to_string())
    }
    fn start(&mut self) -> Result<(), String> {
        Render::start(self).map_err(|e| e.to_string())
    }
    fn halt(&mut self) -> Result<(), String> {
        Render::halt(self).map_err(|e| e.to_string())
    }
    fn position(&mut self) -> Result<(i64, Instant), String> {
        Render::position(self).map_err(|e| e.to_string())
    }
}

/// Where sound comes from: Media Foundation's AAC decoder, or a fake in tests.
trait Decode {
    /// The rate and channel count of the PCM it gives.
    fn layout(&self) -> (u32, u16);
    fn flush(&mut self) -> Result<(), String>;
    fn decode(&mut self, unit: &[u8], pts: i64, duration: i64) -> Result<Vec<Block>, String>;
    fn drain(&mut self) -> Result<Vec<Block>, String>;
}

impl Decode for AacDecoder {
    fn layout(&self) -> (u32, u16) {
        (self.rate(), self.channels())
    }
    fn flush(&mut self) -> Result<(), String> {
        AacDecoder::flush(self).map_err(|e| e.to_string())
    }
    fn decode(&mut self, unit: &[u8], pts: i64, duration: i64) -> Result<Vec<Block>, String> {
        AacDecoder::decode(self, unit, pts, duration).map_err(|e| e.to_string())
    }
    fn drain(&mut self) -> Result<Vec<Block>, String> {
        AacDecoder::drain(self).map_err(|e| e.to_string())
    }
}

/// The recording time of frame `frame` of a run that starts at `start`.
fn frame_time(start: i64, frame: u64, rate: u32) -> i64 {
    start.saturating_add(to_100ns(frame, rate))
}

/// When an access unit's sound begins, in 100 ns units.
fn unit_time(track: &Track, sample: &Sample) -> i64 {
    to_100ns(
        sample.time.saturating_add_signed(i64::from(sample.cto)),
        track.timescale,
    )
}

/// The gain of the frame at `t` in a run that starts at `start`: zero outside `range`, a
/// linear fade over [`FADE`] inside each of its edges and after the run's start, one
/// elsewhere.
fn gain(t: i64, start: i64, range: Option<Range>) -> f32 {
    let mut distance = t.saturating_sub(start);
    if let Some(range) = range {
        if !range.contains(t) {
            return 0.0;
        }
        distance = distance
            .min(t - range.start)
            .min(range.end.saturating_sub(1) - t);
    }
    (distance as f32 / FADE as f32).clamp(0.0, 1.0)
}

/// Applies [`gain`] to the frames of `stereo`, whose first frame is `first` of a run
/// starting at `start`.
fn shape(stereo: &mut [f32], first: u64, start: i64, rate: u32, range: Option<Range>) {
    for (i, frame) in stereo.as_chunks_mut::<2>().0.iter_mut().enumerate() {
        let g = gain(frame_time(start, first + i as u64, rate), start, range);
        if g < 1.0 {
            *frame = frame.map(|s| s * g);
        }
    }
}

/// Folds a block's channels to stereo: mono is doubled, more than two keep the first two
/// (front left and right in AAC's channel orders).
fn to_stereo(samples: &[f32], channels: usize) -> Vec<f32> {
    match channels {
        2 => samples.to_vec(),
        1 => samples.iter().flat_map(|&s| [s, s]).collect(),
        n => samples.chunks_exact(n).flat_map(|f| [f[0], f[1]]).collect(),
    }
}

#[cfg(test)]
#[derive(Clone, Debug)]
pub(super) struct Written {
    /// Which run (one per start) wrote it.
    pub run: u64,
    /// The run's start, and this write's first frame in it.
    pub start: i64,
    pub first: u64,
    /// Frames still queued in the output just before the run's first write.
    pub queued_before: Option<usize>,
    pub samples: Vec<f32>,
}

/// One run of sound from a start position.
struct Feed {
    start: i64,
    /// The next access unit to decode.
    cursor: usize,
    /// Decoded stereo frames from frame `ready` of the run on.
    queued: VecDeque<f32>,
    ready: u64,
    /// Frames written to the output.
    written: u64,
    drained: bool,
    started: Instant,
    /// The last position read and when it last moved, once the device has begun to play.
    heard: Option<(i64, Instant)>,
}

impl Feed {
    fn queued_frames(&self) -> u64 {
        (self.queued.len() / 2) as u64
    }

    /// Puts a decoded block at its own time: sound before the run's start, or already
    /// queued, is dropped, and a hole before it (a track that starts late, a gap in the
    /// samples) is filled with silence.
    fn place(&mut self, block: &Block, channels: usize, rate: u32) {
        let stereo = to_stereo(&block.samples, channels);
        let frames = (stereo.len() / 2) as i64;
        let offset = block.pts.saturating_sub(self.start) as i128 * i128::from(rate);
        let at = (offset + offset.signum() * 5_000_000) / 10_000_000;
        let at = at as i64;
        let end = (self.ready + self.queued_frames()) as i64;
        if at + frames <= end {
            return;
        }
        if at > end {
            self.queued
                .extend(std::iter::repeat_n(0.0, (at - end) as usize * 2));
        }
        let skip = (end - at).max(0) as usize;
        self.queued.extend(&stereo[skip * 2..]);
    }
}

struct Player<'a, D> {
    track: &'a Track,
    rate: u32,
    channels: usize,
    decoder: D,
    feed: Option<Feed>,
    #[cfg(test)]
    runs: u64,
    #[cfg(test)]
    tap: Option<Arc<Mutex<Vec<Written>>>>,
}

impl<'a, D: Decode> Player<'a, D> {
    /// A player at the rate and in the channels the decoder gives.
    fn new(track: &'a Track, decoder: D) -> Self {
        let (rate, channels) = decoder.layout();
        Self {
            track,
            rate,
            channels: usize::from(channels.max(1)),
            decoder,
            feed: None,
            #[cfg(test)]
            runs: 0,
            #[cfg(test)]
            tap: None,
        }
    }

    /// Starts a run at `at`: the output is halted (nothing queued before is heard), the
    /// decoder flushed, the output filled from `at` and started.
    fn begin(
        &mut self,
        at: i64,
        output: &mut impl Output,
        read: &mut impl FnMut(&Sample) -> io::Result<Vec<u8>>,
        range: Option<Range>,
    ) -> Result<(), String> {
        self.feed = None;
        output.halt()?;
        let queued = output.queued()?;
        if queued != 0 {
            return Err(format!("the output kept {queued} frames after a reset"));
        }
        self.decoder.flush()?;
        let samples = &self.track.samples;
        // The unit holding `at`, and one before it for the decoder's overlap.
        let holding = samples
            .partition_point(|s| unit_time(self.track, s) <= at)
            .saturating_sub(1);
        self.feed = Some(Feed {
            start: at,
            cursor: holding.saturating_sub(1),
            queued: VecDeque::new(),
            ready: 0,
            written: 0,
            drained: false,
            started: Instant::now(),
            heard: None,
        });
        #[cfg(test)]
        {
            self.runs += 1;
        }
        self.fill(output, read, range)?;
        output.start()?;
        if let Some(feed) = &mut self.feed {
            feed.started = Instant::now();
        }
        Ok(())
    }

    fn stop(&mut self) {
        self.feed = None;
    }

    /// Tops the output up from the decoder (silence past the end of the track).
    fn fill(
        &mut self,
        output: &mut impl Output,
        read: &mut impl FnMut(&Sample) -> io::Result<Vec<u8>>,
        range: Option<Range>,
    ) -> Result<(), String> {
        let free = output.free()? as u64;
        if free == 0 || self.feed.is_none() {
            return Ok(());
        }
        let (rate, channels) = (self.rate, self.channels);
        loop {
            let feed = self.feed.as_mut().expect("a run");
            if feed.queued_frames() >= free || feed.drained {
                break;
            }
            let blocks = match self.track.samples.get(feed.cursor) {
                Some(sample) => {
                    let unit = read(sample).map_err(|e| e.to_string())?;
                    let pts = unit_time(self.track, sample);
                    let duration = to_100ns(u64::from(sample.duration), self.track.timescale);
                    feed.cursor += 1;
                    self.decoder.decode(&unit, pts, duration)?
                }
                None => {
                    feed.drained = true;
                    self.decoder.drain()?
                }
            };
            let feed = self.feed.as_mut().expect("a run");
            for block in &blocks {
                feed.place(block, channels, rate);
            }
        }
        let feed = self.feed.as_mut().expect("a run");
        let take = feed.queued_frames().min(free) as usize;
        let mut chunk: Vec<f32> = feed.queued.drain(..take * 2).collect();
        feed.ready += take as u64;
        chunk.resize(free as usize * 2, 0.0);
        shape(&mut chunk, feed.written, feed.start, rate, range);
        #[cfg(test)]
        let queued_before = if feed.written == 0 {
            Some(output.queued()?)
        } else {
            None
        };
        output.write(&chunk)?;
        let first = feed.written;
        feed.written += free;
        // Frames past the queue are silence; the queue restarts after them.
        feed.ready = feed.ready.max(feed.written);
        #[cfg(test)]
        if let Some(tap) = &self.tap {
            tap.lock().unwrap().push(Written {
                run: self.runs,
                start: feed.start,
                first,
                queued_before,
                samples: chunk,
            });
        }
        #[cfg(not(test))]
        let _ = first;
        Ok(())
    }

    /// Tops the output up and reads its position at `now`: the device's clock once sound
    /// is heard. A device that never starts, or stops moving after it did, is an error.
    fn pump(
        &mut self,
        output: &mut impl Output,
        read: &mut impl FnMut(&Sample) -> io::Result<Vec<u8>>,
        range: Option<Range>,
        now: Instant,
    ) -> Result<Option<PreviewClock>, String> {
        if self.feed.is_none() {
            return Ok(None);
        }
        self.fill(output, read, range)?;
        let (heard, at) = output.position()?;
        let feed = self.feed.as_mut().expect("a run");
        match feed.heard {
            None if heard <= 0 => {
                if now.saturating_duration_since(feed.started) > STALL {
                    return Err("the output did not begin to play".into());
                }
                return Ok(None);
            }
            Some((last, since)) if heard <= last => {
                if now.saturating_duration_since(since) > FROZEN {
                    return Err("the output stopped playing".into());
                }
                // Standing still for now: no new reading.
                return Ok(None);
            }
            _ => feed.heard = Some((heard, now)),
        }
        Ok(Some(PreviewClock {
            started: at,
            pts: feed.start.saturating_add(heard),
            lead: Duration::ZERO,
        }))
    }
}

/// What the worker knows of the play it serves.
struct Play {
    /// Where and when its current run began, for the time now without a reading.
    origin: (Instant, i64),
    last: Option<PreviewClock>,
    /// A stream is running for it.
    running: bool,
    /// The one immediate retry after a failure has been spent.
    retried: bool,
}

impl Play {
    /// The recording time now: by the device's last reading, else from where the run began.
    fn now(&self, now: Instant) -> i64 {
        self.last.map_or_else(
            || {
                let (when, at) = self.origin;
                at.saturating_add((now.saturating_duration_since(when).as_nanos() / 100) as i64)
            },
            |clock| clock.media_time_now(now),
        )
    }
}

/// What a run needs, opened as late as possible and kept between runs.
struct Parts<'a> {
    stream: &'a Stream,
    track: &'a Track,
    path: &'a Path,
    file: Option<File>,
    player: Option<Player<'a, AacDecoder>>,
    device: Option<Render>,
    #[cfg(test)]
    tap: Arc<Mutex<Vec<Written>>>,
}

impl Parts<'_> {
    /// Opens what a run needs and starts one at `at`. False when the preview has to go
    /// on silently.
    fn begin(&mut self, at: i64, range: Option<Range>) -> bool {
        let opened = (|| -> Result<(), String> {
            if self.file.is_none() {
                self.file = Some(File::open(self.path).map_err(|e| e.to_string())?);
            }
            if self.player.is_none() {
                let s = self.stream;
                let decoder = AacDecoder::new(&s.config, s.rate, s.channels)
                    .map_err(|e| format!("AAC decoder: {e}"))?;
                #[allow(unused_mut)]
                let mut created = Player::new(self.track, decoder);
                #[cfg(test)]
                {
                    created.tap = Some(Arc::clone(&self.tap));
                }
                self.player = Some(created);
            }
            if self.device.is_none() {
                let rate = self.player.as_ref().expect("made above").rate;
                self.device = Some(Render::open(rate).map_err(|e| format!("output: {e}"))?);
            }
            Ok(())
        })();
        if let Err(error) = opened {
            eprintln!("preview sound: {error}; playing without sound");
            self.device = None;
            return false;
        }
        let (Some(player), Some(render), Some(file)) = (
            self.player.as_mut(),
            self.device.as_mut(),
            self.file.as_mut(),
        ) else {
            return false;
        };
        match player.begin(at, render, &mut |s| read_sample(file, s), range) {
            Ok(()) => true,
            Err(error) => {
                eprintln!("preview sound: {error}; playing without sound");
                self.stop();
                false
            }
        }
    }

    /// Ends the run and closes the device.
    fn stop(&mut self) {
        self.device = None;
        if let Some(player) = self.player.as_mut() {
            player.stop();
        }
    }

    fn pump(&mut self, range: Option<Range>) -> Result<Option<PreviewClock>, String> {
        let (Some(player), Some(render), Some(file)) = (
            self.player.as_mut(),
            self.device.as_mut(),
            self.file.as_mut(),
        ) else {
            return Err("the stream is gone".into());
        };
        player.pump(render, &mut |s| read_sample(file, s), range, Instant::now())
    }
}

/// The worker: waits for commands, and while playing for the device's periods.
fn run(shared: &Shared, path: PathBuf, movie: &Movie, stream: &Stream, heard: &dyn Fn()) {
    let _apartment = match Apartment::enter() {
        Ok(apartment) => apartment,
        Err(error) => {
            eprintln!("preview sound: Media Foundation: {error}; the preview is silent");
            return idle(shared);
        }
    };
    let watch = DeviceWatch::new(Arc::clone(&shared.wake))
        .inspect_err(|e| eprintln!("preview sound: no device watch ({e}); a new default output is taken at the next play"))
        .ok();
    let changed = || watch.as_ref().is_some_and(DeviceWatch::changed);
    let mut parts = Parts {
        stream,
        track: &movie.tracks[stream.track],
        path: &path,
        file: None,
        player: None,
        device: None,
        #[cfg(test)]
        tap: Arc::clone(&shared.tap),
    };
    let mut served = 0;
    let mut play: Option<Play> = None;
    loop {
        let command = *shared.command.lock().unwrap();
        if command.closed {
            break;
        }
        let now = Instant::now();
        let mut begin_at = None;
        if command.generation != served {
            served = command.generation;
            // The flush comes first: nothing queued for the old place may be heard.
            if let Some(render) = parts.device.as_mut()
                && let Err(error) = Output::halt(render)
            {
                eprintln!("preview sound: {error}; the output is closed");
                parts.device = None;
            }
            if let Some(player) = parts.player.as_mut() {
                player.stop();
            }
            if changed() {
                // The default output changed while paused: this play opens the new one.
                parts.device = None;
            }
            play = command.play.map(|at| Play {
                origin: (now, at),
                last: None,
                running: false,
                retried: false,
            });
            begin_at = command.play;
        } else if let Some(current) = &play
            && changed()
        {
            eprintln!("preview sound: the default output changed; moving to it");
            parts.stop();
            begin_at = Some(current.now(now));
        }
        if let (Some(at), Some(current)) = (begin_at, play.as_mut()) {
            current.running = parts.begin(at, command.range);
            current.origin = (Instant::now(), at);
            current.last = None;
        }
        if !play.as_ref().is_some_and(|p| p.running) {
            // Paused, or playing silently until a command or a new default output.
            if edge::wait(&shared.wake, None, None) == Woken::Failed {
                eprintln!("preview sound: waiting failed; the preview is silent from now on");
                break;
            }
            continue;
        }
        let woken = edge::wait(&shared.wake, parts.device.as_ref(), Some(WATCH));
        if woken == Woken::Wake {
            // A command or a device change: looked at first.
            continue;
        }
        let result = if woken == Woken::Failed {
            Err("waiting for the device failed".to_string())
        } else {
            parts.pump(shared.command.lock().unwrap().range)
        };
        let current = play.as_mut().expect("a running play");
        match result {
            Ok(Some(clock)) => {
                let first = current.last.is_none();
                current.last = Some(clock);
                shared.publish(served, clock);
                if first {
                    current.retried = false;
                    heard();
                }
            }
            Ok(None) => {}
            Err(error) => {
                parts.stop();
                current.running = false;
                if current.retried {
                    eprintln!(
                        "preview sound: {error}; the picture goes on with the silent clock until the default output changes"
                    );
                } else {
                    eprintln!("preview sound: {error}; trying the default output once more");
                    current.retried = true;
                    let at = current.now(Instant::now());
                    current.running = parts.begin(at, command.range);
                    current.origin = (Instant::now(), at);
                    current.last = None;
                }
            }
        }
    }
    // The stream goes before the watch, and both before the wake event they may set.
    drop(parts);
    drop(watch);
}

/// Without Media Foundation the worker only waits to be closed.
fn idle(shared: &Shared) {
    while !shared.command.lock().unwrap().closed {
        if edge::wait(&shared.wake, None, None) == Woken::Failed {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_mux::movie::Sample;

    const RATE: u32 = 1000;

    /// An output that records what happens to it, playing back as fast as asked.
    #[derive(Default)]
    struct FakeOutput {
        capacity: usize,
        queued: usize,
        heard: i64,
        running: bool,
        log: Vec<String>,
        written: Vec<f32>,
    }

    impl Output for FakeOutput {
        fn free(&mut self) -> Result<usize, String> {
            Ok(self.capacity - self.queued)
        }
        fn queued(&mut self) -> Result<usize, String> {
            Ok(self.queued)
        }
        fn write(&mut self, stereo: &[f32]) -> Result<(), String> {
            self.log.push(format!("write {}", stereo.len() / 2));
            self.queued += stereo.len() / 2;
            self.written.extend_from_slice(stereo);
            Ok(())
        }
        fn start(&mut self) -> Result<(), String> {
            self.log.push("start".into());
            self.running = true;
            Ok(())
        }
        fn halt(&mut self) -> Result<(), String> {
            self.log.push("halt".into());
            self.running = false;
            self.queued = 0;
            self.heard = 0;
            self.written.clear();
            Ok(())
        }
        fn position(&mut self) -> Result<(i64, Instant), String> {
            Ok((self.heard, Instant::now()))
        }
    }

    impl FakeOutput {
        /// The device plays `frames`.
        fn play(&mut self, frames: usize) {
            self.queued -= frames.min(self.queued);
            self.heard += to_100ns(frames as u64, RATE);
        }
    }

    /// A mono "decoder" whose unit `i` (its first byte) decodes to `UNIT` frames of value
    /// `i + 1`, held back one unit as Media Foundation's is.
    #[derive(Default)]
    struct FakeDecoder {
        held: Option<(i64, f32)>,
        log: Vec<String>,
    }

    const UNIT: u32 = 100;

    impl Decode for FakeDecoder {
        fn layout(&self) -> (u32, u16) {
            (RATE, 1)
        }
        fn flush(&mut self) -> Result<(), String> {
            self.log.push("flush".into());
            self.held = None;
            Ok(())
        }
        fn decode(&mut self, unit: &[u8], pts: i64, _: i64) -> Result<Vec<Block>, String> {
            self.log.push(format!("decode {}", unit[0]));
            let out = self.held.take().map(|(pts, v)| Block {
                pts,
                samples: vec![v; UNIT as usize],
            });
            self.held = Some((pts, f32::from(unit[0]) + 1.0));
            Ok(out.into_iter().collect())
        }
        fn drain(&mut self) -> Result<Vec<Block>, String> {
            self.log.push("drain".into());
            Ok(self
                .held
                .take()
                .map(|(pts, v)| Block {
                    pts,
                    samples: vec![v; UNIT as usize],
                })
                .into_iter()
                .collect())
        }
    }

    /// Ten units of 100 frames at 1000 Hz (0.1 s each), the first starting at `delay`
    /// frames.
    fn track(delay: u64) -> Track {
        Track {
            id: 2,
            kind: Kind::Audio,
            timescale: RATE,
            width: 0,
            height: 0,
            entry: Vec::new(),
            samples: (0..10)
                .map(|i| Sample {
                    offset: i,
                    size: 1,
                    time: delay + i * u64::from(UNIT),
                    duration: UNIT,
                    cto: 0,
                    key: true,
                })
                .collect(),
        }
    }

    fn read(sample: &Sample) -> io::Result<Vec<u8>> {
        Ok(vec![sample.offset as u8])
    }

    /// Left channel of the written frames.
    fn left(samples: &[f32]) -> Vec<f32> {
        samples.iter().step_by(2).copied().collect()
    }

    #[test]
    fn a_run_starts_at_its_own_frame_with_the_unit_before_as_pre_roll() {
        let track = track(0);
        let mut player = Player::new(&track, FakeDecoder::default());
        let mut output = FakeOutput {
            capacity: 150,
            ..Default::default()
        };
        // 0.25 s: inside unit 2 (frames 200..300), 50 frames in.
        player
            .begin(2_500_000, &mut output, &mut read, None)
            .unwrap();
        assert_eq!(player.decoder.log[..3], ["flush", "decode 1", "decode 2"]);
        assert_eq!(output.log, ["halt", "write 150", "start"]);
        let heard = left(&output.written);
        assert_eq!(heard.len(), 150);
        // Frames 250..300 of unit 2, then unit 3, faded in over the first 3 ms.
        for (got, want) in heard[..3].iter().zip([0.0, 1.0, 2.0]) {
            assert!((got - want).abs() < 1e-5, "{:?}", &heard[..3]);
        }
        assert!(heard[3..50].iter().all(|&s| s == 3.0), "{:?}", &heard[..60]);
        assert!(heard[50..].iter().all(|&s| s == 4.0));
    }

    #[test]
    fn a_new_run_flushes_before_writing_so_no_old_sound_is_heard() {
        let track = track(0);
        let mut player = Player::new(&track, FakeDecoder::default());
        let mut output = FakeOutput {
            capacity: 120,
            ..Default::default()
        };
        player.begin(0, &mut output, &mut read, None).unwrap();
        output.play(60);
        assert!(
            player
                .pump(&mut output, &mut read, None, Instant::now())
                .unwrap()
                .is_some()
        );
        assert_eq!(output.queued, 120);
        // A seek to 0.7 s: halted, flushed, and only unit 7's sound is written.
        player.decoder.log.clear();
        output.log.clear();
        player
            .begin(7_000_000, &mut output, &mut read, None)
            .unwrap();
        assert_eq!(output.log, ["halt", "write 120", "start"]);
        assert_eq!(player.decoder.log[..2], ["flush", "decode 6"]);
        assert!(left(&output.written)[3..100].iter().all(|&s| s == 8.0));
        // Before the new run is heard, it publishes no clock; then the device's.
        assert!(
            player
                .pump(&mut output, &mut read, None, Instant::now())
                .unwrap()
                .is_none()
        );
        output.play(30);
        let clock = player
            .pump(&mut output, &mut read, None, Instant::now())
            .unwrap()
            .unwrap();
        assert_eq!(clock.pts, 7_000_000 + 300_000);
    }

    #[test]
    fn late_tracks_and_the_end_of_the_sound_are_silence_and_the_clock_runs_on() {
        // The track starts 30 frames late: those play as silence.
        let track = track(30);
        let mut player = Player::new(&track, FakeDecoder::default());
        let mut output = FakeOutput {
            capacity: 100,
            ..Default::default()
        };
        player.begin(0, &mut output, &mut read, None).unwrap();
        let heard = left(&output.written);
        assert!(heard[..30].iter().all(|&s| s == 0.0));
        assert!(heard[30..].iter().all(|&s| s == 1.0));
        // Near the end (unit 9 holds 0.93..1.03 s): its sound, then silence after the drain.
        player
            .begin(10_000_000, &mut output, &mut read, None)
            .unwrap();
        let heard = left(&output.written);
        assert!(
            heard[3..30].iter().all(|&s| s == 10.0),
            "{:?}",
            &heard[..40]
        );
        assert!(heard[30..].iter().all(|&s| s == 0.0));
        assert!(player.decoder.log.ends_with(&["drain".into()]));
        for _ in 0..3 {
            output.play(100);
            let clock = player
                .pump(&mut output, &mut read, None, Instant::now())
                .unwrap()
                .unwrap();
            assert!(clock.pts > 10_000_000);
        }
        assert_eq!(output.written.len(), 400 * 2);
    }

    #[test]
    fn sound_outside_the_kept_range_is_silent_to_the_frame_and_its_edges_fade() {
        let range = Range {
            start: 1_000_000,
            end: 2_000_000,
        };
        let run = -1_000_000;
        // Outside: silent, at both edges to the frame.
        assert_eq!(gain(999_999, run, Some(range)), 0.0);
        assert_eq!(gain(2_000_000, run, Some(range)), 0.0);
        // At the in point the fade starts from zero; half way through it, half.
        assert_eq!(gain(1_000_000, run, Some(range)), 0.0);
        assert_eq!(gain(1_000_000 + FADE / 2, run, Some(range)), 0.5);
        assert_eq!(gain(1_000_000 + FADE, run, Some(range)), 1.0);
        assert_eq!(gain(1_500_000, run, Some(range)), 1.0);
        // Before the out point it fades to the last kept tick.
        assert_eq!(gain(2_000_000 - 1 - FADE / 2, run, Some(range)), 0.5);
        assert_eq!(gain(2_000_000 - 1, run, Some(range)), 0.0);
        // A run fades in from its own start, with or without a range.
        assert_eq!(gain(500_000, 500_000, None), 0.0);
        assert_eq!(gain(500_000 + FADE / 2, 500_000, None), 0.5);
        assert_eq!(gain(900_000, 500_000, None), 1.0);

        // In a run, the range is applied as written, so the clock still runs through it.
        let track = track(0);
        let mut player = Player::new(&track, FakeDecoder::default());
        let mut output = FakeOutput {
            capacity: 300,
            ..Default::default()
        };
        player
            .begin(0, &mut output, &mut read, Some(range))
            .unwrap();
        let heard = left(&output.written);
        assert_eq!(heard.len(), 300);
        assert!(heard[..101].iter().all(|&s| s == 0.0));
        assert!((heard[101] - 2.0 / 3.0).abs() < 1e-6);
        assert!(heard[103..197].iter().all(|&s| s == 2.0));
        assert!(heard[197] > heard[198] && heard[198] > heard[199] && heard[199] > 0.0);
        assert!(heard[200..].iter().all(|&s| s == 0.0));
        // An edit moves the range for what is written next; the worker is not woken.
        let sound = Sound::detached();
        sound.play(0, range);
        let moved = Range { start: 0, end: 10 };
        sound.set_kept_range(moved);
        assert_eq!(sound.kept_range(), Some(moved));
    }

    #[test]
    fn a_device_that_stops_moving_after_it_began_is_an_error() {
        let track = track(0);
        let mut player = Player::new(&track, FakeDecoder::default());
        let mut output = FakeOutput {
            capacity: 100,
            ..Default::default()
        };
        player.begin(0, &mut output, &mut read, None).unwrap();
        let start = Instant::now();
        output.play(20);
        assert!(
            player
                .pump(&mut output, &mut read, None, start)
                .unwrap()
                .is_some()
        );
        // Standing still a moment is not yet a failure, and gives no new reading.
        let later = start + Duration::from_millis(200);
        assert!(
            player
                .pump(&mut output, &mut read, None, later)
                .unwrap()
                .is_none()
        );
        // Moving again is fine.
        output.play(20);
        let moved = player
            .pump(&mut output, &mut read, None, later)
            .unwrap()
            .unwrap();
        assert_eq!(moved.pts, 400_000);
        // Frozen past the limit: the run ends with an error.
        let frozen = later + FROZEN + Duration::from_millis(1);
        let error = player
            .pump(&mut output, &mut read, None, frozen)
            .unwrap_err();
        assert!(error.contains("stopped"), "{error}");
        // A device that never begins is caught as well.
        player.begin(0, &mut output, &mut read, None).unwrap();
        let never = Instant::now() + STALL + Duration::from_millis(1);
        assert!(player.pump(&mut output, &mut read, None, never).is_err());
    }

    #[test]
    fn stereo_folding_keeps_the_front_pair() {
        assert_eq!(to_stereo(&[1., 2.], 1), [1., 1., 2., 2.]);
        assert_eq!(to_stereo(&[1., 2., 3., 4., 5., 6.], 3), [1., 2., 4., 5.]);
    }

    #[test]
    fn a_stale_generation_never_answers_for_the_clock() {
        let sound = Sound::detached();
        let clock = PreviewClock {
            started: Instant::now(),
            pts: 5,
            lead: Duration::ZERO,
        };
        let whole = Range { start: 0, end: 100 };
        sound.play(0, whole);
        assert!(sound.clock().is_none());
        sound.shared.publish(1, clock);
        assert_eq!(sound.clock(), Some(clock));
        // Paused: the old run's clock is gone, and a late publish for it is ignored.
        sound.pause();
        assert!(sound.clock().is_none());
        sound.shared.publish(1, clock);
        assert!(sound.clock().is_none());
        // A pause while paused starts no generation.
        sound.pause();
        assert_eq!(sound.shared.command.lock().unwrap().generation, 2);
        sound.play(10, whole);
        sound.shared.publish(3, clock);
        assert_eq!(sound.clock(), Some(clock));
    }
}
