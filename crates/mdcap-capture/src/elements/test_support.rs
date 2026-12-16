//! Deterministic element streams for application tests without a desktop, and the
//! fixture windows for the laptop's real-desktop test.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::Sender,
    },
    time::Duration,
};

use mdcap_model::geom::Rect;

pub use super::fixture::{LiveFixture, Scenario, with_live_fixture};
use super::{
    ElementBatch, ElementIndex, ElementScan, FreezeId, Reason, ScanEvent, ScanLimits, Withdrawal,
    geometry::{Deadline, FreezeGeometry, append_pieces},
    next_freeze,
    worker::{WorkerPermit, occupy_scan_slot},
};
use crate::{Stacking, Window, desktop::VisualWindow};

/// The sending side of a scan that runs no thread and touches no desktop.
pub struct Feed {
    freeze: FreezeId,
    windows: Vec<Window>,
    geometry: Arc<FreezeGeometry>,
    send: Sender<ScanEvent>,
    canceled: Arc<AtomicBool>,
}

/// The process's one scan slot, taken as a scan still running holds it. Another scan
/// cannot start until this is dropped.
pub struct BusyScanSlot {
    _permit: WorkerPermit,
}

/// Takes the scan slot. `None` when a scan is running.
pub fn busy_scan_slot() -> Option<BusyScanSlot> {
    occupy_scan_slot().map(|permit| BusyScanSlot { _permit: permit })
}

/// A scan fed by hand. The windows are front to back, each one opaque, rectangular and
/// on an SDR display, with the frame it has in the list.
pub fn stream(windows: Vec<Window>, displays: Vec<Rect>) -> (ElementScan, Feed) {
    stream_under(Vec::new(), windows, displays)
}

/// A scan fed by hand for one window that is maximised on `monitor`, which its frame
/// overhangs.
pub fn stream_maximised(window: Window, monitor: Rect, displays: Vec<Rect>) -> (ElementScan, Feed) {
    build(Vec::new(), vec![window], Some(monitor), displays)
}

/// As [`stream`], with these rectangles recorded in front of every window as windows that
/// are no picks: a disabled dialog, a click-through overlay, another mdcap process.
pub fn stream_under(
    covers: Vec<Rect>,
    windows: Vec<Window>,
    displays: Vec<Rect>,
) -> (ElementScan, Feed) {
    build(covers, windows, None, displays)
}

/// A stacking record of these windows, each maximised on `monitor`.
pub fn stacking_maximised(windows: &[Window], monitor: Rect, displays: &[Rect]) -> Stacking {
    record(&[], windows, Some(monitor), displays)
}

/// The stacking record [`stream_under`] freezes with: the covers in front, as windows
/// that are no picks, then the windows, all of them plain.
pub fn stacking_under(covers: &[Rect], windows: &[Window], displays: &[Rect]) -> Stacking {
    record(covers, windows, None, displays)
}

/// The index [`ElementFreeze::new`](super::ElementFreeze::new) gives a freeze of these
/// windows with these covers in front, worked out within `budget`. `None` when it would
/// take longer.
pub fn index_within(
    covers: &[Rect],
    windows: &[Window],
    displays: &[Rect],
    budget: Duration,
) -> Option<ElementIndex> {
    let geometry = FreezeGeometry::new(
        next_freeze(),
        windows.to_vec(),
        &stacking_under(covers, windows, displays),
        displays,
        &Deadline::after(budget),
    )?;
    geometry.admit(displays);
    Some(ElementIndex::new(Arc::new(geometry)))
}

fn record(covers: &[Rect], windows: &[Window], clip: Option<Rect>, displays: &[Rect]) -> Stacking {
    let record = |identity, rect| VisualWindow {
        identity,
        rect,
        frame: Some(rect),
        plain: true,
        clip,
        covers_picks: true,
    };
    Stacking {
        bounds: displays
            .iter()
            .copied()
            .reduce(Rect::union)
            .unwrap_or_default(),
        windows: covers
            .iter()
            .enumerate()
            .map(|(cover, &rect)| record((usize::MAX - cover, 0), rect))
            .chain(
                windows
                    .iter()
                    .map(|window| record(window.identity, window.rect)),
            )
            .collect(),
    }
}

fn build(
    covers: Vec<Rect>,
    windows: Vec<Window>,
    clip: Option<Rect>,
    displays: Vec<Rect>,
) -> (ElementScan, Feed) {
    let freeze = next_freeze();
    let stacking = record(&covers, &windows, clip, &displays);
    let geometry = FreezeGeometry::new(
        freeze,
        windows.clone(),
        &stacking,
        &displays,
        &Deadline::after(Duration::from_secs(3600)),
    )
    .expect("a test freeze has time to work out its geometry");
    geometry.admit(&displays);
    let geometry = Arc::new(geometry);
    let (scan, send, canceled) = ElementScan::test_stream();
    (
        scan,
        Feed {
            freeze,
            windows,
            geometry,
            send,
            canceled,
        },
    )
}

impl Feed {
    /// The index of the freeze, as [`super::ElementFreeze::index`] gives it before any
    /// scan runs: whole windows and edges, no controls.
    pub fn index(&self) -> ElementIndex {
        ElementIndex::new(Arc::clone(&self.geometry))
    }

    /// Starts a real scan of this freeze, through the process-wide slot that
    /// [`ElementScan::start`] takes, on work that touches no desktop: no window has moved
    /// and every eligible window fails in its provider. Fails as `start` does when
    /// another scan holds the slot.
    pub fn start(&self, limits: ScanLimits) -> std::io::Result<ElementScan> {
        ElementScan::start_offline(Arc::clone(&self.geometry), limits)
    }

    /// Publishes the end of preparation, as the scan does first.
    pub fn ready(&self) {
        self.publish(ScanEvent::Prepared {
            windows: self.windows.len(),
            eligible: self.geometry.targets().len(),
        });
    }

    /// The report that the window at `window` offers no controls.
    pub fn withheld(&self, window: usize, reason: Reason) -> ScanEvent {
        ScanEvent::Withheld {
            window_index: window,
            reason,
        }
    }

    /// A batch with these controls, each fully visible, for the window at `window`.
    pub fn batch(&self, window: usize, controls: &[Rect]) -> ScanEvent {
        let mut elements = Vec::new();
        for &rect in controls {
            append_pieces(&mut elements, rect, 1, &[self.windows[window].rect], 64);
        }
        ScanEvent::Elements(ElementBatch {
            freeze: self.freeze,
            window_index: window,
            window_identity: self.windows[window].identity,
            elements,
        })
    }

    /// The report that the window at `window` has moved.
    pub fn withdrawal(&self, window: usize) -> ScanEvent {
        ScanEvent::Withdrawn(Withdrawal {
            freeze: self.freeze,
            window_index: window,
            window_identity: self.windows[window].identity,
        })
    }

    pub fn publish(&self, event: ScanEvent) {
        self.send.send(event).unwrap();
    }

    /// Whether the receiving scan was dropped.
    pub fn canceled(&self) -> bool {
        self.canceled.load(Ordering::Acquire)
    }
}
