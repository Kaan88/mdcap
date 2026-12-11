//! Bytes in and out: a growing buffer of big-endian fields whose boxes get their sizes when they
//! close, a reader of bit fields for codec headers, the removal of emulation-prevention bytes,
//! and LEB128 numbers for AV1.
//!
//! Deliberately not here: anything that knows what a box or a codec means.

/// A growing buffer of big-endian fields. Boxes are opened with [`Out::open`] and closed with
/// [`Out::close`], which writes the size that was left blank. Sizes are 32 bits: no box this
/// crate writes with it reaches 4 GiB (the media data box header is written by hand).
#[derive(Default)]
pub(crate) struct Out {
    pub buf: Vec<u8>,
}

impl Out {
    pub fn new() -> Out {
        Out { buf: Vec::new() }
    }
    pub fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    pub fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }
    pub fn u24(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_be_bytes()[1..]);
    }
    pub fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }
    pub fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }
    pub fn bytes(&mut self, v: &[u8]) {
        self.buf.extend_from_slice(v);
    }
    pub fn zeros(&mut self, n: usize) {
        self.buf.resize(self.buf.len() + n, 0);
    }
    /// Opens a box of the given type; the returned mark is given to [`Out::close`].
    pub fn open(&mut self, kind: &[u8; 4]) -> usize {
        let at = self.buf.len();
        self.u32(0);
        self.bytes(kind);
        at
    }
    /// Opens a full box: a box with a version byte and 24 bits of flags.
    pub fn open_full(&mut self, kind: &[u8; 4], version: u8, flags: u32) -> usize {
        let at = self.open(kind);
        self.u8(version);
        self.u24(flags);
        at
    }
    /// Closes the box opened at `at` by writing its size.
    pub fn close(&mut self, at: usize) {
        let size = (self.buf.len() - at) as u32;
        self.buf[at..at + 4].copy_from_slice(&size.to_be_bytes());
    }
    /// Overwrites four bytes at `at` with a big-endian value.
    pub fn patch_u32(&mut self, at: usize, v: u32) {
        self.buf[at..at + 4].copy_from_slice(&v.to_be_bytes());
    }
}

/// Reads bit fields, most significant bit first, from a byte slice. Every read past the end
/// gives `None`.
pub(crate) struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8]) -> Bits<'a> {
        Bits { data, pos: 0 }
    }
    pub fn position(&self) -> usize {
        self.pos
    }
    pub fn bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.pos / 8)?;
        let v = (byte >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        Some(v as u32)
    }
    pub fn flag(&mut self) -> Option<bool> {
        Some(self.bit()? == 1)
    }
    /// Reads `n` bits (at most 32) as an unsigned number.
    pub fn bits(&mut self, n: u32) -> Option<u32> {
        Some(self.bits64(n)? as u32)
    }
    /// Reads `n` bits (at most 64) as an unsigned number.
    pub fn bits64(&mut self, n: u32) -> Option<u64> {
        let mut v = 0u64;
        for _ in 0..n {
            v = (v << 1) | self.bit()? as u64;
        }
        Some(v)
    }
    pub fn skip(&mut self, n: usize) -> Option<()> {
        if self.pos + n > self.data.len() * 8 {
            return None;
        }
        self.pos += n;
        Some(())
    }
    /// Reads an unsigned Exp-Golomb number (`ue(v)` of H.264 and HEVC).
    pub fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let rest = self.bits(zeros)? as u64;
        Some(((1u64 << zeros) - 1 + rest) as u32)
    }
    /// Reads a signed Exp-Golomb number (`se(v)`).
    pub fn se(&mut self) -> Option<i32> {
        let k = self.ue()? as i64;
        Some(if k % 2 == 1 {
            ((k + 1) / 2) as i32
        } else {
            (-(k / 2)) as i32
        })
    }
    /// Common AVC/HEVC VUI prefix through video_signal_type.
    pub fn vui_colour(&mut self) -> Option<Option<crate::entry::Colour>> {
        if self.flag()? && self.bits(8)? == 255 {
            self.skip(32)?;
        }
        if self.flag()? {
            self.bit()?;
        }
        if !self.flag()? {
            return Some(None);
        }
        self.skip(3)?;
        let full_range = self.flag()?;
        let (primaries, transfer, matrix) = if self.flag()? {
            (
                self.bits(8)? as u16,
                self.bits(8)? as u16,
                self.bits(8)? as u16,
            )
        } else {
            (2, 2, 2)
        };
        Some(Some(crate::entry::Colour {
            primaries,
            transfer,
            matrix,
            full_range,
        }))
    }

    /// Reads AV1's `uvlc()`.
    pub fn uvlc(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros >= 32 {
                return None;
            }
        }
        Some(((1u64 << zeros) - 1 + self.bits(zeros)? as u64) as u32)
    }
}

