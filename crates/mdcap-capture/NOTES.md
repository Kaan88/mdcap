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

Aiming hit-tests `Metadata::windows` itself for the frontmost pick at a point.
`ElementIndex` holds no window picks: it answers, by position in that list,
whether the freeze shows the window at a point (`window_shows`), which verified
control lies under a point (`element_in`), whether a rectangle is still offered (`offers`), and
where a dragged point snaps (`snap`).

A whole window is offered at a point only where `window_shows` holds: the
point is on a display, inside the window's own shape, and under nothing the
stacking record has in front of it. Where a window that is no pick covers the
point, nothing is offered, not the window behind either. Two kinds of record
do not hide a whole window (`VisualWindow::covers_picks` is false): a
click-through layered window, which may draw nothing there (a GPU overlay, a
highlighter, a share border), one whose rectangle could not be read and
is recorded over the whole desktop, and another mdcap process's window that is
left out of the copy (the recording bar), which the frozen picture does not show. Both still cut every control region
behind them. Where what the freeze shows of a pick is not known, because it is
past the first 128 picks or its region fragments past the limit,
`window_shows` holds wherever the window list has it: the list decides for
that window, as with no geometry at all. A maximised window
is cut to its monitor, in what it shows and in the rectangle a pick of it
takes: its frame overhangs the monitor and the compositor shows none of the
overhang. On a picture frozen on Tab the confirmed picture is cut the same
way (`Stacking::clip_of`), so it is what was outlined.

When live capture fails and the overlay falls back from the live desktop to
the last picture frozen on Tab, or to the first freeze, `Aim` takes that
picture's window list and geometry again (`aim_at_refrozen`,
`Aim::back_to_key`). The first freeze's controls stay ended.

All of this is in `ElementFreeze::index()`, which `ElementFreeze::new` works
out on the spot from the three lists: plain computation that asks Windows
nothing, on the overlay thread before its first paint. Whole windows, `W` and
snapping are therefore in force from the overlay's first paint and never depend
on the scan. If the scan cannot start, ends without a report or runs out of
time, windows are offered exactly the same and controls are simply absent.

The computation has a hard budget, `GEOMETRY_BUDGET` (8 ms), read inside its
loops (`geometry::Deadline`: the clock on every window and on every 32nd cut).
With 128 picks against up to 4096 recorded windows it could otherwise delay
the overlay. When the budget runs out, `ElementFreeze::new` returns `None` and
that freeze has no geometry and no scan: aiming picks from `Metadata::windows`
alone (`Aim::listed_target_at`: no occlusion by windows that are no picks, no
maximised clipping, no snapping) and no control is offered. The overlay logs
`elements geometry=key us=N` either way, with the reason when it ran out.

The window geometry (`WindowGeometry`) and the controls (`ElementIndex`) are
held apart by `Aim`. The controls belong to the first freeze only and end with
live mode (`Aim::picture_live`), which drops the geometry too: the live desktop
is not a frozen picture. A refreeze (`Tab` in live mode) asks the live worker
for its frames with `LiveCapture::sample_to_freeze`, which reads the window
list afresh with its stacking record once the frames are retained.
`elements::window_geometry` works that out as above, under the same budget
(logged as `elements geometry=refreeze us=N`), and `Aim::refrozen` installs the
list and the geometry. Whole-window picks after a refreeze are covered and cut
as on the first freeze, and edges snap; no scan runs and no control is offered.

### Scope

Controls are offered only for a window that is all of:

- on SDR displays only: every display its rectangle touches is reported by
  DXGI as attached with the sRGB colour space. An HDR display, or a failed
  query, leaves whole windows only. On an SDR display the GPU step does
  nothing and the GDI copy from the key is the picture on screen.
- plain (`desktop::surface_plain`): not `WS_EX_LAYERED` (alpha, colour key or
  per-pixel alpha), not `WS_EX_TRANSPARENT`, not `WS_EX_NOREDIRECTIONBITMAP`,
  no window region, no system backdrop material, and per-monitor DPI aware
  (`GetWindowDpiAwarenessContext` is per-monitor or per-monitor v2), so the
  compositor does not scale it and its controls are reported in the pixels
  they are drawn in;
- without a hit-test hole sampled at the key (`Window::pass_through`);
- with a DWM extended frame and a confirmed uncloaked state at the freeze.

