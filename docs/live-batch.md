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
- [ ] For M3 application sound, use an audible hardware Console endpoint and
  FFmpeg. `audio::live_m3_application_loopback_isolation_sync_and_exit` runs
  three times in regression. It verifies that the system mix contains the
  selected descendant's 250 Hz tone and the unrelated 1,000 Hz interferer in
  the same click-relative interval examined in the saved track. It checks at
  least 35 dB of rejection and R15's ±20 ms post-resume A/V limit. The selected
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
| regression | 32 min | The ordinary workspace suite runs first because it still includes native D3D11 tests. The exact ignored inventory follows `git grep -n -A4 '#\[ignore' main -- crates/` at `999b27e`, plus the HDR WGC conversion check moved out of the ordinary suite. Up to 48 exact assertions run here, and the three warm duplication tests run later in `gpu-held`. Recorder flash-and-click, R16 pause-with-playback, R16b minimize, R17 endpoint change, M3 application loopback and live controls repeat three times. The codec rows (`live_codec_*`) come from `scripts/live-batch-tests.csv`. Some tests also repeat takes internally. |
| r26 | 32 min | Native ten-minute recording, four crash points and recovery replay, recovered trim editor, window target, reference-PC HDR smoke, start-gate refusal and three mid-take disk-pressure cases, ten-minute idle and full media verification. |
| r26 / long-take | Optional, 30 min plus publish and decode | Thirty-minute display take with private-byte and handle-count trends. |
| gpu-held | 37 min | Reference PC only. Uncovered desktop A and B, BitBlt determinism, arm D at 2/60/600 seconds with the screen on and after display-off, AcquireOnly A and B on the same desktop, then three exact warm duplication tests. |
| r19c | 5 min | Three live controls runs, minimize/restore, four PNGs from the live layered-window painter at current DPI, and two deferred-editor scenarios. The first waits while a second display take runs and opens after that take is discarded. In the second case the newer take finishes and only its editor opens. |

### Codec recording rows

| Exact test | Hardware | Evidence |
|---|---|---|
| `audio::live_codec_av1` | AV1 hardware MFT | Finished MP4, then a 60-second take killed during recording. |
| `audio::live_codec_hevc` | HEVC hardware MFT | Finished MP4, then a 60-second take killed during recording. |
| `audio::live_codec_h264` | H.264 hardware MFT | Finished MP4, then a 60-second take killed during recording. |
| `audio::live_codec_hdr10` | Reference desktop with HDR on and HEVC Main10 and 10-bit AV1 MFTs | FFprobe checks both codecs for 10-bit PQ/BT.2020. The MP4 is checked for `colr`, `mdcv` and `clli`. |

The three SDR rows require FFmpeg, FFprobe, and one active render endpoint. They assert the
requested codec, decode through the last whole fragment before recovery, and compare the
recovered end with the killed prefix. They use R15's compositor-stamped flash and
render-clock click, with a 20 ms tolerance. A codec fallback fails that codec's evidence row.

Both HDR-scoped assertions are selected individually in R26. Without `-DesignHardware`,
R26 records a skip for each before checking tools or audio endpoints. Select the codec rows
from the regression phase alone for a focused run.

```powershell
.\scripts\live-batch.ps1 -Phase regression -Only '*audio-live_codec_*' -DryRun
.\scripts\live-batch.ps1 -Phase regression -Only '*live_codec_hdr10*' -DesignHardware -DryRun
.\scripts\live-batch.ps1 -Phase r26 -Only '*hdr*','*a_real_wgc_display_frame_converts*' -DryRun
```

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
