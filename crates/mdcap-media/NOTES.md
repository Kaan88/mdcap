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
- Region: an odd 903x335 selection comes out 904x336. The box widens by one real pixel, or
  repeats the edge at a display edge. H.264 4:2:0 SPS cropping uses two-pixel units, so the
  one-pixel pad stays coded. R14b writes the visible size in MP4 `tkhd` and a `clap` clean
  aperture anchored at the top left. The crop is display-local. Negative origins have
  unit-test coverage, with a second-display run still pending.

FP16 smoke: a 3440x1440 R16G16B16A16_FLOAT frame arrives.

Not covered: a second display, HDR FP16 content (R7), drops under load (S6 covers loss).

Window capture reports minimized once when the target is minimized, hidden, or cloaked; it emits restored when all three conditions clear. The recorder must explicitly resume after restoration. On a scaling refusal, the recorder holds the last good picture and retries when the window changes size. The standalone `open` API offers a cropped fallback. `SourceStats::scaling_failures` counts the affected frames and `scaling_error` exposes the latest reason.

The window frame pool starts at the initial monitor size plus 64 pixels on each side for invisible
maximized-window borders, or the window's initial content size, whichever is larger on each axis.
The scaler allocates for window content and reuses its processor until content outgrows it. If
content outgrows the pool, the source skips the clipped frame, recreates the pool and waits for a
complete frame. WGC may wait for the window's next update. Stale textures after recreation and
content exceeding the D3D11 dimension limit are skipped.

Before content-sized scaling, a live test on the reference desktop (3440 x 1440, BGRA8,
401 x 301 test window) queried the
adapter's local `CurrentUsage`: 0 bytes before opening, 32,706,560 after the first frame, and
82,477,056 after starting the scaler, a 49,770,496-byte increase. These process-level snapshots
include device, canvas, test and driver allocations and do not isolate the pool; WGC may allocate
buffers lazily. The 3568 x 1568 scaler texture has 22,378,496 bytes of pixel payload; three pool
textures at that size have up to 67,135,488 bytes of pixel payload, before driver overhead.

With content-sized scaling, the same test widened the window to 800 x 300 and allocated an
800 x 300 scaler texture with 960,000 bytes of pixel payload. Local usage rose from 32,706,560 to
35,946,496 bytes on that run. The live test also verified that a simulated processor refusal
skips the resized frame and capture resumes when the size is supported again.

Both WGC sources set `MinUpdateInterval` to zero (R15). Without it WGC delivered at most about
60 pictures a second on the 143.975 Hz reference display: every third composition, 20.84 ms
apart, with an independent phase per session. A change could then be stamped up to two refreshes
after the compositor showed it, and the recorder's 120 fps and display-rate options were out of
reach. With the setting the R15 live test's own probe session and the recorder saw the flash in
the same composition, with equal `SystemRelativeTime`. Builds before Windows 11 24H2 lack the
setting and keep the default.

## Decoding AV1, HEVC and HDR10 for the trim editor

`decoder::Stream` names the codec and whether the clip is 10-bit PQ. SDR streams come out as NV12,
HDR10 as P010, and the video processor makes the SDR picture. P010 in PQ is used only when
`CheckVideoProcessorFormatConversion` accepts the conversion; otherwise opening the clip fails with a
message, because the picture would have the wrong colours. CI covers the packet feed and the
choice of messages. No AV1, HEVC or HDR10 clip has been decoded by this code on real hardware.
