//! The one error type of the crate.

use std::fmt;

/// What went wrong. Each variant names the input that was refused; nothing in the crate panics
/// on bad input, it returns one of these instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// A key frame of H.264 or HEVC carried no sequence (and, for HEVC, video) parameter set,
    /// or no picture parameter set, so the sample entry cannot be built.
    MissingParameterSets,
    /// A parameter set or sequence header could not be read; the text says which.
    BadCodecHeader(&'static str),
    /// The AAC AudioSpecificConfig could not be read or is not AAC-LC.
    BadAudioConfig,
    /// A file or a box in it is not what was expected; the text says what.
    Malformed(&'static str),
    /// The movie has no video track, or no samples in it.
    NoVideo,
    /// Nothing of the movie is left after the cut.
    NothingKept,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::MissingParameterSets => write!(f, "a key frame carried no parameter sets"),
            Error::BadCodecHeader(what) => write!(f, "codec header not readable: {what}"),
            Error::BadAudioConfig => write!(f, "the AAC configuration is not AAC-LC"),
            Error::Malformed(what) => write!(f, "malformed MP4: {what}"),
            Error::NoVideo => write!(f, "no video samples"),
            Error::NothingKept => write!(f, "nothing is left after the cut"),
        }
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_error_says_something_in_words() {
        let all = [
            Error::MissingParameterSets,
            Error::BadCodecHeader("x"),
            Error::BadAudioConfig,
            Error::Malformed("y"),
            Error::NoVideo,
            Error::NothingKept,
        ];
        for e in all {
            assert!(e.to_string().len() > 5);
        }
    }
}
