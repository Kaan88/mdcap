# M1 capture child

The M5 codec role and its Save As and trim integration are described in the [codec notes](../mdcap-codec/NOTES.md).

The shot role serves one capture. In standby it prints Ready and waits on stdin before creating a window, a bitmap, a font, a painter or a device. The existing v1 protocol uses stdin and stdout. The resident can start it with no test flags, or supply them with MDCAP_TEST_ARGS. This variable accepts whitespace-separated flags and double-quoted paths and requires --no-clipboard plus explicit library and folder overrides. The direct --mode and --after entry point still works. Use `ui --open ID [--library DIR]` to open a recording. The `pin` role is not available in this version: it prints “pin is not available in this version” and exits with status 1.

## The main window's modules

`src/ui.rs` holds the window's state (`Shell`), its messages, the order in which an event is offered round (`route`) and the `App` calls. Everything else is a module in `src/ui/`:

| Module | What it has |
| --- | --- |
| `look.rs`, `parts.rs` | Palette and surfaces (`Look`), type, spacing, radii, the logo; small shared parts: icon button, floating panel, key cap, plate, star, drag chip, `cover` |
| `shell.rs` | `View`, `shell(w, h, view, words) -> ShellRects`, the breakpoints, `bar`, `head`, `under`, `list_row`; the title row, card and list rows drawn from them |
| `title.rs` | What the shell's controls do: menu, search field, keys that work in every view, info bar presses, their accessibility nodes |
| `notices.rs` | Info bars. `Shell::wanted_notices` says what to show; `Notices::room` is what they take of a view's content |
| `capture_menu.rs` | The Capture menu's rows and the request to the resident. The window steps aside before it asks (`reuse::step_aside`) and looks for the end with the question a waiting window asks (`Shell::look_for_the_end`, in `title.rs`); a countdown counts as one that is still in the way (`reuse::aside`) |
| `bar.rs` | The command bar over one capture, for the Editor and the Recording view alike: `Content` (title, meta, state words, a list of `Part`s) and `Bar::layout`, which folds and drops by width; `About`, the title and facts of a capture; `date` and `today` |
| `commands.rs` | One table of what can be done with a capture (`Command`: label, key, icon). Every menu, button, tooltip and name reads it, in the Library too. Also how an open menu takes events, and the keys of a view of one capture (`capture_key`, `F6` regions) |
| `captures.rs` | The strip at the left of a capture: `strip_rows` places days and thumbnails of their own heights, `Strip` scrolls and draws them |
| `access.rs` | What a screen reader finds in a view of one capture, and its presses |
| `viewer.rs`, `editor.rs` | The open screenshot. `Laid::new` lays out the bar, the stage, the dock and the zoom control; drawing, hits, tips, Tab and names all read it. `Desk` is what is open over it: the colour picker, Details, the dock's flyout; then its events, saves and deliveries |
| `recording.rs` | The recording view: `layout -> RecordingRects`, its command bar, stage, pointer, keys and accessibility nodes. `Laid` is the view as drawn and hit |
| `timeline.rs` | The panel under a recording: `timeline(panel, length, short, sound) -> Lanes` (`x_of`, `t_of`), `transport`, and `Timeline`, which is all that is drawn |
| `trimming.rs`, `transport.rs`, `export.rs` | Edits, what export will write (`settle_written`), results and errors; the playback clock; the export |
| `sound.rs`, `strip.rs` | The sound of a preview and its waveform (`outline`, made once a recording on its own thread, eight kept); the frame tiles |
| `grid.rs`, `grid/*` | The library page (`Page`): what is listed, selected and scrolled to, its layout, drawing, input and accessibility nodes. It knows no window; it answers with `Action`s |
| `library_view.rs` | The page in the window: its captures, the search, its menus, `F6`, what it asks for |
| `library.rs`, `thumbnails.rs` | The snapshot (`History`), hidden captures and the decode gate; the thumbnails for the page and the strip |
| `outgoing.rs` | Copy, Copy as a file, Copy path, Markdown link, Save as, Show in the folder and the file drag, for one capture or many: `Shell::take_out`, `Shell::drag_out`. The open screenshot's picture leaves through `editor.rs`, which checks it against what is on the screen |
| `removal.rs` | `Shell::star_captures`, `Shell::delete_captures`, Undo, and the toasts of the window (`Shell::say`) |
| `text.rs` | The text mode as it is shown: `split` shares the card between the stage and the review, `Found` is what a reading came to (plain data), `Panel` how the user stands on it (ticks, tab, scrolling, since when things have stood still), `Laid::new` places the review and the bar without a painter; the marks on the picture |
| `recognise.rs` | The text mode's events and what it does to the picture: `Reading` is the mode, the panel and the redactions made from it (`follows`, `refresh`). The reading itself is `crate::recognise`, which the overlay shares; what only the editor needs of it is `recognise/review.rs` |
| `dialog.rs` | A question over the window: `dialog::ask` blocks the worker that asks, and a window that closes answers no |
| `settings.rs` | The state of the settings: drafts, saving, workers, what Windows says about the keys. It draws nothing |
| `cleanup.rs` | The question before cleaning starts, and what is saved with the answer: the decision and the limits together, never one alone |
| `settings/rows.rs` | The pages in the left list and their rows. A row for a feature that is not offered yet has its place here |
| `settings/keys.rs` | The key table: rows, lists, row menu, recording or typing a key |
| `settings/page.rs` | The page on the screen: layout, drawing, mouse, keyboard and the accessible tree, all from the same rectangles |
| `open.rs`, `load.rs`, `closing.rs`, `repair.rs`, `deliver.rs` | Choosing and loading a capture, closing the window, repairing the journal, copying and saving out with the system's dialogs |

A view is added or rebuilt in five places, all reading one rectangle struct:

1. **Layout**: a function without a painter, `layout(&ShellRects, notices) -> Rects`, on `card` and `left`. Test it at the widths of `shell.rs`'s tests. `Shell::content` returns its content rectangle so that info bars know where to go.
2. **Draw**: `draw_x(&self, p, &ShellRects)`, called from `App::draw` after the chrome and the card. Info bars, the title row and menus are drawn over it.
3. **Pointer**: `x_event(&mut self, cx, &Event)`, called last by `route`. A pointer move over an info bar does not arrive, and an open menu takes everything (`commands::menu_outcome`). Tooltips go through `Shell::hover` with a `viewer::Hit`; `draw_floating` draws the one there is, over the toasts and under the menus.
4. **Keys**: the same function. Keys for every view go in `shell_key`, which runs first; plain keys do not arrive while the search field has the keyboard.
5. **Accessibility**: add nodes in `App::accessibility` from the same rectangles and answer them in `route` as `shell_action` does. Only `Action::Click` presses a button.

`Shell::settle` runs after every event, message and timer: it measures the title row's words, places the info bars and gives the preview its size. Nothing runs between events, so the window rests when idle.

`Shell::search_changed` is called with every edit of the search field: the Library shows the results from whatever view, and Esc goes back there. What a query finds, how captures are counted and sorted, and which letters are marked is `mdcap_model::search`; the page keeps one `Index` and one `View` of it, and `Page::set_search` takes the words as typed.

### The library in the window

- **Reading.** A worker reads the journal and walks the folders (`refresh_history`); a file watcher on `journal.txt` asks for it again, 250 ms after the last change and not while the window is hidden. A second worker then looks into each new or changed folder for its size and an HDR original. The page lists the captures without that until it is known, and the storage line stays empty.
- **Thumbnails.** What the open view shows is the whole request (`Shell::visible_thumbnails`, after each drawn frame of the page and after events of the other views): in view first, a row beyond after it. It replaces the last one, so a capture that scrolled away leaves the queue and a decode begun for it stops at its next row. Two workers report one by one and end with the queue. Every job ends as a picture or as `Failed`; one that was cut short is asked for again if it is wanted. 64 MiB are kept beside what is shown. A thumbnail is 156 px high at 100 % and at least 117 wide, so the strip can cut 104 px at any of its heights from it, at every scale. It is made from the snapshot's entry without replaying the journal; whatever leaves the window is verified when it leaves, and a drag is refused when its pixels are no longer the thumbnail's.
- **Deleting.** `History::hide` takes the captures off every list, the open one is left for its neighbour, and the toast offers Undo for seven seconds. Then the window's own in-use mark is released and `retention::delete_all` runs on a worker. What it keeps is listed again, with the reason in an info bar. An open request for a capture on its way out is an Undo.
- **Closing during the seven seconds deletes at once.** The person asked for the deletion and closing is not Undo. The window hides, and the process waits up to 8 s for the deletion (`removal::finish_deletions`; the library itself waits 5 s for a file another program holds). A process that is killed has written nothing, and the captures are there next time. One killed in the middle leaves the library's own record of the deletion, which the next deletion or cleanup finishes.
- **Cost.** 5,000 captures, release build under wine: listing them 20 to 40 ms on the window thread, a frame 3 ms at the median and 11 ms at the 95th percentile while scrolling, a letter typed into the search 16 ms. Reading the library is off the window thread. Nothing is drawn at rest.

