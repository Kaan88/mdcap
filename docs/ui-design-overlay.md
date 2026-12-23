# mdcap: outside the main window, designed (2026-12-23)

Phase two of the UI design: the capture overlay, the recording frame and bar, the quiet flow's
card, the notices, pins and the tray. Phase one (`docs/ui-design.md`) is the main window; its
foundations (type, spacing, radii, the accent, the dock) hold here and are not repeated.

All measures are logical pixels. Every picture named here is drawn by `mockups/` with the
toolkit at mdcap's pin, on a made-up 1440 × 810 display:

```
cd mockups
cargo run                      # out/<nn>-<screen>-{light,dark}.png; these are 40 to 72
cargo run -- --only record     # only screens whose name contains the word
cargo run -- --scale 2         # the same at 200 %, in out/2x/
```

"Light" and "dark" are the user's theme and a desktop to match; `48-selected-cross` crosses
them (light panels over a dark desktop, and the reverse), because the theme and what happens
to be on the screen are not the same thing. The code of a screen is the reference for anything
a table leaves out: `mockups/src/next/{desk,overlay,rec,quiet}.rs`.

## Settled

| # | Decision |
|---|---|
| O1 | Everything outside the main window is made of four parts: the **frame** (a line round what is being taken), the **tag** (a dark plate naming or measuring something on the desktop), the **dock** (the one panel that hangs on the frame) and the **card** (a capture, small, in the corner). |
| O2 | **Marks have one look, panels have the theme.** Frame, handles, crosshair, loupe and tags lie on pixels nobody chose, so they are the same in both themes: a light line with a dark halo, dark plates with white text. The dock, the bars, flyouts and menus are the toolkit's floating surface in the user's theme. |
| O3 | The frame is the accent's light step (`#56C2D6`) for a screenshot and recording red (`#E5484D`) for a recording, in both themes; 1 thick on the frozen overlay, 2 thick on a live desktop and for a hover outline. |
| O4 | **One dock, one place.** It hangs 10 under the frame, centred on it; over it when there is no room under; inside its bottom edge when there is room on neither side. The recording bar, the text bar and the scrolling bar are the same panel in the same place. |
| O5 | The dock is the editor's dock (S7) with delivery added at its right, and **Copy is its only accent button**, as in the main window (S6). In a recording the one filled button is red: Record, then Stop. |
| O6 | The dock is one row until a tool is chosen. The tools' row is the row next to the frame and never moves; the chosen tool's options open on the side away from the frame. |
| O7 | While aiming, the only chrome is the **mode bar** at the top middle. It goes while dragging and once there is a selection. There is no line of key hints. |
| O8 | Nothing here takes focus (rule of FEATURES.md); every control has a key that works without focus, and the keys of DESIGN.md are unchanged. |
| O9 | A tag is never a control, with two exceptions that say so in their words: a problem notice's action and the size tag (a click types a size). |

## The idea

**The frame is the instrument.** A capture tool is used for a second at a time, hundreds of
times; what the eye needs is the edge of what it is taking and one place to finish. So there is
one frame, and everything hangs on it: its size on a tag at its corner, its tools and its one
finishing button on a dock under it. The frame turns red and stays on the live desktop for a
recording, with the same dock under it shrunk to time, pause and Stop. When the capture is done
without a dock (the quiet flow), the capture itself is the control: a small card in the corner.

That the dock is the editor's dock is the link to the main window: the overlay is the editor
with the desktop for a stage.

## Foundations (additions to phase one)

### Marks

| Part | Look | Drawn by |
|---|---|---|
| Dimming | black at 45 % over the frozen picture; none on a live desktop | the overlay's layered window (as today); 42 % becomes 45 % |
| Frame | a line of the frame colour just outside the rectangle, and a 1 px black line at 38 % outside that | `mdcap_draw` (`Painter::fill_a`) |
| Paused or unplaced frame | the same line dashed 6 on, 5 off, white over black at 45 % | `Painter::stroke_path_dashed` |
| Handles | eight dots on the frame line: corners radius 5, edge middles radius 4; white, a 1 px dark rim, the frame colour inside (radius − 1.75). No middles on a side under 56; corners only under 24 | `mdcap_draw` |
| Crosshair | a white hairline at 72 % and a black one at 42 % beside it, across the display, with a gap of 7 round the point | `mdcap_draw` |
| Tag | `#111214`, radius 5, 24 high, 9 at the sides, a 1 px white edge at 16 %; text 12 Semibold white, second words 12 Regular `#B9BEC6`, 7 between pieces | `mdcap_draw` (new: `tag`) |
| Notice | a tag 32 high, radius 16, 14 at the sides, with the soft shadow | the same |

