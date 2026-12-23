//! What lies on the desktop itself (`docs/ui-design-overlay.md`, "Marks"): the frame round what
//! is taken, its handles, the crosshair, the loupe, the dark plates with words, and the card a
//! finished capture leaves in the corner.
//!
//! They lie on pixels nobody chose, so they have one look in both themes: a light line with a
//! dark halo, dark plates with white text. Each has its rectangles from a function without a
//! painter. Everything is in logical pixels, in the coordinates of the painter it is drawn with.

use mdcap_model::select::Handle;
use mdshared_ui::gfx::{Face, Painter, Path, Rect, Rgb, Shade, mix, soft_bounds};

use crate::look::{FRAME, PLATE, PLATE_SOFT, dot, snapped, whole};

const WHITE: Rgb = [255; 3];
const BLACK: Rgb = [0; 3];

// ---- The frame ---------------------------------------------------------------------------------

/// A line `t` thick just outside `r`, as four bars that never lie over each other.
fn around(r: Rect, t: f32) -> [Rect; 4] {
    [
        Rect::new(r.x - t, r.y - t, r.w + 2. * t, t),
        Rect::new(r.x - t, r.bottom(), r.w + 2. * t, t),
        Rect::new(r.x - t, r.y, t, r.h),
        Rect::new(r.right(), r.y, t, r.h),
    ]
}

pub(crate) fn border(p: &mut Painter, r: Rect, t: f32, c: Rgb, a: f32) {
    for bar in around(r, t) {
        p.fill_a(bar, c, a);
    }
}

/// The frame round what is taken: a line of `c`, `t` thick (1 on the frozen overlay, 2 on a live
/// desktop and round what the pointer is over), just outside `r`, and a dark hairline outside
/// that, so it shows on white and on black. Nothing is drawn inside `r`.
pub fn frame(p: &mut Painter, r: Rect, t: f32, c: Rgb) {
    let r = snapped(p, r);
    let (t, halo) = (whole(p, t), whole(p, 1.));
    border(p, r.inset(-t), halo, BLACK, 0.38);
    border(p, r, t, c, 1.);
}

/// The frame of something that rests: a paused recording, a pin the mouse passes through.
pub fn frame_dashed(p: &mut Painter, r: Rect, t: f32, c: Rgb) {
    let r = snapped(p, r);
    let (t, halo) = (whole(p, t), whole(p, 1.));
    border(p, r.inset(-t), halo, BLACK, 0.30);
    border(p, r, t, BLACK, 0.45);
    let o = r.inset(-t / 2.);
    let path = Path::polygon(&[
        (o.x, o.y),
        (o.right(), o.y),
        (o.right(), o.bottom()),
        (o.x, o.bottom()),
    ]);
    p.stroke_path_dashed(&path, t, 6., 5., c, 1.);
}

/// A thin dashed box, white over a dark line so that it shows on any ground: what a freeform
/// capture is saved as, and what a selected annotation fills.
pub fn dashed_box(p: &mut Painter, r: Rect, t: f32, on: f32, off: f32) {
    let r = snapped(p, r);
    let t = whole(p, t);
    border(p, r, t, BLACK, 0.35);
    let o = r.inset(-t / 2.);
    let path = Path::polygon(&[
        (o.x, o.y),
        (o.right(), o.y),
        (o.right(), o.bottom()),
        (o.x, o.bottom()),
    ]);
    p.stroke_path_dashed(&path, t, on, off, WHITE, 0.9);
}

/// Everything a frame `t` thick round `r` touches, with its handles.
pub fn frame_bounds(r: Rect, t: f32) -> Rect {
    r.inset(-(t + 1.).max(CORNER + 2.))
}

// ---- Handles -----------------------------------------------------------------------------------

const CORNER: f32 = 5.;
const MIDDLE: f32 = 4.;
/// A side shorter than this has no handle in its middle.
const MIDDLE_FROM: f32 = 56.;
/// A selection smaller than this either way has only its corners.
const CORNERS_ONLY: f32 = 24.;

/// A handle of the frame: which one, the point it stands on, and its radius.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    pub handle: Handle,
    pub x: f32,
    pub y: f32,
    pub radius: f32,
}

