use std::{cmp::Reverse, sync::Arc};

use mdcap_model::geom::{Pt, Rect};

use super::{Element, ElementBatch, FreezeId};
use crate::{Window, desktop::VisualWindow};

const MAX_REGION_PIECES: usize = 256;
const MAX_WINDOWS: usize = 128;
const MAX_DISPLAYS: usize = 64;

#[derive(Clone)]
pub(super) struct WindowTarget {
    pub index: usize,
    pub identity: (usize, u32),
    pub frame: Rect,
    pub visible: Vec<Rect>,
}

pub(super) struct FreezeGeometry {
    pub id: FreezeId,
    pub targets: Vec<WindowTarget>,
    windows: Vec<Window>,
    pub displays: Vec<Rect>,
    window_edges: SnapCandidates,
}

impl FreezeGeometry {
    pub fn new(
        id: FreezeId,
        windows: Vec<Window>,
        visual: &[VisualWindow],
        displays: Vec<Rect>,
    ) -> Self {
        let mut targets = Vec::new();
        let mut window_edges = SnapCandidates::default();
        for (index, window) in windows.iter().take(MAX_WINDOWS).enumerate() {
            let Some(z) = visual
                .iter()
                .position(|other| other.identity == window.identity)
            else {
                continue;
            };
            let Some(frame) = visual[z].frame else {
                continue;
            };
            let visible = visible_region(window, &visual[..z], &displays);
            if !visible.is_empty() {
                for &piece in &visible {
                    window_edges.add(piece, frame, Pt::default(), u32::MAX);
                }
                targets.push(WindowTarget {
                    index,
                    identity: window.identity,
                    frame,
                    visible,
                });
            }
        }
        window_edges.sort();
        Self {
            id,
            targets,
            windows,
            displays,
            window_edges,
        }
    }
}

/// Finds the smallest containing control, preferring the deeper control for equal areas.
pub fn smallest_element(elements: &[Element], at: Pt) -> Option<&Element> {
    elements
        .iter()
        .filter(|element| element.rect.contains(at))
        .min_by_key(|element| {
            let bounds = element.bounds;
            (
                i64::from(bounds.w) * i64::from(bounds.h),
                Reverse(element.depth),
            )
        })
}

/// Window fallbacks and completed element batches from the same capture.
pub struct ElementIndex {
    geometry: Arc<FreezeGeometry>,
    batches: Vec<Vec<Element>>,
}

impl ElementIndex {
    pub(super) fn new(geometry: Arc<FreezeGeometry>) -> Self {
        let batches = vec![Vec::new(); geometry.windows.len()];
        Self { geometry, batches }
    }

    /// Freeze accepted by this index.
    pub fn freeze_id(&self) -> FreezeId {
        self.geometry.id
    }

    /// Installs a batch if its freeze and window match. Returns whether it matched.
    pub fn apply(&mut self, batch: ElementBatch) -> bool {
        let index = batch.window_index;
        if batch.freeze != self.geometry.id
            || !self
                .geometry
                .windows
                .get(index)
                .is_some_and(|window| window.identity == batch.window_identity)
        {
            return false;
        }
        self.batches[index] = batch.elements;
        true
    }

    /// Returns the frontmost window at the point, whether or not its element batch arrived.
    pub fn window_at(&self, at: Pt) -> Option<&Window> {
        self.window_index_at(at)
            .map(|index| &self.geometry.windows[index])
    }

    /// Returns an element only from the frontmost window at the point.
    pub fn element_at(&self, at: Pt) -> Option<&Element> {
        smallest_element(&self.batches[self.window_index_at(at)?], at)
    }

    fn window_index_at(&self, at: Pt) -> Option<usize> {
        if !self
            .geometry
            .displays
            .iter()
            .any(|display| display.contains(at))
        {
            return None;
        }
        self.geometry.windows.iter().position(|window| {
            window.rect.contains(at)
                && window.pass_through != Some(at)
                && window.rounded.is_none_or(|rounded| rounded.alpha(at) != 0)
        })
    }

    /// Returns sorted, unique window and element edge coordinates in reach on each axis.
    ///
    /// Radius is inclusive, in physical pixels. Each axis is independent, as in the model's
    /// drag snapping. Pass the returned lists to `mdcap_model::snap::snap_edge`.
    pub fn snap_candidates(&self, at: Pt, radius: u32) -> SnapCandidates {
        let mut candidates = self.geometry.window_edges.in_reach(at, radius);
        for element in self.batches.iter().flatten() {
            candidates.add(element.rect, element.bounds, at, radius);
        }
        candidates.sort();
        candidates
    }
}

/// Edge coordinates near the dragged point.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SnapCandidates {
    /// Left and right edge coordinates.
    pub x: Vec<i32>,
    /// Top and bottom edge coordinates.
    pub y: Vec<i32>,
}

impl SnapCandidates {
    fn sort(&mut self) {
        self.x.sort_unstable();
        self.x.dedup();
        self.y.sort_unstable();
        self.y.dedup();
    }

