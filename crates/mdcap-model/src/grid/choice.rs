//! Which captures of the grid are selected. The rules are a Windows file list's: a click selects
//! alone, `Ctrl` adds or removes, `Shift` runs from the anchor, and both add the run.
//!
//! The selection holds captures, not places, so a new capture at the top of the list moves
//! nothing. Every call that needs the order takes it: the captures as they are listed now.

use std::collections::HashSet;

use crate::ids::CaptureId;

/// The selected captures, the one the keyboard is on and the fixed end of a `Shift` run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Choice {
    chosen: HashSet<CaptureId>,
    cursor: Option<CaptureId>,
    anchor: Option<CaptureId>,
    /// Where the cursor was listed, for when its capture goes.
    place: usize,
}

fn place(order: &[CaptureId], id: Option<CaptureId>) -> Option<usize> {
    let id = id?;
    order.iter().position(|&other| other == id)
}

impl Choice {
    pub fn contains(&self, id: CaptureId) -> bool {
        self.chosen.contains(&id)
    }

    pub fn len(&self) -> usize {
        self.chosen.len()
    }

    pub fn is_empty(&self) -> bool {
        self.chosen.is_empty()
    }

    /// The capture the keyboard is on.
    pub fn cursor(&self) -> Option<CaptureId> {
        self.cursor
    }

    /// Where the cursor is listed.
    pub fn cursor_place(&self, order: &[CaptureId]) -> Option<usize> {
        // It is nearly always still where it was.
        if self.cursor.is_some() && order.get(self.place).copied() == self.cursor {
            return Some(self.place);
        }
        place(order, self.cursor)
    }

    /// The selected captures as they are listed.
    pub fn in_order(&self, order: &[CaptureId]) -> Vec<CaptureId> {
        order
            .iter()
            .copied()
            .filter(|id| self.chosen.contains(id))
            .collect()
    }

    /// Nothing selected; the keyboard stays where it is.
    pub fn clear(&mut self) {
        self.chosen.clear();
    }

    fn put(&mut self, order: &[CaptureId], at: usize) -> Option<CaptureId> {
        let id = *order.get(at)?;
        self.cursor = Some(id);
        self.place = at;
        Some(id)
    }

    /// Selects one alone and puts the keyboard on it.
    pub fn only(&mut self, order: &[CaptureId], at: usize) {
        if let Some(id) = self.put(order, at) {
            self.chosen.clear();
            self.chosen.insert(id);
            self.anchor = Some(id);
        }
    }

    /// Adds or removes one: `Ctrl`+click, a tile's tick, `Ctrl`+`Space`.
    pub fn toggle(&mut self, order: &[CaptureId], at: usize) {
        if let Some(id) = self.put(order, at) {
            if !self.chosen.remove(&id) {
                self.chosen.insert(id);
            }
            self.anchor = Some(id);
        }
    }

    pub fn click(&mut self, order: &[CaptureId], at: usize, ctrl: bool, shift: bool) {
        match (ctrl, shift) {
            (_, true) => self.run_to(order, at, ctrl),
            (true, false) => self.toggle(order, at),
            (false, false) => self.only(order, at),
        }
    }

    /// Selects from the anchor to `at`, in place of the rest or beside it.
    fn run_to(&mut self, order: &[CaptureId], at: usize, add: bool) {
        let from = place(order, self.anchor)
            .or_else(|| self.cursor_place(order))
            .unwrap_or(at);
        let Some(id) = self.put(order, at) else {
            return;
        };
        self.anchor = order.get(from).copied().or(Some(id));
        if !add {
            self.chosen.clear();
        }
        self.chosen
            .extend(&order[from.min(at)..=from.max(at).min(order.len() - 1)]);
    }

    /// A key moved to `at`: it is selected alone, or the run from the anchor when `extend`.
    pub fn move_to(&mut self, order: &[CaptureId], at: usize, extend: bool) {
        self.click(order, at, false, extend);
    }

    /// Puts the keyboard on `at` and leaves the selection: `Ctrl`+arrow.
    pub fn look_at(&mut self, order: &[CaptureId], at: usize) {
        self.put(order, at);
    }

    /// Right click: a selected capture keeps the whole selection, any other is selected alone.
    pub fn context(&mut self, order: &[CaptureId], at: usize) {
        match order.get(at) {
            Some(&id) if self.chosen.contains(&id) => {
                self.put(order, at);
            }
            _ => self.only(order, at),
        }
    }

