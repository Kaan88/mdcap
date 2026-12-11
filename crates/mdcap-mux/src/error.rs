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
    ColourConflict(&'static str, u16, u16),
    /// The AAC AudioSpecificConfig could not be read or is not AAC-LC.
    BadAudioConfig,
    /// The recording encoder emitted reordered timestamps.
    ReorderedVideo,
    /// The key frame restarting a checkpoint precedes that checkpoint.
    ResumeKeyOutsideCheckpoint {
        checkpoint_end: i64,
        key_time: i64,
    },
    /// A requested checkpoint splits an AAC packet, in audio track ticks.
    CheckpointInsideAudioPacket {
        checkpoint: u64,
        packet_start: u64,
        packet_end: u64,
        /// The earlier AAC boundary in absolute 100 ns units, on the checkpoint input clock.
        retry_time_100ns: i64,
    },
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
            Error::ColourConflict(field, actual, expected) => {
                write!(f, "Encoder colour {field} {actual}, expected {expected}")
            }
            Error::BadAudioConfig => write!(f, "the AAC configuration is not AAC-LC"),
            Error::ReorderedVideo => write!(
                f,
                "configure the video encoder without reordering: PTS must equal DTS and cannot go backwards"
            ),
            Error::ResumeKeyOutsideCheckpoint {
                checkpoint_end,
                key_time,
            } => write!(
                f,
                "resume key PTS {key_time} precedes checkpoint {checkpoint_end} (100 ns active time)"
            ),
            Error::CheckpointInsideAudioPacket {
                checkpoint,
                packet_start,
                packet_end,
                retry_time_100ns,
            } => write!(
                f,
                "checkpoint at audio tick {checkpoint} splits AAC packet {packet_start}..{packet_end}. Retry at {retry_time_100ns} (absolute 100 ns)"
            ),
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
            Error::ReorderedVideo,
            Error::ResumeKeyOutsideCheckpoint {
                checkpoint_end: 100,
                key_time: 0,
            },
            Error::CheckpointInsideAudioPacket {
                checkpoint: 2,
                packet_start: 1,
                packet_end: 3,
                retry_time_100ns: 100,
            },
            Error::Malformed("y"),
            Error::NoVideo,
            Error::NothingKept,
        ];
        for e in all {
            assert!(e.to_string().len() > 5);
        }
    }
}
