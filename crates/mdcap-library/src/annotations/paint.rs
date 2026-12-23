//! The tools that are more than a stroke: redaction, numbered steps, callouts, spotlight,
//! magnifier and measure. They paint in the same image space as the strokes, so the preview,
//! the editor and every output get the same pixels from one composition.
use std::io;

use mdcap_model::geom::Rect;
use mdshared_text::{bitmap::Bitmap, image::Image, text::Brush};
use mdshared_ui::gfx::Painter;
use parley::{FontFamily, Layout, OverflowWrap, StyleProperty};

use super::{Geometry, Object, Point, Raster, Redaction, Shape, bubble_centre, extract, sorted};

/// Whether this module paints the shape rather than the stroke renderer.
pub(super) fn owns(shape: &Geometry) -> bool {
    matches!(
        shape,
        Geometry::Redact { .. }
            | Geometry::Step { .. }
            | Geometry::Callout { .. }
            | Geometry::Spotlight { .. }
            | Geometry::Magnifier { .. }
            | Geometry::Measure { .. }
            | Geometry::Pointer { .. }
    )
}

/// Paints one object into `image`, whose first pixel is the document point at `region`'s
/// origin. `later` are the objects above it; a magnifier hides what their redactions hide.
/// Masks cover `full`, the object's ink in the whole picture, and paint the pixels of `ink`.
#[allow(clippy::too_many_arguments)] // the renderer's arguments and the objects above
pub(super) fn render(
    image: &mut Image,
    raster: &mut Raster,
    object: &Object,
    later: &[Object],
    region: Rect,
    full: Rect,
    ink: Rect,
    check: &dyn Fn() -> io::Result<()>,
) -> io::Result<()> {
    let colour = object.colour;
    match &object.shape {
        Geometry::Pointer { at, sprite } => {
            super::pointer::draw(image, sprite, *at, region, ink);
            Ok(())
        }
        &Geometry::Redact {
            from,
            to,
            block,
            style,
        } => redact(image, region, frame(from, to), block, style, colour, check),
        &Geometry::Spotlight {
            from,
            to,
            dim,
            oval,
        } => {
            let (low, high) = sorted(from, to);
            let hole = frame(low, high).intersect(full);
            let mask = hole.map(|hole| {
                coverage(raster, hole, |p, at| {
                    let ([ax, ay], [bx, by]) = (at(low), at(high));
                    let path = if oval {
                        ellipse(ax, ay, bx, by)
                    } else {
                        Shape::polygon(&[(ax, ay), (bx, ay), (bx, by), (ax, by)])
                    };
                    p.fill_path(&path, [255; 3], 1.);
                })
            });
            let strength = (dim * 2.55).round() as u32;
            for y in ink.y..ink.bottom() {
                check()?;
                for x in ink.x..ink.right() {
                    let cover = hole
                        .zip(mask.as_ref())
                        .filter(|(hole, _)| hole.contains(mdcap_model::geom::Pt { x, y }))
                        .map_or(0, |(_, mask)| u32::from(mask.at(x, y)[0]));
                    let pixel = at_mut(image, region, x, y);
                    if pixel[3] != 0 {
                        mix(pixel, colour, strength * (255 - cover) / 255);
                    }
                }
            }
            Ok(())
        }
        Geometry::Magnifier { from, to, zoom, .. } => {
            let source = frame(*from, *to);
            let (low, high) = object.shape.loupe();
            let loupe = frame(low, high);
            if let Some(src) = source.intersect(region) {
                // A redaction above is applied to a copy that holds all of its frame in the
                // picture, so its blocks are the same blocks the redaction itself averages.
                let mut area = src;
                for above in later {
                    if let Geometry::Redact { from, to, .. } = above.shape
                        && let Some(covered) = frame(from, to).intersect(region)
                        && covered.intersect(src).is_some()
                    {
                        area = area.union(covered);
                    }
                }
                let mut copy = extract(
                    image,
                    Rect::new(area.x - region.x, area.y - region.y, area.w, area.h),
                    check,
                )?;
                for above in later {
                    if let Geometry::Redact {
                        from,
                        to,
                        block,
                        style,
                    } = above.shape
                    {
                        redact(
                            &mut copy,
                            area,
                            frame(from, to),
                            block,
                            style,
                            above.colour,
                            check,
                        )?;
                    }
                }
                if let Some(dst) = loupe.intersect(ink) {
                    for y in dst.y..dst.bottom() {
                        check()?;
                        let sy = source.y + ((y - loupe.y) as f32 + 0.5).div_euclid(*zoom) as i32;
                        for x in dst.x..dst.right() {
                            let sx =
                                source.x + ((x - loupe.x) as f32 + 0.5).div_euclid(*zoom) as i32;
                            if !src.contains(mdcap_model::geom::Pt { x: sx, y: sy }) {
                                continue;
                            }
                            let from = *at_mut(&mut copy, area, sx, sy);
                            let pixel = at_mut(image, region, x, y);
                            if pixel[3] != 0 && from[3] != 0 {
                                pixel[..3].copy_from_slice(&from[..3]);
                            }
                        }
                    }
                }
            }
            let mask = coverage(raster, full, |p, at| {
                for (rect, width) in [(loupe, 3.), (source, 1.5)] {
                    let [ax, ay] = at([rect.x as f32, rect.y as f32]);
                    let [bx, by] = at([rect.right() as f32, rect.bottom() as f32]);
                    let path = Shape::polygon(&[(ax, ay), (bx, ay), (bx, by), (ax, by)]);
                    p.stroke_path(&path, width, [255; 3], 1.);
                }
            });
            blend_cover(image, region, ink, &mask, colour, check)
        }
        Geometry::Step {
            at,
            number,
            size,
            pointer,
        } => {
            let r = size / 2.;
            let mask = coverage(raster, full, |p, offset| {
                let [cx, cy] = offset(*at);
                p.fill_path(&ellipse(cx - r, cy - r, cx + r, cy + r), [255; 3], 1.);
                if let Some(tip) = pointer
                    && let Some(tail) = tail(*at, *tip, r, r * 0.55)
                {
                    let points = tail.map(|point| {
                        let [x, y] = offset(point);
                        (x, y)
                    });
                    p.fill_path(&Shape::polygon(&points), [255; 3], 1.);
                }
            });
            blend_cover(image, region, ink, &mask, colour, check)?;
            let digits = number.to_string();
            let text_size = size * if digits.len() >= 3 { 0.42 } else { 0.55 };
            let layout = layout(raster, &digits, text_size, None);
            let x = at[0] - layout.width() / 2.;
            let y = at[1] - layout.height() / 2.;
            let mask = text(raster, full, &layout, [x, y], None, contrast(colour));
            blend_text(image, region, ink, &mask, check)
        }
        Geometry::Callout {
            from,
            to,
            tip,
            text: words,
            size,
        } => {
            let (low, high) = sorted(*from, *to);
            let (w, h) = (high[0] - low[0], high[1] - low[1]);
            let radius = (w.min(h) / 4.).min(12.);
            let mask = coverage(raster, full, |p, at| {
                let [ax, ay] = at(low);
                let [bx, by] = at(high);
                p.fill_path(&rounded(ax, ay, bx, by, radius), [255; 3], 1.);
                let half = (w.min(h) * 0.15).clamp(3., 12.);
                if let Some(tail) = tail(bubble_centre(low, high), *tip, 0., half) {
                    let points = tail.map(|point| {
                        let [x, y] = at(point);
                        (x, y)
                    });
                    p.fill_path(&Shape::polygon(&points), [255; 3], 1.);
                }
            });
            blend_cover(image, region, ink, &mask, colour, check)?;
            let pad = callout_pad(*size);
            let layout = layout(raster, words, *size, Some((w - 2. * pad).max(1.)));
            let inside = frame(
                [low[0] + pad / 2., low[1] + pad / 2.],
                [high[0] - pad / 2., high[1] - pad / 2.],
            );
            let mask = text(
                raster,
                full,
                &layout,
                [low[0] + pad, low[1] + pad],
                Some(inside),
                contrast(colour),
            );
            blend_text(image, region, ink, &mask, check)
        }
        Geometry::Measure {
            from,
            to,
            area,
            width,
        } => {
            let shape = &object.shape;
            let mask = coverage(raster, full, |p, at| {
                let [ax, ay] = at(*from);
                let [bx, by] = at(*to);
                if *area {
                    let path = Shape::polygon(&[(ax, ay), (bx, ay), (bx, by), (ax, by)]);
                    let dash = 4. * width + 4.;
                    p.stroke_path_dashed(&path, *width, dash, 0.75 * dash, [255; 3], 1.);
                } else {
                    let mut path = Shape::new().move_to(ax, ay).line_to(bx, by);
                    let (dx, dy) = (bx - ax, by - ay);
                    let length = dx.hypot(dy);
                    if length > 0. {
                        let tick = 1.5 * width + 3.;
                        let (nx, ny) = (-dy / length * tick, dx / length * tick);
                        for (x, y) in [(ax, ay), (bx, by)] {
                            path = path.move_to(x + nx, y + ny).line_to(x - nx, y - ny);
                        }
                    }
                    p.stroke_path(&path, *width, [255; 3], 1.);
                }
            });
            blend_cover(image, region, ink, &mask, colour, check)?;
            let label = shape.measure_label().unwrap_or_default();
            let size = Geometry::label_size(*width);
            let layout = layout(raster, &label, size, None);
            let [cx, cy] = shape.label_at(*from, *to);
            let (w, h) = (layout.width() + 0.8 * size, layout.height() + 0.4 * size);
            let plate = coverage(raster, full, |p, at| {
                let [ax, ay] = at([cx - w / 2., cy - h / 2.]);
                p.fill_path(&rounded(ax, ay, ax + w, ay + h, h / 3.), [255; 3], 1.);
            });
            blend_cover(image, region, ink, &plate, colour, check)?;
            let origin = [cx - layout.width() / 2., cy - layout.height() / 2.];
            let mask = text(raster, full, &layout, origin, None, contrast(colour));
            blend_text(image, region, ink, &mask, check)
        }
        _ => unreachable!("not a tool this module paints"),
    }
}

