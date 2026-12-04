//! The registered clipboard format `PNG`: an ordinary PNG file, RGBA, 8 bits a channel, top-down,
//! straight alpha, saying that it is sRGB. Programs that paste a picture with transparency (the
//! browsers, Slack, Word, Explorer's own thumbnails) look for this format first, which is why the
//! design puts it before the two DIBs.
//!
//! The encoder is written by hand and stores the image uncompressed: filter 0 on every row, then
//! zlib with stored (uncompressed) deflate blocks at most 65535 bytes each, the CRC-32 of every
//! chunk and the Adler-32 of the stream. That is a valid PNG holding exactly the pixels it was
//! given — a few bytes larger than the raw picture, which is the placeholder the design calls for:
//! a compressing writer replaces this one behind the same signature, so the tests that read it back
//! are written as an independent reader rather than as a comparison with these bytes.
//!
//! The compressed stream is written as one `IDAT` and, when it is longer than
//! [`MAX_IDAT`] (one mebibyte), as more of them of that size each: the format asks a reader to join
//! them, and a reader that handles one chunk at a time copes with a megabyte far better than with
//! the whole picture.
//!
//! Deliberately not here: compression, palettes, grey, 16-bit channels, interlacing, an `iCCP`
//! profile (the `sRGB` chunk is the whole colour statement), `tEXt` metadata and a single `IDAT`
//! chunk.

use crate::pixels::Pixels;

/// The eight bytes every PNG file starts with.
const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// The colour type for red, green, blue and alpha, 8 bits each.
const COLOUR_TYPE_RGBA: u8 = 6;

/// The rendering intent written in the `sRGB` chunk: 0 is perceptual, the one for pictures.
const RENDERING_INTENT_PERCEPTUAL: u8 = 0;

/// The most bytes one stored deflate block may carry.
const MAX_STORED_BLOCK: usize = 65535;

/// The most bytes one `IDAT` chunk may carry: one mebibyte. The format allows up to 2^31 - 1, but
/// a reader may copy a chunk into memory as it arrives, and several streaming readers handle a
/// modest size better; a compressed stream is therefore handed over in pieces of at most this.
pub const MAX_IDAT: usize = 1 << 20;

/// The PNG file for `pixels`: a `PNG` clipboard format's bytes, ready to be put there as they are.
///
/// A picture with no pixels gives an empty vector: there is no PNG of nothing (the format's width
/// and height are at least one), and an empty format is better than a made-up pixel. A caller with
/// nothing to show should put no picture format on the clipboard at all.
pub fn png(pixels: &Pixels<'_>) -> Vec<u8> {
    if pixels.width == 0 || pixels.height == 0 {
        return Vec::new();
    }

    // The raw stream: a filter byte and the row's bytes, for every row from the top.
    let stride = pixels.stride();
    let mut raw = Vec::with_capacity((stride + 1) * pixels.height as usize);
    for row in pixels.rows() {
        raw.push(0); // filter type 0: the row as it is
        raw.extend_from_slice(row);
    }

    let mut out = Vec::with_capacity(raw.len() + raw.len() / MAX_STORED_BLOCK * 5 + 64);
    out.extend_from_slice(&SIGNATURE);

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&pixels.width.to_be_bytes());
    ihdr.extend_from_slice(&pixels.height.to_be_bytes());
    ihdr.extend_from_slice(&[8, COLOUR_TYPE_RGBA, 0, 0, 0]);
    write_chunk(&mut out, b"IHDR", &ihdr);

    write_chunk(&mut out, b"sRGB", &[RENDERING_INTENT_PERCEPTUAL]);

    let mut stream = Vec::with_capacity(raw.len() + raw.len() / MAX_STORED_BLOCK * 5 + 6);
    stream.extend_from_slice(&[0x78, 0x01]); // zlib header: deflate, 32K window, fastest
    deflate_stored(&raw, &mut stream);
    stream.extend_from_slice(&adler32(&raw).to_be_bytes());
    for piece in stream.chunks(MAX_IDAT) {
        write_chunk(&mut out, b"IDAT", piece);
    }

    write_chunk(&mut out, b"IEND", &[]);
    out
}

/// One chunk: its length, its four-byte type, its data and the CRC-32 of the type and the data.
fn write_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = crc32_update(0xFFFF_FFFF, kind);
    crc = crc32_update(crc, data);
    out.extend_from_slice(&(crc ^ 0xFFFF_FFFF).to_be_bytes());
}

