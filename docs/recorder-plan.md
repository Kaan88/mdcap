# Recorder plan, first version

Current recorder: hardware H.264, AV1 and HEVC over WGC for displays, regions and windows. Display and region takes can keep HDR in 10-bit AV1 or HEVC. Whole-system and application sound, crash recovery, and codec-preserving MP4 trim export use the shared recording timeline. See [the codec and HDR implementation](#av1-hevc-and-hdr10-recording).

Done: step 0 (measurements; S6 report: WGC provisional for display/region, firm for windows), step 1 (state machine `mdcap-model/recording.rs`, protocol `mdcap-proto/recording.rs`), step 3a (muxer `mdcap-mux`: pause/checkpoint contract in its NOTES.md, `sink::FragmentFile`, scan, progressive rewrite, keyframe cut).

R5 result (7 December 2026, branch worktree-agent-a111710856d9b3150): GO on all three gate items with a standalone exe on the reference desktop. No yellow border on screen or in frames (borderless request answered Allowed; 0 yellow edge pixels against 9,967 in the control; one machine, possible earlier grant). Pointer on: 144 of 1,600 pixels around the hotspot differ from the fill, off: 0. A `WDA_EXCLUDEFROMCAPTURE` window: 0 pixels in region and display frames, the control window present. R5b is not needed. Evidence is in `crates/mdcap-media/NOTES.md`.

Risk tag: **S** = clear, Sonnet builder. **O** = tricky logic, Opus builder. Hours are builder estimates (target 1 h). Every step ends with `cargo test` for its crates plus the named check. Fixtures and fakes stand in for what does not exist yet. `Cargo.lock` is regenerated at merge time, not by parallel builders.

New crates: `mdcap-media` (Windows video edge), `mdcap-audio` (WASAPI, AAC; Windows), `mdcap-dsp` (pure: resampler, clock fit).

Streaming rule for the whole plan: no step may use `Rewrite::assemble` or `scan(&[u8])` on a real clip. Finish, recovery, the index reader and export read and write by ranges in bounded chunks (64-bit offsets throughout).

## Slim first version

The first version shipped H.264. The recorder now also supports AV1 and HEVC. MP4 trim export starts at a preceding key frame and ends on a decode-safe frame boundary. Middle cuts (several kept pieces, `mdcap-cuts 2`) are built, see R27. Other export formats remain deferred.

## Steps

### Library and files

| # | Goal | Touches | Deps | Test | Risk |
|---|---|---|---|---|---|
| R1 (1 h) | Start transaction: after Accept the recorder reserves its own ID, writes `meta.txt` and a typed recording marker, flushes, then appends `Created(kind=Recording)`. It does NOT create `clip.part.mp4` (`FragmentFile` creates it, R2). Arm and Cancel write nothing. New code in new modules (e.g. `recording.rs`, `recfile.rs`) to avoid conflicts with screenshot code. | `mdcap-library`, `mdcap-model/journal.rs` | none | Interrupt at each publication point, replay twice, race a screenshot against a new clip: unique IDs, one logical entry, no adoption by screenshot recovery. | O |
| R2 (1 h) | File worker: ordered queue of every `FragmentBatch` (including zero-byte and duration-edit-only batches) into `FragmentFile`, which creates the part. The queue is bounded by time and bytes and applies backpressure upstream (counted frame drops); fragments are never dropped. One flush ack per piece, durable end time in status. Free-space check before Accept and at each ack; at about 1 GB free it emits a library-local low-disk event (mapped to the R13b typed reason and acted on in R14c). | `mdcap-library` (`recfile.rs`), `mdcap-mux::sink` | R1 | Real compressed fixtures; cut the write at init, `moof`, `mdat`; every acked piece recoverable; header-only file means zero frames; fake slow and full disk shows last saved end; full queue yields counted drops, no lost fragment. | S |
| R3a (1.5 h) | Finish: stop drains, last fragment, streaming `progressive` into a sibling temp in bounded chunks, validate, atomic publish `clip.mp4`, dir sync, `Finished`. If scratch space is short, publish the fragmented file itself as `clip.mp4` by atomic rename (it still plays and still scans); never delete the part without a verified replacement. | `mdcap-library` (calls `mdcap-mux`) | R2 | Kill at final write, rename, journal append, part retirement; low-space fixture publishes the fragmented file; one discoverable capture; payload hashes equal; a large-offset (sparse or synthetic, over 4 GiB) end-to-end finish. | O |
| R3b (1.5 h) | Recovery logic (a library function, not yet wired): replay unfinished IDs with R1 lease markers, honour `Deleted` and the live-recorder lease defined in R14a, range-read scan of the part, rewrite the validated prefix by streaming, keep the part until verified, converge when run twice or concurrently. Same low-space fallback as R3a: publish the fragmented part as `clip.mp4` by atomic rename. | `mdcap-library` | R3a | Torn last fragment, missing init, header only, `Created` journaled but no part file at all (offers nothing, converges, no crash), stale temp, low-space fragmented publish, recovery itself killed and rerun, lease held by a live recorder; over 4 GiB sparse case. | O |
| R4 (1 h) | Index reader for finished progressive MP4: expand `stsc/stsz/stco/co64/stts/ctts/stss/elst` into a `Movie` from the front `moov`, range reads, bounds-check every offset. | `mdcap-mux` (`reader.rs`) | none | Rebuild the index of a freshly reopened file; compare timestamps, payload hashes, GOP boundaries; a `co64` case. | O |

| R4b (1 h) | Build a `Movie` from a fragmented `clip.mp4` (the low-space published form, or a recovered part) by streaming range-read scan, no whole-file buffer, so trim and export work on fragmented clips. R4's scope is unchanged. | `mdcap-mux` (`reader_frag.rs`) | R4 | Same file as an ordinary and as a fragmented clip give equal sample tables; torn tail ignored; 64-bit offsets. | O |

R3b publication recovery

- If `Finished` is journaled and `clip.mp4` exists, retire the marker after checking and removing any remaining part.
- If `clip.mp4` and the part both exist with no `Finished` entry, validate that the clip covers the part's samples, journal `Finished`, then delete the part. A progressive publication or a non-Windows hard-link publication can leave this state.
- If `clip.mp4` exists with no part and no `Finished` entry, validate the clip and journal `Finished` before retiring the marker. The fragmented rename can leave this state if finishing is interrupted.
- A progressive rewrite or cleanup of its source can discard a torn fragment that begins immediately after the validated prefix. Ambiguous damage keeps every source byte, either by publishing the fragmented file or by leaving the part beside an existing clip.
- When both names identify the same file, recovery skips payload comparison. Recovery compares sample payloads byte for byte before retiring a distinct part. A matching verification receipt also requires the progressive clip's sample tables and offsets to match the rewrite plan. The receipt is saved before rename and identifies both files by volume, file ID, size and modification time.
- Unfinished entries whose R1 lease marker is missing (`mdcap-library/src/unmarked.rs`). R1 writes the marker before `Created`, and every marker retirement follows a durable `Finished` or `Deleted`, so a journaled take that is neither and has no marker lost the marker from outside (an emptied `tmp`, a copy or restore without it, a volume that dropped the entry). `unmarked_recordings` lists them read-only with a diagnosis; `reconcile_unmarked_recordings` acts, and `recover_startup_recordings` runs it before the marker pass, within a quarter of the startup budget so a slow walk never starves takes that kept their marker. It walks the capture tree only when such a take exists.
  - One ordinary folder carries the id: publish a new marker naming it, written to a temp and linked without replacing, under the journal lock after rechecking that the take is still unfinished and unmarked. The marker pass then claims it, so a part, a clip, both, neither, a revoked export or a discard intent follow the rules above unchanged. Reconciliation reads, moves and deletes no media. A folder with neither a clip nor a part holding any bytes would be an empty take, which the marker pass deletes, and a copy or sync that makes folders first may not have brought the media yet: such a folder is re-marked only on a pass at least 24 hours after the first that found it so, with nothing in it changed since (the same note as below); media arriving meanwhile is recovered at once. Such a folder that holds anything besides `meta.txt` and an empty part is left alone and logged as unrecoverable, because the marker pass would journal it deleted yet keep it.
  - No folder carries the id, the walk saw every level, and none of the take's own date folders (the days within a day of its id's time, in UTC, which covers its local date) changed within 60 seconds or appeared or vanished: the first pass only notes the miss (`tmp/<id>.recording-missing`). A pass at least 24 hours later that still finds it missing, with the take's day folder unchanged since the note and since its own walk (read again under the journal lock), journals `Deleted`; a change to that day after the note starts the count again, as for a marker whose named folder is gone. Only those day folders are watched, because a take's folder lands only in its day; the root and the shared year and month folders change with every capture, so watching them would keep a library in daily use from ever converging. No bytes exist to lose. A copy or restore that has not reached the folder yet, even on FAT or exFAT where folder times do not move, has a day to finish; a folder that returns drops the note.
  - A link, placeholder or non-ordinary entry at a date level or named for the id, a name that is not Unicode, a folder below a year whose name is not a month or day, a folder beside the years named like one (`2026 (old)`) or holding a two-digit folder (a year renamed `archive`), or one that cannot be listed, a leaf that contains the id but no longer parses (`... (2)`), or a leaf whose name is not a capture folder's (`Demo take`) and whose `meta.txt` names the id or no id at all could hide the folder: leave it and report for another pass. A renamed leaf whose `meta.txt` names another capture does not. Two folders carrying the id, or a `meta.txt` naming another id or kind, are left alone and logged as unrecoverable, not shown as startup warnings: the app remembers shown warnings by marker, and these takes have none, so a warning would return at every start. A missing `meta.txt` does not block recovery.
  - A missing marker is a missing lease. R14e's singleton and pipe probes see recorders of the caller's Windows session only, so reconciliation guards on its own, before the journal lock and again under it: a folder is not re-marked while the recorder process its `meta.txt` names (`recorder_pid`, `recorder_created`) still runs, which covers a take reserved behind a minimized window or between closing the part and starting the rewrite, nor while it or any entry changed within 60 seconds (a time in the future counts as recent; NTFS may show an old time for a file written through a handle that stays open, so the handle probe, not the time, guards an open writer), or, on Windows, while another handle has any of its files open for writing (the fragment writer holds the part through pause; the finisher writes its rewrite through one handle). Such takes are deferred. When the only reason is a change within the last 60 seconds and the rest of that minute fits the pass's share of the budget with ten seconds to spare, the pass waits it out and settles again, so a take whose marker was lost while it recorded is offered when its recorder ends rather than at the next start (the app's 300-second budget gives reconciliation 75 seconds).
  - A discard intent for an unfinished take without a marker is no longer retired as an orphan when it is a full intent with file identities; it waits for the restored marker, and the replay then deletes only the identified files. Legacy or malformed intents are retired as before, and the take is recovered; an intent that cannot be read for another reason (a sharing violation) is kept and retried.
  - Convergence: every decision is rechecked under the journal lock, marker publication fails when any marker exists, and a re-marked or tombstoned take is no longer unmarked. Interruption at each step, reruns and four concurrent passes racing recovery are tested.
  - Not covered: a `Finished` take whose marker vanished before its part was removed keeps the leftover part; that is cleanup, not recovery.
  - Status: built on `claude/unmarked-recording-recovery`; the library tests, including the Windows writer probe, pass on Linux and in the Windows CI job. Left for a desktop: kill a real recording, delete `tmp\<id>.recording`, wait over a minute, start the tray, and see the take offered or recovered (hosted runners cannot record).
