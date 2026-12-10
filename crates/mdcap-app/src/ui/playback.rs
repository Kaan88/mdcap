//! A single decoder worker per window with one request in flight.

use mdcap_media::decoder::{
    Backend, Converter, Crop, DecodeError, Decoded, Decoder, Factory, Packet, PictureError,
};
use mdcap_mux::{
    avc::DecoderConfig,
    entry::visual_aperture,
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
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub(super) const QUEUE_DEPTH: usize = 3;

#[derive(Clone, Copy)]
pub(super) struct PreviewClock {
    pub started: Instant,
    pub pts: i64,
}

impl PreviewClock {
    /// The recording timestamp at a monotonic instant, including while video falls behind.
    /// R24 can use this mapping to schedule audio on the same timebase.
    pub fn media_time_now(self, now: Instant) -> i64 {
        let elapsed = now.saturating_duration_since(self.started).as_nanos() / 100;
        self.pts
            .saturating_add(elapsed.min(i64::MAX as u128) as i64)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Action {
    Seek(i64),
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
    pending: Mutex<Option<Request>>,
    clock: Mutex<Option<(PreviewClock, Duration)>>,
    generation: AtomicU64,
    closed: AtomicBool,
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
                .media_time_now(Instant::now())
                .saturating_sub((refresh.as_nanos() / 100) as i64),
        )
    }
}

pub(super) struct Worker {
    work: Arc<Work>,
    thread: Option<JoinHandle<()>>,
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
        let thread = thread::Builder::new()
            .name("recording-preview".into())
            .spawn(move || run(&shared))?;
        Ok(Self {
            work,
            thread: Some(thread),
        })
    }

    pub fn request(&self, action: Action, bounds: (u32, u32)) {
        let generation = match action {
            Action::Seek(_) => self.work.generation.fetch_add(1, Ordering::AcqRel) + 1,
            Action::Next => self.work.generation.load(Ordering::Acquire),
        };
        *self.work.pending.lock().unwrap() = Some(Request {
            generation,
            action,
            bounds,
            restart: false,
        });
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
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.work.closed.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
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
        let request = work.pending.lock().unwrap().take();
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

fn pts(sample: &Sample, timescale: u32) -> i64 {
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

struct Preview<'a> {
    index: Index<'a>,
    file: File,
    run: Option<Run>,
    factory: Option<Factory>,
    backend: Option<Backend>,
    forced_backend: bool,
    converter: Converter,
    buffers: Receiver<Vec<u8>>,
    recycle: SyncSender<Vec<u8>>,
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
            run: None,
            factory: None,
            backend,
            forced_backend: backend.is_some(),
            converter: Converter::default(),
            buffers,
            recycle,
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
        let result = self.frame_once(request, current, &wanted);
        if !current() {
            return result;
        }
        if matches!(result, Err(Failure::Transform(_)))
            && !self.forced_backend
            && self
                .run
                .as_ref()
                .is_some_and(|r| r.decoder.backend() != Backend::Software)
        {
            let resume = self.run.take().and_then(|r| r.last_picture);
            self.backend = Some(Backend::Software);
            if matches!(request.action, Action::Next) {
                self.select_seek(resume.unwrap_or(0), current)?;
            }
            return self.frame_once(request, current, &wanted);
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
                // Some drivers cannot fence an outstanding async event. Reopen the
                // same cached backend if that driver's transform cannot be flushed.
                if run.decoder.reset(current).is_ok() {
                    run.cursor = cursor;
                    run.reset = false;
                } else {
                    self.run = None;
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
        _skipped: usize,
    ) -> Result<Option<Frame>, Failure> {
        let Some(run) = self.run.as_mut() else {
            return Ok(None);
        };
        let Some(decoded) = run.selected.as_ref().filter(|_| current()) else {
            return Ok(None);
        };
        let (width, height) = self.index.crop.fit(bounds);
        let mut pixels = self.buffers.try_recv().unwrap_or_default();
        #[cfg(test)]
        let started = Instant::now();
        if let Err(error) = self.converter.picture(
            decoded,
            self.index.crop,
            (width, height),
            &mut pixels,
            current,
        ) {
            let _ = self.recycle.try_send(pixels);
            return Err(match error {
                _ if !current() => Failure::Cancelled,
                PictureError::MediaFoundation(error) => Failure::transform(error),
                PictureError::InvalidRaster => {
                    Failure::playback("Invalid decoded NV12 raster or clean aperture")
                }
                PictureError::Cancelled => Failure::Cancelled,
            });
        }
        run.last_picture = Some(decoded.pts);
        Ok(Some(Frame {
            pts: decoded.pts,
            picture: Bitmap {
                width,
                height,
                pixels,
            },
            recycle: self.recycle.clone(),
            #[cfg(test)]
            backend: run.decoder.backend(),
            #[cfg(test)]
            conversion: started.elapsed(),
            #[cfg(test)]
            skipped: _skipped,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, time::Duration};

    const WAIT: Duration = Duration::from_secs(5);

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
