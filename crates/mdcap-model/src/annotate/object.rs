//! Annotation objects: what each tool leaves behind, in the picture's own pixels.
//!
//! Every coordinate here is in pixels of the captured picture, with its origin at the picture's
//! top-left corner, as `f32` so that a smoothed pen stroke or a dragged handle keeps its fraction.
//! The overlay and the editor convert from their own pixels with their zoom and pan; nothing here
//! knows about displays.
//!
//! An object is plain data with geometry around it: its bounds, whether a point hits it, its
//! handles and what dragging one does, moving and recolouring. Drawing is in `mdcap-draw`; the
//! text form is in `format`; changes that can be undone go through `doc::Document`.

use crate::geom::Rect;
use crate::select::Handle;

/// The largest coordinate an object may have, in either direction. Values past it are refused
/// when a file is read and clamped when a drag would cross it, so no arithmetic overflows.
pub const LIMIT: f32 = 1_000_000.0;

/// A point in the picture's pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct P {
    /// The distance right of the picture's left edge.
    pub x: f32,
    /// The distance down from the picture's top edge.
    pub y: f32,
}

impl P {
    /// A point at `x`, `y`.
    pub const fn new(x: f32, y: f32) -> P {
        P { x, y }
    }

    /// The straight distance to another point.
    pub fn dist(self, other: P) -> f32 {
        (other.x - self.x).hypot(other.y - self.y)
    }

    /// The point moved by `dx`, `dy`, kept inside [`LIMIT`].
    pub fn moved(self, dx: f32, dy: f32) -> P {
        P::new(clamp(self.x + dx), clamp(self.y + dy))
    }

    /// The point halfway to another.
    pub fn mid(self, other: P) -> P {
        P::new((self.x + other.x) / 2.0, (self.y + other.y) / 2.0)
    }

    /// Whether both coordinates are finite and inside [`LIMIT`].
    pub fn is_sane(self) -> bool {
        sane(self.x) && sane(self.y)
    }
}

/// A rectangle in the picture's pixels, with a size that is never negative.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Frame {
    /// The left edge.
    pub x: f32,
    /// The top edge.
    pub y: f32,
    /// The width; never negative.
    pub w: f32,
    /// The height; never negative.
    pub h: f32,
}

impl Frame {
    /// A frame at `x`, `y` with the size `w` by `h`; a negative size is taken as zero.
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Frame {
        Frame {
            x,
            y,
            w: w.max(0.0),
            h: h.max(0.0),
        }
    }

    /// The frame with `a` and `b` as opposite corners, in either order.
    pub fn from_points(a: P, b: P) -> Frame {
        Frame::new(
            a.x.min(b.x),
            a.y.min(b.y),
            (a.x - b.x).abs(),
            (a.y - b.y).abs(),
        )
    }

    /// The frame of a whole-pixel rectangle.
    pub fn from_rect(r: Rect) -> Frame {
        Frame::new(r.x as f32, r.y as f32, r.w as f32, r.h as f32)
    }

    /// The smallest whole-pixel rectangle covering this frame.
    pub fn cover(self) -> Rect {
        let x0 = self.x.floor();
        let y0 = self.y.floor();
        let x1 = self.right().ceil();
        let y1 = self.bottom().ceil();
        Rect::new(x0 as i32, y0 as i32, (x1 - x0) as i32, (y1 - y0) as i32)
    }

    /// The x coordinate of the right edge.
    pub fn right(self) -> f32 {
        self.x + self.w
    }

    /// The y coordinate of the bottom edge.
    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    /// The centre.
    pub fn centre(self) -> P {
        P::new(self.x + self.w / 2.0, self.y + self.h / 2.0)
    }

    /// Whether the point is inside, edges included.
    pub fn contains(self, at: P) -> bool {
        at.x >= self.x && at.x <= self.right() && at.y >= self.y && at.y <= self.bottom()
    }

    /// The frame grown by `d` on every side (shrunk when `d` is negative, never below zero).
    pub fn grow(self, d: f32) -> Frame {
        Frame::new(self.x - d, self.y - d, self.w + 2.0 * d, self.h + 2.0 * d)
    }

    /// The smallest frame covering both.
    pub fn union(self, other: Frame) -> Frame {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Frame::new(
            x,
            y,
            self.right().max(other.right()) - x,
            self.bottom().max(other.bottom()) - y,
        )
    }

    /// The smallest frame covering every point, or `None` for no points.
    pub fn around(points: &[P]) -> Option<Frame> {
        let first = *points.first()?;
        let mut f = Frame::new(first.x, first.y, 0.0, 0.0);
        for &p in &points[1..] {
            f = f.union(Frame::new(p.x, p.y, 0.0, 0.0));
        }
        Some(f)
    }

    /// The frame moved by `dx`, `dy`.
    pub fn moved(self, dx: f32, dy: f32) -> Frame {
        Frame::new(clamp(self.x + dx), clamp(self.y + dy), self.w, self.h)
    }

