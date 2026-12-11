//! Properties of the still-image AVIFs emitted by ravif/avif-serialize.
//!
//! AV1 data is resolved independently by avif-parse. This parser follows the
//! property associations for those same items before the decoder checks av1C.

use crate::validate_output::box_next;

#[derive(Clone, Copy)]
pub(super) struct Item {
    pub dimensions: (u32, u32),
    pub config: [u8; 4],
    pub depth: u8,
}

fn unique<'a>(mut boxes: &'a [u8], name: &[u8; 4]) -> Option<&'a [u8]> {
    let mut found = None;
    while !boxes.is_empty() {
        let (tag, payload) = box_next(&mut boxes)?;
        if tag == name && found.replace(payload).is_some() {
            return None;
        }
    }
    found
}

pub(super) fn items(bytes: &[u8], transparent: bool) -> Option<(Item, Option<Item>)> {
    let meta = unique(bytes, b"meta")?.strip_prefix(&[0; 4])?;
    // This writer uses version-zero full boxes and 16-bit item IDs.
    let primary = u16::from_be_bytes(
        unique(meta, b"pitm")?
            .strip_prefix(&[0; 4])?
            .try_into()
            .ok()?,
    );
    let alpha = if transparent {
        Some(alpha_id(
            unique(meta, b"iref")?.strip_prefix(&[0; 4])?,
            primary,
        )?)
    } else {
        None
    };

    let iprp = unique(meta, b"iprp")?;
    let properties = unique(iprp, b"ipco")?;
    let mut entries = unique(iprp, b"ipma")?.strip_prefix(&[0; 4])?;
    let count = u32::from_be_bytes(entries.split_off(..4)?.try_into().ok()?);
    if count != if transparent { 2 } else { 1 } {
        return None;
    }
    let mut main_item = None;
    let mut alpha_item = None;
    for _ in 0..count {
        let id = u16::from_be_bytes(entries.split_off(..2)?.try_into().ok()?);
        let count = usize::from(entries.split_off(..1)?[0]);
        let associations = entries.split_off(..count)?;
        if id == primary && main_item.is_none() {
            main_item = Some(item(properties, associations, false)?);
        } else if Some(id) == alpha && alpha_item.is_none() {
            alpha_item = Some(item(properties, associations, true)?);
        } else {
            return None;
        }
    }
    entries.is_empty().then_some((main_item?, alpha_item))
}

fn alpha_id(mut refs: &[u8], primary: u16) -> Option<u16> {
    let mut found = None;
    while !refs.is_empty() {
        let (tag, payload) = box_next(&mut refs)?;
        if tag == b"auxl" {
            let [from_high, from_low, 0, 1, to_high, to_low] = *payload else {
                return None;
            };
            let from = u16::from_be_bytes([from_high, from_low]);
            let to = u16::from_be_bytes([to_high, to_low]);
            if to != primary || from == primary || found.replace(from).is_some() {
                return None;
            }
        }
    }
    found
}

fn item(properties: &[u8], associations: &[u8], alpha: bool) -> Option<Item> {
    let mut dimensions = None;
    let mut config = None;
    let mut depth = None;
    let mut auxiliary = false;
    for &association in associations {
        let index = association & 0x7f;
        let essential = association & 0x80 != 0;
        // Association indices are one-based. The high bit marks essential properties.
        let mut remaining = properties;
        for _ in 0..index.checked_sub(1)? {
            box_next(&mut remaining)?;
        }
        let (name, payload) = box_next(&mut remaining)?;
        match name {
            b"ispe" if dimensions.is_none() => {
                let size = payload.strip_prefix(&[0; 4])?;
                let (w, h) = size.split_at_checked(4)?;
                dimensions = Some((
                    u32::from_be_bytes(w.try_into().ok()?),
                    u32::from_be_bytes(h.try_into().ok()?),
                ));
            }
            // The encoder emits no configuration OBUs or initial presentation delay.
            b"av1C" if config.is_none() && essential => {
                let record: [u8; 4] = payload.try_into().ok()?;
                if record[0] != 0x81 || record[3] != 0 {
                    return None;
                }
                config = Some(record);
            }
            b"pixi" if depth.is_none() => {
                let channels = payload.strip_prefix(&[0; 4])?;
                depth = Some(match (alpha, channels) {
                    (true, [1, depth]) => *depth,
                    (false, [3, first, second, third]) if first == second && first == third => {
                        *first
                    }
                    _ => return None,
                });
            }
            b"auxC"
                if alpha
                    && !auxiliary
                    && payload == b"\0\0\0\0urn:mpeg:mpegB:cicp:systems:auxiliary:alpha\0" =>
            {
                auxiliary = true;
            }
            b"ispe" | b"av1C" | b"pixi" | b"auxC" => return None,
            _ if essential => return None,
            _ => {}
        }
    }
    (auxiliary == alpha).then_some(Item {
        dimensions: dimensions?,
        config: config?,
        depth: depth?,
    })
}
