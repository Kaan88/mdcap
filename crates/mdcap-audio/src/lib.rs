//! System and application sound for recordings.
//!
//! The default output device is captured through WASAPI loopback, event driven, in the
//! endpoint's own mix format (no engine conversion). Each packet is turned into interleaved
//! stereo f32 at the mix sample rate (channels only; this crate never resamples) and put in a
//! packet ring together with the device's frame position, the QPC stamp and the flags.
//!
//! Nothing is re-placed here. Packets follow the device's own frame count; only a real
//! discontinuity (position goes backwards or has a hole, a delivery break with a phase step,
//! a bad stamp, ring overflow) puts an explicit `Entry::Break` between packets. Slow clock
//! drift is left to the consumers: R11 fits it from the stamps, R10 resamples smoothly. The
//! first packet's QPC against `Loopback::origin_qpc()` places the start.
//!
//! Process loopback (`application`) asks the engine for 48 kHz stereo and puts the stamped
//! packets in the same kind of ring. Its consumer places them by stamp and frame count on
//! its own clock (`mdcap_dsp::SampleTimeline`); the virtual device's positions are unused.
//! The AAC-LC encoder (R12) is in `aac`.
//!
//! Manual check (not automated, because it would have to play sound): play any sound, record
//! with sound on, and confirm the level meter moves and the packets carry non-zero samples.

mod aac;
#[cfg(test)]
mod aac_decode;
mod application;
mod convert;
mod level;
mod loopback;
mod process;
mod recovery;
mod ring;
mod segment;

pub use aac::{
    AAC_BLOCK, AacEncoder, AacPacket, PRE_ROLL_SAMPLES, PRIMING_SAMPLES, PauseBlock, RATE,
};
#[cfg(feature = "test-hooks")]
pub use application::TestSource;
pub use application::{
    APPLICATION_CHOICE_WAIT, ApplicationLoopback, ApplicationPhase, ApplicationState,
    ApplicationStatus, ApplicationTarget, application_exited, application_retrying,
    application_unavailable,
};
pub use convert::{MixFormat, to_stereo_f32};
pub use level::Level;
pub use loopback::{Loopback, PROCESS_WINDOW, PROCESS_WINDOW_MIN, Source, clients_created};
pub use process::{
    application_identity, application_sound_candidates, bind_application, system_time,
};
pub use recovery::{FINAL_CAPTURE_WAIT, FinalCaptureIssue, FirstOpen, RecoveringLoopback};
pub use ring::{Batch, Ring};
pub use segment::{BreakReason, Counters, EndpointFormat, Entry, Packet, Segmenter, qpc_frames};

pub const CHANNELS: usize = 2;

pub type AudioResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
