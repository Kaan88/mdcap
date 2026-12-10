//! Capture, pacing, encoding and durable fragment submission on the media worker.

use super::*;
use audio::{Audio, AudioSetup, Message, Reorder, SoundLoss};
use display::{Change, DisplayWatch};
use mdcap_capture::Clock;
use mdcap_media::{
    BorderOutcome, CaptureSource, Pixel, SourceError, SourceOptions, WgcSource,
    convert::{Converter, Nv12Frame, SdrWhite},
    encoder::{EncodedFrame, Encoder, EncoderError, EncoderOptions, Submit},
};
use mdcap_model::{
    pacing::{Ceiling, Decision, Emit, HNS_PER_SEC, Pacer},
    recording::{FrameRate, Sound},
};
use mdcap_mux::{
    entry::{Colour, ColourBoxes},
    fragment::{Codec, Cutting, FragmentWriter, VIDEO_TIMESCALE, VideoFormat},
    movie::to_100ns,
};

const CAPTURE_WAIT: Duration = Duration::from_millis(5);
const INPUT_CREDIT_WAIT: Duration = Duration::from_millis(5);
const FINAL_INPUT_WAIT: Duration = Duration::from_millis(100);
const ENCODER_DRAIN: Duration = Duration::from_secs(2);
const CHECKPOINT_KEY_WAIT: Duration = Duration::from_millis(50);
const KEY_WAIT_FALLBACK_LIMIT: u8 = 2;
const KEY_DEADLINE: Duration = Duration::from_secs(10);
const AUDIO_PROGRESS_LIMIT: Duration = Duration::from_secs(2);
const REPORT_EVERY: u64 = HNS_PER_SEC / 4;

pub(super) struct Pipeline {
    // Release converter and encoder before leaving the source thread's COM apartment.
    latest: Option<Nv12Frame>,
    converter: Converter,
    encoder: Encoder,
    source: Box<dyn CaptureSource>,
    white: SdrWhite,
    display: Option<DisplayWatch>,
    display_capture: bool,
    pacer: Pacer,
    output: Output,
    audio: Option<Audio>,
    audio_progress: Instant,
    sound_lost: SoundLoss,
    reorder: Reorder,
    clock: Clock,
    gate: Option<u64>,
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
    #[cfg(test)]
    encoder_fault: bool,
    #[cfg(test)]
    stop_before_drain: bool,
    #[cfg(test)]
    no_initial_idr: bool,
}

