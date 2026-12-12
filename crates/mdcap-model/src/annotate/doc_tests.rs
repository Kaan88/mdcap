use super::*;
use crate::annotate::object::{Boxed, Dash, Frame, Line};

fn line(x: f32) -> Shape {
    Shape::Line(Line {
        from: P::new(x, 0.0),
        to: P::new(x + 10.0, 0.0),
        colour: Colour::rgb(0xff0000),
        width: 2.0,
        dash: Dash::Solid,
    })
}

fn ids(doc: &Document) -> Vec<u32> {
    doc.objects().iter().map(|o| o.id.0).collect()
}

#[test]
fn every_change_undoes_and_redoes() {
    let mut d = Document::new();
    let a = d.add(line(0.0));
    let b = d.add(line(20.0));
    d.translate(&[a], 5.0, 5.0);
    d.recolour(&[b], Colour::rgb(0x00ff00));
    d.to_end(a, true);
    d.set_crop(Some(Rect::new(1, 2, 3, 4)));
    d.remove(&[a]);
    let end: Vec<Object> = d.objects().to_vec();
    let mut states = vec![end.clone()];
    while d.undo() {
        states.push(d.objects().to_vec());
    }
    assert_eq!(states.len(), 8);
    assert!(d.objects().is_empty());
    assert_eq!(d.crop(), None);
    while d.redo() {}
    assert_eq!(d.objects(), &end[..]);
    assert_eq!(d.crop(), Some(Rect::new(1, 2, 3, 4)));
    assert!(!d.can_redo());
}

#[test]
fn a_gesture_is_one_step_and_cancel_restores() {
    let mut d = Document::new();
    let a = d.add(line(0.0));
    let b = d.add(line(50.0));
    d.begin();
    for i in 1..=100 {
        d.translate(&[a, b], 1.0, 0.0);
        assert_eq!(i, i);
    }
    d.commit();
    let moved = d.objects().to_vec();
    assert!(d.undo());
    assert_eq!(d.objects()[0].shape, line(0.0));
    assert_eq!(d.objects()[1].shape, line(50.0));
    assert!(d.redo());
    assert_eq!(d.objects(), &moved[..]);
    // Cancel puts back every change of the gesture and records nothing.
    d.begin();
    d.translate(&[a], 9.0, 9.0);
    d.remove(&[b]);
    d.cancel();
    assert_eq!(d.objects(), &moved[..]);
    assert!(d.undo());
    assert!(d.undo());
    assert!(d.undo());
    assert!(!d.undo());
}

#[test]
fn a_shape_drawn_in_a_gesture_is_added_as_it_ends() {
    let mut d = Document::new();
    d.begin();
    let a = d.add(line(0.0));
    d.replace(a, line(5.0));
    d.replace(a, line(7.0));
    d.commit();
    assert!(d.undo());
    assert!(d.objects().is_empty());
    assert!(d.redo());
    assert_eq!(d.objects()[0].shape, line(7.0));
    assert!(!d.redo());
}

#[test]
fn a_drag_that_returns_to_its_start_leaves_no_step() {
    let mut d = Document::new();
    let a = d.add(line(0.0));
    d.begin();
    d.translate(&[a], 3.0, 0.0);
    d.translate(&[a], -3.0, 0.0);
    d.commit();
    assert!(d.undo());
    assert!(
        d.objects().is_empty(),
        "the undo took back the add, not an empty move"
    );
}

#[test]
fn undo_commits_an_open_gesture_first() {
    let mut d = Document::new();
    let a = d.add(line(0.0));
    d.begin();
    d.translate(&[a], 1.0, 0.0);
    assert!(d.can_undo());
    assert!(d.undo());
    assert!(!d.in_gesture());
    assert_eq!(d.objects()[0].shape, line(0.0));
}

#[test]
fn a_new_change_clears_redo_and_ids_are_not_reused() {
    let mut d = Document::new();
    let a = d.add(line(0.0));
    d.undo();
    assert!(d.can_redo());
    let b = d.add(line(1.0));
    assert!(!d.can_redo());
    assert_ne!(a, b);
    let loaded = Document::from_parts(d.objects().to_vec(), None);
    let mut loaded = loaded;
    assert!(!loaded.can_undo());
    let c = loaded.add(line(2.0));
    assert!(c.0 > b.0);
}

