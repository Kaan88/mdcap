//! Capture, pacing, encoding and durable fragment submission on the media worker.

use super::*;
use mdcap_capture::Clock;
use mdcap_library::{RecEvent, RecFileWorker};
use mdcap_media::{
    BorderOutcome, CaptureSource, Pixel, SourceError, SourceOptions, WgcSource,
    convert::{Converter, Nv12Frame, SdrWhite},
    encoder::{EncodedFrame, Encoder, EncoderOptions, Submit},
};
use mdcap_model::{
    pacing::{Ceiling, Decision, Emit, HNS_PER_SEC, Pacer},
    recording::{DurableProgress, FrameRate},
};
use mdcap_mux::{
    entry::{Colour, ColourBoxes},
    fragment::{Codec, Cutting, FragmentWriter, VIDEO_TIMESCALE, VideoFormat, VideoSample},
    movie::to_100ns,
    sink::FragmentBatch,
};

const CAPTURE_WAIT: Duration = Duration::from_millis(5);
const INPUT_CREDIT_WAIT: Duration = Duration::from_millis(5);
const FINAL_INPUT_WAIT: Duration = Duration::from_millis(100);
const ENCODER_DRAIN: Duration = Duration::from_secs(2);
const REPORT_EVERY: u64 = HNS_PER_SEC / 4;
const DISPLAY_CHECK_EVERY: u64 = HNS_PER_SEC;
const FILE_DRAIN_WAIT: Duration = Duration::from_secs(5);

pub(super) struct Pipeline {
    // Release converter and encoder before leaving the source thread's COM apartment.
    latest: Option<Nv12Frame>,
    converter: Converter,
    encoder: Encoder,
    source: WgcSource,
    white: SdrWhite,
    display: Rect,
    display_id: u64,
    display_checked_at: u64,
    pacer: Pacer,
    mux: FragmentWriter,
    file: Option<RecFileWorker>,
    events: mpsc::Receiver<RecEvent>,
    durable: DurableProgress,
    clock: Clock,
    gate: Option<u64>,
    outputs: Vec<EncodedFrame>,
    reported_at: u64,
    accepted: u64,
    last_input_pts: Option<u64>,
    missed_keys: u64,
    drops: RecordingDrops,
    recovered_credits: u64,
    border_reported: bool,
    #[cfg(test)]
    encoder_fault: bool,
}

impl Pipeline {
    pub(super) fn prepare(
        target: &PreparedTarget,
        options: Options,
        recording: &StartedRecording,
        hooks: &fail::Hooks,
    ) -> Result<Self, Reason> {
        let (refresh, white) = mdcap_capture::recording_display_mode(target.display)
            .map_err(|e| diagnostic("display mode", e))?;
        let white = SdrWhite::from_scrgb(white as f32).map_err(|e| diagnostic("SDR white", e))?;
        let (ceiling, fps) = match options.frame_rate {
            FrameRate::Fps30 => (Ceiling::Fps(30), 30),
            FrameRate::Fps60 => (Ceiling::Fps(60), 60),
            FrameRate::Fps120 => (Ceiling::Fps(120), 120),
            FrameRate::Display if refresh > 1 => (Ceiling::Display, refresh),
            FrameRate::Display => return Err(diagnostic("display mode", "Unknown refresh rate")),
        };
        let source = WgcSource::prepare(SourceOptions {
            target: target.source,
            pointer: options.cursor,
            pixel: Pixel::Fp16,
            hide_border: true,
        })
        .map_err(|e| diagnostic("prepare capture", e))?;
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
        let mux = FragmentWriter::new_at(
            VideoFormat {
                codec: Codec::H264,
                colour: ColourBoxes {
                    colour: Some(Colour::bt709()),
                    ..Default::default()
                },
            },
            None,
            Cutting::Caller,
            0,
        )
        .and_then(|mux| mux.with_nominal_frame_duration((HNS_PER_SEC / u64::from(fps)) as i64))
        .map_err(|e| diagnostic("prepare MP4", e))?
        .with_visible_size(visible.0, visible.1);
        let clock = Clock::new().map_err(|e| diagnostic("QPC", e))?;
        let (file, events) = hooks
            .start_file(recording)
            .map_err(|e| io_diagnostic("prepare file", e))?;
        Ok(Self {
            converter,
            encoder,
            source,
            white,
            display: target.display,
            display_id: target.display_id,
            display_checked_at: 0,
            pacer: Pacer::new(ceiling).expect("positive FPS"),
            mux,
            file: Some(file),
            events,
            durable: DurableProgress::default(),
            clock,
            gate: None,
            latest: None,
            outputs: Vec::new(),
            reported_at: 0,
            accepted: 0,
            last_input_pts: None,
            missed_keys: 0,
            drops: RecordingDrops::default(),
            recovered_credits: 0,
            border_reported: false,
            #[cfg(test)]
            encoder_fault: hooks.encoder_fault(),
        })
    }