/// The handles round `r`: the corners, and the middles of the sides long enough to have one.
pub fn handles(r: Rect) -> Vec<Spot> {
    let (left, top, right, bottom) = (r.x - 0.5, r.y - 0.5, r.right() + 0.5, r.bottom() + 0.5);
    let roomy = r.w >= CORNERS_ONLY && r.h >= CORNERS_ONLY;
    let (across, down) = (roomy && r.w >= MIDDLE_FROM, roomy && r.h >= MIDDLE_FROM);
    [
        (Handle::N, r.cx(), top, MIDDLE, across),
        (Handle::S, r.cx(), bottom, MIDDLE, across),
        (Handle::W, left, r.cy(), MIDDLE, down),
        (Handle::E, right, r.cy(), MIDDLE, down),
        (Handle::NW, left, top, CORNER, true),
        (Handle::NE, right, top, CORNER, true),
        (Handle::SW, left, bottom, CORNER, true),
        (Handle::SE, right, bottom, CORNER, true),
    ]
    .into_iter()
    .filter(|&(.., shown)| shown)
    .map(|(handle, x, y, radius, _)| Spot {
        handle,
        x,
        y,
        radius,
    })
    .collect()
}

/// Draws the handles round `r`: white dots with a dark rim and the frame's colour inside.
pub fn draw_handles(p: &mut Painter, r: Rect, c: Rgb) {
    for spot in handles(r) {
        draw_handle(p, spot, c);
    }
}

pub fn draw_handle(p: &mut Painter, Spot { x, y, radius, .. }: Spot, c: Rgb) {
    let (rim, white) = (whole(p, 1.), whole(p, 1.75));
    let r = disc(p, x, y, radius + 1.);
    p.rbox(r, radius + 1., mix(BLACK, c, 0.25));
    p.rbox(r.inset(rim), radius, WHITE);
    p.rbox(r.inset(rim + white), radius, c);
}

/// A handle of a selected annotation: a white disc with the accent in it.
pub fn object_handle(p: &mut Painter, x: f32, y: f32, accent: Rgb) {
    let r = disc(p, x, y, 5.5);
    let white = whole(p, 1.5);
    p.rbox(r, 5.5, WHITE);
    p.rbox(r.inset(white), 5.5, accent);
}

/// The square of a disc round a point, on whole device pixels, so that the discs inside it stay
/// round and in its middle at every scale.
fn disc(p: &Painter, x: f32, y: f32, radius: f32) -> Rect {
    let side = whole(p, 2. * radius);
    let at = snapped(p, Rect::new(x - side / 2., y - side / 2., 0., 0.));
    Rect::new(at.x, at.y, side, side)
}

// ---- The crosshair -----------------------------------------------------------------------------

/// The free space round the point, so that the pixel aimed at is not covered.
const CROSS_GAP: f32 = 7.;

/// The crosshair's light bars over `area`, `t` thick, through the pixel at `x, y`. The dark ones
/// lie beside them, `t` further right and down.
pub fn crosshair(area: Rect, x: f32, y: f32, t: f32) -> [Rect; 4] {
    let far = CROSS_GAP + t;
    let span = |from: f32, to: f32| (to - from).max(0.);
    [
        Rect::new(area.x, y, span(area.x, x - CROSS_GAP), t),
        Rect::new(x + far, y, span(x + far, area.right()), t),
        Rect::new(x, area.y, t, span(area.y, y - CROSS_GAP)),
        Rect::new(x, y + far, t, span(y + far, area.bottom())),
    ]
}

/// Draws the crosshair across `area`: a light and a dark hairline side by side.
pub fn draw_crosshair(p: &mut Painter, area: Rect, x: f32, y: f32) {
    let t = whole(p, 1.);
    let at = snapped(p, Rect::new(x, y, 0., 0.));
    let old = p.clip(area);
    for bar in crosshair(area, at.x, at.y, t) {
        let beside = if bar.h == t {
            Rect::new(bar.x, bar.y + t, bar.w, t)
        } else {
            Rect::new(bar.x + t, bar.y, t, bar.h)
        };
        p.fill_a(bar, WHITE, 0.72);
        p.fill_a(beside, BLACK, 0.42);
    }
    p.restore(old);
}

