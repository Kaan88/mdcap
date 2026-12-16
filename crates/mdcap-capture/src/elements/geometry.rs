use std::{
    cell::Cell,
    cmp::Reverse,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use mdcap_model::geom::{Pt, Rect};

use super::{Element, ElementBatch, FreezeId, Withdrawal};
use crate::{Stacking, Window};

const MAX_REGION_PIECES: usize = 256;
const MAX_WINDOWS: usize = 128;
const MAX_DISPLAYS: usize = 64;

/// A window whose controls may be offered: opaque, rectangular and wholly on SDR displays.
#[derive(Clone)]
pub(super) struct WindowTarget {
    pub index: usize,
    pub identity: (usize, u32),
    pub frame: Rect,
    pub visible: Vec<Rect>,
    /// Every window the freeze recorded in front of this one and touching its frame.
    pub above: Vec<((usize, u32), Rect)>,
}

/// A window pick whose frame a later look can compare.
#[derive(Clone, Copy)]
pub(super) struct WindowCheck {
    pub index: usize,
    pub identity: (usize, u32),
    pub frame: Rect,
}

/// A visible stretch of a window or control edge. `from..=to` is its span along the edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Segment {
    vertical: bool,
    at: i32,
    from: i32,
    to: i32,
}

impl Segment {
    fn holds(&self, point: Pt) -> bool {
        let (along, across) = if self.vertical {
            (point.y, point.x)
        } else {
            (point.x, point.y)
        };
        across == self.at && (self.from..=self.to).contains(&along)
    }

    fn near(&self, point: Pt, radius: i64) -> bool {
        let (along, across) = if self.vertical {
            (point.y, point.x)
        } else {
            (point.x, point.y)
        };
        (i64::from(self.at) - i64::from(across)).abs() <= radius
            && i64::from(along) >= i64::from(self.from) - radius
            && i64::from(along) <= i64::from(self.to) + radius
    }
}

/// A hard limit on work done on the overlay thread. It reads the clock only every few
/// calls, and once it has run out it stays out.
pub(super) struct Deadline {
    at: Instant,
    calls: Cell<u32>,
    out: Cell<bool>,
}

impl Deadline {
    pub fn after(budget: Duration) -> Self {
        Self {
            at: Instant::now() + budget,
            calls: Cell::new(0),
            out: Cell::new(false),
        }
    }

    /// Reads the clock now.
    pub fn passed(&self) -> bool {
        if !self.out.get() && Instant::now() >= self.at {
            self.out.set(true);
        }
        self.out.get()
    }

    /// For the inner loops: reads the clock on the first call and every 32nd after it.
    pub fn keep_going(&self) -> bool {
        let calls = self.calls.get();
        self.calls.set(calls.wrapping_add(1));
        if calls.is_multiple_of(32) {
            !self.passed()
        } else {
            !self.out.get()
        }
    }
}

/// Everything derived from one freeze's window list, stacking record and layout.
/// Pure computation, done once when the freeze is taken, and never updated. Only which
/// windows may be asked for controls waits for the scan, which knows the SDR displays.
pub(super) struct FreezeGeometry {
    pub id: FreezeId,
    pub bounds: Rect,
    pub checks: Vec<WindowCheck>,
    windows: Vec<Window>,
    displays: Vec<Rect>,
    /// Windows that may be asked for controls if their displays turn out to be SDR.
    candidates: Vec<WindowTarget>,
    targets: OnceLock<Vec<WindowTarget>>,
    /// What the freeze shows of each window pick, by position in the list, for whole-window
    /// picks. Empty for a window that is covered, off the displays or missing from the
    /// record. `None` where it is not known (past the cap, or too fragmented to work out):
    /// there the window list decides, as without any geometry.
    shown: Vec<Option<Vec<Rect>>>,
    /// The monitor of each maximised window pick.
    clips: Vec<Option<Rect>>,
    edges: Vec<Segment>,
}

impl FreezeGeometry {
    /// `None` when the deadline passes first: then nothing of it is used.
    pub fn new(
        id: FreezeId,
        windows: Vec<Window>,
        stacking: &Stacking,
        displays: &[Rect],
        deadline: &Deadline,
    ) -> Option<Self> {
        let keep_going = || deadline.keep_going();
        let mut candidates = Vec::new();
        let mut checks = Vec::new();
        let mut edges = Vec::new();
        let mut shown = vec![None; windows.len()];
        let mut clips = vec![None; windows.len()];
        for (index, window) in windows.iter().take(MAX_WINDOWS).enumerate() {
            if deadline.passed() {
                return None;
            }
            let Some(z) = stacking
                .windows
                .iter()
                .position(|other| other.identity == window.identity)
            else {
                shown[index] = Some(Vec::new());
                continue;
            };
            let record = stacking.windows[z];
            let above = &stacking.windows[..z];
            // For controls, everything in front covers its whole rectangle.
            let visible = visible_region(
                window,
                record.clip,
                above.iter().map(|other| other.rect),
                displays,
                &keep_going,
            );
            // A whole window is not hidden by a click-through window or one whose rectangle
            // could not be read: main offered the window under those, and so does this.
            let doubtful = above
                .iter()
                .any(|other| !other.covers_picks && other.rect.intersect(window.rect).is_some());
            let whole = if doubtful {
                visible_region(
                    window,
                    record.clip,
                    above
                        .iter()
                        .filter(|other| other.covers_picks)
                        .map(|other| other.rect),
                    displays,
                    &keep_going,
                )
            } else {
                visible.clone()
            };
            // A region may be one the deadline cut short. Then none of this is used.
            if deadline.passed() {
                return None;
            }
            shown[index] = whole;
            clips[index] = record.clip;
            let visible = visible.unwrap_or_default();
            let Some(frame) = record.frame else {
                continue;
            };
            checks.push(WindowCheck {
                index,
                identity: window.identity,
                frame,
            });
            for &piece in &visible {
                sides(piece, frame, &mut edges);
            }
            if record.plain && window.pass_through.is_none() && !visible.is_empty() {
                candidates.push(WindowTarget {
                    index,
                    identity: window.identity,
                    frame,
                    visible,
                    above: above
                        .iter()
                        .filter(|other| other.rect.intersect(frame).is_some())
                        .map(|other| (other.identity, other.rect))
                        .collect(),
                });
            }
        }
        Some(Self {
            id,
            bounds: stacking.bounds,
            checks,
            windows,
            displays: displays.to_vec(),
            candidates,
            targets: OnceLock::new(),
            shown,
            clips,
            edges,
        })
    }

