//! Drawing annotations (DESIGN.md, Annotating) with the toolkit painter.
//!
//! [`Annotator::paint`] draws a capture's objects, in order, onto a bitmap that already
//! holds the picture; the same call serves the overlay (a copy of the selection's pixels),
//! the editor (at any zoom) and [`Annotator::flatten`], which makes the pixels that leave
//! the tool. Redaction works on the pixels themselves, so what leaves keeps nothing of what
//! was under a redaction but its block averages.

use mdcap_model::annotate::object::{
    Arrow, Boxed, Callout, Colour, Dash, Face, Frame, Grip, Head, Line, Magnifier, Measure, Object,
    P, Plate, Redact, Redaction, Shape, Spotlight, Step, Stroke, Text, arrow_direction,
    arrow_points, magnified, step_note_frame, text_frame,
};
use mdcap_model::annotate::{area_label, distance_label};
use mdcap_model::geom::Rect;
use mdshared_text::bitmap::Bitmap;
use mdshared_text::image::Image;
use mdshared_ui::gfx::{Face as UiFace, Gfx, Painter, Path, Rect as BoxRect};

/// The colour of selection outlines and handles.
const SELECTION: [u8; 3] = [0x00, 0x90, 0xff];
/// The ink of labels and notes.
const INK: [u8; 3] = [0x1c, 0x20, 0x24];
/// The circle-from-cubics constant.
const KAPPA: f32 = 0.552_284_8;

/// Where the picture sits on a bitmap: the picture's pixel `p` lands on the bitmap's
/// `(p - origin) * zoom`. Widths and text sizes are in picture pixels, so they grow with
/// the zoom.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    /// The picture point at the bitmap's top left corner.
    pub origin: P,
    /// Bitmap pixels per picture pixel.
    pub zoom: f32,
}

impl View {
    /// The picture at its own size, its top left at the bitmap's.
    pub const ACTUAL: View = View {
        origin: P { x: 0.0, y: 0.0 },
        zoom: 1.0,
    };

    /// A view whose top left is the picture point `origin`, at `zoom`.
    pub fn new(origin: P, zoom: f32) -> View {
        View { origin, zoom }
    }

    fn is_sane(self) -> bool {
        self.origin.is_sane() && self.zoom.is_finite() && self.zoom > 0.0 && self.zoom <= 64.0
    }

    /// A picture point in the painter's logical units.
    fn l(self, p: P) -> (f32, f32) {
        (p.x - self.origin.x, p.y - self.origin.y)
    }

    fn lf(self, f: Frame) -> BoxRect {
        let (x, y) = self.l(P::new(f.x, f.y));
        BoxRect::new(x, y, f.w, f.h)
    }

    /// The bitmap pixels a picture frame covers, rounded outwards.
    fn device(self, f: Frame) -> Rect {
        let (x, y) = self.l(P::new(f.x, f.y));
        let x0 = (x * self.zoom).floor();
        let y0 = (y * self.zoom).floor();
        let x1 = ((x + f.w) * self.zoom).ceil();
        let y1 = ((y + f.h) * self.zoom).ceil();
        let c = |v: f32| v.clamp(-1e7, 1e7) as i32;
        Rect::new(c(x0), c(y0), c(x1) - c(x0), c(y1) - c(y0))
    }

    /// The same view of a bitmap whose top left is this one's bitmap pixel `(x, y)`.
    fn shifted(self, x: i32, y: i32) -> View {
        View {
            origin: P::new(
                self.origin.x + x as f32 / self.zoom,
                self.origin.y + y as f32 / self.zoom,
            ),
            zoom: self.zoom,
        }
    }
}

/// Draws annotations. Owns the text machinery, so keep one and reuse it.
pub struct Annotator {
    gfx: Gfx,
}

impl Default for Annotator {
    fn default() -> Self {
        Annotator::new()
    }
}

impl Annotator {
    /// An annotator with the toolkit's fonts.
    pub fn new() -> Annotator {
        Annotator { gfx: Gfx::new() }
    }

    /// The shape with its measured text sizes filled in: a text's extent and a step's note
    /// extent. The model keeps them so that hit testing and handles work without fonts; call
    /// this after the words, the size or the face change.
    pub fn measured(&mut self, shape: &Shape) -> Shape {
        let mut shape = shape.clone();
        match &mut shape {
            Shape::Text(t) => t.extent = self.block(face(t.face), t.size, &t.text),
            Shape::Step(s) => {
                s.note_extent = if s.note.is_empty() {
                    (0.0, 0.0)
                } else {
                    self.block(UiFace::Ui, note_size(s), &s.note)
                }
            }
            _ => {}
        }
        shape
    }

