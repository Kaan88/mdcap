//! Capture, pacing, encoding and durable fragment submission on the media worker.

use super::*;
use audio::{Audio, AudioSetup, Reorder, SoundLoss, SoundSource};
use display::{Change, DisplayWatch};
use mdcap_capture::Clock;
use mdcap_media::{
    BorderOutcome, CaptureSource, Pixel, SourceError, SourceOptions, WgcSource,
    convert::{ConvertError, Converter, SdrWhite, Yuv420Frame},
    encoder::{EncodedFrame, Encoder, EncoderError, EncoderOptions, Submit},
};
use mdcap_model::{
    pacing::{Ceiling, Decision, Emit, HNS_PER_SEC, Pacer},
    recording::{Codec as RecordingCodec, FrameRate},
};
use mdcap_mux::{
    entry::{Colour, ColourBoxes},
    fragment::{Codec, Cutting, FragmentWriter, VIDEO_TIMESCALE, VideoFormat},
    movie::{from_100ns, to_100ns},
};

const CAPTURE_WAIT: Duration = Duration::from_millis(5);
const INPUT_CREDIT_WAIT: Duration = Duration::from_millis(5);
const FINAL_INPUT_WAIT: Duration = Duration::from_millis(100);
const ENCODER_DRAIN: Duration = Duration::from_secs(2);
const CHECKPOINT_KEY_WAIT: Duration = Duration::from_millis(50);
const KEY_WAIT_FALLBACK_LIMIT: u8 = 2;
const KEY_DEADLINE: Duration = Duration::from_secs(10);
const REPORT_EVERY: u64 = HNS_PER_SEC / 4;
const FRESH_FRAME_WAIT: i64 = HNS_PER_SEC as i64;

#[derive(Clone, Copy)]
struct Segment {
    wall: i64,
    active: i64,
}

struct PauseSeal {
    end: i64,
    audio_deadline: Option<Instant>,
    video_deadline: Instant,
    resume_requested: bool,
}

impl PauseSeal {
    fn reset_watchdogs(
        &self,
        audio_progress: &mut Instant,
        checkpoint: &mut Option<PendingKey>,
        now: Instant,
    ) {
        *audio_progress = now;
        *checkpoint = None;
    }
}

fn resume_segment(
    segment: Segment,
    end: i64,
    wall: i64,
    audio_progress: &mut Instant,
    now: Instant,
) -> Segment {
    *audio_progress = now;
    segment.resume(end, wall)
}

impl Segment {
    fn at(self, wall: i64) -> i64 {
        self.active + (wall - self.wall).max(0)
    }

    fn resume(self, end: i64, now: i64) -> Self {
        Self {
            wall: now.max(self.wall + (end - self.active)),
            active: end,
        }
    }
}

pub(super) struct Pipeline {
    // Release converter and encoder before leaving the source thread's COM apartment.
    latest: Option<Yuv420Frame>,
    converter: Converter,
    encoder: Option<Encoder>,
    encoder_options: EncoderOptions,
    video_format: VideoFormat,
    source_started: bool,
    source: Box<dyn CaptureSource>,
    white: SdrWhite,
    display: Option<DisplayWatch>,
    display_capture: bool,
    pacer: Pacer,
    output: Output,
    audio: Option<Audio>,
    audio_progress: Instant,
    sound_lost: SoundLoss,
    /// The application name last sent to the bar.
    sound_application: Option<String>,
    reorder: Reorder,
    clock: Clock,
    segment: Option<Segment>,
    paused_end: Option<i64>,
    pause_seal: Option<PauseSeal>,
    resume_key: Option<i64>,
    resume_key_in_flight: Option<i64>,
    encoder_pending: bool,
    outputs: Vec<EncodedFrame>,
    reported_at: u64,
    accepted: u64,
    last_input_pts: Option<u64>,
    missed_keys: u64,
    checkpoint: Option<PendingKey>,
    key_wait: KeyWait,
    last_counted_picture: Option<i64>,
    drops: RecordingDrops,
    recovered_credits: u64,
    converted: u64,
    border_reported: bool,
    pub(super) video_warnings: Vec<String>,
    #[cfg(test)]
    encoder_fault: bool,
    #[cfg(test)]
    stop_before_drain: bool,
    #[cfg(test)]
    no_initial_idr: bool,
}

impl Pipeline {
    pub(super) fn set_paused_waker(&mut self, wake: impl Fn() + Clone + Send + 'static) {
        self.output.set_file_waker(wake.clone());
        Self::wake_on_paused_audio(self.audio.as_ref(), wake);
    }

    fn wake_on_paused_audio(audio: Option<&Audio>, wake: impl Fn() + Clone + Send + 'static) {
        if let Some(audio) = audio {
            audio.wake_on_capture_event(wake);
        }
    }