impl Pipeline {
    pub(super) fn prepare(
        target: &PreparedTarget,
        options: Options,
        recording: &StartedRecording,
        hooks: &fail::Hooks,
        prepared_window: Option<Result<WindowSource, Reason>>,
    ) -> Result<Self, Reason> {
        let clock = Clock::new().map_err(|e| diagnostic("QPC", e))?;
        let audio_setup = (options.sound == Sound::System).then(|| {
            AudioSetup::begin(
                clock,
                #[cfg(test)]
                hooks.has_fault(fail::InjectedFault::FinalAudioFailure),
            )
        });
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
                source = Box::new(
                    WgcSource::prepare_checked(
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
                    })?,
                );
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
                })??;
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
        let converter = Converter::new(source.device(), source.context(), w, h, 2)
            .map_err(|e| diagnostic("prepare conversion", e))?;
        let mut encoder_options =
            EncoderOptions::new(w.next_multiple_of(2), h.next_multiple_of(2), fps);
        (
            encoder_options.visible_width,
            encoder_options.visible_height,
        ) = visible;
        let encoder = Encoder::new(source.device(), &encoder_options)
            .map_err(|e| diagnostic("prepare H.264", e))?;
        // A sound request the machine cannot honour (no endpoint, no AAC encoder, a hung
        // audio stack) warns and continues as a video-only take instead of failing Accept.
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
        let mux = match new_mux(audio.as_ref().map(|audio| audio.config.as_slice())) {
            Err(mdcap_mux::Error::BadAudioConfig) if audio.is_some() => {
                audio = None;
                sound_lost = Some(diagnostic("prepare AAC", mdcap_mux::Error::BadAudioConfig));
                new_mux(None)
            }
            result => result,
        }
        .and_then(|mux| mux.with_nominal_frame_duration((HNS_PER_SEC / u64::from(fps)) as i64))
        .map_err(|e| diagnostic("prepare MP4", e))?
        .with_visible_size(visible.0, visible.1);
        let display = display
            .map(DisplayWatch::start)
            .transpose()
            .map_err(|e| io_diagnostic("watch display", e))?;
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
            reorder: Reorder::default(),
            clock,
            gate: None,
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
        let gate = self.clock.now();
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
            && let Err(reason) = audio.start(self.clock, gate)
        {
            self.lose_sound(reason);
        }
        self.gate = Some(gate);
        self.audio_progress = Instant::now();
        self.encoder_pending = true;
        Ok(())
    }

    /// False once work needs a Stop effect. Faults instead go through Quiesce.
    fn step(&mut self, notify: &mut dyn FnMut(WorkerEvent)) -> Result<bool, Reason> {
        let Some(gate) = self.gate else {
            return Ok(false);
        };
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
            .and_then(|key| key.accepted_at)
            .is_some_and(|accepted| accepted.elapsed() >= KEY_DEADLINE)
        {
            return Err(diagnostic(
                "encode video",
                "The encoder did not produce a checkpoint key frame",
            ));
        }
        let now = self.clock.hundred_ns(gate, self.clock.now());
        match self.display.as_ref().and_then(DisplayWatch::change) {
            Some(Change::White(white)) => self.white = white,
            Some(Change::Closed) => {
                notify(WorkerEvent::TargetClosed);
                return Ok(false);
            }
            None => {}
        }
        if let Some(retry) = self.pacer.retry_key(now) {
            self.submit(retry, INPUT_CREDIT_WAIT)?;
        }
        // Window availability events are handled in R16b. Until then a missing picture
        // follows the normal pacer tick path.
        let frame = match self.source.next_frame(CAPTURE_WAIT) {
            Ok(frame) => frame,
            Err(error) if capture_closed(&error, self.display_capture) => {
                notify(WorkerEvent::TargetClosed);
                return Ok(false);
            }
            // DeviceLost and other faults leave the encoder potentially unusable.
            Err(error) => return Err(diagnostic("capture", error)),
        };
        let first = self.latest.is_none();
        let before_offer = self.pacer.clone();
        let emit = if let Some(frame) = frame {
            if let Some(discarded) = frame.discarded_qpc
                && let Some(time) = capture_time(self.clock, gate, discarded, first)
                && self.pacer.counts_coalesced_picture(time)
            {
                self.drops.capture += 1;
            }
            let Some(time) = capture_time(self.clock, gate, frame.qpc, first) else {
                return Ok(true);
            };
            if self
                .latest
                .as_ref()
                .is_some_and(|latest| frame.qpc <= latest.qpc)
            {
                return Ok(true);
            }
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
            self.pacer
                .tick(self.clock.hundred_ns(gate, self.clock.now()))
        };
        self.drops.capture += capture_losses(
            self.source.take_lost_frames(),
            &before_offer,
            self.clock,
            gate,
            first,
        );
        if !self.border_reported
            && let Some(warning) = border_warning(self.source.border())
        {
            self.border_reported = true;
            notify(WorkerEvent::Warning(Some(warning)));
            self.sound_lost.overwritten();
            self.report_audio_warning(notify);
        }
        if let Some(emit) = emit {
            self.submit(emit, INPUT_CREDIT_WAIT)?;
        }
        let now = self.clock.hundred_ns(gate, self.clock.now());
        if now.saturating_sub(self.reported_at) >= REPORT_EVERY {
            self.report(now, notify);
        }
        Ok(true)
    }

    fn stop(&mut self, notify: &mut dyn FnMut(WorkerEvent)) -> Result<(), Reason> {
        let Some(gate) = self.gate.take() else {
            return Ok(());
        };
        #[cfg(test)]
        if self.stop_before_drain {
            return Err(diagnostic(
                "stop capture",
                "injected fault before encoder drain",
            ));
        }
        let elapsed = self.clock.hundred_ns(gate, self.clock.now());
        if let Some(trailing) = self.pacer.finish_trailing() {
            self.submit(trailing, FINAL_INPUT_WAIT)?;
        }
        let video_end = self.last_input_pts.map_or(elapsed as i64, |pts| {
            (elapsed as i64).max(to_100ns(pts + 1, VIDEO_TIMESCALE))
        });
        let end = if let Some(audio) = &self.audio {
            let (frames, end) = audio::stop_boundary(video_end);
            audio.begin_stop(frames);
            end
        } else {
            video_end
        };
        self.drain_encoder()?;
        if let Some(audio) = self.audio.take()
            && self.output.has_video()
            && let Err(reason) = audio.drain(|packet| {
                self.output.push_audio(&packet);
            })
        {
            self.lose_sound(reason);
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
        self.report(elapsed, notify);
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
    fn submit(&mut self, emit: Emit, wait: Duration) -> Result<(), Reason> {
        let Some(qpc) = self.latest.as_ref().map(|frame| frame.qpc) else {
            return Ok(());
        };
        let time = to_100ns(emit.pts, VIDEO_TIMESCALE);
        if emit.key {
            self.checkpoint.get_or_insert(PendingKey::new(time));
        }
        let count_drop = self.last_counted_picture != Some(qpc);
        self.last_counted_picture = Some(qpc);
        if !self.output.admit_frame() {
            self.drops.disk += u64::from(count_drop);
            self.drop_picture(emit.key, count_drop);
            return Ok(());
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
        let (result, forced) = self.key_wait.submit(emit.key, |key, wait| {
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
                return Ok(());
            }
            Submit::NoCredit => self.drops.encoder_credit += u64::from(count_drop),
            Submit::NoSurface => self.drops.encoder_surface += u64::from(count_drop),
            Submit::KeyWait => self.drops.encoder_key_wait += u64::from(count_drop),
        }
        self.drop_picture(emit.key, count_drop);
        Ok(())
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
        if self.gate.is_some() && self.output.has_video() {
            self.poll_audio();
        }
        if self.audio.is_none() {
            self.flush_reorder()?;
        }
        let now = self.gate.map_or(0, |gate| {
            self.clock.hundred_ns(gate, self.clock.now()) as i64
        });
        #[cfg(test)]
        if self.no_initial_idr {
            for frame in &mut self.outputs {
                frame.key = false;
            }
        }
        for frame in self.outputs.drain(..) {
            if self.audio.is_none() || !self.output.has_video() {
                push_video(&mut self.output, &mut self.checkpoint, &frame)?;
            } else {
                self.reorder.push(frame);
            }
            while let Some(ready) = self.reorder.pop(now, self.audio.is_none()) {
                push_video(&mut self.output, &mut self.checkpoint, &ready)?;
            }
        }
        // Expire the bound even while video has produced no new output.
        while let Some(ready) = self.reorder.pop(now, self.audio.is_none()) {
            push_video(&mut self.output, &mut self.checkpoint, &ready)?;
        }
        Ok(())
    }

    fn poll_audio(&mut self) {
        let Some(audio) = &self.audio else {
            return;
        };
        // Fixed work per step even when the audio worker is catching up.
        for _ in 0..32 {
            let reason = match audio.packets.try_recv() {
                Ok(Message::Packet(packet)) => {
                    self.audio_progress = Instant::now();
                    if self.output.push_audio(&packet) {
                        self.reorder.audio_packet(&packet);
                    }
                    continue;
                }
                Ok(Message::Failed(reason)) => reason,
                Ok(Message::Done) => diagnostic("audio worker", "Sound ended before Stop"),
                Err(mpsc::TryRecvError::Empty) => {
                    if self.audio_progress.elapsed() < AUDIO_PROGRESS_LIMIT {
                        return;
                    }
                    diagnostic(
                        "audio worker",
                        "No system sound packets reached the recorder",
                    )
                }
                Err(error) => diagnostic("audio worker", error),
            };
            self.lose_sound(reason);
            return;
        }
    }

    fn flush_reorder(&mut self) -> Result<(), Reason> {
        while let Some(frame) = self.reorder.pop(0, true) {
            push_video(&mut self.output, &mut self.checkpoint, &frame)?;
        }
        Ok(())
    }

    /// Continues the take without sound and remembers why.
    fn lose_sound(&mut self, reason: Reason) {
        self.audio = None;
        self.sound_lost.lose(reason);
    }

    fn report_audio_warning(&mut self, notify: &mut dyn FnMut(WorkerEvent)) {
        if let Some(reason) = self.sound_lost.report() {
            let detail = match reason {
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
        if let Some(audio) = &self.audio {
            notify(WorkerEvent::SoundLevel(
                (audio.level.take().clamp(0.0, 1.0) * 100.0).round() as u8,
            ));
        }
    }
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
        mut submit: impl FnMut(bool, Duration) -> Result<Submit, EncoderError>,
    ) -> (Result<Submit, EncoderError>, bool) {
        let wait = if key && self.can_retry() {
            CHECKPOINT_KEY_WAIT
        } else {
            Duration::ZERO
        };
        match submit(key, wait) {
            // A transform that continually needs another input cannot benefit from
            // repeated waits. After two fallbacks, let regular IDRs cut checkpoints
            // and only force a scheduled key if the encoder has drained on its own.
            Ok(Submit::KeyWait) if key => {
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

fn new_mux(config: Option<&[u8]>) -> Result<FragmentWriter, mdcap_mux::Error> {
    FragmentWriter::new_at(
        VideoFormat {
            codec: Codec::H264,
            colour: ColourBoxes {
                colour: Some(Colour::bt709()),
                ..Default::default()
            },
        },
        config,
        Cutting::Caller,
        0,
    )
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

fn capture_time(clock: Clock, gate: u64, qpc: i64, first: bool) -> Option<u64> {
    let qpc = u64::try_from(qpc).unwrap_or(0);
    (first || qpc >= gate).then(|| clock.hundred_ns(gate, qpc))
}

fn capture_losses(lost: Vec<i64>, pacer: &Pacer, clock: Clock, gate: u64, first: bool) -> u64 {
    lost.into_iter()
        .filter_map(|qpc| capture_time(clock, gate, qpc, first))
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
    fn a_picture_held_longer_than_the_credit_wait_does_not_starve_checkpoints() {
        let (result, forced) = KeyWait::default().submit(true, |key, wait| {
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
        let (result, forced) = key_wait.submit(true, &mut submit);
        assert!(matches!(result, Ok(Submit::Accepted)));
        assert!(!forced);
        let (result, forced) = key_wait.submit(true, submit);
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
            let (result, _) = key_wait.submit(true, &mut submit);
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
        ] {
            assert_eq!(
                fail::effect_failure(effect, Reason::TargetClosed),
                WorkerEvent::TargetClosed
            );
            assert_eq!(
                fail::effect_failure(effect, Reason::TargetMinimized),
                WorkerEvent::StartWindowUnavailable
            );
            let fault = diagnostic("capture", SourceError::DeviceLost);
            assert_eq!(
                fail::effect_failure(effect, fault.clone()),
                WorkerEvent::Failed(fault)
            );
        }
    }

    #[test]
    fn the_first_capture_is_clamped_to_the_gate() {
        let clock = Clock::new().unwrap();
        assert_eq!(capture_time(clock, 101, 100, true), Some(0));
        assert_eq!(capture_time(clock, 101, 100, false), None);
    }

    #[test]
    fn a_resize_without_a_returned_picture_counts_both_lost_captures() {
        let clock = Clock::new().unwrap();
        let pacer = Pacer::new(Ceiling::Display).unwrap();
        assert_eq!(
            capture_losses(vec![99, 101, 102], &pacer, clock, 100, false),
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