- Empty takes and unfinished entries whose named directory is gone receive `Deleted`. If that tombstone is already present and the directory is gone, recovery retires the marker quietly. Recording discard and retries for deleted takes with files still present belong to R14c and R14e.
- Parts with missing init or damage before the first playable fragment stay on disk and are reported to the caller. Give R14e's worker a generous deadline for scanning and verification. Recovery reserves time for the journal and fragmented rename if a rewrite would use up the budget.
- Before recovering or offering recording media, replay `tmp/<id>.recording-discard` intents.
  The library cleanup calls `resume_recording_discard`, which claims the matching recording
  lease and completes `Deleted` and the owned-file cleanup. The recording lister and media
  claim both skip a pending intent. A `Deleted` recording must never be republished,
  including when it has a surviving part or finished clip.

### Protocol additions

| # | Goal | Touches | Deps | Test | Risk |
|---|---|---|---|---|---|
| R13b (1 h) | Worker-requested transitions with typed reasons in the model and protocol: disk low (finish normally, notice), target closed (stop, keep prefix), target minimized (auto-pause). `Options::default` codec H.264. `InvalidOptions` rejection of what v1 does not support: AV1/HEVC, keep_hdr, `Sound::Application`, constant_frame_rate. Sound level in `Status`. | `mdcap-model`, `mdcap-proto` (`recording.rs`) | step 1 | Table tests for each reason and rejected option; round-trip lines; existing standby v1 tests unchanged. | O |
| R13 (1 h) | Pure pacing and checkpoint logic: default VFR, 30/60/120/display ceiling by rational deadlines, checkpoint keys at about 250 ms, 500 ms, then each second, maintenance frame on a static screen, drop-oldest, per-cause counters, last-flush age. | `mdcap-model` (`pacing.rs`) | none | Replay 59.94 / 119.991 / 143.975 Hz, bursts, held screen, stalls: timestamps within one 90 kHz tick, no catch-up burst, bounded queues. | O |

### Video pipeline (Windows media edge)

