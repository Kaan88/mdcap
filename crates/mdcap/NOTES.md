# mdcap (the resident): notes

`crates\mdcap` builds `mdcap.exe`, the resident program of DESIGN.md "Programs", and
`mdcap-fake-app.exe`, a stand-in for `mdcap-app.exe` used by the tests and `--selftest`.
Status: built and self-tested on the owner's PC on 2026-12-04 (two rounds; the second fixed the
twelve defects of an independent review). Not yet used by a person, and not yet run against the
real `mdcap-app.exe`.

## For the author of `mdcap-app`: the argument forms the resident uses

| Command line | Started | When |
|---|---|---|
| `mdcap-app.exe shot --standby` | in the resident's kill-on-close job, no window, stdin and stdout piped | at start, and after each `done` or failure |
| `mdcap-app.exe recover-recordings --ack-offer` | in the resident's kill-on-close job, below-normal priority, stdin and stdout piped | after the first standby-ready event |
| `mdcap-app.exe ui --open <capture id>` | **outside** the job, no inherited handles | the shot child said `done <id> opened-in-editor`, or the user opens a recovered clip |
| `mdcap-app.exe pin --add <capture id>` | **outside** the job, no inherited handles | the shot child said `done <id> pinned` |
| `mdcap-app.exe pin --restore` | **outside** the job, no inherited handles | the first settings reading has "Bring pins back at start" on |

The resident starts `pin --add` every time; a `pin` process already running takes
the id over from the new one (single instance in the `pin` role itself). Both `pin` forms and `ui`
get `--library` and `--instance` for a named resident. `sys/pins.rs` holds both ends of what the two
say: the list in shared memory, read when the menu opens (`pins.rs` turns it into the submenu), the
posted orders, and the plain `WM_CLOSE` a quit and Setup send. None of these waits. The `ui` and `pin`
processes must survive the resident quitting or crashing, so they are never put in the job (the
resident also asks to break away from any job it runs in itself, where that is allowed). Words
come from `mdcap_proto::args` where they exist (`ui`, `pin`); `--open` and `--add` are defined
here (`standby::Role::args`).

What the resident expects of a `shot` child: `ready` within 15 s of its start; `visible` within
5 s of the `shot` line; then no limit until `done` (the user may aim for minutes). After `done` or
`failed` the capture is over for the resident: it starts the next standby child at once and the
old child may linger (fading its notice pill) but is killed if it is still alive 10 s later.
Exiting before either of them counts as a failure.

A lingering child can stay longer by saying why (`mdcap_proto::Stay`). `staying in-use` moves its
end to 60 s from then; the child repeats it every 20 s while the user is at the card. `staying
notice` takes the end away: the child's work is done and somebody is to read what went wrong. Such
a child is killed when a capture is sent (before the `shot` line, because it can hold `Esc`), when
it says so during one, and by a quit, which it does not hold up. Nor does it hold up the library's
cleanup. No timer runs for it.

## What is built

- **Key table.** `%APPDATA%\mdcap\keys.txt` (or `--keys`) read with `KeyTable::parse`; a missing
  file gives `KeyTable::defaults()` and is not written. A duplicate key is not registered (reason
  kept); a bare key or an after-choice on a recording is registered and noted in the log. Every
  other row is registered with `RegisterHotKey(MOD_NOREPEAT)` on the hidden top-level window;
  per row the state is kept (`registered`, or `refused: 0x… text`).
- **Notifications.** `WM_POWERBROADCAST` resume, WTS unlock and `TaskbarCreated`: the icon is put
  back and every row is unregistered and registered again, as S3's `watch` does, each result
  logged.
- **Tray.** `Shell_NotifyIconW` with `NOTIFYICON_VERSION_4`; a camera icon drawn in code
  (`icon.rs`) at 16/20/24/32 px **for the tray window's DPI** (`GetDpiForWindow`), drawn again on
  `WM_DPICHANGED` and after `TaskbarCreated` when the size changes; made with
  `CreateIconFromResourceEx`, so no GDI call, no icon file, no resource compiler. An amber dot and
  a tooltip say why when a key was refused or the capture child failed. Left click: capture as
  the first `select` row. Right click: the native menu (`TrackPopupMenuEx`), with the foreground
  rule explained in a comment on `show_menu`; the capture path never takes focus.
- **Capture children** (pure reducer `standby.rs`: events in, actions out; each child has an id,
  so late lines from a finished child are recognised). The rules are in the module doc and the
  section above; also: a press while a capture waits for a starting child, or between `shot` and
  `done`, is ignored and logged; failures are replaced at once, then after 1 s, then not at all
  after three in a row (tray warning; the next hotkey retries). The count goes back to zero when
  a ready child serves a key, so isolated deaths days apart never add up. The warning is lowered
  when a capture becomes visible.
- **Hot path.** On `WM_HOTKEY` the counter is read first, the `shot` line is written to the pipe,
  and only then are log lines queued. The log is a queue in memory written after each wake-up's
  work is done (`sys/log.rs`): no disk between the key and the pipe, no timer, no thread.