    pub(super) fn prepare(
        target: &PreparedTarget,
        options: Options,
        sound: Option<SoundSource>,
        recording: &StartedRecording,
        hooks: &fail::Hooks,
        prepared_window: Option<WindowSource>,
    ) -> Result<Self, Reason> {
        let clock = Clock::new().map_err(|e| diagnostic("QPC", e))?;
        let audio_setup = sound.map(|source| {
            AudioSetup::begin(
                clock,
                source,
                #[cfg(test)]
                hooks.has_fault(fail::InjectedFault::FinalAudioFailure),
            )
        });
        let mut hdr_colour = None;
        let mut hdr_probe = None;
        let mut video_warnings = Vec::new();
        let source: Box<dyn CaptureSource>;
        let display_capture = matches!(target.source, PreparedSource::Display { .. });
        let (refresh, white, display) = match &target.source {
            PreparedSource::Display {
                id,
                display,
                capture,
            } => {
                let (refresh, white, watched) = mdcap_capture::recording_display_mode(*display)
                    .map_err(|e| {
                        if mdcap_capture::displays()
                            .is_ok_and(|displays| target_display(&displays, *id) != Some(*display))
                        {
                            Reason::TargetClosed
                        } else {
                            diagnostic("display mode", e)
                        }
                    })?;
                let display_source = WgcSource::prepare_checked(
                    SourceOptions {
                        target: *capture,
                        pointer: options.cursor,
                        pixel: Pixel::Fp16,
                        hide_border: true,
                    },
                    |monitor| {
                        mdcap_capture::recording_monitor_id(monitor) == *id
                            && (*id != 0
                                || mdcap_capture::displays().is_ok_and(|displays| {
                                    target_display(&displays, 0) == Some(*display)
                                }))
                    },
                )
                .map_err(|error| {
                    if capture_closed(&error, true) {
                        Reason::TargetClosed
                    } else {
                        diagnostic("prepare capture", error)
                    }
                })?;
                if options.keep_hdr {
                    let (colour, warning) = keep_hdr_colour(display_source.hdr10_colour());
                    hdr_colour = colour;
                    video_warnings.extend(warning.map(str::to_owned));
                }
                if options.keep_hdr {
                    let probe = display_source.hdr_mode_probe();
                    let baseline = if hdr_colour.is_some() {
                        Some(true)
                    } else {
                        probe().ok()
                    };
                    let read: Box<dyn Fn() -> Option<bool> + Send> = Box::new(move || probe().ok());
                    hdr_probe = Some((read, baseline));
                }
                source = Box::new(display_source);
                if white.is_none() {
                    eprintln!(
                        "record: SDR white unavailable; using 80 nits for display conversion"
                    );
                }
                (refresh, white.unwrap_or(1.0), watched)
            }
            PreparedSource::Window(_) => {
                let window = prepared_window.ok_or_else(|| {
                    diagnostic("prepare capture", "The window session is missing")
                })?;
                let refresh = if options.frame_rate == FrameRate::Display {
                    let (refresh, _, _) =
                        mdcap_capture::recording_display_mode(window.initial_display())
                            .map_err(|e| diagnostic("display mode", e))?;
                    refresh
                } else {
                    0
                };
                source = Box::new(window);
                (refresh, 1.0, None)
            }
        };
        let white = SdrWhite::from_scrgb(white as f32).map_err(|e| diagnostic("SDR white", e))?;
        let (ceiling, fps) = capture_rate(options.frame_rate, refresh, !display_capture)?;
        let (w, h) = source.size();
        let visible = source.visible_size();
        let mut encoder_options =
            EncoderOptions::new(w.next_multiple_of(2), h.next_multiple_of(2), fps);
        (
            encoder_options.visible_width,
            encoder_options.visible_height,
        ) = visible;
        encoder_options.codec = options.codec;
        encoder_options.hdr10 = hdr_colour.is_some();
        let colour = hdr_colour.unwrap_or_else(sdr_colour);
        let requested = open_video(&*source, &encoder_options, colour);
        let (converter, encoder, format) = match requested {
            Err(error) if options.codec != RecordingCodec::H264 => {
                video_warnings.push(fallback_warning(encoder_options, &error));
                encoder_options.codec = RecordingCodec::H264;
                encoder_options.hdr10 = false;
                open_video(&*source, &encoder_options, sdr_colour())
                    .map_err(|e| diagnostic("prepare H.264", e))?
            }
            result => result.map_err(|e| diagnostic("prepare H.264", e))?,
        };
        // AAC setup failure leaves video only. An unavailable endpoint keeps the AAC track
        // running with silence while the loopback supervisor waits for a usable device.
        let (mut audio, mut sound_lost) = match audio_setup
            .map(|setup| setup.and_then(AudioSetup::complete))
            .transpose()
        {
            Ok(audio) => (audio, None),
            Err(reason) => (None, Some(reason)),
        };
        #[cfg(test)]
        if hooks.has_fault(fail::InjectedFault::InvalidAudioConfig)
            && let Some(audio) = &mut audio
        {
            audio.config.clear();
        }
        let mux = match new_mux(format, audio.as_ref().map(|audio| audio.config.as_slice())) {
            Err(mdcap_mux::Error::BadAudioConfig) if audio.is_some() => {
                audio = None;
                sound_lost = Some(diagnostic("prepare AAC", mdcap_mux::Error::BadAudioConfig));
                new_mux(format, None)
            }
            result => result,
        }
        .and_then(|mux| mux.with_nominal_frame_duration((HNS_PER_SEC / u64::from(fps)) as i64))
        .map_err(|e| diagnostic("prepare MP4", e))?
        .with_visible_size(visible.0, visible.1);
        let display = if display.is_some() || hdr_probe.is_some() {
            Some(
                DisplayWatch::start(display, hdr_probe)
                    .map_err(|e| io_diagnostic("watch display", e))?,
            )
        } else {
            None
        };
        let (file, events) = hooks
            .start_file(recording)
            .map_err(|e| io_diagnostic("prepare file", e))?;
        Ok(Self {
            converter,
            encoder: Some(encoder),
            encoder_options,
            video_format: format,
            source_started: false,
            source,
            white,
            display,
            display_capture,
            pacer: Pacer::new(ceiling).expect("positive FPS"),
            output: Output::new(mux, file, events),
            audio,
            audio_progress: Instant::now(),
            sound_lost: SoundLoss::new(sound_lost),
            sound_application: None,
            reorder: Reorder::default(),
            clock,
            segment: None,
            paused_end: None,
            pause_seal: None,
            resume_key: None,
            resume_key_in_flight: None,
            encoder_pending: false,
            latest: None,
            outputs: Vec::new(),
            reported_at: 0,
            accepted: 0,
            last_input_pts: None,
            missed_keys: 0,
            checkpoint: None,
            key_wait: KeyWait::default(),
            last_counted_picture: None,
            drops: RecordingDrops::default(),
            recovered_credits: 0,
            converted: 0,
            border_reported: false,
            video_warnings,
            #[cfg(test)]
            encoder_fault: hooks.encoder_fault(),
            #[cfg(test)]
            stop_before_drain: hooks.stop_before_drain(),
            #[cfg(test)]
            no_initial_idr: hooks.has_fault(fail::InjectedFault::NoInitialIdr),
        })
    }
    fn first_recorded_picture(&mut self) -> Result<(i64, Yuv420Frame, EncodedFrame), InitialError> {
        let clock = self.clock;
        let earliest = audio::qpc(clock);
        let display_capture = self.display_capture;
        let deadline = Instant::now() + ENCODER_DRAIN;
        let (gate, converted) = loop {
            match self.source.next_frame(CAPTURE_WAIT) {
                Ok(Some(frame)) => {
                    let gate = (clock.hundred_ns(0, frame.qpc.max(0) as u64) as i64).max(earliest);
                    let converted = self
                        .converter
                        .convert(&frame, self.white)
                        .map_err(|e| InitialError::Video(VideoStartError::Convert(e)))?;
                    break (gate, converted);
                }
                Ok(None) => {}
                Err(error) => {
                    return Err(InitialError::Capture(start_capture_error(
                        error,
                        display_capture,
                    )));
                }
            }
            if self.source.take_window_event() == Some(mdcap_media::WindowEvent::Minimized) {
                return Err(InitialError::Capture(Reason::TargetMinimized));
            }
            if Instant::now() >= deadline {
                return Err(InitialError::Capture(diagnostic(
                    "start capture",
                    "No first picture from WGC",
                )));
            }
        };
        let first = first_picture(
            self.encoder.as_mut().expect("prepared encoder"),
            converted.texture(),
            self.video_format,
            self.source.visible_size(),
            #[cfg(test)]
            self.no_initial_idr,
        )
        .map_err(InitialError::Video)?;
        Ok((gate, converted, first))
    }

    fn open_recording_fallback(&mut self) -> Result<(), InitialError> {
        drop(self.encoder.take());
        self.encoder_options.codec = RecordingCodec::H264;
        self.encoder_options.hdr10 = false;
        let (converter, encoder, format) =
            open_video(&*self.source, &self.encoder_options, sdr_colour())
                .map_err(InitialError::Video)?;
        let (w, h) = self.source.visible_size();
        let config = self.audio.as_ref().map(|audio| audio.config.as_slice());
        let mux = new_mux(format, config)
            .and_then(|mux| {
                mux.with_nominal_frame_duration(
                    (HNS_PER_SEC / u64::from(self.encoder_options.fps)) as i64,
                )
            })
            .map_err(|e| InitialError::Video(VideoStartError::Bitstream(e)))?
            .with_visible_size(w, h);
        self.output.replace_empty_mux(mux);
        self.converter = converter;
        self.encoder = Some(encoder);
        self.video_format = format;
        self.source.refresh().map_err(|error| {
            InitialError::Capture(start_capture_error(error, self.display_capture))
        })
    }
}

impl CapturePipeline for Pipeline {
    fn start(&mut self, notify: &mut dyn FnMut(WorkerEvent)) -> Result<(), Reason> {
        if !self.source_started {
            self.source
                .start()
                .map_err(|error| start_capture_error(error, self.display_capture))?;
            self.source_started = true;
        }
        let allow_fallback = self.encoder_options.codec != RecordingCodec::H264;
        let (gate, converted, first) = start_with_fallback(allow_fallback, |failure| {
            if let Some(error) = failure {
                notify(WorkerEvent::VideoWarning(fallback_warning(
                    self.encoder_options,
                    error,
                )));
                self.open_recording_fallback()?;
            }
            self.first_recorded_picture()
        })
        .map_err(|error| match error {
            InitialError::Capture(reason) => reason,
            InitialError::Video(error) => diagnostic("start video", error),
        })?;

        // Neither track is admitted until the selected instance's actual capture sample is usable.
        // A failed attempt has published no samples and has never opened the audio gate.
        self.output.push(&first, false)?;
        if let Some(audio) = &mut self.audio
            && let Err(reason) = audio.start(gate)
        {
            self.lose_sound(reason);
        }
        let _ = self.pacer.offer(0);
        self.latest = Some(converted);
        self.last_input_pts = Some(0);
        self.accepted = 1;
        self.converted = 1;
        self.segment = Some(Segment {
            wall: gate,
            active: 0,
        });
        self.audio_progress = Instant::now();
        self.encoder_pending = true;
        Ok(())
    }

