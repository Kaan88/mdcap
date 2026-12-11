# Live batch session

Run desktop tests after the owner has freed the machine. Keep the Windows user
signed in and the desktop unlocked. Close the tray instance of mdcap and wait
for its standby and recorder children to exit. The batch refuses to start when
it finds mdcap processes. It does not stop or restart the owner's instance.

## Checklist

- [ ] Connect AC power, leave the lid open, and keep the desktop unlocked.
  The laptop refuses to start on battery or when AC status is unknown.
  The keep-awake request covers display idle and system sleep while the batch
  process is alive. The operator is responsible for the lid and any screen
  saver or automatic lock policy.
  Leave the audio mix quiet except for the test tones. Close or cover any
  private windows before collecting screen recordings.
- [ ] Check the interactive desktop with
  `powershell -NoProfile -File .\scripts\live-batch.ps1 -Preflight`.
  It reports the session and input desktop, display modes and HDR, GPU,
  active/default render endpoints, media tools, Rust, effective Cargo
  target and intermediate directories, mdcap processes, disk space,
  elevation, AC status, and screen-saver and lock settings. It
  performs no build and changes no settings. Display/HDR reporting needs the
  logged-on desktop. A plain OpenSSH shell lives in a different session.
- [ ] Confirm `ffprobe.exe` and `ffmpeg.exe` are on PATH. WinGet Links and the
  known Shutter Encoder directories are also checked. The runner logs skips
  for tests whose required executable is missing. Optional external
  cross-checks built into a test may still fall back to its internal index.
- [ ] Check the R17 pair on the laptop. Speakers should be the console
  default, with **CABLE Input** active as the alternate. The exact name
  selects the candidate. Its PnP ancestry must identify hardware ID
  `VBAudioVACWDM` before the runner supplies its exact endpoint ID and logs
  the selection in `r17-endpoint.json`. An unavailable or unverified pair
  skips the laptop switch. Any stage can emit `REVIEW: ` at the start of a
  stdout line to flag qualified evidence.
- [ ] On the reference PC, turn HDR on for the HDR display smoke and future
  GPU-held work. Confirm 3440 × 1440 at 143 Hz before interpreting the
  native recording evidence against DESIGN. On the laptop the run is
  always labelled **other hardware**, including when its results pass.
- [ ] Leave at least 15 GiB free on C: and on each effective build and
  output drive before starting. The batch prints Cargo's target and
  intermediate paths and refuses a missing or full drive. The laptop
  uses the repository's default target directory on C:.
  For a standalone run, disk cases use one VHD at a time and require 5 GiB
  free on the VHD host volume and an already elevated token. The start-refusal
  case uses 1.5 GiB and the mid-take cases use 2.5 GiB each. Remote VHDs
  are provisioned by the admin SSH host for the limited session.
- [ ] Check that Edge and Windows Media Player are available for playback.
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
| regression | 28 min | The ordinary workspace suite runs first because it still includes native D3D11 tests. The exact ignored inventory follows `git grep -n -A4 '#\[ignore' main -- crates/` at `999b27e`, plus the HDR WGC conversion check moved out of the ordinary suite. Up to 44 exact assertions run here, and the three warm duplication tests run later in `gpu-held`. Recorder flash-and-click, R16 pause-with-playback, R16b minimize, R17 endpoint change and live controls repeat three times. Some tests also repeat takes internally. |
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
needs a fresh disposable Windows account (no mdcap library and no
`Videos\Screen Recordings` yet), an unlocked desktop, and ffmpeg and
ffprobe. Keep test environment overrides cleared.

```powershell
.\scripts\live-batch.ps1 -Phase product-record -DryRun
.\scripts\live-batch.ps1 -Phase product-record -ProductRecordProfile
.\scripts\live-batch-remote.ps1 -Commit <prepared-commit> -Phase product-record -ProductRecordProfile
.\scripts\live-batch.ps1 -Phase product-record -ProductRecordProfile -Interactive
```

The dry run lists the cases and how each is driven. `-Interactive` keeps the
earlier operator flow: the same cases and assertions, with a prompt per case
instead of synthetic input, and it always ends REVIEW.

**Keys.** When the profile has no `%APPDATA%\mdcap\keys.txt` the stage
writes one (`Ctrl+Alt+Shift+F9` select, `F10` record, `F11`
record-last-region, and `Win+Shift+R` record) and leaves it there. It then
reads the resident's `--status` rows and drives the first *registered* row
of each mode with `SendInput`, so the key travels the same way a physical
key does and reaches `RegisterHotKey`. An existing key table is used as it
is; a mode without a registered row fails the stage with the rows it found.

**How the cases are driven.**

