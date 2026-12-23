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
//! worker halts and resets the stream before it primes a new position, and a clock published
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
//! **Kept range.** The trim's kept range comes with every play. An edit during playback starts a new
//! generation. Sound outside the range is written as silence, frame by frame, so
//! the clock still runs through it, with a few milliseconds of fade at its edges and at the
//! start of every run.
//!
//! **Waveform.** [`outline`] decodes the track once more, on a worker of its own, into the least
//! and the most of each of at most [`COLUMNS`] parts of the recording. A long recording is
//! sampled, so the work and the memory have a bound whatever its length.

use super::{playback::PreviewClock, trim::Range};
use mdcap_media::sound::{
    self as edge, AacDecoder, Apartment, Block, DeviceWatch, Render, Wake, Woken,
};
use mdcap_mux::{
    aac,
    movie::{Kind, Movie, Sample, Track, to_100ns},
    reader::read_sample,
};
use mdshared_ui::waveform::{PeakBuilder, Peaks};
use std::{
    collections::VecDeque,
    fs::File,
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread,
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

type Status<'a> = dyn Fn(Option<u64>, Result<(), String>) + 'a;

#[derive(Clone, Copy, Default)]
struct Command {
    generation: u64,
    play: Option<(PreviewClock, Range)>,
    fade: bool,
}

#[derive(Default)]
struct Published {
    generation: u64,
    clock: Option<PreviewClock>,
}

struct Shared {
    command: Mutex<Command>,
    closed: AtomicBool,
    published: Mutex<Published>,
    wake: Arc<Wake>,
    #[cfg(test)]
    tap: Arc<Mutex<Vec<Written>>>,
}

impl Shared {
    fn new() -> io::Result<Self> {
        Ok(Self {
            command: Mutex::default(),
            closed: AtomicBool::new(false),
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

    fn current(&self, generation: u64) -> bool {
        !self.closed.load(Ordering::Acquire)
            && self.command.lock().unwrap().generation == generation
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
    fn find(movie: &Movie) -> Result<Option<Self>, String> {
        let Some((track, entry)) = movie
            .tracks
            .iter()
            .enumerate()
            .find(|(_, t)| t.kind == Kind::Audio && !t.samples.is_empty())
            .map(|(i, t)| (i, &t.entry))
        else {
            return Ok(None);
        };
        let config = aac::config_from_entry(entry).map_err(|e| e.to_string())?;
        let parsed = aac::parse_config(&config).map_err(|e| e.to_string())?;
        Ok(Some(Self {
            track,
            config,
            rate: parsed.sample_rate,
            channels: parsed.channels,
        }))
    }
}

/// The editor's side of the sound worker.
pub(super) struct Sound {
    shared: Arc<Shared>,
    /// Disconnected when the worker has ended.
    ended: Option<Receiver<()>>,
}

impl Sound {
    /// The sound of `movie`, or `None` when it has no populated sound track.
    /// The worker starts asleep; nothing opens a device before the first [`play`](Self::play).
    /// The worker reports the first reading of a run or a failure with no retry left.
    pub fn start(
        path: PathBuf,
        movie: Arc<Movie>,
        status: impl Fn(Option<u64>, Result<(), String>) + Send + 'static,
    ) -> Result<Option<Self>, String> {
        let Some(stream) = Stream::find(&movie)? else {
            return Ok(None);
        };
        Self::spawn(status, move |worker, status| {
            run(worker, path, &movie, &stream, status)
        })
        .map(Some)
    }

    fn spawn(
        status: impl Fn(Option<u64>, Result<(), String>) + Send + 'static,
        work: impl FnOnce(&Shared, &Status<'_>) + Send + 'static,
    ) -> Result<Self, String> {
        let shared = Arc::new(Shared::new().map_err(|e| e.to_string())?);
        let worker = Arc::clone(&shared);
        let (alive, ended) = mpsc::channel::<()>();
        let thread = thread::Builder::new()
            .name("preview-sound".into())
            .spawn(move || {
                let _alive = alive;
                if catch_unwind(AssertUnwindSafe(|| work(&worker, &status))).is_err() {
                    status(None, Err("The preview sound worker failed.".into()));
                }
            })
            .map_err(|e| e.to_string())?;
        super::track_worker(thread);
        Ok(Self {
            shared,
            ended: Some(ended),
        })
    }

    fn command(&self, change: impl FnOnce(&mut Command) -> bool) {
        let wake = change(&mut self.shared.command.lock().unwrap());
        if wake {
            self.shared.wake.signal();
        }
    }

    /// Plays from the clock's initial position and uses the same wall clock as the UI
    /// if a device needs to be reopened. Whatever was queued is dropped first.
    pub fn play(&self, clock: PreviewClock, range: Range) {
        self.start_play(clock, range, false);
    }

    /// Replaces the PCM for a live edit, muting the old stream before flushing it.
    pub fn reprime(&self, clock: PreviewClock, range: Range) {
        self.start_play(clock, range, true);
    }

    fn start_play(&self, clock: PreviewClock, range: Range, fade: bool) {
        self.command(|c| {
            c.generation += 1;
            c.play = Some((clock, range));
            c.fade = fade;
            true
        });
    }

    /// Stops the stream and drops what it held. Nothing happens when already paused.
    pub fn pause(&self, fade: bool) {
        self.command(|c| {
            let changed = c.play.take().is_some() || (c.fade && !fade);
            if changed {
                c.generation += 1;
                c.fade = fade;
            }
            changed
        });
    }

    pub fn is_current(&self, generation: u64) -> bool {
        self.shared.current(generation)
    }

    pub fn close(&self) {
        self.shared.closed.store(true, Ordering::Release);
        self.shared.wake.signal();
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
        self.play_command().map(|(_, range)| range)
    }

    #[cfg(test)]
    pub fn play_command(&self) -> Option<(PreviewClock, Range)> {
        self.shared.command.lock().unwrap().play
    }

    /// Everything the worker has written to the device, in order.
    #[cfg(test)]
    pub fn written(&self) -> Vec<Written> {
        self.shared.tap.lock().unwrap().clone()
    }
    pub fn close_completion(mut self) -> Option<Receiver<()>> {
        self.close();
        self.ended.take()
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        self.close();
    }
}

/// Used after the window loop exits. A stalled worker remains tracked for process exit.
pub(super) fn wait_for_close(ended: Receiver<()>, deadline: Instant) {
    if ended.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        == Err(RecvTimeoutError::Timeout)
    {
        eprintln!("preview sound: the worker is still in a device call; it ends with the process");
    }
}

/// Where sound goes: the WASAPI stream, or a fake in tests.
trait Output {
    /// Frames it can take now.
    fn free(&mut self) -> Result<usize, String>;
    /// Frames queued and not yet heard.
    fn queued(&mut self) -> Result<usize, String>;
    /// Interleaved stereo, at most `free` frames.
    fn write(&mut self, stereo: &[f32], current: &dyn Fn() -> bool) -> Result<bool, String>;
    fn start(&mut self) -> Result<(), String>;
    /// Stops and drops everything queued; the position starts again at 0.
    fn halt(&mut self, fade: bool) -> Result<(), String>;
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
    fn write(&mut self, stereo: &[f32], current: &dyn Fn() -> bool) -> Result<bool, String> {
        Render::write(self, stereo, current).map_err(|e| e.to_string())
    }
    fn start(&mut self) -> Result<(), String> {
        Render::start(self).map_err(|e| e.to_string())
    }
    fn halt(&mut self, fade: bool) -> Result<(), String> {
        Render::halt(self, fade).map_err(|e| e.to_string())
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

/// The most parts the waveform has: more than a window is wide.
const COLUMNS: usize = 16_384;

/// The most access units the waveform decodes: about 25 minutes of sound. Of a longer recording
/// it takes a run of units, passes over some and takes the next.
const OUTLINE_UNITS: usize = 72_000;
const OUTLINE_RUN: usize = 24;

/// The waveform of a recording `length` long, over the whole of its timeline: a part with no
/// sound is a flat line. `None` without a sound track, when it cannot be decoded, or when
/// `cancel` was set. It decodes on the calling thread, which must not be the window's.
pub(super) fn outline(
    path: &Path,
    movie: &Movie,
    length: i64,
    cancel: &AtomicBool,
) -> Option<Peaks> {
    let stream = Stream::find(movie).ok()??;
    crate::mf::require().ok()?;
    let _apartment = Apartment::enter().ok()?;
    let mut decoder = AacDecoder::new(&stream.config, stream.rate, stream.channels).ok()?;
    let mut file = File::open(path).ok()?;
    let track = &movie.tracks[stream.track];
    outline_of(track, &mut decoder, length, cancel, &mut |s| {
        read_sample(&mut file, s)
    })
}

fn outline_of(
    track: &Track,
    decoder: &mut impl Decode,
    length: i64,
    cancel: &AtomicBool,
    read: &mut impl FnMut(&Sample) -> io::Result<Vec<u8>>,
) -> Option<Peaks> {
    if length <= 0 {
        return None;
    }
    let (rate, channels) = decoder.layout();
    let channels = usize::from(channels.max(1));
    // A part is no shorter than 5 ms, so a short recording has fewer.
    let columns = usize::try_from(length / 50_000)
        .unwrap_or(COLUMNS)
        .clamp(1, COLUMNS);
    let mut parts: Vec<Option<(f32, f32)>> = vec![None; columns];
    let mut put = |block: &Block, from: i64| {
        for (i, frame) in block.samples.chunks(channels).enumerate() {
            let t = frame_time(block.pts, i as u64, rate);
            if t < from.max(0) || t >= length {
                continue;
            }
            let at = (i128::from(t) * columns as i128 / i128::from(length)) as usize;
            let part = parts[at].get_or_insert((f32::INFINITY, f32::NEG_INFINITY));
            for &s in frame {
                *part = (part.0.min(s), part.1.max(s));
            }
        }
    };
    let every = track.samples.len().div_ceil(OUTLINE_UNITS).max(1);
    let runs = track.samples.chunks(OUTLINE_RUN).step_by(every);
    let mut from = 0;
    for (i, run) in runs.enumerate() {
        if i > 0 && every > 1 {
            for block in decoder.drain().ok()? {
                put(&block, from);
            }
            decoder.flush().ok()?;
            // The first unit after a flush lacks the overlap with the one before it.
            from = run.get(1).map_or(0, |s| unit_time(track, s));
        }
        for sample in run {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let unit = read(sample).ok()?;
            let duration = to_100ns(u64::from(sample.duration), track.timescale);
            let pts = unit_time(track, sample);
            for block in decoder.decode(&unit, pts, duration).ok()? {
                put(&block, from);
            }
        }
    }
    for block in decoder.drain().ok()? {
        put(&block, from);
    }
    // What was passed over looks like the sound before it. A part with no sound at all, before a
    // late track, in a hole or after its end, is silent.
    let spacing = to_100ns(
        (OUTLINE_RUN * every) as u64 * track.samples.first().map_or(0, |s| u64::from(s.duration)),
        track.timescale,
    );
    let passed = if every > 1 {
        (i128::from(spacing) * columns as i128 / i128::from(length)) as usize + 1
    } else {
        0
    };
    let mut builder = PeakBuilder::with_capacity(1, columns as u64);
    let mut last = (0, (0., 0.));
    for (at, part) in parts.into_iter().enumerate() {
        let (lo, hi) = match part {
            Some(part) => {
                last = (at, part);
                part
            }
            None if at - last.0 <= passed => last.1,
            None => (0., 0.),
        };
        // One frame of two channels, the least and the most, is one part of the outline.
        builder.push_interleaved(&[lo, hi], 2);
    }
    Some(builder.finish())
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

/// The decoder supplies stereo (including the surround fold-down) or mono.
fn to_stereo(samples: &[f32], channels: usize) -> Vec<f32> {
    match channels {
        2 => samples.to_vec(),
        1 => samples.iter().flat_map(|&s| [s, s]).collect(),
        _ => unreachable!("the preview decoder negotiates mono or stereo"),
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
    /// Decoded stereo runs in order. Gaps live only in their frame positions.
    queued: VecDeque<(u64, VecDeque<f32>)>,
    /// Frames written to the output.
    written: u64,
    drained: bool,
    started: Instant,
    /// The last position read and when it last moved, once the device has begun to play.
    heard: Option<(i64, Instant)>,
}

impl Feed {
    fn queued_end(&self) -> u64 {
        self.queued.back().map_or(self.written, |(first, samples)| {
            first + (samples.len() / 2) as u64
        })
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
        let end = self.queued_end() as i64;
        if at + frames <= end {
            return;
        }
        let skip = (end - at).max(0) as usize;
        let mut samples = VecDeque::from(stereo);
        samples.drain(..skip * 2);
        self.queued.push_back((at.max(end) as u64, samples));
    }

    fn take(&mut self, free: u64) -> Vec<f32> {
        let mut chunk = vec![0.0; free as usize * 2];
        let end = self.written + free;
        while let Some((first, samples)) = self.queued.front_mut() {
            if *first >= end {
                break;
            }
            let take = (end - *first).min((samples.len() / 2) as u64);
            let offset = (*first - self.written) as usize * 2;
            for (out, sample) in chunk[offset..offset + take as usize * 2]
                .iter_mut()
                .zip(samples.drain(..take as usize * 2))
            {
                *out = sample;
            }
            *first += take;
            if samples.is_empty() {
                self.queued.pop_front();
            }
        }
        chunk
    }
}

#[derive(Clone, Copy)]
struct Run<'a> {
    range: Option<Range>,
    current: &'a dyn Fn() -> bool,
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
        run: Run<'_>,
    ) -> Result<bool, String> {
        self.feed = None;
        if !(run.current)() {
            return Ok(false);
        }
        output.halt(false)?;
        let queued = output.queued()?;
        if !(run.current)() {
            return Ok(false);
        }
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
            written: 0,
            drained: false,
            started: Instant::now(),
            heard: None,
        });
        #[cfg(test)]
        {
            self.runs += 1;
        }
        if !self.fill(output, read, run)? || !(run.current)() {
            output.halt(false)?;
            self.stop();
            return Ok(false);
        }
        output.start()?;
        if !(run.current)() {
            output.halt(false)?;
            self.stop();
            return Ok(false);
        }
        if let Some(feed) = &mut self.feed {
            feed.started = Instant::now();
        }
        Ok(true)
    }

    fn stop(&mut self) {
        self.feed = None;
    }

    /// Tops the output up from the decoder (silence past the end of the track).
    fn fill(
        &mut self,
        output: &mut impl Output,
        read: &mut impl FnMut(&Sample) -> io::Result<Vec<u8>>,
        run: Run<'_>,
    ) -> Result<bool, String> {
        if !(run.current)() {
            return Ok(false);
        }
        let free = output.free()? as u64;
        if free == 0 || self.feed.is_none() {
            return Ok(true);
        }
        let (rate, channels) = (self.rate, self.channels);
        loop {
            let feed = self.feed.as_mut().expect("a run");
            if !(run.current)() {
                return Ok(false);
            }
            if feed.queued_end() >= feed.written + free || feed.drained {
                break;
            }
            let blocks = match self.track.samples.get(feed.cursor) {
                Some(sample) => {
                    let unit = read(sample).map_err(|e| e.to_string())?;
                    if !(run.current)() {
                        return Ok(false);
                    }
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
        let mut chunk = feed.take(free);
        shape(&mut chunk, feed.written, feed.start, rate, run.range);
        #[cfg(test)]
        let queued_before = if feed.written == 0 {
            Some(output.queued()?)
        } else {
            None
        };
        if !(run.current)() || !output.write(&chunk, run.current)? {
            return Ok(false);
        }
        let first = feed.written;
        feed.written += free;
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
        Ok(true)
    }

    /// Tops the output up and reads its position at `now`: the device's clock once sound
    /// is heard. A device that never starts, or stops moving after it did, is an error.
    fn pump(
        &mut self,
        output: &mut impl Output,
        read: &mut impl FnMut(&Sample) -> io::Result<Vec<u8>>,
        run: Run<'_>,
        now: Instant,
    ) -> Result<Option<PreviewClock>, String> {
        if self.feed.is_none() || !self.fill(output, read, run)? || !(run.current)() {
            return Ok(None);
        }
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
    /// Exactly the clock the transport started with, including its startup hold.
    fallback: PreviewClock,
    last: Option<PreviewClock>,
    heard_run: bool,
    /// A stream is running for it.
    running: bool,
    /// The one immediate retry after a failure has been spent.
    retried: bool,
}

impl Play {
    fn new(fallback: PreviewClock) -> Self {
        Self {
            fallback,
            last: None,
            heard_run: false,
            running: false,
            retried: false,
        }
    }

    /// The recording time now: by the device's last reading, else from where the run began.
    fn now(&self, now: Instant) -> i64 {
        self.last.unwrap_or(self.fallback).media_time_now(now)
    }

    fn retry(&mut self) -> bool {
        !std::mem::replace(&mut self.retried, true)
    }

    fn observe(&mut self, clock: PreviewClock) -> bool {
        self.last = Some(clock);
        !std::mem::replace(&mut self.heard_run, true)
    }
}

/// The I/O the command loop drives. The loop itself does not own COM objects.
trait WorkerIo {
    fn halt(&mut self, fade: bool);
    fn stop(&mut self);
    /// None if notifications could not be registered.
    fn default_changed(&mut self) -> Option<bool>;
    fn wait(&mut self, timeout: Option<Duration>) -> Woken;
    fn begin(&mut self, at: impl FnOnce() -> i64, run: Run<'_>) -> Result<bool, String>;
    fn pump(&mut self, run: Run<'_>) -> Result<Option<PreviewClock>, String>;
}

/// What a run needs, opened as late as possible and kept between runs.
struct Parts<'a> {
    stream: &'a Stream,
    track: &'a Track,
    path: &'a Path,
    file: Option<File>,
    player: Option<Player<'a, AacDecoder>>,
    device: Option<Render>,
    // Drop the stream before unregistering its worker's device watch.
    watch: Option<DeviceWatch>,
    wake: &'a Wake,
    #[cfg(test)]
    tap: Arc<Mutex<Vec<Written>>>,
}

impl WorkerIo for Parts<'_> {
    fn halt(&mut self, fade: bool) {
        if let Some(render) = self.device.as_mut()
            && let Err(error) = Output::halt(render, fade)
        {
            eprintln!("preview sound: {error}; the output is closed");
            self.device = None;
        }
        if let Some(player) = self.player.as_mut() {
            player.stop();
        }
    }

    fn default_changed(&mut self) -> Option<bool> {
        self.watch.as_ref().map(DeviceWatch::changed)
    }

    fn wait(&mut self, timeout: Option<Duration>) -> Woken {
        let render = self.device.as_ref().filter(|_| timeout.is_some());
        edge::wait(self.wake, render, timeout)
    }

    /// Opens what a run needs, then chooses the position and primes the stream.
    fn begin(&mut self, at: impl FnOnce() -> i64, run: Run<'_>) -> Result<bool, String> {
        if !(run.current)() {
            return Ok(false);
        }
        if self.file.is_none() {
            self.file = Some(File::open(self.path).map_err(|e| e.to_string())?);
        }
        if !(run.current)() {
            return Ok(false);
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
        if !(run.current)() {
            return Ok(false);
        }
        let player = self.player.as_mut().expect("opened above");
        if self.device.is_none() {
            self.device = Some(Render::open(player.rate).map_err(|e| format!("output: {e}"))?);
        }
        let render = self.device.as_mut().expect("opened above");
        let file = self.file.as_mut().expect("opened above");
        player.begin(at(), render, &mut |s| read_sample(file, s), run)
    }

    /// Ends the run and closes the device.
    fn stop(&mut self) {
        self.device = None;
        if let Some(player) = self.player.as_mut() {
            player.stop();
        }
    }

    fn pump(&mut self, run: Run<'_>) -> Result<Option<PreviewClock>, String> {
        let (Some(player), Some(render), Some(file)) = (
            self.player.as_mut(),
            self.device.as_mut(),
            self.file.as_mut(),
        ) else {
            return Err("the stream is gone".into());
        };
        player.pump(render, &mut |s| read_sample(file, s), run, Instant::now())
    }
}

/// The worker: waits for commands, and while playing for the device's periods.
fn run(shared: &Shared, path: PathBuf, movie: &Movie, stream: &Stream, status: &Status<'_>) {
    if let Err(detail) = crate::mf::require() {
        status(None, Err(detail.into()));
        return;
    }
    let _apartment = match Apartment::enter() {
        Ok(apartment) => apartment,
        Err(error) => {
            status(None, Err(format!("Media Foundation: {error}")));
            return;
        }
    };
    let watch = DeviceWatch::new(Arc::clone(&shared.wake))
        .inspect_err(|e| eprintln!("preview sound: no device watch ({e}); a new default output is taken at the next play"))
        .ok();
    let mut parts = Parts {
        stream,
        track: &movie.tracks[stream.track],
        path: &path,
        file: None,
        player: None,
        device: None,
        watch,
        wake: &shared.wake,
        #[cfg(test)]
        tap: Arc::clone(&shared.tap),
    };
    serve(shared, &mut parts, status);
}

fn serve(shared: &Shared, parts: &mut impl WorkerIo, status: &Status<'_>) {
    let mut served = 0;
    let mut play: Option<Play> = None;
    // Some(false) starts a new play at the requested point. Some(true) rejoins the
    // running timeline after an endpoint change or failure.
    let mut start = None;
    while !shared.closed.load(Ordering::Acquire) {
        let command = *shared.command.lock().unwrap();
        if command.generation != served {
            served = command.generation;
            // The flush comes first: nothing queued for the old place may be heard.
            parts.halt(command.fade);
            if command.play.is_some() && parts.default_changed() != Some(false) {
                // Without notifications, a stopped client can't be trusted to be the default.
                parts.stop();
            }
            play = command.play.map(|(clock, _)| Play::new(clock));
            start = play.as_ref().map(|_| false);
        } else if let Some(current) = &mut play
            && parts.default_changed() == Some(true)
        {
            eprintln!("preview sound: the default output changed; moving to it");
            parts.stop();
            current.retried = false;
            start = Some(true);
        }
        if start.is_none() && !play.as_ref().is_some_and(|p| p.running) {
            // Paused, or playing silently until a command or a new default output.
            if parts.wait(None) == Woken::Failed {
                status(None, Err("Waiting for the sound worker failed.".into()));
                break;
            }
            continue;
        }
        let is_current = || shared.current(command.generation);
        let run = Run {
            range: command.play.map(|(_, range)| range),
            current: &is_current,
        };
        let current = play.as_mut().expect("a play to start or pump");
        let result = if let Some(recovering) = start.take() {
            current.running = false;
            current.heard_run = false;
            parts
                .begin(
                    || {
                        if recovering {
                            current.now(Instant::now())
                        } else {
                            current.fallback.pts
                        }
                    },
                    run,
                )
                .map(|running| {
                    current.running = running;
                    None
                })
        } else {
            match parts.wait(Some(WATCH)) {
                Woken::Wake => continue,
                Woken::Failed => Err("waiting for the device failed".into()),
                Woken::Device | Woken::Timeout => parts.pump(run),
            }
        };
        if !is_current() {
            continue;
        }
        match result {
            Ok(Some(clock)) => {
                shared.publish(served, clock);
                if current.observe(clock) {
                    status(Some(served), Ok(()));
                }
            }
            Ok(None) => {}
            Err(error) => {
                parts.stop();
                current.running = false;
                if current.retry() {
                    eprintln!("preview sound: {error}; trying the default output once more");
                    start = Some(true);
                } else {
                    status(Some(served), Err(error));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_mux::movie::Sample;

    const RATE: u32 = 1000;

    fn uncancelled(range: Option<Range>) -> Run<'static> {
        Run {
            range,
            current: &|| true,
        }
    }

    fn clock_at(pts: i64) -> PreviewClock {
        PreviewClock {
            started: Instant::now(),
            pts,
            lead: Duration::ZERO,
        }
    }

    enum TestWake {
        Play,
        Edit,
        Pause,
        DeviceChanged,
        DeviceReady,
        Close,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Call {
        Halt(bool),
        Stop,
        Begin,
        Pump,
    }

    struct FakeParts<'a> {
        sound: &'a Sound,
        changed: Option<bool>,
        waits: VecDeque<(Option<Duration>, TestWake)>,
        starts: VecDeque<Result<bool, String>>,
        calls: Vec<Call>,
    }

    impl WorkerIo for FakeParts<'_> {
        fn halt(&mut self, fade: bool) {
            self.calls.push(Call::Halt(fade));
        }

        fn stop(&mut self) {
            self.calls.push(Call::Stop);
        }

        fn default_changed(&mut self) -> Option<bool> {
            self.changed.as_mut().map(std::mem::take)
        }

        fn wait(&mut self, timeout: Option<Duration>) -> Woken {
            let (expected, wake) = self.waits.pop_front().expect("unexpected wait");
            assert_eq!(timeout, expected);
            let range = Range {
                start: 0,
                end: 10_000_000,
            };
            match wake {
                TestWake::Play => self.sound.play(clock_at(0), range),
                TestWake::Edit => self.sound.reprime(clock_at(500_000), range),
                TestWake::Pause => self.sound.pause(true),
                TestWake::DeviceChanged => self.changed = Some(true),
                TestWake::DeviceReady => return Woken::Device,
                TestWake::Close => self.sound.close(),
            }
            Woken::Wake
        }

        fn begin(&mut self, at: impl FnOnce() -> i64, run: Run<'_>) -> Result<bool, String> {
            assert!((run.current)());
            assert!(at() >= 0);
            self.calls.push(Call::Begin);
            self.starts.pop_front().expect("unexpected begin")
        }

        fn pump(&mut self, _: Run<'_>) -> Result<Option<PreviewClock>, String> {
            self.calls.push(Call::Pump);
            Err("render failed".into())
        }
    }

    #[test]
    fn worker_reopens_without_a_watch_and_waits_indefinitely_while_paused() {
        use Call::{Begin, Halt, Stop};
        use TestWake::{Close, Edit, Pause, Play};
        let sound = Sound::detached();
        let mut parts = FakeParts {
            sound: &sound,
            changed: None,
            waits: [
                (None, Play),
                (Some(WATCH), Edit),
                (Some(WATCH), Pause),
                (None, Play),
                (Some(WATCH), Close),
            ]
            .into(),
            starts: [Ok(true), Ok(true), Ok(true)].into(),
            calls: Vec::new(),
        };
        serve(&sound.shared, &mut parts, &|status, result| {
            panic!("unexpected status {status:?}: {result:?}")
        });
        assert_eq!(
            parts.calls,
            [
                Halt(false),
                Stop,
                Begin, // Open on play.
                Halt(true),
                Stop,
                Begin,      // Fade before re-priming an edit.
                Halt(true), // Pause, then wait with no timeout.
                Halt(false),
                Stop,
                Begin, // Reopen on the next play.
            ]
        );
        assert!(parts.waits.is_empty());
    }

    #[test]
    fn worker_retries_a_begin_failure_and_renews_its_budget_on_default_change() {
        use Call::{Begin, Halt, Pump, Stop};
        use TestWake::{Close, DeviceChanged, DeviceReady, Play};
        let sound = Sound::detached();
        let statuses = std::cell::RefCell::new(Vec::new());
        let mut parts = FakeParts {
            sound: &sound,
            changed: Some(false),
            waits: [
                (None, Play),
                (None, DeviceChanged),
                (Some(WATCH), DeviceReady),
                (None, Close),
            ]
            .into(),
            starts: [
                Err("first open failed".into()),
                Err("first retry failed".into()),
                Err("replacement open failed".into()),
                Ok(true),
            ]
            .into(),
            calls: Vec::new(),
        };
        serve(&sound.shared, &mut parts, &|generation, result| {
            statuses
                .borrow_mut()
                .push((generation, result.unwrap_err()));
        });
        assert_eq!(
            parts.calls,
            [
                Halt(false),
                Begin,
                Stop,
                Begin,
                Stop, // Start and retry both fail.
                Stop,
                Begin,
                Stop,
                Begin, // The new endpoint gets its own retry.
                Pump,
                Stop, // Its retry has been spent.
            ]
        );
        assert_eq!(
            statuses.into_inner(),
            [
                (Some(1), "first retry failed".into()),
                (Some(1), "render failed".into()),
            ]
        );
        assert!(parts.waits.is_empty());
    }

    #[test]
    fn a_worker_panic_reports_a_terminal_sound_failure() {
        let (send, receive) = mpsc::channel();
        let _sound = Sound::spawn(
            move |generation, result| send.send((generation, result)).unwrap(),
            |_, _| panic!("deliberate sound worker panic"),
        )
        .unwrap();
        let (generation, status) = receive.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(generation, None);
        assert_eq!(status.unwrap_err(), "The preview sound worker failed.");
    }

    /// An output that records what happens to it, playing back as fast as asked.
    #[derive(Default)]
    struct FakeOutput {
        capacity: usize,
        queued: usize,
        heard: i64,
        running: bool,
        log: Vec<String>,
        written: Vec<f32>,
        after_write: Option<Box<dyn FnMut()>>,
    }

    impl Output for FakeOutput {
        fn free(&mut self) -> Result<usize, String> {
            Ok(self.capacity - self.queued)
        }
        fn queued(&mut self) -> Result<usize, String> {
            Ok(self.queued)
        }
        fn write(&mut self, stereo: &[f32], current: &dyn Fn() -> bool) -> Result<bool, String> {
            if !current() {
                return Ok(false);
            }
            self.log.push(format!("write {}", stereo.len() / 2));
            self.queued += stereo.len() / 2;
            self.written.extend_from_slice(stereo);
            if let Some(after_write) = &mut self.after_write {
                after_write();
            }
            Ok(true)
        }
        fn start(&mut self) -> Result<(), String> {
            self.log.push("start".into());
            self.running = true;
            Ok(())
        }
        fn halt(&mut self, _: bool) -> Result<(), String> {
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

    /// The fake decoder a tenth as loud, so that its units stay under full scale.
    #[derive(Default)]
    struct Quiet(FakeDecoder);

    impl Quiet {
        fn soften(blocks: Vec<Block>) -> Vec<Block> {
            let soft = |mut block: Block| {
                for s in &mut block.samples {
                    *s /= 20.;
                }
                block
            };
            blocks.into_iter().map(soft).collect()
        }
    }

    impl Decode for Quiet {
        fn layout(&self) -> (u32, u16) {
            self.0.layout()
        }
        fn flush(&mut self) -> Result<(), String> {
            self.0.flush()
        }
        fn decode(&mut self, unit: &[u8], pts: i64, d: i64) -> Result<Vec<Block>, String> {
            self.0.decode(unit, pts, d).map(Self::soften)
        }
        fn drain(&mut self) -> Result<Vec<Block>, String> {
            self.0.drain().map(Self::soften)
        }
    }

    #[test]
    fn the_waveform_lies_on_the_recordings_own_time_and_is_flat_where_there_is_no_sound() {
        // Ten units of 0.1 s that start 0.03 s late, in a recording of 1.5 s.
        let (track, cancel) = (track(30), AtomicBool::new(false));
        let mut decoder = Quiet::default();
        let peaks = outline_of(&track, &mut decoder, 15_000_000, &cancel, &mut read).unwrap();
        let all = peaks.samples();
        assert_eq!(all, 300, "one part each 5 ms");
        let at = |ms: u64| peaks.columns(1, ms / 5..ms / 5 + 1)[0].unwrap();
        assert_eq!(at(10), (0., 0.));
        for unit in 0..10_u64 {
            let loud = (unit + 1) as f32 / 20.;
            for ms in [32, 80, 125] {
                let (lo, hi) = at(unit * 100 + ms);
                assert!(
                    (lo - loud).abs() < 1e-3 && (hi - loud).abs() < 1e-3,
                    "{unit}"
                );
            }
        }
        assert_eq!(at(1200), (0., 0.));
        assert!(
            !decoder.0.log.contains(&"flush".into()),
            "nothing is passed over"
        );
    }

    #[test]
    fn the_waveform_of_a_long_recording_is_sampled_and_a_cancelled_one_is_none() {
        let mut long = track(0);
        let unit = long.samples[0];
        long.samples = (0..OUTLINE_UNITS as u64 * 3)
            .map(|i| Sample {
                offset: i % 9,
                time: i * u64::from(UNIT),
                ..unit
            })
            .collect();
        let length = long.end_100ns();
        let cancel = AtomicBool::new(false);
        let mut units = 0;
        let mut counted = |s: &Sample| {
            units += 1;
            read(s)
        };
        let peaks = outline_of(&long, &mut Quiet::default(), length, &cancel, &mut counted);
        assert!(units <= OUTLINE_UNITS, "{units}");
        let peaks = peaks.unwrap();
        assert_eq!(peaks.samples(), COLUMNS as u64);
        let columns = peaks.columns(COLUMNS, 0..peaks.samples());
        // What was passed over is drawn as loud as what is beside it, not as silence.
        assert!(columns.iter().all(|c| c.unwrap().1 > 0.04));
        cancel.store(true, Ordering::Relaxed);
        assert!(outline_of(&long, &mut Quiet::default(), length, &cancel, &mut read).is_none());
        assert!(outline_of(&long, &mut Quiet::default(), 0, &cancel, &mut read).is_none());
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
            .begin(2_500_000, &mut output, &mut read, uncancelled(None))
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
        player
            .begin(0, &mut output, &mut read, uncancelled(None))
            .unwrap();
        output.play(60);
        assert!(
            player
                .pump(&mut output, &mut read, uncancelled(None), Instant::now())
                .unwrap()
                .is_some()
        );
        assert_eq!(output.queued, 120);
        // A seek to 0.7 s: halted, flushed, and only unit 7's sound is written.
        player.decoder.log.clear();
        output.log.clear();
        player
            .begin(7_000_000, &mut output, &mut read, uncancelled(None))
            .unwrap();
        assert_eq!(output.log, ["halt", "write 120", "start"]);
        assert_eq!(player.decoder.log[..2], ["flush", "decode 6"]);
        assert!(left(&output.written)[3..100].iter().all(|&s| s == 8.0));
        // Before the new run is heard, it publishes no clock; then the device's.
        assert!(
            player
                .pump(&mut output, &mut read, uncancelled(None), Instant::now())
                .unwrap()
                .is_none()
        );
        output.play(30);
        let clock = player
            .pump(&mut output, &mut read, uncancelled(None), Instant::now())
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
        player
            .begin(0, &mut output, &mut read, uncancelled(None))
            .unwrap();
        let heard = left(&output.written);
        assert!(heard[..30].iter().all(|&s| s == 0.0));
        assert!(heard[30..].iter().all(|&s| s == 1.0));
        // Near the end (unit 9 holds 0.93..1.03 s): its sound, then silence after the drain.
        player
            .begin(10_000_000, &mut output, &mut read, uncancelled(None))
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
                .pump(&mut output, &mut read, uncancelled(None), Instant::now())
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
            .begin(0, &mut output, &mut read, uncancelled(Some(range)))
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
        sound.play(clock_at(0), range);
        let moved = Range { start: 0, end: 10 };
        sound.play(clock_at(0), moved);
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
        player
            .begin(0, &mut output, &mut read, uncancelled(None))
            .unwrap();
        let start = Instant::now();
        output.play(20);
        assert!(
            player
                .pump(&mut output, &mut read, uncancelled(None), start)
                .unwrap()
                .is_some()
        );
        // Standing still a moment is not yet a failure, and gives no new reading.
        let later = start + Duration::from_millis(200);
        assert!(
            player
                .pump(&mut output, &mut read, uncancelled(None), later)
                .unwrap()
                .is_none()
        );
        // Moving again is fine.
        output.play(20);
        let moved = player
            .pump(&mut output, &mut read, uncancelled(None), later)
            .unwrap()
            .unwrap();
        assert_eq!(moved.pts, 400_000);
        // Frozen past the limit: the run ends with an error.
        let frozen = later + FROZEN + Duration::from_millis(1);
        let error = player
            .pump(&mut output, &mut read, uncancelled(None), frozen)
            .unwrap_err();
        assert!(error.contains("stopped"), "{error}");
        // A device that never begins is caught as well.
        player
            .begin(0, &mut output, &mut read, uncancelled(None))
            .unwrap();
        let never = Instant::now() + STALL + Duration::from_millis(1);
        assert!(
            player
                .pump(&mut output, &mut read, uncancelled(None), never)
                .is_err()
        );
    }

    #[test]
    fn mono_is_duplicated_and_stereo_keeps_both_channels() {
        assert_eq!(to_stereo(&[1., 2.], 1), [1., 1., 2., 2.]);
        assert_eq!(to_stereo(&[1., 2., 3., 4.], 2), [1., 2., 3., 4.]);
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
        sound.play(clock_at(0), whole);
        assert!(sound.clock().is_none());
        sound.shared.publish(1, clock);
        assert_eq!(sound.clock(), Some(clock));
        // Paused: the old run's clock is gone, and a late publish for it is ignored.
        sound.pause(true);
        assert!(sound.clock().is_none());
        sound.shared.publish(1, clock);
        assert!(sound.clock().is_none());
        // A pause while paused starts no generation.
        sound.pause(true);
        assert_eq!(sound.shared.command.lock().unwrap().generation, 2);
        sound.play(clock_at(10), whole);
        sound.shared.publish(3, clock);
        assert_eq!(sound.clock(), Some(clock));
    }

    #[test]
    fn a_seek_during_a_blocked_read_cancels_old_pcm_and_start() {
        let sound = Sound::detached();
        let range = Range {
            start: 0,
            end: 10_000_000,
        };
        sound.play(clock_at(0), range);
        let (entered, waiting) = mpsc::channel();
        let (resume, blocked) = mpsc::channel();
        thread::scope(|scope| {
            let shared = &sound.shared;
            let worker = scope.spawn(move || {
                let track = track(0);
                let mut player = Player::new(&track, FakeDecoder::default());
                let mut output = FakeOutput {
                    capacity: 60,
                    ..FakeOutput::default()
                };
                let mut first_read = true;
                let mut read = |s: &Sample| {
                    if std::mem::take(&mut first_read) {
                        entered.send(()).unwrap();
                        blocked.recv_timeout(Duration::from_secs(2)).unwrap();
                    }
                    Ok(vec![s.offset as u8])
                };
                let old = Run {
                    range: Some(range),
                    current: &|| shared.current(1),
                };
                assert!(!player.begin(0, &mut output, &mut read, old).unwrap());
                assert!(
                    output.log.iter().all(|call| call == "halt"),
                    "{:?}",
                    output.log
                );
                let new = Run {
                    range: Some(range),
                    current: &|| shared.current(2),
                };
                assert!(
                    player
                        .begin(
                            4_000_000,
                            &mut output,
                            &mut |s| Ok(vec![s.offset as u8]),
                            new
                        )
                        .unwrap()
                );
                assert_eq!(output.written[20], 5.0);
            });
            waiting.recv_timeout(Duration::from_secs(2)).unwrap();
            sound.play(clock_at(4_000_000), range);
            resume.send(()).unwrap();
            worker.join().unwrap();
        });
    }

    #[test]
    fn a_new_range_flushes_priming_before_start_and_masks_the_new_buffer() {
        let sound = std::rc::Rc::new(Sound::detached());
        let whole = Range {
            start: 0,
            end: 10_000_000,
        };
        let shortened = Range {
            start: 0,
            end: 600_000,
        };
        sound.play(clock_at(0), whole);
        let editing = std::rc::Rc::clone(&sound);
        let old = Run {
            range: Some(whole),
            current: &|| sound.is_current(1),
        };
        let mut output = FakeOutput {
            capacity: 100,
            after_write: Some(Box::new(move || {
                editing.play(clock_at(250_000), shortened);
            })),
            ..FakeOutput::default()
        };
        let track = track(0);
        let mut player = Player::new(&track, FakeDecoder::default());
        let mut read = |s: &Sample| Ok(vec![s.offset as u8]);
        assert!(!player.begin(0, &mut output, &mut read, old).unwrap());
        assert_eq!(output.queued, 0);
        assert!(!output.running);
        assert!(output.log.iter().all(|call| call != "start"));
        output.after_write = None;
        let new = Run {
            range: Some(shortened),
            current: &|| sound.is_current(2),
        };
        assert!(player.begin(250_000, &mut output, &mut read, new).unwrap());
        assert!(output.written[20] > 0.0);
        assert!(output.written[70..].iter().all(|&s| s == 0.0));
    }

    #[test]
    fn shortening_the_range_replaces_queued_pcm_on_a_running_output() {
        let sound = Sound::detached();
        let track = track(0);
        let mut player = Player::new(&track, FakeDecoder::default());
        let mut output = FakeOutput {
            capacity: 100,
            ..FakeOutput::default()
        };
        let original = Range {
            start: 0,
            end: 10_000_000,
        };
        let trimmed = Range {
            start: 0,
            end: 600_000,
        };
        let old = Run {
            range: Some(original),
            current: &|| sound.is_current(1),
        };
        let mut read = |s: &Sample| Ok(vec![s.offset as u8]);
        sound.play(clock_at(0), original);
        assert!(player.begin(0, &mut output, &mut read, old).unwrap());
        output.play(25);
        assert_eq!(output.queued, 75);
        assert!(output.written[120..].iter().any(|&s| s > 0.0));
        sound.play(clock_at(250_000), trimmed);
        assert!(!(old.current)());
        let new = Run {
            range: Some(trimmed),
            current: &|| sound.is_current(2),
        };
        assert!(player.begin(250_000, &mut output, &mut read, new).unwrap());
        assert!(output.written[20] > 0.0);
        assert!(output.written[70..].iter().all(|&s| s == 0.0));
    }

    #[test]
    fn closing_sound_has_a_deadline_even_with_the_command_lock_held() {
        let mut sound = Sound::detached();
        let shared = Arc::clone(&sound.shared);
        let (locked, wait_for_lock) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let (alive, ended) = mpsc::channel();
        sound.ended = Some(ended);
        let worker = thread::spawn(move || {
            let _alive = alive;
            let _command = shared.command.lock().unwrap();
            locked.send(()).unwrap();
            let _ = blocked.recv_timeout(Duration::from_secs(2));
        });
        wait_for_lock.recv_timeout(Duration::from_secs(2)).unwrap();
        let shared = Arc::clone(&sound.shared);
        let now = Instant::now();
        wait_for_close(
            sound.close_completion().unwrap(),
            now + Duration::from_millis(20),
        );
        assert!(now.elapsed() < Duration::from_secs(1));
        assert!(shared.closed.load(Ordering::Acquire));
        release.send(()).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn recovery_shares_the_startup_hold() {
        let now = Instant::now();
        let play = Play::new(PreviewClock {
            started: now + Duration::from_millis(500),
            ..clock_at(1_000_000)
        });
        assert_eq!(play.now(now + Duration::from_millis(400)), 1_000_000);
        assert_eq!(play.now(now + Duration::from_millis(1100)), 7_000_000);
    }

    #[test]
    fn advancing_once_does_not_restore_the_retry_budget() {
        let now = Instant::now();
        let mut play = Play::new(clock_at(1_000_000));
        assert!(play.retry(), "an initial failure may retry");
        let device = PreviewClock {
            started: now + Duration::from_millis(1100),
            ..clock_at(6_000_000)
        };
        assert!(play.observe(device));
        assert!(!play.retry(), "one moving reading cannot replenish a retry");
        assert_eq!(play.now(now + Duration::from_millis(1200)), 7_000_000);
    }

    #[test]
    fn long_silence_keeps_only_the_next_pcm_block_in_memory() {
        let track = track(3_600 * u64::from(RATE));
        let mut player = Player::new(&track, FakeDecoder::default());
        let mut output = FakeOutput {
            capacity: 60,
            ..FakeOutput::default()
        };
        let mut read = |s: &Sample| Ok(vec![s.offset as u8]);
        assert!(
            player
                .begin(0, &mut output, &mut read, uncancelled(None))
                .unwrap()
        );
        let feed = player.feed.as_ref().unwrap();
        let (first, samples) = &feed.queued[0];
        assert_eq!(*first, 3_600 * u64::from(RATE));
        assert_eq!(samples.len(), 2 * UNIT as usize);
        assert_eq!(output.written, vec![0.0; 120]);
    }

    #[test]
    fn unsupported_audio_and_no_audio_are_distinct() {
        assert!(matches!(Stream::find(&Movie { tracks: vec![] }), Ok(None)));
        assert!(
            Stream::find(&Movie {
                tracks: vec![track(0)]
            })
            .is_err()
        );
    }
}
