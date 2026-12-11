//! SEI messages of H.264 and HEVC, as far as colour needs them.
//!
//! The alternative_transfer_characteristics message (payload type 147 in both codecs)
//! names the transfer function a decoder should prefer over the one in the VUI. A file
//! that states a transfer function must not carry one that says otherwise.

use crate::bits::unescape;

/// The payload type of alternative_transfer_characteristics.
const ALTERNATIVE_TRANSFER: u32 = 147;

/// Where each message's payload lies in an SEI RBSP, with its payload type. `None` unless
/// the RBSP reads whole: every type and size complete, every payload present, and nothing
/// after the last message but the trailing bits.
fn messages(rbsp: &[u8]) -> Option<Vec<(u32, std::ops::Range<usize>)>> {
    // A type or size is the sum of its bytes, each 0xFF meaning that another follows.
    fn number(rbsp: &[u8], at: &mut usize) -> Option<u32> {
        let mut value = 0u32;
        loop {
            let byte = *rbsp.get(*at)?;
            *at += 1;
            value = value.checked_add(u32::from(byte))?;
            if byte != 0xff {
                return Some(value);
            }
        }
    }
    let mut found = Vec::new();
    let mut at = 0;
    loop {
        let kind = number(rbsp, &mut at)?;
        let size = number(rbsp, &mut at)? as usize;
        let end = at.checked_add(size)?;
        if end > rbsp.len() {
            return None;
        }
        found.push((kind, at..end));
        at = end;
        // rbsp_trailing_bits: the messages are byte aligned, so it is this one byte.
        if rbsp[at..] == [0x80] {
            return Some(found);
        }
    }
}

/// The RBSP of an SEI NAL unit whose header is `header` bytes long. Zero bytes after the
/// trailing bits (Annex B padding of the last unit) are not part of it.
fn rbsp(nal: &[u8], header: usize) -> Option<Vec<u8>> {
    let body = nal.get(header..)?;
    let end = body.iter().rposition(|&byte| byte != 0)?;
    Some(unescape(&body[..=end]))
}

/// Every preferred transfer function an SEI NAL unit states, in order. `None` when the unit
/// cannot be read whole, so that what it states is unknown.
pub(crate) fn alternative_transfers(nal: &[u8], header: usize) -> Option<Vec<u8>> {
    let rbsp = rbsp(nal, header)?;
    messages(&rbsp)?
        .into_iter()
        .filter(|(kind, _)| *kind == ALTERNATIVE_TRANSFER)
        .map(|(_, payload)| match &rbsp[payload] {
            &[transfer] => Some(transfer),
            _ => None,
        })
        .collect()
}

/// The SEI RBSP of `nal` with every preferred transfer function set to `transfer`, and
/// whether there was one. Other messages are kept byte for byte. `None` when the unit
/// cannot be read whole.
pub(crate) fn with_alternative_transfer(
    nal: &[u8],
    header: usize,
    transfer: u8,
) -> Option<(Vec<u8>, bool)> {
    let mut rbsp = rbsp(nal, header)?;
    let mut present = false;
    for (kind, payload) in messages(&rbsp)? {
        if kind == ALTERNATIVE_TRANSFER {
            let [preferred] = &mut rbsp[payload] else {
                return None;
            };
            *preferred = transfer;
            present = true;
        }
    }
    Some((rbsp, present))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::sei_rbsp as sei;

    #[test]
    fn the_preferred_transfer_is_found_among_other_messages() {
        let long = [7u8; 300];
        let rbsp = sei(&[(5, &long), (147, &[18]), (1, &[1, 2]), (400, &[9])]);
        let nal = [&[0x06][..], &rbsp].concat();
        assert_eq!(alternative_transfers(&nal, 1), Some(vec![18]));
        // The same unit as the last of an access unit, with Annex B padding after it.
        let padded = [&nal[..], &[0, 0, 0]].concat();
        assert_eq!(alternative_transfers(&padded, 1), Some(vec![18]));
        // HEVC has the same messages behind a two-byte header.
        let hevc = [&[0x4e, 0x01][..], &rbsp].concat();
        assert_eq!(alternative_transfers(&hevc, 2), Some(vec![18]));
        // No such message is no statement.
        let plain = [&[0x06][..], &sei(&[(5, &long), (1, &[1])])].concat();
        assert_eq!(alternative_transfers(&plain, 1), Some(vec![]));
        assert_eq!(
            with_alternative_transfer(&plain, 1, 13),
            Some((plain[1..].to_vec(), false))
        );
        // Setting it changes that one byte and nothing else.
        let (changed, present) = with_alternative_transfer(&nal, 1, 13).unwrap();
        assert!(present);
        assert_eq!(
            changed,
            sei(&[(5, &long), (147, &[13]), (1, &[1, 2]), (400, &[9])])
        );
    }

    #[test]
    fn an_sei_that_cannot_be_read_whole_states_nothing_that_can_be_trusted() {
        let rbsp = sei(&[(1, &[1, 2]), (147, &[18])]);
        // Cut anywhere, the trailing bits missing, or bytes after them.
        for cut in 0..rbsp.len() {
            let nal = [&[0x06][..], &rbsp[..cut]].concat();
            assert_eq!(alternative_transfers(&nal, 1), None, "{cut}");
            assert_eq!(with_alternative_transfer(&nal, 1, 13), None, "{cut}");
        }
        let extra = [&[0x06][..], &rbsp, &[0x80]].concat();
        assert_eq!(alternative_transfers(&extra, 1), None);
        // A preferred transfer of any size but one byte.
        for payload in [&[][..], &[18, 0]] {
            let nal = [&[0x06][..], &sei(&[(147, payload)])].concat();
            assert_eq!(alternative_transfers(&nal, 1), None);
            assert_eq!(with_alternative_transfer(&nal, 1, 13), None);
        }
        assert_eq!(alternative_transfers(&[0x06], 1), None);
        assert_eq!(alternative_transfers(&[], 1), None);
    }
}
