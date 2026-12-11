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

/// Why a walk offers nothing at all for its window.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Stopped {
    /// A deadline, a cancellation or a provider failure.
    Ended,
    /// A control reaches outside its parent. It may be a popup or dropdown painted over
    /// other controls, and the tree does not say which ones it covers.
    Overflow,
    /// A container without size has children: a portal root, whose children are drawn
    /// anywhere in the window.
    EmptyContainer,
}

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
/// Every control met must lie inside its parent, so a parent's rectangle holds everything
/// drawn for its subtree. A window where one does not offers no controls. Where two
/// siblings overlap, the provider does not say which one is painted on top, so the overlap
/// is taken out of both of them and out of everything beneath either.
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
    let Some(hold) = tree.bounds(root)? else {
        return Ok(Vec::new());
    };
    let Some(clip) = clipped_rect(hold, frame) else {
        return Ok(Vec::new());
    };
    // The window's own rectangle reaches past its DWM frame by the invisible resize
    // borders. A control there is inside its parent, and is cut to the frame like the rest.
    walk.children(root, hold, clip, visible, 1)?;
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
            Err(Stopped::Ended)
        }
    }

    fn full(&self) -> bool {
        self.budget.nodes == 0 || self.elements.len() >= self.budget.pieces
    }

    fn children(
        &mut self,
        parent: &T::Node,
        hold: Edges,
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
            let rect = match self.tree.bounds(&node)? {
                // Reported as off screen: it paints nothing.
                None => None,
                Some(edges) if edges.right <= edges.left || edges.bottom <= edges.top => {
                    if self.tree.first_child(&node)?.is_some() {
                        return Err(Stopped::EmptyContainer);
                    }
                    None
                }
                Some(edges) if !inside(edges, hold) => return Err(Stopped::Overflow),
                Some(edges) => clipped_rect(edges, clip).map(|rect| (edges, rect)),
            };
            if self.full() {
                // An unfinished sibling group has unknown overlaps.
                return Ok(());
            }
            self.check()?;
            next = self.tree.next_sibling(&node)?;
            if let Some((edges, rect)) = rect {
                siblings.push((node, edges));
                bounds.push(rect);
            }
        }
        for (index, (node, edges)) in siblings.iter().enumerate() {
            self.check()?;
            let rect = bounds[index];
            let Some(region) = unambiguous(index, &bounds, visible, self.budget.keep_going) else {
                continue;
            };
            if region.is_empty() {
                continue;
            }
            append_pieces(&mut self.elements, rect, depth, &region, self.budget.pieces);
            self.children(node, *edges, rect, &region, depth + 1)?;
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

/// Whether a control's reported rectangle lies within its parent's.
fn inside(native: Edges, parent: Edges) -> bool {
    native.left >= parent.left
        && native.top >= parent.top
        && native.right <= parent.right
        && native.bottom <= parent.bottom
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
            Ok((rect != OFF_SCREEN).then_some(Edges {
                left: rect.x,
                top: rect.y,
                right: rect.right(),
                bottom: rect.bottom(),
            }))
        }
    }

    const FRAME: Rect = Rect::new(-100, 0, 300, 200);
    /// Stands for a node the provider reports as off screen.
    const OFF_SCREEN: Rect = Rect::new(9000, 9000, 1, 1);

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
    fn nested_controls_are_offered_whole_or_as_the_part_the_window_shows() {
        let viewport = Rect::new(-20, 10, 100, 60);
        let list = Rect::new(-20, 10, 80, 40);
        let row = Rect::new(-10, 44, 70, 6);
        let nothing = Rect::new(0, 0, 0, 0);
        let tree = Fake(vec![
            (FRAME, vec![1, 4, 5]),
            (viewport, vec![2]),
            (list, vec![3]),
            (row, vec![]),
            // Neither a node reported off screen nor a childless one without size paints.
            (OFF_SCREEN, vec![]),
            (nothing, vec![]),
        ]);
        let elements = offers(&tree, &[FRAME], 64);
        let rects: Vec<_> = elements.iter().map(|e| (e.rect, e.depth)).collect();
        assert_eq!(rects, [(viewport, 1), (list, 2), (row, 3)]);
        // What another window covers is not offered, and a control seen in part is offered
        // as the part.
        let shown = [Rect::new(-100, 0, 300, 30)];
        let rects: Vec<_> = offers(&tree, &shown, 64).iter().map(|e| e.rect).collect();
        assert_eq!(
            rects,
            [Rect::new(-20, 10, 100, 20), Rect::new(-20, 10, 80, 20)]
        );
    }

    fn refusal(tree: &Fake) -> Result<Vec<Element>, Stopped> {
        collect(
            tree,
            &0,
            FRAME,
            &[FRAME],
            Budget {
                max_depth: 8,
                nodes: 64,
                pieces: 256,
                keep_going: &|| true,
            },
        )
    }

    #[test]
    fn a_dropdown_reaching_out_of_its_parent_leaves_the_window_without_controls() {
        let nav = Rect::new(-100, 0, 300, 30);
        let main = Rect::new(-100, 30, 300, 170);
        let menu = Rect::new(-90, 5, 60, 20);
        // Absolutely positioned: a child of the menu button, painted over the main pane.
        let dropdown = Rect::new(-90, 30, 120, 90);
        let article = Rect::new(-80, 40, 200, 100);
        let item = Rect::new(-85, 35, 110, 20);
        let tree = |dropdown_parent: usize, dropdown: Rect| {
            let mut nodes = vec![
                (FRAME, vec![1, 2]),
                (nav, vec![3]),
                (main, vec![4]),
                (menu, vec![]),
                (article, vec![]),
                (dropdown, vec![6]),
                (item, vec![]),
            ];
            nodes[dropdown_parent].1.push(5);
            Fake(nodes)
        };
        // Under the button, under the strip, and only partly outside its parent.
        assert_eq!(refusal(&tree(3, dropdown)).unwrap_err(), Stopped::Overflow);
        assert_eq!(refusal(&tree(1, dropdown)).unwrap_err(), Stopped::Overflow);
        let partly = Rect::new(-90, 20, 120, 90);
        assert_eq!(refusal(&tree(1, partly)).unwrap_err(), Stopped::Overflow);
        // Outside the window frame altogether is still outside its parent.
        let beyond = Rect::new(400, 30, 120, 90);
        assert_eq!(refusal(&tree(3, beyond)).unwrap_err(), Stopped::Overflow);
        // The same dropdown closed (reported off screen) refuses nothing.
        let offered = refusal(&tree(3, OFF_SCREEN)).unwrap();
        for whole in [nav, main, menu, article] {
            assert!(offered.iter().any(|element| element.rect == whole));
        }
        assert!(offered.iter().all(|element| element.bounds != item));
    }

    #[test]
    fn a_control_in_the_windows_invisible_border_is_inside_it_and_cut_to_the_frame() {
        // The window's own rectangle is 7 pixels wider than its frame on three sides.
        let own = Rect::new(-107, 0, 314, 207);
        let caption = Rect::new(-107, 0, 314, 30);
        let close = Rect::new(170, 0, 37, 30);
        let tree = Fake(vec![(own, vec![1]), (caption, vec![2]), (close, vec![])]);
        let rects: Vec<_> = refusal(&tree).unwrap().iter().map(|e| e.rect).collect();
        assert_eq!(
            rects,
            [Rect::new(-100, 0, 300, 30), Rect::new(170, 0, 30, 30)]
        );
        // Past the window's own rectangle is an overflow at the first level too.
        let tree = Fake(vec![(own, vec![1]), (Rect::new(-108, 0, 20, 20), vec![])]);
        assert_eq!(refusal(&tree).unwrap_err(), Stopped::Overflow);
    }

    #[test]
    fn a_sizeless_container_with_children_leaves_the_window_without_controls() {
        let app = Rect::new(-100, 0, 300, 200);
        let button = Rect::new(-50, 50, 80, 30);
        let portal = Rect::new(-100, 0, 0, 0);
        let modal = Rect::new(-60, 40, 150, 100);
        let tree = Fake(vec![
            (FRAME, vec![1, 3]),
            (app, vec![2]),
            (button, vec![]),
            (portal, vec![4]),
            (modal, vec![]),
        ]);
        assert_eq!(refusal(&tree).unwrap_err(), Stopped::EmptyContainer);
        // A line without height is sizeless too.
        let line = Rect::new(-100, 100, 300, 0);
        let tree = Fake(vec![
            (FRAME, vec![1]),
            (app, vec![2, 3]),
            (button, vec![]),
            (line, vec![4]),
            (modal, vec![]),
        ]);
        assert_eq!(refusal(&tree).unwrap_err(), Stopped::EmptyContainer);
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
