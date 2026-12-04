use std::io::{self, Write};

const CRC_TABLE: [u32; 256] = crc_table();
const BLOCK_SIZE: usize = 5 + u16::MAX as usize;

const fn crc_table() -> [u32; 256] {
    let mut table = [0; 256];
    let mut index = 0;
    while index < table.len() {
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            value = (value >> 1) ^ (0xedb88320 & (0u32.wrapping_sub(value & 1)));
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
}

fn chunk(out: &mut impl Write, kind: &[u8; 4], bytes: &[u8]) -> io::Result<()> {
    let mut crc = !0u32;
    for &byte in kind.iter().chain(bytes) {
        crc = CRC_TABLE[((crc as u8) ^ byte) as usize] ^ (crc >> 8);
    }
    out.write_all(&(bytes.len() as u32).to_be_bytes())?;
    out.write_all(kind)?;
    out.write_all(bytes)?;
    out.write_all(&(!crc).to_be_bytes())
}

pub fn write(out: &mut impl Write, width: u32, height: u32, rgb: &[u8]) -> io::Result<()> {
    let row_bytes = width as usize * 3;
    assert!(width > 0 && height > 0 && rgb.len() == row_bytes * height as usize);
    out.write_all(b"\x89PNG\r\n\x1a\n")?;
    let mut header = [0; 13];
    header[..4].copy_from_slice(&width.to_be_bytes());
    header[4..8].copy_from_slice(&height.to_be_bytes());
    header[8] = 8;
    header[9] = 2;
    chunk(out, b"IHDR", &header)?;
    chunk(out, b"sRGB", &[0])?;
    chunk(out, b"IDAT", &[0x78, 0x01])?;

    // One zlib stream spans all IDAT chunks. Each scanline uses filter 0.
    let mut block = Vec::with_capacity(BLOCK_SIZE);
    block.resize(5, 0);
    let (mut a, mut b) = (1u32, 0u32);
    for row in rgb.chunks_exact(row_bytes) {
        for byte in std::iter::once(0).chain(row.iter().copied()) {
            if block.len() == BLOCK_SIZE {
                stored_block(out, &mut block, false)?;
            }
            a = (a + u32::from(byte)) % 65521;
            b = (b + a) % 65521;
            block.push(byte);
        }
    }
    stored_block(out, &mut block, true)?;
    chunk(out, b"IDAT", &((b << 16) | a).to_be_bytes())?;
    chunk(out, b"IEND", &[])
}

fn stored_block(out: &mut impl Write, block: &mut Vec<u8>, last: bool) -> io::Result<()> {
    let size = (block.len() - 5) as u16;
    block[0] = u8::from(last);
    block[1..3].copy_from_slice(&size.to_le_bytes());
    block[3..5].copy_from_slice(&(!size).to_le_bytes());
    chunk(out, b"IDAT", block)?;
    block.truncate(5);
    Ok(())
}
