//! A one-shot codec request and reply over inherited pipes. The request names a read-only
//! section handle duplicated into the worker. Each frame starts with a little-endian u32
//! duration in milliseconds followed by tightly packed, straight, sRGB RGBA8.

use std::io::{self, Read, Write};

pub const MAX_DIMENSION: u32 = 16_383;
pub const MAX_FRAME_BYTES: u32 = 128 * 1024 * 1024;
pub const MAX_INPUT_BYTES: u32 = 256 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: u32 = 128 * 1024 * 1024;
pub const MAX_FRAMES: u32 = 1_200;
pub const MAX_ANIMATION_MS: u32 = 120_000;

const MAGIC: [u8; 4] = *b"MC\x01\0";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    WebP,
    Avif,
    JpegXl,
    AnimatedWebP,
}

#[derive(Debug, Clone, Copy)]
pub struct Request {
    pub codec: Codec,
    pub quality: u8,
    pub lossless: bool,
    pub width: u32,
    pub height: u32,
    pub frames: u32,
    pub max_output: u32,
    pub section: u64,
}

pub fn rgba_len(width: u32, height: u32) -> Option<u32> {
    if !(1..=MAX_DIMENSION).contains(&width) || !(1..=MAX_DIMENSION).contains(&height) {
        return None;
    }
    let bytes = width * height * 4;
    (bytes <= MAX_FRAME_BYTES).then_some(bytes)
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid codec frame")
}

impl Request {
    pub fn input_len(&self) -> io::Result<usize> {
        let frame = rgba_len(self.width, self.height).ok_or_else(invalid)? + 4;
        let bytes = frame.checked_mul(self.frames).ok_or_else(invalid)?;
        if !(1..=100).contains(&self.quality)
            || !(1..=MAX_FRAMES).contains(&self.frames)
            || (self.codec != Codec::AnimatedWebP && self.frames != 1)
            || (self.codec == Codec::Avif && self.lossless)
            || !(1..=MAX_OUTPUT_BYTES).contains(&self.max_output)
            || bytes > MAX_INPUT_BYTES
            || self.section == 0
        {
            return Err(invalid());
        }
        Ok(bytes as usize)
    }

    pub fn write(self, mut out: impl Write) -> io::Result<()> {
        self.input_len()?;
        let mut header = [0; 32];
        header[..4].copy_from_slice(&MAGIC);
        header[4] = match self.codec {
            Codec::WebP => 1,
            Codec::Avif => 2,
            Codec::JpegXl => 3,
            Codec::AnimatedWebP => 4,
        };
        header[5] = self.quality;
        header[6] = u8::from(self.lossless);
        for (field, value) in header[8..24].as_chunks_mut::<4>().0.iter_mut().zip([
            self.width,
            self.height,
            self.frames,
            self.max_output,
        ]) {
            field.copy_from_slice(&value.to_le_bytes());
        }
        header[24..].copy_from_slice(&self.section.to_le_bytes());
        out.write_all(&header)
    }

    pub fn read(mut input: impl Read) -> io::Result<Self> {
        let mut header = [0; 32];
        input.read_exact(&mut header)?;
        if header[..4] != MAGIC || header[6] > 1 || header[7] != 0 {
            return Err(invalid());
        }
        let request = Self {
            codec: match header[4] {
                1 => Codec::WebP,
                2 => Codec::Avif,
                3 => Codec::JpegXl,
                4 => Codec::AnimatedWebP,
                _ => return Err(invalid()),
            },
            quality: header[5],
            lossless: header[6] == 1,
            width: word(&header[8..12]),
            height: word(&header[12..16]),
            frames: word(&header[16..20]),
            max_output: word(&header[20..24]),
            section: u64::from_le_bytes(header[24..].try_into().unwrap()),
        };
        request.input_len()?;
        Ok(request)
    }
}

fn word(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes.try_into().unwrap())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    InvalidInput,
    Encoding,
    SizeLimit,
}

pub fn write_reply(mut out: impl Write, result: Result<&[u8], Failure>) -> io::Result<()> {
    let (status, bytes) = match result {
        Ok(bytes) if !bytes.is_empty() && bytes.len() <= MAX_OUTPUT_BYTES as usize => (0, bytes),
        Ok(_) => return Err(invalid()),
        Err(Failure::InvalidInput) => (1, &[][..]),
        Err(Failure::Encoding) => (2, &[][..]),
        Err(Failure::SizeLimit) => (3, &[][..]),
    };
    let mut header = [0; 9];
    header[..4].copy_from_slice(&MAGIC);
    header[4] = status;
    header[5..].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.write_all(&header)?;
    out.write_all(bytes)?;
    out.flush()
}

pub fn read_reply(mut input: impl Read, max: u32) -> io::Result<Result<Vec<u8>, Failure>> {
    let mut header = [0; 9];
    input.read_exact(&mut header)?;
    let len = word(&header[5..]);
    if header[..4] != MAGIC || len > max.min(MAX_OUTPUT_BYTES) {
        return Err(invalid());
    }
    match (header[4], len) {
        (1, 0) => Ok(Err(Failure::InvalidInput)),
        (2, 0) => Ok(Err(Failure::Encoding)),
        (3, 0) => Ok(Err(Failure::SizeLimit)),
        (0, 1..) => {
            let mut bytes = vec![0; len as usize];
            input.read_exact(&mut bytes)?;
            Ok(Ok(bytes))
        }
        _ => Err(invalid()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_rejects_version_reserved_bits_and_oversized_sections() {
        let request = Request {
            codec: Codec::AnimatedWebP,
            quality: 85,
            lossless: false,
            width: 1920,
            height: 1080,
            frames: 24,
            max_output: 400,
            section: 12,
        };
        let mut header = Vec::new();
        request.write(&mut header).unwrap();
        assert_eq!(
            Request::read(&header[..]).unwrap().input_len().unwrap(),
            (1920 * 1080 * 4 + 4) * 24
        );
        for offset in [2, 7, 10, 18] {
            let mut bad = header.clone();
            bad[offset] = 255;
            assert!(Request::read(&bad[..]).is_err());
        }
    }

    #[test]
    fn reply_checks_length_before_allocating() {
        let mut reply = Vec::new();
        write_reply(&mut reply, Ok(&[1, 2, 3])).unwrap();
        assert!(read_reply(&reply[..], 2).is_err());
        assert!(read_reply(&reply[..10], 3).is_err());
        assert_eq!(read_reply(&reply[..], 3).unwrap(), Ok(vec![1, 2, 3]));
    }

    #[test]
    fn avif_request_cannot_enable_lossless_on_the_wire() {
        let request = Request {
            codec: Codec::Avif,
            quality: 85,
            lossless: false,
            width: 65,
            height: 49,
            frames: 1,
            max_output: 4096,
            section: 12,
        };
        let mut header = Vec::new();
        request.write(&mut header).unwrap();
        header[6] = 1;
        assert!(Request::read(&header[..]).is_err());
        assert!(
            Request {
                lossless: true,
                ..request
            }
            .write(Vec::new())
            .is_err()
        );
    }
}
