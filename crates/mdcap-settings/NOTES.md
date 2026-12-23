# Settings foundation decisions

The store uses `%APPDATA%\mdcap\settings.txt` with one `name=value` per line. Values can
percent-encode control bytes, non-ASCII UTF-8 bytes and percent signs. The `keys` value contains the
existing key-table text. The typed settings are a view of the raw records. Saves replace changed
fields in place and append absent fields, adding a separator after an unterminated last line when
needed. Untouched bytes retain their order, including the BOM, comments, blank lines, line endings,
and all occurrences of unknown fields.

`load` only reads. The first successful write creates a missing file or migrates version 0 to
version 1. For these two cases the view includes `keys.txt` if a key table is absent, and the
first write persists that import. The first nonblank, non-comment record after an optional
UTF-8 BOM must be a valid, supported version header. Duplicate known fields and undecodable field names
also make it read-only. The readable fields are still available and callers log the warnings.
An invalid value warns independently and retains its original record. An edit to that field is
refused unless the caller names it in `update_resetting`. Explicit resets save the named fields
even when their typed values equal the current view. The packed key table retains the original
legacy bytes, including unreadable rows. A damaged row gets a line-numbered warning while other
readable bindings, including those with damaged inline comments, still load.

Writers hold a per-directory named mutex across read-modify-write. A thread-local guard rejects
recursive mutation of the same canonical store directory. Each writer creates and flushes an
exclusive temporary file beside the target, then re-reads each legacy source it consulted and
the target. The writer checks presence, content hashes and bytes against the original snapshot
immediately before calling `MoveFileExW`. A mismatch returns `WouldBlock` so the caller can retry
the edit against a fresh snapshot. An external editor that ignores the mutex can still write in
the small window between each file's final read and replacement. The read handles are closed
before replacement. A filesystem change notification handle
permits event-driven reload without a timer or a persistent worker thread.

The later DESIGN.md recording decision supersedes the earlier FEATURES.md AV1 default: H.264,
60 fps, sound off, pointer on, countdown on, variable rate, SDR. High quality and normal
4:2:0 colour are the recording defaults. Screenshot save defaults to PNG. Where no numeric
picture quality or lossless choice is specified, neither is overridden (the encoder chooses).
Windows key takeover and startup with Windows are initially on; neither changes Windows merely
by reading settings. The installer startup task is checked by default. Theme follows the system;
the main-window design specifies acrylic chrome.
The startup update check is a safety field: undecided in a file without the record (every upgrade
from 0.5.0, which never wrote it), on in a new installation, and `Loaded::check_updates_at_start`
is what the resident asks. Pins are left out of captures and are not restored at startup.
Size presets start empty because none are specified. Folder paths left empty use the Windows known
Pictures/Screenshots and Videos/Screen Recordings folders. Folder copy is on for all captures.
There is no age and no size limit until the user chooses one, and a screenshot that was cancelled
has a limit of a day; starred captures are always protected by the existing retention rule. Limits
delete nothing by themselves: cleanup needs an explicit `library_cleanup=true`, which nothing but the
user's yes in Settings writes, and a valid record for each limit beside it (`Loaded::cleanup`). A
save that turns it on therefore states every limit the file leaves out, "none" (0) included; one that
is damaged stays as it is, and one that goes missing later is not filled in by another save, so the
cleaning is held back until the user has answered a question that names all of them. A minimum age
under a day reads as a day. Silent recording stop is off (the trim editor opens).

Settings integration: call `Store::subscribe` before the first snapshot, then join its reload worker
handle to the resident wait set; log its warnings and register keys after the worker completes.
Use `Settings::resolve_after` when dispatching screenshots. On a directory signal, rearm the watcher
first and use `reload_settings_for_resident` to start an off-thread reload. Never join the worker
until its handle signals. Serialize reloads and remember a signal received during a reload, then
reload again after it completes. Retire a watcher whose rearm fails and surface the error. Compare
settings on reload because other files in the directory also signal it; re-register changed keys and
expose actual Windows registration failures in their rows. The app page uses `Store::update` for read-modify-write,
log load warnings, and listen for the same notification. The picker should call
`Store::import_recording_choices_once(library_root)` before reading choices, then use
`RecordingSettings::options` and `RecordingSettings::remember` with `Store::update`. Legacy import
fills only fields with valid entries in the legacy picker file and no existing settings record or
legacy edit marker. A persisted reset counts as an existing record. Until that branch lands its
existing choices remain independent. The resident must use the existing registry backup and
verification path to verify Windows takeover state.

The concrete dispatch points are `sys/resident.rs` before it sends the `shot` command and the
standalone `shot.rs` argument path, before its quiet and open-editor comparisons. Resolve with the
cached settings there, including `AsSetting` supplied by tray commands. Never read the file on the
hotkey path. Queue the worker's `Loaded::warnings` in the resident log after it completes.
Rearm the watcher before reloading; file-name notifications also occur for the temporary file, so
the next signal must be handled even if the first reload still sees the previous version.
