//! Background UI Automation queries for one frozen screenshot.
//!
//! Start after the desktop copy and its metadata are available. The scan posts a wake for
//! each completed window, and the interface can drain batches without waiting for UIA.

mod geometry;
#[cfg(feature = "test-hooks")]
pub mod test_support;
mod uia;
mod verify;
mod worker;

pub use geometry::{ElementIndex, SnapCandidates, smallest_element};
pub use worker::{ElementScan, ScanLimits};

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use mdcap_model::geom::Rect;

use crate::{Clock, FrozenPixels, LiveSample, LiveSampler, Metadata, desktop::VisualWindow};

/// Identity shared by an element scan, its batches and the index for one freeze.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FreezeId(u64);

/// The pixels and window geometry used by element detection for one freeze.
///
/// Constructed on the metadata worker by `crate::Snapshot::read_for_elements`.
pub struct ElementFreeze {
    geometry: Arc<geometry::FreezeGeometry>,
    pixels: Reference,
    clock: Clock,
}

#[derive(Clone)]
pub(crate) enum Reference {
    Gdi(FrozenPixels),
    Live(Arc<LiveSample>, LiveSampler),
}

impl ElementFreeze {
    pub(crate) fn new(
        clock: Clock,
        pixels: Reference,
        metadata: &Metadata,
        visual: &[VisualWindow],
    ) -> Self {
        let id = next_freeze();
        let displays = metadata
            .displays
            .iter()
            .map(|display| display.rect)
            .collect();
        Self {
            geometry: Arc::new(geometry::FreezeGeometry::new(
                id,
                metadata.windows.clone(),
                visual,
                displays,
            )),
            pixels,
            clock,
        }
    }

    /// Builds a window index ready to accept batches for this freeze.
    pub fn index(&self) -> ElementIndex {
        ElementIndex::new(Arc::clone(&self.geometry))
    }
}

fn next_freeze() -> FreezeId {
    static NEXT_FREEZE: AtomicU64 = AtomicU64::new(1);
    FreezeId(NEXT_FREEZE.fetch_add(1, Ordering::Relaxed))
}

/// A visible rectangular piece of a control, in physical desktop pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Element {
    /// The piece that can be outlined or captured as a rectangle.
    pub rect: Rect,
    /// Depth in the control view. The top-level HWND is depth zero and is a window fallback.
    pub depth: usize,
    // Bounds within the window frame, before display clipping and occlusion.
    bounds: Rect,
    // Pieces emitted for the same control have a common, batch-local group.
    group: usize,
}

/// Elements from one successfully walked window. Failed windows keep their snapshot rectangle.
#[derive(Debug)]
pub struct ElementBatch {
    freeze: FreezeId,
    window_index: usize,
    window_identity: (usize, u32),
    elements: Vec<Element>,
}

impl ElementBatch {
    /// Freeze that produced this batch.
    pub fn freeze_id(&self) -> FreezeId {
        self.freeze
    }

    /// Index in the capture's front-to-back window list.
    pub fn window_index(&self) -> usize {
        self.window_index
    }

    /// The sampled HWND and PID.
    pub fn window_identity(&self) -> (usize, u32) {
        self.window_identity
    }

    /// Visible pieces collected for this window.
    pub fn elements(&self) -> &[Element] {
        &self.elements
    }
}
