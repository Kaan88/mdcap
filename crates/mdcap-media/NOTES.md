# mdcap-media

The Windows video edge of the recorder. `source` (R5) captures displays and regions; `window` (R6) follows a window into a fixed canvas. `convert` (R7) and `encoder` (R8) are declared for later work.

## R5 gate result (7 December 2026, reference desktop, 3440x1440, HDR active, standalone exe)

Run: `cargo run -p mdcap-media --example r5_gate --release -- out/r5`. The program opens WGC on
the primary display and on an odd-sized region, with two flat test windows on screen (one with
`WDA_EXCLUDEFROMCAPTURE`) and the pointer parked over the other, and checks decoded frame pixels
and a GDI screen grab. Evidence images are written to the output folder.

- No yellow border: GO. The borderless request answered `Allowed` for the unpackaged exe and
  `SetIsBorderRequired(false)` succeeded. Yellow pixels in the 8 px screen-edge band: 0 with no
  capture, 0 during capture, 0 in frames. Positive control (same capture, border left on): 9,967.
- Pointer on and off: GO. On: 144 of 1,600 pixels around the hotspot differ from the flat fill.
  Off: 0 of 1,600.
- `WDA_EXCLUDEFROMCAPTURE`: GO. 0 magenta pixels of the excluded window in region and display
  frames; the ordinary green window beside it is present (99.9 to 100 percent).
- Region: odd 903x335 selection comes out 904x336 (the box widened by one real pixel, or the edge repeated at a display edge; the visible size is reported for SPS cropping); the crop is display-local so
  negative origins work (unit-tested, not exercised on a second display).

FP16 smoke: a 3440x1440 R16G16B16A16_FLOAT frame arrives.

Not covered: a second display, HDR FP16 content (R7), drops under load (S6 covers loss).

Window capture reports minimized once when the target is minimized, hidden, or cloaked; it emits restored when all three conditions clear. The recorder must explicitly resume after restoration. Scaling failures use a cropped fallback for that frame, increment `SourceStats::scaling_failures`, and are retried on later frames; `scaling_error` exposes the latest reason.

The window frame pool uses three textures at the D3D11 maximum dimension (16384 x 16384),
and scaling uses another maximum-sized BGRA texture. This can consume several GiB of graphics
memory; device allocation or video-processor limits may prevent capture or scaling. Content
larger than the delivered surface is reported as `GeometryChanged`, rather than silently cropped.
The video processor is reused across resizes, using a source rectangle for the current content.
