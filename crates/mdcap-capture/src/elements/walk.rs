//! The control-tree walk, apart from UI Automation so its offers can be tested exactly.

use std::borrow::Cow;

use mdcap_model::geom::Rect;

use super::{
    Element,
    geometry::{append_pieces, cut_region},
};

/// Screen edges as a provider reports them. Nothing about them is trusted.
#[derive(Clone, Copy)]
pub(super) struct Edges {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// The walk ended early: a deadline, a cancellation or a provider failure. Nothing it
/// collected may be used.
#[derive(Debug)]
pub(super) struct Stopped;

pub(super) trait Tree {
    type Node;

    fn first_child(&self, parent: &Self::Node) -> Result<Option<Self::Node>, Stopped>;
    fn next_sibling(&self, node: &Self::Node) -> Result<Option<Self::Node>, Stopped>;
    /// `None` for a node the provider reports as off screen.
    fn bounds(&self, node: &Self::Node) -> Result<Option<Edges>, Stopped>;
}

pub(super) struct Budget<'a> {
    pub max_depth: usize,
    pub nodes: usize,
    pub pieces: usize,
    pub keep_going: &'a dyn Fn() -> bool,
}

/// Collects the control pieces of one window that can be offered without guessing.
///
/// A control is clipped to the window frame and to every ancestor. Where two siblings
/// overlap, the provider does not say which one is painted on top, so the overlap is taken
/// out of both of them and out of everything beneath either.
pub(super) fn collect<T: Tree>(
    tree: &T,
    root: &T::Node,
    frame: Rect,
    visible: &[Rect],
    budget: Budget<'_>,
) -> Result<Vec<Element>, Stopped> {
    let mut walk = Walk {
        tree,
        budget,
        elements: Vec::new(),
    };
    walk.check()?;
    let Some(clip) = tree
        .bounds(root)?
        .and_then(|edges| clipped_rect(edges, frame))
    else {
        return Ok(Vec::new());
    };
    walk.children(root, clip, visible, 1)?;
    walk.check()?;
    Ok(walk.elements)
}

struct Walk<'a, T> {
    tree: &'a T,
    budget: Budget<'a>,
    elements: Vec<Element>,
}

impl<T: Tree> Walk<'_, T> {
    fn check(&self) -> Result<(), Stopped> {
        if (self.budget.keep_going)() {
            Ok(())
        } else {
            Err(Stopped)
        }
    }

    fn full(&self) -> bool {
        self.budget.nodes == 0 || self.elements.len() >= self.budget.pieces
    }

    fn children(
        &mut self,
        parent: &T::Node,
        clip: Rect,
        visible: &[Rect],
        depth: usize,
    ) -> Result<(), Stopped> {
        if self.full() || depth > self.budget.max_depth {
            return Ok(());
        }
        self.check()?;
        let mut siblings = Vec::new();
        let mut bounds = Vec::new();
        let mut next = self.tree.first_child(parent)?;
        while let Some(node) = next {
            self.check()?;
            self.budget.nodes -= 1;
            let rect = self
                .tree
                .bounds(&node)?
                .and_then(|edges| clipped_rect(edges, clip));
            if self.full() {
                // An unfinished sibling group has unknown overlaps.
                return Ok(());
            }
            self.check()?;
            next = self.tree.next_sibling(&node)?;
            if let Some(rect) = rect {
                siblings.push(node);
                bounds.push(rect);
            }
        }
        for (index, node) in siblings.iter().enumerate() {
            self.check()?;
            let rect = bounds[index];
            let Some(region) = unambiguous(index, &bounds, visible, self.budget.keep_going) else {
                continue;
            };
            if region.is_empty() {
                continue;
            }
            append_pieces(&mut self.elements, rect, depth, &region, self.budget.pieces);
            self.children(node, rect, &region, depth + 1)?;
            if self.full() {
                break;
            }
        }
        Ok(())
    }
}

/// The part of `visible` where sibling `index` overlaps no other sibling. `None` when
/// that part is too fragmented to keep.
fn unambiguous<'a>(
    index: usize,
    bounds: &[Rect],
    visible: &'a [Rect],
    keep_going: &dyn Fn() -> bool,
) -> Option<Cow<'a, [Rect]>> {
    let rect = bounds[index];
    let overlaps: Vec<Rect> = bounds
        .iter()
        .enumerate()
        .filter(|&(other, _)| other != index)
        .filter_map(|(_, other)| rect.intersect(*other))
        .collect();
    if overlaps.is_empty() {
        return Some(Cow::Borrowed(visible));
    }
    cut_region(visible.to_vec(), overlaps, keep_going).map(Cow::Owned)
}

pub(super) fn clipped_rect(native: Edges, frame: Rect) -> Option<Rect> {
    // Intersect edges before subtracting, so even bad provider coordinates cannot overflow.
    let x = native.left.max(frame.x);
    let y = native.top.max(frame.y);
    let w = native.right.min(frame.right()).checked_sub(x)?;
    let h = native.bottom.min(frame.bottom()).checked_sub(y)?;
    (w > 0 && h > 0).then_some(Rect::new(x, y, w, h))
}

