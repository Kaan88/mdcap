//! The start of a take through the real pipeline, on real clocks.
//!
//! The capture source, the encoders and the sound worker are stand-ins. Everything
//! between them is the recorder's own code: preparation and the codec choice, the gate,
//! pacing, the writer and the file worker. Every timestamp is a reading of the
//! performance counter, taken when the event happened.

use super::*;
use mdcap_library::PART_FILE;
use mdcap_media::{Frame, SourceStats, testing};
use mdcap_model::pacing::to_timescale;
use mdcap_model::recording::Sound;
use mdcap_mux::reader_frag::read_fragmented_index;
use startup::VideoEncoder;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::sync::Mutex;
use std::sync::atomic::AtomicU32;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D};

const HEADER: &[u8] = include_bytes!("../../../mdcap-mux/tests/fixtures/h264-720.header");
const IDR: &[u8] = include_bytes!("../../../mdcap-mux/tests/fixtures/h264-720-idr.annexb");
const SIZE: (u32, u32) = (1280, 720);
/// Slower than the 60 fps ceiling, so the pacer passes every picture.
const PICTURE_INTERVAL: Duration = Duration::from_millis(40);

/// Delivers a picture every [`PICTURE_INTERVAL`] once started, stamped with the counter.
struct TimedSource {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    picture: ID3D11Texture2D,
    clock: Clock,
    next: Option<Instant>,
    /// How long after `start` the first picture arrives.
    first_after: Duration,
    border: BorderOutcome,
    /// The counter reading of `start`, and of every picture handed out.
    started: Arc<Mutex<Option<i64>>>,
    delivered: Arc<Mutex<Vec<i64>>>,
}

impl CaptureSource for TimedSource {
    fn start(&mut self) -> Result<(), SourceError> {
        assert!(self.next.is_none(), "the capture is started once");
        *self.started.lock().unwrap() = Some(self.clock.now() as i64);
        self.next = Some(Instant::now() + self.first_after);
        Ok(())
    }

    fn refresh(&mut self) -> Result<(), SourceError> {
        Ok(())
    }

    fn check_target(&mut self) -> Result<(), SourceError> {
        Ok(())
    }

    fn device(&self) -> &ID3D11Device {
        &self.device
    }

    fn context(&self) -> &ID3D11DeviceContext {
        &self.context
    }

    fn size(&self) -> (u32, u32) {
        SIZE
    }

    fn border(&self) -> &BorderOutcome {
        &self.border
    }

    fn stats(&self) -> SourceStats {
        SourceStats {
            frames: self.delivered.lock().unwrap().len() as u64,
            ..Default::default()
        }
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<Frame<'_>>, SourceError> {
        let now = Instant::now();
        let Some(due) = self.next.filter(|&due| due <= now + timeout) else {
            thread::sleep(timeout);
            return Ok(None);
        };
        thread::sleep(due.saturating_duration_since(now));
        // Never closer together than the interval, however late this thread runs: a
        // burst would be thinned by the frame rate ceiling, which is not under test.
        self.next = Some(Instant::now() + PICTURE_INTERVAL);
        let qpc = self.clock.now() as i64;
        self.delivered.lock().unwrap().push(qpc);
        Ok(Some(testing::frame(&self.picture, SIZE.0, SIZE.1, qpc)))
    }
}

/// An AV1 transform that takes every input and never returns a picture.
struct Stalled {
    inputs: Arc<AtomicU32>,
}

/// An H.264 transform that returns each input as a key picture at its own time.
#[derive(Default)]
struct KeyPerInput {
    ready: VecDeque<EncodedFrame>,
}

impl VideoEncoder for Stalled {
    type Picture = ID3D11Texture2D;

    fn credits(&self) -> u32 {
        1
    }

    fn in_flight(&self) -> usize {
        self.inputs.load(Ordering::Acquire) as usize
    }

    fn missed_keys(&self) -> u64 {
        0
    }

    fn poll(&mut self, _: &mut Vec<EncodedFrame>) -> Result<(), EncoderError> {
        Ok(())
    }