/// A cross at the pointer alone, light on dark.
pub fn draw_small_cross(p: &mut Painter, x: f32, y: f32) {
    let t = whole(p, 1.);
    let at = snapped(p, Rect::new(x, y, 0., 0.));
    for (w, c, a) in [(3. * t, BLACK, 0.5), (t, WHITE, 1.)] {
        let o = (w - t) / 2.;
        p.fill_a(Rect::new(at.x - 9., at.y - o, 18. + t, w), c, a);
        p.fill_a(Rect::new(at.x - o, at.y - 9., w, 18. + t), c, a);
    }
}

// ---- Plates ------------------------------------------------------------------------------------

/// A piece of what a plate says.
#[derive(Clone, Debug, PartialEq)]
pub enum Bit {
    /// The words that matter, and the quieter ones after them.
    Text(String),
    Soft(String),
    /// A value in the fixed-width face.
    Mono(String),
    Swatch(Rgb),
    Dot(Rgb),
    Icon(&'static str, Rgb),
    /// The way out of a problem ("Save as…"), after a line. The only piece that is pressed.
    Action(String),
}

/// The two plates: a tag names or measures something on the desktop, a notice tells what
/// happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plate {
    Tag,
    Notice,
}

impl Plate {
    /// Its height, corner radius and side padding.
    fn sizes(self) -> (f32, f32, f32) {
        match self {
            Self::Tag => (TAG_H, 5., 9.),
            Self::Notice => (NOTICE_H, 16., 14.),
        }
    }
}

pub const TAG_H: f32 = 24.;
pub const NOTICE_H: f32 = 32.;
/// Between a tag and the rectangle under it, and between a tag and the corner it lies in.
const TAG_OVER: f32 = 7.;
const TAG_INSIDE: f32 = 8.;
/// Right of and under the pointer.
const BESIDE: f32 = 14.;
const BIT_GAP: f32 = 7.;
const TEXT: f32 = 12.;
const MARGIN: f32 = 4.;
/// The shadow of the countdown's disc.
pub(crate) const DISC_SHADE: [Shade; 1] = [Shade::new(0., 8., 24., 0.45)];
pub(crate) const NOTICE_SHADE: [Shade; 1] = [Shade::new(0., 6., 18., 0.40)];

/// A plate laid out: a dark box with white words, over any desktop and in both themes.
#[derive(Clone, Debug, PartialEq)]
pub struct Tag {
    plate: Plate,
    rect: Rect,
    /// Each piece with its place from the plate's left edge.
    bits: Vec<(Bit, f32, f32)>,
}

impl Tag {
    /// Lays the pieces out in a row at the origin; [`Tag::at`], [`Tag::over`] and
    /// [`Tag::beside`] put it in its place. `measure` answers the width of words.
    pub fn new(
        plate: Plate,
        bits: impl IntoIterator<Item = Bit>,
        mut measure: impl FnMut(Face, f32, &str) -> f32,
    ) -> Self {
        let (h, _, pad) = plate.sizes();
        let mut x = pad;
        let mut placed = Vec::new();
        for bit in bits {
            if !placed.is_empty() {
                x += BIT_GAP;
            }
            if matches!(bit, Bit::Action(_)) {
                // The line before it.
                x += 1. + BIT_GAP;
            }
            let w = match &bit {
                Bit::Text(s) | Bit::Action(s) => measure(Face::Semibold, TEXT, s),
                Bit::Soft(s) => measure(Face::Ui, TEXT, s),
                Bit::Mono(s) => measure(Face::Mono, TEXT, s),
                Bit::Swatch(_) | Bit::Icon(..) => 14.,
                Bit::Dot(_) => 8.,
            };
            placed.push((bit, x, w));
            x += w;
        }
        Self {
            plate,
            rect: Rect::new(0., 0., (x + pad).ceil(), h),
            bits: placed,
        }
    }

    /// With its top left corner at a point.
    pub fn at(mut self, x: f32, y: f32) -> Self {
        (self.rect.x, self.rect.y) = (x.round(), y.round());
        self
    }

    /// Naming `r`: over its top left corner, or inside it when `r` starts too near the top of
    /// `area`, the display. Never past the display's sides.
    pub fn over(self, r: Rect, area: Rect) -> Self {
        let y = r.y - TAG_OVER - self.rect.h;
        if y >= area.y + MARGIN {
            self.kept(r.x - 1., y, area)
        } else {
            let top = r.y.max(area.y);
            self.kept(r.x.max(area.x) + TAG_INSIDE, top + TAG_INSIDE, area)
        }
    }

