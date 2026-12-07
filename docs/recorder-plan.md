# Recorder plan, first version

Slim version of the 37-step plan. Scope of v1: H.264 only, whole-system sound only, WGC source for display, region and window, HDR display recorded as SDR (BT.709 limited NV12, 4:2:0), simple trim (cut start and end, sound in the preview, keyframe export), no length cap (auto-stop at about 1 GB free), crash-safe file and recovery in full.

Done: step 0 (WGC chosen, H.264 143 fps, HDR to SDR fast), step 1 (state machine in `mdcap-model/recording.rs`, protocol in `mdcap-proto/recording.rs`), step 3a (muxer `mdcap-mux`, with pause/checkpoint contract in its NOTES.md, `sink::FragmentFile`, scan, progressive rewrite, keyframe cut).

Risk tag: **S** = clear, Sonnet builder. **O** = tricky logic, Opus builder. Hours are builder estimates (target 1 h). Every step ends with `cargo test` for its crates plus the named check. Fixtures and fakes stand in for what does not exist yet.

New crates: `mdcap-media` (Windows video edge: D3D11, WGC, GPU convert, H.264 MFT), `mdcap-audio` (WASAPI, AAC MFT, Windows), `mdcap-dsp` (pure: resampler, clock fit; no Windows APIs).

## Steps

### Library and files (no capture needed)

| # | Goal | Touches | Deps | Test | Risk |
|---|---|---|---|---|---|
| R1 (1 h) | Recording start transaction: after Accept the recorder reserves its own ID, writes `meta.txt`, an empty `clip.part.mp4` and a typed recording marker, flushes, then appends `Created(kind=Recording)`. Arm and Cancel write nothing. | `mdcap-library`, `mdcap-model/journal.rs` | none | Interrupt at each publication point, replay twice, race a screenshot against a new clip: unique IDs, one logical entry, no adoption by screenshot recovery. | O |
| R2 (1 h) | File worker: ordered queue from `FragmentBatch` to `sink::FragmentFile`, bounded by time and bytes, one flush ack per piece, durable end time in status. Free-space check before Accept and at every ack; at about 1 GB free it reports "stop now" (the stop itself is R14). | `mdcap-library` (new `recfile.rs`), uses `mdcap-mux::sink` | R1 | Real compressed fixtures; cut the write at init, `moof`, `mdat`; every acked piece recoverable; header-only file means zero frames; fake slow and full disk shows last saved end. | S |
| R3 (1.5 h) | Finish and recovery: stop drains, writes the last fragment, `progressive` into a sibling temp, validate, atomic publish to `clip.mp4`, dir sync, `Finished`. Startup recovery by scan: replay unfinished IDs, honour `Deleted` and live leases, rewrite the validated prefix, keep the part until verified. | `mdcap-library`, `mdcap-mux` (calls only) | R2 | Kill at final write, rename, journal append, part retirement; reopen twice; one discoverable capture; torn last fragment; stale temp; low scratch space offers the prefix. | O |
| R4 (1 h) | Index reader for finished progressive MP4: expand `stsc/stsz/stco/co64/stts/ctts/stss/elst` into a `Movie` from the front `moov`, range reads, bounds-check every offset. Needed by trim and export. | `mdcap-mux` (new `reader.rs`) | none | Rebuild the index of a freshly reopened file; compare timestamps, payload hashes, GOP boundaries with the writer's own index; a `co64` case. | O |

### Video pipeline (Windows media edge)

| # | Goal | Touches | Deps | Test | Risk |
|---|---|---|---|---|---|
| R5 (1 h) | `mdcap-media` scaffold plus D3D11 device on the chosen adapter and WGC source for display and cropped region (physical-pixel crop, negative origins, odd sizes padded to even, cursor on/off, pool recreate). Frames carry raw QPC converted once to 100 ns. | `mdcap-media` | none | Probe binary on the desktop: numbered-motion window, check corner IDs and crop; negative-origin and odd-size crops. | S |
| R6 (1 h) | WGC window item: HWND/PID identity check, follow moves, cover, minimize (auto-pause request), close (stop, keep prefix), resize fitted into a fixed coded canvas. | `mdcap-media` | R5 | Move, cover, resize, minimize, close a test window; edges and aspect correct; no foreground change. | O |
| R7 (1 h) | GPU conversion: BGRA to BT.709 limited NV12; FP16 scRGB to SDR (per-display SDR white, hue-preserving above-white) to NV12. Port from the s6 probe on `step0-measurements`. | `mdcap-media` | R5 | Known SDR card at two white levels against a CPU reference; decoded grey and saturated patches within recorded bounds; ordinary UI not washed out. | S |
| R8 (1.5 h) | H.264 hardware MFT on the capture adapter: inventory, High profile, level chosen from macroblock rate (6.0 at 3440x1440x143), low-latency, quality 70 / 32 Mbit/s start values, credit queue, async events, forced key on request, SPS/PPS and DTS/PTS out. Port from S4. No other codec; a missing encoder is a visible error. | `mdcap-media` | R5 | 720p60 synthetic NV12: decode finished and killed clips, counts and timestamps match, forced keys land on the requested picture; rejection fixture shows the error. | O |
| R13 (1 h) | Pure pacing and checkpoint logic: default VFR (newest eligible frame), 30/60/120/display ceiling by rational deadlines, checkpoint keys at about 250 ms, 500 ms, then each second, maintenance frame on a static screen, bounded drop-oldest, per-cause counters, last-flush age. | `mdcap-model` (new `pacing.rs`) | none | Replay 59.94 / 119.991 / 143.975 Hz, bursts, a held screen, an encoder stall: timestamps within one 90 kHz tick, no catch-up burst, queue depths bounded. | O |

