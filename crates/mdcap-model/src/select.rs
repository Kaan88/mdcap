//! The selection while the user aims, and the arithmetic of dragging it.
//!
//! A `Selection` holds the virtual desktop's bounds, the rectangle chosen so far (none until a
//! drag starts) and the drag in progress. The application passes mouse positions in and
//! draws the result; the model never asks the system where the pointer or a display is.
//!
//! Every operation is pure in the sense that matters here: it changes only the selection, has no
//! clock, no callback and no errors. Nonsense input (a point outside the desktop, a drag that
//! began nowhere, a handle with no rectangle) leaves the selection as it was, and every saved
//! rectangle is clamped into the desktop's bounds.
//!
//! Deliberately not here: which window is under the pointer, snapping (see `snap`), the toolbar,
//! and the pixels themselves.

use crate::geom::{Pt, Rect};

/// Which modifier keys are held during a drag.
///
/// `square` keeps the rectangle as wide as it is high, following the larger of the two sides.
/// `move_whole` moves an existing rectangle instead of resizing it, which is what holding Space
/// does in the overlay.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub struct DragMods {
    /// Keep the width and the height equal.
    pub square: bool,
    /// Move the rectangle rather than changing its size.
    pub move_whole: bool,
}

impl DragMods {
    /// The modifiers with exactly these two flags set.
    pub const fn new(square: bool, move_whole: bool) -> DragMods {
        DragMods { square, move_whole }
    }
}

/// One of the eight places on a rectangle's border that resize it.
///
/// The letters are compass directions: `N` is the top edge, `NE` the top-right corner, and
/// `NW` the top-left one.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum Handle {
    /// The top edge.
    N,
    /// The top-right corner.
    NE,
    /// The right edge.
    E,
    /// The bottom-right corner.
    SE,
    /// The bottom edge.
    S,
    /// The bottom-left corner.
    SW,
    /// The left edge.
    W,
    /// The top-left corner.
    NW,
}

impl Handle {
    /// Whether dragging this handle moves the left edge.
    const fn moves_left(self) -> bool {
        matches!(self, Handle::W | Handle::NW | Handle::SW)
    }

    /// Whether dragging this handle moves the right edge.
    const fn moves_right(self) -> bool {
        matches!(self, Handle::E | Handle::NE | Handle::SE)
    }

    /// Whether dragging this handle moves the top edge.
    const fn moves_top(self) -> bool {
        matches!(self, Handle::N | Handle::NE | Handle::NW)
    }

    /// Whether dragging this handle moves the bottom edge.
    const fn moves_bottom(self) -> bool {
        matches!(self, Handle::S | Handle::SE | Handle::SW)
    }
}

/// What lies at a point of the selection: a resize handle, the inside, or nothing.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum Hit {
    /// A resize handle is under the point.
    Handle(Handle),
    /// The point is inside the selection but not on a handle.
    Inside,
    /// The point is outside the selection, or there is no selection.
    Outside,
}

/// The rectangle being chosen, and the bounds it may not leave.
///
/// The bounds are the whole virtual desktop, which can have a negative origin. The selection is
/// either present or not; during a drag it can be present and empty (a click that has not moved
/// yet), and `end_drag` turns that back into no selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    bounds: Rect,
    rect: Option<Rect>,
    drag: Option<Drag>,
    resize: Option<Resize>,
    /// The shape the rectangle keeps while a handle is dragged, for one placed from an aspect
    /// preset. Anything that gives it another shape on purpose ends it.
    aspect: Option<Aspect>,
}

/// A shape as width to height, both above zero.
pub type Aspect = (u32, u32);

/// Where a drag began, where the pointer was on the last `drag_to`, and what was chosen then.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Drag {
    anchor: Pt,
    last: Pt,
    before: Option<Rect>,
    /// The shape of the rectangle this drag draws.
    aspect: Option<Aspect>,
}