| # | Goal | Touches | Deps | Test | Risk |
|---|---|---|---|---|---|
| R5 (1.5 h) | Go/no-go gate for WGC display and region on the real desktop. Scaffold `mdcap-media` with all module files pre-declared (`source`, `window`, `convert`, `encoder`) so R6/R7/R8 only fill them. Capture source behind a small trait so a duplication backend can slot in. D3D11 device, WGC display and cropped region (physical crop, negative origins, odd sizes padded), raw QPC converted once. Reuse `shot/live.rs` / `mdcap-capture/live.rs` borderless request flow and pin `GraphicsCapture.dll`. A standalone exe (no package) must show: no yellow border on screen or in frames; pointer on and off visible in decoded pixels; a `WDA_EXCLUDEFROMCAPTURE` test window absent from frames. | `mdcap-media` | none | Run the standalone exe on the desktop; decode the clip and inspect all three checks; numbered-motion corner IDs for the crop. Result recorded in the plan; failure triggers R5b. | O |
| R5b (1.5 h, conditional) | Duplication backend for display and region, only if R5's gate fails; if so it precedes R7, R14b and R26 (they build on the chosen source). Same trait, FP16 on HDR, pointer drawn once, QPC from `LastPresentTime`. | `mdcap-media` | R5 (gate failed) | Same three checks plus the S6 numbered-motion comparison. | O |
| R6 (1 h) | WGC window item: HWND/PID check, follow moves and cover, resize fitted into a fixed coded canvas, events for minimized and closed (consumed by R14d). | `mdcap-media` (`window.rs`) | R5 | Move, cover, resize, minimize, close a test window; edges and aspect correct; no foreground change. | O |
| R7 (1 h) | GPU conversion: BGRA to BT.709 limited NV12; FP16 scRGB to SDR (per-display SDR white, hue-preserving) to NV12. Port from the S6 probe. | `mdcap-media` (`convert.rs`) | R5 | Known SDR card at two white levels against a CPU reference; decoded grey and saturated patches within bounds; SDR UI not washed out. | S |
| R8 (1.5 h) | H.264 hardware MFT on the capture adapter: High profile, level from macroblock rate (6.0 at 3440x1440x143), low latency, quality 70 / 32 Mbit/s start values, credit queue, forced key on request, SPS/PPS and DTS/PTS out. Port from S4. A missing encoder is a visible error. | `mdcap-media` (`encoder.rs`) | R5 | 720p60 synthetic NV12: decode finished and killed clips; counts and timestamps match; forced keys land on the requested picture; rejection fixture shows the error. | O |

### Sound (system mix only)

| # | Goal | Touches | Deps | Test | Risk |
|---|---|---|---|---|---|
| R9 (1 h) | `mdcap-audio`: default-render loopback, event driven, mix to stereo float, packet ring, level meter, device-frame counting. Off creates no client. | `mdcap-audio` | none | Replay zero-position and silence-flag packets; tone captured; Off opens no loopback. | S |
| R10 (1 h) | Streaming polyphase windowed-sinc resampler (64 taps, 1024 phases, ratio ramp). | `mdcap-dsp` | none | Arbitrary packet splits at 44.1/48/96 kHz equal an offline reference; DC gain, stopband, impulse delay. | S |
| R11 (1 h) | Clock fit and rate controller: intercept from first packets, 20 s rolling fit, slew-limited ratio, reset on discontinuity. The fit excludes paused wall time (segments restart at resume). | `mdcap-dsp` | R10 | S5 traces; +-200 ppm for 10 min each polarity; +-96-frame steps; at most 12 frames phase error after 60 s; no limit cycle; a pause gap is not fitted. | O |
| R12 (1 h) | AAC-LC MFT wrapper, 48 kHz stereo: absolute sample counter, raw access units plus AudioSpecificConfig, one drain at stop, measured priming. Block-aligned stop-feeding API: stop PCM at the end of a whole 1,024-sample block and report that block end. | `mdcap-audio` | R9 | Encode a click track and decode with FFmpeg; impulse delay measured; drain once; block end reported exactly. | S |

### Recorder process

R14d uses R6's BGRA8 window source and fixes the visible size at WGC session setup. It centers the full window image, scales it down only when needed, and fills the remaining area with black. The coded size rounds up to even, with edge padding outside the visible area. The capture pool starts with room for the initial monitor and grows as needed. The GPU scaler is sized to window content and rebuilt on growth. Bar edges align to the chroma grid. If the scaler refuses a size, the recorder holds the last good picture and retries at intervals that grow from 250 ms to 4 seconds. Window Display mode negotiates one more frame per second than the integer Windows mode reports to admit fractional cadences such as 143.975 and 59.94 Hz. Measure HDR test cards and mixed-display movement before changing BGRA8 window capture (13.9).

| # | Goal | Touches | Deps | Test | Risk |
|---|---|---|---|---|---|
| R14a (1 h) | Process shell for `mdcap-app record`: creates and defines the live-recorder lease (named per-user object plus process identity; R3b and R14e honour it), singleton, control pipe on `mdcap-proto/recording.rs`, state machine driving fake workers, Arm/Accept (R1 ack)/Cancel/Stop/reconnect snapshot, role dispatch in `mdcap`. | `mdcap-app`, `mdcap` (dispatch) | R1, R13b | Fake picker: Cancel leaves no artifact; Accept creates one ID; duplicate Start/Stop; kill client, reattach; late Cancel cannot erase an accepted take. | O |
| R14b (1.5 h) | Real video pipeline: capture, convert, encode, mux, file worker with R13 pacing; start gate; Stop goes to R3a finish. | `mdcap-app` (record) | R14a, R2, R3a, R5, R7, R8, R13 | Accept then Stop gives a playable `clip.mp4`; kill mid-run leaves a prefix; checkpoint keys visible in the file. | O |
| R14c (1 h) | Failure and discard paths: auto-stop at about 1 GB free with notice (Finished, kept), encoder fault keeps the flushed prefix, write error after a good check, durable Discard and DiscardEmpty (intent, `Deleted`, remove only recorder-owned files; a broken pipe never implies discard). | `mdcap-app` (`record/fail.rs`), `mdcap-library` | R14b, R13b | Injected low disk, encoder fault, ENOSPC: prefix kept, notice raised; discard survives a crash between intent and delete. | O |
| R14d (1 h) | Window target wiring: R6 source into the recorder; closed means stop and keep prefix; resize fitted into a fixed canvas. (Minimize is R16b.) | `mdcap-app` (`record/window.rs`) | R14c, R6, R13b | Close and resize a recorded window mid-record; clip valid. | O |
| R14e (1 h) | Startup recovery wiring: after hotkeys register and standby is ready, an on-demand worker runs R3b, the resident offers an unfinished recording, guarded by R14a's live-recorder lease and pipe so a running take is never "recovered". | `mdcap` (resident), `mdcap-app` | R3b, R14a | Kill recorder, restart tray: offered once; with a live recorder: not offered; recovery twice converges. | O |
| R15 (1.5 h) | Sound in the recorder: loopback to resampler and clock to AAC to mux, one common QPC start gate, early-audio staging, bounded reorder, both tracks reconciled at stop. Require at least 200 ms without loopback packets before filling live idle silence and keep the fill target at least the delivery latency behind now. Drain captured packets before filling the tail at stop. Feed silence in chunks of at most 100 ms, draining output between chunks. | `mdcap-app` (`record/audio.rs`) | R14d, R11, R12 | Flash and click clip, display target and a region target: at most 20 ms error live, finished and recovered; sound before or after the first frame; video never blocks on audio. | O |
| R16 (1.5 h) | Pause and resume, full NOTES contract: pause at the end `B` of a whole 1,024-sample block; that block end is the video checkpoint AND the first resumed key's timestamp; resume both clocks at `max(now, due_qpc(B))` and stamp PCM continuously from the block end; late pre-pause AAC packets are still submitted; AAC encoder left running; drain only at stop (also stop while paused) with drained packets submitted before `finish`; no wall time in either clock. | `mdcap-app` (record) | R15 | Pause mid-GOP and mid-AAC unit, 10 s pause, static screen, silent; decoded end equals active duration; `late_resumes()==0` and `dropped_audio()==0`; kill while paused recovers the prefix. | O |
| R16b (1 h) | Minimize auto-pause: a minimized window target auto-pauses and waits for explicit resume (R13b event), through R16's pause path. Hidden or cloaked windows count as minimized, including when apps such as Teams, Slack, Discord or Steam hide to the tray on close. | `mdcap-app` (`record/window.rs`) | R16, R14d | Minimize and restore a recorded window: gapless pause, resume on user action, clip valid. | O |
| R17 (1 h) | Audio device change: invalidation or default render change for the Console role reopens on the WASAPI thread. Start a fresh clock fit, cover the QPC gap with silence and warn once per take. Video and the 48 kHz stereo AAC track continue through outages. | `mdcap-audio`, `mdcap-app` | R15, R16 | Inject invalidation, default changes and an unavailable endpoint followed by 44.1 kHz mono. Check the active QPC gap, AAC continuity and pause boundary. | O |

