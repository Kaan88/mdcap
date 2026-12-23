//! The Capture menu of the title row. It asks the resident for a capture with the same request
//! `mdcap.exe --capture` sends, so a capture started here is the one its key would start. Rows
//! are only the captures this version can take.

use super::{look::Look, parts::icons};
use mdcap::{
    args::{Request, names, reply},
    sys::single,
};
use mdcap_model::keytable::{Mode, Row};
use mdshared_ui::{
    gfx::Rect,
    host::{Event, KeyPress},
    keys::KeyName,
    menu::{Item, Menu},
    submenu::Outcome,
};

/// A row of the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ask {
    Region,
    Screen,
    LastRegion,
    Record,
}

impl Ask {
    const ALL: [Self; 4] = [Self::Region, Self::Screen, Self::LastRegion, Self::Record];

    pub fn label(self) -> &'static str {
        match self {
            Self::Region => "Region or window",
            Self::Screen => "Whole screen",
            Self::LastRegion => "Last region again",
            Self::Record => "Record a region",
        }
    }

    /// What the resident is asked for.
    pub fn mode(self) -> Mode {
        match self {
            Self::Region => Mode::Select,
            Self::Screen => Mode::Display,
            Self::LastRegion => Mode::LastRegion,
            Self::Record => Mode::Record,
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Region => icons::CAMERA,
            Self::Record => icons::VIDEO,
            _ => "",
        }
    }
}

/// The menu's rows, each with the first key that takes that capture in the key table.
fn items(keys: &[Row]) -> Vec<Item<Ask>> {
    Ask::ALL
        .into_iter()
        .filter(|ask| ask.mode().available())
        .map(|ask| {
            let mode = ask.mode();
            let key = keys.iter().find(|row| row.mode == mode);
            let hint = key.map_or_else(String::new, |row| row.key.display().join("+"));
            let item = Item::new(ask, ask.label()).hint(hint).icon(ask.icon());
            if ask == Ask::Record { item.sep() } else { item }
        })
        .collect()
}

/// The menu under the title row's Capture button.
pub(super) fn open(button: Rect, keys: &[Row], look: &Look) -> Menu<Ask> {
    let below = Rect::new(button.x, button.y, button.w, button.h + 4.);
    let mut menu = Menu::new(items(keys), below.x, below.bottom(), false).around(below);
    menu.set_high_contrast(look.high_contrast);
    menu
}

/// Gives an event to an open menu of the window. While it is open the pointer, the wheel and the
/// keyboard are its alone; a press outside only closes it. `None` for what is not a menu's.
pub(super) fn route<T: Clone>(
    menu: &mut Menu<T>,
    event: &Event,
    pointer: (f32, f32),
) -> Option<Outcome<T>> {
    let drawn = |changed| {
        if changed {
            Outcome::Changed
        } else {
            Outcome::Nothing
        }
    };
    Some(match event {
        Event::PointerMove { x, y } => drawn(menu.route_pointer(*x, *y).changed),
        Event::PointerLeave | Event::Release { .. } | Event::MenuKey { .. } => Outcome::Nothing,
        Event::Press { x, y, .. } => menu.click(*x, *y),
        Event::Wheel { dy, .. } => drawn(menu.route_wheel(pointer.0, pointer.1, *dy).changed),
        Event::Key(k) => key(menu, k),
        _ => return None,
    })
}

/// What a key does to the open menu. Every key is the menu's while it is open.
fn key<T: Clone>(menu: &mut Menu<T>, key: &KeyPress) -> Outcome<T> {
    match key.name {
        Some(KeyName::Escape | KeyName::Tab) => Outcome::Close,
        Some(KeyName::Down) => {
            menu.step(true);
            Outcome::Changed
        }
        Some(KeyName::Up) => {
            menu.step(false);
            Outcome::Changed
        }
        Some(KeyName::Enter | KeyName::Space) if !key.repeat => {
            menu.chosen().map_or(Outcome::Nothing, Outcome::Chosen)
        }
        _ => Outcome::Nothing,
    }
}

/// How long the resident may take to accept the request. It only queues it.
const ANSWER_MS: u32 = 2_000;

/// Asks the resident of `instance` for a capture. The error is what the user is told. It waits
/// for the resident's answer, so it runs off the window thread.
pub(super) fn request(instance: Option<&str>, mode: Mode) -> Result<(), String> {
    let (_, title) = names(instance);
    let Some(window) = single::find(&title, 0) else {
        return Err("mdcap is not running in the tray. Start mdcap and try again.".into());
    };
    let answer = single::send_result_with_timeout(window, &Request::Capture(mode), ANSWER_MS);
    match answer {
        Some(reply::YES) => Ok(()),
        Some(_) => Err("mdcap can\u{2019}t start a capture now. Try again.".into()),
        None => Err("mdcap in the tray did not answer. Try again.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_model::keytable::KeyTable;

    #[test]
    fn every_row_asks_for_a_capture_the_resident_of_this_build_accepts() {
        let rows = items(KeyTable::defaults().rows());
        assert_eq!(rows.len(), Ask::ALL.len());
        for row in rows {
            let request = Request::Capture(row.id.mode());
            assert_eq!(Request::decode(&request.encode()), Some(request));
        }
    }

    #[test]
    fn a_rows_hint_is_the_key_that_is_set_for_it() {
        let table = KeyTable::defaults();
        for row in items(table.rows()) {
            let set = table.rows().iter().find(|set| set.mode == row.id.mode());
            let key = set.map_or(String::new(), |set| set.key.display().join("+"));
            assert_eq!(row.hint, key);
        }
        assert!(items(&[]).iter().all(|row| row.hint.is_empty()));
        assert_eq!(items(table.rows())[0].hint, "PrtSc");
    }

    #[test]
    fn a_missing_resident_is_said_and_asked_nothing() {
        let error = request(Some("no-such-instance-for-tests"), Mode::Select).unwrap_err();
        assert!(error.contains("not running"));
    }
}
