//! Deterministic element streams for application tests without a desktop.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::Sender,
};

use mdcap_model::geom::Rect;

pub use super::uia::with_live_fixture;
use super::{
    ElementBatch, ElementIndex, ElementScan, FreezeId,
    geometry::{FreezeGeometry, append_pieces},
    next_freeze,
};
use crate::{Window, desktop::VisualWindow};

pub struct Feed {
    freeze: FreezeId,
    window: Window,
    send: Sender<ElementBatch>,
    canceled: Arc<AtomicBool>,
}

pub fn stream(window: Window, displays: Vec<Rect>) -> (ElementIndex, ElementScan, Feed) {
    let freeze = next_freeze();
    let visual = VisualWindow {
        identity: window.identity,
        rect: window.rect,
        frame: Some(window.rect),
    };
    let geometry = Arc::new(FreezeGeometry::new(
        freeze,
        vec![window.clone()],
        &[visual],
        displays,
    ));
    let (scan, send, canceled) = ElementScan::test_stream(freeze);
    (
        ElementIndex::new(geometry),
        scan,
        Feed {
            freeze,
            window,
            send,
            canceled,
        },
    )
}

impl Feed {
    pub fn batch(&self, rect: Rect) -> ElementBatch {
        let mut elements = Vec::new();
        append_pieces(&mut elements, rect, 1, &[self.window.rect], 8);
        ElementBatch {
            freeze: self.freeze,
            window_index: 0,
            window_identity: self.window.identity,
            elements,
        }
    }

    pub fn publish(&self, batch: ElementBatch) {
        self.send.send(batch).unwrap();
    }

    pub fn canceled(&self) -> bool {
        self.canceled.load(Ordering::Acquire)
    }
}