    /// Settles, once, which windows may be asked for controls: the candidates that lie
    /// wholly on displays in `sdr`.
    pub fn admit(&self, sdr: &[Rect]) {
        let _ = self.targets.set(
            self.candidates
                .iter()
                .filter(|target| on_sdr(self.windows[target.index].rect, &self.displays, sdr))
                .cloned()
                .collect(),
        );
    }

    /// The windows that may be asked for controls. None until [`Self::admit`].
    pub fn targets(&self) -> &[WindowTarget] {
        self.targets.get().map_or(&[], Vec::as_slice)
    }

    pub fn window_count(&self) -> usize {
        self.windows.len()
    }

    fn window_shows(&self, window: usize, at: Pt) -> bool {
        match self.shown.get(window) {
            Some(Some(pieces)) => pieces.iter().any(|piece| piece.contains(at)),
            // Not known: the window list decides.
            Some(None) => true,
            // No such window in this freeze.
            None => false,
        }
    }

    fn window_clip(&self, window: usize) -> Option<Rect> {
        self.clips.get(window).copied().flatten()
    }
}

/// What one frozen picture shows of each window pick, by position in that freeze's window
/// list, and where the visible window edges run. It is worked out when the picture is
/// frozen, the first one or one taken in live mode, and holds no controls: those are
/// in an [`ElementIndex`], which only the first freeze has.
#[derive(Clone)]
pub struct WindowGeometry(Arc<FreezeGeometry>);

impl WindowGeometry {
    pub(super) fn new(geometry: Arc<FreezeGeometry>) -> Self {
        Self(geometry)
    }

    /// Whether the picture shows that window at the point: the point is on a display,
    /// inside the window's own shape, and under nothing the stacking record has in front
    /// of it, whether or not that thing can itself be picked.
    pub fn window_shows(&self, window: usize, at: Pt) -> bool {
        self.0.window_shows(window, at)
    }

    /// The monitor a maximised window is cut to. Its frame overhangs it.
    pub fn window_clip(&self, window: usize) -> Option<Rect> {
        self.0.window_clip(window)
    }

    /// Moves a dragged point onto the visible window edges, and onto the control edges
    /// of `controls` when they are this picture's, within `radius` pixels. See
    /// [`ElementIndex::snap`].
    pub fn snap(&self, at: Pt, radius: u32, controls: Option<&ElementIndex>) -> Pt {
        match controls {
            Some(controls) if controls.geometry.id == self.0.id => controls.snap(at, radius),
            _ => snap_to(at, radius, self.0.edges.iter().copied()),
        }
    }
}

fn on_sdr(rect: Rect, displays: &[Rect], sdr: &[Rect]) -> bool {
    let mut touched = displays
        .iter()
        .filter(|display| display.intersect(rect).is_some())
        .peekable();
    touched.peek().is_some() && touched.all(|display| sdr.contains(display))
}

fn sides(piece: Rect, whole: Rect, edges: &mut Vec<Segment>) {
    if piece.is_empty() {
        return;
    }
    // A side made by clipping or by a window in front is not an edge of the thing itself.
    for (vertical, at, side, from, to) in [
        (true, piece.x, whole.x, piece.y, piece.bottom()),
        (true, piece.right(), whole.right(), piece.y, piece.bottom()),
        (false, piece.y, whole.y, piece.x, piece.right()),
        (
            false,
            piece.bottom(),
            whole.bottom(),
            piece.x,
            piece.right(),
        ),
    ] {
        if at == side {
            edges.push(Segment {
                vertical,
                at,
                from,
                to,
            });
        }
    }
}

/// Finds the smallest containing control, preferring the deeper control for equal areas.
fn smallest_element(elements: &[Element], at: Pt) -> Option<&Element> {
    elements
        .iter()
        .filter(|element| element.rect.contains(at))
        .min_by_key(|element| (area(element.bounds), Reverse(element.depth)))
}

/// Verified controls and visible edges for the first freeze.
///
/// It holds no window picks of its own. The caller keeps hit testing the first freeze's
/// window list and asks this index, by position in that list, where the window shows
/// and which control lies under a point.
pub struct ElementIndex {
    geometry: Arc<FreezeGeometry>,
    batches: Vec<Vec<Element>>,
    withdrawn: Vec<bool>,
    replaced: Vec<bool>,
}

impl ElementIndex {
    pub(super) fn new(geometry: Arc<FreezeGeometry>) -> Self {
        let count = geometry.windows.len();
        Self {
            geometry,
            batches: vec![Vec::new(); count],
            withdrawn: vec![false; count],
            replaced: vec![false; count],
        }
    }

    /// Freeze accepted by this index.
    pub fn freeze_id(&self) -> FreezeId {
        self.geometry.id
    }

    /// The freeze's window geometry, which outlives these controls.
    pub fn geometry(&self) -> WindowGeometry {
        WindowGeometry::new(Arc::clone(&self.geometry))
    }

    fn matches(&self, freeze: FreezeId, index: usize, identity: (usize, u32)) -> bool {
        freeze == self.geometry.id
            && self
                .geometry
                .windows
                .get(index)
                .is_some_and(|window| window.identity == identity)
    }

