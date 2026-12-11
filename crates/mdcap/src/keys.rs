//! The hotkey table as the resident holds it: each row with whether Windows gave it the key.
//!
//! The table itself, its text form and its `check` live in `mdcap_model::keytable`. This module
//! adds what the resident needs on top: the numbers `RegisterHotKey` takes for a key
//! ([`hotkey_numbers`]), the state of each row's registration ([`Held`]), which rows to leave out
//! because `check` says they cannot work ([`plan`]), and the words the tray, the log and the
//! status file use for all of it.
//!
//! Deliberately not here: calling `RegisterHotKey` (that is [`crate::sys`]), reading the table's
//! file, and deciding what a pressed key captures beyond handing back its row.

use mdcap_model::keytable::{Key, KeyCode, KeyTable, Mode, Problem, Row};

/// `MOD_ALT` of `RegisterHotKey`.
pub const MOD_ALT: u32 = 0x0001;
/// `MOD_CONTROL` of `RegisterHotKey`.
pub const MOD_CONTROL: u32 = 0x0002;
/// `MOD_SHIFT` of `RegisterHotKey`.
pub const MOD_SHIFT: u32 = 0x0004;
/// `MOD_WIN` of `RegisterHotKey`.
pub const MOD_WIN: u32 = 0x0008;
/// `MOD_NOREPEAT` of `RegisterHotKey`: a held key does not repeat the message.
pub const MOD_NOREPEAT: u32 = 0x4000;

/// The modifier flags (always with `MOD_NOREPEAT`) and the virtual-key code of a key, as
/// `RegisterHotKey` takes them.
pub fn hotkey_numbers(key: &Key) -> (u32, u32) {
    let mut mods = MOD_NOREPEAT;
    if key.alt {
        mods |= MOD_ALT;
    }
    if key.ctrl {
        mods |= MOD_CONTROL;
    }
    if key.shift {
        mods |= MOD_SHIFT;
    }
    if key.win {
        mods |= MOD_WIN;
    }
    (mods, virtual_key(key.code))
}

/// The Windows virtual-key code of a key code.
///
/// Punctuation uses the US layout's `VK_OEM_*` codes, which is what Windows reports for those
/// keys on that layout; on other layouts the same physical key may carry another character.
pub fn virtual_key(code: KeyCode) -> u32 {
    let name = code.name();
    let bytes = name.as_bytes();
    if bytes.len() == 1 && (bytes[0].is_ascii_uppercase() || bytes[0].is_ascii_digit()) {
        return u32::from(bytes[0]);
    }
    if let Some(n) = name.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
        return 0x70 + n - 1;
    }
    match code {
        KeyCode::PrintScreen => 0x2C,
        KeyCode::Pause => 0x13,
        KeyCode::ScrollLock => 0x91,
        KeyCode::Space => 0x20,
        KeyCode::Enter => 0x0D,
        KeyCode::Escape => 0x1B,
        KeyCode::Tab => 0x09,
        KeyCode::Backspace => 0x08,
        KeyCode::Delete => 0x2E,
        KeyCode::Insert => 0x2D,
        KeyCode::Home => 0x24,
        KeyCode::End => 0x23,
        KeyCode::PageUp => 0x21,
        KeyCode::PageDown => 0x22,
        KeyCode::Up => 0x26,
        KeyCode::Down => 0x28,
        KeyCode::Left => 0x25,
        KeyCode::Right => 0x27,
        KeyCode::Comma => 0xBC,
        KeyCode::Period => 0xBE,
        KeyCode::Semicolon => 0xBA,
        KeyCode::Quote => 0xDE,
        KeyCode::Slash => 0xBF,
        KeyCode::Backslash => 0xDC,
        KeyCode::Minus => 0xBD,
        KeyCode::Equal => 0xBB,
        KeyCode::BracketLeft => 0xDB,
        KeyCode::BracketRight => 0xDD,
        KeyCode::Backquote => 0xC0,
        // Letters, digits and F-keys were answered above; nothing else reaches here.
        _ => 0,
    }
}

