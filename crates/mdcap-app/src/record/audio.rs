//! System sound on the recorder's active QPC timeline.

use super::*;
use mdcap_audio::{
    AAC_BLOCK, AacEncoder, AacPacket, BreakReason, CHANNELS, Entry, Level, Loopback, RATE, Source,
};
use mdcap_capture::Clock;
use mdcap_dsp::{ClockInput, DriftController, Feed, PacketStamp, Resampler};
use mdcap_media::encoder::EncodedFrame;
use std::collections::VecDeque;
use std::time::Instant;

const POLL: Duration = Duration::from_millis(5);
const IDLE: i64 = 2_000_000;
const UNUSABLE_STAMPS_TIMEOUT: i64 = 10_000_000;
/// Added to the longest measured delay from a packet's stamped end to its processing.
const DELIVERY_MARGIN: i64 = 200_000;
/// Pictures wait for sound at most this long (100 ns), or until this many bytes are held.
/// The bound is in time only, so a 240 or 360 Hz display holds as long as a 60 Hz one.
const REORDER_HNS: i64 = 4_000_000;
const REORDER_BYTES: usize = 32 * 1024 * 1024;
const PACKET_QUEUE: usize = 32;
/// Additional time for sound setup after the video pipeline is ready.
const PREPARE_TIMEOUT: Duration = Duration::from_secs(1);
const STOP_TIMEOUT: Duration = Duration::from_secs(3);

/// What the audio worker sends the media worker.
pub(super) enum Message {
    Packet(AacPacket),
    Failed(Reason),
    /// Sent once after the last packet at stop. A closed channel without it means the worker
    /// ended early (a panic, or a failure it could not report).
    Done,
}

pub(super) struct Audio {
    gate: Option<mpsc::Sender<i64>>,
    stop: mpsc::Sender<u64>,
    pub(super) packets: mpsc::Receiver<Message>,
    pub(super) config: Vec<u8>,
    pub(super) level: Arc<Level>,
}

type Ready = Result<(Vec<u8>, Arc<Level>), Reason>;

pub(super) struct AudioSetup {
    gate: mpsc::Sender<i64>,
    stop: mpsc::Sender<u64>,
    packets: mpsc::Receiver<Message>,
    ready: mpsc::Receiver<Ready>,
}