    /// False once work needs a Stop effect. Faults instead go through Quiesce.
    fn admitting(&self) -> bool {
        self.segment.is_some() && self.paused_end.is_none() && self.pause_seal.is_none()
    }

    fn step_wait(&self) -> Option<Duration> {
        if self.pause_seal.is_some() {
            Some(CAPTURE_WAIT)
        } else if !self.admitting() && !self.display_capture {
            self.output.stall_wait()
        } else {
            Some(admission_wait(self.admitting()))
        }
    }

    fn step(&mut self, notify: &mut dyn FnMut(WorkerEvent)) -> Result<bool, Reason> {
        if !self.admitting() {
            if self.pause_seal.is_some() {
                self.advance_pause(notify)?;
            }
            return self.check_paused(notify);
        }
        let segment = self.segment.expect("admission is open");
        let previous = self.output.durable().end_100ns;
        let events = self.output.poll(notify);
        let durable = self.output.durable();
        if durable.end_100ns > previous {
            self.pacer.record_flush(durable.end_100ns);
        }
        if events? {
            return Ok(false);
        }
        #[cfg(test)]
        if self.encoder_fault && durable.fragments > 0 {
            return Err(diagnostic("poll encoder", "injected encoder fault"));
        }
        let result = self
            .encoder
            .as_mut()
            .expect("active encoder")
            .poll(&mut self.outputs);
        self.mux_outputs()?;
        self.report_audio_warning(notify);
        result.map_err(|e| diagnostic("poll encoder", e))?;
        if self
            .checkpoint
            .as_ref()
            .is_some_and(|key| key.expired(Instant::now()))
        {
            return Err(diagnostic(
                "encode video",
                "The encoder did not produce a checkpoint key frame",
            ));
        }
        let now = segment.at(audio::qpc(self.clock)) as u64;
        if !self.check_display(notify) {
            return Ok(false);
        }
        if let Some(retry) = self.pacer.retry_key(now) {
            self.submit(retry, None, INPUT_CREDIT_WAIT)?;
        }
        let frame = match self.source.next_frame(CAPTURE_WAIT) {
            Ok(frame) => frame,
            Err(error) if capture_closed(&error, self.display_capture) => {
                notify(WorkerEvent::TargetClosed);
                return Ok(false);
            }
            // DeviceLost and other faults leave the encoder potentially unusable.
            Err(error) => return Err(diagnostic("capture", error)),
        };
        let first = self.latest.is_none() && segment.active == 0;
        let before_offer = self.pacer.clone();
        let resume_pacer = self.resume_key.map(|_| before_offer.clone());
        let emit = if let Some(frame) = frame {
            if let Some(discarded) = frame.discarded_qpc
                && let Some(time) = capture_time(self.clock, segment, discarded, false)
                && self.pacer.counts_coalesced_picture(time)
            {
                self.drops.capture += 1;
            }
            if let Some(time) = capture_time(self.clock, segment, frame.qpc, first)
                && self
                    .latest
                    .as_ref()
                    .is_none_or(|latest| frame.qpc > latest.qpc)
            {
                let decision = self.pacer.offer(time);
                // Tick may encode the last ceiling-skipped picture if the screen holds, so every
                // newer picture is converted, also the ones the ceiling skips. Converting is the
                // cheapest way to keep it: one FP16 to NV12 pass costs less GPU time than a raw
                // copy of the FP16 picture (R15 review measurement in docs/recorder-plan.md).
                self.converted += 1;
                self.latest = Some(
                    self.converter
                        .convert(&frame, self.white)
                        .map_err(|e| diagnostic("convert video", e))?,
                );
                match decision {
                    Decision::Encode { pts, key } => Some(Emit { pts, key }),
                    Decision::Skip => None,
                }
            } else {
                let now = segment.at(audio::qpc(self.clock));
                tick_while_waiting_for_capture(&mut self.pacer, self.resume_key, now)
            }
        } else {
            if self.source.take_window_event() == Some(mdcap_media::WindowEvent::Minimized) {
                notify(WorkerEvent::TargetMinimized);
                return Ok(true);
            }
            let now = segment.at(audio::qpc(self.clock));
            tick_while_waiting_for_capture(&mut self.pacer, self.resume_key, now)
        };
        self.drops.capture += capture_losses(
            self.source.take_lost_frames(),
            &before_offer,
            self.clock,
            segment,
            false,
        );
        if !self.border_reported
            && let Some(warning) = border_warning(self.source.border())
        {
            self.border_reported = true;
            notify(WorkerEvent::Warning(Some(warning)));
        }
        if let Some(emit) = emit {
            let before_drops = self.drops.total();
            if self.submit(emit, self.resume_key, INPUT_CREDIT_WAIT)? {
                self.resume_key_in_flight = self.resume_key.take().or(self.resume_key_in_flight);
            } else if let Some(pacer) = resume_pacer {
                self.pacer = pacer;
                self.pacer
                    .note_queue_drops(u64::from(self.drops.total() > before_drops));
            }
        }
        let now = segment.at(audio::qpc(self.clock)) as u64;
        if now.saturating_sub(self.reported_at) >= REPORT_EVERY {
            self.report(now, notify);
        }
        Ok(true)
    }

    fn pause(&mut self, _: &mut dyn FnMut(WorkerEvent)) -> Result<(), Reason> {
        if let Some(seal) = &mut self.pause_seal {
            seal.resume_requested = false;
            return Ok(());
        }
        if self.paused_end.is_some() {
            return Ok(());
        }
        let Some(segment) = self.segment else {
            return Ok(());
        };
        let now = segment.at(audio::qpc(self.clock));
        if let Some(trailing) = self.pacer.finish_trailing() {
            self.submit(trailing, None, FINAL_INPUT_WAIT)?;
        }
        self.resume_key = None;
        let video_end = pause_video_end(now, &self.pacer);
        let ticks = from_100ns(video_end, VIDEO_TIMESCALE).max(1);
        let ticks = ticks + u64::from(to_100ns(ticks, VIDEO_TIMESCALE) < video_end);
        let mut end = to_100ns(ticks, VIDEO_TIMESCALE);
        let mut audio_deadline = None;
        if let Some(audio) = &self.audio {
            let (requested, aligned) = audio::stop_boundary(video_end);
            end = aligned;
            match audio.begin_pause(requested) {
                Ok(()) => audio_deadline = Some(Instant::now() + audio::BOUNDARY_TIMEOUT),
                Err(reason) => self.lose_sound(reason),
            }
        }
        // Acknowledge admission closure now. The session checks for Stop and Discard
        // between polls while AAC and H.264 reach the checkpoint concurrently.
        self.pause_seal = Some(PauseSeal {
            end,
            audio_deadline,
            video_deadline: Instant::now() + ENCODER_DRAIN,
            resume_requested: false,
        });
        Ok(())
    }