| Case | Input | Checked |
|---|---|---|
| `baseline-screenshot`, `post-screenshot` | Select hotkey, a drag over the middle of the primary display, Enter | A finished screenshot in the resident log; its timing lines are saved for comparison |
| `tray-region-bar` | Tray menu → Record; region drag, Enter; the bar's Pause, Resume, Stop | Menu id 104 and the start lines in the log; title of the controls follows Pause/Resume; one finished ID, decodable H.264, one byte-identical Videos copy; the editor shows the ID |
| `key-window-key` | Record hotkey; click on a Notepad the stage starts and closes; Enter; the same hotkey | `hotkey: record key: start` then `stop`, the same key logged twice; take evidence as above |
| `tray-display-tray` | Tray Record; pointer on the primary display, `F`, Enter; tray menu → Stop recording | Menu ids 104 and 110, `menu: stop recording`; take evidence |
| `last-region` | RecordLastRegion hotkey; Enter without selecting; bar Stop | The pick is accepted only if the screenshot region was restored; take evidence |
| `cancel` | Tray Record; Escape | `Done(Cancelled)`, no recording, no copy |
| `back-to-back` | Two tray takes; the second starts as soon as the menu offers Record | Two IDs, two copies; the window opened for the first take shows the second (`selected=` status file) |
| `quick-double-press` | Record hotkey twice, 150 ms apart; 14 s wait | One start, a Stop decision, `Done(Cancelled)`, no recording and no notice |
| `nested-modal` | Hotkey take; tray menu → the Windows keys item, whose message box is left open; bar Stop; then Cancel in the box | The take finishes and the editor shows it while the box is still open |
| `open-mdcap` | Tray menu → Open mdcap | Exactly one main window of the library |
| `end-recording` | Hotkey take; the recorder is suspended (`NtSuspendProcess` on the process found by executable, arguments, library and session, and checked by creation time); Record hotkey; End recording → No; End recording → Yes | No End item before the notice; the "not responding" notice; No leaves the recorder alive; Yes ends it; `record: ended recorder pid`, `recording recovery: started`; the tray menu gains "Open recovered recording"; the take's clip decodes |

After every case that used the capture helper the stage also requires a
fresh ready standby helper and that the previous picker process has exited.

**The pieces.** The tray icon is right-clicked where
`Shell_NotifyIconGetRect` reports it. A new profile usually keeps the icon in
the overflow flyout, where the shell reports no rectangle; the menu is then
asked for the way a second start of `mdcap.exe` asks, which shows the same
native menu at the pointer, and the stage ends REVIEW with that one reason
(click the icon by hand once). Menu items are found in the open popup by
command id (`MN_GETHMENU`, `GetMenuItemRect`) and clicked at their centre.
The recording controls publish the centre of each offered button as window
properties (`mdcap.control.stop`, `.discard`, `.pause`), so the bar and the
display pill are clicked without knowing their layout. Message box buttons
are found by control id. Every wait is bounded and fails with the name of
the step.

**Cleanup.** Whatever fails, the stage resumes a recorder it suspended,
asks the resident to quit for as long as an idle recorder needs to leave by
itself, ends a recorder that is still there by its process id and creation
time (its take is recovered at the next start), and ends the resident it
started if it still will not quit. The first error is the one reported. The
batch's own restore puts the pointer and the default audio device back.

The harness saves the resident log excerpt and standby status per case,
`keys-driven.txt`, `menu-route.txt` and `verified-clips.txt`.

#### Product route hand checks

These need eyes, ears or a state the stage cannot produce, and are not part
of the unattended run. Record them next to the stage results.

- [ ] **Look and feel.** The picker closes while recording continues; the
  frame, bar and display pill are absent from the decoded clips; recording
  does not bring a capture window to the front (the native tray popup may
  take focus when it is opened); the bar and pill look right at the
  laptop's scale.
- [ ] **Playback.** Play one of the verified MP4s in Windows Media Player
  and in Edge and check picture and sound, with motion and sound on screen
  during the take.
- [ ] **The tray icon itself**, when the stage reported that the shell hid
  it: left-click captures, right-click opens the menu.
- [ ] **Win+Shift+R.** After the approved Windows-key takeover and Explorer
  reload, check that the resident reports the key held and that the
  physical key opens mdcap. Recheck after sign-out and sign-in, sleep and
  unlock, and Explorer restart. Restore the Windows keys afterward, reload
  Explorer and verify Windows owns its shortcuts again.
- [ ] **Tray restart during a take.** Start a take, end the resident
  process in Task Manager and start `mdcap.exe` again. The tray icon turns
  red, the menu offers **Stop recording** and not **Record**, and the
  Record key stops that take. It must never open a second picker while the
  recorder process is alive.
- [ ] **Deadlines with the menu open.** Press Record, press it again at once
  and open the tray menu and leave it open: the pick is cancelled while the
  menu is still open. With a take running, leave the menu open, stop from
  the bar and confirm the automatic editor opens without closing the menu.
- [ ] **Killed processes.** End the picker (`mdcap-app shot`) in Task
  Manager before Arm, and again right after Enter; end the recorder during
  a take. Record is offered again, and the tray icon returns to normal
  within about a second.
- [ ] **Two builds.** Run a resident with `--app` pointing at an
  `mdcap-app.exe` whose `MDCAP_BUILD_ID` differs. The tray shows "mdcap was
  updated; restart it" once, Record and the capture items stay enabled, and
  the main window of the other build appears with the notice in its title.
