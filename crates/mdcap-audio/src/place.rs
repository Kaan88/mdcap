use crate::{
    AudioResult, CHANNELS,
    timeline::{Packet, Timeline, WINDOW, qpc_frames},
};
use std::io;

/// What the placement saw, in frames (S5 names).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Counters {
    /// Silence before the first packet (the start was placed by the system clock).
    pub leading: usize,
    /// Silence inserted between packets with no clock step (should stay 0).
    pub gaps: usize,
    /// Frames trimmed because a packet began before the previous one ended.
    pub overlaps: usize,
    /// Time skipped across a re-anchor (a clock step or a delivery break).
    pub unobserved: usize,
    pub reanchors: usize,
}

/// Puts packets on one continuous 48 kHz timeline and hands the frames on at once through
/// the sink: write as you go, nothing is kept beyond the 17-packet fit window.
pub struct Placer<S: FnMut(&[f32]) -> io::Result<()>> {
    sink: S,
    timeline: Timeline,
    origin: u64,
    limit: usize,
    cursor: usize,
    first: bool,
    pub counters: Counters,
}

impl<S: FnMut(&[f32]) -> io::Result<()>> Placer<S> {
    /// `origin` is the QPC reading (100 ns units) taken just before the device started;
    /// frame 0 of the output is that instant. `limit` is the longest recording in frames,
    /// used to reject positions that cannot be real.
    pub fn new(sink: S, origin: u64, limit: usize) -> Self {
        Self {
            sink,
            timeline: Timeline::new(origin, false),
            origin,
            limit,
            cursor: 0,
            first: true,
            counters: Counters::default(),
        }
    }

