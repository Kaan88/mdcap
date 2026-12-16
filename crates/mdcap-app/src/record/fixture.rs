//! Capture/encoder substitute for exercising the recorder without a desktop or GPU.

use super::*;
use mdcap_media::encoder::EncodedFrame;
use mdcap_mux::fragment::{Codec, Cutting, FragmentWriter, VideoFormat};

const HEADER: &[u8] = include_bytes!("../../../mdcap-mux/tests/fixtures/h264-720.header");
const IDR: &[u8] = include_bytes!("../../../mdcap-mux/tests/fixtures/h264-720-idr.annexb");
const PERIOD: Duration = Duration::from_millis(150);
const SAMPLE_100NS: i64 = (PERIOD.as_nanos() / 100) as i64;
/// How long the injected codec fallback keeps preparation busy.
pub(in crate::record) const CODEC_SETTLE: Duration = Duration::from_millis(400);
pub(in crate::record) const CODEC_FALLBACK: &str = "AV1 first picture timed out · H.264";

pub(super) fn target(request: Target) -> PreparedTarget {
    let display = Rect::new(0, 0, 1280, 720);
    PreparedTarget {
        request,
        source: PreparedSource::Display {
            id: 1,
            display,
            capture: mdcap_media::Target::Display(display),
        },
        bounds: display,
    }
}

pub(super) struct Fixture {
    output: Output,
    frames: i64,
    started: bool,
    paused: bool,
    next_frame: Instant,
    encoder_fault: bool,
    queue_at_stop: bool,
    stop_before_drain: bool,
    close_before_start: bool,
    slow_pause_seal: bool,
    seal_at: Option<Instant>,
    event_driven: bool,
    /// The bar's notice of a codec fallback during preparation.
    pub(super) video_warning: Option<&'static str>,
}

impl Fixture {
    pub(super) fn prepare(
        recording: &StartedRecording,
        hooks: &fail::Hooks,
    ) -> Result<Self, Reason> {
        let mux = FragmentWriter::new_at(
            VideoFormat {
                codec: Codec::H264,
                colour: Default::default(),
            },
            None,
            Cutting::Caller,
            0,
        )
        .and_then(|mux| mux.with_nominal_frame_duration(SAMPLE_100NS))
        .map_err(|e| diagnostic("prepare test mux", e))?;
        // As in the pipeline: the codec is settled before the file exists.
        let video_warning = hooks
            .has_fault(fail::InjectedFault::SlowCodecFallback)
            .then(|| {
                thread::sleep(CODEC_SETTLE);
                CODEC_FALLBACK
            });
        let (file, events) = hooks
            .start_file(recording)
            .map_err(|e| io_diagnostic("prepare file", e))?;
        Ok(Self {
            output: Output::new(mux, file, events),
            frames: 0,
            started: false,
            paused: false,
            next_frame: Instant::now(),
            encoder_fault: hooks.encoder_fault(),
            queue_at_stop: hooks.queue_at_stop(),
            stop_before_drain: hooks.stop_before_drain(),
            close_before_start: hooks.close_before_start(),
            slow_pause_seal: hooks.has_fault(fail::InjectedFault::SlowPauseSeal),
            seal_at: None,
            event_driven: false,
            video_warning,
        })
    }

    pub(super) fn watch_file(&mut self, wake: impl Fn() + Send + 'static) {
        self.event_driven = true;
        self.output.set_file_waker(wake);
    }

    fn picture(&mut self) -> Result<(), Reason> {
        let frame = EncodedFrame {
            data: [HEADER, IDR].concat(),
            time: self.frames * SAMPLE_100NS,
            key: true,
            key_requested: true,
        };
        self.frames += 1;
        self.output.push(&frame, frame.key_requested)
    }

    fn seal(&mut self, notify: &mut dyn FnMut(WorkerEvent)) -> Result<(), Reason> {
        let end = self.frames * SAMPLE_100NS;
        self.output.checkpoint(end)?;
        notify(WorkerEvent::Progress {
            elapsed_100ns: end as u64,
            dropped_frames: 0,
        });
        Ok(())
    }
}

impl CapturePipeline for Fixture {
    fn start(&mut self) -> Result<(), Reason> {
        self.started = true;
        self.picture()?;
        self.next_frame = Instant::now() + PERIOD;
        Ok(())
    }

    fn admitting(&self) -> bool {
        self.started && !self.paused
    }

    fn step_wait(&self) -> Option<Duration> {
        if self.event_driven && !self.admitting() && self.seal_at.is_none() {
            self.output.stall_wait()
        } else {
            Some(admission_wait(self.admitting()))
        }
    }

    fn step(&mut self, notify: &mut dyn FnMut(WorkerEvent)) -> Result<bool, Reason> {
        if !self.admitting() {
            if self.seal_at.is_some_and(|at| Instant::now() >= at) {
                self.seal_at = None;
                self.seal(notify)?;
            }
            if !self.started && self.close_before_start {
                notify(WorkerEvent::TargetClosed);
                return Ok(false);
            }
            return self.output.poll_paused(notify).map(|stop| !stop);
        }
        if self.output.poll(notify)? {
            return Ok(false);
        }
        if self.encoder_fault && self.output.durable().fragments > 0 {
            return Err(diagnostic("poll encoder", "injected encoder fault"));
        }
        if !self.paused && !self.queue_at_stop && Instant::now() >= self.next_frame {
            self.picture()?;
            self.next_frame += PERIOD;
        }
        thread::sleep(Duration::from_millis(5));
        Ok(true)
    }

    fn pause(&mut self, notify: &mut dyn FnMut(WorkerEvent)) -> Result<(), Reason> {
        if !self.started || self.paused {
            return Ok(());
        }
        self.paused = true;
        if self.slow_pause_seal {
            self.seal_at = Some(Instant::now() + Duration::from_secs(5));
            return Ok(());
        }
        self.seal(notify)
    }

    fn resume(&mut self, _: &mut dyn FnMut(WorkerEvent)) -> Result<(), Reason> {
        self.paused = false;
        self.next_frame = Instant::now();
        Ok(())
    }

    fn stop(&mut self, notify: &mut dyn FnMut(WorkerEvent)) -> Result<(), Reason> {
        if !self.started {
            return Ok(());
        }
        if self.stop_before_drain {
            // The fault strikes once everything written before Stop is durable and reported,
            // so a test can count exactly what quiesce adds: the drained picture and the tail.
            self.output.settle_writes(notify)?;
            return Err(diagnostic(
                "stop capture",
                "injected fault before encoder drain",
            ));
        }
        // In this scenario the first media write begins only after Stop.
        if self.queue_at_stop {
            for _ in 0..3 {
                self.picture()?;
            }
        }
        self.drain_encoder()?;
        self.output.finish(Some(self.frames * SAMPLE_100NS))
    }

    fn drain_encoder(&mut self) -> Result<(), Reason> {
        if self.encoder_fault {
            return Err(diagnostic("drain encoder", "injected encoder fault"));
        }
        if self.stop_before_drain {
            // One sample was still buffered in the encoder at Stop.
            self.picture()?;
        }
        Ok(())
    }

    fn output(&mut self) -> &mut Output {
        &mut self.output
    }

    fn into_output(self: Box<Self>) -> Output {
        self.output
    }

    fn drops(&self) -> RecordingDrops {
        RecordingDrops::default()
    }
}
