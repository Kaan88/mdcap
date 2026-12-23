# mdcap: design

A screenshot and screen-recording tool for Windows that replaces Snipping Tool. It is drawn with
the [markdown-shared-rs](https://github.com/Kaan88/markdown-shared-rs) toolkit (pinned at
`480d3c9`, main of 2026-12-23).

**Scope.** [FEATURES.md](FEATURES.md) lists what the owner selected and what not. The details
this document adds beyond those choices were accepted as a whole on 2026-12-04; what was not
selected is under [Future, maybe](#future-maybe) and is not designed here.

### Release scope (first release)

The first release was screenshots as they work today plus basic H.264 recording. After 0.5.0
the other codecs, Keep HDR and the library cleanup were opened as well (below). What is built
but not offered stays in the code for later releases; only the way in is closed, so nothing a
user can reach fails or says "Not built yet":

- Delayed capture, size and aspect presets, freeform and the pointer layer are open (after
  0.5.0): "Capture after 5 seconds" in the tray menu, `delay:N` and `preset:Name` as modes in
  the key table and in `--capture`, `1` to `9`, `O` and `P` on the overlay, and a row for the
  presets in Settings. A delay outside 1 to 600 seconds is refused like any bad row.
- Screenshot overlay: with a selection, the tool keys work (V, A, Shift+A, R, E, D, H, T,
  Shift+X, N, B, G, M, U), and so do Delete, Ctrl+D, Ctrl+Z, Ctrl+Y and Ctrl+Shift+Z. The keys
  of what is not built (I, K, Ctrl+Shift+S, Shift+F, Shift+I) are
  still swallowed and do nothing. Ctrl+P pins the selection. Ctrl+T reads its text; while text is
  shown, Ctrl+A and Ctrl+C mean the text, and otherwise Ctrl+A does nothing and Ctrl+C copies the
  picture. In the recording picker, S, P, R, T, V and H are the sound, pointer, rate, countdown,
  codec and Keep HDR keys, and O does nothing. Typing a size still works; a first `x` is
  ignored, so Redact is Shift+X on the overlay (the editor takes X too).
- Recording offers H.264 (the default), HEVC and AV1, and Keep HDR with the last two, in the
  picker and in Settings. A saved choice is used as saved. H.264 with Keep HDR loads with Keep
  HDR off, and Keep HDR stays saved but unused for a window or a display that is not in HDR mode.
  The recorder still refuses constant frame rate with `unsupported`. **Never tried on real
  hardware since the choices were opened:** an AV1, HEVC or HDR10 take made through the picker,
  and playing one in the trim editor. CI runs the paths against fakes; its machines have no
  hardware encoder, and the hand checks are in [Live batch](docs/live-batch.md#recording-options-and-cleanup-hand-checks).
- Pins are open (after 0.5.0): `Ctrl+P` and the dock's Pin on the overlay, `P` and "Pin to the
  screen" in the main window, Pin on the quiet flow's card, "Pins" in the tray menu, and the two
  pin rows in Settings ▸ Screenshots. See [Pins](#pins) for what was never tried on real hardware.
- Scrolling capture is open (after 0.5.0): "Scrolling" in the mode bar, `S` or "…" on a selection,
  "Scrolling capture…" in the main window's Capture menu, and `scroll` as a mode in the key table
  and in `--capture`. See [Scrolling](#scrolling).
- Settings page: the rows for what this release does not act on are left off the page
  (`OFFER_UNBUILT`, `OFFER_CONSTANT_RATE`, `OFFER_QUALITY` in `ui/settings.rs`, their rows in
  `ui/settings/rows.rs`): save format, image encoding, picture quality, frame rate mode (the
  recorder only writes variable rate) and recording quality (there is one).
- Updates (after 0.5.0): Settings ▸ Updates looks for a newer release, and installs it when
  its button is pressed. mdcap looks by itself once at its start only where the user decided
  so; an upgrade from 0.5.0 decides nothing. See [Updating](#updating).
- The library cleanup deletes nothing until the user has turned it on in Settings ▸ Library,
  also after an upgrade and in a new installation: see "Only an explicit record decides" under
  [Settings that reach outside the library](#settings-that-reach-outside-the-library).

**M1 snapshot, draft 3, 2026-12-04. The spikes have been run, and M1 is
built and works end to end:** the tray program `mdcap.exe` (icon, native menu, hotkeys, the
standby child) and the `mdcap-app shot` capture child (GDI copy on the key, frozen overlay,
rectangle, window with rounded corners and full screen, the loupe with `C` to copy the colour,
the toolbar with icon buttons for copy, save and close, `Shift+Esc` discard, last region with
`L` and `Ctrl+Shift+PrtSc`, the quiet thumbnail, live mode on `Tab`, the library and its
journal, the clipboard, the folder copy, the notice), with the durability order, the GPU step
and the picture rebuild described below. Delayed capture, size and aspect presets, freeform and
the pointer layer, pins and the updater came after 0.5.0. Scrolling capture is built (2026-12-23)
and has not been used by hand, see [Scrolling](#scrolling). Later milestones cover "window alone"
and additional Save As formats.
Text recognition is built (2026-12-23): the text mode of the overlay and the editor reads with
Windows' engine in the helper process, see
[Text, codes and sensitive text](#text-codes-and-sensitive-text).
Tray **Record** and the configured recording hotkeys open the standby recording picker for
region, window and display targets. Stop from the controls, tray or recording key publishes to
the per-user library. Completion copies the clip to Videos and opens it in the trim editor.
The recording editor plays with sound (the output device's clock leads the picture), seeks,
saves the kept pieces (`cuts.txt`) and exports MP4. The default-instance route has a laptop
acceptance stage in [Live batch](docs/live-batch.md#product-recording-route).
Unbuilt keys do nothing and unbuilt menu items are absent (see
[Release scope](#release-scope-first-release)). The pure crates are listed under
[Crates](#crates). Statements about how Windows behaves that the
spikes measured on the owner's PC say so and give the number; the others are still from
documentation and experience. The spikes' results and what is left of them are under
[Spikes](#spikes-what-must-be-proved-first). Pictures of the screens are in `mockups/out/`
(drawn with the toolkit; stills, nothing takes input).

**Main window status.** The tray opens one window per library and instance, with the four views
of [Main window](#main-window). The strip and the Library open screenshots and recordings. The screenshot editor supports zoom, pan, fit, the thirteen annotation
tools (arrow, line, rectangle, ellipse, pen, highlighter, text, step, callout, redact, spotlight,
magnifier, measure) with Select, crop, an eyedropper, Copy, Save As PNG, and file handoff. It opens from the quiet thumbnail
and capture Edit actions. Objects reopen from their committed revision. An uncertain selection,
base or annotation revision cannot be shared. The recording pane plays with sound, seeks, saves
the kept pieces (`cuts.txt`), and exports MP4. Native annotation checks are in the laptop batch.

**What the spikes changed.** The decisions below were taken on 2026-12-04 from the spike
measurements; each is the owner's to overturn, and each says what it costs where it is described.

- **Two programs, not one.** A small resident `mdcap.exe` with no graphics imports, and
  `mdcap-app.exe` for everything else, in roles. Cause: in this PC's processes, the first window
  created after `dxgi.dll` is loaded commits a 51 MiB private region (measured, S1). See
  [Programs](#programs).
- **A standby child takes each screenshot and exits**, because exiting was the only way the
  memory of a capture came back (S1). See [Programs](#programs).
- **The frozen picture is a GDI screen copy, not DXGI duplication.** Creating a GPU device on the
  key took 120 to 170 ms (measured) and cannot meet the 60 ms target; the GDI copy was visible in
  54 ms median (measured). See [Capture](#capture) and [The overlay](#the-overlay).
- **A GPU frame is taken after the overlay is up, and the saved picture is rebuilt from it.** S2
  part two found that the GDI copy is slightly wrong on blended surfaces (Mica, acrylic, shadows,
  wallpaper); M1 found that it is badly wrong on windows that present in HDR (Edge and other
  Chromium programs, video, games). The saved picture is therefore the screen at the key, rebuilt
  window by window and tile by tile from the GDI copy and the GPU frame; the GDI copy is always
  kept. This replaces the earlier rule "if the two GDI copies match use the GPU frame, else the
  GDI copy from the key". See [Colour and HDR](#colour-and-hdr).
- **The tray menu is a native Windows menu** for M1, not the toolkit's (open question 21).
- **H.264 at level 6.0** holds 3440 x 1440 at 143; **the hand-written muxer is required**, because
  Windows' fragmented sink rejects the NVIDIA HEVC stream (S4).
- **Sound is placed by the device's frame count, not by each packet's timestamp**: the system-mix
  "discontinuity" was timestamp jitter (S5, second round). The sound offset is measured per
  recording (S5). See [What is recorded](#what-is-recorded).

Contents: [Goals](#goals) · [The five rules](#the-five-rules) · [Decisions so far](#decisions-so-far)
· [Against Snipping Tool](#against-snipping-tool) · [Taking a screenshot](#taking-a-screenshot)
· [Annotating](#annotating) · [Text, codes and sensitive text](#text-codes-and-sensitive-text)
· [Pins](#pins) · [Recording](#recording) · [The library and files](#the-library-and-files)
· [Colour and HDR](#colour-and-hdr) · [Windows of the application](#windows-of-the-application)
· [Architecture](#architecture) · [Budgets](#budgets) · [When things go wrong](#when-things-go-wrong)
· [Spikes](#spikes-what-must-be-proved-first) · [Milestones](#milestones) · [Open questions](#open-questions)

## Goals

1. **It never disturbs what it captures.** The application under the pointer stays the active
   window, with its menus open, its hover states lit and its acrylic backdrop drawn, from the key
   press until the capture is finished. This is the owner's first complaint about Snipping Tool: it
   activates itself, the window being debugged goes to its inactive look, and the bug cannot be
   photographed. Hover is the one part not yet kept while the overlay is up (see
   [The overlay](#the-overlay) and [open question 22](#open-questions)).
2. **It is there at once.** The picture is taken on the key press, not after a window has opened.
3. **It never loses a capture.** Every capture is on disk before anything else is tried, and all of
   them stay reachable, not only the last.
4. **Recording is good:** smooth up to the display's own rate (143 Hz on the owner's PC), small
   files, a file that survives a crash, sound of the whole system or of one application.
5. **It matches Snipping Tool feature for feature** where the feature is worth having, and says
   plainly which ones it leaves out.

6. **In the tray it costs nothing.** While nothing is being captured the program uses no
   processor time at all and as little memory as it can. See [Idle in the tray](#idle-in-the-tray).

Not goals: Linux and macOS; uploading to third-party services; microphone, webcam, click and key
highlights and a replay buffer (the owner turned these down; the design keeps room for them but
builds none).

## The five rules

Every part of the design is checked against these.

1. **Pixels first.** On the hotkey the desktop is copied into memory before any window of ours is
   created, shown or moved for the capture (the resident's hidden, never-shown window excepted).
   What the user selects on is that copy.
2. **No focus.** No window of ours becomes the active window during a capture or a recording. The
   one exception is typing into a Text annotation, which takes the keyboard for as long as the
   text is being typed, after the picture is already taken.
3. **Disk before delivery.** A capture is written to the library before the clipboard, the folder
   copy or any encoder is touched. The held-GPU acquisition is an accepted exception: a native
   driver crash before the original becomes adoptable can lose that capture. The owner's earlier
   measurements put acquisition about 50–70 ms before adoptability. Two unresolved build, acquire
   or read crashes within seven days disable holding until a fault marker expires. Development
   builds share version 0.0.0; a version change resets the count. Marker phases are not flushed
   synchronously, so power loss and machine-level crashes may not be counted. A standby builder
   still running when the key arrives also executes native GPU code in the capture process; the
   standby start's one image copy (at most 100 ms of waiting) is part of that build and runs
   under the same marker phases. At the key the writer is started, not durable, before the held
   acquire runs, and the copy is made before any key, so a driver crash in either can still lose
   a capture; this is the accepted risk, not a guarantee. See the measurement below.
4. **Nothing waits on another program.** Calls into other programs and into the system that can
   stall (the clipboard, UI Automation, text recognition, codecs, the audio service) run off the
   interface thread with a time limit, and each has a fallback.
5. **Failures are shown.** If a hotkey could not be registered, the clipboard stayed busy, or an
   encoder is missing, the tray icon and a small notice say so with the reason. Nothing fails
   silently.

## Decisions so far

Answers the owner gave on 2026-12-04, in the order asked.

| Topic | Decision |
|---|---|
| Problems to fix | Slow or missed start; the capture disturbing the application (acrylic turned off); weak recording; the editor showing only the last screenshot |
| Platforms | Windows only |
| Balance | Screenshots and recording carry equal weight |
| Toolkit gaps | Written in the application first, in the toolkit's style, and moved upstream once proved |
| Overlay | A frozen picture; one key switches to the live desktop and back |
| Capture modes | Rectangle, window, full screen, delay; plus element detection, scrolling capture, repeat last region and size presets, freeform |
| After a screenshot | Annotate in place: a toolbar beside the selection, on the overlay. In the edit of `FEATURES.md` the quiet flow with a thumbnail and "open the editor" were ticked as well: all three are choices of one setting, annotate in place the default |
| Extra hotkeys | A table in Settings giving every key its own mode and after-capture behaviour (ticked in a later save of `FEATURES.md`). Not selected: ready-made keys that copy and save at once |
| Hotkeys | Take over Print Screen, Win+Shift+S and Win+Shift+R |
| Annotation tools | Baseline (arrow, line, rectangle, ellipse, pen, highlighter, text, crop, undo); plus redaction, numbered steps and callouts, spotlight and magnifier, measure and colour picker |
| Text recognition | Copy text; QR codes and barcodes; find sensitive text. Not: search of history by text |
| Re-editing | Annotations stay editable; the library keeps original pixels and objects |
| History | Everything, cleaned by age and total size; starred captures are never cleaned |
| Recording uses | Short bug clips; smooth high-frame-rate footage |
| Video formats | MP4 in H.264, AV1 or HEVC. Animated WebP is post-v1. |
| Sound | System sound or one application's sound. Microphone is post-v1. |
| Recording extras | Trim and export only |
| HDR | Used. Correct SDR output, and the HDR original is kept and exportable |
| Storage | A private library, plus a flat copy of each capture in an ordinary folder (can be turned off) |
| Picture formats | PNG by default; JPEG, WebP, AVIF and JPEG XL on Save and Export |
| Pointer | Captured as its own layer; hidden by default, can be shown, moved or deleted |
| Encoders | Video through Windows Media Foundation on the GPU; third-party picture encoders in a separate helper program |
| Sharing | Drag out; copy as file, path or Markdown link. Not: upload, "open in another app" |
| Name | `mdcap` |
| This phase | This document plus stills of every screen drawn with the toolkit |
| Main window | A strip of recent captures at the left, the editor filling the rest; the strip can become a grid |
| Overlay toolbar | One horizontal bar under the selection, Copy as its accent button; the chosen tool's options in a slim row on its far side (approved by the owner on 2026-12-23; before that the options were above) |
| Recording controls | A bar on the recorded region's frame; at the top of the screen when the whole screen is recorded, where it rests as a small pill |
| Typing text | The overlay takes the keyboard only while a text annotation is being typed |
| Recognition engine | The one built into Windows, behind an interface so a better model can replace it in the helper |
| Recording defaults | H.264, 60 frames a second; 120 and the display's own rate chosen per recording (codec changed from AV1 on 2026-12-05, below) |
| Window shots | As seen on screen inside the window's outline, corners cut transparent; "window alone" as a toggle |

Answers the owner gave on 2026-12-05. These replace the earlier assumptions and open questions
named in each row.

| Topic | Decision |
|---|---|
| Overlay speed against idle memory | **In progress (being implemented).** The sleeping standby `shot` child keeps the GPU device and the duplication ready by default: about 56 MiB idle for resident and child together. At standby start the child copies one image of each HDR output (once, at most 100 ms of waiting, no idle work afterwards); at the key one zero-timeout acquire decides between that copy, a newer frame presented by the key, or the fallback. A copy is kept only if a GDI copy of the output is unchanged in every 64-pixel tile across it (hashes taken just before the acquisition and just after the copy), and it is used only if the GDI original at the key hashes the same in every tile of the output; otherwise the shot goes to the fallback at once. Release measurement (before that check existed) on a screen covered by one still window: held frame used 30 of 30, all the copy (60 of 60 with the pointer moving between Ready and the key and stopping 600 ms before it); with content redrawing at display rate, 0 of 30; on the real desktop 30 of 38, all frames presented by the key, none the copy. A still real desktop was not measured. Using the copy is **unproven for long gaps, a display waking at the key, games and video** until live arm D runs. The copy costs per 3440 x 1440 HDR output about +79 MiB of local graphics memory and +39 MiB private memory, about 95 MiB private for resident and child together (see [Budgets](#budgets)); **this memory cost awaits the owner's acceptance.** The GPU-frame rebuild stays as the fallback when no held frame is available. Overlay windows created in advance stay off. Closes [open question 23](#open-questions); see [Capture](#capture) and [Idle in the tray](#idle-in-the-tray) |
| Recording length, size and disk | No length or size cap. When free space on the recording's disk falls to about 1 GB, the recording stops by itself, the file is finished and kept, and a notice says why |
| Trim preview sound | The trim editor's preview plays the sound, in step with the picture |
| Default recording quality | High quality, normal colour (4:2:0). Coloured text edges may be slightly soft; accepted |
| Codec | Hardware AV1, HEVC and H.264. H.264 remains the default. The recorder falls back to H.264 at startup and shows the reason on the bar. If H.264 cannot start, recording reports an error. |
| Recording source (Windows.Graphics.Capture or duplication) | **Pending:** decided from the step-0 measurements now running |

## Against Snipping Tool

What Snipping Tool offers (from memory of the late-2026 version; to be checked against the
installed one before the first release) and what mdcap does about it.

| Snipping Tool | mdcap |
|---|---|
| Rectangle, window, full screen, freeform | All four, on a frozen picture, plus elements inside windows, scrolling capture, repeat and presets |
| Delay of 3, 5 or 10 seconds | A delay of any length with a small countdown that never takes focus; rarely needed, because the picture is taken on the key and menus stay open |
| Opens after the key, activating itself | Picture taken on the key; no window of ours is ever active |
| Pen, highlighter, eraser | Pen and highlighter as objects (each stroke can be moved, recoloured, deleted); no pixel eraser, objects are deleted |
| Shapes, with fill and outline | Arrow, line, rectangle, ellipse with outline, fill, width, dash, shadow |
| Ruler and protractor (for a pen) | A measuring tool: distances, sizes and angles in pixels, with edge snapping |
| Crop | Crop, and the selection itself stays adjustable until the capture is finished |
| Emoji stickers | Left out (open question 14) |
| Text actions: copy text, quick redact | Copy text; find sensitive text and redact it in one click; redaction is burned into what leaves the tool |
| QR code detection | QR codes and barcodes |
| Colour picker | A colour picker on the overlay and in the editor, with a loupe |
| Edit window shows the last capture | The main window shows all of them: a strip, a library by day, search by date, program and window title |
| Automatic save to `Pictures\Screenshots` | The library keeps everything; a flat copy goes to a folder of the owner's choice |
| Screen recording to MP4, with pause | Region, window or screen with GPU H.264, AV1 or HEVC, up to the display's rate, pause, and crash-safe files. |
| Microphone and system sound | System sound or one application's sound. Microphone is post-v1. |
| Trim; export as GIF | Start/end trim, middle cuts and H.264 MP4 export (keyframe, no re-encode). Animated WebP is post-v1. |
| HDR screenshots (often wrong) | HDR captured as HDR, converted to SDR by the rule in [Colour and HDR](#colour-and-hdr), original kept |
| "Perfect screenshot" (Copilot+ PCs) | Element detection does the same job without a model |
| Visual search with Bing, Edit in Clipchamp, Edit in Paint, Share | Left out |
| Copy as table | Left out for now (open question 15) |
| Print | Left out for now (open question 16) |

Beyond it: pins (a capture floating on the screen), the pointer as a layer, re-editable
annotations, drag out, copy as file, path or Markdown link, steps and callouts, spotlight,
magnifier, WebP, AVIF and JPEG XL.

## Taking a screenshot

### Keys

Keys are rows of a table in Settings. Each row has a key, a mode and what happens after the
capture. Rows can be added, changed and removed; these four are there from the start:

| Key | Mode | After |
|---|---|---|
| `PrtSc` | Select | As the setting says |
| `Win+Shift+S` | Select | As the setting says |
| `Win+Shift+R` | Record | (the recording flow) |
| `Ctrl+Shift+PrtSc` | Last region | Quiet |

- **Mode** is one of: select (freeze and aim), window under the pointer, display under the
  pointer, all displays, last region, a named size preset, select after a delay, record, record
  the last region.
- **After** is one of: as the setting says, annotate in place, quiet, open the editor. It does
  not apply to the recording modes.
- A mode that needs no aiming (window, display, last region) combined with *quiet* takes the
  picture and finishes with no overlay at all. The ready-made keys of that kind were not
  selected, so none is among the defaults; the owner can add such a row.
- A key that Windows refuses is marked in its row with the reason (rule 5), and the same key
  cannot be given to two rows.
- More rows cost nothing while idle: each is one registered hotkey, and no code of ours runs
  until one is pressed.

**After a screenshot** is one setting with three choices: *annotate in place* (the default, the
toolbar on the overlay), *quiet* (copied and saved at once; a thumbnail of the saved picture sits
at the lower right of the work area of the display under the pointer for three seconds: click it
to edit, drag it into a program as the saved PNG, or ignore it. Under the pointer it stays, unless
the pointer rests there unmoved for 20 seconds, and
offers Edit, Delete (with Undo for five seconds, before anything is deleted) and Close. One that
comes up under a resting pointer lets presses through until the pointer has left it; it never takes focus, and like
every mdcap window it is never offered as a window to pick in a later capture), and *open the editor* (the
main window opens with the capture). It is what a row uses unless the row says otherwise. Window,
screen, presets and the rest are also reached on the overlay by their keys (`W`, `F`, `1` to
`9`), with no row of their own needed.

Taking the keys from Windows: Print Screen is freed by the Windows setting "Use the Print screen
key to open screen capture" (mdcap turns it off, and back on when uninstalled). `Win+Shift+S` and
`Win+Shift+R` are owned by the shell and are harder; three routes exist and the choice is
[open question 1](#open-questions) and spike S3.

### What happens on the key

1. The hotkey message arrives at the resident `mdcap.exe`, which wakes the standby
   `mdcap-app shot` child that is already started and asleep (see [Programs](#programs)); if
   none is ready, it starts one.
2. **Before anything else** the child copies the desktop: every display, as the compositor shows
   it, into a bitmap in memory with a GDI `BitBlt` (see [Capture](#capture)). The pointer's
   picture and position are taken separately. The time, the active window and the rectangles of
   all windows are noted. The child has created no window before this copy.
3. The capture is given an id and, on a worker started straight after the copy, the copy is
   written to the library as `original.png` with its journal line, both flushed (rule 3). To be
   durable sooner this first file is an uncompressed PNG: durable 110 ms after the key (median of
   twenty, measured in M1). The compressed PNG replaces it after the capture is finished, and only
   after it has been decoded and found equal to the file on disk pixel for pixel; if it is not,
   the fast file stays.
4. The child creates the overlay windows of each display and shows them without activating them:
   the copy in one window, the dimming in a second, constant-alpha layered window over it. It
   shows exactly the pixels that were on screen, so nothing appears to change except that the
   picture dims slightly and a crosshair appears. Measured in M1 with a ready standby child: pixels
   held 31.5 ms and visible 55 ms after the key (medians of twenty; maxima 40 and 68 ms). Measured
   again with the overlay features added, interleaved against the committed version: pixels 34 to
   36 ms and visible 59 to 61 ms (medians), the two versions about a millisecond apart, so the
   60 ms target is now met only about half the time. Of that, the GDI copy (`BitBlt`) takes about
   34 ms, creating the picture window about 10 ms and waiting for the compositor (`DwmFlush`)
   about 7 ms. The copy can be as quick as 19 ms on this PC (S1 measured 29 and 54 ms).
   Creating the overlay windows in advance stays off (owner, 2026-12-05,
   [open question 23](#open-questions)).
5. Only once the original is durable does the child start the cold GPU rebuild, behind the overlay.
   The held-GPU acquisition can run earlier, as noted in rule 3. The cold rebuild
   reads only the displays it is likely to need. Before there is a selection that is one
   speculative job for the display under the pointer; when the pointer has rested 100 ms on
   another display, that job is cancelled and, once it has let go of the GPU, replaced by one for
   the new display. During a drag the selection decides: each display it touches gets a job, and
   pointer moves alone change nothing. It is not started when less than 240 ms would remain
   before the capture's deadline (300 ms after the selection is confirmed; for a quiet key, 300 ms
   after the original is durable), it stops at 400 ms, and it is cancelled when it can no longer
   be used: the overlay closed without a selection, the pointer has rested 100 ms on another
   display, a drag stopped touching the display, or (at the confirm) the final selection does not
   touch it.
   It creates the GPU device and the duplication, takes one float frame and a second GDI copy of
   the display, and the saved picture is rebuilt from them (see
   [Colour and HDR](#colour-and-hdr)). With the GPU step on, the frame was there 345 ms after the
   key (median of twenty, 319 to 424, measured in M1). When the rebuild is ready while the overlay
   is still up, the frozen picture on screen is repainted from it.
6. With the freeze, the child works out which window shows where: from the window list, the
   Z order and the display layout that the first freeze recorded, as plain computation that
   asks Windows nothing. A window is offered at a point only where the freeze shows it there,
   so not under a disabled dialog or anything else in front of it that cannot itself be
   picked, and not in the overhang of a maximised window. A click-through window in front, or
   one whose rectangle could not be read, withholds controls behind it but not the whole
   window, which is offered there as before element detection. Where what the freeze shows of
   a window is not known (past the first 128 picks, or too fragmented to work out), the window
   list alone decides for that window. Whole windows,
   `W` and snapping work from the first paint and never depend on what follows.
   After the frozen picture is shown, and only while the overlay is open, one background scan
   looks for the parts of windows. Later checks of the desktop can only withdraw control
   offers. It first asks which displays are SDR (250 ms at most), then
   compares every window's frame once: a window that has moved, changed size, been hidden or
   gone loses its control offers. Then it asks the eligible windows for their
   controls through UI Automation, frontmost first, 100 ms per window and 450 ms for all.
   Eligible is deliberately narrow: an opaque rectangular window (not layered, not
   click-through, composed from a redirection surface, with no window region, no system
   backdrop and no hole found by the hit test at the key) that is per-monitor DPI aware, so
   Windows does not scale it, and lies wholly on SDR displays, where the GDI copy from the key
   is the picture on screen. Every other window is offered whole, and still hides what is
   behind it. A window's controls are offered only if its whole tree was read: every control
   not reported off screen, to the bottom, within 256 nodes and 16 levels. A tree that is
   larger or deeper, one where a control reaches outside its parent (a dropdown or popup drawn
   over other controls), one with an over-fragmented region or an on-screen child under an
   off-screen parent, or one where a container without size has children
   offers no controls at all, because the unread or misplaced part may be painted over the
   rest. Large programs such as browsers and long lists therefore mostly offer whole windows
   only. A control is cut to what the freeze shows of its window; where two sibling controls
   overlap, neither is offered there; and each control's pixels are compared with a fresh GDI
   copy taken after the walk. The scan's reports update an index and nothing on screen (see
   [Aiming](#aiming)), and the capture's log says for each window asked how many parts it
   offers or why none. Closing the overlay or entering live mode cancels the scan. If the scan
   cannot start, fails or runs out of time, windows are offered as before and parts are not. A
   refrozen picture (`Tab` twice) and a display repainted from the rebuild offer whole windows
   only.
   Text recognition starts on a request. See [the capture library hook](crates/mdcap-capture/NOTES.md).
7. When the capture is finished or has failed the child says so, and the resident starts the next
   standby child at once: from here on a key works again, whatever the old child still shows. The
   old child fades its notice, or shows the card or what went wrong, and exits, which returns all
   the memory it used (see [the standby child](#programs)).

The user aims on the frozen picture. Because no window of ours is active, the application
underneath notices nothing: it still believes it is the active window, and its menu, tooltip or
acrylic is still there when the overlay closes.

**Live on a key.** `Tab` switches the overlay to the live desktop: the frozen picture is replaced
by a transparent overlay with only the selection frame, and the pixels are taken when the
selection is confirmed. `Tab` again freezes the desktop as it is at that moment (a fresh sample,
shown in place of the frozen picture). Live is for things that must keep moving; it cannot keep a
menu open that closes by itself. Live mode uses Windows.Graphics.Capture on the GPU, so a `Tab`
pressed early takes effect once the original is durable and the capture supplies frames; a second
`Tab` before then cancels it. When live mode cannot start (Windows refuses access, see
[Capture](#capture)), the overlay stays frozen and says so.
The confirmed live picture is written and flushed as `exact.png`, and recorded as the confirmed
picture, before anything goes to the clipboard or the folder (rule 3); `original.png` stays the
copy from the key. When the selection holds values above SDR white, `original.jxr` holds the
live moment (not the moment of the key), at the reference white of the first HDR display the
selection touches. If the live sample fails or misses its 300 ms, the reason is recorded and the
frozen picture is used instead: the rebuild, or else the copy from the key. A window picked in
live mode is cut from the live frame by the window's outline at that moment.

### Aiming

- **Mode bar** at the top middle of the display with the pointer: Region, Window, Whole screen,
  Freeform and Scrolling, then Size (the presets, the last region, "Edit sizes…"), Delay (none, 3, 5 or 10
  seconds) and the switch between picture and video. Each cell's tooltip names its key; nothing
  else lists keys, so there is no line of hints. Window makes every hover a whole window; Delay
  and Video end this capture and start the other through the resident, as its key would. The bar
  goes while something is drawn, and under the pointer it takes the press: nothing is outlined
  there. Where the pointer already rests on its place it does not come up until the pointer has
  left it, because a click there is meant for the window under it. With Scrolling chosen, what is
  selected is scrolled at once, also in a quiet capture.
- **First paint:** the dimmed picture, the outline and the crosshair. The size plate and the
  loupe follow after 12 ms and the bar after 120 ms, so no font or shadow is waited for.
- **Crosshair** across the display.
- **Loupe:** an enlarged view of the 11 by 11 pixels round the pointer, the colour under the
  centre as hex, and the pointer's position in device pixels; `C` copies the hex value.
  It shows the rebuilt colours once the rebuild has repainted the frozen picture (before that,
  the copy from the key; after a `Tab` freeze, the live sample). It moves to a side with room,
  and is hidden while dragging, once there is a selection, and while the desktop is live.
- **Hover picks things:** the smallest verified part under the pointer (panel, list, button,
  menu item) is outlined, or else the window the freeze shows there. The outline changes only
  when the pointer moves: a part found later shows at the next move, never by itself. A click takes
  the outline when the press was certainly aimed at it: the outline covers the press, is still
  offered, and has been that outline for 64 ms by the time of the press. Hiding and showing
  the same outline (a press and release, `Esc`) does not restart that time; live mode does, as
  the outline after a refreeze is over a new picture. Any other click
  takes the whole window the freeze shows under the press, and nothing where there is none or
  where that window has since moved. With a selection up there is no outline, and a click
  outside the selection only clears it, on the live desktop too. Which window shows where is
  worked out when the picture is frozen, by the key or by `Tab` in live mode, within 8 ms on
  the overlay's thread; when that runs out, whole windows come from the window list alone
  (a window in front that is no pick does not hide the one behind, a maximised window is not
  cut to its monitor) and parts are not offered. The log gives the time either way. `W` takes the whole window under the pointer. There
  is no stepping from a part out to its panel or window with the wheel or by holding still. A
  drag draws a rectangle instead.
- **Snapping:** a dragged corner snaps to window and element edges within 8 pixels, but only to
  the stretch of an edge that can be seen: the snapped point lies on that stretch, not on its
  extension past a corner, behind another window or off the displays. This works on a frozen
  picture, from the key's first paint or a refreeze's, and not in live mode. `Ctrl` held turns it off (not `Alt`: the application underneath keeps the keyboard, and
  a lone `Alt` would open its menu bar and close a menu that is open).
- **Keys while selecting** (read without focus, see [Keys without focus](#keys-without-focus)):
  arrows move the selection by one pixel, `Shift`+arrows resize it, `Ctrl` makes the step ten;
  `Space` held moves the whole rectangle while dragging; `Shift` held keeps it square;
  `Enter` or `Ctrl+C` copies, `Ctrl+S` saves, `Esc` goes back one step and then closes
  (during a drag or resize, `Esc` and `Shift+Esc` only cancel that drag, restoring the selection);
  `F` takes the whole display, `W` the window under the pointer, `L` the last region,
  `1` to `9` a size preset, `Tab` live or frozen, `P` shows or hides the pointer,
  right-click cancels the selection (a second one closes the overlay).
- **Size label** on a dark plate: over the outline or the selection at its left, and at the pointer
  while dragging. A window has its program's name first. In device pixels; a click on it or
  typing a size (`1280x720` and `Enter`)
  sets it. A digit that has a preset picks that preset; when the next key is a digit or `x`, it
  was the beginning of a typed size after all and becomes one, with the selection as it was
  before. A digit without a preset begins a size as before.

### Modes

| Mode | How |
|---|---|
| Rectangle | Drag. Handles on the edges and corners afterwards |
| Window | Click an outlined window. As seen on screen, corners cut to the window's own rounding and made transparent: the window's corner preference from the compositor, as Windows 11's 8- or 4-pixel radius at the window's DPI. Square when the window is full screen, maximised or layered, when it touches two edges of the work area (taken as snapped), and when the corner query fails. The saved PNG and the HDR original share the cut; changing the rectangle by hand removes it. The estimate can differ for programs that draw their own frame. `A` on the toolbar switches to "window alone" (the window as the compositor holds it, with nothing in front of it) and back |
| Element | Click an outlined part of a window. The rectangles come from UI Automation, asked in the background, for opaque rectangular windows on SDR displays. For every other window, and when a program does not answer in time, only the window is offered |
| Full screen | `F`, or the key bound to it. With several displays: the one under the pointer; `F` twice takes all |
| Freeform | `O` (outline), then draw. The result is the outline's bounding box with the outside transparent |
| Last region, presets | `L` on the overlay, or `Ctrl+Shift+PrtSc` with no overlay (quiet), repeats the newest used screenshot selection from the journal. It is kept as one piece per display, each with the display's id, origin and DPI, and each piece is moved and scaled onto its display now and clipped to it; the picture is the box round the pieces, with the gaps between them transparent. When no earlier region falls on any display now, `Ctrl+Shift+PrtSc` opens the normal aiming overlay with a notice. A repeated freeform selection gives its rectangle, without the outline. `1` to `9` for sizes and aspect ratios kept in Settings; a preset is placed by moving it and clicking (see [Presets](#presets)) |
| Delay | From the tray menu or a key: a countdown pill in a corner (click-through, never active), then the capture as above (see [Delay](#delay)) |
| Scrolling | Scrolling in the mode bar, or `S` on a selection: the user scrolls the content (wheel, keys, dragging the bar) while mdcap watches the region and joins the pictures where they overlap; a strip at the side shows the page growing. `Enter` ends it. Headers and footers that stay in place are kept once. `A` lets mdcap turn the wheel itself; the user's own scrolling is the default, because it works with every kind of content (see [Scrolling](#scrolling)) |

#### Delay

- 1 to 600 seconds, the same bounds in the key table, `--capture` and the child. The tray item
  takes 5.
- The countdown runs in the capture child: the resident keeps no timer for it. The pill is at the
  upper right of the work area of the display with the pointer, passes clicks through, never
  becomes active and is left out of captures. It is gone, and the screen composed without it,
  before the picture is copied. If the pill cannot be shown the countdown goes on without it.
- `Esc` cancels. So does the same delayed capture asked for a second time. No other key is taken
  during the countdown, because the user is still arranging the screen.
- Any other capture key is a newer wish: it replaces the delayed capture, at once and in the same
  child, and the countdown is over. Another delay starts its own countdown. **Record** during a
  countdown is ignored, as it is while a screenshot is being aimed.
- When the computer goes to sleep the countdown is cancelled, because its picture would be of
  whatever is there on waking. Nothing is taken, and it does not count as a failure.
- **Quit** cancels it too: there is no picture yet, so nothing is lost. This holds for the tray
  menu and for a request from another program, such as an update. A quit that a recording, a
  recovery or a finishing capture refuses leaves the countdown running.
- The main window may open during a countdown, because the user is arranging the screen. From the
  moment the picture is taken it waits again, as during any capture.
- When the time is up the capture is an ordinary press of the key at that moment, in the mode
  select. Its times are measured from there.

#### Presets

- Settings holds up to nine, one line: `Banner 1200x630; Wide 16:9`. The place in the line is the
  digit. There is no starter set, because the choice of sizes is the owner's.
- A size is in device pixels on every display, whatever its scale. One larger than the display
  under the pointer is not cut or scaled to fit: the overlay says so and nothing is placed.
- A ratio has no size of its own. A click places half of the largest frame of that shape that the
  display holds; a drag draws one of the shape instead, and its handles keep the shape.
- `Enter` places the preset at the pointer, as a click does.
- A digit can also begin a typed size. `1` picks the first preset, and `12` typed without moving
  the mouse is a size. Once the pointer has moved, the digit of another preset picks that preset;
  a digit without a preset, or `x`, still goes on with the size.
- `preset:Name` as a key's mode opens the overlay with that preset in hand. When no preset has
  the name, the row is marked in Settings, and the key opens the ordinary aiming with a notice
  that says so, because the picture is already taken. `preset:Name` with *quiet* finishes when the
  preset has been placed, by the click, the drag or `Enter`.

#### Freeform

- `O` arms it for one outline; `O` again, `Esc`, `Backspace` or a right-click puts it away and
  brings back the selection that was up. A line that goes round nothing leaves it armed.
- The line follows the pointer and is closed with a straight edge from its end to its start.
  Everything the line goes round is kept, also where it crosses itself. It is simplified to at
  most 1,024 points. Pixels on the line are as transparent as the line leaves them uncovered,
  like the corners of a window shot; pixels outside it are cleared, not only hidden.
- The PNG, the clipboard, the thumbnail and the HDR original share the cut. Moving or resizing
  the selection moves or stretches the outline with it. A new rectangle,
  window, display or preset drops it.
- It needs a frozen picture. On the live desktop the overlay says to freeze it with `Tab` first.
- The record is `selection_rounding=outline` with `selection_outline=v1;x,y;...`, relative to the
  selection, in the journal and in `meta.txt`. A version of mdcap that does not know outlines
  refuses the capture on the first of the two instead of showing what was cut away. When the
  outline is missing, damaged or of a later version, the capture is view-only and shows the whole
  rectangle. `original.png` is never cut.

#### Scrolling

What happens:

- `S` on a finished selection, "Scrolling capture" in its "…" menu, or a selection made while the
  mode bar is on Scrolling hides the overlay and gives its keys and its wheel hook back, so the
  desktop is the user's again. Small windows show the state: the frame round the
  region, a plate with the size so far, a strip beside it with the page growing and the place now
  in view outlined, and in the dock's place a bar with what to do next, **Auto**, **Done** and
  Close (`docs/ui-design-overlay.md`, section g; Auto is not in the design). None of them ever
  becomes active, only the bar takes the mouse, and all are left out of screen copies.
- Three keys are taken while it lasts: `Enter` ends it, `Esc` cancels it, `A` turns the automatic
  mode on and off. Everything else reaches the program that is scrolled.
- `Esc` brings back the frozen selection as it was, and what was joined is dropped.
- `Enter` takes one last picture and stores the page: it is the capture's picture on disk and in
  the journal before it is shown or goes anywhere. Then it is shown whole over the dimmed desktop
  with Edit, Copy text, Save, **Copy**, "…" (Copy as a file, Pin, Discard) and Close. Closing keeps
  it in the library, `Shift+Esc` discards the capture. Marking up is for the main window's editor, because a page several screens
  high cannot be drawn on in one. When nothing was scrolled the page is the region as it is now.

What is joined:

- The region is copied about thirty times a second, and half as often once it has rested for a
  second. The copy is GDI's `BitBlt`, as for the frozen picture: it needs no GPU device, leaves
  mdcap's windows out, and has neither the pointer nor a border in it. Windows.Graphics.Capture was
  the alternative; it draws its border unless Windows allows leaving it off, which it is not
  expected to do for an unpackaged program ([Capture](#capture)). The cost is the one the frozen
  picture has: windows that present in HDR come out wrong, and here nothing rebuilds them.
- Each picture is looked for in the page joined so far, so scrolling back up loses nothing and a
  picture that was missed is no gap as long as the next one still overlaps the page. Rows are added
  below the last one only. What lies above the place where it began is not taken, so the capture
  begins at the top of what is wanted.
- The newest picture wins from a third of its height downward. That is how a footer, a floating
  button or an image that loads late is painted over by the page itself, while a header stays once
  at the top. Parts that change while the page rests (a caret, a video) are left out of the
  comparison.
- When a picture fits nowhere, nothing is added: the frame turns amber and the bar
  says to scroll back up a little, which joins again. The same when it fits in several places,
  as in a table of equal rows, and when much of it changed where it stands, which rows of the same
  table do after a jump. Wrong joins are worse than a missing end, and a missing stretch is worse
  when nothing says so: "already taken" and "nothing moved" need the same proof as a join. A
  picture that moves by itself is told from a jump by going on moving, which takes four changes.
  A page that is ended while the place is lost says on the finished page's plate that its end is
  missing, as it does when the disk or the page is full.
- The pointer has to be over the region to turn the wheel, and most lists shade the row under it.
  That shade stays where the pointer is while the page moves. It is measured on the paper of each
  row, up to 48 of 255 levels, and taken off before the row is compared; a bar at the row's end or
  a line around it is not looked at. The joined page keeps such a row where the region stood when
  its rows were taken. Moving the pointer out of the list before the last picture does not remove
  those further up.
- Once the page has moved by whole pixels, as it does in nearly every program, a picture must lie
  on it to the pixel. The numbers in a list of files differ from each other by no more than what a
  move by part of a pixel would do to them.
- **What was measured** (2026-12-23, pages drawn with four real fonts, light and dark, in regions
  of 400 to 3,440 by 300 to 1,440 pixels, with and without a header, a footer and a side column; by
  the smooth wheel, the wheel by whole rows, Page Down, larger jumps and dragging the bar; each with
  and without a row shaded by 5 to 40 levels under the pointer; the simulated user scrolls back up a
  little when the bar says so). On pages that were drawn after the last change and not looked at
  before, of tables, lists of files that count, settings, chats, code, logs, articles and mail:
  - 399 of 404 runs by the wheel came out whole (98.8 %), and 198 of the 202 with the shade.
    Before that day's change it was 303 of 468 on a like set (64.7 %).
  - By Page Down, jumps and dragging 545 of 606 did (89.9 %; 58.7 % before). Most of the others
    were jumps past what was joined, and the bar said that the end is missing.
  - In none of the 1,010 runs was anything joined in a wrong place, and in none was a stretch
    that is not in the page called "already taken" or "not moved".
- **What remains.** Cards with plain pictures, large icons, rows that differ in nothing but a
  number, and spreadsheets are harder: 153 of 172 runs by the wheel came out whole, one of the
  others with a wrong "already taken", and 207 of 258 otherwise. In the sets used while working on
  it a few such pages were also joined wrongly, after a jump or a fast drag, or in a region that
  shows less than one card: there the picture is the same to the last pixel as one that was taken, and only the titles
  that are out of sight differ. The real fonts were drawn by FreeType; no real program's window
  is among the pages.
- One picture of a 3,440 by 1,440 region takes 16 to 20 ms of one core for settings, chats, code,
  logs and articles, 48 ms for a list of files and 43 ms for a table as wide as the region (median, on a
  4-core server; 104 ms for the table before). The slowest were 130 to 250 ms. The copies are meant
  to come every 33 ms, so on such lists the strip follows at about twenty pictures a second.
- A page holds at most 32,000 rows and 50 million pixels, which every reader of the library opens.
  At the limit the bar says so and the page is kept as it is.

The automatic mode turns the wheel one notch at a time and waits for the page to come to rest. A
turn is a message posted to one window, the one under the middle of the region when the mode was
started, and it is posted only while that window is still the one there. It is never input to the
system, so it can reach nothing else. The mode ends when nothing moves any more, when the mouse is
moved, when the place is lost, when another window comes in front, or on `A`. A pin over that
point would take the turns and zoom, so the mode does not start there and the bar says to move
the pin aside. Some programs read
only real pointer input and ignore such messages; for those, and for programs that run with more
rights, which refuse them, the bar says to scroll by hand.

Decisions where the plan left it open:

- **Elevated windows.** They can be scrolled by hand and are copied as any other window. Only the
  automatic mode does not work on them.
- **Two displays.** A selection over two displays works, because the copy is of the desktop. One
  that reaches past the displays, or a repeated region in several pieces, is refused with a hint.
- **Displays that change meanwhile.** What was joined is stored and kept in the library, without
  being shown. When nothing was scrolled yet the overlay closes as it does otherwise.
- **Where it is not offered.** On a selection that has marks or is in the text mode (the hint says
  to undo or leave them first), on the live desktop (freeze it with `Tab`), and for quiet keys.
- **Corners.** The page is a rectangle, also when the selection was a window with round corners.
- **Copy text** reads the page with the engine of the text mode. A page larger than the engine
  takes is read reduced, so small print on a very long page may be missed.

In the library the page is `exact.png`, recorded as a confirmed picture with the page's size as its
selection. A reader that knows nothing of scrolling shows it like any other confirmed picture,
0.5.0 included. The line `scrolled=v1;x,y,w,h` holds the region, and "last region" repeats the
region, not the page's height. While it is joined, finished rows wait in a file with a write
temporary's name (`.mdcap-<pid>-<n>.tmp`) in the capture's folder. After a crash the capture is its
ordinary original, and the sweep that removes such files takes the rows.

### After the selection

The dock appears under the selection (above it, or inside it, when there is no room):

```
   812 x 460
     +======================+
     |      selection       |
     +======================+
     [select] | [arrow][rect][ellipse][pen][marker][text] | [step][callout][redact][spot][loupe] | [more] | [undo][redo] | [text][drag][save] [ Copy ] [...][close]
     Arrow  [colours] | [width] | ...                                                             [dup][back][front][del]
                                                        Copy · Enter       <- the tip of the item under the pointer
```

It is one row until a tool is chosen or an object is selected (`mdcap_draw::dock`, the same code
the editor's dock uses). The options then open on the side away from the selection, under the
tools where the dock is under it and above them where it is above, so the tools never move. They
show what the chosen tool (or the selected object) can change: colour swatches, then each option
as a segmented group. One press picks a value; nothing cycles. The object's Duplicate, Send
backward, Bring forward and Delete are at their right. The tools that are used less are behind
"More tools". At the right are Copy text (`Ctrl+T`), Pin (`Ctrl+P`), the drag grip, Save, **Copy**
as the one accent button, "…" with Copy as a file, Scrolling capture, Open in mdcap, the pointer and
Discard, and Close. A tooltip with the item's name and key, or the reason that something cannot be done (a display whose picture is unknown), stands on the
side away from the selection. When the
display is too narrow, gaps and words go first, then tools go behind "More tools", never the
delivery buttons. A press anywhere on the panel that is not on an item, a greyed one
included, does nothing: it never reaches the selection or the picture underneath. A selection
that is being annotated has no handles, because it can no longer be changed. In a contrast theme
the frame, the panels and the menus have that theme's colours.

- `Enter`, `Ctrl+C` or **Copy**: the finished picture goes to the clipboard and the overlay
  closes. A small pill near the pointer confirms ("Copied 812 x 460") and fades.
- `Ctrl+S` or **Save**: written to the folder (or "Save as" with `Ctrl+Shift+S`: the system's
  file dialog, which does take focus, after the capture is complete).
- **Pin** (`Ctrl+P`): the picture stays on the screen where it was taken. See [Pins](#pins).
- **Text** (`Ctrl+T`): recognised text of the selection, see below.
- **Edit** (`Ctrl+E`): the main window opens with this capture.
- Dragging from the selection's grip drops the picture into another program as a file.
- `Esc`: closes. An annotated selection is kept for editing; the pointer shown with `P` and
  nothing else is not an annotation. An unused capture stays in the
  library and is cleaned sooner. `Shift+Esc` discards it at once. A `Deleted` record is written to the journal
  and flushed first (its id stays used), then the original and the capture's other files are
  removed; if removing fails, a marker lets the next recovery finish it.

The screenshot toolbar includes every annotation tool, Undo and Redo, Copy, Copy file, Save,
drag and Close. Starting annotation freezes the visible SDR raster, selection rectangle, physical coverage
and rounded corners together. Pending last-region lookup cannot move that selection. Copy and
Save wait for the current stroke to end. Esc cancels a stroke or closes the annotation session.
In live mode, the first confirmation freezes the frame. The next confirmation can share it
after the frozen preview has appeared.

**What was shown is recorded, not assumed.** The overlay keeps, for every display, what its
window shows: the key-time picture, the exact bytes of a replacement it uploaded (a rebuilt
HDR preview, a frozen live frame), or *unknown*. That record is changed only by the outcome of
an upload. When an upload fails, every display of that call gets the key-time picture back; a
display where that fails too is unknown. The frozen selection, the loupe and the colour picker
read this record and nothing else, so bytes that were uploaded earlier and are no longer on
screen cannot reach the clipboard. While a selected display is unknown, sharing is blocked: a
confirmation first tries to put the key-time picture back and then asks to be confirmed again,
and if that fails it says that sharing is blocked. Closing and discarding always work.

Whatever the user does, the capture is in the library with its annotations.

## Annotating

The same tools on the overlay and in the main window's editor, from one model.

M2 implements arrow, line, rectangle, ellipse, pen, multiply highlighter and Unicode text.
The options row exposes colour, stroke width and text size. Select an object to move, resize,
recolour or delete it. The editor also has Crop and an eyedropper. Text entry uses a native
edit control with IME and releases the overlay shortcuts until the dialog closes. Object
edits and crop are undoable within the editing session, and the saved objects reopen for editing
after restart.

**The pointer** is an object too. It is captured beside the picture and left out of it; `P`, or
its item on the panel, shows it where it was and hides it again, on the overlay and in the editor.

- On the overlay `P` does not freeze the selection: the pointer lies over the picture, and
  becomes an object when the picture is confirmed or annotation begins. It is hidden again for
  every new capture. In the recording picker `P` keeps its own meaning.
- It lies under every other object, so a redaction hides it as it hides the picture. It can be
  selected, moved, duplicated and deleted. It has no colour and no size to change: it has the size
  of the cursor picture that Windows gives out. That should be its size on the screen; it has not
  been compared yet on a scaled display or with an enlarged pointer.
- A pointer that inverts the screen under it, such as the ordinary text caret, cannot be kept as
  a picture that does the same. Its inverting pixels become black with a white edge of one pixel,
  so it shows on light and on dark. `pointer.png` holds this form, a pixel larger on every side.
- The pointer's place is read once, right after the picture is held. `meta.txt`, the overlay and
  the window found under the pointer all go by that reading.
- The object holds the pointer's pixels and not the name of `pointer.png`, so the content digest
  in the journal covers them. The original stays without it, as it does without any object.
- It belongs to the picture taken at the key. A picture frozen from the live desktop has none.
  When the pointer was hidden, is damaged or lies outside the picture, the key says so.
- A version of mdcap that does not know the object cannot read the capture's annotations and
  keeps it from being shared, as with any object it does not know.

The M4 objects, merged in 0.4.0, use the same model: redaction (solid first,
pixelate or blur from block means on a grid anchored at the picture's origin), numbered steps
that count up from the highest and take a pointer when dragged, callouts placed with their text
like Text, spotlight (rectangle or oval, dim percent), magnifier (zoom 2, 3 or 4, the loupe
beside the source where it fits in the picture, never showing what a redaction above it hides)
and measure (distance and angle, or width and height). On the overlay plain `X` stays the size
separator, so `Shift+X` picks Redact there; the editor takes either. Each has its own line in the objects file and its own options on
the panel; selecting one shows its options so they can be changed afterwards. A repaint of part
of the preview grows to cover any redaction or magnifier it touches, and every mask is drawn
over the object's whole ink so a partial repaint matches the full render. Library and app tests
pass on Windows CI, and the owner used the tools by hand on 2026-12-16: they work. The scripted
annotation rows in `docs\live-batch.md` have not been run. Redact all is part of the
[text mode](#the-text-mode-as-built). Still planned: the other tool
options in the table, step notes, curved arrows and sealed captures.

| Tool | Key | Options |
|---|---|---|
| Arrow | `A` | colour, width, head shape, straight or curved, shadow |
| Line | `Shift+A` | colour, width, dash |
| Rectangle | `R` | outline, fill, width, corner radius, dash |
| Ellipse | `E` | outline, fill, width |
| Pen | `D` | colour, width; strokes are smoothed |
| Highlighter | `H` | colour, width; multiplies, so text under it stays sharp; `Shift` keeps it straight |
| Text | `T` | colour, size, face, background plate or outline |
| Step | `N` | a numbered marker that counts up; colour, size; with or without a pointer and a note |
| Callout | `B` | a speech bubble with a pointer and text |
| Redact | `X` | blur, pixelate or solid; strength |
| Spotlight | `G` | dims everything except the marked rectangle or ellipse |
| Magnifier | `M` | a loupe: source rectangle, enlarged copy, zoom factor |
| Measure | `U` | distance and angle, or the size of a rectangle, labelled in pixels |
| Colour picker | `I` | copies a pixel's colour; `Shift` sets it as the drawing colour |
| Crop | `K` | in the editor; on the overlay the selection is the crop |
| Pointer | `P` | none; shows or hides the captured pointer |

Rules:

- **Everything drawn is an object** with handles: it can be selected, moved, resized, recoloured,
  reordered, duplicated and deleted, on the overlay and next week in the editor.
- `Ctrl+Z` and `Ctrl+Y` undo and redo every change to the objects and to the selection.
- The last options of each tool are remembered. Five recent colours and a small fixed set are on
  the options row; the toolkit's colour picker is behind the last swatch.
- **Redaction is destructive on the way out.** In the library the original pixels are kept, so
  the redaction can be moved later. In anything that leaves the tool (clipboard, saved file,
  dragged file, pin) the pixels under a redaction are replaced, never covered. Blur and pixelate
  are made from pixels reduced far enough that the content cannot be recovered; "solid" is
  offered first because it is the only one that is certain. A capture with redactions can be
  marked "sealed": the original is then destroyed and only the redacted picture remains.
- One image-space composition supplies the overlay, editor, clipboard, flat PNGs, drag files and
  thumbnails. Output checks the decoded base, selection and current object revision against
  the preview. The editor saves revisions serially on a worker and offers output once the
  visible revision has been acknowledged.
- **Revisions are named by their content.** A journal record that commits annotations carries
  the SHA-256 digest and the length of the bytes: the selection's own `used` record for what
  the overlay drew (`initial_objects=<digest>:<length>`, staged as `objects.initial` before the
  record is written), and an `annotated` record for every editor save
  (`objects=<digest>:<length>` and `replaces=`, the content of the promoted file it supersedes,
  or `none`). One rule reads a capture's annotation files, and the reader, the editor's save,
  recovery and retention all use it:
  - The current revision is the file the latest intact record names, and only when the file
    holds exactly those bytes. `objects.pending` with those bytes is the current revision until
    it is promoted to `objects.txt`.
  - A file that no committed record explains makes the capture **view-only**: an `objects.txt`
    beside a journal that commits only the overlay's objects, a promoted file with other bytes
    than the latest record names, an `objects.initial` that is not the selection record's. The
    reason names the file. This holds through Repair library, because it is read from the disk
    and not from a marker: a lost record can never turn an editor revision back into the
    overlay's.
  - An `objects.pending` no record commits is a save that never committed, and the previous
    revision stays current, unless the journal holds a damaged line that may have been that
    save's record. A damaged line proves nothing about its own id field, so every damaged line
    counts except one whose whole record word cannot commit annotations. Then the capture is
    view-only, and Repair writes an `annotation-uncertain` marker for it before dropping the
    line.
  - Nothing is replaced or deleted on a guess. Promotion deletes the old `objects.txt` through
    a handle whose bytes were read and are what the record says the revision replaces, then
    renames without replacing. `objects.initial` is never overwritten. The editor's next save
    replaces an uncommitted `objects.pending` only when it decodes as an annotation document.
- **A save holds the journal lock only to publish.** The new revision is encoded, written to a
  private temporary file and flushed, and the capture's annotation files are read, classified
  and decoded against a snapshot of the journal, all before the lock is taken. The lock is then
  held for the final check and for publication. The check reads nothing again: the journal is
  still the file and length that was read, and each annotation file still has the identity,
  length and write and change times it was read with (only its content can tell on a volume
  without file identities), so the current revision is still the content that was compared.
  Publication is the rename into the staging slot, its directory flush, one append and the
  promotion, whose delete reads back the small file it removes. If the check fails, nothing is
  written and the save decides again from the new state, where different content is a
  conflict. A committed `objects.pending` that an earlier save left is promoted first, under a
  lock of its own. Each save writes one line to `<library>\log\annotation-save.log` with how
  long it held the lock. An interrupted save is settled when the capture is next opened and
  when the library recovers at start: a committed `objects.pending` is promoted.
- **A save conflict keeps the user's edits.** When another window saved a different revision
  first, the edits stay on screen, the conflicting save is not tried again, and the editor
  offers **Discard changes** (`Ctrl+R`). Sharing and opening another capture are
  refused until then. Closing says once what it will do and closes on the second request; a
  save that fails for another reason while the window is closing is treated the same way.
- **Outgoing files live outside the captures.** "Copy as file" and every drag stage their PNG in
  `<library>\handoff\` as `mdcap-<capture id>-<digest>.png`, where the digest is of the file's
  own bytes. A capture's retention never looks there and an outgoing file never keeps a
  capture. Whoever stages a file holds it open without sharing deletion until the clipboard has
  been set or the shell's drag loop has returned. The handoff sweeper (run when a file is
  staged, when the editor starts and by `mdcap-app clean`) deletes a file only when its bytes
  still have the digest in its name, it is not held, it is not among the files the clipboard
  advertises now (`CF_HDROP`, read after the candidates were opened for deletion), and it is
  older than one hour or the directory is over 256 MiB (oldest first, never a file staged in
  the last minute). An unreadable clipboard deletes nothing. Everything else in the directory is
  reported and left. Staging holds the journal lock only for its final check and one rename; the
  base is decoded again and compared through a handle that stays open meanwhile.

## Text, codes and sensitive text

- **Copy text.** `Ctrl+T` recognises the selection. The words are laid over the picture as
  selectable text: drag across them and `Ctrl+C`, or `Ctrl+A` then `Ctrl+C` for all of it, in
  reading order with line breaks kept.
- **QR codes and barcodes.** Found in the same pass; each is outlined, and a click offers its
  content: copy, or open if it is a link (shown in full first, never opened unseen).
- **Sensitive text.** In the same pass, pieces that look like e-mail addresses, telephone numbers,
  card numbers (checked with the Luhn sum), IBANs, IP addresses and long random strings (keys and
  tokens) are marked. "Redact all" puts a redaction on each; each can be removed again.
- **Engine.** Recognition is an interface with one implementation at first: the engine built into
  Windows (`Windows.Media.Ocr`), which runs offline and reads the languages installed on the PC.
  It is fair on ordinary text and weak on small or stylised text. The helper program can later
  host a better model behind the same interface. The barcode reader uses the pure-Rust rxing
  decoders. Sensitive-text rules use format checks, checksums, entropy and optional user regexes.

Recognition runs only when asked for (the owner did not want history searched by text), so no
capture is read in the background.

### Calling recognition from the overlay and editor

- On Ctrl+T or **Select Text**, snapshot the current selection from the frozen image or the
  editor preview. Use the same SDR appearance the user sees, composite any transparency and
  convert the crop to top-down, tightly packed luminance. Prepare large images on a background
  thread. Keep the source generation and crop origin with the job. At integration, send the
  request and crop pixels to the restartable `mdcap-app codec` helper. The helper owns one
  `Recognizer`, constructed with `WindowsOcr` and a `SensitiveDetector`. The current library
  can be exercised in-process by headless tests.
- Start a `Request` with the image, preferred BCP 47 tag and a wall-clock timeout. Query
  `WindowsOcr::installed_languages` on a background thread when populating language choices.
  Windows OCR tries the requested installed tag, then related tags, the Windows profile,
  then another installed language. The result reports the language used. If Windows fails
  while reading OCR lines, words, or rotation, surface the OCR error alongside any decoded
  codes. If the image exceeds a stage's dimension limit, the UI can retry with a scaled crop
  and apply the inverse scale. OCR, barcode decoding and redaction report their status
  independently. Redaction requires OCR text.
- Poll the helper reply from the UI's normal update loop and cancel the job when the crop
  or source changes or the view closes. Accept only a result for the current source generation.
  Inside the helper, `Job::poll` reports a timeout or cancellation promptly. The worker retains
  its slot until the native operation reaches a terminal state. If `Recognizer::state` reports
  `Stalled`, show that recognition stopped responding and stop retrying against that process.
  End and restart the helper before issuing another recognition request.
- Offset word and line rectangles and code quads by the crop origin, then apply the same
  display transform as the image. Boxes are in original image pixels, including when Windows
  reports rotated text. `Text::lines` is in reading order, using whitespace gutters and the
  recognizer language's layout direction. A text-only line keeps its position in the
  engine's sequence and separates runs of positioned lines. Use the logical word indices
  for selection. `Text::copy_words` joins the selected range for Ctrl+C, including the
  whole logical text of any interior lines. `Text::copy_all` preserves line breaks.
- Show each code's decoded text and offer **Copy**. For an inspected link, show the full
  canonical target, the destination host where present, and any flags before offering a
  separate open action. Launch only `InspectedLink::target` after confirmation. Inspection
  is offline. Shortener detection uses a local host list and look-alike detection uses
  Unicode confusables and script information. Barcode outlines can be approximate or
  unavailable depending on the decoder.
- **Redact all** turns each suggested region into a regular redaction object in the source
  image coordinate system. Use one undo transaction and allow individual removal. Keep the
  normal export path that burns redactions into output pixels. A suggested rectangle covers
  the full boxes of all words that could contain the match, including repeated words whose
  boxes could be exchanged. The common recognizer clips word boxes to the request image.
  A clipped box establishes no character coverage because OCR supplied whole-word geometry.
  A match without verified pixel coverage is reported as
  `IncompleteGeometry` with its line and text range. The report also identifies OCR lines
  that could not be reconciled and detectors disabled after a panic in the helper session.
  Treat Redact all as incomplete unless `SensitiveReport::is_complete()` succeeds and the
  objects were applied. Show these reasons and offer manual redaction of the affected
  content. OCR text remains available for copying when the alignment work limit is reached.
  Report scan input or match limit errors alongside any successful OCR and code results.

### The text mode as built

Built 2026-12-23. The two sections above are what it does; these are the choices they left open.

- **One reading, one process.** `mdcap-app codec --recognise` is a second worker mode beside the
  encoders' `--worker`, whose protocol did not change. It has the same boundary (a hidden process
  in a job, 1 GiB of commit, a processor-time limit, bounded pipes, the pixels in a section it
  can only read), reads one picture and exits. A native call that never returns costs that
  process, no text stays in memory after it, and nothing is resident. A process that crashes or
  answers nonsense is replaced once within the same 25 seconds, then the user is told; one that
  runs out of time is ended and the user is told. Leaving the mode ends it at once.
- **The reply is not trusted.** Counts and lengths are bounded before memory is taken, every box
  must lie in the picture that was sent, every word's range must be whole characters of its line,
  and nothing may follow the end. Links are not in the reply: the parent inspects each code's
  text itself.
- **The mode.** `Ctrl+T` or the **Select text** icon beside Select enters it and leaves it. Nothing
  is drawn on what was only read (the text pointer says that it can be selected); selected words
  are tinted blue, sensitive items have an amber wash and edge, codes the selection's outline.
  A press on a word selects it and a drag extends the range. On the overlay a text bar
  takes the dock's place: Back, how many words were read and in which language, how many items
  look sensitive with **Redact** and their number, **Copy text** (the selection, or all text
  without one), a menu with the codes that could not be placed and the other installed
  languages, and Close. `Esc` closes a code's card,
  then the mode. Any drawing tool, undo, delete or `P` ends the mode and does what it does. This
  is the overlay; the main window's editor has the same rules in the form of its own design
  ([Text mode](docs/ui-design.md#text-mode-recognised-text-codes-sensitive-text)), below.
- **The mode in the main window.** Words are not tinted, sensitive items are framed amber with a
  row and a tick each in a panel, and **Redact** covers the ticked ones. The mode then stays on:
  the rows say "Redacted" with an Undo each, and covered words are gone from the list and from
  what is copied ("[redacted]"), because the reading is older than the redaction. Undo and Redo
  keep the mode while only these redactions come and go; any other change ends it. With something
  left over it ends as on the overlay. It also stays on when nothing was found or the reading
  failed, so that another language can be picked. A code's row is its card: the whole link, its
  host and warnings; **Open link** works only when all of that is in view and has stood still for
  0.7 seconds, and a link too long for the panel can only be copied.
- **The pointer and the outline.** What is read is what shows: with the pointer shown, a word
  under it is read as far as it can be seen, so hide the pointer first when Redact all must find
  everything. Outside a freeform outline there is nothing to read. Leaving the mode without a
  change gives the selection back as it was, with the pointer over it.
- **`Ctrl+C` with nothing selected** copies nothing and says how to select: the mode never
  guesses between the picture and the text. The Copy button in the toolbar and `Enter` still
  copy the picture.
- **A code's card** stands beside its code and shows the kind, the text, and for a link the whole canonical target, "Goes to"
  with the host, and a sentence for each flag. **Open** is offered only when all of the
  target fits on the card and is plain ASCII, works only 0.7 seconds after the card appeared (so
  the second half of a double-click does nothing), and passes the target through link inspection
  again on its way to the shell. A long host goes on as many rows as it needs, filled from its
  end and broken at dots, because the end says whose it is. A target too long for the card can
  only be copied, and there the start of the host is what gives way. On the
  overlay the shell gets the link while the overlay stays; it closes, as `Esc` would, once the
  shell has taken it, and stays with the reason when it has not.
- **Redact all** adds solid black redactions with 2 pixels of room round each word box, on top of
  the other objects, in one undo step. With nothing left over, Select becomes the tool. With
  something left over the note says what, first, because a long note is cut at its end, and Redact
  becomes the tool. The lines that hold what is left (a match with no certain place, a line that
  could not be checked) keep their amber boxes, on screen only, until a redaction holds each of
  them, the crop changes, the redactions are taken back or the text is read again. The note never
  says that everything is covered, only what was, and that reading can miss text. Text turned by
  half a degree or more counts as something left over: its boxes are worked out from the angle,
  not measured.
- **Items broken over lines.** Each line is checked by itself, then joined with the next line of
  its column (under it, overlapping it, of a like height and within about a line and a half), and
  on through lines that are one unbroken run or groups of figures. A match over the break is
  covered on every line it is on. Keys of a fixed length, IBANs, card numbers and tokens with a readable header prove
  themselves; a token's signature is whole when it has its algorithm's length. A random string
  has to fill its line to the edge, and its remainder has to look like more of it (a figure, a
  capital inside, or 20 characters). If the remainder is a whole line that could be a word, that
  line is a gap. Columns of names or figures of one length are not joined. Not found: a first
  name broken inside before the rest of an e-mail address, which looks like a word above an
  address, and the user's own patterns, which are checked line by line.
- **Addresses and numbers.** E-mail addresses take letters of any alphabet on both sides of the @.
  Telephone numbers are found from an international prefix, from a label before them (telefon,
  tel, gsm, cep, phone, mobile, fax, also with "no" or "number"), or from their shape: the ones
  there were, and Turkey's with the trunk 0 (`0532 123 45 67`, `0 532 123 45 67`, `0532 1234567`,
  and a mobile number in one piece). The shapes are exact, so dates, prices, version numbers and
  the figures along an axis stay out.
- **Editor.** The picture read is the editor's preview, so text under a redaction is not in it. A
  view-only picture cannot be read: which redactions belong to it may not be known.
- **Overlay.** `Ctrl+T` freezes the selection as a drawing tool does, from the overlay's record of
  what each display shows, and a selection on a display whose picture is not known is refused
  with the reason. Leaving the mode without having drawn anything gives the selection back.
  Copied text goes through the shot's own worker, after the original is on disk. The mode is not
  there while the live desktop or a frame frozen from it is shown, as the drawing tools are not.
- **Large pictures.** Windows reads up to 10,000 pixels a side. A larger one is read from a
  smaller copy and the boxes are put back; the mode says that small text may be missing, and
  Redact all counts that as a reason it is not everything.
- **Small pictures.** A picture under 100 pixels high or wide, as a selection round one line of
  text is, gets a border up to that size in the colour most of its edge has before Windows reads
  it, and the boxes are put back. Only the short side gets one.
- **No copy on the interface's thread.** The picture is shared with the worker, which makes the
  luminance from it. Drawing on it while the worker still holds it works on a copy.
- **Language.** Windows' own order for the user's profile decides. Where several recognition
  languages are installed, the mode offers them, and a pick reads again and lasts
  for that window or overlay. On the overlay a pick whose reading finds nothing is forgotten,
  since the mode ends and takes the row to change it with it. There is no setting for it yet.
- **Not offered:** the user's own patterns for sensitive text. The detector takes them; there is
  no setting to write them in.
- **Privacy.** What was read is only in the mode's memory and, when copied, on the clipboard. It is
  in no log, journal, `meta.txt` or crash report, and no message quotes it. A redaction object
  says where, not what.

New in the shipped graph, all through `mdcap-recognize`: `rxing` 0.9.4 without its default
features (all symbologies, the multi-code readers and `encoding_rs` for codes that name an
encoding; no image formats, no encoders, no client parsers), `url`, `idna`, `percent-encoding` and
`unicode-security` for links, and `regex`, `base64` and `serde_json` for sensitive text. Writing a
decoder for twenty symbologies or a URL parser by hand is not a bounded job. Together they add
4.22 MB to `mdcap-app.exe` and nothing to `mdcap.exe`, and both pass the release import check
with its list unchanged.

## Pins

A pin is a capture floating on the screen above other windows, for comparing, copying from or
keeping a reference in view.

- Appears exactly where it was captured, at the same size, with a thin frame.
- Never takes focus. Drag to move, wheel to zoom, `Ctrl`+wheel for opacity, double-click or `Esc`
  with the pointer over it to close, right-click for a menu (copy, save, edit, click-through,
  close all).
- Click-through mode: the pin lets the mouse through to what is under it; it is switched back
  from the tray.
- Pins are excluded from later captures by default (a setting), so a reference pin does not end
  up in the next screenshot.
- Pins live until closed or until mdcap exits; restoring them at the next start is a setting.

**As built (2026-12-23).** The look and the words follow
the overlay design (`docs/ui-design-overlay.md`, section j), except where this says so.

- **Ways in.** `Ctrl+P` or the dock's Pin on the overlay; Pin on the quiet flow's card; in the main
  window `P`, `Ctrl+P` or "Pin to the screen" in the menus, for the open screenshot or for those
  selected in the Library (ten at once at most); `mdcap-app pin --add <capture id>` by hand. The
  pointer gave its key to it there and is in the editor's More menu; on the overlay `P` is still
  the pointer.
- **The picture** is the one Copy gives: annotations and redactions are burned in, and what a
  freeform outline or a window's corners cut away is transparent and lets the mouse through. The
  capture is committed first (rule 3). The pin then holds its own copy in memory, so deleting the
  capture leaves the pin on the screen. A view-only capture cannot be pinned. One that was cropped
  in the editor lies over the part the crop left.
- **Under the pointer** the frame takes the accent and four buttons show at the top right: Copy, Let
  the mouse through, More, Close. A picture too small for them has the right click only. The menu
  has Copy, Save as (PNG, the system's dialog, which takes focus as every Save as does), Open in
  mdcap, Let the mouse through, Opacity (100, 75, 50, 25), Actual size, Close, Close all pins. The
  design's soft shadow is not drawn: a shadow that is part of the window would catch the mouse.
- **A scrolled page** can be pinned from its result (`Ctrl+P` or its "…" menu). A picture with a side
  longer than all displays together starts at the largest zoom step that shows it whole on the
  display it was scrolled on, or at 10 % when none does; "Actual size" is in the menu. No pin is
  longer than 16,384 pixels at any zoom, since Windows draws with 16-bit sizes: a page longer than
  that says so when its actual size is asked for. A page holds at most 50 million pixels, so one
  always fits the pins' limit alone. If Windows does not show a size, the pin goes back to the last
  one it showed and says so.
- **Zoom** goes in fixed steps from 10 to 800 %, so 100 % is always passed, and keeps the point
  under the pointer. It scales by the area each pixel covers: smooth when smaller, square pixels
  when larger. A large picture takes a quarter of a second to scale, so a thread of its own does
  it and typing elsewhere does not wait. **Opacity** goes from 25 to 100 % in steps of 5.
- **`Esc` without focus.** While the pointer is over a pin, and only then, the pin process has a
  low-level keyboard hook that takes a plain `Esc`. A registered hotkey would work over an elevated
  window too, but the overlay registers the same key: with the pointer resting on a pin when
  the capture key is pressed, the overlay would open without its `Esc`. The hook asks at the key
  which window is under the pointer, so an overlay in front of the pin is closed and not the pin.
  Over an elevated active window Windows does not call the hook; the button and the menu still
  close. While a delayed capture counts down, `Esc` with the pointer on a pin closes the pin.
  The whole key is the pin's: its repeats and its release do not reach the program either, and the
  process stays for them after its last pin. A release that never comes (the lock screen took it)
  is given up after a second and a half without a sign of the key.
- **A double click** closes the pin when its second press comes up, so the release does not go to
  the window below. A second press that moves on is a drag.
  With Windows' "Scroll inactive windows when hovering over them" off, a mouse hook with the same
  short life brings the wheel to the pin.
- **The menu** belongs to a window that is not active, so Windows would not close it on a press
  elsewhere. Two hooks do, for as long as it is open. It has no arrow keys.
- **Displays.** A pin keeps its size in device pixels on every display. The place the user gave it
  is kept apart from the place it is shown at: when its display goes away it is shown on the
  nearest one, and when the display comes back so does the pin. It stays above a borderless
  full-screen program and is covered by an exclusive one. Sleep and an Explorer restart change
  nothing; its topmost place is asserted again after both kinds of change. When the scaling of its
  display changes, or it is dragged to one with another, its frame and buttons are drawn anew.
- **The tray.** Pins ▸ Unlock all, Close all, and each pin by its window's title, ticked while the
  mouse passes through it. Choosing one makes it take the mouse again and brings it to the front.
  The pin process publishes its list in named shared memory, which goes with the process; the
  resident reads it when its menu opens and posts the choice back. It keeps nothing, asks nothing
  and has no timer for it.
- **Left out of captures.** The windows carry Windows' own exclusion, so screenshots, recordings
  and other programs' captures show what is under them. With the setting off they are captured; a
  change applies to the pins on the screen at once. If Windows refuses the exclusion, a line at the
  pointer says so. Settings that cannot be read count as on. A pin is never offered as a window to
  capture, and one that is left out hides no edge and no control under it from the overlay.
- **Coming back.** With "Bring pins back at start" on (off by default) `<library>\pins` holds one PNG
  for each pin and `pins.txt` with place, zoom, opacity and whether the mouse passes through; no
  titles. It is written when a pin is made, closed, or left by the pointer after a change. The
  resident starts `mdcap-app pin --restore` once, after its first reading of the settings, and only
  with the setting on. A capture the journal no longer has is not brought back, whoever deleted it,
  and its PNG goes then; until that start the PNG of a deleted capture stays in the folder.
  Closing a pin or turning the setting off removes what was kept. This folder is not counted in
  the library's size limit.
  What could not be brought back is told, with the way out (Repair library for a damaged journal,
  else turning the setting off and on), and stays saved, beside the pins made since, until it can
  be read or the setting is turned off. A pin whose PNG is gone can never come back: it is told once
  and forgotten. The PNG of a deleted capture goes at that start whatever else is damaged; with a
  damaged journal, a capture counts as deleted when a record says so, not because it is missing.
  The same holds for pins of an earlier run while the
  settings cannot be read; they come back when they can. A `pins.txt` that is damaged as a whole or
  of a later version is not written over: a line says that new pins are not kept, and that turning
  the setting off and on starts anew. Every failure to save is told, once until a save succeeds.
- **Limits.** 24 pins, and 64 million picture pixels in all (256 MiB); one more is refused with
  the reason. Zooming in stops at a window of 16 million pixels, and where the windows of all
  zoomed-in pins together would pass 64 million (256 MiB).
- **Quit.** Quitting mdcap closes the pins, and Setup asks them to close when no tray program is
  running. An update ends them the same way: see [Updating](#updating). From then on the process
  takes no more requests; one it has taken is still saved when pins are to come back. A Copy or a
  Save as that was started is finished first, its dialog included, and the pins stay until then.
  After a crash of the tray program they stay, and the next one finds them.
- **Cleanup** makes way for every announced role, and pins are one: while a pin is on the screen no
  library cleanup runs, "Clean now" included.

**Not proved.** CI runs the program on its one 96 dpi display with drawn pictures and synthetic
input. Never tried on a real PC: a touchpad, two displays with different scaling, unplugging a
display, sleep, an Explorer restart, a full-screen game, an elevated active program, HDR (the
pin shows the SDR picture), and the exclusion in a recording. The hand checks are in
[Live batch](docs/live-batch.md#pin-hand-checks).

## Recording

### Flow

1. `Win+Shift+R`: the same frozen overlay, in recording colours. Select a region, click a window
   (the recording then follows that window, even when it moves or is covered) or press `F` for a
   display.
2. A bar under the selection: sound (off, system or application), pointer on or off, frame rate
   (30, 60, 120, display), countdown, codec (`V`: H.264, HEVC, AV1), Keep HDR (`H`, only where
   a display is in HDR mode) and **Record**, all of it in recording red where it was cyan.
   The last choices are kept. Keep HDR can be turned on only with HEVC or AV1 and for a
   region or display that is in HDR mode; pressing it otherwise says why, and choosing H.264
   turns it off. `Enter` starts.
3. A countdown of three (can be turned off), a large digit in a ring in the middle of the
   region, then the overlay goes away. What stays: a thin frame
   just outside the recorded region and the bar hanging on it. Both are left out of the recording
   by the system (`WDA_EXCLUDEFROMCAPTURE`) and never take focus.

```
  +- - - - - - - - - - - - - - - - -+
  |        recorded region          |
  +- - - - - - - - - - - - - - - - -+
          (*) 0:12  ||||  [pause]  [Stop]  [discard]
```

   The bar has the time, the level of the recorded sound, Pause, **Stop** with its word, and
   Discard; the time's tooltip has the region's size, the megabytes and when the file was last
   secured. A problem with the sound is said on the bar itself. Paused, the dot becomes the word
   and the frame turns white and dashed. The Discard question takes the bar's place: "Discard
   this recording?" with Keep and Discard. On a whole display the bar is at the top middle; two
   seconds after the pointer left it, it rests as a pill with the dot and the time, and the
   pointer opens it again.

4. `Win+Shift+R` again, or **Stop**: the file is closed and the trim window opens (a setting can
   make stopping silent: saved, path copied, a notice shown). **Pause** stops frames and sound;
   the file has no gap. The elapsed time stops at the completed pause checkpoint.
   R20 completion defers automatic editor opening while another capture is active; a newer
   completed take supersedes an older deferred editor, and the folder copy proceeds independently.
   The deferred editor is skipped after 30 minutes; its clip remains in the library.
   The recording bar names the control Pause or Resume according to the
   presented recording state. During discard confirmation or transitions it is unavailable.
   A resume requests Running even after an automatic pause; the recorder decides whether the
   target is available. A double-click cannot immediately reverse the request.
   The pause point follows the muxer's pause contract in
   `crates\mdcap-mux\NOTES.md`: sound stops at the end of a whole 1,024-sample block, which is
   also the video checkpoint and the resume time; the AAC encoder is not drained at a pause (it
   keeps running across it), only at stop, including stop while paused. The Paused reply accepts
   the command. The last-saved time shows when the checkpoint is recoverable. A crash can lose
   the AAC still buffered in the encoder (two blocks, or 42.7 ms, in the S4 measurement).
   Stop and Discard can interrupt checkpoint preparation. WGC holds its frame pool
   (about 190 MiB for three 4K FP16 buffers) and any visible capture border.
   **Discard** asks once.
5. The tray icon is red with the time while recording. It stays red, with "recording status
   unknown", for as long as the take may be alive, including after the tray was restarted or
   lost contact with the recorder; the key and the tray item are then Stop for that take.
   If requested sound is lost, the capture-excluded bar shows the warning. The tray reports it
   after capture admission closes.

### What is recorded

- **Target:** a region of a display, a window (followed), or a whole display.
- **Window availability:** minimizing, hiding or cloaking the target closes admission through the
  same checkpoint path as Pause. This includes windows that hide to the tray. Status reports
  `TargetMinimized` for an automatic pause. The tray and visible bar show the reason, and an
  existing manual pause keeps its reason. Apps that briefly hide and re-show, for instance during
  a fullscreen transition, also need an explicit Resume. Restoring makes
  Resume possible. A Resume while the target is still unavailable returns to Paused with
  `TargetMinimized` before admitting media. A window already unavailable at Accept starts paused
  with media setup deferred until Resume. Destroying the window stops the take and saves its
  playable prefix, including during a pause. Sealed window pauses wait on events and the disk
  stall deadline for outstanding writes. Checkpoint preparation uses bounded timed waits.
  Display and region pauses retain their 200 ms capture-worker maintenance check.
- **Frames** come from the compositor on the GPU and stay there: capture texture, colour
  conversion and scaling by the video processor, hardware encoder. No frame crosses to main
  memory. Frames are stamped with the time the compositor made them, so the file plays back at
  the true pace even when the screen did not change for a while; a setting forces a constant
  frame rate for editors that need it.
- **Rate:** up to the display's own (143 on the owner's). If the encoder falls behind, frames are
  dropped at the source and counted; the count is shown on the bar and kept in the recording's
  record, so a dropped frame is never a secret.
- **Source:** Windows.Graphics.Capture for a followed window. For a display or a region, the
  choice between Windows.Graphics.Capture and DXGI duplication is **pending** the step-0
  measurements now running (2026-12-05).
- **Codec:** AV1, HEVC and H.264 use Media Foundation's hardware encoders with constant
  quality and a bit-rate ceiling. The codec is settled while the recording is still being
  prepared, before the bar says it is recording: AV1 or HEVC has to return a usable first
  key picture from a streaming encoder within two seconds. If it does not, or the encoder is
  unavailable, the take is prepared as H.264 SDR and the bar shows the reason. The file, the
  sound and the take's clock start only after that, so a fallback loses and repeats nothing.
  The two seconds bound what mdcap waits for, not a driver call that never returns: such a call
  holds the start, with the bar still saying that it is starting.
  H.264 starts without any such check. If H.264 cannot start, mdcap reports the error. See
  spike S4.
  The shared application delay-loads Media Foundation. Screenshots can start on Windows N.
  The recorder and recording editor check for the Media Feature Pack before using media codecs
  and show **Media Feature Pack required** if it is absent.
- **Quality:** high by default, normal colour (4:2:0 chroma). Coloured text edges may come out
  slightly soft; the owner accepted this on 2026-12-05.
- **Length and disk:** no cap on length or size. When free space on the recording's disk falls
  to about 1 GB, the recording stops by itself, the file is finished and kept, and a notice says
  so (owner, 2026-12-05).
- **Measured in S4** (synthetic 3440 x 1440 source at 143 frames a second, one minute each, with
  other spikes sharing the GPU): AV1 and H.264 held 143.000 with no dropped frame; HEVC held 137
  and dropped 360 frames in the minute, and none in a 15-second repeat. The cause of HEVC's
  1.6-second stall was not found. CPU outside the encoder calls was 5.44 % (AV1) and 5.47 %
  (H.264) of one core, against the 5 % target, on a shared machine with instrumentation. The
  ten-minute run is still owed by the owner.
- **H.264 is the choice for files that must play anywhere** (old players, chat programs, video
  editors). It is 8 bits, so it is not offered together with "keep HDR" (shown on the bar). Its
  levels cap size times rate; measured in S4 at 3440 x 1440: level 5.2 stops at 107 frames a
  second, level 6.0 takes 143. mdcap asks for level 6.0 when the size and rate need it. On an
  encoder that refuses it, the highest fitting rate is a future picker option.
  (H.264 gave the smallest file in S4's test pattern, 5.94 MB a minute against about 17
  for the others;
  that pattern says nothing about equal quality.)
- **Playing AV1 and HEVC back** in the trim editor needs Media Foundation decoders from the
  Windows AV1 and HEVC Video Extensions. Both decoded fully with the extensions installed in
  S4. Without one, the editor names the extension that is missing; trimming and exporting
  without re-encoding still work. An HDR10 clip is shown converted to SDR by the display
  driver, and only where the driver says that it can. There is no H.264 copy of an AV1 or HEVC
  clip yet: see the [recorder plan](docs/recorder-plan.md#trim-editor-hook).
- **Sound:** WASAPI loopback captures the system mix or one application's process tree.
  Application sound follows the selected window's process by default. The recorder also accepts
  an explicit application selection by PID, creation time and executable path.
  For a region, the application is the owner of the frontmost window that shows at the
  region's centre when capture starts. The rule looks at that one point, front to back. A
  window counts when it is shown, whether or not it accepts input (a window disabled by its
  own modal dialog counts). A window with a window region counts only if the region contains
  the point. Overlays that pass input through and fully transparent windows are looked
  through. Where Windows cannot say whether a per-pixel-transparent window is solid at the
  point, its own hit test decides, and if that does not confirm the window the choice ends
  with no application: the window behind is never taken on a guess. Two kinds of window
  cannot be decided at all and also end the choice: a topmost window composed without a
  redirection surface (DirectComposition overlays, which take hits where they are
  see-through; an always-on-top application window built the same way, such as a
  browser's picture-in-picture, counts as its application's when it has a caption, can be
  activated, is not a tool or layered window and the point is in its client area) and a packaged app's frame whose content process cannot be found. A window
  of the shell process (the desktop, the taskbars and, usually, Explorer windows) means no
  application either: most programs are started by the shell, so its process tree is not
  one application. The choice runs on one lookup thread shared by all takes and has
  500 ms; no application, or no answer in time, records silence with the reason. The
  recording bar shows the chosen name. Application sound
  uses the Windows process loopback API and follows the selected process: the sound of its
  process tree is recorded up to the instant that process exits, and a child process that
  outlives it is not recorded afterwards. Nothing about the application can end, shorten or
  shift the audio track. If capture is unavailable, the process exits, or its packets cannot
  be placed, the track continues as silence on the recording's clock to the final video
  boundary and the bar and tray show the reason. While the process runs, a capture error
  or a slow activation is retried (after 250 ms, doubling to 5 s); the bar says so and,
  once sound is back, that it was interrupted. Only the exit is final. A change of the
  default output device is such a case if Windows invalidates the capture; the application
  itself keeps playing on the device it opened. Whether Windows does invalidate it is not
  yet measured (live batch). Closing the recorded window
  still follows the video target's Stop path. AAC in the MP4. A
  sound level mark on the bar shows that sound is arriving. Measured in S5 with two test tones:
  per-application loopback kept the other program's tone 76 dB down. Click timing varied by 0.3 to
  0.6 ms within a run; the fixed offset between the loopback stamps and the render clock was
  between about 5 and 13 ms and differed from run to run. On the Windows 11 laptop's Realtek
  Speakers endpoint, loopback click timestamps were 16.3 to 17.0 ms after the render clock in
  the editor preview test. **The recorder places sound by the loopback stamps and accepts that
  offset.** In R15's live flash-and-click tests the sound sat
  about +9 ms (steady stream) or about +1 ms (stream started during the take) from the render
  clock, inside the 20 ms budget, which those tests check for display and region takes, live,
  finished and recovered. The recorder cannot see another program's render clock, so it does not
  correct for the offset. Each take's log records the loopback delivery delay and clock fit.
  Laptop run D (11 December 2026, Realtek output, 60 Hz) put every system-loopback take
  +15.5 to +16.3 ms from the render clock, whatever the flash's composition delay (9 to
  21 ms), and the R17 take on the virtual cable +94.9 ms with the clip 0.7 ms from an
  independent loopback tap. The offset belongs to the sound endpoint, not to a video frame.
  Its loopback stamps also lead delivery there by 10 to 20 ms: Windows stamps the packet
  with the time its sound reaches the output. Application takes were +19.6 to +23.9 ms,
  the same endpoint offset plus process loopback's own run-to-run few ms (S5). The live
  application test therefore holds the clip to an independent process-loopback stamp
  and reports the distance to the render clock for review. Run E measured the clip
  0.7 to 2.4 ms from that stamp, the process stamp 1.9 to 8.5 ms after the system mix's
  and the system mix's 16.6 to 17.0 ms after the render clock; the test's limits are 6,
  15 and (against the render clock) 40 ms. Sound that arrives during a pause but is
  stamped after the resume point is kept for the resumed span.
  The owner accepted the current AAC priming behavior based on R15's measurements. Drop the
  negative-start priming packet and leave the first AAC block (about 21 ms) silent.
  Preserving the packet with edit-list timing is a possible future improvement.
- **Placing the sound in time** (S5, second round). The system-mix "discontinuities" were not lost
  sound: the flag came only on the first packet, and the gaps and overlaps came from placing every
  packet by its QPC timestamp, which jittered by about ±40 frames while the device position moved
  exactly 480 frames a packet. Sound is now placed by device frames: the start is anchored to QPC
  with a fit (the median offset) over the first packets (up to 17, about 170 ms); when the
  accumulated error passes 96 frames (2 ms) in either direction a new fit is made, and when the
  device position goes backwards or resets the stream is anchored again. Per-application loopback
  reports device positions of zero, so there the lengths of the packets are the frame counter.
  After the change the four-second test runs had no gaps or overlaps inside the recording, and a
  five-minute run on this PC's device (Sound BlasterX G6) drifted +0.016 ppm against QPC. Still
  unexplained: a 384-frame hole in the device position when a tone starts, and one step in the
  clock offset.
- **Placing application sound.** Process loopback delivers 48 kHz stereo with QPC stamps and
  no usable device positions, so it has its own, simpler model: a sample-position clock.
  Output sample `k` is due at `gate + k / 48,000` on the recording's active timeline (a pause
  moves the origin). Packets follow one another by frame count. A packet's stamp only gives
  an error against that count. Errors within 10 ms are jitter or drift and are removed by
  steering the resampler by at most 500 ppm, so one odd stamp never inserts or removes
  sound. A shift (silence for a hole, a trim for an overlap) needs three stamped packets in a
  row beyond 10 ms with the same sign, and the packets wait until it is decided, so sound
  after a real hole is never written early. Stale stamps inside running sound take the same
  vote. Independently of all packets, silence is written
  up to the position the clock passed one delivery window (at least 200 ms) ago; a pause or
  stop waits that same time for sound stamped before it. Stale,
  overlapping and unstamped packets therefore cannot hold the track back: it always has the
  recording's duration. If for a second more sound is dropped than placed, the recording
  says that the application's sound is incomplete.
- **Audio endpoint changes:** the recorder follows the Windows default render endpoint for
  the Console role, the same role used for initial capture. A dedicated MTA thread owns
  the loopback stream and its MMDevice and WASAPI session notification registrations.
  Default changes, session disconnects and invalidated streams reopen on the current default.
  If no default exists, device notifications wake the thread for another attempt. A failed
  open with a transient error retries with a 250 ms to 5 s backoff, including while paused.
  An unsupported mix format waits for a device notification. Setup waits up to 500 ms for
  the first open. The video gate decides whether unavailable capture needs a warning and silence.
  The audio worker keeps one 48 kHz stereo AAC encoder. It remixes by the endpoint's channel
  layout and starts a fresh resampler and clock fit at the replacement rate. The old packet
  end and the first usable replacement stamp measure the dropout on the common QPC timeline.
  Silence already fed during the outage covers part of that same interval and advances the
  same sample cursor. The tray shows one sound notice per take and reports missing system sound
  when no endpoint opened. The meter returns when capture recovers.
  Pausing keeps the AAC block and video IDR boundary. The endpoint may reopen in the background
  and the audio worker uses the new format at resume, with paused time excluded.
  A terminal close while running drains buffered AAC before reporting failure. Stop allows up to
  500 ms for the final capture drain and close. A timeout produces a warning if the tail needed
  silence padding. A recoverable WASAPI failure at the final drain uses the device-change warning.
- **HDR:** on an HDR display the recording is SDR by default (converted as in
  [Colour and HDR](#colour-and-hdr)). Keep HDR records HDR10 for displays and regions in
  HEVC Main10 or 10-bit AV1. WGC supplies scRGB, converted to P010 with PQ and BT.2020.
  The MP4 uses the display's mastering characteristics and signals unknown content light
  levels. Followed windows use WGC's BGRA8 output and reject Keep HDR. Live HDR verification
  is a reference-hardware batch item. Unavailable mastering metadata uses SDR with a
  bar warning. A display HDR-mode change during Keep HDR finishes the recording safely.
  SDR uses sRGB transfer with BT.709 primaries and matrix, in limited range. AV1 and HEVC
  refuse explicit colour conflicts. The H.264 muxer rewrites the SPS colour fields and
  carries the corrected SPS in `avcC` and in `avc3` samples. If the SPS cannot be verified,
  the muxer keeps the original bytes and uses matching MP4 colour when known.

### The file survives

The recording is written as fragmented MP4: a header, then self-contained pieces of about a
second, each flushed when complete. If mdcap, the encoder or the PC dies, everything up to the
last piece plays. On a normal stop the file is rewritten once into an ordinary MP4 with its index
at the front (quick, no re-encoding), which is what uploads and players prefer. At the next start
mdcap finds any unfinished recording and offers it, also one whose `tmp` marker was lost, once
the recorder that started it has exited and its folder has been quiet for a minute. Measured in S4: a recording killed 6.35
seconds in played through 6.000 s for all three codecs, with no repair needed.

Live finish after a write failure publishes only the acknowledged prefix. After a crash,
recovery keeps structurally valid surviving fragments, including a complete fragment beyond
the last live acknowledgement. Record the acknowledged byte count in the marker on a future
write-failure follow-up. The 20-second writer watchdog measures progress at completed batch
boundaries and cannot observe bytes inside a pending write or sync. During backpressure the
recorder drops and counts source pictures until the writer resumes or the watchdog fires.
A timed-out progressive rewrite can publish the fragmented file. If the clip is already
durable when the journal lock times out, the recorder reports it saved and leaves the
marker for recovery to index.

The muxer is written by hand (`crates\mdcap-mux`) and is **required, not optional**: Windows'
fragmented MP4 sink worked for AV1 and H.264 in S4 but rejected the NVIDIA HEVC stream, so it is
no fallback for HEVC. Whether the hand-written muxer's files play in real players is not yet
proved (see [Crates](#crates)).

### Trim and export

A small editor in the main window: the video, a timeline with a strip of frames, handles for the
start and the end. Cuts in the middle: `I` and `O` still move the outer start and end;
`Shift+I` and `Shift+O` mark the piece to cut at the picture on screen, `X` cuts it, `Shift+X`
puts back the cut piece under the paused playhead, and `Ctrl+Z` undoes. Playback jumps over cut
pieces. Export closes up the kept pieces without re-encoding: each starts at its preceding key
frame, so a cut can come out shorter than marked, and pieces that meet after that are joined.
`cuts.txt` stays `mdcap-cuts 1` for one kept piece (readable by 0.2.0) and is `mdcap-cuts 2`
(one `keep` line a piece) for several.
The arrows step frame by frame. The preview plays the sound, in step with the picture (owner,
2026-12-05). **Export:**

- **MP4, exact (post-v1):** the kept parts are encoded again on the GPU (fast for short clips), in the
  recording's codec or another of the three; H.264 here is the way to make a copy that plays
  anywhere from an AV1 recording.
- **MP4, without re-encoding:** the start snaps to the preceding keyframe and the end to a decode-safe frame boundary; no
  quality is lost and it is instant.
- **Animated WebP (post-v1):** made in the helper program, with a choice of size, frame rate and quality,
  and the resulting file size shown before it is written.
- **A single frame (post-v1)** as a screenshot, which then is a capture like any other.

The original recording stays in the library; an export is a new file.

## The library and files

### Where things are

```
%APPDATA%\mdcap\settings.txt    the toolkit's settings file layer
%LOCALAPPDATA%\mdcap\
  takeover-backup.txt          the journal of the two registry values of the Windows capture keys
  startup-journal.txt          the journal of the Run entry (both: "Settings that reach outside the library")
  library\
    journal.txt                one line per event (added, changed, starred, removed); replayed at start
    2026\12\04\
      140213-a41f\             one folder per capture
        meta.txt               time, kind, display, scale, region, source program and window title, HDR, SDR white level;
                               which picture was saved and why (tile counts, window classes, fallback reason);
                               `delivery=` and `hdr_original=`, written after they happened: how the capture
                               finally left (copied, saved, opened in the editor) and what became of the JPEG XR;
                               `selection_outline=`, the line of a freeform selection;
                               The selection's journal record is not written again for these
        original.png           the GDI copy at the key, every display (SDR); always kept
        exact.png              the rebuilt selection, when the GPU step gave one, or the live selection in live mode
                               (written and flushed before the clipboard); this is what was copied and saved
        original.jxr           beside them, when the selection holds values above SDR white: its HDR pixels, lossless
        pointer.png            the pointer's picture; its place is in meta.txt (`pointer=` its tip on the
                               desktop, `pointer_hotspot=` the tip in the picture)
        objects.initial        what the overlay drew, committed by the selection record's content digest
        objects.txt            the promoted editor revision; current only with the bytes the latest
                               `annotated` record names (objects.pending is the staging slot)
        thumb.png
      150955-07c2\
        meta.txt
        clip.mp4               a recording (clip.part.mp4 while it is being written)
        cuts.txt               the trim, as a list of kept ranges
        strip.png              frames for the timeline
    handoff\
      mdcap-<id>-<digest>.png  an outgoing file ("Copy as file", a drag), named for its own bytes;
                               swept by its own rule, never by capture retention
```

- **Text formats, written by hand**, so a record can be read and repaired with an editor.
- **The journal is the truth.** The folders can be rebuilt from it and it from them. A capture is
  "in the library" when its line is in the journal and its original is on disk; both are written
  and flushed before the clipboard is touched, and before the GPU step starts. The order: the
  fast (uncompressed) `original.png` and the journal line, about 110 ms after the key; then the
  GPU step; then the confirmed selection, any exact SDR image and its initial objects; then
  the clipboard and folder copy and the HDR original when available; last,
  after the capture is finished, the compressed `original.png`, which replaces the fast one only
  when its pixels are verified equal.
- **Limits:** age (default Never) and total size (default No limit), whichever is reached first;
  cleaned oldest first, when the tool is idle, **and only after the user has turned cleanup on**.
  The limits alone decide nothing: a file that holds them and no `library_cleanup` record is
  "not decided", and nothing is deleted, for low disk space either. Starred captures are never cleaned. The shorter
  one-day lifetime applies only to a screenshot the user cancelled themselves (Esc, right click,
  the close button, Alt+F4): the overlay's pick carries where the cancel came from, and only a
  user's own cancel writes `cancel=user` into the final `used` record and `meta.txt`. An overlay
  or input channel that was lost, a crash and a recovery write no such line and the capture
  lives as long as any other. The limits and "clean now" are in Settings, with the library's
  present size. While cleanup is off or not decided the page shows "Never" and "No limit",
  whatever limits the file still holds, and choosing a limit is what turns cleanup on. The choice
  is counted (`retention::preview`, which writes nothing) with "Counting" on its row, and asked
  about: the question names each limit, the count, and, whenever a size limit is set, that low
  disk space also deletes the oldest captures of a library under that limit. The count includes
  those and says how many they are. Only a yes writes the decision, together with exactly the
  limits the question named, so a limit that lay in the file, or lies there damaged, never comes
  along unseen. While cleanup is on, a limit that deletes more is asked about the same way; one
  that deletes less is saved at once, and "Never" with "No limit" turns cleanup off. A question
  still being counted is dropped when the page is closed or the settings change. When the file
  holds a decision to clean but its limits are missing or damaged, cleanup is paused, the page
  says why and offers "Turn off cleaning". "Clean now" works only while cleanup is on.
  The minimum age is a day; a settings file can raise it, and a smaller value there counts as a day.
- **Cleanup worker:** `mdcap-app clean [--library DIR] [--instance NAME]`, the only code that
  deletes captures the user did not ask to delete. However it is started, it acts only on
  `Cleanup::On`: a `library_cleanup=true` record in a settings file without doubts that also
  states the limits. Anything else ends the role with "deleted nothing" and the reason. Without
  `--instance` the decision is the user's own, and a library that has its own
  `settings\settings.txt` (a named run's) is refused, because that decision is not about it. It asks
  again before each deletion, so turning cleanup off or changing a limit stops a pass that is
  running. Its one rule: **when anything is uncertain, the pass deletes
  nothing more and says why.** A pass keeps no state from an earlier pass (no checkpoint, no
  cache); it reads the whole journal and lists the whole library each time, and a library that
  cannot be read within the pass's budget (60 s, at background priority) is not cleaned.
  - *The whole pass is refused* when: a journal line is damaged, the header is missing or not
    this version's, a record is of an unknown kind, an id is created twice, or the journal is
    not one plain single-name file; the pending deletion intent cannot be read; any directory
    under the library cannot be listed completely or is a link (it could hide a second folder
    of a capture); the settings file gives any warning, holds an unknown or repeated name, or
    is not this version's (a misspelt limit would otherwise become its default); or the clock is not trusted. A refusal applies to age, size and
    low-disk deletions and to finishing a pending deletion alike.
  - *The clock* is trusted only while the wall clock agrees (within five minutes, plus a ten
    thousandth of the time passed) with a baseline in the library's `retention-clock` plus
    the system's elapsed time, and that baseline has held for ten minutes within one run of
    the system. The first pass, a restart and a stepped clock each record a new baseline and
    wait. These are expected states ("waiting"), not failures, and the role exits with
    success. How long the computer was off does not matter by itself; a step of more than
    thirty days only lengthens the hold to an hour, so that the system's time
    synchronisation can correct a wrong clock first. Refused as wrong, without replacing
    the baseline so that repeating the pass cannot ratify it: a clock behind the last
    trusted time, and a clock behind the newest capture. The way out is
    `mdcap-app clean --confirm-clock`, which records a fresh baseline in place of any stored
    one (also an unreadable one); nothing is trusted at once, the ten minutes still apply,
    and captures dated after the confirmed time are each kept until their own time has
    passed. It writes only into a library (a directory whose `journal.txt` is one plain file
    with this version's header; anything else is refused with nothing written), and it
    clears only a clock stop from the status: a pass that stopped for another reason keeps
    its status and its reason. Not detectable from one computer: a clock that is wrong forwards and stays so
    for the whole hold, which reads exactly like a computer that was switched off.
  - *Protected:* the five newest captures, starred captures, captures younger than the minimum
    age, unfinished recordings, recordings that still owe their export, and every capture
    something in `tmp` is named for (being written, recording, recovery offer, export,
    discard). A screenshot whose `objects.pending` exists (a committed revision awaiting
    promotion, or an edit that never committed and exists only there), whose
    `objects.initial` awaits its selection record, or which has an unresolved annotation
    journal record is also protected, and the report names the file. Recovery promotes a
    committed revision at the next start or open, after which the capture is an ordinary
    one again. An edit that never committed, and overlay objects whose selection record
    never came, hold their capture for good: nothing expires them, because cleanup never
    deletes a file it cannot prove mdcap wrote and such a file may be the only copy of a
    drawing. The status lists each such capture instead (see below). The editor's
    foreground presence keeps cleanup paused for its lifetime.
  - *Ownership:* a folder is deleted only when it is the single directory in the whole library
    named for the capture's id, at `YYYY\MM\DD\HHMMSS-<id>`; its `meta.txt` states the same
    id, kind and time as the journal's checksummed `created` record and the same rectangle (for
    a screenshot the `region=` committed in that record, so a capture from before that field
    is never cleaned automatically); and every entry in it is a plain single-name file with
    exactly a name mdcap's writers use for that kind. Those names are one list,
    `mdcap_library::owned` (`SCREENSHOT`, `RECORDING`), which the writers take their file
    names from and the cleaner and the discard take their allowlist from. **A new per-capture
    file is added by adding its constant to that list**; a test writes a capture through
    every writer and has cleanup delete it, so a writer with a name of its own fails there
    and not in a user's library. A name is not enough for an annotation file (the annotation
    store's own list, not `owned`): each must hold exactly the bytes a committed record of the
    capture names, by the same rule the reader uses (see [Annotating](#annotating)), so
    cleanup never deletes a file the reader would call foreign. Otherwise the capture is kept
    and named in the report with the file, and the pass goes on with the others. Outgoing
    files are not in capture folders at all: `handoff\` belongs to its own sweeper.
  - *Not managed:* a capture whose folder fails the ownership check will never be cleaned,
    so its bytes are not part of the size the limit applies to; the pass reports "not
    managed by cleanup: N captures, X GB". Folders still on disk that are named for a capture
    the journal says is deleted are counted and reported, and never touched.
  - *Size* is the allocated bytes of each distinct file identity, of the captures cleanup
    manages or protects. The age rule deletes every managed capture over its own age. The
    size rule deletes the oldest managed captures in order and stops at the first older
    capture that had to be kept for a cause, at planning or at the moment of its deletion:
    it never deletes a capture newer than one it could not. *Low disk* (below the recorder's
    start guard, 1.5 GiB) follows the same order, only when a size limit is set and only
    when deleting everything reachable would lift the volume over the guard (otherwise it
    deletes nothing and says so); it asks for the free space again before each deletion.
  - Every candidate is read again from disk and verified immediately before its deletion; a
    pass deletes at most 64 captures.
- **A deletion and its crash recovery:** (1) the worker opens the folder and every member,
  denying writers, and compares each with what it just read (file identity, size, creation,
  last-write and change time); whatever does not fit keeps the capture with nothing written.
  (2) It writes `retention-intent` with those values and flushes it. (3) It appends the
  journal's `deleted` record under the shared journal lock, only if the journal is still
  exactly the file that was verified, and flushes it: the commit. (4) It unlinks through the
  handles of step 1, held all along, and flushes the parent. (5) It removes the intent.
  Without a crash nothing is refused after the commit except a new file created in the folder
  meanwhile. Killed between 2 and 3, the next pass drops the intent (nothing was unlinked).
  Killed after 3, the next pass opens and compares again, tolerating members already gone,
  and finishes. If the folder has changed by then (a new, replaced or rewritten member, a
  replaced directory) the deletion is **given up**: the intent is dropped, the remaining
  files are left as they are, the pass goes on, and the folder is from then on one of the
  reported "folders of deleted captures still on disk". The journal's `deleted` record
  stands: a journal never brings a deleted id back, the record was true of the folder that
  was verified, and part of that folder may already be gone. Dropping the intent is one
  unlink, so a kill before it repeats the comparison and a kill after it changes nothing. A
  member that only cannot be opened now stays pending and is tried again. The state files
  are published by renaming a fresh temporary file over a name that is absent or a plain
  single-name file.
- **Cleanup status for the interface:** every pass that has something to say writes the
  sealed `retention-status` in the library: when it ran, how it ended (`ok`, `deferred`,
  `waiting`, `stopped`), the reason, the counts (deleted, kept, not managed with bytes,
  left-over folders, still over the limit, low disk), whether a stop is the clock's
  (`clock`), then the captures an annotation file holds (`held=` with their count, and one
  `held_capture=<id> <file> interrupted drawing save` line each, for the first thousand). A
  pass that made way for foreground work found nothing out, so it leaves what the last pass
  found; it only counts itself in that status (`deferred`, with the time of the first in
  `deferred_since`), so that cleanup which always has to hold off does not read "ok". The
  next pass that runs starts the count again. This is the status's third version; the first
  (0.2.0) and the second (0.3.0 and 0.4.0, with the held captures) are still read.
  `mdcap_library::retention::read_status(root)` reads it without a lock. **In Settings ▸
  Library:** the three limits, the library's size with the not-managed and left-over counts
  beside it, the held captures listed as "Held: interrupted drawing save" with the file
  name, the status in one line ("Cleanup paused: <reason>" for `stopped`; `waiting` as plain
  information; the count of passes that made way), and "Clean now". The main window shows
  "Cleanup paused: <reason>" in an info bar. When the stop is the clock's, the
  page offers "The clock is right", a dialog that shows the current date and time and on
  yes calls `retention::confirm_clock`. Nothing in a library has to be deleted by hand.
  "Clean now" starts `mdcap-app clean` for this library; because the cleaner makes way for
  every foreground role and the main window is one, the window withdraws its own
  announcement for that pass (`presence::withdraw_process`), and a capture or a recording in
  progress still holds the cleaner back.
- **Foreground work never waits for cleanup.** No role takes a lock, a lease or a file
  operation on the cleaner's behalf. Every role but the cleaner creates one named event
  (`mdcap_library::presence`) and holds it until its process ends; a standby screenshot child
  creates it when its capture line arrives. The cleaner asks whether the event exists before
  every operation and ends the pass when it does. It opens what it shares with other roles
  (the library's directories, the journal) with full sharing and reads other captures by
  attributes only; it holds the shared journal lock, taken with a try-lock, for one unflushed
  append, and leaves background priority for exactly that time so that a starved cleaner can
  never be what a writer waits on; it reads the settings without the settings lock. The
  event's name is in the `Global\` namespace and scoped by the settings directory, so a
  role in another session of the same user is seen too; a role that cannot create it says
  so on standard error and uses a second name the cleaner also asks for. Exports are independent of
  retention.

### The folder copy

Each finished screenshot is also written flat (annotations and redactions burned in) to
`Pictures\Screenshots`, each finished recording to `Videos\Screen Recordings`, named by a template
(default `{yyyy}-{MM}-{dd} {HH}.{mm}.{ss} {program}`; fields for the window title, the size and a
counter). Deleting or moving these files does nothing to the library. The copy can be turned off,
or limited to captures that were explicitly saved.

An interrupted export can find a moved or deleted copy by file ID on its original NTFS or
ReFS volume. If the original volume is unavailable or the copy cannot be verified, the export
stays pending quietly. A per-recording **Copy to Videos again** editor action is a follow-up.
It will create a new export only when requested for that take.

**Where a copy goes is decided once, when the capture is taken,** from settings that leave no
doubt at that moment (next section). A screenshot is copied at once by the process that took
it. A recording carries the decision in its `meta.txt`: `folder-copy=off`, or
`folder-copy=copy`, the folder, the name template and the folder's identity (its volume's
serial number and its file id on that volume); the folder is created then, if it is not
there. Whatever publishes the copy later (completion, recovery after a crash, an export that
waited for the disk) goes by that record alone and never by the settings of the day, and
before it creates anything it checks that the folder is still the directory the record
identifies. The same path on another disk, or a folder deleted and made again, is not the
place the user chose: nothing is created there, the recording stays in the library and the
copy stays owed. A record without the identity (written by an earlier build) cannot be
verified and is treated as damaged: library only.

**A network folder is refused for recordings.** A share (`\\server\share`) or a mapped
drive cannot be trusted to answer the identity check the same way later, so a recording is
never given one: the decision is library only, the recording's notice says so, and Settings
refuses such a folder for recordings with the same words. A screenshot is copied at once by
the process that took it, with no later identity check, so its folder may be a share.

**A copy no retry will make waits for the user.** A recording whose copy is owed but has no
decision, whose decided folder no longer verifies, or whose record cannot be read is listed
in Settings › Library (and the main window says how many there are). A decided folder
that comes back as the same directory (a drive plugged in again) gets its copy from the
usual retry; otherwise nothing is copied until the user chooses there: **Copy now** decides the current recording folder at that
moment (its identity is taken then), **Choose folder…** decides a folder they pick. The old
folder is never created again. A marker left behind by a copy the journal already records is not a copy owed:
such a recording is not listed, and a press on a list read before the retry made the copy
says where it already is. A folder that is a link to a share counts as a share.

The editor's Export uses the recording folder only from settings that were read and leave no
doubt. While they are still being read, or are missing or damaged, it asks for a file name
and location and never falls back to a default folder.

### Settings that reach outside the library

Three settings let mdcap act outside its library: `folder_copy` (files in other folders),
`windows_key_takeover` (two registry values of the user's account) and `start_with_windows`
(the `Run` entry). A fourth, `library_cleanup`, stays inside the library but deletes from it for
good, and a fifth, `check_updates_at_start`, uses the network, so they are held to the same rule.
One rule governs them: **when anything is uncertain, keep the last good
values, do nothing outside the library, and change nothing in Windows.**

- **Only an explicit record decides.** For each of the five, the settings file either holds
  a valid record or the setting is *not decided*. A missing file, an omitted or misspelt
  name, a damaged or repeated value, a file without a readable version: none of them is a
  decision. The typed default of each is the value that does nothing (`off`, and
  `false` for the others), so code that forgets to ask still does nothing, and the code that acts asks
  `Loaded::folder_copy`, `takeover`, `start_with_windows`, `check_updates_at_start` and
  `cleanup`, which answer only from the record. Cleanup asks for more: each limit has to be stated too, and any doubt about the
  file suspends it, because a last good value is no reason to delete. A folder the file does not state is the system's default only while the file holds
  no unknown name (which might be the folder's, misspelt).
- **Not decided means hands off:** no folder copy, no registry write, no `Run` entry created
  or removed, and the Windows capture keys are not registered unless the takeover is already
  verified in the registry. Settings shows "Not decided yet" with the reason beside the
  control, and a "Keep off" button; either answer writes the record. Cleanup not decided looks as
  cleanup off does ("Never", "No limit"): nothing waits for an answer there.
- **Cleanup is never decided for the user.** Neither an upgrade nor a new installation writes
  `library_cleanup`: only the user's own yes in Settings does. Versions up to 0.5.0 do not know
  the name; going back to one of them leaves the record in the file as an unknown name, which
  they treat as a doubt about the folders the file does not state.
- **A new installation gets its other defaults as records, once.** The choices of a new
  installation (folder copy for every capture, the keys taken, a look for updates at the start,
  and start at sign-in as answered in the installer) are written into a new settings file by the installer's
  `--configure-startup` or by the resident's first start (which writes start at sign-in off:
  without the installer it is the portable build, which does not add itself to sign-in), and
  only when the profile shows no
  trace of earlier use: no settings file or key table, nothing in `%LOCALAPPDATA%\mdcap` but
  the installer's lock file, nothing in `%APPDATA%\mdcap`, no `Run` value named mdcap. An
  upgrade therefore decides nothing by itself: a user who declined the `Run` entry in the
  old installer keeps not having one until they turn it on.
- **A named run** (`--instance` with its library) keeps everything inside that library:
  its copies go to the library's `exports`, it changes nothing in Windows, and so it alone
  has defaults for a missing file. Its first write puts them in the file as records.
- **Reading never waits.** Writers replace the file whole under an interprocess lock, with a
  bounded wait for one another; readers take no lock. An edit from the Settings page is a
  draft against the reading it was made from: it is saved only if the file it was made
  against still exists and every field it changes still has that reading's value, so it
  never overwrites a change it has not seen and never starts a new file in place of one that
  disappeared. The page shows snapshots from one thread only, in the order they were read.
- **The registry values are journalled per value.** For each value the journal holds what
  was there before, what mdcap wrote, and how far the step got (`applying`, `applied`,
  `restoring`, `restored`); a change is journalled with the result it expects before it is
  made and marked after it is verified (`mdcap::owned`, which holds the whole table). A value
  that is neither what mdcap wrote nor the original was changed by the user or by Windows:
  that is a **conflict**. The automatic paths (the resident at start, a changed settings
  file) then write nothing for the whole set and report it; Settings shows it with two
  answers. An explicit command (the tray's items, `--takeover`, `--restore`, uninstalling,
  those two answers) is the decision: giving back restores the values that are still
  mdcap's and leaves a changed one as it is; taking again starts over from the value that
  is there now. No path overwrites a value that is neither what mdcap wrote nor the
  original. The first builds' backup file (the original values only, `SR` written over
  them) is read as a journal when the live registry confirms what was written; when it
  does not, that is a conflict like any other, and giving back still works.
- **The decision is saved before the registry changes.** An explicit command writes the
  setting first and the registry second, so a kill between the two is finished by the next
  start, never contradicted by it.
- **The `Run` entry** is written only where there is no value and removed only when it is
  this installation's command; another command under that name is never touched. An entry
  removed outside mdcap while the setting is on is a conflict, not something to put back.
- **The resident's message thread never waits** on a lock, the settings file or the registry
  journal. A worker thread follows the settings file into the registry with bounded waits,
  keeps a pass that could not finish and tries it again (pauses growing to half a minute),
  and reports what it verified; the tray's take and give-back commands go through it too.
  The Windows capture keys (`PrtSc`, `Win+Shift+S`, `Win+Shift+R`) are registered only while
  that report says the takeover is verified and the user has not decided against it; a
  restore in progress, a conflict, or a first report still outstanding means they are not.
- **What only the user can settle is said once.** A conflict, a damaged journal, an
  unfinished set, or a key still held after the user turned the takeover off raises one
  balloon when it appears (clicking it opens Settings) and keeps the tray's warning icon
  until it is settled. A pass that could not read the registry (busy, denied) says nothing:
  it is tried again and the keys stay as they were. A Windows call that has not returned
  after ten seconds is logged, the tray says a change waits for Windows, and the Settings
  page says Windows is not answering; the change is made once it does.
- **Accepted gaps.** The store's lock orders mdcap's own writers; a program outside mdcap
  that saves the settings file between mdcap's check and its replace (the replace itself)
  is overwritten, and the next reading shows the result. Windows has no compare-and-set for
  a registry value, so a value changed by someone else between the journal's check and
  mdcap's write is written over; the journal records what mdcap wrote, so giving back still
  restores the original. A folder copy checks the folder's identity and then creates the
  file by path, so a folder swapped in that moment would receive the copy. Each window is
  one system call long, and closing it needs handle-relative writes that the platform
  libraries do not offer here.

### Leaving the tool

| Way | What is produced |
|---|---|
| Copy | Pixels on the clipboard in the forms programs ask for: the registered `PNG` format (keeps transparency), `CF_DIBV5` and `CF_DIB`. The clipboard is opened with retries; if another program holds it for more than a second the notice names that program and offers to try again |
| Copy as file | The saved file as a file list (`CF_HDROP`): pastes into Explorer, mail and chats as an attachment |
| Copy path, copy Markdown link | Text: the path, or `![](path)` |
| Save, Save as | PNG; or JPEG, WebP, AVIF, JPEG XL with their options (quality, lossless) and the size the file will have |
| Drag out | A file drag from the overlay's grip, the command bar, the strip or the Library (several at once) into any program that takes files |

PNG and JPEG are written by mdcap itself (the toolkit already writes PNG; a JPEG encoder is a
bounded job). WebP, AVIF and JPEG XL are written by the helper program.

## Colour and HDR

The aim: **a saved SDR picture holds exactly the numbers the application drew**, and an HDR
picture can be had as well.

- **SDR display.** The desktop is 8 bits a channel in sRGB; it is copied bit for bit. Nothing is
  converted. The PNG says sRGB. The GPU step sees that the display is SDR before it creates a
  device, and the GDI copy is the picture.
- **HDR display.** The compositor's desktop is linear floating point (scRGB), where SDR content
  sits at the "SDR content brightness" the user set and HDR content goes above it. The GPU frame
  is taken in that format. Where the selection holds values above SDR white, its float pixels are
  kept as `original.jxr` beside `original.png` (lossless JPEG XR, written by Windows' own imaging
  component, so it costs no dependency). Measured in S2: a full desktop capture round-tripped
  through JPEG XR with 0 values changed; only negative zero comes back as positive zero.
  The SDR picture is made from it by: dividing by the display's SDR white level, so SDR content
  comes back to the range 0 to 1; applying the same sRGB curve Windows used to lift it, inverted;
  and rounding to 8 bits. For every pixel that was SDR content this returns the exact value the
  application drew. This is what Snipping Tool gets wrong. Measured in S2 on the owner's display
  (SDR white 240 nits): a 32,768-pixel SDR test card came back byte for byte (98,304 of 98,304
  channels). The SDR white level is read again at every capture, since the owner can move the
  slider.
- **Pixels above SDR white** (true HDR highlights; values up to one half-float step above white
  still count as white): the pixel's three channels are divided by its brightest one, so that
  one becomes 255 and the hue is kept, and the sRGB curve is applied. This replaces the smooth
  roll-off draft 3 planned: an 8-bit SDR value cannot be brighter than white and keep white at
  255. How real highlights look this way has not been judged by eye.
- The SDR raster visible when annotation starts stays fixed even if a key-time HDR frame arrives
  later. A verified HDR frame may still supply the separate `original.jxr`. If the frame or its
  coverage cannot be verified, the capture keeps its frozen SDR raster and records the HDR fallback.
- **HDR original.** `original.jxr` covers the selection and is written only when tiles taken from
  the float frame (below) hold values above SDR white. All displays in it are put at one
  reference white: the SDR white of the first HDR display the selection touches, in Windows'
  order of displays. Float pixels from that display are kept as they are, those of other HDR
  displays are scaled to it in linear light, and SDR displays and rebuilt tiles are written from
  their 8-bit values at that white (so rebuilt tiles cannot hold highlights that GDI clipped). Not
  tested on more than one display.
- **Two pictures on an HDR display, taken at different moments.** The frozen picture is the GDI
  copy taken on the key (see [Capture](#capture)), kept as `original.png` whatever happens later.
  GDI's copy of SDR content on this HDR display was measured exact (98,304 of 98,304 channels,
  S1). The float frame comes later, from the GPU step behind the overlay (345 ms median after the
  key, measured in M1). Measured in S2 part two, with the display on and the screen still:
  - **Getting the frame works.** The first acquire after opening duplication returns only the
    pointer (60 of 60); releasing it and acquiring again returns the picture 1 to 21 ms later (60
    of 60). The overlay, being left out of captures, never appears in it. The whole check costs
    130 to 160 ms, nearly all of it creating the device. With the display asleep duplication
    returns nothing at all; the GDI copy is then the only picture.
  - **The GDI copy is not exact everywhere.** Two GDI copies of a still screen match each other,
    and so do two float frames, but GDI and the converted float frame differ on about 10 % of
    this desktop: wallpaper, taskbar acrylic, Explorer's Mica, terminal acrylic and window
    shadows. A third capture, by Windows.Graphics.Capture, agrees with duplication on 99.6 % of
    pixels and with GDI on 90.1 %, so GDI is the one that is off. Most differences are one level
    in 255; up to 13 on Mica and 142 on a few taskbar pixels. Opaque application content of
    ordinary windows is exact.
  - **The GDI copy is badly wrong on windows that present in HDR** (found in M1). On an HDR
    display GDI returns the pixels of a window that presents through an HDR swap chain (Edge and
    other Chromium programs, video, games) multiplied in linear light by SDR white / 80 nits, and
    clipped at 255. The owner met it in an Edge capture. Measured in M1 on an FP16 test window at
    240 nits (a factor of 3): 51,51,51 came back as 89,89,89, 65,81,99 as 111,136,165, and
    235,235,235 as 255,255,255; an ordinary SDR window beside it changed by 0 levels. So the
    earlier rule ("if the two GDI copies match use the GPU frame, else the GDI copy from the
    key") gave badly wrong colours exactly where pages and video are, whenever anything moved.
  - **The rule now, which the owner can overturn:** the saved and copied picture is the screen as
    it was at the key, in faithful colours, rebuilt from three pictures of each display: the GDI
    copy at the key (A), a second GDI copy taken with the float frame (B; the overlay is left out
    of it), and the float frame converted as above. Pixels where A and B are equal are
    *unchanged*.
    1. **A table per window.** For each top-level window, and for the desktop behind them, the
       unchanged pixels give, channel by channel, which converted GPU value each GDI value stands
       for. GDI values of 255 are left out, as they may be clipped. A table whose samples
       disagree, or go down, by more than two levels is rejected. From its shape the window is
       classed as unchanged by GDI, HDR-presenting, other or unknown. A table is used only for an
       HDR-presenting window, or for an "other" window that meets two tests: it has at least six
       informative levels (a level counted in one channel, from 8 up, where the HDR curve and
       "no change" differ by 8 or more), and on its unchanged pixels it differs from "no change"
       by more than 2 levels per informative level on average. A near-identity or sparse table
       is not used. Between the values seen
       the table is interpolated, never going down; above the highest value seen, an
       HDR-presenting table runs on to the value GDI's 255 stands for (white divided by the
       multiplier).
    2. **Tiles of 64 by 64 pixels,** aligned to the display. A tile whose pixels are all unchanged
       takes the float frame. In an HDR-presenting window a GDI channel at 255 in such a tile is
       trusted only when the float frame there is at least that clipping point; otherwise the
       tile counts as changed. A changed tile keeps A, passed through its window's table where
       there is one, with channels at 255 kept at 255 ("clipped kept"); where there is no table
       and the window was classed unchanged by GDI or unknown, A as it is; where there is no
       table because the window's table was rejected or not used, the float frame (later, but in
       the right colours). Before 0.5.0 that last case kept A too, and an animation on an HDR
       display came out as a pale block of tiles among the rebuilt ones (owner's report,
       2026-12-15: Edge, every table rejected, GDI 40 to 55 levels too bright).
    3. **Limits.** The rebuild has 150 ms; when the time runs out, or it fails, the picture is A.
       So it is when no frame came by the deadline. Which picture was used, and why, is recorded
       with the capture (`meta.txt` and the journal): the number of tiles taken from the GPU
       frame, corrected and not corrected, changed but taken from the GPU frame (`late_tiles`),
       the clipped channels kept, and each window's class.
    `original.png` (the GDI copy at the key) is always kept; the rebuilt selection is `exact.png`
    and is what goes to the clipboard and the folder.
  - **What this cannot do:** colours GDI clipped cannot be recovered in changed tiles and stay at
    255; a colour seen nowhere unchanged is interpolated; equal clipped values in A and B can hide
    a change. Measured in M1 on the FP16 test window: all unclipped pixels exact; the 5,888 of
    24,576 pixels that differed were all clipped channels kept from A; the ordinary SDR window
    changed by 0 levels.
  - **What this costs:** a capture finished before the frame arrives waits for it until 300 ms
    after the confirm (after the original is durable, for a quiet key), then uses A. Measured in
    M1 with confirms 150 and 300 ms after the overlay showed: the rebuilt picture 3 times of 3;
    at 450 ms, once of 3 (the two misses had slow disk writes). Holding a GPU device ready in pursuit of the GPU frame at the key was chosen by the owner on 2026-12-05 and is
    in progress ([open question 23](#open-questions)); this rebuild stays as the fallback when
    no held frame is available.
  - **Display asleep.** Duplication gives no frames while the display sleeps, so the GPU step is
    not started when the time since the last input has passed the power plan's display-off time;
    the picture is then the GDI copy and the record says so. This is an estimate of the display's
    state, so it also skips a display another program keeps awake (in one M1 run all twenty
    shots used the GDI copy this way).
- **Wide gamut and "auto colour management"** displays: the same rule, with the display's colour
  space taken from the system. Auto colour management was off on the owner's display, so S2 did
  not measure this; nor Night light, nor other SDR white levels.
- **HDR export.** From an HDR original: JPEG XR (Windows' own HDR picture format), AVIF or
  JPEG XL in HDR. Annotations are drawn at SDR white.
- **The frozen overlay must look identical to the live screen**, or freezing would show as a jump
  in brightness. Draft 2 planned a floating-point swap chain for this. S1 measured that the 8-bit
  GDI copy, shown back in a window, is mapped by the compositor to exactly what the live screen
  showed: bit-equal in a float capture of a 256 x 144 SDR card on the HDR display. HDR content
  on screen (above SDR white) cannot be held by an 8-bit copy, so the frozen picture is expected
  to show it at SDR white (not tested); and windows that present in HDR are wrong in the GDI
  copy (above), so they are expected to look too bright on the frozen picture until the rebuild
  repaints it. No human has yet compared the two by eye, nor judged whether the repaint can be
  seen. See [The overlay](#the-overlay).

## Windows of the application

| Window | What it is | Drawn by |
|---|---|---|
| Tray icon and menu | Always there. Menu: capture region, window, screen, with delay; record; open mdcap; recent captures (five); pins; settings; pause hotkeys; quit. Red with the time while recording; a warning mark when something needs attention | The resident: raw Win32 icon and a native Windows popup menu (open question 21) |
| Overlay (one per display) | The frozen picture, selection, mode bar, dock, loupe | GDI for the picture and the dimming; the toolkit's painter for every control |
| Recording frame and bar | Round the recorded region | toolkit painter |
| Pins | Floating captures | toolkit painter |
| Notice pill | "Copied 812 x 460", "Saved", "Clipboard busy" | toolkit painter |
| Main window | Library, editor, recording view and settings, with a strip of captures | toolkit `host` (one window) |

### Main window

The window's look, measures and words are [docs/ui-design.md](docs/ui-design.md)'s (approved and
built 2026-12-23); `crates/mdcap-app/NOTES.md` maps its modules. This section says what it does.

It has four views: **Library**, **Editor** (a screenshot), **Recording** and **Settings**. It
starts on the newest capture, or in an empty Library. Open preserves the active selection in a running
window. Explicit capture IDs select their row after a pending trim save succeeds. The screenshot
viewer reads the committed SDR image or crops the durable original using the saved selection.
Copy and Save As require a confirmed selection with current journal and geometry records.
A capture's `created` record carries the original's whole rectangle (`region=x,y,w,h`, origin
included) under the journal checksum. The viewer crops by that rectangle, refuses a `meta.txt`
that disagrees with it, and checks it again immediately before each output. Whether a picture
may be output is a state the viewer shows: a view-only picture has Copy and Save As disabled
and the reason in an info bar. View-only are an unused original (the whole desktop of a
capture that was never confirmed, including a crash-recovered one), a crop taken by an earlier
mdcap version whose desktop origin or corner geometry is not in the journal (decision of
2026-12-11: these stay view-only; the info bar says so and, when the journal's flat copy
still exists, that the copy in its folder is unaffected), and a capture whose own `used`,
`deleted` or `annotated` record is damaged. A damaged annotation record stays unsettled
independently of the selection even after Repair library. A later intact object revision settles
it. A capture with an annotation file that no intact record explains is view-only too, damage
or not (see [Annotating](#annotating)). Damaged star, export, or recording-completion records
leave the screenshot pixels unchanged, and a line without a readable id locks no capture
whose files its intact records explain completely. A selection record lost without a trace is caught because the
capture's `meta.txt` must agree with the journal's selection. The partial-history warning stays
for the whole library, as an info bar with **Repair library**. Repair is an explicit action,
not a background compaction: it rewrites the user's journal, so it runs only when asked. Under
the journal lock it removes unreadable lines, writes markers for unresolved annotation
revisions (also for each capture whose staged annotation file only the dropped lines kept
in doubt), and keeps readable lines byte for byte. It checks that the result replays to the same captures, writes and
verifies `journal-damaged-<time>.txt` as a copy of the journal as it was, and only then replaces
`journal.txt` by an atomic rename.
Save As asks before replacing a file, keeps the chosen name (a name that does not end in `.png`
is refused), and stages its temporary file inside the library when the destination is on the
same volume; a killed save on another volume is cleaned up at the next window start by the
temporary file's recorded identity. Coming to the front re-reads the library only when the
journal's length, time or file identity changed.
At most two screenshot decodes run at once, counting thumbnails; an abandoned load stops
between rows, and a load whose history entry was superseded is repeated from the current entry
instead of being shown.
One window serves a library and instance, found by the library directory's identity (its
case-preserving canonical path on a volume without file ids). Launches and the window, and the
window and the resident, must be the same build: a mismatch shows "mdcap was updated; restart
it" instead of waiting. The window waits while the resident reports a capture (asking eight
times a second for the first two seconds, then once a second), and at most five seconds for a
resident that does not answer. The endpoint name is a fixed FNV-1a hash, the same in every
build. A killed window's `main-window-<pid>.txt` is removed by the next window that starts.
Its image-space transform is shared by the raster, annotation objects and crop controls.
A repair stages its
temporary files in the library's `tmp` directory (dead ones there are removed by file identity
once a minute old), reuses the backup of an earlier failed attempt on the same journal, and
never brings a capture back: a damaged deletion record is written again and the info bar says
the capture stays deleted. Nor does it ever decide that a capture is not starred: a damaged
`starred` record is read as a star (a star is what protects a capture from cleaning), the repair
writes that star out, and the info bar says which captures are kept starred. Such a capture is still listed until then, so the repair first asks,
naming the captures, and writes nothing without a yes; until the user agrees their files stay,
because the library's cleaning removes only what the journal says is gone. The recorder's identity
block is readable by the same user only and writable by nobody else.

```
+-----------------------------------------------------------------------+
| [m] mdcap          [ Search captures        Ctrl+F ]   Capture v  (*) _ o x |
+-----------+-----------------------------------------------------------+
| Library 16| title                            star | [drag] Save as [Copy] ... |
| Today     | program · day time · size · Saved                          |
| [thumb]*  +-----------------------------------------------------------+
| [thumb]   |                                                           |
| [thumb]   |                    the chosen capture                     |
| Yesterday |             (zoom, pan, annotate, crop)                   |
| [thumb]   |        +---------------------------------+                |
| [thumb]   |        | the chosen tool's options       |                |
|           |        | tools                     undo  |      - 56 % +  |
+-----------+-----------------------------------------------------------+
```

- **Title row.** Search from any view, the Capture menu (region, screen, last region, record),
  the gear. The window minimizes for a capture asked for here and comes back when the resident
  says that none is in the way, nor one that counts down (it asks like a window that waits to
  open, which may open during a countdown). It leaves the keyboard with the program in front. It never carries status: what went well is a toast, what went wrong or needs a
  decision is an info bar over the content.
- **Strip.** Every capture, newest first, screenshots and recordings together, by day; a
  recording shows its length, a starred one its star. Its first row opens the Library.
- **Editor.** The command bar says what the capture is and whether it is saved, and ends in
  what is done with it. The tools are a dock under the picture (`mdcap_draw::dock`), the chosen
  tool's or the selected object's options over them. Line, Measure and Colour picker are behind
  More tools; in a narrow window the marking and then the drawing tools join them, and options
  without room are behind "…", so nothing is out of reach. After a failed save an info bar offers
  Try again and Discard changes (`Ctrl+R`); a view-only capture has no dock.
- **Recording.** The picture over a timeline: the frames, the sound, the ends, marked and cut
  pieces, and what the file will hold. Export is the primary button and Cancel while it runs.
- **Library.** Every capture as a tile of its own shape, by day; at the left the kinds
  (screenshots, recordings, starred, annotated), the programs and the library's size. Search
  reads window titles, program names and dates, as they are typed. Several captures can be
  selected and then copied, saved, starred, deleted or dragged out together. `Enter` or a double
  click opens one.
- **Deleting** asks nothing and can be undone. The captures leave every list at once and a toast
  offers Undo for seven seconds; until then nothing is written. Then they are deleted for good
  (`retention::delete_all`): the journal brings none back, and copies in the user's own folder
  are never touched. Closing the window during that time deletes at once: the window hides and
  its process ends when the deletion has. A process that is killed has deleted nothing. A
  recording that is being exported, and a screenshot whose edits another window's revision
  blocks, are not deleted before that is settled.
- **Settings.** Pages in the left list: Keys, Screenshots, Recording, Library, Appearance,
  Updates, About; Text recognition comes with its settings. Changes apply at once.
- **Keys.** `Ctrl+F` search, `Ctrl+L` the Library and back, `Ctrl+,` Settings, `Esc` one step
  back, `F6` from region to region and `Tab` inside one, `Alt+Up` and `Alt+Down` the next
  capture, `S` star, `Del` delete, `Alt+Enter` details, `Ctrl+C`, `Ctrl+Shift+C` and `Ctrl+S`
  copy, copy as a file and save, `Ctrl+0` and `Ctrl+1` fit and actual size, the menu key or
  `Shift+F10` the menu of what the keyboard is on. `Ctrl+Z` takes back a deletion while
  Undo is offered for it, and over an open capture an edit; what was done last goes first.
- The window follows the toolkit's look: its own title row, acrylic behind the chrome (flat colours when unfocused, under high contrast or with transparency off), light, dark
  or the system's.

**Status of the grid and its search (2026-12-23): built.** `mdcap_model::search` lists and
searches the captures, `mdcap_library` feeds it (`search_items`, `on_disk`), and the page is
`ui/grid.rs` in `mdcap-app`. The rules:

- **The list.** Kinds (all, screenshots, recordings, starred, annotated) and programs with their
  counts, programs with the most captures first. Two spellings of a program that differ only in
  case or accents are one program. Captures are grouped by local day: today, yesterday, a
  weekday of this week, last week, then a month at a time. Weeks start on Monday. A capture dated
  after today is under today. Sorted newest, oldest or largest first; by size there are no days,
  and captures not measured yet come last.
- **The search** runs on every keystroke. Every word must be in the program's name or the window's
  title, anywhere in it. Case and accents do not matter, and `I`, `ı`, `İ` and `i` are one letter,
  so "istanbul", "İstanbul" and "ISTANBUL" find each other. Dashes and quotes match the ones on
  the keyboard. The marks are ranges of the original text.
- **Dates** in a search: `today`, `yesterday`, an English month written out, a year, `2026-12`,
  `2026-12-23`, `23.12.2026`, `23/12`, `12/2026` (`-`, `.` and `/` alike; the day comes before the
  month unless the year is first), and a month beside a number (`16 dec`, `december 2026`,
  `2026 dec`), where three letters are enough. Three letters alone are only text, because "mar" is
  more often the start of "market". A date is searched as text too: `3.11` finds "Python 3.11" and
  3 November.
- **A refresh** keeps the selection, the cursor and the scroll position by capture id. Where a
  capture has gone, the next one still listed takes its place, or else the one before it. A measured
  size is kept until the capture is finished, annotated or gone.
- **Speed.** A keystroke over 10,000 captures takes about 1 ms at most in a release build on the Linux
  build machine (a budget of 5 ms). It has not been measured on Windows.
- **A delete that can still be undone** is a hidden capture: it is in no list and no count, and
  nothing is written. The window hides it in its own snapshot (`History::hide`), so the strip and
  the open view leave it out too; `Index::hide`, `Index::unhide` and `Index::set_starred` do the
  same for a caller that has only the index.

## Architecture

### Programs

Two executables. Decision of 2026-12-04, from S1, which the owner can overturn; it replaces
draft 2's "one executable in three roles". The cost: two files to ship, always replaced together,
which is why an update runs Setup instead of swapping files (see [Updating](#updating)).

**The resident, `mdcap.exe`,** is small on purpose: raw Win32 only, with no DXGI or Direct3D
imports, no toolkit, no fonts and no painter. The reason is measured, not taste: in S1 round
three, the first window created in a process that has `dxgi.dll` loaded committed a 51 MiB
private region on this PC, whatever the window's style, and it stayed. The cause was not
identified (RivaTuner's `RTSSHooks64.dll` is present in those processes). A process that never
loads DXGI did not get it. The resident owns the tray icon and its menu, the hotkeys, the session,
power and `TaskbarCreated` notifications (on a hidden top-level window, because a message-only
window misses broadcasts), and starts the other programs. Measured in the spike's lean resident:
about 2.5 MiB private with the icon registered, and 0 ms of processor time over 60 idle seconds.

**Everything else is `mdcap-app.exe`,** in roles:

| Role | Lives | Does |
|---|---|---|
| `mdcap.exe` (resident) | From sign-in to quit | Tray icon and native menu, hotkeys, notifications, starting the roles below; the standby child |
| `mdcap-app shot` | For one capture, then exits | The screen copy, the overlay, annotating in place, copy and save, the GPU step and the rebuild |
| `mdcap-app ui` | Only while the main window is open | The main window: library, editor, trim, settings |
| `mdcap-app record` | For one recording | Capture session, encoder, sound, muxer. Separate so that the interface dying cannot end a recording, and a driver fault in the encoder cannot take the resident program with it |
| `mdcap-app codec` | On demand, exits after each job | WebP, lossy AVIF and JPEG XL encoders, animated WebP (`--worker`); text, codes and sensitive text of one picture (`--recognise`), later a recognition model |
| `mdcap-app update` | `--check`: some seconds, once after the resident's start. `--setup`: while Setup runs, as a copy named `mdcap-update.exe` | Asks GitHub for the newest release; runs the downloaded Setup once the window has closed |

Codec jobs process the user's captures. The helper boundary provides crash and resource isolation.
The helper runs with the calling user's access to files, environment and network. PNG and JPEG
encode in the calling process.

**The standby child.** Decision of 2026-12-04, from S1. The resident keeps one `mdcap-app shot`
started and asleep on an event, with no window, device or bitmap yet; measured at about 1.5 MiB
private and 0 ms of processor time over 60 seconds. The hotkey wakes it. When it exits, the
resident starts the next one (from exit to ready: 20.75 ms median, measured). A hotkey in that
gap falls back to a plain start of a new child (66 ms median to visible, measured, against 54 ms
from a ready child). The memory a capture used is returned by the child exiting; S1 showed that
this is the only way it comes back: in one process, 56 to 67 MiB stayed committed after any
capture, by GDI or by the GPU, and trimming the working set did not lower it. The cost: a second
process alive all day, and a capture that cannot share memory with the next one.

**After the capture.** No notice or card keeps a key from working. A child that has said `done` or
`failed` has ten seconds to end. While the card is used (the pointer on it, a drag, the undo time
of a deletion) it says `staying in-use` every 20 seconds, and is ended 60 seconds after the last
one, so one that hangs still goes. A problem's notice stays until it is read: the child finishes
the capture's maintenance first and then says `staying notice`. From then on nothing is lost with
it: the next capture and a quit take the notice away, and the library's cleanup does not wait for
it. A capture deleted from its card is deleted by that child when the undo time is over; if it
cannot be, a notice says "Not deleted" and why. Only if the child is killed from outside or the
computer goes down in those five seconds does the capture stay in the library after all.

Pins outlive the capture that made them, so they are held by one more role, `mdcap-app pin`: a
single process for all pins, started with the first pin and gone with the last (decision of
2026-12-04; its memory at rest is not measured yet). With no pin on screen it does not exist. A
later `pin --add` finds the running one by its mutex and hidden window, hands its request over as
one bounded, versioned `WM_COPYDATA` message with a five-second limit, and exits. The request is
refused once its sender has given up, so a failure that was reported is not followed by a late pin.

They talk over named pipes with a small framed protocol and shared memory for pixels, as the
toolkit's `mdshared-md-engine` and its proto crate do. Every request has a time limit; a helper
that does not answer is ended and started again.

**One build, one protocol.** Decision of 2026-12-11: mixed versions are not supported. The two
executables are installed and updated together (the installer holds a lock), so no role carries
code for an older or newer peer. Every line between the resident, the capture helper and the
recorder starts with one version token (`mdcap_proto::VERSION`: the wire revision, the package
version and, in a release build, the commit the release script passes as `MDCAP_BUILD_ID`), and
the window requests the app executable sends the resident end with it. A role that meets another
build refuses the line and the user is told "mdcap was updated; restart it": by a tray notice
from the resident (once per run), as the picker's failure, or in the main window's info bar.
Nothing waits on a peer of another build: Record stays available (the capture helper is retried
on the next key), a main window that cannot ask the resident is shown anyway, and a recorder of
another build is left alone until it exits. The requests a second `mdcap.exe` sends (`--quit`,
`--capture`, the menu) are not versioned, so a new copy can still ask an old resident to quit.

**The outstanding take.** The resident keeps one value, `mdcap::take::Take`, for whatever recording
may be alive, and every decision about the Record key, the tray's Record or Stop item and an
editor that wants to open is made from it:

| State | Meaning | Left by |
|---|---|---|
| `Idle` | Nothing is outstanding | A press that may start; a snapshot showing a take |
| `Probing` | A press found a recorder process the resident has no snapshot of | The recorder's answer (the press becomes Stop or Start), or six seconds (a notice) |
| `Picking` | The resident's picker is open; the recorder holds nothing durable for it | The picker's "accepting" line or a snapshot of its take; the picker ending |
| `Live` | A take is, or may be, alive in a known recorder process | The take's terminal snapshot, a newer snapshot without it, or the recorder process ending |

Record starts only from `Idle`, with no capture pending, and with either a current snapshot that
shows the recorder at rest or no recorder process. Losing contact with the recorder does not leave
`Live`: the tray stays red with "recording status unknown", the key and the menu still offer Stop
for that take, and the resident asks the watcher to find the recorder again every five seconds and
probes the recorder process every second. A Stop is addressed to its take (the key to the
attempt, the menu to the exact selection it displayed) and handed to the watcher, which delivers
it, proves it obsolete from a snapshot, or reports failure; a Stop pressed before the take can be
named waits inside `Picking` or `Live`, cannot outlive that state, and becomes a notice after
twelve seconds. A second press while the picker is open and has not armed also tells the picker to
cancel, as Escape would (a `cancel` line on its standard input), so that press does not end in a
notice with nothing recording. A Stop for a take whose recorder process was replaced by a newer
one is obsolete at once. If a known recorder process stays alive without answering a Stop or a
question, `Live` is marked unresponsive, the notice says so, and only then the tray menu offers
**End recording**: after a confirmation the resident ends that process by its verified identity
(process id, creation time and the configured app executable, checked on the handle it
terminates), runs recording recovery once the process is gone (after a recovery run already under
way has ended), and offers the recovered clip. The process is the one the watcher connected to in
the attachment episode that went unanswered, or, when the pipe did not accept at all, the one the
recorder publishes in a named shared-memory block beside its singleton (it disappears with the
recorder, so it is never stale). A recorder is marked unresponsive only when the watcher has used
up its whole retry budget, never because it is slow, and only if the exit probe still finds its
process alive five seconds after it went silent: a recorder closes its pipe before it has left,
so one that is merely exiting ends the take without any notice. With no process that can be verified, the
notice says how to end the recorder in Task Manager instead. Editors that wait for the desktop
are queued, not replaced, and started one at a time. An editor may open exactly when Record would
start and the resident has no message box of its own open: a main window that came to the front
then would cover a question the user has not answered, so it waits until the box is closed. The model reads no clock and
does no I/O; it is tested against a simulated recorder whose snapshots and picker lines arrive
late, reordered across the two channels, or never.

### Updating

Built on 2026-12-23. mdcap replaces itself with its own Setup, because both executables have to be
replaced together, under the launch gate, with the resident stopped and started again, and Setup
already does all of that ([RELEASE.md](docs/RELEASE.md)).

**What is asked.** One file, `hub.txt`, at the address GitHub resolves to the newest release that
is neither a draft nor a prerelease. Every release carries it for Hub, so there is no second
manifest, and the toolkit's `updater`, which reads another format and swaps files, is not used.
It is read as strictly as Hub reads it (16 KiB, one wrong line refuses all of it), and more
narrowly: the Setup has to be `v<version>/<name>` of this repository's own releases, for one user,
under mdcap's own uninstall key. A version that is not newer, or is a prerelease, is not offered.
The request holds the address and the user agent `mdcap`: no version, no identifier, no cookie.
WinHTTP does it (`mdcap-update`, `http.rs`), over `https`, to `github.com` and
`*.githubusercontent.com` only; each redirect is checked before it is followed, so a network's
sign-in page is noticed and named as such. No crate is added. Windows loads `winhttp.dll` only
when the updater runs (delay load), so the standby child does not carry it.

**When.** Once after the resident's start, and when "Check now" is pressed. The look at the start is
a child process below normal priority, started when the standby child is there and no capture,
picker or recovery runs; it is not started again in that run of the resident, there is no timer,
and nothing stays behind. If the network is not up yet it tries once more after 30 seconds. What
fails there is a line in the log. A newer version gets one tray notice, once for each version,
which yields to every other notice; clicking it opens Settings at Updates. What was found is kept
(`%LOCALAPPDATA%\mdcap\update\found.txt`), so the window can say so without asking again.
`check_updates_at_start` is one of the settings that only an explicit record decides
([below](#settings-that-reach-outside-the-library)): undecided after an upgrade, on in a new
installation, portable copies included. Turning it on in Settings, from off or from undecided, is
about the next start and asks nothing at once. "Check now" works whatever it says.

**Installing** happens only on the press of "Restart to update", and installs the release the page
showed, whatever a later check has found. The Setup is downloaded to `update\setup`, and its size
and SHA-256 are checked before anything runs. A download that was stopped may take half a minute to
notice when nothing comes any more; the next press waits for it, or says that it is still stopping.
Then the window closes. Unsaved work is saved as on any close, but the updater's close never counts
as one of the two that give up annotations that cannot be saved: the window stays open, leaves
Settings or the Library so that the info bar over the picture shows why, and the user's own first
close still says what the second one does. The user's own refused close leaves them too. A trim that cannot be saved or a running export keeps it open too. A
stroke or a handle in hand is finished first, and a question the window asks is answered first. Any
close, the user's too, that comes during a Copy, a Save, a drag or a Pin, from the editor or the
Library, goes on when that is done, or stays undone if that failed. The
page then says that the version installs when the window closes, and "Stop" takes that back. Setup
waits for every `mdcap.exe` and `mdcap-app.exe` to end, so neither can wait for Setup: a copy of the
program under another name does (`mdcap-update.exe`). Its command line holds the SHA-256 of the
manifest that was shown, which names the Setup's own and its arguments, so a manifest changed on the
disk since is refused. It opens the Setup so that nobody can write, replace or delete it, checks it
again through that handle, holds it while it runs with the manifest's silent arguments, starts the
tray again if a failed Setup left it stopped, and opens Settings ▸ Updates with what came of it.
Exit code 7 is "mdcap was busy. Finish the capture or recording, close every other mdcap window,
then try again". Setup runs `mdcap --quit --wait`, which first waits up to 12 seconds for everything of
mdcap that a quit does not end: another window, a recorder, another instance, a Save as of a pin. What
a quit does end is the resident, its standby child, cleaner and update check (it names them in the
answer to `--status`), and the pins. While anything else is left nobody is asked to quit, and Setup
answers 7. Then the resident is asked, and it still refuses while a capture, recording or recovery
runs. A press during one is refused at once. Codes 3, 4 and 5 mean that Setup stopped before it was
done, perhaps with one of the two programs replaced (5 is what a silent Setup answers when a file
cannot be replaced): the page says so and to try again, which repairs it. No process is ended from
here, and a Setup that takes longer than 20 minutes is left alone.

**Pins.** The process that holds the pins holds the launch gate too, and Setup has the tray program
quit, which closes them, or closes them itself when there is no tray program. Nobody closes them
before nothing else is in the way, so a Setup that is refused as busy leaves them on the screen. What
can still go wrong between that look and the end of the last process costs them: a window opened in
that moment, or a resident that does not end in 12 seconds.
With "Bring pins back at start" on they come back when the tray program starts again. With it off,
or in doubt, they are lost, so the line beside "Restart to update" says how many pins close and
stay closed, and goes on saying it during the download and until the window closes. A pin made
after that line was drawn is said on the press, which then starts nothing; the next press does. The
pins are counted again when the Setup is ready and at every close with a Setup to follow. If there
are more than were said at the press, nothing is installed: the window stays open, that once also
when the user closes it, and shows the Updates page, which says why. The next close is only a close.

**A portable copy** (its folder is not the one the uninstall entry names) is offered the release
page instead: Setup would put a second mdcap beside it. **Under Hub**, while
`%LOCALAPPDATA%\Hub\managed\mdcap` exists, nothing is checked and Settings says "Updates come
through Hub". Hub does not write that marker yet. **A named instance** updates nothing.

**Not built:** installing without a press. The interface design lists "Update automatically"; the
owner's design asks for a press.

**In the window** an info bar stands in every view while there is a newer release ("mdcap 0.5.1 is
ready", with the button). It can be put away until its words change; what is under way stays, with
"Stop". Its words and its button are `Updates::bar`'s.

**What was tried.** On the CI runner the real Setup was run by the updater, busy, successful and
tampered with, and the real window said the right thing each time: see
[ci.md](docs/ci.md#the-updater). A press that ends in a real newer release, and the tray's notice on
screen, wait for a release to be newer than an installed one; they are in the
[live batch](docs/live-batch.md#updater-hand-checks).

### Crates

```
mdcap/
  crates/
    mdcap-model      no system calls: selection geometry, snapping, annotation objects and their
                     text format, undo, the library's journal, limits, name templates, key table,
                     frame joining for scrolling and the rules of its automatic mode
    mdcap-draw       objects, overlay controls, strip, timeline drawn with the toolkit's Painter;
                     pixel tests as the toolkit does them
    mdcap-capture    the system's edge: GDI screen copy, DXGI duplication, Windows.Graphics.Capture, pointer,
                     window and element rectangles, HDR conversion, wheel turns for one window
    mdcap-media      the system's edge: Media Foundation encoders and decoder, WASAPI loopback,
                     the fragmented MP4 muxer (the muxer itself is pure and tested without a GPU)
    mdcap-recognize  on-demand Windows OCR, code decoding, link inspection and sensitive-text regions
    mdcap-codec      the helper's side: the third-party encoders, each behind a feature
    mdcap-proto      frames of the pipes
    mdcap-update     the updater: hub.txt, what is offered and said, the download's folder, running
                     Setup, and GET over WinHTTP
    mdcap-clip       the clipboard formats' bytes, built without the system
    mdcap-mux        the fragmented MP4 writer, its recovery scan and the rewrite on finish
    mdcap            the resident: raw Win32 tray, hotkeys, notifications, starting the roles
    mdcap-app        the second binary: windows, clipboard, wiring of the roles
```

Three crates exist and pass their tests: `mdcap-model` (267 tests), `mdcap-clip` (54 tests) and
`mdcap-mux` (59 tests with its FFprobe tests enabled). The muxer was fed by the real NVIDIA
encoders and the Windows AAC encoder in S4, and four defects found that way were fixed with
regression tests (AAC edit precision, a delayed first video frame, H.264 composition timing on
finish, AV1 sample validation). Measured on 2026-12-04, in the worker's session and again in
the owner's normal session: all nine cases pass (AV1, HEVC and H.264; 3440 x 1440 at 143 and
1280 x 720 at 60; constant and irregular frame timing), each covering the fragmented file, the
rewrite to an ordinary MP4, a killed and recovered recording, a torn file, and both key-frame
cuts; every file decodes fully in FFmpeg and through Media Foundation, and VLC plays the
checked ones to the end. Not yet tested: HDR10 files, recordings longer than ten seconds
through the muxer, and players other than those three.

The toolkit's rules are kept: model apart from drawing, no callbacks, time passed in, `unsafe`
only in the crates at the system's edge, every public function tested, hand-written where the job
is bounded.

### Capture

Three system interfaces, each used for what it is best at:

| | GDI screen copy (`BitBlt`) | DXGI desktop duplication | Windows.Graphics.Capture |
|---|---|---|---|
| Used for | The frozen picture on the hotkey, kept as `original.png`; the second copy the rebuild compares it with; the pictures a scrolling capture joins | The rebuilt picture and the HDR original, taken behind the overlay once the original is durable | Recording; live mode; "window alone"; following a window |
| Why | Needs no GPU device, so it is fast from a cold process: pixels held 31.5 ms, visible 55 ms after the key (medians of twenty, measured in M1; S1: 29 and 54) | Gives the whole composed desktop in floating point, and the pointer separately | Per-window capture, excludes our own windows, steady frame delivery |
| HDR | 8 bits; exact for SDR content on the HDR display (98,304 of 98,304 channels, measured); windows that present in HDR come out multiplied by SDR white / 80 nits and clipped | Floating-point output | Floating-point output |

Decision of 2026-12-04, from S1, which the owner can overturn: **the frozen picture is a GDI
copy**. Draft 2 planned duplication on the key. S1 measured creating the Direct3D 11 device alone
at 120 to 170 ms (one outlier at 309 ms), so a device made on the key cannot meet the 60 ms
target; keeping one ready met it but held 54 to 154 MiB while idle (measured), against the idle
requirement. The cost of GDI: the frozen picture is SDR and wrong on windows that present in HDR
until the rebuild repaints it, the faithful picture and the HDR original come later and are
rebuilt rather than taken at the key (see [Colour and HDR](#colour-and-hdr)), and live mode waits
for the device. Keeping a device ready was measured again in M1 ([open question 23](#open-questions)).

**Owner's decision of 2026-12-05, in progress (being implemented):** the sleeping standby `shot`
child keeps the GPU device and the duplication ready by default, and when it starts copies one
current image of each HDR output into a texture of its own (the copy is the implementation's
choice; its memory cost awaits the owner's acceptance). The copy is kept only if a GDI copy of
the output taken just before the acquisition and one taken just after the copy hash the same in
every 64-pixel tile. At the key that copy stands for the GPU frame when nothing was presented
since (measured on a screen covered by one still window: every shot), and it is used only if
the GDI original at the key hashes exactly the same in every tile of the output; a frame
presented no later than the key replaces it; a present after the key, or a frame whose metadata
does not show that nothing changed, sends the shot to the fallback (every shot while something
redraws at display rate). The copy is unproven for long gaps, a display waking at the key, games
and video until live arm D runs. The overlay was visible in about 15.5 ms in M1 in the
flip-chain experiment, at about 56 MiB idle for resident and child together before the copy
(about 95 MiB with it, plus 79 MiB of graphics memory per 3440 x 1440 HDR output). The path described next (GDI copy first, the device and
duplication created behind the overlay, the GPU-frame rebuild) stays as the fallback whenever no
held frame is available. Overlay windows created in advance stay off.

In that fallback, the GPU device and the duplication are created by the `shot` child behind the
overlay, only after the original is durable (frame there 345 ms median after the key, measured
in M1), and go when the child exits. If the device or duplication fails (a display
driver without it, a remote session, the secure desktop: S1 saw access denied there), or the
display seems asleep, the picture is the GDI copy from the key and its record says why.

Windows.Graphics.Capture worked in the owner's session in S4 (203 AV1 frames in a three-second
recording); in the spike's sandbox it failed, which was a limit of the sandbox. For live mode the
`shot` child asks Windows for capture without the yellow border before it starts a session; when
that is unavailable or refused, live mode is not offered and the overlay stays frozen. Microsoft
documents the request as needing the `graphicsCaptureWithoutBorder` capability in a package
manifest, which the standalone `mdcap-app.exe` does not declare; the code treats "not declared"
as a refusal, so live mode is expected to be unavailable until mdcap is packaged (or the border
is accepted); neither a live capture on this PC nor its border has been checked.

Things no capture can see, said in the notice when they are met: the secure desktop (the UAC
prompt, the lock screen), and windows that ask not to be captured (some password managers,
protected video); these come out black, by Windows' design.

### The overlay

The overlay is the part where the design departs most from the toolkit's usual window. Draft 2
built it on the GPU; S1 showed that this cannot be fast from a cold process, so draft 3 builds its
first frame with GDI (decision of 2026-12-04, which the owner can overturn).

- Draft 2 argued that reading a five-million-pixel capture into memory, dimming it in software
  and presenting it through the window system would cost tens of milliseconds, and that an 8-bit
  copy would not look like the live screen on an HDR display. S1 measured otherwise: the GDI copy
  and its first frame together took 54 ms median to visible from a standby child, and the 8-bit
  copy shown back through the compositor was bit-equal to the live screen in a float capture.
  The part that was true is the cost of software dimming; it is avoided rather than paid.
- So each overlay is two plain Win32 windows (never activated, topmost, left out of captures),
  created by the `shot` child only after the copy is held and shown together in one batch:
  **under**, a painted popup holding the GDI copy; **over**, a click-through black layered window
  with constant alpha that does the dimming, with the bright hole of the selection cut as a window
  region. No full-screen dimming pass runs before the first frame (measured at 0 ms in S1).
- **The controls are still the toolkit's.** Toolbar, option row, size label, loupe frame, handles
  and annotation objects are drawn by `Painter` into bitmaps exactly as in any toolkit window,
  with the same models and the same pixel tests; only the last step differs: the bitmaps are
  presented as layered windows with per-pixel alpha instead of through softbuffer. Fonts and the
  painter are loaded in the `shot` child, after the first frame. Annotations are painted onto a
  copy of the selection's pixels and that copy replaces the picture under the selection.
- **Repainted from the rebuild.** When the rebuilt picture (see [Colour and HDR](#colour-and-hdr))
  is ready while the overlay is still up, each display's under-window is given its rebuilt
  picture in place, together, with one compositor flush (4.8 to 5.6 ms on a small test window,
  measured in M1). The rebuild for this has its own 150 ms; if it fails or the upload fails, the
  GDI copies stay. A quiet key shows no overlay and has nothing to repaint.
- **Hover is lost (known limitation).** The overlay's picture window takes the mouse, so showing
  it makes the application underneath lose its hover: Windows sends it `WM_MOUSELEAVE`, and the
  hover comes back when the overlay closes, without the mouse moving. Measured in M1 with a
  native test window under a still pointer: the leave arrived 10 ms after the cover went up;
  after it closed, `WM_MOUSEMOVE` came 6 ms later and a new `WM_MOUSEHOVER` 83 ms later. A layered
  click-through cover kept the hit underneath and sent no leave. The picture is not affected: it
  is taken before the overlay shows, and the tiles where the hover went away count as changed
  and keep the pixels from the key, except in a window on an HDR display whose GDI table was
  rejected: there they take the later GPU frame (0.5.0), which may already show the window
  without its hover. The product is unchanged for now ([open question
  22](#open-questions)).
- **The GPU composition path of draft 2** (the capture as a texture, dimming in a shader,
  controls as small textures) becomes an optional later step, for the overlay's later frames once
  the device is up, if the layered windows prove too slow or too plain. It is not the base, and
  nothing in M1 depends on it.

The recording frame, the bar, pins and notices are small windows; they are drawn by the painter
and presented as layered windows with per-pixel alpha.

The recording bar's shadow is a second, click-through window under it, so the bar takes only the
presses that are on it.

The recording bar does not take focus, so its controls cannot currently be reached by keyboard;
the recording hotkey and tray remain the keyboard-accessible stop routes.

Owner decision: if the bar has a real presentation failure and no tray
attaches or reattaches within approximately ten seconds, stop the recording normally and keep the
file, never discard it. Preserve the reason so the tray can report it when it next attaches.
Temporary hiding, including a minimized target or unavailable display geometry, does not trigger
this fail-safe.

What is not yet checked by a human (S1's manual checks): that an application's acrylic stays
drawn and its menu stays open through hotkey, selection and close, and that the overlay's keys
work over a normal and an elevated window. S1 measured that the foreground window did not change
and no activation message arrived in all 14 overlays it showed. Its timings were taken with a
hotkey message posted by the spike itself, not a key pressed by a person.

### Keys without focus

A window that is never active receives no keys, so the overlay's keys are registered with the
system as hotkeys (`RegisterHotKey`) for exactly as long as the overlay is up, and released when
it closes. This:

- works whichever program is active, including elevated ones (a keyboard hook would not);
- keeps those keys from reaching the application underneath while the overlay is up, as it must;
- needs no hook that Windows could drop.

Modifiers held during a drag (`Shift`, `Ctrl`) are read with the mouse events; `Space` is
registered like the other keys, so it does not type into the application underneath, and whether
it is held is read when the mouse moves. Every key the overlay assigns is registered while it is
up; any other key still goes to the application underneath. During a scrolling capture only
`Enter`, `Esc` and `A` are registered. If a key
cannot be registered because another program holds it, the overlay's tooltip for that action
shows the next free alternative.

Typing a Text annotation is different: text needs the real keyboard path (dead keys, the emoji
panel, input methods), so at the first character the overlay becomes the active window, the
toolkit's `textarea` takes the typing, and when the text is committed the window that was active
before is made active again. The picture was taken long before, so nothing in it changes.

### Screen readers

Built on 2026-12-23 for what is outside the main window. Nothing there takes the focus, so there
are no controls to walk through. Each panel is a window whose **name** says what it is, which
controls can be used now and which are chosen, for a reader that follows the pointer or a finger or
lists windows:

| Window | Name |
|---|---|
| Overlay | `mdcap screenshot: select an area`, `: select what to scroll`, `: selected 780 × 352`, `: reading the text`, `: text shown`, then the hint or the reason that is on the screen |
| Its panels | `mdcap capture modes: Region (selected), Window, …`, `mdcap capture tools: Select, Arrow (selected), …` with what is done with the capture and the tool's options, `mdcap text tools: …`, and an open menu's rows, `mdcap menu: …` |
| A code's card | `mdcap code`, all the card says, then its buttons |
| Recording picker | `mdcap recording: select what to record`, `: selected …`, `: starts in 3`; the mode bar, then `mdcap recording options: Sound: System sound, …` |
| Recording bar | `mdcap recording controls: Pause, Stop, Discard`, then `Paused` and what is wrong; `Discard recording? Discard, Keep recording` |
| Delay pill | `mdcap: screenshot in 5 seconds. Esc cancels` |
| Scrolling | `mdcap scrolling capture controls: Let mdcap turn the wheel: Auto, Done, Cancel`, then what to do; the plate `mdcap: the page so far is 780 × 3,400`; the result `mdcap scrolled page: ready …` and `mdcap scrolled page actions: …` |
| Pin | `mdcap pin: <title>, 780 × 352 at 50 %`, then how it is closed, or that the tray unlocks it |
| Notice | its words, as a status |
| Quiet flow's card | `mdcap: Copied. Edit, Pin to the screen, Delete, Close`, or `mdcap: Deleted. Undo` |

Windows reports every change of a name. What has to be heard at once is also **announced**: the
window is marked as a polite live region (`IAccPropServices`, the annotation Microsoft gives for
windows without a provider of their own) and `EVENT_OBJECT_LIVEREGIONCHANGED` is raised, so a reader
speaks the name. Announced are: every notice, a new stage of the overlay and of the picker, a hint
or reason, the first second of a delay, what to do next while scrolling, a pause, the
question before a discard, and a recording's trouble. Not announced: sizes, the seconds that
follow, the recorded time (it is in no name), and that a recording runs, at its start or after a
pause: the picker has said it, or the user has just asked for it. While sound is recorded nothing
is announced at all, not even that question or trouble, since the speech would be in the file; the
bar's name still changes, and a paused recording speaks. During a drag the names stand still.

The names come from the items the panels are drawn from, so a new drawing keeps them. Naming is a
call to the window's own thread. The mark and the event need COM and are left to a thread that
starts with the first announcement and then sleeps, so the overlay waits for neither. It does not
start where Windows says that nobody listens (`IsWinEventHookInstalled`); on an ordinary desktop
Explorer's own hooks count as listening (measured on the CI runner, 2026-12-23, where
`UiaClientsAreListening` says yes too), so there it starts without a reader as well. The mark is
taken off again before its window goes. The tray
program has none of it: its menu and its notifications are Windows' own. The pins' menu is
Windows' own too.

CI proves that UI Automation sees a notice as a live status bar and delivers its event with the new
words, and reads the overlay's names back from Windows. **Not tried:** Narrator or any other
reader, by hand, and how much it says when the overlay changes fast. The keys of a panel are in its
tooltips and not in its name.

### Clipboard

Written by hand in the toolkit's `cf_html` pattern (roadmap L9): a pure module that builds the
bytes of each format (tested without the system), and a thin system edge that opens the
clipboard with retries, sets the formats and checks that the clipboard's sequence number moved.
No delayed rendering: the data is complete on the clipboard at once, so it is still there after
mdcap exits.

### Threads

| Thread | Work |
|---|---|
| Resident (`mdcap.exe`, main thread) | The message loop: hotkeys, tray, notifications, starting and waking children. Never blocks |
| Resident recorder watcher | Waits for recorder startup, control commands and pipe events. Request deadlines and bounded reconnects apply only while work is outstanding; otherwise its waits are indefinite. Shutdown signals the watcher and interrupts its pipe wait. |
| Interface (each `mdcap-app` role) | The window loop and drawing; in `shot`, the GDI copy on the key, before any window. Never blocks: no file, no clipboard wait, no call into another program |
| Capture (`shot`, `record`) | The GPU device, duplication and Windows.Graphics.Capture, created behind the overlay; in `shot`, one GPU step per display after the original is durable, and the rebuild with its 150 ms limit |
| Library | The journal and files; one writer, so order is certain |
| Element scan (`shot`) | One scan per overlay, and none without one. A watchdog asks which displays are SDR, compares the window frames, then visits eligible windows once. One MTA worker walks UI Automation and verifies pixels for the whole scan, and releases its COM state itself before it returns; the watchdog leaves a stalled one behind at the window's deadline and starts another. Everything stops at once when the overlay closes. |
| Workers | The toolkit's `pool`: PNG encoding, thumbnails, recognition, helper requests |

### Toolkit

**Used now** (in `mdcap-app` and `mdcap-draw` only; the resident uses none of the toolkit,
counted 2026-12-16 at `1e060a6`): `host`, `window`, `chrome` (title row and caption buttons),
`gfx` (the painter), `theme`, `glyph`, `controls` (`button`, `icon_button`), `tooltip`
(hover timing and the tip bubble), `overlay` (`Bubble`), `slider` (the trim timeline), `keys`,
`platform`. Text, PNG and bitmaps come from `mdshared-text`; `mdshared-app` gives the config
paths.

**In the toolkit and not used yet, with what each would do for mdcap** (no promise of order):

| Piece | Would give |
|---|---|
| `colour_picker` | A custom colour behind the last swatch of the options row (planned) |
| `segments` | The option groups of the dock are drawn by `mdcap_draw::dock` today; `segments` could draw them once it takes icons and weights |
| `flyout`, `dropdown` | More options per tool (arrow heads, font) without widening the row |
| `infobar` | The editor's status messages (save failed, view-only) as a dismissible bar instead of status text |
| `viewport` | The editor's zoom and pan around the pointer, instead of mdcap's own `Viewport` |
| `seek`, `waveform`, `timeline` | The trim pane's ruler, sound and thumbnail strip, instead of mdcap's own drawing |
| `sections`, `scroll`, `infobar`, `menu`, `overlay` | The main window's lists, info bars, menus, tips and toasts |
| `settings`, `toggle`, `textfield` | The settings page (the settings-ui branch, PR #29) |
| `menu`, `submenu` | Right-click menus on the strip and on objects |
| `dnd` | Dropping files onto the window |
| `focus`, `a11y` | Keyboard focus through the toolbar and names for screen readers |
| `notify` | Toasts inside the window |
| `window_state` | Remembering the window's place and size |
| `press::LetGo`, `cursor` | Uniform press-and-release handling and pointer shapes over the canvas |
| `rail` | A navigation rail if the window gets more pages |

**Missing, written in mdcap first, offered upstream after:**

| Piece | Roadmap | Note |
|---|---|---|
| Pictures on the clipboard, file lists on the clipboard | L9 | As decided there: hand-written formats |
| Dragging files out to other programs | L8 | An OLE drag source |
| Global hotkeys: register, conflicts, re-register after sleep and after Explorer restarts | none yet | Model (key table, conflict report) apart from the system edge |
| Windows that never take focus (overlay, pins, notices) and their layered present | W1b in part | The host runs one window; these are not hosted windows |
| JPEG encoding | none | Beside the PNG writer in `mdshared-text` |
| Icons: select, crop, colour drop, arrow, line, rectangle, ellipse, marker, text, step, callout, redact, spotlight, magnifier, measure, duplicate, back, front, copy file | - | In `mdcap_draw::icons`, drawn in the toolkit's 16 px stroke style; to be offered to `glyph` |
| A dock of icon groups, an options row and narrow-window fallbacks | - | `mdcap_draw::dock`; layout without a painter, so hit tests and pictures agree |
| A timeline (frames strip, range handles, playhead) | - | Near `seek` and `waveform` |
| A canvas viewport with zoom and pan round the pointer | - | `viewport` may already cover it; to check |

**New dependencies, each needing its reason written down:** the `windows` crate at the version
the toolkit already locks (`=0.62.2`), for DXGI, Direct3D 11, composition, Windows.Graphics.Capture,
Media Foundation, WASAPI, UI Automation, the imaging component and the recognition engine: all
system interfaces, no code of anyone else's. In the helper only: a WebP encoder, an AVIF encoder
and a JPEG XL encoder (which ones is [open question 6](#open-questions)).

## Idle in the tray

The owner's requirement of 2026-12-04: minimal memory and no processor use while in the tray.
The resident program, when idle, is a message loop asleep in the system with a tray icon and its
registered hotkeys, and nothing else; beside it, the standby `shot` child asleep on an event.

Measured in S1 round three, in the spike's lean resident and standby child (not yet the real
programs): the resident about 2.5 MiB private with the icon registered, the standby child about
1.5 MiB private, and both 0 ms of processor time over 60 seconds. Showing the native tray menu
added 352 KiB private (measured). Still unmeasured: ten idle minutes, the real resident rather
than a spike, and the start at sign-in.

**No processor use** means the thread is never woken unless the user or the system has something
for it:

- No timers and no polling of any kind. The loop waits (`ControlFlow::Wait`), as the toolkit
  requires of every application.
  **Owner-approved exception (2026-12-10):** the resident uses a one-second timer to update the
  recording tooltip only while a recording is active; no such timer runs while idle.
- Hotkeys are `RegisterHotKey` registrations: the system wakes mdcap only when one is pressed.
  **A low-level keyboard hook is ruled out for the resident program**, because a hook runs our
  code on every key the user types in any program. This settles part of open question 1: the
  hook route (b) is no longer the assumed one.
- Checking that the hotkeys are still ours is driven by events, not by a clock: the system's
  messages for resume from sleep, session unlock and the taskbar being created again.
- The settings directory uses a Windows change notification in the resident wait set. The
  library has no watcher and is cleaned at start-up and after a capture.
- The update check runs once at start-up, if the user decided so, and otherwise only when asked:
  a child of a few seconds, never the resident itself ([Updating](#updating)).
- No capture session, no audio session and no encoder exists while idle, so the compositor and
  the audio service do no work for us either.

**Minimal memory** means nothing is held for later that can be made again fast enough:

- The helper, the recorder and the main window (`ui`) are separate processes that do not exist
  while idle. The main window's process exits when the window is closed.
- The resident never loads fonts, a painter or DXGI; the standby child loads them only after the
  key.
- The library's journal is not kept in memory; it is read when the main window opens.
- After a capture, an edit or a recording ends, the process that did it exits, and everything it
  used goes back to the system. S1 measured that freeing it inside a living process does not:
  56 to 67 MiB stayed committed after any capture.
- The GPU device is the one real trade: keeping one ready made the overlay visible in 10 to 20 ms
  (medians, measured in S1) but held 54 to 154 MiB all day. Measured again in M1 with a standby
  child holding a device and duplication: 15.5 ms median to visible, for
  about 56 MiB private (resident and standby together) and processor time while idle. The
  standby-start copy raises that to about 95 MiB private and adds about 79 MiB of local graphics
  memory per 3440 x 1440 HDR output (awaiting the owner's acceptance; see [Budgets](#budgets)).
  **The owner chose on 2026-12-05 to keep one** in the standby child by default (in progress); the
  GDI-first path with the rebuild remains the fallback (see [Capture](#capture)). This trades
  the idle memory and idle processor targets below for speed and a possible held frame.

Both are measured, not assumed: a test starts mdcap, leaves it idle for ten minutes and fails if
the resident or the standby child used any processor time or grew.

### Resident cleanup hook

`mdcap::sys::cleanup::Cleanup` starts the role as a below-normal-priority child in one slot, in
the resident's job, with restricted pipe handles. The process is created on a thread of its own;
the resident reads its few bounded lines into the log and clears the slot when it exits. The
resident is not linked to the library. A pass is owed (`mdcap::cleanup::Due`) after events the
resident already has:

- startup recovery has ended with success (this pass records the clock baseline after a
  restart, deletes nothing and exits with success: "waiting");
- a screenshot was kept (a later pass in the same run of the system is the one that deletes);
- a take has ended, whatever ended it: this includes one refused or stopped for low disk space.

It starts once nothing else is at work: no capture, picker, take, recovery, waiting editor or
child that is still leaving. After a take the recorder closes its pipe before it has left, so the
resident waits on the recorder's process handle. There is no timer and no polling, and with no
pass owed there is no extra handle. Events that come while a pass runs are answered by one pass
after it. A pass that makes way for other work (the completion of a recording that is still
copying, or an open main window) is not repeated by itself; the next event tries again.

**Only when decided on.** The decision comes from the settings reading the resident already
receives, without waiting for it. Undecided, off, missing, unreadable or damaged all mean that
nothing is started and that what was owed is forgotten, so turning cleanup on starts nothing
until the next event. The role checks the same record itself.

A quit does not wait for a pass: it ends the process. Nothing the resident does is needed for safety. The cleaner yields by itself to every
foreground role, including a standby child from its capture line on, so the resident need not
cancel it before dispatching a capture; killing it at any point is also safe, because a
deletion in progress is finished or dropped by the next pass. The pins process announces itself
like every role and so holds cleanup back while pins exist.

## Budgets

Targets, with what was measured on the owner's PC beside them. Spike numbers are from spike
programs on a PC in normal use with other spikes sharing the GPU, not from mdcap itself; M1
numbers are from the real `shot` child with a ready standby child, twenty shots, scripted (no key
pressed by a person). Each is to be measured again as the programs grow, and checked in CI where a
GPU is not needed.

| What | Target | Measured |
|---|---|---|
| Hotkey to pixels held | 30 ms | 34 to 36 ms median with the overlay features, interleaved against the committed version (earlier M1 run: 31.5 ms, 23 to 40); the GDI copy alone is about 19 ms at best. S1: 29 ms median, 32 ms max |
| Hotkey to overlay visible | 60 ms (Snipping Tool: several hundred) | 59 to 61 ms median with the overlay features (earlier M1 run: 55 ms median, 68 ms max); 46 ms median with the overlay windows created in advance (open question 23). S1: 54 ms median, all ten under 60 ms; 66 ms median when no child is ready |
| Hotkey to original durable | none set | 110.5 ms median, 100 to 160 (M1) |
| Hotkey to GPU frame available | none set (a confirmed capture waits for it until 300 ms after the confirm) | 345.5 ms median, 319 to 424 (M1, another run of twenty with the GPU step on: there pixels 24.5, visible 54 and durable 106.5 ms median) |
| Selection released to clipboard filled | 100 ms for a 3440 x 1440 PNG | not measured |
| Idle: processor | zero processor time over ten idle minutes | 0 ms over 60 s, resident and standby child (S1). Ten minutes on the CI runner (release, no-GPU standby child, 2026-12-23): resident 0 ms, standby child 15.6 ms (one clock tick); private memory resident -4 KiB, child +136 KiB (+56 KiB each on 2026-12-16). The warm standby (held device) over ten minutes not measured |
| Idle: memory | under 10 MB private memory; no GPU device, no window bitmap, no fonts held | about 2.5 MiB resident with icon, about 1.5 MiB standby child without a GPU device (S1). With the held device and duplication (owner's decision of 2026-12-05) the standby child is 52.4 to 54.3 MiB private; with the standby-start copy 91.2 to 93.3 MiB private (about 95 MiB with the resident) and about +79 MiB local graphics memory per 3440 x 1440 HDR output (release, one output, 170 standbys). The copy's cost awaits the owner's acceptance |
| Recording at 3440 x 1440, 143 frames a second | no dropped frames; under 5 % of one core outside the encoder | one minute: AV1 and H.264 no drops, HEVC 360 dropped; 5.44 % and 5.47 % (S4); ten minutes not measured |
| Pins: memory | the pictures (4 bytes for each pixel, 256 MiB at most for all) plus what the windows hold (as much again at 100 % or less, and at most 256 MiB for all that are zoomed in) and one bitmap in the making; no GPU device, and no font before the pointer is over a pin; no process without a pin | not measured |
| Pins: processor at rest | none: no timer; the thread and its settings watch sleep in Windows | not measured |
| Pins: `Ctrl+P` to the pin on the screen | none set. The overlay closes first, then a process starts and reads the capture back | not measured |
| Start at sign-in to hotkeys live | under 300 ms | not measured |
| Executables | under 6 MB together without the helper's encoders | 32.97 MB together with the encoders, text recognition, the recording options, cleanup, the capture modes, the updater, pins and scrolling capture: `mdcap.exe` 1.75 MB, `mdcap-app.exe` 31.21 MB (release, CI budgets job, 2026-12-23; 24.48 MB together on 2026-12-16). Text recognition is 4.22 MB of it, measured alone on its branch. The size without the encoders not measured |

Held-GPU durability experiment (10 December 2026, owner PC, HDR, debug build, scripted real
standby captures). A fullscreen fixture was attempted, but later verification showed that it
did not cover the interactive desktop, so the outputs were not demonstrated to be static.
Twenty baseline shots and twenty shots deferring acquire
until `original.png` was published used the same 300 ms confirmation script. Baseline: 0/20 held
pictures, 13 no-frame and 7 read deadline misses; key to visible 58.4/63.6/75.1 ms
(min/median/max). Deferred: 0/20 held pictures, 19 no-frame and 1 acquisition timeout; visible
62.7/72.7/104.2 ms. Both arms used the held frame 0/20 times, so this debug-build comparison is
inconclusive about the cost of deferral. The deferral was reverted under the owner's stated rule;
release measurements are needed before reassessing that decision. Per-shot QPC and visible-time data: [measurement CSV](docs/gpu-standby-measurement.csv)
(QPC frequency 10 MHz; `present_qpc=0` also covers an acquisition with no image).

Release standby measurement (10 December 2026, one HDR output, stationary desktop, 30 shots
per arm): current code used 4/30 held frames, Display + Quiet used 1/30, and an experimental
gate delaying overlay show until acquisition returned used 1/30. The other outcomes were all
no-frame. Key-to-visible min/median/max was 42.6/48.7/56.1 ms for current code and
42.7/47.6/91.2 ms for the gated experiment; Quiet has no overlay. The gate was removed and is
not product behavior. Acquisition returned no image in 24, 28 and 29 shots respectively. The
only post-key presents (2 in current code, 1 in Quiet) fell between the blit start and one
refresh after its end. Most misses supplied no present timestamp to compare, so neither overlay
composition nor the blit can be established as the cause. Runs were sequential and tracing
adds overhead. The held frame's relationship to the key remains unproven. Per-output QPC data:
[release measurement CSV](docs/gpu-standby-release-measurement.csv).

Held frame with the standby start's copy (10 December 2026, owner PC, one HDR output 3440 x 1440
at about 144 Hz, NVIDIA RTX 4070 Ti SUPER, release build, `MDCAP_PROFILE=1`, real standby `shot`
children driven by `docs/gpu-standby-held-measure.ps1`, 30 shots per arm, key 2 s after Ready).
The standby start copies the current image once; at the key one zero-timeout acquire chooses the
copy (nothing new), a newer frame presented by the key, or the fallback (a present after the key).

| Screen | Arm | held used / no-frame / read / lost | Source of used frames | Key to visible min/median/max ms |
|---|---|---|---|---|
| Covered: one still window over the whole display | A still | 30 / 0 / 0 / 0 | copy 30 | 48.6 / 53.8 / 62.5 |
| Covered | B pointer moved after Ready, stopped 600 ms before the key | 30 / 0 / 0 / 0 | copy 30 | 48.3 / 52.1 / 62.0 |
| Covered, plus a window redrawn every composition (142.5 frames/s) | C | 0 / 30 / 0 / 0 | (all after-key) | 50.5 / 56.2 / 66.7 |
| "Live" run A: 14 shots of the real desktop, 16 of a screen covered by one solid colour | A | 20 / 10 / 0 / 0 (desktop 11 / 3, covered 9 / 7) | fresh 20 | 50.1 / 59.1 / 64.1 |
| "Live" run B: 24 shots of the real desktop, 6 covered | B | 22 / 8 / 0 / 0 (desktop 19 / 5, covered 3 / 3) | fresh 22 | 51.8 / 60.2 / 101.3 |

These runs predate the check (below) and the handling of frames with mixed metadata, which the
code then treated as "nothing new"; the old code did not log them. On the covered screen every
used frame was the copy, and the cropped `exact.png` matched the GDI original in all 54,400
pixels of each shot (a solid SDR window, which GDI renders exactly). That screen is not a still
real desktop, which was not measured. In arm B the pointer moved between Ready and the key and
stopped 600 ms before the key, so it was not moving at the key.

The two "live" runs mixed two screens. Review of the saved originals found that 22 of the 60
shots were of a screen covered edge to edge by one solid colour (a cover window was up); these
are the shots whose result matched GDI exactly in the selection (12 used, 10 no-frame). The other
38 were of the real desktop with programs redrawing timers: 30 used, all frames presented by the
key, none the copy (something presented in every gap between standby start and key), and 8
no-frame. All 30 used real-desktop shots differ from the GDI original inside the 340 x 160
selection (10,034 of 54,400 pixels, up to 51 levels), and so do the 8 rebuilt ones. The
differing pixels are the ones DWM blends: icon outlines and label shadows, window shadows,
rounded corners. DWM blends the HDR composition in linear light and the GDI composition in gamma
space, so they are inherent, not a stale frame. `exact_vs_gdi` is an oracle only on a solid SDR
screen. A video was not played; arm C used a window repainted at display rate instead.
Key-to-visible is key to overlay shown including the pipe to the child; the "live" rows' times
mix both screens. It was not compared with the code before the copy in an interleaved run on an
undisturbed screen: one such run (20 shots each) was disturbed by other activity on the display
and is kept in the CSV only for reference (visible 50.9/54.4/72.1 ms before, 51.3/56.4/64.5
after; held used 7 of 20 before, no-frame 13; used 10 of 20 after, 6 the copy and 4 fresh,
no-frame 10 after the key). The code adds no work before the overlay: the copy and the
key-time staging run on the standby worker, and the check runs on the library worker once the
original is durable (in practice the overlay is up by then, but nothing orders the two).

The check, after the measurement. Comparing the FP16 copy with the GDI original cannot work,
because of the blending difference above: it would reject the copy on every real desktop. So
GDI is compared with GDI, exactly. When the standby starts, each HDR output is copied with GDI
just before the prime's acquisition and again just after `CopyResource`, and each 64-pixel tile
is hashed (64-bit SipHash, the unused top byte ignored); the copy is kept only if every tile is
unchanged, and only the hashes are kept (about 10 KB per 3440 x 1440 output). At the key, every
HDR output whose image is not a frame acquired at the key is checked: on the library worker,
once the original is durable and before any GPU read, the GDI original's tiles over the whole
output must hash exactly the same. A mismatch, a missing record
or an unchecked copy is `held=copy-mismatch`, decided before the read, so the rebuild starts at
once as it did for `no-frame` before the copy. This is the rebuild's own test for an unchanged
tile (GDI against GDI, exact). What it cannot see:
- A change that GDI does not show either: a change only in HDR highlights above SDR white
  (GDI clips them, and so the copy's HDR result could carry an old intensity). The GDI original
  has the same blind spot.
- A change that comes and goes around the acquisition (to another state before it and back
  after it, within the up to about 100 to 150 ms between the two GDI copies: the prime's wait,
  the copy and the second BitBlt), and only if the duplication also missed the second present,
  which the key's acquisition would otherwise report.
- A 64-bit hash collision (negligible).
Each of these also needs the duplication to have missed a present: the GDI check is a second,
independent tripwire on top of "nothing new at the key". A change anywhere on the output is
normally also a present the duplication reports, so the key takes that newer frame and the copy
is neither used nor checked (a taskbar clock ticking costs nothing). `copy-mismatch` means GDI
changed while the duplication reported nothing new. **Owner's decision (10 December 2026):** the
check covers the whole output and is not narrowed to the selection, because the held preview
shows whole outputs, and because a mismatch is evidence that the duplication missed a present on
that output, which is exactly when the copy should not be trusted anywhere on it. No display-state
notification is used: a copy made stale while the display was off differs from the GDI original
unless the GDI original shows the same picture, and then the saved picture is no staler than
the original. The two GDI copies add one-off work at standby start (two BitBlts per HDR output,
about 30 ms each at 3440 x 1440 by the key's `blit_us`; not yet measured here), not idle work
and not on the key path, but they lengthen the "standby still starting" window.

Not yet measured, so using the copy is unproven for these: a still real desktop, long gaps
between standby start and key (minutes to hours), the display off or waking at the key,
borderless flip-model games, and HDR video on an overlay plane. Live batch, not yet run (it
takes over the PC; `docs/gpu-standby-held-measure.ps1` records `screen`, `original_uniform`,
`prime_mode`, `prime_gdi_us`, `prime_unsettled`, the gap, the change and the `held_reason` of a
miss for each shot):
1. Arms A and B with `-Screen desktop` (the uncovered real desktop, pointer moved before the key
   in B): copy / `copy-mismatch` / fresh rates. A high `copy-mismatch` rate with `:copy` sources
   is a reason to find the cause (BitBlt determinism, the cursor), not to relax the check.
2. Whether two BitBlts of an unchanged desktop are bit-identical (HDR on, Night light and colour
   management as the owner uses them), including the pair actually compared: a per-output BitBlt
   at standby start against the same output's region of the key's whole-desktop BitBlt (they
   are different calls with several, mixed HDR and SDR, or mixed-DPI outputs); and what the two
   GDI copies cost at standby start (`prime_gdi_us`, `prime_unsettled`).
3. Arm D (`-Marker` window, `-Gaps 2,60,600`): one change after the copy, then the key at 2 s,
   60 s and 10 min; and `-DisplayOff`, the change made while the display is off and the key
   after a wake. Pass mark: `copy` never appears after the change.
4. `-AcquireOnly` (no texture, no GDI copies) on the same screens, for its fresh rate and
   memory, so the owner can weigh the copy's memory against its gain.

Cost of the copy, measured inside the child for every shot: the whole standby-start step took
2.9/10.3/28.5 ms (min/median/max of 170 standbys, waits included), the `CopyResource` itself
0.16/0.22/7.5 ms; an image arrived in 170 of 170. Memory per HDR output at 3440 x 1440 (FP16,
37.8 MiB of pixels), from `IDXGIAdapter3::QueryVideoMemoryInfo` and process private bytes around
the copy in every standby: +79.0 MiB of local graphics memory and +38.8 to 39.0 MiB of private
memory; non-local graphics memory +0.1 MiB. The whole local rise comes at the first
`CopyResource`, not at the acquisition: in a one-off experiment creating the texture added about
39 MiB private and no local memory, the first copy about 79 MiB local, and a second copy about
39 MiB more. How the 79 MiB divides between our texture and the desktop surface our device first
reads was not measured. Rule of thumb for an HDR output of w x h pixels: graphics memory about
2 x w x h x 8 bytes and private memory about w x h x 8 bytes, so two 3840 x 2160 HDR outputs
would add about 250 MiB of graphics memory and 127 MiB private (estimated, not measured). On
integrated graphics the graphics memory is system memory. The sleeping standby child measured
91.2 to 93.3 MiB private before the key, against 52.4 to 54.3 MiB without the copy: about 95 MiB
private for resident and child together. This cost awaits the owner's acceptance. Per-shot data:
[held-frame measurement CSV](docs/gpu-standby-held-measurement.csv) (`desktop` says which screen,
`build` before or after the copy).

## When things go wrong

| Failure | What mdcap does |
|---|---|
| A hotkey is held by another program | Says which key at start-up and on the tray; offers another key; checks again after sleep, unlock and an Explorer restart |
| The GPU device or duplication fails, no frame arrives by the deadline, the display seems asleep, or the rebuild runs past 150 ms or fails | The picture is the GDI copy from the key, SDR only; the record says why |
| The GPU step crashes inside the driver (native code, not a Rust panic) | The `shot` child and overlay end. If held acquisition crashes before the original is adoptable, that capture is lost (the writer is started, not durable, when the acquire runs); the standby-start copy runs before any key, and a key pressed while it still runs can be lost the same way; earlier owner measurements put this window at roughly 50–70 ms. Two unresolved GPU-work crashes disable holding for up to seven days. A separate GPU process would contain this risk. A crash in the later cold rebuild leaves the already durable original. |
| No standby child is ready when the key is pressed | A child is started at once (66 ms median to visible, measured) |
| The AV1 or HEVC Video Extensions are missing | Recording in that codec still works. The trim editor says which extension playback needs; trimming and exporting without re-encoding still work. |
| The `shot` child crashes | The resident starts the next standby child; whatever the child had written to the library stays |
| A scrolling capture loses its place, or the region looks alike everywhere | Nothing is added; the bar says to scroll back up a little, and the page goes on from there. When it is ended there, the finished page's bar says that the end is missing |
| The disk is full while a page is joined | Joining stops, and the bar says so. `Enter` keeps the page up to there if it can be stored; otherwise the capture is its original, and the overlay says so |
| mdcap crashes while a page is joined | The capture is its original; the rows on disk are swept |
| The clipboard is held by another program | Retries for a second, then a notice names the holder with "Try again"; the capture is in the library regardless |
| The folder cannot be written (full, removed, no permission) | The library still has it; a notice gives the reason and "Choose another folder" |
| The library's disk is low (under 1.5 GiB free) or full | With cleanup turned on and a size limit set, the next pass while mdcap is idle deletes the oldest captures it may, also in a library under the limit, until 1.5 GiB is free, and none if that cannot be reached. Nothing is cleaned before a capture. A recording does not start, and one in progress stops at about 1 GB (below). A screenshot is stored before anything else, so one that cannot be written fails: nothing goes to the clipboard, a notice "Not saved" gives the reason and stays until it is read, and the resident's log has it too |
| Cleanup is not decided, off, or its record is damaged | Nothing is deleted, by any entry point; Settings says which it is |
| The helper crashes or stalls | Ended and restarted once; the export is offered again; PNG and JPEG never depend on it |
| The encoder fails in mid-recording | The file is closed at the last whole piece; the notice says how much was kept |
| Free space on the recording's disk falls to about 1 GB | The recording stops by itself, the file is finished and kept, and a notice says why (no length or size cap otherwise) |
| The chosen AV1 or HEVC encoder cannot start | Records in H.264 SDR and shows the fallback reason on the bar. If H.264 cannot start either, recording reports the error. |
| A look for updates fails | At the start: a line in the log. After "Check now": one line that says whether GitHub could not be reached, something else answered, or the release's information is damaged. What was known to be newer stays on offer |
| An update cannot be installed | A download that is not the release's file is not run, and when mdcap was busy Setup changes nothing: the version in place stays. A Setup that fails while it replaces files may leave one program new and one old; Settings says that mdcap may be only partly updated and to try again, which repairs it. The tray is started again if it had stopped, and Settings says why |
| mdcap crashes | The toolkit's crash report; at the next start the journal is replayed, unfinished recordings are offered, hotkeys are taken again |
| mdcap is not running when the key is pressed | Windows' own tool answers if its binding was left on; otherwise nothing. A scheduled task restarts mdcap after a crash (open question 9) |
| Element scan cannot read a window's whole tree, cannot verify a control, cannot start, or hits its 100 ms window or 450 ms overall deadline | The window remains pickable whole, and the log says why it offers no parts. Each eligible window is visited once. |
| A window has moved, changed size, been hidden or gone when the element scan looks | The frozen window remains pickable whole and its control offers are withdrawn |
| Working out which window a frozen picture shows where takes more than 8 ms | Whole windows come from the window list alone and no parts are offered for that picture; the log gives the time |
| A display query in the element scan's preparation never returns | That scan keeps the process's one scan slot, so any later screenshot in the same process offers whole windows only; the log says the slot has been held past the scan's limits |
| A protected window or the secure desktop | Black, as Windows makes it; the notice explains |

## Spikes: what must be proved first

Small programs run on the owner's PC before the real work, because the design rests on them.
All five were run on 2026-12-04; their reports are `spikes\s1-overlay\REPORT.md` to
`spikes\s5-sound\REPORT.md`.

| | Question | Passes when | Status |
|---|---|---|---|
| S1 | Can the desktop be copied on a hotkey and shown frozen in a window that is never active, fast, with the application underneath undisturbed? | With the toolkit's frost example as the target: its acrylic stays drawn through hotkey, selection and close; its menu stays open; hotkey to visible under 60 ms; keys work through `RegisterHotKey` over a normal and an elevated window | **Passed in part.** Failed with duplication on the key (140 to 150 ms to visible, medians); passed with a GDI copy in a standby child (54 ms median). The foreground window never changed in 14 overlays. The HDR check behind the overlay is unmeasured (no float frame arrived). Left for the owner by hand: frost acrylic, menu open underneath, keys over a normal and an elevated window, the saved PNG against the frozen selection |
| S2 | Is the HDR path exact? | On the owner's HDR display: an SDR test card captured and converted comes back identical byte for byte; an HDR test picture round-trips through JPEG XR; the frozen overlay cannot be told from the live screen | **Passed in part.** Card byte for byte; JPEG XR bit exact apart from the sign of zero. The overlay against the live screen was measured bit-equal for the GDI picture in S1, not judged by eye. Left: auto colour management, Night light, other SDR white levels, real HDR content on screen; looking at the saved pictures against the screen |
| S3 | Can `Win+Shift+S` and `Win+Shift+R` be taken reliably? | One of the three routes works after sign-in, sleep, unlock and an Explorer restart, with the side effects known | **Passed in part.** Route (a) freed all four keys in the owner's test (open question 1). Sleep, lock, Explorer restart and a real Print Screen press work (owner, 2026-12-16). After a fresh sign-in and undoing the takeover: ticked on the owner's word of 2026-12-23 that things generally work, not tested one by one. Left: whether `open-search` opens Start search |
| S4 | Does the hardware AV1 encoder hold 3440 x 1440 at 143 frames a second through Media Foundation, and does the fragmented file survive the process being killed? | Ten minutes with no dropped frame; the file of a killed recording plays to its last second | **Passed in part.** One minute: AV1 and H.264 no drops, HEVC 360 dropped (none in a 15-second repeat). Killed files played to 6.000 s on all three codecs. Left for the owner: the three ten-minute runs; the hand-written muxer's matrix against the real encoder and players (running) |
| S5 | Does per-process loopback record one application's sound only, in step with the picture? | A clip of a browser tab playing a click track: no other program's sound, and sound and picture within 20 ms | **Passed in part.** Two test tones: other tone 76 dB down, click offsets within 20 ms. The system-mix capture's discontinuity was traced to timestamp jitter and fixed by placing sound by device frames (no interior gaps or overlaps afterwards; +0.016 ppm over five minutes). Left for the owner by hand: a browser tab with a visible click track and another program making sound, checked for isolation and picture alignment |

## Milestones

| | Contains | Usable for |
|---|---|---|
| M0 | The five spikes. **Done** apart from the hand checks listed in the Status column under [Spikes](#spikes-what-must-be-proved-first) | Deciding what stays in the design |
| M1 | First, as its first proof: the HDR-original check behind the overlay (a float frame arrives on a still desktop, the overlay stays out of it, and what it costs). Then: the lean resident `mdcap.exe` with the standby `shot` child, tray with the native menu, hotkeys, the GDI-first frozen overlay, rectangle, window and full screen, copy and save, the library's journal, pictures on the clipboard, the notice pill. Built in M1 ahead of plan: the folder copy, the loupe, rounded window corners, `Shift+Esc`, last region, the quiet thumbnail and live mode | Daily screenshots instead of Snipping Tool |
| M2 | Main window, recent strip, screenshot viewer and recording trim/export. Baseline annotation in the overlay and editor, object re-editing, editor crop and eyedropper, and shared compositing for screenshot handoff. Live annotation acceptance is in the laptop batch. Folder-copy settings and additional Save As formats follow. | Bug reports with arrows |
| M3 | Recording of regions, windows and screens in H.264, AV1 or HEVC, with system sound, the bar, crash-safe files, and start/end trim and MP4 export. | Bug clips |
| M4 | Elements, freeform, presets, delay, pins, the pointer layer; redaction, steps, callouts, spotlight, magnifier, measure | The full overlay |
| M5 | The helper: WebP, AVIF, JPEG XL, animated WebP. Text recognition, QR, sensitive text. HDR originals and HDR export. Scrolling capture | Everything decided so far |
| M6 | Settings complete, grid and search, updater, installer, accessibility, pieces offered to the toolkit | A release |

## Future, maybe

Not selected, and not designed in this document. The design leaves room where noted.

| Area | Left out |
|---|---|
| Platforms | Linux (capture, hotkeys and encoding sit in their own crates, so a second system is an addition, not a rewrite) |
| Keys | Ready-made hotkeys that copy and save at once with no toolbar (the key table can make one) |
| Annotation | Emoji or picture stickers |
| Text | Search of history by recognised text; a bundled recognition model from the start (the interface has the slot); copy as table |
| Recording | Microphone; separate sound tracks; click and key highlights; a replay buffer; a webcam bubble; anything built for narrated tutorials or hour-long sessions |
| Export | GIF |
| Files | Print |
| Sharing | Upload to the owner's server; open in another application |

## Open questions

Numbered so answers can refer to them. Each has the answer the design assumes until told otherwise.

1. **Taking `Win+Shift+S` and `Win+Shift+R`.** (a) A registry value that frees all Win+S and Win+R
   combinations from the shell, after which mdcap registers them, and must then also give back
   plain Win+S (search) and Win+R (Run) itself; needs an Explorer restart once. (b) A low-level
   keyboard hook that takes only those two combinations; changes no setting, but does not see
   keys while an elevated window is active, and Windows drops hooks that answer slowly, so it
   needs a watchdog. (c) Becoming the handler of the `ms-screenclip:` link the shell opens for
   Win+Shift+S (works when Snipping Tool is removed or the default is changed by hand); adds a
   process start to every capture. Route (b) is ruled out by the idle requirement (a hook runs on
   every keystroke). Assumed: (a), with (c) as the fallback, decided by S3. The owner uses neither
   plain Win+S nor Win+R (said on 2026-12-04), so under route (a) mdcap does **not** give Search
   and Run back; Settings says that the two keys are off and offers to restore them. S3 also found
   that route (c) cannot be set by a program (the handler choice is protected), only by the owner
   in Default apps. **Route (a) tested by the owner on 2026-12-04 (build 26300):** with
   `DisabledHotkeys = "SR"` and Explorer restarted, `RegisterHotKey` succeeded for Win+Shift+S,
   Win+Shift+R, Win+S and Win+R. Route (a) is the decision. **Tested by the owner on
   2026-12-16:** the registrations survive sleep, lock and an Explorer restart, and a real Print
   Screen press reaches mdcap. After a fresh sign-in and undoing the takeover: ticked in the live
   batch on the owner's word of 2026-12-23 that things generally work, not tested one by one.
2. **Signing and UI access.** A signed build installed under Program Files may ask for "UI
   access", which lets its windows sit above everything (the Start menu, elevated windows) and
   lets element detection look inside elevated windows. It needs a certificate. Assumed: not at
   first.
3. **Least Windows version.** Assumed: Windows 11 (build 22000); per-process sound and borderless
   capture need it.
4. **Recorder as a separate process.** Assumed: yes (see Programs). The cost is a pipe and a
   second copy of the capture code path.
5. **How many executables.** Decided on 2026-12-04 from S1 (the owner can overturn it): two,
   the lean resident `mdcap.exe` and `mdcap-app.exe` with the roles `shot`, `ui`, `record` and
   `codec` (see [Programs](#programs)). Draft 2 assumed one file.
6. **Which encoders in the helper.** The reference C libraries (libwebp, libavif with an AV1
   encoder, libjxl: best quality, a C build) or Rust ones where they exist (lossless WebP and
   lossless JPEG XL are small; lossy WebP, AVIF and animated WebP have fewer good choices).
   Assumed: Rust where it is as good, C otherwise, each behind a feature.
7. **Library limits.** Decided 2026-12-23: Never and No limit until the user chooses an age or a
   size in Settings; unused captures 1 day.
8. **Name template and folders.** Assumed as written under "The folder copy".
9. **Starting and staying up.** Assumed: starts at sign-in (a Run key, switchable), one instance,
   and a scheduled task that restarts it if it dies.
10. **Installer.** Built as assumed: a per-user installer and a portable zip, and an updater
    against GitHub releases. The updater runs the installer instead of using the toolkit's, which
    swaps files ([Updating](#updating)).
11. **Snipping Tool itself.** Assumed: left installed, its keys taken; an option restores them.
12. **Sound in a region recording with "one application".** Decided: the owner of the window
    under the region's centre when recording starts, shown on the bar (rule under "What is
    recorded"). "Most of the region" was dropped: it needs the visible area of every window,
    which Windows does not give for shaped and transparent windows. Changing it on the bar
    comes with the application picker.
13. **Pins across restarts.** Assumed: off. Built as a setting that is off by default.
14. **Emoji or picture stickers** as an annotation. Assumed: no.
15. **Copy as table** from recognised text. Assumed: later.
16. **Print.** Assumed: no.
17. **Animated WebP limits.** Assumed: asked at export, default 30 frames a second, longest side
    1280, with the size shown first.
18. **The pointer in recordings.** Assumed: on by default (unlike screenshots), switchable on the
    bar before recording.
19. **Several displays with different scales.** The owner has one display; the design handles
    several (one overlay each, selection within one display at a time). Assumed: a selection
    cannot span displays in the first release.
20. **Sealed captures.** Whether "sealed" (original destroyed after redaction) should be the
    default for captures that had sensitive text redacted. Assumed: no, offered.
21. **The tray menu: native or the toolkit's.** The resident cannot draw the toolkit's menu
    without loading fonts and a painter. (a) A native Windows popup menu shown by the resident:
    appears at once, costs 352 KiB private (measured in S1), but does not match the mockup's
    look. (b) The toolkit's menu shown by the `ui` child: matches the mockup, but needs a process
    start and appears later (not measured). Assumed: (a) for M1.
22. **Hover under the overlay.** Showing the overlay makes the application underneath lose its
    hover (`WM_MOUSELEAVE`); it comes back when the overlay closes, without the mouse moving (see
    [The overlay](#the-overlay)). The captured picture keeps the hover. (a) Leave it so. (b) A
    layered, click-through overlay, which in M1 kept the hit underneath and sent no leave; the
    overlay would then need its mouse input another way, which is not designed. Assumed: (a), the
    product unchanged for now.
23. **A warm standby, and a GPU helper.** Measured in M1. Now: a standby child with no GPU, about
    4 MiB private with the resident, 0 ms of processor time over five idle minutes, about 55 to
    61 ms to visible, and the rebuilt picture. A lighter warm option: the standby child creates
    the overlay's picture and dimming windows in advance, hidden, and only fills them on the key:
    46 ms median to visible (42 to 58) against 61.5 ms in the same interleaved run, but about
    56 MiB private for the standby child instead of about 1.4 MiB. It costs the same block of
    graphics memory as holding a device, the one S1 found committed by the first window of a
    process with DXGI loaded (see [Programs](#programs)), and buys less. Warm: a standby child holding a device and duplication,
    about 56 MiB private with the resident, 15.6 ms of processor time in the first idle minute
    (172 ms over five minutes), and 15.5 ms median to visible in the flip-chain experiment. The
    held frame's relationship to the key is now measured for the standby-start copy (see
    [Budgets](#budgets)): used on every shot of a screen covered by one still window (the copy),
    on 30 of 38 shots of the owner's busy real desktop (all frames presented by the key, none the
    copy), and on none while something redraws at display rate. A still real desktop was not
    measured. The copy is unproven for long gaps, a display waking at the key, games and video
    until the live batch runs, and is used only if GDI at the key matches the GDI copies taken
    around it exactly.
    It costs about +79 MiB of graphics memory and +39 MiB private per 3440 x 1440 HDR output,
    awaiting the owner's acceptance.
    The compositor's own load was higher during the warm runs, but the runs do not show that the
    duplication caused it, and a held duplication must be opened again after a display mode
    change (not tested). Separately: the GPU step runs inside the `shot` child, so a native crash
    ends the overlay; the held-acquire exception before original durability is described in rule 3.
    A separate GPU helper process would contain
    it, estimated at 20 to 35 ms more and 1 to 2 MiB (not built). **Decided by the owner on
    2026-12-05 (in progress):** warm, the standby child holding a device and duplication, by
    default; the GPU-frame rebuild stays as the fallback when no held frame is available; the
    overlay windows created in advance stay off. The separate GPU helper is not part of the
    decision.
