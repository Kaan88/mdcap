//! Taking the Windows screenshot keys: the two registry values, the backup file, and what the
//! user is told.
//!
//! Route (a) of DESIGN.md open question 1, as spike S3 applied and undid it:
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced\DisabledHotkeys` set to
//! `SR` (Explorer leaves every Win+S and Win+R combination alone, after it restarts) and
//! `HKCU\Control Panel\Keyboard\PrintScreenKeyForSnippingEnabled` set to 0 (Print Screen no
//! longer opens Snipping Tool). Before the values are changed, the old ones are written to
//! `%LOCALAPPDATA%\mdcap\takeover-backup.txt` in S3's format, one value a line:
//!
//! ```text
//! Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced<TAB>DisabledHotkeys<TAB>absent
//! Control Panel\Keyboard<TAB>PrintScreenKeyForSnippingEnabled<TAB>dword:1
//! ```
//!
//! where the last field is `absent`, `dword:<n>` or `sz:<text>`. Giving the keys back writes
//! those values again (deleting a value that was absent) and removes the file only when every
//! value was restored.
//!
//! Deliberately not here: reading or writing the registry and restarting Explorer. Those are the
//! system edge's, and only on the user's explicit choice.

/// A registry value as read or as it should be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Val {
    /// The value does not exist.
    Absent,
    /// A `REG_DWORD`.
    Dword(u32),
    /// A `REG_SZ`.
    Sz(String),
}

impl Val {
    /// The value as the backup file writes it: `absent`, `dword:<n>` or `sz:<text>`.
    pub fn to_field(&self) -> String {
        match self {
            Val::Absent => String::from("absent"),
            Val::Dword(d) => format!("dword:{d}"),
            Val::Sz(s) => format!("sz:{s}"),
        }
    }

    /// Read a field written by [`Val::to_field`]; `None` for anything else, including a
    /// `dword:` that is not a number. A bare text with no prefix is read as `REG_SZ`, as S3's
    /// undo did.
    pub fn from_field(field: &str) -> Option<Val> {
        if field == "absent" {
            Some(Val::Absent)
        } else if let Some(d) = field.strip_prefix("dword:") {
            d.trim().parse().ok().map(Val::Dword)
        } else {
            Some(Val::Sz(String::from(
                field.strip_prefix("sz:").unwrap_or(field),
            )))
        }
    }

    /// The value for a person: `absent`, `REG_DWORD 0` or `REG_SZ "SR"`.
    pub fn show(&self) -> String {
        match self {
            Val::Absent => String::from("absent"),
            Val::Dword(d) => format!("REG_DWORD {d}"),
            Val::Sz(s) => format!("REG_SZ \"{s}\""),
        }
    }
}

/// Why a registry value could not be read, as opposed to being absent.
pub type Unreadable = String;

/// `ERROR_SUCCESS`, `ERROR_FILE_NOT_FOUND` and `ERROR_MORE_DATA` as `RegGetValueW` returns them.
pub const READ_OK: u32 = 0;
/// The value (or its key) does not exist.
pub const READ_NOT_FOUND: u32 = 2;
/// The buffer was too small.
pub const READ_MORE_DATA: u32 = 234;
/// `REG_SZ`.
pub const TYPE_SZ: u32 = 1;
/// `REG_DWORD`.
pub const TYPE_DWORD: u32 = 4;

