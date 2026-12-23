//! What a decoder is given for a clip's samples: the codec's headers once at a clean point, then
//! each access unit in the form Media Foundation's decoders read. H.264 and HEVC samples are
//! length-prefixed in the file and go out as start-code-delimited NAL units; an AV1 sample is
//! already a sequence of whole OBUs.

use crate::{Error, av1, avc, boxes::child, fragment::Codec};

/// The codec of a sample entry, and how its samples are turned into decoder input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SampleFeed {
    codec: Codec,
    ten_bit: bool,
    /// Bytes of a NAL unit's length; zero for AV1, which has none.
    nal_length: usize,
    headers: Vec<u8>,
}

impl SampleFeed {
    /// The codec a sample entry names, or `None` for one the recorder never writes.
    pub fn codec_of(entry: &[u8]) -> Option<Codec> {
        match entry.get(4..8)? {
            b"avc1" | b"avc3" => Some(Codec::H264),
            b"hvc1" | b"hev1" => Some(Codec::Hevc),
            b"av01" => Some(Codec::Av1),
            _ => None,
        }
    }

    pub fn from_entry(entry: &[u8]) -> Result<Self, Error> {
        match Self::codec_of(entry).ok_or(Error::Malformed("unknown video sample entry"))? {
            Codec::H264 => avc::DecoderConfig::from_entry(entry).map(|config| Self {
                codec: Codec::H264,
                ten_bit: false,
                nal_length: config.nal_length,
                headers: config.parameter_sets,
            }),
            Codec::Hevc => hevc(entry).ok_or(Error::BadCodecHeader("HEVC decoder configuration")),
            Codec::Av1 => av1(entry).ok_or(Error::BadCodecHeader("AV1 decoder configuration")),
        }
    }

    pub fn codec(&self) -> Codec {
        self.codec
    }

    /// Ten bits a sample: what the recorder writes for Keep HDR, and only then.
    pub fn ten_bit(&self) -> bool {
        self.ten_bit
    }

    /// Appends one sample of the file as decoder input. `first` puts the headers before it.
    pub fn append_sample(&self, bytes: &[u8], first: bool, out: &mut Vec<u8>) -> Result<(), Error> {
        if self.codec == Codec::Av1 {
            // A key sample carries its own sequence header; two equal ones are not needed.
            let carries = |kind| av1::obus(bytes).iter().any(|obu| obu.kind == kind);
            if first && !carries(av1::OBU_SEQUENCE_HEADER) {
                out.extend_from_slice(&self.headers);
            }
            out.extend_from_slice(bytes);
            return Ok(());
        }
        if first {
            out.extend_from_slice(&self.headers);
        }
        let mut rest = bytes;
        while !rest.is_empty() {
            avc::append_nal(&mut rest, self.nal_length, out)
                .ok_or(Error::Malformed("invalid sample NAL length"))?;
        }
        Ok(())
    }
}

fn hevc(entry: &[u8]) -> Option<SampleFeed> {
    let data = child(entry.get(86..)?, b"hvcC").filter(|data| data.first() == Some(&1))?;
    let (&arrays, mut rest) = data.get(22..)?.split_first()?;
    let mut headers = Vec::new();
    for _ in 0..arrays {
        let (head, units) = rest.split_at_checked(3)?;
        rest = units;
        for _ in 0..u16::from_be_bytes([head[1], head[2]]) {
            avc::append_nal(&mut rest, 2, &mut headers)?;
        }
    }
    (!headers.is_empty()).then_some(SampleFeed {
        codec: Codec::Hevc,
        ten_bit: data[17] & 7 != 0,
        nal_length: usize::from(data[21] & 3) + 1,
        headers,
    })
}