/// A handle drag in progress: which handle, and the rectangle it started from.
///
/// Keeping the rectangle from the start is what makes a flip behave: after the dragged edge has
/// passed its opposite, the edge that stays fixed is still the one from before the drag, not the
/// one the flip moved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Resize {
    handle: Handle,
    original: Rect,
}

impl Selection {
    /// A selection with nothing chosen, inside `bounds`.
    ///
    /// `bounds` is normally the virtual desktop; it is kept as given, including a negative
    /// origin and an empty extent.
    pub const fn new(bounds: Rect) -> Selection {
        Selection {
            bounds,
            rect: None,
            drag: None,
            resize: None,
            aspect: None,
        }
    }

    /// The bounds the selection may occupy.
    pub const fn bounds(self) -> Rect {
        self.bounds
    }

    /// The rectangle chosen so far, or `None`.
    ///
    /// During a drag this may be an empty rectangle; `end_drag` removes it.
    pub const fn rect(self) -> Option<Rect> {
        self.rect
    }

    /// Replace the selection, clamped into the bounds.
    ///
    /// An empty rectangle becomes no selection. A drag in progress is cancelled by this, because
    /// the application is setting the selection from somewhere else (a saved region, say).
    pub fn set_rect(&mut self, rect: Option<Rect>) {
        self.rect = rect
            .map(|r| r.clamp_into(self.bounds))
            .filter(|r| !r.is_empty());
        self.drag = None;
        self.resize = None;
        self.aspect = None;
    }

    /// Replace the selection by a rectangle of this shape, which its handles keep.
    pub fn place(&mut self, rect: Rect, aspect: Option<Aspect>) {
        self.set_rect(Some(rect));
        self.aspect = aspect.filter(|(w, h)| self.rect.is_some() && *w != 0 && *h != 0);
    }

    /// The shape the handles keep, if the selection has one.
    pub const fn aspect(&self) -> Option<Aspect> {
        self.aspect
    }

    /// Forget the selection and any drag in progress.
    pub fn clear(&mut self) {
        self.rect = None;
        self.drag = None;
        self.resize = None;
        self.aspect = None;
    }

    /// Start a drag that draws a rectangle of this shape, as an aspect preset does.
    pub fn begin_shaped_drag(&mut self, at: Pt, aspect: Aspect) {
        self.begin_drag(at);
        if let Some(drag) = &mut self.drag {
            drag.aspect = Some(aspect).filter(|(w, h)| *w != 0 && *h != 0);
        }
    }

    /// Start a drag at a point.
    ///
    /// The rectangle is left as it is until the first `drag_to`, so an application can begin a
    /// drag on an existing selection and move the whole of it with `DragMods::move_whole`. A
    /// drag started while another is in progress simply replaces its anchor.
    pub fn begin_drag(&mut self, at: Pt) {
        self.drag = Some(Drag {
            anchor: at,
            last: at,
            before: self.rect.filter(|r| !r.is_empty()),
            aspect: None,
        });
        self.resize = None;
    }

