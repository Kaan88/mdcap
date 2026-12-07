//! Pure signal processing for the recorder: no Windows APIs.

mod clock;
mod resampler;

pub use clock::{ClockInput, DriftController, Feed, PacketStamp, Steerable};
pub use resampler::{Resampler, StepOutOfRange};