/// What one `RegGetValueW` call says about a value: `result` is its return code, `kind` the
/// type it reported and `data` the bytes it wrote.
///
/// Not found is [`Val::Absent`]. Any other error, data too long, a type other than `REG_SZ` and
/// `REG_DWORD`, or a `REG_DWORD` that is not four bytes is unreadable: the takeover must then
/// change nothing, because it could not save what it would overwrite.
pub fn classify(result: u32, kind: u32, data: &[u8]) -> Result<Val, Unreadable> {
    match result {
        READ_OK => {}
        READ_NOT_FOUND => return Ok(Val::Absent),
        READ_MORE_DATA => return Err(String::from("the value is longer than expected")),
        other => return Err(format!("the registry refused to read it (error {other})")),
    }
    match kind {
        TYPE_DWORD if data.len() == 4 => Ok(Val::Dword(u32::from_le_bytes([
            data[0], data[1], data[2], data[3],
        ]))),
        TYPE_DWORD => Err(String::from("a REG_DWORD that is not four bytes long")),
        TYPE_SZ => {
            let units: Vec<u16> = data
                .chunks(2)
                .map(|c| u16::from_le_bytes([c[0], *c.get(1).unwrap_or(&0)]))
                .collect();
            Ok(Val::Sz(
                String::from_utf16_lossy(&units)
                    .trim_end_matches('\0')
                    .to_string(),
            ))
        }
        other => Err(format!(
            "it has registry type {other}, not REG_SZ or REG_DWORD"
        )),
    }
}

/// The backup to save before taking the keys, from the reads of each change's value (in the
/// order of [`changes`]); refused, naming the value, when any could not be read, so nothing is
/// changed then.
pub fn plan_apply(reads: &[Result<Val, Unreadable>]) -> Result<Vec<Saved>, String> {
    let all = changes();
    if reads.len() != all.len() {
        return Err(String::from("not every value was read"));
    }
    all.iter()
        .zip(reads)
        .map(|(c, r)| match r {
            Ok(old) => Ok(Saved {
                key: String::from(c.key),
                value: String::from(c.value),
                old: old.clone(),
            }),
            Err(why) => Err(format!(
                "Nothing was changed: HKCU\\{}\\{} could not be read ({why}), so it could not be saved for undo.",
                c.key, c.value
            )),
        })
        .collect()
}

/// One registry value the takeover changes, under `HKEY_CURRENT_USER`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// The key's path under `HKEY_CURRENT_USER`.
    pub key: &'static str,
    /// The value's name.
    pub value: &'static str,
    /// What the takeover sets it to.
    pub new: Val,
    /// What that does, in plain words.
    pub effect: &'static str,
}

/// Explorer's advanced settings key.
pub const ADVANCED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced";
/// The keyboard settings key.
pub const KEYBOARD: &str = r"Control Panel\Keyboard";

/// The two values route (a) changes, exactly as S3's `apply-takeover` did.
pub fn changes() -> Vec<Change> {
    vec![
        Change {
            key: ADVANCED,
            value: "DisabledHotkeys",
            new: Val::Sz(String::from("SR")),
            effect: "Explorer stops handling Win+S and Win+R and their Shift forms (so Win+S Search and Win+R Run stop working while mdcap holds them)",
        },
        Change {
            key: KEYBOARD,
            value: "PrintScreenKeyForSnippingEnabled",
            new: Val::Dword(0),
            effect: "Print Screen no longer opens Snipping Tool",
        },
    ]
}

/// What the takeover writes for a change, given the value that is there: the letters are
/// added to any other Explorer shortcuts the user had already disabled.
pub fn desired(change: &Change, previous: &Val) -> Val {
    match (&change.new, previous) {
        (Val::Sz(want), Val::Sz(existing)) => {
            let mut merged = existing.clone();
            for letter in want.chars() {
                if !merged.contains(letter) {
                    merged.push(letter);
                }
            }
            Val::Sz(merged)
        }
        _ => change.new.clone(),
    }
}

/// Whether two `DisabledHotkeys` values disable the same Explorer shortcuts: each letter
/// counts once and their order does not matter (`RS` is `SR`). Any other value compares
/// exactly, and absence is never a set of letters.
pub fn same_letters(live: &Val, other: &Val) -> bool {
    match (live, other) {
        (Val::Sz(a), Val::Sz(b)) => {
            let letters = |text: &str| text.chars().collect::<std::collections::BTreeSet<char>>();
            letters(a) == letters(b)
        }
        _ => live == other,
    }
}

