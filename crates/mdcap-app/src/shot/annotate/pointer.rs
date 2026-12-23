//! The mouse pointer on the overlay.
//!
//! The picture was taken without it. `P` lays its picture where it was at the key, on a tile
//! above the frozen picture, for as long as the selection can still change. When the picture
//! is confirmed or annotation begins it becomes an object under the other marks, the same as
//! the editor's.
use std::rc::Rc;

use mdcap_capture::Cursor;
use mdcap_draw::Sprite;
use mdcap_library::annotations::{Object, pointer};
use mdcap_model::geom::{Pt, Rect};
use mdshared_text::image::Image;

use super::{Edit, Snapshot, preview_bytes};

/// The pointer at the key, with its upper left corner on the desktop.
pub(super) struct Captured {
    picture: Image,
    at: Pt,
    /// Made when it is first shown, at its place on the desktop.
    object: Option<Object>,
    /// Its tile, made when it is first shown.
    tile: std::cell::OnceCell<Rc<Sprite>>,
}

impl Edit {
    /// Hands over the pointer that was read with the key-time picture, if one showed.
    pub fn captured_pointer(&mut self, cursor: Option<&Cursor>, tip: Pt) {
        self.pointer = cursor.and_then(|cursor| {
            Some(Captured {
                picture: Image::new(cursor.width, cursor.height, cursor.rgba.clone())?,
                at: Pt::new(tip.x - cursor.hotspot.x, tip.y - cursor.hotspot.y),
                object: None,
                tile: Default::default(),
            })
        });
    }

    /// Shows or hides the pointer over a selection that is still free to change. Returns what
    /// to say when it cannot. `key_picture` is whether the picture on screen is the one taken
    /// at the key: the pointer belongs to no other.
    pub fn toggle_waiting_pointer(&mut self, key_picture: bool) -> Option<String> {
        if self.session.pointer_waits {
            self.session.pointer_waits = false;
            return None;
        }
        if !key_picture {
            return Some("The pointer is kept only for the picture taken at the key".into());
        }
        match self.pointer_object() {
            Ok(_) => {
                self.session.pointer_waits = true;
                None
            }
            Err(reason) => Some(reason),
        }
    }

    /// Shows or hides the pointer in the picture that annotation froze.
    pub(super) fn toggle_pointer(&mut self, rect: Rect) {
        let captured = self.pointer_in(rect);
        self.session.picture = Some([rect.w as f32, rect.h as f32]);
        self.session.toggle_pointer(|| captured);
    }

    /// Begins annotation on this picture, with the pointer in it if it shows.
    pub(super) fn freeze(&mut self, snapshot: Snapshot) {
        self.lay_pointer(snapshot.rect);
        self.snapshot = Some(snapshot);
    }

    /// The pointer as an object at its place on the desktop.
    fn pointer_object(&mut self) -> Result<&Object, String> {
        let captured = self
            .pointer
            .as_mut()
            .ok_or("The pointer was hidden when the picture was taken")?;
        if captured.object.is_none() {
            let object = pointer::object(&captured.picture, captured.at);
            captured.object = Some(object.map_err(|error| error.to_string())?);
        }
        captured.object.as_ref().ok_or_else(String::new)
    }

    /// The pointer as an object of the picture that `rect` was selected from.
    fn pointer_in(&mut self, rect: Rect) -> Result<Object, String> {
        let mut object = self.pointer_object()?.clone();
        object
            .shape
            .transform(|[x, y]| [x - rect.x as f32, y - rect.y as f32]);
        Ok(object)
    }

    /// Makes the pointer that shows over the picture an object of what `rect` was selected
    /// from. A selection that does not hold any of it goes without, as the overlay shows.
    pub fn lay_pointer(&mut self, rect: Rect) {
        if !std::mem::take(&mut self.session.pointer_waits) {
            return;
        }
        if let Ok(object) = self.pointer_in(rect) {
            let size = [rect.w as f32, rect.h as f32];
            crate::annotation::pointer::lay(&mut self.session.document, object, size);
        }
    }

