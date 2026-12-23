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
    glyph,
    menu::{Item, Menu},
};
use std::time::Duration;
use windows::Win32::Foundation::HWND;

/// A row of the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ask {
    Region,
    Screen,
    LastRegion,
    Record,
    /// A region, after this many seconds to arrange the screen.
    Delayed(u32),
}

/// The delay of the menu's row where no key has one, in seconds.
const DELAY: u32 = 3;

impl Ask {
    /// The menu's rows. The delay is the one the user has on a key, so that the menu and the
    /// key do the same.
    fn all(keys: &[Row]) -> [Self; 5] {
        let set = keys.iter().find_map(|row| match row.mode {
            Mode::SelectAfterDelay(seconds) => Some(seconds),
            _ => None,
        });
        [
            Self::Region,
            Self::Screen,
            Self::LastRegion,
            Self::Record,
            Self::Delayed(set.unwrap_or(DELAY)),
        ]
    }

    pub fn label(self) -> String {
        match self {
            Self::Region => "Region or window".into(),
            Self::Screen => "Whole screen".into(),
            Self::LastRegion => "Last region again".into(),
            Self::Record => "Record a region".into(),
            Self::Delayed(1) => "Region after 1 second".into(),
            Self::Delayed(seconds) => format!("Region after {seconds} seconds"),
        }
    }

    /// What the resident is asked for.
    pub fn mode(self) -> Mode {
        match self {
            Self::Region => Mode::Select,
            Self::Screen => Mode::Display,
            Self::LastRegion => Mode::LastRegion,
            Self::Delayed(seconds) => Mode::SelectAfterDelay(seconds),
            Self::Record => Mode::Record,
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Region => icons::CAMERA,
            Self::Record => icons::VIDEO,
            Self::Delayed(_) => glyph::CLOCK,
            _ => "",
        }
    }
}

/// The menu's rows, each with the first key that takes that capture in the key table.
fn items(keys: &[Row]) -> Vec<Item<Ask>> {
    Ask::all(keys)
        .into_iter()
        .filter(|ask| ask.mode().available())
        .map(|ask| {
            let mode = ask.mode();
            let key = keys.iter().find(|row| row.mode == mode);
            let hint = key.map_or_else(String::new, |row| row.key.display().join("+"));
            let item = Item::new(ask, ask.label()).hint(hint).icon(ask.icon());
            match ask {
                Ask::Record | Ask::Delayed(_) => item.sep(),
                _ => item,
            }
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

/// How long the resident may take to accept the request. It only queues it.
const ANSWER_MS: u32 = 2_000;

/// When the window that asked for a capture and stepped aside looks whether it is over, counted
/// from the resident's yes. From then on the resident answers that a capture is in the way, except
/// while it counts down to a delayed one: the window would come back into the picture.
pub(super) fn first_look(ask: Ask) -> Duration {
    let delay = match ask {
        Ask::Delayed(seconds) => Duration::from_secs(seconds.into()) + Duration::from_millis(500),
        _ => Duration::ZERO,
    };
    delay + Duration::from_millis(125)
}

/// When it comes back if no answer arrives at all.
pub(super) const NO_ANSWER: Duration = Duration::from_millis(ANSWER_MS as u64 + 2_000);

/// Whether there is a resident to ask. The error is what the user is told.
pub(super) fn resident(instance: Option<&str>) -> Result<(), String> {
    find(instance).map(|_| ())
}

fn find(instance: Option<&str>) -> Result<HWND, String> {
    let (_, title) = names(instance);
    single::find(&title, 0)
        .ok_or_else(|| "mdcap is not running in the tray. Start mdcap and try again.".into())
}

/// Asks the resident of `instance` for a capture. The error is what the user is told. It waits
/// for the resident's answer, so it runs off the window thread.
pub(crate) fn request(instance: Option<&str>, mode: Mode) -> Result<(), String> {
    let answer =
        single::send_result_with_timeout(find(instance)?, &Request::Capture(mode), ANSWER_MS);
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
        assert_eq!(rows.len(), 5);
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
    fn the_delay_is_the_one_a_key_has() {
        let last = |keys: &[Row]| items(keys).pop().unwrap();
        let row = last(&[]);
        assert_eq!(
            (row.id, row.label.as_ref()),
            (Ask::Delayed(3), "Region after 3 seconds")
        );
        let mut keys = KeyTable::defaults().rows().to_vec();
        keys[0].mode = Mode::SelectAfterDelay(10);
        let row = last(&keys);
        assert_eq!(
            (row.id, row.label.as_ref()),
            (Ask::Delayed(10), "Region after 10 seconds")
        );
        assert_eq!(row.hint, keys[0].key.display().join("+"));
    }

    /// A resident that counts down lets windows open, so the window waits until it is over.
    #[test]
    fn the_window_looks_for_the_end_of_a_delayed_capture_only_after_its_delay() {
        assert!(first_look(Ask::Region) < Duration::from_millis(200));
        assert!(first_look(Ask::Record) < Duration::from_millis(200));
        assert!(first_look(Ask::Delayed(10)) > Duration::from_millis(10_300));
        assert!(NO_ANSWER > Duration::from_millis(ANSWER_MS.into()));
    }

    #[test]
    fn a_missing_resident_is_said_and_asked_nothing() {
        let error = request(Some("no-such-instance-for-tests"), Mode::Select).unwrap_err();
        assert!(error.contains("not running"));
        assert_eq!(resident(Some("no-such-instance-for-tests")), Err(error));
    }
}