Every other window is a whole-window pick only. It still occludes: each window
recorded in front of a target is cut out of it as its full rectangle, whatever
its shape or transparency. A rounded window counts only the corner pixels it
covers completely.

Not detectable, and so not excluded: glass made with
`DwmExtendFrameIntoClientArea` or blur-behind on a window that has a
redirection surface. The outlined rectangle is still exactly the frozen pixels
shown inside the outline.

If the overlay repaints a display from another source (`Aim::picture_replaced`
calls `ElementIndex::picture_replaced`), the controls of the windows on that
display are dropped for good. Live mode and a refreeze end control detection.

### The scan

`ElementScan::start` takes the `ElementFreeze` and runs the rest on a watchdog
thread. Its reports change only the control offers:

1. Preparation, 250 ms at most: the SDR query, which settles once which of the
   plain windows are eligible (`FreezeGeometry::admit`). Until then, and if it
   never answers, no window is a target and `ElementIndex::apply` refuses
   every batch.
2. `ScanEvent::Prepared`, with the number of picks and of eligible windows.
3. One comparison of every window's frame with the freeze. A window that is
   gone, hidden, minimized, cloaked, owned by another process or at another
   frame is reported as `ScanEvent::Withdrawn`. Its controls stop being
   eligible. Whole-window picks and snap edges still use the frozen geometry.
4. The eligible windows front to back, 100 ms each and 450 ms for all, on up
   to four provider threads process-wide. Before the walk and again after the
   fresh pixel copy the worker requires the same frame, a still plain surface,
   and that every window now in front of the target and touching it was
   recorded there with the same rectangle (`desktop::stack_unchanged`). The
   only windows passed over are the overlay's own, known by belonging to this
   process and being left out of capture; any other window of this process
   counts like anyone else's, at the freeze and afterwards.
   Elevated targets and targets whose token cannot be read are skipped.
   One provider thread serves the whole scan, so COM and the UI Automation
   client are set up once; a thread that stalls in another program is left
   behind with its slot and the next window gets a fresh one. A provider
   thread releases the client and leaves its apartment itself, as its last
   act (`uia::close_session`, also when a walk panics): the thread-local that
   holds them is empty by the time its destructor runs under the loader lock.
5. For every eligible window asked, one report: `ScanEvent::Elements`, or
   `ScanEvent::Withheld` with the reason (`budget`, `depth`, `overflow`,
   `sizeless`, `skipped`, `changed`, `protected`, `provider`, `timeout`, `no-controls`,
   `unverified`), or `Withdrawn`. `Aim` turns them into lines for the
   capture's log (`elements windows=N eligible=M`, `elements window=I
   offered=K`, `elements window=I withheld=reason`), so that real use shows
   how often controls are offered at all.

One scan runs at a time process-wide; a second `start` is refused, not queued.
The slot is given back before the scan's end can be observed.

The deadlines of preparation are cooperative: the SDR query
(`Warm::sdr_outputs`) asks before each DXGI output, but a DXGI call itself
cannot be interrupted. A call that never returns keeps the watchdog, and with
it the process's scan slot, for good. Every later freeze of that process then
offers whole windows only, which is safe. A start refused while the slot has
been held for longer than a scan's limits (preparation plus the overall
deadline) says so: the log line reads `elements not started: The element scan
slot has been held for N ms, longer than a scan's M ms limit: a call is stuck`
instead of `An element scan is still running`.
Dropping the scan cancels preparation and outstanding work. A stalled provider
thread keeps its slot until COM returns and holds only a weak reference to the
frozen bitmap. Depth 16, 256 control-view nodes per window, 1024 pieces per
window and 8192 per scan bound the work.

### The walk (`elements/walk.rs`)

The walk is generic over a `Tree`, so its offers are tested exactly without UI
Automation. It offers controls only for a tree it has read completely: every
node to the bottom, those beneath a node reported off screen included. A part
it has not read may hold a popup painted over the controls it has, so any of
these ends the walk with no controls for the window, which stays a whole-window
pick:

- the node budget (256) or the piece budget runs out with nodes unread
  (`Stopped::Budget`);
- the tree goes deeper than the walk (16 levels, `Stopped::Depth`);
- a control region fragments beyond the region limit, or a control with size
  that is not reported off screen lies beneath one that is: where it is painted
  is unknown (`Stopped::Skipped`);
- a control that is not reported off screen reaches outside its parent: an
  absolutely positioned dropdown, a popup, a partly scrolled-out row whose
  provider does not clip it (`Stopped::Overflow`);