impl AudioSetup {
    pub(super) fn begin(
        clock: Clock,
        #[cfg(test)] fail_final_capture: bool,
    ) -> Result<Self, Reason> {
        let started = Instant::now();
        let (ready, setup) = mpsc::sync_channel(1);
        let (gate, start) = mpsc::channel();
        let (stop, stopped) = mpsc::channel();
        let (send, packets) = mpsc::sync_channel(PACKET_QUEUE);
        thread::Builder::new()
            .name("mdcap-record-audio".into())
            .spawn(move || {
                let result = (|| {
                    let encoder = AacEncoder::new().map_err(|e| diagnostic("prepare AAC", e))?;
                    let capture = Loopback::start(Source::System)
                        .map_err(|e| diagnostic("start loopback", e))?
                        .expect("system loopback");
                    eprintln!(
                        "record: AAC and loopback ready in {} ms",
                        started.elapsed().as_millis()
                    );
                    if ready
                        .send(Ok((
                            encoder.audio_specific_config().to_vec(),
                            capture.level(),
                        )))
                        .is_err()
                    {
                        return Ok(());
                    }
                    // The bounded capture ring stages sound while video opens its gate.
                    let Ok(gate) = start.recv() else {
                        return Ok(());
                    };
                    let mut process = Pcm::new(
                        capture.sample_rate(),
                        gate,
                        capture.device_period(),
                        capture.delivery_latency(),
                    );
                    let mut encoder = encoder;
                    let mut encode = |pcm: &[f32]| {
                        let packets = encoder.push(pcm).map_err(|e| diagnostic("encode AAC", e))?;
                        send_packets(&send, packets)
                    };
                    let ring = capture.ring();
                    let end = loop {
                        match stopped.try_recv() {
                            Ok(end) => break end,
                            Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
                            Err(mpsc::TryRecvError::Empty) => {}
                        }
                        let batch = ring.wait(POLL);
                        let now = qpc(clock);
                        process.captured(batch.entries, now, u64::MAX, &mut encode)?;
                        if batch.closed {
                            return Err(diagnostic(
                                "capture loopback",
                                capture.failure().unwrap_or_else(|| "Loopback ended".into()),
                            ));
                        }
                        process.fill_idle(now, &mut encode)?;
                    };

                    // Late delivery can still contain samples from before Stop. Wait until
                    // the stop boundary is due plus the measured delivery allowance, limiting
                    // PCM to the chosen whole AAC block meanwhile.
                    let until =
                        process.clock.due_qpc(end).max(qpc(clock)) + process.delivery_window();
                    while !capture.is_finished() {
                        let left = until - qpc(clock);
                        if left <= 0 {
                            break;
                        }
                        let batch = ring.wait(Duration::from_nanos(left as u64 * 100));
                        process.captured(batch.entries, qpc(clock), end, &mut encode)?;
                    }
                    let (stopped, capture_error) = capture.stop_report();
                    #[cfg(test)]
                    let capture_error = capture_error.or_else(|| {
                        fail_final_capture.then(|| "injected GetNextPacketSize failure".into())
                    });
                    process.captured(ring.take(), qpc(clock), end, &mut encode)?;
                    process.fill_tail(end, &mut encode)?;
                    send_packets(
                        &send,
                        encoder.finish().map_err(|e| diagnostic("drain AAC", e))?,
                    )?;
                    eprintln!("record: {}", process.summary());
                    if let Some(error) = capture_error {
                        return Err(diagnostic("capture loopback at stop", error));
                    }
                    if let Err(error) = stopped {
                        eprintln!("record: stop loopback: {error}");
                    }
                    let _ = send.send(Message::Done);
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
            stop,
            packets,
            ready: setup,
        })
    }

    pub(super) fn complete(self) -> Result<Audio, Reason> {
        let (config, level) = self
            .ready
            .recv_timeout(PREPARE_TIMEOUT)
            .map_err(|e| diagnostic("prepare sound", e))??;
        Ok(Audio {
            gate: Some(self.gate),
            stop: self.stop,
            packets: self.packets,
            config,
            level,
        })
    }
}

impl Audio {
    pub(super) fn start(&mut self, clock: Clock, gate: u64) -> Result<(), Reason> {
        self.gate
            .take()
            .expect("one recording gate")
            .send(clock.hundred_ns(0, gate) as i64)
            .map_err(|e| diagnostic("start sound", e))
    }

    pub(super) fn begin_stop(&self, end: u64) {
        let _ = self.stop.send(end);
    }

    /// Submits the packets left at stop, up to the worker's `Done`. Bounded by
    /// [`STOP_TIMEOUT`], so video never waits longer than that for sound.
    pub(super) fn drain(self, mut submit: impl FnMut(AacPacket)) -> Result<(), Reason> {
        let deadline = Instant::now() + STOP_TIMEOUT;
        loop {
            match self
                .packets
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(Message::Packet(packet)) => submit(packet),
                Ok(Message::Failed(reason)) => return Err(reason),
                Ok(Message::Done) => return Ok(()),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(diagnostic(
                        "drain audio worker",
                        "The sound worker ended before the end of the recording",
                    ));
                }
                Err(error) => return Err(diagnostic("drain audio worker", error)),
            }
        }
    }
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

fn qpc(clock: Clock) -> i64 {
    clock.hundred_ns(0, clock.now()) as i64
}

pub(super) fn stop_boundary(end_hns: i64) -> (u64, i64) {
    use mdcap_mux::movie::{from_100ns, to_100ns};
    let block = AAC_BLOCK as u64;
    let mut end = from_100ns(end_hns, RATE).max(1).next_multiple_of(block);
    if to_100ns(end, RATE) < end_hns {
        end += block;
    }
    (end, to_100ns(end, RATE))
}

type PcmSink<'a> = dyn FnMut(&[f32]) -> Result<(), Reason> + 'a;

struct Pcm {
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
    zeros: Vec<f32>,
    output: Vec<f32>,
}

impl Pcm {
    fn new(rate: u32, gate: i64, period: Duration, upper: Duration) -> Self {
        let clock = DriftController::new(f64::from(rate), f64::from(RATE), 10_000_000, gate);
        let hns = |d: Duration| (d.as_nanos() / 100) as i64;
        Self {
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
            zeros: vec![0.0; (rate as usize / 10) * CHANNELS],
            output: Vec::new(),
        }
    }

