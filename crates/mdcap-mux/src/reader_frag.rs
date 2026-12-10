//! Reading a fragmented clip back into a [`Movie`], for trim and export.
//!
//! When space runs low the recorder publishes `clip.mp4` by renaming the fragmented file
//! instead of finishing it, and a recovered part stays fragmented too. This drives
//! [`crate::scan::Scan`] over the file by ranges (box headers, the `moov` and each `moof`; the
//! media data is never read), so memory is bounded by the sample records, not the file.
//!
//! The scan checks each fragment's samples against that fragment's own `mdat` when it commits
//! the fragment, so containment costs one pass over the samples. A torn tail (a cut box, a
//! fragment without its whole `mdat`, damage) is ignored: the movie holds the whole fragments
//! before it. Recovery uses the stricter recording scan before replacing a part. The movie then
//! passes the same checks as a finished file's index ([`crate::reader`]) and feeds [`crate::cut::cut`] and
//! [`crate::movie::progressive`] the same way.
//!
//! Deliberately not here: truncating the torn tail (that is recovery), and a header that is
//! missing or cut short (refused).

use std::io::{self, Read, Seek, SeekFrom};

use crate::Error;
use crate::movie::{Movie, init_segment};
use crate::reader::{drive, validate};
use crate::scan::{Scan, Scanned};

/// A fragmented clip's index and what the scan left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fragmented {
    /// The tracks and the samples of every whole fragment.
    pub movie: Movie,
    /// Where the last whole fragment ends.
    pub whole_end: u64,
    /// The file's length; `file_len - whole_end` bytes were left out.
    pub file_len: u64,
    /// How many whole fragments the movie holds.
    pub fragments: usize,
    /// Whether the scanner found evidence of a tear at physical EOF.
    pub truncated_at_eof: bool,
    /// Why the scan stopped before the end of the file, or `None` when it read it all.
    pub problem: Option<&'static str>,
}

impl Fragmented {
    /// How many bytes at the end of the file the movie does not cover.
    pub fn lost_bytes(&self) -> u64 {
        self.file_len - self.whole_end
    }
}

/// The movie of a finished scan over a file of `file_len` bytes, checked like a finished
/// file's index.
pub fn movie_of(scanned: Scanned, file_len: u64) -> Result<Fragmented, Error> {
    let movie = scanned
        .movie
        .ok_or(Error::Malformed("no usable header in the fragmented file"))?;
    validate(&movie)?;
    Ok(Fragmented {
        movie,
        whole_end: scanned.whole_end,
        file_len,
        fragments: scanned.fragments,
        truncated_at_eof: scanned.truncated_at_eof,
        problem: scanned.problem,
    })
}

/// Range scans a part written by the recorder. Its media boxes must match the samples exactly
/// and its fragments must be in sequence. Returns the scan and the initial file length, even
/// when no video is playable, so recovery can distinguish an empty take from a damaged one.
pub fn scan_recording_part<R: Read + Seek>(file: &mut R) -> io::Result<(Scanned, u64)> {
    let len = file.seek(SeekFrom::End(0))?;
    let mut scan = Scan::recording(len);
    drive(file, &mut scan)?;
    Ok((scan.into_result(), len))
}

/// Reads the index of a fragmented clip through `file`; see the module doc. Read samples with
/// [`crate::reader::read_sample`]. A malformed file gives an [`io::ErrorKind::InvalidData`]
/// error carrying the [`Error`].
pub fn read_fragmented_index<R: Read + Seek>(file: &mut R) -> io::Result<Fragmented> {
    let (scanned, len) = scan_file(file)?;
    movie_of(scanned, len).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Whether the whole file is a valid initialization segment with no media fragments.
pub fn is_init_only<R: Read + Seek>(file: &mut R) -> io::Result<bool> {
    let len = file.seek(SeekFrom::End(0))?;
    let mut scan = Scan::recording(len);
    drive(file, &mut scan)?;
    let fragmented = scan.has_fragment_defaults();
    let scanned = scan.into_result();
    Ok(fragmented
        && scanned.problem.is_none()
        && scanned.whole_end == len
        && scanned.fragments == 0
        && matches_recording_init(file, scanned.movie.as_ref(), len)?)
}

/// Checks the complete prefix against the recorder's initialization layout before deleting
/// a nonempty part. Parsing just the track descriptions does not establish that it has no media.
pub fn matches_recording_init<R: Read + Seek>(
    file: &mut R,
    movie: Option<&Movie>,
    init_len: u64,
) -> io::Result<bool> {
    let Some(movie) = movie else { return Ok(false) };
    let expected = init_segment(movie);
    if init_len != expected.len() as u64 {
        return Ok(false);
    }
    file.seek(SeekFrom::Start(0))?;
    let mut actual = vec![0; expected.len()];
    file.read_exact(&mut actual)?;
    Ok(actual == expected)
}

fn scan_file<R: Read + Seek>(file: &mut R) -> io::Result<(Scanned, u64)> {
    let len = file.seek(SeekFrom::End(0))?;
    let mut s = Scan::new(len);
    drive(file, &mut s)?;
    Ok((s.into_result(), len))
}

#[cfg(test)]
#[path = "reader_frag_tests.rs"]
mod tests;
