//! Capture, pacing, encoding and durable fragment submission on the media worker.

use super::*;
use audio::{Audio, Message, Reorder, SoundLoss};
use display::{Change, DisplayWatch};
use mdcap_capture::Clock;
use mdcap_media::{
    BorderOutcome, CaptureSource, Pixel, SourceError, SourceOptions, WgcSource,
    convert::{Converter, Nv12Frame, SdrWhite},
    encoder::{EncodedFrame, Encoder, EncoderOptions, Submit},
};
use mdcap_model::{
    pacing::{Ceiling, Decision, Emit, HNS_PER_SEC, Pacer},
    recording::{FrameRate, Sound},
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
const REPORT_EVERY: u64 = HNS_PER_SEC / 4;
const FRESH_FRAME_WAIT: i64 = HNS_PER_SEC as i64;

#[derive(Clone, Copy)]
struct Segment {
    wall: i64,
    active: i64,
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
    latest: Option<Nv12Frame>,
    converter: Converter,
    encoder: Encoder,
    source: Box<dyn CaptureSource>,
    white: SdrWhite,
    display: Option<DisplayWatch>,
    pacer: Pacer,
    output: Output,
    audio: Option<Audio>,
    sound_lost: SoundLoss,
    reorder: Reorder,
    clock: Clock,
    segment: Option<Segment>,
    paused_end: Option<i64>,
    paused_sound_warning: bool,
    resume_key: Option<i64>,
    resume_key_in_flight: Option<i64>,
    encoder_pending: bool,
    outputs: Vec<EncodedFrame>,
    reported_at: u64,
    accepted: u64,
    last_input_pts: Option<u64>,
    missed_keys: u64,
    drops: RecordingDrops,
    recovered_credits: u64,
    converted: u64,
    border_reported: bool,
    #[cfg(test)]
    encoder_fault: bool,
    #[cfg(test)]
    stop_before_drain: bool,
}

impl Pipeline {
    pub(super) fn prepare(
        target: &PreparedTarget,
        options: Options,
        recording: &StartedRecording,
        hooks: &fail::Hooks,
    ) -> Result<Self, Reason> {
        let source: Box<dyn CaptureSource>;
        let (refresh, white, display) = match &target.source {
            PreparedSource::Display { display, capture } => {
                let (refresh, white, watched) = mdcap_capture::recording_display_mode(*display)
                    .map_err(|e| diagnostic("display mode", e))?;
                source = Box::new(
                    WgcSource::prepare(SourceOptions {
                        target: *capture,
                        pointer: options.cursor,
                        pixel: Pixel::Fp16,
                        hide_border: true,
                    })
                    .map_err(|e| diagnostic("prepare capture", e))?,
                );
                (refresh, white, Some(watched))
            }
            PreparedSource::Window(window) => {
                source = Box::new(window.prepare(options.cursor)?);
                let refresh = if options.frame_rate == FrameRate::Display {
                    let (refresh, _, _) = mdcap_capture::recording_display_mode(window.bounds()?)
                        .map_err(|e| diagnostic("display mode", e))?;
                    refresh
                } else {
                    0
                };
                (refresh, 1.0, None)
            }
        };
        let white = SdrWhite::from_scrgb(white as f32).map_err(|e| diagnostic("SDR white", e))?;
        let (ceiling, fps) = match options.frame_rate {
            FrameRate::Fps30 => (Ceiling::Fps(30), 30),
            FrameRate::Fps60 => (Ceiling::Fps(60), 60),
            FrameRate::Fps120 => (Ceiling::Fps(120), 120),
            FrameRate::Display if refresh > 1 => (Ceiling::Display, refresh),
            FrameRate::Display => return Err(diagnostic("display mode", "Unknown refresh rate")),
        };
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
        let clock = Clock::new().map_err(|e| diagnostic("QPC", e))?;
        // A sound request the machine cannot honour (no endpoint, no AAC encoder, a hung
        // audio stack) warns and continues as a video-only take instead of failing Accept.
        let (audio, sound_lost) = match (options.sound == Sound::System)
            .then(|| Audio::prepare(clock))
            .transpose()
        {
            Ok(audio) => (audio, None),
            Err(reason) => (None, Some(reason)),
        };
        let mux = FragmentWriter::new_at(
            VideoFormat {
                codec: Codec::H264,
                colour: ColourBoxes {
                    colour: Some(Colour::bt709()),
                    ..Default::default()
                },
            },
            audio.as_ref().map(|audio| audio.config.as_slice()),
            Cutting::Caller,
            0,
        )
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
            pacer: Pacer::new(ceiling).expect("positive FPS"),
            output: Output::new(mux, file, events),
            audio,
            sound_lost: SoundLoss::new(sound_lost),
            reorder: Reorder::default(),
            clock,
            segment: None,
            paused_end: None,
            paused_sound_warning: false,
            resume_key: None,
            resume_key_in_flight: None,
            encoder_pending: false,
            latest: None,
            outputs: Vec::new(),
            reported_at: 0,
            accepted: 0,
            last_input_pts: None,
            missed_keys: 0,
            drops: RecordingDrops::default(),
            recovered_credits: 0,
            converted: 0,
            border_reported: false,
            #[cfg(test)]
            encoder_fault: hooks.encoder_fault(),
            #[cfg(test)]
            stop_before_drain: hooks.stop_before_drain(),
        })
    }
}

