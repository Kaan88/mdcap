use super::*;
use crate::annotate::object::{Dash, Face, Head, Plate, Redaction};

fn every_kind() -> Document {
    let red = Colour::rgb(0xe5484d);
    let mut d = Document::new();
    d.add(Shape::Arrow(Arrow {
        from: P::new(10.0, 20.0),
        to: P::new(120.25, 80.0),
        bend: -3.5,
        colour: red,
        width: 4.0,
        head: Head::Open,
        shadow: true,
    }));
    d.add(Shape::Line(Line {
        from: P::new(-1.0, 0.1),
        to: P::new(1e5, 3.0),
        colour: red.with_alpha(7),
        width: 0.75,
        dash: Dash::Dotted,
    }));
    d.add(Shape::Rectangle(Boxed {
        frame: Frame::new(0.0, 0.0, 10.0, 10.0),
        outline: None,
        fill: Some(red),
        width: 2.0,
        radius: 3.0,
        dash: Dash::Dashed,
    }));
    d.add(Shape::Ellipse(Boxed {
        frame: Frame::new(1.0, 2.0, 3.0, 4.0),
        outline: Some(red),
        fill: None,
        width: 2.0,
        radius: 0.0,
        dash: Dash::Solid,
    }));
    d.add(Shape::Pen(Stroke {
        points: vec![P::new(0.1, 0.2), P::new(1.0 / 3.0, 7.0)],
        colour: red,
        width: 3.0,
    }));
    d.add(Shape::Highlighter(Stroke {
        points: vec![P::new(5.0, 5.0)],
        colour: Colour::rgb(0xffe14d),
        width: 18.0,
    }));
    d.add(Shape::Text(Text {
        at: P::new(4.0, 4.0),
        text: "Tab\there, two\nlines \\ and spaces ".into(),
        colour: red,
        size: 20.0,
        face: Face::Mono,
        plate: Plate::Outline(Colour::rgb(0xffffff)),
        extent: (86.5, 52.0),
    }));
    d.add(Shape::Step(Step {
        at: P::new(50.0, 50.0),
        number: 12,
        colour: red,
        radius: 14.0,
        pointer: Some(P::new(70.0, 90.0)),
        note: "Click here".into(),
        note_extent: (60.0, 18.0),
    }));
    d.add(Shape::Step(Step {
        at: P::new(5.0, 5.0),
        number: 1,
        colour: red,
        radius: 14.0,
        pointer: None,
        note: String::new(),
        note_extent: (0.0, 0.0),
    }));
    d.add(Shape::Callout(Callout {
        frame: Frame::new(100.0, 10.0, 200.0, 64.0),
        tip: P::new(80.0, 100.0),
        text: "ünïcode ✓".into(),
        fill: Colour::rgb(0xffffff),
        colour: Colour::rgb(0x1c2024),
        size: 16.0,
    }));
    d.add(Shape::Redact(Redact {
        frame: Frame::new(1.0, 1.0, 50.0, 12.0),
        style: Redaction::Pixelate,
        strength: 3,
        colour: Colour::rgb(0),
    }));
    d.add(Shape::Spotlight(Spotlight {
        frame: Frame::new(1.0, 1.0, 50.0, 12.0),
        oval: true,
        dim: 120,
    }));
    d.add(Shape::Magnifier(Magnifier {
        source: Frame::new(1.0, 1.0, 5.0, 5.0),
        at: P::new(40.0, 40.0),
        zoom: 2.5,
        round: true,
        colour: Colour::rgb(0xffffff),
    }));
    d.add(Shape::Measure(Measure::Distance {
        from: P::new(0.0, 0.0),
        to: P::new(3.0, 4.0),
        colour: red,
    }));
    d.add(Shape::Measure(Measure::Area {
        frame: Frame::new(0.0, 0.0, 3.0, 4.0),
        colour: red,
    }));
    d.set_crop(Some(Rect::new(-5, 6, 700, 80)));
    d
}

#[test]
fn every_kind_round_trips_exactly() {
    let d = every_kind();
    let text = encode(&d, &[]);
    assert!(text.starts_with("#mdcap-objects\t1\ncrop\t-5\t6\t700\t80\n"));
    assert_eq!(text.lines().count(), 2 + d.objects().len());
    let back = decode(&text).unwrap();
    assert_eq!(back.damaged, 0);
    assert!(back.unknown.is_empty());
    assert_eq!(back.objects, d.objects());
    assert_eq!(back.crop, d.crop());
    assert_eq!(encode(&back.document(), &back.unknown), text);
}