    /// The width of the widest line and the height of all lines of `text`.
    fn block(&mut self, face: UiFace, size: f32, text: &str) -> (f32, f32) {
        if !(size.is_finite() && size > 0.0) {
            return (0.0, 0.0);
        }
        let mut bmp = Bitmap::new(1, 1);
        let mut p = Painter::new(&mut bmp, &mut self.gfx, 1.0);
        let line = p.text_metrics(face, size).0;
        let mut w: f32 = 0.0;
        let mut n = 0;
        for l in text.split('\n') {
            w = w.max(p.measure(face, size, l));
            n += 1;
        }
        (w.ceil(), (line * n as f32).ceil())
    }

    /// Paints `shapes`, bottom first, onto `bmp`, which holds premultiplied BGRA pixels of
    /// the picture as `view` places it.
    pub fn paint(&mut self, bmp: &mut Bitmap, view: View, shapes: &[&Shape]) {
        if !view.is_sane() {
            return;
        }
        for (i, shape) in shapes.iter().enumerate() {
            if !shape.is_sane() {
                continue;
            }
            match shape {
                Shape::Redact(r) => redact(bmp, view, r),
                Shape::Highlighter(s) => self.highlight(bmp, view, s),
                Shape::Magnifier(m) => {
                    // A redaction above the magnifier also hides its copy, wherever that is.
                    let above: Vec<&Redact> = shapes[i + 1..]
                        .iter()
                        .filter_map(|s| match s {
                            Shape::Redact(r) if r.frame.is_sane() => Some(r),
                            _ => None,
                        })
                        .collect();
                    self.magnify(bmp, view, m, &above);
                }
                other => {
                    let size = (bmp.width, bmp.height);
                    let mut p = Painter::new(bmp, &mut self.gfx, view.zoom);
                    draw(&mut p, view, size, other);
                }
            }
        }
    }

    /// The picture with `objects` burned in and cut to `crop`, ready to leave the tool, or
    /// `None` when the crop misses the picture.
    pub fn flatten(
        &mut self,
        picture: &Image,
        objects: &[Object],
        crop: Option<Rect>,
    ) -> Option<Image> {
        let whole = Rect::new(0, 0, picture.width as i32, picture.height as i32);
        let keep = match crop {
            Some(c) => c.intersect(whole)?,
            None => whole,
        };
        if keep.is_empty() {
            return None;
        }
        let mut bmp = to_bitmap(picture);
        let shapes: Vec<&Shape> = objects.iter().map(|o| &o.shape).collect();
        self.paint(&mut bmp, View::ACTUAL, &shapes);
        Some(from_bitmap(&bmp, keep))
    }

    /// Outlines and handles for the selected shapes, painted onto `bmp` as `view` places it.
    /// They stay the same size on screen at every zoom.
    pub fn selection(&mut self, bmp: &mut Bitmap, view: View, shapes: &[&Shape]) {
        if !view.is_sane() {
            return;
        }
        let px = 1.0 / view.zoom;
        let mut p = Painter::new(bmp, &mut self.gfx, view.zoom);
        for shape in shapes {
            let b = view.lf(shape.bounds().grow(2.0 * px));
            let path = rrect_path(b.x, b.y, b.w, b.h, 0.0, false);
            p.stroke_path_dashed(&path, px, 4.0 * px, 3.0 * px, SELECTION, 1.0);
            for (grip, at) in shape.grips() {
                let (x, y) = view.l(at);
                let r = 4.5 * px;
                if matches!(grip, Grip::Frame(_)) {
                    let sq = BoxRect::new(x - r, y - r, 2.0 * r, 2.0 * r);
                    p.rbox(sq, px, SELECTION);
                    p.rbox(
                        BoxRect::new(sq.x + px, sq.y + px, sq.w - 2.0 * px, sq.h - 2.0 * px),
                        0.0,
                        [255; 3],
                    );
                } else {
                    p.fill_path(&ellipse_path(x, y, r, r, false), SELECTION, 1.0);
                    p.fill_path(
                        &ellipse_path(x, y, r - 1.5 * px, r - 1.5 * px, false),
                        [255; 3],
                        1.0,
                    );
                }
            }
        }
    }

