//! Choosing the take's codec before the take exists.
//!
//! The codec is settled during media preparation, while the recorder still reports
//! `Starting`. AV1 and HEVC have to return a usable key picture from a streaming encoder
//! within [`SETTLE_DEADLINE`]. Otherwise the take is prepared as H.264 SDR and the reason
//! goes to the recording bar. H.264 is opened without any such check, as it always was.
//!
//! Only then are the MP4 writer and its file created, and only after that can admission
//! start. So a fallback has nothing to undo. No file, sample entry, sound gate or timeline
//! exists while the codec is still open, and nothing after the gate can change the codec.

use super::*;
use mdcap_media::{
    convert::ConvertError,
    encoder::{EncodedFrame, Encoder, EncoderError, EncoderOptions, Submit},
};
use mdcap_model::recording::Codec as RecordingCodec;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;

/// How long AV1 or HEVC may take to return its first usable key before H.264 is used.
pub(super) const SETTLE_DEADLINE: Duration = Duration::from_secs(2);
const SETTLE_POLL: Duration = Duration::from_micros(500);

/// The encoder operations the recorder uses. The hardware encoder forwards each one.
pub(super) trait VideoEncoder {
    type Picture: ?Sized;
    fn credits(&self) -> u32;
    fn in_flight(&self) -> usize;
    fn missed_keys(&self) -> u64;
    fn poll(&mut self, out: &mut Vec<EncodedFrame>) -> Result<(), EncoderError>;
    fn wait_for_credit(
        &mut self,
        wait: Duration,
        out: &mut Vec<EncodedFrame>,
    ) -> Result<bool, EncoderError>;
    fn submit_with_key_wait(
        &mut self,
        picture: &Self::Picture,
        time: i64,
        key: bool,
        wait: Duration,
        out: &mut Vec<EncodedFrame>,
    ) -> Result<Submit, EncoderError>;
    fn finish(
        &mut self,
        timeout: Duration,
        out: &mut Vec<EncodedFrame>,
    ) -> Result<(), EncoderError>;
}

impl VideoEncoder for Encoder {
    type Picture = ID3D11Texture2D;

    fn credits(&self) -> u32 {
        Encoder::credits(self)
    }

    fn in_flight(&self) -> usize {
        Encoder::in_flight(self)
    }

    fn missed_keys(&self) -> u64 {
        Encoder::missed_keys(self)
    }

    fn poll(&mut self, out: &mut Vec<EncodedFrame>) -> Result<(), EncoderError> {
        Encoder::poll(self, out)
    }

    fn wait_for_credit(
        &mut self,
        wait: Duration,
        out: &mut Vec<EncodedFrame>,
    ) -> Result<bool, EncoderError> {
        Encoder::wait_for_credit(self, wait, out)
    }

    fn submit_with_key_wait(
        &mut self,
        picture: &ID3D11Texture2D,
        time: i64,
        key: bool,
        wait: Duration,
        out: &mut Vec<EncodedFrame>,
    ) -> Result<Submit, EncoderError> {
        Encoder::submit_with_key_wait(self, picture, time, key, wait, out)
    }

    fn finish(
        &mut self,
        timeout: Duration,
        out: &mut Vec<EncodedFrame>,
    ) -> Result<(), EncoderError> {
        Encoder::finish(self, timeout, out)
    }
}

pub(super) type RecordingEncoder = Box<dyn VideoEncoder<Picture = ID3D11Texture2D>>;

#[derive(Debug)]
pub(super) enum VideoStartError {
    Convert(ConvertError),
    Encoder(EncoderError),
    Bitstream(mdcap_mux::Error),
    NoInput,
    NoPicture,
    NoKey,
}

impl std::fmt::Display for VideoStartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Convert(error) => error.fmt(f),
            Self::Encoder(error) => error.fmt(f),
            Self::Bitstream(error) => error.fmt(f),
            Self::NoInput => f.write_str("Encoder accepted no picture before the startup deadline"),
            Self::NoPicture => {
                f.write_str("Encoder produced no picture before the startup deadline")
            }
            Self::NoKey => f.write_str("Encoder did not produce a usable first key picture"),
        }
    }
}

