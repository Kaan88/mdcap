# Settings foundation decisions

The store uses `%APPDATA%\mdcap\settings.txt`: UTF-8, one `name=value` per line, with
`version=1` and percent-encoded control bytes, non-ASCII UTF-8 bytes and percent signs. The `keys` value contains the
existing key-table text; other names mirror the typed fields. Unknown fields survive updates.
Version 0 migrates to version 1, importing `keys.txt` when it has no key table. If settings are
absent, the same import occurs once on creation. A missing or invalid version is loaded read-only;
a newer version is refused so it cannot be overwritten. Invalid individual values produce warnings
and fall back independently. Callers log the warnings returned by `load` and `update`.

Writers hold a per-directory named mutex across read-modify-write, create an exclusive temporary
file in the same directory, flush it, then replace the target with `MoveFileExW`. A filesystem
change notification handle permits event-driven reload without a timer or a resident worker thread.

The later DESIGN.md recording decision supersedes the earlier FEATURES.md AV1 default: H.264,
60 fps, sound off, pointer on, countdown on, variable rate, SDR. High quality and normal
4:2:0 colour are the recording defaults. Screenshot save defaults to PNG. Where no numeric
picture quality or lossless choice is specified, neither is overridden (the encoder chooses).
Windows key takeover and startup with Windows are initially off; neither changes Windows merely
by reading settings. Theme follows the system; the main-window design specifies acrylic chrome.
The design requests a startup update check; it is enabled. Pins are not restored at startup.
Size presets start empty because none are specified. Folder paths left empty use the Windows known
Pictures/Screenshots and Videos/Screen Recordings folders. Folder copy is on for all captures.
Retention is 90 days, 20 decimal GB, and one day for unused captures; starred captures are always
protected by the existing retention rule. Silent recording stop is off (the trim editor opens).

Settings integration: the resident should load the store before registering keys, log its warnings,
use `Settings::resolve_after` when dispatching screenshot requests, and re-register keys when the
store's directory notification is signalled. The watcher handle can join the existing Windows wait
loop and is rearmed after each notification; reload and compare settings because other files in the
directory also signal it. The app settings page should use `Store::update` for read-modify-write,
log load warnings, and listen for the same notification. The picker should call
`Store::import_recording_choices_once(library_root)` before reading choices, then use
`RecordingSettings::options` and `RecordingSettings::remember` with `Store::update`. If a recording
preference was already edited in the store, the legacy import will not overwrite it. Until that
branch lands its existing choices remain independent. Windows takeover state is a requested preference, not proof
of registry state; the resident must use the existing registry backup and verification path.

The concrete dispatch points are `sys/resident.rs` before it sends the `shot` command and the
standalone `shot.rs` argument path, before its quiet and open-editor comparisons. Resolve with the
cached settings there, including `AsSetting` supplied by tray commands. Never read the file on the
hotkey path. `load_settings_for_resident` queues recovery warnings in the existing resident log.
Rearm the watcher before reloading; file-name notifications also occur for the temporary file, so
the next signal must be handled even if the first reload still sees the previous version.