    fn highlight(&mut self, bmp: &mut Bitmap, view: View, s: &Stroke) {
        let area = Rect::new(0, 0, bmp.width as i32, bmp.height as i32);
        let Some(dev) = view
            .device(Shape::Highlighter(s.clone()).bounds().grow(2.0))
            .intersect(area)
        else {
            return;
        };
        if dev.is_empty() {
            return;
        }
        // Drawn on white and multiplied: dark text under it stays dark.
        let mut ink = Bitmap::new(dev.w as u32, dev.h as u32);
        ink.clear([255; 3]);
        {
            let mut p = Painter::new(&mut ink, &mut self.gfx, view.zoom);
            pen(&mut p, view.shifted(dev.x, dev.y), s);
        }
        let bw = bmp.width as usize;
        for row in 0..dev.h as usize {
            let at = ((dev.y as usize + row) * bw + dev.x as usize) * 4;
            let to = &mut bmp.pixels[at..at + dev.w as usize * 4];
            let from = &ink.pixels[row * dev.w as usize * 4..][..dev.w as usize * 4];
            for (d, m) in to.chunks_exact_mut(4).zip(from.chunks_exact(4)) {
                for c in 0..3 {
                    d[c] = ((u32::from(d[c]) * u32::from(m[c]) + 127) / 255) as u8;
                }
            }
        }
    }

    fn magnify(&mut self, bmp: &mut Bitmap, view: View, m: &Magnifier, above: &[&Redact]) {
        let src = view.device(m.source);
        let dst = view.device(magnified(m));
        if src.is_empty() || dst.is_empty() || dst.w > 16_384 || dst.h > 16_384 {
            return;
        }
        // The source as it stands, with the redactions above applied to the copy.
        let mut copy = Bitmap::new(src.w as u32, src.h as u32);
        let (bw, bh) = (bmp.width as i32, bmp.height as i32);
        for y in 0..src.h {
            for x in 0..src.w {
                let (sx, sy) = (src.x + x, src.y + y);
                if sx >= 0 && sy >= 0 && sx < bw && sy < bh {
                    let from = ((sy * bw + sx) * 4) as usize;
                    let to = ((y * src.w + x) * 4) as usize;
                    copy.pixels[to..to + 4].copy_from_slice(&bmp.pixels[from..from + 4]);
                }
            }
        }
        let local = view.shifted(src.x, src.y);
        for r in above {
            redact(&mut copy, local, r);
        }
        // Enlarged pixel by pixel, so that each source pixel stays a crisp square.
        let mut rgba = vec![0u8; dst.w as usize * dst.h as usize * 4];
        for y in 0..dst.h {
            let sy = ((y as i64 * src.h as i64) / dst.h as i64) as i32;
            for x in 0..dst.w {
                let sx = ((x as i64 * src.w as i64) / dst.w as i64) as i32;
                let from = ((sy * src.w + sx) * 4) as usize;
                let to = ((y * dst.w + x) * 4) as usize;
                let [b, g, r, a] = [
                    copy.pixels[from],
                    copy.pixels[from + 1],
                    copy.pixels[from + 2],
                    copy.pixels[from + 3],
                ];
                rgba[to..to + 4].copy_from_slice(&unpremultiply([r, g, b], a));
            }
        }
        let z = view.zoom;
        let d = BoxRect::new(
            dst.x as f32 / z,
            dst.y as f32 / z,
            dst.w as f32 / z,
            dst.h as f32 / z,
        );
        let round = if m.round { d.w.min(d.h) / 2.0 } else { 4.0 };
        let mut p = Painter::new(bmp, &mut self.gfx, z);
        let s = view.lf(m.source);
        let (c, a) = rgb(m.colour);
        p.stroke_path(&rrect_path(s.x, s.y, s.w, s.h, 0.0, false), 1.5, c, a);
        p.fill_path(
            &rrect_path(d.x + 2.0, d.y + 3.0, d.w, d.h, round, false),
            [0; 3],
            0.25,
        );
        p.image(&rgba, dst.w as u32, dst.h as u32, d, round, 1.0);
        let w = 3.0;
        p.stroke_path(
            &rrect_path(
                d.x + w / 2.0,
                d.y + w / 2.0,
                d.w - w,
                d.h - w,
                (round - w / 2.0).max(0.0),
                false,
            ),
            w,
            c,
            a,
        );
    }
}

/// The picture's pixels as a premultiplied BGRA bitmap.
pub fn to_bitmap(picture: &Image) -> Bitmap {
    let mut bmp = Bitmap::new(picture.width, picture.height);
    for (d, s) in bmp
        .pixels
        .chunks_exact_mut(4)
        .zip(picture.rgba.chunks_exact(4))
    {
        let a = u32::from(s[3]);
        let pm = |c: u8| ((u32::from(c) * a + 127) / 255) as u8;
        d.copy_from_slice(&[pm(s[2]), pm(s[1]), pm(s[0]), s[3]]);
    }
    bmp
}

