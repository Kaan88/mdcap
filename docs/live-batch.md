# Live batch session

Run desktop tests after the owner has freed the machine. Keep the Windows user
signed in and the desktop unlocked. Close the tray instance of mdcap and wait
for its standby and recorder children to exit. The batch refuses to start when
it finds mdcap processes. It does not stop or restart the owner's instance.

## Checklist

- [ ] Connect AC power, leave the lid open, and keep the desktop unlocked.
  Leave the audio mix quiet except for the test tones. Close or cover any
  private windows before collecting screen recordings.
- [ ] Check the interactive desktop with
  `powershell -NoProfile -File .\scripts\live-batch.ps1 -Preflight`.
  It reports the session and input desktop, display modes and HDR, GPU,
  active/default render endpoints, media tools, Rust, disk space, elevation,
  and the active power plan with AC/DC display, sleep and lid settings. It
  performs no build and changes no settings. Display/HDR reporting needs the
  logged-on desktop. A plain OpenSSH shell lives in a different session.
- [ ] Confirm `ffprobe.exe` and `ffmpeg.exe` are on PATH. WinGet Links and the
  known Shutter Encoder directories are also checked. The runner logs skips
  for tests whose required executable is missing. Optional external
  cross-checks built into a test may still fall back to its internal index.
- [ ] Check the R17 pair on the laptop. Speakers should be the console
  default, with **CABLE Input** active as the alternate. The batch resolves
  the exact endpoint name and skips the switch if the pair is unavailable.
  With no explicit pair, R17 chooses another active render endpoint.
- [ ] On the reference PC, turn HDR on for the HDR display smoke and future
  GPU-held work. Confirm 3440 × 1440 at 143 Hz before interpreting the
  native recording evidence against DESIGN. On the laptop the run is
  always labelled **other hardware**, including when its results pass.
- [ ] Leave enough free space for the release target, libraries and clips.
  The three disk-pressure cases create and detach separate 1.5 GiB VHDs
  in sequence. Run with an already elevated token to include these cases.
  A non-elevated run logs a skip. No elevation prompt is issued by the batch.
- [ ] Check that Edge and Windows Media Player are available for playback.
  WMP may require an initial setup or an installed media feature. Its
  playback appearance and sound belong in the hand-check.

Use `-DryRun` to print the plan without starting anything. Phase order follows
the table even when `-Phase` is supplied out of order. `-Skip` takes precedence.
`-Out` names a parent directory. Every actual run gets a new timestamped child.

| Stage | Estimate | Evidence |
|---|---:|---|
| release build | 12 min local cold, 5 min laptop cold | One locked workspace release build before live stages. Individual Cargo test targets may still need their release harness compiled. |
| regression | 28 min | The ordinary workspace suite runs first because it still includes native D3D11 tests. The exact ignored inventory follows `git grep -n -A4 '#\[ignore' main -- crates/` at `999b27e`, plus the HDR WGC conversion check moved out of the ordinary suite. Up to 44 exact assertions run here, and the three warm duplication tests run later in `gpu-held`. Recorder flash-and-click, R16 pause-with-playback, R16b minimize, R17 endpoint change and live controls repeat three times. Some tests also repeat takes internally. |
| r26 | 23 min | Native ten-minute recording, four crash points and recovery replay, recovered trim editor, window target, reference-PC HDR smoke, three disk-pressure cases, five-minute idle and playback. |
| gpu-held | 37 min | Reference PC only. Uncovered desktop A and B, BitBlt determinism, arm D at 2/60/600 seconds with the screen on and after display-off, AcquireOnly A and B on the same desktop, then three exact warm duplication tests. |
| r19c | 5 min | Three live controls runs, minimize/restore, four PNGs from the live layered-window painter at current DPI, and two deferred-editor scenarios. The first waits while a second display take runs and opens after that take is discarded. In the second case the newer take finishes and only its editor opens. |

### Laptop through SSH

From the reference PC, use the following after the session is authorized.
The defaults target `kaank@192.168.1.161`, with
`desktop-k1f333g\kaank` signed in to the laptop desktop.

```powershell
.\scripts\live-batch-remote.ps1 -Commit HEAD -Skip gpu-held -DryRun
.\scripts\live-batch-remote.ps1 -Commit <prepared-commit> -Skip gpu-held
```

