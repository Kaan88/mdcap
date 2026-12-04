//! The recording's writer: encoded samples in, the bytes of a fragmented MP4 out.
//!
//! The caller owns the file. It creates a [`FragmentWriter`], hands it every video sample (as
//! the encoder gives it: Annex B for H.264 and HEVC, a temporal unit of OBUs for AV1) and every
//! AAC frame, and writes whatever bytes each call returns, flushing after each non-empty piece.
//! The first piece holds the header (`ftyp` and `moov`, built from the first key frame's
//! parameter sets); each later piece is one whole fragment (`moof` then `mdat`) that starts on
//! a key frame and holds about a second. [`FragmentWriter::finish`] gives the last fragment.
//!
//! Times are given per sample in 100 ns units, on any clock, and may be irregular: the writer
//! counts from the first video sample, keeps video on a 90 kHz timescale (fine enough for any
//! frame rate, and the one every tool expects) and sound on its sample rate, and writes each
//! sample's own duration, the gap to the next one. A sample's duration is only known when the
//! next arrives, so a fragment is written when the key frame that starts the next one comes.
//!
//! Every sample written is also kept as a record ([`FragmentWriter::movie`]), so a normal stop
//! can make the ordinary file ([`crate::movie::progressive`]) without reading the file back.
//!
//! Deliberately not here: writing or flushing, clocks, encoder control, a change of parameter
//! sets in the middle of a recording (later ones are dropped; the encoder keeps them fixed),
//! and sound before the first video frame (it is dropped, as it has no picture to go with).

use crate::bits::Out;
use crate::entry::{self, ColourBoxes};
use crate::movie::{self, Kind, Movie, Sample, Track};
use crate::{Error, av1, avc, hevc};

/// The video timescale: ticks per second.
pub const VIDEO_TIMESCALE: u32 = 90_000;

/// Sample flags of `trun`: a sync sample (depends on no other), and a non-sync sample (depends
/// on others, `sample_is_non_sync_sample` set).
pub const FLAGS_SYNC: u32 = 0x0200_0000;
pub const FLAGS_NON_SYNC: u32 = 0x0101_0000;

/// The video codec of a recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Av1,
    Hevc,
    H264,
}

/// How the video is described in the file: its codec and the colour boxes of its sample entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoFormat {
    pub codec: Codec,
    pub colour: ColourBoxes,
}

/// When fragments end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cutting {
    /// A new fragment starts at the first key frame at least this long (in 100 ns units) after
    /// the start of the current one. Ten million is a second.
    After(i64),
    /// A new fragment starts at a key frame whose `cut_here` is set.
    Caller,
}

/// One encoded video frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoSample<'a> {
    /// Annex B for H.264 and HEVC, a temporal unit of OBUs for AV1.
    pub data: &'a [u8],
    /// Presentation time in 100 ns units.
    pub time: i64,
    /// Decode time in 100 ns units when it differs from the presentation time (B-frames);
    /// `None` means the same.
    pub decode_time: Option<i64>,
    pub key: bool,
    /// With [`Cutting::Caller`], a key frame with this set starts a new fragment.
    pub cut_here: bool,
}

struct Held {
    data: Vec<u8>,
    t100: i64,
    time: u64,
    duration: Option<u32>,
    cto: i32,
    key: bool,
}

/// Writes a fragmented MP4 from encoded samples; see the module doc.
pub struct FragmentWriter {
    format: VideoFormat,
    audio_config: Option<Vec<u8>>,
    audio_rate: u32,
    cutting: Cutting,
    movie: Movie,
    started: bool,
    finished: bool,
    origin: i64,
    explicit_origin: bool,
    video: Vec<Held>,
    audio: Vec<Held>,
    last_video: Option<(u64, u32)>,
    last_audio_duration: u32,
    written: u64,
    sequence: u32,
    skipped: u64,
}