/// The part `keep` of a premultiplied BGRA bitmap as a straight RGBA picture. `keep` must
/// lie inside the bitmap and not be empty.
pub fn from_bitmap(bmp: &Bitmap, keep: Rect) -> Image {
    let mut rgba = Vec::with_capacity(keep.w as usize * keep.h as usize * 4);
    for y in keep.y..keep.bottom() {
        let row = (y as usize * bmp.width as usize + keep.x as usize) * 4;
        for px in bmp.pixels[row..row + keep.w as usize * 4].chunks_exact(4) {
            rgba.extend_from_slice(&unpremultiply([px[2], px[1], px[0]], px[3]));
        }
    }
    Image::new(keep.w as u32, keep.h as u32, rgba).expect("a kept part has pixels")
}

fn unpremultiply(rgb: [u8; 3], a: u8) -> [u8; 4] {
    if a == 0 {
        return [0; 4];
    }
    let un = |c: u8| ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8;
    [un(rgb[0]), un(rgb[1]), un(rgb[2]), a]
}

/// The side of a redaction's blocks, in picture pixels, for a strength of 1 to 10. Even the
/// lightest is far larger than a stroke of small text.
pub fn block_side(strength: u8) -> u32 {
    6 + 2 * u32::from(strength.clamp(1, 10))
}

/// Replaces what is under `r` on the bitmap. Pixelate and blur are worked out from the
/// averages of square blocks alone, so nothing finer than a block survives.
fn redact(bmp: &mut Bitmap, view: View, r: &Redact) {
    let area = Rect::new(0, 0, bmp.width as i32, bmp.height as i32);
    let full = view.device(r.frame);
    let Some(dev) = full.intersect(area) else {
        return;
    };
    if dev.is_empty() {
        return;
    }
    let bw = bmp.width as usize;
    let at = |x: i32, y: i32| (y as usize * bw + x as usize) * 4;
    if r.style == Redaction::Solid {
        let px = [r.colour.b, r.colour.g, r.colour.r, 255];
        for y in dev.y..dev.bottom() {
            for x in dev.x..dev.right() {
                let i = at(x, y);
                bmp.pixels[i..i + 4].copy_from_slice(&px);
            }
        }
        return;
    }
    // Blocks are laid from the redaction's own corner, so they stay put as the view scrolls.
    let side = ((block_side(r.strength) as f32 * view.zoom).round() as i32).max(1);
    let gx0 = (dev.x - full.x) / side;
    let gy0 = (dev.y - full.y) / side;
    let gx1 = (dev.right() - 1 - full.x) / side;
    let gy1 = (dev.bottom() - 1 - full.y) / side;
    let (gw, gh) = ((gx1 - gx0 + 1) as usize, (gy1 - gy0 + 1) as usize);
    let mut means = vec![[0f32; 4]; gw * gh];
    for gy in 0..gh {
        for gx in 0..gw {
            let bx = (full.x + (gx0 + gx as i32) * side).max(dev.x);
            let by = (full.y + (gy0 + gy as i32) * side).max(dev.y);
            let ex = (full.x + (gx0 + gx as i32 + 1) * side).min(dev.right());
            let ey = (full.y + (gy0 + gy as i32 + 1) * side).min(dev.bottom());
            let mut sum = [0u64; 4];
            for y in by..ey {
                for x in bx..ex {
                    let i = at(x, y);
                    for (s, &v) in sum.iter_mut().zip(&bmp.pixels[i..i + 4]) {
                        *s += u64::from(v);
                    }
                }
            }
            let n = ((ex - bx) * (ey - by)).max(1) as f32;
            means[gy * gw + gx] = sum.map(|s| s as f32 / n);
        }
    }
    for y in dev.y..dev.bottom() {
        for x in dev.x..dev.right() {
            let gx = ((x - full.x) / side - gx0) as usize;
            let gy = ((y - full.y) / side - gy0) as usize;
            let value = if r.style == Redaction::Pixelate {
                means[gy * gw + gx]
            } else {
                // Smooth between block centres.
                let fx = ((x - full.x) as f32 + 0.5) / side as f32 - 0.5 - gx0 as f32;
                let fy = ((y - full.y) as f32 + 0.5) / side as f32 - 0.5 - gy0 as f32;
                let cx = fx.clamp(0.0, (gw - 1) as f32);
                let cy = fy.clamp(0.0, (gh - 1) as f32);
                let (x0, y0) = (cx.floor() as usize, cy.floor() as usize);
                let (x1, y1) = ((x0 + 1).min(gw - 1), (y0 + 1).min(gh - 1));
                let (tx, ty) = (cx - x0 as f32, cy - y0 as f32);
                let m = |gx: usize, gy: usize| means[gy * gw + gx];
                let (a, b, c, d) = (m(x0, y0), m(x1, y0), m(x0, y1), m(x1, y1));
                std::array::from_fn(|k| {
                    let top = a[k] + (b[k] - a[k]) * tx;
                    let bottom = c[k] + (d[k] - c[k]) * tx;
                    top + (bottom - top) * ty
                })
            };
            let i = at(x, y);
            let a = value[3].round().clamp(0.0, 255.0);
            for (d, v) in bmp.pixels[i..i + 3].iter_mut().zip(value) {
                *d = v.round().clamp(0.0, a) as u8;
            }
            bmp.pixels[i + 3] = a as u8;
        }
    }
}

