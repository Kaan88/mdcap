//! Captures the user deleted that can still be taken back.
//!
//! Deleting for good is final, so the window waits before it asks the library for it: the
//! captures leave the screen at once, the toast offers Undo, and only when its time is over are
//! they handed on to be deleted. Nothing is written until then, so a window that is killed
//! keeps them.

use crate::ids::CaptureId;

/// How long Undo is offered.
pub const UNDO_MS: u64 = 7_000;

/// The one deletion that waits. Another one takes its place, and then the first is due at once.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Leaving {
    ids: Vec<CaptureId>,
    until: u64,
}

impl Leaving {
    /// Takes these captures off the screen. Returns those of a deletion that still waited; the
    /// caller deletes them now.
    #[must_use]
    pub fn put(&mut self, ids: Vec<CaptureId>, now_ms: u64) -> Vec<CaptureId> {
        if ids.is_empty() {
            return Vec::new();
        }
        self.until = now_ms.saturating_add(UNDO_MS);
        std::mem::replace(&mut self.ids, ids)
    }

    /// Whether a capture is on its way out and must not be shown.
    pub fn has(&self, id: CaptureId) -> bool {
        self.ids.contains(&id)
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// Undo: they stay. Returns them, to be selected again.
    pub fn undo(&mut self) -> Vec<CaptureId> {
        std::mem::take(&mut self.ids)
    }

    /// When the wait ends, for a timer; `None` when nothing waits.
    pub fn until(&self) -> Option<u64> {
        (!self.ids.is_empty()).then_some(self.until)
    }

    /// The captures whose time is over. The caller deletes them.
    #[must_use]
    pub fn due(&mut self, now_ms: u64) -> Vec<CaptureId> {
        if now_ms >= self.until {
            std::mem::take(&mut self.ids)
        } else {
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_deletion_is_handed_on_once_its_undo_time_is_over() {
        let ids: Vec<_> = (0..3).map(|n| CaptureId::new(n, 1)).collect();
        let mut leaving = Leaving::default();
        assert!(leaving.put(vec![ids[0]], 1_000).is_empty());
        assert!(leaving.has(ids[0]) && !leaving.has(ids[1]));
        assert!(leaving.due(1_000 + UNDO_MS - 1).is_empty());
        assert_eq!(leaving.due(leaving.until().unwrap()), [ids[0]]);
        assert_eq!(leaving.until(), None);
    }

    #[test]
    fn undo_keeps_them_and_a_second_deletion_lets_the_first_go() {
        let ids: Vec<_> = (0..3).map(|n| CaptureId::new(n, 1)).collect();
        let mut leaving = Leaving::default();
        assert!(leaving.put(vec![ids[0]], 0).is_empty());
        assert!(leaving.put(Vec::new(), 1).is_empty());
        assert_eq!(leaving.put(vec![ids[1], ids[2]], 5), [ids[0]]);
        assert_eq!(leaving.undo(), [ids[1], ids[2]]);
        assert!(leaving.due(u64::MAX).is_empty());
    }
}