Use a commit containing the batch scripts. The reference PC needs the default
SSH key and a known laptop host key, access to the pinned private Cargo
dependency, and `git`, `tar`, Cargo and OpenSSH client tools. The launcher
archives the chosen commit, vendors the locked dependencies under `vendor`,
writes Cargo's source replacements to the staged `.cargo/config.toml`, and
uploads a tarball. The laptop builds and tests with `--offline --locked`.
Source, target, logs and VHDs use C: under `C:\Users\kaank\mdcap-batch`.
Each deployed source has its own directory under `src`. Request records and
live evidence are under `runs`. Repeated deployments retain the remote
source and logs for inspection.

The launcher registers and runs a uniquely named one-shot task over the
admin SSH session using `/IT` and the exact interactive account. It retrieves
the evidence to the reference PC and deletes that task on completion. It
leaves other tasks and processes alone. Keep the laptop awake and unlocked
throughout. The laptop launcher opts into setting the AC display/sleep
timeouts to Never and restoring the exact prior indices. Override with
`-AllowPowerChange:$false`. The batch itself defaults to leaving power
settings alone. Lid behavior is reported and is left to the current plan.

The laptop's verified mode is 1920 × 1080 at 100 Hz without HDR. The laptop
plan takes **about 61 minutes**. R26 HDR, the real WGC HDR conversion check,
and GPU-held work run on **this PC only**. Run the separate reference-PC
invocation from its interactive desktop when authorized. Its plan takes
**about 72 minutes**, including the local cold build estimate.

```powershell
.\scripts\live-batch.ps1 -Phase r26,gpu-held -DesignHardware -AllowPowerChange
```

The GPU phase requires an enabled HDR output at origin (0, 0) at
3440 × 1440 because the measurement script uses physical coordinates for
that output. Leave the desktop still and keep your normal Night light and
colour-management settings for the paired BitBlt check. The phase writes
`gpu-held/held-frame-shots.csv` in the run directory and labels the rows with
the machine, case and commit. The new CSV records startup GDI timing and
settling, acquisition mode, memory and the D timing and display-off flags.
The file in `docs` remains the previous baseline.

If the SSH connection drops, the task continues in the interactive session.
Use `-Resume <request-id>` to resume polling and retrieve logs. The launcher
does not forcibly end a task after a polling timeout. Back at a local console,
Ctrl+C lets the batch close its child process trees and restore state.
Abnormal termination of Windows or the task host can bypass cleanup. The
original audio default IDs and power values are recorded in `preflight.json`
for recovery. After a disk cleanup failure, detach only the batch-owned
`scratch.vhd` identified in that row's DiskPart logs.

### Read the evidence

Start with `summary.md` and use `summary.csv` to filter by machine, phase,
stage and status. Each attempted row links to commands, stdout/stderr, any
exception and evidence files. A nonzero run status means at least one
failure, including a build, phase or restoration error. A skip states the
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
- On the DESIGN reference resolution and refresh, a drop or WGC coalesce
  is reported against the zero-drop budget. Recorder process CPU is an
  upper bound on non-encoder CPU. At or above 5% of one core, the row requests
  separate encoder attribution. The stage also requests review when fixture
  or recorded frame rate has not sustained the reference workload. Other
  machines report measured values without applying the reference
  3440 × 1440 / 143 Hz budgets.
- Crash rows kill after acknowledged video flushes 1, 2 and 8, and after
  a sealed pause. The startup recovery command runs twice in each isolated
  library, verifying the acknowledged prefix, a single Finished row and
  an idempotent replay. The trim editor smoke checks the loaded clip title
  and clean close by window message.
- The VHD cases independently cross the 1 GiB automatic-stop threshold,
  constrain scratch to force fragmented publication, and seek a real
  disk-full write error after a durable pause boundary. Logs differentiate
  auto-stop, publish, write failure and recovery. HDR smoke checks the
  v1 SDR/BT.709 recording from an actual HDR output.
- Five-minute idle evidence contains resident/standby CPU, private bytes,
  working set and Windows raw thread context-switch deltas as a wakeup
  proxy. A zero-CPU sample covers half the ten-minute DESIGN target.
  Thread churn may leave wakeup counts incomplete. Allocation ownership
  for GPU devices, window bitmaps and fonts needs separate inspection.
- ffprobe checks that the kept clip decodes. Edge uses its own profile and
  reports a positive video clock in its app-window title. Legacy Windows
  Media Player is launched via command line and remains a hand-check.
- A/B and AcquireOnly report used, startup copy, fresh and copy-mismatch
  counts. BitBlt compares the RGB bytes of each per-output capture with its
  crop from a virtual-desktop capture. If successive per-output captures
  disagree, the changed pair needs review. Arm D verifies that the marker
  acknowledged each change and fails any shot that still used a startup copy.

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
  and R25 export. Check WMP picture and sound and review the Edge output as
  needed.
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
