# Live batch session

Run desktop tests after the owner has freed the machine. Keep the Windows user
signed in and the desktop unlocked. Close the tray instance of mdcap and wait
for its standby and recorder children to exit. The batch refuses to start when
it finds mdcap processes. It does not stop or restart the owner's instance.

CI already runs the ignored tests that pass on GitHub's hosted runner, and can run this
inventory there for a report; recording, WGC window capture, duplication and HDR cannot
run there. See [ci.md](ci.md).

**Hand checks ticked on the owner's word, 2026-12-23.** Every box in this file was ticked that
day because the owner said that things generally work in use. The boxes were not run one by
one, and no measurement or per-item result comes with the ticks; the owner reports problems as
they come up. The eight boxes under Checklist are preparation for a batch run and still apply
before each run.

## Checklist

- [x] Connect AC power, leave the lid open, and keep the desktop unlocked.
  The laptop refuses to start on battery or when AC status is unknown.
  The keep-awake request covers display idle and system sleep while the batch
  process is alive. The operator is responsible for the lid and any screen
  saver or automatic lock policy.
  Leave the audio mix quiet except for the test tones. Close or cover any
  private windows before collecting screen recordings.
- [x] Check the interactive desktop with
  `powershell -NoProfile -File .\scripts\live-batch.ps1 -Preflight`.
  It reports the session and input desktop, display modes and HDR, GPU,
  active/default render endpoints, media tools, Rust, effective Cargo
  target and intermediate directories, mdcap processes, disk space,
  elevation, AC status, and screen-saver and lock settings. It
  performs no build and changes no settings. Display/HDR reporting needs the
  logged-on desktop. A plain OpenSSH shell lives in a different session.
- [x] Confirm `ffprobe.exe` and `ffmpeg.exe` are on PATH. WinGet Links and the
  known Shutter Encoder directories are also checked. The runner logs skips
  for tests whose required executable is missing. Optional external
  cross-checks built into a test may still fall back to its internal index.
- [x] Check the R17 pair on the laptop. Speakers should be the console
  default, with **CABLE Input** active as the alternate. The exact name
  selects the candidate. Its PnP ancestry must identify hardware ID
  `VBAudioVACWDM` before the runner supplies its exact endpoint ID and logs
  the selection in `r17-endpoint.json`. An unavailable or unverified pair
  skips the laptop switch. Any stage can emit `REVIEW: ` at the start of a
  stdout line to flag qualified evidence.
- [x] For M3 application sound, use an audible hardware Console endpoint and
  FFmpeg. `audio::live_m3_application_loopback_isolation_sync_and_exit` runs
  three times in regression. It verifies that the system mix contains the
  selected descendant's 250 Hz tone and the unrelated 1,000 Hz interferer in
  the same click-relative interval examined in the saved track. It checks at
  least 35 dB of rejection and a ±6 ms post-resume A/V limit against the click's
  stamp in the test's own process-loopback tap (the clock the recorder places sound
  by). Two limits that do not depend on that tap bound a fault it would share with
  the recorder: its stamp within 15 ms of the system mix's stamp, and the clip
  within 40 ms of the render clock. It prints all three and a `REVIEW:` line if the
  clip is 20 to 40 ms from the render clock (the endpoint's stamp offset, which no
  recorder can remove) or if either tap missed the click. The tone must also continue
  from the resume point, and the recorder's hole log must show no silence written
  within 200 ms of it. The selected
  root then exits while its renderer keeps playing a 400 Hz tone for 1.5 s: the
  clip must contain that tone before the exit and be quiet for a measured
  interval from 50 ms after it, while the system mix still contains the tone in
  that same interval, and AAC must cover the take through the video boundary. A
  cutoff more than about 50 ms early or late fails. Its ignored
  `audio::live_application_tone_helper` runs only as a child of that test.
  `audio::live_m3_region_sound_follows_the_window_under_the_centre` runs three
  times: two helper processes each show a window in the region and play a tone.
  The take must show the name of the one under the region's centre, raise no
  sound warning, contain its 250 Hz tone to the final video boundary and reject
  the 1,000 Hz tone of the decoy, whose window is in front but off-centre.
  `audio::live_m3_application_sound_continues_across_a_default_render_change`
  needs two render endpoints and prints `SKIP:` (recorded as SKIPPED) on a machine
  with one: the application's tone must still be in the clip
  after the Console default moves. It prints `REVIEW:` if process loopback had to
  be reactivated; note the result in DESIGN.md. In `mdcap-capture`,
  `desktop::region_owner_tests::live_surfaces_of_real_windows_follow_the_centre_rule`
  briefly shows six small topmost windows and checks the centre rule on them.
- [x] On the reference PC, turn HDR on for the HDR display smoke and future
  GPU-held work. Confirm 3440 × 1440 at 143 Hz before interpreting the
  native recording evidence against DESIGN. On the laptop the run is
  always labelled **other hardware**, including when its results pass.
- [x] Leave at least 15 GiB free on C: and on each effective build and
  output drive before starting. The batch prints Cargo's target and
  intermediate paths and refuses a missing or full drive. The laptop
  uses the repository's default target directory on C:.
  For a standalone run, disk cases use one VHD at a time and require 5 GiB
  free on the VHD host volume and an already elevated token. The start-refusal
  case uses 1.5 GiB and the mid-take cases use 2.5 GiB each. Remote VHDs
  are provisioned by the admin SSH host for the limited session.
- [x] Check that Edge and Windows Media Player are available for playback.
  WMP may require an initial setup or an installed media feature. Its
  playback appearance and sound belong in the hand-check.

Use `-DryRun` to parse the scripts and print the plan without starting a phase.
When called from pwsh, it checks the scripts with Windows PowerShell 5.1 too.
Phase order follows the table. `-Skip` takes precedence over `-Phase`.
`-Out` names a parent directory. Every actual run gets a new timestamped child.

Use `-Only` with an item name or wildcard from the summary, optionally
qualified by phase, to rerun individual stages. The build and required
hardware gates still run. Select the stages that produce inputs when
rerunning a dependent check, for example `steady,recovered-editor`.
The 30-minute take is opt-in. Select `long-take` explicitly, and include
`media-probe` if this run should decode that clip. Wildcard selection alone
leaves the 30-minute take off.

```powershell
.\scripts\live-batch.ps1 -Phase r26 -Only low-disk -DryRun
.\scripts\live-batch.ps1 -Phase r26 -Only long-take,media-probe -DryRun
.\scripts\live-batch-remote.ps1 -Phase regression -Only '*encoder-hardware_tests*' -DryRun
```

| Stage | Estimate | Evidence |
|---|---:|---|
| release build | 20 min local cold, 15 min laptop cold | One locked workspace release build before live stages, with a 90-minute limit. Individual Cargo test targets may still need their release harness compiled. |
| regression | 32 min | The ordinary workspace suite runs first because it still includes native D3D11 tests. The exact ignored inventory follows `git grep -n -A4 '#\[ignore' main -- crates/` at `999b27e`, plus the HDR WGC conversion check moved out of the ordinary suite. Up to 48 exact assertions run here, and the three warm duplication tests run later in `gpu-held`. Recorder flash-and-click, R16 pause-with-playback, R16b minimize, R17 endpoint change, M3 application loopback and live controls repeat three times. The codec rows (`live_codec_*`) come from `scripts/live-batch-tests.csv`. Some tests also repeat takes internally. |
| r26 | 32 min | Native ten-minute recording, four crash points and recovery replay, recovered trim editor, window target, reference-PC HDR smoke, start-gate refusal and three mid-take disk-pressure cases, ten-minute idle and full media verification. |
| r26 / long-take | Optional, 30 min plus publish and decode | Thirty-minute display take with private-byte and handle-count trends. |
| gpu-held | 37 min | Reference PC only. Uncovered desktop A and B, BitBlt determinism, arm D at 2/60/600 seconds with the screen on and after display-off, AcquireOnly A and B on the same desktop, then three exact warm duplication tests. |
| r19c | 5 min | Three live controls runs, minimize/restore, four PNGs from the live layered-window painter at current DPI, and two deferred-editor scenarios. The first waits while a second display take runs and opens after that take is discarded. In the second case the newer take finishes and only its editor opens. |
| product-record | 9 min | Isolated `record_picker` selftest, then the default-instance tray and hotkey route, driven by synthetic input with `-ProductRecordProfile` (twelve cases, nobody at the machine). Without that switch the route is not run and reports REVIEW. |

### Product recording route

The `record_picker` stage runs `mdcap-app --selftest record_picker`, which
uses a named recorder and scripted region acceptance and cancellation. It
checks the Done outcome and focus and writes its artifacts under the task's
temporary directory. The existing regression, R19c and R26
stages cover recorder controls, deferred editors and failure paths.