/// The two values as a set of [`crate::owned`]: its journal is `takeover-backup.txt`.
pub fn set() -> crate::owned::Set {
    crate::owned::Set {
        name: "Windows capture keys",
        targets: changes()
            .into_iter()
            .map(|change| crate::owned::Target {
                key: change.key.into(),
                value: change.value.into(),
                same: if matches!(change.new, Val::Sz(_)) {
                    same_letters
                } else {
                    crate::owned::exact
                },
                plan: Box::new(move |live: &Val| Ok((live.clone(), desired(&change, live)))),
                adopt: None,
            })
            .collect(),
        legacy: Some(legacy),
    }
}

/// A line [`crate::sys`] puts before a backup of an earlier format when that build had begun
/// to give the keys back.
pub const LEGACY_RESTORING: &str = "# restoring";

/// Read a backup written before the journal: the original values, one a line, and (from a
/// later build) the values written, as `# applied` lines.
///
/// The first builds wrote exactly [`Change::new`] over whatever was there (`SR` over `X`), a
/// later one merged (`XSR`), and neither recorded how far it got. So every value is taken as
/// applied, with the written value the live registry confirms where two were possible. A
/// live value that then differs is a conflict by [`crate::owned`]'s rules, and one that is
/// the original again is simply given back without a write.
pub fn legacy(text: &str, live: &[Val]) -> Option<Vec<crate::owned::Entry>> {
    use crate::owned::{Entry, Step};
    let (original, bad) = read_backup(text);
    if !bad.is_empty() || !complete_backup(&original) {
        return None;
    }
    let applied_lines: Vec<&str> = text
        .lines()
        .filter_map(|line| line.strip_prefix("# applied\t"))
        .collect();
    let applied = if applied_lines.is_empty() {
        None
    } else {
        let (applied, bad) = read_backup(&applied_lines.join("\n"));
        if !bad.is_empty() || !complete_backup(&applied) {
            return None;
        }
        Some(applied)
    };
    let step = if text.lines().any(|line| line == LEGACY_RESTORING) {
        Step::Restoring
    } else {
        Step::Applied
    };
    changes()
        .iter()
        .zip(live)
        .map(|(change, live)| {
            let saved = original
                .iter()
                .find(|saved| saved.key == change.key && saved.value == change.value)?;
            let written = match &applied {
                Some(applied) => applied
                    .iter()
                    .find(|saved| saved.key == change.key && saved.value == change.value)?
                    .old
                    .clone(),
                None => {
                    let merged = desired(change, &saved.old);
                    if live == &merged {
                        merged
                    } else {
                        change.new.clone()
                    }
                }
            };
            Some(Entry {
                key: saved.key.clone(),
                value: saved.value.clone(),
                step,
                original: saved.old.clone(),
                written,
            })
        })
        .collect()
}

/// One line of the backup: where the value lives and what it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    /// The key's path under `HKEY_CURRENT_USER`.
    pub key: String,
    /// The value's name.
    pub value: String,
    /// What it was before the takeover.
    pub old: Val,
}

/// The backup file's text for these saved values, one line each, ending in `\n`.
pub fn write_backup(saved: &[Saved]) -> String {
    saved
        .iter()
        .map(|s| format!("{}\t{}\t{}\n", s.key, s.value, s.old.to_field()))
        .collect()
}

/// Read a backup file's text. Lines that are blank or start with `#` are skipped; a line without
/// three tab-separated fields, or with an unreadable value, is returned in the second list with
/// its one-based number, and the readable ones are still returned.
pub fn read_backup(text: &str) -> (Vec<Saved>, Vec<usize>) {
    let mut saved = Vec::new();
    let mut bad = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(3, '\t');
        match (parts.next(), parts.next(), parts.next()) {
            (Some(key), Some(value), Some(field)) if !key.is_empty() && !value.is_empty() => {
                match Val::from_field(field) {
                    Some(old) => saved.push(Saved {
                        key: String::from(key),
                        value: String::from(value),
                        old,
                    }),
                    None => bad.push(i + 1),
                }
            }
            _ => bad.push(i + 1),
        }
    }
    (saved, bad)
}

