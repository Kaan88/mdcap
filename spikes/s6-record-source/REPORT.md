# S6 · Recording source measurements

5 December 2026, reference desktop. Repository HEAD `3b9fca8`. Windows 11 26H2 build 26300.9974, Intel Core i7-14700KF, GeForce RTX 4070 Ti SUPER with NVIDIA driver 621.14, adapter LUID `0:00016351`. The primary output was 3440 × 1440 at 143975/1000 Hz, HDR active, 10-bit output, with SDR white at 240 nits.

**Recommendation: Windows.Graphics.Capture is the provisional choice. It is firm for followed windows. For displays and regions it is pending checks of the capture border, the cursor, and exclusion of mdcap's own frame and bar, plus the zero-loss gate.** Across both passes, WGC missed 12 of 17,098 display IDs and 2 of 17,197 region IDs with presentation evidence. Duplication missed 263 of 16,509 and 230 of 16,924. WGC also retained the requested window when it moved and when another window covered it. A capture drop shown to the user can count recorder-side loss. The API leaves compositor-side losses unobservable in production.

## Caveats

- Region matched-picture p99 latency was worse for WGC: 13.698 ms versus 7.077 ms in the first run, and 8.156 ms versus 4.055 ms in the reversed run.
- The evidence comes from one machine, one display, and a 1280 × 720 test window. Each display and region case had two 60-second runs. The window case ran once and had no reverse order.
- The reverse run had different producer load: 7,934 eligible pictures for duplication versus 8,465 for WGC, and whole-board GPU averages of 28% for duplication and 36% for WGC.
- The worst WGC display delivery gap was 135 ms. WGC has no discard counter, so compositor-side losses cannot be observed.
- The AV1 3440 matrix cell passed only on retry.
- The raw evidence links point into the gitignored `out/` folder, so they will not resolve in a clone.

## Recording source

The motion producer presents a numbered 1280 × 720 flip-model window with moving bars. Each source had two seconds of warm-up and ran alone for 60 seconds on the regular desktop. Display capture acquired native 3440 × 1440 FP16. Region capture acquired the same display and copied a 1280 × 720 crop on the GPU. WGC window capture acquired a 1280 × 720 HWND item. The duplication window test copied the corresponding desktop rectangle as the window moved. The probe reads back only the 64 × 1 pixel marker. It stores timing and ID traces.

| Target | Source | API frames/s | Distinct test pictures/s | Distinct acquisition interval p50 / p99 / max, ms | Missed IDs with visible present stats | Process CPU, % of one core |
|---|---|---:|---:|---:|---:|---:|
| Display | WGC | 152.540 | 143.924 | 6.944 / 9.351 / 12.226 | 2 / 8,633 | 3.20 |
| Display | Duplication | 185.789 | 142.208 | 6.953 / 11.567 / 28.317 | 46 / 8,575 | 2.73 |
| Region | WGC | 149.425 | 142.959 | 6.940 / 10.829 / 19.835 | 0 / 8,573 | 3.23 |
| Region | Duplication | 189.102 | 140.123 | 6.968 / 13.983 / 46.206 | 95 / 8,498 | 4.22 |
| Window | WGC HWND | 142.361 | 142.361 | 6.966 / 12.806 / 35.404 | 0 / 5,904 | 3.12 |
| Window | Duplication crop | 135.388 | 95.425 | 6.985 / 16.433 / 55.411 | 82 / 5,657 | 3.49 |

WGC repeated 517 display IDs and 388 region IDs. Duplication repeated 2,615 and 2,939, respectively. These include updates elsewhere on the desktop while the test picture held. It also reported 181 and 216 accumulated desktop updates and 996 and 82 pointer-only acquisitions. Neither source ran out of marker slots. Duplication's accumulation is a desktop-update counter. WGC has no compositor-discard counter.

Visible misses use a matched DXGI presentation-statistics count, with two refreshes of guard time at either end of each phase. During full occlusion WGC still acquired 2,621 of 2,622 pictures submitted by the covered test window. Duplication acquired zero of 2,583 underlying test pictures in the covered phase and continued to deliver desktop frames. The window-rate table includes all three phases. Physical scanout of a covered window is unobservable with this probe.

The matched-picture acquisition delta is derived from DXGI present/refresh counts and QPC, with p99 of 7.208 ms for WGC and 7.140 ms for duplication on the display, and 13.698 and 7.077 ms for the region. WGC's raw `SystemRelativeTime` led acquisition by several milliseconds at the median. The report uses matched-picture deltas for the cross-backend latency comparison and keeps raw source timestamps in the traces. The WGC session accepted cursor suppression, borderless and zero minimum interval. Visual border, cursor compositing, and exclusion of production controls are unverified.