impl FragmentWriter {
    /// A writer for one video track and, when `audio_config` (an AAC-LC AudioSpecificConfig) is
    /// given, one sound track. A configuration that is not AAC-LC gives
    /// [`Error::BadAudioConfig`]. A cutting length of zero or less cuts at every key frame.
    pub fn new(
        format: VideoFormat,
        audio_config: Option<&[u8]>,
        cutting: Cutting,
    ) -> Result<FragmentWriter, Error> {
        let mut audio_rate = 0;
        if let Some(c) = audio_config {
            audio_rate = crate::aac::parse_config(c)?.sample_rate;
        }
        Ok(FragmentWriter {
            format,
            audio_config: audio_config.map(|c| c.to_vec()),
            audio_rate,
            cutting,
            movie: Movie::default(),
            started: false,
            finished: false,
            origin: 0,
            explicit_origin: false,
            video: Vec::new(),
            audio: Vec::new(),
            last_video: None,
            last_audio_duration: 1024,
            written: 0,
            sequence: 0,
            skipped: 0,
        })
    }

    /// Uses an existing recording clock. A first video DTS later than `origin` leaves an
    /// initial gap. Use [`Self::new`] to start the timeline at the first video DTS instead.
    pub fn new_at(
        format: VideoFormat,
        audio_config: Option<&[u8]>,
        cutting: Cutting,
        origin: i64,
    ) -> Result<Self, Error> {
        let mut writer = Self::new(format, audio_config, cutting)?;
        writer.explicit_origin = true;
        writer.origin = origin;
        Ok(writer)
    }

    /// The records of every sample written so far, with their offsets in the file.
    pub fn movie(&self) -> &Movie {
        &self.movie
    }

    /// How many bytes the writer has returned so far: the length the file should have.
    pub fn bytes_written(&self) -> u64 {
        self.written
    }

    /// How many video samples were dropped: those before the first key frame, those that held
    /// nothing once delimiters were removed, and those given after [`FragmentWriter::finish`].
    pub fn skipped(&self) -> u64 {
        self.skipped
    }

    /// Takes one video sample and returns the bytes to write now: nothing, the header (with the
    /// first key frame), or a whole fragment (when this key frame starts the next one). Samples
    /// before the first key frame are dropped and counted. A first key frame without its
    /// parameter sets, or with ones that cannot be read, gives an error and is dropped too.
    pub fn push_video(&mut self, s: VideoSample) -> Result<Vec<u8>, Error> {
        if self.finished || (!self.started && !s.key) {
            self.skipped += 1;
            return Ok(Vec::new());
        }
        let dts = s.decode_time.unwrap_or(s.time);
        if self.explicit_origin && dts < self.origin {
            return Err(Error::Malformed("video DTS precedes the recording origin"));
        }
        if self.format.codec == Codec::Av1 {
            // AV1-ISOBMFF 2.4 forbids composition offsets and requires a sequence header
            // before the first frame header in every sync sample.
            if dts != s.time {
                return Err(Error::Malformed(
                    "AV1 samples cannot have composition offsets",
                ));
            }
            if s.key
                && av1::obus(s.data)
                    .iter()
                    .find(|o| matches!(o.kind, 1 | 3 | 6 | 7))
                    .is_none_or(|o| o.kind != av1::OBU_SEQUENCE_HEADER)
            {
                self.skipped += 1;
                return Err(Error::MissingParameterSets);
            }
        }
        let mut out = Vec::new();
        let data = if self.started {
            convert(self.format.codec, s.data, false)?.0
        } else {
            let (data, entry, w, h) = match convert(self.format.codec, s.data, true) {
                Ok((d, Some(cfg))) => {
                    let (kind, ckind) = match self.format.codec {
                        Codec::Av1 => (b"av01", b"av1C"),
                        Codec::Hevc => (b"hvc1", b"hvcC"),
                        Codec::H264 => (b"avc1", b"avcC"),
                    };
                    (
                        d,
                        entry::visual(kind, cfg.1, cfg.2, ckind, &cfg.0, &self.format.colour),
                        cfg.1,
                        cfg.2,
                    )
                }
                Ok((_, None)) => {
                    self.skipped += 1;
                    return Err(Error::MissingParameterSets);
                }
                Err(e) => {
                    self.skipped += 1;
                    return Err(e);
                }
            };
            self.start(entry, w, h, s.decode_time.unwrap_or(s.time));
            out = movie::init_segment(&self.movie);
            self.written = out.len() as u64;
            data
        };
        if data.is_empty() {
            self.skipped += 1;
            return Ok(out);
        }
        let dts = s.decode_time.unwrap_or(s.time) - self.origin;
        let mut time = movie::from_100ns(dts, VIDEO_TIMESCALE);
        if let Some((last, _)) = self.last_video {
            time = time.max(last + 1);
        }
        let cto = round_ticks(s.time - s.decode_time.unwrap_or(s.time), VIDEO_TIMESCALE);
        if let Some((last, _)) = self.last_video {
            let d = (time - last).min(u32::MAX as u64) as u32;
            if let Some(h) = self.video.last_mut() {
                h.duration = Some(d);
            }
            self.last_video = Some((last, d));
        }
        let cut = s.key
            && !self.video.is_empty()
            && match self.cutting {
                Cutting::Caller => s.cut_here,
                Cutting::After(len) => dts - self.video[0].t100 >= len,
            };
        if cut {
            out.extend_from_slice(&self.emit(Some(dts)));
        }
        let prev_d = self.last_video.map_or(VIDEO_TIMESCALE / 60, |l| l.1);
        self.last_video = Some((time, prev_d));
        self.video.push(Held {
            data,
            t100: dts,
            time,
            duration: None,
            cto,
            key: s.key,
        });
        Ok(out)
    }

