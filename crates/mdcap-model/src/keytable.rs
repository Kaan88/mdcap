//! The table of hotkeys: which key takes which kind of capture, and what happens afterwards.
//!
//! The table is the model the Settings page edits and the application registers with the
//! system. A row has a key (modifiers plus one key code), a mode (what is captured) and an
//! "after" choice (what happens once the capture exists). The four rows from the design are
//! `KeyTable::defaults()`.
//!
//! The text form is one row a line for the settings file:
//!
//! ```text
//! Win+Shift+S = select
//! Ctrl+Shift+PrintScreen = last-region, quiet
//! ```
//!
//! `to_text` writes a table and `parse` reads one back, so a table survives the file unchanged.
//! Blank lines and `#` comments are allowed; a line that cannot be read comes back as a
//! `ParseError` carrying the line number and a plain reason. `check` reports rows that would
//! not work: the same key twice, a bare letter or digit, and an "after" choice on a recording.
//!
//! Deliberately not here: registering the keys with Windows, deciding which key Windows already
//! holds, and deciding whether a bare letter really swallows typing (the application shows the
//! problem and the user decides).

use std::fmt;

/// The key of a hotkey, without its modifier keys.
///
/// The letters, the digits and the function keys are written as their names (`S`, `5`, `F12`).
/// The named keys are the ones a screenshot tool needs: `PrintScreen`, the arrows, and the
/// editing keys. Matching names ignores case.
macro_rules! define_key_codes {
    ($($variant:ident = $name:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
        pub enum KeyCode {
            $(
                #[doc = $name]
                $variant,
            )+
        }

        impl KeyCode {
            /// The canonical name used in the settings file and shown to the user.
            ///
            /// Letters, digits and function keys are written the way a keyboard shows them
            /// (`S`, `5`, `F12`); the named keys use their English names (`PrintScreen`).
            pub const fn name(self) -> &'static str {
                match self {
                    $(
                        KeyCode::$variant => $name,
                    )+
                }
            }

            /// Every code, in the order they are declared.
            ///
            /// The settings UI can walk this list to offer the keys a row may use.
            pub const ALL: &[KeyCode] = &[
                $(
                    KeyCode::$variant,
                )+
            ];
        }
    };
}

define_key_codes! {
    PrintScreen = "PrintScreen",
    Pause = "Pause",
    ScrollLock = "ScrollLock",
    Space = "Space",
    Enter = "Enter",
    Escape = "Escape",
    Tab = "Tab",
    Backspace = "Backspace",
    Delete = "Delete",
    Insert = "Insert",
    Home = "Home",
    End = "End",
    PageUp = "PageUp",
    PageDown = "PageDown",
    Up = "Up",
    Down = "Down",
    Left = "Left",
    Right = "Right",
    Comma = "Comma",
    Period = "Period",
    Semicolon = "Semicolon",
    Quote = "Quote",
    Slash = "Slash",
    Backslash = "Backslash",
    Minus = "Minus",
    Equal = "Equal",
    BracketLeft = "BracketLeft",
    BracketRight = "BracketRight",
    Backquote = "Backquote",
    A = "A",
    B = "B",
    C = "C",
    D = "D",
    E = "E",
    F = "F",
    G = "G",
    H = "H",
    I = "I",
    J = "J",
    K = "K",
    L = "L",
    M = "M",
    N = "N",
    O = "O",
    P = "P",
    Q = "Q",
    R = "R",
    S = "S",
    T = "T",
    U = "U",
    V = "V",
    W = "W",
    X = "X",
    Y = "Y",
    Z = "Z",
    Zero = "0",
    One = "1",
    Two = "2",
    Three = "3",
    Four = "4",
    Five = "5",
    Six = "6",
    Seven = "7",
    Eight = "8",
    Nine = "9",
    F1 = "F1",
    F2 = "F2",
    F3 = "F3",
    F4 = "F4",
    F5 = "F5",
    F6 = "F6",
    F7 = "F7",
    F8 = "F8",
    F9 = "F9",
    F10 = "F10",
    F11 = "F11",
    F12 = "F12",
    F13 = "F13",
    F14 = "F14",
    F15 = "F15",
    F16 = "F16",
    F17 = "F17",
    F18 = "F18",
    F19 = "F19",
    F20 = "F20",
    F21 = "F21",
    F22 = "F22",
    F23 = "F23",
    F24 = "F24",
}

