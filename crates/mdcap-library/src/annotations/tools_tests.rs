//! The M4 tools: redaction, steps, callouts, spotlight, magnifier and measure.
use super::*;

fn object(colour: [u8; 3], shape: Geometry) -> Object {
    Object { colour, shape }
}

fn document(objects: Vec<Object>) -> Document {
    Document {
        crop: None,
        objects,
    }
}

/// A picture whose every pixel differs from its neighbours, like small text does.
fn busy(width: u32, height: u32) -> Image {
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let v = (x * 37 + y * 91 + (x * y) % 13) as u8;
            rgba.extend_from_slice(&[v, v.wrapping_mul(3), 255 - v, 255]);
        }
    }
    Image::new(width, height, rgba).unwrap()
}

fn pixel(image: &Image, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * image.width + x) * 4) as usize;
    image.rgba[i..i + 4].try_into().unwrap()
}

fn every_tool() -> Vec<Object> {
    vec![
        object(
            [20, 20, 20],
            Geometry::Redact {
                from: [10., 12.],
                to: [60.5, 40.],
                block: 8.,
                style: Redaction::Pixelate,
            },
        ),
        object(
            [229, 57, 53],
            Geometry::Step {
                at: [100., 30.],
                number: 3,
                size: 28.,
                pointer: Some([130., 70.]),
            },
        ),
        object(
            [229, 57, 53],
            Geometry::Step {
                at: [140., 20.],
                number: 12,
                size: 24.,
                pointer: None,
            },
        ),
        object(
            [255, 225, 40],
            Geometry::Callout {
                from: [20., 70.],
                to: [120., 110.],
                tip: [150., 130.],
                text: "Click\there, then\nsave".into(),
                size: 14.,
            },
        ),
        object(
            [25; 3],
            Geometry::Spotlight {
                from: [5., 5.],
                to: [80., 60.],
                dim: 55.,
                oval: true,
            },
        ),
        object(
            [47, 110, 235],
            Geometry::Magnifier {
                from: [30., 20.],
                to: [50., 34.],
                at: [150., 100.],
                zoom: 2.5,
            },
        ),
        object(
            [0, 164, 83],
            Geometry::Measure {
                from: [10., 140.],
                to: [90., 120.],
                area: false,
                width: 2.,
            },
        ),
        object(
            [0, 164, 83],
            Geometry::Measure {
                from: [100., 140.],
                to: [180., 170.],
                area: true,
                width: 2.,
            },
        ),
    ]
}

#[test]
fn every_tool_round_trips_through_the_object_file() {
    let document = Document {
        crop: Some(Crop {
            x: 1,
            y: 2,
            width: 190,
            height: 170,
        }),
        objects: every_tool(),
    };
    let bytes = encode(&document);
    let text = std::str::from_utf8(&bytes).unwrap();
    assert!(text.contains("\nredact\t141414\t8\t10,12\t60.5,40\tpixelate\n"));
    assert!(text.contains("\nstep\te53935\t24\t140,20\t12\n"));
    assert!(text.contains("\nspotlight\t191919\t55\t5,5\t80,60\toval\n"));
    assert!(text.contains("\nmeasure\t00a453\t2\t100,140\t180,170\tarea\n"));
    assert_eq!(decode(&bytes).unwrap(), document);

    for line in [
        "redact\t000000\t8\t1,1\t9,9\tsmudge",
        "redact\t000000\t2\t1,1\t9,9\tsolid",
        "step\t000000\t24\t1,1\t0",
        "step\t000000\t4\t1,1\t1",
        "spotlight\t000000\t50\t1,1\t9,9\tstar",
        "spotlight\t000000\t101\t1,1\t9,9\trect",
        "magnifier\t000000\t20\t1,1\t9,9\t40,40",
        "measure\t000000\t80\t1,1\t9,9\tdistance",
        "callout\t000000\t14\t1,1\t9,9\t20,20",
    ] {
        let bytes = format!("{HEADER}\n{line}\n");
        assert!(decode(bytes.as_bytes()).is_err(), "{line}");
    }
}