Wine's own limits here: a capture's folder cannot be held for deletion, so a deletion ends as "Another program is using its files"; `SHDoDragDrop` needs a drop source; and a recording cannot be opened without the stub named below. `mdcap-app`'s tests want `--test-threads=1` there.

Under wine, set `Managed` and `Decorated` to `N` in `HKCU\Software\Wine\X11 Driver`, or the title row is cut off the picture.

`cargo test -p mdcap-app specimen_of_the_text_mode -- --ignored` draws the text mode in every state and size, since the engine cannot run under wine: `MDCAP_SAMPLES` is a folder with `invoice-880x1152.rgba`, a picture's bare pixels, and `specimen_of_the_question` a question.

`cargo test -p mdcap-app specimen_of_the_recording_view -- --ignored` draws the whole recording view into PNGs. `MDCAP_SPECIMEN` is the folder for them, `MDCAP_SAMPLES` one with `frame*.png`, and `MDCAP_ONLY` picks by name. Opening a recording ends the app under wine at `RoOriginateErrorW`, which wine lacks; with a stub for it video and sound play.

## Review fixes

- The standby line is decoded and the DIB is captured before pointer imaging, display enumeration, window enumeration, desktop accessibility checks or any window creation. QPC records pipe delivery, dispatch, GDI setup, BitBlt plus GdiFlush, and post-copy metadata. The foreground HWND is sampled before the overlay and again after closing. Any WM_ACTIVATE or WM_SETFOCUS is counted and logged. A focus defect does not change the outcome of a copy that succeeded.
- Each image window takes its capture-excluded DIB via UpdateLayeredWindow with ULW_OPAQUE while it is hidden. The code requires both a successful upload and an invisible HWND before showing the image and its constant-alpha dimming plane in one batch. The same path ran in the scripted tests and passed DwmFlush without a later paint to supply the picture. The test does not photograph the physical first scanout. [UpdateLayeredWindow](https://learn.microsoft.com/en-us/windows/desktop/api/winuser/nf-winuser-updatelayeredwindow)
- The aiming reducer uses virtual-desktop bounds throughout. Three physical pixels of click jitter are accepted. Clicking inside an existing all-displays selection preserves it. The toolbar and size label follow the display at the selection corner or, in a gap, the display covering the largest area of the selection. The original and crops store display gaps as RGBA 0/0/0/0.
- Window candidates follow top-level z-order. The filter rejects invisible, disabled, minimised, cloaked, empty, process-owned, click-through and constant-alpha-zero windows. A visible tool window can be selected. For a layered window at the initial pointer pixel, the native WindowFromPoint result wins when hit testing passed through it. USER exposes no bitmap of another process’s per-pixel alpha. Away from the sampled pixel, window picking still uses rectangular bounds and may include a per-pixel transparent hole. [WindowFromPoint](https://learn.microsoft.com/en-us/windows/desktop/api/winuser/nf-winuser-windowfrompoint), [Layered windows](https://learn.microsoft.com/en-us/windows/win32/winmsg/window-features)
- WM_DISPLAYCHANGE closes the overlay, leaves the original unused and shows “The displays changed”. WM_CLOSE is ignored so Hub leaves a capture or recording picker open. A low-level mouse hook forwards wheel messages over this overlay’s displays only to its own image windows, where they are consumed. This covers both foreground and hover wheel routing policies. The hook exists only during real aiming. It does not forward or synthesize input for another program.
- Closing the request sender inside the scoped interface code releases the worker on every exit. The top-level panic handler emits Failed after teardown. Once the original is published, failures carry its id as the final v1 field. Existing decoders ignore it. A quiet window miss reports “No window under the pointer”. Clipboard and folder failures show a notice and keep the stored original. Successful Done is sent before the notice fades so the resident can start the next standby child.
- The interface queues timing, focus and key warnings for the file worker to write under the library’s log directory. Errors and diagnostics echoed on stderr occur outside active overlay interaction. The native path validates the input desktop even if the blit succeeds. A failed GetDC, BitBlt, GdiFlush or input-desktop query carries its Win32 error, including access denied if Windows reports it. A desktop identity mismatch or a desktop that is not receiving input is treated as access denied. The shot does not use an all-black heuristic. Lock-screen and secure-desktop behavior were not exercised. [BitBlt](https://learn.microsoft.com/en-us/windows/win32/api/wingdi/nf-wingdi-bitblt), [OpenInputDesktop](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-openinputdesktop), [GetUserObjectInformationW](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getuserobjectinformationw)

## Overlay keys

When registered successfully, the overlay swallows Esc, Shift+Esc, Alt+F4, Enter, Ctrl+C, Ctrl+Shift+C, Ctrl+S, Ctrl+Shift+S, F, Shift+F, W, Backspace, X, 0–9, Space, arrows, Tab, L, O, S, P, A, C, R, E, D, H, T, N, B, G, M, U, I, K, Delete, Ctrl+P, Ctrl+T, Ctrl+E, Ctrl+A, Ctrl+Z, Ctrl+Y, Shift+A, Shift+I and Shift+X. Arrows and Space also register with Shift, Ctrl and Ctrl+Shift. Space is read as a held move modifier, Shift constrains the drag and Ctrl suspends snapping. A lone Alt goes to the underlying program.

Shortcuts of unbuilt features are swallowed and do nothing; they show no hint. Digits 1–9 begin typed size input. X adds a separator to a size in progress and is ignored when it would be the first character; Shift+X picks Redact. N, B, G, M and U pick Step, Callout, Spotlight, Magnifier and Measure; in the editor plain X picks Redact. Any other key still goes to the application underneath. A registration conflict is logged and Windows retains that key’s existing routing.

## Library transactions

The lock covers id reservation and journal operations. Reserving an id updates a flushed high-water file and creates a small locked reservation in library/tmp. It then releases the journal lock. The worker writes and flushes original.png, pointer.png when present, and meta.txt, and flushes the capture directory and its parents before appending the creation and unused records. The journal directory is flushed at first creation. Directory flush errors propagate. Windows file publication uses a flushed temporary and a write-through rename.

A process that crashes before the journal append may leave an orphan directory. The next worker skips reservations still locked by a live writer, removes owned files in unjournaled orphans, and preserves journaled originals. If a torn append leaves only Created, recovery completes the missing unused marker. The high-water file prevents id reuse even after deletion of the orphan. The model’s torn-line rule separates damaged tails from the next append.

Flat export stages in library/tmp when the volume GUID matches the destination. Otherwise it stages a hidden temporary in the destination and clears that attribute on publication. On the first valid capture request, the file worker cleans only unlocked files named .mdcap-<pid>-<counter>.tmp, older than one minute, in the library staging paths and export folder. A bad export folder does not keep an original from being stored.

The pure crates are unchanged. The library keeps selection and outcome in Used.extra and meta.txt because the model has no dedicated record, and appends sRGB metadata to the toolkit’s compressed PNG. The fallback annotation toolbar for OpenEditor, live view, presets, loupe, annotation, recognition, pinning, and recording remain at their M1 scope.

## Verification

The script syntax uses timed move, drag, down, up, right, close, and key events. Drag modifiers are ctrl, shift and space. The --script and --inject test hooks require --no-clipboard and explicit --library and --folder. The automated runs used paths under this crate’s target and sent no system input. Clipboard-busy coverage is intentionally skipped. A private format does not provide a private clipboard lock, and opening the owner’s shared clipboard would interfere with their applications.

The draw tests compare exact reference PNG pixels of the frame, handles, crosshair, loupe and panels without words at 96 and 144 DPI in light and dark. The atlases are in mdcap-draw/tests/reference; to regenerate them run cargo test -p mdcap-draw reference with MDCAP_REGEN_PIXELS=1. Every state of the overlay is a picture too: `shot::scene::tests::specimen_of_the_overlay` and `specimen_of_the_card_and_the_notices` (ignored) lay the app's own scene over the mockups' desktops named by MDCAP_DESK, at 100, 150 and 200 %.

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

## Prior first-frame timing and HDR baseline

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

## Prior per-colour reconstruction and warm capture experiment

### Picture rule

The late sample no longer chooses a whole picture based on the first changed pixel. The two GDI copies decide which pixels retain the key-time colour. Unchanged pixels use float conversion. For changed pixels the rebuild tries the same 64-pixel tile, adjacent tiles in the same frontmost window, that window’s unoccluded samples, and then the selected region. A colour with conflicting recovered values at a table level is ambiguous at that level. Identity and other regions keep unseen GDI colours. The HDR-presenting model fits an sRGB transfer with SDR white applied in linear light. It inverses unclipped channels and estimates clipped channels from nearby unchanged values. A completely changed region with no calibration retains the GDI values. Equal clipped GDI values can hide a change that both copies clipped to the same byte.

The format remains sRGB8 with per-channel clipping above SDR white. For deciding whether to keep a JPEG XR, the comparison tolerates one half-float ULP above the half-float rounding of reference white. On mixed captures the SDR portions are encoded at the first selected HDR display’s reference white in the JPEG XR. Unchanged HDR data retains its absolute scRGB. Changed pixels in the JPEG XR are inferred from the rebuilt SDR values and cannot recover lost HDR highlights. The original GDI PNG remains durable and exact.png is published beside it. Pixel counts and window classifications are recorded in the shot log, meta.txt and Used.extra in the journal.

The library now signals GPU work after the original and journal commit. A single-display selection can start after the commit. With multiple displays the first stable selection determines which displays to read back. A confirmed selection that reaches a different display is sampled again subject to the confirmation deadline. Quiet shots start after the same commit. The interface repaints the existing image windows when the rebuild is ready, with one opaque upload per necessary display and one DwmFlush. The wheel hook is installed after initial controls are ready, immediately before pumping. In the tests, the reported gap measures time running code between waits. Scripted runs leave the hook disabled. Esc, Enter and four Space combinations are registered before the blit in the product. The test sampled only the two authorized spare hotkeys, registering and unregistering them six times per capture.

### Native HDR and hover checks

The FP16 witness presented known scRGB values at 240 nits (3× reference). The ordinary SDR witness was a separate GDI layered swatch. The late float conversion matched all 24,576 expected fixture pixels. The rebuilt picture had 23,168 exact pixels and 704 correct changed pixels from the table. The 704 changed saturated pixels were ambiguous and counted as guesses. Those were the only errors. The ordinary swatch changed by zero levels. An in-place repaint of that 256 × 96 image took 4.836 ms through DwmFlush. Capture to repaint took 47 ms on the pre-opened fixture device. No eye test was used to judge flicker.

| RGB expected | Key-time GDI |
| --- | --- |
| 51,51,51 | 89,89,89 |
| 65,81,99 | 111,136,165 |
| 120,72,117 | 198,122,193 |
| 235,235,235 | 255,255,255 |

The full desktop product selftest kept the overlay up for 450 ms. It closed before the durable-first repaint became available. The selected still export matched the rebuilt exact.png, with all 54,400 pixels unchanged between the two GDI samples. Of those, 6,691 differed between the hotkey GDI copy and the float conversion. The moving 64 × 64 square was the only changed area (4,096 pixels kept at their key-time colours). Test notice times after Enter were 212 ms still, 159 ms changed and 20 ms with GPU disabled. The test wrote to the export folder with the clipboard disabled. Full original durability took 458, 396 and 392 ms respectively. The GPU step added 205 and 210 ms in those successful cases. On an earlier loaded run the still shot reached the 300 ms confirmation deadline and correctly fell back. The measured active pump gaps in the successful full-desktop scripted cases were at most 25.329 ms, and the preceding loaded run reached 34.974 ms. [FP16 fixture](../../target/work/measure/fp16-final.log), [Product HDR run](../../target/work/measure/hdr-final.log), [Loaded product HDR run](../../target/work/measure/hdr-rebuild.log)

The native hover witness was placed under the current stationary pointer. With the normal cover the last hover was at 89 ms, the cover went up at 112 ms, and WM_MOUSELEAVE arrived at 122 ms. The cover closed at 247 ms. Windows sent WM_MOUSEMOVE at 253 ms and a fresh WM_MOUSEHOVER at 330 ms with the pointer still in place. The layered click-through cover retained the underlying native hit, and sent no leave during its 112–249 ms cover interval. The production overlay still receives pointer interaction in its own image window. The experiment changed no product window styles. The filter now skips WS_EX_TRANSPARENT by style only when combined with WS_EX_LAYERED. [Hover log](../../target/work/measure/hover.log)

### Warm option

Private memory and working set are from windowless test children before their first HWND. At 30 s and 300 s the standby samples were as follows. CPU elapsed is the Windows process accounting delta from Ready.

| Standby mode | Private bytes 30 s / 300 s | Working set bytes 30 s / 300 s | Idle child CPU ms 60 s / 300 s |
| --- | ---: | ---: | ---: |
| A, no GPU held | 1,462,272 / 1,495,040 | 9,379,840 / 8,589,312 | 0.0000 / 0.0000 |
| B1, device and duplication | 55,689,216 / 55,603,200 | 41,975,808 / 42,151,936 | 15.6250 / 171.8750 |
| B2, device alone | 56,455,168 / 56,422,400 | 41,549,824 / 41,771,008 | 46.8750 / 265.6250 |

| Design | Resident + standby private / working set after 300 s, MiB | Standby CPU 60 s / 300 s, ms | Key → pixels, min / median / max ms | Key → visible, min / median / max ms | Picture |
| --- | ---: | ---: | ---: | ---: | --- |
| A, durable original then rebuild | 3.99 / 16.23 | 0 / 0 | 25 / 34 / 53 | 55 / 73.5 / 101 | Exact on unchanged pixels, changed pixels inferred |
| B1, held duplication | 55.59 / 48.24 | 15.625 / 171.875 | 0 / 0 / 1 | 10 / 15.5 / 23 | Compositor GPU frame |
| B2, device only | 56.38 / 47.88 | 46.875 / 265.625 | 9 / 10 / 54 | 22 / 23 / 68 | Compositor GPU frame |

The totals add one read-only sample of the owner’s resident (2,691,072 private bytes and 8,429,568 working-set bytes). The A latency run used 30 fresh scripted children. B1 and B2 each used 20 captures in their own already-initialized process. Native B latency marks completion of a texture copy and DwmFlush on a direct GPU flip chain. “0 ms” is the millisecond counter’s truncation to below 1 ms. The GPU path takes DXGI’s first available desktop frame. Its exact present time relative to the key was not measured. A and B ran consecutively while other work was active, and their measurements have different amounts of window initialization and DWM wait. The six early key registrations on the spare-key proxy cost 18 / 26 / 78 µs including immediate unregister.

| 60 samples per condition | DWM CPU, percent of one core | DWM sum of engine percentages | Test child sum of engine percentages |
| --- | ---: | ---: | ---: |
| A, no open device | 10.430 | 0.965 | 0 |
| B2, open device only | 13.037 | 1.939 | 0 |
| B1, open duplication | 13.929 | 2.188 | 0 |

PDH read GPU Engine Utilization Percentage grouped by PID and Process % Processor Time for dwm. The 60-second samples ran in order A, B2, B1 on the same desktop. Previously started children remained windowless and idle during later conditions. DWM activity was higher during the warm conditions, but desktop activity and the other jobs varied, so these runs do not isolate a duplication-induced increase. No nonzero client GPU sample was observed. No mode change or lock happened during the tests, and every final GPU acquisition returned while the display was awake. [Warm trace](../../target/work/measure/warm.log), [A timing trace](../../target/work/measure/profiles.log)

Windowless warm test children use anonymous stdin/stdout pipes and create no resident mutex, library, clipboard output, or resident log. Other capture tests used separate throwaway directories under the app crate’s ignored target directory. All builds and executables used target/work. The fixture and warm presentation used windows owned by the experiment and never synthesized input. The owner’s running executables and processes were not changed.

Across a real desktop or display-mode switch AcquireNextFrame can return DXGI_ERROR_ACCESS_LOST. The experiment drops an invalid duplication and attempts a new open on the following key. A mode or adapter change also calls for fresh output enumeration and possibly a fresh device in a production variant. The device-only variant opens a fresh duplication at every key, while the device may still become invalid on reset. Sleep can yield timeouts even when the duplication opens. I did not induce a mode change, lock, unlock or sleep. [Microsoft AcquireNextFrame documentation](https://learn.microsoft.com/en-us/windows/desktop/api/DXGI1_2/nf-dxgi1_2-idxgioutputduplication-acquirenextframe)

### Failure and race coverage

The library worker wakes the interface on all exits, including panic after the pick. It drops the result sender before the wake to avoid a missed close. The clipboard path encodes the selected PNG, publishes the formats and signals the notice before writing exact.png or invoking WIC. The real clipboard was not accessed by any test. The same test output validates PNG bytes with a folder copy. The release and package checks below apply to the four owned crates only.

The worker panic test exited with FAILED in 513 ms, included the stored id and left a replayable unused original. The final publication-order run queued GPU work 8 and 6 µs after the original commit, and queued the copy-test notice before enhancement writes in both cases. Notices came 200 / 200 / 19 ms after Enter. The still and changed GPU steps took 240 and 225 ms after 402 and 418 ms to durable original. Release and Clippy passed, with 14 app, 24 capture, 6 draw, and 10 library tests passing. [Publication-order log](../../target/work/measure/hdr-order.log), [Worker-panic log](../../target/work/measure/worker-panic.log) Pure coverage includes SDR, ×3/clipped HDR, sub-two-level blended samples, exact matches, caret moves, a new highlight colour, contradictory table entries, a fully changed video patch, mixed displays, white at 244 nits and the early key registration set.

## Whole-tile reconstruction and early durable capture

Learned samples stay within one top-level window or the desktop background, separately on each display. Each channel collects its own 256 entries from GDI agreement and excludes input 255. The table rejects large disagreements at the same input and nonmonotone samples beyond a two-level tolerance. Interpolation is monotone. Neutral or too-sparse evidence cannot activate HDR calibration, and near-identity blends keep A on changed tiles. The report marks window bounds with an HDR-presenting table. The 64-pixel tiles follow the display origin. A changed pixel, or a clipped channel in an HDR-calibrated window, keeps A for the entire tile. Its regions may be calibrated independently. “Clipped kept” counts channels, and a corrected tile uses a table in at least one region. Export records each intersecting tile only once.

The reconstruction has a 150 ms budget and exits through the original on expiration or a Rust unwind. The preview does not own a scoped join. Confirm stops its pending work, and a completed calibration can be cropped without rebuilding. All overlay displays are repainted together when the late reconstruction succeeds. A missing or SDR image uses the corresponding original DIB. A failed upload is diagnostic and restores the original frames where possible. The preview submits without waiting for a compositor refresh in the message pump. Harmful display changes are still handled by the ordinary overlay close path.

Above-white conversion scales RGB by the maximum channel before applying sRGB, preserving hue above the tolerated white boundary. The JPEG XR normalizes SDR and every HDR display to the first selected HDR display’s reference white. It preserves source half words on eligible pixels from that reference display, and normalizes others in linear light. There was no physical multi-display test. The native hover probe confirmed that the test WS_EX_TRANSPARENT window with no layered style was itself the WindowFromPoint hit, so the product still allows it.

The original writer starts after BitBlt and the GDI batch flush, before sampling or setting up overlay windows. It holds a read-only reference to the DIB and commits a valid sRGB original.png in a fast uncompressed form, next to the journal record. The usual compressed PNG atomically replaces it after Done. If compression fails, the fast PNG remains readable. Metadata is best-effort and appended after the capture. Invalid pending files are quarantined, and maintenance is after delivery. The normal commit replays the journal once for the next ID, and uses its last byte for appending. Recovery reads the journal only if there are valid abandoned reservations and reuses its replay for the pass. The fallback for a missing local date is 1970-01-01, which is logged.

GPU startup still waits for the original commit. Quiet capture allows 300 ms from readiness to start the GPU step. A known interactive confirmation with less than 130 ms left skips starting the device. An already running worker may only yield after its current native call. Done is flushed before notification fading, including when the clipboard-ready notice was shown earlier. All tests disabled clipboard writes.

The final FP16 card had 24,576 pixels. The result matched 18,688 exactly, with all 5,888 differences at clipped channels retained from A. There were zero errors on unclipped pixels, zero changed levels in the ordinary SDR swatch, and zero errors in the late float conversion alone. At 240 nits, GDI gave 89/89/89 for 51/51/51 and 111/136/165 for 65/81/99. The small native fixture reached repaint in 68 ms and spent 5.611 ms uploading and flushing. One full-desktop preview in the earlier instrumented run completed 478 ms after the key. [FP16 fixture](../../target/work/measure/verified-fp16.log), [Native hit test](../../target/work/measure/tile-hover-final.log)

| Ready standby with GPU enabled, n=20 | Min / median / max ms from key |
| --- | ---: |
| Pixels held | 22 / 24.5 / 29 |
| First visible | 50 / 54 / 63 |
| Original durable | 102 / 106.5 / 120 |
| GPU readback available | 319 / 345.5 / 424 |

All 20 timing shots saved the rebuilt picture. The app started each shot with a fresh ready process and no other test or build running from this task. A fallback idle timer incorrectly reported sleep even while the fixture could acquire FP16, so the final scripted test passed MDCAP_GPU_VERIFIED_AWAKE=1 only after a successful real FP16 capture. This verification hook requires a clipboard-disabled script. The first-frame trace and the GPU outcome are collected in the same run. [GPU-on timing](../../target/work/measure/verified-visible.log)

| Scripted confirm after first visible | Rebuilt export, out of three |
| --- | ---: |
| 150 ms | 3/3 |
| 300 ms | 3/3 |
| 450 ms | 1/3 |

The two 450 ms fallbacks coincided with durable-original outliers of 242 and 512 ms. One quiet display shot took 115 ms to durability and 354 ms to GPU availability, with no aiming window. Its full-desktop export used the rebuilt frame. Injecting a reconstruction panic produced a successful GDI export. An invalid layered upload logged a repaint failure and still returned Done with a saved GDI export. Metadata, layout, date and flush diagnostic injections still produced originals and exports. The closer-to-key schedule is supported by the HDR selftest. Its final replay stopped at the awake fixture gate when FP16 acquisition timed out at 400 ms, so the matrix above is relative to first visible. The arithmetic, cancellation, preview wrapping and multi-output coverage tests ran without a real GPU dependency. [Confirmation tests](../../target/work/measure/verified-hdr.log), [Quiet test](../../target/work/measure/verified-quiet.log), [Final awake check](../../target/work/measure/key-clock-fp16.log)

A crash-isolated GPU helper would likely add roughly 20–35 ms of launch and handoff on this PC, based on the earlier 18–30 ms replacement-to-ready sample plus an allowance for shared-memory setup. A windowless process adds roughly 1–2 MiB of baseline private memory. The existing roughly 53 MiB GPU footprint moves to the helper. Map the 38 MiB FP16 and 19 MiB comparison image into both processes instead of making second private copies. These are estimates and no helper was built.

The four relevant suites passed 17 app, 28 capture, 6 draw and 11 library tests. One draw specimen remains ignored. Clippy and release build passed under target/work. No production tray process, clipboard format, registry value, display setting or root release binary was changed.

## Follow-up review

The rebuild now accepts saturated GDI channels in a still HDR tile when the corresponding converted GPU channels reach the inverse white threshold. Changed tiles keep the existing rule for clipped channels, and unseen non-clipped channels interpolate toward the threshold. The synthetic white-page fixture recovered every #E0E0E0 and #0066CC pixel at 240 and 244 nits. The tail regression maps a changed GDI level of 240 to 147 when the highest observed entry was 200 → 122. The native FP16 fixture now includes 960 pixels of white, light grey, and link blue in a still tile.

The original records the sampled foreground application, caption, and pointer when available. The description fills missing metadata by key. The existing journal format carries any late app or title in the final Used record’s extras. The fast and compressed PNGs share the same saved display coverage, and the candidate is decoded and compared against the durable file before publication. A mismatch preserves the durable file and is logged. Capture-local temporary files and quarantined reservations have a 24-hour grace period. The scan runs during shot startup once the original is durable, and again during post-capture maintenance.

GPU work starts with the pointed display or the initial selection. Selection movement adds new displays as needed. Individual acquire failures leave those displays on the GDI image, including in mixed selections. The capture skips new work when a known confirmation deadline leaves less than 240 ms, based on the previously measured 205–240 ms cold path. Cancel and deadline fallback release each outstanding job’s guard. The guard is checked before device creation, between acquisition calls, and through readback. A driver call already in progress runs to its next checkpoint.

### Measurements

The FP16 fixture reached its 400 ms acquisition timeout on the interactive desktop. In the 20 ready-standby shots, GPU work was enabled, but Windows reported about 31 minutes of idle time against a five-minute display-idle limit, and every shot used GDI. No new native FP16 accuracy or awake-GPU timing was obtained. The scripts used anonymous pipes, spare keys for registration timing, throwaway library and folder paths, and disabled the clipboard. [FP16 trace](../../target/work/measure/re-review-fp16.log), [Standby trace](../../target/work/measure/re-review-visible.log)

| Ready-standby run, n = 20 | Min | Median | Max |
| --- | ---: | ---: | ---: |
| Key to pixels (ms) | 23 | 31.5 | 40 |
| Key to visible (ms) | 42 | 55 | 68 |
| Key to durable original (ms) | 100 | 110.5 | 160 |
| Library reservation (ms) | 18.3 | 19.0 | 54.4 |
| Fast PNG conversion and encoding (ms) | 14.6 | 15.5 | 18.2 |
| File writes, flushes and directory sync (ms) | 34.5 | 35.8 | 48.2 |
| Journal append and flush (ms) | 6.1 | 6.2 | 6.4 |

In the earlier 450 ms confirmation run, the successful shot committed at 146 ms and got its GPU frame at 399 ms. The misses committed at 242 and 512 ms and produced no timely frame. Those logs timed whole commits, so they cannot attribute the delay to an individual file or flush. The 512 ms case also saw a 268 ms gap between interface message pumps. In the new run, the 160 ms outlier spent 54 ms in reservation and 48 ms in file writes and flushes. A user can see this variation when storage or scheduling is contended. The GDI original remains durable when the rebuild deadline expires. [Earlier confirmation trace](../../target/work/measure/verified-hdr.log)

## Cleanup and display interest

Once the child has sent Done or Failed, it gives worker shutdown and one background library recovery pass a shared 50 ms grace period, before a notice is held or the card is shown. A later capture can retry a scan interrupted by process exit. The library worker describes and compresses this capture's original and then one adopted one, beside the notice or the card.

The resident is told before the user reads (`Told` in `shot.rs`, `shot/staying.rs`): a notice of a problem or the card may outlive the ten seconds a finished child has, and must say so. A deletion from the card waits for the worker first, because a capture that is still being written counts as in use. `LiveNotice::hold` says `staying notice` only once the worker is done, and gives up the GPU markers and the foreground announcement with it: the resident may then end the process at any moment. A window that comes up by itself where the pointer rests (`chrome::Arrival`: the mode bar, the card) takes no press until the pointer has left it.

An aged quarantine marker can identify an orphan even when its contents are unreadable. Recovery removes the folder only when its ID has no journal record or pending reservation and all files in the folder belong to the capture writer and are at least 24 hours old. A recognizable torn record leaves only matching uncertain IDs deferred. Journal damage that makes the ID lookup unsafe is logged and retains the markers. A folder error is logged and the scan continues with its siblings.

The pointed display starts as the only speculative GPU target. A 100 ms dwell on a different display replaces that request. A speculative start waits for retired work on the same display and pauses when two retired jobs are still outstanding. During a drag the selection controls which displays get jobs. Regression tests used synthetic display geometry and cancellation checkpoints. Live GPU handoff and timing were not measured while the display was expected to be asleep.

## Interrupted capture commits

The library recovery pass validates the whole original PNG while holding the pending reservation and leaving the journal unlocked. When the PNG is complete, recovery finishes the interrupted commit under the same ID using the PNG dimensions and the metadata that survived. It flushes the journal and clears the reservation. A separate compression request survives interrupted maintenance. Recovery can also adopt a complete original found by a quarantine marker. It checks the journal again before appending and preserves folders named by torn or deleted records. An undecodable original and the rest of its folder move intact to the library’s damaged area under the existing grace rules.

After Done, maintenance can compress one adopted original within a separate three-second exit budget. The estimate reserves 200 ms for setup and I/O and 100 ms per megapixel for encoding and verification, using the larger of decoded pixel count and file size divided by four. A PNG that already uses compressed blocks or carries the completion tag skips encoding. Maintenance verifies the decoded pixels and atomically publishes the PNG with the completion tag, so an interruption before request removal can be retried without another encode.

Maintenance flushes an attempt record before starting the encoder. A timeout records the observed time for the next estimate. If the child exits before recording elapsed time, the request still carries the attempt and its allocated budget. After two aborts, maintenance logs that it kept the original and removes the request. It also discards unusable requests and requests without a live journal capture, leaving in-flight reservations for recovery.

One exit guard covers successful deliveries, early errors, and panics after the shot becomes durable. The usual recovery starts after the fade. On an early exit, recovery starts after the capture scopes unwind and waits for interrupted GPU work within the same 50 ms grace. Date-shaped files outside the capture folder layout are ignored. Tests cut the Created append at every byte for both the fast and compressed originals, then recovered twice and checked that the pixels and ID survived with one creation record.

## Overlay controls and live aiming

The aiming overlay paints an 11 × 11 loupe with the centre colour in hex and the pointer's device coordinates. C copies the hex value through the clipboard worker. The loupe moves to a quadrant with room and hides once there is a selection.

What the overlay shows is made in three steps. `shot/aim.rs` keeps what is aimed at, `shot/chrome.rs` the controls (mode bar, dock or text bar, menus) and `shot/scene.rs` turns both into sprites, without a window. A sprite that did not change keeps its serial, and `mdcap_capture::Overlay` does not present it again. `Stage` decides what a paint may contain: the first one has the frame and the crosshair only, words follow after 12 ms and the bar after 120 ms. The recording picker uses the same scene through `Host::Record`; pins and scrolling capture add a cell to `modes.rs` and to the delivery cells in `annotation.rs`.

Window picks apply the DWM corner preference at the window's DPI, using the 8- and 4-pixel Windows 11 radii. The exported PNG and HDR selection share the mask, and a manual edit of the rectangle clears it. Fullscreen, maximized and layered windows use square corners. Frames that meet two work-area edges use square corners as a proxy for snap state. DWM exposes a preference, so custom frames and manually flush windows can differ from the estimate. [Windows 11 geometry](https://learn.microsoft.com/en-us/windows/apps/design/signature-experiences/geometry), [DWM corner preferences](https://learn.microsoft.com/en-us/windows/apps/desktop/modernize/ui/apply-rounded-corners)

Shift+Esc takes the specific discard instruction in the design literally. It appends a deletion record and removes the original, with the ID reserved in the journal. Escape keeps the unused original. The resident's existing Ctrl+Shift+PrtSc row sends LastRegion/Quiet. The child reads the newest used screenshot selection from the journal and clips it to the current virtual desktop. L uses the same rule while aiming. A quiet repeat with no suitable region reports a failure.

The quiet thumbnail appears for three seconds at the lower right of the pointer display's work area. Dragging offers the saved PNG to the shell. Clicking has no effect until the screenshot editor is built. The palette and thumbnail come from the same picture that was saved. Tests exercised the thumbnail with clipboard access disabled.

Tab queues Windows Graphics Capture until the original is durable and the capture device supplies frames. Live aiming uses invisible pointer targets and keeps the selection frame. Confirmation takes a live sample, and Tab again freezes a fresh GPU sample. The hotkey-time original remains in the library and the live selection goes to exact.png, with JPEG XR for above-white samples. Live failure stays on the available picture or reports a failed live confirmation. Window geometry is sampled at the hotkey, including when a window is picked later in live mode. WGC border visibility follows the platform's permission for the borderless request. The live transitions and crop logic were tested headlessly.

With a ready standby child on this PC, 20 GPU-enabled scripted shots measured 29 / 34.5 / 60 ms to pixels and 49 / 56.5 / 86 ms to visible, min / median / max. The previous visible median was 55 ms. The 86 ms shot spent 60 ms in BitBlt. Windows reported roughly 110 minutes of idle time against a five-minute display timeout, so all 20 used the GDI fallback. A native live capture and its border, visual corner matching, editor interaction and dragging into other programs remain unverified. [Standby trace](../../target/work/measure/m1-overlay-standby.log)

Four additional native scripts passed for a window pick, the quiet thumbnail, last-region replay over standby stdin and explicit discard. The quiet runs skipped the aiming overlay. Discard left a journal tombstone and removed the original. The scripts used throwaway folders and left the clipboard alone. [Overlay cases](../../target/work/measure/m1-overlay-cases.log)

## Overlay review follow-up

Live and refrozen confirmation writes and flushes `exact.png` and records it as the confirmed picture before putting any pixels on the clipboard or exporting a folder copy. The hotkey original is retained. A failed commit returns Failed with the capture ID. A failed or late live sample records the reason and uses the available frozen rebuild, falling back to the hotkey pixels. The capture worker maintains the latest WGC frames without sleeping once per display at confirmation. A window crop uses the geometry collected when the latest frame group was retained. Multi-display frame times can still differ by a refresh.

WGC starts with the default on-screen border and reports its first frames before requesting borderless access. Capture continues while the request is pending. A grant switches the running sessions to borderless when Windows permits it, and an explicit refusal restores the previous frozen view. Unavailable access keeps the default border. Microsoft's supported borderless path requires `graphicsCaptureWithoutBorder` in a package manifest and user consent. The standalone Win32 manifest cannot supply that capability, but the R5 gate (`crates/mdcap-media/NOTES.md`) found that on the reference desktop an unpackaged exe was answered `Allowed` and the border disappeared (zero yellow pixels on screen against 9,967 in the control). That is one machine, and the answer may come from a consent given earlier; it is not known to hold on a clean profile, so the bordered fallback above stays. The capture child would need package identity through full MSIX or a signed external-location (sparse) package. Packaged consent was not exercised. A failed DWM corner preference query uses square corners. [Windows borderless capture access](https://learn.microsoft.com/en-us/uwp/api/windows.graphics.capture.graphicscapturesession.isborderrequired), [External-location package identity](https://learn.microsoft.com/en-us/windows/apps/desktop/modernize/grant-identity-to-nonpackaged-apps)

Escape and Shift+Escape restore the selection from before an active drag or resize. Discard leaves a retry marker if directory removal fails. Recovery requires a complete deletion record before following it. Last-region replay uses real monitor intersections and records the monitor interface ID, origin and DPI of the display with the largest share of the selection. Repeat scales logical offsets around that monitor if available. If the physical result intersects no display, quiet repeat opens the normal aiming overlay with a notice. Class filtering keeps windows from earlier mdcap children out of picking and rebuild tables.

After Done, the thumbnail, current and adopted-original maintenance, and bounded recovery run in Windows thread background mode for CPU and I/O. The cadence test gives each child a ready standby handshake, uses one isolated library per cadence, and shows scripted click-through thumbnails for three seconds to exercise post-Done overlap. It disables clipboard access and sends no system input.

| Cadence, 20 shots each | Shots overlapping a prior child | Key to pixels, min / median / max (ms) | Key to visible, min / median / max (ms) |
| --- | ---: | --- | --- |
| 1 s | 19 | 34 / 37.5 / 42 | 59 / 66 / 76 |
| 5 s | 0 | 33 / 38 / 45 | 58 / 67 / 80 |

The visible median exceeded 60 ms at both cadences. The two runs measure the build with background scheduling enabled. The Windows idle timer was over two hours, so all 40 shots used GDI and none exercised native GPU frames. [1 s trace](../../target/work/measure/overlay-review-shared-1000ms.log), [5 s trace](../../target/work/measure/overlay-review-shared-5000ms.log)

The final native smoke run saved a new selection from the regular toolbar after replay was given a wholly off-display region. The same run passed the window, quiet, on-display replay and discard cases. Workspace tests passed 587 with three existing skips. Clippy and the release build passed in `target/work`. No capture processes remained. [Overlay review cases](../../target/work/measure/overlay-review-cases.log)

## Display pieces and hidden standby windows

The cleanup test expected a background worker to start within the production 50 ms deadline. Under load the worker can start after its deadline and drop the sender without walking the library. The receiver can still read a queued message after the sender exits. The test now observes the GPU check with a channel handshake, and a separate test checks that an expired worker defers the walk. The production deadline is unchanged.

The journal stores each captured monitor piece with the monitor ID, original origin and DPI. A repeat relocates and scales each piece on its monitor and clips it there. The union supplies the PNG canvas. SDR, rebuilt and live output leave the rest transparent, even when a different monitor now fills part of that canvas. An ordinary geometry edit replaces the repeated shape with a normal rectangle. Older records supply a physical rectangle and may have one anchor. Those still replay, using that single anchor when available.

The hidden `--precreate-overlay` experiment creates the capture-excluded image and shade windows before Ready. It leaves them hidden and only uploads the capture after the hotkey. It is off by default and requires an isolated standby run with clipboard disabled. The benchmark used 20 shots per arm, interleaved in alternating pair order at five-second intervals. A separate pair of parked children supplied the 30-second private-byte measurements. [Interleaved trace](../../target/work/measure/standby-hidden-ab.log)

| Standby windows | Private bytes at 30 s | Key to pixels, min / median / max (ms) | Key to visible, min / median / max (ms) |
| --- | ---: | --- | --- |
| Created at the key | 1,413,120 | 32 / 36 / 48 | 54 / 61.5 / 126 |
| Pre-created hidden | 58,642,432 | 31 / 36.5 / 44 | 42 / 46 / 58 |

The hidden pair cost 54.58 MiB of private memory. The 126 ms baseline outlier spent 59 ms creating the image window. Both arms took the GDI path because Windows had passed the display idle timeout. The earlier independent timing put the working and HEAD builds within roughly a millisecond at the median.

Ten consecutive full workspace runs each passed 594 tests with three existing skips. Clippy and the release build passed in `target/work`.

## Standalone live capture

The first Tab script produced a live frame and committed it before a native crash. The debugger caught a WGC worker executing `GraphicsCapture.dll` after Windows had unmapped it. The shot process now pins that system module for its lifetime. In the final standalone script, WGC went live 325 ms after the first overlay frame, saved the confirmed live PNG and exited successfully. The overlay was up for 449 ms, with zero activations, no clipboard access and no remaining capture processes. [Native trace](../../target/work/measure/live-trace-20261205034747501/native.log), [Passing script](../../target/work/measure/live-border-verified-20261205034855682/script.log)

The capture child now waits on the native WGC thread handles after sending Done or Failed. All workers share one 500 ms wait budget, including native thread teardown. If a worker misses it, the child logs the timeout and terminates itself with the already-reported exit status. The next standby can start as soon as the resident receives Done.

Ten standalone Tab scripts each saved a live sample and exited normally. Tab to first WGC frame was 205.7 / 218.8 / 230.7 ms (min / median / max). The longest overlay was 460 ms. There were no errors, forced exits, Windows Error Reporting events, activations or capture processes left. The scripts disabled clipboard access and used isolated folders. [Script traces](../../target/work/measure/live-shutdown-10-20261205035612542)

## Recorder R14b

- The reservation records the selected display bounds or the clamped physical region. The
  media worker takes both reservation journal locks under a shared five-second deadline, and
  the control pipe stays responsive while it waits.
- The process waits for outstanding effects to settle. On failure, Quiesce drains the file
  queue before the process exits. Stop sends a drained take with no samples through
  DiscardEmpty, which verifies the part, journals Deleted, and removes the reservation files.
- The Finished entry records drops by cause. WGC coalesces count at the uncapped display rate
  or when the discarded picture was due. The encoder has a five-millisecond input-credit wait
  before a live frame is dropped.
  A refused borderless request leaves the capture running and emits a warning.
- While tray recording start remains disabled, `mdcap-app record` requires an explicit `--library` path.

### Recorder R14c

- Low disk stops admission and finishes with the DiskLow notice. ItemClosed and
  GeometryChanged stop with TargetClosed. DeviceLost and encoder errors enter Quiesce.
  Without a discard intent, Quiesce tries to drain an unfinished encoder when the disk
  is writable and finishes the buffered mux fragment even when encoder drain fails.
  Stop and Quiesce drain the file queue on the media worker while forwarding durable
  acknowledgments. A watchdog abandons the file worker after the stall interval passes
  without progress, even if the disk was healthy when the drain began.
- A failed write publishes only through the file worker's last acknowledged byte boundary.
  A salvaged clip is journaled as Finished. Its Failed control snapshot carries the
  measured publication duration in `kept_100ns` for the tray. A failed discard has its
  own notice, including the kept duration when publication succeeds. If publication cannot
  complete, the part or clip and recording marker stay available for recovery.
- The display watcher queries DisplayConfig once a second off the media thread. It
  follows the recorded device path across desktop rearrangements and keeps the previous
  SDR white on a lookup miss. Resolution or orientation changes and two consecutive
  snapshots without the device stop the take.
- Confirmed discard writes a separate recording-discard intent while holding the lease.
  Deleted precedes removal of the part, clip and metadata. Other files in the folder are
  preserved. Empty discard performs the same transaction after verifying there is no media.
  Cleanup retires the recording marker before removing the intent. Recovery replays
  the intent and checks for Deleted before handling media. A failed discard keeps its
  lease for retry. Pipe disconnect does not confirm a discard.

### Other open R14a review items

- Exercise the control-loop exit flush with a connected writer and a pending final reply.
  Passive watchers now stay connected through the terminal flush.
- Verify pipe connection and SID checks across normal and elevated tokens for the same user.
- Deliver the protocol error for an over-long frame before closing its connection.
- Map `WaitNamedPipeW` failures using the actual Windows error, including a disappearing pipe.
- Wire the `mdcap` recorder role dispatch called for in R14a.

## Recorder picker client (R18b)

The recording picker connects to the per-user recorder pipe or starts an `mdcap-app record`
after the frozen overlay is visible. Pipe I/O is off the overlay thread. The picker retargets
the recorder and waits for its reservation status after Accept; cancellation waits for its
reply. A lost or failed recorder closes the picker with a notice. A zero monitor ID is never
armed, and a countdown freezes the choice. The scripted self-test uses a separate recorder
instance and stops its accepted take.

The picker sends a snapshot heartbeat every ten seconds while armed. Successful frames from
the picker refresh the recorder's 30-second abandonment deadline; a disconnected or dead
picker is still cancelled. The picker owns the countdown and clears that option in Accept, so
the recorder must not count down again. Until the tray is wired, recording requires
an explicit `--library` path. The overlay hides immediately on Accept or Cancel and the picker
waits off-screen. A queued Accept expires before the picker deadline; once sent, the picker
waits for reservation or for a Stop acknowledgement, so a slow reservation cannot leave a
take running after a timeout notice. Heartbeats stop if the UI stops pumping events. Recorder
processes break away from the resident's kill-on-close job and inherit no handles.

Headless tests exercise the client against the recorder host and a private SID-checked pipe.
No live overlay or end-to-end media capture was exercised for R18b.

R19 follow-up: a watcher attached to a terminal recorder currently keeps it alive and can
delay a new picker. The R19a branch changes watchers so they do not keep terminal recorders alive.

## Held GPU frame

The standby child sends Ready before it touches the driver. A background thread assesses faults and classifies attached outputs under a transient crash marker, so a crash in native enumeration is counted. An SDR-only topology retains no marker, creates neither a device nor duplication, and the shot records `held=sdr`. For HDR the thread builds the D3D devices and DXGI duplications (`Warm`) of every adapter first, so a second adapter's device creation does not spend the copy's time bound, then copies one current image of each HDR output into a texture of its own: a GDI copy of the output hashed per 64-pixel tile, acquire, release the pointer-only first frame, acquire again in waits of at most 20 ms (at most 100 ms of waiting over all outputs), `CopyResource`, release, and a second hashed GDI copy. The texture is kept only if both GDI copies hash the same in every tile (`settle`); only the hashes are kept (`prime_unsettled` counts dropped copies, `prime_gdi_us` the GDI time). Nothing runs after that until the key. At the key the child uses the build only if it has already finished. One held-open `gpu-start-*` marker in `<library>/standby` records classification, build, acquisition, readback and release phases and marks the idle phase. Two closed active-phase markers of this version younger than seven days make later children skip holding (`held=degraded`); idle markers do not count. Old markers expire; successful readback does not clear prior faults. `status.txt` records policy eligibility or degradation, not proof that holding is active.

The GDI BitBlt comes first, then the durable writer is spawned. The held acquisition runs on the standby worker while the overlay opens, and its result is collected off the interface thread with a 60 ms deadline. Native resources remain on that worker, including when the caller cancels or rejects the result. A timed-out acquisition can still hold its duplications; a cold rebuild waits until the acquisition reports completion, otherwise the GDI original is used. Readback is bounded by the confirmation deadline; cancellation is cooperative. The held frame is used only for a selection touching HDR. SDR selections keep the GDI picture. A driver crash is still process-wide and can happen before the original is durable: the writer is started, not durable, when the held acquire runs, and the standby-start copy runs before any key (a key pressed while it still runs shares the child with it). Nothing here guarantees that a driver crash cannot lose a screenshot; moving the driver work to a separate process is needed to contain it. Cancelled shots do not necessarily record a held outcome.

At the key one `AcquireNextFrame(0)` per output decides (`at_key` in `warm.rs`): a timeout or a true pointer-only frame (`LastPresentTime` and `AccumulatedFrames` both 0) means nothing was presented since the startup copy, so the copy is used; an image presented no later than the key is used instead; an image presented after the key, or a frame without an image whose metadata is mixed (a present time with no accumulated frames, or the reverse), leaves that output without a key-time image (`held=no-frame` if it is selected). The cold path still never takes any frame without an image as the screen. Without a startup copy, nothing new is `no-frame` as before. The picture line records each HDR output's display and source, separated by `;`, as `held_source=DISPLAY1:copy;DISPLAY2:after-key` (sources `copy|fresh|after-key|unclear|copy-after-key|no-copy|lost|failed`; `copy-after-key` is a startup copy presented after the key's timestamp, which cannot be the key's screen) and the copy's cost (`prime_us`, `prime_copy_us`, `prime_gdi_us`, `primed=copied/tried`, `prime_unsettled`; memory deltas with `MDCAP_PROFILE=1`). A startup copy is never used unchecked. `KeyFrame::unproven` lists every staged HDR output that is not a frame acquired at the key (`stage_pick`: only `Fresh` is exempt), so nothing can skip the check by being left off a list. On the library worker, once the original is durable and before any GPU read, `HeldLease::verify_copies` hashes the GDI original's tiles over the whole output (the owner chose whole outputs: the held preview shows whole outputs, and a mismatch means the duplication missed a present there) and requires them to equal the standby-start hashes exactly. A mismatch, a missing record or an unchecked copy makes `HeldJob::select` record `held=copy-mismatch` without reading, so the rebuild starts at once as for `no-frame`. Comparing the FP16 copy with GDI instead does not work: DWM blends the HDR composition in linear light and the GDI composition in gamma space, so icon edges, shadows and rounded corners always differ (all 30 used real-desktop shots of the measurement did). Blind spots, each of which also needs the duplication to have missed a present: a change only above SDR white (GDI clips it too, so the HDR result could keep an old highlight intensity), a change that comes and goes around the acquisition within the up to about 100 to 150 ms between the two GDI copies, and 64-bit collisions. A change on the output (a clock tick, say) is normally a present the duplication reports, so the key takes the newer frame and the copy is neither used nor checked; `copy-mismatch` means GDI changed while the duplication reported nothing new. `MDCAP_PRIME_ACQUIRE_ONLY` (measurement only, unset by default) primes by acquire and release with no texture and no GDI copies (`prime_mode=acquire-only`). There is no display-state notification: a copy made stale while the display was off differs from the GDI original unless the original shows the same picture, and then the saved picture is no staler than the original. The cold path logs pointer-only and mixed-metadata frames apart (`pointer_only=`, `unclear=`). On a desktop that is presenting continuously a present between the key and the acquire (about 29 ms after the key) still makes `held=no-frame` likely. Harness: `docs/gpu-standby-held-measure.ps1`.

R25 export keeps the original library clip. A whole-range export streams a new copy; a trim
starts at the preceding keyframe and ends at the latest decode-safe picture boundary. The
editor shows both bounds and marks the actual start. The worker stages a hidden sibling in
Videos/Screen Recordings and publishes a unique name after flushing; cancellation removes
its stage. Closing hides the editor, requests cancellation, and waits up to three seconds for export cleanup; abandoned unlocked stages older than five minutes are reclaimed on a later export. The completed stage is made visible immediately before publication, so a crash cannot leave a hidden published export. AAC packets are selected by packet start, so the first overlapping packet may be omitted; presentation edits limit the trailing packet to the video end.

## Middle cuts (R27)

The trim keeps a sorted list of kept pieces (`mdcap_model::trim::Trim`); `I`/`O` and the
handles move the outer edges and keep the gaps inside. `Shift+I`/`Shift+O` mark a piece at the
picture on screen (start at its in edge, end where it stops showing), `X` cuts it (refused if
less than 10 ms would stay kept), `Shift+X` restores the cut piece under a paused playback
position, and every change is one undo step. `cuts.txt` is written as `mdcap-cuts 1` for one
piece, so 0.2.0 still reads it, and `mdcap-cuts 2` with one `keep` line a piece otherwise;
0.2.0 sets a v2 file aside as corrupt on its next save. On opening, each piece's start is moved
onto the first picture at or after it (ends are kept as saved; the editor only writes ends on
picture boundaries), and pieces that then touch are joined.

Playback seeks to the next piece when it reaches a cut, so a moment of the cut sound can play
before the jump (sound is still muted only outside the outer edges). Export resolves each
piece to its preceding key frame (`FrameBoundaries::resolve`), so a cut can come out shorter
than marked and pieces that meet after that are joined; the strip dims what is actually left
out and marks each piece's real start. Sound packets keep their distance from their piece's
start; the last packet of a piece is not split, so the next piece's first packet can follow
it early or late by up to one packet (exact audio splices are deferred). Open-GOP leading
pictures of a piece after the first are copied with it and can show just before the splice
(not seen in mdcap's own recordings, which use closed groups).

Checked on Windows CI: the app's unit tests, an export byte-compared with the mux cut, and an
ffmpeg decode of a two-piece cut of a real recording. Still to check on the owner's PC: the
keys in the editor, playback over a cut (and how much cut sound is heard), and one export of a
real recording played in the usual player.

## Delay, presets, freeform and the pointer

`shot/delay.rs` runs before anything else in `take`: no copy, window list or overlay exists until
the countdown is over, and its end becomes the capture's key press. A delayed run therefore has
the same path and the same timings as an ordinary one. Without a delay the function is not
entered. In a standby child the countdown reads the resident's lines itself; the reader thread
ends with the child.

`shot/aim/arm.rs` holds what a press does other than select. While a preset or an outline is
armed there is no selection, no hover outline and no loupe, and the selection that was up is kept
to be put back. Settings are read after the picture is taken, so the presets add nothing before
the copy. A preset that does not fit is not placed, and an unknown name in a key row turns a
quiet capture into one aimed by hand.

A freeform selection is a rectangle with an `Outline` beside it, cut in `Snapshot::compose` for
the overlay's own picture and in `write_shot` for the rebuilt one and the half-float pixels of
the HDR original. Both use `Outline::apply`, and so does the library when it reads the capture
again.

`shot/annotate/pointer.rs` keeps the pointer that was read with the window list. It is cloned
after the first paint and encoded at the first `P`. Until the selection is frozen it is a tile
of its own; then it becomes the lowest object of the session. The session and the editor share
`annotation/pointer.rs`, and the pixels are painted by `mdcap-library`'s
`annotations/pointer.rs` in the one composition.

## Text mode

`recognise.rs` holds the mode (`TextMode`): the running or finished reading, the open card and the
document it was read from. `mdcap_recognize::Reader` is the pure model under it and is tested on
any system. `recognise/helper.rs` is both sides of `mdcap-app codec --recognise`,
`recognise/draw.rs` draws over the picture, `recognise/open.rs` is the only place that hands a link
to the shell. The hosts are `ui/recognise.rs` (editor) and `shot/recognise.rs` (overlay, a child
module of `shot/annotate.rs`, because it works on the frozen selection and its layer).

- A result is taken only while the host's document equals the one the picture was made from. The
  editor also drops it with the viewer, so another capture, a reload or a close cancels it. Drop
  cancels the token, and the helper ends within its 10 ms poll.
- The overlay draws the boxes into its annotation layer row by row, not as controls: each control
  is a window. Only the rows of boxes that changed are repainted.
- `Leftover` is what Redact all could not cover, as marks. The mode is over by then, so the hosts
  hold it (`Viewer::leftover`, `Edit::leftover`) and draw it where the mode's marks were. It is in
  the overlay's layer only as marks, never in the picture that is delivered.
- The picture is an `Arc` in the viewer, the preview cache and the overlay's snapshot, so `Ctrl+T`
  and Copy take a share. The cache draws through `Arc::make_mut`.
- `sensitive/wrapped.rs` joins lines after each was checked alone. It decides per match from the
  joined text and the lines' boxes; its tests break every kind of item at every place.
- On the overlay the wake for a finished reading comes through `Event::Wake`, as every worker's
  does. `Woken::Close` becomes the user's own close key.

## Updates

`ui/updates.rs` has the updater's workers, `updates_page` in `ui/settings/rows.rs` its page; the words and what a press may do are
`mdcap_update::Model`'s, which a test drives without a window. The settings page hands it its own
actions and notes, and `ui/closer.rs` looks after each note and each event what is due
(`Shell::update_due`): that is where a close waits for a stroke in hand, and where "Stop", wherever
it was pressed, takes a waiting one back (`update_withdrawn`). That close is `Closer::Update`: it
retries a save, but neither warns nor discards (`Viewer::update_requested`), and one that fails is
taken back. `take_back_close` asks the preview for its picture again, because its answers are
dropped while the window closes. `close_for` and `close` count the pins first
(`update_costs_more`). `output_close` is the close that waits for a copy, save, drag or pin, the Library's
(`library.taking`) included. A close that stays undone shows the open capture (`Shell::show_why`),
for the user as well: the reason is in an info bar that only the capture's own view has, and
unseen, the next close would discard. The window's bar is `Updates::bar`, made a `Topic::Update`
notice in `wanted_notices`; its button is `Shell::press_update`.

`update.rs` has the two processes. The runner is recognised before anything else in `main`,
because it must not hold the launch gate Setup takes. The window's process keeps the updater's
lock (`update\lock`) until it has ended (`hand_over` makes the runner's arguments), and the runner takes the lock first, so "the window is
gone" needs no process id. `winhttp.dll` is a delayed import (`build.rs`); `tests/update.rs` checks
that in the MSVC build.

## Pins

`pin.rs` is the role and owns the windows; `pin/work.rs` is everything that touches a file, the
clipboard, a dialog or a process. `mdcap_model::pins` has the rules (steps, limits, the visible
place, the saved text), `mdcap_draw::pin_picture` the pixels, `mdcap_capture::PinWindow` and
`PinHost` the Win32 side, `mdcap_library::PinStore` the saved state, `mdcap_proto::pins` the words.

- Messages other threads or the system *send* are delivered inside `GetMessage`, which then goes on
  waiting. `pins.rs` in mdcap-capture therefore posts itself a message with the first queued event;
  without it an accepted request lay in the inbox until the mouse moved.
- Wakes go to the hidden window and not to the thread: a menu's own message loop drops thread
  messages.
- The library worker does its jobs in order, so a picture is on disk before the state names it.
  Nothing is saved between asking for the restore and its answer (`Board::restoring`): that state
  would take the restored pins for closed.
- `PinStore` keeps the saved lines that are not on the screen (`left`) and writes them back with
  every state. Pins are numbered from the time the process started, so no new pin has the number,
  and so the file name, of one that is still saved.
- Bitmaps are scaled on the `draw` worker, one at a time, because the interface thread answers the
  keyboard hook. Only the buttons and words are laid on there. A bitmap that is late is shown at the
  place it was made for when the pin has another size by now.
- The keyboard hook is one per process, for the pin under the pointer, the menu and a taken `Esc`
  that is still down (`settle_keys`, `pin_key_down`).
- The process ends when there is no pin *and* no result is awaited: a Save as dialog outlives the
  pin it was opened from, and a notice stays its time. A quit waits only for a Copy, a Save as
  (`Workers::giving_out`) and for what is to come back (`Board::settled`).
- `Held::last` is the pin as Windows last showed it. A size that is not drawn or not taken goes
  back to that one (`Board::not_shown`), once: a second failure is only said.
- `tests/pins.rs` drives the program with real windows and synthetic input. It also runs under wine
  with a virtual display, apart from the exclusion (wine has none) and the overlay.

## Scrolling captures

- `shot/scroll.rs` runs on the overlay's thread. `watch.rs` is the thread that copies and joins,
  `view.rs` the small windows, `finish.rs` runs on the library's thread inside `write_shot`,
  `result.rs` shows the finished page.
- `interact` and `write_shot` know it by one branch each. After the page is committed the pick has
  no rectangle (`page_pick`), so `write_shot` skips the ordinary selection and only the page's
  delivery runs. When the overlay's side dies after the commit, the page stays.
- The interface copies what it shows out of `Seen` (`View::take`) under a lock the watcher holds
  only to update it, and draws after the lock is gone. The joiner is the watcher's alone.
- `finish::Cut` is why a page may end too early. It is read from the joiner's last step, not from
  the bar's phase, which waits 300 ms before it speaks of trouble.
- The state's words are in `mdcap_model::scroll`, with the rules of the automatic mode and the
  strip's place. All of it takes the time as an argument. The bars, the plate and the strip are
  drawn by `mdcap_draw::scroll`.
- Everything that starts one is `Action::Scroll` in `interact`: `S`, the row in the dock's menu,
  and, while `Aim::scrolling` is on (the mode bar's cell, or `Mode::Scroll` from the window's menu or
  a key), the first event after which there is a selection.
- `join.rs` in the model has the method and its limits in its module comment. `many_pages`,
  `many_sites` and `speed` are ignored tests for changes to it: run them with `--release`, and
  `SEEDS=1500` for the first, `SEEDS=100` for the second. On a loaded 2.1 GHz virtual machine a
  3440 x 1440 picture took 16 to 20 ms (45 to 66 before the fixes of 2026-12-23), up to 80 ms on a
  page of rows that differ only in a number, and at most 24 ms when the place was lost at the end
  of a page of 14,500 rows.

## Screen readers

Each window that never takes the focus is told what it is by one call beside the one that draws it:
`edit.spoken` in `paint`, after the chrome was laid out, `overlay.spoken` in the picker and the scrolled page, `Notice::says` and
`Notice::called`, `PinWindow::called`, and `window_says` in the recording bar. The words are in
`shot/spoken.rs`, `pin/spoken.rs`, `record/spoken.rs` and `words` in `shot/pick.rs`; DESIGN.md has
the table. `Chrome::spoken` names the panel and the menu as they were laid out. A window of this program's own that
`window_says` spoke for calls `window_goes` before it is destroyed; mdcap-capture's do it themselves.
