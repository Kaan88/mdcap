//! Windows screen capture, frozen presentation and deferred HDR readback.
//! The caller owns the interface thread and the library files.

#![cfg(windows)]

mod clipboard;
mod curve;
mod desktop;
pub mod elements;
mod flip;
mod gdi_bench;
mod gpu;
mod hdr;
mod hover;
mod jxr;
mod live;
mod overlay;
mod pins;
mod rebuild;
mod scroll;
mod spoken;
mod warm;

pub use clipboard::{ClipboardError, clipboard_files, publish_clipboard};
pub use curve::desktop_capture_gamma;
pub use desktop::{
    BackgroundThread, Capture, Clock, Cursor, Display, FrozenPixels, Metadata, Snapshot, Source,
    Stacking, Window, display_bounds, displays, foreground, foreground_source, pointer_position,
    process_usage, recording_display_mode, recording_monitor_id, recording_region_owner,
    recording_window_bounds, window_process_created,
};
pub use desktop::{REGION_CENTRE_EMPTY, REGION_CENTRE_SHELL, REGION_CENTRE_UNDECIDED};
pub use gdi_bench::benchmark_gdi;
pub use gpu::{GpuCancel, GpuJob, RecordingDisplay, RecordingDisplaySample, display_idle_ms};
pub use hdr::{Exact, FrameDecision, LateFrame, PrepareError, Reconstruction};
pub use hover::hover_probe;
pub use jxr::encode_jxr;
pub use live::{
    LiveCapture, LiveFrame, LiveNotice, LiveSample, half_opacity, live_hdr, live_hdr_ordered,
    terminate_shot_process, wait_for_live_worker,
};
pub use mdcap_recorder_ipc::{
    PipeConn, PipeServer, PipeStop, RecorderOwner, RecorderProcess, RecorderSingleton, Signal,
    claim_recorder, connect_recorder, current_session_id, current_user_sid, process_identity,
    process_identity_is_alive, process_identity_of, process_user_sid, publish_recorder_identity,
    recorder_exists, recorder_names, recorder_signal_name, start_recorder_process,
};
pub use overlay::{
    EarlyKeys, EscapeKey, Event, HINT_CODEC, HINT_COUNTDOWN, HINT_FREEFORM, HINT_HDR, HINT_PIN,
    HINT_POINTER, HINT_RATE, HINT_SOUND, HiddenSurfaces, Key, Modifiers, Notice, Overlay,
    PointerShape, PreviewLayer, Raster, Shown, Tile, Wake, Witness, activation_count,
    close_requested, drag_file, drag_files, input_tick, next_event, plain_path, set_pointer_shape,
    tick_now, wait_for_composition, work_area,
};
pub use overlay::{HINT_ARROW, ScrollKeys, Suspended};
pub use pins::{
    PinEvent, PinHost, PinMenuItem, PinWaker, PinWindow, pin_at, pin_events, pin_key_down,
};
pub use rebuild::{Counts, Distortion, Rebuilt, TileHashes, rebuild, tile_hashes};
#[cfg(feature = "test-hooks")]
pub use scroll::ScrollingWindow;
pub use scroll::{RegionCopy, WheelError, WheelTarget};
#[cfg(feature = "test-hooks")]
pub use spoken::window_names;
pub use spoken::{Spoken, window_goes, window_says};
pub use warm::{KeyFrame, KeyFrameError, Unproven, Warm, fp16_fixture};
