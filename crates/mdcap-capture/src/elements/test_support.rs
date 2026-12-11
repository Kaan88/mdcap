//! Deterministic element streams for application tests without a desktop, and the
//! fixture windows for the laptop's real-desktop test.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::Sender,
};

use mdcap_model::geom::Rect;

pub use super::fixture::{LiveFixture, Scenario, with_live_fixture};
use super::{
    ElementBatch, ElementIndex, ElementScan, FreezeId, ScanEvent, Withdrawal,
    geometry::{FreezeGeometry, append_pieces},
    next_freeze,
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

/// A scan fed by hand. The windows are front to back, each one opaque, rectangular and
/// on an SDR display, with the frame it has in the list.
pub fn stream(windows: Vec<Window>, displays: Vec<Rect>) -> (ElementScan, Feed) {
    stream_under(Vec::new(), windows, displays)
}

/// As [`stream`], with these rectangles recorded in front of every window as windows that
/// are no picks: a disabled dialog, a click-through overlay, another mdcap process.
pub fn stream_under(
    covers: Vec<Rect>,
    windows: Vec<Window>,
    displays: Vec<Rect>,
) -> (ElementScan, Feed) {
    let freeze = next_freeze();
    let record = |identity, rect| VisualWindow {
        identity,
        rect,
        frame: Some(rect),
        plain: true,
        clip: None,
    };
    let stacking = Stacking {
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
    };
    let geometry = Arc::new(
        FreezeGeometry::new(
            freeze,
            windows.clone(),
            &stacking,
            &displays,
            &displays,
            &|| true,
        )
        .expect("nothing stops this preparation"),
    );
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
    /// Publishes the prepared index, as the scan does first.
    pub fn ready(&self) {
        self.publish(ScanEvent::Ready(ElementIndex::new(Arc::clone(
            &self.geometry,
        ))));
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
