# Capture library

## Frozen overlay element detection

After the screen copy, start `mdcap_capture::elements::ElementScan::start` on the
metadata worker with the original `Metadata`, `ScanLimits::default()` and
`Some(wake)` from the interface's `Wake::current()`. Hand the scan back with
the metadata. First presentation can proceed while the scan runs.

Build an `ElementIndex` from the same front-to-back window list. On the
metadata handoff and each `Event::Wake`, drain `ElementScan::try_recv` until
the queue is empty or disconnected and apply the batches with
`ElementIndex::apply`. Redraw when a batch is accepted. Use
`ElementIndex::element_at` for the smallest visible control in the frontmost
window at the pointer, with `window_at` for the window fallback. Keep the
original window picks available while the scan runs. For drags, feed the two
lists from `snap_candidates` to `mdcap_model::snap::snap_edge` for the moving
axes when snapping is enabled. Coordinates are physical desktop pixels,
including negative origins. Drop the scan when the overlay closes or the frozen
sample is replaced. Start from fresh metadata for a new frozen sample and
discard the old index.

The default budgets are 100 ms per window and 450 ms per scan, with depth 16
and 256 control-view nodes per window. The watchdog bounds the total published
geometry and can move past a stalled provider without waiting for COM to
return. An unfinished window contributes no element batch. Four process-wide
provider slots cap the number of active or abandoned MTA workers, including
workers left over from an earlier scan. Saturation leaves the remaining windows
available as window picks. Windows owned by mdcap are filtered by the capture
snapshot, and the provider worker skips elevated targets and targets whose
token status cannot be read.

The clipping uses monitor bounds and the snapshot's front-to-back window
geometry, including its DWM corner estimates and the sampled layered-window
pass-through point. Foreign per-pixel transparency away from that point and
control positions that change after the copy can differ from the frozen image.
