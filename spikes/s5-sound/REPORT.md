# S5: application sound

The automated two-tone test **passes** the requested thresholds on this PC. In the final run the other tone was 76.03 dB below the target tone in the process recording, and the click-offset range was 0.329 ms. All four measured offsets were also within 20 ms of zero. The complete S5 browser-and-picture acceptance check remains for a human; the automated result is not a recording of a browser or a video frame.

## What was built

This is a standalone Rust project using only `windows =0.62.2` and the standard library. `cargo build --release --offline` succeeds without Rust source warnings. Cargo prints an environment warning, `could not canonicalize path C:\Users\kaank`.

- `system --seconds S` captures the default render endpoint's shared-mode mix, with event-driven WASAPI loopback.
- `process --pid P --seconds S [--exclude]` activates the process loopback virtual device asynchronously with the requested include or exclude process-tree mode. The windows-rs generated COM identity for the completion handler supports IAgileObject. The caller chooses stereo 48 kHz, 16-bit PCM; no mix format is queried from the virtual device.
- `tone --hz F --seconds S --volume V` renders a sine and a one-sample click every second. Volume is capped at 0.05. The logged click QPC time is calculated from the click's render frame position and an `IAudioClock::GetPosition` position/QPC pair after the clock has passed it. Clock positions are scaled by `IAudioClock::GetFrequency`; the QPC values in the logs use 100-nanosecond units.
- `selftest` launches two five-second children at 440 and 1000 Hz, each at 0.05 amplitude, and simultaneously captures four seconds of the first process tree and system mix. It measures the two frequencies with Goertzel over each complete WAV. For each click in range, it finds the largest adjacent-sample change within 100 ms of the predicted time in the process WAV, converts its frame position back to QPC using the capture origin and the packet QPC positions, and reports the difference from the render-clock estimate. It fails if either system tone is missing, timestamps have errors, audio is absent, separation is below 60 dB, or offsets/spread exceed 20 ms.

Capture logs include the endpoint mix format or caller-selected process format, packets, inserted gap frames, overlaps, discontinuities, timestamp errors, QPC origin and CPU time. The WAV timeline starts at a QPC reading taken immediately before `Start`; valid packet timestamps place audio, gaps become silence, and overlaps are trimmed. Output is 48 kHz stereo PCM. WAVs are trimmed or padded to the requested time; the measured wall duration is logged separately. All output files are under `out`.

## Measurements

Windows reported build 26300. I ran three selftests, each about six seconds wall time including setup and analysis; each used quiet five-second tone children. No system setting, default device or system volume was changed. The final run's full output is in `out/selftest-final.log`; the two earlier logs and WAVs are also retained.

| Final run | 440 Hz | 1000 Hz |
|---|---:|---:|
| Process WAV, peak dBFS | -26.11 | -102.14 |
| System WAV, peak dBFS | -28.90 | -40.04 |

The process difference is **76.03 dB**. These are full-recording Goertzel estimates, including spectral leakage and any background sound, not a calibrated measurement of absolute acoustic output. The two system frequencies are both detected. System capture returned 400 packets while the tones played; process capture returned 399.

The four per-click offsets were **12.620, 12.675, 12.345 and 12.442 ms**, mean **12.521 ms**, range **12.345–12.675 ms**, spread **0.329 ms**. Positive means the click as placed in the process WAV is later than the render-clock estimate. The earlier runs gave 76.63 and 82.52 dB separation, mean offsets 12.982 and 4.899 ms, and spreads 0.618 and 0.559 ms respectively. Render clock correlation and audio buffering are part of these measurements, so this is a useful clock proxy, not proof of browser-video sync.

Both final WAVs are exactly 4.000000 seconds, or 768,044 bytes each including the header. Measured capture-loop wall times were 4.001500 seconds for process and 4.000345 seconds for system: differences of 1.500 and 0.345 ms. Process capture inserted 244 gap frames, trimmed no overlap, and reported zero discontinuities and zero timestamp errors. System capture inserted 4,471 gap frames, trimmed 3,106 overlapping frames and reported one discontinuity and zero timestamp errors. The system discontinuity also occurred in the other two runs; its cause has not been established, and system recording needs further investigation before production use. The target process capture had no discontinuities in these runs. Process CPU time shown for each concurrent recording is the change in the **shared selftest process's** CPU counter, including both capture threads and other work; it was 15.625 ms in the final run, at the counter's coarse resolution. It is not an independent per-stream CPU measurement.