    /// Installs a batch if its freeze and window match and the window may still offer
    /// controls. Returns whether it was installed.
    pub fn apply(&mut self, batch: ElementBatch) -> bool {
        let index = batch.window_index;
        if !self.matches(batch.freeze, index, batch.window_identity)
            || self.withdrawn[index]
            || self.replaced[index]
            || !self
                .geometry
                .targets()
                .iter()
                .any(|target| target.index == index)
        {
            return false;
        }
        self.batches[index] = batch.elements;
        true
    }

    /// Makes a window's controls unavailable for the rest of the freeze.
    pub fn withdraw(&mut self, gone: Withdrawal) -> bool {
        let index = gone.window_index;
        if !self.matches(gone.freeze, index, gone.window_identity) {
            return false;
        }
        self.withdrawn[index] = true;
        self.batches[index].clear();
        true
    }

    /// Drops the controls of every window touching a display whose picture on screen is
    /// no longer the frozen GDI copy. The windows themselves stay available.
    pub fn picture_replaced(&mut self, display: Rect) {
        for (index, window) in self.geometry.windows.iter().enumerate() {
            if window.rect.intersect(display).is_some() {
                self.replaced[index] = true;
                self.batches[index].clear();
            }
        }
    }

    /// Whether the freeze shows that window at the point: the point is on a display, inside
    /// the window's own shape, and under nothing the stacking record has in front of it,
    /// whether or not that thing can itself be picked.
    pub fn window_shows(&self, window: usize, at: Pt) -> bool {
        self.geometry.window_shows(window, at)
    }

    /// The monitor a maximised window is cut to. Its frame overhangs it.
    pub fn window_clip(&self, window: usize) -> Option<Rect> {
        self.geometry.window_clip(window)
    }

    /// The smallest verified control of that window under the point.
    pub fn element_in(&self, window: usize, at: Pt) -> Option<&Element> {
        smallest_element(self.batches.get(window)?, at)
    }

    /// Whether that window still offers exactly this rectangle as a control piece.
    pub fn offers(&self, window: usize, rect: Rect) -> bool {
        self.batches
            .get(window)
            .is_some_and(|batch| batch.iter().any(|element| element.rect == rect))
    }

    /// Moves a dragged point onto window and control edges within `radius` pixels.
    ///
    /// An edge is a visible stretch with its own span. The point is moved only where the
    /// result lies on every stretch it snapped to, ends included, so it never lands on the
    /// extension of an edge past a corner, behind another window or off the displays.
    pub fn snap(&self, at: Pt, radius: u32) -> Pt {
        let controls = self.batches.iter().flatten().flat_map(|element| {
            let mut sides_of = Vec::new();
            sides(element.rect, element.bounds, &mut sides_of);
            sides_of
        });
        snap_to(
            at,
            radius,
            self.geometry.edges.iter().copied().chain(controls),
        )
    }
}

/// Moves the point onto the segments within `radius`, as [`ElementIndex::snap`] says.
fn snap_to(at: Pt, radius: u32, segments: impl Iterator<Item = Segment>) -> Pt {
    let radius = i64::from(radius);
    let mut vertical = Vec::new();
    let mut horizontal = Vec::new();
    for segment in segments.filter(|segment| segment.near(at, radius)) {
        if segment.vertical {
            vertical.push(segment);
        } else {
            horizontal.push(segment);
        }
    }
    let moved = |to: Pt| {
        (i64::from(to.x) - i64::from(at.x)).abs() + (i64::from(to.y) - i64::from(at.y)).abs()
    };
    let mut best = (2, 0, at);
    let mut consider = |unsnapped: u8, to: Pt| {
        let option = (unsnapped, moved(to), to);
        if (option.0, option.1, to.x, to.y) < (best.0, best.1, best.2.x, best.2.y) {
            best = option;
        }
    };
    for v in &vertical {
        let to = Pt::new(v.at, at.y);
        if v.holds(to) {
            consider(1, to);
        }
        for h in &horizontal {
            let to = Pt::new(v.at, h.at);
            if v.holds(to) && h.holds(to) {
                consider(0, to);
            }
        }
    }
    for h in &horizontal {
        let to = Pt::new(at.x, h.at);
        if h.holds(to) {
            consider(1, to);
        }
    }
    best.2
}

/// Computes what the freeze shows of a window, from its own shape, the display layout and
/// the rectangles of everything recorded in front of it.
///
/// Each window in front is opaque over its whole rectangle for this purpose, whatever its
/// shape or transparency. `None` if the region becomes too fragmented or is stopped.
pub(super) fn visible_region(
    window: &Window,
    clip: Option<Rect>,
    above: impl IntoIterator<Item = Rect>,
    displays: &[Rect],
    keep_going: &dyn Fn() -> bool,
) -> Option<Vec<Rect>> {
    let mut region = Vec::new();
    for band in window_bands(window) {
        let Some(band) = clip.map_or(Some(band), |clip| band.intersect(clip)) else {
            continue;
        };
        for display in displays.iter().take(MAX_DISPLAYS) {
            if let Some(piece) = band.intersect(*display) {
                // Display rectangles can coincide or overlap. Keep the pieces disjoint.
                let new = cut_region(vec![piece], region.iter().copied(), keep_going)?;
                region.extend(new);
                if region.len() > MAX_REGION_PIECES {
                    return None;
                }
            }
        }
    }
    cut_region(
        region,
        above
            .into_iter()
            .filter_map(|other| other.intersect(window.rect)),
        keep_going,
    )
}

/// Removes the cuts from the region. `None` when it fragments too far or is stopped.
pub(super) fn cut_region(
    mut region: Vec<Rect>,
    cuts: impl IntoIterator<Item = Rect>,
    keep_going: &dyn Fn() -> bool,
) -> Option<Vec<Rect>> {
    let mut next = Vec::new();
    for cut in cuts {
        if !keep_going() {
            return None;
        }
        for piece in region.drain(..) {
            next.extend(subtract(piece, cut).into_iter().flatten());
            if next.len() > MAX_REGION_PIECES {
                return None;
            }
        }
        std::mem::swap(&mut region, &mut next);
        if region.is_empty() {
            break;
        }
    }
    Some(region)
}