impl KeyCode {
    /// Read a key code from its name, ignoring case.
    ///
    /// The short names a keyboard prints are accepted too: `PrtSc` for `PrintScreen`, `Esc` for
    /// `Escape`, `Del`, `Ins`, `PgUp`, `PgDn`, `Return`, `Back` and the `Arrow` forms of the
    /// arrows. Anything else, including an empty string, gives `None`.
    pub fn parse(text: &str) -> Option<KeyCode> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        if let Some(code) = KeyCode::ALL
            .iter()
            .copied()
            .find(|code| code.name().eq_ignore_ascii_case(text))
        {
            return Some(code);
        }
        match text.to_ascii_uppercase().as_str() {
            "PRTSC" | "PRTSCN" | "PRTSCR" | "PRINT" => Some(KeyCode::PrintScreen),
            "RETURN" => Some(KeyCode::Enter),
            "ESC" => Some(KeyCode::Escape),
            "DEL" => Some(KeyCode::Delete),
            "INS" => Some(KeyCode::Insert),
            "PGUP" => Some(KeyCode::PageUp),
            "PGDN" => Some(KeyCode::PageDown),
            "BACK" => Some(KeyCode::Backspace),
            "SPACEBAR" => Some(KeyCode::Space),
            "BREAK" => Some(KeyCode::Pause),
            "SCROLL" | "SCRLK" => Some(KeyCode::ScrollLock),
            "UPARROW" | "ARROWUP" => Some(KeyCode::Up),
            "DOWNARROW" | "ARROWDOWN" => Some(KeyCode::Down),
            "LEFTARROW" | "ARROWLEFT" => Some(KeyCode::Left),
            "RIGHTARROW" | "ARROWRIGHT" => Some(KeyCode::Right),
            _ => None,
        }
    }

    /// The short name a person reads on a keyboard, used in the overlay.
    ///
    /// This is `name` except for `PrintScreen`, which reads `PrtSc`, as the design's table
    /// writes it.
    pub const fn label(self) -> &'static str {
        match self {
            KeyCode::PrintScreen => "PrtSc",
            other => other.name(),
        }
    }

    /// Whether this key types or navigates in another program.
    ///
    /// These are the keys whose bare use would disturb whatever the user is doing: letters,
    /// digits, Space, Enter, Tab, Backspace, Delete, Insert, Escape, the arrows and the other
    /// navigation keys, and punctuation. Print Screen, Pause, Scroll Lock and the function keys
    /// are made for an application to take on their own and are not among them.
    fn is_typing_or_navigation(self) -> bool {
        !matches!(
            self,
            KeyCode::PrintScreen
                | KeyCode::Pause
                | KeyCode::ScrollLock
                | KeyCode::F1
                | KeyCode::F2
                | KeyCode::F3
                | KeyCode::F4
                | KeyCode::F5
                | KeyCode::F6
                | KeyCode::F7
                | KeyCode::F8
                | KeyCode::F9
                | KeyCode::F10
                | KeyCode::F11
                | KeyCode::F12
                | KeyCode::F13
                | KeyCode::F14
                | KeyCode::F15
                | KeyCode::F16
                | KeyCode::F17
                | KeyCode::F18
                | KeyCode::F19
                | KeyCode::F20
                | KeyCode::F21
                | KeyCode::F22
                | KeyCode::F23
                | KeyCode::F24
        )
    }
}

/// A hotkey: the modifier keys held plus one key code.
///
/// Equality is the whole key, which is what makes two rows a duplicate. The order of the
/// modifiers does not exist here; it appears only when the key is written out.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub struct Key {
    /// Control is held.
    pub ctrl: bool,
    /// Alt is held.
    pub alt: bool,
    /// Shift is held.
    pub shift: bool,
    /// The Windows key is held.
    pub win: bool,
    /// The key itself.
    pub code: KeyCode,
}

