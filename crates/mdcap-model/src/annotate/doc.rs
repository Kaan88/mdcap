//! A capture's annotations and their history: every change can be undone and redone.
//!
//! The document holds the objects in drawing order (the first is drawn first, under the others)
//! and the crop. Each change is recorded as edits that can be applied backwards; one user action
//! is one undo step, however many edits it took.
//!
//! A drag is a *gesture*: `begin` opens it, every change while it is open is shown at once and
//! gathered, and `commit` turns what was gathered into one undo step (or nothing, when nothing
//! changed). `cancel` puts everything back as it was at `begin`. A change made with no gesture
//! open is a step of its own. Undo and redo close an open gesture first, committing it.
//!
//! The crop is part of the history, so that `Ctrl+Z` also takes back a change of the overlay's
//! selection once annotating has begun, or a crop in the editor (DESIGN.md, Annotating).
//!
//! Which objects are selected is not here: it is the interface's state, not the capture's.

use super::object::{Colour, Grip, ObjId, Object, P, Shape, Step};
use crate::geom::Rect;

/// The most undo steps kept; the oldest is dropped past it.
pub const HISTORY: usize = 500;

/// How far a duplicate is placed from its original, right and down, in pixels.
pub const DUPLICATE_OFFSET: f32 = 12.0;

#[derive(Clone, Debug, PartialEq)]
enum Edit {
    Insert {
        at: usize,
        object: Object,
    },
    Remove {
        at: usize,
        object: Object,
    },
    Replace {
        id: ObjId,
        before: Shape,
        after: Shape,
    },
    Reorder {
        from: usize,
        to: usize,
    },
    Crop {
        before: Option<Rect>,
        after: Option<Rect>,
    },
}

/// The annotations of one capture, with their undo history.
#[derive(Clone, Debug, Default)]
pub struct Document {
    objects: Vec<Object>,
    crop: Option<Rect>,
    next_id: u32,
    undo: Vec<Vec<Edit>>,
    redo: Vec<Vec<Edit>>,
    open: Option<Vec<Edit>>,
    revision: u64,
}

impl Document {
    /// An empty document with no crop.
    pub fn new() -> Document {
        Document {
            next_id: 1,
            ..Document::default()
        }
    }

    /// A document holding objects read from a file, with no history. Ids are kept; the next new
    /// id is past the largest of them.
    pub fn from_parts(objects: Vec<Object>, crop: Option<Rect>) -> Document {
        let next_id = objects
            .iter()
            .map(|o| o.id.0)
            .max()
            .map_or(1, |m| m.saturating_add(1));
        Document {
            objects,
            crop,
            next_id,
            ..Document::default()
        }
    }

    /// The objects in drawing order.
    pub fn objects(&self) -> &[Object] {
        &self.objects
    }

    /// Whether there is nothing to draw and no crop.
    pub fn is_empty(&self) -> bool {
        self.objects.is_empty() && self.crop.is_none()
    }

    /// Whether any object is a redaction: what leaves the tool must then be burned.
    pub fn has_redactions(&self) -> bool {
        self.objects.iter().any(|o| o.shape.is_redaction())
    }

    /// The object with this id.
    pub fn get(&self, id: ObjId) -> Option<&Object> {
        self.objects.iter().find(|o| o.id == id)
    }

    /// The crop in the picture's pixels, or `None` for the whole picture.
    pub fn crop(&self) -> Option<Rect> {
        self.crop
    }