    /// The four corners, clockwise from the top left.
    pub fn corners(self) -> [P; 4] {
        [
            P::new(self.x, self.y),
            P::new(self.right(), self.y),
            P::new(self.right(), self.bottom()),
            P::new(self.x, self.bottom()),
        ]
    }

    /// Where the handle of one side or corner sits.
    pub fn handle_at(self, handle: Handle) -> P {
        let (cx, cy) = (self.x + self.w / 2.0, self.y + self.h / 2.0);
        match handle {
            Handle::N => P::new(cx, self.y),
            Handle::NE => P::new(self.right(), self.y),
            Handle::E => P::new(self.right(), cy),
            Handle::SE => P::new(self.right(), self.bottom()),
            Handle::S => P::new(cx, self.bottom()),
            Handle::SW => P::new(self.x, self.bottom()),
            Handle::W => P::new(self.x, cy),
            Handle::NW => P::new(self.x, self.y),
        }
    }

    /// The frame with the edges a handle moves taken to `to`. Dragging past the opposite edge
    /// flips the frame, as dragging a new one would.
    pub fn drag_handle(self, handle: Handle, to: P) -> Frame {
        let to = P::new(clamp(to.x), clamp(to.y));
        let (mut x0, mut y0, mut x1, mut y1) = (self.x, self.y, self.right(), self.bottom());
        match handle {
            Handle::N | Handle::NE | Handle::NW => y0 = to.y,
            Handle::S | Handle::SE | Handle::SW => y1 = to.y,
            _ => {}
        }
        match handle {
            Handle::W | Handle::NW | Handle::SW => x0 = to.x,
            Handle::E | Handle::NE | Handle::SE => x1 = to.x,
            _ => {}
        }
        Frame::from_points(P::new(x0, y0), P::new(x1, y1))
    }

    /// Where `p` lands when this frame is stretched onto `to`.
    pub fn map(self, p: P, to: Frame) -> P {
        let fx = if self.w > 0.0 {
            (p.x - self.x) / self.w
        } else {
            0.5
        };
        let fy = if self.h > 0.0 {
            (p.y - self.y) / self.h
        } else {
            0.5
        };
        P::new(to.x + fx * to.w, to.y + fy * to.h)
    }

    /// Whether every value is finite and inside [`LIMIT`].
    pub fn is_sane(self) -> bool {
        sane(self.x) && sane(self.y) && sane(self.w) && sane(self.h)
    }
}

const HANDLES: [Handle; 8] = [
    Handle::NW,
    Handle::N,
    Handle::NE,
    Handle::E,
    Handle::SE,
    Handle::S,
    Handle::SW,
    Handle::W,
];

/// A colour with straight (not premultiplied) alpha.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub struct Colour {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
    /// Opacity: 0 is invisible, 255 opaque.
    pub a: u8,
}

impl Colour {
    /// An opaque colour from `0xRRGGBB`.
    pub const fn rgb(hex: u32) -> Colour {
        Colour {
            r: (hex >> 16) as u8,
            g: (hex >> 8) as u8,
            b: hex as u8,
            a: 255,
        }
    }

    /// The same colour at another opacity.
    pub const fn with_alpha(self, a: u8) -> Colour {
        Colour { a, ..self }
    }

    /// `#rrggbb`, or `#rrggbbaa` when it is not opaque.
    pub fn to_hex(self) -> String {
        if self.a == 255 {
            format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        } else {
            format!("#{:02x}{:02x}{:02x}{:02x}", self.r, self.g, self.b, self.a)
        }
    }

    /// Reads `#rrggbb` or `#rrggbbaa`, in either case. Anything else is `None`.
    pub fn parse(text: &str) -> Option<Colour> {
        let hex = text.strip_prefix('#')?;
        if !(hex.len() == 6 || hex.len() == 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
        Some(Colour {
            r: byte(0)?,
            g: byte(2)?,
            b: byte(4)?,
            a: if hex.len() == 8 { byte(6)? } else { 255 },
        })
    }
}

/// How a line is drawn along its length.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub enum Dash {
    /// One unbroken line.
    #[default]
    Solid,
    /// Dashes three widths long.
    Dashed,
    /// Dots one width apart.
    Dotted,
}

/// The end of an arrow.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub enum Head {
    /// A filled triangle.
    #[default]
    Filled,
    /// Two strokes, like a chevron.
    Open,
    /// A filled dot.
    Dot,
}

/// The face of a text, step note or callout.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub enum Face {
    /// The interface face.
    #[default]
    Sans,
    /// The interface face, semibold.
    Bold,
    /// The fixed-width face.
    Mono,
}

/// What sits behind or round a text so that it reads on any picture.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub enum Plate {
    /// Nothing.
    #[default]
    None,
    /// A rounded plate of this colour behind the text.
    Back(Colour),
    /// An outline of this colour round each letter.
    Outline(Colour),
}

