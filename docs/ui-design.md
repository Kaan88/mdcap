# mdcap: the main window, designed (2026-12-23)

Phase one of the UI design: the main window (library, editor, recording view, settings, text
mode). The overlay, the recording bar, pins and the tray come in phase two.

All measures are logical pixels. Every picture named here is drawn by `mockups/` with the
toolkit at mdcap's pin:

```
cd mockups
cargo run                      # out/<nn>-<screen>-{light,dark}.png, 29 screens
cargo run -- --scale 2         # the same at 200 %, in out/2x/
cargo run -- --only editor     # only screens whose name contains the word
```

The code of a screen is the reference for anything a table leaves out:
`mockups/src/next/{ds,shell,editor,library,trim,settings,states,text,content}.rs`.

## Settled

Other work can rely on these. Changing one means changing this document first.

| # | Decision |
|---|---|
| S1 | One window, three layers: **chrome** (title row and left column), **card** (the content, its top left corner rounded 8), **stage** (the well a capture lies in). Popups float over all three. |
| S2 | The title row is 40 high and holds, left to right: mark and name, the **search field** (centred), **Capture** (a menu), the gear, the caption buttons. Nothing else is ever written in the title row: no status, no errors. |
| S3 | Four views share the window: **Library**, **Editor** (a screenshot), **Recording** (a recording), **Settings**. Text mode is a state of the Editor, not a view. |
| S4 | The left column is 128 wide in the Editor and the Recording view (the **strip**, owner-selected) and 208 wide in the Library and Settings (a **list**). The card takes the rest. |
| S5 | Every card starts with one bar: 48 high over a capture (the **command bar**), 60 high in the Library and in Settings (the **header**, its title's centre 32 down). What the thing is stands at its left, what can be done with it at its right. The left column's first row shares the bar's centre line: the strip's Library row with the command bar's (y 64), the lists' first row with the header title's (y 72). |
| S6 | **One primary (accent) button a screen**: what the screen delivers. Copy (Editor, Library selection) and Export (Recording), the last button before More at the bar's right end; **Copy text** while text mode is on (in the text bar or the sheet; the bar's Copy is then a secondary); "New screenshot" in the empty library. Never two at once. |
| S7 | The annotation tools are a **dock**: one floating panel centred at the stage's bottom, the tools in its lower row, the chosen tool's options in its upper row. It is `mdcap_draw::dock`, the same panel the overlay puts under the selection. |
| S8 | The picture is fitted with 24 round it and the dock's room under it; it never lies under the dock at Fit. |
| S9 | Status is words in the command bar's second line ("Saved", "Saving…", "Not saved", "View only"). Anything that needs a decision is an **info bar** at the stage's top (toolkit `infobar`). There is no status line at the window's bottom. |
| S10 | The accent is the logo's teal: `#136F84` light, `#56C2D6` dark, through `tokens::accented` (both pass unchanged). The logo itself (`packaging/logo`, the application's icon) is the mark in the title row. Red means recording and is the default annotation colour; amber (the logo's centre) means a star or "looks sensitive". |
| S11 | Spacing is a 4 px grid (4, 8, 12, 16, 24, 32). Text has five sizes (11, 12, 13, 14, 20). Radii: 4 pictures and marks, 5 controls, 8 cards and popups, 10 the dock. |
| S12 | Breakpoints (window width unless said): under 720 the strip goes and Back takes its place; under 820 the Library's and Settings' list goes; a card under 760 drops Save as to an icon. Window height under 600 drops the dock's options row and shortens the timeline. Minimum 560 × 360, default 1120 × 740 (unchanged: it fits a 1366 × 768 screen). |
| S13 | Every feature being built has its place: see "Room for what is coming". |

## Diagnosis of 0.5.0

| What | Why it reads as alpha |
|---|---|
| The title row holds the word "mdcap", then errors and status as they happen | The most stable place of the window is used as a log. |
| "Recent" over thumbnails with `23/12  14:02` under each | A date string carries no meaning a glance can use; program, title and kind are not shown at all. |
| Two rows of about 26 same-weight icons and cells under the title | Tools, options, file actions and the one action that matters (Copy) share a row; nothing leads, and the picture starts 124 px down. |
| A status line for size, format, "Saved" and zoom | Four unrelated facts in a strip of their own. |
| The recording view: a preview, a hand-drawn strip, a slider that repeats it, "Export: 0.000 to 12.345 s (preceding keyframe; audio uses whole packets)" | Internals shown as interface. |
| No empty state, no loading state, no context menus, tooltips only on the toolbar | The window only has its happy path. |
| Layout from per-screen constants | No shared spacing, type scale or surfaces, so screens do not look related. |

## The idea

**The capture on a stage.** The window is the family's shell (title row with search, a left
column on the chrome, a card for the content, as mdmail has), and inside the card everything
gives way to the capture: one quiet bar above it that says what it is and ends in the one thing
people do with it, and the tools in a dock under it, the same bar the overlay shows, so the
editor is the overlay with more room. The library is the same shell with the strip grown into a
list and the captures laid out as rows of their own shapes.

What a person does twenty times a day, and what it takes:

| Job | Path |
|---|---|
| Find the capture just taken | It is the first thumbnail of the strip and the first tile of the library; opening the window shows it. |
| Mark it up | Press a tool key or a dock button, draw. Options are one row above. |
| Copy or drag it out | `Ctrl+C` or the accent button; drag the picture's Drag button (or the tile) into another program. |
| Find an older one | `Ctrl+F`, type a program or a title; or the Library's list (kind, program). |
| Trim a clip and export | Drag the two ends, mark and cut pieces, Export. |

## Foundations

### Surfaces

| Layer | Colour | Used for | Under high contrast |
|---|---|---|---|
| Chrome | `pal.title`; Mica behind it while the window is active (`frost`, as today) | Title row, left column | `pal.title`, no backdrop |
| Card | `pal.page`, edge `pal.line` 1 device px, top left radius 8 | Bars, grid, settings page, panels | the same |
| Stage | `pal.page` mixed with black: 8.5 % light (`#E6E6E6`), 34 % dark (`#151515`) | Behind a capture | `pal.page` |
| Settings card | toolkit `settings` card fill (`pal.field` light, `pal.bar` dark), edge `pal.line`, radius 8 | Groups of rows | toolkit's |
| Floating | `pal.popup`, edge `pal.popup_line`, soft shadow | Dock, menus, flyouts, tooltips | edge only, no shadow |

Why the stage is darker than the card in both themes: most captures are white or near-black;
a mid-dark well with a hairline and a shadow separates both. Light: stage `#E6E6E6` under a
white capture; dark: `#151515` under a `#1E1F24` one. Cards never sit inside cards: a settings
group is the only card on the card.

### Colour roles

| Role | Token | Notes |
|---|---|---|
| Text | `pal.text` | Titles, labels, values |
| Second text | `pal.muted` | Meta lines, counts, captions, day dates. 6.5:1 on the card in both themes, 5.4:1 or more on chrome and stage |
| Faint | `pal.faint` | Disabled glyphs, separators' dots. 3.6:1: never for text that must be read |
| Accent | `pal.accent` (`#136F84` / `#56C2D6`), text on it `pal.on_accent` (white / black) | The primary button, the chosen tool, selection rings, focus, the playing waveform, progress |
| Accent tint | ground mixed with accent: 14 % light, 24 % dark | Chosen tool's cell, selected tile's plate, a toggled icon button |
| Chosen row | chrome mixed with text: 7 % light, 9 % dark, plus a 3 px accent bar | The left list's selected row |
| Hover | `pal.hover` on popups; ground mixed 5 % with text on chrome and card | Rows, tiles, cells |
| Recording, annotation default | `#E5484D` | Playhead, recording marks, the first swatch |
| Star, sensitive | `#F2A31B`; outline `#C27A00` | Star fill and the fill of text that looks sensitive; the deeper amber is its outline (3.6:1 on a white capture) |
| Warning, error | toolkit `infobar` severities | Info bars only |
| Find mark | `pal.find_mark` mixed into the card (55 % light, 45 % dark) | A search word in a tile's two lines |
| Text selection | `pal.selection` at 38 % | Selected recognised text on the picture |
| Marks over a picture | `#111214` at 82 % with white text | Length, HDR, quick actions, the star's disc |