    /// Right of and under the pointer at a point, or on its other side at `area`'s edges.
    pub fn beside(self, x: f32, y: f32, area: Rect) -> Self {
        let flip = |v: f32, size: f32, end: f32| {
            if v + BESIDE + size <= end - MARGIN {
                v + BESIDE
            } else {
                v - BESIDE - size
            }
        };
        let (w, h) = (self.rect.w, self.rect.h);
        self.kept(flip(x, w, area.right()), flip(y, h, area.bottom()), area)
    }

    fn kept(self, x: f32, y: f32, area: Rect) -> Self {
        let (w, h) = (self.rect.w, self.rect.h);
        let x = x.min(area.right() - MARGIN - w).max(area.x + MARGIN);
        let y = y.min(area.bottom() - MARGIN - h).max(area.y + MARGIN);
        self.at(x, y)
    }

    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// Everything it touches: a notice has a shadow.
    pub fn bounds(&self) -> Rect {
        match self.plate {
            Plate::Tag => self.rect.inset(-1.),
            Plate::Notice => soft_bounds(self.rect.inset(-1.), &NOTICE_SHADE),
        }
    }

    /// Where the action is pressed: from its line to the plate's end, as high as the plate.
    pub fn action(&self) -> Option<Rect> {
        let (_, x, _) = self
            .bits
            .iter()
            .find(|(bit, ..)| matches!(bit, Bit::Action(_)))?;
        let x = self.rect.x + x - BIT_GAP;
        Some(Rect::new(
            x,
            self.rect.y,
            self.rect.right() - x,
            self.rect.h,
        ))
    }

    pub fn draw(&self, p: &mut Painter) {
        let (_, radius, _) = self.plate.sizes();
        let r = self.rect;
        if self.plate == Plate::Notice {
            p.soft_shadow(r, radius, &NOTICE_SHADE, 1.);
        }
        plate_ground(p, r, radius);
        let cy = r.cy();
        for (bit, x, w) in &self.bits {
            let x = r.x + x;
            let mut words =
                |face, s: &str, c| p.text(face, TEXT, x, cy, s, c, (r.right() - x).min(w + 2.));
            match bit {
                Bit::Text(s) => {
                    words(Face::Semibold, s, WHITE);
                }
                Bit::Soft(s) => {
                    words(Face::Ui, s, PLATE_SOFT);
                }
                Bit::Mono(s) => {
                    words(Face::Mono, s, WHITE);
                }
                Bit::Swatch(colour) => swatch(p, x, cy, *colour),
                Bit::Dot(colour) => dot(p, x + 4., cy, 4., *colour),
                Bit::Icon(icon, c) => p.icon(icon, 14., x + 7., cy, *c),
                Bit::Action(s) => {
                    words(Face::Semibold, s, WHITE);
                    let line = whole(p, 1.);
                    let line = Rect::new(x - BIT_GAP - 1., cy - 6., line, 12.);
                    p.fill_a(line, WHITE, 0.22);
                }
            }
        }
    }
}

/// The dark ground of a plate with a faint light edge outside it, which parts it from a dark
/// desktop.
pub fn plate_ground(p: &mut Painter, r: Rect, radius: f32) {
    let t = whole(p, 1.);
    p.rbox_a(r.inset(-t), radius + t, WHITE, 0.16);
    p.rbox(r, radius, PLATE);
}

fn swatch(p: &mut Painter, x: f32, cy: f32, c: Rgb) {
    p.rbox(Rect::new(x, cy - 7., 14., 14.), 3., WHITE);
    p.rbox(Rect::new(x + 1., cy - 6., 12., 12.), 2., c);
}

// ---- The loupe ---------------------------------------------------------------------------------

/// The loupe's pixels: how many on a side, and how large each is shown.
pub const LOUPE_N: usize = 11;
pub const LOUPE_CELL: f32 = 12.;
const LOUPE_SIDE: f32 = LOUPE_CELL * LOUPE_N as f32;
const LOUPE_EDGE: f32 = 3.;
const LOUPE_FOOT: f32 = 30.;
const LOUPE_AWAY: f32 = 22.;
const LOUPE_SHADE: [Shade; 2] = [Shade::new(0., 8., 22., 0.45), Shade::new(0., 1., 3., 0.35)];

/// More than its shadow reaches past its plate on any side.
pub(crate) const LOUPE_ROOM: f32 = 46.;

