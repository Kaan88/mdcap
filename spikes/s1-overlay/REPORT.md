# S1 · Frozen overlay without activation

**Verdict. Cold capture fails S1's latency target on this PC.** Keeping the D3D11 device and desktop duplication open met both timing budgets, but all measured warm frames were flagged as containing masked content. The foreground HWND stayed unchanged in every interactive sample. Acrylic, menus and real hotkey delivery still need a human check.

## What the spike does

Run `cargo build --release` in this directory, then run `target\release\s1-overlay.exe`. `Ctrl+Alt+F9` freezes the desktop. Drag a rectangle, press `F` to select the display under the pointer, or press `F` again for all displays. `Tab` switches between the frozen image and a transparent selection frame over the live desktop. `Enter` writes the selection to `out\` and closes. `Esc` closes. Add `--warm` to keep the device, duplication and most recent snapshot between captures. `--selftest 3` runs three cold samples, one warm seed and three warm samples, with automatic closes.

Cold idle waits in `GetMessageW` with the global capture hotkey and no application-owned GPU objects. The hotkey opens one D3D11 device per adapter with attached displays and duplicates each output. A D3D11 event query confirms the texture copies completed before any overlay HWND is created. Each display gets a topmost, non-activating tool window with capture exclusion, a DirectComposition flip swap chain, and a GPU shader for dimming and the bright selection. The four selection keys are registered while the overlay is up. The program samples the foreground HWND before capture, after the first DWM flush and after close. The window procedure also counts activation and focus messages.

## Measurements on this PC

The final `--selftest 3` ran on `WinSta0\Default` as the normal user. DXGI enumerated one HDR output at 3440×1440, origin (0,0), with an FP16 desktop texture. Each overlay was up for 295.74–315.46 ms. The tool posted the capture hotkey message to its own thread and closed with its own timer. Other spikes and normal desktop activity were concurrent, so these timings are noisy.

Times are QPC milliseconds, min / median / max. The warm seed is excluded. “Visible” is the return from `DwmFlush` after the first present, composition commit and show. It is a compositor timing proxy.

| Step | Cold, n=3 | Warm, n=3 |
| --- | ---: | ---: |
| Hotkey → pixels held | 123.53 / 127.76 / 184.42 | 0.24 / 0.30 / 0.36 |
| Hotkey → visible | 133.60 / 140.49 / 205.15 | 6.65 / 7.29 / 13.42 |
| DXGI enumeration | 0.45 / 0.45 / 12.69 | 0.00 / 0.00 / 0.00 |
| D3D11 device | 119.24 / 121.55 / 155.87 | 0.00 / 0.00 / 0.00 |
| Duplication creation | 0.24 / 0.27 / 0.36 | 0.00 / 0.00 / 0.00 |
| AcquireNextFrame | 2.32 / 4.20 / 14.15 | 0.04 / 0.04 / 0.04 |
| GPU copy and frame release | 1.29 / 1.29 / 1.36 | 0.24 / 0.27 / 0.38 |
| Window and GPU setup | 3.97 / 4.07 / 12.04 | 3.43 / 3.57 / 3.77 |
| First present and DwmFlush | 6.07 / 8.65 / 8.67 | 2.90 / 3.29 / 9.35 |

The first interactive `--selftest 3`, before explicit composition detach and the warm timestamp check, showed the same result. Cold pixels and visible were **133.67 / 135.20 / 188.69** and **140.90 / 147.63 / 209.13 ms**. Warm was **0.24 / 0.26 / 0.34** and **7.97 / 8.23 / 10.86 ms**. All six warm frames across those two runs reported `ProtectedContentMaskedOut`.

| Final-run process private memory | Bytes | MiB |
| --- | ---: | ---: |
| Cold idle before first hotkey | 1,417,216 | 1.35 |
| Cold idle after first close | 121,344,000 | 115.72 |
| Cold idle after second close | 162,373,632 | 154.85 |
| Cold idle after third and last close | 202,715,136 | 193.32 |
| Warm idle after last close | 286,273,536 | 273.01 |
| After explicit release of warm state | 245,751,808 | 234.37 |

Cold close destroys the windows, detaches composition, clears and flushes the contexts, and drops the application-owned capture resources. Private bytes still grew by about 39 MiB per additional cold close in this run. The samples do not identify the allocation owner or show whether the memory eventually returns. The post-capture 10 MB idle budget failed.

## What passed and what remains open

- **Latency.** Cold met neither 30 ms to pixels nor 60 ms to visible in any sample. Device creation alone took 119–156 ms in the final run. Warm met both limits in every sample, with the masking caveat below. The cold result contradicts the design's assumption that opening the device on the hotkey can feel instant on this PC. Precreating overlay windows alone would leave the measured device cost.
- **Activation.** All 14 interactive overlays, including both warm seeds, preserved the sampled foreground HWND and logged zero overlay activation/focus messages. This supports the no-activation path. It leaves acrylic, menu state and actual input delivery open.
- **First image.** The code tries `AcquireNextFrame(0)`, then waits up to a shared 40 ms acquire deadline when it needs an initial image. It skips pointer-only updates when it lacks a usable snapshot. On timeout with no usable frame it reports the failure. It doesn't move the pointer or alter the desktop to provoke a frame. No zero-wait timeout was logged in the final run. The cold images had desktop update timestamps 122–183 ms after the hotkey message. The test did not hold a known static desktop indefinitely, so it does not establish instantaneous delivery on an unchanged desktop. [Microsoft's AcquireNextFrame documentation](https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_2/nf-dxgi1_2-idxgioutputduplication-acquirenextframe)
- **Warm image fidelity.** The final warm images had DXGI desktop timestamps 22–189 ms before the hotkey and after the previous overlay started hiding. They all carried the masking flag. The cold frames and warm seed did not. `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` succeeded, but the flag doesn't identify the masked pixels. These samples cannot establish that the warm image shows the whole desktop faithfully. [DXGI frame metadata](https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_2/ns-dxgi1_2-dxgi_outdupl_frame_info)
- **Secure desktop.** The sandboxed `--selftest 1` hit `E_ACCESSDENIED` on all three duplication attempts and logged a null foreground HWND. The normal interactive run succeeded. This exercises access-denied handling on an inaccessible desktop. No UAC prompt or lock-screen test was run. The spike reports denial and tears down. It does not implement the design's separate GDI fallback. [Microsoft's DuplicateOutput1 documentation](https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_5/nf-dxgi1_5-idxgioutput5-duplicateoutput1)
- **HDR and geometry.** `DuplicateOutput1` returned `R16G16B16A16_FLOAT` and the overlay used an FP16 scRGB swap chain on the actual HDR output. HDR PNG export clamps linear channels to SDR range and encodes sRGB. Colour fidelity belongs to S2. Per-monitor-v2 DPI awareness, signed physical coordinates and rotation mapping are implemented. One landscape display was available, so mixed DPI, rotation and negative origins were not exercised.

## Manual checks for the S1 row

- [ ] With the toolkit frost example active, use `Ctrl+Alt+F9`, drag, then close. Verify acrylic stays drawn throughout.
- [ ] Repeat with the frost example's menu open. Check that the frozen image includes it, that dragging works, and that the real menu is still open on close.
- [ ] With a normal window and then an already elevated window in front, test Esc, Enter, F and Tab. Verify that each goes to the overlay only while it is open and that focus stays with the underlying program.
- [ ] Open the PNG saved by Enter and compare it with the frozen selection. Repeat with `--warm` over a known picture to check for masked regions.

The release build succeeded without compiler warnings. I ran three selftest invocations in total, one sandboxed and two interactive. I also decoded a synthetic 401×90 PNG written by the spike and compared all 36,090 pixels using Windows System.Drawing. I did not send keyboard or mouse input, change system settings, request Windows administrator elevation, save the user's desktop during selftest, or perform the manual checks above.

## Round two

Measurements use the same normal Windows desktop and 3440×1440 HDR output. Timings start at receipt of the capture hotkey message and end at the first `DwmFlush` after showing the overlay. Child timings use that same start counter from the resident process. The desktop was in normal use and other spikes shared the GPU. The largest cold device-creation outlier was 309 ms. Sample counts are ten per cold-memory pass, three per warm, GDI and child timing path, two device creations per variant, and one 60-second interval per idle CPU state. The automated overlays were hidden after about 170–305 ms. The colour and masking fixtures used short-lived, non-activating windows. No input was sent and no settings or registry values were changed.

### 1. What stays allocated after close

| Checkpoint | Original private MiB | Original working set MiB | With DXGI Trim private MiB | With DXGI Trim working set MiB |
| --- | ---: | ---: | ---: | ---: |
| Before first hotkey | 1.38 | 8.29 | 1.43 | 7.82 |
| Immediately after first close | 115.54 | 26.00 | 76.16 | 25.32 |
| 5 s after first close | 76.80 | 26.02 | 74.62 | 25.34 |
| 30 s after first close | 65.15 | 25.13 | 65.59 | 24.59 |
| Then `EmptyWorkingSet` | 65.15 | 0.07 | 65.59 | 0.07 |
| Immediately after tenth close | 313.13 | 17.93 | 78.52 | 15.91 |
| `EmptyWorkingSet` after tenth close | 313.13 | 0.07 | 78.52 | 0.07 |
| 30 s after tenth close and trim | — | — | 67.17 | 2.37 |

| Fresh-process isolation, three cycles unless noted | Private MiB immediately after last release | 38.69 MiB private regions | 51.16 MiB private regions |
| --- | ---: | ---: | ---: |
| D3D11 device | 20.58 | 0 | 0 |
| Device and duplication, no frame acquired | 20.54 | 0 | 0 |
| Acquire and release duplication frame, no texture copy | 20.20 | 0 | 0 |
| Copy into shader-readable FP16 texture and wait on GPU fence | 98.34 | 2 | 0 |
| Same copy with `IDXGIDevice3::Trim` before device release | 19.79 | 0 | 0 |
| Standalone composition swap chain, no HWND or composition target | 20.55 | 0 | 0 |
| Hidden HWND, no capture affinity, swap chain or composition target | 75.32 | 0 | 1 |
| Hidden 1×1 GDI window with tiny DIB, no D3D device or desktop copy | 55.98 | 0 | 1 |
| Original full cold path, ten cycles | 313.13 | 6 | 1 |
| Full cold path with DXGI Trim, ten cycles | 78.52 | 0 | 1 |

The 40,566,784-byte regions first appeared after copying the FP16 texture. There was no CPU readback, HWND, swap chain or composition surface in that probe. The snapshot and duplication had been dropped and the context had been cleared and flushed. Trimming the DXGI device after those releases removed the regions. This isolates the growth to retained graphics allocations associated with the copy. The measurements cannot name the NVIDIA or runtime allocator or prove that it was a system-memory shadow. The cold path now calls `IDXGIDevice3::Trim` after destroying the overlays and dropping its own capture objects. `EmptyWorkingSet` was a separate test that removed resident pages without reducing private commit. [DXGI Trim](https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_3/nf-dxgi1_3-idxgidevice3-trim), [Working set information](https://learn.microsoft.com/en-us/windows/win32/psapi/working-set-information)

The separate 53,641,216-byte private region appeared on the first hidden window even with a 1×1 GDI DIB and no D3D device. It persisted after destroying the window, and remained after ten full cold captures with DXGI Trim. The process also loaded system DLLs and existing NVIDIA and RivaTuner overlay modules. This test cannot attribute the remaining region to one of those modules. The **settled device-only cost was 7,393,280 bytes (7.05 MiB) above baseline** after two create/release cycles and 30 seconds. The **settled full-capture cost was 68,935,680 bytes (65.74 MiB) above baseline** after ten trimmed closes and 30 seconds. This establishes a plateau through the observed interval. It does not establish lifetime residency.

**Module list before and after.** Before the original first hotkey, the loaded DLLs were `Microsoft.Internal.WarpPal.dll`, `UMPDC.dll`, `VCRUNTIME140.dll`, `apphelp.dll`, `d3d11.dll`, `dcomp.dll`, `dwmapi.dll`, `dxgi.dll`, `kernel.appcore.dll`, `ntdll.dll`, `powrprof.dll`, `GDI32.dll`, `IMM32.DLL`, `KERNEL32.DLL`, `KERNELBASE.dll`, `RPCRT4.dll`, `combase.dll`, `gdi32full.dll`, `msvcp_win.dll`, `msvcrt.dll`, `oleaut32.dll`, `psapi.dll`, `ucrtbase.dll`, `user32.dll`, and `win32u.dll`. All remained at the 30-second post-close sample. That sample also contained `RTSSHooks64.dll`, `CRYPTSP.dll`, `VERSION.dll`, `WINMM.dll`, `bcrypt.dll`, `cfgmgr32.dll`, `cryptbase.dll`, `cryptnet.dll`, `devobj.dll`, `directxdatabasehelper.dll`, `drvstore.dll`, `dxcore.dll`, `msasn1.dll`, `ntmarta.dll`, `nvapi64.dll`, `profapi.dll`, `windows.storage.dll`, `wldp.dll`, `ADVAPI32.dll`, `CRYPT32.dll`, `nvppex.dll`, `MSCTF.dll`, `SHCORE.dll`, `SHELL32.dll`, `Setupapi.dll`, `bcryptPrimitives.dll`, `imagehlp.dll`, `ole32.dll`, `sechost.dll`, `shlwapi.dll`, `wintrust.dll`, `nvapi64_impl.dll`, `nvspcap64.dll`, `rsaenh.dll`, and `uxtheme.dll`. `nvwgf2umx.dll` and `nvldumdx.dll` appeared in the live-device list and were absent at the original 30-second post-close sample. The full paths are in `target/r2-memory.log` and `target/r2-device-11_0.log`.

### 2. Idle states

| State | At 30 s before first capture, private / working set MiB | At 30 s after captures, private / working set MiB | Own CPU in first 60 s, ms | Hotkey → visible min / median / max, ms |
| --- | ---: | ---: | ---: | ---: |
| Nothing held, cold with Trim | 1.28 / 8.27 | 67.17 / 2.37 | 0.00 | 139.27 / 149.45 / 404.85 |
| Device only | 53.55 / 37.44 | 153.65 / 47.54 | 15.63 | 12.88 / 19.73 / 31.73 |
| Device and open duplication | 54.29 / 37.54 | 154.57 / 47.93 | 31.25 | 12.03 / 12.98 / 22.08 |
| Device, open duplication, hidden overlay and swap chain | 109.92 / 41.76 | 153.10 / 47.27 | 31.25 | 8.34 / 10.11 / 16.06 |

All three warm states released their snapshot after close. The device-only state also released duplication. The last state kept the window and its swap-chain buffers. The cold baseline CPU and 30-second pre-capture memory are from the original run, when the idle process held no capture resources. The final cold timing and memory are from the Trim pass. Earlier cold timing without Trim was 139.11 / 148.21 / 190.13 ms. Trim runs at teardown. The 60-second CPU measurement includes a single memory sample at 30 seconds and has roughly 15.6 ms accounting steps. Those small nonzero values do not isolate runtime threads from measurement overhead.

| 60-second DWM comparison, same desktop and PID 2136 | DWM CPU ms |
| --- | ---: |
| No device or duplication | 7,234.38 |
| Device and open duplication, no frame acquired | 6,828.13 |

`OpenProcess` for `GetProcessTimes` on `dwm.exe` returned access denied. The comparison used PDH's raw `% Processor Time` counter and checked the instance PID at both endpoints. There was no observed CPU increase in this pair. The comparison cannot separate duplication work from normal desktop activity, and it measures CPU rather than GPU work. DXGI can copy changing desktop pixels into an open duplication surface even while the client is idle. [Microsoft's ReleaseFrame documentation](https://learn.microsoft.com/en-us/windows/desktop/api/DXGI1_2/nf-dxgi1_2-idxgioutputduplication-releaseframe)

### 3. Device creation

All trials used the explicit display adapter, `D3D_DRIVER_TYPE_UNKNOWN` and BGRA support. Each passed exactly one feature level and used no debug or video-support flags. The second creation followed release of the first device and a 250 ms pause.

| Fresh-process variant | First creation ms | Second creation ms | Note |
| --- | ---: | ---: | --- |
| 11_0, BGRA | 168.22 | 138.06 | Device-only process settled to 8.51 MiB private from 1.46 MiB |
| 11_1, BGRA | 149.54 | 125.89 | Both calls succeeded |
| 11_0, BGRA + `PREVENT_INTERNAL_THREADING_OPTIMIZATIONS` | 162.63 | 135.67 | Both calls succeeded |
| 11_0, BGRA, preload `nvwgf2umx.dll` | 137.49 | 69.85 | DLL load took 16.11 ms. With no device, private was 28.41 MiB and working set 15.33 MiB |

Loading the UMD alone added 28,270,592 private bytes (26.96 MiB). Keeping it loaded made re-creation faster in this trial, but even the 69.85 ms creation exceeded the entire 60 ms budget. Each variant is one fresh-process pair and the spread includes shared GPU and system activity.

### 4. Whole-desktop GDI

`BitBlt(SRCCOPY | CAPTUREBLT)` copies the virtual screen into a top-down DIB section. A second DIB contains the CPU-dimmed view and the original pixels in the selection. I tested `WM_PAINT` with `BitBlt` and `UpdateLayeredWindow`. Both full-desktop benchmark windows used capture exclusion and neither took foreground activation. These processes created no D3D device.

| Presentation | Hotkey → pixels min / median / max, ms | Hotkey → visible min / median / max, ms | Private MiB before / last close / after `EmptyWorkingSet` |
| --- | ---: | ---: | ---: |
| Plain painted popup | 35.20 / 39.04 / 41.15 | 49.96 / 57.34 / 71.53 | 1.38 / 55.97 / 55.93 |
| Layered popup | 25.07 / 35.50 / 44.68 | 52.85 / 61.20 / 99.44 | 1.43 / 56.00 / 56.00 |

The painted process was still at 55.93 MiB private and 0.45 MiB working set after 30 seconds following `EmptyWorkingSet`. It used 0.00 ms CPU over that 60-second idle interval. Layered idle CPU was not separately timed. The full-screen timings include the dim pass. Colour testing used the undimmed replay of the same fixed 256×144 SDR content on the HDR display. A marker outside the comparison region verified that duplication saw the replay. Only the test fixture and its replay were deliberately capture-visible.

| Same static SDR region | Exact RGB pixels | Exact channels | Largest absolute channel difference |
| --- | ---: | ---: | ---: |
| Raw GDI bytes vs spike's FP16-to-sRGB8 export conversion | 1,536 / 36,864 | 14,208 / 110,592 | 97 / 255 |
| Plain GDI replay through DWM, captured FP16 vs live FP16 | 36,864 / 36,864 | 110,592 / 110,592 | 0 scRGB |
| Layered GDI replay through DWM, captured FP16 vs live FP16 | 36,864 / 36,864 | 110,592 / 110,592 | 0 scRGB |

The GDI file bytes and the spike's simple scRGB-to-SDR export diverged. DWM applied the display's SDR mapping to the replay and reproduced this card bit-for-bit in the FP16 capture. The fixture used SDR inputs throughout.

### 5. Child process

The resident takes the global hotkey and starts `s1-overlay.exe --child` without a console window. The child owns the overlay and exits after close. The hybrid paints its GDI snapshot first and creates the graphics device and duplication on a worker. The visible selection stays on that GDI frame. The later device setup cannot recover the original HDR pixels at the hotkey.

| Child route | Hotkey → visible min / median / max, ms | Resident private bytes before / after three children | Device and duplication ready, ms from hotkey |
| --- | ---: | ---: | ---: |
| Cold D3D | 209.79 / 217.56 / 244.15 | 1,499,136 / 1,515,520 | Included before first present |
| GDI first, D3D behind | 63.23 / 73.28 / 76.24 | 1,490,944 / 1,511,424 | 246.98 / 265.26 / 270.15 |

The resident changed by 16 KiB or 20 KiB after the first child and stayed flat through the next two. The D3D resident settled to 1,404,928 private bytes after 30 seconds and used 0.00 ms CPU over 60 seconds after the children exited. A separate 60-second trial of the shared resident with only its hotkey registered used 0.00 ms CPU and had 1,388,544 private bytes at 30 seconds. The hybrid timing run measured resident memory immediately after the children exited. One early child launch collided with the GDI benchmark's registered hotkey. The table uses the successful sequential retry.

### 6. Warm masking flag

I held a verified SDR card still and left the same duplication open while the capture-excluded DComp overlay was shown. I hid and destroyed the overlay, flushed DWM, then acquired from that duplication. I changed a corner marker outside the comparison region to produce the next desktop update. The baseline and fresh-duplication controls reported no protected content on the test desktop.

| Frame | `ProtectedContentMaskedOut` | Bit-exact FP16 pixels vs baseline | Maximum scRGB channel difference |
| --- | --- | ---: | ---: |
| Before the excluded overlay | False | 36,864 / 36,864 | 0 |
| First acquisition after overlay destruction and DWM flush | True | 36,864 / 36,864 | 0 |
| After an update outside the static region | False | 36,864 / 36,864 | 0 |
| Second update outside the static region | False | 36,864 / 36,864 | 0 |
| Fresh duplication after close | False | 36,864 / 36,864 | 0 |

The controlled replay supports the accumulated-update explanation. The first post-close frame retained the flag even with a desktop timestamp after hide, and the next desktop update cleared it on the same duplication. An early fixture without a verified card marker was discarded. A marker-verified repeat confirmed the converted result, and the final repeat added the FP16 comparison above. The pixel comparison covers the static card.

The release build passed without compiler warnings. The `--r2-memory`, `--r2-memory-fixed`, `--r2-state`, `--r2-device`, `--r2-isolate`, `--r2-dwm`, `--r2-gdi`, `--r2-colour`, `--r2-mask`, `--r2-child-bench` and `--r2-child-idle` modes produced the logs in `target/`. `--gdi [paint|layered]` and `--resident-child [d3d|hybrid]` expose the two interactive paths. The round-one manual frost, menu and elevated-window checks remain open.

### Candidate designs

Memory is private MiB. “After” is the 30-second sample where available. The hybrid after value is immediate. CPU is process CPU time in one 60-second idle interval, measured on the resident for child routes. The hybrid uses the separate sample of the shared resident.

| Candidate | Median visible ms | Idle private before | Idle private after | Idle CPU ms / 60 s | Trade-off or open result |
| --- | ---: | ---: | ---: | ---: | --- |
| Cold D3D with Trim | 149.45 | 1.28 | 67.17 | 0.00 | FP16. Misses both latency targets and exceeds post-capture idle memory budget |
| Warm device only | 19.73 | 53.55 | 153.65 | 15.63 | FP16. Keeps device and driver allocations idle |
| Warm device and duplication | 12.98 | 54.29 | 154.57 | 31.25 | FP16. First acquisition after an overlay can carry its accumulated mask flag |
| Warm device, duplication and hidden windows | 10.11 | 109.92 | 153.10 | 31.25 | FP16. Same flag caveat and the highest pre-capture idle memory |
| GDI-first, painted popup only | 57.34 | 1.38 | 55.93 | 0.00 | SDR only. Live toggle unavailable. Slowest sample exceeded 60 ms |
| Cold D3D child | 217.56 | 1.43 | 1.34 | 0.00 | FP16. Process start adds latency. Child releases its memory on exit |
| GDI-first child with D3D behind | 73.28 | 1.42 | 1.44 | 0.00 | SDR frozen frame. D3D becomes ready later. Live toggle unavailable |

## Round three

The tests ran on the same 3440×1440 HDR desktop with shared GPU activity. Capture overlays were non-activating and stayed up for about 100 ms in the timing trials. The longest HDR fixture stayed up for 434 ms. No synthetic input, elevation, display setting changes, or registry changes were used. `cargo build --release` completed without compiler warnings. The round-three logs are in `target/r3-*.log`.

### 1. Standby child

The child starts with a message queue and blocks on an anonymous pipe. It creates no window, D3D device, bitmap or DC before it receives the QPC stamp. A named event announces readiness. The resident waits for child exit, then starts a replacement. A hotkey processed before a child is ready closes the unclaimed pipe and starts a capture child directly. The ten standby samples used separate capture children. The three fallback samples delivered a thread hotkey before the replacement was ready. No keyboard or mouse injection was involved.

| Path | n | Hotkey → pixels min / median / max, ms | Hotkey → visible min / median / max, ms |
| --- | ---: | ---: | ---: |
| Ready standby, DIB and constant-alpha plane | 10 | 21.92 / 29.34 / 32.07 | 43.75 / 53.89 / 59.61 |
| Plain start in the replacement gap | 3 | 44.64 / 48.76 / 48.92 | 64.85 / 66.39 / 72.31 |

| Windowless standby trial | Private bytes after 30 s | Working set bytes after 30 s | CPU ms in 60 s |
| --- | ---: | ---: | ---: |
| Resident | 1,601,536 | 9,510,912 | 0.00 |
| Standby child | 1,597,440 | 9,261,056 | 0.00 |

From old child exit to replacement ready took **17.92 / 20.75 / 29.65 ms**. The gap starts when the child process exits. The overlay is already gone at that point. These timing samples isolate the GDI path and process handoff. They skip the later D3D worker, whose setup and failed acquisitions were measured separately below. The separate lean executable also successfully dispatched one standby capture and one forced fallback while owning the tray icon. That integration smoke test took 48.99 ms and 70.32 ms to visible, respectively.

### 2. Faster GDI presentation

Each variant was screened three times. The constant-alpha plane configuration was then timed ten times. It uses a capture-first DIB with `CAPTUREBLT`, a plain painted popup and a second, click-through black layered window with constant alpha. `DeferWindowPos` shows the two windows in one batch. Cutting the selection hole changes the layered window's region. No full-screen CPU dim pass runs before the first frame. Windows are shown only after the frame is held, including in the hidden-first variants.

| Screen, n=3 per variant | Pixels median ms | Visible median ms | Visible max ms |
| --- | ---: | ---: | ---: |
| DIB, CPU dim | 20.82 | 30.97 | 36.78 |
| DIB, constant-alpha plane | 20.13 | 30.89 | 37.07 |
| DIB, undimmed first and worker dim later | 21.20 | 32.89 | 36.78 |
| DIB, undimmed only | 22.75 | 34.25 | 38.40 |
| DIB plus plane, without `CAPTUREBLT` | 20.98 | 34.19 | 36.71 |
| Compatible bitmap plus plane | 23.88 | 34.39 | 38.09 |
| DIB plus plane, class and hidden windows before blit | 26.66 | 34.38 | 39.96 |
| Compatible bitmap plus plane, class and hidden windows before blit | 27.06 | 35.63 | 40.35 |

| Selected combination, local process, n=10 | Min ms | Median ms | Max ms |
| --- | ---: | ---: | ---: |
| Hotkey → pixels held | 20.26 | 22.62 | 25.95 |
| Screen `BitBlt` and `GdiFlush` | 20.21 | 22.28 | 25.85 |
| CPU dim | 0.00 | 0.00 | 0.00 |
| Class and window creation | 3.17 | 3.36 | 11.02 |
| First show and paint | 1.93 | 2.25 | 3.21 |
| `DwmFlush` | 2.38 | 4.86 | 6.41 |
| Hotkey → visible | 28.73 | 33.02 | 42.65 |

The local loop can reuse process initialization after its first window. Fresh standby children spent a median 14.88 ms in class and window creation, compared with 3.36 ms in the local loop. Small differences between the three-sample screens are within run-to-run variation. The worker committed the undimmed image and then flushed the dimmed image 6.83–6.93 ms later. It exposed a separate undimmed compositor interval, approximately one refresh at 143 Hz. Perceived flash was not checked by a human.

With and without `CAPTUREBLT`, all 1,024 pixels of the test layered marker appeared on this screen DC. Dropping the flag brought no measured advantage. That one marker does not establish equivalence for other layered windows. The compatible bitmap needed a separate DIB readback for CPU access and gave no latency gain. Several per-display blits could reduce wall time only if the driver and compositor overlap their work. Separate thread-owned DCs and bitmaps would be needed, with a barrier before any show. Serialization and extra output copies could erase the gain. This PC had one display, so no parallel-display result was measured. [BitBlt](https://learn.microsoft.com/en-us/windows/win32/api/wingdi/nf-wingdi-bitblt), [Compatible bitmap capture](https://learn.microsoft.com/en-us/windows/win32/gdi/capturing-an-image)

### 3. SDR exactness at the current HDR settings

The fixture uses S2's 256×128 card. It contains every step of the grey, red, green and blue ramps and 16,384 seeded random colours. DisplayConfig still reported 240 nits SDR white, so the FP16 conversion divides by 3, applies the piecewise sRGB OETF, and rounds. The GDI results below use the known drawn bytes as ground truth. [S2 report](../s2-hdr/REPORT.md), [S2 card and SDR-white query](../s2-hdr/src/main.rs)

| Readback | Exact RGB pixels / 32,768 | Exact channels / 98,304 | Largest channel difference |
| --- | ---: | ---: | ---: |
| GDI DIB with `CAPTUREBLT` | 32,768 | 98,304 | 0 |
| GDI compatible bitmap with `CAPTUREBLT`, read back into a DIB | 32,768 | 98,304 | 0 |
| GDI DIB with `SRCCOPY` | 32,768 | 98,304 | 0 |
| D3D FP16 divided by current SDR-white scale and converted to sRGB | No frame in Round three | No frame | — |

**GDI was byte-exact for the tested SDR content on this HDR display.** All 256 grey errors were zero. The [grey-level CSV](target/r3-grey.csv) records the GDI values and errors, with the float columns empty because DXGI returned no image. S2 independently measured 98,304 exact channels with the correct conversion on this same card and display. Round three could not repeat a same-run GDI versus float comparison. The delta of 97 from Round two used an unscaled export conversion and does not contradict GDI exactness here.

### 4. HDR original after GDI

The child starts D3D on a worker after the first GDI present. When DXGI supplies a desktop frame, the worker reads the HDR outputs and normalizes each one using its own DisplayConfig SDR white. The comparison counts bit-equal SDR RGB pixels over each entire HDR display and over the requested rectangle. A rectangle is reported unchanged only if all its pixels are represented and equal. The code also counts newly black pixels, reads the protection flag, and reports maximum raw scRGB and channels above SDR white. Equality is an SDR test of the rectangle. It cannot detect changes hidden by 8-bit quantization or HDR highlights that map to the same SDR values.

| Final fixture | Device and duplication setup ms after GDI presentation | Remainder of attempt ms | Live GDI control, square included | Live GDI control, square excluded |
| --- | ---: | ---: | ---: | ---: |
| Static card and square | 264.08 | 143.30 | 1,024 / 1,024 equal | 28,672 / 28,672 equal |
| Square repainted red → blue | 247.35 | 138.37 | 0 / 1,024 equal | 28,672 / 28,672 equal |

The live GDI control took a second snapshot while both frozen-overlay windows were up and capture-excluded. The whole static card remained 32,768 / 32,768 equal. In the blink case 31,744 / 32,768 were equal and the differences were confined to the square. This shows that the GDI control saw the underlying card through the excluded overlay. It does not establish DXGI exclusion behaviour in this run.

DXGI opened the duplication but timed out on the image. The prior Round two colour control also timed out when rerun, including without a screenshot overlay. I tried a GDI paint and a 16×16 application-owned flip-model present outside the card, then bounded the fixture acquisitions to 105 ms. Neither produced a usable frame on these runs. Thus **whole-display float equality, DXGI overlay leakage or blacking, successful check time, and maximum scRGB remain unmeasured in Round three**. The child preserves the original SDR capture and reports the HDR original unavailable when the worker fails. No black placeholder is treated as an HDR original.

### 5. Tray resident and the first-window allocation

I ran the same window probe in two binaries. `s1-overlay.exe` imports the capture stack. `s1-tray-probe.exe` has no graphics capture imports and can own the tray and run the standby protocol against its sibling executable. Both used the same class and hidden window code for the S3 reproduction. The values below are private MiB. The region column is the allocation base of the 53,641,216-byte region in that run. Base addresses vary by process.

| Trial | Before | After HWND | After operation | 30 s later | Large region allocation base |
| --- | ---: | ---: | ---: | ---: | --- |
| Capture binary, message-only HWND | 1.65 | 56.21 | 56.21 | 56.11 | `0x1775dfb0000` |
| Capture binary, hidden `WS_POPUP` | 1.61 | 56.16 | 56.16 | 56.06 | `0x21633c80000` |
| Capture binary, popup shown for 307 ms | 1.63 | 56.25 | 56.25 | 56.15 | `0x1bf53010000` |
| Capture binary, hidden tool window | 1.63 | 56.16 | 56.16 | 56.05 | `0x23fb6310000` |
| Capture binary, S3-style hidden `WS_OVERLAPPED` | 1.61 | 56.13 | 56.20 | 56.10 | `0x1a928830000` |
| Capture binary, tray on message-only HWND | 1.61 | 56.14 | 56.33 | 56.23 | `0x226eaa40000` |
| Capture binary, tray on hidden top-level HWND | 1.61 | 56.12 | 56.31 | 56.25 | `0x215a2e50000` |
| Lean binary, S3-style hidden `WS_OVERLAPPED` | 1.30 | 2.34 | 2.41 | 2.32 | None |
| Lean binary, tray on hidden top-level HWND | 1.27 | 2.25 | 2.56 | 2.46 | None |

| Lean binary, library loaded before hidden HWND | Private MiB after library load | Private MiB after HWND | Large region |
| --- | ---: | ---: | --- |
| `dxgi.dll` | 1.35 | 55.93 | `0x2504b5d0000`, 53,641,216 bytes |
| `d3d11.dll`, which also loaded `dxgi.dll` | 1.42 | 56.00 | `0x13d01ef0000`, 53,641,216 bytes |
| `dcomp.dll` | 1.37 | 2.41 | None |
| `dwmapi.dll` | 1.32 | 2.35 | None |

The trigger was **the first `CreateWindowExW` in a process with DXGI loaded**. Loading DXGI itself added only 73,728 private bytes in the lean probe. Registering the class, loading the cursor, setting the capture affinity, and showing the window were unnecessary for the jump. `VirtualQueryEx` found one new, committed `MEM_PRIVATE` region of 53,641,216 bytes (51.16 MiB), `PAGE_READWRITE`, with no mapped file. It persisted at 30 seconds. The same code with the lean imports reproduced S3's 2.4 MiB class of result. Window style alone did not reproduce that difference.

`RTSSHooks64.dll`, `WINMM.dll`, `MSCTF.dll`, `SETUPAPI.dll`, `SHLWAPI.dll` and `uxtheme.dll` appeared at first HWND creation in both binaries. That step did not newly load `nvspcap64.dll` or `nvppex.dll`. Power/session registration and the icon added `WINSTA.dll`, `shcore.dll`, `windows.storage.dll`, `advapi32.dll` and `sechost.dll` in the lean tray run. The presence of RTSS on both sides leaves a DXGI-dependent path in that hook possible. The address-space walk identifies the type, size and trigger of the allocation. It does not identify the instruction or DLL that allocated it.

The lowest measured tray owner that also receives top-level broadcasts is **the lean executable with a zero-sized, hidden `WS_OVERLAPPED` window**. `NIM_ADD` succeeded at **2,682,880 private bytes**, then returned to **2,580,480 private bytes** and **12,349,440 working-set bytes** at 30 seconds after the three-second icon trial. Hotkey and WTS registration succeeded. The hidden window remains eligible for power and `TaskbarCreated` broadcasts. It used **0.00 ms CPU** in a dedicated 60-second idle wait after icon removal, with the window, hotkey and WTS registration still present. A message-only window also accepted `NIM_ADD` and WTS registration, but misses top-level broadcasts. No suspend, unlock, or Explorer restart was induced. [Taskbar broadcasts](https://learn.microsoft.com/en-us/windows/win32/shell/taskbar)

### 6. Native tray popup

`TrackPopupMenu` used `TPM_RETURNCMD` with a 330 ms timer that called `EndMenu`. The timer found a visible menu window belonging to the test thread in both runs. No foreground switch was requested or observed. The table samples private bytes before and immediately after the menu, and after icon removal plus 30 seconds. [TrackPopupMenu](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-trackpopupmenu)

| Tray process | Visible time ms | Private bytes before | After dismissal | 30 s later | Immediate increase |
| --- | ---: | ---: | ---: | ---: | ---: |
| Lean resident | 341.34 | 2,760,704 | 3,121,152 | 3,022,848 | 360,448 |
| Capture-linked control | 353.23 | 59,105,280 | 59,359,232 | 59,215,872 | 253,952 |

The lean popup did not create the large region. The capture-linked control already held it before the menu. The lean menu also loaded `TextShaping.dll` and `dwmapi.dll` by the post-menu sample.

Run `s1-tray-probe.exe --standby plane` beside `s1-overlay.exe` for the lean tray and one capture standby. The automatic modes use `--r3-fast`, `--r3-standby`, `--r3-colour`, `--r3-hdr-check` and `--r3-tray`. The interactive frost, menu-underneath and elevated-window checks from Round one remain open.
