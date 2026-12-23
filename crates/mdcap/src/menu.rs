//! The tray menu as data: which items, in which order, enabled or not, checked or not.
//!
//! [`build`] makes the list from the resident's state, and [`Command::from_id`] turns the number
//! `TrackPopupMenuEx` returns back into what was chosen. The system edge turns the list into a
//! native popup menu and acts on the command; nothing here touches a menu handle.
//!
//! Deliberately not here: showing the menu, the foreground rule for tray menus, and doing what a
//! command asks.

use mdcap_model::keytable::{After, Mode};

use crate::keys::RowState;
use crate::take::RecordAction;

/// What a menu item asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Capture a region (as the first `select` row would).
    CaptureRegion,
    /// Capture the window under the pointer.
    CaptureWindow,
    /// Capture the display under the pointer.
    CaptureScreen,
    /// Capture a region after five seconds; chosen again while it counts, it cancels.
    CaptureDelayed,
    /// Start a recording.
    Record,
    /// Stop an existing recording; never starts a picker.
    StopRecording,
    /// Pause or resume the current recording.
    ToggleRecording,
    /// End a recorder process that is alive but does not answer.
    EndRecording,
    /// Open the main window.
    Open,
    Settings,
    /// Let go of every hotkey, or take them again.
    PauseHotkeys,
    /// Turn off the Windows screenshot keys (route a of open question 1).
    TakeWindowsKeys,
    /// Put the Windows screenshot keys back.
    GiveWindowsKeysBack,
    /// Leave mdcap.
    Quit,
}

impl Command {
    /// The menu item id of the command; ids start at 100 so they cannot meet the rows' ids.
    pub const fn id(self) -> u32 {
        match self {
            Command::CaptureRegion => 100,
            Command::CaptureWindow => 101,
            Command::CaptureScreen => 102,
            Command::CaptureDelayed => 103,
            Command::Record => 104,
            Command::StopRecording => 110,
            Command::ToggleRecording => 111,
            Command::EndRecording => 112,
            Command::Open => 105,
            Command::Settings => 114,
            Command::PauseHotkeys => 106,
            Command::TakeWindowsKeys => 107,
            Command::GiveWindowsKeysBack => 108,
            Command::Quit => 109,
        }
    }

    /// The command an item id stands for; `None` for 0 (the menu was dismissed) or an id of no
    /// command, such as an item of the Keys submenu.
    pub fn from_id(id: u32) -> Option<Command> {
        [
            Command::CaptureRegion,
            Command::CaptureWindow,
            Command::CaptureScreen,
            Command::CaptureDelayed,
            Command::Record,
            Command::StopRecording,
            Command::ToggleRecording,
            Command::EndRecording,
            Command::Open,
            Command::Settings,
            Command::PauseHotkeys,
            Command::TakeWindowsKeys,
            Command::GiveWindowsKeysBack,
            Command::Quit,
        ]
        .into_iter()
        .find(|c| c.id() == id)
    }

    /// The capture a capture command takes, given the first `select` row's after-capture choice
    /// (`AsSetting` when there is no such row); `None` for commands that do not capture.
    pub fn capture(self, select_after: After) -> Option<(Mode, After)> {
        match self {
            Command::CaptureRegion => Some((Mode::Select, select_after)),
            Command::CaptureWindow => Some((Mode::Window, After::AsSetting)),
            Command::CaptureScreen => Some((Mode::Display, After::AsSetting)),
            Command::CaptureDelayed => Some((Mode::SelectAfterDelay(5), After::AsSetting)),
            Command::Record => Some((Mode::Record, After::AsSetting)),
            _ => None,
        }
    }
}

/// One entry of the menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    /// A line between groups.
    Separator,
    /// A command. `text` may hold a tab, after which Windows right-aligns the rest.
    Entry {
        /// The item's id, which `TrackPopupMenuEx` returns.
        id: u32,
        /// What the item says.
        text: String,
        /// Whether it can be chosen.
        enabled: bool,
        /// Whether it shows a check mark.
        checked: bool,
    },
    /// A submenu.
    Sub {
        /// What the item says.
        text: String,
        /// The submenu's entries.
        items: Vec<Item>,
    },
}

