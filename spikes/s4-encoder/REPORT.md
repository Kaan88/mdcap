# S4 · Hardware encoding and crash recovery

Windows 11 26H2, build 26300.9974, 4 December 2026. NVIDIA GeForce RTX 4070 Ti SUPER, driver 621.14. Other spikes were using the GPU on this PC. These are measurements of the running recorder on a shared machine.

**S4 has not passed its ten-minute gate.** AV1 and H.264 each held 143 fps with zero drops for one minute. HEVC held 137 fps over its minute and 143 fps over a shorter repeat. All three killed files independently decoded through the last complete second. The owner confirmed that Media Foundation decoded the killed AV1 and HEVC files in the normal desktop session. A three-second WGC AV1 run delivered 203 frames there. The ten-minute run remains outstanding.

## Hardware and display

| Codec | Hardware MFT returned by MFTEnumEx | Transform CLSID |
|---|---|---|
| AV1 | NVIDIA AV1 Encoder MFT | `80b80715-8c5a-420d-b346-1a9dc40a5880` |
| HEVC | NVIDIA HEVC Encoder MFT | `966f107c-8ea2-425d-b822-e4a71bef01d7` |
| H.264 | NVIDIA H.264 Encoder MFT | `60f44560-5a20-4857-bfef-d29773cb8040` |

Each enumeration used the hardware flag and a video output subtype. All three registered NV12 input. DXGI exposed two adapter entries with the same NVIDIA name and PCI device ID plus Microsoft Basic Render Driver. Only the first exposed the attached display. Its active mode was 3440 × 1440, reported as 144 Hz by GDI. DXGI listed 59.973, 99.982, 119.991 and 143.975 Hz at that size. The synthetic tests used exactly 143 scheduled slots per second. The raw activation attributes, LUIDs and complete mode list are in [list.txt](out/list.txt).

## Rate and CPU

All four runs below used the final bounded input queue and a 3440 × 1440 synthetic source. The three minute-long files also decoded end to end with NVIDIA hardware decoding in the installed FFmpeg. Their decoded counts matched the recorder exactly.

| Codec | Seconds | Asked fps | Held fps | Frames encoded | Dropped | CPU outside sync MFT / total, % of one core | MB/min |
|---|---:|---:|---:|---:|---:|---:|---:|
| [AV1](out/final-av1-60.txt) | 60 | 143 | 143.000 | 8580 | 0 | 5.44 / 6.43 | 16.63 |
| [HEVC](out/final-hevc-60.txt) | 60 | 143 | 137.000 | 8220 | 360 | 4.11 / 5.13 | 17.06 |
| [H.264](out/final-h264-60.txt) | 60 | 143 | 143.000 | 8580 | 0 | 5.47 / 6.85 | 5.94 |
| [HEVC](out/control-hevc-15.txt) | 15 | 143 | 143.000 | 2145 | 0 | 4.27 / 5.31 | 17.89 |

| Codec and seconds | Source p99 ms | VP submit p99 ms | VP GPU p99 ms | Wait for input p99 ms | MFT input / output call p99 ms | Input to output p99 ms | Mux p99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| AV1, 60 | 0.0101 | 0.0760 | 9.3955 | 1.5762 | 0.3027 / 0.0119 | 8.1679 | 0.0374 |
| HEVC, 60 | 0.0099 | 0.0612 | 7.4848 | 0.0004 | 0.3215 / 0.0126 | 7.3823 | 0.0235 |
| H.264, 60 | 0.0097 | 0.0602 | 9.0083 | 2.5625 | 0.3353 / 0.0122 | 8.4571 | 0.0458 |
| HEVC, 15 | 0.0095 | 0.0747 | 7.4283 | 0.0002 | 0.2528 / 0.0120 | 7.3904 | 0.0213 |

HEVC missed 355 synthetic deadlines and dropped five frames when its four-sample input queue filled. Its longest delivery gap was 1.631 s. Every accepted sample produced output on all three codecs. The longest MFT queue observed after input was one frame on each codec. The maximum waiting queue was one for AV1, four for HEVC and two for H.264. The HEVC repeat sustained 143 fps for 15 seconds. The minute shows a real end-to-end loss, but the counters cannot assign the 1.631 s stall to the HEVC silicon.

