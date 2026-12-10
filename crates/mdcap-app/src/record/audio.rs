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
const REORDER_HNS: i64 = 4_000_000;
const REORDER_BYTES: usize = 32 * 1024 * 1024;
const REORDER_FRAMES: usize = 64;
const PACKET_QUEUE: usize = 32;
/// How long preparing the encoder and loopback may take before the take continues without
/// sound (the worker is left to finish or die on its own; its senders drop with `Audio`).
const PREPARE_TIMEOUT: Duration = Duration::from_secs(10);
const STOP_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) struct Audio {
    gate: Option<mpsc::Sender<i64>>,
    stop: mpsc::Sender<u64>,
    pub(super) packets: mpsc::Receiver<Result<AacPacket, Reason>>,
    pub(super) config: Vec<u8>,
    pub(super) level: Arc<Level>,
}

impl Audio {
    pub(super) fn prepare(clock: Clock) -> Result<Self, Reason> {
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
                    let mut process =
                        Pcm::new(capture.sample_rate(), gate, capture.delivery_latency());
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

                    // Late delivery can still contain samples from before Stop. While
                    // waiting for those packets, limit PCM to the chosen whole AAC block.
                    let deadline = Instant::now() + capture.delivery_latency();
                    while !capture.is_finished() && Instant::now() < deadline {
                        let batch = ring.wait(deadline.saturating_duration_since(Instant::now()));
                        process.captured(batch.entries, qpc(clock), end, &mut encode)?;
                    }
                    let stopped = capture.stop();
                    process.captured(ring.take(), qpc(clock), end, &mut encode)?;
                    process.fill_tail(end, &mut encode)?;
                    send_packets(
                        &send,
                        encoder.finish().map_err(|e| diagnostic("drain AAC", e))?,
                    )?;
                    stopped.map_err(|e| diagnostic("stop loopback", e))?;
                    Ok(())
                })();
                if let Err(reason) = result {
                    let _ = ready.try_send(Err(reason.clone()));
                    let _ = send.send(Err(reason));
                }
            })
            .map_err(|e| io_diagnostic("start audio worker", e))?;
        let (config, level) = setup
            .recv_timeout(PREPARE_TIMEOUT)
            .map_err(|e| diagnostic("prepare sound", e))??;
        Ok(Self {
            gate: Some(gate),
            stop,
            packets,
            config,
            level,
        })
    }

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

    pub(super) fn drain(self, mut submit: impl FnMut(AacPacket)) -> Result<(), Reason> {
        let deadline = Instant::now() + STOP_TIMEOUT;
        loop {
            match self
                .packets
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(packet) => submit(packet?),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                Err(error) => return Err(diagnostic("drain audio worker", error)),
            }
        }
    }
}

fn send_packets(
    send: &mpsc::SyncSender<Result<AacPacket, Reason>>,
    packets: Vec<AacPacket>,
) -> Result<(), Reason> {
    for packet in packets {
        if packet.start_sample >= 0 {
            send.send(Ok(packet))
                .map_err(|_| diagnostic("queue AAC", "The recorder ended"))?;
        }
    }
    Ok(())
}

fn qpc(clock: Clock) -> i64 {
    clock.hundred_ns(0, clock.now()) as i64
}

pub(super) fn stop_boundary(end_hns: i64) -> (u64, i64) {
    let samples = mdcap_mux::movie::from_100ns(end_hns, RATE).max(1);
    let end = samples.next_multiple_of(AAC_BLOCK as u64);
    (end, mdcap_mux::movie::to_100ns(end, RATE))
}

type PcmSink<'a> = dyn FnMut(&[f32]) -> Result<(), Reason> + 'a;

struct Pcm {
    clock: DriftController,
    resampler: Resampler,
    rate: u32,
    latency: i64,
    last_delivery: i64,
    next_output: u64,
    zeros: Vec<f32>,
    output: Vec<f32>,
}

impl Pcm {
    fn new(rate: u32, gate: i64, latency: Duration) -> Self {
        let clock = DriftController::new(f64::from(rate), f64::from(RATE), 10_000_000, gate);
        Self {
            resampler: Resampler::new(CHANNELS, clock.nominal_step()),
            clock,
            rate,
            latency: (latency.as_nanos() / 100) as i64,
            last_delivery: gate,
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
            let (input, samples) = match entry {
                Entry::Packet(packet) => {
                    self.last_delivery = now;
                    (
                        ClockInput::Packet(PacketStamp {
                            device_frame: packet.device_frame,
                            qpc: packet.qpc.map(|q| q as i64),
                            frames: packet.frames,
                        }),
                        packet.samples,
                    )
                }
                Entry::Break(reason) => (ClockInput::SegmentBreak(clock_break(reason)), Vec::new()),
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
                plan.prepare_resampler(&mut self.resampler);
                self.silence(silence, limit, sink)?;
                self.feed(
                    &samples[skip as usize * CHANNELS..samples.len() - trim as usize * CHANNELS],
                    limit,
                    sink,
                )?;
                self.clock.steer(&mut self.resampler, self.next_output);
            }
        }
        Ok(())
    }

    fn fill_idle(&mut self, now: i64, sink: &mut PcmSink<'_>) -> Result<(), Reason> {
        if now - self.last_delivery >= IDLE {
            // One chunk per poll gives newly arrived packets priority over more padding.
            let frames = self.clock.silence_until(
                now - self.latency,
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
            || self.frames.len() >= REORDER_FRAMES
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
            let mut pcm = Pcm::new(RATE, GATE, Duration::from_millis(60));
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
        let latency = Duration::from_millis(60);
        let mut pcm = Pcm::new(RATE, GATE, latency);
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
            pcm.fill_idle(GATE + IDLE + 100_000, &mut sink).unwrap();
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
    fn stop_keeps_captured_tail_and_builds_one_common_block_boundary() {
        let (end, hns) = stop_boundary(2_200_000);
        assert_eq!(end, 11 * AAC_BLOCK as u64);
        assert_eq!(stop_boundary(hns), (end, hns));
        let mut pcm = Pcm::new(RATE, GATE, Duration::from_millis(60));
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
        for time in 0..REORDER_FRAMES as i64 {
            reorder.push(frame(time));
        }
        assert_eq!(reorder.pop(0, false), Some(frame(0)));
        assert_eq!(reorder.pop(0, true), Some(frame(1)));
    }
}
