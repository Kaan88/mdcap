# mdcap: what was selected and what was not

State on 2026-12-04, after the owner's edit of this file.

- `[x]` selected: in the design.
- `[ ]` not selected: listed under "Future, maybe" in `DESIGN.md`, not designed further.

The first release offers a subset (screenshots and recording): see "Release scope" in
`DESIGN.md`. The list below is the design, not the first release.

Only choices that were put to the owner are listed. The details added while writing the design
(aiming aids, pins, how the recorder and the library are built, and the like) were accepted as a
whole and are described in `DESIGN.md`; one of them the owner left out (the ready-made instant
keys), and it is listed here under Keys.

## Core behaviour

- [x] The picture is taken on the key press, before any window of ours appears
- [x] No window of ours takes focus during a capture (acrylic, menus, hover states stay)
- [x] Select on a frozen picture
- [x] One key switches the overlay to the live desktop and back
- [x] Windows only
- [x] Screenshots and recording carry equal weight
- [ ] Linux later, behind interfaces

## Keys

- [x] Take over `PrtSc`
- [x] Take over `Win+Shift+S` (screenshot)
- [x] Take over `Win+Shift+R` (record)
- [ ] Extra keys that copy and save at once with no toolbar (`Ctrl+PrtSc`, `Alt+PrtSc`, `Shift+PrtSc`)
- [x] A settings table where every key has its own mode and after-capture behaviour

## Capture modes

- [x] Rectangle
- [x] Window
- [x] Full screen
- [x] Delay timer (built: tray item for 5 seconds, `delay:N` for 1 to 600)
- [x] Element detection (parts inside a window)
- [x] Scrolling capture (built: `S` on a selection, `A` for the automatic mode)
- [x] Repeat the last region
- [x] Size and aspect presets (built: up to nine, kept in Settings)
- [x] Freeform (built)
- [x] Window shots as seen on screen, corners cut transparent; "window alone" as a toggle
- [x] Pointer captured as its own layer (built: `P` on the overlay and in the editor)

## After the selection

- [x] Annotate in place: one toolbar under the selection, the chosen tool's options on its far side (first "above it"; changed with the owner's approval of the new design on 2026-12-23)
- [x] Typing a Text annotation takes focus only while typing
- [x] Quiet flow: copied and saved at once, with a corner thumbnail (ticked in the edit; first answer was no)
- [x] Editor window opening after a capture (ticked in the edit; first answer was no)

## Annotation

- [x] Arrow, line, rectangle, ellipse
- [x] Pen, highlighter
- [x] Text
- [x] Crop
- [x] Undo and redo
- [x] Redaction: blur, pixelate, solid; burned into whatever leaves the tool
- [x] Numbered steps and callouts
- [x] Spotlight and magnifier
- [x] Measure and colour picker
- [x] Annotations stay editable later
- [ ] Emoji or picture stickers (Snipping Tool has them; never offered)

## Text recognition

Built on 2026-12-23 for the overlay and the editor.

- [x] Copy text
- [x] QR codes and barcodes
- [x] Find sensitive text and redact it in one click
- [x] Windows' built-in engine, with a slot for a better model later
- [ ] Search history by recognised text
- [ ] A bundled recognition model from the start
- [ ] Copy as table (Snipping Tool has it; never offered)

## Recording

- [x] Region, window or whole screen
- [x] Pause and resume, countdown
- [x] A file that survives a crash
- [x] Smooth high frame rates, up to the display's own (143)
- [x] MP4 with AV1 and HEVC (H.264 is the default, at 60); 120 and display rate chosen per recording
- [x] System sound
- [x] One application's sound only
- [x] Controls on a bar on the region's frame; a pill at the top for full screen
- [x] Trim the start, the end and pieces from the middle
- [x] Export as MP4
- [x] Export as animated WebP
- [x] MP4 with H.264
- [ ] Export as GIF
- [ ] Microphone
- [ ] Separate sound tracks
- [ ] Click and key highlights
- [ ] Replay buffer (save the last N seconds)
- [ ] Webcam bubble
- [ ] Built for tutorials with voice
- [ ] Built for hour-long sessions

## HDR

- [x] HDR captured as HDR and converted to a correct SDR picture
- [x] HDR original kept; HDR export of pictures; HDR10 recordings

## Library and files

- [x] History holds every capture, not only the last
- [x] Private library with originals and annotations
- [x] Cleaned by age and total size, once turned on in Settings; starred captures never cleaned
- [x] A flat copy of each capture in an ordinary folder, switchable
- [x] PNG (default), JPEG, WebP, AVIF, JPEG XL
- [ ] Print (Snipping Tool has it; never offered)

## Leaving the tool

- [x] Copy pixels to the clipboard
- [x] Drag out as a file
- [x] Copy as file, as path, as Markdown image link
- [ ] Upload to my own server
- [ ] Open in another application

## Main window

- [x] Strip of recent captures at the left, editor filling the rest; the strip switches to a grid

## How it is built

- [x] Missing toolkit pieces written in mdcap first, offered upstream after
- [x] Video encoding through Windows Media Foundation on the GPU
- [x] Third-party picture encoders in a separate helper program
- [x] Name: `mdcap`
- [x] This phase delivers `DESIGN.md` and stills of every screen drawn with the toolkit