    /// Takes one AAC frame (raw, without ADTS header) with its time in 100 ns units. Sound is
    /// written with the video fragments; this returns nothing to write. It is dropped when the
    /// writer has no sound track, before the first video key frame, when its time is before the
    /// first video frame's, or after [`FragmentWriter::finish`].
    pub fn push_audio(&mut self, data: &[u8], time: i64) {
        if !self.started || self.finished || self.audio_config.is_none() || data.is_empty() {
            return;
        }
        let t100 = time - self.origin;
        if t100 < 0 {
            return;
        }
        let mut ticks = movie::from_100ns(t100, self.audio_rate);
        if let Some(last) = self.audio.last_mut() {
            ticks = ticks.max(last.time + 1);
            let d = (ticks - last.time).min(u32::MAX as u64) as u32;
            last.duration = Some(d);
            self.last_audio_duration = d;
        }
        self.audio.push(Held {
            data: data.to_vec(),
            t100,
            time: ticks,
            duration: None,
            cto: 0,
            key: true,
        });
    }

    /// Ends the recording and returns the last fragment. The last video sample lasts until
    /// `end_time` (100 ns units, the same clock as the samples) when that is after it, else as
    /// long as the one before it. Nothing is written when no key frame ever came. Later calls
    /// give nothing.
    pub fn finish(&mut self, end_time: Option<i64>) -> Vec<u8> {
        if !self.started || self.finished {
            self.finished = true;
            return Vec::new();
        }
        self.finished = true;
        let fallback = self.last_video.map_or(VIDEO_TIMESCALE / 60, |l| l.1);
        if let Some(h) = self.video.last_mut() {
            let end = end_time.map(|e| movie::from_100ns(e - self.origin, VIDEO_TIMESCALE));
            h.duration = Some(match end {
                Some(e) if e > h.time => (e - h.time).min(u32::MAX as u64) as u32,
                _ => fallback,
            });
        }
        if let Some(a) = self.audio.last_mut() {
            a.duration = Some(self.last_audio_duration);
        }
        self.emit(None)
    }

    fn start(&mut self, entry: Vec<u8>, width: u32, height: u32, origin: i64) {
        self.started = true;
        if !self.explicit_origin {
            self.origin = origin;
        }
        self.movie.tracks.push(Track {
            id: 1,
            kind: Kind::Video,
            timescale: VIDEO_TIMESCALE,
            width,
            height,
            entry,
            samples: Vec::new(),
        });
        if let Some(Ok((entry, _))) = self.audio_config.as_deref().map(entry::audio) {
            let timescale = self.audio_rate;
            self.movie.tracks.push(Track {
                id: 2,
                kind: Kind::Audio,
                timescale,
                width: 0,
                height: 0,
                entry,
                samples: Vec::new(),
            });
        }
    }

