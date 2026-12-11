//! Recorder sound on the recorder's active QPC timeline.

use super::*;
use mdcap_audio::{
    AAC_BLOCK, AacEncoder, AacPacket, BreakReason, CHANNELS, EndpointFormat, Entry,
    FINAL_CAPTURE_WAIT, FinalCaptureIssue, Level, PauseBlock, RATE, RecoveringLoopback, Ring,
};
use mdcap_capture::Clock;
use mdcap_dsp::{ClockInput, DriftController, Feed, PacketStamp, Resampler};
use mdcap_media::encoder::EncodedFrame;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

const IDLE: i64 = 2_000_000;
const APPLICATION_WINDOW_HNS: i64 = (mdcap_audio::PROCESS_WINDOW.as_nanos() / 100) as i64;
const FIRST_OPEN_WAIT: Duration = Duration::from_millis(500);
const UNUSABLE_STAMPS_TIMEOUT: i64 = 10_000_000;
/// Added to the longest measured delay from a packet's stamped end to its processing.
const DELIVERY_MARGIN: i64 = 200_000;
/// Pictures wait for sound at most this long (100 ns), or until this many bytes are held.
/// The bound is in time only, so a 240 or 360 Hz display holds as long as a 60 Hz one.
const REORDER_HNS: i64 = 4_000_000;
const REORDER_BYTES: usize = 32 * 1024 * 1024;
const PACKET_QUEUE: usize = 32;
const AUDIO_PROGRESS_LIMIT: Duration = Duration::from_secs(2);
/// Additional time for sound setup after the video pipeline is ready.
const PREPARE_TIMEOUT: Duration = Duration::from_secs(1);
pub(super) const BOUNDARY_TIMEOUT: Duration = Duration::from_secs(3);

/// What the audio worker sends the media worker.
pub(super) enum Message {
    Packet(AacPacket),
    Failed(Reason),
    Paused(u64),
    /// Sent once after the last packet at stop. A closed channel without it means the worker
    /// ended early (a panic, or a failure it could not report).
    Done(u64, Option<Reason>),
}

enum Control {
    Pause(u64),
    Resume {
        at: i64,
        #[cfg(test)]
        ack: Option<mpsc::Sender<()>>,
    },
    Stop(u64),
    Cancel,
    #[cfg(test)]
    OutputForTest(mpsc::Sender<u64>),
}

type VideoGate = (i64, bool);

pub(super) struct Audio {
    gate: Option<mpsc::Sender<VideoGate>>,
    control: mpsc::Sender<Control>,
    pub(super) packets: mpsc::Receiver<Message>,
    pub(super) config: Vec<u8>,
    level: Arc<Level>,
    ring: Ring,
    device_changed: Arc<AtomicBool>,
    available: Arc<AtomicBool>,
    opened: Arc<AtomicBool>,
    application_warning: Option<Arc<Mutex<Option<String>>>>,
    late_open_pending: AtomicBool,
}

struct PreparedAudio {
    config: Vec<u8>,
    level: Arc<Level>,
    ring: Ring,
    device_changed: Arc<AtomicBool>,
    available: Arc<AtomicBool>,
    opened: Arc<AtomicBool>,
    application_warning: Option<Arc<Mutex<Option<String>>>>,
}

pub(super) struct AudioSetup {
    gate: mpsc::Sender<VideoGate>,
    control: mpsc::Sender<Control>,
    packets: mpsc::Receiver<Message>,
    ready: mpsc::Receiver<Result<PreparedAudio, Reason>>,
}

impl AudioSetup {
    pub(super) fn begin(
        clock: Clock,
        sound: mdcap_model::recording::Sound,
        executable: Option<String>,
        #[cfg(test)] fail_final_capture: bool,
    ) -> Result<Self, Reason> {
        Self::begin_with_capture(
            clock,
            move || match sound {
                mdcap_model::recording::Sound::Application(process) => {
                    RecoveringLoopback::start_application(process, executable)
                }
                mdcap_model::recording::Sound::RegionApplication => {
                    RecoveringLoopback::unavailable_application(
                        "No identifiable application owns the recording region",
                    )
                }
                _ => RecoveringLoopback::start(),
            },
            #[cfg(test)]
            fail_final_capture,
        )
    }

    fn begin_with_capture(
        clock: Clock,
        open_capture: impl FnOnce() -> mdcap_audio::AudioResult<RecoveringLoopback> + Send + 'static,
        #[cfg(test)] fail_final_capture: bool,
    ) -> Result<Self, Reason> {
        let started = Instant::now();
        let (ready, setup) = mpsc::sync_channel(1);
        let (gate, start) = mpsc::channel::<VideoGate>();
        let (control, commands) = mpsc::channel();
        let (send, packets) = mpsc::sync_channel(PACKET_QUEUE);
        thread::Builder::new()
            .name("mdcap-record-audio".into())
            .spawn(move || {
                let result = (|| {
                    let capture = open_capture().map_err(|e| diagnostic("start loopback", e))?;
                    #[cfg(test)]
                    if fail_final_capture {
                        capture.inject_final_drain_failure();
                    }
                    let encoder = AacEncoder::new().map_err(|e| diagnostic("prepare AAC", e))?;
                    let first_open =
                        capture.await_first_open(FIRST_OPEN_WAIT.saturating_sub(started.elapsed()));
                    eprintln!(
                        "record: AAC ready, first loopback open {first_open:?} after {} ms",
                        started.elapsed().as_millis()
                    );
                    let application_warning = capture.application_warning();
                    let is_application = application_warning.is_some();
                    if ready
                        .send(Ok(PreparedAudio {
                            config: encoder.audio_specific_config().to_vec(),
                            level: capture.level(),
                            ring: capture.ring(),
                            device_changed: capture.changed(),
                            available: capture.available(),
                            opened: capture.opened(),
                            application_warning,
                        }))
                        .is_err()
                    {
                        return Ok(());
                    }
                    // The bounded capture ring stages sound while video opens its gate.
                    let Ok((gate, available_at_gate)) = start.recv() else {
                        return Ok(());
                    };
                    let mut process =
                        Pcm::new(RATE, gate, Duration::ZERO, mdcap_audio::PROCESS_WINDOW);
                    if !available_at_gate {
                        if !is_application {
                            capture.warn();
                        }
                        process.gap_start = Some(0);
                    }
                    process.application = is_application.then_some(&capture);
                    let mut encoder = encoder;
                    let ring = capture.ring();
                    let mut paused = None;
                    let mut resume_cut = None;
                    let end = 'take: loop {
                        let command = if let Some(end) = paused {
                            wait_while_paused(&commands, &send, end)?
                                .ok_or(mpsc::TryRecvError::Disconnected)
                        } else {
                            commands.try_recv()
                        };
                        let mut encode = |pcm: &[f32]| {
                            let packets =
                                encoder.push(pcm).map_err(|e| diagnostic("encode AAC", e))?;
                            send_packets(&send, packets)
                        };
                        match command {
                            Ok(Control::Resume {
                                at,
                                #[cfg(test)]
                                ack,
                            }) => {
                                if let Some(end) = paused {
                                    if !is_application && ring.is_closed() {
                                        break end;
                                    }
                                    process.resume(at);
                                    resume_cut = paused.take();
                                    #[cfg(test)]
                                    if let Some(ack) = ack {
                                        let _ = ack.send(());
                                    }
                                }
                            }
                            #[cfg(test)]
                            Ok(Control::OutputForTest(reply)) => {
                                let _ = reply.send(process.next_output);
                            }
                            Ok(Control::Pause(requested) | Control::Stop(requested)) => {
                                let pause = matches!(command, Ok(Control::Pause(_)));
                                if let Some(end) = paused {
                                    break end;
                                }
                                if let Some(cut) =
                                    resume_cut.filter(|_| !is_application && ring.is_closed())
                                {
                                    paused = Some(cut);
                                    break cut;
                                }
                                let end = process.boundary(requested);
                                if pause {
                                    process.pause(end);
                                }
                                // Pre-boundary packets can still be in the endpoint.
                                let until = process.clock.due_qpc(end).max(qpc(clock))
                                    + process.delivery_window();
                                while !ring.is_closed() {
                                    let left = until - qpc(clock);
                                    if left <= 0 {
                                        break;
                                    }
                                    let batch = ring.wait(Duration::from_nanos(left as u64 * 100));
                                    if let Some(cut) =
                                        resume_cut.filter(|_| !is_application && batch.closed)
                                    {
                                        paused = Some(cut);
                                        break 'take cut;
                                    }
                                    process.captured(
                                        batch.entries,
                                        qpc(clock),
                                        end,
                                        &mut encode,
                                    )?;
                                    if resume_cut.is_some_and(|cut| process.next_output > cut) {
                                        resume_cut = None;
                                    }
                                }
                                if let Some(cut) =
                                    resume_cut.filter(|_| !is_application && ring.is_closed())
                                {
                                    paused = Some(cut);
                                    break cut;
                                }
                                if !pause {
                                    break end;
                                }
                                process.captured(ring.take(), qpc(clock), end, &mut encode)?;
                                process.fill_tail(end, &mut encode)?;
                                let end = checked_pause_block(encoder.pause(), end)?;
                                send_paused(&send, end)?;
                                paused = Some(end);
                                resume_cut = None;
                                continue;
                            }
                            Ok(Control::Cancel) | Err(mpsc::TryRecvError::Disconnected) => {
                                return Ok(());
                            }
                            Err(mpsc::TryRecvError::Empty) => {}
                        }
                        if is_application && ring.is_closed() {
                            // A closed ring does not wait. Keep the PCM clock running without spinning.
                            thread::sleep(
                                process.idle_wait(qpc(clock)).min(Duration::from_millis(10)),
                            );
                        }
                        let batch = ring.wait(process.idle_wait(qpc(clock)));
                        let now = qpc(clock);
                        if let Some(cut) = resume_cut
                            .filter(|_| !is_application && (batch.closed || ring.is_closed()))
                        {
                            paused = Some(cut);
                            break cut;
                        }
                        process.captured(batch.entries, now, u64::MAX, &mut encode)?;
                        if is_application && batch.closed && !process.discard_application_pcm {
                            process.discard_application_pcm = true;
                            capture.application_capture_failed(
                                capture
                                    .failure()
                                    .as_deref()
                                    .unwrap_or("The capture supervisor stopped"),
                            );
                        } else if !is_application && batch.closed {
                            finish_encoder(&mut encoder, &send)?;
                            return Err(diagnostic(
                                "capture loopback",
                                capture.failure().unwrap_or_else(|| "Loopback ended".into()),
                            ));
                        }
                        process.fill_idle(now, &mut encode)?;
                        if resume_cut.is_some_and(|cut| process.next_output > cut) {
                            resume_cut = None;
                        }
                    };

                    let ended_while_paused = paused.is_some() && ring.is_closed();
                    capture.request_stop();
                    let mut encode = |pcm: &[f32]| {
                        let packets = encoder.push(pcm).map_err(|e| diagnostic("encode AAC", e))?;
                        send_packets(&send, packets)
                    };
                    let drained = drain_capture_until(&ring, FINAL_CAPTURE_WAIT, |entries| {
                        if paused.is_none() {
                            process.captured(entries, qpc(clock), end, &mut encode)?;
                        }
                        Ok(())
                    })?;
                    let padded_tail = paused.is_none() && process.last_packet_end < end;
                    if paused.is_none() {
                        process.fill_tail(end, &mut encode)?;
                    }
                    let capture_error = capture.failure();
                    let final_issue = capture.final_issue();
                    if !drained || final_issue == Some(FinalCaptureIssue::TimedOut) {
                        eprintln!(
                            "record: final loopback drain timed out; using available packets"
                        );
                    }
                    if ended_while_paused && let Some(error) = &capture_error {
                        eprintln!("record: loopback ended while paused ({error})");
                    }
                    finish_encoder(&mut encoder, &send)?;
                    process.finish_gap(end);
                    eprintln!("record: {}", process.summary());
                    let warning =
                        if is_application {
                            (!drained && padded_tail).then(|| diagnostic(
                            "Application sound",
                            format!("{} (capture did not stop in time). The remainder is silent.",
                                mdcap_model::recording::APPLICATION_SOUND_UNAVAILABLE),
                        ))
                        } else if ended_while_paused {
                            Some(paused_endpoint_loss())
                        } else {
                            final_stop_warning(capture_error, final_issue, drained, padded_tail)
                        };
                    let _ = send.send(Message::Done(end, warning));
                    Ok(())
                })();
                if let Err(reason) = result {
                    let _ = ready.try_send(Err(reason.clone()));
                    let _ = send.send(Message::Failed(reason));
                }
            })
            .map_err(|e| io_diagnostic("start audio worker", e))?;
        Ok(Self {
            gate,
            control,
            packets,
            ready: setup,
        })
    }

    pub(super) fn complete(self) -> Result<Audio, Reason> {
        let PreparedAudio {
            config,
            level,
            ring,
            device_changed,
            available,
            opened,
            application_warning,
        } = self
            .ready
            .recv_timeout(PREPARE_TIMEOUT)
            .map_err(|e| diagnostic("prepare sound", e))??;
        Ok(Audio {
            gate: Some(self.gate),
            control: self.control,
            packets: self.packets,
            config,
            level,
            ring,
            device_changed,
            available,
            opened,
            application_warning,
            late_open_pending: AtomicBool::default(),
        })
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        // Queue cancellation before waking. Dropping the sender after the wake alone races
        // with a consumer which receives Empty and goes back to sleep.
        let _ = self.control.send(Control::Cancel);
        self.ring.wake();
    }
}