#[cfg(test)]
mod tests {
    use mdcap_model::geom::Pt;

    use super::*;
    use crate::elements::geometry::area;

    /// A control tree given as rectangles. Node zero is the window.
    struct Fake(Vec<(Rect, Vec<usize>)>);

    impl Fake {
        fn parent_of(&self, node: usize) -> Option<(usize, usize)> {
            self.0.iter().enumerate().find_map(|(parent, (_, kids))| {
                kids.iter()
                    .position(|&kid| kid == node)
                    .map(|at| (parent, at))
            })
        }
    }

    impl Tree for Fake {
        type Node = usize;

        fn first_child(&self, parent: &usize) -> Result<Option<usize>, Stopped> {
            Ok(self.0[*parent].1.first().copied())
        }

        fn next_sibling(&self, node: &usize) -> Result<Option<usize>, Stopped> {
            let (parent, at) = self.parent_of(*node).unwrap();
            Ok(self.0[parent].1.get(at + 1).copied())
        }

        fn bounds(&self, node: &usize) -> Result<Option<Edges>, Stopped> {
            let rect = self.0[*node].0;
            Ok((!rect.is_empty()).then_some(Edges {
                left: rect.x,
                top: rect.y,
                right: rect.right(),
                bottom: rect.bottom(),
            }))
        }
    }

    const FRAME: Rect = Rect::new(-100, 0, 300, 200);

    fn offers(tree: &Fake, visible: &[Rect], nodes: usize) -> Vec<Element> {
        collect(
            tree,
            &0,
            FRAME,
            visible,
            Budget {
                max_depth: 8,
                nodes,
                pieces: 256,
                keep_going: &|| true,
            },
        )
        .unwrap()
    }

    fn hit(elements: &[Element], x: i32, y: i32) -> Option<Rect> {
        let at = Pt::new(x, y);
        elements
            .iter()
            .filter(|element| element.rect.contains(at))
            .min_by_key(|element| (area(element.bounds), std::cmp::Reverse(element.depth)))
            .map(|element| element.bounds)
    }

    #[test]
    fn native_bounds_are_clipped_in_physical_pixels_and_invalid_edges_are_rejected() {
        let frame = Rect::new(-200, -80, 170, 80);
        let native = Edges {
            left: i32::MIN,
            top: -50,
            right: -40,
            bottom: i32::MAX,
        };
        assert_eq!(
            clipped_rect(native, frame),
            Some(Rect::new(-200, -50, 160, 50))
        );
        assert_eq!(
            clipped_rect(
                Edges {
                    right: -200,
                    ..native
                },
                frame
            ),
            None
        );
        assert_eq!(clipped_rect(Edges { top: 1, ..native }, frame), None);
        assert_eq!(
            clipped_rect(
                Edges {
                    left: -50,
                    ..native
                },
                frame
            ),
            Some(Rect::new(-50, -50, 10, 50))
        );
    }

    #[test]
    fn overlapping_siblings_lose_the_overlap_themselves_and_so_does_everything_below_them() {
        let panel = Rect::new(-90, 10, 120, 100);
        let button = Rect::new(-80, 20, 30, 20);
        let apart = Rect::new(60, 10, 40, 40);
        let under_button = Rect::new(-85, 15, 60, 40);
        let clear = Rect::new(-20, 70, 40, 20);
        let deep = Rect::new(-70, 25, 10, 10);
        let tree = Fake(vec![
            (FRAME, vec![1, 2, 3]),
            (panel, vec![4, 5]),
            (button, vec![6]),
            (apart, vec![]),
            (under_button, vec![]),
            (clear, vec![]),
            (deep, vec![]),
        ]);
        let elements = offers(&tree, &[FRAME], 64);

        // No offered rectangle of any control touches the overlap of the two siblings:
        // not the larger sibling, not the smaller one, nor a descendant of either.
        let overlap = panel.intersect(button).unwrap();
        assert_eq!(overlap, button);
        assert!(
            elements
                .iter()
                .all(|element| element.rect.intersect(overlap).is_none())
        );
        // The smaller sibling lies wholly in the overlap, so it and its child are gone.
        assert!(
            elements
                .iter()
                .all(|element| element.bounds != button && element.bounds != deep)
        );
        // The larger sibling is offered as exactly the four pieces round the overlap.
        let mut pieces: Vec<Rect> = elements
            .iter()
            .filter(|element| element.bounds == panel)
            .map(|element| element.rect)
            .collect();
        pieces.sort_unstable_by_key(|r| (r.y, r.x));
        assert_eq!(
            pieces,
            [
                Rect::new(-90, 10, 120, 10),
                Rect::new(-90, 20, 10, 20),
                Rect::new(-50, 20, 80, 20),
                Rect::new(-90, 40, 120, 70),
            ]
        );
        // Its child under the button keeps only what lies outside the overlap.
        let child: i64 = elements
            .iter()
            .filter(|element| element.bounds == under_button)
            .map(|element| area(element.rect))
            .sum();
        assert_eq!(child, area(under_button) - area(button));
        // Untouched controls come through whole.
        for whole in [apart, clear] {
            assert_eq!(
                elements
                    .iter()
                    .filter(|element| element.bounds == whole)
                    .map(|element| element.rect)
                    .collect::<Vec<_>>(),
                [whole]
            );
        }

        // Hit tests: nothing anywhere in the overlap, the right control elsewhere.
        for (x, y) in [(-80, 20), (-65, 30), (-51, 39), (-70, 25)] {
            assert_eq!(hit(&elements, x, y), None, "{x},{y}");
        }
        assert_eq!(hit(&elements, -84, 16), Some(under_button));
        assert_eq!(hit(&elements, -40, 30), Some(under_button));
        assert_eq!(hit(&elements, -88, 12), Some(panel));
        assert_eq!(hit(&elements, 0, 80), Some(clear));
        assert_eq!(hit(&elements, 70, 20), Some(apart));
        assert_eq!(hit(&elements, 40, 20), None);
    }