- [ ] **Start refusals.** Recorder-busy refusal, missing media support and
  start refusal on low space, using controlled laptop setups; the named R26
  disk cases give the deterministic disk coverage.

### Laptop through SSH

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
user's interactive session restores audio and cursor independently of VHD
cleanup over SSH. A failed VHD cleanup leaves the storage journal pending.
Monitor an already-started restore
with `-Resume`. Use an explicit `-Restore` to retry a failed recovery.

```powershell
.\scripts\live-batch-remote.ps1 -Restore <request-id> -RemoteRoot C:\ProgramData\mdcap-live-batch\laptop
.\scripts\live-batch-remote.ps1 -Resume <request-id> -RemoteRoot C:\ProgramData\mdcap-live-batch\laptop
.\scripts\live-batch.ps1 -Restore <path-to-timestamped-run>
```

The launcher rejects a missing request under the supplied remote root.
A pending `restore.json` records audio roles and the physical cursor.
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
| `specimen` | Generates images for visual inspection. |
| `measure_3440x1440_preview_playback`, `time_per_frame_at_3440x1440` | Timing benchmarks. |
| `ffmpeg_lag` | AAC priming diagnostic with a fixed Shutter Encoder path. |

### Hand-check after the machine run

- [ ] Inspect the R19c running and paused bar/pill PNGs. Review text fit,
  pause/resume affordances and clipping at **100%, 150% and 250%**.
  The automated run uses the current primary display scaling. Change the
  remaining settings by hand, sign out if Windows requires it, and rerun
  `-Phase r19c` when the desktop is free. Check the bar pause button in use.
- [ ] Open the acrylic trim editor. Inspect the R21 shell, R22 playback and
  seeks, R23 trim range and persistence, R24 preview sound and seek behavior,
  and R25 export. Keep playback manual. The coordinator verified Windows
  Media Player on the first laptop run. If an Edge launch helper is added
  later, require `--no-first-run --disable-sync --disable-features=msImplicitSignin,EdgeSignin`
  to disable first-run setup, sync and implicit sign-in.
- [ ] For R20, confirm the copy lands in Videos and exercise its notices
  for low space and a failed destination.
- [ ] Record while switching virtual desktops. Check an elevated window
  and a UWP app, including minimize/restore and stop.
- [ ] Physically unplug a sound device during a sound-enabled take and
  check the warning, recovery and playable output.
- [ ] On the reference PC, confirm the display physically goes dark and
  wakes up in arm D's display-off cases. Review the copy/fresh rates and
  memory with AcquireOnly. Check a flip-model app and real HDR video
  separately for their presentation behavior.
- [ ] Exercise hide-to-tray with Teams, Slack, Discord and Steam.
- [ ] On mixed-DPI monitors, move the capture or target between displays
  and check geometry, text, pause and resume.

### Main window hand checks

The `main-window-*` stages in R26 write REVIEW rows and leave desktop interaction to the operator.
Use a disposable Windows profile or disposable test libraries. Record PASS for each matching
outcome, or REVIEW with the observed behavior and capture ID. Use
`-Phase r26 -Only 'r26/main-window-repeated-open' -DryRun` to list one row.

| Stage | What to verify on the laptop |
| --- | --- |
| `main-window-empty-library` | Open mdcap from the tray with an empty library. The recent strip and the empty message appear. Take a screenshot and use Open again. The screenshot appears in the same window. |
| `main-window-populated-library` | Include an old unused screenshot, a committed exact PNG, an original-only screenshot with an offset selection and a recovered MP4. Verify newest-first order, thumbnails or appropriate placeholders, selection after scrolling, and the recording duration badge. Compare Copy and Save As PNG to the confirmed pixels, including transparent gaps, and compare the original file hash before and after viewing. An unused screenshot can be viewed and shows Copy and Save As disabled with the reason in the status line. A legacy original-only crop without a journaled desktop origin or confirmed corner geometry is view-only in the same way, and so is a capture next to a damaged journal line, while captures taken after the damage keep both outputs. In the disposable library, remove or damage an asset and verify the pane reports it while other items still open. |
| `main-window-repeated-open` | Open twice quickly, then select a different item, minimize, and choose Open again. Verify one main window for the library and instance, restored with its selection intact. Repeat with a direct open-by-ID and verify the requested item is selected in that window. |
| `main-window-thumbnail-and-key-edit` | Click a quiet screenshot thumbnail after it appears. Verify the viewer opens the matching capture. Repeat using Ctrl+E after selecting a region and with a per-key Open editor action. Verify wheel zoom, drag pan, Fit and PNG output. |
| `main-window-foreground-and-deferral` | With another app active, verify an ordinary capture keeps that app in front. Use tray Open and verify the window comes forward. Finish a recording or request Edit while a later capture is active, and verify the editor waits for capture to finish. Verify a recovered clip from the tray selects the same window once capture is idle. |
| `main-window-trim-switch-reopen-export` | Play a recording with audio, change an edge, and immediately select a screenshot. Reopen the recording and verify the saved range and clean playback state. Export the range and play it in Windows Media Player and Edge. In a disposable copy, force the trim save to fail and verify the recording stays selected with an error when requesting another item. |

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
