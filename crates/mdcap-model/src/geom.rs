//! Points and rectangles in device pixels.
//!
//! Every value here is a whole device pixel: a display may start at a negative origin, so `x`
//! and `y` are signed. `Rect` keeps `w` and `h` from ever being negative; a degenerate
//! rectangle has zero width or height and is "empty", which means it covers no pixel at all.
//!
//! The caller owns what a rectangle means (a display, a window, the selection). Nothing here
//! clamps a rectangle to a screen unless `clamp_into` is asked to, and nothing here rounds or
//! scales: coordinates arrive already in device pixels.

/// A point in device pixels.
///
/// The origin is the top left of the virtual desktop, which can be negative when a display is
/// placed left of or above the primary one.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub struct Pt {
    /// The distance right of the virtual desktop's origin.
    pub x: i32,
    /// The distance down from the virtual desktop's origin.
    pub y: i32,
}

impl Pt {
    /// A point at `x`, `y`.
    pub const fn new(x: i32, y: i32) -> Pt {
        Pt { x, y }
    }
}

/// A rectangle in device pixels.
///
/// `w` and `h` are never negative when the rectangle is made by this crate's functions. The
/// fields are public because the application builds rectangles of its own, but a rectangle with
/// a hand-written negative size behaves as an empty one.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub struct Rect {
    /// The left edge.
    pub x: i32,
    /// The top edge.
    pub y: i32,
    /// The width; never negative.
    pub w: i32,
    /// The height; never negative.
    pub h: i32,
}

impl Rect {
    /// A rectangle at `x`, `y` with the size `w` by `h`.
    ///
    /// A negative width or height is taken as zero, so the result is always a rectangle this
    /// module's other functions understand.
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect {
            x,
            y,
            w: if w < 0 { 0 } else { w },
            h: if h < 0 { 0 } else { h },
        }
    }

    /// The rectangle that has `a` and `b` as opposite corners.
    ///
    /// A drag may start and end in any order, so the result is normalised: the smaller `x` and
    /// `y` become the top-left corner. Two equal points give an empty rectangle.
    pub fn from_points(a: Pt, b: Pt) -> Rect {
        Rect {
            x: a.x.min(b.x),
            y: a.y.min(b.y),
            w: a.x.saturating_sub(b.x).saturating_abs(),
            h: a.y.saturating_sub(b.y).saturating_abs(),
        }
    }

    /// The x coordinate just past the right edge.
    ///
    /// The right edge itself is not inside the rectangle; see `contains`. The addition
    /// saturates, so a hand-written huge size cannot overflow.
    pub fn right(self) -> i32 {
        self.x.saturating_add(self.w)
    }

    /// The y coordinate just past the bottom edge.
    ///
    /// The bottom edge itself is not inside the rectangle; see `contains`. The addition
    /// saturates, so a hand-written huge size cannot overflow.
    pub fn bottom(self) -> i32 {
        self.y.saturating_add(self.h)
    }

    /// Whether the point lies inside the rectangle.
    ///
    /// The left and top edges count as inside, the right and bottom edges do not. That makes
    /// neighbouring rectangles sharing an edge cover every pixel exactly once. An empty
    /// rectangle contains nothing.
    pub fn contains(self, at: Pt) -> bool {
        !self.is_empty()
            && at.x >= self.x
            && at.x < self.right()
            && at.y >= self.y
            && at.y < self.bottom()
    }

    /// The part covered by both rectangles, or `None` when they do not overlap.
    ///
    /// Rectangles that only touch along an edge or a corner do not overlap, because the shared
    /// edge belongs to neither of them; the result is empty and therefore `None`.
    pub fn intersect(self, other: Rect) -> Option<Rect> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        if right > x && bottom > y {
            Some(Rect::new(x, y, right - x, bottom - y))
        } else {
            None
        }
    }

    /// The smallest rectangle covering both.
    ///
    /// An empty rectangle adds nothing, so the other one is returned as it is; when both are
    /// empty, the second one is returned.
    pub fn union(self, other: Rect) -> Rect {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right = self.right().max(other.right());
        let bottom = self.bottom().max(other.bottom());
        Rect::new(x, y, right.saturating_sub(x), bottom.saturating_sub(y))
    }

    /// The rectangle moved inside `bounds`, keeping its size when it fits.
    ///
    /// A size larger than the bounds is cut down to the bounds' size, and the result then sits
    /// at the bounds' origin. An empty `bounds` gives an empty rectangle at the bounds' corner,
    /// because there is no room for anything else.
    pub fn clamp_into(self, bounds: Rect) -> Rect {
        if bounds.is_empty() {
            return Rect::new(bounds.x, bounds.y, 0, 0);
        }
        let w = self.w.min(bounds.w);
        let h = self.h.min(bounds.h);
        let x = self.x.max(bounds.x).min(bounds.right().saturating_sub(w));
        let y = self.y.max(bounds.y).min(bounds.bottom().saturating_sub(h));
        Rect::new(x, y, w, h)
    }

    /// The rectangle moved by `dx` right and `dy` down, without any clamping.
    ///
    /// Negative values move left and up. The result may lie outside any display; use
    /// `clamp_into` when it must not.
    pub fn translate(self, dx: i32, dy: i32) -> Rect {
        Rect::new(
            self.x.saturating_add(dx),
            self.y.saturating_add(dy),
            self.w,
            self.h,
        )
    }

    /// Whether the rectangle covers no pixel.
    ///
    /// A zero width or a zero height is enough. A hand-written negative size also counts as
    /// empty.
    pub fn is_empty(self) -> bool {
        self.w <= 0 || self.h <= 0
    }
}