    #[test]
    fn equal_siblings_and_three_way_overlaps_leave_only_the_parts_claimed_once() {
        let a = Rect::new(0, 0, 40, 40);
        let b = Rect::new(20, 0, 40, 40);
        let c = Rect::new(30, 20, 40, 40);
        let twin = Rect::new(100, 100, 30, 30);
        let tree = Fake(vec![
            (FRAME, vec![1, 2, 3, 4, 5]),
            (a, vec![]),
            (b, vec![]),
            (c, vec![]),
            (twin, vec![]),
            (twin, vec![]),
        ]);
        let elements = offers(&tree, &[FRAME], 64);
        assert!(elements.iter().all(|element| element.bounds != twin));
        for y in 0..60 {
            for x in 0..70 {
                let at = Pt::new(x, y);
                let claims = [a, b, c].iter().filter(|r| r.contains(at)).count();
                let offered: Vec<_> = elements
                    .iter()
                    .filter(|element| element.rect.contains(at))
                    .collect();
                if claims == 1 {
                    assert_eq!(offered.len(), 1, "{at:?}");
                    assert!(offered[0].bounds.contains(at));
                } else {
                    assert!(offered.is_empty(), "{at:?}");
                }
            }
        }
    }

    #[test]
    fn children_are_clipped_to_every_ancestor_and_to_what_the_window_shows() {
        let viewport = Rect::new(-20, 10, 100, 60);
        let list = Rect::new(-50, 0, 110, 50);
        let row = Rect::new(-10, 44, 90, 36);
        let tree = Fake(vec![
            (FRAME, vec![1]),
            (viewport, vec![2]),
            (list, vec![3]),
            (row, vec![]),
        ]);
        let elements = offers(&tree, &[FRAME], 64);
        let rects: Vec<_> = elements.iter().map(|e| (e.rect, e.depth)).collect();
        assert_eq!(
            rects,
            [
                (viewport, 1),
                (Rect::new(-20, 10, 80, 40), 2),
                (Rect::new(-10, 44, 70, 6), 3),
            ]
        );
        // What another window covers is not offered, and a control seen in part is offered
        // as the part.
        let shown = [Rect::new(-100, 0, 300, 30)];
        let rects: Vec<_> = offers(&tree, &shown, 64).iter().map(|e| e.rect).collect();
        assert_eq!(
            rects,
            [Rect::new(-20, 10, 100, 20), Rect::new(-20, 10, 80, 20)]
        );
    }

    #[test]
    fn an_unfinished_sibling_group_offers_none_of_its_members_and_a_stop_offers_nothing() {
        let tree = Fake(vec![
            (FRAME, vec![1, 2, 3]),
            (Rect::new(0, 0, 10, 10), vec![]),
            (Rect::new(20, 0, 10, 10), vec![]),
            (Rect::new(5, 5, 10, 10), vec![]),
        ]);
        // The third sibling, which overlaps the first, is never reached.
        assert!(offers(&tree, &[FRAME], 2).is_empty());
        let complete = offers(&tree, &[FRAME], 4);
        for (rect, _) in &tree.0[1..] {
            assert!(complete.iter().any(|element| element.bounds == *rect));
        }

        let calls = std::cell::Cell::new(0);
        let stopped = collect(
            &tree,
            &0,
            FRAME,
            &[FRAME],
            Budget {
                max_depth: 8,
                nodes: 64,
                pieces: 256,
                keep_going: &|| {
                    calls.set(calls.get() + 1);
                    calls.get() < 6
                },
            },
        );
        assert!(stopped.is_err());
    }
}