impl Key {
    /// The code with no modifiers held.
    pub const fn new(code: KeyCode) -> Key {
        Key {
            ctrl: false,
            alt: false,
            shift: false,
            win: false,
            code,
        }
    }

    /// The code with exactly these modifiers.
    pub const fn with_mods(code: KeyCode, ctrl: bool, alt: bool, shift: bool, win: bool) -> Key {
        Key {
            ctrl,
            alt,
            shift,
            win,
            code,
        }
    }

    /// The key as the user reads it, modifier by modifier.
    ///
    /// The Windows key comes first, as Windows itself writes `Win+Shift+S`, then Control, Alt
    /// and Shift, then the key. `PrintScreen` reads `PrtSc`. A key with no modifiers gives just
    /// the key's name.
    pub fn display(&self) -> Vec<&'static str> {
        let mut parts = Vec::with_capacity(5);
        if self.win {
            parts.push("Win");
        }
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        parts.push(self.code.label());
        parts
    }

    /// The key in the settings file's form, for example `Ctrl+Shift+PrintScreen`.
    ///
    /// This uses the long key names of the file, not the short ones the overlay shows, so that
    /// `parse` reads back exactly the same key.
    pub fn to_text(&self) -> String {
        let mut parts: Vec<&str> = Vec::with_capacity(5);
        if self.win {
            parts.push("Win");
        }
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        parts.push(self.code.name());
        parts.join("+")
    }

    /// Read a key such as `Win+Shift+S` or `Ctrl+Shift+PrintScreen`.
    ///
    /// Modifiers may be in any order and any case, and short key names are accepted. A doubled
    /// or missing part gives an error that says which, because a hand-edited settings line is
    /// the usual source. The code itself must be a name `KeyCode::parse` knows.
    pub fn parse(text: &str) -> Result<Key, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err(String::from("the key is empty"));
        }
        let mut key = Key::new(KeyCode::A);
        let mut code = None;
        for part in text.split('+') {
            let part = part.trim();
            if part.is_empty() {
                return Err(String::from(
                    "the key has an empty part (is there a doubled '+')?",
                ));
            }
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => {
                    if key.ctrl {
                        return Err(String::from("Ctrl is given twice"));
                    }
                    key.ctrl = true;
                }
                "alt" => {
                    if key.alt {
                        return Err(String::from("Alt is given twice"));
                    }
                    key.alt = true;
                }
                "shift" => {
                    if key.shift {
                        return Err(String::from("Shift is given twice"));
                    }
                    key.shift = true;
                }
                "win" | "windows" | "super" | "meta" => {
                    if key.win {
                        return Err(String::from("Win is given twice"));
                    }
                    key.win = true;
                }
                _ => {
                    if code.is_some() {
                        return Err(format!(
                            "only one key can be given, and \"{part}\" is a second one"
                        ));
                    }
                    code = Some(
                        KeyCode::parse(part).ok_or_else(|| format!("unknown key \"{part}\""))?,
                    );
                }
            }
        }
        key.code =
            code.ok_or_else(|| String::from("the key needs a name such as S, F5 or PrintScreen"))?;
        Ok(key)
    }
}

/// What a hotkey captures.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub enum Mode {
    /// Freeze the desktop and let the user aim a rectangle.
    Select,
    /// The window under the pointer.
    Window,
    /// The display under the pointer.
    Display,
    /// Every display at once.
    AllDisplays,
    /// The region used last time.
    LastRegion,
    /// A size or aspect ratio preset kept in Settings.
    Preset(String),
    /// Freeze the desktop after a delay of this many seconds, then aim.
    SelectAfterDelay(u32),
    /// Freeze the desktop and let the user aim at what is then scrolled and joined to one page.
    Scroll,
    /// Record the region or window the user chooses.
    Record,
    /// Record the region used last time.
    RecordLastRegion,
}