    /// A number that changes with every change, undo and redo, for knowing when to repaint or
    /// save.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Whether there is a step to undo (an open gesture with changes counts).
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty() || self.open.as_ref().is_some_and(|o| !o.is_empty())
    }

    /// Whether there is a step to redo.
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Whether a gesture is open.
    pub fn in_gesture(&self) -> bool {
        self.open.is_some()
    }

    /// The number the next step marker gets: one past the highest there is, or 1.
    pub fn next_step_number(&self) -> u32 {
        self.objects
            .iter()
            .filter_map(|o| match &o.shape {
                Shape::Step(Step { number, .. }) => Some(*number),
                _ => None,
            })
            .max()
            .map_or(1, |n| n.saturating_add(1))
    }

    /// The topmost object that `at` touches, allowing `slack` pixels round thin lines.
    pub fn hit(&self, at: P, slack: f32) -> Option<ObjId> {
        self.objects
            .iter()
            .rev()
            .find(|o| o.shape.hit(at, slack))
            .map(|o| o.id)
    }

    /// The handle of one of `among` within `slack` of `at`: the topmost object's first.
    pub fn grip(&self, among: &[ObjId], at: P, slack: f32) -> Option<(ObjId, Grip)> {
        self.objects
            .iter()
            .rev()
            .filter(|o| among.contains(&o.id))
            .find_map(|o| o.shape.grip_at(at, slack).map(|g| (o.id, g)))
    }

    /// The objects whose bounds lie wholly inside `area`, in drawing order: a rubber-band pick.
    pub fn inside(&self, area: super::object::Frame) -> Vec<ObjId> {
        self.objects
            .iter()
            .filter(|o| {
                let b = o.shape.bounds();
                b.x >= area.x
                    && b.y >= area.y
                    && b.right() <= area.right()
                    && b.bottom() <= area.bottom()
            })
            .map(|o| o.id)
            .collect()
    }

    /// Opens a gesture; one already open is committed first.
    pub fn begin(&mut self) {
        self.commit();
        self.open = Some(Vec::new());
    }

    /// Closes the open gesture as one undo step. Nothing happens without an open gesture, and a
    /// gesture that changed nothing leaves no step.
    pub fn commit(&mut self) {
        if let Some(edits) = self.open.take() {
            self.push_step(edits);
        }
    }

    /// Takes back every change of the open gesture and closes it.
    pub fn cancel(&mut self) {
        if let Some(edits) = self.open.take() {
            for edit in edits.iter().rev() {
                self.apply(&invert(edit));
            }
            self.revision += 1;
        }
    }

    /// Adds an object on top of the others and returns its id.
    pub fn add(&mut self, shape: Shape) -> ObjId {
        let id = ObjId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        let at = self.objects.len();
        self.record(Edit::Insert {
            at,
            object: Object {
                id,
                shape,
                extra: Vec::new(),
            },
        });
        id
    }

    /// Removes these objects. Ids that are not there are ignored. Returns whether anything was
    /// removed.
    pub fn remove(&mut self, ids: &[ObjId]) -> bool {
        let mut edits = Vec::new();
        // From the top down, so each recorded index is right when the edits replay in order.
        for at in (0..self.objects.len()).rev() {
            if ids.contains(&self.objects[at].id) {
                edits.push(Edit::Remove {
                    at,
                    object: self.objects[at].clone(),
                });
            }
        }
        self.record_all(edits)
    }

    /// Replaces an object's shape: what a drag of a handle, an edit of its text or a change of
    /// its options does. Returns whether the object is there.
    pub fn replace(&mut self, id: ObjId, shape: Shape) -> bool {
        let Some(old) = self.get(id) else {
            return false;
        };
        if old.shape == shape {
            return true;
        }
        let before = old.shape.clone();
        self.record(Edit::Replace {
            id,
            before,
            after: shape,
        });
        true
    }

    /// Moves these objects by `dx`, `dy`.
    pub fn translate(&mut self, ids: &[ObjId], dx: f32, dy: f32) -> bool {
        self.map(ids, |s| s.moved(dx, dy))
    }

    /// Drags one handle of an object to `to`.
    pub fn drag_grip(&mut self, id: ObjId, grip: Grip, to: P) -> bool {
        let Some(shape) = self.get(id).map(|o| o.shape.drag_grip(grip, to)) else {
            return false;
        };
        self.replace(id, shape)
    }

    /// Gives these objects a colour.
    pub fn recolour(&mut self, ids: &[ObjId], colour: Colour) -> bool {
        self.map(ids, |s| s.recoloured(colour))
    }

    /// Copies these objects, places each copy [`DUPLICATE_OFFSET`] right and down of its
    /// original, on top of everything, and returns the copies' ids in drawing order.
    pub fn duplicate(&mut self, ids: &[ObjId]) -> Vec<ObjId> {
        let shapes: Vec<Shape> = self
            .objects
            .iter()
            .filter(|o| ids.contains(&o.id))
            .map(|o| o.shape.moved(DUPLICATE_OFFSET, DUPLICATE_OFFSET))
            .collect();
        let mut edits = Vec::new();
        let mut new = Vec::new();
        for (i, shape) in shapes.into_iter().enumerate() {
            let id = ObjId(self.next_id);
            self.next_id = self.next_id.saturating_add(1);
            new.push(id);
            edits.push(Edit::Insert {
                at: self.objects.len() + i,
                object: Object {
                    id,
                    shape,
                    extra: Vec::new(),
                },
            });
        }
        self.record_all(edits);
        new
    }

    /// Moves an object one place up (towards the top) or down in the drawing order.
    pub fn step_order(&mut self, id: ObjId, up: bool) -> bool {
        let Some(from) = self.index(id) else {
            return false;
        };
        let to = if up {
            (from + 1).min(self.objects.len() - 1)
        } else {
            from.saturating_sub(1)
        };
        self.reorder(from, to)
    }

    /// Moves an object to the top or the bottom of the drawing order.
    pub fn to_end(&mut self, id: ObjId, top: bool) -> bool {
        let Some(from) = self.index(id) else {
            return false;
        };
        let to = if top { self.objects.len() - 1 } else { 0 };
        self.reorder(from, to)
    }

    /// Sets the crop; `None` is the whole picture. An empty rectangle counts as `None`.
    pub fn set_crop(&mut self, crop: Option<Rect>) -> bool {
        let crop = crop.filter(|r| !r.is_empty());
        if crop == self.crop {
            return false;
        }
        self.record(Edit::Crop {
            before: self.crop,
            after: crop,
        });
        true
    }

    /// Takes back the last step. An open gesture is committed first, so it is the step taken
    /// back. Returns whether there was one.
    pub fn undo(&mut self) -> bool {
        self.commit();
        let Some(step) = self.undo.pop() else {
            return false;
        };
        for edit in step.iter().rev() {
            self.apply(&invert(edit));
        }
        self.redo.push(step);
        self.revision += 1;
        true
    }

    /// Does again the last step taken back. Returns whether there was one.
    pub fn redo(&mut self) -> bool {
        self.commit();
        let Some(step) = self.redo.pop() else {
            return false;
        };
        for edit in &step {
            self.apply(edit);
        }
        self.undo.push(step);
        self.revision += 1;
        true
    }

    fn index(&self, id: ObjId) -> Option<usize> {
        self.objects.iter().position(|o| o.id == id)
    }

    fn reorder(&mut self, from: usize, to: usize) -> bool {
        if from == to {
            return false;
        }
        self.record(Edit::Reorder { from, to });
        true
    }

    fn map(&mut self, ids: &[ObjId], f: impl Fn(&Shape) -> Shape) -> bool {
        let edits: Vec<Edit> = self
            .objects
            .iter()
            .filter(|o| ids.contains(&o.id))
            .filter_map(|o| {
                let after = f(&o.shape);
                (after != o.shape).then(|| Edit::Replace {
                    id: o.id,
                    before: o.shape.clone(),
                    after,
                })
            })
            .collect();
        self.record_all(edits)
    }

    fn record(&mut self, edit: Edit) {
        self.record_all(vec![edit]);
    }

    fn record_all(&mut self, edits: Vec<Edit>) -> bool {
        if edits.is_empty() {
            return false;
        }
        for edit in &edits {
            self.apply(edit);
        }
        self.revision += 1;
        self.redo.clear();
        match &mut self.open {
            Some(open) => {
                for edit in edits {
                    merge(open, edit);
                }
            }
            None => self.push_step(edits),
        }
        true
    }

    fn push_step(&mut self, mut edits: Vec<Edit>) {
        // A drag that came back to where it started folded into a change to the same value.
        edits.retain(|e| match e {
            Edit::Replace { before, after, .. } => before != after,
            Edit::Crop { before, after } => before != after,
            _ => true,
        });
        if edits.is_empty() {
            return;
        }
        self.undo.push(edits);
        if self.undo.len() > HISTORY {
            self.undo.remove(0);
        }
    }

    fn apply(&mut self, edit: &Edit) {
        match edit {
            Edit::Insert { at, object } => {
                let at = (*at).min(self.objects.len());
                self.objects.insert(at, object.clone());
            }
            Edit::Remove { at, object } => {
                if self.objects.get(*at).is_some_and(|o| o.id == object.id) {
                    self.objects.remove(*at);
                } else if let Some(i) = self.index(object.id) {
                    self.objects.remove(i);
                }
            }
            Edit::Replace { id, after, .. } => {
                if let Some(i) = self.index(*id) {
                    self.objects[i].shape = after.clone();
                }
            }
            Edit::Reorder { from, to } => {
                if *from < self.objects.len() && *to < self.objects.len() {
                    let o = self.objects.remove(*from);
                    self.objects.insert(*to, o);
                }
            }
            Edit::Crop { after, .. } => self.crop = *after,
        }
    }
}