A tag over a rectangle sits 7 above its top left corner, 1 left of it; when the rectangle
starts within 35 of the display's top it sits inside, 8 from the corner.

### Panels

| Part | Look |
|---|---|
| Panel | `pal.popup`, radius 10 (docks and bars) or 8 (flyouts, the strip), a 1 px edge (`#B9BFC9` light, `#4A4D55` dark), `soft_shadow` 0 8 24 at 42 % and 0 1 3 at 34 %, strength 0.6 light and 1.0 dark |
| Cell | 36 × 36, radius 7, icon 16: plain, hover (`pal.hover`), chosen (accent tint, icon in the accent), chosen in a recording (red tint), off (`pal.faint`, no box) |
| Value cell | 32 high, radius 6: optional icon, the value in 13, optional chevron 12; 10 at the sides |
| Divider | 1 × 20, `pal.popup_line`, 4 each side |
| Filled button | the toolkit button, 32 high: accent (Copy, Done, Copy text) or recording red (Record, Stop) |

Why panels keep the theme: they are mdcap's own surfaces and should look like its window. Why
their edge is stronger than in the window: a light panel over a white page and a dark one over
a black editor both need it (`48-selected-cross`).

High contrast: marks stay as they are (white and black already); the frame is the system's
Highlight; panels take the toolkit's high-contrast palette, with an edge and no shadow.
Reduced motion: every fade and slide below is a cut. Text at 125 to 200 %: tags and panels
grow with the text (height = line + 2 × 6 for a tag, cells stay square at the row's height).

## a. Aiming

Mockups: `40-aim`, `41-aim-window`, `42-aim-drag`.

| Part | Place and size | Notes |
|---|---|---|
| Dimmed desktop | whole display | The thing under the pointer is left bright |
| Hover outline | frame, 2 thick, round the smallest verified part, or the window | A tag over its corner: the part's name (or the program's for a window) and its size in device pixels |
| Crosshair | through the pointer | The pointer is the crosshair; no arrow is drawn |
| Loupe | 11 × 11 pixels at 12 each (132), radius 6, on a dark plate (3 round it), 22 right of and under the pointer; the middle pixel ringed black and white | Under it, 30 high: a swatch 14, the hex in mono 12, the position right-aligned in 11. Moves to the side with room; hidden while dragging, with a selection, and on a live desktop (as DESIGN.md) |
| Mode bar | panel 44 high, radius 10, centred, 12 from the top of the display the pointer is on | Fades in 120 ms after the first frame (it needs the fonts); fades out when a drag starts or the pointer comes within 24 of it while dragging; gone with a selection. Where the pointer rests on its place it waits until the pointer has left it: a click there is meant for the window under it |

Mode bar, left to right:

| Item | Shows | Key | Does |
|---|---|---|---|
| Region | icon and its name while chosen | (default) | Drag a rectangle; a click takes the outlined part or window |
| Window | icon | `W` takes the window under the pointer at once | As a mode: only whole windows are outlined |
| Screen | icon | `F` (twice: all displays) | Takes the display the bar is on |
| Freeform | icon | `O` | Draw an outline |
| Scrolling | icon | `S` on a selection | What is selected is scrolled at once (see g.). Off in a recording, as Freeform is |
| Size | icon; the size and a tint once one is set | `1` to `9`, `L` last region | Opens the sizes (see e.) |
| Delay | icon; "3 s" and a tint once set | | Off, 3, 5, 10 seconds (see f.) |
| Picture / video | a switch of two, 76 × 30 | `Win+Shift+R` opens the overlay as video | Video turns every frame and chosen cell red, turns Freeform off, and the selection gets the recording bar |

The chosen mode carries its name so the bar says what a drag will do; every other item names
itself and its key in a tooltip ("Whole screen · F"). `Tab` (live), `P` (pointer) and `C`
(copy the colour) keep their keys and have no button: they are for people who know them.