fn rgb(c: Colour) -> ([u8; 3], f32) {
    ([c.r, c.g, c.b], f32::from(c.a) / 255.0)
}

fn face(f: Face) -> UiFace {
    match f {
        Face::Sans => UiFace::Ui,
        Face::Bold => UiFace::Semibold,
        Face::Mono => UiFace::Mono,
    }
}

/// The text size of a step's note.
fn note_size(s: &Step) -> f32 {
    s.radius.max(6.0)
}

/// Black or white, whichever reads on `c`.
fn on(c: Colour) -> [u8; 3] {
    let lum = 0.299 * f32::from(c.r) + 0.587 * f32::from(c.g) + 0.114 * f32::from(c.b);
    if lum > 165.0 { INK } else { [255; 3] }
}

fn rrect_path(x: f32, y: f32, w: f32, h: f32, r: f32, reverse: bool) -> Path {
    rrect_into(Path::new(), x, y, w, h, r, reverse)
}

/// Adds a rounded rectangle to `path`, clockwise on screen or, `reverse`, the other way.
#[allow(clippy::too_many_arguments)] // a rectangle, its corners and a direction
fn rrect_into(path: Path, x: f32, y: f32, w: f32, h: f32, r: f32, reverse: bool) -> Path {
    let r = r.clamp(0.0, w.min(h) / 2.0);
    let k = r * (1.0 - KAPPA);
    let (x1, y1) = (x + w, y + h);
    if !reverse {
        path.move_to(x + r, y)
            .line_to(x1 - r, y)
            .curve_to((x1 - k, y), (x1, y + k), x1, y + r)
            .line_to(x1, y1 - r)
            .curve_to((x1, y1 - k), (x1 - k, y1), x1 - r, y1)
            .line_to(x + r, y1)
            .curve_to((x + k, y1), (x, y1 - k), x, y1 - r)
            .line_to(x, y + r)
            .curve_to((x, y + k), (x + k, y), x + r, y)
            .close()
    } else {
        path.move_to(x + r, y)
            .curve_to((x + k, y), (x, y + k), x, y + r)
            .line_to(x, y1 - r)
            .curve_to((x, y1 - k), (x + k, y1), x + r, y1)
            .line_to(x1 - r, y1)
            .curve_to((x1 - k, y1), (x1, y1 - k), x1, y1 - r)
            .line_to(x1, y + r)
            .curve_to((x1, y + k), (x1 - k, y), x1 - r, y)
            .close()
    }
}

fn ellipse_path(cx: f32, cy: f32, rx: f32, ry: f32, reverse: bool) -> Path {
    ellipse_into(Path::new(), cx, cy, rx, ry, reverse)
}

fn ellipse_into(path: Path, cx: f32, cy: f32, rx: f32, ry: f32, reverse: bool) -> Path {
    let (kx, ky) = (rx * KAPPA, ry * KAPPA);
    let s = if reverse { -1.0 } else { 1.0 };
    path.move_to(cx + rx, cy)
        .curve_to(
            (cx + rx, cy + s * ky),
            (cx + kx, cy + s * ry),
            cx,
            cy + s * ry,
        )
        .curve_to((cx - kx, cy + s * ry), (cx - rx, cy + s * ky), cx - rx, cy)
        .curve_to(
            (cx - rx, cy - s * ky),
            (cx - kx, cy - s * ry),
            cx,
            cy - s * ry,
        )
        .curve_to((cx + kx, cy - s * ry), (cx + rx, cy - s * ky), cx + rx, cy)
        .close()
}