impl Mode {
    /// Whether the capture begins with aiming on the overlay, whatever happens afterwards.
    pub fn aims(&self) -> bool {
        matches!(
            self,
            Self::Select | Self::Preset(_) | Self::SelectAfterDelay(_) | Self::Scroll
        )
    }

    /// Whether this version can carry the mode out.
    pub fn available(&self) -> bool {
        match self {
            Self::SelectAfterDelay(seconds) => crate::delay::SECONDS.contains(seconds),
            _ => true,
        }
    }

    /// The mode in the settings file's form.
    ///
    /// A preset is written `preset:Name` and a delay `delay:5`. A preset name cannot contain a
    /// comma, a newline or a `#`, because those end the field or the line in the file.
    pub fn to_text(&self) -> String {
        match self {
            Mode::Select => String::from("select"),
            Mode::Window => String::from("window"),
            Mode::Display => String::from("display"),
            Mode::AllDisplays => String::from("all-displays"),
            Mode::LastRegion => String::from("last-region"),
            Mode::Preset(name) => format!("preset:{name}"),
            Mode::SelectAfterDelay(seconds) => format!("delay:{seconds}"),
            Mode::Scroll => String::from("scroll"),
            Mode::Record => String::from("record"),
            Mode::RecordLastRegion => String::from("record-last-region"),
        }
    }

    /// Read a mode written as `to_text` writes it, ignoring case for the fixed names.
    ///
    /// A preset needs a name after its colon and a delay needs a whole number of seconds; both
    /// are errors rather than guessed values.
    pub fn parse(text: &str) -> Result<Mode, String> {
        let text = text.trim();
        if let Some(name) = strip_prefix_ignore_case(text, "preset:") {
            let name = name.trim();
            if name.is_empty() {
                return Err(String::from("a preset mode needs a name after \"preset:\""));
            }
            return Ok(Mode::Preset(String::from(name)));
        }
        if let Some(delay) = strip_prefix_ignore_case(text, "delay:") {
            let delay = delay.trim();
            if delay.is_empty() {
                return Err(String::from(
                    "a delay needs a number of seconds after \"delay:\"",
                ));
            }
            if !delay.bytes().all(|b| b.is_ascii_digit()) {
                return Err(format!(
                    "the delay \"{delay}\" is not a whole number of seconds"
                ));
            }
            let seconds: u32 = delay
                .parse()
                .map_err(|_| format!("the delay \"{delay}\" is too large"))?;
            return Ok(Mode::SelectAfterDelay(seconds));
        }
        match text.to_ascii_lowercase().as_str() {
            "select" => Ok(Mode::Select),
            "window" => Ok(Mode::Window),
            "display" => Ok(Mode::Display),
            "all-displays" => Ok(Mode::AllDisplays),
            "last-region" => Ok(Mode::LastRegion),
            "scroll" => Ok(Mode::Scroll),
            "record" => Ok(Mode::Record),
            "record-last-region" => Ok(Mode::RecordLastRegion),
            _ => Err(format!("unknown mode \"{text}\"")),
        }
    }

    /// Like [`Mode::parse`], but only for modes this version can carry out.
    ///
    /// A delay has bounds ([`crate::delay::SECONDS`]): the key table and `--capture` refuse the
    /// rest with a clear message, while [`Mode::parse`] still reads them so the wire form keeps
    /// working. Whether a preset of the name exists is not known here: the overlay and the
    /// Settings page say so when it does not.
    pub fn parse_available(text: &str) -> Result<Mode, String> {
        match Mode::parse(text)? {
            Mode::SelectAfterDelay(seconds) => {
                crate::delay::milliseconds(seconds).map(|_| Mode::SelectAfterDelay(seconds))
            }
            mode => Ok(mode),
        }
    }

    /// Whether this mode produces a recording rather than a still picture.
    fn is_recording(&self) -> bool {
        matches!(self, Mode::Record | Mode::RecordLastRegion)
    }
}

