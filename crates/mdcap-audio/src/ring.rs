use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

/// The placed sound waiting for its consumer (the encoder). Bounded: if the consumer falls
/// behind, the oldest frames are dropped and counted, and `take` reports where the returned
/// block starts, so the absolute frame number of every sample is never lost.
#[derive(Clone)]
pub struct Ring(Arc<Mutex<Inner>>);

struct Inner {
    samples: VecDeque<f32>, // interleaved stereo
    base: u64,              // frame number of samples[0]
    capacity: usize,        // in frames
    dropped: u64,
}

impl Ring {
    pub fn new(capacity_frames: usize) -> Self {
        Ring(Arc::new(Mutex::new(Inner {
            samples: VecDeque::new(),
            base: 0,
            capacity: capacity_frames.max(1),
            dropped: 0,
        })))
    }

    pub fn push(&self, samples: &[f32]) {
        let mut g = self.0.lock().unwrap();
        g.samples.extend(samples);
        let limit = g.capacity * crate::CHANNELS;
        if g.samples.len() > limit {
            let excess = (g.samples.len() - limit) / crate::CHANNELS;
            g.samples.drain(..excess * crate::CHANNELS);
            g.base += excess as u64;
            g.dropped += excess as u64;
        }
    }

    /// Everything waiting, and the frame number of its first frame.
    pub fn take(&self) -> (u64, Vec<f32>) {
        let mut g = self.0.lock().unwrap();
        let start = g.base;
        let out: Vec<f32> = g.samples.drain(..).collect();
        g.base += (out.len() / crate::CHANNELS) as u64;
        (start, out)
    }

    pub fn dropped_frames(&self) -> u64 {
        self.0.lock().unwrap().dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_frames_and_drops_the_oldest_when_full() {
        let ring = Ring::new(4);
        ring.push(&[1.0, 1.0, 2.0, 2.0]);
        assert_eq!(ring.take(), (0, vec![1.0, 1.0, 2.0, 2.0]));
        ring.push(&[3.0; 12]); // six frames into room for four
        assert_eq!(ring.dropped_frames(), 2);
        let (start, data) = ring.take();
        assert_eq!((start, data.len()), (4, 8));
        assert_eq!(ring.take(), (8, vec![]));
    }
}