/// How far a callout's text sits from the bubble's edge.
pub(super) fn callout_pad(size: f32) -> f32 {
    (size * 0.6).max(4.)
}

/// The pixels a frame covers: every pixel it touches, so nothing half covered stays readable.
fn frame(a: Point, b: Point) -> Rect {
    let (low, high) = sorted(a, b);
    let x = low[0].floor() as i32;
    let y = low[1].floor() as i32;
    Rect::new(x, y, high[0].ceil() as i32 - x, high[1].ceil() as i32 - y)
}

fn at_mut(image: &mut Image, region: Rect, x: i32, y: i32) -> &mut [u8; 4] {
    let i = (y - region.y) as usize * image.width as usize + (x - region.x) as usize;
    &mut image.rgba.as_chunks_mut::<4>().0[i]
}

fn mix(pixel: &mut [u8; 4], colour: [u8; 3], strength: u32) {
    for (channel, colour) in pixel[..3].iter_mut().zip(colour) {
        let current = u32::from(*channel);
        *channel = ((current * (255 - strength) + u32::from(colour) * strength + 127) / 255) as u8;
    }
}

/// Replaces the pixels of `frame` that lie in `image`. Pixelate and blur use only the means of
/// cells that split the frame's part of the picture evenly, each at least a block wide and
/// high where the frame allows, so no cell is a thin edge strip and the result depends on
/// nothing finer than a block. Callers pass a region that holds all of that part.
fn redact(
    image: &mut Image,
    region: Rect,
    frame: Rect,
    block: f32,
    style: Redaction,
    colour: [u8; 3],
    check: &dyn Fn() -> io::Result<()>,
) -> io::Result<()> {
    let Some(area) = frame.intersect(region) else {
        return Ok(());
    };
    if style == Redaction::Solid {
        for y in area.y..area.bottom() {
            check()?;
            for x in area.x..area.right() {
                let pixel = at_mut(image, region, x, y);
                if pixel[3] != 0 {
                    pixel[..3].copy_from_slice(&colour);
                }
            }
        }
        return Ok(());
    }
    let side = (block.round() as i32).max(4);
    let cols = (area.w / side).max(1) as usize;
    let rows = (area.h / side).max(1) as usize;
    let index = |p: i32, start: i32, len: i32, count: usize| {
        ((p - start) as i64 * count as i64 / len as i64) as usize
    };
    let cell =
        |x: i32, y: i32| index(y, area.y, area.h, rows) * cols + index(x, area.x, area.w, cols);
    let mut sums = vec![[0u64; 4]; cols * rows];
    for y in area.y..area.bottom() {
        check()?;
        for x in area.x..area.right() {
            let pixel = *at_mut(image, region, x, y);
            if pixel[3] != 0 {
                let sum = &mut sums[cell(x, y)];
                for (total, channel) in sum.iter_mut().zip(pixel[..3].iter()) {
                    *total += u64::from(*channel);
                }
                sum[3] += 1;
            }
        }
    }
    let means: Vec<Option<[f32; 3]>> = sums
        .iter()
        .map(|&[r, g, b, n]| {
            (n > 0).then(|| [r, g, b].map(|total| (total as f32 / n as f32).round()))
        })
        .collect();
    for y in area.y..area.bottom() {
        check()?;
        for x in area.x..area.right() {
            let own = means[cell(x, y)];
            let pixel = at_mut(image, region, x, y);
            let Some(own) = own.filter(|_| pixel[3] != 0) else {
                continue;
            };
            let value = if style == Redaction::Pixelate {
                own
            } else {
                let position = |p: i32, start: i32, len: i32, count: usize| {
                    let u = ((p - start) as f32 + 0.5) * count as f32 / len as f32 - 0.5;
                    let u = u.clamp(0., (count - 1) as f32);
                    let low = u.floor() as usize;
                    (low, (low + 1).min(count - 1), u - low as f32)
                };
                let (x0, x1, tx) = position(x, area.x, area.w, cols);
                let (y0, y1, ty) = position(y, area.y, area.h, rows);
                let mean = |cx: usize, cy: usize| means[cy * cols + cx].unwrap_or(own);
                let row = |cy: usize| {
                    let (a, b) = (mean(x0, cy), mean(x1, cy));
                    [0, 1, 2].map(|c| a[c] + (b[c] - a[c]) * tx)
                };
                let (top, bottom) = (row(y0), row(y1));
                [0, 1, 2].map(|c| top[c] + (bottom[c] - top[c]) * ty)
            };
            for (channel, value) in pixel[..3].iter_mut().zip(value) {
                *channel = value.round().clamp(0., 255.) as u8;
            }
        }
    }
    Ok(())
}

