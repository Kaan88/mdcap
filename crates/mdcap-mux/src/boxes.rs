//! Reading ISO BMFF boxes out of a byte slice: their type, where the payload starts, where the
//! box ends. A box that claims more bytes than there are ends the walk.
//!
//! Deliberately not here: the meaning of any box; that is in `scan`.

/// One box inside a slice: its four-character type and the ranges of the whole box and of its
/// payload (after the size, type and any 64-bit size), as indices into the slice walked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Bx {
    pub kind: [u8; 4],
    pub start: usize,
    pub body: usize,
    pub end: usize,
}

/// Reads the header of a box at the front of `data`: type, header length and total size.
/// A size of 0 means "to the end"; it is returned as `None` for the size. Fewer than eight
/// bytes, a size smaller than its header, gives `None` for the whole.
pub(crate) fn header(data: &[u8]) -> Option<([u8; 4], usize, Option<u64>)> {
    if data.len() < 8 {
        return None;
    }
    let size = u32::from_be_bytes(data[0..4].try_into().ok()?) as u64;
    let kind: [u8; 4] = data[4..8].try_into().ok()?;
    match size {
        0 => Some((kind, 8, None)),
        1 => {
            let large = u64::from_be_bytes(data.get(8..16)?.try_into().ok()?);
            if large < 16 {
                None
            } else {
                Some((kind, 16, Some(large)))
            }
        }
        s if s < 8 => None,
        s => Some((kind, 8, Some(s))),
    }
}

/// Lists the boxes that follow each other in `data`, stopping at the first that does not fit.
pub(crate) fn children(data: &[u8]) -> Vec<Bx> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < data.len() {
        let Some((kind, hdr, size)) = header(&data[pos..]) else {
            break;
        };
        let size = size.unwrap_or((data.len() - pos) as u64);
        if size > (data.len() - pos) as u64 {
            break;
        }
        let end = pos + size as usize;
        out.push(Bx {
            kind,
            start: pos,
            body: pos + hdr,
            end,
        });
        pos = end;
    }
    out
}

/// The payload of the first child of the given type, if there is one.
pub(crate) fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    children(data)
        .into_iter()
        .find(|b| &b.kind == kind)
        .map(|b| &data[b.body..b.end])
}

/// Big-endian readers over a slice that give `None` past the end.
pub(crate) fn be32(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(at..at + 4)?.try_into().ok()?))
}
pub(crate) fn be64(d: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(d.get(at..at + 8)?.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boxes_are_listed_until_one_does_not_fit() {
        let mut d = vec![0, 0, 0, 10, b'a', b'b', b'c', b'd', 1, 2];
        d.extend_from_slice(&[
            0, 0, 0, 1, b'b', b'i', b'g', b' ', 0, 0, 0, 0, 0, 0, 0, 17, 9,
        ]);
        d.extend_from_slice(&[0, 0, 0, 99, b'c', b'u', b't', b' ']);
        let c = children(&d);
        assert_eq!(c.len(), 2);
        assert_eq!(
            c[0],
            Bx {
                kind: *b"abcd",
                start: 0,
                body: 8,
                end: 10
            }
        );
        assert_eq!(
            c[1],
            Bx {
                kind: *b"big ",
                start: 10,
                body: 26,
                end: 27
            }
        );
        assert_eq!(child(&d, b"abcd"), Some(&[1u8, 2][..]));
        assert_eq!(child(&d, b"none"), None);
    }

    #[test]
    fn a_header_refuses_impossible_sizes_and_reads_size_zero_as_to_the_end() {
        assert!(header(&[0, 0, 0, 4, b'a', b'b', b'c', b'd']).is_none());
        assert!(header(&[0, 0, 0]).is_none());
        assert!(header(&[0, 0, 0, 1, b'a', b'b', b'c', b'd', 0, 0, 0, 0, 0, 0, 0, 3]).is_none());
        assert_eq!(
            header(&[0, 0, 0, 0, b'm', b'd', b'a', b't']),
            Some((*b"mdat", 8, None))
        );
        let tail = [0, 0, 0, 0, b'm', b'd', b'a', b't', 5, 5];
        assert_eq!(children(&tail)[0].end, 10);
    }

    #[test]
    fn big_endian_readers_stop_at_the_end() {
        let d = [1, 2, 3, 4, 5, 6, 7, 8];
        assert_eq!(be32(&d, 4), Some(0x05060708));
        assert_eq!(be64(&d, 0), Some(0x0102030405060708));
        assert_eq!(be32(&d, 5), None);
        assert_eq!(be64(&d, 1), None);
    }
}
