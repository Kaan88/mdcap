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
//! before it, exactly what recovery would keep. The movie then passes the same checks as a
//! finished file's index ([`crate::reader`]) and feeds [`crate::cut::cut`] and
//! [`crate::movie::progressive`] the same way.
//!
//! Deliberately not here: truncating the torn tail (that is recovery), and a header that is
//! missing or cut short (refused).

use std::io::{self, Read, Seek, SeekFrom};

use crate::Error;
use crate::movie::Movie;
use crate::reader::{drive, validate};
use crate::scan::{Scan, Scanned};

/// The movie of a finished scan, checked like a finished file's index.
pub fn movie_of(scanned: Scanned) -> Result<Movie, Error> {
    let movie = scanned
        .movie
        .ok_or(Error::Malformed("no usable header in the fragmented file"))?;
    validate(&movie)?;
    Ok(movie)
}

/// Reads the index of a fragmented clip through `file`; see the module doc. Read samples with
/// [`crate::reader::read_sample`]. A malformed file gives an [`io::ErrorKind::InvalidData`]
/// error carrying the [`Error`].
pub fn read_fragmented_index<R: Read + Seek>(file: &mut R) -> io::Result<Movie> {
    let len = file.seek(SeekFrom::End(0))?;
    let mut s = Scan::new(len);
    drive(file, &mut s)?;
    movie_of(s.into_result()).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
#[path = "reader_frag_tests.rs"]
mod tests;
