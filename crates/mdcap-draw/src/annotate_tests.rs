use super::*;
use mdcap_model::annotate::doc::Document;

const W: u32 = 160;
const H: u32 = 120;

/// A picture with fine detail everywhere: no two neighbours alike.
fn detailed() -> Image {
    let mut rgba = Vec::new();
    for y in 0..H {
        for x in 0..W {
            let v = ((x * 37 + y * 91) ^ (x * y)) as u8;
            rgba.extend_from_slice(&[v, v.wrapping_mul(3), v.wrapping_add(80), 255]);
        }
    }
    Image::new(W, H, rgba).unwrap()
}

fn plain(rgb: [u8; 3]) -> Image {
    let px = [rgb[0], rgb[1], rgb[2], 255];
    Image::new(W, H, px.repeat((W * H) as usize)).unwrap()
}

fn px(img: &Image, x: u32, y: u32) -> [u8; 4] {
    img.pixel(x, y).unwrap()
}

fn flatten(picture: &Image, shapes: Vec<Shape>) -> Image {
    let mut doc = Document::new();
    for s in shapes {
        doc.add(s);
    }
    Annotator::new()
        .flatten(picture, doc.objects(), None)
        .unwrap()
}

fn redact(frame: Frame, style: Redaction, strength: u8) -> Shape {
    Shape::Redact(Redact {
        frame,
        style,
        strength,
        colour: Colour::rgb(0x102030),
    })
}

fn rect_is(img: &Image, area: Rect, mut f: impl FnMut(u32, u32, [u8; 4]) -> bool) -> bool {
    (area.y..area.bottom())
        .all(|y| (area.x..area.right()).all(|x| f(x as u32, y as u32, px(img, x as u32, y as u32))))
}

fn outside_unchanged(before: &Image, after: &Image, inside: Rect) -> bool {
    rect_is(after, Rect::new(0, 0, W as i32, H as i32), |x, y, p| {
        inside.contains(mdcap_model::geom::Pt::new(x as i32, y as i32)) || p == px(before, x, y)
    })
}

#[test]
fn nothing_drawn_leaves_the_picture_as_it_was() {
    let pic = detailed();
    assert_eq!(flatten(&pic, vec![]).rgba, pic.rgba);
    let cut = Annotator::new()
        .flatten(&pic, &[], Some(Rect::new(150, 100, 40, 40)))
        .unwrap();
    assert_eq!((cut.width, cut.height), (10, 20));
    assert_eq!(px(&cut, 3, 4), px(&pic, 153, 104));
    assert!(
        Annotator::new()
            .flatten(&pic, &[], Some(Rect::new(500, 0, 4, 4)))
            .is_none()
    );
}

#[test]
fn see_through_pixels_survive_the_round_trip() {
    let pic = Image::new(2, 1, vec![200, 100, 50, 128, 0, 0, 0, 0]).unwrap();
    let out = Annotator::new().flatten(&pic, &[], None).unwrap();
    assert_eq!(out.rgba[3], 128);
    for (a, b) in out.rgba[..3].iter().zip(&pic.rgba[..3]) {
        assert!(a.abs_diff(*b) <= 2, "{a} {b}");
    }
    assert_eq!(&out.rgba[4..], &[0, 0, 0, 0]);
}

#[test]
fn a_solid_redaction_covers_exactly_its_frame() {
    let pic = detailed();
    let area = Rect::new(20, 30, 50, 12);
    let out = flatten(
        &pic,
        vec![redact(Frame::from_rect(area), Redaction::Solid, 6)],
    );
    assert!(rect_is(&out, area, |_, _, p| p == [0x10, 0x20, 0x30, 255]));
    assert!(outside_unchanged(&pic, &out, area));
}

/// Two pictures that differ only in detail finer than a block must redact the same.
fn same_block_means(style: Redaction) {
    let strength = 1;
    let side = block_side(strength) as i32;
    let area = Rect::new(10, 10, side * 3, side * 2);
    let a = plain([90, 90, 90]);
    let mut b = a.clone();
    // Swap light and dark in pairs inside each block: the block averages stay.
    for y in area.y..area.bottom() {
        for x in (area.x..area.right()).step_by(2) {
            let i = ((y as u32 * W + x as u32) * 4) as usize;
            b.rgba[i..i + 3].copy_from_slice(&[0, 0, 0]);
            b.rgba[i + 4..i + 7].copy_from_slice(&[180, 180, 180]);
        }
    }
    let frame = Frame::from_rect(area);
    let ra = flatten(&a, vec![redact(frame, style, strength)]);
    let rb = flatten(&b, vec![redact(frame, style, strength)]);
    assert!(rect_is(&rb, area, |x, y, p| {
        let q = px(&ra, x, y);
        p.iter().zip(q).all(|(u, v)| u.abs_diff(v) <= 1)
    }));
    assert!(outside_unchanged(&b, &rb, area));
}