/// How a redaction replaces the pixels under it.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub enum Redaction {
    /// One colour: the only one that is certain, so it is offered first.
    #[default]
    Solid,
    /// Large blocks of one colour each.
    Pixelate,
    /// A smooth blur made from very few samples.
    Blur,
}

/// An arrow from a tail to a head, straight or bent.
#[derive(Clone, Debug, PartialEq)]
pub struct Arrow {
    /// The tail.
    pub from: P,
    /// The point of the head.
    pub to: P,
    /// How far the middle is pushed off the straight line, to the left of the direction of
    /// travel; zero is straight.
    pub bend: f32,
    /// The colour.
    pub colour: Colour,
    /// The line width.
    pub width: f32,
    /// The head's shape.
    pub head: Head,
    /// A soft shadow under it.
    pub shadow: bool,
}

/// A straight line.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// One end.
    pub from: P,
    /// The other end.
    pub to: P,
    /// The colour.
    pub colour: Colour,
    /// The line width.
    pub width: f32,
    /// Solid, dashed or dotted.
    pub dash: Dash,
}

/// A rectangle or an ellipse inside a frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Boxed {
    /// Where it is.
    pub frame: Frame,
    /// The outline's colour, or no outline.
    pub outline: Option<Colour>,
    /// The fill's colour, or no fill.
    pub fill: Option<Colour>,
    /// The outline's width.
    pub width: f32,
    /// The corner radius; ellipses ignore it.
    pub radius: f32,
    /// Solid, dashed or dotted outline; ellipses are always solid.
    pub dash: Dash,
}

/// A pen or highlighter stroke.
#[derive(Clone, Debug, PartialEq)]
pub struct Stroke {
    /// The points along the stroke, smoothed when it was drawn.
    pub points: Vec<P>,
    /// The colour.
    pub colour: Colour,
    /// The width.
    pub width: f32,
}

/// A text placed on the picture.
#[derive(Clone, Debug, PartialEq)]
pub struct Text {
    /// The top-left corner of the first line.
    pub at: P,
    /// The text; `\n` breaks lines.
    pub text: String,
    /// The colour of the letters.
    pub colour: Colour,
    /// The size in pixels of the picture.
    pub size: f32,
    /// The face.
    pub face: Face,
    /// A plate behind or an outline round the letters.
    pub plate: Plate,
    /// The width and height of the laid-out text, as the drawing crate measured it last. The
    /// model has no fonts, so hit testing and bounds use this.
    pub extent: (f32, f32),
}

/// A numbered marker.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    /// The centre of the disc.
    pub at: P,
    /// The number shown.
    pub number: u32,
    /// The disc's colour; the number is white or black, whichever reads better.
    pub colour: Colour,
    /// The disc's radius.
    pub radius: f32,
    /// Where a pointer from the disc ends, if it has one.
    pub pointer: Option<P>,
    /// A note beside the disc; empty for none.
    pub note: String,
    /// The note's laid-out size, as for [`Text::extent`].
    pub note_extent: (f32, f32),
}

/// A speech bubble with a pointer.
#[derive(Clone, Debug, PartialEq)]
pub struct Callout {
    /// The bubble.
    pub frame: Frame,
    /// Where the pointer ends.
    pub tip: P,
    /// The text inside, wrapped to the bubble.
    pub text: String,
    /// The bubble's colour.
    pub fill: Colour,
    /// The text's colour.
    pub colour: Colour,
    /// The text's size.
    pub size: f32,
}

/// A part of the picture that is replaced on the way out.
#[derive(Clone, Debug, PartialEq)]
pub struct Redact {
    /// The part replaced.
    pub frame: Frame,
    /// How.
    pub style: Redaction,
    /// From 1 (lightest that is still safe) to 10 (strongest). For solid it is not used.
    pub strength: u8,
    /// The colour of a solid redaction.
    pub colour: Colour,
}

/// Everything dimmed except one rectangle or ellipse.
#[derive(Clone, Debug, PartialEq)]
pub struct Spotlight {
    /// What stays bright.
    pub frame: Frame,
    /// An ellipse instead of a rectangle.
    pub oval: bool,
    /// How dark the rest gets: 0 not at all, 255 black.
    pub dim: u8,
}

/// An enlarged copy of a part of the picture.
#[derive(Clone, Debug, PartialEq)]
pub struct Magnifier {
    /// The part enlarged.
    pub source: Frame,
    /// The centre of the enlarged copy.
    pub at: P,
    /// How many times larger, at least 1.
    pub zoom: f32,
    /// A circle instead of a rectangle.
    pub round: bool,
    /// The colour of its border and of the source's outline.
    pub colour: Colour,
}