    fn in_reach(&self, at: Pt, radius: u32) -> Self {
        fn axis(values: &[i32], at: i32, radius: u32) -> Vec<i32> {
            let min = i64::from(at) - i64::from(radius);
            let max = i64::from(at) + i64::from(radius);
            let start = values.partition_point(|&edge| i64::from(edge) < min);
            let end = values.partition_point(|&edge| i64::from(edge) <= max);
            values[start..end].to_vec()
        }
        Self {
            x: axis(&self.x, at.x, radius),
            y: axis(&self.y, at.y, radius),
        }
    }

    fn add(&mut self, rect: Rect, bounds: Rect, at: Pt, radius: u32) {
        if rect.is_empty() {
            return;
        }
        // Interior fragment boundaries from clipping are not edges of the control.
        for (values, point, sides) in [
            (
                &mut self.x,
                at.x,
                [(rect.x, bounds.x), (rect.right(), bounds.right())],
            ),
            (
                &mut self.y,
                at.y,
                [(rect.y, bounds.y), (rect.bottom(), bounds.bottom())],
            ),
        ] {
            values.extend(sides.into_iter().filter_map(|(edge, side)| {
                (edge == side && edge.abs_diff(point) <= radius).then_some(edge)
            }));
        }
    }
}

/// Computes the window region from the frozen display and z-order metadata.
///
/// Each occluder's frame is opaque for clipping. Native click-through does not establish
/// which pixels are visible in the frozen image.
/// If the region becomes too fragmented, leave this window as a window-only fallback.
pub(super) fn visible_region(
    window: &Window,
    above: &[VisualWindow],
    displays: &[Rect],
) -> Vec<Rect> {
    let mut region = Vec::new();
    for band in window_bands(window) {
        for display in displays.iter().take(MAX_DISPLAYS) {
            if let Some(piece) = band.intersect(*display) {
                // Display rectangles can coincide or overlap. Keep the pieces disjoint.
                let Some(new) = cut_region(vec![piece], region.iter().copied()) else {
                    return Vec::new();
                };
                region.extend(new);
                if region.len() > MAX_REGION_PIECES {
                    return Vec::new();
                }
            }
        }
    }
    cut_region(
        region,
        above
            .iter()
            .filter_map(|other| other.rect.intersect(window.rect)),
    )
    .unwrap_or_default()
}

