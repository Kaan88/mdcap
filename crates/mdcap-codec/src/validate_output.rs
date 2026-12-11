//! Cheap structural checks at the publication boundary. Full bitstream decoding belongs in tests.

use std::io;

use mdcap_proto::codec::{Codec, Request};

pub(super) fn check(request: Request, bytes: &[u8]) -> io::Result<()> {
    let valid = match request.codec {
        Codec::WebP | Codec::AnimatedWebP => webp(request, bytes),
        Codec::Avif => avif(bytes),
        Codec::JpegXl => jxl(bytes),
    };
    valid.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid codec output"))
}

fn le24(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0])
}

fn riff_chunk<'a>(rest: &mut &'a [u8]) -> Option<(&'a [u8; 4], &'a [u8])> {
    let (header, body) = rest.split_at_checked(8)?;
    let len = u32::from_le_bytes(header[4..].try_into().ok()?) as usize;
    let (padded, next) = body.split_at_checked(len.checked_add(len % 2)?)?;
    if !len.is_multiple_of(2) && padded[len] != 0 {
        return None;
    }
    *rest = next;
    Some((header[..4].try_into().ok()?, &padded[..len]))
}

fn webp(request: Request, bytes: &[u8]) -> Option<()> {
    let (header, mut rest) = bytes.split_at_checked(12)?;
    if &header[..4] != b"RIFF"
        || &header[8..] != b"WEBP"
        || u32::from_le_bytes(header[4..8].try_into().ok()?) as usize != bytes.len() - 8
    {
        return None;
    }
    let dimensions = (request.width, request.height);
    let animated = request.codec == Codec::AnimatedWebP;
    let mut extended = false;
    let mut loop_header = false;
    let mut count = 0;
    let mut alpha = false;
    while !rest.is_empty() {
        let first = rest.len() == bytes.len() - 12;
        let (tag, payload) = riff_chunk(&mut rest)?;
        match tag {
            b"VP8X" if first && payload.len() == 10 => {
                extended = true;
                if ((payload[0] & 2) != 0) != animated
                    || (le24(&payload[4..7]) + 1, le24(&payload[7..]) + 1) != dimensions
                {
                    return None;
                }
            }
            b"ANIM" if extended && animated && !loop_header && payload.len() == 6 => {
                loop_header = true;
            }
            b"ANMF" if loop_header && count < request.frames => {
                let (frame, chunks) = payload.split_at_checked(16)?;
                if frame[..6] != [0; 6]
                    || (le24(&frame[6..9]) + 1, le24(&frame[9..12]) + 1) != dimensions
                    || le24(&frame[12..15]) < 11
                {
                    return None;
                }
                webp_frame(chunks, dimensions)?;
                count += 1;
            }
            b"ALPH" if !animated && extended && count == 0 && !alpha && !payload.is_empty() => {
                alpha = true;
            }
            b"VP8 " | b"VP8L" if !animated && count == 0 && (!alpha || tag == b"VP8 ") => {
                if webp_dimensions(tag, payload)? != dimensions {
                    return None;
                }
                count += 1;
            }
            _ => return None,
        }
    }
    (count == request.frames).then_some(())
}

fn webp_frame(mut chunks: &[u8], dimensions: (u32, u32)) -> Option<()> {
    let (mut tag, mut payload) = riff_chunk(&mut chunks)?;
    if tag == b"ALPH" {
        if payload.is_empty() {
            return None;
        }
        (tag, payload) = riff_chunk(&mut chunks)?;
        if tag != b"VP8 " {
            return None;
        }
    }
    (chunks.is_empty() && webp_dimensions(tag, payload)? == dimensions).then_some(())
}

fn webp_dimensions(tag: &[u8; 4], bytes: &[u8]) -> Option<(u32, u32)> {
    match tag {
        b"VP8L" if bytes.len() > 5 && bytes[0] == 0x2f => {
            let bits = u32::from_le_bytes(bytes[1..5].try_into().ok()?);
            (bits >> 29 == 0).then_some(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1))
        }
        b"VP8 " if bytes.len() > 10 && bytes[0] & 1 == 0 && bytes[3..6] == [0x9d, 0x01, 0x2a] => {
            let width = u16::from_le_bytes(bytes[6..8].try_into().ok()?) & 0x3fff;
            let height = u16::from_le_bytes(bytes[8..10].try_into().ok()?) & 0x3fff;
            Some((u32::from(width), u32::from(height)))
        }
        _ => None,
    }
}

