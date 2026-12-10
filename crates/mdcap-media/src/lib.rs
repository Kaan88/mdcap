//! The Windows video edge of the recorder. Windows only.
//!
//! The modules are declared here once so that the steps that fill them touch only their own file:
//! `source` (R5: capture sources), `window` (R6: following one window), `convert` (R7: GPU
//! conversion to NV12) and `encoder` (R8: the H.264 hardware encoder).

#![cfg(windows)]

pub mod convert;
pub mod decoder;
pub mod encoder;
pub mod preview_timing;
pub mod source;
pub mod window;

pub use source::{
    BorderOutcome, CaptureSource, Crop, Frame, Pixel, SourceError, SourceOptions, SourceStats,
    Target, WgcSource, plan_crop, qpc_ticks,
};

pub use window::{
    Fit, WindowEvent, WindowItem, WindowOptions, WindowSource, plan_fit, plan_fit_unscaled, reason_for_error,
};