R14e starts the `recover-recordings` child at below-normal priority inside the resident's kill-on-close job when standby first reports ready. The child probes the recorder singleton and control pipe, then uses the marker lease for each take. The ordinary pass has a five-minute deadline. Comparing payloads against an existing published clip can run past the deadline in the child while it holds no journal lock. The final journal transaction has a bounded lock wait. Scanning and rewriting use background I/O priority. Journal-locked work uses ordinary I/O priority. A live recorder can defer the pass until the next resident startup. Named resident test instances can pass `--instance` and `--library` together to use their own namespace and temporary library.

The shared MSVC executable delay-loads `mfplat.dll`. The recorder probes System32 before
reserving a take. Editor workers probe before their first Media Foundation call. Each reports
**Media Feature Pack required** if the platform is unavailable (6.13).

Disk admission refusal counts a drop and postpones the checkpoint request. The key deadline
begins on encoder acceptance. A forced key gets up to 50 ms for preceding output. An encoder
that still holds a picture can receive an unforced input to continue draining. After two
consecutive fallbacks, scheduled key attempts use no wait and regular IDRs can cut the pending
checkpoint. A successful forced submission restores the wait. The v1 disk
watchdog observes durable batch completions and allows 20 seconds without one (11.5).
The crash scanner keeps structurally complete surviving fragments, including bytes beyond the
last live ack (11.3). Live finish enforces the acknowledged cutoff. Persisting the acknowledged
byte count in the marker on a write failure remains a follow-up. Live finish gives progressive
rewrite and verification a 15-second cooperative budget and can publish the fragmented part
if the rewrite cannot fit. Native I/O already in progress can exceed that budget. Recorder
exit waits up to 250 ms for the session thread's final cleanup. If the clip is durable and the
journal lock times out, recovery completes the library entry.

Clicking the active recovery notice opens its most recent recovered clip. The tray menu lists up to ten clips from the pass, newest first, using the journaled capture time in local time. If the notice has timed out or been dismissed, use the tray menu to open a clip from an old Action Center notification. A resident that supports offer acknowledgement passes `--ack-offer`. Its child waits for acknowledgement for up to 30 seconds. Unacknowledged offers stay pending for a compatible resident. The library remembers acknowledged warnings for unrecoverable takes until their markers are removed. Unrecoverable takes, retryable errors, and deferred passes are logged in `%LOCALAPPDATA%\mdcap\log\resident.log` by default, or at the path supplied with `--log`.

R15 starts sound at Accept so playback before the gate is staged in the ring. The common QPC gate trims it. Audio setup gets up to one additional second once video is ready. The media worker takes AAC packets without blocking and holds encoded pictures in a reorder queue until sound reaches their time, at most 400 ms or 32 MB. At stop the video end is rounded up to a whole AAC block, the worker drains late packets for the endpoint delivery window, pads the tail with silence and drains the encoder. Both tracks end at the same instant. AAC encoder setup failure records video only. An unavailable endpoint preserves the AAC track with silence and background recovery. The capture-excluded bar shows sound warnings during the take and the tray reports them after admission closes.

The owner accepted the current AAC priming behavior (18.5) based on R15's measurements.
The recorder drops the negative-start priming packet and leaves the first AAC block
(1,024 samples, about 21 ms) silent.

R16 stop alignment also applies to uninterrupted takes. The end is rounded up to a whole AAC block at or after both the requested video end and the samples already fed. The last picture holds to that shared endpoint.

R16b installs out-of-context WinEvent hooks at Accept and filters events to the selected HWND and
its window object. Minimize and cloak hooks listen across processes so shell actions can reach
the recorder. Hide and destroy are process-filtered. The running WGC source can also request the
R16 pause when capture observes unavailability. Restore, show and uncloak leave the take paused,
including after brief hide/re-show transitions. An explicit Resume supersedes older pause edges.
The tray raises one notice per take. The tooltip and visible bar show the reason on later
auto-pauses. Diagnostic warnings that arrive during an auto-pause are logged.
The worker checks
`IsIconic`, `IsWindowVisible` and `DWMWA_CLOAKED` at Accept and before starting or resuming media.
An unavailable window at Accept reserves the selected canvas and defers media setup until an explicit
Resume after restore. A Resume while unavailable sends a new Paused status with `TargetMinimized`
before media admission opens. WinEvent destruction, WGC item closure and a signaled target-process
handle use R14d's Stop path. The worker verifies the creation time on that same handle before
using it. The process wait also covers target exits when WGC does not emit
Closed, including deferred takes. A sealed window pause waits for window, file, sound-loss and control
events, with a one-shot stall deadline while disk writes are outstanding. Pause checkpoint work
still uses bounded timed waits, and display/region pauses retain the 200 ms worker cadence. The
monitor is signaled separately from its message queue and releases its hooks on exit.

R17 keeps the MMDevice subscription across reopens and registers a session disconnect callback
for each stream. The callbacks signal events and the MTA thread performs the COM work. When
invalidation and a default change arrive together, the selected endpoint ID filters a delayed
notification for the endpoint already opened. During an outage the PCM worker wakes on QPC
delivery deadlines to feed silence. Endpoint retries wake on device notifications. A QPC stamp
on the replacement's first usable packet positions it on the same active sample timeline and
closes the measured gap once. Already emitted idle PCM and the last packet end set the opening
sample of that gap. Paused wall time is excluded by the R16 timeline. Pause, resume and stop
can complete while a device COM call is pending.

