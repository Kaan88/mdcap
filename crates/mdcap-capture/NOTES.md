# Capture library

## Frozen overlay element detection

After the GDI copy is flushed, pass `capture.share()` to
`Snapshot::read_for_elements` on the metadata worker. It returns the ordinary
metadata and an `ElementFreeze` tied to that GDI bitmap. Build the index with
`freeze.index()` and start `ElementScan::start(&freeze, ScanLimits::default(),
Some(wake))`, using the interface's `Wake::current()`. First presentation can
proceed while the worker runs. The scan keeps the reference bitmap alive until
completion. The overlay integration is pending.

On the metadata handoff and each `Event::Wake`, drain `ElementScan::try_recv`
and pass its batches to `ElementIndex::apply`. Redraw when a batch is accepted.
The watchdog posts a wake for each published batch and another on completion,
including a scan that publishes nothing. Use `element_at` for the smallest
verified control in the frontmost selectable window and `window_at` for the
window fallback. Feed the lists from `snap_candidates` to
`mdcap_model::snap::snap_edge` for drag snapping. Drop the scan on close or
entry to live mode. On refreeze, build a fresh index and scan from the new GDI
copy. An index rejects batches from any other freeze, even if the same HWND
and PID are still present.

The visual snapshot includes disabled and click-through windows that aiming
omits. Their conservative frames occlude rear controls. Snap candidates use
only visible portions of actual window and control edges. UI Automation
control bounds are clipped through their ancestors. Overlap between siblings
suppresses the smaller control when paint order is unknown. A fully visible
control crossing clip bands is offered as one rectangle.

Each worker checks the complete DWM frame and cloak state, reads UI Automation,
and takes one screen-DC GDI grab of the visible region's bounds. The key copy
and recheck use the same CAPTUREBLT and XRGB path, including on HDR displays.
The worker checks display geometry before the grab and the frame again after it, and
publishes a control only if every offered pixel matches. The comparison uses
the original GDI key copy when the overlay later repaints from a GPU rebuild.
An unavailable or incomparable recapture leaves the original window fallback.

The default budgets are 100 ms per window, including the grab and comparison,
and 450 ms overall. Depth 16, 256 control-view nodes per window and four
process-wide provider slots limit work. Each eligible window is visited once
per freeze. The watchdog abandons a stalled worker without waiting for COM and
skips elevated targets and targets whose token status cannot be read.