#[test]
fn pixelate_keeps_only_block_averages() {
    same_block_means(Redaction::Pixelate);
    let pic = detailed();
    let side = block_side(4) as i32;
    let area = Rect::new(5, 5, side * 4 + 3, side * 2);
    let out = flatten(
        &pic,
        vec![redact(Frame::from_rect(area), Redaction::Pixelate, 4)],
    );
    // Every block is one colour, and the last one is cut by the frame.
    for by in 0..2 {
        for bx in 0..5 {
            let x0 = area.x + bx * side;
            let block = Rect::new(x0, area.y + by * side, side.min(area.right() - x0), side);
            let first = px(&out, block.x as u32, block.y as u32);
            assert!(rect_is(&out, block, |_, _, p| p == first), "{bx},{by}");
        }
    }
    assert!(outside_unchanged(&pic, &out, area));
}

#[test]
fn blur_keeps_only_block_averages_and_changes_every_detail() {
    same_block_means(Redaction::Blur);
    let pic = detailed();
    let area = Rect::new(30, 20, 80, 60);
    let out = flatten(
        &pic,
        vec![redact(Frame::from_rect(area), Redaction::Blur, 10)],
    );
    // Smooth: neighbours differ little.
    assert!(rect_is(&out, Rect::new(31, 21, 78, 58), |x, y, p| {
        let q = px(&out, x - 1, y - 1);
        p.iter().zip(q).all(|(a, b)| a.abs_diff(b) <= 24)
    }));
    assert!(outside_unchanged(&pic, &out, area));
}

#[test]
fn redactions_partly_outside_or_on_a_zoomed_view_stay_inside_the_bitmap() {
    let pic = detailed();
    for style in [Redaction::Solid, Redaction::Pixelate, Redaction::Blur] {
        let area = Rect::new(-30, 100, 60, 60);
        let out = flatten(&pic, vec![redact(Frame::from_rect(area), style, 3)]);
        assert!(outside_unchanged(&pic, &out, area));
        let mut bmp = to_bitmap(&pic);
        Annotator::new().paint(
            &mut bmp,
            View::new(P::new(50.0, 40.0), 3.5),
            &[&redact(Frame::new(40.0, 30.0, 500.0, 9.5), style, 10)],
        );
    }
}

#[test]
fn the_highlighter_multiplies() {
    let mut pic = plain([255, 255, 255]);
    for x in 0..W {
        let i = ((60 * W + x) * 4) as usize;
        pic.rgba[i..i + 3].copy_from_slice(&[0, 0, 0]);
    }
    let stroke = Shape::Highlighter(Stroke {
        points: vec![P::new(10.0, 60.0), P::new(150.0, 60.0)],
        colour: Colour::rgb(0xffe14d),
        width: 18.0,
    });
    let out = flatten(&pic, vec![stroke.clone()]);
    assert_eq!(px(&out, 80, 55), [0xff, 0xe1, 0x4d, 255]);
    assert_eq!(
        px(&out, 80, 60),
        [0, 0, 0, 255],
        "the text under it stays black"
    );
    assert_eq!(px(&out, 80, 20), [255; 4]);
    // Twice over itself darkens, as ink does; one stroke never darkens its own overlap.
    let back = Shape::Highlighter(Stroke {
        points: vec![P::new(10.0, 55.0), P::new(150.0, 55.0), P::new(10.0, 56.0)],
        colour: Colour::rgb(0xffe14d),
        width: 18.0,
    });
    let again = flatten(&pic, vec![back]);
    assert_eq!(px(&again, 80, 55), [0xff, 0xe1, 0x4d, 255]);
}