#[test]
fn pixelate_and_blur_depend_only_on_block_means() {
    let base = busy(64, 48);
    // The same block means with every pixel inside each block moved around.
    let mut shuffled = base.clone();
    for y in 0..48u32 {
        for x in 0..64u32 {
            let (bx, by) = (x / 8 * 8, y / 8 * 8);
            let (sx, sy) = (bx + 7 - x % 8, by + 7 - y % 8);
            let to = ((y * 64 + x) * 4) as usize;
            shuffled.rgba[to..to + 4].copy_from_slice(&pixel(&base, sx, sy));
        }
    }
    assert_ne!(shuffled.rgba, base.rgba);
    for style in [Redaction::Pixelate, Redaction::Blur] {
        let objects = document(vec![object(
            [0; 3],
            Geometry::Redact {
                from: [8., 8.],
                to: [56., 40.],
                block: 8.,
                style,
            },
        )]);
        let a = composite(base.clone(), &objects).unwrap();
        let b = composite(shuffled.clone(), &objects).unwrap();
        for y in 8..40 {
            for x in 8..56 {
                assert_eq!(pixel(&a, x, y), pixel(&b, x, y), "{style:?} at {x},{y}");
            }
        }
        // Outside the frame nothing changes.
        assert_eq!(pixel(&a, 3, 3), pixel(&base, 3, 3));
        assert_eq!(pixel(&a, 60, 44), pixel(&base, 60, 44));
        if style == Redaction::Pixelate {
            assert_eq!(pixel(&a, 8, 8), pixel(&a, 15, 15));
        }
    }
}

#[test]
fn solid_redaction_replaces_every_touched_pixel_and_keeps_transparency() {
    let mut base = busy(20, 20);
    base.rgba[(5 * 20 + 5) * 4 + 3] = 0;
    let objects = document(vec![object(
        [9, 8, 7],
        Geometry::Redact {
            from: [2.5, 2.5],
            to: [10.2, 9.],
            block: 8.,
            style: Redaction::Solid,
        },
    )]);
    let out = composite(base.clone(), &objects).unwrap();
    for y in 2..9 {
        for x in 2..11 {
            if (x, y) != (5, 5) {
                assert_eq!(pixel(&out, x, y), [9, 8, 7, 255], "{x},{y}");
            }
        }
    }
    assert_eq!(pixel(&out, 5, 5)[3], 0);
    assert_eq!(pixel(&out, 11, 4), pixel(&base, 11, 4));
    assert_eq!(pixel(&out, 4, 9), pixel(&base, 4, 9));
}

#[test]
fn a_magnifier_never_shows_what_a_redaction_above_it_hides() {
    let mut base = Image::new(120, 80, [200, 200, 200, 255].repeat(120 * 80)).unwrap();
    for y in 10..20 {
        for x in 10..30 {
            let i = (y * 120 + x) * 4;
            base.rgba[i..i + 4].copy_from_slice(&[255, 0, 255, 255]);
        }
    }
    let redaction = object(
        [0; 3],
        Geometry::Redact {
            from: [8., 8.],
            to: [32., 22.],
            block: 8.,
            style: Redaction::Solid,
        },
    );
    let loupe = object(
        [47, 110, 235],
        Geometry::Magnifier {
            from: [5., 5.],
            to: [35., 25.],
            at: [80., 50.],
            zoom: 2.,
        },
    );
    for objects in [
        vec![loupe.clone(), redaction.clone()],
        vec![redaction, loupe],
    ] {
        let out = composite(base.clone(), &document(objects)).unwrap();
        assert!(!out.rgba.as_chunks::<4>().0.contains(&[255, 0, 255, 255]));
        // The loupe shows the enlarged, redacted source.
        assert_eq!(pixel(&out, 80, 50), [0, 0, 0, 255]);
        assert_eq!(pixel(&out, 70, 33), [200, 200, 200, 255]);
    }
}