/// Require each takeover value exactly once before any registry write.
pub fn complete_backup(saved: &[Saved]) -> bool {
    let known = changes();
    saved.len() == known.len()
        && known.iter().all(|c| {
            saved
                .iter()
                .filter(|s| c.key == s.key && c.value == s.value)
                .count()
                == 1
        })
}

/// The message box text before taking the keys: what changes (with the values now), that
/// Explorer must restart, the three buttons, and how to undo.
pub fn take_text(now: &[Result<Val, Unreadable>]) -> String {
    let mut text = String::from(
        "mdcap will change two settings of your Windows account (no administrator rights, other users are not affected):\n\n",
    );
    for (change, now) in changes()
        .iter()
        .zip(now.iter().map(Some).chain(std::iter::repeat(None)))
    {
        let shown = match now {
            Some(Ok(v)) => v.show(),
            Some(Err(why)) => format!("unreadable ({why})"),
            None => Val::Absent.show(),
        };
        text.push_str(&format!(
            "\u{2022} {}\\{}: {} \u{2192} {}\n   {}\n",
            change.key,
            change.value,
            shown,
            change.new.show(),
            change.effect
        ));
    }
    text.push_str(
        "\nThe old values are saved first, so they can be put back.\n\n\
         Windows Explorer reads these only when it starts, so it must be restarted (the taskbar \
         disappears for a moment and open Explorer windows close), or you sign out and in.\n\n\
         Yes: change them and restart Explorer now.\n\
         No: change them; I will restart Explorer or sign out later.\n\
         Cancel: change nothing.\n\n\
         To undo: tray menu \u{2192} \"Give the Windows keys back\u{2026}\", or run mdcap.exe --restore, then restart Explorer.",
    );
    text
}

/// The message box text before giving the keys back: what is restored and that Explorer must
/// restart, with the same three buttons.
pub fn give_back_text(saved: &[Saved]) -> String {
    let mut text =
        String::from("mdcap will put back the values it saved before taking the keys:\n\n");
    for s in saved {
        text.push_str(&format!(
            "\u{2022} {}\\{} \u{2192} {}\n",
            s.key,
            s.value,
            s.old.show()
        ));
    }
    text.push_str(
        "\nWindows Explorer must be restarted for this to take effect.\n\n\
         Yes: put them back and restart Explorer now.\n\
         No: put them back; I will restart Explorer or sign out later.\n\
         Cancel: change nothing.",
    );
    text
}