    pub fn all(&mut self, order: &[CaptureId]) {
        self.chosen = order.iter().copied().collect();
        if self.cursor_place(order).is_none() {
            self.put(order, 0);
        }
    }

    /// A rubber band over these places, on top of what was selected when it began.
    pub fn band(&mut self, order: &[CaptureId], before: &Choice, over: &[usize]) {
        self.chosen = before.chosen.clone();
        self.chosen
            .extend(over.iter().filter_map(|&at| order.get(at)));
    }

    /// The list changed: what is no longer in it is no longer selected. When the capture the
    /// keyboard was on is gone, the keyboard goes to the one now in its place, unselected.
    pub fn retain(&mut self, order: &[CaptureId]) {
        if !self.chosen.is_empty() {
            let listed: HashSet<CaptureId> = order.iter().copied().collect();
            self.chosen.retain(|id| listed.contains(id));
        }
        match self.cursor_place(order) {
            Some(at) => self.place = at,
            None if self.cursor.is_some() => {
                self.cursor = None;
                self.put(order, self.place.min(order.len().saturating_sub(1)));
            }
            None => {}
        }
        if place(order, self.anchor).is_none() {
            self.anchor = self.cursor;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(n: u64) -> Vec<CaptureId> {
        (0..n).map(|i| CaptureId::new(1_000 + i, 1)).collect()
    }

    fn places(choice: &Choice, order: &[CaptureId]) -> Vec<usize> {
        (0..order.len())
            .filter(|&i| choice.contains(order[i]))
            .collect()
    }

    #[test]
    fn clicks_follow_the_rules_of_a_file_list() {
        let order = list(10);
        let mut c = Choice::default();
        c.click(&order, 2, false, false);
        assert_eq!(places(&c, &order), [2]);
        c.click(&order, 5, false, true);
        assert_eq!(places(&c, &order), [2, 3, 4, 5]);
        // The run turns round its anchor.
        c.click(&order, 0, false, true);
        assert_eq!(places(&c, &order), [0, 1, 2]);
        c.click(&order, 7, true, false);
        c.click(&order, 9, true, true);
        assert_eq!(places(&c, &order), [0, 1, 2, 7, 8, 9]);
        c.click(&order, 8, true, false);
        assert_eq!(places(&c, &order), [0, 1, 2, 7, 9]);
        assert_eq!(c.cursor(), Some(order[8]));
        c.click(&order, 99, false, true);
        assert_eq!(c.len(), 5);
    }

    #[test]
    fn a_shift_run_from_nothing_starts_where_it_ends() {
        let order = list(4);
        let mut c = Choice::default();
        c.click(&order, 2, false, true);
        assert_eq!(places(&c, &order), [2]);
        assert_eq!(c.in_order(&order), [order[2]]);
    }

    #[test]
    fn a_right_click_keeps_a_selection_it_lands_in() {
        let order = list(6);
        let mut c = Choice::default();
        c.click(&order, 1, false, false);
        c.click(&order, 3, false, true);
        c.context(&order, 2);
        assert_eq!(c.len(), 3);
        c.context(&order, 5);
        assert_eq!(places(&c, &order), [5]);
    }

    #[test]
    fn a_new_capture_at_the_top_moves_no_selection() {
        let order = list(5);
        let mut c = Choice::default();
        c.only(&order, 1);
        let mut longer = vec![CaptureId::new(9_999, 1)];
        longer.extend(&order);
        c.retain(&longer);
        assert_eq!(places(&c, &longer), [2]);
        assert_eq!(c.cursor_place(&longer), Some(2));
    }

    #[test]
    fn when_the_capture_under_the_keyboard_goes_the_next_one_takes_its_place() {
        let order = list(5);
        let mut c = Choice::default();
        c.only(&order, 4);
        c.retain(&order[..4]);
        assert!(c.is_empty());
        assert_eq!(c.cursor(), Some(order[3]));
        c.retain(&[]);
        assert_eq!(c.cursor(), None);
    }

    #[test]
    fn all_and_the_rubber_band() {
        let order = list(6);
        let mut c = Choice::default();
        c.all(&order);
        assert_eq!(c.len(), 6);
        assert_eq!(c.cursor(), Some(order[0]));
        c.only(&order, 5);
        let before = c.clone();
        c.band(&order, &before, &[1, 2]);
        assert_eq!(places(&c, &order), [1, 2, 5]);
        c.band(&order, &before, &[]);
        assert_eq!(places(&c, &order), [5]);
    }
}
