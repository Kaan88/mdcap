//! Background UI Automation queries for one frozen screenshot.
//!
//! Start after the desktop copy and its metadata are available. The scan posts a wake for
//! each completed window, and the interface can drain batches without waiting for UIA.

mod geometry;
mod uia;
mod worker;

pub use geometry::{ElementIndex, SnapCandidates, smallest_element};
pub use worker::{ElementScan, ScanLimits};

use mdcap_model::geom::Rect;

/// A visible rectangular piece of a control, in physical desktop pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Element {
    /// The piece that can be outlined or captured as a rectangle.
    pub rect: Rect,
    /// Depth in the control view. The top-level HWND is depth zero and is a window fallback.
    pub depth: usize,
    // Bounds within the window frame, before display clipping and occlusion.
    bounds: Rect,
}

/// Elements from one successfully walked window. Failed windows keep their snapshot rectangle.
#[derive(Debug)]
pub struct ElementBatch {
    window_index: usize,
    window_identity: (usize, u32),
    elements: Vec<Element>,
}

impl ElementBatch {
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