    fn resume(&mut self, notify: &mut dyn FnMut(WorkerEvent)) -> Result<(), Reason> {
        if let Some(seal) = &mut self.pause_seal {
            seal.resume_requested = true;
            return Ok(());
        }
        let Some(end) = self.paused_end else {
            return Ok(());
        };
        let resume_wall = audio::qpc(self.clock);
        eprintln!(
            "record: resume source frames {}",
            self.source.stats().frames
        );
        if let Err(error) = self.source.refresh() {
            if capture_closed(&error, self.display_capture) {
                return Err(Reason::TargetClosed);
            }
            if matches!(error, SourceError::DeviceLost) {
                return Err(diagnostic("resume capture", error));
            }
            if matches!(error, SourceError::WindowUnavailable) {
                notify(WorkerEvent::TargetMinimized);
                return Ok(());
            }
            // A replacement pool is installed only after it starts. The old session
            // can still deliver fresh frames after a transient replacement error.
            notify(WorkerEvent::Warning(Some(diagnostic(
                "refresh capture",
                error,
            ))));
        }
        let segment = resume_segment(
            self.segment.expect("started before pause"),
            end,
            resume_wall,
            &mut self.audio_progress,
            Instant::now(),
        );
        audio::resume_after_pause(
            &mut self.audio,
            &mut self.sound_lost,
            segment.wall,
            audio::stop_boundary(end).0,
            |packet| self.output.push_audio(packet).map(|_| ()),
        );
        self.report_audio_warning(notify);
        self.segment = Some(segment);
        self.paused_end = None;
        self.pacer.resume(end as u64);
        self.resume_key = Some(end);
        Ok(())
    }

    fn stop(&mut self, notify: &mut dyn FnMut(WorkerEvent)) -> Result<(), Reason> {
        let Some(segment) = self.segment.take() else {
            return Ok(());
        };
        #[cfg(test)]
        if self.stop_before_drain {
            return Err(diagnostic(
                "stop capture",
                "injected fault before encoder drain",
            ));
        }
        // Stop supersedes an unsealed pause and drains directly to the same cut.
        let paused_end = self
            .paused_end
            .or_else(|| self.pause_seal.take().map(|seal| seal.end));
        let elapsed = paused_end.unwrap_or_else(|| segment.at(audio::qpc(self.clock)));
        if paused_end.is_none()
            && let Some(trailing) = self.pacer.finish_trailing()
        {
            self.submit(trailing, None, FINAL_INPUT_WAIT)?;
        }
        let video_end = paused_end.unwrap_or_else(|| self.video_end(elapsed));
        let mut end = if let Some(audio) = &self.audio {
            let (frames, end) = audio::stop_boundary(video_end);
            audio.begin_stop(frames);
            end
        } else {
            video_end
        };
        self.drain_encoder()?;
        if let Some(audio) = self.audio.take()
            && self.output.has_video()
        {
            match audio.drain(|packet| self.output.push_audio(packet).map(|_| ())) {
                Ok((block, warning)) => {
                    end = video_end.max(audio::block_time(block));
                    if let Some(reason) = warning {
                        self.sound_lost.lose(reason);
                    }
                }
                Err(reason) => self.lose_sound(reason),
            }
            audio.report_capture_loss(&mut self.sound_lost);
        }
        self.report_audio_warning(notify);
        self.flush_reorder()?;
        if self.accepted > 0 && !self.output.has_video() {
            return Err(diagnostic(
                "encode video",
                "The encoder did not produce an initial IDR",
            ));
        }
        self.output.finish(Some(end))?;
        self.report(elapsed as u64, notify);
        self.log_pause_counters("finish");
        eprintln!(
            "record: {} source frames, {} converted, {} submitted, {} checkpoint key misses, pacing {:?}, drops {:?}, {} WGC coalesces, {} recovered credits over {:.3} s",
            self.source.stats().frames,
            self.converted,
            self.accepted,
            self.missed_keys,
            self.pacer.counters(),
            self.drops(),
            self.source.stats().queued_behind,
            self.recovered_credits,
            elapsed as f64 / HNS_PER_SEC as f64,
        );
        Ok(())
    }

    fn drain_encoder(&mut self) -> Result<(), Reason> {
        if !self.encoder_pending {
            return self.mux_outputs();
        }
        #[cfg(test)]
        if self.encoder_fault {
            return Err(diagnostic("drain encoder", "injected encoder fault"));
        }
        let result = self
            .encoder
            .as_mut()
            .expect("active encoder")
            .finish(ENCODER_DRAIN, &mut self.outputs);
        self.encoder_pending = result.is_err();
        self.mux_outputs()?;
        result.map_err(|e| diagnostic("drain encoder", e))
    }

    fn output(&mut self) -> &mut Output {
        &mut self.output
    }

    fn quiesce(&mut self) -> Result<(), Reason> {
        self.audio = None;
        if self.output.writable() {
            let _ = self.drain_encoder();
            self.flush_reorder()?;
            self.output.finish(None)?;
        }
        Ok(())
    }

    fn into_output(self: Box<Self>) -> Output {
        self.output
    }

    fn drops(&self) -> RecordingDrops {
        RecordingDrops {
            mux: self.output.skipped(),
            ..self.drops
        }
    }
}

impl Pipeline {
    fn advance_pause(&mut self, notify: &mut dyn FnMut(WorkerEvent)) -> Result<(), Reason> {
        let seal = self.pause_seal.as_mut().expect("pause in progress");
        if let Some(deadline) = seal.audio_deadline {
            let audio = self.audio.as_ref().expect("pending audio boundary");
            let boundary = audio.poll_pause(|packet| self.output.push_audio(packet).map(|_| ()));
            let result = match boundary {
                Ok(None) if Instant::now() < deadline => None,
                Ok(None) => Some(Err(diagnostic(
                    "pause sound",
                    "Timed out waiting for the audio boundary",
                ))),
                other => Some(other),
            };
            if let Some(result) = result {
                seal.audio_deadline = None;
                match result {
                    Ok(Some(block)) => seal.end = audio::block_time(block),
                    Err(reason) => self.lose_sound(reason),
                    Ok(None) => unreachable!(),
                }
            }
        }
        if self.encoder.as_ref().expect("active encoder").in_flight() > 0 {
            let result = self
                .encoder
                .as_mut()
                .expect("active encoder")
                .poll(&mut self.outputs);
            self.mux_outputs()?;
            result.map_err(|e| diagnostic("pause H.264", e))?;
        }
        let seal = self.pause_seal.as_ref().expect("pause in progress");
        if self.encoder.as_ref().expect("active encoder").in_flight() > 0 {
            if Instant::now() >= seal.video_deadline {
                return Err(diagnostic("pause H.264", "Pictures are still in flight"));
            }
            return Ok(());
        }
        if seal.audio_deadline.is_some() {
            return Ok(());
        }
        self.flush_reorder()?;
        let seal = self.pause_seal.take().expect("pause in progress");
        self.output.checkpoint(seal.end)?;
        seal.reset_watchdogs(
            &mut self.audio_progress,
            &mut self.checkpoint,
            Instant::now(),
        );
        self.paused_end = Some(seal.end);
        self.log_pause_counters("checkpoint");
        eprintln!("record: pause source frames {}", self.source.stats().frames);
        self.report_audio_warning(notify);
        self.report(seal.end as u64, notify);
        if let Some(audio) = &self.audio {
            notify(WorkerEvent::SoundLevel(audio.take_level().map(|_| 0)));
        }
        if seal.resume_requested {
            self.resume(notify)?;
        }
        Ok(())
    }

    fn check_display(&mut self, notify: &mut dyn FnMut(WorkerEvent)) -> bool {
        match self.display.as_ref().and_then(DisplayWatch::change) {
            Some(Change::White(white)) => self.white = white,
            Some(Change::HdrModeChanged) => {
                notify(WorkerEvent::VideoWarning(
                    "Display HDR changed · stopping".into(),
                ));
                notify(WorkerEvent::HdrModeChanged);
                return false;
            }
            Some(Change::Closed) => {
                notify(WorkerEvent::TargetClosed);
                return false;
            }
            None => {}
        }
        true
    }

