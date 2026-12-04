//! `mdcap-mux`: the MP4 files of mdcap's recordings, written and read by hand.
//!
//! The crate turns encoded samples into the bytes of an MP4 file and reads such bytes back. It
//! does no I/O: every function returns bytes for the caller to write (and flush), or asks the
//! caller for a range of the file and is given it. There are four jobs:
//!
//! - **Recording** ([`fragment::FragmentWriter`]): a fragmented MP4 (ISO BMFF) with one video
//!   track (AV1, HEVC or H.264, from what the encoder gives) and at most one AAC-LC track. The
//!   header comes first, then fragments of about a second, each starting on a key frame and
//!   complete in itself, so a recording cut off anywhere plays up to its last whole fragment.
//! - **A normal stop** ([`movie::progressive`]): the fragmented file becomes an ordinary MP4
//!   with its index at the front. The result is a new header and a list of byte ranges of the
//!   old file to copy after it; the sample data is never read or changed.
//! - **Recovery** ([`scan::Scan`]): a fragmented file that ends anywhere is read box by box; the
//!   result says where its last whole fragment ends, how long it plays, and holds the sample
//!   records for the normal stop.
//! - **Cuts without re-encoding** ([`cut::cut`]): kept time ranges snap to key frames and the
//!   kept samples are written as a new ordinary MP4 with the gaps closed.
//!
//! The codec parts ([`avc`], [`hevc`], [`av1`], [`aac`]) read the codecs' own headers to build
//! the sample entries; [`entry`] holds the colour boxes for HDR10.
//!
//! Deliberately not here: encoding, decoding, reading or writing files, threads, clocks,
//! B-frame reordering by the muxer (the encoder's decode order is kept as given), more than one
//! video or audio track, and edits other than the one that delays a track's start.

#![forbid(unsafe_code)]

pub mod aac;
pub mod av1;
pub mod avc;
mod bits;
mod boxes;
pub mod cut;
pub mod entry;
mod error;
pub mod fragment;
pub mod hevc;
pub mod movie;
pub mod scan;
#[cfg(test)]
mod test_support;

pub use error::Error;
