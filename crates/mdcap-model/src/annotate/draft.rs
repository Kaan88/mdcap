//! Drawing a new object with the pointer: from the press, through the drag, to the release.
//!
//! A [`Draft`] is started with the chosen tool, its options and where the press was. Each move
//! gives the shape as it would be if the button were let go there, so the overlay can show it;
//! [`Draft::finish`] gives what goes into the document, or nothing for a click that drew too
//! little. Text, step and callout are placed by a click and then typed into; the interface opens
//! the typing after `finish`.
//!
//! `Shift` constrains, as DESIGN.md says: lines, arrows and distances to steps of 15 degrees,
//! rectangles, ellipses, spotlights, redactions and magnifier sources to squares, and the
//! highlighter to a straight stroke.

use super::object::{
    Arrow, Boxed, Callout, Frame, Line, Magnifier, Measure, P, Redact, Shape, Spotlight, Step,
    Stroke, Text,
};
use super::smooth;
use super::tool::{Options, Tool};
use crate::geom::Rect;

/// Shorter drags than this, in pixels of the picture, are clicks.
pub const CLICK: f32 = 3.0;

/// What a finished draft gives.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// A new object; for text, step and callout, typing comes next.
    Shape(Shape),
    /// A new crop (the crop tool).
    Crop(Rect),
    /// The colour picker was clicked here; the caller reads the pixel.
    Pick(P),
    /// Nothing: a click with a tool that needs a drag.
    Nothing,
}

/// A drawing in progress.
#[derive(Clone, Debug)]
pub struct Draft {
    tool: Tool,
    options: Options,
    start: P,
    end: P,
    points: Vec<P>,
    shift: bool,
    step_number: u32,
}

impl Draft {
    /// Starts at the press. `step_number` is the number a new step marker gets
    /// (`Document::next_step_number`).
    pub fn start(tool: Tool, options: &Options, at: P, step_number: u32) -> Draft {
        Draft {
            tool,
            options: *options,
            start: at,
            end: at,
            points: vec![at],
            shift: false,
            step_number,
        }
    }

    /// The tool drawing.
    pub fn tool(&self) -> Tool {
        self.tool
    }

    /// The pointer moved to `to`; `shift` is whether Shift is held.
    pub fn drag_to(&mut self, to: P, shift: bool) {
        self.end = to;
        self.shift = shift;
        if matches!(self.tool, Tool::Pen | Tool::Highlighter)
            && self.points.last().is_none_or(|l| l.dist(to) >= 0.5)
            && self.points.len() < 100_000
        {
            self.points.push(to);
        }
    }

    /// Whether the drag has gone far enough not to be a click.
    pub fn dragged(&self) -> bool {
        self.start.dist(self.end) >= CLICK
            || self.points.iter().any(|p| p.dist(self.start) >= CLICK)
    }

    /// The shape as it stands, for showing while the button is held. `None` while nothing
    /// would be drawn.
    pub fn preview(&self) -> Option<Shape> {
        match self.outcome(false) {
            Outcome::Shape(s) => Some(s),
            _ => None,
        }
    }

    /// The button was let go: what goes into the document.
    pub fn finish(self) -> Outcome {
        self.outcome(true)
    }