pub(super) fn cut_region(
    mut region: Vec<Rect>,
    cuts: impl IntoIterator<Item = Rect>,
) -> Option<Vec<Rect>> {
    let mut next = Vec::new();
    for cut in cuts {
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
        let insets: Vec<i32> = (0..radius)
            .map(|row| {
                (0..radius)
                    .find(|&x| rounded.alpha(Pt::new(frame.x + x, frame.y + row)) != 0)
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

    let hole = window.pass_through.map(|at| Rect::new(at.x, at.y, 1, 1));
    bands
        .into_iter()
        .filter_map(|band| band.intersect(window.rect))
        .flat_map(|band| match hole {
            Some(hole) => subtract(band, hole),
            None => [Some(band), None, None, None],
        })
        .flatten()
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

pub(super) fn append_pieces(
    elements: &mut Vec<Element>,
    rect: Rect,
    depth: usize,
    visible: &[Rect],
    limit: usize,
) {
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
        return;
    }
    elements.extend(pieces.into_iter().map(|piece| Element {
        rect: piece,
        depth,
        bounds: rect,
        group,
    }));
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
mod tests {
    use super::*;
    use mdcap_model::snap::snap_edge;

    const DISPLAY: Rect = Rect::new(-200, -100, 400, 200);

    fn window(id: usize, rect: Rect) -> Window {
        Window {
            identity: (id, 1),
            rect,
            rounded: None,
            pass_through: None,
        }
    }

    fn visual(window: &Window) -> VisualWindow {
        VisualWindow {
            identity: window.identity,
            rect: window.rect,
            frame: Some(window.rect),
        }
    }

    fn index(
        freeze: u64,
        windows: &[Window],
        visual: &[VisualWindow],
        displays: &[Rect],
    ) -> ElementIndex {
        ElementIndex::new(Arc::new(FreezeGeometry::new(
            FreezeId(freeze),
            windows.to_vec(),
            visual,
            displays.to_vec(),
        )))
    }

    fn batch(
        freeze: u64,
        index: usize,
        window: &Window,
        rect: Rect,
        visible: &[Rect],
    ) -> ElementBatch {
        let mut elements = Vec::new();
        append_pieces(&mut elements, rect, 1, visible, 10);
        ElementBatch {
            freeze: FreezeId(freeze),
            window_index: index,
            window_identity: window.identity,
            elements,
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
    fn a_front_window_blocks_a_back_element_even_without_a_batch() {
        let rear = window(1, Rect::new(-50, 0, 100, 80));
        let mut front = window(2, Rect::new(-40, 0, 80, 80));
        front.pass_through = Some(Pt::new(1, 1));
        let visuals = [visual(&front), visual(&rear)];
        let mut index = index(1, &[front.clone(), rear.clone()], &visuals, &[DISPLAY]);
        let rear_visible = visible_region(&rear, &visuals[..1], &[DISPLAY]);
        assert!(index.apply(batch(1, 1, &rear, rear.rect, &rear_visible)));
        assert!(!index.apply(batch(1, 0, &rear, rear.rect, &rear_visible)));
        assert_eq!(
            index.window_at(Pt::new(0, 1)).unwrap().identity,
            front.identity
        );
        assert!(index.element_at(Pt::new(0, 1)).is_none());
        assert_eq!(
            index.window_at(Pt::new(1, 1)).unwrap().identity,
            rear.identity
        );
        assert!(index.element_at(Pt::new(1, 1)).is_none());
        let control = Rect::new(-30, 0, 60, 30);
        assert!(index.apply(batch(1, 0, &front, control, &[front.rect])));
        assert_eq!(index.element_at(Pt::new(0, 1)).unwrap().rect, control);
    }

    #[test]
    fn clipping_removes_monitor_gaps_and_nonselectable_visual_occlusion() {
        let rear = window(1, Rect::new(-120, -20, 240, 100));
        let front = VisualWindow {
            identity: (2, 1),
            rect: Rect::new(-20, 0, 100, 40),
            frame: None,
        };
        let displays = [Rect::new(-100, -50, 100, 100), Rect::new(0, 10, 100, 100)];
        let visible = visible_region(&rear, &[front], &displays);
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

        let mut index = index(
            1,
            std::slice::from_ref(&rear),
            &[front, visual(&rear)],
            &displays,
        );
        assert!(index.apply(ElementBatch {
            freeze: FreezeId(1),
            window_index: 0,
            window_identity: rear.identity,
            elements
        }));
        assert_eq!(
            index.window_at(Pt::new(-20, 0)).unwrap().identity,
            rear.identity
        );
        assert!(index.element_at(Pt::new(-20, 0)).is_none());
    }

    #[test]
    fn snap_candidates_include_both_sources_and_skip_clipping_seams() {
        let window = window(1, Rect::new(-100, 0, 100, 80));
        let bounds = Rect::new(-96, 5, 90, 70);
        let mut elements = Vec::new();
        let visible = [Rect::new(-100, 0, 7, 80), Rect::new(-80, 0, 80, 80)];
        append_pieces(&mut elements, bounds, 1, &visible, 10);
        let mut index = index(
            1,
            std::slice::from_ref(&window),
            &[visual(&window)],
            &[DISPLAY],
        );
        assert!(index.apply(ElementBatch {
            freeze: FreezeId(1),
            window_index: 0,
            window_identity: window.identity,
            elements
        }));
        let candidates = index.snap_candidates(Pt::new(-98, 2), 5);
        assert_eq!(candidates.x, [-100, -96]);
        assert_eq!(candidates.y, [0, 5]);
        assert_eq!(snap_edge(-98, &candidates.x, 5), -100);
        assert_eq!(index.snap_candidates(Pt::new(-96, 5), 0).x, [-96]);
        assert!(
            index
                .snap_candidates(Pt::new(i32::MAX, i32::MIN), 2)
                .x
                .is_empty()
        );
    }

    #[test]
    fn a_late_batch_from_the_previous_freeze_is_rejected_with_the_same_window_identity() {
        let window = window(1, Rect::new(-100, 0, 100, 80));
        let rect = Rect::new(-96, 5, 30, 10);
        let make_index = |freeze| {
            index(
                freeze,
                std::slice::from_ref(&window),
                &[visual(&window)],
                &[DISPLAY],
            )
        };
        let mut original = make_index(1);
        let mut refrozen = make_index(2);
        let make_batch = |freeze| batch(freeze, 0, &window, rect, &[window.rect]);
        assert!(original.apply(make_batch(1)));
        assert!(!refrozen.apply(make_batch(1)));
        assert!(refrozen.element_at(Pt::new(-90, 7)).is_none());
        assert!(refrozen.apply(make_batch(2)));
        assert_eq!(refrozen.element_at(Pt::new(-90, 7)).unwrap().rect, rect);
    }

    #[test]
    fn a_control_crossing_an_invisible_band_seam_is_one_rectangle() {
        let rear = window(1, Rect::new(-100, 0, 160, 90));
        let front = window(2, Rect::new(-20, 25, 60, 40));
        let visible = visible_region(&rear, &[visual(&front)], &[DISPLAY, DISPLAY]);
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
                .all(|element| element.rect.intersect(front.rect).is_none())
        );
    }

    #[test]
    fn snap_excludes_hidden_window_edges_and_edges_in_monitor_gaps() {
        let rear = window(1, Rect::new(-90, 5, 100, 40));
        let occluder = window(2, Rect::new(-95, 0, 20, 60));
        let displays = [Rect::new(-100, 0, 100, 50), Rect::new(0, 50, 100, 50)];
        let index = index(
            1,
            std::slice::from_ref(&rear),
            &[visual(&occluder), visual(&rear)],
            &displays,
        );
        assert!(index.snap_candidates(Pt::new(-90, 5), 0).x.is_empty());
        assert!(index.snap_candidates(Pt::new(10, 5), 0).x.is_empty());
        assert_eq!(index.snap_candidates(Pt::new(0, 5), 0).y, [5]);
    }
}