#[test]
fn text_values_are_one_word() {
    let d = every_kind();
    let text = encode(&d, &[]);
    let line = text.lines().find(|l| l.starts_with("text\t")).unwrap();
    assert!(line.contains("text=Tab\\there,\\stwo\\nlines\\s\\\\\\sand\\sspaces\\s"));
    assert_eq!(unescape("a\\qb"), None);
    assert_eq!(unescape("trailing\\"), None);
}

#[test]
fn newer_fields_and_kinds_are_kept_and_written_back() {
    let text = "#mdcap-objects\t1\n\
                line\t3\tfrom=0,0\tto=5,5\tcolour=#ff0000\twidth=2\tdash=solid\tglow=3\n\
                sticker\t9\tat=1,1\temoji=1f600\n";
    let l = decode(text).unwrap();
    assert_eq!(l.damaged, 0);
    assert_eq!(l.objects.len(), 1);
    assert_eq!(l.objects[0].extra, vec![String::from("glow=3")]);
    assert_eq!(
        l.unknown,
        vec![String::from("sticker\t9\tat=1,1\temoji=1f600")]
    );
    assert_eq!(encode(&l.document(), &l.unknown), text);
}

#[test]
fn damaged_lines_are_counted_and_left_out() {
    let good = "line\t1\tfrom=0,0\tto=5,5\tcolour=#ff0000\twidth=2\tdash=solid";
    let bad = [
        "line\t0\tfrom=0,0\tto=5,5\tcolour=#ff0000\twidth=2\tdash=solid",
        "line\tx\tfrom=0,0\tto=5,5\tcolour=#ff0000\twidth=2\tdash=solid",
        "line\t2\tfrom=0,0\tto=5,5\tcolour=#ff0000\twidth=2",
        "line\t2\tfrom=0,0\tto=5,5\tcolour=#ff0000\twidth=0\tdash=solid",
        "line\t2\tfrom=0,0\tto=inf,5\tcolour=#ff0000\twidth=2\tdash=solid",
        "line\t2\tfrom=0,0\tto=5,5\tcolour=red\twidth=2\tdash=solid",
        "line\t2\tfrom=0,0\tfrom=1,1\tto=5,5\tcolour=#ff0000\twidth=2\tdash=solid",
        "line\t2\tfrom=0,0\tto=5,5\tcolour=#ff0000\twidth=2\tdash=solid\tnoequals",
        "text\t2\tat=0,0\tcolour=#000000\tsize=9\tface=sans\tplate=none\textent=1,1\ttext=a\\z",
        "redact\t2\tframe=0,0,-1,1\tstyle=solid\tstrength=3\tcolour=#000000",
        "measure\t2\tframe=0,0,1,1\tfrom=0,0\tto=1,1\tcolour=#000000",
        good, // the same id again
        "crop\t1\t2\t0\t4",
        "#comment",
    ];
    let mut text = format!("#mdcap-objects\t1\n{good}\n");
    for b in bad {
        text.push_str(b);
        text.push('\n');
    }
    let l = decode(&text).unwrap();
    assert_eq!(l.objects.len(), 1);
    assert_eq!(l.damaged, bad.len());
}

#[test]
fn whole_files_are_refused_when_foreign_or_newer() {
    assert_eq!(decode("").unwrap_err(), FileError::NotObjects);
    assert_eq!(
        decode("#mdcap-journal\t1\n").unwrap_err(),
        FileError::NotObjects
    );
    assert_eq!(
        decode("#mdcap-objects\tx\n").unwrap_err(),
        FileError::NotObjects
    );
    assert_eq!(
        decode("#mdcap-objects\t2\n").unwrap_err(),
        FileError::Newer(2)
    );
    let empty = decode("#mdcap-objects\t1\n").unwrap();
    assert!(empty.objects.is_empty() && empty.crop.is_none());
    assert_eq!(encode(&Document::new(), &[]), "#mdcap-objects\t1\n");
}

#[test]
fn a_second_crop_is_damage() {
    let l = decode("#mdcap-objects\t1\ncrop\t0\t0\t1\t1\ncrop\t0\t0\t2\t2\n").unwrap();
    assert_eq!(l.crop, Some(Rect::new(0, 0, 1, 1)));
    assert_eq!(l.damaged, 1);
}