fn av1(entry: &[u8]) -> Option<SampleFeed> {
    let data = child(entry.get(86..)?, b"av1C").filter(|data| data.first() == Some(&0x81))?;
    let headers = data.get(4..).filter(|obus| !obus.is_empty())?.to_vec();
    Some(SampleFeed {
        codec: Codec::Av1,
        ten_bit: data[2] & 0x60 != 0,
        nal_length: 0,
        headers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        fragment::Cutting,
        reader_frag::read_fragmented_index,
        test_support::{frames, record},
    };
    use std::io::Cursor;

    /// The samples of a recording go back to what the encoder gave, without its delimiters.
    #[test]
    fn every_codec_the_recorder_writes_is_read_back_as_decoder_input() {
        for (codec, ten) in [
            (Codec::H264, false),
            (Codec::Hevc, false),
            (Codec::Hevc, true),
            (Codec::Av1, false),
            (Codec::Av1, true),
        ] {
            let source = frames(codec, 6, 3, 60, ten);
            let (file, _, _) = record(codec, &source, false, Cutting::After(10_000_000));
            let movie = read_fragmented_index(&mut Cursor::new(&file))
                .unwrap()
                .movie;
            let track = movie.video().unwrap();
            let feed = SampleFeed::from_entry(&track.entry).unwrap();
            assert_eq!((feed.codec(), feed.ten_bit()), (codec, ten));
            assert_eq!(track.samples.len(), source.len());
            for (index, sample) in track.samples.iter().enumerate() {
                let bytes = &file[sample.offset as usize..][..sample.size as usize];
                let (mut plain, mut first) = (Vec::new(), Vec::new());
                feed.append_sample(bytes, false, &mut plain).unwrap();
                feed.append_sample(bytes, true, &mut first).unwrap();
                assert!(first.ends_with(&plain), "{codec:?} {index}");
                match codec {
                    Codec::Av1 => {
                        // Exactly one sequence header reaches a decoder that starts here.
                        let headers = av1::obus(&first)
                            .iter()
                            .filter(|obu| obu.kind == av1::OBU_SEQUENCE_HEADER)
                            .count();
                        assert_eq!(headers, 1, "{index}");
                        assert_eq!(plain, bytes);
                    }
                    Codec::H264 | Codec::Hevc => {
                        // The slices are the file's, each behind a start code.
                        let units = avc::nal_units(&plain);
                        assert_eq!(avc::length_prefixed(&units), bytes, "{codec:?} {index}");
                        assert_eq!(first[..first.len() - plain.len()], feed.headers);
                        assert!(avc::nal_units(&feed.headers).len() >= 2);
                    }
                }
            }
        }
    }

    #[test]
    fn unknown_and_damaged_entries_are_refused() {
        assert_eq!(SampleFeed::codec_of(b"\0\0\0\x08vp09"), None);
        assert_eq!(SampleFeed::codec_of(b"\0\0\0"), None);
        assert_eq!(SampleFeed::codec_of(b"\0\0\0\x08hev1"), Some(Codec::Hevc));
        assert!(SampleFeed::from_entry(b"\0\0\0\x08vp09").is_err());
        for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
            let source = frames(codec, 3, 3, 60, false);
            let (file, _, _) = record(codec, &source, false, Cutting::After(10_000_000));
            let entry = read_fragmented_index(&mut Cursor::new(&file))
                .unwrap()
                .movie
                .video()
                .unwrap()
                .entry
                .clone();
            // Cut anywhere, an entry is an error or a whole configuration, never a panic.
            for end in 0..entry.len() {
                let _ = SampleFeed::from_entry(&entry[..end]);
            }
            assert!(SampleFeed::from_entry(&entry[..90]).is_err(), "{codec:?}");
            let feed = SampleFeed::from_entry(&entry).unwrap();
            if codec != Codec::Av1 {
                let mut out = Vec::new();
                assert!(feed.append_sample(&[0, 0, 1], false, &mut out).is_err());
                assert!(
                    feed.append_sample(&[0, 0, 0, 9, 1], false, &mut out)
                        .is_err()
                );
            }
        }
    }
}