Why teal: it is the logo's ground (`packaging/logo/mdcap-master.png`, `#17758A`), as mdmail's
orange is its icon's, so the window and its taskbar button are one thing. The values:

| Theme | Accent | On the card | On chrome | On the stage | Text on an accent fill |
|---|---|---|---|---|---|
| Light | `#136F84` (the logo's teal a step deeper) | 5.6:1 on `#FBFBFB` | 4.8:1 on `#E9E9E9` | 4.6:1 | white, 5.8:1 |
| Dark | `#56C2D6` (the same hue lifted) | 7.3:1 on `#202020` | 6.5:1 on `#2E2E2E` | 8.8:1 | black, 10.1:1 |

Both are over `tokens::ACCENT_CONTRAST` (4.5:1 against the page), so `accented` leaves them as
written. The logo's own `#17758A` is not used for controls: it is 5.1:1 on the card but 4.4:1
on chrome. Amber `#F2A31B` (the logo's centre `#FFB020`, a little deeper so it holds on white)
is the star and nothing else in the chrome. Sample captures never use teal, so a capture's
content is not taken for the application's marks. Appearance offers "Accent: mdcap / Windows"
for those who want the system's.

### Type

Segoe UI (the toolkit's `Face::Ui`, `Face::Semibold`), Cascadia for `Face::Mono`.

| Size | Face | Used for |
|---|---|---|
| 20 | Semibold | A page's title: the Library's header, a settings page, the selection count, the empty state |
| 14 | Semibold | A capture's title in the command bar, a day's name, "Settings", panel headings |
| 13 | Regular (Semibold when chosen) | Controls, rows, tile titles, menu rows, body |
| 12 | Regular | Meta lines, counts, tile second lines, key caps, dock option names |
| 11 | Regular or Semibold | Day labels in the strip, plates over pictures, list headings, key hints |
| 13, 11 | Mono | Times in the transport, recognised values (IBAN, URL) |

No text is all capitals, and no text is below 11. At Windows text sizes above 100 % all text
sizes scale (`tokens::Sizes::scaled`); bars keep their heights up to 125 % and grow with the
text after that (bar height = text line + 2 × 12); the strip keeps 128, the list grows to 248 at
150 % and above.

### Spacing and sizes

| Measure | Value |
|---|---|
| Grid | 4. Steps 4, 8, 12, 16, 24, 32 |
| Title row | 40 |
| Command bar | 48 |
| Library header | 56 |
| Control height | 32 (toolkit button, icon button); 28 for fields in the title row and drop-downs |
| Icon | 16 in a 32 or 36 cell; 14 over pictures and in the search field; 12 for chevrons |
| Card padding | 16 at the command bar's sides; 24 at the grid's and the stage's sides; 32 on a settings page |
| Between buttons | 4 between icon buttons, 8 between text buttons, a 1 px divider with 8 each side between groups |
| List row | 30 high on a 32 pitch, 8 from the column's sides, icon at 20, label at 38 |
| Strip | 128: thumbnails 104 wide, 12 at each side, 12 between |
| List | 208 |

### Radii, edges, elevation

| Thing | Radius | Edge | Shadow |
|---|---|---|---|
| Thumbnail, tile picture, plate, key cap | 4 | 1 device px, 12 to 16 % of black or white over the picture's own edge | none |
| Button, field, list row, tick | 5 (toolkit) | toolkit | none |
| Card corner, settings group, menu, flyout, info bar, tile plate | 8 | `pal.line` / `pal.popup_line` | menus and flyouts: toolkit |
| Dock | 10 | `pal.popup_line` | `soft_shadow` 0 6 18 at 42 % and 0 1 3 at 30 %, strength 0.42 light, 0.9 dark |
| Capture on the stage | 0 | 1 device px hairline | `soft_shadow` 0 8 28 at 38 % and 0 1 2 at 30 %, strength 0.5 light, 1.0 dark |

Three levels only: flat (everything on chrome and card), lifted (the capture), floating (dock,
menus, flyouts, tooltips).

### Icons

- One set: the toolkit's `glyph` (16 px grid, 1.25 px strokes) plus mdcap's `mdcap_draw::icons`
  for tools, drawn to the same grid and stroke. Icons are outlines; the only filled icon is a
  star that is on.
- New icons this design brought: text mode, drag out and codes are in `mdcap_draw::icons`, where
  the overlay has them too; the library, camera, video, star and annotated marks of the window are
  in `ui/parts.rs`.
- An icon button without a label always has a tooltip with its name and key ("Drag out",
  "Text · Ctrl+T"). A button with a label has a tooltip only for its key.
- Ink: `pal.text` at rest in bars and the dock, `pal.muted` in the left list and for chevrons,
  `pal.accent` when chosen, `pal.faint` when disabled (no frame).

### Motion

All through the toolkit's animator; nothing moves while idle; reduced motion makes each a cut.

| What | Motion |
|---|---|
| Left column changing width (128 ↔ 208) | width slides, `fluent::MOVE`; the card follows |
| Strip ↔ library | the card's content cross-fades 120 ms; the chosen tile grows from its thumbnail only if cheap (not required) |
| Dock options row appearing | the panel grows upward 120 ms, the row fades in |
| Menus, flyouts, tooltips | toolkit `draw_in_theme_motion` / `Bubble::draw_presence` |
| Header ↔ selection bar | cross-fade 120 ms, no movement |
| Info bar | slides down 8 px while fading in; the picture refits after, in one step |
| Loading | toolkit `draw_progress_indeterminate` 2 px under the bar; skeleton tiles do not pulse |
| Tile hover, button hover | toolkit `controls::surface` poses; tiles fade their plate 80 ms |

## Structure and navigation

```
+-----------------------------------------------------------------------+
| [m] mdcap          [ Search captures        Ctrl+F ]   Capture v  (*) _ o x |  title row, 40
+-----------+-----------------------------------------------------------+
| left      | bar: what it is ....................... actions [Primary] ... |
| column    +-----------------------------------------------------------+
| 128 / 208 |                                                           |
|           |                    content (stage, grid, page)            |
|           |                                                           |
+-----------+-----------------------------------------------------------+
```

| View | Left column | Bar | Content |
|---|---|---|---|
| Editor | Strip | Command bar | Stage with the picture, the dock, zoom |
| Recording | Strip | Command bar | Stage with the picture, the timeline panel |
| Library | List: kinds, programs, storage | Header (or selection bar) | Grid by day |
| Settings | List: Back, pages | none (the page has its title) | One page |

Moving between them:

| From | To | How |
|---|---|---|
| Anywhere | Library | The strip's **Library** row; `Ctrl+L`; Back (narrow); `Esc` in the Editor when nothing is selected, no tool is drawing and text mode is off |
| Library | Editor / Recording | `Enter` or a double click on a tile; a click on a strip thumbnail |
| Anywhere | Search results | `Ctrl+F` (or `/` in the Library), type: the Library shows the matches as you type; `Esc` clears and returns to where you were |
| Anywhere | Settings | The gear; `Ctrl+,`. The gear stays lit. **Settings** (the Back row), `Esc` or `Alt+Left` returns |
| Editor | Text mode | The Text button; `Ctrl+T`. `Esc` or its close button leaves |
| Editor / Recording | Next, previous capture | `Alt+Down`, `Alt+Up`; the strip follows |
| Anywhere | A new capture | **Capture** in the title row, or the keys |

The window opens on the newest capture in the Editor (or the Recording view), as today. With no
captures it opens the Library's empty state. The window remembers the last view, but a capture
taken while it is open with "Open in mdcap" always shows that capture.

## Title row

Mockups: every screen. Narrow: `20-editor-narrow`, `22-editor-min`.

| Part | Place and size | Drawn by |
|---|---|---|
| Ground | whole window, `pal.title` | `Painter::fill`; `frost` backdrop |
| Mark | the logo, 20 × 20, centre x 21 | the application's icon (`packaging/logo`) through `Painter::image`; nothing redrawn by hand |
| Name "mdcap" | 13 Semibold at x 38; hidden under 720 | `Painter::text` |
| Search field | 28 high, at most 440 wide, centred on the window; clamped between x 104 (44 when narrow) and Capture − 12. Search glyph 14 at +15, text at +30, a `Ctrl+F` hint 18 high at the right while empty and wider than 220, a clear button once there is text | `controls::field::FramedField` (`draw_frame`, `FieldInput`) |
| Capture | 32 high: camera 16, "Capture" 13, chevron 12; the word is dropped under 720 | toolkit `menu_button` (needs a leading icon: see gaps); its menu is `menu::Menu` |
| Gear | 32 × 32 icon button, 4 from the caption buttons; accent tint while Settings is open | `controls::icon_button` |
| Caption buttons | 46 × 40 each | `chrome::draw_win_button` |

States: the field focused has the toolkit's accent edge and inner glow; Capture open is
`pal.press`; the row is draggable everywhere but on its controls.

Capture menu (`18-capture-menu`):

| Row | Hint |
|---|---|
| Region or window | PrtSc |
| Whole screen | |
| Scrolling capture… | |
| Last region again | Ctrl+Shift+PrtSc |
| Record a region | Win+Shift+R |
| Record the whole screen | |
| Region after 3 seconds (an action, not a check: only a region can wait; the seconds are those of the first key with a delay) | |

The window minimizes before the capture it is asked for (from here or from the empty Library), so
it is never in the picture, and comes back without taking the keyboard when the capture or the
recording is over, was cancelled or failed. It waits out the countdown of a delayed one, which
other windows may open in. Its taskbar button brings it back earlier.

Hints show the keys set in Settings. Size presets and freeform are choices of the overlay
(phase two); they need no row here.

## Strip (Editor and Recording)

Mockup: `01-editor`. Owner-selected behaviour kept: a strip of recent captures at the left, the
editor filling the rest, the strip switching to the grid.

| Part | Measure | Notes |
|---|---|---|
| Library row | x 8, 32 high, its centre the command bar's (y 64): grid icon at 20 (its left edge the thumbnails'), "Library" 13 at 36, the count 12 muted right-aligned at 116 (the thumbnails' right edge) | The switch to the grid. Hover: 5 % fill, radius 5 |
| Day label | 11 muted at x 12, in a band 24 high (its centre 12 down); the first band starts at the command bar's line (y 89), so the first thumbnail starts at y 113, where a fitted picture does | "Today", "Yesterday", a weekday, then "Last week", then the month |
| Thumbnail | 104 wide; height = 104 ÷ shape, held between 44 and 104; radius 4; 12 between | Cut to fill: a tall capture keeps its top, a wide one its middle (`Shots::cover`) |
| Chosen | accent ring 2 wide, 2 from the picture | |
| Hover | 5 % plate 4 round the picture; a tooltip after the toolkit's delay: title, program, time | |
| Marks | length plate at the bottom left (play glyph, "0:41"); a star as a 12 px amber star on an 18 px dark disc at the top right | HDR and annotated are not marked here (too small); they show in the grid and the command bar |
| Scrollbar | toolkit thin bar at the right edge, only while scrolling or pointing at the strip | `scroll::draw_scrollbar_animated` |

The strip lists every capture, newest first, and loads thumbnails as it scrolls. Right click and
the Menu key open the capture menu (below). Arrow keys move the choice while the strip has the
keyboard; `Delete` deletes with the toolkit's undo toast.

## Editor

Mockups: `01-editor` (the main one), `24-editor-wide`, `20-editor-narrow`, `22-editor-min`,
`17-more-menu`, `14-view-only`, `15-save-failed`, `13-loading-capture`.

### Command bar (48)

| Part, left to right | Measure | Drawn by |
|---|---|---|
| Back (only under 720) | 32 icon button at card x + 8 | `icon_button` |
| Title | 14 Semibold, centre y 16, from card x + 16, elided | `Painter::text` |
| Meta | 12 muted, centre y 34: `Fennel · Today 14:02 · 1624 × 920`, then ` · ` and the state. Under 760: `Fennel · 14:02` | `Painter::text` |
| Star | 32 icon button; on = filled amber star | `icon_button` |
| Text | 32 icon button; accent tint while text mode is on | `icon_button` |
| Divider | 1 × 20, 8 before, 12 after | |
| Drag out | the **drag chip**, 54 × 32, radius 5, a hairline frame: a six-dot grip at +9 and the capture's own thumbnail 30 × 20 at +17. Press and drag starts the file drag; the cursor is the grab hand; tooltip "Drag out". A selection's chip shows a second sheet behind. View only: faded, no hover | mdcap (`ds::drag_chip`), `dnd` |
| Save as… | secondary button with icon; an icon button when the card is under 760 | `controls::button::draw_with_icon` |
| Copy | **primary** button with icon, 8 after Save as; a secondary while text mode is on (S6) | `controls::button` |
| More | 32 icon button, 4 after Copy, 12 from the card's edge | `icon_button`, `menu::Menu` |

State words in the meta line: `Saved`, `Saving…`, `Not saved` (with an info bar), `View only`
(with an info bar), `Opening…`. `HDR` and `Annotated` are words in the same line when they
apply and the card is 900 or wider.

More menu: Copy as a file `Ctrl+Shift+C` · Copy path · Copy Markdown link | Pin to the screen
`P` · Show in the folder | Fit to the window `Ctrl+0` · Actual
size `Ctrl+1` | Details `Alt+Enter` | Delete `Del` (danger row).

### Stage

| Thing | Rule |
|---|---|
| Ground | stage colour, from the bar's line to the card's bottom |
| Fit | the picture is as large as fits in the stage less 24 at the top and sides and the dock's room at the bottom: 116 in a window 600 high or more, 72 below that. Never above 100 %. Centred in that room, on whole pixels |
| Picture | hairline and the lifted shadow; a window shot's transparent corners show the stage |
| Zoom | at the stage's bottom right, 16 in, on the tools row's centre line: zoom out, the percentage (12, a press fits), zoom in. Dropped when the stage is narrower than the dock + 2 × 124 (the keys and More still zoom) |
| Pan, zoom | wheel pans, `Ctrl`+wheel zooms at the pointer, middle drag or `Space`+drag pans; the picture may pass under the dock when zoomed in |
| Info bar | 12 under the bar's line, at most 760 wide, centred; the picture is fitted under it |

### Dock

`mdcap_draw::dock`, of the items of `mdcap_draw::toolbar`.

| Part | Measure |
|---|---|
| Panel | floating, radius 10, centred on the stage, 16 from its bottom |
| Tools row | 44 high: cells 36 × 36 with 4 round them, icon 16; groups split by a 1 px line 20 high in a 9 px gap |
| Options row | 40 high, above the tools in the same panel, a 1 px line between; only in a window 600 high or more |
| Chosen tool | accent tint, radius 7, icon in the accent |
| Hover | `pal.hover`, radius 7; tooltip above the dock (`Bubble::tip`): "Redact · X" |
| Disabled (Redo with nothing to redo) | faint icon, no hover |

Tools, in order: Select `V`, Crop `K` | Arrow `A`, Rectangle `R`, Ellipse `E`, Pen `D`,
Highlighter `H`, Text `T` | Step `N`, Callout `B`, Redact `X`, Spotlight `G`, Magnifier `M` |
More tools (Line `Shift+A`, Measure `U`, Colour picker `I`; the button shows the one in use
when it is one of these) | Undo `Ctrl+Z`, Redo `Ctrl+Y`.

Options row, left to right, as many as fit: the tool's or the selected object's name (12
muted); six colours on a 26 pitch (8 px discs, the chosen one ringed in the accent at 11) and
"+" for the colour picker; four widths (30 cells, a stroke sample each); the tool's own
choices as 30 cells (Arrow: ends; Redact: solid, pixelate, blur; Text: size). With an object
selected, at the row's right end: Duplicate `Ctrl+D`, Send backward `[`, Bring forward `]`,
Delete `Del`.

What does not fit (`28-options-overflow`): groups leave the row in this order as the dock
narrows: the tool's own choices, the widths, the arranging buttons, then colours from the right
(the chosen colour and one more always stay). A "…" cell (30 wide) at the row's right end then
opens a flyout 8 above it, right-aligned to it: a 38 high row for each group that left, its
name (12 muted) at the left and the same cells at the right. The rule is `options_fit` in
`mockups/src/next/editor.rs`: it takes widths and returns what shows, with no painter.

Width rules: the dock is as wide as its tools (635 with all). When the stage is narrower than
that + 32, the marking tools go behind More tools, then the drawing tools; Select, Crop, More
tools, Undo and Redo always stay. Tool keys always work.

### States

| State | What shows |
|---|---|
| Opening | the library thumbnail enlarged to the picture's rectangle with the picture's hairline and shadow (soft, nothing over it), the 2 px progress line under the bar the only thing that moves, "Opening…" in the meta line, Copy, Save as and Drag out disabled, no dock (`13-loading-capture`) |
| Saving | "Saving…" in the meta line; Copy and Save as stay enabled only once the visible revision is acknowledged (as today) |
| Save failed | "Not saved"; an error info bar "Changes not saved" with **Try again** and **Discard changes** (`Ctrl+R`) (`15-save-failed`) |
| View only | "View only"; a warning info bar with the reason (the four reasons and their words are under Microcopy) and, where the folder copy exists, **Show the copy**; Copy, Save as and Drag out disabled; no dock; zoom stays (`14-view-only`) |
| Object selected | handles: 5.5 white disc with a 4 accent centre at each end or corner; the options row names the object |
| Keyboard focus | the toolkit's focus ring on bar buttons; in the dock a 2 px accent ring inside the cell |
| Deleted from elsewhere | the Editor moves to the next capture; a toast "Deleted · Undo" |

## Library

Mockups: `02-library` (three selected, one hovered), `03-library-rest`, `25-library-wide`,
`21-library-narrow`, `23-library-min`, `16-context-menu`, `12-loading-library`, `11-empty`.

### List (208)

| Part | Measure | Notes |
|---|---|---|
| Kinds | 30 high rows on a 32 pitch from y 57 (the first row's centre is the header title's): All captures, Screenshots, Recordings, Starred, Annotated; counts at the right | One is always chosen |
| Heading "Programs" | 11 Semibold muted, 32 high | |
| Programs | one row a source program, most captures first, a 12 px rounded square in a colour derived from the name; as many as fit above the storage block, the rest under "More…" | Chosen together with a kind (program narrows the kind) |
| Storage | the bottom 44: a line, "Library" and "6.2 GB". Cleaning is off until the user chooses a limit in Settings, and nothing here suggests otherwise. With a limit it is 64: "6.2 of 20 GB" over a 4 px bar when there is a size limit, and the rule in 11 muted ("Cleans after 90 days") when there is an age limit | A press opens Settings › Library. This is where cleaning by age and size shows itself |

Rows are the toolkit's `rail` rows (chosen: fill and a 3 px accent bar; hover: 5 % fill). Under
820 the list goes and the header's title becomes a menu of the same rows (`21-library-narrow`).

### Header (60)

| Part | Measure |
|---|---|
| Title | 20 Semibold at card x + 24, centre 32 down: the chosen kind or program ("All captures", "Fennel"); "Results" while searching |
| Count | 13 muted, 10 after the title: "214"; while searching "5 of 214 for “fennel”" |
| Sort | subtle menu button at the right, 16 in: Newest first, Oldest first, Largest first |
| Loading | the 2 px progress line at the header's bottom |

With one or more captures selected the header becomes the **selection bar** (`02-library`):
close (clears, `Esc`), "3 selected" (20 Semibold), then at the right Star, Delete, the drag
chip (stacked), Save as…, **Copy**, More. Copy of several captures copies them as files.

### Grid

Tiles keep their shapes in **rows of one height**, by day.

| Rule | Value |
|---|---|
| Padding | 24 at the sides (16 when the card is under 600) |
| Day heading | 36 high: the name 14 Semibold, the date 12 muted 10 after it. It sticks to the top while its day scrolls (`sections`) |
| Row height | 132 everywhere in a card; 112 when the card is under 600; 156 when it is 1200 or more. No row is ever another height |
| Tile width | height × the capture's shape, the shape held between 4:5 and 11:5; cut to fill (top of a tall one, middle of a wide one) |
| Filling a row | tiles are added until the next does not fit. One more is taken when narrowing the row for it is the smaller change. A row then within 6 % of the width is filled by widening or narrowing its tiles alike (a cut of the picture, never a stretch); any other row, and a day's last row, stays left-aligned at natural widths |
| Gaps | 12 between tiles, 48 from one row's pictures to the next (40 for the two lines, 8 of air) |
| Two lines | the window's title 13 (elided), then `program · time` 12 muted; a 12 px pencil at the first line's right when annotated. Under a heading of several days (last week, a month) the date takes the time's place, as in search results |

Tried against the first version (rows fitted by changing their height by up to a quarter, 108
to 132 in the sample): the fitted rows filled every day's width but each day had its own tile
size, which read as an accident. Rows of one height give every day the same rhythm; a short
day is simply a short row. Kept.

The function is `justify` in `mockups/src/next/library.rs` (pure: indexes, x, y, width and
height in, rectangles out; move it to `mdcap-model` or the app).

Tile states:

| State | What shows |
|---|---|
| Rest | picture with a hairline; length and HDR plates at the bottom left; a star's disc at the top right |
| Hover | a 5 % plate (radius 8) 5 round the picture and the two lines; a dark fade over the picture's top 44; a tick box at the top left; quick actions at the top right, 26 × 26 dark plates on a 30 pitch: Copy, Star, More (Star is dropped on a tile under 150 wide) |
| Selected | the plate in the accent tint, a 2 px accent ring round the picture, the tick filled |
| Keyboard focus | the toolkit's focus ring round the plate |
| Loading | a flat block of the tile's shape and two bars for the lines; no shimmer |
| Missing files | a flat block, the kind's icon and "Missing files" 12 muted; it can be starred and deleted, nothing else |
| Search match | the matched word in either line on the find mark |

Selection is the toolkit's `select` (click, `Ctrl`+click, `Shift`+click, a rubber band from
empty space, `Ctrl+A`). A click selects; a double click or `Enter` opens. A drag of a selected
tile drags all selected captures out as files.

Delete takes captures off the screen at once and offers Undo for seven seconds. Only then are
they deleted, for good: the journal brings no deleted capture back, so the Windows recycle bin
would hold folders the library ignores. The copy in the user's own folder is never touched.
Closing the window within the seven seconds deletes them at once: closing is not Undo.

### Search

Mockups: `04-search`, `05-search-none`.

The field in the title row searches the library from any view. It matches the window's title,
the program's name and dates ("today", "december", "23.12"). Recognised text is not searched
(owner: not selected). Results are one flow, newest first, with no day headings (a few hits a
day would put a heading over every tile); each tile's second line names its day instead:
`Fennel · 14:02` today, `Fennel · Tue 16:05` this week, `Fennel · 16 Dec` before that. The list at the left narrows them further. Words: "Results", "5 of 214 for “fennel”"; nothing found: a search glyph on a 56 px
disc, "No capture matches “quartely report”" (16 Semibold), "Search reads window titles, program
names and dates." (13 muted), **Clear search** (secondary).

### Capture menu (right click, Menu key, a tile's More)

Open `Enter` | Copy `Ctrl+C` · Copy as a file `Ctrl+Shift+C` · Copy path · Copy Markdown link |
Save as… `Ctrl+S` | Pin to the screen `P` · Star / Remove the star `S` · Show in the folder |
Delete `Del` (danger). With several selected: Open is disabled, the rest apply to all.

### Empty and warnings

- **Nothing captured yet** (`11-empty`): the logo at 72 px, the line
  "Nothing captured yet" (20 Semibold), "mdcap waits in the tray. These keys work anywhere:", the three keys as key caps with what each does, **New screenshot** (primary)
  and **Record**, and "Change the keys in Settings."
- **A filter with nothing in it**: the kind's icon on a 56 px disc and one line: "No starred
  captures. Press S on a capture to keep it from cleaning."
- **Partial history**: a warning info bar under the header, "Some history could not be read",
  "Captures listed here are safe. Repairing rewrites the journal and keeps a copy.", action
  **Repair library**. This replaces "Repair library beside Recent" and the title-bar notes;
  the repair's questions (which captures stay deleted or starred) are the toolkit's dialog.

## Recording view

Mockups: `06-recording`, `07-recording-exporting`, `26-recording-narrow`.

Command bar as the Editor's, with: meta `Reel · Today 11:15 · 1920 × 1080 · 60 fps · H.264 ·
HDR · 48.2 MB` (short form under 860: `Reel · 11:15 · 48.2 MB`); buttons Star | the drag chip,
**Export** (primary, with the download glyph), More. A recording exports to one thing, an MP4
of the kept pieces, so Export is a plain button with no menu: it writes to the recordings
folder of Settings, and asks where with the system's save dialog when that folder is not
certain (as `ExportTo` does today).

The picture is fitted with 24 round it between the bar and the timeline panel.

### Timeline panel

On the card, across its bottom: 196 high (152 in a window under 600: no sound lane, frames 40).

| Part | Measure |
|---|---|
| Transport row | centre 28 from the panel's top: previous frame, **Play** (a 32 px disc in the text colour, not the accent), next frame; the time `0:14.2 / 0:41.0` (Mono 13, the total muted). At the right: the preview's sound button; a divider; **Put back** (subtle, disabled when the playhead is not in a cut), **Cut out** (secondary, with scissors), "0:03.2 marked" (12 muted) |
| Ruler | 54 from the top: a tick each second (4 high), a taller one and a label every 5 s (every 10 s under 700 wide) |
| Frames | 72 from the top, 56 high: the recording's frames at 16:9, one a cell |
| Sound | 2 under the frames, 30 high: the toolkit's `waveform` (a column a device pixel from the recording's peaks, so speech shows its syllables and silence is a hairline), accent before the playhead, faint after |
| Not kept | the trimmed ends and each cut piece: 72 % of the card's colour over the lanes and the toolkit's hatch (pitch 6, stroke 1, 50 %) |
| Kept range | a 2 px line above and below the lanes in the text colour, and a handle at each end: 10 wide, radius 3, a 2 × 14 grip |
| Marked piece | 26 % accent over the lanes and a 2 px accent line at each end |
| Playhead | a 2 px red line through ruler and lanes, a 12 × 12 red head on the ruler |
| Summary | 20 under the lanes: "Keeps 0:31.4 of 0:41.0" (12 Semibold), "1 piece cut" (12 muted); at the right the one fact about the result: "Cuts land on key frames · about 37 MB" |

The lanes are mdcap's own widget (`mdcap-app`, later `mdcap-draw`); the transport's buttons,
the waveform and the hatch are the toolkit's.

Words that replace today's: "Export: 0.000 to 12.345 s (preceding keyframe; audio uses whole
packets)" becomes the summary above; its tooltip adds "A piece can start up to a key frame
early".

States: exporting (`07-recording-exporting`) turns the bar's line into the progress (2 px,
determinate), the meta line says "Exporting… 62 %", and Export becomes **Cancel** (secondary):
there is no primary while nothing can be delivered. Done is a toast "Exported · Show in the
folder"; a recording still being recovered shows a warning info bar and no Export.

## Settings

Mockups: `08-settings-keys`, `09-settings-recording`, `10-settings-library`,
`27-settings-narrow`.

The list holds **Settings** (a Back row: arrow at 20, 14 Semibold) and the pages: Keys,
Screenshots, Recording, Library, Text recognition, Appearance, Updates, About; the version at
the bottom left (11 muted, "mdcap 0.5.0"). The card holds one page: its title (20 Semibold,
centre 32 down, exactly where the Library's stands) and from 60 down the page, at most 680
wide, 24 from the card's left. Nothing is written under the title: the groups' headings say
what a page is. Under 820 the list goes and the title gets a Back button; the pages are then a
menu from the title.

Pages are the toolkit's `settings::Form::inline` (groups as cards, rows with a help line,
switches, segmented choices via `show_as_segments`, drop-downs via `show_as_dropdown`,
buttons via `Row::action`). Its `Style` is the classic one with `radius` 8,
`neutral_segments` (the chosen segment is a raised neutral pill, not an accent fill) and a
`segment_track` of the card mixed 6 to 7 % with the text colour, edge 11 to 13 %: on a page
of choices only the switches carry the accent. Changes apply at once; there is no Save.

| Page | Groups and rows |
|---|---|
| Keys | The **key table** (below). All keys: Take these keys from Windows · Delay for a timed capture (3 s, 5 s, 10 s) · Size presets (Edit…) · Pause all keys |
| Screenshots | After a screenshot (Annotate in place, Open in mdcap, Copy and save) · Pointer (hidden, shown) · Window shots (as seen, window alone) · Scrolling capture (speed) |
| Recording | Picture: Codec (H.264, HEVC, AV1) · Frames a second (30, 60, 120, Display) · Record HDR as HDR10 · Show the pointer. Sound: Record (System sound, One program, Nothing). Start: Count down from 3 · After stopping |
| Library | Cleaning: Remove captures older than (Never, the default, 30 days, 90 days, 1 year) · Keep the library under (No limit, the default, 10, 20, 50 GB) · "6.2 GB in 214 captures" (Clean now; disabled with "Choose an age or a size first." while both are off). Folder copy: Also save each capture to a folder · the folder (Change…) · Format |
| Text recognition | Language · What counts as sensitive (e-mail, telephone, card, IBAN, IP address, keys) · Your own patterns |
| Appearance | Theme (the toolkit's theme cards: Light, Dark, Windows) · Accent (mdcap, Windows) · Transparency |
| Updates | Version, Check now, Update automatically, what changed |
| About | Version, licences, the library's folder, diagnostics |

Key table: a settings card with a 34 high heading row (Key, Captures, Then; 12 muted) and 44
high rows: the key as key caps (22 high, radius 4, 4 between), a drop-down for what it captures
(196 wide), a drop-down for what happens then (204 wide), a More button (Change the key,
Remove). The last row is **Add a key** (subtle, with a plus). Under 640 of page width the Then
column moves into the row's More menu.

**Options that are built but off** (AV1 and HEVC, HDR recording, cleaning): each has its row
in its final place, shown in the mockups as it will be. Until the option ships the row is
absent, not disabled: Codec then has one segment fewer or is hidden with H.264 alone, "Record
HDR as HDR10" is absent, and the Cleaning group shows only the usage row. Nothing moves when
they arrive, because each is a row inside a group that already exists. A row that exists but
cannot work on this PC (no AV1 encoder) is shown disabled with its reason as the help line
(`Form::set_disabled(id, Some(reason))`): "This graphics card cannot encode AV1."

## Text mode (recognised text, codes, sensitive text)

Mockups: `19-text-mode`, `29-text-mode-narrow`.

Text mode is the Editor with the Text button on (`Ctrl+T`). Recognition runs once on entering;
nothing is read in the background.

| Part | Rule |
|---|---|
| While reading | the 2 px progress line under the bar; the text bar says "Reading…" |
| Words | not marked until used: the pointer becomes a text cursor over a word; a drag selects in reading order (`pal.selection` at 38 %); `Ctrl+A` selects all; `Ctrl+C` copies the selection with its line breaks (the bar's Copy, a secondary now, still copies the picture) |
| Sensitive pieces | a deep amber outline (1.5 px, radius 3) with a 16 % amber fill; 34 % while its row in the panel is pointed at |
| Codes | a 2 px accent outline 5 round the code with a tag ("QR", "Barcode") above its left corner; a click chooses its row in the panel |
| Text bar | takes the dock's place: text glyph, the language (a menu of the installed ones; its name alone where there is one), **Select all**, **Copy text** (the screen's **primary** while the mode is on: the selection, or everything when nothing is selected), close |
| Panel | 288 wide at the card's right, on the card, 16 padding, a hairline between sections with 16 each side. **Looks sensitive** (count): 44 high rows with a tick, the kind and the text found (Mono 11); 8 under them **Redact 3** (secondary, the count of ticked rows; its tooltip: "Each can be removed again"), and under that, when a part could not be checked, one sentence that says which. **Codes** (count): the kind and its content in full, on as many lines as it needs (never opened unseen), for a link "Goes to" with the host and a sentence for each warning, **Copy** and **Open link**. **Text** (the word count at the right): the words in reading order, the selection shown as on the picture; a wide gap on the picture is an empty line. The three scroll as one |
| A line that could not be checked | the same amber, dashed, 8 % fill: it asks to be looked at |
| Narrow | under 760 of card width (`29-text-mode-narrow`) the panel is a sheet across the stage's bottom, 46 % of the stage and between 180 and 238 high: a 42 high row of underline tabs (Sensitive 3 · Codes 1 · Text, as toolkit `draw_segments_underline`) with **Copy text** (primary) and Close at its right, then the chosen section. There is no floating text bar and no zoom control then; the Text tab's first row is the language and Select all |
| After Redact | each ticked piece gets a redaction object (solid, as the default); text mode stays on, the rows show "Redacted" with an Undo button. Covered words read "[redacted]" in the list and on the clipboard. `Ctrl+Z` and `Ctrl+Y` keep the mode on while they only take these redactions back or bring them again. When something could not be found for certain, the mode ends with the Redact tool in hand and those lines marked, as DESIGN.md has it |
| Reading | headings with still grey bars under them; the bar's buttons wait |
| Nothing found | the panel's sections say "No text found", "No codes", "Nothing looks sensitive" in 13 muted |
| Errors | recognition stopped or failed: an error info bar "Could not read this capture" with **Try again**; codes found are still listed. The sheet's Text tab repeats the reason |
| Keyboard | `F6` reaches the bar and then the panel; `Tab` or the arrows go through the rows and buttons, `Space` ticks; `Page Up`, `Page Down` scroll; `Esc` lets go of the words, then leaves |

## Questions

What has to be answered before anything else is a card in the window's middle, 460 wide, over a
dimmed window: the question (16 Semibold), what a yes means (13), and two buttons at the right of
the footer, the yes named for what it does (red where it deletes) and **Cancel**, which has the
keyboard. `Esc`, a press beside the card and closing the window are a no. The window's own three
buttons go on working. Asked this way: the cleaning limits, a repair that deletes captures, and
whether the clock is right.

## Context menus

| Where | Menu |
|---|---|
| A tile, a strip thumbnail | the capture menu |
| The picture in the Editor, nothing selected | Copy · Save as… · Copy text (enters text mode) · Fit to the window · Actual size |
| A selected object | Duplicate · Send backward · Bring forward · Delete |
| Recognised text, on the picture or in the list | Copy text · Select all |
| A row of the key table | Change the key · Remove |
| The timeline | Mark from here `Shift+I` · Mark to here `Shift+O` · Cut out `X` · Put back `Shift+X` |
| A text field | the toolkit's edit menu |

All are `menu::Menu` (danger rows through `Item::danger`), opened by right click, the Menu key
and `Shift+F10` (`keys::opens_context_menu`).

## Keyboard

Existing keys keep working. New ones are marked.

| Key | Does |
|---|---|
| `Ctrl+F`, `/` in the Library | Focus search (new) |
| `Ctrl+L` | Library ↔ the open capture (new) |
| `Ctrl+,` | Settings |
| `F6`, `Shift+F6` | Move between title row, left column, bar, content, dock (new) |
| `Tab`, `Shift+Tab` | Within a region (`focus::Focus`) |
| `Alt+Up`, `Alt+Down` | Previous, next capture (new) |
| `Enter` | Open the chosen tile |
| `Esc` | Close a menu; clear the selection; leave a tool; leave text mode; clear search; back to the Library, in that order |
| `Ctrl+C`, `Ctrl+Shift+C`, `Ctrl+S` | Copy, Copy as a file, Save as… |
| `Del` | Delete the object, or the capture when no object is selected |
| `S`, `P` | Star, Pin to the screen (Library and Editor with no text being typed) (new) |
| `Alt+Enter` | Details (new) |
| `V K A Shift+A R E D H T N B X G M U I` | Tools, as today |
| `Ctrl+Z`, `Ctrl+Y`, `Ctrl+D`, `[`, `]` | Undo (also a deletion, while its toast offers it), redo, duplicate, backward, forward |
| `Ctrl+-`, `Ctrl+=`, `Ctrl+0`, `Ctrl+1` | Zoom out, in, fit, actual size (`Ctrl+1` new) |
| `Ctrl+T` | Text mode |
| `Ctrl+R` | Discard my changes and reload (after a failed save) |
| `Space`, `Left`, `Right`, `I`, `O`, `Shift+I`, `Shift+O`, `X`, `Shift+X` | Recording: play, step a frame, ends, mark, cut, put back |
| `Ctrl+A`, arrows, `Shift`+arrows, `Home`, `End` | Library selection (`select`, `grid` cursor moves by row geometry) |
| `Ctrl+Shift+W` | Close without waiting for the trim to save |

Screen-reader names (through the toolkit's `a11y` tree): every icon button has its tooltip's
name; a tile is "Weekly orders – Larkspur, Fennel, today 14:02, screenshot, annotated"; the
strip and the grid are lists with selection; the dock is a toolbar with radio buttons for
tools; the timeline is a slider (the playhead) with the two ends as sliders; info bars are
alerts.

## Microcopy

Short, plain, specific; no full stops on labels; sentences only in help lines and info bars.

| Place | Words |
|---|---|
| Search field | Search captures |
| Meta states | Saved · Saving… · Not saved · View only · Opening… · Exporting… 62 % |
| View only: the selection was never confirmed (also one recovered after a crash) | **View only** The selection was never finished, so this is the whole screen. It can’t be copied, saved or annotated. |
| View only: a crop by an earlier mdcap whose place on the desktop is not in the journal | **View only** Taken by an older mdcap, so it can’t be copied, saved or annotated. The copy in your folder is fine. [Show the copy] (the second sentence and the button only while the flat copy exists) |
| View only: its own used, deleted or annotated record is damaged | **View only** Its record in the library is damaged. [Repair library] |
| View only: an annotation file that no intact record explains | **View only** Its annotations can’t be verified. [Repair library] |
| Save failed | **Changes not saved** The disk the library is on is full. Your annotations are still here; nothing was lost. [Try again] [Discard changes] |
| Build mismatch | **mdcap was updated** Restart it to carry on. [Restart] |
| Toasts | Copied 1624 × 920 · Saved to Screenshots · Deleted · Undo · Exported · Show in the folder · Clipboard busy, try again |
| Recording summary | Keeps 0:31.4 of 0:41.0 · 1 piece cut |
| Storage | cleaning off (the default): Library 6.2 GB. On: Library 6.2 of 20 GB · Cleans after 90 days |
| Take these keys from Windows | Also turns off Win+S and Win+R. Applies after you sign in again. (Turning it off gives them back, after the same step; quitting mdcap does not.) |
| Tooltips | Name · key: "Redact · X", "Drag out", "Text · Ctrl+T", "Fit to the window · Ctrl+0" |

## Narrow and wide

| Width (window) | Editor / Recording | Library / Settings |
|---|---|---|
| 1200 and up | as default; the picture stops at 100 % | tiles 156 high |
| 820 to 1199 (default 1120) | strip, full command bar, whole dock | list, tiles 132 |
| 720 to 819 | card under 760: Save as is an icon, short meta | list goes; the title is the filter menu |
| 560 to 719 | strip goes, Back appears; "mdcap" and "Capture" lose their words; dock drops the marking tools, then the drawing tools; zoom control goes | tiles 112 under 600 of card width, padding 16; selection bar drops Save as |
| Height under 600 | no options row (options open as a flyout from the chosen tool's second press); dock room 72; timeline 152 without the sound lane | the list shows fewer programs |

Checked at 560 × 360 (`22-editor-min`, `23-library-min`), 640 × 520 (`20`, `21`, `26`, `27`),
640 × 640 (`28-options-overflow`, `29-text-mode-narrow`),
1120 × 740 (all others) and 1720 × 960 (`24`, `25`).

## Which toolkit part draws each piece

| Piece | Toolkit |
|---|---|
| Window, events, backdrop | `host`, `frost`, `chrome` (caption buttons, drag regions), `window_state` |
| Search field | `controls::field::FramedField` + `textfield::FieldInput` |
| Buttons, icon buttons, split and menu buttons | `controls::{button, icon_button, menu_button}` |
| Menus, flyouts, tooltips, toasts | `menu`, `flyout`, `tooltip` + `overlay::Bubble` |
| Info bars | `infobar` (`side_actions`, `action_with`) |
| Left list rows | `rail` (or `pane` rows) with counts as badges |
| Strip | `rows`-like arithmetic by hand (rows of different heights: `sections`), `thumbs`, `scroll` |
| Grid | `sections` for days and sticky headings, `select`, `dnd`, `thumbs`, `scroll::SmoothScroll`; row layout by mdcap's `justify` |
| Stage | `viewport` for pan and zoom, `Painter::image`, `soft_shadow` |
| Dock | `mdcap_draw::dock` on `Painter`; `colour_picker` behind "+" |
| Timeline | `waveform`, `Painter::hatch`, buttons; lanes by mdcap |
| Options overflow | `flyout` for placement; cells by `mdcap_draw::dock` |
| Text mode's narrow sheet | `segments::draw_segments_underline`, `button` |
| Settings pages | `settings::Form::inline`; key table by mdcap on the form's card measures, with `dropdown` |
| Ticks, progress | `check::draw_tick`, `slider::draw_progress`, `draw_progress_indeterminate` |
| Focus, accessibility | `focus`, `a11y` |
| Motion | `anim::Animator`, `fluent` curves |

## What the toolkit lacks, and what it would take

| Gap | Seen where | What it would take |
|---|---|---|
| A menu button with a leading icon | Capture | `menu_button::draw_with_icon`, as `button::draw_with_icon`: about 30 lines |
| A quiet disabled icon button | Bar buttons of a view-only capture; today's is a framed box, which in a row of frameless buttons reads as a field | a `Look` flag or `icon_button::draw_quiet`: a faint glyph, no frame |
| A disabled text button's frame | Copy, Save as disabled (`14-view-only`): the toolkit draws both as the same framed box, so the primary loses its place. Kept as the toolkit draws it | nothing required; a tinted disabled primary would read better |
| An outline of a rounded rectangle | Selection rings, sensitive outlines: drawn here with `frame_dashed` and a dash of 1000 | `Painter::outline(r, radius, width, c)` |
| A picture drawn cropped with rounded corners | Tiles and thumbnails cut to fill: `Painter::image` scales the whole picture, so the mockup paints the ground over the corners | a source rectangle for `Painter::image`, or mdcap keeps thumbnails already cut (cheaper; recommended) |
| Rows of one height | Grid | stays in mdcap (`justify`, 50 lines, pure) and feeds `sections`; offer upstream after |
| A drag chip | Command bar, selection bar | 40 lines in mdcap (`ds::drag_chip`): a frame, six dots and `Painter::image`; `dnd` starts the drag |
| The form's page title | Settings | none: mdcap draws the title itself and gives `Form` the rectangle under it |
| A list row with a colour square and section headings | Programs in the list | check `rail::Item`: if it has no heading row or tinted lead, draw these rows with `pane` rows in mdcap |
| A key cap | Settings, empty state | 20 lines in mdcap (`ds::keycap`); the toolkit has caps only inside a search field |
| A video timeline | Recording | mdcap's own; the toolkit's `timeline` is a strip of dated points and `seek` a single bar |
| A tick that reads over a picture | Tile ticks | mdcap draws a white ring under `check::draw_tick` |

Nothing in the toolkit's look forced something ugly. Two things were accepted as they are: the
disabled buttons' shared look (above), and the settings form's own heading style (14 Semibold
directly over a card), which the key table follows rather than fights.

## Room for what is coming

| Feature | Its place |
|---|---|
| Copy text, QR and barcodes, find sensitive and redact | Text button in the command bar, text mode, its panel; "Copy text" in the picture's menu |
| AV1, HEVC, HDR recording | Settings › Recording › Picture; the recording's meta line names codec and HDR; an HDR plate on tiles |
| Cleaning by age and size | Settings › Library › Cleaning; the list's storage block; a toast after a cleaning ("Cleaned 1.4 GB") |
| Scrolling capture | Capture menu; Settings › Screenshots; a tall tile keeps its top in the grid and scrolls in the Editor |
| Delay timer | Capture menu's last row; Settings › Keys |
| Size presets, freeform | Settings › Keys › Size presets; the overlay (phase two) |
| Pins | "Pin to the screen" in More and the capture menu, `P`; a "Pinned" kind in the list once pins persist |
| Pointer as its own layer | Settings › Screenshots and Recording; in the Editor the pointer is an object (select, move, delete) named "Pointer" in the options row |
| The grid with search | Library; the title row's search |
| Updater | Settings › Updates; an info bar under the title row in every view when an update is ready ("mdcap 0.5.1 is ready" [Restart to update]) |
| Accessibility | names and roles above; `F6` regions; focus rings; high contrast rules per surface |

## Behaviour that changes against DESIGN.md

Owner-selected behaviour is kept (the strip at the left with the editor filling the rest and
the strip switching to a grid; annotate with one toolbar and the chosen tool's options above
it; every tool and key).

| Today (DESIGN.md, "Main window") | Now | Why |
|---|---|---|
| The editor's toolbar is two rows under the title | A dock under the picture: tools below, options above, one panel | The picture starts 88 px from the window's top instead of 124; the dock is the overlay's bar, so one habit serves both; Copy no longer competes with twenty tool icons |
| Copy as a file, the drag grip, Save As…, Copy at the tools row's right | The drag chip (the grip with the capture's thumbnail), Save as…, Copy in the command bar; Copy as a file in More (key kept) | The bar says what the capture is and what to do with it; one primary |
| Line, Measure and Colour picker are toolbar buttons | Behind **More tools** in the dock; keys unchanged | Fifteen cells instead of eighteen; these three are the least used and all have keys |
| A status line: size, format, Saved, zoom | Size and state in the command bar's second line; zoom at the stage's bottom right; the format only in Details and Save as | No strip for four unrelated facts |
| "Recent" over the strip, date and time under each thumbnail | A Library row, day labels where the day changes; time, title and program in the tooltip and the command bar | A day label is read at a glance; `23/12  14:02` under every picture is not |
| The grid is opened from the strip's foot | From the Library row at the strip's top, `Ctrl+L`, `Esc` | The way out is where the eye starts |
| The grid has its own search field and three filters | Search is in the title row in every view; kinds and programs are the Library's list; Annotated is added | Search is the fastest way to an old capture from anywhere; program is the fact people remember |
| A view-only picture shows the tools row with delivery disabled and the reason in the status line | No dock; a warning info bar with the reason; Copy, Save as, Drag out disabled | A reason belongs where it is read, and tools that cannot be used are noise |
| After a failed save the options row offers "Discard my changes and reload" | An error info bar with Try again and Discard changes; `Ctrl+R` kept | The failure and the two ways on are one message |
| Partial-history warning and repair notes in the title bar, Repair library beside "Recent" | A warning info bar in the Library with Repair library; the repair's questions in a dialog | The title row carries no status (S2) |
| Narrow: labels go, then items shrink, then marking and drawing tools go; options without a key are out of reach | Marking then drawing tools go behind More tools; options that do not fit open from "…" | Nothing is out of reach at any width |
| Settings: a page with General, Appearance, About | Eight pages in the left list: Keys, Screenshots, Recording, Library, Text recognition, Appearance, Updates, About | DESIGN.md already lists six; text recognition and the updater need theirs |
| Trim: Play and Export buttons, a debug sentence about key frames | Export is the bar's primary button; a summary line with the key-frame fact in five words and a tooltip | Internals leave the interface |
| The accent follows Windows | The logo's teal by default, Windows' as a choice | The window and its icon are one thing, as in the owner's other applications |
| The trim view names the recording in a row of its own | The command bar, as for a screenshot | One bar, one place |
| New | Capture menu in the title row; empty, loading and no-results states; context menus; tooltips on every icon button; text mode's panel | The window had only its happy path |

## Build order

**Built (2026-12-23).** What follows is the plan it was built by, with the names of the window that
was replaced. The modules there are now, and how a view is added, are in
`crates/mdcap-app/NOTES.md`.

Checked against `crates/mdcap-app/src/ui.rs` (`Shell`, one `fn draw` of 230 lines that lays out
from constants as it paints, `draw_strip`, `transport_rects`, `preview_rect`),
`ui/library.rs` (thumbnails, copy, save, the dialogs: no grid yet), `ui/settings.rs` and
`mdcap_draw::toolbar` (`Strip::layout` returns rectangles, `hit` and `draw` read them). The
toolbar already works the way the whole window should: **a layout function without a painter
returns rectangles; drawing, hit tests and the accessibility tree all read those rectangles**,
so a picture and a click cannot disagree. Text widths go in as numbers (measured once by the
caller), so every layout function is tested on Linux and on the Windows runner alike.

Each step is one branch that merges on its own with CI green; the window works after every one.

| # | Piece | Files | Layout function (no painter) and its tests |
|---|---|---|---|
| 1 | **Look**: the teal accent through `tokens::accented`, the surfaces (chrome, card, stage, hairline, tint), the type and spacing constants, the logo from the icon resource | new `mdcap-app/src/ui/look.rs`; `ui.rs` where `self.pal` is made; `ui/settings.rs` for the form's `Style` | No layout. Tests: both accents reach 4.5:1 on the page and `accented` returns them unchanged; the high-contrast palettes are left alone |
| 2 | **Shell**: title row (logo, name, search field shown but inert until step 8, Capture menu, gear), left column, card | new `ui/shell.rs`; `ui.rs` `draw`, `caption`, `gear`, `strip_rect`, pointer and key handlers, the a11y tree | `shell(w, h, view, name_w, capture_w) -> ShellRects { mark, name, search, capture, gear, captions, left, card }`. Tests at 560, 640, 719, 720, 819, 820, 1120, 1720 wide: nothing overlaps, the search field stays between its clamps, the breakpoints of S12; every rectangle that is drawn is hit-tested by the same struct |
| 3 | **Command bar and state words**: title, meta, Star, Text (hidden until step 11), drag chip, Save as, Copy, More with its menu; "Saved", "Saving…" in the meta line | new `ui/bar.rs`; `ui.rs` (the delivery buttons leave the tools row; `SaveStatus` feeds the words) | `command_bar(card, title_w, meta_w, flags) -> BarRects`. Tests: at 759 and 760 Save as is an icon or a button; Back appears under 720; the title's room never goes negative; `meta_words(entry, width, state)` returns the short and the long form; the bar's centre equals the strip's Library row's |
| 4 | **Info bars** in place of title-bar status: view only (four reasons), save failed, restart notice, partial history | `ui.rs` (`output_error`, `restart_notice`, `history.error`, cleanup and stuck-copy notes move out of the title row) | `view_only_words(reason) -> (text, Option<action>)` for the four reasons of DESIGN.md; `info_rect(stage, bar_h)`. Tests: each reason gives its words; the picture is fitted under the bar |
| 5 | **Stage**: the fitted picture with hairline and shadow, zoom control, the opening state (thumbnail enlarged) | `ui.rs` `preview_rect`, `draw_preview`, `paint_picture` | `fit(stage, aspect, max_w, bottom_room) -> Rect` and `zoom_rects(stage, dock_w)`. Tests: never under the dock at Fit, never over 100 %, whole pixels, zoom dropped when it would touch the dock |
| 6 | **Dock**: tools row, options row, "…" overflow, More tools | `mdcap-draw/src/toolbar.rs` (add `Dock` beside `Strip`; nothing existing changes), `icons.rs`; then `ui.rs` switches the editor from two rows to the dock | `Dock::layout(stage, tools, options) -> Dock` with `hit` and `item` as `Strip` has; `options_fit(w, name_w, ends, object) -> Left`. Tests: the groups that go behind More tools at each width; the order options leave (ends, widths, arrange, colours; two colours always stay); every key still reaches its tool; hit equals drawn rectangle; `mdcap-draw`'s reference pictures for light and dark |
| 7 | **Strip**: Library row, day labels, thumbnails of their own heights, marks, selection ring | `ui.rs` `draw_strip`, `draw_footer` (goes); thumbnails from `ui/library.rs` | `strip_rows(entries: &[(aspect, day)], top) -> Vec<StripRow { label, thumb }>` and `strip_hit`. Tests: heights held between 44 and 104; a label where the day changes; the first thumbnail at the stage's padding line; scrolling keeps the choice in view |
| 8 | **Recording view**: transport, ruler, frames, sound, kept range, cuts, playhead, summary, Export and the exporting state | `ui/trim.rs`, `ui/strip.rs` (frame tiles), `ui/sound.rs` (peaks for `waveform`), `ui/export.rs` (progress and cancel are there), `ui.rs` `transport_rects`, `export_rect` | `timeline(panel, length, short) -> Lanes { transport, ruler, frames, sound, summary }` with `x_of(t)` and `t_of(x)`. Tests: `t_of(x_of(t))` is `t` within a pixel; handles and the marked piece hit where they are drawn; under 600 high the sound lane is absent; buttons leave in the order of the table above; summary words from kept pieces |
| 9 | **Library**: list, header, grid by day, tile states, selection bar, search, empty, loading, no results | `justify` and `matches(entry, query)` in `mdcap-model` (pure crate, tested on Linux); new `ui/grid.rs`; `ui/library.rs` for thumbnails; `ui.rs` for the view switch (`Ctrl+L`, `Esc`) | `justify(shapes, x, y, width, h) -> Vec<Rect>`; `grid(card, days) -> Grid { headings, tiles }`; `tile_parts(tile) -> { tick, quick actions, lines }`. Tests: every row the same height; a filled row ends exactly at the right edge and was changed by 6 % at most; a day's last row is left-aligned; no tile wider than 11:5 or narrower than 4:5; tiles never overlap; search finds by title, program and date and marks the first match |
| 10 | **Menus and tooltips**: capture menu, More, Capture, object and timeline menus; a tooltip on every icon button | `ui.rs`; one table `ui/commands.rs` of command, label, key, icon that menus, tooltips and the a11y names all read | No geometry of its own (the toolkit places menus). Tests: every command in a menu has a handler; every key hint equals the key that fires it |
| 11 | **Settings**: the eight pages, the key table, built-but-off rows absent | `ui/settings.rs` | `key_table(area, rows) -> Vec<KeyRow { caps, kind, then, more }>`. Tests: under 640 the Then column is gone and its choice is in the row's menu; rows the release hides are absent, not disabled |
| 12 | **Text mode**: Text button, text bar, panel and the narrow sheet, outlines on the picture, Redact | `mdcap-recognize` wired into `ui.rs`; new `ui/text.rs` | `text_panel(card) -> Side or Sheet` with section rectangles; `word_rects(picture, words)`. Tests: at 759 and 760 of card width the panel is a sheet or a side panel; a word's rectangle maps through zoom and pan; Redact makes one object a ticked piece |
| 13 | **Sizes and access**: 100 to 200 % text, 560 × 360, high contrast, `F6` regions, focus rings, names | all of the above | The layout tests again at scale 1.5 and 2; the a11y tree is built from the same rectangle structs, tested for a name and a role on every hit target |

Steps 1 to 5 change no behaviour and can merge in a day each; 6 is the first that moves the
tools; 9 and 12 are the two that add features and wait on their engines (the grid's search,
`mdcap-recognize`). `mockups/src/next/` holds a working version of each layout function named
here (`editor::fit`, `editor::options_fit`, `library::justify`, `shell::strip`), written
without the application's state so that it can be moved as it is.

## Not in phase one

The overlay and its toolbars, the recording frame and bar, pins, the notice pill, the tray menu,
the Details panel's layout (a toolkit `propgrid` in a flyout from More), the Appearance,
Updates, Text recognition and About pages' exact rows, and the text box of an annotation, which is
still the system's.