    fn check_paused(&mut self, notify: &mut dyn FnMut(WorkerEvent)) -> Result<bool, Reason> {
        if self.output.poll_paused(notify)? || !self.check_display(notify) {
            return Ok(false);
        }
        if self.pause_seal.is_none() && self.audio.as_ref().is_some_and(Audio::capture_ended) {
            self.sound_lost.lose(audio::paused_endpoint_loss());
        }
        self.report_audio_warning(notify);
        if !self.display_capture {
            return Ok(true);
        }
        match self.source.check_target() {
            Ok(()) => Ok(true),
            Err(error) if capture_closed(&error, self.display_capture) => {
                notify(WorkerEvent::TargetClosed);
                Ok(false)
            }
            Err(error) => Err(diagnostic("check capture target", error)),
        }
    }

    fn log_pause_counters(&self, point: &str) {
        let (late_resumes, dropped_audio) = self.output.pause_counters();
        eprintln!(
            "record: {point} mux counters {late_resumes} late resumes, {dropped_audio} dropped AAC packets"
        );
    }

    fn video_end(&self, elapsed: i64) -> i64 {
        self.last_input_pts.map_or(elapsed, |pts| {
            elapsed.max(to_100ns(pts + 1, VIDEO_TIMESCALE))
        })
    }

    fn submit(
        &mut self,
        emit: Emit,
        resume_time: Option<i64>,
        wait: Duration,
    ) -> Result<bool, Reason> {
        let Some(qpc) = self.latest.as_ref().map(|frame| frame.qpc) else {
            return Ok(false);
        };
        let time = resume_time.unwrap_or_else(|| to_100ns(emit.pts, VIDEO_TIMESCALE));
        if emit.key {
            self.checkpoint.get_or_insert(PendingKey::new(time));
        }
        let count_drop = self.last_counted_picture != Some(qpc);
        self.last_counted_picture = Some(qpc);
        if !self.output.admit_frame() {
            self.drops.disk += u64::from(count_drop);
            self.drop_picture(emit.key, count_drop);
            return Ok(false);
        }
        let missing_credit = self.encoder.as_ref().expect("active encoder").credits() == 0;
        if missing_credit || wait == FINAL_INPUT_WAIT {
            // NeedInput can arrive shortly after the next picture is due. Give the MFT a
            // bounded chance to advance without adding another queue of live pictures.
            let result = self
                .encoder
                .as_mut()
                .expect("active encoder")
                .wait_for_credit(wait, &mut self.outputs);
            self.mux_outputs()?;
            result.map_err(|e| diagnostic("wait for encoder input", e))?;
        }
        // The lease stays live through submit. R8 copies into its own MFT sample pool.
        let texture = self.latest.as_ref().unwrap().texture();
        let (result, forced) =
            self.key_wait
                .submit(emit.key, resume_time.is_some(), |key, wait| {
                    self.encoder
                        .as_mut()
                        .expect("active encoder")
                        .submit_with_key_wait(texture, time, key, wait, &mut self.outputs)
                });
        if emit.key && !forced && self.key_wait.can_retry() {
            self.pacer.force_key();
        }
        if matches!(result, Ok(Submit::Accepted)) && forced {
            self.checkpoint
                .get_or_insert(PendingKey::new(time))
                .accepted_at
                .get_or_insert_with(Instant::now);
        }
        self.mux_outputs()?;
        let outcome = result.map_err(|e| diagnostic("submit video", e))?;
        match outcome {
            Submit::Accepted => {
                self.accepted += 1;
                self.last_input_pts = Some(emit.pts);
                self.recovered_credits += u64::from(missing_credit);
                return Ok(true);
            }
            Submit::NoCredit => self.drops.encoder_credit += u64::from(count_drop),
            Submit::NoSurface => self.drops.encoder_surface += u64::from(count_drop),
            Submit::KeyWait => self.drops.encoder_key_wait += u64::from(count_drop),
        }
        self.drop_picture(emit.key, count_drop);
        Ok(false)
    }

    fn drop_picture(&mut self, key: bool, count_drop: bool) {
        self.pacer.note_queue_drops(u64::from(count_drop));
        if key && self.key_wait.can_retry() {
            self.pacer.force_key();
        }
    }

    fn mux_outputs(&mut self) -> Result<(), Reason> {
        let missed = self.encoder.as_ref().map_or(0, Encoder::missed_keys);
        if missed > self.missed_keys {
            self.missed_keys = missed;
            self.pacer.force_key();
        }
        if self.segment.is_some() && self.pause_seal.is_none() && self.paused_end.is_none() {
            audio::poll(
                &mut self.audio,
                &mut self.sound_lost,
                &mut self.audio_progress,
                Instant::now(),
                |packet| self.output.push_audio(packet).map(|_| ()),
            );
        }
        if self.audio.is_none() {
            self.flush_reorder()?;
        }
        let now = self
            .paused_end
            .or_else(|| self.pause_seal.as_ref().map(|seal| seal.end))
            .or_else(|| {
                self.segment
                    .map(|segment| segment.at(audio::qpc(self.clock)))
            })
            .unwrap_or(0);
        #[cfg(test)]
        if self.no_initial_idr {
            for frame in &mut self.outputs {
                frame.key = false;
            }
        }
        for frame in self.outputs.drain(..) {
            if self.resume_key_in_flight == Some(frame.time) {
                self.resume_key_in_flight = None;
                if !frame.key {
                    return Err(diagnostic(
                        "resume H.264",
                        "The encoder missed the resume key",
                    ));
                }
            }
            if self.audio.is_none() || !self.output.has_video() {
                push_video(&mut self.output, &mut self.checkpoint, &frame)?;
            } else {
                self.reorder.push(frame);
            }
            while let Some(ready) =
                self.reorder
                    .pop(now, self.audio.is_none(), self.output.audio_through())
            {
                push_video(&mut self.output, &mut self.checkpoint, &ready)?;
            }
        }
        // Expire the bound even while video has produced no new output.
        while let Some(ready) =
            self.reorder
                .pop(now, self.audio.is_none(), self.output.audio_through())
        {
            push_video(&mut self.output, &mut self.checkpoint, &ready)?;
        }
        Ok(())
    }

    fn flush_reorder(&mut self) -> Result<(), Reason> {
        while let Some(frame) = self.reorder.pop(0, true, None) {
            push_video(&mut self.output, &mut self.checkpoint, &frame)?;
        }
        Ok(())
    }

    /// Continues the take without sound and remembers why.
    fn lose_sound(&mut self, reason: Reason) {
        self.audio = None;
        self.sound_lost.lose(reason);
    }

    pub(super) fn report_audio_warning(&mut self, notify: &mut dyn FnMut(WorkerEvent)) {
        use mdcap_model::recording::DEVICE_SOUND_WARNING;
        use mdcap_proto::recording::application_sound_notice;
        if let Some(audio) = &self.audio {
            audio.report_capture_loss(&mut self.sound_lost);
            // The capture verifies its process off this thread: the name follows.
            if let Some(name) = audio.application_name()
                && self.sound_application.as_ref() != Some(&name)
            {
                self.sound_application = Some(name.clone());
                notify(WorkerEvent::SoundApplication(name));
            }
        }
        if let Some(reason) = self.sound_lost.report() {
            let detail = match reason {
                Reason::Diagnostic { detail, .. }
                    if detail == DEVICE_SOUND_WARNING
                        || application_sound_notice(&detail).is_some() =>
                {
                    detail
                }
                Reason::Diagnostic {
                    operation, detail, ..
                } => format!("{operation}: {detail}"),
                reason => format!("{reason:?}"),
            };
            notify(WorkerEvent::SoundWarning(detail));
        }
    }