/// A measurement labelled in pixels.
#[derive(Clone, Debug, PartialEq)]
pub enum Measure {
    /// A distance and an angle between two points.
    Distance {
        /// The start.
        from: P,
        /// The end.
        to: P,
        /// The colour.
        colour: Colour,
    },
    /// The size of a rectangle.
    Area {
        /// The rectangle.
        frame: Frame,
        /// The colour.
        colour: Colour,
    },
}

/// What an object is.
#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    /// See [`Arrow`].
    Arrow(Arrow),
    /// See [`Line`].
    Line(Line),
    /// A rectangle; see [`Boxed`].
    Rectangle(Boxed),
    /// An ellipse; see [`Boxed`].
    Ellipse(Boxed),
    /// A pen stroke; see [`Stroke`].
    Pen(Stroke),
    /// A highlighter stroke, drawn multiplied; see [`Stroke`].
    Highlighter(Stroke),
    /// See [`Text`].
    Text(Text),
    /// See [`Step`].
    Step(Step),
    /// See [`Callout`].
    Callout(Callout),
    /// See [`Redact`].
    Redact(Redact),
    /// See [`Spotlight`].
    Spotlight(Spotlight),
    /// See [`Magnifier`].
    Magnifier(Magnifier),
    /// See [`Measure`].
    Measure(Measure),
}

/// The id of an object within its document; never reused there.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub struct ObjId(pub u32);

/// An object of a document.
#[derive(Clone, Debug, PartialEq)]
pub struct Object {
    /// Its id.
    pub id: ObjId,
    /// What it is.
    pub shape: Shape,
    /// Fields a newer version wrote that this one does not know, kept for writing back.
    pub extra: Vec<String>,
}

/// A handle of an object: one of its points, or a side or corner of its frame.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum Grip {
    /// The start of an arrow, line or distance.
    From,
    /// The end of an arrow, line or distance.
    To,
    /// The middle of an arrow, which bends it.
    Bend,
    /// A callout's tip, a step's pointer, or a magnifier's enlarged copy.
    Tip,
    /// A side or corner of the object's frame.
    Frame(Handle),
}