/// The ids of the Keys submenu's rows: the row index plus this. They are shown, not chosen.
pub const ROW_ID_BASE: u32 = 1000;
pub const RECOVERED_MENU_BASE: u32 = 0x7000;

/// What the menu depends on.
pub struct MenuState<'a> {
    pub recording_toggle: Option<mdcap_proto::recording::DesiredState>,
    pub recording_action: RecordAction,
    /// The rows with their registration.
    pub rows: &'a [RowState],
    /// Whether "Pause hotkeys" is on.
    pub paused: bool,
    /// Whether the Windows keys are taken (a backup of the old values exists).
    pub windows_keys_taken: bool,
    /// The standby child's state in one word, shown at the foot of the Keys submenu.
    pub standby: &'a str,
}

/// The tray menu for this state.
///
/// The order is the design's: the four captures, Record and Open, Pause hotkeys, the Keys submenu, the Windows keys command, Quit. A table with no rows
/// gives a Keys submenu with one disabled line that says so.
pub fn build(state: &MenuState<'_>) -> Vec<Item> {
    let entry = |command: Command, text: &str, enabled: bool, checked: bool| Item::Entry {
        id: command.id(),
        text: String::from(text),
        enabled,
        checked,
    };
    let mut keys: Vec<Item> = state
        .rows
        .iter()
        .take((RECOVERED_MENU_BASE - ROW_ID_BASE) as usize)
        .enumerate()
        .map(|(i, row)| Item::Entry {
            id: ROW_ID_BASE + u32::try_from(i).unwrap_or(0),
            text: row.menu_text(),
            enabled: false,
            checked: false,
        })
        .collect();
    if keys.is_empty() {
        keys.push(Item::Entry {
            id: ROW_ID_BASE,
            text: String::from("No keys in the table"),
            enabled: false,
            checked: false,
        });
    }
    keys.push(Item::Separator);
    keys.push(Item::Entry {
        id: ROW_ID_BASE - 1,
        text: format!("Capture helper\t{}", state.standby),
        enabled: false,
        checked: false,
    });
    let mut items = vec![
        entry(Command::CaptureRegion, "Capture region", true, false),
        entry(Command::CaptureWindow, "Capture window", true, false),
        entry(Command::CaptureScreen, "Capture screen", true, false),
        entry(
            Command::CaptureDelayed,
            "Capture after 5 seconds",
            true,
            false,
        ),
        Item::Separator,
        match state.recording_action {
            // One decision for the key and the menu: Stop whenever a take is outstanding and
            // can still be stopped, Record only when a press would start (or ask an unknown
            // recorder first), and a disabled item while a take finishes.
            action if action.offers_stop() => {
                entry(Command::StopRecording, "Stop recording", true, false)
            }
            RecordAction::Start | RecordAction::Probe => {
                entry(Command::Record, "Record", true, false)
            }
            _ => entry(Command::Record, "Record", false, false),
        },
        entry(Command::Open, "Open mdcap", true, false),
        entry(Command::Settings, "Settings", true, false),
        Item::Separator,
        entry(Command::PauseHotkeys, "Pause hotkeys", true, state.paused),
        Item::Sub {
            text: String::from("Keys"),
            items: keys,
        },
        if state.windows_keys_taken {
            entry(
                Command::GiveWindowsKeysBack,
                "Give the Windows keys back\u{2026}",
                true,
                false,
            )
        } else {
            entry(
                Command::TakeWindowsKeys,
                "Take the Windows screenshot keys\u{2026}",
                true,
                false,
            )
        },
        Item::Separator,
        entry(Command::Quit, "Quit", true, false),
    ];
    if let Some(desired) = &state.recording_toggle {
        let label = if *desired == mdcap_proto::recording::DesiredState::Paused {
            "Pause recording"
        } else {
            "Resume recording"
        };
        let position = items
            .iter()
            .position(
                |item| matches!(item, Item::Entry { id, .. } if *id == Command::StopRecording.id()),
            )
            .unwrap_or(6)
            + 1;
        items.insert(
            position,
            entry(Command::ToggleRecording, label, true, false),
        );
    }
    items
}