#[test]
fn a_spotlight_dims_everything_but_its_frame() {
    let pic = plain([200, 200, 200]);
    for oval in [false, true] {
        let out = flatten(
            &pic,
            vec![Shape::Spotlight(Spotlight {
                frame: Frame::new(40.0, 30.0, 60.0, 40.0),
                oval,
                dim: 128,
            })],
        );
        assert_eq!(px(&out, 70, 50), [200, 200, 200, 255]);
        for (x, y) in [(0, 0), (159, 119), (20, 50), (70, 100)] {
            let p = px(&out, x, y);
            assert!((95..=105).contains(&p[0]), "{x},{y}: {p:?}");
        }
    }
}

#[test]
fn a_magnifier_copies_whole_pixels_enlarged() {
    let pic = detailed();
    let m = Magnifier {
        source: Frame::new(10.0, 10.0, 8.0, 8.0),
        at: P::new(100.0, 60.0),
        zoom: 4.0,
        round: false,
        colour: Colour::rgb(0xffffff),
    };
    let out = flatten(&pic, vec![Shape::Magnifier(m.clone())]);
    let copy = magnified(&m);
    assert_eq!(copy, Frame::new(84.0, 44.0, 32.0, 32.0));
    // Inside the border, each source pixel is a 4 by 4 square.
    for (sx, sy) in [(12, 12), (13, 15), (15, 13)] {
        let want = px(&pic, sx, sy);
        for dy in 0..4 {
            for dx in 0..4 {
                let (x, y) = (84 + (sx - 10) * 4 + dx, 44 + (sy - 10) * 4 + dy);
                assert_eq!(px(&out, x, y), want, "{sx},{sy} at {x},{y}");
            }
        }
    }
}

#[test]
fn a_redaction_above_a_magnifier_also_hides_its_copy() {
    let mut pic = plain([255, 255, 255]);
    let secret = [255, 0, 0, 255];
    for y in 10..20 {
        for x in 10..20 {
            let i = ((y * W + x) * 4) as usize;
            pic.rgba[i..i + 4].copy_from_slice(&secret);
        }
    }
    let m = Shape::Magnifier(Magnifier {
        source: Frame::new(5.0, 5.0, 20.0, 20.0),
        at: P::new(100.0, 70.0),
        zoom: 2.0,
        round: true,
        colour: Colour::rgb(0x000000),
    });
    let r = redact(Frame::new(8.0, 8.0, 14.0, 14.0), Redaction::Solid, 1);
    let out = flatten(&pic, vec![m, r]);
    let reddish = |p: [u8; 4]| p[0] > 150 && p[1] < 100 && p[2] < 100;
    assert!(rect_is(
        &out,
        Rect::new(0, 0, W as i32, H as i32),
        |_, _, p| !reddish(p)
    ));
}

