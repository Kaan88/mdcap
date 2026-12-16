//! Starting at sign-in: the one `Run` value, as a set of [`crate::owned`].
//!
//! The value's name is fixed and its data is this installation's `mdcap.exe`, quoted. Turning
//! the setting on writes it only where there is no value; turning it off removes it only
//! when it is this installation's command. A value that holds anything else belongs to
//! someone else (another installation, or the user's own edit) and is never touched.

use std::path::Path;

use crate::{
    owned::{Set, Target},
    takeover::Val,
};

/// The key under `HKEY_CURRENT_USER`.
pub const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// The value's name.
pub const NAME: &str = "mdcap";

/// Whether a `Run` value is this installation's command, quoted or not.
pub fn is_command(value: &Val, executable: &str) -> bool {
    matches!(value, Val::Sz(text) if text.trim_matches('"').eq_ignore_ascii_case(executable))
}

/// The set for this executable; refused for a path that is not text.
pub fn set(executable: &Path) -> Result<Set, String> {
    let executable = executable
        .to_str()
        .ok_or("Invalid startup executable path")?
        .to_owned();
    let command = Val::Sz(format!("\"{executable}\""));
    let take = {
        let (executable, command) = (executable.clone(), command.clone());
        move |live: &Val| match live {
            Val::Absent => Ok((Val::Absent, command.clone())),
            // Already this installation's command: nothing to write, and off removes it.
            live if is_command(live, &executable) => Ok((Val::Absent, live.clone())),
            _ => Err(String::from(
                "The mdcap Run value holds a different command; it was kept",
            )),
        }
    };
    let adopt = move |live: &Val| {
        if is_command(live, &executable) {
            Ok((Val::Absent, live.clone()))
        } else {
            Err(String::new())
        }
    };
    Ok(Set {
        name: "Start at sign-in",
        targets: vec![Target {
            key: KEY.into(),
            value: NAME.into(),
            plan: Box::new(take),
            adopt: Some(Box::new(adopt)),
            same: crate::owned::exact,
        }],
        legacy: None,
    })
}
