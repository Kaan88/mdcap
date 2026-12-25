//! Capture, pacing, encoding and durable fragment submission on the media worker.

use super::*;
use audio::{Audio, AudioSetup, Reorder, SoundLoss, SoundSource};
use display::{Change, DisplayWatch};
use mdcap_capture::Clock;
use mdcap_media::{
    BorderOutcome, CaptureSource, HdrSnapshot, Pixel, SourceError, SourceOptions, WgcSource,
    convert::{Converter, SdrWhite, Yuv420Frame},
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
use startup::{RecordingEncoder, SETTLE_DEADLINE, VideoStartError, choose_video, first_key};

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
    encoder: RecordingEncoder,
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
        let setup = match &target.source {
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
                let source = WgcSource::prepare_checked(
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
                let snapshot = source.hdr_snapshot();
                let initial_gamma = snapshot
                    .as_ref()
                    .is_ok_and(|s| s.hdr_mode)
                    .then(mdcap_capture::desktop_capture_gamma)
                    .flatten();
                let gamma_probe = {
                    let probe = source.hdr_mode_probe();
                    Box::new(move || {
                        let hdr_on = probe().ok()?;
                        Some(hdr_on.then(mdcap_capture::desktop_capture_gamma).flatten())
                    })
                };
                let keep_hdr = options.keep_hdr.then(|| {
                    // One reading decides the colour, the notice and the watch's baseline.
                    let probe = source.hdr_mode_probe();
                    KeepHdr::from_snapshot(snapshot, Box::new(move || probe().ok()))
                });
                if white.is_none() {
                    eprintln!(
                        "record: SDR white unavailable; using 80 nits for display conversion"
                    );
                }
                SourceSetup {
                    source: Box::new(source),
                    display_capture: true,
                    refresh,
                    white: white.unwrap_or(1.0),
                    watched,
                    keep_hdr,
                    capture_gamma: Some((gamma_probe, initial_gamma)),
                }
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
                SourceSetup {
                    source: Box::new(window),
                    display_capture: false,
                    refresh,
                    white: 1.0,
                    watched: None,
                    keep_hdr: None,
                    capture_gamma: None,
                }
            }
        };
        Self::with_source(
            setup,
            options,
            clock,
            // AAC setup failure leaves video only. An unavailable endpoint keeps the AAC track
            // running with silence while the loopback supervisor waits for a usable device.
            || {
                audio_setup
                    .map(|setup| setup.and_then(AudioSetup::complete))
                    .transpose()
            },
            recording,
            hooks,
            |source, options, colour| {
                #[cfg(test)]
                if options.codec != RecordingCodec::H264
                    && hooks.has_fault(fail::InjectedFault::SlowCodecFallback)
                {
                    return Err(VideoStartError::NoPicture);
                }
                open_video(source, options, colour, |device, options| {
                    Encoder::new(device, options).map(|encoder| Box::new(encoder) as _)
                })
            },
        )
    }

    /// Chooses the codec, then creates the writer and the file for it. Nothing of the take
    /// exists while the codec is open (see [`startup`]), so H.264 taking over from AV1 or
    /// HEVC has no file, sample entry, sound gate or timeline to undo.
    pub(super) fn with_source(
        setup: SourceSetup,
        options: Options,
        clock: Clock,
        audio: impl FnOnce() -> Result<Option<Audio>, Reason>,
        recording: &StartedRecording,
        hooks: &fail::Hooks,
        mut open: impl FnMut(
            &dyn CaptureSource,
            &EncoderOptions,
            ColourBoxes,
        ) -> Result<VideoPath, VideoStartError>,
    ) -> Result<Self, Reason> {
        let SourceSetup {
            source,
            display_capture,
            refresh,
            white,
            watched,
            keep_hdr,
            capture_gamma,
        } = setup;
        let white = SdrWhite::from_scrgb(white as f32).map_err(|e| diagnostic("SDR white", e))?;
        let (ceiling, fps) = capture_rate(options.frame_rate, refresh, !display_capture)?;
        let (w, h) = source.size();
        let visible = source.visible_size();
        let mut requested = EncoderOptions::new(w.next_multiple_of(2), h.next_multiple_of(2), fps);
        (requested.visible_width, requested.visible_height) = visible;
        requested.codec = options.codec;
        let hdr_colour = keep_hdr.as_ref().and_then(|hdr| hdr.colour);
        requested.hdr10 = hdr_colour.is_some();
        let mut video_warnings: Vec<String> = keep_hdr
            .iter()
            .filter_map(|hdr| hdr.warning)
            .map(str::to_owned)
            .collect();
        let (video, settled, fallback) = choose_video(requested, |options| {
            let colour = hdr_colour
                .filter(|_| options.hdr10)
                .unwrap_or_else(sdr_colour);
            open(&*source, options, colour)
        })
        .map_err(|error| match error {
            VideoStartError::Convert(error) => diagnostic("prepare conversion", error),
            error => diagnostic("prepare H.264", error),
        })?;
        video_warnings.extend(fallback);
        let VideoPath {
            mut converter,
            encoder,
            format,
        } = video;
        let (mut audio, mut sound_lost) = match audio() {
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
        // The HDR mode is watched only by a take that records HDR. A Keep HDR request
        // that ended up as SDR, for the display's sake or the codec's, is an SDR take
        // like any other: it follows the SDR white level and keeps recording.
        let hdr_probe = keep_hdr
            .filter(|_| settled.hdr10)
            .map(|hdr| (hdr.probe, hdr.mode));
        let gamma_probe = capture_gamma.filter(|_| !settled.hdr10);
        if let Some((_, initial)) = &gamma_probe {
            converter.set_capture_gamma(*initial);
        }
        let display = if watched.is_some() || hdr_probe.is_some() || gamma_probe.is_some() {
            Some(
                DisplayWatch::start(watched, hdr_probe, gamma_probe)
                    .map_err(|e| io_diagnostic("watch display", e))?,
            )
        } else {
            None
        };
        // The one file of the take, created for the codec that was settled above.
        let (file, events) = hooks
            .start_file(recording)
            .map_err(|e| io_diagnostic("prepare file", e))?;
        Ok(Self {
            converter,
            encoder,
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
}

impl CapturePipeline for Pipeline {
    fn start(&mut self) -> Result<(), Reason> {
        // Both clocks start here, even if the first picture is delivered later.
        let gate = audio::qpc(self.clock);
        self.source.start().map_err(|error| {
            if capture_closed(&error, self.display_capture) {
                Reason::TargetClosed
            } else {
                mdcap_media::reason_for_error(&error)
                    .unwrap_or_else(|| diagnostic("start capture", error))
            }
        })?;
        // A sound worker that died before the gate costs the sound, not the take.
        if let Some(audio) = &mut self.audio
            && let Err(reason) = audio.start(gate)
        {
            self.lose_sound(reason);
        }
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
        let result = self.encoder.poll(&mut self.outputs);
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
        let result = self.encoder.finish(ENCODER_DRAIN, &mut self.outputs);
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
        if self.encoder.in_flight() > 0 {
            let result = self.encoder.poll(&mut self.outputs);
            self.mux_outputs()?;
            result.map_err(|e| diagnostic("pause H.264", e))?;
        }
        let seal = self.pause_seal.as_ref().expect("pause in progress");
        if self.encoder.in_flight() > 0 {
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
        while let Some(change) = self.display.as_ref().and_then(DisplayWatch::change) {
            match change {
                Change::White(white) => self.white = white,
                Change::CaptureGamma(gamma) => self.converter.set_capture_gamma(gamma),
                Change::HdrModeChanged => {
                    notify(WorkerEvent::VideoWarning(
                        "Display HDR changed · stopping".into(),
                    ));
                    notify(WorkerEvent::HdrModeChanged);
                    return false;
                }
                Change::Closed => {
                    notify(WorkerEvent::TargetClosed);
                    return false;
                }
            }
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
        let missing_credit = self.encoder.credits() == 0;
        if missing_credit || wait == FINAL_INPUT_WAIT {
            // NeedInput can arrive shortly after the next picture is due. Give the MFT a
            // bounded chance to advance without adding another queue of live pictures.
            let result = self.encoder.wait_for_credit(wait, &mut self.outputs);
            self.mux_outputs()?;
            result.map_err(|e| diagnostic("wait for encoder input", e))?;
        }
        // The lease stays live through submit. R8 copies into its own MFT sample pool.
        let texture = self.latest.as_ref().unwrap().texture();
        let (result, forced) =
            self.key_wait
                .submit(emit.key, resume_time.is_some(), |key, wait| {
                    self.encoder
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
        let missed = self.encoder.missed_keys();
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

/// What preparation learned about the capture source before the codec is chosen.
pub(super) struct SourceSetup {
    pub(super) source: Box<dyn CaptureSource>,
    pub(super) display_capture: bool,
    /// The display's refresh rate, or zero when the frame rate does not follow it.
    pub(super) refresh: u32,
    /// SDR white in scRGB units.
    pub(super) white: f64,
    pub(super) watched: Option<mdcap_capture::RecordingDisplay>,
    pub(super) keep_hdr: Option<KeepHdr>,
    pub(super) capture_gamma: Option<display::GammaProbe>,
}

/// The Keep HDR decision. All of it comes from one reading of the display, so the colour
/// recorded and the mode the watch compares against cannot describe different moments.
pub(super) struct KeepHdr {
    /// The HDR10 description to record with, or `None` for the SDR path.
    colour: Option<ColourBoxes>,
    warning: Option<&'static str>,
    /// The display's HDR mode in that reading. `None` when the reading itself failed: the
    /// watch then takes its first sample as the baseline.
    mode: Option<bool>,
    probe: Box<dyn Fn() -> Option<bool> + Send>,
}

impl KeepHdr {
    fn from_snapshot(
        snapshot: Result<HdrSnapshot, SourceError>,
        probe: Box<dyn Fn() -> Option<bool> + Send>,
    ) -> Self {
        let (colour, warning, mode) = match snapshot {
            Ok(HdrSnapshot {
                colour: Ok(Some(colour)),
                ..
            }) => (Some(colour), None, Some(true)),
            Ok(HdrSnapshot {
                hdr_mode: false, ..
            }) => (None, Some("Display HDR off · SDR"), Some(false)),
            Ok(HdrSnapshot {
                hdr_mode: true,
                colour,
            }) => {
                if let Err(error) = colour {
                    eprintln!("record: HDR metadata: {error}");
                }
                (None, Some("HDR metadata unavailable · SDR"), Some(true))
            }
            Err(error) => {
                eprintln!("record: HDR mode: {error}");
                (None, Some("HDR metadata unavailable · SDR"), None)
            }
        };
        Self {
            colour,
            warning,
            mode,
            probe,
        }
    }
}

/// The converter and the encoder of one codec, with the sample entry they produce.
pub(super) struct VideoPath {
    pub(super) converter: Converter,
    pub(super) encoder: RecordingEncoder,
    pub(super) format: VideoFormat,
}

fn sdr_colour() -> ColourBoxes {
    ColourBoxes {
        colour: Some(Colour::desktop_sdr()),
        ..Default::default()
    }
}

/// Opens the converter and the recording encoder for `options`. H.264 is opened and
/// nothing more, as it always was. AV1 and HEVC first have to return a usable key picture
/// from a transform of their own. The recording then starts on a fresh transform with
/// nothing in flight, so its first picture is requested as a key exactly as for H.264.
/// `open_encoder` opens one transform. The recorder passes the hardware encoder.
pub(super) fn open_video(
    source: &dyn CaptureSource,
    options: &EncoderOptions,
    colour: ColourBoxes,
    mut open_encoder: impl FnMut(
        &windows::Win32::Graphics::Direct3D11::ID3D11Device,
        &EncoderOptions,
    ) -> Result<RecordingEncoder, EncoderError>,
) -> Result<VideoPath, VideoStartError> {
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
    let mut open = || open_encoder(source.device(), options).map_err(VideoStartError::Encoder);
    let format = VideoFormat {
        codec: match options.codec {
            RecordingCodec::Av1 => Codec::Av1,
            RecordingCodec::Hevc => Codec::Hevc,
            RecordingCodec::H264 => Codec::H264,
        },
        colour,
    };
    if options.codec != RecordingCodec::H264 {
        let mut probe = open()?;
        let picture = converter
            .startup_texture()
            .map_err(VideoStartError::Convert)?;
        first_key(
            &mut *probe,
            &picture,
            Duration::from_nanos(1_000_000_000 / u64::from(options.fps)),
            SETTLE_DEADLINE,
            |key| usable_key(key, format, source.visible_size()),
        )?;
    }
    Ok(VideoPath {
        converter,
        encoder: open()?,
        format,
    })
}

/// A key is usable when the take's writer accepts it as the first sample: its headers
/// parse, they agree with the colour the file will state, and a fragment comes out.
pub(super) fn usable_key(
    key: &EncodedFrame,
    format: VideoFormat,
    visible: (u32, u32),
) -> Result<(), VideoStartError> {
    use mdcap_mux::fragment::VideoSample;
    let mut mux = new_mux(format, None)
        .map_err(VideoStartError::Bitstream)?
        .with_visible_size(visible.0, visible.1);
    if mux
        .push_video(VideoSample {
            data: &key.data,
            time: key.time,
            decode_time: Some(key.time),
            key: true,
            cut_here: false,
        })
        .map_err(VideoStartError::Bitstream)?
        .is_empty()
        || mux.finish(None).is_empty()
    {
        return Err(VideoStartError::NoKey);
    }
    Ok(())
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
#[path = "pipeline_start_tests.rs"]
mod start_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keep_hdr_takes_its_colour_and_its_baseline_from_one_reading() {
        let hdr = ColourBoxes {
            colour: Some(Colour::hdr10()),
            ..Default::default()
        };
        // The probe is a later reading. It must not be consulted for the baseline: here it
        // says the opposite of every snapshot.
        let plan = |snapshot: Result<HdrSnapshot, SourceError>| {
            let flipped = !snapshot.as_ref().is_ok_and(|s| s.hdr_mode);
            let asked = Arc::new(AtomicBool::new(false));
            let seen = asked.clone();
            let keep = KeepHdr::from_snapshot(
                snapshot,
                Box::new(move || {
                    seen.store(true, Ordering::Release);
                    Some(flipped)
                }),
            );
            assert!(!asked.load(Ordering::Acquire));
            (keep.colour, keep.warning, keep.mode)
        };
        assert_eq!(
            plan(Ok(HdrSnapshot {
                hdr_mode: true,
                colour: Ok(Some(hdr)),
            })),
            (Some(hdr), None, Some(true))
        );
        // SDR at the reading: an SDR take, whose HDR mode is not watched at all.
        assert_eq!(
            plan(Ok(HdrSnapshot {
                hdr_mode: false,
                colour: Ok(None),
            })),
            (None, Some("Display HDR off · SDR"), Some(false))
        );
        assert_eq!(
            plan(Ok(HdrSnapshot {
                hdr_mode: true,
                colour: Err(SourceError::GeometryChanged),
            })),
            (None, Some("HDR metadata unavailable · SDR"), Some(true))
        );
        assert_eq!(
            plan(Err(SourceError::GeometryChanged)),
            (None, Some("HDR metadata unavailable · SDR"), None)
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