impl Shape {
    /// The word that names the kind in the text format and the interface.
    pub fn kind(&self) -> &'static str {
        match self {
            Shape::Arrow(_) => "arrow",
            Shape::Line(_) => "line",
            Shape::Rectangle(_) => "rectangle",
            Shape::Ellipse(_) => "ellipse",
            Shape::Pen(_) => "pen",
            Shape::Highlighter(_) => "highlighter",
            Shape::Text(_) => "text",
            Shape::Step(_) => "step",
            Shape::Callout(_) => "callout",
            Shape::Redact(_) => "redact",
            Shape::Spotlight(_) => "spotlight",
            Shape::Magnifier(_) => "magnifier",
            Shape::Measure(_) => "measure",
        }
    }

    /// Whether the object replaces pixels on the way out.
    pub fn is_redaction(&self) -> bool {
        matches!(self, Shape::Redact(_))
    }

    /// The smallest frame covering everything the object draws, line widths, arrow heads,
    /// pointers and labels included where the model knows their size. A measure's label is
    /// drawn beside it and is not included.
    pub fn bounds(&self) -> Frame {
        match self {
            Shape::Arrow(a) => {
                let mid = arrow_control(a);
                Frame::around(&[a.from, a.to, mid])
                    .unwrap_or_default()
                    .grow(a.width * 2.5 + 2.0)
            }
            Shape::Line(l) => Frame::from_points(l.from, l.to).grow(l.width / 2.0 + 1.0),
            Shape::Rectangle(b) | Shape::Ellipse(b) => b.frame.grow(if b.outline.is_some() {
                b.width / 2.0
            } else {
                0.0
            }),
            Shape::Pen(s) | Shape::Highlighter(s) => Frame::around(&s.points)
                .unwrap_or_default()
                .grow(s.width / 2.0 + 1.0),
            Shape::Text(t) => text_frame(t),
            Shape::Step(s) => {
                let mut f = Frame::new(s.at.x, s.at.y, 0.0, 0.0).grow(s.radius + 1.0);
                if let Some(p) = s.pointer {
                    f = f.union(Frame::new(p.x, p.y, 0.0, 0.0).grow((s.radius * 0.25).max(3.0)));
                }
                if let Some(note) = step_note_frame(s) {
                    f = f.union(note);
                }
                f
            }
            // Room for the shadow under the bubble.
            Shape::Callout(c) => c
                .frame
                .union(Frame::new(c.tip.x, c.tip.y, 0.0, 0.0))
                .grow(3.0),
            Shape::Redact(r) => r.frame,
            Shape::Spotlight(s) => s.frame,
            Shape::Magnifier(m) => m.source.union(magnified(m)).grow(2.0),
            Shape::Measure(Measure::Distance { from, to, .. }) => {
                Frame::from_points(*from, *to).grow(6.0)
            }
            Shape::Measure(Measure::Area { frame, .. }) => frame.grow(1.0),
        }
    }

    /// Whether `at` touches the object, allowing `slack` pixels round thin lines.
    ///
    /// Filled things (a filled box, text, a step's disc, a callout, a redaction, a magnifier's
    /// copy) are hit anywhere inside; outlines and lines only near the line. A spotlight is hit
    /// on its edge, so that clicking in the bright part still reaches what is under it.
    pub fn hit(&self, at: P, slack: f32) -> bool {
        match self {
            Shape::Arrow(a) => {
                let pts = arrow_points(a, 24);
                near_polyline(&pts, at, a.width / 2.0 + slack)
            }
            Shape::Line(l) => near_segment(l.from, l.to, at) <= l.width / 2.0 + slack,
            Shape::Rectangle(b) => {
                (b.fill.is_some() && b.frame.contains(at))
                    || near_rect_edge(b.frame, at) <= b.width / 2.0 + slack
            }
            Shape::Ellipse(b) => {
                let inside = ellipse_value(b.frame, at) <= 1.0;
                (b.fill.is_some() && inside) || near_ellipse(b.frame, at) <= b.width / 2.0 + slack
            }
            Shape::Pen(s) | Shape::Highlighter(s) => {
                near_polyline(&s.points, at, s.width / 2.0 + slack)
            }
            Shape::Text(t) => text_frame(t).grow(slack).contains(at),
            Shape::Step(s) => {
                s.at.dist(at) <= s.radius + slack
                    || s.pointer
                        .is_some_and(|p| near_segment(s.at, p, at) <= 1.5 + slack)
                    || step_note_frame(s).is_some_and(|f| f.grow(slack).contains(at))
            }
            Shape::Callout(c) => {
                c.frame.grow(slack).contains(at)
                    || near_segment(c.frame.centre(), c.tip, at) <= 2.0 + slack
            }
            Shape::Redact(r) => r.frame.grow(slack).contains(at),
            Shape::Spotlight(s) => {
                if s.oval {
                    near_ellipse(s.frame, at) <= 2.0 + slack
                } else {
                    near_rect_edge(s.frame, at) <= 2.0 + slack
                }
            }
            Shape::Magnifier(m) => {
                magnified(m).grow(slack).contains(at) || near_rect_edge(m.source, at) <= 1.0 + slack
            }
            Shape::Measure(Measure::Distance { from, to, .. }) => {
                near_segment(*from, *to, at) <= 2.0 + slack
            }
            Shape::Measure(Measure::Area { frame, .. }) => {
                near_rect_edge(*frame, at) <= 2.0 + slack
            }
        }
    }

    /// The handles drawn on a selected object and where each sits.
    pub fn grips(&self) -> Vec<(Grip, P)> {
        let frame = |f: Frame| {
            HANDLES
                .iter()
                .map(move |&h| (Grip::Frame(h), f.handle_at(h)))
        };
        match self {
            Shape::Arrow(a) => vec![
                (Grip::From, a.from),
                (Grip::Bend, arrow_middle(a)),
                (Grip::To, a.to),
            ],
            Shape::Line(l) => vec![(Grip::From, l.from), (Grip::To, l.to)],
            Shape::Measure(Measure::Distance { from, to, .. }) => {
                vec![(Grip::From, *from), (Grip::To, *to)]
            }
            Shape::Rectangle(b) | Shape::Ellipse(b) => frame(b.frame).collect(),
            Shape::Redact(r) => frame(r.frame).collect(),
            Shape::Spotlight(s) => frame(s.frame).collect(),
            Shape::Measure(Measure::Area { frame: f, .. }) => frame(*f).collect(),
            Shape::Pen(s) | Shape::Highlighter(s) => Frame::around(&s.points)
                .map(|f| frame(f).collect())
                .unwrap_or_default(),
            Shape::Callout(c) => {
                let mut v: Vec<_> = frame(c.frame).collect();
                v.push((Grip::Tip, c.tip));
                v
            }
            Shape::Magnifier(m) => {
                let mut v: Vec<_> = frame(m.source).collect();
                v.push((Grip::Tip, m.at));
                v
            }
            Shape::Step(s) => s.pointer.map(|p| vec![(Grip::Tip, p)]).unwrap_or_default(),
            Shape::Text(_) => Vec::new(),
        }
    }

    /// The handle within `slack` pixels of `at`, the nearest when several are.
    pub fn grip_at(&self, at: P, slack: f32) -> Option<Grip> {
        self.grips()
            .into_iter()
            .map(|(g, p)| (g, p.dist(at)))
            .filter(|&(_, d)| d <= slack)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(g, _)| g)
    }

    /// The object with one handle dragged to `to`. A handle the object does not have changes
    /// nothing. Frame handles of a stroke stretch every point of it.
    pub fn drag_grip(&self, grip: Grip, to: P) -> Shape {
        let to = P::new(clamp(to.x), clamp(to.y));
        let mut s = self.clone();
        match (&mut s, grip) {
            (Shape::Arrow(a), Grip::From) => a.from = to,
            (Shape::Arrow(a), Grip::To) => a.to = to,
            (Shape::Arrow(a), Grip::Bend) => a.bend = bend_through(a.from, a.to, to),
            (Shape::Line(l), Grip::From) => l.from = to,
            (Shape::Line(l), Grip::To) => l.to = to,
            (Shape::Measure(Measure::Distance { from, .. }), Grip::From) => *from = to,
            (Shape::Measure(Measure::Distance { to: end, .. }), Grip::To) => *end = to,
            (Shape::Rectangle(b) | Shape::Ellipse(b), Grip::Frame(h)) => {
                b.frame = b.frame.drag_handle(h, to)
            }
            (Shape::Redact(r), Grip::Frame(h)) => r.frame = r.frame.drag_handle(h, to),
            (Shape::Spotlight(sp), Grip::Frame(h)) => sp.frame = sp.frame.drag_handle(h, to),
            (Shape::Measure(Measure::Area { frame, .. }), Grip::Frame(h)) => {
                *frame = frame.drag_handle(h, to)
            }
            (Shape::Pen(st) | Shape::Highlighter(st), Grip::Frame(h)) => {
                if let Some(old) = Frame::around(&st.points) {
                    let new = old.drag_handle(h, to);
                    for p in &mut st.points {
                        *p = old.map(*p, new);
                    }
                }
            }
            (Shape::Callout(c), Grip::Frame(h)) => c.frame = c.frame.drag_handle(h, to),
            (Shape::Callout(c), Grip::Tip) => c.tip = to,
            (Shape::Magnifier(m), Grip::Frame(h)) => m.source = m.source.drag_handle(h, to),
            (Shape::Magnifier(m), Grip::Tip) => m.at = to,
            (Shape::Step(st), Grip::Tip) if st.pointer.is_some() => st.pointer = Some(to),
            _ => {}
        }
        s
    }

    /// The object moved by `dx`, `dy`. A magnifier moves its source and its copy together.
    pub fn moved(&self, dx: f32, dy: f32) -> Shape {
        let mut s = self.clone();
        match &mut s {
            Shape::Arrow(a) => {
                a.from = a.from.moved(dx, dy);
                a.to = a.to.moved(dx, dy);
            }
            Shape::Line(l) => {
                l.from = l.from.moved(dx, dy);
                l.to = l.to.moved(dx, dy);
            }
            Shape::Rectangle(b) | Shape::Ellipse(b) => b.frame = b.frame.moved(dx, dy),
            Shape::Pen(st) | Shape::Highlighter(st) => {
                for p in &mut st.points {
                    *p = p.moved(dx, dy);
                }
            }
            Shape::Text(t) => t.at = t.at.moved(dx, dy),
            Shape::Step(st) => {
                st.at = st.at.moved(dx, dy);
                st.pointer = st.pointer.map(|p| p.moved(dx, dy));
            }
            Shape::Callout(c) => {
                c.frame = c.frame.moved(dx, dy);
                c.tip = c.tip.moved(dx, dy);
            }
            Shape::Redact(r) => r.frame = r.frame.moved(dx, dy),
            Shape::Spotlight(sp) => sp.frame = sp.frame.moved(dx, dy),
            Shape::Magnifier(m) => {
                m.source = m.source.moved(dx, dy);
                m.at = m.at.moved(dx, dy);
            }
            Shape::Measure(Measure::Distance { from, to, .. }) => {
                *from = from.moved(dx, dy);
                *to = to.moved(dx, dy);
            }
            Shape::Measure(Measure::Area { frame, .. }) => *frame = frame.moved(dx, dy),
        }
        s
    }

    /// The object's main colour: the line, the letters, the disc, the bubble. A redaction's is
    /// its solid colour; a spotlight has none.
    pub fn colour(&self) -> Option<Colour> {
        Some(match self {
            Shape::Arrow(a) => a.colour,
            Shape::Line(l) => l.colour,
            Shape::Rectangle(b) | Shape::Ellipse(b) => b.outline.or(b.fill)?,
            Shape::Pen(s) | Shape::Highlighter(s) => s.colour,
            Shape::Text(t) => t.colour,
            Shape::Step(s) => s.colour,
            Shape::Callout(c) => c.fill,
            Shape::Redact(r) => r.colour,
            Shape::Spotlight(_) => return None,
            Shape::Magnifier(m) => m.colour,
            Shape::Measure(Measure::Distance { colour, .. } | Measure::Area { colour, .. }) => {
                *colour
            }
        })
    }

    /// The object recoloured. A box keeps a missing outline or fill missing and changes the
    /// ones it has; a fill keeps its own opacity. A highlighter keeps its own opacity too.
    pub fn recoloured(&self, c: Colour) -> Shape {
        let mut s = self.clone();
        match &mut s {
            Shape::Arrow(a) => a.colour = c,
            Shape::Line(l) => l.colour = c,
            Shape::Rectangle(b) | Shape::Ellipse(b) => {
                if let Some(o) = &mut b.outline {
                    *o = c;
                }
                if let Some(f) = &mut b.fill {
                    *f = c.with_alpha(f.a);
                }
            }
            Shape::Pen(st) => st.colour = c,
            Shape::Highlighter(st) => st.colour = c.with_alpha(st.colour.a),
            Shape::Text(t) => t.colour = c,
            Shape::Step(st) => st.colour = c,
            Shape::Callout(cl) => cl.fill = c,
            Shape::Redact(r) => r.colour = c,
            Shape::Spotlight(_) => {}
            Shape::Magnifier(m) => m.colour = c,
            Shape::Measure(Measure::Distance { colour, .. } | Measure::Area { colour, .. }) => {
                *colour = c
            }
        }
        s
    }

    /// Whether every coordinate and size is finite and inside [`LIMIT`], and every size is
    /// positive where it must be. The text format refuses objects that are not.
    pub fn is_sane(&self) -> bool {
        let width = |w: f32| w.is_finite() && w > 0.0 && w <= 1000.0;
        match self {
            Shape::Arrow(a) => a.from.is_sane() && a.to.is_sane() && sane(a.bend) && width(a.width),
            Shape::Line(l) => l.from.is_sane() && l.to.is_sane() && width(l.width),
            Shape::Rectangle(b) | Shape::Ellipse(b) => {
                b.frame.is_sane() && width(b.width) && b.radius.is_finite() && b.radius >= 0.0
            }
            Shape::Pen(s) | Shape::Highlighter(s) => {
                !s.points.is_empty()
                    && s.points.len() <= MAX_POINTS
                    && s.points.iter().all(|p| p.is_sane())
                    && width(s.width)
            }
            Shape::Text(t) => {
                t.at.is_sane() && width(t.size) && sane(t.extent.0) && sane(t.extent.1)
            }
            Shape::Step(s) => {
                s.at.is_sane()
                    && width(s.radius)
                    && s.pointer.is_none_or(|p| p.is_sane())
                    && sane(s.note_extent.0)
                    && sane(s.note_extent.1)
            }
            Shape::Callout(c) => c.frame.is_sane() && c.tip.is_sane() && width(c.size),
            Shape::Redact(r) => r.frame.is_sane() && (1..=10).contains(&r.strength),
            Shape::Spotlight(s) => s.frame.is_sane(),
            Shape::Magnifier(m) => {
                m.source.is_sane()
                    && m.at.is_sane()
                    && m.zoom.is_finite()
                    && (1.0..=16.0).contains(&m.zoom)
            }
            Shape::Measure(Measure::Distance { from, to, .. }) => from.is_sane() && to.is_sane(),
            Shape::Measure(Measure::Area { frame, .. }) => frame.is_sane(),
        }
    }
}

