use super::*;
use std::collections::VecDeque;

const INTERVAL: Duration = Duration::from_millis(4);
const DEADLINE: Duration = Duration::from_millis(400);

/// A transform described by what it does with each input.
#[derive(Default)]
struct Scripted {
    /// Inputs it holds before the first output: an asynchronous transform's latency.
    latency: usize,
    /// Key requests it ignores before honouring one.
    ignored_keys: u32,
    /// It never hands out an input credit.
    no_credit: bool,
    held: VecDeque<EncodedFrame>,
    inputs: Vec<(i64, bool)>,
    polls: u32,
}

impl Scripted {
    fn release(&mut self, out: &mut Vec<EncodedFrame>) {
        while self.held.len() > self.latency {
            out.push(self.held.pop_front().unwrap());
        }
    }
}

impl VideoEncoder for Scripted {
    type Picture = ();

    fn credits(&self) -> u32 {
        u32::from(!self.no_credit)
    }

    fn in_flight(&self) -> usize {
        self.held.len()
    }

    fn missed_keys(&self) -> u64 {
        0
    }

    fn poll(&mut self, out: &mut Vec<EncodedFrame>) -> Result<(), EncoderError> {
        self.polls += 1;
        self.release(out);
        Ok(())
    }

    fn wait_for_credit(
        &mut self,
        wait: Duration,
        out: &mut Vec<EncodedFrame>,
    ) -> Result<bool, EncoderError> {
        self.release(out);
        if self.no_credit {
            thread::sleep(wait);
        }
        Ok(!self.no_credit)
    }

    fn submit_with_key_wait(
        &mut self,
        _: &(),
        time: i64,
        key: bool,
        _: Duration,
        out: &mut Vec<EncodedFrame>,
    ) -> Result<Submit, EncoderError> {
        self.release(out);
        self.inputs.push((time, key));
        let honoured = key && self.ignored_keys == 0;
        self.ignored_keys -= u32::from(key && !honoured);
        self.held.push_back(EncodedFrame {
            data: vec![u8::from(honoured)],
            time,
            key: honoured,
            key_requested: key,
        });
        Ok(Submit::Accepted)
    }

    fn finish(&mut self, _: Duration, _: &mut Vec<EncodedFrame>) -> Result<(), EncoderError> {
        Ok(())
    }
}

fn settle(encoder: &mut Scripted) -> Result<EncodedFrame, VideoStartError> {
    let mut key = None;
    first_key(encoder, &(), INTERVAL, DEADLINE, |frame| {
        key = Some(frame.clone());
        Ok(())
    })
    .map(|()| key.expect("a settled encoder returned its key"))
}

#[test]
fn a_transform_that_needs_several_inputs_before_its_first_key_gets_them() {
    // Astra's H1: one input and then polling never satisfies this transform.
    let mut encoder = Scripted {
        latency: 3,
        ..Default::default()
    };
    let began = Instant::now();
    let key = settle(&mut encoder).unwrap();
    assert_eq!(key.time, 0, "the key is the first picture submitted");
    assert!(key.key && key.key_requested);
    // The first input asks for the key. The ones that push it out are ordinary pictures
    // at increasing times, one per interval.
    assert_eq!(encoder.inputs.len(), 4, "{:?}", encoder.inputs);
    assert_eq!(encoder.inputs[0], (0, true));
    let step = INTERVAL.as_nanos() as i64 / 100;
    for (index, &(time, key)) in encoder.inputs.iter().enumerate().skip(1) {
        assert_eq!((time, key), (index as i64 * step, false));
    }
    assert!(began.elapsed() >= 3 * INTERVAL);
    assert!(
        began.elapsed() < DEADLINE,
        "settled well inside the deadline"
    );
}

#[test]
fn a_missed_first_key_request_is_repeated_until_a_key_arrives() {
    // A transform that returns an ordinary picture for its first two key requests.
    let mut encoder = Scripted {
        ignored_keys: 2,
        ..Default::default()
    };
    let key = settle(&mut encoder).unwrap();
    assert!(key.key);
    let requests: Vec<bool> = encoder.inputs.iter().map(|&(_, key)| key).collect();
    assert_eq!(requests, [true, true, true]);
    assert_eq!(key.time, encoder.inputs[2].0);
}