fn polyline(view: View, points: &[P]) -> Path {
    let mut path = Path::new();
    for (i, &pt) in points.iter().enumerate() {
        let (x, y) = view.l(pt);
        path = if i == 0 {
            path.move_to(x, y)
        } else {
            path.line_to(x, y)
        };
    }
    path
}

fn disc(p: &mut Painter<'_>, x: f32, y: f32, r: f32, c: [u8; 3], a: f32) {
    p.fill_path(&ellipse_path(x, y, r, r, false), c, a);
}

fn dashed(p: &mut Painter<'_>, path: &Path, width: f32, dash: Dash, c: [u8; 3], a: f32) {
    match dash {
        Dash::Solid => p.stroke_path(path, width, c, a),
        Dash::Dashed => {
            p.stroke_path_dashed(path, width, width * 3.0 + 2.0, width * 2.0 + 2.0, c, a)
        }
        Dash::Dotted => p.stroke_path_dashed(path, width, width, width * 1.2 + 1.0, c, a),
    }
}

/// Draws a shape that needs nothing but the painter.
fn draw(p: &mut Painter<'_>, view: View, size: (u32, u32), shape: &Shape) {
    match shape {
        Shape::Arrow(a) => arrow(p, view, a),
        Shape::Line(l) => line(p, view, l),
        Shape::Rectangle(b) => boxed(p, view, b, false),
        Shape::Ellipse(b) => boxed(p, view, b, true),
        Shape::Pen(s) => pen(p, view, s),
        Shape::Text(t) => text(p, view, t),
        Shape::Step(s) => step(p, view, s),
        Shape::Callout(c) => callout(p, view, c),
        Shape::Spotlight(s) => spotlight(p, view, size, s),
        Shape::Measure(m) => measure(p, view, m),
        // Worked on the pixels instead.
        Shape::Highlighter(_) | Shape::Redact(_) | Shape::Magnifier(_) => {}
    }
}

fn arrow(p: &mut Painter<'_>, view: View, a: &Arrow) {
    if a.shadow {
        let o = 1.0 + a.width * 0.35;
        let moved = View::new(P::new(view.origin.x - o, view.origin.y - o), view.zoom);
        arrow_once(p, moved, a, [0; 3], 0.3);
    }
    let (c, alpha) = rgb(a.colour);
    arrow_once(p, view, a, c, alpha);
}

fn arrow_once(p: &mut Painter<'_>, view: View, a: &Arrow, c: [u8; 3], alpha: f32) {
    let len = a.from.dist(a.to);
    let head = (a.width * 2.5 + 8.0).min(len * 0.6);
    let half = head * 0.55;
    let (dx, dy) = arrow_direction(a);
    let (nx, ny) = (-dy, dx);
    let tip = a.to;
    let base = P::new(tip.x - dx * head, tip.y - dy * head);
    // The line stops inside a filled head, so a see-through colour has no darker overlap.
    let stop = match a.head {
        Head::Filled => head * 0.7,
        Head::Open | Head::Dot => 0.0,
    };
    let mut pts: Vec<P> = if a.bend == 0.0 {
        vec![a.from]
    } else {
        arrow_points(a, 32)
            .into_iter()
            .filter(|q| q.dist(tip) > stop)
            .collect()
    };
    if pts.is_empty() {
        pts.push(a.from);
    }
    pts.push(P::new(tip.x - dx * stop, tip.y - dy * stop));
    p.stroke_path(&polyline(view, &pts), a.width, c, alpha);
    let l = |q: P| view.l(q);
    let left = P::new(base.x + nx * half, base.y + ny * half);
    let right = P::new(base.x - nx * half, base.y - ny * half);
    match a.head {
        Head::Filled => p.fill_path(&Path::polygon(&[l(tip), l(left), l(right)]), c, alpha),
        Head::Open => p.stroke_path(&polyline(view, &[left, tip, right]), a.width, c, alpha),
        Head::Dot => {
            let (x, y) = l(tip);
            disc(p, x, y, a.width * 1.6 + 2.0, c, alpha);
        }
    }
}

fn line(p: &mut Painter<'_>, view: View, l: &Line) {
    let (c, a) = rgb(l.colour);
    dashed(p, &polyline(view, &[l.from, l.to]), l.width, l.dash, c, a);
}