impl Audio {
    pub(super) fn start(&mut self, gate: i64) -> Result<(), Reason> {
        use mdcap_model::recording::APPLICATION_SOUND_PENDING;
        let available = self.available.load(Ordering::Acquire);
        if !available && let Some(warning) = &self.application_warning {
            let mut warning = warning
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if warning.is_none() && !self.opened() {
                *warning = Some(APPLICATION_SOUND_PENDING.into());
                self.late_open_pending.store(true, Ordering::Release);
            }
        }
        self.gate
            .take()
            .expect("one recording gate")
            .send((gate, available))
            .map_err(|e| diagnostic("start sound", e))
    }

    pub(super) fn begin_stop(&self, end: u64) {
        let _ = self.control.send(Control::Stop(end));
        self.ring.wake();
    }

    pub(super) fn begin_pause(&self, end: u64) -> Result<(), Reason> {
        self.control
            .send(Control::Pause(end))
            .map_err(|e| diagnostic("pause sound", e))?;
        self.ring.wake();
        Ok(())
    }

    pub(super) fn poll_pause(
        &self,
        mut submit: impl FnMut(AacPacket) -> Result<(), Reason>,
    ) -> Result<Option<u64>, Reason> {
        for _ in 0..PACKET_QUEUE {
            match self.packets.try_recv() {
                Ok(Message::Packet(packet)) => submit(packet)?,
                Ok(Message::Paused(end)) => return Ok(Some(end)),
                Ok(Message::Failed(reason) | Message::Done(_, Some(reason))) => return Err(reason),
                Err(mpsc::TryRecvError::Empty) => return Ok(None),
                _ => {
                    return Err(diagnostic(
                        "pause sound",
                        "The sound worker ended before the boundary",
                    ));
                }
            }
        }
        Ok(None)
    }

    fn resume(&self, at: i64) -> Result<(), Reason> {
        self.control
            .send(Control::Resume {
                at,
                #[cfg(test)]
                ack: None,
            })
            .map_err(|e| diagnostic("resume sound", e))
    }

    pub(super) fn report_capture_loss(&self, loss: &mut SoundLoss) {
        if let Some(warning) = &self.application_warning {
            use mdcap_model::recording::{APPLICATION_SOUND_LATE, APPLICATION_SOUND_PENDING};
            let detail = warning
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            let late = self.opened() && self.late_open_pending.swap(false, Ordering::AcqRel);
            if let Some(detail) =
                detail.filter(|detail| !late || detail != APPLICATION_SOUND_PENDING)
            {
                if detail != APPLICATION_SOUND_PENDING {
                    self.late_open_pending.store(false, Ordering::Release);
                }
                loss.lose(diagnostic("Application sound", detail));
            } else if late {
                loss.lose(diagnostic("Application sound", APPLICATION_SOUND_LATE));
            }
        } else if self.device_changed() {
            loss.device_changed(self.opened());
        }
    }

    pub(super) fn device_changed(&self) -> bool {
        self.device_changed.load(Ordering::Acquire)
    }

    pub(super) fn opened(&self) -> bool {
        self.opened.load(Ordering::Acquire)
    }

    pub(super) fn capture_ended(&self) -> bool {
        self.application_warning.is_none() && self.ring.is_closed()
    }

    pub(super) fn wake_on_capture_event(&self, wake: impl Fn() + Clone + Send + 'static) {
        self.ring.wake_on_capture_event(wake);
    }

    #[cfg(test)]
    pub(super) fn notify_change(&self) {
        self.ring.notify_capture_change_for_test();
    }

    pub(super) fn take_level(&self) -> Option<u8> {
        let peak = self.level.take();
        self.available
            .load(Ordering::Acquire)
            .then(|| (peak.clamp(0.0, 1.0) * 100.0).round() as u8)
    }

    /// Submits the packets left at stop, up to the worker's `Done`. Bounded by
    /// [`BOUNDARY_TIMEOUT`], so video never waits longer than that for sound.
    pub(super) fn drain(
        &self,
        submit: impl FnMut(AacPacket) -> Result<(), Reason>,
    ) -> Result<(u64, Option<Reason>), Reason> {
        self.boundary("drain audio worker", submit)
    }

    fn boundary(
        &self,
        operation: &str,
        mut submit: impl FnMut(AacPacket) -> Result<(), Reason>,
    ) -> Result<(u64, Option<Reason>), Reason> {
        let deadline = Instant::now() + BOUNDARY_TIMEOUT;
        loop {
            match self
                .packets
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(Message::Packet(packet)) => submit(packet)?,
                Ok(Message::Failed(reason)) => return Err(reason),
                // Stop can arrive before the pause effect has consumed its boundary.
                Ok(Message::Paused(_)) => {}
                Ok(Message::Done(end, warning)) => return Ok((end, warning)),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(diagnostic(
                        operation,
                        "The sound worker ended before the boundary",
                    ));
                }
                Err(error) => return Err(diagnostic(operation, error)),
            }
        }
    }
}

/// Delivers a bounded batch. A worker or audio staging failure leaves video running.
pub(super) fn poll(
    audio: &mut Option<Audio>,
    loss: &mut SoundLoss,
    progress: &mut Instant,
    now: Instant,
    mut submit: impl FnMut(AacPacket) -> Result<(), Reason>,
) {
    let Some(worker) = audio else { return };
    for _ in 0..PACKET_QUEUE {
        let reason = match worker.packets.try_recv() {
            Ok(Message::Packet(packet)) => {
                *progress = now;
                match submit(packet) {
                    Ok(()) => continue,
                    Err(reason) => reason,
                }
            }
            Ok(Message::Failed(reason) | Message::Done(_, Some(reason))) => reason,
            Err(mpsc::TryRecvError::Empty)
                if now.saturating_duration_since(*progress) < AUDIO_PROGRESS_LIMIT =>
            {
                return;
            }
            Err(mpsc::TryRecvError::Empty) => diagnostic(
                "audio worker",
                "No system sound packets reached the recorder",
            ),
            Ok(Message::Done(..) | Message::Paused(_)) => {
                diagnostic("audio worker", "Unexpected audio boundary")
            }
            Err(error) => diagnostic("audio worker", error),
        };
        *audio = None;
        loss.lose(reason);
        break;
    }
}

pub(super) fn resume_after_pause(
    audio: &mut Option<Audio>,
    loss: &mut SoundLoss,
    resume_qpc: i64,
    end: u64,
    submit: impl FnMut(AacPacket) -> Result<(), Reason>,
) {
    let Some(worker) = audio else { return };
    worker.level.take();
    if worker.capture_ended() {
        let worker = audio.take().expect("paused audio worker");
        worker.begin_stop(end);
        if let Err(error) = worker.drain(submit) {
            eprintln!("record: {error:?}");
        }
        loss.lose(paused_endpoint_loss());
    } else if let Err(reason) = worker.resume(resume_qpc) {
        *audio = None;
        loss.lose(reason);
    }
}

pub(super) fn paused_endpoint_loss() -> Reason {
    diagnostic("capture loopback", "Loopback ended while paused")
}