/// The most points a stroke keeps; a longer one is thinned when it is finished.
pub const MAX_POINTS: usize = 4096;

/// The frame of the enlarged copy of a magnifier.
pub fn magnified(m: &Magnifier) -> Frame {
    let (w, h) = (m.source.w * m.zoom, m.source.h * m.zoom);
    Frame::new(m.at.x - w / 2.0, m.at.y - h / 2.0, w, h)
}

/// The frame a text covers, its plate included.
pub fn text_frame(t: &Text) -> Frame {
    let pad = match t.plate {
        Plate::None => 0.0,
        Plate::Back(_) => t.size * 0.3,
        Plate::Outline(_) => t.size * 0.12,
    };
    Frame::new(t.at.x, t.at.y, t.extent.0, t.extent.1).grow(pad)
}

/// The frame of a step's note, which sits right of the disc, or `None` without a note.
pub fn step_note_frame(s: &Step) -> Option<Frame> {
    if s.note.is_empty() {
        return None;
    }
    let pad = s.radius * 0.35;
    Some(
        Frame::new(
            s.at.x + s.radius + pad,
            s.at.y - s.note_extent.1 / 2.0,
            s.note_extent.0,
            s.note_extent.1,
        )
        .grow(pad),
    )
}

/// The control point of an arrow's quadratic curve (the tail, the head and this point
/// define it). A straight arrow's is its middle.
pub fn arrow_control(a: &Arrow) -> P {
    let mid = a.from.mid(a.to);
    let (nx, ny) = left_normal(a.from, a.to);
    // The curve passes through the middle handle at t = 0.5, which is halfway to the control
    // point, so the control point sits twice as far off the line.
    P::new(mid.x + nx * a.bend * 2.0, mid.y + ny * a.bend * 2.0)
}