R17 waits up to 500 ms for the first open before releasing audio setup. The remaining take
can use silence if the endpoint is unavailable or still opening. A failed open retries after
250 ms, doubling to 5 s, while the system still offers a default or the default lookup itself
fails transiently. A successful open or a definitive absence disarms the timer. A replacement
uses the first valid stamp exactly, including gaps and overlaps inside the normal R11 deadband.
The bar keeps the warning history while the meter follows current availability.

On Stop, the PCM worker gives the supervisor 20 ms for its final packet drain and native Stop
after the delivery window. A timeout uses the packets already in the ring and reports the
fallback. Native calls run on the supervisor, which releases its resources when any pending
call returns. If capture ends terminally during pause, the existing AAC encoder drains at the
sealed cut. R16b's `set_paused_waker` registers `Audio::wake_on_capture_event` to receive the
first warning and a terminal close.

R17 live check on the reference desktop. Three takes switched between two 48 kHz stereo
Console endpoints with `IPolicyConfig` while both played, and restored the original after
each take. With mandatory FFmpeg decoding, the A/V errors against the WGC and render-clock
reference were +1.308, +1.285 and +1.287 ms. Each clip had one continuous 48 kHz stereo
track, two clock segments, zero late resumes and zero dropped AAC packets. Injected tests
cover invalidation, the period with no endpoint, a 44.1 kHz mono replacement, and endpoint
loss while paused.

R17 laptop rerun (10 December 2026, Windows 11). Switching from Realtek Speakers to a
VB-Audio CABLE endpoint put the independent loopback click 83.1 to 97.3 ms after the render
clock in nine takes. The recorded clip matched the independent loopback reference within
0.57 ms. The test checks the 20 ms placement limit against loopback on every endpoint. It
also limits both render-to-loopback disagreement and clip error against the render reference
to 20 ms on hardware endpoints. For a verified virtual endpoint, set
`MDCAP_R17_RENDER_ID` to its Windows render endpoint ID without the trailing NUL. R17 logs
the selected ID and flags render timing for review only when the ID matches that setting,
ignoring ASCII case. Set this variable only for verified virtual endpoints.

R15 sync measurement (10 December 2026, reference desktop, 143.975 Hz, Sound BlasterX G6). An earlier test measured the clip's click minus flash and saw the sound 20 to 110 ms early. Traces of both tracks against absolute QPC showed the recorder placed every AAC sample within 1 ms of its loopback stamp and every picture at its WGC `SystemRelativeTime`. The test's reference was wrong: it took the paint call as the flash time, but the compositor shows a GDI paint 10 to 35 ms later. The trace also found a recorder fault: WGC without `MinUpdateInterval` delivers at most about 60 pictures a second, every third composition at 144 Hz. Each session has its own phase, so a change could be stamped up to two refreshes late, and the 120 fps and display-rate options could not be reached. The sources now ask for every composition, as the S4 and S6 spikes did; the pacer applies the ceiling. The live test now takes the flash time from its own WGC session and the click time from a line fitted to the render clock's position reports. Its error is the clip's offset minus that reference offset. Across twelve display and region takes the error was +9.4 to +9.9 ms when the click stream was already playing at the gate. It was -0.5 to +1.0 ms (once -5.9 ms) when the stream started after the gate. Each take was checked live and again finished or recovered, with the same result. One earlier run with a single render-clock reading as the reference gave +17.1 ms. The +9 ms is the loopback stamps' offset from the render clock (S5: 5 to 13 ms). A new render stream's first two or three loopback packets carry stamps about 8 ms earlier than the steady ones. That step is under the ring's one-second threshold, so R11 slews it out at 500 ppm or less over about 20 s instead of splicing.

R15 review follow-ups (10 December 2026, debug build, same desktop). Conversion cost with every composition: a 30 fps display take over a window repainting every 2 ms, eight seconds each. The recorder process's GPU 3D engine averaged 0.32 to 0.44 % while converting every newer picture (142 a second, 1,139 of 1,442). It was 1.51 to 1.57 % when only encoded pictures were converted (30 a second) and skipped ones were kept as a raw FP16 copy for a later tick. The FP16 copy writes the whole 40 MB picture, while the NV12 conversion writes 7.4 MB, so converting is the cheaper way to keep the newest picture, and the recorder still converts every newer one. With WGC's default cap (48 pictures a second here) the 3D engine was 0.54 to 0.61 % and CPU 21 to 29 ms a second. With every composition CPU was 55 to 65 ms a second (debug build), spent on WGC frame handling rather than conversion. Video encode was about 11 % in every case. The measured sound delivery allowance is the longest delay from a packet's stamped end to its processing, at least one device period, plus 20 ms, capped at the endpoint buffer (210 ms). Idle fill and stop drain reserve at least the endpoint buffer for a newly delayed onset. Measured delays were -39 to +69 ms, an allowance of 84 to 89 ms, and 30 ms on a silent system. The reorder queue is bounded by 400 ms and 32 MB only, so a high refresh rate does not release pictures ahead of their sound. The AAC priming packet is still dropped: keeping it needs an edit list with a media time, which the reader rejects ("an edit list other than a start delay") and which the cut, rewrite, recovery and editor decode paths do not handle. When sound is already playing at the gate, FFmpeg decodes the first 1,024 samples (21 ms) as silence (RMS 0.0 against 92 to 133 in the next block); the rest is unshifted. With the test's 60 fps ceiling a flash picture that arrives before the next slot is encoded at the next picture's time, up to 16.7 ms later; the live errors after these changes (-6.2 to +9.0 ms) include that.

R15 follow-up at Display rate on the reference desktop. Each row includes ten
takes before and ten after integrating main at `0e3b6bc`. Each take produced the
same error live and after finish or recovery. Error is clip click-minus-flash
offset less the render-clock and WGC reference offset.

| Target | Sound onset | Saved form | Error range (ms) | Spread (ms) |
|---|---|---|---:|---:|
| Display | Before gate | Finished | +8.915 to +17.636 | 8.721 |
| Display | After gate | Recovered | −0.250 to +1.348 | 1.598 |
| Region | Before gate | Recovered | +8.992 to +9.814 | 0.822 |
| Region | After gate | Finished | −1.584 to +1.375 | 2.959 |

The +17.636 ms take logged one coalesced capture. Native AAC and loopback setup
took 14 to 35 ms across the two batches on this endpoint.

### Application sound (M3)