pub(super) fn device_warning() -> Reason {
    diagnostic(
        "capture loopback",
        mdcap_model::recording::DEVICE_SOUND_WARNING,
    )
}

fn missing_sound_warning() -> Reason {
    diagnostic(
        "capture loopback",
        "No system sound endpoint opened during this recording",
    )
}

#[cfg(test)]
pub(super) fn fake_audio() -> (Audio, mpsc::SyncSender<Message>, mpsc::Receiver<VideoGate>) {
    let (gate, gated) = mpsc::channel();
    let (send, packets) = mpsc::sync_channel(PACKET_QUEUE);
    let audio = Audio {
        gate: Some(gate),
        control: mpsc::channel().0,
        packets,
        config: Vec::new(),
        level: Arc::new(Level::default()),
        ring: Ring::new(4800),
        device_changed: Arc::default(),
        available: Arc::default(),
        opened: Arc::default(),
        application_warning: None,
        late_open_pending: AtomicBool::default(),
    };
    (audio, send, gated)
}

fn final_stop_warning(
    error: Option<String>,
    issue: Option<FinalCaptureIssue>,
    drained: bool,
    padded_tail: bool,
) -> Option<Reason> {
    if issue == Some(FinalCaptureIssue::DeviceChanged) {
        return Some(device_warning());
    }
    if issue != Some(FinalCaptureIssue::TimedOut) && error.is_some() {
        return error.map(|error| diagnostic("capture loopback at stop", error));
    }
    (padded_tail && (!drained || issue == Some(FinalCaptureIssue::TimedOut)))
        .then(|| diagnostic("capture loopback at stop", "Final packet drain timed out"))
}

fn finish_encoder(
    encoder: &mut AacEncoder,
    send: &mpsc::SyncSender<Message>,
) -> Result<(), Reason> {
    send_packets(
        send,
        encoder.finish().map_err(|e| diagnostic("drain AAC", e))?,
    )
}

fn drain_capture_until(
    ring: &Ring,
    timeout: Duration,
    mut consume: impl FnMut(Vec<Entry>) -> Result<(), Reason>,
) -> Result<bool, Reason> {
    let deadline = Instant::now() + timeout;
    while !ring.is_closed() && Instant::now() < deadline {
        let batch = ring.wait(deadline.saturating_duration_since(Instant::now()));
        consume(batch.entries)?;
        if batch.closed {
            return Ok(true);
        }
    }
    let completed = ring.is_closed();
    consume(ring.take())?;
    Ok(completed)
}

fn send_paused(send: &mpsc::SyncSender<Message>, end: u64) -> Result<(), Reason> {
    send.send(Message::Paused(end))
        .map_err(|_| diagnostic("pause sound", "The recorder ended"))
}

fn wait_while_paused(
    commands: &mpsc::Receiver<Control>,
    send: &mpsc::SyncSender<Message>,
    end: u64,
) -> Result<Option<Control>, Reason> {
    while let Ok(command) = commands.recv() {
        if matches!(command, Control::Pause(_)) {
            send_paused(send, end)?;
        } else {
            return Ok(Some(command));
        }
    }
    Ok(None)
}

fn checked_pause_block(block: PauseBlock, expected: u64) -> Result<u64, Reason> {
    if block.end_sample != expected || block.discarded_samples != 0 {
        return Err(diagnostic(
            "pause AAC",
            format!(
                "Expected sample {expected}, encoder stopped at {} and discarded {} samples",
                block.end_sample, block.discarded_samples
            ),
        ));
    }
    Ok(block.end_sample)
}

fn send_packets(send: &mpsc::SyncSender<Message>, packets: Vec<AacPacket>) -> Result<(), Reason> {
    for packet in packets {
        // The priming packet before sample 0 is dropped: keeping it would need an edit list
        // with a media time, which the reader, cut, rewrite and recovery do not accept
        // (docs/recorder-plan.md, R15 review). Without it the first 21 ms fade in.
        if packet.start_sample >= 0 {
            send.send(Message::Packet(packet))
                .map_err(|_| diagnostic("queue AAC", "The recorder ended"))?;
        }
    }
    Ok(())
}

pub(super) fn qpc(clock: Clock) -> i64 {
    clock.hundred_ns(0, clock.now()) as i64
}

pub(super) fn stop_boundary(end_hns: i64) -> (u64, i64) {
    let samples = mdcap_mux::movie::from_100ns(end_hns, RATE).max(1);
    let mut end = samples.next_multiple_of(AAC_BLOCK as u64);
    if block_time(end) < end_hns {
        end += AAC_BLOCK as u64;
    }
    (end, block_time(end))
}

pub(super) fn block_time(end: u64) -> i64 {
    mdcap_mux::movie::to_100ns(end, RATE)
}

type PcmSink<'a> = dyn FnMut(&[f32]) -> Result<(), Reason> + 'a;

struct Pcm<'a> {
    application: Option<&'a RecoveringLoopback>,
    discard_application_pcm: bool,
    clock: DriftController,
    resampler: Resampler,
    rate: u32,
    gate: i64,
    /// The device period and the endpoint buffer's worst case, 100 ns.
    period: i64,
    upper: i64,
    /// Shortest and longest delay from a packet's stamped end to its processing, 100 ns.
    delay: Option<(i64, i64)>,
    last_delivery: i64,
    unusable_since: Option<i64>,
    next_output: u64,
    endpoint: Option<u64>,
    log_first_replacement_packet: bool,
    last_packet_end: u64,
    gap_start: Option<u64>,
    device_gaps: u64,
    device_gap_frames: u64,
    zeros: Vec<f32>,
    output: Vec<f32>,
}