    fn captured(
        &mut self,
        entries: Vec<Entry>,
        now: i64,
        limit: u64,
        sink: &mut PcmSink<'_>,
    ) -> Result<(), Reason> {
        for entry in entries {
            let (input, samples, bad_stamp) = match entry {
                Entry::Packet(packet) => {
                    // Packets staged before the gate waited for it, not for delivery.
                    if let Some(stamp) = packet.qpc.map(|q| q as i64).filter(|&q| q >= self.gate) {
                        let end =
                            stamp + i64::from(packet.frames) * 10_000_000 / i64::from(self.rate);
                        let delay = now - end;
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
                        packet.qpc.is_none(),
                    )
                }
                Entry::Break(reason) => (
                    ClockInput::SegmentBreak(clock_break(reason)),
                    Vec::new(),
                    false,
                ),
            };
            if self.next_output >= limit {
                break;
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
                plan.prepare_resampler(&mut self.resampler);
                self.silence(silence, limit, sink)?;
                self.feed(
                    &samples[skip as usize * CHANNELS..samples.len() - trim as usize * CHANNELS],
                    limit,
                    sink,
                )?;
                self.clock.steer(&mut self.resampler, self.next_output);
            } else if bad_stamp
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
             {:+.1} ppm against QPC, {} idle frames replaced",
            ms(lo),
            ms(hi),
            ms(self.latency()),
            self.clock.segments(),
            self.clock.fit_restarts(),
            self.clock.rate_error_ppm(),
            self.clock.idle_replaced_frames(),
        )
    }

    fn fill_idle(&mut self, now: i64, sink: &mut PcmSink<'_>) -> Result<(), Reason> {
        if now - self.last_delivery >= IDLE {
            // One chunk per poll gives newly arrived packets priority over more padding.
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
        debug_assert!(self.next_output >= end);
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

/// Why a take has no sound, and whether the user still has to learn it. The status has one
/// reason slot that any later warning overwrites, so the loss is reported again after each
/// other warning: the user always sees that the take continued without sound.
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
        self.reason = Some(reason);
        self.unreported = true;
    }

    /// Another warning took the status's reason slot.
    pub(super) fn overwritten(&mut self) {
        self.unreported = self.reason.is_some();
    }

    /// The warning to send now, at most once per loss or overwrite.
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
    audio_through: Option<i64>,
}

impl Reorder {
    pub(super) fn push(&mut self, frame: EncodedFrame) {
        self.bytes += frame.data.len();
        self.frames.push_back(frame);
    }

    pub(super) fn audio_packet(&mut self, packet: &AacPacket) {
        // A unit's successor makes its duration available to the mux.
        self.audio_through = Some(packet.time_100ns);
    }