### Sound (system mix only)

| # | Goal | Touches | Deps | Test | Risk |
|---|---|---|---|---|---|
| R9 (1 h) | `mdcap-audio`: default-render loopback, event driven, mix format to stereo float, packet ring, level meter, device-frame counting (S5 lesson). Off creates no client. Port from S5. | `mdcap-audio` | none | Replay recorded zero-position and silence-flag packets; on the desktop a tone is captured; Off opens no loopback. | S |
| R10 (1 h) | Streaming polyphase windowed-sinc resampler (64 taps, 1024 phases, ratio ramp, continuous phase across packets). | `mdcap-dsp` | none | Arbitrary packet splits at 44.1/48/96 kHz equal an offline reference; DC gain, stopband, impulse delay, output count. | S |
| R11 (1 h) | Clock fit and rate controller: intercept from first valid packets, 20 s rolling fit, slew-limited ratio (plan constants), reset on discontinuity. Not needed: process-loopback ambiguity logic. | `mdcap-dsp` | R10 | S5 traces; +-200 ppm for 10 min each polarity; +-96-frame steps; phase error at most 12 frames after 60 s; no limit cycle; monotonic output. | O |
| R12 (1 h) | AAC-LC MFT wrapper at 48 kHz stereo: absolute sample counter, partial-unit accumulation, raw access units plus AudioSpecificConfig, one drain at stop, measured priming. | `mdcap-audio` | R9, R10 | Encode a click track; decode with FFmpeg; impulse delay measured; drain exactly once. | S |

### Recorder process

| # | Goal | Touches | Deps | Test | Risk |
|---|---|---|---|---|---|
| R14 (1.5 h) | `mdcap-app record` role, video only: singleton, control pipe (uses `mdcap-proto/recording.rs`), Arm (device and WGC live, no encoder or file), Accept (R1 durable ack, then encoder), start gate, capture to convert to encode to mux to file worker with R13 pacing, Stop to R3 finish, 1 GB auto-stop with notice, encoder fault keeps the flushed prefix. | `mdcap-app`, `mdcap` (role dispatch only) | R1, R2, R3, R5, R7, R8, R13 | Fake-picker script: Cancel leaves no artifact; Accept then Stop yields a playable `clip.mp4`; kill the recorder mid-run and recover; duplicate Start/Stop; reconnect snapshot. | O |
| R15 (1.5 h) | Add sound to the recorder: system loopback to resampler and clock to AAC to mux, one common QPC start gate, early-audio staging, bounded reorder, both tracks reconciled at stop. | `mdcap-app` (record) | R14, R11, R12 | Flash and click clip: absolute error at most 20 ms live, finished and recovered; sound starting before or after the first frame; video never blocks on audio. | O |
| R16 (1.5 h) | Pause and resume per the NOTES contract: whole-1024-sample block boundary, checkpoint, fresh key at resume, AAC left running, drain only at stop (also stop while paused), no wall time in either clock. | `mdcap-app` (record) | R15 | Pause mid-GOP and mid-AAC unit, 10 s pause, static screen, silent; `dropped_audio()` stays 0; end equals active duration; kill while paused recovers the prefix. | O |
| R17 (1 h) | Audio device change: endpoint invalidation or default-device change reopens, new clock segment, measured silence, warning; video continues. No process-tree path. | `mdcap-audio`, `mdcap-app` | R15 | Inject unplug and a 44.1 kHz endpoint: one stereo track continues, gap counted once. | O |

### Aiming and live controls