    /// Continue the drag to a point.
    ///
    /// A plain drag draws a rectangle from the anchor; `square` makes it as wide as it is high,
    /// following the larger side, and `move_whole` moves the rectangle that existed when the
    /// drag began, keeping its size. With `move_whole` while a new rectangle is being drawn, the
    /// rectangle keeps its size and follows the pointer: the anchor shifts by the pointer's
    /// movement since the previous `drag_to`, so releasing `move_whole` continues resizing from
    /// the moved anchor. Points outside the bounds are clamped, so the selection never leaves
    /// the desktop. A square drag that reaches an edge keeps its square shape: its side shrinks
    /// to the largest square that fits, anchored where the drag began, instead of being cut into
    /// a rectangle. Without a `begin_drag` this does nothing.
    pub fn drag_to(&mut self, to: Pt, mods: DragMods) {
        let Some(mut drag) = self.drag else {
            return;
        };
        if mods.move_whole
            && let Some(before) = drag.before
        {
            let dx = to.x.saturating_sub(drag.anchor.x);
            let dy = to.y.saturating_sub(drag.anchor.y);
            self.rect = Some(before.translate(dx, dy).clamp_into(self.bounds));
            drag.last = to;
            self.drag = Some(drag);
            return;
        }
        if mods.move_whole && self.rect.is_some_and(|rect| !rect.is_empty()) {
            let dx = to.x.saturating_sub(drag.last.x);
            let dy = to.y.saturating_sub(drag.last.y);
            drag.anchor = Pt::new(
                drag.anchor.x.saturating_add(dx),
                drag.anchor.y.saturating_add(dy),
            );
        }
        drag.last = to;
        self.drag = Some(drag);
        self.aspect = drag.aspect;
        self.rect = Some(match drag.aspect.or(mods.square.then_some((1, 1))) {
            Some(aspect) => shaped(drag.anchor, to, aspect, self.bounds),
            None => clip(Rect::from_points(drag.anchor, to), self.bounds),
        });
    }

    /// Finish the drag.
    ///
    /// A drag that ends at its starting point leaves no selection: a click without movement is
    /// not a rectangle. The rectangle otherwise stays as it is. A handle drag in progress is
    /// finished too, so an application can call this for every mouse release.
    pub fn end_drag(&mut self) {
        self.drag = None;
        self.resize = None;
        if self.rect.is_some_and(|r| r.is_empty()) {
            self.rect = None;
        }
    }

    /// Move the selection by `dx`, `dy`, stopping at the bounds.
    ///
    /// Does nothing when there is no selection.
    pub fn nudge(&mut self, dx: i32, dy: i32) {
        if let Some(rect) = self.rect {
            self.rect = Some(rect.translate(dx, dy).clamp_into(self.bounds));
        }
    }

    /// Grow the right and bottom edges by `dx`, `dy`, keeping the top-left corner.
    ///
    /// The size never falls below one pixel by one pixel, and the selection never leaves the
    /// bounds: a negative `dx` or `dy` shrinks, and a large positive one is cut at the desktop's
    /// edge. Does nothing when there is no selection.
    pub fn resize(&mut self, dx: i32, dy: i32) {
        self.aspect = None;
        if let Some(rect) = self.rect {
            let w = rect.w.saturating_add(dx).max(1);
            let h = rect.h.saturating_add(dy).max(1);
            self.rect = Some(clip_keeping_one(
                Rect::new(rect.x, rect.y, w, h),
                self.bounds,
            ));
        }
    }

    /// Set the size, keeping the top-left corner.
    ///
    /// A size below one by one is raised to one by one, and a size that would pass the bounds is
    /// cut at them. The selection therefore never becomes empty while one exists. Does nothing
    /// when there is no selection.
    pub fn set_size(&mut self, w: i32, h: i32) {
        self.aspect = None;
        if let Some(rect) = self.rect {
            self.rect = Some(clip_keeping_one(
                Rect::new(rect.x, rect.y, w.max(1), h.max(1)),
                self.bounds,
            ));
        }
    }

    /// Start dragging a resize handle.
    ///
    /// The rectangle at this moment is remembered as the one the drag works from, so that
    /// `drag_handle` can flip an edge past its opposite and still know where the fixed edge is.
    /// Does nothing when there is no selection or it is empty, because an empty rectangle shows
    /// no handles.
    pub fn begin_handle_drag(&mut self, handle: Handle) {
        if let Some(original) = self.rect.filter(|r| !r.is_empty()) {
            self.resize = Some(Resize { handle, original });
            self.drag = None;
        }
    }

