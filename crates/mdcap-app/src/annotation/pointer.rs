//! Showing the mouse pointer: a command of the annotation session, on the overlay and in the
//! editor alike. The pointer's picture and place come from outside; this only adds the object
//! or takes it away.
use mdcap_library::annotations::{Document, Geometry, Object};

use super::Session;

fn is_pointer(object: &Object) -> bool {
    matches!(object.shape, Geometry::Pointer { .. })
}

/// Whether the picture carries work of the user's own: anything but the captured pointer.
pub(crate) fn marked(document: &Document) -> bool {
    document.crop.is_some() || !document.objects.iter().all(is_pointer)
}

/// Whether a picture of this size shows any of the pointer.
fn within(object: &Object, [w, h]: [f32; 2]) -> bool {
    let (low, high) = object.shape.bounds();
    low[0] < w && low[1] < h && high[0] > 0. && high[1] > 0.
}

/// Puts the pointer under every other object: it belongs to what was on the screen, so a
/// redaction hides it as it hides the rest.
pub(crate) fn lay(document: &mut Document, object: Object, picture: [f32; 2]) -> bool {
    let visible = within(&object, picture);
    if visible {
        document.objects.insert(0, object);
    }
    visible
}

impl Session {
    /// Whether the pointer shows.
    pub(crate) fn pointer_shown(&self) -> bool {
        self.pointer_waits || self.document.objects.iter().any(is_pointer)
    }

    /// Whether the user has changed nothing: no mark, and no step to undo or do again. The
    /// pointer that was laid into the picture is not a change.
    pub(crate) fn untouched(&self) -> bool {
        !marked(&self.document) && self.undo.is_empty() && self.redo.is_empty()
    }

    /// Takes the pointer away, or puts `captured` back where it was. One step to undo.
    pub(crate) fn toggle_pointer(&mut self, captured: impl FnOnce() -> Result<Object, String>) {
        self.cancel();
        let old = self.document.clone();
        if self.pointer_shown() {
            self.document.objects.retain(|object| !is_pointer(object));
            self.selected = None;
        } else {
            let picture = self.picture;
            let crop = self.document.crop;
            let laid = captured().and_then(|object| {
                let visible = match crop {
                    Some(crop) => {
                        let mut moved = object.clone();
                        moved
                            .shape
                            .transform(|[x, y]| [x - crop.x as f32, y - crop.y as f32]);
                        within(&moved, [crop.width as f32, crop.height as f32])
                    }
                    None => true,
                };
                let size = picture.unwrap_or([f32::INFINITY; 2]);
                if visible && lay(&mut self.document, object, size) {
                    Ok(())
                } else {
                    Err("The pointer was outside this picture".into())
                }
            });
            match laid {
                Ok(()) => {
                    // The indices moved up by one. With Select in hand it can be dragged now.
                    self.selected = (self.tool == super::Tool::Select).then_some(0);
                }
                Err(reason) => {
                    self.error = Some(reason);
                    return;
                }
            }
        }
        self.record(old);
    }
}

#[cfg(test)]
mod tests {
    use mdcap_library::annotations::{Crop, pointer};
    use mdcap_model::geom::Pt;
    use mdshared_text::image::Image;

    use super::super::{Command, Tool};
    use super::*;

    fn captured(x: i32, y: i32) -> Result<Object, String> {
        let picture = Image::new(4, 6, [200, 0, 0, 255].repeat(24)).unwrap();
        pointer::object(&picture, Pt::new(x, y)).map_err(|error| error.to_string())
    }

    fn session() -> Session {
        let mut session = Session::new(Document::default());
        session.picture = Some([100., 80.]);
        session
    }

    #[test]
    fn the_pointer_is_shown_hidden_and_undone_like_any_mark() {
        let mut session = session();
        assert!(!session.pointer_shown() && !marked(&session.document));
        session.toggle_pointer(|| captured(10, 20));
        assert!(session.pointer_shown() && !marked(&session.document));
        assert_eq!(session.document.objects, [captured(10, 20).unwrap()]);
        session.toggle_pointer(|| panic!("hiding needs no picture"));
        assert!(!session.pointer_shown());
        session.command(Command::Undo);
        assert!(session.pointer_shown());
        session.command(Command::Undo);
        assert!(session.document.objects.is_empty());
    }

    #[test]
    fn the_shown_pointer_can_be_moved_and_deleted() {
        let mut session = session();
        session.toggle_pointer(|| captured(10, 20));
        // It is selected already, and its corner handle does not stretch it.
        session.press([14., 26.], 0.);
        session.moved([40., 60.], false);
        session.release();
        assert_eq!(session.document.objects, [captured(10, 20).unwrap()]);
        session.press([12., 22.], 0.);
        session.moved([17., 20.], false);
        session.release();
        assert_eq!(session.document.objects, [captured(15, 18).unwrap()]);
        session.command(Command::Delete);
        assert!(!session.pointer_shown());
        // Shown again, it is back where it was captured.
        session.toggle_pointer(|| captured(10, 20));
        assert_eq!(session.document.objects, [captured(10, 20).unwrap()]);
    }

    #[test]
    fn the_pointer_lies_under_the_other_marks_and_keeps_its_own_look() {
        let mut session = session();
        session.command(Command::Tool(Tool::Redact));
        session.press([5., 5.], 0.);
        session.moved([50., 50.], false);
        session.release();
        session.toggle_pointer(|| captured(10, 20));
        assert_eq!(session.document.objects.len(), 2);
        assert!(marked(&session.document));
        assert!(is_pointer(&session.document.objects[0]));
        // With a drawing tool in hand nothing is selected.
        assert_eq!(session.handle(), None);
        session.toggle_pointer(|| captured(10, 20));
        session.command(Command::Tool(Tool::Select));
        session.toggle_pointer(|| captured(10, 20));
        let before = session.document.clone();
        session.command(Command::Colour([1, 2, 3]));
        assert_eq!(session.document, before);
        assert!(session.option_groups().is_empty());
        assert_eq!(session.options_caption(), "Select");
    }

    #[test]
    fn a_pointer_outside_the_picture_or_its_crop_or_missing_says_so() {
        let mut session = session();
        for (x, y) in [(-4, 0), (0, -6), (100, 0), (0, 80)] {
            session.toggle_pointer(|| captured(x, y));
            assert!(!session.pointer_shown());
            let error = session.take_error().unwrap();
            assert!(error.contains("outside"), "{error}");
        }
        session.toggle_pointer(|| captured(-3, 79));
        assert!(session.pointer_shown());
        session.toggle_pointer(|| captured(0, 0));
        session.document.crop = Some(Crop {
            x: 20,
            y: 20,
            width: 30,
            height: 30,
        });
        assert!(marked(&session.document));
        session.toggle_pointer(|| captured(10, 20));
        assert!(session.take_error().unwrap().contains("outside"));
        session.toggle_pointer(|| captured(17, 20));
        assert!(session.pointer_shown());
        session.toggle_pointer(|| captured(0, 0));
        session.toggle_pointer(|| Err("No pointer was stored with this screenshot".into()));
        assert!(session.take_error().unwrap().starts_with("No pointer"));
    }
}