/// Add "End recording" under the Record or Stop item. The caller adds it only while the take
/// model holds a known recorder process that does not answer ([`crate::take::Take::end_offer`]).
pub fn offer_end_recording(items: &mut Vec<Item>) {
    let at = items
        .iter()
        .position(|item| {
            matches!(item, Item::Entry { id, .. }
                if *id == Command::Record.id() || *id == Command::StopRecording.id())
        })
        .map_or(0, |at| at + 1);
    items.insert(
        at,
        Item::Entry {
            id: Command::EndRecording.id(),
            text: String::from("End recording (not responding)\u{2026}"),
            enabled: true,
            checked: false,
        },
    );
}

#[cfg(test)]
mod tests {
    fn stop_recording() -> RecordAction {
        use crate::take::{StopOrder, StopTarget, TakeKey};
        use mdcap_proto::recording::{AttemptId, Selection, SessionToken};
        RecordAction::Stop {
            order: StopOrder {
                target: StopTarget::Attempt(TakeKey {
                    session: SessionToken(1),
                    attempt: AttemptId(1),
                }),
                floor: 0,
                process: None,
            },
            shown: Some(Selection {
                attempt: AttemptId(1),
                generation: 1,
            }),
        }
    }
    use super::*;
    #[test]
    fn recording_toggle_is_labelled_for_the_requested_state() {
        for (desired, expected) in [
            (
                mdcap_proto::recording::DesiredState::Paused,
                "Pause recording",
            ),
            (
                mdcap_proto::recording::DesiredState::Running,
                "Resume recording",
            ),
        ] {
            let items = build(&MenuState {
                recording_toggle: Some(desired),
                recording_action: stop_recording(),
                rows: &[],
                paused: false,
                windows_keys_taken: false,
                standby: "ready",
            });
            assert!(items.iter().any(|item| matches!(item, Item::Entry { id, text, enabled: true, .. } if *id == Command::ToggleRecording.id() && text == expected)));
        }
    }
    use crate::keys::{Held, plan};
    use mdcap_model::keytable::KeyTable;

    fn ids(items: &[Item]) -> Vec<u32> {
        items
            .iter()
            .filter_map(|i| match i {
                Item::Entry { id, .. } => Some(*id),
                _ => None,
            })
            .collect()
    }

    fn find(items: &[Item], command: Command) -> &Item {
        items
            .iter()
            .find(|i| matches!(i, Item::Entry { id, .. } if *id == command.id()))
            .unwrap()
    }

    #[test]
    fn every_command_id_reads_back_and_zero_is_nothing() {
        for id in 100..110 {
            assert_eq!(Command::from_id(id).unwrap().id(), id);
        }
        assert_eq!(Command::from_id(0), None);
        assert_eq!(Command::from_id(ROW_ID_BASE), None);
    }

    #[test]
    fn captures_map_to_modes_and_others_to_nothing() {
        assert_eq!(
            Command::CaptureRegion.capture(After::Quiet),
            Some((Mode::Select, After::Quiet))
        );
        assert_eq!(
            Command::CaptureDelayed.capture(After::Quiet),
            Some((Mode::SelectAfterDelay(5), After::AsSetting))
        );
        assert_eq!(
            Command::CaptureWindow.capture(After::Quiet).unwrap().0,
            Mode::Window
        );
        assert_eq!(
            Command::CaptureScreen.capture(After::Quiet).unwrap().0,
            Mode::Display
        );
        assert_eq!(Command::Quit.capture(After::Quiet), None);
    }