The sandbox could read the display mode but WGC returned `0x80070424` and duplication returned `0x80070005`. Both APIs worked when the probe ran as the desktop user. [Initial 60-second traces](out/desktop-20261205-113436/summary.txt)

The reverse-order display and region runs repeated the loss and jitter advantage under heavier desktop GPU activity. The p99 matched-picture acquisition delta was similar for the display (10.840 ms WGC, 10.573 ms duplication). Duplication reached the region sooner (4.055 ms p99 versus 8.156 ms for WGC) and missed more numbered pictures. The display producer itself submitted only 7,934 eligible pictures in the duplication repeat and 8,466 in the WGC repeat, so the displayed-ID loss rate is more comparable than absolute fps there.

| Target | Source | API frames/s | Distinct test pictures/s | Distinct acquisition interval p50 / p99 / max, ms | Missed IDs with visible present stats | Process CPU, % of one core |
|---|---|---:|---:|---:|---:|---:|
| Display | Duplication | 143.125 | 128.676 | 6.971 / 27.726 / 152.015 | 217 / 7,934 | 2.81 |
| Display | WGC | 156.243 | 140.994 | 6.965 / 11.550 / 135.079 | 10 / 8,465 | 2.97 |
| Region | Duplication | 144.278 | 138.262 | 6.965 / 20.451 / 35.437 | 135 / 8,426 | 3.31 |
| Region | WGC | 162.511 | 143.828 | 6.955 / 9.151 / 18.441 | 2 / 8,624 | 3.49 |

WDDM reported mean capture-process 3D engine use of 0–0.76% and Copy engine use of 0% at its integer resolution across these cases. The animation-only control averaged 18.3% whole-board GPU utilization. In the reversed display/region runs, whole-board averages were 36.3%/35.1% for WGC and 28.1%/29.9% for duplication. Those samples include DWM and other desktop applications, and reflect the load during each run. Duplication had 308/196 accumulated updates plus 392/950 pointer-only acquisitions in the reversed display/region runs. [Reverse-order traces](out/desktop-20261205-115354/summary.txt) · [Animation-only GPU baseline](out/desktop-20261205-115253/summary.txt)

WGC is the better candidate on this machine. Zero-loss recording at native refresh remains an open gate, including the 135 ms worst WGC display delivery interval in the reverse run. Output selection also depends on verifying visual border and cursor/exclusion behavior in the recorder.

## FP16 HDR to SDR NV12

At native size, the probe copied each capture into a shader-readable FP16 texture, normalized linear scRGB by the measured 240-nit SDR white, compressed above-white RGB while preserving hue, then applied the sRGB transfer. The S4 D3D11 video processor converted that checkpoint to BT.709 limited-range NV12 on the same device. GPU timestamps bracket the copy, shader and video-processor conversion. A post-run one-pixel highlight checkpoint matched the expected BGRA bytes `[0, 137, 255, 255]`.

| 60-second source | Completed conversions | Completed fps | GPU p50 / p95 / p99 / max, ms | Process CPU, % of one core |
|---|---:|---:|---:|---:|
| Live WGC native FP16 | 8,633 | 143.877 | 0.244 / 0.263 / 0.268 / 14.837 | 5.75 |
| Synthetic native FP16, 143 scheduled/s | 8,579 of 8,580 | 142.982 | 0.293 / 0.559 / 2.384 / 27.225 | 4.51 |

The live converter skipped 448 repeated source timestamps. The GPU timing queue peaked at two live and seven synthetic, with a timestamp for every conversion. The synthetic case missed one source deadline. Both p99 values fit inside the nominal 6.993 ms period. Both maxima exceeded one period. CPU includes the source, conversion and instrumentation. The first HDR trial timed out during animation setup. The table uses the completed repeat. Keep-HDR/P010 throughput was outside this SDR-path measurement. [Live HDR conversion log](out/desktop-20261205-115822/wgc-hdr.txt) · [Exact-rate HDR control](out/desktop-20261205-115822/synthetic-hdr.txt)

## Forced keyframes and recording start

The 3440 × 1440, 143 fps NV12 test requested a 1,430-picture GOP and set `CODECAPI_AVEncVideoForceKeyFrame` immediately before submitting the first eligible picture at each boundary. Boundaries were 250 ms, 500 ms, and then one second apart. The timed workload omitted one in three slots and held the source from 1.75 to 2.25 seconds. Request latency ends when the client observes the matched MFT output. The gate is an independently decodable clean point within two submitted pictures and 50 ms.