The AV1 and H.264 minutes met the short frame-count target. Their measured CPU outside synchronous MFT calls was 5.44% and 5.47% of one core, respectively. This instrumented recorder did not demonstrate the design's under-5% budget for either. Timings include instrumentation and contention from other spikes.

## What survived TerminateProcess

The parent waited for the child's recording clock to start and terminated it 6.35 seconds later. The child had no opportunity to finalize. The source reader requested decoded NV12 samples and read until EOF where possible. A native-sample read checked the container separately. The installed FFmpeg then decoded each untouched file on NVIDIA hardware with error checking and no frame duplication. FFmpeg was used only for independent verification.

| Codec | Killed at, s | Bytes left | MF source reader | Independent decode | Tail lost, s |
|---|---:|---:|---|---|---:|
| AV1 | 6.35042 | 1,671,902 | 858 decoded frames, 6.000 s (owner’s desktop). Sandbox verified 858 compressed samples | 858 frames, 6.000 s | 0.35042 |
| HEVC | 6.35012 | 1,793,566 | 858 decoded frames, 6.000 s (owner’s desktop). Sandbox verified 858 compressed samples | 858 frames, 6.000 s | 0.35012 |
| H.264 | 6.35042 | 593,792 | 858 decoded frames through 6.000 s | 858 frames, 6.000 s | 0.35042 |

Each killed file had an initialization segment and six complete `moof`/`mdat` pairs. The two MF files lacked the `mfra` written on normal stop. No repair was needed. In separate five-second tests, AV1 decoded to 4.000 s independently, HEVC to 4.042 s independently, and H.264 to 4.007 s with MF. A 1280 × 720 synthetic AV1 region at 60 fps also survived a kill at 3.350 s with 180 independently decoded frames through 3.000 s. These tests cover process termination on this machine. They do not establish recovery after a power cut. [Box counts](out/box-counts.txt), [AV1 MF recheck](out/verify-kill-av1.txt), [HEVC MF recheck](out/verify-kill-hevc.txt), [H.264 MF recheck](out/verify-kill-h264.txt).