/// A mask over document pixels: white-on-black coverage, or premultiplied text.
struct Mask {
    bitmap: Bitmap,
    area: Rect,
}

impl Mask {
    fn new(area: Rect) -> Self {
        Self {
            bitmap: Bitmap::new(area.w as u32, area.h as u32),
            area,
        }
    }

    fn at(&self, x: i32, y: i32) -> [u8; 4] {
        let i =
            (y - self.area.y) as usize * self.bitmap.width as usize + (x - self.area.x) as usize;
        self.bitmap.pixels.as_chunks::<4>().0[i]
    }
}

/// The coverage of what `draw` paints over `area`; `at` turns document points into the
/// mask's pixels.
fn coverage(
    raster: &mut Raster,
    area: Rect,
    draw: impl FnOnce(&mut Painter, &dyn Fn(Point) -> Point),
) -> Mask {
    let mut mask = Mask::new(area);
    mask.bitmap.clear([0; 3]);
    let Rect { x, y, .. } = mask.area;
    let mut painter = Painter::new(&mut mask.bitmap, &mut raster.gfx, 1.);
    draw(&mut painter, &|[px, py]| [px - x as f32, py - y as f32]);
    mask
}

fn blend_cover(
    image: &mut Image,
    region: Rect,
    ink: Rect,
    mask: &Mask,
    colour: [u8; 3],
    check: &dyn Fn() -> io::Result<()>,
) -> io::Result<()> {
    for y in ink.y..ink.bottom() {
        check()?;
        for x in ink.x..ink.right() {
            let cover = mask.at(x, y)[0];
            let pixel = at_mut(image, region, x, y);
            if pixel[3] != 0 && cover != 0 {
                mix(pixel, colour, u32::from(cover));
            }
        }
    }
    Ok(())
}