| # | Goal | Touches | Deps | Test | Risk |
|---|---|---|---|---|---|
| R18 (1.5 h) | Record picker: enable `Win+Shift+R` and menu entry, reuse the frozen GDI-first overlay in recording colours, region drag, window click, `F` display, repeat region, `P` pointer, sound on/off, Enter, optional 3-2-1 countdown; sends Arm, retarget, Accept or Cancel to the recorder (a fake recorder until R14 lands). | `mdcap-app/shot`, `mdcap` (resident, menu) | step 1 | Scripted negative-origin and odd selections, double Enter, Esc, vanished HWND; order copy, show, arm, accept; keys released; foreground unchanged. | S |
| R19 (1.5 h) | Live controls: capture-excluded frame and bar (region/window) or top pill (display), Stop, Pause, Discard with one confirm, red tray with time, level, size, drops, last-saved time, second `Win+Shift+R` stops, notices (auto-stop, errors). | `mdcap-app` (record UI), `mdcap` (tray) | R14, R18 | Stop races, discard confirm and cancel, tray killed then local Stop still works, indicator excluded from decoded pixels, no focus steal. | S |
| R20 (1 h) | Completion: final metadata and thumbnail, copy to `Videos\Screen Recordings` with name template (stage, never overwrite, failure keeps the original), `Exported` event, launch `ui --open ID`. | `mdcap-library`, `mdcap-app` | R3, R19 | Folder denied, duplicate name, repeated completion exports once, ID resolves after replay. | S |

### Trim and export

| # | Goal | Touches | Deps | Test | Risk |
|---|---|---|---|---|---|
| R21 (1 h) | `ui --open ID` window shell: clip lookup, toolkit host, error states, clean close; also opens a recovered clip. | `mdcap-app` (ui) | R20 | Open two IDs in turn, missing ID, close while another take records. | S |
| R22 (1.5 h) | Video decode, present and seek (async MF, H.264, seek from the previous clean point, cancel by generation); missing decoder keeps the UI responsive. | `mdcap-app`/`mdcap-media` | R4, R21 | Seek forward and back, displayed PTS against an external reference. | O |
| R23 (1 h) | Simple trim UI: start and end handles, `I`/`O` marks, arrow-key frame stepping by real PTS, one kept range saved atomically to `cuts.txt`, undo. Strip thumbnail on a cancellable worker. | `mdcap-app` (ui) | R22 | Trim both ends, undo, reopen: same range; delayed-first-frame VFR clip steps correctly; source hash unchanged. | S |
| R24 (1 h) | Preview sound: decode AAC, render against the preview clock, flush on seek, mute at the kept-range edge. | `mdcap-app` (ui) | R12, R22 | Scrub a flash and click clip: no stale audio, at most 20 ms error. | O |
| R25 (1 h) | Keyframe export: feed R4's index and the kept range to `cut::cut`, preview the actual snapped bounds, stream to a new file, publish atomically. Cut keys every second make snapping at most about 1 s. | `mdcap-app`, `mdcap-mux` (calls only) | R4, R23 | Export from a reopened MP4: packet hashes and A/V offset equal the kept span; original hash identical. | S |

### Gate

| # | Goal | Touches | Deps | Test | Risk |
|---|---|---|---|---|---|
| R26 (1.5 h) | Evidence run in release: 10 min at 3440x1440/143, CPU and memory slopes, first-flush and steady durable lag (about 1.5 s p95), kill at first two flushes / steady / paused, two recoveries, ENOSPC and 1 GB auto-stop, idle regression, WMP and one browser play the output. | tests, scripts | all | Compare against the budgets in DESIGN.md; report misses with stage. | O |

26 steps.

## Parallel groups

Steps in one wave touch different crates and need nothing from each other; later waves need their dependencies merged.

- **Wave 1** (no deps): R1 (library), R4 (mux), R5 (media), R9 (audio), R10 (dsp), R13 (model), R18 (app shot + resident).
- **Wave 2**: R2 (needs R1); R6, R7, R8 (need R5; same crate, so run in parallel only if builders agree on `lib.rs` mod lines, otherwise serial); R11 (needs R10); R12 (needs R9, R10).
- **Wave 3**: R3 (needs R2); R14 waits for R1 to R3, R5, R7, R8, R13.
- **Wave 4**: R15 (R14, R11, R12); R19 (R14, R18); then R20 (R3, R19).
- **Wave 5**: R16, then R17 (both in record, so serial); R21 can start after R20, in parallel with R16/R17 (different files).
- **Wave 6**: R22 (R4, R21); then R23 and R24 in parallel (same crate, different files), then R25 (R23).
- **Last**: R26.

Critical path: R1, R2, R3, R14, R15, R16, R26; trim path R14, R19, R20, R21, R22, R23, R25.

## Later (deferred)

- HEVC and AV1 codecs, codec choice UI, level-6.0 fallbacks, the no-cross-codec-fallback rule UI.
- HDR10 (Keep HDR, P010, PQ/BT.2020 colour boxes).
- Per-app sound (process loopback), app picker, browser isolation check.
- Multi-range trim (middle cuts with `X`), exact (re-encoded) export, exact audio splices, single-frame export, animated WebP.
- Forced CFR, fps choices beyond 30/60/120/display, rate fallback offers.
- Duplication source (only if WGC proves short), compositor-drop evidence.
- Build-22000 floor matrix, hardware power-cut tests, files over 4 GiB on disk, physical device-change test.
- Minimize/lock/suspend policy beyond auto-pause (D4), quit-while-recording choice.
- Quality tuning (D11) and bitrate presets.