    #[test]
    fn the_menu_has_the_designs_order_with_record_enabled() {
        let (rows, _) = plan(&KeyTable::defaults());
        let items = build(&MenuState {
            recording_toggle: None,
            recording_action: RecordAction::Start,
            rows: &rows,
            paused: false,
            windows_keys_taken: false,
            standby: "ready",
        });
        assert_eq!(
            ids(&items),
            vec![
                100,
                101,
                102,
                103,
                104,
                105,
                Command::Settings.id(),
                106,
                107,
                109
            ]
        );
        assert!(matches!(
            find(&items, Command::CaptureDelayed),
            Item::Entry { text, enabled: true, .. } if text == "Capture after 5 seconds"
        ));
        assert!(matches!(
            find(&items, Command::Record),
            Item::Entry { text, enabled: true, .. } if text == "Record"
        ));
        assert_eq!(
            Command::Record.capture(After::Quiet),
            Some((Mode::Record, After::AsSetting))
        );
        assert!(matches!(
            find(&items, Command::Open),
            Item::Entry { enabled: true, .. }
        ));
        assert!(matches!(
            find(&items, Command::Settings),
            Item::Entry { text, enabled: true, .. } if text == "Settings"
        ));
        assert!(matches!(
            find(&items, Command::PauseHotkeys),
            Item::Entry { checked: false, .. }
        ));
    }

    #[test]
    fn active_recording_exposes_stop() {
        let items = build(&MenuState {
            recording_toggle: None,
            recording_action: stop_recording(),
            rows: &[],
            paused: false,
            windows_keys_taken: false,
            standby: "ready",
        });
        assert!(
            matches!(find(&items, Command::StopRecording), Item::Entry { text, enabled: true, .. } if text == "Stop recording")
        );
    }

    #[test]
    fn finalizing_recording_disables_record_in_the_menu() {
        use mdcap_proto::recording::{Phase, SessionToken};
        let mut view = crate::recording::RecordingView::default();
        let mut status = mdcap_model::recording::Recorder::new(SessionToken(1))
            .status()
            .clone();
        status.phase = Phase::Finalizing;
        view.update(status, 0);
        let items = build(&MenuState {
            recording_toggle: None,
            recording_action: view.action(crate::recording::Edge {
                standby_busy: false,
                connecting: false,
                recorder_exists: true,
            }),
            rows: &[],
            paused: false,
            windows_keys_taken: false,
            standby: "ready",
        });
        assert!(matches!(
            find(&items, Command::Record),
            Item::Entry { enabled: false, .. }
        ));
    }
    #[test]
    fn stop_menu_intent_has_a_distinct_id() {
        let items = build(&MenuState {
            recording_toggle: None,
            recording_action: stop_recording(),
            rows: &[],
            paused: false,
            windows_keys_taken: false,
            standby: "ready",
        });
        let stop = items
            .iter()
            .find(|item| matches!(item, Item::Entry { text, .. } if text == "Stop recording"))
            .unwrap();
        assert!(matches!(stop, Item::Entry { id, .. } if *id != Command::Record.id()));
    }

    #[test]
    fn pause_is_checked_and_the_windows_keys_item_turns_into_give_back() {
        let items = build(&MenuState {
            recording_toggle: None,
            recording_action: RecordAction::Start,
            rows: &[],
            paused: true,
            windows_keys_taken: true,
            standby: "ready",
        });
        assert!(matches!(
            find(&items, Command::PauseHotkeys),
            Item::Entry { checked: true, .. }
        ));
        assert!(ids(&items).contains(&Command::GiveWindowsKeysBack.id()));
        assert!(!ids(&items).contains(&Command::TakeWindowsKeys.id()));
    }