    /// Drag the handle started by `begin_handle_drag` to a point.
    ///
    /// The point becomes the handle's new place, clamped into the bounds. The edges opposite the
    /// handle stay where they were when the drag began, and dragging an edge past its opposite
    /// flips the rectangle, so the two edges swap and the size stays positive. A point exactly on
    /// the opposite edge leaves one pixel, with the opposite edge fixed, so a handle drag never
    /// makes the selection empty. A selection placed from an aspect preset keeps its shape: a
    /// corner grows it from the opposite corner, and an edge takes the other side along, away
    /// from the top left. Does nothing without a `begin_handle_drag`.
    pub fn drag_handle(&mut self, to: Pt) {
        let Some(resize) = self.resize else {
            return;
        };
        let Some(aspect) = self.aspect else {
            self.rect = Some(resized(resize.original, resize.handle, to, self.bounds));
            return;
        };
        let (anchor, to) = shaped_handle(resize.original, resize.handle, to, aspect);
        // On top of the fixed corner nothing is left; the last rectangle stays.
        let rect = shaped(anchor, to, aspect, self.bounds);
        if !rect.is_empty() {
            self.rect = Some(rect);
        }
    }

    /// Finish a handle drag, keeping the rectangle as it is now.
    ///
    /// Calling `drag_handle` afterwards does nothing until a new drag begins.
    pub fn end_handle_drag(&mut self) {
        self.resize = None;
    }

    /// Drag a handle to a point in one step.
    ///
    /// This is `begin_handle_drag`, `drag_handle` and `end_handle_drag` together, for a caller
    /// that has a single point to apply. For a drag that continues, use those three so that a
    /// flip keeps the original opposite edge fixed.
    pub fn resize_handle(&mut self, handle: Handle, to: Pt) {
        self.begin_handle_drag(handle);
        self.drag_handle(to);
        self.end_handle_drag();
    }

    /// What lies at a point, with handles this many pixels either side of the border.
    ///
    /// A point within `grip` of a left, right, top or bottom border is that handle; a point near
    /// two borders is the corner between them. Handles are counted just outside the rectangle as
    /// well, because they are drawn across the border. Any other point inside is `Inside`, and
    /// everything further away is `Outside`. A negative grip counts as zero, and an empty
    /// rectangle has no handles at all.
    pub fn hit(&self, at: Pt, grip: i32) -> Hit {
        let Some(rect) = self.rect else {
            return Hit::Outside;
        };
        if rect.is_empty() {
            return Hit::Outside;
        }
        let grip = i64::from(grip.max(0));
        let x = i64::from(at.x);
        let y = i64::from(at.y);
        let left = i64::from(rect.x);
        let right = i64::from(rect.right());
        let top = i64::from(rect.y);
        let bottom = i64::from(rect.bottom());
        if x < left - grip || x > right + grip || y < top - grip || y > bottom + grip {
            return Hit::Outside;
        }
        let horizontal = nearest_side(x, left, right, grip);
        let vertical = nearest_side(y, top, bottom, grip);
        match (horizontal, vertical) {
            (Some(true), Some(true)) => Hit::Handle(Handle::NW),
            (Some(false), Some(true)) => Hit::Handle(Handle::NE),
            (Some(true), Some(false)) => Hit::Handle(Handle::SW),
            (Some(false), Some(false)) => Hit::Handle(Handle::SE),
            (Some(true), None) => Hit::Handle(Handle::W),
            (Some(false), None) => Hit::Handle(Handle::E),
            (None, Some(true)) => Hit::Handle(Handle::N),
            (None, Some(false)) => Hit::Handle(Handle::S),
            (None, None) => Hit::Inside,
        }
    }
}