fn invert(edit: &Edit) -> Edit {
    match edit {
        Edit::Insert { at, object } => Edit::Remove {
            at: *at,
            object: object.clone(),
        },
        Edit::Remove { at, object } => Edit::Insert {
            at: *at,
            object: object.clone(),
        },
        Edit::Replace { id, before, after } => Edit::Replace {
            id: *id,
            before: after.clone(),
            after: before.clone(),
        },
        Edit::Reorder { from, to } => Edit::Reorder {
            from: *to,
            to: *from,
        },
        Edit::Crop { before, after } => Edit::Crop {
            before: *after,
            after: *before,
        },
    }
}

/// Adds an edit to an open gesture. A drag replaces the same objects hundreds of times; only the
/// first `before` and the last `after` of each matter, so a replacement folds into the latest
/// edit of the same object when that is a replacement or its insertion, and a crop into the
/// latest crop. Shapes are addressed by id, so folding across other objects' edits or a change
/// of order keeps the result the same.
fn merge(open: &mut Vec<Edit>, edit: Edit) {
    match edit {
        Edit::Replace { id, after, before } => {
            let last = open.iter_mut().rev().find(|e| match e {
                Edit::Insert { object, .. } | Edit::Remove { object, .. } => object.id == id,
                Edit::Replace { id: other, .. } => *other == id,
                _ => false,
            });
            match last {
                Some(Edit::Replace { after: a, .. }) => *a = after,
                // A shape drawn in the same gesture it was added in is added as it ends up.
                Some(Edit::Insert { object, .. }) => object.shape = after,
                _ => open.push(Edit::Replace { id, before, after }),
            }
        }
        Edit::Crop { before, after } => {
            match open
                .iter_mut()
                .rev()
                .find(|e| matches!(e, Edit::Crop { .. }))
            {
                Some(Edit::Crop { after: a, .. }) => *a = after,
                _ => open.push(Edit::Crop { before, after }),
            }
        }
        edit => open.push(edit),
    }
}

#[cfg(test)]
#[path = "doc_tests.rs"]
mod tests;