fn boxed(p: &mut Painter<'_>, view: View, b: &Boxed, oval: bool) {
    let f = view.lf(b.frame);
    let shape = |inset: f32| {
        let (x, y, w, h) = (
            f.x + inset,
            f.y + inset,
            f.w - 2.0 * inset,
            f.h - 2.0 * inset,
        );
        if oval {
            ellipse_path(x + w / 2.0, y + h / 2.0, w / 2.0, h / 2.0, false)
        } else {
            rrect_path(x, y, w, h, (b.radius - inset).max(0.0), false)
        }
    };
    if let Some(fill) = b.fill {
        let (c, a) = rgb(fill);
        p.fill_path(&shape(0.0), c, a);
    }
    if let Some(outline) = b.outline {
        let (c, a) = rgb(outline);
        let inset = (b.width / 2.0).min(f.w.min(f.h) / 2.0);
        dashed(p, &shape(inset), b.width, b.dash, c, a);
    }
}

fn pen(p: &mut Painter<'_>, view: View, s: &Stroke) {
    let (c, a) = rgb(s.colour);
    if let [only] = s.points[..] {
        let (x, y) = view.l(only);
        disc(p, x, y, s.width / 2.0, c, a);
    } else {
        p.stroke_path(&polyline(view, &s.points), s.width, c, a);
    }
}

fn lines(p: &mut Painter<'_>, face: UiFace, size: f32, x: f32, y: f32, text: &str, c: [u8; 3]) {
    let line = p.text_metrics(face, size).0;
    for (i, l) in text.split('\n').enumerate() {
        p.text(
            face,
            size,
            x,
            y + line * (i as f32 + 0.5),
            l,
            c,
            f32::INFINITY,
        );
    }
}

fn text(p: &mut Painter<'_>, view: View, t: &Text) {
    if t.text.is_empty() {
        return;
    }
    let (c, _) = rgb(t.colour);
    let (x, y) = view.l(t.at);
    let f = face(t.face);
    match t.plate {
        Plate::None => {}
        Plate::Back(back) => {
            let (b, a) = rgb(back);
            p.rbox_a(view.lf(text_frame(t)), t.size * 0.25, b, a);
        }
        Plate::Outline(o) => {
            let (b, _) = rgb(o);
            let d = (t.size * 0.08).max(1.0);
            for (ox, oy) in [
                (-d, 0.0),
                (d, 0.0),
                (0.0, -d),
                (0.0, d),
                (-d * 0.7, -d * 0.7),
                (d * 0.7, -d * 0.7),
                (-d * 0.7, d * 0.7),
                (d * 0.7, d * 0.7),
            ] {
                lines(p, f, t.size, x + ox, y + oy, &t.text, b);
            }
        }
    }
    lines(p, f, t.size, x, y, &t.text, c);
}

fn step(p: &mut Painter<'_>, view: View, s: &Step) {
    let (c, a) = rgb(s.colour);
    let (x, y) = view.l(s.at);
    if let Some(tip) = s.pointer {
        let w = (s.radius * 0.18).max(2.0);
        p.stroke_path(&polyline(view, &[s.at, tip]), w, c, a);
        let (tx, ty) = view.l(tip);
        disc(p, tx, ty, w, c, a);
    }
    if let Some(note) = step_note_frame(s) {
        let f = view.lf(note);
        p.rbox_a(f, s.radius * 0.35, [255; 3], 0.96);
        let pad = s.radius * 0.35;
        lines(
            p,
            UiFace::Ui,
            note_size(s),
            f.x + pad,
            f.y + pad,
            &s.note,
            INK,
        );
    }
    disc(p, x, y, s.radius, [255; 3], a);
    disc(p, x, y, s.radius - (s.radius * 0.1).max(1.0), c, a);
    let r = BoxRect::new(x - s.radius, y - s.radius, 2.0 * s.radius, 2.0 * s.radius);
    p.text_center(
        UiFace::Semibold,
        s.radius * if s.number >= 100 { 0.8 } else { 1.05 },
        r,
        &s.number.to_string(),
        on(s.colour),
    );
}