/// The loupe laid out: the plate and the square of enlarged pixels on it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Loupe {
    pub plate: Rect,
    pub pixels: Rect,
}

impl Loupe {
    /// Right of and under the pointer, or on the side with room. None where the display is too
    /// small to hold it clear of the pointer.
    pub fn place(x: f32, y: f32, area: Rect) -> Option<Self> {
        let (w, h) = (
            LOUPE_SIDE + 2. * LOUPE_EDGE,
            LOUPE_SIDE + 2. * LOUPE_EDGE + LOUPE_FOOT,
        );
        let away = LOUPE_AWAY - LOUPE_EDGE;
        let side = |v: f32, size: f32, start: f32, end: f32| {
            if v + away + size <= end {
                Some(v + away)
            } else {
                Some(v - away - size).filter(|&at| at >= start)
            }
        };
        let plate = Rect::new(
            side(x, w, area.x, area.right())?.round(),
            side(y, h, area.y, area.bottom())?.round(),
            w,
            h,
        );
        Some(Self {
            plate,
            pixels: Rect::new(
                plate.x + LOUPE_EDGE,
                plate.y + LOUPE_EDGE,
                LOUPE_SIDE,
                LOUPE_SIDE,
            ),
        })
    }

    pub fn bounds(&self) -> Rect {
        soft_bounds(self.plate.inset(-1.), &LOUPE_SHADE)
    }

    /// Draws it: `pixel(column, row)` is the picture round the pointer, the middle one the pixel
    /// aimed at, whose colour and `position` stand under it.
    pub fn draw(&self, p: &mut Painter, pixel: impl Fn(usize, usize) -> Rgb, position: (i32, i32)) {
        self.draw_ground(p);
        self.draw_pixels(p, pixel, position);
    }

    /// The plate and its shadow, which are the same wherever it goes.
    pub fn draw_ground(&self, p: &mut Painter) {
        p.soft_shadow(self.plate, 9., &LOUPE_SHADE, 1.);
        plate_ground(p, self.plate, 9.);
    }

    /// Everything on the plate.
    pub fn draw_pixels(
        &self,
        p: &mut Painter,
        pixel: impl Fn(usize, usize) -> Rgb,
        position: (i32, i32),
    ) {
        let r = self.pixels;
        let old = p.clip(r);
        for row in 0..LOUPE_N {
            for column in 0..LOUPE_N {
                let (x, y) = (column as f32 * LOUPE_CELL, row as f32 * LOUPE_CELL);
                let cell = Rect::new(r.x + x, r.y + y, LOUPE_CELL, LOUPE_CELL);
                p.fill(cell, pixel(column, row));
            }
        }
        let t = whole(p, 1.);
        for k in 1..LOUPE_N {
            let at = k as f32 * LOUPE_CELL;
            p.fill_a(Rect::new(r.x + at, r.y, t, r.h), BLACK, 0.10);
            p.fill_a(Rect::new(r.x, r.y + at, r.w, t), BLACK, 0.10);
        }
        p.restore(old);
        p.round_off(r, 6., PLATE);
        let half = (LOUPE_N / 2) as f32 * LOUPE_CELL;
        let middle = Rect::new(r.x + half, r.y + half, LOUPE_CELL + t, LOUPE_CELL + t);
        border(p, middle, t, BLACK, 0.9);
        border(p, middle.inset(-t), t, WHITE, 1.);

        let cy = r.bottom() + LOUPE_EDGE + LOUPE_FOOT / 2.;
        let colour = pixel(LOUPE_N / 2, LOUPE_N / 2);
        let hex = format!("#{:02X}{:02X}{:02X}", colour[0], colour[1], colour[2]);
        let hex_w = p.measure(Face::Mono, TEXT, &hex);
        // A far display's coordinates are longer than the plate has room for: the space goes
        // first, then the swatch, which the ringed pixel shows as well.
        let (x, y) = position;
        let words = [
            (24., format!("{x}, {y}")),
            (24., format!("{x},{y}")),
            (4., format!("{x},{y}")),
        ];
        let room = r.w - 3. - 6. - hex_w;
        let fits =
            |p: &mut Painter, (at, s): &(f32, String)| at + p.measure(Face::Ui, 11., s) <= room;
        let at = words.iter().position(|w| fits(p, w)).unwrap_or(2);
        let (hex_x, position) = &words[at];
        if *hex_x > 14. {
            swatch(p, r.x + 4., cy, colour);
        }
        p.text(Face::Mono, TEXT, r.x + hex_x, cy, &hex, WHITE, hex_w + 2.);
        p.text_right(Face::Ui, 11., r.right() - 3., cy, position, PLATE_SOFT);
    }
}