/// Lays premultiplied text over the picture, as the text tool does.
fn blend_text(
    image: &mut Image,
    region: Rect,
    ink: Rect,
    mask: &Mask,
    check: &dyn Fn() -> io::Result<()>,
) -> io::Result<()> {
    for y in ink.y..ink.bottom() {
        check()?;
        for x in ink.x..ink.right() {
            let cover = mask.at(x, y);
            let pixel = at_mut(image, region, x, y);
            if pixel[3] == 0 || cover[3] == 0 {
                continue;
            }
            let keep = 255 - u32::from(cover[3]);
            for (dst, src) in pixel[..3].iter_mut().zip([cover[2], cover[1], cover[0]]) {
                *dst = src.saturating_add(((u32::from(*dst) * keep + 127) / 255) as u8);
            }
        }
    }
    Ok(())
}

pub(super) fn layout(
    raster: &mut Raster,
    text: &str,
    size: f32,
    wrap: Option<f32>,
) -> Layout<Brush> {
    let mut builder = raster
        .layouts
        .ranged_builder(&mut raster.fonts, text, 1., true);
    let families = "Segoe UI, Noto Sans, sans-serif";
    builder.push_default(StyleProperty::FontFamily(FontFamily::from(families)));
    builder.push_default(StyleProperty::FontSize(size));
    if wrap.is_some() {
        // A word too long for the line breaks inside itself rather than overflowing it.
        builder.push_default(StyleProperty::OverflowWrap(OverflowWrap::Anywhere));
    }
    mdshared_text::push_emoji_runs(&mut builder, text, families);
    let mut layout = builder.build(text);
    layout.break_all_lines(wrap);
    layout
}

