//! Snapping a dragged edge to edges that are already on screen.
//!
//! While the user drags the selection, its moving edges are pulled to the edges of windows and
//! elements when they are close enough. The caller collects candidate coordinates with `edges_of`
//! and says which edges are moving; the distance ("reach") is the application's choice and is a
//! pixel count.
//!
//! Nothing here knows about windows, the pointer or the key that turns snapping off. It is pure
//! arithmetic on numbers, so it can be tested with nothing on screen.
//!
//! Deliberately not here: the rectangles to snap to (the caller gathers them), the visual guides
//! drawn when a snap happens, and any rounding of the selection's own corners.

use crate::geom::Rect;

/// Which edges of a rectangle are being dragged.
///
/// The four flags are independent; a corner drag moves two of them. Used by `snap_rect` so that
/// only the edges the user is moving are pulled.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub struct Edges {
    /// The left edge is moving.
    pub left: bool,
    /// The top edge is moving.
    pub top: bool,
    /// The right edge is moving.
    pub right: bool,
    /// The bottom edge is moving.
    pub bottom: bool,
}

impl Edges {
    /// Exactly the four flags given.
    pub const fn new(left: bool, top: bool, right: bool, bottom: bool) -> Edges {
        Edges {
            left,
            top,
            right,
            bottom,
        }
    }

    /// All four edges move, as when a rectangle is drawn from nothing.
    pub const fn all() -> Edges {
        Edges::new(true, true, true, true)
    }

    /// No edge moves, so `snap_rect` gives the rectangle back unchanged.
    pub const fn none() -> Edges {
        Edges::new(false, false, false, false)
    }
}

/// Snap one coordinate to the nearest candidate within `reach` pixels.
///
/// A candidate exactly `reach` away still counts. When two candidates are equally near, the
/// lower one wins, so the answer never depends on the order of the list. With no candidate in
/// reach, or a negative reach, the value comes back unchanged.
pub fn snap_edge(value: i32, candidates: &[i32], reach: i32) -> i32 {
    if reach < 0 {
        return value;
    }
    let reach = i64::from(reach);
    let mut best: Option<(i64, i32)> = None;
    for &candidate in candidates {
        let distance = (i64::from(value) - i64::from(candidate)).abs();
        if distance > reach {
            continue;
        }
        let better = match best {
            None => true,
            Some((best_distance, best_candidate)) => {
                distance < best_distance
                    || (distance == best_distance && candidate < best_candidate)
            }
        };
        if better {
            best = Some((distance, candidate));
        }
    }
    best.map_or(value, |(_, candidate)| candidate)
}

/// Snap the moving edges of a rectangle, keeping the edges that are not moving where they are.
///
/// Each moving edge is passed to `snap_edge` with the candidate list for its axis. A moving edge
/// that snaps past its opposite edge stops at it, so the result never has a negative width or
/// height; it may become empty. A rectangle with no moving edges comes back as it was, cut at
/// `bounds`. The result is always inside `bounds`, even when a candidate or the rectangle itself
/// lies outside: every edge is clamped after snapping, so the caller never receives a rectangle
/// the desktop cannot show.
pub fn snap_rect(
    rect: Rect,
    moving: Edges,
    xs: &[i32],
    ys: &[i32],
    reach: i32,
    bounds: Rect,
) -> Rect {
    let mut left = rect.x;
    let mut right = rect.right();
    let mut top = rect.y;
    let mut bottom = rect.bottom();
    if moving.left {
        left = snap_edge(left, xs, reach);
    }
    if moving.right {
        right = snap_edge(right, xs, reach);
    }
    if moving.top {
        top = snap_edge(top, ys, reach);
    }
    if moving.bottom {
        bottom = snap_edge(bottom, ys, reach);
    }
    if left > right {
        left = right;
    }
    if top > bottom {
        top = bottom;
    }
    let right_bound = bounds.right().max(bounds.x);
    let bottom_bound = bounds.bottom().max(bounds.y);
    let left = left.clamp(bounds.x, right_bound);
    let right = right.clamp(bounds.x, right_bound);
    let top = top.clamp(bounds.y, bottom_bound);
    let bottom = bottom.clamp(bounds.y, bottom_bound);
    Rect::new(left, top, right - left, bottom - top)
}

/// The x and y edges of the given rectangles, sorted and without repeats.
///
/// Each rectangle contributes its left and right x, and its top and bottom y. Empty rectangles
/// contribute nothing, because a window with no pixels has no edge worth snapping to. The result
/// is what `snap_rect` wants for its candidate lists.
pub fn edges_of(rects: &[Rect]) -> (Vec<i32>, Vec<i32>) {
    let mut xs = Vec::with_capacity(rects.len() * 2);
    let mut ys = Vec::with_capacity(rects.len() * 2);
    for rect in rects {
        if rect.is_empty() {
            continue;
        }
        xs.push(rect.x);
        xs.push(rect.right());
        ys.push(rect.y);
        ys.push(rect.bottom());
    }
    xs.sort_unstable();
    xs.dedup();
    ys.sort_unstable();
    ys.dedup();
    (xs, ys)
}