/// The fixed corner of a handle drag that keeps the shape, and the point the opposite corner
/// goes towards. An edge handle's own point gives one side; the other follows from the shape.
fn shaped_handle(original: Rect, handle: Handle, to: Pt, (aw, ah): Aspect) -> (Pt, Pt) {
    let anchor = Pt::new(
        if handle.moves_left() {
            original.right()
        } else {
            original.x
        },
        if handle.moves_top() {
            original.bottom()
        } else {
            original.y
        },
    );
    let (aw, ah) = (i64::from(aw), i64::from(ah));
    let follow = |from: i32, to: i32, new: i64, old: i64| {
        (i64::from(to) - i64::from(from)).abs() * new / old
    };
    let sideways = handle.moves_left() || handle.moves_right();
    let upright = handle.moves_top() || handle.moves_bottom();
    let to = match (sideways, upright) {
        (true, false) => Pt::new(
            to.x,
            to_i32(i64::from(anchor.y) + follow(anchor.x, to.x, ah, aw)),
        ),
        (false, true) => Pt::new(
            to_i32(i64::from(anchor.x) + follow(anchor.y, to.y, aw, ah)),
            to.y,
        ),
        _ => to,
    };
    (anchor, to)
}

/// A rectangle of the given shape from `anchor` towards `to`, shrunk to the largest one that
/// fits in `bounds`. A square is the shape (1, 1).
///
/// A zero delta along an axis extends to the right or down, which only matters for an exactly
/// horizontal or vertical drag with `Shift` held. The anchor is pulled inside the bounds first,
/// because a drag may start on the border or just outside it. The size follows the side that
/// went further for its share of the shape, and is then cut to the room the desktop has from
/// the anchor in the two directions the drag goes, so a rectangle that reaches an edge keeps
/// its shape rather than being clipped. A drag with no room at all gives an empty rectangle at
/// the anchor, which `end_drag` turns back into no selection.
fn shaped(anchor: Pt, to: Pt, (aw, ah): Aspect, bounds: Rect) -> Rect {
    let (aw, ah) = (i64::from(aw), i64::from(ah));
    let ax = i64::from(clamp_axis(anchor.x, bounds.x, bounds.right()));
    let ay = i64::from(clamp_axis(anchor.y, bounds.y, bounds.bottom()));
    let dx = i64::from(to.x) - ax;
    let dy = i64::from(to.y) - ay;
    let room_x = if dx < 0 {
        ax - i64::from(bounds.x)
    } else {
        i64::from(bounds.right()) - ax
    };
    let room_y = if dy < 0 {
        ay - i64::from(bounds.y)
    } else {
        i64::from(bounds.bottom()) - ay
    };
    let w = dx
        .abs()
        .max(dy.abs() * aw / ah)
        .min(room_x)
        .min(room_y * aw / ah)
        .max(0);
    let mut h = ((w * ah + aw / 2) / aw).min(room_y);
    if w > 0 && room_y > 0 {
        h = h.max(1);
    }
    let x = if dx < 0 { ax - w } else { ax };
    let y = if dy < 0 { ay - h } else { ay };
    Rect::new(to_i32(x), to_i32(y), to_i32(w), to_i32(h))
}