#[test]
fn removing_several_and_undoing_restores_their_order() {
    let mut d = Document::new();
    let xs: Vec<ObjId> = (0..5).map(|i| d.add(line(i as f32))).collect();
    d.remove(&[xs[1], xs[3], ObjId(99)]);
    assert_eq!(ids(&d), vec![1, 3, 5]);
    d.undo();
    assert_eq!(ids(&d), vec![1, 2, 3, 4, 5]);
    assert!(!d.remove(&[ObjId(99)]));
}

#[test]
fn duplicate_and_ordering() {
    let mut d = Document::new();
    let a = d.add(line(0.0));
    let b = d.add(line(30.0));
    let copies = d.duplicate(&[b, a]);
    assert_eq!(copies.len(), 2);
    assert_eq!(ids(&d), vec![1, 2, 3, 4]);
    assert_eq!(d.get(copies[0]).unwrap().shape, line(0.0).moved(12.0, 12.0));
    assert!(d.undo());
    assert_eq!(ids(&d), vec![1, 2]);
    d.redo();
    assert!(d.step_order(a, true));
    assert_eq!(ids(&d), vec![2, 1, 3, 4]);
    assert!(d.to_end(a, false));
    assert_eq!(ids(&d), vec![1, 2, 3, 4]);
    assert!(!d.to_end(a, false));
    assert!(!d.step_order(a, false));
    d.undo();
    assert_eq!(ids(&d), vec![2, 1, 3, 4]);
}

#[test]
fn hits_take_the_topmost_and_grips_the_selected() {
    let mut d = Document::new();
    let bottom = d.add(Shape::Rectangle(Boxed {
        frame: Frame::new(0.0, 0.0, 100.0, 100.0),
        outline: None,
        fill: Some(Colour::rgb(0)),
        width: 1.0,
        radius: 0.0,
        dash: Dash::Solid,
    }));
    let top = d.add(line(40.0));
    assert_eq!(d.hit(P::new(45.0, 0.0), 2.0), Some(top));
    assert_eq!(d.hit(P::new(45.0, 50.0), 2.0), Some(bottom));
    assert_eq!(d.hit(P::new(500.0, 50.0), 2.0), None);
    assert_eq!(
        d.grip(&[bottom], P::new(100.0, 100.0), 4.0),
        Some((bottom, Grip::Frame(crate::select::Handle::SE)))
    );
    assert_eq!(d.grip(&[top], P::new(100.0, 100.0), 4.0), None);
    assert!(d.drag_grip(top, Grip::To, P::new(80.0, 10.0)));
    assert_eq!(d.inside(Frame::new(-10.0, -10.0, 200.0, 200.0)).len(), 2);
    assert_eq!(d.inside(Frame::new(30.0, -10.0, 200.0, 50.0)), vec![top]);
}

#[test]
fn steps_count_up_and_the_crop_can_be_cleared() {
    let mut d = Document::new();
    assert_eq!(d.next_step_number(), 1);
    d.add(Shape::Step(Step {
        at: P::new(0.0, 0.0),
        number: 4,
        colour: Colour::rgb(0),
        radius: 10.0,
        pointer: None,
        note: String::new(),
        note_extent: (0.0, 0.0),
    }));
    assert_eq!(d.next_step_number(), 5);
    assert!(d.set_crop(Some(Rect::new(0, 0, 10, 10))));
    assert!(!d.set_crop(Some(Rect::new(0, 0, 10, 10))));
    assert!(d.set_crop(Some(Rect::new(0, 0, 0, 10))));
    assert_eq!(d.crop(), None);
    // Successive crops in one gesture are one step back to the first.
    d.begin();
    d.set_crop(Some(Rect::new(0, 0, 5, 5)));
    d.set_crop(Some(Rect::new(0, 0, 6, 6)));
    d.commit();
    d.undo();
    assert_eq!(d.crop(), None);
}

#[test]
fn revision_moves_with_every_change() {
    let mut d = Document::new();
    let r0 = d.revision();
    let a = d.add(line(0.0));
    let r1 = d.revision();
    assert!(r1 > r0);
    d.replace(a, line(0.0));
    assert_eq!(d.revision(), r1, "an unchanged replace is no change");
    d.undo();
    assert!(d.revision() > r1);
    assert!(d.is_empty());
    assert!(!d.has_redactions());
}

#[test]
fn history_is_bounded() {
    let mut d = Document::new();
    let a = d.add(line(0.0));
    for _ in 0..HISTORY + 20 {
        d.translate(&[a], 1.0, 0.0);
    }
    let mut n = 0;
    while d.undo() {
        n += 1;
    }
    assert_eq!(n, HISTORY);
    assert_eq!(
        d.objects().len(),
        1,
        "the add fell off the history; the line stays"
    );
}