/// What happens after a screenshot is taken.
///
/// Each key may override the choice in Settings. A recording ignores
/// this, which `check` reports as a problem so the row can be tidied.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum After {
    /// Use the one choice in Settings.
    AsSetting,
    /// Open the toolbar on the overlay so the picture can be marked up in place.
    Annotate,
    /// Copy and save at once, with a thumbnail that can be ignored.
    Quiet,
    /// Copy on selection without a toolbar, card or success notice.
    AutoCopy,
    /// Open the main window with this capture.
    OpenEditor,
}

impl After {
    /// The choice in the settings file's form.
    pub const fn to_text(self) -> &'static str {
        match self {
            After::AsSetting => "as-setting",
            After::Annotate => "annotate",
            After::Quiet => "quiet",
            After::AutoCopy => "auto-copy",
            After::OpenEditor => "open-editor",
        }
    }

    /// Read a choice written as `to_text` writes it, ignoring case.
    pub fn parse(text: &str) -> Result<After, String> {
        let text = text.trim();
        match text.to_ascii_lowercase().as_str() {
            "as-setting" => Ok(After::AsSetting),
            "annotate" => Ok(After::Annotate),
            "quiet" => Ok(After::Quiet),
            "auto-copy" => Ok(After::AutoCopy),
            "open-editor" => Ok(After::OpenEditor),
            _ => Err(format!("unknown after-capture choice \"{text}\"")),
        }
    }
}

/// One row of the table: a key, what it captures and what happens afterwards.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct Row {
    /// The key that starts the capture.
    pub key: Key,
    /// What the capture covers.
    pub mode: Mode,
    /// What happens once the capture exists.
    pub after: After,
}

impl Row {
    /// A row with a key, a mode and an after-capture choice.
    pub const fn new(key: Key, mode: Mode, after: After) -> Row {
        Row { key, mode, after }
    }

    /// The row in the settings file's form, without a line ending.
    ///
    /// An `AsSetting` after-capture choice is left out, because it is the default when the line
    /// has no comma. A line written with it explicitly parses to the same row and is written
    /// back without it.
    pub fn to_text(&self) -> String {
        let mut text = format!("{} = {}", self.key.to_text(), self.mode.to_text());
        if self.after != After::AsSetting {
            text.push_str(", ");
            text.push_str(self.after.to_text());
        }
        text
    }

    /// Read one row such as `Ctrl+Shift+PrintScreen = last-region, quiet`.
    ///
    /// The mode and the after-capture choice are separated by commas; a second comma is an
    /// error rather than ignored. The error is a plain reason without a line number; the table's
    /// `parse` adds that.
    pub fn parse(text: &str) -> Result<Row, String> {
        let (key_text, rest) = text
            .split_once('=')
            .ok_or_else(|| String::from("the line needs a '=' between the key and the mode"))?;
        if rest.contains('=') {
            return Err(String::from("the line has more than one '='"));
        }
        let key = Key::parse(key_text)?;
        let mut fields = rest.split(',');
        let mode_text = fields.next().unwrap_or("").trim();
        if mode_text.is_empty() {
            return Err(String::from("the mode is missing"));
        }
        let mode = Mode::parse_available(mode_text)?;
        let after = match fields.next() {
            None => After::AsSetting,
            Some(field) => {
                let field = field.trim();
                if field.is_empty() {
                    return Err(String::from(
                        "the after-capture part is empty (remove the comma)",
                    ));
                }
                After::parse(field)?
            }
        };
        if fields.next().is_some() {
            return Err(String::from(
                "the line has more than a mode and an after-capture part",
            ));
        }
        Ok(Row { key, mode, after })
    }
}

/// A row that would not work as written.
///
/// `row` is the zero-based index into `KeyTable::rows`, so the Settings page can point at the
/// line that needs changing.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum Problem {
    /// The same key is used by an earlier row.
    DuplicateKey {
        /// The row that repeats the key.
        row: usize,
        /// The first row with this key.
        first: usize,
        /// The key in question.
        key: Key,
    },
    /// A key that types or navigates, with no Control, Alt or Windows key, would swallow that
    /// key in whatever program the user is working in.
    KeyWithoutModifier {
        /// The row with the bare key.
        row: usize,
        /// The key in question.
        key: Key,
    },
    /// An after-capture choice on a row that records, where it has no effect.
    AfterOnRecording {
        /// The recording row with the choice.
        row: usize,
    },
}