/// The deflate stream of stored blocks: a three-bit header that says "stored", the length and its
/// complement as 16-bit little-endian numbers, then the bytes. The last block sets the final bit.
/// An empty input still gets one empty final block, which is what zlib requires.
fn deflate_stored(raw: &[u8], out: &mut Vec<u8>) {
    if raw.is_empty() {
        out.extend_from_slice(&[0x01, 0x00, 0x00, 0xFF, 0xFF]);
        return;
    }
    let mut rest = raw;
    while !rest.is_empty() {
        let take = rest.len().min(MAX_STORED_BLOCK);
        let final_block = take == rest.len();
        let length = take as u16;
        out.push(u8::from(final_block)); // BFINAL in bit 0, BTYPE 00 in bits 1 and 2
        out.extend_from_slice(&length.to_le_bytes());
        out.extend_from_slice(&(!length).to_le_bytes());
        out.extend_from_slice(&rest[..take]);
        rest = &rest[take..];
    }
}

/// The running CRC-32 after `bytes`, so that a chunk's type and data can be fed in as two pieces.
fn crc32_update(mut crc: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        crc = CRC_TABLE[((crc ^ u32::from(byte)) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc
}

/// The 256-entry table of the CRC-32, built once at compile time.
const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut n = 0;
    while n < 256 {
        let mut crc = n as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 == 1 {
                0xEDB8_8320 ^ (crc >> 1)
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[n] = crc;
        n += 1;
    }
    table
};

/// The Adler-32 of a byte slice: the zlib checksum on everything the deflate stream carries.
fn adler32(bytes: &[u8]) -> u32 {
    const MODULUS: u32 = 65521;
    // 5552 is the longest run that cannot overflow a 32-bit sum, so the modulus is applied rarely.
    let (mut low, mut high) = (1u32, 0u32);
    for piece in bytes.chunks(5552) {
        for &byte in piece {
            low += u32::from(byte);
            high += low;
        }
        low %= MODULUS;
        high %= MODULUS;
    }
    (high << 16) | low
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The CRC-32 of a byte slice, as the PNG format uses it (the reflected polynomial
    /// `0xEDB88320`), on top of the module's running version.
    fn crc32(bytes: &[u8]) -> u32 {
        crc32_update(0xFFFF_FFFF, bytes) ^ 0xFFFF_FFFF
    }

    /// The CRC-32 computed bit by bit, without the table, as a second opinion.
    fn crc32_plain(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    0xEDB8_8320 ^ (crc >> 1)
                } else {
                    crc >> 1
                };
            }
        }
        crc ^ 0xFFFF_FFFF
    }

    /// The Adler-32 the slow, obvious way: a sum of a sum, reduced after every byte.
    fn adler32_plain(bytes: &[u8]) -> u32 {
        let (mut low, mut high) = (1u32, 0u32);
        for &byte in bytes {
            low = (low + u32::from(byte)) % 65521;
            high = (high + low) % 65521;
        }
        (high << 16) | low
    }

    /// What the reader below found in a PNG.
    struct Decoded {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        chunks: Vec<String>,
        stored_blocks: usize,
        idat_chunks: usize,
        had_iend: bool,
    }

    /// Reads a PNG back: checks the signature, every chunk's CRC, the zlib header, the stored
    /// blocks (with their lengths and complements), the Adler-32, the filter bytes and the row
    /// lengths. Panics with a plain sentence at the first thing that is wrong.
    fn read_png(bytes: &[u8]) -> Decoded {
        assert_eq!(&bytes[..8], &SIGNATURE, "signature");
        let mut at = 8;
        let mut chunks = Vec::new();
        let mut stream = Vec::new();
        let mut size: Option<(u32, u32)> = None;
        let mut depth: Option<u8> = None;
        let mut colour_type: Option<u8> = None;
        let mut had_srgb = false;
        let mut idat_chunks = 0;
        let mut had_iend = false;
        while at < bytes.len() {
            let len = u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
                as usize;
            let kind = [bytes[at + 4], bytes[at + 5], bytes[at + 6], bytes[at + 7]];
            let data = &bytes[at + 8..at + 8 + len];
            let crc = u32::from_be_bytes([
                bytes[at + 8 + len],
                bytes[at + 9 + len],
                bytes[at + 10 + len],
                bytes[at + 11 + len],
            ]);
            let mut checked = kind.to_vec();
            checked.extend_from_slice(data);
            assert_eq!(crc, crc32_plain(&checked), "CRC of {}", kind_name(&kind));
            match &kind {
                b"IHDR" => {
                    size = Some((
                        u32::from_be_bytes([data[0], data[1], data[2], data[3]]),
                        u32::from_be_bytes([data[4], data[5], data[6], data[7]]),
                    ));
                    depth = Some(data[8]);
                    colour_type = Some(data[9]);
                    assert_eq!(data[10..], [0, 0, 0], "compression, filter, interlace");
                }
                b"sRGB" => {
                    assert!(stream.is_empty(), "the sRGB chunk comes before the pixels");
                    had_srgb = true;
                }
                b"IDAT" => {
                    assert!(
                        len <= MAX_IDAT,
                        "an IDAT chunk of {len} bytes is larger than the megabyte allowed"
                    );
                    idat_chunks += 1;
                    stream.extend_from_slice(data);
                }
                b"IEND" => {
                    assert!(data.is_empty(), "IEND carries nothing");
                    had_iend = true;
                }
                _ => panic!("unexpected chunk {}", kind_name(&kind)),
            }
            chunks.push(kind_name(&kind));
            at += 12 + len;
        }
        assert_eq!(at, bytes.len(), "chunks cover the file exactly");
        assert_eq!(depth, Some(8), "bit depth");
        assert_eq!(colour_type, Some(COLOUR_TYPE_RGBA), "colour type");
        assert!(had_srgb, "an sRGB chunk is written");
        assert!(had_iend, "an IEND chunk is written");
        let (width, height) = size.expect("an IHDR chunk");

        // The zlib header, then the stored blocks.
        assert_eq!(stream[0], 0x78, "deflate, 32K window");
        let header = (u32::from(stream[0]) << 8) | u32::from(stream[1]);
        assert_eq!(header % 31, 0, "the zlib header checksum");
        let mut at = 2;
        let mut raw = Vec::new();
        let mut stored_blocks = 0;
        loop {
            let head = stream[at];
            at += 1;
            assert_eq!(head & 0b110, 0, "stored blocks only");
            let final_block = head & 1 == 1;
            let len = u16::from_le_bytes([stream[at], stream[at + 1]]);
            let complement = u16::from_le_bytes([stream[at + 2], stream[at + 3]]);
            at += 4;
            assert_eq!(complement, !len, "a stored block's length complement");
            assert!(
                len as usize <= MAX_STORED_BLOCK,
                "no block is longer than 65535"
            );
            raw.extend_from_slice(&stream[at..at + len as usize]);
            at += len as usize;
            stored_blocks += 1;
            if final_block {
                break;
            }
        }
        let adler =
            u32::from_be_bytes([stream[at], stream[at + 1], stream[at + 2], stream[at + 3]]);
        assert_eq!(adler, adler32_plain(&raw), "the stream's Adler-32");
        assert_eq!(at + 4, stream.len(), "nothing follows the Adler-32");

        // Unfilter: every row is a filter byte and the pixels.
        let stride = width as usize * 4;
        assert_eq!(raw.len(), (stride + 1) * height as usize, "the raw size");
        let mut rgba = Vec::with_capacity(stride * height as usize);
        for row in raw.chunks(stride + 1) {
            assert_eq!(row[0], 0, "filter type 0");
            rgba.extend_from_slice(&row[1..]);
        }
        Decoded {
            width,
            height,
            rgba,
            chunks,
            stored_blocks,
            idat_chunks,
            had_iend,
        }
    }

    fn kind_name(kind: &[u8; 4]) -> String {
        String::from_utf8_lossy(kind).into_owned()
    }

    /// A picture whose every pixel is different, so a misplaced row or channel shows.
    fn many_pixels(width: u32, height: u32) -> Vec<u8> {
        (0..width * height)
            .flat_map(|i| {
                [
                    (i % 251) as u8,
                    (i % 241) as u8,
                    (i % 239) as u8,
                    (255 - (i % 7) * 8) as u8,
                ]
            })
            .collect()
    }

    #[test]
    fn the_picture_comes_back_out_of_a_png_with_every_check_passing() {
        let rgba = many_pixels(3, 2);
        let picture = Pixels::new(3, 2, &rgba).unwrap();
        let decoded = read_png(&png(&picture));
        assert_eq!((decoded.width, decoded.height), (3, 2));
        assert_eq!(decoded.rgba, rgba, "top-down RGBA, straight alpha");
        assert!(decoded.had_iend);
        assert_eq!(
            decoded.chunks,
            ["IHDR", "sRGB", "IDAT", "IEND"],
            "the sRGB chunk comes before the pixels"
        );
    }

    #[test]
    fn a_compressed_stream_too_big_for_one_chunk_is_split_into_several_idats() {
        // 512 x 1024 is about two megabytes of stream, so three IDAT chunks of at most one each.
        let rgba = many_pixels(512, 1024);
        let decoded = read_png(&png(&Pixels::new(512, 1024, &rgba).unwrap()));
        assert_eq!((decoded.width, decoded.height), (512, 1024));
        assert_eq!(
            decoded.rgba, rgba,
            "the joined chunks are the whole picture"
        );
        assert_eq!(decoded.idat_chunks, 3, "two whole chunks and the rest");
        assert_eq!(
            decoded.chunks.iter().filter(|c| *c == "IDAT").count(),
            3,
            "and nothing else was written between them"
        );
    }

    #[test]
    fn a_picture_too_big_for_one_stored_block_is_split_at_65535_bytes() {
        // 256 x 128 is 128 rows of 1025 bytes, so three stored blocks.
        let rgba = many_pixels(256, 128);
        let decoded = read_png(&png(&Pixels::new(256, 128, &rgba).unwrap()));
        assert_eq!((decoded.width, decoded.height), (256, 128));
        assert_eq!(decoded.rgba, rgba);
        assert_eq!(decoded.stored_blocks, 3, "one block each 65535 bytes");
        assert_eq!(decoded.idat_chunks, 1, "the stream still fits in one IDAT");
        assert!(decoded.rgba.len() > 2 * MAX_STORED_BLOCK);
    }

    #[test]
    fn one_pixel_is_a_whole_png() {
        let rgba = [1u8, 2, 3, 4];
        let decoded = read_png(&png(&Pixels::new(1, 1, &rgba).unwrap()));
        assert_eq!((decoded.width, decoded.height), (1, 1));
        assert_eq!(decoded.rgba, rgba);
        assert_eq!(decoded.stored_blocks, 1);
    }

    #[test]
    fn a_picture_with_no_pixels_gives_no_png() {
        assert!(png(&Pixels::new(0, 0, &[]).unwrap()).is_empty());
        assert!(png(&Pixels::new(0, 4, &[]).unwrap()).is_empty());
        assert!(png(&Pixels::new(4, 0, &[]).unwrap()).is_empty());
    }

    #[test]
    #[should_panic(expected = "CRC of IDAT")]
    fn a_damaged_pixel_byte_is_caught_by_the_idat_crc() {
        let good = png(&Pixels::new(8, 4, &many_pixels(8, 4)).unwrap());
        let mut bad = good.clone();
        // The last byte of the IDAT data: the twelve bytes of IEND and the IDAT's four-byte CRC
        // follow it.
        let at = bad.len() - 17;
        bad[at] ^= 0xFF;
        read_png(&bad);
    }

    #[test]
    #[should_panic(expected = "CRC of IHDR")]
    fn a_damaged_header_field_is_caught_by_its_own_crc() {
        let good = png(&Pixels::new(8, 4, &many_pixels(8, 4)).unwrap());
        let mut bad = good.clone();
        bad[16] ^= 0x01; // the first byte of the IHDR width
        read_png(&bad);
    }

    #[test]
    fn the_checksums_agree_with_their_plain_versions() {
        let bytes: Vec<u8> = (0..1000u32).map(|i| (i * 37 % 256) as u8).collect();
        assert_eq!(crc32(&bytes), crc32_plain(&bytes));
        assert_eq!(adler32(&bytes), adler32_plain(&bytes));
        assert_eq!(crc32(b""), 0);
        assert_eq!(adler32(b""), 1);
        // The well-known check value for "123456789".
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(adler32(b"123456789"), 0x091E_01DE);
        // Long enough to cross the 5552-byte reduction in the fast version.
        let long: Vec<u8> = (0..20_000u32).map(|i| (i % 253) as u8).collect();
        assert_eq!(adler32(&long), adler32_plain(&long));
        assert_eq!(crc32(&long), crc32_plain(&long));
    }

    #[test]
    fn a_stored_block_says_its_length_and_ends_only_when_it_is_last() {
        let mut out = Vec::new();
        deflate_stored(b"0123456789", &mut out);
        assert_eq!(out[0], 0x01, "one block, final");
        assert_eq!(u16::from_le_bytes([out[1], out[2]]), 10);
        assert_eq!(&out[5..], b"0123456789");
        let mut empty = Vec::new();
        deflate_stored(b"", &mut empty);
        assert_eq!(empty, [0x01, 0x00, 0x00, 0xFF, 0xFF]);
        // Two blocks: the first not final, carrying the whole limit.
        let raw = vec![7u8; MAX_STORED_BLOCK + 1];
        let mut split = Vec::new();
        deflate_stored(&raw, &mut split);
        assert_eq!(split[0], 0x00, "the first block is not the last");
        assert_eq!(u16::from_le_bytes([split[1], split[2]]), 0xFFFF);
        assert_eq!(
            split[5 + MAX_STORED_BLOCK],
            0x01,
            "the second block is the last"
        );
        assert_eq!(split.len(), MAX_STORED_BLOCK + 5 + 5 + 1);
    }
}
