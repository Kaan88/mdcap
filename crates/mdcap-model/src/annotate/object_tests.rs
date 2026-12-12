use super::*;

fn arrow(bend: f32) -> Shape {
    Shape::Arrow(Arrow {
        from: P::new(10.0, 10.0),
        to: P::new(110.0, 10.0),
        bend,
        colour: Colour::rgb(0xff0000),
        width: 4.0,
        head: Head::Filled,
        shadow: false,
    })
}

fn rect(fill: bool) -> Shape {
    Shape::Rectangle(Boxed {
        frame: Frame::new(10.0, 20.0, 100.0, 50.0),
        outline: Some(Colour::rgb(0x00ff00)),
        fill: fill.then_some(Colour::rgb(0x0000ff).with_alpha(80)),
        width: 4.0,
        radius: 0.0,
        dash: Dash::Solid,
    })
}

#[test]
fn colours_read_and_write_both_forms() {
    let c = Colour::parse("#E5484D").unwrap();
    assert_eq!(c, Colour::rgb(0xe5484d));
    assert_eq!(c.to_hex(), "#e5484d");
    let a = Colour::parse("#01020380").unwrap();
    assert_eq!(
        a,
        Colour {
            r: 1,
            g: 2,
            b: 3,
            a: 0x80
        }
    );
    assert_eq!(a.to_hex(), "#01020380");
    for bad in ["e5484d", "#e5484", "#e5484dz0", "#+1+2+3", ""] {
        assert_eq!(Colour::parse(bad), None, "{bad}");
    }
}

#[test]
fn frames_normalise_cover_and_stretch() {
    let f = Frame::from_points(P::new(10.5, 20.0), P::new(2.0, 4.2));
    assert_eq!(f, Frame::new(2.0, 4.2, 8.5, 15.8));
    assert_eq!(f.cover(), Rect::new(2, 4, 9, 16));
    let to = Frame::new(0.0, 0.0, 17.0, 31.6);
    assert_eq!(f.map(P::new(2.0, 4.2), to), P::new(0.0, 0.0));
    let far = f.map(P::new(10.5, 20.0), to);
    assert!((far.x - 17.0).abs() < 1e-4 && (far.y - 31.6).abs() < 1e-4);
    // Dragging a corner past the opposite one flips the frame.
    let g = Frame::new(0.0, 0.0, 10.0, 10.0).drag_handle(Handle::SE, P::new(-5.0, -2.0));
    assert_eq!(g, Frame::new(-5.0, -2.0, 5.0, 2.0));
    let side = Frame::new(0.0, 0.0, 10.0, 10.0).drag_handle(Handle::E, P::new(30.0, 99.0));
    assert_eq!(side, Frame::new(0.0, 0.0, 30.0, 10.0));
}

#[test]
fn lines_are_hit_near_the_line_and_boxes_by_fill() {
    let a = arrow(0.0);
    assert!(a.hit(P::new(60.0, 13.0), 2.0));
    assert!(!a.hit(P::new(60.0, 20.0), 2.0));
    let hollow = rect(false);
    assert!(hollow.hit(P::new(10.0, 40.0), 1.0));
    assert!(!hollow.hit(P::new(60.0, 45.0), 1.0));
    assert!(rect(true).hit(P::new(60.0, 45.0), 1.0));
    let e = Shape::Ellipse(Boxed {
        frame: Frame::new(0.0, 0.0, 100.0, 50.0),
        outline: Some(Colour::rgb(0)),
        fill: None,
        width: 2.0,
        radius: 0.0,
        dash: Dash::Solid,
    });
    assert!(e.hit(P::new(100.0, 25.0), 1.0));
    assert!(e.hit(P::new(50.0, 0.5), 1.0));
    assert!(!e.hit(P::new(50.0, 25.0), 1.0));
    assert!(!e.hit(P::new(2.0, 2.0), 1.0));
}

#[test]
fn a_spotlight_is_hit_on_its_edge_only() {
    let s = Shape::Spotlight(Spotlight {
        frame: Frame::new(0.0, 0.0, 100.0, 100.0),
        oval: false,
        dim: 120,
    });
    assert!(s.hit(P::new(0.0, 50.0), 1.0));
    assert!(!s.hit(P::new(50.0, 50.0), 1.0));
}

#[test]
fn a_bent_arrow_passes_through_its_middle_handle() {
    let a = arrow(0.0);
    let bent = a.drag_grip(Grip::Bend, P::new(60.0, -20.0));
    let Shape::Arrow(b) = &bent else { panic!() };
    // The direction is to the right, so its left on screen is up: a positive bend.
    assert!((b.bend - 30.0).abs() < 1e-4, "{}", b.bend);
    let mid = arrow_middle(b);
    assert!((mid.x - 60.0).abs() < 1e-3 && (mid.y + 20.0).abs() < 1e-3);
    let pts = arrow_points(b, 2);
    assert!((pts[1].x - 60.0).abs() < 1e-3 && (pts[1].y + 20.0).abs() < 1e-3);
    assert!(bent.hit(P::new(60.0, -20.0), 1.0));
    assert!(!bent.hit(P::new(60.0, 10.0), 1.0));
    // A handle dragged to within two pixels of the line straightens it.
    let straight = bent.drag_grip(Grip::Bend, P::new(60.0, 11.0));
    assert_eq!(straight, a);
    let (dx, dy) = arrow_direction(b);
    assert!(
        dx > 0.0 && dy > 0.0,
        "the head points down-right at the end: {dx} {dy}"
    );
}