/// A line of the settings file kept exactly as it was because this version could not read it.
///
/// `after_rows` says how many readable rows came before it, so `to_text` can put it back in the
/// same place and a newer version's row survives an older version saving the file.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct RawLine {
    after_rows: usize,
    text: String,
}

/// The hotkey table: rows in the order the user arranged them.
///
/// `add`, `set` and `remove` change the rows and do not judge them; `check` is the separate
/// question of what would not work, so the Settings page can show every problem at once.
/// `parse` also keeps every line it could not read, so `to_text` writes those back unchanged at
/// the same place; a newer version's rows are therefore never lost by an older version saving
/// the file.
#[derive(Clone, Debug, Default, Hash, PartialEq, Eq)]
pub struct KeyTable {
    rows: Vec<Row>,
    raw: Vec<RawLine>,
}

impl KeyTable {
    /// An empty table.
    pub const fn new() -> KeyTable {
        KeyTable {
            rows: Vec::new(),
            raw: Vec::new(),
        }
    }

    /// The four rows the design starts with.
    ///
    /// Print Screen selects; `Win+Shift+S` selects; `Win+Shift+R` records; and
    /// `Ctrl+Shift+PrintScreen` takes the last region quietly.
    pub fn defaults() -> KeyTable {
        KeyTable {
            rows: vec![
                Row::new(
                    Key::new(KeyCode::PrintScreen),
                    Mode::Select,
                    After::AsSetting,
                ),
                Row::new(
                    Key::with_mods(KeyCode::S, false, false, true, true),
                    Mode::Select,
                    After::AsSetting,
                ),
                Row::new(
                    Key::with_mods(KeyCode::R, false, false, true, true),
                    Mode::Record,
                    After::AsSetting,
                ),
                Row::new(
                    Key::with_mods(KeyCode::PrintScreen, true, false, true, false),
                    Mode::LastRegion,
                    After::Quiet,
                ),
            ],
            raw: Vec::new(),
        }
    }

    /// The rows, in order.
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// How many rows there are.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// Whether there are no rows.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Add a row at the end and say its index.
    ///
    /// A duplicate key is allowed here so that a pasted or hand-edited table is not silently
    /// changed; `check` reports it.
    pub fn add(&mut self, row: Row) -> usize {
        self.rows.push(row);
        self.rows.len() - 1
    }

    /// Replace the row at `index`, saying whether there was one.
    pub fn set(&mut self, index: usize, row: Row) -> bool {
        match self.rows.get_mut(index) {
            Some(slot) => {
                *slot = row;
                true
            }
            None => false,
        }
    }

    /// Take the row at `index` out, or `None` when there is no such row.
    pub fn remove(&mut self, index: usize) -> Option<Row> {
        if index < self.rows.len() {
            Some(self.rows.remove(index))
        } else {
            None
        }
    }

    /// Every row that would not work, in row order.
    ///
    /// A duplicate key is reported on the later row, naming the first. A key that types or
    /// navigates (a letter, a digit, punctuation, Space, Enter, Tab, Backspace, Delete, Insert,
    /// Escape, an arrow, Home, End, Page Up or Page Down) with no Control, Alt or the Windows key
    /// is reported even when Shift is held, because `Shift+S` still types and `Shift+Tab` still
    /// navigates. Print Screen, Pause, Scroll Lock and the function keys are fine on their own.
    /// An after-capture choice other than `AsSetting` on `Record` or `RecordLastRegion` is
    /// reported because the recording flow does not use it.
    pub fn check(&self) -> Vec<Problem> {
        let mut problems = Vec::new();
        for (index, row) in self.rows.iter().enumerate() {
            if let Some(first) = self.rows[..index]
                .iter()
                .position(|earlier| earlier.key == row.key)
            {
                problems.push(Problem::DuplicateKey {
                    row: index,
                    first,
                    key: row.key,
                });
            }
            let bare = !row.key.ctrl && !row.key.alt && !row.key.win;
            if bare && row.key.code.is_typing_or_navigation() {
                problems.push(Problem::KeyWithoutModifier {
                    row: index,
                    key: row.key,
                });
            }
            if row.mode.is_recording() && row.after != After::AsSetting {
                problems.push(Problem::AfterOnRecording { row: index });
            }
        }
        problems
    }