    /// Frames handed to the sink so far.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn push(&mut self, packet: Packet) -> AudioResult<()> {
        if let Some((_, qpc)) = packet.stamp {
            let time = qpc_frames(i128::from(qpc) - i128::from(self.origin));
            if time < -96_000 || time > self.limit as i128 + 96_000 {
                return Err("packet timestamp outside recording window".into());
            }
        }
        self.timeline.push(packet);
        if self.timeline.pending.len() == WINDOW
            && let Err(err) = self.write_packet()
        {
            // The output ends here. Later packets must not follow a bad position.
            self.timeline.pending.clear();
            return Err(err);
        }
        Ok(())
    }

    fn zeros(&mut self, mut frames: usize) -> io::Result<()> {
        const ZERO: [f32; 4096] = [0.0; 4096];
        while frames > 0 {
            let n = frames.min(ZERO.len() / CHANNELS);
            (self.sink)(&ZERO[..CHANNELS * n])?;
            self.cursor += n;
            frames -= n;
        }
        Ok(())
    }

    fn write_packet(&mut self) -> AudioResult<()> {
        let (packet, target, changed) = self.timeline.pop(self.cursor, self.limit)?;
        let begin = target.clamp(0, self.limit as i128) as usize;
        let end = (target + i128::from(packet.frames)).clamp(0, self.limit as i128) as usize;
        let gap = begin.saturating_sub(self.cursor);
        let c = &mut self.counters;
        if self.first {
            c.leading = gap;
        } else if changed {
            c.unobserved += gap;
        } else {
            c.gaps += gap;
        }
        self.first = false;
        c.reanchors += usize::from(changed);
        c.overlaps += end.min(self.cursor).saturating_sub(begin);
        self.zeros(gap)?;
        let count = end.saturating_sub(self.cursor);
        if count > 0 {
            if packet.pcm.is_empty() {
                self.zeros(count)?;
            } else {
                let skip = (self.cursor as i128 - target) as usize;
                (self.sink)(&packet.pcm[skip * CHANNELS..(skip + count) * CHANNELS])?;
                self.cursor += count;
            }
        }
        Ok(())
    }

    /// Drains the accepted packets. Call on every exit, after an error too, so the sound
    /// captured before the error is kept. Returns the frames written in total.
    pub fn finish(&mut self) -> AudioResult<usize> {
        while !self.timeline.pending.is_empty() {
            self.write_packet()?;
        }
        Ok(self.cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, rc::Rc};

    type Out = Rc<RefCell<Vec<f32>>>;

    fn placer(limit: usize) -> (Out, Placer<impl FnMut(&[f32]) -> io::Result<()>>) {
        let out: Out = Rc::default();
        let o = out.clone();
        let p = Placer::new(
            move |s: &[f32]| {
                o.borrow_mut().extend_from_slice(s);
                Ok(())
            },
            0,
            limit,
        );
        (out, p)
    }

    /// Packet i: 480 frames of value i+1, device frame i*480, 10 ms apart.
    fn packet(i: u64) -> Packet {
        Packet {
            frames: 480,
            after_break: false,
            stamp: Some((i * 480, i * 100_000)),
            pcm: vec![1.0 + i as f32; 480 * CHANNELS],
        }
    }

    #[test]
    fn writes_as_it_goes_and_keeps_every_packet_in_order() {
        let (out, mut p) = placer(1_000_000);
        for i in 0..40 {
            p.push(packet(i)).unwrap();
        }
        // 17 packets are held for the fit; everything older is already out.
        assert_eq!(out.borrow().len(), 24 * 480 * CHANNELS);
        assert_eq!(p.finish().unwrap(), 40 * 480);
        let out = out.borrow();
        for (i, chunk) in out.as_chunks::<{ 480 * CHANNELS }>().0.iter().enumerate() {
            assert!(chunk.iter().all(|&s| s == 1.0 + i as f32));
        }
        assert_eq!(p.counters, Counters::default());
    }

    #[test]
    fn a_silent_packet_becomes_zeros_of_its_length() {
        let (out, mut p) = placer(1_000_000);
        for i in 0..5 {
            let mut k = packet(i);
            if i == 2 {
                k.pcm.clear(); // the SILENT flag
            }
            p.push(k).unwrap();
        }
        p.finish().unwrap();
        let out = out.borrow();
        let silent = &out[2 * 480 * CHANNELS..3 * 480 * CHANNELS];
        assert!(silent.iter().all(|&s| s == 0.0));
        assert_eq!(out.len(), 5 * 480 * CHANNELS);
    }

    #[test]
    fn the_first_packet_is_placed_by_the_clock_and_leading_time_is_silence() {
        let (out, mut p) = placer(1_000_000);
        // The device started 10 ms (480 frames) after the origin; its counter is arbitrary.
        for i in 0..3u64 {
            let mut k = packet(i);
            k.stamp = Some((7_000 + i * 480, 100_000 + i * 100_000));
            p.push(k).unwrap();
        }
        p.finish().unwrap();
        assert_eq!(p.counters.leading, 480);
        let out = out.borrow();
        assert!(out[..480 * CHANNELS].iter().all(|&s| s == 0.0));
        assert_eq!(out[480 * CHANNELS], 1.0);
        assert_eq!(out.len(), 4 * 480 * CHANNELS);
    }

    #[test]
    fn a_zero_position_hole_follows_the_device_count_not_the_stamp() {
        // Zero-position replay: every stamp jitters by up to a few frames; the device count
        // advances by exactly 480. No gap or overlap may appear.
        let (out, mut p) = placer(1_000_000);
        for i in 0..60u64 {
            let jitter = [0, 4_000, -3_000, 2_000][(i % 4) as usize];
            let mut k = packet(i);
            k.stamp = Some((i * 480, (i as i64 * 100_000 + jitter) as u64));
            p.push(k).unwrap();
        }
        p.finish().unwrap();
        assert_eq!(p.counters, Counters::default());
        assert_eq!(out.borrow().len(), 60 * 480 * CHANNELS);
    }

    #[test]
    fn a_bad_position_ends_the_output_at_the_last_good_packet() {
        let (out, mut p) = placer(192_000);
        for i in 0..50 {
            p.push(packet(i)).unwrap();
        }
        let mut bad = packet(50);
        bad.stamp = Some((u64::MAX, 5_000_000));
        p.push(bad).unwrap();
        let err = (51..80).find_map(|i| p.push(packet(i)).err()).unwrap();
        assert!(!err.to_string().is_empty());
        assert_eq!(out.borrow().len(), 50 * 480 * CHANNELS);
    }

    #[test]
    fn an_out_of_range_timestamp_is_refused_and_earlier_sound_is_kept() {
        let (out, mut p) = placer(192_000);
        for i in 0..12 {
            p.push(packet(i)).unwrap();
        }
        let mut bad = packet(12);
        bad.stamp = Some((5760, u64::MAX));
        assert!(p.push(bad).is_err());
        assert_eq!(p.finish().unwrap(), 12 * 480);
        assert_eq!(out.borrow().len(), 12 * 480 * CHANNELS);
    }

    #[test]
    fn a_sink_error_surfaces_and_stops_the_output() {
        let mut p = Placer::new(|_: &[f32]| Err(io::Error::other("disk full")), 0, 1_000_000);
        let err = (0..40).find_map(|i| p.push(packet(i)).err()).unwrap();
        assert!(err.to_string().contains("disk full"));
    }
}