**The Windows fragmented sink worked for AV1 and H.264.** Both normal minute-long files contained 60 fragments. The sink accepted a minimum fragment duration of 10,000,000 hundred-nanosecond units. Microsoft documents that this setting takes precedence over the maximum sequences per fragment. [Microsoft sink attribute documentation](https://learn.microsoft.com/en-us/windows/win32/medfound/mf-mpeg4sink-min-fragment-duration).

**HEVC needs a different mux path on this PC.** The sink rejected the NVIDIA `HEVC` output type with `0xC00D36B4`. Substituting the registered `H265` FourCC got past creation but failed for missing headers at finalize after a one-second run (211 bytes). Requesting `H265` directly from the MFT failed with the same `0xC00D4A45` during writing (83 bytes). The encoder supplied an 87-byte Annex B sequence header. The spike's small HEVC muxer extracts VPS/SPS/PPS, writes an `hvc1` sample entry, starts fragments on random-access pictures, and sends finished fragments to a disk worker for flushing. It rejects reordered frames. Its final minute contained 58 fragments spanning 60 s. With a GOP measured in frames, gaps in capture can make a fragment last longer than a second. The stock sink is therefore an unsafe assumption as a universal fallback in DESIGN.md.

The sandbox cannot see the installed Store AV1 and HEVC Video Extensions. On the normal desktop the owner ran `verify` on the same two killed files and decoded 858 frames through 6.000 s each. The sandbox MF decoder inventory exposed Microsoft H264 Video Decoder MFT and zero transforms for AV1 or HEVC. The source reader recognized both compressed types but returned `0xC00D5212` for decoded NV12, including on normally finalized files. Independent decoding and the MF native-sample counts distinguish that reader limitation from file damage. [AV1 hardware decode](out/nvdec-kill-av1.txt), [HEVC hardware decode](out/nvdec-kill-hevc.txt), [H.264 hardware decode](out/nvdec-kill-h264.txt).

## H.264 levels

At 3440 × 1440, level 5.2 accepted **107 fps** and rejected **108** and **143**. High profile, level 6.0 accepted 143 and the SPS carried `level_idc = 60`. With level 6.2, the highest accepted integer rate was **863 fps**. At 864 the driver rejected SetOutputType with `0xC00D6D76`. Automatic level selection produced the same boundary and a level 6.2 SPS at 863. These checks included actual output pictures, beyond type negotiation. [107 at level 5.2](out/boundary-107-52.txt), [108 at level 5.2](out/boundary-108-52.txt), [863 automatic](out/boundary-863-auto.txt), [864 automatic](out/boundary-864-auto.txt).

At 863 fps, the initial explicit-level probe encoded 219 frames in its one-second source window. The bounded-queue version encoded 273 in its automatic-level probe. A 143 fps setting is supported for the owner's display. The higher negotiation limit cannot serve as a throughput promise. H.264 was the smallest file in this pattern test. Equal quality settings across codecs do not establish equal visual quality.

## Desktop capture and remaining scope

Three-second WGC tests were attempted for all three codecs. `IGraphicsCaptureItemInterop::CreateForMonitor` failed before a capture session could start with `0x80070424` (“The specified service does not exist as an installed service”). Automatic approval review rejected the requested desktop-session retry because the external execution permission conflicted with the owner's no-elevation constraint. On the normal desktop, the owner recorded 203 AV1 frames over three seconds with WGC and the border request returned `Ok`. The service error was specific to the sandbox. The owner did not report per-frame capture ages or visual confirmation of the border. [AV1 attempt](out/wgc-av1.txt), [HEVC attempt](out/wgc-hevc.txt), [H.264 attempt](out/wgc-h264.txt).

The original S4 runs used 8-bit SDR, one video track, and at most 60 seconds of recording each. No HDR, audio, ten-minute run, or ordinary-MP4 rewrite was tested. No system setting or input was changed. The spike, including builds, clips and logs, used about 301 MB. The largest recording was 17.57 MB.

## What was measured

The source drew two moving bars into a BGRA render target on absolute deadlines. Each slot had a distinct position and rational timestamp. The source counted expired slots and moved on. It did not burst through overdue frames or insert duplicates. This low-detail pattern exercises full-resolution conversion and encoder throughput. Its file sizes apply to this pattern.

The D3D11 video processor converted BGRA to BT.709 studio-range NV12. A Media Foundation video sample allocator supplied DXGI textures associated with the same device manager as the encoder. The client held at most four converted samples waiting for the MFT's input requests. No raw texture was mapped or copied to a CPU buffer. The HEVC muxer reads compressed access units only. The WGC path uses a free-threaded pool, disables the cursor, requests borderless capture and zero minimum interval, and uses compositor QPC timestamps relative to the first frame. A smaller region selects the top-left pixels.

All three encoders accepted quality mode 3, quality 70, a 32,000,000 bit/s ceiling, low latency, and a 143-frame GOP. They reported those values again after streaming began. Setting the optional B-picture count to zero returned `E_INVALIDARG` on all three. The HEVC writer checked decode and presentation timestamps for reordering. The pattern did not generate enough bits to test enforcement of the ceiling under stress.

The raw logs give minimum, median, p99 and maximum per stage. Source and VP submission timings measure the caller. GPU timestamps bracket the conversion on the D3D queue and include stalls and scheduling. MFT latency runs from ProcessInput to observing its matching output, so event servicing and frame pacing contribute. The reported MFT depth counts inputs awaiting a timestamp-matched output. The GPU's private queue is opaque. Held fps divides encoded frames by the source window. `observed_wall_fps` also charges the final drain. CPU uses process kernel plus user time, divided by wall time on one core. “Outside sync MFT” subtracts measured calling-thread CPU inside ProcessInput and ProcessOutput. Asynchronous driver CPU remains in that estimate, and Windows thread accounting is quantized. The exact vendor-only CPU share cannot be isolated with these counters.

On WGC, a quiet display can yield fewer frames. The client can count dequeued frames, rate limiting and pressure drops. WGC exposes no count of compositor frames discarded before dequeue. A gap alone cannot establish a drop.

## Owner commands

Use a regular PowerShell in the spike directory. Each ten-minute synthetic run schedules 85,800 frames. Run the commands sequentially and retain the logs. The executable measures and removes an individual recording over 500 MB and stops near the 3 GB spike limit.

```powershell
Set-Location C:\Users\kaank\Desktop\screenshot-tool\spikes\s4-encoder
cargo build --release
$rec = '.\out\target\release\s4-encoder.exe'
& $rec list
& $rec record --codec av1  --fps 143 --seconds 600 --region 3440x1440 --synthetic | Tee-Object out/owner-av1.txt
& $rec record --codec hevc --fps 143 --seconds 600 --region 3440x1440 --synthetic | Tee-Object out/owner-hevc.txt
& $rec record --codec h264 --fps 143 --seconds 600 --region 3440x1440 --level 60 --synthetic | Tee-Object out/owner-h264.txt

& $rec record --codec av1 --fps 143 --seconds 8
& $rec kill-test --codec av1 --fps 143 --seconds 6.35 --synthetic
& $rec kill-test --codec hevc --fps 143 --seconds 6.35 --synthetic
& $rec kill-test --codec h264 --level 60 --fps 143 --seconds 6.35 --synthetic
```

The `READY` line identifies the recording. To repeat the Media Foundation decode check, run `& $rec verify '<filename.mp4>'` with the name of a file under `out`. A missing decoder is reported separately from the native compressed-sample count.

## Earlier runs and negotiation probes

All rows used 3440 × 1440. The early two-second and one-second runs measured setup and negotiation. The initial minute-long runs used a shorter wait for input credit. The HEVC version in that batch flushed fragments on the recorder thread and recorded a 433 ms sink stall. The final version writes and flushes HEVC fragments on a bounded disk worker. Short probe rates below are sensitive to startup and draining.

| Log | Codec | Seconds | Asked fps | Held fps | Dropped | Input to output p99 ms | MB/min |
|---|---|---:|---:|---:|---:|---:|---:|
| [boundary-107-52](out/boundary-107-52.txt) | H.264 | 1 | 107 | 107.000 | 0 | 9.8309 | 4.75 |
| [boundary-863-auto](out/boundary-863-auto.txt) | H.264 | 1 | 863 | 273.000 | 590 | 4.5798 | 16.51 |
| [probe-240](out/probe-240.txt) | H.264 | 1 | 240 | 224.000 | 16 | 8.4231 | 9.46 |
| [probe-552](out/probe-552.txt) | H.264 | 1 | 552 | 196.000 | 356 | 5.8696 | 12.67 |
| [probe-708](out/probe-708.txt) | H.264 | 1 | 708 | 234.000 | 474 | 5.2949 | 16.86 |
| [probe-786](out/probe-786.txt) | H.264 | 1 | 786 | 216.000 | 570 | 5.3988 | 11.19 |
| [probe-825](out/probe-825.txt) | H.264 | 1 | 825 | 217.000 | 608 | 5.1935 | 10.06 |
| [probe-844](out/probe-844.txt) | H.264 | 1 | 844 | 218.000 | 626 | 5.1000 | 9.77 |
| [probe-854](out/probe-854.txt) | H.264 | 1 | 854 | 213.000 | 641 | 6.0762 | 9.51 |
| [probe-859](out/probe-859.txt) | H.264 | 1 | 859 | 219.000 | 640 | 5.2078 | 9.58 |
| [probe-861](out/probe-861.txt) | H.264 | 1 | 861 | 218.000 | 643 | 5.1212 | 9.68 |
| [probe-862](out/probe-862.txt) | H.264 | 1 | 862 | 216.000 | 646 | 5.1221 | 9.34 |
| [probe-863](out/probe-863.txt) | H.264 | 1 | 863 | 219.000 | 644 | 5.1303 | 9.56 |
| [run-av1-60](out/run-av1-60.txt) | AV1 | 60 | 143 | 142.967 | 2 | 8.1052 | 16.63 |
| [run-h264-60](out/run-h264-60.txt) | H.264 | 60 | 143 | 142.833 | 10 | 8.8420 | 5.94 |
| [run-hevc-60](out/run-hevc-60.txt) | HEVC | 60 | 143 | 140.550 | 147 | 7.4064 | 17.57 |
| [smoke-av1](out/smoke-av1.txt) | AV1 | 2 | 143 | 141.500 | 3 | 7.3593 | 16.60 |
| [smoke-h264](out/smoke-h264.txt) | H.264 | 2 | 143 | 143.000 | 0 | 7.3872 | 6.00 |

Level 6.2 also rejected 1,000, 65,535 and 65,536 fps. Those and the rejected 5.2 and automatic-level cases stopped at SetOutputType with zero samples. The initial HEVC sink experiments and early kill tests are described above. The sandbox WGC attempts stopped before an output file was created.

## Muxer against the real encoder

The matrix used the NVIDIA AV1, HEVC and H.264 MFTs, D3D11 NV12 surfaces, and 48 kHz stereo AAC-LC from the Windows AAC MFT. Each codec recorded ten seconds at 3440 × 1440 / 143 fps and 1280 × 720 / 60 fps. A second 720p case omitted every third slot and put the first video frame at 137 ms. The first AAC packet was scheduled 594 audio ticks (12.375 ms) after the first picture. The generated tone used no microphone or speaker. Each case had a separate recording child terminated about 4.65 seconds after its recording clock started.

**The hand-written muxer passed all nine cases.** FFmpeg decoded both tracks in all 81 files. MF returned the expected native picture count in all 81 and decoded all 27 H.264 files. The sandbox could not see the Store decoders for the other 54 files. VLC 3.0.24 reached EOF with audio and video activity and zero reported demux corruption on all 15 variable-rate player checks. The largest measured difference between the AAC and video endpoints was 20.375 ms against the 25 ms limit.

Each case covers nine files including the source, two ordinary finishes, two cuts, the untouched killed file, its truncated copy, its ordinary finish, and the extra recovery with one byte removed. The recovered column gives picture count and playable time from the first video timestamp. The nine children were killed 4.6501–4.6505 s after recording started. All nine happened to leave whole fragments on disk. Shortening the last `mdat` by one byte lost exactly one more GOP in every case. The 81 media files together occupied 57,095,171 bytes.

| Codec and size | Slots/s, timing | Source frames | Recovered frames / duration | Frames after extra tear | Cut frames outward / inward | MF check | Result |
|---|---|---:|---:|---:|---:|---|---|
| [AV1 3440 × 1440](out/mux-1796378064986/av1-3440-CFR/checks.txt) | 143 CFR | 1430 | 572 / 4.007 s | 429 | 1144 / 572 | native | PASS |
| [HEVC 3440 × 1440](out/mux-1796378064986/hevc-3440-CFR/checks.txt) | 143 CFR | 1430 | 572 / 4.000 s | 429 | 1144 / 572 | native | PASS |
| [H.264 3440 × 1440](out/mux-1796378064986/h264-3440-CFR/checks.txt) | 143 CFR | 1430 | 572 / 4.000 s | 429 | 1144 / 572 | native + decode | PASS |
| [AV1 1280 × 720](out/mux-1796378064986/av1-1280-CFR/checks.txt) | 60 CFR | 600 | 240 / 4.000 s | 180 | 480 / 240 | native | PASS |
| [HEVC 1280 × 720](out/mux-1796378064986/hevc-1280-CFR/checks.txt) | 60 CFR | 600 | 240 / 4.000 s | 180 | 480 / 240 | native | PASS |
| [H.264 1280 × 720](out/mux-1796378064986/h264-1280-CFR/checks.txt) | 60 CFR | 600 | 240 / 4.000 s | 180 | 480 / 240 | native + decode | PASS |
| [AV1 1280 × 720](out/mux-1796378064986/av1-1280-VFR/checks.txt) | 60 VFR | 343 | 120 / 3.567 s | 60 | 283 / 103 | native | PASS |
| [HEVC 1280 × 720](out/mux-1796378064986/hevc-1280-VFR/checks.txt) | 60 VFR | 400 | 180 / 4.500 s | 120 | 340 / 120 | native | PASS |
| [H.264 1280 × 720](out/mux-1796378064986/h264-1280-VFR/checks.txt) | 60 VFR | 400 | 180 / 4.500 s | 120 | 340 / 120 | native + decode | PASS |

The VFR source offered 400 of its 600 slots. AV1 missed another 57 eligible slots during a scheduling stall. Its initial cut requests landed in adjoining GOPs. After adjusting the test to use two separated spans, the same original bytes yielded 283 frames outward and 103 inward. The encoder and muxer agreed on every submitted frame. Other work shared this GPU, so the timing measurements include contention.

| Codec, size and timing | Held fps | Eligible slots missed | p99 encoder latency / mux submission (ms) | Fragmented MB/min incl. audio |
|---|---:|---:|---:|---:|
| AV1 3440 × 1440 CFR | 143.0 | 0 | 7.411 / 0.112 | 17.65 |
| HEVC 3440 × 1440 CFR | 143.0 | 0 | 7.245 / 0.092 | 18.90 |
| H.264 3440 × 1440 CFR | 143.0 | 0 | 7.294 / 0.105 | 6.85 |
| AV1 1280 × 720 CFR | 60.0 | 0 | 17.007 / 0.121 | 3.85 |
| HEVC 1280 × 720 CFR | 60.0 | 0 | 17.023 / 0.129 | 4.24 |
| H.264 1280 × 720 CFR | 60.0 | 0 | 16.962 / 0.114 | 2.37 |
| AV1 1280 × 720 VFR | 34.3 | 57 | 33.735 / 0.144 | 2.08 |
| HEVC 1280 × 720 VFR | 40.0 | 0 | 33.628 / 0.126 | 2.51 |
| H.264 1280 × 720 VFR | 40.0 | 0 | 33.635 / 0.108 | 1.90 |

The capture log includes the original cut-range assertion. The final validation log rechecks those same recordings against the adjusted test. Each per-case link above contains the per-file counts, stream times, A/V difference and MF result. [Recording log](out/mux-nine.txt) · [Final validation](out/mux-nine-final.txt) · [Case verdicts](out/mux-1796378064986/summary.txt)

**Reading the checks.** The two normal finishes use the live writer index and the index rebuilt from the recording. They must produce byte-identical files with the index in front. Recovery scans the actual killed bytes, applies the scanner's truncation offset to a copy and finishes the retained movie. The recorder selects the crate with `record --mux mdcap` and flushes each completed fragment on its disk worker. A further test removes one byte from its last real `mdat` and requires the scanner to drop exactly that fragment. The default cut ranges are [0.25, 3.47) and [6.43, 9.67) seconds. When a scheduling stall puts those ranges in adjoining GOPs, the test places the endpoints inside the observed GOPs so both directions still retain two separate spans. Each case saves its requested ranges. The test independently computes the expected kept frames from the encoder's key flags.

The installed FFmpeg/FFprobe build was `N-126390-g9fc8c785e2`. FFprobe compared every video packet's PTS, DTS, duration and key flag with the encoder journal to within one 90 kHz tick. Its decoded-frame pass checked the frame count, presentation timestamps and key flags. It also checked AAC packet PTS/DTS on the 48 kHz timeline and the audio start and end relative to video. SHA-256 comparisons covered both video and AAC payloads across cuts, recovery and finish. FFmpeg fully decoded both tracks with `-v error -xerror -err_detect explode` and NVIDIA video decoding. The MF source reader counted native video samples on every file and checked decoded counts where a decoder was visible. The headless VLC check used dummy video and audio outputs and required EOF, positive audio and video decode counters and zero demux corruption.

### Encoder timestamp probe

On the same NVIDIA adapter, four configurations (AV1, HEVC, H.264 Main and H.264 High) each encoded 120 offered frames at 720p with irregular timing. The probe moved the two controls before output negotiation, between output and input negotiation, and after input negotiation. A fourth run for each configuration disabled low latency before negotiation. All 1,920 output samples carried an explicit DTS equal to PTS. Output PTS increased in delivery order and every input timestamp appeared once. FFprobe independently found equal packet timestamps and reported `has_b_frames=0` in all 16 files.

At every stage and profile, NVIDIA returned `E_NOTIMPL` for the B-picture support, mutability, range and value queries. It rejected `SetValue(0)` with `E_INVALIDARG`. Setting low latency before `SetOutputType` read back enabled through negotiation. Applying it later returned success with a disabled readback. The control runs with low latency disabled also produced equal PTS and DTS. These measurements verify the setting's readback and the tested output order independently. The muxer guards against reordering by refusing reordered input. Microsoft's low-latency contract allows B slices when they introduce no reordering. [Low-latency codec property](https://learn.microsoft.com/en-us/windows/win32/medfound/codecapi-avlowlatencymode)

Repeat the probe on the S4 build with `record --mux mdcap --synthetic --variable --codec h264 --h264-profile main --fps 60 --seconds 3 --region 1280x720 --probe-controls before-output`. The stage also takes `after-output` or `after-input`. Use `--low-latency off` for the control run. The file matrix now requires explicit DTS and compares raw PTS and DTS before timescale conversion.

All video was 8-bit 4:2:0, BT.709 limited range. FFprobe reported AV1 Main with level indices 14 and 9, HEVC Main with level values 156 and 120, and H.264 High with levels 60 and 32, respectively. Every measured `av1C` matched the NVIDIA sequence header. The `hvc1` and `avc1` entries carried complete parameter sets outside the samples. The box checks covered `ftyp` brands, `nclx`, `tfdt` continuity on both tracks, edit lists, the absence of `sidx` and `mfra`, and `moov` before `mdat` on finish. [Verification notes by box and codec](../../crates/mdcap-mux/NOTES.md)

### Defects and regression tests

- **AAC moved on finish.** The fragmented file placed audio at sample 594. The original ordinary file placed it at sample 576. The old 1 kHz movie clock rounded the empty edit to whole milliseconds. Using the recorder's 10 MHz clock preserves that edit on finish, recovery and cuts.
- **A delayed first picture lost its place on the movie timeline.** The writer always anchored zero to its first video DTS. Added `FragmentWriter::new_at` for callers with a recording-clock origin. The variable-rate cases now retain first video PTS 0.137000 s and first AAC PTS 0.149375 s through finish and recovery. The original constructor still provides first-frame-relative timing.
- **Finishing could move a picture with a positive composition offset.** A real H.264 IDR with controlled timestamps started at PTS 9000, DTS 0 in the fragmented file. Its ordinary copy started at PTS 0, DTS −9000. The rewrite also used the first composition offset as the edit's media start, shifting both timestamps backward. Finish now preserves the clock and computes the track's end from presentation times. FFprobe checked all three packet pairs before and after finish. The hardware itself emitted equal PTS and DTS in the low-latency runs.
- **AV1 could signal a nonconformant sync sample or composition offset.** The writer accepted later clean points missing the preceding sequence OBU, and it allowed fragment offsets or ordinary `ctts` for AV1. It now rejects these inputs and filters discouraged redundant frame headers along with padding and delimiters. The adapter can supply the MF sequence header when needed. Real NVIDIA clean points carried it in band. Tests remove the sequence header from a real key unit and supply controlled invalid offsets. [AV1 sample format](https://aomediacodec.github.io/av1-isobmff/#av1sampleformat)

The original matrix used six elementary-stream fixtures totaling 1,131 bytes. The muxer now has on-grid and off-grid MP4 golden pairs from committed HEAD. The no-drain review passed all 97 muxer tests, including four FFprobe tests run explicitly. The default workspace run passed 665 tests, including 93 muxer tests. Both standalone S4 tests passed. Clippy passed with `-D warnings` for the workspace and standalone S4 crate. [Fixtures](../../crates/mdcap-mux/tests/fixtures) · [Original test log](out/mux-crate-test.txt) · [Original Clippy log](out/mux-clippy.txt)

The review rerun also hit a kill partway through a trace row. The checker reads whole newline-terminated rows from killed traces and still rejects malformed rows in the retained prefix. The regression `killed_trace_ignores_only_the_unterminated_final_row` covers that distinction.

The pause-boundary review reran the hardware matrix. All nine cases and 81 files passed, including all 15 VLC checks. Media Foundation returned native samples for all three codecs and decoded H.264. The AV1 and HEVC Media Foundation decoders were unavailable in this run. [Case verdicts](out/mux-1796449631776/summary.txt)

The no-drain review reran the matrix with the updated box checker. All nine cases, 81 file checks and 15 VLC checks passed. [Case verdicts](out/mux-1796450690468/summary.txt)

### Pause boundary and AAC drain probes

Four raw 3.2 s H.264 files exercised pause and resume or stop while paused, each with and without AAC. FFprobe read 59 pictures in the resumed files and 40 in the stop files. FFmpeg decoded each raw file to EOF. Media Foundation decoded those same picture counts and 153,600 samples per channel in the audio cases. VLC 3 reached EOF with decoded video and no demux corruption in all four, and decoded audio in both audio cases. Two preliminary 0.597 s stop files reached VLC EOF before its polled statistics registered decoded samples. FFprobe, FFmpeg, and Media Foundation passed those short files.

The measurement-only `aac-pause-probe DIR` feeds generated stereo 48 kHz PCM to the Windows AAC-LC MFT and saves ADTS for independent decoding. The drain cases restart the same transform at the unpadded input end, so any padding shows in the packet clock comparison. FFmpeg decoded the joined packets to PCM. Quiet below 1,000/32,768 RMS was measured in 1 ms windows.

| Pause input | Encoder timestamps | Decoded result |
|---|---|---|
| 12 whole AAC blocks | Drain produced two queued packets. End and resume PTS both landed at 256.000 ms. | 12,288 samples per channel on each side. Quiet around the splice measured about 10 ms, from 256 to 266 ms. |
| 12 blocks plus 512 samples | Drain produced three packets and padded the tail from 266.667 to 277.333 ms. The resume PTS was 10.667 ms before that drained end. | 512 extra samples per channel before restart. Quiet around the concatenated splice measured about 20 ms, from 267 to 287 ms. |
| No drain at the tone switch | Continuous packet clock through the seam. | Decoded PCM matched the uninterrupted control sample for sample. |

For the no-drain measurement, the same 997 Hz to 2,503 Hz tone switch was encoded with a 250 ms wall-clock pause in PCM submission and with uninterrupted submission. Both kept the active-time timestamps contiguous and drained at stop. Cross-correlation of three 1,024-sample windows starting 512 samples before, at, and 512 samples after resume peaked at zero lag with coefficient 1.000000 in each window. The maximum 1 ms RMS difference within ±10 ms of the splice was 0.000 dB. The pause caused no added delay or fade relative to the uninterrupted encode.

At the no-drain checkpoint, two packets covering 42.667 ms of pre-pause sound were still in the encoder. The first buffered packet was emitted after one resumed PCM block. The first packet stamped at the resume point had zero PTS offset and became available after 3,072 resumed samples, or 64 ms at 48 kHz. The same 64 ms input requirement was measured for the first packet after a drain and restart. The probe does not change the recorder's AAC behavior.

The original S4 ten-minute performance gate remains open. This muxer test used short SDR files. HDR playback, an actual reordered hardware GOP, Windows Media Player / Films & TV, browser playback, hour-long A/V sync and a physical file over 4 GiB remain unverified. The owner's successful AV1/HEVC MF decode described above used the earlier spike files. Running the command below on the normal desktop also tests those decoders on the hand-written muxer's files.

From the project root, this one PowerShell command runs the crate tests (including FFprobe), Clippy, the release build and the hardware matrix. The summary and per-file evidence go under the printed `spikes/s4-encoder/out/mux-*` directory. Any failed check returns a nonzero status.

```powershell
.\spikes\s4-encoder\rerun.ps1
```