#[test]
fn a_magnifier_shows_the_same_blocks_as_a_blurring_redaction_above_it() {
    // A one-pixel checkerboard: any pixel that was not averaged is pure black or white.
    let mut rgba = Vec::new();
    for y in 0..80u32 {
        for x in 0..120u32 {
            let v = if (x + y) % 2 == 0 { 0 } else { 255 };
            rgba.extend_from_slice(&[v, v, v, 255]);
        }
    }
    let base = Image::new(120, 80, rgba).unwrap();
    for style in [Redaction::Pixelate, Redaction::Blur] {
        let redaction = object(
            [0; 3],
            Geometry::Redact {
                from: [0., 0.],
                to: [64., 64.],
                block: 8.,
                style,
            },
        );
        // A source smaller than a block, across a block's edge.
        let loupe = object(
            [47, 110, 235],
            Geometry::Magnifier {
                from: [7., 7.],
                to: [9., 9.],
                at: [90., 30.],
                zoom: 4.,
            },
        );
        let out = composite(base.clone(), &document(vec![loupe, redaction])).unwrap();
        // The loupe spans 86..94 by 26..34; look inside its 3-pixel border.
        for y in 28..32 {
            for x in 88..92 {
                let [r, ..] = pixel(&out, x, y);
                assert!(
                    (100..=155).contains(&r),
                    "{style:?} loupe at {x},{y} is {r}"
                );
            }
        }
    }
}

#[test]
fn a_redaction_has_no_thin_cells_at_its_edges() {
    let mut rgba = Vec::new();
    for y in 0..40u32 {
        for x in 0..40u32 {
            let v = if (x + y) % 2 == 0 { 0 } else { 255 };
            rgba.extend_from_slice(&[v, v, v, 255]);
        }
    }
    let base = Image::new(40, 40, rgba).unwrap();
    for style in [Redaction::Pixelate, Redaction::Blur] {
        let objects = document(vec![object(
            [0; 3],
            Geometry::Redact {
                from: [7., 7.],
                to: [26., 26.],
                block: 8.,
                style,
            },
        )]);
        let out = composite(base.clone(), &objects).unwrap();
        for y in 7..26 {
            for x in 7..26 {
                let [r, ..] = pixel(&out, x, y);
                assert!((90..=165).contains(&r), "{style:?} at {x},{y} is {r}");
            }
        }
    }
}

#[test]
fn the_measure_label_never_reads_minus_zero() {
    let label = |from, to| {
        Geometry::Measure {
            from,
            to,
            area: false,
            width: 2.,
        }
        .measure_label()
        .unwrap()
    };
    assert_eq!(label([0., 0.], [100., 0.]), "100 px, 0°");
    assert_eq!(label([100., 0.], [0., 0.]), "100 px, 180°");
    assert_eq!(label([0., 0.], [0., 0.]), "0 px, 0°");
    assert_eq!(label([0., 0.], [0., -50.]), "50 px, 90°");
}

#[test]
fn the_spotlight_dims_only_outside_its_frame() {
    let base = Image::new(60, 40, [200, 100, 50, 255].repeat(60 * 40)).unwrap();
    let objects = document(vec![object(
        [0; 3],
        Geometry::Spotlight {
            from: [10., 10.],
            to: [40., 30.],
            dim: 50.,
            oval: false,
        },
    )]);
    let out = composite(base, &objects).unwrap();
    assert_eq!(pixel(&out, 20, 20), [200, 100, 50, 255]);
    assert_eq!(pixel(&out, 2, 2), [100, 50, 25, 255]);
    assert_eq!(pixel(&out, 50, 35), [100, 50, 25, 255]);
}

#[test]
fn marks_stay_inside_their_ink_bounds_and_carry_their_text() {
    let base = Image::new(200, 180, [128, 128, 128, 255].repeat(200 * 180)).unwrap();
    for mark in every_tool() {
        // A redaction of one flat colour changes nothing; its own tests cover it.
        if matches!(
            mark.shape,
            Geometry::Spotlight { .. } | Geometry::Redact { .. }
        ) {
            continue;
        }
        let ink = ink_bounds(&mark.shape);
        let out = composite(base.clone(), &document(vec![mark.clone()])).unwrap();
        let mut changed = 0;
        let mut text = 0;
        for y in 0..180 {
            for x in 0..200 {
                let p = pixel(&out, x, y);
                if p != [128, 128, 128, 255] {
                    changed += 1;
                    let at = mdcap_model::geom::Pt {
                        x: x as i32,
                        y: y as i32,
                    };
                    assert!(ink.contains(at), "{:?} painted {x},{y}", mark.shape);
                }
                let close = |c: u8| p[..3].iter().all(|&v| v.abs_diff(c) <= 24);
                if close(255) || close(25) {
                    text += 1;
                }
            }
        }
        assert!(changed > 0, "{:?}", mark.shape);
        if matches!(
            mark.shape,
            Geometry::Step { .. } | Geometry::Callout { .. } | Geometry::Measure { .. }
        ) {
            assert!(text > 5, "{:?} has no text", mark.shape);
        }
    }
}