    /// The table in the settings file's form, one line a row.
    ///
    /// Every line ends with a newline, including the last; an empty table gives an empty
    /// string. Lines that `parse` could not read are written back unchanged in the place they
    /// came from, so a newer version's rows survive. `parse` reads this back to an equal table
    /// with no errors.
    pub fn to_text(&self) -> String {
        let mut text = String::new();
        let last = self.rows.len();
        let mut raw: Vec<&RawLine> = self.raw.iter().collect();
        raw.sort_by_key(|line| line.after_rows.min(last));
        let mut next_raw = 0;
        for position in 0..=last {
            while next_raw < raw.len() && raw[next_raw].after_rows.min(last) == position {
                text.push_str(&raw[next_raw].text);
                text.push('\n');
                next_raw += 1;
            }
            if let Some(row) = self.rows.get(position) {
                text.push_str(&row.to_text());
                text.push('\n');
            }
        }
        text
    }

    /// Read a table from the settings file's form.
    ///
    /// Blank lines and lines whose first `#` starts a comment are skipped; a `#` anywhere in a
    /// row starts a comment, so a preset name cannot contain one. Windows and Unix line endings
    /// both work. A line that cannot be read is left out of the rows, kept verbatim, and
    /// reported in `errors` with its one-based line number and a plain reason; the lines that
    /// could be read are still returned, so one bad line does not lose the whole table. Duplicate
    /// keys are not a parse error: the file is read as written and `check` reports them.
    pub fn parse(text: &str) -> Parsed {
        let mut table = KeyTable::new();
        let mut errors = Vec::new();
        for (index, raw) in text.lines().enumerate() {
            let line = index + 1;
            let content = match raw.split_once('#') {
                Some((before, _)) => before,
                None => raw,
            };
            let content = content.trim();
            if content.is_empty() {
                continue;
            }
            match Row::parse(content) {
                Ok(row) => {
                    table.add(row);
                }
                Err(reason) => {
                    errors.push(ParseError { line, reason });
                    table.raw.push(RawLine {
                        after_rows: table.rows.len(),
                        text: String::from(raw),
                    });
                }
            }
        }
        Parsed { table, errors }
    }
}

/// What `KeyTable::parse` found: the rows it could read and the lines it could not.
///
/// The unreadable lines are already inside `table`, so `table.to_text()` writes them back
/// unchanged; `errors` is what the Settings page shows so the user can correct or remove them.
#[derive(Clone, Debug, Default, Hash, PartialEq, Eq)]
pub struct Parsed {
    /// The rows that could be read, with the unreadable lines kept for writing back.
    pub table: KeyTable,
    /// One entry per line that could not be read, in line order.
    pub errors: Vec<ParseError>,
}

/// A line of the settings file that could not be read.
///
/// `line` counts every physical line from one, including the blank and comment lines before it,
/// so it points at the text the user sees.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct ParseError {
    /// The one-based line number.
    pub line: usize,
    /// Why the line could not be read, in plain words.
    pub reason: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.reason)
    }
}

impl std::error::Error for ParseError {}

/// Remove a prefix from the start of `text`, ignoring ASCII case.
///
/// Returns `None` when the prefix is not there, and never cuts a multi-byte character.
fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        text.get(prefix.len()..)
    } else {
        None
    }
}

#[cfg(test)]
#[path = "keytable_tests.rs"]
mod tests;