fn window_bands(window: &Window) -> Vec<Rect> {
    let mut bands = Vec::new();
    if let Some(rounded) = window.rounded {
        let frame = rounded.frame;
        let radius = rounded
            .radius
            .clamp(0, (frame.w.min(frame.h) / 2).clamp(0, 64));
        // Only pixels the window covers completely count. A blended corner pixel is not
        // the window's own.
        let insets: Vec<i32> = (0..radius)
            .map(|row| {
                (0..radius)
                    .find(|&x| rounded.alpha(Pt::new(frame.x + x, frame.y + row)) == 255)
                    .unwrap_or(radius)
            })
            .collect();
        let mut row = 0;
        for rows in insets.chunk_by(|a, b| a == b) {
            let height = rows.len() as i32;
            let inset = rows[0];
            if inset != 0 {
                let x = frame.x + inset;
                let width = frame.w - 2 * inset;
                bands.push(Rect::new(x, frame.y + row, width, height));
                bands.push(Rect::new(x, frame.bottom() - row - height, width, height));
                row += height;
            }
        }
        bands.push(Rect::new(
            frame.x,
            frame.y + row,
            frame.w,
            frame.h - 2 * row,
        ));
    } else {
        bands.push(window.rect);
    }
    bands
        .into_iter()
        .filter_map(|band| band.intersect(window.rect))
        .collect()
}

fn subtract(rect: Rect, cut: Rect) -> [Option<Rect>; 4] {
    let Some(hit) = rect.intersect(cut) else {
        return [Some(rect), None, None, None];
    };
    [
        Rect::new(rect.x, rect.y, rect.w, hit.y - rect.y),
        Rect::new(rect.x, hit.bottom(), rect.w, rect.bottom() - hit.bottom()),
        Rect::new(rect.x, hit.y, hit.x - rect.x, hit.h),
        Rect::new(hit.right(), hit.y, rect.right() - hit.right(), hit.h),
    ]
    .map(|piece| (!piece.is_empty()).then_some(piece))
}

/// Adds the pieces of one control that lie in `visible`, as one group.
pub(super) fn append_pieces(
    elements: &mut Vec<Element>,
    rect: Rect,
    depth: usize,
    visible: &[Rect],
    limit: usize,
) -> bool {
    let group = elements.len();
    let mut pieces: Vec<_> = visible
        .iter()
        .filter_map(|piece| rect.intersect(*piece))
        .collect();
    if pieces.iter().map(|&piece| area(piece)).sum::<i64>() == area(rect) {
        // The region is disjoint. Full coverage is one control even across several bands.
        pieces.clear();
        pieces.push(rect);
    } else {
        coalesce(&mut pieces);
    }
    if pieces.len() > limit.saturating_sub(elements.len()) {
        return false;
    }
    elements.extend(pieces.into_iter().map(|piece| Element {
        rect: piece,
        depth,
        bounds: rect,
        group,
    }));
    true
}

pub(super) fn area(rect: Rect) -> i64 {
    i64::from(rect.w) * i64::from(rect.h)
}

fn coalesce(pieces: &mut Vec<Rect>) {
    loop {
        let count = pieces.len();
        merge_aligned(pieces, false);
        merge_aligned(pieces, true);
        if pieces.len() == count {
            break;
        }
    }
}

