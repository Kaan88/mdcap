/// QPC ticks (100 ns units, possibly negative) as frames at `rate`, rounded to nearest.
pub fn qpc_frames(ticks: i128, rate: u32) -> i128 {
    let scaled = ticks * i128::from(rate);
    (scaled + scaled.signum() * 5_000_000) / 10_000_000
}

/// One buffer from the device, as stereo f32 at the mix rate.
#[derive(Debug, Clone, PartialEq)]
pub struct Packet {
    pub frames: u32,
    /// The device's frame position of the first frame. Within a segment each packet starts
    /// where the previous one ended.
    pub device_frame: u64,
    /// QPC (100 ns) of the first frame; `None` when WASAPI flagged the stamp as wrong or
    /// it was out of range.
    pub qpc: Option<u64>,
    /// WASAPI's discontinuity flag.
    pub discontinuity: bool,
    /// WASAPI's silent flag; `samples` are zeros then.
    pub silent: bool,
    /// Interleaved stereo, `frames * 2` values.
    pub samples: Vec<f32>,
}

/// Why a new segment starts. Within a segment the device count is continuous.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakReason {
    /// The position went backwards or reset.
    DeviceReset,
    /// The position is not where the previous packet ended. When `phase_consistent` the QPC
    /// stamps support a hole on the same clock, or the packet is stampless and the forward
    /// gap spans at most three packet lengths. R11/R15 can fill the hole with silence and
    /// keep the drift fit.
    PositionGap { phase_consistent: bool },
    /// After a delivery break or flag (or a very long pause) the QPC-to-device offset
    /// stepped by more than 4 ms from the segment's recent median: the clock moved or the machine slept.
    PhaseStep,
    /// The stamp was outside any possible range and was dropped.
    BadStamp,
    /// The consumer fell behind and entries were dropped here.
    Overflow,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    Packet(Packet),
    /// A new segment starts with the next packet.
    Break(BreakReason),
    /// Validated delivery window from the virtual device after its first packet.
    DeliveryLatency(std::time::Duration),
    /// A recorder endpoint changed. Packets that follow belong to this generation and rate.
    /// Absent format marks an outage, including while reopening.
    Endpoint {
        generation: u64,
        format: Option<EndpointFormat>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EndpointFormat {
    pub rate: u32,
    pub period: std::time::Duration,
    pub delivery_latency: std::time::Duration,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Counters {
    pub packets: u64,
    pub silent_packets: u64,
    /// Segment breaks inserted (not counting overflow).
    pub breaks: u64,
    /// WASAPI discontinuity flags seen.
    pub flags: u64,
    /// Packets that arrived without a usable stamp.
    pub stamp_errors: u64,
    /// Frames the ring dropped because the consumer lagged.
    pub dropped_frames: u64,
}

/// Decides where segments break. It never moves a packet: no jump re-anchoring, no fitting.
pub struct Segmenter {
    origin: u64,
    rate: u32,
    raw_position: Option<u64>,
    synthesize: bool,
    last_stamp: Option<(u64, u64)>,
    start: u64,
    expected: Option<u64>,
    /// The last few phases of this segment (QPC frames minus device frame), for the median.
    phases: Vec<i128>,
    pub counters: Counters,
}

/// A stamp further than this from the origin (about 100 hours) cannot be real.
const MAX_SPAN: u64 = 100 * 3600 * 10_000_000;
/// Mirror the drift controller's bound for a forward gap without stamp evidence.
const MAX_STAMPLESS_HOLE_PACKETS: u64 = 3;

impl Segmenter {
    /// `origin` is the QPC reading (100 ns) taken just before the device started.
    pub fn new(origin: u64, sample_rate: u32) -> Self {
        Self {
            origin,
            rate: sample_rate,
            raw_position: None,
            synthesize: false,
            last_stamp: None,
            start: 0,
            expected: None,
            phases: Vec::new(),
            counters: Counters::default(),
        }
    }

    /// The virtual loopback device uses synthesized frame positions and QPC to recover gaps.
    pub fn process_loopback(origin: u64, rate: u32) -> Self {
        Self {
            synthesize: true,
            ..Self::new(origin, rate)
        }
    }

    fn phase(&self, device: u64, qpc: u64) -> i128 {
        qpc_frames(i128::from(qpc) - i128::from(self.origin), self.rate) - i128::from(device)
    }

    /// Classifies the next packet in arrival order. `late` is true when the delivery came
    /// after a pause longer than two device periods. May correct `device_frame` (a device
    /// that reports position 0 for every packet is counted by frames instead) and drops a
    /// bad stamp. Returns the break to put before this packet, if any.
    pub fn classify(&mut self, p: &mut Packet, late: bool) -> Option<BreakReason> {
        self.counters.packets += 1;
        self.counters.silent_packets += u64::from(p.silent);
        self.counters.flags += u64::from(p.discontinuity);

        let raw = p.device_frame;
        let synthesized = self.synthesize || (raw == 0 && self.raw_position == Some(0));
        if synthesized {
            // Two packets cannot both start at 0: the device gives no positions.
            p.device_frame = self.expected.unwrap_or(0);
        }
        self.raw_position = Some(raw);

        let mut bad = false;
        if let Some(q) = p.qpc
            && (q.saturating_add(10_000_000) < self.origin || q - self.origin.min(q) > MAX_SPAN)
        {
            p.qpc = None;
            bad = true;
        }
        self.counters.stamp_errors += u64::from(p.qpc.is_none());

        let mut phase = p.qpc.map(|q| self.phase(p.device_frame, q));
        // 4 ms: above the jitter of late packets. Compared with the median of the segment's
        // last few phases, so one odd packet moves nothing.
        let limit = i128::from(self.rate / 250);
        let median = median(&self.phases);
        if self.synthesize
            && let (
                Some(qpc),
                Some(expected),
                Some((previous_qpc, previous_frame)),
                Some(now),
                Some(before),
            ) = (p.qpc, self.expected, self.last_stamp, phase, median)
        {
            // Compare the stamp spacing with both the last packet and the recent fit.
            // Delivery cadence is meaningless when WASAPI batches a burst of packets.
            let spacing = qpc_frames(i128::from(qpc) - i128::from(previous_qpc), self.rate);
            let gap = spacing - i128::from(expected.saturating_sub(previous_frame));
            if gap > limit
                && (now - before - gap).abs() <= limit
                && let Ok(gap) = u64::try_from(gap)
            {
                p.device_frame = expected.saturating_add(gap);
                phase = Some(self.phase(p.device_frame, qpc));
            }
        }
        let consistent = matches!((phase, median), (Some(n), Some(m)) if (n - m).abs() <= limit);
        let reason = match self.expected {
            None => None,
            Some(_) if bad => Some(BreakReason::BadStamp),
            Some(_) if p.device_frame < self.start => Some(BreakReason::DeviceReset),
            Some(exp) if p.device_frame != exp => Some(BreakReason::PositionGap {
                phase_consistent: consistent
                    || phase.is_none()
                        && p.device_frame.checked_sub(exp).is_some_and(|gap| {
                            gap <= MAX_STAMPLESS_HOLE_PACKETS * u64::from(p.frames)
                        }),
            }),
            Some(_) => match (phase, median) {
                (Some(now), Some(before)) => {
                    let step = (now - before).abs();
                    ((late || p.discontinuity) && step > limit || step > i128::from(self.rate))
                        .then_some(BreakReason::PhaseStep)
                }
                _ => None,
            },
        };
        self.counters.breaks += u64::from(reason.is_some());
        if let Some(stamp) = p.qpc {
            self.last_stamp = Some((stamp, p.device_frame));
        }
        self.start = p.device_frame;
        self.expected = Some(p.device_frame.saturating_add(u64::from(p.frames)));
        if reason.is_some() {
            self.phases.clear();
        }
        if let Some(ph) = phase {
            if self.phases.len() == 5 {
                self.phases.remove(0);
            }
            self.phases.push(ph);
        }
        reason
    }
}

fn median(v: &[i128]) -> Option<i128> {
    let mut s = v.to_vec();
    s.sort_unstable();
    s.get(s.len() / 2).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: u32 = 48_000;

    fn pkt(device: u64, qpc: u64) -> Packet {
        Packet {
            frames: 480,
            device_frame: device,
            qpc: Some(qpc),
            discontinuity: false,
            silent: false,
            samples: vec![0.1; 960],
        }
    }

    fn run(rows: &[(u64, u64, bool)]) -> Vec<Option<BreakReason>> {
        let mut s = Segmenter::new(0, R);
        rows.iter()
            .map(|&(d, q, late)| s.classify(&mut pkt(d, q), late))
            .collect()
    }

    #[test]
    fn rate_is_the_mix_rate() {
        assert_eq!(qpc_frames(10_000_000, 44_100), 44_100);
        assert_eq!(qpc_frames(-10_000_000, 96_000), -96_000);
    }

    #[test]
    fn jitter_and_even_late_deliveries_do_not_break() {
        let rows: Vec<_> = (0..200u64)
            .map(|i| {
                let jitter = [0i64, 4_000, -3_000, 2_000][(i % 4) as usize];
                (i * 480, (i as i64 * 100_000 + jitter) as u64, i % 7 == 0)
            })
            .collect();
        assert!(run(&rows).iter().all(Option::is_none));
    }

    #[test]
    fn slow_drift_never_breaks_in_either_direction() {
        for ticks in [99_995u64, 100_005] {
            let rows: Vec<_> = (0..30_000u64)
                .map(|i| (i * 480, i * ticks, i % 50 == 0))
                .collect();
            assert!(run(&rows).iter().all(Option::is_none), "{ticks}");
        }
    }

    #[test]
    fn a_backward_position_and_a_hole_are_breaks() {
        let r = run(&[
            (1000, 0, false),
            (1480, 100_000, false),
            (0, 200_000, false),
        ]);
        assert_eq!(r[2], Some(BreakReason::DeviceReset));
        let r = run(&[(0, 0, false), (480, 100_000, false), (1440, 200_000, false)]);
        assert_eq!(
            r[2],
            Some(BreakReason::PositionGap {
                phase_consistent: false
            })
        );
    }

    #[test]
    fn a_hole_with_a_consistent_clock_says_so() {
        // Device frame 1440 at 300_000 ticks (30 ms) agrees with the old phase.
        let r = run(&[(0, 0, false), (480, 100_000, false), (1440, 300_000, false)]);
        assert_eq!(
            r[2],
            Some(BreakReason::PositionGap {
                phase_consistent: true
            })
        );
    }

    #[test]
    fn jitter_of_forty_frames_on_late_packets_does_not_break() {
        let rows: Vec<_> = (0..300u64)
            .map(|i| {
                let jitter = [0i64, 8_333, -8_333, 4_000, -8_000][(i % 5) as usize]; // up to 40 frames
                (
                    i * 480,
                    (i as i64 * 100_000 + 50_000 + jitter) as u64,
                    i % 2 == 0,
                )
            })
            .collect();
        assert!(run(&rows).iter().all(Option::is_none));
    }

    #[test]
    fn a_phase_step_after_a_delivery_break_is_a_break_but_only_once() {
        // 40 ms clock step on a late delivery; the packets after it follow the new phase.
        let mut rows = vec![(0u64, 0u64, false), (480, 100_000, false)];
        rows.extend((2..10u64).map(|i| (i * 480, i * 100_000 + 400_000, i == 2)));
        let r = run(&rows);
        assert_eq!(r[2], Some(BreakReason::PhaseStep));
        assert_eq!(r.iter().filter(|b| b.is_some()).count(), 1);
    }

    #[test]
    fn a_step_without_a_flag_is_ignored_unless_longer_than_a_second() {
        let r = run(&[(0, 0, false), (480, 400_000, false)]);
        assert_eq!(r[1], None);
        let r = run(&[(0, 0, false), (480, 30_000_000, false)]);
        assert_eq!(r[1], Some(BreakReason::PhaseStep)); // the machine slept
    }

    #[test]
    fn a_bad_stamp_is_a_break_not_the_end() {
        let mut s = Segmenter::new(1_000_000, R);
        let mut a = pkt(0, 1_000_000);
        assert_eq!(s.classify(&mut a, false), None);
        let mut bad = pkt(480, u64::MAX);
        assert_eq!(s.classify(&mut bad, false), Some(BreakReason::BadStamp));
        assert_eq!(bad.qpc, None);
        let mut next = pkt(960, 1_200_000);
        assert_eq!(s.classify(&mut next, false), None);
        assert_eq!(s.counters.stamp_errors, 1);
        assert_eq!(s.counters.breaks, 1);
    }

    #[test]
    fn a_missing_stamp_alone_keeps_the_segment() {
        let mut s = Segmenter::new(0, R);
        s.classify(&mut pkt(0, 0), false);
        let mut p = pkt(480, 0);
        p.qpc = None;
        assert_eq!(s.classify(&mut p, false), None);
        assert_eq!(s.classify(&mut pkt(960, 200_000), false), None);
    }

    #[test]
    fn only_short_stampless_forward_gaps_can_keep_the_fit() {
        for (gap, phase_consistent) in [(3 * 480, true), (3 * 480 + 1, false)] {
            let mut s = Segmenter::new(0, R);
            s.classify(&mut pkt(0, 0), false);
            let mut p = pkt(480 + gap, 0);
            p.qpc = None;
            assert_eq!(
                s.classify(&mut p, false),
                Some(BreakReason::PositionGap { phase_consistent })
            );
        }
    }

    #[test]
    fn zero_positions_are_counted_by_frames() {
        let mut s = Segmenter::new(0, R);
        let mut positions = Vec::new();
        for i in 0..20u64 {
            let mut p = pkt(0, i * 100_000);
            if i % 2 == 1 {
                p.frames = 240;
            }
            let b = s.classify(&mut p, false);
            assert_eq!(b, None, "packet {i}");
            positions.push((p.device_frame, p.frames));
        }
        let mut next = 0;
        for (d, f) in positions {
            assert_eq!(d, next);
            next += u64::from(f);
        }
    }

    #[test]
    fn counters_count_flags_and_silence() {
        let mut s = Segmenter::new(0, R);
        let mut p = pkt(0, 0);
        p.discontinuity = true;
        p.silent = true;
        s.classify(&mut p, false);
        assert_eq!(
            (
                s.counters.flags,
                s.counters.silent_packets,
                s.counters.packets
            ),
            (1, 1, 1)
        );
    }
}
