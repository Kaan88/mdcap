//! The tray menu's Pins submenu, as data.
//!
//! The pins live in a process of their own (`mdcap-app pin`), which publishes their list. The
//! resident keeps nothing about them: [`crate::sys::pins`] reads the list when the menu opens,
//! [`submenu`] turns it into items, and [`chosen`] turns the chosen item into the order that is
//! posted back.

use mdcap_proto::pins::{Listed, Order};

use crate::menu::{Command, Item};

/// The ids of the submenu. They lie above the recovered recordings', which never reach here.
const BASE: u32 = 0x7800;
const UNLOCK_ALL: u32 = BASE;
const CLOSE_ALL: u32 = BASE + 1;
const FIRST: u32 = BASE + 16;

/// The Pins submenu: Unlock all, Close all, and each pin by its title with a tick on the ones
/// the mouse passes through. None without a pin.
pub fn submenu(pins: &[Listed]) -> Option<Item> {
    if pins.is_empty() {
        return None;
    }
    let entry = |id, text: String, enabled, checked| Item::Entry {
        id,
        text,
        enabled,
        checked,
    };
    let mut items = vec![
        entry(
            UNLOCK_ALL,
            "Unlock all".into(),
            pins.iter().any(|pin| pin.through),
            false,
        ),
        entry(CLOSE_ALL, "Close all".into(), true, false),
        Item::Separator,
    ];
    items.extend(pins.iter().zip(FIRST..).map(|(pin, id)| {
        // An ampersand would underline the next letter instead of showing itself.
        let title = pin.title.replace('&', "&&");
        entry(id, title, true, pin.through)
    }));
    Some(Item::Sub {
        text: "Pins".into(),
        items,
    })
}

/// Puts the submenu above Settings, or at the end of a menu without that item.
pub fn insert(items: &mut Vec<Item>, pins: &[Listed]) {
    if let Some(submenu) = submenu(pins) {
        let at = items
            .iter()
            .position(
                |item| matches!(item, Item::Entry { id, .. } if *id == Command::Settings.id()),
            )
            .unwrap_or(items.len());
        items.insert(at, submenu);
    }
}

/// The order an item id stands for, given the list the menu was built from.
pub fn chosen(id: u32, pins: &[Listed]) -> Option<Order> {
    match id {
        _ if pins.is_empty() => None,
        UNLOCK_ALL => Some(Order::UnlockAll),
        CLOSE_ALL => Some(Order::CloseAll),
        id => pins
            .get(id.checked_sub(FIRST)? as usize)
            .map(|pin| Order::Show(pin.serial)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::menu::{RECOVERED_MENU_BASE, ROW_ID_BASE};

    fn pins() -> Vec<Listed> {
        [(4, false, "Orders & bills"), (9, true, "Map")]
            .map(|(serial, through, title)| Listed {
                serial,
                through,
                title: title.into(),
            })
            .into()
    }

    #[test]
    fn the_submenu_lists_the_pins_and_every_item_reads_back() {
        let pins = pins();
        let Some(Item::Sub { text, items }) = submenu(&pins) else {
            panic!("no submenu");
        };
        assert_eq!(text, "Pins");
        let entries: Vec<_> = items
            .iter()
            .filter_map(|item| match item {
                Item::Entry {
                    id,
                    text,
                    enabled,
                    checked,
                } => Some((chosen(*id, &pins), text.as_str(), *enabled, *checked)),
                _ => None,
            })
            .collect();
        assert_eq!(
            entries,
            [
                (Some(Order::UnlockAll), "Unlock all", true, false),
                (Some(Order::CloseAll), "Close all", true, false),
                (Some(Order::Show(4)), "Orders && bills", true, false),
                (Some(Order::Show(9)), "Map", true, true),
            ]
        );
        // With none locked there is nothing to unlock.
        let Some(Item::Sub { items, .. }) = submenu(&pins[..1]) else {
            panic!("no submenu");
        };
        assert!(matches!(items[0], Item::Entry { enabled: false, .. }));
        for id in [
            0,
            105,
            ROW_ID_BASE,
            RECOVERED_MENU_BASE,
            FIRST + 2,
            u32::MAX,
        ] {
            assert_eq!(chosen(id, &pins), None);
        }
    }

    #[test]
    fn it_sits_above_settings_and_only_while_there_are_pins() {
        let entry = |command: Command| Item::Entry {
            id: command.id(),
            text: String::new(),
            enabled: true,
            checked: false,
        };
        let plain = vec![entry(Command::Open), entry(Command::Settings)];
        let mut items = plain.clone();
        insert(&mut items, &[]);
        assert_eq!(items, plain);
        assert_eq!(chosen(UNLOCK_ALL, &[]), None);
        insert(&mut items, &pins());
        assert!(matches!(&items[1], Item::Sub { text, .. } if text == "Pins"));
        let mut bare = Vec::new();
        insert(&mut bare, &pins());
        assert_eq!(bare.len(), 1);
    }
}
