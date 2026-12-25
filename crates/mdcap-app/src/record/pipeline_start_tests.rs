//! The start of a take through the real pipeline, on real clocks.
//!
//! The capture source, the encoders and the sound worker are stand-ins. Everything
//! between them is the recorder's own code: preparation and the codec choice, the gate,
//! pacing, the writer and the file worker. Every timestamp is a reading of the
//! performance counter, taken when the event happened.

use super::*;
use mdcap_library::PART_FILE;
use mdcap_media::{Frame, SourceStats, testing};
use mdcap_model::pacing::{MIN_HOLD, TIMESCALE, checkpoint_at, to_timescale};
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
const AV1_KEY: &[u8] = include_bytes!("../../../mdcap-mux/tests/fixtures/s4-nvidia-av1-key.obu");
const HEVC_KEY: &[u8] = include_bytes!("../../../mdcap-mux/tests/fixtures/s4-nvidia-hevc-key.hevc");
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

/// A transform that returns each input as a key picture at its own time.
struct KeyPerInput {
    /// The encoded key it returns for every input.
    key: Vec<u8>,
    ready: VecDeque<EncodedFrame>,
    /// Every call that submits to the transform or takes from it.
    used: Arc<AtomicU32>,
}

impl KeyPerInput {
    fn of(codec: RecordingCodec, used: &Arc<AtomicU32>) -> Self {
        let key = match codec {
            RecordingCodec::H264 => return Self::h264(used),
            RecordingCodec::Av1 => AV1_KEY,
            RecordingCodec::Hevc => HEVC_KEY,
        };
        Self {
            key: key.to_vec(),
            ready: VecDeque::new(),
            used: used.clone(),
        }
    }

    fn h264(used: &Arc<AtomicU32>) -> Self {
        Self {
            key: [HEADER, IDR].concat(),
            ready: VecDeque::new(),
            used: used.clone(),
        }
    }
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
        self.used.fetch_add(1, Ordering::AcqRel);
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
            data: self.key.clone(),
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
    take("fallback-gate", RecordingCodec::Av1, false, Duration::ZERO);
}

/// H.264 as it always started: no wait for a codec, and the gate is the start itself.
#[test]
fn h264_opens_its_gate_at_once() {
    take("h264-gate", RecordingCodec::H264, true, Duration::ZERO);
}

/// AV1 and HEVC that work: the take is in that codec from the one gate on, H.264 is never
/// opened, and the wait for the first key left nothing in the file.
#[test]
fn a_codec_that_works_records_the_whole_take_in_it() {
    take("av1-gate", RecordingCodec::Av1, true, Duration::ZERO);
    take("hevc-gate", RecordingCodec::Hevc, true, Duration::ZERO);
}

/// A first picture that arrives late does not move the gate: the sound before it stays.
#[test]
fn a_late_first_picture_does_not_move_the_gate_or_trim_the_sound_before_it() {
    let late = Duration::from_millis(400);
    take("late-picture-h264", RecordingCodec::H264, true, late);
    take("late-picture-fallback", RecordingCodec::Hevc, false, late);
}