fn box_next<'a>(rest: &mut &'a [u8]) -> Option<(&'a [u8; 4], &'a [u8])> {
    let (header, body) = rest.split_at_checked(8)?;
    let size = u32::from_be_bytes(header[..4].try_into().ok()?);
    let (header_len, total) = match size {
        0 => (8, rest.len()),
        1 => (
            16,
            usize::try_from(u64::from_be_bytes(body.get(..8)?.try_into().ok()?)).ok()?,
        ),
        _ => (8, size as usize),
    };
    let (whole, next) = rest.split_at_checked(total)?;
    *rest = next;
    Some((header[4..].try_into().ok()?, whole.get(header_len..)?))
}

fn avif(mut bytes: &[u8]) -> Option<()> {
    let (tag, brand) = box_next(&mut bytes)?;
    let (compatible, extra) = brand.get(8..)?.as_chunks::<4>();
    if tag != b"ftyp"
        || !extra.is_empty()
        || (&brand[..4] != b"avif" && !compatible.contains(b"avif"))
    {
        return None;
    }
    let mut metadata = false;
    let mut data = false;
    while !bytes.is_empty() {
        let (tag, payload) = box_next(&mut bytes)?;
        match tag {
            b"meta" if !metadata && payload.get(..4)? == [0; 4] => {
                let mut items = &payload[4..];
                let mut present = 0;
                while !items.is_empty() {
                    let (tag, content) = box_next(&mut items)?;
                    if !content.is_empty() {
                        present |= match tag {
                            b"pitm" => 1,
                            b"iloc" => 2,
                            b"iinf" => 4,
                            b"iprp" => 8,
                            _ => 0,
                        };
                        data |= tag == b"idat";
                    }
                }
                metadata = present == 15;
            }
            b"mdat" => data |= !payload.is_empty(),
            _ => {}
        }
    }
    (metadata && data).then_some(())
}

fn jxl(mut bytes: &[u8]) -> Option<()> {
    fn codestream(bytes: &[u8]) -> bool {
        bytes.len() > 3 && bytes.starts_with(&[0xff, 0x0a])
    }
    if codestream(bytes) {
        return Some(());
    }
    let (tag, payload) = box_next(&mut bytes)?;
    if tag != b"JXL " || payload != [0x0d, 0x0a, 0x87, 0x0a] {
        return None;
    }
    let (tag, payload) = box_next(&mut bytes)?;
    if tag != b"ftyp"
        || payload.len() < 12
        || &payload[..4] != b"jxl "
        || !payload.len().is_multiple_of(4)
    {
        return None;
    }
    let mut index = 0;
    let mut complete = false;
    while !bytes.is_empty() {
        let (tag, payload) = box_next(&mut bytes)?;
        match tag {
            b"jxlc" if index == 0 && !complete => complete = codestream(payload),
            b"jxlp" if !complete => {
                let (number, part) = payload.split_at_checked(4)?;
                let number = u32::from_be_bytes(number.try_into().ok()?);
                if number & 0x7fff_ffff != index
                    || part.is_empty()
                    || (index == 0 && !part.starts_with(&[0xff, 0x0a]))
                {
                    return None;
                }
                index += 1;
                complete = number & 0x8000_0000 != 0;
            }
            b"jxlc" | b"jxlp" => return None,
            _ => {}
        }
    }
    complete.then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_short_payloads_and_out_of_range_container_lengths() {
        assert!(
            webp(
                Request {
                    codec: Codec::WebP,
                    quality: 85,
                    lossless: false,
                    width: 1,
                    height: 1,
                    frames: 1,
                    max_output: 128,
                    section: 1,
                },
                b"WEB"
            )
            .is_none()
        );
        assert!(avif(b"\0\0\0\x14ftypavif\0\0\0\0avif\0\0\0\x20meta").is_none());
        assert!(
            jxl(b"\0\0\0\x0cJXL \r\n\x87\n\0\0\0\x14ftypjxl \0\0\0\0jxl \0\0\0\x40jxlc\xff\x0a")
                .is_none()
        );
        assert!(jxl(&[0xff, 0x0a, 0]).is_none());
    }
}