/// Runs a streaming encoder until it returns a key picture that `usable` accepts.
///
/// The same picture is submitted again at every `interval` for as long as the encoder
/// takes input, because an asynchronous transform may need several inputs before its
/// first output. The first input asks for a key. If that request comes back as an ordinary
/// picture it is repeated on a later input, as during a take. Outputs are taken on every
/// turn, so the wait never stops servicing the transform. It ends at `deadline`.
pub(super) fn first_key<E: VideoEncoder + ?Sized>(
    encoder: &mut E,
    picture: &E::Picture,
    interval: Duration,
    deadline: Duration,
    mut usable: impl FnMut(&EncodedFrame) -> Result<(), VideoStartError>,
) -> Result<(), VideoStartError> {
    let end = Instant::now() + deadline;
    let step = (interval.as_nanos() / 100).max(1) as i64;
    let mut out = Vec::new();
    let mut next_input = Instant::now();
    let (mut time, mut want_key) = (0, true);
    let (mut accepted, mut returned) = (0u32, 0u32);
    loop {
        encoder.poll(&mut out).map_err(VideoStartError::Encoder)?;
        for frame in out.drain(..) {
            returned += 1;
            if frame.key {
                return usable(&frame);
            }
            want_key |= frame.key_requested;
        }
        let now = Instant::now();
        if now >= end {
            return Err(match (accepted, returned) {
                (0, _) => VideoStartError::NoInput,
                (_, 0) => VideoStartError::NoPicture,
                _ => VideoStartError::NoKey,
            });
        }
        if now < next_input {
            thread::sleep(SETTLE_POLL.min(next_input - now));
            continue;
        }
        if !encoder
            .wait_for_credit(SETTLE_POLL, &mut out)
            .map_err(VideoStartError::Encoder)?
        {
            continue;
        }
        // A key request waits for earlier pictures to leave the transform.
        let key = want_key && encoder.in_flight() == 0;
        let submitted = encoder
            .submit_with_key_wait(picture, time, key, Duration::ZERO, &mut out)
            .map_err(VideoStartError::Encoder)?;
        if submitted == Submit::Accepted {
            accepted += 1;
            time += step;
            next_input = now + interval;
            want_key &= !key;
        } else {
            thread::sleep(SETTLE_POLL);
        }
    }
}

/// Opens the requested codec, or H.264 SDR when it cannot start. `open` settles AV1 and
/// HEVC before it returns. Returns what was opened, its options and the bar's notice.
pub(super) fn choose_video<V>(
    requested: EncoderOptions,
    mut open: impl FnMut(&EncoderOptions) -> Result<V, VideoStartError>,
) -> Result<(V, EncoderOptions, Option<String>), VideoStartError> {
    match open(&requested) {
        Err(error) if requested.codec != RecordingCodec::H264 => {
            let warning = fallback_warning(requested, &error);
            let fallback = EncoderOptions {
                codec: RecordingCodec::H264,
                hdr10: false,
                ..requested
            };
            open(&fallback).map(|video| (video, fallback, Some(warning)))
        }
        result => result.map(|video| (video, requested, None)),
    }
}

pub(super) fn fallback_warning(options: EncoderOptions, error: &VideoStartError) -> String {
    use mdcap_mux::Error::ColourConflict;
    let codec = options.codec.name();
    eprintln!("record: {codec} startup failed: {error}");
    let why = match error {
        VideoStartError::Convert(_) if options.hdr10 => "P010 conversion failed".into(),
        VideoStartError::Convert(_) => "conversion failed".into(),
        VideoStartError::Encoder(EncoderError::NoEncoder(_)) => "unavailable".into(),
        VideoStartError::Bitstream(ColourConflict(field, actual, _))
        | VideoStartError::Encoder(EncoderError::Bitstream(ColourConflict(field, actual, _))) => {
            format!("wrong {field} ({actual})")
        }
        VideoStartError::NoInput => "first input refused".into(),
        VideoStartError::NoPicture => "first picture timed out".into(),
        VideoStartError::NoKey => "no usable first key".into(),
        VideoStartError::Bitstream(mdcap_mux::Error::BadCodecHeader(detail))
        | VideoStartError::Encoder(EncoderError::Bitstream(mdcap_mux::Error::BadCodecHeader(
            detail,
        ))) => (*detail).into(),
        VideoStartError::Bitstream(_) | VideoStartError::Encoder(EncoderError::Bitstream(_)) => {
            "invalid codec header".into()
        }
        VideoStartError::Encoder(EncoderError::Unsupported(_)) => "format refused".into(),
        VideoStartError::Encoder(EncoderError::DeviceLost) => "device lost".into(),
        VideoStartError::Encoder(_) => "encoder failed".into(),
    };
    let fallback = if options.hdr10 { "H.264 SDR" } else { "H.264" };
    format!("{codec} {why} · {fallback}")
}

#[cfg(test)]
#[path = "startup_tests.rs"]
mod tests;
