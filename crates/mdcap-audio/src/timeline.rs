use std::collections::VecDeque;

// At the observed 10-ms cadence this bounds both audio buffering and fit latency to 170 ms.
pub const WINDOW: usize = 17;
const PHASE_LIMIT: i128 = 96; // 2 ms, above the observed steady-state timestamp noise.

pub fn qpc_frames(ticks: i128) -> i128 {
    let scaled = ticks * 48_000;
    (scaled + scaled.signum() * 5_000_000) / 10_000_000
}

pub struct Packet {
    pub frames: u32,
    pub after_break: bool, // a delivery pause or a WASAPI discontinuity flag
    pub stamp: Option<(u64, u64)>, // device frames, QPC in 100 ns
    pub pcm: Vec<f32>,     // interleaved stereo; empty means AUDCLNT_BUFFERFLAGS_SILENT
}

pub struct Timeline {
    origin: u64,
    process: bool,
    raw_position: Option<u64>,
    next_frame: u64,
    previous: Option<u64>,
    offset: Option<i128>,
    pub pending: VecDeque<Packet>,
}

impl Timeline {
    pub fn new(origin: u64, process: bool) -> Self {
        Self {
            origin,
            process,
            raw_position: None,
            next_frame: 0,
            previous: None,
            offset: None,
            pending: VecDeque::with_capacity(WINDOW),
        }
    }

    pub fn push(&mut self, mut packet: Packet) {
        if let Some((device, qpc)) = packet.stamp {
            // Process loopback can return zero for every device position. Recover its
            // stream coordinate by counting actual frames; QPC still observes idle time.
            let frame = if self.process && device == 0 && self.raw_position == Some(0) {
                self.next_frame
            } else {
                device
            };
            self.raw_position = Some(device);
            self.next_frame = frame;
            packet.stamp = Some((frame, qpc));
        }
        self.next_frame = self.next_frame.saturating_add(u64::from(packet.frames));
        self.pending.push_back(packet);
    }

    // Fit QPC_frame = device_frame + offset by least absolute deviations (median
    // intercept at nominal rate). Bound the fit at device resets and at a
    // position hole with an abrupt phase change (e.g. the short packet in A5).
    pub fn pop(
        &mut self,
        cursor: usize,
        limit: usize,
    ) -> Result<(Packet, i128, bool), &'static str> {
        let packet = self.pending.front().expect("queued packet");
        let Some((device, qpc)) = packet.stamp else {
            return Ok((self.pending.pop_front().unwrap(), cursor as i128, false));
        };
        let as_frame = |q| qpc_frames(i128::from(q) - i128::from(self.origin));
        let current = as_frame(qpc) - i128::from(device);
        let reset = self.previous.is_some_and(|prev| device < prev);
        // An arbitrary first device origin is allowed. A subsequent impossible
        // forward jump must not turn into a large stretch of invented silence.
        if !reset
            && self
                .offset
                .is_some_and(|offset| offset + i128::from(device) > limit as i128 + 96_000)
        {
            return Err("device position outside recording window");
        }