    /// The tile that shows the pointer while the selection can still change.
    pub fn pointer_sprite(&self) -> Option<Rc<Sprite>> {
        let captured = self.pointer.as_ref()?;
        self.session.pointer_waits.then(|| {
            let tile = captured.tile.get_or_init(|| {
                let mut bgra = vec![0; captured.picture.rgba.len()];
                preview_bytes(&captured.picture.rgba, &mut bgra);
                let rect = Rect::new(
                    captured.at.x,
                    captured.at.y,
                    captured.picture.width as i32,
                    captured.picture.height as i32,
                );
                Rc::new(Sprite::new(rect, bgra))
            });
            Rc::clone(tile)
        })
    }
}

#[cfg(test)]
mod tests {
    use mdcap_library::annotations::Geometry;

    use super::super::tests::frozen;
    use super::*;
    use crate::annotation::{Command, Tool};

    fn edit() -> Edit {
        let mut edit = Edit::new();
        let cursor = Cursor {
            width: 2,
            height: 3,
            hotspot: Pt::new(1, 1),
            rgba: [200, 100, 50, 128].repeat(6),
        };
        edit.captured_pointer(Some(&cursor), Pt::new(-20, 31));
        edit
    }

    fn at(object: &Object) -> [f32; 2] {
        assert!(matches!(object.shape, Geometry::Pointer { .. }));
        object.shape.points()[0]
    }

    #[test]
    fn the_pointer_is_hidden_until_asked_for_and_shows_where_it_was() {
        let mut edit = edit();
        assert!(edit.pointer_sprite().is_none());
        assert_eq!(edit.toggle_waiting_pointer(true), None);
        let sprite = edit.pointer_sprite().unwrap();
        assert_eq!(sprite.rect, Rect::new(-21, 30, 2, 3));
        assert_eq!(sprite.bgra[..4], [25, 50, 100, 128]);
        assert_eq!(edit.toggle_waiting_pointer(true), None);
        assert!(edit.pointer_sprite().is_none());
        edit.lay_pointer(Rect::new(-40, 20, 50, 50));
        assert!(edit.finish().1.objects.is_empty());
    }

    #[test]
    fn a_confirmed_picture_gets_the_shown_pointer_at_its_place_in_it() {
        let mut edit = edit();
        edit.toggle_waiting_pointer(true);
        edit.lay_pointer(Rect::new(-40, 20, 50, 50));
        assert_eq!(at(&edit.finish().1.objects[0]), [19., 10.]);
        // A selection beside the pointer goes without it.
        let mut edit = self::edit();
        edit.toggle_waiting_pointer(true);
        edit.lay_pointer(Rect::new(0, 0, 50, 50));
        assert!(edit.finish().1.objects.is_empty());
    }

    #[test]
    fn annotation_takes_the_shown_pointer_over() {
        let rect = Rect::new(-40, 20, 50, 50);
        let mut edit = edit();
        edit.toggle_waiting_pointer(true);
        let base = Image::new(50, 50, [9, 9, 9, 255].repeat(2500)).unwrap();
        edit.freeze(frozen(rect, base));
        assert!(edit.pointer_sprite().is_none());
        assert_eq!(at(&edit.session.document.objects[0]), [19., 10.]);
        // It is not a step of the user's to undo, and `P` takes it away and brings it back.
        edit.session.command(Command::Tool(Tool::Select));
        edit.session.command(Command::Undo);
        assert!(edit.session.pointer_shown());
        edit.toggle_pointer(rect);
        assert!(edit.session.document.objects.is_empty());
        edit.toggle_pointer(rect);
        assert_eq!(at(&edit.session.document.objects[0]), [19., 10.]);
    }

    #[test]
    fn a_missing_pointer_and_another_picture_say_why() {
        let mut edit = edit();
        let note = edit.toggle_waiting_pointer(false).unwrap();
        assert!(note.contains("taken at the key"), "{note}");
        assert!(edit.pointer_sprite().is_none());
        edit.captured_pointer(None, Pt::new(0, 0));
        let note = edit.toggle_waiting_pointer(true).unwrap();
        assert!(note.contains("hidden"), "{note}");
        // One that is shown can be put away whatever is on screen.
        let mut edit = self::edit();
        edit.toggle_waiting_pointer(true);
        assert_eq!(edit.toggle_waiting_pointer(false), None);
        assert!(edit.pointer_sprite().is_none());
    }
}