/// What to do by hand if the backup file is lost: the two `reg delete` lines that return both
/// values to the Windows defaults.
pub fn manual_undo() -> String {
    changes()
        .iter()
        .map(|c| format!("reg delete \"HKCU\\{}\" /v {} /f\n", c.key, c.value))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_round_trip_and_nonsense_is_refused() {
        for v in [
            Val::Absent,
            Val::Dword(0),
            Val::Dword(u32::MAX),
            Val::Sz(String::from("S\tR")),
        ] {
            assert_eq!(Val::from_field(&v.to_field()), Some(v));
        }
        assert_eq!(Val::from_field("dword:x"), None);
        assert_eq!(Val::from_field("dword:"), None);
        assert_eq!(
            Val::from_field("plain"),
            Some(Val::Sz(String::from("plain")))
        );
        assert_eq!(Val::from_field("sz:"), Some(Val::Sz(String::new())));
    }

    #[test]
    fn the_changes_are_s3s_two_values() {
        let c = changes();
        assert_eq!(c.len(), 2);
        assert_eq!(
            (c[0].key, c[0].value, &c[0].new),
            (ADVANCED, "DisabledHotkeys", &Val::Sz(String::from("SR")))
        );
        assert_eq!(
            (c[1].key, c[1].value, &c[1].new),
            (KEYBOARD, "PrintScreenKeyForSnippingEnabled", &Val::Dword(0))
        );
    }

    #[test]
    fn a_backup_reads_back_to_what_was_written_in_s3s_format() {
        let saved = vec![
            Saved {
                key: String::from(ADVANCED),
                value: String::from("DisabledHotkeys"),
                old: Val::Absent,
            },
            Saved {
                key: String::from(KEYBOARD),
                value: String::from("PrintScreenKeyForSnippingEnabled"),
                old: Val::Dword(1),
            },
        ];
        let text = write_backup(&saved);
        assert_eq!(
            text,
            "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced\tDisabledHotkeys\tabsent\n\
             Control Panel\\Keyboard\tPrintScreenKeyForSnippingEnabled\tdword:1\n"
        );
        assert_eq!(read_backup(&text), (saved.clone(), vec![]));
        assert_eq!(read_backup(&text.replace('\n', "\r\n")).0, saved);
        assert!(complete_backup(&saved));
        assert!(!complete_backup(&saved[..1]));
        assert!(!complete_backup(&[saved[0].clone(), saved[0].clone()]));
    }

    #[test]
    fn a_damaged_backup_keeps_the_good_lines_and_names_the_bad_ones() {
        let text = "# comment\n\nA\tB\tdword:zz\nonly one field\nK\tV\tsz:x\n\tV\tabsent\n";
        let (saved, bad) = read_backup(text);
        assert_eq!(
            saved,
            vec![Saved {
                key: String::from("K"),
                value: String::from("V"),
                old: Val::Sz(String::from("x"))
            }]
        );
        assert_eq!(bad, vec![3, 4, 6]);
        assert!(
            !complete_backup(&saved),
            "an edited file naming another value is refused"
        );
        assert_eq!(read_backup(""), (vec![], vec![]));
    }

    #[test]
    fn classify_tells_absent_from_unreadable() {
        assert_eq!(classify(READ_NOT_FOUND, 0, &[]), Ok(Val::Absent));
        assert_eq!(
            classify(READ_OK, TYPE_DWORD, &1u32.to_le_bytes()),
            Ok(Val::Dword(1))
        );
        let sr: Vec<u8> = "SR\0".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(
            classify(READ_OK, TYPE_SZ, &sr),
            Ok(Val::Sz(String::from("SR")))
        );
        assert!(classify(READ_MORE_DATA, 0, &[]).is_err());
        assert!(classify(5, 0, &[]).is_err(), "access denied is not absent");
        assert!(
            classify(READ_OK, 3, &[1, 2]).is_err(),
            "REG_BINARY is refused"
        );
        assert!(classify(READ_OK, TYPE_DWORD, &[1, 2]).is_err());
        assert_eq!(
            classify(READ_OK, TYPE_SZ, &[0x41]),
            Ok(Val::Sz(String::from("A")))
        );
    }

    #[test]
    fn the_takeover_is_refused_when_any_value_could_not_be_read() {
        let ok = plan_apply(&[Ok(Val::Absent), Ok(Val::Dword(1))]).unwrap();
        assert_eq!(ok[1].old, Val::Dword(1));
        assert_eq!(ok[0].value, "DisabledHotkeys");
        let refused = plan_apply(&[Ok(Val::Absent), Err(String::from("denied"))]).unwrap_err();
        assert!(
            refused.contains("Nothing was changed")
                && refused.contains("PrintScreenKeyForSnippingEnabled")
        );
        assert!(plan_apply(&[Ok(Val::Absent)]).is_err());
        assert!(take_text(&[Err(String::from("denied"))]).contains("unreadable (denied)"));
    }

    #[test]
    fn the_texts_say_what_changes_how_to_restart_and_how_to_undo() {
        let text = take_text(&[Ok(Val::Absent)]);
        assert!(text.contains("DisabledHotkeys: absent \u{2192} REG_SZ \"SR\""));
        assert!(text.contains("PrintScreenKeyForSnippingEnabled: absent \u{2192} REG_DWORD 0"));
        assert!(text.contains("restart Explorer now"));
        assert!(text.contains("--restore"));
        let back = give_back_text(&[Saved {
            key: String::from("K"),
            value: String::from("V"),
            old: Val::Dword(1),
        }]);
        assert!(back.contains("K\\V \u{2192} REG_DWORD 1"));
        assert_eq!(manual_undo().lines().count(), 2);
    }
}
