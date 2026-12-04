# mdcap: design

A screenshot and screen-recording tool for Windows that replaces Snipping Tool. It is drawn with
the [markdown-shared-rs](https://github.com/Kaan88/markdown-shared-rs) toolkit (pinned at
`dc78d37`, main of 2026-12-04).

**Scope.** [FEATURES.md](FEATURES.md) lists what the owner selected and what not. The details
this document adds beyond those choices were accepted as a whole on 2026-12-04; what was not
selected is under [Future, maybe](#future-maybe) and is not designed here.

**Status: draft 3, 2026-12-04. The spikes have been run; nothing else is built** apart from the
three pure crates listed under [Crates](#crates). Statements about how Windows behaves that the
spikes measured on the owner's PC say so and give the number; the others are still from
documentation and experience. The spikes' results and what is left of them are under
[Spikes](#spikes-what-must-be-proved-first). Pictures of the screens are in `mockups/out/`
(drawn with the toolkit; stills, nothing takes input).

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
- **A GPU frame is taken after the overlay is up**, and when the screen did not change in between
  it becomes both the saved picture and the HDR original. Proved in S2 part two, which also found
  that the GDI copy is slightly wrong on blended surfaces (Mica, acrylic, shadows, wallpaper).
  See [Colour and HDR](#colour-and-hdr).
- **The tray menu is a native Windows menu** for M1, not the toolkit's (open question 21).
- **H.264 at level 6.0** holds 3440 x 1440 at 143; **the hand-written muxer is required**, because
  Windows' fragmented sink rejects the NVIDIA HEVC stream (S4).
- **The system-mix sound capture has an unexplained discontinuity** that must be fixed before M3,
  and the sound offset is measured per recording (S5).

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
   photographed.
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
3. **Disk before anything.** A capture is written to the library before the clipboard, the folder
   copy or any encoder is touched. A failure later costs a step, never the capture.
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
| Video formats | MP4 with AV1, HEVC or H.264 (H.264 ticked in a later save of `FEATURES.md`); animated WebP. Not: GIF |
| Sound | The whole system, or one application only. Not: microphone, separate tracks |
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
| Overlay toolbar | One horizontal bar under the selection; a slim row of the chosen tool's options above it |
| Recording controls | A bar on the recorded region's frame; a pill at the top of the screen when the whole screen is recorded |
| Typing text | The overlay takes the keyboard only while a text annotation is being typed |
| Recognition engine | The one built into Windows, behind an interface so a better model can replace it in the helper |
| Recording defaults | AV1, 60 frames a second; 120 and the display's own rate chosen per recording |
| Window shots | As seen on screen inside the window's outline, corners cut transparent; "window alone" as a toggle |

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
| Edit window shows the last capture | The main window shows all of them: strip, grid, search by date, application and window title |
| Automatic save to `Pictures\Screenshots` | The library keeps everything; a flat copy goes to a folder of the owner's choice |
| Screen recording to MP4, with pause | Region, window or screen; AV1, HEVC or H.264 on the GPU; up to the display's rate; pause; crash-safe file |
| Microphone and system sound | System sound, or one application's sound; microphone left out |
| Trim; export as GIF | Trim and cut; export as MP4 or animated WebP (no GIF) |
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
toolbar on the overlay), *quiet* (copied and saved at once; a thumbnail sits in a corner for a
few seconds: click it to edit, drag it into a program, or ignore it), and *open the editor* (the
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
3. The capture is given an id and its record is opened in the library (rule 3). Writing the
   pixels to disk starts on a worker.
4. The child creates the overlay windows of each display and shows them without activating them:
   the copy in one window, the dimming in a second, constant-alpha layered window over it. It
   shows exactly the pixels that were on screen, so nothing appears to change except that the
   picture dims slightly and a crosshair appears. Measured in S1 with a ready standby child: pixels
   held 29 ms and visible 54 ms after the key (medians of ten).
5. Behind the overlay the child creates the GPU device and the duplication (ready about 250 to
   270 ms after the key, measured). It then takes one GPU frame and a second GDI copy; if the two
   GDI copies match inside the selection, the screen did not change and the GPU frame becomes the
   saved picture, and the HDR original where there is HDR content (see
   [Colour and HDR](#colour-and-hdr)).
6. In the background, with a time limit: the element rectangles under each window are asked from
   UI Automation, and text recognition starts on a request.
7. When the capture is finished the child exits, which returns all the memory it used, and the
   resident starts the next standby child.

The user aims on the frozen picture. Because no window of ours is active, the application
underneath notices nothing: it still believes it is the active window, and its menu, tooltip or
acrylic is still there when the overlay closes.

**Live on a key.** `Tab` switches the overlay to the live desktop: the frozen picture is replaced
by a transparent overlay with only the selection frame, and the pixels are taken when the
selection is confirmed. `Tab` again freezes the desktop as it is at that moment. Live is for
things that must keep moving; it cannot keep a menu open that closes by itself. Live mode uses the
GPU, so it is offered once the device is up behind the overlay (about a quarter of a second after
the key, measured); a `Tab` pressed before then takes effect when the device is ready.

### Aiming

- **Crosshair** across the display, with the pointer's position in pixels.
- **Loupe:** an enlarged view of the pixels round the pointer with a pixel grid, the colour under
  the centre as hex and RGB, and `C` copies that colour. It moves out of the way of the corner the
  pointer is in.
- **Hover picks things:** the window under the pointer is outlined; holding still, or turning the
  wheel, steps to the parts inside it (panel, list, button, menu) and back out. A click takes what
  is outlined. A drag draws a rectangle instead.
- **Snapping:** a dragged edge snaps to the edges of windows and elements; `Ctrl` held turns it off (not `Alt`: the application underneath keeps the keyboard, and
  a lone `Alt` would open its menu bar and close a menu that is open).
- **Keys while selecting** (read without focus, see [Keys without focus](#keys-without-focus)):
  arrows move the selection by one pixel, `Shift`+arrows resize it, `Ctrl` makes the step ten;
  `Space` held moves the whole rectangle while dragging; `Shift` held keeps it square;
  `Enter` or `Ctrl+C` copies, `Ctrl+S` saves, `Esc` goes back one step and then closes;
  `F` takes the whole display, `W` the window under the pointer, `L` the last region,
  `1` to `9` a size preset, `Tab` live or frozen, `P` shows or hides the pointer,
  right-click cancels the selection (a second one closes the overlay).
- **Size label** beside the selection, in device pixels; typing a size (`1280x720` and `Enter`)
  sets it.

### Modes

| Mode | How |
|---|---|
| Rectangle | Drag. Handles on the edges and corners afterwards |
| Window | Click an outlined window. As seen on screen, corners cut to the window's own rounding and made transparent. `A` on the toolbar switches to "window alone" (the window as the compositor holds it, with nothing in front of it) and back |
| Element | Click an outlined part of a window. The rectangles come from UI Automation, asked in the background; when a program does not answer in time, only its windows are offered |
| Full screen | `F`, or the key bound to it. With several displays: the one under the pointer; `F` twice takes all |
| Freeform | `O` (outline), then draw. The result is the outline's bounding box with the outside transparent |
| Last region, presets | `L`, or `1` to `9` for sizes and aspect ratios kept in Settings; a preset is placed by moving it and clicking |
| Delay | From the tray menu or a key: a countdown pill in a corner (click-through, never active), then the capture as above |
| Scrolling | `S` on a selection: the user scrolls the content (wheel, keys, dragging the bar) while mdcap watches the region and joins the frames where they overlap; a strip at the side shows the picture growing. `Enter` ends it. Fixed headers and footers are detected and kept once. An automatic mode that sends wheel turns itself is offered, but the user-driven one is the default, because it works with every kind of content |

### After the selection

The toolbar appears under the selection (above it, or inside it, when there is no room):

```
     +======================+
     |      selection       |
     +======================+ 812 x 460
     (colour) (width) (style) ...               <- options of the chosen tool
     [arrow][rect][ellipse][line][pen][marker][text][step][callout][redact][spot][loupe][measure] | [text][pin][save][copy]
```

- `Enter`, `Ctrl+C` or **Copy**: the finished picture goes to the clipboard and the overlay
  closes. A small pill near the pointer confirms ("Copied 812 x 460") and fades.
- `Ctrl+S` or **Save**: written to the folder (or "Save as" with `Ctrl+Shift+S`: the system's
  file dialog, which does take focus, after the capture is complete).
- **Pin** (`Ctrl+P`): the picture stays on the screen where it was taken. See [Pins](#pins).
- **Text** (`Ctrl+T`): recognised text of the selection, see below.
- **Edit** (`Ctrl+E`): the main window opens with this capture.
- Dragging from the selection's grip drops the picture into another program as a file.
- `Esc`: closes. The capture is still in the library (marked "not used") and is cleaned sooner
  than the others; `Shift+Esc` discards it at once.

Whatever the user does, the capture is in the library with its annotations.

## Annotating

The same tools on the overlay and in the main window's editor, from one model.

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
- Objects are drawn by the toolkit's painter (paths, strokes, dashes, text), so a picture looks
  the same on the overlay, in the editor and in the saved file.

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
  It is fair on ordinary text and weak on small or stylised text; the helper program can later
  hold a better model behind the same interface. The patterns for sensitive text and the QR
  reader are written by hand (bounded jobs, the toolkit's house style).

Recognition runs only when asked for (the owner did not want history searched by text), so no
capture is read in the background.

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

## Recording

### Flow

1. `Win+Shift+R`: the same frozen overlay, in recording colours. Select a region, click a window
   (the recording then follows that window, even when it moves or is covered) or press `F` for a
   display.
2. A bar under the selection: sound (off, system, this application), frame rate (30, 60, 120,
   display), codec (AV1, HEVC, H.264), pointer on or off, and **Record**. The last choices are kept.
   `Enter` starts.
3. A countdown of three (can be turned off), then the overlay goes away. What stays: a thin frame
   just outside the recorded region and the bar hanging on it. Both are left out of the recording
   by the system (`WDA_EXCLUDEFROMCAPTURE`) and never take focus.

```
  +- - - - - - - - - - - - - - - - -+
  |        recorded region          |
  +- - - - - - - - - - - - - - - - -+
  (*) 00:12   1280x720  60   12 MB    [pause] [stop] [discard]
```

4. `Win+Shift+R` again, or **Stop**: the file is closed and the trim window opens (a setting can
   make stopping silent: saved, path copied, a notice shown). **Pause** stops frames and sound;
   the file has no gap. **Discard** asks once.
5. The tray icon is red with the time while recording.

### What is recorded

- **Target:** a region of a display, a window (followed), or a whole display.
- **Frames** come from the compositor on the GPU and stay there: capture texture, colour
  conversion and scaling by the video processor, hardware encoder. No frame crosses to main
  memory. Frames are stamped with the time the compositor made them, so the file plays back at
  the true pace even when the screen did not change for a while; a setting forces a constant
  frame rate for editors that need it.
- **Rate:** up to the display's own (143 on the owner's). If the encoder falls behind, frames are
  dropped at the source and counted; the count is shown on the bar and kept in the recording's
  record, so a dropped frame is never a secret.
- **Codec:** AV1 by default, HEVC and H.264 as the other choices, through Media Foundation's
  hardware encoders (NVENC on the owner's card), constant quality with a ceiling on the bit rate.
  If the PC has no hardware encoder for the chosen codec, the others are offered; if it has none,
  recording says so (the design does not hide a slow software encoder behind the button). See
  spike S4.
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
  encoder that refuses it, the bar offers the highest rate that fits, or another codec. (H.264
  gave the smallest file in S4's test pattern, 5.94 MB a minute against about 17 for the others;
  that pattern says nothing about equal quality.)
- **Playing AV1 and HEVC back** (the trim editor, exports) goes through Media Foundation's
  decoders, which for these two come from the Windows AV1 and HEVC Video Extensions (Store
  packages; installed on the owner's PC, where both decoded fully). mdcap checks for them and says
  so when one is missing (rule 5); H.264 needs nothing extra.
- **Sound:** the system's mix through WASAPI loopback, or one application's sound (the recorded
  window's process and its children) through the per-process loopback Windows offers since build
  20348 (Microsoft's documentation also gives 20438 in one place; not tested). AAC in the MP4. A
  sound level mark on the bar shows that sound is arriving. Measured in S5 with two test tones:
  per-application loopback kept the other program's tone 76 dB down. Click timing varied by 0.3 to
  0.6 ms within a run, but the fixed offset between sound and the render clock was between about 5
  and 13 ms and differed from run to run, so **the recorder measures the offset in each recording**
  and does not assume one. The system-mix capture reported a discontinuity in every run and had
  gaps and overlaps to patch; the cause was not found, and it is to be fixed before M3.
- **HDR:** on an HDR display the recording is SDR by default (converted as in
  [Colour and HDR](#colour-and-hdr)); "keep HDR" records HDR10 (10 bits, PQ, BT.2020).

### The file survives

The recording is written as fragmented MP4: a header, then self-contained pieces of about a
second, each flushed when complete. If mdcap, the encoder or the PC dies, everything up to the
last piece plays. On a normal stop the file is rewritten once into an ordinary MP4 with its index
at the front (quick, no re-encoding), which is what uploads and players prefer. At the next start
mdcap finds any unfinished recording and offers it. Measured in S4: a recording killed 6.35
seconds in played through 6.000 s for all three codecs, with no repair needed.

The muxer is written by hand (`crates\mdcap-mux`) and is **required, not optional**: Windows'
fragmented MP4 sink worked for AV1 and H.264 in S4 but rejected the NVIDIA HEVC stream, so it is
no fallback for HEVC. Whether the hand-written muxer's files play in real players is not yet
proved (see [Crates](#crates)).

### Trim and export

A small editor in the main window: the video, a timeline with a strip of frames, handles for the
start and the end, and cuts in the middle (`I` and `O` mark, `X` cuts, `Ctrl+Z` undoes). Stepping
frame by frame with the arrows. **Export:**

- **MP4, exact:** the kept parts are encoded again on the GPU (fast for short clips), in the
  recording's codec or another of the three; H.264 here is the way to make a copy that plays
  anywhere from an AV1 recording.
- **MP4, without re-encoding:** cuts snap to the nearest key frames (about a second apart); no
  quality is lost and it is instant.
- **Animated WebP:** made in the helper program, with a choice of size, frame rate and quality,
  and the resulting file size shown before it is written.
- **A single frame** as a screenshot, which then is a capture like any other.

The original recording stays in the library; an export is a new file.

## The library and files

### Where things are

```
%LOCALAPPDATA%\mdcap\
  settings.txt                 the toolkit's settings file layer
  library\
    journal.txt                one line per event (added, changed, starred, removed); replayed at start
    2026\12\04\
      140213-a41f\             one folder per capture
        meta.txt               time, kind, display, scale, region, source program and window title, HDR, SDR white level
        original.png           the pixels as captured (SDR)
        original.jxr           instead, on an HDR display: the HDR pixels, lossless
        pointer.png            the pointer's picture; its place is in meta.txt
        objects.txt            the annotations, a versioned text format
        thumb.png
      150955-07c2\
        meta.txt
        clip.mp4               a recording (clip.part.mp4 while it is being written)
        cuts.txt               the trim, as a list of kept ranges
        strip.png              frames for the timeline
```

- **Text formats, written by hand**, so a record can be read and repaired with an editor.
- **The journal is the truth.** The folders can be rebuilt from it and it from them. A capture is
  "in the library" when its line is in the journal and its original is on disk; both are written
  and flushed before the clipboard is touched.
- **Limits:** age (default 90 days) and total size (default 20 GB), whichever is reached first;
  cleaned oldest first, when the tool is idle. Starred captures are never cleaned. Captures closed
  with `Esc` are cleaned after a day. The limits and "clean now" are in Settings, with the
  library's present size.

### The folder copy

Each finished screenshot is also written flat (annotations and redactions burned in) to
`Pictures\Screenshots`, each finished recording to `Videos\Screen Recordings`, named by a template
(default `{yyyy}-{MM}-{dd} {HH}.{mm}.{ss} {program}`; fields for the window title, the size and a
counter). Deleting or moving these files does nothing to the library. The copy can be turned off,
or limited to captures that were explicitly saved.

### Leaving the tool

| Way | What is produced |
|---|---|
| Copy | Pixels on the clipboard in the forms programs ask for: the registered `PNG` format (keeps transparency), `CF_DIBV5` and `CF_DIB`. The clipboard is opened with retries; if another program holds it for more than a second the notice names that program and offers to try again |
| Copy as file | The saved file as a file list (`CF_HDROP`): pastes into Explorer, mail and chats as an attachment |
| Copy path, copy Markdown link | Text: the path, or `![](path)` |
| Save, Save as | PNG; or JPEG, WebP, AVIF, JPEG XL with their options (quality, lossless) and the size the file will have |
| Drag out | A file drag from the overlay's grip, the strip or the grid into any program that takes files |

PNG and JPEG are written by mdcap itself (the toolkit already writes PNG; a JPEG encoder is a
bounded job). WebP, AVIF and JPEG XL are written by the helper program.

## Colour and HDR

The aim: **a saved SDR picture holds exactly the numbers the application drew**, and an HDR
picture can be had as well.

- **SDR display.** The desktop is 8 bits a channel in sRGB; it is copied bit for bit. Nothing is
  converted. The PNG says sRGB.
- **HDR display.** The compositor's desktop is linear floating point (scRGB), where SDR content
  sits at the "SDR content brightness" the user set and HDR content goes above it. The capture is
  taken in that format and kept as the original (`original.jxr`, lossless JPEG XR, written by
  Windows' own imaging component, so it costs no dependency). Measured in S2: a full desktop
  capture round-tripped through JPEG XR with 0 values changed; only negative zero comes back as
  positive zero.
  The SDR picture is made from it by: dividing by the display's SDR white level, so SDR content
  comes back to the range 0 to 1; applying the same sRGB curve Windows used to lift it, inverted;
  and rounding to 8 bits. For every pixel that was SDR content this returns the exact value the
  application drew. Pixels above SDR white (true HDR highlights) are rolled off smoothly instead
  of clipped. This is what Snipping Tool gets wrong. Measured in S2 on the owner's display (SDR
  white 240 nits): a 32,768-pixel SDR test card came back byte for byte (98,304 of 98,304
  channels). The SDR white level is read again at every capture, since the owner can move the
  slider. The roll-off of real HDR highlights is not yet tested.
- **Two pictures on an HDR display, taken at different moments.** The frozen picture is the GDI
  copy taken on the key (see [Capture](#capture)), which is already the SDR picture: GDI's copy of
  SDR content on this HDR display was measured exact (98,304 of 98,304 channels, S1). The float
  frame comes later, once the GPU device is up behind the overlay (about 250 to 270 ms after the
  key, measured). Measured in S2 part two, with the display on and the screen still:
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
    in 255; up to 13 on Mica and 142 on a few taskbar pixels. Opaque application content is exact.
  - **The rule, decision of 2026-12-04, which the owner can overturn:** when the float frame
    arrives, a second GDI copy is taken (the overlay is left out of it too) and compared with the
    one from the key inside the selection. **Equal means the screen did not change:** the float
    frame, converted by the rule above, becomes the saved and copied picture (it is the more
    faithful one, which matters most on exactly the acrylic and Mica surfaces the owner
    photographs), and is kept as the HDR original when it holds values above SDR white. **Not
    equal means something moved:** the GDI copy from the key is the picture, exact in time and
    slightly off on blended surfaces, and the capture's record says so. The frozen picture on
    screen stays the GDI copy either way; whether to swap it for the better frame once it is
    there, and whether that swap is visible, is not tested.
  - **What this costs:** a capture finished faster than the float frame arrives (a quiet-mode
    key, or Enter within a quarter second) either waits for it or uses the GDI copy; assumed:
    waits up to 300 ms. A setting "exact at the key, slower start" that creates the device before
    the overlay (about 220 ms to visible, measured in S1) remains possible for whoever needs the
    exact picture of a moving screen.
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
  to show it at SDR white (not tested); no human has yet compared the two by eye. See [The overlay](#the-overlay).

## Windows of the application

| Window | What it is | Drawn by |
|---|---|---|
| Tray icon and menu | Always there. Menu: capture region, window, screen, with delay; record; open mdcap; recent captures (five); pins; settings; pause hotkeys; quit. Red with the time while recording; a warning mark when something needs attention | The resident: raw Win32 icon and a native Windows popup menu (open question 21) |
| Overlay (one per display) | The frozen picture, selection, toolbar, loupe | GDI for the picture and the dimming; the toolkit's painter for every control |
| Recording frame and bar | Round the recorded region | toolkit painter |
| Pins | Floating captures | toolkit painter |
| Notice pill | "Copied 812 x 460", "Saved", "Clipboard busy" | toolkit painter |
| Main window | Strip or grid of the library, editor, trim, settings as a page | toolkit `host` (one window) |

### Main window

```
+--------------------------------------------------------------+
| mdcap   [tools ........................]   [text][pin][save][copy] |
+----------+---------------------------------------------------+
| [thumb]  |                                                   |
| [thumb]* |                                                   |
| [thumb]  |              the chosen capture                   |
| [thumb]  |          (zoom, pan, annotate, crop)              |
| [thumb]  |                                                   |
| [grid]   |                                                   |
+----------+---------------------------------------------------+
| 812 x 460   PNG 214 KB   3 objects   100%     14:02  Edge - "Pull requests" |
+--------------------------------------------------------------+
```

- The strip lists captures newest first, screenshots and recordings together (a recording shows
  its length). A star, a mark for "has annotations", a mark for HDR.
- **Grid** turns the window into a page of thumbnails grouped by day, with a search field (date,
  program, window title) and filters (screenshots, recordings, starred). `Enter` or a double-click
  opens one in the editor.
- A recording opens in the trim editor instead.
- Settings is a page of the same window (the toolkit's inline settings form), reached from the
  gear in the title row: Keys, Screenshots, Recording, Library, Appearance, About.
- The window follows the toolkit's look: its own title row, Mica behind the chrome, light, dark
  or the system's.

## Architecture

### Programs

Two executables. Decision of 2026-12-04, from S1, which the owner can overturn; it replaces
draft 2's "one executable in three roles". The cost: two files to ship, and the updater swaps two
files instead of one.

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
| `mdcap-app shot` | For one capture, then exits | The screen copy, the overlay, annotating in place, copy and save, the HDR check |
| `mdcap-app ui` | Only while the main window is open | The main window: library, editor, trim, settings |
| `mdcap-app record` | For one recording | Capture session, encoder, sound, muxer. Separate so that the interface dying cannot end a recording, and a driver fault in the encoder cannot take the resident program with it |
| `mdcap-app codec` | On demand, exits when idle | WebP, AVIF and JPEG XL encoders, animated WebP, later a recognition model. The only place third-party encoder code runs |

**The standby child.** Decision of 2026-12-04, from S1. The resident keeps one `mdcap-app shot`
started and asleep on an event, with no window, device or bitmap yet; measured at about 1.5 MiB
private and 0 ms of processor time over 60 seconds. The hotkey wakes it. When it exits, the
resident starts the next one (from exit to ready: 20.75 ms median, measured). A hotkey in that
gap falls back to a plain start of a new child (66 ms median to visible, measured, against 54 ms
from a ready child). The memory a capture used is returned by the child exiting; S1 showed that
this is the only way it comes back: in one process, 56 to 67 MiB stayed committed after any
capture, by GDI or by the GPU, and trimming the working set did not lower it. The cost: a second
process alive all day, and a capture that cannot share memory with the next one.

Pins outlive the capture that made them, so they are held by one more role, `mdcap-app pin`: a
single process for all pins, started with the first pin and gone with the last (decision of
2026-12-04; its memory at rest is not measured yet). With no pin on screen it does not exist.

They talk over named pipes with a small framed protocol and shared memory for pixels, as the
toolkit's `mdshared-md-engine` and its proto crate do. Every request has a time limit; a helper
that does not answer is ended and started again.

### Crates

```
mdcap/
  crates/
    mdcap-model      no system calls: selection geometry, snapping, annotation objects and their
                     text format, undo, the library's journal, limits, name templates, key table,
                     the patterns for sensitive text, the QR reader, frame joining for scrolling
    mdcap-draw       objects, overlay controls, strip, timeline drawn with the toolkit's Painter;
                     pixel tests as the toolkit does them
    mdcap-capture    the system's edge: GDI screen copy, DXGI duplication, Windows.Graphics.Capture, pointer,
                     window and element rectangles, HDR conversion
    mdcap-media      the system's edge: Media Foundation encoders and decoder, WASAPI loopback,
                     the fragmented MP4 muxer (the muxer itself is pure and tested without a GPU)
    mdcap-codec      the helper's side: the third-party encoders, each behind a feature
    mdcap-proto      frames of the pipes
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
| Used for | The frozen picture on the hotkey | The HDR original, taken behind the overlay | Recording; live mode; "window alone"; following a window |
| Why | Needs no GPU device, so it is fast from a cold process: pixels held 29 ms, visible 54 ms after the key (medians of ten, all ten under 60 ms, measured on a busy PC) | Gives the whole composed desktop in floating point, and the pointer separately | Per-window capture, excludes our own windows, steady frame delivery |
| HDR | 8 bits; exact for SDR content on the HDR display (98,304 of 98,304 channels, measured) | Floating-point output | Floating-point output |

Decision of 2026-12-04, from S1, which the owner can overturn: **the frozen picture is a GDI
copy**. Draft 2 planned duplication on the key. S1 measured creating the Direct3D 11 device alone
at 120 to 170 ms (one outlier at 309 ms), so a device made on the key cannot meet the 60 ms
target; keeping one ready met it but held 54 to 154 MiB while idle (measured), against the idle
requirement. The cost of GDI: the frozen picture is SDR, the HDR original comes later and only
when the screen did not change (see [Colour and HDR](#colour-and-hdr)), and live mode waits for
the device.

The GPU device and the duplication are created by the `shot` child behind the overlay (ready
about 250 to 270 ms after the key, measured) and go when the child exits, so an idle mdcap holds
no device and no capture session and costs the compositor nothing (see
[Idle in the tray](#idle-in-the-tray)). If the device or duplication fails (a display driver
without it, a remote session, the secure desktop: S1 saw access denied there), the capture is
SDR only and its record says why.

Windows.Graphics.Capture worked in the owner's session in S4 (203 AV1 frames in a three-second
recording); in the spike's sandbox it failed, which was a limit of the sandbox.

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
- **The GPU composition path of draft 2** (the capture as a texture, dimming in a shader,
  controls as small textures) becomes an optional later step, for the overlay's later frames once
  the device is up, if the layered windows prove too slow or too plain. It is not the base, and
  nothing in M1 depends on it.

The recording frame, the bar, pins and notices are small windows; they are drawn by the painter
and presented as layered windows with per-pixel alpha.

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
up; any other key still goes to the application underneath. If a key
cannot be registered because another program holds it, the overlay's tooltip for that action
shows the next free alternative.

Typing a Text annotation is different: text needs the real keyboard path (dead keys, the emoji
panel, input methods), so at the first character the overlay becomes the active window, the
toolkit's `textarea` takes the typing, and when the text is committed the window that was active
before is made active again. The picture was taken long before, so nothing in it changes.

### Clipboard

Written by hand in the toolkit's `cf_html` pattern (roadmap L9): a pure module that builds the
bytes of each format (tested without the system), and a thin system edge that opens the
clipboard with retries, sets the formats and checks that the clipboard's sequence number moved.
No delayed rendering: the data is complete on the clipboard at once, so it is still there after
mdcap exits.

### Threads

| Thread | Work |
|---|---|
| Resident (`mdcap.exe`, its only thread) | The message loop: hotkeys, tray, notifications, starting and waking children. Never blocks |
| Interface (each `mdcap-app` role) | The window loop and drawing; in `shot`, the GDI copy on the key, before any window. Never blocks: no file, no clipboard wait, no call into another program |
| Capture (`shot`, `record`) | The GPU device, duplication and Windows.Graphics.Capture, created behind the overlay; the HDR check |
| Library | The journal and files; one writer, so order is certain |
| Workers | The toolkit's `pool`: PNG encoding, thumbnails, recognition, UI Automation queries, helper requests |

### Toolkit

**Used as it is** (in `mdcap-app` only; the resident uses none of the toolkit): `host` (main
window), `menu` (menus inside the app's windows), `settings` (inline form), `colour_picker`,
`textfield`, `textarea`, `controls`, `segments`, `dropdown`, `toggle`, `slider`, `tooltip`,
`overlay` (bubbles, sheets), `sections` and `grid` (the library), `thumbs`, `picture`, `dnd`
(inside the window), `notify`, `anim`, `focus`, `keys` and `commands` (the key table), `a11y`,
`single` (one instance), `updater`, `pool`, `job`, `fmt`, settings file layer.

**Missing, written in mdcap first, offered upstream after:**

| Piece | Roadmap | Note |
|---|---|---|
| Pictures on the clipboard, file lists on the clipboard | L9 | As decided there: hand-written formats |
| Dragging files out to other programs | L8 | An OLE drag source |
| Global hotkeys: register, conflicts, re-register after sleep and after Explorer restarts | none yet | Model (key table, conflict report) apart from the system edge |
| Windows that never take focus (overlay, pins, notices) and their layered present | W1b in part | The host runs one window; these are not hosted windows |
| JPEG encoding | none | Beside the PNG writer in `mdshared-text` |
| Icons: arrow, shapes, pen, marker, step, callout, blur, spotlight, loupe, ruler, eyedropper, crop, star, camera | - | Added to `glyph` in the toolkit's 16 px grid style |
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
- Hotkeys are `RegisterHotKey` registrations: the system wakes mdcap only when one is pressed.
  **A low-level keyboard hook is ruled out for the resident program**, because a hook runs our
  code on every key the user types in any program. This settles part of open question 1: the
  hook route (b) is no longer the assumed one.
- Checking that the hotkeys are still ours is driven by events, not by a clock: the system's
  messages for resume from sleep, session unlock and the taskbar being created again.
- No file watching. The library is cleaned at start-up and after a capture, never on a schedule.
- The update check runs once at start-up and otherwise only when asked.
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
  (medians, measured) but held 54 to 154 MiB all day. **The design does not keep one**; the GDI
  copy meets the 60 ms target without it (see [Capture](#capture)).

Both are measured, not assumed: a test starts mdcap, leaves it idle for ten minutes and fails if
the resident or the standby child used any processor time or grew.

## Budgets

Targets, with what the spikes measured on the owner's PC beside them. Spike numbers are from
spike programs on a PC in normal use with other spikes sharing the GPU, not from mdcap itself;
each is to be measured again on the real programs, and checked in CI where a GPU is not needed.

| What | Target | Measured in the spikes |
|---|---|---|
| Hotkey to pixels held | 30 ms | 29 ms median, 32 ms max, ready standby child (S1) |
| Hotkey to overlay visible | 60 ms (Snipping Tool: several hundred) | 54 ms median, all ten under 60 ms, ready standby child; 66 ms median when no child is ready (S1) |
| Hotkey to HDR original checked | none set | not measured: the float frame did not arrive in S1 |
| Selection released to clipboard filled | 100 ms for a 3440 x 1440 PNG | not measured |
| Idle: processor | zero processor time over ten idle minutes | 0 ms over 60 s, resident and standby child (S1); ten minutes not measured |
| Idle: memory | under 10 MB private memory; no GPU device, no window bitmap, no fonts held | about 2.5 MiB resident with icon, about 1.5 MiB standby child (S1) |
| Recording at 3440 x 1440, 143 frames a second | no dropped frames; under 5 % of one core outside the encoder | one minute: AV1 and H.264 no drops, HEVC 360 dropped; 5.44 % and 5.47 % (S4); ten minutes not measured |
| Start at sign-in to hotkeys live | under 300 ms | not measured |
| Executables | under 6 MB together without the helper's encoders | not measured |

## When things go wrong

| Failure | What mdcap does |
|---|---|
| A hotkey is held by another program | Says which key at start-up and on the tray; offers another key; checks again after sleep, unlock and an Explorer restart |
| The GPU device or duplication fails, or the screen changed before the float frame | The capture is the GDI copy, SDR only; the record says why |
| No standby child is ready when the key is pressed | A child is started at once (66 ms median to visible, measured) |
| The AV1 or HEVC Video Extensions are missing | Recording in that codec still works; the trim editor says that playback needs the extension and offers H.264 for exports |
| The `shot` child crashes | The resident starts the next standby child; whatever the child had written to the library stays |
| The clipboard is held by another program | Retries for a second, then a notice names the holder with "Try again"; the capture is in the library regardless |
| The folder cannot be written (full, removed, no permission) | The library still has it; a notice gives the reason and "Choose another folder" |
| The library's disk is full | Cleans to the limit first; if still full, captures go to the clipboard only and the tray says so |
| The helper crashes or stalls | Ended and restarted once; the export is offered again; PNG and JPEG never depend on it |
| The encoder fails in mid-recording | The file is closed at the last whole piece; the notice says how much was kept |
| mdcap crashes | The toolkit's crash report; at the next start the journal is replayed, unfinished recordings are offered, hotkeys are taken again |
| mdcap is not running when the key is pressed | Windows' own tool answers if its binding was left on; otherwise nothing. A scheduled task restarts mdcap after a crash (open question 9) |
| UI Automation does not answer | Windows only, no elements, after 150 ms; asked again in the background |
| A protected window or the secure desktop | Black, as Windows makes it; the notice explains |

## Spikes: what must be proved first

Small programs run on the owner's PC before the real work, because the design rests on them.
All five were run on 2026-12-04; their reports are `spikes\s1-overlay\REPORT.md` to
`spikes\s5-sound\REPORT.md`.

| | Question | Passes when | Status |
|---|---|---|---|
| S1 | Can the desktop be copied on a hotkey and shown frozen in a window that is never active, fast, with the application underneath undisturbed? | With the toolkit's frost example as the target: its acrylic stays drawn through hotkey, selection and close; its menu stays open; hotkey to visible under 60 ms; keys work through `RegisterHotKey` over a normal and an elevated window | **Passed in part.** Failed with duplication on the key (140 to 150 ms to visible, medians); passed with a GDI copy in a standby child (54 ms median). The foreground window never changed in 14 overlays. The HDR check behind the overlay is unmeasured (no float frame arrived). Left for the owner by hand: frost acrylic, menu open underneath, keys over a normal and an elevated window, the saved PNG against the frozen selection |
| S2 | Is the HDR path exact? | On the owner's HDR display: an SDR test card captured and converted comes back identical byte for byte; an HDR test picture round-trips through JPEG XR; the frozen overlay cannot be told from the live screen | **Passed in part.** Card byte for byte; JPEG XR bit exact apart from the sign of zero. The overlay against the live screen was measured bit-equal for the GDI picture in S1, not judged by eye. Left: auto colour management, Night light, other SDR white levels, real HDR content on screen; looking at the saved pictures against the screen |
| S3 | Can `Win+Shift+S` and `Win+Shift+R` be taken reliably? | One of the three routes works after sign-in, sleep, unlock and an Explorer restart, with the side effects known | **Passed in part.** Route (a) freed all four keys in the owner's test (open question 1). Left for the owner by hand: sleep, lock, Explorer restart and sign-in with `watch` running; a real Print Screen press; whether `open-search` opens Start search; undoing the takeover |
| S4 | Does the hardware AV1 encoder hold 3440 x 1440 at 143 frames a second through Media Foundation, and does the fragmented file survive the process being killed? | Ten minutes with no dropped frame; the file of a killed recording plays to its last second | **Passed in part.** One minute: AV1 and H.264 no drops, HEVC 360 dropped (none in a 15-second repeat). Killed files played to 6.000 s on all three codecs. Left for the owner: the three ten-minute runs; the hand-written muxer's matrix against the real encoder and players (running) |
| S5 | Does per-process loopback record one application's sound only, in step with the picture? | A clip of a browser tab playing a click track: no other program's sound, and sound and picture within 20 ms | **Passed in part.** Two test tones: other tone 76 dB down, click offsets within 20 ms. The system-mix capture had a discontinuity in every run. Left for the owner by hand: a browser tab with a visible click track and another program making sound, checked for isolation and picture alignment |

## Milestones

| | Contains | Usable for |
|---|---|---|
| M0 | The five spikes. **Done** apart from the hand checks listed in the Status column under [Spikes](#spikes-what-must-be-proved-first) | Deciding what stays in the design |
| M1 | First, as its first proof: the HDR-original check behind the overlay (a float frame arrives on a still desktop, the overlay stays out of it, and what it costs). Then: the lean resident `mdcap.exe` with the standby `shot` child, tray with the native menu, hotkeys, the GDI-first frozen overlay, rectangle, window and full screen, copy and save, the library's journal, pictures on the clipboard, the notice pill | Daily screenshots instead of Snipping Tool |
| M2 | Annotation on the overlay (baseline tools), the main window with strip and editor, re-editing, the folder copy, drag out, copy as file, path and link | Bug reports with arrows |
| M3 | Recording: region, window, screen; AV1, HEVC and H.264; sound; the bar; the crash-safe file; trim and export to MP4 | Bug clips |
| M4 | Elements, freeform, last region and presets, delay, pins, the pointer layer, live mode; redaction, steps, callouts, spotlight, magnifier, measure | The full overlay |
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
   Win+Shift+R, Win+S and Win+R. Route (a) is the decision. Still to test: that the
   registrations survive sleep, lock and an Explorer restart, and that a real Print Screen press
   reaches mdcap.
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
7. **Library limits.** Assumed: 90 days, 20 GB, unused captures 1 day.
8. **Name template and folders.** Assumed as written under "The folder copy".
9. **Starting and staying up.** Assumed: starts at sign-in (a Run key, switchable), one instance,
   and a scheduled task that restarts it if it dies.
10. **Installer.** Assumed: a per-user installer and a portable zip, the toolkit's updater against
    GitHub releases.
11. **Snipping Tool itself.** Assumed: left installed, its keys taken; an option restores them.
12. **Sound in a region recording with "one application".** Which application: assumed, the one
    owning most of the region when recording starts, shown on the bar and changeable there.
13. **Pins across restarts.** Assumed: off.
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