/// The text's coverage over `area`, drawn from the document point `origin` and kept inside
/// `clip`, if given.
fn text(
    raster: &mut Raster,
    area: Rect,
    layout: &Layout<Brush>,
    origin: Point,
    clip: Option<Rect>,
    colour: [u8; 3],
) -> Mask {
    let mut mask = Mask::new(area);
    let area = mask.area;
    let clip = clip.unwrap_or(area);
    raster.text.draw_layout_clipped_tinted_premultiplied(
        &mut mask.bitmap,
        layout,
        (origin[0] - area.x as f32).round(),
        (origin[1] - area.y as f32).round(),
        (
            clip.x - area.x,
            clip.y - area.y,
            clip.right() - area.x,
            clip.bottom() - area.y,
        ),
        colour,
    );
    mask
}

/// Dark text on a light fill and light text on a dark one.
fn contrast([r, g, b]: [u8; 3]) -> [u8; 3] {
    let light = 299 * u32::from(r) + 587 * u32::from(g) + 114 * u32::from(b) > 150_000;
    if light { [25; 3] } else { [255; 3] }
}

/// A pointer from a shape centred on `from`, `half` wide at its base, that starts `skip`
/// along the way so it leaves a disc's edge cleanly. None when the tip is inside the shape.
fn tail(from: Point, tip: Point, skip: f32, half: f32) -> Option<[Point; 3]> {
    let (dx, dy) = (tip[0] - from[0], tip[1] - from[1]);
    let length = dx.hypot(dy);
    if length <= skip + 1. {
        return None;
    }
    let (ux, uy) = (dx / length, dy / length);
    let base = [from[0] + ux * skip * 0.5, from[1] + uy * skip * 0.5];
    Some([
        [base[0] - uy * half, base[1] + ux * half],
        tip,
        [base[0] + uy * half, base[1] - ux * half],
    ])
}

fn ellipse(ax: f32, ay: f32, bx: f32, by: f32) -> Shape {
    let (cx, cy) = ((ax + bx) / 2., (ay + by) / 2.);
    let (rx, ry) = ((bx - ax).abs() / 2., (by - ay).abs() / 2.);
    let (kx, ky) = (rx * 0.552_284_8, ry * 0.552_284_8);
    Shape::new()
        .move_to(cx + rx, cy)
        .curve_to((cx + rx, cy + ky), (cx + kx, cy + ry), cx, cy + ry)
        .curve_to((cx - kx, cy + ry), (cx - rx, cy + ky), cx - rx, cy)
        .curve_to((cx - rx, cy - ky), (cx - kx, cy - ry), cx, cy - ry)
        .curve_to((cx + kx, cy - ry), (cx + rx, cy - ky), cx + rx, cy)
        .close()
}

fn rounded(ax: f32, ay: f32, bx: f32, by: f32, r: f32) -> Shape {
    let r = r.min((bx - ax) / 2.).min((by - ay) / 2.).max(0.);
    Shape::new()
        .move_to(ax + r, ay)
        .line_to(bx - r, ay)
        .quad_to(bx, ay, bx, ay + r)
        .line_to(bx, by - r)
        .quad_to(bx, by, bx - r, by)
        .line_to(ax + r, by)
        .quad_to(ax, by, ax, by - r)
        .line_to(ax, ay + r)
        .quad_to(ax, ay, ax + r, ay)
        .close()
}