| Codec | Accepted and matched on the requested picture | Request to output min / p50 / max, ms |
|---|---:|---:|
| H.264 High, level 6.0 | 6 / 6 | 6.732 / 7.082 / 14.145 |
| HEVC | 6 / 6 | 5.718 / 7.068 / 14.346 |
| AV1 | 6 / 6 | 4.018 / 6.975 / 16.116 |

Each MFT read back the requested GOP. HEVC and AV1 had source schedule losses in the loaded desktop-session probe, so their timing describes the accepted requests in an irregular stream. The first H.264 run failed during setup with `0x8007000E`. The synthetic H.264 repeat in the sandbox hardware session processed all 430 deliberately eligible frames. [HEVC and AV1 probe logs](out/keys-20261205-114137) · [H.264 synthetic repeat](out/keys-20261205-120033/h264.txt)

FFmpeg independently decoded all 21 fragments from the three successful synthetic clips, using only that fragment and its initialization segment each time. This covered the six forced boundaries and the initial clean point for each codec. [AV1 and HEVC fragment checks](out/keys-20261205-114137/decode-summary.txt) · [H.264 fragment checks](out/keys-20261205-120033/decode-summary.txt)

Across the 80 live H.264 start trials, all 160 requests returned a clean point on the same submitted picture. Request-to-output latency was 6.984 ms p50, 9.159 ms p95 and 29.487 ms maximum.

Cold start timing starts at the recorder's start request. Armed starts open the WGC source ahead of the request and reuse the device and capture session. The first successful disk append contains the initialization segment. The second contains the first complete media fragment and includes `sync_data()`. The live H.264 start probe charges a 272 ms simulated audio watermark wait for that fragment, representing 250 ms audio lateness plus 22 ms lookahead.

All 80 starts completed at native size. The cold measurement includes the S4 disk-budget directory scan and device/source setup. In the armed case those operations precede the request. The armed source ran for roughly 500 ms before the request. Each row below is 20 fresh process launches. Time zero is the start request, and entries are p50 / p95 / max in ms.

| H.264 start | First captured frame | First encoded clean point | Initialization flushed | First playable media flushed |
|---|---:|---:|---:|---:|
| Cold, no countdown | 335 / 423 / 443 | 347 / 435 / 454 | 361 / 438 / 458 | 890 / 954 / 982 |
| Armed, no countdown | 93 / 110 / 120 | 108 / 124 / 135 | 114 / 144 / 149 | 654 / 683 / 691 |
| Cold, 1 s countdown | 1,008 / 1,013 / 1,013 | 1,016 / 1,020 / 1,026 | 1,023 / 1,054 / 1,121 | 1,553 / 1,591 / 1,684 |
| Armed, 1 s countdown | 1,008 / 1,013 / 1,014 | 1,015 / 1,021 / 1,021 | 1,020 / 1,032 / 1,033 | 1,552 / 1,571 / 1,577 |

All countdown trials received their first encoder input credit before expiry. The first media flush was 591 ms p95 after the scheduled countdown end on cold starts and 571 ms on armed starts. Without a countdown, both baselines met the plan's 500 ms p95 first-picture and 1.5 s p95 first-media-flush targets. These timings cover the spike with simulated audio delay. The production picker, cancellation, retargeting and actual AAC interleave were outside this start test. [Start timing distributions](out/starts-20261205-115005/summary.txt)

## Strict muxer matrix and VLC

The fresh run used the existing strict S4 box checker, FFmpeg/FFprobe `N-126390-g9fc8c785e2`, Media Foundation and VLC 3.0.24. The checker inspects fragmented and progressive MP4, codec configuration, colour, timestamp continuity, edit lists, cuts, and the valid prefix after process termination or a one-byte tear.

**All nine cells and 81 files passed across the initial run and a targeted retry.** The initial run passed 72 files. The 3440 × 1440 AV1 recovery child timed out at the 15-second start deadline. A fresh rerun of that cell passed all nine of its files with the original checker and deadline. The complete successful set occupied 53,741,929 bytes. The largest track-end difference was 20.375 ms against the 25 ms gate. Native and decoded Media Foundation picture counts matched for all 81 in the desktop session. All 15 VLC VFR checks reached EOF with decoded audio and video and zero reported demux corruption. [Initial matrix verdicts](../s4-encoder/out/mux-1796460131878/summary.txt) · [AV1 retry](../s4-encoder/out/mux-1796462444616/av1-3440-CFR/checks.txt)