The `product-route` stage starts the built resident with ordinary startup
arguments in the signed-in profile and drives it without an operator. It
runs in the owner's real profile and leaves it as it found it (see
[The profile contract](#the-profile-contract)). It needs a profile with no
mdcap library and no `Videos\Screen Recordings` folder yet, an unlocked
desktop with nobody using it, and ffmpeg and ffprobe. Keep test environment
overrides cleared.

```powershell
.\scripts\live-batch.ps1 -Phase product-record -DryRun
.\scripts\live-batch.ps1 -Phase product-record -ProductRecordProfile
.\scripts\live-batch-remote.ps1 -Commit <prepared-commit> -Phase product-record -ProductRecordProfile
.\scripts\live-batch.ps1 -Phase product-record -ProductRecordProfile -Interactive
```

The dry run lists the cases and how each is driven. `-Interactive` keeps the
earlier operator flow: the same cases and assertions, with a prompt per case
instead of synthetic input, and it always ends REVIEW.

#### The profile contract

The stage refuses to start when `%LOCALAPPDATA%\mdcap\library` or
`Videos\Screen Recordings` exists, so its takes are never mixed with real
ones. Before it creates anything it writes a journal into the run's
`restore.json` (the `Product` object) and keeps it current after every case:

| Journalled | When | Removed at the end |
|---|---|---|
| `%APPDATA%\mdcap\keys.txt`, if the stage writes it | Before it is written, with the length and SHA-256 it will have | Only while it still has those bytes |
| `%APPDATA%\mdcap\settings.txt`, if the profile has none | With the snapshot of mdcap's data folders, as "not there before" | Always, as a file that was not there before, whatever mdcap added to it |
| The test library | Before the resident starts, as "did not exist"; its capture ids after every case | Whole, only if it did not exist before and holds no capture the run did not record |
| Each `Videos\Screen Recordings` copy | After the case that made it, with length and SHA-256 | Only while unchanged; the folder only when the run created it and it is empty |
| Each flat screenshot copy in `Pictures\Screenshots` | After the case, if it was not there at the start and was created during the run | Only while unchanged; nothing that was there before is listed |
| `%LOCALAPPDATA%\mdcap` and `%APPDATA%\mdcap` | A snapshot of every file (length, SHA-256) and folder that exists at the start | New files are removed, a file that only grew (the resident log) is cut back to its old bytes, a file that changed otherwise is left and reported; a folder goes only if the run made it and it is empty |
| The notification-icon settings key Explorer adds for this `mdcap.exe` (`HKCU\Control Panel\NotifyIconSettings`) | After the resident shows its icon, if the key is new and names this executable | Only while it still names it |
| The resident, each recorder, main window, the helper-window child, a second start that stayed | When first seen, by process id and creation time | Ended only by that identity |

Nothing is removed by pattern, and a folder or file that existed before the
run is never removed. What cannot be put back (a file changed since, a
library holding a capture the run did not record) is left in place, listed
in `product-route\profile-restore.txt`, and fails the stage. The journal
then stays in `restore.json`: `live-batch.ps1 -Restore <run>` reads it and
does the same clean-up, which is also how a killed run is cleaned (the batch
runs it at its own end too, and the next batch refuses to start while it is
pending). The stage keeps the library's `journal.txt` with its evidence
before removing the library.

Not restored: the clipboard (a screenshot case copies to it) and the pointer
position during the run (the batch restores the pointer at its end). The
stage changes no other registry value: the Windows-keys message box is
always answered Cancel.

#### Guards on synthetic input

No button is pressed and no plain key is typed blind. In the same native call
that sends, `[LiveBatchInput]` checks:

- **A click or drag press**: `WindowFromPoint` at the target must belong to
  the expected process, and to the expected window or class where the step
  knows it: the taskbar (`Shell_TrayWnd`) for the tray icon, the resident's
  popup (`#32768`, by handle) for a menu item, the resident's message box
  (`#32770`, by handle) for its buttons, the capture helper's overlay
  (`mdcap *`, the standby process of `--status`) in the picker, and the
  recorder's controls window (by handle) for Pause and Stop. The target is
  checked before the pointer moves and again as the button goes down.
- **A plain key to the tray menu or a message box**: the foreground window
  must belong to the resident. If it does not, Escape is not typed; the menu
  is closed by a message to the resident's window instead.
- **Enter, Escape and F in the picker**: the picker never takes the
  foreground (that is the product's rule), so the foreground window says
  nothing about it. The picker receives these keys as hotkeys it registers
  while it shows. The key is sent only if the capture helper shows its
  overlay *and* the key is held as a registered hotkey at that moment; a key
  nobody holds would go to the foreground application and is not sent.
- **Hotkey chords** (Record, RecordLastRegion, Select) are not
  foreground-checked: Windows delivers them to whoever registered them.

A refused step fails with its name, what it expected and what it found, and
sends nothing. Whatever a sequence pressed is released in a `finally`,
followed by every modifier the system still reports down.

**Settings.** mdcap copies nothing out of the library and changes nothing
in Windows without an explicit record in `settings.txt`. When the profile has
no `%APPDATA%\mdcap\settings.txt` the stage writes one before the resident
starts: `folder_copy=all` (the Videos copy it checks), `windows_key_takeover=false`
and `start_with_windows=false` (the resident must not take the laptop's keys or
add a Run entry), and the key table, which a settings file carries in place of
`keys.txt`. A settings file that is already there is not edited: the stage
stops and names the records it lacks.

**Keys.** When the profile has no `%APPDATA%\mdcap\keys.txt` the stage
writes one (`Ctrl+Alt+Shift+F9` select, `F10` record, `F11`
record-last-region, and `Win+Shift+R` record), journals it first, and
removes it at the end if its bytes are still the ones it wrote. It then
reads the resident's `--status` rows and drives the first *registered* row
of each mode with `SendInput`, so the key travels the same way a physical
key does and reaches `RegisterHotKey`. An existing key table is used as it
is; a mode without a registered row fails the stage with the rows it found.

**How the cases are driven.**

| Case | Input | Checked |
|---|---|---|
| `baseline-screenshot`, `post-screenshot` | Select hotkey, a drag over the middle of the primary display, Enter | A finished screenshot in the resident log; its timing lines are saved for comparison |
| `tray-region-bar` | Tray menu → Record; region drag, Enter; the bar's Pause, Resume, Stop | Menu id 104 and the start lines in the log; title of the controls follows Pause/Resume; one finished ID, decodable H.264, one byte-identical Videos copy; the editor shows the ID |
| `key-window-key` | Record hotkey; click on a window the batch owns (a small form shown by a child PowerShell it starts, closed through its handle); Enter; the same hotkey | `hotkey: record key: start` then `stop`, the same key logged twice; take evidence as above |
| `tray-display-tray` | Tray Record; pointer on the primary display, `F`, Enter; tray menu → Stop recording | Menu ids 104 and 110, `menu: stop recording`; take evidence |
| `last-region` | RecordLastRegion hotkey; Enter without selecting; bar Stop | The pick is accepted only if the screenshot region was restored; take evidence |
| `cancel` | Tray Record; Escape | `Done(Cancelled)`, no recording, no copy |
| `back-to-back` | Two tray takes; the second starts as soon as the menu offers Record | Two IDs, two copies; the window opened for the first take shows the second (`selected=` status file) |
| `quick-double-press` | Record hotkey twice, 150 ms apart; 14 s wait | One start, a Stop decision, `Done(Cancelled)`, no recording and no notice |
| `nested-modal` | Hotkey take; tray menu → the Windows keys item, whose message box is left open; bar Stop; then Cancel in the box | The take finishes with the box open; the resident log says `editor: waiting for the open message box` (written by the service step inside the box's loop) and no main window shows the take; after Cancel the editor shows it. mdcap does not put a window over its own unanswered box |
| `open-mdcap` | Tray menu → Open mdcap | Exactly one main window of the library |
| `end-recording` | Hotkey take; the recorder is suspended (`NtSuspendProcess` on the process found by executable, arguments, library and session, and checked by creation time); Record hotkey; End recording → No; End recording → Yes | No End item before the notice; the "not responding" notice; No leaves the recorder alive; Yes ends it; `record: ended recorder pid`, `recording recovery: started`; the tray menu gains "Open recovered recording"; the take's clip decodes |

After every case that used the capture helper the stage also requires a
fresh ready standby helper and that the previous picker process has exited.

**The pieces.** The tray icon is right-clicked where
`Shell_NotifyIconGetRect` reports it. A new profile usually keeps the icon in
the overflow flyout, where the shell reports no rectangle; the menu is then
asked for the way a second start of `mdcap.exe` asks (only while the
resident the stage started is alive; a second start that does not hand over
and exit is ended by cleanup), which shows the same
native menu at the pointer, and the stage ends REVIEW with that one reason
(click the icon by hand once). Menu items are found in the open popup by
command id (`MN_GETHMENU`, `GetMenuItemRect`) and clicked at their centre.
The recording controls publish the centre of each offered button as window
properties (`mdcap.control.stop`, `.discard`, `.pause`, and `.keep` and
`.throw` for the discard question), so the bar is clicked without knowing its
layout. A whole display's bar rests as a pill and offers none of them; the
harness moves the pointer onto it first, which opens it. Message box buttons
are found by control id. Every wait is bounded and fails with the name of
the step.

**Cleanup.** Whatever fails, the stage resumes a recorder it suspended,
closes the helper window through its handle and ends its child, and closes
the main windows it opened (the `ui` processes of this session, this exact
executable and this library: `WM_CLOSE` to their windows, ten seconds, then
ended by process id and the creation time recorded when first seen). It then
asks the resident to quit for as long as an idle recorder needs to leave by
itself, ends a recorder that stays by its first-seen identity, ends the
resident through its own handle if it will not quit, and ends a second start
of `mdcap.exe` that became a resident. No one is asked. Last, the profile is
put back from the journal ([The profile contract](#the-profile-contract)).

The harness saves the resident log excerpt and standby status per case,
`keys-driven.txt`, `menu-route.txt` and `verified-clips.txt`.

#### Product route hand checks

These need eyes, ears or a state the stage cannot produce, and are not part
of the unattended run. Record them next to the stage results.

- [x] **Look and feel.** The picker closes while recording continues; the
  frame, bar and display pill are absent from the decoded clips; recording
  does not bring a capture window to the front (the native tray popup may
  take focus when it is opened); the bar and pill look right at the
  laptop's scale.
- [x] **Playback.** Play one of the verified MP4s in Windows Media Player
  and in Edge and check picture and sound, with motion and sound on screen
  during the take.
- [x] **The tray icon itself**, when the stage reported that the shell hid
  it: left-click captures, right-click opens the menu.
- [x] **Win+Shift+R after sleep, lock and Explorer restart.** After the
  approved Windows-key takeover and Explorer reload, the physical keys keep
  working after sleep and unlock, and after an Explorer restart, and a real
  Print Screen press reaches mdcap (owner, 2026-12-16).
- [x] **Win+Shift+R after sign-in, and undo.** Recheck the keys after
  sign-out and sign-in. Restore the Windows keys afterward, reload Explorer
  and verify Windows owns its shortcuts again.
- [x] **Tray restart during a take.** Start a take, end the resident
  process in Task Manager and start `mdcap.exe` again. The tray icon turns
  red, the menu offers **Stop recording** and not **Record**, and the
  Record key stops that take. It must never open a second picker while the
  recorder process is alive.
- [x] **Deadlines with the menu open.** Press Record, press it again at once
  and open the tray menu and leave it open: the pick is cancelled while the
  menu is still open. With a take running, leave the menu open, stop from
  the bar and confirm the automatic editor opens without closing the menu.
- [x] **Killed processes.** End the picker (`mdcap-app shot`) in Task
  Manager before Arm, and again right after Enter; end the recorder during
  a take. Record is offered again, and the tray icon returns to normal
  within about a second.
- [x] **Two builds.** Run a resident with `--app` pointing at an
  `mdcap-app.exe` whose `MDCAP_BUILD_ID` differs. The tray shows "mdcap was
  updated; restart it" once, Record and the capture items stay enabled, and
  the main window of the other build appears with the notice in an info bar.
- [x] **Start refusals.** Recorder-busy refusal, missing media support and
  start refusal on low space, using controlled laptop setups; the named R26
  disk cases give the deterministic disk coverage.

### Access checks at the start of a run

Two checks run before any long stage, because run A on the laptop lost thirty minutes to
them:

- Right after the journal is first written, the run writes it again
  (`Assert-BatchJournalRewrite`). The remote worker has Modify on its run directory and its
  owner rights are cut down to read, so the journal is replaced by a rename
  (`[LiveBatchTree]::ReplaceFile`), never by `File.Replace`, which needs `WRITE_DAC`. A worker
  that cannot replace its own journal stops in the first second.
- Right after the build, when `product-record` is selected, `mdcap-app --selftest
  recorder_launch` runs inside the batch's command job (stage `preflight` /
  `recorder-launch`). That job kills its processes on close and forbids breaking away. A
  user's recorder is refused there by design; a self-test's recorder (`selftest-` instance)
  is started inside the job. If the launch fails, no stage runs.

The limited worker does not unregister its scheduled task; the launcher's host side does.
A run in a profile that had no `%LOCALAPPDATA%\mdcap` folder removes the empty `setup.lock`
and the folder that ordinary `mdcap-app` starts create there, and nothing else.

### Codec recording rows

All four rows run, and so does
`record::tests::live_forced_codec_fallback_records_h264_with_sound_from_the_gate`. They were
excluded while the release was H.264 only; they have not run since they were taken back in.

| Exact test | Hardware | Evidence |
|---|---|---|
| `audio::live_codec_av1` | AV1 hardware MFT | Finished MP4, then a 60-second take killed during recording. |
| `audio::live_codec_hevc` | HEVC hardware MFT | Finished MP4, then a 60-second take killed during recording. |
| `audio::live_codec_h264` | H.264 hardware MFT | Finished MP4, then a 60-second take killed during recording. |
| `audio::live_codec_hdr10` | Reference desktop with HDR on and HEVC Main10 and 10-bit AV1 MFTs | FFprobe checks both codecs for 10-bit PQ/BT.2020. The MP4 is checked for `colr`, `mdcv` and `clli`. |

The three SDR rows require FFmpeg, FFprobe, and one active render endpoint. The AV1 and
HEVC rows first ask the capture adapter whether it registers that hardware encoder and
print a `SKIP:` line when it does not (a GTX 1060 has HEVC and no AV1), which the batch
records as skipped. When the encoder is there and the take still falls back, the row
checks the fallback instead of failing: the reason on the bar names the codec and H.264,
and the take is held to every check below as an H.264 take, sound included. The row
prints the reason on a `REVIEW:` line, so the batch reports it as REVIEW with that reason
and not as a plain PASS. The rows read
the `colr` box (`nclx` 1/13/1, limited range) and the colour in the stored parameter sets
from the file itself, besides FFprobe's view. They assert the
codec recorded, decode through the last whole fragment before recovery, and compare the
recovered end with the killed prefix. The decoded pictures of the killed file, of its
whole-fragment prefix and of the recovered clip have to be the same hashes in the same
order. They use R15's compositor-stamped flash and
render-clock click, with a 20 ms tolerance.

`record::tests::live_forced_codec_fallback_records_h264_with_sound_from_the_gate` forces the
fallback on any machine: HEVC is requested and its startup is made to fail inside the
recorder. The take has to report Running with the reason already on the bar, and leave one
H.264 clip whose sound starts on the gate and runs to the end of the picture.

Both HDR-scoped assertions are selected individually in R26. Without `-DesignHardware`,
R26 records a skip for each before checking tools or audio endpoints. Select the codec rows
from the regression phase alone for a focused run.

```powershell
.\scripts\live-batch.ps1 -Phase regression -Only '*audio-live_codec_*' -DryRun
.\scripts\live-batch.ps1 -Phase regression -Only '*live_codec_hdr10*' -DesignHardware -DryRun
.\scripts\live-batch.ps1 -Phase r26 -Only '*hdr*','*a_real_wgc_display_frame_converts*' -DryRun
```

### Laptop through SSH

The laptop regression inventory includes
`shot::tests::live_own_window_control_rectangles`. It opens a small
nonactivating Win32 fixture: a plain popup with three buttons. A click-through
label covers one button and another moves after the freeze. The test then opens
the real screenshot overlay over the fixture window's frame only, starts the
production scan with the overlay open, and takes its reports as wakes from the
overlay's own message loop. Hit tests over the whole fixture window must offer
the unchanged visible button, the window where the freeze shows it, and nothing
under the label. The outline is checked a second way, by reading the cut-out
region back from the overlay's shade window. Clicks go to the normal aiming
reducer as fixture-local points stamped with the real input clock: one made
right after the button's outline appears must take the window, and one made
after the outline has been up for 96 ms must take the button. The test then
runs a second time with a new fixture-owned window placed in front of the
fixture window after the freeze: no control may be offered, and the window
itself still is. In both runs the window must be outlined at the first paint,
before the scan exists. The test prints the facts each rule reads and the
product's own log lines for the scan (`elements window=0 offered=1` in the
first run, `elements window=0 withheld=changed` in the second), and requires
them. The test manipulates only windows it created
and sends no system input. The fixture requires
the unlocked interactive desktop and runs under the laptop batch's `-OnAcOnly` option.
To select it, use `-Phase regression -Only '*live_own_window_control_rectangles*'`.

From the reference PC, use the following after the session is authorized.
The defaults target `kaank@192.168.1.161`, with
`desktop-k1f333g\kaank` signed in to the laptop desktop.

```powershell
.\scripts\live-batch-remote.ps1 -Commit HEAD -Skip gpu-held -DryRun
.\scripts\live-batch-remote.ps1 -Commit <prepared-commit> -PreflightRemote
.\scripts\live-batch-remote.ps1 -Commit <prepared-commit> -Skip gpu-held
```

Run `-PreflightRemote` for the same commit before a real launch. It connects
over SSH, checks the root and ACLs, uploads and verifies the vendored archive,
deploys the source, and verifies registration of the triggerless limited task.
It removes the task and temporary request before returning and keeps the
commit's protected deployment for reuse. It stops before starting the worker,
building, or provisioning VHDs. If the connection drops and the launcher
reports pending preflight cleanup, use the printed `-Resume` command.

Use a commit containing the batch scripts. The reference PC needs the default
SSH key, a known laptop host key, access to the pinned private Cargo
dependency, Git and Cargo. The launcher uses Windows `System32\tar.exe`
on both machines and prefers Windows OpenSSH on the reference PC, even when
launched from Git Bash. It archives the chosen commit, vendors the locked dependencies under `vendor`,
appends Cargo's source replacements to the staged `.cargo/config.toml`, and
uploads a tarball. The laptop builds and tests with `--offline --locked`.
Source, targets, logs and VHDs stay on C: under the dedicated root
`C:\ProgramData\mdcap-live-batch\laptop`. A custom `-RemoteRoot` must be a
dedicated child of `C:\ProgramData\mdcap-live-batch`. Bootstrap creates an
ownership marker in an empty root and verifies explicit ACLs with inheritance
disabled. SYSTEM and Administrators have full control. The interactive account
has read/execute access to scripts and configuration, and can write to run
state, Cargo build output and its dedicated VHD volumes. Windows Defender
settings and exclusions are left alone.
The limited worker and its tools use a request-owned `TEMP` and `TMP` under
`t\<short-id>` (49 characters with the default root). The same protected
output ACL applies there. Cleanup removes it after the task and any pending
desktop recovery finish. Choose a short custom root so the full TEMP path
stays within 50 characters.
Each resolved commit gets its own protected source and default Cargo target.
Rerunning the same commit reuses its build. Launching another revision
uses its own build and intermediate files. Packaging and upload share a
35-minute deadline, and the launcher bounds log downloads separately.

Use `-Clean -OlderThanDays 7` to remove owned old requests and unreferenced
deployments in this root. A live task, pending storage cleanup or pending
desktop journal protects the request. Cleanup refuses reparse points.

To retire the previous `C:\Users\kaank\mdcap-batch` tree, save any earlier
logs you want to keep, then run the following from this PC. The second
command permanently removes the known batch files it can attribute.

```powershell
.\scripts\live-batch-remote.ps1 -RetireOldRoot -DryRun
.\scripts\live-batch-remote.ps1 -RetireOldRoot
```

Retirement checks for the old `src` build tree, `runs`, and matching
`request-*` records. It refuses unfamiliar layout, reparse points, legacy tasks
or a lease, leftover VHDs, or a pending restore journal. It never runs during
regular deployment or `-Clean`. It reports each removed file and leaves
unclassified content in place, including source files, nested build products,
recordings, and output folders that lack a verified request pointer.

The launcher registers a triggerless, normal-priority, limited task over
admin SSH for the exact interactive account and starts it with `schtasks /Run`.
It verifies the hashes and ACLs of the SSH-side code before using admin
rights. SSH provisions and detaches the dedicated VHDs. The scheduled
worker builds, runs tests and restores desktop state with the interactive
account's limited token. Selected remote VHDs are provisioned up front
while preserving a 15 GiB reserve, so a full run may need about 26 GiB
free on C: to provision every disk fixture.
The task has a four-hour execution cap and rejects elevated or unverifiable
worker tokens. A host probe polls once a minute, reads only bounded numeric
markers through no-follow handles, and treats two minutes of confirmed missing
start markers as failure. When
the launcher loses contact or reaches its own polling limit, it prints the
exact `-Resume` command and leaves the remote task and its deployment lease
alone. The worker attempts to unregister itself after recording its result.
Host cleanup removes only the request's inactive tasks, apart from stopping
the main task for an explicit restore or confirmed startup failure. Recovery
leases the deployment until storage cleanup and the interactive recovery
task finish. A second observer can wait on the same recovery.

The launcher retrieves one `logs.zip` capped at 128 MiB with summaries, CSVs, logs and
small permitted artefacts. The archive includes a manifest of recordings
and other evidence left on the laptop. It excludes test temp data, VHDs,
browser profiles and full libraries. The batch launches no playback apps.
To unpack the ZIP from the request's output directory, use Windows tar.
Git Bash's GNU tar cannot extract this ZIP.

```powershell
New-Item -ItemType Directory -Force logs | Out-Null
& (Join-Path $env:SystemRoot 'System32\tar.exe') -xf .\logs.zip -C .\logs
```

The laptop's verified mode is 1920 × 1080 at 100 Hz without HDR. The laptop
plan takes **about 80 minutes**. R26 HDR, the real WGC HDR conversion check,
and GPU-held work run on **this PC only**. Run the separate reference-PC
invocation from its interactive desktop when authorized. Its plan takes
**about 89 minutes**, including the local cold build estimate.

```powershell
.\scripts\live-batch.ps1 -Phase r26,gpu-held -DesignHardware
```

The GPU phase requires an enabled HDR output at origin (0, 0) at
3440 × 1440 because the measurement script uses physical coordinates for
that output. Leave the desktop still and keep your normal Night light and
colour-management settings for the paired BitBlt check. The phase writes
`gpu-held/held-frame-shots.csv` in the run directory and labels the rows with
the machine, case and commit. The new CSV records startup GDI timing and
settling, acquisition mode, memory and the D timing and display-off flags.
The file in `docs` remains the previous baseline.

When the launcher confirms a main-task failure, including during `-Resume`,
it cleans up the task and attempts recovery. An on-demand task in the original
user's interactive session can restore a recorded audio switch or cursor move independently of VHD
cleanup over SSH. A failed VHD cleanup leaves the storage journal pending.
Monitor an already-started restore
with `-Resume`. Use an explicit `-Restore` to retry a failed recovery.

```powershell
.\scripts\live-batch-remote.ps1 -Restore <request-id> -RemoteRoot C:\ProgramData\mdcap-live-batch\laptop
.\scripts\live-batch-remote.ps1 -Resume <request-id> -RemoteRoot C:\ProgramData\mdcap-live-batch\laptop
.\scripts\live-batch.ps1 -Restore <path-to-timestamped-run>
```

The launcher rejects a missing request under the supplied remote root.
A pending `restore.json` references an audio switch journal only while a
test that switches endpoints runs. Recovery changes the console endpoint only if it is still the
replacement recorded by the test. The unattended product route records cursor
moves and restores the pointer only if it is still where the driver left it.
Legacy journals without a stage change record still support VHD cleanup.
Standalone VHDs are recorded there too, while the remote host keeps a
separate protected storage journal. Successful desktop recovery renames the
run journal to `restored.json`. Standalone startup sweeps stale storage
before refusing a pending desktop journal. Remote startup also refuses
earlier requests with pending journals. Use `-Restore` from the original
user's unlocked session. The keep-awake request expires with the process.
The storage journal records the image's volume GUID before mounting. If a
mount cannot be verified and removed, cleanup retains its backing image for
retry.

### Read the evidence

Start with `summary.md` and use `summary.csv` to filter by machine, phase,
stage and status. Each attempted row links to commands, stdout/stderr, any
exception and evidence files. A nonzero run status means at least one
failure, including a build, phase or restoration error. `ERROR` marks a
batch or harness problem such as an exact test selector matching zero tests.
A skip states the
missing prerequisite. A review row needs a human check or a stronger
measurement. For timing-sensitive rows, `HostCpuPctBefore` captures total
system load before the attempt. Use it to interpret timing with other work
on the machine.

- The native run records current display size and refresh with a
  compositor-paced flashing fixture. It retains `recording-samples.csv`,
  pipeline counters and the clip. First-flush wall time is measured from
  observed Running to receipt of the first video checkpoint. Steady lag is
  the age of the acknowledged media boundary sampled every 100 ms after a
  five-second ramp, with a nearest-rank p95 and an approximately 1.5 s
  recorder gate. CPU and private-memory slopes are based on elapsed time.
- On the DESIGN reference resolution, refresh and HDR mode, a drop or WGC coalesce
  is reported against the zero-drop budget. Recorder process CPU is an
  upper bound on non-encoder CPU. At or above 5% of one core, the row requests
  separate encoder attribution. The stage also requests review when fixture
  or recorded frame rate has not sustained the reference workload. Other
  machines report measured values without applying the reference
  3440 × 1440 / 143 Hz HDR budgets. A requested reference run with a
  different measured mode gets REVIEW and includes the measured mode.
- The optional `long-take` runs the same native display workload for 30
  minutes. `recording-samples.csv` includes private bytes and process handles
  every ten seconds. `memory-trend.txt` reports least-squares slopes per
  minute for the full take and its last ten minutes. Sound stays off for
  continuity with the native-take baseline. The paused recovery covers audio.
- Crash rows kill after acknowledged video flushes 1, 2 and 8, and after
  a sealed pause. The paused take plays a fixture click and requires nonempty
  AAC for the A/V comparison. The startup recovery command runs twice in each
  isolated library. It compares the acknowledged audio and video packets to
  a pre-kill snapshot, checks for a single Finished row, and compares the
  published file's SHA-256 across both passes. The trim editor smoke checks the loaded clip title
  and clean close by window message.
- The start-refusal VHD checks that Accept fails below 1.5 GiB free and creates
  no recording. Each 2.5 GiB VHD first passes that gate and reaches a durable
  checkpoint. The batch then fills the volume below 1 GiB for automatic stop,
  down to 32 MiB to force fragmented publication, or to exhaustion while
  paused before resuming. The exhaustion stage passes on a confirmed
  Windows disk-full write with preserved media. If the low-disk monitor
  finishes first and preserves the acknowledged clip, the stage reports
  REVIEW and leaves ENOSPC write handling unverified. HDR smoke checks the v1 SDR/BT.709
  recording from an actual HDR output.
- Ten-minute idle evidence contains resident/standby CPU, private bytes,
  and working set. Every ten seconds `idle-threads.csv` records each
  observed thread's creation time, start address and loaded module offset,
  cumulative kernel and user CPU in 100 ns units, and any query error.
  Creation time distinguishes reused thread IDs. Raw context-switch counts
  are sampled at the two boundaries as a wakeup proxy.
  The idle rule is no timers or repeated polling. Any measured CPU on a
  thread that starts in an mdcap module or survives the full interval fails
  the check. CPU on transient system `ntdll.dll` starts is reported separately
  as REVIEW with module offsets, as these can be pool or loader workers.
  A module offset alone cannot establish a Windows routine or show what its
  callback ran. CPU without enough thread evidence also gets REVIEW.
  Snapshots can miss threads that start and exit between samples or the
  final CPU of an exited thread.
  The row also checks that each process's last-minute median private bytes exceeds its
  first-minute median by at most 1 MiB. The median and 1 MiB allowance let
  small page and sampling fluctuations pass while flagging sustained growth.
  The no-GPU ceiling is DESIGN's decimal 10 MB for the resident and the SDR
  standby, including the laptop. For an HDR or unknown standby state, peak
  memory is reported separately with REVIEW because the held-copy trade-off
  is around 91–93 MiB private on the reference PC and awaits acceptance.
  Every idle row that clears the CPU and memory checks remains REVIEW for
  wakeup coverage. Ownership of GPU devices, bitmaps and fonts needs separate inspection.
- FFmpeg decodes every frame of the selected published clips with timestamp
  passthrough and the demuxer's video time base. A zero exit with only the
  known null-output DTS diagnostic is logged separately from a decode failure.
  FFprobe
  independently counts stream packets and reads duration and A/V duration
  differences. The probe checks these against the Finished journal entry
  and the recorder's media index in `media-expectation.csv`. The journal
  includes a leading empty edit and rounds the last presentation end up
  to the next millisecond. FFprobe's format duration can omit the leading
  offset, so the probe checks per-stream presentation endpoints first. See
  `media-probe.txt` and the per-command logs for decode and metadata errors.
  A review row identifies the source clip for manual playback.
- A/B and AcquireOnly report used, startup copy, fresh and copy-mismatch
  counts. BitBlt compares the RGB bytes of each per-output capture with its
  crop from a virtual-desktop capture. If successive per-output captures
  disagree, the changed pair needs review. Arm D verifies that the marker
  acknowledged each change and fails any shot that still used a startup copy.
  A comparable trial requires priming all HDR outputs and a fresh held frame
  from the target output. Other trials are REVIEW. The CSV records the
  compositor acknowledgement and key clocks and the measured post-change
  gap. A missing display-off acknowledgement is REVIEW.

### Regression exclusions

| Excluded | Why |
|---|---|
| `survival_probe_picker`, `survival_probe_recorder` | Child processes of the process survival assertion. The caller supplies their environment and synchronization. |
| `launcher_probe_parent`, `launcher_probe_child` | Parent/child fixtures of the recorder isolation assertion. |
| `window::live_minimize_helper` | Child of the cross-process minimize case. The assertion supplies its target HWND. |
| `specimen_of_the_*` | Generate images for visual inspection. |
| `measure_3440x1440_preview_playback`, `time_per_frame_at_3440x1440`, `paint_times` | Timing benchmarks. |
| `ffmpeg_lag` | AAC priming diagnostic with a fixed Shutter Encoder path. |

### Hand-check after the machine run

- [x] Inspect the R19c running and paused bar/pill PNGs. Review text fit,
  pause/resume affordances and clipping at **100%, 150% and 250%**.
  The automated run uses the current primary display scaling. Change the
  remaining settings by hand, sign out if Windows requires it, and rerun
  `-Phase r19c` when the desktop is free. Check the bar pause button in use.
- [x] Open the acrylic trim editor. Inspect the R21 shell, R22 playback and
  seeks, R23 trim range and persistence, R24 preview sound and seek behavior,
  and R25 export. Keep playback manual. The coordinator verified Windows
  Media Player on the first laptop run. If an Edge launch helper is added
  later, require `--no-first-run --disable-sync --disable-features=msImplicitSignin,EdgeSignin`
  to disable first-run setup, sync and implicit sign-in.
- [x] For R20, confirm the copy lands in Videos and exercise its notices
  for low space and a failed destination.
- [x] Record while switching virtual desktops. Check an elevated window
  and a UWP app, including minimize/restore and stop.
- [x] Physically unplug a sound device during a sound-enabled take and
  check the warning, recovery and playable output.
- [x] On the reference PC, confirm the display physically goes dark and
  wakes up in arm D's display-off cases. Review the copy/fresh rates and
  memory with AcquireOnly. Check a flip-model app and real HDR video
  separately for their presentation behavior.
- [x] Exercise hide-to-tray with Teams, Slack, Discord and Steam.
- [x] On mixed-DPI monitors, move the capture or target between displays
  and check geometry, text, pause and resume.

### Main window hand checks

The `main-window-*` stages in R26 write REVIEW rows and leave desktop interaction to the operator.
Use a disposable Windows profile or disposable test libraries. Record PASS for each matching
outcome, or REVIEW with the observed behavior and capture ID. Use
`-Phase r26 -Only 'r26/main-window-repeated-open' -DryRun` to list one row.

| Stage | What to verify on the laptop |
| --- | --- |
| `main-window-empty-library` | Open mdcap from the tray with an empty library. The Library says that nothing is captured yet and names the keys. Press New screenshot: the window minimizes before the screen freezes and is not in the picture. Cancel with `Esc`; the window comes back where it was, also when it was maximized, and what is typed meanwhile goes on to the other program. Do it again and take the screenshot; it appears in the same window. Ask for Region after 3 seconds and Record a region from the Capture menu: the window stays away until the capture or the recording is over. |
| `main-window-populated-library` | Include an old unused screenshot, a committed exact PNG, an original-only screenshot with an offset selection and a recovered MP4. Verify newest-first order, thumbnails or appropriate placeholders, selection after scrolling, and the recording duration badge. Compare Copy and Save As PNG to the confirmed pixels, including transparent gaps, and compare the original file hash before and after viewing. An unused screenshot can be viewed and shows Copy and Save As disabled with the reason in an info bar. A legacy original-only crop without a journaled desktop origin or confirmed corner geometry is view-only in the same way, and so is a capture next to a damaged journal line, while captures taken after the damage keep both outputs. In the disposable library, remove or damage an asset and verify the pane reports it while other items still open. |
| `main-window-repeated-open` | Open twice quickly, then select a different item, minimize, and choose Open again. Verify one main window for the library and instance, restored with its selection intact. Repeat with a direct open-by-ID and verify the requested item is selected in that window. |
| `main-window-thumbnail-and-key-edit` | Click a quiet screenshot thumbnail after it appears. Verify the viewer opens the matching capture. Repeat using Ctrl+E after selecting a region and with a per-key Open editor action. Verify wheel zoom, drag pan, Fit and PNG output. |
| `main-window-foreground-and-deferral` | With another app active, verify an ordinary capture keeps that app in front. Use tray Open and verify the window comes forward. Finish a recording or request Edit while a later capture is active, and verify the editor waits for capture to finish. Verify a recovered clip from the tray selects the same window once capture is idle. |
| `main-window-trim-switch-reopen-export` | Play a recording with audio, change an edge, and immediately select a screenshot. Reopen the recording and verify the saved range and clean playback state. Export the range and play it in Windows Media Player and Edge. In a disposable copy, force the trim save to fail and verify the recording stays selected with an error when requesting another item. |

### Annotation hand checks

The owner used the annotation tools by hand on 2026-12-16 and they work. That covers everyday
use, not the rows below, which are still to run.

Use a disposable Windows profile for clipboard checks, or save the existing clipboard and
restore it after the checks. Start the test instance with an explicit disposable `--library`
and `--folder`. Use only the fixture and drop-target windows started for this run. The batch
rows record REVIEW and send no synthetic input. Use
`-Phase r26 -Only 'r26/main-window-annotation-*' -DryRun` to list them.

| Stage | PASS evidence |
| --- | --- |
| `main-window-annotation-reopen` | On a test window, add the seven object types in the overlay and open the capture with Ctrl+E. Move, resize, recolour and delete objects. Undo and redo, then crop and sample a colour in the editor. Reopen in a fresh editor process and verify the object list, text and crop. The original PNG hash is identical. |
| `main-window-annotation-focus-and-ime` | Record the foreground test window before capture. Open the overlay text dialog and use an installed IME to compose and commit text. Verify typing an annotation shortcut enters text, Escape cancels the dialog without closing the overlay, and the foreground returns to the test window after both OK and Cancel. Repeat in the editor and switch voluntarily to a second test window during entry. Verify the dialog does not pull focus back from it. |
| `main-window-annotation-handoff` | Capture the same static fixture image repeatedly at the same position and scale. Recreate the same selection and marks for each overlay action that closes the capture. Collect clipboard PNG and Copy file PNG, Save and Save As PNGs, and files dragged from the overlay, editor and recent strip into the fixture drop target. Compare their decoded RGBA and dimensions to the matching preview, then check strip and quiet thumbnail scaling. Change the committed revision in the disposable library before dragging a stale thumbnail and verify refusal. Repeat the overlay's Copy file with `--folder` naming a file instead of a folder: the notice reads "Copied as file. Folder save failed", the clipboard's file is in `<library>\handoff\` and pastes with the previewed pixels. Use a rounded window or second display if available. |
| `main-window-annotation-first-frame` | Run the existing first-frame profile on matching base and annotation builds using the same test desktop, laptop power mode and display. Record median and p95 time to visible and the capture count for both. PASS if both stay within the existing timing budget with no reproducible regression. |
| `main-window-annotation-copy-file-lifetime` | In the editor use Copy as file on an annotated capture. Verify the clipboard's file is in `<library>\handoff\` and the capture's folder gained no file. Close the editor, run `mdcap-app clean --library <dir>`, then paste into Explorer and into a chat client: the file arrives with the previewed pixels. Copy something else, set the handoff file's last-write time two hours back, run `clean` again and verify the file is gone; repeat with the file still on the clipboard and verify it stays. Put a foreign `notes.txt` in `handoff\` and verify `clean` reports it and leaves it. |
| `main-window-annotation-drag-lifetime` | Drag from the quiet thumbnail and keep the button down for more than ten seconds before dropping on the fixture target: the file arrives, and the `shot` process and its foreground presence stay until the drop (Task Manager, and `mdcap-app clean` reports "deferred"). Start a drag and press Esc: the process ends promptly. Repeat the long hold from the overlay grip and from the editor's recent strip. |
| `main-window-annotation-shown-picture` | On an HDR display (the laptop has none: run where one is), aim so that a rebuilt preview appears, move the pointer to another display and back so a second preview is requested, then confirm Copy without annotating. The loupe colour at three points of the selection equals the clipboard PNG's pixel at those points. Repeat with the scripted `repaint` injection, which makes a repaint fail: the log has `repaint skipped`, the display shows the key-time picture, and the clipboard PNG equals that picture, not the earlier preview. |
| `main-window-annotation-conflict` | Open the same capture in two editor windows (two `--instance` names, one `--library`). Draw and let the first save. Draw in the second: it reports the conflict, keeps the drawing on screen, refuses Copy and switching captures, and offers **Discard changes** by button and `Ctrl+R`. Close once: the note says closing discards; close again: the window closes. Reopen and verify the first window's revision. |
| `main-window-annotation-interrupted-save` | In a disposable library, kill the editor process repeatedly while it saves pen strokes (a script that draws and kills at random delays). After each kill reopen the capture: it opens editable with either the last acknowledged revision or the one being saved, never an error, and `objects.pending` is gone after the open unless the save never committed. Run `mdcap-app clean` and verify the capture is not reported as held once it reopened cleanly; a capture whose save never committed is reported as "holds <id>: interrupted drawing save, objects.pending" and listed in `retention-status`. |
| `main-window-annotation-pen-large-selection` | Select across two displays (or the largest single display) and draw long pen and highlighter strokes for thirty seconds. The stroke follows the pointer without visible lag, the process's private bytes stay flat (no growth per stroke beyond the document), and Copy afterwards matches the preview. |
| `main-window-annotation-hotkey-during-handoff` | While the editor stages a Copy as file of a large capture in a loop (script), press the screenshot hotkey twenty times: every capture opens its overlay; none fails with a journal lock timeout in `log\shot-*.log`. Repeat while the editor saves pen strokes in a loop: the same holds, `log\annotation-save.log` has one line per save, and the row records the largest `lock_held_us`. |

### New main window hand checks (2026-12-23)

Not batch rows and not in the way of a merge: what the Windows runner cannot see. Tick a line
when it works by hand, or report what was seen.

- [ ] **Copy, save, drag.** From the Editor, the strip, one tile and three selected tiles: Copy
  pastes into a chat and into Explorer, Save as writes where it was told, a drag drops the files.
- [ ] **Delete and Undo.** Delete a capture that is open and three in the Library. Undo brings
  them back where they were. After seven seconds their folders are gone; the copies in the
  user's folder are not. Delete one and close the window at once: it is gone at the next start.
- [ ] **A capture taken meanwhile.** With the Library open, take a screenshot: it is the first
  tile a moment later, and the page has not moved.
- [ ] **Recording.** Play, mark and cut a piece, put it back, Export, Show in the folder; the
  waveform is there a moment after opening.
- [ ] **Keyboard and Narrator.** `F6`, `Tab`, arrows, `Enter`, the menu key and `Esc` alone reach
  and leave everything in the four views; Narrator reads names, not numbers.
- [ ] **Looks.** 100 % and 150 %, light, dark and a contrast theme, the window as narrow as it
  goes and maximised: nothing is cut off, blurry or flickers.

### Toolbar hand checks (redesign of 2026-12-16)

The main window and the overlay's panel these describe were replaced on 2026-12-23. For the
overlay see [the checks of its new look](#overlay-and-recording-controls-hand-checks).

Ticked on the owner's word of 2026-12-23 (see the top of
this file). They are not batch rows.

- [x] **Editor tools row.** Every tool icon is recognisable and its tooltip appears after a short
  hover with the right name and key; the chosen tool is tinted; Undo and Redo grey out when
  there is nothing to undo or redo; Copy is the accent button and Save As… beside it.
- [x] **Editor options row.** Choose each tool in turn: the caption names it, and one press on a
  colour, width, size, style, block, shape, dim, zoom or "shows" value takes it at once (no
  cycling). Select an object: the caption becomes its kind, its own colour and values are shown,
  and Duplicate, Send backward, Bring forward and Delete work and are greyed with nothing
  selected.
- [x] **Zoom in the status line.** The minus and plus buttons zoom, a press on the percentage
  fits; `Ctrl+-`, `Ctrl+=` (on a Turkish keyboard too, where `=` is Shift+0) and `Ctrl+0` do the
  same; the status text never runs under the zoom controls.
- [x] **Narrow editor window.** At 100 % display scale, snap the window to half of a 1920 px
  screen: every tool is still there. Make the window as narrow as it goes: Save As and Copy
  become icons first, the items get a little smaller, then the marking and then the drawing
  tools disappear; Undo, Redo and Copy stay; nothing overlaps and nothing runs past the right
  edge.
- [x] **Save failed.** In the conflict check above, the options row's right side shows "Discard
  my changes and reload" and it works by press and by `Ctrl+R`.
- [x] **Overlay panel.** After a selection the two rows appear under it (above it near the bottom
  of the screen, inside it when neither fits); the options row is empty for Select with nothing
  selected; Copy, Save and Close at the right of the tools row work as before.
- [x] **Overlay tips.** Hovering an item shows a small plate above the panel at the item's left
  edge, no wider than the words; it does not hide more of the selection than that; at the
  screen's top edge it goes below the panel. Redact's tip says Shift+X, and Shift+X picks it.
- [x] **Overlay press.** A press that starts on one item and ends on another does nothing; a
  press on a disabled item does nothing; keys still work while the pointer is over the panel.
  Before annotating, click and drag on the panel's empty space and on a greyed Delete: the
  selection does not change. On a full-screen selection (panel inside it), drawing a stroke that
  starts on the panel's empty space draws nothing. Press an item, drag off it: it loses the
  pressed look.
- [x] **Trim pane.** Play shows a play icon and turns into Pause while playing; Export is the
  accent button and Cancel while exporting; the recording's title does not run under Export.

### Overlay and recording controls hand checks

The look of 2026-12-23 (`mockups/out/40-*` to `72-*`). CI and Linux compare the drawing of every
state; what follows needs a real desktop. Tick by hand, at 100 %, 150 % and 200 %, light and dark.

- [ ] **First paint.** `PrtSc` a few times over a video and over a still page: the picture freezes
  as fast as before, the crosshair is there at once, and the bar at the top fades in after it
  without a flash. The pointer's own arrow or cross is not seen on top of the crosshair.
- [ ] **Moving.** Move the pointer fast across the whole display, a 4K one too: crosshair, loupe
  and outline follow without lag, and nothing is left behind.
- [ ] **Mode bar.** With the pointer at the top middle when the key is pressed, it comes only once
  the pointer has left its place. Each cell does what its key does. Window outlines whole windows; Whole screen,
  Freeform, Size with each preset, "Edit sizes…" (opens Settings). Delay 3 s ends the overlay and
  the countdown starts; Video ends it and the recording picker opens. All of it with a menu of
  the program underneath still open, and that program active before and after.
- [ ] **Dock.** Under a selection in the middle, over one at the bottom, inside a whole display,
  whole beside a tiny one at each edge. The options open on the far side and the tools stay where
  they were. A click between two items or on the shadow does not change the selection.
- [ ] **Menus.** "More tools", "…" and Size open and close by press and by `Esc`, which closes only
  the menu. The arrow keys and `Enter` work in them, and the program underneath gets none of it.
- [ ] **Two displays with different scale.** A selection over both has its frame and handles right
  on each, and the dock is whole on one of them. The bar follows the pointer to the other display.
- [ ] **Contrast theme.** Frame, dock, bar, menus and tooltips have the theme's colours and every
  item can be told apart.
- [ ] **Recording bar.** Region, window and whole display: the bar and frame are not in the video,
  nor are its tooltip and shadow. A click on the shadow goes to the program under it. The pill
  opens under the pointer and rests again two seconds after. Pause turns the frame white and
  dashed. Discard asks, Keep goes on, Discard ends it. The sound level moves with the sound.
- [ ] **Quiet card.** It rises without a jump and takes no focus. Under the pointer it stays. Edit,
  Close and a drag work, also a drag held for more than ten seconds. Delete says "Deleted" with
  Undo: Undo keeps the capture; without it the capture is gone from the library after five
  seconds, also when the pointer was on the card for half a minute before. With a quiet whole
  screen key and the pointer resting in the corner, a click goes to the window under the card.
- [ ] **Notices.** "Copied" beside the pointer goes by itself and clicks go through it. A failed
  copy (another program holds the clipboard) stays until it is pressed, and Open opens mdcap.
  While it is up the next capture key works, `Esc` closes that overlay, and the notice is gone.
  Quit from the tray works while it is up.

### Delay, preset, freeform and pointer hand checks

Not yet done on a real desktop. CI runs each of them through the program with a script (see
[ci.md](ci.md)); what follows is what a script cannot see. Tick by hand, on a scaled display and
an unscaled one.

- [ ] **Countdown pill.** Tray, "Capture after 5 seconds". The pill counts down in the upper right
  corner of the display with the pointer, clicks go through it, the program in front keeps the
  focus, and typing goes on. Open a menu meanwhile: it is still open in the picture, and the pill
  is not in it.
- [ ] **Countdown keys.** `Esc` ends it. With `Ctrl+Shift+F7 = delay:10` in Settings the key
  starts it and the same key again ends it. `PrtSc` during the countdown takes a picture at once
  and no second one follows. Record during it does nothing.
- [ ] **Countdown and the rest of the computer.** Start `delay:60` and put the computer to sleep.
  On waking there is no picture and no tray warning, and `PrtSc` works. Start it again and open
  mdcap from the tray: the main window opens. Start it again and choose Quit: mdcap ends.
- [ ] **Presets.** Enter `Banner 1200x630; Wide 16:9` in Settings. `1` shows the frame at the
  pointer, a click places it, the saved picture is 1200 by 630 on both displays. `2` and a drag
  draws a 16:9 frame whose handles keep the shape. Typing `1280x720` and `Enter` still sets that
  size. On a display smaller than a preset the overlay says that it is larger. `1`, a move of the
  mouse and `2` change to the second preset.
- [ ] **Preset key.** A row `preset:Banner` opens the overlay with the frame in hand. Rename the
  preset: Settings marks the row, and the key opens ordinary aiming with a notice.
- [ ] **Freeform.** `O`, draw round something. The line follows the pointer without lag, the shade
  covers everything outside it, and moving or resizing the selection takes the outline along.
  Paste into a program that shows transparency. Annotate it, close it and open it from the
  strip: the cut and the annotation are there.
- [ ] **Freeform in HDR.** On an HDR display with a bright picture, the kept JPEG XR has the same
  outline as the PNG.
- [ ] **Pointer.** `P` shows the pointer exactly where it was at the key, at the size it had, on
  both displays, with the ordinary arrow, a text caret and a large accessibility pointer.
  The text caret can be seen on a white page and on a dark one. Confirm: it is in the pasted
  picture. In the editor `P` hides and shows it, and it can be
  dragged and deleted.

### Pin hand checks

CI proves these on one display at 100 % with drawn pictures; nothing here was tried on a real PC.

- [ ] **In place.** `Ctrl+P` over text on a display at 125 or 150 %: the pin lies on the pixels it
  came from, not a pixel off, and the text is as sharp. The active program stays active.
- [ ] **By hand.** Drag, wheel, `Ctrl`+wheel, double click, and the four buttons. The wheel is smooth
  on a large pin, and a precision touchpad moves one step at a time. Tap and drag on the touchpad
  moves the pin and does not close it.
- [ ] **Typing.** With the pointer on a pin of a whole 4K screen, turn the wheel and type in the
  active program at once: no letter comes late.
- [ ] **Esc.** With the pointer on a pin `Esc` closes it and nothing else happens in the active
  program, also when the key is held. With the pointer beside it `Esc` goes to the program. With an administrator's
  window active the pin's Close button still works.
- [ ] **Capture over a pin.** Rest the pointer on a pin and press Print Screen: the overlay shows
  what is under the pin, controls under it are offered, `Esc` closes the overlay, and the pin is
  still there.
- [ ] **Recording.** A pin over the recorded region is not in the file; with "Exclude pins from
  captures" off it is.
- [ ] **Menu.** Right click: every item, a press elsewhere and `Esc` close it. Save as opens in front.
  Quit mdcap from the tray with that dialog open, then save: the file is there, and the pin goes.
- [ ] **Mouse through.** The program under the pin takes clicks and the wheel. Tray, Pins: Unlock
  all, one pin by its title, Close all.
- [ ] **Displays.** Unplug the display a pin is on, plug it in again, change its scaling, turn it, put
  the PC to sleep: the pin is always reachable and comes back to its place.
- [ ] **Above.** Restart Explorer; open a borderless full-screen program, a video and an exclusive
  full-screen game: the pin stays above the first two and does not disturb the third.
- [ ] **Coming back.** With "Bring pins back at start" on: sign out and in, and quit and start mdcap.
  Place, zoom and opacity are the same. A pin that was closed, and one whose capture was deleted,
  are not there, and `<library>\pins` is gone after the last is closed. A capture cropped in the
  editor is pinned over the cropped part and comes back like the others.
- [ ] **Memory.** Private memory of `mdcap-app.exe pin` with one pin, ten pins and a whole 4K screen,
  at rest and after the pointer was over one, and with a few zoomed in as far as they go.

### Text recognition hand checks

CI reads drawn text and a code through the helper process on Windows Server with an English
recognition language, runs the overlay's side of the mode on the runner's desktop with a page of
its own, and tests the editor's side without a screen. Real hotkeys, the clipboard, opening a
link, other languages, HDR and real pages have not been tried, and nobody has used it by hand.

- [ ] **Overlay, copy.** Select a part of a web page, press `Ctrl+T`, drag over two lines and press
  `Ctrl+C`; paste into Notepad. Then `Ctrl+A`, `Ctrl+C`. The program underneath stays the active
  window all the time.
- [ ] **Overlay, leave.** `Esc` leaves the text and the selection can be changed again; `Esc` again
  works as before. `Ctrl+C` with no text shown copies the picture.
- [ ] **Turkish text.** With a Turkish recognition language installed, ı, ş, ğ and İ are read. With
  two languages installed the "…" menu of the text bar offers both.
- [ ] **Code.** Outline and card of a QR code on a web page. The first click opens nothing; Open
  on the card opens the browser and the overlay closes.
- [ ] **Redact all.** On a page with an e-mail address and a card number: the boxes cover the whole
  words, one undo takes them back, and the pasted picture shows nothing of them.
- [ ] **Broken over lines.** In a narrow terminal, a long token that goes over two or three lines:
  every line of it is framed, and the prompt under it is not.
- [ ] **One line.** A selection drawn tightly round one line of text is read, and its boxes are on
  the words.
- [ ] **Editor.** The same on a stored capture, cropped and zoomed. After a restart the redactions
  are still there and can be moved.
- [ ] **Editor, the panel.** Untick a row, press Redact, then Undo on a row and `Ctrl+Z`. Copy text
  after a redaction: the covered words are "[redacted]". A drag through the panel's text selects
  the same words on the picture. Under 890 wide the panel is a sheet with tabs.
- [ ] **HDR display.** `Ctrl+T` on an HDR window reads the picture that is shown.

### Scrolling capture hand checks

CI joins generated pages, and on Windows Server scrolls a window of the test's own through the
real overlay, screen copy, library and result (see [CI](ci.md)). Real programs, real keys, the
clipboard, HDR and more than one display have not been tried, and nobody has used it by hand.

- [ ] **A long web page.** Select its content in a browser, press `S`, turn the wheel to the end at
  an ordinary pace and press `Enter`. No row is missing or doubled, a fixed header is there once,
  and the browser stays the active window all the time.
- [ ] **By keyboard and scroll bar.** `Page Down`, `Space` and dragging the bar reach the program.
  A jump larger than the region turns the frame to the warning colour; scrolling back joins again.
  `Enter` while the place is lost gives a page whose bar says that the end is missing.
- [ ] **Look-alike rows.** In a long folder in Explorer (details and large icons), and on a web page
  with a grid of cards under a fixed header, hold `Page Down` and drag the bar. Either every row
  is in the page or the bar says to scroll back; it never says "Already taken" over new rows.
- [ ] **A row under the pointer.** With the pointer over a list that shades the row under it
  (Explorer, a table on a web page, the Settings app), light and dark, turn the wheel to the end.
  The page joins all the way. A shaded row may be left in it here and there.
- [ ] **A page that moves by itself.** With an animated banner or a video in view the page still
  joins, and the bar does not say at rest that it all looks alike.
- [ ] **Other programs.** The same in Explorer, a code editor, a PDF reader, a terminal and a chat.
- [ ] **Automatic mode.** `A` scrolls the browser to its end and stops there. Moving the mouse
  stops it. In an elevated window (Task Manager) the bar says to scroll by hand, and that works.
- [ ] **The end.** The finished page is shown whole. Copy pastes into Paint at full size, Save
  puts it in the folder, Edit opens it in the main window, and Close leaves it in the library.
  Pin shows a long page small enough to be seen whole, and "Actual size" in its menu enlarges it, or
  says that a page of more than 16,384 rows is too long for that.
- [ ] **Cancel.** `Esc` during the scrolling brings the frozen selection back, and its own keys
  work again.
- [ ] **Two displays and scales.** On a display at another scale the strip, bar and plate are
  sharp and beside the region. A selection over both displays is joined.
- [ ] **HDR display.** Ordinary windows look right in the page. A video in HDR is expected to be
  wrong, as in the frozen picture.
- [ ] **Speed.** On a full-height region of the 3440 x 1440 display the strip follows without
  trailing far behind, and the program scrolls as smoothly as without mdcap.

### Screen reader hand checks

CI proves the names and the event through UI Automation. No screen reader has been tried. Start
Narrator (`Ctrl+Win+Enter`) and, if it is there, repeat the first two with NVDA.

- [ ] **Overlay.** Print Screen: "mdcap screenshot: select an area" is heard. `F`: "selected" and the
  size. `Esc` twice closes it. The active program keeps the focus all the time.
- [ ] **Notices.** Copy, and copy a colour with `C`: the notice is spoken before it fades.
- [ ] **Under the pointer.** With the pointer on the tools, the options and the pins, Narrator reads
  the window's name with the chosen tool. Choosing another tool changes it.
- [ ] **Recording.** The picker says that the recording starts. Without sound, pause and the
  question before Discard are heard. With system sound only the pause is, and the question while it
  is paused: play the file back and listen for Narrator's voice, which is not to be in it.
- [ ] **Scrolling.** What to do next is heard when it changes, and not again and again while the page
  moves.
- [ ] **A quick hand.** Change tools and selections fast for a while: Narrator does not lag behind
  with old names, and the overlay stays as quick as without it.

### Element detection hand checks

Element detection (outlines for controls inside a window) was merged from
PR #31 before these ran. Run them on the laptop at the merged main commit and
record PASS, or REVIEW with what was seen.

- [x] Run `-Phase regression -Only '*live_own_window_control_rectangles*'`
  under `-OnAcOnly` at the merged commit. Both runs must pass and print
  `elements window=0 offered=1` and `elements window=0 withheld=changed`.
- [x] Run the first-frame profile on the merged commit and on the main commit
  before the merge, on the same desktop, power mode and display. Record median
  and p95 time to visible for both. PASS if detection adds no reproducible
  regression within the existing budget.
- [x] Take ten screenshots each over File Explorer, Edge, Settings, Notepad and
  a game or other DirectX window. Count how often a control is outlined after
  the pointer rests on it, and note any outline that is offset or covers the
  wrong thing.
- [x] Open the Start menu and the notification centre, then press the
  screenshot hotkey. Controls of the window behind them must not be offered
  where the menu covers them.
- [x] With a maximised window on a second monitor, press Tab for live mode,
  pick the window, and confirm. The saved picture is cut to that monitor, the
  same as its outline.

### Querying the main window selection

A running main window publishes its acknowledged selection in
`<library>\log\main-window-<pid>.txt`. Use the PID of the owning main window:
the one live `mdcap-app ui` process of the session, executable and library (a
launch that reached an open window has already exited). Read
`selected=<capture-id>` and compare it to the expected library ID. Poll during
a switch because `selected=-` means no capture has been loaded yet. The file
is written through a uniquely named temporary file and renamed into place, and
the window removes its own file on normal close. Ignore files whose PID has no
matching live main window. After a second take, the owner retains the original
process command line while this file reports the newer ID.

The product recording route checks reuse this way: after each take
`Wait-ProductMainWindowSelection` waits for exactly one main window of the
library whose status file names the newest take, and writes its PID, selection
and original command line to `<case>-editor.txt`. A second window for the same
library fails the case, as does a window that never selects the take.
`scripts/live-batch-unit.ps1` covers the check with fixtures.

### Recording options and cleanup hand checks

CI has no hardware encoder, no HDR display and no user's library, so these need the reference PC.
Use a named instance with its own library for the cleanup rows.

- [ ] **AV1 and HEVC takes.** In the picker press `V` until the bar shows HEVC, record ten seconds
  of motion with sound, then the same with AV1. The bar shows no fallback reason, and both files
  play with sound in a player that supports them.
- [ ] **Fallback on a PC without the encoder.** Choose AV1 where the graphics card has no AV1
  encoder. The take is H.264, the bar says why, and the choice is still AV1 next time.
- [ ] **Keep HDR.** On a display in HDR mode choose HEVC or AV1, press `H` and record HDR content.
  The file is tagged PQ/BT.2020 and looks right on that display. With H.264, for a window and on
  a display in SDR mode, `H` stays off and says why.
- [ ] **HDR mode change during a Keep HDR take.** Turn HDR off in Windows while recording. The take
  ends by itself, the file is whole and a notice says why.
- [ ] **Preview of AV1, HEVC and HDR10 clips.** Open each in the trim editor: play, seek, step,
  trim and export. The HDR10 clip looks like the content in SDR, or the editor says that this
  display adapter cannot show it, never that a video extension is missing.
- [ ] **Missing extension.** Without the AV1 (or HEVC) Video Extension the editor names it, and
  trimming and exporting still work.
- [ ] **Cleanup stays undecided after the upgrade.** With an existing library and settings file,
  start the new version, take screenshots and a recording, and restart the computer. Settings ▸
  Library says "Never" and "No limit", "Clean now" is disabled, every capture is still there, and
  the resident log has no `cleanup: started` line.
- [ ] **Turning cleanup on.** In a disposable library choose an age or a size that some captures
  are over. The row says "Counting", then a question names the limit and the count, and the low
  disk rule beside a size limit. No changes nothing. Closing Settings while it still counts asks
  nothing. After Yes and the next screenshots the log shows the passes, and after ten minutes a
  pass deletes what the count named. The Library's storage line shows the limits. "Never" and "No
  limit" stop it without a question.

### Updater hand checks

CI proved the parts in [ci.md](ci.md#the-updater). These need a PC and, for the last three, a
published release that is newer than the installed one.

- [ ] **Undecided after the upgrade.** Install the first version with the updater over 0.5.0 and
  start it. Settings ▸ Updates says "Not decided yet", and the resident log has no "Update check"
  line. "Check now" answers in one line. "Keep off" and the switch each write one record, and turning
  the switch on adds no "Update check" line to the log before the next start.
- [ ] **No network, and a network with a sign-in page.** "Check now" says which of the two it is.
  At the start only the log has it.
- [ ] **A portable copy.** Unpack the ZIP elsewhere and start its window: the button for a newer
  release opens the release page.
- [ ] **The notice.** With the check turned on, start mdcap with a newer release published. One
  notice names it, a click opens Settings at Updates, and the next start shows no second one.
- [ ] **Restart to update.** With an unsaved annotation open, press it: the window saves or asks as
  on any close, closes, and comes back at Updates in the new version. The tray icon is back, and
  the folder `%LOCALAPPDATA%\mdcap\update\setup` is gone a few seconds later.
- [ ] **Restart to update with annotations that cannot be saved.** Open one capture in two editor
  windows as in `main-window-annotation-conflict`, so that the second one's drawing is in conflict,
  and press it there from Settings: Settings closes, the picture and its drawing stay, and the line
  under it says why. The first close by hand says to close again, the second closes and installs.
- [ ] **While recording.** Press it during a recording: it is refused at once, and the recording
  goes on.
- [ ] **With pins.** With two pins on the screen and "Bring pins back at start" off, the line beside
  the button says that they close and stay closed. With it on nothing is said, and after the
  update both are back in their places.
- [ ] **A pin made during the download.** With it off, press "Restart to update" and pin something
  before the download ends: nothing is installed, the Updates page opens and says that there are more
  pins now. The next press installs.
- [ ] **A second window open.** Have a capture open in one mdcap window and update from another: the
  page says that mdcap was busy, and the pins and the tray icon were there all the time.

### Settings hand checks

These rows run as REVIEW stages in the R26 plan. Select them with
`-Phase r26 -Only 'settings-*'`. Use a fresh directory created inside this
batch's run and a unique named instance. Start the fixture processes with
process-local APPDATA and LOCALAPPDATA pointing to directories inside the run,
and give the resident an explicit `--log <run-directory>/resident.log`.
Point the resident and direct `mdcap-app ui --page settings` launches at
the same library with `--instance <name> --library <run-directory>`. Named runs
put their editable settings in the test library's `settings/settings.txt`.
Before starting the resident, seed that file with `version=1`, a benign
comment, an unknown field, and only a private test chord in `keys` such as
`Ctrl+Alt+Shift+F10 = select`. Choose a chord that registers successfully.
Such a file states none of `folder_copy`, `windows_key_takeover` and
`start_with_windows`: the three are "not decided", which is what the rows
below start from. With an unknown field in the file, a folder the file does not
state is not taken as the system default, so the folder-copy row states both
folders.
Use a dedicated test window with disposable content for capture checks.
Verify its identity and foreground before any input. These hand checks
use operator input and do not inject SendInput.

| Row | Evidence for passing |
|---|---|
| settings-page-and-single-window | Open Settings from the tray twice with the main window already open and minimized. Confirm the same window is restored, the Settings page opens, and Esc returns to the prior selection. Walk all groups with the keyboard and Narrator, including hotkey row names, Add and Remove, disabled options, status messages and Open settings file. Check at high DPI and with a Windows contrast theme. Change one item and compare the file byte for byte to confirm that only its record changed. Not decided: with the seeded file, confirm that Folder copy, Use the Windows capture keys and Start at sign-in each show "Not decided yet" with a reason and a Keep off button, that a capture taken now leaves nothing outside the library, and that Keep off writes exactly one record (`folder_copy=off` and so on) and removes the notice. Missing file: with the page open, delete the settings file, change Theme, and confirm that nothing is created, the page says the file is missing and keeps showing the last settings; put the file back and confirm the page follows it. Stale draft: type a new Recording folder without leaving the field, change `recordings_folder` in the file with an editor, then leave the field; the page must refuse the draft, say the folder was changed elsewhere, and the file must keep the editor's value. Legacy codec: with `codec=hevc` in the library's `record-choices.txt` and no `record_codec` in the settings file, turn on Keep HDR; it must save, and the file must then state both `record_codec=hevc` and `record_hdr=true`. Library group: set the three limits (a non-number is refused with the draft kept), press Clean now with no capture or recorder running and read the result line and the library size (the seeded unknown field makes the cleaner refuse the limits and say so; remove that line to see a pass run); with a `retention-status` whose stop is the clock's (after a pass, set the laptop's clock back a day and run `mdcap-app clean --library <run> --instance <name>` twice; set the clock right again afterwards), confirm "Cleanup paused: ..." in Settings and in the main window's info bar, and that The clock is right shows the date and time and on Yes turns the status into "waiting". |
| settings-hotkeys-live-reload | Add, change and remove a row. Reject a duplicate and a bare printable key. Open a conflicting chord registration in a private fixture and verify the row shows the Windows refusal. Replace the settings file externally and verify the new chord and inherited screenshot after-action apply with the same resident PID. Compare idle CPU and thread count with the established resident baseline after the reload finishes. |
| settings-recording-and-folder-copy | Use product capture routes to exercise the saved frame rate, countdown, sound and pointer choices. Verify All, Explicit saves only, and Off, with both folder paths under the run and a template with a title and counter. Confirm separate library files survive with Off and that the quiet thumbnail still opens the right capture. Compare the recording options on a second take after editing the file. Decision at capture: start a recording with the recording folder set to a folder under the run, and before stopping rename that folder away and create a new empty folder of the same name; after the stop the new folder must stay empty, the recording must be in the library, and the completion log must say the folder is not the one chosen when the recording was taken. Rename the folders back and run `mdcap-app complete --library <run> --instance <name> --retry`: the copy must now appear. Editor export: open a recording, make the settings file unreadable for the page (for example put a second `version=` line in it), press Export, and confirm a Save dialog asks for the place instead of writing to Videos; cancel it and confirm nothing was written. Picker: with HEVC and Keep HDR, aim at a window and confirm the overlay says "Keep HDR requires a display or region target". |
| settings-startup-and-windows-keys | Run the journalled registry check with the resident closed. It runs on the laptop's real registry with batch-owned settings and backup directories. It exercises startup on and off, takeover and restore, and compares raw type, bytes and absence. The commands run in the batch's kill-on-close job. The run journal records each value's raw original first, then for every write (the row's own or one an mdcap command makes) a sequence number and the result that write may leave before it is made, and the exact value it left once it is checked; each record is flushed before the command or edit. Only the latest write's result is the row's, and the one before it while the latest write may not have happened; an older result the user sets again later is theirs. Normal cleanup and `-Restore` replay it value by value: a value is written back only while it still holds what the row's latest write left, a value the row never reached or that already holds its original is left alone, and a value changed to anything else is kept and reported as a conflict. Each settled value is marked and flushed at once, so a replay after a later cleanup failure writes nothing again. `scripts/live-batch-unit.ps1` covers these cases over an in-memory registry, including the Run entry's delete, on and off sequence, and Windows CI runs it. A journal of the earlier format is closed with a report and writes nothing. The automated row sends no input and does not restart Explorer. Record Search, Run and Print Screen behavior separately after an operator-approved Explorer restart inside a journalled session. In that same journalled session, with the default-instance resident running on batch-owned `APPDATA` and `LOCALAPPDATA` (no `--instance`, so it follows the settings file into the registry; quit any other mdcap first, and seed `%APPDATA%\mdcap\settings.txt` as above), check by hand: (1) with the seeded "not decided" file the resident changes no registry value, creates no Run entry and does not hold Print Screen; (2) turning Use the Windows capture keys on in Settings sets both values, `takeover-backup.txt` begins with `mdcap-owned-registry 1` and lists both as `applied`, and Print Screen reaches mdcap; (3) setting `PrintScreenKeyForSnippingEnabled` back to its original with `reg add` and restarting the resident leaves the value alone, Settings shows "changed outside mdcap" with Keep the Windows values and Take the keys again, Print Screen is not held, one warning balloon names the change (clicking it opens Settings) and the tray keeps its warning icon until it is settled; (4) Keep the Windows values restores `DisabledHotkeys`, leaves the Print Screen value as set by hand, removes the journal and writes `windows_key_takeover=false`; (5) with a backup file of the first format (the two original lines only) and the registry holding `SR` and 0, the resident reports the keys as taken and Restore Windows keys puts the originals back; (6) suspending a process that holds the settings writers' mutex or `Global\mdcap-windows-settings-<sid>` (for example a paused `mdcap.exe --takeover` under a debugger) leaves the tray menu and a non-Windows hotkey responsive, and the log shows the pass being tried again; with the Windows settings call itself held for more than ten seconds, the log says Windows is not answering, the Settings page says so beside the Windows rows, and a change made then says it waits and is made once the call returns. |
| settings-owed-copies-and-network-folders | In the named run, record a short clip with folder copy on, then remove the folder it was copied to and edit its `meta.txt` so that `export.pending` is back and the copy is owed (or interrupt the copy and remove the folder). Open Settings › Library: the recording is listed with the reason ("… is missing or isn't the folder chosen then"), an info bar in the main window says one recording still owes a folder copy, and nothing is created in the removed folder. Copy now copies it to the current recording folder (in a named run, the library's `exports`) and the list empties; with a second such recording, Choose folder… opens the folder picker and copies it to the folder picked. On the default instance, type a `\\server\share` path and a mapped network drive as the Recording folder: both are refused with "Network folders can't receive copies: mdcap can't verify that it's still the same folder." and the file keeps its folder; a local folder that is a directory link to a share is refused the same way. Put the removed folder's drive back instead (a USB stick used as the recording folder): the retry copies it there and the list empties; pressing Copy now on a list still showing it says where it already is. |

Quit only the named resident and its fixture tools. Remove only files and
directories created for these cases. Do not rename or overwrite the laptop's
existing settings, library, or takeover backup to make the fixture run.