/// Whether Windows gave a row its key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Held {
    /// Registered and, as far as the last check knows, still ours.
    Yes,
    /// Refused by Windows, with the system's error text.
    Refused(String),
    /// Not asked for, because `check` says the row cannot work; the reason is `check`'s.
    Skipped(String),
    /// Let go on purpose by "Pause hotkeys".
    Paused,
    /// Not asked for yet.
    Unknown,
}

impl Held {
    /// The state in a few words for the menu, the log and the status file.
    pub fn text(&self) -> String {
        match self {
            Held::Yes => String::from("registered"),
            Held::Refused(e) => format!("refused: {e}"),
            Held::Skipped(e) => format!("not registered: {e}"),
            Held::Paused => String::from("paused"),
            Held::Unknown => String::from("not registered yet"),
        }
    }

    /// Whether this state is a failure the tray must show (rule 5). A paused or skipped row is
    /// not: pausing is the user's choice, and a skipped row is shown through its reason.
    pub fn is_failure(&self) -> bool {
        matches!(self, Held::Refused(_))
    }
}

/// One row of the table with its registration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowState {
    /// The row as the table has it.
    pub row: Row,
    /// Whether Windows gave the row its key.
    pub held: Held,
}

impl RowState {
    /// The hotkey id of the row: its index plus one, as `RegisterHotKey` needs a non-zero id
    /// below `0xC000`.
    pub fn id(index: usize) -> i32 {
        i32::try_from(index).unwrap_or(0xBFFE).min(0xBFFE) + 1
    }

    /// The row's index for a hotkey id, or `None` for an id no row has.
    pub fn index(id: i32, rows: usize) -> Option<usize> {
        let index = usize::try_from(id.checked_sub(1)?).ok()?;
        (index < rows).then_some(index)
    }

    /// The row in the menu's words: `Ctrl+Alt+F10  select, quiet\tregistered`.
    pub fn menu_text(&self) -> String {
        format!(
            "{}  {}\t{}",
            self.row.key.display().join("+"),
            mode_after(&self.row),
            self.held.text()
        )
    }
}

/// The mode and, when it is not the default, the after-capture choice, as the file writes them.
pub fn mode_after(row: &Row) -> String {
    let text = row.to_text();
    match text.split_once(" = ") {
        Some((_, rest)) => String::from(rest),
        None => text,
    }
}

/// The rows of `table` in the state before registration: a row `check` reports as a duplicate is
/// [`Held::Skipped`] (Windows would refuse it anyway, and the earlier row keeps the key); every
/// other row is [`Held::Unknown`].
///
/// The other problems `check` finds (a key without a modifier, an after-capture choice on a
/// recording) do not stop a row from working, so those rows are registered and the problems are
/// returned as lines for the log.
pub fn plan(table: &KeyTable) -> (Vec<RowState>, Vec<String>) {
    let mut states: Vec<RowState> = table
        .rows()
        .iter()
        .map(|row| RowState {
            row: row.clone(),
            held: if row.mode.available() {
                Held::Unknown
            } else {
                Held::Skipped("Capture mode not yet available".into())
            },
        })
        .collect();
    let mut notes = Vec::new();
    for problem in table.check() {
        match problem {
            Problem::DuplicateKey { row, first, key } => {
                if let Some(state) = states.get_mut(row) {
                    state.held = Held::Skipped(format!(
                        "{} is already the key of row {}",
                        key.to_text(),
                        first + 1
                    ));
                }
            }
            Problem::KeyWithoutModifier { row, key } => notes.push(format!(
                "keys: row {} uses {} without Ctrl, Alt or Win; it will swallow that key everywhere",
                row + 1,
                key.to_text()
            )),
            Problem::AfterOnRecording { row } => notes.push(format!(
                "keys: row {} records, so its after-capture choice has no effect",
                row + 1
            )),
        }
    }
    (states, notes)
}

