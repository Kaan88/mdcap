//! A single decoder worker per window. The UI asks for one picture at a time.

use mdcap_media::decoder::{Backend, Crop, Decoded, Decoder, Factory, Packet, Picture};
use mdcap_mux::{
    avc::DecoderConfig,
    entry::visual_aperture,
    movie::{Movie, Sample, Track, to_100ns},
    reader::read_sample,
};
use std::{
    fs::File,
    io,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
};

#[derive(Clone, Copy)]
pub(super) enum Action {
    Seek(i64),
    Next,
}

#[derive(Clone, Copy)]
struct Request {
    generation: u64,
    action: Action,
}

#[derive(Debug, Clone)]
pub(super) enum Failure {
    DecoderMissing(String),
    Playback(String),
}

impl Failure {
    fn playback(error: impl std::fmt::Display) -> Self {
        Self::Playback(error.to_string())
    }
}

pub(super) struct Frame {
    pub pts: i64,
    pub picture: Picture,
    #[cfg(test)]
    pub backend: Backend,
}

pub(super) struct Reply {
    pub generation: u64,
    pub action: Action,
    pub result: Result<Option<Frame>, Failure>,
}

#[derive(Default)]
struct Work {
    pending: Mutex<Option<Request>>,
    generation: AtomicU64,
    closed: AtomicBool,
}

impl Work {
    fn current(&self, generation: u64) -> bool {
        !self.closed.load(Ordering::Acquire)
            && self.generation.load(Ordering::Acquire) == generation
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
        Self::spawn(move |work| {
            let mut preview = Preview::open(path, &movie, || !work.closed.load(Ordering::Acquire));
            serve(
                work,
                |request, current| match &mut preview {
                    Ok(preview) => preview.frame(request, current),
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

    pub fn request(&self, action: Action) {
        let generation = match action {
            Action::Seek(_) => self.work.generation.fetch_add(1, Ordering::AcqRel) + 1,
            Action::Next => self.work.generation.load(Ordering::Acquire),
        };
        *self.work.pending.lock().unwrap() = Some(Request { generation, action });
        self.thread.as_ref().expect("live worker").thread().unpark();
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

fn serve(
    work: &Work,
    mut frame: impl FnMut(Request, &dyn Fn() -> bool) -> Result<Option<Frame>, Failure>,
    deliver: impl Fn(Reply),
) {
    while !work.closed.load(Ordering::Acquire) {
        let request = work.pending.lock().unwrap().take();
        let Some(request) = request else {
            thread::park();
            continue;
        };
        let current = || work.current(request.generation);
        if current() {
            let result = frame(request, &current);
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
    decoder: Decoder,
    cursor: usize,
    last_pts: i64,
}

struct Preview<'a> {
    index: Index<'a>,
    file: File,
    run: Option<Run>,
    factory: Option<Factory>,
    software_only: bool,
}

impl<'a> Preview<'a> {
    fn open(path: PathBuf, movie: &'a Movie, current: impl Fn() -> bool) -> Result<Self, Failure> {
        let track = movie
            .video()
            .ok_or_else(|| Failure::playback("Recording has no video track"))?;
        let index = Index::new(track, current)?;
        let file = File::open(path).map_err(Failure::playback)?;
        Ok(Self {
            index,
            file,
            run: None,
            factory: None,
            software_only: false,
        })
    }

    fn frame(
        &mut self,
        request: Request,
        current: &dyn Fn() -> bool,
    ) -> Result<Option<Frame>, Failure> {
        let mut result = match request.action {
            Action::Seek(target) => self.seek(target, current),
            Action::Next => self.next(current),
        };
        if !current() {
            self.run = None;
            return result;
        }
        if result.is_err()
            && self
                .run
                .as_ref()
                .is_some_and(|r| r.decoder.backend() != Backend::Software)
        {
            self.software_only = true;
            result = match request.action {
                Action::Seek(target) => self.seek(target, current),
                Action::Next => {
                    let last_pts = self.run.as_ref().expect("hardware run").last_pts;
                    self.seek_decoded(last_pts, current)
                        .and_then(|_| self.next(current))
                }
            };
        }
        if result.is_err() || !current() {
            self.run = None;
        }
        result
    }

    fn seek_decoded(
        &mut self,
        target: i64,
        current: &dyn Fn() -> bool,
    ) -> Result<Option<Decoded>, Failure> {
        self.run = None;
        if !current() {
            return Ok(None);
        }
        if self.factory.is_none() {
            self.factory =
                Some(Factory::new().map_err(|e| Failure::DecoderMissing(e.to_string()))?);
        }
        let decoder = self
            .factory
            .as_ref()
            .expect("initialized Media Foundation")
            .open(self.index.raster, self.software_only)
            .map_err(|e| Failure::DecoderMissing(e.to_string()))?;
        let cursor = self.index.clean_point(target);
        self.run = Some(Run {
            lookahead: None,
            decoder,
            cursor,
            last_pts: 0,
        });
        let mut selected = None;
        while let Some(frame) = self.decoded(current)? {
            if frame.pts == target || (selected.is_none() && frame.pts > target) {
                return Ok(Some(frame));
            }
            if frame.pts > target {
                self.run.as_mut().expect("active run").lookahead = Some(frame);
                break;
            }
            selected = Some(frame);
        }
        Ok(selected)
    }

    fn seek(&mut self, target: i64, current: &dyn Fn() -> bool) -> Result<Option<Frame>, Failure> {
        let decoded = self.seek_decoded(target, current)?;
        if decoded.is_none() && current() {
            return Err(Failure::playback(
                "The decoder produced no pictures at this position",
            ));
        }
        self.present(decoded, current)
    }

    fn next(&mut self, current: &dyn Fn() -> bool) -> Result<Option<Frame>, Failure> {
        let decoded = self.decoded(current)?;
        self.present(decoded, current)
    }

    fn decoded(&mut self, current: &dyn Fn() -> bool) -> Result<Option<Decoded>, Failure> {
        let Some(run) = self.run.as_mut() else {
            return Ok(None);
        };
        if run.lookahead.is_some() {
            return Ok(run.lookahead.take());
        }
        run.decoder
            .next(
                |first| self.index.packet(&mut self.file, &mut run.cursor, first),
                current,
            )
            .map_err(Failure::playback)
    }

    fn present(
        &mut self,
        decoded: Option<Decoded>,
        current: &dyn Fn() -> bool,
    ) -> Result<Option<Frame>, Failure> {
        let Some(decoded) = decoded.filter(|_| current()) else {
            return Ok(None);
        };
        let picture = decoded
            .picture(self.index.crop, current)
            .map_err(Failure::playback)?;
        let run = self.run.as_mut().expect("active run");
        run.last_pts = decoded.pts;
        Ok(Some(Frame {
            pts: decoded.pts,
            picture,
            #[cfg(test)]
            backend: run.decoder.backend(),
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
        worker.request(Action::Seek(1));
        started.recv_timeout(WAIT).unwrap();
        worker.request(Action::Seek(2));
        worker.request(Action::Seek(3));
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
        worker.request(Action::Seek(0));
        let reply = replies.recv_timeout(WAIT).unwrap();
        assert!(worker.is_current(&reply));
        assert!(matches!(reply.result, Err(Failure::DecoderMissing(_))));
    }
}