/// One take in `codec`, whose transform answers every input when it `works`, or none.
fn take(name: &str, codec: RecordingCodec, works: bool, first_after: Duration) {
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
    let h264_used = Arc::new(AtomicU32::new(0));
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
            capture_gamma: None,
        },
        options,
        clock,
        || Ok(Some(sound)),
        &recording,
        &fail::Hooks::default(),
        // The production opening of the video path. Only the transforms are stand-ins:
        // H.264 answers every input, the other codecs take input and never answer.
        |source, options, colour| {
            open_video(source, options, colour, |_, options| {
                opened.push(options.codec);
                Ok(match options.codec {
                    RecordingCodec::H264 => Box::new(KeyPerInput::h264(&h264_used)),
                    codec if works => Box::new(KeyPerInput::of(codec, &Arc::default())),
                    _ => Box::new(Stalled {
                        inputs: av1_inputs.clone(),
                    }),
                })
            })
        },
    )
    .unwrap();
    let settled = audio::qpc(clock);

    let deadline = SETTLE_DEADLINE.as_nanos() as i64 / 100;
    if codec == RecordingCodec::H264 {
        // No codec check of any kind stands between H.264 and its gate: one transform
        // is opened, once, and nothing is asked of it before the take starts.
        assert_eq!(opened, [RecordingCodec::H264]);
        assert!(settled - preparing < deadline, "{}", settled - preparing);
        assert_eq!(av1_inputs.load(Ordering::Acquire), 0);
        assert!(pipeline.video_warnings.is_empty());
    } else if works {
        // One transform proves the codec and the take gets a fresh one.
        assert_eq!(opened, [codec, codec]);
        assert!(settled - preparing < deadline, "{}", settled - preparing);
        assert!(pipeline.video_warnings.is_empty());
    } else {
        // The codec was serviced for its whole deadline and then gave way to H.264, with
        // the reason for the bar.
        // H.264 is not checked as the fallback either: it is opened and left alone.
        assert_eq!(opened, [codec, RecordingCodec::H264]);
        assert!(settled - preparing >= deadline, "{}", settled - preparing);
        assert!(settled - preparing < 3 * deadline, "the wait is bounded");
        assert!(av1_inputs.load(Ordering::Acquire) >= 10, "kept feeding");
        assert_eq!(
            pipeline.video_warnings,
            [format!("{} first picture timed out · H.264", codec.name())]
        );
    }
    assert_eq!(
        h264_used.load(Ordering::Acquire),
        0,
        "H.264 was probed before the take started"
    );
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
    // A runner that is short of time delivers its pictures late: the take goes on until there are
    // enough to compare, but not for ever.
    loop {
        let taken = audio::qpc(clock) - after_gate;
        let enough = delivered.lock().unwrap().len() >= 10;
        if taken >= 100_000_000 || taken >= 15_000_000 && enough {
            break;
        }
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
    let written: &[&[u8]] = match codec {
        RecordingCodec::Av1 if works => &[b"av01"],
        RecordingCodec::Hevc if works => &[b"hvc1"],
        _ => &[b"avc1", b"avc3"],
    };
    assert!(
        written.contains(&&video.entry[4..8]),
        "{:?}",
        &video.entry[4..8]
    );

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
    let samples: Vec<u64> = video.samples.iter().map(|s| s.time).collect();
    assert_pictures_match(&samples, &expected);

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

/// The pictures in the file against the pictures the source delivered, both in 90 kHz
/// from the gate. They match one for one except where the pacer's own rules apply: a
/// source that is late by the hold or more past a checkpoint that no earlier picture
/// reached gets a maintenance key (a repeat of the newest picture at the tick's time), and
/// a picture that then arrives within one 60 fps slot of that repeat is the ceiling's to
/// skip. On a loaded runner the source thread is sometimes not scheduled for 60 ms or
/// more, so both happen there.
fn assert_pictures_match(samples: &[u64], delivered: &[u64]) {
    let hold = to_timescale(MIN_HOLD);
    let slot = TIMESCALE.div_ceil(60);
    let context = || format!("file {samples:?}, delivered {delivered:?}");
    // A checkpoint in (after, at]: the only place the pacer repeats a picture.
    let checkpoint_between = |after: u64, at: u64| {
        (0..)
            .map(|n| to_timescale(checkpoint_at(n)))
            .take_while(|&checkpoint| checkpoint <= at)
            .any(|checkpoint| checkpoint > after)
    };
    // The last sample in the file, and whether it was a repeat.
    let mut previous: Option<(u64, bool)> = None;
    let mut offered = None;
    let mut pending = delivered.iter().copied().peekable();
    let missing = |picture: u64, previous: Option<(u64, bool)>| {
        let skipped_after_repeat = matches!(previous, Some((repeat, true))
            if picture.checked_sub(repeat).is_some_and(|gap| gap <= slot));
        assert!(
            skipped_after_repeat,
            "picture {picture} is missing: {}",
            context()
        );
    };
    for &sample in samples {
        while let Some(picture) = pending.next_if(|&picture| picture < sample) {
            missing(picture, previous);
            offered = Some(picture);
        }
        if pending.next_if_eq(&sample).is_some() {
            offered = Some(sample);
            previous = Some((sample, false));
            continue;
        }
        let since = offered.expect("a repeat before the first picture");
        let after = previous.map_or(0, |(time, _)| time);
        // One tick of slack on the hold covers rounding to 90 kHz.
        assert!(
            sample.checked_sub(since).is_some_and(|gap| gap + 1 >= hold)
                && checkpoint_between(after, sample),
            "{sample} is neither a delivered picture nor a maintenance key: {}",
            context()
        );
        previous = Some((sample, true));
    }
    for picture in pending {
        missing(picture, previous);
    }
}

/// AV1 and HEVC are proven on a transform of their own. The recording gets a second,
/// fresh transform that nothing was asked of.
#[test]
fn a_codec_that_settles_records_on_a_fresh_transform() {
    let clock = Clock::new().unwrap();
    let (device, context) = testing::device().expect("a Direct3D 11 device");
    let picture = testing::picture(&device, SIZE.0, SIZE.1).unwrap();
    let source = TimedSource {
        device,
        context,
        picture,
        clock,
        next: None,
        first_after: Duration::ZERO,
        border: BorderOutcome::default(),
        started: Arc::default(),
        delivered: Arc::default(),
    };
    let mut options = EncoderOptions::new(SIZE.0, SIZE.1, 60);
    options.codec = RecordingCodec::Av1;
    let uses: Vec<Arc<AtomicU32>> = Vec::new();
    let uses = std::cell::RefCell::new(uses);
    let key = AV1_KEY;
    let colour = ColourBoxes {
        colour: Some(Colour::desktop_sdr()),
        ..Default::default()
    };
    let path = open_video(&source, &options, colour, |_, options| {
        assert_eq!(options.codec, RecordingCodec::Av1);
        let used = Arc::new(AtomicU32::new(0));
        uses.borrow_mut().push(used.clone());
        Ok(Box::new(KeyPerInput {
            key: key.to_vec(),
            ready: VecDeque::new(),
            used,
        }))
    })
    .unwrap();
    assert_eq!(path.format.codec, Codec::Av1);
    let uses = uses.into_inner();
    assert_eq!(uses.len(), 2, "a probe and the recording transform");
    assert!(uses[0].load(Ordering::Acquire) > 0, "the probe was run");
    assert_eq!(uses[1].load(Ordering::Acquire), 0);
    assert_eq!(*source.started.lock().unwrap(), None);
    // A key the take's writer would refuse does not settle the codec.
    let refused = open_video(&source, &options, colour, |_, _| {
        Ok(Box::new(KeyPerInput {
            key: key[..key.len() - 40].to_vec(),
            ready: VecDeque::new(),
            used: Arc::default(),
        }))
    });
    assert!(matches!(refused, Err(VideoStartError::Bitstream(_))));
}

/// A take that keeps HDR ends when the display leaves HDR mode: its file cannot describe what
/// follows. What was recorded is a whole HDR10 clip, and the bar and the tray say why.
#[test]
fn a_display_that_leaves_hdr_mode_ends_an_hdr_take_with_its_file_whole() {
    let root = scratch("hdr-mode-change");
    let options = Options {
        codec: RecordingCodec::Hevc,
        keep_hdr: true,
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
    let (device, context) = testing::device().expect("a Direct3D 11 device");
    let picture = testing::picture(&device, SIZE.0, SIZE.1).unwrap();
    let source = TimedSource {
        device,
        context,
        picture,
        clock,
        next: None,
        first_after: Duration::ZERO,
        border: BorderOutcome::default(),
        started: Arc::default(),
        delivered: Arc::default(),
    };
    let hdr_mode = Arc::new(AtomicBool::new(true));
    let mode = hdr_mode.clone();
    let keep_hdr = KeepHdr::from_snapshot(
        Ok(HdrSnapshot {
            hdr_mode: true,
            colour: Ok(Some(ColourBoxes {
                colour: Some(Colour::hdr10()),
                ..Default::default()
            })),
        }),
        Box::new(move || Some(mode.load(Ordering::Acquire))),
    );
    let mut pipeline = Pipeline::with_source(
        SourceSetup {
            source: Box::new(source),
            display_capture: true,
            refresh: 60,
            white: 1.0,
            watched: None,
            keep_hdr: Some(keep_hdr),
            capture_gamma: None,
        },
        options,
        clock,
        || Ok(None),
        &recording,
        &fail::Hooks::default(),
        // The pixels are not looked at, and a software rasterizer may lack P010: only the
        // conversion is a stand-in here.
        |source, options, colour| {
            assert_eq!((options.codec, options.hdr10), (RecordingCodec::Hevc, true));
            let (width, height) = source.size();
            Ok(VideoPath {
                converter: Converter::new(source.device(), source.context(), width, height, 2)
                    .map_err(VideoStartError::Convert)?,
                encoder: Box::new(KeyPerInput::of(options.codec, &Arc::default())),
                format: VideoFormat {
                    codec: Codec::Hevc,
                    colour,
                },
            })
        },
    )
    .unwrap();
    assert!(pipeline.video_warnings.is_empty());
    assert!(pipeline.display.is_some(), "an HDR take watches the mode");
    let mut events = Vec::new();
    pipeline.start().unwrap();
    // The mode is sampled once a second; an unchanged one leaves the take alone.
    let began = Instant::now();
    while began.elapsed() < Duration::from_millis(1500) {
        assert!(pipeline.step(&mut |event| events.push(event)).unwrap());
    }
    hdr_mode.store(false, Ordering::Release);
    let changed = Instant::now();
    while pipeline.step(&mut |event| events.push(event)).unwrap() {
        assert!(changed.elapsed() < Duration::from_secs(20), "still running");
    }
    let of_mode: Vec<_> = events
        .iter()
        .filter(|event| {
            matches!(
                event,
                WorkerEvent::VideoWarning(_) | WorkerEvent::HdrModeChanged
            )
        })
        .cloned()
        .collect();
    assert_eq!(
        of_mode,
        [
            WorkerEvent::VideoWarning("Display HDR changed · stopping".into()),
            WorkerEvent::HdrModeChanged
        ]
    );
    pipeline.stop(&mut |_| {}).unwrap();
    let report = Box::new(pipeline).into_output().close(&mut |_| {}, false);
    assert!(report.finished && report.status.failed.is_none());
    let files = mp4_files(&root);
    assert_eq!(files.len(), 1, "{:?}", all_files(&root));
    let movie = read_fragmented_index(&mut File::open(&files[0]).unwrap())
        .unwrap()
        .movie;
    let video = movie.video().unwrap();
    assert_eq!(&video.entry[4..8], b"hvc1");
    // `colr` as nclx: BT.2020, PQ, BT.2020 non-constant.
    assert!(
        video
            .entry
            .windows(14)
            .any(|bytes| bytes == b"colrnclx\0\x09\0\x10\0\x09")
    );
    assert!(to_100ns(video.end(), video.timescale) >= 14_000_000);
    let _ = std::fs::remove_dir_all(&root);
}

/// A Keep HDR request that ends up as an SDR take is an SDR take: nothing watches the
/// display's HDR mode, so a mode change cannot stop it.
#[test]
fn a_keep_hdr_request_that_records_sdr_does_not_watch_the_hdr_mode() {
    let hdr = ColourBoxes {
        colour: Some(Colour::hdr10()),
        ..Default::default()
    };
    let snapshots = [
        // HDR display, HEVC cannot start: H.264 SDR.
        Ok(HdrSnapshot {
            hdr_mode: true,
            colour: Ok(Some(hdr)),
        }),
        // The display is in SDR mode, or its metadata cannot be used.
        Ok(HdrSnapshot {
            hdr_mode: false,
            colour: Ok(None),
        }),
        Ok(HdrSnapshot {
            hdr_mode: true,
            colour: Err(SourceError::GeometryChanged),
        }),
    ];
    for (index, snapshot) in snapshots.into_iter().enumerate() {
        let root = scratch(&format!("keep-hdr-sdr-{index}"));
        let options = Options {
            codec: RecordingCodec::Hevc,
            keep_hdr: true,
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
        let (device, context) = testing::device().expect("a Direct3D 11 device");
        let picture = testing::picture(&device, SIZE.0, SIZE.1).unwrap();
        let source = TimedSource {
            device,
            context,
            picture,
            clock,
            next: None,
            first_after: Duration::ZERO,
            border: BorderOutcome::default(),
            started: Arc::default(),
            delivered: Arc::default(),
        };
        let probed = Arc::new(AtomicU32::new(0));
        let asked = probed.clone();
        let keep_hdr = KeepHdr::from_snapshot(
            snapshot,
            Box::new(move || {
                asked.fetch_add(1, Ordering::AcqRel);
                Some(false)
            }),
        );
        let wanted_hdr = keep_hdr.colour.is_some();
        let expected = [
            keep_hdr.warning.map(str::to_owned),
            Some(format!(
                "HEVC unavailable · {}",
                if wanted_hdr { "H.264 SDR" } else { "H.264" }
            )),
        ];
        let used = Arc::new(AtomicU32::new(0));
        let mut opened = Vec::new();
        let pipeline = Pipeline::with_source(
            SourceSetup {
                source: Box::new(source),
                display_capture: true,
                refresh: 60,
                white: 1.0,
                watched: None,
                keep_hdr: Some(keep_hdr),
                capture_gamma: None,
            },
            options,
            clock,
            || Ok(None),
            &recording,
            &fail::Hooks::default(),
            |source, options, colour| {
                opened.push((options.codec, options.hdr10));
                open_video(source, options, colour, |_, options| match options.codec {
                    RecordingCodec::H264 => Ok(Box::new(KeyPerInput::h264(&used)) as _),
                    codec => Err(EncoderError::NoEncoder(codec)),
                })
            },
        )
        .unwrap();
        assert_eq!(
            opened,
            [
                (RecordingCodec::Hevc, wanted_hdr),
                (RecordingCodec::H264, false)
            ]
        );
        // The bar gets every reason: why not HDR, and why not HEVC.
        let expected: Vec<_> = expected.into_iter().flatten().collect();
        if pipeline.video_warnings.last() != Some(&expected[expected.len() - 1]) {
            // A rasterizer without P010 targets fails one step earlier.
            assert!(wanted_hdr, "{:?}", pipeline.video_warnings);
            assert_eq!(
                pipeline.video_warnings,
                ["HEVC P010 conversion failed · H.264 SDR"]
            );
        } else {
            assert_eq!(pipeline.video_warnings, expected, "case {index}");
        }
        assert!(pipeline.display.is_none(), "case {index}: an HDR watch");
        // The watch would sample once a second.
        thread::sleep(Duration::from_millis(1200));
        assert_eq!(probed.load(Ordering::Acquire), 0, "case {index}");
        drop(Box::new(pipeline).into_output().close(&mut |_| {}, true));
        let _ = std::fs::remove_dir_all(&root);
    }
}