        let mut phases = [0i128; WINDOW];
        let mut count = 0;
        let mut previous_end = Some(device);
        let mut previous_start = device;
        let mut previous_phase = current;
        for next in &self.pending {
            let Some((d, q)) = next.stamp else { break };
            let phase = as_frame(q) - i128::from(d);
            let phase_step = (phase - previous_phase).abs();
            if d < previous_start
                || ((next.after_break || Some(d) != previous_end) && phase_step > PHASE_LIMIT)
            {
                break;
            }
            phases[count] = phase;
            count += 1;
            previous_end = d.checked_add(u64::from(next.frames));
            previous_start = d;
            previous_phase = phase;
        }
        let fit = &mut phases[..count];
        fit.sort_unstable();
        let center = (fit[(count - 1) / 2] + fit[count / 2]) / 2;
        let mut changed = false;
        if let Some(offset) = self.offset {
            // Compare absolute phase, so small rate errors accumulate. Require
            // agreement from this packet and the fit to avoid anticipating a step.
            let error = center - offset;
            changed = reset
                || ((count >= 3 || packet.after_break)
                    && error.abs() > PHASE_LIMIT
                    && (current - offset) * error.signum() > PHASE_LIMIT);
        }
        if self.offset.is_none() || changed {
            // A reset breaks the device coordinate. Keep all samples when
            // consecutive delivery and the new QPC fit agree within the noise.
            self.offset = Some(
                if reset && (i128::from(device) + center - cursor as i128).abs() <= PHASE_LIMIT {
                    cursor as i128 - i128::from(device)
                } else {
                    center
                },
            );
        }
        self.previous = Some(device);
        let target = i128::from(device) + self.offset.unwrap();
        Ok((self.pending.pop_front().unwrap(), target, changed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn replay(rows: &[(u64, u64, u32)], process: bool) -> Vec<(i128, bool)> {
        let mut clock = Timeline::new(0, process);
        let mut placed = Vec::new();
        let mut cursor = 0;
        let mut emit = |clock: &mut Timeline| {
            let (packet, target, changed) = clock.pop(cursor, 20_000_000).unwrap();
            cursor = cursor.max((target + i128::from(packet.frames)).max(0) as usize);
            placed.push((target, changed));
        };
        for &(device, qpc, frames) in rows {
            clock.push(Packet {
                frames,
                after_break: false,
                stamp: Some((device, qpc)),
                pcm: Vec::new(),
            });
            if clock.pending.len() == WINDOW {
                emit(&mut clock);
            }
        }
        while !clock.pending.is_empty() {
            emit(&mut clock);
        }
        placed
    }

    #[test]
    fn a5_partial_packet_has_a_hole_and_a_persistent_clock_step() {
        // First 20 A5 QPC readings relative to packet 1, in 100 ns.
        let qpc = [
            0, 100000, 200000, 390707, 490707, 592092, 689700, 791526, 891487, 984074, 1090312,
            1187903, 1284953, 1391636, 1487165, 1590667, 1692713, 1790449, 1889535, 1990420,
        ];
        let rows: Vec<_> = qpc
            .iter()
            .enumerate()
            .map(|(i, &q)| (i as u64 * 480, q, if i == 2 { 96 } else { 480 }))
            .collect();
        let placed = replay(&rows, false);
        assert_eq!(placed[2], (960, false));
        assert_eq!(placed[3], (1440 + 434, true));
        assert_eq!(placed.last(), Some(&(19 * 480 + 434, false)));
    }

    #[test]
    fn synthesized_start_uses_many_pairs_to_place_even_packet_one() {
        let rows: Vec<_> = (0..40)
            .map(|i| {
                (
                    8_000 + i * 480,
                    i * 100_000 + if i < 3 { 10_000 } else { 100_000 },
                    480,
                )
            })
            .collect();
        let placed = replay(&rows, false);
        for (i, &(target, changed)) in placed.iter().enumerate() {
            assert_eq!((target, changed), (480 + i as i128 * 480, false));
        }
    }

    #[test]
    fn compensates_clock_steps_in_both_directions_and_ignores_an_outlier() {
        for phase in [-40_000i64, 40_000] {
            let rows: Vec<_> = (0..100)
                .map(|i| {
                    let time = i * 100_000
                        + if i == 20 {
                            240_000
                        } else if i >= 50 {
                            phase
                        } else {
                            0
                        };
                    (i as u64 * 480, time as u64, 480)
                })
                .collect();
            let placed = replay(&rows, false);
            assert_eq!(placed.iter().filter(|p| p.1).count(), 1);
            assert_eq!(placed[50], (50 * 480 + qpc_frames(phase.into()), true));
        }
    }

    #[test]
    fn unflagged_backward_position_preserves_every_frame() {
        let rows: Vec<_> = (0..60)
            .map(|i| {
                (
                    if i < 30 {
                        100_000 + i * 480
                    } else {
                        (i - 30) * 480
                    },
                    i * 100_000,
                    480,
                )
            })
            .collect();
        let placed = replay(&rows, false);
        for (i, &(target, changed)) in placed.iter().enumerate() {
            assert_eq!((target, changed), (i as i128 * 480, i == 30));
        }
    }

    #[test]
    fn small_device_steps_accumulate_even_across_packet_overlaps() {
        let rows: Vec<_> = (0..150).map(|i| (i * 478, i * 100_000, 480)).collect();
        let placed = replay(&rows, false);
        assert!(placed.iter().any(|p| p.1));
        for (i, &(frame, _)) in placed.iter().enumerate() {
            assert!((frame - i as i128 * 480).abs() <= PHASE_LIMIT);
        }
    }

    #[test]
    fn a_short_burst_after_a_delivery_pause_keeps_its_wall_time() {
        let mut clock = Timeline::new(0, false);
        for (device, qpc, after_break) in
            [(0, 0, true), (480, 100_000, false), (960, 10_000_000, true)]
        {
            clock.push(Packet {
                frames: 480,
                after_break,
                stamp: Some((device, qpc)),
                pcm: Vec::new(),
            });
        }
        for (cursor, expected) in [(0, 0), (480, 480), (960, 48_000)] {
            assert_eq!(clock.pop(cursor, 96_000).unwrap().1, expected);
        }
    }

    #[test]
    fn accumulated_clock_drift_stays_bounded_for_five_minutes_in_both_directions() {
        for ticks_per_packet in [99_995, 100_005] {
            let rows: Vec<_> = (0..30_000)
                .map(|i| (i * 480, i * ticks_per_packet, 480))
                .collect();
            let placed = replay(&rows, false);
            assert!(placed.iter().filter(|p| p.1).count() >= 7);
            for (&(_, q, _), &(target, _)) in rows.iter().zip(&placed) {
                assert!((qpc_frames(q.into()) - target).abs() <= PHASE_LIMIT);
            }
        }
    }

    #[test]
    fn process_zero_positions_preserve_packet_lengths_and_idle_time() {
        // Original process.meta: first QPC - origin = 50,810 ticks = 244 leading frames.
        let mut elapsed = 50_810;
        let mut rows = Vec::new();
        for i in 0..80 {
            if i == 50 {
                elapsed += 2_000_000;
            }
            let frames = if i % 2 == 0 { 240 } else { 480 };
            rows.push((0, elapsed, frames));
            elapsed += u64::from(frames) * 10_000_000 / 48_000;
        }
        let placed = replay(&rows, true);
        for (i, &(_, q, _)) in rows.iter().enumerate() {
            assert_eq!(placed[i], (qpc_frames(q.into()), i == 50));
        }
    }
}