    #[test]
    fn the_keys_submenu_lists_each_row_with_its_state_and_the_helper() {
        let (mut rows, _) =
            plan(&KeyTable::parse("Ctrl+Alt+F10 = select\nCtrl+Alt+F11 = window\n").table);
        rows[0].held = Held::Yes;
        rows[1].held = Held::Refused(String::from("taken"));
        let items = build(&MenuState {
            recording_toggle: None,
            recording_action: RecordAction::Start,
            rows: &rows,
            paused: false,
            windows_keys_taken: false,
            standby: "stopped",
        });
        let Some(Item::Sub { items: keys, .. }) =
            items.iter().find(|i| matches!(i, Item::Sub { .. }))
        else {
            panic!("no Keys submenu");
        };
        let texts: Vec<&str> = keys
            .iter()
            .filter_map(|i| match i {
                Item::Entry { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            texts,
            vec![
                "Ctrl+Alt+F10  select\tregistered",
                "Ctrl+Alt+F11  window\trefused: taken",
                "Capture helper\tstopped"
            ]
        );
    }

    #[test]
    fn key_menu_rows_stop_before_the_first_recovered_command() {
        let (defaults, _) = plan(&KeyTable::defaults());
        let cap = (RECOVERED_MENU_BASE - ROW_ID_BASE) as usize;
        let rows = vec![defaults[0].clone(); cap + 1];
        let items = build(&MenuState {
            recording_toggle: None,
            recording_action: RecordAction::Start,
            rows: &rows,
            paused: false,
            windows_keys_taken: false,
            standby: "ready",
        });
        let Some(Item::Sub { items: keys, .. }) =
            items.iter().find(|item| matches!(item, Item::Sub { .. }))
        else {
            panic!("no Keys submenu");
        };
        let ids: Vec<_> = keys
            .iter()
            .filter_map(|item| match item {
                Item::Entry { id, .. } if *id >= ROW_ID_BASE => Some(*id),
                _ => None,
            })
            .collect();
        assert_eq!(ids.len(), cap);
        assert_eq!(ids.first().copied(), Some(ROW_ID_BASE));
        assert_eq!(ids.last().copied(), Some(RECOVERED_MENU_BASE - 1));
    }

    #[test]
    fn an_empty_table_says_so_in_the_keys_submenu() {
        let items = build(&MenuState {
            recording_toggle: None,
            recording_action: RecordAction::Start,
            rows: &[],
            paused: false,
            windows_keys_taken: false,
            standby: "ready",
        });
        let Some(Item::Sub { items: keys, .. }) =
            items.iter().find(|i| matches!(i, Item::Sub { .. }))
        else {
            panic!();
        };
        assert!(
            matches!(&keys[0], Item::Entry { text, enabled: false, .. } if text == "No keys in the table")
        );
    }

    #[test]
    fn the_record_item_follows_the_one_record_decision() {
        let item = |action| {
            let items = build(&MenuState {
                recording_toggle: None,
                recording_action: action,
                rows: &[],
                paused: false,
                windows_keys_taken: false,
                standby: "ready",
            });
            items
                .into_iter()
                .find_map(|item| match item {
                    Item::Entry {
                        id, text, enabled, ..
                    } if id == Command::Record.id() || id == Command::StopRecording.id() => {
                        Some((text, enabled))
                    }
                    _ => None,
                })
                .unwrap()
        };
        assert_eq!(item(RecordAction::Start), ("Record".into(), true));
        assert_eq!(item(RecordAction::Probe), ("Record".into(), true));
        assert_eq!(item(RecordAction::Wait), ("Record".into(), false));
        // A take that cannot be named yet, or seen right now, still offers Stop.
        assert_eq!(
            item(RecordAction::StopLater),
            ("Stop recording".into(), true)
        );
        assert_eq!(item(stop_recording()), ("Stop recording".into(), true));
    }

    #[test]
    fn end_recording_is_absent_from_every_built_menu_and_sits_under_the_record_item_when_offered() {
        for action in [
            RecordAction::Start,
            RecordAction::Probe,
            RecordAction::Wait,
            RecordAction::StopLater,
            stop_recording(),
        ] {
            let mut items = build(&MenuState {
                recording_toggle: None,
                recording_action: action,
                rows: &[],
                paused: false,
                windows_keys_taken: false,
                standby: "ready",
            });
            let end = |items: &[Item]| {
                items.iter().position(
                    |item| matches!(item, Item::Entry { id, .. } if *id == Command::EndRecording.id()),
                )
            };
            assert_eq!(end(&items), None, "{action:?}");
            offer_end_recording(&mut items);
            let at = end(&items).unwrap();
            assert!(matches!(
                &items[at - 1],
                Item::Entry { id, .. }
                    if *id == Command::Record.id() || *id == Command::StopRecording.id()
            ));
        }
        assert_eq!(Command::from_id(112), Some(Command::EndRecording));
        assert_eq!(Command::EndRecording.capture(After::AsSetting), None);
    }
}
