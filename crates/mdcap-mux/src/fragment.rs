//! The recording's writer: encoded samples in, the bytes of a fragmented MP4 out.
//!
//! The caller owns the file. It creates a [`FragmentWriter`], hands it every video sample (as
//! the encoder gives it: Annex B for H.264 and HEVC, a temporal unit of OBUs for AV1) and every
//! AAC frame, and writes whatever bytes each call returns, flushing after each non-empty piece.
//! For recording to disk, pass each operation's result to [`crate::sink::FragmentFile`]
//! along with any edits from [`FragmentWriter::take_video_duration_patches`].
//! The first piece holds the header (`ftyp` and `moov`, built from the first key frame's
//! parameter sets); each later piece is one whole fragment (`moof` then `mdat`). A video
//! fragment starts on a key frame and holds about a second. A checkpoint or
//! [`FragmentWriter::finish`] can also write an audio-only fragment during a pause.
//!
//! The recorder stamps both tracks in active time, in 100 ns units, with pauses removed
//! upstream. With sound, checkpoint at a whole AAC input block boundary and resume PCM
//! and the first video key at that time. Buffered AAC keeps its original timestamps.
//! The writer keeps video on a 90 kHz timescale (fine enough for any
//! frame rate, and the one every tool expects) and sound on its sample rate, and writes each
//! sample's own duration, the gap to the next one. A fragment is written when the key frame
//! that starts the next one comes, or at a pause checkpoint or the end of the recording.
//!
//! By default every written sample is kept in [`FragmentWriter::movie`] for callers that
//! build an ordinary file without scanning the fragments. Recorders that scan the file on
//! stop can use [`FragmentWriter::with_index_tail`] to bound the live index.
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
const NOMINAL_FRAME_DURATION: u32 = VIDEO_TIMESCALE / 60;
const AUDIO_ROUNDING_SLACK: u64 = 2;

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
    /// Decode time in 100 ns units. It must equal `time` when present. `None` means the same.
    pub decode_time: Option<i64>,
    pub key: bool,
    /// With [`Cutting::Caller`], a key frame with this set starts a new fragment.
    pub cut_here: bool,
}

struct Held {
    data: Vec<u8>,
    t100: i64,
    time: u64,
    requested_time: u64,
    duration: Option<u32>,
    key: bool,
}

struct Checkpoint {
    input_end: i64,
    end_ticks: u64,
    audio_end: u64,
}

/// A best-effort replacement for a previously written video's `trun` duration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoDurationPatch {
    pub offset: u64,
    pub duration: u32,
}

/// The result of submitting an AAC packet. A drop leaves the recording running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioOutcome {
    Accepted,
    Trimmed,
    Ignored,
    Dropped(AudioDrop),
}

/// The most samples (video and sound together) the writer holds for one fragment: a quarter
/// of [`crate::scan::MAX_FRAGMENT_SAMPLES`], so every fragment it writes scans back. From half
/// of it, the next key frame starts a new fragment whatever the cutting rule; at the limit, a
/// non-key picture is refused (and the writer waits for a key) and sound is dropped.
pub const MAX_HELD_SAMPLES: usize = crate::scan::MAX_FRAGMENT_SAMPLES / 4;

/// Why an AAC packet was discarded. The reported timestamps are audio track ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioDrop {
    /// The writer already holds [`MAX_HELD_SAMPLES`] samples waiting for a video key frame.
    TooManyHeld,
    Overlap {
        packet_start: u64,
        previous_end: u64,
    },
    StraddlesCheckpoint {
        packet_start: u64,
        checkpoint_end: u64,
    },
}

/// Writes a fragmented MP4 from encoded samples; see the module doc.
pub struct FragmentWriter {
    format: VideoFormat,
    hevc_sets: hevc::ParameterSets,
    av1_sequence: Option<Vec<u8>>,
    avc_srgb: bool,
    avc_logged_fallback: bool,
    avc_colr_offset: Option<u64>,
    remove_avc_colr: Option<u64>,
    colour_edits: bool,
    visible_size: Option<(u32, u32)>,
    audio_config: Option<Vec<u8>>,
    audio_rate: u32,
    audio_frame_samples: u32,
    cutting: Cutting,
    movie: Movie,
    keep_full_index: bool,
    started: bool,
    finished: bool,
    origin: i64,
    explicit_origin: bool,
    video: Vec<Held>,
    fragment_start_100ns: i64,
    audio: Vec<Held>,
    written_audio_requests: Vec<u64>,
    checkpoint: Option<Checkpoint>,
    last_video_duration_offset: Option<u64>,
    video_duration_patches: Vec<VideoDurationPatch>,
    nominal_frame_duration: u32,
    resume_tolerance_ticks: u64,
    last_video_duration: u32,
    last_audio_duration: u32,
    written: u64,
    sequence: u32,
    skipped: u64,
    wait_for_key: bool,
    late_resumes: u64,
    dropped_audio: u64,
    trimmed_audio: u64,
}

