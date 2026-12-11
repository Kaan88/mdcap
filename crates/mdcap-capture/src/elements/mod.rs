//! Background UI Automation queries for the first frozen screenshot.
//!
//! The scan reads the window list, layout and Z order that the first freeze recorded. It
//! never enumerates the desktop again to replace them: everything it observes later can
//! only rule out control offers. Controls are offered only for opaque rectangular windows on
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

pub use geometry::{ElementIndex, WindowGeometry};
pub use worker::{ElementScan, ScanEvent, ScanLimits};

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use mdcap_model::geom::Rect;

use crate::{Clock, FrozenPixels, Metadata, Stacking, Window};

/// How long working out a frozen picture's window geometry may take. It runs on the
/// overlay thread, the first time before the overlay's first paint.
pub const GEOMETRY_BUDGET: Duration = Duration::from_millis(8);

/// Identity shared by an element scan, its events and the index for one freeze.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FreezeId(u64);

/// The first freeze as element detection reads it: the flushed GDI copy, and the geometry
/// worked out from the window list, stacking record and display layout sampled with it.
pub struct ElementFreeze {
    clock: Clock,
    pixels: FrozenPixels,
    geometry: Arc<geometry::FreezeGeometry>,
    displays: Vec<Rect>,
    // The one window of this process a test may have read. Always `None` in the product.
    fixture: Option<(usize, u32)>,
}

impl ElementFreeze {
    /// Works out, here and now, what the freeze shows of every window pick and where
    /// their visible edges run. This is computation over the three lists only: it asks
    /// Windows nothing and waits for nothing. `metadata` must be the first freeze's own
    /// metadata, the one aiming takes its window picks from.
    ///
    /// `None` when that takes longer than `budget`. Then this freeze has no window
    /// geometry and no element detection: the window list alone decides whole-window
    /// picks, and no control is offered.
    pub fn new(
        clock: Clock,
        pixels: FrozenPixels,
        metadata: &Metadata,
        budget: Duration,
    ) -> Option<Self> {
        let displays: Vec<Rect> = metadata.displays.iter().map(|d| d.rect).collect();
        let geometry = geometry::FreezeGeometry::new(
            next_freeze(),
            metadata.windows.clone(),
            &metadata.stacking,
            &displays,
            &geometry::Deadline::after(budget),
        )?;
        Some(Self {
            clock,
            pixels,
            geometry: Arc::new(geometry),
            displays,
            fixture: None,
        })
    }

    /// The index for this freeze. Whole windows and visible edges are in it from the
    /// start, whether or not a scan ever runs; controls arrive with a scan's reports.
    pub fn index(&self) -> ElementIndex {
        ElementIndex::new(Arc::clone(&self.geometry))
    }
}

/// Works out the window geometry of a picture frozen later, in live mode, from the window
/// list and stacking record read with it, as [`ElementFreeze::new`] does for the first
/// freeze. No controls are ever offered for it. `None` when that takes longer than
/// `budget`: then the window list alone decides.
pub fn window_geometry(
    windows: &[Window],
    stacking: &Stacking,
    displays: &[Rect],
    budget: Duration,
) -> Option<WindowGeometry> {
    geometry::FreezeGeometry::new(
        next_freeze(),
        windows.to_vec(),
        stacking,
        displays,
        &geometry::Deadline::after(budget),
    )
    .map(|geometry| WindowGeometry::new(Arc::new(geometry)))
}

/// Why a window that was asked for its controls offers none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// The node or piece budget ran out before the whole tree was read.
    Budget,
    /// The tree goes deeper than the walk does.
    Depth,
    /// A control region was too fragmented or a visible control had an off-screen parent.
    Skipped,
    /// A control reaches outside its parent.
    Overflow,
    /// A container without size has children.
    Sizeless,
    /// The window's shape, state or the windows in front of it are not as frozen.
    Changed,
    /// The program is elevated, or is this one.
    Protected,
    /// UI Automation failed or was cut off.
    Provider,
    /// The window's time ran out.
    Timeout,
    /// The tree was read whole and holds no control that shows.
    NoControls,
    /// No control's pixels could be confirmed against the frozen copy.
    Unverified,
}

impl Reason {
    /// A fixed word for logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Budget => "budget",
            Self::Depth => "depth",
            Self::Skipped => "skipped",
            Self::Overflow => "overflow",
            Self::Sizeless => "sizeless",
            Self::Changed => "changed",
            Self::Protected => "protected",
            Self::Provider => "provider",
            Self::Timeout => "timeout",
            Self::NoControls => "no-controls",
            Self::Unverified => "unverified",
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
/// Its controls are no longer eligible.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Withdrawal {
    freeze: FreezeId,
    window_index: usize,
    window_identity: (usize, u32),
}

impl Withdrawal {
    /// Position in the freeze's window list.
    pub fn window_index(&self) -> usize {
        self.window_index
    }
}