- a container without size has children, a portal root
  (`Stopped::EmptyContainer`);
- a deadline, a cancellation or a provider failure (`Stopped::Ended`).

Where nothing of a control can be offered (it lies outside the frame, behind
another window or wholly under a sibling) its subtree is still read and checked,
with nothing to offer in, and counts against the budgets. The window's own rectangle counts
as reported, invisible resize borders included, so a caption that reaches
into them is inside it and is cut to the DWM frame.

Most large programs (browsers, long lists) exceed the node budget and so offer
whole windows only. That is accepted; the log line per window gives the number.

A control is then cut to what the freeze shows of the window. Where two
siblings overlap, the provider does not say which is painted on top: the
overlap is removed from both siblings and from everything beneath either. A
control seen in part is offered as its visible pieces; one that is fully
visible across several bands is one rectangle.

### Pixel verification (`elements/verify.rs`)

After the walk the worker takes a fresh GDI copy of the target's visible
bounds through the same `BitBlt` path as the key copy (the overlay is excluded
from capture) and keeps a control only if every piece is identical in XRGB to
the frozen copy. The display layout must be unchanged and the input desktop
the same.

### Aiming rules (`mdcap-app/src/shot/aim.rs`)

- The hover target is recomputed only when the pointer moves. Controls and
  withdrawals update the index silently; the interface does not repaint for
  them. No scan report causes a repaint.
- The painter reports what it put on screen (`Aim::presented`) with the input
  clock's reading. A mouse-down takes that outline if it covers the press, is
  still offered there, and has been that outline for 64 ms by the press's own
  message time. The 64 ms run from the paint that first showed this target in
  place of a different one; hiding and showing the same outline (a press and
  release, `Esc`) does not restart them. Showing the live desktop does
  (`Shown::Live` clears the record): after a refreeze the same outline is over
  a new picture.
- Any other press with no selection up takes the whole window the freeze
  shows under the press (`window_target_at`). With a selection up, a click
  outside it only clears it, also on the live desktop, where otherwise a press
  takes the listed window under it. No hit test is made on mouse-up.
- `WindowGeometry::snap` moves a dragged point only onto visible stretches of
  window and (first freeze only) control edges, each with its own span; the
  snapped point lies on every stretch it snapped to.

### Laptop fixture

`elements::test_support::with_live_fixture` (feature `test-hooks`) builds one
popup with three buttons and a click-through cover, all owned by the test, and
freezes it. The fixture window is the only window of the own process whose
controls a scan will read. `mdcap-app`'s
`shot::tests::live_own_window_control_rectangles` drives the real overlay with
it; see `docs/live-batch.md`.

## The pointer's picture

The cursor is drawn once over black and once over white with `DrawIconEx`; the difference gives its
transparency. A pixel that is darker over white than over black inverts the screen
(`desktop.rs::inverting`). `cursor_picture` turns those pixels black and gives them a white edge
where the picture was clear, in a picture one pixel larger on each side with the hot spot moved
along. A test draws such a cursor made with `CreateCursor`; the caret of a real cursor scheme has
not been looked at by hand.

## Scrolling captures

`scroll.rs` holds the system's side: `RegionCopy` (one GDI section, reused), `WheelTarget` and the
test window. `BitBlt` is called without `CAPTUREBLT`, because with it Windows hides and shows the
pointer for every copy. `WheelTarget` posts `WM_MOUSEWHEEL` to a handle and looks before each turn
whether that window is still at the point. `SendInput` would go to whatever is under the pointer.
`Overlay::suspend` hides the windows and drops the early keys, the keys and the wheel hook;
`resume` brings back what was there. Wine cannot run any of this: it has no
`WDA_EXCLUDEFROMCAPTURE`, and mdcap makes no window without it.

## Screen readers

`spoken.rs` names windows and announces them. A window without a UI Automation provider gets the
system's own, whose name is the window text; `SetWindowTextW` raises the name change by itself.
`IAccPropServices::SetHwndProp` adds the live setting and the role, which that provider reads. The
annotation outlives the call and goes with the window, so nothing clears it. All of it is on the
`announcer` thread, which keeps its one COM object. `Overlay::spoken` finds a panel's window by its
rectangle, the smallest one that holds it: a panel drawn with a shadow has a larger window, and
the overlay hands its windows out anew at every paint. Panels' words are in `mdcap_draw::spoken`,
which takes any iterator over `toolbar::Item`.