    pub(super) fn start(&mut self) -> Result<(), Reason> {
        // The common QPC origin, ready for another track to share.
        self.gate = Some(self.clock.now());
        self.source
            .start()
            .map_err(|e| diagnostic("start capture", e))
    }

    /// False once work needs a Stop effect. Faults instead go through Quiesce.
    pub(super) fn step(&mut self, notify: &mut impl FnMut(WorkerEvent)) -> Result<bool, Reason> {
        let Some(gate) = self.gate else {
            return Ok(false);
        };
        if self.file_events(notify)? {
            return Ok(false);
        }
        #[cfg(test)]
        if self.encoder_fault && self.durable.fragments > 0 {
            return Err(diagnostic("poll encoder", "injected encoder fault"));
        }
        let result = self.encoder.poll(&mut self.outputs);
        self.mux_outputs()?;
        result.map_err(|e| diagnostic("poll encoder", e))?;
        let now = self.clock.hundred_ns(gate, self.clock.now());
        if !self.refresh_display(now) {
            notify(WorkerEvent::TargetClosed);
            return Ok(false);
        }
        if let Some(retry) = self.pacer.retry_key(now) {
            self.submit(retry, INPUT_CREDIT_WAIT)?;
        }
        let frame = match self.source.next_frame(CAPTURE_WAIT) {
            Ok(frame) => frame,
            Err(SourceError::ItemClosed | SourceError::GeometryChanged) => {
                notify(WorkerEvent::TargetClosed);
                return Ok(false);
            }
            // DeviceLost and other faults leave the encoder potentially unusable.
            Err(error) => return Err(diagnostic("capture", error)),
        };
        let first = self.latest.is_none();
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
            let decision = self.pacer.offer(time);
            // Tick may encode the last ceiling-skipped picture if the screen holds.
            if self
                .latest
                .as_ref()
                .is_none_or(|latest| frame.qpc > latest.qpc)
            {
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
            self.pacer
                .tick(self.clock.hundred_ns(gate, self.clock.now()))
        };
        if !self.border_reported
            && let Some(warning) = border_warning(self.source.border())
        {
            self.border_reported = true;
            notify(WorkerEvent::Warning(Some(warning)));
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

    fn refresh_display(&mut self, now: u64) -> bool {
        if now.saturating_sub(self.display_checked_at) < DISPLAY_CHECK_EVERY {
            return true;
        }
        self.display_checked_at = now;
        if let Ok(displays) = mdcap_capture::displays()
            && !displays
                .iter()
                .any(|display| display.id == self.display_id && display.rect == self.display)
        {
            return false;
        }
        // HDR/SDR and the SDR white reference can change with the same display geometry.
        if let Ok((_, white)) = mdcap_capture::recording_display_mode(self.display)
            && let Ok(white) = SdrWhite::from_scrgb(white as f32)
        {
            self.white = white;
        }
        true
    }

    fn submit(&mut self, emit: Emit, wait: Duration) -> Result<(), Reason> {
        if self.latest.is_none() {
            return Ok(());
        }
        if !self
            .file
            .as_ref()
            .expect("file open during admission")
            .admit_frame()
        {
            self.drops.disk += 1;
            self.drop_picture(emit.key);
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
        let time = to_100ns(emit.pts, VIDEO_TIMESCALE);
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
                return Ok(());
            }
            Submit::NoCredit => self.drops.encoder_credit += 1,
            Submit::NoSurface => self.drops.encoder_surface += 1,
            Submit::KeyWait => self.drops.encoder_key_wait += 1,
        }
        self.drop_picture(emit.key);
        Ok(())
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
        for frame in self.outputs.drain(..) {
            let bytes = self
                .mux
                .push_video(VideoSample {
                    data: &frame.data,
                    time: frame.time,
                    decode_time: None,
                    key: frame.key,
                    cut_here: frame.key_requested,
                })
                .map_err(|e| diagnostic("mux video", e))?;
            queue(
                &mut self.mux,
                self.file.as_mut().expect("file open for video"),
                bytes,
            )?;
        }
        Ok(())
    }

    fn file_events(&mut self, notify: &mut impl FnMut(WorkerEvent)) -> Result<bool, Reason> {
        let mut error = None;
        let mut stop = false;
        for event in self.events.try_iter() {
            match event {
                RecEvent::Flushed(ack) => {
                    self.durable.bytes += ack.bytes as u64;
                    if ack.end_time > 0 {
                        self.durable.fragments += 1;
                        self.durable.end_100ns = self.durable.end_100ns.max(ack.end_time as u64);
                        self.pacer.record_flush(self.durable.end_100ns);
                    }
                    notify(WorkerEvent::Flushed(self.durable));
                }
                RecEvent::WriteFailed {
                    error: detail,
                    code,
                    ..
                } => {
                    error = Some(Reason::Diagnostic {
                        operation: "write recording".into(),
                        detail,
                        code,
                    });
                }
                RecEvent::LowDisk { free } => {
                    notify(WorkerEvent::DiskLow { free_bytes: free });
                    stop = true;
                }
                RecEvent::Stalled { age } => {
                    error.get_or_insert_with(|| {
                        diagnostic(
                            "write recording",
                            format!("Recording disk stalled for {age:?}"),
                        )
                    });
                }
            }
        }
        error.map_or(Ok(stop), Err)
    }

    fn report(&mut self, elapsed: u64, notify: &mut impl FnMut(WorkerEvent)) {
        self.reported_at = elapsed;
        notify(WorkerEvent::Progress {
            elapsed_100ns: elapsed,
            dropped_frames: self.drops().total(),
        });
    }

    pub(super) fn drops(&self) -> RecordingDrops {
        RecordingDrops {
            mux: self.mux.skipped(),
            ..self.drops
        }
    }

    pub(super) fn stop(&mut self, notify: &mut impl FnMut(WorkerEvent)) -> Result<(), Reason> {
        let Some(gate) = self.gate.take() else {
            return Ok(());
        };
        let elapsed = self.clock.hundred_ns(gate, self.clock.now());
        if let Some(trailing) = self.pacer.finish_trailing() {
            self.submit(trailing, FINAL_INPUT_WAIT)?;
        }
        let result = self.encoder.finish(ENCODER_DRAIN, &mut self.outputs);
        self.mux_outputs()?;
        result.map_err(|e| diagnostic("drain encoder", e))?;
        let end = self.last_input_pts.map_or(elapsed as i64, |pts| {
            (elapsed as i64).max(to_100ns(pts + 1, VIDEO_TIMESCALE))
        });
        self.finish_mux(Some(end))?;
        self.report(elapsed, notify);
        eprintln!(
            "record: {} source frames, {} submitted, {} checkpoint key misses, pacing {:?}, drops {:?}, {} WGC coalesces, {} recovered credits over {:.3} s",
            self.source.stats().frames,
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

    pub(super) fn quiesce(&mut self) -> Result<(), Reason> {
        let active = self.gate.take().is_some();
        let status = self.file.as_ref().expect("file open at quiesce").status();
        if status.failed.is_some() || status.stalled {
            return Ok(());
        }
        if active {
            // A failed encoder can refuse drain. The mux can still close its buffered
            // fragment using pictures delivered before the fault.
            #[cfg(test)]
            let encoder_available = !self.encoder_fault;
            #[cfg(not(test))]
            let encoder_available = true;
            if encoder_available {
                let _ = self.encoder.finish(ENCODER_DRAIN, &mut self.outputs);
            }
        }
        let outputs = self.mux_outputs();
        let tail = self.finish_mux(None);
        outputs.and(tail)
    }

    fn finish_mux(&mut self, end: Option<i64>) -> Result<(), Reason> {
        let tail = self.mux.finish(end);
        queue(
            &mut self.mux,
            self.file.as_mut().expect("file open for mux tail"),
            tail,
        )
    }

    pub(super) fn close(&mut self, notify: &mut impl FnMut(WorkerEvent)) -> CloseReport {
        let report = self
            .file
            .take()
            .expect("file open when closing pipeline")
            .close(FILE_DRAIN_WAIT);
        let _ = self.file_events(notify);
        report
    }
}

fn capture_time(clock: Clock, gate: u64, qpc: i64, first: bool) -> Option<u64> {
    let qpc = u64::try_from(qpc).unwrap_or(0);
    (first || qpc >= gate).then(|| clock.hundred_ns(gate, qpc))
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

fn queue(mux: &mut FragmentWriter, file: &mut RecFileWorker, bytes: Vec<u8>) -> Result<(), Reason> {
    let end = mux
        .movie()
        .video()
        .map_or(0, |track| to_100ns(track.end(), VIDEO_TIMESCALE));
    file.submit(FragmentBatch::take(mux, bytes), end)
        .map_err(|e| io_diagnostic("queue fragment", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_capture_is_clamped_to_the_gate() {
        let clock = Clock::new().unwrap();
        assert_eq!(capture_time(clock, 101, 100, true), Some(0));
        assert_eq!(capture_time(clock, 101, 100, false), None);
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
