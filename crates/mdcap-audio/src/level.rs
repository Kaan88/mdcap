use std::sync::atomic::{AtomicU32, Ordering};

/// A peak meter shared between the capture thread and the bar. The value is the largest
/// absolute sample seen since the last read, so a short click is not lost between reads.
#[derive(Default)]
pub struct Level(AtomicU32);

impl Level {
    pub fn feed(&self, samples: &[f32]) {
        let peak = samples.iter().fold(0f32, |m, s| m.max(s.abs()));
        if peak > 0.0 {
            // Positive floats order like their bit patterns.
            self.0.fetch_max(peak.to_bits(), Ordering::Relaxed);
        }
    }

    /// The peak since the previous call (0.0 to about 1.0); the meter starts over.
    pub fn take(&self) -> f32 {
        f32::from_bits(self.0.swap(0, Ordering::Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_peak_until_read() {
        let level = Level::default();
        level.feed(&[0.1, -0.7, 0.2]);
        level.feed(&[0.3]);
        assert_eq!(level.take(), 0.7);
        assert_eq!(level.take(), 0.0);
        level.feed(&[]);
        level.feed(&[0.0, -0.0]);
        assert_eq!(level.take(), 0.0);
    }
}