#[test]
fn the_preview_matches_a_fresh_render_after_edits_that_reach_far() {
    let base = busy(200, 180);
    let arrow = object(
        [255, 0, 0],
        Geometry::Arrow {
            from: [32., 22.],
            to: [44., 30.],
            width: 2.,
        },
    );
    let mut objects = vec![arrow];
    objects.extend(every_tool());
    let mut next = Document {
        crop: Some(Crop {
            x: 3,
            y: 2,
            width: 190,
            height: 175,
        }),
        objects,
    };
    let mut cache = PreviewCache::default();
    cache.update(&base, &next).unwrap();
    let check = |next: &Document, cache: &PreviewCache| {
        assert_eq!(
            cache.image().unwrap().rgba,
            composite(base.clone(), next).unwrap().rgba
        );
    };
    // The arrow sits in the magnifier's source, far from its loupe.
    next.objects[0].shape.transform(|[x, y]| [x + 2., y + 1.]);
    cache.update(&base, &next).unwrap().unwrap();
    check(&next, &cache);
    // Moving a redaction changes the means of blocks it now covers.
    next.objects[1].shape.transform(|[x, y]| [x + 3., y + 5.]);
    cache.update(&base, &next).unwrap().unwrap();
    check(&next, &cache);
    // A callout under the magnifier's loupe.
    next.objects[4].shape.transform(|[x, y]| [x + 20., y]);
    cache.update(&base, &next).unwrap().unwrap();
    check(&next, &cache);
    next.objects.swap(1, 6);
    cache.update(&base, &next).unwrap().unwrap();
    check(&next, &cache);
}

#[test]
fn the_new_tools_select_by_what_they_show() {
    let spotlight = Geometry::Spotlight {
        from: [10., 10.],
        to: [50., 40.],
        dim: 50.,
        oval: false,
    };
    assert!(spotlight.hit([10., 25.], 3.));
    assert!(!spotlight.hit([30., 25.], 3.));
    assert!(!spotlight.hit([90., 90.], 3.));
    let step = Geometry::Step {
        at: [20., 20.],
        number: 1,
        size: 24.,
        pointer: Some([60., 20.]),
    };
    assert!(step.hit([28., 20.], 2.));
    assert!(step.hit([50., 21.], 2.));
    assert!(!step.hit([20., 40.], 2.));
    let magnifier = Geometry::Magnifier {
        from: [0., 0.],
        to: [10., 10.],
        at: [50., 50.],
        zoom: 3.,
    };
    assert_eq!(magnifier.loupe(), ([35., 35.], [65., 65.]));
    assert!(magnifier.hit([60., 40.], 2.));
    assert!(!magnifier.hit([5., 5.], 2.));
    let measure = Geometry::Measure {
        from: [0., 0.],
        to: [30., -40.],
        area: false,
        width: 2.,
    };
    assert_eq!(measure.measure_label().unwrap(), "50 px, 53°");
    let area = Geometry::Measure {
        from: [10., 10.],
        to: [130.4, 60.],
        area: true,
        width: 2.,
    };
    assert_eq!(area.measure_label().unwrap(), "120 × 50 px");
}

