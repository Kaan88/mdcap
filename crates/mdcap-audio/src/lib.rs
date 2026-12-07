//! Whole-system sound for recordings (step R9).
//!
//! The default output device is captured through WASAPI loopback, event driven, as 48 kHz
//! stereo 32-bit float (the audio engine converts the device's mix format). The first packet
//! is placed by the system clock (QPC); every later packet follows the device's own frame
//! count, with the S5 fit that re-anchors on clock steps. The placed frames are handed on as
//! they arrive (a bounded ring), never held until the end. "Off" creates no client at all.
//!
//! Per-application sound, the AAC encoder (R12) and pause are not part of this crate yet.

mod level;
mod loopback;
mod place;
mod ring;
mod timeline;

pub use level::Level;
pub use loopback::{Loopback, Source, clients_created};
pub use place::{Counters, Placer};
pub use ring::Ring;
pub use timeline::{Packet, WINDOW, qpc_frames};

/// The sample rate and channel count of everything this crate produces.
pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;

pub type AudioResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