fn every_drawn_kind() -> Vec<Shape> {
    let red = Colour::rgb(0xe5484d);
    vec![
        Shape::Arrow(Arrow {
            from: P::new(20.0, 90.0),
            to: P::new(120.0, 30.0),
            bend: 15.0,
            colour: red,
            width: 4.0,
            head: Head::Filled,
            shadow: true,
        }),
        Shape::Arrow(Arrow {
            from: P::new(20.0, 20.0),
            to: P::new(90.0, 20.0),
            bend: 0.0,
            colour: red,
            width: 3.0,
            head: Head::Open,
            shadow: false,
        }),
        Shape::Arrow(Arrow {
            from: P::new(20.0, 50.0),
            to: P::new(90.0, 70.0),
            bend: 0.0,
            colour: red,
            width: 3.0,
            head: Head::Dot,
            shadow: false,
        }),
        Shape::Line(Line {
            from: P::new(10.0, 10.0),
            to: P::new(150.0, 110.0),
            colour: red,
            width: 3.0,
            dash: Dash::Dashed,
        }),
        Shape::Line(Line {
            from: P::new(10.0, 110.0),
            to: P::new(150.0, 110.0),
            colour: red,
            width: 2.0,
            dash: Dash::Dotted,
        }),
        Shape::Rectangle(Boxed {
            frame: Frame::new(30.0, 30.0, 80.0, 50.0),
            outline: Some(red),
            fill: Some(red.with_alpha(60)),
            width: 4.0,
            radius: 6.0,
            dash: Dash::Solid,
        }),
        Shape::Ellipse(Boxed {
            frame: Frame::new(30.0, 30.0, 80.0, 50.0),
            outline: Some(red),
            fill: None,
            width: 3.0,
            radius: 0.0,
            dash: Dash::Dashed,
        }),
        Shape::Pen(Stroke {
            points: vec![P::new(20.0, 20.0), P::new(60.0, 80.0), P::new(140.0, 30.0)],
            colour: red,
            width: 5.0,
        }),
        Shape::Pen(Stroke {
            points: vec![P::new(70.0, 70.0)],
            colour: red,
            width: 8.0,
        }),
        Shape::Text(Text {
            at: P::new(20.0, 30.0),
            text: "Look\nhere".into(),
            colour: red,
            size: 18.0,
            face: Face::Bold,
            plate: Plate::Back(Colour::rgb(0xffffff)),
            extent: (0.0, 0.0),
        }),
        Shape::Text(Text {
            at: P::new(20.0, 70.0),
            text: "Outlined".into(),
            colour: red,
            size: 16.0,
            face: Face::Sans,
            plate: Plate::Outline(Colour::rgb(0x000000)),
            extent: (0.0, 0.0),
        }),
        Shape::Step(Step {
            at: P::new(40.0, 40.0),
            number: 3,
            colour: red,
            radius: 14.0,
            pointer: Some(P::new(90.0, 100.0)),
            note: "Press".into(),
            note_extent: (0.0, 0.0),
        }),
        Shape::Callout(Callout {
            frame: Frame::new(60.0, 10.0, 90.0, 40.0),
            tip: P::new(30.0, 100.0),
            text: "A callout with words".into(),
            fill: Colour::rgb(0xffffff),
            colour: Colour::rgb(0x1c2024),
            size: 12.0,
        }),
        Shape::Callout(Callout {
            frame: Frame::new(10.0, 60.0, 60.0, 40.0),
            tip: P::new(150.0, 70.0),
            text: String::new(),
            fill: Colour::rgb(0x2050ff),
            colour: Colour::rgb(0xffffff),
            size: 12.0,
        }),
    ]
}

#[test]
fn each_drawn_kind_marks_pixels_only_inside_its_bounds() {
    let pic = plain([128, 128, 128]);
    let mut a = Annotator::new();
    for shape in every_drawn_kind() {
        let shape = a.measured(&shape);
        let out = flatten(&pic, vec![shape.clone()]);
        let inside = shape.bounds().grow(1.0).cover();
        let mut marked = 0;
        assert!(
            rect_is(&out, Rect::new(0, 0, W as i32, H as i32), |x, y, p| {
                if p == [128, 128, 128, 255] {
                    return true;
                }
                marked += 1;
                inside.contains(mdcap_model::geom::Pt::new(x as i32, y as i32))
            }),
            "{shape:?} drew outside {inside:?}"
        );
        assert!(marked > 20, "{shape:?} drew {marked} pixels");
    }
}

#[test]
fn measuring_text_gives_it_a_size() {
    let mut a = Annotator::new();
    let mut t = |text: &str, size: f32| {
        let Shape::Text(t) = a.measured(&Shape::Text(Text {
            at: P::new(0.0, 0.0),
            text: text.into(),
            colour: Colour::rgb(0),
            size,
            face: Face::Sans,
            plate: Plate::None,
            extent: (0.0, 0.0),
        })) else {
            panic!()
        };
        t.extent
    };
    let one = t("Hello", 20.0);
    assert!(one.0 > 20.0 && one.1 > 15.0, "{one:?}");
    let wider = t("Hello there", 20.0);
    assert!(wider.0 > one.0 && wider.1 == one.1);
    let two = t("Hello\nthere", 20.0);
    assert!((two.1 - 2.0 * one.1).abs() <= 1.0);
    let bigger = t("Hello", 40.0);
    assert!(bigger.0 > one.0 * 1.6);
    assert_eq!(t("", 20.0).0, 0.0);
    let Shape::Step(s) = a.measured(&Shape::Step(Step {
        at: P::new(0.0, 0.0),
        number: 1,
        colour: Colour::rgb(0),
        radius: 14.0,
        pointer: None,
        note: "Note".into(),
        note_extent: (0.0, 0.0),
    })) else {
        panic!()
    };
    assert!(s.note_extent.0 > 10.0);
}