#[test]
fn grips_are_found_and_dragged() {
    let r = rect(false);
    assert_eq!(r.grips().len(), 8);
    assert_eq!(
        r.grip_at(P::new(111.0, 71.0), 4.0),
        Some(Grip::Frame(Handle::SE))
    );
    assert_eq!(r.grip_at(P::new(60.0, 45.0), 4.0), None);
    let Shape::Rectangle(b) = r.drag_grip(Grip::Frame(Handle::SE), P::new(210.0, 120.0)) else {
        panic!()
    };
    assert_eq!(b.frame, Frame::new(10.0, 20.0, 200.0, 100.0));
    // A grip the shape lacks does nothing.
    assert_eq!(r.drag_grip(Grip::Bend, P::new(0.0, 0.0)), r);
}

#[test]
fn stretching_a_stroke_maps_every_point() {
    let s = Shape::Pen(Stroke {
        points: vec![P::new(0.0, 0.0), P::new(10.0, 5.0), P::new(20.0, 10.0)],
        colour: Colour::rgb(0),
        width: 2.0,
    });
    let Shape::Pen(st) = s.drag_grip(Grip::Frame(Handle::SE), P::new(40.0, 20.0)) else {
        panic!()
    };
    assert_eq!(
        st.points,
        vec![P::new(0.0, 0.0), P::new(20.0, 10.0), P::new(40.0, 20.0)]
    );
}

#[test]
fn moving_moves_every_part_and_clamps_at_the_limit() {
    let m = Shape::Magnifier(Magnifier {
        source: Frame::new(0.0, 0.0, 10.0, 10.0),
        at: P::new(50.0, 5.0),
        zoom: 3.0,
        round: false,
        colour: Colour::rgb(0xffffff),
    });
    let Shape::Magnifier(moved) = m.moved(5.0, -5.0) else {
        panic!()
    };
    assert_eq!(moved.source, Frame::new(5.0, -5.0, 10.0, 10.0));
    assert_eq!(moved.at, P::new(55.0, 0.0));
    assert_eq!(magnified(&moved), Frame::new(40.0, -15.0, 30.0, 30.0));
    let Shape::Arrow(far) = arrow(0.0).moved(LIMIT * 3.0, f32::NAN) else {
        panic!()
    };
    assert_eq!(far.to.x, LIMIT);
    assert_eq!(far.to.y, 0.0);
}

#[test]
fn recolouring_keeps_missing_parts_missing_and_fill_opacity() {
    let red = Colour::rgb(0xff0000);
    let Shape::Rectangle(b) = rect(true).recoloured(red) else {
        panic!()
    };
    assert_eq!(b.outline, Some(red));
    assert_eq!(b.fill, Some(red.with_alpha(80)));
    let hollow = Shape::Ellipse(Boxed {
        frame: Frame::new(0.0, 0.0, 1.0, 1.0),
        outline: None,
        fill: Some(Colour::rgb(0).with_alpha(10)),
        width: 1.0,
        radius: 0.0,
        dash: Dash::Solid,
    });
    let Shape::Ellipse(e) = hollow.recoloured(red) else {
        panic!()
    };
    assert_eq!((e.outline, e.fill), (None, Some(red.with_alpha(10))));
    assert_eq!(hollow.recoloured(red).colour(), Some(red.with_alpha(10)));
    let sp = Shape::Spotlight(Spotlight {
        frame: Frame::default(),
        oval: true,
        dim: 1,
    });
    assert_eq!(sp.recoloured(red), sp);
    assert_eq!(sp.colour(), None);
}

#[test]
fn text_and_step_notes_use_their_measured_extent() {
    let t = Shape::Text(Text {
        at: P::new(10.0, 10.0),
        text: "Hello".into(),
        colour: Colour::rgb(0),
        size: 20.0,
        face: Face::Sans,
        plate: Plate::None,
        extent: (50.0, 26.0),
    });
    assert_eq!(t.bounds(), Frame::new(10.0, 10.0, 50.0, 26.0));
    assert!(t.hit(P::new(55.0, 30.0), 0.0));
    assert!(!t.hit(P::new(65.0, 30.0), 0.0));
    let s = Step {
        at: P::new(100.0, 100.0),
        number: 3,
        colour: Colour::rgb(0),
        radius: 10.0,
        pointer: Some(P::new(160.0, 160.0)),
        note: "Open".into(),
        note_extent: (40.0, 20.0),
    };
    let note = step_note_frame(&s).unwrap();
    assert!(note.x >= 110.0 && note.y < 100.0 && note.bottom() > 100.0);
    let shape = Shape::Step(s);
    assert!(shape.hit(P::new(130.0, 100.0), 0.0));
    assert!(shape.hit(P::new(140.0, 140.0), 0.0));
    assert!(shape.bounds().contains(P::new(160.0, 160.0)));
    assert_eq!(shape.grips(), vec![(Grip::Tip, P::new(160.0, 160.0))]);
}

#[test]
fn sanity_refuses_bad_values() {
    assert!(arrow(0.0).is_sane());
    let Shape::Arrow(mut a) = arrow(0.0) else {
        panic!()
    };
    a.width = 0.0;
    assert!(!Shape::Arrow(a.clone()).is_sane());
    a.width = 2.0;
    a.to.x = f32::INFINITY;
    assert!(!Shape::Arrow(a).is_sane());
    let empty = Shape::Pen(Stroke {
        points: vec![],
        colour: Colour::rgb(0),
        width: 1.0,
    });
    assert!(!empty.is_sane());
    let r = Shape::Redact(Redact {
        frame: Frame::new(0.0, 0.0, 1.0, 1.0),
        style: Redaction::Blur,
        strength: 11,
        colour: Colour::rgb(0),
    });
    assert!(!r.is_sane());
}
