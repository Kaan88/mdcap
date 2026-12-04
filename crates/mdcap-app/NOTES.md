# M1 capture child

The shot role serves one capture. In standby it prints Ready and waits on stdin before creating a window, a bitmap, a font, a painter or a device. The existing v1 protocol uses stdin and stdout. The resident can start it with no test flags, or supply them with MDCAP_TEST_ARGS. This variable accepts whitespace-separated flags and double-quoted paths and requires --no-clipboard plus explicit library and folder overrides. The direct --mode and --after entry point still works. Valid ui --open and pin --add requests print “not built yet” and exit successfully.

## Review fixes

- The standby line is decoded and the DIB is captured before pointer imaging, display enumeration, window enumeration, desktop accessibility checks or any window creation. QPC records pipe delivery, dispatch, GDI setup, BitBlt plus GdiFlush, and post-copy metadata. The foreground HWND is sampled before the overlay and again after closing. Any WM_ACTIVATE or WM_SETFOCUS is counted and logged. A focus defect does not change the outcome of a copy that succeeded.
- Each image window takes its capture-excluded DIB via UpdateLayeredWindow with ULW_OPAQUE while it is hidden. The code requires both a successful upload and an invisible HWND before showing the image and its constant-alpha dimming plane in one batch. The same path ran in the scripted tests and passed DwmFlush without a later paint to supply the picture. The test does not photograph the physical first scanout. [UpdateLayeredWindow](https://learn.microsoft.com/en-us/windows/desktop/api/winuser/nf-winuser-updatelayeredwindow)
- The aiming reducer uses virtual-desktop bounds throughout. Three physical pixels of click jitter are accepted. Clicking inside an existing all-displays selection preserves it. The toolbar and size label follow the display at the selection corner or, in a gap, the display covering the largest area of the selection. The original and crops store display gaps as RGBA 0/0/0/0.
- Window candidates follow top-level z-order. The filter rejects invisible, disabled, minimised, cloaked, empty, process-owned, click-through and constant-alpha-zero windows. A visible tool window can be selected. For a layered window at the initial pointer pixel, the native WindowFromPoint result wins when hit testing passed through it. USER exposes no bitmap of another process’s per-pixel alpha. Away from the sampled pixel, window picking still uses rectangular bounds and may include a per-pixel transparent hole. [WindowFromPoint](https://learn.microsoft.com/en-us/windows/desktop/api/winuser/nf-winuser-windowfrompoint), [Layered windows](https://learn.microsoft.com/en-us/windows/win32/winmsg/window-features)
- The window procedure catches sent WM_CLOSE and WM_DISPLAYCHANGE. Either closes the overlay, leaves the original unused and shows “The displays changed”. A low-level mouse hook forwards wheel messages over this overlay’s displays only to its own image windows, where they are consumed. This covers both foreground and hover wheel routing policies. The hook exists only during real aiming. It does not forward or synthesize input for another program.
- Closing the request sender inside the scoped interface code releases the worker on every exit. The top-level panic handler emits Failed after teardown. Once the original is published, failures carry its id as the final v1 field. Existing decoders ignore it. A quiet window miss reports “No window under the pointer”. Clipboard and folder failures show a notice and keep the stored original. Successful Done is sent before the notice fades so the resident can start the next standby child.
- The interface queues timing, focus and key warnings for the file worker to write under the library’s log directory. Errors and diagnostics echoed on stderr occur outside active overlay interaction. The native path validates the input desktop even if the blit succeeds. A failed GetDC, BitBlt, GdiFlush or input-desktop query carries its Win32 error, including access denied if Windows reports it. A desktop identity mismatch or a desktop that is not receiving input is treated as access denied. The shot does not use an all-black heuristic. Lock-screen and secure-desktop behavior were not exercised. [BitBlt](https://learn.microsoft.com/en-us/windows/win32/api/wingdi/nf-wingdi-bitblt), [OpenInputDesktop](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-openinputdesktop), [GetUserObjectInformationW](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getuserobjectinformationw)

## Overlay keys

When registered successfully, the overlay swallows Esc, Shift+Esc, Alt+F4, Enter, Ctrl+C, Ctrl+Shift+C, Ctrl+S, Ctrl+Shift+S, F, Shift+F, W, Backspace, X, 0–9, Space, arrows, Tab, L, O, S, P, A, C, R, E, D, H, T, N, B, G, M, U, I, K, Delete, Ctrl+P, Ctrl+T, Ctrl+E, Ctrl+A, Ctrl+Z, Ctrl+Y, Shift+A, Shift+I and Shift+X. Arrows and Space also register with Shift, Ctrl and Ctrl+Shift. Space is read as a held move modifier, Shift constrains the drag and Ctrl suspends snapping. A lone Alt goes to the underlying program.

Unsupported shortcuts show “Not built yet”. Digits 1–9 also begin typed size input, as the preset keys and literal size entry share those keys. X adds a separator to a size in progress and gives the unbuilt Redact shortcut a tooltip when used alone. Any other key still goes to the application underneath. A registration conflict is logged and Windows retains that key’s existing routing.

## Library transactions

The lock covers id reservation and journal operations. Reserving an id updates a flushed high-water file and creates a small locked reservation in library/tmp. It then releases the journal lock. The worker writes and flushes original.png, pointer.png when present, and meta.txt, and flushes the capture directory and its parents before appending the creation and unused records. The journal directory is flushed at first creation. Directory flush errors propagate. Windows file publication uses a flushed temporary and a write-through rename.

A process that crashes before the journal append may leave an orphan directory. The next worker skips reservations still locked by a live writer, removes owned files in unjournaled orphans, and preserves journaled originals. If a torn append leaves only Created, recovery completes the missing unused marker. The high-water file prevents id reuse even after deletion of the orphan. The model’s torn-line rule separates damaged tails from the next append.

Flat export stages in library/tmp when the volume GUID matches the destination. Otherwise it stages a hidden temporary in the destination and clears that attribute on publication. On the first valid capture request, the file worker cleans only unlocked files named .mdcap-<pid>-<counter>.tmp, older than one minute, in the library staging paths and export folder. A bad export folder does not keep an original from being stored.

The pure crates are unchanged. The library keeps selection and outcome in Used.extra and meta.txt because the model has no dedicated record, and appends sRGB metadata to the toolkit’s compressed PNG. The fallback annotation toolbar for OpenEditor, live view, presets, loupe, annotation, recognition, pinning, and recording remain at their M1 scope.

## Verification

The script syntax uses timed move, drag, down, up, right, close, and key events. Drag modifiers are ctrl, shift and space. The --script and --inject test hooks require --no-clipboard and explicit --library and --folder. The automated runs used paths under this crate’s target and sent no system input. Clipboard-busy coverage is intentionally skipped. A private format does not provide a private clipboard lock, and opening the owner’s shared clipboard would interfere with their applications.

The draw tests compare exact reference PNG pixels for normal, hover and pressed toolbar states, the size label, the crosshair plate, handles, outline, notice and both tooltips at 96 and 144 DPI in light and dark. Their reference atlases are in mdcap-draw/tests/reference. To regenerate them run cargo test -p mdcap-draw reference with MDCAP_REGEN_PIXELS=1. The ignored specimen test creates larger visual examples.

The library tests terminate child processes without running destructors at eight publish checkpoints, recover their libraries, verify new ids and remove abandoned temporaries. A separate test tears the creation batch at its record boundary. The app selftest exercises injected error and panic exits, folder failure with a stored id, a scripted display change, and the prior selection, focus, PNG and journal checks.

Release build, cargo test, and Clippy with --all-targets -- -D warnings passed from the root. The package suites passed 13 app, 10 capture, 6 draw and 10 library tests. The draw specimen remains ignored by default. The final interactive run also exercised seven direct cases, two failure injections and twenty standby captures. Panic and error injection exited in 389 and 370 ms, respectively, each with a stored id and an unused original.

### Timings on this PC

| Final standby run, n=20 | Min | Median | Max |
| --- | ---: | ---: | ---: |
| Hotkey → pixels, ms | 31 | 34.0 | 39 |
| Hotkey → visible, ms | 57 | 64.5 | 69 |
| Key to stdin line receipt, µs | 10 | 13.5 | 144 |
| Receipt to capture entry, µs | 3 | 4.0 | 21 |
| DPI, virtual bounds, DC and DIB setup, µs | 488 | 555.0 | 1,054 |
| BitBlt and GdiFlush, µs | 30,854 | 33,948.5 | 38,507 |
| Post-copy desktop, pointer, display and window metadata, µs | 447 | 513.0 | 1,028 |

Both medians miss the 30/60 ms budgets. BitBlt and GdiFlush account for nearly all of the time to pixels. There was no pointer, display or window enumeration before that copy. The earlier review run measured 25 / 32.5 / 41 ms to pixels and 49 / 60.5 / 82 ms to visible. The spread reflects concurrent desktop and GPU activity. This review also changed first-frame presentation to a preloaded opaque layered image. These two runs do not isolate its cost from desktop activity. The final standby used 1,343,488 private bytes after 30 s and 0.0000 ms CPU over 60 s. Both runs passed the zero-activation and unchanged-foreground checks. [Final raw output](target/review-selftest-final.log), [Earlier review output](target/review-selftest.log)

### Real resident

The resident’s own selftest hardcodes its fake child and does not forward --app or --keys to that test. I ran an isolated real resident with --app, a test table containing only Ctrl+Alt+F10 and Ctrl+Alt+F11, and MDCAP_TEST_ARGS pointing both outputs into the app crate’s target. I posted WM_HOTKEY to that test resident’s HWND. F10 produced a saved selection, logged by the resident at 39 ms to pixels and 70 ms to visible. F11 produced a quiet full-desktop save at 33 ms to pixels from the child log. It had no aiming overlay or Visible line. Both originals and exports existed, both captures had unchanged foreground and zero activation messages, and the resident started fresh standby children before it quit. [Integration output](target/review-resident.log)

## First-frame timing and deferred HDR

### First frame

Both runs below were on the same 3440 × 1440 HDR display, with the GPU worker disabled and a ready standby child for each of 30 shots. Before is the accepted review build with added instrumentation. After shows the preloaded opaque image and constant-alpha shade before registering temporary keys or the wheel hook, starting the library worker, reading the script, or opening fonts and Painter. On the first-frame path the pointer position, its borrowed cursor handle, the underlying hit target and foreground HWND are sampled before showing. A separate worker resolves the cursor image and source, enumerates foreign windows by process id, and gets display DPI after DwmFlush. Only display rectangles are needed for placement before the first frame. The picture the window receives is still loaded while it is hidden.

| Hotkey timing, ms, min / median / max | Before | After |
| --- | ---: | ---: |
| Pixels held | 21 / 26 / 33 | 19 / 30 / 39 |
| First DwmFlush complete | 48 / 54 / 60 | 47 / 56.5 / 68 |

Before measured pixels held after GdiFlush. After measures when BitBlt returns, and flushes the capture DC before CPU code reads the DIB. For the overlay upload the same thread uses the DIB through its GDI DC. The moved flush was about 4 µs, so changing the definition does not explain the run-to-run difference. After, 25 of 30 samples were at or below the 60 ms budget in the protocol’s whole milliseconds. The median had 3.5 ms of margin. The maximum missed by 8 ms. The lighter-load baseline already beat the previous review median of 64.5 ms. The later run had slower BitBlt samples, so the before/after totals do not isolate the benefit of changing the order. [Baseline output](target/perf-before.log), [Reordered output](target/perf-after.log)

| Stdin to first frame steps, µs, min / median / max | Before | After |
| --- | ---: | ---: |
| Decode shot line | 3 / 4 / 21 | 3 / 3 / 6 |
| Screen DC, bitmap and setup | 368 / 522 / 1,231 | 391 / 483.5 / 773 |
| BitBlt | 20,713 / 26,238 / 32,968 | 19,429 / 30,254.5 / 38,719 |
| GdiFlush | 3 / 4 / 5 | 3 / 4 / 6, after first frame |
| Pointer rasterization | 1 / 115 / 851 | 126 / 134.5 / 204, after |
| Monitor and DPI enumeration | 14 / 15 / 101 | 12 / 13 / 18, after |
| Window list | 225 / 237.5 / 600 | 231 / 258.5 / 388, after |
| Preparation beyond these steps | 43 / 48 / 58 | 4 / 4 / 50, monitor placement only |
| Window class registration | 33 / 36 / 72 | 33 / 36 / 41 |
| Image HWND | 9,005 / 9,449.5 / 12,018 | 9,293 / 9,802 / 13,933 |
| First image upload | 4,099 / 4,257.5 / 4,744 | 4,053 / 4,266 / 4,440 |
| Shade HWND | 805 / 974 / 1,701 | 806 / 947.5 / 1,302 |
| Constant-alpha shade setup | 240 / 541.5 / 2,304 | 291 / 941.5 / 1,711 |
| RegisterHotKey calls | 117 / 196.5 / 2,654 | 124 / 163.5 / 410, after |
| Batched show | 642 / 912.5 / 1,327 | 551 / 769.5 / 1,444 |
| DwmFlush | 5,850 / 8,999.5 / 12,818 | 5,791 / 7,329 / 12,179 |
| Stdin line to DwmFlush, total | 48,577 / 54,593.5 / 60,939 | 47,824 / 56,870.5 / 68,355 |

Sampled keys were registered and immediately released in the timings. The measured gap from DwmFlush through the input setup call was 0.194 / 0.237 / 0.831 ms. It includes releasing the sampled keys. Scripted runs leave the wheel hook disabled. Queue setup and the foreground and input-desktop checks account for some of the difference between the listed steps and the total.

### GDI alternatives

The captures below ran interleaved, 12 per variant, in one process without showing windows. All times are min / median / max in milliseconds. Per-display had one display to copy, so it is a control and gives no result for desktops with gaps. [GDI alternatives output](target/perf-gdi.log)

| Screen copy | BitBlt | GdiFlush | Additional CPU readback |
| --- | ---: | ---: | ---: |
| 32-bit DIB, CAPTUREBLT | 19.326 / 20.746 / 22.963 | 0.002 / 0.002 / 0.005 | Direct DIB |
| 32-bit DIB, SRCCOPY | 19.054 / 20.348 / 28.194 | 0.001 / 0.003 / 0.003 | Direct DIB |
| 24-bit DIB, CAPTUREBLT | 19.205 / 20.611 / 23.430 | 0.001 / 0.002 / 0.002 | Repacking for RGBA would be extra |
| Compatible bitmap, CAPTUREBLT | 21.041 / 22.134 / 23.894 | 0.001 / 0.002 / 0.003 | 3.683 / 3.842 / 4.264 |
| Per-display 32-bit DIB, CAPTUREBLT | 18.356 / 21.158 / 21.982 | 0.001 / 0.002 / 0.002 | Direct DIB |

The cold floor observed for the retained path was about 19 ms and the two cold medians were 26 and 30 ms. The samples show that 30 ms is reachable here, with no evidence that it holds under load. Removing CAPTUREBLT improved the warm median by 0.4 ms and had a worse maximum in this small test. There was no timing reason to trade its coverage for that variation. The compatible bitmap added readback, and 24-bit did not improve the median materially.

### Deferred GPU picture

The worker starts after the first DwmFlush, or immediately for a quiet selection. It runs in the correct per-monitor DPI context, uses an explicit adapter, requests FP16 with DuplicateOutput1 and releases pointer-only acquisitions before waiting again. A GDI comparison sample is taken immediately after acquiring each HDR output. The consumer ignores any result arriving more than 300 ms after confirmation. The worker stops issuing commands at its 400 ms deadline or on cancellation. A synchronous driver call already in progress cannot be interrupted. To avoid waiting for an asleep display, the worker compares real input idle time with the active power plan’s AC or battery display timeout. This is a conservative proxy for display state, so it can also skip a display held awake by another program. The test makes the same one-time check before launching. [Microsoft duplication sample](https://github.com/microsoft/Windows-classic-samples/blob/main/Samples/DXGIDesktopDuplication/cpp/DesktopDuplication.cpp)

The GDI original and creation record are durable before output is attempted. The second GDI copy is compared inside the selection. On equality, the exported PNG and Clipboard PNG come from the same sRGB conversion of the late frame, with exact.png published beside the GDI original.png. When the selection has a channel above the SDR white level, the original selected half words are published separately as lossless original.jxr through WIC. The selection’s output and reason are recorded in Used.extra, meta.txt and the shot log. A failed HDR enhancement cannot replace the GDI original. On mixed HDR and SDR selections, SDR unchanged pixels retain their GDI bytes and their portion of an HDR original is represented as SDR scRGB.

The SDR conversion uses the current DisplayConfig white level and the piecewise sRGB curve. Above-white RGB is scaled by the peak in the pixel, leaving its peak at 255 while preserving colour ratios in linear space. An SDR byte cannot be brighter than reference white while also preserving reference white at 255. This is a specific handling of highlights, and the draft’s look for real HDR highlights still needs visual verification. The WIC round-trip test preserves half words above white and negatives. [DuplicateOutput1](https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_5/nf-dxgi1_5-idxgioutput5-duplicateoutput1)

The first product tests got DXGI_ERROR_UNSUPPORTED, including in a quiet capture without an overlay. The existing S2 no-window control still acquired 30 of 30 FP16 frames. Microsoft’s sample calls SetThreadDpiAwarenessContext on the duplication thread. Setting that context in our worker fixed the refusal. A first run after that fix exceeded the 400 ms budget in the still case. The final run below passed without adding a kick window. [First refusal](target/hdr-integration.log), [S2 control](target/hdr-spike-control.log), [Deadline fallback](target/hdr-integration-dpi.log), [Final HDR selftest](target/hdr-integration-timed.log)

| Final HDR selftest | Decision and observed change | GPU worker | Enter → test notice |
| --- | --- | ---: | ---: |
| Still selection, 340 × 160 | The two GDI copies matched while the overlay was up. The float PNG differed from GDI at 6,694 of 54,400 pixels (12.3%). The decoded exact.png matched the computed float conversion, and the exported PNG was byte-identical to exact.png. | 347 ms | 185 ms |
| Same selection with a 64 × 64 colour-changing square | 4,096 pixels changed. The PNG came from the hotkey GDI copy. | 321 ms | 167 ms |
| --no-gpu | The PNG came from the hotkey GDI copy. | None | 447 ms |

Each successful GPU worker released one pointer-only frame. The still selection’s largest value was 3.0000 scRGB, equal to SDR white at 240 nits, so it wrote no original.jxr. The changed run’s GDI equality test was sensitive to just the changed square. Both samples completed before Enter. The test notice is “Copy ready (test)” and the same selected PNG is written to the test export folder. The owner’s clipboard was disabled for every run. These single-sample notice timings include original compression and flush, selection output and window creation. The no-GPU result is slower because these samples vary, so they do not isolate an added copy cost. No live above-white selection or multi-display HDR capture was exercised.

Run --hdr-selftest for the three short GPU cases and --gdi-bench for the GDI representation benchmark. For 30 standby timing samples use --selftest with MDCAP_PROFILE=1. All scripted desktop captures used app-crate target directories and no system input.

## Checks that still need a person

- Exercise real keys and wheel routing over a normal and an elevated application. Keep an open menu and the acrylic frost sample on screen. Check the first physical refresh.
- Check mixed-DPI, negative-origin and offset displays with a real mouse, and unplug a display during a shot. Exercise the secure desktop, locked session and a real second export volume.
- Paste the real picture into Paint, a browser and Word or equivalent. Copy as file into Explorer. Exercise the clipboard busy notice while the owner is ready to share the clipboard.