## Ten-minute encoder endurance

The S4 synthetic workload drew moving bars at exactly 143 scheduled opportunities per second. The tested default candidate is quality mode 3, quality value 70, 32 Mbit/s ceiling, low latency and 8-bit NV12. The H.264 output used High profile, level 6.0, BT.709 limited range and the repository fragmented muxer. FFprobe independently counted 85,555 packets, confirmed 8-bit 4:2:0 and measured 600.000 seconds.

| Codec | Slots | Encoded | Schedule / full queue / allocator / missing output | Held fps | Total / outside sync MFT CPU, % of one core | Bytes |
|---|---:|---:|---:|---:|---:|---:|
| H.264 | 85,800 | 85,555 | 228 / 17 / 0 / 0 | 142.592 | 6.32 / 5.13 | 58,330,303 |
| AV1 | 85,800 | 83,293 | 1,967 / 540 / 0 / 0 | 138.822 | 6.95 / 5.72 | 159,675,434 |
| HEVC | 85,800 | 84,754 | 991 / 55 / 0 / 0 | 141.257 | 7.33 / 5.82 | 174,856,806 |

H.264 missed 245 of 85,800 opportunities (0.286%). The longest delivered-frame gap was 126.456 ms. Accepted samples all produced output, and the waiting queue reached four. The counters leave the cause of the longest stall unresolved. Short setup checks for the desktop probes overlapped the tail of this run. The file size is for the synthetic bars. [H.264 log](out/s4-h264-600.txt) · [FFprobe](out/s4-h264-600-ffprobe.txt)

AV1 missed 2,507 opportunities (2.922%). Its longest delivered-frame gap was 539.971 ms, with a 342.146 ms maximum wait for an MFT input credit. The waiting queue reached four. The whole-board GPU snapshot before AV1 was 9%. [AV1 log](out/endurance-20261205-120030/av1.txt)

HEVC missed 1,046 opportunities (1.219%). Its longest delivered-frame gap was 53.808 ms and its largest input-credit wait was 149.175 ms. The 1.631 s stall from S4's one-minute run did not recur. The whole-board GPU snapshot before HEVC was 27%. None of the three ten-minute runs met the zero-miss or under-5% outside-sync-MFT CPU targets. CPU percentages use process user plus kernel time over wall time, in units of one core. The outside-MFT estimate subtracts the measured calling-thread CPU inside synchronous MFT calls. It includes asynchronous driver work. [HEVC log](out/endurance-20261205-120030/hevc.txt)

FFprobe matched the AV1 and HEVC packet counts and confirmed both streams were 8-bit 4:2:0 BT.709 limited-range, with 600.000-second durations. [AV1 FFprobe](out/endurance-20261205-120030/av1.ffprobe.txt) · [HEVC FFprobe](out/endurance-20261205-120030/hevc.ffprobe.txt)

## Reproduction

In PowerShell at the repository root, build into the shared measurement target. Run the live source and start commands in the regular desktop session with the display awake. The scripts write timestamped logs under this spike's `out` directory. The existing mux harness puts its recordings under [S4 out](../s4-encoder/out).

```powershell
$env:CARGO_TARGET_DIR = Join-Path $PWD 'target/work-s0'
cargo build --manifest-path spikes/s6-record-source/Cargo.toml --release --locked --offline
cargo build --manifest-path spikes/s4-encoder/Cargo.toml --release --locked --offline
.\spikes\s6-record-source\run-desktop.ps1 -Mode full
.\spikes\s6-record-source\run-desktop.ps1 -Mode gpu-baseline
.\spikes\s6-record-source\run-desktop.ps1 -Mode reverse -Targets display,region
.\spikes\s6-record-source\run-desktop.ps1 -Mode hdr-synthetic
.\spikes\s6-record-source\run-encoder.ps1 -Mode keys
.\spikes\s6-record-source\run-encoder.ps1 -Mode starts
.\spikes\s6-record-source\run-encoder.ps1 -Mode matrix
.\spikes\s6-record-source\run-encoder.ps1 -Mode matrix -MatrixCase av1-3440-CFR
& "$env:CARGO_TARGET_DIR/release/s4-encoder.exe" record --codec h264 --fps 143 --seconds 600 --region 3440x1440 --level 60 --h264-profile high --synthetic --mux mdcap
.\spikes\s6-record-source\run-encoder.ps1 -Mode endurance
```