/// How many rows Windows refused.
pub fn refused(states: &[RowState]) -> usize {
    states.iter().filter(|s| s.held.is_failure()).count()
}

/// The first row whose mode is `select`, which a left click on the tray icon copies; `None` when
/// the table has none.
pub fn first_select(states: &[RowState]) -> Option<&Row> {
    states
        .iter()
        .map(|s| &s.row)
        .find(|row| row.mode == Mode::Select)
}

/// The tray icon's tooltip: the name, then what needs attention.
///
/// `standby_stopped` is whether the resident gave up restarting the capture child. The text is
/// cut to the 127 characters the tray takes, on a character boundary.
pub fn tooltip(states: &[RowState], paused: bool, standby_stopped: bool) -> String {
    let mut text = String::from("mdcap");
    let refused = refused(states);
    if paused {
        text.push_str(": hotkeys paused");
    } else if refused == 1 {
        text.push_str(": 1 hotkey not registered");
    } else if refused > 1 {
        text.push_str(&format!(": {refused} hotkeys not registered"));
    }
    if standby_stopped {
        text.push_str(if text.contains(':') { "; " } else { ": " });
        text.push_str("capture helper failed, retried on the next key");
    }
    cut(&text, 127)
}

/// `text` cut to at most `max` UTF-16 units, at a character boundary.
pub fn cut(text: &str, max: usize) -> String {
    let mut out = String::new();
    let mut units = 0;
    for c in text.chars() {
        units += c.len_utf16();
        if units > max {
            break;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn print_screen_repeat_row_keeps_last_region_and_quiet_in_the_protocol() {
        use mdcap_model::keytable::{After, KeyTable, Mode};
        use mdcap_proto::ToChild;
        let (rows, _) = super::plan(&KeyTable::defaults());
        let row = rows
            .iter()
            .find(|state| state.row.mode == Mode::LastRegion)
            .unwrap();
        let (modifiers, key) = super::hotkey_numbers(&row.row.key);
        assert_eq!(
            modifiers,
            super::MOD_CONTROL | super::MOD_SHIFT | super::MOD_NOREPEAT
        );
        assert_eq!(
            key,
            super::virtual_key(mdcap_model::keytable::KeyCode::PrintScreen)
        );
        let capture = ToChild::Shot {
            mode: row.row.mode.clone(),
            after: row.row.after,
            hotkey_qpc: 42,
        };
        assert_eq!(
            ToChild::decode(&capture.encode()),
            Ok(ToChild::Shot {
                mode: Mode::LastRegion,
                after: After::Quiet,
                hotkey_qpc: 42,
            })
        );
    }
    use super::*;

    fn row(text: &str) -> Row {
        Row::parse(text).unwrap()
    }

    #[test]
    fn hotkey_numbers_carry_every_modifier_and_always_norepeat() {
        let key = Key::parse("Win+Ctrl+Alt+Shift+F10").unwrap();
        assert_eq!(
            hotkey_numbers(&key),
            (
                MOD_NOREPEAT | MOD_ALT | MOD_CONTROL | MOD_SHIFT | MOD_WIN,
                0x79
            )
        );
        assert_eq!(
            hotkey_numbers(&Key::parse("PrtSc").unwrap()),
            (MOD_NOREPEAT, 0x2C)
        );
    }

    #[test]
    fn every_key_code_has_a_distinct_non_zero_virtual_key() {
        let mut seen = std::collections::HashSet::new();
        for &code in KeyCode::ALL {
            let vk = virtual_key(code);
            assert_ne!(vk, 0, "{code:?}");
            assert!(seen.insert(vk), "{code:?} repeats {vk:#x}");
        }
        assert_eq!(virtual_key(KeyCode::A), 0x41);
        assert_eq!(virtual_key(KeyCode::Zero), 0x30);
        assert_eq!(virtual_key(KeyCode::F1), 0x70);
        assert_eq!(virtual_key(KeyCode::F24), 0x87);
        assert_eq!(virtual_key(KeyCode::F11), 0x7A);
    }

    #[test]
    fn ids_and_indexes_go_both_ways_and_refuse_nonsense() {
        for i in 0..5 {
            assert_eq!(RowState::index(RowState::id(i), 5), Some(i));
        }
        assert_eq!(RowState::index(0, 5), None);
        assert_eq!(RowState::index(6, 5), None);
        assert_eq!(RowState::index(-3, 5), None);
        assert_eq!(RowState::id(usize::MAX), 0xBFFF);
    }

    #[test]
    fn plan_skips_a_duplicate_and_reports_the_softer_problems() {
        let table = KeyTable::parse(
            "Ctrl+Alt+F10 = select\nCtrl+Alt+F10 = window\nShift+S = select\nCtrl+Alt+F11 = record, quiet\n",
        )
        .table;
        let (states, notes) = plan(&table);
        assert_eq!(states[0].held, Held::Unknown);
        assert!(matches!(&states[1].held, Held::Skipped(t) if t.contains("row 1")));
        assert_eq!(states[2].held, Held::Unknown);
        assert_eq!(notes.len(), 2);
        assert!(notes[0].contains("row 3"));
        assert!(notes[1].contains("row 4"));
    }

    #[test]
    fn the_menu_text_names_the_key_the_mode_and_the_state() {
        let s = RowState {
            row: row("Ctrl+Alt+F11 = window, quiet"),
            held: Held::Refused(String::from("0x80070581 Hot key is already registered.")),
        };
        assert_eq!(
            s.menu_text(),
            "Ctrl+Alt+F11  window, quiet\trefused: 0x80070581 Hot key is already registered."
        );
        assert_eq!(mode_after(&row("PrtSc = select")), "select");
    }

    #[test]
    fn only_a_refused_key_is_a_failure() {
        assert!(Held::Refused(String::new()).is_failure());
        for h in [
            Held::Yes,
            Held::Paused,
            Held::Unknown,
            Held::Skipped(String::new()),
        ] {
            assert!(!h.is_failure());
            assert!(!h.text().is_empty());
        }
    }

    #[test]
    fn the_first_select_row_is_found_and_none_without_one() {
        let (states, _) = plan(&KeyTable::defaults());
        assert_eq!(first_select(&states).unwrap().mode, Mode::Select);
        let (states, _) = plan(&KeyTable::parse("Ctrl+Alt+F11 = window\n").table);
        assert!(first_select(&states).is_none());
        assert!(first_select(&[]).is_none());
    }

    #[test]
    fn the_tooltip_says_what_needs_attention() {
        let mut states =
            plan(&KeyTable::parse("Ctrl+Alt+F10 = select\nCtrl+Alt+F11 = window\n").table).0;
        assert_eq!(tooltip(&states, false, false), "mdcap");
        states[0].held = Held::Refused(String::from("x"));
        assert_eq!(
            tooltip(&states, false, false),
            "mdcap: 1 hotkey not registered"
        );
        states[1].held = Held::Refused(String::from("x"));
        assert_eq!(
            tooltip(&states, false, false),
            "mdcap: 2 hotkeys not registered"
        );
        assert_eq!(tooltip(&states, true, false), "mdcap: hotkeys paused");
        assert!(
            tooltip(&states, false, true)
                .ends_with("; capture helper failed, retried on the next key")
        );
        assert_eq!(
            tooltip(&[], false, true),
            "mdcap: capture helper failed, retried on the next key"
        );
    }

    #[test]
    fn cut_keeps_whole_characters_within_the_limit() {
        assert_eq!(cut("abc", 2), "ab");
        assert_eq!(cut("a😀b", 2), "a");
        assert_eq!(cut("a😀b", 3), "a😀");
        assert_eq!(cut("", 0), "");
    }
}