    fn wait_for_credit(
        &mut self,
        _: Duration,
        _: &mut Vec<EncodedFrame>,
    ) -> Result<bool, EncoderError> {
        Ok(true)
    }

    fn submit_with_key_wait(
        &mut self,
        _: &ID3D11Texture2D,
        _: i64,
        _: bool,
        _: Duration,
        _: &mut Vec<EncodedFrame>,
    ) -> Result<Submit, EncoderError> {
        self.inputs.fetch_add(1, Ordering::AcqRel);
        Ok(Submit::Accepted)
    }

    fn finish(&mut self, _: Duration, _: &mut Vec<EncodedFrame>) -> Result<(), EncoderError> {
        Ok(())
    }
}

impl VideoEncoder for KeyPerInput {
    type Picture = ID3D11Texture2D;

    fn credits(&self) -> u32 {
        1
    }

    fn in_flight(&self) -> usize {
        self.ready.len()
    }

    fn missed_keys(&self) -> u64 {
        0
    }

    fn poll(&mut self, out: &mut Vec<EncodedFrame>) -> Result<(), EncoderError> {
        out.extend(self.ready.drain(..));
        Ok(())
    }

    fn wait_for_credit(
        &mut self,
        _: Duration,
        out: &mut Vec<EncodedFrame>,
    ) -> Result<bool, EncoderError> {
        self.poll(out).map(|()| true)
    }

    fn submit_with_key_wait(
        &mut self,
        _: &ID3D11Texture2D,
        time: i64,
        key: bool,
        _: Duration,
        out: &mut Vec<EncodedFrame>,
    ) -> Result<Submit, EncoderError> {
        self.poll(out)?;
        self.ready.push_back(EncodedFrame {
            data: [HEADER, IDR].concat(),
            time,
            key: true,
            key_requested: key,
        });
        Ok(Submit::Accepted)
    }

    fn finish(&mut self, _: Duration, out: &mut Vec<EncodedFrame>) -> Result<(), EncoderError> {
        self.poll(out)
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mdcap-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// Every file under `dir` that begins with an MP4 file type box.
fn mp4_files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().map(Result::unwrap) {
        let path = entry.path();
        if path.is_dir() {
            found.extend(mp4_files(&path));
        } else {
            // The reservation's lock file cannot be read while it is held.
            let mut head = [0; 8];
            let read = File::open(&path).and_then(|mut file| file.read(&mut head));
            if read.is_ok_and(|read| read == 8) && &head[4..] == b"ftyp" {
                found.push(path);
            }
        }
    }
    found
}

/// Every file under `dir`, with its length.
fn all_files(dir: &Path) -> Vec<(PathBuf, u64)> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().map(Result::unwrap) {
        let path = entry.path();
        if path.is_dir() {
            found.extend(all_files(&path));
        } else {
            let len = entry.metadata().unwrap().len();
            found.push((path, len));
        }
    }
    found
}

#[test]
fn a_fallback_to_h264_keeps_all_sound_and_pictures_from_the_one_gate_in_one_file() {
    take("fallback-gate", RecordingCodec::Av1, Duration::ZERO);
}

/// H.264 as it always started: no wait for a codec, and the gate is the start itself.
#[test]
fn h264_opens_its_gate_at_once() {
    take("h264-gate", RecordingCodec::H264, Duration::ZERO);
}

/// A first picture that arrives late does not move the gate: the sound before it stays.
#[test]
fn a_late_first_picture_does_not_move_the_gate_or_trim_the_sound_before_it() {
    let late = Duration::from_millis(400);
    take("late-picture-h264", RecordingCodec::H264, late);
    take("late-picture-fallback", RecordingCodec::Hevc, late);
}