    fn report(&mut self, elapsed: u64, notify: &mut dyn FnMut(WorkerEvent)) {
        self.reported_at = elapsed;
        notify(WorkerEvent::Progress {
            elapsed_100ns: elapsed,
            dropped_frames: self.drops().total(),
        });
        if self.paused_end.is_none()
            && let Some(audio) = &self.audio
        {
            notify(WorkerEvent::SoundLevel(audio.take_level()));
        }
    }
}

fn pause_video_end(now: i64, pacer: &Pacer) -> i64 {
    // The pacer allocates a tick before admission. A rejected picture still owns that
    // tick, so pinning resume to it would make both offer and tick reject every retry.
    pacer
        .last_emitted_pts()
        .map_or(now, |pts| now.max(to_100ns(pts + 1, VIDEO_TIMESCALE)))
}

fn tick_while_waiting_for_capture(
    pacer: &mut Pacer,
    resume: Option<i64>,
    now: i64,
) -> Option<Emit> {
    if resume.is_some_and(|start| now - start < FRESH_FRAME_WAIT) {
        return None;
    }
    pacer.tick(now as u64)
}

#[derive(Default)]
struct KeyWait {
    fallbacks: u8,
}

impl KeyWait {
    fn can_retry(&self) -> bool {
        self.fallbacks < KEY_WAIT_FALLBACK_LIMIT
    }

    fn submit(
        &mut self,
        key: bool,
        resume: bool,
        mut submit: impl FnMut(bool, Duration) -> Result<Submit, EncoderError>,
    ) -> (Result<Submit, EncoderError>, bool) {
        let key = key || resume;
        let wait = if resume || (key && self.can_retry()) {
            CHECKPOINT_KEY_WAIT
        } else {
            Duration::ZERO
        };
        match submit(key, wait) {
            // A transform that continually needs another input cannot benefit from
            // repeated waits. After two fallbacks, let regular IDRs cut checkpoints
            // and only force a scheduled key if the encoder has drained on its own.
            Ok(Submit::KeyWait) if key && !resume => {
                self.fallbacks = self.fallbacks.saturating_add(1);
                (submit(false, Duration::ZERO), false)
            }
            Ok(Submit::Accepted) if key => {
                self.fallbacks = 0;
                (Ok(Submit::Accepted), true)
            }
            outcome => (outcome, key),
        }
    }
}

fn keep_hdr_colour(
    result: Result<Option<ColourBoxes>, SourceError>,
) -> (Option<ColourBoxes>, Option<&'static str>) {
    match result {
        Ok(Some(colour)) => (Some(colour), None),
        Ok(None) => (None, Some("Display HDR off · SDR")),
        Err(error) => {
            eprintln!("record: HDR metadata: {error}");
            (None, Some("HDR metadata unavailable · SDR"))
        }
    }
}

fn sdr_colour() -> ColourBoxes {
    ColourBoxes {
        colour: Some(Colour::desktop_sdr()),
        ..Default::default()
    }
}

#[derive(Debug)]
enum VideoStartError {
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
            Self::NoInput => f.write_str("Encoder did not accept the first picture"),
            Self::NoPicture => {
                f.write_str("Encoder produced no picture before the startup deadline")
            }
            Self::NoKey => f.write_str("Encoder did not produce a usable first key picture"),
        }
    }
}

#[derive(Debug)]
enum InitialError {
    Video(VideoStartError),
    Capture(Reason),
}

fn start_with_fallback<T>(
    allow_fallback: bool,
    mut attempt: impl FnMut(Option<&VideoStartError>) -> Result<T, InitialError>,
) -> Result<T, InitialError> {
    match attempt(None) {
        Err(InitialError::Video(error)) if allow_fallback => attempt(Some(&error)),
        result => result,
    }
}

