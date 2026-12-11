//! The Windows video edge of the recorder. Windows only.
//!
//! The modules are declared here once so that the steps that fill them touch only their own file:
//! `source` (R5: capture sources), `window` (R6: following one window), `convert` (R7: GPU
//! conversion to NV12 and P010), `encoder` (R8: hardware video encoders), `decoder` (R22: the
//! editor's H.264 preview) and `sound` (R24: the editor's AAC decode and WASAPI output).

#![cfg(windows)]

pub mod convert;
pub mod decoder;
pub mod encoder;
pub mod preview_timing;
pub mod sound;
pub mod source;
#[doc(hidden)]
pub mod testing;
pub mod window;

pub use source::{
    BorderOutcome, CaptureSource, Crop, Frame, HdrSnapshot, Pixel, SourceError, SourceOptions,
    SourceStats, Target, WgcSource, plan_crop, qpc_ticks,
};

pub use window::{
    Fit, WindowEvent, WindowItem, WindowOptions, WindowSource, plan_fit, plan_fit_unscaled,
    reason_for_error,
};
