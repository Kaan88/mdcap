use std::cmp::Reverse;

use mdcap_model::geom::{Pt, Rect};

use super::{Element, ElementBatch};
use crate::Window;

const MAX_REGION_PIECES: usize = 256;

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
    windows: Vec<Window>,
    batches: Vec<Vec<Element>>,
}

impl ElementIndex {
    /// Uses the snapshot windows in their original front-to-back order.
    pub fn new(windows: Vec<Window>) -> Self {
        let batches = vec![Vec::new(); windows.len()];
        Self { windows, batches }
    }

    /// Installs a batch if its index and identity match the snapshot. Returns whether it matched.
    pub fn apply(&mut self, batch: ElementBatch) -> bool {
        let index = batch.window_index;
        if !self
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
        self.window_index_at(at).map(|index| &self.windows[index])
    }

    /// Returns an element only from the frontmost window at the point.
    pub fn element_at(&self, at: Pt) -> Option<&Element> {
        smallest_element(&self.batches[self.window_index_at(at)?], at)
    }

    fn window_index_at(&self, at: Pt) -> Option<usize> {
        self.windows.iter().position(|window| {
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
        let mut candidates = SnapCandidates::default();
        for window in &self.windows {
            candidates.add(window.rect, window.rect, at, radius);
        }
        for element in self.batches.iter().flatten() {
            candidates.add(element.rect, element.bounds, at, radius);
        }
        candidates.x.sort_unstable();
        candidates.x.dedup();
        candidates.y.sort_unstable();
        candidates.y.dedup();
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
/// Rectangular bands preserve the snapshot's rounded corners and its sampled layered hole.
/// If the region becomes too fragmented, leave this window as a window-only fallback.
pub(super) fn visible_region(
    window: &Window,
    above: &[Window],
    displays: &[Rect],
    keep_going: impl Fn() -> bool,
) -> Vec<Rect> {
    let mut region = Vec::new();
    for band in window_bands(window) {
        for display in displays {
            if let Some(piece) = band.intersect(*display) {
                region.push(piece);
                if region.len() > MAX_REGION_PIECES {
                    return Vec::new();
                }
            }
        }
    }
    let mut next = Vec::new();
    for other in above {
        if !keep_going() {
            return Vec::new();
        }
        if window.rect.intersect(other.rect).is_none() {
            continue;
        }
        for band in window_bands(other) {
            for piece in region.drain(..) {
                next.extend(subtract(piece, band).into_iter().flatten());
                if next.len() > MAX_REGION_PIECES {
                    return Vec::new();
                }
            }
            std::mem::swap(&mut region, &mut next);
            if region.is_empty() {
                return region;
            }
        }
    }
    region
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
    elements.extend(
        visible
            .iter()
            .filter_map(|piece| rect.intersect(*piece))
            .take(limit.saturating_sub(elements.len()))
            .map(|piece| Element {
                rect: piece,
                depth,
                bounds: rect,
            }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_model::{overlay::Rounded, snap::snap_edge};

    fn window(id: usize, rect: Rect) -> Window {
        Window {
            identity: (id, 1),
            rect,
            rounded: None,
            pass_through: None,
        }
    }

    fn batch(index: usize, window: &Window, rect: Rect) -> ElementBatch {
        let mut elements = Vec::new();
        append_pieces(&mut elements, rect, 1, &[window.rect], 10);
        ElementBatch {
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
        let mut index = ElementIndex::new(vec![front.clone(), rear.clone()]);
        assert!(index.apply(batch(1, &rear, Rect::new(-10, 0, 20, 15))));
        assert!(!index.apply(batch(0, &rear, rear.rect)));
        assert_eq!(
            index.window_at(Pt::new(0, 1)).unwrap().identity,
            front.identity
        );
        assert!(index.element_at(Pt::new(0, 1)).is_none());
        assert!(index.element_at(Pt::new(1, 1)).is_some());
        let control = Rect::new(-30, 0, 60, 30);
        assert!(index.apply(batch(0, &front, control)));
        assert_eq!(index.element_at(Pt::new(0, 1)).unwrap().rect, control);
    }

    #[test]
    fn clipping_removes_monitor_gaps_and_occlusion_and_preserves_the_sampled_hole() {
        let rear = window(1, Rect::new(-120, -20, 240, 100));
        let mut front = window(2, Rect::new(-20, 0, 100, 40));
        front.rounded = Some(Rounded {
            frame: front.rect,
            radius: 8,
        });
        front.pass_through = Some(Pt::new(50, 20));
        let displays = [Rect::new(-100, -50, 100, 100), Rect::new(0, 10, 100, 100)];
        let visible = visible_region(&rear, std::slice::from_ref(&front), &displays, || true);
        let mut elements = Vec::new();
        append_pieces(&mut elements, rear.rect, 1, &visible, 1024);
        let hit = |x, y| smallest_element(&elements, Pt::new(x, y)).is_some();
        assert!(hit(-100, -20));
        assert!(!hit(-101, -20));
        assert!(!hit(30, 9));
        assert!(hit(-20, 0)); // The rounded top-left corner exposes the rear window.
        assert!(!hit(-10, 10));
        assert!(!hit(49, 20));
        assert!(hit(50, 20));
        assert!(hit(81, 20));
        assert!(!hit(20, 80));

        let mut index = ElementIndex::new(vec![front, rear.clone()]);
        assert!(index.apply(ElementBatch {
            window_index: 1,
            window_identity: rear.identity,
            elements
        }));
        assert_eq!(
            index.window_at(Pt::new(-20, 0)).unwrap().identity,
            rear.identity
        );
        assert!(index.element_at(Pt::new(-20, 0)).is_some());
    }

    #[test]
    fn snap_candidates_include_both_sources_and_skip_clipping_seams() {
        let window = window(1, Rect::new(-100, 0, 100, 80));
        let bounds = Rect::new(-96, 5, 90, 70);
        let mut elements = Vec::new();
        let visible = [Rect::new(-100, 0, 7, 80), Rect::new(-80, 0, 80, 80)];
        append_pieces(&mut elements, bounds, 1, &visible, 10);
        let mut index = ElementIndex::new(vec![window.clone()]);
        assert!(index.apply(ElementBatch {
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
}