/// Where the arrow's middle handle sits: on the curve, halfway along.
pub fn arrow_middle(a: &Arrow) -> P {
    let mid = a.from.mid(a.to);
    let (nx, ny) = left_normal(a.from, a.to);
    P::new(mid.x + nx * a.bend, mid.y + ny * a.bend)
}

/// `n + 1` points along the arrow's line, tail first.
pub fn arrow_points(a: &Arrow, n: usize) -> Vec<P> {
    if a.bend == 0.0 || n < 2 {
        return vec![a.from, a.to];
    }
    let c = arrow_control(a);
    (0..=n)
        .map(|i| {
            let t = i as f32 / n as f32;
            let u = 1.0 - t;
            P::new(
                u * u * a.from.x + 2.0 * u * t * c.x + t * t * a.to.x,
                u * u * a.from.y + 2.0 * u * t * c.y + t * t * a.to.y,
            )
        })
        .collect()
}

/// The direction the arrow points at its head, as a unit vector; `(1, 0)` for a zero-length
/// arrow.
pub fn arrow_direction(a: &Arrow) -> (f32, f32) {
    let c = arrow_control(a);
    let (dx, dy) = (a.to.x - c.x, a.to.y - c.y);
    let len = dx.hypot(dy);
    if len > 1e-3 {
        return (dx / len, dy / len);
    }
    let (dx, dy) = (a.to.x - a.from.x, a.to.y - a.from.y);
    let len = dx.hypot(dy);
    if len > 1e-3 {
        (dx / len, dy / len)
    } else {
        (1.0, 0.0)
    }
}

