# Capture library

## Frozen overlay element detection

Element detection offers the parts of a window (a button, a panel) as click
targets in the frozen screenshot overlay. The rule above all others is that a
missing offer is fine and a wrong one is not, so the scope is narrow and every
later observation can only take an offer away.

### What is authoritative

`Snapshot::read` enumerates the desktop once, after the first presentation.
`Metadata::windows` is the list of window picks and `Metadata::stacking` is the
record of every visible top-level window from the same enumeration, including
the disabled and click-through windows and other mdcap processes' windows that
are no picks. Window picks, occlusion and snap edges all come from these two
and from `Metadata::displays`. Nothing enumerates again to replace them.

Aiming hit-tests `Metadata::windows` itself. `ElementIndex` holds no window
picks: it answers, by position in that list, whether a window is still
available (`window_available`), which verified control lies under a point
(`element_in`), whether a rectangle is still offered (`offers`), and where a
dragged point snaps (`snap`).

### Scope

Controls are offered only for a window that is all of:

- on SDR displays only: every display its rectangle touches is reported by
  DXGI as attached with the sRGB colour space. An HDR display, or a failed
  query, leaves whole windows only. On an SDR display the GPU step does
  nothing and the GDI copy from the key is the picture on screen.
- plain (`desktop::surface_plain`): not `WS_EX_LAYERED` (alpha, colour key or
  per-pixel alpha), not `WS_EX_TRANSPARENT`, not `WS_EX_NOREDIRECTIONBITMAP`,
  no window region, no system backdrop material;
- without a hit-test hole sampled at the key (`Window::pass_through`);
- with a DWM extended frame and a confirmed uncloaked state at the freeze.

Every other window is a whole-window pick only. It still occludes: each window
recorded in front of a target is cut out of it as its full rectangle, whatever
its shape or transparency. A rounded window counts only the corner pixels it
covers completely.

Not detectable, and so not excluded: glass made with
`DwmExtendFrameIntoClientArea` or blur-behind on a window that has a
redirection surface, and a popup that a program paints inside its own window
over other controls. In both the outlined rectangle is still exactly the
frozen pixels shown inside the outline.

If the overlay repaints a display from another source (`Aim::picture_replaced`
calls `ElementIndex::picture_replaced`), the controls of the windows on that
display are dropped for good. Live mode and a refreeze end element detection.

### The scan

`ElementScan::start` takes an `ElementFreeze` (the flushed GDI copy and copies
of the three metadata fields) and runs everything on a watchdog thread:

1. Preparation, 250 ms at most: the SDR query, then `FreezeGeometry`, which
   computes what the freeze shows of each window, the visible stretches of its
   edges, and the eligible targets. Each loop asks the cancellation flag and
   the deadline before every step.
2. `ScanEvent::Ready(ElementIndex)`.
3. One comparison of every window's frame with the freeze. A window that is
   gone, hidden, minimized, cloaked, owned by another process or at another
   frame is reported as `ScanEvent::Withdrawn`: neither it nor its controls
   are offered again, and its edges stop snapping.
4. The eligible windows front to back, 100 ms each and 450 ms for all, on up
   to four provider threads process-wide. Before the walk and again after the
   fresh pixel copy the worker requires the same frame, a still plain surface,
   and that every window now in front of the target and touching it was
   recorded there with the same rectangle (`desktop::stack_unchanged`).
   Elevated targets and targets whose token cannot be read are skipped.

One scan runs at a time process-wide; a second `start` is refused, not queued.
Dropping the scan cancels preparation and outstanding work. A stalled provider
thread keeps its slot until COM returns and holds only a weak reference to the
frozen bitmap. Depth 16, 256 control-view nodes per window, 1024 pieces per
window and 8192 per scan bound the work.

### The walk (`elements/walk.rs`)

The walk is generic over a `Tree`, so its offers are tested exactly without UI
Automation. A control is clipped to the window frame and to every ancestor,
then to what the freeze shows of the window. Where two siblings overlap, the
provider does not say which is painted on top: the overlap is removed from
both siblings and from everything beneath either. A sibling group that the
node budget cuts short offers none of its members. A control seen in part is
offered as its visible pieces; one that is fully visible across several bands
is one rectangle.

### Pixel verification (`elements/verify.rs`)

After the walk the worker takes a fresh GDI copy of the target's visible
bounds through the same `BitBlt` path as the key copy (the overlay is excluded
from capture) and keeps a control only if every piece is identical in XRGB to
the frozen copy. The display layout must be unchanged and the input desktop
the same.

### Aiming rules (`mdcap-app/src/shot/aim.rs`)

- The hover target is recomputed only when the pointer moves. Scan reports
  update the index silently; the interface does not repaint for them.
- The painter reports what it put on screen (`Aim::presented`) with the input
  clock's reading. A mouse-down takes that outline if it covers the press, is
  still offered and has been up for 64 ms by the press's own message time.
  Otherwise the click is declined: nothing is selected and the overlay stays.
  No hit test is made on mouse-up.
- `ElementIndex::snap` moves a dragged point only onto visible stretches of
  window and control edges, each with its own span; the snapped point lies on
  every stretch it snapped to.

### Laptop fixture

`elements::test_support::with_live_fixture` (feature `test-hooks`) builds one
popup with three buttons and a click-through cover, all owned by the test, and
freezes it. The fixture window is the only window of the own process whose
controls a scan will read. `mdcap-app`'s
`shot::tests::live_own_window_control_rectangles` drives the real overlay with
it; see `docs/live-batch.md`.
