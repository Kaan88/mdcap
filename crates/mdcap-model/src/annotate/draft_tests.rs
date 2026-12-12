use super::*;
use crate::annotate::object::Redaction;

fn draw(tool: Tool, from: P, to: P, shift: bool) -> Outcome {
    let mut d = Draft::start(tool, &Options::default(), from, 7);
    d.drag_to(P::new((from.x + to.x) / 2.0, (from.y + to.y) / 2.0), shift);
    d.drag_to(to, shift);
    d.finish()
}

#[test]
fn a_click_draws_nothing_with_drag_tools() {
    for tool in [
        Tool::Arrow,
        Tool::Line,
        Tool::Rectangle,
        Tool::Ellipse,
        Tool::Pen,
        Tool::Highlighter,
        Tool::Redact,
        Tool::Spotlight,
        Tool::Magnifier,
        Tool::Measure,
        Tool::Crop,
    ] {
        let d = Draft::start(tool, &Options::default(), P::new(5.0, 5.0), 1);
        assert_eq!(d.preview(), None, "{tool:?}");
        assert_eq!(d.finish(), Outcome::Nothing, "{tool:?}");
    }
}

#[test]
fn click_tools_place_at_the_press() {
    let at = P::new(40.0, 120.0);
    let Outcome::Shape(Shape::Text(t)) = draw(Tool::Text, at, at, false) else {
        panic!()
    };
    assert_eq!((t.at, t.text.as_str()), (at, ""));
    let Outcome::Shape(Shape::Step(s)) = draw(Tool::Step, at, at, false) else {
        panic!()
    };
    assert_eq!((s.at, s.number, s.pointer), (at, 7, None));
    let Outcome::Shape(Shape::Step(s)) = draw(Tool::Step, at, P::new(90.0, 160.0), false) else {
        panic!()
    };
    assert_eq!(s.pointer, Some(P::new(90.0, 160.0)));
    let Outcome::Shape(Shape::Callout(c)) = draw(Tool::Callout, at, at, false) else {
        panic!()
    };
    assert_eq!(c.tip, at);
    assert!(c.frame.y + c.frame.h < at.y);
    assert_eq!(draw(Tool::Picker, at, at, false), Outcome::Pick(at));
}

#[test]
fn shift_snaps_lines_to_fifteen_degrees_and_boxes_to_squares() {
    let Outcome::Shape(Shape::Line(l)) =
        draw(Tool::Line, P::new(0.0, 0.0), P::new(100.0, 8.0), true)
    else {
        panic!()
    };
    assert!(l.to.y.abs() < 1e-3);
    assert!((l.to.x - 100.0f32.hypot(8.0)).abs() < 1e-3);
    let Outcome::Shape(Shape::Arrow(a)) =
        draw(Tool::Arrow, P::new(0.0, 0.0), P::new(50.0, 47.0), true)
    else {
        panic!()
    };
    assert!((a.to.x - a.to.y).abs() < 1e-3);
    let Outcome::Shape(Shape::Rectangle(r)) = draw(
        Tool::Rectangle,
        P::new(10.0, 10.0),
        P::new(-30.0, 25.0),
        true,
    ) else {
        panic!()
    };
    assert_eq!(r.frame, Frame::new(-30.0, 10.0, 40.0, 40.0));
    let Outcome::Shape(Shape::Redact(x)) =
        draw(Tool::Redact, P::new(0.0, 0.0), P::new(30.0, 20.0), false)
    else {
        panic!()
    };
    assert_eq!(
        (x.frame, x.style),
        (Frame::new(0.0, 0.0, 30.0, 20.0), Redaction::Solid)
    );
}

#[test]
fn pen_strokes_are_smoothed_when_finished_and_shift_straightens_the_highlighter() {
    let mut d = Draft::start(Tool::Pen, &Options::default(), P::new(0.0, 0.0), 1);
    for i in 1..=100 {
        d.drag_to(P::new(i as f32, if i % 2 == 0 { 0.0 } else { 0.4 }), false);
    }
    let Some(Shape::Pen(raw)) = d.preview() else {
        panic!()
    };
    assert_eq!(raw.points.len(), 101);
    let Outcome::Shape(Shape::Pen(done)) = d.finish() else {
        panic!()
    };
    assert!(done.points.len() < 10);
    let mut h = Draft::start(Tool::Highlighter, &Options::default(), P::new(0.0, 0.0), 1);
    h.drag_to(P::new(30.0, 40.0), false);
    h.drag_to(P::new(100.0, 4.0), true);
    let Outcome::Shape(Shape::Highlighter(s)) = h.finish() else {
        panic!()
    };
    assert_eq!(s.points.len(), 2);
    assert!(s.points[1].y.abs() < 1e-3);
}

#[test]
fn magnifier_and_measure_and_crop() {
    let Outcome::Shape(Shape::Magnifier(m)) = draw(
        Tool::Magnifier,
        P::new(10.0, 10.0),
        P::new(30.0, 20.0),
        false,
    ) else {
        panic!()
    };
    assert_eq!(m.source, Frame::new(10.0, 10.0, 20.0, 10.0));
    assert!(crate::annotate::object::magnified(&m).x > m.source.right());
    let Outcome::Shape(Shape::Measure(Measure::Distance { to, .. })) =
        draw(Tool::Measure, P::new(0.0, 0.0), P::new(30.0, 40.0), false)
    else {
        panic!()
    };
    assert_eq!(to, P::new(30.0, 40.0));
    let mut options = Options::default();
    options.measure.area = true;
    let mut d = Draft::start(Tool::Measure, &options, P::new(0.0, 0.0), 1);
    d.drag_to(P::new(30.0, 40.0), false);
    assert!(matches!(
        d.finish(),
        Outcome::Shape(Shape::Measure(Measure::Area { .. }))
    ));
    assert_eq!(
        draw(Tool::Crop, P::new(1.5, 2.5), P::new(10.2, 9.0), false),
        Outcome::Crop(Rect::new(1, 2, 10, 7))
    );
}

#[test]
fn curved_arrows_start_bent() {
    let mut options = Options::default();
    options.arrow.curved = true;
    let mut d = Draft::start(Tool::Arrow, &options, P::new(0.0, 0.0), 1);
    d.drag_to(P::new(100.0, 0.0), false);
    let Outcome::Shape(Shape::Arrow(a)) = d.finish() else {
        panic!()
    };
    assert!((a.bend - 20.0).abs() < 1e-3);
}

#[test]
fn snap_angle_keeps_length() {
    let p = snap_angle(P::new(0.0, 0.0), P::new(3.0, 4.0));
    assert!((p.x.hypot(p.y) - 5.0).abs() < 1e-4);
    let deg = p.y.atan2(p.x).to_degrees();
    assert!((deg - 60.0).abs() < 1e-3, "{deg}");
    assert_eq!(
        snap_angle(P::new(1.0, 1.0), P::new(1.0, 1.0)),
        P::new(1.0, 1.0)
    );
}
