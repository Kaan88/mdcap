//! Windows screen capture, frozen presentation and deferred HDR readback.
//! The caller owns the interface thread and the library files.

#![cfg(windows)]

mod clipboard;
mod desktop;
mod gdi_bench;
mod gpu;
mod hdr;
mod jxr;
mod overlay;

pub use clipboard::{ClipboardError, publish_clipboard};
pub use desktop::{
    Capture, Clock, Cursor, Display, Snapshot, Source, Window, display_bounds, foreground,
    process_usage,
};
pub use gdi_bench::benchmark_gdi;
pub use gpu::{GpuCancel, GpuJob, display_idle_ms};
pub use hdr::{Exact, FrameDecision, LateFrame};
pub use jxr::encode_jxr;
pub use overlay::{
    Event, Key, Modifiers, Notice, Overlay, Tile, Wake, Witness, activation_count, close_requested,
    next_event,
};
