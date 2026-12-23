//! The resident program of mdcap, `mdcap.exe`: the tray icon, the hotkeys, the system's
//! notifications, and the standby capture child.
//!
//! It is small on purpose (DESIGN.md, "Programs"): raw Win32 only, no toolkit, no fonts, no
//! painter and no graphics library, because in S1 the first window of a process with `dxgi.dll`
//! loaded committed a 51 MiB private region on the owner's PC. Everything that draws is in
//! `mdcap-app.exe`, which the resident keeps started and asleep as the standby `shot` child.
//!
//! The decisions are pure modules with tests: [`standby`] (the child's life as a reducer: events
//! in, actions out, with the gap and back-off rules), [`keys`] (rows and their registration),
//! [`menu`] (the tray menu as data), [`logline`] (log lines and rotation), [`takeover`] (the
//! Windows keys' registry values and backup file), [`pe`] (the import check), [`icon`] (the tray
//! picture), [`args`] (the command line and the requests between instances) and [`status`] (the
//! `--status` file), [`cleanup`] (when a cleanup pass is owed). [`sys`] is the thin system edge that carries them out.

pub mod args;
pub mod cleanup;
pub mod icon;
pub mod keys;
pub mod logline;
pub mod menu;
pub mod owned;
pub mod pe;
pub mod pins;
pub mod standby;
pub mod startup;
pub mod status;
pub mod take;
pub mod takeover;
pub mod update;

#[cfg(windows)]
pub mod sys;

pub mod recording;
#[cfg(windows)]
mod recovery;
