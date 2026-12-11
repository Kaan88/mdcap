# Capture library

## Frozen overlay element detection

After first presentation, the shot overlay passes the flushed GDI copy to
`Snapshot::read_for_elements` on a background worker. The normal window picks
are available while it prepares an `ElementFreeze`. When that worker wakes
the interface, aiming installs the freeze's index and starts the scan
watchdog. The watchdog keeps the reference frame alive until completion.

On the metadata handoff and each `Event::Wake`, drain `ElementScan::try_recv`
and pass its batches to `ElementIndex::apply`. Redraw when a batch is accepted.
The watchdog posts a wake for each published batch and another on completion,
including a scan that publishes nothing. Use `element_at` for the smallest
verified control in the frontmost selectable window and `window_at` for the
window fallback. Aiming records the painted outline and latches it on
mouse-down. Wake events during the click cannot replace its rectangle.
Drag snapping uses the index's visible candidates. Closing the overlay or
entering live mode drops the scan and index. A WGC refreeze creates a new
index and scan from the refrozen WGC sample. The index rejects batches from
any other freeze even if the same HWND and PID are still present.

The visual snapshot includes disabled and click-through windows that aiming
omits. Their conservative frames occlude rear controls. Snap candidates use
only visible portions of actual window and control edges. UI Automation
control bounds are clipped through their ancestors. Overlap between siblings
suppresses the smaller control when paint order is unknown. A fully visible
control crossing clip bands is offered as one rectangle.

Each worker checks the complete DWM frame and cloak state, reads UI Automation,
then recaptures the visible region's bounds. The key copy and recheck use the
same GDI CAPTUREBLT and XRGB path, including on HDR displays. The comparison
uses the original GDI key copy when the overlay repaints from a GPU rebuild.
On WGC refreeze, the same sessions crop frames with timestamps after the UIA
walk and compare the half-float pixels with matching display color settings.
Unavailable fresh frames and mismatched pixels leave the window fallback.
The worker checks display geometry before recapture and the frame again after it.

The default budgets are 100 ms per window, including the grab and comparison,
and 450 ms overall. Depth 16, 256 control-view nodes per window and four
process-wide provider slots limit work. Each eligible window is visited once
per freeze. The watchdog abandons a stalled worker without waiting for COM and
skips elevated targets and targets whose token status cannot be read.
