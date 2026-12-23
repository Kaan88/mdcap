//! `mdcap-mux`: the MP4 files of mdcap's recordings, written and read by hand.
//!
//! The writer, scanner and rewriter work in memory or on caller-provided ranges.
//! [`sink::FragmentFile`] owns the recorder's ordered file writes. There are five jobs:
//!
//! - **Recording** ([`fragment::FragmentWriter`]): a fragmented MP4 (ISO BMFF) with one video
//!   track (AV1, HEVC or H.264, from what the encoder gives) and at most one AAC-LC track. The
//!   header comes first, then fragments of about a second. Each video fragment starts on a key
//!   frame. Audio-only fragments can follow a pause checkpoint. A recording cut off
//!   anywhere plays up to its last whole fragment.
//! - **A normal stop** ([`movie::progressive`]): the fragmented file becomes an ordinary MP4
//!   with its index at the front. The result is a new header and a list of byte ranges of the
//!   old file to copy after it; the sample data is never read or changed.
//! - **Recovery** ([`scan::Scan`]): a fragmented file that ends anywhere is read box by box; the
//!   result says where its last whole fragment ends, how long it plays, and holds the sample
//!   records for the normal stop.
//! - **Reading a finished file** ([`reader::Reader`]): the front `moov` of an ordinary MP4
//!   expands back into a [`movie::Movie`] whose samples point into that file, for trim and export.
//!   [`reader_frag::read_fragmented_index`] does the same for a fragmented clip by streaming scan.
//! - **Cuts without re-encoding** ([`cut::cut`]): kept time ranges snap to key frames and the
//!   kept samples are written as a new ordinary MP4 with the gaps closed.
//!
//! The codec parts ([`avc`], [`hevc`], [`av1`], [`aac`]) read the codecs' own headers to build
//! the sample entries; [`entry`] holds the colour boxes for HDR10. [`feed`] turns a finished
//! clip's samples back into what a decoder reads.
//!
//! Deliberately not here: encoding, decoding, threads, clocks,
//! reordered video input for recording (the encoder must produce equal PTS and DTS), more than one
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
pub mod feed;
pub mod fragment;
pub mod hevc;
pub mod movie;
pub mod reader;
pub mod reader_frag;
pub mod scan;
mod sei;
pub mod sink;
#[cfg(test)]
mod test_support;

pub use error::Error;