#[cfg(test)]
mod tests {
    use super::{Pt, Rect};

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect::new(x, y, w, h)
    }

    #[test]
    fn a_drag_is_normalised_from_every_direction() {
        let start = Pt::new(100, 200);
        let cases = [
            (Pt::new(160, 260), r(100, 200, 60, 60)),
            (Pt::new(40, 260), r(40, 200, 60, 60)),
            (Pt::new(160, 140), r(100, 140, 60, 60)),
            (Pt::new(40, 140), r(40, 140, 60, 60)),
        ];
        for (end, expected) in cases {
            assert_eq!(Rect::from_points(start, end), expected);
            assert_eq!(Rect::from_points(end, start), expected);
        }
    }

    #[test]
    fn from_points_with_two_equal_points_is_empty() {
        let p = Pt::new(-7, 3);
        assert_eq!(Rect::from_points(p, p), r(-7, 3, 0, 0));
        assert!(Rect::from_points(p, p).is_empty());
    }

    #[test]
    fn from_points_with_a_negative_origin_keeps_the_pixels_asked_for() {
        assert_eq!(
            Rect::from_points(Pt::new(-1920, -100), Pt::new(-1820, -40)),
            r(-1920, -100, 100, 60)
        );
    }

    #[test]
    fn right_and_bottom_are_just_past_the_edges() {
        let rect = r(-30, -50, 100, 60);
        assert_eq!(rect.right(), 70);
        assert_eq!(rect.bottom(), 10);
    }

    #[test]
    fn a_hand_written_negative_size_becomes_zero() {
        assert_eq!(r(1, 2, -3, -4), r(1, 2, 0, 0));
        assert!(r(1, 2, -3, 4).is_empty());
    }

    #[test]
    fn contains_includes_the_left_and_top_edges_but_not_the_right_and_bottom() {
        let rect = r(10, 20, 30, 40);
        assert!(rect.contains(Pt::new(10, 20)));
        assert!(rect.contains(Pt::new(39, 59)));
        assert!(!rect.contains(Pt::new(40, 59)));
        assert!(!rect.contains(Pt::new(39, 60)));
        assert!(!rect.contains(Pt::new(9, 20)));
        assert!(!rect.contains(Pt::new(10, 19)));
    }

    #[test]
    fn an_empty_rectangle_contains_no_point_even_its_own_corner() {
        assert!(!r(5, 5, 0, 10).contains(Pt::new(5, 5)));
        assert!(!r(5, 5, 10, 0).contains(Pt::new(5, 5)));
    }

    #[test]
    fn intersect_gives_the_overlap() {
        assert_eq!(
            r(0, 0, 10, 10).intersect(r(5, 4, 20, 20)),
            Some(r(5, 4, 5, 6))
        );
    }

    #[test]
    fn intersect_of_rectangles_that_only_touch_is_none() {
        assert_eq!(r(0, 0, 10, 10).intersect(r(10, 0, 10, 10)), None);
        assert_eq!(r(0, 0, 10, 10).intersect(r(0, 10, 10, 10)), None);
    }

    #[test]
    fn intersect_of_rectangles_apart_is_none() {
        assert_eq!(r(0, 0, 10, 10).intersect(r(20, 20, 5, 5)), None);
        assert_eq!(r(0, 0, 10, 10).intersect(r(-20, 0, 5, 5)), None);
    }

    #[test]
    fn intersect_works_across_a_negative_origin() {
        assert_eq!(
            r(-1920, -200, 1920, 1080).intersect(r(-100, -50, 200, 100)),
            Some(r(-100, -50, 100, 100))
        );
    }

    #[test]
    fn intersect_with_an_empty_rectangle_is_none() {
        assert_eq!(r(0, 0, 0, 10).intersect(r(-5, -5, 20, 20)), None);
    }

    #[test]
    fn union_of_two_apart_rectangles_covers_both() {
        assert_eq!(r(0, 0, 10, 10).union(r(20, 5, 5, 5)), r(0, 0, 25, 10));
    }

    #[test]
    fn union_ignores_an_empty_rectangle() {
        let full = r(-4, -4, 8, 8);
        assert_eq!(full.union(r(100, 100, 0, 0)), full);
        assert_eq!(r(100, 100, 0, 0).union(full), full);
    }

    #[test]
    fn union_of_two_empty_rectangles_is_the_second_one() {
        assert_eq!(r(1, 2, 0, 0).union(r(3, 4, 5, 0)), r(3, 4, 5, 0));
    }

    #[test]
    fn clamp_into_leaves_a_rectangle_that_fits_alone() {
        let bounds = r(-100, -100, 200, 200);
        assert_eq!(r(0, 0, 20, 20).clamp_into(bounds), r(0, 0, 20, 20));
    }

    #[test]
    fn clamp_into_pulls_each_side_back_inside() {
        let bounds = r(0, 0, 100, 100);
        assert_eq!(r(90, 90, 20, 20).clamp_into(bounds), r(80, 80, 20, 20));
        assert_eq!(r(-10, -10, 20, 20).clamp_into(bounds), r(0, 0, 20, 20));
    }

    #[test]
    fn clamp_into_cuts_a_rectangle_larger_than_the_bounds() {
        let bounds = r(10, 20, 100, 50);
        assert_eq!(r(-5, -5, 400, 400).clamp_into(bounds), r(10, 20, 100, 50));
    }

    #[test]
    fn clamp_into_an_empty_bounds_gives_an_empty_rectangle_at_its_corner() {
        assert_eq!(r(5, 5, 10, 10).clamp_into(r(-3, -4, 0, 0)), r(-3, -4, 0, 0));
    }

    #[test]
    fn clamp_into_works_with_negative_bounds() {
        let bounds = r(-1920, -100, 1920, 1080);
        assert_eq!(
            r(-2000, -200, 100, 100).clamp_into(bounds),
            r(-1920, -100, 100, 100)
        );
        assert_eq!(
            r(-100, 0, 100, 100).clamp_into(bounds),
            r(-100, 0, 100, 100)
        );
    }

    #[test]
    fn translate_moves_both_axes_and_keeps_the_size() {
        assert_eq!(r(0, 0, 20, 30).translate(-5, 7), r(-5, 7, 20, 30));
    }

    #[test]
    fn translate_saturates_instead_of_overflowing() {
        assert_eq!(
            r(i32::MAX - 5, i32::MIN + 5, 10, 10).translate(100, -100),
            r(i32::MAX, i32::MIN, 10, 10)
        );
    }

    #[test]
    fn is_empty_needs_only_one_zero_side() {
        assert!(r(0, 0, 0, 10).is_empty());
        assert!(r(0, 0, 10, 0).is_empty());
        assert!(!r(0, 0, 1, 1).is_empty());
    }

    #[test]
    fn a_rectangle_at_the_extremes_does_not_panic() {
        let huge = Rect::from_points(Pt::new(i32::MIN, i32::MIN), Pt::new(i32::MAX, i32::MAX));
        assert!(huge.w > 0 && huge.h > 0);
        let _ = huge.right();
        let _ = huge.bottom();
        let _ = huge.contains(Pt::new(0, 0));
        let _ = huge.intersect(r(0, 0, 10, 10));
        let _ = huge.union(r(0, 0, 10, 10));
        let _ = huge.clamp_into(r(0, 0, 100, 100));
        let _ = huge.translate(i32::MAX, i32::MAX);
    }
}