impl CapturePipeline for Pipeline {
    fn start(&mut self) -> Result<(), Reason> {
        // Both clocks start here, even if the first picture is delivered later.
        let gate = audio::qpc(self.clock);
        self.source.start().map_err(|error| {
            if capture_closed(&error, self.display.is_some()) {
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
        self.encoder_pending = true;
        Ok(())
    }

    /// False once work needs a Stop effect. Faults instead go through Quiesce.
    fn admitting(&self) -> bool {
        self.segment.is_some() && self.paused_end.is_none()
    }

    fn step(&mut self, notify: &mut dyn FnMut(WorkerEvent)) -> Result<bool, Reason> {
        if !self.admitting() {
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
        let now = segment.at(audio::qpc(self.clock)) as u64;
        if !self.check_display(notify) {
            return Ok(false);
        }
        if let Some(retry) = self.pacer.retry_key(now) {
            self.submit(retry, None, INPUT_CREDIT_WAIT)?;
        }
        // Window availability events are handled in R16b. Until then a missing picture
        // follows the normal pacer tick path.
        let frame = match self.source.next_frame(CAPTURE_WAIT) {
            Ok(frame) => frame,
            Err(error) if capture_closed(&error, self.display.is_some()) => {
                notify(WorkerEvent::TargetClosed);
                return Ok(false);
            }
            // DeviceLost and other faults leave the encoder potentially unusable.
            Err(error) => return Err(diagnostic("capture", error)),
        };
        // Keep the resume timestamp pending if the encoder or disk cannot admit the key yet.
        let resume_pacer = self.resume_key.map(|_| self.pacer.clone());
        let first = self.latest.is_none() && segment.active == 0;
        let emit = if let Some(frame) = frame {
            if let Some(discarded) = frame.discarded_qpc
                && let Some(time) = capture_time(self.clock, segment, discarded, first)
                && self.pacer.counts_coalesced_picture(time)
            {
                self.drops.capture += 1;
            }
            let Some(time) = capture_time(self.clock, segment, frame.qpc, first) else {
                return Ok(true);
            };
            let decision = self.pacer.offer(time);
            // Tick may encode the last ceiling-skipped picture if the screen holds, so every
            // newer picture is converted, also the ones the ceiling skips. Converting is the
            // cheapest way to keep it: one FP16 to NV12 pass costs less GPU time than a raw
            // copy of the FP16 picture (R15 review measurement in docs/recorder-plan.md).
            if self
                .latest
                .as_ref()
                .is_none_or(|latest| frame.qpc > latest.qpc)
            {
                self.converted += 1;
                self.latest = Some(
                    self.converter
                        .convert(&frame, self.white)
                        .map_err(|e| diagnostic("convert video", e))?,
                );
            }
            match decision {
                Decision::Encode { pts, key } => Some(Emit { pts, key }),
                Decision::Skip => None,
            }
        } else {
            let now = segment.at(audio::qpc(self.clock));
            tick_while_waiting_for_capture(&mut self.pacer, self.resume_key, now)
        };
        if !self.border_reported
            && let Some(warning) = border_warning(self.source.border())
        {
            self.border_reported = true;
            notify(WorkerEvent::Warning(Some(warning)));
            self.sound_lost.overwritten();
            self.report_audio_warning(notify);
        }
        if let Some(emit) = emit {
            if self.submit(emit, self.resume_key, INPUT_CREDIT_WAIT)? {
                self.resume_key_in_flight = self.resume_key.take().or(self.resume_key_in_flight);
            } else if let Some(pacer) = resume_pacer {
                self.pacer = pacer;
                self.pacer.note_queue_drops(1);
            }
        }
        let now = segment.at(audio::qpc(self.clock)) as u64;
        if now.saturating_sub(self.reported_at) >= REPORT_EVERY {
            self.report(now, notify);
        }
        Ok(true)
    }

    fn pause(&mut self, notify: &mut dyn FnMut(WorkerEvent)) -> Result<(), Reason> {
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
        if let Some(audio) = &self.audio {
            let (requested, aligned) = audio::stop_boundary(video_end);
            end = aligned;
            match audio.pause(requested, |packet| {
                self.reorder.audio_packet(&packet);
                self.output.push_audio(packet)
            }) {
                Ok(block) => end = audio::block_time(block),
                Err(reason) => self.lose_sound(reason),
            }
        }
        // Collect the current GOP without ending the encoder stream.
        let deadline = std::time::Instant::now() + ENCODER_DRAIN;
        while self.encoder.in_flight() > 0 {
            let result = self.encoder.poll(&mut self.outputs);
            self.mux_outputs()?;
            result.map_err(|e| diagnostic("pause H.264", e))?;
            if self.encoder.in_flight() > 0 {
                if std::time::Instant::now() >= deadline {
                    return Err(diagnostic("pause H.264", "Pictures are still in flight"));
                }
                thread::sleep(Duration::from_millis(1));
            }
        }
        self.flush_reorder()?;
        self.output.checkpoint(end)?;
        self.paused_end = Some(end);
        self.log_pause_counters("checkpoint");
        eprintln!("record: pause source frames {}", self.source.stats().frames);
        self.report_audio_warning(notify);
        self.report(end as u64, notify);
        if self.audio.is_some() {
            notify(WorkerEvent::SoundLevel(0));
        }
        Ok(())
    }

    fn resume(&mut self, notify: &mut dyn FnMut(WorkerEvent)) -> Result<(), Reason> {
        let Some(end) = self.paused_end else {
            return Ok(());
        };
        let segment = self
            .segment
            .expect("started before pause")
            .resume(end, audio::qpc(self.clock));
        eprintln!(
            "record: resume source frames {}",
            self.source.stats().frames
        );
        if let Err(error) = self.source.refresh() {
            if capture_closed(&error, self.display.is_some()) {
                return Err(Reason::TargetClosed);
            }
            if matches!(error, SourceError::DeviceLost) {
                return Err(diagnostic("resume capture", error));
            }
            // A replacement pool is installed only after it starts. The old session
            // can still deliver fresh frames after a transient replacement error.
            notify(WorkerEvent::Warning(Some(diagnostic(
                "refresh capture",
                error,
            ))));
            self.sound_lost.overwritten();
        }
        if let Some(audio) = &self.audio {
            audio.level.take();
            if let Err(reason) = audio.resume(segment.wall) {
                self.lose_sound(reason);
            }
        }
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
        let elapsed = self
            .paused_end
            .unwrap_or_else(|| segment.at(audio::qpc(self.clock)));
        if self.paused_end.is_none()
            && let Some(trailing) = self.pacer.finish_trailing()
        {
            self.submit(trailing, None, FINAL_INPUT_WAIT)?;
        }
        let video_end = self.paused_end.unwrap_or_else(|| self.video_end(elapsed));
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
            match audio.drain(|packet| self.output.push_audio(packet)) {
                Ok((block, warning)) => {
                    end = audio::block_time(block);
                    if let Some(reason) = warning {
                        self.sound_lost.lose(reason);
                    }
                }
                Err(reason) => self.lose_sound(reason),
            }
        }
        self.report_audio_warning(notify);
        self.flush_reorder()?;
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
    fn check_display(&mut self, notify: &mut dyn FnMut(WorkerEvent)) -> bool {
        match self.display.as_ref().and_then(DisplayWatch::change) {
            Some(Change::White(white)) => self.white = white,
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
        if let Some(audio) = &self.audio
            && audio.capture_ended()
            && !self.paused_sound_warning
        {
            self.paused_sound_warning = true;
            self.sound_lost.lose(diagnostic(
                "capture loopback",
                "Loopback ended while paused",
            ));
        }
        self.report_audio_warning(notify);
        match self.source.check_target() {
            Ok(()) => Ok(true),
            Err(error) if capture_closed(&error, self.display.is_some()) => {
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
        if self.latest.is_none() {
            return Ok(false);
        }
        if !self.output.admit_frame() {
            self.drops.disk += 1;
            self.drop_picture(emit.key);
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
        let time = resume_time.unwrap_or_else(|| to_100ns(emit.pts, VIDEO_TIMESCALE));
        // The lease stays live through submit. R8 copies into its own MFT sample pool.
        let result = self.encoder.submit(
            self.latest.as_ref().unwrap().texture(),
            time,
            emit.key,
            &mut self.outputs,
        );
        self.mux_outputs()?;
        let outcome = result.map_err(|e| diagnostic("submit video", e))?;
        match outcome {
            Submit::Accepted => {
                self.accepted += 1;
                self.last_input_pts = Some(emit.pts);
                self.recovered_credits += u64::from(missing_credit);
                return Ok(true);
            }
            Submit::NoCredit => self.drops.encoder_credit += 1,
            Submit::NoSurface => self.drops.encoder_surface += 1,
            Submit::KeyWait => self.drops.encoder_key_wait += 1,
        }
        self.drop_picture(emit.key);
        Ok(false)
    }

    fn drop_picture(&mut self, key: bool) {
        self.pacer.note_queue_drops(1);
        if key {
            self.pacer.force_key();
        }
    }

    fn mux_outputs(&mut self) -> Result<(), Reason> {
        let missed = self.encoder.missed_keys();
        if missed > self.missed_keys {
            self.missed_keys = missed;
            self.pacer.force_key();
        }
        if self.segment.is_some() {
            self.poll_audio()?;
        }
        if self.audio.is_none() {
            self.flush_reorder()?;
        }
        let now = self
            .paused_end
            .or_else(|| {
                self.segment
                    .map(|segment| segment.at(audio::qpc(self.clock)))
            })
            .unwrap_or(0);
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
                self.output.push(&frame)?;
            } else {
                self.reorder.push(frame);
            }
            while let Some(ready) = self.reorder.pop(now, self.audio.is_none()) {
                self.output.push(&ready)?;
            }
        }
        // Expire the bound even while video has produced no new output.
        while let Some(ready) = self.reorder.pop(now, self.audio.is_none()) {
            self.output.push(&ready)?;
        }
        Ok(())
    }

    fn poll_audio(&mut self) -> Result<(), Reason> {
        let Some(audio) = &self.audio else {
            return Ok(());
        };
        // Fixed work per step even when the audio worker is catching up.
        for _ in 0..32 {
            let reason = match audio.packets.try_recv() {
                Ok(Message::Packet(packet)) => {
                    self.reorder.audio_packet(&packet);
                    self.output.push_audio(packet)?;
                    continue;
                }
                Ok(Message::Failed(reason)) => reason,
                Err(mpsc::TryRecvError::Empty) => return Ok(()),
                Ok(Message::Done(..) | Message::Paused(_)) => {
                    diagnostic("audio worker", "Unexpected audio boundary")
                }
                Err(error) => diagnostic("audio worker", error),
            };
            self.lose_sound(reason);
            break;
        }
        Ok(())
    }

    fn flush_reorder(&mut self) -> Result<(), Reason> {
        while let Some(frame) = self.reorder.pop(0, true) {
            self.output.push(&frame)?;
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
            notify(WorkerEvent::Warning(Some(reason)));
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
            notify(WorkerEvent::SoundLevel(
                (audio.level.take().clamp(0.0, 1.0) * 100.0).round() as u8,
            ));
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

fn capture_closed(error: &SourceError, watches_display: bool) -> bool {
    matches!(error, SourceError::ItemClosed)
        || (watches_display && matches!(error, SourceError::GeometryChanged))
}

fn capture_time(clock: Clock, segment: Segment, qpc: i64, first: bool) -> Option<u64> {
    let qpc = u64::try_from(qpc).unwrap_or(0);
    let wall = clock.hundred_ns(0, qpc) as i64;
    (first || wall >= segment.wall).then(|| segment.at(wall) as u64)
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