fn merge_aligned(pieces: &mut Vec<Rect>, vertical: bool) {
    let transpose = |rect: Rect| {
        if vertical {
            Rect::new(rect.y, rect.x, rect.h, rect.w)
        } else {
            rect
        }
    };
    pieces.sort_unstable_by_key(|&rect| {
        let rect = transpose(rect);
        (rect.y, rect.h, rect.x)
    });
    let mut kept = 0;
    for i in 0..pieces.len() {
        let next = transpose(pieces[i]);
        if kept != 0 {
            let previous = transpose(pieces[kept - 1]);
            if previous.y == next.y && previous.h == next.h && previous.right() == next.x {
                pieces[kept - 1] = transpose(previous.union(next));
                continue;
            }
        }
        pieces[kept] = pieces[i];
        kept += 1;
    }
    pieces.truncate(kept);
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::desktop::VisualWindow;

    const DISPLAY: Rect = Rect::new(-200, -100, 400, 200);
    const GO: &dyn Fn() -> bool = &|| true;

    /// A deadline no test reaches.
    pub fn unbounded() -> Deadline {
        Deadline::after(Duration::from_secs(3600))
    }

    pub fn window(id: usize, rect: Rect) -> Window {
        Window {
            identity: (id, 1),
            rect,
            rounded: None,
            pass_through: None,
        }
    }

    pub fn plain(window: &Window) -> VisualWindow {
        VisualWindow {
            identity: window.identity,
            rect: window.rect,
            frame: Some(window.rect),
            plain: true,
            clip: None,
            covers_picks: true,
        }
    }

    pub fn stacking(windows: Vec<VisualWindow>) -> Stacking {
        Stacking {
            bounds: Rect::new(-10_000, -10_000, 20_000, 20_000),
            windows,
        }
    }

    fn geometry(
        freeze: u64,
        windows: &[Window],
        visual: Vec<VisualWindow>,
        displays: &[Rect],
        sdr: &[Rect],
    ) -> Arc<FreezeGeometry> {
        let geometry = FreezeGeometry::new(
            FreezeId(freeze),
            windows.to_vec(),
            &stacking(visual),
            displays,
            &unbounded(),
        )
        .unwrap();
        geometry.admit(sdr);
        Arc::new(geometry)
    }

    fn batch(freeze: u64, index: usize, window: &Window, controls: &[Rect]) -> ElementBatch {
        let mut elements = Vec::new();
        for &rect in controls {
            append_pieces(&mut elements, rect, 1, &[window.rect], 64);
        }
        ElementBatch {
            freeze: FreezeId(freeze),
            window_index: index,
            window_identity: window.identity,
            elements,
        }
    }

    fn gone(freeze: u64, index: usize, window: &Window) -> Withdrawal {
        Withdrawal {
            freeze: FreezeId(freeze),
            window_index: index,
            window_identity: window.identity,
        }
    }

    #[test]
    fn smallest_control_uses_area_before_occlusion_then_depth() {
        let at = Pt::new(-8, 8);
        let small = Rect::new(-12, 4, 8, 12);
        let sliver = Rect::new(-8, 8, 1, 1);
        let mut elements = Vec::new();
        append_pieces(&mut elements, Rect::new(-100, 0, 100, 80), 3, &[sliver], 10);
        append_pieces(&mut elements, small, 1, &[small], 10);
        append_pieces(&mut elements, small, 2, &[small], 10);
        assert_eq!(smallest_element(&elements, at), Some(&elements[2]));
        assert_eq!(smallest_element(&elements, Pt::new(-4, 8)), None);
    }

    #[test]
    fn only_plain_windows_wholly_on_sdr_displays_become_targets_and_the_rest_still_occlude() {
        let left = Rect::new(-200, 0, 200, 100);
        let right = Rect::new(0, 0, 200, 100);
        let rear = window(1, Rect::new(-190, 10, 150, 80));
        let shaped = window(2, Rect::new(-120, 20, 60, 40));
        let layered = window(3, Rect::new(-180, 60, 30, 20));
        let on_hdr = window(4, Rect::new(20, 10, 100, 50));
        let straddling = window(5, Rect::new(-60, 70, 90, 20));
        let mut holed = window(6, Rect::new(-190, 80, 20, 6));
        holed.pass_through = Some(Pt::new(-185, 82));
        let windows = [
            shaped.clone(),
            layered.clone(),
            holed.clone(),
            on_hdr.clone(),
            straddling.clone(),
            rear.clone(),
        ];
        let mut visual: Vec<_> = windows.iter().map(plain).collect();
        visual[0].plain = false;
        visual[1].plain = false;
        let prepared = geometry(1, &windows, visual, &[left, right], &[left]);
        // The rear window is the only target. Every other window is cut out of it as a
        // full rectangle, including the shaped, layered and holed ones.
        assert_eq!(prepared.targets().len(), 1);
        let target = &prepared.targets()[0];
        assert_eq!((target.index, target.identity), (5, rear.identity));
        for front in [&shaped, &layered, &holed, &straddling] {
            assert!(
                target
                    .visible
                    .iter()
                    .all(|piece| piece.intersect(front.rect).is_none())
            );
            assert!(target.above.contains(&(front.identity, front.rect)));
        }
        assert!(!target.above.iter().any(|(id, _)| *id == on_hdr.identity));
        let seen: i64 = target.visible.iter().map(|&piece| area(piece)).sum();
        let cut: i64 = [&shaped, &layered, &holed]
            .iter()
            .map(|front| area(front.rect))
            .sum::<i64>()
            + area(straddling.rect.intersect(rear.rect).unwrap());
        assert_eq!(seen, area(rear.rect) - cut);
        // Every window with a frame can still be compared later.
        assert_eq!(prepared.checks.len(), windows.len());

        // With no display known to be SDR there is no target at all.
        let visual: Vec<_> = windows.iter().map(plain).collect();
        assert!(
            geometry(2, &windows, visual, &[left, right], &[])
                .targets()
                .is_empty()
        );
    }

    #[test]
    fn a_window_missing_from_the_stacking_record_or_without_a_frame_offers_nothing() {
        let a = window(1, Rect::new(-100, 0, 80, 60));
        let b = window(2, Rect::new(0, 0, 80, 60));
        let mut frameless = plain(&b);
        frameless.frame = None;
        let geometry = geometry(
            1,
            &[a.clone(), b.clone()],
            vec![frameless],
            &[DISPLAY],
            &[DISPLAY],
        );
        assert!(geometry.targets().is_empty());
        assert!(geometry.checks.is_empty());
        assert!(geometry.edges.is_empty());
        let mut index = ElementIndex::new(geometry);
        // A window the record does not hold is not known to show anywhere. One without a
        // frame shows, but can be neither compared later nor asked for controls.
        assert!(!index.window_shows(0, Pt::new(-90, 10)));
        assert!(index.window_shows(1, Pt::new(10, 10)));
        assert!(!index.apply(batch(1, 0, &a, &[Rect::new(-90, 10, 20, 20)])));
        assert!(!index.apply(batch(1, 1, &b, &[Rect::new(10, 10, 20, 20)])));
        assert!(index.element_in(1, Pt::new(15, 15)).is_none());
        assert_eq!(index.snap(Pt::new(-99, 1), 8), Pt::new(-99, 1));
    }

    #[test]
    fn a_click_through_window_in_front_withholds_controls_but_not_the_whole_window() {
        let rear = window(1, Rect::new(-100, 0, 160, 90));
        // A full-display click-through overlay, or a window whose rectangle could not be
        // read: both are recorded over everything behind them.
        let mut cover = plain(&window(9, DISPLAY));
        cover.covers_picks = false;
        let geometry = geometry(
            1,
            std::slice::from_ref(&rear),
            vec![cover, plain(&rear)],
            &[DISPLAY],
            &[DISPLAY],
        );
        assert!(geometry.targets().is_empty());
        let index = ElementIndex::new(geometry);
        assert!(index.window_shows(0, Pt::new(-90, 10)));
        assert!(index.window_shows(0, Pt::new(59, 89)));
        assert!(!index.window_shows(0, Pt::new(60, 10)));
    }

    #[test]
    fn a_window_past_the_cap_is_left_to_the_window_list() {
        let windows: Vec<_> = (0..MAX_WINDOWS + 2)
            .map(|id| window(id + 1, Rect::new(-200 + id as i32, -100, 10, 10)))
            .collect();
        let visual = windows.iter().map(plain).collect();
        let index = ElementIndex::new(geometry(1, &windows, visual, &[DISPLAY], &[DISPLAY]));
        // Inside the cap, the windows in front cover all but its own rightmost column.
        let inside = MAX_WINDOWS as i32 - 1;
        assert!(!index.window_shows(MAX_WINDOWS - 1, Pt::new(-200 + inside, -95)));
        assert!(index.window_shows(MAX_WINDOWS - 1, Pt::new(-191 + inside, -95)));
        // Past it nothing is known, and the list decides.
        let last = MAX_WINDOWS + 1;
        assert!(index.window_shows(last, Pt::new(-200 + last as i32 + 5, -95)));
    }

    #[test]
    fn a_window_shows_only_where_nothing_in_the_record_covers_it() {
        // A pick, with a window in front of it that is no pick: a disabled dialog, a
        // click-through overlay or another mdcap process's notice.
        let pick = window(1, Rect::new(-150, -50, 200, 120));
        let cover = window(2, Rect::new(-60, -20, 80, 60));
        let displays = [Rect::new(-200, -100, 300, 200)];
        let visual = vec![plain(&cover), plain(&pick)];
        let index = ElementIndex::new(geometry(
            1,
            std::slice::from_ref(&pick),
            visual,
            &displays,
            &displays,
        ));
        for y in (-60..80).step_by(5) {
            for x in (-160..110).step_by(5) {
                let at = Pt::new(x, y);
                let expected =
                    pick.rect.contains(at) && !cover.rect.contains(at) && displays[0].contains(at);
                assert_eq!(index.window_shows(0, at), expected, "{at:?}");
            }
        }
        assert!(!index.window_shows(1, Pt::new(-140, -40)));
    }

    #[test]
    fn a_maximised_window_shows_nothing_of_its_overhang_on_either_monitor() {
        let left = Rect::new(-200, 0, 200, 100);
        let right = Rect::new(0, 0, 200, 100);
        // Maximised on the right monitor: the frame overhangs it by 8 pixels all round.
        let zoomed = window(1, Rect::new(-8, -8, 216, 116));
        let beside = window(2, Rect::new(-100, 20, 96, 60));
        let mut record = plain(&zoomed);
        record.clip = Some(right);
        let windows = [zoomed.clone(), beside.clone()];
        let prepared = geometry(
            1,
            &windows,
            vec![record, plain(&beside)],
            &[left, right],
            &[left, right],
        );
        let seen: i64 = prepared.targets()[0]
            .visible
            .iter()
            .map(|&piece| area(piece))
            .sum();
        assert_eq!(seen, area(right));
        let index = ElementIndex::new(prepared);
        assert!(!index.window_shows(0, Pt::new(-4, 50)));
        assert!(index.window_shows(0, Pt::new(0, 0)));
        assert!(index.window_shows(0, Pt::new(199, 99)));
        // Its edges are off screen and attract nothing.
        assert_eq!(index.snap(Pt::new(-6, 50), 4), Pt::new(-6, 50));
        // A maximised window whose monitor is unknown shows nowhere.
        let mut unknown = plain(&zoomed);
        unknown.clip = Some(Rect::default());
        let index = ElementIndex::new(geometry(
            1,
            std::slice::from_ref(&zoomed),
            vec![unknown],
            &[left, right],
            &[left, right],
        ));
        assert!(!index.window_shows(0, Pt::new(50, 50)));
    }

    #[test]
    fn rounded_corners_count_only_fully_covered_pixels() {
        let frame = Rect::new(-100, 0, 100, 80);
        let mut round = window(1, frame);
        let rounded = mdcap_model::overlay::Rounded { frame, radius: 8 };
        round.rounded = Some(rounded);
        let visible = visible_region(&round, None, [], &[DISPLAY], GO).unwrap();
        let covered = |at: Pt| visible.iter().any(|piece| piece.contains(at));
        for y in 0..10 {
            for x in 0..10 {
                let at = Pt::new(frame.x + x, frame.y + y);
                if covered(at) {
                    assert_eq!(rounded.alpha(at), 255, "{at:?}");
                }
            }
        }
        assert!(!covered(Pt::new(frame.x, frame.y)));
        assert!(covered(Pt::new(frame.x, frame.y + 8)));
        assert!(covered(Pt::new(frame.x + 8, frame.y)));
    }

    #[test]
    fn element_lookup_is_by_window_and_withdrawal_is_permanent() {
        let rear = window(1, Rect::new(-50, 0, 100, 80));
        let front = window(2, Rect::new(-40, 0, 80, 80));
        let windows = [front.clone(), rear.clone()];
        let visual = windows.iter().map(plain).collect();
        let mut index = ElementIndex::new(geometry(1, &windows, visual, &[DISPLAY], &[DISPLAY]));
        let control = Rect::new(-30, 0, 60, 30);
        let at = Pt::new(0, 1);
        // A batch for the wrong identity or freeze is refused.
        assert!(!index.apply(batch(1, 0, &rear, &[control])));
        assert!(!index.apply(batch(2, 0, &front, &[control])));
        assert!(index.element_in(0, at).is_none());
        assert!(index.apply(batch(1, 0, &front, &[control])));
        assert_eq!(index.element_in(0, at).unwrap().rect, control);
        assert!(index.offers(0, control));
        assert!(!index.offers(0, Rect::new(-30, 0, 60, 29)));
        assert!(index.element_in(1, at).is_none());
        assert!(index.element_in(7, at).is_none());

        assert!(!index.withdraw(gone(2, 0, &front)));
        assert!(!index.withdraw(gone(1, 0, &rear)));
        assert!(index.withdraw(gone(1, 0, &front)));
        assert!(index.window_shows(0, at));
        assert!(index.element_in(0, at).is_none());
        assert!(!index.offers(0, control));
        // A batch that was already on its way cannot bring the controls back.
        assert!(!index.apply(batch(1, 0, &front, &[control])));
        assert!(index.element_in(0, at).is_none());
        assert!(!index.window_shows(1, at));
    }

    #[test]
    fn a_replaced_picture_drops_the_controls_of_the_windows_on_that_display_for_good() {
        let left = Rect::new(-200, 0, 200, 100);
        let right = Rect::new(0, 0, 200, 100);
        let a = window(1, Rect::new(-150, 10, 100, 60));
        let b = window(2, Rect::new(50, 10, 100, 60));
        let windows = [a.clone(), b.clone()];
        let visual = windows.iter().map(plain).collect();
        let mut index = ElementIndex::new(geometry(
            1,
            &windows,
            visual,
            &[left, right],
            &[left, right],
        ));
        let in_a = Rect::new(-140, 20, 30, 20);
        let in_b = Rect::new(60, 20, 30, 20);
        assert!(index.apply(batch(1, 0, &a, &[in_a])));
        assert!(index.apply(batch(1, 1, &b, &[in_b])));
        index.picture_replaced(left);
        assert!(index.element_in(0, Pt::new(-130, 25)).is_none());
        assert!(!index.offers(0, in_a));
        assert!(index.window_shows(0, Pt::new(-130, 25)));
        assert!(!index.apply(batch(1, 0, &a, &[in_a])));
        assert_eq!(index.element_in(1, Pt::new(70, 25)).unwrap().rect, in_b);
    }

    #[test]
    fn clipping_removes_monitor_gaps_and_everything_recorded_in_front() {
        let rear = window(1, Rect::new(-120, -20, 240, 100));
        let front = Rect::new(-20, 0, 100, 40);
        let displays = [Rect::new(-100, -50, 100, 100), Rect::new(0, 10, 100, 100)];
        let visible = visible_region(&rear, None, [front], &displays, GO).unwrap();
        let mut elements = Vec::new();
        append_pieces(&mut elements, rear.rect, 1, &visible, 1024);
        let hit = |x, y| smallest_element(&elements, Pt::new(x, y)).is_some();
        assert!(hit(-100, -20));
        assert!(!hit(-101, -20));
        assert!(!hit(30, 9));
        assert!(!hit(-20, 0));
        assert!(!hit(-10, 10));
        assert!(!hit(49, 20));
        assert!(!hit(50, 20));
        assert!(hit(81, 20));
        assert!(!hit(20, 80));
    }

    #[test]
    fn a_control_crossing_an_invisible_band_seam_is_one_rectangle() {
        let rear = window(1, Rect::new(-100, 0, 160, 90));
        let front = Rect::new(-20, 25, 60, 40);
        let visible = visible_region(&rear, None, [front], &[DISPLAY, DISPLAY], GO).unwrap();
        let fully_visible = Rect::new(-90, 18, 30, 40);
        let mut elements = Vec::new();
        append_pieces(&mut elements, fully_visible, 1, &visible, 10);
        assert_eq!(elements.len(), 1);
        assert_eq!(elements[0].rect, fully_visible);

        elements.clear();
        append_pieces(&mut elements, Rect::new(-24, 18, 30, 40), 1, &visible, 10);
        assert_eq!(elements.len(), 2);
        assert!(
            elements
                .iter()
                .all(|element| element.rect.intersect(front).is_none())
        );
    }

    #[test]
    fn nothing_is_a_target_before_the_sdr_displays_are_known_and_they_are_settled_once() {
        let a = window(1, Rect::new(-100, 0, 80, 60));
        let prepared = FreezeGeometry::new(
            FreezeId(1),
            vec![a.clone()],
            &stacking(vec![plain(&a)]),
            &[DISPLAY],
            &unbounded(),
        )
        .unwrap();
        assert!(prepared.targets().is_empty());
        let prepared = Arc::new(prepared);
        let mut index = ElementIndex::new(Arc::clone(&prepared));
        // The window itself shows from the start; a batch has nowhere to go yet.
        assert!(index.window_shows(0, Pt::new(-90, 10)));
        assert!(!index.apply(batch(1, 0, &a, &[Rect::new(-90, 10, 20, 20)])));
        prepared.admit(&[DISPLAY]);
        assert_eq!(prepared.targets().len(), 1);
        prepared.admit(&[]);
        assert_eq!(prepared.targets().len(), 1);
        assert!(index.apply(batch(1, 0, &a, &[Rect::new(-90, 10, 20, 20)])));
        assert!(cut_region(vec![DISPLAY], [Rect::new(0, 0, 1, 1)], &|| false).is_none());
    }

    #[test]
    fn a_snapped_point_lies_on_a_visible_stretch_of_the_edge_it_snapped_to() {
        // The rear window's left part is behind another window and its right part is off
        // the display, so only its top and bottom edges between them can be seen.
        let rear = window(1, Rect::new(-90, 5, 100, 40));
        let occluder = window(2, Rect::new(-95, 0, 20, 60));
        let displays = [Rect::new(-100, 0, 100, 60), Rect::new(0, 60, 100, 40)];
        let windows = [occluder.clone(), rear.clone()];
        let visual = windows.iter().map(plain).collect();
        let index = ElementIndex::new(geometry(1, &windows, visual, &displays, &displays));
        let stays =
            |x, y, radius| assert_eq!(index.snap(Pt::new(x, y), radius), Pt::new(x, y), "{x},{y}");

        // On the visible stretch of the top or bottom edge the point snaps vertically only.
        assert_eq!(index.snap(Pt::new(-40, 9), 8), Pt::new(-40, 5));
        assert_eq!(index.snap(Pt::new(-40, 41), 8), Pt::new(-40, 45));
        // The hidden left edge at x = -90 and the off-display right edge at x = 10 attract
        // nothing, at any height.
        stays(-89, 20, 2);
        stays(-91, 20, 2);
        stays(8, 20, 8);
        stays(12, 20, 8);
        // Beyond the end of its visible stretch the top edge does not continue: not off
        // the display to the right, and not behind the occluder to the left.
        stays(3, 7, 8);
        stays(40, 5, 8);
        stays(-80, 7, 3);
        // The occluder's own right edge is visible and is a different edge.
        assert_eq!(index.snap(Pt::new(-73, 30), 8), Pt::new(-75, 30));
        // Its corner snaps both ways, also from outside the corner.
        assert_eq!(index.snap(Pt::new(-72, 63), 8), Pt::new(-75, 60));
        // Where the rear window's top edge meets the occluder's right edge, both hold.
        assert_eq!(index.snap(Pt::new(-73, 7), 8), Pt::new(-75, 5));
        // Radius zero never moves a point, and far points are untouched.
        stays(-40, 6, 0);
        stays(i32::MAX, i32::MIN, 8);
    }

    #[test]
    fn control_edges_snap_with_their_span_and_clipping_seams_are_not_edges() {
        let window = window(1, Rect::new(-100, 0, 100, 80));
        let visual = vec![plain(&window)];
        let mut index = ElementIndex::new(geometry(
            1,
            std::slice::from_ref(&window),
            visual,
            &[DISPLAY],
            &[DISPLAY],
        ));
        // A control seen only in two strips: x in -96..-93 and -80..-6.
        let bounds = Rect::new(-96, 5, 90, 30);
        let strips = [Rect::new(-100, 0, 7, 80), Rect::new(-80, 0, 80, 80)];
        let mut elements = Vec::new();
        append_pieces(&mut elements, bounds, 1, &strips, 10);
        assert_eq!(elements.len(), 2);
        assert!(index.apply(ElementBatch {
            freeze: FreezeId(1),
            window_index: 0,
            window_identity: window.identity,
            elements,
        }));
        // Its true left edge.
        assert_eq!(index.snap(Pt::new(-94, 20), 3), Pt::new(-96, 20));
        // The seams at -93 and -80 are not edges of the control.
        assert_eq!(index.snap(Pt::new(-92, 20), 1), Pt::new(-92, 20));
        assert_eq!(index.snap(Pt::new(-81, 20), 1), Pt::new(-81, 20));
        // Its top edge exists over the strips and not over the gap between them.
        assert_eq!(index.snap(Pt::new(-50, 7), 3), Pt::new(-50, 5));
        assert_eq!(index.snap(Pt::new(-87, 7), 3), Pt::new(-87, 7));
        // Below the control its left edge does not continue; the window's does.
        assert_eq!(index.snap(Pt::new(-95, 60), 3), Pt::new(-95, 60));
        assert_eq!(index.snap(Pt::new(-98, 60), 3), Pt::new(-100, 60));

        // A withdrawn window loses its control edges.
        assert!(index.withdraw(gone(1, 0, &window)));
        assert_eq!(index.snap(Pt::new(-98, 60), 3), Pt::new(-100, 60));
        assert_eq!(index.snap(Pt::new(-94, 20), 3), Pt::new(-94, 20));
    }

    #[test]
    fn the_window_geometry_snaps_to_its_own_controls_only() {
        let window = window(1, Rect::new(-100, 0, 100, 80));
        let make = |freeze| {
            ElementIndex::new(geometry(
                freeze,
                std::slice::from_ref(&window),
                vec![plain(&window)],
                &[DISPLAY],
                &[DISPLAY],
            ))
        };
        let mut index = make(1);
        let control = Rect::new(-90, 10, 40, 30);
        assert!(index.apply(batch(1, 0, &window, &[control])));
        let geometry = index.geometry();
        assert!(geometry.window_shows(0, Pt::new(-50, 50)));
        assert_eq!(geometry.window_clip(0), None);
        // The window's edge always; the control's only with its own freeze's controls.
        assert_eq!(geometry.snap(Pt::new(-98, 60), 3, None), Pt::new(-100, 60));
        assert_eq!(geometry.snap(Pt::new(-88, 20), 3, None), Pt::new(-88, 20));
        assert_eq!(
            geometry.snap(Pt::new(-88, 20), 3, Some(&index)),
            Pt::new(-90, 20)
        );
        let other = make(2);
        assert_eq!(
            geometry.snap(Pt::new(-88, 20), 3, Some(&other)),
            Pt::new(-88, 20)
        );
        // The geometry outlives the controls.
        drop(index);
        assert!(geometry.window_shows(0, Pt::new(-50, 50)));
    }

    #[test]
    fn geometry_out_of_time_is_not_used_at_all() {
        let windows: Vec<_> = (0..4)
            .map(|id| window(id, Rect::new(-190 + 40 * id as i32, -90, 60, 60)))
            .collect();
        let visual = windows.iter().map(plain).collect();
        let record = stacking(visual);
        assert!(
            FreezeGeometry::new(
                FreezeId(1),
                windows.clone(),
                &record,
                &[DISPLAY],
                &Deadline::after(Duration::ZERO),
            )
            .is_none()
        );
        // With no window to work out, there is nothing to run out of time on.
        assert!(
            FreezeGeometry::new(
                FreezeId(1),
                Vec::new(),
                &record,
                &[DISPLAY],
                &Deadline::after(Duration::ZERO),
            )
            .is_some()
        );

        // Once out, a deadline stays out, also between its readings of the clock.
        let deadline = Deadline::after(Duration::ZERO);
        assert!(!deadline.keep_going());
        assert!((0..100).all(|_| !deadline.keep_going()));
        let deadline = Deadline::after(Duration::from_secs(3600));
        assert!((0..100).all(|_| deadline.keep_going()));
        assert!(!deadline.passed());
    }
}