impl Pcm<'_> {
    fn new(rate: u32, gate: i64, period: Duration, upper: Duration) -> Self {
        let clock = DriftController::new(f64::from(rate), f64::from(RATE), 10_000_000, gate);
        let hns = |d: Duration| (d.as_nanos() / 100) as i64;
        Self {
            application: None,
            discard_application_pcm: false,
            resampler: Resampler::new(CHANNELS, clock.nominal_step()),
            clock,
            rate,
            gate,
            period: hns(period),
            upper: hns(upper),
            delay: None,
            last_delivery: gate,
            unusable_since: None,
            next_output: 0,
            endpoint: None,
            log_first_replacement_packet: false,
            last_packet_end: 0,
            gap_start: None,
            device_gaps: 0,
            device_gap_frames: 0,
            zeros: vec![0.0; (rate as usize / 10) * CHANNELS],
            output: Vec::new(),
        }
    }

    fn boundary(&self, requested: u64) -> u64 {
        requested
            .max(self.next_output)
            .next_multiple_of(AAC_BLOCK as u64)
    }

    fn pause(&mut self, end: u64) {
        self.clock
            .pause_at_output(end, &mut self.resampler, self.next_output);
    }

    fn resume(&mut self, at: i64) {
        self.clock.resume(at, &mut self.resampler);
        self.gate = at;
        self.last_delivery = at;
        self.unusable_since = None;
    }

    fn change_endpoint(
        &mut self,
        generation: u64,
        format: Option<EndpointFormat>,
        limit: u64,
        sink: &mut PcmSink<'_>,
    ) -> Result<(), Reason> {
        if self.endpoint == Some(generation) {
            return Ok(()); // The ring may repeat its format after overflow.
        }
        if generation > 0 || format.is_none() {
            // Already emitted idle silence belongs to the preceding active span.
            self.gap_start
                .get_or_insert(self.last_packet_end.max(self.next_output));
        }
        let Some(format) = format else { return Ok(()) };
        self.endpoint = Some(generation);
        self.log_first_replacement_packet = generation > 0;
        // Emit the old filter's remaining real frames, then discard its device fit and
        // sample history. The first new stamp positions the new stream on the same timeline.
        let step = f64::from(format.rate) / f64::from(RATE);
        let old = std::mem::replace(&mut self.resampler, Resampler::new(CHANNELS, step));
        old.finish(&mut self.output);
        self.output.truncate(
            limit
                .saturating_sub(self.next_output)
                .saturating_mul(CHANNELS as u64) as usize,
        );
        self.emit(sink)?;
        self.clock.restart_endpoint(
            f64::from(format.rate),
            &mut self.resampler,
            self.next_output,
        );
        self.rate = format.rate;
        self.period = (format.period.as_nanos() / 100) as i64;
        self.set_delivery_window(format.delivery_latency);
        self.delay = None;
        self.zeros.resize(self.rate as usize / 10 * CHANNELS, 0.0);
        self.unusable_since = None;
        Ok(())
    }

    fn set_delivery_window(&mut self, window: Duration) {
        let window = if self.application.is_some()
            && !(Duration::from_millis(60)..=mdcap_audio::PROCESS_WINDOW).contains(&window)
        {
            mdcap_audio::PROCESS_WINDOW
        } else {
            window
        };
        self.upper = (window.as_nanos() / 100) as i64;
    }

    fn finish_gap(&mut self, end: u64) {
        if let Some(start) = self.gap_start.take() {
            self.device_gaps += 1;
            self.device_gap_frames += end.saturating_sub(start);
        }
    }

    fn output_at(&self, qpc: i64) -> u64 {
        mdcap_mux::movie::from_100ns(qpc - self.clock.due_qpc(0), RATE)
    }

    fn captured(
        &mut self,
        entries: Vec<Entry>,
        now: i64,
        limit: u64,
        sink: &mut PcmSink<'_>,
    ) -> Result<(), Reason> {
        for entry in entries {
            if self.discard_application_pcm {
                break;
            }
            let (input, samples, stamp) = match entry {
                Entry::Packet(packet) => {
                    if let Some(capture) = self.application {
                        let future = now.saturating_add(2 * APPLICATION_WINDOW_HNS);
                        if packet.qpc.is_none_or(|stamp| stamp > future as u64) {
                            if now.saturating_sub(*self.unusable_since.get_or_insert(now))
                                >= UNUSABLE_STAMPS_TIMEOUT
                            {
                                self.discard_application_pcm = true;
                                capture.application_capture_failed(
                                    "Audio packets have no usable timestamps",
                                );
                                break;
                            }
                            continue;
                        }
                        self.unusable_since = None;
                    }
                    // Packets staged before the gate waited for it, not for delivery.
                    if let Some(stamp) = packet.qpc.map(|q| q as i64).filter(|&q| q >= self.gate) {
                        let end =
                            stamp + i64::from(packet.frames) * 10_000_000 / i64::from(self.rate);
                        let delay = now - end;
                        if std::mem::take(&mut self.log_first_replacement_packet) {
                            eprintln!(
                                "record: replacement loopback first active packet QPC {stamp}, device frame {}, \
                                 {} frames, period {:.3} ms, delivered {:+.3} ms after stamped end",
                                packet.device_frame, packet.frames, self.period as f64 / 10_000.0,
                                delay as f64 / 10_000.0,
                            );
                        }
                        self.delay = Some(
                            self.delay
                                .map_or((delay, delay), |(lo, hi)| (lo.min(delay), hi.max(delay))),
                        );
                    }
                    (
                        ClockInput::Packet(PacketStamp {
                            device_frame: packet.device_frame,
                            qpc: packet.qpc.map(|q| q as i64),
                            frames: packet.frames,
                        }),
                        packet.samples,
                        Some((packet.qpc, packet.frames, packet.device_frame)),
                    )
                }
                Entry::Break(reason) => (
                    ClockInput::SegmentBreak(clock_break(reason)),
                    Vec::new(),
                    None,
                ),
                Entry::DeliveryLatency(window) => {
                    if self.application.is_some() {
                        self.set_delivery_window(window);
                    }
                    continue;
                }
                Entry::Endpoint { generation, format } => {
                    self.change_endpoint(generation, format, limit, sink)?;
                    continue;
                }
            };
            if self.next_output >= limit {
                // A paused or stopped batch can still carry a format transition.
                continue;
            }
            let plan = self
                .clock
                .push(input, self.resampler.position(), self.next_output);
            if let Feed::Frames {
                silence,
                skip,
                trim,
                ..
            } = plan
            {
                self.last_delivery = now;
                self.unusable_since = None;
                if let Some((stamp, frames, device_frame)) = stamp {
                    if let Some(stamp) = stamp {
                        let start = (stamp as i64).max(self.gate);
                        self.finish_gap(self.output_at(start).min(limit));
                    }
                    let real_frames = u64::from(frames) - trim;
                    let end = if let Some(stamp) = stamp {
                        Some(stamp as i64 + real_frames as i64 * 10_000_000 / i64::from(self.rate))
                    } else {
                        self.clock.fitted_qpc(device_frame + real_frames)
                    };
                    if let Some(end) = end {
                        self.last_packet_end =
                            self.last_packet_end.max(self.output_at(end).min(limit));
                    }
                }
                plan.prepare_resampler(&mut self.resampler);
                self.silence(silence, limit, sink)?;
                self.feed(
                    &samples[skip as usize * CHANNELS..samples.len() - trim as usize * CHANNELS],
                    limit,
                    sink,
                )?;
                self.clock.steer(&mut self.resampler, self.next_output);
            } else if matches!(stamp, Some((None, _, _)))
                && now.saturating_sub(*self.unusable_since.get_or_insert(now))
                    >= UNUSABLE_STAMPS_TIMEOUT
            {
                return Err(diagnostic(
                    "capture loopback",
                    "Audio packets have no usable timestamps",
                ));
            }
        }
        Ok(())
    }

    /// How far behind now sound may still arrive: the longest measured delay (at least a
    /// device period) plus a margin, never more than the endpoint buffer's worst case.
    fn latency(&self) -> i64 {
        let measured = self
            .delay
            .map_or(self.period, |(_, hi)| hi.max(self.period));
        (measured + DELIVERY_MARGIN).min(self.upper.max(self.period + DELIVERY_MARGIN))
    }

    fn delivery_window(&self) -> i64 {
        self.upper.max(self.latency())
    }

    /// The take's loopback timing for the log.
    fn summary(&self) -> String {
        let ms = |hns: i64| hns as f64 / 10_000.0;
        let (lo, hi) = self.delay.unwrap_or_default();
        let (holes, hole_frames) = self.clock.holes();
        format!(
            "sound delivered {:+.1} to {:+.1} ms after the stamped packet end, allowance {:.1} ms; \
             {} clock segments, {} fit restarts, {holes} holes ({hole_frames} frames), \
             {:+.1} ppm against QPC, {} idle frames replaced, {} device gaps ({} samples)",
            ms(lo),
            ms(hi),
            ms(self.latency()),
            self.clock.segments(),
            self.clock.fit_restarts(),
            self.clock.rate_error_ppm(),
            self.clock.idle_replaced_frames(),
            self.device_gaps,
            self.device_gap_frames,
        )
    }

    fn idle_wait(&self, now: i64) -> Duration {
        // A PCM delivery deadline, also used when no device exists. Endpoint discovery
        // has its own event wait and never runs on this cadence.
        let due = (self.last_delivery + IDLE).max(
            self.clock.due_qpc(self.next_output + 2 * AAC_BLOCK as u64) + self.delivery_window(),
        );
        Duration::from_nanos((due - now).max(0) as u64 * 100)
    }

    fn fill_idle(&mut self, now: i64, sink: &mut PcmSink<'_>) -> Result<(), Reason> {
        if now - self.last_delivery >= IDLE {
            // One chunk per wake gives newly arrived packets priority over more padding.
            let frames = self.clock.silence_until(
                now - self.delivery_window(),
                self.resampler.position(),
                self.next_output,
            );
            self.silence(frames, u64::MAX, sink)?;
        }
        Ok(())
    }

    fn fill_tail(&mut self, end: u64, sink: &mut PcmSink<'_>) -> Result<(), Reason> {
        let frames = self
            .clock
            .pad_for_output(end, &self.resampler, self.next_output);
        self.silence(frames, end, sink)?;
        self.feed(&[], end, sink)?;
        if self.next_output != end {
            return Err(diagnostic(
                "fill AAC boundary",
                format!("Expected {end} samples, produced {}", self.next_output),
            ));
        }
        Ok(())
    }

    fn silence(
        &mut self,
        mut frames: u64,
        limit: u64,
        sink: &mut PcmSink<'_>,
    ) -> Result<(), Reason> {
        while frames > 0 && self.next_output < limit {
            let chunk = frames.min(u64::from(self.rate / 10));
            self.resampler.process_up_to(
                &self.zeros[..chunk as usize * CHANNELS],
                limit - self.next_output,
                &mut self.output,
            );
            self.emit(sink)?;
            frames -= chunk;
        }
        Ok(())
    }

    fn feed(&mut self, samples: &[f32], limit: u64, sink: &mut PcmSink<'_>) -> Result<(), Reason> {
        self.resampler.process_up_to(
            samples,
            limit.saturating_sub(self.next_output),
            &mut self.output,
        );
        self.emit(sink)
    }

    fn emit(&mut self, sink: &mut PcmSink<'_>) -> Result<(), Reason> {
        if !self.output.is_empty() {
            self.next_output += (self.output.len() / CHANNELS) as u64;
            sink(&self.output)?;
            self.output.clear();
        }
        Ok(())
    }
}

fn clock_break(reason: BreakReason) -> mdcap_dsp::BreakReason {
    use mdcap_dsp::BreakReason as Dsp;
    match reason {
        BreakReason::DeviceReset => Dsp::DeviceReset,
        BreakReason::PositionGap { phase_consistent } => Dsp::PositionGap { phase_consistent },
        BreakReason::PhaseStep => Dsp::PhaseStep,
        BreakReason::BadStamp => Dsp::BadStamp,
        BreakReason::Overflow => Dsp::Overflow,
    }
}

/// Tracks the sound loss separately from other warnings.
#[derive(Default)]
pub(super) struct SoundLoss {
    reason: Option<Reason>,
    unreported: bool,
}

impl SoundLoss {
    pub(super) fn new(reason: Option<Reason>) -> Self {
        Self {
            unreported: reason.is_some(),
            reason,
        }
    }

    pub(super) fn lose(&mut self, reason: Reason) {
        if self.reason.as_ref() != Some(&reason) {
            self.reason = Some(reason);
            self.unreported = true;
        }
    }

    pub(super) fn device_changed(&mut self, opened: bool) {
        if self.reason.is_none()
            || (opened && self.reason.as_ref() == Some(&missing_sound_warning()))
        {
            self.lose(if opened {
                device_warning()
            } else {
                missing_sound_warning()
            });
        }
    }

    /// The warning to send now, at most once per loss.
    pub(super) fn report(&mut self) -> Option<Reason> {
        std::mem::take(&mut self.unreported)
            .then(|| self.reason.clone())
            .flatten()
    }
}

/// Delay mux submission long enough for AAC to reach a video cut. Release the oldest
/// picture at the time or memory bound even if the audio worker never makes progress.
#[derive(Default)]
pub(super) struct Reorder {
    frames: VecDeque<EncodedFrame>,
    bytes: usize,
}

impl Reorder {
    pub(super) fn push(&mut self, frame: EncodedFrame) {
        self.bytes += frame.data.len();
        self.frames.push_back(frame);
    }