Dragging (`42-aim-drag`): only the frame, the crosshair and the size on a tag 14 right of and
under the pointer. An edge the corner snapped to is drawn 40 past the frame's corners in the
frame colour at 50 %, so a snap can be seen and `Ctrl` (no snap) has a visible effect.

## b. After the selection

Mockups: `43-selected`, `44-selected-tool`, `45-selected-low`, `46-selected-tiny`,
`47-selected-screen`, `48-selected-cross`.

| Part | Place and size |
|---|---|
| Frame | 1 thick, with the eight handles |
| Size tag | over the top left corner: "780 × 352" in device pixels. A click (or typing digits) edits it: `1280x720`, `Enter` |
| Dock | 44 high, radius 10, 10 under the frame, centred on the selection, kept 8 inside the work area |

The dock, left to right (groups parted by dividers):

| Group | Items |
|---|---|
| Select | Move and resize `V` (chosen at rest) |
| Draw | Arrow `A`, Rectangle `R`, Ellipse `E`, Pen `D`, Highlighter `H`, Text `T` |
| Mark | Step `N`, Callout `B`, Redact `Shift+X`, Spotlight `G`, Magnifier `M` |
| More tools | Measure, Line, Window alone `A` (window shots) |
| History | Undo `Ctrl+Z`, Redo `Ctrl+Y` |
| Deliver | Copy text `Ctrl+T`, Pin `Ctrl+P`, Drag out, Save `Ctrl+S`, **Copy** `Enter` (accent, with its word), More, Close `Esc` |

More: Save as… `Ctrl+Shift+S`, Copy as a file, Copy path, Copy Markdown link, Scrolling
capture `S`, Open in mdcap `Ctrl+E`, Show the pointer `P`, Discard `Shift+Esc`.

Width 902 with everything; when the work area is narrower than that plus 16, the Mark group
goes behind More tools (713), as in the editor. Delivery never folds.

States and rules:

- **At rest** the dock is one row (`43`). Choosing a tool, or selecting an object, opens the
  options row (40 high, the same parts as the editor's: name, colours, widths, ends; Duplicate,
  Send backward, Bring forward, Delete at the right). It grows 120 ms; the tools do not move.
- **Side.** Under the frame when 102 (10 + 44 + 40 + 8) is free under it; else over it; else
  inside, 16 above the selection's bottom or the work area's, whichever is higher. Room is asked
  for both rows, so the dock never changes sides because a tool was chosen. Under the frame the
  options are the lower row (`44`); over it and inside, the upper (`45`).
- **Tiny selection** (`46`): the dock keeps its width and is pushed in from the display's edge;
  handles keep to the corners; the tag stays above.
- **Whole display** (`47`): no dimming; the frame is drawn 2 thick inside the display's edge;
  the tag inside the top left ("1440 × 810 · Display 1"); the dock inside, 16 above the
  taskbar.
- Tooltips are the toolkit's (`Bubble::tip`), on the side away from the selection.
- A press on the dock that hits no item does nothing (as today).

## c. Text on the overlay

Mockup: `49-text`. `Ctrl+T` or the dock's Copy text.