fn fallback_warning(options: EncoderOptions, error: &VideoStartError) -> String {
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

fn start_capture_error(error: SourceError, display_capture: bool) -> Reason {
    if capture_closed(&error, display_capture) {
        Reason::TargetClosed
    } else {
        mdcap_media::reason_for_error(&error).unwrap_or_else(|| diagnostic("start capture", error))
    }
}

fn open_video(
    source: &dyn CaptureSource,
    options: &EncoderOptions,
    colour: ColourBoxes,
) -> Result<(Converter, Encoder, VideoFormat), VideoStartError> {
    let (width, height) = source.size();
    let converter = Converter::with_hdr10(
        source.device(),
        source.context(),
        width,
        height,
        2,
        options.hdr10,
    )
    .map_err(VideoStartError::Convert)?;
    let open = || Encoder::new(source.device(), options).map_err(VideoStartError::Encoder);
    let mut encoder = open()?;
    let format = VideoFormat {
        codec: match options.codec {
            RecordingCodec::Av1 => Codec::Av1,
            RecordingCodec::Hevc => Codec::Hevc,
            RecordingCodec::H264 => Codec::H264,
        },
        colour,
    };
    if options.codec != RecordingCodec::H264 {
        let texture = converter
            .startup_texture()
            .map_err(VideoStartError::Convert)?;
        first_picture(
            &mut encoder,
            &texture,
            format,
            source.visible_size(),
            #[cfg(test)]
            false,
        )?;
        drop(encoder);
        encoder = open()?;
    }
    Ok((converter, encoder, format))
}

fn first_picture(
    encoder: &mut Encoder,
    texture: &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    format: VideoFormat,
    visible: (u32, u32),
    #[cfg(test)] suppress_key: bool,
) -> Result<EncodedFrame, VideoStartError> {
    use mdcap_mux::fragment::VideoSample;
    let mut frames = Vec::new();
    let deadline = Instant::now() + ENCODER_DRAIN;
    if !encoder
        .wait_for_credit(ENCODER_DRAIN, &mut frames)
        .map_err(VideoStartError::Encoder)?
        || encoder
            .submit(texture, 0, true, &mut frames)
            .map_err(VideoStartError::Encoder)?
            != Submit::Accepted
    {
        return Err(VideoStartError::NoInput);
    }
    // Wait in streaming mode. A picture that only arrives on drain cannot start a take.
    while frames.is_empty() {
        encoder
            .poll(&mut frames)
            .map_err(VideoStartError::Encoder)?;
        if !frames.is_empty() {
            break;
        }
        if Instant::now() >= deadline {
            return Err(VideoStartError::NoPicture);
        }
        thread::sleep(Duration::from_micros(500));
    }
    let [first] = frames.as_slice() else {
        return Err(VideoStartError::NoKey);
    };
    #[cfg(test)]
    if suppress_key {
        return Err(VideoStartError::NoKey);
    }
    if !first.key {
        return Err(VideoStartError::NoKey);
    }
    let mut mux = new_mux(format, None)
        .map_err(VideoStartError::Bitstream)?
        .with_visible_size(visible.0, visible.1);
    if mux
        .push_video(VideoSample {
            data: &first.data,
            time: first.time,
            decode_time: Some(first.time),
            key: true,
            cut_here: false,
        })
        .map_err(VideoStartError::Bitstream)?
        .is_empty()
        || mux.finish(None).is_empty()
    {
        return Err(VideoStartError::NoKey);
    }
    Ok(frames.pop().unwrap())
}

fn new_mux(format: VideoFormat, config: Option<&[u8]>) -> Result<FragmentWriter, mdcap_mux::Error> {
    FragmentWriter::new_at(format, config, Cutting::Caller, 0)
}

struct PendingKey {
    time: i64,
    accepted_at: Option<Instant>,
}

impl PendingKey {
    fn new(time: i64) -> Self {
        Self {
            time,
            accepted_at: None,
        }
    }

    fn matches(&self, frame: &EncodedFrame) -> bool {
        frame.key && frame.time >= self.time
    }

    fn expired(&self, now: Instant) -> bool {
        self.accepted_at
            .is_some_and(|at| now.saturating_duration_since(at) >= KEY_DEADLINE)
    }
}

fn push_video(
    output: &mut Output,
    checkpoint: &mut Option<PendingKey>,
    frame: &EncodedFrame,
) -> Result<(), Reason> {
    let cut = checkpoint.as_ref().is_some_and(|key| key.matches(frame));
    output.push(frame, cut || frame.key_requested)?;
    if cut {
        *checkpoint = None;
    }
    Ok(())
}

fn capture_closed(error: &SourceError, watches_display: bool) -> bool {
    matches!(error, SourceError::ItemClosed)
        || (watches_display && matches!(error, SourceError::GeometryChanged))
}

fn capture_rate(rate: FrameRate, refresh: u32, window: bool) -> Result<(Ceiling, u32), Reason> {
    Ok(match rate {
        FrameRate::Fps30 => (Ceiling::Fps(30), 30),
        FrameRate::Fps60 => (Ceiling::Fps(60), 60),
        FrameRate::Fps120 => (Ceiling::Fps(120), 120),
        FrameRate::Display if refresh > 1 && window => {
            // DEVMODE truncates fractional rates. Keep their full cadence while bounding
            // input to the level negotiated before the window can move to another display.
            let fps = refresh.saturating_add(1);
            (Ceiling::Fps(fps), fps)
        }
        FrameRate::Display if refresh > 1 => (Ceiling::Display, refresh),
        FrameRate::Display => return Err(diagnostic("display mode", "Unknown refresh rate")),
    })
}

fn capture_time(clock: Clock, segment: Segment, qpc: i64, first: bool) -> Option<u64> {
    let qpc = u64::try_from(qpc).unwrap_or(0);
    let wall = clock.hundred_ns(0, qpc) as i64;
    (first || wall >= segment.wall).then(|| segment.at(wall) as u64)
}

fn capture_losses(
    lost: Vec<i64>,
    pacer: &Pacer,
    clock: Clock,
    segment: Segment,
    first: bool,
) -> u64 {
    lost.into_iter()
        .filter_map(|qpc| capture_time(clock, segment, qpc, first))
        .filter(|&time| pacer.counts_coalesced_picture(time))
        .count() as u64
}

fn border_warning(border: &BorderOutcome) -> Option<Reason> {
    (border.resolved && !border.border_off_accepted && border.access != "not requested").then(
        || {
            let detail = if border.detail.is_empty() {
                &border.access
            } else {
                &border.detail
            };
            diagnostic(
                "capture border",
                format!("Recording with the capture border ({detail})"),
            )
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_instance_failure_after_a_successful_probe_uses_one_fallback_gate() {
        // Media setup and its probe have already succeeded. Admission still owns the retry.
        let probed = RecordingCodec::Av1;
        let mut attempts = Vec::new();
        let chosen = start_with_fallback(true, |failure| {
            attempts.push(if failure.is_none() {
                probed
            } else {
                RecordingCodec::H264
            });
            if failure.is_none() {
                Err(InitialError::Video(VideoStartError::NoPicture))
            } else {
                assert!(matches!(failure, Some(VideoStartError::NoPicture)));
                Ok((123, RecordingCodec::H264))
            }
        })
        .unwrap();
        assert_eq!(attempts, [RecordingCodec::Av1, RecordingCodec::H264]);
        let (gate, codec) = chosen;
        assert_eq!((gate, codec), (123, RecordingCodec::H264));
        assert!(matches!(
            start_with_fallback(false, |_| Err::<(), _>(InitialError::Video(
                VideoStartError::NoKey
            ))),
            Err(InitialError::Video(VideoStartError::NoKey))
        ));
    }

    #[test]
    fn hdr_metadata_failure_preserves_sdr_and_reports_a_separate_cause() {
        let (colour, warning) = keep_hdr_colour(Err(SourceError::GeometryChanged));
        assert!(colour.is_none());
        assert_eq!(warning, Some("HDR metadata unavailable · SDR"));
        let mut options = EncoderOptions::new(640, 480, 60);
        options.codec = RecordingCodec::Hevc;
        assert_eq!(
            fallback_warning(options, &VideoStartError::NoPicture),
            "HEVC first picture timed out · H.264"
        );
        assert_eq!(
            fallback_warning(
                options,
                &VideoStartError::Bitstream(mdcap_mux::Error::ColourConflict("transfer", 1, 13))
            ),
            "HEVC wrong transfer (1) · H.264"
        );
    }

    #[test]
    fn paused_window_audio_registration_wakes_on_device_change_without_closing() {
        let (audio, _packets, _gate) = audio::fake_audio();
        let (wake, woken) = std::sync::mpsc::channel();
        Pipeline::wake_on_paused_audio(Some(&audio), move || wake.send(()).unwrap());
        audio.notify_change();
        assert_eq!(woken.try_recv(), Ok(()));
        assert!(!audio.capture_ended());
    }

    #[test]
    fn resume_restarts_audio_progress_timeout_after_a_long_pause() {
        let (worker, _keep_open, _) = audio::fake_audio();
        let mut audio = Some(worker);
        let mut loss = SoundLoss::default();
        let mut progress = Instant::now();
        let after_pause = progress + Duration::from_secs(12);
        let segment = resume_segment(
            Segment { wall: 0, active: 0 },
            100,
            1_000,
            &mut progress,
            after_pause,
        );
        assert_eq!(segment.at(1_000), 100);
        audio::poll(
            &mut audio,
            &mut loss,
            &mut progress,
            after_pause,
            |_| Ok(()),
        );
        assert!(audio.is_some());
        assert!(loss.report().is_none());
        audio::poll(
            &mut audio,
            &mut loss,
            &mut progress,
            after_pause + Duration::from_secs(2),
            |_| Ok(()),
        );
        assert!(audio.is_none());
        assert!(loss.report().is_some());
    }

    #[test]
    fn sealing_pause_retires_the_pre_pause_checkpoint_deadline() {
        let accepted = Instant::now();
        let mut checkpoint = Some(PendingKey {
            time: 0,
            accepted_at: Some(accepted),
        });
        let mut progress = accepted;
        let seal = PauseSeal {
            end: 100,
            audio_deadline: None,
            video_deadline: accepted,
            resume_requested: false,
        };
        let sealed_at = accepted + Duration::from_millis(15);
        seal.reset_watchdogs(&mut progress, &mut checkpoint, sealed_at);
        assert_eq!(progress, sealed_at);
        assert!(
            !checkpoint
                .as_ref()
                .is_some_and(|key| key.expired(accepted + KEY_DEADLINE))
        );
        assert!(checkpoint.is_none());
    }

    #[test]
    fn a_refused_resume_key_never_falls_back_to_a_normal_picture() {
        let mut key_wait = KeyWait {
            fallbacks: KEY_WAIT_FALLBACK_LIMIT,
        };
        let mut calls = Vec::new();
        let (outcome, forced) = key_wait.submit(true, true, |key, wait| {
            calls.push((key, wait));
            Ok(if key {
                Submit::KeyWait
            } else {
                Submit::Accepted
            })
        });
        assert!(matches!(outcome, Ok(Submit::KeyWait)));
        assert!(forced);
        assert_eq!(calls, [(true, CHECKPOINT_KEY_WAIT)]);
        let (outcome, forced) = key_wait.submit(true, true, |key, _| {
            assert!(key);
            Ok(Submit::Accepted)
        });
        assert!(matches!(outcome, Ok(Submit::Accepted)) && forced);
    }

    #[test]
    fn a_picture_held_longer_than_the_credit_wait_does_not_starve_checkpoints() {
        let (result, forced) = KeyWait::default().submit(true, false, |key, wait| {
            Ok(if key && wait < Duration::from_millis(30) {
                Submit::KeyWait
            } else {
                Submit::Accepted
            })
        });
        assert!(matches!(result, Ok(Submit::Accepted)));
        assert!(forced);
    }

    #[test]
    fn a_transform_that_needs_another_input_can_release_its_held_picture() {
        let mut held = true;
        let mut submit = |key, _| {
            if key && held {
                return Ok(Submit::KeyWait);
            }
            held = false;
            Ok(Submit::Accepted)
        };
        let mut key_wait = KeyWait::default();
        let (result, forced) = key_wait.submit(true, false, &mut submit);
        assert!(matches!(result, Ok(Submit::Accepted)));
        assert!(!forced);
        let (result, forced) = key_wait.submit(true, false, submit);
        assert!(matches!(result, Ok(Submit::Accepted)));
        assert!(forced);
    }

    #[test]
    fn an_encoder_that_always_holds_one_picture_keeps_feeding_at_display_rate() {
        let mut key_wait = KeyWait::default();
        let mut held = false;
        let mut output = 0;
        let mut spent_waiting = Duration::ZERO;
        let mut submit = |key, wait| {
            if key && held {
                spent_waiting += wait;
                return Ok(Submit::KeyWait);
            }
            // Each input releases the previous picture while taking its place.
            output += u32::from(held);
            held = true;
            Ok(Submit::Accepted)
        };
        for _ in 0..120 {
            // Ask on every picture to bound the cost even under continuous key pressure.
            let (result, _) = key_wait.submit(true, false, &mut submit);
            assert!(matches!(result, Ok(Submit::Accepted)));
        }
        assert_eq!(output, 119);
        assert_eq!(spent_waiting, 2 * CHECKPOINT_KEY_WAIT);
        assert!(!key_wait.can_retry());
    }

    #[test]
    fn window_display_rate_keeps_fractional_refreshes() {
        for (reported, actual_millihertz) in [(143, 143_975), (59, 59_940)] {
            let (ceiling, fps) = capture_rate(FrameRate::Display, reported, true).unwrap();
            assert_eq!(fps, reported + 1);
            let mut pacer = Pacer::new(ceiling).unwrap();
            for frame in 0..1000 {
                let stamp = frame * HNS_PER_SEC * 1000 / actual_millihertz;
                assert!(
                    matches!(pacer.offer(stamp), Decision::Encode { .. }),
                    "frame {frame}"
                );
            }
        }
    }

    #[test]
    fn a_natural_idr_only_satisfies_a_checkpoint_at_or_after_its_target() {
        let pending = PendingKey::new(100);
        let mut frame = EncodedFrame {
            data: Vec::new(),
            time: 99,
            key: true,
            key_requested: false,
        };
        assert!(!pending.matches(&frame));
        frame.time = 101;
        assert!(pending.matches(&frame));
        frame.key = false;
        assert!(!pending.matches(&frame));
    }

    #[test]
    fn only_display_geometry_changes_are_treated_as_target_closed() {
        for watches_display in [false, true] {
            assert!(capture_closed(&SourceError::ItemClosed, watches_display));
            assert!(!capture_closed(&SourceError::DeviceLost, watches_display));
            assert!(!capture_closed(
                &SourceError::Fp16ScalingUnsupported,
                watches_display
            ));
            assert_eq!(
                capture_closed(&SourceError::GeometryChanged, watches_display),
                watches_display
            );
        }
    }

    #[test]
    fn closure_during_media_setup_or_admission_requests_a_normal_stop() {
        for effect in [
            Effect::PrepareMedia(Options::default()),
            Effect::StartAdmission,
            Effect::ResumeAdmission,
        ] {
            assert_eq!(
                fail::effect_failure(effect, Reason::TargetClosed),
                WorkerEvent::TargetClosed
            );
            let fault = diagnostic("capture", SourceError::DeviceLost);
            assert_eq!(
                fail::effect_failure(effect, fault.clone()),
                WorkerEvent::Failed(fault)
            );
        }
        for effect in [Effect::StartAdmission, Effect::ResumeAdmission] {
            assert_eq!(
                fail::effect_failure(effect, Reason::TargetMinimized),
                WorkerEvent::TargetMinimized
            );
        }
    }

    #[test]
    fn the_first_capture_is_clamped_to_the_gate() {
        let clock = Clock::new().unwrap();
        let segment = Segment {
            wall: clock.hundred_ns(0, 1000) as i64,
            active: 0,
        };
        assert_eq!(capture_time(clock, segment, 0, true), Some(0));
        assert_eq!(capture_time(clock, segment, 0, false), None);
    }

    #[test]
    fn video_resume_rebases_at_the_later_of_now_and_the_boundary() {
        let initial = Segment {
            wall: 1_000_000,
            active: 0,
        };
        let end = audio::block_time(3 * 1024);
        let early = initial.resume(end, initial.wall + end - 1);
        assert_eq!(early.wall, initial.wall + end);
        let late = initial.resume(end, early.wall + 10 * HNS_PER_SEC as i64);
        assert_eq!(late.at(late.wall), end);
        assert_eq!(late.at(late.wall + 100_000), end + 100_000);
        let again = late.resume(end + 100_000, late.wall + 200_000);
        assert_eq!(again.at(again.wall + 50_000), end + 150_000);
    }

    #[test]
    fn rejected_maintenance_picture_cannot_occupy_the_resume_tick() {
        let mut pacer = Pacer::new(Ceiling::Display).unwrap();
        pacer.offer(0);
        let rejected = pacer.tick(60_000_060).unwrap();
        pacer.note_queue_drops(1);
        let end = pause_video_end(60_000_090, &pacer);
        let pts = from_100ns(end, VIDEO_TIMESCALE);
        pacer.resume(end as u64);
        assert_eq!(
            pacer.offer(end as u64 + 1_000),
            Decision::Encode { pts, key: true }
        );
        assert_eq!(pts, rejected.pts + 1);
    }

    #[test]
    fn resume_waits_for_a_fresh_picture_before_the_bounded_fallback() {
        let mut pacer = Pacer::new(Ceiling::Display).unwrap();
        pacer.offer(0);
        let end = 2_000_000;
        pacer.resume(end as u64);
        assert_eq!(
            tick_while_waiting_for_capture(&mut pacer, Some(end), end + FRESH_FRAME_WAIT - 1),
            None
        );
        assert_eq!(
            tick_while_waiting_for_capture(&mut pacer, Some(end), end + FRESH_FRAME_WAIT),
            Some(Emit {
                pts: from_100ns(end, VIDEO_TIMESCALE),
                key: true,
            })
        );
    }

    #[test]
    fn a_resize_without_a_returned_picture_counts_both_lost_captures() {
        let clock = Clock::new().unwrap();
        let pacer = Pacer::new(Ceiling::Display).unwrap();
        assert_eq!(
            capture_losses(
                vec![99, 101, 102],
                &pacer,
                clock,
                Segment {
                    wall: clock.hundred_ns(0, 100) as i64,
                    active: 0
                },
                false
            ),
            2
        );
    }

    #[test]
    fn border_refusal_reports_a_warning() {
        let mut border = BorderOutcome {
            access: "DeniedByUser".into(),
            ..Default::default()
        };
        assert!(border_warning(&border).is_none());
        border.resolved = true;
        assert!(
            matches!(border_warning(&border), Some(Reason::Diagnostic { detail, .. })
            if detail.contains("DeniedByUser"))
        );
        border.border_off_accepted = true;
        assert!(border_warning(&border).is_none());
    }
}