/// Removes the emulation-prevention bytes of an H.264 or HEVC NAL unit: a `03` that follows two
/// zero bytes is dropped.
pub(crate) fn unescape(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

/// Reads an AV1 `leb128()` number from the front of `data`: the value and the bytes it took.
/// More than eight bytes, or a value past 32 bits, gives `None`.
pub(crate) fn leb128(data: &[u8]) -> Option<(u64, usize)> {
    let mut v = 0u64;
    for i in 0..8 {
        let b = *data.get(i)?;
        v |= ((b & 0x7f) as u64) << (7 * i);
        if b & 0x80 == 0 {
            return if v > u32::MAX as u64 {
                None
            } else {
                Some((v, i + 1))
            };
        }
    }
    None
}

/// Writes an AV1 `leb128()` number in the fewest bytes.
pub(crate) fn put_leb128(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_box_carries_its_own_size_and_type() {
        let mut o = Out::new();
        let a = o.open(b"free");
        o.u16(1);
        o.u24(2);
        o.u64(3);
        o.zeros(2);
        o.close(a);
        assert_eq!(&o.buf[0..8], &[0, 0, 0, 23, b'f', b'r', b'e', b'e']);
        let f = o.open_full(b"mvhd", 1, 0x020001);
        o.close(f);
        assert_eq!(
            &o.buf[23..35],
            &[0, 0, 0, 12, b'm', b'v', b'h', b'd', 1, 2, 0, 1]
        );
        o.patch_u32(0, 7);
        assert_eq!(&o.buf[0..4], &[0, 0, 0, 7]);
    }

    #[test]
    fn exp_golomb_numbers_read_as_the_spec_tables_list_them() {
        // 1, 010, 011, 00100, 00101 = 0, 1, 2, 3, 4 (ue); the same codes as se: 0, 1, -1, 2, -2.
        let data = [0b1010_0110, 0b0100_0010, 0b1000_0000];
        let mut b = Bits::new(&data);
        let ue: Vec<u32> = (0..5).map(|_| b.ue().unwrap()).collect();
        assert_eq!(ue, [0, 1, 2, 3, 4]);
        let mut b = Bits::new(&data);
        let se: Vec<i32> = (0..5).map(|_| b.se().unwrap()).collect();
        assert_eq!(se, [0, 1, -1, 2, -2]);
        let mut b = Bits::new(&data);
        assert_eq!(b.uvlc(), Some(0));
        assert_eq!(b.bits(3), Some(0b010));
        assert!(b.skip(100).is_none());
        assert!(Bits::new(&[0, 0, 0, 0, 0]).ue().is_none());
        assert!(Bits::new(&[]).flag().is_none());
    }

    #[test]
    fn emulation_prevention_bytes_are_dropped_and_nothing_else() {
        assert_eq!(
            unescape(&[0, 0, 3, 1, 0, 0, 3, 0, 3]),
            vec![0, 0, 1, 0, 0, 0, 3]
        );
        assert_eq!(unescape(&[3, 0, 3]), vec![3, 0, 3]);
        assert!(unescape(&[]).is_empty());
    }

    #[test]
    fn leb128_round_trips_and_refuses_overlong_input() {
        for v in [0u64, 1, 127, 128, 300, 16_383, 16_384, u32::MAX as u64] {
            let mut buf = Vec::new();
            put_leb128(&mut buf, v);
            assert_eq!(leb128(&buf), Some((v, buf.len())));
        }
        assert_eq!(leb128(&[0x80, 0x01]), Some((128, 2)));
        assert_eq!(leb128(&[0x80; 9]), None);
        assert_eq!(leb128(&[0x80]), None);
        assert_eq!(leb128(&[0xff, 0xff, 0xff, 0xff, 0x7f]), None);
    }
}