| Part | Look |
|---|---|
| Words | Nothing is drawn on them. The pointer is the text pointer over a word; a drag selects in reading order with `pal.selection`-like blue at 34 % |
| Sensitive piece | amber `#F2A31B` at 26 % with a 1 px `#C27A00` outline, radius 3, 3 round the words (the main window's look) |
| Code | the frame, 2 thick, 3 round the code. A click opens its flyout |
| Code flyout | panel radius 8, 292 wide, 12 beside the code: "Link in the QR code", the whole address in mono 12 on as many lines as it needs with the host in `pal.text` and the rest muted, then Copy and Open. Text that is not a link has Copy only |
| Text bar | takes the dock's place: Back, "Text", "94 words · English", then an amber dot, "3 look sensitive", **Redact 3**, then **Copy text** (accent), Close |

- Copy text copies the selected words, or all of them when none are selected, and closes with
  the notice "Copied text".
- Redact 3 puts three redactions on the picture as one undo step, leaves text mode with the
  Redact tool chosen and shows "3 redacted · Undo". A piece whose place is uncertain is not
  redacted: the bar then reads "2 of 3 redacted", and the third stays outlined.
- While recognition runs the bar reads "Reading…" with the toolkit's indeterminate line under
  it; it can fail into "No text found" or "Text recognition stopped" with Try again.
- `Ctrl+A` all, `Ctrl+C` copy, `Esc` or Back leaves.

## d. Freeform

Mockups: `50-freeform-draw`, `51-freeform`. `O`, or the bar's Freeform.

- Drawing: the whole display stays dimmed; the outline is the frame line 2 thick with a dark
  line under it; a white dashed line (5 on, 4 off) runs from the pointer back to the start,
  which is a dot; the bounding size follows the pointer on a tag.
- Released: the outline closes along the dashed line; the inside is bright; the box the picture
  will be saved as is a white dashed hairline with the four corner handles; the tag reads
  "500 × 220 · outside transparent"; the dock hangs on the box.
- A handle scales the outline with its box; drawing again replaces it; `Esc` goes back to
  drawing.

## e. Sizes

Mockups: `52-presets`, `53-preset-place`.

The bar's Size opens a menu (toolkit `menu::Menu`): Any size (ticked) / the fixed sizes and
then the ratios kept in Settings, each with its number key as the hint / Last region `L` /
Edit sizes… (opens Settings).

- A fixed size hangs on the pointer by its middle, bright in the dimming, with the tag
  "800 × 600 · Click to place"; it snaps as a dragged corner does; a click places it and the
  dock appears. The bar shows the size tinted while it is on; pressing it again returns to Any
  size.
- A ratio makes every drag keep it; the tag adds the ratio ("960 × 540 · 16 : 9").

## f. Delay

Mockup: `54-delay`. From the bar's Delay, the tray, the main window's Capture menu, or a key.

- The desktop stays live and nothing covers it, so a menu can be opened in the wait.
- The countdown pill: a dark plate 40 high, radius 20, 16 from the top right corner of the work
  area of the display that will be taken; a ring (radius 12, 2.5 thick) that empties, the
  seconds in it, "Screenshot in 2 s", "Esc cancels". Click-through, never active, left out of
  the capture. At zero it goes one frame before the copy is taken.
- With "select after a delay" the overlay opens at zero as in a.

## g. Scrolling capture

Mockups: `55-scrolling`, `56-scrolling-trouble`, `57-scrolling-done`. `S` on a selection, or a
selection made with Scrolling chosen in the mode bar.

| Part | Look |
|---|---|
| Frame | the screenshot frame, 2 thick, on the live desktop; the tag has the scroll icon and the size so far ("400 × 1,180") |
| Strip | a panel 92 wide (plus 4 round), as tall as the region, 14 to its right (left when there is no room): the joined picture so far at a fixed width, growing downward and scrolling once it is taller than the strip; the window's present place outlined in the accent |
| Bar | the dock's place, centred under region and strip: scroll icon, "Scrolling capture", "Scroll the page · Enter when done", **Done** (accent), Close |

- **Trouble** (two frames did not overlap: scrolled too fast, or the page moved by itself): the
  frame turns amber, the strip marks the last joined line in amber with "joined to here", the
  bar reads "Lost the place · Scroll back up a little". Coming back to the line joins again and
  everything returns to the accent. Done still works: it keeps what is joined.
- **Finished** (`57`): the overlay freezes and dims; the joined picture is shown whole, fitted
  to the work area, with the frame and its tag; under it the dock in its delivery form: Edit,
  Copy text, Save, **Copy**, More, Close. A tall picture is not marked up in place: Edit opens
  it in the main window.
- The automatic mode (mdcap turns the wheel itself) has no design yet. Until it has one it is a
  quiet word, **Auto** (`A`), before Done.
- What is missing of a page (the disk or the page was full, the place was lost at the end) stands on
  the finished page's tag, after a warning sign.

## h. Recording

Mockups: `58-record-choose` to `65-recording-screen-rest`.

**Choosing** (`58`): aiming is a. with the switch on video. The selection has the red frame,
handles and a tag with a red dot. The bar under it:

| Item | Values | Notes |
|---|---|---|
| Sound | System sound, one program's name, Off | menu |
| Pointer | on, off | a toggle cell |
| Rate | 30, 60, 120, the display's ("143 fps") | menu |
| Countdown | "3 s" on, off | a toggle cell |
| Format | H.264, HEVC, AV1 | only the ones this PC can encode; the cell is absent with one |
| HDR | on, off | only on an HDR display with a format that carries it |
| **Record** | | red, `Enter` |
| Close | | `Esc` |

The last choices are kept. A choice that cannot be honoured says why in its tooltip and shows
what will be used instead ("HEVC is not available here: H.264").

**Countdown** (`59`): the frame goes 2 thick; a dark disc 88 across in the region's middle with
the digit in 40 Semibold and a red ring (radius 38, 3 thick) emptying; "Esc cancels" on a tag
12 under it. The bar is gone.

**Recording** (`60`): the desktop is live. The frame is red, 2 thick, just outside the region.
The bar, 10 + 2 under it:

| Part | Look |
|---|---|
| Dot and time | a red dot radius 5, the time in mono 13 ("0:41", "1:02:07") |
| Sound | the speaker and the toolkit's level meter, 40 × 4; muted icon and an empty track when sound is off |
| Pause | a cell; while paused it is Resume, chosen |
| **Stop** | red, with its word and a square |
| Discard | a cell with the bin |

The time's tooltip has the rest: "800 × 450 · 60 fps · HEVC · 12 MB".

- **Paused** (`61`): the frame is dashed white; the dot is a hollow ring; "Paused" follows the
  time; the meter is still.
- **Discard** (`62`): the bar's content gives way to "Discard this recording?" **Keep**
  **Discard** (the toolkit's destructive button). `Esc` keeps.
- **Sound lost** (`63`): "No sound from Reel" in amber after the time, the muted icon in amber.
  The other warnings of `record/ui.rs` use the same place: "Sound started late", "Reel closed",
  "Paused: window hidden", "HDR turned off: saved".
- **Whole display** (`64`, `65`): no frame. The bar is a pill (radius 22) 8 from the top
  middle; two seconds after the pointer leaves it shrinks to a dot and the time (26 high) and
  opens again under the pointer.
- **Finished**: the trim view opens (phase one), or with "Stop without opening" the corner card
  shows the clip (`68`).
- The tray icon is a red plate with the time while recording.

## i. The quiet flow and notices

Mockups: `66-card`, `67-card-hover`, `68-card-recording`, `69-notices`.

**The card.** The capture, fitted into 232 × 148, radius 6, a 1 px white edge with a dark
hairline round it and the soft shadow, 16 from the right and bottom of the work area of the
display under the pointer. Slides up 8 while fading in, 160 ms.

| State | Shows |
|---|---|
| Rest | a tag at the bottom left: a tick, "Copied", "Saved". Goes after three seconds |
| It came up under a resting pointer | as at rest; presses go through it until the pointer has been elsewhere |
| Pointer over it | stays (20 seconds without a move, then its three seconds run); quick actions at the top right (26 square, 30 apart, the library tile's): Edit, Pin, Delete, Close |
| A recording | the tag is a play mark, the length and "12 MB · Saved"; the actions are Open, Show in the folder, Delete, Close |

A click opens it in the main window; a drag takes it out as the saved file; it never takes
focus. A second capture replaces the card. Delete says "Deleted" with **Undo** for five seconds
and deletes then, however long the card was up before. Neither the card nor a notice keeps the
next key from working.

**Notices.** One at a time, 14 right of and under the pointer (the corner card's place when the
card is up), never over the taskbar; 1.6 seconds, click-through, except a problem. A second
problem follows when the first was pressed. The next capture takes a problem's notice away.

| Notice | Words |
|---|---|
| Copied | tick, "Copied", "780 × 352" |
| Saved | tick, "Saved", "Pictures\mdcap", then **Show** |
| Clipboard held by another program | clock in amber, "Clipboard is busy", "Trying again" |
| A failure | warning in red, "Not saved", "The disk is full", then **Save as…**. Stays until pressed or `Esc`; takes clicks. **Open** is there only when the capture is in the library to be opened |
| Nothing under a quiet window key | warning in amber, "No window under the pointer". Goes by itself: no picture anybody wanted is lost |
| The recording did not start | warning in red, "Recording did not start" and why. Stays as a failure does |
| After Redact | tick, "3 redacted", then **Undo** |

## j. Pins

Mockup: `70-pins`.

| State | Look |
|---|---|
| Rest | the picture, a white hairline with the dark halo, the soft shadow. Nothing else |
| Pointer over it | the frame in the accent; quick actions at the top right: Copy, Let the mouse through, More, Close; the zoom on a tag at the bottom left while it is not 100 % or the wheel is turning |
| Mouse passes through | no shadow, the frame dashed, a lock on a tag at the top right; the opacity it was given (55 % in the picture). Unlocked from the tray's Pins |

More: Save as…, Open in mdcap, Opacity (100, 75, 50, 25), Actual size, Close all pins.
Keys with the pointer over a pin are DESIGN.md's (wheel, `Ctrl`+wheel, double click, `Esc`).

## k. The tray

Mockups: `71-tray`, `72-tray-recording` (drawn with the toolkit's menu; the real one is
Windows' own).

| Idle | While recording |
|---|---|
| Screenshot `PrtSc` | Stop recording `Win+Shift+R` |
| Whole screen | Pause (Resume) |
| Screenshot in 3 seconds | Discard… |
| Last region again `Ctrl+Shift+PrtSc` | |
| Record `Win+Shift+R` | Screenshot `PrtSc` |
| Record the whole screen | |
| Open mdcap | Open mdcap |
| Recent ▸ (five, newest first) | Recent ▸ |
| Pins ▸ (Unlock all, Close all, each pin) | Pins ▸ |
| Pause the keys (a tick) | Pause the keys |
| Settings | Settings |
| Quit mdcap | Quit mdcap |

A left click opens mdcap; a double click is not used. Hints show the keys set in Settings. The
icon is the logo's aperture in the taskbar's ink; a red plate with the time while recording; a
small amber dot at its corner when something needs attention, and that thing is then the
menu's first row ("Print Screen is taken by another program…").

## Keyboard

Nothing changes: every key of DESIGN.md ("Keys while selecting", "After the selection",
"Annotating", "Recording") does what it did. This design adds no key. Tooltips name the key of
every item that has one.

The recording bar still cannot be reached by keyboard (it takes no focus): `Win+Shift+R` stops,
and the tray has Stop, Pause and Discard as rows.

Screen readers: each panel is a window with a name that lists its controls, as `record/ui.rs`
does today ("mdcap recording controls: Pause, Stop, Discard"); the dock's is "mdcap capture
tools", the mode bar's "mdcap capture modes". A notice is announced as a status.

## Microcopy

- Sizes are "780 × 352" (the multiplication sign, device pixels), times "0:41".
- A tag names, it does not explain: "Orders by day 528 × 232", never "Click to capture this".
  The two that instruct are the ones where nothing else can: "Click to place", "Esc cancels".
- Buttons are one word: Copy, Save, Done, Record, Stop, Keep, Discard, Open, Show, Undo.
- Trouble says what happened and what to do: "Lost the place · Scroll back up a little",
  "Not saved · The disk is full · Save as…".
- Not written anywhere: "Drag a rectangle. Click the outlined window…" (the old hint line).

## Which part draws each piece

| Piece | Drawn by |
|---|---|
| Dimming, the hole, the frozen picture | the overlay's two windows, as today |
| Frame, handles, crosshair, loupe, tags, notices, countdown disc and pill | `mdcap_draw` (sprites), with `Painter::fill_a`, `rbox`, `ring`, `arc`, `stroke_path_dashed`, `soft_shadow` |
| Dock: cells, options row | `mdcap_draw::dock`, the main window's, with the look of S7 |
| Copy, Done, Copy text, Keep, Discard, Redact 3, Open | toolkit `controls::button` (`draw_with_icon`, kinds Primary, Secondary, Destructive) |
| Tooltips | toolkit `overlay::Bubble::tip` (`tip_shortcut_beside` to choose the side) |
| Sizes menu, Sound, Rate, Format menus, More | toolkit `menu::Menu` |
| Code flyout | toolkit `flyout::draw_card` with buttons |
| Sound level | toolkit `meter::LevelMeter` and `draw_meter` |
| Reading… | toolkit `slider::draw_progress_indeterminate` |
| Card, pins | the picture and `mdcap_draw` marks; quick actions as in the library tile |
| Tray menu and icon | Win32 |

## What the toolkit lacks, and what it would take

| Lack | In the mockups | It would take |
|---|---|---|
| A button with a caller's fill (recording red) | drawn by hand in `rec.rs` (`red_button`) | a `Kind` or a fill in `button::SurfaceStyle`; small |
| A value cell: subtle button with icon, value, chevron | `desk::value_cell` | the `menu_button` with a leading icon that phase one already asks for |
| A two-way icon switch | by hand in `overlay::mode_bar` | `segments` with icon-only segments at 30 high, if `Segment::with_icon` without a label lays out; else a small addition |
| A dark plate over a picture (tag) | `desk::tag` | belongs in `mdcap_draw`; worth offering upstream with the library's plates, one function |
| A panel edge tuned for unknown ground | `desk::panel` (a stronger edge than `pal.popup_line`) | a second edge token, or keep it in `mdcap_draw` |
| Menus in a window that never has focus | the toolkit menu is drawn; its keys come from mdcap's hook | mdcap feeds `Menu` its keys itself; nothing upstream |
| Dimming with a freeform hole | scan lines in the mockup | the overlay sets a window region from the outline (Win32 `CreatePolygonRgn`); nothing upstream |

## Behaviour that changes against DESIGN.md, and why

| # | Today | Design | Why |
|---|---|---|---|
| 1 | Options row always above the tools | Above when the dock is over the selection or inside it (and in the editor); **under** the tools when the dock is under the selection | The tools must not move under the pointer when a tool is chosen, and nothing should grow over the picture. The owner's "options above" is kept wherever it costs nothing. If he wants it literally everywhere, the fallback is today's dock with both rows always shown |
| 2 | Two rows from the start | One row until a tool or an object is chosen | Most captures are copied unmarked; the second row is chrome nobody asked for yet |
| 3 | Delivery: Copy file, drag, Copy, Save, Close as labelled buttons | Copy text, Pin, Drag out, Save as icons; Copy the one accent button; More; Close as an icon | One primary, as in the main window; places for text and pins, which are being built; Copy as a file moves to More |
| 4 | A line of key hints at the foot | None; a mode bar at the top, tooltips with keys | The hint line is read once and seen ten thousand times. The bar also gives sizes, delay and video a place |
| 5 | Window is a click or `W` | Also a mode on the bar | A button needs something to do when pressed; as a mode it outlines whole windows only |
| 6 | Tip on a plate above the panel's left | The toolkit's tooltip at the item | One tooltip in the whole product |
| 7 | Recording bar: time, size, rate, megabytes, three buttons | Time, sound level, Pause, Stop (with its word), Discard; the facts in the time's tooltip | The bar is on screen for minutes: what is needed is "is it running, is there sound, where is Stop" |
| 8 | Full-screen pill always whole | Shrinks to the time after two seconds away from the pointer | It lies over somebody's work |
| 9 | Notices all fade | A failure stays and carries its way out; the resident is free before it shows | A failure that fades is a lost capture, and one that waits must not cost the next one |
| 10 | Quiet thumbnail: click or drag | The same, plus Edit, Pin, Delete, Close under the pointer; it waits while the pointer is on it | The three seconds should not run out under the hand |
| 11 | Scrolling capture ends in the selection's toolbar | Ends in the picture shown whole with delivery only; Edit opens the main window | A 3,000 px tall picture cannot be marked up on a 1,080 px screen |
| 12 | Selection frame in the theme's accent | One frame colour in both themes; recording choice in red | The ground is the dimmed desktop, not the theme |
| 13 | Dimming 42 % | 45 % | A dark desktop needs the step; measured on the two sample desktops only |

## Not designed here

- The automatic scrolling mode, the pointer layer's editing (it is a toggle here), "window
  alone" beyond its row in More tools.
- Several displays: every rule above is per display (the bar and the pill go to the display
  under the pointer); a selection across two displays was not drawn.
- The first-run moment (taking over Print Screen) belongs to Settings.

## Known flaws of the mockups

- The loupe's pixels are invented, not sampled from the picture under it.
- `69-notices` shows the five notices together; only one is ever up.
- The tray menus are the toolkit's menu standing in for Windows' own.
- The lasso and size icons are first drafts on the 16 px grid.
- Fonts are Inter here; Segoe UI is a little narrower, Cascadia a little wider than the mono.