fn take(name: &str, codec: RecordingCodec, first_after: Duration) {
    let root = scratch(name);
    let options = Options {
        codec,
        sound: Sound::System,
        countdown: false,
        ..Options::default()
    };
    let recording = reserve(
        &root,
        None,
        Rect::new(0, 0, SIZE.0 as i32, SIZE.1 as i32),
        options,
        mdcap_capture::Source::default(),
    )
    .unwrap();
    let clock = Clock::new().unwrap();
    let wall = |qpc: i64| clock.hundred_ns(0, qpc as u64) as i64;
    let (device, context) = testing::device().expect("a Direct3D 11 device");
    let picture = testing::picture(&device, SIZE.0, SIZE.1).unwrap();
    let started = Arc::new(Mutex::new(None));
    let delivered = Arc::new(Mutex::new(Vec::new()));
    let source = TimedSource {
        device,
        context,
        picture,
        clock,
        next: None,
        first_after,
        border: BorderOutcome::default(),
        started: started.clone(),
        delivered: delivered.clone(),
    };
    // The sound capture runs from here on, through the whole of the preparation.
    let (sound, gates) = audio::clocked_audio(clock);
    let av1_inputs = Arc::new(AtomicU32::new(0));
    let mut opened = Vec::new();

    let preparing = audio::qpc(clock);
    let mut pipeline = Pipeline::with_source(
        SourceSetup {
            source: Box::new(source),
            display_capture: true,
            refresh: 60,
            white: 1.0,
            watched: None,
            keep_hdr: None,
        },
        options,
        clock,
        || Ok(Some(sound)),
        &recording,
        &fail::Hooks::default(),
        |source, options, colour| {
            opened.push(options.codec);
            let converter = Converter::with_hdr10(
                source.device(),
                source.context(),
                SIZE.0,
                SIZE.1,
                2,
                options.hdr10,
            )
            .map_err(VideoStartError::Convert)?;
            let format = VideoFormat {
                codec: match options.codec {
                    RecordingCodec::Av1 => Codec::Av1,
                    RecordingCodec::Hevc => Codec::Hevc,
                    RecordingCodec::H264 => Codec::H264,
                },
                colour,
            };
            if options.codec != RecordingCodec::H264 {
                // The production wait, with its production deadline, on a transform that
                // takes input for all of it and never answers.
                let picture = converter
                    .startup_texture()
                    .map_err(VideoStartError::Convert)?;
                first_key(
                    &mut Stalled {
                        inputs: av1_inputs.clone(),
                    },
                    &picture,
                    Duration::from_nanos(1_000_000_000 / u64::from(options.fps)),
                    SETTLE_DEADLINE,
                    |_| unreachable!("the stalled transform returns nothing"),
                )?;
            }
            Ok(VideoPath {
                converter,
                encoder: Box::new(KeyPerInput::default()),
                format,
            })
        },
    )
    .unwrap();
    let settled = audio::qpc(clock);

    let deadline = SETTLE_DEADLINE.as_nanos() as i64 / 100;
    if codec == RecordingCodec::H264 {
        // No codec check of any kind stands between H.264 and its gate.
        assert_eq!(opened, [RecordingCodec::H264]);
        assert!(
            settled - preparing < deadline,
            "{}",
            settled - preparing
        );
        assert_eq!(av1_inputs.load(Ordering::Acquire), 0);
        assert!(pipeline.video_warnings.is_empty());
    } else {
        // The codec was serviced for its whole deadline and then gave way to H.264, with
        // the reason for the bar.
        assert_eq!(opened, [codec, RecordingCodec::H264]);
        assert!(settled - preparing >= deadline, "{}", settled - preparing);
        assert!(settled - preparing < 3 * deadline, "the wait is bounded");
        assert!(av1_inputs.load(Ordering::Acquire) >= 10, "kept feeding");
        assert_eq!(
            pipeline.video_warnings,
            [format!("{} first picture timed out · H.264", codec.name())]
        );
    }
    // Nothing of the take exists yet. `StartReady`, and with it Running, follow only now.
    assert!(gates.lock().unwrap().is_empty(), "no sound gate");
    assert_eq!(*started.lock().unwrap(), None, "the capture is not started");
    assert!(!pipeline.admitting());
    let parts = |root: &Path| {
        all_files(root)
            .into_iter()
            .filter(|(path, _)| path.file_name().is_some_and(|name| name == PART_FILE))
            .collect::<Vec<_>>()
    };
    assert!(mp4_files(&root).is_empty(), "{:?}", all_files(&root));
    assert!(
        matches!(parts(&root).as_slice(), [(_, 0)]),
        "one empty recording file: {:?}",
        all_files(&root)
    );

    let mut events = Vec::new();
    let mut notify = |event| events.push(event);
    let before_gate = audio::qpc(clock);
    pipeline.start().unwrap();
    let after_gate = audio::qpc(clock);
    while audio::qpc(clock) - after_gate < 15_000_000 {
        assert!(pipeline.step(&mut notify).unwrap());
    }
    pipeline.stop(&mut notify).unwrap();
    let report = Box::new(pipeline).into_output().close(&mut notify, false);
    assert!(report.finished && report.status.failed.is_none());

    // One gate, taken once, after the codec was settled. Both clocks start on it.
    let gates = gates.lock().unwrap().clone();
    assert_eq!(gates.len(), 1, "{gates:?}");
    let gate = gates[0].0.0;
    assert!(gate >= settled && (before_gate..=after_gate).contains(&gate));
    let capture_started = wall(started.lock().unwrap().expect("capture started"));
    assert!(capture_started >= gate);

    // One file, written for the codec that was settled.
    let files = mp4_files(&root);
    assert_eq!(files.len(), 1, "{:?}", all_files(&root));
    assert_eq!(parts(&root).len(), 1, "{:?}", all_files(&root));
    assert_eq!(files[0], parts(&root)[0].0);
    let mut file = File::open(&files[0]).unwrap();
    let movie = read_fragmented_index(&mut file).unwrap().movie;
    let video = movie.video().unwrap();
    assert!(matches!(&video.entry[4..8], b"avc1" | b"avc3"));

    // Every picture captured from the gate on is in the file once, at its own time.
    let delivered = delivered.lock().unwrap().clone();
    assert!(delivered.len() >= 10, "{}", delivered.len());
    let expected: Vec<u64> = delivered
        .iter()
        .map(|&qpc| to_timescale((wall(qpc) - gate) as u64))
        .collect();
    let first_after = first_after.as_nanos() as i64 / 100;
    assert!(wall(delivered[0]) - gate >= first_after);
    assert!(wall(delivered[0]) - gate < first_after + 10_000_000);
    assert_eq!(
        video.samples.iter().map(|s| s.time).collect::<Vec<_>>(),
        expected
    );

    // Every block of sound from the gate on is in the file once and in order: block n
    // holds the 1,024 samples that begin n blocks after the gate.
    let sound = movie
        .tracks
        .iter()
        .find(|track| track.kind == mdcap_mux::movie::Kind::Audio)
        .expect("sound track");
    let mut blocks = Vec::new();
    for sample in &sound.samples {
        let mut payload = [0; 8];
        assert_eq!(sample.size, 8);
        file.seek(SeekFrom::Start(sample.offset)).unwrap();
        file.read_exact(&mut payload).unwrap();
        blocks.push(u64::from_be_bytes(payload));
    }
    assert_eq!(blocks, (0..blocks.len() as u64).collect::<Vec<_>>());
    assert_eq!(
        sound.samples.iter().map(|s| s.time).collect::<Vec<_>>(),
        (0..blocks.len() as u64)
            .map(|n| n * mdcap_audio::AAC_BLOCK as u64)
            .collect::<Vec<_>>()
    );
    // The sound runs from the gate to the end of the last picture.
    let video_end = to_100ns(video.end(), video.timescale);
    let sound_end = to_100ns(sound.end(), sound.timescale);
    assert!(video_end >= 10_000_000, "{video_end}");
    assert!(
        sound_end >= video_end && sound_end - video_end <= audio::block_time(2 * 1024),
        "sound {sound_end}, video {video_end}"
    );
    drop(file);
    let _ = std::fs::remove_dir_all(&root);
}
