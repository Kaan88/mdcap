# Recording discard intents

`tmp/<CaptureId>.recording-discard` records a durable discard request. The filename uses the canonical capture ID. The file is ordinary UTF-8, at most 4 KiB, with the library-relative recording directory as its entire contents and no trailing newline. The path must pass the recording-directory checks and agree with the matching `.recording` marker. Replay requires a journaled recording and an exclusive marker lease.

Write and sync `Deleted` before removing recorder-owned files. Sync the directory changes, retire the `.recording` marker, then retire the `.recording-discard` intent. The recorder and startup recovery share that order. An intent whose marker is already gone can be retired quietly under the journal lock, except a full intent for a take the journal still shows as unfinished: that take lost its marker, so the intent waits until reconciliation (`unmarked.rs`) restores the marker and the replay completes the discard. Startup recovery logs that cleanup and leaves capture files alone in this case.

# Freeform outlines and the pointer object

A freeform selection commits two lines, `selection_rounding=outline` and
`selection_outline=v1;...`. One without the other, a point outside the selection, or a version
this reader does not know makes the capture view-only (`ViewOnly::OutlineDamaged`): the whole
rectangle is shown and nothing can be shared. `exact.png` is written already cut, so the outline
is applied only to a picture read from `original.png`.

A `pointer` line in an object file is `pointer`, a colour that is not used, a size that is always
1, the place of the picture's upper left corner, and the PNG in hexadecimal. The text that was
read is kept and written again unchanged, because the digest in the journal is of the file.
Pictures over 512 pixels a side are refused, before their pixels are allocated.

# Scrolling captures

`scroll::Rows` keeps the finished rows of a page in a file named like a write temporary and locked
while it is open, so every sweep that exists already handles it. `scroll::commit` writes the page
as `exact.png` through `commit_confirmed_picture`. The selection is the region's corner with the
page's size, because older readers check the picture's size against the selection and nothing
else. `selection_piece` lines are of the region, for "last region". The rows are read into one
`Image` for the encoder, so a page needs four bytes a pixel in memory at the end, twice while it
is copied to the clipboard.