impl FragmentWriter {
    /// A writer for one video track and, when `audio_config` (an AAC-LC AudioSpecificConfig) is
    /// given, one sound track. A configuration that is not AAC-LC gives
    /// [`Error::BadAudioConfig`]. A cutting length of zero or less cuts at every key frame.
    /// H.264 with desktop sRGB colour uses `avc3` and normalizes SPS colour. Its `colr` box
    /// may have to be retired in place later, so it is written only after
    /// [`FragmentWriter::with_colour_edits`]. A consumer that only appends the returned bytes
    /// gets no `colr` box: the SPS carries the colour and nothing can come to contradict it.
    pub fn new(
        format: VideoFormat,
        audio_config: Option<&[u8]>,
        cutting: Cutting,
    ) -> Result<FragmentWriter, Error> {
        let (audio_rate, audio_frame_samples) = if let Some(c) = audio_config {
            let (config, samples) = crate::aac::config_and_frame_samples(c)?;
            (config.sample_rate, samples)
        } else {
            (0, 0)
        };
        Ok(FragmentWriter {
            format,
            hevc_sets: Default::default(),
            av1_sequence: None,
            avc_srgb: format.codec == Codec::H264
                && format.colour.colour == Some(crate::entry::Colour::desktop_sdr()),
            avc_logged_fallback: false,
            avc_colr_offset: None,
            remove_avc_colr: None,
            colour_edits: false,
            visible_size: None,
            audio_config: audio_config.map(|c| c.to_vec()),
            audio_rate,
            audio_frame_samples,
            cutting,
            movie: Movie::default(),
            keep_full_index: true,
            started: false,
            finished: false,
            origin: 0,
            explicit_origin: false,
            video: Vec::new(),
            fragment_start_100ns: 0,
            audio: Vec::new(),
            written_audio_requests: Vec::new(),
            checkpoint: None,
            last_video_duration_offset: None,
            video_duration_patches: Vec::new(),
            nominal_frame_duration: NOMINAL_FRAME_DURATION,
            resume_tolerance_ticks: u64::from(NOMINAL_FRAME_DURATION),
            last_video_duration: NOMINAL_FRAME_DURATION,
            last_audio_duration: audio_frame_samples,
            written: 0,
            sequence: 0,
            skipped: 0,
            wait_for_key: false,
            late_resumes: 0,
            dropped_audio: 0,
            trimmed_audio: 0,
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

    /// Sets the visible size for a source with an optional pixel of right/bottom padding.
    /// The sample entry and bitstream keep the full coded raster.
    pub fn with_visible_size(mut self, width: u32, height: u32) -> Self {
        self.visible_size = Some((width, height));
        self
    }

    /// Sets the nominal video frame duration in 100 ns units. It controls resume tolerance
    /// and the fallback duration for a lone initial or resumed picture. The default is 1/60 s.
    pub fn with_nominal_frame_duration(mut self, duration: i64) -> Result<Self, Error> {
        self.nominal_frame_duration = u32::try_from(movie::from_100ns(duration, VIDEO_TIMESCALE))
            .ok()
            .filter(|&ticks| ticks > 0)
            .ok_or(Error::Malformed("invalid nominal video frame duration"))?;
        self.last_video_duration = self.nominal_frame_duration;
        self.resume_tolerance_ticks =
            (duration as u128 * u128::from(VIDEO_TIMESCALE)).div_ceil(10_000_000) as u64;
        Ok(self)
    }

    /// Declares that every operation's bytes are written as a
    /// [`crate::sink::FragmentBatch`] through [`crate::sink::FragmentFile`], which applies
    /// the in-place retirement of an H.264 `colr` box. Only then does desktop sRGB H.264
    /// carry that box. Select before writing any samples.
    pub fn with_colour_edits(mut self) -> Self {
        assert!(
            !self.started,
            "choose the colour mode before writing samples"
        );
        self.colour_edits = true;
        self
    }

    /// Keeps only the latest written sample per track and the AAC timestamps still needed
    /// to validate a pause. Select before writing any samples. Read back the file to build
    /// the full index for playback or progressive rewrite.
    pub fn with_index_tail(mut self) -> Self {
        assert!(
            !self.started,
            "choose the index mode before writing samples"
        );
        self.keep_full_index = false;
        self
    }

    /// Written sample offsets and timing. In tail mode this contains only the most recent
    /// written sample per track.
    pub fn movie(&self) -> &Movie {
        &self.movie
    }

    /// How many bytes the writer has returned so far: the length the file should have.
    pub fn bytes_written(&self) -> u64 {
        self.written
    }

    /// How many video samples were skipped, including rejected inputs and samples given after
    /// [`FragmentWriter::finish`].
    pub fn skipped(&self) -> u64 {
        self.skipped
    }

    /// How many resume keys arrived past the snap tolerance and kept their timestamps.
    pub fn late_resumes(&self) -> u64 {
        self.late_resumes
    }

    /// How many audio packets were refused because they overlap or straddle a pause.
    pub fn dropped_audio(&self) -> u64 {
        self.dropped_audio
    }

    /// How many audio packets were removed before the first picture or at/after the end.
    pub fn trimmed_audio(&self) -> u64 {
        self.trimmed_audio
    }

    /// Takes duration edits generated by a late resume or a second checkpoint before resume.
    /// A file recorder sends them with the same batch of bytes to [`crate::sink::FragmentFile`].
    pub fn take_video_duration_patches(&mut self) -> Vec<VideoDurationPatch> {
        std::mem::take(&mut self.video_duration_patches)
    }

    pub(crate) fn take_avc_colour_removal(&mut self) -> Option<u64> {
        self.remove_avc_colr.take()
    }

    /// Takes one video sample and returns the bytes to write now: nothing, the header (with the
    /// first key frame), or a whole fragment (when this key frame starts the next one). Samples
    /// before the first key frame, while waiting to resume, or after a rejected sample are
    /// dropped and counted until a key frame is accepted.
    pub fn push_video(&mut self, s: VideoSample) -> Result<Vec<u8>, Error> {
        let result = self.accept_video(s);
        if result.is_err() {
            self.skipped += 1;
            self.wait_for_key = true;
        }
        result
    }

    fn accept_video(&mut self, s: VideoSample) -> Result<Vec<u8>, Error> {
        if self.finished
            || (!s.key && (s.data.is_empty() || self.wait_for_key || self.video.is_empty()))
        {
            self.skipped += 1;
            return Ok(Vec::new());
        }
        if !s.key && self.held() >= MAX_HELD_SAMPLES {
            return Err(Error::Malformed(
                "too many samples held without a key frame",
            ));
        }
        let dts = s.decode_time.unwrap_or(s.time);
        if dts != s.time
            || self
                .video
                .last()
                .is_some_and(|h| s.time.saturating_sub(self.origin) < h.t100)
        {
            return Err(Error::ReorderedVideo);
        }
        if self.explicit_origin && dts < self.origin {
            return Err(Error::Malformed("video DTS precedes the recording origin"));
        }
        let mut out = Vec::new();
        let data = if self.started {
            self.convert(s.data, s.key)?.0
        } else {
            let (data, entry, w, h) = match self.convert(s.data, s.key) {
                Ok((d, Some(cfg))) => {
                    let (kind, ckind) = match self.format.codec {
                        Codec::Av1 => (b"av01", b"av1C"),
                        Codec::Hevc => (b"hvc1", b"hvcC"),
                        Codec::H264 if self.avc_srgb => (b"avc3", b"avcC"),
                        Codec::H264 => (b"avc1", b"avcC"),
                    };
                    let coded = (cfg.1, cfg.2);
                    let (w, h) = self.visible_size.unwrap_or(coded);
                    if w == 0
                        || h == 0
                        || !(w..=w.saturating_add(1)).contains(&cfg.1)
                        || !(h..=h.saturating_add(1)).contains(&cfg.2)
                    {
                        return Err(Error::Malformed(
                            "visible size does not match the codec raster",
                        ));
                    }
                    let entry = entry::visual_with_aperture(
                        kind,
                        coded,
                        ckind,
                        &cfg.0,
                        &self.format.colour,
                        (w, h),
                    );
                    (d, entry, w, h)
                }
                Ok((_, None)) => return Err(Error::MissingParameterSets),
                Err(e) => return Err(e),
            };
            self.start(entry, w, h, s.decode_time.unwrap_or(s.time));
            out = movie::init_segment(&self.movie);
            if self.avc_srgb && self.format.colour.colour.is_some() {
                self.avc_colr_offset = Some(avc_colr_offset(&out));
            }
            self.written = out.len() as u64;
            data
        };
        if data.is_empty() {
            self.skipped += 1;
            self.wait_for_key |= s.key;
            return Ok(out);
        }
        let t100 = dts.saturating_sub(self.origin);
        let mut fragment_start = t100;
        let mut time = movie::from_100ns(t100, VIDEO_TIMESCALE);
        if let Some(checkpoint) = &self.checkpoint {
            if s.time < checkpoint.input_end {
                return Err(Error::ResumeKeyOutsideCheckpoint {
                    checkpoint_end: checkpoint.input_end,
                    key_time: s.time,
                });
            }
            if time.saturating_sub(checkpoint.end_ticks) > self.resume_tolerance_ticks {
                self.extend_checkpoint_video(time);
                self.late_resumes += 1;
            } else {
                time = checkpoint.end_ticks;
                fragment_start = checkpoint.input_end.saturating_sub(self.origin);
            }
            self.checkpoint = None;
            self.last_video_duration = self.nominal_frame_duration;
        }
        if let Some(h) = self.video.last_mut() {
            time = time.max(h.time + 1);
            let duration = (time - h.time).min(u32::MAX as u64) as u32;
            h.duration = Some(duration);
            self.last_video_duration = duration;
        }
        let cut = s.key
            && !self.video.is_empty()
            && (self.held() >= MAX_HELD_SAMPLES / 2
                || match self.cutting {
                    Cutting::Caller => s.cut_here,
                    Cutting::After(len) => t100.saturating_sub(self.fragment_start_100ns) >= len,
                });
        if cut {
            out.extend_from_slice(&self.emit(None, |a, _| a.t100 < t100));
            self.prune_audio_requests(self.audio_ticks_at_video_end(time));
        }
        if self.video.is_empty() {
            self.fragment_start_100ns = fragment_start;
        }
        self.video.push(Held {
            data,
            t100,
            time,
            requested_time: time,
            duration: None,
            key: s.key,
        });
        self.wait_for_key = false;
        Ok(out)
    }

    /// Takes one AAC frame (raw, without ADTS header) with its time in 100 ns units. Sound is
    /// written with the fragments; this returns nothing to write. Supply the same active
    /// clock as video. AAC timestamps are kept after timescale rounding, including at resume.
    /// An overlap up to two audio ticks is clamped to the preceding packet's end. A larger
    /// overlap or a packet that straddles a pending checkpoint is counted and dropped.
    pub fn push_audio(&mut self, data: &[u8], time: i64) -> AudioOutcome {
        let t100 = time.saturating_sub(self.origin);
        if self.audio_config.is_none() || data.is_empty() {
            return AudioOutcome::Ignored;
        }
        if !self.started || self.finished || t100 < 0 {
            self.trimmed_audio += 1;
            return AudioOutcome::Trimmed;
        }
        if self.held() >= MAX_HELD_SAMPLES {
            return self.drop_audio(AudioDrop::TooManyHeld);
        }
        let requested = movie::from_100ns(t100, self.audio_rate);
        let frames = u64::from(self.audio_frame_samples);
        let previous_end = self.audio.last().map_or_else(
            || self.movie.tracks.get(1).map_or(0, Track::end),
            |last| last.time + frames,
        );
        if let Some(checkpoint) = &self.checkpoint
            && Self::audio_straddles(requested, frames, checkpoint.audio_end)
        {
            return self.drop_audio(AudioDrop::StraddlesCheckpoint {
                packet_start: requested,
                checkpoint_end: checkpoint.audio_end,
            });
        }
        if previous_end.saturating_sub(requested) > AUDIO_ROUNDING_SLACK {
            return self.drop_audio(AudioDrop::Overlap {
                packet_start: requested,
                previous_end,
            });
        }
        let ticks = requested.max(previous_end);
        if let Some(last) = self.audio.last_mut() {
            let d = (ticks - last.time).min(u32::MAX as u64) as u32;
            last.duration = Some(d);
            self.last_audio_duration = d;
        }
        self.audio.push(Held {
            data: data.to_vec(),
            t100: if ticks == requested {
                t100
            } else {
                movie::to_100ns(ticks, self.audio_rate)
            },
            time: ticks,
            requested_time: requested,
            duration: None,
            key: true,
        });
        AudioOutcome::Accepted
    }

    fn held(&self) -> usize {
        self.video.len() + self.audio.len()
    }

    fn drop_audio(&mut self, reason: AudioDrop) -> AudioOutcome {
        self.dropped_audio += 1;
        AudioOutcome::Dropped(reason)
    }

    fn audio_straddles(start: u64, frames: u64, boundary: u64) -> bool {
        start.saturating_add(AUDIO_ROUNDING_SLACK) < boundary
            && start + frames > boundary.saturating_add(AUDIO_ROUNDING_SLACK)
    }

    /// Seals the held video through `end_time` on the shared active clock. An invalid end
    /// leaves the writer unchanged. Invalid video ends take precedence over AAC straddles.
    ///
    /// Pause at the end of a whole AAC input block when recording sound. A checkpoint inside
    /// a known AAC packet is rejected. A repeated checkpoint can advance the sealed end and
    /// write more complete audio even with no resumed video. A resume key up to one nominal
    /// frame late snaps to the sealed end. Later keys keep their timestamps, extend the last
    /// pre-pause picture and increment [`Self::late_resumes`].
    pub fn checkpoint(&mut self, end_time: i64) -> Result<Vec<u8>, Error> {
        if self.finished || (self.video.is_empty() && self.checkpoint.is_none()) {
            return Ok(Vec::new());
        }
        if self.video.is_empty()
            && self
                .checkpoint
                .as_ref()
                .is_some_and(|checkpoint| end_time < checkpoint.input_end)
        {
            return Err(Error::Malformed("video checkpoint cannot move backwards"));
        }
        let relative_end = end_time.saturating_sub(self.origin);
        let end_ticks = movie::from_100ns(relative_end, VIDEO_TIMESCALE);
        let duration = self
            .video
            .last()
            .map(|last| {
                end_ticks
                    .checked_sub(last.time)
                    .and_then(|ticks| u32::try_from(ticks).ok())
                    .filter(|&d| d > 0)
                    .ok_or(Error::Malformed("invalid video checkpoint end"))
            })
            .transpose()?;
        let audio_end = movie::from_100ns(relative_end, self.audio_rate);
        let frames = u64::from(self.audio_frame_samples);
        let preceding = self.audio_start_before(audio_end.saturating_sub(AUDIO_ROUNDING_SLACK));
        if let Some(start) =
            preceding.filter(|&start| Self::audio_straddles(start, frames, audio_end))
        {
            let retry = start + frames;
            return Err(Error::CheckpointInsideAudioPacket {
                checkpoint: audio_end,
                packet_start: start,
                packet_end: retry,
                retry_time_100ns: self
                    .origin
                    .saturating_add(movie::to_100ns(retry, self.audio_rate)),
            });
        }
        let mut boundary = None;
        if let Some(last) = self.video.last_mut() {
            last.duration = duration;
        } else if let Some(checkpoint) = &self.checkpoint {
            if end_ticks > checkpoint.end_ticks {
                boundary = Some(end_ticks);
            }
            self.extend_checkpoint_video(end_ticks);
        }
        self.checkpoint = Some(Checkpoint {
            input_end: end_time,
            end_ticks,
            audio_end,
        });
        self.prepare_complete_audio(audio_end);
        self.last_audio_duration = self.audio_frame_samples;
        let bytes = self.emit(boundary, |a, _| Self::complete_audio(a, frames, audio_end));
        self.prune_audio_requests(audio_end);
        Ok(bytes)
    }

    fn prune_audio_requests(&mut self, earliest_checkpoint: u64) {
        if !self.keep_full_index {
            let frames = u64::from(self.audio_frame_samples);
            // A valid checkpoint follows the latest video sample or advances the sealed end.
            // Earlier packets can no longer straddle it, even if their MP4 duration was longer.
            let expired = self
                .written_audio_requests
                .partition_point(|&start| start.saturating_add(frames) <= earliest_checkpoint);
            self.written_audio_requests.drain(..expired);
        }
    }

    fn audio_start_before(&self, ticks: u64) -> Option<u64> {
        let queued = self.audio.partition_point(|a| a.requested_time < ticks);
        if queued > 0 {
            return Some(self.audio[queued - 1].requested_time);
        }
        let written = self
            .written_audio_requests
            .partition_point(|&start| start < ticks);
        written
            .checked_sub(1)
            .map(|i| self.written_audio_requests[i])
    }

    fn complete_audio(packet: &Held, frames: u64, end: u64) -> bool {
        packet.requested_time + frames <= end.saturating_add(AUDIO_ROUNDING_SLACK)
    }

    fn prepare_complete_audio(&mut self, audio_end: u64) {
        let frames = u64::from(self.audio_frame_samples);
        if let Some(last) = self
            .audio
            .iter_mut()
            .rev()
            .find(|a| Self::complete_audio(a, frames, audio_end))
        {
            let duration = last.duration.unwrap_or(self.audio_frame_samples);
            last.duration = Some(
                u64::from(duration)
                    .min(audio_end.saturating_sub(last.time))
                    .max(frames) as u32,
            );
        }
    }

    fn extend_checkpoint_video(&mut self, end_ticks: u64) {
        let last = self.movie.tracks[0]
            .samples
            .last_mut()
            .expect("checkpoint sealed video");
        // A single MP4 sample has a 32-bit duration. Keep the resume key even when the
        // gap exceeds what the last pre-pause picture can cover.
        let duration = (end_ticks - last.time).min(u64::from(u32::MAX)) as u32;
        if duration > last.duration {
            last.duration = duration;
            let offset = self
                .last_video_duration_offset
                .expect("checkpoint wrote a duration");
            self.video_duration_patches
                .push(VideoDurationPatch { offset, duration });
        }
    }

    /// Ends the recording and returns the last fragment. The last held video sample lasts until
    /// `end_time` on the active clock when that is after its PTS. The fallback is the preceding
    /// picture interval, or the nominal duration for a lone initial or resumed picture.
    /// Queued AAC starting at or beyond the video end is dropped.
    /// With no resumed video, extend the last picture to the later of the checkpoint and
    /// `end_time` and emit whole AAC packets through that time. Otherwise, a packet
    /// crossing the video end retains its full duration.
    /// Later calls return no bytes.
    pub fn finish(&mut self, end_time: Option<i64>) -> Vec<u8> {
        if !self.started || self.finished {
            self.finished = true;
            return Vec::new();
        }
        self.finished = true;
        if let Some(checkpoint) = &self.checkpoint {
            let relative_end = end_time
                .unwrap_or(checkpoint.input_end)
                .max(checkpoint.input_end)
                .saturating_sub(self.origin);
            let video_end = movie::from_100ns(relative_end, VIDEO_TIMESCALE);
            let audio_end = movie::from_100ns(relative_end, self.audio_rate);
            let boundary = (video_end > checkpoint.end_ticks).then_some(video_end);
            self.extend_checkpoint_video(video_end);
            self.prepare_complete_audio(audio_end);
            let frames = u64::from(self.audio_frame_samples);
            let tail = self.emit(boundary, |a, _| Self::complete_audio(a, frames, audio_end));
            self.trimmed_audio += self.audio.len() as u64;
            self.audio.clear();
            return tail;
        }
        let video_end = if let Some(last) = self.video.last_mut() {
            let end =
                end_time.map(|e| movie::from_100ns(e.saturating_sub(self.origin), VIDEO_TIMESCALE));
            let duration = match end {
                Some(e) if e > last.time => (e - last.time).min(u64::from(u32::MAX)) as u32,
                _ => self.last_video_duration,
            };
            last.duration = Some(duration);
            last.time + u64::from(duration)
        } else {
            self.movie.video().map_or(0, Track::end)
        };
        let audio_end = self.audio_ticks_at_video_end(video_end);
        if let Some(a) = self.audio.last_mut() {
            a.duration = Some(self.last_audio_duration);
        }
        let last = self.emit(None, |a, _| a.time < audio_end);
        self.trimmed_audio += self.audio.len() as u64;
        self.audio.clear();
        last
    }

    fn audio_ticks_at_video_end(&self, video_end: u64) -> u64 {
        movie::from_100ns(movie::to_100ns(video_end, VIDEO_TIMESCALE), self.audio_rate)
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

    /// Writes the held video and the eligible prefix of the queued sound as one fragment.
    fn emit(
        &mut self,
        video_boundary: Option<u64>,
        audio_ready: impl Fn(&Held, u32) -> bool,
    ) -> Vec<u8> {
        let video: Vec<Held> = std::mem::take(&mut self.video);
        let n = self
            .audio
            .iter()
            .take_while(|a| a.duration.is_some_and(|duration| audio_ready(a, duration)))
            .count();
        let audio: Vec<Held> = self.audio.drain(..n).collect();
        if video.is_empty() && audio.is_empty() && video_boundary.is_none() {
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
            let boundary = if ti == 0 { video_boundary } else { None };
            let Some(start) = held.first().map(|h| h.time).or(boundary) else {
                continue;
            };
            let traf = o.open(b"traf");
            let flags = if held.is_empty() {
                0x03_0000
            } else {
                0x02_0000
            };
            let b = o.open_full(b"tfhd", 0, flags);
            o.u32(ti as u32 + 1);
            o.close(b);
            let b = o.open_full(b"tfdt", 1, 0);
            o.u64(start);
            o.close(b);
            // A duration-is-empty track fragment has no track runs (ISO BMFF §8.8.8).
            if held.is_empty() {
                o.close(traf);
                continue;
            }
            let b = o.open_full(b"trun", 0, 0x1 | 0x100 | 0x200 | 0x400);
            o.u32(held.len() as u32);
            patches.push((o.buf.len(), ti));
            o.u32(0);
            for (i, h) in held.iter().enumerate() {
                if ti == 0 && i + 1 == held.len() {
                    self.last_video_duration_offset = Some(self.written + o.buf.len() as u64);
                }
                o.u32(h.duration.unwrap_or(1));
                o.u32(h.data.len() as u32);
                o.u32(if h.key { FLAGS_SYNC } else { FLAGS_NON_SYNC });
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
            let count = held.len();
            for (i, h) in held.into_iter().enumerate() {
                if ti == 1 {
                    self.written_audio_requests.push(h.requested_time);
                }
                if (self.keep_full_index || i + 1 == count)
                    && let Some(t) = self.movie.tracks.get_mut(ti)
                {
                    if !self.keep_full_index {
                        t.samples.clear();
                    }
                    t.samples.push(Sample {
                        offset: pos,
                        size: h.data.len() as u32,
                        time: h.time,
                        duration: h.duration.unwrap_or(1),
                        cto: 0,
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

type Config = (Vec<u8>, u32, u32);

fn avc_colr_offset(init: &[u8]) -> u64 {
    use crate::boxes::child;
    // This is our own init segment; the video track is the first trak.
    let mut data = init;
    for name in [b"moov", b"trak", b"mdia", b"minf", b"stbl", b"stsd"] {
        data = child(data, name).expect("writer emitted the video sample description");
    }
    let entry = child(&data[8..], b"avc3").expect("writer emitted avc3");
    let colr = child(&entry[78..], b"colr").expect("writer emitted nclx");
    (colr.as_ptr() as usize - init.as_ptr() as usize - 4) as u64
}

fn sps_colour(sets: &[Vec<u8>]) -> Option<entry::Colour> {
    let mut colours = sets.iter().map(|sps| avc::parse_sps(sps).ok()?.colour);
    let first = colours.next()??;
    colours.all(|colour| colour == Some(first)).then_some(first)
}

impl FragmentWriter {
    fn record_avc(&mut self, data: &[u8]) -> Result<(Vec<u8>, Option<Config>), Error> {
        let avc::RecordingUnit {
            unit: au,
            subset_sps,
            alternative_transfer,
        } = avc::recording_access_unit(data, &mut self.avc_logged_fallback);
        // The pixels are sRGB coded. The file's colour box says so, and it stands only
        // where every SPS was rewritten to say the same. An SPS that had to be kept as
        // the encoder wrote it may say BT.709 or nothing: the file then states no colour
        // of its own, and never the encoder's description of sRGB-coded pixels. A
        // preferred transfer function in an SEI was made to say sRGB (see `avc`).
        let srgb = entry::Colour::desktop_sdr();
        debug_assert!(!alternative_transfer || srgb.transfer == u16::from(avc::SRGB_TRANSFER));
        // The subset SPS can carry its own extension VUI. Keep it intact and let the
        // bitstream describe the colour rather than assuming the base SPS covers it.
        let colour = if subset_sps {
            None
        } else {
            sps_colour(&au.sps).filter(|colour| *colour == srgb)
        };
        if self.started {
            let sets_changed =
                (!au.sps.is_empty() || subset_sps) && colour != self.format.colour.colour;
            if sets_changed && let Some(offset) = self.avc_colr_offset.take() {
                // The init segment is already on disk. Retire its colour box before any
                // sample with a different or unknown SPS colour can become durable.
                let entry = &mut self.movie.tracks[0].entry;
                let colr = crate::boxes::children(&entry[86..])
                    .into_iter()
                    .find(|b| &b.kind == b"colr")
                    .expect("active colour box");
                let at = 86 + colr.start + 4;
                entry[at..at + 4].copy_from_slice(b"free");
                self.format.colour.colour = None;
                self.remove_avc_colr = Some(offset);
                eprintln!("record: omitting H.264 MP4 colour after a bitstream colour change");
            }
            return Ok((au.sample, None));
        }
        let raster = self
            .visible_size
            .map(|(w, h)| (w.next_multiple_of(2), h.next_multiple_of(2)));
        let (config, info) = avc::recording_config(&au.sps, &au.pps, raster)?;
        // Without in-place edits the box could outlive a later SPS that contradicts it.
        self.format.colour.colour = colour.filter(|_| self.colour_edits);
        Ok((au.sample, Some((config, info.width, info.height))))
    }

    /// Extracts the sample and the initial decoder configuration. Later samples must
    /// remain compatible with the sample entry already written to disk.
    fn convert(&mut self, data: &[u8], key: bool) -> Result<(Vec<u8>, Option<Config>), Error> {
        Ok(match self.format.codec {
            Codec::H264 if self.avc_srgb => self.record_avc(data)?,
            Codec::H264 => {
                let au = avc::access_unit(data);
                if let Some(colour) = self.format.colour.colour {
                    for sps in &au.sps {
                        colour.check_bitstream(avc::parse_sps(sps)?.colour)?;
                    }
                    if let Some(other) = avc::alternative_transfers(data)?
                        .into_iter()
                        .find(|&t| t != 2 && u16::from(t) != colour.transfer)
                    {
                        return Err(Error::ColourConflict(
                            "alternative transfer",
                            u16::from(other),
                            colour.transfer,
                        ));
                    }
                }
                let cfg = if self.started || au.sps.is_empty() {
                    None
                } else {
                    let (c, i) = avc::config(&au.sps, &au.pps)?;
                    Some((c, i.width, i.height))
                };
                (au.sample, cfg)
            }
            Codec::Hevc => {
                let au = hevc::access_unit(data);
                if let Some(colour) = self.format.colour.colour {
                    hevc::check_alternative_transfer(data, colour)?;
                }
                let mut sets = hevc::ParameterSets::default();
                sets.merge(data)?;
                let cfg = if self.started {
                    if !self.hevc_sets.contains(&sets) {
                        return Err(Error::BadCodecHeader(
                            "HEVC parameter sets changed after hvcC",
                        ));
                    }
                    self.hevc_sets.active_sps(data)?;
                    None
                } else {
                    let active = sets.active_sps(data)?;
                    if let Some(colour) = self.format.colour.colour {
                        sets.check_colour(colour)?;
                    }
                    let configuration = sets.config(active)?;
                    self.hevc_sets = sets;
                    Some((configuration, active.width, active.height))
                };
                (au.sample, cfg)
            }
            Codec::Av1 => {
                let obus = av1::checked_obus(data)?;
                if key {
                    // AV1-ISOBMFF 2.4 requires a sequence header before the first frame
                    // header in every sync sample.
                    let sequence = obus
                        .iter()
                        .find(|o| matches!(o.kind, 1 | 3 | 6 | 7))
                        .filter(|o| o.kind == av1::OBU_SEQUENCE_HEADER)
                        .ok_or(Error::MissingParameterSets)?;
                    if !av1::key_frame(&obus, sequence.payload)? {
                        return Err(Error::BadCodecHeader(
                            "AV1 sync sample does not begin with a shown key frame",
                        ));
                    }
                }
                let mut sequence = obus
                    .iter()
                    .filter(|obu| obu.kind == av1::OBU_SEQUENCE_HEADER);
                if let Some(first) = sequence.next()
                    && sequence.any(|obu| obu.payload != first.payload)
                {
                    return Err(Error::BadCodecHeader(
                        "conflicting AV1 sequence headers in one sample",
                    ));
                }
                let tu = av1::pack_obus(&obus);
                let cfg = match tu.sequence_header {
                    Some(o) if self.started => {
                        if self.av1_sequence.as_ref() != Some(&o) {
                            return Err(Error::BadCodecHeader(
                                "AV1 sequence header changed after av1C",
                            ));
                        }
                        None
                    }
                    Some(o) => {
                        let (c, i) = av1::config(&o)?;
                        if let Some(colour) = self.format.colour.colour {
                            colour.check_bitstream(Some(i.colour))?;
                        }
                        self.av1_sequence = Some(o);
                        Some((c, i.width, i.height))
                    }
                    None => None,
                };
                (tu.sample, cfg)
            }
        })
    }
}

#[cfg(test)]
#[path = "fragment_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "avc_recording_tests.rs"]
mod avc_recording_tests;
