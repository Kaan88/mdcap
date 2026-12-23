//! The model of mdcap, with no system calls of any kind.
//!
//! This crate holds the plain state and arithmetic the rest of mdcap shares: points and
//! rectangles in device pixels, the selection while the user aims, snapping edges to what is on
//! screen, capture ids, the library's journal, cleaning rule and search, the folder copy's name
//! templates, the library's grid, and the table of hotkeys with its text form for the settings
//! file. Nothing here
//! opens a window, reads a clock or touches a file. The application owns the events, the time and
//! the settings file; it passes values in and acts on what comes back.
//!
//! Deliberately not here: drawing, colours, fonts, any system interface, the text formats of
//! annotations, and the folder paths of the library. Those are other modules of this crate or
//! other crates.

#![forbid(unsafe_code)]

pub mod delay;
pub mod geom;
pub mod grid;
pub mod ids;
pub mod image_export;
pub mod join;
pub mod journal;
pub mod keytable;
pub mod names;
pub mod outline;
pub mod overlay;
pub mod pacing;
pub mod picker;
pub mod pins;
pub mod presets;
pub mod recording;
pub mod retention;
pub mod revision;
pub mod scroll;
pub mod search;
pub mod select;
pub mod settings;
pub mod snap;
pub mod trim;