## Scope and compatibility

Microsoft documents the process-loopback activation parameters as requiring build 20348 ([Microsoft documentation](https://learn.microsoft.com/en-us/windows/win32/api/audioclientactivationparams/ns-audioclientactivationparams-audioclient_process_loopback_params)). The activation-function documentation contains a conflicting 20438 number; the earliest build was not tested here. This does not contradict DESIGN.md's build-20348 Sound statement, and does not resolve its more restrictive Windows 11 build-22000 product assumption. The recorded numbers do not establish how browser process trees map to individual tabs. Exclude mode, child-process inheritance, device changes and failure recovery were not tested.

The remaining human acceptance check is to record a browser tab playing a visible click track with its picture, while another program makes sound, and verify both isolation and audio-to-picture alignment within 20 ms. No browser or video recording was made in this spike.

## Whole-system loopback diagnosis

Run B1 delivered 400 consecutive 480-frame packets. Only packet 1 carried `DATA_DISCONTINUITY`. The recorder converted QPC units correctly, but repositioned every packet using its timestamp. Adjacent timestamps jittered by −42 to +40 frames while device positions advanced exactly 480. Across 3.99 seconds the clocks differed by just 2.4 frames. B6 measured 0.6 ppm relative drift in a 22-second fit. [WASAPI packet position units](https://learn.microsoft.com/en-us/windows/win32/api/audioclient/nf-audioclient-iaudiocaptureclient-getbuffer)

System capture now anchors the first packet to QPC and places subsequent packets by device-frame differences. It re-anchors when the device clock resets or fails to span a delivery break. Startup flags, later flags, boundary padding and unobserved time have separate counters.

| Four-second two-tone runs | Before, inserted / trimmed frames | After, interior gap / overlap frames |
|---|---:|---:|
| B1 → A1, events | 4,287 / 2,919 | 0 / 0 |
| B2 → A2, polling | 4,822 / 3,421 | 0 / 0 |
| B3 → A3, larger buffer | 3,567 / 2,587 | 0 / 0 |

Period was 10 ms throughout. B3/A3 increased capacity from 1,056 to 4,800 frames. B1 included 1,370 leading frames. A1 reported 1,381 separately. A1–A3 passed with one startup flag and zero later flags.

A4 received zero packets and wrote 96,000 silent frames. A5 preserved 87,602 unobserved frames between bursts and reported four later flags. A 384-frame device-position gap at tone startup remains unexplained. Long-duration drift remains untested. Numbered logs and `--trace` CSVs are in `out/`.

## Clock alignment and recovery

A5 returned 96 frames at position 960. The next position, 1440, left a 384-frame hole. Meanwhile QPC advanced 19.0707 ms for 10 ms of device progress. The extra 435 frames persisted through the burst (median 434), establishing a clock-offset step. Its driver-level cause is unknown. Replay moved packet 4 forward 434 frames.

Both paths now fit the median QPC-minus-device offset over up to 17 packets, including startup. A sustained phase error exceeding 96 frames in either direction triggers a new fit. Backward positions start a new fit regardless of flags. Process loopback returned all-zero positions, so packet lengths supply its frame counter. The original 244 gap frames were entirely leading silence (5.081 ms).

R2 on Sound BlasterX G6 delivered 30,001 packets in 300 seconds with zero interior gaps, overlaps or re-anchors. Regression of QPC elapsed frames against device frames gave +0.0158 ppm (0.23 frame). The position tracked QPC closely. WASAPI exposes correlated readings and leaves driver clock provenance undetermined. A recorder should estimate the rate ratio per continuous segment, low-pass it and slew a fractional resampler against QPC. [WASAPI clock contract](https://learn.microsoft.com/en-us/windows/win32/api/audioclient/nf-audioclient-iaudioclock-getposition)

WAV data streams during capture. Injected invalidation preserved 60,000 frames with a valid header, versus no new WAV previously. Bad-position tests preserved the valid prefix. R1 failed on a flagged 384-frame hole. R3 passed with zero interior gaps or overlaps on both paths, 76.63 dB isolation and 0.212 ms click spread.