Process loopback requests the selected process tree with event-driven WASAPI.
The virtual endpoint uses stereo 48 kHz PCM and can return zero device positions.
The recording uses the same gate, AAC encoder, pause cut and active timeline as
system loopback, but its own worker and placement. It never broadens capture to
the system mix. See the [Microsoft process loopback sample](https://learn.microsoft.com/en-us/samples/microsoft/windows-classic-samples/applicationloopbackaudio-sample/).

Three parts, each with one job:

- `mdcap_dsp::SampleTimeline` places packets (rules in DESIGN.md, "Placing
  application sound"): contiguous by frame count, a shift only after three
  stamped packets agree, drift slewed, and a floor of silence driven by the
  clock alone. Stale stamps inside running sound take the same three-packet vote;
  an overlap is trimmed from its first stamped packet. A stampless packet follows
  running sound; with no running sound it is dropped. The recorder's track tallies
  placed against dropped frames each second (stale, overlapping, stampless, or
  stamped before the gate long after it) and raises the "no usable timestamps"
  reason when dropped frames dominate. A boundary waits `max(window, 200 ms)`,
  the same lag idle silence keeps.
- `mdcap_audio::ApplicationLoopback` owns the native capture. Its state is
  `Opening`, `Capturing`, `Interrupted(reason)` or `Silent(reason)`; `Silent` is
  terminal and is reached by the target's exit, a process that is not the
  selected one, or no application for a region. While the target runs, an
  activation error or timeout, a failed `Initialize` or `Start` and an error on
  the running stream are retried after 250 ms, doubling to 5 s and starting over
  only once a stream has run for a second and longer than the current pause; the state is `Interrupted` meanwhile and the status
  counts the interruptions. Starting
  cannot fail: if the event or thread cannot be created the capture is a silent
  source with the reason. The ring stays open until Stop. Every packet passes
  the exit gate before it is published: sound stamped before the root process's
  exit time is kept, a packet that straddles it is clipped, and nothing after
  it is published, so a child that survives the root is not recorded. The exit
  time is `GetProcessTimes` mapped to QPC, at most 250 ms before the observation
  and never before the last QPC reading at which the process was seen running,
  so a system clock step cannot cut recorded sound. Region choices run on one
  lookup thread for the process: a hung lookup holds that thread only, and
  choices queued behind it time out and are skipped.
- The recorder's application worker (`record/audio/application.rs`) fails only
  with the AAC encoder. A ring that closes before Stop (the supervisor ended) is
  reported as unavailable and the worker keeps writing silence by its own clock
  through pause, resume and stop.

The warning on the bar and in the tray is a function of that state, read at any
time: a terminal reason always wins and is reported before the gate too;
`Opening` at the gate is "still opening"; `Interrupted` shows its retry reason;
`Capturing` after an interruption is "was interrupted"; `Capturing` that was not
ready at the gate is "started late"; `Opening` at Stop is "unavailable". A final
drain that times out in either the worker or the supervisor is reported.

Process identity: a PID read from a window or an audio session is bound with
`mdcap_audio::bind_application`. It opens the process first, holds the handle
while the owner is asked again, and refuses a process created after the lookup
began (`mdcap_audio::system_time` read before it). Capture verifies creation
time and executable on a handle it keeps until the end.

Picker integration:

- Call `mdcap_audio::application_sound_candidates()` off the UI thread for a
  snapshot of identifiable processes with non-expired sessions on active render
  endpoints. A quiet application may still have a session. The snapshot
  deduplicates PIDs across endpoints.
- For a window's owner, call `mdcap_audio::application_identity(pid)` and check
  that the returned PID and creation time still match the window selection.
  A window owner can have no session of its own and still render through a child.
- When an explicit selection is available at Arm, send
  `Command::ArmApplication { attempt, monitor, application }`, then
  `Command::Accept` with `Options.sound = Sound::Application(application.process)`.
  If the choice is made or changed after Arm, send `Command::AcceptApplication`
  with the current selection, the same sound option and the executable path from
  the hook. These are v1 wire commands `arm-application` and `accept-application`.
  The ordinary Accept form can also follow the selected window's exact process
  identity, in which case the recorder queries its executable from the process handle.
  Process choices are scoped to a take.
- For automatic region sound, send `Sound::RegionApplication` with ordinary `Accept`.
  The capture chooses the owner of the window under the region's centre
  (`mdcap_capture::recording_region_owner`, rule in DESIGN.md) on the lookup
  thread within 500 ms. The shell's windows and windows that cannot be decided
  give a reason instead of an owner. Media start and worker commands do not wait for it. The
  executable's name arrives in `Status.sound_application` for the recording bar,
  for explicit and window selections too. A picker bar can override automatic
  selection before Accept with `application_sound_candidates()` and
  `AcceptApplication`. No owner, or no answer in time, is a silent AAC track with
  the unavailable reason.
- `Status.sound_warning` carries the opening, late start, unavailable (also
  while retrying), interrupted, exited and no-usable-timestamps reasons. The recorder keeps AAC on the video timeline
  throughout.
- Tray hook (not wired on this branch: `crates/mdcap/src/recording.rs` is being
  restructured on `product-route`). Replace the body of that file's
  `sound_notice(detail)` with `mdcap_proto::recording::sound_notice(detail)`: its
  `text` is the headline and `detail` the log text. It returns the application
  wording for application reasons ("The selected application exited. Its audio is
  silent.", "Application audio is unavailable. Its track is silent.", and the
  opening, late and incomplete lines) and the existing system wording otherwise,
  so the tray stops saying "System sound is missing" for an application take.
  Tests for every reason are in `mdcap-proto/src/recording_tests.rs`; add a
  `RecordingView` test with a finalizing application status when wiring it.

### Aiming and live controls

| # | Goal | Touches | Deps | Test | Risk |
|---|---|---|---|---|---|
| R18a (1.5 h) | Picker UI and keys: `Win+Shift+R` and menu enabled, frozen GDI-first overlay in recording colours, region drag, window click, `F` display, repeat region, `P` pointer, sound on/off, frame-rate choice 30/60/120/display (per DESIGN), Enter, optional 3-2-1 countdown. Produces a decision struct only. Touches `keytable.rs` and `overlay.rs` (shared with screenshots: keep diffs small). | `mdcap-app/shot`, `mdcap` (resident, menu), `mdcap-model` (`keytable.rs`, `overlay.rs`) | step 1, R13b | Scripted negative-origin and odd selections, double Enter, Esc, vanished HWND; keys released; foreground unchanged; the decision rejects v1-unsupported options. | S |
| R18b (1 h) | Protocol client: picker sends Arm (on overlay visible), retarget, Accept or Cancel to the recorder; tested against a fake recorder, real one in R14a. | `mdcap-app/shot` | R18a, R14a | Order copy, show, arm, accept; cancel before accept leaves nothing; recorder death before Accept returns to idle. | S |
| R19a (1 h) | Tray: red icon with elapsed time (at most 1 update/s), status from the recorder, second `Win+Shift+R` stops, notices (auto-stop, errors). | `mdcap` (tray, resident) | R14a, R13b | Tray killed and restarted reattaches; stop hotkey race; notice shown for low-disk. | S |
| R19b (1.5 h) | Frame and bar: capture-excluded no-activate frame and bar (region/window) or top pill (display); Stop, Discard with one confirm (Pause is R19c), level, size, drops, last-saved time. | `mdcap-app` (`record/ui.rs`) | R14c, R13b | Tray killed and local Stop still works; indicator absent from decoded pixels; no focus steal; discard confirm and cancel. | S |
| R19c (1 h) | Pause/Resume button on the bar and pill, wired to the pause path. | `mdcap-app` (`record/ui.rs`) | R19b, R16 | Pause and resume from the bar; elapsed label stops; keys unaffected. Live desktop test is ignored by default. | S |
| R20 (1 h) | Completion: final metadata and thumbnail, copy to `Videos\Screen Recordings` with name template (staged, never overwrite; skipped or staged for later when space is short; failure keeps the original), `Exported` event, launch `ui --open ID`. | `mdcap-library`, `mdcap-app` | R3a, R19a | Folder denied, low space, duplicate name, repeated completion exports once. | S |

### Trim and export

| # | Goal | Touches | Deps | Test | Risk |
|---|---|---|---|---|---|
| R21 (1 h) | `ui --open ID` shell: clip lookup, toolkit host, error states, clean close; opens recovered clips too. | `mdcap-app` (ui) | R3a | Open two IDs in turn, missing ID, a recovered clip. | S |
| R22 (1.5 h) | Video decode, present and seek (async MF, H.264, seek from the previous clean point, cancel by generation); missing decoder keeps the UI responsive. Works on ordinary and fragmented clips. | `mdcap-app`/`mdcap-media` | R4, R4b, R5 (scaffold), R21 | Seek forward and back; displayed PTS against an external reference. | O |
| R23 (1 h) | Simple trim UI: start and end handles, `I`/`O`, frame stepping by real PTS, one kept range in `cuts.txt` (atomic), undo, lazy strip thumbnail. | `mdcap-app` (ui) | R22 | Trim both ends, undo, reopen: same range; VFR clip steps correctly; source hash unchanged. | S |
| R24 (1 h) | Preview sound: MF AAC decode (no dependency on the encoder wrapper), render against the preview clock, flush on seek, mute outside the kept range. | `mdcap-app` (ui) | R22 | Scrub a flash and click clip: no stale audio, at most 20 ms. | O |
| R27 (2 h) | Middle cuts: several kept pieces in `mdcap_model::trim` (undo, marks, restore), `cuts.txt` v2 (v1 kept for one piece), `Shift+I`/`Shift+O` mark, `X` cuts, `Shift+X` restores, playback jumps over cut pieces, the strip dims them, export joins the pieces through `cut::cut_frame_ends`. | `mdcap-model`, `mdcap-mux`, `mdcap-app` (ui) | R23, R25 | Model and file round trips; several-piece export byte-checked against the source and decoded by ffmpeg with the sound lasting the picture (Windows CI). Owner's PC: keys, playback over a cut, one real export. | S |
| R25 (1 h) | Keyframe export: R4's index and the kept range into `cut::cut`, streamed (no whole-file buffers), preview of the actual snapped bounds, atomic publish. | `mdcap-app`, `mdcap-mux` (calls) | R4, R23 | Reopened MP4: packet hashes and A/V offset equal the kept span; original hash unchanged; a large-offset (over 4 GiB sparse) case. | S |

R22 and R23 should borrow the indexed `Movie` rather than clone it: a 10-hour, 60 fps index can occupy roughly 125 MB.

### Gate

| # | Goal | Touches | Deps | Test | Risk |
|---|---|---|---|---|---|
| R26 (1.5 h) | Evidence run, release build: 10 min at 3440x1440/143, CPU and memory slopes, first-flush and steady durable lag (about 1.5 s p95), kills at first two flushes / steady / paused, two recoveries, a recovered clip opens in trim, a window-target run, an HDR-display run, ENOSPC run including the short-scratch fragmented-publish path and 1 GB auto-stop, idle regression, WMP and one browser play the output. | tests, scripts | all | Compare with DESIGN.md budgets; report misses with the stage. | O |

Count: R1, R2, R3a, R3b, R4, R4b, R5, R5b (conditional), R6 to R8 (3), R9 to R13b (6: R9, R10, R11, R12, R13, R13b), R14a to R14e (5), R15, R16, R16b, R17, R18a, R18b, R19a, R19b, R19c, R20, R21 to R25 (5), R26 = 38 steps (37 without the conditional R5b).

## Parallel groups

Same wave means different crates or files and no dependency. Builders in the same crate agree on `lib.rs` mod lines (R5 pre-declares them).

- **Wave 1** (no deps): R1 (library), R4 (mux; R4b follows), R5 (media), R9 (audio), R10 (dsp), R13 (model `pacing.rs`), R13b (model/proto `recording.rs`; start before R18a).
- **Wave 2**: R2 (R1), R3a after R2, R14a (R1, R13b), R6/R7/R8 (R5; same files split by module), R11 (R10), R12 (R9), R18a (R13b), R4b (R4).
- **Wave 3**: R3b (R3a), R14b (R14a, R2, R3a, R5, R7, R8, R13), R18b (R18a, R14a), R19a (R14a), R21 (R3a), R22 (R4, R4b, R5, R21; after R21).
- **Wave 4**: record core serial: R14c, then R14d (R6), then R15 (R11, R12); in parallel: R19b (after R14c), R14e (R3b), R20 (R3a, R19a), R23 and R24 (R22).
- **Wave 5**: R16, then R16b and R17 (record, serial), R19c (R19b, R16), R25 (R23).
- **Last**: R26.

Critical path: R1, R2, R3a, R5, R7, R8, R14b, R14c, R14d, R15, R16, R26 (with R5b before R7, R14b and R26 if R5's gate fails). Trim path: R3a, R21, R22 (also R4, R4b), R23, R25 (independent of the recorder once a clip exists).

## v1 scope vs DESIGN.md (owner sign-off needed)

v1 omits these items that DESIGN.md or FEATURES.md list for M3; each needs the owner's acceptance:
- Exact (re-encoded) export, single-frame export and animated WebP (v1: keyframe export; middle cuts added in R27).

## Later (deferred)

- H.264 level-6.0 rate alternatives.

## AV1, HEVC and HDR10 recording

The recorder uses the selected hardware Media Foundation codec on the capture adapter.
It caches codec registration per adapter LUID and WDDM driver version when Windows supplies
the version. Size, rate, profile and NV12 or P010 input are negotiated for each take.
H.264 at 60 remains the default until the planned AV1 switch.

### Startup and fallback

The codec is settled during media preparation (`record/startup.rs`), while the recorder
still reports `Starting`. Nothing of the take exists yet: no MP4 writer, no file, no sound
gate and no timeline.

- **AV1 and HEVC** have to return a usable key picture from a streaming transform within
  two seconds (`SETTLE_DEADLINE`). The transform is fed the converter's startup picture
  again at every frame interval for as long as it takes input, because an asynchronous
  transform may need several inputs before its first output. Outputs are taken on every
  turn. A key request that comes back as an ordinary picture is repeated on a later
  input. A key is usable when the take's writer accepts it as a first sample: the headers
  parse, they agree with the colour the file will state, and the picture is whole.
- When that fails, or the encoder is missing or refuses the format, the take is prepared
  as **H.264 SDR** and the bar shows the reason. When H.264 cannot be opened either, the
  recording reports that error.
- **H.264**, chosen or as the fallback, is opened and nothing more: no probe and no
  first-key gate. Its start is the start of the H.264-only recorder.

Only then are the writer and the take's one file created. The worker reports `StartReady`
after that, so `Running` is never published while the codec is open. Admission then starts
the same way for every codec: the gate is the moment of `start`, the capture and the sound
start on it, pictures are fed continuously and a missed key request is retried. A late
first picture does not move the gate. Since nothing exists before the codec is settled, a
fallback has nothing to undo, and it cannot lose or repeat sound or pictures or leave a
second file. The recording encoder is a fresh transform with nothing in flight, so its
first picture is requested as a key exactly as for H.264.

After the gate there is no fallback. An encoder that fails during a take ends the take as
a failure with its durable prefix kept, as it always has for H.264.

One path publishes `Running` before preparation, as it does on main: a followed window
that was minimized while the take was prepared is prepared when the user resumes it. The
gate, the bar's time and the file still start only after the codec is settled.

A driver that refuses a media type carrying the sRGB transfer function does not cost
H.264: the encoder is negotiated again on a fresh transform with the media types of the
H.264-only recorder (BT.709 transfer). The NV12 samples are the same and the muxer writes
the colour description of the SPS either way. Apart from that order of colour requests,
H.264 is opened as it always was: the adapter's first encoder only, no codec transfer
control, and the first key's SPS checked for High profile and the level. Encoder
registration is enumerated on every opening and never cached.

The current picker reads its saved choices from `record-choices.txt` in the library root.
Set `codec=av1`, `codec=hevc`, or `codec=h264`, and `keep_hdr=on` or `keep_hdr=off`.
Older choice files use the defaults for absent fields. The settings store also understands
`record_codec` and `record_hdr`. The take's metadata records the requested codec, and the
MP4 video sample entry identifies the codec actually used.

Keep HDR uses the selected display's HDR mode. WGC supplies FP16 scRGB, which the GPU
converts from linear BT.709 at 80 nits per scRGB unit to BT.2020/PQ and limited-range P010.
The converter also accepts packed R10G10B10A2 carrying PQ BT.2020. HEVC uses Main10 and AV1
uses 10-bit Main. The MP4 carries `colr` (`nclx`), `mdcv` from the DXGI display's chromaticities
and luminance limits, and `clli` with unknown MaxCLL and MaxFALL. DXGI's peak and full-frame
values are panel limits. Computing content light levels would require measuring the take.
A display in SDR mode or without readable mastering data uses the SDR path with its own
bar warning. The colour to record, that warning and the mode a later change is measured
against all come from one reading of the display, so a switch during preparation is seen
as a change. On a take that records HDR, a detected HDR-mode change stops admission and
finishes through the normal safe stop. A Keep HDR request that ended up as an SDR take
(the display in SDR mode, unusable metadata, or the codec falling back to H.264) is not
watched for it: it follows the SDR white level and keeps recording, like any SDR take. The bar reports why. SDR retains the desktop's sRGB code values
and asks Media Foundation to signal sRGB with limited-range BT.709 primaries and matrix.
An explicit colour conflict blocks AV1 or HEVC publication. H.264 and BGRA8 followed-window
targets reject Keep HDR with a specific message.

[DXGI display characteristics](https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_6/ns-dxgi1_6-dxgi_output_desc1)
and [HDR10 metadata fields](https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_5/ns-dxgi1_5-dxgi_hdr_metadata_hdr10).

The H.264 muxer validates the SPS syntax and rewrites the video signal description. All other
SPS syntax bits, PPS bytes and picture data are preserved. It uses `avc3` for the in-band
sets and writes the same SPS to `avcC`. When a syntax check fails, it logs the fallback and
keeps the encoder SPS. The `colr` box says sRGB and is written only when every SPS was
rewritten to say the same. With an SPS that had to be kept, the file states no colour of
its own: the encoder's BT.709 is never written over sRGB-coded pixels.
When a later SPS conflicts with the initial colour tag, the disk worker durably retires
that tag before writing affected sample data. Recovery and progressive rewriting preserve
the result. The tag is written only by a writer whose consumer applies such edits
(`with_colour_edits`, which the recorder's output sets). A consumer that only appends the
returned bytes gets no `colr` box, so none can go stale.

An alternative_transfer_characteristics SEI names the transfer function a decoder should
prefer over the VUI. In recorded H.264 it is made to say sRGB along with the SPS, and an
SEI unit that cannot be read whole is left out of the sample. In HEVC, and in H.264
outside the recorder's sRGB path, such a message that contradicts the file is a colour
conflict and an unreadable SEI is an error: at startup that is a fallback with its reason. [In-band AVC parameter sets](https://www.w3.org/TR/mse-byte-stream-format-isobmff/).

An HEVC parameter set is taken only with a whole, valid two-byte header (layer 0 and a
nonzero temporal ID). A malformed one is an error. An AV1 sync sample has to hold a whole
shown key frame: its frame header is read to its end and its tile groups have to cover
every tile in order, so a key cut at an OBU boundary is refused.

The same fragment and recovery paths handle `avc1/avcC`, `avc3/avcC`, `hvc1/hvcC` and `av01/av1C`.
New video fragments begin at independently decodable keys. A take uses one sample description,
so HEVC parameter sets are merged by ID, slice references are checked against the frozen
sets, and changed HEVC definitions or AV1 sequence headers are refused before they can invalidate
the durable prefix. S4 encoder fixtures also exercise a torn final fragment and the progressive
rewrite with an independent parser.

### Trim editor hook

After the Media Feature Pack check and MP4 index load, inspect bytes 4–7 of the video sample
entry to map `avc1` or `avc3`, `av01`, and `hvc1` (or `hev1` for imported clips) to
`mdcap_model::recording::Codec`. On an MTA worker, call
`mdcap_media::decoder::playback_capability(codec)`. If it returns `ExtensionRequired`, the
editor names the AV1 or HEVC Video Extension that playback needs.
`Available` means an MFT activated in this user session. Opening the stream still has to
negotiate its profile and bit depth. A registered decoder that fails to activate returns
`ActivationFailed` with its HRESULT. Report that as a decoder failure in the editor.

The preview feeds each codec what its decoder takes (`mdcap_mux::feed::SampleFeed`: Annex B with
the parameter sets for H.264 and HEVC, OBUs with the sequence header for AV1). A 10-bit PQ clip is
decoded to P010 and shown through the display driver's video processor, which has to say that it
converts PQ to SDR; otherwise the editor says that it cannot show the picture. None of this has
run against a real AV1 or HEVC decoder yet.
Trim export copies compressed samples and retains their sample entry, for every codec.
An H.264 copy of an AV1 or HEVC clip needs a transcoder with a source decoder. It is not built
and not offered.
- Application sound picker UI and browser isolation check.
- Preserve the AAC priming packet with edit-list timing across recording, recovery, rewrite,
  trim, export and editor playback.
- Exact export, exact audio splices at middle cuts, single-frame export, animated WebP.
- Forced CFR, rate fallback offers.
- Compositor-drop evidence, build-22000 floor matrix, hardware power-cut tests, physical device-change test.
- Lock/suspend policy beyond auto-pause (D4), quit-while-recording choice.
- Quality tuning (D11) and bitrate presets.