    fn outcome(&self, last: bool) -> Outcome {
        let o = &self.options;
        let (a, b) = (self.start, self.end);
        let dragged = self.dragged();
        let ended = if self.shift { snap_angle(a, b) } else { b };
        let frame = || {
            if self.shift {
                square(a, b)
            } else {
                Frame::from_points(a, b)
            }
        };
        let shape = match self.tool {
            Tool::Arrow if dragged => Shape::Arrow(Arrow {
                from: a,
                to: ended,
                bend: if o.arrow.curved {
                    a.dist(ended) * 0.2
                } else {
                    0.0
                },
                colour: o.arrow.colour,
                width: o.arrow.width,
                head: o.arrow.head,
                shadow: o.arrow.shadow,
            }),
            Tool::Line if dragged => Shape::Line(Line {
                from: a,
                to: ended,
                colour: o.line.colour,
                width: o.line.width,
                dash: o.line.dash,
            }),
            Tool::Rectangle | Tool::Ellipse if dragged => {
                let opts = if self.tool == Tool::Rectangle {
                    o.rectangle
                } else {
                    o.ellipse
                };
                let b = Boxed {
                    frame: frame(),
                    outline: opts.outline,
                    fill: opts.fill,
                    width: opts.width,
                    radius: opts.radius,
                    dash: opts.dash,
                };
                if self.tool == Tool::Rectangle {
                    Shape::Rectangle(b)
                } else {
                    Shape::Ellipse(b)
                }
            }
            Tool::Pen if dragged => Shape::Pen(Stroke {
                points: if last {
                    smooth::smooth(&self.points)
                } else {
                    self.points.clone()
                },
                colour: o.pen.colour,
                width: o.pen.width,
            }),
            Tool::Highlighter if dragged => Shape::Highlighter(Stroke {
                points: if self.shift {
                    vec![a, ended]
                } else if last {
                    smooth::smooth(&self.points)
                } else {
                    self.points.clone()
                },
                colour: o.highlighter.colour,
                width: o.highlighter.width,
            }),
            Tool::Text => Shape::Text(Text {
                at: a,
                text: String::new(),
                colour: o.text.colour,
                size: o.text.size,
                face: o.text.face,
                plate: o.text.plate,
                extent: (0.0, o.text.size * 1.3),
            }),
            Tool::Step => Shape::Step(Step {
                at: a,
                number: self.step_number,
                colour: o.step.colour,
                radius: o.step.radius,
                pointer: (o.step.pointer && dragged).then_some(b),
                note: String::new(),
                note_extent: (0.0, 0.0),
            }),
            Tool::Callout => {
                // A click puts a bubble above and right of the tip; a drag draws the bubble
                // and the tip stays where the press was.
                let frame = if dragged {
                    Frame::from_points(a, b)
                } else {
                    Frame::new(a.x + 24.0, a.y - 24.0 - 64.0, 200.0, 64.0)
                };
                let tip = if dragged {
                    P::new(a.x - 24.0, a.y + 40.0)
                } else {
                    a
                };
                Shape::Callout(Callout {
                    frame,
                    tip,
                    text: String::new(),
                    fill: o.callout.fill,
                    colour: o.callout.colour,
                    size: o.callout.size,
                })
            }
            Tool::Redact if dragged => Shape::Redact(Redact {
                frame: frame(),
                style: o.redact.style,
                strength: o.redact.strength,
                colour: o.redact.colour,
            }),
            Tool::Spotlight if dragged => Shape::Spotlight(Spotlight {
                frame: frame(),
                oval: o.spotlight.oval,
                dim: o.spotlight.dim,
            }),
            Tool::Magnifier if dragged => {
                let source = frame();
                let zoom = o.magnifier.zoom;
                // The copy starts beside the source, to the right, or left if the source is
                // far right; the caller may move it.
                let w = source.w * zoom;
                let at = P::new(source.right() + 16.0 + w / 2.0, source.centre().y);
                Shape::Magnifier(Magnifier {
                    source,
                    at,
                    zoom,
                    round: o.magnifier.round,
                    colour: o.magnifier.colour,
                })
            }
            Tool::Measure if dragged => {
                if o.measure.area {
                    Shape::Measure(Measure::Area {
                        frame: frame(),
                        colour: o.measure.colour,
                    })
                } else {
                    Shape::Measure(Measure::Distance {
                        from: a,
                        to: ended,
                        colour: o.measure.colour,
                    })
                }
            }
            Tool::Crop if dragged => {
                return Outcome::Crop(Frame::from_points(a, b).cover());
            }
            Tool::Picker => return Outcome::Pick(b),
            _ => return Outcome::Nothing,
        };
        Outcome::Shape(shape)
    }
}

/// `b` turned round `a` to the nearest multiple of 15 degrees, keeping its distance.
pub fn snap_angle(a: P, b: P) -> P {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let len = dx.hypot(dy);
    if len == 0.0 {
        return b;
    }
    let step = std::f32::consts::PI / 12.0;
    let angle = (dy.atan2(dx) / step).round() * step;
    P::new(a.x + len * angle.cos(), a.y + len * angle.sin())
}

/// The square with a corner at `a`, towards `b`, with the longer side of the drag.
fn square(a: P, b: P) -> Frame {
    let side = (b.x - a.x).abs().max((b.y - a.y).abs());
    let to = P::new(
        a.x + side * (b.x - a.x).signum(),
        a.y + side * (b.y - a.y).signum(),
    );
    Frame::from_points(a, to)
}

#[cfg(test)]
#[path = "draft_tests.rs"]
mod tests;