    pub(super) fn pop(
        &mut self,
        now: i64,
        flush: bool,
        audio_through: Option<i64>,
    ) -> Option<EncodedFrame> {
        let front = self.frames.front()?;
        if flush
            || audio_through.is_some_and(|time| time >= front.time)
            || now.saturating_sub(front.time) >= REORDER_HNS
            || self.bytes >= REORDER_BYTES
        {
            let frame = self.frames.pop_front().unwrap();
            self.bytes -= frame.data.len();
            Some(frame)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_audio::Packet;

    const GATE: i64 = 100_000_000;
    const PERIOD: Duration = Duration::from_millis(10);
    const UPPER: Duration = Duration::from_millis(210);

    fn packet(frame: u64, offset: i64, value: f32) -> Entry {
        Entry::Packet(Packet {
            frames: 480,
            device_frame: frame,
            qpc: Some((GATE + offset) as u64),
            discontinuity: false,
            silent: value == 0.0,
            samples: vec![value; 960],
        })
    }

    fn endpoint(generation: u64, rate: u32) -> Entry {
        Entry::Endpoint {
            generation,
            format: Some(EndpointFormat {
                rate,
                period: PERIOD,
                delivery_latency: UPPER,
            }),
        }
    }

    fn mono(frame: u64, offset: i64) -> Entry {
        let format = mdcap_audio::MixFormat {
            sample_rate: 44_100,
            channels: 1,
            bits: 16,
            float: false,
            channel_mask: 0,
        };
        let samples = mdcap_audio::to_stereo_f32(&[0, 64].repeat(441), &format);
        Entry::Packet(Packet {
            frames: 441,
            device_frame: frame,
            qpc: Some((GATE + offset) as u64),
            discontinuity: false,
            silent: false,
            samples,
        })
    }

    #[test]
    fn replacement_packet_diagnostic_rearms_only_for_a_new_open_endpoint() {
        let mut pcm = Pcm::new(RATE, GATE, PERIOD, UPPER);
        let mut sink = |_: &[f32]| Ok(());
        pcm.captured(
            vec![endpoint(0, RATE), packet(0, 0, 0.25)],
            GATE,
            u64::MAX,
            &mut sink,
        )
        .unwrap();
        assert!(!pcm.log_first_replacement_packet);

        pcm.captured(
            vec![endpoint(1, RATE), packet(0, -100_000, 0.25)],
            GATE,
            u64::MAX,
            &mut sink,
        )
        .unwrap();
        assert!(pcm.log_first_replacement_packet);
        pcm.captured(
            vec![packet(480, 100_000, 0.25)],
            GATE + 300_000,
            u64::MAX,
            &mut sink,
        )
        .unwrap();
        assert!(!pcm.log_first_replacement_packet);
        pcm.captured(vec![endpoint(1, RATE)], GATE + 300_000, u64::MAX, &mut sink)
            .unwrap();
        assert!(!pcm.log_first_replacement_packet);
        pcm.captured(vec![endpoint(2, RATE)], GATE + 300_000, u64::MAX, &mut sink)
            .unwrap();
        assert!(pcm.log_first_replacement_packet);
    }

    #[test]
    fn an_unavailable_endpoint_fills_measured_silence_then_mono_44100_keeps_the_aac_track() {
        let mut pcm = Pcm::new(RATE, GATE, PERIOD, UPPER);
        let mut encoder = AacEncoder::new().unwrap();
        let config = encoder.audio_specific_config().to_vec();
        let mut packets = Vec::new();
        let mut samples = Vec::new();
        let mut sink = |values: &[f32]| {
            samples.extend_from_slice(values);
            packets.extend(encoder.push(values).unwrap());
            Ok(())
        };
        let initial = std::iter::once(endpoint(0, RATE))
            .chain((0..20).map(|i| packet(i * 480, i as i64 * 100_000, 0.25)))
            .collect();
        pcm.captured(initial, GATE + 2_100_000, u64::MAX, &mut sink)
            .unwrap();
        pcm.captured(
            vec![Entry::Endpoint {
                generation: 1,
                format: None,
            }],
            GATE + 2_230_000,
            u64::MAX,
            &mut sink,
        )
        .unwrap();
        for ms in [420, 500, 600, 700, 750] {
            pcm.fill_idle(GATE + ms * 10_000, &mut sink).unwrap();
        }
        assert!(
            pcm.next_output > 24_000,
            "AAC must advance while there is no endpoint"
        );
        let reopen = 7_400_000;
        let replacement_format = EndpointFormat {
            rate: 44_100,
            period: Duration::from_millis(20),
            delivery_latency: Duration::from_millis(300),
        };
        let replacement = std::iter::once(Entry::Endpoint {
            generation: 1,
            format: Some(replacement_format),
        })
            .chain((0..22).map(|i| mono(i * 441, reopen + i as i64 * 100_000)))
            .collect();
        pcm.captured(replacement, GATE + 9_700_000, u64::MAX, &mut sink)
            .unwrap();
        let end = pcm.boundary(46_080);
        pcm.fill_tail(end, &mut sink).unwrap();
        pcm.finish_gap(end);
        assert_eq!((pcm.device_gaps, pcm.device_gap_frames), (1, 25_920));
        assert_eq!(pcm.clock.segments(), 2);
        assert_eq!(pcm.period, 200_000);
        assert_eq!(pcm.delivery_window(), 3_000_000);
        let stereo = samples.as_chunks::<2>().0;
        assert!(stereo[9_680..35_440].iter().all(|s| *s == [0.0; 2]));
        let onset = stereo[30_000..].iter().position(|s| s[0] > 0.25).unwrap() + 30_000;
        assert!(onset.abs_diff(35_520) <= 96, "onset at sample {onset}");
        assert!(
            stereo[35_700..45_000]
                .iter()
                .all(|s| s[0] == s[1] && s[0] > 0.49)
        );
        let replacement_end = stereo.iter().rposition(|s| s[0] > 0.25).unwrap() + 1;
        assert!(
            replacement_end.abs_diff(46_080) <= 96,
            "replacement ended at {replacement_end}"
        );
        assert_eq!(encoder.audio_specific_config(), config);
        packets.extend(encoder.finish().unwrap());
        let media: Vec<_> = packets.iter().filter(|p| p.start_sample >= 0).collect();
        assert_eq!(media.len() as u64 * AAC_BLOCK as u64, end);
        assert!(
            media
                .iter()
                .enumerate()
                .all(|(n, p)| p.start_sample == (n * AAC_BLOCK) as i64)
        );
    }

    #[test]
    fn resume_drains_closed_loopback_to_the_cut_and_warns_once() {
        let end = 3 * AAC_BLOCK as u64;
        for already_warned in [false, true] {
            let (mut worker, send, _) = fake_audio();
            let (control, commands) = mpsc::channel();
            worker.control = control;
            worker.ring.close();
            let last_packets = thread::spawn(move || {
                assert!(
                    matches!(commands.recv_timeout(Duration::from_secs(1)), Ok(Control::Stop(at)) if at == end)
                );
                for start in [1024, 2048] {
                    send.send(Message::Packet(aac(block_time(start)))).unwrap();
                }
                send.send(Message::Done(end, Some(paused_endpoint_loss())))
                    .unwrap();
            });
            let mut audio = Some(worker);
            let mut loss = SoundLoss::new(already_warned.then(paused_endpoint_loss));
            let mut warnings: Vec<_> = loss.report().into_iter().collect();
            let mut received = Vec::new();
            resume_after_pause(&mut audio, &mut loss, GATE, end, |packet| {
                received.push(packet.time_100ns);
                Ok(())
            });
            last_packets.join().unwrap();
            assert!(audio.is_none());
            assert_eq!(received, [block_time(1024), block_time(2048)]);
            warnings.extend(loss.report());
            assert_eq!(warnings, [paused_endpoint_loss()]);
            assert!(loss.report().is_none());
        }
    }

    #[test]
    fn audio_setup_waits_for_first_open_and_rechecks_availability_at_the_gate() {
        let clock = Clock::new().unwrap();
        for ready_at_gate in [true, false] {
            let (release, pending) = mpsc::channel();
            let started = Instant::now();
            let mut audio = AudioSetup::begin_with_capture(
                clock,
                move || {
                    RecoveringLoopback::test_capture(move || pending.recv().unwrap_or(false), || {})
                },
                false,
            )
            .unwrap()
            .complete()
            .unwrap();
            assert!(
                started.elapsed() >= FIRST_OPEN_WAIT,
                "ready bypassed the first-open wait"
            );
            assert!(!audio.device_changed(), "setup must not publish a warning");
            if ready_at_gate {
                release.send(true).unwrap();
                let deadline = Instant::now() + BOUNDARY_TIMEOUT;
                while audio.take_level().is_none() {
                    assert!(Instant::now() < deadline, "the fixture did not open");
                    thread::yield_now();
                }
            }
            audio.start(qpc(clock)).unwrap();
            sync_output(&audio);
            assert_eq!(audio.device_changed(), !ready_at_gate);
            if !ready_at_gate {
                let mut loss = SoundLoss::default();
                loss.device_changed(audio.opened());
                assert_eq!(loss.report(), Some(missing_sound_warning()));
            }
        }
    }

    #[test]
    fn stop_waits_for_a_slow_clean_close() {
        let clock = Clock::new().unwrap();
        let mut audio = AudioSetup::begin_with_capture(
            clock,
            || {
                RecoveringLoopback::test_capture(
                    || true,
                    || thread::sleep(Duration::from_millis(40)),
                )
            },
            false,
        )
        .unwrap()
        .complete()
        .unwrap();
        audio.start(qpc(clock)).unwrap();
        audio.begin_stop(AAC_BLOCK as u64);
        assert_eq!(audio.drain(|_| Ok(())).unwrap(), (AAC_BLOCK as u64, None));
    }

    #[test]
    fn stop_warns_for_a_timeout_only_with_padding_and_uses_soft_device_wording() {
        for issue in [None, Some(FinalCaptureIssue::TimedOut)] {
            let error = issue.map(|_| "native drain timed out".to_owned());
            assert_eq!(final_stop_warning(error.clone(), issue, false, false), None);
            assert!(final_stop_warning(error, issue, false, true).is_some());
        }
        assert_eq!(
            final_stop_warning(
                Some("device invalidated".into()),
                Some(FinalCaptureIssue::DeviceChanged),
                true,
                false
            ),
            Some(device_warning())
        );
    }

    #[test]
    fn the_warning_distinguishes_no_endpoint_from_an_endpoint_change() {
        let mut loss = SoundLoss::default();
        loss.device_changed(false);
        assert_eq!(loss.report(), Some(missing_sound_warning()));
        loss.device_changed(false);
        assert_eq!(loss.report(), None);
        loss.device_changed(true);
        assert_eq!(loss.report(), Some(device_warning()));
        loss.device_changed(true);
        assert_eq!(loss.report(), None);
    }

    fn sync_output(audio: &Audio) -> u64 {
        let (reply, output) = mpsc::channel();
        audio.control.send(Control::OutputForTest(reply)).unwrap();
        audio.ring.wake();
        output.recv_timeout(BOUNDARY_TIMEOUT).unwrap()
    }

    fn resume_and_acknowledge(audio: &Audio, at: i64) {
        let (ack, resumed) = mpsc::channel();
        audio
            .control
            .send(Control::Resume { at, ack: Some(ack) })
            .unwrap();
        resumed
            .recv_timeout(BOUNDARY_TIMEOUT)
            .expect("worker committed its PCM resume");
    }

    fn pause_silent_capture(clock: Clock) -> (Audio, Vec<i64>) {
        let mut audio =
            AudioSetup::begin_with_capture(clock, RecoveringLoopback::silent_test_capture, false)
                .unwrap()
                .complete()
                .unwrap();
        audio.start(qpc(clock)).unwrap();
        let cut = 3 * AAC_BLOCK as u64;
        audio.begin_pause(cut).unwrap();
        let mut media = Vec::new();
        loop {
            match audio.packets.recv_timeout(BOUNDARY_TIMEOUT).unwrap() {
                Message::Packet(packet) => media.push(packet.start_sample),
                Message::Paused(end) => {
                    assert_eq!(end, cut);
                    break;
                }
                _ => panic!("pause did not seal the AAC block"),
            }
        }
        (audio, media)
    }

    #[test]
    fn application_open_pending_at_the_gate_becomes_late_on_readiness() {
        use mdcap_model::recording::{APPLICATION_SOUND_LATE, APPLICATION_SOUND_PENDING};
        let clock = Clock::new().unwrap();
        let (release, wait) = mpsc::channel();
        let mut audio = AudioSetup::begin_with_capture(
            clock,
            move || {
                RecoveringLoopback::test_application_open(move || wait.recv().is_ok())
                    .map(|(capture, _exit)| capture)
            },
            false,
        )
        .unwrap()
        .complete()
        .unwrap();
        audio.start(qpc(clock)).unwrap();
        let mut loss = SoundLoss::default();
        audio.report_capture_loss(&mut loss);
        assert_eq!(
            loss.report(),
            Some(diagnostic("Application sound", APPLICATION_SOUND_PENDING))
        );
        let (opened, wake) = mpsc::channel();
        audio.wake_on_capture_event(move || {
            let _ = opened.send(());
        });
        release.send(()).unwrap();
        wake.recv_timeout(BOUNDARY_TIMEOUT).unwrap();
        assert!(audio.take_level().is_some());
        audio.report_capture_loss(&mut loss);
        assert_eq!(
            loss.report(),
            Some(diagnostic("Application sound", APPLICATION_SOUND_LATE))
        );
        audio.report_capture_loss(&mut loss);
        assert_eq!(loss.report(), None);
    }

    fn receive_application_pause(audio: &Audio, cut: u64, media: &mut Vec<i64>) {
        loop {
            match audio.packets.recv_timeout(AUDIO_PROGRESS_LIMIT).unwrap() {
                Message::Paused(end) => {
                    assert_eq!(end, cut);
                    break;
                }
                Message::Packet(packet) => media.push(packet.start_sample),
                _ => panic!("AAC failed to pause"),
            }
        }
    }

    #[test]
    fn invalid_application_buffer_sizes_keep_pause_and_stop_bounded() {
        for delivery_latency in [Duration::ZERO, Duration::from_secs(24 * 60 * 60)] {
            let clock = Clock::new().unwrap();
            let (capture, _) = RecoveringLoopback::test_application_capture().unwrap();
            capture.ring().push(Entry::Endpoint {
                generation: 0,
                format: Some(EndpointFormat {
                    rate: RATE,
                    period: PERIOD,
                    delivery_latency,
                }),
            });
            let mut audio = AudioSetup::begin_with_capture(clock, move || Ok(capture), false)
                .unwrap()
                .complete()
                .unwrap();
            audio.start(qpc(clock)).unwrap();
            sync_output(&audio);
            let cut = 2 * AAC_BLOCK as u64;
            let start = Instant::now();
            audio.begin_pause(cut).unwrap();
            receive_application_pause(&audio, cut, &mut Vec::new());
            assert!(start.elapsed() >= Duration::from_millis(150));
            resume_and_acknowledge(&audio, qpc(clock));
            audio.begin_stop(cut * 2);
            assert_eq!(audio.drain(|_| Ok(())).unwrap(), (cut * 2, None));
        }
    }

    #[test]
    fn unplaceable_application_packets_keep_aac_through_pause_resume_and_stop() {
        let clock = Clock::new().unwrap();
        let (capture, _) = RecoveringLoopback::test_application_capture().unwrap();
        let mut audio = AudioSetup::begin_with_capture(clock, move || Ok(capture), false)
            .unwrap()
            .complete()
            .unwrap();
        audio.start(qpc(clock)).unwrap();
        let deadline = Instant::now() + BOUNDARY_TIMEOUT;
        let mut media = Vec::new();
        let mut loss = SoundLoss::default();
        for frame in (0..).step_by(480) {
            let Entry::Packet(mut chunk) = packet(frame, 0, 0.75) else {
                unreachable!()
            };
            chunk.qpc = None;
            audio.ring.push(Entry::Packet(chunk));
            while let Ok(message) = audio.packets.try_recv() {
                let Message::Packet(packet) = message else {
                    panic!("AAC ended on bad input");
                };
                media.push(packet.start_sample);
            }
            audio.report_capture_loss(&mut loss);
            if let Some(Reason::Diagnostic { detail, .. }) = loss.report() {
                assert!(detail.contains("no usable timestamps"), "{detail}");
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }

        let cut = (sync_output(&audio) + 2 * AAC_BLOCK as u64).next_multiple_of(AAC_BLOCK as u64);
        audio.begin_pause(cut).unwrap();
        receive_application_pause(&audio, cut, &mut media);
        resume_and_acknowledge(&audio, qpc(clock));
        let end = cut + 4 * AAC_BLOCK as u64;
        audio.begin_stop(end);
        assert_eq!(
            audio
                .drain(|packet| {
                    media.push(packet.start_sample);
                    Ok(())
                })
                .unwrap(),
            (end, None)
        );
        assert_eq!(
            media,
            (0..end as i64).step_by(AAC_BLOCK).collect::<Vec<_>>()
        );
    }

    #[test]
    fn batched_zero_positions_keep_a_fifty_ms_gap_before_a_marker() {
        let mut segment = mdcap_audio::Segmenter::process_loopback(GATE as u64, RATE);
        let mut pcm = Pcm::new(RATE, GATE, PERIOD, UPPER);
        let mut entries = vec![endpoint(0, RATE)];
        // A 50 ms hole separates two explicitly silent 10 ms packets. All
        // packets arrive in one wake without a native discontinuity flag.
        for (offset, value) in [(0, 0.0), (600_000, 0.0), (700_000, 0.75), (800_000, 0.75)] {
            let Entry::Packet(mut packet) = packet(0, offset, value) else {
                unreachable!()
            };
            if let Some(reason) = segment.classify(&mut packet, false) {
                entries.push(Entry::Break(reason));
            }
            entries.push(Entry::Packet(packet));
        }
        let mut samples = Vec::new();
        let mut sink = |chunk: &[f32]| {
            samples.extend_from_slice(chunk);
            Ok(())
        };
        pcm.captured(entries, GATE + 900_000, u64::MAX, &mut sink)
            .unwrap();
        pcm.fill_tail(4_800, &mut sink).unwrap();
        let onset = samples
            .as_chunks::<2>()
            .0
            .iter()
            .position(|frame| frame[0] > 0.38)
            .unwrap();
        assert!(
            onset.abs_diff(3_360) <= 1,
            "marker at {onset} samples, expected 3360"
        );
    }

    #[test]
    fn application_zero_positions_follow_qpc_and_fill_silence_after_exit() {
        let mut segment = mdcap_audio::Segmenter::new(GATE as u64, RATE);
        let mut pcm = Pcm::new(RATE, GATE, PERIOD, UPPER);
        // The first 10 ms packet precedes the common gate. WASAPI's virtual device
        // reports zero for the starting frame of every packet.
        let mut entries = vec![endpoint(0, RATE)];
        for i in 0..21 {
            let Entry::Packet(mut packet) =
                packet(0, (i - 1) * 100_000, if i == 0 { -0.25 } else { 0.25 })
            else {
                unreachable!()
            };
            assert_eq!(segment.classify(&mut packet, false), None);
            assert_eq!(packet.device_frame, i as u64 * 480);
            entries.push(Entry::Packet(packet));
        }
        entries.push(Entry::Endpoint {
            generation: 1,
            format: None,
        });
        let mut samples = Vec::new();
        let mut sink = |chunk: &[f32]| {
            samples.extend_from_slice(chunk);
            Ok(())
        };
        pcm.captured(entries, GATE + 2_100_000, u64::MAX, &mut sink)
            .unwrap();
        pcm.fill_tail(12_288, &mut sink).unwrap();
        assert_eq!(samples.len(), 12_288 * CHANNELS);
        assert!(samples[128..18_000].iter().all(|sample| *sample > 0.2));
        assert!(samples[19_264..].iter().all(|sample| *sample == 0.0));
    }

    #[test]
    fn application_exit_while_paused_keeps_one_aac_track_and_resumes_in_silence() {
        let clock = Clock::new().unwrap();
        let (capture, exit) = RecoveringLoopback::test_application_capture().unwrap();
        let mut audio = AudioSetup::begin_with_capture(clock, move || Ok(capture), false)
            .unwrap()
            .complete()
            .unwrap();
        audio.start(qpc(clock)).unwrap();
        let cut = 3 * AAC_BLOCK as u64;
        audio.begin_pause(cut).unwrap();
        let mut media = Vec::new();
        loop {
            match audio.packets.recv_timeout(BOUNDARY_TIMEOUT).unwrap() {
                Message::Packet(packet) => media.push(packet.start_sample),
                Message::Paused(end) => {
                    assert_eq!(end, cut);
                    break;
                }
                _ => panic!("pause did not seal the AAC block"),
            }
        }
        exit();
        assert!(!audio.capture_ended());
        assert_eq!(audio.take_level(), None);
        let mut loss = SoundLoss::default();
        audio.report_capture_loss(&mut loss);
        assert!(
            matches!(loss.report(), Some(Reason::Diagnostic { detail, .. }) if detail.contains("exited"))
        );
        audio.report_capture_loss(&mut loss);
        assert_eq!(loss.report(), None);

        let now = qpc(clock);
        resume_and_acknowledge(&audio, now);
        let end = cut + 4 * AAC_BLOCK as u64;
        audio.begin_stop(end);
        assert_eq!(
            audio
                .drain(|packet| {
                    media.push(packet.start_sample);
                    Ok(())
                })
                .unwrap(),
            (end, None)
        );
        assert_eq!(
            media,
            (0..7)
                .map(|block| block * AAC_BLOCK as i64)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn capture_closing_after_the_resume_check_finishes_aac_at_the_pause_cut() {
        let clock = Clock::new().unwrap();
        let (audio, mut media) = pause_silent_capture(clock);
        assert!(!audio.capture_ended());
        // Use a future gate so no resumed PCM can move past the cut while the test
        // waits for the audio worker to pass its own closure check.
        resume_and_acknowledge(&audio, qpc(clock) + 10_000_000);
        audio.ring.close();
        let (end, warning) = audio
            .drain(|packet| {
                media.push(packet.start_sample);
                Ok(())
            })
            .unwrap();
        assert_eq!(end, 3 * AAC_BLOCK as u64);
        assert_eq!(warning, Some(paused_endpoint_loss()));
        assert_eq!(media, [0, AAC_BLOCK as i64, 2 * AAC_BLOCK as i64]);
    }

    #[test]
    fn terminal_running_close_drains_aac_held_across_the_resume_cut() {
        let clock = Clock::new().unwrap();
        let (audio, mut media) = pause_silent_capture(clock);
        let at = qpc(clock);
        resume_and_acknowledge(&audio, at);
        let cut = 3 * AAC_BLOCK as u64;
        audio.ring.push(packet(0, at - GATE, 0.25));
        let deadline = Instant::now() + BOUNDARY_TIMEOUT;
        while sync_output(&audio) <= cut {
            assert!(Instant::now() < deadline, "no resumed PCM before close");
        }
        audio.ring.close();
        let error = audio
            .drain(|packet| {
                media.push(packet.start_sample);
                Ok(())
            })
            .unwrap_err();
        assert_eq!(error, diagnostic("capture loopback", "Loopback ended"));
        assert_eq!(
            media,
            [0, AAC_BLOCK as i64, 2 * AAC_BLOCK as i64, cut as i64]
        );
    }

    #[test]
    fn dropping_audio_wakes_a_silent_capture_wait() {
        let (audio, _, _) = fake_audio();
        let ring = audio.ring.clone();
        drop(audio);
        let now = Instant::now();
        assert!(ring.wait(Duration::from_millis(250)).entries.is_empty());
        assert!(now.elapsed() < Duration::from_millis(200));
    }

    #[test]
    fn coalesced_initial_outage_still_counts_silence_from_the_gate() {
        let mut pcm = Pcm::new(RATE, GATE, PERIOD, UPPER);
        pcm.captured(
            vec![endpoint(1, RATE), packet(0, 200_000, 0.5)],
            GATE + 400_000,
            u64::MAX,
            &mut |_| Ok(()),
        )
        .unwrap();
        assert_eq!((pcm.device_gaps, pcm.device_gap_frames), (1, 960));
    }

    #[test]
    fn final_capture_wait_distinguishes_late_packets_from_an_unclosed_ring() {
        for closed in [false, true] {
            let ring = Ring::new(4_800);
            let late = packet(0, 0, 0.25);
            ring.push(late.clone());
            if closed {
                ring.close();
            }
            let mut received = Vec::new();
            let completed = drain_capture_until(&ring, Duration::ZERO, |entries| {
                received.extend(entries);
                Ok(())
            })
            .unwrap();
            assert_eq!(completed, closed);
            assert_eq!(received, [late]);
        }
    }

    #[test]
    fn a_stampless_tail_is_not_counted_as_missing_device_pcm() {
        let mut pcm = Pcm::new(RATE, GATE, PERIOD, UPPER);
        let Entry::Packet(mut tail) = packet(480, 100_000, 0.25) else {
            unreachable!()
        };
        tail.qpc = None;
        let entries = vec![
            endpoint(0, RATE),
            packet(0, 0, 0.25),
            Entry::Packet(tail),
            Entry::Endpoint {
                generation: 1,
                format: None,
            },
            endpoint(1, RATE),
            packet(0, 250_000, 0.5),
        ];
        pcm.captured(entries, GATE + 400_000, u64::MAX, &mut |_| Ok(()))
            .unwrap();
        assert_eq!((pcm.device_gaps, pcm.device_gap_frames), (1, 240));
    }

    #[test]
    fn device_change_while_paused_excludes_paused_time_and_warns_once() {
        let mut pcm = Pcm::new(RATE, GATE, PERIOD, UPPER);
        let mut samples = Vec::new();
        let mut sink = |values: &[f32]| {
            samples.extend_from_slice(values);
            Ok(())
        };
        let initial = std::iter::once(endpoint(0, RATE))
            .chain((0..20).map(|i| packet(i * 480, i as i64 * 100_000, 0.25)))
            .collect();
        pcm.captured(initial, GATE + 2_100_000, u64::MAX, &mut sink)
            .unwrap();
        let cut = pcm.boundary(10_240);
        pcm.pause(cut);
        pcm.fill_tail(cut, &mut sink).unwrap();
        let resume = pcm.clock.due_qpc(cut) + 50_000_000;
        pcm.resume(resume);
        pcm.captured(
            vec![endpoint(1, 44_100), mono(0, 30_000_000)],
            resume,
            u64::MAX,
            &mut sink,
        )
        .unwrap();
        assert_eq!(pcm.next_output, cut);
        assert_eq!(pcm.clock.due_qpc(cut), resume);
        let offset = resume - GATE + 300_000;
        pcm.captured(
            vec![mono(44_100, offset), mono(44_541, offset + 100_000)],
            resume + 550_000,
            u64::MAX,
            &mut sink,
        )
        .unwrap();
        let onset = samples.as_chunks::<2>().0[cut as usize..]
            .iter()
            .position(|s| s[0] > 0.25)
            .unwrap();
        assert!(
            onset.abs_diff(1_440) <= 96,
            "resumed onset {onset} samples past the cut"
        );
        assert_eq!(pcm.clock.segments(), 2);
        assert_eq!((pcm.device_gaps, pcm.device_gap_frames), (1, 1_440));

        let mut loss = SoundLoss::default();
        loss.device_changed(true);
        assert_eq!(loss.report(), Some(device_warning()));
        loss.device_changed(true); // Resume, another notification, and stop see the same latch.
        assert_eq!(loss.report(), None);
    }

    #[test]
    fn the_gate_trims_staged_pcm_and_places_late_sound_after_silence() {
        for (offset, expected) in [(-150_000, 0), (200_000, 960)] {
            let staging = Ring::new(4_800);
            for i in 0..3 {
                staging.push(packet(i * 480, offset + i as i64 * 100_000, 0.5));
            }
            let mut pcm = Pcm::new(RATE, GATE, PERIOD, UPPER);
            let mut output = Vec::new();
            pcm.captured(staging.take(), GATE + 600_000, u64::MAX, &mut |chunk| {
                output.extend_from_slice(chunk);
                Ok(())
            })
            .unwrap();
            let first = output
                .as_chunks::<2>()
                .0
                .iter()
                .position(|frame| frame[0] > 0.25);
            assert_eq!(first, Some(expected));
            assert_eq!(pcm.clock.due_qpc(0), GATE);
        }
    }

    #[test]
    fn idle_fill_waits_for_packets_and_leaves_the_delivery_window_open() {
        // The endpoint buffer is reserved even before a delayed onset has been observed.
        let mut pcm = Pcm::new(RATE, GATE, Duration::from_millis(40), UPPER);
        pcm.captured(
            vec![packet(0, 0, 0.0)],
            GATE + 100_000,
            u64::MAX,
            &mut |_| Ok(()),
        )
        .unwrap();
        let prior = pcm.next_output;
        let mut chunks = Vec::new();
        let mut sink = |chunk: &[f32]| {
            assert!(chunk.iter().all(|&s| s == 0.0));
            chunks.push(chunk.len() / CHANNELS);
            Ok(())
        };
        pcm.fill_idle(GATE + IDLE, &mut sink).unwrap();
        assert_eq!(pcm.next_output, prior);
        for _ in 0..3 {
            pcm.fill_idle(GATE + 3_600_000, &mut sink).unwrap();
        }
        // The target is a floating-point input estimate; a frame of rounding is not a
        // violation of the delivery-latency rule.
        assert!(
            (pcm.clock.fed() as i64 - 7_200).abs() <= 2,
            "{}",
            pcm.clock.fed()
        );
        assert_eq!(chunks.len(), 2);
        assert!(chunks.iter().all(|&chunk| chunk <= 4_800));
    }

    #[test]
    fn unplaceable_packets_do_not_reset_the_silence_clock_and_report_loss() {
        let mut pcm = Pcm::new(RATE, GATE, PERIOD, UPPER);
        let bad = || {
            let Entry::Packet(mut packet) = packet(480, 10, 0.5) else {
                unreachable!()
            };
            packet.qpc = None;
            Entry::Packet(packet)
        };
        let mut sink = |_: &[f32]| Ok(());
        let now = GATE + IDLE + 100_000;
        pcm.captured(vec![bad()], now, u64::MAX, &mut sink).unwrap();
        assert_eq!(pcm.last_delivery, GATE);
        let failure = pcm
            .captured(
                vec![bad()],
                now + UNUSABLE_STAMPS_TIMEOUT,
                u64::MAX,
                &mut sink,
            )
            .unwrap_err();
        assert!(
            matches!(failure, Reason::Diagnostic { detail, .. } if detail.contains("timestamps"))
        );
    }

    #[test]
    fn stop_keeps_captured_tail_and_builds_one_common_block_boundary() {
        let (end, hns) = stop_boundary(2_200_000);
        assert_eq!(end, 11 * AAC_BLOCK as u64);
        assert_eq!(stop_boundary(hns), (end, hns));
        assert_eq!(stop_boundary(hns + 1).0, end + AAC_BLOCK as u64);
        let mut pcm = Pcm::new(RATE, GATE, PERIOD, UPPER);
        let mut output = Vec::new();
        let mut blocks = Vec::new();
        let mut sink = |chunk: &[f32]| {
            output.extend_from_slice(chunk);
            blocks.push(chunk.len() / CHANNELS);
            Ok(())
        };
        pcm.captured(
            vec![packet(0, 1_800_000, 0.5)],
            GATE + 2_350_000,
            end,
            &mut sink,
        )
        .unwrap();
        pcm.fill_tail(end, &mut sink).unwrap();
        assert_eq!(output.len() / CHANNELS, end as usize);
        assert!(output[8_650 * CHANNELS] > 0.45);
        assert!(output[10_000 * CHANNELS].abs() < f32::EPSILON);
        assert!(blocks.iter().all(|&block| block <= 4_800));
    }

    #[test]
    fn pause_mid_block_passes_late_pcm_and_restarts_with_fresh_samples() {
        let mut pcm = Pcm::new(RATE, GATE, PERIOD, UPPER);
        let mut samples = Vec::new();
        let mut sink = |chunk: &[f32]| {
            samples.extend_from_slice(chunk);
            Ok(())
        };
        pcm.captured(
            vec![
                packet(0, 0, 0.5),
                packet(480, 100_000, 0.5),
                packet(960, 200_000, 0.5),
            ],
            GATE + 300_000,
            u64::MAX,
            &mut sink,
        )
        .unwrap();
        assert!((1025..2048).contains(&pcm.next_output));
        // Even when the worker has passed the requested block it can seal the next one.
        let end = pcm.boundary(1024);
        assert_eq!(end, 2048);
        pcm.pause(end);
        pcm.captured(
            vec![
                packet(1440, 300_000, 0.5),
                packet(1920, 400_000, 0.5),
                packet(2400, 500_000, 1.0),
            ],
            GATE + 650_000,
            end,
            &mut sink,
        )
        .unwrap();
        pcm.fill_tail(end, &mut sink).unwrap();
        assert_eq!(pcm.next_output, end);
        let resumed = pcm.clock.due_qpc(end) + 100_000_000;
        pcm.resume(resumed);
        assert_eq!(pcm.clock.due_qpc(end), resumed);
        let offset = resumed - GATE;
        pcm.captured(
            vec![
                packet(3000, offset - 300_000, 1.0),
                packet(4440, offset, -0.5),
                packet(4920, offset + 100_000, -0.5),
            ],
            resumed + 200_000,
            u64::MAX,
            &mut sink,
        )
        .unwrap();
        assert!(samples[1600 * CHANNELS] > 0.4);
        assert!(samples[2000 * CHANNELS] < 0.4);
        assert!(
            samples[2048 * CHANNELS..]
                .iter()
                .all(|&sample| sample <= 0.01)
        );
        assert!(samples[2300 * CHANNELS] < -0.4);
        assert_eq!(pcm.clock.segments(), 2);
    }

    #[test]
    fn the_delivery_allowance_follows_the_measured_delay_within_bounds() {
        let mut pcm = Pcm::new(RATE, GATE, PERIOD, UPPER);
        let mut sink = |_: &[f32]| Ok(());
        // Nothing measured yet: one device period plus the margin.
        assert_eq!(pcm.latency(), 100_000 + DELIVERY_MARGIN);
        // Sound staged before the gate waited for the gate, not for delivery.
        pcm.captured(vec![packet(0, -900_000, 0.0)], GATE, u64::MAX, &mut sink)
            .unwrap();
        assert_eq!(pcm.latency(), 100_000 + DELIVERY_MARGIN);
        // Loopback stamps can run ahead of delivery: a negative delay keeps the floor.
        pcm.captured(
            vec![packet(480, 300_000, 0.0)],
            GATE + 100_000,
            u64::MAX,
            &mut sink,
        )
        .unwrap();
        assert_eq!(pcm.latency(), 100_000 + DELIVERY_MARGIN);
        // Processed 50 ms after the packet's stamped end.
        pcm.captured(
            vec![packet(960, 400_000, 0.0)],
            GATE + 1_000_000,
            u64::MAX,
            &mut sink,
        )
        .unwrap();
        assert_eq!(pcm.latency(), 500_000 + DELIVERY_MARGIN);
        // A one-second stall is capped at the endpoint buffer's worst case.
        pcm.captured(
            vec![packet(1440, 500_000, 0.0)],
            GATE + 10_600_000,
            u64::MAX,
            &mut sink,
        )
        .unwrap();
        assert_eq!(pcm.latency(), 2_100_000);
        assert!(
            pcm.summary().contains("allowance 210.0 ms"),
            "{}",
            pcm.summary()
        );
    }

    #[test]
    fn pause_rejects_a_short_or_partial_encoder_block() {
        let block = |end_sample, discarded_samples| PauseBlock {
            end_sample,
            end_100ns: block_time(end_sample),
            discarded_samples,
        };
        assert_eq!(checked_pause_block(block(2048, 0), 2048), Ok(2048));
        assert!(checked_pause_block(block(1024, 0), 2048).is_err());
        assert!(checked_pause_block(block(2048, 1), 2048).is_err());
    }

    #[test]
    fn duplicate_audio_pause_replies_at_the_original_boundary_and_keeps_waiting() {
        let (control, commands) = mpsc::channel();
        let (send, messages) = mpsc::sync_channel(2);
        control.send(Control::Pause(3072)).unwrap();
        control.send(Control::Pause(4096)).unwrap();
        control
            .send(Control::Resume {
                at: GATE,
                ack: None,
            })
            .unwrap();
        assert!(matches!(
            wait_while_paused(&commands, &send, 2048),
            Ok(Some(Control::Resume { at: GATE, .. }))
        ));
        assert!(matches!(messages.try_recv(), Ok(Message::Paused(2048))));
        assert!(matches!(messages.try_recv(), Ok(Message::Paused(2048))));
    }

    fn aac(time_100ns: i64) -> AacPacket {
        AacPacket {
            data: vec![1],
            start_sample: 0,
            time_100ns,
        }
    }

    #[test]
    fn hung_audio_setup_is_bounded_and_cold_setup_can_finish() {
        let prepared = || PreparedAudio {
            config: vec![0x11, 0x90],
            level: Arc::default(),
            ring: Ring::new(4800),
            device_changed: Arc::default(),
            available: Arc::default(),
            opened: Arc::default(),
            application_warning: None,
        };
        let setup = || {
            let (send, ready) = mpsc::sync_channel(1);
            (
                send,
                AudioSetup {
                    gate: mpsc::channel().0,
                    control: mpsc::channel().0,
                    packets: mpsc::channel().1,
                    ready,
                },
            )
        };
        let (send, cold) = setup();
        let worker = thread::spawn(move || {
            thread::sleep(Duration::from_millis(400));
            send.send(Ok(prepared())).is_ok()
        });
        assert!(cold.complete().is_ok());
        assert!(worker.join().unwrap());

        let (send, hung) = setup();
        let started = Instant::now();
        assert!(
            matches!(hung.complete(), Err(Reason::Diagnostic { operation, .. }) if operation == "prepare sound")
        );
        assert!(started.elapsed() >= PREPARE_TIMEOUT);
        assert!(send.send(Ok(prepared())).is_err());
    }
    #[test]
    fn stop_rounds_up_even_one_tick_past_a_whole_block() {
        let boundary = mdcap_mux::movie::to_100ns(AAC_BLOCK as u64, RATE);
        assert_eq!(stop_boundary(boundary + 1).0, AAC_BLOCK as u64 * 2);
    }

    #[test]
    fn a_gate_for_a_dead_worker_is_an_error_the_take_survives() {
        let clock = Clock::new().unwrap();
        let (mut audio, _send, gated) = fake_audio();
        drop(gated);
        let reason = audio.start(qpc(clock)).unwrap_err();
        let mut loss = SoundLoss::new(None);
        assert!(loss.report().is_none());
        loss.lose(reason.clone());
        assert_eq!(loss.report(), Some(reason));
        assert!(loss.report().is_none());
    }

    #[test]
    fn drain_needs_the_done_marker_and_reports_failures() {
        // Packets, then Done: a clean stop.
        let (audio, send, _gated) = fake_audio();
        send.send(Message::Packet(aac(0))).unwrap();
        send.send(Message::Paused(1024)).unwrap();
        let warning = diagnostic("stop loopback", "endpoint closed");
        send.send(Message::Done(1024, Some(warning.clone())))
            .unwrap();
        let mut got = Vec::new();
        assert_eq!(
            audio
                .drain(|p| {
                    got.push(p.time_100ns);
                    Ok(())
                })
                .unwrap(),
            (1024, Some(warning))
        );
        assert_eq!(got, [0]);
        // The worker vanished (a panic) after some packets: they are kept, and it warns.
        let (audio, send, _gated) = fake_audio();
        send.send(Message::Packet(aac(5))).unwrap();
        drop(send);
        let mut got = Vec::new();
        let error = audio
            .drain(|p| {
                got.push(p.time_100ns);
                Ok(())
            })
            .unwrap_err();
        assert_eq!(got, [5]);
        assert!(format!("{error:?}").contains("ended before"), "{error:?}");
        // A reported failure is passed on.
        let (audio, send, _gated) = fake_audio();
        let failure = diagnostic("encode AAC", "broken");
        send.send(Message::Failed(failure.clone())).unwrap();
        assert_eq!(audio.drain(|_| Ok(())).unwrap_err(), failure);
    }

    fn frame(time: i64) -> EncodedFrame {
        EncodedFrame {
            data: vec![1],
            time,
            key: true,
            key_requested: true,
        }
    }

    #[test]
    fn reorder_preserves_video_order_with_or_without_audio() {
        let mut reorder = Reorder::default();
        reorder.push(frame(10));
        reorder.push(frame(20));
        assert!(reorder.pop(10 + REORDER_HNS - 1, false, None).is_none());
        let audio_through = Some(15);
        assert_eq!(reorder.pop(17, false, audio_through), Some(frame(10)));
        assert!(
            reorder
                .pop(19 + REORDER_HNS, false, audio_through)
                .is_none()
        );
        assert_eq!(
            reorder.pop(20 + REORDER_HNS, false, audio_through),
            Some(frame(20))
        );
        // The bound is time, not a picture count: 360 pictures (a second at 360 Hz, all
        // after the sound so far) within the age limit wait.
        let at = |i: i64| 100 + i * 10_000;
        for i in 0..360 {
            reorder.push(frame(at(i)));
        }
        assert!(
            reorder
                .pop(at(0) + REORDER_HNS - 1, false, audio_through)
                .is_none()
        );
        assert_eq!(
            reorder.pop(at(0) + REORDER_HNS, false, audio_through),
            Some(frame(at(0)))
        );
        // The byte cap still releases the oldest at once.
        reorder.push(EncodedFrame {
            data: vec![0; REORDER_BYTES],
            ..frame(at(360))
        });
        assert_eq!(reorder.pop(0, false, audio_through), Some(frame(at(1))));
        assert_eq!(reorder.pop(0, true, audio_through), Some(frame(at(2))));
    }
}