- **Log.** `%LOCALAPPDATA%\mdcap\log\resident.log` (or `--log`), rotated at 256 KiB to
  `resident.old.log`. If the rotation fails (a file held open by another program), lines are
  dropped instead of written past the cap, and the next written line says how many were dropped.
- **Windows keys** (route a). Menu items and `--takeover` / `--restore` apply and undo S3's two
  values, keeping the old ones in `%LOCALAPPDATA%\mdcap\takeover-backup.txt` (S3's format). A
  value that could not be read (any error but not-found, a type other than `REG_SZ` and
  `REG_DWORD`, data too long) refuses the takeover with a message and changes nothing. The menu
  first shows a message box (what changes, Explorer must restart, Yes = change and restart
  Explorer, No = change only, Cancel; how to undo).
- **Arguments.** `--quit`, `--capture <mode>`, `--status <file>`, `--selftest`, `--takeover`,
  `--restore`; options `--keys`, `--app`, and for tests `--log` and `--instance`. A sender
  **opens** the instance mutex (`OpenMutexW`) and never creates it, so a command cannot stop a
  resident that is starting; paths are made absolute in the sender. The resident accepts every
  request at once and serves it from a queue when its loop is free (never "failed" for being
  busy); `--status` waits for the file, which is written whole and renamed into place.
  `--quit --wait`, which Setup runs, asks the resident for its status first: `standby_pid` and
  `helpers` are the processes that a quit ends, and any other one of mdcap means busy
  (`sys/shutdown.rs`). A resident of 0.5.0 has only the first and starts none of the others.

**Reading the children without a thread.** Each child's output is a named pipe opened
overlapped on the resident's end, with one read always outstanding; the loop waits in
`MsgWaitForMultipleObjectsEx` on the message queue plus each child's read event and process
handle. A process exit is final: what is already in the pipe is read without waiting (a
grandchild may hold the pipe open forever), a last line without a newline counts, and then the
exit is handled. After every wake-up, whatever woke it (including the end of a menu or message
box), pipes and exits are read before any deadline is judged. Idle is therefore a thread blocked
in `MsgWaitForMultipleObjectsEx(INFINITE)`, not in `GetMessageW`; it wakes for the same reasons.

## Measured on this PC (release build, `--selftest`)

| | Resident `mdcap.exe` | Standby stand-in |
|---|---:|---:|
| Processor time over 60 idle seconds | **0 ms** (all three runs) | **0 ms** |
| Private bytes, round 2 (with the log queue) | **2,682,880** (2.56 MiB) | 577,536 (0.55 MiB) |
| Private bytes, round 1 | 2,715,648 (2.59 MiB); 3,149,824 in the run that had shown the menu | 577,536 |
| Working set, round 2 | 13,045,760 (12.44 MiB) | 4,538,368 (4.33 MiB) |

The log queue did not raise the memory: the queue is emptied and its buffer given back after
each write. `mdcap.exe` is **640,512 bytes** (585,216 in round 1); `mdcap-fake-app.exe` 275,456.
Imports (checked by `tests/imports.rs` on the debug and release builds): kernel32, user32,
advapi32, wtsapi32, shell32, oleaut32 (from `windows-core`'s error strings), ntdll and the C
runtime; no graphics library, no gdi32, no delay imports.

The selftest also acted out with the fake child: three hotkeys; a standby child killed from
outside; three failures to "stopped" (about 1.1 to 1.2 s); a child silent for 15 s; a grandchild
holding the output pipe open; a `done` line with no newline; `opened-in-editor` and `pinned`
starting the roles with their arguments; a lingering child killed 10 s after `done` while the next
hotkey went to the new child; a child with no `visible` in 5 s killed, replaced and warned. Every
run ended with no `mdcap.exe` or `mdcap-fake-app.exe` left (checked by the selftest and
`tasklist`, including the grandchild). Only `Ctrl+Alt+F10` and `Ctrl+Alt+F11` were registered.

## Not tested (needs a person, the real child, or a fault that cannot be caused safely)

- Real key presses (hotkeys were posted `WM_HOTKEY` messages), and the default table's keys.
- Sleep and resume, lock and unlock, an Explorer restart (`TaskbarCreated`), a DPI change.
- `--takeover`, `--restore`, the menu's take/give-back commands and the Explorer restart: never
  run. The read classification, the refusal, the backup format and the texts are unit-tested.
- A request arriving during a nested wait: the queue is in place, but this round did not open the
  menu again (the menu may be shown on the owner's screen once, which round 1 used), so no
  selftest case drives it.
- A failure after `CreateProcessW` (job assignment, resume): the child is terminated before the
  error returns, and the event is now made before the process; checked by reading the code, not
  caused.
- A log file that cannot be rotated: the decision is unit-tested; no file was locked to cause it.
- Clicking the icon, the menu's and the icon's look (not seen by a person), the message boxes,
  the real `mdcap-app.exe`, ten idle minutes, start at sign-in.

## Where DESIGN.md was unclear, and what was chosen

Marked **(owner)** where the owner decided in the review of round 1.

- **Deadlines (owner):** `ready` within 15 s; `visible` within 5 s of the key (else killed,
  replaced, tray warning); none between `visible` and `done`; a child still alive 10 s after
  `done` is killed, unless it says why it stays (above).
- **After `done` (owner):** the capture is over; the next standby child starts at once and the
  next hotkey is accepted. A press between `shot` and `done` is ignored and logged.
- **The job (owner):** `shot` and startup recovery children are in the kill-on-close job.
  The resident starts `ui` and `pin` outside it. Startup recovery keeps pending offers on disk
  until the resident installs the offer and acknowledges it. An isolated resident passes its
  library root when it opens a recovered clip.
- **The failure count (owner):** reset when a ready child serves a key.
- **The gap:** the child already starting is the fresh child; the press waits on it rather than
  starting a second one.
- **A child that reports `failed`** did its job: the capture is over with it as with `done`, and
  the child is replaced without counting.
- **Record rows** (`Win+Shift+R` in the defaults) are registered, so the key is held, but a press
  starts nothing while the recording pipeline is disabled; during a live recording it requests a stop.
- **Delayed captures.** The child counts, the resident only knows until when: `visible` is due 5 s
  after the countdown's end, not after the key, and no other timer runs. While it counts, the
  same mode and after-choice again sends the child a `cancel` line, and any other capture sends it
  a second `shot` line that takes the delayed one's place. After the countdown a press is ignored
  like any other between `shot` and `done`. The tray item is `delay:5`.
- **What else ends a countdown.** `PBT_APMSUSPEND` sends the child the same `cancel` line. The tick
  count goes on during a sleep, so a deadline that passed before the child could say `done` begins
  again once on waking instead of killing the child; a child that then stays silent is a failure as
  usual. A quit sends `cancel` as well and waits up to 1 s for the child to end, but only when
  nothing else refuses the quit. A child that had just begun to take its picture is not
  interrupted: the quit is refused. The child started in its place gets the ordinary `quit`.
- **`Standby::counting`** is what lets an editor open during a countdown while `capture_pending`
  still holds Record back. The answer to `editor-admission` is then `reply::COUNTING` and not
  `YES`, so that a main window that stepped aside for that capture stays away.
- **Tray click and menu captures** read the counter right after the click or menu returns;
  "Capture region" uses the first `select` row's after-choice, the others `as-setting`.
- **Explorer restart** (only on the user's Yes): the shell process is ended; Windows normally
  restarts it, and if no shell window is back in 3 s `explorer.exe` is started.

## Library cleanup

`tests/cleanup.rs` runs the real resident with the fake app in a library of its own. With cleanup
decided on, a pass follows startup recovery and each screenshot; after it is turned off in the
settings file no further one starts. With no settings file, a file of an earlier version that only
holds limits, a file that says off and a damaged record, the role is never started. The wait for a
recorder that is still leaving is a unit test with a claimed recorder name, not a real recorder.
What the role deletes is tested in `mdcap-library` and `mdcap-app`. A pass beside a real
recording and its folder copy was never watched on a desktop.

## Recording tray (R19a)

The resident connects as a passive watcher on a worker thread. A user- and session-scoped
named event signals recorder startup; with no recorder the worker sleeps indefinitely after one
startup connection attempt. While connected it waits on overlapped pipe reads and a command
event, with no periodic snapshots. After a start signal or an unexpected disconnect, bounded
retries run for about two seconds before the worker returns to its indefinite wait; an idle or
terminal recorder closing is a normal exit. An unacknowledged stop is retried before a failure
notice, and a status showing the take already stopping suppresses that notice. The pipe
client checks the server SID, and the named event owner is verified. A snapshot restores
the red icon after a tray restart; the one-second recording timer updates its elapsed tooltip.
The record key stops a running take or cancels an armed attempt. Start remains gated by
`RECORD_START_ENABLED`. A passive watcher does not keep a terminal or idle recorder alive.
Older recorders that reject `watch` are disconnected while idle or terminal and need a startup
event to be discovered again. If the event cannot be opened, startup attachment still works,
but later discovery requires restarting the tray. Disk and target-change auto-stop notices
are shown once. Failures put diagnostic details in the log. If the recorder publishes a
playable prefix, the tray reports its published duration when that update arrives.

The watcher and its race paths are tested using isolated fake named pipes, without starting a
tray on the desktop. The actual shell icon, tooltip, balloon presentation and registered hotkey
were not visually or interactively exercised in this worktree.

## The look for updates

`sys/update.rs` is one slot for `mdcap-app update --check`, beside the cleaner's and made like it:
launched on a thread, read through the pipe, no timer. `update::Once` settles when: the first
reading of the settings. A "no" and "not decided" are final for that run, so that turning it on in
Settings waits for the next start; only a new installation without a file keeps the question open,
because its file is written a moment after the first reading. Only
the resident that follows the user's own settings asks. A quit ends the child, as it ends a cleanup
pass; Setup waits for it by name otherwise.