/// Clamp a 64-bit calculation back into a device coordinate.
fn to_i32(value: i64) -> i32 {
    value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// The rectangle after dragging `handle` of `original` to `to`.
///
/// The point is clamped into the bounds, the edges opposite the handle are taken from the
/// original rectangle, and crossed edges are swapped so the size never goes negative. An edge
/// that lands exactly on its opposite leaves one pixel rather than an empty rectangle: the edge
/// being dragged gives way, and the opposite edge stays where it was.
fn resized(original: Rect, handle: Handle, to: Pt, bounds: Rect) -> Rect {
    let x = clamp_axis(to.x, bounds.x, bounds.right());
    let y = clamp_axis(to.y, bounds.y, bounds.bottom());
    let mut left = original.x;
    let mut right = original.right();
    let mut top = original.y;
    let mut bottom = original.bottom();
    if handle.moves_left() {
        left = x;
    }
    if handle.moves_right() {
        right = x;
    }
    if handle.moves_top() {
        top = y;
    }
    if handle.moves_bottom() {
        bottom = y;
    }
    if left > right {
        std::mem::swap(&mut left, &mut right);
    }
    if top > bottom {
        std::mem::swap(&mut top, &mut bottom);
    }
    if left == right {
        if handle.moves_left() {
            left = right.saturating_sub(1);
        } else if handle.moves_right() {
            right = left.saturating_add(1);
        }
    }
    if top == bottom {
        if handle.moves_top() {
            top = bottom.saturating_sub(1);
        } else if handle.moves_bottom() {
            bottom = top.saturating_add(1);
        }
    }
    Rect::new(left, top, right - left, bottom - top)
}

/// Clamp a coordinate, tolerating a low bound above the high one.
fn clamp_axis(value: i32, low: i32, high: i32) -> i32 {
    value.clamp(low, high.max(low))
}

/// Cut a rectangle at the bounds without moving it.
///
/// This is the rule for a drag or a resize: the edges that stay fixed stay where they are, and
/// the edge that is dragged stops at the border. An empty rectangle keeps its corner (clamped),
/// so a drag that has not moved yet still knows where it is.
fn clip(rect: Rect, bounds: Rect) -> Rect {
    if rect.is_empty() {
        return Rect::new(
            clamp_axis(rect.x, bounds.x, bounds.right()),
            clamp_axis(rect.y, bounds.y, bounds.bottom()),
            0,
            0,
        );
    }
    rect.intersect(bounds)
        .unwrap_or_else(|| Rect::new(bounds.x, bounds.y, 0, 0))
}

/// Cut a rectangle at the bounds, but never to nothing while the bounds hold a pixel.
///
/// This is `clip` for the operations that must leave something selectable. A rectangle whose
/// corner sits just past the last pixel (which a drag in progress can leave at the desktop's
/// edge) intersects the bounds in nothing; the result is then one pixel by one pixel at the
/// nearest place inside the bounds, so `resize` and `set_size` cannot turn an existing selection
/// into no selection. Empty bounds have no pixel to give and stay empty.
fn clip_keeping_one(rect: Rect, bounds: Rect) -> Rect {
    let clipped = clip(rect, bounds);
    if !clipped.is_empty() || bounds.is_empty() {
        return clipped;
    }
    Rect::new(
        clamp_axis(rect.x, bounds.x, bounds.right().saturating_sub(1)),
        clamp_axis(rect.y, bounds.y, bounds.bottom().saturating_sub(1)),
        1,
        1,
    )
}

/// `Some(true)` for the left (or top) border, `Some(false)` for the right (or bottom) one,
/// `None` when the point is not near either.
fn nearest_side(value: i64, low: i64, high: i64, grip: i64) -> Option<bool> {
    let to_low = (value - low).abs();
    let to_high = (value - high).abs();
    let near_low = to_low <= grip;
    let near_high = to_high <= grip;
    match (near_low, near_high) {
        (true, true) => Some(to_low <= to_high),
        (true, false) => Some(true),
        (false, true) => Some(false),
        (false, false) => None,
    }
}

/// Read a size written as `1280x720`, `1280X720` or `1280×720`.
///
/// Spaces around the number and around the separator are allowed. Both numbers are whole,
/// without a sign, from 1 to 65535; anything else gives `None`. This is what the size label
/// accepts when the user types a size and presses Enter.
pub fn parse_size(text: &str) -> Option<(i32, i32)> {
    let text = text.trim();
    let (w, rest) = text.split_once(['x', 'X', '×'])?;
    if rest.contains(['x', 'X', '×']) {
        return None;
    }
    let w = parse_dimension(w)?;
    let h = parse_dimension(rest)?;
    Some((w, h))
}

/// One number of a size, from 1 to 65535, with no sign and no fraction.
fn parse_dimension(text: &str) -> Option<i32> {
    let text = text.trim();
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value: u32 = text.parse().ok()?;
    if value == 0 || value > 65535 {
        return None;
    }
    Some(value as i32)
}

#[cfg(test)]
#[path = "select_tests.rs"]
mod tests;
