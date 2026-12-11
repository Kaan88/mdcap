//! Background UI Automation queries for the first frozen screenshot.
//!
//! The scan reads the window list, layout and Z order that the first freeze recorded. It
//! never enumerates the desktop again to replace them: everything it observes later can
//! only withdraw a target. Controls are offered only for opaque rectangular windows on
//! SDR displays, where the frozen GDI copy is the picture on screen.

#[cfg(feature = "test-hooks")]
mod fixture;
mod geometry;
#[cfg(feature = "test-hooks")]
pub mod test_support;
mod uia;
mod verify;
mod walk;
mod worker;

pub use geometry::ElementIndex;
pub use worker::{ElementScan, ScanEvent, ScanLimits};

use std::sync::atomic::{AtomicU64, Ordering};

use mdcap_model::geom::Rect;

use crate::{Clock, FrozenPixels, Metadata, Stacking, Window};

/// Identity shared by an element scan, its events and the index for one freeze.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FreezeId(u64);

/// The first freeze as element detection reads it: the flushed GDI copy and a copy of the
/// window list, stacking record and display layout sampled with it.
///
/// Building one only copies. All work happens in [`ElementScan::start`].
pub struct ElementFreeze {
    clock: Clock,
    pixels: FrozenPixels,
    windows: Vec<Window>,
    stacking: Stacking,
    displays: Vec<Rect>,
    // The one window of this process a test may have read. Always `None` in the product.
    fixture: Option<(usize, u32)>,
}

impl ElementFreeze {
    /// Copies what the scan reads. `metadata` must be the first freeze's own metadata, the
    /// one aiming takes its window picks from.
    pub fn new(clock: Clock, pixels: FrozenPixels, metadata: &Metadata) -> Self {
        Self {
            clock,
            pixels,
            windows: metadata.windows.clone(),
            stacking: metadata.stacking.clone(),
            displays: metadata.displays.iter().map(|d| d.rect).collect(),
            fixture: None,
        }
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
    /// Depth in the control view. Direct children of the window are depth one.
    pub depth: usize,
    // Bounds within the window frame and every ancestor, before occlusion.
    bounds: Rect,
    // Pieces emitted for the same control have a common, batch-local group.
    group: usize,
}

/// Elements from one successfully walked and verified window.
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

    /// Index in the first freeze's front-to-back window list.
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

/// A window of the first freeze that a later look found moved, resized, hidden or gone.
/// Neither its controls nor the window itself may be offered any more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Withdrawal {
    freeze: FreezeId,
    window_index: usize,
    window_identity: (usize, u32),
}