#[cfg(test)]
mod tests {
    use super::{Edges, edges_of, snap_edge, snap_rect};
    use crate::geom::Rect;

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect::new(x, y, w, h)
    }

    fn snap(rect: Rect, moving: Edges, xs: &[i32], ys: &[i32], reach: i32) -> Rect {
        snap_rect(
            rect,
            moving,
            xs,
            ys,
            reach,
            r(-10_000, -10_000, 20_000, 20_000),
        )
    }

    #[test]
    fn snap_edge_takes_the_nearest_candidate_in_reach() {
        assert_eq!(snap_edge(103, &[90, 100, 110], 5), 100);
        assert_eq!(snap_edge(108, &[90, 100, 110], 5), 110);
    }

    #[test]
    fn snap_edge_counts_a_candidate_exactly_at_the_reach() {
        assert_eq!(snap_edge(105, &[100], 5), 100);
        assert_eq!(snap_edge(106, &[100], 5), 106);
    }

    #[test]
    fn snap_edge_breaks_a_tie_towards_the_lower_candidate() {
        assert_eq!(snap_edge(100, &[95, 105], 10), 95);
        assert_eq!(snap_edge(100, &[105, 95], 10), 95);
        assert_eq!(snap_edge(100, &[95, 95, 105], 10), 95);
    }

    #[test]
    fn snap_edge_with_no_candidate_leaves_the_value_alone() {
        assert_eq!(snap_edge(50, &[], 10), 50);
        assert_eq!(snap_edge(50, &[0, 200], 10), 50);
    }

    #[test]
    fn snap_edge_with_a_negative_reach_never_snaps() {
        assert_eq!(snap_edge(100, &[100], -1), 100);
    }

    #[test]
    fn snap_edge_works_on_a_negative_desktop() {
        assert_eq!(snap_edge(-1918, &[-1920], 3), -1920);
    }

    #[test]
    fn snap_rect_moves_only_the_edges_that_are_marked() {
        let rect = r(100, 100, 200, 150);
        let xs = [90, 310];
        let ys = [80, 260];
        let left = snap(rect, Edges::new(true, false, false, false), &xs, &ys, 25);
        assert_eq!(left, r(90, 100, 210, 150));
        let right = snap(rect, Edges::new(false, false, true, false), &xs, &ys, 25);
        assert_eq!(right, r(100, 100, 210, 150));
        let top = snap(rect, Edges::new(false, true, false, false), &xs, &ys, 25);
        assert_eq!(top, r(100, 80, 200, 170));
        let bottom = snap(rect, Edges::new(false, false, false, true), &xs, &ys, 25);
        assert_eq!(bottom, r(100, 100, 200, 160));
    }

    #[test]
    fn snap_rect_moves_a_corner_and_keeps_the_opposite_edges() {
        let rect = r(100, 100, 200, 150);
        let snapped = snap(
            rect,
            Edges::new(false, true, true, false),
            &[305],
            &[90],
            10,
        );
        assert_eq!(snapped, r(100, 90, 205, 160));
    }

    #[test]
    fn snap_rect_with_no_moving_edge_is_unchanged() {
        let rect = r(-50, 20, 100, 80);
        assert_eq!(snap(rect, Edges::none(), &[0], &[0], 100), rect);
    }

    #[test]
    fn snap_rect_does_not_grow_the_opposite_edge_into_a_snap() {
        let rect = r(100, 100, 200, 150);
        let snapped = snap(rect, Edges::all(), &[100], &[100], 50);
        assert_eq!(snapped, r(100, 100, 200, 150));
    }

    #[test]
    fn a_snap_past_the_opposite_edge_stops_at_it() {
        let rect = r(100, 100, 200, 150);
        let snapped = snap(
            rect,
            Edges::new(true, false, false, false),
            &[400],
            &[],
            1000,
        );
        assert_eq!(snapped, r(300, 100, 0, 150));
        assert!(snapped.is_empty());
    }

    #[test]
    fn snap_rect_with_a_negative_reach_is_unchanged() {
        let rect = r(100, 100, 200, 150);
        assert_eq!(snap(rect, Edges::all(), &[101], &[101], -5), rect);
    }

    #[test]
    fn edges_of_sorts_and_removes_repeats() {
        let (xs, ys) = edges_of(&[r(100, 50, 200, 100), r(300, 150, 40, 20)]);
        assert_eq!(xs, [100, 300, 340]);
        assert_eq!(ys, [50, 150, 170]);
    }

    #[test]
    fn edges_of_an_empty_list_is_two_empty_lists() {
        assert_eq!(edges_of(&[]), (Vec::new(), Vec::new()));
    }

    #[test]
    fn edges_of_ignores_empty_rectangles() {
        let (xs, ys) = edges_of(&[r(10, 10, 0, 0), r(-5, -5, 10, 10)]);
        assert_eq!(xs, [-5, 5]);
        assert_eq!(ys, [-5, 5]);
    }

    #[test]
    fn edges_of_works_on_a_negative_desktop() {
        let (xs, ys) = edges_of(&[r(-1920, -100, 1920, 1080)]);
        assert_eq!(xs, [-1920, 0]);
        assert_eq!(ys, [-100, 980]);
    }

    #[test]
    fn snap_rect_never_returns_a_rectangle_outside_the_bounds() {
        let bounds = r(0, 0, 1920, 1080);
        let rect = r(100, 100, 200, 150);
        let left = snap_rect(
            rect,
            Edges::new(true, false, false, false),
            &[-50],
            &[],
            1000,
            bounds,
        );
        assert_eq!(left, r(0, 100, 300, 150));
        let right = snap_rect(
            rect,
            Edges::new(false, false, true, false),
            &[2000],
            &[],
            2000,
            bounds,
        );
        assert_eq!(right, r(100, 100, 1820, 150));
        let outside = snap_rect(r(-100, -100, 50, 50), Edges::none(), &[], &[], 0, bounds);
        assert!(outside.x >= 0 && outside.y >= 0);
        assert!(outside.right() <= 1920 && outside.bottom() <= 1080);
    }
}