#[test]
fn the_view_places_and_scales() {
    let pic = plain([255, 255, 255]);
    let mut bmp = Bitmap::new(200, 200);
    bmp.clear([255; 3]);
    let shape = Shape::Rectangle(Boxed {
        frame: Frame::new(20.0, 20.0, 10.0, 10.0),
        outline: None,
        fill: Some(Colour::rgb(0x000000)),
        width: 1.0,
        radius: 0.0,
        dash: Dash::Solid,
    });
    Annotator::new().paint(&mut bmp, View::new(P::new(10.0, 10.0), 4.0), &[&shape]);
    let out = from_bitmap(&bmp, Rect::new(0, 0, 200, 200));
    assert_eq!(px(&out, 41, 41), [0, 0, 0, 255]);
    assert_eq!(px(&out, 79, 79), [0, 0, 0, 255]);
    assert_eq!(px(&out, 39, 60), [255; 4]);
    assert_eq!(px(&out, 81, 60), [255; 4]);
    let _ = pic;
}

#[test]
fn selection_marks_round_each_shape() {
    let mut bmp = Bitmap::new(W, H);
    bmp.clear([255; 3]);
    let shapes = every_drawn_kind();
    let refs: Vec<&Shape> = shapes.iter().collect();
    Annotator::new().selection(&mut bmp, View::ACTUAL, &refs);
    let out = from_bitmap(&bmp, Rect::new(0, 0, W as i32, H as i32));
    let blue = out
        .rgba
        .chunks_exact(4)
        .filter(|p| p[2] > 200 && p[0] < 60)
        .count();
    assert!(blue > 200, "{blue}");
}

#[test]
fn bad_views_and_shapes_draw_nothing() {
    let pic = detailed();
    let mut bmp = to_bitmap(&pic);
    let before = bmp.pixels.clone();
    let line = Shape::Line(Line {
        from: P::new(0.0, 0.0),
        to: P::new(100.0, 100.0),
        colour: Colour::rgb(0),
        width: 3.0,
        dash: Dash::Solid,
    });
    let mut a = Annotator::new();
    for zoom in [0.0, -1.0, f32::NAN, f32::INFINITY] {
        a.paint(&mut bmp, View::new(P::new(0.0, 0.0), zoom), &[&line]);
    }
    let broken = Shape::Line(Line {
        width: f32::NAN,
        ..match line {
            Shape::Line(l) => l,
            _ => unreachable!(),
        }
    });
    a.paint(&mut bmp, View::ACTUAL, &[&broken]);
    assert_eq!(bmp.pixels, before);
}

/// Run with `cargo test -p mdcap-draw annotation_specimen -- --ignored`.
#[test]
#[ignore = "creates a PNG for a person to inspect"]
fn annotation_specimen() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/specimen");
    std::fs::create_dir_all(&dir).unwrap();
    let (w, h) = (640u32, 420u32);
    let mut rgba = Vec::new();
    for y in 0..h {
        for x in 0..w {
            let v = if (x / 40 + y / 40) % 2 == 0 { 236 } else { 214 };
            rgba.extend_from_slice(&[v, v, v + 10, 255]);
        }
    }
    let pic = Image::new(w, h, rgba).unwrap();
    let mut a = Annotator::new();
    let mut shapes = Vec::new();
    for (i, s) in every_drawn_kind().into_iter().enumerate() {
        let dx = (i % 4) as f32 * 160.0;
        let dy = (i / 4) as f32 * 105.0;
        shapes.push(a.measured(&s.moved(dx, dy)));
    }
    let mut doc = Document::new();
    for s in shapes {
        doc.add(s);
    }
    doc.add(Shape::Highlighter(Stroke {
        points: vec![P::new(330.0, 395.0), P::new(620.0, 395.0)],
        colour: Colour::rgb(0xffe14d),
        width: 18.0,
    }));
    doc.add(redact(
        Frame::new(480.0, 330.0, 60.0, 30.0),
        Redaction::Pixelate,
        3,
    ));
    doc.add(redact(
        Frame::new(560.0, 330.0, 60.0, 30.0),
        Redaction::Blur,
        6,
    ));
    doc.add(Shape::Measure(Measure::Distance {
        from: P::new(340.0, 340.0),
        to: P::new(450.0, 380.0),
        colour: Colour::rgb(0x0090ff),
    }));
    let out = a.flatten(&pic, doc.objects(), None).unwrap();
    std::fs::write(
        dir.join("annotations.png"),
        mdshared_text::image::encode_png(&out),
    )
    .unwrap();
}