// ---- The corner card ---------------------------------------------------------------------------

/// The most a card is wide and high, and the least, which holds its four actions and its tag.
pub const CARD_MAX: (f32, f32) = (232., 148.);
pub const CARD_MIN: (f32, f32) = (132., 72.);
const CARD_MARGIN: f32 = 16.;
const CARD_RADIUS: f32 = 6.;
const ON_CARD: f32 = 6.;
/// A quick action over a picture: its side and the step to the next.
pub const QUICK: f32 = 26.;
const QUICK_STEP: f32 = 30.;
const CARD_SHADE: [Shade; 2] = [Shade::new(0., 12., 32., 0.46), Shade::new(0., 2., 5., 0.34)];

/// The card a finished capture leaves in the corner: the picture itself, small.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CornerCard {
    /// The picture's rectangle. A capture much taller or wider than the card is cut to it.
    pub picture: Rect,
}

impl CornerCard {
    /// The card of a picture of `size` at the lower right of `work`, the display's work area.
    pub fn place(size: (u32, u32), work: Rect) -> Self {
        let (w, h) = (size.0.max(1) as f32, size.1.max(1) as f32);
        let k = (CARD_MAX.0 / w).min(CARD_MAX.1 / h);
        let (w, h) = (
            (w * k).max(CARD_MIN.0).round(),
            (h * k).max(CARD_MIN.1).round(),
        );
        Self {
            picture: Rect::new(
                (work.right() - CARD_MARGIN - w).round(),
                (work.bottom() - CARD_MARGIN - h).round(),
                w,
                h,
            ),
        }
    }

    pub fn bounds(&self) -> Rect {
        soft_bounds(self.picture.inset(-2.), &CARD_SHADE)
    }

    /// `tag` at the picture's lower left.
    pub fn tag(&self, tag: Tag) -> Tag {
        let r = self.picture;
        let h = tag.rect.h;
        tag.at(r.x + ON_CARD, r.bottom() - ON_CARD - h)
    }

    /// The rectangles of `n` quick actions at the picture's upper right, from the left.
    pub fn actions(&self, n: usize) -> Vec<Rect> {
        quick_actions(self.picture, n)
    }

    /// Draws the card's shadow and edge, and the picture on it by `paint`, which gets its
    /// rectangle and the radius of its corners (`Painter::image` takes both).
    pub fn draw(&self, p: &mut Painter, paint: impl FnOnce(&mut Painter, Rect, f32)) {
        let r = self.picture;
        let t = whole(p, 1.);
        p.soft_shadow(r, CARD_RADIUS, &CARD_SHADE, 1.);
        p.rbox_a(r.inset(-2. * t), CARD_RADIUS + 2. * t, BLACK, 0.30);
        p.rbox(r.inset(-t), CARD_RADIUS + t, WHITE);
        let old = p.clip(r);
        paint(p, r, CARD_RADIUS);
        p.restore(old);
    }
}

/// The places of `n` quick actions at the upper right of a picture: a card's, a pin's.
pub fn quick_actions(picture: Rect, n: usize) -> Vec<Rect> {
    let start = picture.right() - ON_CARD - QUICK - n.saturating_sub(1) as f32 * QUICK_STEP;
    (0..n)
        .map(|i| {
            Rect::new(
                start + i as f32 * QUICK_STEP,
                picture.y + ON_CARD,
                QUICK,
                QUICK,
            )
        })
        .collect()
}

/// Draws a quick action: a white icon on a dark plate, darker under the pointer.
pub fn draw_quick(p: &mut Painter, r: Rect, icon: &str, hot: bool) {
    p.rbox_a(r, 6., PLATE, if hot { 0.94 } else { 0.76 });
    p.icon(icon, 14., r.cx(), r.cy(), WHITE);
}

/// The tick of a notice or a card that says something is done.
pub fn done() -> Bit {
    Bit::Icon(mdshared_ui::glyph::CHECK, FRAME)
}

#[cfg(test)]
#[path = "marks_tests.rs"]
mod tests;