/// The bend that makes the arrow's middle pass through `through`.
fn bend_through(from: P, to: P, through: P) -> f32 {
    let mid = from.mid(to);
    let (nx, ny) = left_normal(from, to);
    let b = (through.x - mid.x) * nx + (through.y - mid.y) * ny;
    if b.abs() < 2.0 { 0.0 } else { clamp(b) }
}

/// The unit vector to the left of the direction from `a` to `b` (on screen, y down), or
/// `(0, -1)` for two equal points.
fn left_normal(a: P, b: P) -> (f32, f32) {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let len = dx.hypot(dy);
    if len < 1e-6 {
        (0.0, -1.0)
    } else {
        (dy / len, -dx / len)
    }
}

/// The distance from `p` to the segment `a`–`b`.
pub fn near_segment(a: P, b: P, p: P) -> f32 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let len2 = dx * dx + dy * dy;
    if len2 <= f32::EPSILON {
        return a.dist(p);
    }
    let t = (((p.x - a.x) * dx + (p.y - a.y) * dy) / len2).clamp(0.0, 1.0);
    P::new(a.x + t * dx, a.y + t * dy).dist(p)
}

fn near_polyline(points: &[P], at: P, reach: f32) -> bool {
    match points {
        [] => false,
        [only] => only.dist(at) <= reach,
        _ => points
            .windows(2)
            .any(|w| near_segment(w[0], w[1], at) <= reach),
    }
}

fn near_rect_edge(f: Frame, p: P) -> f32 {
    let [a, b, c, d] = f.corners();
    near_segment(a, b, p)
        .min(near_segment(b, c, p))
        .min(near_segment(c, d, p))
        .min(near_segment(d, a, p))
}

/// `((x - cx) / rx)² + ((y - cy) / ry)²`: 1 on the ellipse, below inside.
fn ellipse_value(f: Frame, p: P) -> f32 {
    let (rx, ry) = (f.w / 2.0, f.h / 2.0);
    if rx <= 0.0 || ry <= 0.0 {
        return f32::INFINITY;
    }
    let c = f.centre();
    ((p.x - c.x) / rx).powi(2) + ((p.y - c.y) / ry).powi(2)
}

/// An estimate of the distance from `p` to the ellipse inside `f`, good enough for hitting it.
fn near_ellipse(f: Frame, p: P) -> f32 {
    let (rx, ry) = (f.w / 2.0, f.h / 2.0);
    let c = f.centre();
    if rx <= 0.0 || ry <= 0.0 {
        return near_segment(P::new(f.x, f.y), P::new(f.right(), f.bottom()), p);
    }
    // Walk round the ellipse; 64 pieces keep the error well under a pixel for anything a person
    // would click on.
    let mut best = f32::INFINITY;
    let mut last = P::new(c.x + rx, c.y);
    for i in 1..=64 {
        let t = i as f32 / 64.0 * std::f32::consts::TAU;
        let q = P::new(c.x + rx * t.cos(), c.y + ry * t.sin());
        best = best.min(near_segment(last, q, p));
        last = q;
    }
    best
}

fn sane(v: f32) -> bool {
    v.is_finite() && v.abs() <= LIMIT
}

fn clamp(v: f32) -> f32 {
    if v.is_nan() {
        0.0
    } else {
        v.clamp(-LIMIT, LIMIT)
    }
}

#[cfg(test)]
#[path = "object_tests.rs"]
mod tests;