#[test]
fn the_wait_is_bounded_and_says_how_far_the_transform_got() {
    type Check = fn(&VideoStartError) -> bool;
    let cases: [(Scripted, Check, &str); 3] = [
        (
            Scripted {
                no_credit: true,
                ..Default::default()
            },
            |e| matches!(e, VideoStartError::NoInput),
            "AV1 first input refused · H.264",
        ),
        (
            Scripted {
                latency: usize::MAX,
                ..Default::default()
            },
            |e| matches!(e, VideoStartError::NoPicture),
            "AV1 first picture timed out · H.264",
        ),
        (
            Scripted {
                ignored_keys: u32::MAX,
                ..Default::default()
            },
            |e| matches!(e, VideoStartError::NoKey),
            "AV1 no usable first key · H.264",
        ),
    ];
    let mut options = EncoderOptions::new(640, 480, 60);
    options.codec = RecordingCodec::Av1;
    for (mut encoder, expected, notice) in cases {
        let began = Instant::now();
        let error = settle(&mut encoder).unwrap_err();
        let took = began.elapsed();
        assert!(expected(&error), "{error:?}");
        assert!(took >= DEADLINE && took < 5 * DEADLINE, "{took:?}");
        // The transform was serviced for the whole wait, not submitted to once and left.
        assert!(encoder.polls > 5, "{}", encoder.polls);
        if !encoder.no_credit {
            assert!(encoder.inputs.len() > 5, "{}", encoder.inputs.len());
        }
        assert_eq!(fallback_warning(options, &error), notice);
    }
}

#[test]
fn an_unusable_first_key_ends_the_wait_with_its_reason() {
    let mut encoder = Scripted::default();
    let began = Instant::now();
    let error = first_key(&mut encoder, &(), INTERVAL, DEADLINE, |_| {
        Err(VideoStartError::Bitstream(
            mdcap_mux::Error::ColourConflict("transfer", 1, 13),
        ))
    })
    .unwrap_err();
    assert!(began.elapsed() < DEADLINE);
    let mut options = EncoderOptions::new(640, 480, 60);
    options.codec = RecordingCodec::Hevc;
    assert_eq!(
        fallback_warning(options, &error),
        "HEVC wrong transfer (1) · H.264"
    );
    options.hdr10 = true;
    assert_eq!(
        fallback_warning(options, &VideoStartError::NoPicture),
        "HEVC first picture timed out · H.264 SDR"
    );
    let failed = mdcap_mux::Error::BadCodecHeader("incomplete AV1 key picture");
    options.codec = RecordingCodec::Av1;
    assert_eq!(
        fallback_warning(
            options,
            &VideoStartError::Encoder(EncoderError::Bitstream(failed))
        ),
        "AV1 incomplete AV1 key picture · H.264 SDR"
    );
}

#[test]
fn the_codec_is_chosen_once_and_h264_is_never_checked_or_replaced() {
    let mut requested = EncoderOptions::new(1920, 1080, 60);
    requested.codec = RecordingCodec::Hevc;
    requested.hdr10 = true;
    let mut opened = Vec::new();
    // HEVC HDR cannot start: H.264 SDR takes over, with the same raster and rate.
    let (video, options, warning) = choose_video(requested, |options| {
        opened.push((options.codec, options.hdr10));
        match options.codec {
            RecordingCodec::H264 => Ok("h264"),
            _ => Err(VideoStartError::NoKey),
        }
    })
    .unwrap();
    assert_eq!(video, "h264");
    assert_eq!(
        opened,
        [(RecordingCodec::Hevc, true), (RecordingCodec::H264, false)]
    );
    assert_eq!(
        options,
        EncoderOptions {
            codec: RecordingCodec::H264,
            hdr10: false,
            ..requested
        }
    );
    assert_eq!(
        warning.as_deref(),
        Some("HEVC no usable first key · H.264 SDR")
    );
    // A codec that starts is used as requested, with nothing to report.
    let mut attempts = 0;
    let (_, options, warning) = choose_video(requested, |_| {
        attempts += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!((attempts, options, warning), (1, requested, None));
    // H.264 has no fallback and no second attempt: its error is the take's error, as it
    // was before other codecs existed.
    let h264 = EncoderOptions::new(1920, 1080, 60);
    let mut attempts = 0;
    let failed = choose_video(h264, |_| {
        attempts += 1;
        Err::<(), _>(VideoStartError::Encoder(EncoderError::DeviceLost))
    });
    assert!(matches!(
        failed,
        Err(VideoStartError::Encoder(EncoderError::DeviceLost))
    ));
    assert_eq!(attempts, 1);
    // When H.264 cannot open after the fallback either, that is the error reported.
    let failed = choose_video(requested, |options| match options.codec {
        RecordingCodec::H264 => Err::<(), _>(VideoStartError::Encoder(EncoderError::DeviceLost)),
        _ => Err(VideoStartError::NoPicture),
    });
    assert!(matches!(
        failed,
        Err(VideoStartError::Encoder(EncoderError::DeviceLost))
    ));
}