    /// Writes the held video and the sound before `limit` as one fragment.
    fn emit(&mut self, limit: Option<i64>) -> Vec<u8> {
        let video: Vec<Held> = std::mem::take(&mut self.video);
        let n = self
            .audio
            .iter()
            .take_while(|a| a.duration.is_some() && limit.is_none_or(|l| a.t100 < l))
            .count();
        let audio: Vec<Held> = self.audio.drain(..n).collect();
        if video.is_empty() && audio.is_empty() {
            return Vec::new();
        }
        self.sequence += 1;
        let mut o = Out::new();
        let moof = o.open(b"moof");
        let b = o.open_full(b"mfhd", 0, 0);
        o.u32(self.sequence);
        o.close(b);
        let mut patches = Vec::new();
        for (ti, held) in [(0usize, &video), (1, &audio)] {
            if held.is_empty() {
                continue;
            }
            let traf = o.open(b"traf");
            let b = o.open_full(b"tfhd", 0, 0x02_0000);
            o.u32(ti as u32 + 1);
            o.close(b);
            let b = o.open_full(b"tfdt", 1, 0);
            o.u64(held[0].time);
            o.close(b);
            let with_cto = held.iter().any(|h| h.cto != 0);
            let flags = 0x1 | 0x100 | 0x200 | 0x400 | if with_cto { 0x800 } else { 0 };
            let b = o.open_full(b"trun", with_cto as u8, flags);
            o.u32(held.len() as u32);
            patches.push((o.buf.len(), ti));
            o.u32(0);
            for h in held.iter() {
                o.u32(h.duration.unwrap_or(1));
                o.u32(h.data.len() as u32);
                o.u32(if h.key { FLAGS_SYNC } else { FLAGS_NON_SYNC });
                if with_cto {
                    o.u32(h.cto as u32);
                }
            }
            o.close(b);
            o.close(traf);
        }
        o.close(moof);
        let moof_len = o.buf.len() as u64;
        let video_len: u64 = video.iter().map(|h| h.data.len() as u64).sum();
        let audio_len: u64 = audio.iter().map(|h| h.data.len() as u64).sum();
        for (at, ti) in patches {
            let rel = moof_len + 8 + if ti == 0 { 0 } else { video_len };
            o.patch_u32(at, rel as u32);
        }
        o.u32((8 + video_len + audio_len) as u32);
        o.bytes(b"mdat");
        let mut pos = self.written + moof_len + 8;
        for (ti, held) in [(0usize, video), (1, audio)] {
            for h in held {
                if let Some(t) = self.movie.tracks.get_mut(ti) {
                    t.samples.push(Sample {
                        offset: pos,
                        size: h.data.len() as u32,
                        time: h.time,
                        duration: h.duration.unwrap_or(1),
                        cto: h.cto,
                        key: h.key,
                    });
                }
                pos += h.data.len() as u64;
                o.bytes(&h.data);
            }
        }
        self.written += o.buf.len() as u64;
        o.buf
    }
}

fn round_ticks(d100: i64, timescale: u32) -> i32 {
    let v = d100 as i128 * timescale as i128;
    let r = if v >= 0 {
        (v + 5_000_000) / 10_000_000
    } else {
        (v - 5_000_000) / 10_000_000
    };
    r.clamp(i32::MIN as i128, i32::MAX as i128) as i32
}

type Config = (Vec<u8>, u32, u32);

/// Converts one encoded frame to sample data and, when it carried them, the codec
/// configuration record with the picture size.
fn convert(codec: Codec, data: &[u8], want: bool) -> Result<(Vec<u8>, Option<Config>), Error> {
    Ok(match codec {
        Codec::H264 => {
            let au = avc::access_unit(data);
            let cfg = if !want || au.sps.is_empty() {
                None
            } else {
                let (c, i) = avc::config(&au.sps, &au.pps)?;
                Some((c, i.width, i.height))
            };
            (au.sample, cfg)
        }
        Codec::Hevc => {
            let au = hevc::access_unit(data);
            let cfg = if !want || au.sps.is_empty() {
                None
            } else {
                let (c, i) = hevc::config(&au.vps, &au.sps, &au.pps)?;
                Some((c, i.width, i.height))
            };
            (au.sample, cfg)
        }
        Codec::Av1 => {
            let tu = av1::temporal_unit(data);
            let cfg = match &tu.sequence_header {
                Some(_) if !want => None,
                None => None,
                Some(o) => {
                    let (c, i) = av1::config(o)?;
                    Some((c, i.width, i.height))
                }
            };
            (tu.sample, cfg)
        }
    })
}

#[cfg(test)]
#[path = "fragment_tests.rs"]
mod tests;