/// Output checks the preview pixel for pixel, so a repaint whose edge cuts through an object
/// must antialias it exactly as the full render does.
#[test]
fn a_repaint_that_cuts_through_strokes_matches_the_full_render() {
    let base = busy(200, 180);
    let shapes = [
        Geometry::Ellipse {
            from: [40., 40.],
            to: [100., 90.],
            width: 3.,
        },
        Geometry::Line {
            from: [0., 10.],
            to: [200., 170.],
            width: 5.,
        },
        Geometry::Arrow {
            from: [0., 130.],
            to: [190., 20.],
            width: 4.,
        },
        Geometry::Pen {
            points: vec![[10., 40.], [90., 65.], [170., 60.]],
            width: 5.,
        },
        Geometry::Highlighter {
            points: vec![[10., 50.], [190., 58.]],
            width: 14.,
        },
        Geometry::Text {
            at: [30., 52.],
            text: "Wide text over the edge".into(),
            size: 18.,
        },
        Geometry::Measure {
            from: [20., 66.],
            to: [180., 50.],
            area: false,
            width: 3.,
        },
    ];
    for shape in shapes {
        for step in 0..12 {
            let mover = Geometry::Line {
                from: [60., 60. + step as f32 * 0.7],
                to: [70., 70.],
                width: 2.,
            };
            let mut next = Document {
                crop: Some(Crop {
                    x: 2,
                    y: 3,
                    width: 196,
                    height: 170,
                }),
                objects: vec![
                    object([0, 164, 83], shape.clone()),
                    object([229, 57, 53], mover),
                ],
            };
            let mut cache = PreviewCache::default();
            cache.update(&base, &next).unwrap();
            next.objects[1].shape.transform(|[x, y]| [x + 1.3, y + 0.6]);
            let dirty = cache.update(&base, &next).unwrap().unwrap();
            assert!(dirty.w < 100, "{dirty:?}");
            assert_eq!(
                cache.image().unwrap().rgba,
                composite(base.clone(), &next).unwrap().rgba,
                "{shape:?}"
            );
        }
    }
}

#[test]
fn a_callout_sized_by_its_extent_shows_all_its_text() {
    for (text, size, widest) in [
        ("WWWW WWWW WWWW WWWW WWWW", 24., 24. * 18.),
        ("Click here", 14., 14. * 18.),
        ("one\ntwo lines and a bit more", 20., 150.),
        ("a", 40., 40. * 18.),
        ("Supercalifragilistic", 24., 215.),
        ("Supercalifragilisticexpialidocious", 72., 244.),
    ] {
        let [w, h] = callout_extent(text, size, widest);
        let pad = paint::callout_pad(size);
        RASTER.with_borrow_mut(|raster| {
            // Laid out as the bubble lays it out: wrapped at its width less the padding.
            let inside = paint::layout(raster, text, size, Some((w - 2. * pad).max(1.)));
            let fitted = paint::layout(raster, text, size, Some(widest - 2. * pad));
            assert_eq!(
                inside.len(),
                fitted.len(),
                "{text:?} wraps into another number of lines"
            );
            assert!(
                inside.width() <= w - 2. * pad,
                "{text:?} is wider than its bubble"
            );
            assert!(
                inside.height() <= h - 2. * pad,
                "{text:?} is taller than its bubble"
            );
        });
        assert!(
            w <= widest.max(size * 3.) + 1.,
            "{text:?} grew past the widest bubble"
        );
    }
    // Wide text wraps, so it takes more lines than the character guess the app made.
    let [_, short] = callout_extent("Hi", 24., 24. * 18.);
    let [_, long] = callout_extent("WWWW WWWW WWWW WWWW WWWW", 24., 24. * 18.);
    assert!(long > short);
}

#[test]
fn an_oval_spotlight_is_picked_by_its_outline() {
    let oval = Geometry::Spotlight {
        from: [100., 100.],
        to: [300., 300.],
        dim: 60.,
        oval: true,
    };
    let diagonal = 200. + 100. * std::f32::consts::FRAC_1_SQRT_2;
    assert!(oval.hit([diagonal, diagonal], 7.));
    assert!(oval.hit([300., 200.], 7.));
    assert!(!oval.hit([100., 100.], 7.), "the empty corner picks it");
    let Geometry::Spotlight { from, to, dim, .. } = oval else {
        unreachable!()
    };
    let rect = Geometry::Spotlight {
        from,
        to,
        dim,
        oval: false,
    };
    assert!(rect.hit([100., 100.], 7.));
}