fn callout(p: &mut Painter<'_>, view: View, c: &Callout) {
    let f = view.lf(c.frame);
    let (tx, ty) = view.l(c.tip);
    let radius = 8.0_f32.min(f.w.min(f.h) / 2.0);
    // The tail leaves the side nearest the tip.
    let cx = tx.clamp(f.x, f.right());
    let cy = ty.clamp(f.y, f.bottom());
    let tail = if (cx, cy) == (tx, ty) {
        None
    } else {
        let along_x = (ty - cy).abs() >= (tx - cx).abs();
        let half_x = (f.w / 4.0).min(14.0);
        let half_y = (f.h / 4.0).min(14.0);
        Some(if along_x {
            let mx = cx.clamp(f.x + radius + half_x, f.right() - radius - half_x);
            let edge = if ty < f.y {
                f.y + 1.0
            } else {
                f.bottom() - 1.0
            };
            [(mx - half_x, edge), (mx + half_x, edge), (tx, ty)]
        } else {
            let my = cy.clamp(f.y + radius + half_y, f.bottom() - radius - half_y);
            let edge = if tx < f.x { f.x + 1.0 } else { f.right() - 1.0 };
            [(edge, my - half_y), (edge, my + half_y), (tx, ty)]
        })
    };
    let (fill, fa) = rgb(c.fill);
    for (dx, dy, colour, alpha) in [(1.0, 2.0, [0; 3], 0.18), (0.0, 0.0, fill, fa)] {
        p.fill_path(
            &rrect_path(f.x + dx, f.y + dy, f.w, f.h, radius, false),
            colour,
            alpha,
        );
        if let Some(t) = tail {
            let moved = t.map(|(x, y)| (x + dx, y + dy));
            p.fill_path(&Path::polygon(&moved), colour, alpha);
        }
    }
    if !c.text.is_empty() {
        let (ink, _) = rgb(c.colour);
        let pad = (c.size * 0.6).max(4.0);
        let clip = p.clip(f);
        p.paragraph(
            UiFace::Ui,
            c.size,
            f.x + pad,
            f.y + pad,
            (f.w - 2.0 * pad).max(1.0),
            &c.text,
            ink,
        );
        p.restore(clip);
    }
}

fn spotlight(p: &mut Painter<'_>, view: View, (bw, bh): (u32, u32), s: &Spotlight) {
    let z = view.zoom;
    let (x0, y0, x1, y1) = (-2.0, -2.0, bw as f32 / z + 2.0, bh as f32 / z + 2.0);
    let f = view.lf(s.frame);
    let outer = rrect_into(Path::new(), x0, y0, x1 - x0, y1 - y0, 0.0, false);
    let path = if s.oval {
        ellipse_into(
            outer,
            f.x + f.w / 2.0,
            f.y + f.h / 2.0,
            f.w / 2.0,
            f.h / 2.0,
            true,
        )
    } else {
        rrect_into(outer, f.x, f.y, f.w, f.h, 0.0, true)
    };
    p.fill_path(&path, [0; 3], f32::from(s.dim) / 255.0);
}

fn label(p: &mut Painter<'_>, x: f32, y: f32, text: &str) {
    let size = 12.0;
    let w = p.measure(UiFace::Ui, size, text) + 12.0;
    let h = 20.0;
    let r = BoxRect::new(x - w / 2.0, y - h / 2.0, w, h);
    p.rbox_a(r, 4.0, INK, 0.88);
    p.text_center(UiFace::Ui, size, r, text, [255; 3]);
}

fn measure(p: &mut Painter<'_>, view: View, m: &Measure) {
    match m {
        Measure::Distance { from, to, colour } => {
            let (c, a) = rgb(*colour);
            p.stroke_path(&polyline(view, &[*from, *to]), 2.0, c, a);
            let len = from.dist(*to);
            let (nx, ny) = if len > 0.5 {
                (-(to.y - from.y) / len, (to.x - from.x) / len)
            } else {
                (0.0, 1.0)
            };
            for end in [*from, *to] {
                let tick = [
                    P::new(end.x + nx * 5.0, end.y + ny * 5.0),
                    P::new(end.x - nx * 5.0, end.y - ny * 5.0),
                ];
                p.stroke_path(&polyline(view, &tick), 2.0, c, a);
            }
            let (mx, my) = view.l(from.mid(*to));
            label(
                p,
                mx + nx * 16.0,
                my + ny * 16.0,
                &distance_label(*from, *to),
            );
        }
        Measure::Area { frame, colour } => {
            let (c, a) = rgb(*colour);
            let f = view.lf(*frame);
            let path = rrect_path(f.x, f.y, f.w, f.h, 0.0, false);
            p.stroke_path_dashed(&path, 1.5, 5.0, 3.0, c, a);
            label(p, f.x + f.w / 2.0, f.bottom() + 14.0, &area_label(*frame));
        }
    }
}

#[cfg(test)]
#[path = "annotate_tests.rs"]
mod tests;