    pub(super) fn pop(&mut self, now: i64, flush: bool) -> Option<EncodedFrame> {
        let front = self.frames.front()?;
        if flush
            || self.audio_through.is_some_and(|time| time >= front.time)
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
    use mdcap_audio::{Packet, Ring};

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

    fn fake_audio() -> (Audio, mpsc::SyncSender<Message>, mpsc::Receiver<i64>) {
        let (gate, gated) = mpsc::channel();
        let (send, packets) = mpsc::sync_channel(PACKET_QUEUE);
        let audio = Audio {
            gate: Some(gate),
            stop: mpsc::channel().0,
            packets,
            config: Vec::new(),
            level: Arc::new(Level::default()),
        };
        (audio, send, gated)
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
        let setup = || {
            let (send, ready) = mpsc::sync_channel(1);
            (
                send,
                AudioSetup {
                    gate: mpsc::channel().0,
                    stop: mpsc::channel().0,
                    packets: mpsc::channel().1,
                    ready,
                },
            )
        };
        let (send, cold) = setup();
        let worker = thread::spawn(move || {
            thread::sleep(Duration::from_millis(400));
            send.send(Ok((vec![0x11, 0x90], Arc::new(Level::default()))))
                .is_ok()
        });
        assert!(cold.complete().is_ok());
        assert!(worker.join().unwrap());

        let (send, hung) = setup();
        let started = Instant::now();
        assert!(
            matches!(hung.complete(), Err(Reason::Diagnostic { operation, .. }) if operation == "prepare sound")
        );
        assert!(started.elapsed() >= PREPARE_TIMEOUT);
        assert!(
            send.send(Ok((Vec::new(), Arc::new(Level::default()))))
                .is_err()
        );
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
        let reason = audio.start(clock, clock.now()).unwrap_err();
        let mut loss = SoundLoss::new(None);
        assert!(loss.report().is_none());
        loss.lose(reason.clone());
        assert_eq!(loss.report(), Some(reason));
        assert!(loss.report().is_none());
    }

    #[test]
    fn sound_loss_is_reported_again_after_another_warning() {
        let reason = diagnostic("prepare sound", "no endpoint");
        let mut loss = SoundLoss::new(Some(reason.clone()));
        assert_eq!(loss.report(), Some(reason.clone()));
        assert!(loss.report().is_none());
        loss.overwritten();
        assert_eq!(loss.report(), Some(reason));
        // Without a loss, another warning changes nothing.
        let mut fine = SoundLoss::default();
        fine.overwritten();
        assert!(fine.report().is_none());
    }

    #[test]
    fn drain_needs_the_done_marker_and_reports_failures() {
        // Packets, then Done: a clean stop.
        let (audio, send, _gated) = fake_audio();
        send.send(Message::Packet(aac(0))).unwrap();
        send.send(Message::Done).unwrap();
        let mut got = Vec::new();
        audio.drain(|p| got.push(p.time_100ns)).unwrap();
        assert_eq!(got, [0]);
        // The worker vanished (a panic) after some packets: they are kept, and it warns.
        let (audio, send, _gated) = fake_audio();
        send.send(Message::Packet(aac(5))).unwrap();
        drop(send);
        let mut got = Vec::new();
        let error = audio.drain(|p| got.push(p.time_100ns)).unwrap_err();
        assert_eq!(got, [5]);
        assert!(format!("{error:?}").contains("ended before"), "{error:?}");
        // A reported failure is passed on.
        let (audio, send, _gated) = fake_audio();
        let failure = diagnostic("encode AAC", "broken");
        send.send(Message::Failed(failure.clone())).unwrap();
        assert_eq!(audio.drain(|_| ()).unwrap_err(), failure);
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
        assert!(reorder.pop(10 + REORDER_HNS - 1, false).is_none());
        reorder.audio_packet(&AacPacket {
            data: vec![1],
            start_sample: 0,
            time_100ns: 15,
        });
        assert_eq!(reorder.pop(17, false), Some(frame(10)));
        assert!(reorder.pop(19 + REORDER_HNS, false).is_none());
        assert_eq!(reorder.pop(20 + REORDER_HNS, false), Some(frame(20)));
        // The bound is time, not a picture count: 360 pictures (a second at 360 Hz, all
        // after the sound so far) within the age limit wait.
        let at = |i: i64| 100 + i * 10_000;
        for i in 0..360 {
            reorder.push(frame(at(i)));
        }
        assert!(reorder.pop(at(0) + REORDER_HNS - 1, false).is_none());
        assert_eq!(reorder.pop(at(0) + REORDER_HNS, false), Some(frame(at(0))));
        // The byte cap still releases the oldest at once.
        reorder.push(EncodedFrame {
            data: vec![0; REORDER_BYTES],
            ..frame(at(360))
        });
        assert_eq!(reorder.pop(0, false), Some(frame(at(1))));
        assert_eq!(reorder.pop(0, true), Some(frame(at(2))));
    }
}
